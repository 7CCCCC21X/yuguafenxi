//! 全部市场合起来: 每个地址一行(名次、合计、在各个市场的盈亏), 每个市场一行。
//! 多天的全部市场有几十万个(市场, 地址): 一个市场一个市场地查, 只留用得着的几列, 写 JSON 时一行一行现写。

use std::collections::{BTreeMap, HashMap};

use serde::Serialize;
use serde_json::{json, Value};

use crate::clock::Clock;
use crate::markets::Market;
use crate::out::Each;
use crate::report::r4;
use crate::store::{Result, Store, Total};

/// 一个市场里的一个地址
struct Cell {
    /// 第几个地址、第几个市场
    wallet: u32,
    market: u16,
    t: Total,
}

/// 一个市场的合计: 地址数、成交额和盘前成交额(都按吃单那一边算)、手续费
#[derive(Default, Clone)]
struct MarketSum {
    key: &'static str,
    addrs: usize,
    volume: f64,
    pre: f64,
    fee: f64,
}

/// 看哪几天: 从哪天到哪天。first: 最早会自动补到哪天, 再早的没列过轮次也不算还差
#[derive(Clone, Copy)]
pub struct Span<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub first: &'a str,
}

pub struct Overall {
    /// 按名字排
    markets: Vec<MarketSum>,
    wallets: Vec<String>,
    /// 同一个地址的挨在一起(里面按市场排)
    cells: Vec<Cell>,
    /// 第 i 个地址的 cells 是 starts[i]..starts[i + 1]
    starts: Vec<u32>,
    /// 按盈亏排好的地址
    by_pnl: Vec<u32>,
    /// 每个地址的成交额名次
    vrank: Vec<u32>,
}

/// 一个地址在一个市场: (市场, 盈亏, 成交额, 轮数)
type OnMarket = (&'static str, f64, f64, u32);

impl Overall {
    pub fn load(store: &Store, list: &[&'static Market], d1: &str, d2: &str) -> Result<Overall> {
        // 总是按市场名字的顺序加, 同样的数据每次加出来都一样
        let mut markets: Vec<MarketSum> = list.iter().map(|m| MarketSum { key: m.key, ..MarketSum::default() }).collect();
        markets.sort_unstable_by_key(|m| m.key);
        let mut index: HashMap<String, u32> = HashMap::new();
        let mut cells: Vec<Cell> = Vec::new();
        store.snapshot(|| {
            for (i, m) in markets.iter_mut().enumerate() {
                store.each_total(m.key, d1, d2, |wallet, t| {
                    m.addrs += 1;
                    m.volume += t.taker;
                    m.pre += t.taker_pre;
                    m.fee += t.fee;
                    let next = index.len() as u32;
                    let wallet = match index.get(wallet) {
                        Some(&w) => w,
                        None => {
                            index.insert(wallet.to_string(), next);
                            next
                        }
                    };
                    cells.push(Cell { wallet, market: i as u16, t });
                })?;
            }
            Ok(())
        })?;
        let mut wallets = vec![String::new(); index.len()];
        for (w, i) in index {
            wallets[i as usize] = w;
        }
        cells.shrink_to_fit();
        cells.sort_unstable_by_key(|c| (c.wallet, c.market));
        let mut starts = Vec::with_capacity(wallets.len() + 1);
        for (i, c) in cells.iter().enumerate() {
            if starts.len() == c.wallet as usize {
                starts.push(i as u32);
            }
        }
        starts.push(cells.len() as u32);
        let mut me = Overall { markets, wallets, cells, starts, by_pnl: Vec::new(), vrank: Vec::new() };
        me.by_pnl = me.ranked(|t| t.pnl);
        let mut vrank = vec![0; me.wallets.len()];
        for (i, w) in me.ranked(|t| t.volume).into_iter().enumerate() {
            vrank[w as usize] = i as u32 + 1;
        }
        me.vrank = vrank;
        Ok(me)
    }

    /// 地址按一个数从大到小排, 一样的按地址排
    fn ranked(&self, of: fn(&Total) -> f64) -> Vec<u32> {
        let by: Vec<f64> = (0..self.wallets.len()).map(|w| of(&self.total(w))).collect();
        let mut v: Vec<u32> = (0..self.wallets.len() as u32).collect();
        v.sort_unstable_by(|&a, &b| {
            let (a, b) = (a as usize, b as usize);
            by[b].partial_cmp(&by[a]).unwrap_or(std::cmp::Ordering::Equal).then_with(|| self.wallets[a].cmp(&self.wallets[b]))
        });
        v
    }

    fn cells_of(&self, w: usize) -> &[Cell] {
        &self.cells[self.starts[w] as usize..self.starts[w + 1] as usize]
    }

    /// 一个地址全部市场的合计
    fn total(&self, w: usize) -> Total {
        let mut s = Total::default();
        for c in self.cells_of(w) {
            s.add(&c.t);
        }
        s
    }

    /// 大约占多少内存
    pub fn bytes(&self) -> usize {
        self.cells.len() * size_of::<Cell>() + self.wallets.len() * (size_of::<String>() + 48 + 12)
    }

    fn row<'a>(&'a self, i: usize, names: &'a HashMap<String, String>) -> Row<'a> {
        let w = self.by_pnl[i] as usize;
        let t = self.total(w);
        let mut on: Vec<&Cell> = self.cells_of(w).iter().collect();
        on.sort_by(|a, b| b.t.pnl.abs().partial_cmp(&a.t.pnl.abs()).unwrap_or(std::cmp::Ordering::Equal));
        Row {
            rank: i + 1,
            vrank: self.vrank[w],
            wallet: &self.wallets[w],
            name: names.get(&self.wallets[w]).map(String::as_str).unwrap_or(""),
            pnl: r4(t.pnl),
            volume: r4(t.volume),
            pre_volume: r4(t.pre_volume()),
            rounds: t.rounds,
            wins: t.wins,
            fee: r4(t.fee),
            maker: r4(t.maker),
            taker: r4(t.taker),
            markets: on.iter().map(|c| (self.markets[c.market as usize].key, r4(c.t.pnl), r4(c.t.volume), c.t.rounds)).collect(),
        }
    }

    /// 每个市场一行(按看板上的顺序)
    fn markets_json(&self, store: &Store, list: &[&'static Market], span: Span) -> Result<Vec<Value>> {
        let (d1, d2, first) = (span.from, span.to, span.first);
        let sums: HashMap<&str, &MarketSum> = self.markets.iter().map(|m| (m.key, m)).collect();
        let rounds: HashMap<String, (i64, i64, i64, f64)> = store.market_summary(d1, d2)?.into_iter().map(|(m, a, b, c, v)| (m, (a, b, c, v))).collect();
        let listed = store.listed_days_by_market(d1.max(first), d2)?;
        let total_days = Clock::days_between(d1.max(first), d2).len();
        let none = MarketSum::default();
        Ok(list
            .iter()
            .map(|m| {
                let t = sums.get(m.key).copied().unwrap_or(&none);
                let (total, resolved, fetched, gvol) = rounds.get(m.key).copied().unwrap_or_default();
                json!({
                    "market": m.key, "label": m.label, "addresses": t.addrs, "volume": r4(t.volume), "pre_volume": r4(t.pre), "fees": r4(t.fee),
                    "rounds": total, "resolved": resolved, "fetched": fetched, "gamma_volume": r4(gvol),
                    "listed_days": listed.get(m.key).copied().unwrap_or(0), "total_days": total_days
                })
            })
            .collect())
    }

    /// 整张榜(写 JSON 用, 一行一行现写)
    pub fn json<'a>(&'a self, store: &Store, list: &[&'static Market], span: Span<'a>, names: &'a HashMap<String, String>, stamp: &'a str) -> Result<impl Serialize + 'a> {
        #[derive(Serialize)]
        struct Page<'a, R: Serialize> {
            from: &'a str,
            to: &'a str,
            addresses: usize,
            markets: Vec<Value>,
            stamp_all: &'a str,
            rows: R,
        }
        Ok(Page {
            from: span.from,
            to: span.to,
            addresses: self.wallets.len(),
            markets: self.markets_json(store, list, span)?,
            stamp_all: stamp,
            rows: Each(move || (0..self.by_pnl.len()).map(move |i| self.row(i, names))),
        })
    }

    /// 只看一个地址: 它的名次、在各个市场的盈亏, 每天在各个市场的成交额
    pub fn one(&self, store: &Store, list: &[&'static Market], span: Span, wallet: &str, names: &HashMap<String, String>, stamp: &str) -> Result<Value> {
        let (d1, d2) = (span.from, span.to);
        let mut me = Value::Null;
        if let Some(i) = self.by_pnl.iter().position(|&w| self.wallets[w as usize] == wallet) {
            let row = self.row(i, names);
            // 单个地址的每个市场多带一个盘前成交额(榜上用不着, 省一点)
            let pre: HashMap<&str, f64> = self.cells_of(self.by_pnl[i] as usize).iter().map(|c| (self.markets[c.market as usize].key, r4(c.t.pre_volume()))).collect();
            let on: Vec<Value> = row.markets.iter().map(|(m, p, v, n)| json!([m, p, v, n, pre.get(m)])).collect();
            me = serde_json::to_value(&row).unwrap_or_default();
            me["markets"] = Value::Array(on);
        }
        // 每天在各个市场的(成交额, 盈亏, 盘前成交额)
        let mut daily: BTreeMap<String, BTreeMap<String, (f64, f64, f64)>> = Clock::days_between(d1, d2).into_iter().map(|d| (d, BTreeMap::new())).collect();
        for (r, p, pnl) in store.wallet_rounds(wallet, d1, d2)? {
            if !list.iter().any(|m| m.key == r.market) {
                continue;
            }
            let x = daily.entry(r.day).or_default().entry(r.market).or_default();
            x.0 += p.volume();
            x.1 += pnl;
            x.2 += p.pre_volume();
        }
        let days: Vec<Value> = daily
            .into_iter()
            .rev()
            .map(|(d, ms)| {
                let sum = |f: fn(&(f64, f64, f64)) -> f64| r4(ms.values().map(f).sum::<f64>());
                let (volume, pnl, pre) = (sum(|x| x.0), sum(|x| x.1), sum(|x| x.2));
                let mut v: Vec<_> = ms.iter().collect();
                v.sort_by(|a, b| b.1 .0.partial_cmp(&a.1 .0).unwrap_or(std::cmp::Ordering::Equal));
                json!({"day": d, "volume": volume, "pre_volume": pre, "pnl": pnl, "markets": v.iter().map(|(m, x)| json!([m, r4(x.0), r4(x.1)])).collect::<Vec<_>>()})
            })
            .collect();
        Ok(json!({
            "from": d1, "to": d2, "addresses": self.wallets.len(), "markets": self.markets_json(store, list, span)?,
            "stamp_all": stamp, "address": wallet, "me": me, "daily": days,
        }))
    }
}

/// 榜上一行
#[derive(Serialize)]
struct Row<'a> {
    rank: usize,
    vrank: u32,
    wallet: &'a str,
    name: &'a str,
    pnl: f64,
    volume: f64,
    pre_volume: f64,
    rounds: u32,
    wins: u32,
    fee: f64,
    maker: f64,
    taker: f64,
    markets: Vec<OnMarket>,
}
