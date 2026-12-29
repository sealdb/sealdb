/// Server listen/accept + optional TLS (TiDB `pkg/server/server.go` SSL).
/// Completeness wave: connection limits, status HTTP, graceful drain.
use crate::conn::ClientConn;
use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sealdb_domain::Domain;
use sealdb_errno::{ERR_UNKNOWN_ERROR, Error, Result};
use sealdb_session::Session;
use std::fs;
use std::io::{Cursor, ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// MySQL `ER_CON_COUNT_ERROR`.
const ERR_TOO_MANY_CONNECTIONS: u16 = 1040;

/// Decrements the active-connection count when a client connection exits.
struct ConnGuard {
    active: Arc<AtomicUsize>,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

struct ConnTracker {
    active: Arc<AtomicUsize>,
    max: AtomicUsize,
}

impl ConnTracker {
    fn new() -> Self {
        Self {
            active: Arc::new(AtomicUsize::new(0)),
            max: AtomicUsize::new(0),
        }
    }

    /// Reserve a connection slot; `None` means the configured limit is hit.
    fn try_acquire(&self) -> Option<ConnGuard> {
        let max = self.max.load(Ordering::Relaxed);
        loop {
            let current = self.active.load(Ordering::Acquire);
            if max > 0 && current >= max {
                return None;
            }
            if self
                .active
                .compare_exchange_weak(current, current + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(ConnGuard {
                    active: Arc::clone(&self.active),
                });
            }
        }
    }

    fn active(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }
}

/// PEM cert + key paths used by `Server::with_ssl_config`.
#[derive(Clone, Debug)]
pub struct SslConfig {
    pub cert_path: String,
    pub key_path: String,
}

impl SslConfig {
    pub fn new(cert_path: impl Into<String>, key_path: impl Into<String>) -> Self {
        Self {
            cert_path: cert_path.into(),
            key_path: key_path.into(),
        }
    }

    pub fn load_server_config(&self) -> Result<Arc<ServerConfig>> {
        let cert_pem = fs::read(&self.cert_path).map_err(|e| {
            Error::new(
                ERR_UNKNOWN_ERROR,
                format!("read SSL cert {}: {e}", self.cert_path),
            )
        })?;
        let key_pem = fs::read(&self.key_path).map_err(|e| {
            Error::new(
                ERR_UNKNOWN_ERROR,
                format!("read SSL key {}: {e}", self.key_path),
            )
        })?;
        server_config_from_pem(&cert_pem, &key_pem)
    }
}

pub fn server_config_from_pem(cert_pem: &[u8], key_pem: &[u8]) -> Result<Arc<ServerConfig>> {
    let certs = load_certs(cert_pem)?;
    let key = load_key(key_pem)?;
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("tls config: {e}")))?;
    Ok(Arc::new(config))
}

fn load_certs(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>> {
    let mut reader = Cursor::new(pem);
    let certs: Vec<_> = rustls_pemfile::certs(&mut reader)
        .collect::<std::result::Result<_, _>>()
        .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("parse cert PEM: {e}")))?;
    if certs.is_empty() {
        return Err(Error::new(ERR_UNKNOWN_ERROR, "no certificates in PEM"));
    }
    Ok(certs)
}

fn load_key(pem: &[u8]) -> Result<PrivateKeyDer<'static>> {
    let mut reader = Cursor::new(pem);
    let key = rustls_pemfile::private_key(&mut reader)
        .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("parse key PEM: {e}")))?
        .ok_or_else(|| Error::new(ERR_UNKNOWN_ERROR, "no private key in PEM"))?;
    Ok(key)
}

/// True when cert and key files exist.
pub fn ssl_paths_exist(cfg: &SslConfig) -> bool {
    Path::new(&cfg.cert_path).is_file() && Path::new(&cfg.key_path).is_file()
}

pub struct Server {
    listener: TcpListener,
    domain: Arc<Domain>,
    next_id: AtomicU32,
    tls: Option<Arc<ServerConfig>>,
    tracker: ConnTracker,
    drain_timeout_ms: AtomicU64,
    /// Optional HTTP status listener (TiDB `--status`): serves `/status`.
    status_listener: Mutex<Option<TcpListener>>,
    status_addr: Option<SocketAddr>,
    started: Instant,
}

impl Server {
    pub fn bind(addr: impl ToSocketAddrs) -> Result<Self> {
        Self::bind_with_domain(addr, Arc::new(Domain::new()))
    }

    /// Listen with grant tables enabled (mysql.user auth during handshake).
    pub fn bind_with_grant_table(addr: impl ToSocketAddrs) -> Result<Self> {
        Self::bind_with_domain(addr, Arc::new(Domain::with_grant_table()))
    }

    pub fn bind_with_domain(addr: impl ToSocketAddrs, domain: Arc<Domain>) -> Result<Self> {
        let listener = TcpListener::bind(addr)
            .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("listen: {e}")))?;
        Ok(Self {
            listener,
            domain,
            next_id: AtomicU32::new(1),
            tls: None,
            tracker: ConnTracker::new(),
            drain_timeout_ms: AtomicU64::new(5_000),
            status_listener: Mutex::new(None),
            status_addr: None,
            started: Instant::now(),
        })
    }

    /// Maximum concurrent client connections (`0` = unlimited, default).
    pub fn with_max_connections(self, limit: usize) -> Self {
        self.tracker.max.store(limit, Ordering::Relaxed);
        self
    }

    /// How long `serve` waits for active connections to drain after a
    /// `SHUTDOWN` before returning. Defaults to 5 seconds.
    pub fn with_drain_timeout(self, timeout: Duration) -> Self {
        self.drain_timeout_ms.store(
            timeout.as_millis().min(u128::from(u64::MAX)) as u64,
            Ordering::Relaxed,
        );
        self
    }

    /// Number of active client connections.
    pub fn active_connections(&self) -> usize {
        self.tracker.active()
    }

    /// Bind an HTTP status listener serving `GET /status` with connection and
    /// shutdown counters (TiDB `status` HTTP server).
    pub fn with_status_addr(mut self, addr: impl ToSocketAddrs) -> Result<Self> {
        let listener = TcpListener::bind(addr)
            .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("status listen: {e}")))?;
        self.status_addr = listener.local_addr().ok();
        *self.status_listener.lock().expect("status listener lock") = Some(listener);
        Ok(self)
    }

    pub fn status_addr(&self) -> Option<SocketAddr> {
        self.status_addr
    }

    /// Enable MySQL `CLIENT_SSL` and TLS upgrade after SSLRequest.
    pub fn with_tls(mut self, tls: Arc<ServerConfig>) -> Self {
        self.tls = Some(tls);
        self
    }

    pub fn with_ssl_config(self, cfg: &SslConfig) -> Result<Self> {
        Ok(self.with_tls(cfg.load_server_config()?))
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.listener
            .local_addr()
            .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("local addr: {e}")))
    }

    pub fn tls_enabled(&self) -> bool {
        self.tls.is_some()
    }

    fn spawn_connection(&self, stream: TcpStream) {
        let Some(guard) = self.tracker.try_acquire() else {
            reject_too_many_connections(stream);
            return;
        };
        // Accepted fds inherit nonblocking on some platforms.
        let _ = stream.set_nonblocking(false);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let session = Session::with_domain(Arc::clone(&self.domain));
        let tls = self.tls.clone();
        let client_host = stream
            .peer_addr()
            .map(|addr| addr.ip().to_string())
            .unwrap_or_else(|_| "localhost".to_string());
        thread::spawn(move || {
            let _guard = guard;
            let conn = match tls {
                Some(tls) => ClientConn::with_tls(stream, id, session, tls),
                None => ClientConn::from_tcp_session(stream, id, session),
            };
            let mut conn = conn.with_client_host(client_host);
            let _ = conn.run();
        });
    }

    pub fn serve(&self) -> Result<()> {
        if let Some(listener) = self
            .status_listener
            .lock()
            .expect("status listener lock")
            .take()
        {
            let domain = Arc::clone(&self.domain);
            let active = Arc::clone(&self.tracker.active);
            let max = self.tracker.max.load(Ordering::Relaxed);
            let started = self.started;
            thread::spawn(move || serve_status(listener, domain, active, max, started));
        }
        // Non-blocking accept so SHUTDOWN can exit without a new connection.
        self.listener
            .set_nonblocking(true)
            .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("set nonblocking: {e}")))?;
        loop {
            if self.domain.is_shutdown_requested() {
                let _ = self.listener.set_nonblocking(false);
                self.drain_connections();
                return Ok(());
            }
            match self.listener.accept() {
                Ok((stream, _)) => self.spawn_connection(stream),
                Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                    thread::sleep(Duration::from_millis(50));
                }
                Err(e) => {
                    return Err(Error::new(ERR_UNKNOWN_ERROR, format!("accept: {e}")));
                }
            }
        }
    }

    /// Give active connections a bounded grace period to finish after the
    /// accept loop stops (TiDB graceful shutdown).
    fn drain_connections(&self) {
        let timeout = Duration::from_millis(self.drain_timeout_ms.load(Ordering::Relaxed));
        let deadline = Instant::now() + timeout;
        while self.tracker.active() > 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn accept_one(&self) -> Result<()> {
        let (stream, _) = self
            .listener
            .accept()
            .map_err(|e| Error::new(ERR_UNKNOWN_ERROR, format!("accept: {e}")))?;
        self.spawn_connection(stream);
        Ok(())
    }

    pub fn domain(&self) -> Arc<Domain> {
        Arc::clone(&self.domain)
    }
}

/// Send `ER_CON_COUNT_ERROR: Too many connections` (packet sequence 0) to a
/// client rejected by the connection limit.
fn reject_too_many_connections(mut stream: TcpStream) {
    let message = b"Too many connections";
    let mut payload = Vec::with_capacity(9 + message.len());
    payload.push(0xff);
    payload.extend_from_slice(&ERR_TOO_MANY_CONNECTIONS.to_le_bytes());
    payload.push(b'#');
    payload.extend_from_slice(b"08004");
    payload.extend_from_slice(message);
    let len = payload.len() as u32;
    let mut packet = Vec::with_capacity(4 + payload.len());
    packet.extend_from_slice(&[len as u8, (len >> 8) as u8, (len >> 16) as u8, 0]);
    packet.extend_from_slice(&payload);
    let _ = stream.write_all(&packet);
    let _ = stream.flush();
}

/// Minimal HTTP status endpoint (`GET /status`) reporting connection counts,
/// shutdown state and uptime as JSON.
fn serve_status(
    listener: TcpListener,
    domain: Arc<Domain>,
    active: Arc<AtomicUsize>,
    max: usize,
    started: Instant,
) {
    let _ = listener.set_nonblocking(true);
    loop {
        if domain.is_shutdown_requested() {
            return;
        }
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                let mut req = [0u8; 1024];
                let _ = stream.read(&mut req);
                let body = format!(
                    r#"{{"connections":{},"max_connections":{},"shutdown_requested":{},"uptime_seconds":{}}}"#,
                    active.load(Ordering::Acquire),
                    max,
                    domain.is_shutdown_requested(),
                    started.elapsed().as_secs()
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    }
}
