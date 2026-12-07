//! 本地缓存(SQLite): 每一轮的信息、每一轮每个地址的持仓和盈亏、地址的昵称。
//!
//! 只缓存已经结算、成交已经拉完的轮次; 排行榜、地址页都是在这上面按天汇总出来的。

use std::collections::HashMap;
use std::path::Path;

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::api::Round;
use crate::clock::Clock;
use crate::pnl::Pos;

pub type Result<T> = rusqlite::Result<T>;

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
    PRIMARY KEY (slug, wallet)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS pos_wallet ON pos (wallet);
CREATE TABLE IF NOT EXISTS names (wallet TEXT PRIMARY KEY, name TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS days (
    market TEXT NOT NULL, day TEXT NOT NULL, listed_at INTEGER NOT NULL DEFAULT 0, complete INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (market, day)
) WITHOUT ROWID;
-- 每一轮的逐笔成交(压缩过的, 格式见 tape.rs)
CREATE TABLE IF NOT EXISTS tapes (slug TEXT PRIMARY KEY, data BLOB NOT NULL);
-- 钱包类型(链上查的, 见 chain.rs): eoa / deposit / proxy / safe / contract / none
CREATE TABLE IF NOT EXISTS wallet_kinds (wallet TEXT PRIMARY KEY, kind TEXT NOT NULL, checked_at INTEGER NOT NULL) WITHOUT ROWID;
"#;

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
    /// 有成交的日子(逗号隔开)
    pub days: String,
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

const POS_COLS: &str = "p.slug, p.wallet, p.up_buy_sh, p.up_buy_usd, p.up_sell_sh, p.up_sell_usd, p.dn_buy_sh, p.dn_buy_usd, p.dn_sell_sh, p.dn_sell_usd, p.taker_usd, p.maker_usd, p.fee, p.fills, p.first_ts, p.last_ts, p.pnl, p.buy_pre, p.buy_late";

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
        },
        row.get(at + 16)?,
    ))
}

const AGG_SELECT: &str = "SUM(p.pnl), SUM(p.taker_usd + p.maker_usd), COUNT(*), SUM(p.pnl > 0), SUM(p.fee), SUM(p.maker_usd), SUM(p.taker_usd), MIN(p.first_ts), MAX(p.last_ts),
    SUM(p.up_buy_usd + p.dn_buy_usd), SUM(p.up_sell_usd + p.dn_sell_usd), SUM(p.up_buy_sh + p.dn_buy_sh), SUM(p.buy_pre), SUM(p.buy_late),
    SUM(p.up_buy_sh + p.up_sell_sh > 0 AND p.dn_buy_sh + p.dn_sell_sh > 0),
    SUM(p.up_sell_sh + p.dn_sell_sh > 0),
    SUM(p.up_buy_sh > 0 AND p.dn_buy_sh > 0),
    SUM(p.up_buy_sh > 0 AND p.dn_buy_sh > 0 AND p.up_buy_usd / p.up_buy_sh + p.dn_buy_usd / p.dn_buy_sh < 0.97),
    SUM(p.taker_usd > 0.000003), -- 一轮里主动吃单额只有百万分之几(浮点误差)的不算吃过单
    COUNT(DISTINCT r.start_ts / 3600),
    GROUP_CONCAT(DISTINCT r.day)";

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
        days: row.get::<_, Option<String>>(at + 20)?.unwrap_or_default(),
    })
}

impl Store {
    pub fn open(path: &Path, clock: &Clock) -> Result<Store> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(30))?;
        conn.execute_batch(SCHEMA)?;
        let store = Store { conn };
        store.check_tz(clock)?;
        store.migrate()?;
        Ok(store)
    }

    #[cfg(test)]
    pub fn memory(clock: &Clock) -> Result<Store> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA)?;
        let store = Store { conn };
        store.check_tz(clock)?;
        Ok(store)
    }

    fn migrate(&self) -> Result<()> {
        self.migrate_tapes()?;
        self.migrate_phases()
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

    /// 老版本的持仓表没有"开盘前 / 最后两段买入"两列: 加上, 再用存下来的逐笔成交算出来(没有逐笔成交的轮次等后台重拉)
    fn migrate_phases(&self) -> Result<()> {
        if self.meta("phases")?.is_some() {
            return Ok(());
        }
        // 拿到写锁再看一次: 好几个连接同时打开时只算一遍
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let run = || -> Result<usize> {
            if self.meta("phases")?.is_some() {
                return Ok(0);
            }
            let has: bool = self.conn.query_row("SELECT COUNT(*) FROM pragma_table_info('pos') WHERE name = 'buy_pre'", [], |r| r.get::<_, i64>(0))? > 0;
            if !has {
                self.conn.execute_batch("ALTER TABLE pos ADD COLUMN buy_pre REAL NOT NULL DEFAULT 0; ALTER TABLE pos ADD COLUMN buy_late REAL NOT NULL DEFAULT 0;")?;
            }
            let n = self.rebuild_phases()?;
            self.conn.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('phases', '1')", [])?;
            Ok(n)
        };
        match run() {
            Ok(n) => {
                self.conn.execute_batch("COMMIT")?;
                if n > 0 {
                    eprintln!("缓存升级: 用存下来的逐笔成交补算了 {n} 轮的买入时段");
                }
                Ok(())
            }
            Err(err) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    /// 用存下来的逐笔成交重算每一轮每个地址的"开盘前 / 最后两段买入"(在调用方的事务里)
    fn rebuild_phases(&self) -> Result<usize> {
        let rows: Vec<(String, String, i64, i64, Vec<u8>)> = {
            let mut st = self.conn.prepare(
                "SELECT r.slug, r.condition_id, r.start_ts, r.end_ts, t.data FROM rounds r JOIN tapes t ON t.slug = r.slug WHERE r.fetched = 1",
            )?;
            let it = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;
            it.collect::<Result<_>>()?
        };
        let mut up = self.conn.prepare("UPDATE pos SET buy_pre = ?3, buy_late = ?4 WHERE slug = ?1 AND wallet = ?2")?;
        let mut n = 0;
        for (slug, cond, start, end, data) in rows {
            let Some(t) = crate::tape::decode(&data, start) else { continue };
            let fills = t.to_fills(&slug, &cond);
            let mut infos = HashMap::new();
            infos.insert(cond.clone(), crate::pnl::RoundInfo { slug: slug.clone(), fee_rate: 0.0, fee_exp: 1.0, start_ts: start, end_ts: end });
            for p in crate::pnl::aggregate(&fills, &infos) {
                if p.buy_pre != 0.0 || p.buy_late != 0.0 {
                    up.execute(params![slug, p.wallet, p.buy_pre, p.buy_late])?;
                }
            }
            n += 1;
        }
        Ok(n)
    }

    /// 换了时区: 每一轮算在哪一天要重新算
    fn check_tz(&self, clock: &Clock) -> Result<()> {
        let old: Option<String> =
            self.conn.query_row("SELECT value FROM meta WHERE key = 'tz'", [], |r| r.get(0)).optional()?;
        if old.as_deref() == Some(clock.name.as_str()) {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        if old.is_some() {
            let rows: Vec<(String, i64)> = {
                let mut st = tx.prepare("SELECT slug, start_ts FROM rounds")?;
                let it = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
                it.collect::<Result<_>>()?
            };
            for (slug, ts) in rows {
                tx.execute("UPDATE rounds SET day = ?1 WHERE slug = ?2", params![clock.day_of(ts), slug])?;
            }
            tx.execute("DELETE FROM days", [])?;
        }
        tx.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('tz', ?1)", params![clock.name])?;
        tx.commit()
    }

    /// 存(或更新)轮次; 已经拉过成交的不动成交那部分
    pub fn upsert_rounds(&self, market: &str, rounds: &[Round], clock: &Clock) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO rounds (slug, market, day, start_ts, end_ts, event_id, condition_id, title, pay_up, pay_down, closed, fee_rate, fee_exp, volume, token_up, token_down)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
                 ON CONFLICT (slug) DO UPDATE SET
                    day = excluded.day, event_id = excluded.event_id, condition_id = excluded.condition_id, title = excluded.title,
                    pay_up = CASE WHEN rounds.fetched = 1 THEN rounds.pay_up ELSE excluded.pay_up END,
                    pay_down = CASE WHEN rounds.fetched = 1 THEN rounds.pay_down ELSE excluded.pay_down END,
                    closed = excluded.closed, fee_rate = excluded.fee_rate, fee_exp = excluded.fee_exp, volume = excluded.volume,
                    token_up = excluded.token_up, token_down = excluded.token_down",
            )?;
            for r in rounds {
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
                    COALESCE(MAX(CASE WHEN fetched = 1 THEN end_ts END), 0), COALESCE(MAX(CASE WHEN pay_up IS NOT NULL THEN end_ts END), 0)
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

    pub fn round(&self, slug: &str) -> Result<Option<RoundRow>> {
        let sql = format!("SELECT {ROUND_COLS} FROM rounds WHERE slug = ?1");
        self.conn.query_row(&sql, params![slug], |r| round_from(r, 0)).optional()
    }

    /// 一轮拉完了: 存每个地址的持仓和盈亏、逐笔成交, 记下昵称
    pub fn save_round(&self, slug: &str, pay: (f64, f64), pos: &[Pos], fills: usize, names: &HashMap<String, String>, tape: &[u8]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM pos WHERE slug = ?1", params![slug])?;
        tx.execute("INSERT OR REPLACE INTO tapes (slug, data) VALUES (?1, ?2)", params![slug, tape])?;
        {
            let mut st = tx.prepare_cached(
                "INSERT INTO pos (slug, wallet, up_buy_sh, up_buy_usd, up_sell_sh, up_sell_usd, dn_buy_sh, dn_buy_usd, dn_sell_sh, dn_sell_usd, taker_usd, maker_usd, fee, fills, first_ts, last_ts, pnl, buy_pre, buy_late)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
            )?;
            for p in pos {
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
                    p.buy_late
                ])?;
            }
            let mut st = tx.prepare_cached("INSERT OR REPLACE INTO names (wallet, name) VALUES (?1, ?2)")?;
            for (w, n) in names {
                if !n.is_empty() {
                    st.execute(params![w, n])?;
                }
            }
        }
        tx.execute(
            "UPDATE rounds SET fetched = 1, pay_up = ?2, pay_down = ?3, fills = ?4, traders = ?5, fetched_at = ?6 WHERE slug = ?1",
            params![slug, pay.0, pay.1, fills as i64, pos.len() as i64, Clock::now()],
        )?;
        tx.commit()
    }

    /// 一个市场在 [d1, d2] 里每个地址的合计(按盈亏从高到低)
    pub fn board(&self, market: &str, d1: &str, d2: &str) -> Result<Vec<Agg>> {
        let sql = format!(
            "SELECT p.wallet, {AGG_SELECT} FROM pos p JOIN rounds r ON r.slug = p.slug
             WHERE r.market = ?1 AND r.day BETWEEN ?2 AND ?3 AND r.fetched = 1
             GROUP BY p.wallet ORDER BY SUM(p.pnl) DESC"
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let it = st.query_map(params![market, d1, d2], |r| agg_from(r, 0, 1))?;
        it.collect()
    }

    /// 全部市场在 [d1, d2] 里每个 (市场, 地址) 的合计
    pub fn overall(&self, d1: &str, d2: &str) -> Result<Vec<(String, Agg)>> {
        let sql = format!(
            "SELECT r.market, p.wallet, {AGG_SELECT} FROM pos p JOIN rounds r ON r.slug = p.slug
             WHERE r.day BETWEEN ?1 AND ?2 AND r.fetched = 1
             GROUP BY r.market, p.wallet"
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let it = st.query_map(params![d1, d2], |r| Ok((r.get::<_, String>(0)?, agg_from(r, 1, 2)?)))?;
        it.collect()
    }

    /// 几个地址在 [d1, d2] 里每个 (市场, 地址) 的合计(观察列表"全部市场"用)
    pub fn wallets_by_market(&self, wallets: &[&str], d1: &str, d2: &str) -> Result<Vec<(String, Agg)>> {
        if wallets.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; wallets.len()].join(",");
        let sql = format!(
            "SELECT r.market, p.wallet, {AGG_SELECT} FROM pos p JOIN rounds r ON r.slug = p.slug
             WHERE p.wallet IN ({marks}) AND r.day BETWEEN ? AND ? AND r.fetched = 1
             GROUP BY r.market, p.wallet"
        );
        let mut st = self.conn.prepare(&sql)?;
        let mut args: Vec<&dyn rusqlite::ToSql> = wallets.iter().map(|w| w as &dyn rusqlite::ToSql).collect();
        args.push(&d1);
        args.push(&d2);
        let it = st.query_map(args.as_slice(), |r| Ok((r.get::<_, String>(0)?, agg_from(r, 1, 2)?)))?;
        it.collect()
    }

    /// 所有市场在 [d1, d2] 里: (轮数, 已结算, 已统计, 最晚统计到的收盘时间)。页面据此判断"跨市场"的页要不要刷新
    pub fn span_stamp(&self, d1: &str, d2: &str) -> Result<(i64, i64, i64, i64)> {
        self.conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(pay_up IS NOT NULL), 0), COALESCE(SUM(fetched), 0), COALESCE(MAX(CASE WHEN fetched = 1 THEN end_ts END), 0)
             FROM rounds WHERE day BETWEEN ?1 AND ?2",
            params![d1, d2],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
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

    /// 每个市场在 [d1, d2] 里的轮次情况: (市场, 轮数, 已结算, 已拉完, 成交额)
    pub fn market_summary(&self, d1: &str, d2: &str) -> Result<Vec<(String, i64, i64, i64, f64)>> {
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

    /// 一个市场某一天每一轮: 赚得最多 / 亏得最多的地址
    pub fn round_extremes(&self, market: &str, day: &str) -> Result<HashMap<String, ((String, f64), (String, f64))>> {
        let mut st = self.conn.prepare_cached(
            "SELECT p.slug, p.wallet, p.pnl FROM pos p JOIN rounds r ON r.slug = p.slug WHERE r.market = ?1 AND r.day = ?2",
        )?;
        let mut out: HashMap<String, ((String, f64), (String, f64))> = HashMap::new();
        let rows = st.query_map(params![market, day], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, f64>(2)?)))?;
        for row in rows {
            let (slug, w, pnl) = row?;
            let e = out.entry(slug).or_insert_with(|| ((w.clone(), pnl), (w.clone(), pnl)));
            if pnl > e.0 .1 {
                e.0 = (w.clone(), pnl);
            }
            if pnl < e.1 .1 {
                e.1 = (w, pnl);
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

    /// 查过的全部钱包类型(地址 → 类型)
    pub fn wallet_kinds(&self) -> Result<HashMap<String, String>> {
        let mut st = self.conn.prepare_cached("SELECT wallet, kind FROM wallet_kinds")?;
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

    /// 从 d1 起出现过、还没查过钱包类型的地址(成交额大的在前); 查出来是 none(没部署)的过了 recheck_before 再查
    pub fn wallets_unchecked(&self, d1: &str, recheck_before: i64, limit: usize) -> Result<Vec<String>> {
        let mut st = self.conn.prepare_cached(
            // CROSS JOIN: 先挑出这几天的轮次再按轮次找地址(不然 SQLite 会把整张 pos 扫一遍)
            "SELECT p.wallet FROM rounds r CROSS JOIN pos p ON p.slug = r.slug
             WHERE r.day >= ?1 AND r.fetched = 1
               AND NOT EXISTS (SELECT 1 FROM wallet_kinds k WHERE k.wallet = p.wallet AND (k.kind <> 'none' OR k.checked_at >= ?2))
             GROUP BY p.wallet ORDER BY SUM(p.taker_usd + p.maker_usd) DESC LIMIT ?3",
        )?;
        let it = st.query_map(params![d1, recheck_before, limit as i64], |r| r.get(0))?;
        it.collect()
    }

    /// 按昵称找地址(不分大小写, 完全一样的)
    pub fn wallet_by_name(&self, name: &str) -> Result<Option<String>> {
        self.conn
            .query_row("SELECT wallet FROM names WHERE lower(name) = lower(?1) LIMIT 1", params![name.trim()], |r| r.get(0))
            .optional()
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
}
