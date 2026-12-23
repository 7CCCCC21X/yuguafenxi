//! 测试用的假接口(只在 `cargo test` 时编译): 本机随机端口上的小 HTTP 服务, 按请求地址返回准备好的内容, 并记下收到的请求。

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use serde_json::{json, Value};

use crate::sync::lock;

pub const WA: &str = "0x06bb7ab6b096f703af44ddfd2213bc847689e63b";
pub const WB: &str = "0x1111111111111111111111111111111111111111";
pub const WC: &str = "0x2222222222222222222222222222222222222222";

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: String,
}

impl Reply {
    pub fn json(v: Value) -> Reply {
        Reply { status: 200, headers: Vec::new(), body: v.to_string() }
    }
    pub fn status(status: u16) -> Reply {
        Reply { status, headers: Vec::new(), body: format!("{{\"error\":\"HTTP {status}\"}}") }
    }
    pub fn header(mut self, k: &'static str, v: &str) -> Reply {
        self.headers.push((k, v.to_string()));
        self
    }
}

pub struct Fake {
    /// `http://127.0.0.1:端口`
    pub base: String,
    addr: SocketAddr,
    seen: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Fake {
    /// `answer` 收到的是请求地址(路径 + 参数, 没有解码)
    pub fn start(answer: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Fake {
        Fake::with_body(move |u, _| answer(u))
    }

    /// `answer` 收到的是请求地址和请求体
    pub fn with_body(answer: impl Fn(&str, &str) -> Reply + Send + Sync + 'static) -> Fake {
        let ln = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = ln.local_addr().unwrap();
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let stop: Arc<AtomicBool> = Arc::default();
        let (seen2, stop2, answer) = (seen.clone(), stop.clone(), Arc::new(answer));
        let thread = std::thread::spawn(move || {
            while let Ok((s, _)) = ln.accept() {
                if stop2.load(Ordering::Acquire) {
                    return;
                }
                let (seen, answer) = (seen2.clone(), answer.clone());
                std::thread::spawn(move || serve(s, &seen, &*answer));
            }
        });
        Fake { base: format!("http://{addr}"), addr, seen, stop, thread: Some(thread) }
    }

    /// 到现在为止收到的请求地址
    pub fn seen(&self) -> Vec<String> {
        lock(&self.seen).clone()
    }

    /// 收到过几次路径是 `path` 的请求
    pub fn count(&self, path: &str) -> usize {
        self.seen().iter().filter(|u| u.split('?').next() == Some(path)).count()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn serve(mut s: TcpStream, seen: &Mutex<Vec<String>>, answer: &(dyn Fn(&str, &str) -> Reply + Send + Sync)) {
    let mut buf = Vec::new();
    let mut part = [0u8; 4096];
    let (head, body) = loop {
        let text = String::from_utf8_lossy(&buf).to_string();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let len = head.lines().filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.trim().parse().ok()).unwrap_or(0usize);
            if body.len() >= len {
                break (head.to_string(), body.to_string());
            }
        }
        match s.read(&mut part) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&part[..n]),
        }
    };
    let target = head.split_whitespace().nth(1).unwrap_or("/").to_string();
    lock(seen).push(target.clone());
    let r = answer(&target, &body);
    let mut out = format!("HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n", r.status, r.body.len());
    for (k, v) in &r.headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    let _ = s.write_all(format!("{out}\r\n{}", r.body).as_bytes());
}

/// 请求地址里某个参数的值(没有解码; 没有这个参数是空)
pub fn param(target: &str, key: &str) -> String {
    let q = target.split_once('?').map(|(_, q)| q).unwrap_or("");
    q.split('&').filter_map(|p| p.split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| v.to_string()).unwrap_or_default()
}

/// 按 slug 问的是哪几轮
pub fn asked_slugs(u: &str) -> Vec<String> {
    u.split(['?', '&']).filter_map(|p| p.strip_prefix("slug=")).map(str::to_string).collect()
}

/// 按时间戳命名的一轮在 Gamma 里的样子; `up`: 结算了 Up 赢没赢, 没结算是 None; `volume`: 成交了几份(只算吃单)
pub fn event(slug: &str, up: Option<bool>, volume: f64) -> Value {
    let price = match up {
        Some(true) => "[\"1\", \"0\"]",
        Some(false) => "[\"0\", \"1\"]",
        None => "[\"0.5\", \"0.5\"]",
    };
    json!({"id": slug, "slug": slug, "title": "", "markets": [{
        "conditionId": cond(slug), "outcomes": "[\"Up\", \"Down\"]", "outcomePrices": price, "clobTokenIds": "[\"1\", \"2\"]",
        "closed": up.is_some(), "resolutionStatus": if up.is_some() { "resolved" } else { "" }, "volume": volume.to_string(),
        "feesEnabled": true, "feeSchedule": {"rate": 0.07, "exponent": 1}}]})
}

pub fn cond(slug: &str) -> String {
    format!("0x{}", slug.bytes().map(|b| format!("{b:02x}")).collect::<String>())
}

/// 一笔撮合: 第一行是吃单的, 后面是和它成交的挂单方; 每行是(地址, 买还是卖, Up 是 0 / Down 是 1, 份数, 价格)
pub fn trade(slug: &str, at: i64, rows: &[(&str, &str, i64, f64, f64)]) -> Vec<Value> {
    rows.iter()
        .enumerate()
        .map(|(i, (w, side, outcome, size, price))| {
            json!({"proxy_wallet": w, "side": side, "condition_id": cond(slug), "outcome_index": outcome, "size": size, "price": price,
                   "timestamp": at, "transaction_hash": format!("0xt{at}"), "slug": slug, "taker": i == 0})
        })
        .collect()
}

/// 假的成交接口: 问的是哪几轮就给哪几轮的; `taker_only` 只给吃单的
pub fn trades_reply(u: &str, all: &[Value]) -> Reply {
    let (want, taker) = (param(u, "condition"), param(u, "taker_only") == "true");
    let rows: Vec<&Value> = all.iter().filter(|r| want.split(',').any(|c| r["condition_id"] == c) && (!taker || r["taker"] == true)).collect();
    Reply::json(json!({"data": rows, "pagination": null}))
}
