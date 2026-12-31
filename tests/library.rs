//! The library in the test's own process.

mod common;

use browser_transport::frame::Frame;
use browser_transport::{
    Closed, Code, Incoming, Listener, QueueLimits, Rules, SendError, Session, SessionLimits,
    Transport, WebSocket,
};
use common::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite;

/// Connects a client and accepts it.
async fn pair(listener: &mut Listener, trust: &Trust, transport: Transport) -> (Client, Session) {
    let at = listener.address();
    let (client, session) = tokio::join!(Client::connect(transport, at, "zone", trust), async {
        let request = listener.accept().await.unwrap();
        request.accept().await.unwrap()
    });
    (client.unwrap(), session)
}

#[tokio::test(flavor = "multi_thread")]
async fn l1_a_request_shows_what_is_needed_to_decide() {
    let (mut listener, trust) = listen(Rules::default());
    let at = listener.address();
    for transport in BOTH {
        let trust = trust.clone();
        let client = tokio::spawn(async move {
            let how = How {
                from: near(7),
                ..How::default()
            };
            Client::connect_as(transport, at, "/bt1/some-zone", &trust, how).await
        });
        let request = listener.accept().await.unwrap();
        assert_eq!(request.path(), "/bt1/some-zone");
        assert_eq!(request.name(), "some-zone");
        assert_eq!(request.origin(), Some(PAGE));
        assert_eq!(request.host(), at.to_string());
        assert_eq!(request.remote_address().ip(), near(7));
        assert_eq!(request.transport(), transport);
        request.turn_away(Code(4200), "not today").await;
        let refused = client.await.unwrap().err();
        assert_eq!(refused, Some(Refused::Code(4200, "not today".into())));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn l1_l2_packets_and_messages_are_the_same_on_both_transports() {
    let (mut listener, trust) = listen(Rules::default());
    for transport in BOTH {
        let (mut client, session) = pair(&mut listener, &trust, transport).await;
        assert_eq!(session.transport(), transport);
        client
            .frame(Frame::Message("from the browser".into()))
            .await;
        let got = soon("a message", session.recv()).await;
        assert_eq!(got, Some(Incoming::Message("from the browser".into())));

        // Many messages, of every size up to the largest, arrive in order.
        let largest = SessionLimits::default().largest_message;
        let sizes: Vec<usize> = (0..150).map(|n| n * n % 3000).chain([largest]).collect();
        let sending = async {
            for size in &sizes {
                session
                    .send_message(vec![*size as u8; *size])
                    .await
                    .unwrap();
            }
        };
        let reading = async {
            for size in &sizes {
                assert_eq!(client.next_message().await, vec![*size as u8; *size]);
            }
        };
        tokio::join!(sending, reading);
        let larger = session.send_message(vec![0; largest + 1]).await;
        assert_eq!(larger, Err(SendError::TooLarge(largest)));

        soon("a packet", async {
            loop {
                client.packet("?").await;
                let wait = tokio::time::timeout(Duration::from_millis(300), session.recv());
                if let Ok(Some(Incoming::Packet(data))) = wait.await {
                    assert_eq!(data, "?");
                    return;
                }
            }
        })
        .await;
        session.send("!").unwrap();
        assert_eq!(client.next_packet().await, "!");
    }
}

/// With one thread, nothing else runs between the start of a session and the
/// first message of the program.
#[tokio::test]
async fn l1_the_limits_come_before_what_the_program_says_at_once() {
    let (mut listener, trust) = listen(Rules::default());
    for transport in BOTH {
        let at = listener.address();
        let (client, _session) =
            tokio::join!(Client::connect(transport, at, "zone", &trust), async {
                let request = listener.accept().await.unwrap();
                let session = request.accept().await.unwrap();
                session.try_send_message("hello").unwrap();
                session
            });
        // The client takes nothing else for the first frame.
        let mut client = client.unwrap_or_else(|error| panic!("{transport:?}: {error:?}"));
        assert_eq!(client.next_message().await, "hello");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn l1_both_sides_can_end_a_session_and_say_why() {
    let (mut listener, trust) = listen(Rules::default());
    for transport in BOTH {
        let (mut client, session) = pair(&mut listener, &trust, transport).await;
        client.close(4111, "bye").await;
        let end = soon("the end", session.closed()).await;
        assert_eq!(end, Closed::There(Code(4111), "bye".into()));
        assert_eq!(session.recv().await, None);
        assert_eq!(session.send("x"), Err(SendError::Closed));
        assert_eq!(session.try_send_message("x"), Err(SendError::Closed));

        // What was sent before the end arrives before the end.
        let (mut client, session) = pair(&mut listener, &trust, transport).await;
        for n in 0..50u8 {
            session.send_message(vec![n; 1000]).await.unwrap();
        }
        session.close(Code(4222), "the match is over");
        for n in 0..50u8 {
            assert_eq!(client.next_message().await, vec![n; 1000]);
        }
        assert_eq!(client.farewell().await, (4222, "the match is over".into()));

        // Dropping the session ends it as well.
        let (mut client, session) = pair(&mut listener, &trust, transport).await;
        drop(session);
        assert_eq!(client.farewell().await.0, 4000);
    }
}

/// A browser that vanishes, or whose goodbye is lost, is found by its silence.
/// Until then its session lasts, whatever else happens.
#[tokio::test(flavor = "multi_thread")]
async fn l1_a_browser_whose_goodbye_is_lost_is_released_after_the_silence() {
    let (mut listener, trust) = listen(Rules {
        silence: Duration::from_secs(2),
        ..Rules::default()
    });
    let (address, network) = bad_network(listener.address(), Weather::default(), 1).await;
    let how = How::default();
    let connect = Client::connect_as(BOTH[0], address, "/bt1/zone", &trust, how);
    let accept = async { listener.accept().await.unwrap().accept().await.unwrap() };
    let (client, session) = tokio::join!(connect, accept);
    network
        .blocked
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let began = Instant::now();
    drop(client);
    let end = soon("the end", session.closed()).await;
    assert_eq!(end, Closed::Lost("the connection fell silent"));
    // The last packet before the pause may be a little older than the pause.
    assert!(began.elapsed() > Duration::from_secs(1));
    assert_eq!(session.send("x"), Err(SendError::Closed));
}

#[tokio::test(flavor = "multi_thread")]
async fn l1_what_arrived_before_the_end_can_be_read_after_it() {
    let (mut listener, trust) = listen(Rules::default());
    for transport in BOTH {
        let (mut client, session) = pair(&mut listener, &trust, transport).await;
        for n in 0..10u8 {
            client.frame(Frame::Message(vec![n].into())).await;
        }
        client.close(4100, "").await;
        soon("the end", session.closed()).await;
        for n in 0..10u8 {
            assert_eq!(session.recv_message().await, Some(vec![n].into()));
        }
        assert_eq!(session.recv_message().await, None);
        assert_eq!(session.recv_packet().await, None);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn l1_packets_and_messages_can_be_read_by_two_tasks() {
    let (mut listener, trust) = listen(Rules::default());
    for transport in BOTH {
        let (mut client, session) = pair(&mut listener, &trust, transport).await;
        let other = session.clone();
        let messages = tokio::spawn(async move {
            for n in 0..200u8 {
                assert_eq!(other.recv_message().await, Some(vec![n].into()));
            }
        });
        let packets = tokio::spawn(async move { while session.recv_packet().await.is_some() {} });
        for n in 0..200u8 {
            client.packet("?").await;
            client.frame(Frame::Message(vec![n].into())).await;
        }
        soon("all messages", messages).await.unwrap();
        client.close(4000, "").await;
        soon("the end", packets).await.unwrap();
    }
}

/// Some browsers deliver nothing more after an empty datagram.
#[tokio::test(flavor = "multi_thread")]
async fn l2_g4_an_empty_packet_never_leaves_as_an_empty_datagram() {
    for large_packets in [true, false] {
        let limits = SessionLimits {
            large_packets,
            ..SessionLimits::default()
        };
        let (mut listener, trust) = listen(Rules {
            session: limits,
            ..Rules::default()
        });
        let (mut client, session) = pair(&mut listener, &trust, Transport::WebTransport).await;
        session.send("").unwrap();
        // The sizes may be told again at any time, when the path is measured.
        let mut next = async || {
            soon("a packet", async {
                loop {
                    match client.seen.recv().await {
                        Some(Seen::Frame(Frame::Limits(_))) => {}
                        other => return other,
                    }
                }
            })
            .await
        };
        assert_eq!(next().await, Some(Seen::Frame(Frame::Packet("".into()))));
        session.send("next").unwrap();
        assert_eq!(next().await, Some(Seen::Datagram("next".into())));

        // From a client both ways are understood, whatever else is allowed.
        client.frame(Frame::Packet("".into())).await;
        let got = soon("a frame", session.recv()).await;
        assert_eq!(got, Some(Incoming::Packet("".into())));
        client.packet("").await;
        let got = soon("a datagram", session.recv()).await;
        assert_eq!(got, Some(Incoming::Packet("".into())));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn l2_a_client_that_finishes_its_side_has_ended_the_session() {
    let (mut listener, trust) = listen(Rules::default());
    let (mut client, session) = pair(&mut listener, &trust, Transport::WebTransport).await;
    client.finish().await;
    let end = soon("the end", session.closed()).await;
    assert_eq!(end, Closed::There(Code::DONE, String::new()));
}

#[tokio::test(flavor = "multi_thread")]
async fn l2_frames_of_a_later_version_are_skipped_up_to_the_largest_size() {
    let small = SessionLimits {
        largest_message: 100,
        largest_packet: 100,
        ..SessionLimits::default()
    };
    for limits in [SessionLimits::default(), small] {
        let (mut listener, trust) = listen(Rules {
            session: limits,
            ..Rules::default()
        });
        let most = 1 + limits.largest_message.max(1024);
        for transport in BOTH {
            let framed = |size: usize| {
                let mut frame = vec![9; size];
                if transport == Transport::WebTransport {
                    frame.splice(..0, (size as u32).to_be_bytes());
                }
                frame
            };
            let (mut client, session) = pair(&mut listener, &trust, transport).await;
            client.raw(framed(most)).await;
            client.frame(Frame::Message("after".into())).await;
            let next = soon("a message", session.recv()).await;
            assert_eq!(next, Some(Incoming::Message("after".into())));
            client.raw(framed(most + 1)).await;
            assert_eq!(client.farewell().await.0, 4007);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn l2_a_websocket_close_is_answered_with_the_same_code() {
    use futures_util::{SinkExt, StreamExt};
    use tungstenite::protocol::{CloseFrame, Message};
    let (mut listener, trust) = listen(Rules::default());
    let address = listener.address();
    for with_a_frame in [false, true] {
        let client = async {
            let stream = tls(address, &trust, near(1)).await.unwrap();
            let request = tungstenite::client::IntoClientRequest::into_client_request(format!(
                "wss://{address}/bt1/zone"
            ));
            let done = tokio_tungstenite::client_async(request.unwrap(), stream);
            done.await.unwrap().0
        };
        let accept = async { listener.accept().await.unwrap().accept().await.unwrap() };
        let (mut client, session) = tokio::join!(client, accept);
        let close = CloseFrame {
            code: 4123.into(),
            reason: "".into(),
        };
        let goodbye = if with_a_frame {
            Message::Binary(Frame::Close(Code(4123), String::new()).encode())
        } else {
            Message::Close(Some(close))
        };
        client.send(goodbye).await.unwrap();
        let answer = soon("an answer", async {
            loop {
                match client.next().await {
                    Some(Ok(Message::Close(answer))) => return answer,
                    Some(Ok(_)) => {}
                    other => panic!("{other:?}"),
                }
            }
        });
        assert_eq!(answer.await.map(|close| u16::from(close.code)), Some(4123));
        let end = session.closed().await;
        assert_eq!(end, Closed::There(Code(4123), String::new()));
    }
}

/// What a browser still sends when it has said goodbye must not cost it the
/// answer. A system resets a connection that is closed with something unread.
#[tokio::test(flavor = "multi_thread")]
async fn l2_the_answer_to_a_goodbye_survives_what_comes_after_it() {
    use futures_util::{SinkExt, StreamExt};
    use tungstenite::protocol::Message;
    let (mut listener, trust) = listen(Rules::default());
    let address = listener.address();
    for _ in 0..20 {
        let client = async {
            let stream = tls(address, &trust, near(1)).await.unwrap();
            let url = format!("wss://{address}/bt1/zone");
            let request = tungstenite::client::IntoClientRequest::into_client_request(url);
            let done = tokio_tungstenite::client_async(request.unwrap(), stream);
            done.await.unwrap().0
        };
        let accept = async { listener.accept().await.unwrap().accept().await.unwrap() };
        let (mut client, _session) = tokio::join!(client, accept);
        let goodbye = Frame::Close(Code(4123), String::new()).encode();
        client.feed(Message::Binary(goodbye)).await.unwrap();
        for _ in 0..50 {
            client
                .feed(Message::Binary(vec![1; 1000].into()))
                .await
                .unwrap();
        }
        client.flush().await.unwrap();
        // The answer waits here while the rest arrives there.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let answer = soon("an answer", async {
            loop {
                match client.next().await {
                    Some(Ok(Message::Close(answer))) => return answer,
                    Some(Ok(_)) => {}
                    other => panic!("{other:?}"),
                }
            }
        });
        assert_eq!(answer.await.map(|close| u16::from(close.code)), Some(4123));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn l1_a_token_in_the_address_reaches_the_program() {
    let (mut listener, trust) = listen(Rules::default());
    let at = listener.address();
    let longest = "t".repeat(1024);
    for transport in BOTH {
        for (behind, expected) in [
            ("?token=a%20b&c", Some("token=a%20b&c")),
            ("?a?b", Some("a?b")),
            ("?", None),
            ("", None),
            (&*format!("?{longest}"), Some(&*longest)),
        ] {
            let path = format!("/bt1/zone{behind}");
            let connect = Client::connect_as(transport, at, &path, &trust, How::default());
            let accept = async {
                let request = listener.accept().await.unwrap();
                assert_eq!((request.path(), request.name()), ("/bt1/zone", "zone"));
                assert_eq!(request.query(), expected);
                assert!(expected.is_none_or(|token| !format!("{request:?}").contains(token)));
                request.accept().await.unwrap()
            };
            let (client, _session) = tokio::join!(connect, accept);
            client.unwrap();
        }
        // Too long is refused like any wrong path, before the program sees it.
        let path = format!("/bt1/zone?{longest}t");
        let refused = Client::connect_as(transport, at, &path, &trust, How::default()).await;
        assert!(matches!(refused, Err(Refused::Silently(_))));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn l3_a_browser_that_does_does_not_read_is_limited_and_slows_nobody() {
    let limits = SessionLimits {
        reliable_bytes: 128 * 1024,
        largest_message: 32 * 1024,
        ..SessionLimits::default()
    };
    let (mut listener, trust) = listen(Rules {
        session: limits,
        ..Rules::default()
    });
    // This one speaks TCP and TLS and then never reads again.
    let address = listener.address();
    let deaf = async {
        let stream = tls(address, &trust, near(2)).await.unwrap();
        let request = tungstenite::client::IntoClientRequest::into_client_request(format!(
            "wss://{address}/bt1/zone"
        ));
        let done = tokio_tungstenite::client_async(request.unwrap(), stream);
        done.await.unwrap().0
    };
    let accept = async { listener.accept().await.unwrap().accept().await.unwrap() };
    let (_deaf, slow) = tokio::join!(deaf, accept);
    let (mut client, quick) = pair(&mut listener, &trust, Transport::WebTransport).await;

    // Fill everything between here and there.
    let full = soon("a full queue", async {
        loop {
            match slow.try_send_message(vec![1; 16 * 1024]) {
                Ok(()) => tokio::task::yield_now().await,
                Err(error) => {
                    // Full, and it stays so: the system has taken what it takes.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    if slow.try_send_message(vec![1; 16 * 1024]).is_err() {
                        return error;
                    }
                }
            }
        }
    })
    .await;
    assert_eq!(full, SendError::Full);
    for _ in 0..10_000 {
        slow.send(vec![2; 1000]).unwrap();
    }
    let dropped = slow.quality().dropped_outgoing;
    assert!(dropped >= 10_000 - 64, "{dropped}");

    // The other session does not notice.
    let mut times = Vec::new();
    for n in 0..200u8 {
        let began = Instant::now();
        slow.send(vec![3; 1000]).unwrap();
        quick.send_message(vec![n]).await.unwrap();
        assert_eq!(client.next_message().await, vec![n]);
        times.push(began.elapsed());
    }
    // The middle, because one slow moment of the computer proves nothing.
    times.sort();
    assert!(times[100] < Duration::from_millis(100), "{times:?}");

    // A waiting message gives up when the session ends.
    let waiting = slow.clone();
    let waiting = tokio::spawn(async move { waiting.send_message(vec![0; 32 * 1024]).await });
    slow.close(Code::DONE, "");
    let result = soon("the end of waiting", waiting).await.unwrap();
    assert_eq!(result, Err(SendError::Closed));
}

#[tokio::test(flavor = "multi_thread")]
async fn l3_a_program_that_does_not_read_loses_old_packets_only() {
    let limits = SessionLimits {
        incoming: QueueLimits {
            packets: 10,
            bytes: 10_000,
            age: Duration::from_secs(60),
        },
        incoming_messages: 2,
        ..SessionLimits::default()
    };
    let (mut listener, trust) = listen(Rules {
        session: limits,
        ..Rules::default()
    });
    // On WebSocket nothing is lost on the way, so the count is exact.
    let (mut client, session) = pair(&mut listener, &trust, Transport::WebSocket).await;
    for n in 0..30u8 {
        client.packet(vec![n]).await;
    }
    until("the packets", || session.quality().dropped_incoming == 20).await;
    for n in 20..30u8 {
        assert_eq!(session.recv().await, Some(Incoming::Packet(vec![n].into())));
    }
    // Messages wait at the browser instead.
    let sending = async {
        for n in 0..20u8 {
            client.frame(Frame::Message(vec![n].into())).await;
        }
    };
    let reading = async {
        for n in 0..20u8 {
            let next = soon("a message", session.recv()).await;
            assert_eq!(next, Some(Incoming::Message(vec![n].into())));
        }
    };
    tokio::join!(sending, reading);
}

/// On WebSocket a full inbox stops the reading, and with it the answers to
/// keep-alives. The program is slow then, not the browser gone.
#[tokio::test(flavor = "multi_thread")]
async fn l3_a_slow_program_does_not_lose_the_browser() {
    let (mut listener, trust) = listen(Rules {
        silence: Duration::from_secs(1),
        ..Rules::default()
    });
    for transport in BOTH {
        let (mut client, session) = pair(&mut listener, &trust, transport).await;
        for n in 0..40u8 {
            client.frame(Frame::Message(vec![n].into())).await;
        }
        // Longer than a silence may last.
        let ended = tokio::time::timeout(Duration::from_millis(3500), session.closed()).await;
        assert!(ended.is_err(), "{transport:?}: {ended:?}");
        for n in 0..40u8 {
            let next = soon("a message", session.recv()).await;
            assert_eq!(next, Some(Incoming::Message(vec![n].into())));
        }
        client.echo_from(&session).await;
        if transport == Transport::WebSocket {
            // Real silence is still noticed.
            client.fall_silent();
            let end = soon("the end of a silent browser", session.closed()).await;
            assert_eq!(end, Closed::Lost("the connection fell silent"));
        }
    }
}

/// When a packet of ours reaches nobody, the system reports it to our socket.
/// On Windows that is an error of the next receiving, which must not end the
/// endpoint that all browsers share.
#[tokio::test(flavor = "multi_thread")]
async fn l1_reports_about_packets_that_reached_nobody_do_not_end_the_listener() {
    let (mut listener, trust) = listen(Rules::default());
    // A server that answers in the same way, to see that there are reports.
    let plain = std::net::UdpSocket::bind((near(1), 0)).unwrap();
    plain
        .set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let plain_at = plain.local_addr().unwrap();
    let reports = Arc::new(AtomicU32::new(0));
    let counted = reports.clone();
    let answering = std::thread::spawn(move || {
        let mut buffer = [0; 2000];
        loop {
            match plain.recv_from(&mut buffer) {
                Ok((size, from)) => drop(plain.send_to(&buffer[..size], from)),
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {
                    counted.fetch_add(1, Relaxed);
                }
                Err(_) => return,
            }
        }
    });
    // An unknown version of QUIC, which is answered at once (RFC 9000, 6.1). Many
    // from each socket, so that it is closed before the last answers come.
    let mut packet = vec![0; 1200];
    packet[..7].copy_from_slice(&[0xc0, 0x1a, 0x2a, 0x3a, 0x4a, 1, 7]);
    let began = Instant::now();
    for round in 0.. {
        for to in [listener.address(), plain_at] {
            let gone = std::net::UdpSocket::bind((near(1), 0)).unwrap();
            for _ in 0..20 {
                gone.send_to(&packet, to).unwrap();
            }
        }
        // Linux tells only sockets with one fixed peer.
        let enough = reports.load(Relaxed) >= 100 || !cfg!(windows);
        if round >= 50 && enough {
            break;
        }
        assert!(began.elapsed() < PATIENCE, "the system reports nothing");
    }
    answering.join().unwrap();
    println!("{} reports", reports.load(Relaxed));
    let (mut client, session) = pair(&mut listener, &trust, Transport::WebTransport).await;
    client.echo_from(&session).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn l4_the_quality_of_a_connection_is_known() {
    let (mut listener, trust) = listen(Rules {
        silence: Duration::from_secs(1),
        ..Rules::default()
    });
    for transport in BOTH {
        let (mut client, session) = pair(&mut listener, &trust, transport).await;
        until("a round trip", || session.quality().round_trip.is_some()).await;
        let quality = session.quality();
        assert!(quality.round_trip.unwrap() > Duration::ZERO);
        match transport {
            Transport::WebTransport => {
                assert!(quality.loss.is_some_and(|loss| (0.0..=1.0).contains(&loss)));
                // What the server says is what it knows, and it grows.
                client.grow(1300).await;
                assert!(session.quality().largest_datagram >= 1300);
            }
            Transport::WebSocket => {
                assert_eq!(quality.loss, None);
                assert_eq!(quality.largest_datagram, 0);
                assert_eq!(quality.largest_packet, 1400);
            }
        }
        // Keep-alives are answered below the program, so a quiet one lives on.
        client.frame(Frame::Ping([5; 8])).await;
        soon("a pong", async {
            loop {
                if let Some(Seen::Frame(Frame::Pong(content, round_trip))) =
                    client.seen.recv().await
                {
                    assert_eq!(content, [5; 8]);
                    assert!((1..1_000_000).contains(&round_trip), "{round_trip}");
                    return;
                }
            }
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn e3_an_unproven_address_is_asked_to_prove_itself() {
    let (mut listener, trust) = listen(Rules {
        retry_above: 0,
        ..Rules::default()
    });
    let (mut client, session) = pair(&mut listener, &trust, Transport::WebTransport).await;
    session.send_message("welcome").await.unwrap();
    assert_eq!(client.next_message().await, "welcome");
    // The first flight of a client may be more than one packet.
    assert!(listener.handshakes().retried >= 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn g6_websocket_without_tls_is_for_this_computer_only() {
    let rules = Rules {
        websocket: WebSocket::Plain,
        ..Rules::default()
    };
    let certificate = Trust::new().certificate();
    let refused = Listener::bind("0.0.0.0:0".parse().unwrap(), &certificate, rules);
    assert_eq!(
        refused.err().map(|error| error.kind()),
        Some(std::io::ErrorKind::InvalidInput)
    );
}

#[test]
fn g10_the_certificate_for_this_computer_follows_the_rules_of_browsers() {
    use wtransport::tls::Certificate as Parsed;
    let (_, hash) = browser_transport::Certificate::for_this_computer().unwrap();
    let (_, other) = browser_transport::Certificate::for_this_computer().unwrap();
    assert_ne!(hash, other, "made anew each time");
    // The same call as in the library, looked at from outside.
    let trust = Trust::new();
    let der = Parsed::from_der(trust.der().to_vec()).unwrap();
    let bytes = der.der();
    let holds = |part: &[u8]| bytes.windows(part.len()).any(|window| window == part);
    // id-ecPublicKey with prime256v1, and version 3 (RFC 5280, RFC 5480).
    assert!(holds(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01]));
    assert!(holds(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07]));
    assert!(holds(&[0xa0, 0x03, 0x02, 0x01, 0x02]));
}

#[tokio::test(flavor = "multi_thread")]
async fn g6_udp_and_tcp_always_find_a_common_port() {
    let certificate = Trust::new().certificate();
    let mut all = Vec::new();
    for _ in 0..300 {
        let any = (near(1), 0).into();
        let listener = Listener::bind(any, &certificate, Rules::default()).unwrap();
        let address = listener.address();
        assert!(std::net::TcpStream::connect(address).is_ok());
        assert!(std::net::UdpSocket::bind(address).is_err());
        all.push(listener);
    }
}

/// Others hold thousands of ports, in long rows, and Windows reserves some.
#[tokio::test(flavor = "multi_thread")]
async fn g6_a_common_port_is_found_on_a_crowded_computer() {
    let certificate = Trust::new().certificate();
    let any = std::net::SocketAddr::from((near(1), 0));
    // Many systems allow a program no more than 1,024 open files.
    let others = if cfg!(windows) { 1000 } else { 100 };
    for _ in 0..20 {
        let udp = (0..others).map(|_| std::net::UdpSocket::bind(any).ok());
        let udp: Vec<_> = udp.collect();
        let tcp = (0..others).map(|_| std::net::TcpListener::bind(any).ok());
        let tcp: Vec<_> = tcp.collect();
        for _ in 0..40 {
            Listener::bind(any, &certificate, Rules::default()).unwrap();
        }
        drop((udp, tcp));
    }
}

#[test]
fn g10_a_certificate_outside_its_time_is_refused_with_its_dates() {
    use wtransport::tls::self_signed::time::OffsetDateTime;
    // Valid for one day in 2020.
    let old = wtransport::Identity::self_signed_builder()
        .subject_alt_names(["localhost"])
        .validity_period(
            OffsetDateTime::from_unix_timestamp(1_577_836_800).unwrap(),
            OffsetDateTime::from_unix_timestamp(1_577_923_200).unwrap(),
        )
        .build()
        .unwrap();
    let chain = old.certificate_chain().as_slice()[0].to_pem();
    let key = old.private_key().to_secret_pem();
    let refused = browser_transport::Certificate::from_pem(chain.as_bytes(), key.as_bytes());
    let text = refused.unwrap_err().to_string();
    assert!(text.contains("2020") && text.contains("not now"), "{text}");

    // Browsers accept a certificate by its hash for at most two weeks.
    let (new, _) = browser_transport::Certificate::for_this_computer().unwrap();
    let left = new
        .valid_until()
        .duration_since(std::time::SystemTime::now());
    let days = left.unwrap().as_secs_f64() / 86_400.0;
    assert!((12.9..=14.0).contains(&days), "{days}");
}
