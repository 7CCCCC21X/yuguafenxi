//! 核对一轮的成交: 拉下来的全不全、对不对。对不上的不能当成"统计好了"。
//!
//! 依据(在真实缓存的 1.4 万轮、94 万条成交上全部成立):
//! - 同一个交易哈希里, 吃单的和挂单的都有, 两边份数相等 —— 少拉一行、吃单标记没对上, 这里就不平;
//! - 一轮里所有人的现金和份数正好抵掉: 不管 Up 赢还是 Down 赢, 总盈亏(不算手续费)都是 0 —— 价格错了, 这里就不平;
//! - Gamma 给的成交额就是吃单那边的份数。它比拉到的多, 说明整笔撮合漏了(比拉到的少只是它还没更新)。

use std::collections::HashMap;

use crate::api::Fill;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Audit {
    /// 吃单那边一共多少份
    pub taker_sh: f64,
    /// 哪里没对上(空 = 都对上了)
    pub flaw: String,
}

impl Audit {
    pub fn ok(&self) -> bool {
        self.flaw.is_empty()
    }
    /// 再记一处没对上的
    pub fn add(&mut self, what: &str) {
        if !self.flaw.is_empty() {
            self.flaw.push_str(", ");
        }
        self.flaw.push_str(what);
    }
}

/// 真实数据里一笔撮合两边最多差 0.0096 份, 一轮合计最多差成交份数的十万分之二: 这里各留几倍余量
fn off(a: f64, b: f64) -> bool {
    (a - b).abs() > 0.05 + a.abs().max(b.abs()) * 1e-4
}

/// 平台记的份数比拉到的多出来的, 是不是多到说明漏了成交
pub fn short_of(volume: f64, taker_sh: f64) -> bool {
    volume > taker_sh && off(volume, taker_sh)
}

pub fn short_text(volume: f64, taker_sh: f64) -> String {
    format!("Polymarket 记着成交 {volume:.2} 份, 只拉到 {taker_sh:.2} 份")
}

/// `fills` 是一轮的全部成交(两边都有), `volume` 是 Gamma 给的成交额(没给是 0), `lost` 是解不出来、没算进来的行数
pub fn check(fills: &[&Fill], volume: f64, lost: usize) -> Audit {
    #[derive(Default)]
    struct Match {
        takers: u32,
        makers: u32,
        taker_sh: f64,
        maker_sh: f64,
    }
    let mut by_tx: HashMap<&str, Match> = HashMap::new();
    // 全部地址合起来: Up 赢、Down 赢时的总盈亏(不算手续费)
    let mut if_won = [0.0f64; 2];
    let mut taker_sh = 0.0;
    for f in fills {
        let m = by_tx.entry(f.tx.as_str()).or_default();
        if f.taker {
            m.takers += 1;
            m.taker_sh += f.size;
            taker_sh += f.size;
        } else {
            m.makers += 1;
            m.maker_sh += f.size;
        }
        let sign = if f.buy { 1.0 } else { -1.0 };
        for (i, x) in if_won.iter_mut().enumerate() {
            *x += sign * f.size * ((f.outcome as usize == i) as u8 as f64 - f.price);
        }
    }
    let count = |f: &dyn Fn(&Match) -> bool| by_tx.values().filter(|m| f(m)).count();
    let no_taker = count(&|m| m.takers == 0);
    let no_maker = count(&|m| m.makers == 0);
    let uneven = count(&|m| m.takers > 0 && m.makers > 0 && off(m.taker_sh, m.maker_sh));
    let gap = if_won[0].abs().max(if_won[1].abs());
    let mut flaws = Vec::new();
    if lost > 0 {
        flaws.push(format!("有 {lost} 行成交解不出来"));
    }
    if no_taker > 0 {
        flaws.push(format!("{no_taker} 笔撮合缺吃单方"));
    }
    if no_maker > 0 {
        flaws.push(format!("{no_maker} 笔撮合缺挂单方"));
    }
    if uneven > 0 {
        flaws.push(format!("{uneven} 笔撮合两边份数对不上"));
    }
    if flaws.is_empty() && gap > 0.05 + taker_sh * 1e-4 {
        flaws.push(format!("所有人的盈亏加起来差 {gap:.2} USDC"));
    }
    if short_of(volume, taker_sh) {
        flaws.push(short_text(volume, taker_sh));
    }
    Audit { taker_sh, flaw: flaws.join(", ") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(tx: &str, w: &str, taker: bool, buy: bool, outcome: u8, size: f64, price: f64) -> Fill {
        Fill { condition_id: "0xc".into(), slug: "s".into(), wallet: w.into(), buy, outcome, size, price, ts: 1, tx: tx.into(), taker, name: String::new() }
    }

    fn sample() -> Vec<Fill> {
        vec![
            // 吃单买 100 Up @0.6: 一个挂单方卖 40 Up @0.6, 另一个挂单方买 60 Down @0.4(凑成一对铸出来的)
            fill("t1", "a", true, true, 0, 100.0, 0.6),
            fill("t1", "b", false, false, 0, 40.0, 0.6),
            fill("t1", "c", false, true, 1, 60.0, 0.4),
            // 吃单卖 50 Down @0.3, 挂单方买 50 Down @0.3
            fill("t2", "a", true, false, 1, 50.0, 0.3),
            fill("t2", "b", false, true, 1, 50.0, 0.3),
        ]
    }

    fn run(fills: &[Fill], volume: f64, lost: usize) -> Audit {
        check(&fills.iter().collect::<Vec<_>>(), volume, lost)
    }

    #[test]
    fn whole_rounds_add_up() {
        assert_eq!(run(&sample(), 150.0, 0), Audit { taker_sh: 150.0, flaw: String::new() });
        // Gamma 没给成交额、还没更新(偏小), 不算不对
        assert_eq!(run(&sample(), 0.0, 0).flaw, "");
        assert_eq!(run(&sample(), 100.0, 0).flaw, "");
        assert_eq!(run(&[], 0.0, 0), Audit::default());
    }

    #[test]
    fn missing_or_wrong_rows_are_caught() {
        for i in 0..5 {
            let mut f = sample();
            f.remove(i);
            assert_ne!(run(&f, 0.0, 0).flaw, "", "少了第 {i} 行没看出来");
            // 吃单标记没对上
            let mut f = sample();
            f[i].taker = !f[i].taker;
            assert_ne!(run(&f, 0.0, 0).flaw, "", "第 {i} 行吃单标记反了没看出来");
            // 价格、买卖方向、哪一边错了
            let mut f = sample();
            f[i].price = 0.0;
            assert_ne!(run(&f, 0.0, 0).flaw, "", "第 {i} 行价格错了没看出来");
            let mut f = sample();
            f[i].buy = !f[i].buy;
            assert_ne!(run(&f, 0.0, 0).flaw, "", "第 {i} 行方向错了没看出来");
            // 同一行来了两遍
            let mut f = sample();
            f.push(sample().remove(i));
            assert_ne!(run(&f, 0.0, 0).flaw, "", "第 {i} 行重复了没看出来");
        }
        // 整笔撮合都没拉到: 两边还是平的, 靠 Gamma 的成交额看出来
        let part: Vec<Fill> = sample().into_iter().filter(|f| f.tx == "t1").collect();
        assert_eq!(run(&part, 0.0, 0).flaw, "");
        assert_eq!(run(&part, 150.0, 0).flaw, "Polymarket 记着成交 150.00 份, 只拉到 100.00 份");
        // 一笔也没拉到
        assert_eq!(run(&[], 150.0, 0).flaw, "Polymarket 记着成交 150.00 份, 只拉到 0.00 份");
        assert_eq!(run(&sample(), 150.0, 2).flaw, "有 2 行成交解不出来");
    }

    #[test]
    fn rounding_is_tolerated() {
        // 真实数据里见过的最大误差: 5.009616 对 5.0
        let mut f = sample();
        f[3].size = 50.009616;
        assert_eq!(run(&f, 150.0096, 0).flaw, "");
        assert!(!short_of(1000.0, 999.9) && short_of(1000.0, 999.0) && !short_of(10.0, 1000.0));
    }
}
