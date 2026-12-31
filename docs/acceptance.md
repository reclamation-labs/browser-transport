# What is tested

Each requirement in [requirements.md](requirements.md) has at least one test that carries its number in its name, so `g8_` finds everything about G8. A test checks that this stays so. No real zone, no real player and no network outside one computer was part of any of it.

## Run the checks

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo test --locked --release
```

These need Python on Windows, to send a stop signal. The browser tests need Node 22 or newer, Python, and Chrome, Edge, or Firefox with geckodriver. Name the one to test:

```sh
cargo test --locked --test browser -- --ignored b6_chrome
cargo test --locked --test browser -- --ignored b6_edge
cargo test --locked --test browser -- --ignored b6_firefox
```

## Where to look

| Requirements | File | What is checked |
| --- | --- | --- |
| G1 to G5, G7 to G12 | `tests/gateway.rs` | The real program with a client on each transport: its options, the example file and its defaults, sockets, sizes from 0 to the largest, limits, messages beside packets, the last messages before an end, pages that only watch, announcements with tokens, a renewal, the stop signal, a server that goes and returns, the numbers |
| L1 to L4, G10, E3 | `tests/library.rs` | Requests with tokens, messages up to the largest size, all ways to end a session, a lost goodbye, frames of a later version, a browser and a program that do not read, address validation |
| E2 | `tests/network.rs` | 1,000 packets and 200 messages through 5 % loss each way, delay, reordering and duplicates with a fixed seed. The age of what arrives after the network was away |
| E3 | `tests/hostile.rs` | Garbage over UDP and TCP, half handshakes, handshakes that lead nowhere, foreign pages at a shared address, broken frames, 14 places where a client may stop and try to stay, a flood of such clients from one address and from 24, floods and endless refusals while the memory of the process is read, what may stand in the log, 200 browsers at once |
| L2, B1, G2 | `tests/protocol_document.rs` | The byte examples of the protocol, the codes in document, library and client, paths |
| B1 to B6, E1, E2, E5, G2, G4, G6, G7, G10, G11 | `tests/browser/` | Headless Chrome, Edge and Firefox against the real program, with the Python echo and the Python arena, on both transports |
| The way to a public server | `tests/deployment.sh` | The commands and files of the README on a clean Linux, only in CI |
| B1 | `tests/types/` | The types of the client, with TypeScript |
| E4 | `tests/measure.rs` | [Measurements](measurements.md). They say how much, not right or wrong |
| G1, G6 to G8, G11, G12, L3, E3 | inside `src/` | Rules that need no network: origins, buckets, queues, the patience with a server, HTTP requests, connections until QUIC has forgotten them |

The client in `tests/common/mod.rs` was written from [the protocol](protocol.md). It uses the frames of this crate, and `wtransport` and `tungstenite` for the transports, so it is not independent of them. The server does not use `wtransport`. `tests/common/raw.rs` writes HTTP/3 by hand and can stop at any byte. The browsers are independent of all of it.

## Met in part, or in the nearest honest way

- **E4, loss on the fallback.** Losing real TCP segments on one computer needs rights over the system's network that a test should not ask for. The numbers for WebSocket under loss come from a model that is described with them. WebTransport was measured with packets that were really lost.
- **B6, browsers.** Tested in Chrome 159 and Edge 159, which share an engine. Firefox, with an engine and a QUIC of its own, runs the same tests in CI, with a session of a minute on both transports. Safari is not tested, neither with the client nor with our own HTTP/3 handshake. The client uses the older and the newer names of the datagram interface, after their documentation.
- **L4, loss.** Known for the way to the browser, as QUIC sees it. The other way is not known to the server, and nothing is known on WebSocket.
- **G9, first packet.** Only the variant with a local address of its own was built. A first packet on the game's own socket would reach servers that do not expect it.
- **G10, wss in a browser.** The browser in that test was told to accept the test's certificate. No certificate of a public authority was used.
- **B4 through a gateway.** A message is reliable up to the gateway. The last step is UDP, because the game server speaks nothing else.
- **A socket taken away by the system.** The gateway then stops with an error, but no test in this repository causes it. The report WSAENETRESET on Windows was not caused either. Its sibling WSAECONNRESET was, many times, and takes the same path.
- **Deployment.** CI follows the README on a clean Ubuntu, with a certificate signed by itself in place of one from an authority. The firewall, `certbot` itself, a public network and other systems were not part of it.
- **Leaving connections.** That a closed connection counts until `quinn` has forgotten it is tested. A client that announces the longest delay, to stay among them for most of a minute, is not: the test client cannot announce one.
- **Many at one address.** The tests show that a web page's attempts and a flood of moderate size lock nobody at the same address out. A larger flood can, see [design](design.md#abuse).
- **A reader that stops without an error.** The client cannot tell it from a quiet server. The one known cause, an empty datagram in Chrome before 159, is avoided and tested, in newer versions by asking for the older kind of stream.
- **Hidden tabs.** The advice about them follows the documentation of browsers. No test leaves a tab hidden for minutes.
- **Networks.** Loss in the tests is spread evenly, or total for a moment. Bursts and narrow links were not tried.
- **Linux.** The code was checked and linted for Linux. CI runs the tests on Linux and Windows.
- **Types.** TypeScript 6.0 checks the module, that it fits its `.d.ts`, and a page that uses it. No older version was tried.
