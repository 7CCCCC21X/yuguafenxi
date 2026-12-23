//! 一轮的逐笔成交, 压成一小块二进制存进缓存。对手方、按成交价位的盈亏、单轮复盘都从这里读, 不用再问接口。
//!
//! Polymarket 的每一笔撮合(一个交易哈希)正好有一个吃单方和若干个挂单方, 成交接口里每一方各一条记录。
//! 这里按撮合分组存: 同一笔撮合的几条排在一起, 吃单的在前。
//!
//! 格式(版本 1, 整数都是 LEB128 变长编码):
//!
//! ```text
//! u8      版本
//! varint  地址个数 N, 接着 N × 20 字节地址
//! varint  成交条数, 每条:
//!   varint  地址序号
//!   u8      标记: bit0 买入, bit1 Down, bit2 吃单, bit3 新的一笔撮合开始
//!   varint  时间 − 开盘时间(秒, zigzag)
//!   varint  份数 × 1e6
//!   varint  价格 × 1e9
//! ```
//!
//! 一条大约 10 字节; 一天 BTC / ETH / SOL / XRP 那 20 个市场全部成交一百多万条, 二三十 MB(后加的 90 个成交少得多)。

use std::collections::HashMap;

use crate::api::Fill;

const VERSION: u8 = 1;
const F_BUY: u8 = 1;
const F_DOWN: u8 = 2;
const F_TAKER: u8 = 4;
const F_GROUP: u8 = 8;

/// 解出来的一条成交
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TapeFill {
    /// `Tape::wallets` 里的序号
    pub wallet: u32,
    pub buy: bool,
    /// 0 = Up, 1 = Down
    pub outcome: u8,
    pub taker: bool,
    pub ts: i64,
    pub size: f64,
    pub price: f64,
    /// 第几笔撮合(同一笔撮合的几条相同)
    pub group: u32,
}

#[derive(Debug, Clone, Default)]
pub struct Tape {
    /// 小写 0x 地址
    pub wallets: Vec<String>,
    pub fills: Vec<TapeFill>,
}

fn put_var(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn zig(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

fn unzig(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

fn wallet_bytes(w: &str) -> Option<[u8; 20]> {
    let hex = w.strip_prefix("0x").unwrap_or(w);
    let v = hex::decode(hex).ok()?;
    v.try_into().ok()
}

/// 把一轮的成交编码(fills 是这一轮的全部记录, 顺序随意)
pub fn encode(fills: &[&Fill], start_ts: i64) -> Vec<u8> {
    // 撮合分组: 交易哈希相同的是同一笔; 没有哈希的各自一组
    let keys: Vec<String> = fills.iter().enumerate().map(|(i, f)| if f.tx.is_empty() { format!("#{i}") } else { f.tx.clone() }).collect();
    let mut first: HashMap<&str, i64> = HashMap::new();
    for (k, f) in keys.iter().zip(fills) {
        let e = first.entry(k.as_str()).or_insert(f.ts);
        if f.ts < *e {
            *e = f.ts;
        }
    }
    let mut order: Vec<usize> = (0..fills.len()).filter(|&i| wallet_bytes(&fills[i].wallet).is_some()).collect();
    order.sort_by(|&a, &b| {
        let (fa, fb) = (fills[a], fills[b]);
        (first[keys[a].as_str()], keys[a].as_str(), !fa.taker, fa.ts, fa.wallet.as_str())
            .cmp(&(first[keys[b].as_str()], keys[b].as_str(), !fb.taker, fb.ts, fb.wallet.as_str()))
            .then(fa.size.total_cmp(&fb.size))
            // 还一样的(同一笔里同一个地址两边都有): 排死, 不然接口给的顺序一变, 同样的成交会被当成内容变了
            .then((fa.outcome, fa.buy).cmp(&(fb.outcome, fb.buy)))
            .then(fa.price.total_cmp(&fb.price))
    });
    let mut index: HashMap<&str, u32> = HashMap::new();
    let mut wallets: Vec<[u8; 20]> = Vec::new();
    for &i in &order {
        let w = fills[i].wallet.as_str();
        if !index.contains_key(w) {
            index.insert(w, wallets.len() as u32);
            wallets.push(wallet_bytes(w).unwrap());
        }
    }
    let mut out = Vec::with_capacity(16 + wallets.len() * 20 + order.len() * 11);
    out.push(VERSION);
    put_var(&mut out, wallets.len() as u64);
    for w in &wallets {
        out.extend_from_slice(w);
    }
    put_var(&mut out, order.len() as u64);
    let mut last_key: Option<&str> = None;
    for &i in &order {
        let f = fills[i];
        let k = keys[i].as_str();
        let mut flags = 0u8;
        if f.buy {
            flags |= F_BUY;
        }
        if f.outcome == 1 {
            flags |= F_DOWN;
        }
        if f.taker {
            flags |= F_TAKER;
        }
        if last_key != Some(k) {
            flags |= F_GROUP;
            last_key = Some(k);
        }
        put_var(&mut out, index[f.wallet.as_str()] as u64);
        out.push(flags);
        put_var(&mut out, zig(f.ts - start_ts));
        put_var(&mut out, (f.size.max(0.0) * 1e6).round() as u64);
        put_var(&mut out, (f.price.clamp(0.0, 1.0) * 1e9).round() as u64);
    }
    out
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn byte(&mut self) -> Option<u8> {
        let v = *self.b.get(self.at)?;
        self.at += 1;
        Some(v)
    }
    fn var(&mut self) -> Option<u64> {
        let mut v = 0u64;
        let mut shift = 0;
        loop {
            let b = self.byte()?;
            if shift >= 64 || (shift == 63 && b > 1) {
                return None;
            }
            v |= ((b & 0x7f) as u64) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
            shift += 7;
        }
    }
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }
}

/// 是不是这个版本写的(第一个字节是版本号): 解不出来时分清"数据坏了"和"更新的版本写的、这个版本不认识"
pub fn is_current(b: &[u8]) -> bool {
    b.first() == Some(&VERSION)
}

/// 解码; 数据坏了返回 None
pub fn decode(b: &[u8], start_ts: i64) -> Option<Tape> {
    let mut r = Reader { b, at: 0 };
    if r.byte()? != VERSION {
        return None;
    }
    let nw = usize::try_from(r.var()?).ok()?;
    if nw > b.len() / 20 {
        return None;
    }
    let mut wallets = Vec::with_capacity(nw);
    for _ in 0..nw {
        wallets.push(format!("0x{}", hex::encode(r.take(20)?)));
    }
    let nf = usize::try_from(r.var()?).ok()?;
    if nf > b.len() {
        return None;
    }
    let mut fills = Vec::with_capacity(nf);
    let mut group = 0u32;
    for i in 0..nf {
        let wallet = u32::try_from(r.var()?).ok()?;
        if wallet as usize >= nw {
            return None;
        }
        let flags = r.byte()?;
        if flags & F_GROUP != 0 && i > 0 {
            group = group.checked_add(1)?;
        }
        let ts = start_ts.checked_add(unzig(r.var()?))?;
        let size = r.var()? as f64 / 1e6;
        let price = r.var()? as f64 / 1e9;
        fills.push(TapeFill { wallet, buy: flags & F_BUY != 0, outcome: (flags & F_DOWN != 0) as u8, taker: flags & F_TAKER != 0, ts, size, price, group });
    }
    if r.at != b.len() {
        return None;
    }
    Some(Tape { wallets, fills })
}

impl Tape {
    pub fn index_of(&self, wallet: &str) -> Option<u32> {
        self.wallets.iter().position(|w| w == wallet).map(|i| i as u32)
    }

    /// 还原成 `Fill`(单轮复盘用); 交易哈希换成撮合序号
    pub fn to_fills(&self, slug: &str, condition_id: &str) -> Vec<Fill> {
        self.fills
            .iter()
            .map(|f| Fill {
                condition_id: condition_id.to_string(),
                slug: slug.to_string(),
                wallet: self.wallets[f.wallet as usize].clone(),
                buy: f.buy,
                outcome: f.outcome,
                size: f.size,
                price: f.price,
                ts: f.ts,
                tx: format!("g{}", f.group),
                taker: f.taker,
                name: String::new(),
            })
            .collect()
    }

    /// 按撮合分组: 每组 (起, 止) 下标(fills 里同一组是连续的)
    pub fn groups(&self) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut s = 0;
        for i in 1..=self.fills.len() {
            if i == self.fills.len() || self.fills[i].group != self.fills[s].group {
                out.push((s, i));
                s = i;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn fill(w: &str, buy: bool, outcome: u8, size: f64, price: f64, ts: i64, tx: &str, taker: bool) -> Fill {
        Fill {
            condition_id: "c".into(),
            slug: "s".into(),
            wallet: w.into(),
            buy,
            outcome,
            size,
            price,
            ts,
            tx: tx.into(),
            taker,
            name: String::new(),
        }
    }

    #[test]
    fn round_trip() {
        let a = "0x00000000000000000000000000000000000000aa";
        let b = "0x00000000000000000000000000000000000000bb";
        let c = "0x00000000000000000000000000000000000000cc";
        let fills = [
            fill(b, true, 1, 100.0, 0.4, 1005, "t1", false),
            fill(a, true, 0, 150.0, 0.6, 1005, "t1", true),
            fill(c, false, 0, 50.0, 0.6, 1005, "t1", false),
            fill(c, true, 0, 748.333334, 0.001403118, 990, "t0", true),
            fill(a, true, 1, 748.333334, 0.998, 990, "t0", false),
        ];
        let refs: Vec<&Fill> = fills.iter().collect();
        let blob = encode(&refs, 1000);
        let t = decode(&blob, 1000).unwrap();
        assert_eq!(t.fills.len(), 5);
        // 早的撮合在前, 吃单的在组里第一个
        assert_eq!(t.wallets[t.fills[0].wallet as usize], c);
        assert!(t.fills[0].taker && t.fills[0].group == 0 && t.fills[0].ts == 990);
        assert_eq!(t.fills[1].group, 0);
        assert!(t.fills[2].taker && t.fills[2].group == 1);
        assert_eq!(t.groups(), vec![(0, 2), (2, 5)]);
        assert!((t.fills[0].size - 748.333334).abs() < 1e-9);
        assert!((t.fills[0].price - 0.001403118).abs() < 1e-12);
        let back = t.to_fills("s", "c");
        assert_eq!(back[3].wallet, b);
        assert!(back[3].buy && back[3].outcome == 1 && !back[3].taker);
        assert_eq!(back[2].tx, back[4].tx);
        assert!(decode(&blob[..blob.len() - 3], 1000).is_none());
        assert!(decode(&[], 0).is_none());
    }

    /// 接口给的顺序变了, 存出来的还是一个字节不差(同一笔里同一个地址有几份、份数还一样的也是), 不然会当成内容变了重新统计
    #[test]
    fn same_fills_in_any_order_encode_the_same() {
        let (a, b) = ("0x00000000000000000000000000000000000000aa", "0x00000000000000000000000000000000000000bb");
        let fills = [
            fill(b, true, 0, 15.0, 0.6, 5, "t", true),
            fill(a, true, 1, 5.0, 0.4, 5, "t", false),
            fill(a, false, 0, 5.0, 0.6, 5, "t", false),
            fill(a, false, 0, 5.0, 0.59, 5, "t", false),
        ];
        let want = encode(&fills.iter().collect::<Vec<_>>(), 0);
        for order in [[1, 0, 2, 3], [3, 2, 1, 0], [2, 3, 0, 1], [0, 3, 1, 2]] {
            assert_eq!(encode(&order.map(|i: usize| &fills[i]), 0), want, "{order:?}");
        }
    }

    #[test]
    fn varints() {
        for v in [0i64, 1, -1, 63, -64, 1 << 40, -(1 << 40)] {
            assert_eq!(unzig(zig(v)), v);
        }
        let mut out = Vec::new();
        put_var(&mut out, 300);
        assert_eq!(out, vec![0xac, 0x02]);
    }

    #[test]
    fn decode_rejects_overflow_and_trailing() {
        let a = "0x00000000000000000000000000000000000000aa";
        let f = fill(a, true, 0, 10.0, 0.5, 1005, "t1", true);
        let blob = encode(&[&f], 1000);
        assert!(decode(&blob, 1000).is_some());

        // 末尾多余字节必须拒绝
        let mut extra = blob.clone();
        extra.push(0x00);
        assert!(decode(&extra, 1000).is_none());

        // wallet 索引超出 u32(1<<32 会截断为 0)必须拒绝
        let mut bad_wallet = vec![VERSION, 1];
        bad_wallet.extend_from_slice(&[0u8; 20]);
        put_var(&mut bad_wallet, 1); // nf = 1
        put_var(&mut bad_wallet, 1u64 << 32); // overflows u32
        bad_wallet.push(F_BUY | F_GROUP);
        put_var(&mut bad_wallet, zig(0));
        put_var(&mut bad_wallet, 1_000_000);
        put_var(&mut bad_wallet, 500_000_000);
        assert!(decode(&bad_wallet, 1000).is_none());

        // 时间戳加法溢出必须拒绝
        let mut bad_ts = vec![VERSION, 1];
        bad_ts.extend_from_slice(&[0u8; 20]);
        put_var(&mut bad_ts, 1);
        put_var(&mut bad_ts, 0);
        bad_ts.push(F_BUY | F_GROUP);
        put_var(&mut bad_ts, zig(100));
        put_var(&mut bad_ts, 1_000_000);
        put_var(&mut bad_ts, 500_000_000);
        assert!(decode(&bad_ts, i64::MAX - 10).is_none());
    }
}
