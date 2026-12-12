//! 地址的交易类型: 按一个地址在所选日期里的成交行为, 推断它像哪一类交易者(做市商、散户、尾盘扫货……)。
//!
//! 是从成交推断的, 不是平台给的身份。十类和门槛照着 Predict 版(Profit-and-loss 的\"地址的交易类型\"),
//! 从上往下一条条看, 第一条对上的就是它:
//! 盘前预挂 → 做市商 → 尾盘扫货 → 挂单押方向 → 套利 / 对冲 → 短线倒手 → 程序化押方向 → 大户 → 散户。
//! 排行榜的\"类型\"列、对手方的类型、地址页的\"交易类型\"卡片都用这里, 同一套数, 结论一定一样。

use std::collections::HashMap;

use serde_json::{json, Value};

use crate::report::r4;
use crate::store::Agg;

/// 十类按判断的先后: (代号, 名字, 是什么意思)
pub const KINDS: [(&str, &str, &str); 10] = [
    ("pre", "盘前预挂", "只挂单、只接开盘前的单, 开盘以后基本不再买; 那时还看不出这一轮的涨跌, 均买价一般在 0.50 上下, 赚亏主要看挂的价格够不够便宜"),
    ("maker", "做市商", "在 Up、Down 两边挂单等人来吃, 赚差价(和返佣), 不是在押方向; 照着它买没有意义"),
    ("sniper", "尾盘扫货", "临近收盘才买已经领先的一边: 押对的多、每次赚得少, 被反转一次要亏掉很多次的利润"),
    ("limit", "挂单押方向", "用挂单等更好的价格押一边"),
    ("arb", "套利", "两边份数一样的那部分, 不管涨跌都兑回 1, 是在锁利润"),
    ("hedge", "对冲", "两边都买但不便宜, 不是稳赚的套利"),
    ("flip", "短线倒手", "结算前卖掉, 做一轮里的价格波动"),
    ("bot", "程序化押方向", "一直在下单、押一边, 多半是程序在跑"),
    ("whale", "大户", "押方向的大户"),
    ("retail", "散户", "押一边、不追尾盘、不常倒手, 金额也不大"),
];

/// 十类各自怎么分(地址页\"十类是怎么分的\")
const RULES: [&str; 10] = [
    "买入额里开盘前成交的 ≥ 90%, 而且一笔主动吃单都没有(全是挂单成交)",
    "挂单占比 ≥ 60%, 而且 Up、Down 两边都有成交的轮次 ≥ 40%",
    "买入额里最后两段(一轮按时间分 5 段, 5 分钟市场就是最后 2 分钟)的 ≥ 60%, 而且均买价 ≥ 0.80",
    "挂单占比 ≥ 60%, 但两边都有成交的轮次不到 40%",
    "两边都有成交的轮次 ≥ 40%, 而且两边都买的轮次里, 过半的两边均价加起来不到 0.97",
    "两边都有成交的轮次 ≥ 40%, 两边均价加起来不到 0.97 的轮次没有过半",
    "中途卖出过的轮次 ≥ 50%, 而且卖出额 ≥ 买入额的一半",
    "至少 30 轮; 参与了 ≥ 50% 的轮次, 或者 ≥ 80% 的钟点里有成交(看的时段要有 12 个钟点以上)",
    "每轮买入 ≥ 200 USDC",
    "上面几类都对不上",
];

/// 名字; 不认识的(排行榜里找不到它)写\"没判断出来\"
pub fn name(kind: &str) -> &'static str {
    KINDS.iter().find(|k| k.0 == kind).map(|k| k.1).unwrap_or("没判断出来")
}

/// 门槛
pub mod th {
    pub const PRE: f64 = 0.9;
    pub const PURE_NEAR: f64 = 0.03;
    pub const MAKER: f64 = 0.6;
    pub const BOTH: f64 = 0.4;
    pub const LATE: f64 = 0.6;
    pub const HIGH: f64 = 0.8;
    // 两边均价加起来不到 0.97 的门槛写在 store.rs 汇总的 SQL 里(pair_low)
    pub const PAIR_SHARE: f64 = 0.5;
    pub const SOLD: f64 = 0.5;
    pub const RESELL: f64 = 0.5;
    pub const BUSY: f64 = 0.5;
    pub const ALL_DAY: f64 = 0.8;
    pub const BOT_ROUNDS: i64 = 30;
    pub const WIDE_HOURS: i64 = 12;
    pub const BIG: f64 = 200.0;
    pub const EARLY: f64 = 0.5;
    pub const FEW: i64 = 10;
    pub const ENOUGH: i64 = 30;
}

/// 一个市场在所选日期里每天的 (统计好的轮数, 这些轮次开盘落在几个钟点里), 见 `Store::day_hours`
pub type DayHours = HashMap<String, (i64, i64)>;

/// 判断要用的数
#[derive(Debug, Clone, Default)]
pub struct Metrics {
    pub rounds: i64,
    /// 有成交的天数, 那几天里统计好的轮数
    pub days: i64,
    pub settled: i64,
    /// 参与了它有成交的那几天里多少轮
    pub part: Option<f64>,
    /// 有成交的钟点 / 那几天里有轮次开盘的钟点
    pub hours: i64,
    pub open_hours: i64,
    pub all_day: Option<f64>,
    pub maker: Option<f64>,
    /// 主动吃单额(USDC)和占成交额多少、有主动吃单的轮数
    pub taker: f64,
    pub taker_share: Option<f64>,
    pub taker_rounds: i64,
    pub both: Option<f64>,
    pub late: Option<f64>,
    pub avg: Option<f64>,
    pub pairs: i64,
    pub pair_low: i64,
    pub pair: Option<f64>,
    pub sold: Option<f64>,
    pub resell: Option<f64>,
    pub early: Option<f64>,
    /// 每轮买入(USDC)
    pub stake: Option<f64>,
}

fn ratio(a: f64, b: f64) -> Option<f64> {
    if b > 0.0 {
        Some(a / b)
    } else {
        None
    }
}

pub fn metrics(a: &Agg, days: &DayHours) -> Metrics {
    let n = a.rounds;
    let (mut active, mut settled, mut open) = (0, 0, 0);
    for d in a.days.split(',').filter(|d| !d.is_empty()) {
        if let Some((s, h)) = days.get(d) {
            active += 1;
            settled += s;
            open += h;
        }
    }
    let taker = if a.taker_rounds > 0 { a.taker.max(0.0) } else { 0.0 };
    let nf = n as f64;
    Metrics {
        rounds: n,
        days: active,
        settled,
        part: ratio(nf, settled as f64).map(|x| x.min(1.0)),
        hours: a.active_hours,
        open_hours: open,
        all_day: ratio(a.active_hours as f64, open as f64).map(|x| x.min(1.0)),
        maker: ratio(a.maker, a.volume).map(|x| x.clamp(0.0, 1.0)),
        taker,
        taker_share: ratio(taker, a.volume).map(|x| x.clamp(0.0, 1.0)),
        taker_rounds: a.taker_rounds,
        both: ratio(a.both_rounds as f64, nf),
        late: ratio(a.buy_late, a.buy),
        avg: ratio(a.buy, a.buy_sh),
        pairs: a.pair_rounds,
        pair_low: a.pair_low,
        pair: ratio(a.pair_low as f64, a.pair_rounds as f64),
        sold: ratio(a.sold_rounds as f64, nf),
        resell: if a.buy > 0.0 {
            Some(a.sell / a.buy)
        } else if a.sell > 0.0 {
            Some(f64::INFINITY)
        } else {
            None
        },
        early: ratio(a.buy_pre, a.buy),
        stake: ratio(a.buy, nf),
    }
}

/// 一条检查: 够不够门槛(pass), 离门槛近不近(near: 换一天很可能就落到另一边)
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Check {
    pub pass: bool,
    pub near: bool,
}

fn meets(v: Option<f64>, edge: f64, near: f64) -> Check {
    match v {
        Some(x) if x.is_finite() => Check { pass: x >= edge, near: (x - edge).abs() < near },
        _ => Check::default(),
    }
}

/// 十二条检查, 顺序即 CHECKS
const PRE: usize = 0;
const PURE: usize = 1;
const MAKER: usize = 2;
const BOTH: usize = 3;
const LATE: usize = 4;
const HIGH: usize = 5;
const PAIR: usize = 6;
const SOLD: usize = 7;
const RESELL: usize = 8;
const BUSY: usize = 9;
const ALL_DAY: usize = 10;
const BIG: usize = 11;
const CHECK_KEYS: [&str; 12] = ["pre", "pure", "maker", "both", "late", "high", "pair", "sold", "resell", "busy", "allDay", "big"];

fn checks(m: &Metrics) -> [Check; 12] {
    let bot = m.rounds >= th::BOT_ROUNDS;
    let wide = m.open_hours >= th::WIDE_HOURS;
    let mut c = [Check::default(); 12];
    c[PRE] = meets(m.early, th::PRE, 0.05);
    // 一笔主动吃单都没有; 有一点(不到成交额的 3%)的算接近
    c[PURE] = Check { pass: m.taker_rounds == 0 && m.rounds > 0, near: m.taker_rounds > 0 && m.taker_share.map(|x| x < th::PURE_NEAR).unwrap_or(false) };
    c[MAKER] = meets(m.maker, th::MAKER, 0.08);
    c[BOTH] = meets(m.both, th::BOTH, 0.08);
    c[LATE] = meets(m.late, th::LATE, 0.08);
    c[HIGH] = meets(m.avg, th::HIGH, 0.05);
    c[PAIR] = match m.pair {
        Some(x) => Check { pass: x > th::PAIR_SHARE, near: (x - th::PAIR_SHARE).abs() < 0.08 },
        None => Check::default(),
    };
    c[SOLD] = meets(m.sold, th::SOLD, 0.08);
    c[RESELL] = meets(m.resell, th::RESELL, 0.08);
    c[BUSY] = if bot { meets(m.part, th::BUSY, 0.08) } else { Check::default() };
    c[ALL_DAY] = if bot && wide { meets(m.all_day, th::ALL_DAY, 0.08) } else { Check::default() };
    c[BIG] = meets(m.stake, th::BIG, th::BIG * 0.2);
    c
}

fn kind_of(p: &[bool; 12]) -> &'static str {
    if p[PRE] && p[PURE] {
        "pre"
    } else if p[MAKER] && p[BOTH] {
        "maker"
    } else if p[LATE] && p[HIGH] {
        "sniper"
    } else if p[MAKER] {
        "limit"
    } else if p[BOTH] {
        if p[PAIR] {
            "arb"
        } else {
            "hedge"
        }
    } else if p[SOLD] && p[RESELL] {
        "flip"
    } else if p[BUSY] || p[ALL_DAY] {
        "bot"
    } else if p[BIG] {
        "whale"
    } else {
        "retail"
    }
}

/// 决定它是这一类的那几条
fn decisive(kind: &str) -> &'static [usize] {
    match kind {
        "pre" => &[PRE, PURE],
        "maker" => &[MAKER, BOTH],
        "sniper" => &[LATE, HIGH],
        "limit" => &[MAKER],
        "arb" => &[BOTH, PAIR],
        "hedge" => &[BOTH, PAIR],
        "flip" => &[SOLD, RESELL],
        "bot" => &[BUSY, ALL_DAY],
        "whale" => &[BIG],
        _ => &[],
    }
}

#[derive(Debug, Clone)]
pub struct Style {
    pub kind: &'static str,
    /// strong 很像 / fair 比较像 / weak 轮数太少, 仅供参考
    pub level: &'static str,
    pub checks: [Check; 12],
    /// 离门槛近的检查换到另一边会是哪一类: (类, 是哪几条检查)
    pub also: Vec<(&'static str, Vec<usize>)>,
    /// 附加的标签: allDay 全天在线 / big 大资金 / early 开盘前下单
    pub tags: Vec<&'static str>,
}

pub fn classify(m: &Metrics) -> Style {
    let c = checks(m);
    let mut pass = [false; 12];
    for (i, x) in c.iter().enumerate() {
        pass[i] = x.pass;
    }
    let kind = kind_of(&pass);
    let mut also: Vec<(&'static str, Vec<usize>)> = Vec::new();
    for (i, x) in c.iter().enumerate() {
        if !x.near {
            continue;
        }
        let mut flipped = pass;
        flipped[i] = !pass[i];
        let other = kind_of(&flipped);
        if other == kind {
            continue;
        }
        match also.iter_mut().find(|a| a.0 == other) {
            Some(a) => a.1.push(i),
            None => also.push((other, vec![i])),
        }
    }
    let level = if m.rounds < th::FEW {
        "weak"
    } else if !also.is_empty() || m.rounds < th::ENOUGH {
        "fair"
    } else {
        "strong"
    };
    let mut tags = Vec::new();
    if kind != "bot" && (pass[BUSY] || pass[ALL_DAY]) {
        tags.push("allDay");
    }
    if kind != "whale" && pass[BIG] {
        tags.push("big");
    }
    if kind != "pre" && m.early.map(|x| x >= th::EARLY).unwrap_or(false) {
        tags.push("early");
    }
    Style { kind, level, checks: c, also, tags }
}

/// 排行榜每个地址的类型: 地址 → (类, 像到什么程度)
pub fn of_board(board: &[Agg], days: &DayHours) -> HashMap<String, (&'static str, &'static str)> {
    board
        .iter()
        .map(|a| {
            let s = classify(&metrics(a, days));
            (a.wallet.clone(), (s.kind, s.level))
        })
        .collect()
}

fn pct(x: Option<f64>) -> String {
    match x {
        None => "–".into(),
        Some(v) if v.is_infinite() => "只卖没买".into(),
        Some(v) if v > 0.0 && v < 0.005 => "<1%".into(),
        Some(v) => format!("{:.0}%", v * 100.0),
    }
}

fn money(x: f64) -> String {
    if x.abs() >= 1000.0 {
        let s = format!("{:.0}", x.abs());
        let mut out = String::new();
        for (i, ch) in s.chars().enumerate() {
            if i > 0 && (s.len() - i) % 3 == 0 {
                out.push(',');
            }
            out.push(ch);
        }
        format!("{}{out}", if x < 0.0 { "-" } else { "" })
    } else {
        format!("{x:.2}")
    }
}

/// 每条检查: (看什么, 它的数, 怎么算)
fn check_rows(m: &Metrics) -> [(&'static str, String, String); 12] {
    [
        ("买入额里开盘前成交的", pct(m.early), "≥ 90% 算盘前".into()),
        (
            "主动吃单",
            if m.taker_rounds == 0 {
                if m.rounds > 0 { "一笔都没有".into() } else { "–".into() }
            } else {
                format!("{} USDC({}), {} 轮里有", money(m.taker), pct(m.taker_share), m.taker_rounds)
            },
            "盘前预挂要一笔都没有".into(),
        ),
        ("挂单占比(挂单成交额 / 成交额)", pct(m.maker), "≥ 60% 算挂单为主".into()),
        ("Up、Down 两边都有成交的轮次", pct(m.both), "≥ 40% 算两边都做".into()),
        ("买入额里最后两段(一轮分 5 段)的", pct(m.late), "≥ 60% 算尾盘".into()),
        ("均买价", m.avg.map(|x| format!("{x:.3}")).unwrap_or_else(|| "–".into()), "≥ 0.80 算买领先的一边".into()),
        (
            "两边都买的轮次里, 两边均价加起来不到 0.97 的",
            if m.pairs > 0 { format!("{}({} / {} 轮)", pct(m.pair), m.pair_low, m.pairs) } else { "没有两边都买的轮次".into() },
            "过半算套利, 否则算对冲".into(),
        ),
        ("中途卖出过的轮次", pct(m.sold), "≥ 50% ...".into()),
        ("卖出额 / 买入额", pct(m.resell), "... 而且 ≥ 50% 算短线倒手".into()),
        (
            "参与的轮次(只算它有成交的那几天)",
            if m.settled > 0 { format!("{}({} / {} 轮)", pct(m.part), m.rounds, m.settled) } else { "–".into() },
            format!("至少 {} 轮, ≥ 50% 算一直在下单", th::BOT_ROUNDS),
        ),
        (
            "有成交的钟点",
            if m.open_hours > 0 { format!("{}({} / {} 个)", pct(m.all_day), m.hours, m.open_hours) } else { "–".into() },
            format!("至少 {} 轮、看的时段 {} 个钟点以上, ≥ 80% 算全天在线", th::BOT_ROUNDS, th::WIDE_HOURS),
        ),
        ("每轮买入", m.stake.map(|x| format!("{} USDC", money(x))).unwrap_or_else(|| "–".into()), "≥ 200 USDC 算大资金".into()),
    ]
}

fn tag_json(t: &str) -> Value {
    let (name, tip) = match t {
        "allDay" => ("全天在线", "一直在下单(参与了一半以上的轮次, 或者八成以上的钟点里有成交), 但算成了别的类"),
        "big" => ("大资金", "每轮买入 200 USDC 以上, 但不是大户"),
        _ => ("开盘前下单", "买入额一半以上在开盘前, 但不是盘前预挂(不到 90%, 或者主动吃过单)"),
    };
    json!({"key": t, "name": name, "tip": tip})
}

/// 地址页\"交易类型\"卡片要的全部内容
pub fn detail(m: &Metrics, s: &Style) -> Value {
    let rows = check_rows(m);
    let key = decisive(s.kind);
    let checks: Vec<Value> = rows
        .iter()
        .enumerate()
        .map(|(i, (label, value, rule))| {
            json!({
                "key": CHECK_KEYS[i], "label": label, "value": value, "rule": rule,
                "pass": s.checks[i].pass, "near": s.checks[i].near, "decisive": key.contains(&i),
            })
        })
        .collect();
    let level_text = match s.level {
        "strong" => "很像".to_string(),
        "fair" => "比较像".to_string(),
        _ => format!("只有 {} 轮, 仅供参考", m.rounds),
    };
    let meaning = KINDS.iter().find(|k| k.0 == s.kind).map(|k| k.2).unwrap_or("");
    json!({
        "kind": s.kind,
        "name": name(s.kind),
        "level": s.level,
        "level_text": level_text,
        "meaning": meaning,
        "tags": s.tags.iter().map(|t| tag_json(t)).collect::<Vec<_>>(),
        "also": s.also.iter().map(|(k, idx)| json!({
            "kind": k, "name": name(k),
            "because": idx.iter().map(|i| rows[*i].0).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "checks": checks,
        "metrics": {
            "rounds": m.rounds, "days": m.days, "settled": m.settled, "hours": m.hours, "open_hours": m.open_hours,
            "maker": m.maker.map(r4), "both": m.both.map(r4), "late": m.late.map(r4), "avg": m.avg.map(r4),
            "early": m.early.map(r4), "stake": m.stake.map(r4), "taker": r4(m.taker), "taker_rounds": m.taker_rounds,
        },
    })
}

/// 十类的名字、怎么分、是什么意思(/api/meta 带给页面)
pub fn kinds_json() -> Value {
    Value::Array(
        KINDS
            .iter()
            .zip(RULES.iter())
            .map(|((k, n, d), r)| json!({"kind": k, "name": n, "rule": r, "meaning": d}))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agg() -> Agg {
        Agg { wallet: "0xa".into(), rounds: 50, volume: 1000.0, buy: 1000.0, buy_sh: 2000.0, taker: 1000.0, taker_rounds: 50, days: "2026-12-07".into(), active_hours: 5, ..Agg::default() }
    }

    fn day() -> DayHours {
        let mut d = HashMap::new();
        d.insert("2026-12-07".to_string(), (288, 24));
        d
    }

    fn kind(a: &Agg) -> &'static str {
        classify(&metrics(a, &day())).kind
    }

    #[test]
    fn retail_by_default() {
        assert_eq!(kind(&agg()), "retail");
        let few = Agg { rounds: 5, ..agg() };
        assert_eq!(classify(&metrics(&few, &day())).level, "weak");
    }

    #[test]
    fn maker_and_pre() {
        // 全是挂单, 两边都做一半轮次: 做市商
        let a = Agg { taker: 0.0, taker_rounds: 0, maker: 1000.0, both_rounds: 25, ..agg() };
        assert_eq!(kind(&a), "maker");
        // 再加上买入几乎全在开盘前: 盘前预挂
        let b = Agg { buy_pre: 950.0, ..a.clone() };
        assert_eq!(kind(&b), "pre");
        // 吃过一轮单就不是盘前预挂了
        let c = Agg { taker: 1.0, taker_rounds: 1, ..b.clone() };
        assert_eq!(kind(&c), "maker");
        let s = classify(&metrics(&c, &day()));
        assert!(s.also.iter().any(|x| x.0 == "pre"), "差一点就是盘前预挂: {:?}", s.also);
        assert!(s.tags.contains(&"early"));
    }

    #[test]
    fn sniper_arb_hedge_flip_bot_whale() {
        assert_eq!(kind(&Agg { buy_late: 700.0, buy_sh: 1150.0, ..agg() }), "sniper");
        assert_eq!(kind(&Agg { both_rounds: 30, pair_rounds: 30, pair_low: 20, ..agg() }), "arb");
        assert_eq!(kind(&Agg { both_rounds: 30, pair_rounds: 30, pair_low: 5, ..agg() }), "hedge");
        assert_eq!(kind(&Agg { sold_rounds: 30, sell: 600.0, ..agg() }), "flip");
        assert_eq!(kind(&Agg { rounds: 200, ..agg() }), "bot");
        assert_eq!(kind(&Agg { rounds: 29, active_hours: 24, ..agg() }), "retail");
        assert_eq!(kind(&Agg { rounds: 30, active_hours: 22, ..agg() }), "bot");
        assert_eq!(kind(&Agg { buy: 20_000.0, buy_sh: 40_000.0, ..agg() }), "whale");
    }

    #[test]
    fn names_and_money() {
        assert_eq!(name("maker"), "做市商");
        assert_eq!(name("?"), "没判断出来");
        assert_eq!(money(1234567.0), "1,234,567");
        assert_eq!(money(-1234.0), "-1,234");
        assert_eq!(pct(Some(0.001)), "<1%");
    }

    #[test]
    fn micro_taker_and_split_sell_only() {
        // 极小额纯吃单: 挂单占比不得为负, 吃单占比不得超 100%
        let dust = Agg {
            wallet: "0xd".into(),
            rounds: 1,
            volume: 1e-7,
            buy: 1e-7,
            buy_sh: 1.0,
            maker: 0.0,
            taker: 1e-7,
            taker_rounds: 1,
            days: "2026-12-07".into(),
            active_hours: 1,
            ..Agg::default()
        };
        let md = metrics(&dust, &day());
        assert_eq!(md.maker, Some(0.0));
        assert_eq!(md.taker_share, Some(1.0));

        // 纯 Split+Sell(只卖没买): resell=∞ 不应误判为短线倒手 flip
        let split_sell = Agg {
            wallet: "0xs".into(),
            rounds: 40,
            volume: 500.0,
            buy: 0.0,
            buy_sh: 0.0,
            sell: 500.0,
            sold_rounds: 40,
            maker: 0.0,
            taker: 500.0,
            taker_rounds: 40,
            days: "2026-12-07".into(),
            active_hours: 4,
            ..Agg::default()
        };
        let ms = metrics(&split_sell, &day());
        assert!(ms.resell.unwrap().is_infinite());
        assert_eq!(pct(ms.resell), "只卖没买");
        assert_ne!(classify(&ms).kind, "flip");
    }
}
