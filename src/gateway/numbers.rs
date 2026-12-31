//! Numbers for the operator, in the text format that Prometheus reads.
//! They hold no addresses and nothing about single players.

use super::admission::Refusal;
use super::bridge::index;
use browser_transport::{Closed, HandshakeCounts, Transport};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Why a packet was not passed on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// More than the session may send.
    Speed,
    /// Arrived faster than the gateway took them.
    Flood,
    /// Too many or too old in the queue to the browser.
    SlowBrowser,
    /// Larger than this session can carry.
    Size,
    /// Too large for a datagram, and the stream was behind.
    Stream,
    /// The system did not take or give it.
    Socket,
}

const DROPS: [(Cause, &str); 6] = [
    (Cause::Speed, "over_limit"),
    (Cause::Flood, "flood"),
    (Cause::SlowBrowser, "slow_browser"),
    (Cause::Size, "too_large"),
    (Cause::Stream, "stream_behind"),
    (Cause::Socket, "socket"),
];

const REFUSALS: [(Refusal, &str); 5] = [
    (Refusal::Origin, "origin"),
    (Refusal::UnknownServer, "unknown_server"),
    (Refusal::Full, "full"),
    (Refusal::TooMany, "too_many"),
    (Refusal::TooFast, "too_fast"),
];

#[derive(Default)]
pub struct Numbers {
    began: [AtomicU64; 2],
    ended: [AtomicU64; 2],
    ends: Mutex<BTreeMap<String, u64>>,
    packets: [AtomicU64; 2],
    bytes: [AtomicU64; 2],
    drops: [AtomicU64; 6],
    refusals: [AtomicU64; 5],
    handshakes: [AtomicU64; 4],
}

fn add(number: &AtomicU64, amount: u64) {
    number.fetch_add(amount, Relaxed);
}

impl Numbers {
    pub fn session_began(&self, transport: Transport) {
        add(&self.began[index(transport)], 1);
    }

    pub fn session_ended(&self, transport: Transport, end: &Closed) {
        add(&self.ended[index(transport)], 1);
        let label = match end {
            Closed::Here(code, _) => code.0.to_string(),
            // A browser may send any code. Unknown ones share a line, so that
            // nobody can make this list long.
            Closed::There(code, _) if code.0 < 4100 => code.0.to_string(),
            Closed::There(..) => "other".into(),
            Closed::Lost(_) => "lost".into(),
        };
        if let Ok(mut ends) = self.ends.lock() {
            *ends.entry(label).or_default() += 1;
        }
    }

    pub fn to_server(&self, size: usize) {
        add(&self.packets[0], 1);
        add(&self.bytes[0], size as u64);
    }

    pub fn to_browser(&self, size: usize) {
        add(&self.packets[1], 1);
        add(&self.bytes[1], size as u64);
    }

    pub fn dropped(&self, why: Cause, count: u64) {
        if let Some(at) = DROPS.iter().position(|(one, _)| *one == why) {
            add(&self.drops[at], count);
        }
    }

    pub fn refused(&self, why: Refusal) {
        if let Some(at) = REFUSALS.iter().position(|(one, _)| *one == why) {
            add(&self.refusals[at], 1);
        }
    }

    pub fn handshakes(&self, before: HandshakeCounts, now: HandshakeCounts) {
        add(&self.handshakes[0], now.failed - before.failed);
        add(&self.handshakes[1], now.busy - before.busy);
        add(&self.handshakes[2], now.wrong_path - before.wrong_path);
        add(&self.handshakes[3], now.retried - before.retried);
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        let get = |number: &AtomicU64| number.load(Relaxed);
        let transports = [Transport::WebTransport, Transport::WebSocket];
        let running = transports.map(|one| {
            let at = index(one);
            // The end is read first, so this can never fall below zero.
            let ended = get(&self.ended[at]);
            (one.name(), get(&self.began[at]).saturating_sub(ended))
        });
        let began = transports.map(|one| (one.name(), get(&self.began[index(one)])));
        write(
            &mut out,
            "sessions",
            "gauge",
            "Sessions now",
            "transport",
            running,
        );
        write(
            &mut out,
            "sessions_total",
            "counter",
            "Sessions since the start",
            "transport",
            began,
        );
        let ends = self
            .ends
            .lock()
            .map(|ends| ends.clone())
            .unwrap_or_default();
        let ends = ends.iter().map(|(code, count)| (code.as_str(), *count));
        write(
            &mut out,
            "ended_total",
            "counter",
            "Sessions that ended, by code",
            "code",
            ends,
        );
        let ways = ["to_server", "to_browser"];
        let packets = ways.into_iter().zip(self.packets.iter().map(get));
        write(
            &mut out,
            "packets_total",
            "counter",
            "Packets passed on",
            "direction",
            packets,
        );
        let bytes = ways.into_iter().zip(self.bytes.iter().map(get));
        write(
            &mut out,
            "bytes_total",
            "counter",
            "Bytes in these packets",
            "direction",
            bytes,
        );
        let drops = DROPS
            .iter()
            .map(|(_, name)| *name)
            .zip(self.drops.iter().map(get));
        write(
            &mut out,
            "dropped_total",
            "counter",
            "Packets dropped",
            "reason",
            drops,
        );
        let early = ["handshake", "busy", "wrong_path"].into_iter();
        let refusals = REFUSALS
            .iter()
            .map(|(_, name)| *name)
            .chain(early)
            .zip(self.refusals.iter().chain(&self.handshakes).map(get));
        write(
            &mut out,
            "refused_total",
            "counter",
            "Browsers turned away",
            "reason",
            refusals,
        );
        let retried = [("address", get(&self.handshakes[3]))];
        write(
            &mut out,
            "retried_total",
            "counter",
            "Asked to prove their address",
            "proof",
            retried,
        );
        out
    }
}

fn write<'a>(
    out: &mut String,
    name: &str,
    kind: &str,
    help: &str,
    label: &str,
    values: impl IntoIterator<Item = (&'a str, u64)>,
) {
    let _ = writeln!(out, "# HELP browser_transport_{name} {help}.");
    let _ = writeln!(out, "# TYPE browser_transport_{name} {kind}");
    for (value, count) in values {
        let _ = writeln!(
            out,
            "browser_transport_{name}{{{label}=\"{value}\"}} {count}"
        );
    }
}
