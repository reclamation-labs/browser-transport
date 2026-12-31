//! A bad network between browser and gateway, the same one in every run.

mod common;

use browser_transport::frame::Frame;
use browser_transport::{Rules, Transport};
use common::*;
use std::collections::HashSet;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

const PACKETS: u32 = 1000;
const PAUSE: Duration = Duration::from_secs(2);

#[tokio::test(flavor = "multi_thread")]
async fn e2_packets_stay_whole_and_messages_arrive_in_order() {
    let echo = Echo::new().await;
    let gateway = Gateway::new(echo.address, "", "packets_per_second = 5000");
    let weather = Weather {
        loss_up: 0.05,
        loss_down: 0.05,
        repeat: 0.05,
        delay: Duration::from_millis(15),
        jitter: Duration::from_millis(20),
    };
    let (address, counts) = bad_network(gateway.address, weather, 20_261_230).await;
    let how = How::default();
    let trust = &gateway.trust;
    let to = "/bt1/zone";
    let client = Client::connect_as(Transport::WebTransport, address, to, trust, how);
    let mut client = client.await.unwrap();

    // Packets hold their number and bytes that follow from it.
    let packet = |number: u32| {
        let mut data = number.to_be_bytes().to_vec();
        let size = if number.is_multiple_of(20) {
            1000
        } else {
            number as usize % 200
        };
        data.extend(Chance(number.into()).bytes(size));
        data
    };
    // A game's pace. Far above it, congestion control would hold packets back,
    // and this test is about what the network does.
    let mut every = tokio::time::interval(Duration::from_millis(4));
    // A slow computer sends more slowly, not in bursts.
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut seen = Vec::new();
    let mut messages = 0;
    for number in 0..PACKETS {
        every.tick().await;
        client.packet(packet(number)).await;
        if number.is_multiple_of(5) {
            let mut data = vec![0xff; 4];
            data.extend((number / 5).to_be_bytes());
            client.frame(Frame::Message(data.into())).await;
            messages += 1;
        }
        while let Ok(one) = client.seen.try_recv() {
            seen.push(one);
        }
    }
    // Every message reached the UDP server, once and in order.
    let heard = || {
        let heard = echo.heard.lock().unwrap();
        let all = heard
            .iter()
            .filter(|(_, data)| data.starts_with(&[0xff; 4]));
        all.map(|(_, data)| u32::from_be_bytes(data[4..].try_into().unwrap()))
            .collect::<Vec<_>>()
    };
    until("all messages", || heard().len() >= messages).await;
    assert!(heard().into_iter().eq(0..messages as u32));

    // The packets that arrived there and back are whole.
    let whole = |data: &[u8]| {
        let number = u32::from_be_bytes(data[..4].try_into().unwrap());
        assert_eq!(data, packet(number), "packet {number} was changed");
        number
    };
    let there: Vec<u32> = echo
        .heard
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, data)| !data.starts_with(&[0xff; 4]))
        .map(|(_, data)| whole(data))
        .collect();
    let distinct: HashSet<u32> = there.iter().copied().collect();
    let share = distinct.len() as f64 / f64::from(PACKETS);
    println!("{share:.3} of the packets reached the server");
    // Five percent are lost on the way, and a few more still wait at the sender,
    // whose congestion control slows down when packets are lost.
    assert!((0.8..0.99).contains(&share), "{share}");
    // QUIC takes a repeated packet only once.
    assert_eq!(distinct.len(), there.len(), "none came twice");
    assert!(
        !there.is_sorted(),
        "independent packets overtake each other"
    );
    let mut back = HashSet::new();
    for one in seen {
        if let Seen::Datagram(data) | Seen::Frame(Frame::Packet(data)) = one
            && !data.starts_with(&[0xff; 4])
        {
            back.insert(whole(&data));
        }
    }
    assert!(back.is_subset(&distinct));
    assert!(back.len() > PACKETS as usize / 2, "{}", back.len());
    assert!(counts.lost.load(Relaxed) > 0 && counts.repeated.load(Relaxed) > 0);
}

/// Nothing old may arrive, also after the network was away: what waited too
/// long is worth less than what is sent now.
#[tokio::test(flavor = "multi_thread")]
async fn e2_l3_after_a_pause_of_the_network_only_fresh_packets_arrive() {
    let (mut listener, trust) = listen(Rules::default());
    let (address, network) = bad_network(listener.address(), Weather::default(), 7).await;
    let connect = Client::connect_as(
        Transport::WebTransport,
        address,
        "/bt1/zone",
        &trust,
        How::default(),
    );
    let accept = async { listener.accept().await.unwrap().accept().await.unwrap() };
    let (client, session) = tokio::join!(connect, accept);
    let mut client = client.unwrap();

    let start = Instant::now();
    let now = move || u64::try_from(start.elapsed().as_micros()).unwrap();
    let sender = session.clone();
    let sending = tokio::spawn(async move {
        let mut every = tokio::time::interval(Duration::from_millis(5));
        loop {
            every.tick().await;
            let mut packet = now().to_be_bytes().to_vec();
            packet.resize(400, 0);
            if sender.send(packet).is_err() {
                return;
            }
        }
    });
    client.next_packet().await;
    network.blocked.store(true, Relaxed);
    let dropped = session.quality().dropped_outgoing;
    // Until the queue is full of what cannot leave, and long enough to tell
    // what is old from a slow moment of the computer.
    tokio::time::sleep(PAUSE).await;
    until("drops", || {
        session.quality().dropped_outgoing > dropped + 50
    })
    .await;
    // What came before the pause was fresh when it came.
    while client.seen.try_recv().is_ok() {}
    network.blocked.store(false, Relaxed);
    let released = now();
    let mut after = 0;
    while after < 100 {
        let packet = client.next_packet().await;
        let sent = u64::from_be_bytes(packet[..8].try_into().unwrap());
        let age = Duration::from_micros(now() - sent);
        assert!(age < PAUSE / 2, "{age:?} old");
        after += u32::from(sent > released);
    }
    session.close(browser_transport::Code::DONE, "");
    sending.await.unwrap();
}
