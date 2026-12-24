//! 本地缓存(SQLite): 每一轮的信息、每一轮每个地址的持仓和盈亏、地址的昵称。
//!
//! 只缓存已经结算、成交已经拉完的轮次; 排行榜、地址页都是在这上面按天汇总出来的。

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::Serialize;

use crate::api::Round;
use crate::audit::{self, Audit};
use crate::chain::Kinds;
use crate::clock::Clock;
use crate::pnl::Pos;
use crate::tape::Tape;

pub type Result<T> = rusqlite::Result<T>;
/// 一个市场一段日期的轮次情况: (市场, 轮数, 已结算, 已拉完, 成交额)
pub type MarketSummary = (String, i64, i64, i64, f64);

const SCHEMA: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS rounds (
    slug TEXT PRIMARY KEY,
    market TEXT NOT NULL,
    day TEXT NOT NULL,
    start_ts INTEGER NOT NULL,
    end_ts INTEGER NOT NULL,
    event_id TEXT NOT NULL DEFAULT '',
    condition_id TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    pay_up REAL,
    pay_down REAL,
    closed INTEGER NOT NULL DEFAULT 0,
    fee_rate REAL NOT NULL DEFAULT 0,
    fee_exp REAL NOT NULL DEFAULT 1,
    volume REAL NOT NULL DEFAULT 0,
    token_up TEXT NOT NULL DEFAULT '',
    token_down TEXT NOT NULL DEFAULT '',
    fetched INTEGER NOT NULL DEFAULT 0,
    fills INTEGER NOT NULL DEFAULT 0,
    traders INTEGER NOT NULL DEFAULT 0,
    fetched_at INTEGER NOT NULL DEFAULT 0,
    -- 成交核对(见 audit.rs): 哪里没对上(空字符串 = 对上了, NULL = 还没查过)、最近一次核对的时间、吃单那边一共多少份
    flaw TEXT,
    checked_at INTEGER NOT NULL DEFAULT 0,
    taker_sh REAL
);
CREATE INDEX IF NOT EXISTS rounds_market_day ON rounds (market, day);
CREATE TABLE IF NOT EXISTS pos (
    slug TEXT NOT NULL,
    wallet TEXT NOT NULL,
    up_buy_sh REAL NOT NULL, up_buy_usd REAL NOT NULL, up_sell_sh REAL NOT NULL, up_sell_usd REAL NOT NULL,
    dn_buy_sh REAL NOT NULL, dn_buy_usd REAL NOT NULL, dn_sell_sh REAL NOT NULL, dn_sell_usd REAL NOT NULL,
    taker_usd REAL NOT NULL, maker_usd REAL NOT NULL, fee REAL NOT NULL,
    fills INTEGER NOT NULL, first_ts INTEGER NOT NULL, last_ts INTEGER NOT NULL,
    pnl REAL NOT NULL,
    buy_pre REAL NOT NULL DEFAULT 0, buy_late REAL NOT NULL DEFAULT 0,
    taker_pre REAL NOT NULL DEFAULT 0, maker_pre REAL NOT NULL DEFAULT 0,
    PRIMARY KEY (slug, wallet)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS pos_wallet ON pos (wallet);
CREATE TABLE IF NOT EXISTS names (wallet TEXT PRIMARY KEY, name TEXT NOT NULL) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS names_lower ON names (lower(name));
-- rev: 这一天的盈亏数据每变一次换一个新的版本号(见 Store::bump), 页面和结果缓存据此知道要不要重算
CREATE TABLE IF NOT EXISTS days (
    market TEXT NOT NULL, day TEXT NOT NULL, listed_at INTEGER NOT NULL DEFAULT 0, complete INTEGER NOT NULL DEFAULT 0,
    rev INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (market, day)
) WITHOUT ROWID;
-- 每一轮的逐笔成交(压缩过的, 格式见 tape.rs)
CREATE TABLE IF NOT EXISTS tapes (slug TEXT PRIMARY KEY, data BLOB NOT NULL);
-- 钱包类型(链上查的, 见 chain.rs): eoa / deposit / proxy / safe / contract / none
CREATE TABLE IF NOT EXISTS wallet_kinds (wallet TEXT PRIMARY KEY, kind TEXT NOT NULL, checked_at INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS rounds_day ON rounds (day);
-- 按天汇总(统计完的日子才有): 每个市场每天每个地址一行, 多天的排行榜直接加这张表, 不用再扫 pos。
-- rollups 里有 (市场, 日期) 才说明这一天汇总好了; 这一天有轮次重新统计时两张表一起删掉, 等后台重建
CREATE TABLE IF NOT EXISTS wday (
    market TEXT NOT NULL, day TEXT NOT NULL, wallet TEXT NOT NULL,
    pnl REAL NOT NULL, volume REAL NOT NULL, rounds INTEGER NOT NULL, wins INTEGER NOT NULL, fee REAL NOT NULL,
    maker REAL NOT NULL, taker REAL NOT NULL, first_ts INTEGER NOT NULL, last_ts INTEGER NOT NULL,
    buy REAL NOT NULL, sell REAL NOT NULL, buy_sh REAL NOT NULL, buy_pre REAL NOT NULL, buy_late REAL NOT NULL,
    both_rounds INTEGER NOT NULL, sold_rounds INTEGER NOT NULL, pair_rounds INTEGER NOT NULL, pair_low INTEGER NOT NULL,
    taker_rounds INTEGER NOT NULL, hours INTEGER NOT NULL,
    taker_pre REAL NOT NULL DEFAULT 0, maker_pre REAL NOT NULL DEFAULT 0,
    PRIMARY KEY (market, day, wallet)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS wday_wallet ON wday (wallet);
CREATE INDEX IF NOT EXISTS wday_day ON wday (day);
CREATE TABLE IF NOT EXISTS rollups (market TEXT NOT NULL, day TEXT NOT NULL, built_at INTEGER NOT NULL, PRIMARY KEY (market, day)) WITHOUT ROWID;
-- 老缓存升级时还要从逐笔成交补算盘前成交额的轮次(后台分批做, 做完就空了; 见 backfill_pre_volume)
CREATE TABLE IF NOT EXISTS pre_todo (slug TEXT PRIMARY KEY) WITHOUT ROWID;
"#;

/// 每个连接都要设的(连接会复用, 只在打开时设一次)
const PRAGMAS: &str = r#"
PRAGMA synchronous = NORMAL;
PRAGMA journal_size_limit = 67108864;
PRAGMA temp_store = MEMORY;
PRAGMA cache_size = -4096;
PRAGMA mmap_size = 67108864;
"#;

/// 每个连接留几条准备好的语句(默认 16 条不够用: 安排同步、存成交、看页面各要十几条)
const STATEMENTS: usize = 80;
/// 别的连接正在写时, 最多排队等多久
const BUSY_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// 主动拒绝的操作(不是 SQLite 自己的错): 给人看的说明放在里面
fn refused(msg: String) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT), Some(msg))
}

/// 测试用: 磁盘写满了的错误
#[cfg(test)]
pub fn disk_full() -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL), None)
}

/// 是不是磁盘写满了
pub fn is_full(e: &rusqlite::Error) -> bool {
    e.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull)
}

/// 一张表有哪些列、各自的默认值; 没有这张表就是空的
fn columns(conn: &Connection, table: &str) -> Result<Vec<(String, Option<String>)>> {
    let mut st = conn.prepare("SELECT name, dflt_value FROM pragma_table_info(?1)")?;
    let it = st.query_map([table], |r| Ok((r.get(0)?, r.get(1)?)))?;
    it.collect()
}

/// 一串名字 → SQL 里 json_each 用的 JSON 数组
fn json_list(items: &[&str]) -> String {
    serde_json::to_string(items).unwrap_or_else(|_| "[]".into())
}

/// 金额列的类型
const AMOUNT: &str = "REAL NOT NULL DEFAULT 0";

/// 清理老数据时一个事务删几轮
const PRUNE_BATCH: i64 = 16;

/// 收盘后多久再补抓一次成交(接口偶尔晚几十秒才把最后几笔收进去)
pub const REFETCH_AFTER: i64 = 900;
/// 收盘这么久以后列出来的成交额要是和存的一样多, 就不用补抓了(比 REFETCH_AFTER 早, 正常的都走这条)
pub const CONFIRM_AFTER: i64 = 600;
/// 没对上的轮次, 这么久还没对上就不再补查
const RECHECK_UNTIL: i64 = 3 * 86_400;

/// 收盘了的一轮: (slug, 市场, 日期, 收盘时间)
pub type Closed = (String, String, String, i64);

/// 统计得早、还没确认过成交拉全了的轮次(索引 rounds_unsure 就是这个条件, 查的时候要一字不差才用得上它)
fn unsure() -> String {
    format!("fetched = 1 AND fetched_at > 0 AND fetched_at < end_ts + {REFETCH_AFTER} AND checked_at < end_ts + {REFETCH_AFTER}")
}

#[derive(Debug, Clone, Serialize)]
pub struct RoundRow {
    pub slug: String,
    pub market: String,
    pub day: String,
    pub start_ts: i64,
    pub end_ts: i64,
    pub condition_id: String,
    pub title: String,
    /// Up 每份结算拿回多少(1 / 0 / 0.5), 没结算是 null
    pub pay_up: Option<f64>,
    pub pay_down: Option<f64>,
    pub closed: bool,
    pub fee_rate: f64,
    pub fee_exp: f64,
    /// Gamma 给的"成交额": 其实是成交份数, 不是金额; 没给是 0
    pub volume: f64,
    pub fetched: bool,
    pub fills: i64,
    pub traders: i64,
    /// 成交哪里没对上(空 = 没发现问题)
    pub flaw: String,
    /// 拉到的成交里吃单那边一共多少份(还没拉、没核对过是 None)
    pub taker_sh: Option<f64>,
}

/// 一轮的盈亏是按什么算的: 开盘、收盘时间, 手续费的费率和指数
pub type Basis = (i64, i64, f64, f64);

impl RoundRow {
    pub fn pay(&self) -> Option<(f64, f64)> {
        Some((self.pay_up?, self.pay_down?))
    }
    pub fn basis(&self) -> Basis {
        (self.start_ts, self.end_ts, self.fee_rate, self.fee_exp)
    }
    /// 成交了多少份: Gamma 给的和自己数的取多的那个; 都不知道是 None
    pub fn shares(&self) -> Option<f64> {
        let known = self.volume > 0.0 || self.taker_sh.is_some();
        known.then(|| self.volume.max(self.taker_sh.unwrap_or(0.0)))
    }
}

/// 一个地址在一段时间里的合计
#[derive(Debug, Clone, Default, Serialize)]
pub struct Agg {
    pub wallet: String,
    pub pnl: f64,
    pub volume: f64,
    pub rounds: i64,
    pub wins: i64,
    pub fee: f64,
    pub maker: f64,
    pub taker: f64,
    pub first_ts: i64,
    pub last_ts: i64,
    // 下面是判断交易类型(style.rs)用的
    /// 买入、卖出金额, 买入份数
    pub buy: f64,
    pub sell: f64,
    pub buy_sh: f64,
    /// 开盘前 / 最后两段买入的金额
    pub buy_pre: f64,
    pub buy_late: f64,
    /// Up、Down 两边都有成交的轮数
    pub both_rounds: i64,
    /// 中途卖出过的轮数
    pub sold_rounds: i64,
    /// 两边都买了的轮数、其中两边均价加起来不到 0.97 的轮数
    pub pair_rounds: i64,
    pub pair_low: i64,
    /// 有主动吃单的轮数
    pub taker_rounds: i64,
    /// 有成交的钟点数(按开盘时刻)
    pub active_hours: i64,
    /// 开盘前成交的金额: 吃单的、挂单的(盘前成交额)
    pub taker_pre: f64,
    pub maker_pre: f64,
    /// 有成交的日子: 第 i 位是这段日期的第 i 天(最多 60 天)
    pub days: u64,
}

impl Agg {
    /// 盘前成交额(和 volume 同一个口径: 挂单 + 吃单)
    pub fn pre_volume(&self) -> f64 {
        self.taker_pre + self.maker_pre
    }
}

/// 一个市场里一个地址的合计, 只有"全部市场"要用的几列(几十万个, 越小越好)
#[derive(Debug, Clone, Copy, Default)]
pub struct Total {
    pub pnl: f64,
    pub volume: f64,
    pub fee: f64,
    pub maker: f64,
    pub taker: f64,
    pub taker_pre: f64,
    pub maker_pre: f64,
    pub rounds: u32,
    pub wins: u32,
}

impl Total {
    /// 盘前成交额(和 volume 同一个口径: 挂单 + 吃单)
    pub fn pre_volume(&self) -> f64 {
        self.taker_pre + self.maker_pre
    }
    pub fn add(&mut self, t: &Total) {
        self.pnl += t.pnl;
        self.volume += t.volume;
        self.fee += t.fee;
        self.maker += t.maker;
        self.taker += t.taker;
        self.taker_pre += t.taker_pre;
        self.maker_pre += t.maker_pre;
        self.rounds += t.rounds;
        self.wins += t.wins;
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DayStatus {
    pub total: i64,
    pub resolved: i64,
    pub fetched: i64,
    pub ended: i64,
    pub listed_at: i64,
    pub complete: bool,
    /// 已统计 / 已结算的轮次里最晚的收盘时间(没有是 0)
    pub last_fetched: i64,
    pub last_resolved: i64,
    /// 这一天开盘的轮次里最晚的收盘时间(没有轮次是 0)
    pub max_end: i64,
    /// 统计了、但成交没对上的轮数
    pub flawed: i64,
}

/// 一个市场某一天里一轮的统计(轮次复盘用)
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RoundStat {
    /// 赚得最多 / 亏得最多的地址和盈亏
    pub best: (String, f64),
    pub worst: (String, f64),
    /// 成交额(按吃单那一边算, 每笔撮合只算一次)和其中开盘前成交的
    pub taker: f64,
    pub taker_pre: f64,
}

/// 缓存里现有的一轮(存新列出来的轮次时比一比变了没有)
struct KnownRound {
    day: String,
    info: Round,
    fetched: bool,
    flaw: Option<String>,
    taker_sh: Option<f64>,
}

impl KnownRound {
    /// 已经算好的盈亏还作数吗: 结算价、开收盘时间、费率有一样变了就要重新统计。新列出来的没写结算价的不算变
    fn stale_result(&self, new: &Round) -> bool {
        let old = &self.info;
        let moved = |a: f64, b: f64| (a - b).abs() > 1e-9;
        let pay = match (old.pay, new.pay) {
            (Some(a), Some(b)) => moved(a.0, b.0) || moved(a.1, b.1),
            (None, Some(_)) => true,
            (_, None) => false,
        };
        // 新列出来的没写费率(-1): 不算变, 留着原来的
        let fee = new.fee_rate >= 0.0 && (moved(old.fee_rate, new.fee_rate) || moved(old.fee_exp, new.fee_exp));
        pay || fee || (old.start_ts, old.end_ts) != (new.start_ts, new.end_ts)
    }

    /// 和新列出来的有没有不一样(要不要写)
    fn differs(&self, new: &Round, clock: &Clock) -> bool {
        let mut old = self.info.clone();
        // 已经知道的结算价不会被"没结算"盖掉; 新列出来的没写成交额时留着原来的
        if new.pay.is_none() {
            old.pay = None;
        }
        if new.volume <= 0.0 {
            old.volume = new.volume;
        }
        if new.condition_id.is_empty() {
            old.condition_id.clear();
        }
        if new.fee_rate < 0.0 {
            (old.fee_rate, old.fee_exp) = (new.fee_rate, new.fee_exp);
        }
        old != *new || self.day != clock.day_of(new.start_ts)
    }
}

/// 一轮统计好了要存的东西
pub struct RoundSave<'a> {
    pub slug: &'a str,
    pub pay: (f64, f64),
    pub basis: Basis,
    pub pos: Vec<Pos>,
    pub fills: usize,
    pub tape: Vec<u8>,
    pub audit: Audit,
}

pub struct Store {
    pub conn: Connection,
}

const ROUND_COLS: &str = "slug, market, day, start_ts, end_ts, condition_id, title, pay_up, pay_down, closed, fee_rate, fee_exp, volume, fetched, fills, traders, flaw, taker_sh";
/// ROUND_COLS 有几列
const ROUND_N: usize = 18;

fn round_from(row: &rusqlite::Row<'_>, at: usize) -> Result<RoundRow> {
    Ok(RoundRow {
        slug: row.get(at)?,
        market: row.get(at + 1)?,
        day: row.get(at + 2)?,
        start_ts: row.get(at + 3)?,
        end_ts: row.get(at + 4)?,
        condition_id: row.get(at + 5)?,
        title: row.get(at + 6)?,
        pay_up: row.get(at + 7)?,
        pay_down: row.get(at + 8)?,
        closed: row.get::<_, i64>(at + 9)? != 0,
        fee_rate: row.get(at + 10)?,
        fee_exp: row.get(at + 11)?,
        volume: row.get(at + 12)?,
        fetched: row.get::<_, i64>(at + 13)? != 0,
        fills: row.get(at + 14)?,
        traders: row.get(at + 15)?,
        flaw: row.get::<_, Option<String>>(at + 16)?.unwrap_or_default(),
        taker_sh: row.get(at + 17)?,
    })
}

const POS_COLS: &str = "p.slug, p.wallet, p.up_buy_sh, p.up_buy_usd, p.up_sell_sh, p.up_sell_usd, p.dn_buy_sh, p.dn_buy_usd, p.dn_sell_sh, p.dn_sell_usd, p.taker_usd, p.maker_usd, p.fee, p.fills, p.first_ts, p.last_ts, p.pnl, p.buy_pre, p.buy_late, p.taker_pre, p.maker_pre";

fn pos_from(row: &rusqlite::Row<'_>, at: usize) -> Result<(Pos, f64)> {
    Ok((
        Pos {
            slug: row.get(at)?,
            wallet: row.get(at + 1)?,
            buy_sh: [row.get(at + 2)?, row.get(at + 6)?],
            buy_usd: [row.get(at + 3)?, row.get(at + 7)?],
            sell_sh: [row.get(at + 4)?, row.get(at + 8)?],
            sell_usd: [row.get(at + 5)?, row.get(at + 9)?],
            taker_usd: row.get(at + 10)?,
            maker_usd: row.get(at + 11)?,
            fee: row.get(at + 12)?,
            fills: row.get::<_, i64>(at + 13)? as u32,
            first_ts: row.get(at + 14)?,
            last_ts: row.get(at + 15)?,
            buy_pre: row.get(at + 17)?,
            buy_late: row.get(at + 18)?,
            taker_pre: row.get(at + 19)?,
            maker_pre: row.get(at + 20)?,
        },
        row.get(at + 16)?,
    ))
}

/// wday 表里一天的合计列(和下面 DAY_AGG 一一对应)
const DAY_COLS: &str = "pnl, volume, rounds, wins, fee, maker, taker, first_ts, last_ts, buy, sell, buy_sh, buy_pre, buy_late, both_rounds, sold_rounds, pair_rounds, pair_low, taker_rounds, hours, taker_pre, maker_pre";

/// 从 pos 算一个地址一天的合计
const DAY_AGG: &str = "SUM(p.pnl), SUM(p.taker_usd + p.maker_usd), COUNT(*), SUM(p.pnl > 0), SUM(p.fee), SUM(p.maker_usd), SUM(p.taker_usd), MIN(p.first_ts), MAX(p.last_ts),
    SUM(p.up_buy_usd + p.dn_buy_usd), SUM(p.up_sell_usd + p.dn_sell_usd), SUM(p.up_buy_sh + p.dn_buy_sh), SUM(p.buy_pre), SUM(p.buy_late),
    SUM(p.up_buy_sh + p.up_sell_sh > 0 AND p.dn_buy_sh + p.dn_sell_sh > 0),
    SUM(p.up_sell_sh + p.dn_sell_sh > 0),
    SUM(p.up_buy_sh > 0 AND p.dn_buy_sh > 0),
    SUM(p.up_buy_sh > 0 AND p.dn_buy_sh > 0 AND p.up_buy_usd / p.up_buy_sh + p.dn_buy_usd / p.dn_buy_sh < 0.97),
    SUM(p.taker_usd > 0.000003), -- 一轮里主动吃单额只有百万分之几(浮点误差)的不算吃过单
    COUNT(DISTINCT r.start_ts / 3600),
    SUM(p.taker_pre), SUM(p.maker_pre)";

/// 把每天的合计再加起来(钟点数: 每个钟点只属于一天, 各天加起来就是一共几个钟点; 半点时区会多算一点点)。
/// `first`: SQL 里第一天是哪个参数; 最后一列是哪几天有成交(一天一位, 每天只有一行, 加起来就是并起来)
fn agg_select(first: &str) -> String {
    format!(
        "SUM(pnl), SUM(volume), SUM(rounds), SUM(wins), SUM(fee), SUM(maker), SUM(taker), MIN(first_ts), MAX(last_ts),
         SUM(buy), SUM(sell), SUM(buy_sh), SUM(buy_pre), SUM(buy_late), SUM(both_rounds), SUM(sold_rounds), SUM(pair_rounds), SUM(pair_low),
         SUM(taker_rounds), SUM(hours), SUM(taker_pre), SUM(maker_pre), SUM(1 << (julianday(day) - julianday({first})))"
    )
}

/// 一轮里每个地址开盘前成交的金额: 地址序号(`Tape::wallets`) → (吃单, 挂单); 和 pnl::aggregate 同一条: 成交时间早于开盘
fn pre_of(t: &Tape, start_ts: i64) -> HashMap<u32, (f64, f64)> {
    let mut pre: HashMap<u32, (f64, f64)> = HashMap::new();
    for f in t.fills.iter().filter(|f| f.ts < start_ts) {
        let e = pre.entry(f.wallet).or_default();
        if f.taker {
            e.0 += f.size * f.price;
        } else {
            e.1 += f.size * f.price;
        }
    }
    pre
}

/// 每个 (市场, 日期, 地址) 一行: 汇总好的日子读 wday, 没汇总的(今天、还在统计的)现从 pos 算
fn day_rows(wday_where: &str, pos_where: &str, join: &str) -> String {
    format!(
        "SELECT market, day, wallet, {DAY_COLS} FROM wday WHERE {wday_where}
         UNION ALL
         SELECT r.market, r.day, p.wallet, {DAY_AGG} FROM rounds r {join} pos p ON p.slug = r.slug
          WHERE {pos_where} AND r.fetched = 1 AND NOT EXISTS (SELECT 1 FROM rollups u WHERE u.market = r.market AND u.day = r.day)
          GROUP BY r.market, r.day, p.wallet"
    )
}

fn agg_from(row: &rusqlite::Row<'_>, wallet_at: usize, at: usize) -> Result<Agg> {
    Ok(Agg {
        wallet: row.get(wallet_at)?,
        pnl: row.get(at)?,
        volume: row.get(at + 1)?,
        rounds: row.get(at + 2)?,
        wins: row.get(at + 3)?,
        fee: row.get(at + 4)?,
        maker: row.get(at + 5)?,
        taker: row.get(at + 6)?,
        first_ts: row.get(at + 7)?,
        last_ts: row.get(at + 8)?,
        buy: row.get(at + 9)?,
        sell: row.get(at + 10)?,
        buy_sh: row.get(at + 11)?,
        buy_pre: row.get(at + 12)?,
        buy_late: row.get(at + 13)?,
        both_rounds: row.get(at + 14)?,
        sold_rounds: row.get(at + 15)?,
        pair_rounds: row.get(at + 16)?,
        pair_low: row.get(at + 17)?,
        taker_rounds: row.get(at + 18)?,
        active_hours: row.get(at + 19)?,
        taker_pre: row.get(at + 20)?,
        maker_pre: row.get(at + 21)?,
        days: row.get::<_, i64>(at + 22)? as u64,
    })
}

/// 时区和缓存的不一样时怎么办
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TzRule {
    /// 把缓存改成现在的时区(看板启动时, 或者命令行明确写了 `--rewrite-tz`)
    Rewrite,
    /// 报错, 不动缓存(命令行、只看缓存时)
    Refuse,
}

impl Store {
    #[cfg(test)]
    pub fn open(path: &Path, clock: &Clock) -> Result<Store> {
        Self::open_opts(path, clock, TzRule::Rewrite)
    }

    pub fn open_opts(path: &Path, clock: &Clock, tz: TzRule) -> Result<Store> {
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() && !dir.exists() && std::fs::create_dir_all(dir).is_ok() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
                }
            }
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_WAIT)?;
        conn.set_prepared_statement_cache_capacity(STATEMENTS);
        // 全新的文件要先换成 WAL, SQLite 做这一步时不排队: 几个程序同时建同一份缓存, 会马上报"锁住了"。等一等再来(这些语句重复跑没关系)
        let t0 = std::time::Instant::now();
        while let Err(e) = conn.execute_batch(SCHEMA) {
            if e.sqlite_error_code() != Some(rusqlite::ErrorCode::DatabaseBusy) || t0.elapsed() > BUSY_WAIT {
                return Err(e);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        conn.execute_batch(PRAGMAS)?;
        let store = Store { conn };
        store.check_tz(clock, tz)?;
        store.migrate()?;
        let fixed = store.repair_days(clock)?;
        if fixed > 0 {
            eprintln!("[缓存] 有 {fixed} 轮记的日期和时区 {} 对不上(以前用别的时区改过这份缓存), 已经改正, 这几天会重新汇总", clock.name);
        }
        let _ = store.conn.execute_batch("PRAGMA optimize(0x10002);");
        Ok(store)
    }

    /// 磁盘写满了, 升级老缓存要写的几 KB 也写不进去(老版本会一直写到满为止): 只读打开, 以前的数据照样能看。
    /// 老缓存里没有的列、表, 用临时视图、临时表补上默认值(临时的都在内存里, 不占磁盘)。腾出地方以后再 `open` 就升级好了
    pub fn open_look_only(path: &Path, clock: &Clock) -> Result<Store> {
        let flags = OpenFlags::default() - OpenFlags::SQLITE_OPEN_READ_WRITE - OpenFlags::SQLITE_OPEN_CREATE;
        let conn = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.busy_timeout(BUSY_WAIT)?;
        conn.set_prepared_statement_cache_capacity(STATEMENTS);
        conn.execute_batch(PRAGMAS)?;
        let store = Store { conn };
        // 时区不一样的要把日期都改一遍, 现在改不了
        store.check_tz(clock, TzRule::Refuse)?;
        let new = Connection::open_in_memory()?;
        new.execute_batch(SCHEMA)?;
        let mut tables = new.prepare("SELECT name, sql FROM sqlite_schema WHERE type = 'table'")?;
        for t in tables.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (name, sql) = t?;
            let have = columns(&store.conn, &name)?;
            let lack: String = columns(&new, &name)?
                .into_iter()
                .filter(|(c, _)| have.iter().all(|(h, _)| h != c))
                .map(|(c, v)| format!(", {} AS {c}", v.unwrap_or_else(|| "NULL".into())))
                .collect();
            if have.is_empty() {
                store.conn.execute_batch(&sql.replacen("CREATE TABLE", "CREATE TEMP TABLE", 1))?;
            } else if !lack.is_empty() {
                store.conn.execute_batch(&format!("CREATE TEMP VIEW {name} AS SELECT *{lack} FROM main.{name}"))?;
            }
        }
        Ok(store)
    }

    /// 只能看、不能写(见 open_look_only)
    pub fn look_only(&self) -> bool {
        self.conn.is_readonly(rusqlite::MAIN_DB).unwrap_or(false)
    }

    /// 已经用 `open` 打开过一次(建表、升级都做过了): 只连上、设 PRAGMA。
    /// 文件没了就报错, 不新建: 运行中缓存被删掉时, 悄悄换成空的会让每个页面都变成"没有数据"
    pub fn open_fast(path: &Path) -> Result<Store> {
        let conn = Connection::open_with_flags(path, OpenFlags::default() - OpenFlags::SQLITE_OPEN_CREATE)?;
        conn.busy_timeout(BUSY_WAIT)?;
        conn.set_prepared_statement_cache_capacity(STATEMENTS);
        conn.execute_batch(PRAGMAS)?;
        Ok(Store { conn })
    }

    /// 后台空闲时、退出时: 把 WAL 写回主库并截短。截短要等正在读的都读完, 等的时候占着写锁, 所以最多等四分之一秒, 等不到就下次再说
    pub fn checkpoint(&self) -> Result<(i64, i64, i64)> {
        self.conn.busy_timeout(std::time::Duration::from_millis(250))?;
        let r = self.conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)));
        self.conn.busy_timeout(BUSY_WAIT)?;
        r
    }

    /// 忙碌期增量回写 WAL(不阻塞读者)
    pub fn checkpoint_passive(&self) -> Result<(i64, i64, i64)> {
        self.conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
    }

    /// 让 SQLite 更新统计信息(选对索引)
    pub fn optimize(&self) -> Result<()> {
        self.conn.execute_batch("PRAGMA optimize")
    }

    /// 在 BEGIN IMMEDIATE 里跑: 先拿写锁(别人在写就排队等)。先读后写的一律用它 —— 普通事务读完再去拿写锁,
    /// 中间只要有别的连接写过, SQLite 会马上报"锁住了", 等多久都没用
    fn immediate<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let r = f().and_then(|v| self.conn.execute_batch("COMMIT").map(|_| v));
        if r.is_err() && !self.conn.is_autocommit() {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
        r
    }

    #[cfg(test)]
    pub fn memory(clock: &Clock) -> Result<Store> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA)?;
        let store = Store { conn };
        store.check_tz(clock, TzRule::Rewrite)?;
        Ok(store)
    }

    fn migrate(&self) -> Result<()> {
        // 成交核对、数据版本号用的列(加上就行, 很快)。老轮次核对过没有是空的, 后台拿存下来的逐笔成交补查(audit_old)。
        // 要排在最前面: 后面的升级会用到这几列
        self.upgrade("audit", || {
            self.add_columns("rounds", &["flaw"], "TEXT")?;
            self.add_columns("rounds", &["checked_at"], "INTEGER NOT NULL DEFAULT 0")?;
            self.add_columns("rounds", &["taker_sh"], "REAL")?;
            self.add_columns("days", &["rev"], "INTEGER NOT NULL DEFAULT 0")?;
            self.conn.execute_batch("CREATE INDEX IF NOT EXISTS rounds_flawed ON rounds (start_ts) WHERE flaw <> ''")?;
            Ok(0)
        })?;
        // 安排同步时隔一两秒就要问的几件事(收盘了没结算的、结算了没统计的、还要补抓的、没做完的日子): 各一个只含那几行的小索引
        self.upgrade("plan", || {
            self.conn.execute_batch(&format!(
                "CREATE INDEX IF NOT EXISTS rounds_open ON rounds (end_ts) WHERE pay_up IS NULL;
                 CREATE INDEX IF NOT EXISTS rounds_todo ON rounds (end_ts) WHERE fetched = 0 AND pay_up IS NOT NULL;
                 CREATE INDEX IF NOT EXISTS rounds_unsure ON rounds (end_ts) WHERE {};
                 CREATE INDEX IF NOT EXISTS days_open ON days (day) WHERE complete = 0;",
                unsure()
            ))?;
            Ok(0)
        })?;
        self.migrate_tapes()?;
        self.migrate_phases()?;
        // 老版本没有"盘前成交额"两列(pos、wday): 加上(很快); 统计过、存着逐笔成交的轮次记进 pre_todo,
        // 由后台分批补算(backfill_pre_volume, 一批一个短事务), 缓存再大也不耽误启动
        let n = self.upgrade("pre_volume", || {
            self.add_columns("pos", &["taker_pre", "maker_pre"], AMOUNT)?;
            self.add_columns("wday", &["taker_pre", "maker_pre"], AMOUNT)?;
            self.conn.execute("INSERT OR IGNORE INTO pre_todo (slug) SELECT r.slug FROM rounds r WHERE r.fetched = 1 AND EXISTS (SELECT 1 FROM tapes t WHERE t.slug = r.slug)", [])
        })?;
        if n > 0 {
            eprintln!("缓存升级: 有 {n} 轮的盘前成交额要用存下来的逐笔成交补算(看板在后台分批算, 算完之前以前的日子盘前成交额偏小)");
        }
        Ok(())
    }

    /// 缓存升级: meta 里还没有 key 才做, 做完记下 key(同一个事务); 拿到写锁再看一次, 好几个连接同时打开时只做一遍
    fn upgrade(&self, key: &str, f: impl FnOnce() -> Result<usize>) -> Result<usize> {
        if self.meta(key)?.is_some() {
            return Ok(0);
        }
        self.immediate(|| {
            if self.meta(key)?.is_some() {
                return Ok(0);
            }
            let n = f()?;
            self.conn.execute("INSERT OR REPLACE INTO meta (key, value) VALUES (?1, '1')", params![key])?;
            Ok(n)
        })
    }

    /// 表里没有的列加上(表名、列名、类型只来自代码里写死的)
    fn add_columns(&self, table: &str, cols: &[&str], kind: &str) -> Result<()> {
        for c in cols {
            let has: i64 = self.conn.query_row("SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2", params![table, c], |r| r.get(0))?;
            if has == 0 {
                self.conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {c} {kind}"))?;
            }
        }
        Ok(())
    }

    fn meta(&self, key: &str) -> Result<Option<String>> {
        self.conn.query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| r.get(0)).optional()
    }

    /// 老版本的缓存没有逐笔成交: 已经统计完的日期重新打开, 让后台把逐笔成交补拉下来
    fn migrate_tapes(&self) -> Result<()> {
        if self.meta("tapes")?.is_some() {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("UPDATE days SET complete = 0", [])?;
        tx.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('tapes', '1')", [])?;
        tx.commit()
    }

    /// 老版本的持仓表没有"开盘前 / 最后两段买入"两列: 加上, 再分批用存下来的逐笔成交算出来(没有逐笔成交的轮次等后台重拉)
    fn migrate_phases(&self) -> Result<()> {
        if self.meta("phases")?.is_some() {
            return Ok(());
        }
        // 短写锁检查并补列: 好几个连接同时打开时不会重复 ALTER TABLE
        let already = self.immediate(|| {
            if self.meta("phases")?.is_some() {
                return Ok(true);
            }
            self.add_columns("pos", &["buy_pre", "buy_late"], AMOUNT)?;
            Ok(false)
        })?;
        if already {
            return Ok(());
        }
        let n = self.rebuild_phases()?;
        self.immediate(|| {
            self.conn.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('phases', '1')", [])?;
            Ok(())
        })?;
        if n > 0 {
            eprintln!("缓存升级: 用存下来的逐笔成交补算了 {n} 轮的买入时段");
        }
        Ok(())
    }

    /// 用存下来的逐笔成交分批重算每一轮每个地址的"开盘前 / 最后两段买入"(每批 200 轮, 避免一次性把全部 BLOB 读进内存并长时间占写锁)
    fn rebuild_phases(&self) -> Result<usize> {
        const BATCH: i64 = 200;
        let mut cursor = String::new();
        let mut n = 0usize;
        loop {
            if self.meta("phases")?.is_some() {
                break;
            }
            let rows: Vec<(String, String, i64, i64, Vec<u8>)> = {
                let mut st = self.conn.prepare(
                    "SELECT r.slug, r.condition_id, r.start_ts, r.end_ts, t.data
                     FROM rounds r JOIN tapes t ON t.slug = r.slug
                     WHERE r.fetched = 1 AND r.slug > ?1
                     ORDER BY r.slug ASC LIMIT ?2",
                )?;
                let it = st.query_map(params![&cursor, BATCH], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
                it.collect::<Result<_>>()?
            };
            if rows.is_empty() {
                break;
            }
            cursor = rows.last().unwrap().0.clone();
            let mut updates: Vec<(String, String, f64, f64)> = Vec::new();
            for (slug, cond, start, end, data) in &rows {
                let Some(t) = crate::tape::decode(data, *start) else { continue };
                let fills = t.to_fills(slug, cond);
                let mut infos = HashMap::new();
                infos.insert(cond.clone(), crate::pnl::RoundInfo { slug: slug.clone(), fee_rate: 0.0, fee_exp: 1.0, start_ts: *start, end_ts: *end });
                for p in crate::pnl::aggregate(&fills, &infos) {
                    if p.buy_pre != 0.0 || p.buy_late != 0.0 {
                        updates.push((slug.clone(), p.wallet, p.buy_pre, p.buy_late));
                    }
                }
                n += 1;
            }
            if !updates.is_empty() {
                self.immediate(|| {
                    let mut up = self.conn.prepare("UPDATE pos SET buy_pre = ?3, buy_late = ?4 WHERE slug = ?1 AND wallet = ?2")?;
                    for (slug, wallet, buy_pre, buy_late) in &updates {
                        up.execute(params![slug, wallet, buy_pre, buy_late])?;
                    }
                    Ok(())
                })?;
            }
        }
        Ok(n)
    }

    /// 后台补算盘前成交额(老缓存升级时记进 pre_todo 的轮次), 一次最多 limit 轮、一个短事务: 每一轮从存下来的逐笔成交
    /// 算出每个地址开盘前成交的金额写进 pos(和 pnl::aggregate 同一条: 成交时间早于开盘); 涉及的日子已经汇总好的, wday 这两列按 pos 重算
    /// (只改这两列, 汇总不用重建; 是重算不是累加, 同一轮补算两次也不会算重)。
    /// 逐笔成交坏了(这个版本写的却解不出来)的轮次: 删掉坏的逐笔成交, 这一天标成没统计完, 后台同步会把这一轮的成交重新拉一遍,
    /// 盘前成交额、对手方都跟着补上(只看缓存、不联网时先是 0)。返回 (这次处理了几轮, 还剩几轮)
    pub fn backfill_pre_volume(&self, limit: usize) -> Result<(usize, usize)> {
        // 平常没有要补算的: 不拿写锁(后台每隔几秒来看一次)
        let any: bool = self.conn.query_row("SELECT EXISTS (SELECT 1 FROM pre_todo)", [], |r| r.get(0))?;
        if !any {
            return Ok((0, 0));
        }
        self.immediate(|| {
            let slugs: Vec<String> = {
                let mut st = self.conn.prepare_cached("SELECT slug FROM pre_todo ORDER BY slug LIMIT ?1")?;
                let it = st.query_map(params![limit as i64], |r| r.get(0))?;
                it.collect::<Result<_>>()?
            };
            if slugs.is_empty() {
                return Ok((0, 0));
            }
            let mut get = self.conn.prepare_cached(
                "SELECT r.market, r.day, r.start_ts, t.data FROM rounds r JOIN tapes t ON t.slug = r.slug WHERE r.slug = ?1 AND r.fetched = 1",
            )?;
            let mut clear = self.conn.prepare_cached("UPDATE pos SET taker_pre = 0, maker_pre = 0 WHERE slug = ?1 AND (taker_pre <> 0 OR maker_pre <> 0)")?;
            let mut up = self.conn.prepare_cached("UPDATE pos SET taker_pre = ?3, maker_pre = ?4 WHERE slug = ?1 AND wallet = ?2")?;
            let mut done = self.conn.prepare_cached("DELETE FROM pre_todo WHERE slug = ?1")?;
            let mut drop_tape = self.conn.prepare_cached("DELETE FROM tapes WHERE slug = ?1")?;
            let mut reopen = self.conn.prepare_cached("UPDATE days SET complete = 0 WHERE market = ?1 AND day = ?2")?;
            let mut days: BTreeSet<(String, String)> = BTreeSet::new();
            let mut broken = 0;
            for slug in &slugs {
                let row = get
                    .query_row(params![slug], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, Vec<u8>>(3)?)))
                    .optional()?;
                // 删掉了的轮次(或者在等重新统计的)直接出队: 重新统计时会算上
                if let Some((market, day, start, data)) = row {
                    match crate::tape::decode(&data, start) {
                        Some(t) => {
                            clear.execute(params![slug])?;
                            for (w, (taker, maker)) in pre_of(&t, start) {
                                up.execute(params![slug, t.wallets[w as usize], taker, maker])?;
                            }
                            days.insert((market, day));
                        }
                        // 数据坏了: 删掉, 让后台重新拉这一轮(和老版本缓存补拉逐笔成交是同一条路)
                        None if crate::tape::is_current(&data) => {
                            drop_tape.execute(params![slug])?;
                            reopen.execute(params![market, day])?;
                            broken += 1;
                        }
                        // 更新的版本写的: 这个版本不认识, 不动它
                        None => {}
                    }
                }
                done.execute(params![slug])?;
            }
            if broken > 0 {
                eprintln!("[缓存] 有 {broken} 轮存下来的逐笔成交解不出来(数据坏了), 删掉了; 联网同步时会重新拉这几轮的成交, 盘前成交额、对手方到时一起补上");
            }
            let mut fix = self.conn.prepare_cached(
                "UPDATE wday SET taker_pre = s.tp, maker_pre = s.mp
                 FROM (SELECT p.wallet AS wallet, SUM(p.taker_pre) AS tp, SUM(p.maker_pre) AS mp FROM rounds r CROSS JOIN pos p ON p.slug = r.slug
                       WHERE r.market = ?1 AND r.day = ?2 AND r.fetched = 1 GROUP BY p.wallet) AS s
                 WHERE wday.market = ?1 AND wday.day = ?2 AND wday.wallet = s.wallet",
            )?;
            for (m, d) in &days {
                fix.execute(params![m, d])?;
                self.bump(m, d)?;
            }
            let left: i64 = self.conn.query_row("SELECT COUNT(*) FROM pre_todo", [], |r| r.get(0))?;
            Ok((slugs.len(), left as usize))
        })
    }

    /// 缓存是按哪个时区分日期的
    pub fn tz(&self) -> Result<Option<String>> {
        self.meta("tz")
    }

    /// 换了时区: 每一轮算在哪一天要重新算
    fn check_tz(&self, clock: &Clock, rule: TzRule) -> Result<()> {
        // 平常(时区一样)不拿写锁
        let old = self.tz()?;
        if old.as_deref() == Some(clock.name.as_str()) {
            return Ok(());
        }
        if let (Some(old), TzRule::Refuse) = (&old, rule) {
            return Err(refused(format!(
                "这份缓存是按 {old} 分日期的, 现在指定的是 {new}; 看板和命令行共用一份缓存, 改了时区两边的日期会算乱, 所以没有动它。\n\
                 - 想用同一个时区: 去掉 --tz(或把 POLY_TZ 设成 {old})\n\
                 - 想按 {new} 单独看: 加 --cache-dir 换一个缓存目录\n\
                 - 确实要把这份缓存改成 {new}: 加 --rewrite-tz(看板也要改成同一个时区再重启)",
                new = clock.name
            )));
        }
        self.immediate(|| {
            let old = self.tz()?;
            if old.as_deref() == Some(clock.name.as_str()) {
                return Ok(());
            }
            if let Some(old) = &old {
                eprintln!("注意: 缓存原来按 {old} 时区分日期, 现在改成 {} —— 每一轮算在哪一天要重算(看板和命令行请用同一个时区)", clock.name);
                let rows: Vec<(String, i64)> = {
                    let mut st = self.conn.prepare("SELECT slug, start_ts FROM rounds")?;
                    let it = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
                    it.collect::<Result<_>>()?
                };
                let mut up = self.conn.prepare("UPDATE rounds SET day = ?1 WHERE slug = ?2")?;
                for (slug, ts) in rows {
                    up.execute(params![clock.day_of(ts), slug])?;
                }
                self.conn.execute_batch("DELETE FROM days; DELETE FROM wday; DELETE FROM rollups;")?;
            }
            self.conn.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('tz', ?1)", params![clock.name])?;
            Ok(())
        })
    }

    /// 每一轮记的日期要和开盘时间对得上: 以前两个时区不同的程序共用过一份缓存的, 有些轮次会记在错的日期上。
    /// 先按天看最早、最晚的开盘时间(很快), 有对不上的才逐轮改; 返回改了几轮
    fn repair_days(&self, clock: &Clock) -> Result<usize> {
        let bad: Vec<String> = {
            let mut st = self.conn.prepare("SELECT day, MIN(start_ts), MAX(start_ts) FROM rounds GROUP BY day")?;
            let it = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?;
            let days: Vec<(String, i64, i64)> = it.collect::<Result<_>>()?;
            days.into_iter().filter(|(d, lo, hi)| clock.day_of(*lo) != *d || clock.day_of(*hi) != *d).map(|(d, _, _)| d).collect()
        };
        if bad.is_empty() {
            return Ok(0);
        }
        self.immediate(|| {
            let mut n = 0;
            for day in &bad {
                let rows: Vec<(String, String, i64)> = {
                    let mut st = self.conn.prepare_cached("SELECT slug, market, start_ts FROM rounds WHERE day = ?1")?;
                    let it = st.query_map(params![day], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                    it.collect::<Result<_>>()?
                };
                for (slug, market, ts) in rows {
                    let right = clock.day_of(ts);
                    if right != *day {
                        self.conn.prepare_cached("UPDATE rounds SET day = ?2 WHERE slug = ?1")?.execute(params![slug, right])?;
                        self.reopen_day(&market, day)?;
                        self.reopen_day(&market, &right)?;
                        n += 1;
                    }
                }
            }
            Ok(n)
        })
    }

    /// 这一天的轮次变了(挪进挪出、要重新统计): 汇总作废, 标成没统计完
    fn reopen_day(&self, market: &str, day: &str) -> Result<()> {
        self.conn.prepare_cached("DELETE FROM rollups WHERE market = ?1 AND day = ?2")?.execute(params![market, day])?;
        self.conn.prepare_cached("DELETE FROM wday WHERE market = ?1 AND day = ?2")?.execute(params![market, day])?;
        self.conn.prepare_cached("UPDATE days SET complete = 0 WHERE market = ?1 AND day = ?2")?.execute(params![market, day])?;
        self.bump(market, day)
    }

    /// 这个市场这一天的盈亏数据变了: 换一个新的版本号(全库共用一个只增不减的计数)
    fn bump(&self, market: &str, day: &str) -> Result<()> {
        self.conn
            .prepare_cached("INSERT INTO meta (key, value) VALUES ('rev', '1') ON CONFLICT (key) DO UPDATE SET value = CAST(value AS INTEGER) + 1")?
            .execute([])?;
        self.conn
            .prepare_cached(
                "INSERT INTO days (market, day, rev) VALUES (?1, ?2, (SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'rev'))
                 ON CONFLICT (market, day) DO UPDATE SET rev = excluded.rev",
            )?
            .execute(params![market, day])?;
        Ok(())
    }

    /// 一段日期的数据版本(一个市场, 或者不写市场就是全部): 数据变了它一定变, 没变一定不变
    pub fn rev(&self, market: Option<&str>, d1: &str, d2: &str) -> Result<String> {
        let sql = match market {
            Some(_) => "SELECT COALESCE(SUM(rev), 0), COALESCE(MAX(rev), 0) FROM days WHERE market = ?3 AND day BETWEEN ?1 AND ?2",
            None => "SELECT COALESCE(SUM(rev), 0), COALESCE(MAX(rev), 0) FROM days WHERE day BETWEEN ?1 AND ?2 AND ?3 IS NULL",
        };
        self.conn.prepare_cached(sql)?.query_row(params![d1, d2, market], |r| Ok(format!("{}.{}", r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
    }

    /// 存(或更新)轮次, 只写有变化的。已经统计过的轮次: 结算价被仲裁翻过来了、开收盘时间或费率更正了, 就重新统计;
    /// 别的不影响已经算好的数
    pub fn upsert_rounds(&self, market: &str, rounds: &[Round], clock: &Clock) -> Result<()> {
        // 没有变化的不用拿写锁(整天的列表大多数轮次和上次一样)
        let mut todo = Vec::new();
        for r in rounds {
            if self.known_round(&r.slug)?.is_none_or(|old| old.differs(r, clock)) {
                todo.push(r);
            }
        }
        if todo.is_empty() {
            return Ok(());
        }
        self.immediate(|| {
            // 别的程序把缓存改成别的时区了: 不能再按自己的时区往里写日期
            let tz = self.tz()?.unwrap_or_default();
            if tz != clock.name {
                return Err(refused(format!("缓存现在是按 {tz} 分日期的, 和这个程序的时区 {} 不一样, 没有写", clock.name)));
            }
            let mut reset = self.conn.prepare_cached("UPDATE rounds SET fetched = 0 WHERE slug = ?1")?;
            let mut flag = self.conn.prepare_cached("UPDATE rounds SET flaw = ?2, checked_at = 0, fetched_at = ?3 WHERE slug = ?1")?;
            let mut st = self.conn.prepare_cached(
                "INSERT INTO rounds (slug, market, day, start_ts, end_ts, event_id, condition_id, title, pay_up, pay_down, closed, fee_rate, fee_exp, volume, token_up, token_down)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
                 ON CONFLICT (slug) DO UPDATE SET
                    day = excluded.day, start_ts = excluded.start_ts, end_ts = excluded.end_ts, event_id = excluded.event_id,
                    condition_id = CASE WHEN excluded.condition_id <> '' THEN excluded.condition_id ELSE rounds.condition_id END, title = excluded.title,
                    pay_up = CASE WHEN rounds.fetched = 1 OR excluded.pay_up IS NULL THEN rounds.pay_up ELSE excluded.pay_up END,
                    pay_down = CASE WHEN rounds.fetched = 1 OR excluded.pay_down IS NULL THEN rounds.pay_down ELSE excluded.pay_down END,
                    closed = excluded.closed,
                    fee_rate = CASE WHEN excluded.fee_rate >= 0 THEN excluded.fee_rate ELSE rounds.fee_rate END,
                    fee_exp = CASE WHEN excluded.fee_rate >= 0 THEN excluded.fee_exp ELSE rounds.fee_exp END,
                    volume = CASE WHEN excluded.volume > 0 THEN excluded.volume ELSE rounds.volume END,
                    token_up = excluded.token_up, token_down = excluded.token_down",
            )?;
            for r in todo {
                let day = clock.day_of(r.start_ts);
                let mut short = None;
                if let Some(old) = self.known_round(&r.slug)? {
                    let redo = old.fetched && old.stale_result(r);
                    if old.fetched && !redo && old.flaw.as_deref() == Some("") {
                        // 统计过的轮次, Polymarket 记的成交后来又多了: 说明当时没拉全, 马上重新拉
                        short = old.taker_sh.filter(|sh| audit::short_of(r.volume, *sh)).map(|sh| audit::short_text(r.volume, sh));
                    }
                    if redo {
                        reset.execute(params![r.slug])?;
                    }
                    if redo || old.day != day {
                        self.reopen_day(market, &old.day)?;
                        self.reopen_day(market, &day)?;
                    }
                } else {
                    // 以前没列出来的: 这一天原来当成做完了的, 接着做(已经算好的数不受影响)
                    self.conn.prepare_cached("UPDATE days SET complete = 0 WHERE market = ?1 AND day = ?2 AND complete = 1")?.execute(params![market, day])?;
                }
                st.execute(params![
                    r.slug,
                    market,
                    day,
                    r.start_ts,
                    r.end_ts,
                    r.event_id,
                    r.condition_id,
                    r.title,
                    r.pay.map(|p| p.0),
                    r.pay.map(|p| p.1),
                    r.closed as i64,
                    r.fee_rate,
                    r.fee_exp,
                    r.volume,
                    r.token_up,
                    r.token_down
                ])?;
                if let Some(text) = short {
                    flag.execute(params![r.slug, text, Clock::now()])?;
                }
            }
            Ok(())
        })
    }

    fn known_round(&self, slug: &str) -> Result<Option<KnownRound>> {
        self.conn
            .prepare_cached(
                "SELECT day, start_ts, end_ts, event_id, condition_id, title, pay_up, pay_down, closed, fee_rate, fee_exp, volume, token_up, token_down, fetched, flaw, taker_sh
                 FROM rounds WHERE slug = ?1",
            )?
            .query_row(params![slug], |r| {
                Ok(KnownRound {
                    day: r.get(0)?,
                    info: Round {
                        slug: slug.to_string(),
                        start_ts: r.get(1)?,
                        end_ts: r.get(2)?,
                        event_id: r.get(3)?,
                        condition_id: r.get(4)?,
                        title: r.get(5)?,
                        pay: r.get::<_, Option<f64>>(6)?.zip(r.get(7)?),
                        closed: r.get::<_, i64>(8)? != 0,
                        fee_rate: r.get(9)?,
                        fee_exp: r.get(10)?,
                        volume: r.get(11)?,
                        token_up: r.get(12)?,
                        token_down: r.get(13)?,
                    },
                    fetched: r.get::<_, i64>(14)? != 0,
                    flaw: r.get(15)?,
                    taker_sh: r.get(16)?,
                })
            })
            .optional()
    }

    /// 后台同步跟到哪天了(这一天以前的都做完了; 从没跟过是 None): 停机几天再开起来从这里接着补
    pub fn follow_from(&self) -> Result<Option<String>> {
        self.conn.prepare_cached("SELECT value FROM meta WHERE key = 'follow_from'")?.query_row([], |r| r.get(0)).optional()
    }

    pub fn set_follow_from(&self, day: &str) -> Result<()> {
        self.immediate(|| {
            self.conn.prepare_cached("INSERT INTO meta (key, value) VALUES ('follow_from', ?1) ON CONFLICT (key) DO UPDATE SET value = excluded.value")?.execute(params![day])?;
            Ok(())
        })
    }

    /// 这几天的轮次列过了
    pub fn set_listed(&self, market: &str, days: &[String], at: i64) -> Result<()> {
        self.immediate(|| {
            let mut st = self
                .conn
                .prepare_cached("INSERT INTO days (market, day, listed_at) VALUES (?1, ?2, ?3) ON CONFLICT (market, day) DO UPDATE SET listed_at = excluded.listed_at")?;
            for d in days {
                st.execute(params![market, d, at])?;
            }
            Ok(())
        })
    }

    #[cfg(test)]
    pub fn mark_listed(&self, market: &str, day: &str, at: i64, complete: bool) -> Result<()> {
        self.conn.execute(
            "INSERT INTO days (market, day, listed_at, complete) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (market, day) DO UPDATE SET listed_at = excluded.listed_at, complete = excluded.complete",
            params![market, day, at, complete as i64],
        )?;
        Ok(())
    }

    /// 这一天都统计完了(列表不变、逐笔成交也都有了)
    pub fn mark_complete(&self, market: &str, day: &str) -> Result<()> {
        self.conn.execute("UPDATE days SET complete = 1 WHERE market = ?1 AND day = ?2", params![market, day])?;
        Ok(())
    }

    /// 这一天做完了没有、什么时候列的(没列过是 0); 比 day_status 便宜得多
    pub fn day_mark(&self, market: &str, day: &str) -> Result<(i64, bool)> {
        self.conn
            .prepare_cached("SELECT listed_at, complete FROM days WHERE market = ?1 AND day = ?2")?
            .query_row(params![market, day], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)))
            .optional()
            .map(|x| x.unwrap_or_default())
    }

    /// [first, before) 里轮次都统计好了、只差最后确认一下的日子(市场, 日期)
    pub fn nearly_done(&self, first: &str, before: &str) -> Result<Vec<(String, String)>> {
        let mut st = self.conn.prepare_cached(
            "SELECT d.market, d.day FROM days d WHERE d.complete = 0 AND d.day >= ?1 AND d.day < ?2 AND d.listed_at > 0
               AND EXISTS (SELECT 1 FROM rounds r WHERE r.market = d.market AND r.day = d.day)
               AND NOT EXISTS (SELECT 1 FROM rounds r WHERE r.market = d.market AND r.day = d.day AND r.fetched = 0)
             ORDER BY d.day DESC",
        )?;
        let it = st.query_map(params![first, before], |r| Ok((r.get(0)?, r.get(1)?)))?;
        it.collect()
    }

    /// 收盘了还没结算的轮次(不管哪一天开盘的), 收盘时间在 (after, until] 里, 晚的在前: (slug, 市场, 日期, 收盘时间)
    pub fn unsettled(&self, after: i64, until: i64) -> Result<Vec<Closed>> {
        self.closed_rounds("pay_up IS NULL", after, until)
    }

    /// 统计得早、还没确认过成交拉全了的轮次, 收盘时间在 (after, until] 里
    pub fn unsure_between(&self, after: i64, until: i64) -> Result<Vec<Closed>> {
        self.closed_rounds(&format!("{} AND COALESCE(flaw, '') = ''", unsure()), after, until)
    }

    fn closed_rounds(&self, cond: &str, after: i64, until: i64) -> Result<Vec<Closed>> {
        let sql = format!("SELECT slug, market, day, end_ts FROM rounds WHERE {cond} AND end_ts > ?1 AND end_ts <= ?2 ORDER BY end_ts DESC");
        let mut st = self.conn.prepare_cached(&sql)?;
        let it = st.query_map(params![after, until], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        it.collect()
    }

    /// 下一轮什么时候收盘(列出来的轮次里; 没有是 None)
    pub fn next_close(&self, now: i64) -> Result<Option<i64>> {
        self.conn.prepare_cached("SELECT MIN(end_ts) FROM rounds WHERE pay_up IS NULL AND end_ts > ?1")?.query_row(params![now], |r| r.get(0))
    }

    /// 结算了还没统计的轮次(不管哪一天开盘的), 收盘时间在 after 以后, 晚的在前; 只要 markets 里的
    pub fn unfetched(&self, markets: &[&str], after: i64, limit: usize) -> Result<Vec<RoundRow>> {
        let sql = format!(
            "SELECT {ROUND_COLS} FROM rounds WHERE fetched = 0 AND pay_up IS NOT NULL AND condition_id != '' AND end_ts > ?1
               AND market IN (SELECT value FROM json_each(?2)) ORDER BY end_ts DESC LIMIT ?3"
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let it = st.query_map(params![after, json_list(markets), limit as i64], |r| round_from(r, 0))?;
        it.collect()
    }

    /// 该补抓一次的轮次(不管哪一天开盘的; 见 refetch_due), 收盘时间在 after 以后; 只要 markets 里的
    pub fn refetch_due_since(&self, markets: &[&str], after: i64, now: i64, limit: usize) -> Result<Vec<RoundRow>> {
        let sql = format!(
            "SELECT {ROUND_COLS} FROM rounds WHERE {} AND COALESCE(flaw, '') = '' AND end_ts > ?1 AND end_ts <= ?2
               AND market IN (SELECT value FROM json_each(?3)) ORDER BY end_ts DESC LIMIT ?4",
            unsure()
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let it = st.query_map(params![after, now - REFETCH_AFTER, json_list(markets), limit as i64], |r| round_from(r, 0))?;
        it.collect()
    }

    pub fn day_status(&self, market: &str, day: &str, now: i64) -> Result<DayStatus> {
        let mut st = self.conn.prepare_cached(
            "SELECT COUNT(*), COALESCE(SUM(pay_up IS NOT NULL), 0), COALESCE(SUM(fetched), 0), COALESCE(SUM(end_ts <= ?3), 0),
                    COALESCE(MAX(CASE WHEN fetched = 1 THEN end_ts END), 0), COALESCE(MAX(CASE WHEN pay_up IS NOT NULL THEN end_ts END), 0),
                    COALESCE(MAX(end_ts), 0), COALESCE(SUM(fetched = 1 AND flaw <> ''), 0)
             FROM rounds WHERE market = ?1 AND day = ?2",
        )?;
        let (listed_at, complete) = self.day_mark(market, day)?;
        st.query_row(params![market, day, now], |r| {
            Ok(DayStatus {
                total: r.get(0)?,
                resolved: r.get(1)?,
                fetched: r.get(2)?,
                ended: r.get(3)?,
                last_fetched: r.get(4)?,
                last_resolved: r.get(5)?,
                max_end: r.get(6)?,
                flawed: r.get(7)?,
                listed_at,
                complete,
            })
        })
    }

    /// 已经结算、还没拉成交(或者老版本拉过、没存逐笔成交)的轮次(开盘早的在前)
    pub fn pending(&self, market: &str, day: &str) -> Result<Vec<RoundRow>> {
        let sql = format!(
            "SELECT {ROUND_COLS} FROM rounds WHERE market = ?1 AND day = ?2 AND pay_up IS NOT NULL AND condition_id != ''
               AND (fetched = 0 OR NOT EXISTS (SELECT 1 FROM tapes t WHERE t.slug = rounds.slug)) ORDER BY start_ts"
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let it = st.query_map(params![market, day], |r| round_from(r, 0))?;
        it.collect()
    }

    /// 收盘后很快就统计了的轮次, 过了 REFETCH_AFTER 再补抓一次(只补一次; 列轮次时成交额已经对上的不用, 见 confirm_by_volume)
    pub fn refetch_due(&self, market: &str, day: &str, now: i64) -> Result<Vec<RoundRow>> {
        let sql = format!("SELECT {ROUND_COLS} FROM rounds WHERE market = ?1 AND day = ?2 AND {} AND COALESCE(flaw, '') = '' AND end_ts <= ?3 ORDER BY start_ts", unsure());
        let mut st = self.conn.prepare_cached(&sql)?;
        let it = st.query_map(params![market, day, now - REFETCH_AFTER], |r| round_from(r, 0))?;
        it.collect()
    }

    /// 统计了、但成交没对上的轮次里该再查一遍的(不管哪一天, 新的在前): 刚查出来的(checked_at = 0)马上查一次,
    /// 之后间隔从 10 分钟起越来越长, 3 天还没对上就不再查。从收盘、最近一次统计(或者发现没对上, 都记在 fetched_at)里晚的那个算起:
    /// 补拉以前的轮次时接口正好出毛病, 也很快就会再查, 不会因为收盘早就等上一两天、甚至不查了
    pub fn flawed_due(&self, now: i64, limit: usize) -> Result<Vec<RoundRow>> {
        let sql = format!(
            "SELECT {ROUND_COLS} FROM rounds WHERE flaw <> '' AND fetched = 1 AND pay_up IS NOT NULL AND condition_id != ''
               AND (checked_at = 0 OR (checked_at < MAX(end_ts, fetched_at) + ?2 AND ?1 - checked_at >= MAX(600, checked_at - MAX(end_ts, fetched_at))))
             ORDER BY start_ts DESC LIMIT ?3"
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let it = st.query_map(params![now, RECHECK_UNTIL, limit as i64], |r| round_from(r, 0))?;
        it.collect()
    }

    /// 又查了一遍、存着的成交不用动的轮次: 记下时间; 给了核对结果的(新拉的和存着的一样)一起记下
    pub fn mark_checked(&self, rounds: &[(&str, Option<&Audit>)]) -> Result<()> {
        if rounds.is_empty() {
            return Ok(());
        }
        self.immediate(|| {
            let mut st = self
                .conn
                .prepare_cached("UPDATE rounds SET checked_at = ?2, flaw = COALESCE(?3, flaw), taker_sh = COALESCE(?4, taker_sh) WHERE slug = ?1")?;
            let now = Clock::now();
            for (slug, a) in rounds {
                st.execute(params![slug, now, a.map(|a| &a.flaw), a.map(|a| a.taker_sh)])?;
            }
            Ok(())
        })
    }

    /// 列出来的轮次(刚从 Gamma 拿的, `now` 是拿的时间)里, 收盘过了 CONFIRM_AFTER、成交额又和存的一样多的: 成交已经全了, 不用再补抓。
    /// 返回几轮
    pub fn confirm_by_volume(&self, rounds: &[Round], now: i64) -> Result<usize> {
        let sure: Vec<&str> = {
            let mut st = self.conn.prepare_cached(&format!("SELECT 1 FROM rounds WHERE slug = ?1 AND {} AND flaw = '' AND ABS(taker_sh - ?2) < 0.01", unsure()))?;
            let mut out = Vec::new();
            for r in rounds.iter().filter(|r| r.volume > 0.0 && r.end_ts + CONFIRM_AFTER <= now) {
                if st.exists(params![r.slug, r.volume])? {
                    out.push(r.slug.as_str());
                }
            }
            out
        };
        if sure.is_empty() {
            return Ok(0);
        }
        self.immediate(|| {
            // 确认时还不到补抓的时间: 直接记成到了那时候, 到点就不会再补抓
            let mut st = self.conn.prepare_cached("UPDATE rounds SET checked_at = MAX(?2, end_ts + ?3) WHERE slug = ?1")?;
            for slug in &sure {
                st.execute(params![slug, now, REFETCH_AFTER])?;
            }
            Ok(sure.len())
        })
    }

    /// 老版本存的轮次没核对过: 拿存下来的逐笔成交补查, 从 `after`(rowid)往后看 `limit` 轮。
    /// 返回 (看到哪个 rowid 了, 0 = 看完了; 查了几轮; 几轮没对上)。没对上的由后台同步重新拉一次(见 flawed_due);
    /// 逐笔成交坏了的, 和 backfill_pre_volume 一样: 删掉, 这一天重新打开, 后台会把这一轮重新拉一遍
    pub fn audit_old(&self, after: i64, limit: usize) -> Result<(i64, usize, usize)> {
        let (mut last, mut n) = (0, 0);
        let mut found: Vec<(String, Audit)> = Vec::new();
        let mut broken: Vec<(String, String, String)> = Vec::new();
        {
            // 一轮一轮地读、解、查: 不一次全读进内存(5 分钟的大市场一轮就有上万笔)
            let mut st = self.conn.prepare_cached(
                "SELECT r.rowid, r.slug, r.market, r.day, r.start_ts, r.volume, t.data FROM rounds r JOIN tapes t ON t.slug = r.slug
                 WHERE r.rowid > ?1 AND r.fetched = 1 AND r.flaw IS NULL ORDER BY r.rowid LIMIT ?2",
            )?;
            let mut rows = st.query(params![after, limit as i64])?;
            while let Some(r) = rows.next()? {
                (last, n) = (r.get(0)?, n + 1);
                let (slug, start, data): (String, i64, Vec<u8>) = (r.get(1)?, r.get(4)?, r.get(6)?);
                match crate::tape::decode(&data, start) {
                    Some(t) => {
                        let fills = t.to_fills(&slug, "");
                        let a = audit::check(&fills.iter().collect::<Vec<_>>(), r.get(5)?, 0);
                        found.push((slug, a));
                    }
                    None if crate::tape::is_current(&data) => broken.push((slug, r.get(2)?, r.get(3)?)),
                    // 更新的版本写的: 不认识, 不动它
                    None => {}
                }
            }
        }
        if found.is_empty() && broken.is_empty() {
            return Ok((last, n, 0));
        }
        let bad = found.iter().filter(|(_, a)| !a.ok()).count() + broken.len();
        self.immediate(|| {
            // 正好在这期间重新统计过的不动
            let mut st = self.conn.prepare_cached("UPDATE rounds SET flaw = ?2, taker_sh = ?3 WHERE slug = ?1 AND flaw IS NULL")?;
            for (slug, a) in &found {
                st.execute(params![slug, a.flaw, a.taker_sh])?;
            }
            for (slug, market, day) in &broken {
                self.conn.prepare_cached("DELETE FROM tapes WHERE slug = ?1")?.execute(params![slug])?;
                self.conn.prepare_cached("UPDATE days SET complete = 0 WHERE market = ?1 AND day = ?2")?.execute(params![market, day])?;
            }
            Ok(())
        })?;
        Ok((last, n, bad))
    }

    pub fn round(&self, slug: &str) -> Result<Option<RoundRow>> {
        let sql = format!("SELECT {ROUND_COLS} FROM rounds WHERE slug = ?1");
        self.conn.query_row(&sql, params![slug], |r| round_from(r, 0)).optional()
    }

    /// 缓存里同一个市场挨着的那一轮(按开盘时间, 往后 `later` / 往前), 离 `start_ts` 不超过 `within` 秒
    pub fn neighbor(&self, market: &str, start_ts: i64, later: bool, within: i64) -> Result<Option<String>> {
        let sql = if later {
            "SELECT slug FROM rounds WHERE market = ?1 AND start_ts > ?2 AND start_ts <= ?2 + ?3 ORDER BY start_ts LIMIT 1"
        } else {
            "SELECT slug FROM rounds WHERE market = ?1 AND start_ts < ?2 AND start_ts >= ?2 - ?3 ORDER BY start_ts DESC LIMIT 1"
        };
        self.conn.query_row(sql, params![market, start_ts, within], |r| r.get(0)).optional()
    }

    /// 一轮拉完了: 存每个地址的持仓和盈亏、逐笔成交, 记下昵称
    #[cfg(test)]
    pub fn save_round(&self, slug: &str, pay: (f64, f64), pos: &[Pos], fills: usize, names: &HashMap<String, String>, tape: &[u8]) -> Result<()> {
        let Some(r) = self.round(slug)? else { return Ok(()) };
        self.save_rounds(&[RoundSave { slug, pay, basis: r.basis(), pos: pos.to_vec(), fills, tape: tape.to_vec(), audit: Audit::default() }], names).map(|_| ())
    }

    /// 一批轮次拉完了(一个事务): 存每个地址的持仓和盈亏、逐笔成交, 记下昵称; 返回改了几个昵称
    pub fn save_rounds(&self, rounds: &[RoundSave<'_>], names: &HashMap<String, String>) -> Result<usize> {
        self.immediate(|| {
            let tx = &self.conn;
            let now = Clock::now();
            let mut renamed = 0;
            let mut touched: BTreeSet<(String, String)> = BTreeSet::new();
            let mut of = tx.prepare_cached("SELECT market, day, pay_up, pay_down, start_ts, end_ts, fee_rate, fee_exp FROM rounds WHERE slug = ?1")?;
            let mut unroll = tx.prepare_cached("DELETE FROM rollups WHERE market = ?1 AND day = ?2")?;
            let mut unroll_rows = tx.prepare_cached("DELETE FROM wday WHERE market = ?1 AND day = ?2")?;
            let mut del = tx.prepare_cached("DELETE FROM pos WHERE slug = ?1")?;
            // 重新统计的轮次盘前成交额已经算好了, 不用再补算
            let mut todo = tx.prepare_cached("DELETE FROM pre_todo WHERE slug = ?1")?;
            let mut tape_st = tx.prepare_cached("INSERT OR REPLACE INTO tapes (slug, data) VALUES (?1, ?2)")?;
            // 第一次存就没对上的(补拉以前的轮次): checked_at 留 0, 马上再查一遍, 以后才按间隔来
            let mut done = tx.prepare_cached(
                "UPDATE rounds SET fetched = 1, pay_up = ?2, pay_down = ?3, fills = ?4, traders = ?5, fetched_at = ?6,
                        checked_at = CASE WHEN fetched = 0 AND ?7 <> '' THEN 0 ELSE ?6 END, flaw = ?7, taker_sh = ?8 WHERE slug = ?1",
            )?;
            let mut st = tx.prepare_cached(
                "INSERT INTO pos (slug, wallet, up_buy_sh, up_buy_usd, up_sell_sh, up_sell_usd, dn_buy_sh, dn_buy_usd, dn_sell_sh, dn_sell_usd, taker_usd, maker_usd, fee, fills, first_ts, last_ts, pnl, buy_pre, buy_late, taker_pre, maker_pre)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)",
            )?;
            for r in rounds {
                let (slug, pay) = (r.slug, r.pay);
                // 这一轮刚被 prune_before 清理了: 不写, 免得留下没有轮次的持仓、逐笔成交
                type Now = ((String, String), Option<(f64, f64)>, Basis);
                let now_is = of
                    .query_row(params![slug], |r| {
                        Ok(((r.get(0)?, r.get(1)?), r.get::<_, Option<f64>>(2)?.zip(r.get(3)?), (r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)))
                    })
                    .optional()?;
                let Some((day, known, basis)): Option<Now> = now_is else { continue };
                // 拉成交的这一会儿结算价、开收盘时间或费率改了: 盈亏是按旧的算的, 不存, 下次按新的重新统计
                if known.is_some_and(|k| k != pay) || basis != r.basis {
                    continue;
                }
                done.execute(params![slug, pay.0, pay.1, r.fills as i64, r.pos.len() as i64, now, r.audit.flaw, r.audit.taker_sh])?;
                touched.insert(day);
                del.execute(params![slug])?;
                todo.execute(params![slug])?;
                tape_st.execute(params![slug, r.tape])?;
                for p in &r.pos {
                    st.execute(params![
                        p.slug,
                        p.wallet,
                        p.buy_sh[0],
                        p.buy_usd[0],
                        p.sell_sh[0],
                        p.sell_usd[0],
                        p.buy_sh[1],
                        p.buy_usd[1],
                        p.sell_sh[1],
                        p.sell_usd[1],
                        p.taker_usd,
                        p.maker_usd,
                        p.fee,
                        p.fills as i64,
                        p.first_ts,
                        p.last_ts,
                        p.pnl(pay),
                        p.buy_pre,
                        p.buy_late,
                        p.taker_pre,
                        p.maker_pre
                    ])?;
                }
            }
            // 名字没变的不写
            let mut st = tx.prepare_cached(
                "INSERT INTO names (wallet, name) VALUES (?1, ?2) ON CONFLICT (wallet) DO UPDATE SET name = excluded.name WHERE names.name <> excluded.name",
            )?;
            for (w, n) in names {
                if !n.is_empty() {
                    renamed += st.execute(params![w, n])?;
                }
            }
            for (market, day) in &touched {
                // 这一天原来汇总好了: 汇总作废, 等后台重建
                if unroll.execute(params![market, day])? > 0 {
                    unroll_rows.execute(params![market, day])?;
                }
                self.bump(market, day)?;
            }
            Ok(renamed)
        })
    }

    /// 统计完了、还没汇总的日子(新的在前)
    pub fn rollups_missing(&self, limit: usize) -> Result<Vec<(String, String)>> {
        let mut st = self.conn.prepare_cached(
            "SELECT d.market, d.day FROM days d WHERE d.complete = 1
               AND NOT EXISTS (SELECT 1 FROM rollups u WHERE u.market = d.market AND u.day = d.day)
             ORDER BY d.day DESC LIMIT ?1",
        )?;
        let it = st.query_map(params![limit as i64], |r| Ok((r.get(0)?, r.get(1)?)))?;
        it.collect()
    }

    /// 把一个市场一天按地址汇总进 wday; 返回几行
    pub fn build_rollup(&self, market: &str, day: &str) -> Result<usize> {
        self.immediate(|| {
            self.conn.execute("DELETE FROM wday WHERE market = ?1 AND day = ?2", params![market, day])?;
            let n = self.conn.execute(
                &format!(
                    "INSERT INTO wday (market, day, wallet, {DAY_COLS})
                     SELECT r.market, r.day, p.wallet, {DAY_AGG} FROM rounds r CROSS JOIN pos p ON p.slug = r.slug
                     WHERE r.market = ?1 AND r.day = ?2 AND r.fetched = 1 GROUP BY p.wallet"
                ),
                params![market, day],
            )?;
            self.conn.execute("INSERT OR REPLACE INTO rollups (market, day, built_at) VALUES (?1, ?2, ?3)", params![market, day, Clock::now()])?;
            Ok(n)
        })
    }

    /// 缓存文件里空着、可以接着用的地方(字节)
    pub fn spare_bytes(&self) -> Result<u64> {
        let one = |sql: &str| self.conn.query_row(sql, [], |r| r.get::<_, i64>(0));
        Ok((one("PRAGMA freelist_count")? * one("PRAGMA page_size")?).max(0) as u64)
    }

    /// 删掉 before 之前的日子(keep 里的不删: 页面正在看); 返回删了几天。
    /// `closed_by`: 有轮次在这个时刻以后才收盘的日子也不删(外汇周一那轮周六就开盘, 只留一两天时会还没收盘就被删掉)。
    /// 一次只删十几轮、一个短事务: 事务越小要的 WAL 越少, 磁盘快满了也删得动, 也不长时间占着写锁; `stop` 返回 true 就停在两个事务之间
    pub fn prune_before(&self, before: &str, closed_by: i64, keep: &[String], stop: &dyn Fn() -> bool) -> Result<usize> {
        let todo: Vec<(String, String)> = {
            let mut st = self.conn.prepare(
                "SELECT day, market FROM (
                   SELECT day, market FROM rounds WHERE day < ?1
                   UNION SELECT day, market FROM days WHERE day < ?1
                   UNION SELECT day, market FROM rollups WHERE day < ?1)
                 EXCEPT SELECT day, market FROM rounds WHERE day < ?1 AND end_ts > ?2
                 ORDER BY 1, 2",
            )?;
            let it = st.query_map(params![before, closed_by], |r| Ok((r.get(0)?, r.get(1)?)))?;
            it.collect::<Result<_>>()?
        };
        let mut gone = BTreeSet::new();
        for (day, market) in todo.iter().filter(|(d, _)| !keep.contains(d)) {
            // 先去掉这一天的汇总和"统计完了"的标记: 删到一半停下来, 也不会拿剩下的几轮去汇总
            self.immediate(|| self.reopen_day(market, day))?;
            loop {
                if stop() {
                    return Ok(gone.len());
                }
                let n = self.immediate(|| {
                    let slugs: Vec<String> = {
                        let mut st = self.conn.prepare_cached("SELECT slug FROM rounds WHERE market = ?1 AND day = ?2 LIMIT ?3")?;
                        let it = st.query_map(params![market, day, PRUNE_BATCH], |r| r.get(0))?;
                        it.collect::<Result<_>>()?
                    };
                    for sql in ["DELETE FROM pos WHERE slug = ?1", "DELETE FROM tapes WHERE slug = ?1", "DELETE FROM pre_todo WHERE slug = ?1", "DELETE FROM rounds WHERE slug = ?1"] {
                        let mut st = self.conn.prepare_cached(sql)?;
                        for s in &slugs {
                            st.execute(params![s])?;
                        }
                    }
                    // 删完了, 这一天的记录也不要了; 没删完的换个版本号, 开着的页面知道数据变了
                    if slugs.is_empty() {
                        self.conn.prepare_cached("DELETE FROM days WHERE market = ?1 AND day = ?2")?.execute(params![market, day])?;
                    } else {
                        self.bump(market, day)?;
                    }
                    Ok(slugs.len())
                })?;
                if n == 0 {
                    break;
                }
                // 让一让: 别的连接在排队等写锁
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            gone.insert(day);
        }
        Ok(gone.len())
    }

    /// 一个市场在 [d1, d2] 里每个地址的合计(按盈亏从高到低)
    pub fn board(&self, market: &str, d1: &str, d2: &str) -> Result<Vec<Agg>> {
        let src = day_rows("market = ?1 AND day BETWEEN ?2 AND ?3", "r.market = ?1 AND r.day BETWEEN ?2 AND ?3", "CROSS JOIN");
        // 盈亏一样的按地址排: 名次每次都一样, 和全部市场页也一样
        let sql = format!("SELECT wallet, {} FROM ({src}) GROUP BY wallet ORDER BY SUM(pnl) DESC, wallet", agg_select("?2"));
        let mut st = self.conn.prepare_cached(&sql)?;
        let it = st.query_map(params![market, d1, d2], |r| agg_from(r, 0, 1))?;
        it.collect()
    }

    /// 一个市场在 [d1, d2] 里每个地址的合计(按地址排), 一行一行交给 f, 不一次全读进内存
    pub fn each_total(&self, market: &str, d1: &str, d2: &str, mut f: impl FnMut(&str, Total)) -> Result<()> {
        let src = day_rows("market = ?1 AND day BETWEEN ?2 AND ?3", "r.market = ?1 AND r.day BETWEEN ?2 AND ?3", "CROSS JOIN");
        let mut st = self.conn.prepare_cached(&format!(
            "SELECT wallet, SUM(pnl), SUM(volume), SUM(fee), SUM(maker), SUM(taker), SUM(taker_pre), SUM(maker_pre), SUM(rounds), SUM(wins)
             FROM ({src}) GROUP BY wallet"
        ))?;
        let mut rows = st.query(params![market, d1, d2])?;
        while let Some(r) = rows.next()? {
            let t = Total {
                pnl: r.get(1)?,
                volume: r.get(2)?,
                fee: r.get(3)?,
                maker: r.get(4)?,
                taker: r.get(5)?,
                taker_pre: r.get(6)?,
                maker_pre: r.get(7)?,
                rounds: r.get(8)?,
                wins: r.get(9)?,
            };
            f(r.get_ref(0)?.as_str()?, t);
        }
        Ok(())
    }

    /// 里面的几次查询看到的是同一时刻的数据(同步正好在写, 也不会一半新一半旧)
    pub fn snapshot<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let _tx = self.conn.unchecked_transaction()?;
        f()
    }

    /// 几个地址在 [d1, d2] 里每个 (市场, 地址) 的合计(观察列表"全部市场"用); 分批查避免超 SQLite 参数上限
    pub fn wallets_by_market(&self, wallets: &[&str], d1: &str, d2: &str) -> Result<Vec<(String, Agg)>> {
        if wallets.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for chunk in wallets.chunks(500) {
            let n = chunk.len();
            let marks = (1..=n).map(|i| format!("?{i}")).collect::<Vec<_>>().join(",");
            let (a, b) = (n + 1, n + 2);
            let src = day_rows(
                &format!("wallet IN ({marks}) AND day BETWEEN ?{a} AND ?{b}"),
                &format!("p.wallet IN ({marks}) AND r.day BETWEEN ?{a} AND ?{b}"),
                "JOIN",
            );
            let sql = format!("SELECT market, wallet, {} FROM ({src}) GROUP BY market, wallet", agg_select(&format!("?{a}")));
            let mut st = self.conn.prepare(&sql)?;
            let mut args: Vec<&dyn rusqlite::ToSql> = chunk.iter().map(|w| w as &dyn rusqlite::ToSql).collect();
            args.push(&d1);
            args.push(&d2);
            let it = st.query_map(args.as_slice(), |r| Ok((r.get::<_, String>(0)?, agg_from(r, 1, 2)?)))?;
            for row in it {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// 每个市场在 [d1, d2] 内已经向 Gamma 列出过轮次的天数
    pub fn listed_days_by_market(&self, d1: &str, d2: &str) -> Result<HashMap<String, i64>> {
        let mut st = self.conn.prepare_cached(
            "SELECT market, COUNT(*) FROM days WHERE day BETWEEN ?1 AND ?2 AND listed_at > 0 GROUP BY market",
        )?;
        let it = st.query_map(params![d1, d2], |r| Ok((r.get(0)?, r.get(1)?)))?;
        it.collect()
    }

    /// 一个市场在 [d1, d2] 里每天统计好的轮数、这些轮次开盘落在几个钟点里(判断"程序化押方向"用); 从 d1 起一天一个
    pub fn day_hours(&self, market: &str, d1: &str, d2: &str) -> Result<Vec<(i64, i64)>> {
        let mut st = self.conn.prepare_cached(
            "SELECT day, COUNT(*), COUNT(DISTINCT start_ts / 3600) FROM rounds
             WHERE market = ?1 AND day BETWEEN ?2 AND ?3 AND fetched = 1 GROUP BY day",
        )?;
        let it = st.query_map(params![market, d1, d2], |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?))))?;
        let by: HashMap<String, (i64, i64)> = it.collect::<Result<_>>()?;
        Ok(Clock::days_between(d1, d2).iter().map(|d| by.get(d).copied().unwrap_or_default()).collect())
    }

    /// 每个市场在 [d1, d2] 里的轮次情况
    pub fn market_summary(&self, d1: &str, d2: &str) -> Result<Vec<MarketSummary>> {
        let mut st = self.conn.prepare_cached(
            "SELECT market, COUNT(*), COALESCE(SUM(pay_up IS NOT NULL), 0), COALESCE(SUM(fetched), 0), COALESCE(SUM(volume), 0)
             FROM rounds WHERE day BETWEEN ?1 AND ?2 GROUP BY market",
        )?;
        let it = st.query_map(params![d1, d2], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
        it.collect()
    }

    /// 一个地址在 [d1, d2] 里参与过的每一轮(全部市场)
    pub fn wallet_rounds(&self, wallet: &str, d1: &str, d2: &str) -> Result<Vec<(RoundRow, Pos, f64)>> {
        let sql = format!(
            "SELECT {}, {POS_COLS} FROM pos p JOIN rounds r ON r.slug = p.slug
             WHERE p.wallet = ?1 AND r.day BETWEEN ?2 AND ?3 AND r.fetched = 1 ORDER BY r.start_ts",
            ROUND_COLS.split(", ").map(|c| format!("r.{c}")).collect::<Vec<_>>().join(", ")
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let it = st.query_map(params![wallet, d1, d2], |r| {
            let round = round_from(r, 0)?;
            let (pos, pnl) = pos_from(r, ROUND_N)?;
            Ok((round, pos, pnl))
        })?;
        it.collect()
    }

    /// 一个市场某一天的全部轮次
    pub fn rounds_of(&self, market: &str, day: &str) -> Result<Vec<RoundRow>> {
        let sql = format!("SELECT {ROUND_COLS} FROM rounds WHERE market = ?1 AND day = ?2 ORDER BY start_ts");
        let mut st = self.conn.prepare_cached(&sql)?;
        let it = st.query_map(params![market, day], |r| round_from(r, 0))?;
        it.collect()
    }

    /// 一个市场某一天每一轮(统计过、有人成交的): 赚得最多 / 亏得最多的地址, 成交额和其中开盘前成交的
    pub fn round_stats(&self, market: &str, day: &str) -> Result<HashMap<String, RoundStat>> {
        let mut st = self.conn.prepare_cached(
            "SELECT p.slug, p.wallet, p.pnl, p.taker_usd, p.taker_pre FROM pos p JOIN rounds r ON r.slug = p.slug WHERE r.market = ?1 AND r.day = ?2",
        )?;
        let mut out: HashMap<String, RoundStat> = HashMap::new();
        let rows = st.query_map(params![market, day], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, f64>(2)?, r.get::<_, f64>(3)?, r.get::<_, f64>(4)?))
        })?;
        for row in rows {
            let (slug, w, pnl, taker, pre) = row?;
            let e = out.entry(slug).or_insert_with(|| RoundStat { best: (w.clone(), pnl), worst: (w.clone(), pnl), ..RoundStat::default() });
            e.taker += taker;
            e.taker_pre += pre;
            if pnl > e.best.1 {
                e.best = (w.clone(), pnl);
            }
            if pnl < e.worst.1 {
                e.worst = (w, pnl);
            }
        }
        Ok(out)
    }

    /// 一轮里每个地址的持仓和盈亏(按盈亏从高到低)
    pub fn round_positions(&self, slug: &str) -> Result<Vec<(Pos, f64)>> {
        let sql = format!("SELECT {POS_COLS} FROM pos p WHERE p.slug = ?1 ORDER BY p.pnl DESC, p.wallet");
        let mut st = self.conn.prepare_cached(&sql)?;
        let it = st.query_map(params![slug], |r| pos_from(r, 0))?;
        it.collect()
    }

    /// 一轮存下来的逐笔成交(压缩的)
    pub fn tape(&self, slug: &str) -> Result<Option<Vec<u8>>> {
        let mut st = self.conn.prepare_cached("SELECT data FROM tapes WHERE slug = ?1")?;
        st.query_row(params![slug], |r| r.get(0)).optional()
    }

    pub fn names(&self, wallets: &[&str]) -> Result<HashMap<String, String>> {
        let mut out = HashMap::new();
        let mut st = self.conn.prepare_cached("SELECT name FROM names WHERE wallet = ?1")?;
        for w in wallets {
            if let Some(n) = st.query_row(params![w], |r| r.get::<_, String>(0)).optional()? {
                out.insert(w.to_string(), n);
            }
        }
        Ok(out)
    }

    pub fn all_names(&self) -> Result<HashMap<String, String>> {
        let mut st = self.conn.prepare_cached("SELECT wallet, name FROM names")?;
        let it = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        it.collect()
    }

    /// 查过的钱包类型(RPC 没答上来的不算)
    pub fn wallet_kinds(&self) -> Result<Kinds> {
        let mut st = self.conn.prepare_cached("SELECT wallet, kind FROM wallet_kinds WHERE kind <> 'error'")?;
        let mut rows = st.query([])?;
        let mut out = Kinds::default();
        while let Some(r) = rows.next()? {
            out.insert(r.get_ref(0)?.as_str()?, r.get_ref(1)?.as_str()?);
        }
        Ok(out)
    }

    pub fn save_wallet_kinds(&self, kinds: &[(String, &str)], now: i64) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut st = tx.prepare_cached("INSERT OR REPLACE INTO wallet_kinds (wallet, kind, checked_at) VALUES (?1, ?2, ?3)")?;
            for (w, k) in kinds {
                st.execute(params![w, k, now])?;
            }
        }
        tx.commit()
    }

    /// 从 d1 起出现过、还没查过钱包类型的地址(成交额大的在前);
    /// 查出来是 none(没部署)的过了 recheck_none 再查, RPC 没答上来(error)的过了 recheck_error 再查
    pub fn wallets_unchecked(&self, d1: &str, recheck_none: i64, recheck_error: i64, limit: usize) -> Result<Vec<String>> {
        // CROSS JOIN: 先挑出这几天的轮次再按轮次找地址(不然 SQLite 会把整张 pos 扫一遍); 汇总好的日子直接读 wday
        let src = day_rows("day >= ?1", "r.day >= ?1", "CROSS JOIN");
        let sql = format!(
            "SELECT x.wallet FROM ({src}) x GROUP BY x.wallet
             HAVING NOT EXISTS (SELECT 1 FROM wallet_kinds k WHERE k.wallet = x.wallet
                 AND ((k.kind <> 'none' AND k.kind <> 'error') OR (k.kind = 'none' AND k.checked_at >= ?2) OR (k.kind = 'error' AND k.checked_at >= ?4)))
             ORDER BY SUM(x.volume) DESC LIMIT ?3"
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let it = st.query_map(params![d1, recheck_none, limit as i64, recheck_error], |r| r.get(0))?;
        it.collect()
    }

    /// 叫这个名字的地址(不分大小写, 要完全一样; 昵称会重名, 最多给 `max` 个)
    pub fn wallets_by_name(&self, name: &str, max: usize) -> Result<Vec<String>> {
        let mut st = self.conn.prepare_cached("SELECT wallet FROM names WHERE lower(name) = lower(?1) ORDER BY wallet LIMIT ?2")?;
        let it = st.query_map(params![name.trim(), max as i64], |r| r.get(0))?;
        it.collect()
    }

    /// 昵称里带这几个字的(不分大小写; 开头就是的在前, 名字短的在前): 最多 `max` 个 (地址, 昵称), 和一共有几个
    pub fn names_like(&self, text: &str, max: usize) -> Result<(Vec<(String, String)>, usize)> {
        let mut st = self.conn.prepare_cached(
            "SELECT wallet, name, COUNT(*) OVER () FROM names WHERE instr(lower(name), lower(?1)) > 0
             ORDER BY instr(lower(name), lower(?1)) > 1, length(name), name, wallet LIMIT ?2",
        )?;
        let mut total = 0;
        let it = st.query_map(params![text.trim(), max as i64], |r| {
            total = r.get::<_, i64>(2)? as usize;
            Ok((r.get(0)?, r.get(1)?))
        })?;
        let hits = it.collect::<Result<Vec<_>>>()?;
        Ok((hits, total))
    }

    /// 本地缓存里有没有这个地址的成交记录(防随机地址打爆链上 RPC)
    pub fn has_wallet(&self, wallet: &str) -> Result<bool> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 WHERE EXISTS (SELECT 1 FROM wday WHERE wallet = ?1)
                 OR EXISTS (SELECT 1 FROM pos WHERE wallet = ?1)
                 OR EXISTS (SELECT 1 FROM names WHERE wallet = ?1)",
                params![wallet],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Round;

    fn clock() -> Clock {
        Clock::new("Asia/Shanghai").unwrap()
    }

    fn round(ts: i64, pay: Option<(f64, f64)>) -> Round {
        Round {
            slug: format!("btc-updown-5m-{ts}"),
            event_id: "1".into(),
            condition_id: format!("0x{ts:x}"),
            title: "t".into(),
            start_ts: ts,
            end_ts: ts + 300,
            pay,
            closed: pay.is_some(),
            fee_rate: 0.05,
            fee_exp: 1.0,
            volume: 10.0,
            token_up: "1".into(),
            token_down: "2".into(),
        }
    }

    fn pos(slug: &str, wallet: &str, up: f64, cost: f64) -> Pos {
        Pos {
            slug: slug.into(),
            wallet: wallet.into(),
            buy_sh: [up, 0.0],
            buy_usd: [cost, 0.0],
            taker_usd: cost,
            fills: 1,
            first_ts: 1,
            last_ts: 2,
            ..Pos::default()
        }
    }

    #[test]
    fn missing_file_is_not_recreated() {
        let db = TmpDb::new("gone");
        assert!(Store::open_fast(&db.0).is_err() && !db.0.exists());
        Store::open(&db.0, &clock()).unwrap();
        assert!(Store::open_fast(&db.0).is_ok());
    }

    #[test]
    fn round_trip() {
        let c = clock();
        let s = Store::memory(&c).unwrap();
        let ts = 1796613300;
        s.upsert_rounds("btc-updown-5m", &[round(ts, Some((1.0, 0.0))), round(ts + 300, None)], &c).unwrap();
        let day = c.day_of(ts);
        let pending = s.pending("btc-updown-5m", &day).unwrap();
        assert_eq!(pending.len(), 1);
        let slug = &pending[0].slug;
        let mut names = HashMap::new();
        names.insert("0xa".to_string(), "alice".to_string());
        s.save_round(slug, (1.0, 0.0), &[pos(slug, "0xa", 10.0, 6.0), pos(slug, "0xb", 0.0, 0.0)], 2, &names, &[1, 0]).unwrap();
        assert!(s.pending("btc-updown-5m", &day).unwrap().is_empty());
        let board = s.board("btc-updown-5m", &day, &day).unwrap();
        assert_eq!(board[0].wallet, "0xa");
        assert!((board[0].pnl - 4.0).abs() < 1e-9);
        assert_eq!(board[0].wins, 1);
        let st = s.day_status("btc-updown-5m", &day, ts + 10_000).unwrap();
        assert_eq!((st.total, st.resolved, st.fetched, st.ended), (2, 1, 1, 2));
        // 再更新一次轮次信息, 已经拉过的不丢
        s.upsert_rounds("btc-updown-5m", &[round(ts, Some((1.0, 0.0)))], &c).unwrap();
        assert!(s.round(slug).unwrap().unwrap().fetched);
        let w = s.wallet_rounds("0xa", &day, &day).unwrap();
        assert_eq!(w.len(), 1);
        assert_eq!(w[0].1.buy_sh[0], 10.0);
        assert_eq!(s.wallets_by_name("ALICE", 5).unwrap(), ["0xa"]);
        // 昵称会重名
        s.conn.execute_batch("INSERT INTO names (wallet, name) VALUES ('0xc', 'alice'), ('0xd', 'Alicia')").unwrap();
        assert_eq!(s.wallets_by_name("Alice ", 5).unwrap(), ["0xa", "0xc"]);
        assert_eq!(s.wallets_by_name("Alice", 1).unwrap(), ["0xa"]);
        // 只记得一部分: 开头就是的在前、短的在前; 通配符当普通字; 总数不受 max 限制
        s.conn.execute_batch("INSERT INTO names (wallet, name) VALUES ('0xe', 'Malice'), ('0xf', '100%_ali')").unwrap();
        let like = |t: &str, max: usize| { let (v, n) = s.names_like(t, max).unwrap(); (v.into_iter().map(|x| x.0).collect::<Vec<_>>(), n) };
        assert_eq!(like(" ALIC ", 9), (vec!["0xa".to_string(), "0xc".into(), "0xd".into(), "0xe".into()], 4));
        assert_eq!(like("ali", 2), (vec!["0xa".to_string(), "0xc".into()], 5));
        assert_eq!(like("%_", 9), (vec!["0xf".to_string()], 1));
        assert_eq!(like("bob%", 9), (vec![], 0));
        let mut seen = Vec::new();
        s.each_total("btc-updown-5m", &day, &day, |w, t| seen.push((w.to_string(), t.pnl, t.rounds, t.wins))).unwrap();
        assert_eq!(seen, [("0xa".to_string(), 4.0, 1, 1), ("0xb".to_string(), 0.0, 1, 0)]);
    }

    #[test]
    fn rollup_matches_raw() {
        let c = clock();
        let s = Store::memory(&c).unwrap();
        let ts = 1796613300;
        s.upsert_rounds("btc-updown-5m", &[round(ts, Some((1.0, 0.0))), round(ts + 300, Some((0.0, 1.0))), round(ts + 7200, Some((1.0, 0.0)))], &c).unwrap();
        let day = c.day_of(ts);
        for (i, r) in s.pending("btc-updown-5m", &day).unwrap().iter().enumerate() {
            let a = Pos { taker_pre: 1.0 + i as f64, maker_pre: 0.5, ..pos(&r.slug, "0xa", 10.0, 6.0 + i as f64) };
            let p = vec![a, pos(&r.slug, "0xb", 5.0, 1.0)];
            s.save_round(&r.slug, r.pay().unwrap(), &p, 2, &HashMap::new(), &[1]).unwrap();
        }
        let raw = s.board("btc-updown-5m", &day, &day).unwrap();
        s.mark_listed("btc-updown-5m", &day, ts, true).unwrap();
        assert_eq!(s.rollups_missing(10).unwrap().len(), 1);
        assert_eq!(s.build_rollup("btc-updown-5m", &day).unwrap(), 2);
        assert!(s.rollups_missing(10).unwrap().is_empty());
        let rolled = s.board("btc-updown-5m", &day, &day).unwrap();
        assert_eq!(format!("{raw:?}"), format!("{rolled:?}"));
        assert_eq!(rolled[0].active_hours, 2);
        let a = rolled.iter().find(|x| x.wallet == "0xa").unwrap();
        assert_eq!((a.taker_pre, a.maker_pre, a.pre_volume()), (6.0, 1.5, 7.5));
        // 重新统计一轮: 汇总作废, 结果跟着变
        let slug = format!("btc-updown-5m-{ts}");
        s.save_round(&slug, (1.0, 0.0), &[pos(&slug, "0xc", 100.0, 1.0)], 1, &HashMap::new(), &[1]).unwrap();
        assert_eq!(s.rollups_missing(10).unwrap().len(), 1);
        let after = s.board("btc-updown-5m", &day, &day).unwrap();
        assert_eq!(after[0].wallet, "0xc");
        assert_eq!(s.wallets_unchecked(&day, 0, 0, 10).unwrap().len(), 3);
    }

    #[test]
    fn save_rounds_orphan_guard_skips_missing_round() {
        let c = clock();
        let s = Store::memory(&c).unwrap();
        let slug = "btc-updown-5m-1796613300";
        // rounds 表里没有这一轮时不得写入 pos / tapes 孤儿记录
        s.save_round(slug, (1.0, 0.0), &[pos(slug, "0xa", 10.0, 5.0)], 1, &HashMap::new(), &[1, 2]).unwrap();
        assert!(s.round(slug).unwrap().is_none());
        assert!(s.round_positions(slug).unwrap().is_empty());
        assert!(s.tape(slug).unwrap().is_none());
    }

    /// 拉成交的那几秒里费率、开收盘时间更正了: 按旧的算出来的盈亏不存, 这一轮照样等着统计
    #[test]
    fn save_checks_what_it_was_computed_from() {
        let c = clock();
        let s = Store::memory(&c).unwrap();
        let (m, ts) = ("btc-updown-5m", 1_796_573_700);
        let first = Round { fee_rate: -1.0, ..round(ts, Some((1.0, 0.0))) };
        s.upsert_rounds(m, std::slice::from_ref(&first), &c).unwrap();
        let old = s.round(&first.slug).unwrap().unwrap().basis();
        let save = |basis: Basis| {
            let r = RoundSave { slug: &first.slug, pay: (1.0, 0.0), basis, pos: vec![pos(&first.slug, "0xa", 10.0, 6.0)], fills: 1, tape: vec![1], audit: Audit::default() };
            s.save_rounds(&[r], &HashMap::new()).unwrap();
            s.round(&first.slug).unwrap().unwrap().fetched
        };
        for fixed in [round(ts, None), Round { end_ts: ts + 600, ..round(ts, None) }] {
            s.upsert_rounds(m, &[fixed], &c).unwrap();
            assert!(!save(old));
        }
        assert!(save(s.round(&first.slug).unwrap().unwrap().basis()));
    }

    /// 盈亏一样的按地址排: 每次都一样, 和全部市场页也一样
    #[test]
    fn equal_pnl_is_ordered_by_address() {
        let c = clock();
        let s = Store::memory(&c).unwrap();
        let (m, ts) = ("btc-updown-5m", 1_796_573_700);
        let rounds: Vec<Round> = (0..4).map(|i| round(ts + i * 300, Some((1.0, 0.0)))).collect();
        s.upsert_rounds(m, &rounds, &c).unwrap();
        // 一半在汇总里, 一半现算; 地址故意倒着存
        for (r, w) in rounds.iter().zip(["0xd", "0xb", "0xc", "0xa"]) {
            s.save_round(&r.slug, (1.0, 0.0), &[pos(&r.slug, w, 10.0, 6.0)], 1, &HashMap::new(), &[1]).unwrap();
        }
        let day = c.day_of(ts);
        let order = || s.board(m, &day, &day).unwrap().into_iter().map(|a| a.wallet).collect::<Vec<_>>();
        assert_eq!(order(), ["0xa", "0xb", "0xc", "0xd"]);
        s.mark_listed(m, &day, ts, true).unwrap();
        s.build_rollup(m, &day).unwrap();
        assert_eq!(order(), ["0xa", "0xb", "0xc", "0xd"]);
    }

    #[test]
    fn upsert_rounds_resets_fetched_on_pay_flip() {
        let c = clock();
        let s = Store::memory(&c).unwrap();
        let ts = 1796613300;
        let slug = format!("btc-updown-5m-{ts}");
        let day = c.day_of(ts);
        s.upsert_rounds("btc-updown-5m", &[round(ts, Some((1.0, 0.0)))], &c).unwrap();
        s.save_round(&slug, (1.0, 0.0), &[pos(&slug, "0xa", 10.0, 6.0)], 1, &HashMap::new(), &[1]).unwrap();
        s.mark_listed("btc-updown-5m", &day, ts, true).unwrap();
        assert_eq!(s.build_rollup("btc-updown-5m", &day).unwrap(), 1);
        // 相同结算价不重置
        s.upsert_rounds("btc-updown-5m", &[round(ts, Some((1.0, 0.0)))], &c).unwrap();
        assert!(s.round(&slug).unwrap().unwrap().fetched);
        assert!(s.rollups_missing(10).unwrap().is_empty());
        // 仲裁翻转结算价: 必须重置 fetched=0 并作废 rollup / wday 与 complete
        s.upsert_rounds("btc-updown-5m", &[round(ts, Some((0.0, 1.0)))], &c).unwrap();
        let r = s.round(&slug).unwrap().unwrap();
        assert!(!r.fetched);
        assert_eq!(r.pay(), Some((0.0, 1.0)));
        assert!(!s.day_status("btc-updown-5m", &day, ts + 1000).unwrap().complete);
        assert!(s.board("btc-updown-5m", &day, &day).unwrap().is_empty());
    }

    /// 测试用的缓存文件, 用完连 -wal、-shm 一起删
    struct TmpDb(std::path::PathBuf);
    impl TmpDb {
        fn new(name: &str) -> TmpDb {
            let t = TmpDb(std::env::temp_dir().join(format!("poly_store_{name}_{}.db", std::process::id())));
            t.clean();
            t
        }
        fn clean(&self) {
            for tail in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{tail}", self.0.display()));
            }
        }
    }
    impl Drop for TmpDb {
        fn drop(&mut self) {
            self.clean();
        }
    }

    /// 两轮统计好、汇总好的缓存(北京时间 12-07 的 00:15 和 23:55, 按纽约时间分在两天)
    fn two_rounds(s: &Store, c: &Clock) -> [Round; 2] {
        let ts = 1_796_573_700; // 2026-12-07 00:15 北京 = 12-06 11:15 纽约
        let rounds = [round(ts, Some((1.0, 0.0))), round(ts + 85_200, Some((0.0, 1.0)))];
        s.upsert_rounds("btc-updown-5m", &rounds, c).unwrap();
        for r in &rounds {
            s.save_round(&r.slug, r.pay.unwrap(), &[pos(&r.slug, "0xa", 10.0, 6.0)], 1, &HashMap::new(), &[1]).unwrap();
            let day = c.day_of(r.start_ts);
            s.mark_listed("btc-updown-5m", &day, ts, true).unwrap();
            s.build_rollup("btc-updown-5m", &day).unwrap();
        }
        rounds
    }

    /// 缓存里和日期有关的全部内容
    fn dump_days(s: &Store) -> Vec<String> {
        let mut out = Vec::new();
        for sql in ["SELECT 'r' || slug || day || fetched FROM rounds ORDER BY slug", "SELECT 'd' || market || day || complete FROM days ORDER BY 1", "SELECT 'w' || market || day || wallet || pnl FROM wday ORDER BY 1", "SELECT 'u' || market || day FROM rollups ORDER BY 1", "SELECT 'm' || value FROM meta WHERE key = 'tz'"] {
            let mut st = s.conn.prepare(sql).unwrap();
            let rows: Vec<String> = st.query_map([], |r| r.get(0)).unwrap().map(|x| x.unwrap()).collect();
            out.extend(rows);
        }
        out
    }

    /// 时区和缓存的不一样: 命令行默认报错、一个字节都不动; 明确要改(看板启动)才改, 改完每一轮的日期都对
    #[test]
    fn other_timezone_refuses_unless_asked() {
        let (sh, ny) = (clock(), Clock::new("America/New_York").unwrap());
        let db = TmpDb::new("tz");
        let before = {
            let s = Store::open(&db.0, &sh).unwrap();
            two_rounds(&s, &sh);
            dump_days(&s)
        };
        let err = Store::open_opts(&db.0, &ny, TzRule::Refuse).err().unwrap().to_string();
        assert!(err.contains("Asia/Shanghai") && err.contains("America/New_York") && err.contains("--rewrite-tz"), "{err}");
        // 时区一样的照常打开, 内容没变
        assert_eq!(dump_days(&Store::open_opts(&db.0, &sh, TzRule::Refuse).unwrap()), before);
        let s = Store::open_opts(&db.0, &ny, TzRule::Rewrite).unwrap();
        assert_eq!(s.tz().unwrap().as_deref(), Some("America/New_York"));
        for r in s.conn.prepare("SELECT day, start_ts FROM rounds").unwrap().query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).unwrap() {
            let (day, ts) = r.unwrap();
            assert_eq!(day, ny.day_of(ts));
        }
    }

    /// 看板开着的时候, 别的程序把缓存改成了另一个时区: 看板再写轮次要被挡住, 不能把日期写乱
    #[test]
    fn writes_are_refused_after_the_timezone_changed() {
        let (sh, ny) = (clock(), Clock::new("America/New_York").unwrap());
        let db = TmpDb::new("tz_live");
        let board = Store::open(&db.0, &sh).unwrap();
        let rounds = two_rounds(&board, &sh);
        let other = Store::open_opts(&db.0, &ny, TzRule::Rewrite).unwrap();
        let before = dump_days(&other);
        let err = board.upsert_rounds("btc-updown-5m", &[round(rounds[0].start_ts + 600, None)], &sh).unwrap_err().to_string();
        assert!(err.contains("America/New_York"), "{err}");
        assert!(board.upsert_rounds("btc-updown-5m", &[Round { end_ts: rounds[0].end_ts + 60, ..rounds[0].clone() }], &sh).is_err());
        assert_eq!(dump_days(&other), before);
    }

    /// 以前被改乱过的缓存(时区写着北京, 有的轮次却记在纽约的日期上): 打开时改正, 涉及的两天重新汇总
    #[test]
    fn wrong_days_are_repaired_on_open() {
        let sh = clock();
        let db = TmpDb::new("tz_repair");
        let slug = {
            let s = Store::open(&db.0, &sh).unwrap();
            let rounds = two_rounds(&s, &sh);
            s.conn.execute("UPDATE rounds SET day = '2026-12-06' WHERE slug = ?1", params![rounds[0].slug]).unwrap();
            rounds[0].slug.clone()
        };
        let s = Store::open_opts(&db.0, &sh, TzRule::Refuse).unwrap();
        assert_eq!(s.round(&slug).unwrap().unwrap().day, "2026-12-07");
        // 这一天的汇总作废了, 现算出来的是两轮
        assert!(!s.day_status("btc-updown-5m", "2026-12-07", 0).unwrap().complete);
        assert_eq!(s.board("btc-updown-5m", "2026-12-07", "2026-12-07").unwrap()[0].rounds, 2);
        assert_eq!(s.repair_days(&sh).unwrap(), 0);
    }

    /// 没变化的轮次不写; 开收盘时间、费率更正了的重新统计(挪了日期的两天都重新汇总); 新列出来的没写成交额时留着原来的
    #[test]
    fn upsert_rewrites_only_what_changed() {
        let c = clock();
        let s = Store::memory(&c).unwrap();
        let rounds = two_rounds(&s, &c);
        let m = "btc-updown-5m";
        let complete = |d: &str| s.day_status(m, d, 0).unwrap().complete;
        let writes = || s.conn.total_changes();
        let n = writes();
        s.upsert_rounds(m, &rounds, &c).unwrap();
        // 统计过的轮次, 新列出来的没写结算价、成交额、condition: 也不算变
        let blank = Round { pay: None, volume: 0.0, condition_id: String::new(), ..rounds[0].clone() };
        s.upsert_rounds(m, std::slice::from_ref(&blank), &c).unwrap();
        assert_eq!(writes(), n);
        s.upsert_rounds(m, &[Round { title: "new".into(), ..blank }], &c).unwrap();
        let r = s.round(&rounds[0].slug).unwrap().unwrap();
        assert_eq!((r.volume, r.condition_id.as_str(), r.title.as_str(), r.pay()), (10.0, rounds[0].condition_id.as_str(), "new", Some((1.0, 0.0))));
        // 成交额变了: 只更新这一项, 统计结果、汇总都留着
        s.upsert_rounds(m, &[Round { volume: 25.0, ..rounds[0].clone() }], &c).unwrap();
        let r = s.round(&rounds[0].slug).unwrap().unwrap();
        assert!(r.fetched && r.volume == 25.0 && complete("2026-12-07"));
        // 费率更正了: 重新统计
        s.upsert_rounds(m, &[Round { fee_rate: 0.07, ..rounds[0].clone() }], &c).unwrap();
        let r = s.round(&rounds[0].slug).unwrap().unwrap();
        assert!(!r.fetched && r.fee_rate == 0.07 && !complete("2026-12-07"));
        // 开盘时间更正到前一天: 开盘时间、日期一起改, 两天都要重新汇总
        two_rounds(&s, &c);
        s.mark_listed(m, "2026-12-06", 1, true).unwrap();
        let moved = Round { start_ts: rounds[0].start_ts - 3600, ..rounds[0].clone() };
        s.upsert_rounds(m, &[moved], &c).unwrap();
        let r = s.round(&rounds[0].slug).unwrap().unwrap();
        assert_eq!((r.day.as_str(), r.start_ts, r.fetched), ("2026-12-06", rounds[0].start_ts - 3600, false));
        assert!(!complete("2026-12-06") && !complete("2026-12-07"));
    }

    fn fill(tx: &str, w: &str, taker: bool, buy: bool, outcome: u8, size: f64, price: f64) -> crate::api::Fill {
        crate::api::Fill { condition_id: "0xc".into(), slug: "s".into(), wallet: w.into(), buy, outcome, size, price, ts: 1_796_573_710, tx: tx.into(), taker, name: String::new() }
    }

    /// 老版本存的轮次补查: 对得上的记下来, 对不上的标出来等着重新拉, 坏了的删掉重来
    #[test]
    fn old_rounds_are_audited_from_their_tapes() {
        let c = clock();
        let s = Store::memory(&c).unwrap();
        let m = "btc-updown-5m";
        let ts = 1_796_573_700;
        let (wa, wb) = (format!("0x{}", "a".repeat(40)), format!("0x{}", "b".repeat(40)));
        let good = [fill("t", &wa, true, true, 0, 10.0, 0.6), fill("t", &wb, false, false, 0, 10.0, 0.6)];
        let half = [good[0].clone()];
        let tapes: Vec<Vec<u8>> = vec![
            crate::tape::encode(&good.iter().collect::<Vec<_>>(), ts),
            crate::tape::encode(&half.iter().collect::<Vec<_>>(), ts + 300),
            crate::tape::encode(&good.iter().collect::<Vec<_>>(), ts + 600)[..5].to_vec(),
        ];
        let rounds: Vec<Round> = (0..3).map(|i| round(ts + i * 300, Some((1.0, 0.0)))).collect();
        s.upsert_rounds(m, &rounds, &c).unwrap();
        for (r, t) in rounds.iter().zip(&tapes) {
            s.save_round(&r.slug, (1.0, 0.0), &[pos(&r.slug, "0xa", 10.0, 6.0)], 2, &HashMap::new(), t).unwrap();
        }
        let day = c.day_of(ts);
        s.mark_listed(m, &day, ts, true).unwrap();
        // 老版本没有这几列的内容
        s.conn.execute("UPDATE rounds SET flaw = NULL, checked_at = 0, taker_sh = NULL", []).unwrap();
        assert_eq!(s.flawed_due(ts + 3600, 10).unwrap().len(), 0);
        let (mut at, mut n, mut bad) = (0, 0, 0);
        loop {
            let (last, n1, b1) = s.audit_old(at, 2).unwrap();
            (at, n, bad) = (last, n + n1, bad + b1);
            if last == 0 {
                break;
            }
        }
        assert_eq!((n, bad), (3, 2));
        let sh: Option<f64> = s.conn.query_row("SELECT taker_sh FROM rounds WHERE slug = ?1", params![rounds[0].slug], |r| r.get(0)).unwrap();
        assert_eq!((sh, s.round(&rounds[0].slug).unwrap().unwrap().flaw.as_str()), (Some(10.0), ""));
        // 对不上的马上等着重新查; 坏了的逐笔成交删了, 这一天重新打开
        let due = s.flawed_due(ts + 30 * 86_400, 10).unwrap();
        assert_eq!(due.iter().map(|r| r.slug.as_str()).collect::<Vec<_>>(), [rounds[1].slug.as_str()]);
        assert!(due[0].flaw.contains("缺挂单方"));
        assert!(s.tape(&rounds[2].slug).unwrap().is_none() && !s.day_status(m, &day, 0).unwrap().complete);
        // 查过的不再查
        assert_eq!(s.audit_old(0, 10).unwrap(), (0, 0, 0));
    }

    /// 没对上的轮次: 刚查出来的马上查, 之后间隔越来越长, 3 天还没对上就不再查(以前的轮次从最近一次统计算起); 补抓的只补一次
    #[test]
    fn rechecks_are_spaced_out() {
        let c = clock();
        let s = Store::memory(&c).unwrap();
        let (m, ts) = ("btc-updown-5m", 1_796_573_700);
        let r = round(ts, Some((1.0, 0.0)));
        s.upsert_rounds(m, std::slice::from_ref(&r), &c).unwrap();
        let bad = Audit { taker_sh: 5.0, flaw: "x".into() };
        let basis = s.round(&r.slug).unwrap().unwrap().basis();
        s.save_rounds(&[RoundSave { slug: &r.slug, pay: (1.0, 0.0), basis, pos: Vec::new(), fills: 0, tape: vec![1], audit: bad.clone() }], &HashMap::new()).unwrap();
        let due = |now: i64| s.flawed_due(now, 10).unwrap().len();
        assert_eq!(due(ts + 100 * 86_400), 1);
        let set = |at: i64| s.conn.execute("UPDATE rounds SET checked_at = ?1", params![at]).unwrap();
        s.mark_checked(&[(&r.slug, Some(&bad))]).unwrap();
        let end = r.end_ts;
        s.conn.execute("UPDATE rounds SET fetched_at = end_ts", []).unwrap();
        set(end + 900);
        assert_eq!((due(end + 1799), due(end + 1800)), (0, 1));
        set(end + 86_400);
        assert_eq!((due(end + 2 * 86_400 - 1), due(end + 2 * 86_400)), (0, 1));
        set(end + 3 * 86_400);
        assert_eq!(due(end + 100 * 86_400), 0);
        // 收盘 10 天以后才统计的
        let late = end + 10 * 86_400;
        s.conn.execute("UPDATE rounds SET fetched_at = ?1, checked_at = ?1 + 5", params![late]).unwrap();
        assert_eq!((due(late + 604), due(late + 605)), (0, 1));
        set(late + 86_400);
        assert_eq!((due(late + 2 * 86_400 - 1), due(late + 2 * 86_400)), (0, 1));
        set(late + 3 * 86_400);
        assert_eq!(due(late + 100 * 86_400), 0);
        // 对上了: 不再查; 补抓按 fetched_at、checked_at 里晚的那个算
        s.mark_checked(&[(&r.slug, Some(&Audit { taker_sh: 10.0, flaw: String::new() }))]).unwrap();
        s.conn.execute("UPDATE rounds SET fetched_at = ?1, checked_at = 0", params![end + 40]).unwrap();
        let day = c.day_of(ts);
        let refetch = |now: i64| s.refetch_due(m, &day, now).unwrap().len();
        assert_eq!((refetch(end + REFETCH_AFTER - 1), refetch(end + REFETCH_AFTER)), (0, 1));
        // 成交额对上了就不用补抓: 收盘 10 分钟以后列的才算
        let listed = [Round { volume: 10.0, ..r.clone() }];
        assert_eq!(s.confirm_by_volume(&listed, end + CONFIRM_AFTER - 1).unwrap(), 0);
        assert_eq!(s.confirm_by_volume(&[Round { volume: 10.5, ..r.clone() }], end + CONFIRM_AFTER).unwrap(), 0);
        assert_eq!(s.confirm_by_volume(&listed, end + CONFIRM_AFTER).unwrap(), 1);
        assert_eq!((refetch(end + REFETCH_AFTER), refetch(end + 10 * REFETCH_AFTER)), (0, 0));
        assert_eq!(s.confirm_by_volume(&listed, end + CONFIRM_AFTER + 60).unwrap(), 0);
        // 统计过很久了, 重列时发现平台记的成交多了: 间隔从现在算起
        s.upsert_rounds(m, &[Round { volume: 25.0, ..r.clone() }], &c).unwrap();
        let now = Clock::now();
        assert_eq!(due(now), 1);
        s.mark_checked(&[(&r.slug, None)]).unwrap();
        assert_eq!((due(now + 590), due(now + 610)), (0, 1));
    }

    /// 安排同步用的几条查询: 只看收盘时间, 不管哪一天开盘; 都走小索引, 不扫整张表
    #[test]
    fn plan_queries() {
        let c = clock();
        let path = std::env::temp_dir().join(format!("poly_store_plan_{}.sqlite3", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let s = Store::open(&path, &c).unwrap();
        let (fx, btc, t) = ("eurusd-updown-1d", "btc-updown-5m", 1_796_573_700);
        // 外汇那轮三天前开盘、刚收盘; BTC 一轮收盘了没结算, 一轮结算了没统计, 一轮还开着
        let long = Round { slug: "eurusd-up-or-down-on-december-7-2026".into(), start_ts: t - 3 * 86_400, end_ts: t, ..round(t, None) };
        s.upsert_rounds(fx, std::slice::from_ref(&long), &c).unwrap();
        s.upsert_rounds(btc, &[round(t - 600, None), round(t - 900, Some((1.0, 0.0))), round(t + 300, None)], &c).unwrap();
        let open: Vec<_> = s.unsettled(t - 86_400, t + 10).unwrap().into_iter().map(|x| (x.1, x.2, x.3)).collect();
        assert_eq!(open, [(fx.to_string(), c.day_of(t - 3 * 86_400), t), (btc.to_string(), c.day_of(t), t - 300)]);
        assert_eq!(s.next_close(t + 10).unwrap(), Some(t + 600));
        assert_eq!(s.next_close(t + 600).unwrap(), None);
        let todo = |ms: &[&str], after: i64| s.unfetched(ms, after, 10).unwrap().into_iter().map(|r| r.start_ts).collect::<Vec<_>>();
        assert_eq!(todo(&[btc, fx], t - 86_400), [t - 900]);
        assert!(todo(&[fx], t - 86_400).is_empty() && todo(&[btc], t - 600).is_empty());
        // 收盘 40 秒就统计了: 15 分钟后该补抓一次
        let slug = &round(t - 900, None).slug;
        s.save_round(slug, (1.0, 0.0), &[], 0, &HashMap::new(), &[1]).unwrap();
        s.conn.execute("UPDATE rounds SET fetched_at = end_ts + 40, checked_at = 0 WHERE slug = ?1", params![slug]).unwrap();
        let end = t - 600;
        let due = |now: i64| s.refetch_due_since(&[btc], t - 86_400, now, 10).unwrap().len();
        assert_eq!((due(end + REFETCH_AFTER - 1), due(end + REFETCH_AFTER)), (0, 1));
        // 做完了的日子里又列出来新的一轮: 接着做
        let day = c.day_of(t);
        s.mark_listed(btc, &day, t, true).unwrap();
        s.upsert_rounds(btc, &[round(t + 300, None)], &c).unwrap();
        assert_eq!(s.day_mark(btc, &day).unwrap(), (t, true));
        s.upsert_rounds(btc, &[round(t + 600, None)], &c).unwrap();
        assert_eq!(s.day_mark(btc, &day).unwrap(), (t, false));
        s.set_listed(btc, &[day.clone(), "2026-12-01".into()], t + 5).unwrap();
        assert_eq!((s.day_mark(btc, &day).unwrap(), s.day_mark(btc, "2026-12-01").unwrap(), s.day_mark(btc, "2026-12-02").unwrap()), ((t + 5, false), (t + 5, false), (0, false)));
        // 轮次都统计了、还没确认做完的日子
        assert!(s.nearly_done("2026-12-01", "2026-12-31").unwrap().is_empty());
        s.conn.execute("DELETE FROM rounds WHERE fetched = 0", []).unwrap();
        assert_eq!(s.nearly_done("2026-12-01", "2026-12-31").unwrap(), [(btc.to_string(), day.clone())]);
        assert!(s.nearly_done("2026-12-01", &day).unwrap().is_empty());
        // 查询计划里用的是小索引
        let plan = |sql: &str| -> String {
            let mut st = s.conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let n = st.parameter_count();
            let it = st.query_map(rusqlite::params_from_iter(vec!["1"; n]), |r| r.get::<_, String>(3)).unwrap();
            it.collect::<Result<Vec<_>>>().unwrap().join("; ")
        };
        assert!(plan("SELECT slug FROM rounds WHERE pay_up IS NULL AND end_ts > ?1 AND end_ts <= ?2 ORDER BY end_ts DESC").contains("rounds_open"));
        assert!(plan("SELECT slug FROM rounds WHERE fetched = 0 AND pay_up IS NOT NULL AND condition_id != '' AND end_ts > ?1 ORDER BY end_ts DESC").contains("rounds_todo"));
        let sql = format!("SELECT slug FROM rounds WHERE {} AND COALESCE(flaw, '') = '' AND end_ts > ?1 AND end_ts <= ?2 ORDER BY end_ts DESC", unsure());
        assert!(plan(&sql).contains("rounds_unsure"), "{}", plan(&sql));
        assert!(plan("SELECT market FROM days d WHERE d.complete = 0 AND d.day >= ?1 AND d.day < ?2").contains("days_open"));
        drop(s);
        let _ = std::fs::remove_file(&path);
    }

    /// 数据版本号: 盈亏变了才变, 只是列了轮次、更新成交额、核对了一遍不变
    #[test]
    fn revision_changes_only_with_the_numbers() {
        let c = clock();
        let s = Store::memory(&c).unwrap();
        let m = "btc-updown-5m";
        let rounds = two_rounds(&s, &c);
        let (d1, d2) = ("2026-12-01", "2026-12-31");
        let rev = || (s.rev(Some(m), d1, d2).unwrap(), s.rev(None, d1, d2).unwrap());
        let r0 = rev();
        assert_eq!(s.rev(Some("eth-updown-5m"), d1, d2).unwrap(), "0.0");
        s.mark_listed(m, "2026-12-07", 5, true).unwrap();
        s.upsert_rounds(m, &[Round { volume: 11.0, ..rounds[0].clone() }, round(rounds[0].start_ts + 600, None)], &c).unwrap();
        s.mark_checked(&[(&rounds[0].slug, None)]).unwrap();
        assert_eq!(rev(), r0);
        s.save_round(&rounds[0].slug, (1.0, 0.0), &[pos(&rounds[0].slug, "0xa", 11.0, 6.0)], 1, &HashMap::new(), &[1]).unwrap();
        let r1 = rev();
        assert!(r1.0 != r0.0 && r1.1 != r0.1);
        // 费率更正: 要重新统计, 这一天的数变了
        s.upsert_rounds(m, &[Round { fee_rate: 0.07, ..rounds[0].clone() }], &c).unwrap();
        let r2 = rev();
        assert!(r2.0 != r1.0);
        // 没写费率的不算变, 留着原来的
        s.upsert_rounds(m, &[Round { fee_rate: -1.0, volume: 12.0, ..rounds[0].clone() }], &c).unwrap();
        assert_eq!((rev(), s.round(&rounds[0].slug).unwrap().unwrap().fee_rate), (r2, 0.07));
    }

    /// 看板在读的时候列轮次也能写; 有人在写时排队等, 不会马上报"锁住了"
    #[test]
    fn upsert_waits_for_another_writer() {
        let c = clock();
        let db = TmpDb::new("lock");
        let (a, b) = (Store::open(&db.0, &c).unwrap(), Store::open(&db.0, &c).unwrap());
        let ts = 1_796_573_700;
        b.conn.execute_batch("BEGIN IMMEDIATE; INSERT INTO names (wallet, name) VALUES ('0xa', 'x')").unwrap();
        std::thread::scope(|scope| {
            let h = scope.spawn(move || a.upsert_rounds("btc-updown-5m", &[round(ts, None)], &clock()));
            std::thread::sleep(std::time::Duration::from_millis(150));
            b.conn.execute_batch("COMMIT").unwrap();
            h.join().unwrap().unwrap();
        });
        assert_eq!(b.rounds_of("btc-updown-5m", "2026-12-07").unwrap().len(), 1);
    }

    /// 写回 WAL: 有人在读时不能占着写锁干等, 不到一秒就放弃; 读完了下次就能截短
    #[test]
    fn checkpoint_gives_up_quickly_when_someone_reads() {
        let c = clock();
        let db = TmpDb::new("ckpt");
        let (a, b) = (Store::open(&db.0, &c).unwrap(), Store::open(&db.0, &c).unwrap());
        two_rounds(&a, &c);
        b.conn.execute_batch("BEGIN; SELECT COUNT(*) FROM rounds;").unwrap();
        a.upsert_rounds("btc-updown-5m", &[round(1_796_573_700 + 600, None)], &c).unwrap();
        let t = std::time::Instant::now();
        let busy = a.checkpoint().map(|r| r.0).unwrap_or(1);
        assert_eq!(busy, 1);
        assert!(t.elapsed().as_secs_f64() < 2.0, "{:?}", t.elapsed());
        b.conn.execute_batch("COMMIT").unwrap();
        assert_eq!(a.checkpoint().unwrap().0, 0);
        assert_eq!(std::fs::metadata(format!("{}-wal", db.0.display())).unwrap().len(), 0);
    }

    #[test]
    fn prune_before_cleans_empty_listed_days() {
        let c = clock();
        let s = Store::memory(&c).unwrap();
        s.mark_listed("btc-updown-5m", "2026-01-01", 100, true).unwrap();
        s.mark_listed("btc-updown-5m", "2026-01-05", 200, true).unwrap();
        let keep = vec!["2026-01-05".to_string()];
        let n = s.prune_before("2026-01-03", i64::MAX, &keep, &|| false).unwrap();
        assert_eq!(n, 1);
        assert_eq!(s.listed_days_by_market("2026-01-01", "2026-01-06").unwrap().get("btc-updown-5m").copied(), Some(1));
    }

    /// 清理老数据: 超过一批的一天也删干净(每张表都不留), 正在看的日子和新的日子不动; 中途停下来, 剩下的不会被当成统计完的一天
    #[test]
    fn prune_removes_old_days_in_small_batches() {
        let c = clock();
        let s = Store::memory(&c).unwrap();
        let m = "btc-updown-5m";
        let fill_day = |ts: i64, n: i64| {
            let rounds: Vec<Round> = (0..n).map(|i| round(ts + i * 300, Some((1.0, 0.0)))).collect();
            s.upsert_rounds(m, &rounds, &c).unwrap();
            for r in &rounds {
                s.save_round(&r.slug, (1.0, 0.0), &[pos(&r.slug, "0xa", 10.0, 6.0)], 1, &HashMap::new(), &[1]).unwrap();
            }
            let day = c.day_of(ts);
            s.mark_listed(m, &day, ts, true).unwrap();
            s.build_rollup(m, &day).unwrap();
            day
        };
        let day0 = 1_796_572_800; // 2026-12-07 00:00 北京
        let (d1, d2, d3) = (fill_day(day0, 40), fill_day(day0 + 86_400, 20), fill_day(day0 + 2 * 86_400, 3));
        assert_eq!((d1.as_str(), d3.as_str()), ("2026-12-07", "2026-12-09"));
        // 删了一批就停
        let calls = std::cell::Cell::new(0);
        let stop = || {
            calls.set(calls.get() + 1);
            calls.get() > 1
        };
        assert_eq!(s.prune_before(&d3, i64::MAX, std::slice::from_ref(&d2), &stop).unwrap(), 0);
        assert_eq!(s.rounds_of(m, &d1).unwrap().len(), 40 - PRUNE_BATCH as usize);
        assert!(!s.day_status(m, &d1, 0).unwrap().complete && s.rollups_missing(9).unwrap().is_empty());
        // 接着删完; 正在看的 d2 留着
        assert_eq!(s.prune_before(&d3, i64::MAX, std::slice::from_ref(&d2), &|| false).unwrap(), 1);
        let count = |t: &str| s.conn.query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(["rounds", "pos", "tapes", "days", "rollups", "wday"].map(count), [23, 23, 23, 2, 2, 2]);
        assert_eq!(s.board(m, &d1, &d1).unwrap().len(), 0);
        assert_eq!(s.board(m, &d2, &d3).unwrap()[0].rounds, 23);
        assert!(s.spare_bytes().unwrap() > 0);
        // d2 最后一轮收盘以后才能删这一天: 早一秒都不行
        let end = day0 + 86_400 + 20 * 300;
        assert_eq!(s.prune_before(&d3, end - 1, &[], &|| false).unwrap(), 0);
        assert_eq!(s.prune_before(&d3, end, &[], &|| false).unwrap(), 1);
        assert_eq!(s.board(m, &d2, &d3).unwrap()[0].rounds, 3);
    }

    /// 写满了: 这一批整个不算, 原来的数据不坏; 腾出地方以后接着能写, 不用重启
    #[test]
    fn full_disk_fails_cleanly_and_recovers() {
        let c = clock();
        let s = Store::memory(&c).unwrap();
        let rounds = two_rounds(&s, &c);
        let before = s.board("btc-updown-5m", "2026-12-07", "2026-12-07").unwrap();
        let pages: i64 = s.conn.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap();
        s.conn.query_row(&format!("PRAGMA max_page_count = {}", pages + 2), [], |r| r.get::<_, i64>(0)).unwrap();
        let next = round(rounds[0].start_ts + 300, Some((1.0, 0.0)));
        s.upsert_rounds("btc-updown-5m", std::slice::from_ref(&next), &c).unwrap();
        let big: Vec<Pos> = (0..3000).map(|i| pos(&next.slug, &format!("0x{i:040x}"), 1.0, 0.5)).collect();
        let save = || s.save_round(&next.slug, (1.0, 0.0), &big, 3000, &HashMap::new(), &[7; 5000]);
        let err = save().unwrap_err();
        assert!(is_full(&err), "{err}");
        assert!(s.conn.is_autocommit());
        assert_eq!(format!("{before:?}"), format!("{:?}", s.board("btc-updown-5m", "2026-12-07", "2026-12-07").unwrap()));
        s.conn.query_row("PRAGMA max_page_count = 1000000", [], |r| r.get::<_, i64>(0)).unwrap();
        save().unwrap();
        assert_eq!(s.round_positions(&next.slug).unwrap().len(), 3000);
        assert_eq!(s.conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0)).unwrap(), "ok");
    }

    #[test]
    fn rebuild_phases_batches_safely() {
        let c = clock();
        let s = Store::memory(&c).unwrap();
        let w = "0x00000000000000000000000000000000000000aa";
        // 插入 205 轮(> 200 批大小), 验证分批重算跨批完整更新
        let mut rounds = Vec::new();
        for i in 0..205i64 {
            rounds.push(round(1796600100 + i * 300, Some((1.0, 0.0))));
        }
        s.upsert_rounds("btc-updown-5m", &rounds, &c).unwrap();
        for r in &rounds {
            let f_pre = crate::api::Fill {
                condition_id: r.condition_id.clone(),
                slug: r.slug.clone(),
                wallet: w.into(),
                buy: true,
                outcome: 0,
                size: 10.0,
                price: 0.5,
                ts: r.start_ts - 10,
                tx: "t1".into(),
                taker: false,
                name: String::new(),
            };
            let f_late = crate::api::Fill {
                ts: r.end_ts - 5,
                tx: "t2".into(),
                size: 4.0,
                price: 0.75,
                ..f_pre.clone()
            };
            let tape = crate::tape::encode(&[&f_pre, &f_late], r.start_ts);
            let mut p = pos(&r.slug, w, 14.0, 8.0);
            p.buy_pre = 0.0;
            p.buy_late = 0.0;
            s.save_round(&r.slug, (1.0, 0.0), &[p], 2, &HashMap::new(), &tape).unwrap();
        }
        s.conn.execute("DELETE FROM meta WHERE key = 'phases'", []).unwrap();
        s.migrate_phases().unwrap();
        assert_eq!(s.meta("phases").unwrap().as_deref(), Some("1"));
        let first_slug = &rounds[0].slug;
        let last_slug = &rounds[204].slug;
        for slug in [first_slug, last_slug] {
            let (pre, late): (f64, f64) = s
                .conn
                .query_row("SELECT buy_pre, buy_late FROM pos WHERE slug = ?1 AND wallet = ?2", params![slug, w], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            assert!((pre - 5.0).abs() < 1e-6, "slug={slug} pre={pre}");
            assert!((late - 3.0).abs() < 1e-6, "slug={slug} late={late}");
        }
    }

    /// 一轮的成交(两条一笔撮合): 开盘前 a 吃 b 的挂单买 10 份 @0.5, 开盘后 b 吃 a 的挂单买 4 份 @0.25
    fn fills_of(r: &Round, a: &str, b: &str) -> Vec<crate::api::Fill> {
        let f = |wallet: &str, buy: bool, taker: bool, size: f64, price: f64, dt: i64, tx: &str| crate::api::Fill {
            condition_id: r.condition_id.clone(),
            slug: r.slug.clone(),
            wallet: wallet.into(),
            buy,
            outcome: 0,
            size,
            price,
            ts: r.start_ts + dt,
            tx: tx.into(),
            taker,
            name: String::new(),
        };
        vec![f(a, true, true, 10.0, 0.5, -60, "0x01"), f(b, false, false, 10.0, 0.5, -60, "0x01"), f(b, true, true, 4.0, 0.25, 30, "0x02"), f(a, false, false, 4.0, 0.25, 30, "0x02")]
    }

    /// 补算盘前成交额时逐笔成交解不出来: 这个版本写的(数据坏了)删掉、这一天标成没统计完, 后台同步会重新拉这一轮;
    /// 重新拉下来以后盘前成交额对上。更新的版本写的(这个版本不认识)不动
    #[test]
    fn broken_tape_refetched() {
        let c = clock();
        let s = Store::memory(&c).unwrap();
        let (a, b) = ("0x00000000000000000000000000000000000000aa", "0x00000000000000000000000000000000000000bb");
        let ts = 1796613300;
        let rounds = [round(ts, Some((1.0, 0.0))), round(ts + 300, Some((0.0, 1.0)))];
        let day = c.day_of(ts);
        let now = ts + 3 * 86_400;
        let save = |r: &Round| {
            let fills = fills_of(r, a, b);
            let mut infos = HashMap::new();
            infos.insert(r.condition_id.clone(), crate::pnl::RoundInfo { slug: r.slug.clone(), fee_rate: r.fee_rate, fee_exp: r.fee_exp, start_ts: r.start_ts, end_ts: r.end_ts });
            let pos = crate::pnl::aggregate(&fills, &infos);
            let refs: Vec<&crate::api::Fill> = fills.iter().collect();
            s.save_round(&r.slug, r.pay.unwrap(), &pos, fills.len(), &HashMap::new(), &crate::tape::encode(&refs, r.start_ts)).unwrap();
        };
        let pending = || -> Vec<String> { s.pending("btc-updown-5m", &day).unwrap().into_iter().map(|r| r.slug).collect() };
        s.upsert_rounds("btc-updown-5m", &rounds, &c).unwrap();
        for r in &rounds {
            save(r);
        }
        s.mark_listed("btc-updown-5m", &day, ts, true).unwrap();
        assert!(s.day_status("btc-updown-5m", &day, now).unwrap().complete);
        assert!(pending().is_empty());
        // 第一轮的逐笔成交坏了(版本号对, 后面是乱的); 第二轮是更新的版本写的
        s.conn.execute("UPDATE tapes SET data = ?2 WHERE slug = ?1", params![rounds[0].slug, vec![1u8, 0xff, 0xff, 0xff]]).unwrap();
        s.conn.execute("UPDATE tapes SET data = ?2 WHERE slug = ?1", params![rounds[1].slug, vec![99u8, 0, 0]]).unwrap();
        s.conn.execute("UPDATE pos SET taker_pre = 0, maker_pre = 0", []).unwrap();
        s.conn.execute("INSERT INTO pre_todo (slug) SELECT slug FROM rounds", []).unwrap();
        assert_eq!(s.backfill_pre_volume(10).unwrap(), (2, 0));
        assert!(s.tape(&rounds[0].slug).unwrap().is_none());
        assert_eq!(s.tape(&rounds[1].slug).unwrap(), Some(vec![99u8, 0, 0]));
        // 这一天又要统计, 坏的那一轮在待拉的里面(它的盈亏还在, 排行榜照样算它)
        assert!(!s.day_status("btc-updown-5m", &day, now).unwrap().complete);
        assert_eq!(pending(), vec![rounds[0].slug.clone()]);
        assert_eq!(s.wallet_rounds(b, &day, &day).unwrap().len(), 2);
        // 后台重新拉下来存好: 不再待拉, 盘前成交额对上
        save(&rounds[0]);
        assert!(pending().is_empty());
        let w = s.wallet_rounds(b, &day, &day).unwrap();
        let (_, p, _) = w.iter().find(|(r, _, _)| r.slug == rounds[0].slug).unwrap();
        assert_eq!((p.taker_pre, p.maker_pre), (0.0, 5.0));
        assert!(crate::tape::decode(&s.tape(&rounds[0].slug).unwrap().unwrap(), ts).is_some());
    }

    /// 几个程序同时打开一份还没有的缓存(看板和命令行一起第一次跑): 都打得开, 不会有谁报"锁住了"
    #[test]
    fn a_new_cache_can_be_opened_by_many_at_once() {
        for i in 0..25 {
            let db = TmpDb::new(&format!("many{i}"));
            let all = std::sync::Barrier::new(12);
            let errs: Vec<String> = std::thread::scope(|s| {
                let open = || {
                    all.wait();
                    Store::open(&db.0, &clock()).err().map(|e| e.to_string())
                };
                let each: Vec<_> = (0..12).map(|_| s.spawn(open)).collect();
                each.into_iter().filter_map(|h| h.join().unwrap()).collect()
            });
            assert!(errs.is_empty(), "第 {i} 次: {errs:?}");
        }
    }

    /// 磁盘写满了、老缓存升级不了: 只读打开, 缺的列、表都有默认值, 以前的数照样看得到, 写不进去; 之后照常升级
    #[test]
    fn full_disk_opens_an_old_cache_read_only() {
        let c = clock();
        let db = TmpDb::new("look_only");
        let r = round(1796613300, Some((1.0, 0.0)));
        let day = c.day_of(r.start_ts);
        let (a, b) = ("0x00000000000000000000000000000000000000aa", "0x00000000000000000000000000000000000000bb");
        let board = |s: &Store| format!("{:?}", s.board("btc-updown-5m", &day, &day).unwrap());
        let before = {
            let s = Store::open(&db.0, &c).unwrap();
            s.upsert_rounds("btc-updown-5m", std::slice::from_ref(&r), &c).unwrap();
            let fills = fills_of(&r, a, b);
            let mut infos = HashMap::new();
            infos.insert(r.condition_id.clone(), crate::pnl::RoundInfo { slug: r.slug.clone(), fee_rate: r.fee_rate, fee_exp: r.fee_exp, start_ts: r.start_ts, end_ts: r.end_ts });
            s.save_round(&r.slug, (1.0, 0.0), &crate::pnl::aggregate(&fills, &infos), fills.len(), &HashMap::new(), &[]).unwrap();
            s.mark_listed("btc-updown-5m", &day, r.end_ts, false).unwrap();
            let before = board(&s);
            // 变回老版本的样子: 没有成交核对、数据版本号的列, 也没有钱包类型这张表
            let indexes: Vec<String> = {
                let mut st = s.conn.prepare("SELECT name FROM sqlite_schema WHERE type = 'index' AND tbl_name IN ('rounds', 'days') AND sql IS NOT NULL").unwrap();
                let it = st.query_map([], |r| r.get(0)).unwrap();
                it.collect::<Result<_>>().unwrap()
            };
            for i in indexes {
                s.conn.execute_batch(&format!("DROP INDEX {i}")).unwrap();
            }
            s.conn
                .execute_batch(
                    "ALTER TABLE rounds DROP COLUMN flaw; ALTER TABLE rounds DROP COLUMN checked_at; ALTER TABLE rounds DROP COLUMN taker_sh;
                     ALTER TABLE days DROP COLUMN rev; DROP TABLE wallet_kinds; DELETE FROM meta WHERE key IN ('audit', 'plan');",
                )
                .unwrap();
            before
        };
        let s = Store::open_look_only(&db.0, &c).unwrap();
        assert!(s.look_only() && board(&s) == before && before.contains(a) && before.contains(b));
        let x = s.round(&r.slug).unwrap().unwrap();
        assert!(x.fetched && x.flaw.is_empty(), "{x:?}");
        assert!(s.wallet_kinds().unwrap().get(a).is_none() && s.flawed_due(r.end_ts, 10).unwrap().is_empty());
        assert!(s.upsert_rounds("btc-updown-5m", &[round(1796613600, None)], &c).is_err());
        // 时区不一样的改不了, 说清楚
        assert!(Store::open_look_only(&db.0, &Clock::new("UTC").unwrap()).err().unwrap().to_string().contains("--tz"));
        drop(s);
        // 有地方了: 照常升级, 数不变
        let s = Store::open(&db.0, &c).unwrap();
        assert!(!s.look_only() && board(&s) == before);
        s.upsert_rounds("btc-updown-5m", &[round(1796613600, None)], &c).unwrap();
    }

    /// 老版本的缓存(没有盘前成交额两列): 打开时只加列、记下要补算的轮次; 后台分批从存下来的逐笔成交补算,
    /// pos 补上, 汇总好的 wday 按 pos 重算(不用重建); 补算两次不会算重, 重新统计过的轮次不再补算
    #[test]
    fn pre_volume_upgrade() {
        let c = clock();
        let dir = std::env::temp_dir().join(format!("poly-pre-volume-{}-{}", std::process::id(), Clock::now()));
        let path = dir.join("cache.db");
        let (a, b) = ("0x00000000000000000000000000000000000000aa", "0x00000000000000000000000000000000000000bb");
        let ts = 1796613300;
        let rounds = [round(ts, Some((1.0, 0.0))), round(ts + 300, Some((0.0, 1.0)))];
        let day = c.day_of(ts);
        let board_of = |s: &Store| format!("{:?}", s.board("btc-updown-5m", &day, &day).unwrap());
        let pre_of_board = |s: &Store| -> Vec<(String, f64, f64)> {
            let mut v: Vec<_> = s.board("btc-updown-5m", &day, &day).unwrap().into_iter().map(|x| (x.wallet, x.taker_pre, x.maker_pre)).collect();
            v.sort_by(|x, y| x.0.cmp(&y.0));
            v
        };
        let save = |s: &Store, r: &Round| {
            let fills = fills_of(r, a, b);
            let mut infos = HashMap::new();
            infos.insert(r.condition_id.clone(), crate::pnl::RoundInfo { slug: r.slug.clone(), fee_rate: r.fee_rate, fee_exp: r.fee_exp, start_ts: r.start_ts, end_ts: r.end_ts });
            let pos = crate::pnl::aggregate(&fills, &infos);
            let refs: Vec<&crate::api::Fill> = fills.iter().collect();
            s.save_round(&r.slug, r.pay.unwrap(), &pos, fills.len(), &HashMap::new(), &crate::tape::encode(&refs, r.start_ts)).unwrap();
        };
        let before = {
            let s = Store::open(&path, &c).unwrap();
            s.upsert_rounds("btc-updown-5m", &rounds, &c).unwrap();
            for r in &rounds {
                save(&s, r);
            }
            s.mark_listed("btc-updown-5m", &day, ts, true).unwrap();
            assert_eq!(s.build_rollup("btc-updown-5m", &day).unwrap(), 2);
            // 新缓存没有要补算的
            assert_eq!(s.backfill_pre_volume(10).unwrap(), (0, 0));
            // 每一轮: 成交额 = 吃单那一边 5 + 1, 其中开盘前 5; a 赚 b 亏(Up 赢的那一轮)
            let st = s.round_stats("btc-updown-5m", &day).unwrap();
            let x = &st[&rounds[0].slug];
            assert_eq!((x.taker, x.taker_pre, x.best.0.as_str(), x.worst.0.as_str()), (6.0, 5.0, a, b));
            assert_eq!(pre_of_board(&s), vec![(a.to_string(), 10.0, 0.0), (b.to_string(), 0.0, 10.0)]);
            let before = board_of(&s);
            // 变回老版本的样子: 没有这两列, 也没升级过
            s.conn
                .execute_batch(
                    "ALTER TABLE pos DROP COLUMN taker_pre; ALTER TABLE pos DROP COLUMN maker_pre;
                     ALTER TABLE wday DROP COLUMN taker_pre; ALTER TABLE wday DROP COLUMN maker_pre;
                     DROP TABLE pre_todo; DELETE FROM meta WHERE key = 'pre_volume';",
                )
                .unwrap();
            before
        };
        let s = Store::open(&path, &c).unwrap();
        assert!(s.meta("pre_volume").unwrap().is_some());
        // 打开时只加了列: 还没补算, 汇总照样能用
        assert!(s.rollups_missing(10).unwrap().is_empty());
        assert_eq!(pre_of_board(&s), vec![(a.to_string(), 0.0, 0.0), (b.to_string(), 0.0, 0.0)]);
        // 后台一批一轮地补
        assert_eq!(s.backfill_pre_volume(1).unwrap(), (1, 1));
        assert_eq!(pre_of_board(&s), vec![(a.to_string(), 5.0, 0.0), (b.to_string(), 0.0, 5.0)]);
        assert_eq!(s.backfill_pre_volume(10).unwrap(), (1, 0));
        assert_eq!(s.backfill_pre_volume(10).unwrap(), (0, 0));
        assert!(s.rollups_missing(10).unwrap().is_empty());
        assert_eq!(board_of(&s), before);
        let w = s.wallet_rounds(b, &day, &day).unwrap();
        assert_eq!(w.len(), 2);
        assert!(w.iter().all(|(_, p, _)| (p.taker_pre, p.maker_pre) == (0.0, 5.0)));
        // 再排一遍、再补一遍: 是重算不是累加, 不会算重
        s.conn.execute("INSERT INTO pre_todo (slug) SELECT slug FROM rounds", []).unwrap();
        assert_eq!(s.backfill_pre_volume(10).unwrap(), (2, 0));
        assert_eq!(board_of(&s), before);
        // 排着队的轮次被重新统计了: 出队(新算的已经对了)
        s.conn.execute("INSERT INTO pre_todo (slug) VALUES (?1)", params![rounds[0].slug]).unwrap();
        save(&s, &rounds[0]);
        assert_eq!(s.backfill_pre_volume(10).unwrap(), (0, 0));
        // 再打开一次不会再排队
        drop(s);
        let s = Store::open(&path, &c).unwrap();
        assert_eq!(s.backfill_pre_volume(10).unwrap(), (0, 0));
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
