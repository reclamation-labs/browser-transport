/**
 * Browser Transport, the client for web pages. Protocol: docs/protocol.md.
 *
 * Copyright (c) 2026 Reclamation Labs LLC. MIT License.
 *
 *     import { connect } from "./browser-transport.js";
 *
 *     const session = await connect("https://play.example.com/bt1/zone");
 *     session.onmessage = (data, reliable) => { ... };
 *     session.send(bytes);
 *     const end = await session.closed;
 *
 * @module
 */

const LIMITS = 0, PACKET = 1, MESSAGE = 2, PING = 3, PONG = 4, CLOSE = 5, ALIVE = 6;

/** What the numbers in `closed` and `ConnectError` mean. */
export const Code = Object.freeze({
  DONE: 4000,
  STOPPING: 4001,
  IDLE: 4002,
  SERVER_GONE: 4003,
  FULL: 4004,
  TOO_MANY: 4005,
  TOO_FAST: 4006,
  PROTOCOL: 4007,
  UNKNOWN_SERVER: 4008,
  VERSION: 4009,
});

/** No transport led to a session, or the server refused. */
export class ConnectError extends Error {
  /**
   * @param {string} message
   * @param {number | null} code
   * @param {{ transport: string, reason: string }[]} attempts
   */
  constructor(message, code, attempts) {
    super(message);
    this.name = "ConnectError";
    /** The server's code if it refused, otherwise null. */
    this.code = code;
    /** What was tried, and how each attempt failed. */
    this.attempts = attempts;
  }
}

/** A refusal by the server. Another transport would not change it. */
class Refused extends Error {
  /** @param {number} code @param {string} reason */
  constructor(code, reason) {
    super(reason);
    this.code = code;
  }
}

/**
 * Opens a session: WebTransport first, WebSocket if that fails or takes too long.
 *
 * @param {string} url for example `https://play.example.com/bt1/zone`
 * @param {import("./browser-transport.js").ConnectOptions} [options]
 * @returns {Promise<Session>}
 * @throws {ConnectError} if no transport led to a session or the server refused
 * @throws {TypeError} if `options.transport` is not one of the three
 * @throws the reason of `options.signal` if that was aborted
 */
export async function connect(url, options = {}) {
  const { signal } = options;
  const wanted = options.transport ?? "auto";
  if (!["auto", "webtransport", "websocket"].includes(wanted)) {
    throw new TypeError(`transport cannot be ${wanted}`);
  }
  const attempts = [];
  /** @type {[string, () => WebTransportLink | WebSocketLink, number][]} */
  const ways = [
    ["webtransport", () => new WebTransportLink(url, options), options.webTransportTimeout ?? 4000],
    ["websocket", () => new WebSocketLink(url, options), options.webSocketTimeout ?? 6000],
  ];
  for (const [transport, open, time] of ways) {
    signal?.throwIfAborted();
    if (wanted !== "auto" && wanted !== transport) continue;
    /** @type {WebTransportLink | WebSocketLink | undefined} */
    let link;
    /** @type {ReturnType<typeof setTimeout> | undefined} */
    let timer;
    /** @type {() => void} */
    let abort = () => {};
    try {
      link = open();
      const session = new Session(link, options);
      const late = new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error(`no answer within ${time} ms`)), time);
        abort = () => reject(signal?.reason);
        signal?.addEventListener("abort", abort);
      });
      await Promise.race([session._started, late]);
      session.attempts = attempts;
      return session;
    } catch (error) {
      link?.close(Code.DONE, "");
      signal?.throwIfAborted();
      const reason = error instanceof Error ? error.message : String(error);
      attempts.push({ transport, reason });
      if (error instanceof Refused) {
        throw new ConnectError(`the server refused: ${reason}`, error.code, attempts);
      }
    } finally {
      clearTimeout(timer);
      signal?.removeEventListener("abort", abort);
    }
  }
  const tried = attempts.map((one) => `${one.transport}: ${one.reason}`).join("; ");
  throw new ConnectError(`could not connect (${tried})`, null, attempts);
}

/** One connection to a server. Made by `connect`. */
export class Session {
  #link;
  /** Packets that wait for the transport, with the time they came. @type {[number, Uint8Array][]} */
  #waiting = [];
  #mostWaiting;
  #maxAge;
  #pumping = false;
  #unsent = 0;
  #limits = { datagram: 0, packet: 0, message: 0 };
  #dropped = { tooMany: 0, tooOld: 0, tooLarge: 0, unread: 0 };
  /** @type {{ data: Uint8Array, reliable: boolean }[]} */
  #inbox = [];
  #inboxPackets = 0;
  /** @type {((data: Uint8Array, reliable: boolean) => void) | null} */
  #onmessage = null;
  /** Those who wait for something to read. @type {(() => void)[]} */
  #readers = [];
  /** @type {number | null} */
  #roundTrip = null;
  #ping = { number: 0, sent: 0 };
  #timer;
  #keepAlive;
  /** @type {ReturnType<typeof setInterval> | undefined} */
  #aliveTimer;
  /** When something last went out that shows the server that this page lives. */
  #lastSign = performance.now();
  #over = false;
  /** @type {(end: { code: number | null, reason: string, by: "server" | "page" | "lost" }) => void} */
  #end;
  /** @type {() => void} */
  #begin;
  /** @type {(error: Error) => void} */
  #fail;

  /**
   * Not for pages: use `connect`.
   * @param {WebTransportLink | WebSocketLink} link
   * @param {import("./browser-transport.js").ConnectOptions} options
   */
  constructor(link, options) {
    this.#link = link;
    this.#mostWaiting = options.maxWaiting ?? 32;
    this.#maxAge = options.maxAge ?? 250;
    this.#keepAlive = options.keepAlive ?? true;
    const started = withResolvers();
    const closed = withResolvers();
    this.#begin = started.resolve;
    this.#fail = started.reject;
    this.#end = closed.resolve;
    started.promise.catch(() => {});
    /** @internal */
    this._started = started.promise;
    /**
     * Settles when the session has ended, and says why. Never rejects.
     * @type {Promise<{ code: number | null, reason: string, by: "server" | "page" | "lost" }>}
     */
    this.closed = closed.promise;
    /**
     * What was tried before this transport, and how it failed. Empty if the
     * first choice worked.
     * @type {{ transport: string, reason: string }[]}
     */
    this.attempts = [];
    this.#timer = setInterval(() => this.#sendPing(), 2000);
    link.start({
      packet: (data) => this.#arrived(data, false),
      frame: (frame) => this.#frame(frame),
      end: (code, reason, by) => this.#ended(code, reason, by),
    });
  }

  /** `"webtransport"` or `"websocket"`. On the second, one lost packet holds up all behind it. */
  get transport() {
    return this.#link.kind;
  }

  /** The time to the server and back in milliseconds, or null before the first measurement. */
  get roundTrip() {
    return this.#roundTrip;
  }

  /** The largest packet that `send` takes now. */
  get maxPacketSize() {
    return Math.max(this.#limits.packet, this.maxDatagramSize);
  }

  /** The largest packet that goes as a datagram. 0 on WebSocket. */
  get maxDatagramSize() {
    return this.#link.maxDatagramSize;
  }

  /** The largest message that `sendMessage` takes. */
  get maxMessageSize() {
    return this.#limits.message;
  }

  /**
   * Packets dropped in this page: `tooMany` and `tooOld` waited for the network,
   * `tooLarge` could not be sent at all, `unread` were not taken by the page.
   */
  get dropped() {
    return { ...this.#dropped };
  }

  /**
   * Sends a packet. It may be lost. The bytes are copied.
   *
   * @param {Uint8Array | ArrayBuffer} bytes
   * @returns {boolean} false if it was dropped at once
   */
  send(bytes) {
    if (this.#over) return false;
    const packet = copy(bytes);
    // An empty datagram is a trap: in Chrome before 159 one that arrives ends
    // the delivery of all others. So an empty packet takes the stream.
    const fits = packet.length > 0 && packet.length <= this.maxDatagramSize;
    if (this.#link.kind === "webtransport" && !fits) return this.#sendFramed(packet);
    if (packet.length > this.maxPacketSize) {
      this.#dropped.tooLarge++;
      return false;
    }
    this.#waiting.push([performance.now(), packet]);
    if (this.#waiting.length > this.#mostWaiting) {
      this.#waiting.shift();
      this.#dropped.tooMany++;
    }
    this.#pump();
    return true;
  }

  /** @param {Uint8Array} packet */
  #sendFramed(packet) {
    if (packet.length > this.#limits.packet) {
      this.#dropped.tooLarge++;
      return false;
    }
    if (this.#unsent > 64 * 1024) {
      this.#dropped.tooMany++;
      return false;
    }
    this.#sendFrame(PACKET, packet).catch(() => {});
    return true;
  }

  /**
   * Sends a message. It arrives, in order, unless the session ends.
   *
   * @param {Uint8Array | ArrayBuffer} bytes
   * @returns {Promise<void>} settles when the transport has taken it
   * @throws {TypeError} if it is neither of the two types
   * @throws {RangeError} if it is larger than `maxMessageSize`
   * @throws {Error} if the session has ended, or more than a mebibyte waits.
   *   If it ends while the message waits, the message may have arrived or not
   */
  async sendMessage(bytes) {
    const message = copy(bytes);
    if (this.#over) throw new Error("the session has ended");
    if (message.length > this.maxMessageSize) {
      throw new RangeError(`a message may have ${this.maxMessageSize} bytes`);
    }
    if (this.#unsent > 1024 * 1024) throw new Error("too many messages are waiting");
    await this.#sendFrame(MESSAGE, message);
  }

  /** @param {number} type @param {Uint8Array} content */
  async #sendFrame(type, content) {
    this.#unsent += content.length;
    if (type !== PING) this.#lastSign = performance.now();
    try {
      await this.#link.sendFrame(type, content);
    } finally {
      this.#unsent -= content.length;
    }
  }

  /** Hands packets to the transport as fast as it takes them. */
  async #pump() {
    if (this.#pumping) return;
    this.#pumping = true;
    try {
      while (this.#waiting.length > 0 && !this.#over) {
        await this.#link.ready();
        const next = this.#waiting.shift();
        if (!next) break;
        if (performance.now() - next[0] > this.#maxAge) {
          this.#dropped.tooOld++;
        } else {
          this.#link.sendPacket(next[1]);
          this.#lastSign = performance.now();
        }
      }
    } catch {
      // The transport broke. `closed` tells the page.
    } finally {
      this.#pumping = false;
    }
  }

  /**
   * Called with each packet and message: `(data, reliable)`. What came before
   * it was set is delivered then. If it throws, the error is reported as that
   * of any event handler, and the next packet arrives all the same.
   */
  get onmessage() {
    return this.#onmessage;
  }

  set onmessage(handler) {
    this.#onmessage = handler;
    while (this.#onmessage && this.#inbox.length > 0) {
      const { data, reliable } = this.#take();
      this.#deliver(data, reliable);
    }
  }

  /** @param {Uint8Array} data @param {boolean} reliable */
  #deliver(data, reliable) {
    try {
      this.#onmessage?.(data, reliable);
    } catch (error) {
      // The page's mistake is not the connection's.
      report(error);
    }
  }

  /** The other way to read: `for await (const { data, reliable } of session)`. */
  async *[Symbol.asyncIterator]() {
    for (;;) {
      while (this.#inbox.length > 0) yield this.#take();
      if (this.#over) return;
      await new Promise((resolve) => this.#readers.push(() => resolve(undefined)));
    }
  }

  #wake() {
    for (const reader of this.#readers.splice(0)) reader();
  }

  #take() {
    const next = /** @type {{ data: Uint8Array, reliable: boolean }} */ (this.#inbox.shift());
    if (!next.reliable) this.#inboxPackets--;
    return next;
  }

  /** @param {Uint8Array} data @param {boolean} reliable */
  #arrived(data, reliable) {
    if (this.#over) return;
    if (this.#onmessage) {
      this.#deliver(data, reliable);
      return;
    }
    this.#inbox.push({ data, reliable });
    if (!reliable && ++this.#inboxPackets > 256) {
      this.#inbox.splice(this.#inbox.findIndex((one) => !one.reliable), 1);
      this.#inboxPackets--;
      this.#dropped.unread++;
    }
    if (this.#inbox.length - this.#inboxPackets > 1024) {
      this.close(Code.DONE, "the page does not read its messages");
    }
    this.#wake();
  }

  /** @param {Uint8Array} frame */
  #frame(frame) {
    const content = frame.subarray(1);
    const view = new DataView(content.buffer, content.byteOffset, content.byteLength);
    switch (frame[0]) {
      case LIMITS: {
        const first = this.#limits.message === 0;
        this.#limits = {
          datagram: view.getUint16(0),
          packet: view.getUint16(2),
          message: view.getUint32(4),
        };
        this.#begin();
        if (first) {
          this.#sendPing();
          this.#stayAlive(view.getUint32(8) * 1000);
        }
        break;
      }
      case PACKET:
        // A copy, so that `data.buffer` holds the packet and nothing else.
        this.#arrived(content.slice(), false);
        break;
      case MESSAGE:
        this.#arrived(content.slice(), true);
        break;
      case PONG:
        if (view.getUint32(4) === this.#ping.number) {
          // A ping on a stream also measures the repairs of the stream. So the
          // server says what its transport measures without them.
          const measured = this.transport === "webtransport" ? view.getUint32(8) / 1000 : 0;
          this.#roundTrip = measured || performance.now() - this.#ping.sent;
        }
        break;
      case CLOSE: {
        const reason = new TextDecoder().decode(content.subarray(2));
        this.#fail(new Refused(view.getUint16(0), reason));
        this.#ended(view.getUint16(0), reason, "server");
        this.#link.close(Code.DONE, "");
        break;
      }
      // Other types come from a later version and are ignored.
    }
  }

  /**
   * Tells the server now and then that this page lives, when nothing else does.
   * @param {number} idle after how many milliseconds of silence the server ends the session
   */
  #stayAlive(idle) {
    if (!this.#keepAlive || idle === 0 || this.#over) return;
    this.#aliveTimer = setInterval(() => {
      if (performance.now() - this.#lastSign < idle / 3) return;
      this.#sendFrame(ALIVE, new Uint8Array(0)).catch(() => {});
    }, idle / 6);
  }

  #sendPing() {
    const content = new Uint8Array(8);
    this.#ping = { number: this.#ping.number + 1, sent: performance.now() };
    new DataView(content.buffer).setUint32(4, this.#ping.number);
    this.#link.sendFrame(PING, content).catch(() => {});
  }

  /** @param {number | null} code @param {string} reason @param {"server" | "page" | "lost"} by */
  #ended(code, reason, by) {
    if (this.#over) return;
    this.#over = true;
    clearInterval(this.#timer);
    clearInterval(this.#aliveTimer);
    this.#waiting.length = 0;
    this.#fail(new Error(reason || "the connection was closed"));
    this.#end({ code, reason, by });
    this.#wake();
  }

  /**
   * Ends the session. Messages sent before still arrive if the network allows
   * it. Nothing is delivered to the page after this.
   *
   * @param {number} [code] 4000, or 4100 to 4999 for your own meanings
   * @param {string} [reason] at most 120 bytes
   */
  close(code = Code.DONE, reason = "") {
    if (this.#over) return;
    if (!Number.isInteger(code) || code < 4000 || code > 4999) {
      throw new RangeError("a code is from 4000 to 4999");
    }
    if (new TextEncoder().encode(reason).length > 120) {
      throw new RangeError("a reason may have 120 bytes");
    }
    this.#inbox.length = 0;
    this.#inboxPackets = 0;
    this.#ended(code, reason, "page");
    this.#link.close(code, reason);
  }
}

/**
 * What a link tells its session.
 * @typedef {{
 *   packet(data: Uint8Array): void,
 *   frame(frame: Uint8Array): void,
 *   end(code: number | null, reason: string, by: "server" | "lost"): void,
 * }} Listener
 */

/** WebTransport: datagrams, and one stream for frames. */
class WebTransportLink {
  /** @type {"webtransport"} */
  kind = "webtransport";
  #transport;
  /** @type {WritableStreamDefaultWriter<Uint8Array> | null} */
  #datagrams = null;
  /** @type {WritableStreamDefaultWriter<Uint8Array> | null} */
  #frames = null;
  #closing = false;

  /** @param {string} url @param {import("./browser-transport.js").ConnectOptions} options */
  constructor(url, options) {
    if (typeof WebTransport === "undefined") {
      throw new Error("this browser or page has no WebTransport");
    }
    /** @type {any} */
    const settings = { congestionControl: "low-latency" };
    const hashes = [options.certificateHash ?? []].flat();
    if (hashes.length > 0) {
      settings.serverCertificateHashes = hashes.map((hash) => ({
        algorithm: "sha-256",
        value: typeof hash === "string" ? fromHex(hash) : hash,
      }));
    }
    this.#transport = new WebTransport(url, settings);
    this.#transport.ready.catch(() => {});
    this.#transport.closed.catch(() => {});
  }

  get maxDatagramSize() {
    return this.#transport.datagrams.maxDatagramSize;
  }

  /** @param {Listener} listener */
  async start(listener) {
    const transport = this.#transport;
    transport.closed.then(
      (info) => listener.end(info.closeCode || Code.DONE, info.reason ?? "", "server"),
      (error) => listener.end(null, error.message || "the connection was lost", "lost"),
    );
    try {
      await transport.ready;
      /** @type {any} The names of these changed, and browsers know old or new ones. */
      const datagrams = transport.datagrams;
      datagrams.outgoingMaxAge = 250;
      if ("incomingMaxBufferedDatagrams" in datagrams) datagrams.incomingMaxBufferedDatagrams = 256;
      else datagrams.incomingHighWaterMark = 256;
      const writer = (datagrams.createWritable?.() ?? datagrams.writable).getWriter();
      this.#datagrams = writer;
      const reading = each(datagrams.readable, (data) => {
        const whole = data.byteLength === data.buffer.byteLength;
        listener.packet(whole ? data : data.slice());
      });
      reading.then(() => this.#stopped(listener, "receiving packets"));
      const writing = writer.closed.catch(() => {});
      writing.then(() => this.#stopped(listener, "sending packets"));

      const streams = transport.incomingBidirectionalStreams.getReader();
      const { value: stream } = await streams.read();
      streams.releaseLock();
      if (!stream) return;
      this.#frames = stream.writable.getWriter();
      const split = splitter(listener.frame);
      await each(stream.readable, split);
      this.#stopped(listener, "receiving messages");
    } catch (error) {
      // `closed` says it too, unless the server broke the protocol.
      listener.end(null, error instanceof Error ? error.message : String(error), "lost");
      this.close(Code.PROTOCOL, "");
    }
  }

  /**
   * A stream of the transport has ended. Usually the transport has too and says
   * why. If it has not, half of the session is gone without a word, and a
   * session that looks open would be a lie.
   * @param {Listener} listener @param {string} what
   */
  async #stopped(listener, what) {
    await Promise.race([this.#transport.closed.catch(() => {}), pause(1000)]);
    if (this.#closing) return;
    listener.end(null, `the browser stopped ${what}`, "lost");
    this.close(Code.DONE, "");
  }

  async ready() {
    await this.#datagrams?.ready;
  }

  /** @param {Uint8Array} packet */
  sendPacket(packet) {
    this.#datagrams?.write(packet).catch(() => {});
  }

  /** @param {number} type @param {Uint8Array} content */
  async sendFrame(type, content) {
    const frame = new Uint8Array(5 + content.length);
    new DataView(frame.buffer).setUint32(0, 1 + content.length);
    frame[4] = type;
    frame.set(content, 5);
    await this.#frames?.write(frame);
  }

  /** @param {number} closeCode @param {string} reason */
  async close(closeCode, reason) {
    this.#closing = true;
    if (this.#frames) {
      // The frame goes behind the last messages. The server reads them all and
      // then closes the transport, which is the sign that nothing is lost.
      const text = new TextEncoder().encode(reason);
      const content = new Uint8Array(2 + text.length);
      new DataView(content.buffer).setUint16(0, closeCode);
      content.set(text, 2);
      this.sendFrame(CLOSE, content).catch(() => {});
      this.#frames.close().catch(() => {});
      await Promise.race([this.#transport.closed.catch(() => {}), pause(5000)]);
    }
    try {
      this.#transport.close({ closeCode, reason });
    } catch {
      // It is closed already.
    }
  }
}

/** WebSocket: every message is one frame. */
class WebSocketLink {
  /** @type {"websocket"} */
  kind = "websocket";
  maxDatagramSize = 0;
  #socket;

  /** @param {string} url @param {import("./browser-transport.js").ConnectOptions} options */
  constructor(url, options) {
    this.#socket = new WebSocket(options.webSocketUrl ?? url.replace(/^http/, "ws"));
    this.#socket.binaryType = "arraybuffer";
  }

  /** @param {Listener} listener */
  start(listener) {
    const socket = this.#socket;
    socket.onmessage = ({ data }) => {
      if (data instanceof ArrayBuffer && data.byteLength > 0) listener.frame(new Uint8Array(data));
    };
    socket.onclose = ({ code, reason }) => {
      if (code >= 4000) listener.end(code, reason, "server");
      else listener.end(null, reason || `the connection was lost (${code})`, "lost");
    };
  }

  async ready() {
    // What is behind this in the browser cannot be called back, so little is put there.
    while (this.#open() && this.#socket.bufferedAmount > 16 * 1024) await pause(5);
  }

  /** @param {Uint8Array} packet */
  sendPacket(packet) {
    this.#write(PACKET, packet);
  }

  /** @param {number} type @param {Uint8Array} content */
  async sendFrame(type, content) {
    this.#write(type, content);
    while (this.#open() && this.#socket.bufferedAmount > 256 * 1024) await pause(20);
    if (!this.#open()) throw new Error("the session has ended");
  }

  /** What waits in a socket that is not open stays there, and its count never falls. */
  #open() {
    return this.#socket.readyState === WebSocket.OPEN;
  }

  /** @param {number} type @param {Uint8Array} content */
  #write(type, content) {
    if (!this.#open()) return;
    const frame = new Uint8Array(1 + content.length);
    frame[0] = type;
    frame.set(content, 1);
    this.#socket.send(frame);
  }

  /** @param {number} code @param {string} reason */
  close(code, reason) {
    this.#socket.close(code, reason);
  }
}

/** Reports an error as the browser reports one in an event handler. @param {unknown} error */
function report(error) {
  if (typeof reportError === "function") reportError(error);
  else setTimeout(() => { throw error; });
}

/** @param {number} time */
function pause(time) {
  return new Promise((resolve) => setTimeout(resolve, time));
}

/** @param {ReadableStream<Uint8Array>} stream @param {(chunk: Uint8Array) => void} take */
async function each(stream, take) {
  const reader = stream.getReader();
  for (;;) {
    // An error here means that the connection ended, which `closed` reports.
    const { value, done } = await reader.read().catch(() => ({ value: undefined, done: true }));
    if (done || !value) return;
    take(value);
  }
}

/**
 * Cuts a stream of bytes into frames, each behind its length.
 * @param {(frame: Uint8Array) => void} give
 */
function splitter(give) {
  let rest = new Uint8Array(0);
  return (/** @type {Uint8Array} */ chunk) => {
    let bytes = chunk;
    if (rest.length > 0) {
      bytes = new Uint8Array(rest.length + chunk.length);
      bytes.set(rest);
      bytes.set(chunk, rest.length);
    }
    let at = 0;
    while (bytes.length - at >= 4) {
      const length = new DataView(bytes.buffer, bytes.byteOffset + at).getUint32(0);
      if (length === 0 || length > 1 << 24) throw new Error("the server sent a wrong length");
      if (bytes.length - at - 4 < length) break;
      give(bytes.slice(at + 4, at + 4 + length));
      at += 4 + length;
    }
    rest = bytes.slice(at);
  };
}

/** @param {Uint8Array | ArrayBuffer} bytes */
function copy(bytes) {
  if (!(bytes instanceof Uint8Array || bytes instanceof ArrayBuffer)) {
    throw new TypeError("only a Uint8Array or an ArrayBuffer can be sent");
  }
  return bytes instanceof Uint8Array ? bytes.slice() : new Uint8Array(bytes.slice(0));
}

/** @param {string} text */
function fromHex(text) {
  const digits = text.replaceAll(":", "");
  if (!/^[0-9a-f]{64}$/i.test(digits)) throw new TypeError("a SHA-256 hash has 64 hex digits");
  return Uint8Array.from(digits.match(/../g) ?? [], (pair) => parseInt(pair, 16));
}

/** `Promise.withResolvers`, which older browsers do not have. */
function withResolvers() {
  /** @type {any} */
  const all = {};
  all.promise = new Promise((resolve, reject) => Object.assign(all, { resolve, reject }));
  return all;
}
