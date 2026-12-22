//! 本地缓存(SQLite): 每一轮的信息、每一轮每个地址的持仓和盈亏、地址的昵称。
//!
//! 只缓存已经结算、成交已经拉完的轮次; 排行榜、地址页都是在这上面按天汇总出来的。

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::api::Round;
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
    fetched_at INTEGER NOT NULL DEFAULT 0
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
CREATE TABLE IF NOT EXISTS days (
    market TEXT NOT NULL, day TEXT NOT NULL, listed_at INTEGER NOT NULL DEFAULT 0, complete INTEGER NOT NULL DEFAULT 0,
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

/// 收盘后多久再补抓一次成交(接口偶尔晚几十秒才把最后几笔收进去)
pub const REFETCH_AFTER: i64 = 600;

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
    pub volume: f64,
    pub fetched: bool,
    pub fills: i64,
    pub traders: i64,
}

impl RoundRow {
    pub fn pay(&self) -> Option<(f64, f64)> {
        Some((self.pay_up?, self.pay_down?))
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
    /// 有成交的日子(逗号隔开)
    pub days: String,
}

impl Agg {
    /// 盘前成交额(和 volume 同一个口径: 挂单 + 吃单)
    pub fn pre_volume(&self) -> f64 {
        self.taker_pre + self.maker_pre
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
    /// 最近一次统计(或补抓)的时间
    pub fetch_at: i64,
    /// 这一天开盘的轮次里最晚的收盘时间(没有轮次是 0)
    pub max_end: i64,
    /// 已统计轮次的总成交笔数(用于同秒补抓刷新指纹)
    pub fills_sum: i64,
    /// 收盘了还没结算的轮次里最早、最晚的收盘时间(没有是 0)
    pub min_open_end: i64,
    pub max_open_end: i64,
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

/// 一轮统计好了要存的东西
pub struct RoundSave<'a> {
    pub slug: &'a str,
    pub pay: (f64, f64),
    pub pos: Vec<Pos>,
    pub fills: usize,
    pub tape: Vec<u8>,
}

pub struct Store {
    pub conn: Connection,
}

const ROUND_COLS: &str = "slug, market, day, start_ts, end_ts, condition_id, title, pay_up, pay_down, closed, fee_rate, fee_exp, volume, fetched, fills, traders";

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

/// 把每天的合计再加起来(钟点数: 每个钟点只属于一天, 各天加起来就是一共几个钟点; 半点时区会多算一点点)
const AGG_SELECT: &str = "SUM(pnl), SUM(volume), SUM(rounds), SUM(wins), SUM(fee), SUM(maker), SUM(taker), MIN(first_ts), MAX(last_ts),
    SUM(buy), SUM(sell), SUM(buy_sh), SUM(buy_pre), SUM(buy_late), SUM(both_rounds), SUM(sold_rounds), SUM(pair_rounds), SUM(pair_low),
    SUM(taker_rounds), SUM(hours), SUM(taker_pre), SUM(maker_pre), GROUP_CONCAT(day)";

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
        days: row.get::<_, Option<String>>(at + 22)?.unwrap_or_default(),
    })
}

impl Store {
    pub fn open(path: &Path, clock: &Clock) -> Result<Store> {
        Self::open_opts(path, clock, true)
    }

    pub fn open_opts(path: &Path, clock: &Clock, allow_tz_rewrite: bool) -> Result<Store> {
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
        conn.busy_timeout(std::time::Duration::from_secs(30))?;
        conn.execute_batch(SCHEMA)?;
        conn.execute_batch(PRAGMAS)?;
        let store = Store { conn };
        store.check_tz(clock, allow_tz_rewrite)?;
        store.migrate()?;
        let _ = store.conn.execute_batch("PRAGMA optimize(0x10002);");
        Ok(store)
    }

    /// 已经用 `open` 打开过一次(建表、升级都做过了): 只连上、设 PRAGMA
    pub fn open_fast(path: &Path) -> Result<Store> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(30))?;
        conn.execute_batch(PRAGMAS)?;
        Ok(Store { conn })
    }

    /// 后台空闲时: 把 WAL 写回主库并截短(有人在读就下次再说)
    pub fn checkpoint(&self) -> Result<(i64, i64, i64)> {
        self.conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
    }

    /// 忙碌期增量回写 WAL(不阻塞读者)
    pub fn checkpoint_passive(&self) -> Result<(i64, i64, i64)> {
        self.conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
    }

    /// 让 SQLite 更新统计信息(选对索引)
    pub fn optimize(&self) -> Result<()> {
        self.conn.execute_batch("PRAGMA optimize")
    }

    /// 在 BEGIN IMMEDIATE 里跑(先拿写锁, 免得读到一半被别的连接改了)
    fn immediate<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        match f() {
            Ok(v) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(v)
            }
            Err(err) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    #[cfg(test)]
    pub fn memory(clock: &Clock) -> Result<Store> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA)?;
        let store = Store { conn };
        store.check_tz(clock, true)?;
        Ok(store)
    }

    fn migrate(&self) -> Result<()> {
        self.migrate_tapes()?;
        self.migrate_phases()?;
        // 老版本没有"盘前成交额"两列(pos、wday): 加上(很快); 统计过、存着逐笔成交的轮次记进 pre_todo,
        // 由后台分批补算(backfill_pre_volume, 一批一个短事务), 缓存再大也不耽误启动
        let n = self.upgrade("pre_volume", || {
            self.add_columns("pos", &["taker_pre", "maker_pre"])?;
            self.add_columns("wday", &["taker_pre", "maker_pre"])?;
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

    /// 表里没有的列加上(都是 REAL NOT NULL DEFAULT 0; 表名、列名只来自代码里写死的)
    fn add_columns(&self, table: &str, cols: &[&str]) -> Result<()> {
        for c in cols {
            let has: i64 = self.conn.query_row("SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2", params![table, c], |r| r.get(0))?;
            if has == 0 {
                self.conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {c} REAL NOT NULL DEFAULT 0"))?;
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
            self.add_columns("pos", &["buy_pre", "buy_late"])?;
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
            }
            let left: i64 = self.conn.query_row("SELECT COUNT(*) FROM pre_todo", [], |r| r.get(0))?;
            Ok((slugs.len(), left as usize))
        })
    }

    /// 换了时区: 每一轮算在哪一天要重新算
    fn check_tz(&self, clock: &Clock, allow_rewrite: bool) -> Result<()> {
        let old: Option<String> =
            self.conn.query_row("SELECT value FROM meta WHERE key = 'tz'", [], |r| r.get(0)).optional()?;
        if old.as_deref() == Some(clock.name.as_str()) {
            return Ok(());
        }
        if let Some(old_tz) = &old {
            if !allow_rewrite {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT),
                    Some(format!(
                        "时区不一致: 缓存按 {old_tz} 统计, 当前指定 {}; 只读/--offline 模式禁止自动改写共享缓存",
                        clock.name
                    )),
                ));
            }
        }
        self.immediate(|| {
            let old = self.meta("tz")?;
            if old.as_deref() == Some(clock.name.as_str()) {
                return Ok(());
            }
            if let Some(old) = &old {
                if !allow_rewrite {
                    return Err(rusqlite::Error::SqliteFailure(
                        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CONSTRAINT),
                        Some(format!(
                            "时区不一致: 缓存按 {old} 统计, 当前指定 {}; 只读/--offline 模式禁止自动改写共享缓存",
                            clock.name
                        )),
                    ));
                }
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

    /// 存(或更新)轮次; 已经拉过成交的不动成交那部分, 但如果仲裁后结算价发生翻转则重置重算
    pub fn upsert_rounds(&self, market: &str, rounds: &[Round], clock: &Clock) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut cur_st = tx.prepare_cached("SELECT fetched, pay_up, pay_down, day FROM rounds WHERE slug = ?1")?;
            let mut del_roll = tx.prepare_cached("DELETE FROM rollups WHERE market = ?1 AND day = ?2")?;
            let mut del_wday = tx.prepare_cached("DELETE FROM wday WHERE market = ?1 AND day = ?2")?;
            let mut reopen_day = tx.prepare_cached("UPDATE days SET complete = 0 WHERE market = ?1 AND day = ?2")?;
            let mut reset_st = tx.prepare_cached("UPDATE rounds SET fetched = 0, pay_up = ?2, pay_down = ?3 WHERE slug = ?1")?;
            let mut st = tx.prepare_cached(
                "INSERT INTO rounds (slug, market, day, start_ts, end_ts, event_id, condition_id, title, pay_up, pay_down, closed, fee_rate, fee_exp, volume, token_up, token_down)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
                 ON CONFLICT (slug) DO UPDATE SET
                    day = excluded.day, end_ts = excluded.end_ts, event_id = excluded.event_id, condition_id = excluded.condition_id, title = excluded.title,
                    pay_up = CASE WHEN rounds.fetched = 1 THEN rounds.pay_up ELSE excluded.pay_up END,
                    pay_down = CASE WHEN rounds.fetched = 1 THEN rounds.pay_down ELSE excluded.pay_down END,
                    closed = excluded.closed, fee_rate = excluded.fee_rate, fee_exp = excluded.fee_exp, volume = excluded.volume,
                    token_up = excluded.token_up, token_down = excluded.token_down",
            )?;
            for r in rounds {
                if let Some((nu, nd)) = r.pay {
                    if let Some((fetched, eu, ed, old_day)) = cur_st
                        .query_row(params![r.slug], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<f64>>(1)?, row.get::<_, Option<f64>>(2)?, row.get::<_, String>(3)?)))
                        .optional()?
                    {
                        let changed = eu.map(|u| (u - nu).abs() > 1e-9).unwrap_or(true) || ed.map(|d| (d - nd).abs() > 1e-9).unwrap_or(true);
                        if fetched != 0 && changed {
                            del_roll.execute(params![market, old_day])?;
                            del_wday.execute(params![market, old_day])?;
                            reopen_day.execute(params![market, old_day])?;
                            reset_st.execute(params![r.slug, nu, nd])?;
                        }
                    }
                }
                st.execute(params![
                    r.slug,
                    market,
                    clock.day_of(r.start_ts),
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
            }
        }
        tx.commit()
    }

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

    pub fn day_status(&self, market: &str, day: &str, now: i64) -> Result<DayStatus> {
        let mut s = self.conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(pay_up IS NOT NULL), 0), COALESCE(SUM(fetched), 0), COALESCE(SUM(end_ts <= ?3), 0),
                    COALESCE(MAX(CASE WHEN fetched = 1 THEN end_ts END), 0), COALESCE(MAX(CASE WHEN pay_up IS NOT NULL THEN end_ts END), 0),
                    COALESCE(MAX(fetched_at), 0), COALESCE(MAX(end_ts), 0), COALESCE(SUM(CASE WHEN fetched = 1 THEN fills ELSE 0 END), 0),
                    COALESCE(MIN(CASE WHEN end_ts <= ?3 AND pay_up IS NULL THEN end_ts END), 0),
                    COALESCE(MAX(CASE WHEN end_ts <= ?3 AND pay_up IS NULL THEN end_ts END), 0)
             FROM rounds WHERE market = ?1 AND day = ?2",
            params![market, day, now],
            |r| {
                Ok(DayStatus {
                    total: r.get(0)?,
                    resolved: r.get(1)?,
                    fetched: r.get(2)?,
                    ended: r.get(3)?,
                    last_fetched: r.get(4)?,
                    last_resolved: r.get(5)?,
                    fetch_at: r.get(6)?,
                    max_end: r.get(7)?,
                    fills_sum: r.get(8)?,
                    min_open_end: r.get(9)?,
                    max_open_end: r.get(10)?,
                    ..DayStatus::default()
                })
            },
        )?;
        if let Some((at, complete)) = self
            .conn
            .query_row(
                "SELECT listed_at, complete FROM days WHERE market = ?1 AND day = ?2",
                params![market, day],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )
            .optional()?
        {
            s.listed_at = at;
            s.complete = complete != 0;
        }
        Ok(s)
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

    /// 收盘后很快就统计了的轮次, 过了 REFETCH_AFTER 再补抓一次(只补一次: 补完 fetched_at 就晚于这个时间了)
    pub fn refetch_due(&self, market: &str, day: &str, now: i64) -> Result<Vec<RoundRow>> {
        let sql = format!(
            "SELECT {ROUND_COLS} FROM rounds WHERE market = ?1 AND day = ?2 AND fetched = 1 AND fetched_at > 0
               AND fetched_at < end_ts + ?4 AND end_ts + ?4 <= ?3 ORDER BY start_ts"
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let it = st.query_map(params![market, day, now, REFETCH_AFTER], |r| round_from(r, 0))?;
        it.collect()
    }

    /// 补抓了但成交没变: 只记一下时间
    pub fn touch_fetched(&self, slugs: &[&str]) -> Result<()> {
        if slugs.is_empty() {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut st = tx.prepare_cached("UPDATE rounds SET fetched_at = ?2 WHERE slug = ?1")?;
            let now = Clock::now();
            for s in slugs {
                st.execute(params![s, now])?;
            }
        }
        tx.commit()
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
        self.save_rounds(&[RoundSave { slug, pay, pos: pos.to_vec(), fills, tape: tape.to_vec() }], names).map(|_| ())
    }

    /// 一批轮次拉完了(一个事务): 存每个地址的持仓和盈亏、逐笔成交, 记下昵称; 返回改了几个昵称
    pub fn save_rounds(&self, rounds: &[RoundSave<'_>], names: &HashMap<String, String>) -> Result<usize> {
        let tx = self.conn.unchecked_transaction()?;
        let now = Clock::now();
        let mut renamed = 0;
        {
            let mut unroll = tx.prepare_cached("DELETE FROM rollups WHERE (market, day) IN (SELECT market, day FROM rounds WHERE slug = ?1)")?;
            let mut unroll_rows = tx.prepare_cached("DELETE FROM wday WHERE (market, day) IN (SELECT market, day FROM rounds WHERE slug = ?1)")?;
            let mut del = tx.prepare_cached("DELETE FROM pos WHERE slug = ?1")?;
            // 重新统计的轮次盘前成交额已经算好了, 不用再补算
            let mut todo = tx.prepare_cached("DELETE FROM pre_todo WHERE slug = ?1")?;
            let mut tape_st = tx.prepare_cached("INSERT OR REPLACE INTO tapes (slug, data) VALUES (?1, ?2)")?;
            let mut done = tx.prepare_cached(
                "UPDATE rounds SET fetched = 1, pay_up = ?2, pay_down = ?3, fills = ?4, traders = ?5, fetched_at = ?6 WHERE slug = ?1",
            )?;
            let mut st = tx.prepare_cached(
                "INSERT INTO pos (slug, wallet, up_buy_sh, up_buy_usd, up_sell_sh, up_sell_usd, dn_buy_sh, dn_buy_usd, dn_sell_sh, dn_sell_usd, taker_usd, maker_usd, fee, fills, first_ts, last_ts, pnl, buy_pre, buy_late, taker_pre, maker_pre)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)",
            )?;
            for r in rounds {
                let (slug, pay) = (r.slug, r.pay);
                // 这一天原来汇总好了: 汇总作废, 等后台重建
                if unroll.execute(params![slug])? > 0 {
                    unroll_rows.execute(params![slug])?;
                }
                // 先更新 rounds: 若这一轮刚被 prune_before 清理(影响 0 行), 跳过写入 pos / tapes 防止产生孤儿行
                if done.execute(params![slug, pay.0, pay.1, r.fills as i64, r.pos.len() as i64, now])? == 0 {
                    continue;
                }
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
        }
        tx.commit()?;
        Ok(renamed)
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

    /// 删掉 before 之前的日子(keep 里的不删: 页面正在看); 返回删了几天
    pub fn prune_before(&self, before: &str, keep: &[String]) -> Result<usize> {
        let days: Vec<String> = {
            let mut st = self.conn.prepare(
                "SELECT DISTINCT day FROM rounds WHERE day < ?1
                 UNION SELECT DISTINCT day FROM days WHERE day < ?1
                 UNION SELECT DISTINCT day FROM rollups WHERE day < ?1",
            )?;
            let it = st.query_map(params![before], |r| r.get(0))?;
            it.collect::<Result<_>>()?
        };
        let mut n = 0;
        for d in days.iter().filter(|d| !keep.contains(d)) {
            // 一天一个事务, 别把写锁占太久
            let tx = self.conn.unchecked_transaction()?;
            tx.execute("DELETE FROM pos WHERE slug IN (SELECT slug FROM rounds WHERE day = ?1)", params![d])?;
            tx.execute("DELETE FROM tapes WHERE slug IN (SELECT slug FROM rounds WHERE day = ?1)", params![d])?;
            tx.execute("DELETE FROM pre_todo WHERE slug IN (SELECT slug FROM rounds WHERE day = ?1)", params![d])?;
            tx.execute("DELETE FROM wday WHERE day = ?1", params![d])?;
            tx.execute("DELETE FROM rollups WHERE day = ?1", params![d])?;
            tx.execute("DELETE FROM days WHERE day = ?1", params![d])?;
            tx.execute("DELETE FROM rounds WHERE day = ?1", params![d])?;
            tx.commit()?;
            n += 1;
        }
        Ok(n)
    }

    /// 一个市场在 [d1, d2] 里每个地址的合计(按盈亏从高到低)
    pub fn board(&self, market: &str, d1: &str, d2: &str) -> Result<Vec<Agg>> {
        let src = day_rows("market = ?1 AND day BETWEEN ?2 AND ?3", "r.market = ?1 AND r.day BETWEEN ?2 AND ?3", "CROSS JOIN");
        let sql = format!("SELECT wallet, {AGG_SELECT} FROM ({src}) GROUP BY wallet ORDER BY SUM(pnl) DESC");
        let mut st = self.conn.prepare_cached(&sql)?;
        let it = st.query_map(params![market, d1, d2], |r| agg_from(r, 0, 1))?;
        it.collect()
    }

    /// 全部市场在 [d1, d2] 里每个 (市场, 地址) 的合计
    pub fn overall(&self, d1: &str, d2: &str) -> Result<Vec<(String, Agg)>> {
        let src = day_rows("day BETWEEN ?1 AND ?2", "r.day BETWEEN ?1 AND ?2", "CROSS JOIN");
        let sql = format!("SELECT market, wallet, {AGG_SELECT} FROM ({src}) GROUP BY market, wallet");
        let mut st = self.conn.prepare_cached(&sql)?;
        let it = st.query_map(params![d1, d2], |r| Ok((r.get::<_, String>(0)?, agg_from(r, 1, 2)?)))?;
        it.collect()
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
            let sql = format!("SELECT market, wallet, {AGG_SELECT} FROM ({src}) GROUP BY market, wallet");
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

    /// 所有市场在 [d1, d2] 里: (轮数, 已结算, 已统计, 最晚统计到的收盘时间, 最近拉取时间, 总成交笔数)。页面据此判断"跨市场"的页要不要刷新
    pub fn span_stamp(&self, d1: &str, d2: &str) -> Result<(i64, i64, i64, i64, i64, i64)> {
        self.conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(pay_up IS NOT NULL), 0), COALESCE(SUM(fetched), 0), COALESCE(MAX(CASE WHEN fetched = 1 THEN end_ts END), 0),
                    COALESCE(MAX(fetched_at), 0), COALESCE(SUM(CASE WHEN fetched = 1 THEN fills ELSE 0 END), 0)
             FROM rounds WHERE day BETWEEN ?1 AND ?2",
            params![d1, d2],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
    }

    /// 每个市场在 [d1, d2] 内已经向 Gamma 列出过轮次的天数
    pub fn listed_days_by_market(&self, d1: &str, d2: &str) -> Result<HashMap<String, i64>> {
        let mut st = self.conn.prepare_cached(
            "SELECT market, COUNT(*) FROM days WHERE day BETWEEN ?1 AND ?2 AND listed_at > 0 GROUP BY market",
        )?;
        let it = st.query_map(params![d1, d2], |r| Ok((r.get(0)?, r.get(1)?)))?;
        it.collect()
    }

    /// 一个市场在 [d1, d2] 里每天统计好的轮数、这些轮次开盘落在几个钟点里(判断"程序化押方向"用)
    pub fn day_hours(&self, market: &str, d1: &str, d2: &str) -> Result<HashMap<String, (i64, i64)>> {
        let mut st = self.conn.prepare_cached(
            "SELECT day, COUNT(*), COUNT(DISTINCT start_ts / 3600) FROM rounds
             WHERE market = ?1 AND day BETWEEN ?2 AND ?3 AND fetched = 1 GROUP BY day",
        )?;
        let it = st.query_map(params![market, d1, d2], |r| Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?))))?;
        it.collect()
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
            let (pos, pnl) = pos_from(r, 16)?;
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
        let sql = format!("SELECT {POS_COLS} FROM pos p WHERE p.slug = ?1 ORDER BY p.pnl DESC");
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

    /// 查过的钱包类型(按最近查过时间倒序最多加载 20 万条, 避免冷启动无限膨胀)
    pub fn wallet_kinds(&self) -> Result<HashMap<String, String>> {
        let mut st = self.conn.prepare_cached("SELECT wallet, kind FROM wallet_kinds WHERE kind <> 'error' ORDER BY checked_at DESC LIMIT 200000")?;
        let it = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        it.collect()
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

    /// 按昵称找地址(不分大小写, 完全一样的)
    pub fn wallet_by_name(&self, name: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT wallet FROM names WHERE lower(name) = lower(?1) LIMIT 1", params![name.trim()], |r| r.get(0))
            .optional()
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
        assert_eq!(s.wallet_by_name("ALICE").unwrap().as_deref(), Some("0xa"));
        let ov = s.overall(&day, &day).unwrap();
        assert_eq!(ov.len(), 2);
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

    #[test]
    fn open_opts_respects_allow_tz_rewrite() {
        let path = std::env::temp_dir().join(format!("poly_store_tz_test_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let c_sh = Clock::new("Asia/Shanghai").unwrap();
        let c_ny = Clock::new("America/New_York").unwrap();
        {
            let s = Store::open_opts(&path, &c_sh, true).unwrap();
            assert_eq!(s.meta("tz").unwrap().as_deref(), Some("Asia/Shanghai"));
        }
        assert!(Store::open_opts(&path, &c_ny, false).is_err());
        {
            let s = Store::open_opts(&path, &c_ny, true).unwrap();
            assert_eq!(s.meta("tz").unwrap().as_deref(), Some("America/New_York"));
        }
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[test]
    fn prune_before_cleans_empty_listed_days() {
        let c = clock();
        let s = Store::memory(&c).unwrap();
        s.mark_listed("btc-updown-5m", "2026-01-01", 100, true).unwrap();
        s.mark_listed("btc-updown-5m", "2026-01-05", 200, true).unwrap();
        let keep = vec!["2026-01-05".to_string()];
        let n = s.prune_before("2026-01-03", &keep).unwrap();
        assert_eq!(n, 1);
        assert_eq!(s.listed_days_by_market("2026-01-01", "2026-01-06").unwrap().get("btc-updown-5m").copied(), Some(1));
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
