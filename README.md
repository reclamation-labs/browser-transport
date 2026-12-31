# Browser Transport

**RECLAMATION LABS / GAME INFRASTRUCTURE**

Lets people play in the browser on a game server that speaks UDP. A browser cannot send UDP. It can open a WebTransport session, which carries unreliable datagrams over HTTP/3. Browser Transport joins the two: one datagram from the browser becomes one UDP packet to the game server, and the other way round. Where a network blocks UDP, the same session runs over WebSocket.

**Status:** 0.1.0, a developer preview. The protocol may change before 1.0. It has been tested with an echo server and a small arena, in Chrome, Edge and Firefox, never with a real zone.

## The three parts

```text
 a web page                    beside the game server
+---------------------+       +---------------------+        +---------------------+
| your game client    |       | gateway             |        | your game server    |
|   browser-transport |======>|   browser-transport |======>|   not changed       |
|   .js               | HTTP/3|   (program)         | UDP,   |                     |
+---------------------+ or    +---------------------+ one    +---------------------+
                       WebSocket  built on the        socket
                                  Rust library        for each player
```

- **The gateway**, a program. The game server sees each browser player as an ordinary UDP client.
- **The Rust library** `browser_transport`, for a new server that accepts browsers directly.
- **The browser client**, one JavaScript module with types and no dependencies.

The gateway does not read, change, store or log what the game sends. It connects only to servers named in its settings.

## Five-minute start

You need [Rust](https://rustup.rs) 1.100.0, a C compiler for the cryptography library, and Chrome, Edge or Firefox. In the source folder:

```sh
cargo run --release --locked -- --dev
```

```text
for trying things on this computer only
  open           http://127.0.0.1:4480/
  WebTransport   https://127.0.0.1:53020/bt1/arena
  WebSocket      ws://127.0.0.1:53020/bt1/arena
  certificate    sha-256 5d0c…
                 valid for 13 days, made again at every start
```

Open the first address. It is a small arena that shows delay and loss live, and lets you change the transport. No certificate has to be bought or installed: the page gets the hash of a short-lived one, which is what browsers accept for development.

To try your own UDP server, name it. It is then offered as `zone`:

```sh
cargo run --release --locked -- --dev --server 127.0.0.1:5000
```

`http://127.0.0.1:4480/dev.json` tells your own page on this computer the addresses and the hash.

## In a web page

Copy [client/browser-transport.js](client/browser-transport.js) and its `.d.ts`.

```js
import { connect } from "./browser-transport.js";

const session = await connect("https://play.example.com:8443/bt1/zone");

session.onmessage = (data, reliable) => { /* a Uint8Array */ };
session.send(new Uint8Array([1, 2, 3]));               // a packet, may be lost
await session.sendMessage(new Uint8Array([4, 5, 6]));  // arrives, in order

session.transport;      // "webtransport" or "websocket"
session.roundTrip;      // milliseconds
session.maxPacketSize;  // bytes, may change
session.dropped;        // { tooMany, tooOld, tooLarge, unread }
session.attempts;       // what was tried before, and why it failed

const end = await session.closed;  // { code, reason, by }
```

`connect` tries WebTransport for 4 seconds, then WebSocket for 6. Both times and the choice are options, and an `AbortSignal` as `signal` gives up early. When the server refuses, the error says why, for example that it is full. The module also works in a module worker. An error in `onmessage` is reported like that of any event handler and does not stop the session. Browsers slow the timers of hidden pages, Chrome to one a minute after five minutes, so a page that sends from a timer sends far less then.

**Pages that only watch.** The gateway ends a session with code 4002 when the page has shown no sign of life for 120 seconds, or `idle_seconds` in its settings. The module gives that sign by itself, one byte every now and then, so a spectator stays and a page that hangs does not. With `keepAlive: false` only what the page sends counts.

**Tokens.** What stands behind a `?` in the address, up to 1,024 characters, goes to the operator's side and into no log: `/bt1/zone?TOKEN`. The gateway passes it on in [its announcement](docs/protocol.md#who-is-behind-this-socket) and nowhere else.

The module does not reconnect by itself, because only the game knows what a returning player may keep. After code 4001 the server is being stopped: wait for a random time, so that not everybody returns in the same second. Load maps and graphics from an ordinary web server before play; a large transfer in the session takes room from the game.

Through a gateway, a message travels reliably up to the gateway and then as one UDP packet, so it has at most 65,507 bytes. What was sent before `close()` still arrives.

## In front of a game server

Run the gateway on the computer of the game server, so that the UDP between them does not leave it. This layout works beside an ordinary web server on the same computer and the same name:

| | Address | Ports |
| --- | --- | --- |
| Your web server, with the page | `https://play.example.com/` | 443, TCP and perhaps UDP |
| The gateway | `https://play.example.com:8443/bt1/zone` | 8443, UDP and TCP |
| The game server | `127.0.0.1:5000` | not open to the Internet |

Two programs cannot share port 443 of one address, and a web server may hold it on TCP and, for HTTP/3, on UDP. The gateway needs both, and names the one that is taken. On Linux, `sudo ss -ltnup 'sport = :443'` shows who has it. Some networks let nothing but 443 out. To reach players there, give the gateway an IP address and a name of its own, such as `gate.example.com`, listen on `203.0.113.10:443`, and list the page in `origins`.

1. Build the program and copy it: there are no ready-made downloads. You need Rust and a C compiler, on this or a similar computer.

   ```sh
   cargo build --release --locked
   sudo install target/release/browser-transport /usr/local/bin/
   sudo useradd --system --shell /usr/sbin/nologin browser-transport
   sudo mkdir /etc/browser-transport
   ```

2. Get a certificate for the name, for example from Let's Encrypt. Its key can be read by root only, so a copy goes to the gateway after each renewal. With certbot, make this file executable as `/etc/letsencrypt/renewal-hooks/deploy/browser-transport`, and run it once by hand:

   ```sh
   #!/bin/sh
   from=/etc/letsencrypt/live/play.example.com
   to=/etc/browser-transport
   install -m 640 -g browser-transport "$from/fullchain.pem" "$from/privkey.pem" "$to/"
   ```

3. Copy [examples/gateway.toml](examples/gateway.toml) to `/etc/browser-transport/gateway.toml` and set four things: `listen`, the web pages that may connect, the certificate files, and the server.

   ```toml
   listen = ["0.0.0.0:8443", "[::]:8443"]
   origins = ["https://play.example.com"]

   [certificate]
   chain = "fullchain.pem"
   key = "privkey.pem"

   [servers]
   zone = "127.0.0.1:5000"
   ```

4. Open port 8443 in the firewall, for UDP and for TCP.
5. Check it:

   ```sh
   sudo -u browser-transport browser-transport --config /etc/browser-transport/gateway.toml --check
   ```

   This reads the settings and the certificate and listens on each address for a moment. An address that is in use, for example by the gateway that runs already, or that only the service may use, such as port 443, is named as not tried. For a port below 1024, run it with `sudo` alone, without `-u browser-transport`: root may try that port. Whether the firewall lets anybody through and whether the game server answers, it does not say.
6. Let a service manager run it. [examples/browser-transport.service](examples/browser-transport.service) is a unit for systemd that starts the program again if it ends and gives it the right to a port below 1024. On Windows, any service manager that restarts a program will do. This matters: if the system takes its socket away, the program ends with an error instead of living on half deaf.

CI follows steps 1 to 3, 5 and 6 on a clean Ubuntu 24.04 with these commands and files, on port 443, and plays through the result on both transports, also after a renewal and after a crash. That is the way that is tested, so Linux is the choice for a public server.

**Do not put a reverse proxy in front.** WebTransport does not pass through an ordinary one. WebSocket does, but then all players have the address of the proxy: they share one allowance, 8 sessions in all by default, and bans and announcements see only the proxy. The gateway does not read `X-Forwarded-For`, because anybody can write it. Let browsers reach the gateway directly.

A renewed certificate is noticed within a minute, and the log warns when one is about to run out. Ctrl+C or the system's stop signal tells every browser before the program ends. With `metrics = "127.0.0.1:9100"` the numbers of sessions, packets, drops and refusals are on a local page in the format of Prometheus.

### An existing SubSpace zone

To the zone, the gateway is a number of ordinary clients on one address. Three things follow for any server that was written for direct UDP clients:

- **The page needs a game client.** This project carries packets. It contains no SubSpace protocol, no client and no answers to a zone's security checks. The code in your page has to speak what your zone expects.
- **Limits by address.** Allow as many clients from the gateway's address as you want browser players.
- **Bans by address stop working**, because all browser players share one. Set `announce` and let the zone read [who is behind a socket](docs/protocol.md#who-is-behind-this-socket), or ban by account.

The largest packets matter too. A game may send up to about 1,200 bytes. Those fit into a datagram on ordinary paths shortly after the start. Where they do not, they go over a reliable stream, unless you forbid it.

## With the library

Add it to `Cargo.toml`. It is not on crates.io. Name the commit you have tested, because **the API is not stable yet** and may change with any commit before 1.0:

```toml
[dependencies]
browser-transport = { git = "https://github.com/reclamation-labs/browser-transport", rev = "THE_COMMIT" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

[examples/echo.rs](examples/echo.rs) is a complete server that browsers reach without a gateway: `cargo run --example echo`. The core of it:

```rust
let mut listener = Listener::bind(address, &certificate, Rules::default())?;
while let Some(request) = listener.accept().await {
    tokio::spawn(async move {
        if !Origins::SameHost.allow(request.origin(), request.host()) {
            return request.forbid().await;
        }
        let Ok(session) = request.accept().await else { return };
        while let Some(incoming) = session.recv().await {
            // session.send(..), session.send_message(..).await, session.quality()
        }
    });
}
```

A session is the same over both transports. Every queue in it has a limit, and a slow browser slows no other. `cargo doc --open` shows the rest.

## Limits

- **WebSocket is the second choice.** It runs over TCP, so one lost packet holds up all behind it. [Measurements](docs/measurements.md) shows what that does.
- **The origin check stops web pages, not programs.** A program can claim any origin. Limits for sessions and packets apply to everybody. Accounts are the game's business.
- **Browsers.** Tested in Chrome 159 and Edge 159 on Windows. CI runs the same tests in the Chrome and the Firefox of its Linux computers, and its log names their versions. Firefox needs version 125 or newer for certificate hashes, as `--dev` uses them. Safari is not tested. By MDN's tables it has WebTransport and certificate hashes since 26.4.
- WebTransport needs a secure page: `https://`, or this computer.
- What is lost on the way from the browser to the server is not known to the gateway. On WebSocket no loss is known.
- Largest packet as a datagram: up to about 1,414 bytes to the browser, once the path is measured, and 1,211 from Chrome and Edge on this computer. A path with a small MTU carries less.
- Addresses are taken at the start of a session. A player who changes networks keeps the session, and is counted and announced under the first address.
- One address may have 8 sessions by default. Players behind one shared address, as at a school or with some mobile providers, may need more.
- A browser that vanishes without a goodbye, or whose goodbye is lost, keeps its place for 30 seconds, or `silence_seconds`.
- Before a handshake the gateway knows only an address, so players behind one shared address share its allowance for handshakes that lead nowhere. Above it they wait up to three seconds for their turn. A program at the same address that floods the gateway can make them wait, or fail to connect while it goes on.
- Every session needs a UDP port and a file handle. On Linux, raise the limit for open files with the number of sessions.
- One gateway is one process. Balancing between several is not included.
- Rust 1.100.0 is the only version that is tested.

## Documentation

- [The protocol](docs/protocol.md): enough to write a client or a gateway in another language.
- [Design](docs/design.md): queues, sizes, abuse, and the reasons for choices.
- [Requirements](docs/requirements.md), [what is tested](docs/acceptance.md) and [measurements](docs/measurements.md)
- [Contributing](CONTRIBUTING.md), [security](SECURITY.md) and [changelog](CHANGELOG.md)

## Dependencies

| Crate | For | License |
| --- | --- | --- |
| `quinn` | QUIC | MIT or Apache-2.0 |
| `web-transport-proto` | The formats of HTTP/3 and WebTransport | MIT or Apache-2.0 |
| `rustls` | TLS | Apache-2.0, ISC or MIT |
| `tokio-rustls` | TLS over TCP | MIT or Apache-2.0 |
| `tokio-tungstenite` | WebSocket | MIT |
| `httparse` | The HTTP request before a WebSocket | MIT or Apache-2.0 |
| `x509-parser` | Until when a certificate is valid | MIT or Apache-2.0 |
| `rcgen`, `aws-lc-rs` | A certificate for this computer, and its hash | MIT or Apache-2.0; `aws-lc-rs` see below |
| `tokio` | Sockets, time and tasks | MIT |
| `futures-util`, `bytes`, `socket2` | Streams, shared bytes, socket options | MIT or Apache-2.0; `bytes` MIT |
| `serde`, `toml` | The settings file | MIT or Apache-2.0 |

TLS uses `aws-lc-rs`, the provider `rustls` uses by default, with post-quantum key exchange. [Design](docs/design.md#choices-of-crates) says why these. `wtransport` is used by the tests only, as the client.

They bring along, on Windows and Linux:

| License | Crates |
| --- | --- |
| MIT or Apache-2.0 | `asn1-rs`, `asn1-rs-derive`, `asn1-rs-impl`, `base64`, `block-buffer`, `cfg-if`, `chacha20`, `const-oid`, `cpufeatures`, `crypto-common`, `der-parser`, `deranged`, `digest`, `displaydoc`, `equivalent`, `errno`, `form_urlencoded`, `futures-core`, `futures-sink`, `futures-task`, `getrandom`, `hashbrown`, `http`, `hybrid-array`, `idna`, `idna_adapter`, `indexmap`, `itoa`, `lazy_static`, `libc`, `log`, `minimal-lexical`, `num-bigint`, `num-conv`, `num-integer`, `num-traits`, `oid-registry`, `once_cell`, `ordermap`, `percent-encoding`, `pin-project-lite`, `powerfmt`, `proc-macro2`, `quinn-proto`, `quinn-udp`, `quote`, `rand`, `rand_core`, `rand_pcg`, `ref-cast`, `ref-cast-impl`, `rustc-hash`, `rusticata-macros`, `rustls-pki-types`, `serde_core`, `serde_derive`, `serde_spanned`, `sfv`, `sha1`, `signal-hook-registry`, `smallvec`, `stable_deref_trait`, `syn`, `thiserror`, `thiserror-impl`, `time`, `time-core`, `time-macros`, `toml_datetime`, `toml_parser`, `toml_writer`, `tungstenite`, `typenum`, `url`, `utf8_iter`, `utf_types`, `windows-link`, `windows-sys`, `yasna`, `zeroize` |
| Unicode-3.0 | `icu_collections`, `icu_locale_core`, `icu_normalizer`, `icu_normalizer_data`, `icu_properties`, `icu_properties_data`, `icu_provider`, `litemap`, `potential_utf`, `tinystr`, `writeable`, `yoke`, `yoke-derive`, `zerofrom`, `zerofrom-derive`, `zerotrie`, `zerovec`, `zerovec-derive` |
| MIT | `data-encoding`, `mio`, `nom`, `slab`, `synstructure`, `tokio-macros`, `tracing`, `tracing-core`, `winnow` |
| ISC | `rustls-webpki`, `untrusted` |
| MIT, Apache-2.0 or Zlib | `lru-slab`, `tinyvec` |
| ISC, with Apache-2.0 or ISC | `aws-lc-rs` |
| ISC, Apache-2.0, MIT and BSD-3-Clause for its parts | `aws-lc-sys` |
| BSD-3-Clause | `subtle` |
| MIT or Apache-2.0, with Unicode-3.0 | `unicode-ident` |
| MIT or Unlicense | `memchr` |

`Cargo.lock` also names crates for other systems, for building and for tests.

Whoever passes on a built program has to pass on these licenses with it. This writes them into one file, with Node:

```sh
node tools/licenses.mjs x86_64-unknown-linux-gnu > LICENSES.txt
```

There is no unsafe code in this repository. The browser client and the demo page use no packages.

## License and brand

Browser Transport and its documentation are under the [MIT License](LICENSE). Copyright (c) 2026 Reclamation Labs LLC. The separate [brand policy](BRAND.md) covers names and marks and does not restrict the rights the license grants.

---

[Reclamation Labs](https://github.com/reclamation-labs) · support@subspacereclamation.com

Preserving SubSpace's heritage. Engineering its future.
