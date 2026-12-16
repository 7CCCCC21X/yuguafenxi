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

fn compatible(a: &crate::tape::TapeFill, b: &crate::tape::TapeFill) -> bool {
    (a.outcome == b.outcome) != (a.buy == b.buy)
}

fn folded_price(m: &crate::tape::TapeFill, my_outcome: u8) -> f64 {
    if m.outcome == my_outcome {
        m.price
    } else {
        1.0 - m.price
    }
}

/// 一个地址在一轮里的全部成交, 按对手拆开(支持多吃单、部分成交缺口与方向合法性校验)
pub fn legs(tape: &Tape, me: u32) -> Vec<Leg> {
    let mut out = Vec::new();
    for (s, e) in tape.groups() {
        let g = &tape.fills[s..e];
        if !g.iter().any(|f| f.wallet == me) {
            continue;
        }
        let takers: Vec<usize> = (0..g.len()).filter(|&i| g[i].taker).collect();
        let makers: Vec<usize> = (0..g.len()).filter(|&i| !g[i].taker).collect();
        if takers.is_empty() || makers.is_empty() {
            for f in g.iter().filter(|f| f.wallet == me) {
                out.push(Leg { cp: None, buy: f.buy, outcome: f.outcome, size: f.size, price: f.price, taker: f.taker, ts: f.ts });
            }
            continue;
        }
        let mut t_rem: Vec<f64> = takers.iter().map(|&i| g[i].size).collect();
        let mut m_rem: Vec<f64> = makers.iter().map(|&i| g[i].size).collect();
        // 第一轮: 多吃单同 tx 时优先按折算价格精确一致配对; 第二轮: 兼容价差兜底(含跨档扫单加权均价)
        for exact_price in [takers.len() > 1, false] {
            if exact_price == false && takers.len() == 1 {
                // 单吃单已经在首轮 exact_price=false 匹配完毕, 无需重复
            }
            for (ti_idx, &gi) in takers.iter().enumerate() {
                if t_rem[ti_idx] <= 1e-6 {
                    continue;
                }
                let t = &g[gi];
                for (mi_idx, &mj) in makers.iter().enumerate() {
                    if m_rem[mi_idx] <= 1e-6 || t_rem[ti_idx] <= 1e-6 {
                        continue;
                    }
                    let m = &g[mj];
                    if !compatible(t, m) {
                        continue;
                    }
                    let tp = folded_price(m, t.outcome);
                    if exact_price && (tp - t.price).abs() > 1e-4 {
                        continue;
                    }
                    let alloc = t_rem[ti_idx].min(m_rem[mi_idx]);
                    if alloc <= 1e-6 {
                        continue;
                    }
                    t_rem[ti_idx] -= alloc;
                    m_rem[mi_idx] -= alloc;
                    if t.wallet == me {
                        out.push(Leg { cp: Some(m.wallet), buy: t.buy, outcome: t.outcome, size: alloc, price: tp, taker: true, ts: t.ts });
                    }
                    if m.wallet == me {
                        out.push(Leg { cp: Some(t.wallet), buy: m.buy, outcome: m.outcome, size: alloc, price: m.price, taker: false, ts: m.ts });
                    }
                }
            }
            if takers.len() <= 1 {
                break;
            }
        }
        for (ti_idx, &gi) in takers.iter().enumerate() {
            if t_rem[ti_idx] > 1e-4 && g[gi].wallet == me {
                let f = &g[gi];
                out.push(Leg { cp: None, buy: f.buy, outcome: f.outcome, size: t_rem[ti_idx], price: f.price, taker: true, ts: f.ts });
            }
        }
        for (mi_idx, &mj) in makers.iter().enumerate() {
            if m_rem[mi_idx] > 1e-4 && g[mj].wallet == me {
                let f = &g[mj];
                out.push(Leg { cp: None, buy: f.buy, outcome: f.outcome, size: m_rem[mi_idx], price: f.price, taker: false, ts: f.ts });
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
        let won = if l.buy { value > l.size * 0.5 } else { value < l.size * 0.5 };
        if won {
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

#[derive(Default)]
struct TimeBucket {
    shares: f64,
    usd: f64,
    value: f64,
    pnl: f64,
    win: f64,
    fills: u32,
    rounds: u32,
    last_round: usize,
}

impl TimeBucket {
    fn json(&self, id: usize) -> Value {
        json!({
            "id": id,
            "shares": r4(self.shares),
            "usd": r4(self.usd),
            "value": r4(self.value),
            "pnl": r4(self.pnl),
            "win": r4(self.win),
            "fills": self.fills,
            "rounds": self.rounds,
        })
    }
}

fn r1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// 按金额加权计算相对开盘时间(秒)的均值、中位数与 25%/75% 分位
fn weighted_stats(map: &HashMap<i64, f64>) -> (Option<f64>, Option<f64>, Option<f64>, Option<f64>) {
    let mut items: Vec<(i64, f64)> = map.iter().filter(|(_, &w)| w > 0.0 && w.is_finite()).map(|(&dt, &w)| (dt, w)).collect();
    if items.is_empty() {
        return (None, None, None, None);
    }
    items.sort_by_key(|(dt, _)| *dt);
    let total: f64 = items.iter().map(|(_, w)| *w).sum();
    if total <= 0.0 {
        return (None, None, None, None);
    }
    let avg = items.iter().map(|(dt, w)| (*dt as f64) * w).sum::<f64>() / total;
    let quant = |q: f64| -> f64 {
        let target = total * q;
        let mut acc = 0.0;
        for (dt, w) in &items {
            acc += *w;
            if acc >= target {
                return *dt as f64;
            }
        }
        items.last().unwrap().0 as f64
    };
    (Some(r1(avg)), Some(r1(quant(0.5))), Some(r1(quant(0.25))), Some(r1(quant(0.75))))
}

fn unweighted_stats(vals: &[i64]) -> (Option<f64>, Option<f64>) {
    if vals.is_empty() {
        return (None, None);
    }
    let mut sorted = vals.to_vec();
    sorted.sort_unstable();
    let avg = sorted.iter().map(|&x| x as f64).sum::<f64>() / (sorted.len() as f64);
    let mid = sorted.len() / 2;
    let med = if sorted.len() % 2 == 1 {
        sorted[mid] as f64
    } else {
        (sorted[mid - 1] as f64 + sorted[mid] as f64) / 2.0
    };
    (Some(r1(avg)), Some(r1(med)))
}

/// 地址 → (交易类型, 像到什么程度), 见 style.rs
pub type Styles = HashMap<String, (&'static str, &'static str)>;

/// 对手是哪类交易者(和排行榜的"类型"列同一个判断); 排行榜里没有它的是 unknown
fn kind_of(styles: &Styles, w: &str) -> &'static str {
    styles.get(w).map(|s| s.0).unwrap_or("unknown")
}

/// 一个地址在这些轮次里的对手方和按价位的盈亏。
/// `rounds`: 它参与过的轮次(含它这一轮的持仓、盈亏); `board`: 同一市场同一段日期的排行榜; `styles`: 排行榜上每个地址的交易类型
pub fn analyze(store: &Store, wallet: &str, rounds: &[(RoundRow, Pos, f64)], board: &[Agg], styles: &Styles, max_cps: usize) -> Result<Value> {
    let lite = max_cps == 0;
    let mut cps: HashMap<String, CpAgg> = HashMap::new();
    let mut lv: HashMap<(i64, bool, u8), LevelAgg> = HashMap::new();
    let mut lv_merged: HashMap<(i64, bool), LevelAgg> = HashMap::new();
    let mut tb: [TimeBucket; 6] = Default::default();
    let mut all_buys: HashMap<i64, f64> = HashMap::new();
    let mut live_buys: HashMap<i64, f64> = HashMap::new();
    let mut first_buys: Vec<i64> = Vec::new();
    let mut per_round = serde_json::Map::new();
    let mut durs: Vec<i64> = Vec::new();
    let (mut buy_usd, mut pre_usd, mut live_usd) = (0.0, 0.0, 0.0);
    let mut buy_fills: u32 = 0;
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
        let dur = (r.end_ts - r.start_ts).max(1);
        durs.push(dur);
        let Some(me) = t.index_of(wallet) else { continue };
        // 按逐笔买入成交统计精确买入点时间(相对开盘时刻, 金额加权)与 6 段时段分布
        let mut r_first: Option<i64> = None;
        let mut r_dt_w = 0.0;
        let mut r_w = 0.0;
        let mut r_mask: u8 = 0;
        for f in t.fills.iter().filter(|f| f.wallet == me && f.buy && f.size > 0.0) {
            let dt = f.ts - r.start_ts;
            let usd = f.size * f.price;
            let w = if usd > 0.0 { usd } else { f.size * 1e-6 };
            let val = f.size * if f.outcome == 0 { pay.0 } else { pay.1 };
            let fpnl = val - usd;
            let bi = if dt < 0 { 0 } else { (dt.saturating_mul(5) / dur).clamp(0, 4) as usize + 1 };
            r_mask |= 1u8 << bi;
            let b = &mut tb[bi];
            b.shares += f.size;
            b.usd += usd;
            b.value += val;
            b.pnl += fpnl;
            if val > f.size * 0.5 {
                b.win += f.size;
            }
            b.fills += 1;
            if b.last_round != round {
                b.rounds += 1;
                b.last_round = round;
            }
            buy_usd += usd;
            buy_fills += 1;
            *all_buys.entry(dt).or_default() += w;
            if dt < 0 {
                pre_usd += usd;
            } else {
                live_usd += usd;
                *live_buys.entry(dt).or_default() += w;
            }
            r_first = Some(r_first.map_or(dt, |cur| cur.min(dt)));
            r_dt_w += (dt as f64) * w;
            r_w += w;
        }
        if let Some(first) = r_first {
            first_buys.push(first);
            let avg = if r_w > 0.0 { (r_dt_w / r_w).round() as i64 } else { first };
            per_round.insert(r.slug.clone(), json!([first, avg, r_mask]));
        }
        for l in legs(&t, me) {
            let key = (((l.price * 1000.0).round() as i64), l.buy, l.outcome);
            lv.entry(key).or_default().add(&l, pay, round);
            lv_merged.entry((key.0, key.1)).or_default().add(&l, pay, round);
            if lite {
                if l.cp.is_none() {
                    unmatched += l.usd();
                }
                continue;
            }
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
    let (others_len, win, lose, vs, volume, self_vol, types, cps_json, wallet_name) = if lite {
        let wallet_name = store.names(&[wallet]).map_err(|e| format!("读缓存出错: {e}"))?.remove(wallet).unwrap_or_default();
        (0, 0, 0, 0.0, 0.0, 0.0, Vec::new(), Vec::new(), wallet_name)
    } else {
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
            let k = kind_of(styles, w);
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
        // 按十类的先后, 判断不了的放最后
        let order = |k: &str| crate::style::KINDS.iter().position(|x| x.0 == k).unwrap_or(99);
        types.sort_by_key(|t| order(t.0));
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
                    "kind": if w == wallet { "self" } else { kind_of(styles, w) },
                    "lv": styles.get(w.as_str()).map(|s| s.1),
                    "pnl": r4(a.pnl), "shares": r4(a.shares), "volume": r4(a.volume), "n": a.legs,
                    "taker": r4(a.taker), "buy": r4(a.buy), "sell": r4(a.sell), "rounds": a.rounds,
                    "first_ts": a.first_ts, "last_ts": a.last_ts,
                    "cp_pnl": b.map(|x| r4(x.pnl)), "cp_volume": b.map(|x| r4(x.volume)),
                })
            })
            .collect();
        let wallet_name = names.get(wallet).cloned().unwrap_or_default();
        (others.len(), win, lose, vs, volume, self_vol, types, cps_json, wallet_name)
    };
    let mut lv_list: Vec<(&(i64, bool, u8), &LevelAgg)> = lv.iter().collect();
    lv_list.sort_by_key(|(k, _)| (std::cmp::Reverse(k.1), k.0, k.2));
    let mut lm_list: Vec<(&(i64, bool), &LevelAgg)> = lv_merged.iter().collect();
    lm_list.sort_by_key(|(k, _)| (std::cmp::Reverse(k.1), k.0));
    let level_pnl: f64 = lm_list.iter().map(|(_, a)| a.pnl).sum();
    durs.sort_unstable();
    let round_secs = durs.get(durs.len() / 2).copied().unwrap_or(0);
    // 轮次长短不一(外汇周一那轮 72 小时、股指提前收盘、夏令时那天的日涨跌): 时段只能按每一轮自己的五分之一来说, 不能换算成固定的分钟
    let round_secs_mixed = durs.first() != durs.last();
    let (avg_dt, median_dt, p25_dt, p75_dt) = weighted_stats(&all_buys);
    let (live_avg_dt, live_median_dt, _, _) = weighted_stats(&live_buys);
    let (first_avg_dt, first_median_dt) = unweighted_stats(&first_buys);
    Ok(json!({
        "wallet": wallet,
        "name": wallet_name,
        "rounds": used,
        "missing": missing,
        "summary": {
            "cps": others_len, "win": win, "lose": lose, "vs_pnl": r4(vs), "net_pnl": r4(net), "fee": r4(fee),
            "level_pnl": r4(level_pnl), "volume": r4(volume), "self_volume": r4(self_vol), "unmatched": r4(unmatched),
        },
        "cps": cps_json,
        "types": types.iter().map(|t| json!({"kind": t.0, "n": t.1, "volume": r4(t.2), "pnl": r4(t.3), "win": t.4, "lose": t.5})).collect::<Vec<_>>(),
        "levels": lm_list.iter().map(|(k, a)| a.json(k.0, k.1, None)).collect::<Vec<_>>(),
        "levels_split": lv_list.iter().map(|(k, a)| a.json(k.0, k.1, Some(k.2))).collect::<Vec<_>>(),
        "timing": {
            "round_secs": round_secs,
            "round_secs_mixed": round_secs_mixed,
            "buy_usd": r4(buy_usd),
            "buy_fills": buy_fills,
            "buy_rounds": first_buys.len(),
            "avg_dt": avg_dt,
            "median_dt": median_dt,
            "p25_dt": p25_dt,
            "p75_dt": p75_dt,
            "first_avg_dt": first_avg_dt,
            "first_median_dt": first_median_dt,
            "pre_usd": r4(pre_usd),
            "live_usd": r4(live_usd),
            "live_avg_dt": live_avg_dt,
            "live_median_dt": live_median_dt,
            "buckets": tb.iter().enumerate().map(|(i, b)| b.json(i)).collect::<Vec<_>>(),
            "per_round": Value::Object(per_round),
        },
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
        let mut s = Styles::new();
        s.insert(A.to_string(), ("maker", "strong"));
        assert_eq!(kind_of(&s, A), "maker");
        assert_eq!(kind_of(&s, B), "unknown");
    }

    #[test]
    fn level_agg_buy_sell_and_tie_win_rates() {
        let leg = |buy: bool, size: f64, price: f64| Leg { cp: None, buy, outcome: 0, size, price, taker: true, ts: 100 };
        // 买入 Up @0.4 结算 Up 赢(1.0) -> 赢
        let mut agg = LevelAgg::default();
        agg.add(&leg(true, 10.0, 0.4), (1.0, 0.0), 1);
        assert_eq!(agg.win, 10.0);
        assert!((agg.pnl - 6.0).abs() < 1e-9);
        // 卖出 Up @0.6 结算 Up 输(0.0) -> 卖出赢了
        let mut sell_win = LevelAgg::default();
        sell_win.add(&leg(false, 10.0, 0.6), (0.0, 1.0), 1);
        assert_eq!(sell_win.win, 10.0);
        assert!((sell_win.pnl - 6.0).abs() < 1e-9);
        // 卖出 Up @0.6 结算 Up 赢(1.0) -> 卖出亏了, win 不加
        let mut sell_loss = LevelAgg::default();
        sell_loss.add(&leg(false, 10.0, 0.6), (1.0, 0.0), 2);
        assert_eq!(sell_loss.win, 0.0);
        assert!((sell_loss.pnl + 4.0).abs() < 1e-9);
        // 平局 0.5: value == 0.5 * size, 不算赢
        let mut tie = LevelAgg::default();
        tie.add(&leg(false, 10.0, 0.6), (0.5, 0.5), 3);
        assert_eq!(tie.win, 0.0);
        assert!((tie.pnl - 1.0).abs() < 1e-9);
    }

    #[test]
    fn legs_multi_taker_and_partial_unmatched() {
        // 同一个 tx 有两笔 taker, 其中 A 只匹配到 B 的 60 份, 剩余 40 份缺对手应吐出 cp=None
        let fills = vec![
            fill(A, true, 0, 100.0, 0.6, "tm", true),
            fill(C, true, 1, 20.0, 0.4, "tm", true),
            fill(B, true, 1, 60.0, 0.4, "tm", false),
            fill(C, false, 1, 20.0, 0.4, "tm", false),
        ];
        let refs: Vec<&Fill> = fills.iter().collect();
        let t = tape::decode(&tape::encode(&refs, 0), 0).unwrap();
        let ls = legs(&t, t.index_of(A).unwrap());
        let matched: f64 = ls.iter().filter(|l| l.cp.is_some()).map(|l| l.size).sum();
        let unmatched: f64 = ls.iter().filter(|l| l.cp.is_none()).map(|l| l.size).sum();
        assert!((matched - 60.0).abs() < 1e-9);
        assert!((unmatched - 40.0).abs() < 1e-9);
    }

    #[test]
    fn analyze_lite_mode_skips_cps() {
        let c = crate::clock::Clock::new("Asia/Shanghai").unwrap();
        let s = Store::memory(&c).unwrap();
        let ts = 1796613300;
        let slug = format!("btc-updown-5m-{ts}");
        s.upsert_rounds("btc-updown-5m", &[crate::api::Round {
            slug: slug.clone(), event_id: "1".into(), condition_id: "0x1".into(), title: "t".into(),
            start_ts: ts, end_ts: ts + 300, pay: Some((1.0, 0.0)), closed: true, fee_rate: 0.0, fee_exp: 1.0,
            volume: 10.0, token_up: "1".into(), token_down: "2".into(),
        }], &c).unwrap();
        let f1 = fill(A, true, 0, 10.0, 0.6, "t1", true);
        let f2 = fill(B, false, 0, 10.0, 0.6, "t1", false);
        let refs = [&f1, &f2];
        let blob = tape::encode(&refs, ts);
        let pos = crate::pnl::Pos { slug: slug.clone(), wallet: A.into(), buy_sh: [10.0, 0.0], buy_usd: [6.0, 0.0], ..Default::default() };
        s.save_round(&slug, (1.0, 0.0), &[pos], 2, &HashMap::new(), &blob).unwrap();
        let r = s.round(&slug).unwrap().unwrap();
        let p = s.round_positions(&slug).unwrap().pop().unwrap();
        let out = analyze(&s, A, &[(r, p.0, p.1)], &[], &Styles::new(), 0).unwrap();
        assert!(out["cps"].as_array().unwrap().is_empty());
        assert!(!out["levels"].as_array().unwrap().is_empty());
        assert_eq!(out["timing"]["buy_fills"].as_u64(), Some(1));
    }

    #[test]
    fn timing_buckets_follow_each_round_length() {
        // 外汇日涨跌: 平常一轮 24 小时, 周一那轮 72 小时。同样开盘后 +12 小时买入,
        // 24 小时那轮落在第 3 段(50%), 72 小时那轮落在第 1 段(16.7%)
        let c = crate::clock::Clock::new("Asia/Shanghai").unwrap();
        let s = Store::memory(&c).unwrap();
        // 周一那轮: 上周五 22:00 UTC 开盘, 周一 22:00 UTC 收盘
        let mon = 1797026400i64;
        let tue = mon + 3 * 86_400;
        let slug_mon = "eurusd-up-or-down-on-december-14-2026".to_string();
        let slug_tue = "eurusd-up-or-down-on-december-15-2026".to_string();
        let mk_round = |slug: &str, st: i64, len: i64| crate::api::Round {
            slug: slug.into(), event_id: st.to_string(), condition_id: format!("0x{st}"), title: "t".into(),
            start_ts: st, end_ts: st + len, pay: Some((1.0, 0.0)), closed: true, fee_rate: 0.0, fee_exp: 1.0,
            volume: 100.0, token_up: "1".into(), token_down: "2".into(),
        };
        s.upsert_rounds("eurusd-updown-1d", &[mk_round(&slug_mon, mon, 3 * 86_400), mk_round(&slug_tue, tue, 86_400)], &c).unwrap();
        let mk_fill = |w: &str, buy: bool, ts: i64, tx: &str, tk: bool| Fill {
            condition_id: "c".into(), slug: "s".into(), wallet: w.into(), buy, outcome: 0, size: 10.0, price: 0.5, ts, tx: tx.into(), taker: tk, name: String::new(),
        };
        for (slug, st) in [(&slug_mon, mon), (&slug_tue, tue)] {
            let fa = mk_fill(A, true, st + 12 * 3600, "t", true);
            let fb = mk_fill(B, false, st + 12 * 3600, "t", false);
            let blob = tape::encode(&[&fa, &fb], st);
            let pa = crate::pnl::Pos { slug: slug.clone(), wallet: A.into(), buy_sh: [10.0, 0.0], buy_usd: [5.0, 0.0], ..Default::default() };
            let pb = crate::pnl::Pos { slug: slug.clone(), wallet: B.into(), sell_sh: [10.0, 0.0], sell_usd: [5.0, 0.0], ..Default::default() };
            s.save_round(slug, (1.0, 0.0), &[pa, pb], 2, &HashMap::new(), &blob).unwrap();
        }
        let rs = s.wallet_rounds(A, &c.day_of(mon), &c.day_of(tue)).unwrap();
        assert_eq!(rs.len(), 2);
        let tm = &analyze(&s, A, &rs, &[], &Styles::new(), 0).unwrap()["timing"];
        assert_eq!(tm["round_secs_mixed"].as_bool(), Some(true));
        assert_eq!(tm["per_round"][&slug_mon][2].as_u64(), Some(1 << 1));
        assert_eq!(tm["per_round"][&slug_tue][2].as_u64(), Some(1 << 3));
        let bk = tm["buckets"].as_array().unwrap();
        assert!((bk[1]["usd"].as_f64().unwrap() - 5.0).abs() < 1e-6);
        assert!((bk[3]["usd"].as_f64().unwrap() - 5.0).abs() < 1e-6);
    }

    #[test]
    fn timing_stats_weighted_and_buckets() {
        let c = crate::clock::Clock::new("Asia/Shanghai").unwrap();
        let s = Store::memory(&c).unwrap();
        let ts1 = 1796613300i64;
        let ts2 = ts1 + 300;
        let slug1 = format!("btc-updown-5m-{ts1}");
        let slug2 = format!("btc-updown-5m-{ts2}");
        let mk_round = |slug: &str, st: i64, pay: (f64, f64)| crate::api::Round {
            slug: slug.into(), event_id: st.to_string(), condition_id: format!("0x{st}"), title: "t".into(),
            start_ts: st, end_ts: st + 300, pay: Some(pay), closed: true, fee_rate: 0.0, fee_exp: 1.0,
            volume: 100.0, token_up: "1".into(), token_down: "2".into(),
        };
        s.upsert_rounds("btc-updown-5m", &[mk_round(&slug1, ts1, (1.0, 0.0)), mk_round(&slug2, ts2, (0.0, 1.0))], &c).unwrap();
        let mk_fill = |w: &str, buy: bool, o: u8, sz: f64, pr: f64, ts: i64, tx: &str, tk: bool| Fill {
            condition_id: "c".into(), slug: "s".into(), wallet: w.into(), buy, outcome: o, size: sz, price: pr, ts, tx: tx.into(), taker: tk, name: String::new(),
        };
        // Round 1 (Up 赢): A 在开盘前 -60s 买 20 @0.5 ($10), 开盘后 +120s 买 60 @0.5 ($30)
        //   per_round[slug1]: first=-60, avg=(-60*10 + 120*30)/40 = +75
        let f1a = mk_fill(A, true, 0, 20.0, 0.5, ts1 - 60, "t1", false);
        let f1b = mk_fill(B, false, 0, 20.0, 0.5, ts1 - 60, "t1", true);
        let f2a = mk_fill(A, true, 0, 60.0, 0.5, ts1 + 120, "t2", true);
        let f2b = mk_fill(B, false, 0, 60.0, 0.5, ts1 + 120, "t2", false);
        let blob1 = tape::encode(&[&f1a, &f1b, &f2a, &f2b], ts1);
        let pos1a = crate::pnl::Pos { slug: slug1.clone(), wallet: A.into(), buy_sh: [80.0, 0.0], buy_usd: [40.0, 0.0], ..Default::default() };
        let pos1b = crate::pnl::Pos { slug: slug1.clone(), wallet: B.into(), sell_sh: [80.0, 0.0], sell_usd: [40.0, 0.0], ..Default::default() };
        s.save_round(&slug1, (1.0, 0.0), &[pos1a, pos1b], 4, &HashMap::new(), &blob1).unwrap();
        // Round 2 (Down 赢): A 在开盘后 +240s 买 Down 120 @0.5 ($60) -> 第 5 段 (4-5分)
        let f3a = mk_fill(A, true, 1, 120.0, 0.5, ts2 + 240, "t3", true);
        let f3b = mk_fill(B, false, 1, 120.0, 0.5, ts2 + 240, "t3", false);
        let blob2 = tape::encode(&[&f3a, &f3b], ts2);
        let pos2a = crate::pnl::Pos { slug: slug2.clone(), wallet: A.into(), buy_sh: [0.0, 120.0], buy_usd: [60.0, 0.0], ..Default::default() };
        let pos2b = crate::pnl::Pos { slug: slug2.clone(), wallet: B.into(), sell_sh: [0.0, 120.0], sell_usd: [60.0, 0.0], ..Default::default() };
        s.save_round(&slug2, (0.0, 1.0), &[pos2a, pos2b], 2, &HashMap::new(), &blob2).unwrap();

        let day = c.day_of(ts1);
        let rs_a = s.wallet_rounds(A, &day, &day).unwrap();
        let out_a = analyze(&s, A, &rs_a, &[], &Styles::new(), 0).unwrap();
        let tm = &out_a["timing"];
        // 总买入 $100: (-60*10 + 120*30 + 240*60)/100 = 174.0s
        assert_eq!(tm["round_secs"].as_i64(), Some(300));
        assert_eq!(tm["round_secs_mixed"].as_bool(), Some(false));
        assert_eq!(tm["buy_fills"].as_u64(), Some(3));
        assert_eq!(tm["buy_rounds"].as_u64(), Some(2));
        assert!((tm["buy_usd"].as_f64().unwrap() - 100.0).abs() < 1e-6);
        assert!((tm["avg_dt"].as_f64().unwrap() - 174.0).abs() < 0.2);
        assert!((tm["median_dt"].as_f64().unwrap() - 240.0).abs() < 0.2);
        assert!((tm["p25_dt"].as_f64().unwrap() - 120.0).abs() < 0.2);
        assert!((tm["p75_dt"].as_f64().unwrap() - 240.0).abs() < 0.2);
        // 盘中买入 $90: (120*30 + 240*60)/90 = 200.0s
        assert!((tm["pre_usd"].as_f64().unwrap() - 10.0).abs() < 1e-6);
        assert!((tm["live_usd"].as_f64().unwrap() - 90.0).abs() < 1e-6);
        assert!((tm["live_avg_dt"].as_f64().unwrap() - 200.0).abs() < 0.2);
        // 首笔买入: [-60, +240] -> 均值 90.0, 中位 90.0
        assert!((tm["first_avg_dt"].as_f64().unwrap() - 90.0).abs() < 0.2);
        assert!((tm["first_median_dt"].as_f64().unwrap() - 90.0).abs() < 0.2);
        // per_round: [first_dt, avg_dt, bucket_mask]
        // slug1: 盘前(bit 0=1) + 第3段(bit 3=8) => mask 9; slug2: 第5段(bit 5=32)
        assert_eq!(tm["per_round"][&slug1], json!([-60, 75, 9]));
        assert_eq!(tm["per_round"][&slug2], json!([240, 240, 32]));
        // buckets: 0(盘前)=$10, 3(2-3分, +120s)=$30, 5(4-5分, +240s)=$60
        let bk = tm["buckets"].as_array().unwrap();
        assert_eq!(bk.len(), 6);
        assert!((bk[0]["usd"].as_f64().unwrap() - 10.0).abs() < 1e-6);
        assert!((bk[3]["usd"].as_f64().unwrap() - 30.0).abs() < 1e-6);
        assert!((bk[5]["usd"].as_f64().unwrap() - 60.0).abs() < 1e-6);
        assert!((bk[5]["pnl"].as_f64().unwrap() - 60.0).abs() < 1e-6);

        // 只卖不买的地址 B: 买入统计应安全返回 0 / null
        let rs_b = s.wallet_rounds(B, &day, &day).unwrap();
        let out_b = analyze(&s, B, &rs_b, &[], &Styles::new(), 0).unwrap();
        assert_eq!(out_b["timing"]["buy_fills"].as_u64(), Some(0));
        assert!(out_b["timing"]["avg_dt"].is_null());
    }
}
