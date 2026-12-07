//! 网页看板: 一个小 HTTP 服务, 页面文件打在程序里; 数据接口都在 `/api/` 下面, 返回 JSON。
//!
//! 大的接口(排行榜、全部市场、对手方)按"数据指纹"缓存: 只有这个市场这段日期的数据真的变了才重算,
//! 同一个请求同时只算一次; 返回时按浏览器支持用 gzip 压缩。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::IpAddr;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::clock::Clock;
use crate::markets::{self, Market};
use crate::report;
use crate::store::{Agg, Store};
use crate::sync::{lock, Engine};

const INDEX: &str = include_str!("../web/index.html");
const LOGIN: &str = include_str!("../web/login.html");
const CSS: &str = include_str!("../web/app.css");
const JS_UTIL: &str = include_str!("../web/js/util.js");
const JS_CHARTS: &str = include_str!("../web/js/charts.js");
const JS_VIEWS: &str = include_str!("../web/js/views.js");
const JS_VERSUS: &str = include_str!("../web/js/versus.js");
const JS_APP: &str = include_str!("../web/js/app.js");

/// 缓存最多占多少内存(原文 + 贴好钱包类型的 + 压缩的)
const CACHE_BYTES: usize = 384 << 20;
/// 钱包类型有新查出来的, 最多隔多久重新贴一遍
const RETAG_SECS: i64 = 30;
/// 登录会话多久过期
const SESSION_SECS: i64 = 30 * 86_400;
/// 同一个 IP 10 分钟里最多输错几次密码
const LOGIN_TRIES: u32 = 8;

pub struct WebConfig {
    pub host: String,
    pub port: u16,
    pub password: Option<String>,
    pub watch_path: PathBuf,
    pub remarks_path: PathBuf,
    pub threads: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct WatchItem {
    pub wallet: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub added: i64,
}

/// 一份缓存好的响应
struct Body {
    json: Arc<Vec<u8>>,
    gz: Arc<Vec<u8>>,
}

struct Entry {
    /// 数据指纹: 变了就要重算
    fp: String,
    /// 贴钱包类型时的版本、时间
    kver: u64,
    tagged_at: i64,
    used: i64,
    /// 没贴钱包类型的原文(钱包类型变了从这里重新贴, 不用重算)
    plain: Arc<Vec<u8>>,
    body: Arc<Body>,
}

impl Entry {
    fn bytes(&self) -> usize {
        self.plain.len() + self.body.json.len() + self.body.gz.len()
    }
}

/// 一个市场一段日期按地址的合计(排行榜、地址页名次、观察列表、对手方、导出都用它)
pub struct BoardData {
    pub rows: Vec<Agg>,
    pub days: crate::style::DayHours,
    pub styles: crate::versus::Styles,
    /// 地址 → 在 rows 里第几个
    pub index: HashMap<String, usize>,
}

/// 按指纹记住的计算结果
struct Memo<T> {
    map: HashMap<String, (String, i64, Arc<T>)>,
    cap: usize,
}

impl<T> Memo<T> {
    fn new(cap: usize) -> Self {
        Memo { map: HashMap::new(), cap }
    }
    fn get(&mut self, key: &str, fp: &str) -> Option<Arc<T>> {
        let e = self.map.get_mut(key)?;
        if e.0 != fp {
            return None;
        }
        e.1 = Clock::now();
        Some(e.2.clone())
    }
    fn put(&mut self, key: String, fp: String, v: Arc<T>) {
        self.map.insert(key, (fp, Clock::now(), v));
        while self.map.len() > self.cap {
            let oldest = self.map.iter().min_by_key(|(_, e)| e.1).map(|(k, _)| k.clone()).unwrap();
            self.map.remove(&oldest);
        }
    }
}

struct State {
    engine: Arc<Engine>,
    password_hash: Option<[u8; 32]>,
    watch_path: PathBuf,
    remarks_path: PathBuf,
    sessions_path: PathBuf,
    files: Mutex<()>,
    cache: Mutex<HashMap<String, Entry>>,
    /// 同一个 key 同时只算一次
    gates: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    boards: Mutex<Memo<BoardData>>,
    overalls: Mutex<Memo<Vec<(String, Agg)>>>,
    /// 全部昵称: (版本, 读的时间, 内容)
    names: Mutex<Option<(u64, i64, Arc<HashMap<String, String>>)>>,
    /// 登录会话: sha256(令牌) → 过期时间
    sessions: Mutex<HashMap<String, i64>>,
    /// 输错密码: IP → (次数, 第一次的时间)
    login_fails: Mutex<HashMap<IpAddr, (u32, i64)>>,
    /// Polymarket 上没有的轮次 → 问的时间(10 分钟内不再问)
    no_round: Mutex<HashMap<String, i64>>,
    /// 只接受这些 Host(防 DNS 重绑定); None = 不限
    allowed_hosts: Option<Vec<String>>,
}

fn sha(text: &str) -> [u8; 32] {
    let d = Sha256::digest(text.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&d);
    out
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// 随机令牌(读系统的随机数; 读不了就用时间、地址等混一下)
fn random_token() -> String {
    let mut buf = [0u8; 32];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut buf)).is_err() {
        use std::hash::{BuildHasher, Hasher};
        let mut seed = String::new();
        for i in 0..4 {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
            h.write_usize(i);
            seed.push_str(&h.finish().to_string());
        }
        buf = sha(&seed);
    }
    hex::encode(buf)
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

pub fn serve(engine: Arc<Engine>, cfg: WebConfig) -> Result<(), String> {
    let addr = format!("{}:{}", cfg.host, cfg.port);
    let server = Server::http(&addr).map_err(|e| format!("在 {addr} 上启动不了网页服务: {e}"))?;
    // 只在本机开放时检查 Host(防别的网站用 DNS 重绑定读本机看板); POLY_ALLOWED_HOSTS 可以再加, 设成 * 不查
    let extra = std::env::var("POLY_ALLOWED_HOSTS").unwrap_or_default();
    let allowed_hosts = if extra.trim() == "*" {
        None
    } else {
        let mut list: Vec<String> = extra.split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect();
        if is_loopback(&cfg.host) {
            list.extend(["127.0.0.1", "localhost", "[::1]"].map(String::from));
            Some(list)
        } else if list.is_empty() {
            None
        } else {
            Some(list)
        }
    };
    let sessions_path = cfg.watch_path.with_file_name("sessions.json");
    let now = Clock::now();
    let sessions: HashMap<String, i64> = if cfg.password.is_some() {
        load_json::<HashMap<String, i64>>(&sessions_path).into_iter().filter(|(_, exp)| *exp > now).collect()
    } else {
        HashMap::new()
    };
    let state = Arc::new(State {
        engine,
        password_hash: cfg.password.as_ref().map(|p| sha(p)),
        watch_path: cfg.watch_path,
        remarks_path: cfg.remarks_path,
        sessions_path,
        files: Mutex::new(()),
        cache: Mutex::new(HashMap::new()),
        gates: Mutex::new(HashMap::new()),
        boards: Mutex::new(Memo::new(24)),
        overalls: Mutex::new(Memo::new(8)),
        names: Mutex::new(None),
        sessions: Mutex::new(sessions),
        login_fails: Mutex::new(HashMap::new()),
        no_round: Mutex::new(HashMap::new()),
        allowed_hosts,
    });
    let shown = if cfg.host == "0.0.0.0" { "127.0.0.1".to_string() } else { cfg.host.clone() };
    eprintln!("看板已启动: http://{shown}:{}/  (Ctrl+C 退出)", cfg.port);
    let server = Arc::new(server);
    let mut handles = Vec::new();
    for _ in 0..cfg.threads.max(2) {
        let server = server.clone();
        let state = state.clone();
        handles.push(std::thread::spawn(move || loop {
            match server.recv() {
                // 处理一个请求出了意外(panic)只断这一个连接, 线程接着干活
                Ok(req) => {
                    if let Err(p) = catch_unwind(AssertUnwindSafe(|| handle(&state, req))) {
                        eprintln!("[看板] 处理请求时出了意外(已恢复): {}", crate::sync::panic_text(&*p));
                    }
                }
                Err(_) => return,
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    Ok(())
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).unwrap()
}

fn header_value(req: &Request, name: &'static str) -> Option<String> {
    req.headers().iter().find(|h| h.field.equiv(name)).map(|h| h.value.as_str().to_string())
}

fn accepts_gzip(req: &Request) -> bool {
    header_value(req, "Accept-Encoding").map(|v| v.split(',').any(|p| p.trim().starts_with("gzip"))).unwrap_or(false)
}

fn gzip(data: &[u8], level: u32) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::with_capacity(data.len() / 4 + 64), flate2::Compression::new(level));
    let _ = e.write_all(data);
    e.finish().unwrap_or_default()
}

/// 共享的字节(响应体不用再复制一份)
struct Shared(Arc<Vec<u8>>);
impl AsRef<[u8]> for Shared {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

fn base_headers(ctype: &str, extra: &[(&str, String)]) -> Vec<Header> {
    let mut hs = vec![header("Content-Type", ctype), header("X-Content-Type-Options", "nosniff"), header("Referrer-Policy", "same-origin")];
    for (k, v) in extra {
        hs.push(header(k, v));
    }
    hs
}

fn respond(req: Request, status: u16, ctype: &str, body: impl Into<Vec<u8>>, extra: &[(&str, String)]) {
    let mut resp = Response::from_data(body.into()).with_status_code(status);
    for h in base_headers(ctype, extra) {
        resp.add_header(h);
    }
    let _ = req.respond(resp);
}

/// 发字节: 浏览器收 gzip 就发压缩好的
fn send_bytes(req: Request, status: u16, ctype: &str, raw: Arc<Vec<u8>>, gz: Option<Arc<Vec<u8>>>, extra: &[(&str, String)]) {
    let (data, zipped) = match gz {
        Some(g) if accepts_gzip(&req) => (g, true),
        _ => (raw, false),
    };
    let mut hs = base_headers(ctype, extra);
    hs.push(header("Vary", "Accept-Encoding"));
    if zipped {
        hs.push(header("Content-Encoding", "gzip"));
    }
    let len = data.len();
    let resp = Response::new(tiny_http::StatusCode(status), hs, std::io::Cursor::new(Shared(data)), Some(len), None);
    let _ = req.respond(resp);
}

fn json_resp(req: Request, status: u16, v: &Value) {
    let raw = serde_json::to_vec(v).unwrap_or_default();
    // 大的现压(快档); 小的不值得
    let gz = if raw.len() > 8 * 1024 && accepts_gzip(&req) { Some(Arc::new(gzip(&raw, 1))) } else { None };
    send_bytes(req, status, "application/json; charset=utf-8", Arc::new(raw), gz, &[("Cache-Control", "no-store".into())]);
}

fn err(req: Request, status: u16, msg: &str) {
    json_resp(req, status, &json!({"error": msg}));
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in q.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(decode(k), decode(v));
    }
    out
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                if let Ok(b) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
                out.push(b'%');
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn cookie(req: &Request, name: &str) -> Option<String> {
    for h in req.headers() {
        if h.field.equiv("Cookie") {
            for part in h.value.as_str().split(';') {
                if let Some((k, v)) = part.trim().split_once('=') {
                    if k == name {
                        return Some(v.to_string());
                    }
                }
            }
        }
    }
    None
}

fn read_body(req: &mut Request) -> String {
    let mut s = String::new();
    let _ = req.as_reader().take(1 << 20).read_to_string(&mut s);
    s
}

/// Host 头去掉端口, 小写
fn host_name(h: &str) -> String {
    let h = h.trim().to_ascii_lowercase();
    if h.starts_with('[') {
        return h.split(']').next().map(|x| format!("{x}]")).unwrap_or(h);
    }
    h.rsplit_once(':').map(|(a, _)| a.to_string()).unwrap_or(h)
}

/// 从别的网站发过来的写请求不收: 有 Origin 头的必须和 Host 一样
fn same_origin(req: &Request) -> bool {
    let Some(origin) = header_value(req, "Origin") else { return true };
    let host = header_value(req, "Host").unwrap_or_default().to_ascii_lowercase();
    let o = origin.trim().to_ascii_lowercase();
    let o = o.split_once("://").map(|(_, rest)| rest.to_string()).unwrap_or(o);
    !host.is_empty() && o == host
}

fn https(req: &Request) -> bool {
    header_value(req, "X-Forwarded-Proto").map(|v| v.trim().eq_ignore_ascii_case("https")).unwrap_or(false)
}

fn save_sessions(state: &State, map: &HashMap<String, i64>) {
    let _g = lock(&state.files);
    if let Err(e) = save_json(&state.sessions_path, map) {
        eprintln!("[看板] {e}");
    }
}

fn logged_in(state: &State, req: &Request) -> bool {
    let Some(token) = cookie(req, "poly_session") else { return false };
    let key = hex::encode(sha(&token));
    let now = Clock::now();
    lock(&state.sessions).get(&key).map(|exp| *exp > now).unwrap_or(false)
}

fn handle(state: &Arc<State>, mut req: Request) {
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((url.as_str(), ""));
    let path = path.to_string();
    let q = parse_query(query);
    let method = req.method().clone();

    if path == "/healthz" {
        respond(req, 200, "text/plain", "ok", &[]);
        return;
    }
    // 只认识的 Host(防 DNS 重绑定)
    if let Some(list) = &state.allowed_hosts {
        let host = header_value(&req, "Host").map(|h| host_name(&h)).unwrap_or_default();
        if !list.iter().any(|a| *a == host) {
            respond(req, 403, "text/plain; charset=utf-8", format!("不认识的 Host: {host}(要从别的域名访问, 设环境变量 POLY_ALLOWED_HOSTS)"), &[]);
            return;
        }
    }
    // 写请求: 不收别的网站发来的
    if method == Method::Post && !same_origin(&req) {
        respond(req, 403, "text/plain; charset=utf-8", "不接受从别的网站发来的请求", &[]);
        return;
    }

    // 登录
    if path == "/login" {
        if method == Method::Post {
            let ip = req.remote_addr().map(|a| a.ip());
            let now = Clock::now();
            if let Some(ip) = ip {
                let mut f = lock(&state.login_fails);
                f.retain(|_, (_, at)| now - *at < 600);
                if f.get(&ip).map(|(n, _)| *n >= LOGIN_TRIES).unwrap_or(false) {
                    drop(f);
                    respond(req, 429, "text/plain; charset=utf-8", "密码输错太多次了, 10 分钟后再试", &[]);
                    return;
                }
            }
            let body = read_body(&mut req);
            let form = parse_query(&body);
            let given = form.get("password").cloned().unwrap_or_default();
            let ok = match &state.password_hash {
                Some(h) => ct_eq(&sha(&given), h),
                None => true,
            };
            if ok {
                let token = random_token();
                let snapshot = {
                    let mut s = lock(&state.sessions);
                    s.retain(|_, exp| *exp > now);
                    s.insert(hex::encode(sha(&token)), now + SESSION_SECS);
                    s.clone()
                };
                save_sessions(state, &snapshot);
                let secure = if https(&req) { "; Secure" } else { "" };
                respond(req, 303, "text/plain", "", &[
                    ("Location", "/".into()),
                    ("Set-Cookie", format!("poly_session={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={SESSION_SECS}{secure}")),
                ]);
            } else {
                // 不在这里 sleep(会占住处理线程), 靠按 IP 计数限次
                if let Some(ip) = ip {
                    let mut f = lock(&state.login_fails);
                    let e = f.entry(ip).or_insert((0, now));
                    e.0 += 1;
                }
                respond(req, 303, "text/plain", "", &[("Location", "/login?bad=1".into())]);
            }
            return;
        }
        respond(req, 200, "text/html; charset=utf-8", LOGIN, &[]);
        return;
    }
    if path == "/logout" {
        if let Some(token) = cookie(&req, "poly_session") {
            let snapshot = {
                let mut s = lock(&state.sessions);
                s.remove(&hex::encode(sha(&token)));
                s.clone()
            };
            save_sessions(state, &snapshot);
        }
        respond(req, 303, "text/plain", "", &[
            ("Location", "/login".into()),
            ("Set-Cookie", "poly_session=; Path=/; HttpOnly; Max-Age=0".into()),
        ]);
        return;
    }
    if state.password_hash.is_some() && !logged_in(state, &req) {
        if path.starts_with("/api/") {
            err(req, 401, "需要登录");
        } else {
            respond(req, 303, "text/plain", "", &[("Location", "/login".into())]);
        }
        return;
    }
    let asset = |req: Request, ctype: &str, body: &'static str| {
        let raw = body.as_bytes();
        let gz = if accepts_gzip(&req) { Some(Arc::new(gzip(raw, 6))) } else { None };
        send_bytes(req, 200, ctype, Arc::new(raw.to_vec()), gz, &[("Cache-Control", "no-cache".into())]);
    };
    match path.as_str() {
        "/" | "/index.html" => return asset(req, "text/html; charset=utf-8", INDEX),
        "/app.css" => return asset(req, "text/css; charset=utf-8", CSS),
        "/js/util.js" => return asset(req, "text/javascript; charset=utf-8", JS_UTIL),
        "/js/charts.js" => return asset(req, "text/javascript; charset=utf-8", JS_CHARTS),
        "/js/views.js" => return asset(req, "text/javascript; charset=utf-8", JS_VIEWS),
        "/js/versus.js" => return asset(req, "text/javascript; charset=utf-8", JS_VERSUS),
        "/js/app.js" => return asset(req, "text/javascript; charset=utf-8", JS_APP),
        _ => {}
    }
    if !path.starts_with("/api/") {
        return respond(req, 404, "text/plain; charset=utf-8", "没有这个页面", &[]);
    }
    // 写接口只收 JSON(普通网页表单发不了 JSON, 跨站伪造请求就发不进来)
    if method == Method::Post {
        let ctype = header_value(&req, "Content-Type").unwrap_or_default().to_ascii_lowercase();
        if !ctype.trim_start().starts_with("application/json") {
            return err(req, 415, "要用 JSON 发(Content-Type: application/json)");
        }
    }
    let result = api(state, &mut req, &method, &path, &q);
    match result {
        Ok(Reply::Json(v)) => json_resp(req, 200, &v),
        Ok(Reply::Cached(b)) => send_bytes(req, 200, "application/json; charset=utf-8", b.json.clone(), Some(b.gz.clone()), &[("Cache-Control", "no-store".into())]),
        Ok(Reply::Csv(name, body)) => respond(req, 200, "text/csv; charset=utf-8", body, &[
            ("Content-Disposition", format!("attachment; filename=\"{name}\"")),
        ]),
        Err((code, msg)) => err(req, code, &msg),
    }
}

enum Reply {
    Json(Value),
    Cached(Arc<Body>),
    Csv(String, String),
}

type ApiResult = Result<Reply, (u16, String)>;

fn bad(msg: impl Into<String>) -> (u16, String) {
    (400, msg.into())
}
fn ise(msg: impl Into<String>) -> (u16, String) {
    (500, msg.into())
}
fn dbe(e: rusqlite::Error) -> (u16, String) {
    ise(format!("读缓存出错: {e}"))
}

fn market_of(state: &State, q: &HashMap<String, String>) -> Result<&'static Market, (u16, String)> {
    let key = q.get("market").map(String::as_str).unwrap_or("");
    if key.is_empty() {
        return Ok(state.engine.markets[0]);
    }
    state
        .engine
        .markets
        .iter()
        .copied()
        .find(|m| m.key == key)
        .ok_or_else(|| bad(format!("看板没管这个市场: {key}")))
}

/// end + days → [d1, d2]
fn span(state: &State, q: &HashMap<String, String>) -> Result<(String, String), (u16, String)> {
    let today = state.engine.clock.today();
    let end = q.get("end").filter(|s| !s.is_empty()).cloned().unwrap_or_else(|| today.clone());
    if !Clock::valid_day(&end) {
        return Err(bad(format!("日期写得不对: {end}")));
    }
    let end = if end > today { today } else { end };
    let days: u32 = q.get("days").and_then(|s| s.parse().ok()).unwrap_or(1).clamp(1, 60);
    let first = Clock::first_day(&end, days).ok_or_else(|| bad("日期写得不对"))?;
    Ok((first, end))
}

fn store(state: &State) -> Result<crate::sync::Pooled<'_>, (u16, String)> {
    state.engine.open_store().map_err(ise)
}

/// 同一个 key 的计算排队(别同时算好几遍同一个大查询)
fn gate(state: &State, key: &str) -> Arc<Mutex<()>> {
    let mut g = lock(&state.gates);
    if g.len() > 256 {
        g.retain(|_, m| Arc::strong_count(m) > 1);
    }
    g.entry(key.to_string()).or_default().clone()
}

/// 贴上钱包类型, 序列化、压缩
fn finish(state: &State, mut v: Value) -> (u64, Arc<Body>) {
    let kver = state.engine.kinds_ver.load(Ordering::Relaxed);
    tag_kinds(&mut v, &state.engine.wallet_kinds());
    let json = serde_json::to_vec(&v).unwrap_or_default();
    let gz = gzip(&json, 6);
    (kver, Arc::new(Body { json: Arc::new(json), gz: Arc::new(gz) }))
}

fn cache_hit(state: &State, key: &str, fp: &str) -> Option<Arc<Body>> {
    let now = Clock::now();
    let kver = state.engine.kinds_ver.load(Ordering::Relaxed);
    let plain = {
        let mut c = lock(&state.cache);
        let e = c.get_mut(key)?;
        if e.fp != fp {
            return None;
        }
        e.used = now;
        if e.kver == kver || now - e.tagged_at < RETAG_SECS {
            return Some(e.body.clone());
        }
        // 钱包类型有新的: 这一个线程去重新贴, 别的先用旧的
        e.tagged_at = now;
        e.plain.clone()
    };
    let v: Value = serde_json::from_slice(&plain).ok()?;
    let (kv, body) = finish(state, v);
    let mut c = lock(&state.cache);
    if let Some(e) = c.get_mut(key) {
        if e.fp == fp {
            e.kver = kv;
            e.body = body.clone();
        }
    }
    Some(body)
}

/// 大接口的缓存: fp(数据指纹)没变就直接用上次的结果; 同一个 key 同时只算一次; 钱包类型返回前再贴
fn cached(state: &State, key: String, fp: String, compute: impl FnOnce() -> Result<Value, (u16, String)>) -> ApiResult {
    if let Some(b) = cache_hit(state, &key, &fp) {
        return Ok(Reply::Cached(b));
    }
    let g = gate(state, &key);
    let _g = lock(&g);
    if let Some(b) = cache_hit(state, &key, &fp) {
        return Ok(Reply::Cached(b));
    }
    let v = compute()?;
    let plain = Arc::new(serde_json::to_vec(&v).unwrap_or_default());
    let (kver, body) = finish(state, v);
    let now = Clock::now();
    let mut c = lock(&state.cache);
    c.insert(key, Entry { fp, kver, tagged_at: now, used: now, plain, body: body.clone() });
    // 超了按最久没用的丢
    let mut total: usize = c.values().map(Entry::bytes).sum();
    while total > CACHE_BYTES && c.len() > 1 {
        let Some(oldest) = c.iter().min_by_key(|(_, e)| e.used).map(|(k, _)| k.clone()) else { break };
        if let Some(e) = c.remove(&oldest) {
            total -= e.bytes();
        }
    }
    Ok(Reply::Cached(body))
}

/// 全部昵称(改了才重读, 最多 30 秒一次)
fn all_names(state: &State, st: &Store) -> Result<Arc<HashMap<String, String>>, (u16, String)> {
    let ver = state.engine.names_ver.load(Ordering::Relaxed);
    let now = Clock::now();
    if let Some((v, at, m)) = lock(&state.names).as_ref() {
        if *v == ver || now - at < 30 {
            return Ok(m.clone());
        }
    }
    let m = Arc::new(st.all_names().map_err(dbe)?);
    *lock(&state.names) = Some((ver, now, m.clone()));
    Ok(m)
}

/// 一个市场一段日期的合计(数据没变就复用)
fn board_data(state: &State, st: &Store, m: &Market, d1: &str, d2: &str, stamp: &str) -> Result<Arc<BoardData>, (u16, String)> {
    let key = format!("{}|{d1}|{d2}", m.key);
    if let Some(b) = lock(&state.boards).get(&key, stamp) {
        return Ok(b);
    }
    let g = gate(state, &format!("board-data|{key}"));
    let _g = lock(&g);
    if let Some(b) = lock(&state.boards).get(&key, stamp) {
        return Ok(b);
    }
    let rows = st.board(m.key, d1, d2).map_err(dbe)?;
    let days = st.day_hours(m.key, d1, d2).map_err(dbe)?;
    let styles = crate::style::of_board(&rows, &days);
    let index = rows.iter().enumerate().map(|(i, a)| (a.wallet.clone(), i)).collect();
    let b = Arc::new(BoardData { rows, days, styles, index });
    lock(&state.boards).put(key, stamp.to_string(), b.clone());
    Ok(b)
}

/// 全部市场每个 (市场, 地址) 的合计(数据没变就复用)
fn overall_rows(state: &State, st: &Store, d1: &str, d2: &str, stamp: &str) -> Result<Arc<Vec<(String, Agg)>>, (u16, String)> {
    let key = format!("{d1}|{d2}");
    if let Some(b) = lock(&state.overalls).get(&key, stamp) {
        return Ok(b);
    }
    let g = gate(state, &format!("overall-rows|{key}"));
    let _g = lock(&g);
    if let Some(b) = lock(&state.overalls).get(&key, stamp) {
        return Ok(b);
    }
    let rows = Arc::new(st.overall(d1, d2).map_err(dbe)?);
    lock(&state.overalls).put(key, stamp.to_string(), rows.clone());
    Ok(rows)
}

fn load_json<T: for<'de> Deserialize<'de> + Default>(path: &PathBuf) -> T {
    std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn save_json<T: Serialize>(path: &PathBuf, v: &T) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(dir);
        }
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(v).unwrap()).map_err(|e| format!("写不了 {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("写不了 {}: {e}", path.display()))
}

fn remarks(state: &State) -> HashMap<String, String> {
    load_json(&state.remarks_path)
}
fn watchlist(state: &State) -> Vec<WatchItem> {
    load_json(&state.watch_path)
}

/// 给 JSON 里每个带 "wallet" 的对象加上钱包类型 "wk"(查过的才有; 见 chain.rs)
fn tag_kinds(v: &mut Value, kinds: &HashMap<String, String>) {
    match v {
        Value::Object(o) => {
            let k = o.get("wallet").and_then(Value::as_str).and_then(|w| kinds.get(w)).cloned();
            if let Some(k) = k {
                o.insert("wk".into(), Value::String(k));
            }
            for (_, x) in o.iter_mut() {
                tag_kinds(x, kinds);
            }
        }
        Value::Array(a) => {
            for x in a {
                tag_kinds(x, kinds);
            }
        }
        _ => {}
    }
}

pub fn is_address(s: &str) -> bool {
    s.len() == 42 && s.starts_with("0x") && s[2..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// 地址、备注名、昵称 → 地址
fn resolve_wallet(state: &State, store: &Store, text: &str) -> Option<String> {
    let t = text.trim();
    if is_address(t) {
        return Some(t.to_ascii_lowercase());
    }
    if t.is_empty() {
        return None;
    }
    let lower = t.to_lowercase();
    if let Some((w, _)) = remarks(state).into_iter().find(|(_, n)| n.to_lowercase() == lower) {
        return Some(w);
    }
    store.wallet_by_name(t).ok().flatten()
}

fn progress(st: &Store, m: &Market, d1: &str, d2: &str) -> Result<Value, (u16, String)> {
    report::progress(st, m, d1, d2, Clock::now()).map_err(ise)
}

fn stamp_of(p: &Value) -> String {
    p["stamp"].as_str().unwrap_or("").to_string()
}

fn api(state: &Arc<State>, req: &mut Request, method: &Method, path: &str, q: &HashMap<String, String>) -> ApiResult {
    let engine = &state.engine;
    match (method, path) {
        (Method::Get, "/api/meta") => Ok(Reply::Json(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "tz": engine.clock.name,
            "today": engine.clock.today(),
            "now": Clock::now(),
            "markets": engine.markets.iter().map(|m| json!({"key": m.key, "label": m.label, "asset": m.asset, "secs": m.secs, "group": m.group, "per_day": m.per_day()})).collect::<Vec<_>>(),
            "auth": state.password_hash.is_some(),
            "styles": crate::style::kinds_json(),
        }))),
        (Method::Get, "/api/status") => {
            let m = market_of(state, q)?;
            let (d1, d2) = span(state, q)?;
            let st = store(state)?;
            let p = progress(&st, m, &d1, &d2)?;
            let all = report::stamp_all(&st, &d1, &d2).map_err(ise)?;
            Ok(Reply::Json(json!({"engine": engine.status(), "progress": p, "stamp_all": all, "data_version": engine.version.load(Ordering::Relaxed)})))
        }
        (Method::Get, "/api/board") => {
            let m = market_of(state, q)?;
            let (d1, d2) = span(state, q)?;
            engine.want(&d1, &d2);
            let st = store(state)?;
            // 指纹用整个进度(含"已收盘"数): 这个市场这几天的数据变了才重算
            let p = progress(&st, m, &d1, &d2)?;
            let fp = p.to_string();
            cached(state, format!("board|{}|{d1}|{d2}", m.key), fp, || {
                let bd = board_data(state, &st, m, &d1, &d2, &stamp_of(&p))?;
                let names = all_names(state, &st)?;
                let mut v = report::board_json(m, &d1, &d2, &bd.rows, &bd.styles, &names);
                v["progress"] = p.clone();
                Ok(v)
            })
        }
        (Method::Get, "/api/overall") => {
            let (d1, d2) = span(state, q)?;
            engine.want(&d1, &d2);
            let st = store(state)?;
            let address = match q.get("address").filter(|s| !s.trim().is_empty()) {
                Some(a) => Some(resolve_wallet(state, &st, a).ok_or_else(|| bad(format!("找不到这个地址或名字: {a}")))?),
                None => None,
            };
            let stamp = report::stamp_all(&st, &d1, &d2).map_err(ise)?;
            let key = format!("overall|{d1}|{d2}|{}", address.clone().unwrap_or_default());
            cached(state, key, stamp.clone(), || {
                let rows = overall_rows(state, &st, &d1, &d2, &stamp)?;
                let names = all_names(state, &st)?;
                let mut v = report::overall(&st, &engine.markets, &d1, &d2, address.as_deref(), &rows, &names).map_err(ise)?;
                v["stamp_all"] = json!(stamp);
                Ok(v)
            })
        }
        (Method::Get, "/api/address") => {
            let m = market_of(state, q)?;
            let (d1, d2) = span(state, q)?;
            engine.want(&d1, &d2);
            let st = store(state)?;
            let text = q.get("wallet").cloned().unwrap_or_default();
            let wallet = resolve_wallet(state, &st, &text).ok_or_else(|| bad(format!("找不到这个地址或名字: {text}")))?;
            let mut v = report::address(&st, &engine.clock, &wallet, m, &d1, &d2).map_err(ise)?;
            let p = progress(&st, m, &d1, &d2)?;
            // 在这个市场所选日期里排第几(和排行榜用同一份合计)
            let bd = board_data(state, &st, m, &d1, &d2, &stamp_of(&p))?;
            if let Some(&i) = bd.index.get(&wallet) {
                v["rank"] = json!(i + 1);
                // 交易类型: 和排行榜的"类型"列同一套数
                let mt = crate::style::metrics(&bd.rows[i], &bd.days);
                v["style"] = crate::style::detail(&mt, &crate::style::classify(&mt));
            }
            v["of"] = json!(bd.rows.len());
            v["remark"] = json!(remarks(state).get(&wallet).cloned().unwrap_or_default());
            v["watched"] = json!(watchlist(state).iter().any(|w| w.wallet == wallet));
            v["progress"] = p;
            // 钱包类型: 没查过的现查(只有这一个地址; 超时短)
            let kinds = engine.kinds_now(&[wallet.as_str()]);
            v["wallet_kind"] = json!(kinds.get(&wallet));
            v["rpc"] = json!(engine.rpc.is_some());
            Ok(Reply::Json(v))
        }
        (Method::Get, "/api/rounds") => {
            let m = market_of(state, q)?;
            let day = q.get("day").cloned().unwrap_or_else(|| engine.clock.today());
            if !Clock::valid_day(&day) {
                return Err(bad("日期写得不对"));
            }
            engine.want(&day, &day);
            let st = store(state)?;
            let mut v = report::rounds_day(&st, m, &day).map_err(ise)?;
            v["progress"] = progress(&st, m, &day, &day)?;
            Ok(Reply::Json(v))
        }
        (Method::Get, "/api/round") => {
            let slug = q.get("slug").cloned().unwrap_or_default();
            let mk = markets::of_slug(&slug).ok_or_else(|| bad("轮次链接写得不对"))?;
            if !engine.markets.iter().any(|m| m.key == mk.key) {
                return Err(bad(format!("看板没管这个市场: {}", mk.key)));
            }
            // 还没开始的轮次不查(slug 最后一段是开盘时间)
            let start: i64 = slug.rsplit_once('-').and_then(|(_, t)| t.parse().ok()).unwrap_or(0);
            if start > Clock::now() + 86_400 * 3 {
                return Err(bad("这一轮还早"));
            }
            let st = store(state)?;
            let row = match st.round(&slug).map_err(dbe)? {
                Some(r) => r,
                None => {
                    let now = Clock::now();
                    {
                        let mut miss = lock(&state.no_round);
                        miss.retain(|_, at| now - *at < 600);
                        if miss.contains_key(&slug) {
                            return Err((404, "Polymarket 上没有这一轮".to_string()));
                        }
                    }
                    // 缓存里没有: 问一下 Gamma
                    let found = engine.client.round_by_slug(&slug).map_err(|e| ise(e.to_string()))?;
                    let Some(r) = found else {
                        let mut miss = lock(&state.no_round);
                        if miss.len() < 1000 {
                            miss.insert(slug.clone(), now);
                        }
                        return Err((404, "Polymarket 上没有这一轮".to_string()));
                    };
                    st.upsert_rounds(mk.key, &[r], &engine.clock).map_err(dbe)?;
                    st.round(&slug).map_err(dbe)?.ok_or_else(|| ise("存不进缓存"))?
                }
            };
            // 统计过的轮次用存下来的逐笔成交; 还没统计的(正在进行、刚收盘)现拉
            let saved = if row.fetched { st.tape(&row.slug).map_err(dbe)? } else { None };
            let fills = match saved.as_deref().and_then(|b| crate::tape::decode(b, row.start_ts)) {
                Some(t) => Arc::new(t.to_fills(&row.slug, &row.condition_id)),
                None => engine.round_fills(&row.condition_id, row.pay().is_some()).map_err(ise)?,
            };
            let mut v = report::round_detail(&st, &row, &fills).map_err(ise)?;
            v["remarks"] = json!(remarks(state));
            // 参与的地址里没查过钱包类型的现查一批(成交额大的在前面)
            let ws: Vec<String> = v["participants"].as_array().map(|a| a.iter().filter_map(|p| p["wallet"].as_str().map(String::from)).collect()).unwrap_or_default();
            let ws: Vec<&str> = ws.iter().map(String::as_str).collect();
            tag_kinds(&mut v, &engine.kinds_now(&ws));
            Ok(Reply::Json(v))
        }
        (Method::Get, "/api/versus") => {
            let st = store(state)?;
            let text = q.get("wallet").cloned().unwrap_or_default();
            let wallet = resolve_wallet(state, &st, &text).ok_or_else(|| bad(format!("找不到这个地址或名字: {text}")))?;
            let slug = q.get("slug").cloned().filter(|s| !s.is_empty());
            let lite = q.get("lite").map(|s| s == "1").unwrap_or(false);
            let (m, d1, d2, round) = match &slug {
                Some(slug) => {
                    let row = st.round(slug).map_err(dbe)?.ok_or_else(|| (404, "缓存里没有这一轮".to_string()))?;
                    let m = markets::find(&row.market).ok_or_else(|| bad("不认识这个市场"))?;
                    (m, row.day.clone(), row.day.clone(), Some(row))
                }
                None => {
                    let m = market_of(state, q)?;
                    let (d1, d2) = span(state, q)?;
                    (m, d1, d2, None)
                }
            };
            engine.want(&d1, &d2);
            let p = progress(&st, m, &d1, &d2)?;
            let key = format!("versus|{wallet}|{}|{d1}|{d2}|{}|{lite}", m.key, slug.clone().unwrap_or_default());
            cached(state, key, p.to_string(), || {
                let rounds: Vec<_> = st
                    .wallet_rounds(&wallet, &d1, &d2)
                    .map_err(dbe)?
                    .into_iter()
                    .filter(|(r, _, _)| r.market == m.key && slug.as_ref().map(|s| *s == r.slug).unwrap_or(true))
                    .collect();
                let bd = board_data(state, &st, m, &d1, &d2, &stamp_of(&p))?;
                let mut v = crate::versus::analyze(&st, &wallet, &rounds, &bd.rows, &bd.styles, if lite { 0 } else { 3000 }).map_err(ise)?;
                v["market"] = json!(m.key);
                v["from"] = json!(d1);
                v["to"] = json!(d2);
                v["round"] = round.as_ref().map(crate::versus::round_head).unwrap_or(Value::Null);
                v["progress"] = p.clone();
                if v["missing"].as_u64().unwrap_or(0) > 0 {
                    engine.poke();
                }
                Ok(v)
            })
        }
        (Method::Get, "/api/watch") => {
            let (d1, d2) = span(state, q)?;
            let all_markets = q.get("market").map(|s| s == "all").unwrap_or(false);
            engine.want(&d1, &d2);
            let st = store(state)?;
            let list = watchlist(state);
            let rem = remarks(state);
            let wallets: Vec<&str> = list.iter().map(|w| w.wallet.as_str()).collect();
            let names = st.names(&wallets).map_err(dbe)?;
            let kinds = engine.kinds_now(&wallets);
            if all_markets {
                // 全部市场: 每个地址各市场合计, 再列出盈亏最大的几个市场
                let per = st.wallets_by_market(&wallets, &d1, &d2).map_err(dbe)?;
                let mut by_wallet: HashMap<&str, Vec<&(String, Agg)>> = HashMap::new();
                for x in &per {
                    by_wallet.entry(x.1.wallet.as_str()).or_default().push(x);
                }
                let rows: Vec<Value> = list
                    .iter()
                    .map(|w| {
                        let mut mine: Vec<&(String, Agg)> = by_wallet.remove(w.wallet.as_str()).unwrap_or_default();
                        mine.sort_by(|a, b| b.1.pnl.abs().partial_cmp(&a.1.pnl.abs()).unwrap_or(std::cmp::Ordering::Equal));
                        let mut v = json!({
                            "wallet": w.wallet, "note": w.note, "added": w.added,
                            "remark": rem.get(&w.wallet).cloned().unwrap_or_default(),
                            "name": names.get(&w.wallet).cloned().unwrap_or_default(),
                        });
                        if let Some(last) = mine.iter().max_by_key(|(_, a)| a.last_ts) {
                            v["pnl"] = json!(report::r4(mine.iter().map(|(_, a)| a.pnl).sum::<f64>()));
                            v["volume"] = json!(report::r4(mine.iter().map(|(_, a)| a.volume).sum::<f64>()));
                            v["rounds"] = json!(mine.iter().map(|(_, a)| a.rounds).sum::<i64>());
                            v["wins"] = json!(mine.iter().map(|(_, a)| a.wins).sum::<i64>());
                            v["last_ts"] = json!(last.1.last_ts);
                            v["last_market"] = json!(last.0);
                            v["markets"] = json!(mine.iter().map(|(m, a)| json!([m, report::r4(a.pnl), report::r4(a.volume), a.rounds])).collect::<Vec<_>>());
                        }
                        v
                    })
                    .collect();
                let stamp = report::stamp_all(&st, &d1, &d2).map_err(ise)?;
                let mut v = json!({"rows": rows, "market": "all", "from": d1, "to": d2, "stamp_all": stamp});
                tag_kinds(&mut v, &kinds);
                return Ok(Reply::Json(v));
            }
            let m = market_of(state, q)?;
            let p = progress(&st, m, &d1, &d2)?;
            let bd = board_data(state, &st, m, &d1, &d2, &stamp_of(&p))?;
            let rows: Vec<Value> = list
                .iter()
                .map(|w| {
                    let pos = bd.index.get(&w.wallet).copied();
                    let a = pos.map(|i| &bd.rows[i]);
                    json!({
                        "wallet": w.wallet, "note": w.note, "added": w.added,
                        "remark": rem.get(&w.wallet).cloned().unwrap_or_default(),
                        "name": names.get(&w.wallet).cloned().unwrap_or_default(),
                        "rank": pos.map(|i| i + 1),
                        "pnl": a.map(|a| report::r4(a.pnl)), "volume": a.map(|a| report::r4(a.volume)),
                        "rounds": a.map(|a| a.rounds), "wins": a.map(|a| a.wins), "last_ts": a.map(|a| a.last_ts),
                    })
                })
                .collect();
            let mut v = json!({"rows": rows, "market": m.key, "from": d1, "to": d2, "of": bd.rows.len(), "progress": p});
            tag_kinds(&mut v, &kinds);
            Ok(Reply::Json(v))
        }
        (Method::Post, "/api/watch") => {
            let body: Value = serde_json::from_str(&read_body(req)).map_err(|_| bad("要 JSON"))?;
            let st = store(state)?;
            let text = body.get("wallet").and_then(Value::as_str).unwrap_or("");
            let wallet = resolve_wallet(state, &st, text).ok_or_else(|| bad("地址写得不对(0x 开头 42 位)"))?;
            let note = body.get("note").and_then(Value::as_str).unwrap_or("").chars().take(200).collect::<String>();
            let remove = body.get("remove").and_then(Value::as_bool).unwrap_or(false);
            let _g = lock(&state.files);
            let mut list = watchlist(state);
            if remove {
                list.retain(|w| w.wallet != wallet);
            } else if let Some(w) = list.iter_mut().find(|w| w.wallet == wallet) {
                if body.get("note").is_some() {
                    w.note = note;
                }
            } else {
                list.push(WatchItem { wallet: wallet.clone(), note, added: Clock::now() });
            }
            save_json(&state.watch_path, &list).map_err(ise)?;
            Ok(Reply::Json(json!({"ok": true, "wallet": wallet, "count": list.len()})))
        }
        (Method::Get, "/api/remarks") => Ok(Reply::Json(json!(remarks(state)))),
        (Method::Post, "/api/remark") => {
            let body: Value = serde_json::from_str(&read_body(req)).map_err(|_| bad("要 JSON"))?;
            let wallet = body.get("wallet").and_then(Value::as_str).unwrap_or("").trim().to_ascii_lowercase();
            if !is_address(&wallet) {
                return Err(bad("地址写得不对(0x 开头 42 位)"));
            }
            let name: String = body.get("name").and_then(Value::as_str).unwrap_or("").trim().chars().take(40).collect();
            let _g = lock(&state.files);
            let mut map = remarks(state);
            if name.is_empty() {
                map.remove(&wallet);
            } else {
                map.insert(wallet.clone(), name);
            }
            save_json(&state.remarks_path, &map).map_err(ise)?;
            Ok(Reply::Json(json!({"ok": true})))
        }
        (Method::Get, "/api/export.csv") => {
            let m = market_of(state, q)?;
            let (d1, d2) = span(state, q)?;
            let st = store(state)?;
            let p = progress(&st, m, &d1, &d2)?;
            let bd = board_data(state, &st, m, &d1, &d2, &stamp_of(&p))?;
            let names = all_names(state, &st)?;
            let rem = remarks(state);
            let kinds = engine.wallet_kinds();
            let mut out = String::from("\u{feff}");
            out.push_str(&format!("# Polymarket {} 盈利排行榜 {d1} ~ {d2} (时区 {}); 手续费为按费率估算\n", m.label, engine.clock.name));
            out.push_str("名次,地址,备注名,昵称,盈亏(USDC),成交额,轮数,赚钱的轮数,胜率,估算手续费,挂单成交额,吃单成交额,交易类型,钱包类型\n");
            for (i, a) in bd.rows.iter().enumerate() {
                let w = a.wallet.as_str();
                let style = bd.styles.get(w);
                out.push_str(&format!(
                    "{},{},{},{},{:.4},{:.2},{},{},{:.1}%,{:.4},{:.2},{:.2},{}{},{}\n",
                    i + 1,
                    w,
                    csv_cell(rem.get(w).map(String::as_str).unwrap_or("")),
                    csv_cell(names.get(w).map(String::as_str).unwrap_or("")),
                    report::r4(a.pnl),
                    a.volume,
                    a.rounds,
                    a.wins,
                    if a.rounds > 0 { a.wins as f64 * 100.0 / a.rounds as f64 } else { 0.0 },
                    a.fee,
                    a.maker,
                    a.taker,
                    crate::style::name(style.map(|s| s.0).unwrap_or("")),
                    if style.map(|s| s.1) == Some("weak") { "(仅供参考)" } else { "" },
                    crate::chain::name(kinds.get(w).map(String::as_str).unwrap_or("")),
                ));
            }
            let name = if d1 == d2 { format!("poly-rank-{}-{d2}.csv", m.key) } else { format!("poly-rank-{}-{d1}_{d2}.csv", m.key) };
            Ok(Reply::Csv(name, out))
        }
        (Method::Post, "/api/poke") => {
            engine.poke();
            Ok(Reply::Json(json!({"ok": true})))
        }
        _ => Err((404, "没有这个接口".into())),
    }
}

/// CSV 一格: 开头是 = + - @ TAB CR 的前面加 ' (防表格软件当成公式), 内容不删; 有逗号、引号、换行的加引号
fn csv_cell(s: &str) -> String {
    let s = if s.starts_with(['=', '+', '-', '@', '\t', '\r']) { format!("'{s}") } else { s.to_string() };
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_decoding() {
        let q = parse_query("a=1&b=%E4%BD%A0+x&c&d=%zz");
        assert_eq!(q["a"], "1");
        assert_eq!(q["b"], "你 x");
        assert_eq!(q["c"], "");
        assert_eq!(q["d"], "%zz");
    }

    #[test]
    fn address_check() {
        assert!(is_address("0x06bb7ab6b096f703af44ddfd2213bc847689e63b"));
        assert!(!is_address("0x06bb7ab6b096f703af44ddfd2213bc847689e63"));
        assert!(!is_address("alice"));
    }

    #[test]
    fn csv_injection_is_neutralised() {
        assert_eq!(csv_cell("=cmd()"), "'=cmd()");
        assert_eq!(csv_cell("-PNL"), "'-PNL");
        assert_eq!(csv_cell("\tx"), "'\tx");
        assert_eq!(csv_cell("a\rb"), "\"a\rb\"");
        assert_eq!(csv_cell("a,b"), "\"a,b\"");
        assert_eq!(csv_cell("alice"), "alice");
    }

    #[test]
    fn host_names() {
        assert_eq!(host_name("127.0.0.1:8787"), "127.0.0.1");
        assert_eq!(host_name("LocalHost"), "localhost");
        assert_eq!(host_name("[::1]:8787"), "[::1]");
    }

    #[test]
    fn gzip_round_trip() {
        let data = b"{\"rows\":[1,2,3,4,5,6,7,8,9]}".repeat(100);
        let z = gzip(&data, 6);
        assert!(z.len() < data.len() / 5);
        let mut d = flate2::read::GzDecoder::new(&z[..]);
        let mut back = Vec::new();
        d.read_to_end(&mut back).unwrap();
        assert_eq!(back, data);
    }

    #[test]
    fn tokens_are_random() {
        let a = random_token();
        assert_eq!(a.len(), 64);
        assert_ne!(a, random_token());
    }
}
