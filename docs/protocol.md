# The protocol

What a client and a server say to each other, version 1. This document is enough to write either side in any language. The byte examples in it are checked by the test `l2_the_byte_examples_in_the_protocol_document_are_true`.

## Words

- **Packet**: a piece of data that may be lost, repeated or arrive out of order. A gateway turns one packet into one UDP packet and one UDP packet into one packet. A packet may be empty.
- **Message**: a piece of data that arrives, once and in the order it was sent, while the session lives.
- **Session**: one connection of one client.

A gateway also turns each message into one UDP packet. The way from the browser to the gateway is then reliable and in order; the last step, usually on one computer, is UDP. What comes back from a UDP server is always packets.

The content of packets and messages belongs to the application. This protocol never looks into it.

## Address

    https://HOST:PORT/bt1/NAME      WebTransport
    wss://HOST:PORT/bt1/NAME        WebSocket

`bt1` is the version of this protocol. A server that is asked for another version, `/bt2/zone` for example, accepts the session only to send a Close frame with code 4009, so that an old page can tell its player to load it again. For this, the bidirectional stream of the server, the length before a frame and the Close frame stay as they are in every version. `NAME` says which game server is wanted: 1 to 64 characters from `a-z`, `0-9`, `-` and `_`. Nothing in it is percent-decoded. By default both transports use the same host and the same port number, UDP for WebTransport and TCP for WebSocket.

A page may put something of its own behind a `?`, for example a token that says who is playing:

    https://play.example.com:8443/bt1/zone?TOKEN

It has at most 1,024 characters of visible ASCII, everything else percent-encoded. A longer one is refused like a wrong path. The server does not decode it, does not log it, and hands it to the program of the operator: the library as `Request::query`, a gateway only in [its announcement](#who-is-behind-this-socket). Whether it is valid is for that program to decide. Make it valid for a short time, because addresses are easily copied.

There is no WebSocket or WebTransport subprotocol to ask for. The version is in the path, because every client on every transport can set that.

A server may refuse in two ways:

- With an HTTP status, before the session exists: 404 for a path that is not of this form, 403 for a web page that may not connect. Browsers hide the status from the page.
- With a Close frame as the first frame, after the session is accepted. The client then knows the reason. This is used for everything a player should be told, such as a full server.

## On WebTransport

- One WebTransport datagram is one packet, unchanged. There is no header.
- An empty packet travels as an empty Packet frame, in both directions, and never as an empty datagram. HTTP allows empty datagrams, but in Chrome before version 159 one that arrives can end the delivery of all later ones, without an error that a page could see. A server accepts empty datagrams all the same. A client should not count on getting one.
- The server opens one bidirectional stream as soon as it accepts the session. Both sides send frames on it, each frame behind its length: a 32-bit unsigned number, highest byte first, that counts the type byte and the content. A length of 0 is an error.
- A client that finishes or resets its half of the stream has ended the session, with code 4000 if there was no Close frame before. A server never finishes its half before its Close frame.
- The client opens no streams. The server may give it no credit for any.
- The client may send datagrams before it has seen the stream.

## On WebSocket

- One binary WebSocket message is one frame, without a length. Packets travel as Packet frames.
- A text message is an error.

## Frames

A frame is one type byte and its content. Numbers are unsigned, highest byte first.

| Type | Name | Sent by | Content |
| --- | --- | --- | --- |
| 0 | Limits | server | `largest_datagram` 16 bits, `largest_packet` 16 bits, `largest_message` 32 bits, `idle_seconds` 32 bits |
| 1 | Packet | both | The packet |
| 2 | Message | both | The message |
| 3 | Ping | client | 8 bytes of the client's choice |
| 4 | Pong | server | The 8 bytes of the Ping, then a round trip in microseconds, 32 bits |
| 5 | Close | both | Code, 16 bits, then the reason in UTF-8, at most 120 bytes |
| 6 | Alive | client | Nothing |

A receiver ignores a frame whose type it does not know, whatever its size up to the largest frame, and ignores content behind the fields listed here. Later versions of `bt1` may add either. The largest frame a server reads has 1 byte for the type and as many for the content as the largest of `largest_message`, `largest_packet` and 1,024. Everything else that breaks these rules ends the session with code 4007.

**Limits** is the first frame of a session that was not refused. It is sent again when a value changes.

- `largest_datagram`: the largest packet the server can send as a datagram on this path now. It usually grows shortly after the start, when QUIC has measured the path. 0 on WebSocket.
- `largest_packet`: the largest packet that may travel as a Packet frame, in both directions. 0 means that only empty Packet frames are allowed.
- `largest_message`: the largest Message, in both directions. A gateway states 65,507, the most that fits into one UDP packet.
- `idle_seconds`: the server ends the session with code 4002 when for this long neither a packet nor a Message nor an Alive came from the client. 0 means never.

What a client can send as a datagram is decided by its own WebTransport implementation. In a browser that is `datagrams.maxDatagramSize`.

**Packet** on WebTransport carries a packet that is empty or too large for a datagram. It is still a packet: a sender drops it when the stream is behind.

**Ping** may be sent up to 10 times a second. A server may leave more than that unanswered. On WebTransport a Ping travels on the stream, so the time until its Pong includes waiting for repairs and for frames before it. The number in the Pong does not: it is the round trip that the server's transport measures. 0 means that it does not know.

**Close** is the last frame of the side that ends the session. Messages sent before it arrive before it. The other side reads the code, then closes the transport. If it does not, the side that sent the frame does so: a server after two seconds, the client library after five. A code outside 4000 to 4999 from a client means 4000.

**Alive** says that the page still lives when it has nothing else to say. A client sends it when it has sent nothing else for a third of `idle_seconds`. It is not passed on to anybody.

### Examples

```bytes
Limits 1162 1400 65507 120   00 04 8a 05 78 00 00 ff e3 00 00 00 78
Packet "hi"              01 68 69
Packet ""                01
Message "gg"             02 67 67
Ping 1..8                03 01 02 03 04 05 06 07 08
Pong 1..8, 40 ms         04 01 02 03 04 05 06 07 08 00 00 9c 40
Close 4004 "full"        05 0f a4 66 75 6c 6c
Alive                    06
```

On a WebTransport stream the length comes first, so the Message is `00 00 00 03 02 67 67`.

## Ends and their codes

| Code | Name | Meaning | Connect again? |
| --- | --- | --- | --- |
| 4000 | done | The session ended as intended | |
| 4001 | stopping | The server is being stopped | Later, after a random pause |
| 4002 | idle | No packet or message came from the client for too long | Yes |
| 4003 | server_gone | The game server behind the gateway does not answer | Later |
| 4004 | full | No free place | Later |
| 4005 | too_many | Too many sessions from this address | After closing one |
| 4006 | too_fast | Too many new sessions at the moment | After a few seconds |
| 4007 | protocol | The other side broke this protocol | No |
| 4008 | unknown_server | There is no game server of that name | No |
| 4009 | version | The server does not speak the version in the path | After loading the page again |

4000 to 4099 belong to this protocol. Applications built on the library may use 4100 to 4999.

A client ends a session with a Close frame, on WebSocket also with a WebSocket Close that holds the code. On WebTransport it then waits until the server closes the transport. That is the sign that the server has read everything. On WebSocket it waits for the answer to its WebSocket Close, as browsers do. It may also just close the transport: then messages on their way can be lost, and the server learns no reliable code. A missing code, 0, 1000, 1001 and 1005 mean 4000.

A server answers a WebSocket Close with one of the same code. When the server closes a WebSocket itself, the close code repeats the code of the Close frame.

Behind a gateway, messages that arrived before the end are still sent to the game server, for five seconds at most.

If the transport breaks without a Close frame, the end has no code. The client library reports it as `lost`.

## Being alive

Dead connections are found by the transport: QUIC keep-alive on WebTransport, WebSocket Ping frames from the server on WebSocket. Both are answered by the browser itself, also in a hidden tab. A client that vanishes, or whose goodbye is lost, is noticed only by its silence, after 30 seconds by default. The frames Ping and Pong only measure the delay. They do not count as a sign of life of the page, because they would hide a page that hangs. For that there is Alive.

## Who is behind this socket

A gateway gives every session a UDP socket of its own, so to the game server all browser players come from the gateway's address. If the operator sets `announce`, the gateway says who they are. It sends UDP packets of ASCII text to that address, one line in each, without a line ending:

    bt1 open NAME SOCKET PLAYER QUERY
    bt1 close NAME SOCKET PLAYER

`SOCKET` is the address and port from which the game server sees the session. `PLAYER` is the address and port of the browser as the gateway saw it when the session began. IPv6 addresses stand in brackets. `QUERY` is what the page put behind the `?`, as it wrote it. It has no spaces. Without one, the line ends after `PLAYER`.

    bt1 open zone 127.0.0.1:53124 203.0.113.9:40112
    bt1 open zone 127.0.0.1:53125 203.0.113.9:40113 ticket=8f2c

- The gateway sends `open` before the first packet of the session, and again every 10 seconds while it lasts. A listener that starts late or misses one learns it from the next. Treat a socket that was not repeated for 30 seconds as closed.
- `SOCKET` can be given to another player after `close`. The newest line counts.
- The two arrive on different sockets of the listener, so read this one first.
- The announcement goes to a loopback address only, because it holds addresses and tokens of players and is not protected. Any program on that computer could send the same lines. Check that they come from a loopback address.

## Changes

A change that an existing client or server would misread gets a new version in the path. A server can offer several versions at once.
