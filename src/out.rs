//! 大结果边算边写: JSON 写到哪一行才算哪一行, 边写边压缩, 不先在内存里摊开一整份。
//! 写的时候顺手给每个带 "wallet" 的对象加上钱包类型 "wk"(查过的才有; 见 chain.rs)。

use std::collections::HashMap;
use std::io::{self, BufWriter, Write};

use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Serialize, Serializer};
use serde_json::ser::{CharEscape, CompactFormatter, Formatter};

/// 一长串东西: 写到哪一个才算哪一个
pub struct Each<F>(pub F);

impl<T: Serialize, I: Iterator<Item = T>, F: Fn() -> I> Serialize for Each<F> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq((self.0)())
    }
}

/// 写 JSON 时盯着 "wallet" 这个键, 它的值写完就在后面补上钱包类型
struct Tag<'a> {
    kinds: &'a HashMap<String, String>,
    in_key: bool,
    /// 这个字符串写了几段了(中间有转义的会分成几段)
    parts: u32,
    /// 刚写的键是 "wallet"
    wallet: bool,
    kind: Option<&'a str>,
}

impl Formatter for Tag<'_> {
    fn begin_object_key<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.in_key = true;
        self.wallet = false;
        if first {
            Ok(())
        } else {
            w.write_all(b",")
        }
    }
    fn end_object_key<W: ?Sized + Write>(&mut self, _w: &mut W) -> io::Result<()> {
        self.in_key = false;
        Ok(())
    }
    fn begin_string<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.parts = 0;
        self.kind = None;
        w.write_all(b"\"")
    }
    fn write_string_fragment<W: ?Sized + Write>(&mut self, w: &mut W, s: &str) -> io::Result<()> {
        self.parts += 1;
        if self.in_key {
            self.wallet = self.parts == 1 && s == "wallet";
        } else if self.wallet && self.parts == 1 {
            self.kind = self.kinds.get(s).map(String::as_str);
        }
        w.write_all(s.as_bytes())
    }
    fn write_char_escape<W: ?Sized + Write>(&mut self, w: &mut W, c: CharEscape) -> io::Result<()> {
        self.parts += 1;
        self.wallet &= !self.in_key;
        self.kind = None;
        CompactFormatter.write_char_escape(w, c)
    }
    fn begin_array<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        self.wallet = false;
        w.write_all(b"[")
    }
    fn end_object_value<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        if let Some(k) = self.kind.take().filter(|_| self.wallet) {
            write!(w, ",\"wk\":\"{k}\"")?;
        }
        self.wallet = false;
        Ok(())
    }
}

/// 一份正在写的响应(压缩好的 JSON)
pub struct Out<'a> {
    gz: BufWriter<GzEncoder<Vec<u8>>>,
    kinds: &'a HashMap<String, String>,
}

impl<'a> Out<'a> {
    /// `kinds`: 地址 → 钱包类型
    pub fn new(kinds: &'a HashMap<String, String>) -> Out<'a> {
        Out { gz: BufWriter::with_capacity(16 * 1024, GzEncoder::new(Vec::new(), Compression::new(1))), kinds }
    }
    pub fn write<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), String> {
        let tag = Tag { kinds: self.kinds, in_key: false, parts: 0, wallet: false, kind: None };
        v.serialize(&mut serde_json::Serializer::with_formatter(&mut self.gz, tag)).map_err(|e| format!("写结果出错: {e}"))
    }
    /// 写完了: 压缩好的整份
    pub fn finish(self) -> Result<Vec<u8>, String> {
        let gz = self.gz.into_inner().map_err(|e| format!("压缩出错: {e}"))?;
        let mut v = gz.finish().map_err(|e| format!("压缩出错: {e}"))?;
        v.shrink_to_fit();
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use serde_json::{json, Value};

    use super::*;

    fn written<T: Serialize>(v: &T, kinds: &HashMap<String, String>) -> Value {
        let mut o = Out::new(kinds);
        o.write(v).unwrap();
        let gz = o.finish().unwrap();
        let mut s = String::new();
        flate2::read::GzDecoder::new(&gz[..]).read_to_string(&mut s).unwrap();
        serde_json::from_str(&s).unwrap()
    }

    /// 每个带 wallet 的对象都贴上(嵌在里面的、在数组里的也是), 别的一个字都不变
    #[test]
    fn wallets_get_their_kind() {
        let kinds: HashMap<String, String> = [("0xa", "eoa"), ("0xb", "safe"), ("wallet", "x")].map(|(a, b)| (a.to_string(), b.to_string())).into();
        let v = json!({
            "wallet": "0xa", "name": "wallet", "z": 1.5,
            "rows": [{"wallet": "0xb", "pnl": -0.5}, {"wallet": "0xc"}, {"wallet": null}, {"wallet": {"name": "0xa"}}, {"wallet": ["0xa"]}, {"other": "0xa"}, ["wallet", "0xa"]],
            "wallet\"wallet": "0xa", "wallet\n": "0xb", "empty": {}, "s": "带\"引号\"和\\ 换\n行",
        });
        let mut want = v.clone();
        want["wk"] = json!("eoa");
        want["rows"][0]["wk"] = json!("safe");
        assert_eq!(written(&v, &kinds), want);
        assert_eq!(written(&v, &HashMap::new()), v);
    }

    #[test]
    fn long_lists_are_written_one_by_one() {
        let kinds = HashMap::from([("0x5".to_string(), "eoa".to_string())]);
        let made = std::cell::Cell::new(0);
        let list = Each(|| (0..1000).map(|i| (made.set(made.get() + 1), json!({"wallet": format!("0x{i}")})).1));
        let v = written(&list, &kinds);
        assert_eq!((made.get(), v.as_array().unwrap().len()), (1000, 1000));
        assert_eq!((&v[5]["wk"], &v[6]["wk"], &v[999]["wallet"]), (&json!("eoa"), &Value::Null, &json!("0x999")));
        assert_eq!(written(&Each(std::iter::empty::<Value>), &kinds), json!([]));
    }
}
