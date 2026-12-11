use std::collections::HashMap;

use super::*;

const H1: &str = "https://rpc-one.test";
const H2: &str = "https://rpc-two.test";
const CHAIN: u64 = 43_114;
const PAY: &str = "0x1111111111111111111111111111111111111111";
const SBT_AT: &str = "0x2222222222222222222222222222222222222222";
const REGISTRY: &str = "0x3333333333333333333333333333333333333333";
const ESCROW: &str = "0x4444444444444444444444444444444444444444";
const FEE_TO: &str = "0x5555555555555555555555555555555555555555";
const SIGNER: &str = "0x6666666666666666666666666666666666666666";
const TOKEN: &str = "0xe7c3d8c9a439fede00d2600032d5db0be71c3c29";

#[derive(Clone)]
struct Fake {
    codes: HashMap<String, Vec<u8>>,
    second_host_codes: HashMap<String, Vec<u8>>,
    chain_ids: [u64; 2],
    fee_bps: u64,
    allowed: bool,
}

impl ChainReader for Fake {
    async fn call(&self, host: &str, method: &str, params: Value) -> Result<Value, String> {
        let second = host == H2;
        match method {
            "eth_chainId" => Ok(json!(format!("0x{:x}", self.chain_ids[usize::from(second)]))),
            "eth_getCode" => {
                let at = params[0].as_str().unwrap().to_ascii_lowercase();
                let code = if second { self.second_host_codes.get(&at).or(self.codes.get(&at)) } else { self.codes.get(&at) };
                Ok(json!(code.map(|c| hex(c)).unwrap_or_else(|| "0x".into())))
            }
            "eth_call" => {
                let data = params[0]["data"].as_str().unwrap();
                let fee = hex(&keccak(b"HUB_FEE_BPS()")[..4]);
                let escrow_fee = hex(&keccak(b"FEE_BPS()")[..4]);
                if data == fee || data == escrow_fee { return Ok(json!(hex(&u64_word(self.fee_bps)))); }
                if data.starts_with(&hex(&keccak(b"allowedToken(address)")[..4])) { return Ok(json!(hex(&u64_word(u64::from(self.allowed))))); }
                Err("unexpected call".into())
            }
            _ => Err("unexpected method".into()),
        }
    }
}

fn fill(name: &str, values: &[(&str, [u8; 32])]) -> Vec<u8> {
    let reference = reference(name).unwrap();
    let mut code = reference.code.clone();
    for (label, word) in values {
        for at in &reference.immutables[*label] { code[*at..at + 32].copy_from_slice(word); }
    }
    code
}

fn domain_words(name: &str, address: &str) -> Vec<(&'static str, [u8; 32])> {
    let d = reference(name).unwrap().eip712.clone().unwrap();
    let this = address_word(address).unwrap();
    let (hn, hv) = (keccak(d.name.as_bytes()), keccak(d.version.as_bytes()));
    let mut enc = Vec::new();
    for p in [keccak(b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)"), hn, hv, u64_word(CHAIN), this] { enc.extend_from_slice(&p); }
    vec![("_cachedThis", this), ("_cachedChainId", u64_word(CHAIN)), ("_hashedName", hn), ("_hashedVersion", hv),
        ("_name", short_string(&d.name).unwrap()), ("_version", short_string(&d.version).unwrap()), ("_cachedDomainSeparator", keccak(&enc))]
}

fn v4_code(fee_to: &str) -> Vec<u8> {
    let mut words = domain_words(V4, PAY);
    words.extend([("feeRecipient", address_word(fee_to).unwrap()), ("authorizer", address_word(SIGNER).unwrap()),
        ("settlementRegistry", address_word(REGISTRY).unwrap()), ("sbt", address_word(SBT_AT).unwrap())]);
    fill(V4, &words)
}

fn escrow_code(token: &str) -> Vec<u8> {
    let mut words = domain_words(ESCROW_V2, ESCROW);
    words.extend([("token", address_word(token).unwrap()), ("feeRecipient", address_word(FEE_TO).unwrap()), ("commerceAuthorizer", address_word(SIGNER).unwrap())]);
    fill(ESCROW_V2, &words)
}

fn chain() -> Fake {
    let mut codes = HashMap::new();
    codes.insert(PAY.to_owned(), v4_code(FEE_TO));
    codes.insert(SBT_AT.to_owned(), fill(SBT, &[("payment", address_word(PAY).unwrap())]));
    codes.insert(REGISTRY.to_owned(), vec![0x60, 0x00]);
    codes.insert(ESCROW.to_owned(), escrow_code(TOKEN));
    Fake { codes, second_host_codes: HashMap::new(), chain_ids: [CHAIN, CHAIN], fee_bps: 100, allowed: true }
}

async fn marketplace(fake: &Fake) -> Result<MarketplaceFacts, String> {
    verify_marketplace(&Rpc { reader: fake, hosts: [H1, H2], chain_id: CHAIN }, PAY, TOKEN).await
}

#[test]
fn pinned_references_parse() {
    for name in [V4, SBT, ESCROW_V2] {
        let r = reference(name).unwrap_or_else(|| panic!("{name} pin unreadable"));
        assert!(r.code.len() > 1000 && !r.immutables.is_empty());
    }
    assert!(reference(V4).unwrap().immutables.contains_key("feeRecipient"));
    assert!(reference("SomethingElse").is_none());
}

#[tokio::test]
async fn exact_match_passes_and_reads_the_immutables() {
    let facts = marketplace(&chain()).await.unwrap();
    assert_eq!(facts, MarketplaceFacts { address: PAY.into(), chain_id: CHAIN, sbt: SBT_AT.into(), fee_recipient: FEE_TO.into(), authorizer: SIGNER.into(), fee_bps: 100 });
    let escrow = verify_escrow(&Rpc { reader: &chain(), hosts: [H1, H2], chain_id: CHAIN }, ESCROW, TOKEN).await.unwrap();
    assert_eq!((escrow.token.as_str(), escrow.fee_recipient.as_str(), escrow.fee_bps), (TOKEN, FEE_TO, 100));
}

#[tokio::test]
async fn one_byte_outside_an_immutable_fails() {
    let reference = reference(V4).unwrap();
    let masked: Vec<usize> = reference.immutables.values().flatten().flat_map(|at| *at..at + 32).collect();
    let spot = (100..reference.code.len()).find(|i| !masked.contains(i)).unwrap();
    let mut fake = chain();
    fake.codes.get_mut(PAY).unwrap()[spot] ^= 0x01;
    assert_eq!(marketplace(&fake).await.unwrap_err(), "remote_contract_mismatch");
    // One byte longer is not ours either.
    let mut fake = chain();
    fake.codes.get_mut(PAY).unwrap().push(0);
    assert_eq!(marketplace(&fake).await.unwrap_err(), "remote_contract_mismatch");
}

#[tokio::test]
async fn immutables_are_masked_but_must_be_consistent_and_bounded() {
    // Another operator's fee recipient is a different immutable value: still our code, and it is reported.
    let other_fee = "0x7777777777777777777777777777777777777777";
    let mut fake = chain();
    fake.codes.insert(PAY.into(), v4_code(other_fee));
    assert_eq!(marketplace(&fake).await.unwrap().fee_recipient, other_fee);
    // The same immutable holding two values in two slots is not code our compiler produced.
    let mut fake = chain();
    let at = reference(V4).unwrap().immutables["feeRecipient"][0];
    fake.codes.get_mut(PAY).unwrap()[at + 31] ^= 0x01;
    assert_eq!(marketplace(&fake).await.unwrap_err(), "remote_contract_mismatch");
    // An EIP-712 cache naming another contract, or a zero fee recipient, fails.
    let mut fake = chain();
    let at = reference(V4).unwrap().immutables["_cachedThis"][0];
    fake.codes.get_mut(PAY).unwrap()[at + 31] ^= 0x01;
    assert_eq!(marketplace(&fake).await.unwrap_err(), "remote_contract_mismatch");
    let mut fake = chain();
    fake.codes.insert(PAY.into(), v4_code("0x0000000000000000000000000000000000000000"));
    assert_eq!(marketplace(&fake).await.unwrap_err(), "remote_contract_mismatch");
}

#[tokio::test]
async fn proxies_and_foreign_sbts_are_refused() {
    let mut proxy = vec![0x36, 0x3d, 0x3d, 0x37, 0x3d, 0x3d, 0x3d, 0x36, 0x3d, 0x73];
    proxy.extend_from_slice(&[0x11; 20]);
    proxy.extend_from_slice(&[0x5a, 0xf4, 0x3d, 0x82, 0x80, 0x3e, 0x90, 0x3d, 0x91, 0x60, 0x2b, 0x57, 0xfd, 0x5b, 0xf3]);
    let mut fake = chain();
    fake.codes.insert(PAY.into(), proxy);
    assert_eq!(marketplace(&fake).await.unwrap_err(), "remote_contract_proxy");
    // Any other forwarding contract is simply not our code.
    let mut fake = chain();
    fake.codes.insert(PAY.into(), vec![0x36, 0x3d, 0x3d, 0x37, 0x5a, 0xf4]);
    assert_eq!(marketplace(&fake).await.unwrap_err(), "remote_contract_mismatch");
    // Our SBT bound to another payment contract, or a non-SBT at the sbt address.
    let mut fake = chain();
    fake.codes.insert(SBT_AT.into(), fill(SBT, &[("payment", address_word(ESCROW).unwrap())]));
    assert_eq!(marketplace(&fake).await.unwrap_err(), "remote_contract_mismatch");
    let mut fake = chain();
    fake.codes.insert(SBT_AT.into(), vec![0x60, 0x00]);
    assert_eq!(marketplace(&fake).await.unwrap_err(), "remote_contract_mismatch");
}

#[tokio::test]
async fn rpc_disagreement_or_failure_fails_closed() {
    let mut fake = chain();
    fake.second_host_codes.insert(PAY.into(), v4_code("0x7777777777777777777777777777777777777777"));
    assert_eq!(marketplace(&fake).await.unwrap_err(), "remote_contract_rpc_disagree");
    let mut fake = chain();
    fake.chain_ids = [CHAIN, 1];
    assert_eq!(marketplace(&fake).await.unwrap_err(), "remote_contract_rpc_unavailable");
    let same = verify_marketplace(&Rpc { reader: &chain(), hosts: [H1, H1], chain_id: CHAIN }, PAY, TOKEN).await;
    assert_eq!(same.unwrap_err(), "remote_contract_rpc_unavailable");
    let mut fake = chain();
    fake.codes.remove(PAY);
    assert_eq!(marketplace(&fake).await.unwrap_err(), "remote_contract_mismatch");
}

#[tokio::test]
async fn fee_above_the_rule_or_an_unlisted_token_fails() {
    let mut fake = chain();
    fake.fee_bps = 200;
    assert_eq!(marketplace(&fake).await.unwrap_err(), "remote_contract_fee_exceeds_rule");
    let escrow = verify_escrow(&Rpc { reader: &fake, hosts: [H1, H2], chain_id: CHAIN }, ESCROW, TOKEN).await;
    assert_eq!(escrow.unwrap_err(), "remote_contract_fee_exceeds_rule");
    let mut fake = chain();
    fake.allowed = false;
    assert_eq!(marketplace(&fake).await.unwrap_err(), "remote_contract_token_not_allowed");
    let other = verify_escrow(&Rpc { reader: &chain(), hosts: [H1, H2], chain_id: CHAIN }, ESCROW, "0xb97ef9ef8734c71904d8002f8b6bc66dd9c48a6e").await;
    assert_eq!(other.unwrap_err(), "remote_contract_token_not_allowed");
}
