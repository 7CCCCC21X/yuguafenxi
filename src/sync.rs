//! 后台同步: 把新结束、已经结算的轮次的成交拉下来, 算好每个地址的盈亏存进缓存。
//!
//! 每一圈: 对要看的每一天(默认今天和昨天, 页面上看了别的日期就加上那一天)、每个市场,
//! 先向 Gamma 列这一天的轮次(拿结算结果、费率), 再把已经结算还没拉过的轮次分批拉成交。
//! 常用的市场、今天的轮次排在前面; 一圈最多处理一定数量的批次, 好让新收盘的轮次不用等补拉完。
//!
//! 另外两个后台线程: 查钱包类型(kinds_forever)、维护缓存(maintain_forever: 清理老数据、按天汇总、写回 WAL)。
//! 磁盘剩得不多时不补以前的日子, 快写满时停止同步(见 disk.rs)。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ops::Deref;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::Duration;

use serde::Serialize;

use crate::api::{Client, Fill};
use crate::chain::Rpc;
use crate::clock::Clock;
use crate::disk::{Disk, Room};
use crate::markets::Market;
use crate::pnl::{aggregate, RoundInfo};
use crate::store::{RoundRow, RoundSave, Store, TzRule};

/// 单轮页现拉的成交(还没统计的轮次): (condition, 拉的时间, 拉的时候结算了没有, 成交)
type LiveFills = (String, i64, bool, Arc<Vec<Fill>>);

/// 一批最多几轮(接口一次最多 20 个 condition)
const BATCH_ROUNDS: usize = 20;
/// 一批的成交额大概到多少就不再往里加(成交多的轮次单独一批)
const BATCH_VOLUME: f64 = 60_000.0;
/// 收盘后至少等几秒再拉成交(让接口把最后几笔收进去)
const GRACE_SECS: i64 = 20;
/// 收盘这么久还没结算的轮次不再等, 这一天算完
const GIVE_UP_SECS: i64 = 3 * 86_400;
/// 一圈最多处理几批
const BATCHES_PER_CYCLE: usize = 40;
/// 后台一次最多查几个地址的钱包类型
const KIND_SCAN: usize = 500;
/// 页面上看过的别的日期, 多久没人看就不再跟着
const EXTRA_TTL: i64 = 1800;
/// 连接池里最多留几个连接
const POOL_MAX: usize = 8;
/// 每圈最多向 Gamma 列举几个历史天(保证今天 5 分钟实时轮次不被历史 30 天补拉饿死)
const HIST_LISTS_PER_CYCLE: usize = 20;
/// 老缓存升级后补算盘前成交额: 一个事务补几轮(一轮几千条逐笔成交, 一批零点几秒)
pub const PRE_BATCH: usize = 300;

/// 只看刚收盘还没结算的轮次时, 列表按收盘时间取哪一段: 最早那轮的收盘时间到现在, 前后各留 2 小时
/// (和整天的列表一样的余量: Gamma 按事件的 endDate 筛, 我们存的收盘时间可能和它差一点), 不超出整天的范围
fn narrow_window(full: (i64, i64), min_open_end: i64, now: i64) -> (i64, i64) {
    (full.0.max(min_open_end - 7201), full.1.min(now + 7200))
}

/// 有收盘了还没结算的轮次时, 隔多久再看一次。`newest` 是其中最晚收盘的那轮的收盘时间:
/// 刚收盘的一般半分钟到两分钟就结算了, 10 秒看一次; 等了很久的(有争议、新开的股指系列有时要大半天)慢慢放宽;
/// 这一天最后一轮收盘 6 小时以后十分钟一次
fn settle_wait(now: i64, last_end: i64, newest: i64) -> i64 {
    if now > last_end + 6 * 3600 {
        600
    } else if now - newest < 300 {
        10
    } else if now - newest < 1800 {
        60
    } else {
        300
    }
}

/// 锁坏了(拿着锁的线程 panic 了)也接着用: 里面的数据都是能重算的缓存
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// panic 的内容(记日志用)
pub fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "未知错误".into())
}

/// 页面顶上的提示(接口要停用、磁盘快满、停更 ……)
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Notice {
    /// 是哪件事(点过"知道了"的按它记, 文字里的数字变了也算同一件)
    pub key: String,
    /// "bad" = 数据已经停更或者会算错; "warn" = 提醒
    pub level: &'static str,
    pub text: String,
}

/// 看磁盘还剩多少的函数(测试时换成假的)
type SpaceFn = Box<dyn Fn(&std::path::Path) -> Option<(u64, u64)> + Send + Sync>;

#[derive(Debug, Clone, Serialize, Default)]
pub struct EngineStatus {
    pub busy: bool,
    pub task: String,
    /// 正在同步的市场、日期(页面据此说清"同步的是不是当前页")
    pub task_market: String,
    pub task_day: String,
    pub last_error: Option<String>,
    pub last_error_at: i64,
    pub last_cycle_at: i64,
    pub requests: u64,
    pub days: Vec<String>,
    pub notices: Vec<Notice>,
    pub disk: Option<Disk>,
}

/// 从连接池借的连接, 用完自动还回去
pub struct Pooled<'a> {
    store: Option<Store>,
    pool: &'a Mutex<Vec<Store>>,
}

impl Deref for Pooled<'_> {
    type Target = Store;
    fn deref(&self) -> &Store {
        self.store.as_ref().unwrap()
    }
}

impl Drop for Pooled<'_> {
    fn drop(&mut self) {
        if let Some(s) = self.store.take() {
            // 还在事务里的(出错没收尾)不要了
            if s.conn.is_autocommit() {
                let mut p = lock(self.pool);
                if p.len() < POOL_MAX {
                    p.push(s);
                }
            }
        }
    }
}

pub struct Engine {
    pub client: Arc<Client>,
    pub db_path: PathBuf,
    pub clock: Clock,
    pub markets: Vec<&'static Market>,
    /// 数据每变一次加 1(状态接口里给页面看)
    pub version: AtomicU64,
    /// 钱包类型每多查出一批加 1(页面缓存据此决定要不要重新贴类型)
    pub kinds_ver: AtomicU64,
    /// 昵称每改一次加 1
    pub names_ver: AtomicU64,
    /// 自动跟着的天数(今天往前, 含今天)
    pub backfill: u32,
    /// 只留最近几天的数据(0 = 都留着)
    pub keep_days: u32,
    /// 只看缓存
    pub offline: bool,
    /// 缓存的时区和现在的不一样时怎么办(看板启动时改缓存; 命令行默认报错)
    pub tz_rule: TzRule,
    /// 别的程序把缓存改成了另一个时区(记着是哪个): 停止同步, 页面上提示
    other_tz: Mutex<Option<String>>,
    /// 磁盘还剩多少(同步前、维护时各看一次)
    disk: Mutex<Option<Disk>>,
    space: SpaceFn,
    /// 页面上要看的别的日期 → 最后一次有人看的时间
    extra_days: Mutex<BTreeMap<String, i64>>,
    status: Mutex<EngineStatus>,
    workers: usize,
    stop: AtomicBool,
    wake: (Mutex<bool>, std::sync::Condvar),
    stop_wake: (Mutex<bool>, std::sync::Condvar),
    live_cache: Mutex<VecDeque<LiveFills>>,
    /// 查钱包类型用的 Polygon RPC(None = 不查)
    pub rpc: Option<Rpc>,
    /// 查过的钱包类型(地址 → 类型), 第一次用时从缓存读
    kinds: RwLock<Option<Arc<HashMap<String, String>>>>,
    /// 页面上现查没查出来的地址 → 时间(10 分钟内不再现查)
    kind_misses: Mutex<HashMap<String, i64>>,
    /// 拉成交失败的轮次 → (失败几次, 下次什么时候再试)
    round_fails: Mutex<HashMap<String, (u32, i64)>>,
    /// (市场, 日期) → 上次只看刚收盘那一段轮次的时间(整天的列表照旧按 `days.listed_at`)
    narrow_at: Mutex<HashMap<(&'static str, String), i64>>,
    pool: Mutex<Vec<Store>>,
    /// 建表、升级做过了没有
    ready: AtomicBool,
}

struct Batch {
    market: &'static Market,
    today: bool,
    /// 补抓(已经统计过, 收盘一阵子后再拉一次核对)
    refetch: bool,
    rounds: Vec<RoundRow>,
}

impl Engine {
    pub fn new(client: Arc<Client>, db_path: PathBuf, clock: Clock, markets: Vec<&'static Market>, backfill: u32, workers: usize) -> Engine {
        Engine {
            client,
            db_path,
            clock,
            markets,
            version: AtomicU64::new(1),
            kinds_ver: AtomicU64::new(1),
            names_ver: AtomicU64::new(1),
            backfill: backfill.max(1),
            keep_days: 0,
            offline: false,
            tz_rule: TzRule::Rewrite,
            other_tz: Mutex::new(None),
            disk: Mutex::new(None),
            space: Box::new(crate::disk::space),
            extra_days: Mutex::new(BTreeMap::new()),
            status: Mutex::new(EngineStatus::default()),
            workers: workers.clamp(1, 16),
            stop: AtomicBool::new(false),
            wake: (Mutex::new(false), std::sync::Condvar::new()),
            stop_wake: (Mutex::<bool>::new(false), std::sync::Condvar::new()),
            live_cache: Mutex::new(VecDeque::new()),
            rpc: None,
            kinds: RwLock::new(None),
            kind_misses: Mutex::new(HashMap::new()),
            round_fails: Mutex::new(HashMap::new()),
            narrow_at: Mutex::new(HashMap::new()),
            pool: Mutex::new(Vec::new()),
            ready: AtomicBool::new(false),
        }
    }

    /// 借一个缓存连接(第一次打开时建表、升级; 之后的连接直接复用)
    pub fn open_store(&self) -> Result<Pooled<'_>, String> {
        if let Some(s) = lock(&self.pool).pop() {
            return Ok(Pooled { store: Some(s), pool: &self.pool });
        }
        let s = if self.ready.load(Ordering::Acquire) {
            Store::open_fast(&self.db_path)
        } else {
            let rule = if self.offline { TzRule::Refuse } else { self.tz_rule };
            let s = Store::open_opts(&self.db_path, &self.clock, rule);
            if s.is_ok() {
                self.ready.store(true, Ordering::Release);
            }
            s
        };
        s.map(|s| Pooled { store: Some(s), pool: &self.pool }).map_err(|e| format!("打不开缓存 {}: {e}", self.db_path.display()))
    }

    pub fn status(&self) -> EngineStatus {
        let mut s = lock(&self.status).clone();
        s.requests = self.client.requests.load(Ordering::Relaxed);
        s.days = self.days();
        s.notices = self.notices();
        s.disk = *lock(&self.disk);
        s
    }

    /// 现在要在页面上提示的事
    pub fn notices(&self) -> Vec<Notice> {
        let mut out = Vec::new();
        if let Some(tz) = lock(&self.other_tz).as_ref() {
            out.push(Notice {
                key: "tz".into(),
                level: "bad",
                text: format!("缓存被别的程序改成按 {tz} 分日期了, 这个看板按 {} 算, 日期对不上, 已经停止同步。重启看板会自动改回来; 命令行请用和看板一样的时区。", self.clock.name),
            });
        }
        // 只看缓存时不会再涨, 不用提醒
        if let Some(d) = lock(&self.disk).filter(|_| !self.offline) {
            let what = match d.room() {
                Room::Plenty => None,
                Room::Low => Some(("disk-low", "warn", "剩得不多了, 再少就不补以前的日子。")),
                Room::Tight => Some(("disk-tight", "warn", "已经不补以前的日子了, 今天、昨天的照常同步。")),
                Room::Full => Some(("disk-full", "bad", "快写满了, 已经停止同步, 腾出地方以后会自动接着来。")),
            };
            if let Some((key, level, what)) = what {
                let tip = match self.keep_days {
                    0 => "可以给卷扩容, 或者设 POLY_KEEP_DAYS 只留最近几天(比如 14)。".to_string(),
                    n => format!("可以给卷扩容, 或者把 POLY_KEEP_DAYS 调小(现在留 {n} 天)。"),
                };
                out.push(Notice { key: key.into(), level, text: format!("{}: {what}{tip}", d.describe()) });
            }
        }
        out.extend(self.client.retiring().iter().map(|r| Notice {
            key: format!("retiring {}", r.path),
            level: "warn",
            text: format!("{r}。停用以后看板会停更, 请留意更新程序。"),
        }));
        out
    }

    /// 看一眼磁盘还剩多少, 记下来给页面用; 看不到的系统按够用算
    fn check_disk(&self, store: &Store) -> Room {
        // 不带目录的文件名: 看当前目录
        let dir = self.db_path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
        let Some((free, total)) = (self.space)(dir) else { return Room::Plenty };
        let d = Disk { db: crate::disk::db_size(&self.db_path), spare: store.spare_bytes().unwrap_or(0), free, total };
        let before = lock(&self.disk).replace(d).map(|d| d.room()).unwrap_or(Room::Plenty);
        let room = d.room();
        if room != before {
            let what = match room {
                Room::Plenty => "够用了",
                Room::Low => "剩得不多了",
                Room::Tight => "不够了, 先不补以前的日子",
                Room::Full => "快写满了, 停止同步, 等腾出地方",
            };
            crate::log_ts("磁盘", &format!("{what}: {}", d.describe()));
        }
        room
    }

    /// 缓存还是不是按这个程序的时区分日期的; 不是就停止同步(再写进去日期会乱), 页面上提示
    fn same_tz(&self, store: &Store) -> Result<bool, String> {
        let tz = store.tz().map_err(|e| e.to_string())?;
        let other = tz.filter(|t| *t != self.clock.name);
        let mut seen = lock(&self.other_tz);
        if *seen != other {
            if let Some(t) = &other {
                crate::log_ts("缓存", &format!("缓存被别的程序改成按 {t} 分日期了, 和这个程序的时区 {} 不一样: 停止同步, 重启看板会改回来", self.clock.name));
            }
            *seen = other;
        }
        Ok(seen.is_none())
    }

    fn set_task(&self, task: &str, market: &str, day: &str) {
        let mut s = lock(&self.status);
        s.task = task.to_string();
        s.task_market = market.to_string();
        s.task_day = day.to_string();
    }

    fn set_error(&self, err: &str) {
        eprintln!("[同步] {err}");
        let mut s = lock(&self.status);
        s.last_error = Some(err.to_string());
        s.last_error_at = Clock::now();
    }

    /// 要跟着的日期: 今天往前 backfill 天, 加上页面上最近半小时看过的(新的在前)
    pub fn days(&self) -> Vec<String> {
        let today = self.clock.today();
        let first = Clock::first_day(&today, self.backfill).unwrap_or_else(|| today.clone());
        let mut set: std::collections::BTreeSet<String> = Clock::days_between(&first, &today).into_iter().collect();
        let now = Clock::now();
        set.extend(lock(&self.extra_days).iter().filter(|(_, at)| now - **at < EXTRA_TTL).map(|(d, _)| d.clone()));
        set.into_iter().rev().collect()
    }

    /// 页面要看 [d1, d2]: 没在跟着的日期加上(半小时没人看就不跟了; 只自动补拉最近 90 天), 叫醒后台
    pub fn want(&self, d1: &str, d2: &str) {
        let today = self.clock.today();
        let floor = Clock::first_day(&today, 90).unwrap_or_else(|| today.clone());
        let now = Clock::now();
        let mut added = false;
        {
            let mut extra = lock(&self.extra_days);
            extra.retain(|_, at| now - *at < EXTRA_TTL);
            for d in Clock::days_between(d1, d2) {
                if d.as_str() >= floor.as_str() && d.as_str() <= today.as_str() && extra.insert(d, now).is_none() {
                    added = true;
                }
            }
            // 别越攒越多: 先丢最久没人看的
            while extra.len() > 60 {
                let oldest = extra.iter().min_by_key(|(_, at)| **at).map(|(d, _)| d.clone()).unwrap();
                extra.remove(&oldest);
            }
        }
        if added {
            self.poke();
        }
    }

    pub fn poke(&self) {
        let (lk, cv) = &self.wake;
        *lock(lk) = true;
        cv.notify_all();
    }

    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Release);
        self.poke();
        let (lk, cv) = &self.stop_wake;
        *lock(lk) = true;
        cv.notify_all();
    }

    pub fn checkpoint(&self) {
        if let Ok(st) = self.open_store() {
            let _ = st.checkpoint();
        }
    }

    pub fn pending_fail_count(&self) -> usize {
        lock(&self.round_fails).len()
    }

    fn sleep(&self, secs: u64) {
        let (lk, cv) = &self.wake;
        let mut woke = lock(lk);
        if !*woke && !self.stop.load(Ordering::Acquire) {
            woke = cv.wait_timeout(woke, Duration::from_secs(secs)).unwrap_or_else(|e| e.into_inner()).0;
        }
        *woke = false;
    }

    fn pause(&self, secs: u64) -> bool {
        if self.stop.load(Ordering::Acquire) {
            return false;
        }
        let (lk, cv) = &self.stop_wake;
        let mut stopped = lock(lk);
        if !*stopped && !self.stop.load(Ordering::Acquire) {
            stopped = cv.wait_timeout(stopped, Duration::from_secs(secs)).unwrap_or_else(|e| e.into_inner()).0;
        }
        !self.stop.load(Ordering::Acquire) && !*stopped
    }

    /// 后台一直跑
    pub fn run_forever(self: Arc<Self>) {
        let kinds_handle = self.rpc.as_ref().map(|_| {
            let me = self.clone();
            std::thread::spawn(move || me.kinds_forever())
        });
        loop {
            if self.stop.load(Ordering::Acquire) {
                break;
            }
            // 出了意外(panic)也不能让后台同步就此停掉
            let worked = match catch_unwind(AssertUnwindSafe(|| self.cycle(None))) {
                Ok(Ok(n)) => n,
                Ok(Err(e)) => {
                    self.set_error(&e);
                    0
                }
                Err(p) => {
                    self.set_error(&format!("同步出了意外(已恢复, 稍后接着同步): {}", panic_text(&*p)));
                    self.sleep(5);
                    0
                }
            };
            {
                let mut s = lock(&self.status);
                s.busy = false;
                s.task.clear();
                s.last_cycle_at = Clock::now();
            }
            if self.stop.load(Ordering::Acquire) {
                break;
            }
            // 有活就马上接着干, 没活隔几秒看一次(新的一轮收盘后半分钟内能看到结果)
            if worked == 0 {
                self.sleep(8);
            }
        }
        if let Some(h) = kinds_handle {
            let _ = h.join();
        }
    }

    /// 维护缓存(单独一个线程; 只看缓存时也跑): 清理老数据、统计完的日子按天汇总、老缓存升级后补算盘前成交额、空闲时把 WAL 写回主库。
    /// 每一步单独算: 一步出错不耽误后面的。清理排在最前面, 磁盘快满时靠它腾地方
    pub fn maintain_forever(self: Arc<Self>) {
        let mut last_hourly = 0i64;
        let mut last_ckpt = 0i64;
        while !self.stop.load(Ordering::Acquire) {
            let now = Clock::now();
            let hourly = now - last_hourly >= 3600;
            if hourly {
                last_hourly = now;
            }
            let mut ok = true;
            let mut room = Room::Plenty;
            ok &= self.upkeep("看磁盘", |st| {
                room = self.check_disk(st);
                Ok(())
            });
            if hourly && self.keep_days > 0 {
                ok &= self.upkeep("清理老数据", |st| self.prune(st));
            }
            let mut more = false;
            // 快写满时先不做要写东西的
            if room < Room::Full {
                ok &= self.upkeep("按天汇总", |st| {
                    more |= self.build_rollups(st)?;
                    Ok(())
                });
                ok &= self.upkeep("补算盘前成交额", |st| {
                    // 老缓存升级: 分批补算, 一批一个短事务, 不长时间占着写锁
                    let (did, left) = st.backfill_pre_volume(PRE_BATCH).map_err(|e| e.to_string())?;
                    if did > 0 && left == 0 {
                        crate::log_ts("缓存", "升级: 盘前成交额补算完了");
                    }
                    more |= left > 0;
                    Ok(())
                });
            }
            let idle = !lock(&self.status).busy;
            if now - last_ckpt >= if idle { 60 } else { 120 } {
                last_ckpt = now;
                // 有人在读时写不回来很平常, 下次再说
                self.upkeep("写回 WAL", |st| {
                    let _ = if idle { st.checkpoint() } else { st.checkpoint_passive() };
                    Ok(())
                });
            }
            if hourly && room < Room::Full {
                ok &= self.upkeep("更新统计信息", |st| st.optimize().map_err(|e| e.to_string()));
            }
            // 还有没汇总的接着来(中间歇一下, 别一直占着写锁); 出错了的隔一分钟再试
            if !self.pause(match (ok, more) {
                (false, _) => 60,
                (_, true) => 1,
                _ => 10,
            }) {
                return;
            }
        }
    }

    /// 维护的一步: 出错、panic 都只记日志, 返回成没成
    fn upkeep(&self, what: &str, f: impl FnOnce(&Store) -> Result<(), String>) -> bool {
        let r = catch_unwind(AssertUnwindSafe(|| f(&*self.open_store()?)));
        let err = match r {
            Ok(Ok(())) => return true,
            Ok(Err(e)) => e,
            Err(p) => format!("出了意外(已恢复): {}", panic_text(&*p)),
        };
        crate::log_ts("缓存", &format!("{what}失败: {err}"));
        false
    }

    /// 只留最近 keep_days 天(页面正在看的不删)
    fn prune(&self, st: &Store) -> Result<(), String> {
        if !self.same_tz(st)? {
            return Ok(());
        }
        let Some(first) = Clock::first_day(&self.clock.today(), self.keep_days) else { return Ok(()) };
        let n = st.prune_before(&first, &self.days(), &|| self.stop.load(Ordering::Acquire)).map_err(|e| e.to_string())?;
        if n > 0 {
            crate::log_ts("缓存", &format!("删掉了 {first} 以前的 {n} 天(只留 {} 天)", self.keep_days));
            self.version.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    /// 统计完的日子按天汇总, 一次几天; 返回做了没有
    fn build_rollups(&self, st: &Store) -> Result<bool, String> {
        let list = st.rollups_missing(4).map_err(|e| e.to_string())?;
        for (m, d) in &list {
            if self.stop.load(Ordering::Acquire) {
                return Ok(false);
            }
            st.build_rollup(m, d).map_err(|e| format!("{m} {d}: {e}"))?;
        }
        Ok(!list.is_empty())
    }

    /// 已经查过的钱包类型(地址 → eoa / deposit / proxy / safe / contract / none)
    pub fn wallet_kinds(&self) -> Arc<HashMap<String, String>> {
        if let Some(m) = self.kinds.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
            return m.clone();
        }
        // 双重检查写锁读库, 消除与 remember_kinds() 的并发丢失竞态
        let mut w = self.kinds.write().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = w.as_ref() {
            return m.clone();
        }
        let Some(m) = self.open_store().ok().and_then(|st| st.wallet_kinds().ok()) else { return Arc::default() };
        w.get_or_insert(Arc::new(m)).clone()
    }

    /// 存下查出来的钱包类型; kind 为 "error" 的(RPC 没答上来)只进缓存表, 过一阵再查
    fn remember_kinds(&self, store: &Store, found: &[(String, &'static str)]) -> Result<(), String> {
        if found.is_empty() {
            return Ok(());
        }
        store.save_wallet_kinds(found, Clock::now()).map_err(|e| e.to_string())?;
        {
            let mut w = self.kinds.write().unwrap_or_else(|e| e.into_inner());
            if let Some(m) = w.as_mut() {
                let m = Arc::make_mut(m);
                for (wl, k) in found.iter().filter(|(_, k)| *k != "error") {
                    if m.len() < 200_000 || m.contains_key(wl) {
                        m.insert(wl.clone(), k.to_string());
                    }
                }
            }
        }
        self.kinds_ver.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// 后台查钱包类型(单独一个线程, 不耽误拉成交): 跟着的日期里出现过、还没查过的地址, 成交额大的先查。
    /// 名单一次取一大批慢慢查(取名单要扫好几天的数据), 查完或者过了 10 分钟再取
    fn kinds_forever(self: Arc<Self>) {
        let Some(rpc) = self.rpc.as_ref() else { return };
        let mut fails = 0u32;
        let mut queue: VecDeque<String> = VecDeque::new();
        let mut listed_at = 0i64;
        loop {
            if self.stop.load(Ordering::Acquire) {
                return;
            }
            let r = catch_unwind(AssertUnwindSafe(|| self.check_kinds(rpc, &mut queue, &mut listed_at)));
            let pause = match r {
                Ok(Ok(())) => {
                    fails = 0;
                    // 还有没查完的接着查, 查完了隔一分钟看看有没有新地址
                    if queue.is_empty() {
                        60
                    } else {
                        1
                    }
                }
                Ok(Err(e)) => {
                    fails += 1;
                    eprintln!("[钱包类型] {e}");
                    (30 * fails as u64).min(600)
                }
                Err(p) => {
                    fails += 1;
                    queue.clear();
                    eprintln!("[钱包类型] 出了意外(已恢复): {}", panic_text(&*p));
                    (30 * fails as u64).min(600)
                }
            };
            if !self.pause(pause) {
                return;
            }
        }
    }

    /// 查一段(最多 2 × 50 个)
    fn check_kinds(&self, rpc: &Rpc, queue: &mut VecDeque<String>, listed_at: &mut i64) -> Result<(), String> {
        let now = Clock::now();
        if queue.is_empty() || now - *listed_at >= 600 {
            let store = self.open_store()?;
            let first = self.days().last().cloned().unwrap_or_else(|| self.clock.today());
            let list = store.wallets_unchecked(&first, now - 86_400, now - 3600, KIND_SCAN * 10).map_err(|e| e.to_string())?;
            *queue = list.into();
            *listed_at = now;
        }
        let n = queue.len().min(crate::chain::BATCH * 2);
        if n == 0 {
            return Ok(());
        }
        let chunk: Vec<String> = queue.drain(..n).collect();
        let (found, err) = rpc.kinds(&chunk, false);
        let store = self.open_store()?;
        if let Some(e) = err {
            // 节点出错: 查出来的先存下, 没查的放回去, 歇一会儿再来
            self.remember_kinds(&store, &found)?;
            let done: std::collections::HashSet<&str> = found.iter().map(|(w, _)| w.as_str()).collect();
            for w in chunk.iter().rev().filter(|w| !done.contains(w.as_str())) {
                queue.push_front(w.clone());
            }
            return Err(e);
        }
        if found.is_empty() {
            // 一个也没答上来, 多半是被限流了: 放回去等一会儿
            for w in chunk.into_iter().rev() {
                queue.push_front(w);
            }
            return Err(format!("RPC 一个地址也没查出来({n} 个)"));
        }
        // 答了但这几个地址没结果: 记成 error, 一小时后再查(不然它们一直排在最前面挡着别的)
        let done: std::collections::HashSet<&str> = found.iter().map(|(w, _)| w.as_str()).collect();
        let mut all = found.clone();
        all.extend(chunk.iter().filter(|w| !done.contains(w.as_str())).map(|w| (w.clone(), "error")));
        self.remember_kinds(&store, &all)
    }

    /// 页面上要显示的地址里还没查过的, 马上查(最多 50 个, 保留输入顺序优先; 超时短、不重试; 查不了的 10 分钟内不再现查)
    pub fn kinds_now(&self, wallets: &[&str]) -> Arc<HashMap<String, String>> {
        let known = self.wallet_kinds();
        let Some(rpc) = self.rpc.as_ref() else { return known };
        let now = Clock::now();
        let todo: Vec<String> = {
            let mut miss = lock(&self.kind_misses);
            if miss.len() >= 5000 {
                miss.retain(|_, at| now - *at < 600);
            }
            let mut seen = std::collections::HashSet::new();
            let mut out = Vec::new();
            for w in wallets {
                if !crate::web::is_address(w) {
                    continue;
                }
                let wl = w.to_ascii_lowercase();
                if known.contains_key(&wl) || miss.get(&wl).map(|at| now - *at < 600).unwrap_or(false) || !seen.insert(wl.clone()) {
                    continue;
                }
                out.push(wl);
                if out.len() >= crate::chain::BATCH {
                    break;
                }
            }
            out
        };
        if todo.is_empty() {
            return known;
        }
        // 在调用 remember_kinds() 前释放 known 的 Arc 引用, 保证 Arc::strong_count 为 1 不触发全表深拷贝
        drop(known);
        let (found, err) = rpc.kinds(&todo, true);
        if let Some(e) = err {
            eprintln!("[钱包类型] 现查失败: {e}");
        }
        {
            let got: std::collections::HashSet<&str> = found.iter().map(|(w, _)| w.as_str()).collect();
            let mut miss = lock(&self.kind_misses);
            if miss.len() >= 5000 {
                miss.retain(|_, at| now - *at < 600);
                while miss.len() >= 4500 {
                    let Some(old) = miss.iter().min_by_key(|(_, at)| **at).map(|(k, _)| k.clone()) else { break };
                    miss.remove(&old);
                }
            }
            for w in todo.iter().filter(|w| !got.contains(w.as_str())) {
                miss.insert(w.clone(), now);
            }
        }
        if found.is_empty() {
            return self.wallet_kinds();
        }
        if let Err(e) = self.open_store().and_then(|st| self.remember_kinds(&st, &found)) {
            eprintln!("[钱包类型] {e}");
        }
        self.wallet_kinds()
    }

    /// 只同步某些天、某些市场, 做完为止(命令行用); 返回拉了多少轮
    pub fn sync_until_done(&self, days: &[String], progress: bool) -> Result<usize, String> {
        let mut total = 0;
        loop {
            let n = self.cycle(Some(days))?;
            total += n;
            if progress && n > 0 {
                eprintln!("  已拉 {total} 轮 ……");
            }
            if n == 0 {
                return Ok(total);
            }
        }
    }

    /// 失败过的轮次: 退避时间还没到就先不拉
    fn may_try(&self, slug: &str, now: i64) -> bool {
        lock(&self.round_fails).get(slug).map(|(_, next)| now >= *next).unwrap_or(true)
    }

    fn failed_before(&self, slug: &str) -> bool {
        lock(&self.round_fails).contains_key(slug)
    }

    /// 一圈; 返回这一圈拉了几轮
    fn cycle(&self, only_days: Option<&[String]>) -> Result<usize, String> {
        let store = self.open_store()?;
        if !self.same_tz(&store)? {
            return Ok(0);
        }
        let now = Clock::now();
        let today = self.clock.today();
        let room = self.check_disk(&store);
        if room == Room::Full {
            return match only_days {
                Some(_) => Err(format!("没有同步, 磁盘快写满了: {}", lock(&self.disk).map(|d| d.describe()).unwrap_or_default())),
                None => Ok(0),
            };
        }
        let mut days = match only_days {
            Some(d) => d.to_vec(),
            None => self.days(),
        };
        if room == Room::Tight && only_days.is_none() {
            // 以前的日子先不补, 地方留给今天、昨天
            let yesterday = Clock::first_day(&today, 2).unwrap_or_else(|| today.clone());
            days.retain(|d| *d >= yesterday);
        }
        let mut hist_lists = 0usize;
        let mut batches: Vec<Batch> = Vec::new();
        for day in &days {
            let Some((ds, de)) = self.clock.bounds(day) else { continue };
            if ds > now {
                continue;
            }
            let is_today = *day == today;
            for m in &self.markets {
                if self.stop.load(Ordering::Acquire) {
                    return Ok(0);
                }
                let st = store.day_status(m.key, day, now).map_err(|e| e.to_string())?;
                // 这一天开盘的轮次最晚什么时候收盘: 按时间戳命名的是 de + 一轮; 按日期命名的(日涨跌长短不一)看列出来的轮次
                let unresolved_ended = st.ended > st.resolved;
                let last_end = m.last_end(de, st.max_end);
                // 算完的日子跳过。老版本收盘 6 小时就不再等没结算的轮次, 这种 3 天以内的再等等
                if st.complete && !(unresolved_ended && now <= last_end + GIVE_UP_SECS) {
                    continue;
                }
                // 该列一下: 没列过 / 有已收盘还没结算的 / 这一天的轮次还没全收盘时隔一会儿列一次(新开的轮次)
                let age = now - st.listed_at;
                let wait = settle_wait(now, last_end, st.max_open_end);
                // 整天的列表 5 分钟列一次: 加密货币提前一天就挂出来了, 列整天主要是补上新开的轮次和成交额这些;
                // 等结算靠下面只看刚收盘那一段的。按日期命名的日涨跌一天一轮, 前一天就挂出来了, 十分钟列一次就够
                let relist = if m.dated() { 600 } else { 300 };
                let full_due = st.listed_at == 0 || (last_end > now && age >= relist);
                // 这一天还没完、只是在等刚收盘的轮次结算: 只列它们前后那一段, 不用每 10 秒把整天都列一遍
                // (5 分钟的市场整天要 4 页)。整天的列表照旧按上面的间隔, 漏不了新开的轮次; 这一天完了以后还是整天列
                let narrow = !full_due && unresolved_ended && last_end > now && st.min_open_end > 0;
                let last_try = if narrow { st.listed_at.max(lock(&self.narrow_at).get(&(m.key, day.clone())).copied().unwrap_or(0)) } else { st.listed_at };
                let want_list = full_due || (unresolved_ended && now - last_try >= wait);
                // 历史日子每一圈只列有限几次, 别饿着今天的实时轮次
                let allow_list = is_today || only_days.is_some() || hist_lists < HIST_LISTS_PER_CYCLE;
                let need = want_list && allow_list;
                if need {
                    if !is_today {
                        hist_lists += 1;
                    }
                    lock(&self.status).busy = true;
                    let (end_min, end_max) = if narrow {
                        self.set_task(&format!("看 {} {} 刚收盘的轮次结算了没有", m.label, day), m.key, day);
                        narrow_window(m.end_window(ds, de), st.min_open_end, now)
                    } else {
                        self.set_task(&format!("列出 {} {} 的轮次", m.label, day), m.key, day);
                        m.end_window(ds, de)
                    };
                    match self.client.rounds_ending(m.series_id, &m.slug_prefix(), end_min, end_max) {
                        Ok(list) if narrow => {
                            let rounds: Vec<_> = list.rounds.into_iter().filter(|r| r.start_ts >= ds && r.start_ts < de).collect();
                            store.upsert_rounds(m.key, &rounds, &self.clock).map_err(|e| e.to_string())?;
                            let mut at = lock(&self.narrow_at);
                            if at.len() > 4096 {
                                at.retain(|_, t| *t > now - 86_400);
                            }
                            at.insert((m.key, day.clone()), now);
                        }
                        Ok(list) => {
                            let rounds: Vec<_> = list.rounds.into_iter().filter(|r| r.start_ts >= ds && r.start_ts < de).collect();
                            store.upsert_rounds(m.key, &rounds, &self.clock).map_err(|e| e.to_string())?;
                            let st2 = store.day_status(m.key, day, now).map_err(|e| e.to_string())?;
                            let last_end = m.last_end(de, st2.max_end);
                            let day_over = now > last_end + 600;
                            // 一直没结算的轮次(极少见)最多等 3 天, 之后不再等没结算的部分(结算晚的照样统计进来, 不丢);
                            // 但决不跳过缺成交 / 缺逐笔成交 / 待补抓的
                            let give_up = now > last_end + GIVE_UP_SECS;
                            let refetch_left = !store.refetch_due(m.key, day, now).map_err(|e| e.to_string())?.is_empty();
                            let pending_left = !store.pending(m.key, day).map_err(|e| e.to_string())?.is_empty();
                            let complete = day_over
                                && st2.total > 0
                                && list.broken == 0
                                && !refetch_left
                                && !pending_left
                                && (st2.fetched == st2.total || (give_up && st2.fetched == st2.resolved));
                            store.mark_listed(m.key, day, now, complete).map_err(|e| e.to_string())?;
                        }
                        Err(e) => {
                            self.set_error(&format!("列 {} {} 的轮次失败: {e}", m.label, day));
                            continue;
                        }
                    }
                }
                let all_pending = store.pending(m.key, day).map_err(|e| e.to_string())?;
                let raw_refetch = store.refetch_due(m.key, day, now).map_err(|e| e.to_string())?;
                let refetch_left = !raw_refetch.is_empty();
                let refetch: Vec<RoundRow> = raw_refetch.into_iter().filter(|r| self.may_try(&r.slug, now)).collect();
                if all_pending.is_empty() && !refetch_left && !want_list && now > last_end + 600 {
                    // 老缓存补完了逐笔成交且没有待补抓: 这一天完整了
                    let s = store.day_status(m.key, day, now).map_err(|e| e.to_string())?;
                    if s.total > 0 && s.fetched == s.total {
                        store.mark_complete(m.key, day).map_err(|e| e.to_string())?;
                    }
                }
                let pending: Vec<RoundRow> = all_pending.into_iter().filter(|r| r.end_ts + GRACE_SECS <= now && self.may_try(&r.slug, now)).collect();
                for (list, refetch) in [(pending, false), (refetch, true)] {
                    // 分批; 失败过的轮次单独一批(别连累同批的)
                    let mut cur: Vec<RoundRow> = Vec::new();
                    let mut vol = 0.0;
                    for r in list {
                        if self.failed_before(&r.slug) {
                            batches.push(Batch { market: m, today: is_today, refetch, rounds: vec![r] });
                            continue;
                        }
                        if !cur.is_empty() && (cur.len() >= BATCH_ROUNDS || vol + r.volume > BATCH_VOLUME) {
                            batches.push(Batch { market: m, today: is_today, refetch, rounds: std::mem::take(&mut cur) });
                            vol = 0.0;
                        }
                        vol += r.volume;
                        cur.push(r);
                    }
                    if !cur.is_empty() {
                        batches.push(Batch { market: m, today: is_today, refetch, rounds: cur });
                    }
                }
            }
        }
        if batches.is_empty() {
            return Ok(0);
        }
        // 今天的在前, 新统计在补抓前面, 然后按市场顺序, 同一个市场新的在前
        let order: HashMap<&str, usize> = self.markets.iter().enumerate().map(|(i, m)| (m.key, i)).collect();
        batches.sort_by_key(|b| {
            (
                !b.today,
                b.refetch,
                order.get(b.market.key).copied().unwrap_or(99),
                std::cmp::Reverse(b.rounds.first().map(|r| r.start_ts).unwrap_or(0)),
            )
        });
        batches.truncate(BATCHES_PER_CYCLE);
        drop(store);
        lock(&self.status).busy = true;
        let queue = Mutex::new(VecDeque::from(batches));
        let done = AtomicU64::new(0);
        let total = lock(&queue).len();
        std::thread::scope(|scope| {
            for _ in 0..self.workers.min(total) {
                scope.spawn(|| {
                    let store = match self.open_store() {
                        Ok(s) => s,
                        Err(e) => {
                            self.set_error(&e);
                            return;
                        }
                    };
                    loop {
                        if self.stop.load(Ordering::Acquire) {
                            return;
                        }
                        let Some(batch) = lock(&queue).pop_front() else { return };
                        let first = batch.rounds.first().map(|r| self.clock.short(r.start_ts)).unwrap_or_default();
                        let bday = batch.rounds.first().map(|r| r.day.as_str()).unwrap_or("");
                        let what = if batch.refetch { "补抓" } else { "拉" };
                        self.set_task(&format!("{what} {} {} 起 {} 轮的成交", batch.market.label, first, batch.rounds.len()), batch.market.key, bday);
                        let r = catch_unwind(AssertUnwindSafe(|| self.fetch_batch(&store, &batch))).unwrap_or_else(|p| Err(format!("出了意外: {}", panic_text(&*p))));
                        match r {
                            Ok(n) => {
                                done.fetch_add(n as u64, Ordering::Relaxed);
                                self.version.fetch_add(1, Ordering::Relaxed);
                                let mut f = lock(&self.round_fails);
                                for r in &batch.rounds {
                                    f.remove(&r.slug);
                                }
                            }
                            Err(e) => {
                                self.set_error(&format!("{what} {} {} 的成交失败: {e}", batch.market.label, first));
                                // 退避: 30 秒、1 分钟、2 分钟 …… 最多 1 小时
                                let now = Clock::now();
                                let mut f = lock(&self.round_fails);
                                if f.len() >= 2000 {
                                    f.retain(|_, (_, next)| *next >= now - 86_400);
                                }
                                for r in &batch.rounds {
                                    let e = f.entry(r.slug.clone()).or_insert((0, 0));
                                    e.0 += 1;
                                    e.1 = now + (30i64 << e.0.min(7)).min(3600);
                                }
                            }
                        }
                    }
                });
            }
        });
        Ok(done.load(Ordering::Relaxed) as usize)
    }

    fn fetch_batch(&self, store: &Store, batch: &Batch) -> Result<usize, String> {
        let conds: Vec<&str> = batch.rounds.iter().map(|r| r.condition_id.as_str()).collect();
        let fills = self.client.fills_of_conditions(&conds).map_err(|e| e.to_string())?;
        let infos: HashMap<String, RoundInfo> = batch
            .rounds
            .iter()
            .map(|r| (r.condition_id.clone(), RoundInfo { slug: r.slug.clone(), fee_rate: r.fee_rate, fee_exp: r.fee_exp, start_ts: r.start_ts, end_ts: r.end_ts }))
            .collect();
        let pos = aggregate(&fills, &infos);
        let mut names: HashMap<String, String> = HashMap::new();
        for f in &fills {
            if !f.name.is_empty() {
                names.entry(f.wallet.clone()).or_insert_with(|| f.name.clone());
            }
        }
        let mut by_cond: HashMap<&str, Vec<&Fill>> = HashMap::new();
        for f in &fills {
            by_cond.entry(f.condition_id.as_str()).or_default().push(f);
        }
        let mut by_slug: HashMap<&str, Vec<crate::pnl::Pos>> = HashMap::new();
        for p in pos {
            // slug 来自 infos, 一定在这一批里
            if let Some(r) = batch.rounds.iter().find(|r| r.slug == p.slug) {
                by_slug.entry(r.slug.as_str()).or_default().push(p);
            }
        }
        let mut saves = Vec::new();
        let mut same = Vec::new();
        for r in &batch.rounds {
            let Some(pay) = r.pay() else { continue };
            let these = by_cond.remove(r.condition_id.as_str()).unwrap_or_default();
            let mut tape_opt = None;
            if batch.refetch {
                let new_n = these.len() as i64;
                if new_n < r.fills {
                    same.push(r.slug.as_str());
                    continue;
                }
                if new_n == r.fills {
                    let tape = crate::tape::encode(&these, r.start_ts);
                    if store.tape(&r.slug).ok().flatten().as_deref() == Some(tape.as_slice()) {
                        same.push(r.slug.as_str());
                        continue;
                    }
                    eprintln!("[同步] 补抓 {}: 成交笔数未变但内容/吃挂单标记更新, 重新统计", r.slug);
                    tape_opt = Some(tape);
                } else {
                    eprintln!("[同步] 补抓 {}: 成交从 {} 笔变成 {} 笔, 重新统计", r.slug, r.fills, these.len());
                }
            }
            let tape = tape_opt.unwrap_or_else(|| crate::tape::encode(&these, r.start_ts));
            saves.push(RoundSave { slug: &r.slug, pay, pos: by_slug.remove(r.slug.as_str()).unwrap_or_default(), fills: these.len(), tape });
        }
        if !saves.is_empty() {
            let renamed = store.save_rounds(&saves, &names).map_err(|e| e.to_string())?;
            if renamed > 0 {
                self.names_ver.fetch_add(1, Ordering::Relaxed);
            }
        }
        store.touch_fetched(&same).map_err(|e| e.to_string())?;
        Ok(batch.rounds.len())
    }

    /// 一轮的逐笔成交(单轮复盘用): 直接问接口, 在内存里留最近 30 轮
    pub fn round_fills(&self, condition_id: &str, settled: bool) -> Result<Arc<Vec<Fill>>, String> {
        let now = Clock::now();
        {
            let cache = lock(&self.live_cache);
            if let Some((_, at, was_settled, fills)) = cache.iter().find(|(c, _, _, _)| c == condition_id) {
                // 只有写入缓存时就已经结算的条目才永久复用; 盘中抓的条目在轮次结算后会强制重拉完整成交
                if *was_settled || (!settled && now - at < 15) {
                    return Ok(fills.clone());
                }
            }
        }
        let mut fills = self.client.fills_of_conditions(&[condition_id]).map_err(|e| e.to_string())?;
        fills.sort_by(|a, b| a.ts.cmp(&b.ts).then(a.tx.cmp(&b.tx)));
        let fills = Arc::new(fills);
        let mut cache = lock(&self.live_cache);
        cache.retain(|(c, _, _, _)| c != condition_id);
        cache.push_front((condition_id.to_string(), now, settled, fills.clone()));
        cache.truncate(30);
        Ok(fills)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{param, Fake, Reply};
    use serde_json::json;
    use std::path::Path;

    fn test_engine(data_base: &str, db_name: &str) -> (Engine, PathBuf) {
        let path = std::env::temp_dir().join(format!("poly_sync_{}_{}.db", std::process::id(), db_name));
        let _ = std::fs::remove_file(&path);
        let client = Arc::new(Client::with_bases("http://127.0.0.1:9", data_base));
        let clock = Clock::new("Asia/Shanghai").unwrap();
        let e = Engine::new(client, path.clone(), clock, Vec::new(), 1, 1);
        (e, path)
    }

    fn rm_db(path: &Path) {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn live_cache_respects_was_settled_flag() {
        let f = Fake::start(|_| {
            Reply::json(json!({"data": [{"proxy_wallet": "0x06bb7ab6b096f703af44ddfd2213bc847689e63b", "side": "BUY", "condition_id": "0xabc", "outcome_index": 0,
                "size": 10.0, "price": 0.5, "timestamp": 1796613310, "transaction_hash": "0xt1", "slug": "btc-updown-5m-1796613300"}], "pagination": null}))
        });
        let (e, db) = test_engine(&f.base, "live_cache");
        // 先放一条未结算时的空缓存
        {
            let mut cache = lock(&e.live_cache);
            cache.push_front(("0xabc".to_string(), Clock::now(), false, Arc::new(Vec::new())));
        }
        // 未结算请求命中缓存(0 笔)
        assert_eq!(e.round_fills("0xabc", false).unwrap().len(), 0);
        // 结算后请求强制穿透缓存向 mock server 拉取并升级 was_settled = true
        assert_eq!(e.round_fills("0xabc", true).unwrap().len(), 1);
        let asked = f.seen().len();
        // 再次请求 settled=true 应命中已结算缓存而不联网
        assert_eq!(e.round_fills("0xabc", true).unwrap().len(), 1);
        assert_eq!(f.seen().len(), asked);
        rm_db(&db);
    }

    #[test]
    fn kinds_now_returns_known_and_ignores_invalid() {
        let (e, db) = test_engine("http://127.0.0.1:9", "kinds");
        let w1 = "0x06bb7ab6b096f703af44ddfd2213bc847689e63b";
        let w2 = "0x1111111111111111111111111111111111111111";
        {
            let st = e.open_store().unwrap();
            e.remember_kinds(&st, &[(w1.to_string(), "eoa"), (w2.to_string(), "safe")]).unwrap();
        }
        let got = e.kinds_now(&["not-addr", w1, w1, w2]);
        assert_eq!(got.get(w1).map(String::as_str), Some("eoa"));
        assert_eq!(got.get(w2).map(String::as_str), Some("safe"));
        assert!(!got.contains_key("not-addr"));
        rm_db(&db);
    }

    /// 这一天还没完、只差刚收盘的轮次结算时: 只列它们前后那一段, 不动整天列表的时间, 10 秒内不再列
    #[test]
    fn unsettled_rounds_list_only_their_window() {
        let m = crate::markets::find("btc-updown-5m").unwrap();
        let now = Clock::now();
        // 挑一个离半夜远的时区, 让刚收盘的几轮和后面一个小时都在今天
        let clock = ["Asia/Shanghai", "UTC"]
            .iter()
            .map(|tz| Clock::new(tz).unwrap())
            .find(|c| c.bounds(&c.today()).map(|(ds, de)| now - ds > 3600 && de - now > 3600).unwrap_or(false))
            .unwrap();
        let today = clock.today();
        let (ds, de) = clock.bounds(&today).unwrap();
        let slot = now / 300 * 300;
        let round = |start: i64| crate::api::Round {
            slug: format!("btc-updown-5m-{start}"),
            event_id: start.to_string(),
            condition_id: format!("0x{start:x}"),
            title: String::new(),
            start_ts: start,
            end_ts: start + 300,
            pay: None,
            closed: false,
            fee_rate: 0.0,
            fee_exp: 1.0,
            volume: 0.0,
            token_up: String::new(),
            token_down: String::new(),
        };
        // 两轮收盘了还没结算, 现在这一轮还开着
        let (a, b, c) = (slot - 600, slot - 300, slot);
        let f = Fake::start(move |_| {
            Reply::json(json!({"events": [{
                "id": "1", "slug": format!("btc-updown-5m-{a}"), "title": "",
                "markets": [{"conditionId": format!("0x{a:x}"), "outcomes": "[\"Up\", \"Down\"]", "outcomePrices": "[\"0.5\", \"0.5\"]",
                             "clobTokenIds": "[\"1\", \"2\"]", "closed": false, "volume": "123"}]
            }]}))
        });
        let path = std::env::temp_dir().join(format!("poly_sync_{}_narrow.db", std::process::id()));
        rm_db(&path);
        let client = Arc::new(Client::with_bases(&f.base, "http://127.0.0.1:9"));
        let e = Engine::new(client, path.clone(), clock.clone(), vec![m], 1, 1);
        {
            let st = e.open_store().unwrap();
            st.upsert_rounds(m.key, &[round(a), round(b), round(c)], &clock).unwrap();
            st.mark_listed(m.key, &today, now - 20, false).unwrap();
        }
        e.cycle(Some(std::slice::from_ref(&today))).unwrap();
        let seen = f.seen();
        assert_eq!(seen.len(), 1);
        // 从最早那轮没结算的收盘时间往前 2 小时, 到现在往后 2 小时; 整天要从 ds 列到 de 后面
        assert_eq!(param(&seen[0], "end_date_min"), crate::api::iso(b - 7200), "{seen:?}");
        let max: i64 = param(&seen[0], "end_date_max").parse::<jiff::Timestamp>().unwrap().as_second();
        assert!((now + 7200..=now + 7205).contains(&max), "{seen:?}");
        assert!(max < de + 300 + 7200 && b - 7200 > ds + 300 - 7200);
        let st = e.open_store().unwrap();
        // 列到的照样存下来, 整天列表的时间不动(一分钟一次的整天列表照常)
        assert_eq!(st.rounds_of(m.key, &today).unwrap().iter().find(|r| r.start_ts == a).map(|r| r.volume), Some(123.0));
        assert_eq!(st.day_status(m.key, &today, now).unwrap().listed_at, now - 20);
        drop(st);
        // 刚看过: 10 秒内不再列
        e.cycle(Some(std::slice::from_ref(&today))).unwrap();
        assert_eq!(f.seen().len(), 1, "10 秒内又列了一次");
        rm_db(&path);
    }

    /// 看板开着时缓存被别的程序改了时区: 停止同步(一个请求也不发)、页面上提示; 改回来就接着同步
    #[test]
    fn stops_syncing_when_the_timezone_changes() {
        let f = Fake::start(|_| Reply::json(json!({"events": []})));
        let db = std::env::temp_dir().join(format!("poly_sync_{}_tz.db", std::process::id()));
        rm_db(&db);
        let m = crate::markets::find("btc-updown-5m").unwrap();
        let clock = Clock::new("Asia/Shanghai").unwrap();
        let e = Engine::new(Arc::new(Client::with_bases(&f.base, &f.base)), db.clone(), clock.clone(), vec![m], 1, 1);
        drop(e.open_store().unwrap());
        drop(Store::open(&db, &Clock::new("UTC").unwrap()).unwrap());
        assert_eq!(e.cycle(None).unwrap(), 0);
        assert!(f.seen().is_empty());
        let n = e.notices();
        assert!(n.len() == 1 && n[0].level == "bad" && n[0].text.contains("UTC"), "{n:?}");
        drop(Store::open(&db, &clock).unwrap());
        e.cycle(None).unwrap();
        assert!(!f.seen().is_empty() && e.notices().is_empty());
        rm_db(&db);
    }

    /// 磁盘剩得不多: 只同步今天、昨天; 快写满了: 一个请求也不发、页面上提示, 命令行报错; 腾出地方自动接着同步
    #[test]
    fn low_disk_stops_history_then_everything() {
        const GB: u64 = 1 << 30;
        let f = Fake::start(|_| Reply::json(json!({"events": []})));
        let db = std::env::temp_dir().join(format!("poly_sync_{}_disk.db", std::process::id()));
        rm_db(&db);
        let m = crate::markets::find("btc-updown-1h").unwrap();
        let clock = Clock::new("Asia/Shanghai").unwrap();
        let free = Arc::new(AtomicU64::new(3 * GB));
        let mut e = Engine::new(Arc::new(Client::with_bases(&f.base, &f.base)), db.clone(), clock.clone(), vec![m], 2, 1);
        let free2 = free.clone();
        e.space = Box::new(move |_| Some((free2.load(Ordering::Relaxed), 5 * GB)));
        let today = clock.today();
        let old = Clock::first_day(&today, 6).unwrap();
        let asked = |e: &Engine| {
            let n = f.seen().len();
            lock(&e.narrow_at).clear();
            e.open_store().unwrap().conn.execute("DELETE FROM days", []).unwrap();
            let r = e.cycle(None);
            assert!(r.is_ok());
            f.seen().len() - n
        };
        e.want(&old, &old);
        assert_eq!((asked(&e), e.notices().len()), (3, 0));
        free.store(GB * 9 / 10, Ordering::Relaxed);
        assert_eq!((asked(&e), e.notices()[0].key.as_str()), (3, "disk-low"));
        free.store(GB / 3, Ordering::Relaxed);
        assert_eq!((asked(&e), e.notices()[0].key.as_str()), (2, "disk-tight"));
        free.store(GB / 20, Ordering::Relaxed);
        assert_eq!((asked(&e), e.notices()[0].level), (0, "bad"));
        assert!(e.notices()[0].text.contains("POLY_KEEP_DAYS") && e.status().disk.unwrap().total == 5 * GB);
        assert!(e.sync_until_done(&[today], false).unwrap_err().contains("磁盘快写满了"));
        free.store(3 * GB, Ordering::Relaxed);
        assert_eq!((asked(&e), e.notices().len()), (3, 0));
        rm_db(&db);
    }

    #[test]
    fn settle_wait_backs_off_for_long_waits() {
        let (now, last_end) = (1_800_000_000, 1_800_003_600);
        // 刚收盘: 10 秒; 收盘 5 分钟还没结算: 1 分钟; 半小时: 5 分钟
        assert_eq!(settle_wait(now, last_end, now - 30), 10);
        assert_eq!(settle_wait(now, last_end, now - 299), 10);
        assert_eq!(settle_wait(now, last_end, now - 300), 60);
        assert_eq!(settle_wait(now, last_end, now - 1800), 300);
        // 这一天最后一轮收盘 6 小时以后: 十分钟
        assert_eq!(settle_wait(now, now - 6 * 3600 - 1, now - 30), 600);
        // 窗口不超出整天的范围
        assert_eq!(narrow_window((100, 900_000), 50_000, 60_000), (50_000 - 7201, 67_200));
        assert_eq!(narrow_window((10_000, 900_000), 12_000, 60_000), (10_000, 67_200));
        assert_eq!(narrow_window((100, 900_000), 800_000, 899_000), (800_000 - 7201, 900_000));
    }

    #[test]
    fn round_fails_tracks_backoff_and_pending_count() {
        let (e, db) = test_engine("http://127.0.0.1:9", "fails");
        let now = 1_800_000_000;
        {
            let mut f = lock(&e.round_fails);
            f.insert("s1".into(), (1, now + 60));
        }
        assert!(e.failed_before("s1"));
        assert!(!e.may_try("s1", now + 10));
        assert!(e.may_try("s1", now + 60));
        assert_eq!(e.pending_fail_count(), 1);
        rm_db(&db);
    }
}
