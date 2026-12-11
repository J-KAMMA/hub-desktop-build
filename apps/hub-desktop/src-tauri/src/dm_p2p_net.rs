//! DM over Tor: the onion service, outgoing connections and the stream handlers (docs/hub-dm-p2p/DESIGN.md sections 4, 5).
//!
//! All peer traffic goes through this module's own Arti client (client plus onion service, never a relay, exit or
//! bridge) and never falls back to a clear connection. The stream handlers (`Node::serve`, `Node::deliver`) are
//! generic over any async stream, so the protocol is tested end to end without a network.
//!
//! Key placement: the onion service identity IS the DM key. Arti 0.49 accepts an external HS identity keypair
//! (`launch_onion_service_with_hsid`, feature `experimental-api`), so the onion address is derived from the DM key and
//! a card can be checked ("the first endpoint is the onion of dmKey") without extra signatures. Arti writes the identity
//! into its keystore under `%LOCALAPPDATA%\Hub Local Runner\dm\onion\state\keystore`; this module deletes that folder
//! before every launch and after every stop, so the key lives on disk only while the service runs. The OS keyring
//! remains the only durable home of the DM key.
//!
//! Lane L3: a stream carries any generation of frame (`read_any_frame`). Version 1 frames are handled here; group, file,
//! sync and link frames are handled in `dm_multi` (`Node::handle_frame`), which the mailbox hand-over uses too.
//!
//! Nothing here logs. Never log bodies, onion addresses or keys.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt as _;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::dm_groups::{GroupEvent, Groups};
use crate::dm_multi::{Flow, Multi};
use crate::dm_p2p_proto::{self as proto, AnyFrame, Card, DmKey, Frame};
use crate::dm_p2p_store::{dm_dir, Outgoing, Store};

pub type Check<T> = Result<T, &'static str>;

/// Onion port used for the DM stream.
pub const DM_PORT: u16 = 80;
const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(150);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(90);
pub(crate) const HELLO_TIMEOUT: Duration = Duration::from_secs(30);
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const ACK_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_FRAMES_PER_CONNECTION: usize = 200;
const MAX_CONCURRENT_CONNECTIONS: usize = 16;
/// Messages kept from a peer we have not accepted yet. Beyond this nothing more is stored or acknowledged.
pub(crate) const MAX_REQUEST_MESSAGES: i64 = 50;

pub trait Events: Send + Sync {
    fn message(&self, peer_key: &str, id: &str);
    fn status(&self, id: &str, status: &str);
    fn key_changed(&self, peer_key: &str);
    /// A verified, decrypted and validated call signalling payload from an accepted peer (JSON, `dm_call::CallBody`).
    fn call(&self, _peer_key: &str, _payload: &str) {}
    /// A group or channel changed, or a group message arrived.
    fn group(&self, _event: &GroupEvent) {}
    /// The device link or the own-device list changed (`what` is a short tag, never a key).
    fn link(&self, _what: &str) {}
    /// A file or sticker transfer changed (`peer_key`, transfer id, state tag).
    fn file(&self, _peer_key: &str, _transfer: &str, _state: &str) {}
}

/// Idle time after which the sending side of a call link closes it. Always below `IDLE_TIMEOUT`, which is how long the
/// receiver keeps a quiet connection: a link the sender still considers open must never be one the receiver has dropped.
const CALL_LINK_IDLE: Duration = Duration::from_secs(45);
const _: () = assert!(CALL_LINK_IDLE.as_secs() < IDLE_TIMEOUT.as_secs());

// ---------------------------------------------------------------------------
// Protocol handlers (stream generic)
// ---------------------------------------------------------------------------

pub struct Node {
    pub store: Arc<Store>,
    pub key: Arc<DmKey>,
    pub events: Arc<dyn Events>,
    /// Our card for the `hello` frame.
    pub card: std::sync::Mutex<Card>,
    /// Group engine (lane L1 core, lane L3 transport). Inactive until `activate_*` is called.
    pub groups: Arc<Groups>,
    /// Device link, own-device, file and mailbox state (lane L3).
    pub multi: Multi,
}

impl Node {
    pub fn new(store: Arc<Store>, key: Arc<DmKey>, events: Arc<dyn Events>, card: Card) -> Self {
        let groups = Arc::new(Groups::new_memory(key.clone()));
        Self::with_groups(store, key, events, card, groups)
    }

    pub fn with_groups(store: Arc<Store>, key: Arc<DmKey>, events: Arc<dyn Events>, card: Card, groups: Arc<Groups>) -> Self {
        Self { store, key, events, card: std::sync::Mutex::new(card), groups, multi: Multi::default() }
    }

    pub(crate) fn hello(&self) -> Frame {
        Frame::Hello { v: proto::PROTOCOL_VERSION, from: self.card_now() }
    }

    pub fn card_now(&self) -> Card {
        self.card.lock().map(|c| c.clone()).unwrap_or_else(|p| p.into_inner().clone())
    }

    /// Receiver side. Returns when the peer ends the stream, misbehaves, or goes idle.
    pub async fn serve<S: AsyncRead + AsyncWrite + Unpin + Send>(&self, stream: S) {
        // A device that runs as somebody's mailbox speaks only the mailbox protocol.
        if let Some(mailbox) = self.multi.mailbox_role() {
            mailbox.serve(stream).await;
            return;
        }
        let (mut reader, mut writer) = tokio::io::split(stream);
        let now = proto::now_ms();
        // 1. hello
        let Ok(Ok(Some(AnyFrame::V1(Frame::Hello { v, from })))) = tokio::time::timeout(HELLO_TIMEOUT, proto::read_any_frame(&mut reader)).await else { return };
        if v != proto::PROTOCOL_VERSION || proto::validate_card(&from, now).is_err() {
            return;
        }
        let peer_key = from.dm_key.clone();
        match self.store.get_pin(&peer_key) {
            Ok(Some(pin)) if pin.state == "blocked" => return,
            Ok(Some(_)) => {
                let _ = self.store.upsert_pin(&from, None, None, None, "ok", now);
            }
            // Unknown but validly signed: a pin is made when the first message, read mark or call frame arrives. A device
            // that only carries group, sync or link frames is not a contact.
            Ok(None) => {}
            Err(_) => return,
        }
        // Answer with our own hello so the sender can pin us on a first contact the other way round.
        if proto::write_frame(&mut writer, &self.hello()).await.is_err() {
            return;
        }
        // 2. frames
        for _ in 0..MAX_FRAMES_PER_CONNECTION {
            let frame = match tokio::time::timeout(IDLE_TIMEOUT, crate::dm_multi::read_wire(&mut reader)).await {
                Ok(Ok(Some(crate::dm_multi::Wire::Dm(frame)))) => frame,
                // Member relay (after the hello, like any other frame): a deposit is answered and the connection goes on; a
                // pull is served once and ends the connection.
                Ok(Ok(Some(crate::dm_multi::Wire::Relay(relay)))) => {
                    use crate::dm_multi::RelayFrame;
                    match relay {
                        RelayFrame::RPut { to, frame } => {
                            let answer = self.on_relay_put(&from, &to, &frame);
                            if crate::dm_multi::write_relay(&mut writer, &answer).await.is_err() {
                                return;
                            }
                            continue;
                        }
                        RelayFrame::RPull { device } => {
                            self.serve_relay_pull(&mut reader, &mut writer, &from, &device).await;
                            return;
                        }
                        _ => return,
                    }
                }
                _ => return,
            };
            match self.handle_frame(&from, frame) {
                Flow::Ack(id) => {
                    if proto::write_frame(&mut writer, &Frame::Ack { id }).await.is_err() {
                        return;
                    }
                }
                Flow::Continue => {}
                Flow::Close => return,
            }
        }
    }

    /// One received frame from the device whose `hello` card is `from` (or, for a mailbox hand-over, whose card the
    /// depositor named). Pure state change: the caller writes the answer.
    pub fn handle_frame(&self, from: &Card, frame: AnyFrame) -> Flow {
        let peer_key = from.dm_key.as_str();
        let state = match self.store.get_pin(peer_key) {
            Ok(Some(pin)) => Some(pin.state),
            Ok(None) => None,
            Err(_) => return Flow::Close,
        };
        if state.as_deref() == Some("blocked") {
            return Flow::Close;
        }
        match frame {
            AnyFrame::V1(frame) => self.handle_v1(from, state, frame),
            AnyFrame::V2(frame) => self.handle_v2(from, state.as_deref(), frame),
        }
    }

    /// Makes the pin for a peer whose first message-like frame arrived. Returns the state.
    fn pin_on_first_frame(&self, from: &Card, state: Option<String>) -> Option<String> {
        match state {
            Some(state) => Some(state),
            None => {
                self.store.upsert_pin(from, None, None, None, "request", proto::now_ms()).ok()?;
                Some("request".to_string())
            }
        }
    }

    fn handle_v1(&self, from: &Card, state: Option<String>, frame: Frame) -> Flow {
        let peer_key = from.dm_key.clone();
        match frame {
            Frame::Msg { id, ts, ct, nonce, epk, reply_to, sig } => {
                let sealed = proto::Sealed { ct, nonce, epk };
                if proto::verify_msg(&peer_key, &id, ts, &sealed, reply_to.as_deref(), &sig, proto::now_ms()).is_err() {
                    return Flow::Close;
                }
                // Decrypted only here, on the recipient device.
                let Ok(body) = proto::open_body(&self.key, &peer_key, &id, ts, &sealed) else { return Flow::Close };
                let Some(state) = self.pin_on_first_frame(from, state) else { return Flow::Close };
                if state == "request" && self.store.count_incoming(&peer_key).unwrap_or(i64::MAX) >= MAX_REQUEST_MESSAGES {
                    return Flow::Close;
                }
                match self.store.insert_message(&id, &peer_key, false, ts, &body, reply_to.as_deref(), "sent", true) {
                    Ok(inserted) => {
                        if inserted {
                            self.events.message(&peer_key, &id);
                            // The primary hands what it received to the person's other devices (sealed `sync` frames).
                            self.forward_to_siblings(from, &state, &id, ts, &body, reply_to.as_deref());
                        }
                    }
                    // Not stored means not acknowledged: the sender keeps it and retries.
                    Err(_) => return Flow::Close,
                }
                Flow::Ack(id)
            }
            Frame::Read { ids } => {
                if ids.len() > proto::MAX_READ_IDS || ids.iter().any(|id| !proto::valid_message_id(id)) {
                    return Flow::Close;
                }
                // Read marks are mutual: with our own receipts off, the peer's are not shown either.
                if self.pin_on_first_frame(from, state).is_none() || !self.multi.receipts().may_show_read(crate::dm_files::ChatKind::OneToOne) {
                    return Flow::Continue;
                }
                if let Ok(changed) = self.store.mark_mine_read(&peer_key, &ids) {
                    for id in changed {
                        self.events.status(&id, "read");
                    }
                }
                Flow::Continue
            }
            Frame::Ack { .. } => Flow::Continue,
            Frame::Call { id, ts, ct, nonce, epk, sig } => {
                // Calls reach only accepted peers (state "ok", checked on every frame) and never in anonymous mode.
                // Everything else is dropped without an answer, so a caller learns nothing.
                let state = self.pin_on_first_frame(from, state);
                if !crate::dm_call::incoming_allowed(state.as_deref(), self.anonymous()) {
                    return Flow::Continue;
                }
                let sealed = proto::Sealed { ct, nonce, epk };
                if proto::verify_call(&peer_key, &id, ts, &sealed, &sig, proto::now_ms()).is_err() {
                    return Flow::Close;
                }
                if !crate::dm_call::first_seen(&id) {
                    return Flow::Continue;
                }
                let Ok(body) = proto::open_call(&self.key, &peer_key, &id, ts, &sealed) else { return Flow::Close };
                if crate::dm_call::parse_call_payload(&body).is_ok() {
                    self.events.call(&peer_key, &body);
                }
                Flow::Continue
            }
            Frame::Hello { .. } => Flow::Close,
        }
    }

    fn anonymous(&self) -> bool {
        crate::dm_call::anonymous_now()
    }

    /// Sender side of a call link: `hello`, then every payload from `payloads` as one sealed, signed `call` frame, until
    /// the channel closes or stays idle. Nothing is acknowledged and nothing is queued for retry: signalling that did not
    /// get through is the call failing. `Err` means the peer could not be reached or verified, or a write failed.
    pub async fn call_link<S: AsyncRead + AsyncWrite + Unpin + Send>(&self, stream: S, expected_peer: &str, mut payloads: tokio::sync::mpsc::UnboundedReceiver<String>) -> Check<()> {
        self.call_link_with(stream, expected_peer, &mut payloads, &mut None).await
    }

    /// Like `call_link`, but a payload whose write failed is left in `carry` so that the caller can open a new link and
    /// send it first (a hangup must not be lost with a dead connection).
    pub async fn call_link_with<S: AsyncRead + AsyncWrite + Unpin + Send>(
        &self,
        stream: S,
        expected_peer: &str,
        payloads: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
        carry: &mut Option<String>,
    ) -> Check<()> {
        let (mut reader, mut writer) = tokio::io::split(stream);
        if proto::write_frame(&mut writer, &self.hello()).await.is_err() {
            return Err("peer_unreachable");
        }
        let peer_card = match tokio::time::timeout(HELLO_TIMEOUT, proto::read_frame(&mut reader)).await {
            Ok(Ok(Some(Frame::Hello { v, from }))) if v == proto::PROTOCOL_VERSION && from.dm_key == expected_peer && proto::validate_card(&from, proto::now_ms()).is_ok() => from,
            _ => return Err("peer_unreachable"),
        };
        loop {
            let payload = match carry.take() {
                Some(payload) => payload,
                None => match tokio::time::timeout(CALL_LINK_IDLE, payloads.recv()).await {
                    Ok(Some(payload)) => payload,
                    _ => break,
                },
            };
            let id = proto::new_message_id();
            let ts = proto::now_ms();
            let Ok(sealed) = proto::seal_call(&self.key.public_b64(), expected_peer, &peer_card.enc_key, &id, ts, &payload) else { continue };
            let sig = proto::sign_call(&self.key, &id, ts, &sealed.epk, &sealed.nonce, &sealed.ct);
            let frame = Frame::Call { id, ts, ct: sealed.ct, nonce: sealed.nonce, epk: sealed.epk, sig };
            if proto::write_frame(&mut writer, &frame).await.is_err() {
                *carry = Some(payload);
                return Err("peer_unreachable");
            }
        }
        Ok(())
    }

    /// The signed `msg` frame for one outbox item, sealed to `peer_card`'s device key.
    pub(crate) fn msg_frame(&self, peer_card: &Card, item: &Outgoing) -> Check<Frame> {
        // Sealed to the card's encKey, fresh ephemeral key each time; only the peer's device can open it.
        let sealed = proto::seal_body(&self.key.public_b64(), &peer_card.dm_key, &peer_card.enc_key, &item.id, item.ts, &item.body)?;
        let sig = proto::sign_message(&self.key, &item.id, item.ts, &sealed.epk, &sealed.nonce, &sealed.ct, item.reply_to.as_deref());
        Ok(Frame::Msg { id: item.id.clone(), ts: item.ts, ct: sealed.ct, nonce: sealed.nonce, epk: sealed.epk, reply_to: item.reply_to.clone(), sig })
    }

    /// Sender side over an already connected stream: `hello`, then each message until its `ack`.
    /// Returns the ids that were acknowledged. Acknowledged ids are recorded (status `sent`, leave the outbox).
    pub async fn deliver<S: AsyncRead + AsyncWrite + Unpin + Send>(&self, stream: S, expected_peer: &str, items: &[Outgoing]) -> Vec<String> {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let mut acked = Vec::new();
        if proto::write_frame(&mut writer, &self.hello()).await.is_err() {
            return acked;
        }
        // The peer's hello proves the key behind the onion we dialled; anything else is not the pinned peer.
        let peer_card = match tokio::time::timeout(HELLO_TIMEOUT, proto::read_frame(&mut reader)).await {
            Ok(Ok(Some(Frame::Hello { v, from }))) if v == proto::PROTOCOL_VERSION && from.dm_key == expected_peer && proto::validate_card(&from, proto::now_ms()).is_ok() => {
                let _ = self.store.upsert_pin(&from, None, None, None, "ok", proto::now_ms());
                from
            }
            _ => return acked,
        };
        for item in items {
            let Ok(frame) = self.msg_frame(&peer_card, item) else { break };
            if proto::write_frame(&mut writer, &frame).await.is_err() {
                break;
            }
            let wait = async {
                loop {
                    match proto::read_frame(&mut reader).await {
                        Ok(Some(Frame::Ack { id })) if id == item.id => return true,
                        Ok(Some(Frame::Read { ids })) => {
                            if ids.len() <= proto::MAX_READ_IDS && ids.iter().all(|id| proto::valid_message_id(id)) {
                                if let Ok(changed) = self.store.mark_mine_read(expected_peer, &ids) {
                                    for id in changed {
                                        self.events.status(&id, "read");
                                    }
                                }
                            }
                        }
                        Ok(Some(_)) => {}
                        _ => return false,
                    }
                }
            };
            if !matches!(tokio::time::timeout(ACK_TIMEOUT, wait).await, Ok(true)) {
                break;
            }
            if self.store.set_status(&item.id, "sent").is_ok() && self.store.outbox_done(&item.id).is_ok() {
                self.events.status(&item.id, "sent");
                acked.push(item.id.clone());
            }
        }
        acked
    }

    /// Sends read marks for messages we received. Best effort, no retry.
    pub async fn send_read<S: AsyncRead + AsyncWrite + Unpin + Send>(&self, stream: S, expected_peer: &str, ids: Vec<String>) {
        let (mut reader, mut writer) = tokio::io::split(stream);
        if proto::write_frame(&mut writer, &self.hello()).await.is_err() {
            return;
        }
        match tokio::time::timeout(HELLO_TIMEOUT, proto::read_frame(&mut reader)).await {
            Ok(Ok(Some(Frame::Hello { from, .. }))) if from.dm_key == expected_peer && proto::validate_card(&from, proto::now_ms()).is_ok() => {}
            _ => return,
        }
        for chunk in ids.chunks(proto::MAX_READ_IDS) {
            if proto::write_frame(&mut writer, &Frame::Read { ids: chunk.to_vec() }).await.is_err() {
                return;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Arti
// ---------------------------------------------------------------------------

type Client = arti_client::TorClient<tor_rtcompat::PreferredRuntime>;

fn onion_dir() -> PathBuf {
    dm_dir().join("onion")
}

fn wipe_keystore() {
    let _ = std::fs::remove_dir_all(onion_dir().join("state").join("keystore"));
}

/// The DM's own Arti client. Created on first use, dropped on stop.
#[derive(Default)]
pub struct DmTor {
    client: tokio::sync::Mutex<Option<Arc<Client>>>,
}

impl DmTor {
    pub async fn client(&self) -> Check<Arc<Client>> {
        let mut slot = self.client.lock().await;
        if let Some(client) = slot.as_ref() {
            return Ok(client.clone());
        }
        // A key left behind by a crash must not be reused or linger.
        wipe_keystore();
        let dir = onion_dir();
        let mut builder = arti_client::config::TorClientConfigBuilder::from_directories(dir.join("state"), dir.join("cache"));
        builder.address_filter().allow_onion_addrs(true);
        let config = builder.build().map_err(|_| "tor_unavailable")?;
        let client = tokio::time::timeout(BOOTSTRAP_TIMEOUT, arti_client::TorClient::create_bootstrapped(config))
            .await
            .map_err(|_| "tor_unavailable")?
            .map_err(|_| "tor_unavailable")?;
        *slot = Some(client.clone());
        Ok(client)
    }

    /// Drops the client and removes the keystore. Callers drop the running service first.
    pub async fn shutdown(&self) {
        *self.client.lock().await = None;
        wipe_keystore();
    }

    /// Opens a stream to a peer's onion. Failure never turns into a clear connection.
    pub async fn connect(&self, onion: &str) -> Check<arti_client::DataStream> {
        let client = self.client().await?;
        tokio::time::timeout(CONNECT_TIMEOUT, client.connect((onion, DM_PORT))).await.map_err(|_| "peer_unreachable")?.map_err(|_| "peer_unreachable")
    }
}

/// A launched DM service. Dropping it (and aborting the task) stops the service.
pub struct Running {
    pub onion: String,
    service: Option<Arc<tor_hsservice::RunningOnionService>>,
    task: tokio::task::JoinHandle<()>,
}

impl Running {
    pub fn stop(mut self) {
        self.task.abort();
        self.service.take();
    }
}

pub async fn launch(tor: &DmTor, node: Arc<Node>) -> Check<Running> {
    let client = tor.client().await?;
    let seed = node.key.seed();
    let keypair = tor_llcrypto::pk::ed25519::Keypair::from_bytes(&seed);
    let expanded = tor_llcrypto::pk::ed25519::ExpandedKeypair::from(&keypair);
    let hsid = tor_hscrypto::pk::HsIdKeypair::from(expanded);
    let nickname = tor_hsservice::HsNickname::new("hubdm".to_owned()).map_err(|_| "tor_unavailable")?;
    let config = tor_hsservice::config::OnionServiceConfigBuilder::default().nickname(nickname).build().map_err(|_| "tor_unavailable")?;
    let (service, rend_requests) = client
        .launch_onion_service_with_hsid(config, hsid)
        .map_err(|_| "tor_unavailable")?
        .ok_or("tor_unavailable")?;
    let onion = node.key.onion();
    let limit = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_CONNECTIONS));
    let task = tokio::spawn(async move {
        let requests = tor_hsservice::handle_rend_requests(rend_requests);
        futures_util::pin_mut!(requests);
        while let Some(request) = requests.next().await {
            let Ok(permit) = limit.clone().try_acquire_owned() else {
                // Over the limit: drop the request, the sender retries later.
                continue;
            };
            let node = node.clone();
            tokio::spawn(async move {
                if let Ok(stream) = request.accept(tor_cell::relaycell::msg::Connected::new_empty()).await {
                    node.serve(stream).await;
                }
                drop(permit);
            });
        }
    });
    Ok(Running { onion, service: Some(service), task })
}

#[cfg(test)]
mod dm_net_tests {
    use super::*;
    use crate::dm_p2p_proto::{make_card, MAX_CARD_LIFETIME_MS};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Log {
        messages: Mutex<Vec<(String, String)>>,
        statuses: Mutex<Vec<(String, String)>>,
        calls: Mutex<Vec<(String, String)>>,
    }

    impl Events for Log {
        fn call(&self, peer_key: &str, payload: &str) {
            self.calls.lock().unwrap().push((peer_key.into(), payload.into()));
        }
        fn message(&self, peer_key: &str, id: &str) {
            self.messages.lock().unwrap().push((peer_key.into(), id.into()));
        }
        fn status(&self, id: &str, status: &str) {
            self.statuses.lock().unwrap().push((id.into(), status.into()));
        }
        fn key_changed(&self, _peer_key: &str) {}
    }

    fn node(seed: u8) -> (Arc<Node>, Arc<Log>) {
        let key = Arc::new(DmKey::from_seed(&[seed; 32]));
        let card = make_card(&key, None, proto::now_ms(), MAX_CARD_LIFETIME_MS);
        let log = Arc::new(Log::default());
        let store = Arc::new(Store::open_memory([seed; 32]).unwrap());
        (Arc::new(Node::new(store, key, log.clone(), card)), log)
    }

    fn queue(sender: &Node, receiver: &Node, body: &str) -> Outgoing {
        let id = proto::new_message_id();
        let ts = proto::now_ms();
        let receiver_card = receiver.card.lock().unwrap().clone();
        sender.store.upsert_pin(&receiver_card, None, None, None, "ok", ts).unwrap();
        sender.store.insert_message(&id, &receiver.key.public_b64(), true, ts, body, None, "pending", false).unwrap();
        sender.store.outbox_add(&id, ts).unwrap();
        Outgoing { id, peer_key: receiver.key.public_b64(), ts, body: body.into(), reply_to: None, attempts: 0 }
    }

    #[tokio::test]
    async fn dm_two_nodes_exchange_over_a_stream() {
        let (alice, alice_log) = node(1);
        let (bob, bob_log) = node(2);
        let item = queue(&alice, &bob, "こんにちは");
        let (a_side, b_side) = tokio::io::duplex(1 << 16);
        let server = {
            let bob = bob.clone();
            tokio::spawn(async move { bob.serve(b_side).await })
        };
        let acked = alice.deliver(a_side, &bob.key.public_b64(), std::slice::from_ref(&item)).await;
        assert_eq!(acked, vec![item.id.clone()]);
        server.await.unwrap();
        // Bob stored it as a request from an unknown sender, unread, and was told about it.
        let alice_key = alice.key.public_b64();
        assert_eq!(bob.store.get_pin(&alice_key).unwrap().unwrap().state, "request");
        assert_eq!(bob.store.thread(&alice_key, None, 10).unwrap()[0].body, "こんにちは");
        assert_eq!(bob_log.messages.lock().unwrap().len(), 1);
        // Alice's copy is sent and out of the outbox.
        assert_eq!(alice.store.thread(&bob.key.public_b64(), None, 10).unwrap()[0].status, "sent");
        assert_eq!(alice.store.pending_count().unwrap(), 0);
        assert_eq!(alice_log.statuses.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn dm_duplicate_delivery_is_acked_but_stored_once() {
        let (alice, _) = node(3);
        let (bob, bob_log) = node(4);
        let item = queue(&alice, &bob, "once");
        for _ in 0..2 {
            let (a_side, b_side) = tokio::io::duplex(1 << 16);
            let bob2 = bob.clone();
            let server = tokio::spawn(async move { bob2.serve(b_side).await });
            let acked = alice.deliver(a_side, &bob.key.public_b64(), std::slice::from_ref(&item)).await;
            assert_eq!(acked.len(), 1);
            server.await.unwrap();
        }
        assert_eq!(bob.store.thread(&alice.key.public_b64(), None, 10).unwrap().len(), 1);
        assert_eq!(bob_log.messages.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn dm_blocked_peer_gets_nothing() {
        let (alice, _) = node(5);
        let (bob, bob_log) = node(6);
        let alice_card = alice.card.lock().unwrap().clone();
        bob.store.upsert_pin(&alice_card, None, None, None, "blocked", 1).unwrap();
        let item = queue(&alice, &bob, "hello?");
        let (a_side, b_side) = tokio::io::duplex(1 << 16);
        let bob2 = bob.clone();
        let server = tokio::spawn(async move { bob2.serve(b_side).await });
        let acked = alice.deliver(a_side, &bob.key.public_b64(), std::slice::from_ref(&item)).await;
        assert!(acked.is_empty());
        server.await.unwrap();
        assert!(bob_log.messages.lock().unwrap().is_empty());
        assert_eq!(alice.store.pending_count().unwrap(), 1);
    }

    #[tokio::test]
    async fn dm_forged_message_is_rejected() {
        let (alice, _) = node(7);
        let (bob, bob_log) = node(8);
        let (mut a_side, b_side) = tokio::io::duplex(1 << 16);
        let bob2 = bob.clone();
        let server = tokio::spawn(async move { bob2.serve(b_side).await });
        let (mut reader, mut writer) = tokio::io::split(&mut a_side);
        proto::write_frame(&mut writer, &alice.hello()).await.unwrap();
        let _ = proto::read_frame(&mut reader).await.unwrap();
        // Signed by someone else.
        let mallory = DmKey::from_seed(&[99; 32]);
        let id = proto::new_message_id();
        let ts = proto::now_ms();
        let sealed = proto::seal_body(&mallory.public_b64(), &bob.key.public_b64(), &bob.key.enc_public_b64(), &id, ts, "evil").unwrap();
        let sig = proto::sign_message(&mallory, &id, ts, &sealed.epk, &sealed.nonce, &sealed.ct, None);
        proto::write_frame(&mut writer, &Frame::Msg { id, ts, ct: sealed.ct, nonce: sealed.nonce, epk: sealed.epk, reply_to: None, sig }).await.unwrap();
        assert_eq!(proto::read_frame(&mut reader).await.unwrap(), None);
        server.await.unwrap();
        assert!(bob_log.messages.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn dm_wrong_peer_behind_onion_is_not_delivered_to() {
        let (alice, _) = node(9);
        let (bob, _) = node(10);
        let item = queue(&alice, &bob, "x");
        let (a_side, b_side) = tokio::io::duplex(1 << 16);
        let bob2 = bob.clone();
        let server = tokio::spawn(async move { bob2.serve(b_side).await });
        // Alice believes she dials someone else.
        let acked = alice.deliver(a_side, &DmKey::from_seed(&[55; 32]).public_b64(), std::slice::from_ref(&item)).await;
        assert!(acked.is_empty());
        let _ = server.await;
        assert!(bob.store.thread(&alice.key.public_b64(), None, 10).unwrap().is_empty());
    }

    fn end_payload() -> String {
        serde_json::json!({ "k": "end", "c": proto::new_message_id(), "why": "hangup" }).to_string()
    }

    /// Alice sends `payloads` over a call link to Bob, whose pin for Alice is `state`.
    async fn call_between(state: &str, payloads: Vec<String>) -> (Arc<Log>, Check<()>) {
        let (alice, _) = node(21);
        let (bob, bob_log) = node(22);
        bob.store.upsert_pin(&alice.card.lock().unwrap().clone(), None, None, None, state, 1).unwrap();
        let (a_side, b_side) = tokio::io::duplex(1 << 16);
        let bob2 = bob.clone();
        let server = tokio::spawn(async move { bob2.serve(b_side).await });
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        for payload in payloads {
            tx.send(payload).unwrap();
        }
        drop(tx);
        let result = alice.call_link(a_side, &bob.key.public_b64(), rx).await;
        server.await.unwrap();
        (bob_log, result)
    }

    #[tokio::test]
    async fn dm_call_signalling_reaches_an_accepted_peer() {
        let (one, two) = (end_payload(), end_payload());
        let (log, result) = call_between("ok", vec![one.clone(), two.clone()]).await;
        assert_eq!(result, Ok(()));
        let calls = log.calls.lock().unwrap();
        assert_eq!(calls.iter().map(|(_, p)| p.clone()).collect::<Vec<_>>(), vec![one, two]);
        // the call is not a message: nothing was stored or announced as one
        assert!(log.messages.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn dm_call_from_a_request_or_unknown_peer_is_dropped_silently() {
        let (log, result) = call_between("request", vec![end_payload()]).await;
        // the sender cannot tell: its frame was written and nothing came back
        assert_eq!(result, Ok(()));
        assert!(log.calls.lock().unwrap().is_empty());
        // an unknown caller lands as a request first, so it is dropped the same way
        let (alice, _) = node(23);
        let (bob, bob_log) = node(24);
        let (a_side, b_side) = tokio::io::duplex(1 << 16);
        let bob2 = bob.clone();
        let server = tokio::spawn(async move { bob2.serve(b_side).await });
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tx.send(end_payload()).unwrap();
        drop(tx);
        assert_eq!(alice.call_link(a_side, &bob.key.public_b64(), rx).await, Ok(()));
        server.await.unwrap();
        assert!(bob_log.calls.lock().unwrap().is_empty());
        assert_eq!(bob.store.get_pin(&alice.key.public_b64()).unwrap().unwrap().state, "request");
    }

    #[tokio::test]
    async fn dm_call_from_a_blocked_peer_gets_nothing() {
        let (log, result) = call_between("blocked", vec![end_payload()]).await;
        assert!(result.is_err());
        assert!(log.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn dm_call_is_dropped_in_anonymous_mode() {
        crate::dm_call::TEST_ANONYMOUS.with(|flag| flag.set(true));
        let (log, _) = call_between("ok", vec![end_payload()]).await;
        crate::dm_call::TEST_ANONYMOUS.with(|flag| flag.set(false));
        assert!(log.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn dm_call_replayed_or_forged_or_malformed_frames_are_not_delivered() {
        let (alice, _) = node(25);
        let (bob, bob_log) = node(26);
        bob.store.upsert_pin(&alice.card.lock().unwrap().clone(), None, None, None, "ok", 1).unwrap();
        let (mut a_side, b_side) = tokio::io::duplex(1 << 16);
        let bob2 = bob.clone();
        let server = tokio::spawn(async move { bob2.serve(b_side).await });
        let (mut reader, mut writer) = tokio::io::split(&mut a_side);
        proto::write_frame(&mut writer, &alice.hello()).await.unwrap();
        let _ = proto::read_frame(&mut reader).await.unwrap();
        let frame_for = |signer: &DmKey, body: &str| {
            let id = proto::new_message_id();
            let ts = proto::now_ms();
            let sealed = proto::seal_call(&signer.public_b64(), &bob.key.public_b64(), &bob.key.enc_public_b64(), &id, ts, body).unwrap();
            let sig = proto::sign_call(signer, &id, ts, &sealed.epk, &sealed.nonce, &sealed.ct);
            Frame::Call { id, ts, ct: sealed.ct, nonce: sealed.nonce, epk: sealed.epk, sig }
        };
        // valid once, replayed once: delivered once
        let good = frame_for(&alice.key, &end_payload());
        proto::write_frame(&mut writer, &good).await.unwrap();
        proto::write_frame(&mut writer, &good).await.unwrap();
        // a body that is not a valid call payload is not delivered, the connection stays usable
        proto::write_frame(&mut writer, &frame_for(&alice.key, "{\"k\":\"offer\",\"c\":\"x\"}")).await.unwrap();
        proto::write_frame(&mut writer, &frame_for(&alice.key, &end_payload())).await.unwrap();
        // signed by someone else: the connection is closed
        let mallory = DmKey::from_seed(&[98; 32]);
        proto::write_frame(&mut writer, &frame_for(&mallory, &end_payload())).await.unwrap();
        assert_eq!(proto::read_frame(&mut reader).await.unwrap(), None);
        server.await.unwrap();
        assert_eq!(bob_log.calls.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn dm_read_marks_flow_back() {
        let (alice, _) = node(11);
        let (bob, _) = node(12);
        let item = queue(&alice, &bob, "read me");
        let (a_side, b_side) = tokio::io::duplex(1 << 16);
        let bob2 = bob.clone();
        let server = tokio::spawn(async move { bob2.serve(b_side).await });
        alice.deliver(a_side, &bob.key.public_b64(), std::slice::from_ref(&item)).await;
        server.await.unwrap();
        // Bob reads and tells Alice over a new connection.
        let ids = bob.store.mark_read(&alice.key.public_b64()).unwrap();
        assert_eq!(ids, vec![item.id.clone()]);
        let (b_side, a_side) = tokio::io::duplex(1 << 16);
        let alice2 = alice.clone();
        let server = tokio::spawn(async move { alice2.serve(a_side).await });
        bob.send_read(b_side, &alice.key.public_b64(), ids).await;
        // Alice's pin for Bob existed ("ok"), so the mark applies.
        server.await.unwrap();
        assert_eq!(alice.store.thread(&bob.key.public_b64(), None, 10).unwrap()[0].status, "read");
    }
}
