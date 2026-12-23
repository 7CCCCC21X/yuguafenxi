//! 把缓存里的数据汇总成页面 / 命令行要的样子: 排行榜、全部市场、地址页、某一天的轮次、单轮复盘。

use std::collections::{BTreeMap, HashMap};

use serde_json::{json, Value};

use crate::api::Fill;
use crate::clock::Clock;
use crate::markets::{self, Market};
use crate::pnl::Pos;
use crate::store::{Agg, RoundRow, Store};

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

pub fn winner_label(pay: Option<(f64, f64)>) -> Value {
    match pay {
        Some((u, d)) if u > d => json!("Up"),
        Some((u, d)) if d > u => json!("Down"),
        Some(_) => json!("平"),
        None => Value::Null,
    }
}

fn agg_json(a: &Agg, names: &HashMap<String, String>, style: Option<&(&str, &str)>) -> Value {
    json!({
        "kind": style.map(|s| s.0),
        "lv": style.map(|s| s.1),
        "wallet": a.wallet,
        "name": names.get(&a.wallet).cloned().unwrap_or_default(),
        "pnl": r4(a.pnl),
        "volume": r4(a.volume),
        "pre_volume": r4(a.pre_volume()),
        "rounds": a.rounds,
        "wins": a.wins,
        "fee": r4(a.fee),
        "maker": r4(a.maker),
        "taker": r4(a.taker),
        "first_ts": a.first_ts,
        "last_ts": a.last_ts,
    })
}

/// 一段时间里各个市场的轮次进度
pub fn progress(store: &Store, m: &Market, d1: &str, d2: &str, now: i64) -> Result<Value> {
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
    let rev = format!("{}.{unlisted}", store.rev(Some(m.key), d1, d2).map_err(e)?);
    Ok(json!({
        "total": total, "resolved": resolved, "fetched": fetched, "ended": ended, "flawed": flawed, "days": days,
        "last_fetched": last_fetched, "last_resolved": last_resolved,
        "stamp": rev, "rounds_stamp": format!("{rev}.{total}.{resolved}.{flawed}"),
    }))
}

/// 这段日期还没统计完的: 几个市场、一共差几轮成交、差几天没列过轮次(地址页"各市场盈亏"、观察列表"全部市场"用)。
/// 没统计完时查不到成交, 不等于没成交
pub fn gaps(store: &Store, list: &[&'static Market], d1: &str, d2: &str) -> Result<Value> {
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

/// 所有市场这段日期的数据指纹(全部市场、观察列表"全部市场"用)
pub fn stamp_all(store: &Store, d1: &str, d2: &str) -> Result<String> {
    store.rev(None, d1, d2).map_err(e)
}

/// 排行榜(命令行用; 看板那边会复用算好的合计, 见 board_json)
pub fn board(store: &Store, m: &Market, d1: &str, d2: &str) -> Result<Value> {
    let rows = store.board(m.key, d1, d2).map_err(e)?;
    let names = store.all_names().map_err(e)?;
    let days = store.day_hours(m.key, d1, d2).map_err(e)?;
    let styles = crate::style::of_board(&rows, &days);
    Ok(board_json(m, d1, d2, &rows, &styles, &names))
}

/// 排行榜 JSON(合计、交易类型、昵称都已经有了)
pub fn board_json(m: &Market, d1: &str, d2: &str, rows: &[Agg], styles: &HashMap<String, (&'static str, &'static str)>, names: &HashMap<String, String>) -> Value {
    // 市场的成交额按吃单那一边算(每笔撮合只算一次), 盘前的也是
    let volume: f64 = rows.iter().map(|a| a.taker).sum();
    let pre_volume: f64 = rows.iter().map(|a| a.taker_pre).sum();
    let fees: f64 = rows.iter().map(|a| a.fee).sum();
    let winners = rows.iter().filter(|a| a.pnl > 0.0).count();
    let losers = rows.iter().filter(|a| a.pnl < 0.0).count();
    let gain: f64 = rows.iter().filter(|a| a.pnl > 0.0).map(|a| a.pnl).sum();
    json!({
        "market": m.key,
        "from": d1,
        "to": d2,
        "rows": rows.iter().map(|a| agg_json(a, names, styles.get(&a.wallet))).collect::<Vec<_>>(),
        "summary": {
            "addresses": rows.len(),
            "volume": r4(volume),
            "pre_volume": r4(pre_volume),
            "fees": r4(fees),
            "winners": winners,
            "losers": losers,
            "gain": r4(gain),
        }
    })
}

/// 全部市场合起来; rows 是 store.overall 的结果(看板会缓存它, 查某个地址时不用再扫一遍)
pub fn overall(store: &Store, list: &[&'static Market], d1: &str, d2: &str, address: Option<&str>, rows: &[(String, Agg)], names: &HashMap<String, String>) -> Result<Value> {
    let wanted: HashMap<&str, usize> = list.iter().enumerate().map(|(i, m)| (m.key, i)).collect();
    #[derive(Default)]
    struct W {
        pnl: f64,
        volume: f64,
        pre: f64,
        rounds: i64,
        wins: i64,
        fee: f64,
        maker: f64,
        taker: f64,
        /// (市场, 盈亏, 成交额, 轮数, 盘前成交额)
        markets: Vec<(String, f64, f64, i64, f64)>,
    }
    /// 一个市场的合计: 地址数、成交额和盘前成交额(都按吃单那一边算)、手续费
    #[derive(Default, Clone)]
    struct M {
        addrs: usize,
        volume: f64,
        pre: f64,
        fee: f64,
    }
    let mut per: HashMap<String, W> = HashMap::new();
    let mut market_tot: HashMap<String, M> = HashMap::new();
    for (mk, a) in rows {
        if !wanted.contains_key(mk.as_str()) {
            continue;
        }
        let w = per.entry(a.wallet.clone()).or_default();
        w.pnl += a.pnl;
        w.volume += a.volume;
        w.pre += a.pre_volume();
        w.rounds += a.rounds;
        w.wins += a.wins;
        w.fee += a.fee;
        w.maker += a.maker;
        w.taker += a.taker;
        w.markets.push((mk.clone(), a.pnl, a.volume, a.rounds, a.pre_volume()));
        let t = market_tot.entry(mk.clone()).or_default();
        t.addrs += 1;
        t.volume += a.taker;
        t.pre += a.taker_pre;
        t.fee += a.fee;
    }
    // 成交额名次(页面"按成交额"排名用)
    let mut by_vol: Vec<(&String, f64)> = per.iter().map(|(w, x)| (w, x.volume)).collect();
    by_vol.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(b.0)));
    let vrank: HashMap<String, usize> = by_vol.into_iter().enumerate().map(|(i, (w, _))| (w.clone(), i + 1)).collect();
    let mut list_rows: Vec<(String, W)> = per.into_iter().collect();
    list_rows.sort_by(|a, b| b.1.pnl.partial_cmp(&a.1.pnl).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0)));
    let mut out_rows = Vec::with_capacity(if address.is_none() { list_rows.len() } else { 0 });
    let mut mine = Value::Null;
    for (i, (wallet, w)) in list_rows.iter_mut().enumerate() {
        // 只看一个地址时别的地址不用画(名次照样按全部算)
        let me = address == Some(wallet.as_str());
        if address.is_some() && !me {
            continue;
        }
        w.markets.sort_by(|a, b| b.1.abs().partial_cmp(&a.1.abs()).unwrap_or(std::cmp::Ordering::Equal));
        let row = json!({
            "rank": i + 1,
            "vrank": vrank.get(wallet.as_str()).copied().unwrap_or(0),
            "wallet": wallet,
            "name": names.get(wallet.as_str()).cloned().unwrap_or_default(),
            "pnl": r4(w.pnl),
            "volume": r4(w.volume),
            "pre_volume": r4(w.pre),
            "rounds": w.rounds,
            "wins": w.wins,
            "fee": r4(w.fee),
            "maker": r4(w.maker),
            "taker": r4(w.taker),
            // 单个地址的每个市场多带一个盘前成交额(地址榜上用不着, 省一点)
            "markets": w.markets.iter().map(|(m, p, v, n, pre)| if me { json!([m, r4(*p), r4(*v), n, r4(*pre)]) } else { json!([m, r4(*p), r4(*v), n]) }).collect::<Vec<_>>(),
        });
        if me {
            mine = row;
        } else {
            out_rows.push(row);
        }
    }
    let summary = store.market_summary(d1, d2).map_err(e)?;
    let sm: HashMap<String, (i64, i64, i64, f64)> = summary.into_iter().map(|(m, a, b, c, v)| (m, (a, b, c, v))).collect();
    let listed = store.listed_days_by_market(d1, d2).map_err(e)?;
    let total_days = Clock::days_between(d1, d2).len() as i64;
    let markets_json: Vec<Value> = list
        .iter()
        .map(|m| {
            let t = market_tot.get(m.key).cloned().unwrap_or_default();
            let (total, resolved, fetched, gvol) = sm.get(m.key).cloned().unwrap_or_default();
            let listed_days = listed.get(m.key).copied().unwrap_or(0);
            json!({
                "market": m.key, "label": m.label, "addresses": t.addrs, "volume": r4(t.volume), "pre_volume": r4(t.pre), "fees": r4(t.fee),
                "rounds": total, "resolved": resolved, "fetched": fetched, "gamma_volume": r4(gvol),
                "listed_days": listed_days, "total_days": total_days
            })
        })
        .collect();
    let mut out = json!({ "from": d1, "to": d2, "addresses": list_rows.len(), "markets": markets_json });
    if let Some(addr) = address {
        out["address"] = json!(addr);
        out["me"] = mine;
        // 每天在各个市场的成交额(和盈亏、盘前成交额)
        let wr = store.wallet_rounds(addr, d1, d2).map_err(e)?;
        let mut daily: BTreeMap<String, BTreeMap<String, (f64, f64, f64)>> = BTreeMap::new();
        for d in Clock::days_between(d1, d2) {
            daily.entry(d).or_default();
        }
        for (r, p, pnl) in &wr {
            if !wanted.contains_key(r.market.as_str()) {
                continue;
            }
            let e = daily.entry(r.day.clone()).or_default().entry(r.market.clone()).or_default();
            e.0 += p.volume();
            e.1 += pnl;
            e.2 += p.pre_volume();
        }
        out["daily"] = Value::Array(
            daily
                .into_iter()
                .rev()
                .map(|(d, ms)| {
                    let vol: f64 = ms.values().map(|x| x.0).sum();
                    let pnl: f64 = ms.values().map(|x| x.1).sum();
                    let pre: f64 = ms.values().map(|x| x.2).sum();
                    let mut v: Vec<_> = ms.into_iter().collect();
                    v.sort_by(|a, b| b.1 .0.partial_cmp(&a.1 .0).unwrap_or(std::cmp::Ordering::Equal));
                    json!({"day": d, "volume": r4(vol), "pre_volume": r4(pre), "pnl": r4(pnl), "markets": v.into_iter().map(|(m, (vv, pp, _))| json!([m, r4(vv), r4(pp)])).collect::<Vec<_>>()})
                })
                .collect(),
        );
    } else {
        out["rows"] = Value::Array(out_rows);
    }
    Ok(out)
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
        "pnl": r4(pnl),
        "flaw": r.flaw,
    })
}

/// 一个地址: 各市场盈亏 + 所选市场的每天、每小时、每一轮
pub fn address(store: &Store, clock: &Clock, wallet: &str, m: &Market, d1: &str, d2: &str) -> Result<Value> {
    let all = store.wallet_rounds(wallet, d1, d2).map_err(e)?;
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
                "taker_volume": x.map(|x| r4(x.taker)),
                "pre_volume": x.map(|x| r4(x.taker_pre)),
                "best": x.map(|x| json!({"who": named(&x.best.0), "pnl": r4(x.best.1)})),
                "worst": x.map(|x| json!({"who": named(&x.worst.0), "pnl": r4(x.worst.1)})),
            })
        })
        .collect();
    Ok(json!({"market": m.key, "day": day, "up": up, "down": down, "ties": ties, "rounds": list}))
}

/// 单轮: 每个地址的盈亏 + 逐笔成交(成交是现拉的)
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
    parts.truncate(2000);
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
                "first_ts": p.first_ts, "last_ts": p.last_ts, "pnl": pnl.map(r4),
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
                        .take(30)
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
        "trades": trades,
        "names": name_list.into_iter().map(|(k, v)| (k, json!(v))).collect::<serde_json::Map<String, Value>>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn board_summary_pre_volume() {
        let m = crate::markets::find("btc-updown-5m").unwrap();
        let rows = vec![
            Agg { wallet: "0xa".into(), volume: 10.0, taker: 6.0, maker: 4.0, taker_pre: 2.0, maker_pre: 1.0, rounds: 1, ..Agg::default() },
            Agg { wallet: "0xb".into(), volume: 10.0, taker: 4.0, maker: 6.0, taker_pre: 1.0, maker_pre: 2.0, rounds: 1, ..Agg::default() },
        ];
        let v = board_json(m, "2026-12-01", "2026-12-01", &rows, &HashMap::new(), &HashMap::new());
        // 市场合计按吃单那一边算(盘前的也是), 每个地址是挂单 + 吃单
        assert_eq!((v["summary"]["volume"].as_f64(), v["summary"]["pre_volume"].as_f64()), (Some(10.0), Some(3.0)));
        assert_eq!(v["rows"][0]["pre_volume"].as_f64(), Some(3.0));
    }

    #[test]
    fn rounding() {
        assert_eq!(r4(1.234_56), 1.2346);
        assert_eq!(r4(f64::NAN), 0.0);
        assert_eq!(winner_label(Some((0.0, 1.0))), json!("Down"));
        assert_eq!(winner_label(None), Value::Null);
    }
}
