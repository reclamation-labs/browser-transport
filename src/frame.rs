//! The frames and close codes of the protocol, as `docs/protocol.md` describes them.
//!
//! A server built on this crate does not need this module. It is public for
//! programs that speak the client's side.

use bytes::{BufMut, Bytes, BytesMut};

/// The first part of every path: the version of the protocol.
pub const PATH_PREFIX: &str = "/bt1/";

/// The longest server name in a path, in bytes.
pub const LONGEST_NAME: usize = 64;

/// The longest query in a path, in bytes. A page may put a token there.
pub const LONGEST_QUERY: usize = 1024;

/// The longest reason in a Close frame, in bytes. A WebSocket close allows 123.
pub const LONGEST_REASON: usize = 120;

/// Why a session ended, as a number. 4100 to 4999 are free for applications.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Code(pub u16);

impl Code {
    /// The session ended as intended.
    pub const DONE: Self = Self(4000);
    /// The server is being stopped.
    pub const STOPPING: Self = Self(4001);
    /// Nothing came from the client for too long.
    pub const IDLE: Self = Self(4002);
    /// The game server behind a gateway does not answer.
    pub const SERVER_GONE: Self = Self(4003);
    /// No free place.
    pub const FULL: Self = Self(4004);
    /// Too many sessions from one address.
    pub const TOO_MANY: Self = Self(4005);
    /// Too many new sessions at the moment.
    pub const TOO_FAST: Self = Self(4006);
    /// The other side broke the protocol.
    pub const PROTOCOL: Self = Self(4007);
    /// There is no game server of that name.
    pub const UNKNOWN_SERVER: Self = Self(4008);
    /// The server does not speak the version of the protocol in the path.
    pub const VERSION: Self = Self(4009);

    /// Reads the code of a client. Anything that is not one means [`Code::DONE`].
    pub(crate) fn from_client(code: u64) -> Self {
        match u16::try_from(code) {
            Ok(code @ 4000..=4999) => Self(code),
            _ => Self::DONE,
        }
    }
}

/// The sizes a server states at the start of a session and when they change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The largest packet the server can send as a datagram now. 0 on WebSocket.
    pub largest_datagram: u16,
    /// The largest packet that may travel as a frame. 0 if none may.
    pub largest_packet: u16,
    /// The largest message.
    pub largest_message: u32,
    /// After how many seconds without a sign of life from the client the server
    /// ends the session. 0 if it never does.
    pub idle_seconds: u32,
}

/// One frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame {
    /// The sizes of this session.
    Limits(Limits),
    /// A packet that did not travel as a datagram.
    Packet(Bytes),
    /// A message, reliable and in order.
    Message(Bytes),
    /// A question for the delay.
    Ping([u8; 8]),
    /// The answer to a ping: its content, and the round trip in microseconds as
    /// the server's transport measures it, 0 if it does not know.
    Pong([u8; 8], u32),
    /// The last frame of a session, from the side that ends it.
    Close(Code, String),
    /// The client says that it is still there.
    Alive,
    /// A type this version does not know. To be ignored.
    Unknown(u8),
}

/// The bytes do not form a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

impl std::fmt::Display for Malformed {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("the bytes do not form a frame")
    }
}

impl std::error::Error for Malformed {}

impl Frame {
    /// The frame as bytes: the type, then the content.
    #[must_use]
    pub fn encode(&self) -> Bytes {
        let mut out = BytesMut::new();
        self.write(&mut out);
        out.freeze()
    }

    /// The frame as it travels on a WebTransport stream, behind its length.
    #[must_use]
    pub fn encode_with_length(&self) -> Bytes {
        let mut out = BytesMut::new();
        out.put_u32(0);
        self.write(&mut out);
        let length = u32::try_from(out.len() - 4).expect("frames are far smaller than 4 GiB");
        out[..4].copy_from_slice(&length.to_be_bytes());
        out.freeze()
    }

    fn write(&self, out: &mut BytesMut) {
        let (kind, content): (u8, &[u8]) = match self {
            Self::Limits(limits) => {
                out.put_u8(0);
                out.put_u16(limits.largest_datagram);
                out.put_u16(limits.largest_packet);
                out.put_u32(limits.largest_message);
                out.put_u32(limits.idle_seconds);
                return;
            }
            Self::Close(code, reason) => {
                out.put_u8(5);
                out.put_u16(code.0);
                out.put_slice(shorten(reason).as_bytes());
                return;
            }
            Self::Pong(data, round_trip) => {
                out.put_u8(4);
                out.put_slice(data);
                out.put_u32(*round_trip);
                return;
            }
            Self::Packet(data) => (1, data),
            Self::Message(data) => (2, data),
            Self::Ping(data) => (3, data),
            Self::Alive => (6, &[]),
            Self::Unknown(kind) => (*kind, &[]),
        };
        out.reserve(1 + content.len());
        out.put_u8(kind);
        out.put_slice(content);
    }

    /// Reads a frame without its length.
    ///
    /// # Errors
    ///
    /// If the frame is empty or shorter than its fields.
    pub fn decode(mut frame: Bytes) -> Result<Self, Malformed> {
        if frame.is_empty() {
            return Err(Malformed);
        }
        let kind = frame.split_to(1)[0];
        Ok(match kind {
            0 => {
                let [d0, d1, p0, p1, m0, m1, m2, m3, i0, i1, i2, i3] = first(&frame)?;
                Self::Limits(Limits {
                    largest_datagram: u16::from_be_bytes([d0, d1]),
                    largest_packet: u16::from_be_bytes([p0, p1]),
                    largest_message: u32::from_be_bytes([m0, m1, m2, m3]),
                    idle_seconds: u32::from_be_bytes([i0, i1, i2, i3]),
                })
            }
            1 => Self::Packet(frame),
            2 => Self::Message(frame),
            3 => Self::Ping(first(&frame)?),
            4 => {
                let round_trip = frame.get(8..).ok_or(Malformed)?;
                Self::Pong(first(&frame)?, u32::from_be_bytes(first(round_trip)?))
            }
            5 => {
                let code = u16::from_be_bytes(first(&frame)?);
                Self::Close(
                    Code(code),
                    String::from_utf8_lossy(&frame[2..]).into_owned(),
                )
            }
            6 => Self::Alive,
            other => Self::Unknown(other),
        })
    }
}

fn first<const N: usize>(bytes: &[u8]) -> Result<[u8; N], Malformed> {
    bytes.first_chunk().copied().ok_or(Malformed)
}

/// Cuts a reason to its limit, between characters.
pub(crate) fn shorten(reason: &str) -> &str {
    &reason[..reason.floor_char_boundary(LONGEST_REASON)]
}

/// Whether a path asks for another version of this protocol, such as `/bt2/zone`.
#[must_use]
pub(crate) fn asks_for_other_version(path: &str) -> bool {
    let Some((version, name)) = path
        .strip_prefix("/bt")
        .and_then(|rest| rest.split_once('/'))
    else {
        return false;
    };
    version != "1"
        && (1..=4).contains(&version.len())
        && version.bytes().all(|b| b.is_ascii_digit())
        && !name.is_empty()
}

/// Cuts the query from a path. `None` if it is too long or has bytes that do
/// not belong into an address. An empty one counts as none.
pub(crate) fn split_query(path: &str) -> Option<(&str, Option<&str>)> {
    let Some((path, query)) = path.split_once('?') else {
        return Some((path, None));
    };
    let fine = query.len() <= LONGEST_QUERY && query.bytes().all(|b| b.is_ascii_graphic());
    fine.then_some((path, Some(query).filter(|query| !query.is_empty())))
}

/// The server name in a path without its query, or `None` if the path is not of the right form.
#[must_use]
pub fn name_in_path(path: &str) -> Option<&str> {
    path.strip_prefix(PATH_PREFIX)
        .filter(|name| is_server_name(name))
}

/// Whether this can be the name of a server in a path.
#[must_use]
pub fn is_server_name(name: &str) -> bool {
    (1..=LONGEST_NAME).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}
