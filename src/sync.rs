//! 后台同步: 把新结束、已经结算的轮次的成交拉下来, 算好每个地址的盈亏存进缓存。
//!
//! 每一圈: 对要看的每一天(默认今天和昨天, 页面上看了别的日期就加上那一天)、每个市场,
//! 先向 Gamma 列这一天的轮次(拿结算结果、费率), 再把已经结算还没拉过的轮次分批拉成交。
//! 常用的市场、今天的轮次排在前面; 一圈最多处理一定数量的批次, 好让新收盘的轮次不用等补拉完。

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use serde::Serialize;

use crate::api::{Client, Fill};
use crate::chain::Rpc;
use crate::clock::Clock;
use crate::markets::Market;
use crate::pnl::{aggregate, RoundInfo};
use crate::store::{RoundRow, Store};

/// 一批最多几轮(接口一次最多 20 个 condition)
const BATCH_ROUNDS: usize = 20;
/// 一批的成交额大概到多少就不再往里加(成交多的轮次单独一批)
const BATCH_VOLUME: f64 = 60_000.0;
/// 收盘后至少等几秒再拉成交(让接口把最后几笔收进去)
const GRACE_SECS: i64 = 20;
/// 一圈最多处理几批
const BATCHES_PER_CYCLE: usize = 40;
/// 后台一次最多查几个地址的钱包类型
const KIND_SCAN: usize = 500;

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
}

pub struct Engine {
    pub client: Arc<Client>,
    pub db_path: PathBuf,
    pub clock: Clock,
    pub markets: Vec<&'static Market>,
    /// 数据每变一次加 1(页面据此决定要不要重新取)
    pub version: AtomicU64,
    /// 自动跟着的天数(今天往前, 含今天)
    pub backfill: u32,
    /// 页面上要看的别的日期
    extra_days: Mutex<BTreeSet<String>>,
    status: Mutex<EngineStatus>,
    workers: usize,
    stop: AtomicBool,
    wake: (Mutex<bool>, std::sync::Condvar),
    live_cache: Mutex<VecDeque<(String, i64, Arc<Vec<Fill>>)>>,
    /// 查钱包类型用的 Polygon RPC(None = 不查)
    pub rpc: Option<Rpc>,
    /// 查过的钱包类型(地址 → 类型), 第一次用时从缓存读
    kinds: RwLock<Option<Arc<HashMap<String, String>>>>,
}

struct Batch {
    market: &'static Market,
    today: bool,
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
            backfill: backfill.max(1),
            extra_days: Mutex::new(BTreeSet::new()),
            status: Mutex::new(EngineStatus::default()),
            workers: workers.clamp(1, 16),
            stop: AtomicBool::new(false),
            wake: (Mutex::new(false), std::sync::Condvar::new()),
            live_cache: Mutex::new(VecDeque::new()),
            rpc: None,
            kinds: RwLock::new(None),
        }
    }

    pub fn open_store(&self) -> Result<Store, String> {
        Store::open(&self.db_path, &self.clock).map_err(|e| format!("打不开缓存 {}: {e}", self.db_path.display()))
    }

    pub fn status(&self) -> EngineStatus {
        let mut s = self.status.lock().unwrap().clone();
        s.requests = self.client.requests.load(Ordering::Relaxed);
        s.days = self.days();
        s
    }

    fn set_task(&self, task: &str, market: &str, day: &str) {
        let mut s = self.status.lock().unwrap();
        s.task = task.to_string();
        s.task_market = market.to_string();
        s.task_day = day.to_string();
    }

    fn set_error(&self, err: &str) {
        eprintln!("[同步] {err}");
        let mut s = self.status.lock().unwrap();
        s.last_error = Some(err.to_string());
        s.last_error_at = Clock::now();
    }

    /// 要跟着的日期: 今天往前 backfill 天, 加上页面上要看的(新的在前)
    pub fn days(&self) -> Vec<String> {
        let today = self.clock.today();
        let first = Clock::first_day(&today, self.backfill).unwrap_or_else(|| today.clone());
        let mut set: BTreeSet<String> = Clock::days_between(&first, &today).into_iter().collect();
        set.extend(self.extra_days.lock().unwrap().iter().cloned());
        set.into_iter().rev().collect()
    }

    /// 页面要看 [d1, d2]: 没在跟着的日期加上, 叫醒后台
    pub fn want(&self, d1: &str, d2: &str) {
        let today = self.clock.today();
        let mut added = false;
        {
            let mut extra = self.extra_days.lock().unwrap();
            for d in Clock::days_between(d1, d2) {
                if d.as_str() <= today.as_str() && extra.insert(d) {
                    added = true;
                }
            }
            // 别越攒越多
            while extra.len() > 60 {
                let first = extra.iter().next().cloned().unwrap();
                extra.remove(&first);
            }
        }
        if added {
            self.poke();
        }
    }

    pub fn poke(&self) {
        let (lock, cv) = &self.wake;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }

    #[allow(dead_code)]
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.poke();
    }

    fn sleep(&self, secs: u64) {
        let (lock, cv) = &self.wake;
        let mut woke = lock.lock().unwrap();
        if !*woke {
            woke = cv.wait_timeout(woke, Duration::from_secs(secs)).unwrap().0;
        }
        *woke = false;
    }

    /// 后台一直跑
    pub fn run_forever(self: Arc<Self>) {
        if self.rpc.is_some() {
            let me = self.clone();
            std::thread::spawn(move || me.kinds_forever());
        }
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return;
            }
            let worked = match self.cycle(None) {
                Ok(n) => n,
                Err(e) => {
                    self.set_error(&e);
                    0
                }
            };
            {
                let mut s = self.status.lock().unwrap();
                s.busy = false;
                s.task.clear();
                s.last_cycle_at = Clock::now();
            }
            if self.stop.load(Ordering::Relaxed) {
                return;
            }
            // 有活就马上接着干, 没活隔几秒看一次(新的一轮收盘后半分钟内能看到结果)
            if worked == 0 {
                self.sleep(8);
            }
        }
    }

    /// 已经查过的钱包类型(地址 → eoa / deposit / proxy / safe / contract / none)
    pub fn wallet_kinds(&self) -> Arc<HashMap<String, String>> {
        if let Some(m) = self.kinds.read().unwrap().as_ref() {
            return m.clone();
        }
        let m = Arc::new(self.open_store().ok().and_then(|st| st.wallet_kinds().ok()).unwrap_or_default());
        let mut w = self.kinds.write().unwrap();
        w.get_or_insert(m).clone()
    }

    fn remember_kinds(&self, store: &Store, found: &[(String, &'static str)]) -> Result<(), String> {
        if found.is_empty() {
            return Ok(());
        }
        store.save_wallet_kinds(found, Clock::now()).map_err(|e| e.to_string())?;
        let mut m = (*self.wallet_kinds()).clone();
        for (w, k) in found {
            m.insert(w.clone(), k.to_string());
        }
        *self.kinds.write().unwrap() = Some(Arc::new(m));
        self.version.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// 后台查钱包类型(单独一个线程, 不耽误拉成交): 跟着的日期里出现过、还没查过的地址, 成交额大的先查
    fn kinds_forever(self: Arc<Self>) {
        let Some(rpc) = self.rpc.as_ref() else { return };
        let mut fails = 0u32;
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return;
            }
            let pause = match self.check_kinds(rpc) {
                Ok(n) => {
                    fails = 0;
                    // 还有没查完的接着查, 查完了隔一分钟看看有没有新地址
                    if n >= KIND_SCAN { 1 } else { 60 }
                }
                Err(e) => {
                    fails += 1;
                    eprintln!("[钱包类型] {e}");
                    (30 * fails as u64).min(600)
                }
            };
            for _ in 0..pause {
                if self.stop.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    }

    /// 查一批; 返回这一批有多少个地址
    fn check_kinds(&self, rpc: &Rpc) -> Result<usize, String> {
        let store = self.open_store()?;
        let first = self.days().last().cloned().unwrap_or_else(|| self.clock.today());
        let now = Clock::now();
        let list = store.wallets_unchecked(&first, now - 86_400, KIND_SCAN).map_err(|e| e.to_string())?;
        for chunk in list.chunks(crate::chain::BATCH * 2) {
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            let found = rpc.kinds(chunk)?;
            if found.is_empty() {
                return Err(format!("RPC 一个地址也没查出来({} 个)", chunk.len()));
            }
            self.remember_kinds(&store, &found)?;
        }
        Ok(list.len())
    }

    /// 页面上要显示的地址里还没查过的, 马上查(最多 50 个; 查不了就算了, 页面显示"没查")
    pub fn kinds_now(&self, wallets: &[&str]) -> Arc<HashMap<String, String>> {
        let known = self.wallet_kinds();
        let Some(rpc) = self.rpc.as_ref() else { return known };
        let mut todo: Vec<String> = wallets.iter().filter(|w| crate::web::is_address(w) && !known.contains_key(**w)).map(|w| w.to_ascii_lowercase()).collect();
        todo.sort();
        todo.dedup();
        todo.truncate(crate::chain::BATCH);
        if todo.is_empty() {
            return known;
        }
        match rpc.kinds(&todo).and_then(|found| self.open_store().and_then(|st| self.remember_kinds(&st, &found))) {
            Ok(()) => self.wallet_kinds(),
            Err(e) => {
                eprintln!("[钱包类型] {e}");
                known
            }
        }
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

    /// 一圈; 返回这一圈拉了几轮
    fn cycle(&self, only_days: Option<&[String]>) -> Result<usize, String> {
        let store = self.open_store()?;
        let now = Clock::now();
        let today = self.clock.today();
        let days = match only_days {
            Some(d) => d.to_vec(),
            None => self.days(),
        };
        let mut batches: Vec<Batch> = Vec::new();
        for day in &days {
            let Some((ds, de)) = self.clock.bounds(day) else { continue };
            if ds > now {
                continue;
            }
            for m in &self.markets {
                if self.stop.load(Ordering::Relaxed) {
                    return Ok(0);
                }
                let st = store.day_status(m.key, day, now).map_err(|e| e.to_string())?;
                if st.complete {
                    continue;
                }
                // 该列一下: 没列过 / 有已收盘还没结算的 / 今天隔一会儿列一次(新开的轮次)
                let unresolved_ended = st.ended > st.resolved;
                let age = now - st.listed_at;
                let need = st.listed_at == 0 || (unresolved_ended && age >= 10) || (de + m.secs > now && age >= 60);
                if need {
                    {
                        self.status.lock().unwrap().busy = true;
                    }
                    self.set_task(&format!("列出 {} {} 的轮次", m.label, day), m.key, day);
                    match self.client.rounds_ending(m.series_id, &m.slug_prefix(), ds + m.secs - 1, de + m.secs - 1) {
                        Ok(rounds) => {
                            let rounds: Vec<_> = rounds.into_iter().filter(|r| r.start_ts >= ds && r.start_ts < de).collect();
                            store.upsert_rounds(m.key, &rounds, &self.clock).map_err(|e| e.to_string())?;
                            let st2 = store.day_status(m.key, day, now).map_err(|e| e.to_string())?;
                            let day_over = now > de + m.secs + 600;
                            // 一直没结算的轮次(极少见)等 6 小时后不再等
                            let stale = now > de + m.secs + 6 * 3600;
                            let complete = day_over && (st2.fetched == st2.total || (stale && st2.fetched == st2.resolved));
                            store.mark_listed(m.key, day, now, complete).map_err(|e| e.to_string())?;
                        }
                        Err(e) => {
                            self.set_error(&format!("列 {} {} 的轮次失败: {e}", m.label, day));
                            continue;
                        }
                    }
                }
                let all_pending = store.pending(m.key, day).map_err(|e| e.to_string())?;
                if all_pending.is_empty() && !need && now > de + m.secs + 600 {
                    // 老缓存补完了逐笔成交: 这一天又完整了
                    let s = store.day_status(m.key, day, now).map_err(|e| e.to_string())?;
                    if s.total > 0 && s.fetched == s.total {
                        store.mark_complete(m.key, day).map_err(|e| e.to_string())?;
                    }
                }
                let pending: Vec<RoundRow> = all_pending.into_iter().filter(|r| r.end_ts + GRACE_SECS <= now).collect();
                // 分批
                let mut cur: Vec<RoundRow> = Vec::new();
                let mut vol = 0.0;
                for r in pending {
                    if !cur.is_empty() && (cur.len() >= BATCH_ROUNDS || vol + r.volume > BATCH_VOLUME) {
                        batches.push(Batch { market: m, today: *day == today, rounds: std::mem::take(&mut cur) });
                        vol = 0.0;
                    }
                    vol += r.volume;
                    cur.push(r);
                }
                if !cur.is_empty() {
                    batches.push(Batch { market: m, today: *day == today, rounds: cur });
                }
            }
        }
        if batches.is_empty() {
            return Ok(0);
        }
        // 今天的在前, 然后按市场顺序, 同一个市场新的在前
        let order: HashMap<&str, usize> = self.markets.iter().enumerate().map(|(i, m)| (m.key, i)).collect();
        batches.sort_by_key(|b| {
            (
                !b.today,
                order.get(b.market.key).copied().unwrap_or(99),
                std::cmp::Reverse(b.rounds.first().map(|r| r.start_ts).unwrap_or(0)),
            )
        });
        batches.truncate(BATCHES_PER_CYCLE);
        drop(store);
        self.status.lock().unwrap().busy = true;
        let queue = Mutex::new(VecDeque::from(batches));
        let done = AtomicU64::new(0);
        let total = queue.lock().unwrap().len();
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
                        if self.stop.load(Ordering::Relaxed) {
                            return;
                        }
                        let Some(batch) = queue.lock().unwrap().pop_front() else { return };
                        let first = batch.rounds.first().map(|r| self.clock.short(r.start_ts)).unwrap_or_default();
                        let bday = batch.rounds.first().map(|r| r.day.as_str()).unwrap_or("");
                        self.set_task(&format!("拉 {} {} 起 {} 轮的成交", batch.market.label, first, batch.rounds.len()), batch.market.key, bday);
                        match self.fetch_batch(&store, &batch) {
                            Ok(n) => {
                                done.fetch_add(n as u64, Ordering::Relaxed);
                                self.version.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(e) => self.set_error(&format!("拉 {} {} 的成交失败: {e}", batch.market.label, first)),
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
        for r in &batch.rounds {
            let Some(pay) = r.pay() else { continue };
            let mine: Vec<_> = pos.iter().filter(|p| p.slug == r.slug).cloned().collect();
            let these: Vec<&Fill> = fills.iter().filter(|f| f.condition_id == r.condition_id).collect();
            let tape = crate::tape::encode(&these, r.start_ts);
            store.save_round(&r.slug, pay, &mine, these.len(), &names, &tape).map_err(|e| e.to_string())?;
        }
        Ok(batch.rounds.len())
    }

    /// 一轮的逐笔成交(单轮复盘用): 直接问接口, 在内存里留最近 30 轮
    pub fn round_fills(&self, condition_id: &str, settled: bool) -> Result<Arc<Vec<Fill>>, String> {
        let now = Clock::now();
        {
            let cache = self.live_cache.lock().unwrap();
            if let Some((_, at, fills)) = cache.iter().find(|(c, _, _)| c == condition_id) {
                // 结算了的不会再变; 还在交易的 15 秒内复用
                if settled || now - at < 15 {
                    return Ok(fills.clone());
                }
            }
        }
        let mut fills = self.client.fills_of_conditions(&[condition_id]).map_err(|e| e.to_string())?;
        fills.sort_by(|a, b| a.ts.cmp(&b.ts).then(a.tx.cmp(&b.tx)));
        let fills = Arc::new(fills);
        let mut cache = self.live_cache.lock().unwrap();
        cache.retain(|(c, _, _)| c != condition_id);
        cache.push_front((condition_id.to_string(), now, fills.clone()));
        cache.truncate(30);
        Ok(fills)
    }
}
