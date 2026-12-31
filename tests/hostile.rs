//! Input from people who mean harm.

mod common;

use browser_transport::Transport;
use browser_transport::frame::Frame;
use common::raw::{self, Raw, WAYS, Way};
use common::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpSocket, TcpStream, UdpSocket};

/// Each of these tests loads the computer as much as it can. Side by side, on a
/// small one, they would take the time of each other's handshakes.
async fn alone() -> tokio::sync::MutexGuard<'static, ()> {
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    ONE.lock().await
}

/// Plays normally from another address. Every answer has to come, and half of
/// them quickly. The slowest says more about the computer than about the gateway.
async fn play(client: &mut Client, rounds: u32) {
    let mut times = Vec::new();
    for round in 0..rounds {
        let began = Instant::now();
        client.echo(&round.to_be_bytes()).await;
        times.push(began.elapsed());
    }
    times.sort();
    let (middle, slowest) = (times[times.len() / 2], times[times.len() - 1]);
    println!("answers: half within {middle:?}, all within {slowest:?}");
    assert!(middle < Duration::from_millis(300), "{middle:?}");
}

fn from(last: u8) -> How {
    How {
        from: near(last),
        ..How::default()
    }
}

async fn tcp_from(last: u8, to: std::net::SocketAddr) -> std::io::Result<TcpStream> {
    let socket = TcpSocket::new_v4()?;
    socket.bind((near(last), 0).into())?;
    socket.connect(to).await
}

#[tokio::test(flavor = "multi_thread")]
async fn e3_garbage_and_half_handshakes_hurt_nobody() {
    let _alone = alone().await;
    let echo = Echo::new().await;
    let mut gateway = Gateway::new(echo.address, "", "handshake_seconds = 2");
    let mut player = gateway
        .try_connect(Transport::WebTransport, from(2))
        .await
        .unwrap();
    let mut chance = Chance(3);

    // Garbage over UDP.
    let socket = UdpSocket::bind("127.0.0.3:0").await.unwrap();
    for n in 0..3000 {
        let size = (chance.next() % 1400) as usize;
        let mut data = chance.bytes(size);
        if n % 2 == 0 && size > 6 {
            // Looks like the start of a QUIC version 1 connection.
            data[..5].copy_from_slice(&[0xc3, 0, 0, 0, 1]);
        }
        let _ = socket.send_to(&data, gateway.address).await;
    }
    // Garbage over TCP.
    for _ in 0..30 {
        if let Ok(mut stream) = tcp_from(3, gateway.address).await {
            let _ = stream.write_all(&chance.bytes(3000)).await;
        }
    }
    // Connections that never say anything: more than one address may have.
    let mut silent = Vec::new();
    for _ in 0..40 {
        silent.push(tcp_from(3, gateway.address).await.unwrap());
    }
    // And QUIC handshakes whose answers never arrive.
    let weather = Weather {
        loss_down: 1.0,
        ..Weather::default()
    };
    let (half, _) = bad_network(gateway.address, weather, 3).await;
    let trust = gateway.trust.clone();
    for _ in 0..40 {
        let trust = trust.clone();
        tokio::spawn(async move {
            Client::connect_as(Transport::WebTransport, half, "/bt1/zone", &trust, from(3)).await
        });
    }
    gateway
        .until_number("refused_total{reason=\"busy\"}", |count| count >= 20)
        .await;

    // Others get in and play meanwhile.
    for transport in BOTH {
        let mut other = gateway.try_connect(transport, from(4)).await.unwrap();
        play(&mut other, 50).await;
    }
    play(&mut player, 50).await;

    // The silent ones are closed when their time is over.
    for mut stream in silent {
        let mut byte = [0];
        let end = soon("the end of a silent connection", stream.read(&mut byte)).await;
        assert!(matches!(end, Ok(0) | Err(_)));
    }
    gateway
        .until_number("refused_total{reason=\"handshake\"}", |count| count >= 16)
        .await;
    assert!(gateway.is_running());
}

#[tokio::test(flavor = "multi_thread")]
async fn e3_broken_frames_end_only_their_own_session() {
    let _alone = alone().await;
    let echo = Echo::new().await;
    let gateway = Gateway::new(
        echo.address,
        "",
        "sessions_per_address = 100\nnew_sessions_per_address_per_minute = 6000\n\
         new_sessions_per_second = 100",
    );
    for transport in BOTH {
        let mut player = gateway.connect(transport).await;
        // Frames of the server, a ping without content, one byte too much.
        let mut wrong: Vec<Vec<u8>> = vec![
            vec![0; 9],
            vec![4; 9],
            vec![5, 1],
            vec![3, 1],
            vec![1; 1402],
            [vec![2], vec![0; 65_537]].concat(),
        ];
        if transport == Transport::WebTransport {
            for frame in &mut wrong {
                let length = (frame.len() as u32).to_be_bytes();
                frame.splice(..0, length);
            }
            wrong.push(vec![0; 4]);
            wrong.push(vec![0xff; 4]);
        } else {
            wrong.push(Vec::new());
        }
        for bytes in wrong {
            let what = bytes[..bytes.len().min(12)].to_vec();
            let mut client = gateway.connect(transport).await;
            client.raw(bytes).await;
            assert_eq!(client.farewell().await.0, 4007, "{transport:?} {what:?}");
        }
        if transport == Transport::WebSocket {
            let mut client = gateway.connect(transport).await;
            client.text().await;
            assert_eq!(client.farewell().await.0, 4007);
        }
        // Types of a later version are ignored.
        player.frame(Frame::Unknown(77)).await;
        player.echo(b"still here").await;
    }
}

/// A refusal costs a handshake and a connection that lasts until the browser
/// has read it. Neither may be free, and neither may cost a good player the turn.
#[tokio::test(flavor = "multi_thread")]
async fn e3_refusals_without_end_cost_little_and_hurt_nobody_else() {
    let _alone = alone().await;
    let echo = Echo::new().await;
    for transport in BOTH {
        let gateway = Gateway::new(echo.address, "", "");
        let mut player = gateway.try_connect(transport, from(2)).await.unwrap();
        let before = memory(gateway.id());
        let mut all = Vec::new();
        let began = Instant::now();
        for _ in 0..14 {
            let (at, trust) = (gateway.address, gateway.trust.clone());
            all.push(tokio::spawn(async move {
                let mut told = 0;
                let end = Instant::now() + Duration::from_secs(3);
                while Instant::now() < end {
                    let wrong = Client::connect_as(transport, at, "/bt1/no", &trust, from(3));
                    match tokio::time::timeout(Duration::from_secs(1), wrong).await {
                        Ok(Err(Refused::Code(4008, _))) => told += 1,
                        Ok(Ok(_)) => panic!("there is no such server"),
                        _ => tokio::time::sleep(Duration::from_millis(5)).await,
                    }
                }
                told
            }));
        }
        play(&mut player, 100).await;
        gateway.try_connect(transport, from(4)).await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        // By now the address has used up its allowance. It still gets in.
        let mut same = gateway.try_connect(transport, from(3)).await.unwrap();
        play(&mut same, 10).await;
        let mut told = 0;
        for one in all {
            told += one.await.unwrap();
        }
        let grown = memory(gateway.id()).saturating_sub(before) / 1024;
        println!("{transport:?}: {told} refusals in three seconds, {grown} KiB more");
        let most = allowed(began);
        assert!(told > 0 && told <= most, "{told} of {most}");
        assert!(grown < 24 * 1024, "{grown} KiB");
    }
}

/// How many handshakes of one address may have led to nothing since then: 300
/// at once, twenty a second after that, and those under way.
fn allowed(since: Instant) -> u64 {
    300 + 20 * (since.elapsed().as_secs() + 1) + 16
}

/// What is no refusal costs a handshake all the same.
#[tokio::test(flavor = "multi_thread")]
async fn e3_handshakes_that_lead_to_nothing_are_counted_for_each_address() {
    let _alone = alone().await;
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "");
    // TLS, and then a request that is not one for a WebSocket.
    let (count, began) = (Arc::new(AtomicU64::new(0)), Instant::now());
    let mut all = Vec::new();
    for _ in 0..12 {
        let (at, trust, count) = (gateway.address, gateway.trust.clone(), count.clone());
        all.push(tokio::spawn(async move {
            while began.elapsed() < Duration::from_secs(3) {
                if let Ok(mut stream) = tls(at, &trust, near(3)).await {
                    let _ = stream.write_all(b"GET / HTTP/1.1\r\nHost: a\r\n\r\n").await;
                    let mut answer = Vec::new();
                    let _ = stream.read_to_end(&mut answer).await;
                    count.fetch_add(1, Relaxed);
                }
            }
        }));
    }
    for one in all {
        one.await.unwrap();
    }
    let (count, most) = (count.load(Relaxed), allowed(began));
    println!("{count} handshakes over TCP");
    assert!(count <= most, "{count} of {most}");
    // Both transports draw on one allowance.
    let how = from(3);
    let slow = gateway.try_connect(Transport::WebTransport, how).await;
    slow.unwrap().echo(b"still welcome").await;
}

/// A foreign page in the browser of somebody at the same address must not be
/// able to keep the others there from playing.
#[tokio::test(flavor = "multi_thread")]
async fn e3_g7_a_foreign_page_locks_nobody_out() {
    let _alone = alone().await;
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "");
    for (n, transport) in BOTH.into_iter().enumerate() {
        let here = near(5 + n as u8);
        let foreign = How {
            origin: Some("https://other.example".into()),
            from: here,
        };
        for path in ["/bt1/zone", "/bt1/no", "/other"] {
            for _ in 0..40 {
                let how = foreign.clone();
                let (at, trust) = (gateway.address, &gateway.trust);
                assert!(
                    Client::connect_as(transport, at, path, trust, how)
                        .await
                        .is_err()
                );
            }
        }
        let how = How {
            from: here,
            ..How::default()
        };
        let mut client = gateway.try_connect(transport, how.clone()).await.unwrap();
        client.echo(b"in").await;
        // And whoever is refused is still told why.
        let (at, trust) = (gateway.address, &gateway.trust);
        let refused = Client::connect_as(transport, at, "/bt1/no", trust, how).await;
        assert!(
            matches!(refused, Err(Refused::Code(4008, _))),
            "{:?}",
            refused.err()
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn e3_what_a_browser_writes_never_reaches_the_log() {
    let _alone = alone().await;
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "");
    let words = "bye\nbrowser-transport: forged line";
    for code in [4100u32, 7, 0x100] {
        let client = gateway.connect(Transport::WebTransport).await;
        client.quic().close(code.into(), words.as_bytes());
    }
    for transport in BOTH {
        gateway.connect(transport).await.close(4100, words).await;
    }
    // Gone without a goodbye, which a TLS library has long sentences about.
    drop(gateway.connect(Transport::WebSocket).await);
    until("six ends", || {
        gateway.log.lock().unwrap().matches(" ended: ").count() == 6
    })
    .await;
    let log = gateway.log.lock().unwrap();
    assert!(!log.contains("forged") && !log.contains("://"), "{log}");
    for line in log.lines().filter(|line| line.contains(" ended: ")) {
        let end = line.split_once(" ended: ").unwrap().1;
        let fixed = ["4100 by the browser", "4000 by the browser"].contains(&end)
            || end == "lost, the connection broke";
        assert!(fixed, "{line}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn e3_floods_and_deaf_browsers_use_no_growing_memory() {
    let _alone = alone().await;
    let echo = Echo::new().await;
    let gateway = Gateway::new(
        echo.address,
        "",
        "sessions_per_address = 100\nnew_sessions_per_address_per_minute = 60000\n\
         new_sessions_per_second = 10000\npackets_per_second = 200",
    );
    let mut player = gateway
        .try_connect(Transport::WebTransport, from(2))
        .await
        .unwrap();
    let mut sizes = Vec::new();
    for round in 0..6 {
        // Twenty at once send as fast as they can and never read.
        let mut all = Vec::new();
        for n in 0..20 {
            let transport = BOTH[n % 2];
            let mut client = gateway.try_connect(transport, from(3)).await.unwrap();
            all.push(tokio::spawn(async move {
                for n in 0..2000u32 {
                    if client.quiet_packet().await.is_err() {
                        return;
                    }
                    if n % 64 == 0 {
                        let message = Frame::Message(vec![0; 1000].into());
                        let _ = client.try_frame(message).await;
                        let _ = client.try_frame(Frame::Ping([0; 8])).await;
                    }
                }
            }));
        }
        play(&mut player, 100).await;
        for one in all {
            one.await.unwrap();
        }
        for name in ["webtransport", "websocket"] {
            let name = format!("sessions{{transport=\"{name}\"}}");
            gateway.until_number(&name, |count| count <= 1).await;
        }
        sizes.push(memory(gateway.id()) / 1024);
        println!("round {round}: {} KiB", sizes[round]);
    }
    // The first rounds fill what the program keeps for later.
    let growth = sizes[5].saturating_sub(sizes[2]);
    assert!(growth < 16 * 1024, "grew by {growth} KiB: {sizes:?}");
    assert!(gateway.number("dropped_total{reason=\"over_limit\"}") > 0);
}

/// Whatever a client leaves unfinished, its connection ends with the time of its
/// handshake or with its session. A client that answers keep-alives could
/// otherwise stay for good, and no limit would know of it.
#[tokio::test(flavor = "multi_thread")]
async fn e3_a_connection_without_a_session_ends_wherever_the_client_stops() {
    let _alone = alone().await;
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "handshake_seconds = 2");
    let mut all = Vec::new();
    for (n, way) in WAYS.into_iter().enumerate() {
        let from = raw::socket(near(20 + n as u8), &gateway.trust);
        for _ in 0..6 {
            all.push((way, Raw::go(&from, gateway.address, way).await));
        }
    }
    // The time of a handshake, that of a farewell, and some for the computer.
    let end = tokio::time::Instant::now() + Duration::from_secs(8);
    let mut last = Vec::new();
    for (way, raw) in &all {
        let raw = raw
            .as_ref()
            .unwrap_or_else(|error| panic!("{way:?}: {error}"));
        if tokio::time::timeout_at(end, raw.quic.closed())
            .await
            .is_err()
        {
            last.push(*way);
        }
    }
    last.dedup();
    assert!(last.is_empty(), "still open: {last:?}");
}

/// Pieces are nothing hostile. Some clients write a frame in several parts, and
/// a path with delay delivers them one by one.
#[tokio::test(flavor = "multi_thread")]
async fn e3_a_beginning_in_pieces_is_understood() {
    let _alone = alone().await;
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "");
    let from = raw::socket(near(3), &gateway.trust);
    for _ in 0..12 {
        Raw::go(&from, gateway.address, Way::Split).await.unwrap();
    }
}

/// Unfinished connections as fast as it goes: neither the connections nor the memory may grow.
#[tokio::test(flavor = "multi_thread")]
async fn e3_unfinished_connections_of_one_address_do_not_pile_up() {
    let _alone = alone().await;
    pile_up(1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn e3_unfinished_connections_of_many_addresses_do_not_pile_up() {
    let _alone = alone().await;
    pile_up(24).await;
}

async fn pile_up(addresses: u8) {
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "handshake_seconds = 1");
    let mut player = gateway
        .try_connect(Transport::WebTransport, from(2))
        .await
        .unwrap();
    let before = memory(gateway.id());
    let began = Instant::now();
    let time = Duration::from_secs(12);
    let mut all = Vec::new();
    for n in 0..addresses * 6 {
        let from = raw::socket(near(20 + n % addresses), &gateway.trust);
        let at = gateway.address;
        all.push(tokio::spawn(async move {
            let ways = [
                Way::HalfTypes,
                Way::NoSuchPath,
                Way::HalfTypes,
                Way::Goodbye,
            ];
            let mut open = Vec::new();
            while began.elapsed() < time {
                for way in ways {
                    let go = Raw::go(&from, at, way);
                    match tokio::time::timeout(Duration::from_secs(2), go).await {
                        Ok(Ok(raw)) => open.push(raw),
                        _ => tokio::time::sleep(Duration::from_millis(5)).await,
                    }
                }
            }
            open
        }));
    }
    play(&mut player, 200).await;
    let mut made = Vec::new();
    for one in all {
        made.extend(one.await.unwrap());
    }
    let open = || made.iter().filter(|raw| raw.is_open()).count();
    let (at_once, grown) = (open(), memory(gateway.id()).saturating_sub(before) / 1024);
    println!(
        "{addresses} addresses: {} connections, {at_once} open at the end, {grown} KiB more",
        made.len()
    );
    tokio::time::sleep(Duration::from_secs(4)).await;
    let left = open();
    println!("four seconds later {left} are open");
    assert_eq!(left, 0);
    // At most 512 are open at once, and a slow computer has them all.
    assert!(grown < 128 * 1024, "{grown} KiB");
    play(&mut player, 10).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn e3_many_browsers_at_once() {
    let _alone = alone().await;
    let echo = Echo::new().await;
    let gateway = Gateway::new(
        echo.address,
        "",
        // Two hundred at once are slow on a small computer. That is not the point.
        "handshake_seconds = 60\nsilence_seconds = 60\n\
         sessions = 300\nsessions_per_address = 300\nnew_sessions_per_second = 10000\n\
         new_sessions_per_address_per_minute = 60000",
    );
    let (at, trust) = (gateway.address, gateway.trust.clone());
    let mut all = Vec::new();
    for n in 0..200usize {
        let trust = trust.clone();
        all.push(tokio::spawn(async move {
            // One address may have 16 handshakes open, so these come from many.
            let how = from(10 + (n % 50) as u8);
            let mut client = Client::connect_as(BOTH[n % 2], at, "/bt1/zone", &trust, how)
                .await
                .unwrap();
            let word = format!("player {n}");
            client.echo(word.as_bytes()).await;
            // Nobody hears what is meant for others.
            while let Ok(seen) = client.seen.try_recv() {
                if let Seen::Datagram(data) | Seen::Frame(Frame::Packet(data)) = seen {
                    assert_eq!(data, word);
                }
            }
            client
        }));
    }
    let mut clients = Vec::new();
    for one in all {
        clients.push(one.await.unwrap());
    }
    let sessions = |name| gateway.number(&format!("sessions{{transport=\"{name}\"}}"));
    assert_eq!(sessions("webtransport") + sessions("websocket"), 200);
    let mut sockets: Vec<_> = echo.heard.lock().unwrap().iter().map(|one| one.0).collect();
    sockets.sort();
    sockets.dedup();
    assert_eq!(sockets.len(), 200, "one UDP socket each");
}
