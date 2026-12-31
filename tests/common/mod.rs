//! What the tests share: a client for both transports, a gateway as a real
//! process, UDP servers and a bad network. Everything binds loopback addresses.
#![allow(dead_code)]

pub mod raw;

use browser_transport::frame::{Frame, Limits};
use browser_transport::{Certificate, Listener, Rules, Transport};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use wtransport::Identity;
use wtransport::tls::Sha256Digest;

pub const BOTH: [Transport; 2] = [Transport::WebTransport, Transport::WebSocket];
pub const PAGE: &str = "https://play.example.com";

/// How long a test waits before it fails. Not a proof of anything.
pub const PATIENCE: Duration = Duration::from_secs(60);

pub async fn soon<T>(what: &str, work: impl Future<Output = T>) -> T {
    match tokio::time::timeout(PATIENCE, work).await {
        Ok(result) => result,
        Err(_) => panic!("never happened: {what}"),
    }
}

/// Asks again and again until the answer is yes.
pub async fn until(what: &str, mut ask: impl FnMut() -> bool) {
    soon(what, async {
        while !ask() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

/// A folder that is removed again.
pub struct Folder(pub PathBuf);

impl Folder {
    pub fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Relaxed);
        let name = format!("browser-transport-test-{}-{number}", std::process::id());
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A certificate for the tests, as PEM, and what trusts it.
#[derive(Clone)]
pub struct Trust {
    pub chain: String,
    pub key: String,
    pub hash: Sha256Digest,
    der: Vec<u8>,
}

impl Trust {
    pub fn new() -> Self {
        let identity = Identity::self_signed_builder()
            .subject_alt_names(["localhost", "127.0.0.1"])
            .from_now_utc()
            .validity_days(13)
            .build()
            .unwrap();
        let leaf = &identity.certificate_chain().as_slice()[0];
        Self {
            chain: leaf.to_pem(),
            key: identity.private_key().to_secret_pem(),
            hash: leaf.hash(),
            der: leaf.der().to_vec(),
        }
    }

    /// Trusts a certificate that somebody else made, without its key.
    pub fn of(chain: &str) -> Self {
        use rustls::pki_types::{CertificateDer, pem::PemObject};
        let der = CertificateDer::from_pem_slice(chain.as_bytes()).unwrap();
        let leaf = wtransport::tls::Certificate::from_der(der.to_vec()).unwrap();
        Self {
            chain: chain.into(),
            key: String::new(),
            hash: leaf.hash(),
            der: der.to_vec(),
        }
    }

    pub fn der(&self) -> &[u8] {
        &self.der
    }

    pub fn certificate(&self) -> Certificate {
        Certificate::from_pem(self.chain.as_bytes(), self.key.as_bytes()).unwrap()
    }
}

/// What a client saw.
#[derive(Clone, Debug, PartialEq)]
pub enum Seen {
    Datagram(Bytes),
    Frame(Frame),
    /// The transport ended.
    End,
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>;

enum Out {
    Quic {
        connection: wtransport::Connection,
        stream: wtransport::SendStream,
        _endpoint: wtransport::Endpoint<wtransport::endpoint::endpoint_side::Client>,
    },
    Tcp(
        futures_util::stream::SplitSink<Socket, tokio_tungstenite::tungstenite::Message>,
        tokio::task::JoinHandle<()>,
    ),
}

/// A client written from the document, for either transport.
pub struct Client {
    pub transport: Transport,
    pub limits: Limits,
    out: Out,
    pub seen: mpsc::UnboundedReceiver<Seen>,
}

/// How a client connects.
#[derive(Clone)]
pub struct How {
    pub origin: Option<String>,
    pub from: Ipv4Addr,
}

impl Default for How {
    fn default() -> Self {
        Self {
            origin: Some(PAGE.into()),
            from: Ipv4Addr::LOCALHOST,
        }
    }
}

/// Why a client did not get a session.
#[derive(Debug, PartialEq)]
pub enum Refused {
    /// The server said why.
    Code(u16, String),
    /// It did not, for example with an HTTP status.
    Silently(String),
}

impl Client {
    pub async fn connect(
        transport: Transport,
        at: SocketAddr,
        name: &str,
        trust: &Trust,
    ) -> Result<Self, Refused> {
        Self::connect_as(
            transport,
            at,
            &format!("/bt1/{name}"),
            trust,
            How::default(),
        )
        .await
    }

    pub async fn connect_as(
        transport: Transport,
        at: SocketAddr,
        path: &str,
        trust: &Trust,
        how: How,
    ) -> Result<Self, Refused> {
        let silently = |error: String| Refused::Silently(error);
        let (found, mut seen) = mpsc::unbounded_channel();
        let out = match transport {
            Transport::WebTransport => connect_quic(at, path, trust, &how, found).await,
            Transport::WebSocket => connect_tcp(at, path, trust, &how, found).await,
        };
        let out = out.map_err(silently)?;
        // Datagrams may overtake the first frame.
        loop {
            match seen.recv().await {
                Some(Seen::Frame(Frame::Limits(limits))) => {
                    return Ok(Self {
                        transport,
                        limits,
                        out,
                        seen,
                    });
                }
                Some(Seen::Frame(Frame::Close(code, reason))) => {
                    return Err(Refused::Code(code.0, reason));
                }
                Some(Seen::Datagram(_)) => {}
                other => return Err(silently(format!("{other:?}"))),
            }
        }
    }

    /// Sends a packet the usual way of the transport.
    pub async fn packet(&mut self, data: impl Into<Bytes>) {
        let data = data.into();
        match &mut self.out {
            Out::Quic { connection, .. } => connection.send_datagram(data).unwrap(),
            Out::Tcp(..) => self.frame(Frame::Packet(data)).await,
        }
    }

    pub async fn frame(&mut self, frame: Frame) {
        self.try_frame(frame).await.unwrap();
    }

    pub async fn try_frame(&mut self, frame: Frame) -> Result<(), String> {
        match &mut self.out {
            Out::Quic { stream, .. } => stream
                .write_all(&frame.encode_with_length())
                .await
                .map_err(|error| error.to_string()),
            Out::Tcp(sink, _) => sink
                .send(frame.encode().into())
                .await
                .map_err(|error| error.to_string()),
        }
    }

    /// Sends bytes that need not be a frame: on the stream as they are, on the
    /// WebSocket as one message.
    pub async fn raw(&mut self, bytes: Vec<u8>) {
        match &mut self.out {
            // The server may end the session before it has read all of it.
            Out::Quic { stream, .. } => drop(stream.write_all(&bytes).await),
            Out::Tcp(sink, _) => {
                let message = tokio_tungstenite::tungstenite::Message::Binary(bytes.into());
                drop(sink.send(message).await);
            }
        }
    }

    pub async fn text(&mut self) {
        if let Out::Tcp(sink, _) = &mut self.out {
            sink.send("text".into()).await.unwrap();
        }
    }

    /// The next packet, however it travelled.
    pub async fn next_packet(&mut self) -> Bytes {
        soon("a packet", async {
            loop {
                match self.seen.recv().await {
                    Some(Seen::Datagram(data) | Seen::Frame(Frame::Packet(data))) => return data,
                    Some(Seen::End | Seen::Frame(Frame::Close(..))) | None => {
                        panic!("the session ended")
                    }
                    Some(_) => {}
                }
            }
        })
        .await
    }

    pub async fn next_message(&mut self) -> Bytes {
        soon("a message", async {
            loop {
                match self.seen.recv().await {
                    Some(Seen::Frame(Frame::Message(data))) => return data,
                    Some(Seen::End) | None => panic!("the session ended"),
                    Some(_) => {}
                }
            }
        })
        .await
    }

    /// Sends a packet until one of the same content comes back.
    pub async fn echo(&mut self, data: &[u8]) {
        soon("the echo of a packet", async {
            loop {
                self.packet(data.to_vec()).await;
                let wait = tokio::time::sleep(Duration::from_millis(300));
                tokio::pin!(wait);
                loop {
                    tokio::select! {
                        seen = self.seen.recv() => match seen {
                            Some(Seen::Datagram(back) | Seen::Frame(Frame::Packet(back)))
                                if back == data => return,
                            Some(Seen::End) | None => panic!("the session ended"),
                            _ => {}
                        },
                        () = &mut wait => break,
                    }
                }
            }
        })
        .await;
    }

    /// Sends a packet until the program has it.
    pub async fn echo_from(&mut self, session: &browser_transport::Session) {
        use browser_transport::Incoming;
        soon("a packet for the program", async {
            loop {
                self.packet("here").await;
                let wait = Duration::from_millis(300);
                let got = tokio::time::timeout(wait, session.recv()).await;
                if got == Ok(Some(Incoming::Packet("here".into()))) {
                    return;
                }
            }
        })
        .await;
    }

    /// Stops reading, and so answering keep-alives, without a goodbye.
    pub fn fall_silent(&self) {
        if let Out::Tcp(_, reader) = &self.out {
            reader.abort();
        }
    }

    /// Waits for the Close frame of the server.
    pub async fn farewell(&mut self) -> (u16, String) {
        soon("a farewell", async {
            loop {
                match self.seen.recv().await {
                    Some(Seen::Frame(Frame::Close(code, reason))) => return (code.0, reason),
                    Some(Seen::End) | None => panic!("ended without a farewell"),
                    Some(_) => {}
                }
            }
        })
        .await
    }

    /// Waits until the server says that this many bytes fit into a datagram.
    pub async fn grow(&mut self, size: u16) {
        soon("a larger datagram", async {
            while self.limits.largest_datagram < size {
                if let Some(Seen::Frame(Frame::Limits(limits))) = self.seen.recv().await {
                    self.limits = limits;
                }
            }
        })
        .await;
    }

    /// Ends the session as the document asks: with a Close frame, then the
    /// server closes the connection.
    pub async fn close(&mut self, code: u16, reason: &str) {
        match &mut self.out {
            Out::Quic {
                connection, stream, ..
            } => {
                let frame = Frame::Close(browser_transport::Code(code), reason.into());
                let _ = stream.write_all(&frame.encode_with_length()).await;
                let _ = tokio::time::timeout(PATIENCE, connection.closed()).await;
            }
            Out::Tcp(sink, reader) => {
                use tokio_tungstenite::tungstenite::{Message, protocol::CloseFrame};
                let close = CloseFrame {
                    code: code.into(),
                    reason: reason.into(),
                };
                let _ = sink.send(Message::Close(Some(close))).await;
                // Hanging up before the answer would make TCP throw away what the
                // server has not read yet. A browser waits as well.
                let _ = tokio::time::timeout(PATIENCE, reader).await;
            }
        }
    }

    /// Finishes this side of the stream without a word.
    pub async fn finish(&mut self) {
        if let Out::Quic { stream, .. } = &mut self.out {
            let _ = stream.finish().await;
        }
    }

    pub fn quic(&self) -> &wtransport::quinn::Connection {
        match &self.out {
            Out::Quic { connection, .. } => connection.quic_connection(),
            Out::Tcp(..) => panic!("not on QUIC"),
        }
    }
}

async fn connect_quic(
    at: SocketAddr,
    path: &str,
    trust: &Trust,
    how: &How,
    found: mpsc::UnboundedSender<Seen>,
) -> Result<Out, String> {
    let config = wtransport::ClientConfig::builder()
        .with_bind_address((how.from, 0).into())
        .with_server_certificate_hashes([trust.hash.clone()])
        .build();
    let endpoint = wtransport::Endpoint::client(config).map_err(|error| error.to_string())?;
    let mut options = wtransport::endpoint::ConnectOptions::builder(format!("https://{at}{path}"));
    if let Some(origin) = &how.origin {
        options = options.add_header("origin", origin);
    }
    let connection = endpoint
        .connect(options.build())
        .await
        .map_err(|error| error.to_string())?;
    let (stream, mut frames) = connection.accept_bi().await.map_err(|e| e.to_string())?;
    let (datagrams, from_stream) = (connection.clone(), found.clone());
    tokio::spawn(async move {
        while let Ok(datagram) = datagrams.receive_datagram().await {
            let _ = found.send(Seen::Datagram(datagram.payload()));
        }
        let _ = found.send(Seen::End);
    });
    tokio::spawn(async move {
        loop {
            let mut length = [0; 4];
            if frames.read_exact(&mut length).await.is_err() {
                return;
            }
            let mut frame = vec![0; u32::from_be_bytes(length) as usize];
            if frames.read_exact(&mut frame).await.is_err() {
                return;
            }
            let frame = Frame::decode(frame.into()).expect("the server sends frames");
            let _ = from_stream.send(Seen::Frame(frame));
        }
    });
    Ok(Out::Quic {
        connection,
        stream,
        _endpoint: endpoint,
    })
}

async fn connect_tcp(
    at: SocketAddr,
    path: &str,
    trust: &Trust,
    how: &How,
    found: mpsc::UnboundedSender<Seen>,
) -> Result<Out, String> {
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
    let stream = tls(at, trust, how.from).await?;
    let mut request = format!("wss://{at}{path}")
        .into_client_request()
        .map_err(|error| error.to_string())?;
    if let Some(origin) = &how.origin {
        let headers = request.headers_mut();
        headers.insert("Origin", origin.parse().unwrap());
    }
    let (socket, _) = tokio_tungstenite::client_async(request, stream)
        .await
        .map_err(|error| error.to_string())?;
    let (sink, mut source) = socket.split();
    let reader = tokio::spawn(async move {
        while let Some(Ok(message)) = source.next().await {
            if let Message::Binary(frame) = message {
                let frame = Frame::decode(frame).expect("the server sends frames");
                let _ = found.send(Seen::Frame(frame));
            }
        }
        let _ = found.send(Seen::End);
    });
    Ok(Out::Tcp(sink, reader))
}

/// Opens TLS over TCP, trusting only this certificate.
pub async fn tls(
    at: SocketAddr,
    trust: &Trust,
    from: Ipv4Addr,
) -> Result<tokio_rustls::client::TlsStream<tokio::net::TcpStream>, String> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.add(trust.der.clone().into()).unwrap();
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind((from, 0).into()).unwrap();
    let stream = socket
        .connect(at)
        .await
        .map_err(|error| error.to_string())?;
    let name = rustls::pki_types::ServerName::from(at.ip());
    tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, stream)
        .await
        .map_err(|error| error.to_string())
}

/// Listens on a free port with a new certificate.
pub fn listen(rules: Rules) -> (Listener, Trust) {
    let trust = Trust::new();
    let any = (Ipv4Addr::LOCALHOST, 0).into();
    let listener = Listener::bind(any, &trust.certificate(), rules).unwrap();
    (listener, trust)
}

/// Who sent what.
type Heard = Vec<(SocketAddr, Vec<u8>)>;

/// A UDP server that sends everything back and remembers who sent what.
pub struct Echo {
    pub address: SocketAddr,
    pub heard: Arc<Mutex<Heard>>,
    task: tokio::task::JoinHandle<()>,
}

impl Echo {
    pub async fn new() -> Self {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = socket.local_addr().unwrap();
        let heard: Arc<Mutex<Heard>> = Arc::default();
        let memory = heard.clone();
        let task = tokio::spawn(async move {
            let mut buffer = vec![0; 65_536];
            loop {
                let Ok((size, from)) = socket.recv_from(&mut buffer).await else {
                    continue;
                };
                {
                    let mut heard = memory.lock().unwrap();
                    if heard.len() < 100_000 {
                        heard.push((from, buffer[..size].to_vec()));
                    }
                }
                let _ = socket.send_to(&buffer[..size], from).await;
            }
        });
        Self {
            address,
            heard,
            task,
        }
    }

    pub fn count(&self) -> usize {
        self.heard.lock().unwrap().len()
    }

    pub async fn stop(self) {
        self.task.abort();
        let _ = self.task.await;
    }
}

/// The gateway as its own process.
pub struct Gateway {
    child: Child,
    pub address: SocketAddr,
    pub metrics: SocketAddr,
    pub trust: Trust,
    pub folder: Folder,
    pub log: Arc<Mutex<String>>,
}

pub fn program() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_browser-transport"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // A group of its own, so that a stop signal reaches only this process.
        command.creation_flags(0x200);
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command
}

impl Gateway {
    /// `top` are lines for the settings before the tables, `limits` for the last one.
    ///
    /// A test client that is dropped says goodbye with one UDP packet, which can
    /// be lost. The gateway then waits for `silence_seconds`, so that time has
    /// to be well below [`PATIENCE`]. But it has to be above the time for which a
    /// shared computer may stand still. That was seventeen seconds once.
    pub fn new(server: SocketAddr, top: &str, limits: &str) -> Self {
        let folder = Folder::new();
        let trust = Trust::new();
        write_certificate(&folder.0, &trust);
        let origins = if top.contains("origins") {
            String::new()
        } else {
            format!("origins = [\"{PAGE}\"]")
        };
        let silence = if limits.contains("silence_seconds") {
            ""
        } else {
            "silence_seconds = 20"
        };
        let settings = format!(
            "listen = \"127.0.0.1:0\"\nmetrics = \"127.0.0.1:0\"\n{origins}\n{top}\n\
             [certificate]\nchain = \"chain.pem\"\nkey = \"key.pem\"\nreload_seconds = 1\n\
             [servers]\nzone = \"{server}\"\n[limits]\n{silence}\n{limits}\n"
        );
        let file = folder.0.join("gateway.toml");
        std::fs::write(&file, settings).unwrap();
        let mut child = program().arg("--config").arg(&file).spawn().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut errors = BufReader::new(child.stderr.take().unwrap());
        let log: Arc<Mutex<String>> = Arc::default();
        let memory = log.clone();
        std::thread::spawn(move || {
            let mut line = String::new();
            while errors.read_line(&mut line).is_ok_and(|size| size > 0) {
                memory.lock().unwrap().push_str(&line);
                line.clear();
            }
        });
        let mut next = |before: &str, after: &str| -> SocketAddr {
            let line = lines
                .next()
                .unwrap_or_else(|| {
                    // Lets the thread above catch up, for a better message.
                    std::thread::sleep(Duration::from_millis(300));
                    panic!("the gateway did not start: {}", log.lock().unwrap())
                })
                .unwrap();
            let address = line.strip_prefix(before).unwrap().strip_suffix(after);
            address.unwrap().parse().unwrap()
        };
        let metrics = next("numbers on http://", "/");
        let address = next("listening on ", ", UDP and TCP");
        Self {
            child,
            address,
            metrics,
            trust,
            folder,
            log,
        }
    }

    pub async fn connect(&self, transport: Transport) -> Client {
        Client::connect(transport, self.address, "zone", &self.trust)
            .await
            .unwrap()
    }

    pub async fn try_connect(&self, transport: Transport, how: How) -> Result<Client, Refused> {
        Client::connect_as(transport, self.address, "/bt1/zone", &self.trust, how).await
    }

    /// The page with the numbers.
    pub fn numbers(&self) -> String {
        let mut stream = std::net::TcpStream::connect(self.metrics).unwrap();
        write!(stream, "GET / HTTP/1.1\r\nHost: {}\r\n\r\n", self.metrics).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        answer.split_once("\r\n\r\n").unwrap().1.to_owned()
    }

    /// One number, such as `dropped_total{reason="flood"}`.
    pub fn number(&self, name: &str) -> u64 {
        let line = format!("browser_transport_{name} ");
        let numbers = self.numbers();
        let value = numbers.lines().find_map(|one| one.strip_prefix(&line));
        value.map_or(0, |value| value.parse().unwrap())
    }

    pub async fn until_number(&self, name: &str, wanted: impl Fn(u64) -> bool) {
        until(name, || wanted(self.number(name))).await;
    }

    pub fn id(&self) -> u32 {
        self.child.id()
    }

    pub fn is_running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// Asks the process to stop, as the system would.
    pub fn ask_to_stop(&self) {
        let id = self.child.id().to_string();
        let done = if cfg!(windows) {
            let signal = "import os,signal,sys; os.kill(int(sys.argv[1]), signal.CTRL_BREAK_EVENT)";
            Command::new("python").args(["-c", signal, &id]).status()
        } else {
            Command::new("kill").args(["-TERM", &id]).status()
        };
        assert!(done.is_ok_and(|status| status.success()));
    }

    pub async fn ended(&mut self) -> std::process::ExitStatus {
        soon("the end of the gateway", async {
            loop {
                if let Some(status) = self.child.try_wait().unwrap() {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if std::thread::panicking() {
            // What the gateway saw is what a failed test is about.
            let log = self.log.lock().unwrap_or_else(|error| error.into_inner());
            let lines: Vec<&str> = log.lines().collect();
            let last = &lines[lines.len().saturating_sub(40)..];
            println!("the gateway's last lines:\n{}", last.join("\n"));
        }
    }
}

pub fn write_certificate(folder: &Path, trust: &Trust) {
    std::fs::write(folder.join("chain.pem"), &trust.chain).unwrap();
    std::fs::write(folder.join("key.pem"), &trust.key).unwrap();
}

/// The memory a process uses, in bytes.
pub fn memory(id: u32) -> u64 {
    if cfg!(windows) {
        let ask = format!("(Get-Process -Id {id}).PrivateMemorySize64");
        let answer = Command::new("powershell")
            .args(["-NoProfile", "-Command", &ask])
            .output()
            .unwrap();
        String::from_utf8_lossy(&answer.stdout)
            .trim()
            .parse()
            .unwrap()
    } else {
        let status = std::fs::read_to_string(format!("/proc/{id}/status")).unwrap();
        let line = status
            .lines()
            .find(|line| line.starts_with("VmRSS:"))
            .unwrap();
        let kib: u64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
        kib * 1024
    }
}

/// Numbers that look random and are the same in every run (SplitMix64).
#[derive(Clone)]
pub struct Chance(pub u64);

impl Chance {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// True this often, from 0 to 1.
    pub fn happens(&mut self, share: f64) -> bool {
        ((self.next() >> 11) as f64 / (1u64 << 53) as f64) < share
    }

    pub fn bytes(&mut self, size: usize) -> Vec<u8> {
        (0..size).map(|_| self.next() as u8).collect()
    }
}

/// What a bad network does to UDP packets.
#[derive(Clone, Copy, Default)]
pub struct Weather {
    pub loss_up: f64,
    pub loss_down: f64,
    pub repeat: f64,
    pub delay: Duration,
    /// Added at random, which also changes the order.
    pub jitter: Duration,
}

#[derive(Default)]
pub struct WeatherCounts {
    pub passed: AtomicU64,
    pub lost: AtomicU64,
    pub repeated: AtomicU64,
    /// While this is set, nothing passes.
    pub blocked: std::sync::atomic::AtomicBool,
}

/// A bad network in front of a UDP address. Lives as long as the runtime.
pub async fn bad_network(
    to: SocketAddr,
    weather: Weather,
    seed: u64,
) -> (SocketAddr, Arc<WeatherCounts>) {
    let front = Arc::new(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap());
    let address = front.local_addr().unwrap();
    let counts: Arc<WeatherCounts> = Arc::default();
    let tell = counts.clone();
    tokio::spawn(async move {
        let mut backs = std::collections::HashMap::new();
        let mut buffer = vec![0; 65_536];
        loop {
            let Ok((size, from)) = front.recv_from(&mut buffer).await else {
                continue;
            };
            let number = backs.len() as u64;
            let back = match backs.get(&from) {
                Some(back) => Arc::clone(back),
                None => {
                    let back = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
                    back.connect(to).await.unwrap();
                    let back = Arc::new(back);
                    backs.insert(from, back.clone());
                    let (front, back2, tell) = (front.clone(), back.clone(), tell.clone());
                    let mut chance = Chance(seed ^ (number + 1) << 32);
                    tokio::spawn(async move {
                        let mut buffer = vec![0; 65_536];
                        loop {
                            let Ok(size) = back2.recv(&mut buffer).await else {
                                continue;
                            };
                            let fate = fate(&mut chance, &weather, weather.loss_down, &tell);
                            pass(fate, &buffer[..size], front.clone(), Some(from));
                        }
                    });
                    back
                }
            };
            // Up and down have their own numbers, so that one does not disturb
            // the other.
            let chance = &mut CHANCES.lock().unwrap();
            let chance = chance
                .entry((address, from))
                .or_insert(Chance(seed ^ (number + 1)));
            let fate = fate(chance, &weather, weather.loss_up, &tell);
            pass(fate, &buffer[..size], back, None);
        }
    });
    (address, counts)
}

type Chances = std::collections::BTreeMap<(SocketAddr, SocketAddr), Chance>;
static CHANCES: Mutex<Chances> = Mutex::new(Chances::new());

fn fate(chance: &mut Chance, weather: &Weather, loss: f64, tell: &WeatherCounts) -> Vec<Duration> {
    if chance.happens(loss) || tell.blocked.load(Relaxed) {
        tell.lost.fetch_add(1, Relaxed);
        return Vec::new();
    }
    tell.passed.fetch_add(1, Relaxed);
    let mut copies = 1;
    if chance.happens(weather.repeat) {
        tell.repeated.fetch_add(1, Relaxed);
        copies = 2;
    }
    (0..copies)
        .map(|_| {
            let part = (chance.next() % 1000) as u32;
            weather.delay + weather.jitter * part / 1000
        })
        .collect()
}

fn pass(fate: Vec<Duration>, data: &[u8], by: Arc<UdpSocket>, to: Option<SocketAddr>) {
    for delay in fate {
        let (data, by) = (data.to_vec(), by.clone());
        tokio::spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let _ = match to {
                Some(to) => by.send_to(&data, to).await,
                None => by.send(&data).await,
            };
        });
    }
}

pub fn near(last: u8) -> Ipv4Addr {
    Ipv4Addr::new(127, 0, 0, last)
}

impl Client {
    /// Sends a packet, unless the session has ended.
    pub async fn quiet_packet(&mut self) -> Result<(), String> {
        match &mut self.out {
            Out::Quic { connection, .. } => connection
                .send_datagram(b"?")
                .map_err(|error| error.to_string()),
            Out::Tcp(..) => self.try_frame(Frame::Packet("?".into())).await,
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // The tasks that read hold the connection too.
        match &self.out {
            Out::Quic { connection, .. } => connection.close(4000u32.into(), b""),
            Out::Tcp(_, reader) => reader.abort(),
        }
    }
}
