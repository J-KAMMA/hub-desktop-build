//! 匿名モードの段階「UI over Tor」（2026-12-05、docs/hub-p2p-anonymous/DESIGN.md §8）。
//!
//! 画面の要求（Hub の読み書き・Commerce・Account・Music・Video・Mail・AI・ウォレットの RPC・RealDEX）は、どれも
//! `reqwest::Client::builder()` から作る。匿名モードの間は、その組み立ての最後に `.anon(Dest::…)` で、端末の中だけの
//! CONNECT 中継（127.0.0.1、起動ごとの乱数の合言葉）を proxy に入れる。中継は宛先の種類ごとに Tor の分離の印を変えて
//! Arti の回線へ流す。
//!
//! 守ること：
//! - Tor が使えなければ中継は 503 を返し、要求は失敗する。普通の接続へは落ちない（proxy を外す道が無い。
//!   `no_proxy()` は `.anon()` より前にしか書けず、`.anon()` が最後に proxy を入れ直す）。
//! - 名前解決も Tor の出口で行う（CONNECT に名前のまま載る）。端末の DNS に jkamma の名前を問わない。
//! - 中継が受けるのは CONNECT の 443 だけ。IP の直書き・localhost・onion・平文の要求・ブラウザの印（Origin、Sec-Fetch-*）
//!   のある要求・合言葉の違う要求は断る。
//! - ループバック（localhost・127.0.0.1・[::1]・*.localhost：開発の Hub）は中継に通さない。端末の外へ出ないので IP は漏れない。
//! - 匿名モードがオフなら何も足さない（今までどおり）。
//! - ログは書かない。試験のための記録は経路と宛先の種類だけ（URL・ホスト名は持たない）。

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::tor_net::{self, BoxFut, Check, Dest, Route, Stream};

// ---------------------------------------------------------------------------
// 組み立て口
// ---------------------------------------------------------------------------

/// `reqwest::Client::builder()….anon(Dest::Hub).build()`。必ず `.build()` の直前に置く。
pub trait AnonRoute {
    fn anon(self, dest: Dest) -> Self;
}

impl AnonRoute for reqwest::ClientBuilder {
    fn anon(self, dest: Dest) -> Self {
        for_route(self, tor_net::current_route(), dest)
    }
}

/// 経路を呼び出し側が決めた版（経路ごとに使い回すクライアントを持つ口から）。
pub fn for_route(builder: reqwest::ClientBuilder, route: Route, dest: Dest) -> reqwest::ClientBuilder {
    match route {
        Route::Clear => route_builder(builder, Route::Clear, dest, None),
        Route::Tor => {
            let url = proxy().map(|p| p.url(dest)).ok();
            route_builder(builder, Route::Tor, dest, url)
        }
    }
}

/// 使えない proxy（中継を立てられなかったとき）。つなげないので要求は失敗する。
const DEAD_PROXY: &str = "http://127.0.0.1:0";

/// 経路を決めた組み立て。`Route::Tor` で proxy が無ければ、使えない proxy を入れて失敗させる（普通の接続へ落とさない）。
pub fn route_builder(builder: reqwest::ClientBuilder, route: Route, dest: Dest, proxy_url: Option<String>) -> reqwest::ClientBuilder {
    record(route, dest);
    match route {
        Route::Clear => builder,
        Route::Tor => {
            let target = proxy_url.unwrap_or_else(|| DEAD_PROXY.to_owned());
            let proxy = reqwest::Proxy::custom(move |url| if is_loopback(url) { None } else { Some(target.clone()) });
            // 環境変数の proxy を含め、ほかの proxy は外してから入れる。
            builder.no_proxy().proxy(proxy)
        }
    }
}

/// Tor 経由のクライアントの期限の下限。回線づくり・初回の起動中の要求が、普通の経路向けの 12 秒で無用に落ちないように。
/// 上限は各呼び出しが決める期限のまま（これより短い指定だけを引き上げる。無期限にはしない）。
pub const TOR_MIN_TIMEOUT: Duration = Duration::from_secs(45);

type SharedKey = (Dest, u64, bool);
type SharedMap = Mutex<std::collections::HashMap<SharedKey, reqwest::Client>>;

fn shared_clients() -> &'static SharedMap {
    static CLIENTS: OnceLock<SharedMap> = OnceLock::new();
    CLIENTS.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

/// 使い回すクライアント（匿名モード）。宛先の種類（＝Tor の分離の印）ごとに別のクライアントを持ち、種類をまたいで
/// 接続は共有しない。同じ種類の要求は keep-alive の接続（TLS 込み）を再利用するので、Tor の回線・ストリーム・TLS の
/// 立ち上げは最初の 1 回だけになる。普通の経路では今までどおり毎回組み立てる。
/// `timeout` は Tor では `TOR_MIN_TIMEOUT` まで引き上げる。proxy が無いときは使えない proxy のクライアントを返す（保存しない）。
pub fn shared_client(dest: Dest, timeout: Duration, redirect_none: bool) -> Result<reqwest::Client, reqwest::Error> {
    shared_client_via(tor_net::current_route(), dest, timeout, redirect_none)
}

/// `shared_client` の、経路を呼び出し側が決める版。`Route::Tor` を渡せば、匿名の印に関わらず必ず Tor（proxy が無ければ失敗）。
pub fn shared_client_via(route: Route, dest: Dest, timeout: Duration, redirect_none: bool) -> Result<reqwest::Client, reqwest::Error> {
    shared_from(shared_clients(), route, || proxy().map(|p| p.url(dest)).ok(), None, dest, timeout, redirect_none)
}

/// `shared_client` の本体。保管庫・proxy の引き方・追加の信頼する証明書（試験だけが渡す）を外から受ける。
pub(crate) fn shared_from(
    cache: &SharedMap,
    route: Route,
    proxy_url: impl FnOnce() -> Option<String>,
    extra_root: Option<reqwest::Certificate>,
    dest: Dest,
    timeout: Duration,
    redirect_none: bool,
) -> Result<reqwest::Client, reqwest::Error> {
    let mut builder = reqwest::Client::builder();
    if redirect_none {
        builder = builder.redirect(reqwest::redirect::Policy::none());
    }
    if let Some(root) = extra_root {
        builder = builder.add_root_certificate(root);
    }
    if route == Route::Clear {
        return for_route(builder.timeout(timeout), route, dest).build();
    }
    let timeout = timeout.max(TOR_MIN_TIMEOUT);
    let key: SharedKey = (dest, timeout.as_secs(), redirect_none);
    if let Ok(map) = cache.lock() {
        if let Some(client) = map.get(&key) {
            return Ok(client.clone());
        }
    }
    let proxy_url = proxy_url();
    let cacheable = proxy_url.is_some();
    let builder = builder.timeout(timeout).pool_idle_timeout(Duration::from_secs(60)).tcp_nodelay(true);
    let client = route_builder(builder, Route::Tor, dest, proxy_url).build()?;
    if cacheable {
        if let Ok(mut map) = cache.lock() {
            map.insert(key, client.clone());
        }
    }
    Ok(client)
}

/// 使い回しているクライアントを捨てる（匿名モードをオフにしたとき。残った接続を持ち越さない）。
pub fn reset_shared_clients() {
    if let Ok(mut map) = shared_clients().lock() {
        map.clear();
    }
}

/// 端末の外へ出ない宛先（開発の Hub）。中継に通さない。
pub fn is_loopback(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else { return false };
    let host = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => host == "localhost" || host.ends_with(".localhost"),
    }
}

// ---------------------------------------------------------------------------
// 試験のための記録（経路と宛先の種類だけ）
// ---------------------------------------------------------------------------

fn net_log() -> &'static Mutex<Vec<(Route, Dest)>> {
    static LOG: OnceLock<Mutex<Vec<(Route, Dest)>>> = OnceLock::new();
    LOG.get_or_init(|| Mutex::new(Vec::new()))
}

fn record(route: Route, dest: Dest) {
    if let Ok(mut log) = net_log().lock() {
        if log.len() >= 256 {
            log.remove(0);
        }
        log.push((route, dest));
    }
}

#[cfg(test)]
pub(crate) fn recorded() -> Vec<(Route, Dest)> {
    net_log().lock().map(|log| log.clone()).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// 端末の中だけの CONNECT 中継
// ---------------------------------------------------------------------------

/// 宛先へのトンネルを開く口。本物は Arti、試験では偽物。
pub trait Tunnel: Send + Sync {
    fn open<'a>(&'a self, host: &'a str, port: u16, dest: Dest) -> BoxFut<'a, Check<Stream>>;
}

struct ArtiTunnel;

impl Tunnel for ArtiTunnel {
    fn open<'a>(&'a self, host: &'a str, port: u16, dest: Dest) -> BoxFut<'a, Check<Stream>> {
        Box::pin(async move {
            let connector = tor_net::tor_connector().await?;
            match tokio::time::timeout(Duration::from_secs(60), connector.connect(host, port, dest)).await {
                Ok(Ok(stream)) => {
                    tor_net::manager().record_success();
                    Ok(stream)
                }
                Ok(Err(code)) => {
                    tor_net::manager().record_failure().await;
                    Err(code)
                }
                Err(_) => {
                    tor_net::manager().record_failure().await;
                    Err("anon_timeout")
                }
            }
        })
    }
}

pub struct ProxyHandle {
    addr: SocketAddr,
    secret: String,
}

impl ProxyHandle {
    /// 宛先の種類を利用者名に、起動ごとの合言葉を合言葉に入れた proxy の URL。
    pub fn url(&self, dest: Dest) -> String {
        format!("http://{}:{}@{}", dest.name(), self.secret, self.addr)
    }
}

fn random_secret() -> String {
    use rand::RngCore as _;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 中継を立てる。127.0.0.1 の空いている口だけ。
pub fn start(tunnel: Arc<dyn Tunnel>) -> std::io::Result<ProxyHandle> {
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    listener.set_nonblocking(true)?;
    let addr = listener.local_addr()?;
    let secret = random_secret();
    let accepted_secret = secret.clone();
    tauri::async_runtime::spawn(async move {
        let Ok(listener) = tokio::net::TcpListener::from_std(listener) else { return };
        loop {
            let Ok((socket, peer)) = listener.accept().await else { continue };
            if !peer.ip().is_loopback() {
                continue;
            }
            let tunnel = tunnel.clone();
            let secret = accepted_secret.clone();
            tokio::spawn(async move {
                let _ = serve(socket, tunnel, &secret).await;
            });
        }
    });
    Ok(ProxyHandle { addr, secret })
}

/// アプリの中継（初めて使うときに立てる）。
pub fn proxy() -> Check<&'static ProxyHandle> {
    static PROXY: OnceLock<Option<ProxyHandle>> = OnceLock::new();
    PROXY.get_or_init(|| start(Arc::new(ArtiTunnel)).ok()).as_ref().ok_or("anon_proxy")
}

const MAX_HEAD: usize = 8 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    Method,
    Browser,
    Auth,
    Target,
}

/// CONNECT の頭を読み、宛先・種類を返す。断る理由は試験で確かめる。
pub(crate) fn parse_head(head: &str, secret: &str) -> Result<(String, u16, Dest), Refusal> {
    use base64::Engine as _;
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(Refusal::Method);
    };
    if method != "CONNECT" || !version.starts_with("HTTP/1.") {
        return Err(Refusal::Method);
    }
    let mut auth = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        let name = name.trim().to_ascii_lowercase();
        if name == "origin" || name.starts_with("sec-fetch-") {
            return Err(Refusal::Browser);
        }
        if name == "proxy-authorization" {
            auth = Some(value.trim().to_owned());
        }
    }
    let auth = auth.ok_or(Refusal::Auth)?;
    let encoded = auth.strip_prefix("Basic ").ok_or(Refusal::Auth)?;
    let decoded = base64::engine::general_purpose::STANDARD.decode(encoded.trim()).map_err(|_| Refusal::Auth)?;
    let decoded = String::from_utf8(decoded).map_err(|_| Refusal::Auth)?;
    let (user, pass) = decoded.split_once(':').ok_or(Refusal::Auth)?;
    use subtle::ConstantTimeEq as _;
    if pass.len() != secret.len() || !bool::from(pass.as_bytes().ct_eq(secret.as_bytes())) {
        return Err(Refusal::Auth);
    }
    let dest = Dest::from_name(user).ok_or(Refusal::Auth)?;
    let (host, port) = target.rsplit_once(':').ok_or(Refusal::Target)?;
    let port: u16 = port.parse().map_err(|_| Refusal::Target)?;
    let host = host.to_ascii_lowercase();
    let name_ok = !host.is_empty()
        && host.len() <= 253
        && host.contains('.')
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        && !host.starts_with('.')
        && !host.ends_with('.')
        && host.parse::<std::net::IpAddr>().is_err()
        && !host.ends_with(".localhost")
        && !host.ends_with(".onion")
        && !host.rsplit('.').next().is_some_and(|tld| tld.bytes().all(|b| b.is_ascii_digit()));
    if port != 443 || !name_ok {
        return Err(Refusal::Target);
    }
    Ok((host, port, dest))
}

async fn serve(mut socket: tokio::net::TcpStream, tunnel: Arc<dyn Tunnel>, secret: &str) -> std::io::Result<()> {
    let mut head = Vec::with_capacity(1024);
    let read = tokio::time::timeout(Duration::from_secs(10), async {
        let mut buf = [0u8; 1024];
        loop {
            let n = socket.read(&mut buf).await?;
            if n == 0 {
                return Ok::<bool, std::io::Error>(false);
            }
            head.extend_from_slice(&buf[..n]);
            if head.windows(4).any(|w| w == b"\r\n\r\n") {
                return Ok(true);
            }
            if head.len() > MAX_HEAD {
                return Ok(false);
            }
        }
    })
    .await;
    let complete = matches!(read, Ok(Ok(true)));
    let end = head.windows(4).position(|w| w == b"\r\n\r\n");
    let parsed = match (complete, end) {
        (true, Some(end)) => std::str::from_utf8(&head[..end]).map_err(|_| Refusal::Method).and_then(|h| parse_head(h, secret)),
        _ => Err(Refusal::Method),
    };
    let (host, port, dest) = match parsed {
        Ok(target) => target,
        Err(refusal) => {
            let line = match refusal {
                Refusal::Method => "HTTP/1.1 405 Method Not Allowed",
                Refusal::Browser | Refusal::Target => "HTTP/1.1 403 Forbidden",
                Refusal::Auth => "HTTP/1.1 407 Proxy Authentication Required",
            };
            socket.write_all(format!("{line}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await?;
            return Ok(());
        }
    };
    let leftover = end.map(|e| head[e + 4..].to_vec()).unwrap_or_default();
    let mut upstream = match tunnel.open(&host, port, dest).await {
        Ok(stream) => stream,
        Err(_) => {
            socket.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await?;
            return Ok(());
        }
    };
    socket.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
    if !leftover.is_empty() {
        upstream.write_all(&leftover).await?;
    }
    let _ = tokio::io::copy_bidirectional(&mut socket, &mut upstream).await;
    Ok(())
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod reuse_tests;
