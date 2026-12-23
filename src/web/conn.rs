//! 一条网页连接等多久、一个 IP 能开几条。
//!
//! - 空着(等下一个请求): 65 秒。页面每 6 秒问一次状态, 不用每次重新连; 连接太多时, 空着的几秒就断, 给别人让位置
//! - 请求头: 从收到第一个字节起 5 秒内要发完(一个字节一个字节慢慢发也拖不住); 刚连上、还没发过请求的也只等这么久
//! - 正在处理: 90 秒
//! - 写不出去(对方不收): 15 秒

use std::collections::HashMap;
use std::future::Future;
use std::io::{Error, ErrorKind, Result};
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{ready, Context, Poll, Waker};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::time::{sleep_until, Instant, Sleep};

use crate::sync::lock;

#[derive(Debug, Clone, Copy)]
pub struct Waits {
    pub head: Duration,
    pub idle: Duration,
    pub flight: Duration,
    pub write: Duration,
    /// 空着的连接隔多久看一眼是不是该让位置了
    pub look: Duration,
}

impl Default for Waits {
    fn default() -> Self {
        let s = Duration::from_secs;
        Waits { head: s(5), idle: s(65), flight: s(90), write: s(15), look: s(5) }
    }
}

/// 处理请求的那一边告诉连接: 正在处理吗、处理过几个了
#[derive(Default)]
pub struct Stage {
    busy: AtomicBool,
    served: AtomicU32,
    /// 等着读的那个任务: 处理完一个请求要叫它再看一眼, 不然它还按"正在处理"等(hyper 自己不会马上再来读)
    reader: Mutex<Option<Waker>>,
}

/// 正在处理一个请求, 处理完自动放开
pub struct Busy(Arc<Stage>);

impl Stage {
    pub fn begin(self: &Arc<Self>) -> Busy {
        self.served.fetch_add(1, Ordering::AcqRel);
        self.busy.store(true, Ordering::Release);
        Busy(self.clone())
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::Release);
        if let Some(w) = lock(&self.0.reader).take() {
            w.wake();
        }
    }
}

/// 带超时的连接
pub struct Timed<S, C> {
    inner: S,
    stage: Arc<Stage>,
    waits: Waits,
    /// 现在连接是不是太多了
    crowded: C,
    /// 最近一次读到、写出东西
    last: Instant,
    /// 正在收请求头: (这之前处理过几个请求, 第一个字节什么时候到的)
    head: Option<(u32, Instant)>,
    read_timer: Option<Pin<Box<Sleep>>>,
    write_timer: Option<Pin<Box<Sleep>>>,
}

impl<S, C: Fn() -> bool> Timed<S, C> {
    pub fn new(inner: S, stage: Arc<Stage>, waits: Waits, crowded: C) -> Self {
        Timed { inner, stage, waits, crowded, last: Instant::now(), head: None, read_timer: None, write_timer: None }
    }

    /// 没东西可读: 等到什么时候再看; 等够了(该断了)是 None
    fn due(&self, now: Instant) -> Option<Instant> {
        // 响应还没写完、对方暂时没收: 不是空着, 该不该断由写的那一边管
        if self.write_timer.is_some() {
            return Some(now + self.waits.look);
        }
        let served = self.stage.served.load(Ordering::Acquire);
        if self.stage.busy.load(Ordering::Acquire) {
            return Some(self.last + self.waits.flight).filter(|t| *t > now);
        }
        if let Some((_, since)) = self.head.filter(|(n, _)| *n == served) {
            return Some(since + self.waits.head).filter(|t| *t > now);
        }
        let wait = if served == 0 || (self.crowded)() { self.waits.head } else { self.waits.idle };
        let end = self.last + wait;
        (end > now).then(|| end.min(now + self.waits.look))
    }

    fn wrote<T>(&mut self, res: Result<T>) -> Poll<Result<T>> {
        self.write_timer = None;
        self.last = Instant::now();
        Poll::Ready(res)
    }

    /// 写不出去: 等够了就报错
    fn stuck(&mut self, cx: &mut Context<'_>) -> Poll<Error> {
        let wait = self.waits.write;
        let t = self.write_timer.get_or_insert_with(|| Box::pin(sleep_until(Instant::now() + wait)));
        ready!(t.as_mut().poll(cx));
        self.write_timer = None;
        Poll::Ready(Error::new(ErrorKind::TimedOut, "write timeout"))
    }
}

impl<S: AsyncRead + Unpin, C: Fn() -> bool + Unpin> AsyncRead for Timed<S, C> {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<Result<()>> {
        let me = self.get_mut();
        let had = buf.filled().len();
        if let Poll::Ready(res) = Pin::new(&mut me.inner).poll_read(cx, buf) {
            me.last = Instant::now();
            let served = me.stage.served.load(Ordering::Acquire);
            if buf.filled().len() > had && !me.stage.busy.load(Ordering::Acquire) && me.head.is_none_or(|(n, _)| n != served) {
                me.head = Some((served, me.last));
            }
            return Poll::Ready(res);
        }
        loop {
            let Some(at) = me.due(Instant::now()) else {
                return Poll::Ready(Err(Error::new(ErrorKind::TimedOut, "read timeout")));
            };
            let t = me.read_timer.get_or_insert_with(|| Box::pin(sleep_until(at)));
            t.as_mut().reset(at);
            if t.as_mut().poll(cx).is_pending() {
                *lock(&me.stage.reader) = Some(cx.waker().clone());
                return Poll::Pending;
            }
        }
    }
}

impl<S: AsyncWrite + Unpin, C: Fn() -> bool + Unpin> AsyncWrite for Timed<S, C> {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<Result<usize>> {
        let me = self.get_mut();
        match Pin::new(&mut me.inner).poll_write(cx, buf) {
            Poll::Ready(res) => me.wrote(res),
            Poll::Pending => me.stuck(cx).map(Err),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        let me = self.get_mut();
        match Pin::new(&mut me.inner).poll_flush(cx) {
            Poll::Ready(res) => {
                me.write_timer = None;
                Poll::Ready(res)
            }
            Poll::Pending => me.stuck(cx).map(Err),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<()>> {
        let me = self.get_mut();
        match Pin::new(&mut me.inner).poll_shutdown(cx) {
            Poll::Ready(res) => {
                me.write_timer = None;
                Poll::Ready(res)
            }
            Poll::Pending => me.stuck(cx).map(Err),
        }
    }
}

/// 每个 IP 开着几条连接
#[derive(Default)]
pub struct PerIp(Mutex<HashMap<IpAddr, usize>>);

/// 占着的一条, 断开时自动还
pub struct Seat(Arc<PerIp>, IpAddr);

impl PerIp {
    /// 再开一条; 已经有 `max` 条了是 None
    pub fn enter(self: &Arc<Self>, ip: IpAddr, max: usize) -> Option<Seat> {
        let mut m = lock(&self.0);
        let n = m.entry(ip).or_insert(0);
        if *n >= max {
            return None;
        }
        *n += 1;
        Some(Seat(self.clone(), ip))
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        let mut m = lock(&self.0 .0);
        if let Some(n) = m.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个阶段等多久
    #[test]
    fn waits_depend_on_the_stage() {
        let s = Duration::from_secs;
        let stage = Arc::new(Stage::default());
        let full = std::rc::Rc::new(std::cell::Cell::new(false));
        let full2 = full.clone();
        let mut c = Timed::new((), stage.clone(), Waits::default(), move || full2.get());
        let t = c.last;
        // 刚连上: 5 秒内要开始发
        assert_eq!((c.due(t), c.due(t + s(4)), c.due(t + s(5))), (Some(t + s(5)), Some(t + s(5)), None));
        // 收到第一个字节: 从这时起 5 秒, 后面再来多少字节都不延长
        c.head = Some((0, t + s(3)));
        c.last = t + s(7);
        assert_eq!((c.due(t + s(7)), c.due(t + s(8))), (Some(t + s(8)), None));
        // 正在处理: 90 秒
        let busy = stage.begin();
        assert_eq!((c.due(t + s(8)), c.due(t + s(97))), (Some(t + s(97)), None));
        drop(busy);
        // 处理完了: 上一个请求的头不算数了, 空着能等 65 秒, 每 5 秒看一眼
        assert_eq!((c.due(t + s(20)), c.due(t + s(70)), c.due(t + s(72))), (Some(t + s(25)), Some(t + s(72)), None));
        // 连接太多: 空着的最多 5 秒
        full.set(true);
        assert_eq!((c.due(t + s(11)), c.due(t + s(12))), (Some(t + s(12)), None));
        // 下一个请求正在收的不受影响
        c.head = Some((1, t + s(12)));
        assert_eq!(c.due(t + s(13)), Some(t + s(17)));
        // 响应还没写完: 连接再多也不算空着
        c.head = None;
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let _in = rt.enter();
        c.write_timer = Some(Box::pin(sleep_until(t + s(27))));
        assert_eq!(c.due(t + s(20)), Some(t + s(25)));
    }

    #[test]
    fn each_ip_gets_so_many_connections() {
        let p = Arc::new(PerIp::default());
        let (a, b): (IpAddr, IpAddr) = ("203.0.113.1".parse().unwrap(), "203.0.113.2".parse().unwrap());
        let mut held: Vec<Seat> = (0..3).map(|_| p.enter(a, 3).unwrap()).collect();
        assert!(p.enter(a, 3).is_none() && p.enter(b, 3).is_some());
        held.pop();
        assert!(p.enter(a, 3).is_some());
        held.clear();
        assert!(lock(&p.0).is_empty());
    }
}
