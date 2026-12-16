//! 看板管的市场: Polymarket 上加密货币的涨跌系列, 共 38 个:
//! BTC / ETH / SOL / XRP / DOGE / BNB / HYPE 每个币 5 分钟、15 分钟、1 小时、4 小时、日涨跌;
//! ZEC 只有 5 分钟、15 分钟、4 小时(Polymarket 上没有它的 1 小时和日涨跌)。
//!
//! 每一轮在 Polymarket 上是一个事件, 链接(slug)统一是 `{币}-updown-{周期}-{开盘的 Unix 秒}`,
//! 比如 `btc-updown-15m-1796613300`。列某一天有哪些轮次用 Gamma 的 `/events?series_id=…`。

use serde::Serialize;

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Market {
    /// 看板里用的名字, 也是这个市场每一轮 slug 的前缀(`btc-updown-5m`)
    pub key: &'static str,
    /// Gamma 上这个系列的 id
    pub series_id: u32,
    /// Gamma 上这个系列的 slug(只用来写说明)
    pub series_slug: &'static str,
    /// 币: BTC / ETH / SOL / XRP / DOGE / BNB / HYPE / ZEC
    pub asset: &'static str,
    /// 一轮多长(秒)
    pub secs: i64,
    /// 中文名: "BTC 5 分钟"
    pub label: &'static str,
    /// 顶栏下拉框里的分组
    pub group: &'static str,
}

impl Market {
    pub fn slug_prefix(&self) -> String {
        format!("{}-", self.key)
    }
    /// 一天几轮(日涨跌是 1)
    pub fn per_day(&self) -> i64 {
        (86_400 / self.secs).max(1)
    }
}

macro_rules! m {
    ($key:literal, $id:literal, $sslug:literal, $asset:literal, $secs:expr, $label:literal, $group:literal) => {
        Market { key: $key, series_id: $id, series_slug: $sslug, asset: $asset, secs: $secs, label: $label, group: $group }
    };
}

/// 全部市场; 排在前面的后台同步先顾着
pub const ALL: &[Market] = &[
    m!("btc-updown-5m", 10684, "btc-up-or-down-5m", "BTC", 300, "BTC 5 分钟", "常用"),
    m!("btc-updown-15m", 10192, "btc-up-or-down-15m", "BTC", 900, "BTC 15 分钟", "常用"),
    m!("eth-updown-5m", 10683, "eth-up-or-down-5m", "ETH", 300, "ETH 5 分钟", "常用"),
    m!("eth-updown-15m", 10191, "eth-up-or-down-15m", "ETH", 900, "ETH 15 分钟", "常用"),
    m!("sol-updown-5m", 10686, "sol-up-or-down-5m", "SOL", 300, "SOL 5 分钟", "5 / 15 分钟"),
    m!("sol-updown-15m", 10423, "sol-up-or-down-15m", "SOL", 900, "SOL 15 分钟", "5 / 15 分钟"),
    m!("xrp-updown-5m", 10685, "xrp-up-or-down-5m", "XRP", 300, "XRP 5 分钟", "5 / 15 分钟"),
    m!("xrp-updown-15m", 10422, "xrp-up-or-down-15m", "XRP", 900, "XRP 15 分钟", "5 / 15 分钟"),
    m!("btc-updown-1h", 10114, "btc-up-or-down-hourly", "BTC", 3600, "BTC 1 小时", "1 小时"),
    m!("eth-updown-1h", 10117, "eth-up-or-down-hourly", "ETH", 3600, "ETH 1 小时", "1 小时"),
    m!("sol-updown-1h", 10122, "solana-up-or-down-hourly", "SOL", 3600, "SOL 1 小时", "1 小时"),
    m!("xrp-updown-1h", 10123, "xrp-up-or-down-hourly", "XRP", 3600, "XRP 1 小时", "1 小时"),
    m!("btc-updown-4h", 10331, "btc-up-or-down-4h", "BTC", 14_400, "BTC 4 小时", "4 小时"),
    m!("eth-updown-4h", 10332, "eth-up-or-down-4h", "ETH", 14_400, "ETH 4 小时", "4 小时"),
    m!("sol-updown-4h", 10333, "sol-up-or-down-4h", "SOL", 14_400, "SOL 4 小时", "4 小时"),
    m!("xrp-updown-4h", 10327, "xrp-up-or-down-4h", "XRP", 14_400, "XRP 4 小时", "4 小时"),
    m!("btc-updown-1d", 41, "btc-up-or-down-daily", "BTC", 86_400, "BTC 日涨跌", "日涨跌"),
    m!("eth-updown-1d", 40, "eth-up-or-down-daily", "ETH", 86_400, "ETH 日涨跌", "日涨跌"),
    m!("sol-updown-1d", 10086, "solana-up-or-down-daily", "SOL", 86_400, "SOL 日涨跌", "日涨跌"),
    m!("xrp-updown-1d", 10100, "xrp-up-or-down-daily", "XRP", 86_400, "XRP 日涨跌", "日涨跌"),
    // 2026-12 加的: DOGE / BNB / HYPE(Hyperliquid) / ZEC(Zcash)。成交比上面的少得多, 排在最后, 后台同步先顾着上面的;
    // 下拉框里照样按周期分组(同一组里排在原来的后面)
    m!("doge-updown-5m", 11325, "doge-up-or-down-5m", "DOGE", 300, "DOGE 5 分钟", "5 / 15 分钟"),
    m!("doge-updown-15m", 11328, "doge-up-or-down-15m", "DOGE", 900, "DOGE 15 分钟", "5 / 15 分钟"),
    m!("bnb-updown-5m", 11326, "bnb-up-or-down-5m", "BNB", 300, "BNB 5 分钟", "5 / 15 分钟"),
    m!("bnb-updown-15m", 11330, "bnb-up-or-down-15m", "BNB", 900, "BNB 15 分钟", "5 / 15 分钟"),
    m!("hype-updown-5m", 11327, "hype-up-or-down-5m", "HYPE", 300, "HYPE 5 分钟", "5 / 15 分钟"),
    m!("hype-updown-15m", 11329, "hype-up-or-down-15m", "HYPE", 900, "HYPE 15 分钟", "5 / 15 分钟"),
    m!("zec-updown-5m", 12517, "zec-up-or-down-5m", "ZEC", 300, "ZEC 5 分钟", "5 / 15 分钟"),
    m!("zec-updown-15m", 12518, "zec-up-or-down-15m", "ZEC", 900, "ZEC 15 分钟", "5 / 15 分钟"),
    m!("doge-updown-1h", 11287, "doge-up-or-down-hourly", "DOGE", 3600, "DOGE 1 小时", "1 小时"),
    m!("bnb-updown-1h", 11291, "bnb-up-or-down-hourly", "BNB", 3600, "BNB 1 小时", "1 小时"),
    m!("hype-updown-1h", 11289, "hype-up-or-down-hourly", "HYPE", 3600, "HYPE 1 小时", "1 小时"),
    m!("doge-updown-4h", 11331, "doge-up-or-down-4h", "DOGE", 14_400, "DOGE 4 小时", "4 小时"),
    m!("bnb-updown-4h", 11332, "bnb-up-or-down-4h", "BNB", 14_400, "BNB 4 小时", "4 小时"),
    m!("hype-updown-4h", 11333, "hype-up-or-down-4h", "HYPE", 14_400, "HYPE 4 小时", "4 小时"),
    m!("zec-updown-4h", 12519, "zec-up-or-down-4h", "ZEC", 14_400, "ZEC 4 小时", "4 小时"),
    m!("doge-updown-1d", 10142, "dogecoin-up-or-down-daily", "DOGE", 86_400, "DOGE 日涨跌", "日涨跌"),
    m!("bnb-updown-1d", 10421, "bnb-up-or-down-daily", "BNB", 86_400, "BNB 日涨跌", "日涨跌"),
    // HYPE 的日涨跌有两个系列: hyperliquid-up-or-down-daily(10085)是老的, 2026-02 以后没有新轮次, 用这个
    m!("hype-updown-1d", 11288, "hype-up-or-down-daily", "HYPE", 86_400, "HYPE 日涨跌", "日涨跌"),
];

pub fn find(key: &str) -> Option<&'static Market> {
    let key = key.trim().to_ascii_lowercase();
    ALL.iter().find(|m| m.key == key)
}

/// 一轮的 slug 属于哪个市场(`btc-updown-5m-1796613300` → BTC 5 分钟)
pub fn of_slug(slug: &str) -> Option<&'static Market> {
    let (prefix, ts) = slug.rsplit_once('-')?;
    if ts.is_empty() || !ts.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    ALL.iter().find(|m| m.key == prefix)
}

/// `--series btc-updown-5m,eth-updown-5m` → 市场列表(保持写的顺序, 去重); 空的就是全部
pub fn parse_list(text: &str) -> Result<Vec<&'static Market>, String> {
    let mut out: Vec<&'static Market> = Vec::new();
    for part in text.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let m = find(part).ok_or_else(|| {
            format!(
                "不认识的市场 \"{part}\"。可以写: {}",
                ALL.iter().map(|m| m.key).collect::<Vec<_>>().join(", ")
            )
        })?;
        if !out.iter().any(|x| x.key == m.key) {
            out.push(m);
        }
    }
    if out.is_empty() {
        out = ALL.iter().collect();
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_lookup() {
        assert_eq!(of_slug("btc-updown-15m-1796613300").unwrap().key, "btc-updown-15m");
        assert_eq!(of_slug("sol-updown-1d-1796490000").unwrap().label, "SOL 日涨跌");
        assert_eq!(of_slug("hype-updown-1d-1797181200").unwrap().label, "HYPE 日涨跌");
        assert_eq!(of_slug("zec-updown-4h-1797210000").unwrap().secs, 14_400);
        // ZEC 没有日涨跌
        assert!(of_slug("zec-updown-1d-1797181200").is_none());
        assert!(of_slug("btc-updown-15m-").is_none());
        assert!(of_slug("bitcoin-up-or-down-on-december-6").is_none());
    }

    #[test]
    fn list_parsing() {
        assert_eq!(parse_list("").unwrap().len(), ALL.len());
        let l = parse_list("eth-updown-5m, BTC-UPDOWN-5M,eth-updown-5m").unwrap();
        assert_eq!(l.iter().map(|m| m.key).collect::<Vec<_>>(), ["eth-updown-5m", "btc-updown-5m"]);
        assert!(parse_list("doge").is_err());
    }

    #[test]
    fn all_38() {
        assert_eq!(ALL.len(), 38);
        // 下拉框按 group 分组, 同一个周期的放在一组: 每个市场的周期和组对得上
        for m in ALL {
            let want = match m.secs {
                300 | 900 => &["常用", "5 / 15 分钟"][..],
                3600 => &["1 小时"][..],
                14_400 => &["4 小时"][..],
                _ => &["日涨跌"][..],
            };
            assert!(want.contains(&m.group), "{} 在 {}", m.key, m.group);
            assert!(m.label.starts_with(m.asset) && m.key.starts_with(&m.asset.to_ascii_lowercase()), "{}", m.key);
        }
    }

    #[test]
    fn keys_unique() {
        for (i, a) in ALL.iter().enumerate() {
            for b in &ALL[i + 1..] {
                assert_ne!(a.key, b.key);
                assert_ne!(a.series_id, b.series_id);
            }
        }
    }
}
