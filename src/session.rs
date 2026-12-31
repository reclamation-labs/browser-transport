//! One browser, whichever transport it uses.

use crate::frame::{Code, Frame, Limits, shorten};
use crate::queue::{PacketQueue, QueueLimits};
use bytes::Bytes;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, Semaphore, watch};

/// How a browser is connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Transport {
    /// Datagrams and a stream over HTTP/3. A lost packet delays no other.
    WebTransport,
    /// The fallback over TCP. A lost packet holds up everything behind it.
    WebSocket,
}

impl Transport {
    /// The name as it appears in numbers and logs.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::WebTransport => "webtransport",
            Self::WebSocket => "websocket",
        }
    }
}

/// The limits of one session. The defaults suit a game server.
#[derive(Clone, Copy, Debug)]
pub struct SessionLimits {
    /// Packets waiting to leave for the browser.
    pub outgoing: QueueLimits,
    /// Packets waiting for [`Session::recv`].
    pub incoming: QueueLimits,
    /// Messages waiting for [`Session::recv`]. More than that wait at the browser.
    pub incoming_messages: usize,
    /// Bytes of messages and large packets waiting to leave.
    pub reliable_bytes: usize,
    /// The largest message, at most half of `reliable_bytes`. The default is
    /// what fits into one UDP packet.
    pub largest_message: usize,
    /// The largest packet that may travel as a frame.
    pub largest_packet: u16,
    /// Whether a packet too large for a datagram may take the stream.
    pub large_packets: bool,
    /// Ends the session with [`Code::IDLE`] when neither a packet nor a message
    /// nor an Alive frame came for this long. Told to the browser, whose client
    /// then says that it is alive. `None` never does.
    pub idle: Option<Duration>,
}

impl SessionLimits {
    /// The largest frame that is read, its type included. Never less than a
    /// kilobyte, so that frames of a later version can be skipped.
    pub(crate) fn largest_frame(&self) -> usize {
        1 + self
            .largest_message
            .max(self.largest_packet.into())
            .max(1024)
    }
}

impl Default for SessionLimits {
    fn default() -> Self {
        Self {
            outgoing: QueueLimits {
                packets: 64,
                bytes: 64 * 1024,
                age: Duration::from_millis(250),
            },
            incoming: QueueLimits {
                packets: 64,
                bytes: 64 * 1024,
                age: Duration::from_secs(1),
            },
            incoming_messages: 16,
            reliable_bytes: 256 * 1024,
            largest_message: 65_507,
            largest_packet: 1400,
            large_packets: true,
            idle: None,
        }
    }
}

/// What a browser sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Incoming {
    /// May have been lost, repeated or overtaken on its way.
    Packet(Bytes),
    /// Arrives, and in order with other messages.
    Message(Bytes),
}

/// Why something was not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendError {
    /// Larger than this session can carry. Holds the largest size.
    TooLarge(usize),
    /// The queue for reliable data is full.
    Full,
    /// The session has ended.
    Closed,
}

impl std::fmt::Display for SendError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge(largest) => write!(out, "larger than the {largest} bytes allowed"),
            Self::Full => out.write_str("the queue for reliable data is full"),
            Self::Closed => out.write_str("the session has ended"),
        }
    }
}

impl std::error::Error for SendError {}

/// How a session ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Closed {
    /// This side closed it.
    Here(Code, String),
    /// The browser closed it.
    There(Code, String),
    /// The connection broke or fell silent. The text is one of a few fixed
    /// ones, never something the other side wrote.
    Lost(&'static str),
}

/// How good a connection is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quality {
    /// The time to the browser and back. `None` until it is measured.
    pub round_trip: Option<Duration>,
    /// The share of QUIC packets to the browser that were lost, from 0 to 1.
    /// `None` on WebSocket, where TCP hides it. The other direction is unknown.
    pub loss: Option<f64>,
    /// The largest packet that can go as a datagram now. 0 on WebSocket.
    pub largest_datagram: usize,
    /// The largest packet that [`Session::send`] takes now.
    pub largest_packet: usize,
    /// Packets to the browser that were dropped here because they were too many or too old.
    pub dropped_outgoing: u64,
    /// Packets from the browser that were dropped here because nobody called [`Session::recv`].
    pub dropped_incoming: u64,
}

/// One connected browser. Clones are the same session.
/// When the last one is dropped, the session is closed with [`Code::DONE`].
#[derive(Clone)]
pub struct Session {
    shared: Arc<Shared>,
    _last: Arc<CloseOnDrop>,
}

struct CloseOnDrop(Arc<Shared>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close(Code::DONE, "");
    }
}

impl std::fmt::Debug for Session {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "Session({})", self.shared.transport.name())
    }
}

impl Session {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        Self {
            _last: Arc::new(CloseOnDrop(shared.clone())),
            shared,
        }
    }

    /// Which transport the browser uses.
    #[must_use]
    pub fn transport(&self) -> Transport {
        self.shared.transport
    }

    /// The address the session came from.
    #[must_use]
    pub fn remote_address(&self) -> SocketAddr {
        self.shared.remote
    }

    /// Waits for the next packet or message, in the order of arrival.
    /// Returns `None` when the session has ended and everything was read: what
    /// had arrived before the end can still be read after it.
    /// Meant for one reader at a time.
    pub async fn recv(&self) -> Option<Incoming> {
        self.receive(Shared::take_incoming).await
    }

    /// Like [`Session::recv`], but only packets. Together with
    /// [`Session::recv_message`] in another task, a message that takes long to
    /// handle holds up no packet.
    pub async fn recv_packet(&self) -> Option<Bytes> {
        self.receive(Shared::take_packet).await
    }

    /// Like [`Session::recv`], but only messages.
    pub async fn recv_message(&self) -> Option<Bytes> {
        self.receive(Shared::take_message).await
    }

    async fn receive<T>(&self, take: impl Fn(&Shared) -> Option<T>) -> Option<T> {
        let mut end = self.shared.end.subscribe();
        loop {
            // Registered before looking, so nothing that comes between is missed.
            let filled = self.shared.inbox_filled.notified();
            tokio::pin!(filled);
            filled.as_mut().enable();
            let ended = end.borrow_and_update().is_some();
            if let Some(next) = take(&self.shared) {
                return Some(next);
            }
            if ended {
                return None;
            }
            tokio::select! {
                () = filled => {}
                _ = end.changed() => {}
            }
        }
    }

    /// Sends a packet. It may be lost.
    ///
    /// Never waits: if the browser is slow, older packets are dropped. A packet
    /// too large for a datagram takes the reliable stream if that is allowed.
    ///
    /// # Errors
    ///
    /// If the packet is too large, if it is large and the stream is behind, or
    /// if the session has ended. Success means that it was queued. Once anybody
    /// has seen the end, for example with [`Session::closed`], every way of
    /// sending returns [`SendError::Closed`].
    pub fn send(&self, packet: impl Into<Bytes>) -> Result<(), SendError> {
        self.shared.send(packet.into())
    }

    /// Sends a message. It arrives, in order, unless the session ends.
    /// Waits while the queue is full.
    ///
    /// # Errors
    ///
    /// If the message is too large or the session has ended.
    pub async fn send_message(&self, message: impl Into<Bytes>) -> Result<(), SendError> {
        let message = message.into();
        let cost = self.shared.cost_of_message(&message)?;
        let mut end = self.shared.end.subscribe();
        let permit = tokio::select! {
            permit = self.shared.budget.acquire_many(cost) => permit,
            _ = end.wait_for(Option::is_some) => return Err(SendError::Closed),
        };
        permit.map_err(|_| SendError::Closed)?.forget();
        self.shared.push_reliable(Frame::Message(message), cost)
    }

    /// Like [`Session::send_message`], but never waits.
    ///
    /// # Errors
    ///
    /// Also if the queue is full.
    pub fn try_send_message(&self, message: impl Into<Bytes>) -> Result<(), SendError> {
        let message = message.into();
        let cost = self.shared.cost_of_message(&message)?;
        self.shared
            .budget
            .try_acquire_many(cost)
            .map_err(|_| self.shared.full_or_closed())?
            .forget();
        self.shared.push_reliable(Frame::Message(message), cost)
    }

    /// Ends the session and tells the browser why. Messages sent before still
    /// arrive if that takes no longer than two seconds. The reason is cut at
    /// 120 bytes. Only the first call counts.
    pub fn close(&self, code: Code, reason: &str) {
        self.shared.close(code, reason);
    }

    /// Waits for the end of the session.
    pub async fn closed(&self) -> Closed {
        let mut end = self.shared.end.subscribe();
        let ended = end.wait_for(Option::is_some).await;
        ended
            .ok()
            .and_then(|end| end.clone())
            .unwrap_or(Closed::Lost(BROKE))
    }

    /// How good the connection is at the moment.
    #[must_use]
    pub fn quality(&self) -> Quality {
        let shared = &self.shared;
        let (round_trip, loss) = match &shared.connection {
            Some(connection) => {
                let path = connection.stats().path;
                let share = path.lost_packets as f64 / path.sent_packets.max(1) as f64;
                (Some(connection.rtt()), Some(share))
            }
            None => {
                let micros = shared.round_trip_micros.load(Relaxed);
                let measured = micros > 0;
                (measured.then(|| Duration::from_micros(micros)), None)
            }
        };
        let largest_datagram = shared.largest_datagram.load(Relaxed);
        Quality {
            round_trip,
            loss,
            largest_datagram: largest_datagram.into(),
            largest_packet: largest_datagram.max(shared.largest_framed_packet()).into(),
            dropped_outgoing: shared.dropped_outgoing.load(Relaxed),
            dropped_incoming: shared.dropped_incoming.load(Relaxed),
        }
    }
}

/// What is said when a connection ends without a word.
pub(crate) const BROKE: &str = "the connection broke";
pub(crate) const SILENT: &str = "the connection fell silent";

/// Each reliable frame costs its size and this much for being one.
const FRAME_COST: usize = 64;

struct Inbox {
    packets: PacketQueue,
    messages: VecDeque<(Instant, Bytes)>,
}

/// The state that the program's side and the transport's task share.
pub(crate) struct Shared {
    pub transport: Transport,
    pub remote: SocketAddr,
    pub limits: SessionLimits,
    pub connection: Option<quinn::Connection>,
    pub largest_datagram: AtomicU16,
    pub round_trip_micros: AtomicU64,
    outgoing: Mutex<PacketQueue>,
    outgoing_filled: Notify,
    reliable: Mutex<Reliable>,
    reliable_filled: Notify,
    budget: Semaphore,
    inbox: Mutex<Inbox>,
    inbox_filled: Notify,
    inbox_space: Notify,
    end: watch::Sender<Option<Closed>>,
    began: Instant,
    /// When the browser last showed that its page lives, in milliseconds since
    /// the beginning.
    alive: AtomicU64,
    dropped_outgoing: AtomicU64,
    dropped_incoming: AtomicU64,
}

#[derive(Default)]
struct Reliable {
    waiting: VecDeque<(Frame, u32)>,
    closed: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Shared {
    pub fn new(
        transport: Transport,
        remote: SocketAddr,
        limits: SessionLimits,
        connection: Option<quinn::Connection>,
    ) -> Arc<Self> {
        Arc::new(Self {
            transport,
            remote,
            limits,
            connection,
            largest_datagram: AtomicU16::new(0),
            round_trip_micros: AtomicU64::new(0),
            outgoing: Mutex::new(PacketQueue::new(limits.outgoing)),
            outgoing_filled: Notify::new(),
            reliable: Mutex::default(),
            reliable_filled: Notify::new(),
            budget: Semaphore::new(limits.reliable_bytes),
            inbox: Mutex::new(Inbox {
                packets: PacketQueue::new(limits.incoming),
                messages: VecDeque::new(),
            }),
            inbox_filled: Notify::new(),
            inbox_space: Notify::new(),
            end: watch::Sender::new(None),
            began: Instant::now(),
            alive: AtomicU64::new(0),
            dropped_outgoing: AtomicU64::new(0),
            dropped_incoming: AtomicU64::new(0),
        })
    }

    fn largest_framed_packet(&self) -> u16 {
        if self.transport == Transport::WebSocket || self.limits.large_packets {
            self.limits.largest_packet
        } else {
            0
        }
    }

    /// The round trip as the transport measures it, without the repairs of a
    /// stream. 0 if it is not known yet.
    pub fn round_trip_in_micros(&self) -> u32 {
        let micros = match &self.connection {
            Some(connection) => connection.rtt().as_micros().max(1),
            None => self.round_trip_micros.load(Relaxed).into(),
        };
        u32::try_from(micros).unwrap_or(u32::MAX)
    }

    pub fn stated_limits(&self) -> Frame {
        Frame::Limits(Limits {
            largest_datagram: self.largest_datagram.load(Relaxed),
            largest_packet: self.largest_framed_packet(),
            largest_message: u32::try_from(self.limits.largest_message).unwrap_or(u32::MAX),
            idle_seconds: self.limits.idle.map_or(0, |idle| {
                u32::try_from(idle.as_secs().max(1)).unwrap_or(u32::MAX)
            }),
        })
    }

    fn send(&self, packet: Bytes) -> Result<(), SendError> {
        if self.has_ended() {
            return Err(SendError::Closed);
        }
        let datagram = usize::from(self.largest_datagram.load(Relaxed));
        let framed = usize::from(self.largest_framed_packet());
        let queued = match self.transport {
            // An empty datagram silences some browsers for good, so an empty
            // packet always takes the stream.
            Transport::WebTransport => !packet.is_empty() && packet.len() <= datagram,
            Transport::WebSocket => packet.len() <= framed,
        };
        if queued {
            let dropped = lock(&self.outgoing).push(packet, Instant::now());
            self.dropped_outgoing.fetch_add(dropped, Relaxed);
            self.outgoing_filled.notify_one();
            Ok(())
        } else if packet.len() <= framed {
            self.send_framed(packet)
        } else {
            Err(SendError::TooLarge(datagram.max(framed)))
        }
    }

    /// Sends a packet over the stream, unless that is behind.
    pub fn send_framed(&self, packet: Bytes) -> Result<(), SendError> {
        let waiting = self
            .limits
            .reliable_bytes
            .saturating_sub(self.budget.available_permits());
        if waiting > self.limits.reliable_bytes / 4 {
            return Err(SendError::Full);
        }
        let cost = u32::try_from(packet.len() + FRAME_COST).map_err(|_| SendError::Full)?;
        self.budget
            .try_acquire_many(cost)
            .map_err(|_| SendError::Full)?
            .forget();
        self.push_reliable(Frame::Packet(packet), cost)
    }

    fn cost_of_message(&self, message: &Bytes) -> Result<u32, SendError> {
        if message.len() > self.limits.largest_message {
            return Err(SendError::TooLarge(self.limits.largest_message));
        }
        u32::try_from(message.len() + FRAME_COST)
            .map_err(|_| SendError::TooLarge(self.limits.largest_message))
    }

    /// Queues a frame that the server itself sends: sizes and pongs.
    /// These are few, because both have a rate.
    pub fn push_own(&self, frame: Frame) {
        let cost = FRAME_COST as u32;
        if let Ok(permit) = self.budget.try_acquire_many(cost) {
            permit.forget();
            let _ = self.push_reliable(frame, cost);
        }
    }

    fn full_or_closed(&self) -> SendError {
        if lock(&self.reliable).closed {
            SendError::Closed
        } else {
            SendError::Full
        }
    }

    fn push_reliable(&self, frame: Frame, cost: u32) -> Result<(), SendError> {
        {
            let mut reliable = lock(&self.reliable);
            if reliable.closed {
                return Err(SendError::Closed);
            }
            reliable.waiting.push_back((frame, cost));
        }
        self.reliable_filled.notify_one();
        Ok(())
    }

    /// The next reliable frame to write, and its cost, which goes back with
    /// [`Shared::written`]. Ends with the Close frame.
    pub async fn next_reliable(&self) -> (Frame, u32) {
        loop {
            if let Some(next) = lock(&self.reliable).waiting.pop_front() {
                return next;
            }
            self.reliable_filled.notified().await;
        }
    }

    pub fn written(&self, cost: u32) {
        self.budget.add_permits(cost as usize);
    }

    /// The next packet to write.
    pub async fn next_packet(&self) -> Bytes {
        loop {
            let (packet, expired) = lock(&self.outgoing).pop(Instant::now());
            self.dropped_outgoing.fetch_add(expired, Relaxed);
            if let Some(packet) = packet {
                return packet;
            }
            self.outgoing_filled.notified().await;
        }
    }

    pub fn count_dropped_outgoing(&self) {
        self.dropped_outgoing.fetch_add(1, Relaxed);
    }

    /// The page has shown that it lives.
    pub fn is_alive(&self) {
        let now = u64::try_from(self.began.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.alive.fetch_max(now, Relaxed);
    }

    /// How long nothing came from the page. While messages wait for the
    /// program, the silence is not the page's fault.
    fn quiet(&self) -> Duration {
        if !lock(&self.inbox).messages.is_empty() {
            self.is_alive();
        }
        let alive = Duration::from_millis(self.alive.load(Relaxed));
        self.began.elapsed().saturating_sub(alive)
    }

    /// Ends the session when the page has been quiet for too long.
    pub async fn watch_idle(&self) {
        let Some(idle) = self.limits.idle else { return };
        loop {
            let quiet = self.quiet();
            if quiet >= idle {
                return self.close(Code::IDLE, "nothing came from you for too long");
            }
            tokio::time::sleep(idle - quiet).await;
        }
    }

    pub fn packet_arrived(&self, packet: Bytes) {
        self.is_alive();
        if self.has_ended() {
            return;
        }
        let dropped = lock(&self.inbox).packets.push(packet, Instant::now());
        self.dropped_incoming.fetch_add(dropped, Relaxed);
        self.inbox_filled.notify_waiters();
    }

    /// Hands over a message, waiting while the program has too many to read.
    pub async fn message_arrived(&self, message: Bytes) {
        self.is_alive();
        loop {
            if self.has_ended() {
                return;
            }
            {
                let mut inbox = lock(&self.inbox);
                if inbox.messages.len() < self.limits.incoming_messages {
                    inbox.messages.push_back((Instant::now(), message));
                    break;
                }
            }
            tokio::select! {
                () = self.inbox_space.notified() => {}
                () = self.ended() => {}
            }
        }
        self.inbox_filled.notify_waiters();
    }

    fn take_incoming(&self) -> Option<Incoming> {
        let message_first = {
            let inbox = lock(&self.inbox);
            match (inbox.messages.front(), inbox.packets.oldest_since()) {
                (Some((message, _)), Some(packet)) => *message <= packet,
                (message, _) => message.is_some(),
            }
        };
        let packet = || self.take_packet().map(Incoming::Packet);
        let message = || self.take_message().map(Incoming::Message);
        if message_first {
            message().or_else(packet)
        } else {
            // The packets may all have been too old.
            packet().or_else(message)
        }
    }

    fn take_message(&self) -> Option<Bytes> {
        let (_, message) = lock(&self.inbox).messages.pop_front()?;
        self.inbox_space.notify_one();
        Some(message)
    }

    fn take_packet(&self) -> Option<Bytes> {
        let (packet, expired) = lock(&self.inbox).packets.pop(Instant::now());
        self.dropped_incoming.fetch_add(expired, Relaxed);
        packet
    }

    /// Ends the session from this side. The Close frame goes behind everything queued.
    pub fn close(&self, code: Code, reason: &str) {
        self.finish(Closed::Here(code, shorten(reason).to_owned()));
    }

    /// Records the end, unless there was one before.
    ///
    /// The queue is closed first and the end is told second, both under one
    /// lock. So whoever sees the end can rely on it that nothing more is taken.
    pub fn finish(&self, closed: Closed) {
        let mut reliable = lock(&self.reliable);
        if reliable.closed {
            return;
        }
        reliable.closed = true;
        if let Closed::Here(code, reason) = &closed {
            let farewell = Frame::Close(*code, reason.clone());
            reliable.waiting.push_back((farewell, 0));
        } else {
            // Nobody will take these any more.
            reliable.waiting.clear();
        }
        self.end.send_replace(Some(closed));
        drop(reliable);
        self.reliable_filled.notify_one();
    }

    pub fn has_ended(&self) -> bool {
        self.end.borrow().is_some()
    }

    pub async fn ended(&self) {
        let _ = self
            .end
            .subscribe()
            .wait_for(Option::is_some)
            .await
            .map(drop);
    }

    pub fn end(&self) -> Option<Closed> {
        self.end.borrow().clone()
    }
}

/// Limits how often a client gets an answer to its pings: ten times a second,
/// as the protocol says. The network moves pings that were sent evenly closer
/// together, so two may come at once.
pub(crate) struct PingPace(Option<Instant>);

impl PingPace {
    pub fn new() -> Self {
        Self(None)
    }

    pub fn allows(&mut self, now: Instant) -> bool {
        const SPACING: Duration = Duration::from_millis(100);
        // When the next one is due if all are evenly spaced.
        let due = self.0.map_or(now, |due| due.max(now));
        let allowed = due <= now + SPACING;
        if allowed {
            self.0 = Some(due + SPACING);
        }
        allowed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l1_ten_pings_a_second_are_answered_and_not_more() {
        let start = Instant::now();
        let answered = |times: &mut dyn Iterator<Item = u64>| {
            let mut pace = PingPace::new();
            times
                .filter(|time| pace.allows(start + Duration::from_millis(*time)))
                .count()
        };
        // Ten seconds of one every five milliseconds.
        let fast = answered(&mut (0..2000).map(|n| n * 5));
        assert!((100..=102).contains(&fast), "{fast}");
        // As many as allowed, each up to 90 ms late.
        let uneven = answered(&mut (0..100).map(|n| n * 100 + n * 37 % 91));
        assert_eq!(uneven, 100);
    }

    /// The end wakes whoever waits for it on another thread at once.
    #[test]
    fn l1_whoever_has_seen_the_end_can_send_nothing_more() {
        let remote = SocketAddr::from(([127, 0, 0, 1], 9));
        let limits = SessionLimits::default();
        for n in 0..20_000 {
            let shared = Shared::new(Transport::WebSocket, remote, limits, None);
            let session = Session::new(shared.clone());
            let end = if n % 2 == 0 {
                Closed::Here(Code::DONE, String::new())
            } else {
                Closed::There(Code::DONE, String::new())
            };
            std::thread::scope(|scope| {
                let seeing = scope.spawn(|| {
                    while shared.end().is_none() {
                        std::hint::spin_loop();
                    }
                    (session.try_send_message("x"), session.send("x"))
                });
                shared.finish(end);
                let closed = Err(SendError::Closed);
                assert_eq!(seeing.join().unwrap(), (closed, closed), "round {n}");
            });
        }
    }

    #[test]
    fn l1_a_full_queue_of_an_ended_session_says_that_it_has_ended() {
        let remote = SocketAddr::from(([127, 0, 0, 1], 9));
        let shared = Shared::new(Transport::WebSocket, remote, SessionLimits::default(), None);
        let session = Session::new(shared);
        while session.try_send_message(vec![0; 60_000]).is_ok() {}
        assert_eq!(
            session.try_send_message(vec![0; 60_000]),
            Err(SendError::Full)
        );
        session.close(Code::DONE, "");
        assert_eq!(
            session.try_send_message(vec![0; 60_000]),
            Err(SendError::Closed)
        );
    }
}
