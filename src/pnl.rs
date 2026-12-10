//! 盈亏怎么算(每一轮、每个地址):
//!
//! ```text
//! 盈亏 = 卖出收到的钱 − 买入花的钱 + 结算时手里的 Up 份数 × Up 每份拿回的钱 + Down 份数 × Down 每份拿回的钱 − 手续费
//! ```
//!
//! - 成交里买卖两边都有(`taker_only=false`), 所以挂单(maker)和吃单(taker)的都算在内。
//! - 拆分(split, 花 1 刀得到 1 Up + 1 Down)、合并(merge)不在成交里, 但它们结算时正好值 1 刀, 不影响盈亏:
//!   只看成交, 份数可以是负的(先拆分再卖掉一边), 照样按结算价算, 结果和真实的现金流一致。
//! - 结算后赎回(redeem)就是把手里的份数换成钱, 已经按结算价算进去了。
//! - 手续费: Polymarket 只收吃单的, `份数 × 费率 × (价格 × (1 − 价格))^指数`, 费率按每一轮 Gamma 上写的(BTC 5 / 15 分钟是 0.05,
//!   别的加密涨跌是 0.01); 成交接口不直接给手续费, 这里是按公式估的。挂单返佣(maker rebate)按天另发, 不在这里。

use std::collections::HashMap;

use crate::api::Fill;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pos {
    pub slug: String,
    pub wallet: String,
    /// [Up, Down]
    pub buy_sh: [f64; 2],
    pub buy_usd: [f64; 2],
    pub sell_sh: [f64; 2],
    pub sell_usd: [f64; 2],
    pub taker_usd: f64,
    pub maker_usd: f64,
    pub fee: f64,
    pub fills: u32,
    pub first_ts: i64,
    pub last_ts: i64,
    /// 开盘前买入的金额(USDC; 判断"盘前预挂"用)
    pub buy_pre: f64,
    /// 最后两段(一轮按时间分 5 段, 5 分钟市场就是最后 2 分钟)买入的金额(判断"尾盘扫货"用)
    pub buy_late: f64,
    /// 开盘前成交的金额(USDC, 买卖都算): 吃单的、挂单的; taker_usd / maker_usd 里已经含着这一部分
    pub taker_pre: f64,
    pub maker_pre: f64,
}

impl Pos {
    pub fn net(&self, i: usize) -> f64 {
        self.buy_sh[i] - self.sell_sh[i]
    }
    pub fn cash(&self) -> f64 {
        self.sell_usd[0] + self.sell_usd[1] - self.buy_usd[0] - self.buy_usd[1]
    }
    pub fn volume(&self) -> f64 {
        self.taker_usd + self.maker_usd
    }
    /// 盘前成交额: 开盘前成交的那部分 volume(同一个口径: 挂单 + 吃单)
    pub fn pre_volume(&self) -> f64 {
        self.taker_pre + self.maker_pre
    }
    /// 结算后的盈亏(含估算的手续费)
    pub fn pnl(&self, pay: (f64, f64)) -> f64 {
        self.cash() + self.net(0) * pay.0 + self.net(1) * pay.1 - self.fee
    }
}

/// 一笔吃单的手续费(USDC)
pub fn taker_fee(size: f64, price: f64, rate: f64, exp: f64) -> f64 {
    if rate <= 0.0 || size <= 0.0 {
        return 0.0;
    }
    let p = price.clamp(0.0, 1.0);
    let base = p * (1.0 - p);
    let f = if exp == 1.0 { base } else { base.powf(exp) };
    size * rate * f
}

/// 一轮的基本信息(算盈亏要用的)
pub struct RoundInfo {
    pub slug: String,
    pub fee_rate: f64,
    pub fee_exp: f64,
    pub start_ts: i64,
    pub end_ts: i64,
}

impl RoundInfo {
    /// 从这一刻起算"最后两段"
    pub fn late_from(&self) -> i64 {
        self.start_ts + (self.end_ts - self.start_ts) * 3 / 5
    }
}

/// 把成交按 (轮次, 地址) 合起来; `rounds` 用 condition id 找轮次, 找不到的成交不要
pub fn aggregate(fills: &[Fill], rounds: &HashMap<String, RoundInfo>) -> Vec<Pos> {
    let mut map: HashMap<(&str, &str), Pos> = HashMap::new();
    for f in fills {
        let Some(info) = rounds.get(&f.condition_id) else { continue };
        let p = map.entry((info.slug.as_str(), f.wallet.as_str())).or_insert_with(|| Pos {
            slug: info.slug.clone(),
            wallet: f.wallet.clone(),
            first_ts: f.ts,
            last_ts: f.ts,
            ..Pos::default()
        });
        let i = f.outcome as usize & 1;
        let usd = f.size * f.price;
        // 开盘前成交的(盘前): 判断"盘前预挂"、算盘前成交额都按这一条
        let pre = f.ts < info.start_ts;
        if f.buy {
            p.buy_sh[i] += f.size;
            p.buy_usd[i] += usd;
            if pre {
                p.buy_pre += usd;
            } else if f.ts >= info.late_from() {
                p.buy_late += usd;
            }
        } else {
            p.sell_sh[i] += f.size;
            p.sell_usd[i] += usd;
        }
        if f.taker {
            p.taker_usd += usd;
            p.fee += taker_fee(f.size, f.price, info.fee_rate, info.fee_exp);
            if pre {
                p.taker_pre += usd;
            }
        } else {
            p.maker_usd += usd;
            if pre {
                p.maker_pre += usd;
            }
        }
        p.fills += 1;
        p.first_ts = p.first_ts.min(f.ts);
        p.last_ts = p.last_ts.max(f.ts);
    }
    let mut out: Vec<Pos> = map.into_values().collect();
    out.sort_by(|a, b| (a.slug.as_str(), a.wallet.as_str()).cmp(&(b.slug.as_str(), b.wallet.as_str())));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(wallet: &str, buy: bool, outcome: u8, size: f64, price: f64, taker: bool) -> Fill {
        Fill {
            condition_id: "0xc".into(),
            slug: "btc-updown-15m-1".into(),
            wallet: wallet.into(),
            buy,
            outcome,
            size,
            price,
            ts: 10,
            tx: "0x1".into(),
            taker,
            name: String::new(),
        }
    }

    fn rounds() -> HashMap<String, RoundInfo> {
        let mut m = HashMap::new();
        m.insert("0xc".into(), RoundInfo { slug: "btc-updown-15m-1".into(), fee_rate: 0.05, fee_exp: 1.0, start_ts: 0, end_ts: 900 });
        m
    }

    #[test]
    fn fee_table_matches_docs() {
        // 文档里 100 份的表: 0.50 → 1.25, 0.30 → 1.05, 0.05 → 0.2375(写作 0.24)
        assert!((taker_fee(100.0, 0.5, 0.05, 1.0) - 1.25).abs() < 1e-12);
        assert!((taker_fee(100.0, 0.3, 0.05, 1.0) - 1.05).abs() < 1e-12);
        assert!((taker_fee(100.0, 0.05, 0.01, 1.0) - 0.0475).abs() < 1e-12);
        assert_eq!(taker_fee(100.0, 0.5, 0.0, 1.0), 0.0);
    }

    #[test]
    fn transfer_is_zero_sum_before_fees() {
        // a 吃单买 10 Up @0.6, b 挂单卖出; Up 赢
        let fills = vec![fill("a", true, 0, 10.0, 0.6, true), fill("b", false, 0, 10.0, 0.6, false)];
        let pos = aggregate(&fills, &rounds());
        let a = pos.iter().find(|p| p.wallet == "a").unwrap();
        let b = pos.iter().find(|p| p.wallet == "b").unwrap();
        assert!((a.pnl((1.0, 0.0)) - (4.0 - 0.12)).abs() < 1e-9);
        assert!((b.pnl((1.0, 0.0)) + 4.0).abs() < 1e-9);
        assert_eq!(a.taker_usd, 6.0);
        assert_eq!(b.maker_usd, 6.0);
    }

    #[test]
    fn buy_phases() {
        // 开盘前买 1 份、开盘中间买 1 份、最后两段(900 秒的 540 秒以后)买 1 份
        let mut f = vec![fill("a", true, 0, 1.0, 0.5, true), fill("a", true, 0, 1.0, 0.5, true), fill("a", true, 1, 1.0, 0.9, true)];
        f[0].ts = -5;
        f[1].ts = 539;
        f[2].ts = 540;
        let pos = aggregate(&f, &rounds());
        assert_eq!((pos[0].buy_pre, pos[0].buy_late), (0.5, 0.9));
        // 盘前成交额只算开盘前那一笔
        assert_eq!((pos[0].taker_pre, pos[0].maker_pre, pos[0].pre_volume()), (0.5, 0.0, 0.5));
    }

    #[test]
    fn pre_volume_counts_both_sides() {
        // 开盘前: a 吃单买 10 份 @0.5(b 挂单卖出), 再挂单卖出 4 份 @0.6; 开盘后 a 又吃单买 2 份 @0.7
        let mut f = vec![
            fill("a", true, 0, 10.0, 0.5, true),
            fill("b", false, 0, 10.0, 0.5, false),
            fill("a", false, 0, 4.0, 0.6, false),
            fill("a", true, 0, 2.0, 0.7, true),
        ];
        f[0].ts = -30;
        f[1].ts = -30;
        f[2].ts = -1;
        f[3].ts = 0; // 正好开盘那一秒不算盘前
        let pos = aggregate(&f, &rounds());
        let a = pos.iter().find(|p| p.wallet == "a").unwrap();
        let b = pos.iter().find(|p| p.wallet == "b").unwrap();
        assert!((a.taker_pre - 5.0).abs() < 1e-9 && (a.maker_pre - 2.4).abs() < 1e-9);
        assert!((a.pre_volume() - 7.4).abs() < 1e-9);
        assert!((a.volume() - 8.8).abs() < 1e-9);
        assert_eq!((b.taker_pre, b.maker_pre), (0.0, 5.0));
        // 卖出不算进"开盘前买入"
        assert!((a.buy_pre - 5.0).abs() < 1e-9);
    }

    #[test]
    fn mint_match_is_zero_sum() {
        // 两个买单撮合成拆分: a 买 Up @0.4, b 买 Down @0.6, 各 10 份
        let fills = vec![fill("a", true, 0, 10.0, 0.4, false), fill("b", true, 1, 10.0, 0.6, false)];
        let pos = aggregate(&fills, &rounds());
        let total: f64 = pos.iter().map(|p| p.pnl((0.0, 1.0))).sum();
        assert!(total.abs() < 1e-9);
    }

    #[test]
    fn split_then_sell_is_exact() {
        // 拆分 10 份(不在成交里, 花 10 刀), 卖掉 10 Up @0.7; Down 赢: 真实盈亏 = −10 + 7 + 10 = 7
        let fills = vec![fill("a", false, 0, 10.0, 0.7, false)];
        let pos = aggregate(&fills, &rounds());
        assert!((pos[0].pnl((0.0, 1.0)) - 7.0).abs() < 1e-9);
        // Up 赢: 真实 = −10 + 7 + 0 = −3
        assert!((pos[0].pnl((1.0, 0.0)) + 3.0).abs() < 1e-9);
    }
}
