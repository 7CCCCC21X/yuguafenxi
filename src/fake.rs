//! 测试用的假接口(只在 `cargo test` 时编译): 本机随机端口上的小 HTTP 服务, 按请求地址返回准备好的内容, 并记下收到的请求。

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use crate::sync::lock;

pub struct Reply {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: String,
}

impl Reply {
    pub fn json(v: serde_json::Value) -> Reply {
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

fn serve(mut s: TcpStream, seen: &Mutex<Vec<String>>, answer: &(dyn Fn(&str) -> Reply + Send + Sync)) {
    let mut buf = Vec::new();
    let mut part = [0u8; 4096];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match s.read(&mut part) {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&part[..n]),
        }
    }
    let head = String::from_utf8_lossy(&buf).to_string();
    let target = head.split_whitespace().nth(1).unwrap_or("/").to_string();
    lock(seen).push(target.clone());
    let r = answer(&target);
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
