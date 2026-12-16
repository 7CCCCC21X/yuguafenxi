//! 网页看板: 一个小 HTTP 服务, 页面文件打在程序里; 数据接口都在 `/api/` 下面, 返回 JSON。
//!
//! 大的接口(排行榜、全部市场、对手方)按"数据指纹"缓存: 只有这个市场这段日期的数据真的变了才重算,
//! 同一个请求同时只算一次; 返回时按浏览器支持用 gzip 压缩。

use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv6Addr};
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
const LOGIN_CSS: &str = include_str!("../web/login.css");
const CSS: &str = include_str!("../web/app.css");
const JS_UTIL: &str = include_str!("../web/js/util.js");
const JS_CHARTS: &str = include_str!("../web/js/charts.js");
const JS_VIEWS: &str = include_str!("../web/js/views.js");
const JS_VERSUS: &str = include_str!("../web/js/versus.js");
const JS_APP: &str = include_str!("../web/js/app.js");

/// 严格内容安全策略(所有页面无内联脚本、无内联样式)
const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// 缓存最多占多少内存(原文 + 贴好钱包类型的 + 压缩的)
const CACHE_BYTES: usize = 384 << 20;
/// 钱包类型有新查出来的, 最多隔多久重新贴一遍
const RETAG_SECS: i64 = 30;
/// 登录会话多久过期
const SESSION_SECS: i64 = 30 * 86_400;
/// 最多同时保留多少个活跃登录会话
const MAX_SESSIONS: usize = 64;
/// 同一个 IP 10 分钟里最多输错几次密码
const LOGIN_TRIES: u32 = 8;
/// 失败计数表最大条目数
const MAX_LOGIN_FAILS: usize = 10_000;
/// PBKDF2-HMAC-SHA256 迭代次数
const PBKDF2_ITERS: u32 = 100_000;
/// 观察列表 / 备注名最大条目数
const MAX_WATCH: usize = 2000;
const MAX_REMARKS: usize = 2000;
/// 请求体上限
const LOGIN_BODY_LIMIT: usize = 4096;
const API_BODY_LIMIT: usize = 64 * 1024;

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

/// 静态资源(启动时预压并算好 ETag, 避免每次请求重压)
struct Asset {
    ctype: &'static str,
    raw: Arc<Vec<u8>>,
    gz: Arc<Vec<u8>>,
    etag: String,
    csp: bool,
}

impl Asset {
    fn new(ctype: &'static str, body: &'static str, csp: bool) -> Asset {
        let raw = body.as_bytes().to_vec();
        let gz = gzip(&raw, 6);
        let etag = format!("\"{}\"", &hex::encode(sha(body.as_bytes()))[..16]);
        Asset { ctype, raw: Arc::new(raw), gz: Arc::new(gz), etag, csp }
    }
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

/// 密码校验与会话绑定: 换密码重启后旧会话立即失效, sessions.json 里也不存可离线爆破的密码摘要
struct AuthSecret {
    salt: [u8; 32],
    derived: [u8; 32],
    pw_id: [u8; 32],
}

impl AuthSecret {
    fn new(password: &str) -> Result<AuthSecret, String> {
        let salt = random_bytes::<32>()?;
        let derived = pbkdf2_hmac_sha256(password.as_bytes(), &salt, PBKDF2_ITERS);
        let mut id_in = Vec::with_capacity(password.len() + 16);
        id_in.extend_from_slice(b"poly-pw-id-v1:");
        id_in.extend_from_slice(password.as_bytes());
        let pw_id = sha(&id_in);
        Ok(AuthSecret { salt, derived, pw_id })
    }

    fn verify(&self, given: &str) -> bool {
        let d = pbkdf2_hmac_sha256(given.as_bytes(), &self.salt, PBKDF2_ITERS);
        ct_eq(&d, &self.derived)
    }

    fn session_key(&self, token: &str) -> String {
        hex::encode(hmac_sha256(&self.pw_id, token.as_bytes()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cidr {
    net: IpAddr,
    prefix: u8,
}

impl Cidr {
    fn parse(s: &str) -> Option<Cidr> {
        let s = s.trim();
        let (ip_s, pref) = match s.split_once('/') {
            Some((a, b)) => (a.trim(), Some(b.trim().parse::<u8>().ok()?)),
            None => (s, None),
        };
        let ip: IpAddr = ip_s.parse().ok()?;
        let max = match ip {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        };
        let prefix = pref.unwrap_or(max);
        if prefix > max {
            return None;
        }
        Some(Cidr { net: ip, prefix })
    }

    fn contains(&self, ip: IpAddr) -> bool {
        match (self.net, ip) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                if self.prefix == 0 {
                    return true;
                }
                let mask = u32::MAX << (32 - self.prefix);
                (u32::from(a) & mask) == (u32::from(b) & mask)
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => {
                if self.prefix == 0 {
                    return true;
                }
                let mask = u128::MAX << (128 - self.prefix);
                (u128::from(a) & mask) == (u128::from(b) & mask)
            }
            _ => false,
        }
    }
}

fn parse_trusted_proxies(raw: &str) -> Vec<Cidr> {
    let mut out = Vec::new();
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if part.eq_ignore_ascii_case("private") {
            for p in [
                "127.0.0.0/8",
                "10.0.0.0/8",
                "172.16.0.0/12",
                "192.168.0.0/16",
                "100.64.0.0/10",
                "::1/128",
                "fc00::/7",
                "fe80::/10",
            ] {
                if let Some(c) = Cidr::parse(p) {
                    out.push(c);
                }
            }
        } else if let Some(c) = Cidr::parse(part) {
            out.push(c);
        } else {
            eprintln!("[看板] 忽略无效的 POLY_TRUST_PROXY_CIDRS 项: {part}");
        }
    }
    out
}

struct State {
    engine: Arc<Engine>,
    auth: Option<AuthSecret>,
    watch_path: PathBuf,
    remarks_path: PathBuf,
    sessions_path: PathBuf,
    files: Mutex<()>,
    assets: HashMap<&'static str, Asset>,
    cache: Mutex<HashMap<String, Entry>>,
    /// 同一个 key 同时只算一次
    gates: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    boards: Mutex<Memo<BoardData>>,
    overalls: Mutex<Memo<Vec<(String, Agg)>>>,
    /// 全部昵称: (版本, 读的时间, 内容)
    names: Mutex<Option<(u64, i64, Arc<HashMap<String, String>>)>>,
    /// 登录会话: hmac(pw_id, token) → 过期时间
    sessions: Mutex<HashMap<String, i64>>,
    /// 输错密码: 客户端 IP(IPv6 按 /64 归一) → (次数, 最近一次失败时间)
    login_fails: Mutex<HashMap<IpAddr, (u32, i64)>>,
    /// Polymarket 上没有的轮次 → 问的时间(10 分钟内不再问)
    no_round: Mutex<HashMap<String, i64>>,
    /// 只接受这些 Host(防 DNS 重绑定); None = 不限
    allowed_hosts: Option<Vec<String>>,
    /// 受信任反向代理网段(命中时才认 X-Forwarded-For / X-Forwarded-Proto)
    trusted_proxies: Vec<Cidr>,
    /// 强制 Cookie 带 Secure 并下发 HSTS
    force_secure_cookie: bool,
}

fn sha(data: &[u8]) -> [u8; 32] {
    let d = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(&d);
    out
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let h = sha(key);
        k[..32].copy_from_slice(&h);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let mut out = [0u8; 32];
    out.copy_from_slice(&outer.finalize());
    out
}

fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iters: u32) -> [u8; 32] {
    let mut block = Vec::with_capacity(salt.len() + 4);
    block.extend_from_slice(salt);
    block.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &block);
    let mut out = u;
    for _ in 1..iters.max(1) {
        u = hmac_sha256(password, &u);
        for (o, x) in out.iter_mut().zip(u.iter()) {
            *o ^= *x;
        }
    }
    out
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// 操作系统密码学真随机数(失败就报错, 绝不降级到弱随机)
fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut buf = [0u8; N];
    getrandom::getrandom(&mut buf).map_err(|e| format!("系统随机数不可用: {e}"))?;
    Ok(buf)
}

fn random_token() -> Result<String, String> {
    Ok(hex::encode(random_bytes::<32>()?))
}

pub fn is_loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

fn bind_addr(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub fn serve(engine: Arc<Engine>, cfg: WebConfig) -> Result<(), String> {
    let addr = bind_addr(&cfg.host, cfg.port);
    let server = Server::http(&addr).map_err(|e| format!("在 {addr} 上启动不了网页服务: {e}"))?;
    // 只在本机开放时检查 Host(防别的网站用 DNS 重绑定读本机看板); POLY_ALLOWED_HOSTS 可以再加, 设成 * 不查
    let extra = std::env::var("POLY_ALLOWED_HOSTS").unwrap_or_default();
    let allowed_hosts = if extra.trim() == "*" {
        None
    } else {
        let mut list: Vec<String> = extra
            .split(',')
            .filter_map(|s| {
                let s = s.trim();
                if s.is_empty() {
                    None
                } else {
                    host_name(s)
                }
            })
            .collect();
        if is_loopback(&cfg.host) {
            list.extend(["127.0.0.1", "localhost", "[::1]"].map(String::from));
            Some(list)
        } else if list.is_empty() {
            None
        } else {
            Some(list)
        }
    };
    let trusted_proxies = parse_trusted_proxies(&std::env::var("POLY_TRUST_PROXY_CIDRS").unwrap_or_default());
    let force_secure_cookie = std::env::var("POLY_COOKIE_SECURE")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    let auth = match &cfg.password {
        Some(p) => Some(AuthSecret::new(p)?),
        None => None,
    };
    let sessions_path = cfg.watch_path.with_file_name("sessions.json");
    let now = Clock::now();
    let sessions: HashMap<String, i64> = if auth.is_some() {
        load_json::<HashMap<String, i64>>(&sessions_path).into_iter().filter(|(_, exp)| *exp > now).collect()
    } else {
        HashMap::new()
    };
    let mut assets = HashMap::new();
    assets.insert("/", Asset::new("text/html; charset=utf-8", INDEX, true));
    assets.insert("/index.html", Asset::new("text/html; charset=utf-8", INDEX, true));
    assets.insert("/app.css", Asset::new("text/css; charset=utf-8", CSS, false));
    assets.insert("/login.css", Asset::new("text/css; charset=utf-8", LOGIN_CSS, false));
    assets.insert("/js/util.js", Asset::new("text/javascript; charset=utf-8", JS_UTIL, false));
    assets.insert("/js/charts.js", Asset::new("text/javascript; charset=utf-8", JS_CHARTS, false));
    assets.insert("/js/views.js", Asset::new("text/javascript; charset=utf-8", JS_VIEWS, false));
    assets.insert("/js/versus.js", Asset::new("text/javascript; charset=utf-8", JS_VERSUS, false));
    assets.insert("/js/app.js", Asset::new("text/javascript; charset=utf-8", JS_APP, false));
    let state = Arc::new(State {
        engine,
        auth,
        watch_path: cfg.watch_path,
        remarks_path: cfg.remarks_path,
        sessions_path,
        files: Mutex::new(()),
        assets,
        cache: Mutex::new(HashMap::new()),
        gates: Mutex::new(HashMap::new()),
        boards: Mutex::new(Memo::new(24)),
        overalls: Mutex::new(Memo::new(8)),
        names: Mutex::new(None),
        sessions: Mutex::new(sessions),
        login_fails: Mutex::new(HashMap::new()),
        no_round: Mutex::new(HashMap::new()),
        allowed_hosts,
        trusted_proxies,
        force_secure_cookie,
    });
    let shown = if cfg.host == "0.0.0.0" {
        "127.0.0.1".to_string()
    } else if cfg.host.contains(':') && !cfg.host.starts_with('[') {
        format!("[{}]", cfg.host)
    } else {
        cfg.host.clone()
    };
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

fn header_values(req: &Request, name: &'static str) -> Vec<String> {
    req.headers().iter().filter(|h| h.field.equiv(name)).map(|h| h.value.as_str().to_string()).collect()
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

fn base_headers(secure: bool, ctype: &str, extra: &[(&str, String)]) -> Vec<Header> {
    let mut hs = vec![
        header("Content-Type", ctype),
        header("X-Content-Type-Options", "nosniff"),
        header("Referrer-Policy", "same-origin"),
        header("X-Frame-Options", "DENY"),
    ];
    if secure {
        hs.push(header("Strict-Transport-Security", "max-age=31536000; includeSubDomains"));
    }
    for (k, v) in extra {
        hs.push(header(k, v));
    }
    hs
}

fn respond(secure: bool, req: Request, status: u16, ctype: &str, body: impl Into<Vec<u8>>, extra: &[(&str, String)]) {
    let mut resp = Response::from_data(body.into()).with_status_code(status);
    for h in base_headers(secure, ctype, extra) {
        resp.add_header(h);
    }
    let _ = req.respond(resp);
}

/// 发字节: 浏览器收 gzip 就发压缩好的
fn send_bytes(secure: bool, req: Request, status: u16, ctype: &str, raw: Arc<Vec<u8>>, gz: Option<Arc<Vec<u8>>>, extra: &[(&str, String)]) {
    let (data, zipped) = match gz {
        Some(g) if accepts_gzip(&req) => (g, true),
        _ => (raw, false),
    };
    let mut hs = base_headers(secure, ctype, extra);
    hs.push(header("Vary", "Accept-Encoding"));
    if zipped {
        hs.push(header("Content-Encoding", "gzip"));
    }
    let len = data.len();
    let resp = Response::new(tiny_http::StatusCode(status), hs, std::io::Cursor::new(Shared(data)), Some(len), None);
    let _ = req.respond(resp);
}

fn serve_asset(secure: bool, req: Request, asset: &Asset) {
    let mut extra = vec![("Cache-Control", "no-cache".to_string()), ("ETag", asset.etag.clone())];
    if asset.csp {
        extra.push(("Content-Security-Policy", CSP.to_string()));
    }
    if let Some(inm) = header_value(&req, "If-None-Match") {
        if inm.split(',').any(|t| t.trim() == asset.etag || t.trim().trim_start_matches("W/") == asset.etag) {
            respond(secure, req, 304, asset.ctype, Vec::new(), &extra);
            return;
        }
    }
    send_bytes(secure, req, 200, asset.ctype, asset.raw.clone(), Some(asset.gz.clone()), &extra);
}

fn json_resp(secure: bool, req: Request, status: u16, v: &Value) {
    let raw = serde_json::to_vec(v).unwrap_or_default();
    // 大的现压(快档); 小的不值得
    let gz = if raw.len() > 8 * 1024 && accepts_gzip(&req) { Some(Arc::new(gzip(&raw, 1))) } else { None };
    send_bytes(secure, req, status, "application/json; charset=utf-8", Arc::new(raw), gz, &[("Cache-Control", "no-store".into())]);
}

fn err(secure: bool, req: Request, status: u16, msg: &str) {
    json_resp(secure, req, status, &json!({"error": msg}));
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

fn read_body_limit(req: &mut Request, limit: usize) -> Result<String, (u16, String)> {
    if req.body_length().map(|n| n > limit).unwrap_or(false) {
        return Err((413, "请求体太大".into()));
    }
    let mut buf = Vec::new();
    req.as_reader()
        .take((limit + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|_| bad("读取请求体失败"))?;
    if buf.len() > limit {
        return Err((413, "请求体太大".into()));
    }
    String::from_utf8(buf).map_err(|_| bad("请求体编码不对"))
}

/// 严格校验并提取 Host 头里的主机名(去掉合法端口, 转小写); 格式不对返回 None
fn host_name(h: &str) -> Option<String> {
    let h = h.trim();
    if h.is_empty() || h.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return None;
    }
    let low = h.to_ascii_lowercase();
    if let Some(rest) = low.strip_prefix('[') {
        let (addr, tail) = rest.split_once(']')?;
        addr.parse::<Ipv6Addr>().ok()?;
        if !tail.is_empty() {
            let port = tail.strip_prefix(':')?;
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().is_err() {
                return None;
            }
        }
        return Some(format!("[{addr}]"));
    }
    let (host, port) = match low.split_once(':') {
        Some((a, b)) => (a, Some(b)),
        None => (low.as_str(), None),
    };
    if host.is_empty() || host.contains(':') {
        return None;
    }
    if let Some(p) = port {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) || p.parse::<u16>().is_err() {
            return None;
        }
    }
    if !host.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.') {
        return None;
    }
    Some(host.to_string())
}

fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    }
}

/// 限流键: IPv6 统一归一化到 /64 网段, 防止旋转主机位绕过限流
fn rate_limit_ip(ip: IpAddr) -> IpAddr {
    match canonical_ip(ip) {
        IpAddr::V6(v6) => {
            let bits = u128::from(v6) & (u128::MAX << 64);
            IpAddr::V6(Ipv6Addr::from(bits))
        }
        v4 => v4,
    }
}

fn is_trusted_proxy(state: &State, ip: IpAddr) -> bool {
    let ip = canonical_ip(ip);
    state.trusted_proxies.iter().any(|c| c.contains(ip))
}

fn peer_ip(req: &Request) -> Option<IpAddr> {
    req.remote_addr().map(|a| canonical_ip(a.ip()))
}

/// 解析真实客户端 IP: 仅当直连对端在受信任代理网段时, 从右往左读 X-Forwarded-For 取第一个非代理 IP
fn client_ip(state: &State, req: &Request) -> Option<IpAddr> {
    let peer = peer_ip(req)?;
    if !is_trusted_proxy(state, peer) {
        return Some(rate_limit_ip(peer));
    }
    let mut hops: Vec<IpAddr> = Vec::new();
    for h in header_values(req, "X-Forwarded-For") {
        for part in h.split(',') {
            if let Ok(ip) = part.trim().parse::<IpAddr>() {
                hops.push(canonical_ip(ip));
            }
        }
    }
    for ip in hops.iter().rev() {
        if !is_trusted_proxy(state, *ip) {
            return Some(rate_limit_ip(*ip));
        }
    }
    Some(rate_limit_ip(hops.first().copied().unwrap_or(peer)))
}

fn is_https(state: &State, req: &Request) -> bool {
    if state.force_secure_cookie {
        return true;
    }
    let trusted = peer_ip(req)
        .map(|ip| ip.is_loopback() || is_trusted_proxy(state, ip))
        .unwrap_or(false);
    if !trusted {
        return false;
    }
    header_value(req, "X-Forwarded-Proto")
        .and_then(|v| v.split(',').next().map(|s| s.trim().eq_ignore_ascii_case("https")))
        .unwrap_or(false)
}

/// 比较 Origin / Referer 的 (scheme, authority) 与当前 Host 和协议是否同源
fn origin_matches(raw: &str, host: &str, expect_https: bool, allow_path: bool) -> bool {
    let s = raw.trim();
    let Some((scheme, rest)) = s.split_once("://") else { return false };
    let authority = if allow_path { rest.split(['/', '?', '#']).next().unwrap_or("") } else { rest };
    if authority.is_empty() || authority.contains('/') || authority.contains('@') {
        return false;
    }
    let scheme_ok = if expect_https {
        scheme.eq_ignore_ascii_case("https")
    } else {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    };
    scheme_ok && authority.eq_ignore_ascii_case(host)
}

/// 从别的网站发过来的写请求不收: 校验 Sec-Fetch-Site、Origin(或回退 Referer)以及协议
fn same_origin(state: &State, req: &Request, host_raw: &str) -> bool {
    if let Some(sfs) = header_value(req, "Sec-Fetch-Site") {
        let v = sfs.trim().to_ascii_lowercase();
        if v != "same-origin" && v != "none" {
            return false;
        }
    }
    let secure = is_https(state, req);
    if let Some(origin) = header_value(req, "Origin") {
        return origin_matches(&origin, host_raw, secure, false);
    }
    if let Some(referer) = header_value(req, "Referer") {
        return origin_matches(&referer, host_raw, secure, true);
    }
    true
}

fn is_cross_site_fetch(req: &Request) -> bool {
    header_value(req, "Sec-Fetch-Site")
        .map(|v| v.trim().eq_ignore_ascii_case("cross-site"))
        .unwrap_or(false)
}

fn save_sessions(state: &State, map: &HashMap<String, i64>) {
    let _g = lock(&state.files);
    if let Err(e) = save_json(&state.sessions_path, map) {
        eprintln!("[看板] {e}");
    }
}

fn logged_in(state: &State, req: &Request) -> bool {
    let Some(auth) = &state.auth else { return true };
    let Some(token) = cookie(req, "poly_session") else { return false };
    let key = auth.session_key(&token);
    let now = Clock::now();
    lock(&state.sessions).get(&key).map(|exp| *exp > now).unwrap_or(false)
}

fn render_login(msg: Option<&str>) -> String {
    let block = match msg {
        Some(m) => format!("<p class=\"bad\" role=\"alert\">{m}</p>"),
        None => String::new(),
    };
    LOGIN.replace("<!--ERR-->", &block)
}

fn handle(state: &Arc<State>, mut req: Request) {
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((url.as_str(), ""));
    let path = path.to_string();
    let q = parse_query(query);
    let method = req.method().clone();
    let secure = is_https(state, &req);

    if path == "/healthz" {
        respond(secure, req, 200, "text/plain", "ok", &[]);
        return;
    }
    // 要求恰好一个合法 Host 头(RFC 9112)
    let hosts = header_values(&req, "Host");
    if hosts.len() != 1 {
        respond(secure, req, 400, "text/plain; charset=utf-8", "缺少或重复的 Host 头", &[]);
        return;
    }
    let host_raw = hosts[0].trim().to_string();
    let Some(host) = host_name(&host_raw) else {
        respond(secure, req, 400, "text/plain; charset=utf-8", "Host 头格式不对", &[]);
        return;
    };
    // 只认识的 Host(防 DNS 重绑定)
    if let Some(list) = &state.allowed_hosts {
        if !list.iter().any(|a| *a == host) {
            respond(secure, req, 403, "text/plain; charset=utf-8", format!("不认识的 Host: {host}(要从别的域名访问, 设环境变量 POLY_ALLOWED_HOSTS)"), &[]);
            return;
        }
    }
    // 写请求: 不收别的网站发来的
    if method == Method::Post && !same_origin(state, &req, &host_raw) {
        respond(secure, req, 403, "text/plain; charset=utf-8", "不接受从别的网站发来的请求", &[]);
        return;
    }

    // 登录页样式(未登录时也要能读)
    if path == "/login.css" && method == Method::Get {
        if let Some(a) = state.assets.get("/login.css") {
            serve_asset(secure, req, a);
            return;
        }
    }

    // 登录
    if path == "/login" {
        let login_headers = [("Content-Security-Policy", CSP.to_string()), ("Cache-Control", "no-store".to_string())];
        if method == Method::Post {
            let Some(auth) = &state.auth else {
                respond(secure, req, 303, "text/plain", "", &[("Location", "/".into())]);
                return;
            };
            let ip = client_ip(state, &req);
            let now = Clock::now();
            if let Some(ip) = ip {
                let mut f = lock(&state.login_fails);
                f.retain(|_, (_, at)| now - *at < 600);
                if f.get(&ip).map(|(n, _)| *n >= LOGIN_TRIES).unwrap_or(false) {
                    drop(f);
                    respond(secure, req, 429, "text/html; charset=utf-8", render_login(Some("密码输错太多次了，请 10 分钟后再试")), &login_headers);
                    return;
                }
            }
            let body = match read_body_limit(&mut req, LOGIN_BODY_LIMIT) {
                Ok(b) => b,
                Err((code, msg)) => {
                    respond(secure, req, code, "text/plain; charset=utf-8", msg, &[]);
                    return;
                }
            };
            let form = parse_query(&body);
            let given = form.get("password").cloned().unwrap_or_default();
            if auth.verify(&given) {
                let token = match random_token() {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!("[看板] 生成登录令牌失败: {e}");
                        respond(secure, req, 500, "text/plain; charset=utf-8", "生成登录会话失败，请稍后重试", &[]);
                        return;
                    }
                };
                if let Some(ip) = ip {
                    lock(&state.login_fails).remove(&ip);
                }
                let snapshot = {
                    let mut s = lock(&state.sessions);
                    s.retain(|_, exp| *exp > now);
                    while s.len() >= MAX_SESSIONS {
                        let Some(oldest) = s.iter().min_by_key(|(_, exp)| **exp).map(|(k, _)| k.clone()) else { break };
                        s.remove(&oldest);
                    }
                    s.insert(auth.session_key(&token), now + SESSION_SECS);
                    s.clone()
                };
                save_sessions(state, &snapshot);
                let sec_flag = if secure { "; Secure" } else { "" };
                respond(secure, req, 303, "text/plain", "", &[
                    ("Location", "/".into()),
                    ("Cache-Control", "no-store".into()),
                    ("Set-Cookie", format!("poly_session={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={SESSION_SECS}{sec_flag}")),
                ]);
            } else {
                if let Some(ip) = ip {
                    let mut f = lock(&state.login_fails);
                    if f.len() >= MAX_LOGIN_FAILS && !f.contains_key(&ip) {
                        f.retain(|_, (_, at)| now - *at < 600);
                        while f.len() >= MAX_LOGIN_FAILS {
                            let Some(old) = f.iter().min_by_key(|(_, (_, at))| *at).map(|(k, _)| *k) else { break };
                            f.remove(&old);
                        }
                    }
                    let e = f.entry(ip).or_insert((0, now));
                    e.0 += 1;
                    e.1 = now;
                }
                respond(secure, req, 303, "text/plain", "", &[("Location", "/login?bad=1".into()), ("Cache-Control", "no-store".into())]);
            }
            return;
        }
        let msg = match q.get("bad").map(String::as_str) {
            Some("1") => Some("密码不对，再试一次"),
            Some("2") => Some("密码输错太多次了，请 10 分钟后再试"),
            _ => None,
        };
        respond(secure, req, 200, "text/html; charset=utf-8", render_login(msg), &login_headers);
        return;
    }
    // 退出登录: 仅接受 POST(防跨站注销 Logout CSRF)
    if path == "/logout" {
        if method != Method::Post {
            respond(secure, req, 405, "text/plain; charset=utf-8", "请用 POST 退出登录", &[("Allow", "POST".into())]);
            return;
        }
        if let (Some(auth), Some(token)) = (&state.auth, cookie(&req, "poly_session")) {
            let snapshot = {
                let mut s = lock(&state.sessions);
                s.remove(&auth.session_key(&token));
                s.clone()
            };
            save_sessions(state, &snapshot);
        }
        let sec_flag = if secure { "; Secure" } else { "" };
        respond(secure, req, 303, "text/plain", "", &[
            ("Location", "/login".into()),
            ("Cache-Control", "no-store".into()),
            ("Set-Cookie", format!("poly_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{sec_flag}")),
        ]);
        return;
    }
    if state.auth.is_some() && !logged_in(state, &req) {
        if path.starts_with("/api/") {
            err(secure, req, 401, "需要登录");
        } else {
            respond(secure, req, 303, "text/plain", "", &[("Location", "/login".into()), ("Cache-Control", "no-store".into())]);
        }
        return;
    }
    if method == Method::Get {
        if let Some(a) = state.assets.get(path.as_str()) {
            serve_asset(secure, req, a);
            return;
        }
    }
    if !path.starts_with("/api/") {
        return respond(secure, req, 404, "text/plain; charset=utf-8", "没有这个页面", &[]);
    }
    // 拒绝外部网页跨站静默调本机/带 Cookie 的 GET 接口
    if is_cross_site_fetch(&req) {
        return err(secure, req, 403, "不接受跨站接口请求");
    }
    // 写接口只收 JSON(普通网页表单发不了 JSON, 跨站伪造请求就发不进来)
    if method == Method::Post {
        let ctype = header_value(&req, "Content-Type").unwrap_or_default().to_ascii_lowercase();
        if !ctype.trim_start().starts_with("application/json") {
            return err(secure, req, 415, "要用 JSON 发(Content-Type: application/json)");
        }
    }
    let result = api(state, &mut req, &method, &path, &q);
    match result {
        Ok(Reply::Json(v)) => json_resp(secure, req, 200, &v),
        Ok(Reply::Cached(b)) => send_bytes(secure, req, 200, "application/json; charset=utf-8", b.json.clone(), Some(b.gz.clone()), &[("Cache-Control", "no-store".into())]),
        Ok(Reply::Csv(name, body)) => respond(secure, req, 200, "text/csv; charset=utf-8", body, &[
            ("Content-Disposition", format!("attachment; filename=\"{name}\"")),
            ("Cache-Control", "no-store".into()),
        ]),
        Err((code, msg)) => err(secure, req, code, &msg),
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
fn ise_log(ctx: &str, e: impl std::fmt::Display) -> (u16, String) {
    eprintln!("[看板] {ctx}: {e}");
    (500, "服务内部出错，请稍后重试".into())
}
fn dbe(e: rusqlite::Error) -> (u16, String) {
    eprintln!("[看板] 读缓存出错: {e}");
    (500, "读缓存出错，请稍后重试".into())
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
    state.engine.open_store().map_err(|e| ise_log("打开缓存失败", e))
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

/// 原子写 JSON 文件: 随机临时文件名 + create_new + Unix 0600 权限, 避免符号链接覆盖和全局可读
fn save_json<T: Serialize>(path: &PathBuf, v: &T) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(dir);
        }
    }
    let suffix = hex::encode(random_bytes::<8>()?);
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(format!(".{suffix}.tmp"));
    let tmp = PathBuf::from(tmp_os);
    let data = serde_json::to_string_pretty(v).map_err(|e| format!("序列化失败: {e}"))?;
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp).map_err(|e| format!("建不了临时文件 {}: {e}", tmp.display()))?;
    if let Err(e) = f.write_all(data.as_bytes()).and_then(|_| f.flush()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("写不了 {}: {e}", tmp.display()));
    }
    drop(f);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("替换不了 {}: {e}", path.display()));
    }
    Ok(())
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
    report::progress(st, m, d1, d2, Clock::now()).map_err(|e| ise_log("算进度失败", e))
}

fn stamp_of(p: &Value) -> String {
    p["stamp"].as_str().unwrap_or("").to_string()
}

/// 严格校验轮次链接, 返回这一轮大概的时间(用来挡掉太靠后的)。
/// 按时间戳命名的是 slug 末尾的开盘时间: 不能前导零、不能溢出、要在 5 分钟的整点上
/// (4 小时、日涨跌按美东时间对齐, 不是一轮长度的整数倍; 股票、股指按交易时段开);
/// 按日期命名的是 slug 里那一天(收盘那天)的 0 点(UTC)
fn parse_round_start(slug: &str, m: &Market) -> Option<i64> {
    if m.dated() {
        let d = markets::slug_date(slug)?;
        return Some(d.to_zoned_datetime(jiff::tz::TimeZone::UTC).ok()?.timestamp().as_second());
    }
    let (_, ts_s) = slug.rsplit_once('-')?;
    if ts_s.len() < 9 || ts_s.len() > 12 || ts_s.starts_with('0') || !ts_s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let start: i64 = ts_s.parse().ok()?;
    if start < 1_700_000_000 || start % 300 != 0 {
        return None;
    }
    Some(start)
}

/// 单轮页的"上一轮 / 下一轮"。按时间戳命名的默认是挨着的那个时段; 那个时段缓存里没有、
/// 而那一天已经列过轮次(说明 Polymarket 上没有: 股票、股指收盘了, 夏令时切换 4 小时 / 日涨跌差一小时),
/// 就用缓存里挨着的那一轮。按日期命名的(日涨跌, 跳过周末、节假日)只能用缓存里挨着的, 没有就是 None
fn round_neighbors(st: &Store, clock: &Clock, m: &Market, row: &crate::store::RoundRow) -> crate::store::Result<(Option<String>, Option<String>)> {
    let near = if m.dated() { markets::DATED_SPAN } else { 5 * 86_400 };
    let now = Clock::now();
    let mut out = [None, None];
    for (i, later) in [false, true].into_iter().enumerate() {
        let cached = st.neighbor(m.key, row.start_ts, later, near)?;
        out[i] = if m.dated() {
            cached
        } else {
            let slot = if later { row.end_ts } else { row.start_ts - m.secs };
            let slug = format!("{}-{slot}", m.key);
            if st.round(&slug)?.is_some() {
                Some(slug)
            } else if st.day_status(m.key, &clock.day_of(slot), now)?.listed_at > 0 {
                // 加密货币全天都开: 还没开盘的下一轮可能是列过之后才挂出来的, 照样去问
                cached.or_else(|| (later && slot > now && m.kind == "加密货币").then_some(slug))
            } else {
                Some(slug)
            }
        };
    }
    let [prev, next] = out;
    Ok((prev, next))
}

fn api(state: &Arc<State>, req: &mut Request, method: &Method, path: &str, q: &HashMap<String, String>) -> ApiResult {
    let engine = &state.engine;
    match (method, path) {
        (Method::Get, "/api/meta") => Ok(Reply::Json(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "tz": engine.clock.name,
            "today": engine.clock.today(),
            "now": Clock::now(),
            "markets": engine.markets.iter().map(|m| json!({"key": m.key, "label": m.label, "asset": m.asset, "secs": m.secs, "group": m.group, "kind": m.kind, "dated": m.dated()})).collect::<Vec<_>>(),
            "auth": state.auth.is_some(),
            "styles": crate::style::kinds_json(),
        }))),
        (Method::Get, "/api/status") => {
            let m = market_of(state, q)?;
            let (d1, d2) = span(state, q)?;
            let st = store(state)?;
            let p = progress(&st, m, &d1, &d2)?;
            let all = report::stamp_all(&st, &d1, &d2).map_err(|e| ise_log("算全市场进度失败", e))?;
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
            let stamp = report::stamp_all(&st, &d1, &d2).map_err(|e| ise_log("算全市场进度失败", e))?;
            let key = format!("overall|{d1}|{d2}|{}", address.clone().unwrap_or_default());
            cached(state, key, stamp.clone(), || {
                let rows = overall_rows(state, &st, &d1, &d2, &stamp)?;
                let names = all_names(state, &st)?;
                let mut v = report::overall(&st, &engine.markets, &d1, &d2, address.as_deref(), &rows, &names).map_err(|e| ise_log("算全市场失败", e))?;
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
            let mut v = report::address(&st, &engine.clock, &wallet, m, &d1, &d2).map_err(|e| ise_log("算地址页失败", e))?;
            let p = progress(&st, m, &d1, &d2)?;
            // 在这个市场所选日期里排第几(和排行榜用同一份合计)
            let bd = board_data(state, &st, m, &d1, &d2, &stamp_of(&p))?;
            let in_board = bd.index.contains_key(&wallet);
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
            // 钱包类型: 仅对本地库里存在成交记录的地址现查(防任意随机地址打爆 RPC 和污染缓存)
            let kinds = if in_board || st.has_wallet(&wallet).unwrap_or(false) {
                engine.kinds_now(&[wallet.as_str()])
            } else {
                engine.wallet_kinds()
            };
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
            let mut v = report::rounds_day(&st, m, &day).map_err(|e| ise_log("读轮次失败", e))?;
            v["progress"] = progress(&st, m, &day, &day)?;
            Ok(Reply::Json(v))
        }
        (Method::Get, "/api/round") => {
            let slug = q.get("slug").cloned().unwrap_or_default();
            let mk = markets::of_slug(&slug).ok_or_else(|| bad("轮次链接写得不对"))?;
            if !engine.markets.iter().any(|m| m.key == mk.key) {
                return Err(bad(format!("看板没管这个市场: {}", mk.key)));
            }
            // 严格校验链接(时间戳不能溢出、不能前导零、要在 5 分钟的整点上; 日期要对; 不能太靠后)
            let start = parse_round_start(&slug, mk).ok_or_else(|| bad("轮次链接写得不对"))?;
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
                    let found = engine.client.round_by_slug(&slug).map_err(|e| ise_log("问 Gamma 轮次失败", e))?;
                    let Some(r) = found else {
                        let mut miss = lock(&state.no_round);
                        if miss.len() >= 1000 {
                            miss.retain(|_, at| now - *at < 600);
                            while miss.len() >= 900 {
                                let Some(old) = miss.iter().min_by_key(|(_, at)| **at).map(|(k, _)| k.clone()) else { break };
                                miss.remove(&old);
                            }
                        }
                        miss.insert(slug.clone(), now);
                        return Err((404, "Polymarket 上没有这一轮".to_string()));
                    };
                    st.upsert_rounds(mk.key, &[r], &engine.clock).map_err(dbe)?;
                    st.round(&slug).map_err(dbe)?.ok_or_else(|| ise_log("存轮次", "存不进缓存"))?
                }
            };
            // 统计过的轮次用存下来的逐笔成交; 还没统计的(正在进行、刚收盘)现拉
            let saved = if row.fetched { st.tape(&row.slug).map_err(dbe)? } else { None };
            let fills = match saved.as_deref().and_then(|b| crate::tape::decode(b, row.start_ts)) {
                Some(t) => Arc::new(t.to_fills(&row.slug, &row.condition_id)),
                None => engine.round_fills(&row.condition_id, row.pay().is_some()).map_err(|e| ise_log("拉单轮成交失败", e))?,
            };
            let mut v = report::round_detail(&st, &row, &fills).map_err(|e| ise_log("算单轮明细失败", e))?;
            let (prev, next) = round_neighbors(&st, &engine.clock, mk, &row).map_err(dbe)?;
            v["prev"] = json!(prev);
            v["next"] = json!(next);
            // 只返回这一轮涉及的地址备注(避免每次发整张大备注表)
            let mut involved: HashSet<String> = HashSet::new();
            let ws: Vec<String> = v["participants"]
                .as_array()
                .map(|a| a.iter().filter_map(|p| p["wallet"].as_str().map(String::from)).collect())
                .unwrap_or_default();
            for w in &ws {
                involved.insert(w.clone());
            }
            if let Some(trades) = v["trades"].as_array() {
                for t in trades {
                    if let Some(w) = t.get(1).and_then(Value::as_str) {
                        involved.insert(w.to_string());
                    }
                    if let Some(cps) = t.get(6).and_then(Value::as_array) {
                        for c in cps {
                            if let Some(w) = c.get(0).and_then(Value::as_str) {
                                involved.insert(w.to_string());
                            }
                        }
                    }
                }
            }
            let sub_rem: HashMap<String, String> = remarks(state).into_iter().filter(|(k, _)| involved.contains(k)).collect();
            v["remarks"] = json!(sub_rem);
            // 参与的地址里没查过钱包类型的现查一批(成交额大的在前面)
            let ws_ref: Vec<&str> = ws.iter().map(String::as_str).collect();
            tag_kinds(&mut v, &engine.kinds_now(&ws_ref));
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
                let mut v = crate::versus::analyze(&st, &wallet, &rounds, &bd.rows, &bd.styles, if lite { 0 } else { 3000 })
                    .map_err(|e| ise_log("算对手方失败", e))?;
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
                            v["pre_volume"] = json!(report::r4(mine.iter().map(|(_, a)| a.pre_volume()).sum::<f64>()));
                            v["rounds"] = json!(mine.iter().map(|(_, a)| a.rounds).sum::<i64>());
                            v["wins"] = json!(mine.iter().map(|(_, a)| a.wins).sum::<i64>());
                            v["last_ts"] = json!(last.1.last_ts);
                            v["last_market"] = json!(last.0);
                            v["markets"] = json!(mine.iter().map(|(m, a)| json!([m, report::r4(a.pnl), report::r4(a.volume), a.rounds])).collect::<Vec<_>>());
                        }
                        v
                    })
                    .collect();
                let stamp = report::stamp_all(&st, &d1, &d2).map_err(|e| ise_log("算全市场进度失败", e))?;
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
                        "pre_volume": a.map(|a| report::r4(a.pre_volume())),
                        "rounds": a.map(|a| a.rounds), "wins": a.map(|a| a.wins), "last_ts": a.map(|a| a.last_ts),
                    })
                })
                .collect();
            let mut v = json!({"rows": rows, "market": m.key, "from": d1, "to": d2, "of": bd.rows.len(), "progress": p});
            tag_kinds(&mut v, &kinds);
            Ok(Reply::Json(v))
        }
        (Method::Post, "/api/watch") => {
            let raw = read_body_limit(req, API_BODY_LIMIT)?;
            let body: Value = serde_json::from_str(&raw).map_err(|_| bad("要 JSON"))?;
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
                if list.len() >= MAX_WATCH {
                    return Err(bad(format!("观察列表最多 {MAX_WATCH} 个地址")));
                }
                list.push(WatchItem { wallet: wallet.clone(), note, added: Clock::now() });
            }
            save_json(&state.watch_path, &list).map_err(|e| ise_log("保存观察列表失败", e))?;
            Ok(Reply::Json(json!({"ok": true, "wallet": wallet, "count": list.len()})))
        }
        (Method::Get, "/api/remarks") => Ok(Reply::Json(json!(remarks(state)))),
        (Method::Post, "/api/remark") => {
            let raw = read_body_limit(req, API_BODY_LIMIT)?;
            let body: Value = serde_json::from_str(&raw).map_err(|_| bad("要 JSON"))?;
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
                if !map.contains_key(&wallet) && map.len() >= MAX_REMARKS {
                    return Err(bad(format!("备注名最多 {MAX_REMARKS} 条")));
                }
                map.insert(wallet.clone(), name);
            }
            save_json(&state.remarks_path, &map).map_err(|e| ise_log("保存备注失败", e))?;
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
            out.push_str("名次,地址,备注名,昵称,盈亏(USDC),成交额,轮数,赚钱的轮数,胜率,估算手续费,挂单成交额,吃单成交额,盘前成交额,交易类型,钱包类型\n");
            for (i, a) in bd.rows.iter().enumerate() {
                let w = a.wallet.as_str();
                let style = bd.styles.get(w);
                out.push_str(&format!(
                    "{},{},{},{},{:.4},{:.2},{},{},{:.1}%,{:.4},{:.2},{:.2},{:.2},{}{},{}\n",
                    i + 1,
                    csv_cell(w),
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
                    a.pre_volume(),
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

/// CSV 一格: 开头是 = + - @ TAB CR LF 或前导空白后跟公式符号的, 前面加 ' (防表格软件当成公式); 有逗号、引号、换行、分号、制表符的加引号
pub fn csv_cell(s: &str) -> String {
    let formula = s.starts_with(['=', '+', '-', '@', '\t', '\r', '\n']) || s.trim_start().starts_with(['=', '+', '-', '@', '|']);
    let s = if formula { format!("'{s}") } else { s.to_string() };
    if s.contains([',', '"', '\n', '\r', '\t', ';']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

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
        assert_eq!(csv_cell(" =cmd()"), "' =cmd()");
        assert_eq!(csv_cell("\n=1+1"), "\"'\n=1+1\"");
        assert_eq!(csv_cell("-PNL"), "'-PNL");
        assert_eq!(csv_cell("\tx"), "\"'\tx\"");
        assert_eq!(csv_cell("a\rb"), "\"a\rb\"");
        assert_eq!(csv_cell("a;b"), "\"a;b\"");
        assert_eq!(csv_cell("a,b"), "\"a,b\"");
        assert_eq!(csv_cell("alice"), "alice");
    }

    #[test]
    fn host_names_strict() {
        assert_eq!(host_name("127.0.0.1:8787").as_deref(), Some("127.0.0.1"));
        assert_eq!(host_name("LocalHost").as_deref(), Some("localhost"));
        assert_eq!(host_name("[::1]:8787").as_deref(), Some("[::1]"));
        assert_eq!(host_name("[::1]evil.com"), None);
        assert_eq!(host_name("127.0.0.1:notaport"), None);
        assert_eq!(host_name("bad host"), None);
    }

    #[test]
    fn origin_checks_scheme_and_host() {
        assert!(origin_matches("https://app.example.com", "app.example.com", true, false));
        assert!(!origin_matches("http://app.example.com", "app.example.com", true, false));
        assert!(!origin_matches("https://evil.com", "app.example.com", true, false));
        assert!(origin_matches("https://app.example.com/board?a=1", "app.example.com", true, true));
        assert!(!origin_matches("https://app.example.com/extra", "app.example.com", true, false));
    }

    #[test]
    fn cidr_and_ipv6_norm() {
        let cidrs = parse_trusted_proxies("private");
        assert!(cidrs.iter().any(|c| c.contains(IpAddr::V4(Ipv4Addr::new(100, 64, 1, 2)))));
        assert!(cidrs.iter().any(|c| c.contains(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)))));
        assert!(!cidrs.iter().any(|c| c.contains(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)))));
        let a: IpAddr = "2001:db8:abcd:1234::1".parse().unwrap();
        let b: IpAddr = "2001:db8:abcd:1234:ffff::9".parse().unwrap();
        assert_eq!(rate_limit_ip(a), rate_limit_ip(b));
    }

    #[test]
    fn pbkdf2_matches_rfc_vector() {
        // RFC 6070 / NIST vector: password="password", salt="salt", c=1
        let got = pbkdf2_hmac_sha256(b"password", b"salt", 1);
        assert_eq!(hex::encode(got), "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b");
        let got2 = pbkdf2_hmac_sha256(b"password", b"salt", 2);
        assert_eq!(hex::encode(got2), "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43");
    }

    #[test]
    fn password_change_invalidates_session_key() {
        let a = AuthSecret::new("first-password-1").unwrap();
        let b = AuthSecret::new("second-password-2").unwrap();
        let tok = random_token().unwrap();
        assert_ne!(a.session_key(&tok), b.session_key(&tok));
        let a2 = AuthSecret::new("first-password-1").unwrap();
        assert_eq!(a.session_key(&tok), a2.session_key(&tok));
    }

    #[test]
    fn strict_round_start_check() {
        let m = markets::find("btc-updown-5m").unwrap();
        assert_eq!(parse_round_start("btc-updown-5m-1796613300", m), Some(1796613300));
        assert_eq!(parse_round_start("btc-updown-5m-999999999999999999999999", m), None);
        assert_eq!(parse_round_start("btc-updown-5m-01796613300", m), None);
        assert_eq!(parse_round_start("btc-updown-5m-1796613301", m), None);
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
        let a = random_token().unwrap();
        assert_eq!(a.len(), 64);
        assert_ne!(a, random_token().unwrap());
    }
}
