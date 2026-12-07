//! 对手方和按成交价位的盈亏: 从存下来的逐笔成交里, 看一个地址和谁成交、对每个对手是赢是输、在哪些价位赚亏。
//!
//! 每一笔撮合正好一个吃单方和若干个挂单方。所以一个地址:
//! - 挂单被吃时, 对手是这笔撮合的吃单方, 这一段就是它自己那条记录;
//! - 吃单时, 对手是被它吃到的每一个挂单方, 一个挂单方算一段: 份数是那个挂单方的份数,
//!   价格折成它自己这一边(挂单方买的是另一边时, 价格是 1 − 挂单价)。
//!
//! 每一段的输赢 = 买入: 份数 × (结算价 − 成交价); 卖出: 份数 × (成交价 − 结算价)。
//! 两方之间是零和的(它赢的正是对手输的); 把所有段加起来, 再减去手续费, 就是这一轮的净盈亏。

use std::collections::HashMap;

use serde_json::{json, Value};

use crate::pnl::Pos;
use crate::report::{r4, winner_label};
use crate::store::{Agg, RoundRow, Store};
use crate::tape::{self, Tape};

pub type Result<T> = std::result::Result<T, String>;

/// 一个地址在一轮里对某一个对手的一段成交
#[derive(Debug, Clone, PartialEq)]
pub struct Leg {
    /// 对手在 tape.wallets 里的序号; 对不上的(缺了另一方的记录)是 None
    pub cp: Option<u32>,
    pub buy: bool,
    pub outcome: u8,
    pub size: f64,
    /// 折成它自己这一边的价格
    pub price: f64,
    pub taker: bool,
    pub ts: i64,
}

impl Leg {
    pub fn usd(&self) -> f64 {
        self.size * self.price
    }
    /// 结算时这些份数值多少
    pub fn value(&self, pay: (f64, f64)) -> f64 {
        self.size * if self.outcome == 0 { pay.0 } else { pay.1 }
    }
    /// 这一段的输赢(不含手续费)
    pub fn pnl(&self, pay: (f64, f64)) -> f64 {
        if self.buy {
            self.value(pay) - self.usd()
        } else {
            self.usd() - self.value(pay)
        }
    }
}

/// 一个地址在一轮里的全部成交, 按对手拆开
pub fn legs(tape: &Tape, me: u32) -> Vec<Leg> {
    let mut out = Vec::new();
    for (s, e) in tape.groups() {
        let g = &tape.fills[s..e];
        if !g.iter().any(|f| f.wallet == me) {
            continue;
        }
        let taker = g.iter().find(|f| f.taker);
        for f in g.iter().filter(|f| f.wallet == me) {
            if !f.taker {
                out.push(Leg { cp: taker.map(|t| t.wallet), buy: f.buy, outcome: f.outcome, size: f.size, price: f.price, taker: false, ts: f.ts });
                continue;
            }
            let makers: Vec<_> = g.iter().filter(|m| !m.taker).collect();
            if makers.is_empty() {
                out.push(Leg { cp: None, buy: f.buy, outcome: f.outcome, size: f.size, price: f.price, taker: true, ts: f.ts });
                continue;
            }
            for m in makers {
                let price = if m.outcome == f.outcome { m.price } else { 1.0 - m.price };
                out.push(Leg { cp: Some(m.wallet), buy: f.buy, outcome: f.outcome, size: m.size, price, taker: true, ts: f.ts });
            }
        }
    }
    out
}

#[derive(Default)]
struct CpAgg {
    pnl: f64,
    shares: f64,
    volume: f64,
    legs: u32,
    taker: f64,
    buy: f64,
    sell: f64,
    rounds: u32,
    last_round: usize,
    first_ts: i64,
    last_ts: i64,
}

#[derive(Default)]
struct LevelAgg {
    shares: f64,
    usd: f64,
    value: f64,
    pnl: f64,
    win: f64,
    maker: f64,
    rounds: u32,
    last_round: usize,
}

impl LevelAgg {
    fn add(&mut self, l: &Leg, pay: (f64, f64), round: usize) {
        let value = l.value(pay);
        self.shares += l.size;
        self.usd += l.usd();
        self.value += value;
        self.pnl += l.pnl(pay);
        if value > l.size * 0.5 {
            self.win += l.size;
        }
        if !l.taker {
            self.maker += l.size;
        }
        if self.last_round != round {
            self.rounds += 1;
            self.last_round = round;
        }
    }
    fn json(&self, price_milli: i64, buy: bool, outcome: Option<u8>) -> Value {
        json!({
            "p": price_milli as f64 / 1000.0, "buy": buy, "o": outcome,
            "shares": r4(self.shares), "usd": r4(self.usd), "value": r4(self.value), "pnl": r4(self.pnl),
            "win": r4(self.win), "maker": r4(self.maker), "rounds": self.rounds,
        })
    }
}

/// 对手是哪类交易者: 按它在这个市场、这段日期里挂单成交额的占比
pub fn kind(a: Option<&Agg>) -> &'static str {
    match a {
        None => "–",
        Some(a) => {
            let t = a.maker + a.taker;
            if t <= 0.0 {
                "–"
            } else if a.maker / t >= 0.7 {
                "挂单为主"
            } else if a.maker / t <= 0.3 {
                "吃单为主"
            } else {
                "挂吃都有"
            }
        }
    }
}

/// 一个地址在这些轮次里的对手方和按价位的盈亏。
/// `rounds`: 它参与过的轮次(含它这一轮的持仓、盈亏); `board`: 同一市场同一段日期的排行榜(给对手分类用)
pub fn analyze(store: &Store, wallet: &str, rounds: &[(RoundRow, Pos, f64)], board: &[Agg], max_cps: usize) -> Result<Value> {
    let mut cps: HashMap<String, CpAgg> = HashMap::new();
    let mut lv: HashMap<(i64, bool, u8), LevelAgg> = HashMap::new();
    let mut lv_merged: HashMap<(i64, bool), LevelAgg> = HashMap::new();
    let (mut used, mut missing) = (0usize, 0usize);
    let (mut net, mut fee, mut unmatched) = (0.0, 0.0, 0.0);
    for (ri, (r, p, pnl)) in rounds.iter().enumerate() {
        let round = ri + 1;
        let Some(pay) = r.pay() else { continue };
        let blob = store.tape(&r.slug).map_err(|e| format!("读缓存出错: {e}"))?;
        let Some(t) = blob.as_deref().and_then(|b| tape::decode(b, r.start_ts)) else {
            missing += 1;
            continue;
        };
        used += 1;
        net += pnl;
        fee += p.fee;
        let Some(me) = t.index_of(wallet) else { continue };
        for l in legs(&t, me) {
            let key = (((l.price * 1000.0).round() as i64), l.buy, l.outcome);
            lv.entry(key).or_default().add(&l, pay, round);
            lv_merged.entry((key.0, key.1)).or_default().add(&l, pay, round);
            let Some(cp) = l.cp else {
                unmatched += l.usd();
                continue;
            };
            let w = t.wallets[cp as usize].as_str();
            if !cps.contains_key(w) {
                cps.insert(w.to_string(), CpAgg { first_ts: l.ts, last_ts: l.ts, ..Default::default() });
            }
            let a = cps.get_mut(w).unwrap();
            let usd = l.usd();
            a.pnl += l.pnl(pay);
            a.shares += l.size;
            a.volume += usd;
            a.legs += 1;
            if l.taker {
                a.taker += usd;
            }
            if l.buy {
                a.buy += usd;
            } else {
                a.sell += usd;
            }
            if a.last_round != round {
                a.rounds += 1;
                a.last_round = round;
            }
            a.first_ts = a.first_ts.min(l.ts);
            a.last_ts = a.last_ts.max(l.ts);
        }
    }
    let by: HashMap<&str, &Agg> = board.iter().map(|a| (a.wallet.as_str(), a)).collect();
    let mut list: Vec<(String, CpAgg)> = cps.into_iter().collect();
    list.sort_by(|a, b| b.1.volume.partial_cmp(&a.1.volume).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0)));
    // 合计(自成交不算对手)
    let others: Vec<&(String, CpAgg)> = list.iter().filter(|(w, _)| w != wallet).collect();
    let vs: f64 = others.iter().map(|(_, a)| a.pnl).sum();
    let win = others.iter().filter(|(_, a)| a.pnl > 0.005).count();
    let lose = others.iter().filter(|(_, a)| a.pnl < -0.005).count();
    let volume: f64 = list.iter().map(|(_, a)| a.volume).sum();
    let self_vol: f64 = list.iter().filter(|(w, _)| w == wallet).map(|(_, a)| a.volume).sum();
    // 按对手类型
    let mut types: Vec<(&'static str, usize, f64, f64, usize, usize)> = Vec::new();
    for (w, a) in &others {
        let k = kind(by.get(w.as_str()).copied());
        let i = match types.iter().position(|t| t.0 == k) {
            Some(i) => i,
            None => {
                types.push((k, 0, 0.0, 0.0, 0, 0));
                types.len() - 1
            }
        };
        let t = &mut types[i];
        t.1 += 1;
        t.2 += a.volume;
        t.3 += a.pnl;
        t.4 += (a.pnl > 0.005) as usize;
        t.5 += (a.pnl < -0.005) as usize;
    }
    types.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
    // 名字
    let shown: Vec<&(String, CpAgg)> = list.iter().take(max_cps).collect();
    let mut wallets: Vec<&str> = shown.iter().map(|(w, _)| w.as_str()).collect();
    wallets.push(wallet);
    let names = store.names(&wallets).map_err(|e| format!("读缓存出错: {e}"))?;
    let cps_json: Vec<Value> = shown
        .iter()
        .map(|(w, a)| {
            let b = by.get(w.as_str()).copied();
            json!({
                "wallet": w, "name": names.get(w).cloned().unwrap_or_default(), "self": w == wallet,
                "kind": if w == wallet { "自成交" } else { kind(b) },
                "pnl": r4(a.pnl), "shares": r4(a.shares), "volume": r4(a.volume), "n": a.legs,
                "taker": r4(a.taker), "buy": r4(a.buy), "sell": r4(a.sell), "rounds": a.rounds,
                "first_ts": a.first_ts, "last_ts": a.last_ts,
                "cp_pnl": b.map(|x| r4(x.pnl)), "cp_volume": b.map(|x| r4(x.volume)),
            })
        })
        .collect();
    let mut lv_list: Vec<(&(i64, bool, u8), &LevelAgg)> = lv.iter().collect();
    lv_list.sort_by_key(|(k, _)| (std::cmp::Reverse(k.1), k.0, k.2));
    let mut lm_list: Vec<(&(i64, bool), &LevelAgg)> = lv_merged.iter().collect();
    lm_list.sort_by_key(|(k, _)| (std::cmp::Reverse(k.1), k.0));
    let level_pnl: f64 = lm_list.iter().map(|(_, a)| a.pnl).sum();
    Ok(json!({
        "wallet": wallet,
        "name": names.get(wallet).cloned().unwrap_or_default(),
        "rounds": used,
        "missing": missing,
        "summary": {
            "cps": others.len(), "win": win, "lose": lose, "vs_pnl": r4(vs), "net_pnl": r4(net), "fee": r4(fee),
            "level_pnl": r4(level_pnl), "volume": r4(volume), "self_volume": r4(self_vol), "unmatched": r4(unmatched),
        },
        "cps": cps_json,
        "types": types.iter().map(|t| json!({"kind": t.0, "n": t.1, "volume": r4(t.2), "pnl": r4(t.3), "win": t.4, "lose": t.5})).collect::<Vec<_>>(),
        "levels": lm_list.iter().map(|(k, a)| a.json(k.0, k.1, None)).collect::<Vec<_>>(),
        "levels_split": lv_list.iter().map(|(k, a)| a.json(k.0, k.1, Some(k.2))).collect::<Vec<_>>(),
    }))
}

/// 单轮的抬头信息
pub fn round_head(r: &RoundRow) -> Value {
    json!({"slug": r.slug, "market": r.market, "start_ts": r.start_ts, "end_ts": r.end_ts, "winner": winner_label(r.pay()), "day": r.day})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Fill;

    fn fill(w: &str, buy: bool, outcome: u8, size: f64, price: f64, tx: &str, taker: bool) -> Fill {
        Fill { condition_id: "c".into(), slug: "s".into(), wallet: w.into(), buy, outcome, size, price, ts: 100, tx: tx.into(), taker, name: String::new() }
    }

    const A: &str = "0x00000000000000000000000000000000000000aa";
    const B: &str = "0x00000000000000000000000000000000000000bb";
    const C: &str = "0x00000000000000000000000000000000000000cc";

    fn sample() -> Tape {
        let fills = vec![
            // A 吃单买 Up 150: 吃到 B(买 Down 100 @0.4, 铸造) 和 C(卖 Up 50 @0.6)
            fill(A, true, 0, 150.0, 0.6, "t1", true),
            fill(B, true, 1, 100.0, 0.4, "t1", false),
            fill(C, false, 0, 50.0, 0.6, "t1", false),
            // C 吃单卖 Up 30 @0.7, 吃到 A 的挂单(A 买 Up)
            fill(C, false, 0, 30.0, 0.7, "t2", true),
            fill(A, true, 0, 30.0, 0.7, "t2", false),
        ];
        let refs: Vec<&Fill> = fills.iter().collect();
        tape::decode(&tape::encode(&refs, 0), 0).unwrap()
    }

    #[test]
    fn legs_split_by_counterparty() {
        let t = sample();
        let a = t.index_of(A).unwrap();
        let ls = legs(&t, a);
        assert_eq!(ls.len(), 3);
        let to = |w: &str| ls.iter().filter(|l| l.cp.map(|c| t.wallets[c as usize] == w).unwrap_or(false)).collect::<Vec<_>>();
        let vb = to(B);
        assert_eq!(vb.len(), 1);
        assert!((vb[0].price - 0.6).abs() < 1e-9 && vb[0].size == 100.0 && vb[0].taker);
        let vc = to(C);
        assert_eq!(vc.len(), 2);
        // Up 赢: A 对 B 赢 100 × 0.4, 对 C 赢 50 × 0.4 + 30 × 0.3
        let pay = (1.0, 0.0);
        let pb: f64 = vb.iter().map(|l| l.pnl(pay)).sum();
        let pc: f64 = vc.iter().map(|l| l.pnl(pay)).sum();
        assert!((pb - 40.0).abs() < 1e-9);
        assert!((pc - 29.0).abs() < 1e-9);
        // 零和: B 对 A 输的正好是 A 赢的
        let b = t.index_of(B).unwrap();
        let lb: f64 = legs(&t, b).iter().map(|l| l.pnl(pay)).sum();
        assert!((lb + 40.0).abs() < 1e-9);
        let c = t.index_of(C).unwrap();
        let lc: f64 = legs(&t, c).iter().map(|l| l.pnl(pay)).sum();
        assert!((lc + 29.0).abs() < 1e-9);
    }

    #[test]
    fn kinds() {
        let a = Agg { maker: 90.0, taker: 10.0, ..Default::default() };
        assert_eq!(kind(Some(&a)), "挂单为主");
        let a = Agg { maker: 10.0, taker: 90.0, ..Default::default() };
        assert_eq!(kind(Some(&a)), "吃单为主");
        assert_eq!(kind(None), "–");
    }
}
