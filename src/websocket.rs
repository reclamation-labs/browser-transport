//! Sessions over WebSocket, the fallback, and the HTTP request before them.

use crate::door::Answer;
use crate::frame::{Code, Frame, shorten};
use crate::http3;
use crate::listener::{Ask, CLOSE_TIME, Context, Request, Rules, WebSocket};
use crate::session::{BROKE, Closed, PingPace, SILENT, SessionLimits, Shared};
use crate::tls::Certificate;
use crate::webtransport::take_frame;
use futures_util::{SinkExt, StreamExt};
use quinn::crypto::rustls::QuicServerConfig;
use socket2::{Domain, Protocol, Socket, Type};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error, Message};

/// The largest HTTP request, in bytes.
const LARGEST_REQUEST: usize = 8 * 1024;

/// What is asked of the system for the TCP send buffer. What is in it cannot
/// be dropped any more, so it is small.
const SEND_BUFFER: usize = 32 * 1024;

/// The listening side of UDP, and the settings of each connection.
pub(crate) struct Quic {
    pub endpoint: quinn::Endpoint,
    pub config: quinn::ServerConfig,
}

/// The listening side of TCP.
pub(crate) struct Tcp {
    listener: TcpListener,
    tls: Option<TlsAcceptor>,
}

/// Binds UDP and TCP to the same port number.
fn bind_pair(address: SocketAddr) -> io::Result<(Socket, Socket)> {
    let udp = |at| bind_socket(at, Type::DGRAM, Protocol::UDP);
    let tcp = |at| bind_socket(at, Type::STREAM, Protocol::TCP);
    let place = |socket: &Socket| -> io::Result<SocketAddr> {
        let local = socket.local_addr()?.as_socket();
        local.ok_or(io::ErrorKind::InvalidInput.into())
    };
    if address.port() != 0 {
        return Ok((udp(address)?, tcp(address)?));
    }
    // A port that is free for one may be taken for the other, and Windows
    // reserves whole ranges for one of them. So they choose in turn, and what
    // did not fit is held until the end, to be offered something else.
    let mut held = Vec::new();
    for turn in 0..8 {
        let (first, second) = if turn % 2 == 0 {
            let first = tcp(address)?;
            let second = udp(place(&first)?);
            (first, second.map(|udp| (udp, true)))
        } else {
            let first = udp(address)?;
            let second = tcp(place(&first)?);
            (first, second.map(|tcp| (tcp, false)))
        };
        match second {
            Ok((udp, true)) => return Ok((udp, first)),
            Ok((tcp, false)) => return Ok((first, tcp)),
            Err(_) => held.push(first),
        }
    }
    // The system goes through its ports in order, and reserved or busy ones
    // come in long rows. Chance does not get stuck in them.
    let mut result = Err(io::ErrorKind::AddrInUse.into());
    for turn in 0..1000u32 {
        let chance = std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), turn);
        let port = 0x8000 | (chance as u16);
        let at = SocketAddr::new(address.ip(), port);
        result = tcp(at).and_then(|tcp| Ok((udp(at)?, tcp)));
        if result.is_ok() {
            break;
        }
    }
    result
}

/// Opens the sockets of a listener.
pub(crate) fn bind_both(
    address: SocketAddr,
    certificate: &Certificate,
    rules: &Rules,
) -> io::Result<(Quic, Option<Tcp>)> {
    let (udp, tcp) = match rules.websocket {
        WebSocket::Off => (bind_socket(address, Type::DGRAM, Protocol::UDP)?, None),
        _ => bind_pair(address).map(|(udp, tcp)| (udp, Some(tcp)))?,
    };
    let tls = certificate
        .server_config(&[&rustls::version::TLS13], http3::ALPN)
        .map_err(io::Error::other)?;
    let tls = QuicServerConfig::try_from(tls).map_err(io::Error::other)?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(tls));
    // What may wait before a handshake is taken or refused. That happens at
    // once, so far less than the usual 100 MB is enough.
    config
        .max_incoming(4096)
        .incoming_buffer_size(64 * 1024)
        .incoming_buffer_size_total(16 * 1024 * 1024);
    let endpoint = quinn::Endpoint::new(
        quinn::EndpointConfig::default(),
        Some(config.clone()),
        udp.into(),
        Arc::new(quinn::TokioRuntime),
    )?;
    let quic = Quic { endpoint, config };
    let Some(tcp) = tcp else {
        return Ok((quic, None));
    };
    let tls = match rules.websocket {
        WebSocket::Secure => {
            let config = certificate
                .server_config(rustls::ALL_VERSIONS, b"http/1.1")
                .map_err(io::Error::other)?;
            Some(TlsAcceptor::from(Arc::new(config)))
        }
        _ => None,
    };
    let listener = TcpListener::from_std(tcp.into())?;
    Ok((quic, Some(Tcp { listener, tls })))
}

/// Says which of the two protocols an error is about. The system does not.
fn bind_socket(address: SocketAddr, kind: Type, protocol: Protocol) -> io::Result<Socket> {
    let name = if kind == Type::STREAM { "TCP" } else { "UDP" };
    open_socket(address, kind, protocol)
        .map_err(|error| io::Error::new(error.kind(), format!("{name}: {error}")))
}

fn open_socket(address: SocketAddr, kind: Type, protocol: Protocol) -> io::Result<Socket> {
    let socket = Socket::new(Domain::for_address(address), kind, Some(protocol))?;
    if address.is_ipv6() {
        // So that 0.0.0.0 and [::] can be used side by side on every system.
        socket.set_only_v6(true)?;
    }
    if kind == Type::STREAM {
        // On Linux a port stays busy for a minute after a restart without this.
        // On Windows the same option would let others take the port.
        #[cfg(unix)]
        socket.set_reuse_address(true)?;
        // Accepted connections inherit it.
        socket.set_send_buffer_size(SEND_BUFFER)?;
    } else {
        // All browsers share this socket. The system may give less.
        let _ = socket.set_recv_buffer_size(2 * 1024 * 1024);
        let _ = socket.set_send_buffer_size(2 * 1024 * 1024);
    }
    socket.set_nonblocking(true)?;
    socket.bind(&address.into())?;
    if kind == Type::STREAM {
        socket.listen(1024)?;
    }
    Ok(socket)
}

pub(crate) async fn accept(
    tcp: Tcp,
    context: Arc<Context>,
    found: mpsc::Sender<Request>,
    alive: mpsc::Sender<()>,
) {
    let mut stop = context.stop.clone();
    loop {
        let accepted = tokio::select! {
            accepted = tcp.listener.accept() => accepted,
            _ = stop.wait_for(|stop| *stop) => return,
        };
        let Ok((stream, remote)) = accepted else {
            // For example too many open files. Waiting lets some close.
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let answer = context.door.knock(remote.ip(), true);
        if matches!(answer, Answer::Busy) {
            context.counts.busy.fetch_add(1, Relaxed);
            continue;
        }
        let (context, found, alive) = (context.clone(), found.clone(), alive.clone());
        let tls = tcp.tls.clone();
        tokio::spawn(async move {
            let Some(place) = context.turn(answer).await else {
                return;
            };
            let time = context.rules.handshake;
            let upgrade = tokio::time::timeout(time, async {
                stream.set_nodelay(true)?;
                let stream: Box<dyn Stream> = match tls {
                    Some(tls) => Box::new(tls.accept(stream).await?),
                    None => Box::new(stream),
                };
                Upgrade::read(stream).await
            })
            .await;
            if let Ok(Ok(upgrade)) = upgrade {
                let ask = Ask::Tcp(Box::new(upgrade));
                Request::take(ask, remote, context, alive, place, &found).await;
            } else {
                context.counts.failed.fetch_add(1, Relaxed);
            }
        });
    }
}

/// TCP, with TLS or without.
pub(crate) trait Stream: AsyncRead + AsyncWrite + Send + Sync + Unpin {}
impl Stream for TcpStream {}
impl Stream for tokio_rustls::server::TlsStream<TcpStream> {}

/// A request to change from HTTP to WebSocket.
pub(crate) struct Upgrade {
    pub path: String,
    pub origin: Option<String>,
    pub host: String,
    key: String,
    rest: Vec<u8>,
    stream: Box<dyn Stream>,
}

impl Upgrade {
    /// Reads the request. Answers by itself if it is not one for a WebSocket.
    async fn read(mut stream: Box<dyn Stream>) -> io::Result<Self> {
        let mut head = Vec::new();
        loop {
            let mut part = [0; 1024];
            let count = stream.read(&mut part).await?;
            if count == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            head.extend_from_slice(&part[..count]);
            match parse(&head) {
                Ok(Some((end, asked))) => {
                    return Ok(Self {
                        path: asked.path,
                        origin: asked.origin,
                        host: asked.host,
                        key: asked.key,
                        rest: head.split_off(end),
                        stream,
                    });
                }
                Ok(None) if head.len() <= LARGEST_REQUEST => {}
                Ok(None) => return answer(stream, "431 Request Header Fields Too Large").await,
                Err(status) => return answer(stream, status).await,
            }
        }
    }

    pub async fn refuse(self, status: &'static str) {
        let _: io::Result<()> = answer(self.stream, status).await;
    }

    pub async fn accept(
        mut self,
        limits: &SessionLimits,
    ) -> io::Result<WebSocketStream<Box<dyn Stream>>> {
        let answer = format!(
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
             Sec-WebSocket-Accept: {}\r\n\r\n",
            derive_accept_key(self.key.as_bytes())
        );
        self.stream.write_all(answer.as_bytes()).await?;
        self.stream.flush().await?;
        let largest = limits.largest_frame();
        let config = WebSocketConfig::default()
            .read_buffer_size(4 * 1024)
            .write_buffer_size(0)
            .max_write_buffer_size(limits.reliable_bytes * 2)
            .max_message_size(Some(largest))
            .max_frame_size(Some(largest));
        Ok(
            WebSocketStream::from_partially_read(
                self.stream,
                self.rest,
                Role::Server,
                Some(config),
            )
            .await,
        )
    }
}

/// Answers with an error and ends the connection.
async fn answer<T>(mut stream: Box<dyn Stream>, status: &'static str) -> io::Result<T> {
    let text = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    stream.write_all(text.as_bytes()).await?;
    stream.shutdown().await?;
    Err(io::Error::other(status))
}

#[derive(Debug)]
struct Asked {
    path: String,
    origin: Option<String>,
    host: String,
    key: String,
}

/// Reads the head of a request. `None` means that more has to come.
fn parse(head: &[u8]) -> Result<Option<(usize, Asked)>, &'static str> {
    const BAD: &str = "400 Bad Request";
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut request = httparse::Request::new(&mut headers);
    let end = match request.parse(head) {
        Ok(httparse::Status::Complete(end)) => end,
        Ok(httparse::Status::Partial) => return Ok(None),
        Err(_) => return Err(BAD),
    };
    let one = |name: &str| -> Result<Option<&str>, &'static str> {
        let mut all = request
            .headers
            .iter()
            .filter(|header| header.name.eq_ignore_ascii_case(name));
        let first = all.next();
        // Two different answers to one question are a trick, not a browser.
        if all.next().is_some() {
            return Err(BAD);
        }
        first
            .map(|header| std::str::from_utf8(header.value).map_err(|_| BAD))
            .transpose()
    };
    let path = request.path.unwrap_or_default();
    let has = |name: &str, word: &str| {
        request
            .headers
            .iter()
            .filter(|header| header.name.eq_ignore_ascii_case(name))
            .filter_map(|header| std::str::from_utf8(header.value).ok())
            .flat_map(|value| value.split(','))
            .any(|one| one.trim().eq_ignore_ascii_case(word))
    };
    let websocket = has("upgrade", "websocket")
        && has("connection", "upgrade")
        && one("sec-websocket-version")? == Some("13");
    if !websocket {
        return Err("426 Upgrade Required");
    }
    let key = one("sec-websocket-key")?.ok_or(BAD)?;
    if request.method != Some("GET") || request.version != Some(1) || key.len() != 24 {
        return Err(BAD);
    }
    let asked = Asked {
        path: path.to_owned(),
        origin: one("origin")?.map(str::to_owned),
        host: one("host")?.ok_or(BAD)?.to_owned(),
        key: key.to_owned(),
    };
    Ok(Some((end, asked)))
}

/// Runs one session to its end.
pub(crate) async fn run(
    socket: WebSocketStream<Box<dyn Stream>>,
    shared: Arc<Shared>,
    welcome: bool,
    silence: Duration,
) {
    let (mut sink, mut source) = socket.split();
    let start = Instant::now();
    let heard = AtomicU64::new(0);
    // While the program does not take a message, nothing more is read, and what
    // the browser says meanwhile stays unseen. That is not its silence.
    let waiting = AtomicBool::new(false);
    if welcome {
        shared.push_own(shared.stated_limits());
    }

    let read = async {
        let mut pace = PingPace::new();
        loop {
            let next = source.next().await;
            heard.store(micros(start), Relaxed);
            let text = match next {
                Some(Ok(Message::Binary(frame))) => {
                    waiting.store(true, Relaxed);
                    let taken = take_frame(frame, &shared, &mut pace).await;
                    heard.store(micros(start), Relaxed);
                    waiting.store(false, Relaxed);
                    match taken {
                        Ok(None) => continue,
                        Ok(Some(end)) => return end,
                        Err(text) => text,
                    }
                }
                Some(Ok(Message::Text(_))) => "a text message came",
                Some(Ok(Message::Pong(sent))) => {
                    if let Some(sent) = sent.first_chunk() {
                        let sent = u64::from_be_bytes(*sent);
                        let now = micros(start);
                        if sent <= now {
                            shared.round_trip_micros.store((now - sent).max(1), Relaxed);
                        }
                    }
                    continue;
                }
                Some(Ok(Message::Ping(_) | Message::Frame(_))) => continue,
                Some(Ok(Message::Close(close))) => {
                    return close.map_or(Closed::There(Code::DONE, String::new()), |close| {
                        let code = Code::from_client(u16::from(close.code).into());
                        Closed::There(code, shorten(close.reason.as_str()).to_owned())
                    });
                }
                Some(Err(Error::Capacity(_))) => "a message is larger than allowed",
                Some(Err(Error::Protocol(_) | Error::Utf8(_))) => "not valid WebSocket",
                Some(Err(_)) | None => return Closed::Lost(BROKE),
            };
            shared.close(Code::PROTOCOL, text);
            std::future::pending::<()>().await;
        }
    };

    let write = async {
        let mut keep_alive = tokio::time::interval(silence / 6);
        loop {
            let (message, cost, last) = tokio::select! {
                biased;
                _ = keep_alive.tick() => {
                    let now = micros(start).to_be_bytes().to_vec();
                    (Message::Ping(now.into()), 0, None)
                }
                (frame, cost) = shared.next_reliable() => {
                    let message = Message::Binary(frame.encode());
                    let last = match frame {
                        Frame::Close(code, reason) => Some((code, reason)),
                        _ => None,
                    };
                    (message, cost, last)
                }
                packet = shared.next_packet() => {
                    (Message::Binary(Frame::Packet(packet).encode()), 0, None)
                }
            };
            let sent = sink.send(message).await;
            shared.written(cost);
            if sent.is_err() {
                return;
            }
            if let Some((code, reason)) = last {
                let _ = sink
                    .send(Message::Close(Some(CloseFrame {
                        code: CloseCode::from(code.0),
                        reason: shorten(&reason).into(),
                    })))
                    .await;
                return;
            }
        }
    };

    let silent = async {
        loop {
            if waiting.load(Relaxed) {
                heard.store(micros(start), Relaxed);
            }
            let rest = {
                let heard = Duration::from_micros(heard.load(Relaxed));
                silence.saturating_sub(start.elapsed().saturating_sub(heard))
            };
            if rest.is_zero() {
                return Closed::Lost(SILENT);
            }
            tokio::time::sleep(rest).await;
        }
    };
    let too_long = async {
        shared.ended().await;
        tokio::time::sleep(CLOSE_TIME).await;
    };
    // The end of writing is not the end: the browser's farewell is still to come.
    let write_then_wait = async {
        write.await;
        std::future::pending::<()>().await;
    };
    let end = tokio::select! {
        end = read => Some(end),
        end = silent => Some(end),
        () = write_then_wait => None,
        () = too_long => None,
    };
    let lost = matches!(end, Some(Closed::Lost(_)));
    if let Some(end) = end {
        shared.finish(end);
    }
    if lost {
        return;
    }
    // Answers the browser's Close, or says goodbye if it sent only the frame.
    // A browser waits for that before it calls the end clean.
    let code = match shared.end() {
        Some(Closed::Here(code, _) | Closed::There(code, _)) => code,
        _ => Code::DONE,
    };
    let goodbye = async {
        // An error means that a Close is on its way already.
        let close = CloseFrame {
            code: CloseCode::from(code.0),
            reason: "".into(),
        };
        let _ = sink.send(Message::Close(Some(close))).await;
        let _ = sink.close().await;
        if let Ok(mut socket) = sink.reunite(source) {
            let stream = socket.get_mut();
            let _ = stream.shutdown().await;
            // Closing a socket that holds something unread, such as the answer
            // to a keep-alive, resets the connection, and the goodbye may be
            // lost with it. So the other side hangs up first.
            let mut rest = [0; 1024];
            while stream.read(&mut rest).await.is_ok_and(|size| size > 0) {}
        }
    };
    let _ = tokio::time::timeout(CLOSE_TIME, goodbye).await;
}

fn micros(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::parse;

    fn request(path: &str, headers: &[&str]) -> Vec<u8> {
        let mut text = format!("GET {path} HTTP/1.1\r\n");
        let usual = [
            "Host: play.example.com",
            "Connection: keep-alive, Upgrade",
            "Upgrade: websocket",
            "Sec-WebSocket-Version: 13",
            "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==",
        ];
        for header in usual.iter().chain(headers) {
            text.push_str(header);
            text.push_str("\r\n");
        }
        (text + "\r\n").into_bytes()
    }

    #[test]
    fn g6_a_request_for_a_websocket_is_understood() {
        let head = request("/bt1/zone", &["Origin: https://play.example.com"]);
        let (end, asked) = parse(&head).unwrap().unwrap();
        assert_eq!(end, head.len());
        assert_eq!(asked.path, "/bt1/zone");
        assert_eq!(asked.origin.as_deref(), Some("https://play.example.com"));
        assert_eq!(asked.host, "play.example.com");
        for cut in 0..head.len() {
            assert!(parse(&head[..cut]).unwrap_or(None).is_none(), "{cut}");
        }
    }

    #[test]
    fn e3_strange_requests_are_refused() {
        let two = ["Origin: https://a.example", "Origin: https://b.example"];
        assert_eq!(
            parse(&request("/bt1/zone", &two)).unwrap_err(),
            "400 Bad Request"
        );
        let host = ["Host: other.example"];
        assert_eq!(
            parse(&request("/bt1/zone", &host)).unwrap_err(),
            "400 Bad Request"
        );
        let plain = b"GET /bt1/zone HTTP/1.1\r\nHost: a\r\n\r\n";
        assert_eq!(parse(plain).unwrap_err(), "426 Upgrade Required");
        assert_eq!(
            parse(b"\x16\x03\x01\x00\xa5\x01").unwrap_err(),
            "400 Bad Request"
        );
    }
}
