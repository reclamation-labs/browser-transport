//! Measurements, not tests of right and wrong. They take about ten minutes:
//!
//! ```sh
//! cargo test --release --test measure -- --ignored --nocapture --test-threads 1
//! ```
//!
//! `docs/measurements.md` has the results and says what each one means.

mod common;

use browser_transport::Transport;
use browser_transport::frame::Frame;
use common::*;
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

const OPEN: &str = "sessions = 50000\nsessions_per_address = 50000\n\
    new_sessions_per_second = 10000\nnew_sessions_per_address_per_minute = 600000\n\
    packets_per_second = 100000\nbytes_per_second = 1000000000";

/// The value below which this share of all values lies.
fn at(sorted: &[Duration], share: f64) -> f64 {
    let index = ((sorted.len() - 1) as f64 * share).round() as usize;
    sorted[index].as_secs_f64() * 1000.0
}

fn show(what: &str, mut times: Vec<Duration>) {
    times.sort();
    println!(
        "{what}: median {:.3} ms, 95 % {:.3} ms, 99 % {:.3} ms, most {:.3} ms ({} values)",
        at(&times, 0.5),
        at(&times, 0.95),
        at(&times, 0.99),
        at(&times, 1.0),
        times.len()
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement"]
async fn e4_delay_added_by_the_gateway() {
    let echo = Echo::new().await;
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    socket.connect(echo.address).await.unwrap();
    let data = [7; 100];
    let mut buffer = [0; 200];
    let mut times = Vec::new();
    for _ in 0..5000 {
        let began = Instant::now();
        socket.send(&data).await.unwrap();
        socket.recv(&mut buffer).await.unwrap();
        times.push(began.elapsed());
    }
    show("plain UDP, there and back", times);
    let gateway = Gateway::new(echo.address, "", OPEN);
    for transport in BOTH {
        let mut client = gateway.connect(transport).await;
        client.echo(&data).await;
        let mut times = Vec::new();
        for _ in 0..5000 {
            let began = Instant::now();
            client.packet(data.to_vec()).await;
            client.next_packet().await;
            times.push(began.elapsed());
        }
        show(&format!("{}, there and back", transport.name()), times);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement"]
async fn e4_sessions_and_memory() {
    const MANY: usize = 2000;
    let echo = Echo::new().await;
    for transport in BOTH {
        let gateway = Gateway::new(echo.address, "", OPEN);
        let first = gateway.connect(transport).await;
        let before = memory(gateway.id());
        let began = Instant::now();
        let mut all = Vec::new();
        // The clients cost far more than the gateway: each has its own endpoint.
        for worker in 0..40u8 {
            let (address, trust) = (gateway.address, gateway.trust.clone());
            all.push(tokio::spawn(async move {
                let how = How {
                    from: near(10 + worker),
                    ..How::default()
                };
                let mut clients = Vec::new();
                for _ in 0..MANY / 40 {
                    let path = "/bt1/zone";
                    let client = Client::connect_as(transport, address, path, &trust, how.clone());
                    clients.push(client.await.unwrap());
                }
                clients
            }));
        }
        let mut clients = Vec::new();
        for one in all {
            clients.extend(one.await.unwrap());
        }
        let took = began.elapsed();
        for client in &mut clients {
            client.echo(b"hello").await;
        }
        let grown = memory(gateway.id()) - before;
        println!(
            "{}: {MANY} sessions in {:.2} s, {:.0} a second; {:.1} KiB for each",
            transport.name(),
            took.as_secs_f64(),
            MANY as f64 / took.as_secs_f64(),
            grown as f64 / 1024.0 / MANY as f64
        );
        drop((clients, first));
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement"]
async fn e4_packets_a_second() {
    // The gateway's own counters tell what passed. The echo and the clients run
    // on the same computer and take their share of it.
    const CLIENTS: usize = 64;
    let echo = Echo::new().await;
    for transport in BOTH {
        let gateway = Gateway::new(echo.address, "", OPEN);
        let mut all = Vec::new();
        for _ in 0..CLIENTS {
            let mut client = gateway.connect(transport).await;
            all.push(tokio::spawn(async move {
                // Sixteen are always under way.
                for _ in 0..16 {
                    client.packet(vec![1; 100]).await;
                }
                loop {
                    let wait = tokio::time::timeout(Duration::from_millis(200), client.seen.recv());
                    match wait.await {
                        Ok(Some(Seen::Datagram(_) | Seen::Frame(Frame::Packet(_)))) | Err(_) => {
                            client.packet(vec![1; 100]).await;
                        }
                        Ok(Some(_)) => {}
                        Ok(None) => return,
                    }
                }
            }));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        let count = || {
            gateway.number("packets_total{direction=\"to_server\"}")
                + gateway.number("packets_total{direction=\"to_browser\"}")
        };
        let (before, began) = (count(), Instant::now());
        tokio::time::sleep(Duration::from_secs(5)).await;
        let rate = (count() - before) as f64 / began.elapsed().as_secs_f64();
        println!(
            "{}: {rate:.0} packets of 100 bytes a second, both directions together",
            transport.name()
        );
        for one in all {
            one.abort();
        }
    }
}

/// A model of TCP over a network that loses packets. The system's own TCP
/// between here and there loses nothing, so the loss is imitated: a segment is
/// lost with the given chance and arrives one repair later, and nothing behind
/// it is delivered before. The repair takes one round trip and three more
/// packets of the game, or 200 ms, whichever is less, like fast retransmit and
/// the usual shortest timeout.
async fn tcp_with_loss(
    to: SocketAddr,
    one_way: Duration,
    loss: f64,
    repair: Duration,
    seed: u64,
) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut number = 0;
        while let Ok((near, _)) = listener.accept().await {
            let far = TcpStream::connect(to).await.unwrap();
            near.set_nodelay(true).unwrap();
            far.set_nodelay(true).unwrap();
            let (near_in, near_out) = near.into_split();
            let (far_in, far_out) = far.into_split();
            for (mut from, mut to) in [(near_in, far_out), (far_in, near_out)] {
                number += 1;
                let mut chance = Chance(seed << 32 | number);
                let (queue, mut waiting) = tokio::sync::mpsc::unbounded_channel();
                tokio::spawn(async move {
                    let mut buffer = [0; 1460];
                    while let Ok(size @ 1..) = from.read(&mut buffer).await {
                        let mut due = Instant::now() + one_way;
                        while chance.happens(loss) {
                            due += repair;
                        }
                        let _ = queue.send((due, buffer[..size].to_vec()));
                    }
                });
                tokio::spawn(async move {
                    // Waiting for each in turn is what holds up the ones behind.
                    while let Some((due, data)) = waiting.recv().await {
                        tokio::time::sleep_until(due.into()).await;
                        if to.write_all(&data).await.is_err() {
                            return;
                        }
                    }
                });
            }
        }
    });
    address
}

const RATE: u64 = 30;
const SECONDS: u64 = 20;
const ONE_WAY: Duration = Duration::from_millis(25);

/// How a run went: the share of packets that arrived and of those over 100 ms,
/// both of all that were sent, and the times of 50, 95 and 99 of 100.
type Run = [f64; 5];

async fn lossy_run(
    at: SocketAddr,
    trust: Trust,
    transport: Transport,
    loss: f64,
    seed: u64,
) -> Run {
    let repair = Duration::from_millis(200).min(ONE_WAY * 2 + Duration::from_millis(3000 / RATE));
    let weather = Weather {
        loss_up: loss,
        loss_down: loss,
        delay: ONE_WAY,
        ..Weather::default()
    };
    let address = match transport {
        Transport::WebTransport => bad_network(at, weather, seed).await.0,
        Transport::WebSocket => tcp_with_loss(at, ONE_WAY, loss, repair, seed).await,
    };
    let path = "/bt1/zone";
    let mut client = Client::connect_as(transport, address, path, &trust, How::default())
        .await
        .unwrap();
    let mut every = tokio::time::interval(Duration::from_millis(1000 / RATE));
    let mut sent = Vec::new();
    let mut times = Vec::new();
    let note = |seen, sent: &[Instant], times: &mut Vec<_>| {
        if let Seen::Datagram(data) | Seen::Frame(Frame::Packet(data)) = seen {
            let number = u32::from_be_bytes(data[..4].try_into().unwrap());
            times.push(sent[number as usize].elapsed().as_secs_f64() * 1000.0);
        }
    };
    while sent.len() < (RATE * SECONDS) as usize {
        tokio::select! {
            _ = every.tick() => {
                let mut data = (sent.len() as u32).to_be_bytes().to_vec();
                data.resize(60, 0);
                sent.push(Instant::now());
                client.packet(data).await;
            }
            Some(seen) = client.seen.recv() => note(seen, &sent, &mut times),
        }
    }
    while let Ok(Some(seen)) =
        tokio::time::timeout(Duration::from_secs(1), client.seen.recv()).await
    {
        note(seen, &sent, &mut times);
    }
    times.sort_by(f64::total_cmp);
    let share = |count: usize| count as f64 / sent.len() as f64 * 100.0;
    let late = times.iter().filter(|time| **time > 100.0).count();
    let below = |part: usize| times[(times.len() * part / 100).min(times.len() - 1)];
    [
        share(times.len()),
        share(late),
        below(50),
        below(95),
        below(99),
    ]
}

/// Twenty runs for each row, ten at a time, each with losses of its own, because one run at such
/// a pace holds few of them and says little.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement"]
async fn e4_both_transports_on_a_lossy_path() {
    const RUNS: u64 = 20;
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", OPEN);
    println!("median of {RUNS} runs (least to most)");
    for loss in [0.0, 0.01, 0.05] {
        for transport in BOTH {
            let mut results = Vec::new();
            for first in (1..=RUNS).step_by(10) {
                let runs: Vec<_> = (first..first + 10)
                    .map(|seed| {
                        let (at, trust) = (gateway.address, gateway.trust.clone());
                        tokio::spawn(lossy_run(at, trust, transport, loss, seed))
                    })
                    .collect();
                for run in runs {
                    results.push(run.await.unwrap());
                }
            }
            let mut line = format!("{:.0} % each way, {}", loss * 100.0, transport.name());
            let names = [
                "arrived %",
                "over 100 ms %",
                "median",
                "95 below",
                "99 below",
            ];
            for (n, name) in names.iter().enumerate() {
                let mut all: Vec<f64> = results.iter().map(|run| run[n]).collect();
                all.sort_by(f64::total_cmp);
                let middle = (all[(all.len() - 1) / 2] + all[all.len() / 2]) / 2.0;
                let (least, most) = (all[0], all[all.len() - 1]);
                line += &format!("; {name} {middle:.1} ({least:.1} to {most:.1})");
            }
            println!("{line}");
        }
    }
}
