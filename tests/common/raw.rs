//! A client that speaks QUIC and writes HTTP/3 by hand, so that it can stop at
//! any byte. Only what the server must bear from such a client is tested with it.

use super::{PAGE, Trust};
use quinn::{Connection, Endpoint, RecvStream, SendStream, VarInt};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

/// Where a client stops, and with what it tries to hold its connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// QUIC and TLS, and then not a word.
    Silent,
    /// The first half of a varint on a one-way stream.
    HalfControl,
    /// SETTINGS that announce more than comes.
    HalfSettings,
    /// SETTINGS, and no request.
    NoRequest,
    /// SETTINGS, and the first byte of a type on every stream there is.
    HalfTypes,
    /// The streams of QPACK, a reserved one and an unknown one, all left open.
    OtherStreams,
    /// A request whose header never ends.
    HalfRequest,
    /// Streams that are open only because a later one is.
    Unopened,
    /// A whole request, but for something that is not a WebTransport.
    WrongRequest,
    /// A session asked for by a page that may not have one.
    Foreign,
    /// A path that is not one of the protocol.
    NoSuchPath,
    /// A server that there is not, which is told with a farewell.
    NoSuchServer,
    /// A session that begins although its request and SETTINGS come in pieces.
    Split,
    /// A session that begins, and ends with a goodbye.
    Goodbye,
    /// A session that begins, and ends because of what the client sends.
    Broken,
}

pub const WAYS: [Way; 14] = [
    Way::Silent,
    Way::HalfControl,
    Way::HalfSettings,
    Way::NoRequest,
    Way::HalfTypes,
    Way::OtherStreams,
    Way::HalfRequest,
    Way::Unopened,
    Way::WrongRequest,
    Way::Foreign,
    Way::NoSuchPath,
    Way::NoSuchServer,
    Way::Goodbye,
    Way::Broken,
];

/// Opens a socket at this address, which can carry any number of connections.
pub fn socket(from: Ipv4Addr, trust: &Trust) -> Endpoint {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut roots = rustls::RootCertStore::empty();
    roots.add(trust.der().to_vec().into()).unwrap();
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    tls.alpn_protocols = vec![b"h3".to_vec()];
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap();
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(Duration::from_millis(500)));
    config.transport_config(Arc::new(transport));
    let mut endpoint = Endpoint::client((from, 0).into()).unwrap();
    endpoint.set_default_client_config(config);
    endpoint
}

/// A connection, and the streams that must not end by themselves.
pub struct Raw {
    pub quic: Connection,
    streams: Vec<(SendStream, Option<RecvStream>)>,
}

impl Raw {
    pub async fn connect(from: &Endpoint, at: SocketAddr) -> Result<Self, String> {
        let connecting = from.connect(at, "localhost").map_err(|e| e.to_string())?;
        let quic = connecting.await.map_err(|error| error.to_string())?;
        let streams = Vec::new();
        Ok(Self { quic, streams })
    }

    /// Opens a one-way stream that begins with these bytes, if one is allowed.
    pub async fn one_way(&mut self, bytes: &[u8]) {
        let open = tokio::time::timeout(Duration::from_millis(200), self.quic.open_uni());
        if let Ok(Ok(mut stream)) = open.await {
            let _ = stream.write_all(bytes).await;
            self.streams.push((stream, None));
        }
    }

    /// The same for a stream with two directions.
    pub async fn both_ways(&mut self, bytes: &[u8]) {
        let open = tokio::time::timeout(Duration::from_millis(200), self.quic.open_bi());
        if let Ok(Ok((mut stream, answer))) = open.await {
            let _ = stream.write_all(bytes).await;
            self.streams.push((stream, Some(answer)));
        }
    }

    /// Asks for a session, and waits for the beginning of the server's stream.
    async fn session(&mut self) -> Result<(), String> {
        self.both_ways(&request("/bt1/zone", "webtransport", PAGE))
            .await;
        let (send, mut recv) = self.quic.accept_bi().await.map_err(|e| e.to_string())?;
        let mut first = [0; 1];
        recv.read_exact(&mut first)
            .await
            .map_err(|e| e.to_string())?;
        self.streams.push((send, Some(recv)));
        Ok(())
    }

    /// Goes this way, and stops where it stops.
    pub async fn go(from: &Endpoint, at: SocketAddr, way: Way) -> Result<Self, String> {
        let mut raw = Self::connect(from, at).await?;
        match way {
            Way::Silent => {}
            Way::HalfControl => raw.one_way(&[0x40]).await,
            Way::HalfSettings => raw.one_way(&[0, 4, 0x20, 0x33]).await,
            Way::Split => {
                let whole = settings();
                raw.one_way(&whole[..5]).await;
                raw.pause().await;
                // Something else happens in the middle.
                raw.one_way(&[2]).await;
                raw.pause().await;
                raw.streams[0]
                    .0
                    .write_all(&whole[5..])
                    .await
                    .map_err(|e| e.to_string())?;
            }
            Way::Unopened => {
                for _ in 0..3 {
                    raw.one_way(&[]).await;
                }
                raw.one_way(&settings()).await;
            }
            _ => raw.one_way(&settings()).await,
        }
        match way {
            Way::HalfTypes => {
                raw.both_ways(&[0x40]).await;
                raw.incomplete().await;
            }
            Way::OtherStreams => {
                for kind in [&[2][..], &[3], &[0x21, 7], &[0x40, 0x99, 1, 2]] {
                    raw.one_way(kind).await;
                }
            }
            Way::HalfRequest => {
                let whole = request("/bt1/zone", "webtransport", PAGE);
                raw.both_ways(&whole[..whole.len() / 2]).await;
                raw.incomplete().await;
            }
            Way::WrongRequest => {
                raw.incomplete().await;
                raw.both_ways(&request("/bt1/zone", "websocket", PAGE))
                    .await;
            }
            Way::Foreign => {
                raw.incomplete().await;
                let foreign = "https://other.example";
                raw.both_ways(&request("/bt1/zone", "webtransport", foreign))
                    .await;
            }
            Way::NoSuchPath => {
                raw.incomplete().await;
                raw.both_ways(&request("/other", "webtransport", PAGE))
                    .await;
            }
            Way::NoSuchServer => {
                raw.incomplete().await;
                raw.both_ways(&request("/bt1/no", "webtransport", PAGE))
                    .await;
            }
            Way::Split => {
                raw.session().await?;
                raw.close();
            }
            Way::Goodbye => {
                raw.incomplete().await;
                raw.session().await?;
                let frame = [0, 0, 0, 3, 5, 0x0f, 0xa0];
                raw.last()
                    .write_all(&frame)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            Way::Broken => {
                raw.incomplete().await;
                raw.session().await?;
                let frame = [0xff; 4];
                raw.last()
                    .write_all(&frame)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            _ => {}
        }
        Ok(raw)
    }

    /// One-way streams that say half of what they are.
    async fn incomplete(&mut self) {
        for _ in 0..4 {
            self.one_way(&[0x40, 0x54, 0x40]).await;
        }
        self.one_way(&[0x40]).await;
    }

    /// So that what follows travels in another packet.
    async fn pause(&self) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    /// Waits until the server has nothing more to say on its stream, and returns
    /// what it said.
    pub async fn whole_stream(&mut self) -> Vec<u8> {
        let (send, mut recv) = self.quic.accept_bi().await.unwrap();
        let bytes = recv.read_to_end(10_000).await.unwrap();
        self.streams.push((send, Some(recv)));
        bytes
    }

    /// Whether the server has stopped reading the request, or this stream of
    /// its own. To a browser that is the end of the session.
    pub async fn is_stopped(&mut self) -> bool {
        for (send, _) in &self.streams {
            let stopped = tokio::time::timeout(Duration::from_millis(1), send.stopped());
            if stopped.await.is_ok_and(|end| !matches!(end, Ok(None))) {
                return true;
            }
        }
        false
    }

    /// Finishes its half of the server's stream.
    pub fn finish(&mut self) {
        self.last().finish().unwrap();
    }

    fn last(&mut self) -> &mut SendStream {
        &mut self.streams.last_mut().unwrap().0
    }

    pub fn is_open(&self) -> bool {
        self.quic.close_reason().is_none()
    }

    pub fn close(&self) {
        self.quic.close(VarInt::from_u32(0x100), b"");
    }
}

fn varint(value: u32) -> Vec<u8> {
    match value {
        0..=0x3f => vec![value as u8],
        0x40..=0x3fff => (value as u16 | 0x4000).to_be_bytes().to_vec(),
        _ => (value | 0x8000_0000).to_be_bytes().to_vec(),
    }
}

/// The control stream with SETTINGS: datagrams, and WebTransport as the drafts
/// from 2 on name it.
pub fn settings() -> Vec<u8> {
    let mut all = Vec::new();
    for name in [0x8, 0x33, 0x2b60_3742] {
        all.extend(varint(name));
        all.push(1);
    }
    [vec![0, 4, all.len() as u8], all].concat()
}

/// A CONNECT request in a HEADERS frame, all of it literal (RFC 9204, 4.5.6).
pub fn request(path: &str, protocol: &str, origin: &str) -> Vec<u8> {
    let mut block = vec![0, 0];
    for (name, value) in [
        (":method", "CONNECT"),
        (":scheme", "https"),
        (":authority", "localhost"),
        (":path", path),
        (":protocol", protocol),
        ("origin", origin),
    ] {
        // Three bits for the length of the name, seven for that of the value.
        match name.len() {
            short @ 0..7 => block.push(0x20 | short as u8),
            long => block.extend([0x27, long as u8 - 7]),
        }
        block.extend(name.bytes());
        block.push(value.len() as u8);
        block.extend(value.bytes());
    }
    let length = varint(block.len() as u32);
    [vec![1], length, block].concat()
}
