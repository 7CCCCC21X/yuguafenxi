//! 把缓存里的数据汇总成页面 / 命令行要的样子: 排行榜、全部市场、地址页、某一天的轮次、单轮复盘。

use std::collections::{BTreeMap, HashMap};

use serde_json::{json, Value};

use crate::api::Fill;
use crate::clock::Clock;
use crate::markets::{self, Market};
use crate::pnl::Pos;
use crate::store::{RoundRow, Store};

pub type Result<T> = std::result::Result<T, String>;

fn e(err: rusqlite::Error) -> String {
    format!("读缓存出错: {err}")
}

/// 保留 4 位小数(JSON 小一点)
pub fn r4(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    (x * 10_000.0).round() / 10_000.0 + 0.0 // + 0.0 把 -0 变成 0
}

/// 金额写成两位小数时的取法: 和网页上一样(先 4 位再 2 位, 正好一半的进上去), 导出、命令行、网页才不会差一分
pub fn cents(x: f64) -> f64 {
    (r4(x) * 100.0).round() / 100.0
}

/// 胜率写成文字: 取整, 但不到 100% 的不写成 100%(299 / 300 写 99.6%), 不是 0 的不写成 0%。和页面上的 fmt.pct 一样
pub fn win_pct(wins: i64, rounds: i64) -> String {
    if rounds <= 0 {
        return "-".into();
    }
    let p = wins as f64 * 100.0 / rounds as f64;
    match p {
        p if p > 0.0 && p < 0.05 => "<0.1%".into(),
        p if p > 0.0 && p < 1.0 => format!("{}%", (p * 10.0).round() / 10.0),
        p if p > 99.0 && p < 100.0 => format!("{}%", (p * 10.0).floor() / 10.0),
        p => format!("{}%", p.round()),
    }
}

pub fn winner_label(pay: Option<(f64, f64)>) -> Value {
    match pay {
        Some((u, d)) if u > d => json!("Up"),
        Some((u, d)) if d > u => json!("Down"),
        Some(_) => json!("平"),
        None => Value::Null,
    }
}

/// 一段时间里各个市场的轮次进度
pub fn progress(store: &Store, m: &Market, d1: &str, d2: &str, now: i64) -> Result<Value> {
    // 版本先读: 读到一半正好存进新成交时, 宁可版本旧一点(页面再刷一次), 不能数是旧的、版本是新的(页面就停在旧的了)
    let data = store.rev(Some(m.key), d1, d2).map_err(e)?;
    let mut days = Vec::new();
    let (mut total, mut resolved, mut fetched, mut ended) = (0, 0, 0, 0);
    let (mut last_fetched, mut last_resolved, mut flawed) = (0, 0, 0);
    for d in Clock::days_between(d1, d2) {
        let s = store.day_status(m.key, &d, now).map_err(e)?;
        total += s.total;
        resolved += s.resolved;
        fetched += s.fetched;
        ended += s.ended;
        last_fetched = last_fetched.max(s.last_fetched);
        last_resolved = last_resolved.max(s.last_resolved);
        flawed += s.flawed;
        days.push(json!({"day": d, "total": s.total, "resolved": s.resolved, "fetched": s.fetched, "ended": s.ended, "listed": s.listed_at > 0, "complete": s.complete}));
    }
    // stamp: 这个市场这段日期盈亏数据的版本, 变了页面才需要重画(别的市场、别的日期在同步不算); 还有几天没列过轮次也算进去
    // (列过了才知道是没有轮次, 还是还没查)。轮次复盘还列着没统计的、没对上的轮次, 多看三样: 一共几轮、结算了几轮、几轮没对上
    let unlisted = days.iter().filter(|d| d["listed"] == json!(false)).count();
    let rev = format!("{data}.{unlisted}");
    Ok(json!({
        "total": total, "resolved": resolved, "fetched": fetched, "ended": ended, "flawed": flawed, "days": days,
        "last_fetched": last_fetched, "last_resolved": last_resolved,
        "stamp": rev, "rounds_stamp": format!("{rev}.{total}.{resolved}.{flawed}"),
    }))
}

/// 进度写成一句话, 放在导出文件的第一行: 过后再看, 也知道当时统计到哪、全不全
pub fn progress_text(p: &Value, clock: &Clock) -> String {
    let n = |k: &str| p[k].as_i64().unwrap_or(0);
    let mut s = format!("已统计 {} / {} 轮", n("fetched"), n("total"));
    if n("fetched") > 0 {
        s += &format!("、到 {} 收盘的那一轮", clock.short(n("last_fetched")));
    }
    if n("resolved") > n("fetched") {
        s += &format!("、还差 {} 轮", n("resolved") - n("fetched"));
    }
    let unlisted = p["days"].as_array().map_or(0, |d| d.iter().filter(|x| x["listed"] == json!(false)).count());
    if unlisted > 0 {
        s += &format!("、还有 {unlisted} 天没列过轮次");
    }
    s
}

/// 这段日期还没统计完的: 几个市场、一共差几轮成交、差几天没列过轮次(地址页"各市场盈亏"、观察列表"全部市场"用)。
/// 没统计完时查不到成交, 不等于没成交。`first`: 最早会自动补到哪天(见 `Engine::first_day`), 再早的不会补, 不算在还差的里面
pub fn gaps(store: &Store, list: &[&'static Market], d1: &str, d2: &str, first: &str) -> Result<Value> {
    let d1 = d1.max(first);
    let sm: HashMap<String, i64> = store.market_summary(d1, d2).map_err(e)?.into_iter().map(|(m, _, resolved, fetched, _)| (m, resolved - fetched)).collect();
    let listed = store.listed_days_by_market(d1, d2).map_err(e)?;
    let all_days = Clock::days_between(d1, d2).len() as i64;
    let (mut markets, mut rounds, mut days) = (0, 0, 0);
    for m in list {
        let r = sm.get(m.key).copied().unwrap_or(0).max(0);
        let d = (all_days - listed.get(m.key).copied().unwrap_or(0)).max(0);
        markets += (r > 0 || d > 0) as i64;
        rounds += r;
        days += d;
    }
    Ok(json!({"markets": markets, "rounds": rounds, "days": days}))
}

/// 所有市场这段日期的数据指纹(全部市场、观察列表"全部市场"用): 盈亏数据的版本, 加上一共列过多少个(市场, 日子)。
/// 页面上写着"还有几个市场不完整": 最后才列完的市场要是没有轮次, 盈亏数据不会再变, 只看它的话页面就一直停在旧的
pub fn stamp_all(store: &Store, d1: &str, d2: &str) -> Result<String> {
    let listed: i64 = store.listed_days_by_market(d1, d2).map_err(e)?.values().sum();
    Ok(format!("{}.{listed}", store.rev(None, d1, d2).map_err(e)?))
}

/// 上面那个指纹里盈亏数据的版本(去掉最后一段): 合计只跟着它走, 又列完一个市场不用重新加一遍。
/// 从指纹里取, 不另外读一次: 两次读之间存进了新成交, 旧的合计就会配上新的指纹
pub fn data_rev(stamp: &str) -> &str {
    stamp.rsplit_once('.').map_or(stamp, |(rev, _)| rev)
}

/// 一轮的盈亏: 4 位小数; 小到会写成 0 的照原样给(页面按正负数赢了几轮、筛赢的轮次, 要和这里数的一样)
fn pnl4(x: f64) -> f64 {
    let r = r4(x);
    if r == 0.0 && x.is_finite() { x + 0.0 } else { r }
}

fn round_json(r: &RoundRow, p: &Pos, pnl: f64) -> Value {
    json!({
        "slug": r.slug,
        "market": r.market,
        "start_ts": r.start_ts,
        "end_ts": r.end_ts,
        "winner": winner_label(r.pay()),
        "up_buy": [r4(p.buy_sh[0]), r4(p.buy_usd[0])],
        "up_sell": [r4(p.sell_sh[0]), r4(p.sell_usd[0])],
        "down_buy": [r4(p.buy_sh[1]), r4(p.buy_usd[1])],
        "down_sell": [r4(p.sell_sh[1]), r4(p.sell_usd[1])],
        "up_net": r4(p.net(0)),
        "down_net": r4(p.net(1)),
        "cash": r4(p.cash()),
        "fee": r4(p.fee),
        "maker": r4(p.maker_usd),
        "taker": r4(p.taker_usd),
        "pre_volume": r4(p.pre_volume()),
        "fills": p.fills,
        "first_ts": p.first_ts,
        "last_ts": p.last_ts,
        "pnl": pnl4(pnl),
        "flaw": r.flaw,
    })
}

/// 一个地址: 各市场盈亏 + 所选市场的每天、每小时、每一轮
pub fn address(store: &Store, clock: &Clock, wallet: &str, list: &[&'static Market], m: &Market, d1: &str, d2: &str) -> Result<Value> {
    let mut all = store.wallet_rounds(wallet, d1, d2).map_err(e)?;
    // 看板没管的市场(以前同步过的、命令行算过的)不算: 数据不会更新, 和别的页面的合计也对不上
    all.retain(|(r, _, _)| list.iter().any(|x| x.key == r.market));
    let name = store.names(&[wallet]).map_err(e)?.remove(wallet).unwrap_or_default();
    // 各市场
    let mut per_market: BTreeMap<String, (f64, f64, i64, i64, f64, f64)> = BTreeMap::new();
    for (r, p, pnl) in &all {
        let x = per_market.entry(r.market.clone()).or_default();
        x.0 += pnl;
        x.1 += p.volume();
        x.2 += 1;
        x.3 += (*pnl > 0.0) as i64;
        x.4 += p.fee;
        x.5 += p.pre_volume();
    }
    let mut markets_json: Vec<(f64, Value)> = per_market
        .iter()
        .map(|(k, x)| {
            let label = markets::find(k).map(|m| m.label).unwrap_or("");
            (x.0.abs(), json!({"market": k, "label": label, "pnl": r4(x.0), "volume": r4(x.1), "pre_volume": r4(x.5), "rounds": x.2, "wins": x.3, "fee": r4(x.4)}))
        })
        .collect();
    markets_json.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    // 所选市场
    let mine: Vec<&(RoundRow, Pos, f64)> = all.iter().filter(|(r, _, _)| r.market == m.key).collect();
    /// 一天或一个小时的合计
    #[derive(Default, Clone, Copy)]
    struct Sum {
        pnl: f64,
        volume: f64,
        pre: f64,
        rounds: i64,
        wins: i64,
    }
    impl Sum {
        fn add(&mut self, p: &Pos, pnl: f64) {
            self.pnl += pnl;
            self.volume += p.volume();
            self.pre += p.pre_volume();
            self.rounds += 1;
            self.wins += (pnl > 0.0) as i64;
        }
    }
    let mut daily: BTreeMap<String, Sum> = BTreeMap::new();
    for d in Clock::days_between(d1, d2) {
        daily.insert(d, Sum::default());
    }
    let mut hours = vec![Sum::default(); 24];
    let mut total = Sum::default();
    let (mut fee_t, mut maker_t, mut taker_t) = (0.0, 0.0, 0.0);
    let (mut both, mut up_only, mut down_only) = (0, 0, 0);
    let mut rounds_json = Vec::with_capacity(mine.len());
    for (r, p, pnl) in &mine {
        daily.entry(r.day.clone()).or_default().add(p, *pnl);
        hours[clock.hour_of(r.start_ts) as usize].add(p, *pnl);
        total.add(p, *pnl);
        fee_t += p.fee;
        maker_t += p.maker_usd;
        taker_t += p.taker_usd;
        let up = p.buy_sh[0] > 0.0;
        let dn = p.buy_sh[1] > 0.0;
        match (up, dn) {
            (true, true) => both += 1,
            (true, false) => up_only += 1,
            (false, true) => down_only += 1,
            _ => {}
        }
        rounds_json.push(round_json(r, p, *pnl));
    }
    rounds_json.reverse();
    let maker_share = if maker_t + taker_t > 0.0 { maker_t / (maker_t + taker_t) } else { 0.0 };
    Ok(json!({
        "wallet": wallet,
        "name": name,
        "market": m.key,
        "from": d1,
        "to": d2,
        "markets": markets_json.into_iter().map(|x| x.1).collect::<Vec<_>>(),
        "total": {
            "pnl": r4(total.pnl), "volume": r4(total.volume), "pre_volume": r4(total.pre), "rounds": total.rounds, "wins": total.wins, "fee": r4(fee_t),
            "maker": r4(maker_t), "taker": r4(taker_t), "maker_share": r4(maker_share),
            "both": both, "up_only": up_only, "down_only": down_only,
        },
        "daily": daily.into_iter().map(|(d, x)| json!({"day": d, "pnl": r4(x.pnl), "volume": r4(x.volume), "pre_volume": r4(x.pre), "rounds": x.rounds, "wins": x.wins})).collect::<Vec<_>>(),
        "hours": hours.into_iter().enumerate().map(|(h, x)| json!({"hour": h, "pnl": r4(x.pnl), "volume": r4(x.volume), "pre_volume": r4(x.pre), "rounds": x.rounds, "wins": x.wins})).collect::<Vec<_>>(),
        "rounds": rounds_json,
    }))
}

/// 某个市场某一天的全部轮次
pub fn rounds_day(store: &Store, m: &Market, day: &str) -> Result<Value> {
    let rounds = store.rounds_of(m.key, day).map_err(e)?;
    let stats = store.round_stats(m.key, day).map_err(e)?;
    let mut wallets: Vec<&str> = Vec::new();
    for x in stats.values() {
        wallets.push(&x.best.0);
        wallets.push(&x.worst.0);
    }
    let names = store.names(&wallets).map_err(e)?;
    let named = |w: &str| json!([w, names.get(w).cloned().unwrap_or_default()]);
    let (mut up, mut down, mut ties) = (0, 0, 0);
    let list: Vec<Value> = rounds
        .iter()
        .map(|r| {
            match r.pay() {
                Some((u, d)) if u > d => up += 1,
                Some((u, d)) if d > u => down += 1,
                Some(_) => ties += 1,
                _ => {}
            }
            // 成交额和盘前成交额都按吃单那一边算(每笔撮合算一次); 成交没拉下来的轮次没有。
            // volume 是 Gamma 给的数, 其实是份数(见 RoundRow::volume), 页面用 shares
            let x = stats.get(&r.slug).filter(|_| r.fetched);
            json!({
                "slug": r.slug, "title": r.title, "start_ts": r.start_ts, "end_ts": r.end_ts,
                "winner": winner_label(r.pay()), "volume": r4(r.volume), "shares": r.shares().map(r4), "fetched": r.fetched,
                "fills": r.fills, "traders": r.traders, "fee_rate": r.fee_rate.max(0.0), "flaw": r.flaw,
                // 统计过、一笔成交都没有的是 0, 不是"还没统计好"
                "taker_volume": r.fetched.then(|| x.map_or(0.0, |x| r4(x.taker))),
                "pre_volume": r.fetched.then(|| x.map_or(0.0, |x| r4(x.taker_pre))),
                "best": x.map(|x| json!({"who": named(&x.best.0), "pnl": r4(x.best.1)})),
                "worst": x.map(|x| json!({"who": named(&x.worst.0), "pnl": r4(x.worst.1)})),
            })
        })
        .collect();
    Ok(json!({"market": m.key, "day": day, "up": up, "down": down, "ties": ties, "rounds": list}))
}

/// 单轮: 每个地址的盈亏 + 逐笔成交(成交是现拉的)
/// 单轮页最多列多少个地址(一轮一般几十到几百个)。超了只列两头, 页面上写着一共几个
const MAX_PARTS: usize = 2000;

pub fn round_detail(store: &Store, r: &RoundRow, fills: &[Fill]) -> Result<Value> {
    let pay = r.pay();
    // 参与的地址: 有缓存用缓存; 没有(还没结算或还没拉)就用现拉的成交算
    let mut parts: Vec<(Pos, Option<f64>)> = if r.fetched {
        store.round_positions(&r.slug).map_err(e)?.into_iter().map(|(p, v)| (p, Some(v))).collect()
    } else {
        let mut infos = HashMap::new();
        infos.insert(r.condition_id.clone(), crate::pnl::RoundInfo { slug: r.slug.clone(), fee_rate: r.fee_rate, fee_exp: r.fee_exp, start_ts: r.start_ts, end_ts: r.end_ts });
        let mut v: Vec<(Pos, Option<f64>)> = crate::pnl::aggregate(fills, &infos)
            .into_iter()
            .map(|p| {
                let pnl = pay.map(|pp| p.pnl(pp));
                (p, pnl)
            })
            .collect();
        v.sort_by(|a, b| b.0.volume().partial_cmp(&a.0.volume()).unwrap_or(std::cmp::Ordering::Equal));
        v
    };
    let traders = parts.len();
    if traders > MAX_PARTS && pay.is_some() {
        // 赚得最多的、亏得最多的各留一半: 只留前面的话, 亏得最多的反而看不到
        parts.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        parts.drain(MAX_PARTS / 2..traders - MAX_PARTS / 2);
    }
    parts.truncate(MAX_PARTS);
    let mut wallets: Vec<&str> = parts.iter().map(|(p, _)| p.wallet.as_str()).collect();
    wallets.extend(fills.iter().map(|f| f.wallet.as_str()));
    wallets.sort();
    wallets.dedup();
    let mut names = store.names(&wallets).map_err(e)?;
    for f in fills {
        if !f.name.is_empty() {
            names.entry(f.wallet.clone()).or_insert_with(|| f.name.clone());
        }
    }
    let participants: Vec<Value> = parts
        .iter()
        .map(|(p, pnl)| {
            json!({
                "wallet": p.wallet, "name": names.get(&p.wallet).cloned().unwrap_or_default(),
                "up_buy": [r4(p.buy_sh[0]), r4(p.buy_usd[0])], "up_sell": [r4(p.sell_sh[0]), r4(p.sell_usd[0])],
                "down_buy": [r4(p.buy_sh[1]), r4(p.buy_usd[1])], "down_sell": [r4(p.sell_sh[1]), r4(p.sell_usd[1])],
                "up_net": r4(p.net(0)), "down_net": r4(p.net(1)), "cash": r4(p.cash()),
                "fee": r4(p.fee), "maker": r4(p.maker_usd), "taker": r4(p.taker_usd), "pre_volume": r4(p.pre_volume()), "fills": p.fills,
                "first_ts": p.first_ts, "last_ts": p.last_ts, "pnl": pnl.map(pnl4),
            })
        })
        .collect();
    // 逐笔: 只列吃单那一边(每笔撮合一行), 写上对手(挂单的)是谁
    let mut makers: HashMap<&str, Vec<&Fill>> = HashMap::new();
    for f in fills.iter().filter(|f| !f.taker) {
        makers.entry(f.tx.as_str()).or_default().push(f);
    }
    let trades: Vec<Value> = fills
        .iter()
        .filter(|f| f.taker)
        .map(|f| {
            let cps: Vec<Value> = makers
                .get(f.tx.as_str())
                .map(|v| {
                    v.iter()
                        .filter(|m| m.wallet != f.wallet && (m.outcome == f.outcome) != (m.buy == f.buy))
                        .map(|m| json!([m.wallet, m.buy, m.outcome, r4(m.size), r4(m.price)]))
                        .collect()
                })
                .unwrap_or_default();
            json!([f.ts, f.wallet, f.buy, f.outcome, r4(f.size), r4(f.price), cps])
        })
        .collect();
    let mut name_list: Vec<(String, String)> = names.into_iter().collect();
    name_list.sort();
    Ok(json!({
        "round": {
            "slug": r.slug, "market": r.market, "title": r.title, "start_ts": r.start_ts, "end_ts": r.end_ts,
            "winner": winner_label(pay), "volume": r4(r.volume), "fetched": r.fetched, "fee_rate": r.fee_rate.max(0.0), "flaw": r.flaw,
            "condition_id": r.condition_id,
        },
        "participants": participants,
        "traders": traders,
        "trades": trades,
        "names": name_list.into_iter().map(|(k, v)| (k, json!(v))).collect::<serde_json::Map<String, Value>>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding() {
        assert_eq!(r4(1.234_56), 1.2346);
        assert_eq!(r4(f64::NAN), 0.0);
        assert_eq!([cents(1013.885), cents(28.755), cents(-0.005), cents(0.124_96)], [1013.89, 28.76, -0.01, 0.13]);
        assert_eq!(winner_label(Some((0.0, 1.0))), json!("Down"));
        assert_eq!(winner_label(None), Value::Null);
    }

    /// 赚了、亏了一丁点的: 写成 0 就看不出正负了
    #[test]
    fn tiny_pnl_keeps_its_sign() {
        assert_eq!([0.000_03, -0.000_03, 1.234_56, 0.0, f64::NAN].map(pnl4), [0.000_03, -0.000_03, 1.2346, 0.0, 0.0]);
        assert!(pnl4(-0.0).is_sign_positive());
    }

    #[test]
    fn win_rate_is_not_rounded_to_the_ends() {
        let t = |w, n| win_pct(w, n);
        assert_eq!([t(299, 300), t(300, 300), t(1, 300), t(0, 300), t(1, 3000), t(1, 2), t(0, 0)], ["99.6%", "100%", "0.3%", "0%", "<0.1%", "50%", "-"]);
        assert_eq!([t(2999, 3000), t(99, 100), t(996, 1000), t(29, 3000)], ["99.9%", "99%", "99.6%", "1%"]);
    }

    /// 最后才列完、又没有轮次的市场, 全部市场页也要知道; 清理掉一天也是(老缓存的版本号全是 0)
    #[test]
    fn all_markets_stamp_follows_listing() {
        let clock = Clock::new("Asia/Shanghai").unwrap();
        let st = Store::memory(&clock).unwrap();
        let day = ["2026-12-07".to_string()];
        let stamp = || stamp_all(&st, "2026-12-07", "2026-12-08").unwrap();
        let empty = stamp();
        st.set_listed("doge-updown-1h", &day, 5).unwrap();
        let one = stamp();
        assert_ne!(one, empty);
        // 又列了一遍、没有变化: 不用重画
        st.set_listed("doge-updown-1h", &day, 9).unwrap();
        assert_eq!(stamp(), one);
        st.set_listed("btc-updown-1h", &day, 9).unwrap();
        assert_ne!(stamp(), one);
        // 只是又列完一个市场: 盈亏数据的版本没变
        assert_eq!((data_rev(&stamp()), data_rev(&one)), (st.rev(None, "2026-12-07", "2026-12-08").unwrap().as_str(), data_rev(&stamp())));
        st.prune_before("2026-12-08", i64::MAX, &[], &|| false).unwrap();
        assert_eq!(stamp(), empty);
    }

    /// 轮次复盘: 统计过、一笔成交都没有的轮次写 0; 还没统计的才是空的
    #[test]
    fn empty_round_is_counted() {
        let clock = Clock::new("Asia/Shanghai").unwrap();
        let st = Store::memory(&clock).unwrap();
        let m = crate::markets::find("btc-updown-5m").unwrap();
        let mk = |ts: i64| crate::api::Round {
            slug: format!("btc-updown-5m-{ts}"),
            start_ts: ts,
            end_ts: ts + 300,
            event_id: "1".into(),
            condition_id: format!("c{ts}"),
            title: "t".into(),
            pay: Some((1.0, 0.0)),
            closed: true,
            fee_rate: 0.05,
            fee_exp: 1.0,
            volume: 0.0,
            token_up: "1".into(),
            token_down: "2".into(),
        };
        let (a, b) = (mk(1_796_573_700), mk(1_796_574_000));
        st.upsert_rounds(m.key, &[a.clone(), b], &clock).unwrap();
        st.save_round(&a.slug, (1.0, 0.0), &[], 0, &HashMap::new(), &[1]).unwrap();
        let v = rounds_day(&st, m, &clock.day_of(a.start_ts)).unwrap();
        let of = |i: usize| (v["rounds"][i]["fetched"].clone(), v["rounds"][i]["taker_volume"].clone(), v["rounds"][i]["pre_volume"].clone());
        assert_eq!((of(0), of(1)), ((json!(true), json!(0.0), json!(0.0)), (json!(false), Value::Null, Value::Null)));
    }

    /// 一轮的人太多时: 最赚的、最亏的都在, 写着一共几个; 一笔吃到几十个人的, 每个对手都列出来
    #[test]
    fn crowded_round_keeps_both_ends() {
        let clock = Clock::new("Asia/Shanghai").unwrap();
        let st = Store::memory(&clock).unwrap();
        let w = |i: usize| format!("0x{i:040x}");
        let fill = |wallet: String, buy, outcome, size, price, tx: &str, taker| Fill {
            condition_id: "c".into(),
            slug: "btc-updown-5m-1796573700".into(),
            wallet,
            buy,
            outcome,
            size,
            price,
            ts: 1_796_573_800,
            tx: tx.into(),
            taker,
            name: String::new(),
        };
        // 第 i 个人(i 从 1 到 1200)吃单买 i 份 Up @0.5, 另外 1200 个人各挂 i 份 Down @0.5: Up 赢, 前一半赚、后一半亏
        let mut fills = Vec::new();
        for i in 1..=1200usize {
            let tx = format!("t{i}");
            fills.push(fill(w(i), true, 0, i as f64, 0.5, &tx, true));
            fills.push(fill(w(10_000 + i), true, 1, i as f64, 0.5, &tx, false));
        }
        let mut r = RoundRow {
            slug: "btc-updown-5m-1796573700".into(),
            market: "btc-updown-5m".into(),
            day: "2026-12-07".into(),
            start_ts: 1_796_573_700,
            end_ts: 1_796_574_000,
            condition_id: "c".into(),
            title: String::new(),
            pay_up: Some(1.0),
            pay_down: Some(0.0),
            closed: true,
            fee_rate: 0.0,
            fee_exp: 1.0,
            volume: 0.0,
            fetched: false,
            fills: 0,
            traders: 0,
            flaw: String::new(),
            taker_sh: None,
        };
        let v = round_detail(&st, &r, &fills).unwrap();
        let list = v["participants"].as_array().unwrap();
        assert_eq!((list.len(), &v["traders"]), (MAX_PARTS, &json!(2400)));
        let pnl = |i: usize| list[i]["pnl"].as_f64().unwrap();
        assert_eq!((pnl(0), pnl(999), pnl(1000), pnl(1999)), (600.0, 100.5, -100.5, -600.0));
        // 没结算的按成交额留大的
        (r.pay_up, r.pay_down) = (None, None);
        let v = round_detail(&st, &r, &fills).unwrap();
        let list = v["participants"].as_array().unwrap();
        assert_eq!((list.len(), &list[0]["taker"], &list[1999]["pnl"]), (MAX_PARTS, &json!(600.0), &Value::Null));
        assert!(list.iter().all(|p| p["taker"].as_f64().unwrap() + p["maker"].as_f64().unwrap() >= 100.5));

        let mut fills = vec![fill(w(1), true, 0, 45.0, 0.5, "t", true)];
        fills.extend((0..45).map(|i| fill(w(100 + i), true, 1, 1.0, 0.5, "t", false)));
        let v = round_detail(&st, &r, &fills).unwrap();
        assert_eq!((v["trades"][0][6].as_array().unwrap().len(), &v["traders"]), (45, &json!(46)));
    }

    #[test]
    fn progress_in_words() {
        let clock = Clock::new("Asia/Shanghai").unwrap();
        let p = json!({"total": 288, "resolved": 100, "fetched": 98, "last_fetched": 1_797_300_000, "days": [{"listed": true}, {"listed": false}]});
        assert_eq!(progress_text(&p, &clock), format!("已统计 98 / 288 轮、到 {} 收盘的那一轮、还差 2 轮、还有 1 天没列过轮次", clock.short(1_797_300_000)));
        let p = json!({"total": 1, "resolved": 0, "fetched": 0, "last_fetched": 0, "days": [{"listed": true}]});
        assert_eq!(progress_text(&p, &clock), "已统计 0 / 1 轮");
    }
}
