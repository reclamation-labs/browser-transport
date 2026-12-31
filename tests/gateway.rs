//! The gateway as a process, with clients over both transports.

mod common;

use browser_transport::Transport;
use browser_transport::frame::Frame;
use common::raw::{self, Raw, Way};
use common::*;
use std::net::Ipv4Addr;
use std::time::Duration;
use tokio::net::UdpSocket;

fn answer(arguments: &[&str]) -> (Option<i32>, String, String) {
    let output = program().args(arguments).output().unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    (
        output.status.code(),
        text(&output.stdout),
        text(&output.stderr),
    )
}

#[test]
fn g1_the_command_line() {
    let (code, out, _) = answer(&["--version"]);
    assert_eq!((code, out.trim()), (Some(0), "browser-transport 0.1.0"));
    let (code, out, _) = answer(&["--help"]);
    assert_eq!(code, Some(0));
    for word in ["--config", "--check", "--dev", "--version"] {
        assert!(out.contains(word), "{word}");
    }
    for wrong in [
        &[][..],
        &["--check"],
        &["--config"],
        &["--colour"],
        &["--dev", "--config", "a"],
        &["--config", "a", "--port", "1"],
        &["--dev", "--port", "x"],
        &["--dev", "--server", "example.com:1"],
    ] {
        let (code, _, error) = answer(wrong);
        assert_eq!(code, Some(2), "{wrong:?}");
        assert!(error.starts_with("browser-transport: "), "{error}");
    }
}

#[test]
fn g1_the_example_settings_are_right_and_show_the_true_defaults() {
    let folder = Folder::new();
    write_certificate(&folder.0, &Trust::new());
    std::fs::rename(folder.0.join("chain.pem"), folder.0.join("fullchain.pem")).unwrap();
    std::fs::rename(folder.0.join("key.pem"), folder.0.join("privkey.pem")).unwrap();
    let example = include_str!("../examples/gateway.toml");
    let file = folder.0.join("gateway.toml");
    let check = |text: &str| {
        std::fs::write(&file, text).unwrap();
        answer(&["--config", file.to_str().unwrap(), "--check"])
    };
    let (code, out, error) = check(example);
    assert_eq!(code, Some(0), "{error}");
    assert!(out.contains("is right"));

    // The lines behind # are settings too, and hold what the program uses anyway.
    let shown: String = example
        .lines()
        .map(|line| match line.strip_prefix("# ") {
            Some(rest)
                if rest
                    .split_once(" = ")
                    .is_some_and(|(name, _)| is_name(name)) =>
            {
                format!("{rest}\n")
            }
            _ => format!("{line}\n"),
        })
        .collect();
    let (code, _, error) = check(&shown);
    assert_eq!(code, Some(0), "{error}");
    let source = include_str!("../src/gateway/settings.rs");
    let limits = shown.split("[limits]").nth(1).unwrap();
    let mut count = 0;
    for line in limits.lines().filter(|line| line.contains(" = ")) {
        let line = line.split('#').next().unwrap().trim();
        let line = line.replace(" = ", ": ").replace("131072", "128 * 1024");
        assert!(source.contains(&format!("            {line},")), "{line}");
        count += 1;
    }
    assert_eq!(count, 10, "every limit is in the example");
}

fn is_name(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

/// Web servers use TCP and, for HTTP/3, UDP. The system's error does not say
/// which of the two is taken.
#[test]
fn g1_a_port_that_is_taken_is_named_with_its_protocol() {
    let folder = Folder::new();
    write_certificate(&folder.0, &Trust::new());
    let file = folder.0.join("gateway.toml");
    let path = file.to_str().unwrap();
    // A port that is free for both. Windows reserves whole ranges for one of
    // them and hands out TCP ports in order, so UDP chooses every other time.
    let (tcp, udp) = (0..100)
        .find_map(|turn| {
            let any = "127.0.0.1:0";
            if turn % 2 == 0 {
                let udp = std::net::UdpSocket::bind(any).unwrap();
                let tcp = std::net::TcpListener::bind(udp.local_addr().unwrap());
                Some((tcp.ok()?, udp))
            } else {
                let tcp = std::net::TcpListener::bind(any).unwrap();
                let udp = std::net::UdpSocket::bind(tcp.local_addr().unwrap());
                Some((tcp, udp.ok()?))
            }
        })
        .expect("a port that is free for both");
    let at = tcp.local_addr().unwrap();
    let settings = format!(
        "listen = \"{at}\"\n[certificate]\nchain = \"chain.pem\"\nkey = \"key.pem\"\n\
         [servers]\nzone = \"127.0.0.1:5000\"\n"
    );
    std::fs::write(&file, settings).unwrap();
    let says = |protocol: &str| {
        let (code, _, error) = answer(&["--config", path]);
        assert_eq!(code, Some(1), "{error}");
        let start = format!("browser-transport: cannot listen on {at}: {protocol}: ");
        assert!(error.starts_with(&start), "{error}");
        let port = format!(":{}", at.port());
        let hint = error.lines().nth(1).unwrap();
        assert!(
            hint.contains("web server") && hint.contains(&port),
            "{hint}"
        );
        let (code, out, _) = answer(&["--config", path, "--check"]);
        let untried = format!("not tried: {at} is in use now ({protocol}: ");
        assert!(code == Some(0) && out.starts_with(&untried), "{out}");
    };
    drop(udp);
    says("TCP");
    drop(tcp);
    let _udp = std::net::UdpSocket::bind(at).unwrap();
    says("UDP");
}

#[test]
fn g1_wrong_files_are_refused_with_a_reason() {
    let folder = Folder::new();
    let file = folder.0.join("gateway.toml");
    let path = file.to_str().unwrap();
    let (code, _, error) = answer(&["--config", path, "--check"]);
    assert_eq!(code, Some(1));
    assert!(error.contains("cannot read"), "{error}");

    let settings = "listen = \"127.0.0.1:0\"\n[certificate]\nchain = \"chain.pem\"\n\
                    key = \"key.pem\"\n[servers]\nzone = \"127.0.0.1:5000\"\n";
    std::fs::write(&file, settings).unwrap();
    let (code, _, error) = answer(&["--config", path, "--check"]);
    assert_eq!(code, Some(1), "the certificate is missing");
    assert!(error.contains("chain.pem"), "{error}");

    // Addresses are tried. This one belongs to no computer here (RFC 5737).
    write_certificate(&folder.0, &Trust::new());
    let other = settings.replace("127.0.0.1:0", "192.0.2.1:8443");
    std::fs::write(&file, other).unwrap();
    let (code, _, error) = answer(&["--config", path, "--check"]);
    assert_eq!(code, Some(1), "{error}");
    assert!(error.contains("cannot listen on 192.0.2.1:8443"), "{error}");
    // One that the gateway itself uses already.
    let running = Gateway::new(([127, 0, 0, 1], 5000).into(), "", "");
    let taken = settings.replace("127.0.0.1:0", &running.address.to_string());
    std::fs::write(&file, taken).unwrap();
    let (code, out, error) = answer(&["--config", path, "--check"]);
    assert_eq!(code, Some(0), "{error}");
    assert!(out.contains("not tried") && out.contains("in use"), "{out}");
    std::fs::write(&file, settings).unwrap();
    let (code, out, _) = answer(&["--config", path, "--check"]);
    assert!(code == Some(0) && !out.contains("not tried"), "{out}");

    // A key that belongs to another certificate.
    write_certificate(&folder.0, &Trust::new());
    std::fs::write(folder.0.join("key.pem"), Trust::new().key).unwrap();
    let (code, _, error) = answer(&["--config", path, "--check"]);
    assert_eq!(code, Some(1));
    assert!(error.contains("cannot be used"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn g2_only_named_servers_can_be_reached() {
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "");
    for transport in BOTH {
        let other = Client::connect(transport, gateway.address, "other", &gateway.trust).await;
        assert!(
            matches!(other, Err(Refused::Code(4008, _))),
            "{transport:?}"
        );
        // An address in the path is not even a name.
        for path in [format!("/bt1/{}", echo.address), "/zone".into(), "/".into()] {
            let how = How::default();
            let refused =
                Client::connect_as(transport, gateway.address, &path, &gateway.trust, how).await;
            assert!(matches!(refused, Err(Refused::Silently(_))), "{path}");
        }
    }
    // A page of another version is told, whatever it speaks otherwise.
    for transport in BOTH {
        let how = How::default();
        let refused =
            Client::connect_as(transport, gateway.address, "/bt2/zone", &gateway.trust, how).await;
        assert!(matches!(refused, Err(Refused::Code(4009, _))));
    }
    assert_eq!(echo.count(), 0, "nothing reached the server");
    let name = "refused_total{reason=\"unknown_server\"}";
    gateway.until_number(name, |count| count == 2).await;
    let name = "refused_total{reason=\"wrong_path\"}";
    gateway.until_number(name, |count| count == 8).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn g3_every_session_has_its_own_socket_for_one_server_only() {
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "");
    for transport in BOTH {
        let mut one = gateway.connect(transport).await;
        let mut two = gateway.connect(transport).await;
        let first = echo.count();
        one.echo(b"one").await;
        two.echo(b"two").await;
        let heard = echo.heard.lock().unwrap()[first..].to_vec();
        let from = |data: &[u8]| heard.iter().find(|(_, one)| one == data).unwrap().0;
        let (socket, other) = (from(b"one"), from(b"two"));
        assert_ne!(socket, other);
        assert!(socket.ip().is_loopback());

        // A stranger who knows the port is not heard.
        let stranger = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        for _ in 0..20 {
            let _ = stranger.send_to(b"stranger", socket).await;
        }
        one.packet(&b"after"[..]).await;
        loop {
            let packet = one.next_packet().await;
            assert_ne!(packet, "stranger");
            if packet == "after" {
                break;
            }
        }
        // While the session lasts the port is taken. After it, it is free.
        assert!(UdpSocket::bind(socket).await.is_err());
        one.close(4000, "").await;
        until("the socket is closed", || {
            std::net::UdpSocket::bind(socket).is_ok()
        })
        .await;
        two.echo(b"still there").await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn g4_packets_pass_unchanged_in_both_directions() {
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "");
    let mut chance = Chance(4);
    for transport in BOTH {
        let mut client = gateway.connect(transport).await;
        if transport == Transport::WebTransport {
            client.grow(1200).await;
        }
        let largest = usize::from(match transport {
            Transport::WebTransport => client.limits.largest_datagram,
            Transport::WebSocket => client.limits.largest_packet,
        });
        for size in [0, 1, 2, 3, 63, 64, 500, 1200, largest - 1, largest] {
            let sent = chance.bytes(size);
            client.echo(&sent).await;
            let heard = echo.heard.lock().unwrap();
            assert_eq!(heard.last().unwrap().1, sent, "{transport:?} {size}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn g5_large_packets_take_the_stream_if_that_is_allowed() {
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "largest_packet = 5000", "");
    let mut client = gateway.connect(Transport::WebTransport).await;
    assert_eq!(client.limits.largest_packet, 5000);
    assert!(
        client.limits.largest_datagram >= 1100,
        "{:?}",
        client.limits
    );
    let large = Chance(5).bytes(5000);
    client.frame(Frame::Packet(large.clone().into())).await;
    let seen = soon("the packet", async {
        loop {
            match client.seen.recv().await {
                Some(Seen::Frame(Frame::Packet(data))) => return data,
                Some(Seen::Datagram(_)) => panic!("too large for a datagram"),
                _ => {}
            }
        }
    });
    assert_eq!(seen.await, large);
    assert_eq!(echo.heard.lock().unwrap().last().unwrap().1, large);

    // One byte more from the browser breaks the protocol.
    let larger = Frame::Packet(vec![0; 5001].into());
    client.frame(larger).await;
    assert_eq!(client.farewell().await.0, 4007);
}

#[tokio::test(flavor = "multi_thread")]
async fn g5_large_packets_are_dropped_and_counted_if_not() {
    // A server that answers with more than fits.
    let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let gateway = Gateway::new(server.local_addr().unwrap(), "large_packets = false", "");
    let mut client = gateway.connect(Transport::WebTransport).await;
    assert_eq!(client.limits.largest_packet, 0);
    client.packet(&b"hello"[..]).await;
    let mut buffer = [0; 100];
    let (_, from) = soon("hello", server.recv_from(&mut buffer)).await.unwrap();
    server.send_to(&[1; 3000], from).await.unwrap();
    server.send_to(b"small", from).await.unwrap();
    assert_eq!(client.next_packet().await, "small");
    let name = "dropped_total{reason=\"too_large\"}";
    gateway.until_number(name, |count| count == 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn g7_pages_that_are_not_listed_are_refused() {
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "");
    let same_host = Gateway::new(echo.address, "origins = [\"*\"]", "");
    for transport in BOTH {
        for origin in [Some("https://evil.example".to_owned()), None] {
            let how = How {
                origin: origin.clone(),
                ..How::default()
            };
            let refused = gateway.try_connect(transport, how.clone()).await;
            assert!(matches!(refused, Err(Refused::Silently(_))), "{origin:?}");
            assert!(same_host.try_connect(transport, how).await.is_ok());
        }
        assert!(gateway.try_connect(transport, How::default()).await.is_ok());
    }
    let name = "refused_total{reason=\"origin\"}";
    gateway.until_number(name, |count| count == 4).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn g8_sessions_are_limited_and_the_client_learns_why() {
    let echo = Echo::new().await;
    let limits = "sessions = 3\nsessions_per_address = 2";
    let gateway = Gateway::new(echo.address, "", limits);
    let from = |last| How {
        from: near(last),
        ..How::default()
    };
    for transport in BOTH {
        let mut first = gateway.try_connect(transport, from(1)).await.unwrap();
        let _second = gateway.try_connect(transport, from(1)).await.unwrap();
        let third = gateway.try_connect(transport, from(1)).await;
        assert!(matches!(third, Err(Refused::Code(4005, _))));
        let _other = gateway.try_connect(transport, from(2)).await.unwrap();
        let full = gateway.try_connect(transport, from(3)).await;
        assert!(matches!(full, Err(Refused::Code(4004, _))));
        first.close(4000, "").await;
        // The place is given back.
        soon("a place", async {
            while gateway.try_connect(transport, from(3)).await.is_err() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        drop((_second, _other, first));
        for name in ["webtransport", "websocket"] {
            let name = format!("sessions{{transport=\"{name}\"}}");
            gateway.until_number(&name, |count| count == 0).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn g8_new_sessions_have_a_speed_limit() {
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "new_sessions_per_address_per_minute = 6");
    let mut open = Vec::new();
    let refused = loop {
        match gateway
            .try_connect(Transport::WebSocket, How::default())
            .await
        {
            Ok(client) => open.push(client),
            Err(refused) => break refused,
        }
    };
    assert_eq!(open.len(), 2, "a third of a minute's worth at once");
    assert!(matches!(refused, Refused::Code(4006, _)), "{refused:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn g8_packets_above_the_limit_are_dropped_and_messages_wait() {
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "packets_per_second = 40");
    for transport in BOTH {
        let mut client = gateway.connect(transport).await;
        let before = echo.count();
        let dropped = "dropped_total{reason=\"over_limit\"}";
        let start = gateway.number(dropped);
        let began = std::time::Instant::now();
        // Not more at once than the queues hold, so that only the limit drops.
        for n in 0..60u8 {
            client.packet(vec![n]).await;
        }
        gateway.until_number(dropped, |count| count > start).await;
        let passed = echo.count() - before;
        let most = 40 + (began.elapsed().as_secs_f64() * 40.0) as usize + 1;
        assert!(passed <= most, "{passed} of {most}");

        // Messages are not lost: they are only slower.
        for n in 0..60u8 {
            client.frame(Frame::Message(vec![100, n].into())).await;
        }
        let messages = || {
            let heard = echo.heard.lock().unwrap();
            let all = heard[before..].iter().filter(|(_, data)| data.len() == 2);
            all.map(|(_, data)| data[1]).collect::<Vec<_>>()
        };
        until("all messages", || messages().len() == 60).await;
        assert!(messages().iter().copied().eq(0..60), "in order");
        assert!(
            began.elapsed() >= Duration::from_secs(1),
            "two seconds' worth"
        );
        client.close(4000, "").await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn g8_messages_that_wait_hold_up_no_packets() {
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "");
    for transport in BOTH {
        let mut client = gateway.connect(transport).await;
        client.echo(b"there").await;
        // Three times what a second allows.
        for n in 0..6u8 {
            client.frame(Frame::Message(vec![n; 60_000].into())).await;
        }
        let messages = || {
            let heard = echo.heard.lock().unwrap();
            heard
                .iter()
                .filter(|(_, data)| data.len() == 60_000)
                .count()
        };
        let before = messages();
        client.echo(b"beside the messages").await;
        let waiting = messages() - before;
        assert!(waiting < 6, "the messages were already through");
        let all = if transport == BOTH[0] { 6 } else { 12 };
        until("all messages", || messages() == all).await;
    }
}

/// The page says goodbye with its last words. They were promised to arrive.
#[tokio::test(flavor = "multi_thread")]
async fn g4_messages_before_an_orderly_end_arrive() {
    let echo = Echo::new().await;
    let gateway = Gateway::new(
        echo.address,
        "",
        "new_sessions_per_second = 1000\nnew_sessions_per_address_per_minute = 60000",
    );
    for transport in BOTH {
        let before = echo.count();
        for _ in 0..100 {
            let mut client = gateway.connect(transport).await;
            for n in 0..6u8 {
                client.frame(Frame::Message(vec![n; 10].into())).await;
            }
            client.close(4100, "").await;
        }
        until("all last words", || echo.count() - before == 600).await;
        // More than may be sent at once, so the rest takes a second or two.
        let mut client = gateway.connect(transport).await;
        for n in 0..6u8 {
            client.frame(Frame::Message(vec![n; 50_000].into())).await;
        }
        client.close(4100, "").await;
        until("long last words", || echo.count() - before == 606).await;
    }
    until("all codes", || {
        gateway.number("ended_total{code=\"other\"}") == 202
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn g4_a_message_of_the_stated_size_reaches_the_server() {
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "");
    for transport in BOTH {
        let mut client = gateway.connect(transport).await;
        let largest = client.limits.largest_message as usize;
        assert_eq!(largest, 65_507);
        let before = echo.count();
        let message = Chance(7).bytes(largest);
        client.frame(Frame::Message(message.clone().into())).await;
        until("the message", || echo.count() > before).await;
        assert!(echo.heard.lock().unwrap()[before].1 == message);
        // The gateway may end the session before it has read all of this.
        let larger = Frame::Message(vec![0; largest + 1].into());
        let _ = client.try_frame(larger).await;
        assert_eq!(client.farewell().await.0, 4007);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn g8_a_page_that_only_watches_stays_if_it_says_that_it_lives() {
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "idle_seconds = 2");
    for transport in BOTH {
        let mut client = gateway.connect(transport).await;
        assert_eq!(client.limits.idle_seconds, 2);
        let before = echo.count();
        let began = std::time::Instant::now();
        while began.elapsed() < Duration::from_secs(4) {
            client.frame(Frame::Alive).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        assert_eq!(echo.count(), before, "the game server hears nothing of it");
        client.echo(b"still here").await;
        assert_eq!(client.farewell().await.0, 4002);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn g9_a_token_goes_to_the_announcement_and_nowhere_else() {
    let echo = Echo::new().await;
    let listener = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let top = format!("announce = \"{}\"", listener.local_addr().unwrap());
    let gateway = Gateway::new(echo.address, &top, "");
    for transport in BOTH {
        let path = "/bt1/zone?ticket=abc%0A1";
        let how = How::default();
        let client = Client::connect_as(transport, gateway.address, path, &gateway.trust, how);
        let mut client = client.await.unwrap();
        client.echo(b"hello").await;
        client.close(4000, "").await;
        let mut lines = Vec::new();
        while !lines
            .last()
            .is_some_and(|line: &String| line.starts_with("bt1 close"))
        {
            let mut buffer = [0; 2000];
            let received = soon("a line", listener.recv_from(&mut buffer)).await;
            lines.push(String::from_utf8(buffer[..received.unwrap().0].to_vec()).unwrap());
        }
        assert!(lines[0].starts_with("bt1 open zone "), "{lines:?}");
        assert!(lines[0].ends_with(" ticket=abc%0A1"), "{lines:?}");
        assert!(!lines.last().unwrap().contains("ticket"));
    }
    let everything = gateway.numbers() + &gateway.log.lock().unwrap();
    assert!(!everything.contains("ticket"), "{everything}");
    let heard = echo.heard.lock().unwrap();
    assert!(heard.iter().all(|(_, data)| data == b"hello"));
}

#[tokio::test(flavor = "multi_thread")]
async fn g8_a_quiet_browser_is_told_and_removed() {
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "idle_seconds = 1");
    for transport in BOTH {
        let mut client = gateway.connect(transport).await;
        client.echo(b"alive").await;
        // A ping measures the delay. It is not playing.
        client.frame(Frame::Ping([1; 8])).await;
        assert_eq!(client.farewell().await.0, 4002, "{transport:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn g9_the_game_server_can_learn_who_is_behind_a_socket() {
    let echo = Echo::new().await;
    let listener = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let top = format!("announce = \"{}\"", listener.local_addr().unwrap());
    let gateway = Gateway::new(echo.address, &top, "");
    let next = async || {
        let mut buffer = [0; 300];
        let (size, from) = soon("a line", listener.recv_from(&mut buffer))
            .await
            .unwrap();
        assert!(from.ip().is_loopback());
        String::from_utf8(buffer[..size].to_vec()).unwrap()
    };
    for transport in BOTH {
        let mut client = gateway.connect(transport).await;
        let open = next().await;
        let before = echo.count();
        client.echo(b"hello").await;
        let socket = echo.heard.lock().unwrap()[before].0;
        let words: Vec<&str> = open.split(' ').collect();
        assert_eq!(words[..4], ["bt1", "open", "zone", &socket.to_string()]);
        let player: std::net::SocketAddr = words[4].parse().unwrap();
        assert_eq!(player.ip(), near(1));
        if transport == Transport::WebTransport {
            let port = client.quic().local_ip().map(|_| player.port());
            assert_ne!(port, Some(0));
        }
        client.close(4000, "").await;
        // `open` may have been repeated in between.
        let close = open.replace("open", "close");
        while next().await != close {}
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn g10_a_renewed_certificate_is_used_without_ending_sessions() {
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "");
    let mut before = Vec::new();
    for transport in BOTH {
        before.push(gateway.connect(transport).await);
    }
    // Halfway through a renewal the files do not fit together.
    let renewed = Trust::new();
    std::fs::write(gateway.folder.0.join("chain.pem"), &renewed.chain).unwrap();
    until("the mistake is reported", || {
        gateway.log.lock().unwrap().contains("keeping the old")
    })
    .await;
    drop(gateway.connect(Transport::WebTransport).await);

    write_certificate(&gateway.folder.0, &renewed);
    until("the renewal is reported", || {
        gateway.log.lock().unwrap().contains("was renewed")
    })
    .await;
    for transport in BOTH {
        let with = async |trust| Client::connect(transport, gateway.address, "zone", trust).await;
        assert!(with(&renewed).await.is_ok(), "{transport:?}");
        assert!(with(&gateway.trust).await.is_err(), "{transport:?}");
    }
    for client in &mut before {
        client.echo(b"still here").await;
    }
}

/// After a farewell the client has the next word. Until it has spoken, or two
/// seconds are over, the server ends nothing: a browser that sees any stream of a
/// session end may forget what it has not read yet. And when it has spoken, the
/// connection ends at once, because it keeps a place among the refusals.
#[tokio::test(flavor = "multi_thread")]
async fn g2_a_farewell_is_read_before_anything_ends() {
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "");
    let from = raw::socket(Ipv4Addr::LOCALHOST, &gateway.trust);
    for _ in 0..5 {
        let mut client = Raw::go(&from, gateway.address, Way::NoSuchServer)
            .await
            .unwrap();
        let said = client.whole_stream().await;
        assert!(said.ends_with(b"there is no server of that name"));
        let read = std::time::Instant::now();
        while read.elapsed() < Duration::from_millis(500) {
            assert!(!client.is_stopped().await, "after {:?}", read.elapsed());
            assert!(client.is_open(), "after {:?}", read.elapsed());
        }
        client.finish();
        let end = tokio::time::timeout(Duration::from_secs(1), client.quic.closed());
        assert!(end.await.is_ok(), "the server waits for nothing");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn g11_a_clean_stop_tells_every_browser() {
    let echo = Echo::new().await;
    let mut gateway = Gateway::new(echo.address, "", "");
    let mut clients = Vec::new();
    for transport in BOTH {
        clients.push(gateway.connect(transport).await);
    }
    gateway.ask_to_stop();
    for client in &mut clients {
        assert_eq!(client.farewell().await.0, 4001);
    }
    assert!(gateway.ended().await.success());
}

#[tokio::test(flavor = "multi_thread")]
async fn g11_a_server_that_is_gone_ends_sessions_after_a_patience() {
    let echo = Echo::new().await;
    let address = echo.address;
    let gateway = Gateway::new(address, "", "server_gone_seconds = 2");
    let mut clients = Vec::new();
    for transport in BOTH {
        let mut client = gateway.connect(transport).await;
        client.echo(b"there").await;
        clients.push(client);
    }
    echo.stop().await;
    // A short absence, for example a restart, ends nothing.
    for client in &mut clients {
        for _ in 0..5 {
            client.packet(&b"anybody?"[..]).await;
        }
    }
    let socket = soon("the port", async {
        loop {
            match UdpSocket::bind(address).await {
                Ok(socket) => return socket,
                Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    })
    .await;
    for client in &mut clients {
        client.packet(&b"back?"[..]).await;
        let mut buffer = [0; 100];
        let from = loop {
            let received = soon("back?", socket.recv_from(&mut buffer)).await;
            if let Ok((size, from)) = received
                && &buffer[..size] == b"back?"
            {
                break from;
            }
        };
        socket.send_to(b"back!", from).await.unwrap();
        while client.next_packet().await != "back!" {}
    }
    // A long one does, and not at the first report.
    drop(socket);
    for mut client in clients {
        let began = std::time::Instant::now();
        let farewell = loop {
            if client.quiet_packet().await.is_err() {
                break client.farewell().await;
            }
            match tokio::time::timeout(Duration::from_millis(50), client.farewell()).await {
                Ok(farewell) => break farewell,
                Err(_) => assert!(began.elapsed() < PATIENCE),
            }
        };
        assert_eq!(farewell.0, 4003);
        assert!(
            began.elapsed() >= Duration::from_millis(1900),
            "{:?}",
            began.elapsed()
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn g12_numbers_are_right_and_nothing_holds_addresses() {
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "");
    for (transport, name) in [
        (Transport::WebTransport, "webtransport"),
        (Transport::WebSocket, "websocket"),
    ] {
        let to_server = gateway.number("packets_total{direction=\"to_server\"}");
        let bytes = gateway.number("bytes_total{direction=\"to_browser\"}");
        let mut client = gateway.connect(transport).await;
        // The client may know a moment before the numbers do.
        let running = format!("sessions{{transport=\"{name}\"}}");
        gateway.until_number(&running, |count| count == 1).await;
        client.frame(Frame::Message(vec![7; 50].into())).await;
        client.next_packet().await;
        let name = "packets_total{direction=\"to_server\"}";
        gateway
            .until_number(name, |count| count == to_server + 1)
            .await;
        let name = "bytes_total{direction=\"to_browser\"}";
        gateway
            .until_number(name, |count| count == bytes + 50)
            .await;
        client.close(4123, "secret words").await;
        gateway.until_number(&running, |count| count == 0).await;
    }
    until("the log", || {
        gateway.log.lock().unwrap().contains("session 2 ended")
    })
    .await;
    assert_eq!(gateway.number("ended_total{code=\"other\"}"), 2);
    let everything = gateway.numbers() + &gateway.log.lock().unwrap();
    assert!(!everything.contains("127.0.0.1"), "{everything}");
    assert!(!everything.contains("secret"), "{everything}");

    let open = Gateway::new(echo.address, "log_addresses = true", "");
    let _client = open.connect(Transport::WebSocket).await;
    until("the address", || {
        open.log.lock().unwrap().contains(" from 127.0.0.1:")
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn g8_everybody_behind_one_address_can_arrive_at_once() {
    let echo = Echo::new().await;
    let limits = "sessions_per_address = 60\nnew_sessions_per_second = 1000\n\
                  new_sessions_per_address_per_minute = 6000\nhandshake_seconds = 60";
    let gateway = Gateway::new(echo.address, "", limits);
    let (at, trust) = (gateway.address, gateway.trust.clone());
    let mut all = Vec::new();
    for n in 0..60 {
        let trust = trust.clone();
        let one = async move { Client::connect(BOTH[n % 2], at, "zone", &trust).await };
        all.push(tokio::spawn(one));
    }
    let mut clients = Vec::new();
    for one in all {
        clients.push(one.await.unwrap().unwrap());
    }
    assert_eq!(gateway.number("refused_total{reason=\"busy\"}"), 0);
}
