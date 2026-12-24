//! 访问 Polymarket 的公开接口(不需要 API Key, 也不需要私钥):
//! - Gamma `https://gamma-api.polymarket.com/events/keyset`: 某个系列在某段时间里有哪些轮次、结算结果、费率
//!   (老的 `/events` 平台标了 2026-05-01 停用, 只在新接口用不了时顶一下);
//! - Data API v2 `https://data-api.polymarket.com/v2/trades`: 一轮(或一个地址)的全部成交, 带着双方(maker / taker)。
//!
//! 接口限额是按 IP 算的(Data API v2 `/trades` 每 10 秒 300 次), 这里统一限速, 遇到 429 / 503 按 `Retry-After` 等一下再试;
//! 试几次、一共等多久由调用的人定(见 `Budget`): 后台同步试两三次就放手, 过会儿再来; 页面上有人等着的更快放手。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::sync::lock;

pub const GAMMA: &str = "https://gamma-api.polymarket.com";
pub const DATA: &str = "https://data-api.polymarket.com";

/// 一轮(Gamma 的一个事件 + 它唯一的那个市场)
#[derive(Debug, Clone, PartialEq)]
pub struct Round {
    pub slug: String,
    pub event_id: String,
    pub condition_id: String,
    pub title: String,
    pub start_ts: i64,
    pub end_ts: i64,
    /// 结算后每份 Up / Down 拿回多少(1 或 0; 平局 0.5); 没结算是 None
    pub pay: Option<(f64, f64)>,
    pub closed: bool,
    /// 吃单手续费率; -1 = 收手续费但没写费率(算盈亏时当 0, 这一轮标成没对上)
    pub fee_rate: f64,
    pub fee_exp: f64,
    pub volume: f64,
    pub token_up: String,
    pub token_down: String,
}

/// 一笔成交, 从某一方(`wallet`)看
#[derive(Debug, Clone, PartialEq)]
pub struct Fill {
    pub condition_id: String,
    pub slug: String,
    pub wallet: String,
    /// true = 买入
    pub buy: bool,
    /// 0 = Up, 1 = Down
    pub outcome: u8,
    pub size: f64,
    pub price: f64,
    pub ts: i64,
    pub tx: String,
    pub taker: bool,
    pub name: String,
}

/// 出错的性质: 决定值不值得再试、要不要换个接口
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrKind {
    /// 连不上、超时、回了一半、429、5xx: 过一会儿再试可能就好了
    Busy,
    /// 平台不认这个请求(400、404、422 ……)或者返回的格式变了: 原样再试也一样
    Refused,
    /// 程序正在退出, 没有问
    Stopped,
}

#[derive(Debug, Clone)]
pub struct ApiError {
    pub msg: String,
    pub kind: ErrKind,
    /// 平台让等多久再来(`Retry-After`, 秒; 没说是 0)
    pub wait: i64,
    /// 平台说问得太快了(429): 和问的是哪几轮没关系
    pub limited: bool,
}
impl ApiError {
    fn new(kind: ErrKind, msg: impl Into<String>) -> ApiError {
        ApiError { msg: msg.into(), kind, wait: 0, limited: false }
    }
    fn busy(msg: impl Into<String>) -> ApiError {
        ApiError::new(ErrKind::Busy, msg)
    }
    fn refused(msg: impl Into<String>) -> ApiError {
        ApiError::new(ErrKind::Refused, msg)
    }
    fn stopped() -> ApiError {
        ApiError::new(ErrKind::Stopped, "正在退出")
    }
}

/// 一件事(列一次轮次、拉一批成交)的请求可以试几次、等多久
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    /// 同一个请求最多试几次
    pub tries: u32,
    /// 一次请求从连上到收完最多多久
    pub each: Duration,
    /// 两次之间最多等多久; 平台让等得更久的就先放手
    pub nap: Duration,
    /// 整件事(翻几页、中间等的都算上)最晚到什么时候
    pub until: Option<Instant>,
}

impl Budget {
    /// 后台同步: 试 3 次不行就放手, 先干别的、过会儿再来, 不占着线程干等
    pub fn sync() -> Budget {
        Budget { tries: 3, each: Duration::from_secs(20), nap: Duration::from_secs(5), until: None }
    }
    /// 命令行: 跑一次就要结果, 多试几次
    pub fn patient() -> Budget {
        Budget { tries: 6, each: Duration::from_secs(40), nap: Duration::from_secs(60), until: None }
    }
    /// 有人在页面上等着: 一共最多 20 秒
    pub fn page() -> Budget {
        Budget { tries: 2, each: Duration::from_secs(8), nap: Duration::from_secs(2), until: Some(Instant::now() + Duration::from_secs(20)) }
    }
}

/// 一个接口最近通不通(按"一件事"算, 不是按每一次请求)
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Health {
    /// 最近一次成功的时间(0 = 启动以来还没成功过)
    pub ok_at: i64,
    /// 从什么时候起一直失败(0 = 最近一次是成功的)
    pub bad_since: i64,
    /// 连着失败了几次、最近一次为什么
    pub fails: u32,
    pub err: String,
}

impl Health {
    fn note(&mut self, now: i64, err: Option<&str>) {
        match err {
            None => *self = Health { ok_at: now, ..Health::default() },
            Some(e) => {
                if self.fails == 0 {
                    self.bad_since = now;
                }
                self.fails += 1;
                self.err = e.to_string();
            }
        }
    }

    /// 一直失败这么久(秒)了没有(只失败过一次的不算)
    pub fn down(&self, now: i64, secs: i64) -> bool {
        self.fails >= 2 && now - self.bad_since >= secs
    }
}

/// 一次请求没拿到结果
struct Miss {
    msg: String,
    /// 值得再试
    again: bool,
    /// 平台让等多久(`Retry-After`)
    after: Option<Duration>,
    /// 问得太快了(429)
    limited: bool,
}
impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}
impl std::error::Error for ApiError {}
pub type Result<T> = std::result::Result<T, ApiError>;

/// 平台在响应头里说要停用的接口(`deprecation` / `sunset`)
#[derive(Debug, Clone, PartialEq)]
pub struct Retiring {
    /// 接口地址(不带域名、参数)
    pub path: String,
    /// 哪天停用(YYYY-MM-DD; 平台没写是空)
    pub sunset: String,
    /// 平台的说明(`warning` 头), 比如该换成哪个接口
    pub note: String,
    /// 最近一次看到、最近一次写日志的时间
    seen_at: i64,
    logged_at: i64,
}

impl std::fmt::Display for Retiring {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Polymarket 标明接口 {} 要停用", self.path)?;
        if !self.sunset.is_empty() {
            write!(f, "(停用日 {})", self.sunset)?;
        }
        if !self.note.is_empty() {
            write!(f, ", 平台说明: {}", self.note)?;
        }
        Ok(())
    }
}

/// 拉下来的成交
#[derive(Debug, Default)]
pub struct Trades {
    pub fills: Vec<Fill>,
    /// 没算进来的行数, 按轮次(condition; 认不出是哪一轮的记在空字符串下): 解不出来的, 还有只在"吃单"那份里有、全部成交里没有的
    pub lost: HashMap<String, usize>,
}

impl Trades {
    /// 这一轮没算进来的有几行(认不出是哪一轮的也算上: 可能就是它的)
    pub fn lost_in(&self, condition_id: &str) -> usize {
        self.lost.get(condition_id).copied().unwrap_or(0) + self.lost.get("").copied().unwrap_or(0)
    }
    pub fn lost_total(&self) -> usize {
        self.lost.values().sum()
    }
}

/// 列出来的轮次
#[derive(Debug, Default)]
pub struct Listing {
    pub rounds: Vec<Round>,
    /// 名字对、但内容解不出来的轮次有几个(平常是 0; 不是 0 说明列得不全)
    pub broken: usize,
    /// 名字认不出来的有几个、比如哪个(平常是 0; 多半是平台改了名)
    pub strange: usize,
    pub odd: String,
    /// 收盘了的轮次: 解得出来的几个; 少了要用的字段的几个(也算在 broken 里)
    ended: usize,
    blank: usize,
}

/// 简单的令牌桶: 每秒最多 `rate` 次
struct Bucket {
    rate: f64,
    tokens: f64,
    last: Instant,
    /// 平台说问得太快了: 到这个时间之前谁都先不问, 免得几个线程接着撞
    hold: Option<Instant>,
}
/// 平台说太快了, 大家一起停多久: 听平台的, 最多这么久
const HOLD_MAX: Duration = Duration::from_secs(5);

impl Bucket {
    fn new(rate: f64) -> Mutex<Bucket> {
        Mutex::new(Bucket { rate, tokens: rate, last: Instant::now(), hold: None })
    }

    /// 拿一个令牌; 现在没有就返回要等多久
    fn take(&mut self, now: Instant) -> std::result::Result<(), Duration> {
        if let Some(t) = self.hold {
            if t > now {
                return Err(t - now);
            }
            // 停完了从零开始攒, 别一下子又冲上去
            (self.hold, self.tokens, self.last) = (None, 0.0, t);
        }
        self.tokens = (self.tokens + now.saturating_duration_since(self.last).as_secs_f64() * self.rate).min(self.rate);
        self.last = now;
        if self.tokens < 1.0 {
            return Err(Duration::from_secs_f64((1.0 - self.tokens) / self.rate));
        }
        self.tokens -= 1.0;
        Ok(())
    }

    fn pause(&mut self, now: Instant, d: Duration) {
        let t = now + d.min(HOLD_MAX);
        self.hold = Some(self.hold.map_or(t, |h| h.max(t)));
    }
}

pub struct Client {
    agent: ureq::Agent,
    gamma: String,
    data: String,
    data_bucket: Mutex<Bucket>,
    gamma_bucket: Mutex<Bucket>,
    /// 用过的请求次数(看板上显示)
    pub requests: AtomicU64,
    /// 新的列表接口用不了时, 到这个时间之前先用老的
    legacy_until: AtomicI64,
    /// 平台说要停用的接口
    retiring: Mutex<Vec<Retiring>>,
    /// 列轮次(Gamma)、拉成交(Data API)最近通不通
    lists: Mutex<Health>,
    trades: Mutex<Health>,
    /// 程序在退出: 不再问, 正在等着重试的马上醒
    stop: AtomicBool,
    stop_wake: (Mutex<()>, Condvar),
}

impl Client {
    pub fn new() -> Client {
        Client::with_bases(GAMMA, DATA)
    }

    pub fn with_bases(gamma: &str, data: &str) -> Client {
        let https_only = gamma.starts_with("https://") && data.starts_with("https://");
        let agent: ureq::Agent = ureq::Agent::config_builder()
            // 每次请求另按 Budget::each 设
            .timeout_global(Some(Duration::from_secs(40)))
            // 同时在拉的最多 16 个线程: 空闲连接多留几个, 不然每次都要重新握手
            .max_idle_connections(24)
            .max_idle_connections_per_host(12)
            .http_status_as_error(false)
            .max_redirects(0)
            .https_only(https_only)
            .user_agent(concat!("poly-pnl/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Client {
            agent,
            gamma: gamma.trim_end_matches('/').to_string(),
            data: data.trim_end_matches('/').to_string(),
            // 官方限额 /v2/trades 30 次/秒, /events 50 次/秒; 留一些余量
            data_bucket: Bucket::new(20.0),
            gamma_bucket: Bucket::new(25.0),
            requests: AtomicU64::new(0),
            legacy_until: AtomicI64::new(0),
            retiring: Mutex::new(Vec::new()),
            lists: Mutex::default(),
            trades: Mutex::default(),
            stop: AtomicBool::new(false),
            stop_wake: (Mutex::new(()), Condvar::new()),
        }
    }

    /// 程序要退出了: 之后的请求直接返回 `ErrKind::Stopped`, 等着重试的马上醒
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Release);
        let _g = lock(&self.stop_wake.0);
        self.stop_wake.1.notify_all();
    }

    /// 等一会儿; 中间程序要退出了返回 false
    fn nap(&self, d: Duration) -> bool {
        let until = Instant::now() + d;
        let mut g = lock(&self.stop_wake.0);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if self.stop.load(Ordering::Acquire) {
                return false;
            }
            if left.is_zero() {
                return true;
            }
            g = self.stop_wake.1.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// 最近列轮次、拉成交通不通
    pub fn health(&self) -> (Health, Health) {
        (lock(&self.lists).clone(), lock(&self.trades).clone())
    }

    /// 一件事干完了: 记下成没成(在退出、没问的不算)
    fn note<T>(which: &Mutex<Health>, r: Result<T>) -> Result<T> {
        let err = match &r {
            Ok(_) => None,
            Err(e) if e.kind == ErrKind::Stopped => return r,
            Err(e) => Some(e.msg.as_str()),
        };
        lock(which).note(crate::clock::Clock::now(), err);
        r
    }

    /// 列轮次、按名字问, 记下成没成: 拿到了、可收盘了的一轮也解不出来的, 新收盘的轮次照样统计不了, 也算没成
    fn note_list(&self, r: Result<Listing>) -> Result<Listing> {
        match r {
            Ok(l) if l.blank > 0 && l.ended == 0 => {
                let why = ApiError::refused(format!("Gamma 返回了 {} 轮收盘了的, 都缺结算要用的字段(格式变了?)", l.blank));
                let _ = Client::note(&self.lists, Err::<(), _>(why));
                Ok(l)
            }
            r => Client::note(&self.lists, r),
        }
    }

    /// 测试用: 装作成交接口从 `since` 起一直不通(0 = 通了)
    #[cfg(test)]
    pub fn fake_outage(&self, since: i64) {
        *lock(&self.trades) = Health { ok_at: 1, bad_since: since, fails: if since > 0 { 2 } else { 0 }, err: String::new() };
    }

    /// 最近一天里看到的、平台说要停用的接口(页面上提示)
    pub fn retiring(&self) -> Vec<Retiring> {
        let now = crate::clock::Clock::now();
        lock(&self.retiring).iter().filter(|r| now - r.seen_at < 86_400).cloned().collect()
    }

    /// 响应头里写着这个接口要停用: 记下来, 一天写一次日志
    fn note_retiring(&self, url: &str, headers: &ureq::http::HeaderMap) {
        let get = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).map(|v| v.trim().to_string()).unwrap_or_default();
        let (dep, sunset) = (get("deprecation"), get("sunset"));
        if (dep.is_empty() || dep.eq_ignore_ascii_case("false")) && sunset.is_empty() {
            return;
        }
        let now = crate::clock::Clock::now();
        let path = url_path(url).to_string();
        // 日期认不出来就照原文
        let sunset = jiff::fmt::rfc2822::parse(&sunset).map(|z| z.date().to_string()).unwrap_or(sunset);
        let mut list = lock(&self.retiring);
        let r = match list.iter_mut().position(|r| r.path == path) {
            Some(i) => &mut list[i],
            None => {
                list.push(Retiring { path, sunset: String::new(), note: String::new(), seen_at: 0, logged_at: 0 });
                list.last_mut().unwrap()
            }
        };
        // `299 - "use /events/keyset"` 只要引号里的
        let warning = get("warning");
        let note = warning.split('"').nth(1).unwrap_or(&warning).to_string();
        (r.sunset, r.note, r.seen_at) = (sunset, note, now);
        if now - r.logged_at >= 86_400 {
            r.logged_at = now;
            crate::log_ts("接口", &r.to_string());
        }
    }

    /// 排队拿一个令牌; 程序要退出了、等到了就过了最晚的时间(有人在页面上等着)的是 Err
    fn wait(&self, bucket: &Mutex<Bucket>, until: Option<Instant>) -> Result<()> {
        loop {
            let got = lock(bucket).take(Instant::now());
            match got {
                Ok(()) if self.stop.load(Ordering::Acquire) => return Err(ApiError::stopped()),
                Ok(()) => return Ok(()),
                Err(d) if until.is_some_and(|t| Instant::now() + d >= t) => return Err(ApiError::busy("要排队等太久, 先不等了")),
                Err(d) if !self.nap(d) => return Err(ApiError::stopped()),
                Err(_) => {}
            }
        }
    }

    /// GET 一个地址拿 JSON; 网络错误、429、5xx 等一下再试, 试几次、等多久看 `b`
    fn get_json(&self, url: &str, gamma: bool, b: &Budget) -> Result<Value> {
        let mut delay = Duration::from_millis(500);
        let mut tried = 0;
        let bucket = if gamma { &self.gamma_bucket } else { &self.data_bucket };
        loop {
            self.wait(bucket, b.until)?;
            let left = b.until.map_or(b.each, |t| t.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return Err(ApiError::busy(format!("等了太久, 先不等了 ({})", brief(url))));
            }
            let miss = match self.ask(url, left.min(b.each)) {
                Ok(v) => return Ok(v),
                Err(m) => m,
            };
            tried += 1;
            let msg = format!("{} ({})", miss.msg, brief(url));
            if !miss.again {
                return Err(ApiError::refused(msg));
            }
            let wait = miss.after.unwrap_or(delay);
            if miss.limited {
                lock(bucket).pause(Instant::now(), wait);
            }
            // 最后一次也没成、平台让等很久、等完就过了最晚的时间: 不等了
            if tried >= b.tries || wait > b.nap || b.until.is_some_and(|t| Instant::now() + wait >= t) {
                return Err(ApiError { wait: miss.after.map_or(0, |d| d.as_secs_f64().ceil() as i64), limited: miss.limited, ..ApiError::busy(msg) });
            }
            if !self.nap(wait) {
                return Err(ApiError::stopped());
            }
            delay = (delay * 2).min(Duration::from_secs(20));
        }
    }

    /// 问一次
    fn ask(&self, url: &str, timeout: Duration) -> std::result::Result<Value, Miss> {
        let again = |msg: String| Miss { msg, again: true, after: None, limited: false };
        self.requests.fetch_add(1, Ordering::Relaxed);
        let mut resp = self
            .agent
            .get(&fresh_url(url))
            .config()
            .timeout_global(Some(timeout))
            .build()
            .header("Accept", "application/json")
            .call()
            .map_err(|e| again(format!("网络错误: {e}")))?;
        let status = resp.status().as_u16();
        self.note_retiring(url, resp.headers());
        // Retry-After 可能是 nan / inf 这种怪值: 不认就按自己的退避
        let after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|s| s.is_finite())
            .map(|s| Duration::from_secs_f64(s.clamp(0.2, 600.0)));
        let body = resp.body_mut().with_config().limit(32 * 1024 * 1024).read_to_string().map_err(|e| again(format!("读取接口响应失败: {e}")))?;
        match status {
            // 偶尔会回一半(连接断了)或者回一个错误页: 等一下再试
            200 => serde_json::from_str(&body).map_err(|e| again(format!("接口返回的不是 JSON ({e})"))),
            _ => {
                let limited = status == 429;
                let busy = limited || status >= 500;
                let what = if limited { "(问得太快)" } else { "" };
                Err(Miss { msg: format!("HTTP {status}{what}: {}", body.chars().take(300).collect::<String>()), again: busy, after: after.filter(|_| busy), limited })
            }
        }
    }

    /// 某个系列里, 收盘时间落在 (end_min, end_max] 的全部轮次
    pub fn rounds_ending(&self, series_id: u32, prefix: &str, end_min: i64, end_max: i64, b: &Budget) -> Result<Listing> {
        self.note_list(self.list_ending(series_id, prefix, end_min, end_max, b))
    }

    fn list_ending(&self, series_id: u32, prefix: &str, end_min: i64, end_max: i64, b: &Budget) -> Result<Listing> {
        let filter = format!(
            "series_id={series_id}&end_date_min={}&end_date_max={}&order=endDate&ascending=true",
            iso(end_min + 1),
            iso(end_max)
        );
        let mut out = self.events(&filter, &|s| s.starts_with(prefix), b)?.readable(&filter)?;
        if out.broken > 0 {
            crate::log_ts("接口", &format!("Gamma 返回的 {} 轮里有 {} 轮解不出来: {}", out.rounds.len() + out.broken, out.broken, brief(&filter)));
        }
        let mut seen = std::collections::HashSet::new();
        out.rounds.retain(|r| seen.insert(r.slug.clone()));
        out.rounds.sort_by_key(|r| r.start_ts);
        Ok(out)
    }

    /// 按 slug 查一轮
    pub fn round_by_slug(&self, slug: &str, b: &Budget) -> Result<Option<Round>> {
        Ok(self.rounds_by_slug(&[slug], b)?.pop())
    }

    /// 按 slug 查几轮(不分市场, 一次最多 `SLUGS_PER_ASK` 轮); Polymarket 上没有的、解不出来的不在结果里
    pub fn rounds_by_slug(&self, slugs: &[&str], b: &Budget) -> Result<Vec<Round>> {
        if slugs.is_empty() {
            return Ok(Vec::new());
        }
        let filter = slugs.iter().map(|s| format!("slug={}", enc(s))).collect::<Vec<_>>().join("&");
        self.note_list(self.events(&filter, &|s| slugs.contains(&s), b).and_then(|l| l.readable(&filter))).map(|l| l.rounds)
    }

    /// 列事件, 翻到底。`filter` 是筛选条件(不带翻页参数), 只要 slug 合 `keep` 的。
    /// 先用 `/events/keyset`; 它不认了(不是一时连不上)就换老的 `/events` 顶十分钟, 再回来试
    fn events(&self, filter: &str, keep: Keep, b: &Budget) -> Result<Listing> {
        let now = crate::clock::Clock::now();
        if now < self.legacy_until.load(Ordering::Relaxed) {
            return self.events_by_offset(filter, keep, b);
        }
        match self.events_by_cursor(filter, keep, b) {
            Err(e) if e.kind == ErrKind::Refused => {
                // 老接口也不行就按新接口的错报
                let v = self.events_by_offset(filter, keep, b).map_err(|_| e.clone())?;
                if self.legacy_until.swap(now + LEGACY_SECS, Ordering::Relaxed) <= now {
                    crate::log_ts("接口", &format!("Gamma 的新接口用不了, 先用老接口 {} 分钟: {e}", LEGACY_SECS / 60));
                }
                Ok(v)
            }
            r => r,
        }
    }

    /// 新接口: 一页给一个游标, 没给就是最后一页
    fn events_by_cursor(&self, filter: &str, keep: Keep, b: &Budget) -> Result<Listing> {
        let mut out = Listing::default();
        let mut cursor = String::new();
        for _ in 0..MAX_EVENT_PAGES {
            let at = if cursor.is_empty() { String::new() } else { format!("&after_cursor={}", enc(&cursor)) };
            let url = format!("{}/events/keyset?{filter}&limit=100{at}", self.gamma);
            let v = self.get_json(&url, true, b)?;
            let page = v.get("events").and_then(Value::as_array).ok_or_else(|| ApiError::refused(format!("Gamma 返回的格式和预期的不一样: {}", brief(&url))))?;
            out.take(page, keep);
            match v.get("next_cursor").and_then(Value::as_str).filter(|c| !c.is_empty()) {
                None => return Ok(out),
                Some(c) if c == cursor => return Err(ApiError::refused(format!("Gamma 的翻页游标不往前走: {}", brief(&url)))),
                Some(c) => cursor = c.to_string(),
            }
        }
        Err(ApiError::refused(format!("Gamma 列表翻了 {MAX_EVENT_PAGES} 页还没完, 只拿一部分会漏轮次: {}", brief(filter))))
    }

    /// 老接口(平台标了停用): 按条数翻页, 不满一页就是最后一页
    fn events_by_offset(&self, filter: &str, keep: Keep, b: &Budget) -> Result<Listing> {
        let mut out = Listing::default();
        for page_no in 0..MAX_EVENT_PAGES {
            let url = format!("{}/events?{filter}&limit=100&offset={}", self.gamma, page_no * 100);
            let v = self.get_json(&url, true, b)?;
            let page = v.as_array().ok_or_else(|| ApiError::refused(format!("Gamma 返回的不是列表: {}", brief(&url))))?;
            out.take(page, keep);
            if page.len() < 100 {
                return Ok(out);
            }
        }
        Err(ApiError::refused(format!("Gamma 列表翻了 {MAX_EVENT_PAGES} 页还没完, 只拿一部分会漏轮次: {}", brief(filter))))
    }

    /// 拉成交: `query` 是 `condition=…`、`user=…&start=…&end=…` 或 `user=…&condition=…`; 每一行都带上是不是 taker
    pub fn fills(&self, query: &str, b: &Budget) -> Result<Trades> {
        Client::note(&self.trades, self.both_sides(query, b))
    }

    fn both_sides(&self, query: &str, b: &Budget) -> Result<Trades> {
        let mut out = self.trades_raw(query, false, b)?;
        if out.fills.is_empty() {
            // 一笔都没有就不用再问哪些是吃单
            return Ok(out);
        }
        let takers = self.trades_raw(query, true, b)?;
        // 吃单那份里解不出来的不用再记: 全部成交里也有它
        let everything = !query.contains("condition=");
        for t in mark_takers(&mut out.fills, takers.fills) {
            if !(everything && other_market(&t.slug, 0)) {
                *out.lost.entry(t.condition_id).or_default() += 1;
            }
        }
        if out.lost_total() > 0 {
            crate::log_ts("接口", &format!("{}: 有 {} 行成交解不出来、对不上, 没算进来", brief(query), out.lost_total()));
        }
        Ok(out)
    }

    /// 一轮或几轮(最多 20 个 condition)的全部成交
    pub fn fills_of_conditions(&self, conditions: &[&str], b: &Budget) -> Result<Trades> {
        if conditions.is_empty() {
            return Ok(Trades::default());
        }
        self.fills(&format!("condition={}", conditions.join(",")), b)
    }

    fn trades_raw(&self, query: &str, taker_only: bool, b: &Budget) -> Result<Trades> {
        let mut out = Trades::default();
        // 按地址拉的什么市场都有: 解不出来的是别的市场的, 不算漏(本来就不要)
        let everything = !query.contains("condition=");
        let mut cursor: Option<String> = None;
        for page_no in 0..=MAX_PAGES {
            if page_no == MAX_PAGES {
                return Err(ApiError::refused(format!("成交翻了 {MAX_PAGES} 页还没完, 只拿一部分盈亏会算错: {}", brief(query))));
            }
            let url = match &cursor {
                None => format!("{}/v2/trades?{query}&taker_only={taker_only}&filter_amount=0&limit=1000", self.data),
                Some(c) => format!(
                    "{}/v2/trades?{query}&taker_only={taker_only}&filter_amount=0&cursor={}",
                    self.data,
                    enc(c)
                ),
            };
            let v = self.get_json(&url, false, b)?;
            let page: TradesPage = serde_json::from_value(v)
                .map_err(|e| ApiError::refused(format!("成交的格式和预期的不一样 ({e}): {}", brief(&url))))?;
            // 一行一行解析: 某一行格式怪(比如字段是 null)只丢这一行, 记下来是哪一轮的, 不让整批失败
            for row in page.data {
                let cond = row.get("condition_id").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
                let other = everything && other_market(row["slug"].as_str().unwrap_or(""), row["outcome_index"].as_i64().unwrap_or(0));
                match serde_json::from_value::<RawTrade>(row).ok().and_then(RawTrade::into_fill) {
                    Some(f) => out.fills.push(f),
                    None if other => {}
                    None => *out.lost.entry(cond).or_default() += 1,
                }
            }
            let more = page.pagination.as_ref().is_some_and(|p| p.has_more);
            match page.pagination.and_then(|p| p.next_cursor).filter(|c| !c.is_empty()) {
                None if more => return Err(ApiError::refused(format!("成交说还有下一页, 却没给游标: {}", brief(&url)))),
                Some(c) if Some(&c) == cursor.as_ref() => return Err(ApiError::refused(format!("成交的翻页游标不往前走: {}", brief(&url)))),
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        Ok(out)
    }
}

/// 一行成交肯定不是涨跌市场的: slug 是别的市场, 或者是串关(几个市场绑在一起的组合单, 平台给的 slug 是空的、outcome_index 是 999)。
/// slug 是空的又不是串关, 可能是字段改名了: 不能当成别的市场
fn other_market(slug: &str, outcome_index: i64) -> bool {
    if slug.is_empty() {
        outcome_index == 999
    } else {
        crate::markets::of_slug(slug).is_none()
    }
}

/// 出错信息里的地址、参数: 一次问几十轮的很长, 只留前面一段
fn brief(url: &str) -> std::borrow::Cow<'_, str> {
    const MAX: usize = 200;
    match url.char_indices().nth(MAX) {
        Some((i, _)) => format!("{}…(共 {} 字)", &url[..i], url.chars().count()).into(),
        None => url.into(),
    }
}

impl Default for Client {
    fn default() -> Self {
        Client::new()
    }
}

impl Listing {
    /// 收下一页里 slug 对得上的; 对不上的数一数
    fn take(&mut self, page: &[Value], keep: Keep) {
        let now = crate::clock::Clock::now();
        for ev in page {
            let slug = ev.get("slug").and_then(Value::as_str).unwrap_or("");
            if !keep(slug) {
                self.strange += 1;
                if self.odd.is_empty() {
                    self.odd = slug.chars().take(80).collect();
                }
                continue;
            }
            match parse_event(ev) {
                Some(r) if r.end_ts > now => self.rounds.push(r),
                Some(r) if can_settle(ev, &r) => {
                    self.ended += 1;
                    self.rounds.push(r);
                }
                Some(_) => {
                    self.blank += 1;
                    self.broken += 1;
                }
                None => self.broken += 1,
            }
        }
    }

    /// 平台多半给轮次改名了: 一成以上认不出来(偶尔混进来一两个别的不算)。认不出来的不能悄悄跳过, 不然就像"这一天没有轮次"
    pub fn renamed(&self) -> Option<String> {
        let all = self.rounds.len() + self.broken + self.strange;
        (self.strange > 0 && self.strange * 10 >= all).then(|| format!("平台给的 {all} 轮里有 {} 轮的名字认不出来(改名了?), 比如 {}", self.strange, if self.odd.is_empty() { "没有名字的" } else { &self.odd }))
    }

    /// 有轮次、却一轮也解不出来: 格式变了, 当成没拿到
    fn readable(self, filter: &str) -> Result<Listing> {
        if self.rounds.is_empty() && self.broken > 0 {
            return Err(ApiError::refused(format!("Gamma 返回了 {} 轮, 一轮也解不出来(格式变了?): {}", self.broken, brief(filter))));
        }
        Ok(self)
    }
}

/// 收盘了的一轮, 以后定得出结算价、拉得了成交吗。按哪个 condition 拉、两边的价格、收没收盘(或者结算状态)少一样(比如改名了),
/// 这一轮就永远统计不了, 不能悄悄当成"还没结算"(真实数据里收盘了的 5 千多轮一样都不缺)
fn can_settle(ev: &Value, r: &Round) -> bool {
    let m = &ev["markets"][0];
    let prices = parse_json_list(m.get("outcomePrices"));
    let priced = prices.len() == 2 && prices.iter().all(|p| p.trim().parse::<f64>().is_ok());
    let known = m["closed"].is_boolean() || m["resolutionStatus"].as_str().is_some_and(|s| !s.is_empty());
    !r.condition_id.is_empty() && (r.pay.is_some() || (priced && known))
}

/// 列出来的事件里要哪些(看 slug)
type Keep<'a> = &'a dyn Fn(&str) -> bool;

/// 按 slug 一次最多问几轮(地址别太长; 实测一次 60 轮没问题)
pub const SLUGS_PER_ASK: usize = 50;
/// 成交最多翻几页(每页 1000 行)
const MAX_PAGES: usize = 5000;
/// 轮次列表最多翻几页(每页 100 轮; 一个市场一天最多 288 轮)
const MAX_EVENT_PAGES: usize = 50;
/// 新的列表接口用不了时, 老接口先顶多久
const LEGACY_SECS: i64 = 600;

#[derive(Deserialize)]
struct TradesPage {
    /// 不给默认值: 字段缺了、是 null(格式变了)要报错, 不能当成"一笔成交也没有"(没有成交时平台给的是空列表)
    data: Vec<Value>,
    #[serde(default)]
    pagination: Option<Pagination>,
}

/// null 当成默认值(`#[serde(default)]` 只管字段缺了, 不管字段是 null)
fn nullable<'de, D, T>(d: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}
#[derive(Deserialize)]
struct Pagination {
    #[serde(default)]
    next_cursor: Option<String>,
    #[serde(default, deserialize_with = "nullable")]
    has_more: bool,
}
#[derive(Deserialize)]
struct RawTrade {
    #[serde(default, deserialize_with = "nullable")]
    proxy_wallet: String,
    #[serde(default, deserialize_with = "nullable")]
    side: String,
    #[serde(default, deserialize_with = "nullable")]
    condition_id: String,
    #[serde(default = "no_outcome", deserialize_with = "nullable_outcome")]
    outcome_index: i64,
    #[serde(default, deserialize_with = "nullable")]
    size: f64,
    #[serde(default, deserialize_with = "nullable")]
    price: f64,
    #[serde(default, deserialize_with = "nullable")]
    timestamp: i64,
    #[serde(default, deserialize_with = "nullable")]
    transaction_hash: String,
    #[serde(default, deserialize_with = "nullable")]
    slug: String,
    #[serde(default, deserialize_with = "nullable")]
    name: String,
    #[serde(default, deserialize_with = "nullable")]
    pseudonym: String,
}

/// 结果序号缺了 / 是 null: 当成不认识(不能默认成 0 = Up)
fn no_outcome() -> i64 {
    -1
}
fn nullable_outcome<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<i64, D::Error> {
    Ok(Option::<i64>::deserialize(d)?.unwrap_or(-1))
}

impl RawTrade {
    fn into_fill(self) -> Option<Fill> {
        let wallet = self.proxy_wallet.trim().to_ascii_lowercase();
        if !crate::web::is_address(&wallet)
            || !(0..=1).contains(&self.outcome_index)
            || !self.size.is_finite()
            || self.size <= 0.0
            || !self.price.is_finite()
            // 真实成交的价格都大于 0; 是 0 说明字段没写或者改名了
            || self.price <= 0.0
            || self.price > 1.0
            || self.timestamp <= 0
        {
            return None;
        }
        let buy = match self.side.as_str() {
            "BUY" => true,
            "SELL" => false,
            _ => return None,
        };
        // 没起用户名的账号, name 是 "0x地址-时间戳" 这种默认值: 用平台给的化名(pseudonym)
        let default_name = self.name.starts_with("0x") && self.name.contains('-');
        let name = if !self.name.is_empty() && !default_name { self.name } else { self.pseudonym };
        Some(Fill {
            condition_id: self.condition_id.to_ascii_lowercase(),
            slug: self.slug,
            wallet,
            buy,
            outcome: self.outcome_index as u8,
            size: self.size,
            price: self.price,
            ts: self.timestamp,
            tx: self.transaction_hash.to_ascii_lowercase(),
            taker: false,
            name,
        })
    }
}

/// 全部成交里哪些是 taker 那一边: 和 `taker_only=true` 拉到的一行一行对上(同一市场、同一笔交易、同一个地址、同一边、同样的份数和价格);
/// 返回对不上的吃单(全部成交里没有, 说明全部成交那份没拉全)
pub fn mark_takers(all: &mut [Fill], takers: Vec<Fill>) -> Vec<Fill> {
    let key = |f: &Fill| {
        (
            f.condition_id.clone(),
            f.tx.clone(),
            f.wallet.clone(),
            f.outcome,
            f.buy,
            (f.size * 1e6).round() as i64,
            (f.price * 1e9).round() as i64,
        )
    };
    let mut want: HashMap<_, Vec<Fill>> = HashMap::new();
    for t in takers {
        want.entry(key(&t)).or_default().push(t);
    }
    for f in all.iter_mut() {
        if want.get_mut(&key(f)).is_some_and(|v| v.pop().is_some()) {
            f.taker = true;
        }
    }
    want.into_values().flatten().collect()
}

fn parse_json_list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::String(s)) => serde_json::from_str::<Vec<Value>>(s)
            .unwrap_or_default()
            .into_iter()
            .map(|x| match x {
                Value::String(s) => s,
                other => other.to_string(),
            })
            .collect(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| match x {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn num(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|x| x.is_finite()),
        _ => None,
    }
}

/// Gamma 给的时间(`2026-12-15T21:15:00.028Z`) → Unix 秒
fn ts_of(v: Option<&Value>) -> Option<i64> {
    v?.as_str()?.trim().parse::<jiff::Timestamp>().ok().map(|t| t.as_second())
}

/// Gamma 的事件 → 一轮; 不是 `Up / Down` 两个结果的不要
pub fn parse_event(ev: &Value) -> Option<Round> {
    let slug = ev.get("slug")?.as_str()?.to_string();
    let market = crate::markets::of_slug(&slug)?;
    let m = ev.get("markets")?.as_array()?.first()?;
    let (start_ts, end_ts) = if market.dated() {
        // 按日期命名的日涨跌: 开盘、收盘时间用 Gamma 给的(美股 6.5 小时, 外汇周一那轮 72 小时……)。
        // 先用事件的 startTime: "开盘涨跌"那种市场的 eventStartTime 写的是收盘时间
        let end = ts_of(ev.get("endDate")).or_else(|| ts_of(m.get("endDate")))?;
        let start = ts_of(ev.get("startTime")).or_else(|| ts_of(m.get("eventStartTime"))).filter(|s| *s < end)?;
        (start, end)
    } else {
        let start: i64 = slug.rsplit_once('-')?.1.parse().ok()?;
        let nominal = start + market.secs;
        // 收盘时间按 Gamma 写的(加密货币日涨跌是美东中午到第二天中午, 夏令时切换那天可能是 23 或 25 小时),
        // 和开盘 + 周期差一小时以上的(数据怪)不信, 按开盘 + 周期。4 小时那种切换时是整个时间表挪一小时, 每一轮还是 4 小时
        let end = ts_of(m.get("endDate"))
            .or_else(|| ts_of(ev.get("endDate")))
            .filter(|e| *e > start && (e - nominal).abs() <= 3600)
            .unwrap_or(nominal);
        (start, end)
    };
    let outcomes = parse_json_list(m.get("outcomes"));
    if outcomes.len() != 2 || !outcomes[0].eq_ignore_ascii_case("up") || !outcomes[1].eq_ignore_ascii_case("down") {
        return None;
    }
    let prices = parse_json_list(m.get("outcomePrices"));
    let tokens = parse_json_list(m.get("clobTokenIds"));
    let closed = m.get("closed").and_then(Value::as_bool).unwrap_or(false);
    let status = m.get("resolutionStatus").and_then(Value::as_str).unwrap_or("").trim().to_ascii_lowercase();
    let p: Vec<f64> = prices.iter().filter_map(|s| s.trim().parse::<f64>().ok().filter(|x| x.is_finite())).collect();
    let exact = p.len() == 2 && p.iter().all(|x| *x == 0.0 || *x == 1.0 || *x == 0.5) && (p[0] + p[1] - 1.0).abs() < 1e-9;
    // 只是 closed(还没正式 resolved)时价格停在 0.5/0.5 不一定是平局, 可能只是还没结算: 那时只认 0/1; 处于争议/提案中不提前锁定
    let tie = exact && p[0] == 0.5;
    let pending_dispute = matches!(status.as_str(), "disputed" | "proposed" | "pending");
    let pay = if exact && (status == "resolved" || (closed && !tie && !pending_dispute)) {
        Some((p[0], p[1]))
    } else {
        None
    };
    let sched = m.get("feeSchedule");
    let rate = num(sched.and_then(|s| s.get("rate"))).filter(|r| *r >= 0.0);
    let exp = num(sched.and_then(|s| s.get("exponent"))).unwrap_or(1.0);
    let (fee_rate, fee_exp) = match m.get("feesEnabled").and_then(Value::as_bool) {
        // 明说收手续费, 费率却没有(格式变了): 不能悄悄当成不收
        Some(true) => (rate.unwrap_or(-1.0), exp),
        Some(false) => (0.0, 1.0),
        // 没写收不收: 有费率就按费率
        None => rate.map(|r| (r, exp)).unwrap_or((0.0, 1.0)),
    };
    Some(Round {
        event_id: ev.get("id").map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).unwrap_or_default(),
        condition_id: m.get("conditionId").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase(),
        title: ev.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
        start_ts,
        end_ts,
        pay,
        closed,
        fee_rate,
        fee_exp,
        volume: num(m.get("volume")).or_else(|| num(ev.get("volume"))).unwrap_or(0.0),
        token_up: tokens.first().cloned().unwrap_or_default(),
        token_down: tokens.get(1).cloned().unwrap_or_default(),
        slug,
    })
}

/// 地址里的路径: `https://host/events?slug=x` → `/events`
fn url_path(url: &str) -> &str {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let path = rest.find('/').map(|i| &rest[i..]).unwrap_or("/");
    path.split('?').next().unwrap_or(path)
}

/// 两个接口前面都有 CDN, 同一个地址的结果缓存 5 分钟(`cache-control: public, max-age=300`):
/// 同样的地址 10 秒问一次, 5 分钟里拿到的都是同一份旧数据(刚结算的还是没结算、最后几笔成交没有)。
/// 每次带上一个不一样的 `_` 参数(接口不认这个参数, 只是让 CDN 当成新地址), 拿到的就是现在的数据
fn fresh_url(url: &str) -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let sep = if url.contains('?') { '&' } else { '?' };
    format!("{url}{sep}_={}.{n}", jiff::Timestamp::now().as_millisecond())
}

pub fn iso(ts: i64) -> String {
    jiff::Timestamp::from_second(ts).map(|t| t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()).unwrap_or_default()
}

pub fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{param, Fake, Reply};
    use serde_json::json;

    fn event(prices: &str, status: &str) -> Value {
        json!({
            "id": "1514935",
            "slug": "btc-updown-15m-1796613300",
            "title": "Bitcoin Up or Down - December 6, 10:15PM-10:30PM ET",
            "markets": [{
                "conditionId": "0x01AFd0",
                "outcomes": "[\"Up\", \"Down\"]",
                "outcomePrices": prices,
                "clobTokenIds": "[\"11\", \"22\"]",
                "closed": true,
                "resolutionStatus": status,
                "feesEnabled": true,
                "feeSchedule": {"exponent": 1, "rate": 0.05, "takerOnly": true, "rebateRate": 0.2},
                "volume": "24810.76"
            }]
        })
    }

    /// 测试用: 试 2 次, 中间最多等 1 秒
    fn quick() -> Budget {
        Budget { tries: 2, each: Duration::from_secs(5), nap: Duration::from_secs(1), until: None }
    }

    /// 第 i 轮(5 分钟一轮)的事件
    fn event_no(i: i64) -> Value {
        let mut ev = event("[\"0.5\", \"0.5\"]", "");
        ev["slug"] = json!(format!("btc-updown-5m-{}", 1_796_613_300 + i * 300));
        ev
    }
    fn page(events: Vec<Value>, next: Option<&str>) -> Reply {
        let mut v = json!({"events": events});
        if let Some(c) = next {
            v["next_cursor"] = json!(c);
        }
        Reply::json(v)
    }
    fn list(f: &Fake) -> Result<Listing> {
        Client::with_bases(&f.base, &f.base).rounds_ending(1, "btc-updown-5m-", 1_796_613_300, 1_796_699_700, &quick())
    }
    fn starts(l: &Listing) -> Vec<i64> {
        l.rounds.iter().map(|r| (r.start_ts - 1_796_613_300) / 300).collect()
    }

    /// 列轮次按游标翻到没有游标为止(一页不满 100 条也接着翻), 顺序打乱、有重复也对; 只用新接口
    #[test]
    fn lists_rounds_by_cursor() {
        let f = Fake::start(|u| match param(u, "after_cursor").as_str() {
            "" => page(vec![event_no(2), event_no(0)], Some("a=/+b")),
            "a%3D%2F%2Bb" => page(vec![event_no(1), event_no(2)], Some("c")),
            "c" => page(vec![event_no(3), json!({"slug": "eth-updown-5m-1796613300"})], None),
            _ => Reply::status(422),
        });
        let l = list(&f).unwrap();
        assert_eq!((starts(&l), l.broken), (vec![0, 1, 2, 3], 0));
        assert_eq!((f.count("/events/keyset"), f.count("/events")), (3, 0));
        let u = &f.seen()[1];
        assert_eq!((param(u, "limit").as_str(), param(u, "order").as_str(), param(u, "offset").as_str()), ("100", "endDate", ""), "{u}");
        // 按 slug 查一轮; 没有这一轮是 None
        let c = Client::with_bases(&f.base, &f.base);
        assert_eq!(c.round_by_slug("btc-updown-5m-1796613300", &quick()).unwrap().map(|r| r.start_ts), Some(1_796_613_300));
        assert_eq!(c.round_by_slug("btc-updown-5m-1796699700", &quick()).unwrap(), None);
    }

    /// 游标不往前走、格式变了、有的轮次解不出来: 报错或者说清楚, 不能当成列完了
    #[test]
    fn listing_problems_are_not_silent() {
        // 一直给同一个游标(老接口也没有)
        let f = Fake::start(|u| if u.starts_with("/events/keyset") { page(vec![event_no(0)], Some("x")) } else { Reply::status(404) });
        let e = list(&f).unwrap_err();
        assert!(e.kind == ErrKind::Refused && e.msg.contains("游标"), "{e}");
        // 返回的不是 {"events": [...]}
        let f = Fake::start(|u| if u.starts_with("/events/keyset") { Reply::json(json!([])) } else { Reply::status(410) });
        assert!(list(&f).unwrap_err().msg.contains("格式"));
        // 一轮解不出来: 数出来; 全都解不出来: 报错
        let broken = || json!({"slug": "btc-updown-5m-1796613300", "markets": []});
        let f = Fake::start(move |_| page(vec![broken(), event_no(1)], None));
        let l = list(&f).unwrap();
        assert_eq!((starts(&l), l.broken), (vec![1], 1));
        let f = Fake::start(move |_| page(vec![broken()], None));
        assert!(list(&f).unwrap_err().msg.contains("格式变了"));
    }

    /// 新接口不认了: 换老接口顶着(按条数翻页), 十分钟里不再先试新的; 只是一时连不上的不换
    #[test]
    fn falls_back_to_the_old_listing() {
        let f = Fake::start(|u| {
            if u.starts_with("/events/keyset") {
                return Reply::status(404);
            }
            let from: i64 = param(u, "offset").parse().unwrap();
            Reply::json(json!((from..(from + 100).min(130)).map(event_no).collect::<Vec<_>>()))
                .header("deprecation", "true")
                .header("sunset", "Fri, 01 May 2026 00:00:00 GMT")
                .header("warning", "299 - \"use /events/keyset\"")
        });
        let c = Client::with_bases(&f.base, &f.base);
        assert!(c.retiring().is_empty());
        for _ in 0..2 {
            let l = c.rounds_ending(1, "btc-updown-5m-", 1_796_613_300, 1_796_699_700, &quick()).unwrap();
            assert_eq!(starts(&l), (0..130).collect::<Vec<_>>());
        }
        assert_eq!((f.count("/events/keyset"), f.count("/events")), (1, 4));
        // 老接口的响应头里写着要停用: 记下来(只记一条)
        let r = c.retiring();
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].path.as_str(), r[0].sunset.as_str()), ("/events", "2026-05-01"));
        assert_eq!(r[0].to_string(), "Polymarket 标明接口 /events 要停用(停用日 2026-05-01), 平台说明: use /events/keyset");
    }

    /// 试够了次数、平台让等很久、过了最晚的时间: 马上放手, 不干等; 平台让等多久带在错误里
    #[test]
    fn gives_up_without_waiting() {
        let f = Fake::start(|u| match u.split('?').next().unwrap() {
            "/v2/trades" if u.contains("condition=long") => Reply::status(429).header("Retry-After", "90"),
            "/v2/trades" if u.contains("condition=soon") => Reply::status(429).header("Retry-After", "0.2"),
            _ => Reply::status(500),
        });
        let c = Client::with_bases(&f.base, &f.base);
        let ask = |cond: &str, b: Budget| {
            let (n, t) = (f.seen().len(), Instant::now());
            let e = c.fills_of_conditions(&[cond], &b).unwrap_err();
            (f.seen().len() - n, t.elapsed(), e)
        };
        // 让等一下就等一下, 试够 3 次
        let (n, took, e) = ask("soon", Budget::sync());
        assert!(n == 3 && took < Duration::from_secs(2) && e.wait == 1, "{n} {took:?} {e:?}");
        // 最后一次失败以后不再等: 试 2 次中间只等 0.5 秒
        let (n, took, e) = ask("x", quick());
        assert!(n == 2 && took < Duration::from_millis(1400) && e.wait == 0, "{n} {took:?} {e:?}");
        // 等完就过点了: 不等
        let (n, took, _) = ask("x", Budget { until: Some(Instant::now() + Duration::from_millis(300)), ..Budget::patient() });
        assert!(n == 1 && took < Duration::from_millis(400), "{n} {took:?}");
        let (n, _, e) = ask("x", Budget { until: Some(Instant::now()), ..Budget::patient() });
        assert!(n == 0 && e.msg.contains("等了太久"), "{n} {e:?}");
        // 让等 90 秒: 问一次就放手; 别的请求也先停一下(最多 5 秒), 页面上等着的等不了那么久就直接说
        let (n, took, e) = ask("long", Budget::sync());
        assert!(n == 1 && took < Duration::from_secs(1) && e.wait == 90 && e.limited && e.kind == ErrKind::Busy, "{n} {took:?} {e:?}");
        let (n, took, e) = ask("x", Budget { until: Some(Instant::now() + Duration::from_secs(2)), ..Budget::page() });
        assert!(n == 0 && took < Duration::from_millis(500) && e.msg.contains("排队等太久"), "{n} {took:?} {e:?}");
        assert_eq!(c.health().1.fails, 6);
    }

    /// 退出时: 正在等着重试的马上醒, 之后的请求不再发; 不算接口出错
    #[test]
    fn shutdown_wakes_waiting_requests() {
        let f = Fake::start(|_| Reply::status(503).header("Retry-After", "30"));
        let c = Client::with_bases(&f.base, &f.base);
        std::thread::scope(|s| {
            let h = s.spawn(|| c.fills_of_conditions(&["x"], &Budget::patient()));
            while f.seen().is_empty() {
                std::thread::sleep(Duration::from_millis(10));
            }
            std::thread::sleep(Duration::from_millis(100));
            let t = Instant::now();
            c.shutdown();
            assert_eq!(h.join().unwrap().unwrap_err().kind, ErrKind::Stopped);
            assert!(t.elapsed() < Duration::from_secs(1));
        });
        assert_eq!(c.round_by_slug("btc-updown-5m-1796613300", &quick()).unwrap_err().kind, ErrKind::Stopped);
        assert_eq!((f.seen().len(), c.health()), (1, Default::default()));
    }

    /// 一直失败才算停了: 只失败一次的不算, 成功一次就恢复
    /// 收盘了的轮次少了结算、拉成交要用的字段(改名了): 算解不出来, 一轮也解不出来时算接口没通; 没收盘的缺了不要紧
    #[test]
    fn ended_rounds_without_the_needed_fields_are_an_outage() {
        let now = crate::clock::Clock::now() / 300 * 300;
        let (old, open) = (now - 3600, now + 3600);
        let ev = |start: i64, drop: &str| {
            let mut e = event("[\"0.5\", \"0.5\"]", "");
            e["slug"] = json!(format!("btc-updown-5m-{start}"));
            e["markets"][0].as_object_mut().unwrap().remove(drop);
            e
        };
        for (field, start, want) in [
            ("conditionId", old, (0, 1)),
            ("outcomePrices", old, (0, 1)),
            ("closed", old, (0, 1)),
            ("volume", old, (1, 0)),
            ("clobTokenIds", old, (1, 0)),
            ("conditionId", open, (1, 0)),
            ("closed", open, (1, 0)),
        ] {
            let mut l = Listing::default();
            l.take(&[ev(start, field)], &|_| true);
            assert_eq!((l.rounds.len(), l.broken), want, "{field}");
        }
        // 没有 closed, 但写着结算了: 照样能统计
        let mut e = ev(old, "closed");
        e["markets"][0]["resolutionStatus"] = json!("resolved");
        e["markets"][0]["outcomePrices"] = json!("[\"1\", \"0\"]");
        let mut l = Listing::default();
        l.take(&[e], &|_| true);
        assert_eq!((l.rounds.len(), l.broken), (1, 0));
        // 列轮次: 没收盘的照样存, 可接口算不通; 按名字问: 报错
        let (a, b) = (ev(old, "outcomePrices"), ev(open, "outcomePrices"));
        let f = Fake::start(move |u| Reply::json(json!({"events": if u.contains("slug=") { vec![a.clone()] } else { vec![a.clone(), b.clone()] }})));
        let c = Client::with_bases(&f.base, &f.base);
        let l = c.rounds_ending(1, "btc-updown-5m-", 0, 1, &quick()).unwrap();
        assert_eq!((l.rounds.len(), l.broken, c.health().0.fails), (1, 1, 1));
        let e = c.rounds_by_slug(&[&format!("btc-updown-5m-{old}")], &quick()).unwrap_err();
        assert!(e.msg.contains("一轮也解不出来") && c.health().0.fails == 2, "{e:?}");
    }

    /// 平台说太快了: 大家一起停(最多 5 秒), 停完从零开始攒, 不会一下子又冲上去
    #[test]
    fn bucket_pauses_everyone() {
        let b = Bucket::new(20.0);
        let mut b = lock(&b);
        let t = Instant::now();
        let ms = |n: u64| t + Duration::from_millis(n);
        assert!((0..20).all(|_| b.take(ms(1)).is_ok()) && b.take(ms(1)).is_err());
        assert!(b.take(ms(60)).is_ok());
        b.pause(ms(1000), Duration::from_secs(2));
        b.pause(ms(1000), Duration::from_secs(1));
        assert_eq!(b.take(ms(1500)), Err(Duration::from_millis(1500)));
        assert!(b.take(ms(3001)).is_err() && b.take(ms(3060)).is_ok() && b.take(ms(3061)).is_err());
        b.pause(ms(4000), Duration::from_secs(600));
        assert_eq!(b.take(ms(4000)), Err(HOLD_MAX));
    }

    /// 系列里混进来一两个别的名字不算; 一成以上认不出来就是改名了
    #[test]
    fn many_strange_names_mean_a_rename() {
        let mut l = Listing::default();
        let odd = [event_no(3)["slug"].clone(), event_no(4)["slug"].clone()];
        l.take(&(0..19).map(event_no).collect::<Vec<_>>(), &|s| odd.iter().all(|x| x != s));
        assert!(l.strange == 2 && l.renamed().is_some_and(|w| w.contains("19 轮里有 2 轮")), "{}", l.strange);
        l.take(&(20..27).map(event_no).collect::<Vec<_>>(), &|_| true);
        assert_eq!(l.renamed(), None);
    }

    #[test]
    fn health_remembers_since_when() {
        let mut h = Health::default();
        h.note(1000, None);
        h.note(1010, Some("HTTP 500"));
        assert!(h.ok_at == 1000 && h.bad_since == 1010 && !h.down(2000, 180));
        h.note(1100, Some("HTTP 502"));
        assert!(h.bad_since == 1010 && h.err == "HTTP 502" && !h.down(1189, 180) && h.down(1190, 180));
        h.note(1200, None);
        assert_eq!(h, Health { ok_at: 1200, ..Health::default() });
    }

    /// 一次问几轮: 每一轮一个 slug 参数, 别的市场的也行; 没有的不在结果里
    #[test]
    fn asks_several_rounds_at_once() {
        let f = Fake::start(|u| {
            let want: Vec<&str> = u.split(['?', '&']).filter_map(|p| p.strip_prefix("slug=")).collect();
            page([event_no(0), event_no(1), event("[\"1\", \"0\"]", "resolved")].into_iter().filter(|e| want.contains(&e["slug"].as_str().unwrap())).collect(), None)
        });
        let c = Client::with_bases(&f.base, &f.base);
        let got = c.rounds_by_slug(&["btc-updown-5m-1796613600", "btc-updown-15m-1796613300", "eth-updown-5m-1796613300"], &quick()).unwrap();
        let mut slugs: Vec<_> = got.iter().map(|r| (r.slug.as_str(), r.pay.is_some())).collect();
        slugs.sort();
        assert_eq!(slugs, [("btc-updown-15m-1796613300", true), ("btc-updown-5m-1796613600", false)]);
        assert_eq!(f.seen().len(), 1);
        assert!(c.rounds_by_slug(&[], &quick()).unwrap().is_empty());
        assert_eq!(f.seen().len(), 1);
    }

    /// 真实接口: 一次问几十轮(几个市场混着)和按系列列出来的一样。要联网: `cargo test live_ -- --ignored`
    #[test]
    #[ignore]
    fn live_ask_by_slug_agrees_with_listing() {
        let c = Client::new();
        let now = crate::clock::Clock::now();
        let mut want: Vec<Round> = Vec::new();
        for m in ["btc-updown-5m", "xrp-updown-15m", "xau-updown-15m", "nvda-updown-1h", "eurusd-updown-1d", "btc-updown-4h"] {
            let m = crate::markets::find(m).unwrap();
            want.extend(c.rounds_ending(m.series_id, &m.slug_prefix(), now - 86_400, now - 3600, &Budget::patient()).unwrap().rounds.into_iter().rev().take(9));
        }
        want.sort_by(|a, b| a.slug.cmp(&b.slug));
        let slugs: Vec<&str> = want.iter().map(|r| r.slug.as_str()).collect();
        let mut got = c.rounds_by_slug(&slugs, &Budget::patient()).unwrap();
        got.sort_by(|a, b| a.slug.cmp(&b.slug));
        println!("{} 轮", want.len());
        assert!(want.len() > 20 && got == want);
    }

    #[test]
    fn url_path_strips_host_and_query() {
        assert_eq!(url_path("https://x.y/v2/trades?a=/b"), "/v2/trades");
        assert_eq!(url_path("http://127.0.0.1:80/events/keyset"), "/events/keyset");
        assert_eq!(url_path("https://x.y"), "/");
    }

    /// 连真接口核对(平常不跑: `cargo test --release live_ -- --ignored`): 每个市场最近两天的轮次, 新老两个接口列出来的一模一样
    #[test]
    #[ignore]
    fn live_new_and_old_listing_agree() {
        let c = Client::new();
        let now = crate::clock::Clock::now();
        let all = crate::markets::ALL;
        let (next, total, bad) = (AtomicU64::new(0), AtomicU64::new(0), Mutex::new(Vec::new()));
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    while let Some(m) = all.get(next.fetch_add(1, Ordering::Relaxed) as usize) {
                        let prefix = m.slug_prefix();
                        let filter = format!("series_id={}&end_date_min={}&end_date_max={}&order=endDate&ascending=true", m.series_id, iso(now - 2 * 86_400), iso(now + 3600));
                        let key = |l: Listing| {
                            let mut v: Vec<_> = l.rounds.into_iter().map(|r| (r.start_ts, r.end_ts, r.slug, r.condition_id, r.fee_rate, r.pay.is_some())).collect();
                            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
                            (v, l.broken)
                        };
                        let new = key(c.events_by_cursor(&filter, &|s| s.starts_with(&prefix), &Budget::patient()).unwrap());
                        let old = key(c.events_by_offset(&filter, &|s| s.starts_with(&prefix), &Budget::patient()).unwrap());
                        total.fetch_add(new.0.len() as u64, Ordering::Relaxed);
                        if new != old || new.1 > 0 {
                            bad.lock().unwrap().push(format!("{}: 新 {} 轮, 老 {} 轮, 解不出来 {} 轮", m.key, new.0.len(), old.0.len(), new.1));
                        }
                    }
                });
            }
        });
        println!("{} 个市场 {} 轮; 停用提示: {:?}", all.len(), total.load(Ordering::Relaxed), c.retiring());
        assert!(bad.lock().unwrap().is_empty(), "{:?}", bad.lock().unwrap());
        assert!(total.load(Ordering::Relaxed) > 1000);
    }

    #[test]
    fn fresh_url_adds_a_unique_param() {
        let a = fresh_url("https://x/events?slug=s");
        let b = fresh_url("https://x/events?slug=s");
        assert!(a.starts_with("https://x/events?slug=s&_="), "{a}");
        assert_ne!(a, b);
        assert!(fresh_url("https://x/events").starts_with("https://x/events?_="));
    }

    #[test]
    fn parses_resolved_event() {
        let r = parse_event(&event("[\"0\", \"1\"]", "resolved")).unwrap();
        assert_eq!(r.start_ts, 1796613300);
        assert_eq!(r.end_ts, 1796613300 + 900);
        assert_eq!(r.pay, Some((0.0, 1.0)));
        assert_eq!(r.condition_id, "0x01afd0");
        assert_eq!(r.fee_rate, 0.05);
        assert_eq!(r.token_down, "22");
        assert!((r.volume - 24810.76).abs() < 1e-9);
    }

    #[test]
    fn live_prices_are_not_a_result() {
        let mut ev = event("[\"0.785\", \"0.215\"]", "active");
        ev["markets"][0]["closed"] = json!(false);
        assert_eq!(parse_event(&ev).unwrap().pay, None);
    }

    #[test]
    fn half_half_needs_resolution() {
        assert_eq!(parse_event(&event("[\"0.5\", \"0.5\"]", "")).unwrap().pay, None);
        assert_eq!(parse_event(&event("[\"0.5\", \"0.5\"]", "resolved")).unwrap().pay, Some((0.5, 0.5)));
        assert_eq!(parse_event(&event("[\"1\", \"0\"]", "")).unwrap().pay, Some((1.0, 0.0)));
    }

    #[test]
    fn dated_rounds_use_gamma_times() {
        // 外汇周一那轮: 上周五 17:00 ET 到周一 17:00 ET, 72 小时
        let mut ev = event("[\"0\", \"1\"]", "resolved");
        ev["slug"] = json!("eurusd-up-or-down-on-december-14-2026");
        ev["startTime"] = json!("2026-12-11T22:00:00Z");
        ev["endDate"] = json!("2026-12-14T22:00:00Z");
        let r = parse_event(&ev).unwrap();
        assert_eq!((r.start_ts, r.end_ts - r.start_ts), (1_797_026_400, 72 * 3600));
        // "开盘涨跌": 事件的 startTime 是挂出来的时间(带毫秒), 市场的 eventStartTime 写的却是收盘时间
        let mut ev = event("[\"1\", \"0\"]", "resolved");
        ev["slug"] = json!("usa500-etf-opens-up-or-down-on-december-16-2026");
        ev["startTime"] = json!("2026-12-15T21:15:00.028Z");
        ev["endDate"] = json!("2026-12-16T14:30:00Z");
        ev["markets"][0]["eventStartTime"] = json!("2026-12-16T14:30:00Z");
        let r = parse_event(&ev).unwrap();
        assert_eq!((r.start_ts, r.end_ts), (1_797_369_300, 1_797_431_400));
        // 没有 startTime 时用市场的 eventStartTime, 但不能不早于收盘
        ev.as_object_mut().unwrap().remove("startTime");
        assert!(parse_event(&ev).is_none());
        ev["markets"][0]["eventStartTime"] = json!("2026-12-16T09:00:00Z");
        assert_eq!(parse_event(&ev).unwrap().start_ts, 1_797_411_600);
        // 没有收盘时间的不要
        ev.as_object_mut().unwrap().remove("endDate");
        assert!(parse_event(&ev).is_none());
    }

    #[test]
    fn crypto_round_end_across_dst() {
        // 加密货币日涨跌: 夏令时开始那天美东中午到中午只有 23 小时, 收盘按 Gamma 写的
        let mut ev = event("[\"0\", \"1\"]", "resolved");
        ev["slug"] = json!("btc-updown-1d-1804957200"); // 2027-03-13 17:00 UTC
        ev["endDate"] = json!("2027-03-14T16:00:00Z");
        assert_eq!(parse_event(&ev).unwrap().end_ts, 1_805_040_000);
        // 差一小时以上的(数据怪)不信, 没写的也一样: 按 24 小时
        ev["endDate"] = json!("2027-03-20T16:00:00Z");
        assert_eq!(parse_event(&ev).unwrap().end_ts, 1_804_957_200 + 86_400);
        ev.as_object_mut().unwrap().remove("endDate");
        assert_eq!(parse_event(&ev).unwrap().end_ts, 1_804_957_200 + 86_400);
        // 4 小时: 切换时是整个时间表挪一小时(新旧两套重叠的那天也是), 每一轮还是 4 小时
        let mut ev = event("[\"1\", \"0\"]", "resolved");
        ev["slug"] = json!("btc-updown-4h-1772956800"); // 2026-03-08 08:00 UTC, 新旧两套重叠的那天
        ev["markets"][0]["endDate"] = json!("2026-03-08T12:00:00Z");
        assert_eq!(parse_event(&ev).unwrap().end_ts, 1_772_956_800 + 14_400);
        ev["markets"][0]["endDate"] = json!("2026-03-09T12:00:00Z");
        assert_eq!(parse_event(&ev).unwrap().end_ts, 1_772_956_800 + 14_400);
    }

    #[test]
    fn unknown_fee_is_not_free() {
        let mut ev = event("[\"1\", \"0\"]", "resolved");
        let fee = |ev: &Value| parse_event(ev).map(|r| (r.fee_rate, r.fee_exp)).unwrap();
        assert_eq!(fee(&ev), (0.05, 1.0));
        ev["markets"][0]["feeSchedule"] = json!({"exponent": 1, "takerRate": 0.05});
        assert_eq!(fee(&ev).0, -1.0);
        ev["markets"][0]["feeSchedule"] = Value::Null;
        assert_eq!(fee(&ev).0, -1.0);
        ev["markets"][0]["feesEnabled"] = json!(false);
        assert_eq!(fee(&ev), (0.0, 1.0));
        // 没写收不收: 有费率就按费率, 都没有当不收(老轮次)
        ev["markets"][0].as_object_mut().unwrap().remove("feesEnabled");
        assert_eq!(fee(&ev), (0.0, 1.0));
        ev["markets"][0]["feeSchedule"] = json!({"rate": 0.07, "exponent": 1});
        assert_eq!(fee(&ev), (0.07, 1.0));
    }

    #[test]
    fn null_fields_do_not_break_a_page() {
        let a = "0x06bb7ab6b096f703af44ddfd2213bc847689e63b";
        let b = "0x1111111111111111111111111111111111111111";
        let page: TradesPage = serde_json::from_value(json!({"data": [
            {"proxy_wallet": a.to_uppercase().replace("0X", "0x"), "side": "BUY", "condition_id": "0xC", "outcome_index": 0, "size": 2.0, "price": 0.5, "timestamp": 1, "transaction_hash": "0xT", "name": null, "pseudonym": null, "slug": null},
            {"proxy_wallet": b, "side": "SELL", "outcome_index": null, "size": 1.0},
            {"proxy_wallet": "not-an-address", "side": "BUY", "condition_id": "0xC", "outcome_index": 0, "size": 1.0, "price": 0.5},
            {"proxy_wallet": 5}
        ], "pagination": null})).unwrap();
        let rows: Vec<Option<Fill>> = page.data.into_iter().map(|v| serde_json::from_value::<RawTrade>(v).ok().and_then(RawTrade::into_fill)).collect();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].as_ref().unwrap().wallet, a);
        assert!(rows[1].is_none()); // 不知道是哪一边
        assert!(rows[2].is_none()); // 地址格式不对
        assert!(rows[3].is_none()); // 格式不对
    }

    /// 解不出来的行、只在"吃单"那份里有的行, 记到它那一轮头上; 格式整个变了、翻页信息自相矛盾要报错, 不能当成没有成交
    #[test]
    fn lost_rows_and_broken_pages_are_reported() {
        let a = "0x06bb7ab6b096f703af44ddfd2213bc847689e63b";
        let row = move |cond: &str, tx: &str| json!({"proxy_wallet": a, "side": "BUY", "condition_id": cond, "outcome_index": 0, "size": 2.0, "price": 0.5, "timestamp": 9, "transaction_hash": tx});
        let f = Fake::start(move |u| {
            let mut nameless = row("0xB", "t3");
            nameless["price"] = Value::Null;
            let taker = param(u, "taker_only") == "true";
            match param(u, "condition").as_str() {
                "ok" if taker => Reply::json(json!({"data": [row("0xA", "t1"), row("0xB", "只在这里")]})),
                "ok" => Reply::json(json!({"data": [row("0xA", "t1"), row("0xA", "t2"), nameless, {"side": "BUY"}], "pagination": {"has_more": false, "next_cursor": null}})),
                "renamed" => Reply::json(json!({"trades": [row("0xA", "t1")]})),
                "null" => Reply::json(json!({"data": null})),
                _ => Reply::json(json!({"data": [row("0xA", "t1")], "pagination": {"has_more": true, "next_cursor": null}})),
            }
        });
        let c = Client::with_bases(&f.base, &f.base);
        let t = c.fills_of_conditions(&["ok"], &quick()).unwrap();
        assert_eq!((t.fills.len(), t.lost_total()), (2, 3));
        // 0xa 只摊上那行认不出是哪一轮的; 0xb 另外还有价格是 null 的、只在吃单那份里的
        assert_eq!((t.lost_in("0xa"), t.lost_in("0xb")), (1, 3));
        for bad in ["renamed", "null", "more"] {
            assert_eq!(c.fills_of_conditions(&[bad], &quick()).unwrap_err().kind, ErrKind::Refused, "{bad}");
        }
    }

    /// 按地址拉(poly pnl): 串关、别的市场里解不出来的不算漏; 涨跌市场的、认不出是什么的才算
    #[test]
    fn other_markets_are_not_lost_rows() {
        let a = "0x06bb7ab6b096f703af44ddfd2213bc847689e63b";
        let row = move |slug: &str, tx: &str, outcome: i64| json!({"proxy_wallet": a, "side": "BUY", "condition_id": "0xC", "slug": slug, "outcome_index": outcome, "size": 2.0, "price": 0.5, "timestamp": 9, "transaction_hash": tx});
        let f = Fake::start(move |u| {
            let taker = param(u, "taker_only") == "true";
            let mut rows = vec![row("btc-updown-5m-1796573700", "t1", 0), row("will-it-rain", "t2", 1)];
            if taker {
                rows.push(row("will-it-rain", "只在这里", 0));
            } else {
                rows.extend([row("", "串关", 999), row("will-it-rain", "怪的", 7)]);
                if param(u, "user") == "bad" {
                    rows.extend([row("btc-updown-5m-1796573700", "坏的", 7), row("", "没有名字", 7)]);
                }
            }
            Reply::json(json!({"data": rows}))
        });
        let c = Client::with_bases(&f.base, &f.base);
        let n = |q: &str| c.fills(q, &quick()).map(|t| (t.fills.len(), t.lost_total())).unwrap();
        assert_eq!((n("user=ok&start=1&end=9"), n("user=bad&start=1&end=9")), ((2, 0), (2, 2)));
        // 按轮次拉的, 什么都不该有解不出来的
        assert_eq!(n("user=ok&condition=0xc"), (2, 3));
    }

    /// 真实成交核对得上(要联网, 平常不跑): 每个市场最近结算的几轮
    #[test]
    #[ignore]
    fn live_trades_add_up() {
        let c = Client::new();
        let now = crate::clock::Clock::now();
        let all = crate::markets::ALL;
        let (next, bad) = (AtomicU64::new(0), Mutex::new(Vec::new()));
        let seen = Mutex::new((0usize, 0usize, 0.0f64));
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    while let Some(m) = all.get(next.fetch_add(1, Ordering::Relaxed) as usize) {
                        let back = if m.secs >= 86_400 { 3 * 86_400 } else { (m.secs * 6).min(86_400) };
                        let list = c.rounds_ending(m.series_id, &m.slug_prefix(), now - 1200 - back, now - 1200, &Budget::patient()).unwrap();
                        let rounds: Vec<_> = list.rounds.iter().filter(|r| r.pay.is_some()).take(4).collect();
                        let t = c.fills_of_conditions(&rounds.iter().map(|r| r.condition_id.as_str()).collect::<Vec<_>>(), &Budget::patient()).unwrap();
                        for r in rounds {
                            let these: Vec<&Fill> = t.fills.iter().filter(|f| f.condition_id == r.condition_id).collect();
                            let a = crate::audit::check(&these, r.volume, t.lost_in(&r.condition_id));
                            let mut s = seen.lock().unwrap();
                            s.0 += 1;
                            s.1 += these.len();
                            if r.volume > 0.0 {
                                s.2 = s.2.max((r.volume - a.taker_sh).abs());
                            }
                            if !a.flaw.is_empty() {
                                bad.lock().unwrap().push(format!("{}: {}", r.slug, a.flaw));
                            }
                        }
                    }
                });
            }
        });
        println!("{:?} (轮次, 成交行数, 和 Gamma 成交额最多差几份)", seen.lock().unwrap());
        assert!(bad.lock().unwrap().is_empty(), "{:#?}", bad.lock().unwrap());
    }

    #[test]
    fn taker_marking_is_one_to_one() {
        let f = |w: &str, buy: bool| Fill {
            condition_id: "c".into(),
            slug: "s".into(),
            wallet: w.into(),
            buy,
            outcome: 0,
            size: 5.0,
            price: 0.5,
            ts: 1,
            tx: "0xt".into(),
            taker: false,
            name: String::new(),
        };
        let mut all = vec![f("a", true), f("a", true), f("b", false)];
        // 多出来的一条吃单(全部成交里没有)要报出来
        let left = mark_takers(&mut all, vec![f("a", true), f("x", true)]);
        assert_eq!(all.iter().filter(|x| x.taker).count(), 1);
        assert!(!all[2].taker);
        assert_eq!(left, vec![f("x", true)]);
    }

    #[test]
    fn parse_event_uses_end_date_and_rejects_disputed() {
        let mut ev = event("[\"1\", \"0\"]", "resolved");
        let want_end = 1796613300 + 1200;
        ev["markets"][0]["endDate"] = json!(iso(want_end));
        let r = parse_event(&ev).unwrap();
        assert_eq!(r.end_ts, want_end);
        for st in ["disputed", "proposed", "pending"] {
            let d = event("[\"1\", \"0\"]", st);
            assert_eq!(parse_event(&d).unwrap().pay, None, "status={st}");
        }
    }

    #[test]
    fn num_rejects_non_finite() {
        assert_eq!(num(Some(&json!("NaN"))), None);
        assert_eq!(num(Some(&json!("inf"))), None);
        assert_eq!(num(Some(&json!("-Infinity"))), None);
        assert_eq!(num(Some(&json!("12.5"))), Some(12.5));
    }

    #[test]
    fn into_fill_rejects_out_of_range_price_and_ts() {
        let w = "0x06bb7ab6b096f703af44ddfd2213bc847689e63b";
        for (price, ts) in [(-0.01, 10), (0.0, 10), (1.01, 10), (f64::NAN, 10), (0.5, 0), (0.5, -5)] {
            let raw = RawTrade {
                proxy_wallet: w.into(),
                side: "BUY".into(),
                condition_id: "0xc".into(),
                outcome_index: 0,
                size: 1.0,
                price,
                timestamp: ts,
                transaction_hash: "0xt".into(),
                slug: "s".into(),
                name: String::new(),
                pseudonym: String::new(),
            };
            assert!(raw.into_fill().is_none(), "price={price} ts={ts}");
        }
    }

    #[test]
    fn mark_takers_separates_condition_ids() {
        let f = |cond: &str| Fill {
            condition_id: cond.into(),
            slug: "s".into(),
            wallet: "0x06bb7ab6b096f703af44ddfd2213bc847689e63b".into(),
            buy: true,
            outcome: 0,
            size: 5.0,
            price: 0.5,
            ts: 1,
            tx: "0xt".into(),
            taker: false,
            name: String::new(),
        };
        let mut all = vec![f("0xa"), f("0xb")];
        assert!(mark_takers(&mut all, vec![f("0xb")]).is_empty());
        assert!(!all[0].taker);
        assert!(all[1].taker);
    }
}
