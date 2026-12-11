//! 匿名モード（docs/hub-p2p-anonymous/DESIGN.md 段階1：Tor 経由の読み取り、受け取りだけ）。
//!
//! 守ること：
//! - 匿名モードがオンの間、P2P に関わる HTTP と WebSocket は全部 Tor（組み込みの Arti）を通る。Tor が使えないときは
//!   普通の接続へ落とさず止まる（`Route::Tor` の要求は `Wire` が失敗を返すだけで、`Route::Clear` へ振り替える道が無い）。
//! - Arti は client だけ。中継・出口・ブリッジにならない（onion サービス側の機能は組み込まない）。
//! - 匿名モードがオフ、または受け取り・配布・投稿がすべてオフなら Arti を作らない（`Manager::apply(false)`）。
//! - 分離の印（IsolationToken）は宛先の種類ごと（Hub / Music / Tracker / Account）に分け、アプリの起動ごとに作り直す。
//! - onion アドレス・pass・IP はログに出さない。この層は何もログに書かない。

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use serde::Serialize;
use tokio::io::{AsyncRead, AsyncWrite};

pub type Check<T> = Result<T, &'static str>;
pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

// ---------------------------------------------------------------------------
// 経路と要求
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Route {
    Clear,
    Tor,
}

/// 宛先の種類。Tor の回線を共有してよい範囲（分離の単位）。段階「UI over Tor」（2026-12-05）で jkamma の各サービスと
/// 第三者の RPC・RealDEX を足した。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dest {
    Hub,
    Music,
    Tracker,
    Account,
    Commerce,
    Video,
    Mail,
    Ai,
    /// ウォレットの RPC（第三者。IP とアドレスが結び付くので Tor を通す）。
    Rpc,
    /// RealDEX の公開 RPC と経路 API（第三者）。
    Dex,
}

impl Dest {
    pub const ALL: [Dest; 10] = [Dest::Hub, Dest::Music, Dest::Tracker, Dest::Account, Dest::Commerce, Dest::Video, Dest::Mail, Dest::Ai, Dest::Rpc, Dest::Dex];

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|d| *d == self).unwrap_or(0)
    }

    pub fn name(self) -> &'static str {
        match self {
            Dest::Hub => "hub",
            Dest::Music => "music",
            Dest::Tracker => "tracker",
            Dest::Account => "account",
            Dest::Commerce => "commerce",
            Dest::Video => "video",
            Dest::Mail => "mail",
            Dest::Ai => "ai",
            Dest::Rpc => "rpc",
            Dest::Dex => "dex",
        }
    }

    pub fn from_name(name: &str) -> Option<Dest> {
        Self::ALL.into_iter().find(|d| d.name() == name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

pub struct WireRequest {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub timeout: Duration,
    pub max_reply: usize,
    pub dest: Dest,
}

pub struct WireReply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl WireReply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// 1 本の経路で要求を送る口。
pub trait Wire: Send + Sync {
    fn exchange<'a>(&'a self, req: WireRequest) -> BoxFut<'a, Check<WireReply>>;
}

/// 経路を選んで送る口。呼び出し側は経路を自分で決めて渡し、ここは渡された経路だけを使う。
pub trait Sender: Send + Sync {
    fn send<'a>(&'a self, route: Route, req: WireRequest) -> BoxFut<'a, Check<WireReply>>;
}

pub struct Router {
    clear: Arc<dyn Wire>,
    tor: Arc<dyn Wire>,
}

impl Router {
    pub fn new(clear: Arc<dyn Wire>, tor: Arc<dyn Wire>) -> Self {
        Self { clear, tor }
    }
}

impl Sender for Router {
    fn send<'a>(&'a self, route: Route, req: WireRequest) -> BoxFut<'a, Check<WireReply>> {
        match route {
            Route::Clear => self.clear.exchange(req),
            // Tor の失敗はそのまま返す。ここから Clear を呼ぶ道は無い。
            Route::Tor => self.tor.exchange(req),
        }
    }
}

// ---------------------------------------------------------------------------
// 普通の経路（reqwest）
// ---------------------------------------------------------------------------

pub struct ReqwestWire;

fn clear_client() -> Check<&'static reqwest::Client> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT.get_or_init(|| reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().ok()).as_ref().ok_or("client")
}

impl Wire for ReqwestWire {
    fn exchange<'a>(&'a self, req: WireRequest) -> BoxFut<'a, Check<WireReply>> {
        Box::pin(async move {
            let client = clear_client()?;
            let mut builder = match req.method {
                Method::Get => client.get(&req.url),
                Method::Post => client.post(&req.url).body(req.body),
            }
            .timeout(req.timeout);
            for (name, value) in &req.headers {
                builder = builder.header(name.as_str(), value.as_str());
            }
            let response = builder.send().await.map_err(|_| "network")?;
            if response.content_length().unwrap_or(0) > req.max_reply as u64 {
                return Err("reply_too_large");
            }
            let status = response.status().as_u16();
            let headers = response.headers().iter().filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned()))).collect();
            let body = response.bytes().await.map_err(|_| "network")?;
            if body.len() > req.max_reply {
                return Err("reply_too_large");
            }
            Ok(WireReply { status, headers, body: body.to_vec() })
        })
    }
}

// ---------------------------------------------------------------------------
// 状態
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AnonState {
    Off,
    Connecting,
    Anonymous,
    Stopped,
}

impl AnonState {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Connecting,
            2 => Self::Anonymous,
            3 => Self::Stopped,
            _ => Self::Off,
        }
    }
}

#[derive(Clone, Serialize)]
pub struct AnonStatus {
    pub state: AnonState,
    /// 設定が匿名モードを求めているか。状態がまだ「オフ」でも、窓はこれで YouTube を読み込まない。
    pub requested: bool,
}

fn emit_state(state: AnonState) {
    use tauri::Emitter as _;
    if let Some(app) = crate::hub_window::app_handle() {
        let _ = app.emit_to("main", "anon_status", AnonStatus { state, requested: anonymous_requested() });
    }
}

#[tauri::command]
pub async fn anon_status() -> AnonStatus {
    AnonStatus { state: manager().state(), requested: anonymous_requested() }
}

// ---------------------------------------------------------------------------
// Tor の起動と管理（Launcher が Arti を作る。試験では偽物に替える）
// ---------------------------------------------------------------------------

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
pub type Stream = Box<dyn Io>;

pub trait Connect: Send + Sync {
    fn connect<'a>(&'a self, host: &'a str, port: u16, dest: Dest) -> BoxFut<'a, Check<Stream>>;
}

pub trait Launcher: Send + Sync {
    fn launch(&self) -> BoxFut<'_, Check<Arc<dyn Connect>>>;
}

const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(120);
/// 失敗（停止）から次の作り直しまでの待ち。
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// 続けて失敗したら止める回数。
const FAILURES_TO_STOP: usize = 6;

struct Slot {
    connector: Option<Arc<dyn Connect>>,
    stopped_at: Option<Instant>,
}

pub struct Manager {
    launcher: Arc<dyn Launcher>,
    state: AtomicU8,
    wanted: AtomicBool,
    launches: AtomicUsize,
    failures: AtomicUsize,
    slot: tokio::sync::Mutex<Slot>,
}

impl Manager {
    pub fn new(launcher: Arc<dyn Launcher>) -> Arc<Self> {
        Arc::new(Self {
            launcher,
            state: AtomicU8::new(0),
            wanted: AtomicBool::new(false),
            launches: AtomicUsize::new(0),
            failures: AtomicUsize::new(0),
            slot: tokio::sync::Mutex::new(Slot { connector: None, stopped_at: None }),
        })
    }

    pub fn state(&self) -> AnonState {
        AnonState::from_u8(self.state.load(Ordering::SeqCst))
    }

    /// Arti（Launcher）を作った回数。両方オフの間に増えないことを試験で確かめる。
    pub fn launches(&self) -> usize {
        self.launches.load(Ordering::SeqCst)
    }

    fn set_state(&self, next: AnonState) {
        if self.state.swap(next as u8, Ordering::SeqCst) != next as u8 {
            emit_state(next);
        }
    }

    /// 匿名モードが必要か（匿名がオンで、受け取り・配布・投稿のどれかがオン）。偽なら Arti を落とし、作らない。
    /// 真なら起動を背景で始め、状態を「接続中」にする。
    pub async fn apply(self: &Arc<Self>, wanted: bool) {
        self.wanted.store(wanted, Ordering::SeqCst);
        if !wanted {
            let mut slot = self.slot.lock().await;
            slot.connector = None;
            slot.stopped_at = None;
            self.failures.store(0, Ordering::SeqCst);
            crate::anon_http::reset_shared_clients();
            self.set_state(AnonState::Off);
            return;
        }
        if self.state() == AnonState::Off {
            self.set_state(AnonState::Connecting);
        }
        let this = self.clone();
        tokio::spawn(async move {
            let _ = this.connector().await;
        });
    }

    /// 同期の入口から呼ぶ版（ランタイムがあるときだけ動く）。
    pub fn apply_in_background(self: &Arc<Self>, wanted: bool) {
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let this = self.clone();
            handle.spawn(async move { this.apply(wanted).await });
        }
    }

    /// 使える Tor の口。要らないときは作らず、作れなければ止まる（普通の接続に落とさない）。
    pub async fn connector(&self) -> Check<Arc<dyn Connect>> {
        if !self.wanted.load(Ordering::SeqCst) {
            return Err("anon_off");
        }
        let mut slot = self.slot.lock().await;
        if let Some(connector) = &slot.connector {
            return Ok(connector.clone());
        }
        if slot.stopped_at.is_some_and(|at| at.elapsed() < RETRY_AFTER) {
            return Err("anon_unavailable");
        }
        if !self.wanted.load(Ordering::SeqCst) {
            return Err("anon_off");
        }
        self.set_state(AnonState::Connecting);
        self.launches.fetch_add(1, Ordering::SeqCst);
        let launch = tokio::time::timeout(BOOTSTRAP_TIMEOUT, self.launcher.launch());
        tokio::pin!(launch);
        let outcome = loop {
            tokio::select! {
                result = &mut launch => break result,
                _ = tokio::time::sleep(Duration::from_millis(200)) => {
                    if !self.wanted.load(Ordering::SeqCst) {
                        return Err("anon_off");
                    }
                }
            }
        };
        match outcome {
            Ok(Ok(connector)) if self.wanted.load(Ordering::SeqCst) => {
                slot.connector = Some(connector.clone());
                slot.stopped_at = None;
                self.failures.store(0, Ordering::SeqCst);
                self.set_state(AnonState::Anonymous);
                Ok(connector)
            }
            Ok(Ok(_)) => Err("anon_off"),
            _ => {
                slot.stopped_at = Some(Instant::now());
                self.set_state(AnonState::Stopped);
                Err("anon_unavailable")
            }
        }
    }

    pub(crate) fn record_success(&self) {
        self.failures.store(0, Ordering::SeqCst);
        if self.wanted.load(Ordering::SeqCst) && self.state() == AnonState::Stopped {
            self.set_state(AnonState::Anonymous);
        }
    }

    pub(crate) async fn record_failure(&self) {
        if self.failures.fetch_add(1, Ordering::SeqCst) + 1 >= FAILURES_TO_STOP {
            let mut slot = self.slot.lock().await;
            slot.connector = None;
            slot.stopped_at = Some(Instant::now());
            self.failures.store(0, Ordering::SeqCst);
            if self.wanted.load(Ordering::SeqCst) {
                self.set_state(AnonState::Stopped);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Arti（本物）
// ---------------------------------------------------------------------------

/// `%LOCALAPPDATA%\jkamma-hub\tor\`。ガードの記録と取得済みの網の情報だけをここに置く。onion サービスの鍵は無い（client のみ）。
pub fn tor_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share"))).unwrap_or_else(std::env::temp_dir);
    base.join("jkamma-hub").join("tor")
}

/// 宛先の種類ごとの分離の印。アプリの起動ごとに 1 回だけ作る（保存しない）。
fn token_of(dest: Dest) -> arti_client::IsolationToken {
    static TOKENS: OnceLock<[arti_client::IsolationToken; Dest::ALL.len()]> = OnceLock::new();
    let tokens = TOKENS.get_or_init(|| std::array::from_fn(|_| arti_client::IsolationToken::new()));
    tokens[dest.index()]
}

struct ArtiConnector {
    client: Arc<arti_client::TorClient<tor_rtcompat::PreferredRuntime>>,
}

impl Connect for ArtiConnector {
    fn connect<'a>(&'a self, host: &'a str, port: u16, dest: Dest) -> BoxFut<'a, Check<Stream>> {
        Box::pin(async move {
            let mut prefs = arti_client::StreamPrefs::new();
            prefs.set_isolation(token_of(dest));
            let stream = self.client.connect_with_prefs((host, port), &prefs).await.map_err(|_| "anon_connect")?;
            Ok(Box::new(stream) as Stream)
        })
    }
}

pub struct ArtiLauncher;

impl Launcher for ArtiLauncher {
    fn launch(&self) -> BoxFut<'_, Check<Arc<dyn Connect>>> {
        Box::pin(async move {
            let dir = tor_dir();
            let mut builder = arti_client::TorClientConfig::builder();
            builder
                .storage()
                .cache_dir(arti_client::config::CfgPath::new(dir.join("cache").to_string_lossy().into_owned()))
                .state_dir(arti_client::config::CfgPath::new(dir.join("state").to_string_lossy().into_owned()));
            let config = builder.build().map_err(|_| "anon_config")?;
            let client = arti_client::TorClient::create_bootstrapped(config).await.map_err(|_| "anon_bootstrap")?;
            Ok(Arc::new(ArtiConnector { client }) as Arc<dyn Connect>)
        })
    }
}

pub fn manager() -> &'static Arc<Manager> {
    static MANAGER: OnceLock<Arc<Manager>> = OnceLock::new();
    MANAGER.get_or_init(|| Manager::new(Arc::new(ArtiLauncher)))
}

impl Manager {
    /// 印が匿名を求めているのに、まだ求められていない（設定を読む前の起動直後など）なら求める。
    async fn want_if_requested(self: &Arc<Self>) {
        if anonymous_requested() && !self.wanted.load(Ordering::SeqCst) {
            self.apply(true).await;
        }
    }
}

/// 画面の要求（Hub・Commerce・Account・Video・RPC など）が使う Tor の口。印が匿名を求めていれば、設定の読み込みを
/// 待たずに Arti を求める。印が無ければ `anon_off`。普通の接続は返さない。
pub async fn tor_connector() -> Check<Arc<dyn Connect>> {
    manager().want_if_requested().await;
    manager().connector().await
}

// ---------------------------------------------------------------------------
// Tor の経路（HTTPS だけ）
// ---------------------------------------------------------------------------

fn tls_config() -> Arc<tokio_rustls::rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<tokio_rustls::rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let mut roots = tokio_rustls::rustls::RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
            let mut config = tokio_rustls::rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("rustls protocol versions")
                .with_root_certificates(roots)
                .with_no_client_auth();
            config.alpn_protocols = vec![b"http/1.1".to_vec()];
            Arc::new(config)
        })
        .clone()
}

async fn tls_over(host: &str, stream: Stream) -> Check<tokio_rustls::client::TlsStream<Stream>> {
    let name = tokio_rustls::rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(|_| "anon_tls")?;
    tokio_rustls::TlsConnector::from(tls_config()).connect(name, stream).await.map_err(|_| "anon_tls")
}

/// Tor は https だけ。`(host, port, path と query, Host ヘッダ)` を返す。
fn split_https(url: &str) -> Check<(String, u16, String, String)> {
    let parsed = reqwest::Url::parse(url).map_err(|_| "anon_url")?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("anon_scheme");
    }
    let host = parsed.host_str().ok_or("anon_url")?.to_owned();
    let port = parsed.port().unwrap_or(443);
    let mut path = parsed.path().to_owned();
    if let Some(query) = parsed.query() {
        path.push('?');
        path.push_str(query);
    }
    let host_header = if port == 443 { host.clone() } else { format!("{host}:{port}") };
    Ok((host, port, path, host_header))
}

async fn http1<S>(io: S, host_header: &str, path: &str, req: &WireRequest) -> Check<WireReply>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = hyper::client::conn::http1::handshake::<_, Full<Bytes>>(TokioIo::new(io)).await.map_err(|_| "anon_http")?;
    let driver = tokio::spawn(async move {
        let _ = connection.await;
    });
    let mut builder = hyper::Request::builder()
        .method(match req.method {
            Method::Get => "GET",
            Method::Post => "POST",
        })
        .uri(path)
        .header("host", host_header)
        .header("user-agent", "hub-desktop")
        .header("connection", "close");
    for (name, value) in &req.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    let request = builder.body(Full::new(Bytes::from(req.body.clone()))).map_err(|_| "anon_http")?;
    let result = async {
        let response = sender.send_request(request).await.map_err(|_| "anon_http")?;
        let status = response.status().as_u16();
        let headers: Vec<(String, String)> = response.headers().iter().filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned()))).collect();
        if headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.parse::<u64>().ok()).unwrap_or(0) > req.max_reply as u64 {
            return Err("reply_too_large");
        }
        let mut body = response.into_body();
        let mut out: Vec<u8> = Vec::new();
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|_| "anon_http")?;
            if let Some(data) = frame.data_ref() {
                out.extend_from_slice(data);
                if out.len() > req.max_reply {
                    return Err("reply_too_large");
                }
            }
        }
        Ok(WireReply { status, headers, body: out })
    }
    .await;
    driver.abort();
    result
}

pub struct TorWire {
    manager: Arc<Manager>,
}

impl TorWire {
    pub fn new(manager: Arc<Manager>) -> Self {
        Self { manager }
    }
}

/// Tor は遅いので、普通の経路の期限より短くならないようにする。
const MIN_TOR_TIMEOUT: Duration = Duration::from_secs(60);

impl Wire for TorWire {
    fn exchange<'a>(&'a self, req: WireRequest) -> BoxFut<'a, Check<WireReply>> {
        Box::pin(async move {
            let (host, port, path, host_header) = split_https(&req.url)?;
            self.manager.want_if_requested().await;
            let connector = self.manager.connector().await?;
            let limit = req.timeout.max(MIN_TOR_TIMEOUT);
            let work = async {
                let stream = connector.connect(&host, port, req.dest).await?;
                let tls = tls_over(&host, stream).await?;
                http1(tls, &host_header, &path, &req).await
            };
            match tokio::time::timeout(limit, work).await {
                Ok(Ok(reply)) => {
                    self.manager.record_success();
                    Ok(reply)
                }
                Ok(Err(code)) => {
                    if matches!(code, "anon_connect" | "anon_tls" | "anon_http") {
                        self.manager.record_failure().await;
                    }
                    Err(code)
                }
                Err(_) => {
                    self.manager.record_failure().await;
                    Err("anon_timeout")
                }
            }
        })
    }
}

pub fn router() -> &'static Router {
    static ROUTER: OnceLock<Router> = OnceLock::new();
    ROUTER.get_or_init(|| Router::new(Arc::new(ReqwestWire), Arc::new(TorWire::new(manager().clone()))))
}

/// アプリで使う送り口。
pub fn sender() -> &'static dyn Sender {
    router()
}

// ---------------------------------------------------------------------------
// WebSocket（Tracker の受信箱）
// ---------------------------------------------------------------------------

pub type WsStream = Pin<Box<dyn futures_util::Stream<Item = Result<tokio_tungstenite::tungstenite::Message, tokio_tungstenite::tungstenite::Error>> + Send>>;

/// `wss://` / `ws://` へつなぐ。Tor のときは Arti の回線の上で `wss` だけ。失敗しても普通の経路には落ちない。
pub async fn ws_connect(route: Route, url: &str, headers: &[(&'static str, String)], dest: Dest) -> Check<WsStream> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut request = url.into_client_request().map_err(|_| "ws_request")?;
    for (name, value) in headers {
        request.headers_mut().insert(*name, value.parse().map_err(|_| "ws_request")?);
    }
    match route {
        Route::Clear => {
            let (stream, _) = tokio::time::timeout(Duration::from_secs(10), tokio_tungstenite::connect_async(request)).await.map_err(|_| "ws_connect")?.map_err(|_| "ws_connect")?;
            Ok(Box::pin(stream))
        }
        Route::Tor => {
            let (host, port, _, _) = split_https(&url.replacen("wss://", "https://", 1))?;
            let connector = tor_connector().await?;
            let work = async {
                let stream = connector.connect(&host, port, dest).await?;
                let tls = tls_over(&host, stream).await?;
                tokio_tungstenite::client_async(request, tls).await.map_err(|_| "ws_connect")
            };
            match tokio::time::timeout(MIN_TOR_TIMEOUT, work).await {
                Ok(Ok((stream, _))) => Ok(Box::pin(stream)),
                Ok(Err(code)) => Err(code),
                Err(_) => Err("anon_timeout"),
            }
        }
    }
}

/// Hub の生の更新（realtime）用：Tor の上の `wss` の WebSocket（送ることもできる）。失敗しても普通の経路には落ちない。
pub type TorWebSocket = tokio_tungstenite::WebSocketStream<tokio_rustls::client::TlsStream<Stream>>;

pub async fn ws_connect_tor(url: &str, dest: Dest, config: tokio_tungstenite::tungstenite::protocol::WebSocketConfig) -> Check<TorWebSocket> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    if !url.starts_with("wss://") {
        return Err("anon_scheme");
    }
    let request = url.into_client_request().map_err(|_| "ws_request")?;
    let (host, port, _, _) = split_https(&url.replacen("wss://", "https://", 1))?;
    let connector = tor_connector().await?;
    let work = async {
        let stream = connector.connect(&host, port, dest).await?;
        let tls = tls_over(&host, stream).await?;
        tokio_tungstenite::client_async_with_config(request, tls, Some(config)).await.map_err(|_| "ws_connect")
    };
    match tokio::time::timeout(MIN_TOR_TIMEOUT, work).await {
        Ok(Ok((stream, _))) => Ok(stream),
        Ok(Err(code)) => Err(code),
        Err(_) => Err("anon_timeout"),
    }
}

// ---------------------------------------------------------------------------
// 「匿名モードを頼んでいる」印（起動直後・設定を読む前でも普通の経路に落ちないため）
// ---------------------------------------------------------------------------

const FLAG_FILE: &str = "anonymous";

fn read_flag(dir: &Path) -> bool {
    dir.join(FLAG_FILE).is_file()
}

fn write_flag(dir: &Path, on: bool) -> Check<()> {
    let path = dir.join(FLAG_FILE);
    if on {
        std::fs::create_dir_all(dir).map_err(|_| "anon_flag")?;
        std::fs::write(&path, b"1").map_err(|_| "anon_flag")
    } else {
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err("anon_flag"),
        }
    }
}

fn requested_cell() -> &'static AtomicBool {
    static CELL: OnceLock<AtomicBool> = OnceLock::new();
    CELL.get_or_init(|| AtomicBool::new(read_flag(&tor_dir())))
}

/// 設定が匿名モードを求めているか。設定ファイルより先に、起動時から読める（読めなければ偽にはならず、印の有無で決まる）。
pub fn anonymous_requested() -> bool {
    requested_cell().load(Ordering::SeqCst)
}

/// 設定の保存の道だけが呼ぶ。印を書けなければ失敗にする（印が古いまま普通の経路を使わないため）。
pub fn set_anonymous_requested(on: bool) -> Check<()> {
    let cell = requested_cell();
    if on {
        write_flag(&tor_dir(), true)?;
        cell.store(true, Ordering::SeqCst);
    } else {
        cell.store(false, Ordering::SeqCst);
        write_flag(&tor_dir(), false)?;
    }
    Ok(())
}

/// Hub・Music・Account などへの要求が使う経路（段階「UI over Tor」から、P2P に限らず画面の要求も同じ）。
pub fn current_route() -> Route {
    if anonymous_requested() {
        Route::Tor
    } else {
        Route::Clear
    }
}

/// 設定が変わった・起動したとき：Arti を作ってよいのは、匿名がオンのときだけ（段階「UI over Tor」から、P2P が
/// すべてオフでも画面の要求が Tor を通るので、匿名がオンなら作る）。
pub fn apply_in_background(settings: &crate::media_cache::MediaP2pSettings) {
    manager().apply_in_background(settings.route() == Route::Tor);
}

/// 同じ判断の async 版（設定の保存の後に待ってよい口から）。
pub async fn apply(settings: &crate::media_cache::MediaP2pSettings) {
    manager().apply(settings.route() == Route::Tor).await;
}

#[cfg(test)]
mod tests;
