//! 访问 Polymarket 的公开接口(不需要 API Key, 也不需要私钥):
//! - Gamma `https://gamma-api.polymarket.com/events`: 某个系列在某段时间里有哪些轮次、结算结果、费率;
//! - Data API v2 `https://data-api.polymarket.com/v2/trades`: 一轮(或一个地址)的全部成交, 带着双方(maker / taker)。
//!
//! 接口限额是按 IP 算的(Data API v2 `/trades` 每 10 秒 300 次), 这里统一限速, 遇到 429 / 503 按 `Retry-After` 等一下再试。

use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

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

#[derive(Debug)]
pub struct ApiError(pub String);
impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ApiError {}
pub type Result<T> = std::result::Result<T, ApiError>;

/// 简单的令牌桶: 每秒最多 `rate` 次
struct Bucket {
    rate: f64,
    tokens: f64,
    last: Instant,
}

pub struct Client {
    agent: ureq::Agent,
    gamma: String,
    data: String,
    data_bucket: Mutex<Bucket>,
    gamma_bucket: Mutex<Bucket>,
    /// 用过的请求次数(看板上显示)
    pub requests: std::sync::atomic::AtomicU64,
}

impl Client {
    pub fn new() -> Client {
        Client::with_bases(GAMMA, DATA)
    }

    pub fn with_bases(gamma: &str, data: &str) -> Client {
        let https_only = gamma.starts_with("https://") && data.starts_with("https://");
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(40)))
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
            data_bucket: Mutex::new(Bucket { rate: 20.0, tokens: 20.0, last: Instant::now() }),
            gamma_bucket: Mutex::new(Bucket { rate: 25.0, tokens: 25.0, last: Instant::now() }),
            requests: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn wait(bucket: &Mutex<Bucket>) {
        loop {
            let pause = {
                let mut b = bucket.lock().unwrap();
                let now = Instant::now();
                let gained = now.duration_since(b.last).as_secs_f64() * b.rate;
                b.tokens = (b.tokens + gained).min(b.rate);
                b.last = now;
                if b.tokens >= 1.0 {
                    b.tokens -= 1.0;
                    return;
                }
                Duration::from_secs_f64((1.0 - b.tokens) / b.rate)
            };
            std::thread::sleep(pause);
        }
    }

    /// GET 一个地址拿 JSON; 网络错误、429、5xx 最多试 6 次
    fn get_json(&self, url: &str, gamma: bool) -> Result<Value> {
        let mut delay = Duration::from_millis(500);
        let mut last_err = String::new();
        for attempt in 0..6 {
            Client::wait(if gamma { &self.gamma_bucket } else { &self.data_bucket });
            self.requests.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            match self.agent.get(url).header("Accept", "application/json").call() {
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    let retry_after = resp
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<f64>().ok());
                    let body = match resp.body_mut().with_config().limit(32 * 1024 * 1024).read_to_string() {
                        Ok(b) => b,
                        Err(e) => {
                            last_err = format!("读取接口响应失败: {e}");
                            if attempt < 5 {
                                std::thread::sleep(delay);
                                delay = (delay * 2).min(Duration::from_secs(20));
                            }
                            continue;
                        }
                    };
                    if status == 200 {
                        match serde_json::from_str(&body) {
                            Ok(v) => return Ok(v),
                            // 偶尔会回一半(连接断了)或者回一个错误页: 等一下再试
                            Err(e) => {
                                last_err = format!("接口返回的不是 JSON ({e})");
                                if attempt < 5 {
                                    std::thread::sleep(delay);
                                    delay = (delay * 2).min(Duration::from_secs(20));
                                }
                                continue;
                            }
                        }
                    }
                    last_err = format!("HTTP {status}: {}", body.chars().take(300).collect::<String>());
                    if status == 429 || status >= 500 {
                        // Retry-After 可能是 nan / inf 这种怪值: 不认就按自己的退避
                        let wait = retry_after.filter(|s| s.is_finite()).map(|s| Duration::from_secs_f64(s.clamp(0.2, 60.0))).unwrap_or(delay);
                        std::thread::sleep(wait);
                        delay = (delay * 2).min(Duration::from_secs(20));
                        continue;
                    }
                    return Err(ApiError(format!("{last_err} ({url})")));
                }
                Err(e) => {
                    last_err = format!("网络错误: {e}");
                    if attempt < 5 {
                        std::thread::sleep(delay);
                        delay = (delay * 2).min(Duration::from_secs(20));
                    }
                }
            }
        }
        Err(ApiError(format!("{last_err} ({url})")))
    }

    /// 某个系列里, 收盘时间落在 (end_min, end_max] 的全部轮次
    pub fn rounds_ending(&self, series_id: u32, prefix: &str, end_min: i64, end_max: i64) -> Result<Vec<Round>> {
        let mut out = Vec::new();
        let mut offset = 0;
        loop {
            let url = format!(
                "{}/events?series_id={series_id}&end_date_min={}&end_date_max={}&limit=100&offset={offset}&order=endDate&ascending=true",
                self.gamma,
                iso(end_min + 1),
                iso(end_max)
            );
            let v = self.get_json(&url, true)?;
            let arr = v.as_array().ok_or_else(|| ApiError(format!("Gamma 返回的不是列表: {url}")))?;
            for ev in arr {
                if let Some(r) = parse_event(ev) {
                    if r.slug.starts_with(prefix) {
                        out.push(r);
                    }
                }
            }
            if arr.len() < 100 {
                break;
            }
            offset += arr.len();
            if offset > 5000 {
                return Err(ApiError(format!("Gamma 列表超过 5000 条还没完, 只拿一部分会漏轮次: {url}")));
            }
        }
        out.sort_by_key(|r| r.start_ts);
        out.dedup_by(|a, b| a.slug == b.slug);
        Ok(out)
    }

    /// 按 slug 查一轮
    pub fn round_by_slug(&self, slug: &str) -> Result<Option<Round>> {
        let url = format!("{}/events?slug={}", self.gamma, enc(slug));
        let v = self.get_json(&url, true)?;
        Ok(v.as_array().and_then(|a| a.first()).and_then(parse_event))
    }

    /// 拉成交: `query` 是 `condition=…` 或 `user=…&start=…&end=…`; 每一行都带上是不是 taker
    pub fn fills(&self, query: &str) -> Result<Vec<Fill>> {
        let all = self.trades_raw(query, false)?;
        let takers = self.trades_raw(query, true)?;
        Ok(mark_takers(all, takers))
    }

    /// 一轮或几轮(最多 20 个 condition)的全部成交
    pub fn fills_of_conditions(&self, conditions: &[&str]) -> Result<Vec<Fill>> {
        if conditions.is_empty() {
            return Ok(Vec::new());
        }
        self.fills(&format!("condition={}", conditions.join(",")))
    }

    fn trades_raw(&self, query: &str, taker_only: bool) -> Result<Vec<Fill>> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        let mut bad = 0usize;
        for page_no in 0..=MAX_PAGES {
            if page_no == MAX_PAGES {
                return Err(ApiError(format!("成交翻了 {MAX_PAGES} 页还没完, 只拿一部分盈亏会算错: {query}")));
            }
            let url = match &cursor {
                None => format!("{}/v2/trades?{query}&taker_only={taker_only}&filter_amount=0&limit=1000", self.data),
                Some(c) => format!(
                    "{}/v2/trades?{query}&taker_only={taker_only}&filter_amount=0&cursor={}",
                    self.data,
                    enc(c)
                ),
            };
            let v = self.get_json(&url, false)?;
            let page: TradesPage = serde_json::from_value(v)
                .map_err(|e| ApiError(format!("成交的格式和预期的不一样 ({e}): {url}")))?;
            // 一行一行解析: 某一行格式怪(比如字段是 null)只丢这一行, 不让整批失败
            for row in page.data {
                match serde_json::from_value::<RawTrade>(row) {
                    Ok(t) => {
                        if let Some(f) = t.into_fill() {
                            out.push(f);
                        }
                    }
                    Err(_) => bad += 1,
                }
            }
            match page.pagination.and_then(|p| p.next_cursor).filter(|c| !c.is_empty()) {
                Some(c) => cursor = Some(c),
                None => break,
            }
        }
        if bad > 0 {
            eprintln!("[接口] {query}: {bad} 行成交格式不对, 跳过了");
        }
        Ok(out)
    }
}

impl Default for Client {
    fn default() -> Self {
        Client::new()
    }
}

/// 成交最多翻几页(每页 1000 行)
const MAX_PAGES: usize = 5000;

#[derive(Deserialize)]
struct TradesPage {
    #[serde(default, deserialize_with = "nullable")]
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
            || !(0.0..=1.0).contains(&self.price)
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

/// 全部成交里哪些是 taker 那一边: 和 `taker_only=true` 拉到的一行一行对上(同一市场、同一笔交易、同一个地址、同一边、同样的份数和价格)
pub fn mark_takers(mut all: Vec<Fill>, takers: Vec<Fill>) -> Vec<Fill> {
    use std::collections::HashMap;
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
    let mut want: HashMap<_, u32> = HashMap::new();
    for t in &takers {
        *want.entry(key(t)).or_default() += 1;
    }
    for f in all.iter_mut() {
        if let Some(n) = want.get_mut(&key(f)) {
            if *n > 0 {
                *n -= 1;
                f.taker = true;
            }
        }
    }
    all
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

fn parse_ts(v: Option<&Value>) -> Option<i64> {
    let s = v?.as_str()?.trim();
    s.parse::<jiff::Timestamp>().ok().map(|t| t.as_second())
}

/// Gamma 的事件 → 一轮; 不是 `Up / Down` 两个结果的不要
pub fn parse_event(ev: &Value) -> Option<Round> {
    let slug = ev.get("slug")?.as_str()?.to_string();
    let start_ts: i64 = slug.rsplit_once('-')?.1.parse().ok()?;
    let market = crate::markets::of_slug(&slug)?;
    let m = ev.get("markets")?.as_array()?.first()?;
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
    let fees_enabled = m.get("feesEnabled").and_then(Value::as_bool).unwrap_or(false);
    let sched = m.get("feeSchedule");
    let (fee_rate, fee_exp) = if fees_enabled {
        (
            num(sched.and_then(|s| s.get("rate"))).unwrap_or(0.0),
            num(sched.and_then(|s| s.get("exponent"))).unwrap_or(1.0),
        )
    } else {
        (0.0, 1.0)
    };
    let end_ts = parse_ts(m.get("endDate"))
        .or_else(|| parse_ts(ev.get("endDate")))
        .filter(|&t| t > start_ts)
        .unwrap_or(start_ts + market.secs);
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
        let all = vec![f("a", true), f("a", true), f("b", false)];
        let marked = mark_takers(all, vec![f("a", true)]);
        assert_eq!(marked.iter().filter(|x| x.taker).count(), 1);
        assert!(!marked[2].taker);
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
        for (price, ts) in [(-0.01, 10), (1.01, 10), (f64::NAN, 10), (0.5, 0), (0.5, -5)] {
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
        let marked = mark_takers(vec![f("0xa"), f("0xb")], vec![f("0xb")]);
        assert!(!marked[0].taker);
        assert!(marked[1].taker);
    }
}
