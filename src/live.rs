//! 单轮页现拉的成交(后台还没统计的轮次)。页面等着看, 所以和后台同步分开: 名额单独算、等得短、同一轮同时只拉一次,
//! 接口慢的时候只有单轮页受影响, 占不满网页的线程, 别的页面照常打开。

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::api::Fill;
use crate::clock::Clock;
use crate::sync::lock;

/// 最近看过的留几轮
const KEEP: usize = 30;
/// 没结算的(还在成交)、没对上的, 留几秒: 比页面自动刷新的间隔短一点, 每次刷新都是新的
const FRESH_SECS: i64 = 12;
/// 没拉成的, 隔几秒才真的再拉一次(反复刷新时不会越堵越多)
const FAIL_SECS: i64 = 10;
/// 名额满了最多等多久
const SLOT_WAIT: Duration = Duration::from_secs(3);

/// 一轮现拉的成交
#[derive(Debug, Default)]
pub struct LiveRound {
    pub fills: Vec<Fill>,
    /// 成交没对上的地方(见 audit.rs), 空 = 都对上了
    pub flaw: String,
}

/// 没拿到
#[derive(Debug, Clone, PartialEq)]
pub enum LiveErr {
    /// 同时在拉的太多了
    Busy,
    /// 接口没给
    Down(String),
}

struct Kept {
    condition: String,
    at: i64,
    settled: bool,
    round: Arc<LiveRound>,
}

/// 同时最多几个在干
pub struct Slots {
    free: Mutex<usize>,
    back: Condvar,
}

/// 占着的一个名额, 用完自动还
pub struct Slot<'a>(&'a Slots);

impl Slots {
    pub fn new(n: usize) -> Slots {
        Slots { free: Mutex::new(n.max(1)), back: Condvar::new() }
    }
    /// 占一个; 满了就等, 等过了 `wait` 还没有是 None
    pub fn take(&self, wait: Duration) -> Option<Slot<'_>> {
        let (mut free, _) = self.back.wait_timeout_while(lock(&self.free), wait, |n| *n == 0).unwrap_or_else(|e| e.into_inner());
        if *free == 0 {
            return None;
        }
        *free -= 1;
        Some(Slot(self))
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        *lock(&self.0.free) += 1;
        self.0.back.notify_one();
    }
}

pub struct Live {
    kept: Mutex<VecDeque<Kept>>,
    /// 要的东西(condition, 或者轮次的 slug) → (什么时候没拉成, 为什么)
    failed: Mutex<HashMap<String, (i64, String)>>,
    pulling: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    slots: Slots,
}

impl Live {
    /// `slots`: 同时最多几个页面在等接口
    pub fn new(slots: usize) -> Live {
        Live {
            kept: Mutex::new(VecDeque::new()),
            failed: Mutex::new(HashMap::new()),
            pulling: Mutex::new(HashMap::new()),
            slots: Slots::new(slots),
        }
    }

    /// 先占个名额, 满了等几秒还没有就算了
    fn slot(&self) -> Result<Slot<'_>, LiveErr> {
        self.slots.take(SLOT_WAIT).ok_or(LiveErr::Busy)
    }

    /// 页面要的一样东西, 现问接口。同一样(`key`)同时只问一次: 后来的等前面的问完, `have` 里有了就直接用;
    /// 刚才没问到的, 隔几秒才真的再问(不然接口不通时, 排着的一个接一个地等到超时, 把网页的线程占满)
    pub fn ask<T>(&self, key: &str, have: impl Fn() -> Option<T>, pull: impl FnOnce() -> Result<T, String>) -> Result<T, LiveErr> {
        let _slot = self.slot()?;
        let gate = {
            let mut g = lock(&self.pulling);
            g.retain(|_, m| Arc::strong_count(m) > 1);
            g.entry(key.to_string()).or_default().clone()
        };
        let _g = lock(&gate);
        if let Some(v) = have() {
            return Ok(v);
        }
        {
            let now = Clock::now();
            let mut f = lock(&self.failed);
            f.retain(|_, (at, _)| (0..FAIL_SECS).contains(&(now - *at)));
            if let Some((_, why)) = f.get(key) {
                return Err(LiveErr::Down(why.clone()));
            }
        }
        pull().map_err(|why| {
            lock(&self.failed).insert(key.to_string(), (Clock::now(), why.clone()));
            LiveErr::Down(why)
        })
    }

    #[cfg(test)]
    pub fn forget_failures(&self) {
        lock(&self.failed).clear();
    }

    /// 结算以后拉的、对得上的一直能用; 没结算的只用几秒(盘中拉的在结算以后要重新拉)
    fn kept(&self, condition: &str, settled: bool, now: i64) -> Option<Arc<LiveRound>> {
        let kept = lock(&self.kept);
        let k = kept.iter().find(|k| k.condition == condition)?;
        let last = k.settled && k.round.flaw.is_empty();
        (last || (k.settled == settled && (0..FRESH_SECS).contains(&(now - k.at)))).then(|| k.round.clone())
    }

    /// 一轮的成交: 刚拉过就用刚拉的, 不然用 `pull` 现拉
    pub fn round(&self, condition: &str, settled: bool, pull: impl FnOnce() -> Result<LiveRound, String>) -> Result<Arc<LiveRound>, LiveErr> {
        let have = || self.kept(condition, settled, Clock::now());
        if let Some(r) = have() {
            return Ok(r);
        }
        self.ask(condition, have, || {
            let round = Arc::new(pull()?);
            let mut kept = lock(&self.kept);
            kept.retain(|k| k.condition != condition);
            kept.push_front(Kept { condition: condition.to_string(), at: Clock::now(), settled, round: round.clone() });
            kept.truncate(KEEP);
            Ok(round)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    fn round(flaw: &str) -> Result<LiveRound, String> {
        Ok(LiveRound { fills: Vec::new(), flaw: flaw.into() })
    }

    /// 盘中拉的只用几秒, 结算以后要重新拉; 结算以后拉的一直能用, 没对上的除外
    #[test]
    fn settled_rounds_are_kept_open_ones_expire() {
        let l = Live::new(2);
        let n = AtomicUsize::new(0);
        let get = |settled: bool, flaw: &str| {
            l.round("c", settled, || {
                n.fetch_add(1, Ordering::Relaxed);
                round(flaw)
            })
            .unwrap()
        };
        let age = |secs: i64| lock(&l.kept)[0].at -= secs;
        get(false, "");
        get(false, "");
        assert_eq!(n.load(Ordering::Relaxed), 1);
        age(FRESH_SECS);
        get(false, "");
        assert_eq!(n.load(Ordering::Relaxed), 2);
        // 刚拉过, 但那时还没结算: 重新拉
        get(true, "差一笔");
        get(true, "");
        assert_eq!(n.load(Ordering::Relaxed), 3);
        // 没对上的过几秒重新拉
        age(FRESH_SECS);
        get(true, "");
        assert_eq!(n.load(Ordering::Relaxed), 4);
        age(86_400);
        get(true, "");
        assert_eq!(n.load(Ordering::Relaxed), 4);
    }

    /// 没拉成: 十秒内直接回原因, 不再去问; 过了再试
    #[test]
    fn failures_are_remembered_briefly() {
        let l = Live::new(1);
        let n = AtomicUsize::new(0);
        let get = || {
            l.round("c", false, || {
                n.fetch_add(1, Ordering::Relaxed);
                Err("不通".into())
            })
        };
        assert_eq!(get().unwrap_err(), LiveErr::Down("不通".into()));
        assert_eq!(get().unwrap_err(), LiveErr::Down("不通".into()));
        assert_eq!(n.load(Ordering::Relaxed), 1);
        assert!(l.round("d", false, || round("")).is_ok());
        lock(&l.failed).get_mut("c").unwrap().0 -= FAIL_SECS;
        assert!(get().is_err());
        assert_eq!(n.load(Ordering::Relaxed), 2);
    }

    /// 同一轮几个页面同时要: 只拉一次; 名额满了的等几秒就回"忙", 不会一直占着线程
    #[test]
    fn same_round_is_pulled_once_and_slots_are_limited() {
        let l = Live::new(2);
        let n = AtomicUsize::new(0);
        let slow = |c: &str| {
            l.round(c, true, || {
                n.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(300));
                round("")
            })
        };
        std::thread::scope(|s| {
            let hs: Vec<_> = (0..6).map(|_| s.spawn(|| slow("same").is_ok())).collect();
            assert!(hs.into_iter().all(|h| h.join().unwrap()));
        });
        assert_eq!(n.load(Ordering::Relaxed), 1);
        let (_a, _b) = (l.slot().unwrap(), l.slot().unwrap());
        let began = Instant::now();
        assert_eq!(slow("other").unwrap_err(), LiveErr::Busy);
        assert!((SLOT_WAIT..SLOT_WAIT * 2).contains(&began.elapsed()));
        // 拉过的不用名额
        assert!(slow("same").is_ok());
        drop(_a);
        assert!(slow("other").is_ok());
    }
}
