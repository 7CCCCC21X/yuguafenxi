//! 从头到尾跑一遍: 假接口给出三轮的成交 → 同步、统计、存缓存 → 每个接口给页面的数。期望的数都是手算的, 算法哪一步改错了这里会报。
//!
//! 北京时间 2026-12-07, 手续费率 0.07(份数 × 0.07 × 价格 × (1 − 价格), 只收吃单的):
//!
//! | 轮次 | 结算 | 成交(先写吃单的) | 盈亏 |
//! |:--|:--|:--|:--|
//! | BTC 00:15 | Up | 开盘前: A 买 100 Up @0.5, B 挂单买 100 Down @0.5; 最后两分钟: C 买 50 Up @0.8, A 挂单卖 50 Up | A 38.25、B −50、C 9.44 |
//! | BTC 00:20 | Down | B 买 200 Down @0.4, A 挂单卖 120 Down、C 挂单买 80 Up @0.6 | A −72、B 116.64、C −48 |
//! | DOGE 00:15 | Up | C 卖 10 Up @0.3, B 挂单买 10 Up | B 7、C −7.147 |

use std::path::Path;
use std::sync::atomic::AtomicBool;

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

use super::*;
use crate::api::Client;
use crate::fake::{asked_slugs, event, trade, trades_reply, Fake, Reply as Answer, WA, WB, WC};
use crate::store::TzRule;

const DAY: &str = "2026-12-07";
const T: i64 = 1_796_573_700; // 北京时间 00:15

fn slugs() -> [String; 3] {
    [format!("btc-updown-5m-{T}"), format!("btc-updown-5m-{}", T + 300), format!("doge-updown-5m-{T}")]
}

/// 假的 Polymarket: `more` 之后 DOGE 又多一轮
fn polymarket(more: Arc<AtomicBool>) -> Fake {
    let [b1, b2, d1] = slugs();
    let d2 = format!("doge-updown-5m-{}", T + 300);
    let rounds = [event(&b1, Some(true), 150.0), event(&b2, Some(false), 200.0), event(&d1, Some(true), 10.0), event(&d2, Some(true), 10.0)];
    let mut trades = [
        trade(&b1, T - 100, &[(WA, "BUY", 0, 100.0, 0.5), (WB, "BUY", 1, 100.0, 0.5)]),
        trade(&b1, T + 200, &[(WC, "BUY", 0, 50.0, 0.8), (WA, "SELL", 0, 50.0, 0.8)]),
        trade(&b2, T + 310, &[(WB, "BUY", 1, 200.0, 0.4), (WA, "SELL", 1, 120.0, 0.4), (WC, "BUY", 0, 80.0, 0.6)]),
        trade(&d1, T + 30, &[(WC, "SELL", 0, 10.0, 0.3), (WB, "BUY", 0, 10.0, 0.3)]),
        trade(&d2, T + 330, &[(WC, "BUY", 0, 10.0, 0.3), (WB, "SELL", 0, 10.0, 0.3)]),
    ]
    .concat();
    for t in &mut trades {
        if t["proxy_wallet"] == WB {
            t["name"] = json!("bob");
        }
    }
    Fake::start(move |u| match u.split('?').next().unwrap() {
        "/events/keyset" => {
            let known = &rounds[..if more.load(Ordering::Relaxed) { 4 } else { 3 }];
            let asked = asked_slugs(u);
            let of_series = |s: &str| {
                let m = markets::of_slug(s).unwrap();
                u.split(['?', '&']).any(|p| p == format!("series_id={}", m.series_id))
            };
            let hit: Vec<&Value> = known.iter().filter(|e| {
                let s = e["slug"].as_str().unwrap();
                if asked.is_empty() { of_series(s) } else { asked.iter().any(|a| a == s) }
            }).collect();
            Answer::json(json!({"events": hit}))
        }
        _ => trades_reply(u, &trades),
    })
}

fn state(dir: &Path, api: &str, list: &[&str]) -> Arc<State> {
    let list = list.iter().map(|k| markets::find(k).unwrap()).collect();
    let mut e = Engine::new(Arc::new(Client::with_bases(api, api)), dir.join("poly.sqlite3"), Clock::new("Asia/Shanghai").unwrap(), list, 1, 2);
    e.tz_rule = TzRule::Refuse;
    let cfg = WebConfig {
        host: "127.0.0.1".into(),
        port: 0,
        password: None,
        watch_path: dir.join("watchlist.json"),
        remarks_path: dir.join("remarks.json"),
        threads: 4,
        cache_mb: 32,
    };
    build_state(Arc::new(e), &cfg).unwrap()
}

fn text(st: &Arc<State>, method: Method, path: &str, q: &str, body: Option<Value>) -> Result<String, (u16, String)> {
    let body = body.map(|b| b.to_string());
    Ok(match api(st, &method, path, &parse_query(q), body.as_deref())? {
        Reply::Json(v) => v.to_string(),
        Reply::Cached(gz) => String::from_utf8(gunzip(&gz).unwrap()).unwrap(),
        Reply::Csv(_, s) => s,
    })
}

fn get(st: &Arc<State>, path: &str, q: &str) -> Value {
    serde_json::from_str(&text(st, Method::GET, path, &format!("end={DAY}&{q}"), None).unwrap()).unwrap()
}

/// 只留要看的几个字段
fn pick(v: &Value, keys: &[&str]) -> Vec<Value> {
    keys.iter().map(|k| v[*k].clone()).collect()
}

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn from_trades_to_pages() {
    let dir = Dir(std::env::temp_dir().join(format!("poly_e2e_{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let more = Arc::new(AtomicBool::new(false));
    let api_server = polymarket(more.clone());
    let st = state(&dir.0, &api_server.base, &["btc-updown-5m", "doge-updown-5m"]);
    let days = [DAY.to_string()];
    let done = st.engine.sync_until_done(&days, false).unwrap();
    assert!((done.rounds, done.held, done.failed.len()) == (3, 0, 0), "{done:?}");
    st.engine.open_store().unwrap().save_wallet_kinds(&[(WB.to_string(), "safe")], 1).unwrap();

    // 排行榜: 名次按盈亏; 合计的成交额只算吃单那一边
    let row = ["wallet", "name", "wk", "pnl", "volume", "pre_volume", "rounds", "wins", "fee", "maker", "taker", "first_ts", "last_ts"];
    let b = get(&st, "/api/board", "market=btc-updown-5m");
    let rows: Vec<_> = b["rows"].as_array().unwrap().iter().map(|r| json!(pick(r, &row))).collect();
    assert_eq!(rows, [
        json!([WB, "bob", "safe", 66.64, 130.0, 50.0, 2, 1, 3.36, 50.0, 80.0, T - 100, T + 310]),
        json!([WA, "", null, -33.75, 138.0, 50.0, 2, 1, 1.75, 88.0, 50.0, T - 100, T + 310]),
        json!([WC, "", null, -38.56, 88.0, 0.0, 2, 1, 0.56, 48.0, 40.0, T + 200, T + 310]),
    ]);
    assert_eq!(b["summary"], json!({"addresses": 3, "volume": 170.0, "pre_volume": 50.0, "fees": 5.67, "winners": 1, "losers": 2, "gain": 66.64}));
    assert_eq!(pick(&b["progress"], &["total", "resolved", "fetched"]), [json!(2), json!(2), json!(2)]);
    // 除了手续费, 赚的和亏的一样多
    let sum = |k: &str| rows_of(&b).iter().map(|r| r[k].as_f64().unwrap()).sum::<f64>();
    assert!((sum("pnl") + sum("fee")).abs() < 1e-9);

    // 全部市场: 每个地址把两个市场加起来, 成交额名次另算
    let o = get(&st, "/api/overall", "");
    let row = ["rank", "vrank", "wallet", "wk", "pnl", "volume", "pre_volume", "rounds", "wins", "fee", "maker", "taker", "markets"];
    let rows: Vec<_> = rows_of(&o).iter().map(|r| json!(pick(r, &row))).collect();
    assert_eq!(rows, [
        json!([1, 2, WB, "safe", 73.64, 133.0, 50.0, 3, 2, 3.36, 53.0, 80.0, [["btc-updown-5m", 66.64, 130.0, 2], ["doge-updown-5m", 7.0, 3.0, 1]]]),
        json!([2, 1, WA, null, -33.75, 138.0, 50.0, 2, 1, 1.75, 88.0, 50.0, [["btc-updown-5m", -33.75, 138.0, 2]]]),
        json!([3, 3, WC, null, -45.707, 91.0, 0.0, 3, 1, 0.707, 48.0, 43.0, [["btc-updown-5m", -38.56, 88.0, 2], ["doge-updown-5m", -7.147, 3.0, 1]]]),
    ]);
    let row = ["market", "addresses", "volume", "pre_volume", "fees", "rounds", "resolved", "fetched", "gamma_volume", "listed_days", "total_days"];
    let ms: Vec<_> = o["markets"].as_array().unwrap().iter().map(|r| json!(pick(r, &row))).collect();
    assert_eq!(ms, [json!(["btc-updown-5m", 3, 170.0, 50.0, 5.67, 2, 2, 2, 350.0, 1, 1]), json!(["doge-updown-5m", 2, 3.0, 0.0, 0.147, 1, 1, 1, 10.0, 1, 1])]);
    assert_eq!(o["addresses"], json!(3));
    // 只看一个地址: 同样的名次, 每个市场多带盘前的, 每天的合计
    let one = get(&st, "/api/overall", &format!("address={WB}&days=2"));
    assert_eq!(pick(&one["me"], &["rank", "vrank", "pnl", "markets"]), [json!(1), json!(2), json!(73.64), json!([["btc-updown-5m", 66.64, 130.0, 2, 50.0], ["doge-updown-5m", 7.0, 3.0, 1, 0.0]])]);
    assert_eq!(one["daily"], json!([
        {"day": DAY, "volume": 133.0, "pre_volume": 50.0, "pnl": 73.64, "markets": [["btc-updown-5m", 130.0, 66.64], ["doge-updown-5m", 3.0, 7.0]]},
        {"day": "2026-12-06", "volume": 0.0, "pre_volume": 0.0, "pnl": 0.0, "markets": []},
    ]));

    // 地址页: 名次、合计和排行榜一样
    let a = get(&st, "/api/address", &format!("market=btc-updown-5m&wallet={WB}"));
    assert_eq!(pick(&a, &["rank", "of", "name", "wallet_kind"]), [json!(1), json!(3), json!("bob"), json!("safe")]);
    let list: Vec<_> = a["markets"].as_array().unwrap().iter().map(|m| json!(pick(m, &["market", "pnl", "volume", "rounds"]))).collect();
    assert_eq!(list, [json!(["btc-updown-5m", 66.64, 130.0, 2]), json!(["doge-updown-5m", 7.0, 3.0, 1])]);

    // 对手方: 谁赢了谁多少, 加起来正好是自己的盈亏加手续费
    let v = get(&st, "/api/versus", &format!("market=btc-updown-5m&wallet={WB}"));
    let cps: Vec<_> = v["cps"].as_array().unwrap().iter().map(|c| json!(pick(c, &["wallet", "pnl", "volume", "rounds", "cp_pnl"]))).collect();
    assert_eq!(cps, [json!([WA, 22.0, 98.0, 2, -33.75]), json!([WC, 48.0, 32.0, 1, -38.56])]);
    assert_eq!(pick(&v["summary"], &["cps", "vs_pnl", "net_pnl", "fee", "volume", "unmatched"]), [json!(2), json!(70.0), json!(66.64), json!(3.36), json!(130.0), json!(0.0)]);

    // 轮次复盘、单轮
    let r = get(&st, "/api/rounds", "market=btc-updown-5m");
    let list: Vec<_> = r["rounds"].as_array().unwrap().iter().map(|x| json!(pick(x, &["slug", "winner", "shares"]))).collect();
    let [b1, b2, _] = slugs();
    assert!(list.contains(&json!([b1, "Up", 150.0])) && list.contains(&json!([b2, "Down", 200.0])), "{list:?}");
    let r = get(&st, "/api/round", &format!("slug={b1}"));
    let list: Vec<_> = r["participants"].as_array().unwrap().iter().map(|x| json!(pick(x, &["wallet", "pnl", "maker", "taker", "pre_volume"]))).collect();
    assert_eq!(list, [json!([WA, 38.25, 40.0, 50.0, 50.0]), json!([WC, 9.44, 0.0, 40.0, 0.0]), json!([WB, -50.0, 50.0, 0.0, 50.0])]);
    // 逐笔: 每笔撮合一行, 写着和谁成交的
    assert_eq!(r["trades"], json!([[T - 100, WA, true, 0, 100.0, 0.5, [[WB, true, 1, 100.0, 0.5]]], [T + 200, WC, true, 0, 50.0, 0.8, [[WA, false, 0, 50.0, 0.8]]]]));

    // 观察列表: 单个市场、全部市场
    text(&st, Method::POST, "/api/watch", "", Some(json!({"wallet": WB, "note": "看看"}))).unwrap();
    let w = get(&st, "/api/watch", "market=btc-updown-5m");
    assert_eq!(pick(&w["rows"][0], &["wallet", "note", "rank", "pnl", "volume"]), [json!(WB), json!("看看"), json!(1), json!(66.64), json!(130.0)]);
    let w = get(&st, "/api/watch", "market=all");
    assert_eq!(pick(&w["rows"][0], &["pnl", "volume", "rounds"]), [json!(73.64), json!(133.0), json!(3)]);

    // 导出
    let csv = text(&st, Method::GET, "/api/export.csv", &format!("end={DAY}&market=btc-updown-5m"), None).unwrap();
    // 第一行写着统计到哪、什么时候导的; 只占一格(没有英文逗号)
    let head = csv.lines().next().unwrap();
    assert!(head.starts_with("\u{feff}# Polymarket BTC 5 分钟 盈利排行榜") && head.contains("已统计 2 / 2 轮、到 ") && head.contains(" 导出;") && !head.contains(','), "{head}");
    assert!(csv.lines().any(|l| l.starts_with(&format!("1,{WB},,bob,66.6400,130.00,2,1,50.0%,3.3600,50.00,80.00,50.00,"))), "{csv}");

    // 又多了一轮: 页面上的合计跟着变
    more.store(true, Ordering::Relaxed);
    st.engine.open_store().unwrap().mark_listed("doge-updown-5m", DAY, 0, false).unwrap();
    assert_eq!(st.engine.sync_until_done(&days, false).unwrap().rounds, 1);
    std::thread::sleep(Duration::from_millis(300));
    let o = get(&st, "/api/overall", "");
    assert_eq!(pick(&rows_of(&o)[0], &["pnl", "rounds"]), [json!(66.64), json!(4)]);
    assert_eq!(rows_of(&o)[2]["pnl"], json!(-38.854));

    // 看板只管 BTC 时, 缓存里别的市场的不算进来(哪个页面都一样)
    let st = state(&dir.0, &api_server.base, &["btc-updown-5m"]);
    let o = get(&st, "/api/overall", "");
    assert_eq!((rows_of(&o)[0]["pnl"].clone(), o["markets"].as_array().unwrap().len()), (json!(66.64), 1));
    let a = get(&st, "/api/address", &format!("market=btc-updown-5m&wallet={WB}"));
    assert_eq!(a["markets"].as_array().unwrap().len(), 1);
    assert_eq!(get(&st, "/api/watch", "market=all")["rows"][0]["pnl"], json!(66.64));
}

fn rows_of(v: &Value) -> &Vec<Value> {
    v["rows"].as_array().unwrap()
}

/// 结果缓存: 数据没变就用上次的; 数据变了, 刚算出来的(算得越久留得越久)先用着, 过了再重算
#[test]
fn slow_results_are_reused_for_a_moment() {
    let dir = Dir(std::env::temp_dir().join(format!("poly_reuse_{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let st = state(&dir.0, "http://127.0.0.1:9", &["btc-updown-5m"]);
    let n = std::cell::Cell::new(0);
    let ask = |fp: &str| {
        let r = cached(&st, "k".into(), fp.into(), |out| {
            n.set(n.get() + 1);
            out.write(&n.get()).map_err(|e| (500, e))
        });
        match r {
            Ok(Reply::Cached(gz)) => String::from_utf8(gunzip(&gz).unwrap()).unwrap(),
            _ => panic!(),
        }
    };
    // 假装上次算了 `took` 毫秒, 是 `ago` 毫秒以前算出来的
    let pretend = |took: u64, ago: u64| {
        let mut c = lock(&st.cache);
        let e = c.get_mut("k").unwrap();
        e.took = Duration::from_millis(took);
        e.made = Instant::now() - Duration::from_millis(ago);
    };
    assert_eq!((ask("a"), ask("a")), ("1".into(), "1".into()));
    // 数据变了: 上次算了 1 秒, 5 秒以内的先用着
    pretend(1000, 3000);
    assert_eq!(ask("b"), "1");
    pretend(1000, 5100);
    assert_eq!((ask("b"), ask("b")), ("2".into(), "2".into()));
    // 算得再久, 也只多用 10 秒
    pretend(60_000, 10_100);
    assert_eq!(ask("c"), "3");
    // 算得快的, 数据一变就是新的
    pretend(5, 100);
    assert_eq!(ask("d"), "4");
    // 数据没变、钱包类型有新的: 一分半钟以后重新贴
    st.engine.kinds_ver.fetch_add(1, Ordering::Relaxed);
    pretend(5, 80_000);
    assert_eq!(ask("d"), "4");
    pretend(5, 95_000);
    assert_eq!(ask("d"), "5");
    // 有新的昵称也一样; 昵称表还是旧的那版时算的, 记着是旧的, 过一阵还会再贴
    st.engine.names_ver.fetch_add(1, Ordering::Relaxed);
    pretend(5, 80_000);
    assert_eq!(ask("d"), "5");
    pretend(5, 95_000);
    assert_eq!(ask("d"), "6");
    pretend(5, 95_000);
    assert_eq!(ask("d"), "7");
    all_names(&st, &st.engine.open_store().unwrap()).unwrap();
    pretend(5, 95_000);
    assert_eq!(ask("d"), "8");
    pretend(5, 95_000);
    assert_eq!(ask("d"), "8");
    // 没算成: 不留着, 原来的也不动
    let bad = cached(&st, "x".into(), "a".into(), |_| Err((503, "忙".into())));
    assert!(matches!(bad, Err((503, _))) && !lock(&st.cache).contains_key("x"));
}

/// 打开缓存里没有的一轮, 接口不通: 几个页面同时要、反复刷新, 都只真的问一次, 不会一个接一个地等到超时; 通了以后照常打开。
/// Polymarket 上没有的也只问一次
#[test]
fn unknown_round_is_asked_once() {
    let dir = Dir(std::env::temp_dir().join(format!("poly_unknown_{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let (up, asked) = (Arc::new(AtomicBool::new(false)), Arc::new(std::sync::atomic::AtomicUsize::new(0)));
    let slug = format!("doge-updown-5m-{T}");
    let f = {
        let (up, asked, slug) = (up.clone(), asked.clone(), slug.clone());
        Fake::start(move |u| {
            if !u.starts_with("/events") {
                return Answer::json(json!({"data": []}));
            }
            asked.fetch_add(1, Ordering::Relaxed);
            if !up.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(150));
                return Answer::status(404);
            }
            let hit: Vec<Value> = asked_slugs(u).iter().filter(|a| **a == slug).map(|a| event(a, Some(true), 10.0)).collect();
            Answer::json(json!({"events": hit}))
        })
    };
    let st = state(&dir.0, &f.base, &["doge-updown-5m"]);
    let open = |slug: &str| text(&st, Method::GET, "/api/round", &format!("slug={slug}"), None).map_err(|e| e.0);
    let twelve = |slug: &str| std::thread::scope(|s| (0..12).map(|_| s.spawn(|| open(slug).err())).collect::<Vec<_>>().into_iter().map(|h| h.join().unwrap()).collect::<HashSet<_>>());
    assert_eq!(twelve(&slug), HashSet::from([Some(502)]));
    let first = asked.load(Ordering::Relaxed);
    assert_eq!(twelve(&slug), HashSet::from([Some(502)]));
    assert_eq!(asked.load(Ordering::Relaxed), first);
    up.store(true, Ordering::Relaxed);
    let none = format!("doge-updown-5m-{}", T + 300);
    assert_eq!(twelve(&none), HashSet::from([Some(404)]));
    assert_eq!(asked.load(Ordering::Relaxed), first + 1);
    st.engine.live.forget_failures();
    assert_eq!(twelve(&slug), HashSet::from([None]));
    assert_eq!(asked.load(Ordering::Relaxed), first + 2);
}

/// 停机不等慢的: 有人在等接口回话, 几秒也就走了(部署平台 10 秒就强杀); 后台的活同时收到信号, 不用等网页停完
#[test]
fn stopping_does_not_wait_for_slow_answers() {
    use std::io::Write;
    let dir = Dir(std::env::temp_dir().join(format!("poly_stop_{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let f = Fake::start(|_| {
        std::thread::sleep(Duration::from_secs(20));
        Answer::status(404)
    });
    let st = state(&dir.0, &f.base, &["doge-updown-5m"]);
    let background = {
        let e = st.engine.clone();
        std::thread::spawn(move || e.maintain_forever())
    };
    let (told, port) = std::sync::mpsc::channel();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let web = {
        let st = st.clone();
        std::thread::spawn(move || serve_until(st, "127.0.0.1:0", 4, |p| told.send(p).unwrap(), async { drop(stopped.await) }))
    };
    let mut c = std::net::TcpStream::connect(("127.0.0.1", port.recv().unwrap())).unwrap();
    c.write_all(format!("GET /api/round?slug=doge-updown-5m-{T} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes()).unwrap();
    while f.seen().is_empty() {
        std::thread::sleep(Duration::from_millis(5));
    }
    let began = Instant::now();
    stop.send(()).unwrap();
    web.join().unwrap().unwrap();
    assert!(began.elapsed() < DRAIN + Duration::from_secs(1), "{:?}", began.elapsed());
    assert!(background.is_finished());
}

/// 算好的合计按字节算上限: 装不下先丢最久没用的, 一份就超的不留
#[test]
fn memo_keeps_within_its_budget() {
    let mut m = Memo::new(100);
    for (k, n) in [("a", 40), ("b", 40)] {
        m.put(k.into(), "1".into(), n, Arc::new(k.to_string()));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(m.get::<String>("a", "1").as_deref().map(String::as_str), Some("a"));
    assert!(m.get::<String>("a", "2").is_none() && m.get::<u32>("a", "1").is_none());
    m.put("c".into(), "1".into(), 50, Arc::new(3u32));
    assert!(m.get::<String>("b", "1").is_none() && m.get::<String>("a", "1").is_some() && m.get::<u32>("c", "1").is_some());
    m.put("c".into(), "2".into(), 101, Arc::new(4u32));
    assert!(m.get::<u32>("c", "1").is_none() && m.get::<u32>("c", "2").is_none() && m.get::<String>("a", "1").is_some());
}

/// 起一条连接, 返回浏览器那一头
fn dial(st: &Arc<State>, crowded: &Arc<AtomicBool>, stop: &watch::Sender<bool>) -> DuplexStream {
    let (here, there) = tokio::io::duplex(4096);
    let crowded = crowded.clone();
    tokio::spawn(serve_conn(there, st.clone(), "203.0.113.5".parse().unwrap(), move || crowded.load(Ordering::Relaxed), stop.subscribe()));
    here
}

/// 收一个完整的响应; 隔多久收 1 KB
async fn reply(c: &mut DuplexStream, every: Duration) -> std::io::Result<Vec<u8>> {
    let (mut got, mut b) = (Vec::new(), [0; 1024]);
    loop {
        tokio::time::sleep(every).await;
        let n = c.read(&mut b).await?;
        got.extend_from_slice(&b[..n]);
        let head = got.windows(4).position(|w| w == b"\r\n\r\n").map(|i| (i + 4, String::from_utf8_lossy(&got[..i]).to_ascii_lowercase()));
        let len = head.and_then(|(i, h)| Some(i + h.split("content-length: ").nth(1)?.lines().next()?.parse::<usize>().ok()?));
        if n == 0 || len.is_some_and(|l| got.len() >= l) {
            return if len == Some(got.len()) { Ok(got) } else { Err(std::io::ErrorKind::UnexpectedEof.into()) };
        }
    }
}

/// 过多久对方断开(秒)
async fn closed(c: &mut DuplexStream) -> u64 {
    let (t, mut b) = (tokio::time::Instant::now(), [0; 4096]);
    while c.read(&mut b).await.is_ok_and(|n| n > 0) {}
    t.elapsed().as_secs()
}

/// 两次请求之间空着不断开(页面每 6 秒问一次, 不用每次重新连); 不发请求的、慢慢发的、收不下数据的很快断开。
/// 时间是假的, 不用真的等
#[test]
fn connections_are_kept_between_requests() {
    let dir = Dir(std::env::temp_dir().join(format!("poly_conn_{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let st = state(&dir.0, "http://127.0.0.1:9", &["btc-updown-5m"]);
    let s = Duration::from_secs;
    let ask = |path: &str| format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    let rt = tokio::runtime::Builder::new_current_thread().enable_time().start_paused(true).build().unwrap();
    rt.block_on(async {
        let (crowded, (stop, _keep)) = (Arc::new(AtomicBool::new(false)), watch::channel(false));
        // 隔 6 秒、隔一分钟再问, 还是这一条; 空够 65 秒才断
        let mut c = dial(&st, &crowded, &stop);
        for gap in [0, 6, 60, 6] {
            tokio::time::sleep(s(gap)).await;
            c.write_all(ask("/healthz").as_bytes()).await.unwrap();
            assert!(reply(&mut c, s(0)).await.unwrap().ends_with(b"\r\n\r\nok"), "空了 {gap} 秒");
        }
        assert_eq!(closed(&mut c).await, 65);
        // 连上不说话
        assert_eq!(closed(&mut dial(&st, &crowded, &stop)).await, 5);
        // 一秒发一个字节, 前面有没有问过都一样: 从第一个字节算起 5 秒
        for before in [false, true] {
            let mut c = dial(&st, &crowded, &stop);
            if before {
                c.write_all(ask("/healthz").as_bytes()).await.unwrap();
                reply(&mut c, s(0)).await.unwrap();
                tokio::time::sleep(s(30)).await;
            }
            let (t, mut sent) = (tokio::time::Instant::now(), 0);
            for b in ask("/healthz").bytes() {
                if c.write_all(&[b]).await.is_err() {
                    break;
                }
                sent += 1;
                tokio::time::sleep(s(1)).await;
            }
            assert!((5..=6).contains(&sent) && t.elapsed() <= s(6), "{before} {sent} {:?}", t.elapsed());
        }
        // 大页面慢慢收: 收两分多钟也不断(只要一直在收)
        let mut c = dial(&st, &crowded, &stop);
        c.write_all(ask("/js/views.js").as_bytes()).await.unwrap();
        let t = tokio::time::Instant::now();
        let got = reply(&mut c, Duration::from_millis(700)).await.unwrap();
        assert!(got.len() > 150_000 && t.elapsed() > s(120), "{} {:?}", got.len(), t.elapsed());
        // 收了一点就不收了: 15 秒
        c.write_all(ask("/js/views.js").as_bytes()).await.unwrap();
        c.read_exact(&mut [0; 100]).await.unwrap();
        tokio::time::sleep(s(20)).await;
        assert_eq!(closed(&mut c).await, 0);
        // 连接太多了: 空着的几秒就断, 给别人让位置
        let mut c = dial(&st, &crowded, &stop);
        c.write_all(ask("/healthz").as_bytes()).await.unwrap();
        reply(&mut c, s(0)).await.unwrap();
        tokio::time::sleep(s(12)).await;
        crowded.store(true, Ordering::Relaxed);
        assert!(closed(&mut c).await <= 5);
        // 连接再多, 响应还没收完的也不算空着: 停了 10 秒接着收, 一个字节都不少
        crowded.store(false, Ordering::Relaxed);
        let mut c = dial(&st, &crowded, &stop);
        c.write_all(ask("/js/views.js").as_bytes()).await.unwrap();
        let mut first = [0; 100];
        c.read_exact(&mut first).await.unwrap();
        crowded.store(true, Ordering::Relaxed);
        tokio::time::sleep(s(10)).await;
        let mut rest = Vec::new();
        let more = tokio::time::timeout(s(1), c.read_to_end(&mut rest)).await;
        assert!(more.is_err() && rest.len() + first.len() == got.len(), "{more:?} {} {}", rest.len(), got.len());
        // 看板要停了: 空着的马上断
        crowded.store(false, Ordering::Relaxed);
        let mut c = dial(&st, &crowded, &stop);
        c.write_all(ask("/healthz").as_bytes()).await.unwrap();
        reply(&mut c, s(0)).await.unwrap();
        stop.send(true).unwrap();
        assert_eq!(closed(&mut c).await, 0);
    });
}
