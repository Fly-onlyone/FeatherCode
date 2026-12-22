use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

/// A request exactly as it came over the connection.
#[derive(Clone, Debug, Default)]
pub(crate) struct Received {
    pub head: String,
    pub body: Vec<u8>,
    pub has_client_certificate: bool,
}

impl Received {
    pub fn path(&self) -> &str {
        self.head.split(' ').nth(1).unwrap_or_default()
    }

    pub fn method(&self) -> &str {
        self.head.split(' ').next().unwrap_or_default()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().skip(1).find_map(|line| {
            let (known, value) = line.split_once(": ")?;
            known.eq_ignore_ascii_case(name).then_some(value)
        })
    }

    pub fn text(&self) -> String {
        String::from_utf8(self.body.clone()).unwrap()
    }
}

pub(crate) enum Reply {
    /// Sent at once, then the connection is closed.
    Bytes(Vec<u8>),
    /// Each part after a pause.
    Slowly(Duration, Vec<Vec<u8>>),
    /// Waits for the client to give up.
    Silence,
}

impl From<String> for Reply {
    fn from(text: String) -> Self {
        Self::Bytes(text.into_bytes())
    }
}

type Handler = Arc<dyn Fn(&Received) -> Reply + Send + Sync>;

/// A server that records what it gets and answers with the bytes a test gives it.
pub(crate) struct Server {
    pub address: SocketAddr,
    scheme: &'static str,
    received: Arc<Mutex<Vec<Received>>>,
    given_up: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
struct Mode {
    tls: Option<TlsAcceptor>,
    /// Answers CONNECT itself and is the target behind it, too.
    is_proxy: bool,
}

impl Server {
    pub async fn start<R: Into<Reply>>(
        handler: impl Fn(&Received) -> R + Send + Sync + 'static,
    ) -> Self {
        let mode = Mode {
            tls: None,
            is_proxy: false,
        };
        Self::start_with(
            mode,
            Arc::new(move |received: &Received| handler(received).into()),
        )
        .await
    }

    pub async fn start_tls<R: Into<Reply>>(
        config: rustls::ServerConfig,
        handler: impl Fn(&Received) -> R + Send + Sync + 'static,
    ) -> Self {
        let mode = Mode {
            tls: Some(TlsAcceptor::from(Arc::new(config))),
            is_proxy: false,
        };
        Self::start_with(
            mode,
            Arc::new(move |received: &Received| handler(received).into()),
        )
        .await
    }

    pub async fn start_proxy<R: Into<Reply>>(
        config: rustls::ServerConfig,
        handler: impl Fn(&Received) -> R + Send + Sync + 'static,
    ) -> Self {
        let mode = Mode {
            tls: Some(TlsAcceptor::from(Arc::new(config))),
            is_proxy: true,
        };
        Self::start_with(
            mode,
            Arc::new(move |received: &Received| handler(received).into()),
        )
        .await
    }

    async fn start_with(mode: Mode, handler: Handler) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let received: Arc<Mutex<Vec<Received>>> = Arc::default();
        let given_up: Arc<AtomicUsize> = Arc::default();
        let scheme = if mode.tls.is_some() && !mode.is_proxy {
            "https"
        } else {
            "http"
        };
        let task = tokio::spawn({
            let received = received.clone();
            let given_up = given_up.clone();
            async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let connection = Connection {
                        handler: handler.clone(),
                        received: received.clone(),
                        given_up: given_up.clone(),
                    };
                    tokio::spawn(connection.serve(stream, mode.clone()));
                }
            }
        });
        Self {
            address,
            scheme,
            received,
            given_up,
            task,
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}://{}{path}", self.scheme, self.address)
    }

    pub fn received(&self) -> Vec<Received> {
        self.received.lock().clone()
    }

    pub fn paths(&self) -> Vec<String> {
        self.received
            .lock()
            .iter()
            .map(|received| received.path().to_string())
            .collect()
    }

    /// Waits until a client closed the connection of a [`Reply::Silence`].
    pub async fn wait_for_given_up(&self) {
        for _ in 0..500 {
            if self.given_up.load(Ordering::SeqCst) > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the connection is still open");
    }
}

struct Connection {
    handler: Handler,
    received: Arc<Mutex<Vec<Received>>>,
    given_up: Arc<AtomicUsize>,
}

impl Connection {
    async fn serve(self, mut stream: TcpStream, mode: Mode) {
        if mode.is_proxy {
            let request = read_request(&mut stream).await;
            let is_tunnel = request.method() == "CONNECT";
            self.received.lock().push(request);
            if !is_tunnel {
                return;
            }
            stream
                .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                .await
                .unwrap();
        }
        match mode.tls {
            Some(acceptor) => {
                // A client that refuses the certificate ends the connection here.
                let Ok(stream) = acceptor.accept(stream).await else {
                    return;
                };
                let has_client_certificate = stream.get_ref().1.peer_certificates().is_some();
                self.answer(stream, has_client_certificate).await;
            }
            None => self.answer(stream, false).await,
        }
    }

    async fn answer(
        self,
        mut stream: impl AsyncRead + AsyncWrite + Unpin,
        has_client_certificate: bool,
    ) {
        let mut request = read_request(&mut stream).await;
        if request.head.is_empty() {
            return;
        }
        request.has_client_certificate = has_client_certificate;
        let reply = (self.handler)(&request);
        self.received.lock().push(request);
        let (pause, parts) = match reply {
            Reply::Bytes(bytes) => (Duration::ZERO, vec![bytes]),
            Reply::Slowly(pause, parts) => (pause, parts),
            Reply::Silence => {
                let mut rest = [0; 1];
                let count = stream.read(&mut rest).await.unwrap_or(0);
                assert_eq!(count, 0);
                self.given_up.fetch_add(1, Ordering::SeqCst);
                return;
            }
        };
        for part in parts {
            tokio::time::sleep(pause).await;
            if stream.write_all(&part).await.is_err() || stream.flush().await.is_err() {
                self.given_up.fetch_add(1, Ordering::SeqCst);
                return;
            }
        }
        stream.shutdown().await.ok();
    }
}

async fn read_request(stream: &mut (impl AsyncRead + Unpin)) -> Received {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read_u8().await {
            Ok(byte) => head.push(byte),
            Err(_) => return Received::default(),
        }
    }
    let mut received = Received {
        head: String::from_utf8(head).unwrap(),
        ..Received::default()
    };
    if let Some(length) = received.header("content-length") {
        received.body = vec![0; length.parse().unwrap()];
        stream.read_exact(&mut received.body).await.unwrap();
    } else if received.header("transfer-encoding").is_some() {
        while !received.body.ends_with(b"0\r\n\r\n") {
            received.body.push(stream.read_u8().await.unwrap());
        }
    }
    received
}

pub(crate) fn reply(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

pub(crate) fn ok(body: &str) -> String {
    reply("200 OK", "", body)
}

/// The server of the tests with one of the certificates in `test_data`.
pub(crate) fn tls_config(
    certificate: &[u8],
    key: &[u8],
    asks_for_client: bool,
) -> rustls::ServerConfig {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap();
    let builder = if asks_for_client {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(CertificateDer::from(super::authority())).unwrap();
        let verifier =
            rustls::server::WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                .build()
                .unwrap();
        builder.with_client_cert_verifier(verifier)
    } else {
        builder.with_no_client_auth()
    };
    builder
        .with_single_cert(
            vec![CertificateDer::from_pem_slice(certificate).unwrap()],
            PrivateKeyDer::from_pem_slice(key).unwrap(),
        )
        .unwrap()
}

pub(crate) fn server_config() -> rustls::ServerConfig {
    tls_config(
        include_bytes!("../../test_data/server.pem"),
        include_bytes!("../../test_data/server.key"),
        false,
    )
}
