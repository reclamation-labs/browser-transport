# Changelog

## Unreleased

- The limits are now always the first frame of a session, as the protocol says, even when the program sends a message at once. The browser client handles either order; other clients may rely on this one.

## 0.1.0 (2026-12-31)

First version.

- A gateway that joins browsers to UDP game servers: one datagram is one UDP packet, one session one UDP socket.
- WebTransport, and WebSocket on the same host and port where UDP is blocked.
- Reliable messages beside packets, and a reliable way for packets too large for a datagram.
- Settings in one file, checked strictly, with `--check`, which also tries to listen.
- Limits for sessions, new sessions, packets, bytes, handshakes and quiet players. What one address did wrong does not close the door to the next good request from it.
- A connection that leads to no session, or whose session is over, is closed whatever the client leaves unfinished.
- An optional announcement that tells the game server who is behind a socket, with a token from the page if it gave one.
- Empty packets that no browser stumbles over.
- Pages that only watch stay connected; pages that hang do not.
- Certificates that are read again when they are renewed, without ending sessions.
- `--dev`: a page, a small arena and a certificate for the moment, in one command.
- Numbers for the operator on a local page, without addresses.
- A Rust library for servers that accept browsers directly.
- A browser client in one JavaScript module, with types. `connect` can be given up with an `AbortSignal`.
- `tools/licenses.mjs` writes the licenses that go with a built program.
