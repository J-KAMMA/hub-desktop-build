//! The doubt resolver: payments that were signed and whose outcome the run never learned (`doubt` in `run_budget`), listed
//! and closed one by one.
//!
//! Money safety, in order:
//! * A doubt goes back to the cap ONLY when the chain proves it: `authorizationState(from, nonce)` on the token reads
//!   "unused" at a block whose timestamp is already past `validBefore` (and the local clock agrees). After that the signed
//!   authorization can never be used. Any RPC error leaves the doubt exactly as it was.
//! * If the nonce is used, the money moved: the doubt becomes settled.
//! * The user may always mark a doubt settled by hand (the conservative direction: it still counts against the cap). There is
//!   no way to mark one unpaid without the chain proof.
//! * A hub-direct native payment is a transaction: its hash (and the sender nonce) sit in the run's sidecar. A successful
//!   receipt to the recorded payee with the recorded value settles it; a reverted receipt moved nothing and releases it; no
//!   receipt while the account's confirmed nonce is already past the recorded transaction nonce (and the hash still has no
//!   receipt) means the transaction was replaced, which releases it too. Pending, mismatch, or any RPC error changes nothing.
//! * A hub-direct token payment (USDC, JPYC, EURC) is an EIP-3009 authorization sent by the buyer: it is recorded as a voucher
//!   before the wallet signs and judged exactly like one, on the token, never by the transaction.
//! * A payment with no recorded authorization or transaction (prepaid vouchers, older ledgers) can only be marked settled by hand.
//! Every resolution is appended to the run's ledger; `run_budget`'s replay honours it, and honours a release only with the
//! recorded nonce.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};

use crate::byok::market_channel::{authorization_state, Chain};
use crate::run_budget::{doubts_in, DirectPay, Resolution, RunBudget, Voucher, LEDGER_FILE};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The authorization was used: the money moved.
    Settled,
    /// Never used and can never be: safe to give back.
    Released,
    /// Not provable (yet): nothing changes.
    Unchanged(&'static str),
}

/// What the chain says about one authorization. `now` is the local clock (unix seconds).
pub async fn judge<C: Chain>(chain: &C, v: &Voucher, now: i64) -> Verdict {
    let Ok((block, time)) = chain.latest_block(v.chain_id).await else { return Verdict::Unchanged("rpc_failed") };
    // The state is read at that very block, so "unused" and "its time is past validBefore" describe the same moment.
    let Ok(used) = authorization_state(chain, v.chain_id, &v.token, &v.from, &v.nonce, Some(block)).await else {
        return Verdict::Unchanged("rpc_failed");
    };
    if used {
        return Verdict::Settled;
    }
    if i64::try_from(time).unwrap_or(i64::MIN) > v.valid_before && now > v.valid_before {
        Verdict::Released
    } else {
        Verdict::Unchanged("not_expired")
    }
}

/// What the chain says about one hub-direct transaction. Every RPC error is `Unchanged`.
pub async fn judge_direct<C: Chain>(chain: &C, d: &DirectPay) -> Verdict {
    let Ok(receipt) = chain.receipt_ok(d.chain_id, &d.tx).await else { return Verdict::Unchanged("rpc_failed") };
    match receipt {
        Some(true) => {
            let Ok(info) = chain.transaction(d.chain_id, &d.tx).await else { return Verdict::Unchanged("rpc_failed") };
            match info {
                Some(t) if t.to.eq_ignore_ascii_case(&d.pay_to) && t.from.eq_ignore_ascii_case(&d.from) && t.value == d.amount => Verdict::Settled,
                _ => Verdict::Unchanged("tx_mismatch"),
            }
        }
        // Mined and failed: the transaction moved nothing.
        Some(false) => Verdict::Released,
        None => {
            let Some(nonce) = d.tx_nonce else { return Verdict::Unchanged("pending") };
            // The count is read after the first receipt and the receipt again after the count: a transaction that was mined in
            // between shows up in the second read, so "released" never rests on a stale "no receipt".
            let Ok(count) = chain.account_nonce(d.chain_id, &d.from).await else { return Verdict::Unchanged("rpc_failed") };
            if count <= nonce {
                return Verdict::Unchanged("pending");
            }
            match chain.receipt_ok(d.chain_id, &d.tx).await {
                Ok(None) => Verdict::Released,
                Ok(Some(_)) => Verdict::Unchanged("pending"),
                Err(_) => Verdict::Unchanged("rpc_failed"),
            }
        }
    }
}

fn run_dir(base: &Path, run_id: &str) -> Result<std::path::PathBuf, String> {
    uuid::Uuid::parse_str(run_id).map_err(|_| "market_request_invalid".to_owned())?;
    Ok(base.join(run_id))
}

/// Every doubt of every run chain under `base`, newest first. `live` marks ledgers a running run is using right now.
pub fn list(base: &Path, live: &dyn Fn(&Path) -> bool) -> Vec<Value> {
    let Ok(dirs) = std::fs::read_dir(base) else { return Vec::new() };
    let mut rows: Vec<(i64, Value)> = Vec::new();
    for dir in dirs.flatten() {
        let path = dir.path();
        let ledger = path.join(LEDGER_FILE);
        let Some(run_id) = path.file_name().and_then(|n| n.to_str()).filter(|n| uuid::Uuid::parse_str(n).is_ok()) else { continue };
        if !ledger.is_file() {
            continue;
        }
        let busy = live(&ledger);
        for d in doubts_in(&ledger) {
            let v = d.voucher.as_ref();
            let at = v.map_or_else(|| d.direct.as_ref().map_or(0, |x| x.at), |v| v.at);
            rows.push((
                at,
                json!({
                    "runId": run_id, "id": d.id, "asset": d.asset, "amount": d.atomic.to_string(),
                    "label": v.map_or_else(|| d.direct.as_ref().map_or("", |x| x.label.as_str()), |v| v.label.as_str()),
                    "payTo": v.map_or_else(|| d.direct.as_ref().map_or("", |x| x.pay_to.as_str()), |v| v.pay_to.as_str()),
                    "validBefore": v.map_or(0, |v| v.valid_before), "at": at, "direct": d.direct.is_some() && v.is_none(),
                    "canCheck": v.is_some() || d.direct.is_some(), "busy": busy,
                }),
            ));
        }
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0));
    rows.into_iter().map(|(_, row)| row).collect()
}

/// Resolves one doubt. `how` is `"check"` (ask the chain; closes it only when proven) or `"settled"` (the user's own word that
/// it was paid). Anything else is refused: there is no "unpaid" without the chain proof.
pub async fn resolve<C: Chain>(chain: &C, base: &Path, run_id: &str, id: u64, how: &str, live: &(dyn Fn(&Path) -> bool + Sync), now: i64) -> Result<Value, String> {
    let dir = run_dir(base, run_id)?;
    let ledger = dir.join(LEDGER_FILE);
    if !ledger.is_file() {
        return Err("market_request_invalid".into());
    }
    if live(&ledger) {
        return Err("market_run_busy".into());
    }
    // Opening a stopped ledger also turns what a crash left signed into doubt, exactly as a restart does.
    let budget = RunBudget::open(&dir, BTreeMap::new())?;
    let item = doubts_in(&ledger).into_iter().find(|d| d.id == id).ok_or_else(|| "market_doubt_not_open".to_owned())?;
    match how {
        "settled" => {
            budget.resolve_doubt(id, Resolution::Settled { manual: true })?;
            Ok(json!({ "result": "settled" }))
        }
        "check" => {
            if item.voucher.is_none() {
                let direct = item.direct.ok_or_else(|| "market_doubt_no_proof".to_owned())?;
                return match judge_direct(chain, &direct).await {
                    Verdict::Settled => {
                        budget.resolve_doubt(id, Resolution::Settled { manual: false })?;
                        Ok(json!({ "result": "settled" }))
                    }
                    Verdict::Released => {
                        budget.resolve_doubt(id, Resolution::ReleasedDirect { tx: direct.tx })?;
                        Ok(json!({ "result": "released" }))
                    }
                    Verdict::Unchanged(reason) => Ok(json!({ "result": "unchanged", "reason": reason })),
                };
            }
            let voucher = item.voucher.ok_or_else(|| "market_doubt_no_proof".to_owned())?;
            match judge(chain, &voucher, now).await {
                Verdict::Settled => {
                    budget.resolve_doubt(id, Resolution::Settled { manual: false })?;
                    Ok(json!({ "result": "settled" }))
                }
                Verdict::Released => {
                    budget.resolve_doubt(id, Resolution::Released { nonce: voucher.nonce })?;
                    Ok(json!({ "result": "released" }))
                }
                Verdict::Unchanged(reason) => Ok(json!({ "result": "unchanged", "reason": reason })),
            }
        }
        _ => Err("market_request_invalid".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Mutex;

    const FROM: &str = "0x1111111111111111111111111111111111111111";
    const TOKEN: &str = "0x2222222222222222222222222222222222222222";
    const NONCE: &str = "0x3333333333333333333333333333333333333333333333333333333333333333";
    const RUN: &str = "6f1f3b0e-8c1d-4c3e-9a55-0d7f4c1a2b10";
    const VALID_BEFORE: i64 = 1_000;

    /// `time` = the latest block's timestamp; `state` = what authorizationState answers (`None` = the node fails).
    struct Node {
        time: u64,
        state: Option<u128>,
        block_fails: bool,
        asked: Mutex<u32>,
    }
    impl Node {
        fn new(time: u64, state: Option<u128>) -> Node {
            Node { time, state, block_fails: false, asked: Mutex::new(0) }
        }
    }
    impl Chain for Node {
        async fn call(&self, _: u64, _: &str, _: &str) -> Result<String, String> {
            Err("rpc_unreachable".into())
        }
        async fn receipt_ok(&self, _: u64, _: &str) -> Result<Option<bool>, String> {
            Err("rpc_unreachable".into())
        }
        async fn call_at(&self, _: u64, to: &str, _: &str, block: u64) -> Result<String, String> {
            *self.asked.lock().unwrap() += 1;
            assert_eq!((to, block), (TOKEN, 77), "read at the latest block, on the token");
            self.state.map(|v| format!("0x{v:064x}")).ok_or_else(|| "rpc_unreachable".to_owned())
        }
        async fn latest_block(&self, _: u64) -> Result<(u64, u64), String> {
            if self.block_fails { Err("rpc_unreachable".into()) } else { Ok((77, self.time)) }
        }
    }

    fn run<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(f)
    }

    fn base(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("market-doubt-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn voucher() -> Voucher {
        Voucher { chain_id: 43113, token: TOKEN.into(), from: FROM.into(), nonce: NONCE.into(), valid_before: VALID_BEFORE, pay_to: "0xabc".into(), label: "Seller".into(), at: 900 }
    }

    /// One run with a settled 5, one doubt of 30 (with a voucher when `with_voucher`) and cap 100.
    fn ledger(base: &Path, with_voucher: bool) -> (PathBuf, u64) {
        let dir = base.join(RUN);
        let b = RunBudget::open(&dir, BTreeMap::from([("USDC".to_owned(), 100u128)])).unwrap();
        let ok = b.reserve("USDC", 5).unwrap();
        b.signed(ok, 5).unwrap();
        b.settle(ok, 5);
        let id = b.reserve("USDC", 30).unwrap();
        b.signed(id, 30).unwrap();
        if with_voucher {
            b.note_voucher(id, voucher());
        }
        b.doubt(id);
        (dir, id)
    }

    fn totals(dir: &Path) -> (String, String, u128) {
        let b = RunBudget::open(dir, BTreeMap::from([("USDC".to_owned(), 100u128)])).unwrap();
        let s = b.summary();
        (s["USDC"]["settled"].as_str().unwrap().to_owned(), s["USDC"]["doubt"].as_str().unwrap().to_owned(), b.remaining()["USDC"])
    }

    fn resolve_with(node: &Node, base: &Path, id: u64, how: &str, now: i64) -> Result<Value, String> {
        run(resolve(node, base, RUN, id, how, &|_| false, now))
    }

    #[test]
    fn unused_and_expired_goes_back_to_the_cap() {
        let base = base("released");
        let (dir, id) = ledger(&base, true);
        assert_eq!(totals(&dir), ("5".into(), "30".into(), 65));
        let node = Node::new(1_001, Some(0));
        assert_eq!(resolve_with(&node, &base, id, "check", 1_500).unwrap()["result"], "released");
        assert_eq!(totals(&dir), ("5".into(), "0".into(), 95), "the 30 is free again");
        assert!(list(&base, &|_| false).is_empty());
        let text = std::fs::read_to_string(dir.join(LEDGER_FILE)).unwrap();
        assert!(text.contains("\"t\":\"resolve\"") && text.contains("\"as\":\"released\""), "appended, not rewritten");
        // The ledger keeps holding no address, nonce or voucher text; the authorization lives beside the run folder.
        assert!(!text.contains("0x") && !text.contains("voucher") && !text.contains(&FROM[2..]), "{text}");
        let files: Vec<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(files, [LEDGER_FILE]);
        assert!(base.join(format!("{RUN}.vouchers")).is_file());
    }

    #[test]
    fn a_used_nonce_turns_the_doubt_into_settled_even_before_it_expires() {
        let base = base("used");
        let (dir, id) = ledger(&base, true);
        let node = Node::new(500, Some(1));
        assert_eq!(resolve_with(&node, &base, id, "check", 500).unwrap()["result"], "settled");
        assert_eq!(totals(&dir), ("35".into(), "0".into(), 65), "settled at the signed amount, still counted");
    }

    #[test]
    fn an_rpc_error_changes_nothing() {
        let base = base("rpc");
        let (dir, id) = ledger(&base, true);
        let before = std::fs::read_to_string(dir.join(LEDGER_FILE)).unwrap();
        for node in [Node::new(2_000, None), Node { block_fails: true, ..Node::new(2_000, Some(0)) }] {
            assert_eq!(resolve_with(&node, &base, id, "check", 2_000).unwrap(), json!({ "result": "unchanged", "reason": "rpc_failed" }));
        }
        assert_eq!(std::fs::read_to_string(dir.join(LEDGER_FILE)).unwrap(), before);
        assert_eq!(totals(&dir), ("5".into(), "30".into(), 65));
        // an answer that is not 0 or 1 is no answer either
        let odd = Node::new(2_000, Some(7));
        assert_eq!(resolve_with(&odd, &base, id, "check", 2_000).unwrap()["reason"], "rpc_failed");
    }

    #[test]
    fn before_validbefore_nothing_is_released_by_the_chain_or_the_local_clock() {
        let base = base("early");
        let (dir, id) = ledger(&base, true);
        // the block is not past validBefore yet
        assert_eq!(resolve_with(&Node::new(VALID_BEFORE as u64, Some(0)), &base, id, "check", 5_000).unwrap()["reason"], "not_expired");
        // the block is past it, but the local clock is not
        assert_eq!(resolve_with(&Node::new(2_000, Some(0)), &base, id, "check", VALID_BEFORE).unwrap()["reason"], "not_expired");
        assert_eq!(totals(&dir), ("5".into(), "30".into(), 65));
    }

    #[test]
    fn totals_are_the_same_after_a_restart_and_a_second_resolve_is_refused() {
        let base = base("restart");
        let (dir, id) = ledger(&base, true);
        resolve_with(&Node::new(1_001, Some(0)), &base, id, "check", 1_500).unwrap();
        let first = totals(&dir);
        for _ in 0..3 {
            assert_eq!(totals(&dir), first, "every reopen replays to the same totals");
        }
        assert_eq!(crate::run_budget::replay_all(&base, &|_| false), 1);
        assert_eq!(totals(&dir), first);
        assert_eq!(resolve_with(&Node::new(1_001, Some(0)), &base, id, "check", 1_500).unwrap_err(), "market_doubt_not_open");
    }

    #[test]
    fn nothing_frees_money_without_the_chain_proof() {
        let base = base("no-proof");
        let (dir, id) = ledger(&base, false);
        let node = Node::new(9_999, Some(0));
        assert_eq!(resolve_with(&node, &base, id, "check", 9_999).unwrap_err(), "market_doubt_no_proof");
        assert_eq!(*node.asked.lock().unwrap(), 0);
        for how in ["unpaid", "released", "release", ""] {
            assert_eq!(resolve_with(&node, &base, id, how, 9_999).unwrap_err(), "market_request_invalid");
        }
        // a hand-written release line (no proof, wrong nonce, or no voucher) is ignored by the replay
        for line in [
            json!({ "t": "resolve", "id": id, "as": "released" }),
            json!({ "t": "resolve", "id": id, "as": "released", "proof": "chain", "n": "3333333333333333" }),
            json!({ "t": "resolve", "id": id, "as": "released", "proof": "manual", "n": "3333333333333333" }),
        ] {
            let mut text = std::fs::read_to_string(dir.join(LEDGER_FILE)).unwrap();
            text.push_str(&format!("{line}\n"));
            std::fs::write(dir.join(LEDGER_FILE), text).unwrap();
            assert_eq!(totals(&dir), ("5".into(), "30".into(), 65), "{line}");
        }
        // the budget itself refuses a release without the recorded nonce
        let b = RunBudget::open(&dir, BTreeMap::new()).unwrap();
        assert_eq!(b.resolve_doubt(id, Resolution::Released { nonce: NONCE.into() }).unwrap_err(), "market_doubt_no_proof");
        // by hand: settled only
        assert_eq!(resolve_with(&node, &base, id, "settled", 0).unwrap()["result"], "settled");
        assert_eq!(totals(&dir), ("35".into(), "0".into(), 65));
    }

    #[test]
    fn a_wrong_nonce_cannot_release_a_recorded_voucher() {
        let base = base("wrong-nonce");
        let (dir, id) = ledger(&base, true);
        let b = RunBudget::open(&dir, BTreeMap::new()).unwrap();
        assert_eq!(b.resolve_doubt(id, Resolution::Released { nonce: format!("0x{}", "44".repeat(32)) }).unwrap_err(), "market_doubt_no_proof");
        let mut text = std::fs::read_to_string(dir.join(LEDGER_FILE)).unwrap();
        text.push_str(&format!("{}\n", json!({ "t": "resolve", "id": id, "as": "released", "proof": "chain", "n": "4444444444444444" })));
        std::fs::write(dir.join(LEDGER_FILE), text).unwrap();
        assert_eq!(totals(&dir), ("5".into(), "30".into(), 65));
    }

    #[test]
    fn the_list_names_each_doubt_and_a_busy_run_cannot_be_resolved() {
        let base = base("list");
        let (dir, id) = ledger(&base, true);
        std::fs::create_dir_all(base.join("_chain")).unwrap();
        let rows = list(&base, &|_| false);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows[0]["runId"].as_str(), rows[0]["id"].as_u64(), rows[0]["asset"].as_str(), rows[0]["amount"].as_str()),
            (Some(RUN), Some(id), Some("USDC"), Some("30"))
        );
        assert_eq!((rows[0]["label"].as_str(), rows[0]["validBefore"].as_i64(), rows[0]["canCheck"].as_bool(), rows[0]["busy"].as_bool()), (Some("Seller"), Some(VALID_BEFORE), Some(true), Some(false)));
        assert_eq!(list(&base, &|_| true)[0]["busy"], true);
        let ledger_path = dir.join(LEDGER_FILE);
        let err = run(resolve(&Node::new(1_001, Some(0)), &base, RUN, id, "check", &|p| p == ledger_path, 1_500)).unwrap_err();
        assert_eq!(err, "market_run_busy");
        assert_eq!(run(resolve(&Node::new(1, Some(0)), &base, "../x", id, "check", &|_| false, 0)).unwrap_err(), "market_request_invalid");
    }

    // ---- hub-direct native payments: the transaction hash and sender nonce in the sidecar

    const TX: &str = "0xaaaabbbbccccddddeeeeffff0000111122223333444455556666777788889999";
    const SPLITTER: &str = "0x4444444444444444444444444444444444444444";
    const WEI: u128 = 30;

    /// receipts answer in order (the last repeats); `info` is the transaction as the node knows it.
    struct DNode {
        receipts: Mutex<Vec<Result<Option<bool>, String>>>,
        info: Result<Option<crate::byok::market_channel::TxInfo>, String>,
        count: Result<u64, String>,
        asked: Mutex<u32>,
    }
    impl DNode {
        fn new(receipts: Vec<Result<Option<bool>, String>>, count: Result<u64, String>) -> DNode {
            DNode { receipts: Mutex::new(receipts), info: Ok(Some(tx_info(SPLITTER, WEI))), count, asked: Mutex::new(0) }
        }
    }
    fn tx_info(to: &str, value: u128) -> crate::byok::market_channel::TxInfo {
        crate::byok::market_channel::TxInfo { from: FROM.to_uppercase().replace("0X", "0x"), to: to.into(), value, nonce: 5 }
    }
    impl Chain for DNode {
        async fn call(&self, _: u64, _: &str, _: &str) -> Result<String, String> {
            panic!("a direct payment never asks the token");
        }
        async fn receipt_ok(&self, _: u64, tx: &str) -> Result<Option<bool>, String> {
            assert_eq!(tx, TX);
            *self.asked.lock().unwrap() += 1;
            let mut r = self.receipts.lock().unwrap();
            if r.len() > 1 { r.remove(0) } else { r[0].clone() }
        }
        async fn transaction(&self, _: u64, _: &str) -> Result<Option<crate::byok::market_channel::TxInfo>, String> {
            self.info.clone()
        }
        async fn account_nonce(&self, _: u64, address: &str) -> Result<u64, String> {
            assert_eq!(address, FROM);
            self.count.clone()
        }
    }

    fn direct(tx_nonce: Option<u64>) -> DirectPay {
        DirectPay { chain_id: 43113, from: FROM.into(), pay_to: SPLITTER.into(), amount: WEI, tx: TX.into(), tx_nonce, label: "Seller".into(), at: 900 }
    }

    /// Like `ledger`, but the doubt is a native direct payment (the transaction is noted twice: hash first, nonce later).
    fn direct_ledger(base: &Path, tx_nonce: Option<u64>) -> (PathBuf, u64) {
        let dir = base.join(RUN);
        let b = RunBudget::open(&dir, BTreeMap::from([("USDC".to_owned(), 100u128)])).unwrap();
        let ok = b.reserve("USDC", 5).unwrap();
        b.signed(ok, 5).unwrap();
        b.settle(ok, 5);
        let id = b.reserve("USDC", 30).unwrap();
        b.signed(id, 30).unwrap();
        b.note_direct(id, direct(None));
        if tx_nonce.is_some() {
            b.note_direct(id, direct(tx_nonce));
        }
        b.doubt(id);
        (dir, id)
    }

    fn rpc_down() -> Result<Option<bool>, String> {
        Err("rpc_unreachable".into())
    }

    #[test]
    fn direct_a_successful_matching_receipt_settles() {
        let base = base("direct-settled");
        let (dir, id) = direct_ledger(&base, Some(5));
        assert_eq!(list(&base, &|_| false)[0]["canCheck"], true, "the check button is on for a recorded hash");
        let node = DNode::new(vec![Ok(Some(true))], Ok(0));
        assert_eq!(resolve_with_d(&node, &base, id), "settled");
        assert_eq!(totals(&dir), ("35".into(), "0".into(), 65));
    }

    fn resolve_with_d(node: &DNode, base: &Path, id: u64) -> String {
        run(resolve(node, base, RUN, id, "check", &|_| false, 0)).unwrap()["result"].as_str().unwrap().to_owned()
    }

    fn reason_d(node: &DNode, base: &Path, id: u64) -> String {
        let v = run(resolve(node, base, RUN, id, "check", &|_| false, 0)).unwrap();
        assert_eq!(v["result"], "unchanged", "{v}");
        v["reason"].as_str().unwrap().to_owned()
    }

    #[test]
    fn direct_a_receipt_that_does_not_match_changes_nothing() {
        let base = base("direct-mismatch");
        let (dir, id) = direct_ledger(&base, Some(5));
        for info in [Ok(Some(tx_info("0x5555555555555555555555555555555555555555", WEI))), Ok(Some(tx_info(SPLITTER, WEI - 1))), Ok(None)] {
            let node = DNode { info, ..DNode::new(vec![Ok(Some(true))], Ok(0)) };
            assert_eq!(reason_d(&node, &base, id), "tx_mismatch");
        }
        let mut from_other = tx_info(SPLITTER, WEI);
        from_other.from = "0x9999999999999999999999999999999999999999".into();
        let node = DNode { info: Ok(Some(from_other)), ..DNode::new(vec![Ok(Some(true))], Ok(0)) };
        assert_eq!(reason_d(&node, &base, id), "tx_mismatch");
        let node = DNode { info: Err("rpc_unreachable".into()), ..DNode::new(vec![Ok(Some(true))], Ok(0)) };
        assert_eq!(reason_d(&node, &base, id), "rpc_failed");
        assert_eq!(totals(&dir), ("5".into(), "30".into(), 65));
    }

    #[test]
    fn direct_a_reverted_receipt_releases_with_a_chain_proof_that_replays() {
        let base = base("direct-reverted");
        let (dir, id) = direct_ledger(&base, Some(5));
        let node = DNode::new(vec![Ok(Some(false))], Ok(0));
        assert_eq!(resolve_with_d(&node, &base, id), "released");
        assert_eq!(totals(&dir), ("5".into(), "0".into(), 95));
        let text = std::fs::read_to_string(dir.join(LEDGER_FILE)).unwrap();
        assert!(text.contains("\"as\":\"released\"") && text.contains("\"proof\":\"chain\"") && text.contains("aaaabbbbccccdddd"), "{text}");
        assert!(!text.contains("0x") && !text.contains(&TX[2..]) && !text.contains(&FROM[2..]) && !text.contains("direct"), "the ledger holds only the short tag: {text}");
        let side = std::fs::read_to_string(base.join(format!("{RUN}.vouchers"))).unwrap();
        assert!(side.contains(TX) && side.contains("\"txNonce\":5"), "{side}");
        // restart: every reopen and a replay of all ledgers give the same totals; a second resolve is refused
        for _ in 0..3 {
            assert_eq!(totals(&dir), ("5".into(), "0".into(), 95));
        }
        assert_eq!(crate::run_budget::replay_all(&base, &|_| false), 1);
        assert_eq!(totals(&dir), ("5".into(), "0".into(), 95));
        assert!(list(&base, &|_| false).is_empty());
        let err = run(resolve(&node, &base, RUN, id, "check", &|_| false, 0)).unwrap_err();
        assert_eq!(err, "market_doubt_not_open");
    }

    #[test]
    fn direct_a_replaced_transaction_is_released_only_when_no_receipt_exists() {
        let base = base("direct-replaced");
        let (dir, id) = direct_ledger(&base, Some(5));
        // the confirmed count is past the recorded nonce and the hash has no receipt, before and after the count was read
        let node = DNode::new(vec![Ok(None)], Ok(6));
        assert_eq!(resolve_with_d(&node, &base, id), "released");
        assert_eq!(*node.asked.lock().unwrap(), 2, "the receipt is read again after the count");
        assert_eq!(totals(&dir), ("5".into(), "0".into(), 95));
        assert_eq!(totals(&dir), ("5".into(), "0".into(), 95), "same after a restart");
    }

    #[test]
    fn direct_a_receipt_that_appears_between_the_reads_keeps_the_doubt() {
        let base = base("direct-race");
        let (dir, id) = direct_ledger(&base, Some(5));
        let node = DNode::new(vec![Ok(None), Ok(Some(true))], Ok(6));
        assert_eq!(reason_d(&node, &base, id), "pending");
        let node = DNode::new(vec![Ok(None), rpc_down()], Ok(6));
        assert_eq!(reason_d(&node, &base, id), "rpc_failed");
        assert_eq!(totals(&dir), ("5".into(), "30".into(), 65));
    }

    #[test]
    fn direct_pending_and_unknown_nonce_and_rpc_errors_change_nothing() {
        let base = base("direct-pending");
        let (dir, id) = direct_ledger(&base, Some(5));
        let before = std::fs::read_to_string(dir.join(LEDGER_FILE)).unwrap();
        // still pending: the confirmed count has not passed the nonce
        for count in [0u64, 4, 5] {
            assert_eq!(reason_d(&DNode::new(vec![Ok(None)], Ok(count)), &base, id), "pending");
        }
        assert_eq!(reason_d(&DNode::new(vec![rpc_down()], Ok(9)), &base, id), "rpc_failed");
        assert_eq!(reason_d(&DNode::new(vec![Ok(None)], Err("rpc_unreachable".into())), &base, id), "rpc_failed");
        assert_eq!(std::fs::read_to_string(dir.join(LEDGER_FILE)).unwrap(), before);
        assert_eq!(totals(&dir), ("5".into(), "30".into(), 65));
        // the nonce was never learnt: no receipt means no proof, however high the count is
        let base2 = self::base("direct-no-nonce");
        let (dir2, id2) = direct_ledger(&base2, None);
        assert_eq!(reason_d(&DNode::new(vec![Ok(None)], Ok(99)), &base2, id2), "pending");
        assert_eq!(totals(&dir2), ("5".into(), "30".into(), 65));
        // a reverted receipt still proves it without any nonce
        assert_eq!(resolve_with_d(&DNode::new(vec![Ok(Some(false))], Ok(0)), &base2, id2), "released");
    }

    #[test]
    fn direct_a_forged_release_line_or_wrong_hash_frees_nothing() {
        let base = base("direct-forged");
        let (dir, id) = direct_ledger(&base, Some(5));
        let b = RunBudget::open(&dir, BTreeMap::new()).unwrap();
        let other = format!("0x{}", "12".repeat(32));
        assert_eq!(b.resolve_doubt(id, Resolution::ReleasedDirect { tx: other.clone() }).unwrap_err(), "market_doubt_no_proof");
        for line in [
            json!({ "t": "resolve", "id": id, "as": "released", "proof": "chain", "n": "1212121212121212" }),
            json!({ "t": "resolve", "id": id, "as": "released", "proof": "manual", "n": "aaaabbbbccccdddd" }),
            json!({ "t": "resolve", "id": id, "as": "released" }),
        ] {
            let mut text = std::fs::read_to_string(dir.join(LEDGER_FILE)).unwrap();
            text.push_str(&format!("{line}\n"));
            std::fs::write(dir.join(LEDGER_FILE), text).unwrap();
            assert_eq!(totals(&dir), ("5".into(), "30".into(), 65), "{line}");
        }
        // a doubt with no recorded transaction and no voucher still cannot be checked
        let base2 = self::base("direct-none");
        let (_, id2) = ledger(&base2, false);
        assert_eq!(run(resolve(&DNode::new(vec![Ok(Some(false))], Ok(0)), &base2, RUN, id2, "check", &|_| false, 0)).unwrap_err(), "market_doubt_no_proof");
    }
}
