# Browser Transport: requirements

Lets people play in the browser on a server that speaks UDP. A browser can't send UDP. It can open a WebTransport session, which carries unreliable datagrams and reliable streams over HTTP/3. Browser Transport connects the two. It is made for multiplayer game servers in general and for Subspace zones first.

Each requirement needs a test that carries its number in its name.

## What someone gets

1. **A gateway.** One program beside an existing game server. The game server is not changed: every browser player looks like a normal UDP client.
2. **A Rust library.** For a new server that wants to accept browsers directly, without a gateway. The gateway is built on it.
3. **A browser client.** One small JavaScript module with types and no dependencies: connect, send, receive, close, and how good the connection is.

## Principles

- **The game's bytes are the game's business.** Nothing is read, changed, stored or logged.
- **Unreliable stays unreliable.** A late datagram is worse than a lost one. No queue grows; old datagrams are dropped first.
- **Never an open proxy.** The gateway only talks to servers that its operator named.
- **Safe by default, simple to try.** One command and a web page on one computer, without buying a certificate.

## Gateway

- **G1** `--config FILE`, `--check`, `--version`, `--help`, and `--dev`. Settings are one file, checked strictly, with an example that is tested.
- **G2** The operator lists servers by name, for example `zone` to `127.0.0.1:5000`. The browser asks for a name in the path. An unknown name is refused. An address from the browser is never used.
- **G3** Every session gets a UDP socket of its own, connected to that server, so answers from any other address are ignored. The socket is gone when the session is.
- **G4** One datagram from the browser is one UDP packet, and the other way round, in both directions unchanged, also when empty or at the largest size.
- **G5** A packet too large for a datagram on this path is not cut or silently lost. The session has a stated largest size, the client can ask for it, and larger packets can go over a reliable stream if the operator allows that.
- **G6** WebSocket on the same host name as a fallback, for networks that block UDP. The client is told which of the two it has. The documents say what it costs: one lost packet holds up the ones behind it.
- **G7** The operator lists the web pages that may connect, by origin. Without a list only the same host is allowed. `*` has to be written out.
- **G8** Limits: sessions in all, sessions for each address (an IPv6 /64 counts as one), new sessions a second, datagrams and bytes a second for each session, idle time, handshake time. Defaults suit a game zone.
- **G9** Optionally, tell the game server who is behind a socket: a small first packet or a local file or port, documented, off by default. Without it bans by address stop working, and the documents say so.
- **G10** Certificates from files, loaded again without ending sessions when they are renewed. `--dev` makes a short-lived certificate for this computer and prints the hash the browser needs, within the browser's own rules for that.
- **G11** A clean stop tells browsers so. When the game server is gone (the system reports the port as unreachable), sessions end with a reason after a stated patience, not on the first report.
- **G12** Numbers for the operator on a local address only: sessions, datagrams and bytes in each direction, drops by reason, refusals by reason. No addresses of players in it. Logs hold no addresses unless switched on.

## Library

- **L1** Accept sessions with their path and origin, decide, then send and receive datagrams, and open reliable streams for messages.
- **L2** The same interface over WebTransport and over the WebSocket fallback.
- **L3** Every queue has a limit that is stated. A slow browser never slows another one.
- **L4** Connection quality for each session: round-trip time, loss as far as it can be known, largest datagram.

## Browser client

- **B1** `connect(url, options)`, `send(bytes)`, `onmessage` or an async iterator, `close()`, and a promise that says why it ended.
- **B2** WebTransport first, WebSocket when that fails or takes too long, with a time limit for each. Which of the two is used can be forced.
- **B3** Never queues game datagrams without limit in the page. Says how many it dropped.
- **B4** Reliable messages beside datagrams, for what must arrive, with the borders of each message kept.
- **B5** Reports round-trip time and which transport is used.
- **B6** Works in current Chrome, Edge, Firefox and Safari as far as their documents say. Tested here in those that are installed, and the documents name exactly which.

## Evidence

- **E1** An unchanged UDP echo server and a small UDP game in Python, played from a real headless browser through the gateway, over both transports.
- **E2** Loss, delay, reordering and duplicates put between the two by a test program with a fixed seed. Datagrams stay whole and independent, reliable messages all arrive in order.
- **E3** Hostile input: wrong origin, wrong path, half handshakes, floods, sessions that never read, many at once. No crash, no growing memory, others not slowed.
- **E4** Measurements: delay added by the gateway beside plain UDP on this computer, sessions and datagrams a second, memory a session, and WebTransport beside the fallback at 0, 1 and 5 percent loss. Stated computer, called measurements.
- **E5** A page to try it: a tiny shared arena, with drawings of its own, that shows delay and loss live.

## Not part of this version

Understanding any game's protocol, answering any game's security checks, accounts, encryption of its own beyond TLS, load balancing between gateways, voice or video.
