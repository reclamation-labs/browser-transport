/** Browser Transport, the client for web pages. MIT License. */

export interface ConnectOptions {
  /** Which transport to use. `"auto"`, the default, tries WebTransport, then WebSocket. */
  transport?: "auto" | "webtransport" | "websocket";
  /** How long WebTransport may take, in milliseconds. Default 4000. */
  webTransportTimeout?: number;
  /** How long WebSocket may take, in milliseconds. Default 6000. */
  webSocketTimeout?: number;
  /** The address for WebSocket if it differs: by default the same with `wss`. */
  webSocketUrl?: string;
  /**
   * The SHA-256 hash of a certificate that no authority signed, as hex digits
   * or bytes. For development. WebTransport only.
   */
  certificateHash?: string | Uint8Array | (string | Uint8Array)[];
  /** How many packets may wait for the network in this page. Default 32. */
  maxWaiting?: number;
  /** How long a packet may wait in this page, in milliseconds. Default 250. */
  maxAge?: number;
  /**
   * Whether the client tells the server that this page lives when the page
   * sends nothing. Default true. With false, a page that only watches is cut
   * off with `Code.IDLE` after the server's limit, 120 seconds by default.
   */
  keepAlive?: boolean;
  /** Gives up when it is aborted. `connect` then rejects with its reason. */
  signal?: AbortSignal;
}

export interface End {
  /** 4000 to 4999, see `Code`. Null if the connection was lost. */
  code: number | null;
  reason: string;
  by: "server" | "page" | "lost";
}

export interface Received {
  data: Uint8Array;
  /** True for a message, false for a packet. */
  reliable: boolean;
}

export interface Dropped {
  /** Newer packets took their place while the network was slow. */
  tooMany: number;
  /** Waited longer than `maxAge`. */
  tooOld: number;
  /** Larger than `maxPacketSize`. */
  tooLarge: number;
  /** Received, but the page did not read them. */
  unread: number;
}

export declare const Code: {
  readonly DONE: 4000;
  readonly STOPPING: 4001;
  readonly IDLE: 4002;
  readonly SERVER_GONE: 4003;
  readonly FULL: 4004;
  readonly TOO_MANY: 4005;
  readonly TOO_FAST: 4006;
  readonly PROTOCOL: 4007;
  readonly UNKNOWN_SERVER: 4008;
  readonly VERSION: 4009;
};

export declare class ConnectError extends Error {
  /** The server's code if it refused, otherwise null. */
  readonly code: number | null;
  /** What was tried, and how each attempt failed. */
  readonly attempts: { transport: string; reason: string }[];
}

/** One connection to a server. Made by `connect`. */
export declare class Session implements AsyncIterable<Received> {
  private constructor();
  /** On `"websocket"`, one lost packet holds up all behind it. */
  readonly transport: "webtransport" | "websocket";
  /** What was tried before this transport, and how it failed. */
  readonly attempts: { transport: string; reason: string }[];
  /** To the server and back in milliseconds. Null before the first measurement. */
  readonly roundTrip: number | null;
  /** The largest packet that `send` takes now. It can change. */
  readonly maxPacketSize: number;
  /** The largest packet that goes as a datagram. 0 on WebSocket. */
  readonly maxDatagramSize: number;
  /** The largest message that `sendMessage` takes. */
  readonly maxMessageSize: number;
  /** Packets dropped in this page. */
  readonly dropped: Dropped;
  /** Settles when the session has ended, and says why. Never rejects. */
  readonly closed: Promise<End>;
  /**
   * Called with each packet and message. What came before it was set is
   * delivered then. What it throws goes to `reportError`, and the next packet
   * arrives all the same. Not called after `close`.
   */
  onmessage: ((data: Uint8Array, reliable: boolean) => void) | null;
  /**
   * Sends a packet, which may be lost. Returns false if it was dropped at once.
   * @throws {TypeError} if `bytes` is of another type
   */
  send(bytes: Uint8Array | ArrayBuffer): boolean;
  /**
   * Sends a message, which arrives in order. Settles when the transport has taken
   * it. Rejects with
   * - a `RangeError` if it is larger than `maxMessageSize`,
   * - a `TypeError` if `bytes` is of another type,
   * - an `Error` if the session has ended, or if more than a mebibyte is waiting.
   *
   * It always settles. When the session ends while a message waits, it rejects,
   * and nobody can say whether the message arrived.
   */
  sendMessage(bytes: Uint8Array | ArrayBuffer): Promise<void>;
  /**
   * Ends the session with a code from 4000 to 4999 and a reason of at most 120
   * bytes. Messages sent before still arrive if the network allows it.
   * @throws {RangeError} if the code or the reason is not allowed
   */
  close(code?: number, reason?: string): void;
  /** What arrives, until the end. With several readers, each packet goes to one. */
  [Symbol.asyncIterator](): AsyncIterableIterator<Received>;
}

/**
 * Opens a session: WebTransport first, WebSocket if that fails or takes too long.
 * The address may carry a query of at most 1,024 characters, for example a
 * token: `https://play.example.com:8443/bt1/zone?token`.
 *
 * Rejects with a `ConnectError` if no transport led to a session or the server
 * refused, with a `TypeError` if `options.transport` is not one of the three, and
 * with the reason of `options.signal` if that is aborted.
 */
export declare function connect(url: string, options?: ConnectOptions): Promise<Session>;
