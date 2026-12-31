//! From a QUIC connection to a request for a session: the part of HTTP/3 (RFC
//! 9114) and WebTransport over HTTP/3 that a server needs.
//!
//! What frames and headers look like is the business of `web-transport-proto`.
//! Who holds a connection, for how long, and what ends it is decided here:
//!
//! - All reading happens in futures that a [`Line`] or its handshake owns. There
//!   is no task that could go on without them.
//! - A [`Line`] closes its connection when it is dropped, whoever still holds a
//!   stream of it. Without that a connection lasts as long as any of its
//!   streams, and a client that answers keep-alives keeps those for good.
//! - The [`Exit`] of a connection counts it from then on until QUIC has
//!   forgotten it.
//! - What was read of a frame is kept until the frame is complete, whatever else
//!   happens in between.

use crate::door::{Door, Exit};
use crate::listener::Rules;
use bytes::Bytes;
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use quinn::{Connection, RecvStream, SendStream, VarInt};
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::oneshot;
use web_transport_proto::{
    ConnectRequest, ConnectResponse, Frame, Settings, SettingsError, http::StatusCode,
};

/// The protocol that TLS agrees on.
pub(crate) const ALPN: &[u8] = b"h3";

/// How the server ends a connection that led to no session: H3_REQUEST_REJECTED.
const REJECTED: VarInt = VarInt::from_u32(0x10b);

/// What a connection may send before its session begins. The largest request
/// has half of it.
const EARLY_WINDOW: u32 = 32 * 1024;
const WINDOW: u32 = 128 * 1024;

/// QUIC settings that keep the memory of a session small and its data fresh.
fn transport_config(rules: &Rules) -> quinn::TransportConfig {
    let mut config = quinn::TransportConfig::default();
    let silence = rules.silence.try_into().expect("checked when binding");
    config
        .max_idle_timeout(Some(silence))
        .keep_alive_interval(Some(rules.silence / 3))
        // The request of the session is the only stream a client opens, apart
        // from the few one-way streams of HTTP/3 itself.
        .max_concurrent_bidi_streams(1u8.into())
        .max_concurrent_uni_streams(8u8.into())
        .stream_receive_window((64u32 * 1024).into())
        .receive_window(EARLY_WINDOW.into())
        .send_window(u64::from(WINDOW))
        .datagram_receive_buffer_size(Some(64 * 1024))
        // Room for one packet of the largest size. The queue in front of it is
        // the one that knows ages, so nothing should grow old here.
        .datagram_send_buffer_size(1500);
    config
}

/// Accepts a connection and waits until it asks for a session. `None` if it
/// does not in time, and then it is closed.
pub(crate) async fn handshake(
    incoming: quinn::Incoming,
    config: &quinn::ServerConfig,
    rules: &Rules,
    door: &Door,
    from: IpAddr,
) -> Option<Asking> {
    let exit = door.exit(from);
    let mut transport = transport_config(rules);
    transport.congestion_controller_factory(exit.witness());
    let mut config = config.clone();
    config.transport_config(Arc::new(transport));
    let asking = async {
        let quic = incoming.accept_with(Arc::new(config)).ok()?.await.ok()?;
        Asking::wait(Line::new(quic, exit)).await
    };
    tokio::time::timeout(rules.handshake, asking).await.ok()?
}

type Others = Pin<Box<dyn Future<Output = ()> + Send + Sync>>;

/// A connection. Dropping it closes the connection.
pub(crate) struct Line {
    pub quic: Connection,
    /// Reads the one-way streams of the client.
    others: Others,
    /// Whether SETTINGS came.
    greeted: Option<oneshot::Receiver<bool>>,
    /// The streams that must stay open as long as the session.
    held: Vec<SendStream>,
    /// Dropped after the connection is closed.
    _exit: Exit,
}

impl Drop for Line {
    fn drop(&mut self) {
        // Does nothing if it has been closed before. If nobody else holds a part
        // of the connection, `quinn` would close it now by itself. But a program
        // may hold its session, so nothing here relies on that.
        self.quic.close(REJECTED, b"");
    }
}

impl Line {
    fn new(quic: Connection, exit: Exit) -> Self {
        let (tell, greeted) = oneshot::channel();
        Self {
            others: Box::pin(read_others(quic.clone(), tell)),
            greeted: Some(greeted),
            quic,
            held: Vec::new(),
            _exit: exit,
        }
    }

    /// Reads what the client says beside the session, for as long as this is
    /// polled. Ends only with the connection.
    pub async fn read_others(&mut self) {
        self.others.as_mut().await;
        // Nothing may be asked of a future that has ended.
        self.others = Box::pin(std::future::pending());
        self.quic.closed().await;
    }

    /// Exchanges SETTINGS.
    async fn greet(&mut self) -> Option<()> {
        let mut control = self.quic.open_uni().await.ok()?;
        let mut settings = Settings::default();
        settings.enable_webtransport(1);
        let mut bytes = Vec::new();
        settings.encode(&mut bytes);
        control.write_all(&bytes).await.ok()?;
        self.held.push(control);
        let greeted = self.greeted.take()?;
        tokio::select! {
            good = greeted => good.ok()?.then_some(()),
            () = self.read_others() => None,
        }
    }
}

/// Reads and forgets what comes on one-way streams, except for SETTINGS. These
/// streams belong to HTTP/3. This server gives the client no reason to say
/// anything important on them, but not reading them would keep it in memory, and
/// refusing them is an error in the eyes of a client.
async fn read_others(quic: Connection, greeted: oneshot::Sender<bool>) {
    let mut greeted = Some(greeted);
    let mut first = FuturesUnordered::new();
    let mut rest = FuturesUnordered::new();
    loop {
        tokio::select! {
            stream = quic.accept_uni() => match stream {
                Ok(stream) => first.push(begin(stream)),
                Err(_) => return,
            },
            Some((settings, stream)) = first.next() => {
                if let Some(good) = settings
                    && let Some(greeted) = greeted.take()
                {
                    let _ = greeted.send(good);
                }
                rest.push(forget(stream));
            }
            Some(()) = rest.next() => {}
        }
    }
}

/// Reads the type of a stream, and what follows if that is SETTINGS. Tells
/// whether they are good, or `None` if this is another stream.
async fn begin(mut stream: RecvStream) -> (Option<bool>, RecvStream) {
    let settings = match Settings::read(&mut stream).await {
        Ok(_) => Some(true),
        // Read as far as the type and not further.
        Err(SettingsError::UnexpectedStreamType(_)) => None,
        // A stream may also end before it says what it is.
        Err(SettingsError::UnexpectedEnd) => None,
        Err(_) => Some(false),
    };
    (settings, stream)
}

/// Reads a stream to its end.
async fn forget(mut stream: RecvStream) {
    while let Ok(Some(_)) = stream.read_chunk(usize::MAX, true).await {}
}

/// A client that asks for a session and waits for the answer. Dropping it closes
/// the connection.
pub(crate) struct Asking {
    line: Line,
    path: String,
    origin: Option<String>,
    host: String,
    answer: SendStream,
    request: RecvStream,
}

impl Asking {
    async fn wait(mut line: Line) -> Option<Self> {
        // No request may be answered before SETTINGS have come.
        line.greet().await?;
        let quic = line.quic.clone();
        let asked = async {
            let (answer, mut request) = quic.accept_bi().await.ok()?;
            let asked = ConnectRequest::read(&mut request).await.ok()?;
            Some((asked, answer, request))
        };
        let (asked, answer, request) = tokio::select! {
            asked = asked => asked?,
            () = line.read_others() => return None,
        };
        let query = asked.url.query().map(|query| format!("?{query}"));
        let origin = asked.headers.get("origin");
        Some(Self {
            path: format!("{}{}", asked.url.path(), query.unwrap_or_default()),
            origin: origin.and_then(|value| Some(value.to_str().ok()?.to_owned())),
            host: asked.url.authority().to_owned(),
            line,
            answer,
            request,
        })
    }

    /// The path with its query.
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn origin(&self) -> Option<&str> {
        self.origin.as_deref()
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    /// Begins the session. Its number is that of the stream of the request.
    pub async fn accept(mut self) -> io::Result<Accepted> {
        respond(&mut self.answer, StatusCode::OK).await?;
        let id = VarInt::from(self.answer.id()).into_inner();
        self.line.quic.set_receive_window(WINDOW.into());
        self.line.held.push(self.answer);
        Ok(Accepted {
            line: self.line,
            id,
            request: self.request,
        })
    }

    /// Refuses with an HTTP status, and waits until the client has it.
    pub async fn refuse(mut self, forbidden: bool) {
        let status = if forbidden {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::NOT_FOUND
        };
        if respond(&mut self.answer, status).await.is_ok() && self.answer.finish().is_ok() {
            let _ = self.answer.stopped().await;
        }
    }
}

async fn respond(answer: &mut SendStream, status: StatusCode) -> io::Result<()> {
    let mut bytes = Vec::new();
    ConnectResponse::new(status)
        .encode(&mut bytes)
        .map_err(io::Error::other)?;
    answer.write_all(&bytes).await.map_err(io::Error::from)
}

/// A session that has begun.
pub(crate) struct Accepted {
    pub line: Line,
    /// The number of its request stream.
    pub id: u64,
    /// What the client says on that stream. Its end is the end of the session.
    pub request: RecvStream,
}

/// Waits for the end of a stream that has nothing to say here. A capsule with a
/// code may come before the end. Not every client sends one, so the protocol
/// has a Close frame, and only that counts.
pub(crate) async fn until_end(stream: RecvStream) {
    forget(stream).await;
}

/// Opens a stream of a session from this side.
pub(crate) async fn open_stream(
    quic: &Connection,
    session: u64,
) -> Option<(SendStream, RecvStream)> {
    let (mut send, recv) = quic.open_bi().await.ok()?;
    let mut start = Vec::new();
    Frame::WEBTRANSPORT.encode(&mut start);
    start.extend_from_slice(&varint(session));
    send.write_all(&start).await.ok()?;
    Some((send, recv))
}

/// What stands before every datagram of a session (RFC 9297): the number of its
/// request stream, divided by four.
pub(crate) fn datagram_start(session: u64) -> Vec<u8> {
    varint(session / 4)
}

/// Takes that number off a datagram. `None` if it is not for this session.
pub(crate) fn for_session(mut datagram: Bytes, start: &[u8]) -> Option<Bytes> {
    // The number may be written in more bytes than it needs.
    let length = 1 << (datagram.first()? >> 6);
    if datagram.len() < length {
        return None;
    }
    let written = datagram.split_to(length);
    (number(&written) == number(start)).then_some(datagram)
}

fn number(written: &[u8]) -> u64 {
    let first = u64::from(written[0] & 0x3f);
    let rest = &written[1..];
    rest.iter().fold(first, |n, byte| n << 8 | u64::from(*byte))
}

/// The variable-length form of a number in QUIC (RFC 9000, 16).
fn varint(number: u64) -> Vec<u8> {
    match number {
        0..=0x3f => vec![number as u8],
        0x40..=0x3fff => (number as u16 | 0x4000).to_be_bytes().to_vec(),
        0x4000..=0x3fff_ffff => (number as u32 | 0x8000_0000).to_be_bytes().to_vec(),
        _ => (number | 0xc000_0000_0000_0000).to_be_bytes().to_vec(),
    }
}

/// Waits until QUIC has forgotten all connections, but not longer than this.
pub(crate) async fn until_gone(endpoint: &quinn::Endpoint, longest: Duration) {
    let _ = tokio::time::timeout(longest, endpoint.wait_idle()).await;
    endpoint.close(REJECTED, b"");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l1_the_number_before_a_datagram_has_the_form_of_quic() {
        assert_eq!(datagram_start(0), [0]);
        assert_eq!(datagram_start(4 * 63), [63]);
        assert_eq!(datagram_start(4 * 64), [0x40, 64]);
        assert_eq!(datagram_start(4 * 16_384), [0x80, 0, 0x40, 0]);
        assert_eq!(varint(1 << 30), [0xc0, 0, 0, 0, 0x40, 0, 0, 0]);
    }

    #[test]
    fn e3_a_datagram_is_taken_only_for_its_session() {
        let take = |bytes: &'static [u8], id| for_session(bytes.into(), &datagram_start(id));
        assert_eq!(take(&[0, 7, 8], 0), Some(Bytes::from_static(&[7, 8])));
        assert_eq!(take(&[0], 0), Some(Bytes::new()));
        assert_eq!(take(&[0x40, 0, 7], 0), Some(Bytes::from_static(&[7])));
        assert_eq!(take(&[0x40, 64, 7], 256), Some(Bytes::from_static(&[7])));
        assert_eq!(take(&[1, 7], 0), None);
        for short in [&[][..], &[0x40], &[0x80, 0, 0], &[0xc0, 0, 0, 0, 0, 0, 0]] {
            assert_eq!(take(short, 0), None);
        }
    }

    /// A handle outside the line keeps a connection alive, as every stream and
    /// the session of a program do. The line has to end it all the same.
    #[tokio::test]
    async fn e3_dropping_a_line_closes_whoever_still_holds_the_connection() {
        let (certificate, hash) = crate::Certificate::for_this_computer().unwrap();
        let (rules, here) = (Rules::default(), ([127, 0, 0, 1], 0).into());
        let (server, _tcp) = crate::websocket::bind_both(here, &certificate, &rules).unwrap();
        let url = format!("https://{}/bt1/zone", server.endpoint.local_addr().unwrap());
        let config = wtransport::ClientConfig::builder()
            .with_bind_default()
            .with_server_certificate_hashes([wtransport::tls::Sha256Digest::new(hash)])
            .build();
        let client = wtransport::Endpoint::client(config).unwrap();
        let answered = tokio::spawn(async move { client.connect(url).await.is_ok() });

        let door = Door::new(&rules);
        let incoming = server.endpoint.accept().await.unwrap();
        let from = incoming.remote_address().ip();
        let asking = handshake(incoming, &server.config, &rules, &door, from).await;
        let asking = asking.unwrap();
        let held = asking.line.quic.clone();
        assert!(held.close_reason().is_none());
        drop(asking);
        assert!(held.close_reason().is_some());
        let time = Duration::from_secs(20);
        let answered = tokio::time::timeout(time, answered).await;
        assert!(!answered.expect("the client waits for ever").unwrap());
    }
}
