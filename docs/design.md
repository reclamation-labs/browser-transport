# Design

## Three parts

    browser page                  gateway                         game server
    client/browser-transport.js   browser-transport (program)     unchanged
          |                             |                              |
          |-- WebTransport (UDP) ------>|                              |
          |   or WebSocket (TCP) ------>|== one UDP socket a session =>|
                                        |
                          browser_transport (library)

The library accepts browsers and gives a program one kind of `Session` for both transports. The gateway is a program on top of it that joins each session to a UDP socket. It uses nothing that the library does not offer to everyone.

| Source | Holds |
| --- | --- |
| `src/frame.rs` | The frames and the codes of [the protocol](protocol.md) |
| `src/listener.rs` | Accepting, handshakes, a clean stop |
| `src/door.rs` | Who may begin a handshake, and when |
| `src/session.rs` | The session, its queues, the interface |
| `src/webtransport.rs`, `src/websocket.rs` | The two transports |
| `src/tls.rs`, `src/origin.rs` | Certificates and their renewal, the check of web pages |
| `src/gateway/` | Settings, limits, the bridge to UDP, announcements, numbers, `--dev` |

## Tasks

There is one task for each QUIC endpoint and TCP listener, one for each handshake, one for each session in the library and one for each session in the gateway. Nothing is shared between sessions except counters and the table of admissions. A session that waits, waits alone.

Inside the task of a session four loops run side by side: datagrams in, datagrams out, frames in, frames out. A stream that is blocked by a slow browser does not hold up datagrams.

## Queues and their limits

For each session, with the default settings:

| Queue | Limit | When it is full |
| --- | --- | --- |
| Packets to the browser | 64 packets, 64 KiB, 250 ms | The oldest is dropped |
| Behind it, in QUIC | 1,500 bytes of datagrams | The queue above waits, for 250 ms. Then new packets push out the oldest |
| Behind it, on WebSocket | 32 KiB asked of the system for the TCP send buffer | The queue above waits |
| Messages and large packets to the browser | 256 KiB | A message waits or is refused, as the program chooses. A large packet is dropped when 64 KiB are waiting |
| Packets from the browser, in QUIC | 64 KiB | The oldest is dropped |
| Packets from the browser, for the program | 64 packets, 64 KiB | The oldest is dropped |
| Messages from the browser | 16 messages, then the 64 KiB window of the stream | The browser has to wait |

Every drop is counted, except those inside the receiving side of QUIC, which its library does not report. When the network is away for a while and returns, the first packets that arrive are therefore fresh ones, which a test checks. 250 ms is an age, not a delay: a packet that could not leave in that time is of no use to a game.

A message larger than half the queue would starve everything else. `largest_message` is 65,507 bytes, because a gateway turns a message into one UDP packet, and no larger one exists.

## Sizes

QUIC does not fragment datagrams. The largest one depends on the path:

- QUIC requires a path that carries UDP packets of 1,200 bytes. That leaves about 1,160 bytes for a game packet.
- After the handshake the server probes for more, up to 1,452 bytes, which leaves about 1,414. On an ordinary path this takes a few round trips.
- A browser decides its own limit for what it sends. [Measurements](measurements.md) has the values found.

A game that sends 1,200 bytes therefore does not fit at the very start, and never fits on paths with a small MTU. Such packets go over the stream as Packet frames. They arrive whole, but one lost QUIC packet delays the large packets behind it. With `large_packets = false` they are dropped and counted. Nothing is ever cut.

An empty packet goes over the stream as well, because an empty datagram is a trap. Until version 158, Chrome gives a page the datagrams as a stream of bytes, and such a stream does not take an empty chunk. If one arrives while the page waits for the next datagram, that wait never ends, nothing is reported, and every later packet is lost. Version 159 uses another kind of stream. The W3C draft had a similar gap for pages that ask for a stream of bytes ([issue 795](https://github.com/w3c/webtransport/issues/795)).

The client ends the session as `lost` when the browser ends its reader or writer of datagrams while the transport lives. It cannot notice a reader that stays open and stops delivering, because that looks like a quiet server. So this case has to be avoided, not detected.

If the MTU falls during a session, QUIC notices, and a packet that no longer fits takes the stream.

## Congestion

Streams and datagrams of a session share one budget. A large transfer over the stream takes room from the game, so maps, graphics and the like belong on an ordinary web server, before play.

RFC 9221 requires congestion control for datagrams, and `quinn` applies Cubic to them. After losses the sender may have fewer bytes under way, down to about 2,900 for each round trip. At 100 ms that is still 29,000 bytes a second. A game that sends much more over a path that loses much will see packets wait, and after 250 ms dropped. The number `dropped_total{reason="slow_browser"}` shows it.

## WebSocket

A program that does not take its messages stops the reading, because nothing after a message can be read before it. The answers to keep-alives wait behind it too. So the time in which the gateway waits for the program does not count as silence of the browser. What waits is bounded by the inbox and the buffers of TCP.

TCP delivers everything in order. A lost segment holds up everything behind it for at least one round trip, which a player sees as a freeze followed by a burst. The queue in front of the socket drops old packets, but what the system has already taken cannot be called back. That is why the TCP send buffer is kept small.

## Abuse

**Open proxy.** The path holds a name that is looked up in the settings. No part of a request is ever read as an address. The names in the settings point to literal addresses, so nobody's DNS can redirect them.

**Amplification.** A gateway sends UDP to two kinds of address: the game servers in its settings and browsers. A browser's address is proven before it gets more than three times what it sent, as QUIC requires. When more than `retry_above` handshakes are open, addresses must be proven before the gateway keeps any state (QUIC Retry), so forged addresses cannot fill the table. TCP proves the address by itself.

**The door.** Two aims pull against each other. A handshake costs about a millisecond of a processor, so one address must not get any number of them. But before a handshake only the address is known, not the page, its origin or the server it asks for, and a whole school may share an address. If wrongdoing closed the door to an address, any web page could lock its visitor out, and one pupil the school. Nothing before the handshake tells good from bad, so the gateway does not try. It keeps these limits apart (`src/door.rs`):

| Limit | For one address | For all | Above it |
| --- | --- | --- | --- |
| Places: handshakes that are open, 5 seconds each at most | As many as sessions and 8 more, at least 16, at most 256 | 512 | Turned away at the first packet |
| Speed: handshakes that led to no session, whatever the reason | 300 at once, then 20 a second | | They wait for their turn, 3 seconds at most. A longer line is turned away |
| Refusals: browsers that are being told why, 2 seconds each at most | 8 | 256 | Refused without a reason |
| Leaving: QUIC connections that are closed, until QUIC has forgotten them | 256, and 8 once half of all are used | 2,048 | New ones on QUIC are turned away at the first packet. WebSocket stays open |

- A handshake that the program accepts gives back what it took. So a hundred players who arrive together use nothing up. New sessions have a speed of their own.
- Above the speed, an address waits instead of being locked out. The work stays bounded, at about 2 % of one processor for each address, and a good request comes through among the bad ones a little later. Waiting takes no place, because it costs a socket or a stored packet and no cryptography.
- A refusal leaves the places for handshakes at once. However slowly refused browsers read, the next request finds a place.
- Somebody who forges addresses could use up what belongs to their owners. An address that is not proven therefore reaches at most half of its places and of its speed. After that it is asked for a proof (QUIC Retry), which costs an honest browser one round trip.

**Connections without a session.** A QUIC connection lives as long as anybody holds a part of it, and a client that answers keep-alives never falls silent. So a client that stops in the middle, or leaves streams unfinished when its session is over, must not find anything here that goes on waiting for it. One value owns each connection (`src/http3.rs`), from the end of the QUIC handshake to the end of the session, and closes it when it goes away, for whatever reason. All reading belongs to it. No task reads by itself.

A closed connection is not gone at once. QUIC keeps it for three times its probe timeout to understand late packets, and part of that timeout is a delay of up to 16 seconds that the client announces. On ordinary paths this is a fraction of a second. So that nobody piles these up, they are counted as leaving until `quinn` gives back their memory. The first half of the places can be used up by four addresses that try. The second half is for addresses that have fewer than 8, so it takes 128 more to close QUIC to everybody else. A connection owns its settings, and the count ends when those are dropped. Until its session begins, a connection may send 32 KiB on streams, and 128 KiB after that.

A flood of 24 addresses, 12 seconds long, showed the difference. The clients stopped in the middle of stream types, asked for paths that do not exist, or ended their sessions with streams half open. Of about 7,300 connections, 38 were open at the end and none four seconds later, and the gateway had grown by 27 MiB. With the crate that was used before, 5,896 stayed for good and held 429 MiB.

What remains: a program at a shared address that keeps more than 60 handshakes waiting fills the line, and then others there get in by luck only. It hurts nobody at another address, and no session that runs.

**Logs.** What a browser writes never reaches the log: not the reason of its goodbye, not its token, not an error text of a library that may quote it. A connection that is lost has one of two fixed descriptions.

**Floods.** Each session has a budget of packets and bytes a second. Packets above it are dropped. Messages above it wait, and with them the sender. Packets and messages are taken by two loops, and a message leaves a quarter of the budget, so waiting messages hold up no packet. New sessions have a budget too, for each address and for all. A refusal uses up nothing, so whoever was told "full" can try again.

**Origins.** A browser says truthfully which web page opened a session, and a page cannot change that. The check stops a foreign web page from using its visitors to play on, or attack, your game server. It does nothing against a program that is not a browser: that can claim any origin. The limits above are what holds for those. They, and the game server's own checks, are the only protection from programs.

Without a list, a page is allowed if it comes from the same host name as the gateway. This relies on the certificate: a foreign name that points to the gateway's address fails TLS first.

## The game server's view

The gateway connects each UDP socket to the server's address, so the system drops packets from anywhere else. Every socket is bound to loopback if the server is on loopback.

All sessions share the gateway's address. A game server that limits players by address has to be told, or it stops at a few browser players. Bans by address stop working, unless the server uses [the announcement](protocol.md#who-is-behind-this-socket).

When a server's port is closed, the system reports it to the sender: "connection refused" on Linux, "connection reset" on Windows, on a UDP socket. That says something about one earlier packet and nothing about the socket, which stays usable. The gateway counts a server as gone when such reports continue for `server_gone_seconds` without a packet from the server in between. A gap between reports of more than that begins a new count. Across a network, reports are often filtered. Then the idle limit of the session, or the game's own timeout, ends it.

## Idle and hidden

The client says that its page lives when it has sent nothing else for a third of `idle_seconds`. So the limit finds pages that hang, were frozen by the browser, or asked not to be kept alive, and not spectators. The answers to keep-alives do not count, because a browser gives them for a page that hangs too.

Browsers slow the timers of hidden tabs to one a second and later to one a minute. The default is 120 seconds. Values under about 100 end the sessions of players who look at another tab for minutes.

## Certificates

The same certificate serves QUIC and TCP. The files are read again every `reload_seconds`. If they changed and fit together, new handshakes use them, and running sessions go on with the keys they have. If they do not fit together, as in the middle of a renewal, the old one stays in use and the gateway says so. A certificate outside its time is refused at the start with its dates, because a browser would only report a failed connection. The gateway warns once a day when fewer than 10 days are left.

`--dev` makes a certificate in memory. The browser accepts it by its SHA-256 hash, under the rules of the [WebTransport specification](https://www.w3.org/TR/webtransport/#custom-certificate-requirements): X.509 version 3, a validity period of at most two weeks, currently valid, an ECDSA key on P-256, no RSA. Ours is valid for 13 days. WebSocket has no such option in browsers, so with `--dev` the fallback is plain `ws://` on 127.0.0.1.

## Closing

HTTP/3 has a capsule that carries a close code, but not every library sends it, and closing a transport discards what is still on its way. The Close frame works in both directions, on every transport and in every language, comes after all messages sent before it, and lets a full server say so.

After its Close frame the server ends nothing for two seconds, neither the connection nor any stream, unless the client ends its half first. A browser that sees a stream of the session stop may drop what it has not read yet, and that would be the reason of the end. When the client has answered, the connection ends at once.

The end of a session is one step: the queue closes and the end is told under one lock. Whoever has seen the end can send nothing more. A send that returned success before that was queued, which is no promise that it arrived.

What arrived before a browser's goodbye can still be read after it. The gateway sends it on for five seconds at most, at the usual speed.

A goodbye without a Close frame is one UDP packet. If it is lost, the session ends after `silence_seconds` without a sound. In a stress test on four cores this happened to 3 of 1,500 clients that vanished during a flood, and all three were released after 30 seconds.

## When the socket fails

All browsers on QUIC share one UDP socket. When a packet reaches nobody, routers and systems report it with ICMP, and Windows hands such a report to the program as an error of the next receiving: WSAECONNRESET for a closed port, WSAENETRESET for a packet that expired on its way. Anybody can cause them, so they must not end the endpoint. They do not: the socket that `quinn` 0.11.12 makes for Tokio passes over every error of receiving and reads on. A test causes dozens of real reports of the first kind and then plays. The second kind takes the same path in the code. It was not caused here, because that needs a router.

What remains is that the system takes the socket itself away. `quinn` stops then, and the gateway ends with an error rather than serve WebSocket alone. A service manager has to start it again.

## Choices of crates

QUIC is `quinn`. The formats of HTTP/3 and WebTransport, which are varints, SETTINGS and the compressed headers, come from `web-transport-proto`. What happens in which order, how long it may take and who holds a connection is our own small part, `src/http3.rs`, written from RFC 9114, RFC 9297 and the WebTransport draft. This was compared in December 2026 with crates that do all of it:

| Crate | Finding |
| --- | --- |
| `wtransport` 0.7 | Used here at first. Takes a connection over before it is accepted and gives no handle to it until a session exists. Drops one that is given up without closing it, see below |
| `web-transport-quinn` 0.15 | Works on a connection that we hold. Brings a cryptography library of its own at version 0.5, and streams and queues that this protocol does not use. Its formats are the crate that we use |
| `h3-webtransport` 0.1 | A first version, on `h3`, which describes itself as experimental |

Two open faults of `wtransport` 0.7.2 decided it:

- [330](https://github.com/BiagioFesta/wtransport/issues/330) and [348](https://github.com/BiagioFesta/wtransport/issues/348): a client that leaves the type of a stream unfinished keeps its connection after the server has given it up. A limit of time around the crate does not help, because tasks inside it hold the connection, and nothing outside can reach it.
- [331](https://github.com/BiagioFesta/wtransport/issues/331): SETTINGS that arrive in pieces can be misread, and the connection ends with H3_FRAME_UNEXPECTED. This needs no hostile client. `wtransport` itself, used as an ordinary client, writes the frame in several parts. Over 50 ms of round trip, 12 of 1,000 such connections failed. Of 1,000 from a client that writes the frame whole, none did, and Chrome 159 writes it whole. A client that pauses inside the frame on purpose failed 522 times of 1,000. With the code here all 3,000 succeeded.

### Known open faults of what is used

As of 31 December 2026:

- `quinn` [3117](https://github.com/quinn-rs/quinn/issues/3117), CVE-2026-142232, in `quinn-proto` up to 0.11.19, without a fixed release: memory grows without limit when a stream is read out of order. Everything here is read in order, so it does not apply.
- `quinn` [3006](https://github.com/quinn-rs/quinn/issues/3006): a few bytes that wait for the ones before them can keep the whole packet they came in, so a stream may hold more memory than its window says. The windows do not bound this. The number of connections does: places at the door, then `sessions` and `sessions_per_address`, and at most 9 streams of a client in each.
- `quinn` [3080](https://github.com/quinn-rs/quinn/issues/3080): the way from the socket to a connection has no limit, so packets can pile up when a processor cannot keep up. Nothing here bounds it.
- `web-transport-proto`: none is known in 0.8.1. A reader for capsules had one until 0.7.0 (GHSA-7vf4-wqwc-5jfr). It is not used here.

CI compares `Cargo.lock` with the [RustSec database](https://rustsec.org) every week and when it changes. That is not enough: none of the faults above had an entry there. So before each release the open issues and advisories of `quinn`, `rustls` and `web-transport-proto` are read, and this list is renewed.

Cryptography is `aws-lc-rs`. It is what `rustls` uses by default and has post-quantum key exchange. `rustls` marks its other provider, `ring`, as deprecated since 0.23.48 because it has none. Both need a C compiler. `aws-lc-rs` brings its assembly prebuilt for Windows, so NASM is not needed there, and it was built here without CMake. The pure Rust providers for `rustls` are young or not audited, and TLS is the wrong place to try one.

`tokio-tungstenite` speaks WebSocket. The HTTP request before it is read here, with `httparse`, so that its size, its time and its headers have our limits.

## What was left out

- Several streams for messages. All messages of a session are in one order, so a lost QUIC packet with one of them holds up the messages behind it, but no datagram.
- Reconnecting by itself. Only the game knows whether a player may come back to the same ship. After code 4001, pages should wait for a random time, so that not all return in the same second.
- Several game sessions on one QUIC connection. Browsers open one for each by default, and certificate hashes require it.
- 0-RTT data, which can be replayed.
- WebSocket over HTTP/2.
- Compression. Game packets are small, and compressing beside secrets is a risk of its own.
