//! Who may begin a session: places and speed.

use super::settings::Limits;
use browser_transport::{Code, Network};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Why somebody could not begin a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Origin,
    UnknownServer,
    Full,
    TooMany,
    TooFast,
}

impl Refusal {
    /// The code and the words for the player.
    pub fn for_player(self) -> (Code, &'static str) {
        match self {
            Self::Origin => (Code::DONE, ""),
            Self::UnknownServer => (Code::UNKNOWN_SERVER, "there is no server of that name"),
            Self::Full => (Code::FULL, "the gateway is full"),
            Self::TooMany => (Code::TOO_MANY, "too many sessions from your address"),
            Self::TooFast => (Code::TOO_FAST, "too many new sessions, try again shortly"),
        }
    }
}

/// An allowance that fills with time.
#[derive(Clone, Copy, Debug)]
pub struct Bucket {
    level: f64,
    most: f64,
    per_second: f64,
    since: Instant,
}

impl Bucket {
    pub fn new(per_second: f64, most: f64, now: Instant) -> Self {
        Self {
            level: most,
            most,
            per_second,
            since: now,
        }
    }

    fn fill(&mut self, now: Instant) {
        let passed = now.saturating_duration_since(self.since).as_secs_f64();
        self.level = (self.level + passed * self.per_second).min(self.most);
        self.since = now;
    }

    pub fn has(&mut self, amount: f64, now: Instant) -> bool {
        self.fill(now);
        self.level >= amount
    }

    pub fn take(&mut self, amount: f64) {
        self.level -= amount;
    }

    /// How long until this much is there.
    pub fn wait(&self, amount: f64) -> Duration {
        Duration::from_secs_f64(((amount - self.level) / self.per_second).max(0.0))
    }

    fn is_full(&mut self, now: Instant) -> bool {
        self.fill(now);
        self.level >= self.most
    }
}

pub struct Admission {
    limits: Limits,
    state: Mutex<State>,
}

struct State {
    sessions: usize,
    speed: Bucket,
    networks: HashMap<Network, Here>,
    clean_at: usize,
}

struct Here {
    sessions: usize,
    speed: Bucket,
}

/// How many networks are remembered before the first cleaning.
const REMEMBER: usize = 1024;

impl Admission {
    pub fn new(limits: &Limits) -> Arc<Self> {
        let per_second = f64::from(limits.new_sessions_per_second);
        Arc::new(Self {
            limits: *limits,
            state: Mutex::new(State {
                sessions: 0,
                speed: Bucket::new(per_second, per_second, Instant::now()),
                networks: HashMap::new(),
                clean_at: REMEMBER,
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn admit(self: &Arc<Self>, address: IpAddr) -> Result<Ticket, Refusal> {
        self.admit_at(address, Instant::now())
    }

    fn admit_at(self: &Arc<Self>, address: IpAddr, now: Instant) -> Result<Ticket, Refusal> {
        let network = Network::from(address);
        let mut state = self.lock();
        let state = &mut *state;
        if state.networks.len() >= state.clean_at {
            state
                .networks
                .retain(|_, here| here.sessions > 0 || !here.speed.is_full(now));
            state.clean_at = REMEMBER.max(state.networks.len() * 2);
        }
        let per_minute = f64::from(self.limits.new_sessions_per_address_per_minute);
        let here = state.networks.entry(network).or_insert_with(|| Here {
            sessions: 0,
            speed: Bucket::new(per_minute / 60.0, (per_minute / 3.0).max(1.0), now),
        });
        // Everything is decided before anything is used up, so that somebody who
        // was told "full" can try again.
        if here.sessions >= self.limits.sessions_per_address {
            return Err(Refusal::TooMany);
        }
        if state.sessions >= self.limits.sessions {
            return Err(Refusal::Full);
        }
        if !here.speed.has(1.0, now) || !state.speed.has(1.0, now) {
            return Err(Refusal::TooFast);
        }
        here.speed.take(1.0);
        state.speed.take(1.0);
        here.sessions += 1;
        state.sessions += 1;
        Ok(Ticket(self.clone(), network))
    }
}

/// A place, given back when dropped.
pub struct Ticket(Arc<Admission>, Network);

impl Drop for Ticket {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.sessions -= 1;
        if let Some(here) = state.networks.get_mut(&self.1) {
            here.sessions -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admission(limits: Limits) -> Arc<Admission> {
        Admission::new(&limits)
    }

    fn address(n: u32) -> IpAddr {
        std::net::Ipv4Addr::from_bits(0xC633_6400 + n).into()
    }

    #[test]
    fn g8_places_are_limited_for_all_and_for_each_address() {
        let gate = admission(Limits {
            sessions: 3,
            sessions_per_address: 2,
            ..Limits::default()
        });
        let first = gate.admit(address(1)).unwrap();
        let _second = gate.admit(address(1)).unwrap();
        assert_eq!(gate.admit(address(1)).err(), Some(Refusal::TooMany));
        let _third = gate.admit(address(2)).unwrap();
        assert_eq!(gate.admit(address(3)).err(), Some(Refusal::Full));
        drop(first);
        assert!(gate.admit(address(3)).is_ok());
    }

    #[test]
    fn g8_being_refused_uses_nothing_up() {
        let gate = admission(Limits {
            sessions: 1,
            new_sessions_per_address_per_minute: 3,
            ..Limits::default()
        });
        let only = gate.admit(address(1)).unwrap();
        for _ in 0..50 {
            assert_eq!(gate.admit(address(2)).err(), Some(Refusal::Full));
        }
        drop(only);
        assert!(gate.admit(address(2)).is_ok());
    }

    #[test]
    fn g8_new_sessions_have_a_speed_limit() {
        let gate = admission(Limits {
            new_sessions_per_second: 5,
            new_sessions_per_address_per_minute: 6,
            ..Limits::default()
        });
        let now = Instant::now();
        let go = |n, later| {
            gate.admit_at(address(n), now + Duration::from_secs(later))
                .err()
        };
        // One address: two at once, then one every ten seconds.
        assert_eq!([go(1, 1), go(1, 1)], [None, None]);
        assert_eq!(go(1, 1), Some(Refusal::TooFast));
        assert_eq!([go(1, 12), go(1, 12)], [None, Some(Refusal::TooFast)]);
        // All: five a second.
        let all: Vec<_> = (10..16).map(|n| go(n, 30)).collect();
        assert_eq!(all[..5], [None; 5]);
        assert_eq!(all[5], Some(Refusal::TooFast));
    }

    #[test]
    fn e3_addresses_that_left_are_forgotten() {
        let gate = admission(Limits::default());
        let now = Instant::now();
        for n in 0..20_000u32 {
            let later = now + Duration::from_secs(u64::from(n / 10));
            drop(gate.admit_at(address(n), later));
        }
        assert!(gate.lock().networks.len() <= 2 * REMEMBER);
    }
}
