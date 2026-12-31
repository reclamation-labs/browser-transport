//! Sessions over WebTransport.

use crate::frame::{Code, Frame, shorten};
use crate::http3::{Accepted, datagram_start, for_session, open_stream, until_end};
use crate::listener::CLOSE_TIME;
use crate::session::{BROKE, Closed, PingPace, SILENT, Shared, Transport};
use bytes::{BufMut, Bytes, BytesMut};
use quinn::{
    Connection, ConnectionError, ReadError, ReadExactError, RecvStream, SendDatagramError,
    SendStream,
};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

/// Runs one session to its end. `welcome` is false for a session that was
/// accepted only to say why it is refused.
pub(crate) async fn run(accepted: Accepted, shared: Arc<Shared>, welcome: bool) {
    // Whatever ends this, also a panic, drops the line, and that closes.
    let mut line = accepted.line;
    let quic = line.quic.clone();
    let id = datagram_start(accepted.id);
    let largest = || largest_datagram(&quic, id.len());

    let end = async {
        let Some((send, recv)) = open_stream(&quic, accepted.id).await else {
            return why(&quic).await;
        };
        shared.largest_datagram.store(largest(), Relaxed);
        if welcome {
            shared.push_own(shared.stated_limits());
        }
        tokio::select! {
            end = read_datagrams(&quic, &id, &shared) => end,
            end = read_frames(recv, &shared) => match end {
                Some(end) => end,
                None => why(&quic).await,
            },
            () = write_datagrams(&quic, &id, &shared) => why(&quic).await,
            () = write_frames(send, &shared) => why(&quic).await,
            () = watch_size(&largest, &shared) => why(&quic).await,
            end = request_ended(accepted.request, &quic) => end,
        }
    };
    let too_long = async {
        shared.ended().await;
        tokio::time::sleep(CLOSE_TIME).await;
    };
    tokio::select! {
        end = end => { shared.finish(end); }
        () = line.read_others() => { shared.finish(why(&quic).await); }
        () = too_long => {}
    }
    let code = match shared.end() {
        Some(Closed::Here(code, _)) => code,
        _ => Code::DONE,
    };
    quic.close(u32::from(code.0).into(), b"");
}

/// The client has ended the session without a Close frame, or before that has
/// arrived. The two travel on different streams, so the frame gets a moment.
async fn request_ended(request: RecvStream, quic: &Connection) -> Closed {
    until_end(request).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    match quic.close_reason() {
        Some(error) => how(error),
        None => Closed::There(Code::DONE, String::new()),
    }
}

/// Waits for the end of the connection and says how it ended.
async fn why(connection: &Connection) -> Closed {
    how(connection.closed().await)
}

/// What the peer wrote, or what a library says about it, stays out of the
/// text of a lost connection, because that is made for a log.
fn how(error: ConnectionError) -> Closed {
    match error {
        ConnectionError::ApplicationClosed(close) => Closed::There(
            Code::from_client(close.error_code.into_inner()),
            shorten(&String::from_utf8_lossy(&close.reason)).to_owned(),
        ),
        // Chrome ends its connection with an HTTP/3 code when a page goes away.
        ConnectionError::TimedOut => Closed::Lost(SILENT),
        _ => Closed::Lost(BROKE),
    }
}

async fn read_datagrams(quic: &Connection, id: &[u8], shared: &Shared) -> Closed {
    loop {
        match quic.read_datagram().await {
            Ok(datagram) => {
                if let Some(packet) = for_session(datagram, id) {
                    shared.packet_arrived(packet);
                }
            }
            Err(error) => return how(error),
        }
    }
}

/// Returns how the client ended the session, `None` if the connection is gone.
async fn read_frames(mut stream: RecvStream, shared: &Shared) -> Option<Closed> {
    let mut pace = PingPace::new();
    let largest = shared.limits.largest_frame();
    // A client that finishes or gives up its half can say nothing more, not
    // even goodbye. That is the end.
    let done = || Some(Closed::There(Code::DONE, String::new()));
    loop {
        let mut length = [0; 4];
        match stream.read_exact(&mut length).await {
            Ok(()) => {}
            Err(
                ReadExactError::FinishedEarly(_) | ReadExactError::ReadError(ReadError::Reset(_)),
            ) => return done(),
            Err(_) => return None,
        }
        let length = u32::from_be_bytes(length) as usize;
        if length == 0 || length > largest {
            return broken(shared, "a frame has a length that is not allowed").await;
        }
        let mut frame = BytesMut::new();
        // Memory grows with what arrives, not with what is announced.
        while frame.len() < length {
            let rest = length - frame.len();
            match stream.read_chunk(rest, true).await {
                Ok(Some(part)) => frame.extend_from_slice(&part.bytes),
                Ok(None) | Err(ReadError::Reset(_)) => return done(),
                Err(_) => return None,
            }
        }
        match take_frame(frame.freeze(), shared, &mut pace).await {
            Ok(None) => {}
            Ok(end) => return end,
            Err(text) => return broken(shared, text).await,
        }
    }
}

/// Ends the session because of the client, and waits for the farewell to be sent.
async fn broken(shared: &Shared, text: &str) -> Option<Closed> {
    shared.close(Code::PROTOCOL, text);
    std::future::pending().await
}

/// Handles a frame from a client, on either transport. Returns the end if the
/// frame is one.
pub(crate) async fn take_frame(
    frame: Bytes,
    shared: &Shared,
    pace: &mut PingPace,
) -> Result<Option<Closed>, &'static str> {
    match Frame::decode(frame).map_err(|_| "a frame is too short")? {
        Frame::Packet(packet) => {
            let allowed = shared.transport == Transport::WebSocket || shared.limits.large_packets;
            let fits = allowed && packet.len() <= usize::from(shared.limits.largest_packet);
            // An empty one may always come this way.
            if !fits && !packet.is_empty() {
                return Err("a packet is larger than allowed");
            }
            shared.packet_arrived(packet);
        }
        Frame::Message(message) => {
            if message.len() > shared.limits.largest_message {
                return Err("a message is larger than allowed");
            }
            shared.message_arrived(message).await;
        }
        Frame::Ping(data) => {
            if pace.allows(Instant::now()) {
                shared.push_own(Frame::Pong(data, shared.round_trip_in_micros()));
            }
        }
        Frame::Close(code, reason) => {
            let code = Code::from_client(code.0.into());
            return Ok(Some(Closed::There(code, shorten(&reason).to_owned())));
        }
        Frame::Alive => shared.is_alive(),
        Frame::Limits(_) | Frame::Pong(..) => {
            return Err("a frame came that only a server sends");
        }
        Frame::Unknown(_) => {}
    }
    Ok(None)
}

/// Hands packets to QUIC.
///
/// QUIC holds a few that it may not send yet. While it is only busy, the next
/// packet waits for it. When nothing has left for as long as a packet may
/// wait, the network is away. From then on each new packet pushes out the
/// oldest that QUIC holds, so that what leaves first afterwards is fresh.
async fn write_datagrams(quic: &Connection, id: &[u8], shared: &Shared) {
    let patience = shared.limits.outgoing.age;
    let mut away = false;
    loop {
        let packet = shared.next_packet().await;
        let mut datagram = BytesMut::with_capacity(id.len() + packet.len());
        datagram.put_slice(id);
        datagram.put_slice(&packet);
        let datagram = datagram.freeze();
        let room = quic.datagram_send_buffer_space() >= datagram.len();
        away &= !room;
        if !room && !away {
            let waited = quic.send_datagram_wait(datagram.clone());
            away = match tokio::time::timeout(patience, waited).await {
                Ok(Ok(())) => continue,
                // Tried once more below, which tells what is wrong.
                Ok(Err(_)) => false,
                Err(_) => true,
            };
        }
        if away {
            // One for one. If the sizes differ, it may be a few more or fewer.
            shared.count_dropped_outgoing();
        }
        match quic.send_datagram(datagram) {
            Ok(()) => {}
            // The path became smaller while the packet waited.
            Err(SendDatagramError::TooLarge) => {
                let framed = shared.limits.large_packets
                    && packet.len() <= usize::from(shared.limits.largest_packet);
                if !framed || shared.send_framed(packet).is_err() {
                    shared.count_dropped_outgoing();
                }
            }
            Err(_) => return,
        }
    }
}

/// Writes frames. Returns only if the stream is broken: once the Close frame is
/// out, the client has the next word. When it has read the frame it ends its own
/// half or the connection, and whoever reads those has to be listening still.
async fn write_frames(mut stream: SendStream, shared: &Shared) {
    loop {
        let (frame, cost) = shared.next_reliable().await;
        let last = matches!(frame, Frame::Close(..));
        let written = stream.write_all(&frame.encode_with_length()).await;
        shared.written(cost);
        if written.is_err() {
            return;
        }
        if last {
            let _ = stream.finish();
            std::future::pending::<()>().await;
        }
    }
}

/// Tells the client when the largest datagram changes.
async fn watch_size(largest: impl Fn() -> u16, shared: &Shared) {
    let mut every = tokio::time::interval(Duration::from_millis(250));
    loop {
        every.tick().await;
        let now = largest();
        if shared.largest_datagram.swap(now, Relaxed) != now {
            shared.push_own(shared.stated_limits());
        }
    }
}

fn largest_datagram(quic: &Connection, id: usize) -> u16 {
    let largest = quic.max_datagram_size().unwrap_or(0).saturating_sub(id);
    u16::try_from(largest).unwrap_or(u16::MAX)
}
