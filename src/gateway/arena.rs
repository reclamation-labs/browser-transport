//! The small game of `--dev`: an ordinary UDP server that knows nothing about
//! browsers. `examples/python/arena.py` is the same game in Python.
//!
//! Its packets, numbers highest byte first:
//!
//! ```text
//! player  1 keys             1 left, 2 right, 4 up, 8 down, added together
//! both    2 time:32          a question for the delay, sent back unchanged
//! server  3 count:32 you spark_x:16 spark_y:16 n, then for each ship:
//!           id x:16 y:16 heading score flags     flags: 1 drone, 2 thrusting
//! ```

use std::collections::HashMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;

const WIDTH: f32 = 1600.0;
const HEIGHT: f32 = 900.0;
const WALL: f32 = 45.0;
const TICK: Duration = Duration::from_millis(33);
const DRONES: u8 = 3;
const MOST_PLAYERS: usize = 24;

struct Ship {
    id: u8,
    at: (f32, f32),
    speed: (f32, f32),
    heading: f32,
    keys: u8,
    score: u8,
    heard: Instant,
    sent: u32,
}

impl Ship {
    fn new(id: u8, at: (f32, f32)) -> Self {
        Self {
            id,
            at,
            speed: (0.0, 0.0),
            heading: 0.0,
            keys: 0,
            score: 0,
            heard: Instant::now(),
            sent: 0,
        }
    }

    fn step(&mut self) {
        let axis = |less: u8, more: u8| {
            f32::from(u8::from(self.keys & more > 0)) - f32::from(u8::from(self.keys & less > 0))
        };
        let push = (axis(1, 2), axis(4, 8));
        if push != (0.0, 0.0) {
            self.heading = push.1.atan2(push.0);
            let length = push.0.hypot(push.1);
            self.speed.0 += push.0 / length * 0.9;
            self.speed.1 += push.1 / length * 0.9;
        }
        self.speed = (self.speed.0 * 0.95, self.speed.1 * 0.95);
        self.at.0 = (self.at.0 + self.speed.0).clamp(WALL, WIDTH - WALL);
        self.at.1 = (self.at.1 + self.speed.1).clamp(WALL, HEIGHT - WALL);
    }

    fn write(&self, out: &mut Vec<u8>, drone: bool) {
        out.push(self.id);
        out.extend((self.at.0 as u16).to_be_bytes());
        out.extend((self.at.1 as u16).to_be_bytes());
        let turn = self.heading.rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU;
        out.push((turn * 256.0) as u8);
        out.push(self.score);
        out.push(u8::from(drone) | u8::from(self.keys > 0) << 1);
    }
}

/// A simple generator. The game needs variety, not secrets.
struct Chance(u32);

impl Chance {
    fn below(&mut self, limit: f32) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 % 10_000) as f32 / 10_000.0 * limit
    }

    fn place(&mut self) -> (f32, f32) {
        (
            60.0 + self.below(WIDTH - 120.0),
            60.0 + self.below(HEIGHT - 120.0),
        )
    }
}

/// Starts the game on a free port of this computer.
pub async fn start() -> io::Result<SocketAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = socket.local_addr()?;
    tokio::spawn(run(socket));
    Ok(address)
}

/// Starts a server that sends every packet back.
pub async fn start_echo() -> io::Result<SocketAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = socket.local_addr()?;
    tokio::spawn(async move {
        let mut buffer = vec![0; 65_536];
        loop {
            // An error here is about a player who left.
            if let Ok((size, from)) = socket.recv_from(&mut buffer).await {
                let _ = socket.send_to(&buffer[..size], from).await;
            }
        }
    });
    Ok(address)
}

async fn run(socket: UdpSocket) {
    let mut chance = Chance(0x2545_F491);
    let mut spark = chance.place();
    let mut drones: Vec<Ship> = (0..DRONES)
        .map(|n| Ship::new(200 + n, chance.place()))
        .collect();
    let mut players: HashMap<SocketAddr, Ship> = HashMap::new();
    let mut every = tokio::time::interval(TICK);
    let mut buffer = [0; 2048];
    loop {
        tokio::select! {
            received = socket.recv_from(&mut buffer) => {
                let Ok((size, from)) = received else { continue };
                match buffer[..size] {
                    [1, keys] => {
                        if !players.contains_key(&from) && players.len() < MOST_PLAYERS {
                            let free = (1..200).find(|id| players.values().all(|p| p.id != *id));
                            players.insert(from, Ship::new(free.unwrap_or(1), chance.place()));
                        }
                        if let Some(ship) = players.get_mut(&from) {
                            ship.keys = keys & 15;
                            ship.heard = Instant::now();
                        }
                    }
                    [2, _, _, _, _] => {
                        let _ = socket.send_to(&buffer[..size], from).await;
                    }
                    _ => {}
                }
            }
            _ = every.tick() => {
                players.retain(|_, ship| ship.heard.elapsed() < Duration::from_secs(5));
                for drone in &mut drones {
                    // Drones want the spark too, but they are easily distracted.
                    if chance.below(1.0) < 0.08 {
                        let aim = if chance.below(1.0) < 0.35 { spark } else { chance.place() };
                        drone.keys = u8::from(aim.0 < drone.at.0 - 30.0)
                            | u8::from(aim.0 > drone.at.0 + 30.0) << 1
                            | u8::from(aim.1 < drone.at.1 - 30.0) << 2
                            | u8::from(aim.1 > drone.at.1 + 30.0) << 3;
                    }
                }
                for ship in players.values_mut().chain(&mut drones) {
                    ship.step();
                    if (ship.at.0 - spark.0).hypot(ship.at.1 - spark.1) < 34.0 {
                        ship.score = ship.score.saturating_add(1);
                        spark = chance.place();
                    }
                }
                let mut ships = Vec::new();
                players.values().for_each(|ship| ship.write(&mut ships, false));
                drones.iter().for_each(|ship| ship.write(&mut ships, true));
                let count = (players.len() + drones.len()) as u8;
                for (to, ship) in &mut players {
                    ship.sent += 1;
                    let mut packet = vec![3];
                    packet.extend(ship.sent.to_be_bytes());
                    packet.push(ship.id);
                    packet.extend((spark.0 as u16).to_be_bytes());
                    packet.extend((spark.1 as u16).to_be_bytes());
                    packet.push(count);
                    packet.extend(&ships);
                    let _ = socket.send_to(&packet, to).await;
                }
            }
        }
    }
}
