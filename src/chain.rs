//! 钱包类型: 看一个地址在 Polygon 链上是什么(用公开的 RPC 节点, `eth_getCode` / `eth_getTransactionCount`)。
//!
//! Polymarket 上下单的地址(成交里的那个地址)有几种:
//! - 普通私钥地址(EOA): 链上没有合约代码, 自己发过交易。网页 / App 下单用的都是平台建的合约钱包,
//!   只有自己写程序、用 API(签名类型 0)下单才会直接用私钥地址, 所以**是它就肯定是 API 用户**;
//! - 存款钱包(2026-05 以后注册的账户): 由 Deposit Wallet Factory 建的合约;
//! - 邮箱 / Magic 代理钱包(老账户): 一个很短的 EIP-1167 克隆合约;
//! - Safe 钱包(老的 MetaMask 等浏览器钱包账户): GnosisSafeProxy;
//! - 其他合约。
//!
//! 后面三种(加上存款钱包)网页下单和 API 下单都用同一个地址, **从链上看不出是不是用 API**。
//! 钱包类型不会变, 查一次存进缓存就行(没部署的除外, 隔一阵再查)。

use std::collections::HashMap;
use std::time::Duration;

use serde_json::{json, Value};

/// 默认用的公开 Polygon RPC(不需要 Key)
pub const DEFAULT_RPC: &str = "https://polygon-bor-rpc.publicnode.com";
/// 一次批量请求最多问几个地址
pub const BATCH: usize = 50;

/// Polymarket Deposit Wallet Factory 0x00000000000Fb5C9ADea0298D729A0CB3823Cc07(存款钱包的代码里带着它)
const DEPOSIT_FACTORY: &str = "0fb5c9adea0298d729a0cb3823cc07";
/// 邮箱 / Magic 代理钱包克隆的那份实现合约
const MAGIC_IMPL: &str = "44e999d5c2f66ef0861317f9a4805ac2e90aeb4f";
/// GnosisSafeProxy 代码里的 masterCopy() 选择子(0.8.x 为 530ca43760e11b, 早期 0.7.x 为 a619486e)
const SAFE_PROXY: &str = "530ca43760e11b";
const SAFE_PROXY_LEGACY: &str = "a619486e";

/// 按链上代码判断钱包类型; `nonce` 是这个地址自己发过几笔交易。
/// 返回 eoa / deposit / proxy / safe / contract / none(没有代码也没发过交易: 多半是还没部署的平台钱包, 看不出来)
pub fn classify(code: &str, nonce: u64) -> &'static str {
    let c = code.trim().trim_start_matches("0x").to_ascii_lowercase();
    if c.is_empty() {
        return if nonce > 0 { "eoa" } else { "none" };
    }
    // EIP-7702: 私钥地址把代码委托给了某个合约, 仍然是私钥地址
    if c.starts_with("ef0100") && c.len() == 46 {
        return "eoa";
    }
    if c.contains(DEPOSIT_FACTORY) {
        return "deposit";
    }
    if c.contains(MAGIC_IMPL) {
        return "proxy";
    }
    if c.contains(SAFE_PROXY) || (c.len() <= 512 && c.contains(SAFE_PROXY_LEGACY)) {
        return "safe";
    }
    "contract"
}

/// 中文名(导出 CSV、接口里用)
pub fn name(kind: &str) -> &'static str {
    match kind {
        "eoa" => "私钥钱包(API)",
        "deposit" => "存款钱包",
        "proxy" => "邮箱代理钱包",
        "safe" => "Safe 钱包",
        "contract" => "其他合约",
        "none" => "未部署",
        _ => "",
    }
}

pub struct Rpc {
    agent: ureq::Agent,
    /// 页面上现查用的: 超时短、不重试(查不了页面就先显示"没查", 不能让页面一直转圈)
    quick: ureq::Agent,
    url: String,
}

fn agent(secs: u64, https_only: bool) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(secs)))
        .http_status_as_error(false)
        .max_redirects(0)
        .https_only(https_only)
        .user_agent(concat!("poly-pnl/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

/// 记日志时把 RPC 地址里的路径和参数(可能带 API Key)藏起来, 只留 scheme://host
pub fn redact_url(url: &str) -> String {
    let trimmed = url.trim();
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host = host.rsplit_once('@').map(|(_, h)| h).unwrap_or(host);
        if !host.is_empty() {
            return format!("{scheme}://{host}");
        }
    }
    "<rpc>".to_string()
}

impl Rpc {
    pub fn new(url: &str) -> Rpc {
        let u = url.trim().to_string();
        let https_only = u.starts_with("https://");
        Rpc { agent: agent(25, https_only), quick: agent(4, https_only), url: u }
    }

    /// 一次批量请求: 每个地址调一次 `method(地址, "latest")`, 返回 地址 → 结果(十六进制字符串)。
    /// 单个地址出错的不放进结果(下次再查), 不会当成"没有代码"。
    fn batch(&self, method: &str, wallets: &[&str], quick: bool) -> Result<HashMap<String, String>, String> {
        let body: Vec<Value> = wallets.iter().map(|w| json!({"jsonrpc": "2.0", "id": w, "method": method, "params": [w, "latest"]})).collect();
        let mut last = String::new();
        let (agent, tries) = if quick { (&self.quick, 1) } else { (&self.agent, 3) };
        for attempt in 0..tries {
            if attempt > 0 {
                std::thread::sleep(Duration::from_secs(2 * attempt));
            }
            let mut resp = match agent.post(&self.url).header("Content-Type", "application/json").send(Value::Array(body.clone()).to_string()) {
                Ok(r) => r,
                Err(e) => {
                    last = format!("网络错误: {e}");
                    continue;
                }
            };
            let status = resp.status().as_u16();
            let text = match resp.body_mut().with_config().limit(8 * 1024 * 1024).read_to_string() {
                Ok(t) => t,
                Err(e) => {
                    last = format!("读取响应失败: {e}");
                    continue;
                }
            };
            if status != 200 {
                last = format!("HTTP {status}: {}", text.chars().take(200).collect::<String>());
                if status == 429 || status >= 500 {
                    continue;
                }
                break;
            }
            let v: Value = serde_json::from_str(&text).map_err(|e| format!("RPC 返回的不是 JSON ({e})"))?;
            let Some(arr) = v.as_array() else {
                // 有的节点限流时也会返回 HTTP 200 JSON-RPC error 对象, 允许重试一次
                last = format!("RPC 返回错误或不支持批量: {}", text.chars().take(200).collect::<String>());
                if v.get("error").is_some() && attempt + 1 < tries {
                    continue;
                }
                return Err(last);
            };
            let mut out = HashMap::new();
            for o in arr {
                if let (Some(id), Some(res)) = (o.get("id").and_then(Value::as_str), o.get("result").and_then(Value::as_str)) {
                    out.insert(id.to_ascii_lowercase(), res.to_string());
                }
            }
            if !wallets.is_empty() && out.is_empty() && attempt + 1 < tries {
                last = format!("RPC 批量返回全错({} 条)", arr.len());
                continue;
            }
            return Ok(out);
        }
        Err(format!("问 RPC {} 失败: {last}", redact_url(&self.url)))
    }

    /// 查一批地址的钱包类型(每 50 个一次请求); 返回查出来的 (地址, 类型)(没查出来的不在里面),
    /// 和中途出的错(出错前查出来的照样返回)。`quick`: 页面上现查, 超时短、不重试
    pub fn kinds(&self, wallets: &[String], quick: bool) -> (Vec<(String, &'static str)>, Option<String>) {
        let mut out = Vec::new();
        for chunk in wallets.chunks(BATCH) {
            match self.kinds_chunk(chunk, quick, &mut out) {
                Ok(()) => {}
                Err(e) => return (out, Some(e)),
            }
        }
        (out, None)
    }

    fn kinds_chunk(&self, chunk: &[String], quick: bool, out: &mut Vec<(String, &'static str)>) -> Result<(), String> {
        let lower: Vec<String> = chunk.iter().map(|w| w.to_ascii_lowercase()).collect();
        let ws: Vec<&str> = lower.iter().map(String::as_str).collect();
        let codes = self.batch("eth_getCode", &ws, quick)?;
        // 没有代码的再看发没发过交易(没部署的平台钱包也没有代码, 但它自己从不发交易)
        let empty: Vec<&str> = ws.iter().copied().filter(|w| codes.get(*w).map(|c| c.trim_start_matches("0x").is_empty()).unwrap_or(false)).collect();
        let nonces = if empty.is_empty() { HashMap::new() } else { self.batch("eth_getTransactionCount", &empty, quick)? };
        for w in ws {
            let Some(code) = codes.get(w) else { continue };
            let bare = code.trim_start_matches("0x");
            let nonce = if bare.is_empty() {
                match nonces.get(w).and_then(|n| u64::from_str_radix(n.trim_start_matches("0x"), 16).ok()) {
                    Some(n) => n,
                    None => continue,
                }
            } else {
                0
            };
            out.push((w.to_string(), classify(code, nonce)));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 链上真实的代码(2026-12 取的)
    const DEPOSIT_1967: &str = "0x363d3d373d3d363d7f360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc545af43d6000803e6038573d6000fd5b3d6000f300000000000000000000000000000000000fb5c9adea0298d729a0cb3823cc07000000000000000000000000e0d9f6ec138df67fb06293190244ec7adc8e696f";
    const DEPOSIT_BEACON: &str = "0x363d3d373d3d363d602036600436635c60da1b60e01b36527fa3f0ad74e5423aebfd80d3ef4346578335a9a72aeaee59ff6cb3582b35133d50545afa5036515af43d6000803e604d573d6000fd5b3d6000f300000000000000000000000000000000000fb5c9adea0298d729a0cb3823cc07000000000000000000000000de64becd2167cf51360580600a36baeb70a58913";
    const MAGIC: &str = "0x363d3d373d3d3d363d7344e999d5c2f66ef0861317f9a4805ac2e90aeb4f5af43d82803e903d91602b57fd5bf3";
    const SAFE: &str = "0x6080604052600080546001600160a01b0316813563530ca43760e11b1415602857808252602082f35b3682833781823684845af490503d82833e806041573d82fd5b503d81f3fea264697066735822122015938e3bf2c49f5df5c1b7f9569fa85cc5d6f3074bb258a2dc0c7e299bc9e33664736f6c63430008040033";

    #[test]
    fn kinds_from_code() {
        assert_eq!(classify(DEPOSIT_1967, 0), "deposit");
        assert_eq!(classify(DEPOSIT_BEACON, 0), "deposit");
        assert_eq!(classify(MAGIC, 0), "proxy");
        assert_eq!(classify(SAFE, 0), "safe");
        assert_eq!(classify(&MAGIC.to_uppercase().replace("0X", "0x"), 0), "proxy");
        assert_eq!(classify("0x6080604052348015600f57600080fd5b", 0), "contract");
    }

    #[test]
    fn empty_code_needs_transactions() {
        assert_eq!(classify("0x", 12), "eoa");
        assert_eq!(classify("", 1), "eoa");
        // 没代码也没发过交易: 可能是还没部署的平台钱包, 不能说是 API
        assert_eq!(classify("0x", 0), "none");
        // EIP-7702 委托过的私钥地址
        assert_eq!(classify("0xef010063c0c19a282a1b52b07dd5a65b58948a07dae32b", 0), "eoa");
    }

    #[test]
    fn names() {
        assert_eq!(name("eoa"), "私钥钱包(API)");
        assert_eq!(name("deposit"), "存款钱包");
        assert_eq!(name("x"), "");
    }

    #[test]
    fn redacts_rpc_secrets() {
        assert_eq!(redact_url("https://polygon-mainnet.g.alchemy.com/v2/secret-key-123"), "https://polygon-mainnet.g.alchemy.com");
        assert_eq!(redact_url("https://user:pass@rpc.example.com:8545/?apiKey=xyz"), "https://rpc.example.com:8545");
        assert_eq!(redact_url("not-a-url"), "<rpc>");
    }

    #[test]
    fn legacy_safe_proxy_and_size_bound() {
        // 含 legacy masterCopy() 选择器 a619486e 且长度 <= 512B 时识别为 safe
        let small = format!("0x{}a619486e{}", "00".repeat(32), "00".repeat(32));
        assert_eq!(classify(&small, 0), "safe");
        // > 512B (超过 1024 hex chars) 不按小代理合约误判
        let large = format!("0x6080604052{}a619486e{}", "00".repeat(300), "00".repeat(300));
        assert_eq!(classify(&large, 0), "contract");
    }
}
