# Security

## Supported scope

No stable supported version or security response SLA is established for 0.1.0.

What the gateway does:

- It connects only to the literal addresses in its settings. A browser sends a name, never an address.
- It accepts only web pages from listed origins, or from its own host name if there is no list.
- It proves an address before it sends more than QUIC allows, and before it keeps anything for it when many handshakes are open.
- Handshakes, refusals, sessions, packets, bytes, frames and every queue have limits. One address, or one IPv6 /64, has its own. Handshakes that lead to no session count for their address, whether they fail, ask for something else or are refused.
- A connection ends with the time of its handshake or with its session, whatever the client leaves unfinished, and counts until its memory is given back.
- It encrypts everything between browser and gateway with TLS. WebTransport uses TLS 1.3 only.
- Nothing that a browser writes reaches the log, tokens included.
- The page with the numbers and the announcement of players use loopback addresses only. Logs and numbers hold no addresses of players unless `log_addresses` is set.

What it does not do:

- **The origin check does not stop programs.** Whoever writes a program can claim any origin and reach the game server as a player would.
- It does not protect the game server from what a player sends within the limits. The game server has to handle hostile packets, as on the open Internet.
- UDP between the gateway and the game server is not encrypted. Keep both on one computer or in one trusted network.
- The announcement holds addresses and tokens of players and is not signed. Every program on that computer can send or, if it takes the port first, read it.
- An attacker who shares an address with players, for example behind one router, can slow down or prevent their connecting while the attack goes on. A web page alone is not meant to be able to. Sessions that run are not affected.
- An attacker with many addresses can use up the places of a gateway. The limits protect the computer, not everybody's turn.
- An attacker with about 130 real addresses can hold so many closed connections in QUIC's memory that no new session gets in over WebTransport, until they expire after at most a minute. A client that announces slow acknowledgements may do it with fewer addresses; this was not measured. Browsers then use WebSocket.
- `--dev` is for one computer. Any page or program on that computer can connect.

## Dependencies

[Design](docs/design.md#known-open-faults-of-what-is-used) names the open faults that are known in the crates used here, and what they mean for this program. CI checks for new advisories every week. Before a release, the open issues of those crates are read as well.

## Reporting a vulnerability

Do not disclose exploit details, secrets or private player data in public issues. Use the repository's private vulnerability reporting feature (Security tab, "Report a vulnerability"). If it is unavailable, write to support@subspacereclamation.com and ask for a private channel, without the details of the vulnerability.

Provide the affected version or revision, a minimal synthetic reproduction, expected and observed behavior, and potential impact. Never include real credentials or personal information. Coordinate disclosure with maintainers before releasing exploit details.
