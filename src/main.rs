//! `poly`: Polymarket 涨跌市场(加密货币、商品、股指、个股、外汇)的盈亏统计。
//!
//! - `poly web`  网页看板(排行榜、全部市场、地址页、轮次复盘、观察列表)
//! - `poly rank` 某一天(或几天)某个市场所有地址的盈亏排行榜
//! - `poly pnl`  一个(或几个)地址每天的盈亏

mod api;
mod audit;
mod board;
mod chain;
mod clock;
mod disk;
#[cfg(test)]
mod fake;
mod live;
mod markets;
mod out;
mod overall;
mod pnl;
mod report;
mod store;
mod sync;
mod style;
mod tape;
mod versus;
mod web;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use clap::{Args, Parser, Subcommand};

use crate::api::{Budget, Client};
use crate::clock::Clock;
use crate::markets::Market;
use crate::store::TzRule;
use crate::sync::Engine;

#[derive(Parser)]
#[command(name = "poly", version, about = "Polymarket 涨跌市场(加密货币、商品、股指、个股、外汇, 共 110 个)的盈亏统计: 网页看板、排行榜、单地址每日盈亏")]
struct Cli {
    #[command(flatten)]
    common: Common,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args, Clone)]
struct Common {
    /// 管哪些市场, 逗号分隔(第一个是默认打开的); 不写就是全部 110 个
    #[arg(long, global = true, env = "POLY_SERIES", default_value = "")]
    series: String,
    /// 缓存放在哪个目录
    #[arg(long, global = true, env = "POLY_CACHE_DIR", default_value = "cache")]
    cache_dir: PathBuf,
    /// 按哪个时区划分每一天
    #[arg(long, global = true, env = "POLY_TZ", default_value = "Asia/Shanghai")]
    tz: String,
}

#[derive(Subcommand)]
enum Cmd {
    /// 网页看板
    Web(WebArgs),
    /// 盈利地址排行榜
    Rank(RankArgs),
    /// 单个(或几个)地址每天的盈亏
    Pnl(PnlArgs),
    /// 健康检查(容器用, 请求本地 /healthz)
    Healthcheck(HealthArgs),
}

#[derive(Args)]
struct HealthArgs {
    /// 看板监听端口
    #[arg(long, env = "PORT", default_value_t = 8787)]
    port: u16,
}

#[derive(Args)]
struct WebArgs {
    /// 监听的地址; 对外开放用 0.0.0.0(必须设访问密码)
    #[arg(long, env = "POLY_HOST", default_value = "127.0.0.1")]
    host: String,
    /// 端口(部署平台给的 PORT 优先)
    #[arg(long, env = "PORT", default_value_t = 8787)]
    port: u16,
    /// 自动补拉今天往前几天(含今天; 1–400)
    #[arg(long, env = "POLY_BACKFILL", default_value_t = 2)]
    backfill: u32,
    /// 几个线程同步(列轮次、拉成交; 1–16)
    #[arg(long, env = "POLY_WORKERS", default_value_t = 8)]
    workers: usize,
    /// 观察列表文件
    #[arg(long, env = "POLY_WATCHLIST", default_value = "watchlist.json")]
    watchlist: PathBuf,
    /// 备注名文件(默认和观察列表放在同一个目录)
    #[arg(long, env = "POLY_REMARKS")]
    remarks: Option<PathBuf>,
    /// 访问密码(至少 8 位); 推荐用环境变量 POLY_WEB_PASSWORD 或 POLY_WEB_PASSWORD_FILE(避免命令行参数暴露在 ps 里)
    #[arg(long, env = "POLY_WEB_PASSWORD", hide_env_values = true)]
    password: Option<String>,
    /// 从文件读访问密码(Docker secret 常用)
    #[arg(long, env = "POLY_WEB_PASSWORD_FILE")]
    password_file: Option<PathBuf>,
    /// 对外开放但不要密码(前面已经另有访问控制时才用)
    #[arg(long, env = "POLY_WEB_NO_PASSWORD", default_value_t = false, value_parser = clap::builder::BoolishValueParser::new())]
    no_password: bool,
    /// 只看缓存, 不在后台拉新数据
    #[arg(long, default_value_t = false)]
    offline: bool,
    /// 查钱包类型(是不是私钥地址 / API 用户)用的 Polygon RPC; 设成 off 不查
    #[arg(long, env = "POLY_RPC", default_value = chain::DEFAULT_RPC, hide_env_values = true)]
    rpc: String,
    /// 缓存只留最近几天(页面正在看的不删); 0 = 一直留着
    #[arg(long, env = "POLY_KEEP_DAYS", default_value_t = 0)]
    keep_days: u32,
    /// 网页服务处理线程数(2–64)
    #[arg(long, env = "POLY_WEB_THREADS", default_value_t = 16)]
    web_threads: usize,
    /// 网页大查询的缓存最多占多少内存(MB, 16-512): 算好的合计、压缩好的响应各不超过这么多
    #[arg(long, env = "POLY_CACHE_MB", default_value_t = 96)]
    cache_mb: usize,
}

#[derive(Args)]
struct RankArgs {
    /// 哪一天(YYYY-MM-DD), 默认今天
    #[arg(long)]
    date: Option<String>,
    /// 往前合计几天(含 --date 那天; 最多 60)
    #[arg(long, default_value_t = 1)]
    days: u32,
    /// 列前多少名
    #[arg(long, default_value_t = 30)]
    top: usize,
    /// 再把亏得最多的列多少名
    #[arg(long, default_value_t = 10)]
    bottom: usize,
    /// 全部名次写进这个 CSV 文件
    #[arg(long)]
    csv: Option<PathBuf>,
    /// 只看缓存, 不联网
    #[arg(long, default_value_t = false)]
    offline: bool,
    /// 缓存是按别的时区分日期的时, 把它改成 --tz 的时区(看板也要改成同一个时区再重启); 不写就报错、不动缓存
    #[arg(long, default_value_t = false)]
    rewrite_tz: bool,
}

#[derive(Args)]
struct PnlArgs {
    /// 地址, 多个用逗号分隔
    #[arg(long, env = "POLY_ADDRESS")]
    address: String,
    /// 看最近几天(最多 400)
    #[arg(long, default_value_t = 7)]
    days: u32,
    /// 到哪一天为止(默认今天)
    #[arg(long)]
    end: Option<String>,
    /// 缓存是按别的时区分日期的时, 把它改成 --tz 的时区(看板也要改成同一个时区再重启); 不写就报错、不动缓存
    #[arg(long, default_value_t = false)]
    rewrite_tz: bool,
}

/// 看板的参数写得超出范围: 写一行日志, 按离得最近的能用的数来(不拒绝启动: 别因为一个数写大了, 重新部署时看板起不来)
fn within<T: Ord + Copy + std::fmt::Display>(name: &str, v: T, lo: T, hi: T) -> T {
    let used = v.clamp(lo, hi);
    if used != v {
        log_ts("启动", &format!("{name} 写的是 {v}, 只能是 {lo} 到 {hi}, 按 {used} 来"));
    }
    used
}

/// 命令行的 --days: 超出范围直接报错, 免得少算了几天还不知道
fn days_arg(days: u32, max: u32) -> Result<u32, String> {
    if (1..=max).contains(&days) {
        Ok(days)
    } else {
        Err(format!("--days 只能是 1 到 {max}(写的是 {days})"))
    }
}

fn tz_rule(rewrite: bool) -> TzRule {
    if rewrite {
        TzRule::Rewrite
    } else {
        TzRule::Refuse
    }
}

pub fn log_ts(tag: &str, msg: &str) {
    let ts = jiff::Timestamp::from_second(Clock::now())
        .map(|t| t.strftime("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default();
    eprintln!("[{ts}] [{tag}] {msg}");
}

fn strip_matching_quotes(v: &str) -> &str {
    let v = v.trim();
    if v.len() >= 2 && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\''))) {
        &v[1..v.len() - 1]
    } else {
        v
    }
}

/// 读当前目录下的 `.env`(环境变量里已经有值的不覆盖); 仅接受 `POLY_*` 与 `PORT`
fn load_env() {
    if let Ok(text) = std::fs::read_to_string(".env") {
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            if let Some((k, v)) = line.split_once('=') {
                let k = k.trim();
                if !(k.starts_with("POLY_") || k == "PORT") {
                    continue;
                }
                let v = strip_matching_quotes(v);
                if std::env::var_os(k).map(|x| x.is_empty()).unwrap_or(true) && !v.is_empty() {
                    std::env::set_var(k, v);
                }
            }
        }
    }
    // 别的程序的环境变量里可能有不是文字的内容, 不能用 env::vars()(碰到就崩)
    let ours = |k: &std::ffi::OsStr| k.to_str().is_some_and(|k| k.starts_with("POLY_") || k == "PORT");
    let empty: Vec<_> = std::env::vars_os().filter(|(k, v)| ours(k) && v.to_str().is_some_and(|v| v.trim().is_empty())).map(|(k, _)| k).collect();
    for k in empty {
        std::env::remove_var(k);
    }
}

/// 终端里的显示宽度: 汉字、全角符号占两格
fn text_width(s: &str) -> usize {
    s.chars().map(|c| if (c as u32) >= 0x2E80 { 2 } else { 1 }).sum()
}

fn main() {
    load_env();
    let cli = Cli::parse();
    if let Err(e) = run(cli) {
        eprintln!("出错了: {e}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<(), String> {
    if let Cmd::Healthcheck(h) = cli.cmd {
        return cmd_healthcheck(h.port);
    }
    let clock = Clock::new(&cli.common.tz)?;
    // 只认识的市场、去重, 最多也就全部 110 个
    let list = markets::parse_list(&cli.common.series)?;
    let db = cli.common.cache_dir.join("poly.sqlite3");
    let client = Arc::new(Client::new());
    match cli.cmd {
        Cmd::Web(a) => cmd_web(a, client, db, clock, list),
        Cmd::Rank(a) => cmd_rank(a, client, db, clock, list[0]),
        Cmd::Pnl(a) => cmd_pnl(a, client, db, clock, list),
        Cmd::Healthcheck(_) => unreachable!(),
    }
}

fn cmd_healthcheck(port: u16) -> Result<(), String> {
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream};
    use std::time::Duration;
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(3)).map_err(|e| format!("连不上 127.0.0.1:{port}: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    stream
        .write_all(b"GET /healthz HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n")
        .map_err(|e| format!("发送 /healthz 失败: {e}"))?;
    let mut buf = [0u8; 64];
    let n = stream.read(&mut buf).map_err(|e| format!("读取 /healthz 失败: {e}"))?;
    let head = String::from_utf8_lossy(&buf[..n]);
    if head.starts_with("HTTP/1.0 200") || head.starts_with("HTTP/1.1 200") {
        Ok(())
    } else {
        Err(format!("健康检查未通过: {}", head.lines().next().unwrap_or("")))
    }
}

fn cmd_web(a: WebArgs, client: Arc<Client>, db: PathBuf, clock: Clock, list: Vec<&'static Market>) -> Result<(), String> {
    let from_file = match &a.password_file {
        Some(p) => {
            let s = std::fs::read_to_string(p).map_err(|e| format!("读不了密码文件 {}: {e}", p.display()))?;
            let s = s.trim_end_matches(['\r', '\n']).to_string();
            if s.is_empty() { None } else { Some(s) }
        }
        None => None,
    };
    let password = a.password.filter(|p| !p.is_empty()).or(from_file);
    if let Some(p) = &password {
        if p.chars().count() < 8 {
            return Err("访问密码至少 8 位(POLY_WEB_PASSWORD)".into());
        }
    }
    if !web::is_loopback(&a.host) && password.is_none() && !a.no_password {
        return Err(format!(
            "看板要在 {} 上对外开放, 必须设访问密码: 环境变量 POLY_WEB_PASSWORD=至少8位的密码\n\
             (前面已经另有访问控制的, 设 POLY_WEB_NO_PASSWORD=1 才可以不要密码)",
            a.host
        ));
    }
    let remarks = a.remarks.unwrap_or_else(|| a.watchlist.with_file_name("remarks.json"));
    let backfill = within("--backfill(POLY_BACKFILL)", a.backfill, 1, 400);
    let workers = within("--workers(POLY_WORKERS)", a.workers, 1, 16);
    let threads = within("--web-threads(POLY_WEB_THREADS)", a.web_threads, 2, 64);
    let cache_mb = within("--cache-mb(POLY_CACHE_MB)", a.cache_mb, 16, 512);
    let mut engine = Engine::new(client, db.clone(), clock, list.clone(), backfill, workers);
    engine.keep_days = a.keep_days;
    engine.offline = a.offline;
    // 等着接口的单轮页最多占网页线程的四分之一
    engine.live = live::Live::new((threads / 4).clamp(1, 4));
    let rpc = a.rpc.trim();
    if !a.offline && !rpc.is_empty() && rpc != "off" {
        engine.rpc = Some(chain::Rpc::new(rpc));
    }
    let engine = Arc::new(engine);
    engine.open_store()?;
    log_ts(
        "启动",
        &format!(
            "缓存={} 时区={} 市场={} 个({} 等) 自动补拉={} 天 cache_mb={}",
            db.display(),
            engine.clock.name,
            list.len(),
            list[0].label,
            backfill,
            cache_mb
        ),
    );
    let maint_handle = {
        // 按天汇总、写回 WAL、清理老数据(只看缓存时也要)
        let e = engine.clone();
        std::thread::spawn(move || e.maintain_forever())
    };
    let sync_handle = if !a.offline {
        let e = engine.clone();
        Some(std::thread::spawn(move || e.run_forever()))
    } else {
        None
    };
    let res = web::serve(
        engine.clone(),
        web::WebConfig {
            host: a.host,
            port: a.port,
            password,
            watch_path: a.watchlist,
            remarks_path: remarks,
            threads,
            cache_mb,
        },
    );
    log_ts("停机", "正在停止后台任务并回写 WAL ……");
    engine.shutdown();
    // 正在等接口回话的线程停不下来(一次请求最多 20 秒), 部署平台可等不了那么久: 等几秒就走。
    // 写了一半的事务 SQLite 下次打开时会自己撤掉, 那几轮重新拉
    let until = std::time::Instant::now() + SHUTDOWN_WAIT;
    let left = sync_handle.into_iter().chain([maint_handle]).filter(|h| {
        while !h.is_finished() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        !h.is_finished()
    });
    if left.count() > 0 {
        log_ts("停机", "还有请求没回来, 不等了");
    }
    engine.checkpoint();
    log_ts("停机", "优雅退出完成");
    res
}

/// 停机时最多等后台线程多久
const SHUTDOWN_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// 金额: 两位小数、三位一逗号, 取法和网页一样(见 report::cents)
fn money(x: f64) -> String {
    let sign = if x < 0.0 { "-" } else { "" };
    let v = report::cents(x.abs());
    let int = v.trunc() as u64;
    let frac = ((v - v.trunc()) * 100.0).round() as u64;
    let (int, frac) = if frac >= 100 { (int + 1, 0) } else { (int, frac) };
    let s = int.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("{sign}{out}.{frac:02}")
}

fn cmd_rank(a: RankArgs, client: Arc<Client>, db: PathBuf, clock: Clock, m: &'static Market) -> Result<(), String> {
    let end = a.date.unwrap_or_else(|| clock.today());
    if !Clock::valid_day(&end) {
        return Err(format!("日期写得不对: {end}"));
    }
    let first = Clock::first_day(&end, days_arg(a.days, 60)?).ok_or("日期写得不对")?;
    let days = Clock::days_between(&first, &end);
    let mut engine = Engine::new(client, db, clock, vec![m], 1, 4);
    engine.offline = a.offline;
    engine.patient = true;
    engine.tz_rule = tz_rule(a.rewrite_tz);
    let mut partial = false;
    if !a.offline {
        eprintln!("同步 {} {first} ~ {end} ……", m.label);
        let done = engine.sync_until_done(&days, true)?;
        partial = !done.failed.is_empty();
        for f in &done.failed {
            eprintln!("警告: {f}");
        }
        if done.held > 0 {
            eprintln!("有 {} 轮的成交还没对上(刚收盘, 或者接口暂时没给全), 先没算在内, 过几分钟再跑一次就有了", done.held);
        }
        eprintln!("{}(这次拉了 {} 轮)", if partial { "没有同步全, 下面的数字不完整" } else { "同步完了" }, done.rounds);
    }
    let store = engine.open_store()?;
    // 老缓存升级后盘前成交额还没补算完的(看板在后台慢慢算): 这里先算完再出结果
    while !store.look_only() {
        let (did, left) = store.backfill_pre_volume(sync::PRE_BATCH).map_err(|e| e.to_string())?;
        if did == 0 || left == 0 {
            break;
        }
        eprintln!("补算盘前成交额: 还剩 {left} 轮 ……");
    }
    let prog = report::progress(&store, m, &first, &end, Clock::now())?;
    let board = board::Board::load(&store, m.key, &first, &end).map_err(|e| format!("读缓存出错: {e}"))?;
    let names = store.all_names().map_err(|e| format!("读缓存出错: {e}"))?;
    let v = serde_json::to_value(board.json(m, &first, &end, &names, &prog)).map_err(|e| e.to_string())?;
    let rows = v["rows"].as_array().cloned().unwrap_or_default();
    println!(
        "\nPolymarket {}  {}{}  (时区 {})",
        m.label,
        first,
        if first == end { String::new() } else { format!(" ~ {end}") },
        engine.clock.name
    );
    println!(
        "已结算并统计 {} 轮 / 共 {} 轮;  {} 个地址, 成交额 {} USDC(其中盘前 {}), 估算手续费 {}",
        prog["fetched"],
        prog["total"],
        rows.len(),
        money(v["summary"]["volume"].as_f64().unwrap_or(0.0)),
        money(v["summary"]["pre_volume"].as_f64().unwrap_or(0.0)),
        money(v["summary"]["fees"].as_f64().unwrap_or(0.0))
    );
    let print = |i: usize, r: &serde_json::Value| {
        let rounds = r["rounds"].as_i64().unwrap_or(0);
        let wins = r["wins"].as_i64().unwrap_or(0);
        let name = r["name"].as_str().unwrap_or("");
        println!(
            "{:>5}  {:<42}  {:>14}  {:>14}  {:>12}  {:>5}  {:>6}  {}",
            i + 1,
            r["wallet"].as_str().unwrap_or(""),
            money(r["pnl"].as_f64().unwrap_or(0.0)),
            money(r["volume"].as_f64().unwrap_or(0.0)),
            money(r["pre_volume"].as_f64().unwrap_or(0.0)),
            rounds,
            report::win_pct(wins, rounds),
            name.chars().take(20).collect::<String>()
        );
    };
    println!("\n{:>5}  {:<42}  {:>14}  {:>14}  {:>12}  {:>5}  {:>6}  昵称", "名次", "地址", "盈亏", "成交额", "盘前成交额", "轮数", "胜率");
    for (i, r) in rows.iter().enumerate().take(a.top) {
        print(i, r);
    }
    if a.bottom > 0 && rows.len() > a.top {
        println!("  ……");
        let from = rows.len().saturating_sub(a.bottom).max(a.top);
        for (i, r) in rows.iter().enumerate().skip(from) {
            print(i, r);
        }
    }
    if let Some(path) = a.csv {
        let mut out = String::from("\u{feff}名次,地址,昵称,盈亏,成交额,轮数,赚钱的轮数,估算手续费,挂单成交额,吃单成交额,盘前成交额\n");
        for (i, r) in rows.iter().enumerate() {
            out.push_str(&format!(
                "{},{},{},{:.4},{:.2},{},{},{:.4},{:.2},{:.2},{:.2}\n",
                i + 1,
                web::csv_cell(r["wallet"].as_str().unwrap_or("")),
                web::csv_cell(r["name"].as_str().unwrap_or("")),
                r["pnl"].as_f64().unwrap_or(0.0),
                report::cents(r["volume"].as_f64().unwrap_or(0.0)),
                r["rounds"],
                r["wins"],
                r["fee"].as_f64().unwrap_or(0.0),
                report::cents(r["maker"].as_f64().unwrap_or(0.0)),
                report::cents(r["taker"].as_f64().unwrap_or(0.0)),
                report::cents(r["pre_volume"].as_f64().unwrap_or(0.0))
            ));
        }
        std::fs::write(&path, out).map_err(|e| format!("写不了 {}: {e}", path.display()))?;
        eprintln!("全部 {} 个地址写进了 {}", rows.len(), path.display());
    }
    if partial {
        // 退出码不是 0: 拿它写脚本的能发现
        return Err("没有同步全(见上面的警告), 这次的数字不完整, 过会儿再跑一次".into());
    }
    Ok(())
}

fn cmd_pnl(a: PnlArgs, client: Arc<Client>, db: PathBuf, clock: Clock, list: Vec<&'static Market>) -> Result<(), String> {
    let end = a.end.unwrap_or_else(|| clock.today());
    if !Clock::valid_day(&end) {
        return Err(format!("日期写得不对: {end}"));
    }
    let first = Clock::first_day(&end, days_arg(a.days, 400)?).ok_or("日期写得不对")?;
    let (s, _) = clock.bounds(&first).ok_or("日期写得不对")?;
    let (_, e) = clock.bounds(&end).ok_or("日期写得不对")?;
    let store = store::Store::open_opts(&db, &clock, tz_rule(a.rewrite_tz)).map_err(|e| e.to_string())?;
    let b = Budget::patient();
    let wanted: HashMap<&str, &Market> = list.iter().map(|m| (m.key, *m)).collect();
    for addr in a.address.split(',').map(|x| x.trim()) {
        if !addr.is_empty() && !web::is_address(&addr.to_ascii_lowercase()) {
            return Err(format!("地址写得不对: {addr}"));
        }
    }
    // 日涨跌(按日期命名的)开盘前好几天就能下单(周一那轮上周五就上架了, 碰上休市更早), 外汇周一那轮要开 72 小时,
    // 按时间段拉这个地址的成交会漏一部分; 所以先列出日期范围里的每一轮, 再按轮次拉这个地址在这几轮的全部成交
    let mut dated_conds: Vec<String> = Vec::new();
    let days = Clock::days_between(&first, &end);
    let now = Clock::now();
    for m in list.iter().filter(|m| m.dated()) {
        // 网页那边同步过的(那天过完 6 小时以后列过)就不用再问 Gamma
        let mut synced = true;
        for d in &days {
            let (_, de) = clock.bounds(d).ok_or("日期写得不对")?;
            let st = store.day_status(m.key, d, now).map_err(|e| e.to_string())?;
            if !(st.complete || st.listed_at >= de + 6 * 3600) {
                synced = false;
                break;
            }
        }
        if !synced {
            let (end_min, end_max) = m.end_window(s, e);
            let list = client.rounds_ending(m.series_id, &m.slug_prefix(), end_min, end_max, &b).map_err(|e| e.to_string())?;
            store.upsert_rounds(m.key, &list.rounds, &clock).map_err(|e| e.to_string())?;
        }
        for d in &days {
            dated_conds.extend(store.rounds_of(m.key, d).map_err(|e| e.to_string())?.into_iter().map(|r| r.condition_id));
        }
    }
    for addr in a.address.split(',').map(|x| x.trim().to_ascii_lowercase()).filter(|x| !x.is_empty()) {
        eprintln!("拉 {addr} 在 {first} ~ {end} 的成交 ……");
        // 按时间戳命名的轮次一般开盘前 24 小时上架、最长开 24 小时; 保险起见往前多拉两天(以前有提前一天半上架的), 往后多拉一天
        let fills = client.fills(&format!("user={addr}&start={}&end={}", s - 2 * 86_400, e + 86_400), &b).map_err(|e| e.to_string())?;
        let mut lost = fills.lost_total();
        let mut by_slug: BTreeMap<String, Vec<api::Fill>> = BTreeMap::new();
        for f in fills.fills {
            if f.wallet != addr {
                continue;
            }
            if let Some(m) = markets::of_slug(&f.slug) {
                if wanted.contains_key(m.key) && !m.dated() {
                    by_slug.entry(f.slug.clone()).or_default().push(f);
                }
            }
        }
        // 日涨跌的按轮次拉(和时间无关, 一次最多 20 轮)
        if !dated_conds.is_empty() {
            eprintln!("  再按轮次拉日涨跌 {} 轮的成交 ……", dated_conds.len());
        }
        for batch in dated_conds.chunks(20) {
            let fills = client.fills(&format!("user={addr}&condition={}", batch.join(",")), &b).map_err(|e| e.to_string())?;
            lost += fills.lost_total();
            for f in fills.fills {
                if f.wallet == addr && markets::of_slug(&f.slug).is_some_and(|m| wanted.contains_key(m.key)) {
                    by_slug.entry(f.slug.clone()).or_default().push(f);
                }
            }
        }
        // (日期 → (盈亏, 成交额, 轮数, 赚的轮数, 手续费, 盘前成交额)), 还有每个市场的
        let mut daily: BTreeMap<String, (f64, f64, i64, i64, f64, f64)> = BTreeMap::new();
        let mut per_market: BTreeMap<&str, (f64, f64, i64, i64, f64)> = BTreeMap::new();
        let mut open = 0;
        // 这些轮次的结算结果: 按时间戳命名的每个 (市场, 日期) 向 Gamma 列一次(比一轮一轮问快得多);
        // 日涨跌(上面按轮次拉的, 都已经在缓存里)还没结算的一轮一轮再问一次
        let mut need: BTreeMap<(&'static str, String), ()> = BTreeMap::new();
        let mut single: Vec<String> = Vec::new();
        by_slug.retain(|slug, _| match markets::slug_start(slug) {
            Some(ts) => {
                let d = clock.day_of(ts);
                d >= first && d <= end
            }
            // 日涨跌是按日期范围里的轮次拉的, 都在范围里
            None => true,
        });
        for slug in by_slug.keys() {
            let known = store.round(slug).map_err(|e| e.to_string())?.map(|r| r.pay().is_some()).unwrap_or(false);
            if !known {
                let m = markets::of_slug(slug).unwrap();
                match markets::slug_start(slug) {
                    Some(ts) => {
                        need.insert((m.key, clock.day_of(ts)), ());
                    }
                    None => single.push(slug.clone()),
                }
            }
        }
        for (mk, day) in need.keys() {
            let m = markets::find(mk).unwrap();
            let Some((ds, de)) = clock.bounds(day) else { continue };
            let (end_min, end_max) = m.end_window(ds, de);
            let list = client.rounds_ending(m.series_id, &m.slug_prefix(), end_min, end_max, &b).map_err(|e| e.to_string())?;
            store.upsert_rounds(m.key, &list.rounds, &clock).map_err(|e| e.to_string())?;
        }
        for slug in &single {
            if let Some(r) = client.round_by_slug(slug, &b).map_err(|e| e.to_string())? {
                store.upsert_rounds(markets::of_slug(slug).unwrap().key, &[r], &clock).map_err(|e| e.to_string())?;
            }
        }
        for (slug, fills) in by_slug {
            let mut row = store.round(&slug).map_err(|e| e.to_string())?;
            if row.is_none() {
                if let Some(r) = client.round_by_slug(&slug, &b).map_err(|e| e.to_string())? {
                    let m = markets::of_slug(&slug).unwrap();
                    store.upsert_rounds(m.key, &[r], &clock).map_err(|e| e.to_string())?;
                    row = store.round(&slug).map_err(|e| e.to_string())?;
                }
            }
            let Some(r) = row else { continue };
            if r.day < first || r.day > end {
                continue;
            }
            let Some(pay) = r.pay() else {
                open += 1;
                continue;
            };
            let mut infos = HashMap::new();
            infos.insert(r.condition_id.clone(), pnl::RoundInfo { slug: r.slug.clone(), fee_rate: r.fee_rate, fee_exp: r.fee_exp, start_ts: r.start_ts, end_ts: r.end_ts });
            let pos = pnl::aggregate(&fills, &infos);
            if pos.is_empty() {
                continue;
            }
            let p: f64 = pos.iter().map(|x| x.pnl(pay)).sum();
            let v: f64 = pos.iter().map(|x| x.volume()).sum();
            let fee: f64 = pos.iter().map(|x| x.fee).sum();
            let pre: f64 = pos.iter().map(|x| x.pre_volume()).sum();
            let d = daily.entry(r.day.clone()).or_default();
            d.0 += p;
            d.1 += v;
            d.2 += 1;
            d.3 += (p > 0.0) as i64;
            d.4 += fee;
            d.5 += pre;
            let mk = markets::find(&r.market).map(|m| m.label).unwrap_or("");
            let pm = per_market.entry(mk).or_default();
            pm.0 += p;
            pm.1 += v;
            pm.2 += 1;
            pm.3 += (p > 0.0) as i64;
            pm.4 += pre;
        }
        println!("\n地址 {addr}  {first} ~ {end}  (时区 {})", clock.name);
        println!("{:<10}  {:>14}  {:>14}  {:>12}  {:>6}  {:>6}  {:>10}", "日期", "盈亏", "成交额", "盘前成交额", "轮数", "胜率", "估算手续费");
        let mut tot = (0.0, 0.0, 0, 0, 0.0, 0.0);
        let line = |d: &str, x: &(f64, f64, i64, i64, f64, f64)| {
            println!(
                "{:<10}  {:>14}  {:>14}  {:>12}  {:>6}  {:>6}  {:>10}",
                d,
                money(x.0),
                money(x.1),
                money(x.5),
                x.2,
                report::win_pct(x.3, x.2),
                money(x.4)
            );
        };
        for d in Clock::days_between(&first, &end) {
            let x = daily.get(&d).cloned().unwrap_or_default();
            tot.0 += x.0;
            tot.1 += x.1;
            tot.2 += x.2;
            tot.3 += x.3;
            tot.4 += x.4;
            tot.5 += x.5;
            line(&d, &x);
        }
        line("合计", &tot);
        if !per_market.is_empty() {
            println!("\n各市场:");
            let mut v: Vec<_> = per_market.into_iter().collect();
            v.sort_by(|a, b| b.1 .0.abs().partial_cmp(&a.1 .0.abs()).unwrap_or(std::cmp::Ordering::Equal));
            // 市场名有中文(终端里一个汉字占两格), 按显示宽度对齐
            let w = v.iter().map(|(m, _)| text_width(m)).max().unwrap_or(0);
            for (m, x) in v {
                let pad = " ".repeat(w - text_width(m));
                println!("  {m}{pad}  盈亏 {:>12}  成交额 {:>12}  盘前 {:>10}  {} 轮", money(x.0), money(x.1), money(x.4), x.2);
            }
        }
        if open > 0 {
            println!("(另有 {open} 轮还没结算, 没算在内)");
        }
        if lost > 0 {
            println!("注意: 有 {lost} 行成交解不出来, 没算在内, 上面的数字可能不准");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_out_of_range() {
        assert_eq!([within("x", 0, 1, 16), within("x", 8, 1, 16), within("x", 99, 1, 16)], [1, 8, 16]);
        assert_eq!(days_arg(60, 60), Ok(60));
        assert!(days_arg(0, 60).is_err() && days_arg(61, 60).unwrap_err().contains("1 到 60(写的是 61)"));
    }

    #[test]
    fn money_format() {
        assert_eq!(money(1234567.891), "1,234,567.89");
        assert_eq!([money(1013.885), money(28.755)], ["1,013.89", "28.76"]);
        assert_eq!(money(-0.005), "-0.01");
        assert_eq!(money(999.999), "1,000.00");
        assert_eq!(money(0.0), "0.00");
    }
}
