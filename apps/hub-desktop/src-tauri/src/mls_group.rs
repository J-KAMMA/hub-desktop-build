//! MLS groups for Hub Desktop (docs/hub-desktop-messaging/TELEGRAM_CLASS.md, lane L1).
//!
//! RFC 9420 through `openmls`, cipher suite 0x0003 (`MLS_128_DHKEMX25519_CHACHA20POLY1305_SHA256_Ed25519`), one leaf
//! per DEVICE. There is no delivery service, so the rules that a server would normally enforce live here:
//!
//! - Only an admin device commits. The admins are named in the group id (owner plus up to 8 designated people), which is
//!   part of the authenticated group context and cannot change. Everybody else sends proposals (own Update, own leave).
//! - Two commits at one epoch: the one whose serialized message has the lowest SHA-256 wins, everywhere. Commits are
//!   validated when they arrive, held as candidates, and applied by [`MlsDevice::settle`]. A welcome made by a commit is
//!   withheld until `settle` says the commit won, so nobody is welcomed into a dead epoch.
//! - Limits: group 50 people and 150 devices; channel 200 people and 600 devices; 10 devices per person.
//! - Private channels: subscribers cannot write. Every post also carries an Ed25519 signature of the writer's device key
//!   (over group, epoch, time and body); a receiver drops posts from anyone but the owner or an admin.
//! - Past epoch keys are kept for at most 3 epochs; [`MlsDevice::maintain`] also drops those older than 7 days.
//! - Fail closed: wrong epoch, replays, unknown senders, bad certificates and forbidden proposals are errors.
//!
//! A leaf credential is the device's DM key plus a certificate "this device belongs to this person" signed by the
//! person's primary DM key (a primary device certifies itself). Nothing here logs, and no Hub, Account, wallet or
//! device identifier is used to derive a key. State persistence is in `mls_group_store.rs`.

#![allow(dead_code)] // Used by lane L3 (dm_p2p_net, dm_mailbox) once it registers this module.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, MutexGuard};

use ed25519_dalek::{Signature, Signer as _, SigningKey, Verifier as _, VerifyingKey};
use openmls::prelude::tls_codec::{Deserialize as TlsDeserialize, Serialize as TlsSerialize};
use openmls::prelude::*;
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::{MemoryStorage, RustCrypto};
use openmls_traits::OpenMlsProvider;
use sha2::{Digest, Sha256};

#[path = "mls_group_store.rs"]
pub mod store;
#[cfg(test)]
#[path = "mls_group_tests.rs"]
mod tests;

pub const CIPHERSUITE: Ciphersuite = Ciphersuite::MLS_128_DHKEMX25519_CHACHA20POLY1305_SHA256_Ed25519;

pub const GROUP_MAX_PEOPLE: usize = 50;
pub const GROUP_MAX_DEVICES: usize = 150;
pub const CHANNEL_MAX_PEOPLE: usize = 200;
pub const CHANNEL_MAX_DEVICES: usize = 600;
pub const PERSON_MAX_DEVICES: usize = 10;
pub const MAX_ADMINS: usize = 8;
pub const MAX_BODY: usize = 256 * 1024;
pub const PAST_EPOCHS_KEPT: usize = 3;
pub const PAST_EPOCH_MAX_AGE_SECS: u64 = 7 * 24 * 3600;
pub const UPDATE_EVERY_MS: u64 = 7 * 24 * 3600 * 1000;
pub const UPDATE_EVERY_MESSAGES: u32 = 100;

const IDENT_MAGIC: &[u8; 5] = b"HMLS1";
const CERT_DOMAIN: &[u8] = b"hub.mls.cert.v1\0";
const POST_DOMAIN: &[u8] = b"hub.mls.post.v1\0";
const TAG_GROUP_MESSAGE: u8 = 1;
const TAG_CHANNEL_POST: u8 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MlsError {
    UnknownGroup,
    WrongGroup,
    /// Fail closed: the message belongs to an epoch this device cannot or must not read.
    WrongEpoch { got: u64, current: u64 },
    /// A commit or proposal from an earlier epoch.
    Stale,
    NotAdmin,
    NotWriter,
    LimitExceeded(&'static str),
    DuplicateDevice,
    OwnerRemoved,
    BadCredential,
    BadGroupId,
    ForbiddenProposal,
    PendingCommit,
    NothingToCommit,
    TooLarge,
    OwnMessage,
    Malformed(String),
    Mls(String),
    Store(String),
}

impl std::fmt::Display for MlsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for MlsError {}

type R<T> = Result<T, MlsError>;

fn mls<E: std::fmt::Debug>(e: E) -> MlsError {
    MlsError::Mls(format!("{e:?}"))
}

// ---------------------------------------------------------------------------------------------------------------------
// Identity: device key, person key, certificate.

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Ident {
    pub dev: [u8; 32],
    pub person: [u8; 32],
    pub cert: [u8; 64],
}

fn cert_message(dev: &[u8; 32], person: &[u8; 32]) -> Vec<u8> {
    let mut m = CERT_DOMAIN.to_vec();
    m.extend_from_slice(dev);
    m.extend_from_slice(person);
    m
}

/// The certificate the person's primary DM key signs for one of their devices (a primary certifies itself).
pub fn certify_device(person_seed: &[u8; 32], dev_pub: &[u8; 32]) -> [u8; 64] {
    let sk = SigningKey::from_bytes(person_seed);
    let person = sk.verifying_key().to_bytes();
    sk.sign(&cert_message(dev_pub, &person)).to_bytes()
}

pub fn public_key(seed: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(seed).verifying_key().to_bytes()
}

impl Ident {
    fn encode(&self) -> Vec<u8> {
        let mut v = IDENT_MAGIC.to_vec();
        v.extend_from_slice(&self.dev);
        v.extend_from_slice(&self.person);
        v.extend_from_slice(&self.cert);
        v
    }
    fn decode(b: &[u8]) -> R<Self> {
        if b.len() != 5 + 32 + 32 + 64 || &b[..5] != IDENT_MAGIC {
            return Err(MlsError::BadCredential);
        }
        let mut dev = [0u8; 32];
        let mut person = [0u8; 32];
        let mut cert = [0u8; 64];
        dev.copy_from_slice(&b[5..37]);
        person.copy_from_slice(&b[37..69]);
        cert.copy_from_slice(&b[69..133]);
        Ok(Self { dev, person, cert })
    }
    fn verify(&self) -> R<()> {
        let vk = VerifyingKey::from_bytes(&self.person).map_err(|_| MlsError::BadCredential)?;
        VerifyingKey::from_bytes(&self.dev).map_err(|_| MlsError::BadCredential)?;
        vk.verify(&cert_message(&self.dev, &self.person), &Signature::from_bytes(&self.cert))
            .map_err(|_| MlsError::BadCredential)
    }
    fn from_credential(c: &Credential) -> R<Self> {
        let basic = BasicCredential::try_from(c.clone()).map_err(|_| MlsError::BadCredential)?;
        Self::decode(basic.identity())
    }
    /// Reads and fully checks the identity of a leaf: certificate valid, and the leaf signature key is the device key.
    fn from_leaf(leaf: &LeafNode) -> R<Self> {
        let id = Self::from_credential(leaf.credential())?;
        id.verify()?;
        if leaf.signature_key().as_slice() != id.dev {
            return Err(MlsError::BadCredential);
        }
        Ok(id)
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Group descriptor, carried in the group id (so it is authenticated by the group context and immutable).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Group,
    Channel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub kind: Kind,
    pub owner: [u8; 32],
    pub admins: Vec<[u8; 32]>,
}

impl Meta {
    pub fn max_people(&self) -> usize {
        match self.kind {
            Kind::Group => GROUP_MAX_PEOPLE,
            Kind::Channel => CHANNEL_MAX_PEOPLE,
        }
    }
    pub fn max_devices(&self) -> usize {
        match self.kind {
            Kind::Group => GROUP_MAX_DEVICES,
            Kind::Channel => CHANNEL_MAX_DEVICES,
        }
    }
    pub fn is_admin(&self, person: &[u8; 32]) -> bool {
        *person == self.owner || self.admins.contains(person)
    }
    pub fn encode_id(&self, nonce: [u8; 16]) -> Vec<u8> {
        let mut v = vec![1u8, if self.kind == Kind::Group { 0 } else { 1 }];
        v.extend_from_slice(&self.owner);
        v.push(self.admins.len() as u8);
        for a in &self.admins {
            v.extend_from_slice(a);
        }
        v.extend_from_slice(&nonce);
        v
    }
    pub fn parse_id(gid: &[u8]) -> R<Self> {
        if gid.len() < 2 + 32 + 1 + 16 || gid[0] != 1 {
            return Err(MlsError::BadGroupId);
        }
        let kind = match gid[1] {
            0 => Kind::Group,
            1 => Kind::Channel,
            _ => return Err(MlsError::BadGroupId),
        };
        let n = gid[34] as usize;
        if n > MAX_ADMINS || gid.len() != 35 + 32 * n + 16 {
            return Err(MlsError::BadGroupId);
        }
        let mut owner = [0u8; 32];
        owner.copy_from_slice(&gid[2..34]);
        let mut admins = Vec::new();
        for i in 0..n {
            let mut a = [0u8; 32];
            a.copy_from_slice(&gid[35 + 32 * i..67 + 32 * i]);
            if a == owner || admins.contains(&a) {
                return Err(MlsError::BadGroupId);
            }
            admins.push(a);
        }
        Ok(Self { kind, owner, admins })
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Pure policy, shared by the own-commit path and the receive path.

struct Ops {
    adds: Vec<Ident>,
    removes: Vec<LeafNodeIndex>,
}

/// Applies `ops` to the roster and checks the result against the group's rules.
fn check_after(meta: &Meta, roster: &[(LeafNodeIndex, Ident)], ops: &Ops) -> R<()> {
    for r in &ops.removes {
        if !roster.iter().any(|(i, _)| i == r) {
            return Err(MlsError::ForbiddenProposal);
        }
    }
    let mut devs: BTreeSet<[u8; 32]> = BTreeSet::new();
    let mut per_person: HashMap<[u8; 32], usize> = HashMap::new();
    let mut count = 0usize;
    let mut distinct_removes = BTreeSet::new();
    for r in &ops.removes {
        distinct_removes.insert(r.u32());
    }
    for (i, id) in roster {
        if distinct_removes.contains(&i.u32()) {
            continue;
        }
        devs.insert(id.dev);
        *per_person.entry(id.person).or_default() += 1;
        count += 1;
    }
    for id in &ops.adds {
        id.verify()?;
        if !devs.insert(id.dev) {
            return Err(MlsError::DuplicateDevice);
        }
        *per_person.entry(id.person).or_default() += 1;
        count += 1;
    }
    if !per_person.contains_key(&meta.owner) {
        return Err(MlsError::OwnerRemoved);
    }
    if per_person.values().any(|n| *n > PERSON_MAX_DEVICES) {
        return Err(MlsError::LimitExceeded("person_devices"));
    }
    if per_person.len() > meta.max_people() {
        return Err(MlsError::LimitExceeded("people"));
    }
    if count > meta.max_devices() {
        return Err(MlsError::LimitExceeded("devices"));
    }
    Ok(())
}

fn sender_index(s: &Sender) -> R<LeafNodeIndex> {
    match s {
        Sender::Member(i) => Ok(*i),
        _ => Err(MlsError::ForbiddenProposal),
    }
}

fn ident_at(roster: &[(LeafNodeIndex, Ident)], i: LeafNodeIndex) -> R<&Ident> {
    roster.iter().find(|(x, _)| *x == i).map(|(_, id)| id).ok_or(MlsError::BadCredential)
}

/// Whether a proposal by `qp.sender()` is allowed. Also yields the identity an Add brings.
fn proposal_policy(meta: &Meta, roster: &[(LeafNodeIndex, Ident)], qp: &QueuedProposal) -> R<Option<Ident>> {
    let from = sender_index(qp.sender())?;
    let from_id = ident_at(roster, from)?;
    match qp.proposal() {
        Proposal::Add(a) => {
            if !meta.is_admin(&from_id.person) {
                return Err(MlsError::NotAdmin);
            }
            Ok(Some(Ident::from_leaf(a.key_package().leaf_node())?))
        }
        Proposal::Remove(r) => {
            if meta.is_admin(&from_id.person) || r.removed() == from {
                Ok(None)
            } else {
                Err(MlsError::NotAdmin)
            }
        }
        Proposal::Update(u) => {
            if Ident::from_leaf(u.leaf_node())? != *from_id {
                return Err(MlsError::BadCredential);
            }
            Ok(None)
        }
        _ => Err(MlsError::ForbiddenProposal),
    }
}

fn roster_of(group: &MlsGroup) -> R<Vec<(LeafNodeIndex, Ident)>> {
    group
        .members()
        .map(|m| Ok((m.index, Ident::from_credential(&m.credential)?)))
        .collect()
}

// ---------------------------------------------------------------------------------------------------------------------
// Provider and persisted auxiliary state.

#[derive(Default)]
pub(crate) struct Provider {
    crypto: RustCrypto,
    pub(crate) storage: MemoryStorage,
}

impl OpenMlsProvider for Provider {
    type CryptoProvider = RustCrypto;
    type RandProvider = RustCrypto;
    type StorageProvider = MemoryStorage;
    fn storage(&self) -> &Self::StorageProvider {
        &self.storage
    }
    fn crypto(&self) -> &Self::CryptoProvider {
        &self.crypto
    }
    fn rand(&self) -> &Self::RandProvider {
        &self.crypto
    }
}

/// A validated commit that arrived from another admin, waiting for `settle`. Memory only: a sender re-sends.
struct Candidate {
    hash: [u8; 32],
    staged: Box<StagedCommit>,
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct GroupAux {
    /// Hash and welcome of our own staged commit, if any (the commit itself is in the openmls storage).
    pub own_hash: Option<String>,
    pub own_welcome: Option<String>,
    pub last_update_ms: u64,
    pub sent_since_update: u32,
}

#[derive(Default)]
struct Aux {
    groups: HashMap<String, GroupAux>,
    candidates: HashMap<String, Vec<Candidate>>,
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
pub(crate) fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()).collect()
}

pub fn commit_hash(commit_bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(commit_bytes).into()
}

// ---------------------------------------------------------------------------------------------------------------------
// Public types.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnCommit {
    pub commit: Vec<u8>,
    pub hash: [u8; 32],
}

#[derive(Debug, PartialEq, Eq)]
pub enum Settled {
    Nothing,
    /// Our own commit won (or stood alone) and is merged. Send the welcome (if any) to the new devices.
    Won { hash: [u8; 32], welcome: Option<Vec<u8>> },
    /// Another admin's commit with the lowest hash was applied. `dropped_own` says our own staged commit lost.
    Applied { hash: [u8; 32], dropped_own: bool },
    /// The applied commit removed this device; its group state was deleted.
    Removed,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Received {
    Message { person: [u8; 32], device: [u8; 32], body: Vec<u8>, ts_ms: u64 },
    ProposalStored,
    CommitQueued { hash: [u8; 32] },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberInfo {
    pub person: [u8; 32],
    pub device: [u8; 32],
    pub leaf: u32,
}

pub struct MlsDevice {
    pub(crate) provider: Provider,
    signer: SignatureKeyPair,
    seed: [u8; 32],
    cred: CredentialWithKey,
    ident: Ident,
    aux: Mutex<Aux>,
}

fn wire_policy_group_config() -> MlsGroupCreateConfig {
    MlsGroupCreateConfig::builder()
        .ciphersuite(CIPHERSUITE)
        .use_ratchet_tree_extension(true)
        .wire_format_policy(PURE_CIPHERTEXT_WIRE_FORMAT_POLICY)
        .set_past_epoch_deletion_policy(PastEpochDeletionPolicy::MaxEpochs(PAST_EPOCHS_KEPT))
        .sender_ratchet_configuration(SenderRatchetConfiguration::new(10, 1000))
        .padding_size(64)
        .build()
}

fn join_config() -> MlsGroupJoinConfig {
    MlsGroupJoinConfig::builder()
        .use_ratchet_tree_extension(true)
        .wire_format_policy(PURE_CIPHERTEXT_WIRE_FORMAT_POLICY)
        .set_past_epoch_deletion_policy(PastEpochDeletionPolicy::MaxEpochs(PAST_EPOCHS_KEPT))
        .sender_ratchet_configuration(SenderRatchetConfiguration::new(10, 1000))
        .padding_size(64)
        .build()
}

impl MlsDevice {
    /// `dev_seed` is this device's DM key (Ed25519). `person_pub` and `cert` come from the primary device
    /// (`certify_device`); a primary device passes its own public key and its own self-signed certificate.
    pub fn new(dev_seed: &[u8; 32], person_pub: [u8; 32], cert: [u8; 64]) -> R<Self> {
        let dev = public_key(dev_seed);
        let ident = Ident { dev, person: person_pub, cert };
        ident.verify()?;
        Ok(Self::build(dev_seed, ident, Provider::default()))
    }

    /// A primary device: its own person.
    pub fn primary(seed: &[u8; 32]) -> R<Self> {
        let p = public_key(seed);
        Self::new(seed, p, certify_device(seed, &p))
    }

    pub(crate) fn build(dev_seed: &[u8; 32], ident: Ident, provider: Provider) -> Self {
        let signer = SignatureKeyPair::from_raw(SignatureScheme::ED25519, dev_seed.to_vec(), ident.dev.to_vec());
        let cred = CredentialWithKey {
            credential: BasicCredential::new(ident.encode()).into(),
            signature_key: ident.dev.to_vec().into(),
        };
        Self { provider, signer, seed: *dev_seed, cred, ident, aux: Mutex::new(Aux::default()) }
    }

    pub fn ident(&self) -> &Ident {
        &self.ident
    }
    pub fn person(&self) -> [u8; 32] {
        self.ident.person
    }
    pub fn device(&self) -> [u8; 32] {
        self.ident.dev
    }

    fn aux(&self) -> MutexGuard<'_, Aux> {
        self.aux.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn load(&self, gid: &[u8]) -> R<MlsGroup> {
        MlsGroup::load(self.provider.storage(), &GroupId::from_slice(gid))
            .map_err(mls)?
            .filter(|g| g.is_active())
            .ok_or(MlsError::UnknownGroup)
    }

    pub fn has_group(&self, gid: &[u8]) -> bool {
        self.load(gid).is_ok()
    }

    // --- key packages and groups -----------------------------------------------------------------------------------

    /// A fresh single-use KeyPackage for this device, serialized. The private half stays in this device's storage.
    pub fn key_package(&self) -> R<Vec<u8>> {
        let b = KeyPackage::builder()
            .build(CIPHERSUITE, &self.provider, &self.signer, self.cred.clone())
            .map_err(mls)?;
        b.key_package().tls_serialize_detached().map_err(mls)
    }

    /// Reads and fully checks a KeyPackage someone handed over: valid MLS, our ciphersuite, a certified identity whose
    /// signature key is the device key. Returns that identity; the caller decides whether it is the one it expects.
    pub fn inspect_key_package(&self, raw: &[u8]) -> R<Ident> {
        let kp = KeyPackageIn::tls_deserialize_exact(raw)
            .map_err(|e| MlsError::Malformed(format!("{e:?}")))?
            .validate(self.provider.crypto(), ProtocolVersion::Mls10)
            .map_err(mls)?;
        if kp.ciphersuite() != CIPHERSUITE {
            return Err(MlsError::Malformed("ciphersuite".into()));
        }
        Ident::from_leaf(kp.leaf_node())
    }

    /// Creates a group or channel owned by this device's person. Returns the group id.
    pub fn create_group(&self, kind: Kind, extra_admins: &[[u8; 32]], now_ms: u64) -> R<Vec<u8>> {
        if extra_admins.len() > MAX_ADMINS {
            return Err(MlsError::LimitExceeded("admins"));
        }
        let mut admins: Vec<[u8; 32]> = Vec::new();
        for a in extra_admins {
            if *a != self.ident.person && !admins.contains(a) {
                admins.push(*a);
            }
        }
        let meta = Meta { kind, owner: self.ident.person, admins };
        let mut nonce = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce);
        let gid = meta.encode_id(nonce);
        let cfg = wire_policy_group_config();
        MlsGroup::new_with_group_id(&self.provider, &self.signer, &cfg, GroupId::from_slice(&gid), self.cred.clone())
            .map_err(mls)?;
        self.aux().groups.insert(hex(&gid), GroupAux { last_update_ms: now_ms, ..Default::default() });
        Ok(gid)
    }

    /// Joins from a Welcome. Fails closed (and leaves nothing behind) if the group breaks a rule: bad descriptor, a
    /// credential without a valid certificate, or a roster over the limits.
    pub fn join(&self, welcome: &[u8], now_ms: u64) -> R<Vec<u8>> {
        let msg = MlsMessageIn::tls_deserialize_exact(welcome).map_err(|e| MlsError::Malformed(format!("{e:?}")))?;
        let MlsMessageBodyIn::Welcome(w) = msg.extract() else {
            return Err(MlsError::Malformed("not a welcome".into()));
        };
        let staged =
            StagedWelcome::new_from_welcome(&self.provider, &join_config(), w, None).map_err(mls)?;
        let group = staged.into_group(&self.provider).map_err(mls)?;
        let gid = group.group_id().as_slice().to_vec();
        let verdict = (|| -> R<()> {
            let meta = Meta::parse_id(&gid)?;
            if group.ciphersuite() != CIPHERSUITE {
                return Err(MlsError::Malformed("ciphersuite".into()));
            }
            let mut roster = Vec::new();
            for m in group.members() {
                let leaf_ok = Ident::decode(
                    BasicCredential::try_from(m.credential.clone()).map_err(|_| MlsError::BadCredential)?.identity(),
                )?;
                leaf_ok.verify()?;
                if m.signature_key != leaf_ok.dev {
                    return Err(MlsError::BadCredential);
                }
                roster.push((m.index, leaf_ok));
            }
            check_after(&meta, &roster, &Ops { adds: vec![], removes: vec![] })?;
            if !roster.iter().any(|(i, id)| *i == group.own_leaf_index() && id.dev == self.ident.dev) {
                return Err(MlsError::BadCredential);
            }
            Ok(())
        })();
        if let Err(e) = verdict {
            let mut g = group;
            let _ = g.delete(self.provider.storage());
            return Err(e);
        }
        self.aux().groups.insert(hex(&gid), GroupAux { last_update_ms: now_ms, ..Default::default() });
        Ok(gid)
    }

    pub fn epoch(&self, gid: &[u8]) -> R<u64> {
        Ok(self.load(gid)?.epoch().as_u64())
    }

    pub fn confirmation_tag(&self, gid: &[u8]) -> R<Vec<u8>> {
        self.load(gid)?.confirmation_tag().tls_serialize_detached().map_err(mls)
    }

    pub fn members(&self, gid: &[u8]) -> R<Vec<MemberInfo>> {
        let g = self.load(gid)?;
        Ok(roster_of(&g)?
            .into_iter()
            .map(|(i, id)| MemberInfo { person: id.person, device: id.dev, leaf: i.u32() })
            .collect())
    }

    pub fn meta(&self, gid: &[u8]) -> R<Meta> {
        self.load(gid)?;
        Meta::parse_id(gid)
    }

    /// Leaves the group locally and erases its keys (forward secrecy for what was sent before).
    pub fn forget_group(&self, gid: &[u8]) -> R<()> {
        let mut g = self.load(gid)?;
        g.delete(self.provider.storage()).map_err(mls)?;
        let k = hex(gid);
        let mut a = self.aux();
        a.groups.remove(&k);
        a.candidates.remove(&k);
        Ok(())
    }

    // --- own commits (admins only) ---------------------------------------------------------------------------------

    fn commit_inner(
        &self,
        gid: &[u8],
        add_kps: &[Vec<u8>],
        removes: Vec<LeafNodeIndex>,
        force_update: bool,
        use_store: bool,
        enforce: bool,
    ) -> R<OwnCommit> {
        let mut group = self.load(gid)?;
        let meta = Meta::parse_id(gid)?;
        if enforce && !meta.is_admin(&self.ident.person) {
            return Err(MlsError::NotAdmin);
        }
        if group.pending_commit().is_some() {
            return Err(MlsError::PendingCommit);
        }
        let roster = roster_of(&group)?;
        let mut kps = Vec::new();
        let mut ops = Ops { adds: Vec::new(), removes: removes.clone() };
        for raw in add_kps {
            let kp = KeyPackageIn::tls_deserialize_exact(raw)
                .map_err(|e| MlsError::Malformed(format!("{e:?}")))?
                .validate(self.provider.crypto(), ProtocolVersion::Mls10)
                .map_err(mls)?;
            if kp.ciphersuite() != CIPHERSUITE {
                return Err(MlsError::Malformed("ciphersuite".into()));
            }
            ops.adds.push(Ident::from_leaf(kp.leaf_node())?);
            kps.push(kp);
        }
        if use_store {
            for qp in group.pending_proposals() {
                match proposal_policy(&meta, &roster, qp) {
                    Ok(Some(id)) => ops.adds.push(id),
                    Ok(None) => {
                        if let Proposal::Remove(r) = qp.proposal() {
                            ops.removes.push(r.removed());
                        }
                    }
                    Err(_) => {}
                }
            }
        }
        let nothing = ops.adds.is_empty() && ops.removes.is_empty() && !force_update;
        if nothing {
            return Err(MlsError::NothingToCommit);
        }
        if enforce {
            check_after(&meta, &roster, &ops)?;
        }
        let storage = self.provider.storage();
        let mut b = group.commit_builder().consume_proposal_store(use_store).force_self_update(force_update);
        if !kps.is_empty() {
            b = b.propose_adds(kps);
        }
        if !removes.is_empty() {
            b = b.propose_removals(removes);
        }
        let meta2 = meta.clone();
        let roster2 = roster.clone();
        let bundle = b
            .load_psks(storage)
            .map_err(mls)?
            .build(self.provider.rand(), self.provider.crypto(), &self.signer, move |qp| {
                // By-value proposals (ours) are checked above; stored ones only if the policy accepts them.
                match qp.sender() {
                    Sender::Member(_) => proposal_policy(&meta2, &roster2, qp).is_ok(),
                    _ => false,
                }
            })
            .map_err(mls)?
            .stage_commit(&self.provider)
            .map_err(mls)?;
        let commit = bundle.commit().tls_serialize_detached().map_err(mls)?;
        let welcome = match bundle.to_welcome_msg() {
            Some(w) => Some(w.tls_serialize_detached().map_err(mls)?),
            None => None,
        };
        let hash = commit_hash(&commit);
        let mut a = self.aux();
        let ga = a.groups.entry(hex(gid)).or_default();
        ga.own_hash = Some(hex(&hash));
        ga.own_welcome = welcome.map(|w| hex(&w));
        Ok(OwnCommit { commit, hash })
    }

    /// Admin: add devices (KeyPackages from their owners). The welcome is released by `settle` when the commit wins.
    pub fn commit_add(&self, gid: &[u8], key_packages: &[Vec<u8>]) -> R<OwnCommit> {
        self.commit_inner(gid, key_packages, vec![], false, false, true)
    }

    /// Admin: remove the devices with these device keys.
    pub fn commit_remove_devices(&self, gid: &[u8], devices: &[[u8; 32]]) -> R<OwnCommit> {
        let g = self.load(gid)?;
        let roster = roster_of(&g)?;
        let mut idx = Vec::new();
        for d in devices {
            let (i, _) = roster.iter().find(|(_, id)| id.dev == *d).ok_or(MlsError::ForbiddenProposal)?;
            idx.push(*i);
        }
        self.commit_inner(gid, &[], idx, false, false, true)
    }

    /// Admin: remove every device of a person.
    pub fn commit_remove_person(&self, gid: &[u8], person: &[u8; 32]) -> R<OwnCommit> {
        let g = self.load(gid)?;
        let idx: Vec<LeafNodeIndex> =
            roster_of(&g)?.into_iter().filter(|(_, id)| id.person == *person).map(|(i, _)| i).collect();
        if idx.is_empty() {
            return Err(MlsError::ForbiddenProposal);
        }
        self.commit_inner(gid, &[], idx, false, false, true)
    }

    /// Admin: commit the stored proposals (members' own Updates and leaves). Rotates this admin's keys too.
    pub fn commit_pending(&self, gid: &[u8]) -> R<OwnCommit> {
        self.commit_inner(gid, &[], vec![], true, true, true)
    }

    /// Admin: a fresh key for this device and everything below it in the tree.
    pub fn commit_update(&self, gid: &[u8], now_ms: u64) -> R<OwnCommit> {
        let c = self.commit_inner(gid, &[], vec![], true, false, true)?;
        self.note_update(gid, now_ms);
        Ok(c)
    }

    /// Test seam: a commit that skips this device's own policy checks, to prove receivers enforce them anyway.
    #[cfg(test)]
    pub(crate) fn commit_add_unchecked(&self, gid: &[u8], key_packages: &[Vec<u8>]) -> R<OwnCommit> {
        self.commit_inner(gid, key_packages, vec![], false, false, false)
    }

    fn note_update(&self, gid: &[u8], now_ms: u64) {
        if let Some(ga) = self.aux().groups.get_mut(&hex(gid)) {
            ga.last_update_ms = now_ms;
            ga.sent_since_update = 0;
        }
    }

    // --- proposals (everybody) -------------------------------------------------------------------------------------

    /// Any member: a fresh leaf key. An admin merges it with `commit_pending`.
    pub fn propose_update(&self, gid: &[u8], now_ms: u64) -> R<Vec<u8>> {
        let mut g = self.load(gid)?;
        let (m, _) = g
            .propose_self_update(&self.provider, &self.signer, LeafNodeParameters::default())
            .map_err(mls)?;
        self.note_update(gid, now_ms);
        m.tls_serialize_detached().map_err(mls)
    }

    /// Any member except the owner: ask to be removed.
    pub fn propose_leave(&self, gid: &[u8]) -> R<Vec<u8>> {
        let mut g = self.load(gid)?;
        let meta = Meta::parse_id(gid)?;
        if meta.owner == self.ident.person {
            return Err(MlsError::OwnerRemoved);
        }
        let me = g.own_leaf_index();
        let (m, _) = g.propose_remove_member(&self.provider, &self.signer, me).map_err(mls)?;
        m.tls_serialize_detached().map_err(mls)
    }

    /// True when this device is due for a key update: 7 days or 100 messages since the last one.
    pub fn update_due(&self, gid: &[u8], now_ms: u64) -> bool {
        match self.aux().groups.get(&hex(gid)) {
            Some(ga) => now_ms.saturating_sub(ga.last_update_ms) >= UPDATE_EVERY_MS || ga.sent_since_update >= UPDATE_EVERY_MESSAGES,
            None => false,
        }
    }

    // --- application messages --------------------------------------------------------------------------------------

    fn post_message(gid: &[u8], epoch: u64, ts_ms: u64, body: &[u8]) -> Vec<u8> {
        let mut m = POST_DOMAIN.to_vec();
        m.extend_from_slice(&(gid.len() as u16).to_be_bytes());
        m.extend_from_slice(gid);
        m.extend_from_slice(&epoch.to_be_bytes());
        m.extend_from_slice(&ts_ms.to_be_bytes());
        m.extend_from_slice(body);
        m
    }

    /// Encrypts a message to the group. In a channel only the owner's and admins' devices may write.
    pub fn send(&self, gid: &[u8], body: &[u8], now_ms: u64) -> R<Vec<u8>> {
        if body.len() > MAX_BODY {
            return Err(MlsError::TooLarge);
        }
        let mut g = self.load(gid)?;
        let meta = Meta::parse_id(gid)?;
        let payload = self.payload_for(&meta, gid, g.epoch().as_u64(), body, now_ms)?;
        self.protect(&mut g, gid, &payload)
    }

    fn payload_for(&self, meta: &Meta, gid: &[u8], epoch: u64, body: &[u8], now_ms: u64) -> R<Vec<u8>> {
        match meta.kind {
            Kind::Group => {
                let mut p = vec![TAG_GROUP_MESSAGE];
                p.extend_from_slice(body);
                Ok(p)
            }
            Kind::Channel => {
                if !meta.is_admin(&self.ident.person) {
                    return Err(MlsError::NotWriter);
                }
                let sk = SigningKey::from_bytes(&self.seed);
                let sig = sk.sign(&Self::post_message(gid, epoch, now_ms, body)).to_bytes();
                let mut p = vec![TAG_CHANNEL_POST];
                p.extend_from_slice(&now_ms.to_be_bytes());
                p.extend_from_slice(&sig);
                p.extend_from_slice(body);
                Ok(p)
            }
        }
    }

    fn protect(&self, g: &mut MlsGroup, gid: &[u8], payload: &[u8]) -> R<Vec<u8>> {
        let m = g.create_message(&self.provider, &self.signer, payload).map_err(mls)?;
        if let Some(ga) = self.aux().groups.get_mut(&hex(gid)) {
            ga.sent_since_update = ga.sent_since_update.saturating_add(1);
        }
        m.tls_serialize_detached().map_err(mls)
    }

    /// Test seam: encrypts an arbitrary payload as this member, without the sender-side channel rule, to prove that
    /// receivers drop what a non-writer could build by hand.
    #[cfg(test)]
    pub(crate) fn send_raw_payload(&self, gid: &[u8], payload: &[u8]) -> R<Vec<u8>> {
        let mut g = self.load(gid)?;
        self.protect(&mut g, gid, payload)
    }

    /// Test seam: a channel post with a chosen signer key, to show a forged owner signature fails.
    #[cfg(test)]
    pub(crate) fn forge_post(&self, gid: &[u8], forged_with: &[u8; 32], body: &[u8], now_ms: u64) -> R<Vec<u8>> {
        let mut g = self.load(gid)?;
        let sk = SigningKey::from_bytes(forged_with);
        let sig = sk.sign(&Self::post_message(gid, g.epoch().as_u64(), now_ms, body)).to_bytes();
        let mut p = vec![TAG_CHANNEL_POST];
        p.extend_from_slice(&now_ms.to_be_bytes());
        p.extend_from_slice(&sig);
        p.extend_from_slice(body);
        self.protect(&mut g, gid, &p)
    }

    // --- receiving -------------------------------------------------------------------------------------------------

    /// Handles one MLS message for `gid`. Commits are validated and held for `settle`; nothing advances the epoch here.
    pub fn receive(&self, gid: &[u8], bytes: &[u8]) -> R<Received> {
        let mut group = self.load(gid)?;
        let meta = Meta::parse_id(gid)?;
        let msg = MlsMessageIn::tls_deserialize_exact(bytes).map_err(|e| MlsError::Malformed(format!("{e:?}")))?;
        let pm = msg.try_into_protocol_message().map_err(|_| MlsError::Malformed("not a group message".into()))?;
        if pm.group_id().as_slice() != gid {
            return Err(MlsError::WrongGroup);
        }
        let got = pm.epoch().as_u64();
        let current = group.epoch().as_u64();
        if got > current {
            return Err(MlsError::WrongEpoch { got, current });
        }
        let is_app = pm.content_type() == ContentType::Application;
        if got < current && !is_app {
            return Err(MlsError::Stale);
        }
        let hash = commit_hash(bytes);
        if !is_app {
            if let Some(c) = self.aux().candidates.get(&hex(gid)) {
                if c.iter().any(|c| c.hash == hash) {
                    return Ok(Received::CommitQueued { hash });
                }
            }
        }
        let processed = group.process_message(&self.provider, pm).map_err(mls)?;
        let roster = roster_of(&group)?;
        let sender = match processed.sender() {
            Sender::Member(i) => *i,
            _ => return Err(MlsError::ForbiddenProposal),
        };
        let sender_id = ident_at(&roster, sender)?.clone();
        // The credential openmls verified the signature against must be the one in our roster.
        if Ident::from_credential(processed.credential())? != sender_id {
            return Err(MlsError::BadCredential);
        }
        let epoch = processed.epoch().as_u64();
        match processed.into_content() {
            ProcessedMessageContent::ApplicationMessage(am) => {
                let payload = am.into_bytes();
                self.open_payload(&meta, gid, epoch, &sender_id, &payload)
            }
            ProcessedMessageContent::ProposalMessage(qp) => {
                proposal_policy(&meta, &roster, &qp)?;
                if let Proposal::Add(_) = qp.proposal() {
                    // Adds are committed by value by an admin; a stored Add from anybody is only an admin's request.
                }
                group.store_pending_proposal(self.provider.storage(), *qp).map_err(mls)?;
                Ok(Received::ProposalStored)
            }
            ProcessedMessageContent::StagedCommitMessage(sc) => {
                self.check_staged(&meta, &roster, &sender_id, sender, &sc)?;
                let mut a = self.aux();
                let list = a.candidates.entry(hex(gid)).or_default();
                if !list.iter().any(|c| c.hash == hash) {
                    list.push(Candidate { hash, staged: sc });
                }
                Ok(Received::CommitQueued { hash })
            }
            ProcessedMessageContent::OwnPrivateMessage => Err(MlsError::OwnMessage),
            _ => Err(MlsError::ForbiddenProposal),
        }
    }

    fn open_payload(&self, meta: &Meta, gid: &[u8], epoch: u64, sender: &Ident, payload: &[u8]) -> R<Received> {
        let (tag, rest) = payload.split_first().ok_or_else(|| MlsError::Malformed("empty".into()))?;
        match (meta.kind, *tag) {
            (Kind::Group, TAG_GROUP_MESSAGE) => Ok(Received::Message {
                person: sender.person,
                device: sender.dev,
                body: rest.to_vec(),
                ts_ms: 0,
            }),
            (Kind::Channel, TAG_CHANNEL_POST) => {
                if !meta.is_admin(&sender.person) {
                    return Err(MlsError::NotWriter);
                }
                if rest.len() < 8 + 64 {
                    return Err(MlsError::Malformed("short post".into()));
                }
                let ts = u64::from_be_bytes(rest[..8].try_into().expect("8 bytes"));
                let sig = Signature::from_bytes(rest[8..72].try_into().expect("64 bytes"));
                let body = &rest[72..];
                let vk = VerifyingKey::from_bytes(&sender.dev).map_err(|_| MlsError::BadCredential)?;
                vk.verify(&Self::post_message(gid, epoch, ts, body), &sig).map_err(|_| MlsError::NotWriter)?;
                Ok(Received::Message { person: sender.person, device: sender.dev, body: body.to_vec(), ts_ms: ts })
            }
            (Kind::Channel, _) => Err(MlsError::NotWriter),
            _ => Err(MlsError::Malformed("tag".into())),
        }
    }

    fn check_staged(
        &self,
        meta: &Meta,
        roster: &[(LeafNodeIndex, Ident)],
        sender_id: &Ident,
        sender: LeafNodeIndex,
        sc: &StagedCommit,
    ) -> R<()> {
        if !meta.is_admin(&sender_id.person) {
            return Err(MlsError::NotAdmin);
        }
        let mut ops = Ops { adds: vec![], removes: vec![] };
        for qp in sc.queued_proposals() {
            match proposal_policy(meta, roster, qp)? {
                Some(id) => ops.adds.push(id),
                None => {
                    if let Proposal::Remove(r) = qp.proposal() {
                        ops.removes.push(r.removed());
                    }
                }
            }
        }
        if let Some(leaf) = sc.update_path_leaf_node() {
            if Ident::from_leaf(leaf)? != *ident_at(roster, sender)? {
                return Err(MlsError::BadCredential);
            }
        }
        check_after(meta, roster, &ops)
    }

    // --- settling --------------------------------------------------------------------------------------------------

    /// Picks the commit with the lowest hash among our own staged one and every validated candidate, and applies it.
    pub fn settle(&self, gid: &[u8]) -> R<Settled> {
        let mut group = self.load(gid)?;
        let key = hex(gid);
        let mut cands = self.aux().candidates.remove(&key).unwrap_or_default();
        cands.sort_by(|a, b| a.hash.cmp(&b.hash));
        let own_hash: Option<[u8; 32]> = if group.pending_commit().is_some() {
            self.aux()
                .groups
                .get(&key)
                .and_then(|g| g.own_hash.as_deref().and_then(unhex))
                .and_then(|v| v.try_into().ok())
        } else {
            None
        };
        let own_wins = match (own_hash, cands.first()) {
            (Some(o), Some(c)) => o < c.hash,
            (Some(_), None) => true,
            _ => false,
        };
        if own_wins {
            group.merge_pending_commit(&self.provider).map_err(mls)?;
            let mut a = self.aux();
            let ga = a.groups.entry(key).or_default();
            let welcome = ga.own_welcome.take().and_then(|w| unhex(&w));
            ga.own_hash = None;
            return Ok(Settled::Won { hash: own_hash.unwrap_or_default(), welcome });
        }
        let Some(best) = cands.into_iter().next() else {
            return Ok(Settled::Nothing);
        };
        let removed_self = best.staged.self_removed();
        group.merge_staged_commit(&self.provider, *best.staged).map_err(mls)?;
        {
            let mut a = self.aux();
            if let Some(ga) = a.groups.get_mut(&key) {
                ga.own_hash = None;
                ga.own_welcome = None;
            }
        }
        if removed_self {
            let mut g = MlsGroup::load(self.provider.storage(), &GroupId::from_slice(gid))
                .map_err(mls)?
                .ok_or(MlsError::UnknownGroup)?;
            g.delete(self.provider.storage()).map_err(mls)?;
            let mut a = self.aux();
            a.groups.remove(&hex(gid));
            return Ok(Settled::Removed);
        }
        Ok(Settled::Applied { hash: best.hash, dropped_own: own_hash.is_some() })
    }

    /// Receive one message and, if it is a commit, settle at once (the single-commit case).
    pub fn receive_and_settle(&self, gid: &[u8], bytes: &[u8]) -> R<(Received, Settled)> {
        let r = self.receive(gid, bytes)?;
        let s = if matches!(r, Received::CommitQueued { .. }) { self.settle(gid)? } else { Settled::Nothing };
        Ok((r, s))
    }

    /// Drops past-epoch secrets: at most 3 epochs back (set at creation) and none older than 7 days.
    pub fn maintain(&self, gid: &[u8]) -> R<()> {
        let mut g = self.load(gid)?;
        g.delete_past_epoch_secrets(
            &self.provider,
            PastEpochDeletion::older_than_duration(std::time::Duration::from_secs(PAST_EPOCH_MAX_AGE_SECS))
                .max_past_epochs(PAST_EPOCHS_KEPT),
        )
        .map_err(mls)
    }

    pub(crate) fn aux_snapshot(&self) -> HashMap<String, GroupAux> {
        self.aux().groups.clone()
    }
    pub(crate) fn aux_restore(&self, groups: HashMap<String, GroupAux>) {
        self.aux().groups = groups;
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Frame bridge: the `(k, ct)` pair of the `grp` frame (dm_p2p_proto.rs, lane L2). `k` is one of app, commit, proposal,
// welcome; `ct` is the base64url (no padding) encoding of the MLS message bytes. This module only produces and
// consumes that pair; the frame, its signature and its transport belong to L2 and L3.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameKind {
    App,
    Commit,
    Proposal,
    Welcome,
}

impl FrameKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Commit => "commit",
            Self::Proposal => "proposal",
            Self::Welcome => "welcome",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "app" => Self::App,
            "commit" => Self::Commit,
            "proposal" => Self::Proposal,
            "welcome" => Self::Welcome,
            _ => return None,
        })
    }
}

/// What to put in a `grp` frame: `k` and `ct`.
pub fn frame_parts(kind: FrameKind, mls_bytes: &[u8]) -> (&'static str, String) {
    use base64::Engine as _;
    (kind.as_str(), base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mls_bytes))
}

pub enum FrameOutcome {
    /// Result of `receive` (app, commit, proposal).
    Received(Received),
    /// A welcome was accepted; the group id.
    Joined(Vec<u8>),
}

impl MlsDevice {
    /// Handles the `(k, ct)` of an incoming `grp` frame for group `gid` (for a welcome the group id is learned from it).
    /// `k` must agree with what the message really is; a mismatch is refused.
    pub fn receive_frame(&self, gid: &[u8], k: &str, ct: &str, now_ms: u64) -> R<FrameOutcome> {
        use base64::Engine as _;
        let kind = FrameKind::parse(k).ok_or_else(|| MlsError::Malformed("k".into()))?;
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(ct)
            .map_err(|_| MlsError::Malformed("ct".into()))?;
        if kind == FrameKind::Welcome {
            let joined = self.join(&bytes, now_ms)?;
            if joined != gid {
                let _ = self.forget_group(&joined);
                return Err(MlsError::WrongGroup);
            }
            return Ok(FrameOutcome::Joined(joined));
        }
        let pm = MlsMessageIn::tls_deserialize_exact(&bytes)
            .map_err(|e| MlsError::Malformed(format!("{e:?}")))?
            .try_into_protocol_message()
            .map_err(|_| MlsError::Malformed("not a group message".into()))?;
        let actual = match pm.content_type() {
            ContentType::Application => FrameKind::App,
            ContentType::Commit => FrameKind::Commit,
            ContentType::Proposal => FrameKind::Proposal,
        };
        if actual != kind {
            return Err(MlsError::Malformed("k does not match the message".into()));
        }
        self.receive(gid, &bytes).map(FrameOutcome::Received)
    }

    /// Device removal across groups (the card side, `without_device`, only edits the device list): for every group
    /// where this device's person is an admin, a commit removing `device`. Groups where it is not an admin are left
    /// to that group's admins and are listed in `not_admin`.
    pub fn remove_device_everywhere(&self, device: &[u8; 32]) -> (Vec<(Vec<u8>, OwnCommit)>, Vec<Vec<u8>>) {
        let mut done = Vec::new();
        let mut not_admin = Vec::new();
        let gids: Vec<Vec<u8>> = self.aux().groups.keys().filter_map(|k| unhex(k)).collect();
        for gid in gids {
            let present = self.members(&gid).map(|m| m.iter().any(|x| x.device == *device)).unwrap_or(false);
            if !present {
                continue;
            }
            match self.commit_remove_devices(&gid, &[*device]) {
                Ok(c) => done.push((gid, c)),
                Err(_) => not_admin.push(gid),
            }
        }
        (done, not_admin)
    }
}
