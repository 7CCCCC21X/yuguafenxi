//! 看板管的市场: Polymarket 上的涨跌(Up or Down)系列, 共 110 个:
//!
//! - 加密货币 38 个: BTC / ETH / SOL / XRP / DOGE / BNB / HYPE 每个币 5 分钟、15 分钟、1 小时、4 小时、日涨跌;
//!   ZEC 只有 5 分钟、15 分钟、4 小时(Polymarket 上没有它的 1 小时和日涨跌)
//! - 商品 12 个: 黄金、白银、WTI 原油、天然气, 每个都有 15 分钟、1 小时、日涨跌
//! - 股指 21 个、个股 27 个: 15 分钟、1 小时和日涨跌(有哪个加哪个, 见下面的列表)
//! - 外汇 12 个: 美元指数和 11 个货币对的日涨跌
//!
//! 每一轮在 Polymarket 上是一个事件, 链接(slug)有两种写法:
//! - 按时间戳: `{key}-{开盘的 Unix 秒}`, 比如 `btc-updown-15m-1796613300`、`nvda-updown-1h-1797260400`。
//!   每一轮一样长(`secs`)。加密货币全天都开; 商品、股指、个股只在交易时段开。
//! - 按日期: `{stem}-up-or-down-on-{月}-{日}-{年}`, 比如 `usa500-up-or-down-on-december-16-2026`。
//!   商品、股指、个股、外汇的日涨跌是这种, 只在交易日开; 开盘、收盘时间每一轮以 Gamma 上的为准
//!   (美股 9:30–16:00 ET 是 6.5 小时; 外汇 17:00 ET 到第二天 17:00 ET, 周一那轮从上周五算起, 72 小时)。
//!
//! 列某一天有哪些轮次用 Gamma 的 `/events/keyset?series_id=…`。

use serde::Serialize;

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Market {
    /// 看板里用的名字。按时间戳命名的就是每一轮 slug 的前缀(`btc-updown-5m`); 按日期命名的是 `{stem}-updown-1d`
    pub key: &'static str,
    /// Gamma 上这个系列的 id
    pub series_id: u32,
    /// Gamma 上这个系列的 slug(只用来写说明)
    pub series_slug: &'static str,
    /// 品种: BTC / 黄金 / USA 500 / NVDA / EUR/USD …(中文名以它开头; 全部市场页按品种合起来看用它)
    pub asset: &'static str,
    /// 一轮多长(秒)。按日期命名的日涨跌这里写一天, 只是个名义值: 实际开盘、收盘时间每一轮以 Gamma 上的为准
    pub secs: i64,
    /// 中文名: "BTC 5 分钟"
    pub label: &'static str,
    /// 顶栏下拉框里的分组
    pub group: &'static str,
    /// 大类: 加密货币 / 商品 / 股指 / 个股 / 外汇
    pub kind: &'static str,
    /// 按日期命名的: 每一轮 slug 里 `-up-or-down-on-` 前面那一段(`usa500`); 按时间戳命名的是空的
    pub stem: &'static str,
}

/// 按日期命名的一轮最长多久: 外汇周一那轮 72 小时, 碰上节假日更长。列一天的轮次时, 收盘时间往后多看这么久
pub const DATED_SPAN: i64 = 10 * 86_400;

impl Market {
    /// 每一轮的 slug 按日期命名(股指、个股、商品、外汇的日涨跌)
    pub fn dated(&self) -> bool {
        !self.stem.is_empty()
    }

    /// 每一轮 slug 的开头
    pub fn slug_prefix(&self) -> String {
        if self.dated() {
            format!("{}-up-or-down-on-", self.stem)
        } else {
            format!("{}-", self.key)
        }
    }

    /// [ds, de) 里应该开盘几轮: 加密货币全天都开, 算得出来(4 小时的在美国夏令时切换前后会多一两轮或少一轮);
    /// 别的只在交易时段开, 不知道
    pub fn rounds_in(&self, ds: i64, de: i64) -> Option<i64> {
        (self.kind == "加密货币").then(|| (de - ds) / self.secs)
    }

    /// 列在 [ds, de) 之间开盘的轮次时, 问 Gamma 收盘时间落在 (end_min, end_max] 的(拿回来再按开盘时间筛一遍)。
    /// 按时间戳命名的收盘一般是开盘 + 一轮, 前后各多看两小时(夏令时切换那天加密货币日涨跌可能差一小时);
    /// 按日期命名的长短不一, 往后多看 `DATED_SPAN`
    pub fn end_window(&self, ds: i64, de: i64) -> (i64, i64) {
        if self.dated() {
            (ds, de + DATED_SPAN)
        } else {
            (ds + self.secs - 7201, de + self.secs + 7200)
        }
    }

    /// 在 [ds, de) 之间开盘的轮次最晚什么时候收盘。按时间戳命名的一般是 de + 一轮(列出来的有更晚的以它为准);
    /// 按日期命名的看已经列出来的这一天的轮次(`max_end`, 没有轮次是 0): 过了 de 就不会再有这一天开盘的新轮次了
    pub fn last_end(&self, de: i64, max_end: i64) -> i64 {
        if self.dated() {
            de.max(max_end)
        } else {
            (de + self.secs).max(max_end)
        }
    }
}

/// 加密货币(按时间戳命名, 全天都开)
macro_rules! m {
    ($key:literal, $id:literal, $sslug:literal, $asset:literal, $secs:expr, $label:literal, $group:literal) => {
        Market { key: $key, series_id: $id, series_slug: $sslug, asset: $asset, secs: $secs, label: $label, group: $group, kind: "加密货币", stem: "" }
    };
}

/// 商品、股指、个股按时间戳命名的 15 分钟 / 1 小时(只在交易时段开); 下拉框里按大类分组
macro_rules! t {
    ($key:literal, $id:literal, $sslug:literal, $kind:literal, $asset:literal, $secs:expr, $label:literal) => {
        Market { key: $key, series_id: $id, series_slug: $sslug, asset: $asset, secs: $secs, label: $label, group: $kind, kind: $kind, stem: "" }
    };
}

/// 按日期命名的日涨跌(只在交易日开); 下拉框里按大类分组
macro_rules! d {
    ($key:literal, $stem:literal, $id:literal, $sslug:literal, $kind:literal, $asset:literal, $label:literal) => {
        Market { key: $key, series_id: $id, series_slug: $sslug, asset: $asset, secs: 86_400, label: $label, group: $kind, kind: $kind, stem: $stem }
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
    m!("hype-updown-1d", 11288, "hype-up-or-down-daily", "HYPE", 86_400, "HYPE 日涨跌", "日涨跌"),    // 2026-12 加的: 商品、股指、个股、外汇。成交比加密货币少得多, 排在最后; 下拉框里按大类分组(商品 / 股指 / 个股 / 外汇),
    // 同一个品种的 15 分钟、1 小时、日涨跌挨着。只在交易时段(日) 开, 周末、节假日没有轮次
    t!("xau-updown-15m", 12967, "gold-up-or-down-15m", "商品", "黄金", 900, "黄金 15 分钟"),
    t!("xau-updown-1h", 12976, "gold-up-or-down-1h", "商品", "黄金", 3600, "黄金 1 小时"),
    d!("xauusd-updown-1d", "xauusd", 11307, "gold-daily-up-or-down", "商品", "黄金", "黄金 日涨跌"),
    t!("xag-updown-15m", 12968, "silver-up-or-down-15m", "商品", "白银", 900, "白银 15 分钟"),
    t!("xag-updown-1h", 12977, "silver-up-or-down-1h", "商品", "白银", 3600, "白银 1 小时"),
    d!("xagusd-updown-1d", "xagusd", 11308, "silver-daily-up-or-down", "商品", "白银", "白银 日涨跌"),
    t!("wti-updown-15m", 13047, "wti-up-or-down-15m", "商品", "WTI 原油", 900, "WTI 原油 15 分钟"),
    t!("wti-updown-1h", 13048, "wti-up-or-down-1h", "商品", "WTI 原油", 3600, "WTI 原油 1 小时"),
    d!("wti-updown-1d", "wti", 11309, "oil-daily-up-or-down", "商品", "WTI 原油", "WTI 原油 日涨跌"),
    t!("natgas-updown-15m", 13051, "natgas-up-or-down-15m", "商品", "天然气", 900, "天然气 15 分钟"),
    t!("natgas-updown-1h", 13052, "natgas-up-or-down-1h", "商品", "天然气", 3600, "天然气 1 小时"),
    d!("ng-updown-1d", "ng", 11311, "natural-gas-daily-up-or-down", "商品", "天然气", "天然气 日涨跌"),
    t!("usa500-updown-15m", 13228, "usa500-up-or-down-15m", "股指", "USA 500", 900, "USA 500 15 分钟"),
    t!("usa500-updown-1h", 13229, "usa500-up-or-down-1h", "股指", "USA 500", 3600, "USA 500 1 小时"),
    d!("usa500-updown-1d", "usa500", 13313, "usa500-up-or-down-daily", "股指", "USA 500", "USA 500 日涨跌"),
    t!("usa100-updown-15m", 13240, "usa100-up-or-down-15m", "股指", "Tech 100", 900, "Tech 100 15 分钟"),
    t!("usa100-updown-1h", 13241, "usa100-up-or-down-1h", "股指", "Tech 100", 3600, "Tech 100 1 小时"),
    t!("usa30-updown-15m", 13230, "usa30-up-or-down-15m", "股指", "Industrial 30", 900, "Industrial 30 15 分钟"),
    t!("usa30-updown-1h", 13231, "usa30-up-or-down-1h", "股指", "Industrial 30", 3600, "Industrial 30 1 小时"),
    d!("usa30-updown-1d", "usa30", 13315, "usa30-up-or-down-daily", "股指", "Industrial 30", "Industrial 30 日涨跌"),
    t!("japan225-updown-15m", 13232, "japan225-up-or-down-15m", "股指", "Japan 225", 900, "Japan 225 15 分钟"),
    t!("japan225-updown-1h", 13233, "japan225-up-or-down-1h", "股指", "Japan 225", 3600, "Japan 225 1 小时"),
    t!("korea200-updown-15m", 13234, "korea200-up-or-down-15m", "股指", "Korea 200", 900, "Korea 200 15 分钟"),
    t!("korea200-updown-1h", 13235, "korea200-up-or-down-1h", "股指", "Korea 200", 3600, "Korea 200 1 小时"),
    d!("usa500-etf-updown-1d", "usa500-etf", 13314, "usa500-etf-daily-up-or-down", "股指", "USA500 ETF", "USA500 ETF 日涨跌"),
    d!("usa500-etf-opens-updown-1d", "usa500-etf-opens", 13312, "usa500-etf-opens-up-or-down-daily", "股指", "USA500 ETF", "USA500 ETF 开盘涨跌"),
    d!("djia-updown-1d", "djia", 10384, "dow-jones-daily-up-or-down", "股指", "Dow Jones", "Dow Jones 日涨跌"),
    d!("rut-updown-1d", "rut", 10388, "russell-2000-daily-up-or-down", "股指", "Russell 2000", "Russell 2000 日涨跌"),
    d!("nik-updown-1d", "nik", 10382, "nik-daily-up-or-down", "股指", "Nikkei 225", "Nikkei 225 日涨跌"),
    d!("hsi-updown-1d", "hsi", 10387, "hang-seng-daily-up-or-down", "股指", "Hang Seng", "Hang Seng 日涨跌"),
    d!("dax-updown-1d", "dax", 10386, "dax-daily-up-or-down", "股指", "DAX", "DAX 日涨跌"),
    d!("ukx-updown-1d", "ukx", 10385, "ftse-100-daily-up-or-down", "股指", "FTSE 100", "FTSE 100 日涨跌"),
    d!("ewy-updown-1d", "ewy", 11304, "ewy-daily-up-or-down", "股指", "EWY", "EWY 日涨跌"),
    t!("nvda-updown-15m", 13245, "nvda-up-or-down-15m", "个股", "NVDA", 900, "NVDA 15 分钟"),
    t!("nvda-updown-1h", 13246, "nvda-up-or-down-1h", "个股", "NVDA", 3600, "NVDA 1 小时"),
    t!("tsla-updown-15m", 13249, "tsla-up-or-down-15m", "个股", "TSLA", 900, "TSLA 15 分钟"),
    t!("tsla-updown-1h", 13250, "tsla-up-or-down-1h", "个股", "TSLA", 3600, "TSLA 1 小时"),
    t!("googl-updown-15m", 13247, "googl-up-or-down-15m", "个股", "GOOGL", 900, "GOOGL 15 分钟"),
    t!("googl-updown-1h", 13248, "googl-up-or-down-1h", "个股", "GOOGL", 3600, "GOOGL 1 小时"),
    t!("mstr-updown-15m", 13253, "mstr-up-or-down-15m", "个股", "MSTR", 900, "MSTR 15 分钟"),
    t!("mstr-updown-1h", 13254, "mstr-up-or-down-1h", "个股", "MSTR", 3600, "MSTR 1 小时"),
    t!("mu-updown-15m", 13259, "mu-up-or-down-15m", "个股", "MU", 900, "MU 15 分钟"),
    t!("mu-updown-1h", 13260, "mu-up-or-down-1h", "个股", "MU", 3600, "MU 1 小时"),
    d!("mu-updown-1d", "mu", 11812, "mu-daily-up-or-down", "个股", "MU", "MU 日涨跌"),
    t!("intc-updown-15m", 13255, "intc-up-or-down-15m", "个股", "INTC", 900, "INTC 15 分钟"),
    t!("intc-updown-1h", 13256, "intc-up-or-down-1h", "个股", "INTC", 3600, "INTC 1 小时"),
    t!("crcl-updown-15m", 13257, "crcl-up-or-down-15m", "个股", "CRCL", 900, "CRCL 15 分钟"),
    t!("crcl-updown-1h", 13258, "crcl-up-or-down-1h", "个股", "CRCL", 3600, "CRCL 1 小时"),
    t!("spcx-updown-15m", 13251, "spcx-up-or-down-15m", "个股", "SPCX", 900, "SPCX 15 分钟"),
    t!("spcx-updown-1h", 13252, "spcx-up-or-down-1h", "个股", "SPCX", 3600, "SPCX 1 小时"),
    d!("spcx-updown-1d", "spcx", 11979, "spcx-daily-up-or-down", "个股", "SPCX", "SPCX 日涨跌"),
    t!("ant-updown-15m", 13261, "ant-up-or-down-15m", "个股", "ANT", 900, "ANT 15 分钟"),
    t!("ant-updown-1h", 13262, "ant-up-or-down-1h", "个股", "ANT", 3600, "ANT 1 小时"),
    d!("coin-updown-1d", "coin", 10943, "coin-daily-up-or-down", "个股", "COIN", "COIN 日涨跌"),
    d!("hood-updown-1d", "hood", 10944, "hood-daily-up-or-down", "个股", "HOOD", "HOOD 日涨跌"),
    d!("pltr-updown-1d", "pltr", 10391, "pltr-daily-up-or-down", "个股", "PLTR", "PLTR 日涨跌"),
    d!("nflx-updown-1d", "nflx", 10390, "nflx-daily-up-or-down", "个股", "NFLX", "NFLX 日涨跌"),
    d!("rklb-updown-1d", "rklb", 10393, "rklb-daily-up-or-down", "个股", "RKLB", "RKLB 日涨跌"),
    d!("open-updown-1d", "open", 10392, "open-daily-up-or-down", "个股", "OPEN", "OPEN 日涨跌"),
    d!("abnb-updown-1d", "abnb", 10394, "abnb-daily-up-or-down", "个股", "ABNB", "ABNB 日涨跌"),
    d!("dxy-updown-1d", "dxy", 12625, "dxy-daily-up-or-down", "外汇", "美元指数", "美元指数 日涨跌"),
    d!("eurusd-updown-1d", "eurusd", 10405, "eurusd-daily-up-or-down", "外汇", "EUR/USD", "EUR/USD 日涨跌"),
    d!("gbpusd-updown-1d", "gbpusd", 10406, "gbpusd-daily-up-or-down", "外汇", "GBP/USD", "GBP/USD 日涨跌"),
    d!("usdjpy-updown-1d", "usdjpy", 10409, "usdjpy-daily-up-or-down", "外汇", "USD/JPY", "USD/JPY 日涨跌"),
    d!("usdchf-updown-1d", "usdchf", 10404, "usdchf-daily-up-or-down", "外汇", "USD/CHF", "USD/CHF 日涨跌"),
    d!("usdmxn-updown-1d", "usdmxn", 10408, "usdmxn-daily-up-or-down", "外汇", "USD/MXN", "USD/MXN 日涨跌"),
    d!("usdkrw-updown-1d", "usdkrw", 11306, "usdkrw-daily-up-or-down", "外汇", "USD/KRW", "USD/KRW 日涨跌"),
    d!("usdbrl-updown-1d", "usdbrl", 12090, "usdbrl-daily-up-or-down", "外汇", "USD/BRL", "USD/BRL 日涨跌"),
    d!("usdnok-updown-1d", "usdnok", 12086, "usdnok-daily-up-or-down", "外汇", "USD/NOK", "USD/NOK 日涨跌"),
    d!("usdsek-updown-1d", "usdsek", 12087, "usdsek-daily-up-or-down", "外汇", "USD/SEK", "USD/SEK 日涨跌"),
    d!("usdtry-updown-1d", "usdtry", 12089, "usdtry-daily-up-or-down", "外汇", "USD/TRY", "USD/TRY 日涨跌"),
    d!("usdzar-updown-1d", "usdzar", 12088, "usdzar-daily-up-or-down", "外汇", "USD/ZAR", "USD/ZAR 日涨跌"),
];

pub fn find(key: &str) -> Option<&'static Market> {
    let key = key.trim().to_ascii_lowercase();
    ALL.iter().find(|m| m.key == key)
}

/// 一轮的 slug 属于哪个市场: `btc-updown-5m-1796613300` → BTC 5 分钟, `usa500-up-or-down-on-december-16-2026` → USA 500 日涨跌
pub fn of_slug(slug: &str) -> Option<&'static Market> {
    if let Some((prefix, ts)) = slug.rsplit_once('-') {
        if !ts.is_empty() && ts.bytes().all(|b| b.is_ascii_digit()) {
            if let Some(m) = ALL.iter().find(|m| !m.dated() && m.key == prefix) {
                return Some(m);
            }
        }
    }
    let (stem, _) = slug.split_once("-up-or-down-on-")?;
    slug_date(slug)?;
    ALL.iter().find(|m| m.dated() && m.stem == stem)
}

/// 按时间戳命名的一轮: slug 末尾的开盘时间(Unix 秒)。按日期命名的、写得不对的是 None
pub fn slug_start(slug: &str) -> Option<i64> {
    let m = of_slug(slug)?;
    if m.dated() {
        return None;
    }
    slug.rsplit_once('-')?.1.parse().ok()
}

const MONTHS: [&str; 12] = ["january", "february", "march", "april", "may", "june", "july", "august", "september", "october", "november", "december"];

/// 按日期命名的一轮: slug 末尾的日期(`…-up-or-down-on-december-16-2026` → 2026-12-16, 是收盘那天的美东日期)
pub fn slug_date(slug: &str) -> Option<jiff::civil::Date> {
    let (_, date) = slug.split_once("-up-or-down-on-")?;
    let mut it = date.split('-');
    let (month, day, year) = (it.next()?, it.next()?, it.next()?);
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if it.next().is_some() || !digits(day) || !digits(year) || day.starts_with('0') || day.len() > 2 || year.len() != 4 {
        return None;
    }
    let month = MONTHS.iter().position(|m| *m == month)? as i8 + 1;
    let day: i8 = day.parse().ok()?;
    let year: i16 = year.parse().ok()?;
    if !(2020..=2100).contains(&year) {
        return None;
    }
    jiff::civil::Date::new(year, month, day).ok()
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
        // 商品、个股按时间戳命名的
        assert_eq!(of_slug("xau-updown-15m-1797428700").unwrap().label, "黄金 15 分钟");
        assert_eq!(of_slug("nvda-updown-1h-1797260400").unwrap().secs, 3600);
        assert_eq!(slug_start("nvda-updown-1h-1797260400"), Some(1_797_260_400));
        // 按日期命名的: 前缀相同的(usa500 / usa500-etf / usa500-etf-opens)不会认错
        assert_eq!(of_slug("usa500-up-or-down-on-december-16-2026").unwrap().key, "usa500-updown-1d");
        assert_eq!(of_slug("usa500-etf-up-or-down-on-december-15-2026").unwrap().key, "usa500-etf-updown-1d");
        assert_eq!(of_slug("usa500-etf-opens-up-or-down-on-december-15-2026").unwrap().label, "USA500 ETF 开盘涨跌");
        assert_eq!(of_slug("xauusd-up-or-down-on-december-14-2026").unwrap().label, "黄金 日涨跌");
        assert_eq!(of_slug("eurusd-up-or-down-on-january-5-2027").unwrap().kind, "外汇");
        assert_eq!(slug_start("eurusd-up-or-down-on-january-5-2027"), None);
        assert_eq!(slug_date("ng-up-or-down-on-december-14-2026").unwrap().to_string(), "2026-12-14");
        // 日期写得不对的、不认识的品种
        for bad in [
            "usa500-up-or-down-on-december-32-2026",
            "usa500-up-or-down-on-february-29-2027",
            "usa500-up-or-down-on-decembre-16-2026",
            "usa500-up-or-down-on-december-06-2026",
            "usa500-up-or-down-on-december-+6-2026",
            "usa500-up-or-down-on-december-16-26",
            "usa500-up-or-down-on-december-16-2026-x",
            "usa500-up-or-down-on-december-16",
            "doge-up-or-down-on-december-16-2026",
            "democratic-2028-presidential-odds-up-or-down-2026-12-18",
        ] {
            assert!(of_slug(bad).is_none(), "{bad}");
        }
        // 按日期命名的市场 key 不当作时间戳前缀(`usa500-updown-1d-…` 不是 Polymarket 上的轮次)
        assert!(of_slug("usa500-updown-1d-1797181200").is_none());
    }

    #[test]
    fn list_parsing() {
        assert_eq!(parse_list("").unwrap().len(), ALL.len());
        let l = parse_list("eth-updown-5m, BTC-UPDOWN-5M,eth-updown-5m").unwrap();
        assert_eq!(l.iter().map(|m| m.key).collect::<Vec<_>>(), ["eth-updown-5m", "btc-updown-5m"]);
        assert!(parse_list("doge").is_err());
        assert_eq!(parse_list("eurusd-updown-1d").unwrap()[0].label, "EUR/USD 日涨跌");
    }

    #[test]
    fn all_110() {
        assert_eq!(ALL.len(), 110);
        let count = |k: &str| ALL.iter().filter(|m| m.kind == k).count();
        assert_eq!([count("加密货币"), count("商品"), count("股指"), count("个股"), count("外汇")], [38, 12, 21, 27, 12]);
        for m in ALL {
            // 中文名以品种开头(全部市场页按品种 / 按周期合起来看靠这个)
            assert!(m.label.starts_with(&format!("{} ", m.asset)), "{}", m.key);
            if m.kind == "加密货币" {
                // 下拉框按周期分组: 每个市场的周期和组对得上
                let want = match m.secs {
                    300 | 900 => &["常用", "5 / 15 分钟"][..],
                    3600 => &["1 小时"][..],
                    14_400 => &["4 小时"][..],
                    _ => &["日涨跌"][..],
                };
                assert!(want.contains(&m.group), "{} 在 {}", m.key, m.group);
                assert!(m.key.starts_with(&m.asset.to_ascii_lowercase()) && !m.dated(), "{}", m.key);
            } else {
                // 其余的按大类分组
                assert_eq!(m.group, m.kind, "{}", m.key);
                assert!(["商品", "股指", "个股", "外汇"].contains(&m.kind), "{}", m.key);
            }
            if m.dated() {
                assert_eq!(m.key, format!("{}-updown-1d", m.stem));
                assert_eq!(m.secs, 86_400);
                assert_eq!(of_slug(&format!("{}december-16-2026", m.slug_prefix())).map(|x| x.key), Some(m.key));
            } else {
                assert!([300, 900, 3600, 14_400, 86_400].contains(&m.secs), "{}", m.key);
                assert_eq!(of_slug(&format!("{}1797260400", m.slug_prefix())).map(|x| x.key), Some(m.key));
            }
        }
        // 同一个大类的排在一起(下拉框按第一次出现的顺序分组)
        let kinds: Vec<&str> = ALL.iter().map(|m| m.kind).collect();
        let mut seen: Vec<&str> = Vec::new();
        for k in &kinds {
            if seen.last() != Some(k) {
                assert!(!seen.contains(k), "{k} 不挨着");
                seen.push(k);
            }
        }
    }

    #[test]
    fn list_windows() {
        let btc = find("btc-updown-5m").unwrap();
        let n = |k: &str, secs: i64| find(k).unwrap().rounds_in(1000, 1000 + secs);
        assert_eq!([n("btc-updown-5m", 86_400), n("eth-updown-4h", 86_400), n("sol-updown-1d", 86_400), n("sol-updown-1d", 23 * 3600)], [Some(288), Some(6), Some(1), Some(0)]);
        assert_eq!([n("nvda-updown-15m", 86_400), n("eurusd-updown-1d", 86_400)], [None, None]);
        assert_eq!(btc.end_window(1000, 2000), (1300 - 7201, 2300 + 7200));
        assert_eq!(btc.last_end(2000, 0), 2300);
        // 列出来的轮次有收盘更晚的(夏令时切换那天的日涨跌)
        assert_eq!(btc.last_end(2000, 2300 + 3600), 2300 + 3600);
        let fx = find("eurusd-updown-1d").unwrap();
        assert_eq!(fx.end_window(1000, 2000), (1000, 2000 + DATED_SPAN));
        // 周末、节假日没有轮次: 这一天到 de 就算完
        assert_eq!(fx.last_end(2000, 0), 2000);
        assert_eq!(fx.last_end(2000, 2000 + 72 * 3600), 2000 + 72 * 3600);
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
