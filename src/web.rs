//! 网页看板: 一个小 HTTP 服务, 页面文件打在程序里; 数据接口都在 `/api/` 下面, 返回 JSON。

use std::collections::HashMap;
use std::io::Read;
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
use crate::store::Store;
use crate::sync::Engine;

const INDEX: &str = include_str!("../web/index.html");
const LOGIN: &str = include_str!("../web/login.html");
const CSS: &str = include_str!("../web/app.css");
const JS_UTIL: &str = include_str!("../web/js/util.js");
const JS_CHARTS: &str = include_str!("../web/js/charts.js");
const JS_VIEWS: &str = include_str!("../web/js/views.js");
const JS_VERSUS: &str = include_str!("../web/js/versus.js");
const JS_APP: &str = include_str!("../web/js/app.js");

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

struct State {
    engine: Arc<Engine>,
    session: Option<String>,
    password_hash: Option<[u8; 32]>,
    watch_path: PathBuf,
    remarks_path: PathBuf,
    files: Mutex<()>,
    cache: Mutex<HashMap<String, (u64, i64, Arc<String>)>>,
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

pub fn serve(engine: Arc<Engine>, cfg: WebConfig) -> Result<(), String> {
    let addr = format!("{}:{}", cfg.host, cfg.port);
    let server = Server::http(&addr).map_err(|e| format!("在 {addr} 上启动不了网页服务: {e}"))?;
    let state = Arc::new(State {
        engine,
        session: cfg.password.as_ref().map(|p| hex::encode(sha(&format!("poly-session:{p}")))),
        password_hash: cfg.password.as_ref().map(|p| sha(p)),
        watch_path: cfg.watch_path,
        remarks_path: cfg.remarks_path,
        files: Mutex::new(()),
        cache: Mutex::new(HashMap::new()),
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
                Ok(req) => handle(&state, req),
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

fn respond(req: Request, status: u16, ctype: &str, body: impl Into<Vec<u8>>, extra: &[(&str, String)]) {
    let mut resp = Response::from_data(body.into()).with_status_code(status).with_header(header("Content-Type", ctype));
    resp.add_header(header("X-Content-Type-Options", "nosniff"));
    resp.add_header(header("Referrer-Policy", "same-origin"));
    for (k, v) in extra {
        resp.add_header(header(k, v));
    }
    let _ = req.respond(resp);
}

fn json_resp(req: Request, status: u16, v: &Value) {
    respond(req, status, "application/json; charset=utf-8", v.to_string(), &[("Cache-Control", "no-store".into())]);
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

fn handle(state: &Arc<State>, mut req: Request) {
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((url.as_str(), ""));
    let path = path.to_string();
    let q = parse_query(query);
    let method = req.method().clone();

    // 登录
    if path == "/login" {
        if method == Method::Post {
            let body = read_body(&mut req);
            let form = parse_query(&body);
            let given = form.get("password").cloned().unwrap_or_default();
            let ok = match &state.password_hash {
                Some(h) => ct_eq(&sha(&given), h),
                None => true,
            };
            if ok {
                let token = state.session.clone().unwrap_or_default();
                respond(req, 303, "text/plain", "", &[
                    ("Location", "/".into()),
                    ("Set-Cookie", format!("poly_session={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000")),
                ]);
            } else {
                std::thread::sleep(std::time::Duration::from_millis(800));
                respond(req, 303, "text/plain", "", &[("Location", "/login?bad=1".into())]);
            }
            return;
        }
        respond(req, 200, "text/html; charset=utf-8", LOGIN, &[]);
        return;
    }
    if path == "/logout" {
        respond(req, 303, "text/plain", "", &[
            ("Location", "/login".into()),
            ("Set-Cookie", "poly_session=; Path=/; HttpOnly; Max-Age=0".into()),
        ]);
        return;
    }
    if path == "/healthz" {
        respond(req, 200, "text/plain", "ok", &[]);
        return;
    }
    if let Some(token) = &state.session {
        let ok = cookie(&req, "poly_session").map(|c| ct_eq(c.as_bytes(), token.as_bytes())).unwrap_or(false);
        if !ok {
            if path.starts_with("/api/") {
                err(req, 401, "需要登录");
            } else {
                respond(req, 303, "text/plain", "", &[("Location", "/login".into())]);
            }
            return;
        }
    }
    let asset = |req: Request, ctype: &str, body: &'static str| {
        respond(req, 200, ctype, body, &[("Cache-Control", "no-cache".into())]);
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
    let result = api(state, &mut req, &method, &path, &q);
    match result {
        Ok(Reply::Json(v)) => json_resp(req, 200, &v),
        Ok(Reply::Raw(s)) => respond(req, 200, "application/json; charset=utf-8", s.as_bytes().to_vec(), &[("Cache-Control", "no-store".into())]),
        Ok(Reply::Csv(name, body)) => respond(req, 200, "text/csv; charset=utf-8", body, &[
            ("Content-Disposition", format!("attachment; filename=\"{name}\"")),
        ]),
        Err((code, msg)) => err(req, code, &msg),
    }
}

enum Reply {
    Json(Value),
    Raw(Arc<String>),
    Csv(String, String),
}

type ApiResult = Result<Reply, (u16, String)>;

fn bad(msg: impl Into<String>) -> (u16, String) {
    (400, msg.into())
}
fn ise(msg: impl Into<String>) -> (u16, String) {
    (500, msg.into())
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

fn store(state: &State) -> Result<Store, (u16, String)> {
    state.engine.open_store().map_err(ise)
}

/// 同一个请求, 数据没变(或者 10 秒内)就用上次算好的
fn cached(state: &State, key: String, compute: impl FnOnce() -> Result<Value, (u16, String)>) -> ApiResult {
    let ver = state.engine.version.load(Ordering::Relaxed);
    let now = Clock::now();
    if let Some((v, at, body)) = state.cache.lock().unwrap().get(&key) {
        if *v == ver || now - at < 10 {
            return Ok(Reply::Raw(body.clone()));
        }
    }
    let v = compute()?;
    let body = Arc::new(v.to_string());
    let mut c = state.cache.lock().unwrap();
    if c.len() > 200 {
        c.retain(|_, (_, at, _)| now - *at < 120);
    }
    c.insert(key, (ver, now, body.clone()));
    Ok(Reply::Raw(body))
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

fn api(state: &Arc<State>, req: &mut Request, method: &Method, path: &str, q: &HashMap<String, String>) -> ApiResult {
    let engine = &state.engine;
    match (method, path) {
        (Method::Get, "/api/meta") => Ok(Reply::Json(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "tz": engine.clock.name,
            "today": engine.clock.today(),
            "now": Clock::now(),
            "markets": engine.markets.iter().map(|m| json!({"key": m.key, "label": m.label, "asset": m.asset, "secs": m.secs, "group": m.group, "per_day": m.per_day()})).collect::<Vec<_>>(),
            "auth": state.session.is_some(),
            "styles": crate::style::kinds_json(),
        }))),
        (Method::Get, "/api/status") => {
            let m = market_of(state, q)?;
            let (d1, d2) = span(state, q)?;
            let st = store(state)?;
            let p = report::progress(&st, m, &d1, &d2, Clock::now()).map_err(ise)?;
            let all = report::stamp_all(&st, &d1, &d2).map_err(ise)?;
            Ok(Reply::Json(json!({"engine": engine.status(), "progress": p, "stamp_all": all, "data_version": engine.version.load(Ordering::Relaxed)})))
        }
        (Method::Get, "/api/board") => {
            let m = market_of(state, q)?;
            let (d1, d2) = span(state, q)?;
            engine.want(&d1, &d2);
            cached(state, format!("board|{}|{d1}|{d2}", m.key), || {
                let st = store(state)?;
                let mut v = report::board(&st, m, &d1, &d2).map_err(ise)?;
                v["progress"] = report::progress(&st, m, &d1, &d2, Clock::now()).map_err(ise)?;
                tag_kinds(&mut v, &engine.wallet_kinds());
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
            let key = format!("overall|{d1}|{d2}|{}", address.clone().unwrap_or_default());
            cached(state, key, || {
                let mut v = report::overall(&st, &engine.markets, &d1, &d2, address.as_deref()).map_err(ise)?;
                v["stamp_all"] = json!(report::stamp_all(&st, &d1, &d2).map_err(ise)?);
                tag_kinds(&mut v, &engine.wallet_kinds());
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
            // 在这个市场所选日期里排第几
            let board = st.board(m.key, &d1, &d2).map_err(|e| ise(e.to_string()))?;
            if let Some(i) = board.iter().position(|a| a.wallet == wallet) {
                v["rank"] = json!(i + 1);
                // 交易类型: 和排行榜的"类型"列同一套数
                let days = st.day_hours(m.key, &d1, &d2).map_err(|e| ise(e.to_string()))?;
                let mt = crate::style::metrics(&board[i], &days);
                v["style"] = crate::style::detail(&mt, &crate::style::classify(&mt));
            }
            v["of"] = json!(board.len());
            v["remark"] = json!(remarks(state).get(&wallet).cloned().unwrap_or_default());
            v["watched"] = json!(watchlist(state).iter().any(|w| w.wallet == wallet));
            v["progress"] = report::progress(&st, m, &d1, &d2, Clock::now()).map_err(ise)?;
            // 钱包类型: 没查过的现查(只有这一个地址, 很快)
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
            v["progress"] = report::progress(&st, m, &day, &day, Clock::now()).map_err(ise)?;
            Ok(Reply::Json(v))
        }
        (Method::Get, "/api/round") => {
            let slug = q.get("slug").cloned().unwrap_or_default();
            let mk = markets::of_slug(&slug).ok_or_else(|| bad("轮次链接写得不对"))?;
            let st = store(state)?;
            let row = match st.round(&slug).map_err(|e| ise(e.to_string()))? {
                Some(r) => r,
                None => {
                    // 缓存里没有: 问一下 Gamma
                    let r = engine.client.round_by_slug(&slug).map_err(|e| ise(e.to_string()))?.ok_or_else(|| (404, "Polymarket 上没有这一轮".to_string()))?;
                    st.upsert_rounds(mk.key, &[r], &engine.clock).map_err(|e| ise(e.to_string()))?;
                    st.round(&slug).map_err(|e| ise(e.to_string()))?.ok_or_else(|| ise("存不进缓存"))?
                }
            };
            if row.start_ts > Clock::now() + 86_400 * 3 {
                return Err(bad("这一轮还早"));
            }
            // 统计过的轮次用存下来的逐笔成交; 还没统计的(正在进行、刚收盘)现拉
            let saved = if row.fetched { st.tape(&row.slug).map_err(|e| ise(e.to_string()))? } else { None };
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
                    let row = st.round(slug).map_err(|e| ise(e.to_string()))?.ok_or_else(|| (404, "缓存里没有这一轮".to_string()))?;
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
            let key = format!("versus|{wallet}|{}|{d1}|{d2}|{}|{lite}", m.key, slug.clone().unwrap_or_default());
            let reply = cached(state, key, || {
                let rounds: Vec<_> = st
                    .wallet_rounds(&wallet, &d1, &d2)
                    .map_err(|e| ise(e.to_string()))?
                    .into_iter()
                    .filter(|(r, _, _)| r.market == m.key && slug.as_ref().map(|s| *s == r.slug).unwrap_or(true))
                    .collect();
                let board = st.board(m.key, &d1, &d2).map_err(|e| ise(e.to_string()))?;
                let days = st.day_hours(m.key, &d1, &d2).map_err(|e| ise(e.to_string()))?;
                let styles = crate::style::of_board(&board, &days);
                let mut v = crate::versus::analyze(&st, &wallet, &rounds, &board, &styles, if lite { 0 } else { 3000 }).map_err(ise)?;
                v["market"] = json!(m.key);
                v["from"] = json!(d1);
                v["to"] = json!(d2);
                v["round"] = round.as_ref().map(crate::versus::round_head).unwrap_or(Value::Null);
                v["progress"] = report::progress(&st, m, &d1, &d2, Clock::now()).map_err(ise)?;
                if v["missing"].as_u64().unwrap_or(0) > 0 {
                    engine.poke();
                }
                tag_kinds(&mut v, &engine.wallet_kinds());
                Ok(v)
            })?;
            Ok(reply)
        }
        (Method::Get, "/api/watch") => {
            let (d1, d2) = span(state, q)?;
            let all_markets = q.get("market").map(|s| s == "all").unwrap_or(false);
            engine.want(&d1, &d2);
            let st = store(state)?;
            let list = watchlist(state);
            let rem = remarks(state);
            let wallets: Vec<&str> = list.iter().map(|w| w.wallet.as_str()).collect();
            let names = st.names(&wallets).map_err(|e| ise(e.to_string()))?;
            let kinds = engine.kinds_now(&wallets);
            if all_markets {
                // 全部市场: 每个地址各市场合计, 再列出盈亏最大的几个市场
                let per = st.wallets_by_market(&wallets, &d1, &d2).map_err(|e| ise(e.to_string()))?;
                let rows: Vec<Value> = list
                    .iter()
                    .map(|w| {
                        let mut mine: Vec<&(String, crate::store::Agg)> = per.iter().filter(|(_, a)| a.wallet == w.wallet).collect();
                        mine.sort_by(|a, b| b.1.pnl.abs().partial_cmp(&a.1.pnl.abs()).unwrap_or(std::cmp::Ordering::Equal));
                        let base = json!({
                            "wallet": w.wallet, "note": w.note, "added": w.added,
                            "remark": rem.get(&w.wallet).cloned().unwrap_or_default(),
                            "name": names.get(&w.wallet).cloned().unwrap_or_default(),
                        });
                        let mut v = base;
                        if !mine.is_empty() {
                            let last = mine.iter().max_by_key(|(_, a)| a.last_ts).unwrap();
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
            let board = st.board(m.key, &d1, &d2).map_err(|e| ise(e.to_string()))?;
            let rows: Vec<Value> = list
                .iter()
                .map(|w| {
                    let pos = board.iter().position(|a| a.wallet == w.wallet);
                    let a = pos.map(|i| &board[i]);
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
            let p = report::progress(&st, m, &d1, &d2, Clock::now()).map_err(ise)?;
            let mut v = json!({"rows": rows, "market": m.key, "from": d1, "to": d2, "of": board.len(), "progress": p});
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
            let _g = state.files.lock().unwrap();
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
            let _g = state.files.lock().unwrap();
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
            let v = report::board(&st, m, &d1, &d2).map_err(ise)?;
            let rem = remarks(state);
            let kinds = engine.wallet_kinds();
            let mut out = String::from("\u{feff}");
            out.push_str(&format!("# Polymarket {} 盈利排行榜 {d1} ~ {d2} (时区 {}); 手续费为按费率估算\n", m.label, engine.clock.name));
            out.push_str("名次,地址,备注名,昵称,盈亏(USDC),成交额,轮数,赚钱的轮数,胜率,估算手续费,挂单成交额,吃单成交额,交易类型,钱包类型\n");
            for (i, r) in v["rows"].as_array().cloned().unwrap_or_default().iter().enumerate() {
                let w = r["wallet"].as_str().unwrap_or("");
                let rounds = r["rounds"].as_i64().unwrap_or(0);
                let wins = r["wins"].as_i64().unwrap_or(0);
                out.push_str(&format!(
                    "{},{},{},{},{:.4},{:.2},{},{},{:.1}%,{:.4},{:.2},{:.2},{}{},{}\n",
                    i + 1,
                    w,
                    csv_cell(rem.get(w).map(String::as_str).unwrap_or("")),
                    csv_cell(r["name"].as_str().unwrap_or("")),
                    r["pnl"].as_f64().unwrap_or(0.0),
                    r["volume"].as_f64().unwrap_or(0.0),
                    rounds,
                    wins,
                    if rounds > 0 { wins as f64 * 100.0 / rounds as f64 } else { 0.0 },
                    r["fee"].as_f64().unwrap_or(0.0),
                    r["maker"].as_f64().unwrap_or(0.0),
                    r["taker"].as_f64().unwrap_or(0.0),
                    crate::style::name(r["kind"].as_str().unwrap_or("")),
                    if r["lv"] == "weak" { "(仅供参考)" } else { "" },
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

fn csv_cell(s: &str) -> String {
    let s = s.trim_start_matches(['=', '+', '-', '@']);
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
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
        assert_eq!(csv_cell("=cmd()"), "cmd()");
        assert_eq!(csv_cell("a,b"), "\"a,b\"");
    }
}
