//! 一个市场一段日期的排行榜: 每个地址的合计、交易类型, 按盈亏排好。排行榜、地址页名次、对手方、观察列表、导出都用它。

use std::collections::HashMap;

use serde::Serialize;
use serde_json::{json, Value};

use crate::markets::Market;
use crate::out::Each;
use crate::report::r4;
use crate::store::{Agg, Result, Store};
use crate::style::{self, DayHours};

pub struct Board {
    pub rows: Vec<Agg>,
    pub days: DayHours,
    /// 每一行的(交易类型, 像到什么程度), 和 rows 一一对应
    pub styles: Vec<(&'static str, &'static str)>,
    /// rows 的序号, 按地址排好(查地址用)
    by_wallet: Vec<u32>,
}

impl Board {
    pub fn load(store: &Store, market: &str, d1: &str, d2: &str) -> Result<Board> {
        let (mut rows, days) = store.snapshot(|| Ok((store.board(market, d1, d2)?, store.day_hours(market, d1, d2)?)))?;
        rows.shrink_to_fit();
        let styles = rows.iter().map(|a| style::classify(&style::metrics(a, &days))).map(|s| (s.kind, s.level)).collect();
        let mut by_wallet: Vec<u32> = (0..rows.len() as u32).collect();
        by_wallet.sort_unstable_by(|&a, &b| rows[a as usize].wallet.cmp(&rows[b as usize].wallet));
        Ok(Board { rows, days, styles, by_wallet })
    }

    /// 这个地址在第几行(从 0 数); 榜上没有是 None
    pub fn find(&self, wallet: &str) -> Option<usize> {
        let i = self.by_wallet.binary_search_by(|&i| self.rows[i as usize].wallet.as_str().cmp(wallet)).ok()?;
        Some(self.by_wallet[i] as usize)
    }

    /// 大约占多少内存
    pub fn bytes(&self) -> usize {
        self.rows.len() * (size_of::<Agg>() + 64 + size_of::<(&str, &str)>() + 4)
    }

    /// 整张榜(写 JSON 用, 一行一行现写)
    pub fn json<'a>(&'a self, m: &'a Market, d1: &'a str, d2: &'a str, names: &'a HashMap<String, String>, progress: &'a Value) -> impl Serialize + 'a {
        #[derive(Serialize)]
        struct Page<'a, R: Serialize> {
            market: &'a str,
            from: &'a str,
            to: &'a str,
            rows: R,
            summary: Value,
            progress: &'a Value,
        }
        let rows = Each(move || self.rows.iter().zip(&self.styles).map(move |(a, s)| row(a, *s, names)));
        Page { market: m.key, from: d1, to: d2, rows, summary: self.summary(), progress }
    }

    /// 合计: 市场的成交额按吃单那一边算(每笔撮合只算一次), 盘前的也是
    pub fn summary(&self) -> Value {
        let sum = |f: fn(&Agg) -> f64| r4(self.rows.iter().map(f).sum::<f64>());
        json!({
            "addresses": self.rows.len(),
            "volume": sum(|a| a.taker),
            "pre_volume": sum(|a| a.taker_pre),
            "fees": sum(|a| a.fee),
            "winners": self.rows.iter().filter(|a| a.pnl > 0.0).count(),
            "losers": self.rows.iter().filter(|a| a.pnl < 0.0).count(),
            "gain": r4(self.rows.iter().filter(|a| a.pnl > 0.0).map(|a| a.pnl).sum::<f64>()),
        })
    }
}

/// 榜上一行
fn row<'a>(a: &'a Agg, style: (&'static str, &'static str), names: &'a HashMap<String, String>) -> impl Serialize + 'a {
    #[derive(Serialize)]
    struct Row<'a> {
        kind: &'static str,
        lv: &'static str,
        wallet: &'a str,
        name: &'a str,
        pnl: f64,
        volume: f64,
        pre_volume: f64,
        rounds: i64,
        wins: i64,
        fee: f64,
        maker: f64,
        taker: f64,
        first_ts: i64,
        last_ts: i64,
    }
    Row {
        kind: style.0,
        lv: style.1,
        wallet: &a.wallet,
        name: names.get(&a.wallet).map(String::as_str).unwrap_or(""),
        pnl: r4(a.pnl),
        volume: r4(a.volume),
        pre_volume: r4(a.pre_volume()),
        rounds: a.rounds,
        wins: a.wins,
        fee: r4(a.fee),
        maker: r4(a.maker),
        taker: r4(a.taker),
        first_ts: a.first_ts,
        last_ts: a.last_ts,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board(rows: Vec<Agg>) -> Board {
        let mut by_wallet: Vec<u32> = (0..rows.len() as u32).collect();
        by_wallet.sort_by_key(|&i| rows[i as usize].wallet.clone());
        let styles = vec![("maker", "strong"); rows.len()];
        Board { rows, days: Vec::new(), styles, by_wallet }
    }

    /// 市场合计按吃单那一边算(盘前的也是), 每个地址是挂单 + 吃单
    #[test]
    fn summary_counts_the_taker_side_once() {
        let m = crate::markets::find("btc-updown-5m").unwrap();
        let b = board(vec![
            Agg { wallet: "0xb".into(), volume: 10.0, taker: 6.0, maker: 4.0, taker_pre: 2.0, maker_pre: 1.0, rounds: 1, pnl: 2.0, ..Agg::default() },
            Agg { wallet: "0xa".into(), volume: 10.0, taker: 4.0, maker: 6.0, taker_pre: 1.0, maker_pre: 2.0, rounds: 1, pnl: -1.5, ..Agg::default() },
        ]);
        let names = HashMap::from([("0xa".to_string(), "小王".to_string())]);
        let v = serde_json::to_value(b.json(m, "2026-12-01", "2026-12-01", &names, &json!({"stamp": "1"}))).unwrap();
        assert_eq!(v["summary"], json!({"addresses": 2, "volume": 10.0, "pre_volume": 3.0, "fees": 0.0, "winners": 1, "losers": 1, "gain": 2.0}));
        assert_eq!((&v["rows"][0]["pre_volume"], &v["rows"][1]["name"], &v["rows"][0]["name"]), (&json!(3.0), &json!("小王"), &json!("")));
        assert_eq!((&v["progress"]["stamp"], &v["rows"][0]["kind"], &v["rows"][0]["lv"]), (&json!("1"), &json!("maker"), &json!("strong")));
        assert_eq!((b.find("0xa"), b.find("0xb"), b.find("0xc")), (Some(1), Some(0), None));
    }
}
