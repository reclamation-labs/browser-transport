//! Carries packets between one browser and one UDP server.

use super::admission::Bucket;
use super::announce::Who;
use super::numbers::Cause;
use super::settings::Limits;
use super::{Gateway, log};
use browser_transport::{Closed, Code, SendError, Session, Transport};
use bytes::Bytes;
use std::cell::RefCell;
use std::io::{Error, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

/// How often the gateway repeats who is behind a socket.
const REPEAT: u32 = 10;

/// Opens the socket of one session: its own port, bound to one server.
async fn open(server: SocketAddr) -> std::io::Result<UdpSocket> {
    let from: IpAddr = match server.ip() {
        near if near.is_loopback() => near,
        IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let socket = UdpSocket::bind((from, 0)).await?;
    // From here on the system drops what comes from any other address.
    socket.connect(server).await?;
    Ok(socket)
}

/// How long the last messages of a browser that has left may take. What has
/// arrived is limited by the queue of the session.
const LAST_WORDS: Duration = Duration::from_secs(5);

/// Runs until the session is over, and says how it ended.
pub async fn run(
    session: &Session,
    name: &str,
    query: Option<&str>,
    server: SocketAddr,
    gateway: &Gateway,
) -> Closed {
    let socket = match open(server).await {
        Ok(socket) => socket,
        Err(error) => {
            log(&format!("no socket for a session: {error}"));
            session.close(Code::FULL, "the gateway has no socket left");
            return session.closed().await;
        }
    };
    let who = socket.local_addr().ok().map(|socket| Who {
        name,
        socket,
        player: session.remote_address(),
        query,
    });
    let announce = gateway.announcer().zip(who.as_ref());
    if let Some((announcer, who)) = announce {
        announcer.open(who);
    }

    let gone = Mutex::new(Gone::new(gateway.settings.limits.server_gone));
    let mut dropped = Dropped::default();
    let watch = async {
        let mut every = tokio::time::interval(Duration::from_secs(1));
        let mut ticks = 0;
        loop {
            every.tick().await;
            ticks += 1;
            dropped.count(session, gateway);
            if let Some((announcer, who)) = announce.filter(|_| ticks % REPEAT == 0) {
                announcer.open(who);
            }
        }
    };
    let up = to_server(session, &socket, gateway, &gone);
    tokio::pin!(up);
    let all_sent = tokio::select! {
        () = &mut up => true,
        _ = session.closed() => false,
        () = to_browser(session, &socket, gateway, &gone) => false,
        () = watch => false,
    };
    let end = session.closed().await;
    // What the browser sent before it left was promised to arrive.
    if !all_sent && !matches!(end, Closed::Here(..)) {
        let _ = tokio::time::timeout(LAST_WORDS, up).await;
    }
    dropped.count(session, gateway);
    if let Some((announcer, who)) = announce {
        announcer.close(who);
    }
    end
}

/// The server is reported as gone for too long.
struct ServerGone;

/// Returns when the session is over and everything that arrived is sent, or
/// when it has closed the session because the server is gone.
async fn to_server(session: &Session, socket: &UdpSocket, gateway: &Gateway, gone: &Mutex<Gone>) {
    let allowance = Mutex::new(Allowance::new(&gateway.settings.limits));
    // Side by side, so that a message that waits holds up no packet.
    let both = tokio::try_join!(
        packets_to_server(session, socket, gateway, gone, &allowance),
        messages_to_server(session, socket, gateway, gone, &allowance),
    );
    if both.is_err() {
        session.close(Code::SERVER_GONE, "the game server does not answer");
    }
}

async fn packets_to_server(
    session: &Session,
    socket: &UdpSocket,
    gateway: &Gateway,
    gone: &Mutex<Gone>,
    allowance: &Mutex<Allowance>,
) -> Result<(), ServerGone> {
    while let Some(data) = session.recv_packet().await {
        if lock(allowance).packet(data.len(), Instant::now()) {
            forward(socket, &data, gateway, gone).await?;
        } else {
            gateway.numbers.dropped(Cause::Speed, 1);
        }
    }
    Ok(())
}

async fn messages_to_server(
    session: &Session,
    socket: &UdpSocket,
    gateway: &Gateway,
    gone: &Mutex<Gone>,
    allowance: &Mutex<Allowance>,
) -> Result<(), ServerGone> {
    while let Some(data) = session.recv_message().await {
        loop {
            let wait = lock(allowance).message(data.len(), Instant::now());
            let Some(wait) = wait else { break };
            tokio::time::sleep(wait).await;
        }
        forward(socket, &data, gateway, gone).await?;
    }
    Ok(())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What one browser may send: packets and bytes a second. Packets above it are
/// dropped. A message waits, and leaves a quarter of the allowance to packets.
struct Allowance {
    packets: Bucket,
    bytes: Bucket,
    kept_packets: f64,
    kept_bytes: f64,
}

/// The largest content of a UDP packet over IPv4, and so of a message.
pub const LARGEST_UDP: u16 = 65_507;

impl Allowance {
    fn new(limits: &Limits) -> Self {
        let now = Instant::now();
        let (packets, bytes) = (
            f64::from(limits.packets_per_second),
            f64::from(limits.bytes_per_second),
        );
        Self {
            packets: Bucket::new(packets, packets, now),
            bytes: Bucket::new(bytes, bytes, now),
            // Never so much that the largest message could not pass.
            kept_packets: (packets / 4.0).min(packets - 1.0),
            kept_bytes: (bytes / 4.0).min(bytes - f64::from(LARGEST_UDP)),
        }
    }

    fn packet(&mut self, size: usize, now: Instant) -> bool {
        let size = size as f64;
        let fits = self.packets.has(1.0, now) && self.bytes.has(size, now);
        if fits {
            self.packets.take(1.0);
            self.bytes.take(size);
        }
        fits
    }

    /// Takes a message, or says how long to wait before asking again.
    fn message(&mut self, size: usize, now: Instant) -> Option<Duration> {
        let size = size as f64;
        let (packets, bytes) = (1.0 + self.kept_packets, size + self.kept_bytes);
        if self.packets.has(packets, now) & self.bytes.has(bytes, now) {
            self.packets.take(1.0);
            self.bytes.take(size);
            return None;
        }
        let wait = self.packets.wait(packets).max(self.bytes.wait(bytes));
        Some(wait.max(Duration::from_millis(1)))
    }
}

async fn forward(
    socket: &UdpSocket,
    data: &Bytes,
    gateway: &Gateway,
    gone: &Mutex<Gone>,
) -> Result<(), ServerGone> {
    // The system may answer with the fate of an earlier packet instead of
    // sending this one. The report is then used up, so a second try goes out.
    for _ in 0..2 {
        match socket.send(data).await {
            Ok(_) => {
                gateway.numbers.to_server(data.len());
                return Ok(());
            }
            Err(error) if is_unreachable(&error) => {
                if lock(gone).reported(Instant::now()) {
                    return Err(ServerGone);
                }
            }
            Err(_) => break,
        }
    }
    gateway.numbers.dropped(Cause::Socket, 1);
    Ok(())
}

thread_local! {
    /// One buffer for each thread, not for each session. UDP packets have no
    /// more than 65,507 bytes.
    static BUFFER: RefCell<Vec<u8>> = RefCell::new(vec![0; 65_536]);
}

async fn to_browser(session: &Session, socket: &UdpSocket, gateway: &Gateway, gone: &Mutex<Gone>) {
    loop {
        if socket.readable().await.is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        // A few at once, then others get their turn.
        for _ in 0..32 {
            let received = BUFFER.with_borrow_mut(|buffer| {
                socket
                    .try_recv(buffer)
                    .map(|size| Bytes::copy_from_slice(&buffer[..size]))
            });
            match received {
                Ok(packet) => {
                    lock(gone).answered();
                    let size = packet.len();
                    match session.send(packet) {
                        Ok(()) => gateway.numbers.to_browser(size),
                        Err(SendError::TooLarge(_)) => gateway.numbers.dropped(Cause::Size, 1),
                        Err(SendError::Full) => gateway.numbers.dropped(Cause::Stream, 1),
                        Err(SendError::Closed) => return,
                    }
                }
                Err(error) if is_unreachable(&error) => {
                    if lock(gone).reported(Instant::now()) {
                        let reason = "the game server does not answer";
                        return session.close(Code::SERVER_GONE, reason);
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(_) => {
                    gateway.numbers.dropped(Cause::Socket, 1);
                    break;
                }
            }
        }
        tokio::task::yield_now().await;
    }
}

/// The system reports that nobody listens on the server's port. On Linux that
/// is "refused", on Windows "reset". The socket stays usable.
fn is_unreachable(error: &Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::ConnectionRefused | ErrorKind::ConnectionReset
    )
}

/// Decides when a server that is reported as unreachable counts as gone.
struct Gone {
    patience: Duration,
    /// The first and the last report without an answer between them.
    reports: Option<(Instant, Instant)>,
}

impl Gone {
    fn new(patience: Duration) -> Self {
        Self {
            patience,
            reports: None,
        }
    }

    fn answered(&mut self) {
        self.reports = None;
    }

    fn reported(&mut self, now: Instant) -> bool {
        let first = match self.reports {
            Some((first, last)) if now.duration_since(last) <= self.patience => first,
            _ => now,
        };
        self.reports = Some((first, now));
        now.duration_since(first) >= self.patience
    }
}

/// Carries what a session counted over to the numbers of the gateway.
#[derive(Default)]
struct Dropped {
    outgoing: u64,
    incoming: u64,
}

impl Dropped {
    fn count(&mut self, session: &Session, gateway: &Gateway) {
        let now = session.quality();
        let numbers = &gateway.numbers;
        numbers.dropped(Cause::SlowBrowser, now.dropped_outgoing - self.outgoing);
        numbers.dropped(Cause::Flood, now.dropped_incoming - self.incoming);
        self.outgoing = now.dropped_outgoing;
        self.incoming = now.dropped_incoming;
    }
}

/// The end of a session in words, without what the browser wrote.
pub fn describe(end: &Closed) -> String {
    match end {
        Closed::Here(code, reason) => format!("{} {reason}", code.0),
        Closed::There(code, _) => format!("{} by the browser", code.0),
        Closed::Lost(why) => format!("lost, {why}"),
    }
}

/// The place of a transport in the lists of numbers.
pub fn index(transport: Transport) -> usize {
    match transport {
        Transport::WebTransport => 0,
        Transport::WebSocket => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g8_a_message_waits_and_leaves_room_for_packets() {
        let limits = Limits::default();
        let start = Instant::now();
        let mut allowance = Allowance::new(&limits);
        assert_eq!(allowance.message(60_000, start), None);
        let wait = allowance.message(60_000, start).unwrap();
        assert!(wait > Duration::from_millis(100) && wait < Duration::from_secs(1));
        // Packets go on at the same moment, a quarter of a second's worth.
        assert!((0..32).all(|_| allowance.packet(1000, start)));
        assert_eq!(
            allowance.message(60_000, start + Duration::from_secs(1)),
            None
        );

        // With the smallest settings the largest message still passes.
        let mut small = Allowance::new(&Limits {
            packets_per_second: 1,
            bytes_per_second: 70_000,
            ..limits
        });
        assert_eq!(small.message(LARGEST_UDP.into(), start), None);
        let later = start + Duration::from_secs(1);
        assert_eq!(small.message(LARGEST_UDP.into(), later), None);
    }

    #[test]
    fn g11_a_server_is_gone_after_its_patience_and_not_at_the_first_report() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut gone = Gone::new(Duration::from_secs(10));
        assert!(!gone.reported(at(0)));
        assert!(!gone.reported(at(5)));
        assert!(!gone.reported(at(9)));
        assert!(gone.reported(at(10)));

        gone.answered();
        assert!(!gone.reported(at(11)), "an answer begins a new count");
        assert!(
            !gone.reported(at(60)),
            "and so does a long time without reports"
        );
        assert!(!gone.reported(at(69)));
        assert!(gone.reported(at(70)));
    }
}
