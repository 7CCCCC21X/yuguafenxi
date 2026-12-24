//! 后台同步: 把新结束、已经结算的轮次的成交拉下来, 算好每个地址的盈亏存进缓存。
//!
//! 先干什么、后干什么、谁来干在 `sync/plan.rs`: 一个线程看着缓存安排, 几个线程领着干。跟着的是今天和昨天, 加上页面上在看的日子。
//! 这个文件里是每一件活具体怎么干(拉一批成交、核对、存下来), 还有给页面看的状态和提示。
//!
//! 另外两个后台线程: 查钱包类型(kinds_forever)、维护缓存(maintain_forever: 清理老数据、按天汇总、写回 WAL)。
//! 磁盘剩得不多时不补以前的日子, 快写满时停止同步(见 disk.rs)。

mod plan;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::ops::Deref;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::api::{Budget, Client, Fill};
use crate::audit::Audit;
use crate::chain::{Kinds, Rpc};
use crate::clock::Clock;
use crate::disk::{Disk, Room};
use crate::live::{Live, LiveErr, LiveRound};
use crate::markets::Market;
use crate::pnl::{aggregate, RoundInfo};
use crate::store::{RoundRow, RoundSave, Store, TzRule, REFETCH_AFTER};

use plan::{Batch, Fail, ListFail, Queue, Retry, Work};

/// 一批最多几轮(接口一次最多 20 个 condition)
const BATCH_ROUNDS: usize = 20;
/// 一批的成交额大概到多少就不再往里加(成交多的轮次单独一批)
const BATCH_VOLUME: f64 = 60_000.0;
/// 收盘后至少等几秒再拉成交(让接口把最后几笔收进去)
const GRACE_SECS: i64 = 20;
/// 成交没对上(见 audit.rs)的轮次先不算数, 过会儿再拉; 等了这么久还没对上才存下来, 标上哪里没对上
const HOLD_SECS: i64 = 900;
/// 刚收盘就一笔成交都没有: 可能是真没人交易, 也可能是接口还没收进去, 等到收盘这么久再认
const EMPTY_WAIT: i64 = 120;
/// 一次最多重查几轮没对上的
const RECHECK_AT_ONCE: usize = 20;
/// 老缓存升级后核对以前的成交: 一次查几轮
const AUDIT_BATCH: usize = 200;
/// 收盘这么久还没结算的轮次不再一直问(页面上看那一天时, 隔几小时会再列一次)
const GIVE_UP_SECS: i64 = 3 * 86_400;
/// 后台一次最多查几个地址的钱包类型
const KIND_SCAN: usize = 500;
/// 页面上看过的日期, 多久没人看就不再跟着; 最多记几个(市场, 日期)
const VIEW_TTL: i64 = 1800;
const VIEW_MAX: usize = 400;
/// 接口一直不通多久、缓存一直写不进去多久、后台多久没有动静, 要在页面上提示
const DOWN_SECS: i64 = 180;
const SAVE_DOWN_SECS: i64 = 60;
/// 连着失败这么久, 顶栏的同步状态才标红(补数据时被限流一两次很平常)
const FAILING_SECS: i64 = 20;
const STUCK_SECS: i64 = 300;
/// 同一个原因的错, 一分钟最多写几条日志
const ERROR_LINES: usize = 3;
/// 磁盘剩得比这还少, 就是一点地方都没有了
const NO_ROOM: u64 = 1 << 20;
/// 连接池里最多留几个连接
const POOL_MAX: usize = 8;
/// 老缓存升级后补算盘前成交额: 一个事务补几轮(一轮几千条逐笔成交, 一批零点几秒)
pub const PRE_BATCH: usize = 300;

/// 锁坏了(拿着锁的线程 panic 了)也接着用: 里面的数据都是能重算的缓存
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 出错信息去掉后面括号里的请求地址(页面上显示用; 日志里是全的)
pub fn short_error(msg: &str) -> &str {
    msg.split(" (http").next().unwrap_or(msg).trim()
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

/// 后台正在做的一件事(页面顶上"同步中 · ……")
#[derive(Debug, Clone, Serialize)]
pub struct Task {
    #[serde(skip)]
    id: u64,
    pub text: String,
    /// 是哪些市场、哪几天的(页面据此说清"同步的是不是当前页")
    pub markets: Vec<String>,
    pub d1: String,
    pub d2: String,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct EngineStatus {
    /// 有活在干、在排着(按名字问结算了没有的不算)
    pub busy: bool,
    pub tasks: Vec<Task>,
    /// 正在做的第一件事(老字段)
    pub task: String,
    pub task_market: String,
    pub task_day: String,
    pub last_error: Option<String>,
    pub last_error_at: i64,
    /// 最近一次安排同步的时间
    pub last_cycle_at: i64,
    /// 列轮次、拉成交的接口最近一次成功的时间
    pub lists_ok_at: i64,
    pub trades_ok_at: i64,
    /// 现在正不通(哪个接口连着失败了 `FAILING_SECS` 秒、中间一次都没成过, 或者存不进缓存); 偶尔一次出错、已经恢复的不算
    pub failing: bool,
    pub requests: u64,
    pub days: Vec<String>,
    pub notices: Vec<Notice>,
    pub disk: Option<Disk>,
}

/// 命令行同步完的情况
#[derive(Debug, Default)]
pub struct Synced {
    /// 拉了几轮的成交
    pub rounds: usize,
    /// 没同步成的, 一条一句
    pub failed: Vec<String>,
    /// 刚收盘、成交还没对上的几轮(先不算数)
    pub held: usize,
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
            // 还在事务里的(出错没收尾)、只读打开的(磁盘写满时)不要了
            if s.conn.is_autocommit() && !s.look_only() {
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
    /// 命令行: 接口不通时多试几次(后台同步试几次不行先干别的, 过会儿再来)
    pub patient: bool,
    /// 缓存的时区和现在的不一样时怎么办(看板启动时改缓存; 命令行默认报错)
    pub tz_rule: TzRule,
    /// 别的程序把缓存改成了另一个时区(记着是哪个): 停止同步, 页面上提示
    other_tz: Mutex<Option<String>>,
    /// 磁盘还剩多少(同步前、维护时各看一次)
    disk: Mutex<Option<Disk>>,
    /// 磁盘写满了, 老缓存升级不了: 现在只能看以前的数据
    look_only: AtomicBool,
    /// 测试用: 装作磁盘写满了, 升级不了
    #[cfg(test)]
    pub jammed: AtomicBool,
    space: SpaceFn,
    /// 页面上在看的(市场, 日期) → 最后一次有人看的时间; 市场是空的 = "全部市场"页
    views: Mutex<BTreeMap<(&'static str, String), i64>>,
    /// 正在做的事、下一件的编号
    tasks: Mutex<Vec<Task>>,
    task_seq: AtomicU64,
    /// 最近一次出错(时间, 说明)
    last_error: Mutex<Option<(i64, String)>>,
    /// 出错的原因 → (这一分钟从什么时候算起, 出了几次): 同样的错不一直写日志
    error_log: Mutex<HashMap<String, (i64, usize)>>,
    /// 缓存从什么时候起一直写不进去(0 = 写得进去)、为什么
    save_health: Mutex<(i64, String)>,
    /// 最近一次安排同步的时间(0 = 后台没在跑)
    planned_at: AtomicI64,
    workers: usize,
    stop: AtomicBool,
    wake: (Mutex<bool>, std::sync::Condvar),
    stop_wake: (Mutex<bool>, std::sync::Condvar),
    /// 单轮页现拉的成交
    pub live: Live,
    /// 查钱包类型用的 Polygon RPC(None = 不查)
    pub rpc: Option<Rpc>,
    /// 查过的钱包类型(地址 → 类型), 第一次用时从缓存读
    kinds: RwLock<Option<Arc<Kinds>>>,
    /// 页面上现查没查出来的地址 → 时间(10 分钟内不再现查)
    kind_misses: Mutex<HashMap<String, i64>>,
    /// 排好的活(见 plan.rs)
    queue: Queue,
    /// 拉成交失败、拉到了但没对上的轮次, 没列成的(市场, 日期): 什么时候再试
    round_fails: Mutex<HashMap<String, Retry>>,
    list_fails: Mutex<HashMap<(&'static str, String), ListFail>>,
    /// 成交接口断着(通了要把没拉成的马上补上)
    trades_out: AtomicBool,
    /// 按名字问过的轮次(结算了没有、成交额) → 上次问的时间; 平台让等的话, 什么时候以后再问
    asked_at: Mutex<HashMap<String, i64>>,
    ask_after: AtomicI64,
    /// 页面上在看的以前的日子, 现在没活可干的 → 什么时候再看
    quiet: Mutex<HashMap<(&'static str, String), i64>>,
    /// 说过"轮次比平常少"的(市场 日期), 不重复写日志
    said: Mutex<HashSet<String>>,
    pool: Mutex<Vec<Store>>,
    /// 建表、升级做过了没有
    ready: AtomicBool,
}

/// 新拉到的一轮成交怎么办
#[derive(Debug, Clone, Copy, PartialEq)]
enum Take {
    /// 存下来
    Save,
    /// 接着用原来存的
    Keep,
    /// 先不动, 过会儿再拉一次
    Hold,
}

/// 一轮新拉到 `n` 笔成交, 核对过没问题(`ok`)或者没对上: 存、留着原来的、还是先等等。`r` 是缓存里现在的样子, `taped` 是原来存的有没有逐笔成交。
/// `since` 是从什么时候起没对上的(命令行记不住上一次, 给收盘时间): 接口偶尔有几分钟给的是空的、少一截的,
/// 补拉以前的轮次时碰上了也一样要等等再看, 不能因为收盘早就当真
fn judge(r: &RoundRow, ok: bool, n: i64, taped: bool, since: i64, now: i64) -> Take {
    let settled = if r.fetched { r.end_ts + REFETCH_AFTER } else { r.end_ts };
    let waited = now >= since.max(settled) + HOLD_SECS;
    if !r.fetched {
        return match ok {
            false if !waited => Take::Hold,
            // 刚收盘就一笔都没有: 可能是真没人交易, 也可能是接口还没收进去
            true if n == 0 && now < r.end_ts + EMPTY_WAIT => Take::Hold,
            _ => Take::Save,
        };
    }
    let old_ok = r.flaw.is_empty();
    if old_ok && !ok && !waited {
        return Take::Hold;
    }
    if !taped {
        // 统计过、只是没有逐笔成交(很老的版本存的, 或者存的坏了), 要重新拉一份: 拉到的比原来统计的少就先不换,
        // 除非和平台记的成交额对得上
        let better = n >= r.fills || (ok && r.volume > 0.0);
        return if better && (ok || waited) { Take::Save } else { Take::Hold };
    }
    // 只有一份对得上就用那份, 不然用成交多的
    let keep = if old_ok != ok { old_ok } else { n < r.fills };
    if keep {
        Take::Keep
    } else {
        Take::Save
    }
}

/// 拉一批的结果
struct Fetched {
    /// 处理好了几轮
    done: usize,
    /// 没对上、先不算数的轮次(slug)
    held: Vec<String>,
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
            patient: false,
            tz_rule: TzRule::Rewrite,
            other_tz: Mutex::new(None),
            disk: Mutex::new(None),
            look_only: AtomicBool::new(false),
            #[cfg(test)]
            jammed: AtomicBool::new(false),
            space: Box::new(crate::disk::space),
            views: Mutex::default(),
            tasks: Mutex::default(),
            task_seq: AtomicU64::new(1),
            last_error: Mutex::default(),
            error_log: Mutex::default(),
            save_health: Mutex::default(),
            planned_at: AtomicI64::new(0),
            workers: workers.clamp(1, 16),
            stop: AtomicBool::new(false),
            wake: (Mutex::new(false), std::sync::Condvar::new()),
            stop_wake: (Mutex::<bool>::new(false), std::sync::Condvar::new()),
            live: Live::new(4),
            rpc: None,
            kinds: RwLock::new(None),
            kind_misses: Mutex::new(HashMap::new()),
            queue: Queue::default(),
            round_fails: Mutex::default(),
            list_fails: Mutex::default(),
            trades_out: AtomicBool::new(false),
            asked_at: Mutex::default(),
            ask_after: AtomicI64::new(0),
            quiet: Mutex::default(),
            said: Mutex::default(),
            pool: Mutex::new(Vec::new()),
            ready: AtomicBool::new(false),
        }
    }

    /// 借一个缓存连接(第一次打开时建表、升级; 之后的连接直接复用)
    pub fn open_store(&self) -> Result<Pooled<'_>, String> {
        if let Some(s) = lock(&self.pool).pop() {
            return Ok(Pooled { store: Some(s), pool: &self.pool });
        }
        let s = if self.ready.load(Ordering::Acquire) { Store::open_fast(&self.db_path) } else { self.first_open() };
        s.map(|s| Pooled { store: Some(s), pool: &self.pool }).map_err(|e| {
            // 一点地方都没有时 SQLite 只报一句 disk I/O error, 看不出是怎么回事
            let why = match self.space_left() {
                Some((free, total)) if free < NO_ROOM => format!("。磁盘写满了(一共 {}, 只剩 {} KB), 请先给卷扩容", crate::disk::size(total), free >> 10),
                _ => String::new(),
            };
            format!("打不开缓存 {}: {e}{why}", self.db_path.display())
        })
    }

    /// 建表、升级。磁盘写满了升级不了的话先只读打开: 以前的数据照样能看, 腾出地方以后下一次打开就升级好了
    fn first_open(&self) -> rusqlite::Result<Store> {
        let no_room = || self.space_left().is_some_and(|(free, _)| free < NO_ROOM);
        // 已经知道写满了、还没腾出地方: 不用每次都去试(一堆请求会排队等写锁)
        if self.look_only.load(Ordering::Acquire) && no_room() {
            return Store::open_look_only(&self.db_path, &self.clock);
        }
        let open = || {
            #[cfg(test)]
            if self.jammed.load(Ordering::Acquire) {
                return Err(crate::store::disk_full());
            }
            Store::open_opts(&self.db_path, &self.clock, if self.offline { TzRule::Refuse } else { self.tz_rule })
        };
        match open() {
            Ok(s) => {
                self.ready.store(true, Ordering::Release);
                if self.look_only.swap(false, Ordering::AcqRel) {
                    crate::log_ts("磁盘", "腾出地方了, 缓存升级好了, 接着同步");
                }
                Ok(s)
            }
            Err(e) if crate::store::is_full(&e) || no_room() => {
                let s = Store::open_look_only(&self.db_path, &self.clock).map_err(|_| e)?;
                if !self.look_only.swap(true, Ordering::AcqRel) {
                    crate::log_ts("磁盘", "写满了, 缓存升级要写的一点点也写不进去: 先只能看以前的数据, 腾出地方(给卷扩容)以后自动升级、接着同步");
                }
                Ok(s)
            }
            Err(e) => Err(e),
        }
    }

    pub fn status(&self) -> EngineStatus {
        let tasks = lock(&self.tasks).clone();
        let first = tasks.first().cloned();
        let (lists, trades) = self.client.health();
        let err = lock(&self.last_error).clone();
        EngineStatus {
            busy: self.queue.busy(),
            task: first.as_ref().map(|t| t.text.clone()).unwrap_or_default(),
            task_market: first.as_ref().and_then(|t| t.markets.first().cloned()).unwrap_or_default(),
            task_day: first.map(|t| t.d2).unwrap_or_default(),
            tasks,
            last_error_at: err.as_ref().map_or(0, |e| e.0),
            last_error: err.map(|e| e.1),
            last_cycle_at: self.planned_at.load(Ordering::Relaxed),
            lists_ok_at: lists.ok_at,
            trades_ok_at: trades.ok_at,
            failing: self.failing(Clock::now()),
            requests: self.client.requests.load(Ordering::Relaxed),
            days: self.days(),
            notices: self.notices(),
            disk: *lock(&self.disk),
        }
    }

    /// 现在正不通(见 `EngineStatus::failing`)
    fn failing(&self, now: i64) -> bool {
        let (lists, trades) = self.client.health();
        let unsaved = lock(&self.save_health).0;
        !self.offline && (lists.down(now, FAILING_SECS) || trades.down(now, FAILING_SECS) || (unsaved > 0 && now - unsaved >= FAILING_SECS))
    }

    /// 看板管的市场里叫这个名字的
    pub fn market(&self, key: &str) -> Option<&'static Market> {
        self.markets.iter().copied().find(|m| m.key == key)
    }

    /// 这个市场在 [d1, d2] 里有哪天一直列不出轮次: (从什么时候起, 为什么)
    pub fn list_trouble(&self, market: &str, d1: &str, d2: &str) -> Option<(i64, String)> {
        let f = lock(&self.list_fails);
        f.iter().filter(|((m, d), x)| *m == market && x.n >= 2 && (d1..=d2).contains(&d.as_str())).map(|(_, x)| (x.since, x.err.clone())).min()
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
        if self.look_only.load(Ordering::Acquire) {
            let disk = lock(&self.disk).map(|d| format!("{}: ", d.describe())).unwrap_or_default();
            out.push(Notice {
                key: "disk-jammed".into(),
                level: "bad",
                text: format!("{disk}写满了, 缓存升级不了, 现在只能看以前的数据, 新的进不来。请先给卷扩容, 有地方了会自动升级、接着同步。以后不想再写满, 可以设 POLY_KEEP_DAYS 只留最近几天(比如 14)。"),
            });
        } else if let Some(d) = lock(&self.disk).filter(|_| !self.offline) {
            // 只看缓存时不会再涨, 不用提醒
            let what = match d.room() {
                Room::Plenty => None,
                Room::Low => Some(("disk-low", "warn", "剩得不多了: 全部市场以前的日子先不补(单个市场的照补), 今天、昨天的照常同步。")),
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
        if !self.offline {
            out.extend(self.stalled(Clock::now()));
        }
        out.extend(self.client.retiring().iter().map(|r| Notice {
            key: format!("retiring {}", r.path),
            level: "warn",
            text: format!("{r}。停用以后看板会停更, 请留意更新程序。"),
        }));
        out
    }

    /// 数据停更了没有: 接口一直不通、缓存写不进去、后台没有动静
    fn stalled(&self, now: i64) -> Vec<Notice> {
        let bad = |key: &str, text: String| Notice { key: key.into(), level: "bad", text };
        let mut out = Vec::new();
        let (lists, trades) = self.client.health();
        for (h, key, what, so) in [
            (&lists, "list-down", "列轮次、查结算的接口", "新收盘的轮次进不来"),
            (&trades, "trades-down", "成交接口", "新结算的轮次统计不了"),
        ] {
            if h.down(now, DOWN_SECS) {
                let at = self.clock.short(h.bad_since);
                out.push(bad(key, format!("从 {at} 起 Polymarket 的{what}一直没拿到数据, {so}, 页面上的数停在那前后。后台会一直重试, 通了自动补上。最近一次出错: {}", short_error(&h.err))));
            }
        }
        let (since, err) = lock(&self.save_health).clone();
        if since > 0 && now - since >= SAVE_DOWN_SECS {
            out.push(bad("save-down", format!("从 {} 起新数据一直存不进缓存, 页面上的数停在那前后。后台会一直重试。最近一次出错: {err}", self.clock.short(since))));
        }
        // 单个市场列不出轮次, 看它的时候会说; 今天的轮次一半以上的市场都列不出来(比如平台改了名), 就是停更了
        let today = self.clock.day_of(now);
        let blind: Vec<(i64, String)> = lock(&self.list_fails).iter().filter(|((_, d), x)| *d == today && x.n >= 2 && now - x.since >= DOWN_SECS).map(|(_, x)| (x.since, x.err.clone())).collect();
        if blind.len() * 2 > self.markets.len() && out.is_empty() {
            if let Some((since, err)) = blind.iter().min() {
                out.push(bad("rounds-missing", format!("从 {} 起 {} 个市场列不出今天的轮次, 新收盘的进不来。后台会一直重试。最近一次出错: {err}", self.clock.short(*since), blind.len())));
            }
        }
        let at = self.planned_at.load(Ordering::Relaxed);
        if at > 0 && now - at >= STUCK_SECS && !self.stop.load(Ordering::Acquire) {
            let why = lock(&self.last_error).as_ref().filter(|e| e.0 >= at).map(|e| format!("最近一次出错: {}。", e.1)).unwrap_or_default();
            out.push(bad("sync-stuck", format!("后台同步从 {} 起没有动静, 页面上的数可能停在那前后。{why}一直这样的话请重启看板。", self.clock.short(at))));
        }
        out
    }

    /// 测试用: 装作停更了(缓存被别的时区的程序改过)
    #[cfg(test)]
    pub fn fake_stall(&self, on: bool) {
        *lock(&self.other_tz) = on.then(|| "UTC".to_string());
    }

    /// 缓存所在的磁盘(卷): (还剩多少, 一共多大)
    fn space_left(&self) -> Option<(u64, u64)> {
        // 不带目录的文件名: 看当前目录
        (self.space)(self.db_path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new(".")))
    }

    /// 看一眼磁盘还剩多少, 记下来给页面用; 看不到的系统按够用算
    fn check_disk(&self, store: &Store) -> Room {
        let Some((free, total)) = self.space_left() else { return Room::Plenty };
        let d = Disk { db: crate::disk::db_size(&self.db_path), spare: store.spare_bytes().unwrap_or(0), free, total };
        let before = lock(&self.disk).replace(d).map(|d| d.room()).unwrap_or(Room::Plenty);
        let room = d.room();
        if room != before {
            let what = match room {
                Room::Plenty => "够用了",
                Room::Low => "剩得不多了, 全部市场以前的日子先不补",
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

    /// 开始干一件活: 记下来给页面看, 返回编号(按名字问的一直都有, 不显示)
    fn start_task(&self, w: &Work, text: &str) -> u64 {
        let (markets, days): (BTreeSet<&str>, BTreeSet<&str>) = match w {
            Work::Ask(_) => return 0,
            Work::List { market, days } => ([market.key].into(), days.iter().map(String::as_str).collect()),
            Work::Fetch(b) => b.rounds.iter().map(|r| (r.market.as_str(), r.day.as_str())).unzip(),
        };
        let id = self.task_seq.fetch_add(1, Ordering::Relaxed);
        lock(&self.tasks).push(Task {
            id,
            text: text.to_string(),
            markets: markets.iter().map(|m| m.to_string()).collect(),
            d1: days.first().map(|d| d.to_string()).unwrap_or_default(),
            d2: days.last().map(|d| d.to_string()).unwrap_or_default(),
        });
        id
    }

    fn end_task(&self, id: u64) {
        lock(&self.tasks).retain(|t| t.id != id);
    }

    /// 出错了: 页面上显示最近一次, 写日志。同一个原因一分钟最多写 `ERROR_LINES` 条(接口不通时每个市场都会报一遍), 多出来的只记个数
    fn set_error(&self, what: &str, why: &str) {
        let now = Clock::now();
        let brief = short_error(why);
        *lock(&self.last_error) = Some((now, format!("{what}: {brief}")));
        let more = {
            let mut seen = lock(&self.error_log);
            if seen.len() > 1000 {
                seen.retain(|_, (at, _)| now - *at < 600);
            }
            let (at, n) = seen.entry(brief.to_string()).or_insert((now, 0));
            let more = if now - *at >= 60 {
                let more = n.saturating_sub(ERROR_LINES);
                (*at, *n) = (now, 0);
                more
            } else {
                0
            };
            *n += 1;
            if *n > ERROR_LINES {
                return;
            }
            more
        };
        let tail = if more > 0 { format!("; 同样的错之前还有 {more} 次没写出来") } else { String::new() };
        crate::log_ts("同步", &format!("{what}: {why}{tail}"));
    }

    /// 写缓存成没成都记下来(一直写不进去要在页面上提示), 错误写成文字
    fn saved<T>(&self, r: rusqlite::Result<T>) -> Result<T, String> {
        let mut h = lock(&self.save_health);
        match r {
            Ok(v) => {
                *h = (0, String::new());
                Ok(v)
            }
            Err(e) => {
                if h.0 == 0 {
                    h.0 = Clock::now();
                }
                h.1 = e.to_string();
                Err(format!("写缓存出错: {e}"))
            }
        }
    }

    /// 后台、命令行的请求试几次、等多久
    fn budget(&self) -> Budget {
        if self.patient {
            Budget::patient()
        } else {
            Budget::sync()
        }
    }

    /// 往回看 n 天的, 不超过缓存要留的天数(再早的拉了也会被清理掉)
    fn kept(&self, n: u32) -> u32 {
        if self.keep_days > 0 {
            n.min(self.keep_days)
        } else {
            n
        }
    }

    /// 要跟着的日期: 今天往前 backfill 天, 加上页面上最近半小时看过的(新的在前)
    pub fn days(&self) -> Vec<String> {
        let today = self.clock.today();
        let first = Clock::first_day(&today, self.kept(self.backfill)).unwrap_or_else(|| today.clone());
        let mut set: BTreeSet<String> = Clock::days_between(&first, &today).into_iter().collect();
        let now = Clock::now();
        set.extend(lock(&self.views).iter().filter(|(_, at)| now - **at < VIEW_TTL).map(|((_, d), _)| d.clone()));
        set.into_iter().rev().collect()
    }

    /// 以前的日子最早自动补到哪天: 最近 90 天, 而且在缓存要留的那几天里(再早的拉了也会被清理掉)
    pub fn first_day(&self) -> String {
        let today = self.clock.today();
        Clock::first_day(&today, self.kept(90)).unwrap_or(today)
    }

    /// 页面要看 `market`(None = 全部市场)的 [d1, d2]: 记下来, 后台把没统计的补上(半小时没人看就不补了; 只自动补最近 90 天、缓存要留的那几天)
    pub fn want(&self, market: Option<&'static Market>, d1: &str, d2: &str) {
        let today = self.clock.today();
        let floor = self.first_day();
        let now = Clock::now();
        let key = market.map_or("", |m| m.key);
        let mut added = false;
        {
            let mut v = lock(&self.views);
            v.retain(|_, at| now - *at < VIEW_TTL);
            for d in Clock::days_between(d1, d2) {
                if (floor.as_str()..=today.as_str()).contains(&d.as_str()) && v.insert((key, d), now).is_none() {
                    added = true;
                }
            }
            // 别越攒越多: 先丢最久没人看的
            if v.len() > VIEW_MAX {
                let mut at: Vec<i64> = v.values().copied().collect();
                at.sort_unstable();
                let keep = at[at.len() - VIEW_MAX];
                v.retain(|_, t| *t >= keep);
            }
        }
        if added {
            self.poke();
        }
    }

    /// 页面上在看的(市场, 日期): 专门在看的市场在前, 再是"全部市场"页的(`with_all`); 都是新的日子在前
    fn viewed(&self, now: i64, with_all: bool) -> Vec<(&'static Market, String)> {
        let v = lock(&self.views);
        let mut one: Vec<(&'static Market, String)> = Vec::new();
        let mut all: Vec<&String> = Vec::new();
        for ((key, day), _) in v.iter().filter(|(_, at)| now - **at < VIEW_TTL) {
            if key.is_empty() {
                all.push(day);
            } else {
                one.extend(self.market(key).map(|m| (m, day.clone())));
            }
        }
        one.sort_by(|a, b| b.1.cmp(&a.1));
        for d in all.iter().rev().filter(|_| with_all) {
            one.extend(self.markets.iter().map(|m| (*m, d.to_string())));
        }
        one
    }

    fn is_viewed(&self, m: &Market, day: &str, now: i64) -> bool {
        let v = lock(&self.views);
        [m.key, ""].iter().any(|k| v.get(&(*k, day.to_string())).is_some_and(|at| now - at < VIEW_TTL))
    }

    /// 页面上专门在看的市场(不含"全部市场"页)
    fn markets_in_view(&self, now: i64) -> HashSet<&'static str> {
        lock(&self.views).iter().filter(|((k, _), at)| !k.is_empty() && now - **at < VIEW_TTL).map(|((k, _), _)| *k).collect()
    }

    pub fn poke(&self) {
        let (lk, cv) = &self.wake;
        *lock(lk) = true;
        cv.notify_all();
    }

    /// 收工: 在等重试的请求马上醒, 干着的活干完手上这一步就停
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Release);
        self.client.shutdown();
        self.queue.close();
        self.poke();
        let (lk, cv) = &self.stop_wake;
        *lock(lk) = true;
        cv.notify_all();
    }

    /// 退出前把 WAL 写回主库(没写成也不丢数据, 下次打开会接着写回)
    pub fn checkpoint(&self) {
        if let Err(e) = self.open_store().and_then(|st| st.checkpoint().map_err(|e| e.to_string())) {
            crate::log_ts("缓存", &format!("写回 WAL 失败(不丢数据, 下次打开会接着写回): {e}"));
        }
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

    /// 维护缓存(单独一个线程; 只看缓存时也跑): 清理老数据、统计完的日子按天汇总、老缓存升级后补算盘前成交额、空闲时把 WAL 写回主库。
    /// 每一步单独算: 一步出错不耽误后面的。清理排在最前面, 磁盘快满时靠它腾地方
    pub fn maintain_forever(self: Arc<Self>) {
        let mut last_hourly = 0i64;
        let mut last_ckpt = 0i64;
        // 老版本存的轮次没核对过成交: 开起来以后从头查一遍 (查到哪了, 查了几轮, 几轮没对上); None = 查完了
        let mut audit = Some((0i64, 0usize, 0usize));
        while !self.stop.load(Ordering::Acquire) {
            let now = Clock::now();
            let mut ok = true;
            let mut room = Room::Plenty;
            let mut look_only = false;
            ok &= self.upkeep("看磁盘", |st| {
                (room, look_only) = (self.check_disk(st), st.look_only());
                Ok(())
            });
            if look_only {
                // 磁盘写满了, 什么都写不进去: 等腾出地方
                if !self.pause(10) {
                    return;
                }
                continue;
            }
            let hourly = now - last_hourly >= 3600;
            if hourly {
                last_hourly = now;
            }
            // 只看缓存时不删: 删了也没法再拉回来
            if hourly && self.keep_days > 0 && !self.offline {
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
                ok &= self.upkeep("核对以前的成交", |st| {
                    let Some((after, n, bad)) = audit else { return Ok(()) };
                    let (last, n1, bad1) = st.audit_old(after, AUDIT_BATCH).map_err(|e| e.to_string())?;
                    let (n, bad) = (n + n1, bad + bad1);
                    audit = (last > 0).then_some((last, n, bad));
                    if last == 0 && n > 0 {
                        let tail = if bad > 0 { "这几轮会重新拉一遍" } else { "都对得上" };
                        crate::log_ts("缓存", &format!("以前存的成交核对完了: {n} 轮里 {bad} 轮没对上, {tail}"));
                    }
                    more |= last > 0;
                    Ok(())
                });
            }
            let idle = !self.queue.busy();
            if now - last_ckpt >= if idle { 60 } else { 120 } {
                last_ckpt = now;
                // 有人在读时写不回来很平常(返回"忙", 不算出错), 下次再说
                self.upkeep("写回 WAL", |st| {
                    let r = if idle { st.checkpoint() } else { st.checkpoint_passive() };
                    r.map(|_| ()).map_err(|e| e.to_string())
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

    /// 只留最近 keep_days 天(页面正在看的、还有轮次没收盘的不删)
    fn prune(&self, st: &Store) -> Result<(), String> {
        if !self.same_tz(st)? {
            return Ok(());
        }
        let Some(first) = Clock::first_day(&self.clock.today(), self.keep_days) else { return Ok(()) };
        let Some((opened, _)) = self.clock.bounds(&first) else { return Ok(()) };
        let n = st.prune_before(&first, opened, &self.days(), &|| self.stop.load(Ordering::Acquire)).map_err(|e| e.to_string())?;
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
    pub fn wallet_kinds(&self) -> Arc<Kinds> {
        if let Some(m) = self.kinds.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
            return m.clone();
        }
        // 双重检查写锁读库, 消除与 remember_kinds() 的并发丢失竞态
        let mut w = self.kinds.write().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = w.as_ref() {
            return m.clone();
        }
        match self.open_store().and_then(|st| st.wallet_kinds().map_err(|e| e.to_string())) {
            Ok(m) => w.get_or_insert(Arc::new(m)).clone(),
            Err(e) => {
                // 页面照常出, 只是先不带钱包类型; 下次再读
                self.set_error("读钱包类型", &e);
                Arc::default()
            }
        }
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
                for (wl, k) in found {
                    m.insert(wl, k);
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
                    crate::log_ts("钱包类型", &e);
                    (30 * fails as u64).min(600)
                }
                Err(p) => {
                    fails += 1;
                    queue.clear();
                    crate::log_ts("钱包类型", &format!("出了意外(已恢复): {}", panic_text(&*p)));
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
            if store.look_only() {
                return Ok(());
            }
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
            let done: HashSet<&str> = found.iter().map(|(w, _)| w.as_str()).collect();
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
        let done: HashSet<&str> = found.iter().map(|(w, _)| w.as_str()).collect();
        let mut all = found.clone();
        all.extend(chunk.iter().filter(|w| !done.contains(w.as_str())).map(|w| (w.clone(), "error")));
        self.remember_kinds(&store, &all)
    }

    /// 页面上要显示的地址里还没查过的, 马上查(最多 50 个, 保留输入顺序优先; 超时短、不重试; 查不了的 10 分钟内不再现查)
    pub fn kinds_now(&self, wallets: &[&str]) -> Arc<Kinds> {
        let known = self.wallet_kinds();
        let Some(rpc) = self.rpc.as_ref() else { return known };
        let now = Clock::now();
        let todo: Vec<String> = {
            let mut miss = lock(&self.kind_misses);
            if miss.len() >= 5000 {
                miss.retain(|_, at| now - *at < 600);
            }
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for w in wallets {
                if !crate::web::is_address(w) {
                    continue;
                }
                let wl = w.to_ascii_lowercase();
                if known.get(&wl).is_some() || miss.get(&wl).map(|at| now - *at < 600).unwrap_or(false) || !seen.insert(wl.clone()) {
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
            crate::log_ts("钱包类型", &format!("现查失败: {e}"));
        }
        {
            let got: HashSet<&str> = found.iter().map(|(w, _)| w.as_str()).collect();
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
            crate::log_ts("钱包类型", &e);
        }
        self.wallet_kinds()
    }

    /// 只同步某些天、某些市场, 做完为止(命令行用)
    pub fn sync_until_done(&self, days: &[String], progress: bool) -> Result<Synced, String> {
        let said = Mutex::new(Instant::now());
        let rounds = self.drain(Some(days), &|n| {
            let mut at = lock(&said);
            if progress && at.elapsed() >= Duration::from_secs(1) {
                *at = Instant::now();
                eprintln!("  已拉 {n} 轮 ……");
            }
        })?;
        let mut out = Synced { rounds, ..Synced::default() };
        let mut lists: BTreeMap<&str, (usize, String)> = BTreeMap::new();
        for ((m, _), f) in lock(&self.list_fails).iter() {
            let x = lists.entry(m).or_insert((0, f.err.clone()));
            x.0 += 1;
        }
        for (m, (n, err)) in lists {
            out.failed.push(format!("{} 有 {n} 天的轮次没列出来: {err}", self.market(m).map_or(m, |m| m.label)));
        }
        let f = lock(&self.round_fails);
        out.held = f.values().filter(|r| r.held).count();
        let lost = f.len() - out.held;
        if lost > 0 {
            let why = lock(&self.last_error).as_ref().map(|e| format!("(最近一次出错: {})", e.1)).unwrap_or_default();
            out.failed.push(format!("{lost} 轮的成交没拉下来{why}"));
        }
        Ok(out)
    }

    /// 拉一批轮次的成交: 先核对(见 audit.rs), 对上了才算数。没对上的先不存, 过会儿再拉; 等了 HOLD_SECS 还没对上的才存下来、标上哪里没对上(见 judge)
    fn fetch_batch(&self, store: &Store, batch: &Batch) -> Result<Fetched, Fail> {
        let conds: Vec<&str> = batch.rounds.iter().map(|r| r.condition_id.as_str()).collect();
        let trades = self.client.fills_of_conditions(&conds, &self.budget())?;
        let now = Clock::now();
        // 排队、拉成交的这一会儿, 别的线程可能刚重列过: 成交额、结算价、有没有对上都按现在的算(这时候被清理掉的不管了)
        let mut rounds: Vec<RoundRow> = Vec::with_capacity(batch.rounds.len());
        for r in &batch.rounds {
            rounds.extend(store.round(&r.slug).map_err(|e| format!("读缓存出错: {e}"))?);
        }
        let infos: HashMap<String, RoundInfo> = rounds
            .iter()
            .map(|r| (r.condition_id.clone(), RoundInfo { slug: r.slug.clone(), fee_rate: r.fee_rate, fee_exp: r.fee_exp, start_ts: r.start_ts, end_ts: r.end_ts }))
            .collect();
        let pos = aggregate(&trades.fills, &infos);
        let mut names: HashMap<String, String> = HashMap::new();
        for f in &trades.fills {
            if !f.name.is_empty() {
                names.entry(f.wallet.clone()).or_insert_with(|| f.name.clone());
            }
        }
        let mut by_cond: HashMap<&str, Vec<&Fill>> = HashMap::new();
        for f in &trades.fills {
            by_cond.entry(f.condition_id.as_str()).or_default().push(f);
        }
        let mut by_slug: HashMap<&str, Vec<crate::pnl::Pos>> = HashMap::new();
        for p in pos {
            // slug 来自 infos, 一定在这一批里
            if let Some(r) = rounds.iter().find(|r| r.slug == p.slug) {
                by_slug.entry(r.slug.as_str()).or_default().push(p);
            }
        }
        let mut saves = Vec::new();
        let mut held = Vec::new();
        // 存着的不用动的: 新拉的和存着的一样(带核对结果), 或者新拉的还不如存着的
        let mut same: Vec<(&str, Option<Audit>)> = Vec::new();
        for r in &rounds {
            let Some(pay) = r.pay() else { continue };
            let these = by_cond.remove(r.condition_id.as_str()).unwrap_or_default();
            let n = these.len() as i64;
            let mut audit = crate::audit::check(&these, r.volume, trades.lost_in(&r.condition_id));
            if r.fee_rate < 0.0 {
                audit.add("Polymarket 没写手续费率, 盈亏里没扣手续费");
            }
            if n == 0 && r.fills > 0 && audit.ok() {
                audit.add("以前拉到过成交, 这次一笔也没有");
            }
            let old_tape = if r.fetched { store.tape(&r.slug).ok().flatten() } else { None };
            let since = if self.patient { r.end_ts } else { self.held_since(&r.slug).unwrap_or(now) };
            match judge(r, audit.ok(), n, old_tape.is_some(), since, now) {
                Take::Save => {}
                Take::Keep => {
                    same.push((&r.slug, None));
                    continue;
                }
                Take::Hold => {
                    if !audit.ok() && !self.failed_before(&r.slug) {
                        crate::log_ts("同步", &format!("{} 的成交没对上, 先不算数, 过会儿再拉: {}", r.slug, audit.flaw));
                    }
                    held.push(r.slug.clone());
                    continue;
                }
            }
            let tape = crate::tape::encode(&these, r.start_ts);
            if let Some(old) = &old_tape {
                if n == r.fills && *old == tape {
                    same.push((&r.slug, Some(audit)));
                    continue;
                }
                let what = if n == r.fills { "笔数没变、内容变了".to_string() } else { format!("从 {} 笔变成 {n} 笔", r.fills) };
                crate::log_ts("同步", &format!("补抓 {}: 成交{what}, 重新统计", r.slug));
            }
            if !audit.ok() {
                crate::log_ts("同步", &format!("{} 的成交没对上, 先这样统计, 页面上标着: {}", r.slug, audit.flaw));
            }
            saves.push(RoundSave { slug: &r.slug, pay, basis: r.basis(), pos: by_slug.remove(r.slug.as_str()).unwrap_or_default(), fills: these.len(), tape, audit });
        }
        if !saves.is_empty() {
            let renamed = self.saved(store.save_rounds(&saves, &names))?;
            if renamed > 0 {
                self.names_ver.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.saved(store.mark_checked(&same.iter().map(|(s, a)| (*s, a.as_ref())).collect::<Vec<_>>()))?;
        Ok(Fetched { done: batch.rounds.len() - held.len(), held })
    }

    /// 一轮的逐笔成交(单轮页用, 后台还没统计的轮次): 直接问接口, 核对一下
    pub fn round_fills(&self, r: &RoundRow) -> Result<Arc<LiveRound>, LiveErr> {
        self.live.round(&r.condition_id, r.pay().is_some(), || {
            let got = self.client.fills_of_conditions(&[&r.condition_id], &Budget::page()).map_err(|e| e.to_string())?;
            let lost = got.lost_total();
            let mut fills = got.fills;
            fills.sort_by(|a, b| a.ts.cmp(&b.ts).then(a.tx.cmp(&b.tx)));
            let flaw = crate::audit::check(&fills.iter().collect::<Vec<_>>(), r.volume, lost).flaw;
            Ok(LiveRound { fills, flaw })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{asked_slugs, event, param, trade, trades_reply, Fake, Reply, WA, WB, WC};
    use crate::markets::find;
    use serde_json::{json, Value};
    use std::path::Path;

    /// 测试用的缓存文件, 用完连 -wal、-shm 一起删
    struct Tmp(PathBuf);
    impl Tmp {
        fn new(name: &str) -> Tmp {
            let t = Tmp(std::env::temp_dir().join(format!("poly_sync_{}_{name}.db", std::process::id())));
            t.clean();
            t
        }
        fn clean(&self) {
            for tail in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{tail}", self.0.display()));
            }
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            self.clean();
        }
    }

    fn engine_at(gamma: &str, data: &str, db: &Path, markets: &[&str], clock: Clock) -> Engine {
        let ms = markets.iter().map(|k| find(k).unwrap()).collect();
        let mut e = Engine::new(Arc::new(Client::with_bases(gamma, data)), db.to_path_buf(), clock, ms, 1, 2);
        // 不看跑测试的这台机器的磁盘: 剩得少的机器上会多出一条提示
        e.space = Box::new(|_| Some((50 << 30, 100 << 30)));
        e
    }

    fn beijing() -> Clock {
        Clock::new("Asia/Shanghai").unwrap()
    }

    /// 跑到没有现在就能干的活为止; 返回处理好了几轮成交
    fn run(e: &Engine, only: Option<&[String]>) -> usize {
        e.drain(only, &|_| {}).unwrap()
    }

    /// 这一轮的成交: 吃单买 100 Up @0.6, 一个挂单方卖 40 Up, 另一个挂单方买 60 Down @0.4
    fn trades_of(slug: &str, at: i64) -> Vec<Value> {
        trade(slug, at, &[(WA, "BUY", 0, 100.0, 0.6), (WB, "SELL", 0, 40.0, 0.6), (WC, "BUY", 1, 60.0, 0.4)])
    }

    fn slug5(start: i64) -> String {
        format!("btc-updown-5m-{start}")
    }

    /// 一个离半夜远的时区(今天已经过了一小时多、还剩一小时多), 刚收盘的几轮都在今天
    fn midday_clock() -> Clock {
        let now = Clock::now();
        ["Asia/Shanghai", "UTC"]
            .iter()
            .map(|tz| Clock::new(tz).unwrap())
            .find(|c| c.bounds(&c.today()).map(|(ds, de)| now - ds > 7200 && de - now > 7200).unwrap_or(false))
            .unwrap()
    }

    /// 假接口 + 只有 BTC 5 分钟一个市场的引擎; 列出来的是 `events()`, 成交是 `trades()`
    fn small_engine(
        name: &str,
        events: impl Fn() -> Vec<Value> + Send + Sync + 'static,
        trades: impl Fn() -> Vec<Value> + Send + Sync + 'static,
    ) -> (Engine, Fake, Tmp, [String; 1]) {
        let f = Fake::start(move |u| match u.split('?').next().unwrap() {
            "/events/keyset" => Reply::json(json!({"events": events()})),
            _ => trades_reply(u, &trades()),
        });
        let db = Tmp::new(name);
        let clock = midday_clock();
        let today = [clock.today()];
        (engine_at(&f.base, &f.base, &db.0, &["btc-updown-5m"], clock), f, db, today)
    }

    fn row(e: &Engine, slug: &str) -> RoundRow {
        e.open_store().unwrap().round(slug).unwrap().unwrap()
    }

    /// 平台给轮次改了名(名字的写法变了、字段没了): 不能当成"今天没有轮次"。看这个市场时说清楚; 一半以上的市场都这样就是停更了
    #[test]
    fn renamed_rounds_raise_an_alarm() {
        let now = Clock::now() / 300 * 300;
        for how in 0..2 {
            let (e, _f, _db, today) = small_engine(
                &format!("renamed{how}"),
                move || {
                    (1..=20)
                        .map(|i| {
                            let s = slug5(now - 300 * i);
                            let mut v = event(&s, Some(true), 100.0);
                            if how == 0 {
                                v["slug"] = json!(s.replace("btc-updown-5m", "btc-up-or-down-5m"));
                            } else {
                                v.as_object_mut().unwrap().remove("slug");
                            }
                            v
                        })
                        .collect()
                },
                Vec::new,
            );
            for _ in 0..2 {
                lock(&e.list_fails).values_mut().for_each(|f| f.next = 0);
                assert_eq!(run(&e, None), 0);
            }
            let (_, why) = e.list_trouble("btc-updown-5m", &today[0], &today[0]).unwrap();
            assert!(why.contains("20 轮的名字认不出来") && why.contains(if how == 0 { "btc-up-or-down-5m-" } else { "没有名字的" }), "{why}");
            let st = e.open_store().unwrap();
            assert_eq!(st.day_status("btc-updown-5m", &today[0], Clock::now()).unwrap().listed_at, 0);
            let keys = |t: i64| e.stalled(t).into_iter().map(|n| n.key).collect::<Vec<_>>();
            assert!(keys(Clock::now() + DOWN_SECS - 30).is_empty());
            assert_eq!(keys(Clock::now() + DOWN_SECS + 5), ["rounds-missing"]);
        }
    }

    /// 早于缓存要留的那几天的: 不去列, 也不算在"还差"里(页面上不能一直写"正在补")
    #[test]
    fn days_outside_retention_are_not_owed() {
        let (mut e, f, _db, today) = small_engine("kept", Vec::new, Vec::new);
        e.keep_days = 3;
        let (d1, first) = (Clock::first_day(&today[0], 10).unwrap(), e.first_day());
        assert_eq!(first, Clock::first_day(&today[0], 3).unwrap());
        e.want(e.market("btc-updown-5m"), &d1, &today[0]);
        run(&e, None);
        let st = e.open_store().unwrap();
        assert_eq!(st.listed_days_by_market(&d1, &today[0]).unwrap()["btc-updown-5m"], 3);
        let gaps = |first: &str| crate::report::gaps(&st, &e.markets, &d1, &today[0], first).unwrap()["days"].clone();
        assert_eq!((gaps(&first), gaps(&d1)), (json!(0), json!(7)));
        assert_eq!(gaps(&Clock::first_day(&today[0], 1).unwrap()), json!(0));
        assert!(f.count("/events/keyset") <= 3);
        drop(st);
        e.keep_days = 0;
        assert_eq!(e.first_day(), Clock::first_day(&today[0], 90).unwrap());
    }

    /// 平台说问得太快(429): 恢复以后还是原来那么大一批, 不越拆越小(拆小了请求更多, 更容易再被挡)
    #[test]
    fn rate_limit_does_not_split_batches() {
        let start = Clock::now() / 300 * 300 - 300 * 60;
        let slugs: Vec<String> = (0..40).map(|i| slug5(start + 300 * i)).collect();
        let trades: Vec<Value> = slugs.iter().enumerate().flat_map(|(i, s)| trades_of(s, start + 300 * i as i64 + 30)).collect();
        for (status, want) in [(429, 4), (500, 16)] {
            let ok = Arc::new(AtomicBool::new(false));
            let (ok2, s2, t2) = (ok.clone(), slugs.clone(), trades.clone());
            let f = Fake::start(move |u| match u.split('?').next().unwrap() {
                "/events/keyset" => Reply::json(json!({"events": s2.iter().map(|s| event(s, Some(true), 100.0)).collect::<Vec<_>>()})),
                _ if !ok2.load(Ordering::Relaxed) => Reply::status(status).header("Retry-After", "0.2"),
                _ => trades_reply(u, &t2),
            });
            let db = Tmp::new(&format!("limited{status}"));
            let e = engine_at(&f.base, &f.base, &db.0, &["btc-updown-5m"], midday_clock());
            let again = || {
                lock(&e.round_fails).values_mut().for_each(|r| r.next = 0);
                run(&e, None)
            };
            assert_eq!((again(), again()), (0, 0));
            ok.store(true, Ordering::Relaxed);
            let before = f.count("/v2/trades");
            again();
            // 每批问两次(全部、只要吃单的); 500 的拆过两次: 20 → 5
            assert_eq!(f.count("/v2/trades") - before, want, "{status}");
        }
    }

    /// 刚收盘的轮次, 成交少一行、字段改名、整个是空的: 都不算统计好了, 过会儿再拉; 拉全了才存
    #[test]
    fn mismatched_trades_are_not_counted() {
        let start = Clock::now() / 300 * 300 - 600;
        let slug = slug5(start);
        let phase = Arc::new(AtomicU64::new(0));
        let (p, s1, s2) = (phase.clone(), slug.clone(), slug.clone());
        let (e, f, _db, today) = small_engine(
            "mismatch",
            move || vec![event(&s1, Some(true), 100.0)],
            move || {
                let mut rows = trades_of(&s2, start + 30);
                match p.load(Ordering::Relaxed) {
                    0 => drop(rows.remove(1)),
                    1 => {
                        for r in &mut rows {
                            let x = r.as_object_mut().unwrap().remove("price").unwrap();
                            r["px"] = x;
                        }
                    }
                    2 => rows.clear(),
                    _ => {}
                }
                rows
            },
        );
        for i in 0..3 {
            phase.store(i, Ordering::Relaxed);
            lock(&e.round_fails).clear();
            assert_eq!(run(&e, Some(&today)), 0, "第 {i} 种");
            assert!(!row(&e, &slug).fetched, "第 {i} 种");
            let r = lock(&e.round_fails)[&slug].clone();
            assert!(r.held && (Clock::now() + 13..=Clock::now() + 15).contains(&r.next), "第 {i} 种: {r:?}");
        }
        // 还没到下次再试的时间: 不拉
        phase.store(3, Ordering::Relaxed);
        let n = f.count("/v2/trades");
        assert_eq!(run(&e, Some(&today)), 0);
        assert_eq!(f.count("/v2/trades"), n);
        lock(&e.round_fails).get_mut(&slug).unwrap().next = 0;
        assert_eq!(run(&e, Some(&today)), 1);
        let r = row(&e, &slug);
        assert!(r.fetched && r.fills == 3 && r.flaw.is_empty() && lock(&e.round_fails).is_empty());
        let board = e.open_store().unwrap().board("btc-updown-5m", &today[0], &today[0]).unwrap();
        // 买 100 Up 花 60, 赢了拿回 100, 手续费 100 × 0.07 × 0.6 × 0.4
        assert!((board.iter().find(|a| a.wallet == WA).unwrap().pnl - (40.0 - 1.68)).abs() < 1e-9);
    }

    /// 以前的轮次对不上: 命令行先统计、标上哪里没对上, 马上再查一遍, 然后按间隔查; 对上了去掉标记
    #[test]
    fn old_mismatches_are_flagged_and_rechecked() {
        let start = Clock::now() / 300 * 300 - 3600;
        let slug = slug5(start);
        let fixed = Arc::new(AtomicBool::new(false));
        let (fx, s1, s2) = (fixed.clone(), slug.clone(), slug.clone());
        let (e, f, _db, today) = small_engine(
            "flagged",
            move || vec![event(&s1, Some(true), 100.0)],
            move || {
                let mut rows = trades_of(&s2, start + 30);
                if !fx.load(Ordering::Relaxed) {
                    rows.remove(2);
                }
                rows
            },
        );
        let e = Engine { patient: true, ..e };
        // 统计一次, 马上再查一遍(结果一样, 不重新统计)
        assert_eq!(run(&e, Some(&today)), 2);
        assert_eq!(f.count("/v2/trades"), 4);
        let r = row(&e, &slug);
        assert!(r.fetched && r.fills == 2 && r.flaw.contains("两边份数对不上"), "{r:?}");
        let m = find("btc-updown-5m").unwrap();
        let progress = |e: &Engine| crate::report::progress(&e.open_store().unwrap(), m, &today[0], &today[0], Clock::now()).unwrap();
        assert_eq!(progress(&e)["flawed"], 1);
        // 之后要等间隔
        let rev = e.open_store().unwrap().rev(None, &today[0], &today[0]).unwrap();
        assert_eq!(run(&e, Some(&today)), 0);
        assert_eq!(f.count("/v2/trades"), 4);
        // 过了间隔, 接口也补全了
        fixed.store(true, Ordering::Relaxed);
        e.open_store().unwrap().conn.execute("UPDATE rounds SET checked_at = checked_at - 600, fetched_at = fetched_at - 600", []).unwrap();
        assert_eq!(run(&e, Some(&today)), 1);
        let r = row(&e, &slug);
        assert!(r.fills == 3 && r.flaw.is_empty());
        assert_ne!(e.open_store().unwrap().rev(None, &today[0], &today[0]).unwrap(), rev);
    }

    /// 后台补拉以前的轮次时接口给的不全(空的、少一截): 收盘再早也先不算数, 隔一会儿再拉; 等了 15 分钟还这样才存下来、标上,
    /// 之后 10 分钟就再查, 不因为收盘早就等上半天
    #[test]
    fn old_rounds_wait_before_bad_data_is_believed() {
        let start = Clock::now() / 300 * 300 - 7200;
        let slug = slug5(start);
        let n = Arc::new(AtomicU64::new(0));
        let (n2, s1, s2) = (n.clone(), slug.clone(), slug.clone());
        let (e, f, _db, today) = small_engine(
            "old_wait",
            move || vec![event(&s1, Some(true), 100.0)],
            move || trades_of(&s2, start + 30).into_iter().take(n2.load(Ordering::Relaxed) as usize).collect(),
        );
        for i in [0, 2] {
            n.store(i, Ordering::Relaxed);
            lock(&e.round_fails).values_mut().for_each(|r| r.next = 0);
            assert_eq!(run(&e, Some(&today)), 0);
            assert!(!row(&e, &slug).fetched, "{i}");
        }
        let r = lock(&e.round_fails)[&slug].clone();
        assert!(r.held && r.n == 2 && (0..5).contains(&(Clock::now() - r.held_at)), "{r:?}");
        // 从第一次没对上算起 15 分钟了: 先这样统计; 马上再查一遍, 一样
        lock(&e.round_fails).values_mut().for_each(|r| (r.next, r.held_at) = (0, r.held_at - HOLD_SECS));
        assert_eq!(run(&e, Some(&today)), 2);
        let r = row(&e, &slug);
        assert!(r.fetched && r.fills == 2 && !r.flaw.is_empty(), "{r:?}");
        // 接口好了: 10 分钟后再查就补上了
        n.store(3, Ordering::Relaxed);
        let age = |secs: i64| e.open_store().unwrap().conn.execute("UPDATE rounds SET checked_at = checked_at - ?1, fetched_at = fetched_at - ?1", [secs]).unwrap();
        age(590);
        let asked = f.count("/v2/trades");
        assert_eq!((run(&e, Some(&today)), f.count("/v2/trades")), (0, asked));
        age(20);
        assert_eq!(run(&e, Some(&today)), 1);
        let r = row(&e, &slug);
        assert!(r.fills == 3 && r.flaw.is_empty(), "{r:?}");
    }

    /// 新拉到的一轮存不存: 没对上的先等等; 原来的对得上就不换; 原来没有逐笔成交的, 拉到的更少也不换
    #[test]
    fn new_fills_are_judged_against_what_is_stored() {
        let end = 1_796_573_700;
        let base = RoundRow {
            slug: "s".into(),
            market: String::new(),
            day: String::new(),
            start_ts: end - 300,
            end_ts: end,
            condition_id: String::new(),
            title: String::new(),
            pay_up: Some(1.0),
            pay_down: Some(0.0),
            closed: true,
            fee_rate: 0.0,
            fee_exp: 1.0,
            volume: 100.0,
            fetched: false,
            fills: 0,
            traders: 0,
            flaw: String::new(),
            taker_sh: None,
        };
        let day = 86_400;
        // 第一次拉(since = 从什么时候起没对上)
        let first = |ok, n, since, now| judge(&base, ok, n, false, since, now);
        assert_eq!((first(true, 9, end + 40, end + 40), first(true, 0, end + 40, end + 40), first(true, 0, end + 130, end + 130)), (Take::Save, Take::Hold, Take::Save));
        assert_eq!((first(false, 9, end + 40, end + 939), first(false, 9, end + 40, end + 940)), (Take::Hold, Take::Save));
        assert_eq!((first(false, 9, end + day, end + day), first(false, 9, end + day, end + day + 900)), (Take::Hold, Take::Save));
        // 命令行: 从收盘算起
        assert_eq!((first(false, 9, end, end + 899), first(false, 9, end, end + 900)), (Take::Hold, Take::Save));
        // 统计过的
        let old = |flaw: &str| RoundRow { fetched: true, fills: 9, flaw: flaw.into(), ..base.clone() };
        let (good, bad) = (old(""), old("x"));
        let now = end + day;
        let again = |r: &RoundRow, ok, n, since| judge(r, ok, n, true, since, now);
        assert_eq!((again(&good, true, 12, now), again(&good, true, 9, now), again(&good, true, 6, now)), (Take::Save, Take::Save, Take::Keep));
        assert_eq!((again(&good, false, 12, now), again(&good, false, 12, now - 900)), (Take::Hold, Take::Keep));
        assert_eq!((again(&bad, true, 3, now), again(&bad, false, 9, now), again(&bad, false, 3, now)), (Take::Save, Take::Save, Take::Keep));
        // 统计过、没有逐笔成交的
        let bare = |r: &RoundRow, ok, n, since| judge(r, ok, n, false, since, now);
        assert_eq!((bare(&good, true, 9, now), bare(&good, true, 6, now)), (Take::Save, Take::Save));
        assert_eq!((bare(&good, false, 0, now), bare(&good, false, 0, end), bare(&bad, false, 6, end)), (Take::Hold, Take::Hold, Take::Hold));
        assert_eq!((bare(&good, false, 9, now), bare(&good, false, 9, end)), (Take::Hold, Take::Save));
        let blind = RoundRow { volume: 0.0, ..good.clone() };
        assert_eq!((bare(&blind, true, 6, end), bare(&blind, true, 9, end)), (Take::Hold, Take::Save));
    }

    /// 拉成交的这一会儿别的线程重列了、发现成交额比存的多: 核对按现在的成交额来, 不能拿排队时的旧成交额把"没对上"冲掉
    #[test]
    fn checks_use_the_volume_known_when_the_fills_arrive() {
        let start = Clock::now() / 300 * 300 - 1500;
        let slug = slug5(start);
        let (db, clock) = (Tmp::new("fresh_volume"), midday_clock());
        let (s2, path, c2, step) = (slug.clone(), db.0.clone(), clock.clone(), Arc::new(AtomicU64::new(0)));
        let k = step.clone();
        let f = Fake::start(move |u| {
            // 第二次拉的时候, 正好重列了一遍: 成交额从 0 变成 200(存的只有 100)
            if k.load(Ordering::Relaxed) == 1 {
                let r = crate::api::parse_event(&event(&s2, Some(true), 200.0)).unwrap();
                Store::open_fast(&path).unwrap().upsert_rounds("btc-updown-5m", &[r], &c2).unwrap();
            }
            trades_reply(u, &trades_of(&s2, start + 30))
        });
        let e = engine_at("http://127.0.0.1:9", &f.base, &db.0, &["btc-updown-5m"], clock.clone());
        let st = e.open_store().unwrap();
        st.upsert_rounds("btc-updown-5m", &[crate::api::parse_event(&event(&slug, Some(true), 0.0)).unwrap()], &clock).unwrap();
        let batch = |refetch| Batch { refetch, rounds: vec![st.round(&slug).unwrap().unwrap()] };
        e.fetch_batch(&st, &batch(false)).unwrap();
        assert!(row(&e, &slug).fetched && row(&e, &slug).flaw.is_empty());
        let b = batch(true);
        step.store(1, Ordering::Relaxed);
        e.fetch_batch(&st, &b).unwrap();
        let r = row(&e, &slug);
        assert!(r.volume == 200.0 && r.flaw.contains("记着成交 200.00 份, 只拉到 100.00 份"), "{r:?}");
    }

    /// 按名字问时平台让等 5 分钟: 这之前不再问(不管是哪一轮); 成交照样拉
    #[test]
    fn asks_wait_as_long_as_told() {
        let now = Clock::now() / 300 * 300;
        let (a, b) = (slug5(now - 600), slug5(now - 900));
        let trades = trades_of(&b, now - 800);
        let f = Fake::start(move |u| match u.split('?').next().unwrap() {
            "/v2/trades" => trades_reply(u, &trades),
            _ => Reply::status(429).header("Retry-After", "300"),
        });
        let (db, clock) = (Tmp::new("ask_wait"), midday_clock());
        let e = engine_at(&f.base, &f.base, &db.0, &["btc-updown-5m"], clock.clone());
        let days = Clock::days_between(&Clock::first_day(&clock.today(), 14).unwrap(), &clock.today());
        let put = |ev: Value| {
            let st = e.open_store().unwrap();
            st.upsert_rounds("btc-updown-5m", &[crate::api::parse_event(&ev).unwrap()], &clock).unwrap();
            st.set_listed("btc-updown-5m", &days, Clock::now()).unwrap();
        };
        put(event(&a, None, 0.0));
        run(&e, None);
        assert_eq!(f.count("/events/keyset"), 1);
        // 过了平时该再问的时间, 又有新结算的要拉: 不问, 只拉
        lock(&e.asked_at).clear();
        put(event(&b, Some(true), 100.0));
        assert_eq!(run(&e, None), 1);
        assert_eq!(f.count("/events/keyset"), 1);
        // 到时间了
        e.ask_after.fetch_sub(300, Ordering::Relaxed);
        run(&e, None);
        assert_eq!(f.count("/events/keyset"), 2);
    }

    /// 接口晚了: 一开始一笔成交都没有(Gamma 也没写成交额), 后来有了。列轮次时看到成交额比存的多, 马上重新拉;
    /// 成交额和存的一样多的不用再补抓
    #[test]
    fn late_trades_are_picked_up_by_volume() {
        // 收盘 10 到 15 分钟
        let start = Clock::now() / 300 * 300 - 900;
        let slug = slug5(start);
        let late = Arc::new(AtomicBool::new(false));
        let (l1, l2, s1, s2) = (late.clone(), late.clone(), slug.clone(), slug.clone());
        let (e, f, _db, today) = small_engine(
            "late",
            move || vec![event(&s1, Some(true), if l1.load(Ordering::Relaxed) { 100.0 } else { 0.0 })],
            move || if l2.load(Ordering::Relaxed) { trades_of(&s2, start + 30) } else { Vec::new() },
        );
        assert_eq!(run(&e, Some(&today)), 1);
        assert!(row(&e, &slug).fetched && row(&e, &slug).fills == 0);
        late.store(true, Ordering::Relaxed);
        let relist = |e: &Engine| e.open_store().unwrap().conn.execute("UPDATE days SET listed_at = listed_at - 3000", []).unwrap();
        relist(&e);
        assert_eq!(run(&e, Some(&today)), 1);
        let r = row(&e, &slug);
        assert!(r.fills == 3 && r.flaw.is_empty() && r.volume == 100.0, "{r:?}");
        // 假装是收盘后 1 分钟统计的; 列出来的成交额和存的一样多: 到了时间也不用补抓
        e.open_store().unwrap().conn.execute("UPDATE rounds SET fetched_at = end_ts + 60, checked_at = 0", []).unwrap();
        relist(&e);
        let n = f.count("/v2/trades");
        assert_eq!(run(&e, Some(&today)), 0);
        assert_eq!(f.count("/v2/trades"), n);
        assert!(e.open_store().unwrap().refetch_due("btc-updown-5m", &today[0], start + 10_000).unwrap().is_empty());
    }

    /// 收盘后、平台关盘前又成交了, 拉得早的没赶上: 收盘 2 分钟按名字问成交额时发现多了, 马上重新拉(不等重列, 也不等收盘 10 分钟那次)
    #[test]
    fn late_trades_are_picked_up_early() {
        // 收盘了 2 到 7 分钟的一轮
        let start = (Clock::now() - 125) / 300 * 300 - 300;
        let slug = slug5(start);
        let late = Arc::new(AtomicBool::new(false));
        let (l1, l2, s1, s2) = (late.clone(), late.clone(), slug.clone(), slug.clone());
        let (e, f, _db, today) = small_engine(
            "early",
            move || vec![event(&s1, Some(true), if l1.load(Ordering::Relaxed) { 200.0 } else { 100.0 })],
            move || {
                let mut rows = trades_of(&s2, start + 30);
                if l2.load(Ordering::Relaxed) {
                    rows.extend(trades_of(&s2, start + 340));
                }
                rows
            },
        );
        assert_eq!((run(&e, Some(&today)), row(&e, &slug).fills), (1, 3));
        late.store(true, Ordering::Relaxed);
        // 上次问是收盘 30 秒等结算的时候
        lock(&e.asked_at).insert(slug.clone(), start + 330);
        let n = f.count("/events/keyset");
        assert_eq!(run(&e, Some(&today)), 1);
        let r = row(&e, &slug);
        assert!(r.fills == 6 && r.volume == 200.0 && r.flaw.is_empty(), "{r:?}");
        // 只多问了一次; 10 分钟以前不再问
        assert_eq!((run(&e, Some(&today)), f.count("/events/keyset")), (0, n + 1));
    }

    /// 单轮页现拉: 只问一次, 核对结果带出来(比 Gamma 记的少一份都要说)
    #[test]
    fn round_page_pulls_and_checks_fills() {
        let slug = slug5(1_796_613_300);
        let s1 = slug.clone();
        let f = Fake::start(move |u| trades_reply(u, &trades_of(&s1, 1_796_613_310)));
        let db = Tmp::new("live_round");
        let e = engine_at("http://127.0.0.1:9", &f.base, &db.0, &["btc-updown-5m"], beijing());
        let st = e.open_store().unwrap();
        let ev = |up, vol| crate::api::parse_event(&event(&slug, up, vol)).unwrap();
        st.upsert_rounds("btc-updown-5m", &[ev(None, 0.0)], &e.clock).unwrap();
        let r = e.round_fills(&row(&e, &slug)).unwrap();
        assert_eq!((r.fills.len(), r.flaw.as_str()), (3, ""));
        let asked = f.seen().len();
        e.round_fills(&row(&e, &slug)).unwrap();
        assert_eq!(f.seen().len(), asked);
        // 结算了: 盘中拉的不算数, 重新拉; Gamma 记的比拉到的多, 说清楚差多少
        st.upsert_rounds("btc-updown-5m", &[ev(Some(true), 199.0)], &e.clock).unwrap();
        let r = e.round_fills(&row(&e, &slug)).unwrap();
        assert!(f.seen().len() > asked && r.flaw.contains("Polymarket 记着成交 199.00 份"), "{}", r.flaw);
        // 接口不通
        let e = engine_at("http://127.0.0.1:9", "http://127.0.0.1:9", &db.0, &["btc-updown-5m"], beijing());
        assert!(matches!(e.round_fills(&row(&e, &slug)), Err(LiveErr::Down(_))));
    }

    #[test]
    fn kinds_now_returns_known_and_ignores_invalid() {
        let db = Tmp::new("kinds");
        let e = engine_at("http://127.0.0.1:9", "http://127.0.0.1:9", &db.0, &[], beijing());
        {
            let st = e.open_store().unwrap();
            e.remember_kinds(&st, &[(WA.to_string(), "eoa"), (WB.to_string(), "safe")]).unwrap();
        }
        let got = e.kinds_now(&["not-addr", WA, WA, WB]);
        assert_eq!((got.get(WA), got.get(WB), got.get("not-addr")), (Some("eoa"), Some("safe"), None));
    }

    /// 外汇的一轮: slug 里写的是收盘那天
    fn fx_round(clock: &Clock, end: i64) -> (String, Value) {
        const MONTHS: [&str; 12] = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];
        let d: jiff::civil::Date = clock.day_of(end).parse().unwrap();
        let slug = format!("eurusd-up-or-down-on-{}-{}-{}", MONTHS[d.month() as usize - 1], d.day(), d.year());
        let mut ev = event(&slug, Some(false), 100.0);
        ev["startTime"] = json!(crate::api::iso(end - 72 * 3600));
        ev["endDate"] = json!(crate::api::iso(end));
        (slug, ev)
    }

    /// 收盘了的轮次一次问完, 不分市场、不管哪天开盘的: 结算了的马上拉成交(外汇周一那轮三天前开盘, 早就不在跟着的日期里了),
    /// 没结算的隔几秒再问
    #[test]
    fn settles_by_slug_across_markets_and_days() {
        let clock = midday_clock();
        let now = Clock::now();
        let slot = now / 300 * 300;
        let (a, b) = (slug5(slot - 600), slug5(slot - 900));
        let (fx, fx_ev) = fx_round(&clock, slot - 300);
        let evs = vec![event(&a, Some(true), 100.0), event(&b, None, 50.0), fx_ev];
        let trades: Vec<Value> = [(&a, slot - 500), (&fx, slot - 4000)].iter().flat_map(|(s, at)| trades_of(s, *at)).collect();
        let evs2 = evs.clone();
        let f = Fake::start(move |u| match u.split('?').next().unwrap() {
            "/events/keyset" => {
                let want = asked_slugs(u);
                Reply::json(json!({"events": evs2.iter().filter(|e| want.iter().any(|w| e["slug"] == w.as_str())).collect::<Vec<_>>()}))
            }
            _ => trades_reply(u, &trades),
        });
        let db = Tmp::new("settle");
        let e = engine_at(&f.base, &f.base, &db.0, &["btc-updown-5m", "eurusd-updown-1d"], clock.clone());
        {
            // 三轮都列过了, 都没结算; 要列的日子都刚列过
            let st = e.open_store().unwrap();
            for ev in &evs {
                let r = crate::api::parse_event(ev).unwrap();
                let mk = crate::markets::of_slug(&r.slug).unwrap().key;
                st.upsert_rounds(mk, &[crate::api::Round { pay: None, closed: false, ..r }], &clock).unwrap();
            }
            let days = Clock::days_between(&Clock::first_day(&clock.today(), 14).unwrap(), &clock.today());
            for m in ["btc-updown-5m", "eurusd-updown-1d"] {
                st.set_listed(m, &days, now).unwrap();
            }
        }
        assert_eq!(run(&e, None), 2);
        let asks = |f: &Fake| f.seen().iter().filter(|u| u.starts_with("/events")).cloned().collect::<Vec<_>>();
        let first = asks(&f);
        assert_eq!(first.len(), 1, "{first:?}");
        let mut slugs = asked_slugs(&first[0]);
        slugs.sort();
        let mut want = vec![a.clone(), b.clone(), fx.clone()];
        want.sort();
        assert_eq!(slugs, want);
        // 两个市场的成交放在一批里拉: 全部的、吃单的各一次
        assert_eq!(f.count("/v2/trades"), 2);
        let (ra, rb, rf) = (row(&e, &a), row(&e, &b), row(&e, &fx));
        assert!(ra.fetched && ra.fills == 3 && ra.pay() == Some((1.0, 0.0)));
        assert!(rf.fetched && rf.fills == 3 && rf.day < Clock::first_day(&clock.today(), 2).unwrap());
        // 没结算的不写进去(成交额每次都在变)
        assert!(!rb.fetched && rb.pay().is_none());
        // 收盘两分钟以后 15 秒问一次
        assert_eq!(run(&e, None), 0);
        assert_eq!(asks(&f).len(), 1);
        *lock(&e.asked_at).get_mut(&b).unwrap() -= 60;
        run(&e, None);
        assert_eq!(asked_slugs(&asks(&f)[1]), [b]);
    }

    /// 列轮次的接口不通: 已经结算的轮次照样拉成交; 过几分钟页面上提示停更, 通了提示就没了
    #[test]
    fn list_failure_does_not_block_trades() {
        let start = Clock::now() / 300 * 300 - 900;
        let slug = slug5(start);
        let down = Arc::new(AtomicBool::new(true));
        let (d2, trades) = (down.clone(), trades_of(&slug, start + 30));
        let f = Fake::start(move |u| match u.split('?').next().unwrap() {
            "/v2/trades" => trades_reply(u, &trades),
            _ if d2.load(Ordering::Relaxed) => Reply::status(503).header("Retry-After", "30"),
            _ => Reply::json(json!({"events": []})),
        });
        let (db, clock) = (Tmp::new("list_down"), midday_clock());
        let e = engine_at(&f.base, &f.base, &db.0, &["btc-updown-5m"], clock.clone());
        let r = crate::api::parse_event(&event(&slug, Some(true), 100.0)).unwrap();
        e.open_store().unwrap().upsert_rounds("btc-updown-5m", &[r], &clock).unwrap();
        let today = [clock.today()];
        let done = e.sync_until_done(&today, false).unwrap();
        assert!(row(&e, &slug).fetched && done.rounds == 1 && done.held == 0);
        assert!(done.failed.len() == 1 && done.failed[0].contains("BTC 5 分钟 有 1 天的轮次没列出来") && done.failed[0].contains("503"), "{done:?}");
        // 平台让等 30 秒: 这之前不再问
        let n = f.seen().len();
        assert_eq!(run(&e, Some(&today)), 0);
        assert_eq!(f.seen().len(), n);
        let again = |e: &Engine| lock(&e.list_fails).values_mut().for_each(|x| x.next = 0);
        again(&e);
        run(&e, Some(&today));
        assert_eq!(f.seen().len(), n + 1);
        let (since, why) = e.list_trouble("btc-updown-5m", &today[0], &today[0]).unwrap();
        assert!(Clock::now() - since < 5 && why.contains("503") && !why.contains("http://"), "{why}");
        assert!(e.list_trouble("eth-updown-5m", &today[0], &today[0]).is_none());
        // 刚不通不提示, 几分钟一直不通才提示
        let keys = |e: &Engine, later: i64| e.stalled(Clock::now() + later).into_iter().map(|n| n.key).collect::<Vec<_>>();
        // 顶栏标红: 刚失败的不算, 连着二十秒没成过才算
        assert!(!e.status().failing && e.failing(Clock::now() + FAILING_SECS + 5));
        assert!(keys(&e, 60).is_empty());
        assert_eq!(keys(&e, DOWN_SECS + 5), ["list-down"]);
        down.store(false, Ordering::Relaxed);
        again(&e);
        assert!(e.sync_until_done(&today, false).unwrap().failed.is_empty());
        assert!(!e.failing(Clock::now() + FAILING_SECS + 5));
        assert!(keys(&e, DOWN_SECS + 5).is_empty() && e.list_trouble("btc-updown-5m", &today[0], &today[0]).is_none());
    }

    /// 成交接口不通: 每一轮过会儿再试, 不影响列轮次
    #[test]
    fn failed_trades_are_retried_later() {
        let start = Clock::now() / 300 * 300 - 900;
        let slug = slug5(start);
        let s1 = slug.clone();
        let f = Fake::start(move |u| match u.split('?').next().unwrap() {
            "/v2/trades" => Reply::status(429).header("Retry-After", "40"),
            _ => Reply::json(json!({"events": [event(&s1, Some(true), 100.0)]})),
        });
        let (db, clock) = (Tmp::new("trades_down"), midday_clock());
        let e = engine_at(&f.base, &f.base, &db.0, &["btc-updown-5m"], clock.clone());
        let done = e.sync_until_done(&[clock.today()], false).unwrap();
        assert!(done.rounds == 0 && done.held == 0 && done.failed.len() == 1 && done.failed[0].contains("1 轮的成交没拉下来"), "{done:?}");
        let r = lock(&e.round_fails)[&slug].clone();
        assert!(!r.held && r.n == 1 && r.next >= Clock::now() + 38, "{r:?}");
        // 平台让等 40 秒, 等不了: 只问了一次就先放手
        assert_eq!(f.count("/v2/trades"), 1);
        assert!(e.status().last_error.unwrap().contains("429") && !e.status().busy && e.status().tasks.is_empty());
    }

    /// 页面上看的以前的日子: 只补在看的那个市场(挨着的几天一起列); "全部市场"页才补全部
    #[test]
    fn history_is_filled_only_for_the_viewed_market() {
        let f = Fake::start(|_| Reply::json(json!({"events": []})));
        let (db, clock) = (Tmp::new("history"), beijing());
        let e = engine_at(&f.base, &f.base, &db.0, &["btc-updown-5m", "doge-updown-1h", "nvda-updown-15m"], clock.clone());
        let today = clock.today();
        let lists = |f: &Fake, from: usize| -> Vec<(String, i64)> {
            let days = |u: &String| {
                let at = |k: &str| param(u, k).parse::<jiff::Timestamp>().unwrap().as_second();
                (param(u, "series_id"), (at("end_date_max") - at("end_date_min")) / 86_400)
            };
            let mut v: Vec<_> = f.seen()[from..].iter().map(days).collect();
            v.sort();
            v
        };
        // 没人看以前的: 三个市场各列今天
        run(&e, None);
        assert_eq!(lists(&f, 0).len(), 3);
        // 看 DOGE 1 小时的 20 天: 今天的刚列过, 前面 19 天一次最多列 12 天, 别的市场不动
        let doge = find("doge-updown-1h").unwrap();
        e.want(Some(doge), &Clock::first_day(&today, 20).unwrap(), &today);
        assert_eq!(e.days().len(), 20);
        run(&e, None);
        assert_eq!(lists(&f, 3), [(doge.series_id.to_string(), 7), (doge.series_id.to_string(), 12)]);
        // 列过的、没活可干的不再动
        run(&e, None);
        assert_eq!(f.seen().len(), 5);
        // "全部市场"页看三天前: 三个市场都补(DOGE 的那天列过了)
        let d = Clock::first_day(&today, 4).unwrap();
        e.want(None, &d, &d);
        run(&e, None);
        let ids: Vec<String> = lists(&f, 5).into_iter().map(|x| x.0).collect();
        let mut want: Vec<String> = ["btc-updown-5m", "nvda-updown-15m"].iter().map(|k| find(k).unwrap().series_id.to_string()).collect();
        want.sort();
        assert_eq!(ids, want);
    }

    /// 一个市场的缓存读不出来: 别的市场照常
    #[test]
    fn one_market_error_does_not_stop_the_others() {
        let f = Fake::start(|_| Reply::json(json!({"events": []})));
        let (db, clock) = (Tmp::new("isolate"), beijing());
        let e = engine_at(&f.base, &f.base, &db.0, &["btc-updown-5m", "doge-updown-1h"], clock.clone());
        // 列过的时间写成了文字, 读不出来
        e.open_store().unwrap().conn.execute("INSERT INTO days (market, day, listed_at) VALUES ('btc-updown-5m', ?1, 'x')", [clock.today()]).unwrap();
        run(&e, None);
        let seen = f.seen();
        assert!(seen.len() == 1 && param(&seen[0], "series_id") == find("doge-updown-1h").unwrap().series_id.to_string(), "{seen:?}");
        assert!(e.status().last_error.unwrap().contains("BTC 5 分钟"));
    }

    /// 看板开着时缓存被别的程序改了时区: 停止同步(一个请求也不发)、页面上提示; 改回来就接着同步
    #[test]
    fn stops_syncing_when_the_timezone_changes() {
        let f = Fake::start(|_| Reply::json(json!({"events": []})));
        let db = Tmp::new("tz");
        let e = engine_at(&f.base, &f.base, &db.0, &["btc-updown-5m"], beijing());
        drop(e.open_store().unwrap());
        drop(Store::open(&db.0, &Clock::new("UTC").unwrap()).unwrap());
        assert_eq!(run(&e, None), 0);
        assert!(f.seen().is_empty());
        let n = e.notices();
        assert!(n.len() == 1 && n[0].level == "bad" && n[0].text.contains("UTC"), "{n:?}");
        drop(Store::open(&db.0, &beijing()).unwrap());
        run(&e, None);
        assert!(!f.seen().is_empty() && e.notices().is_empty());
    }

    /// 磁盘剩得不多: 只同步今天、昨天; 快写满了: 一个请求也不发、页面上提示, 命令行报错; 腾出地方自动接着同步
    #[test]
    fn low_disk_stops_history_then_everything() {
        const GB: u64 = 1 << 30;
        let f = Fake::start(|_| Reply::json(json!({"events": []})));
        let (db, clock) = (Tmp::new("disk"), beijing());
        let free = Arc::new(AtomicU64::new(3 * GB));
        let mut e = engine_at(&f.base, &f.base, &db.0, &["btc-updown-1h"], clock.clone());
        e.backfill = 2;
        let free2 = free.clone();
        e.space = Box::new(move |_| Some((free2.load(Ordering::Relaxed), 5 * GB)));
        let today = clock.today();
        let old = Clock::first_day(&today, 6).unwrap();
        let asked = |e: &Engine| {
            let n = f.seen().len();
            lock(&e.quiet).clear();
            e.open_store().unwrap().conn.execute("DELETE FROM days", []).unwrap();
            run(e, None);
            f.seen().len() - n
        };
        e.want(e.market("btc-updown-1h"), &old, &old);
        assert_eq!((asked(&e), e.notices().len()), (3, 0));
        free.store(GB * 9 / 10, Ordering::Relaxed);
        assert_eq!((asked(&e), e.notices()[0].key.as_str()), (3, "disk-low"));
        // 剩得不多: 单个市场以前的日子照补, "全部市场"的先不补(近 30 天就是 6 GB); 够用时都补
        let past = Clock::first_day(&today, 4).unwrap();
        e.want(None, &past, &past);
        assert_eq!((asked(&e), e.notices()[0].key.as_str(), e.notices()[0].text.contains("全部市场以前的日子先不补")), (3, "disk-low", true));
        free.store(3 * GB, Ordering::Relaxed);
        assert_eq!(asked(&e), 4);
        lock(&e.views).retain(|(k, _), _| !k.is_empty());
        free.store(GB / 3, Ordering::Relaxed);
        assert_eq!((asked(&e), e.notices()[0].key.as_str()), (2, "disk-tight"));
        free.store(GB / 20, Ordering::Relaxed);
        assert_eq!((asked(&e), e.notices()[0].level), (0, "bad"));
        assert!(e.notices()[0].text.contains("POLY_KEEP_DAYS") && e.status().disk.unwrap().total == 5 * GB);
        assert!(e.sync_until_done(&[today], false).unwrap_err().contains("磁盘快写满了"));
        free.store(3 * GB, Ordering::Relaxed);
        assert_eq!((asked(&e), e.notices().len()), (3, 0));
    }

    /// 磁盘已经写满了才换上新版本(老版本会一直写到满), 缓存升级不了: 看板照样起来, 以前的数据看得到, 页面上说清楚、一个请求也不发;
    /// 腾出地方自动升级、接着同步。连只读都打不开的, 报错里写明是磁盘满了
    #[test]
    fn full_disk_does_not_stop_the_board() {
        let start = Clock::now() / 300 * 300 - 600;
        let slug = slug5(start);
        let (s1, s2) = (slug.clone(), slug.clone());
        let (e, f, db, today) = small_engine("jammed", move || vec![event(&s1, Some(true), 100.0)], move || trades_of(&s2, start + 30));
        assert_eq!(run(&e, Some(&today)), 1);
        let clock = e.clock.clone();
        drop(e);
        let e = engine_at(&f.base, &f.base, &db.0, &["btc-updown-5m"], clock);
        e.jammed.store(true, Ordering::Relaxed);
        let n = f.seen().len();
        for _ in 0..2 {
            assert!(e.open_store().unwrap().look_only() && row(&e, &slug).fills == 3);
        }
        assert_eq!((run(&e, None), f.seen().len()), (0, n));
        assert!(e.sync_until_done(&today, false).unwrap_err().contains("磁盘"));
        let said = e.notices();
        assert!(said.len() == 1 && said[0].key == "disk-jammed" && said[0].level == "bad" && said[0].text.contains("扩容"), "{said:?}");
        // 腾出地方了
        e.jammed.store(false, Ordering::Relaxed);
        assert!(!e.open_store().unwrap().look_only() && e.notices().is_empty());
        e.open_store().unwrap().conn.execute("DELETE FROM days", []).unwrap();
        run(&e, None);
        assert!(f.seen().len() > n);
        // 打不开: 磁盘满了才说是磁盘满了
        let dir = std::env::temp_dir();
        let e2 = |free: u64| {
            let mut e = engine_at(&f.base, &f.base, &dir, &["btc-updown-5m"], beijing());
            e.space = Box::new(move |_| Some((free, 5 << 30)));
            e.open_store().err().unwrap()
        };
        assert!(e2(20 << 10).contains("磁盘写满了(一共 5.00 GB, 只剩 20 KB), 请先给卷扩容"), "{}", e2(20 << 10));
        assert!(!e2(1 << 30).contains("扩容"));
    }

    /// 缓存一直写不进去、后台一直没有动静: 页面上提示; 好了就没了
    #[test]
    fn stalled_cache_and_planner_are_reported() {
        let db = Tmp::new("stalled");
        let e = engine_at("http://127.0.0.1:9", "http://127.0.0.1:9", &db.0, &["btc-updown-5m"], beijing());
        let now = Clock::now();
        let keys = |t: i64| e.stalled(t).into_iter().map(|n| (n.key, n.level)).collect::<Vec<_>>();
        assert!(keys(now + 9999).is_empty());
        let full = || Err::<(), _>(rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL), Some("disk full".into())));
        assert!(e.saved(full()).unwrap_err().contains("写缓存出错"));
        assert!(e.saved(full()).is_err() && keys(now + 30).is_empty());
        assert_eq!(keys(now + SAVE_DOWN_SECS + 2), [("save-down".to_string(), "bad")]);
        e.saved(Ok(())).unwrap();
        assert!(keys(now + 9999).is_empty());
        e.planned_at.store(now, Ordering::Relaxed);
        assert!(keys(now + STUCK_SECS - 1).is_empty());
        assert_eq!(keys(now + STUCK_SECS), [("sync-stuck".to_string(), "bad")]);
    }

    /// 接口一直不通时要退出: 等着重试的请求马上醒, 一两秒内就停下来
    #[test]
    fn shutdown_is_quick_even_when_the_api_is_down() {
        let f = Fake::start(|_| Reply::status(503).header("Retry-After", "5"));
        let db = Tmp::new("shutdown");
        let keys: Vec<&str> = crate::markets::ALL.iter().take(12).map(|m| m.key).collect();
        let e = Arc::new(engine_at(&f.base, &f.base, &db.0, &keys, beijing()));
        let e2 = e.clone();
        let h = std::thread::spawn(move || e2.run_forever());
        let began = Instant::now();
        while f.seen().len() < 2 && began.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(e.status().busy && !e.status().tasks.is_empty() && e.status().task.starts_with("列出"));
        let began = Instant::now();
        e.shutdown();
        h.join().unwrap();
        assert!(began.elapsed() < Duration::from_secs(2), "{:?}", began.elapsed());
        assert!(!e.status().busy);
    }
}
