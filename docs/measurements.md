# Measurements

Made on 2026-12-30 and, for the path that loses packets, on 2026-12-31, with a release build. They are measurements on one computer, not promises.

**The computer:** Intel Core i9-14900K, 32 GB of memory, Windows 11. Clients, gateway and UDP server all ran on it, over 127.0.0.1. The clients are the Rust test clients, not browsers.

```sh
cargo test --release --locked --test measure -- --ignored --nocapture --test-threads 1
```

## Delay added by the gateway

One client sends a packet of 100 bytes to an echo server and waits for it, 5,000 times. The times are for there and back, so they hold two passes through the gateway, encryption on both sides, and the client.

| | Median | 95 of 100 below | 99 of 100 below | Longest |
| --- | --- | --- | --- | --- |
| Plain UDP | 0.025 ms | 0.039 ms | 0.061 ms | 0.248 ms |
| Through the gateway, WebTransport | 0.079 ms | 0.121 ms | 0.155 ms | 0.274 ms |
| Through the gateway, WebSocket | 0.056 ms | 0.089 ms | 0.127 ms | 0.298 ms |

The gateway and both encryptions add about 0.05 ms to the round trip. A second run a day later, while the computer did other work, gave medians of 0.028, 0.115 and 0.080 ms, and 1,664 and 3,890 new sessions and 199,000 and 207,000 packets a second in the next table. So take all of these as sizes, not as exact numbers.

The tables were made before the handshake of WebTransport was written anew. A run after it, also beside other work, gave 2,259 and 5,269 new sessions a second, 194,000 and 216,000 packets a second, and 70 KiB instead of 101 KiB for each session on WebTransport.

## Sessions, packets and memory

| | WebTransport | WebSocket |
| --- | --- | --- |
| New sessions a second, 2,000 from 40 clients at once | 2,368 | 5,645 |
| Memory for each session, after one packet each way | 101 KiB | 28 KiB |
| Packets of 100 bytes a second, both directions together, 64 sessions | 253,000 | 261,000 |

The clients and the echo server took their share of the processor, so a gateway alone does more. A session that is full in every queue needs more memory: up to the limits in [design](design.md#queues-and-their-limits).

## On a path that loses packets

A game's pace: 30 packets of 60 bytes a second for 20 seconds, to the echo server and back, with 25 ms of delay each way and loss in both directions. Timers on Windows make the round trip 62 ms instead of 50.

One such run holds 600 packets and few losses, so runs differ a lot. Each row is 20 runs, each with losses of its own: the median of the runs, and in brackets the least and the most. Ten ran at a time, on a computer that also did other work.

| Loss each way | Transport | Arrived | Median | 95 of 100 below | 99 of 100 below | Over 100 ms |
| --- | --- | --- | --- | --- | --- | --- |
| 0 % | WebTransport | 100 % | 62 ms (62 to 62) | 63 ms (63 to 63) | 64 ms (64 to 64) | none |
| 0 % | WebSocket | 100 % | 63 ms (62 to 63) | 63 ms (63 to 63) | 64 ms (64 to 64) | none |
| 1 % | WebTransport | 97.8 % (96.8 to 99.2) | 63 ms (62 to 63) | 63 ms (63 to 63) | 64 ms (64 to 64) | none |
| 1 % | WebSocket, model | 100 % | 63 ms (63 to 63) | 156 ms (64 to 189) | 219 ms (188 to 343) | 8.4 % (3.3 to 12.8) |
| 5 % | WebTransport | 90.3 % (87.8 to 92.7) | 63 ms (63 to 63) | 63 ms (63 to 64) | 64 ms (63 to 64) | none |
| 5 % | WebSocket, model | 100 % | 63 ms (63 to 78) | 234 ms (219 to 312) | 359 ms (220 to 437) | 36.1 % (32.0 to 45.8) |

On WebTransport a lost packet is missing. The others came in time in all of these runs, at this pace, over a path that loses packets evenly. That is no promise for every path: `quinn` slows down after losses, so a game that sends much more can see packets wait, see [congestion](design.md#congestion). On WebSocket nothing is missing, but at 5 % a third or more of the packets come late, in bursts, and how many depends on the run.

**The WebSocket rows with loss come from a model, not from a real network.** WebTransport's packets were really dropped by a program in between. TCP between two programs on one computer loses nothing, and making the system lose segments needs rights that a test should not ask for. So a program in between held each lost segment back for one repair and everything behind it too. A repair takes one round trip and three more packets of the game, 150 ms here, at most 200 ms. That imitates fast retransmit. Real systems differ in both directions.

## In the browser

| | Chrome 159 | Edge 159 |
| --- | --- | --- |
| Largest datagram the browser sends, 127.0.0.1 | 1,211 bytes | 1,211 bytes |

The browser client has 25.1 KB, 7.5 KB compressed with gzip.
