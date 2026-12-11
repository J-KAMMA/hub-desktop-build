//! Per-run spend cap for the harness market tools (docs/hub-harness-market/DESIGN.md section 4).
//!
//! One `RunBudget` per run. Caps are per asset, in that asset's own atomic units: they are never converted or summed,
//! the default is 0 (a run without a cap cannot pay), and each is clamped to 10 times the per-call hard cap. The ledger
//! `market-budget.jsonl` lives in the run directory, is append-only, and is flushed to disk (fsync) on every line. A line
//! holds an asset symbol and an amount only: no address, signature, voucher, prompt or result ever reaches it.
//!
//! `remaining = cap - settled - open reservations - signed reservations - doubt`, per asset. Reserve is a mutex-guarded
//! check-and-append, so two parallel calls can never together exceed the cap. On restart, reservations that were never
//! signed are released and signed ones become `doubt`; doubt keeps counting against the cap (fail closed).

use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{json, Value};

/// File name of the ledger inside the run directory.
pub const LEDGER_FILE: &str = "market-budget.jsonl";
/// After a cancel, how long the run waits for a payment that is already signed before it is marked `doubt`.
pub const CANCEL_GRACE: Duration = Duration::from_secs(20);
/// The assets a cap can be set for (symbols as the wallet and listings print them).
pub const ASSETS: [&str; 4] = ["USDC", "JPYC", "EURC", "AVAX"];
/// A cap is at most this many times the per-call hard cap of its asset.
pub const CAP_HARD_CAP_MULTIPLE: u128 = 10;

/// Id of one reservation, unique within a run.
pub type ResId = u64;

/// A token key: `"<chainId>:<0x lowercase address>"` (the zero address is the chain's native coin). Agent purchases (2026-12-07)
/// may cap a run in any token a seller prices, in that token's own atomic units.
pub fn token_key(chain_id: u64, token: &str) -> Option<String> {
    let token = token.trim().to_ascii_lowercase();
    let token = if token == "native" { "0x0000000000000000000000000000000000000000".to_owned() } else { token };
    let valid = token.len() == 42 && token.starts_with("0x") && token[2..].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    (valid && (1..=9_007_199_254_740_991).contains(&chain_id)).then(|| format!("{chain_id}:{token}"))
}

/// The (chain, address) of a canonical token key, or `None`.
pub fn parse_token_key(key: &str) -> Option<(u64, String)> {
    let (chain, token) = key.split_once(':')?;
    if chain.is_empty() || chain.len() > 16 || chain.starts_with('0') || !chain.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let chain_id: u64 = chain.parse().ok()?;
    (token_key(chain_id, token).as_deref() == Some(key)).then(|| (chain_id, token.to_owned()))
}

/// Token keys the process has seen, kept for the process lifetime so they can be `&'static str` like the four symbols.
/// Bounded: past the limit an unseen key is refused (fail closed).
fn intern(key: &str) -> Option<&'static str> {
    static SEEN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = seen.iter().copied().find(|k| *k == key) {
        return Some(found);
    }
    if seen.len() >= 512 {
        return None;
    }
    let leaked: &'static str = Box::leak(key.to_owned().into_boxed_str());
    seen.push(leaked);
    Some(leaked)
}

/// The canonical key of an asset: one of the four symbols, or a token key. A token the API market table knows is its symbol
/// (so an old run cap in "USDC" keeps working); any other token is its `"<chainId>:<address>"` form. `None` for anything else.
pub fn canonical_asset(asset: &str) -> Option<&'static str> {
    if let Some(symbol) = ASSETS.iter().copied().find(|a| a.eq_ignore_ascii_case(asset.trim())) {
        return Some(symbol);
    }
    let (chain_id, token) = parse_token_key(&asset.trim().to_ascii_lowercase())?;
    if let Some(symbol) = crate::byok::market::symbol_of_token(chain_id, &token) {
        return Some(symbol);
    }
    intern(&format!("{chain_id}:{token}"))
}

/// The largest cap a run may hold for `asset`: 10 times the per-call hard cap for the four known tokens, no further clamp for a
/// token key (the cap is the user's own figure in that token's units; the device budget still decides what is silent).
pub fn max_cap(asset: &str) -> Option<u128> {
    let key = canonical_asset(asset)?;
    Some(crate::byok::market::hard_cap_of(key).map_or(u128::MAX, |cap| cap.saturating_mul(CAP_HARD_CAP_MULTIPLE)))
}

/// Reads `{"USDC": "5000000", ...}` (the run record's `budget`) into caps. Unknown assets, non-digit or empty values are
/// dropped, so they stay at the default 0. Values above the maximum are clamped by `RunBudget::open`.
pub fn caps_from_json(value: &Value) -> BTreeMap<String, u128> {
    let mut out = BTreeMap::new();
    if let Some(map) = value.as_object() {
        for (key, raw) in map {
            let Some(asset) = canonical_asset(key) else { continue };
            let parsed = match raw {
                Value::String(s) if !s.is_empty() && s.len() <= 39 && s.bytes().all(|b| b.is_ascii_digit()) => s.parse::<u128>().ok(),
                _ => None,
            };
            if let Some(v) = parsed {
                out.insert(asset.to_owned(), v);
            }
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Reserved, nothing signed.
    Open,
    /// A signature or voucher exists; the payment may still land.
    Signed,
    /// Done. The amount is what was actually paid.
    Settled,
    Released,
    /// Signed and not known to be settled or not. Counts against the cap.
    Doubt,
}

#[derive(Debug, Clone)]
struct Entry {
    asset: &'static str,
    atomic: u128,
    paid: u128,
    state: State,
    /// The EIP-3009 authorization behind a signed payment, when the ledger recorded one (needed to prove a doubt unpaid).
    voucher: Option<Voucher>,
    /// A hub-direct native payment (a transaction, not an authorization), when the sidecar recorded one.
    direct: Option<DirectPay>,
}

/// A hub-direct native payment: the transaction the wallet sent. Public data only; it lives in the sidecar, never in the ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectPay {
    pub chain_id: u64,
    pub from: String,
    /// The payee the transaction must go to (the seller's splitter).
    pub pay_to: String,
    /// The value in wei the transaction must carry.
    pub amount: u128,
    pub tx: String,
    /// The sender account nonce of that transaction, once the node told it.
    pub tx_nonce: Option<u64>,
    pub label: String,
    pub at: i64,
}

impl DirectPay {
    fn from_json(line: &Value) -> Option<DirectPay> {
        if line.get("kind").and_then(Value::as_str) != Some("direct") {
            return None;
        }
        let text = |name: &str| line.get(name).and_then(Value::as_str).map(str::to_owned);
        let label: String = text("label").unwrap_or_default().chars().filter(|c| !c.is_control()).take(80).collect();
        Some(DirectPay {
            chain_id: line.get("chainId").and_then(Value::as_u64)?,
            from: text("from")?,
            pay_to: text("payTo")?,
            amount: text("amount")?.parse().ok()?,
            tx: text("tx")?,
            tx_nonce: line.get("txNonce").and_then(Value::as_u64),
            label,
            at: line.get("at").and_then(Value::as_i64).unwrap_or(0),
        })
    }

    fn to_json(&self, id: ResId) -> Value {
        json!({ "id": id, "kind": "direct", "chainId": self.chain_id, "from": self.from, "payTo": self.pay_to, "amount": self.amount.to_string(),
                "tx": self.tx, "txNonce": self.tx_nonce, "label": self.label, "at": self.at })
    }
}

/// What identifies one signed EIP-3009 authorization on chain. Public data only (no signature, no key).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Voucher {
    pub chain_id: u64,
    pub token: String,
    pub from: String,
    pub nonce: String,
    pub valid_before: i64,
    pub pay_to: String,
    pub label: String,
    pub at: i64,
}

impl Voucher {
    fn from_json(line: &Value) -> Option<Voucher> {
        let text = |name: &str| line.get(name).and_then(Value::as_str).map(str::to_owned);
        let label: String = text("label").unwrap_or_default().chars().filter(|c| !c.is_control()).take(80).collect();
        Some(Voucher {
            chain_id: line.get("chainId").and_then(Value::as_u64)?,
            token: text("token")?,
            from: text("from")?,
            nonce: text("nonce")?,
            valid_before: line.get("validBefore").and_then(Value::as_i64)?,
            pay_to: text("payTo").unwrap_or_default(),
            label,
            at: line.get("at").and_then(Value::as_i64).unwrap_or(0),
        })
    }

    fn to_json(&self, id: ResId) -> Value {
        json!({ "id": id, "chainId": self.chain_id, "token": self.token, "from": self.from, "nonce": self.nonce,
                "validBefore": self.valid_before, "payTo": self.pay_to, "label": self.label, "at": self.at })
    }
}

/// Where the authorizations of a ledger are kept: a sibling file of its run folder, never the ledger itself (the ledger holds no
/// address, nonce or voucher text, and the run folder holds nothing but the ledger).
fn voucher_file(ledger: &Path) -> Option<PathBuf> {
    let run = ledger.parent()?;
    Some(run.parent()?.join(format!("{}.vouchers", run.file_name()?.to_string_lossy())))
}

fn read_vouchers(ledger: &Path) -> (HashMap<ResId, Voucher>, HashMap<ResId, DirectPay>) {
    let (mut out, mut direct) = (HashMap::new(), HashMap::new());
    let Some(text) = voucher_file(ledger).and_then(|f| std::fs::read_to_string(f).ok()) else { return (out, direct) };
    for line in text.lines() {
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            let Some(id) = value.get("id").and_then(Value::as_u64) else { continue };
            if let Some(d) = DirectPay::from_json(&value) {
                // A later line of the same payment (the nonce that was learnt afterwards) replaces the earlier one.
                direct.insert(id, d);
            } else if let Some(v) = Voucher::from_json(&value) {
                out.insert(id, v);
            }
        }
    }
    (out, direct)
}

/// The ledger proves a release by the first 16 hex digits of the nonce (no `0x`, no full authorization identifier).
fn nonce_tag(nonce: &str) -> String {
    nonce.trim_start_matches("0x").chars().take(16).collect::<String>().to_ascii_lowercase()
}

/// Reads a ledger and the authorizations beside it into entries (resolutions included), read-only.
fn load(ledger: &Path) -> (HashMap<ResId, Entry>, ResId) {
    let vouchers = read_vouchers(ledger);
    let mut entries: HashMap<ResId, Entry> = HashMap::new();
    let mut next: ResId = 1;
    if let Ok(text) = std::fs::read_to_string(ledger) {
        for line in text.lines() {
            // A torn last line (crash during a write) is skipped.
            if let Ok(value) = serde_json::from_str::<Value>(line) {
                replay(&mut entries, &mut next, &value, &vouchers.0, &vouchers.1);
            }
        }
    }
    (entries, next)
}

/// How a doubt is closed. `Released` is only ever accepted with the nonce of the recorded voucher (the chain proof).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// The money moved (chain proof or the user's own word): counts as settled at the signed amount.
    Settled { manual: bool },
    /// The chain proves the authorization was never used and cannot be any more: goes back to the cap.
    Released { nonce: String },
    /// A hub-direct payment: the chain proves the transaction reverted, or was replaced and never mined. Needs the recorded hash.
    ReleasedDirect { tx: String },
}

struct Inner {
    file: File,
    caps: BTreeMap<String, u128>,
    entries: HashMap<ResId, Entry>,
    next: ResId,
    /// A ledger write failed: nothing new is reserved any more (fail closed).
    degraded: bool,
}

impl Inner {
    fn counted(&self, asset: &str) -> u128 {
        self.entries
            .values()
            .filter(|e| e.asset == asset)
            .map(|e| match e.state {
                State::Open | State::Signed | State::Doubt => e.atomic,
                State::Settled => e.paid,
                State::Released => 0,
            })
            .fold(0u128, u128::saturating_add)
    }

    fn remaining(&self, asset: &str) -> u128 {
        self.caps.get(asset).copied().unwrap_or(0).saturating_sub(self.counted(asset))
    }

    fn append(&mut self, line: &Value) -> Result<(), String> {
        let mut text = line.to_string();
        text.push('\n');
        let written = self.file.write_all(text.as_bytes()).and_then(|()| self.file.sync_all());
        if written.is_err() {
            self.degraded = true;
            return Err("run_budget_unavailable".into());
        }
        Ok(())
    }
}

/// The spend cap and ledger of one run.
pub struct RunBudget {
    inner: Mutex<Inner>,
    path: PathBuf,
    cancelled: AtomicBool,
    /// The run is marked private: its data never goes to a market seller.
    private: AtomicBool,
    /// The run was started from the paired Hub panel: market tools are refused.
    remote: AtomicBool,
    run_id: Mutex<String>,
}

impl RunBudget {
    /// Opens (or reopens) the ledger in `run_dir` with `caps` (per asset symbol, atomic units; assets not listed stay 0).
    /// Each cap is clamped to `max_cap`. Reservations left by an earlier process are resolved first: unsigned ones are
    /// released, signed ones become `doubt` (they keep counting).
    pub fn open(run_dir: &Path, caps: BTreeMap<String, u128>) -> Result<RunBudget, String> {
        std::fs::create_dir_all(run_dir).map_err(|_| "run_budget_unavailable".to_owned())?;
        let path = run_dir.join(LEDGER_FILE);
        let (entries, next) = load(&path);
        let file = OpenOptions::new().create(true).append(true).open(&path).map_err(|_| "run_budget_unavailable".to_owned())?;
        let mut clean = BTreeMap::new();
        for (asset, cap) in caps {
            if let (Some(symbol), Some(max)) = (canonical_asset(&asset), max_cap(&asset)) {
                clean.insert(symbol.to_owned(), cap.min(max));
            }
        }
        let mut inner = Inner { file, caps: clean, entries, next, degraded: false };
        let mut open: Vec<(ResId, State)> = inner.entries.iter().filter(|(_, e)| matches!(e.state, State::Open | State::Signed)).map(|(id, e)| (*id, e.state)).collect();
        open.sort_by_key(|(id, _)| *id);
        for (id, state) in open {
            let (kind, to) = if state == State::Signed { ("doubt", State::Doubt) } else { ("release", State::Released) };
            inner.append(&json!({ "t": kind, "id": id }))?;
            if let Some(entry) = inner.entries.get_mut(&id) {
                entry.state = to;
            }
        }
        let run_id = path.parent().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).take(64).collect()).unwrap_or_default();
        Ok(RunBudget { inner: Mutex::new(inner), path, cancelled: AtomicBool::new(false), private: AtomicBool::new(false), remote: AtomicBool::new(false), run_id: Mutex::new(run_id) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Where the ledger is.
    pub fn ledger_path(&self) -> &Path {
        &self.path
    }

    /// Reserves `atomic` of `asset` against the cap. `run_budget_unset` when the asset's cap is 0; `run_budget_exhausted`
    /// when less than `atomic` remains; `run_cancelled` after `cancel`; `market_request_invalid` for an unknown asset or 0.
    pub fn reserve(&self, asset: &str, atomic: u128) -> Result<ResId, String> {
        let asset = canonical_asset(asset).ok_or_else(|| "market_request_invalid".to_owned())?;
        if atomic == 0 {
            return Err("market_request_invalid".into());
        }
        if self.is_cancelled() {
            return Err("run_cancelled".into());
        }
        let mut inner = self.lock();
        if inner.degraded {
            return Err("run_budget_unavailable".into());
        }
        if inner.caps.get(asset).copied().unwrap_or(0) == 0 {
            return Err("run_budget_unset".into());
        }
        if atomic > inner.remaining(asset) {
            return Err("run_budget_exhausted".into());
        }
        let id = inner.next;
        inner.append(&json!({ "t": "reserve", "id": id, "asset": asset, "atomic": atomic.to_string() }))?;
        inner.next += 1;
        inner.entries.insert(id, Entry { asset, atomic, paid: 0, state: State::Open, voucher: None, direct: None });
        Ok(id)
    }

    /// Marks that a signature or voucher for `amount` now exists for this reservation (the money may move). The reservation
    /// shrinks to `amount` at once (the difference goes back). An unsigned reservation is released after a crash; a signed one
    /// becomes doubt.
    ///
    /// `Err("run_cancelled")` means the caller must NOT send the payment: the run was cancelled, or the reservation was already
    /// resolved. The signature that exists is still accounted for (it counts, as `Signed`, or as `Doubt` when the reservation had
    /// been given back), so a late signature is never an uncounted payment.
    pub fn signed(&self, id: ResId, amount: u128) -> Result<(), String> {
        let cancelled = self.is_cancelled();
        let mut inner = self.lock();
        let Some(entry) = inner.entries.get(&id) else { return Err("run_budget_unavailable".into()) };
        let state = entry.state;
        let kept = amount.min(entry.atomic).max(1);
        match state {
            State::Open => {
                let _ = inner.append(&json!({ "t": "sign", "id": id, "atomic": kept.to_string() }));
                if let Some(entry) = inner.entries.get_mut(&id) {
                    entry.state = State::Signed;
                    entry.atomic = kept;
                }
            }
            State::Signed => {}
            State::Released => {
                let _ = inner.append(&json!({ "t": "sign", "id": id, "atomic": kept.to_string() }));
                let _ = inner.append(&json!({ "t": "doubt", "id": id }));
                if let Some(entry) = inner.entries.get_mut(&id) {
                    entry.state = State::Doubt;
                    entry.atomic = kept;
                }
                return Err("run_cancelled".into());
            }
            State::Settled | State::Doubt => return Err("run_cancelled".into()),
        }
        if cancelled { Err("run_cancelled".into()) } else { Ok(()) }
    }

    /// Whether a signature may still be made for this reservation: it is `Open` or `Signed` and the run is not cancelled.
    pub fn is_live(&self, id: ResId) -> bool {
        !self.is_cancelled() && self.lock().entries.get(&id).is_some_and(|e| matches!(e.state, State::Open | State::Signed))
    }

    /// Records a payment that already happened in `asset` (an earlier payment of the same request that was followed up): it is
    /// counted as settled whatever the cap, because the money has moved. `false` for an asset the ledger does not know.
    pub fn record_paid(&self, asset: &str, paid: u128) -> bool {
        let Some(asset) = canonical_asset(asset) else { return false };
        if paid == 0 {
            return true;
        }
        let mut inner = self.lock();
        let id = inner.next;
        let _ = inner.append(&json!({ "t": "reserve", "id": id, "asset": asset, "atomic": paid.to_string() }));
        let _ = inner.append(&json!({ "t": "settle", "id": id, "paid": paid.to_string() }));
        inner.next += 1;
        inner.entries.insert(id, Entry { asset, atomic: paid, paid, state: State::Settled, voucher: None, direct: None });
        true
    }

    /// Records what was actually paid (at most the reservation is expected; the difference is released). A payment above
    /// the reservation is still counted in full.
    pub fn settle(&self, id: ResId, paid: u128) {
        self.transition(id, "settle", State::Settled, |s| matches!(s, State::Open | State::Signed | State::Doubt), Some(paid));
    }

    /// Gives the reservation back (nothing was signed, or the seller never took it).
    pub fn release(&self, id: ResId) {
        self.transition(id, "release", State::Released, |s| matches!(s, State::Open | State::Signed), None);
    }

    /// Marks the reservation as unresolved: signed, outcome unknown. It keeps counting against the cap.
    pub fn doubt(&self, id: ResId) {
        self.transition(id, "doubt", State::Doubt, |s| matches!(s, State::Open | State::Signed), None);
    }

    fn transition(&self, id: ResId, kind: &str, to: State, allowed: impl Fn(State) -> bool, paid: Option<u128>) {
        let mut inner = self.lock();
        let Some(entry) = inner.entries.get(&id) else { return };
        if !allowed(entry.state) {
            return;
        }
        let line = match paid {
            Some(p) => json!({ "t": kind, "id": id, "paid": p.to_string() }),
            None => json!({ "t": kind, "id": id }),
        };
        // In memory the change always applies (fail closed: a failed write only stops new reservations).
        let _ = inner.append(&line);
        if let Some(entry) = inner.entries.get_mut(&id) {
            entry.state = to;
            if let Some(p) = paid {
                entry.paid = p;
            }
        }
    }

    /// Records the authorization behind the latest signature of reservation `id` (public data only), so a doubt can later be
    /// checked on chain. Best effort: without it the doubt can only be marked settled by hand.
    pub fn note_voucher(&self, id: ResId, voucher: Voucher) {
        let mut inner = self.lock();
        if !inner.entries.contains_key(&id) {
            return;
        }
        if let Some(file) = voucher_file(&self.path) {
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(file) {
                let _ = f.write_all(format!("{}\n", voucher.to_json(id)).as_bytes()).and_then(|()| f.sync_all());
            }
        }
        if let Some(entry) = inner.entries.get_mut(&id) {
            entry.voucher = Some(voucher);
        }
    }

    /// Closes one doubt and appends the resolution to the ledger. Only a doubt can be resolved. `Released` needs the nonce of
    /// the recorded voucher; without it, or if the record cannot be written, nothing changes and the money stays counted.
    /// Records the hub-direct transaction behind reservation `id` (public data only). A later call for the same id replaces it.
    pub fn note_direct(&self, id: ResId, direct: DirectPay) {
        let mut inner = self.lock();
        if !inner.entries.contains_key(&id) {
            return;
        }
        if let Some(file) = voucher_file(&self.path) {
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(file) {
                let _ = f.write_all(format!("{}\n", direct.to_json(id)).as_bytes()).and_then(|()| f.sync_all());
            }
        }
        if let Some(entry) = inner.entries.get_mut(&id) {
            entry.direct = Some(direct);
        }
    }

    pub fn resolve_doubt(&self, id: ResId, how: Resolution) -> Result<(), String> {
        let mut inner = self.lock();
        let Some(entry) = inner.entries.get(&id) else { return Err("market_request_invalid".into()) };
        if entry.state != State::Doubt {
            return Err("market_doubt_not_open".into());
        }
        let (line, to) = match &how {
            Resolution::Settled { manual } => (json!({ "t": "resolve", "id": id, "as": "settled", "proof": if *manual { "manual" } else { "chain" } }), State::Settled),
            Resolution::Released { nonce } => {
                if !entry.voucher.as_ref().is_some_and(|v| v.nonce.eq_ignore_ascii_case(nonce)) {
                    return Err("market_doubt_no_proof".into());
                }
                (json!({ "t": "resolve", "id": id, "as": "released", "proof": "chain", "n": nonce_tag(nonce) }), State::Released)
            }
            Resolution::ReleasedDirect { tx } => {
                if !entry.direct.as_ref().is_some_and(|d| d.tx.eq_ignore_ascii_case(tx)) {
                    return Err("market_doubt_no_proof".into());
                }
                (json!({ "t": "resolve", "id": id, "as": "released", "proof": "chain", "n": nonce_tag(tx) }), State::Released)
            }
        };
        inner.append(&line)?; // not written: stays in doubt
        if let Some(entry) = inner.entries.get_mut(&id) {
            entry.state = to;
            if to == State::Settled {
                entry.paid = entry.atomic;
            }
        }
        Ok(())
    }

    /// Per-asset amount still available, for every asset (0 where no cap is set).
    pub fn remaining(&self) -> BTreeMap<String, u128> {
        let inner = self.lock();
        ASSETS.iter().copied().chain(inner.caps.keys().map(String::as_str)).map(|a| (a.to_owned(), inner.remaining(a))).collect()
    }

    /// `remaining()` as the tools return it: decimal strings, only assets that have a cap.
    pub fn remaining_json(&self) -> Value {
        let inner = self.lock();
        let mut out = serde_json::Map::new();
        for asset in ASSETS.iter().copied().chain(inner.caps.keys().map(String::as_str)) {
            if inner.caps.get(asset).copied().unwrap_or(0) > 0 {
                out.insert(asset.to_owned(), json!(inner.remaining(asset).to_string()));
            }
        }
        Value::Object(out)
    }

    /// The cap of one asset (0 when unset).
    pub fn cap(&self, asset: &str) -> u128 {
        canonical_asset(asset).map_or(0, |a| self.lock().caps.get(a).copied().unwrap_or(0))
    }

    /// For the run card: per asset the cap, what is settled, what is in doubt (未確定) and what is still reserved.
    pub fn summary(&self) -> Value {
        let inner = self.lock();
        let mut out = serde_json::Map::new();
        let mut keys: Vec<&str> = ASSETS.iter().copied().chain(inner.caps.keys().map(String::as_str)).chain(inner.entries.values().map(|e| e.asset)).collect();
        keys.sort_unstable();
        keys.dedup();
        for asset in keys {
            let cap = inner.caps.get(asset).copied().unwrap_or(0);
            let sum = |want: fn(State) -> bool| inner.entries.values().filter(|e| e.asset == asset && want(e.state)).map(|e| if e.state == State::Settled { e.paid } else { e.atomic }).fold(0u128, u128::saturating_add);
            let (settled, doubt, held) = (sum(|s| s == State::Settled), sum(|s| s == State::Doubt), sum(|s| matches!(s, State::Open | State::Signed)));
            if cap > 0 || settled > 0 || doubt > 0 || held > 0 {
                out.insert(asset.to_owned(), json!({ "cap": cap.to_string(), "settled": settled.to_string(), "doubt": doubt.to_string(), "reserved": held.to_string() }));
            }
        }
        Value::Object(out)
    }

    /// Stops new reservations at once and declines a wallet prompt that is still open for an unsigned reservation. A payment
    /// already signed is not recalled: see `resolve_after_cancel`.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        if self.has_unsigned_reservation() {
            crate::desktop_wallet::decline_open_confirmation();
        }
    }

    /// Marks the run private (`market_call` is then refused: no private data goes to a seller).
    pub fn mark_private(&self) {
        self.private.store(true, Ordering::SeqCst);
    }

    pub fn is_private(&self) -> bool {
        self.private.load(Ordering::SeqCst)
    }

    /// Marks the run as started from the paired Hub panel (every market tool is then refused).
    pub fn mark_remote(&self) {
        self.remote.store(true, Ordering::SeqCst);
    }

    pub fn is_remote(&self) -> bool {
        self.remote.load(Ordering::SeqCst)
    }

    /// The local run ID that usage rows carry (defaults to the run directory's name).
    pub fn set_run_id(&self, id: &str) {
        *self.run_id.lock().unwrap_or_else(|e| e.into_inner()) = id.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).take(64).collect();
    }

    pub fn run_id(&self) -> String {
        self.run_id.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Whether any reservation is waiting for a signature (an open wallet prompt may belong to it).
    pub fn has_unsigned_reservation(&self) -> bool {
        self.lock().entries.values().any(|e| e.state == State::Open)
    }

    /// After `CANCEL_GRACE`: releases what was never signed and marks what is signed as doubt.
    pub fn resolve_after_cancel(&self) {
        let ids: Vec<(ResId, State)> = self.lock().entries.iter().filter(|(_, e)| matches!(e.state, State::Open | State::Signed)).map(|(id, e)| (*id, e.state)).collect();
        for (id, state) in ids {
            if state == State::Signed {
                self.doubt(id);
            } else {
                self.release(id);
            }
        }
    }
}

fn replay(entries: &mut HashMap<ResId, Entry>, next: &mut ResId, line: &Value, vouchers: &HashMap<ResId, Voucher>, directs: &HashMap<ResId, DirectPay>) {
    let Some(id) = line.get("id").and_then(Value::as_u64) else { return };
    let amount = |name: &str| line.get(name).and_then(Value::as_str).and_then(|s| s.parse::<u128>().ok());
    match line.get("t").and_then(Value::as_str) {
        Some("reserve") => {
            let (Some(asset), Some(atomic)) = (line.get("asset").and_then(Value::as_str).and_then(canonical_asset), amount("atomic")) else { return };
            entries.insert(id, Entry { asset, atomic, paid: 0, state: State::Open, voucher: vouchers.get(&id).cloned(), direct: directs.get(&id).cloned() });
            *next = (*next).max(id + 1);
        }
        Some(kind @ ("sign" | "settle" | "release" | "doubt")) => {
            let Some(entry) = entries.get_mut(&id) else { return };
            match kind {
                "sign" => {
                    entry.state = State::Signed;
                    entry.atomic = amount("atomic").map_or(entry.atomic, |a| a.min(entry.atomic));
                }
                "settle" => {
                    entry.state = State::Settled;
                    entry.paid = amount("paid").unwrap_or(entry.atomic);
                }
                "release" => entry.state = State::Released,
                _ => entry.state = State::Doubt,
            }
        }
        Some("resolve") => {
            let Some(entry) = entries.get_mut(&id) else { return };
            // Only a doubt is ever resolved; anything else in the ledger is ignored (fail closed).
            if !matches!(entry.state, State::Doubt | State::Signed) {
                return;
            }
            match line.get("as").and_then(Value::as_str) {
                Some("settled") => {
                    entry.state = State::Settled;
                    entry.paid = entry.atomic;
                }
                // Honoured only with the chain proof for the voucher this ledger recorded; a hand-written line cannot free money.
                Some("released") => {
                    let tag = line.get("n").and_then(Value::as_str);
                    let proven = line.get("proof").and_then(Value::as_str) == Some("chain")
                        && (entry.voucher.as_ref().is_some_and(|v| tag == Some(nonce_tag(&v.nonce).as_str()))
                            || entry.direct.as_ref().is_some_and(|d| tag == Some(nonce_tag(&d.tx).as_str())));
                    if proven {
                        entry.state = State::Released;
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

/// One payment of a stopped run that is still in doubt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoubtItem {
    pub id: ResId,
    pub asset: &'static str,
    pub atomic: u128,
    pub voucher: Option<Voucher>,
    pub direct: Option<DirectPay>,
}

/// The doubts of one ledger file (read-only), in reservation order. A signed entry counts as doubt, as it does after a restart.
pub fn doubts_in(ledger: &Path) -> Vec<DoubtItem> {
    let (entries, _) = load(ledger);
    let mut out: Vec<DoubtItem> = entries
        .iter()
        .filter(|(_, e)| matches!(e.state, State::Doubt | State::Signed))
        .map(|(id, e)| DoubtItem { id: *id, asset: e.asset, atomic: e.atomic, voucher: e.voucher.clone(), direct: e.direct.clone() })
        .collect();
    out.sort_by_key(|d| d.id);
    out
}

/// The spend of a finished run, read from its ledger file (read-only; nothing is opened for writing). Same shape as
/// `RunBudget::summary` except that the cap is unknown here and reads "0". A reservation that was never signed counts as
/// released and a signed one as in doubt, exactly as `RunBudget::open` resolves them on a restart.
pub fn ledger_summary(ledger: &Path) -> Value {
    let (entries, _) = load(ledger);
    let mut out = serde_json::Map::new();
    let mut keys: Vec<&str> = ASSETS.iter().copied().chain(entries.values().map(|e| e.asset)).collect();
    keys.sort_unstable();
    keys.dedup();
    for asset in keys {
        let (mut settled, mut doubt) = (0u128, 0u128);
        for e in entries.values().filter(|e| e.asset == asset) {
            match e.state {
                State::Settled => settled = settled.saturating_add(e.paid),
                State::Signed | State::Doubt => doubt = doubt.saturating_add(e.atomic),
                State::Open | State::Released => {}
            }
        }
        if settled > 0 || doubt > 0 {
            out.insert(asset.to_owned(), json!({ "cap": "0", "settled": settled.to_string(), "doubt": doubt.to_string(), "reserved": "0" }));
        }
    }
    Value::Object(out)
}

/// Replays every ledger folder under `base` (one folder per run chain), so reservations a crashed or killed process left behind are
/// resolved before anything new starts: unsigned ones are released, signed ones become doubt (which keeps counting). A folder for
/// which `live` is true belongs to a run that is running right now and is left alone. Returns how many ledgers were replayed.
pub fn replay_all(base: &Path, live: &dyn Fn(&Path) -> bool) -> usize {
    let Ok(dirs) = std::fs::read_dir(base) else { return 0 };
    let mut replayed = 0;
    for entry in dirs.flatten() {
        let dir = entry.path();
        if !dir.join(LEDGER_FILE).is_file() || live(&dir.join(LEDGER_FILE)) {
            continue;
        }
        if RunBudget::open(&dir, BTreeMap::new()).is_ok() {
            replayed += 1;
        }
    }
    replayed
}

/// How the payment steps of `market::pay_flow` learn what a call may spend. One hold = one reservation made by the tool
/// layer before the call. `pay_flow` checks every payment against it, marks it signed, and the tool layer finishes it
/// (settle, release or doubt) from the call's result.
///
/// Once `signed` has been called, the reservation is never released: a signed authorization or voucher stays valid until the
/// seller's own deadline, so whatever the seller then answers (402, "not taken", an error) cannot prove the money did not move.
/// It is settled when the seller confirms the charge and is otherwise doubt, which keeps counting against the cap.
pub struct Hold<'a> {
    budget: &'a RunBudget,
    id: ResId,
    asset: &'static str,
    /// What was reserved, in `asset`'s atomic units: no single payment may exceed it.
    amount: u128,
    signed: Mutex<Option<(Path2, u128)>>,
    /// Later vouchers of the same call. Each one was reserved on its own, in full, before it was signed.
    extras: Mutex<Vec<(ResId, u128)>>,
    /// An earlier payment of this request was followed up and does not belong to this reservation as it stands.
    outcome: Mutex<Option<Override>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Override {
    /// It was recorded in its own asset; this reservation goes back.
    Elsewhere,
    /// It could not be recorded: this reservation stays counted as doubt.
    Doubt,
}

/// Which way a signed payment goes (how a failure is judged afterwards).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path2 {
    /// x402 `exact`: the buyer signs a typed authorization.
    Exact,
    /// A prepaid-channel voucher.
    Channel,
    /// hub-direct: the buyer's own wallet sends the transaction. Its `signed` is called BEFORE the wallet is asked (the
    /// signature and the broadcast happen inside `market_direct::pay`), so a few errors that are returned before anything
    /// is signed, broadcast or sent to the seller still prove that nothing moved.
    Direct,
    /// An earlier payment of the same request that is being followed up: its money may have moved already.
    Resumed,
}

impl<'a> Hold<'a> {
    /// Reserves `amount` of `asset` and wraps it. Errors are `RunBudget::reserve`'s.
    pub fn reserve(budget: &'a RunBudget, asset: &str, amount: u128) -> Result<Hold<'a>, String> {
        let id = budget.reserve(asset, amount)?;
        let asset = canonical_asset(asset).unwrap_or("USDC");
        Ok(Hold { budget, id, asset, amount, signed: Mutex::new(None), extras: Mutex::new(Vec::new()), outcome: Mutex::new(None) })
    }

    pub fn id(&self) -> ResId {
        self.id
    }

    pub fn asset(&self) -> &'static str {
        self.asset
    }

    pub fn amount(&self) -> u128 {
        self.amount
    }

    /// The way a payment was signed, once one was.
    pub fn path(&self) -> Option<Path2> {
        self.signed.lock().unwrap_or_else(|e| e.into_inner()).map(|(p, _)| p)
    }

    /// Before signing `amount` of `asset`: another asset than the reserved one is `run_budget_unset` (no conversion between
    /// assets), more than the reservation is `run_budget_exhausted`, a cancelled run or a reservation that is no longer
    /// open is `run_cancelled`. Nothing is signed when this fails.
    pub fn permits(&self, asset: &str, amount: u128) -> Result<(), String> {
        if canonical_asset(asset) != Some(self.asset) {
            return Err("run_budget_unset".into());
        }
        if amount > self.amount {
            return Err("run_budget_exhausted".into());
        }
        self.ensure_live()
    }

    /// `run_cancelled` once the run was cancelled or this reservation was resolved. Checked right before a signature is made and
    /// right before a payment is sent.
    pub fn ensure_live(&self) -> Result<(), String> {
        if self.budget.is_live(self.id) { Ok(()) } else { Err("run_cancelled".into()) }
    }

    /// A signature or voucher for `amount` now exists. `Err` means the payment must not be sent (the run was cancelled or the
    /// reservation was already resolved, or a further voucher does not fit what is left); the signature is accounted for all
    /// the same. A second call on one hold is a further voucher: its amount is reserved on top first.
    pub fn signed(&self, path: Path2, amount: u128) -> Result<(), String> {
        let mut slot = self.signed.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some((path, amount));
            return self.budget.signed(self.id, amount);
        }
        let extra = self.budget.reserve(self.asset, amount)?;
        let result = self.budget.signed(extra, amount);
        self.extras.lock().unwrap_or_else(|e| e.into_inner()).push((extra, amount));
        result
    }

    /// Records the authorization of the voucher signed last (the extra one when there is one), for the doubt resolver.
    pub fn note_voucher(&self, voucher: Voucher) {
        let id = self.extras.lock().unwrap_or_else(|e| e.into_inner()).last().map_or(self.id, |(id, _)| *id);
        self.budget.note_voucher(id, voucher);
    }

    /// Records the hub-direct transaction of this reservation (hash, and the sender nonce once known), for the doubt resolver.
    pub fn note_direct(&self, direct: DirectPay) {
        self.budget.note_direct(self.id, direct);
    }

    /// An earlier payment of this request (followed up instead of paying again) came back as `paid` of `asset`. In this hold's
    /// asset it is settled at its real amount (even above the reservation: the money moved); in another asset it is recorded in
    /// that asset and this reservation goes back; if it cannot be recorded this reservation stays counted as doubt.
    pub fn resumed(&self, asset: &str, paid: u128) {
        if paid == 0 || canonical_asset(asset) == Some(self.asset) {
            return;
        }
        if self.budget.record_paid(asset, paid) {
            *self.outcome.lock().unwrap_or_else(|e| e.into_inner()) = Some(Override::Elsewhere);
        } else {
            let _ = self.signed(Path2::Resumed, self.amount);
            *self.outcome.lock().unwrap_or_else(|e| e.into_inner()) = Some(Override::Doubt);
        }
    }

    fn extras(&self) -> Vec<(ResId, u128)> {
        self.extras.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The call ended well: records `paid` (0 for a free answer) and releases the rest. With further vouchers each voucher is
    /// settled at what it signed (any of them may be taken by the seller).
    pub fn finish_ok(&self, paid: u128) {
        let extras = self.extras();
        match *self.outcome.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(Override::Doubt) => return self.budget.doubt(self.id),
            Some(Override::Elsewhere) => return self.budget.settle(self.id, 0),
            None => {}
        }
        if extras.is_empty() {
            return self.budget.settle(self.id, paid);
        }
        let first = self.signed.lock().unwrap_or_else(|e| e.into_inner()).map_or(paid, |(_, a)| a);
        self.budget.settle(self.id, first);
        for (id, amount) in extras {
            self.budget.settle(id, amount);
        }
    }

    /// The call failed with `error`. Nothing signed: released. Signed: never released, whatever the seller answered afterwards
    /// (its refusal comes after the signed header was sent). A paid call whose answer was lost is settled as paid; anything
    /// else is doubt. The one exception is hub-direct, whose `signed` is marked before the wallet is asked.
    pub fn finish_err(&self, error: &str) {
        let signed = *self.signed.lock().unwrap_or_else(|e| e.into_inner());
        let extras = self.extras();
        let Some((path, amount)) = signed else { return self.budget.release(self.id) };
        if error == "market_payment_done_no_reply" {
            self.budget.settle(self.id, amount);
            for (id, extra) in extras {
                self.budget.settle(id, extra);
            }
            return;
        }
        if extras.is_empty() && nothing_moved(path, error) {
            self.budget.release(self.id);
        } else {
            self.budget.doubt(self.id);
            for (id, _) in extras {
                self.budget.doubt(id);
            }
        }
    }
}

/// Errors that prove that no money moved. Only hub-direct has any: its `signed` mark comes before the wallet prompt, and these
/// are returned before a transaction exists. Every other path signs first, so nothing a seller says afterwards proves anything.
fn nothing_moved(path: Path2, error: &str) -> bool {
    const BEFORE_SEND: [&str; 12] = [
        "wallet_user_rejected", "wallet_confirm_busy", "wallet_confirm_unavailable", "market_wallet_changed", "market_insufficient_balance",
        "market_gas_insufficient", "market_direct_unavailable", "market_splitter_not_deployed", "market_splitter_mismatch",
        "market_gate_binding_invalid", "market_store_unavailable", "run_cancelled",
    ];
    path == Path2::Direct && BEFORE_SEND.contains(&error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("run-budget-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn caps(pairs: &[(&str, u128)]) -> BTreeMap<String, u128> {
        pairs.iter().map(|(a, v)| ((*a).to_owned(), *v)).collect()
    }

    #[test]
    fn a_finished_runs_spend_is_read_back_from_its_ledger() {
        let d = dir("ledger-read");
        let b = RunBudget::open(&d, caps(&[("USDC", 5_000_000)])).unwrap();
        let a = b.reserve("USDC", 1_000).unwrap();
        b.signed(a, 1_000);
        b.settle(a, 900);
        let c = b.reserve("USDC", 400).unwrap();
        b.signed(c, 400);
        b.doubt(c);
        let _open = b.reserve("USDC", 77).unwrap();
        let s = ledger_summary(b.ledger_path());
        assert_eq!(s["USDC"]["settled"], "900");
        assert_eq!(s["USDC"]["doubt"], "400");
        assert_eq!(s["USDC"]["reserved"], "0");
        assert!(s.get("JPYC").is_none());
        assert_eq!(ledger_summary(&d.join("missing.jsonl")), json!({}));
    }

    #[test]
    fn no_cap_means_no_payment_and_each_asset_has_its_own() {
        let b = RunBudget::open(&dir("unset"), caps(&[("USDC", 5_000_000)])).unwrap();
        assert_eq!(b.reserve("JPYC", 1).unwrap_err(), "run_budget_unset");
        assert_eq!(b.reserve("AVAX", 1).unwrap_err(), "run_budget_unset");
        assert_eq!(b.reserve("EURC", 1).unwrap_err(), "run_budget_unset");
        assert_eq!(b.reserve("DOGE", 1).unwrap_err(), "market_request_invalid");
        assert_eq!(b.reserve("USDC", 0).unwrap_err(), "market_request_invalid");
        assert!(b.reserve("usdc", 5_000_000).is_ok());
        assert_eq!(RunBudget::open(&dir("zero"), caps(&[("USDC", 0)])).unwrap().reserve("USDC", 1).unwrap_err(), "run_budget_unset");
        assert_eq!(RunBudget::open(&dir("none"), BTreeMap::new()).unwrap().reserve("USDC", 1).unwrap_err(), "run_budget_unset");
    }

    #[test]
    fn caps_are_clamped_to_ten_times_the_hard_cap() {
        let b = RunBudget::open(&dir("clamp"), caps(&[("USDC", u128::MAX), ("JPYC", 1)])).unwrap();
        assert_eq!(b.cap("USDC"), 1_000_000_000);
        assert_eq!(b.cap("JPYC"), 1);
        assert_eq!(max_cap("AVAX"), Some(100 * 1_000_000_000_000_000_000));
        assert_eq!(caps_from_json(&json!({"USDC": "5", "jpyc": "7", "DOGE": "1", "AVAX": 3, "EURC": "-1", "": "2"})), caps(&[("JPYC", 7), ("USDC", 5)]));
    }

    #[test]
    fn a_run_cap_may_name_any_token_by_chain_and_address_and_a_known_token_is_its_symbol() {
        const UNKNOWN: &str = "8453:0x7777777777777777777777777777777777777777";
        const AVAX_USDC: &str = "43114:0xb97ef9ef8734c71904d8002f8b6bc66dd9c48a6e";
        assert_eq!(canonical_asset(AVAX_USDC), Some("USDC"), "a token the API market knows keeps its symbol key");
        assert_eq!(canonical_asset("43114:0x0000000000000000000000000000000000000000"), Some("AVAX"));
        assert_eq!(canonical_asset("8453:0x0000000000000000000000000000000000000000"), Some("8453:0x0000000000000000000000000000000000000000"), "another chain's coin is its own key");
        assert_eq!(canonical_asset(UNKNOWN), Some(UNKNOWN));
        assert_eq!(canonical_asset("8453:0x7777777777777777777777777777777777777777").map(str::as_ptr), canonical_asset(UNKNOWN).map(str::as_ptr), "keys are interned once");
        for bad in ["8453:0xZZ", "08453:0x7777777777777777777777777777777777777777", ":0x7777777777777777777777777777777777777777", "8453:7777777777777777777777777777777777777777", "DOGE", "", "0:0x7777777777777777777777777777777777777777"] {
            assert_eq!(canonical_asset(bad), None, "{bad}");
        }
        assert_eq!(token_key(8453, "NATIVE").as_deref(), Some("8453:0x0000000000000000000000000000000000000000"));
        assert_eq!(parse_token_key(UNKNOWN), Some((8453, "0x7777777777777777777777777777777777777777".to_owned())));
        // the parser accepts the token form beside the symbols; a token with no cap is unset
        assert_eq!(caps_from_json(&json!({ "USDC": "5", UNKNOWN: "9", "8453:0xNOPE": "1" })), caps(&[("USDC", 5), (UNKNOWN, 9)]));
        let b = RunBudget::open(&dir("token-cap"), caps(&[(UNKNOWN, u128::MAX), ("USDC", 100)])).unwrap();
        assert_eq!(b.cap(UNKNOWN), u128::MAX, "no clamp beyond the user's own figure");
        assert_eq!(b.cap("8453:0x8888888888888888888888888888888888888888"), 0, "another token has no cap: run_budget_unset");
        assert_eq!(b.reserve("8453:0x8888888888888888888888888888888888888888", 1).unwrap_err(), "run_budget_unset");
        let id = b.reserve(UNKNOWN, 7).unwrap();
        assert_eq!(b.remaining()[UNKNOWN], u128::MAX - 7);
        assert_eq!(b.remaining_json()[UNKNOWN], (u128::MAX - 7).to_string());
        b.signed(id, 7).unwrap();
        b.settle(id, 7);
        assert_eq!(b.summary()[UNKNOWN]["settled"], "7");
        assert_eq!(b.remaining()["USDC"], 100, "tokens are never summed or converted");
        // a restart reads the token key back from the ledger
        let again = RunBudget::open(&dir_of_ledger(&b), caps(&[(UNKNOWN, 50)])).unwrap();
        assert_eq!(again.remaining()[UNKNOWN], 43);
    }

    fn dir_of_ledger(b: &RunBudget) -> PathBuf {
        b.ledger_path().parent().unwrap().to_path_buf()
    }

    #[test]
    fn reserve_settle_release_and_doubt_keep_the_arithmetic() {
        let b = RunBudget::open(&dir("math"), caps(&[("USDC", 100)])).unwrap();
        let a = b.reserve("USDC", 60).unwrap();
        assert_eq!(b.remaining()["USDC"], 40);
        assert_eq!(b.reserve("USDC", 41).unwrap_err(), "run_budget_exhausted");
        b.signed(a, 60).unwrap();
        b.settle(a, 25);
        assert_eq!(b.remaining()["USDC"], 75);
        let c = b.reserve("USDC", 30).unwrap();
        b.release(c);
        assert_eq!(b.remaining()["USDC"], 75);
        let d = b.reserve("USDC", 50).unwrap();
        b.signed(d, 50).unwrap();
        b.doubt(d);
        assert_eq!(b.remaining()["USDC"], 25, "doubt keeps counting");
        b.release(d); // a doubt is not given back by a release
        assert_eq!(b.remaining()["USDC"], 25);
        b.settle(d, 0); // only a real resolution frees it
        assert_eq!(b.remaining()["USDC"], 75);
        assert_eq!(b.remaining_json(), json!({ "USDC": "75" }));
    }

    #[test]
    fn parallel_reservations_never_exceed_the_cap() {
        let b = std::sync::Arc::new(RunBudget::open(&dir("parallel"), caps(&[("USDC", 1000)])).unwrap());
        let handles: Vec<_> = (0..16)
            .map(|_| {
                let b = std::sync::Arc::clone(&b);
                std::thread::spawn(move || (0..10).filter(|_| b.reserve("USDC", 7).is_ok()).count())
            })
            .collect();
        let won: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
        assert_eq!(won, 142, "1000 / 7 reservations fit, never one more");
        assert_eq!(b.remaining()["USDC"], 1000 - 142 * 7);
    }

    #[test]
    fn a_restart_releases_unsigned_and_turns_signed_into_doubt_which_still_counts() {
        let d = dir("crash");
        {
            let b = RunBudget::open(&d, caps(&[("USDC", 100)])).unwrap();
            let unsigned = b.reserve("USDC", 10).unwrap();
            let signed = b.reserve("USDC", 30).unwrap();
            b.signed(signed, 30).unwrap();
            let settled = b.reserve("USDC", 20).unwrap();
            b.signed(settled, 20).unwrap();
            b.settle(settled, 20);
            assert_eq!((unsigned, signed), (1, 2));
            assert_eq!(b.remaining()["USDC"], 40);
            // the process dies here: no release, no doubt
        }
        let again = RunBudget::open(&d, caps(&[("USDC", 100)])).unwrap();
        assert_eq!(again.remaining()["USDC"], 50, "10 released; 30 in doubt + 20 settled still count");
        let summary = again.summary();
        assert_eq!(summary["USDC"]["doubt"], "30");
        assert_eq!(summary["USDC"]["settled"], "20");
        assert_eq!(summary["USDC"]["reserved"], "0");
        let text = std::fs::read_to_string(d.join(LEDGER_FILE)).unwrap();
        assert!(text.contains("\"t\":\"doubt\"") && text.contains("\"t\":\"release\""));
        // A third start changes nothing and ids keep growing.
        let third = RunBudget::open(&d, caps(&[("USDC", 100)])).unwrap();
        assert_eq!(third.remaining()["USDC"], 50);
        assert_eq!(third.reserve("USDC", 1).unwrap(), 4);
    }

    #[test]
    fn a_torn_last_line_is_ignored_and_the_ledger_holds_no_secret() {
        let d = dir("torn");
        let b = RunBudget::open(&d, caps(&[("JPYC", 1000)])).unwrap();
        let id = b.reserve("JPYC", 10).unwrap();
        b.signed(id, 10).unwrap();
        b.settle(id, 10);
        drop(b);
        let path = d.join(LEDGER_FILE);
        let mut text = std::fs::read_to_string(&path).unwrap();
        for line in text.lines() {
            let v: Value = serde_json::from_str(line).unwrap();
            for key in v.as_object().unwrap().keys() {
                assert!(["t", "id", "asset", "atomic", "paid"].contains(&key.as_str()), "{key}");
            }
        }
        text.push_str("{\"t\":\"reserve\",\"id\":9,\"ass");
        std::fs::write(&path, text).unwrap();
        let again = RunBudget::open(&d, caps(&[("JPYC", 1000)])).unwrap();
        assert_eq!(again.remaining()["JPYC"], 990);
    }

    #[test]
    fn cancel_stops_new_reservations_and_resolves_the_open_ones() {
        let b = RunBudget::open(&dir("cancel"), caps(&[("USDC", 100)])).unwrap();
        let unsigned = b.reserve("USDC", 10).unwrap();
        let signed = b.reserve("USDC", 20).unwrap();
        b.signed(signed, 30).unwrap();
        assert!(b.has_unsigned_reservation());
        b.cancel();
        assert_eq!(b.reserve("USDC", 1).unwrap_err(), "run_cancelled");
        b.resolve_after_cancel();
        assert!(!b.has_unsigned_reservation());
        assert_eq!(b.remaining()["USDC"], 80, "unsigned released, signed in doubt");
        assert_eq!(b.summary()["USDC"]["doubt"], "20");
        let _ = unsigned;
    }

    #[test]
    fn a_hold_judges_each_payment_against_its_own_reservation() {
        let b = RunBudget::open(&dir("hold"), caps(&[("USDC", 100), ("JPYC", 100)])).unwrap();
        let h = Hold::reserve(&b, "USDC", 40).unwrap();
        assert!(h.permits("USDC", 40).is_ok());
        assert_eq!(h.permits("USDC", 41).unwrap_err(), "run_budget_exhausted");
        assert_eq!(h.permits("JPYC", 1).unwrap_err(), "run_budget_unset", "no conversion between assets");
        // nothing signed: any failure releases
        h.finish_err("market_quote_invalid");
        assert_eq!(b.remaining()["USDC"], 100);
        // signed, then the seller refuses the authorization: NOT released (the signed header was sent; it may still be taken)
        let h = Hold::reserve(&b, "USDC", 40).unwrap();
        h.signed(Path2::Exact, 40).unwrap();
        h.finish_err("market_payment_rejected");
        assert_eq!(b.remaining()["USDC"], 60, "a refusal after the signature proves nothing");
        // signed, outcome unknown: doubt
        let h = Hold::reserve(&b, "USDC", 40).unwrap();
        h.signed(Path2::Exact, 40).unwrap();
        h.finish_err("market_payment_unresolved");
        assert_eq!(b.remaining()["USDC"], 20);
        // a direct payment the seller rejected after the chain took it is doubt, not released
        let h = Hold::reserve(&b, "JPYC", 10).unwrap();
        h.signed(Path2::Direct, 10).unwrap();
        h.finish_err("market_payment_rejected");
        assert_eq!(b.remaining()["JPYC"], 90);
        // a declined wallet prompt on the direct path proves nothing moved (its mark comes before the prompt)
        let h = Hold::reserve(&b, "JPYC", 10).unwrap();
        h.signed(Path2::Direct, 10).unwrap();
        h.finish_err("wallet_user_rejected");
        assert_eq!(b.remaining()["JPYC"], 90);
        // the same error after a SIGNED exact payment is not such a proof
        let h = Hold::reserve(&b, "JPYC", 10).unwrap();
        h.signed(Path2::Exact, 10).unwrap();
        h.finish_err("wallet_user_rejected");
        assert_eq!(b.remaining()["JPYC"], 80);
        // a followed-up earlier payment is never released, whatever the error
        let h = Hold::reserve(&b, "JPYC", 10).unwrap();
        h.signed(Path2::Resumed, 10).unwrap();
        h.finish_err("wallet_user_rejected");
        assert_eq!(b.remaining()["JPYC"], 70);
        // paid, answer lost: settled as paid
        let h = Hold::reserve(&b, "JPYC", 30).unwrap();
        h.signed(Path2::Exact, 25).unwrap();
        h.finish_err("market_payment_done_no_reply");
        assert_eq!(b.remaining()["JPYC"], 45);
        let h = Hold::reserve(&b, "JPYC", 30).unwrap();
        h.finish_ok(0);
        assert_eq!(b.remaining()["JPYC"], 45);
    }

    fn dir_of(b: &RunBudget) -> PathBuf {
        b.ledger_path().parent().unwrap().to_path_buf()
    }

    #[test]
    fn a_malicious_seller_that_refuses_after_the_payment_fills_the_cap_and_nothing_comes_back() {
        for (name, path, answer) in [("exact402", Path2::Exact, "market_payment_rejected"), ("exactnot", Path2::Exact, "market_not_charged"), ("chan402", Path2::Channel, "market_payment_rejected"), ("channot", Path2::Channel, "market_not_charged")] {
            let b = RunBudget::open(&dir(name), caps(&[("USDC", 100)])).unwrap();
            for round in 1..=2u128 {
                let h = Hold::reserve(&b, "USDC", 40).unwrap();
                h.permits("USDC", 40).unwrap();
                h.signed(path, 40).unwrap();
                h.finish_err(answer);
                assert_eq!(b.remaining()["USDC"], 100 - 40 * round, "{name}: the signed 40 stays counted");
            }
            assert_eq!(b.reserve("USDC", 40).unwrap_err(), "run_budget_exhausted", "{name}: the cap is full of doubt");
            assert_eq!(b.summary()["USDC"]["doubt"], "80");
            // a restart changes nothing: doubt stays doubt
            let again = RunBudget::open(&dir_of(&b), caps(&[("USDC", 100)])).unwrap();
            assert_eq!(again.remaining()["USDC"], 20, "{name}");
        }
    }

    #[test]
    fn a_signature_after_cancel_is_refused_to_send_and_still_counted() {
        let b = RunBudget::open(&dir("late"), caps(&[("USDC", 100)])).unwrap();
        // 1. cancelled while the entry is still open: no new signature (permits), and a signature that already exists is counted
        let h = Hold::reserve(&b, "USDC", 40).unwrap();
        b.cancel();
        assert_eq!(h.permits("USDC", 40).unwrap_err(), "run_cancelled");
        assert_eq!(h.ensure_live().unwrap_err(), "run_cancelled");
        assert_eq!(h.signed(Path2::Exact, 40).unwrap_err(), "run_cancelled", "the caller must not send the header");
        h.finish_err("run_cancelled");
        assert_eq!(b.remaining()["USDC"], 60, "the signed 40 still counts");
        // 2. the grace ran out first: the open entry was released, then a late signature appears
        let c = RunBudget::open(&dir("late2"), caps(&[("USDC", 100)])).unwrap();
        let id = c.reserve("USDC", 40).unwrap();
        c.cancel();
        c.resolve_after_cancel();
        assert_eq!(c.remaining()["USDC"], 100);
        assert_eq!(c.signed(id, 40).unwrap_err(), "run_cancelled");
        assert_eq!(c.remaining()["USDC"], 60, "a late signature on a released entry is counted as doubt, never as nothing");
        assert_eq!(c.summary()["USDC"]["doubt"], "40");
        // a settled entry cannot take a second signature either
        let d = RunBudget::open(&dir("late3"), caps(&[("USDC", 100)])).unwrap();
        let id = d.reserve("USDC", 40).unwrap();
        d.settle(id, 0);
        assert_eq!(d.signed(id, 40).unwrap_err(), "run_cancelled");
        assert_eq!(d.remaining()["USDC"], 100);
        // the doubt is in the ledger: a restart keeps it
        let again = RunBudget::open(&dir_of(&c), caps(&[("USDC", 100)])).unwrap();
        assert_eq!(again.remaining()["USDC"], 60);
    }

    #[test]
    fn a_second_voucher_is_reserved_on_top_or_refused() {
        let b = RunBudget::open(&dir("second"), caps(&[("USDC", 100)])).unwrap();
        // the first voucher shrinks the reservation to what it signed; a second one needs its own room
        let h = Hold::reserve(&b, "USDC", 40).unwrap();
        h.signed(Path2::Channel, 10).unwrap();
        assert_eq!(b.remaining()["USDC"], 90);
        h.signed(Path2::Channel, 10).unwrap();
        assert_eq!(b.remaining()["USDC"], 80, "both vouchers count");
        h.finish_ok(10);
        assert_eq!(b.remaining()["USDC"], 80, "each voucher settles at what it signed: the seller may take either");
        // no room for the second: refused (nothing is sent), the first stays counted
        let tight = RunBudget::open(&dir("second-tight"), caps(&[("USDC", 60)])).unwrap();
        let h = Hold::reserve(&tight, "USDC", 40).unwrap();
        h.signed(Path2::Channel, 40).unwrap();
        assert_eq!(h.signed(Path2::Channel, 40).unwrap_err(), "run_budget_exhausted");
        h.finish_err("run_budget_exhausted");
        assert_eq!(tight.remaining()["USDC"], 20);
    }

    #[test]
    fn an_earlier_payment_is_recorded_in_its_own_asset_or_as_doubt_never_mislabelled() {
        let b = RunBudget::open(&dir("resumed"), caps(&[("USDC", 100), ("JPYC", 100)])).unwrap();
        // another asset: recorded there, this reservation goes back
        let h = Hold::reserve(&b, "USDC", 40).unwrap();
        h.resumed("JPYC", 7);
        h.finish_ok(7);
        assert_eq!(b.remaining()["USDC"], 100);
        assert_eq!(b.remaining()["JPYC"], 93);
        assert_eq!(b.summary()["JPYC"]["settled"], "7");
        // the same asset above the reservation: counted in full
        let h = Hold::reserve(&b, "USDC", 40).unwrap();
        h.resumed("usdc", 90);
        h.finish_ok(90);
        assert_eq!(b.remaining()["USDC"], 10);
        // an asset the ledger does not know: this reservation stays as doubt
        let h = Hold::reserve(&b, "JPYC", 20).unwrap();
        h.resumed("DOGE", 5);
        h.finish_ok(5);
        assert_eq!(b.summary()["JPYC"]["doubt"], "20");
        // and the record survives a restart
        let again = RunBudget::open(&dir_of(&b), caps(&[("USDC", 100), ("JPYC", 100)])).unwrap();
        assert_eq!((again.remaining()["USDC"], again.remaining()["JPYC"]), (10, 73));
    }

    #[test]
    fn replaying_every_ledger_resolves_what_a_crash_left_and_skips_live_runs() {
        let base = dir("replay-all");
        let make = |name: &str| {
            let d = base.join(name);
            let b = RunBudget::open(&d, caps(&[("USDC", 100)])).unwrap();
            let _open = b.reserve("USDC", 10).unwrap();
            let signed = b.reserve("USDC", 30).unwrap();
            b.signed(signed, 30).unwrap();
            d
        };
        let (one, two, live) = (make("one"), make("two"), make("live"));
        std::fs::create_dir_all(base.join("_chain")).unwrap();
        let live_ledger = live.join(LEDGER_FILE);
        let live_before = std::fs::read_to_string(&live_ledger).unwrap();
        assert_eq!(replay_all(&base, &|path| path == live_ledger), 2);
        for d in [&one, &two] {
            let again = RunBudget::open(d, caps(&[("USDC", 100)])).unwrap();
            assert_eq!(again.remaining()["USDC"], 70, "the unsigned 10 is released; the signed 30 is doubt");
            assert_eq!(again.summary()["USDC"]["doubt"], "30");
        }
        assert_eq!(std::fs::read_to_string(&live_ledger).unwrap(), live_before, "a live run's ledger is not touched");
        assert_eq!(replay_all(&base.join("missing"), &|_| false), 0);
    }
}
