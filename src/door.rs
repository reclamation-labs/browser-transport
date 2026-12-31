//! Who may begin a handshake, and when.
//!
//! Before a handshake nobody can tell a good request from a bad one: the page,
//! its origin and the server it asks for are known only afterwards. All that is
//! known is an address, which a whole school may share. So what an address did
//! wrong must never close the door to the next request from it. The door
//! therefore limits three things apart from each other:
//!
//! - **Places.** Handshakes that are open at once, for all and for each address.
//! - **Speed.** Handshakes of one address that led to no session. A handshake
//!   that led to one costs nothing. Above the speed the address is not turned
//!   away, its handshakes wait for their turn. That bounds the work, and a good
//!   request among bad ones comes through a little later. Waiting costs next to
//!   nothing and takes no place. Whoever would wait longer than a browser does
//!   is turned away, so the line has an end.
//! - **Refusals.** Telling a browser why it is refused keeps a connection for up
//!   to two seconds. Those have places of their own. When they are taken, a
//!   request is refused without a reason, and good ones notice nothing.
//!
//! A QUIC connection that was closed is not gone at once. It is kept for three
//! times as long as an answer may take, so that late packets are understood. The
//! client has a say in how long that is. So these are counted as well, from the
//! moment of closing until QUIC has dropped them.

use crate::listener::Rules;
use quinn::congestion::{Controller, ControllerFactory, CubicConfig};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// An address for the purpose of limits: IPv4 whole, IPv6 its first 64 bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Network(IpAddr);

impl From<IpAddr> for Network {
    fn from(address: IpAddr) -> Self {
        Self(match address.to_canonical() {
            IpAddr::V4(v4) => v4.into(),
            IpAddr::V6(v6) => {
                let mask = u128::MAX << 64;
                std::net::Ipv6Addr::from_bits(v6.to_bits() & mask).into()
            }
        })
    }
}

/// How long a handshake may wait for its turn. The browser client gives
/// WebTransport four seconds.
const LONGEST_WAIT: Duration = Duration::from_secs(3);

/// How many addresses are remembered before the first cleaning.
const REMEMBER: usize = 1024;

/// How many closed connections may be leaving at once, for all and for each
/// address. On an ordinary path they take a fraction of a second, so only
/// somebody who delays them on purpose gets here.
const LEAVING: usize = 2048;
const LEAVING_PER_ADDRESS: usize = 256;
/// The second half of all is for addresses with fewer than this. So a handful of
/// addresses cannot use up what everybody needs.
const FEW: usize = 8;

pub(crate) struct Door(Arc<Table>);

struct Table {
    places: usize,
    places_per_address: usize,
    refusals: usize,
    refusals_per_address: usize,
    retry_above: usize,
    per_second: f64,
    /// How many handshakes without a session one address may have at once.
    most: f64,
    now: Mutex<Now>,
}

#[derive(Default)]
struct Now {
    open: usize,
    /// Never more than there are places.
    waiting: usize,
    refused: usize,
    leaving: usize,
    networks: HashMap<Network, Here>,
    clean_at: usize,
}

struct Here {
    open: usize,
    waiting: usize,
    refused: usize,
    leaving: usize,
    /// What is left of the allowance, and since when. Below zero, so many wait.
    left: f64,
    since: Instant,
}

/// What the door says to somebody who knocks.
pub(crate) enum Answer {
    /// The address may be forged. Ask for a proof before anything is kept.
    Prove,
    /// No place.
    Busy,
    /// Begin the handshake.
    Come(Place),
    /// Come back after this time.
    Wait(Turn, Duration),
}

impl Door {
    pub fn new(rules: &Rules) -> Self {
        let per_minute = f64::from(rules.handshakes_per_address_per_minute);
        Self(Arc::new(Table {
            places: rules.handshakes,
            places_per_address: rules.handshakes_per_address,
            refusals: rules.refusals,
            refusals_per_address: rules.refusals_per_address,
            retry_above: rules.retry_above,
            per_second: per_minute / 60.0,
            most: (per_minute / 4.0).max(1.0),
            now: Mutex::new(Now {
                clean_at: REMEMBER,
                ..Now::default()
            }),
        }))
    }

    /// `proven` says that whoever knocks can receive at this address.
    pub fn knock(&self, address: IpAddr, proven: bool) -> Answer {
        self.knock_at(address, proven, Instant::now())
    }

    fn knock_at(&self, address: IpAddr, proven: bool, time: Instant) -> Answer {
        let table = &*self.0;
        let network = Network::from(address);
        let mut now = table.lock();
        let now = &mut *now;
        let (open, left) = now
            .networks
            .get_mut(&network)
            .map_or((0, table.most), |here| (here.open, table.fill(here, time)));
        // Whoever forges an address could use up what belongs to its owner. So
        // a forged one reaches at most half of anything.
        if !proven
            && (now.open >= table.retry_above
                || open * 2 >= table.places_per_address.max(2)
                || left < table.most / 2.0)
        {
            return Answer::Prove;
        }
        // Each waits behind those who came before.
        let wait = Duration::from_secs_f64(((1.0 - left) / table.per_second).max(0.0));
        let turned_away = if wait.is_zero() {
            now.open >= table.places || open >= table.places_per_address
        } else {
            now.waiting >= table.places || wait > LONGEST_WAIT
        };
        if turned_away {
            return Answer::Busy;
        }
        if now.networks.len() >= now.clean_at {
            now.networks.retain(|_, here| {
                here.open + here.waiting + here.refused + here.leaving > 0
                    || table.fill(here, time) < table.most
            });
            now.clean_at = REMEMBER.max(now.networks.len() * 2);
        }
        let here = now.here(network, table.most, time);
        here.left -= 1.0;
        if wait.is_zero() {
            here.open += 1;
            now.open += 1;
            Answer::Come(Place(self.0.clone(), network))
        } else {
            here.waiting += 1;
            now.waiting += 1;
            Answer::Wait(Turn(self.0.clone(), network), wait)
        }
    }

    /// Whether too many closed connections are still leaving, of this address or
    /// of all.
    pub fn is_blocked(&self, address: IpAddr) -> bool {
        let now = self.0.lock();
        let here = now.networks.get(&Network::from(address));
        let share = match now.leaving {
            LEAVING.. => 0,
            all if all >= LEAVING / 2 => FEW,
            _ => LEAVING_PER_ADDRESS,
        };
        here.map_or(0, |here| here.leaving) >= share
    }

    #[cfg(test)]
    pub fn leaving(&self) -> usize {
        self.0.lock().leaving
    }

    /// For a QUIC connection that is about to begin.
    pub fn exit(&self, address: IpAddr) -> Exit {
        Exit {
            table: self.0.clone(),
            network: address.into(),
            leaving: Arc::default(),
        }
    }
}

impl Now {
    fn here(&mut self, network: Network, most: f64, time: Instant) -> &mut Here {
        self.networks.entry(network).or_insert(Here {
            open: 0,
            waiting: 0,
            refused: 0,
            leaving: 0,
            left: most,
            since: time,
        })
    }
}

impl Table {
    fn lock(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn fill(&self, here: &mut Here, time: Instant) -> f64 {
        let passed = time.saturating_duration_since(here.since).as_secs_f64();
        here.left = (here.left + passed * self.per_second).min(self.most);
        here.since = time;
        here.left
    }
}

/// A turn that has not come yet, given back when dropped.
pub(crate) struct Turn(Arc<Table>, Network);

impl Turn {
    /// The time is over. `None` if all places are taken.
    pub fn come(self) -> Option<Place> {
        let mut now = self.0.lock();
        let free = now.open < self.0.places;
        let here = now.networks.get_mut(&self.1)?;
        if !free || here.open >= self.0.places_per_address {
            return None;
        }
        here.open += 1;
        now.open += 1;
        Some(Place(self.0.clone(), self.1))
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut now = self.0.lock();
        now.waiting -= 1;
        if let Some(here) = now.networks.get_mut(&self.1) {
            here.waiting -= 1;
        }
    }
}

/// A place for a handshake, given back when dropped.
pub(crate) struct Place(Arc<Table>, Network);

impl Place {
    /// The handshake led to a session, so it does not count.
    pub fn admitted(self) {
        if let Some(here) = self.0.lock().networks.get_mut(&self.1) {
            here.left = (here.left + 1.0).min(self.0.most);
        }
    }

    /// Exchanges the place for one among the refusals, if there is one.
    pub fn refused(self) -> Option<Farewell> {
        let mut now = self.0.lock();
        let free = now.refused < self.0.refusals;
        let here = now.networks.get_mut(&self.1)?;
        if !free || here.refused >= self.0.refusals_per_address {
            return None;
        }
        here.refused += 1;
        now.refused += 1;
        Some(Farewell(self.0.clone(), self.1))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut now = self.0.lock();
        now.open -= 1;
        if let Some(here) = now.networks.get_mut(&self.1) {
            here.open -= 1;
        }
    }
}

/// A place for somebody who is told why, given back when dropped.
pub(crate) struct Farewell(Arc<Table>, Network);

impl Drop for Farewell {
    fn drop(&mut self) {
        let mut now = self.0.lock();
        now.refused -= 1;
        if let Some(here) = now.networks.get_mut(&self.1) {
            here.refused -= 1;
        }
    }
}

/// Belongs to whoever holds a connection. Dropped when the connection has been
/// closed, it counts the connection as leaving until QUIC drops it too.
pub(crate) struct Exit {
    table: Arc<Table>,
    network: Network,
    leaving: Arc<Mutex<Option<Leaving>>>,
}

impl Exit {
    /// What tells when QUIC drops the connection. `quinn` has no such news to
    /// offer, but a connection owns its settings, and these own this. So the
    /// count ends when the memory is given back, neither before nor after.
    pub fn witness(&self) -> Arc<Witness> {
        Arc::new(Witness {
            _leaving: self.leaving.clone(),
        })
    }
}

impl Drop for Exit {
    fn drop(&mut self) {
        {
            let mut now = self.table.lock();
            now.leaving += 1;
            let most = self.table.most;
            now.here(self.network, most, Instant::now()).leaving += 1;
        }
        // If QUIC has dropped its part already, this goes with the exit.
        let leaving = Leaving(self.table.clone(), self.network);
        *self.leaving.lock().unwrap_or_else(PoisonError::into_inner) = Some(leaving);
    }
}

struct Leaving(Arc<Table>, Network);

impl Drop for Leaving {
    fn drop(&mut self) {
        let mut now = self.0.lock();
        now.leaving -= 1;
        if let Some(here) = now.networks.get_mut(&self.1) {
            here.leaving -= 1;
        }
    }
}

/// Lives in the settings of one connection, in the place for the congestion
/// control. That is the usual one of `quinn`.
pub(crate) struct Witness {
    _leaving: Arc<Mutex<Option<Leaving>>>,
}

impl ControllerFactory for Witness {
    fn build(self: Arc<Self>, now: Instant, current_mtu: u16) -> Box<dyn Controller> {
        Arc::new(CubicConfig::default()).build(now, current_mtu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 1));
    const B: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 2));

    fn come(answer: Answer) -> Option<Place> {
        match answer {
            Answer::Come(place) => Some(place),
            _ => None,
        }
    }

    #[test]
    fn g8_an_ipv6_network_counts_as_one_address() {
        let network = |text: &str| Network::from(text.parse::<IpAddr>().unwrap());
        assert_eq!(network("2001:db8:1:2::1"), network("2001:db8:1:2:ffff::9"));
        assert_ne!(network("2001:db8:1:2::1"), network("2001:db8:1:3::1"));
        assert_eq!(network("::ffff:192.0.2.1"), network("192.0.2.1"));
        assert_ne!(network("192.0.2.1"), network("192.0.2.2"));
    }

    #[test]
    fn e3_places_for_handshakes_are_limited_and_come_back() {
        let door = Door::new(&Rules {
            handshakes: 3,
            handshakes_per_address: 2,
            ..Rules::default()
        });
        let knock = |address| come(door.knock(address, true));
        let first = knock(A).unwrap();
        let _second = knock(A).unwrap();
        assert!(knock(A).is_none(), "one address has its share");
        let _third = knock(B).unwrap();
        assert!(knock(B).is_none(), "all places are taken");
        drop(first);
        assert!(knock(B).is_some());
        assert_eq!(door.0.lock().open, 2);
    }

    #[test]
    fn e3_handshakes_without_a_session_have_a_speed_and_the_others_do_not() {
        // One a second, fifteen at once.
        let door = Door::new(&Rules {
            handshakes_per_address_per_minute: 60,
            ..Rules::default()
        });
        let time = Instant::now();
        let knock =
            |address, later| door.knock_at(address, true, time + Duration::from_secs(later));
        for _ in 0..100 {
            // A session costs nothing.
            come(knock(A, 0)).unwrap().admitted();
        }
        for _ in 0..15 {
            assert!(come(knock(A, 0)).is_some());
        }
        // From now on each waits behind the one before.
        let mut turns = Vec::new();
        for n in 1..=3 {
            let Answer::Wait(turn, wait) = knock(A, 0) else {
                panic!("no turn for {n}");
            };
            assert_eq!(wait, Duration::from_secs(n));
            turns.push(turn);
        }
        assert!(matches!(knock(A, 0), Answer::Busy), "the line has an end");
        assert!(come(knock(B, 0)).is_some(), "others do not notice");
        assert_eq!(door.0.lock().open, 0, "waiting takes no place");
        let places: Vec<_> = turns.into_iter().map(|turn| turn.come().unwrap()).collect();
        let counts = {
            let now = door.0.lock();
            (now.open, now.waiting)
        };
        assert_eq!(counts, (3, 0));
        drop(places);
        assert!(come(knock(A, 4)).is_some(), "it comes back");
    }

    #[test]
    fn e3_refusals_have_places_of_their_own() {
        let door = Door::new(&Rules {
            handshakes_per_address: 2,
            refusals: 3,
            refusals_per_address: 2,
            ..Rules::default()
        });
        let refuse = |address| come(door.knock(address, true)).unwrap().refused();
        let told = [refuse(A), refuse(A)];
        assert!(told.iter().all(Option::is_some));
        assert!(refuse(A).is_none(), "without a reason");
        let (one, two) = (door.knock(A, true), door.knock(A, true));
        assert!(
            come(one).is_some() && come(two).is_some(),
            "good ones get in"
        );
        let _third = refuse(B).unwrap();
        assert!(refuse(B).is_none(), "all have a limit too");
        drop(told);
        assert!(refuse(B).is_some());
    }

    #[test]
    fn e3_a_forged_address_reaches_half_and_leaves_the_rest_to_its_owner() {
        let door = Door::new(&Rules::default());
        let mut places = Vec::new();
        while let Some(place) = come(door.knock(A, false)) {
            places.push(place);
        }
        assert_eq!(places.len(), Rules::default().handshakes_per_address / 2);
        assert!(come(door.knock(A, true)).is_some());
        places.clear();
        // The same for the allowance.
        let count = (0..1000).filter(|_| come(door.knock(A, false)).is_some());
        assert!(count.count() < 200);
        assert!(matches!(door.knock(A, false), Answer::Prove));
        assert!(come(door.knock(A, true)).is_some());
    }

    #[test]
    fn e3_a_closed_connection_counts_until_quic_has_dropped_it() {
        let door = Door::new(&Rules::default());
        let leaving = || door.leaving();
        let exit = door.exit(A);
        let quic = exit.witness();
        assert_eq!(leaving(), 0, "it has not been closed");
        drop(exit);
        assert_eq!(leaving(), 1);
        drop(quic);
        assert_eq!(leaving(), 0);
        // QUIC may also be the first.
        let exit = door.exit(A);
        drop(exit.witness());
        drop(exit);
        assert_eq!(leaving(), 0);

        let close = |address| {
            let exit = door.exit(address);
            exit.witness()
        };
        let mut all: Vec<_> = (0..LEAVING_PER_ADDRESS).map(|_| close(A)).collect();
        assert!(door.is_blocked(A) && !door.is_blocked(B));
        all.pop();
        assert!(!door.is_blocked(A));
        // Four addresses take half of all, and then have nothing more to take.
        let address = |n: usize| std::net::Ipv4Addr::from_bits(n as u32).into();
        while leaving() < LEAVING / 2 {
            all.push(close(address(leaving() / LEAVING_PER_ADDRESS)));
        }
        assert!(door.is_blocked(A) && door.is_blocked(address(3)));
        // The others still come and go.
        for _ in 0..FEW {
            assert!(!door.is_blocked(B));
            all.push(close(B));
        }
        assert!(door.is_blocked(B), "that is a share too");
        let mut others = 100;
        while leaving() < LEAVING {
            assert!(!door.is_blocked(address(others)));
            all.push(close(address(others)));
            others += 1;
        }
        assert!(door.is_blocked(address(others)), "all have a limit too");
        all.clear();
        assert!(!door.is_blocked(A) && !door.is_blocked(B));
    }

    #[test]
    fn e3_addresses_that_left_are_forgotten_at_the_door() {
        let door = Door::new(&Rules::default());
        let time = Instant::now();
        for n in 0..20_000u32 {
            let address = std::net::Ipv4Addr::from_bits(0x0a00_0000 + n).into();
            let later = time + Duration::from_millis(u64::from(n));
            drop(door.knock_at(address, true, later));
        }
        assert!(door.0.lock().networks.len() <= 2 * REMEMBER);
    }
}
