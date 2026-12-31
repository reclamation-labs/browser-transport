//! A queue of packets that drops the oldest.

use bytes::Bytes;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The limits of a queue of packets.
#[derive(Clone, Copy, Debug)]
pub struct QueueLimits {
    /// Most packets at once.
    pub packets: usize,
    /// Most bytes at once.
    pub bytes: usize,
    /// How old a packet may become in the queue.
    pub age: Duration,
}

pub(crate) struct PacketQueue {
    limits: QueueLimits,
    waiting: VecDeque<(Instant, Bytes)>,
    bytes: usize,
}

impl PacketQueue {
    pub fn new(limits: QueueLimits) -> Self {
        Self {
            limits,
            waiting: VecDeque::new(),
            bytes: 0,
        }
    }

    /// Adds a packet and returns how many old ones were dropped for it.
    /// The newest packet always stays, whatever its size.
    pub fn push(&mut self, packet: Bytes, now: Instant) -> u64 {
        self.bytes += packet.len();
        self.waiting.push_back((now, packet));
        let mut dropped = 0;
        while self.waiting.len() > 1
            && (self.waiting.len() > self.limits.packets || self.bytes > self.limits.bytes)
        {
            self.take_oldest();
            dropped += 1;
        }
        dropped
    }

    /// The oldest packet that is not too old, and how many were.
    pub fn pop(&mut self, now: Instant) -> (Option<Bytes>, u64) {
        let mut expired = 0;
        while let Some((since, packet)) = self.take_oldest() {
            if now.saturating_duration_since(since) <= self.limits.age {
                return (Some(packet), expired);
            }
            expired += 1;
        }
        (None, expired)
    }

    fn take_oldest(&mut self) -> Option<(Instant, Bytes)> {
        let oldest = self.waiting.pop_front()?;
        self.bytes -= oldest.1.len();
        Some(oldest)
    }

    pub fn oldest_since(&self) -> Option<Instant> {
        self.waiting.front().map(|(since, _)| *since)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(packets: usize, bytes: usize) -> PacketQueue {
        PacketQueue::new(QueueLimits {
            packets,
            bytes,
            age: Duration::from_millis(100),
        })
    }

    #[test]
    fn l3_a_full_queue_drops_the_oldest_packet() {
        let (mut queue, now) = (queue(3, 1000), Instant::now());
        for n in 0..5u8 {
            assert_eq!(queue.push(vec![n].into(), now), u64::from(n >= 3));
        }
        for n in 2..5u8 {
            assert_eq!(queue.pop(now), (Some(vec![n].into()), 0));
        }
        assert_eq!(queue.pop(now), (None, 0));
        assert_eq!(queue.bytes, 0);
    }

    #[test]
    fn l3_bytes_are_limited_too_but_the_newest_packet_stays() {
        let (mut queue, now) = (queue(100, 10), Instant::now());
        assert_eq!(queue.push(vec![1; 6].into(), now), 0);
        assert_eq!(queue.push(vec![2; 6].into(), now), 1);
        assert_eq!(queue.push(vec![3; 60].into(), now), 1);
        assert_eq!(queue.pop(now), (Some(vec![3; 60].into()), 0));
    }

    #[test]
    fn l3_a_packet_that_waited_too_long_is_dropped() {
        let (mut queue, now) = (queue(10, 100), Instant::now());
        queue.push(vec![1].into(), now);
        queue.push(vec![2].into(), now + Duration::from_millis(80));
        let later = now + Duration::from_millis(120);
        assert_eq!(queue.pop(later), (Some(vec![2].into()), 1));
    }
}
