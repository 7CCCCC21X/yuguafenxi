//! 同步的安排: 现在该干哪些活、先干哪个、谁来干。
//!
//! 一个线程管安排: 看一遍缓存, 把该干的活按先后排好; 几个线程(`POLY_WORKERS`)从前往后领着干, 干完了叫醒它重新安排,
//! 平时没事也隔几秒看一次。活有三种:
//! - 按名字问: 收盘了还没结算的轮次, 不分市场、不管哪天开盘的, 一次问几十轮。收盘 15 秒开始问, 头两分钟 3 秒问一次, 之后慢慢放宽;
//!   收盘 2 分钟、10 分钟时各再问一次成交额: 比存的多就马上重新拉, 10 分钟那次对得上就不用再补抓;
//! - 列轮次: 一个市场的一天(挨着的几天能一次列完的一起列)。今天的半小时列一次(页面上在看的 5 分钟), 这一天全收盘以后再列最后一次,
//!   对得上才算做完;
//! - 拉成交: 结算了还没统计的轮次, 成交少的几个市场的放在一起拉。
//!
//! 先后: 按名字问 > 刚收盘的 > 没列过的 > 最近几天欠着的 > 定时重列 > 补抓 > 页面上在看的以前的日子(在看的市场先来)。
//! 补以前的日子最多占用 workers - 2 个线程, 新收盘的轮次不用排在它们后面。
//!
//! 跟着的是今天往前 `POLY_BACKFILL` 天; 停机几天再开起来, 从上次没做完的那天接着补(最多往回 `CATCH_UP` 天)。
//! 一件活没干成只影响它自己: 过会儿再试, 别的照常。

use std::cmp::Reverse;
use std::sync::atomic::AtomicUsize;
use std::sync::Condvar;

use super::*;
use crate::api::{ApiError, ErrKind, Round, SLUGS_PER_ASK};
use crate::store::CONFIRM_AFTER;

/// 收盘后多久开始问结算了没有(实测最快 17 秒, 一般 23 到 37 秒, 最慢 55 秒)
const SETTLE_FROM: i64 = 15;
/// 收盘后、平台关盘前还能成交, 拉得早的偶尔差最后一两笔: 收盘这么久先看一眼成交额, 多了就马上重新拉, 不用等到 CONFIRM_AFTER
/// (成交接口几秒就有; Gamma 记的份数量过两天 6000 多轮: 94% 收盘 90 秒内更新到最终值, 1 小时、4 小时的要一分四十几秒, 99% 在 2 分钟内)
const PEEK_AFTER: i64 = 120;
/// 结算了还没统计的轮次, 收盘这么久以内的不管哪天开盘的都补上(更早的, 页面上在看那一天才补)
const RECENT_SECS: i64 = 4 * 86_400;
/// 今天的轮次隔多久重列一次: 只为补上新开的轮次(一般提前一天就挂出来了), 等结算、核对成交额都不靠它;
/// 页面上在看的市场勤一点(正在交易的轮次成交额会变)
const RELIST: i64 = 1800;
const RELIST_SEEN: i64 = 300;
/// 停机几天以后开起来, 最多往回补几天(含今天)
const CATCH_UP: u32 = 8;
/// 这一天过完了, 但比平常少几轮、或者有轮次一直没结算: 隔这么久再列一次看看; 过完 ODD_UNTIL 以后隔久一点(DONE_AGAIN)
const RELIST_ODD: i64 = 3600;
const ODD_UNTIL: i64 = 6 * 3600;
/// 做完了的日子, 最近几天的隔这么久再列一遍核对(漏了轮次、结算价改了)
const DONE_AGAIN: i64 = 6 * 3600;
const DONE_AGAIN_DAYS: u32 = 3;
/// 按日期命名的日涨跌多往回看几天(一次就列完): 外汇周一那轮周六开盘、周二收盘
const DATED_BACK: u32 = 5;
/// 往回多少天之内, 轮次都统计好了、只差最后确认的日子接着做完
const FINISH_BACK: u32 = 14;
/// 刚收盘: 这么久以内收盘的排在最前面
const FRESH_SECS: i64 = 600;
/// 平时最多隔多久重新安排一次
const PLAN_EVERY: i64 = 5;
/// 两次安排之间至少歇多久(活一件件干完时会接连叫醒)
const PLAN_GAP: Duration = Duration::from_millis(200);
/// 挨着的几天一起列时, 大概最多列多少轮
const LIST_ROUNDS: i64 = 300;
/// 一次最多排几轮欠着的
const TODO_LIMIT: usize = 3000;
/// 页面上在看的以前的日子, 没活可干的隔多久再看一眼
const QUIET: i64 = 60;
/// 成交接口一次也没成多久算是整个断了; 断着的时候最多隔多久探一次
const OUTAGE: i64 = 60;
const PROBE: i64 = 300;

/// 活的先后(小的在前)
mod rank {
    pub const ASK: u8 = 0;
    pub const FRESH: u8 = 1;
    pub const FIRST_LIST: u8 = 2;
    pub const TODO: u8 = 3;
    pub const RELIST: u8 = 4;
    pub const RECHECK: u8 = 5;
    /// 从这里起是不急的(补以前的日子、核对做完了的日子): 占不满线程
    pub const HISTORY: u8 = 6;
    pub const DONE_AGAIN: u8 = 7;
}

/// 收盘 `age` 秒了还没结算: 隔多久再问一次。拖很久的(有争议、新开的股指系列有时要大半天)慢慢放宽
fn settle_wait(age: i64) -> i64 {
    [(120, 3), (600, 15), (1800, 60), (21_600, 300)].iter().find(|(until, _)| age <= *until).map_or(600, |(_, wait)| *wait)
}

/// 过去多久了; 记的时间在将来(系统时钟往回调过)当成很久以前, 不然要等时钟追上来才接着干
fn since(now: i64, at: i64) -> i64 {
    if at > now + 60 {
        i64::MAX
    } else {
        (now - at).max(0)
    }
}

/// 从 `at` 起可以再试了没有(比 `now` 晚得离谱的是时钟调过, 不等了)
fn may_again(now: i64, at: i64, longest: i64) -> bool {
    now >= at || at > now + longest
}

/// 一批轮次的成交
pub(super) struct Batch {
    /// 补抓(已经统计过, 收盘一阵子后再拉一次核对; 没对上的过一阵再查一遍)
    pub refetch: bool,
    pub rounds: Vec<RoundRow>,
}

/// 一件活
pub(super) enum Work {
    /// 按名字问这几轮结算了没有、成交额多少(slug, 市场)
    Ask(Vec<(String, &'static Market)>),
    /// 列一个市场这几天的轮次
    List { market: &'static Market, days: Vec<String> },
    /// 拉这几轮的成交(可以是几个市场的)
    Fetch(Batch),
}

pub(super) struct Job {
    rank: u8,
    work: Work,
}

impl Job {
    /// 这件活动的是哪些轮次、哪些(市场, 日期): 同一样东西不能两个线程同时干
    fn keys(&self) -> Vec<String> {
        match &self.work {
            Work::Ask(r) => r.iter().map(|(s, _)| s.clone()).collect(),
            Work::List { market, days } => days.iter().map(|d| format!("{} {d}", market.key)).collect(),
            Work::Fetch(b) => b.rounds.iter().map(|r| r.slug.clone()).collect(),
        }
    }

    fn history(&self) -> bool {
        self.rank >= rank::HISTORY
    }

    /// 按名字问的一直都有, 不算"在同步"
    fn quiet(&self) -> bool {
        matches!(self.work, Work::Ask(_))
    }

    /// 去掉 `taken` 里已经有的轮次 / 日子, 剩下的记进去; 什么都不剩返回 false
    fn claim(&mut self, taken: &mut HashSet<String>) -> bool {
        match &mut self.work {
            Work::Ask(r) => r.retain(|(s, _)| !taken.contains(s)),
            Work::Fetch(b) => b.rounds.retain(|r| !taken.contains(&r.slug)),
            // 几天一起列的, 有一天正在列就先不列
            Work::List { market, days } => {
                if days.iter().any(|d| taken.contains(&format!("{} {d}", market.key))) {
                    days.clear();
                }
            }
        }
        let keys = self.keys();
        let left = !keys.is_empty();
        taken.extend(keys);
        left
    }
}

/// 排好先后, 同一轮、同一天只留最前面那件活里的; `taken` 是别人正在干的
fn tidy(mut jobs: Vec<Job>, mut taken: HashSet<String>) -> VecDeque<Job> {
    jobs.sort_by_key(|j| j.rank);
    jobs.retain_mut(|j| j.claim(&mut taken));
    jobs.into()
}

/// 排好的活, 和正在干的
#[derive(Default)]
struct Line {
    jobs: VecDeque<Job>,
    /// 正在干的活动着的东西
    running: HashSet<String>,
    /// 这一次安排期间干过的(安排的人看缓存的时候它们可能还没干完): 排出来的活里有它们的先不要, 下次再排
    touched: HashSet<String>,
    /// 正在干几件(按名字问的不算)、几件不急的
    active: usize,
    history: usize,
    closed: bool,
}

#[derive(Default)]
pub(super) struct Queue {
    line: Mutex<Line>,
    more: Condvar,
}

impl Queue {
    /// 开始安排(接下来要去看缓存了)
    fn begin(&self) {
        let mut l = lock(&self.line);
        l.touched = l.running.clone();
    }

    /// 安排好了: 换掉原来排着的
    fn install(&self, jobs: Vec<Job>) {
        let mut l = lock(&self.line);
        l.jobs = tidy(jobs, l.touched.clone());
        self.more.notify_all();
    }

    /// 领一件活; 没有就等着。`history` 是不急的最多同时干几件。返回 None = 收工
    fn next(&self, history: usize) -> Option<Job> {
        let mut l = lock(&self.line);
        loop {
            if l.closed {
                return None;
            }
            let at = l.jobs.iter().position(|j| !j.history() || l.history < history);
            if let Some(j) = at.and_then(|i| l.jobs.remove(i)) {
                let keys = j.keys();
                l.running.extend(keys.iter().cloned());
                l.touched.extend(keys);
                l.active += !j.quiet() as usize;
                l.history += j.history() as usize;
                return Some(j);
            }
            l = self.more.wait(l).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// 干完了(成没成都算); 返回还排着几件
    fn finish(&self, j: &Job) -> usize {
        let mut l = lock(&self.line);
        for k in j.keys() {
            l.running.remove(&k);
        }
        l.active -= !j.quiet() as usize;
        l.history -= j.history() as usize;
        // 不急的空出了位置
        self.more.notify_all();
        l.jobs.len()
    }

    pub(super) fn close(&self) {
        let mut l = lock(&self.line);
        l.closed = true;
        l.jobs.clear();
        self.more.notify_all();
    }

    /// 除了按名字问的, 还有活在干、在排着吗
    pub(super) fn busy(&self) -> bool {
        let l = lock(&self.line);
        l.active > 0 || l.jobs.iter().any(|j| !j.quiet())
    }
}

/// 安排好的活
pub(super) struct Plan {
    jobs: Vec<Job>,
    /// 最晚到什么时候要再安排一次
    next: i64,
    /// 页面上专门在看的市场
    looking: HashSet<&'static str>,
    /// 收盘在这以后的轮次不管哪天开盘的都管; 更早的, 页面上在看那一天才管
    since: i64,
}

/// 一个市场一天的情况
struct DayNeed {
    /// 上次列的时间(没列过是 0)
    listed_at: i64,
    /// 该列一次了
    list: bool,
    /// 都收盘、结算、统计好了, 最后一次也列过了
    done: bool,
}

/// 安排时一步出错(比如一个市场的缓存读不出来)不耽误别的; 接连出错多半是缓存本身坏了, 不再往下看
struct Slips<'a> {
    engine: &'a Engine,
    n: u32,
}

impl Slips<'_> {
    fn check(&mut self, what: std::fmt::Arguments<'_>, r: rusqlite::Result<()>) -> Result<(), String> {
        let Err(e) = r else { return Ok(()) };
        self.n += 1;
        let (what, why) = (format!("安排同步时看{what}失败"), format!("读缓存出错: {e}"));
        if self.n >= 3 {
            return Err(format!("{what}: {why}"));
        }
        self.engine.set_error(&what, &why);
        Ok(())
    }
}

/// 一件活没干成
#[derive(Debug)]
pub(super) struct Fail {
    msg: String,
    /// 平台让等多久再来(秒; 没说是 0)
    wait: i64,
    /// 多半是这一批里某一轮的问题(平台不认、格式怪): 下次一轮一轮来, 别连累同一批的
    solo: bool,
    /// 平台说问得太快了: 不是这一批的问题, 下次不用拆小(拆小了请求更多)
    limited: bool,
}

impl From<String> for Fail {
    fn from(msg: String) -> Fail {
        Fail { msg, wait: 0, solo: false, limited: false }
    }
}

impl From<ApiError> for Fail {
    fn from(e: ApiError) -> Fail {
        Fail { msg: e.msg, wait: e.wait, solo: e.kind == ErrKind::Refused, limited: e.limited }
    }
}

/// 没拉成、拉到了但没对上的一轮
#[derive(Debug, Clone, Default)]
pub(super) struct Retry {
    /// 几次了、什么时候再试
    pub n: u32,
    pub next: i64,
    /// 其中几次可能是一批太多(下次拆小一点)
    pub split: u32,
    /// 拉到了, 只是成交还没对上
    pub held: bool,
    /// 从什么时候起没对上的(0 = 没有过)
    pub held_at: i64,
    /// 要单独拉
    pub solo: bool,
}

/// 没列成的一天(一个市场)
#[derive(Debug, Clone, Default)]
pub(super) struct ListFail {
    pub n: u32,
    pub next: i64,
    /// 从什么时候起一直没列成、为什么
    pub since: i64,
    pub err: String,
}

impl Engine {
    /// 看一遍缓存, 现在该干哪些活。`only`: 命令行只管这几天(页面在看的、以前欠着的都不管)
    fn plan(&self, st: &Store, only: Option<&[String]>, now: i64) -> Result<Plan, String> {
        let mut p = Plan { jobs: Vec::new(), next: now + PLAN_EVERY, looking: self.markets_in_view(now), since: now - RECENT_SECS };
        let stop = |p: Plan, why: String| if only.is_some() { Err(format!("没有同步, {why}")) } else { Ok(p) };
        if !self.same_tz(st)? {
            return stop(p, "缓存被别的程序改成按别的时区分日期了".into());
        }
        let room = self.check_disk(st);
        if room == Room::Full || st.look_only() {
            return stop(p, format!("磁盘快写满了: {}", lock(&self.disk).map(|d| d.describe()).unwrap_or_default()));
        }
        let today = self.clock.day_of(now);
        let back = |n: u32| Clock::first_day(&today, n).unwrap_or_else(|| today.clone());
        // 跟着的日子(旧的在前): 从上次没做完的那天到今天; 磁盘不多了只管今天、昨天
        let tight = room == Room::Tight;
        let base = back(self.kept(if tight { self.backfill.min(2) } else { self.backfill }));
        let from = match st.follow_from().map_err(|e| e.to_string())? {
            Some(d) if only.is_none() && !tight => d.max(back(self.kept(CATCH_UP))).min(base.clone()),
            _ => base.clone(),
        };
        let days = only.map_or_else(|| Clock::days_between(&from, &today), <[String]>::to_vec);
        let dated = only.map_or_else(|| Clock::days_between(&back(self.kept(self.backfill.max(DATED_BACK))).min(from.clone()), &today), <[String]>::to_vec);
        if let Some((ds, _)) = days.first().and_then(|d| self.clock.bounds(d)) {
            p.since = if tight { ds } else { p.since.min(ds) };
        }
        let mut slips = Slips { engine: self, n: 0 };

        let r = self.plan_ask(st, only, now, &mut p);
        slips.check(format_args!("收盘了没结算的轮次"), r)?;
        for day in days.iter().rev() {
            for m in self.markets.iter().filter(|m| !m.dated()) {
                let r = self.plan_day(st, m, day, now, &mut p);
                slips.check(format_args!(" {} {day} ", m.label), r)?;
            }
        }
        for m in self.markets.iter().filter(|m| m.dated()) {
            let r = self.plan_dated(st, m, &dated, now, &mut p);
            slips.check(format_args!(" {} ", m.label), r)?;
        }
        let near = |m: &Market, day: &String| if m.dated() { dated.contains(day) } else { days.contains(day) };
        if only.is_none() {
            // 前几天开盘、现在才统计完的(收盘晚的、停机期间收盘的): 接着做完
            for (mk, day) in st.nearly_done(&back(FINISH_BACK), &today).map_err(|e| e.to_string())? {
                if let Some(m) = self.market(&mk).filter(|m| !near(m, &day)) {
                    let r = self.plan_day(st, m, &day, now, &mut p);
                    slips.check(format_args!(" {} {day} ", m.label), r)?;
                }
            }
            // 做完了的, 最近几天的隔几小时再列一遍核对(还在跟着的上面已经看过了)
            for day in Clock::days_between(&back(DONE_AGAIN_DAYS + 1), &today) {
                for m in self.markets.iter().filter(|m| !near(m, &day)) {
                    let r = self.plan_done_again(st, m, &day, now, &mut p);
                    slips.check(format_args!(" {} {day} ", m.label), r)?;
                }
            }
        }
        let r = self.plan_fetch(st, only, now, &mut p);
        slips.check(format_args!("结算了没统计的轮次"), r)?;
        if only.is_none() && !tight {
            self.plan_history(st, &near, room, now, &mut p, &mut slips)?;
            let r = self.follow(st, &days, &from, &base, now);
            slips.check(format_args!("跟到哪天了"), r)?;
        }
        Ok(p)
    }

    /// 记下跟到哪天了: 跟着的日子里最早的、还有市场没做完的那天(都做完了就是平时开始跟的那天)
    fn follow(&self, st: &Store, days: &[String], from: &str, base: &str, now: i64) -> rusqlite::Result<()> {
        let mut first = base;
        'days: for day in days.iter().take_while(|d| d.as_str() < base) {
            for m in &self.markets {
                if self.behind(st, m, day, now)? {
                    first = day;
                    break 'days;
                }
            }
        }
        if first != from || st.follow_from()?.is_none() {
            self.saved(st.set_follow_from(first)).ok();
        }
        Ok(())
    }

    /// 这个市场的这一天还欠着没做。按日期命名的日涨跌收盘晚(外汇周一那轮要两三天)、结算有时也晚, 不等它们:
    /// 过完那天以后列过、结算了的都统计了就不算欠(收盘了没结算的按名字问, 不看是哪一天)
    fn behind(&self, st: &Store, m: &Market, day: &str, now: i64) -> rusqlite::Result<bool> {
        let (listed_at, complete) = st.day_mark(m.key, day)?;
        if complete || !m.dated() {
            return Ok(!complete);
        }
        if self.clock.bounds(day).is_some_and(|(_, de)| listed_at < de) {
            return Ok(true);
        }
        let s = st.day_status(m.key, day, now)?;
        Ok(s.fetched < s.resolved)
    }

    /// 按名字问(到时间的一起问, 不分市场): 收盘了还没结算的; 统计得早、收盘 2 分钟和 10 分钟该核对成交额的
    fn plan_ask(&self, st: &Store, only: Option<&[String]>, now: i64, p: &mut Plan) -> rusqlite::Result<()> {
        // 平台说过多久以后再来: 到时候再问
        let until = self.ask_after.load(Ordering::Relaxed);
        if !may_again(now, until, 600) {
            p.next = p.next.min(until);
            return Ok(());
        }
        // 刚收盘、还不到 15 秒的, 到时候再来看
        if let Some(end) = st.next_close(now - SETTLE_FROM)? {
            p.next = p.next.min(end + SETTLE_FROM);
        }
        let open = st.unsettled(now - GIVE_UP_SECS, now - SETTLE_FROM)?;
        let unsure = st.unsure_between(now - REFETCH_AFTER, now - PEEK_AFTER)?;
        let mut due: Vec<(String, &'static Market)> = Vec::new();
        {
            let at = lock(&self.asked_at);
            let gone = |slug: &str| at.get(slug).map_or(i64::MAX, |t| since(now, *t));
            let ours = |mk: &str, day: &String| self.market(mk).filter(|_| only.is_none_or(|d| d.contains(day)));
            for (slug, mk, day, end) in open {
                let Some(m) = ours(&mk, &day) else { continue };
                let (gone, wait) = (gone(&slug), settle_wait(now - end));
                if gone >= wait {
                    due.push((slug, m));
                } else {
                    p.next = p.next.min(now + wait - gone);
                }
            }
            for (slug, mk, day, end) in unsure {
                // 两个时候各问一次: 比存的多的马上重新拉(见 upsert_rounds); 10 分钟时成交额早定了, 还没确认的到 15 分钟补抓
                let from = if now - end < CONFIRM_AFTER { PEEK_AFTER } else { CONFIRM_AFTER };
                if let Some(m) = ours(&mk, &day).filter(|_| gone(&slug) > now - end - from) {
                    due.push((slug, m));
                }
            }
        }
        p.jobs.extend(due.chunks(SLUGS_PER_ASK).map(|c| Job { rank: rank::ASK, work: Work::Ask(c.to_vec()) }));
        Ok(())
    }

    /// 一个市场一天: 该不该列、做完了没有。还没开始的一天返回 None
    fn day_need(&self, st: &Store, m: &Market, day: &str, now: i64, p: &Plan) -> rusqlite::Result<Option<DayNeed>> {
        let Some((ds, de)) = self.clock.bounds(day).filter(|(ds, _)| *ds <= now) else { return Ok(None) };
        let relist = if p.looking.contains(m.key) { RELIST_SEEN } else { RELIST };
        if now < de {
            // 这一天还没过完, 不用细看
            let at = st.day_mark(m.key, day)?.0;
            return Ok(Some(DayNeed { listed_at: at, list: at == 0 || since(now, at) >= relist, done: false }));
        }
        let s = st.day_status(m.key, day, now)?;
        // 这一天的轮次全收盘 10 分钟以后列的那次才算数: 那时轮次齐了, 成交额也定了
        let over_at = m.last_end(de, s.max_end) + CONFIRM_AFTER;
        // 比平常少几轮、有一直没结算的: 不算做完, 隔一阵再列一次看看
        let missing = m.rounds_in(ds, de).unwrap_or(0) - s.total;
        let odd = missing > 0 || s.resolved < s.total;
        let every = match () {
            _ if now < over_at => relist,
            _ if s.listed_at < over_at => 0,
            _ if odd && now < de + ODD_UNTIL => RELIST_ODD,
            _ if odd => DONE_AGAIN,
            _ => i64::MAX,
        };
        let list = s.listed_at == 0 || since(now, s.listed_at) >= every;
        if missing > 0 && now >= over_at && s.listed_at >= over_at && lock(&self.said).insert(format!("{} {day}", m.key)) {
            crate::log_ts("同步", &format!("{} {day} 列出来 {} 轮, 比平常少 {missing} 轮, 过一阵再列一次看看", m.label, s.total));
        }
        let done = !list && now >= over_at && !odd && s.fetched == s.total;
        Ok(Some(DayNeed { listed_at: s.listed_at, list, done }))
    }

    /// 最近的一天: 该列就列, 做完了就记下
    fn plan_day(&self, st: &Store, m: &'static Market, day: &str, now: i64, p: &mut Plan) -> rusqlite::Result<()> {
        if st.day_mark(m.key, day)?.1 {
            return self.plan_done_again(st, m, day, now, p);
        }
        let Some(n) = self.day_need(st, m, day, now, p)? else { return Ok(()) };
        if n.done {
            self.finish_day(st, m, day, now, rank::RECHECK, p)?;
        } else if n.list && self.may_list(m, day, now) {
            let rank = if n.listed_at == 0 { rank::FIRST_LIST } else { rank::RELIST };
            p.jobs.push(Job { rank, work: Work::List { market: m, days: vec![day.to_string()] } });
        }
        Ok(())
    }

    /// 做完了的一天: 最近几天的, 隔几小时再列一遍核对
    fn plan_done_again(&self, st: &Store, m: &'static Market, day: &str, now: i64, p: &mut Plan) -> rusqlite::Result<()> {
        if self.done_again(st.day_mark(m.key, day)?, day, now) && self.may_list(m, day, now) {
            p.jobs.push(Job { rank: rank::DONE_AGAIN, work: Work::List { market: m, days: vec![day.to_string()] } });
        }
        Ok(())
    }

    fn done_again(&self, (listed_at, complete): (i64, bool), day: &str, now: i64) -> bool {
        complete && since(now, listed_at) >= DONE_AGAIN && Clock::first_day(&self.clock.day_of(now), DONE_AGAIN_DAYS + 1).is_some_and(|d| day >= d.as_str())
    }

    /// 按日期命名的日涨跌: 一天最多一轮, 最近几天一次列完
    fn plan_dated(&self, st: &Store, m: &'static Market, days: &[String], now: i64, p: &mut Plan) -> rusqlite::Result<()> {
        let mut due = u8::MAX;
        for day in days {
            let mark = st.day_mark(m.key, day)?;
            if mark.1 {
                if self.done_again(mark, day, now) {
                    due = due.min(rank::DONE_AGAIN);
                }
                continue;
            }
            let Some(n) = self.day_need(st, m, day, now, p)? else { continue };
            if n.done {
                self.finish_day(st, m, day, now, rank::RECHECK, p)?;
            } else if n.list {
                due = due.min(if n.listed_at == 0 { rank::FIRST_LIST } else { rank::RELIST });
            }
        }
        if due < u8::MAX && days.iter().all(|d| self.may_list(m, d, now)) {
            p.jobs.push(Job { rank: due, work: Work::List { market: m, days: days.to_vec() } });
        }
        Ok(())
    }

    /// 轮次都统计好了的一天: 逐笔成交都在、也没有还要补抓的, 就是做完了; 不然把差的排上
    fn finish_day(&self, st: &Store, m: &Market, day: &str, now: i64, rank: u8, p: &mut Plan) -> rusqlite::Result<()> {
        // 统计过、但没有逐笔成交的(很老的版本存的, 或者存的坏了)
        let bare = st.pending(m.key, day)?;
        if bare.is_empty() && st.refetch_due(m.key, day, i64::MAX)?.is_empty() {
            return st.mark_complete(m.key, day);
        }
        p.jobs.extend(self.batches(bare.into_iter().filter(|r| self.may_try(&r.slug, now)), rank, false));
        Ok(())
    }

    /// 结算了还没统计的、该补抓的、没对上该再查的。只看收盘在 `p.since` 以后的(`only` 的几天除外)
    fn plan_fetch(&self, st: &Store, only: Option<&[String]>, now: i64, p: &mut Plan) -> rusqlite::Result<()> {
        self.catch_recovery(now);
        let (mut todo, mut again) = (Vec::new(), Vec::new());
        match only {
            Some(days) => {
                for day in days {
                    for m in &self.markets {
                        todo.extend(st.pending(m.key, day)?.into_iter().filter(|r| !r.fetched));
                        again.extend(st.refetch_due(m.key, day, now)?);
                    }
                }
            }
            None => {
                let keys: Vec<&str> = self.markets.iter().map(|m| m.key).collect();
                todo = st.unfetched(&keys, p.since, TODO_LIMIT)?;
                again = st.refetch_due_since(&keys, p.since, now, TODO_LIMIT)?;
            }
        }
        // 刚结算、还不到能拉的时候的, 到时候再来看
        if let Some(at) = todo.iter().map(|r| r.end_ts + GRACE_SECS).filter(|t| *t > now).min() {
            p.next = p.next.min(at);
        }
        todo.retain(|r| self.ready(r, now));
        again.retain(|r| self.ready(r, now));
        // 收盘晚的在前, 同时收盘的按市场顺序; 欠着的里面, 页面上专门在看的市场先来
        let order: HashMap<&str, usize> = self.markets.iter().enumerate().map(|(i, m)| (m.key, i)).collect();
        let place = |r: &RoundRow| (Reverse(r.end_ts), order.get(r.market.as_str()).copied().unwrap_or(usize::MAX));
        todo.sort_by_key(place);
        again.sort_by_key(place);
        let mut old = todo.split_off(todo.partition_point(|r| r.end_ts > now - FRESH_SECS));
        old.sort_by_key(|r| !p.looking.contains(r.market.as_str()));
        p.jobs.extend(self.batches(todo, rank::FRESH, false));
        p.jobs.extend(self.batches(old, rank::TODO, false));
        p.jobs.extend(self.batches(again, rank::RECHECK, true));
        // 多取一些再挑: 过会儿才能再试的排在前面时, 别把后面的挡住了
        let flawed = st.flawed_due(now, RECHECK_AT_ONCE * 10)?.into_iter();
        let flawed = flawed.filter(|r| self.market(&r.market).is_some() && self.may_try(&r.slug, now) && only.is_none_or(|d| d.contains(&r.day)));
        p.jobs.extend(flawed.take(RECHECK_AT_ONCE).map(|r| Job { rank: rank::RECHECK, work: Work::Fetch(Batch { refetch: true, rounds: vec![r] }) }));
        Ok(())
    }

    /// 页面上在看的以前的日子: 在看的那个市场先来, 再是"全部市场"页的; 新的日子在前。一次只排够干一阵子的。
    /// 全部市场的一天要 0.2 GB, 看一眼近 30 天就是 6 GB: 磁盘剩得不多时先不补它们, 留给今天、以后的
    fn plan_history(&self, st: &Store, near: &dyn Fn(&Market, &String) -> bool, room: Room, now: i64, p: &mut Plan, slips: &mut Slips) -> Result<(), String> {
        let enough = p.jobs.len() + self.workers * 3;
        let mut seen: HashSet<(&'static str, String)> = HashSet::new();
        for (m, day) in self.viewed(now, room == Room::Plenty) {
            if p.jobs.len() >= enough {
                break;
            }
            let key = (m.key, day);
            if near(m, &key.1) || seen.contains(&key) || lock(&self.quiet).get(&key).is_some_and(|t| !may_again(now, *t, QUIET)) {
                continue;
            }
            let before = p.jobs.len();
            let r = self.plan_old_day(st, m, &key.1, now, p, &mut seen);
            let idle = r.is_ok() && p.jobs.len() == before;
            slips.check(format_args!(" {} {} ", m.label, key.1), r)?;
            if idle {
                let mut q = lock(&self.quiet);
                if q.len() > 20_000 {
                    q.retain(|_, t| *t > now);
                }
                q.insert(key.clone(), now + QUIET);
            }
            seen.insert(key);
        }
        Ok(())
    }

    fn plan_old_day(&self, st: &Store, m: &'static Market, day: &str, now: i64, p: &mut Plan, seen: &mut HashSet<(&'static str, String)>) -> rusqlite::Result<()> {
        if st.day_mark(m.key, day)?.1 {
            return Ok(());
        }
        let Some(n) = self.day_need(st, m, day, now, p)? else { return Ok(()) };
        if n.done {
            return self.finish_day(st, m, day, now, rank::HISTORY, p);
        }
        if n.list && self.may_list(m, day, now) {
            let mut days = vec![day.to_string()];
            // 没列过的: 往前挨着的几天要是也在看、也没列过, 一起列
            let max = (LIST_ROUNDS * m.secs / 86_400).clamp(1, 31) as usize;
            while n.listed_at == 0 && days.len() < max {
                let Some(d) = Clock::first_day(&days[days.len() - 1], 2) else { break };
                let key = (m.key, d);
                if !self.is_viewed(m, &key.1, now) || seen.contains(&key) || st.day_mark(m.key, &key.1)?.0 != 0 || !self.may_list(m, &key.1, now) {
                    break;
                }
                days.push(key.1.clone());
                seen.insert(key);
            }
            days.reverse();
            p.jobs.push(Job { rank: rank::HISTORY, work: Work::List { market: m, days } });
        }
        if n.listed_at == 0 {
            return Ok(());
        }
        // 收盘不久的已经在 plan_fetch 里排过了
        let until = p.since;
        let old = |r: &RoundRow| r.end_ts <= until && self.ready(r, now);
        let todo: Vec<RoundRow> = st.pending(m.key, day)?.into_iter().rev().filter(old).collect();
        p.jobs.extend(self.batches(todo, rank::HISTORY, false));
        let again: Vec<RoundRow> = st.refetch_due(m.key, day, now)?.into_iter().rev().filter(old).collect();
        p.jobs.extend(self.batches(again, rank::HISTORY, true));
        Ok(())
    }

    /// 分批: 一批最多 20 轮、成交额别太大(成交多的轮次单独一批); 几个市场的可以放在一批里。
    /// 失败过的一次比一次少(20 → 10 → 5 → 2 → 1): 可能是一批太多接口算不过来, 也可能是其中一轮有问题
    fn batches(&self, rows: impl IntoIterator<Item = RoundRow>, rank: u8, refetch: bool) -> Vec<Job> {
        let job = |rounds: Vec<RoundRow>| Job { rank, work: Work::Fetch(Batch { refetch, rounds }) };
        let mut out: Vec<(Reverse<usize>, Job)> = Vec::new();
        // 一批最多几轮 → 正在攒的那一批、成交额一共多少
        let mut open: BTreeMap<Reverse<usize>, (Vec<RoundRow>, f64)> = BTreeMap::new();
        for r in rows {
            let cap = match lock(&self.round_fails).get(&r.slug) {
                Some(f) if f.solo => 1,
                Some(f) if !f.held => BATCH_ROUNDS >> f.split.min(4),
                _ => BATCH_ROUNDS,
            };
            let (cur, vol) = open.entry(Reverse(cap)).or_default();
            if cur.len() >= cap || (!cur.is_empty() && *vol + r.volume > BATCH_VOLUME) {
                out.push((Reverse(cap), job(std::mem::take(cur))));
                *vol = 0.0;
            }
            *vol += r.volume;
            cur.push(r);
        }
        out.extend(open.into_iter().filter(|(_, (cur, _))| !cur.is_empty()).map(|(cap, (cur, _))| (cap, job(cur))));
        // 失败过的排在后面
        out.sort_by_key(|(cap, _)| *cap);
        out.into_iter().map(|(_, j)| j).collect()
    }

    // ---------- 干活 ----------

    /// 干一件活: 出错、panic 都记下来, 过会儿再试, 不影响别的; 返回处理好了几轮成交
    fn do_job(&self, job: &Job) -> usize {
        let text = describe(&job.work, &self.clock);
        let task = self.start_task(&job.work, &text);
        let r = catch_unwind(AssertUnwindSafe(|| {
            let st = self.open_store()?;
            match &job.work {
                Work::Ask(rounds) => self.ask(&st, rounds).map(|_| 0),
                Work::List { market, days } => self.list_days(&st, market, days).map(|_| 0),
                Work::Fetch(b) => self.fetch(&st, b),
            }
        }));
        self.end_task(task);
        if let Work::Ask(rounds) = &job.work {
            // 问没问成都记上时间: 接口不通时也按同样的间隔再问
            let now = Clock::now();
            let mut at = lock(&self.asked_at);
            if at.len() > 4096 {
                at.retain(|_, t| since(now, *t) < 3600);
            }
            at.extend(rounds.iter().map(|(s, _)| (s.clone(), now)));
        }
        let fail = match r {
            Ok(Ok(n)) => return n,
            Ok(Err(f)) => f,
            Err(p) => Fail { solo: true, ..Fail::from(format!("出了意外(已恢复, 稍后再试): {}", panic_text(&*p))) },
        };
        if self.stop.load(Ordering::Acquire) {
            return 0;
        }
        self.set_error(&format!("{text}失败"), &fail.msg);
        match &job.work {
            Work::Ask(_) if fail.wait > 0 => self.ask_after.store(Clock::now() + fail.wait, Ordering::Relaxed),
            Work::Ask(_) => {}
            Work::List { market, days } => self.list_later(market, days, &fail),
            Work::Fetch(b) => self.try_later(&b.rounds, Some(&fail)),
        }
        0
    }

    /// 按名字问几轮: 结算了的存下来(接着就会排上拉成交); 收盘一阵了、成交额和存的对得上的不用再补抓
    fn ask(&self, st: &Store, rounds: &[(String, &'static Market)]) -> Result<(), Fail> {
        let asked = Clock::now();
        let slugs: Vec<&str> = rounds.iter().map(|(s, _)| s.as_str()).collect();
        let got = self.client.rounds_by_slug(&slugs, &self.budget())?;
        // 没结算的不存: 成交额每次都在变, 等列轮次的时候再更新
        let mut done: HashMap<&'static str, Vec<Round>> = HashMap::new();
        for g in got.into_iter().filter(|g| g.pay.is_some()) {
            if let Some((_, m)) = rounds.iter().find(|(s, _)| *s == g.slug) {
                done.entry(m.key).or_default().push(g);
            }
        }
        for (mk, list) in done {
            self.saved(st.upsert_rounds(mk, &list, &self.clock))?;
            self.saved(st.confirm_by_volume(&list, asked))?;
        }
        Ok(())
    }

    /// 列一个市场这几天的轮次
    fn list_days(&self, st: &Store, m: &'static Market, days: &[String]) -> Result<(), Fail> {
        let asked = Clock::now();
        let bounds: Vec<(i64, i64)> = days.iter().filter_map(|d| self.clock.bounds(d)).collect();
        let (end_min, end_max) = bounds.iter().map(|(ds, de)| m.end_window(*ds, *de)).fold((i64::MAX, i64::MIN), |a, b| (a.0.min(b.0), a.1.max(b.1)));
        let list = self.client.rounds_ending(m.series_id, &m.slug_prefix(), end_min, end_max, &self.budget())?;
        let renamed = list.renamed();
        let rounds: Vec<Round> = list.rounds.into_iter().filter(|r| bounds.iter().any(|(ds, de)| (*ds..*de).contains(&r.start_ts))).collect();
        self.saved(st.upsert_rounds(m.key, &rounds, &self.clock))?;
        self.saved(st.confirm_by_volume(&rounds, asked))?;
        if list.broken > 0 {
            // 不知道解不出来的是哪一天的: 都不算列过了, 过会儿再列
            return Err(Fail::from(format!("有 {} 轮解不出来(格式变了?), 解得出来的 {} 轮已经存下", list.broken, rounds.len())));
        }
        if let Some(why) = renamed {
            return Err(Fail::from(why));
        }
        self.saved(st.set_listed(m.key, days, asked))?;
        let mut f = lock(&self.list_fails);
        for d in days {
            f.remove(&(m.key, d.clone()));
        }
        Ok(())
    }

    /// 拉一批成交; 返回处理好了几轮
    fn fetch(&self, st: &Store, b: &Batch) -> Result<usize, Fail> {
        let got = self.fetch_batch(st, b)?;
        self.version.fetch_add(1, Ordering::Relaxed);
        let (held, ok): (Vec<&RoundRow>, Vec<&RoundRow>) = b.rounds.iter().partition(|r| got.held.contains(&r.slug));
        {
            let mut f = lock(&self.round_fails);
            for r in ok {
                f.remove(&r.slug);
            }
        }
        self.try_later(held, None);
        Ok(got.done)
    }

    // ---------- 什么时候再试 ----------

    /// 现在能拉成交了没有: 收盘够久了, 失败过的也到再试的时候了
    fn ready(&self, r: &RoundRow, now: i64) -> bool {
        r.end_ts + GRACE_SECS <= now && self.may_try(&r.slug, now)
    }

    pub(super) fn may_try(&self, slug: &str, now: i64) -> bool {
        lock(&self.round_fails).get(slug).is_none_or(|r| may_again(now, r.next, 7200))
    }

    pub(super) fn failed_before(&self, slug: &str) -> bool {
        lock(&self.round_fails).contains_key(slug)
    }

    /// 这一轮从什么时候起拉到了但没对上
    pub(super) fn held_since(&self, slug: &str) -> Option<i64> {
        lock(&self.round_fails).get(slug).map(|r| r.held_at).filter(|t| *t > 0)
    }

    /// 成交接口整个断了一阵(一分钟以上一次也没成)、现在刚通: 断的时候没拉成的马上再来, 不用等到原来排的时间(越等越长, 最多 1 小时)
    fn catch_recovery(&self, now: i64) {
        let h = self.client.health().1;
        if h.down(now, OUTAGE) {
            self.trades_out.store(true, Ordering::Relaxed);
        } else if h.fails == 0 && self.trades_out.swap(false, Ordering::Relaxed) {
            lock(&self.round_fails).values_mut().filter(|r| !r.held).for_each(|r| r.next = 0);
        }
    }

    /// 没拉成(`fail`)、拉到了但没对上(None)的轮次过会儿再试: 刚收盘的 15 秒、30 秒、1 分钟 ……, 别的 1 分钟、2 分钟 …… 最多 1 小时;
    /// 平台让等更久的听平台的
    fn try_later<'a>(&self, rounds: impl IntoIterator<Item = &'a RoundRow>, fail: Option<&Fail>) {
        let now = Clock::now();
        let out = fail.is_some() && self.client.health().1.down(now, OUTAGE);
        let mut f = lock(&self.round_fails);
        // 接口整个断着: 都在等的话, 让这一轮早点来, 探一下通了没有(通了别的马上跟上, 见 catch_recovery)
        let mut probe = out && !f.values().any(|x| !x.held && x.next > now && x.next <= now + PROBE);
        if f.len() >= 5000 {
            f.retain(|_, r| r.next >= now - 86_400);
        }
        for r in rounds {
            let e = f.entry(r.slug.clone()).or_default();
            e.n += 1;
            e.split += fail.is_none_or(|x| !x.limited) as u32;
            e.held = fail.is_none();
            if e.held && e.held_at == 0 {
                e.held_at = now;
            }
            e.solo |= fail.is_some_and(|x| x.solo);
            let first = if now - r.end_ts < FRESH_SECS { 15i64 } else { 60 };
            let wait = (first << (e.n - 1).min(8)).min(if std::mem::take(&mut probe) { PROBE } else { 3600 });
            e.next = now + wait.max(fail.map_or(0, |x| x.wait));
        }
    }

    /// 这一天上次没列成的, 还没到再试的时候就先不列
    fn may_list(&self, m: &Market, day: &str, now: i64) -> bool {
        lock(&self.list_fails).get(&(m.key, day.to_string())).is_none_or(|f| may_again(now, f.next, 3600))
    }

    /// 没列成: 10 秒、20 秒、40 秒 …… 最多 5 分钟再试
    fn list_later(&self, m: &'static Market, days: &[String], fail: &Fail) {
        let now = Clock::now();
        let mut f = lock(&self.list_fails);
        if f.len() >= 5000 {
            f.retain(|_, x| x.next >= now - 86_400);
        }
        for d in days {
            let x = f.entry((m.key, d.clone())).or_default();
            if x.n == 0 {
                x.since = now;
            }
            x.n += 1;
            x.next = now + (5i64 << x.n.min(6)).min(300).max(fail.wait);
            x.err = short_error(&fail.msg).to_string();
        }
    }

    // ---------- 一直跑 / 跑完为止 ----------

    /// 后台一直跑: 几个线程干活, 这个线程安排
    pub fn run_forever(self: Arc<Self>) {
        self.planned_at.store(Clock::now(), Ordering::Relaxed);
        let kinds = self.rpc.as_ref().map(|_| {
            let me = self.clone();
            std::thread::spawn(move || me.kinds_forever())
        });
        std::thread::scope(|scope| {
            for _ in 0..self.workers {
                scope.spawn(|| {
                    while let Some(job) = self.queue.next(self.workers.saturating_sub(2).max(1)) {
                        self.do_job(&job);
                        let left = self.queue.finish(&job);
                        // 问完、列完多半马上就有新活; 拉成交的等快干完了再重新安排
                        if !matches!(job.work, Work::Fetch(_)) || left < self.workers {
                            self.poke();
                        }
                    }
                });
            }
            while !self.stop.load(Ordering::Acquire) {
                let (started, now) = (Instant::now(), Clock::now());
                self.queue.begin();
                // 出了意外(panic)也不能让后台同步就此停掉
                let r = catch_unwind(AssertUnwindSafe(|| self.plan(&*self.open_store()?, None, now)))
                    .unwrap_or_else(|p| Err(format!("出了意外(已恢复, 稍后接着来): {}", panic_text(&*p))));
                let wait = match r {
                    Ok(p) => {
                        self.queue.install(p.jobs);
                        self.planned_at.store(now, Ordering::Relaxed);
                        (p.next - now).clamp(1, PLAN_EVERY)
                    }
                    Err(e) => {
                        self.set_error("安排同步失败", &e);
                        PLAN_EVERY
                    }
                };
                self.sleep(wait as u64);
                let gap = PLAN_GAP.saturating_sub(started.elapsed());
                if !gap.is_zero() && !self.stop.load(Ordering::Acquire) {
                    std::thread::sleep(gap);
                }
            }
            self.queue.close();
        });
        if let Some(h) = kinds {
            let _ = h.join();
        }
    }

    /// 安排一次、干完, 再安排 …… 直到没有现在就能干的活(过会儿才能再试的不等); 返回处理好了几轮成交。
    /// `say`: 每干完一批成交报一次到现在一共几轮
    pub(super) fn drain(&self, only: Option<&[String]>, say: &(dyn Fn(usize) + Sync)) -> Result<usize, String> {
        let total = AtomicUsize::new(0);
        while !self.stop.load(Ordering::Acquire) {
            let jobs = tidy(self.plan(&*self.open_store()?, only, Clock::now())?.jobs, HashSet::new());
            if jobs.is_empty() {
                break;
            }
            let threads = self.workers.min(jobs.len());
            let jobs = Mutex::new(jobs);
            std::thread::scope(|scope| {
                for _ in 0..threads {
                    scope.spawn(|| loop {
                        let Some(job) = lock(&jobs).pop_front().filter(|_| !self.stop.load(Ordering::Acquire)) else { return };
                        let n = self.do_job(&job);
                        if n > 0 {
                            say(total.fetch_add(n, Ordering::Relaxed) + n);
                        }
                    });
                }
            });
        }
        Ok(total.into_inner())
    }
}

/// 几天写成一段: "2026-12-20" / "2026-12-18 ~ 2026-12-22"
fn span_text(days: &[String]) -> String {
    match days {
        [] => String::new(),
        [d] => d.clone(),
        [a, .., b] => format!("{a} ~ {b}"),
    }
}

/// 一件活写成一句话(页面上"同步中 · ……"、日志里用)
fn describe(w: &Work, clock: &Clock) -> String {
    match w {
        Work::Ask(r) => format!("查 {} 轮结算了没有、成交额多少", r.len()),
        Work::List { market, days } => format!("列出 {} {} 的轮次", market.label, span_text(days)),
        Work::Fetch(b) => {
            let what = if b.refetch { "补抓" } else { "拉" };
            let names: std::collections::BTreeSet<&str> = b.rounds.iter().map(|r| r.market.as_str()).collect();
            let first = b.rounds.first().and_then(|r| crate::markets::find(&r.market)).map_or("", |m| m.label);
            let who = if names.len() > 1 { format!("{first} 等 {} 个市场", names.len()) } else { first.to_string() };
            let from = b.rounds.iter().map(|r| r.start_ts).min().map(|t| clock.short(t)).unwrap_or_default();
            match b.rounds.len() {
                1 => format!("{what} {who} {from} 的成交"),
                n => format!("{what} {who} {from} 起 {n} 轮的成交"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markets::find;

    const M: &str = "btc-updown-4h";

    /// 不联网、只看怎么安排的引擎
    fn planner(name: &str, markets: &[&str]) -> (Engine, Store, std::path::PathBuf) {
        let db = std::env::temp_dir().join(format!("poly_plan_{}_{name}.db", std::process::id()));
        rm(&db);
        let clock = Clock::new("Asia/Shanghai").unwrap();
        let ms = markets.iter().map(|k| find(k).unwrap()).collect();
        let mut e = Engine::new(Arc::new(Client::with_bases("http://127.0.0.1:9", "http://127.0.0.1:9")), db.clone(), clock.clone(), ms, 2, 4);
        e.space = Box::new(|_| Some((50 << 30, 100 << 30)));   // 不看跑测试的这台机器还剩多少磁盘
        let st = Store::open(&db, &clock).unwrap();
        (e, st, db)
    }

    fn rm(db: &std::path::Path) {
        for tail in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{tail}", db.display()));
        }
    }

    fn round(market: &str, start: i64, secs: i64, pay: Option<(f64, f64)>) -> Round {
        let slug = format!("{market}-{start}");
        Round {
            event_id: slug.clone(),
            condition_id: format!("0x{start:x}{}", market.len()),
            title: String::new(),
            start_ts: start,
            end_ts: start + secs,
            pay,
            closed: pay.is_some(),
            fee_rate: 0.01,
            fee_exp: 1.0,
            volume: 10.0,
            token_up: String::new(),
            token_down: String::new(),
            slug,
        }
    }

    /// 一件活写成一个词: "L 市场 天数"、"S 几轮"、"F 几轮"、"R 几轮"(补抓)
    fn words(jobs: &[Job]) -> Vec<String> {
        jobs.iter()
            .map(|j| match &j.work {
                Work::Ask(r) => format!("S{}", r.len()),
                Work::List { market, days } => format!("L {} {}", market.key, span_text(days)),
                Work::Fetch(b) => format!("{}{}", if b.refetch { "R" } else { "F" }, b.rounds.len()),
            })
            .collect()
    }

    /// 一天从开始到做完: 今天的几分钟列一次, 全收盘 10 分钟后再列最后一次, 都统计好了、不用再补抓了才算做完;
    /// 少列出来几轮的不算做完, 隔一阵再列
    #[test]
    fn a_day_from_start_to_finish() {
        let (e, st, db) = planner("day", &[M]);
        let day = "2026-12-20".to_string();
        let only = std::slice::from_ref(&day);
        let (ds, de) = e.clock.bounds(&day).unwrap();
        let plan = |now: i64| words(&e.plan(&st, Some(only), now).unwrap().jobs);
        let list = [format!("L {M} {day}")];
        let none: [String; 0] = [];
        // 还没到这一天; 到了: 列; 列过了半小时内不列
        assert_eq!(plan(ds - 1), none);
        assert_eq!(plan(ds + 10), list);
        let mut rounds: Vec<Round> = (0..5).map(|i| round(M, ds + i * 14_400, 14_400, None)).collect();
        st.upsert_rounds(M, &rounds, &e.clock).unwrap();
        st.set_listed(M, only, ds + 10).unwrap();
        assert_eq!(plan(ds + 10 + RELIST - 1), none);
        assert_eq!(plan(ds + 10 + RELIST), list);
        // 全结算、统计好了
        for r in &mut rounds {
            r.pay = Some((1.0, 0.0));
        }
        st.upsert_rounds(M, &rounds, &e.clock).unwrap();
        for r in &rounds {
            st.save_round(&r.slug, (1.0, 0.0), &[], 0, &HashMap::new(), &[1]).unwrap();
        }
        let over = de + 14_400 + CONFIRM_AFTER;
        // 最后一次: 这一天最晚的一轮收盘 10 分钟以后
        st.set_listed(M, only, over - 1).unwrap();
        assert_eq!(plan(over - 1), none);
        assert_eq!(plan(over), list);
        st.set_listed(M, only, over).unwrap();
        // 只有 5 轮, 该有 6 轮: 不算做完, 一小时后再列一次
        assert_eq!(plan(over + 60), none);
        assert!(!st.day_mark(M, &day).unwrap().1);
        assert_eq!(plan(over + RELIST_ODD), list);
        // 过了大半天还是少: 6 小时看一次
        let later = de + ODD_UNTIL + 10;
        st.set_listed(M, only, later).unwrap();
        assert_eq!(plan(later + RELIST_ODD), none);
        assert_eq!(plan(later + DONE_AGAIN), list);
        // 补上了
        let last = round(M, ds + 5 * 14_400, 14_400, Some((0.0, 1.0)));
        st.upsert_rounds(M, std::slice::from_ref(&last), &e.clock).unwrap();
        assert_eq!(plan(later + 60), ["F1"]);
        st.save_round(&last.slug, (0.0, 1.0), &[], 0, &HashMap::new(), &[1]).unwrap();
        assert_eq!(plan(later + 60), none);
        assert!(st.day_mark(M, &day).unwrap().1);
        // 做完了的, 这几天里隔 6 小时再列一遍核对; 再往后不列了
        assert_eq!(plan(later + DONE_AGAIN), list);
        assert_eq!(plan(de + 4 * 86_400), none);
        // 又列出来新的一轮: 接着做
        st.upsert_rounds(M, &[round(M, ds + 7200, 14_400, Some((1.0, 0.0)))], &e.clock).unwrap();
        assert_eq!(plan(later + 61), ["F1"]);
        drop(st);
        rm(&db);
    }

    /// 停机几天再开起来: 从上次没做完的那天接着跟, 中间一次都没列过的日子也补上; 都做完了就只跟平时那两天。
    /// 只留几天的, 不补要删掉的日子
    #[test]
    fn catches_up_after_downtime() {
        let (mut e, st, db) = planner("follow", &[M]);
        let day = |n: u32| Clock::first_day(&e.clock.today(), n).unwrap();
        let (d1, d2, d3, d5, d9) = (day(1), day(2), day(3), day(5), day(9));
        let now = Clock::now();
        let days = |e: &Engine| {
            let mut v: Vec<String> = e.plan(&st, None, now).unwrap().jobs.iter().filter_map(|j| if let Work::List { days, .. } = &j.work { Some(days.concat()) } else { None }).collect();
            v.sort();
            v
        };
        // 新缓存: 只有昨天、今天
        assert_eq!(days(&e), [d2.clone(), d1.clone()]);
        assert_eq!(st.follow_from().unwrap(), Some(d2.clone()));
        // 上次跟到 5 天前
        st.set_follow_from(&d5).unwrap();
        assert_eq!(days(&e), [d5.clone(), day(4), d3.clone(), d2.clone(), d1.clone()]);
        // 最早那天做完了: 往后挪
        st.set_listed(M, std::slice::from_ref(&d5), now).unwrap();
        st.mark_complete(M, &d5).unwrap();
        assert_eq!(days(&e).len(), 4);
        assert_eq!(st.follow_from().unwrap(), Some(day(4)));
        // 停了太久的最多往回 CATCH_UP 天
        st.set_follow_from(&d9).unwrap();
        assert_eq!(days(&e).first(), Some(&day(CATCH_UP)));
        e.keep_days = 3;
        assert_eq!(days(&e), [d3, d2, d1]);
        drop(st);
        rm(&db);
    }

    /// 收盘 2 分钟、10 分钟时各按名字问一次成交额; 问过了就不再问, 没确认的到 15 分钟补抓
    #[test]
    fn volume_is_checked_once_by_name() {
        let (e, st, db) = planner("volume", &["btc-updown-5m"]);
        let m = "btc-updown-5m";
        let now = Clock::now();
        let r = round(m, now / 300 * 300 - 300 - 3600, 300, Some((1.0, 0.0)));
        st.upsert_rounds(m, std::slice::from_ref(&r), &e.clock).unwrap();
        st.save_round(&r.slug, (1.0, 0.0), &[], 0, &HashMap::new(), &[1]).unwrap();
        st.conn.execute("UPDATE rounds SET fetched_at = end_ts + 40, checked_at = 0", []).unwrap();
        let only = [e.clock.day_of(r.start_ts)];
        st.set_listed(m, &only, now).unwrap();
        let plan = |t: i64| words(&e.plan(&st, Some(&only), r.end_ts + t).unwrap().jobs).into_iter().filter(|w| !w.starts_with('L')).collect::<Vec<_>>();
        // 等结算时问过的不算, 到了时候以后问过的才算
        let asked = |t: i64| lock(&e.asked_at).insert(r.slug.clone(), r.end_ts + t);
        asked(PEEK_AFTER - 1);
        assert!(plan(PEEK_AFTER - 1).is_empty());
        assert_eq!((plan(PEEK_AFTER), plan(PEEK_AFTER + 200)), (vec!["S1".to_string()], vec!["S1".to_string()]));
        asked(PEEK_AFTER);
        assert!(plan(PEEK_AFTER + 5).is_empty() && plan(CONFIRM_AFTER - 1).is_empty());
        assert_eq!(plan(CONFIRM_AFTER), ["S1"]);
        asked(CONFIRM_AFTER - 1);
        assert_eq!(plan(CONFIRM_AFTER + 100), ["S1"]);
        asked(CONFIRM_AFTER + 100);
        assert!(plan(CONFIRM_AFTER + 110).is_empty());
        assert_eq!(plan(REFETCH_AFTER), ["R1"]);
        st.confirm_by_volume(std::slice::from_ref(&r), r.end_ts + CONFIRM_AFTER).unwrap();
        drop(st);
        rm(&db);
    }

    /// 收盘不久就统计了的: 没确认过之前这一天不算做完, 到了时间补抓一次
    #[test]
    fn unconfirmed_rounds_keep_the_day_open() {
        let (e, st, db) = planner("unsure", &["nvda-updown-1h"]);
        let m = "nvda-updown-1h";
        let day = "2026-12-21".to_string();
        let only = std::slice::from_ref(&day);
        let (ds, de) = e.clock.bounds(&day).unwrap();
        let r = round(m, ds + 22 * 3600, 3600, Some((1.0, 0.0)));
        st.upsert_rounds(m, std::slice::from_ref(&r), &e.clock).unwrap();
        st.save_round(&r.slug, (1.0, 0.0), &[], 0, &HashMap::new(), &[1]).unwrap();
        st.conn.execute("UPDATE rounds SET fetched_at = end_ts + 40, checked_at = 0", []).unwrap();
        // 个股只在交易时段开, 不知道该有几轮; 一轮收盘最晚在 de + 1 小时
        let over = de + 3600 + CONFIRM_AFTER;
        st.set_listed(m, only, over).unwrap();
        let plan = |now: i64| words(&e.plan(&st, Some(only), now).unwrap().jobs);
        assert_eq!((plan(over), st.day_mark(m, &day).unwrap().1), (vec!["R1".to_string()], false));
        st.mark_checked(&[(&r.slug, None)]).unwrap();
        assert_eq!((plan(over), st.day_mark(m, &day).unwrap().1), (Vec::new(), true));
        drop(st);
        rm(&db);
    }

    /// 先后: 看结算 > 刚收盘的 > 没列过的 > 欠着的(在看的市场先来) > 定时重列; 几个市场的小轮次放在一批里, 失败过的单独一批
    #[test]
    fn jobs_are_ordered_and_batched() {
        let (e, st, db) = planner("order", &["btc-updown-15m", "doge-updown-15m", "eth-updown-1h"]);
        let now = Clock::now();
        let slot = now / 900 * 900;
        let up = Some((1.0, 0.0));
        let put = |m: &str, r: Round| st.upsert_rounds(m, &[r], &e.clock).unwrap();
        // 一小时前收盘的 4 轮(BTC 两轮、DOGE 两轮), 一轮收盘了没结算
        for m in ["btc-updown-15m", "doge-updown-15m"] {
            put(m, round(m, slot - 4500, 900, up));
            put(m, round(m, slot - 5400, 900, up));
        }
        put("btc-updown-15m", round("btc-updown-15m", slot - 3600, 900, None));
        let days = Clock::days_between(&Clock::first_day(&e.clock.today(), 14).unwrap(), &e.clock.today());
        for m in ["btc-updown-15m", "doge-updown-15m"] {
            st.set_listed(m, &days, now).unwrap();
        }
        let jobs = |now: i64| tidy(e.plan(&st, None, now).unwrap().jobs, HashSet::new()).into_iter().collect::<Vec<_>>();
        let first = |j: &Job| match &j.work {
            Work::Fetch(b) => b.rounds.iter().map(|r| format!("{} {}", r.market, slot - r.start_ts)).collect(),
            _ => Vec::new(),
        };
        let js = jobs(now);
        let w = words(&js);
        assert_eq!(w[0], "S1");
        let yesterday = Clock::first_day(&e.clock.today(), 2).unwrap();
        assert_eq!(w[1..3], [format!("L eth-updown-1h {}", e.clock.today()), format!("L eth-updown-1h {yesterday}")]);
        assert_eq!(first(&js[3]), ["btc-updown-15m 4500", "doge-updown-15m 4500", "btc-updown-15m 5400", "doge-updown-15m 5400"]);
        assert_eq!(js.len(), 4);
        // 页面上在看 DOGE: 它欠着的先来
        e.want(e.market("doge-updown-15m"), &e.clock.today(), &e.clock.today());
        assert_eq!(first(&jobs(now)[3]), ["doge-updown-15m 4500", "doge-updown-15m 5400", "btc-updown-15m 4500", "btc-updown-15m 5400"]);
        // 失败过一次的: 还没到时间不排; 到了和没失败过的分开排
        let sizes = |now: i64| jobs(now).iter().filter(|j| matches!(j.work, Work::Fetch(_))).map(|j| first(j).len()).collect::<Vec<_>>();
        let rows: Vec<RoundRow> = [4500, 5400].iter().map(|t| st.round(&format!("doge-updown-15m-{}", slot - t)).unwrap().unwrap()).collect();
        let busy = Fail::from("HTTP 429".to_string());
        e.try_later(&rows[..1], Some(&busy));
        assert_eq!((sizes(now), sizes(now + 61)), (vec![3], vec![3, 1]));
        // 一次比一次少: 失败了 1 次的一批最多 10 轮, 4 次的一轮一批; 平台不认的下次就一轮一批
        for n in [1, 4] {
            lock(&e.round_fails).clear();
            for _ in 0..n {
                e.try_later(&rows, Some(&busy));
            }
            assert_eq!(sizes(now + 3601), if n == 1 { vec![2, 2] } else { vec![2, 1, 1] }, "{n}");
        }
        lock(&e.round_fails).clear();
        e.try_later(&rows, Some(&Fail { solo: true, ..Fail::from(String::new()) }));
        assert_eq!(sizes(now + 61), [2, 1, 1]);
        // 只是没对上的照样一起拉
        lock(&e.round_fails).clear();
        e.try_later(&rows, None);
        assert_eq!(sizes(now + 61), [4]);
        // 成交额大的一批装不下
        st.conn.execute("UPDATE rounds SET volume = 25000 WHERE pay_up IS NOT NULL", []).unwrap();
        lock(&e.round_fails).clear();
        assert_eq!(sizes(now), [2, 2]);
        drop(st);
        rm(&db);
    }

    /// 成交接口整个断着: 等得越来越久, 但 5 分钟以内总有一轮会去探一下; 一通, 别的马上再来(没对上的照原来的时间)
    #[test]
    fn a_recovered_api_is_noticed_quickly() {
        let (e, st, db) = planner("recover", &[M]);
        let now = Clock::now();
        let rows: Vec<RoundRow> = (0..4).map(|i| round(M, now - 40_000 - i * 14_400, 14_400, Some((1.0, 0.0)))).map(|r| {
            st.upsert_rounds(M, std::slice::from_ref(&r), &e.clock).unwrap();
            st.round(&r.slug).unwrap().unwrap()
        }).collect();
        let next = |r: &RoundRow| lock(&e.round_fails)[&r.slug].next - Clock::now();
        let busy = Fail::from("HTTP 503".to_string());
        // 没断过: 失败多了等一小时
        for _ in 0..8 {
            e.try_later(&rows[..3], Some(&busy));
        }
        e.try_later(&rows[3..], None);
        e.catch_recovery(now);
        assert!(rows[..3].iter().all(|r| next(r) > 3500));
        // 断着: 一批里头一轮 5 分钟就再来, 别的照旧; 已经有要去探的就不用再多一轮
        e.client.fake_outage(now - 100);
        e.try_later(&rows[..2], Some(&busy));
        assert!((299..=300).contains(&next(&rows[0])) && next(&rows[1]) > 3500);
        e.try_later(&rows[1..3], Some(&busy));
        assert!(next(&rows[1]) > 3500 && next(&rows[2]) > 3500);
        e.catch_recovery(now);
        assert!(next(&rows[1]) > 3500);
        // 通了
        e.client.fake_outage(0);
        e.catch_recovery(now);
        assert!(rows[..3].iter().all(|r| next(r) <= 0) && next(&rows[3]) > 50);
        drop(st);
        rm(&db);
    }

    /// 停机好几天再开起来: 按日期命名的日涨跌和别的市场一样, 从没做完的那天看起; 列过、结算了的都统计了才往后挪
    #[test]
    fn dated_markets_catch_up_after_downtime() {
        let fx = "eurusd-updown-1d";
        let (e, st, db) = planner("dated_catch_up", &[fx]);
        let now = Clock::now();
        let today = e.clock.day_of(now);
        let back = |n: u32| Clock::first_day(&today, n).unwrap();
        st.set_follow_from(&back(7)).unwrap();
        let days = |e: &Engine| match &e.plan(&st, None, now).unwrap().jobs[..] {
            [Job { work: Work::List { days, .. }, .. }] => (days[0].clone(), days.len()),
            _ => panic!(),
        };
        assert_eq!(days(&e), (back(7), 7));
        assert_eq!(st.follow_from().unwrap(), Some(back(7)));
        // 列过了, 六天前那轮结算了、还没统计: 还从那天跟着, 拉它的成交
        let (ds, _) = e.clock.bounds(&back(7)).unwrap();
        let r = Round { slug: "eurusd-up-or-down-on-december-7-2026".into(), ..round(fx, ds + 6 * 3600, 86_400, Some((0.0, 1.0))) };
        st.upsert_rounds(fx, std::slice::from_ref(&r), &e.clock).unwrap();
        st.set_listed(fx, &Clock::days_between(&back(7), &today), now).unwrap();
        assert_eq!(words(&e.plan(&st, None, now).unwrap().jobs), ["F1"]);
        assert_eq!(st.follow_from().unwrap(), Some(back(7)));
        // 统计好了: 回到平时的(前一天起)
        st.save_round(&r.slug, (0.0, 1.0), &[], 0, &HashMap::new(), &[1]).unwrap();
        e.plan(&st, None, now).unwrap();
        assert_eq!(st.follow_from().unwrap(), Some(back(2)));
        drop(st);
        rm(&db);
    }

    /// 正在干的、这次安排期间干过的不会再派一遍; 不急的活占不满线程
    #[test]
    fn queue_hands_out_each_thing_once() {
        let m = find(M).unwrap();
        let list = |rank: u8, d: &str| Job { rank, work: Work::List { market: m, days: vec![d.into()] } };
        let ask = |s: &[&str]| Job { rank: rank::ASK, work: Work::Ask(s.iter().map(|x| (x.to_string(), m)).collect()) };
        let q = Queue::default();
        q.begin();
        q.install(vec![list(rank::HISTORY, "d1"), list(rank::RELIST, "d2"), ask(&["a", "b"]), list(rank::RELIST, "d2")]);
        assert!(q.busy());
        let a = q.next(1).unwrap();
        assert_eq!(words(std::slice::from_ref(&a)), ["S2"]);
        // 安排的时候 a、b 还在问: 新排的里去掉它们; 干完了、但安排是在那之前看的缓存, 也先不要
        q.begin();
        let b = q.next(1).unwrap();
        assert_eq!(words(std::slice::from_ref(&b)), [format!("L {M} d2")]);
        assert_eq!(q.finish(&b), 1);
        q.install(vec![ask(&["a", "c"]), list(rank::RELIST, "d2"), list(rank::HISTORY, "d1"), list(rank::HISTORY, "d3")]);
        let c = q.next(1).unwrap();
        assert!(matches!(&c.work, Work::Ask(r) if r.len() == 1 && r[0].0 == "c"));
        // 不急的最多同时干一件: 第二件要等前一件干完
        let d = q.next(1).unwrap();
        assert_eq!(words(std::slice::from_ref(&d)), [format!("L {M} d1")]);
        std::thread::scope(|s| {
            let h = s.spawn(|| words(&[q.next(1).unwrap()]));
            std::thread::sleep(Duration::from_millis(50));
            assert!(!h.is_finished());
            q.finish(&d);
            assert_eq!(h.join().unwrap(), [format!("L {M} d3")]);
        });
        // 收工: 等着领活的都放走
        std::thread::scope(|s| {
            let h = s.spawn(|| q.next(1).is_none());
            std::thread::sleep(Duration::from_millis(20));
            q.close();
            assert!(h.join().unwrap());
        });
    }

    #[test]
    fn waits_grow_and_survive_clock_changes() {
        // 等结算: 头两分钟 3 秒, 10 分钟内 15 秒, 半小时内 1 分钟, 6 小时内 5 分钟, 之后 10 分钟
        assert_eq!([20, 120, 121, 601, 1801, 30_000].map(settle_wait), [3, 3, 15, 60, 300, 600]);
        // 记的时间在将来(时钟往回调过): 当成很久以前, 不会一直等下去
        assert_eq!((since(1000, 990), since(1000, 1010), since(1000, 5000)), (10, 0, i64::MAX));
        assert!(may_again(1000, 1000, 60) && !may_again(1000, 1050, 60) && may_again(1000, 9000, 60));
        let (e, st, db) = planner("waits", &[M]);
        let now = Clock::now();
        st.upsert_rounds(M, &[round(M, now - 14_460, 14_400, Some((1.0, 0.0))), round(M, now - 30_000, 14_400, Some((1.0, 0.0)))], &e.clock).unwrap();
        let get = |s: i64| st.round(&format!("{M}-{s}")).unwrap().unwrap();
        let (fresh, old) = (get(now - 14_460), get(now - 30_000));
        let wait = |r: &RoundRow| lock(&e.round_fails)[&r.slug].next - Clock::now();
        for want in [15, 30, 60, 120] {
            e.try_later([&fresh], None);
            assert!((want - 1..=want).contains(&wait(&fresh)), "{want}");
        }
        for want in [60, 120, 240, 480, 960, 1920, 3600, 3600] {
            e.try_later([&old], Some(&Fail::from(String::new())));
            assert!((want - 1..=want).contains(&wait(&old)), "{want}");
        }
        // 平台让等更久的听平台的
        lock(&e.round_fails).clear();
        e.try_later([&old], Some(&Fail { wait: 300, ..Fail::from(String::new()) }));
        assert!((299..=300).contains(&wait(&old)));
        drop(st);
        rm(&db);
    }
}
