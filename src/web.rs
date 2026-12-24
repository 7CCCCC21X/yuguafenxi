//! 网页看板: 基于 tokio + hyper 1 的 HTTP 服务, 带连接与读写超时、并发限制和优雅停机; 页面文件打在程序里。
//!
//! 大的接口(排行榜、全部市场、对手方)按"数据指纹"缓存: 只有这个市场这段日期的数据真的变了才重算,
//! 同一个请求同时只算一次; 返回时按浏览器支持用 gzip 压缩(缓存仅保存压缩字节控内存)。

use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Body as HttpBody, Incoming};
use hyper::header::{HeaderName, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::{watch, Semaphore};
use tokio::time::timeout;

use crate::api::Budget;
use crate::board::Board;
use crate::chain::Kinds;
use crate::clock::Clock;
use crate::live::{LiveErr, LiveRound, Slots};
use crate::markets::{self, Market};
use crate::out::Out;
use crate::overall::{Overall, Span};
use crate::report;
use crate::store::{Agg, RoundRow, Store};
use crate::sync::{lock, Engine, Notice};
use conn::{PerIp, Stage, Timed, Waits};

mod conn;

/// 全部昵称的内存副本: (版本, 读的时间, 地址 → 昵称)
type NamesCache = (u64, i64, Arc<HashMap<String, String>>);

const INDEX: &str = include_str!("../web/index.html");
const LOGIN: &str = include_str!("../web/login.html");
const LOGIN_CSS: &str = include_str!("../web/login.css");
const CSS: &str = include_str!("../web/app.css");
const JS_UTIL: &str = include_str!("../web/js/util.js");
const JS_CHARTS: &str = include_str!("../web/js/charts.js");
const JS_VIEWS: &str = include_str!("../web/js/views.js");
const JS_VERSUS: &str = include_str!("../web/js/versus.js");
const JS_APP: &str = include_str!("../web/js/app.js");
const JS_THEME: &str = include_str!("../web/theme.js");

/// 严格内容安全策略(所有页面无内联脚本、无内联样式)
const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// 钱包类型有新查出来的、昵称有新的或者改了, 最多隔多久重新贴一遍
const RETAG: Duration = Duration::from_secs(90);
/// 数据刚变、但结果是刚算的: 算了多久, 就再用它的几倍那么久(最多 REUSE_MAX)。
/// 几个人一起看、数据一直在变时不会各算各的; 算得快的几乎马上就是新的
const REUSE_TIMES: u32 = 5;
const REUSE_MAX: Duration = Duration::from_secs(10);
/// 超过几天算"大查询", 同时最多算几个(别的排队; 一次几十 MB, 一起算会撑爆小机器)
const HEAVY_DAYS: usize = 3;
const HEAVY_AT_ONCE: usize = 2;
/// 登录会话多久过期
const SESSION_SECS: i64 = 30 * 86_400;
/// 最多同时保留多少个活跃登录会话
const MAX_SESSIONS: usize = 64;
/// 同一个 IP 10 分钟里最多输错几次密码
const LOGIN_TRIES: u32 = 8;
/// 失败计数表最大条目数
const MAX_LOGIN_FAILS: usize = 10_000;
/// PBKDF2-HMAC-SHA256 迭代次数与口令字节上限
const PBKDF2_ITERS: u32 = 100_000;
const MAX_PASSWORD_BYTES: usize = 512;
/// 观察列表 / 备注名最大条目数与字符上限
const MAX_WATCH: usize = 2000;
const MAX_REMARKS: usize = 2000;
const MAX_REMARK_CHARS: usize = 40;
const MAX_WATCH_NOTE_CHARS: usize = 200;
/// 请求体上限与超时
const LOGIN_BODY_LIMIT: usize = 4096;
const API_BODY_LIMIT: usize = 64 * 1024;
/// 观察列表、备注名能一次存一批: 2000 个地址、每个 200 字的备注也放得下
const LIST_BODY_LIMIT: usize = 2 * 1024 * 1024;
const MAX_CONNS: usize = 256;
/// 停机时最多等正在发的响应多久(后台线程另外等, 见 main.rs 的 SHUTDOWN_WAIT; 加起来要比部署平台强杀的 10 秒短)
const DRAIN: Duration = Duration::from_secs(3);
/// 一个公网 IP 最多同时开几条(IPv6 按 /64 算); 反向代理、内网的不限, 那是很多人共用的
const MAX_CONNS_PER_IP: usize = 64;
const MAX_CONCURRENT_LOGINS: usize = 4;
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(10);
const BLOCKING_WAIT_TIMEOUT: Duration = Duration::from_secs(25);

pub struct WebConfig {
    pub host: String,
    pub port: u16,
    pub password: Option<String>,
    pub watch_path: PathBuf,
    pub remarks_path: PathBuf,
    pub threads: usize,
    pub cache_mb: usize,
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
    raw: Bytes,
    gz: Bytes,
    etag: String,
    csp: bool,
}

impl Asset {
    fn new(ctype: &'static str, body: &'static str, csp: bool) -> Asset {
        let gz = Bytes::from(gzip(body.as_bytes(), 6));
        let etag = format!("\"{}\"", &hex::encode(sha(body.as_bytes()))[..16]);
        Asset { ctype, raw: Bytes::from_static(body.as_bytes()), gz, etag, csp }
    }
}

/// 一份缓存好的响应(只留压缩过的)
struct Entry {
    /// 数据指纹: 变了就要重算
    fp: String,
    /// 贴的钱包类型、写的昵称是第几版的
    vers: (u64, u64),
    made: Instant,
    took: Duration,
    used: Instant,
    gz: Bytes,
}

/// 算好的合计(见 board.rs、overall.rs), 数据没变就接着用
struct Memo {
    /// key → (指纹, 最近用的时间, 占多少字节, 内容)
    map: HashMap<String, (String, Instant, usize, Arc<dyn Any + Send + Sync>)>,
    max_bytes: usize,
}

impl Memo {
    fn new(max_bytes: usize) -> Self {
        Memo { map: HashMap::new(), max_bytes }
    }
    fn get<T: Any + Send + Sync>(&mut self, key: &str, fp: &str) -> Option<Arc<T>> {
        let e = self.map.get_mut(key).filter(|e| e.0 == fp)?;
        e.1 = Instant::now();
        e.3.clone().downcast().ok()
    }
    /// 一份就超过上限的不留, 用完就扔
    fn put<T: Any + Send + Sync>(&mut self, key: String, fp: String, bytes: usize, v: Arc<T>) {
        self.map.remove(&key);
        if bytes > self.max_bytes {
            return;
        }
        self.map.insert(key, (fp, Instant::now(), bytes, v));
        let mut total: usize = self.map.values().map(|e| e.2).sum();
        while total > self.max_bytes {
            let Some(oldest) = self.map.iter().min_by_key(|(_, e)| e.1).map(|(k, _)| k.clone()) else { break };
            total -= self.map.remove(&oldest).map(|e| e.2).unwrap_or(0);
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
        if password.len() > MAX_PASSWORD_BYTES {
            return Err(format!("访问密码太长了, 最多 {MAX_PASSWORD_BYTES} 个字节"));
        }
        let salt = random_bytes::<32>()?;
        let derived = pbkdf2_hmac_sha256(password.as_bytes(), &salt, PBKDF2_ITERS);
        let mut id_in = Vec::with_capacity(password.len() + 16);
        id_in.extend_from_slice(b"poly-pw-id-v1:");
        id_in.extend_from_slice(password.as_bytes());
        let pw_id = sha(&id_in);
        Ok(AuthSecret { salt, derived, pw_id })
    }

    fn verify(&self, given: &str) -> bool {
        if given.len() > MAX_PASSWORD_BYTES {
            return false;
        }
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
    /// 锁顺序严格保持: files -> sessions(绝不可反序)
    files: Mutex<()>,
    assets: HashMap<&'static str, Asset>,
    /// 网页文件的指纹(换了版本才变)
    build: String,
    cache: Mutex<HashMap<String, Entry>>,
    cache_bytes: usize,
    /// 同一个 key 同时只算一次
    gates: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    memo: Mutex<Memo>,
    /// 大查询的名额
    heavy: Slots,
    /// 全部昵称: (版本, 读的时间, 内容)
    names: Mutex<Option<NamesCache>>,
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
    /// 控制并发登录与阻塞业务工作槽位
    blocking_sem: Arc<Semaphore>,
    login_sem: Arc<Semaphore>,
    /// 前面那个没在 POLY_TRUST_PROXY_CIDRS 里的反向代理(见 spot_proxy)
    proxy: Mutex<Option<IpAddr>>,
}

fn sha(data: &[u8]) -> [u8; 32] {
    let d = Sha256::digest(data);
    let mut out = [0u8; 32];
    out.copy_from_slice(&d);
    out
}

struct HmacKey {
    ipad: Sha256,
    opad: Sha256,
}

impl HmacKey {
    fn new(key: &[u8]) -> Self {
        let mut k = [0u8; 64];
        if key.len() > 64 {
            k[..32].copy_from_slice(&sha(key));
        } else {
            k[..key.len()].copy_from_slice(key);
        }
        let mut ib = [0x36u8; 64];
        let mut ob = [0x5cu8; 64];
        for i in 0..64 {
            ib[i] ^= k[i];
            ob[i] ^= k[i];
        }
        let mut ipad = Sha256::new();
        ipad.update(ib);
        let mut opad = Sha256::new();
        opad.update(ob);
        Self { ipad, opad }
    }

    fn mac(&self, msg: &[u8]) -> [u8; 32] {
        let mut inner = self.ipad.clone();
        inner.update(msg);
        let inner_hash = inner.finalize();
        let mut outer = self.opad.clone();
        outer.update(inner_hash);
        let mut out = [0u8; 32];
        out.copy_from_slice(&outer.finalize());
        out
    }
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    HmacKey::new(key).mac(msg)
}

fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iters: u32) -> [u8; 32] {
    let hmac = HmacKey::new(password);
    let mut block = Vec::with_capacity(salt.len() + 4);
    block.extend_from_slice(salt);
    block.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac.mac(&block);
    let mut out = u;
    for _ in 1..iters.max(1) {
        u = hmac.mac(&u);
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

/// `POLY_ALLOWED_HOSTS`: 逗号分隔的域名(用分号、空格隔开, 外面带引号的也认), 从浏览器地址栏整个复制来的(带 https://、带路径)也认;
/// `*` 或者没写是都放行(None)。
/// 写得不对就报错, 不能悄悄丢掉: 全写错了等于没有限制。`local`: 只监听本机时总是放行本机的几个名字
fn parse_allowed_hosts(raw: &str, local: bool) -> Result<Option<Vec<String>>, String> {
    let mut list = Vec::new();
    let parts = raw.split(|c: char| c.is_whitespace() || ",;，；、".contains(c)).map(|p| p.trim_matches(['"', '\'', '`'])).filter(|p| !p.is_empty());
    for part in parts {
        if part == "*" {
            return Ok(None);
        }
        let bare = part.split_once("://").map(|(_, rest)| rest).unwrap_or(part);
        let host = host_name(bare.split('/').next().unwrap_or(""));
        list.push(host.ok_or_else(|| format!("POLY_ALLOWED_HOSTS 里的 {part:?} 不是域名(要像 poly.example.com 这样写, 多个用逗号隔开; 不想限制就写 *)"))?);
    }
    if local {
        list.extend(["127.0.0.1", "localhost", "[::1]"].map(String::from));
    }
    Ok(if list.is_empty() { None } else { Some(list) })
}

fn build_state(engine: Arc<Engine>, cfg: &WebConfig) -> Result<Arc<State>, String> {
    let allowed_hosts = parse_allowed_hosts(&std::env::var("POLY_ALLOWED_HOSTS").unwrap_or_default(), is_loopback(&cfg.host))?;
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
        load_json_checked::<HashMap<String, i64>>(&sessions_path)
            .unwrap_or_else(|e| {
                crate::log_ts("看板", &format!("读取会话文件失败, 将要求重新登录: {e}"));
                HashMap::new()
            })
            .into_iter()
            .filter(|(_, exp)| *exp > now)
            .collect()
    } else {
        HashMap::new()
    };
    let mut assets = HashMap::new();
    assets.insert("/", Asset::new("text/html; charset=utf-8", INDEX, true));
    assets.insert("/index.html", Asset::new("text/html; charset=utf-8", INDEX, true));
    assets.insert("/app.css", Asset::new("text/css; charset=utf-8", CSS, false));
    assets.insert("/login.css", Asset::new("text/css; charset=utf-8", LOGIN_CSS, false));
    assets.insert("/theme.js", Asset::new("text/javascript; charset=utf-8", JS_THEME, false));
    assets.insert("/js/util.js", Asset::new("text/javascript; charset=utf-8", JS_UTIL, false));
    assets.insert("/js/charts.js", Asset::new("text/javascript; charset=utf-8", JS_CHARTS, false));
    assets.insert("/js/views.js", Asset::new("text/javascript; charset=utf-8", JS_VIEWS, false));
    assets.insert("/js/versus.js", Asset::new("text/javascript; charset=utf-8", JS_VERSUS, false));
    assets.insert("/js/app.js", Asset::new("text/javascript; charset=utf-8", JS_APP, false));
    let mut tags: Vec<&str> = assets.values().map(|a: &Asset| a.etag.as_str()).collect();
    tags.sort_unstable();
    let build = hex::encode(sha(tags.concat().as_bytes()))[..12].to_string();
    let threads = cfg.threads.clamp(2, 64);
    let cache_bytes = cfg.cache_mb.clamp(16, 512) << 20;
    Ok(Arc::new(State {
        engine,
        auth,
        watch_path: cfg.watch_path.clone(),
        remarks_path: cfg.remarks_path.clone(),
        sessions_path,
        files: Mutex::new(()),
        assets,
        build,
        cache: Mutex::new(HashMap::new()),
        cache_bytes,
        gates: Mutex::new(HashMap::new()),
        memo: Mutex::new(Memo::new(cache_bytes)),
        heavy: Slots::new(HEAVY_AT_ONCE),
        names: Mutex::new(None),
        sessions: Mutex::new(sessions),
        login_fails: Mutex::new(HashMap::new()),
        no_round: Mutex::new(HashMap::new()),
        allowed_hosts,
        trusted_proxies,
        force_secure_cookie,
        blocking_sem: Arc::new(Semaphore::new(threads)),
        login_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_LOGINS)),
        proxy: Mutex::new(None),
    }))
}

enum Either<A, B> {
    Left(A),
    Right(B),
}

async fn race2<A, B, FA: Future<Output = A>, FB: Future<Output = B>>(fa: FA, fb: FB) -> Either<A, B> {
    tokio::pin!(fa);
    tokio::pin!(fb);
    std::future::poll_fn(|cx| {
        if let Poll::Ready(v) = fa.as_mut().poll(cx) {
            return Poll::Ready(Either::Left(v));
        }
        if let Poll::Ready(v) = fb.as_mut().poll(cx) {
            return Poll::Ready(Either::Right(v));
        }
        Poll::Pending
    })
    .await
}

async fn wait_shutdown_signal() {
    #[cfg(unix)]
    {
        let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        let term = async {
            if let Some(ref mut s) = sigterm {
                let _ = s.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        let _ = race2(tokio::signal::ctrl_c(), term).await;
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn serve_listener<F: Future<Output = ()>>(listener: TcpListener, state: Arc<State>, shutdown_fut: F) {
    let conn_sem = Arc::new(Semaphore::new(MAX_CONNS));
    let per_ip = Arc::new(PerIp::default());
    let (tx, rx) = watch::channel(false);
    tokio::pin!(shutdown_fut);
    loop {
        match race2(shutdown_fut.as_mut(), listener.accept()).await {
            Either::Left(()) => {
                let _ = tx.send(true);
                break;
            }
            Either::Right(accepted) => {
                let (stream, peer) = match accepted {
                    Ok(v) => v,
                    Err(e) => {
                        crate::log_ts("看板", &format!("accept 瞬态错误(继续监听): {e}"));
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let Ok(permit) = conn_sem.clone().try_acquire_owned() else {
                    drop(stream);
                    continue;
                };
                let ip = canonical_ip(peer.ip());
                let seat = if is_local(ip) || is_trusted_proxy(&state, ip) { None } else { Some(per_ip.enter(rate_limit_ip(ip), MAX_CONNS_PER_IP)) };
                if let Some(None) = seat {
                    drop(stream);
                    continue;
                }
                let _ = stream.set_nodelay(true);
                let sem = conn_sem.clone();
                let conn = serve_conn(stream, state.clone(), peer.ip(), move || sem.available_permits() < MAX_CONNS / 2, rx.clone());
                tokio::spawn(async move {
                    let _held = (permit, seat);
                    conn.await;
                });
            }
        }
    }
    // 等正在发的响应发完
    let _ = timeout(DRAIN, conn_sem.acquire_many(MAX_CONNS as u32)).await;
}

/// 管一条连接, 到它断开或者看板要停了为止。`crowded`: 现在连接是不是太多了
async fn serve_conn<S>(stream: S, st: Arc<State>, peer: IpAddr, crowded: impl Fn() -> bool + Unpin, mut stop: watch::Receiver<bool>)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let stage = Arc::new(Stage::default());
    let io = TokioIo::new(Timed::new(stream, stage.clone(), Waits::default(), crowded));
    let svc = service_fn(move |req: Request<Incoming>| {
        let st = st.clone();
        let busy = stage.begin();
        async move {
            let _busy = busy;
            Ok::<_, std::convert::Infallible>(handle_async(&st, req, Some(peer)).await)
        }
    });
    // 请求头等多久由 Timed 管: hyper 自己的是从"开始等下一个请求"就算, 空着的连接几秒就断了
    let conn = http1::Builder::new().timer(TokioTimer::new()).header_read_timeout(None).keep_alive(true).serve_connection(io, svc);
    tokio::pin!(conn);
    if matches!(race2(conn.as_mut(), stop.changed()).await, Either::Right(_)) {
        conn.as_mut().graceful_shutdown();
        let _ = timeout(DRAIN, conn.as_mut()).await;
    }
}

pub fn serve(engine: Arc<Engine>, cfg: WebConfig) -> Result<(), String> {
    let state = build_state(engine, &cfg)?;
    let shown = if cfg.host == "0.0.0.0" { "127.0.0.1" } else { &cfg.host };
    let started = |port| crate::log_ts("看板", &format!("看板已启动: http://{}/  (Ctrl+C / SIGTERM 退出)", bind_addr(shown, port)));
    serve_until(state, &bind_addr(&cfg.host, cfg.port), cfg.threads, started, wait_shutdown_signal())
}

/// 开网页服务, 一直到 `stop`。`started`: 开始监听了, 告诉它端口
fn serve_until(state: Arc<State>, addr: &str, threads: usize, started: impl FnOnce(u16), stop: impl Future<Output = ()>) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(4)
        .max_blocking_threads(threads.clamp(2, 64) + 12)
        .build()
        .map_err(|e| format!("建不了异步运行时: {e}"))?;
    let engine = state.engine.clone();
    let res = rt.block_on(async move {
        let bound = TcpListener::bind(addr).await.and_then(|l| Ok((l.local_addr()?.port(), l)));
        let (port, listener) = bound.map_err(|e| format!("在 {addr} 上启动不了网页服务: {e}"))?;
        started(port);
        let stop = async move {
            stop.await;
            // 后台同步和网页一起收尾, 不等网页停完才开始; 页面上正在等着重试接口的也马上放手
            engine.shutdown();
        };
        serve_listener(listener, state, stop).await;
        Ok(())
    });
    // 还在算大查询、等接口回话的线程不等了(能拖十几二十秒, 部署平台 10 秒就强杀)。丢下它们没关系:
    // 写缓存都在事务里, 写了一半的下次打开时撤掉; 观察列表、备注是写好了再换名
    rt.shutdown_background();
    res
}

#[derive(Clone)]
struct ReqHead {
    method: Method,
    path: String,
    query: HashMap<String, String>,
    peer: Option<IpAddr>,
    hosts: Vec<String>,
    hosts_bad: bool,
    xff: Vec<String>,
    xfp: Vec<String>,
    origin: Option<String>,
    referer: Option<String>,
    sec_fetch_site: Option<String>,
    cookies: Vec<String>,
    accept_gzip: bool,
    if_none_match: Option<String>,
    content_type: Option<String>,
}

impl ReqHead {
    fn from_req(req: &Request<Incoming>, peer: Option<IpAddr>) -> Self {
        let uri_pq = req.uri().path_and_query().map(|p| p.as_str()).unwrap_or("/");
        let (path, raw_q) = uri_pq.split_once('?').unwrap_or((uri_pq, ""));
        let h = req.headers();
        let mut hosts = Vec::new();
        let mut hosts_bad = false;
        for v in h.get_all(hyper::header::HOST) {
            match v.to_str() {
                Ok(s) => hosts.push(s.to_string()),
                Err(_) => hosts_bad = true,
            }
        }
        let header_list = |name: &'static str| -> Vec<String> {
            h.get_all(name).iter().filter_map(|v| v.to_str().ok().map(String::from)).collect()
        };
        let header_one = |name: HeaderName| -> Option<String> { h.get(name).and_then(|v| v.to_str().ok()).map(String::from) };
        let accept_gzip = h
            .get(hyper::header::ACCEPT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.split(',').any(|p| p.trim().starts_with("gzip")))
            .unwrap_or(false);
        ReqHead {
            method: req.method().clone(),
            path: path.to_string(),
            query: parse_query(raw_q),
            peer,
            hosts,
            hosts_bad,
            xff: header_list("x-forwarded-for"),
            xfp: header_list("x-forwarded-proto"),
            origin: header_one(hyper::header::ORIGIN),
            referer: header_one(hyper::header::REFERER),
            sec_fetch_site: h.get("sec-fetch-site").and_then(|v| v.to_str().ok()).map(String::from),
            cookies: h.get_all(hyper::header::COOKIE).iter().filter_map(|v| v.to_str().ok().map(String::from)).collect(),
            accept_gzip,
            if_none_match: header_one(hyper::header::IF_NONE_MATCH),
            content_type: header_one(hyper::header::CONTENT_TYPE),
        }
    }
}

fn gzip(data: &[u8], level: u32) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::with_capacity(data.len() / 4 + 64), flate2::Compression::new(level));
    let _ = e.write_all(data);
    e.finish().unwrap_or_default()
}

fn gunzip(gz: &[u8]) -> Option<Vec<u8>> {
    let mut d = flate2::read::GzDecoder::new(gz);
    let mut out = Vec::new();
    d.read_to_end(&mut out).ok()?;
    Some(out)
}

fn build_response(secure: bool, status: u16, ctype: &str, body: Bytes, extra: &[(&str, String)]) -> Response<Full<Bytes>> {
    let mut builder = Response::builder()
        .status(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        .header(hyper::header::CONTENT_TYPE, ctype)
        .header(hyper::header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(hyper::header::REFERRER_POLICY, "same-origin")
        .header(hyper::header::X_FRAME_OPTIONS, "DENY");
    if secure {
        builder = builder.header(hyper::header::STRICT_TRANSPORT_SECURITY, "max-age=31536000");
    }
    for (k, v) in extra {
        if let (Ok(kn), Ok(kv)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(v)) {
            builder = builder.header(kn, kv);
        }
    }
    builder.body(Full::new(body)).unwrap_or_else(|_| Response::new(Full::new(Bytes::new())))
}

fn send_gzip_or_plain(secure: bool, accept_gzip: bool, status: u16, ctype: &str, gz: &Bytes, raw_opt: Option<&Bytes>, extra: &[(&str, String)]) -> Response<Full<Bytes>> {
    let mut hs: Vec<(&str, String)> = extra.to_vec();
    hs.push(("Vary", "Accept-Encoding".into()));
    if accept_gzip {
        hs.push(("Content-Encoding", "gzip".into()));
        build_response(secure, status, ctype, gz.clone(), &hs)
    } else if let Some(raw) = raw_opt {
        build_response(secure, status, ctype, raw.clone(), &hs)
    } else {
        let raw = gunzip(gz).unwrap_or_default();
        build_response(secure, status, ctype, Bytes::from(raw), &hs)
    }
}

fn serve_asset(secure: bool, head: &ReqHead, asset: &Asset) -> Response<Full<Bytes>> {
    let mut extra = vec![("Cache-Control", "no-cache".to_string()), ("ETag", asset.etag.clone())];
    if asset.csp {
        extra.push(("Content-Security-Policy", CSP.to_string()));
    }
    if let Some(inm) = &head.if_none_match {
        if inm.split(',').any(|t| t.trim() == asset.etag || t.trim().trim_start_matches("W/") == asset.etag) {
            return build_response(secure, 304, asset.ctype, Bytes::new(), &extra);
        }
    }
    send_gzip_or_plain(secure, head.accept_gzip, 200, asset.ctype, &asset.gz, Some(&asset.raw), &extra)
}

fn json_resp(secure: bool, accept_gzip: bool, status: u16, v: &Value) -> Response<Full<Bytes>> {
    let raw = serde_json::to_vec(v).unwrap_or_default();
    let extra = [("Cache-Control", "no-store".to_string()), ("Vary", "Accept-Encoding".to_string())];
    if raw.len() > 8 * 1024 && accept_gzip {
        let gz = gzip(&raw, crate::out::LEVEL);
        let mut hs = extra.to_vec();
        hs.push(("Content-Encoding", "gzip".into()));
        build_response(secure, status, "application/json; charset=utf-8", Bytes::from(gz), &hs)
    } else {
        build_response(secure, status, "application/json; charset=utf-8", Bytes::from(raw), &extra)
    }
}

fn err_resp(secure: bool, accept_gzip: bool, status: u16, msg: &str) -> Response<Full<Bytes>> {
    json_resp(secure, accept_gzip, status, &json!({"error": msg}))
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

fn cookie(cookies: &[String], name: &str) -> Option<String> {
    for raw in cookies {
        for part in raw.split(';') {
            if let Some((k, v)) = part.trim().split_once('=') {
                if k == name {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

async fn read_body_limit_async(body: Incoming, limit: usize, dur: Duration) -> Result<String, (u16, String)> {
    if body.size_hint().lower() > limit as u64 {
        return Err((413, "请求体太大".into()));
    }
    let collected = match timeout(dur, Limited::new(body, limit).collect()).await {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => {
            if e.is::<LengthLimitError>() {
                return Err((413, "请求体太大".into()));
            }
            return Err(bad("读取请求体失败"));
        }
        Err(_) => return Err((408, "读取请求体超时".into())),
    };
    let bytes = collected.to_bytes();
    if bytes.len() > limit {
        return Err((413, "请求体太大".into()));
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| bad("请求体编码不对"))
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
    // 下划线不合域名的规矩, 但 docker compose 里的服务名常有
    if !host.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-._".contains(&b)) {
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

/// 本机、内网(含运营商级 NAT 的 100.64.0.0/10, Railway 的入口就在这一段)
fn is_local(ip: IpAddr) -> bool {
    match canonical_ip(ip) {
        IpAddr::V4(a) => a.is_loopback() || a.is_private() || a.is_link_local() || (a.octets()[0] == 100 && a.octets()[1] >> 6 == 1),
        IpAddr::V6(a) => a.is_loopback() || a.is_unique_local() || a.is_unicast_link_local(),
    }
}

fn is_trusted_proxy(state: &State, ip: IpAddr) -> bool {
    let ip = canonical_ip(ip);
    state.trusted_proxies.iter().any(|c| c.contains(ip))
}

/// 解析真实客户端 IP: 仅当直连对端在受信任代理网段时, 从右往左读 X-Forwarded-For 取第一个非代理 IP
fn client_ip(state: &State, head: &ReqHead) -> Option<IpAddr> {
    let peer = head.peer.map(canonical_ip)?;
    if !is_trusted_proxy(state, peer) {
        return Some(rate_limit_ip(peer));
    }
    // 全私有链回退离代理最近的那一跳, 绝不采信攻击者可控的最左端伪造值
    let mut nearest = None;
    for part in head.xff.iter().rev().flat_map(|h| h.rsplit(',')) {
        // 有看不懂的一项: 它左边的都可能是别人编的, 不往下看了
        let Some(ip) = forwarded_ip(part) else { break };
        if !is_trusted_proxy(state, ip) {
            return Some(rate_limit_ip(ip));
        }
        nearest.get_or_insert(ip);
    }
    Some(rate_limit_ip(nearest.unwrap_or(peer)))
}

/// X-Forwarded-For 里的一项; 有的代理会带上端口、给 IPv6 加方括号
fn forwarded_ip(part: &str) -> Option<IpAddr> {
    let p = part.trim();
    let ip = p.parse::<IpAddr>().ok().or_else(|| p.parse::<SocketAddr>().ok().map(|a| a.ip()));
    ip.or_else(|| p.strip_prefix('[')?.strip_suffix(']')?.parse().ok()).map(canonical_ip)
}

/// 前面有反向代理(内网转来的、带着真实 IP), 但 POLY_TRUST_PROXY_CIDRS 里没有它: 所有人都算成代理那一个 IP,
/// 别人输错几次密码, 自己也登录不了。记下来, 登录以后页面上提醒。公网直接连进来的不看(这个头谁都能随便写)
fn spot_proxy(state: &State, head: &ReqHead) {
    let Some(peer) = head.peer.map(canonical_ip) else { return };
    if state.auth.is_none() || head.xff.is_empty() || !is_local(peer) || is_trusted_proxy(state, peer) {
        return;
    }
    let mut p = lock(&state.proxy);
    if p.is_none() {
        *p = Some(peer);
        drop(p);
        if let Some(n) = proxy_notice(state) {
            crate::log_ts("看板", &n.text);
        }
    }
}

fn proxy_notice(state: &State) -> Option<Notice> {
    let peer = (*lock(&state.proxy))?;
    let set = match peer {
        IpAddr::V4(a) if a.octets()[0] == 100 => "100.64.0.0/10",
        _ => "private",
    };
    Some(Notice {
        key: "proxy".into(),
        level: "warn",
        text: format!(
            "看板前面有反向代理({peer}), 但 POLY_TRUST_PROXY_CIDRS 里没有它, 现在所有人都算成同一个 IP: 别人输错 {LOGIN_TRIES} 次密码, 你也要等 10 分钟才能登录。\
             在部署平台的环境变量里加上 POLY_TRUST_PROXY_CIDRS={set}, 重启后生效。"
        ),
    })
}

fn is_https(state: &State, head: &ReqHead) -> bool {
    if state.force_secure_cookie {
        return true;
    }
    let trusted = head
        .peer
        .map(|ip| {
            let ip = canonical_ip(ip);
            ip.is_loopback() || is_trusted_proxy(state, ip)
        })
        .unwrap_or(false);
    if !trusted {
        return false;
    }
    head.xfp
        .last()
        .and_then(|v| v.rsplit(',').next())
        .map(|s| s.trim().eq_ignore_ascii_case("https"))
        .unwrap_or(false)
}

fn normalize_authority(authority: &str, default_port: u16) -> String {
    let a = authority.trim().to_ascii_lowercase();
    let suffix = format!(":{default_port}");
    if a.starts_with('[') {
        if let Some(end) = a.find(']') {
            let (base, tail) = a.split_at(end + 1);
            if tail == suffix {
                return base.to_string();
            }
        }
        return a;
    }
    if let Some((host, port)) = a.split_once(':') {
        if port.parse::<u16>().ok() == Some(default_port) {
            return host.to_string();
        }
    }
    a
}

/// 比较 Origin / Referer 的 (scheme, authority) 与当前 Host 和协议是否同源(忽略显式默认端口 :80 / :443)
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
    if !scheme_ok {
        return false;
    }
    let def_port = if scheme.eq_ignore_ascii_case("https") { 443 } else { 80 };
    normalize_authority(authority, def_port) == normalize_authority(host, def_port)
}

/// 从别的网站发过来的写请求不收: 校验 Sec-Fetch-Site、Origin(或回退 Referer)以及协议
fn same_origin(state: &State, head: &ReqHead, host_raw: &str) -> bool {
    if let Some(sfs) = &head.sec_fetch_site {
        let v = sfs.trim().to_ascii_lowercase();
        if v != "same-origin" && v != "none" {
            return false;
        }
    }
    let secure = is_https(state, head);
    if let Some(origin) = &head.origin {
        return origin_matches(origin, host_raw, secure, false);
    }
    if let Some(referer) = &head.referer {
        return origin_matches(referer, host_raw, secure, true);
    }
    true
}

/// 写日志、报错用: 别人发来的内容最多留 200 个字, 换行之类的换掉(不用登录就能发, 不能让日志被刷满、被伪造)
fn clip(s: &str) -> String {
    let mut out: String = s.chars().take(200).map(|c| if c.is_control() { '?' } else { c }).collect();
    if s.chars().nth(200).is_some() {
        out.push('…');
    }
    out
}

fn is_cross_site_fetch(head: &ReqHead) -> bool {
    head.sec_fetch_site
        .as_deref()
        .map(|v| {
            let v = v.trim();
            !v.eq_ignore_ascii_case("same-origin") && !v.eq_ignore_ascii_case("none")
        })
        .unwrap_or(false)
}

/// 观察列表、备注这两个文件的改动时间拼起来(没有这个文件的写 0)
fn lists_stamp(state: &State) -> String {
    let at = |p: &Path| {
        let t = std::fs::metadata(p).and_then(|m| m.modified()).ok();
        t.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis())
    };
    format!("{:x}-{:x}", at(&state.watch_path), at(&state.remarks_path))
}

fn logged_in(state: &State, head: &ReqHead) -> bool {
    let Some(auth) = &state.auth else { return true };
    let Some(token) = cookie(&head.cookies, "poly_session") else { return false };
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

async fn handle_async(state: &Arc<State>, req: Request<Incoming>, peer: Option<IpAddr>) -> Response<Full<Bytes>> {
    let head = ReqHead::from_req(&req, peer);
    let secure = is_https(state, &head);
    spot_proxy(state, &head);
    let (_, body) = req.into_parts();

    if head.path == "/healthz" {
        return build_response(secure, 200, "text/plain", Bytes::from_static(b"ok"), &[]);
    }
    // 数据还在更新吗(给监控用): 停更了回 503, 只写原因代码, 不带别的(不用登录就能看)
    if head.path == "/readyz" {
        let why: Vec<String> = state.engine.notices().into_iter().filter(|n| n.level == "bad").map(|n| n.key).collect();
        let (code, text) = if why.is_empty() { (200, "ok".to_string()) } else { (503, why.join(" ")) };
        return build_response(secure, code, "text/plain", Bytes::from(text), &[("Cache-Control", "no-store".into())]);
    }
    if head.hosts_bad || head.hosts.len() != 1 {
        return build_response(secure, 400, "text/plain; charset=utf-8", Bytes::from("缺少或重复的 Host 头"), &[]);
    }
    let host_raw = head.hosts[0].trim().to_string();
    let Some(host) = host_name(&host_raw) else {
        return build_response(secure, 400, "text/plain; charset=utf-8", Bytes::from("Host 头格式不对"), &[]);
    };
    if let Some(list) = &state.allowed_hosts {
        if !list.contains(&host) {
            let host = clip(&host);
            crate::log_ts("安全", &format!("拒绝未授权 Host 请求: {host}"));
            return build_response(
                secure,
                403,
                "text/plain; charset=utf-8",
                Bytes::from(format!("不认识的 Host: {host}(要从别的域名访问, 设环境变量 POLY_ALLOWED_HOSTS)")),
                &[],
            );
        }
    }
    if head.method == Method::POST && !same_origin(state, &head, &host_raw) {
        crate::log_ts("安全", &format!("拒绝跨站写请求 path={} origin={}", clip(&head.path), clip(head.origin.as_deref().unwrap_or(""))));
        return build_response(secure, 403, "text/plain; charset=utf-8", Bytes::from("不接受从别的网站发来的请求"), &[]);
    }

    // 登录页用的样式、颜色脚本(未登录时也要能读)
    if matches!(head.path.as_str(), "/login.css" | "/theme.js") && head.method == Method::GET {
        if let Some(a) = state.assets.get(head.path.as_str()) {
            return serve_asset(secure, &head, a);
        }
    }

    // 登录
    if head.path == "/login" {
        let login_headers = [("Content-Security-Policy", CSP.to_string()), ("Cache-Control", "no-store".to_string())];
        if head.method == Method::POST {
            if state.auth.is_none() {
                return build_response(secure, 303, "text/plain", Bytes::new(), &[("Location", "/".into())]);
            }
            let ip = client_ip(state, &head);
            let now = Clock::now();
            if let Some(ip) = ip {
                let mut f = lock(&state.login_fails);
                f.retain(|_, (_, at)| now - *at < 600);
                if f.get(&ip).map(|(n, _)| *n >= LOGIN_TRIES).unwrap_or(false) {
                    drop(f);
                    return build_response(
                        secure,
                        429,
                        "text/html; charset=utf-8",
                        Bytes::from(render_login(Some("密码输错太多次了，请 10 分钟后再试"))),
                        &login_headers,
                    );
                }
            }
            let raw = match read_body_limit_async(body, LOGIN_BODY_LIMIT, BODY_READ_TIMEOUT).await {
                Ok(b) => b,
                Err((code, msg)) => return build_response(secure, code, "text/plain; charset=utf-8", Bytes::from(msg), &[]),
            };
            let Ok(permit) = state.login_sem.clone().try_acquire_owned() else {
                return build_response(
                    secure,
                    429,
                    "text/html; charset=utf-8",
                    Bytes::from(render_login(Some("登录请求太频繁，请稍等几秒再试"))),
                    &login_headers,
                );
            };
            let st = state.clone();
            let resp = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                handle_login_blocking(&st, ip, &raw, secure, &login_headers)
            })
            .await;
            return match resp {
                Ok(r) => r,
                Err(_) => build_response(secure, 500, "text/plain; charset=utf-8", Bytes::from("登录处理出错"), &[]),
            };
        }
        // 已经登录了(登录以后按返回、收藏了登录页): 直接进看板, 不再要一遍密码
        if logged_in(state, &head) {
            return build_response(secure, 303, "text/plain", Bytes::new(), &[("Location", "/".into()), ("Cache-Control", "no-store".into())]);
        }
        let msg = if head.query.get("bad").map(String::as_str) == Some("1") {
            Some("密码不对，再试一次")
        } else {
            None
        };
        return build_response(secure, 200, "text/html; charset=utf-8", Bytes::from(render_login(msg)), &login_headers);
    }

    // 退出登录: 仅接受 POST
    if head.path == "/logout" {
        if head.method != Method::POST {
            return build_response(secure, 405, "text/plain; charset=utf-8", Bytes::from("请用 POST 退出登录"), &[("Allow", "POST".into())]);
        }
        let st = state.clone();
        let cookies = head.cookies.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let (Some(auth), Some(token)) = (&st.auth, cookie(&cookies, "poly_session")) {
                let key = auth.session_key(&token);
                // 会话不存在(没登录、随便编的 Cookie)就什么都不用做, 不去写盘
                if !lock(&st.sessions).contains_key(&key) {
                    return;
                }
                let _fg = lock(&st.files);
                let snapshot = {
                    let mut s = lock(&st.sessions);
                    s.remove(&key);
                    s.clone()
                };
                if let Err(e) = save_json(&st.sessions_path, &snapshot) {
                    crate::log_ts("看板", &e);
                }
            }
        })
        .await;
        let sec_flag = if secure { "; Secure" } else { "" };
        return build_response(
            secure,
            303,
            "text/plain",
            Bytes::new(),
            &[
                ("Location", "/login".into()),
                ("Cache-Control", "no-store".into()),
                ("Set-Cookie", format!("poly_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{sec_flag}")),
            ],
        );
    }

    if state.auth.is_some() && !logged_in(state, &head) {
        if head.path.starts_with("/api/") {
            return err_resp(secure, head.accept_gzip, 401, "需要登录");
        }
        return build_response(
            secure,
            303,
            "text/plain",
            Bytes::new(),
            &[("Location", "/login".into()), ("Cache-Control", "no-store".into())],
        );
    }

    if head.method == Method::GET {
        if let Some(a) = state.assets.get(head.path.as_str()) {
            return serve_asset(secure, &head, a);
        }
    }
    if !head.path.starts_with("/api/") {
        return build_response(secure, 404, "text/plain; charset=utf-8", Bytes::from("没有这个页面"), &[]);
    }
    if is_cross_site_fetch(&head) {
        crate::log_ts("安全", &format!("拒绝跨站 API 请求 path={}", clip(&head.path)));
        return err_resp(secure, head.accept_gzip, 403, "不接受跨站接口请求");
    }

    let req_body = if head.method == Method::POST {
        let ctype = head.content_type.as_deref().unwrap_or("").to_ascii_lowercase();
        if !ctype.trim_start().starts_with("application/json") {
            return err_resp(secure, head.accept_gzip, 415, "要用 JSON 发(Content-Type: application/json)");
        }
        let limit = if matches!(head.path.as_str(), "/api/watch" | "/api/remark") { LIST_BODY_LIMIT } else { API_BODY_LIMIT };
        match read_body_limit_async(body, limit, BODY_READ_TIMEOUT).await {
            Ok(b) => Some(b),
            Err((code, msg)) => return err_resp(secure, head.accept_gzip, code, &msg),
        }
    } else {
        None
    };

    let Ok(Ok(permit)) = timeout(BLOCKING_WAIT_TIMEOUT, state.blocking_sem.clone().acquire_owned()).await else {
        let (code, msg) = busy();
        return err_resp(secure, head.accept_gzip, code, &msg);
    };
    let st = state.clone();
    let accept_gz = head.accept_gzip;
    let res = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        match catch_unwind(AssertUnwindSafe(|| api(&st, &head.method, &head.path, &head.query, req_body.as_deref()))) {
            Ok(Ok(Reply::Json(v))) => json_resp(secure, accept_gz, 200, &v),
            Ok(Ok(Reply::Cached(gz))) => send_gzip_or_plain(secure, accept_gz, 200, "application/json; charset=utf-8", &gz, None, &[("Cache-Control", "no-store".into())]),
            Ok(Ok(Reply::Csv(name, body))) => build_response(
                secure,
                200,
                "text/csv; charset=utf-8",
                Bytes::from(body),
                &[
                    ("Content-Disposition", format!("attachment; filename=\"{name}\"")),
                    ("Cache-Control", "no-store".into()),
                ],
            ),
            Ok(Err((code, msg))) => err_resp(secure, accept_gz, code, &msg),
            Err(p) => {
                crate::log_ts("看板", &format!("处理接口 panic 已恢复: {}", crate::sync::panic_text(&*p)));
                err_resp(secure, accept_gz, 500, "服务内部出错，请稍后重试")
            }
        }
    })
    .await;
    match res {
        Ok(r) => r,
        Err(_) => err_resp(secure, accept_gz, 500, "服务内部出错，请稍后重试"),
    }
}

fn handle_login_blocking(state: &State, ip: Option<IpAddr>, raw: &str, secure: bool, login_headers: &[(&str, String)]) -> Response<Full<Bytes>> {
    let Some(auth) = &state.auth else {
        return build_response(secure, 303, "text/plain", Bytes::new(), &[("Location", "/".into())]);
    };
    let now = Clock::now();
    // 原子检查并预扣失败次数, 避免并发请求在 PBKDF2 完成前突破 LOGIN_TRIES 限制
    if let Some(ip) = ip {
        let mut f = lock(&state.login_fails);
        f.retain(|_, (_, at)| now - *at < 600);
        if f.get(&ip).map(|(n, _)| *n >= LOGIN_TRIES).unwrap_or(false) {
            crate::log_ts("安全", &format!("IP {ip} 登录已锁定(429)"));
            return build_response(
                secure,
                429,
                "text/html; charset=utf-8",
                Bytes::from(render_login(Some("密码输错太多次了，请 10 分钟后再试"))),
                login_headers,
            );
        }
        if f.len() >= MAX_LOGIN_FAILS && !f.contains_key(&ip) {
            while f.len() >= MAX_LOGIN_FAILS {
                let Some(old) = f.iter().min_by_key(|(_, (_, at))| *at).map(|(k, _)| *k) else { break };
                f.remove(&old);
            }
        }
        let e = f.entry(ip).or_insert((0, now));
        e.0 += 1;
        e.1 = now;
    }

    let form = parse_query(raw);
    let given = form.get("password").cloned().unwrap_or_default();
    if auth.verify(&given) {
        let token = match random_token() {
            Ok(t) => t,
            Err(e) => {
                crate::log_ts("看板", &format!("生成登录令牌失败: {e}"));
                return build_response(secure, 500, "text/plain; charset=utf-8", Bytes::from("生成登录会话失败，请稍后重试"), &[]);
            }
        };
        if let Some(ip) = ip {
            lock(&state.login_fails).remove(&ip);
        }
        {
            let _fg = lock(&state.files);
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
            if let Err(e) = save_json(&state.sessions_path, &snapshot) {
                crate::log_ts("看板", &e);
            }
        }
        let sec_flag = if secure { "; Secure" } else { "" };
        build_response(
            secure,
            303,
            "text/plain",
            Bytes::new(),
            &[
                ("Location", "/".into()),
                ("Cache-Control", "no-store".into()),
                ("Set-Cookie", format!("poly_session={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={SESSION_SECS}{sec_flag}")),
            ],
        )
    } else {
        if let Some(ip) = ip {
            let cnt = lock(&state.login_fails).get(&ip).map(|(n, _)| *n).unwrap_or(0);
            crate::log_ts("安全", &format!("登录密码错误 ip={ip} 累计={cnt}/{LOGIN_TRIES}"));
        }
        build_response(
            secure,
            303,
            "text/plain",
            Bytes::new(),
            &[("Location", "/login?bad=1".into()), ("Cache-Control", "no-store".into())],
        )
    }
}

enum Reply {
    Json(Value),
    /// 压缩好的 JSON
    Cached(Bytes),
    Csv(String, String),
}

type ApiResult = Result<Reply, (u16, String)>;

fn bad(msg: impl Into<String>) -> (u16, String) {
    (400, msg.into())
}
fn busy() -> (u16, String) {
    (503, "服务忙，请稍后重试".into())
}
fn ise_log(ctx: &str, e: impl std::fmt::Display) -> (u16, String) {
    crate::log_ts("看板", &format!("{ctx}: {e}"));
    (500, "服务内部出错，请稍后重试".into())
}
/// 缓存里没有的一轮: 现问接口, 问到了存进缓存。Polymarket 上没有的是 None, 十分钟内不再去问
fn find_round(state: &State, m: &Market, slug: &str) -> Result<Option<RoundRow>, (u16, String)> {
    let engine = &state.engine;
    let have = || {
        {
            let now = Clock::now();
            let mut none = lock(&state.no_round);
            none.retain(|_, at| now - *at < 600);
            if none.contains_key(slug) {
                return Some(Ok(None));
            }
        }
        store(state).and_then(|st| st.round(slug).map_err(dbe)).transpose().map(|r| r.map(Some))
    };
    if let Some(r) = have() {
        return r;
    }
    // 外层的错是接口没给数据(几秒内不再去问), 里层的是自己读写缓存出错
    let pull = || {
        let Some(r) = engine.client.round_by_slug(slug, &Budget::page()).map_err(|e| e.to_string())? else {
            let mut none = lock(&state.no_round);
            while none.len() >= 1000 {
                let Some(old) = none.iter().min_by_key(|(_, at)| **at).map(|(k, _)| k.clone()) else { break };
                none.remove(&old);
            }
            none.insert(slug.to_string(), Clock::now());
            return Ok(Ok(None));
        };
        let saved = store(state).and_then(|st| {
            st.upsert_rounds(m.key, &[r], &engine.clock).and_then(|_| st.round(slug)).map_err(|e| {
                let full = st.look_only() || crate::store::is_full(&e);
                let r = ise_log("存轮次失败", e);
                if full { (503, "磁盘写满了, 缓存里没有的轮次存不进来, 现在看不了; 给卷扩容或者清出地方就好".into()) } else { r }
            })
        });
        Ok(saved.and_then(|r| r.map(Some).ok_or_else(|| ise_log("存轮次", "存不进缓存"))))
    };
    engine.live.ask(slug, have, pull).map_err(live_err)?
}

/// 单轮页去问接口没问到: 说清楚是接口的问题, 过一会儿再试就行
fn live_err(e: LiveErr) -> (u16, String) {
    match e {
        LiveErr::Busy => (503, "同时在等 Polymarket 接口的页面太多了, 过几秒再试".into()),
        LiveErr::Down(why) => {
            crate::log_ts("看板", &format!("打开单轮页时接口没给数据: {why}"));
            (502, "Polymarket 的接口现在没给这一轮的数据, 过一会儿再试".into())
        }
    }
}
fn dbe(e: rusqlite::Error) -> (u16, String) {
    crate::log_ts("看板", &format!("读缓存出错: {e}"));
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

/// 还能用的结果: 数据没变的(钱包类型、昵称有新的, 过一阵才重新贴), 或者数据变了但刚算出来不久的
fn cache_hit(state: &State, key: &str, fp: &str) -> Option<Bytes> {
    let vers = (state.engine.kinds_ver.load(Ordering::Relaxed), state.engine.names_ver.load(Ordering::Relaxed));
    let mut c = lock(&state.cache);
    let e = c.get_mut(key)?;
    let age = e.made.elapsed();
    let good = e.fp == fp && (e.vers == vers || age < RETAG);
    if !good && age >= (e.took * REUSE_TIMES).min(REUSE_MAX) {
        return None;
    }
    e.used = Instant::now();
    Some(e.gz.clone())
}

/// 大接口的缓存: fp(数据指纹)没变就直接用上次的结果; 同一个 key 同时只算一次。边算边写边压缩, 只留压缩过的
fn cached(state: &State, key: String, fp: String, compute: impl FnOnce(&mut Out) -> Result<(), (u16, String)>) -> ApiResult {
    if let Some(gz) = cache_hit(state, &key, &fp) {
        return Ok(Reply::Cached(gz));
    }
    let g = gate(state, &key);
    let _g = lock(&g);
    if let Some(gz) = cache_hit(state, &key, &fp) {
        return Ok(Reply::Cached(gz));
    }
    let began = Instant::now();
    // 昵称表最多 30 秒重读一次(见 all_names), 记的是读到的那一版, 不是现在最新的
    let names = lock(&state.names).as_ref().map_or(0, |(ver, _, _)| *ver);
    let vers = (state.engine.kinds_ver.load(Ordering::Relaxed), names);
    let kinds = state.engine.wallet_kinds();
    let mut out = Out::new(&kinds);
    compute(&mut out)?;
    let gz = Bytes::from(out.finish().map_err(|e| ise_log("写结果失败", e))?);
    let now = Instant::now();
    if gz.len() <= state.cache_bytes {
        let mut c = lock(&state.cache);
        c.insert(key, Entry { fp, vers, made: now, took: now - began, used: now, gz: gz.clone() });
        let mut total: usize = c.values().map(|e| e.gz.len()).sum();
        while total > state.cache_bytes {
            let Some(oldest) = c.iter().min_by_key(|(_, e)| e.used).map(|(k, _)| k.clone()) else { break };
            total -= c.remove(&oldest).map(|e| e.gz.len()).unwrap_or(0);
        }
    }
    Ok(Reply::Cached(gz))
}

/// 全部昵称(改了才重读, 最多 30 秒一次, 加 gate 防并发惊群)
fn all_names(state: &State, st: &Store) -> Result<Arc<HashMap<String, String>>, (u16, String)> {
    let ver = state.engine.names_ver.load(Ordering::Relaxed);
    let now = Clock::now();
    if let Some((v, at, m)) = lock(&state.names).as_ref() {
        if *v == ver || now - at < 30 {
            return Ok(m.clone());
        }
    }
    let g = gate(state, "all-names");
    let _g = lock(&g);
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

/// 算好的合计: 数据(指纹)没变就接着用, 同一份同时只算一次; 好几天的排队算。`load` 给出内容和大约多少字节
fn summed<T: Any + Send + Sync>(state: &State, key: String, stamp: &str, days: usize, load: impl FnOnce() -> crate::store::Result<(T, usize)>) -> Result<Arc<T>, (u16, String)> {
    if let Some(v) = lock(&state.memo).get(&key, stamp) {
        return Ok(v);
    }
    let g = gate(state, &format!("sum|{key}"));
    let _g = lock(&g);
    if let Some(v) = lock(&state.memo).get(&key, stamp) {
        return Ok(v);
    }
    let slot = match days > HEAVY_DAYS {
        true => Some(state.heavy.take(BLOCKING_WAIT_TIMEOUT).ok_or_else(busy)?),
        false => None,
    };
    let (v, bytes) = load().map_err(dbe)?;
    let v = Arc::new(v);
    lock(&state.memo).put(key, stamp.to_string(), bytes, v.clone());
    if slot.is_some() {
        give_back();
    }
    Ok(v)
}

/// 大查询用过的内存还给系统: 系统的内存分配器自己不急着还, 多看几个日期段就像一直在涨
fn give_back() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: 没有前提条件, 别的线程正在分配内存也可以调用(它自己会加锁)
    unsafe {
        libc::malloc_trim(0);
    }
}

/// 一个市场一段日期的排行榜
fn board_data(state: &State, st: &Store, m: &Market, d1: &str, d2: &str, stamp: &str) -> Result<Arc<Board>, (u16, String)> {
    let days = Clock::days_between(d1, d2).len();
    summed(state, format!("board|{}|{d1}|{d2}", m.key), stamp, days, || {
        let b = Board::load(st, m.key, d1, d2)?;
        let n = b.bytes();
        Ok((b, n))
    })
}

/// 全部市场合起来
fn overall_data(state: &State, st: &Store, d1: &str, d2: &str, stamp: &str) -> Result<Arc<Overall>, (u16, String)> {
    let days = Clock::days_between(d1, d2).len();
    summed(state, format!("overall|{d1}|{d2}"), stamp, days, || {
        let o = Overall::load(st, &state.engine.markets, d1, d2)?;
        let n = o.bytes();
        Ok((o, n))
    })
}

/// 校验读取 JSON 文件: 仅 NotFound 返回默认值, 解析失败或磁盘 I/O 出错返回 Err 防止覆盖原数据
fn load_json_checked<T: for<'de> Deserialize<'de> + Default>(path: &PathBuf) -> Result<T, String> {
    match std::fs::read_to_string(path) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| format!("解析 {} 失败: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(format!("读不了 {}: {e}", path.display())),
    }
}

/// 读取备注名或观察列表(损坏时仅记日志返回空, 写路径务必用 load_json_checked)
fn load_json_lenient<T: for<'de> Deserialize<'de> + Default>(path: &PathBuf) -> T {
    match load_json_checked(path) {
        Ok(v) => v,
        Err(e) => {
            crate::log_ts("看板", &e);
            T::default()
        }
    }
}

/// 原子写 JSON 文件: 随机临时文件名 + create_new + Unix 0600 权限 + sync_all 落盘, 避免符号链接覆盖和崩溃半截损坏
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
    if let Err(e) = f.write_all(data.as_bytes()).and_then(|_| f.flush()).and_then(|_| f.sync_all()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("写不了 {}: {e}", tmp.display()));
    }
    drop(f);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("替换不了 {}: {e}", path.display()));
    }
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            if let Ok(d) = std::fs::File::open(dir) {
                let _ = d.sync_all();
            }
        }
    }
    Ok(())
}

fn remarks(state: &State) -> HashMap<String, String> {
    load_json_lenient(&state.remarks_path)
}
fn watchlist(state: &State) -> Vec<WatchItem> {
    load_json_lenient(&state.watch_path)
}

/// 给 JSON 里每个带 "wallet" 的对象加上钱包类型 "wk"(查过的才有; 见 chain.rs)
fn tag_kinds(v: &mut Value, kinds: &Kinds) {
    match v {
        Value::Object(o) => {
            if let Some(k) = o.get("wallet").and_then(Value::as_str).and_then(|w| kinds.get(w)) {
                o.insert("wk".into(), json!(k));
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

/// 按名字的一部分找人, 最多列几个
const FIND_MAX: usize = 12;

pub fn is_address(s: &str) -> bool {
    s.len() == 42 && s.starts_with("0x") && s[2..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// 地址、备注名、昵称 → 地址。重名的不猜, 把地址列出来自己选
fn resolve_wallet(state: &State, store: &Store, text: &str) -> Result<String, (u16, String)> {
    let t = text.trim();
    if is_address(t) {
        return Ok(t.to_ascii_lowercase());
    }
    let mut hit: Vec<String> = Vec::new();
    if !t.is_empty() {
        let lower = t.to_lowercase();
        hit = remarks(state).into_iter().filter(|(_, n)| n.to_lowercase() == lower).map(|(w, _)| w).collect();
        hit.sort();
        if hit.is_empty() {
            hit = store.wallets_by_name(t, 100).map_err(dbe)?;
        }
    }
    match hit.len() {
        0 => Err(bad(format!("找不到这个地址或名字: {}", clip(t)))),
        1 => Ok(hit.remove(0)),
        n => Err(bad(format!("有 {n} 个地址都叫 {}, 请直接用地址: {}{}", clip(t), hit[..n.min(10)].join("、"), if n > 10 { " ……" } else { "" }))),
    }
}

fn progress(st: &Store, m: &Market, d1: &str, d2: &str) -> Result<Value, (u16, String)> {
    report::progress(st, m, d1, d2, Clock::now()).map_err(|e| ise_log("算进度失败", e))
}

fn stamp_of(p: &Value) -> String {
    p["stamp"].as_str().unwrap_or("").to_string()
}

/// 严格校验轮次链接, 返回这一轮大概的时间(用来挡掉太靠后的)。
/// 按时间戳命名的是 slug 末尾的开盘时间: 不能前导零、不能溢出、对齐市场周期
/// (4 小时、日涨跌按美东时间对齐, 夏令时前后差一小时, 所以最多按 3600 对齐; 股票、股指的 15 分钟 / 1 小时也都对齐);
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
    let align = m.secs.min(3600);
    if start < 1_700_000_000 || start % align != 0 {
        return None;
    }
    Some(start)
}

/// 单轮页的"上一轮 / 下一轮"。按时间戳命名的默认是挨着的那个时段; 那个时段缓存里没有、
/// 而那一天已经列过轮次(说明 Polymarket 上没有: 股票、股指收盘了, 夏令时切换 4 小时 / 日涨跌差一小时),
/// 就用缓存里挨着的那一轮。离线模式只返回缓存里有的; 在线模式也不会为太靠后的未来轮次凭空拼链接(避免点下一轮进 404)。
/// 按日期命名的(日涨跌, 跳过周末、节假日)只能用缓存里挨着的, 没有就是 None
fn round_neighbors(st: &Store, clock: &Clock, m: &Market, row: &crate::store::RoundRow, offline: bool) -> crate::store::Result<(Option<String>, Option<String>)> {
    let near = if m.dated() { markets::DATED_SPAN } else { 5 * 86_400 };
    let now = Clock::now();
    let max_probe = now + m.secs.max(3600);
    let mut out = [None, None];
    for (i, later) in [false, true].into_iter().enumerate() {
        let cached = st.neighbor(m.key, row.start_ts, later, near)?;
        out[i] = if m.dated() || offline {
            cached
        } else {
            let slot = if later { row.end_ts } else { row.start_ts - m.secs };
            let slug = format!("{}-{slot}", m.key);
            if st.round(&slug)?.is_some() {
                Some(slug)
            } else if later && slot > now {
                // 还没开盘的下一轮只在紧邻当前时间且为加密货币时允许现查 Gamma, 避免一路往后翻进未创建的未来轮次 404
                cached.or_else(|| (slot <= max_probe && m.kind == "加密货币").then_some(slug))
            } else if st.day_status(m.key, &clock.day_of(slot), now)?.listed_at > 0 {
                cached
            } else {
                Some(slug)
            }
        };
    }
    let [prev, next] = out;
    Ok((prev, next))
}

fn api(state: &Arc<State>, method: &Method, path: &str, q: &HashMap<String, String>, req_body: Option<&str>) -> ApiResult {
    let engine = &state.engine;
    match (method, path) {
        (&Method::GET, "/api/meta") => Ok(Reply::Json(json!({
            "version": env!("CARGO_PKG_VERSION"),
            // 网页文件的指纹: 开着的页面拿它看是不是旧版; 观察、备注名单的指纹: 在别的设备上改了, 开着的页面跟着改
            "build": state.build,
            "lists": lists_stamp(state),
            "tz": engine.clock.name,
            "today": engine.clock.today(),
            // 以前的日子最早自动补到哪天; 设了只留几天的话是几天(没设是 0)
            "first_day": engine.first_day(),
            "keep_days": engine.keep_days,
            "now": Clock::now(),
            "offline": engine.offline,
            "markets": engine.markets.iter().map(|m| json!({"key": m.key, "label": m.label, "asset": m.asset, "secs": m.secs, "group": m.group, "kind": m.kind, "dated": m.dated()})).collect::<Vec<_>>(),
            "auth": state.auth.is_some(),
            "styles": crate::style::kinds_json(),
        }))),
        (&Method::GET, "/api/status") => {
            let m = market_of(state, q)?;
            let (d1, d2) = span(state, q)?;
            let st = store(state)?;
            let p = progress(&st, m, &d1, &d2)?;
            let all = report::stamp_all(&st, &d1, &d2).map_err(|e| ise_log("算全市场进度失败", e))?;
            // 这个市场有哪天一直列不出轮次: 页面上说一声(别的市场不通不用说)
            let trouble = engine.list_trouble(m.key, &d1, &d2).map(|(since, err)| json!({"since": since, "err": err}));
            let mut now = engine.status();
            now.notices.extend(proxy_notice(state));
            Ok(Reply::Json(json!({"engine": now, "progress": p, "stamp_all": all, "trouble": trouble, "data_version": engine.version.load(Ordering::Relaxed)})))
        }
        (&Method::GET, "/api/board") => {
            let m = market_of(state, q)?;
            let (d1, d2) = span(state, q)?;
            engine.want(Some(m), &d1, &d2);
            let st = store(state)?;
            let p = progress(&st, m, &d1, &d2)?;
            let fp = p.to_string();
            cached(state, format!("board|{}|{d1}|{d2}", m.key), fp, |out| {
                let bd = board_data(state, &st, m, &d1, &d2, &stamp_of(&p))?;
                let names = all_names(state, &st)?;
                let page = bd.json(m, &d1, &d2, &names, &p);
                out.write(&page).map_err(|e| ise_log("写排行榜失败", e))
            })
        }
        (&Method::GET, "/api/overall") => {
            let (d1, d2) = span(state, q)?;
            engine.want(None, &d1, &d2);
            let st = store(state)?;
            let address = match q.get("address").filter(|s| !s.trim().is_empty()) {
                Some(a) => Some(resolve_wallet(state, &st, a)?),
                None => None,
            };
            let stamp = report::stamp_all(&st, &d1, &d2).map_err(|e| ise_log("算全市场进度失败", e))?;
            let key = format!("overall|{d1}|{d2}|{}", address.clone().unwrap_or_default());
            cached(state, key, stamp.clone(), |out| {
                let all = overall_data(state, &st, &d1, &d2, report::data_rev(&stamp))?;
                let names = all_names(state, &st)?;
                let first = engine.first_day();
                let span = Span { from: &d1, to: &d2, first: &first };
                let done = match &address {
                    Some(w) => out.write(&all.one(&st, &engine.markets, span, w, &names, &stamp).map_err(dbe)?),
                    None => {
                        let page = all.json(&st, &engine.markets, span, &names, &stamp).map_err(dbe)?;
                        out.write(&page)
                    }
                };
                done.map_err(|e| ise_log("写全部市场失败", e))
            })
        }
        // 名字只记得一部分: 备注名、昵称里带这几个字的
        (&Method::GET, "/api/find") => {
            let text = q.get("q").map(|s| s.trim()).unwrap_or_default();
            if text.is_empty() {
                return Err(bad("要找什么名字?"));
            }
            let (st, t) = (store(state)?, text.to_lowercase());
            let mut mine: Vec<(String, String)> = remarks(state).into_iter().filter(|(_, n)| n.to_lowercase().contains(&t)).collect();
            mine.sort_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)));
            let ws: Vec<&str> = mine.iter().map(|x| x.0.as_str()).collect();
            let nick = st.names(&ws).map_err(dbe)?;
            let (like, total) = st.names_like(text, FIND_MAX + mine.len()).map_err(dbe)?;
            // 备注名和昵称都带这几个字的只算一次
            let twice = nick.values().filter(|n| n.to_ascii_lowercase().contains(&text.to_ascii_lowercase())).count();
            let rest = like.iter().filter(|(w, _)| !ws.contains(&w.as_str())).map(|(w, n)| json!({"wallet": w, "name": n}));
            let hits: Vec<Value> = ws.iter().map(|w| json!({"wallet": w, "name": nick.get(*w)})).chain(rest).take(FIND_MAX).collect();
            Ok(Reply::Json(json!({"total": total + mine.len() - twice, "hits": hits})))
        }
        (&Method::GET, "/api/address") => {
            let m = market_of(state, q)?;
            let (d1, d2) = span(state, q)?;
            engine.want(Some(m), &d1, &d2);
            let st = store(state)?;
            let text = q.get("wallet").cloned().unwrap_or_default();
            let wallet = resolve_wallet(state, &st, &text)?;
            // 指纹先读、数据后读(下面几个接口也是): 中间正好有新数据时, 页面至多多刷新一次, 不会拿着旧数据配新指纹、再也不刷新
            let p = progress(&st, m, &d1, &d2)?;
            let mut v = report::address(&st, &engine.clock, &wallet, &engine.markets, m, &d1, &d2).map_err(|e| ise_log("算地址页失败", e))?;
            let bd = board_data(state, &st, m, &d1, &d2, &stamp_of(&p))?;
            let at = bd.find(&wallet);
            if let Some(i) = at {
                v["rank"] = json!(i + 1);
                let mt = crate::style::metrics(&bd.rows[i], &bd.days);
                v["style"] = crate::style::detail(&mt, &crate::style::classify(&mt));
            }
            v["of"] = json!(bd.rows.len());
            v["gaps"] = report::gaps(&st, &engine.markets, &d1, &d2, &engine.first_day()).map_err(|e| ise_log("算全市场进度失败", e))?;
            v["remark"] = json!(remarks(state).get(&wallet).cloned().unwrap_or_default());
            v["watched"] = json!(watchlist(state).iter().any(|w| w.wallet == wallet));
            v["progress"] = p;
            let has_w = at.is_some() || st.has_wallet(&wallet).unwrap_or(false);
            // 释放 SQLite 连接后再发起外部 RPC 请求
            drop(st);
            let kinds = if has_w {
                engine.kinds_now(&[wallet.as_str()])
            } else {
                engine.wallet_kinds()
            };
            v["wallet_kind"] = json!(kinds.get(&wallet));
            v["rpc"] = json!(engine.rpc.is_some());
            Ok(Reply::Json(v))
        }
        (&Method::GET, "/api/rounds") => {
            let m = market_of(state, q)?;
            let day = q
                .get("day")
                .or_else(|| q.get("end"))
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| engine.clock.today());
            if !Clock::valid_day(&day) {
                return Err(bad("日期写得不对"));
            }
            engine.want(Some(m), &day, &day);
            let st = store(state)?;
            let p = progress(&st, m, &day, &day)?;
            let mut v = report::rounds_day(&st, m, &day).map_err(|e| ise_log("读轮次失败", e))?;
            v["progress"] = p;
            Ok(Reply::Json(v))
        }
        (&Method::GET, "/api/round") => {
            let slug = q.get("slug").cloned().unwrap_or_default();
            let mk = markets::of_slug(&slug).ok_or_else(|| bad("轮次链接写得不对"))?;
            if !engine.markets.iter().any(|m| m.key == mk.key) {
                return Err(bad(format!("看板没管这个市场: {}", mk.key)));
            }
            // 严格校验链接(时间戳不能溢出、不能前导零、要对齐周期; 日期要对; 不能太靠后)
            let start = parse_round_start(&slug, mk).ok_or_else(|| bad("轮次链接写得不对"))?;
            if start > Clock::now() + 86_400 * 3 {
                return Err(bad("这一轮还早"));
            }
            let st = store(state)?;
            let row = match st.round(&slug).map_err(dbe)? {
                Some(r) => r,
                None if engine.offline => return Err((404, "离线模式，缓存里没有这一轮".into())),
                None => {
                    drop(st);
                    find_round(state, mk, &slug)?.ok_or_else(|| (404, "Polymarket 上没有这一轮".to_string()))?
                }
            };
            let st = store(state)?;
            let saved = if row.fetched { st.tape(&row.slug).map_err(dbe)? } else { None };
            // 离线模式缓存里没有逐笔成交(还没统计、老版本缓存、存的数据坏了): 页面要说清楚, 不能当成"没有成交"
            let mut tape_missing = false;
            let live = match saved.as_deref().and_then(|b| crate::tape::decode(b, row.start_ts)) {
                Some(t) => Arc::new(LiveRound { fills: t.to_fills(&row.slug, &row.condition_id), flaw: String::new() }),
                None if engine.offline => {
                    tape_missing = true;
                    Arc::default()
                }
                None => {
                    drop(st);
                    engine.round_fills(&row).map_err(live_err)?
                }
            };
            let st = store(state)?;
            let mut v = report::round_detail(&st, &row, &live.fills).map_err(|e| ise_log("算单轮明细失败", e))?;
            // 现拉的成交没对上的地方(刚收盘、正在成交时常有)
            v["live_flaw"] = json!(live.flaw);
            let (prev, next) = round_neighbors(&st, &engine.clock, mk, &row, engine.offline).map_err(dbe)?;
            v["prev"] = json!(prev);
            v["next"] = json!(next);
            v["tape_missing"] = json!(tape_missing);
            drop(st);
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
            let ws_ref: Vec<&str> = ws.iter().map(String::as_str).collect();
            tag_kinds(&mut v, &engine.kinds_now(&ws_ref));
            Ok(Reply::Json(v))
        }
        (&Method::GET, "/api/versus") => {
            let st = store(state)?;
            let text = q.get("wallet").cloned().unwrap_or_default();
            let wallet = resolve_wallet(state, &st, &text)?;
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
            engine.want(Some(m), &d1, &d2);
            let p = progress(&st, m, &d1, &d2)?;
            let key = format!("versus|{wallet}|{}|{d1}|{d2}|{}|{lite}", m.key, slug.clone().unwrap_or_default());
            cached(state, key, p.to_string(), |out| {
                let rounds: Vec<_> = st
                    .wallet_rounds(&wallet, &d1, &d2)
                    .map_err(dbe)?
                    .into_iter()
                    .filter(|(r, _, _)| r.market == m.key && slug.as_ref().map(|s| *s == r.slug).unwrap_or(true))
                    .collect();
                let bd = if lite { None } else { Some(board_data(state, &st, m, &d1, &d2, &stamp_of(&p))?) };
                let mut v = crate::versus::analyze(&st, &wallet, &rounds, bd.as_deref(), 3000).map_err(|e| ise_log("算对手方失败", e))?;
                v["market"] = json!(m.key);
                v["from"] = json!(d1);
                v["to"] = json!(d2);
                v["round"] = round.as_ref().map(crate::versus::round_head).unwrap_or(Value::Null);
                v["progress"] = p.clone();
                if v["missing"].as_u64().unwrap_or(0) > 0 {
                    engine.poke();
                }
                out.write(&v).map_err(|e| ise_log("写对手方失败", e))
            })
        }
        (&Method::GET, "/api/watch") => {
            if q.get("brief").map(|s| s == "1").unwrap_or(false) {
                let list: Vec<WatchItem> = load_json_checked(&state.watch_path).map_err(|e| ise_log("读观察列表失败", e))?;
                let wallets: Vec<&str> = list.iter().map(|w| w.wallet.as_str()).collect();
                // 昵称: 快切、入口里认得出是谁。读不到就只给地址, 不影响看名单
                let names = store(state).ok().and_then(|st| st.names(&wallets).ok()).unwrap_or_default();
                return Ok(Reply::Json(json!({"wallets": wallets, "names": names})));
            }
            let (d1, d2) = span(state, q)?;
            let all_markets = q.get("market").map(|s| s == "all").unwrap_or(false);
            let list: Vec<WatchItem> = load_json_checked(&state.watch_path).map_err(|e| ise_log("读观察列表失败", e))?;
            // 一个地址也没有: 不用为它去补全部市场的历史(一天 0.2 GB)
            if !(all_markets && list.is_empty()) {
                engine.want(if all_markets { None } else { Some(market_of(state, q)?) }, &d1, &d2);
            }
            let rem: HashMap<String, String> = load_json_checked(&state.remarks_path).map_err(|e| ise_log("读备注名失败", e))?;
            let st = store(state)?;
            let wallets: Vec<&str> = list.iter().map(|w| w.wallet.as_str()).collect();
            let names = st.names(&wallets).map_err(dbe)?;
            let check_ws: Vec<String> = list
                .iter()
                .filter(|w| st.has_wallet(&w.wallet).unwrap_or(false))
                .map(|w| w.wallet.clone())
                .collect();
            if all_markets {
                let stamp = report::stamp_all(&st, &d1, &d2).map_err(|e| ise_log("算全市场进度失败", e))?;
                let gaps = report::gaps(&st, &engine.markets, &d1, &d2, &engine.first_day()).map_err(|e| ise_log("算全市场进度失败", e))?;
                let mut per = st.wallets_by_market(&wallets, &d1, &d2).map_err(dbe)?;
                // 看板没管的市场不算(和全部市场、地址页一样)
                per.retain(|(k, _)| engine.markets.iter().any(|m| m.key == k));
                drop(st);
                let kinds = if check_ws.is_empty() {
                    engine.wallet_kinds()
                } else {
                    let refs: Vec<&str> = check_ws.iter().map(String::as_str).collect();
                    engine.kinds_now(&refs)
                };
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
                let mut v = json!({"rows": rows, "market": "all", "from": d1, "to": d2, "stamp_all": stamp, "gaps": gaps});
                tag_kinds(&mut v, &kinds);
                return Ok(Reply::Json(v));
            }
            let m = market_of(state, q)?;
            let p = progress(&st, m, &d1, &d2)?;
            let bd = board_data(state, &st, m, &d1, &d2, &stamp_of(&p))?;
            drop(st);
            let kinds = if check_ws.is_empty() {
                engine.wallet_kinds()
            } else {
                let refs: Vec<&str> = check_ws.iter().map(String::as_str).collect();
                engine.kinds_now(&refs)
            };
            let rows: Vec<Value> = list
                .iter()
                .map(|w| {
                    let pos = bd.find(&w.wallet);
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
        (&Method::POST, "/api/watch") => {
            let raw = req_body.ok_or_else(|| bad("缺请求体"))?;
            let body: Value = serde_json::from_str(raw).map_err(|_| bad("要 JSON"))?;
            if let Some(items) = body.get("items").and_then(Value::as_array) {
                if items.is_empty() {
                    return Err(bad("至少提供一个地址"));
                }
                if items.len() > MAX_WATCH {
                    return Err(bad(format!("一次最多导入 {MAX_WATCH} 个地址")));
                }
                let st = store(state)?;
                let mut resolved: Vec<(String, Option<String>)> = Vec::with_capacity(items.len());
                let mut skipped = 0usize;
                for it in items {
                    let text = it.as_str().or_else(|| it.get("wallet").and_then(Value::as_str)).unwrap_or("");
                    let Ok(wallet) = resolve_wallet(state, &st, text) else {
                        skipped += 1;
                        continue;
                    };
                    let note = match it.get("note").and_then(Value::as_str) {
                        Some(s) => {
                            if s.chars().count() > MAX_WATCH_NOTE_CHARS {
                                return Err(bad(format!("观察备注最多 {MAX_WATCH_NOTE_CHARS} 个字")));
                            }
                            Some(s.to_string())
                        }
                        None => None,
                    };
                    resolved.push((wallet, note));
                }
                drop(st);
                if resolved.is_empty() {
                    return Err(bad("没有识别出合法的 0x 地址或昵称"));
                }
                let _g = lock(&state.files);
                let mut list: Vec<WatchItem> = load_json_checked(&state.watch_path).map_err(|e| ise_log("读观察列表失败(已拒绝覆盖)", e))?;
                let mut added = 0usize;
                let mut updated = 0usize;
                let now = Clock::now();
                for (wallet, note) in resolved {
                    if let Some(w) = list.iter_mut().find(|w| w.wallet == wallet) {
                        if let Some(n) = note {
                            if !n.is_empty() && w.note != n {
                                w.note = n;
                                updated += 1;
                            }
                        }
                    } else {
                        if list.len() >= MAX_WATCH {
                            return Err(bad(format!("观察列表最多 {MAX_WATCH} 个地址")));
                        }
                        list.push(WatchItem { wallet, note: note.unwrap_or_default(), added: now });
                        added += 1;
                    }
                }
                save_json(&state.watch_path, &list).map_err(|e| ise_log("保存观察列表失败", e))?;
                return Ok(Reply::Json(json!({"ok": true, "added": added, "updated": updated, "skipped": skipped, "count": list.len()})));
            }
            let st = store(state)?;
            let text = body.get("wallet").and_then(Value::as_str).unwrap_or("");
            let wallet = resolve_wallet(state, &st, text)?;
            drop(st);
            let note_raw = body.get("note").and_then(Value::as_str).unwrap_or("");
            if note_raw.chars().count() > MAX_WATCH_NOTE_CHARS {
                return Err(bad(format!("观察备注最多 {MAX_WATCH_NOTE_CHARS} 个字")));
            }
            let note = note_raw.to_string();
            let yes = |k: &str| body.get(k).and_then(Value::as_bool).unwrap_or(false);
            let _g = lock(&state.files);
            let mut list: Vec<WatchItem> = load_json_checked(&state.watch_path).map_err(|e| ise_log("读观察列表失败(已拒绝覆盖)", e))?;
            let (mut added, before) = (false, list.len());
            if yes("remove") {
                // 备注会跟着删掉。带了 ask 的: 写了备注、又不是页面刚给人看过的那句(seen), 就先不删, 把备注告诉页面, 问过了再来
                // (在这里看而不是让页面自己看: 别的设备上刚写的备注, 开着的旧页面不知道)
                let seen = body.get("seen").and_then(Value::as_str).unwrap_or("");
                if let Some(w) = list.iter().find(|w| w.wallet == wallet && yes("ask") && !w.note.is_empty() && w.note != seen) {
                    return Ok(Reply::Json(json!({"ok": true, "wallet": wallet, "added": false, "removed": false, "note": w.note, "count": before})));
                }
                list.retain(|w| w.wallet != wallet);
            } else if let Some(w) = list.iter_mut().find(|w| w.wallet == wallet) {
                // 没带 note 的不动原来的备注; 带了空的是要清掉
                if body.get("note").is_some() {
                    w.note = note;
                }
            } else {
                if list.len() >= MAX_WATCH {
                    return Err(bad(format!("观察列表最多 {MAX_WATCH} 个地址")));
                }
                list.push(WatchItem { wallet: wallet.clone(), note, added: Clock::now() });
                added = true;
            }
            save_json(&state.watch_path, &list).map_err(|e| ise_log("保存观察列表失败", e))?;
            Ok(Reply::Json(json!({"ok": true, "wallet": wallet, "added": added, "removed": list.len() < before, "count": list.len()})))
        }
        (&Method::GET, "/api/remarks") => {
            let map: HashMap<String, String> = load_json_checked(&state.remarks_path).map_err(|e| ise_log("读备注失败", e))?;
            Ok(Reply::Json(json!(map)))
        }
        (&Method::POST, "/api/remark") => {
            let raw = req_body.ok_or_else(|| bad("缺请求体"))?;
            let body: Value = serde_json::from_str(raw).map_err(|_| bad("要 JSON"))?;
            // 一次存一批(导入观察列表时用): 写得不对的、放不下的跳过, 告诉页面存上几个、没存上几个
            if let Some(items) = body.get("items").and_then(Value::as_array) {
                if items.len() > MAX_REMARKS {
                    return Err(bad(format!("一次最多存 {MAX_REMARKS} 个备注名")));
                }
                let _g = lock(&state.files);
                let mut map: HashMap<String, String> = load_json_checked(&state.remarks_path).map_err(|e| ise_log("读备注失败(已拒绝覆盖)", e))?;
                let (mut saved, mut failed) = (0, 0);
                for it in items {
                    let text = |k: &str| it.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
                    let (wallet, name) = (text("wallet").to_ascii_lowercase(), text("name"));
                    let fits = map.contains_key(&wallet) || map.len() < MAX_REMARKS;
                    if is_address(&wallet) && !name.is_empty() && name.chars().count() <= MAX_REMARK_CHARS && fits {
                        map.insert(wallet, name);
                        saved += 1;
                    } else {
                        failed += 1;
                    }
                }
                if saved > 0 {
                    save_json(&state.remarks_path, &map).map_err(|e| ise_log("保存备注失败", e))?;
                }
                return Ok(Reply::Json(json!({"ok": true, "saved": saved, "failed": failed})));
            }
            let wallet = body.get("wallet").and_then(Value::as_str).unwrap_or("").trim().to_ascii_lowercase();
            if !is_address(&wallet) {
                return Err(bad("地址写得不对(0x 开头 42 位)"));
            }
            let name = body.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if name.chars().count() > MAX_REMARK_CHARS {
                return Err(bad(format!("备注名最多 {MAX_REMARK_CHARS} 个字")));
            }
            let _g = lock(&state.files);
            let mut map: HashMap<String, String> = load_json_checked(&state.remarks_path).map_err(|e| ise_log("读备注失败(已拒绝覆盖)", e))?;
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
        (&Method::GET, "/api/export.csv") => {
            let m = market_of(state, q)?;
            let (d1, d2) = span(state, q)?;
            let st = store(state)?;
            let p = progress(&st, m, &d1, &d2)?;
            let bd = board_data(state, &st, m, &d1, &d2, &stamp_of(&p))?;
            let names = all_names(state, &st)?;
            let rem = remarks(state);
            let kinds = engine.wallet_kinds();
            let mut out = String::from("\u{feff}");
            let now = Clock::now();
            out.push_str(&format!(
                "# Polymarket {} 盈利排行榜 {d1} ~ {d2} (时区 {}); {}; {} {} 导出; 手续费为按费率估算\n",
                m.label,
                engine.clock.name,
                report::progress_text(&p, &engine.clock),
                engine.clock.day_of(now),
                engine.clock.short(now).split(' ').next_back().unwrap_or(""),
            ));
            out.push_str("名次,地址,备注名,昵称,盈亏(USDC),成交额,轮数,赚钱的轮数,胜率,估算手续费,挂单成交额,吃单成交额,盘前成交额,交易类型,钱包类型\n");
            let c2 = report::cents;
            for (i, a) in bd.rows.iter().enumerate() {
                let w = a.wallet.as_str();
                let style = bd.styles[i];
                let win = if a.rounds > 0 { a.wins as f64 * 100.0 / a.rounds as f64 } else { 0.0 };
                out.push_str(&format!(
                    "{},{},{},{},{:.4},{:.2},{},{},{:.1}%,{:.4},{:.2},{:.2},{:.2},{}{},{}\n",
                    i + 1,
                    csv_cell(w),
                    csv_cell(rem.get(w).map(String::as_str).unwrap_or("")),
                    csv_cell(names.get(w).map(String::as_str).unwrap_or("")),
                    report::r4(a.pnl),
                    c2(a.volume),
                    a.rounds,
                    a.wins,
                    if win > 99.9 && win < 100.0 { 99.9 } else { (win * 10.0).round() / 10.0 }, // 没到 100% 的不写成 100.0%
                    report::r4(a.fee),
                    c2(a.maker),
                    c2(a.taker),
                    c2(a.pre_volume()),
                    crate::style::name(style.0),
                    if style.1 == "weak" { "(仅供参考)" } else { "" },
                    crate::chain::name(kinds.get(w).unwrap_or("")),
                ));
            }
            let name = if d1 == d2 { format!("poly-rank-{}-{d2}.csv", m.key) } else { format!("poly-rank-{}-{d1}_{d2}.csv", m.key) };
            Ok(Reply::Csv(name, out))
        }
        (&Method::POST, "/api/poke") => {
            engine.poke();
            Ok(Reply::Json(json!({"ok": true})))
        }
        _ => Err((404, "没有这个接口".into())),
    }
}

/// CSV 一格: 开头是 = + - @ | TAB CR LF 或前导空白后跟公式符号的, 前面加 ' (防表格软件当成公式); 有逗号、引号、换行、分号、制表符的加引号
pub fn csv_cell(s: &str) -> String {
    let formula = s.starts_with(['=', '+', '-', '@', '|', '\t', '\r', '\n']) || s.trim_start().starts_with(['=', '+', '-', '@', '|']);
    let s = if formula { format!("'{s}") } else { s.to_string() };
    if s.contains([',', '"', '\n', '\r', '\t', ';']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s
    }
}

#[cfg(test)]
mod e2e;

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
        assert_eq!(csv_cell("|calc"), "'|calc");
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
        assert!(origin_matches("https://app.example.com:443", "app.example.com", true, false));
        assert!(origin_matches("https://app.example.com", "app.example.com:443", true, false));
        assert!(!origin_matches("https://app.example.com:8443", "app.example.com", true, false));
        assert!(!origin_matches("http://app.example.com", "app.example.com", true, false));
        assert!(!origin_matches("https://evil.com", "app.example.com", true, false));
        assert!(origin_matches("https://app.example.com/board?a=1", "app.example.com", true, true));
        assert!(!origin_matches("https://app.example.com/extra", "app.example.com", true, false));
    }

    #[test]
    fn cidr_and_ipv6_norm() {
        let cidrs = parse_trusted_proxies("private");
        for (ip, local) in [("100.64.1.2", true), ("100.127.255.255", true), ("100.128.0.1", false), ("10.0.0.1", true), ("172.32.0.1", false), ("::ffff:192.168.1.1", true), ("fd12::1", true), ("2001:db8::1", false), ("8.8.8.8", false)] {
            let ip: IpAddr = ip.parse().unwrap();
            assert_eq!((is_local(ip), cidrs.iter().any(|c| c.contains(canonical_ip(ip)))), (local, local), "{ip}");
        }
        assert!(cidrs.iter().any(|c| c.contains(IpAddr::V4(Ipv4Addr::new(100, 64, 1, 2)))));
        assert!(cidrs.iter().any(|c| c.contains(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)))));
        assert!(!cidrs.iter().any(|c| c.contains(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)))));
        let a: IpAddr = "2001:db8:abcd:1234::1".parse().unwrap();
        let b: IpAddr = "2001:db8:abcd:1234:ffff::9".parse().unwrap();
        assert_eq!(rate_limit_ip(a), rate_limit_ip(b));
    }

    #[test]
    fn pbkdf2_matches_rfc_vector() {
        let got = pbkdf2_hmac_sha256(b"password", b"salt", 1);
        assert_eq!(hex::encode(got), "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b");
        let got2 = pbkdf2_hmac_sha256(b"password", b"salt", 2);
        assert_eq!(hex::encode(got2), "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43");
        // 长密钥(> 64B)等价性
        let long_pw = b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef_extra";
        let prehashed = sha(long_pw);
        assert_eq!(pbkdf2_hmac_sha256(long_pw, b"salt", 5), pbkdf2_hmac_sha256(&prehashed, b"salt", 5));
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
        let m5 = markets::find("btc-updown-5m").unwrap();
        assert_eq!(parse_round_start("btc-updown-5m-1796613300", m5), Some(1796613300));
        assert_eq!(parse_round_start("btc-updown-5m-999999999999999999999999", m5), None);
        assert_eq!(parse_round_start("btc-updown-5m-01796613300", m5), None);
        assert_eq!(parse_round_start("btc-updown-5m-1796613301", m5), None);
        let m4h = markets::find("btc-updown-4h").unwrap();
        assert_eq!(parse_round_start("btc-updown-4h-1796619600", m4h), Some(1796619600));
        let m1d = markets::find("sol-updown-1d").unwrap();
        assert_eq!(parse_round_start("sol-updown-1d-1796490000", m1d), Some(1796490000));
        assert_eq!(parse_round_start("sol-updown-1d-1796490001", m1d), None);
    }

    #[test]
    fn gzip_round_trip() {
        let data = b"{\"rows\":[1,2,3,4,5,6,7,8,9]}".repeat(100);
        let z = gzip(&data, 6);
        assert!(z.len() < data.len() / 5);
        assert_eq!(gunzip(&z).unwrap(), data);
    }

    #[test]
    fn tokens_are_random() {
        let a = random_token().unwrap();
        assert_eq!(a.len(), 64);
        assert_ne!(a, random_token().unwrap());
    }

    fn dummy_head(peer: Option<IpAddr>) -> ReqHead {
        ReqHead {
            method: Method::GET,
            path: "/".into(),
            query: HashMap::new(),
            peer,
            hosts: vec!["127.0.0.1:8787".into()],
            hosts_bad: false,
            xff: Vec::new(),
            xfp: Vec::new(),
            origin: None,
            referer: None,
            sec_fetch_site: None,
            cookies: Vec::new(),
            accept_gzip: false,
            if_none_match: None,
            content_type: None,
        }
    }

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn make_test_state(dir: &std::path::Path, password: Option<&str>, trusted: &str) -> Arc<State> {
        let db = dir.join("poly.db");
        let client = Arc::new(crate::api::Client::with_bases("http://127.0.0.1:9", "http://127.0.0.1:9"));
        let clock = Clock::new("Asia/Shanghai").unwrap();
        let mut engine = Engine::new(client, db, clock, markets::ALL.iter().collect(), 1, 1);
        engine.offline = true;
        let engine = Arc::new(engine);
        let cfg = WebConfig {
            host: "127.0.0.1".into(),
            port: 0,
            password: password.map(String::from),
            watch_path: dir.join("watchlist.json"),
            remarks_path: dir.join("remarks.json"),
            threads: 4,
            cache_mb: 32,
        };
        let mut st = build_state(engine, &cfg).unwrap();
        if !trusted.is_empty() {
            Arc::get_mut(&mut st).unwrap().trusted_proxies = parse_trusted_proxies(trusted);
        }
        st
    }

    #[test]
    fn client_ip_rightmost_non_proxy_and_private_fallback() {
        let dir = TempDir(std::env::temp_dir().join(format!("poly_web_ip_{}", std::process::id())));
        std::fs::create_dir_all(&dir.0).unwrap();
        let st = make_test_state(&dir.0, None, "private");
        let mut h = dummy_head(Some("10.0.0.1".parse().unwrap()));
        // 含伪造最左 IP 时取最右非代理跳
        h.xff = vec!["1.2.3.4, 203.0.113.9, 10.0.0.2".into()];
        assert_eq!(client_ip(&st, &h), Some("203.0.113.9".parse().unwrap()));
        // 全私有链回退最右私网跳(不信最左)
        h.xff = vec!["10.0.0.2, 100.64.0.5".into()];
        assert_eq!(client_ip(&st, &h), Some("100.64.0.5".parse().unwrap()));
        // 带端口、方括号的也认; 有一项看不懂, 它左边的就不信了
        h.xff = vec!["203.0.113.9:51234".into()];
        assert_eq!(client_ip(&st, &h), Some("203.0.113.9".parse().unwrap()));
        h.xff = vec!["[2001:db8::7]:443, 10.0.0.2".into()];
        assert_eq!(client_ip(&st, &h), Some("2001:db8::".parse().unwrap()));
        h.xff = vec!["1.2.3.4".into(), "unknown, 10.0.0.3".into()];
        assert_eq!(client_ip(&st, &h), Some("10.0.0.3".parse().unwrap()));
        // 非受信任对端直接用对端 IP
        let h2 = ReqHead { peer: Some("203.0.113.7".parse().unwrap()), xff: vec!["8.8.8.8".into()], ..dummy_head(None) };
        assert_eq!(client_ip(&st, &h2), Some("203.0.113.7".parse().unwrap()));
    }

    /// 前面有反向代理却没设信任网段: 提醒一声; 设好了、公网直连的(头可以随便写)、不要密码的都不提
    #[test]
    fn unlisted_proxy_is_pointed_out() {
        let dir = TempDir(std::env::temp_dir().join(format!("poly_web_proxy_{}", std::process::id())));
        std::fs::create_dir_all(&dir.0).unwrap();
        let from = |peer: &str, xff: bool| ReqHead { xff: if xff { vec!["203.0.113.9".into()] } else { Vec::new() }, ..dummy_head(Some(peer.parse().unwrap())) };
        let st = make_test_state(&dir.0, Some("correct-horse-battery"), "");
        for h in [from("100.64.0.3", false), from("8.8.8.8", true)] {
            spot_proxy(&st, &h);
            assert!(proxy_notice(&st).is_none());
        }
        spot_proxy(&st, &from("100.64.0.3", true));
        spot_proxy(&st, &from("10.0.0.3", true));
        let n = proxy_notice(&st).unwrap();
        assert!(n.level == "warn" && n.text.contains("(100.64.0.3)") && n.text.contains("POLY_TRUST_PROXY_CIDRS=100.64.0.0/10,"), "{}", n.text);
        for st in [make_test_state(&dir.0, Some("correct-horse-battery"), "100.64.0.0/10"), make_test_state(&dir.0, None, "")] {
            spot_proxy(&st, &from("100.64.0.3", true));
            assert!(proxy_notice(&st).is_none());
        }
    }

    #[test]
    fn allowed_hosts_are_checked_at_start() {
        let list = |v: &[&str]| Ok(Some(v.iter().map(|s| s.to_string()).collect()));
        assert_eq!(parse_allowed_hosts("", false), Ok(None));
        assert_eq!(parse_allowed_hosts("a.com, *", true), Ok(None));
        assert_eq!(parse_allowed_hosts(" Poly.Example.com ,https://b.up.railway.app/board?x=1,c.com:8443", false), list(&["poly.example.com", "b.up.railway.app", "c.com"]));
        assert_eq!(parse_allowed_hosts("", true), list(&["127.0.0.1", "localhost", "[::1]"]));
        // 别的隔开方式、外面带引号的(从别处复制来的常有)
        assert_eq!(parse_allowed_hosts("\"a.com\"; b.com c.com，'d.com'\n", false), list(&["a.com", "b.com", "c.com", "d.com"]));
        assert_eq!(parse_allowed_hosts("\"*\"", false), Ok(None));
        assert_eq!(parse_allowed_hosts("my_app:8787", false), list(&["my_app"]));
        for bad in ["https://", "*.example.com", "a.com:port", "例子.com"] {
            assert!(parse_allowed_hosts(&format!("ok.com,{bad}"), false).unwrap_err().contains(bad), "{bad}");
        }
    }

    #[test]
    fn log_text_is_clipped() {
        assert_eq!(clip("a\nb"), "a?b");
        assert_eq!(clip(&"长".repeat(200)).chars().count(), 200);
        assert_eq!(clip(&"长".repeat(5000)), format!("{}…", "长".repeat(200)));
    }

    #[test]
    fn password_length_is_checked_at_start() {
        assert!(AuthSecret::new(&"a".repeat(MAX_PASSWORD_BYTES)).is_ok());
        assert!(AuthSecret::new(&"a".repeat(MAX_PASSWORD_BYTES + 1)).is_err());
    }

    #[test]
    fn is_https_rightmost_xfp_token() {
        let dir = TempDir(std::env::temp_dir().join(format!("poly_web_xfp_{}", std::process::id())));
        std::fs::create_dir_all(&dir.0).unwrap();
        let st = make_test_state(&dir.0, None, "private");
        let mut h = dummy_head(Some("10.0.0.1".parse().unwrap()));
        h.xfp = vec!["http, https".into()];
        assert!(is_https(&st, &h));
        h.xfp = vec!["https, http".into()];
        assert!(!is_https(&st, &h));
        let h2 = ReqHead { peer: Some("203.0.113.7".parse().unwrap()), xfp: vec!["https".into()], ..dummy_head(None) };
        assert!(!is_https(&st, &h2));
    }

    #[test]
    fn pbkdf2_4kb_equivalence() {
        let long_pw = vec![b'a'; 4096];
        let pre = sha(&long_pw);
        assert_eq!(pbkdf2_hmac_sha256(&long_pw, b"salt", 5), pbkdf2_hmac_sha256(&pre, b"salt", 5));
    }

    async fn http_raw(addr: std::net::SocketAddr, req: &str) -> (u16, String, Vec<u8>) {
        let req_bytes = req.as_bytes().to_vec();
        let raw = tokio::task::spawn_blocking(move || {
            let mut s = std::net::TcpStream::connect(addr).unwrap();
            s.write_all(&req_bytes).unwrap();
            let mut buf = Vec::new();
            s.read_to_end(&mut buf).unwrap();
            buf
        })
        .await
        .unwrap();
        let split = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .unwrap_or_else(|| panic!("empty or non-HTTP response ({} bytes): {:?}", raw.len(), String::from_utf8_lossy(&raw)));
        let head = String::from_utf8_lossy(&raw[..split]).to_string();
        let status = head.lines().next().unwrap().split_whitespace().nth(1).unwrap().parse::<u16>().unwrap();
        let body = raw[split + 4..].to_vec();
        (status, head, body)
    }

    #[test]
    fn e2e_http_auth_rate_limit_corruption_validation_and_rounds() {
        let dir = TempDir(std::env::temp_dir().join(format!("poly_web_e2e_{}", std::process::id())));
        std::fs::create_dir_all(&dir.0).unwrap();
        let st = make_test_state(&dir.0, Some("correct-horse-battery"), "");
        // 写入 4h 与 1d 轮次验证 parse_round_start 与 /api/round
        {
            let store = st.engine.open_store().unwrap();
            let c = &st.engine.clock;
            let r4h = crate::api::Round {
                slug: "btc-updown-4h-1796619600".into(),
                event_id: "e4".into(),
                condition_id: "0x4h".into(),
                title: "BTC 4h".into(),
                start_ts: 1796619600,
                end_ts: 1796619600 + 14400,
                pay: Some((1.0, 0.0)),
                closed: true,
                fee_rate: 0.01,
                fee_exp: 1.0,
                volume: 100.0,
                token_up: "1".into(),
                token_down: "2".into(),
            };
            let r1d = crate::api::Round {
                slug: "sol-updown-1d-1796490000".into(),
                event_id: "e1".into(),
                condition_id: "0x1d".into(),
                title: "SOL 1d".into(),
                start_ts: 1796490000,
                end_ts: 1796490000 + 86400,
                pay: Some((0.0, 1.0)),
                closed: true,
                fee_rate: 0.01,
                fee_exp: 1.0,
                volume: 200.0,
                token_up: "3".into(),
                token_down: "4".into(),
            };
            store.upsert_rounds("btc-updown-4h", &[r4h], c).unwrap();
            store.upsert_rounds("sol-updown-1d", &[r1d], c).unwrap();
            let nick = |n: char, name: &str| (format!("0x{}", n.to_string().repeat(40)), name.to_string());
            let names = HashMap::from([nick('1', "Aardvark"), nick('3', "kaas"), nick('4', "bob")]);
            store.save_round("btc-updown-4h-1796619600", (1.0, 0.0), &[], 0, &names, &crate::tape::encode(&[], 1796619600)).unwrap();
            store.save_round("sol-updown-1d-1796490000", (0.0, 1.0), &[], 0, &HashMap::new(), &crate::tape::encode(&[], 1796490000)).unwrap();
        }
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().worker_threads(2).build().unwrap();
        rt.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (tx_stop, rx_stop) = tokio::sync::oneshot::channel::<()>();
            let srv = tokio::spawn(serve_listener(listener, st.clone(), async move {
                let _ = rx_stop.await;
            }));

            // 1. /healthz 无需登录
            let (code, _, body) = http_raw(addr, &format!("GET /healthz HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")).await;
            assert_eq!(code, 200);
            assert_eq!(body, b"ok");
            // /readyz 也不用登录: 停更了是 503 加原因代码, /healthz 不受影响
            let get = |path: &str| format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
            let (code, _, body) = http_raw(addr, &get("/readyz")).await;
            assert_eq!((code, body.as_slice()), (200, b"ok".as_slice()));
            st.engine.fake_stall(true);
            let (code, _, body) = http_raw(addr, &get("/readyz")).await;
            assert_eq!((code, body.as_slice()), (503, b"tz".as_slice()));
            assert_eq!(http_raw(addr, &get("/healthz")).await.0, 200);
            st.engine.fake_stall(false);

            // 登录页要用的样式、颜色脚本不用登录; 别的脚本要
            for (path, want) in [("/login.css", 200), ("/theme.js", 200), ("/js/app.js", 303)] {
                assert_eq!(http_raw(addr, &get(path)).await.0, want, "{path}");
            }
            assert_eq!(http_raw(addr, &get("/login")).await.0, 200);

            // 2. 未登录访问 /api/meta 返回 401
            let (code, _, _) = http_raw(addr, &format!("GET /api/meta HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")).await;
            assert_eq!(code, 401);

            // 3. 正确密码登录获取 cookie
            let login_body = "password=correct-horse-battery";
            let (code, head, _) = http_raw(
                addr,
                &format!(
                    "POST /login HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{login_body}",
                    login_body.len()
                ),
            )
            .await;
            assert_eq!(code, 303);
            let set_cookie = head.lines().find(|l| l.to_ascii_lowercase().starts_with("set-cookie:")).unwrap();
            let cookie_val = set_cookie.split(':').nth(1).unwrap().split(';').next().unwrap().trim().to_string();

            // 4. 登录态接口、40 字符备注校验、watch?brief=1、批量导入与 4h/1d round 接口
            let (code, _, meta_body) = http_raw(addr, &format!("GET /api/meta HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie_val}\r\nConnection: close\r\n\r\n")).await;
            assert_eq!(code, 200);
            let meta_json: Value = serde_json::from_slice(&meta_body).unwrap();
            assert_eq!(meta_json["offline"], json!(true));
            assert_eq!((&meta_json["keep_days"], &meta_json["first_day"]), (&json!(0), &json!(st.engine.first_day())));
            // 开着的旧页面靠它们知道看板更新过了、名单在别处改过了
            assert_eq!((meta_json["build"].as_str().unwrap().len(), &meta_json["build"]), (12, &json!(st.build)));
            let no_lists = lists_stamp(&st);
            assert_eq!(meta_json["lists"], json!(no_lists));
            // 已经登录的再打开登录页(收藏的是它): 直接进看板
            let (code, head, _) = http_raw(addr, &format!("GET /login HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie_val}\r\nConnection: close\r\n\r\n")).await;
            assert_eq!((code, head.to_ascii_lowercase().contains("\r\nlocation: /\r\n")), (303, true), "{head}");
            // 观察列表是空的: 看一眼近 30 天不会去补全部市场的历史; 有地址了才补
            let watch30 = format!("GET /api/watch?market=all&days=30 HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie_val}\r\nConnection: close\r\n\r\n");
            let before = st.engine.days().len();
            assert_eq!((http_raw(addr, &watch30).await.0, st.engine.days().len()), (200, before));

            let w = "0x06bb7ab6b096f703af44ddfd2213bc847689e63b";
            let w2 = "0x1111111111111111111111111111111111111111";
            let bad_rem = json!({"wallet": w, "name": "a".repeat(41)}).to_string();
            let (code, _, _) = http_raw(
                addr,
                &format!(
                    "POST /api/remark HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nCookie: {cookie_val}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{bad_rem}",
                    bad_rem.len()
                ),
            )
            .await;
            assert_eq!(code, 400);

            let ok_rem = json!({"wallet": w, "name": "a".repeat(40)}).to_string();
            let (code, _, _) = http_raw(
                addr,
                &format!(
                    "POST /api/remark HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nCookie: {cookie_val}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ok_rem}",
                    ok_rem.len()
                ),
            )
            .await;
            assert_eq!(code, 200);

            let add_watch = json!({"wallet": w, "note": "n"}).to_string();
            let (code, _, _) = http_raw(
                addr,
                &format!(
                    "POST /api/watch HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nCookie: {cookie_val}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{add_watch}",
                    add_watch.len()
                ),
            )
            .await;
            assert_eq!(code, 200);

            let batch_watch = json!({"items": [{"wallet": w, "note": "n2"}, {"wallet": w2, "note": "batch"}, {"wallet": "not-an-addr"}]}).to_string();
            let (code, _, batch_body) = http_raw(
                addr,
                &format!(
                    "POST /api/watch HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nCookie: {cookie_val}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{batch_watch}",
                    batch_watch.len()
                ),
            )
            .await;
            assert_eq!(code, 200);
            let batch_json: Value = serde_json::from_slice(&batch_body).unwrap();
            assert_eq!(batch_json["added"], json!(1));
            assert_eq!(batch_json["updated"], json!(1));
            assert_eq!(batch_json["skipped"], json!(1));
            assert_eq!(batch_json["count"], json!(2));

            let (code, _, brief_body) = http_raw(
                addr,
                &format!("GET /api/watch?brief=1 HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie_val}\r\nConnection: close\r\n\r\n"),
            )
            .await;
            assert_eq!(code, 200);
            let brief_json: Value = serde_json::from_slice(&brief_body).unwrap();
            assert_eq!(brief_json["wallets"], json!([w, w2]));
            assert_ne!(lists_stamp(&st), no_lists);
            assert_eq!((http_raw(addr, &watch30).await.0, st.engine.days().len()), (200, 30));
            // 名单带上昵称(没有昵称的不带); 按名字的一部分找人: 备注名在前, 备注名、昵称都对上的只算一次
            assert_eq!(brief_json["names"], json!({w2: "Aardvark"}));
            let get = |path: &str| {
                let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie_val}\r\nConnection: close\r\n\r\n");
                async move {
                    let (code, _, body) = http_raw(addr, &req).await;
                    (code, serde_json::from_slice::<Value>(&body).unwrap())
                }
            };
            let w3 = "0x3333333333333333333333333333333333333333";
            let (code, v) = get("/api/find?q=AA").await;
            assert_eq!((code, &v), (200, &json!({"total": 3, "hits": [{"wallet": w, "name": null}, {"wallet": w2, "name": "Aardvark"}, {"wallet": w3, "name": "kaas"}]})));
            let (_, v) = get("/api/find?q=%E6%B2%A1%E6%9C%89").await;
            assert_eq!(v, json!({"total": 0, "hits": []}));
            assert_eq!(get("/api/find?q=%20").await.0, 400);
            assert_eq!(get("/api/find").await.0, 400);

            let post = |path: &str, body: String| {
                let req = format!(
                    "POST {path} HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nCookie: {cookie_val}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                async move {
                    let (code, _, body) = http_raw(addr, &req).await;
                    (code, serde_json::from_slice::<Value>(&body).unwrap())
                }
            };
            let notes = || std::fs::read_to_string(&st.watch_path).map(|t| serde_json::from_str::<Vec<WatchItem>>(&t).unwrap().into_iter().map(|w| w.note).collect::<Vec<_>>()).unwrap();
            // 已经在列表里的再加一次: 没带备注的不动原来的备注; 明说要清掉的才清
            let (code, v) = post("/api/watch", json!({"wallet": w}).to_string()).await;
            assert_eq!((code, &v["added"], notes()), (200, &json!(false), vec!["n2".to_string(), "batch".into()]));
            // 取消观察带 ask 的: 写了备注的先不删, 把备注给回来; 没写的直接删
            let (_, v) = post("/api/watch", json!({"wallet": w, "remove": true, "ask": true}).to_string()).await;
            assert_eq!((&v["removed"], &v["note"], &v["count"], notes().len()), (&json!(false), &json!("n2"), &json!(2), 2));
            // 问的时候给人看的是旧备注(别处刚改过): 也先不删, 给现在的
            let (_, v) = post("/api/watch", json!({"wallet": w, "remove": true, "ask": true, "seen": "n1"}).to_string()).await;
            assert_eq!((&v["removed"], &v["note"], notes().len()), (&json!(false), &json!("n2"), 2));
            let (_, v) = post("/api/watch", json!({"wallet": w, "note": ""}).to_string()).await;
            assert_eq!((&v["added"], notes()), (&json!(false), vec![String::new(), "batch".into()]));
            let (_, v) = post("/api/watch", json!({"wallet": w, "remove": true, "ask": true}).to_string()).await;
            assert_eq!((&v["removed"], &v["count"], notes()), (&json!(true), &json!(1), vec!["batch".to_string()]));
            // 看过的就是现在这句: 删
            let (_, v) = post("/api/watch", json!({"wallet": w2, "remove": true, "ask": true, "seen": "batch"}).to_string()).await;
            assert_eq!((&v["removed"], &v["note"], &v["count"]), (&json!(true), &Value::Null, &json!(0)));
            post("/api/watch", json!({"wallet": w2, "note": "batch"}).to_string()).await;
            let (_, v) = post("/api/watch", json!({"wallet": w}).to_string()).await;
            assert_eq!((&v["added"], &v["count"]), (&json!(true), &json!(2)));
            // 一次存一批备注名: 不对的跳过, 说清楚存上几个
            let rems = json!({"items": [{"wallet": w, "name": "甲"}, {"wallet": w2.to_uppercase().replace("0X", "0x"), "name": " 乙 "}, {"wallet": "0x12", "name": "丙"}, {"wallet": w, "name": "长".repeat(41)}]});
            assert_eq!(post("/api/remark", rems.to_string()).await, (200, json!({"ok": true, "saved": 2, "failed": 2})));
            assert_eq!(remarks(&st), HashMap::from([(w.to_string(), "甲".to_string()), (w2.to_string(), "乙".to_string())]));
            // 名单可以很长(超过 64 KB), 别的接口不行
            let many: Vec<Value> = (0..1500).map(|i| json!({"wallet": format!("0x{i:040x}"), "note": "很长的备注".repeat(8)})).collect();
            let many = json!({"items": many}).to_string();
            assert!(many.len() > 3 * API_BODY_LIMIT);
            let (code, v) = post("/api/watch", many.clone()).await;
            assert_eq!((code, &v["added"], &v["count"]), (200, &json!(1500), &json!(1502)));
            assert_eq!(post("/api/poke", many).await.0, 413);

            for slug in ["btc-updown-4h-1796619600", "sol-updown-1d-1796490000"] {
                let (code, _, _) = http_raw(
                    addr,
                    &format!("GET /api/round?slug={slug} HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie_val}\r\nConnection: close\r\n\r\n"),
                )
                .await;
                assert_eq!(code, 200, "slug={slug}");
            }

            // 没统计完的要说: 全部市场里 110 个市场这一天都没列过轮次
            let get_json = |path: String| {
                let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie_val}\r\nConnection: close\r\n\r\n");
                async move {
                    let (code, _, body) = http_raw(addr, &req).await;
                    assert_eq!(code, 200);
                    serde_json::from_slice::<Value>(&body).unwrap()
                }
            };
            let all = markets::ALL.len();
            let v = get_json("/api/watch?market=all&days=3".into()).await;
            assert_eq!(v["gaps"], json!({"markets": all, "rounds": 0, "days": all * 3}));
            assert!(v["rows"][0]["pnl"].is_null());
            let v = get_json(format!("/api/address?wallet={w}&days=1")).await;
            assert_eq!(v["gaps"]["days"], json!(all));

            // 没登录、随便编个 Cookie 退出登录: 照样跳去登录页, 但不碰会话文件; 真登录过的才写
            let saved = || std::fs::metadata(&st.sessions_path).unwrap().modified().unwrap();
            let logout = |cookie: &str| format!("POST /logout HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nCookie: {cookie}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let before = saved();
            for fake in ["poly_session=abc", "x=1"] {
                assert_eq!(http_raw(addr, &logout(fake)).await.0, 303);
            }
            assert_eq!(saved(), before);

            // 5. 损坏 JSON 返回 500 且不覆盖原文件
            std::fs::write(&st.remarks_path, "{broken").unwrap();
            let (code, _, _) = http_raw(
                addr,
                &format!("GET /api/remarks HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie_val}\r\nConnection: close\r\n\r\n"),
            )
            .await;
            assert_eq!(code, 500);
            assert_eq!(std::fs::read_to_string(&st.remarks_path).unwrap(), "{broken");

            // 6. 同一个 IP 输错 8 次就锁 10 分钟: 前 8 次说密码不对, 之后连对的密码也不收
            let login = |pw: &str| {
                let body = format!("password={pw}");
                format!("POST /login HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
            };
            for i in 0..LOGIN_TRIES {
                let (code, head, _) = http_raw(addr, &login("wrong-guess")).await;
                assert!(code == 303 && head.to_ascii_lowercase().contains("location: /login?bad=1"), "第 {i} 次: {code}");
            }
            for pw in ["wrong-guess", "correct-horse-battery"] {
                let (code, _, body) = http_raw(addr, &login(pw)).await;
                assert!(code == 429 && String::from_utf8_lossy(&body).contains("密码输错太多次了"), "{pw}: {code}");
            }
            // 同时来一批也一样: 先占次数再对密码, 不会多放过去一个
            lock(&st.login_fails).clear();
            let futs: Vec<_> = (0..16).map(|_| tokio::spawn({ let req = login("wrong-guess"); async move { http_raw(addr, &req).await.0 } })).collect();
            let mut tried = 0;
            for f in futs {
                tried += (f.await.unwrap() == 303) as u32;
            }
            assert!((1..=LOGIN_TRIES).contains(&tried), "同时来的 16 个里有 {tried} 个真的去对了密码");

            // 7. 退出登录: 会话删掉、存盘, 原来的 Cookie 不能再用
            assert_eq!(http_raw(addr, &logout(&cookie_val)).await.0, 303);
            assert!(saved() > before);
            let (code, _, _) = http_raw(addr, &format!("GET /api/meta HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie_val}\r\nConnection: close\r\n\r\n")).await;
            assert_eq!(code, 401);

            let _ = tx_stop.send(());
            srv.await.unwrap();
        });
    }

    #[test]
    fn round_neighbors_respects_offline_and_future_bound() {
        let dir = std::env::temp_dir().join(format!("poly-nb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let clock = Clock::new("Asia/Shanghai").unwrap();
        let st = Store::open(&dir.join("nb.sqlite3"), &clock).unwrap();
        let m = markets::find("btc-updown-1d").unwrap();
        let now = Clock::now();
        let base = (now / 3600) * 3600 + 86_400; // tomorrow (> now + 1h, next slot > now + 24h)
        let r_fut = crate::api::Round {
            slug: format!("btc-updown-1d-{base}"),
            event_id: "ef".into(),
            condition_id: "0xfut".into(),
            title: "BTC 1d future".into(),
            start_ts: base,
            end_ts: base + 86_400,
            pay: None,
            closed: false,
            fee_rate: 0.01,
            fee_exp: 1.0,
            volume: 0.0,
            token_up: "1".into(),
            token_down: "2".into(),
        };
        st.upsert_rounds(m.key, &[r_fut], &clock).unwrap();
        let row = st.round(&format!("btc-updown-1d-{base}")).unwrap().unwrap();
        // 离线模式只返回缓存里存在的邻居
        let (p_off, n_off) = round_neighbors(&st, &clock, m, &row, true).unwrap();
        assert_eq!(p_off, None);
        assert_eq!(n_off, None);
        // 在线模式也不为超过 max_probe 的未来轮次凭空拼 next slug(避免点下一轮 404)
        let (p_on, n_on) = round_neighbors(&st, &clock, m, &row, false).unwrap();
        assert!(p_on.is_some());
        assert_eq!(n_on, None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
