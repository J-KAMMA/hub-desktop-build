//! The on-chain half of the checks of a silent agent purchase (AGENTS.md "Any chain and token for agent purchases", 2026-12-07).
//!
//! The device never trusts a seller's figures for a token it has not read: before a purchase may skip the prompt, at least
//! two public RPC hosts of the chain must answer alike. Each host's `eth_chainId` is the chain, the token has code, its
//! `decimals()` and `symbol()` are the same on every host (and equal Commerce's entry, which `agent_shop` compares), and the
//! transfer probe of RealDEX (`apps/hub/lib/realdex/transfer-check.ts`, same bytecode and peer) shows that a transfer of the
//! token is exact: this wallet, given the probe code in an `eth_call` state override, moves a thousandth of its balance to the
//! peer and gets it back, and both balance changes equal the amount sent. Fee-on-transfer and rebasing tokens, tokens that
//! block the transfer, a wallet that holds too little to probe, a host that fails and hosts that disagree all end in a prompt.
//!
//! Nothing here signs, sends or deploys; the calls change no state. The hosts are the public ones of
//! `ui/realdex-hosts.json` (the closed list the webview's DEX screen may reach); fewer than two of them for a chain means no
//! silent purchase on that chain. Nothing here logs.

use serde_json::{json, Value};

// The RealDEX host list is embedded only in a `dex` build (2026-12-12, development-only DEX). Without it the list is
// this file's own `CHAINS` table, which is already compile-time and closed.
#[cfg(feature = "dex")]
const HOSTS_JSON: &str = include_str!("../../ui/realdex-hosts.json");

/// The transfer probe (TransferProbe.sol), and the peer address it sends to. Identical to RealDEX's `transfer-check.ts`.
const TRANSFER_PROBE_CODE: &str = "0x608060405234801561001057600080fd5b50600436106100365760003560e01c8063280820481461003b578063ec8b283c1461006d575b600080fd5b61004e6100493660046104bb565b610082565b6040805193845260208401929092529082015260600160405180910390f35b61008061007b3660046104ee565b610389565b005b6040516370a0823160e01b8152306004820152600090819081906103e8906001600160a01b038716906370a0823190602401602060405180830381865afa1580156100d1573d6000803e3d6000fd5b505050506040513d601f19601f820116820180604052508101906100f5919061052a565b6100ff9190610543565b92506000831161013e5760405162461bcd60e51b8152602060048201526005602482015264656d70747960d81b60448201526064015b60405180910390fd5b6040516370a0823160e01b81526001600160a01b038581166004830152600091908716906370a0823190602401602060405180830381865afa158015610188573d6000803e3d6000fd5b505050506040513d601f19601f820116820180604052508101906101ac919061052a565b90506101b9868686610399565b6040516370a0823160e01b81526001600160a01b0386811660048301528291908816906370a0823190602401602060405180830381865afa158015610202573d6000803e3d6000fd5b505050506040513d601f19601f82011682018060405250810190610226919061052a565b6102309190610565565b6040516370a0823160e01b81523060048201529093506000906001600160a01b038816906370a0823190602401602060405180830381865afa15801561027a573d6000803e3d6000fd5b505050506040513d601f19601f8201168201806040525081019061029e919061052a565b604051633b22ca0f60e21b81526001600160a01b038981166004830152306024830152604482018790529192509087169063ec8b283c90606401600060405180830381600087803b1580156102f257600080fd5b505af1158015610306573d6000803e3d6000fd5b50506040516370a0823160e01b81523060048201528392506001600160a01b038a1691506370a0823190602401602060405180830381865afa158015610350573d6000803e3d6000fd5b505050506040513d601f19601f82011682018060405250810190610374919061052a565b61037e9190610565565b925050509250925092565b610394838383610399565b505050565b604080516001600160a01b038481166024830152604480830185905283518084039091018152606490920183526020820180516001600160e01b031663a9059cbb60e01b17905291516000928392908716916103f5919061058c565b6000604051808303816000865af19150503d8060008114610432576040519150601f19603f3d011682016040523d82523d6000602084013e610437565b606091505b509150915081801561046157508051158061046157508080602001905181019061046191906105bb565b6104985760405162461bcd60e51b81526020600482015260086024820152673a3930b739b332b960c11b6044820152606401610135565b5050505050565b80356001600160a01b03811681146104b657600080fd5b919050565b600080604083850312156104ce57600080fd5b6104d78361049f565b91506104e56020840161049f565b90509250929050565b60008060006060848603121561050357600080fd5b61050c8461049f565b925061051a6020850161049f565b9150604084013590509250925092565b60006020828403121561053c57600080fd5b5051919050565b60008261056057634e487b7160e01b600052601260045260246000fd5b500490565b8181038181111561058657634e487b7160e01b600052601160045260246000fd5b92915050565b6000825160005b818110156105ad5760208186018101518583015201610593565b506000920191825250919050565b6000602082840312156105cd57600080fd5b815180151581146105dd57600080fd5b939250505056";
const TRANSFER_PROBE_PEER: &str = "0x5eed00000000000000000000000000000000f00d";
const PROBE_SELECTOR: &str = "0x28082048";
/// A wallet below this balance (atomic) cannot be probed: a thousandth of it would be zero.
const MIN_PROBE_BALANCE: u128 = 1000;

/// (chain id, the chain's native symbol, public RPC hosts). The native symbol is what a native price must be quoted in; the
/// chains and hosts are those of `apps/smart-wallet-contracts/scripts/lib/marketplace-chains.mjs` plus Base Sepolia.
const CHAINS: &[(u64, &str, &[&str])] = &[
    (1, "ETH", &["https://ethereum-rpc.publicnode.com", "https://eth.drpc.org"]),
    (10, "ETH", &["https://mainnet.optimism.io", "https://optimism-rpc.publicnode.com"]),
    (56, "BNB", &["https://bsc-rpc.publicnode.com", "https://bsc-dataseed.bnbchain.org"]),
    (100, "xDAI", &["https://rpc.gnosischain.com", "https://gnosis-rpc.publicnode.com"]),
    (130, "ETH", &["https://mainnet.unichain.org", "https://unichain-rpc.publicnode.com"]),
    (137, "POL", &["https://polygon-bor-rpc.publicnode.com", "https://polygon.drpc.org"]),
    (143, "MON", &["https://rpc.monad.xyz", "https://monad-mainnet.drpc.org"]),
    (324, "ETH", &["https://mainnet.era.zksync.io", "https://zksync.drpc.org"]),
    (480, "ETH", &["https://worldchain-mainnet.g.alchemy.com/public", "https://480.rpc.thirdweb.com"]),
    (999, "HYPE", &["https://hyperliquid.drpc.org", "https://rpc.hyperlend.finance/archive"]),
    (8453, "ETH", &["https://mainnet.base.org", "https://base-rpc.publicnode.com"]),
    (42161, "ETH", &["https://arb1.arbitrum.io/rpc", "https://arbitrum-one-rpc.publicnode.com"]),
    (42220, "CELO", &["https://forno.celo.org", "https://celo.drpc.org"]),
    (43114, "AVAX", &["https://api.avax.network/ext/bc/C/rpc", "https://avalanche-c-chain-rpc.publicnode.com"]),
    (57073, "ETH", &["https://rpc-gel.inkonchain.com", "https://ink-rpc.publicnode.com"]),
    (59144, "ETH", &["https://rpc.linea.build", "https://linea-rpc.publicnode.com"]),
    (7777777, "ETH", &["https://rpc.zora.energy", "https://zora.drpc.org"]),
    (84532, "ETH", &["https://sepolia.base.org", "https://base-sepolia-rpc.publicnode.com"]),
];

#[cfg(not(feature = "dex"))]
fn allowed(host: &str) -> bool {
    let wanted = host.trim_end_matches('/');
    CHAINS.iter().any(|(_, _, hosts)| hosts.iter().any(|h| h.trim_end_matches('/') == wanted))
}

#[cfg(feature = "dex")]
fn allowed(host: &str) -> bool {
    let wanted = host.trim_end_matches('/');
    serde_json::from_str::<Value>(HOSTS_JSON)
        .ok()
        .and_then(|v| v.get("rpc").and_then(Value::as_array).cloned())
        .is_some_and(|list| list.iter().filter_map(Value::as_str).any(|h| h.trim_end_matches('/') == wanted))
}

/// The public hosts of a chain, all on the allowlist. `None` unless there are at least two.
pub fn hosts_for(chain_id: u64) -> Option<Vec<&'static str>> {
    let (_, _, hosts) = CHAINS.iter().find(|(id, _, _)| *id == chain_id)?;
    let list: Vec<&'static str> = hosts.iter().copied().filter(|h| allowed(h)).collect();
    (list.len() >= 2).then_some(list)
}

/// The native coin symbol of a chain this build knows.
pub fn native_symbol(chain_id: u64) -> Option<&'static str> {
    CHAINS.iter().find(|(id, _, _)| *id == chain_id).map(|(_, symbol, _)| *symbol)
}

/// One JSON-RPC call to one host. The real one is the wallet's; tests script it.
#[allow(async_fn_in_trait)]
pub trait ChainReader {
    async fn call(&self, host: &str, method: &str, params: Value) -> Result<Value, String>;
}

/// The wallet's own RPC transport.
pub struct RpcReader;

impl ChainReader for RpcReader {
    async fn call(&self, host: &str, method: &str, params: Value) -> Result<Value, String> {
        crate::desktop_wallet::rpc_call_at(host, method, params).await
    }
}

/// What the chain says a token is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenFacts {
    pub symbol: String,
    pub decimals: u8,
}

fn pad(address: &str) -> String {
    format!("{:0>64}", address.trim_start_matches("0x").to_ascii_lowercase())
}

fn hex_bytes(text: &str) -> Option<Vec<u8>> {
    let body = text.strip_prefix("0x")?;
    if body.len() % 2 != 0 || body.len() > 8192 {
        return None;
    }
    (0..body.len()).step_by(2).map(|i| u8::from_str_radix(body.get(i..i + 2)?, 16).ok()).collect()
}

fn word_u128(bytes: &[u8]) -> Option<u128> {
    (bytes.len() >= 32 && bytes[..16].iter().all(|b| *b == 0)).then(|| bytes[16..32].iter().fold(0u128, |acc, b| (acc << 8) | u128::from(*b)))
}

fn clean_symbol(raw: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(raw).ok()?;
    (!text.is_empty() && text.len() <= 12 && text.bytes().all(|b| b.is_ascii_graphic())).then(|| text.to_owned())
}

/// `symbol()` as an ABI string (offset, length, data) or, for old tokens, a zero-padded `bytes32`.
fn parse_symbol(hex: &str) -> Option<String> {
    let bytes = hex_bytes(hex)?;
    if bytes.len() == 32 {
        let end = bytes.iter().position(|b| *b == 0).unwrap_or(32);
        return clean_symbol(&bytes[..end]);
    }
    if bytes.len() < 64 || word_u128(&bytes)? != 32 {
        return None;
    }
    let length = usize::try_from(word_u128(&bytes[32..])?).ok()?;
    clean_symbol(bytes.get(64..64usize.checked_add(length)?)?)
}

fn chain_id_of(value: &Value) -> Option<u64> {
    u64::from_str_radix(value.as_str()?.strip_prefix("0x")?, 16).ok()
}

enum HostError {
    /// The host did not answer or answered nonsense; it counts as absent.
    Unreachable,
    ChainMismatch,
    NoCode,
    BadAnswer,
}

async fn host_chain_ok<R: ChainReader>(reader: &R, host: &str, chain_id: u64) -> Result<(), HostError> {
    let answer = reader.call(host, "eth_chainId", json!([])).await.map_err(|_| HostError::Unreachable)?;
    match chain_id_of(&answer) {
        Some(id) if id == chain_id => Ok(()),
        Some(_) => Err(HostError::ChainMismatch),
        None => Err(HostError::BadAnswer),
    }
}

async fn host_token_facts<R: ChainReader>(reader: &R, host: &str, chain_id: u64, token: &str) -> Result<TokenFacts, HostError> {
    host_chain_ok(reader, host, chain_id).await?;
    let code = reader.call(host, "eth_getCode", json!([token, "latest"])).await.map_err(|_| HostError::Unreachable)?;
    match code.as_str() {
        Some(text) if text.len() > 2 && text.starts_with("0x") && text[2..].bytes().any(|b| b != b'0') => {}
        Some("0x") | Some("0x0") => return Err(HostError::NoCode),
        _ => return Err(HostError::BadAnswer),
    }
    let call = |data: &'static str| reader.call(host, "eth_call", json!([{ "to": token, "data": data }, "latest"]));
    let decimals = call("0x313ce567").await.map_err(|_| HostError::Unreachable)?;
    let decimals = hex_bytes(decimals.as_str().unwrap_or("")).and_then(|b| word_u128(&b)).filter(|d| *d <= 36).ok_or(HostError::BadAnswer)?;
    let symbol = call("0x95d89b41").await.map_err(|_| HostError::Unreachable)?;
    let symbol = parse_symbol(symbol.as_str().unwrap_or("")).ok_or(HostError::BadAnswer)?;
    Ok(TokenFacts { symbol, decimals: decimals as u8 })
}

fn fail_code(error: HostError) -> &'static str {
    match error {
        HostError::Unreachable => "rpc_unavailable",
        HostError::ChainMismatch => "rpc_chain_mismatch",
        HostError::NoCode => "token_no_code",
        HostError::BadAnswer => "rpc_bad_answer",
    }
}

/// `symbol()` and `decimals()` of an ERC-20, read on every public host of the chain: at least two must answer, every answer
/// must come from the right chain, the token must have code, and the answers must be alike. The error is a stable reason.
pub async fn read_token_facts<R: ChainReader>(reader: &R, chain_id: u64, token: &str) -> Result<TokenFacts, &'static str> {
    let hosts = hosts_for(chain_id).ok_or("chain_hosts_unavailable")?;
    let mut facts = Vec::new();
    for host in hosts {
        match host_token_facts(reader, host, chain_id, token).await {
            Ok(found) => facts.push(found),
            Err(HostError::Unreachable) => {}
            Err(other) => return Err(fail_code(other)),
        }
    }
    if facts.len() < 2 {
        return Err("rpc_unavailable");
    }
    if facts.iter().any(|f| f.decimals != facts[0].decimals) {
        return Err("rpc_decimals_disagree");
    }
    if facts.iter().any(|f| f.symbol != facts[0].symbol) {
        return Err("rpc_symbol_disagree");
    }
    Ok(facts.swap_remove(0))
}

/// A chain's native coin: at least two hosts of the chain answer `eth_chainId` correctly. Its symbol is the chain's own
/// (the table above) and its decimals are 18; there is no contract to read.
pub async fn read_native_facts<R: ChainReader>(reader: &R, chain_id: u64) -> Result<TokenFacts, &'static str> {
    let hosts = hosts_for(chain_id).ok_or("chain_hosts_unavailable")?;
    let symbol = native_symbol(chain_id).ok_or("chain_hosts_unavailable")?;
    let mut ok = 0;
    for host in hosts {
        match host_chain_ok(reader, host, chain_id).await {
            Ok(()) => ok += 1,
            Err(HostError::Unreachable) => {}
            Err(other) => return Err(fail_code(other)),
        }
    }
    if ok < 2 {
        return Err("rpc_unavailable");
    }
    Ok(TokenFacts { symbol: symbol.to_owned(), decimals: 18 })
}

/// How a transfer of a token behaves for this wallet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Every host: a transfer delivers exactly what was sent, and so does the one back.
    Exact,
    /// Every host: a transfer delivers less or more than was sent (a fee, a burn, a rebasing share).
    Taxed,
    /// Anything else: too little balance, a revert, a host that failed, hosts that disagree.
    Unverified,
}

#[derive(PartialEq)]
enum HostVerdict {
    Exact,
    Taxed,
}

async fn host_probe<R: ChainReader>(reader: &R, host: &str, token: &str, wallet: &str) -> Option<HostVerdict> {
    let held = reader.call(host, "eth_call", json!([{ "to": token, "data": format!("0x70a08231{}", pad(wallet)) }, "latest"])).await.ok()?;
    let held = word_u128(&hex_bytes(held.as_str()?)?)?;
    if held < MIN_PROBE_BALANCE {
        return None;
    }
    let data = format!("{PROBE_SELECTOR}{}{}", pad(token), pad(TRANSFER_PROBE_PEER));
    let overrides = json!({ wallet.to_ascii_lowercase(): { "code": TRANSFER_PROBE_CODE }, TRANSFER_PROBE_PEER: { "code": TRANSFER_PROBE_CODE } });
    let raw = reader.call(host, "eth_call", json!([{ "from": TRANSFER_PROBE_PEER, "to": wallet.to_ascii_lowercase(), "data": data }, "latest", overrides])).await.ok()?;
    let bytes = hex_bytes(raw.as_str()?).filter(|b| b.len() == 96)?;
    let (sent, arrived, returned) = (word_u128(&bytes[..32])?, word_u128(&bytes[32..64])?, word_u128(&bytes[64..96])?);
    if sent == 0 {
        return None;
    }
    Some(if arrived == sent && returned == sent { HostVerdict::Exact } else { HostVerdict::Taxed })
}

/// Is a transfer of `token` from this wallet exact? Asked on every host of the chain; at least two must answer and all
/// answers must be alike.
pub async fn transfer_verdict<R: ChainReader>(reader: &R, chain_id: u64, token: &str, wallet: &str) -> Verdict {
    let Some(hosts) = hosts_for(chain_id) else { return Verdict::Unverified };
    let mut answers = Vec::new();
    for host in hosts {
        match host_probe(reader, host, token, wallet).await {
            Some(answer) => answers.push(answer),
            None => return Verdict::Unverified,
        }
    }
    if answers.len() < 2 {
        Verdict::Unverified
    } else if answers.iter().all(|a| *a == HostVerdict::Exact) {
        Verdict::Exact
    } else if answers.iter().all(|a| *a == HostVerdict::Taxed) {
        Verdict::Taxed
    } else {
        Verdict::Unverified
    }
}

#[cfg(test)]
pub(crate) mod fakes {
    use super::*;
    use std::sync::Mutex;

    /// A scripted chain. `answer` gets (host, method, params) and returns the JSON result or an error.
    pub struct Script {
        pub answer: Box<dyn Fn(&str, &str, &Value) -> Result<Value, String> + Send + Sync>,
        pub calls: Mutex<Vec<(String, String)>>,
    }

    impl Script {
        pub fn new(answer: impl Fn(&str, &str, &Value) -> Result<Value, String> + Send + Sync + 'static) -> Script {
            Script { answer: Box::new(answer), calls: Mutex::new(Vec::new()) }
        }
    }

    impl ChainReader for Script {
        async fn call(&self, host: &str, method: &str, params: Value) -> Result<Value, String> {
            self.calls.lock().unwrap().push((host.to_owned(), method.to_owned()));
            (self.answer)(host, method, &params)
        }
    }

    pub fn word(value: u128) -> String {
        format!("{value:064x}")
    }

    pub fn string_result(text: &str) -> String {
        let hex: String = text.bytes().map(|b| format!("{b:02x}")).collect();
        let padded = format!("{hex:0<64}");
        format!("0x{}{}{}", word(32), word(text.len() as u128), padded)
    }

    /// A healthy ERC-20 on every host: chain id `chain`, code, `decimals`, `symbol`, the wallet holds a lot, the probe is `probe`
    /// as (sent, arrived, returned).
    pub fn healthy(chain: u64, symbol: &'static str, decimals: u128, probe: (u128, u128, u128)) -> Script {
        Script::new(move |_host, method, params| match method {
            "eth_chainId" => Ok(json!(format!("0x{chain:x}"))),
            "eth_getCode" => Ok(json!("0x6080604052")),
            "eth_call" => {
                let data = params[0]["data"].as_str().unwrap_or("");
                if data.starts_with("0x313ce567") {
                    Ok(json!(format!("0x{}", word(decimals))))
                } else if data.starts_with("0x95d89b41") {
                    Ok(json!(string_result(symbol)))
                } else if data.starts_with("0x70a08231") {
                    Ok(json!(format!("0x{}", word(5_000_000_000))))
                } else if data.starts_with(PROBE_SELECTOR) {
                    Ok(json!(format!("0x{}{}{}", word(probe.0), word(probe.1), word(probe.2))))
                } else {
                    Err("unexpected".into())
                }
            }
            _ => Err("unexpected".into()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::fakes::*;
    use super::*;

    const TOKEN: &str = "0x036cbd53842c5426634e7929541ec2318f3dcf7e";
    const WALLET: &str = "0x00000000000000000000000000000000000a11ce";

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(future)
    }

    #[test]
    fn every_listed_host_is_on_the_allowlist_and_every_chain_has_two() {
        for (chain, _, hosts) in CHAINS {
            assert!(hosts.len() >= 2, "{chain}");
            assert!(hosts.iter().all(|h| allowed(h)), "{chain}: {hosts:?}");
            assert_eq!(hosts_for(*chain).map(|h| h.len()), Some(hosts.len()), "{chain}");
        }
        assert!(hosts_for(31337).is_none(), "an unknown chain has no hosts");
        assert!(!allowed("https://evil.example/rpc"));
    }

    #[test]
    fn facts_are_read_on_every_host_and_must_be_alike() {
        let facts = block_on(read_token_facts(&healthy(84532, "USDC", 6, (1, 1, 1)), 84532, TOKEN)).unwrap();
        assert_eq!(facts, TokenFacts { symbol: "USDC".into(), decimals: 6 });
        // a host that answers for another chain is refused
        let wrong = healthy(1, "USDC", 6, (1, 1, 1));
        assert_eq!(block_on(read_token_facts(&wrong, 84532, TOKEN)), Err("rpc_chain_mismatch"));
        // a token without code
        let empty = Script::new(|_, method, _| match method {
            "eth_chainId" => Ok(json!("0x14a34")),
            "eth_getCode" => Ok(json!("0x")),
            _ => Err("x".into()),
        });
        assert_eq!(block_on(read_token_facts(&empty, 84532, TOKEN)), Err("token_no_code"));
        // hosts that disagree on decimals, then on symbol
        for (which, expect) in [("decimals", "rpc_decimals_disagree"), ("symbol", "rpc_symbol_disagree")] {
            let script = Script::new(move |host, method, params| {
                let first = host.contains("sepolia.base.org");
                match method {
                    "eth_chainId" => Ok(json!("0x14a34")),
                    "eth_getCode" => Ok(json!("0x60")),
                    _ => {
                        let data = params[0]["data"].as_str().unwrap_or("");
                        if data.starts_with("0x313ce567") {
                            Ok(json!(format!("0x{}", word(if which == "decimals" && first { 18 } else { 6 }))))
                        } else {
                            Ok(json!(string_result(if which == "symbol" && first { "USDT" } else { "USDC" })))
                        }
                    }
                }
            });
            assert_eq!(block_on(read_token_facts(&script, 84532, TOKEN)), Err(expect));
        }
        // only one host answers: not enough
        let one = Script::new(|host, _, _| if host.contains("publicnode") { Err("down".into()) } else { Ok(json!("0x14a34")) });
        assert!(block_on(read_token_facts(&one, 84532, TOKEN)).is_err());
        assert_eq!(block_on(read_token_facts(&healthy(1, "X", 6, (1, 1, 1)), 31337, TOKEN)), Err("chain_hosts_unavailable"));
    }

    #[test]
    fn a_bytes32_symbol_is_read_and_junk_is_refused() {
        let mut bytes32 = "USDC".bytes().map(|b| format!("{b:02x}")).collect::<String>();
        bytes32.push_str(&"00".repeat(28));
        assert_eq!(parse_symbol(&format!("0x{bytes32}")), Some("USDC".into()));
        assert_eq!(parse_symbol(&string_result("A very long symbol name")), None);
        assert_eq!(parse_symbol("0x"), None);
        assert_eq!(parse_symbol(&format!("0x{}", word(5))), None);
    }

    #[test]
    fn native_facts_need_two_hosts_on_the_right_chain() {
        let ok = Script::new(|_, method, _| if method == "eth_chainId" { Ok(json!("0xa86a")) } else { Err("x".into()) });
        assert_eq!(block_on(read_native_facts(&ok, 43114)), Ok(TokenFacts { symbol: "AVAX".into(), decimals: 18 }));
        assert_eq!(block_on(read_native_facts(&ok, 1)), Err("rpc_chain_mismatch"));
        let down = Script::new(|_, _, _| Err("down".into()));
        assert_eq!(block_on(read_native_facts(&down, 43114)), Err("rpc_unavailable"));
    }

    #[test]
    fn the_transfer_probe_verdicts() {
        let exact = healthy(84532, "USDC", 6, (5_000_000, 5_000_000, 5_000_000));
        assert_eq!(block_on(transfer_verdict(&exact, 84532, TOKEN, WALLET)), Verdict::Exact);
        let taxed = healthy(84532, "USDC", 6, (5_000_000, 4_950_000, 4_900_000));
        assert_eq!(block_on(transfer_verdict(&taxed, 84532, TOKEN, WALLET)), Verdict::Taxed);
        // the probe code is put on the wallet and the peer, and the call comes from the peer
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let sink = seen.clone();
        let spy = Script::new(move |_, method, params| {
            if method == "eth_call" && params.as_array().is_some_and(|p| p.len() == 3) {
                sink.lock().unwrap().push(params.clone());
            }
            let data = params[0]["data"].as_str().unwrap_or("");
            if data.starts_with("0x70a08231") { Ok(json!(format!("0x{}", word(9_000)))) } else { Ok(json!(format!("0x{}{}{}", word(9), word(9), word(9)))) }
        });
        assert_eq!(block_on(transfer_verdict(&spy, 84532, TOKEN, WALLET)), Verdict::Exact);
        let calls = seen.lock().unwrap();
        assert!(!calls.is_empty());
        assert_eq!(calls[0][0]["from"], TRANSFER_PROBE_PEER);
        assert_eq!(calls[0][2][WALLET]["code"], TRANSFER_PROBE_CODE);
        assert_eq!(calls[0][2][TRANSFER_PROBE_PEER]["code"], TRANSFER_PROBE_CODE);
        // too little balance, a revert, a zero amount, a failing host, and hosts that disagree: all unverified
        let poor = Script::new(|_, _, _| Ok(json!(format!("0x{}", word(999)))));
        assert_eq!(block_on(transfer_verdict(&poor, 84532, TOKEN, WALLET)), Verdict::Unverified);
        let reverts = Script::new(|_, _, params| if params[0]["data"].as_str().unwrap_or("").starts_with("0x70a08231") { Ok(json!(format!("0x{}", word(9_000)))) } else { Err("rpc:execution reverted".into()) });
        assert_eq!(block_on(transfer_verdict(&reverts, 84532, TOKEN, WALLET)), Verdict::Unverified);
        let zero = healthy(84532, "USDC", 6, (0, 0, 0));
        assert_eq!(block_on(transfer_verdict(&zero, 84532, TOKEN, WALLET)), Verdict::Unverified);
        let split = Script::new(|host, _, params| {
            let data = params[0]["data"].as_str().unwrap_or("");
            if data.starts_with("0x70a08231") {
                Ok(json!(format!("0x{}", word(9_000))))
            } else if host.contains("publicnode") {
                Ok(json!(format!("0x{}{}{}", word(9), word(8), word(8))))
            } else {
                Ok(json!(format!("0x{}{}{}", word(9), word(9), word(9))))
            }
        });
        assert_eq!(block_on(transfer_verdict(&split, 84532, TOKEN, WALLET)), Verdict::Unverified);
        assert_eq!(block_on(transfer_verdict(&exact, 31337, TOKEN, WALLET)), Verdict::Unverified, "no hosts, no probe");
    }
}
