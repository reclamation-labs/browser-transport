// Compiled, never run: what the README shows and the types promise.
import { connect, Code, ConnectError } from "../../client/browser-transport.js";
import type { ConnectOptions, End, Received, Session } from "../../client/browser-transport.js";

export async function play(signal: AbortSignal): Promise<End> {
  const options: ConnectOptions = { transport: "auto", certificateHash: ["00"], keepAlive: false, signal };
  const session: Session = await connect("https://play.example.com:8443/bt1/zone", options);
  session.onmessage = (data, reliable) => {
    const size: number = data.byteLength;
    const sure: boolean = reliable;
    return void [size, sure];
  };
  const taken: boolean = session.send(new Uint8Array([1, 2, 3]));
  await session.sendMessage(new ArrayBuffer(3));
  for await (const { data, reliable } of session) {
    const one: Received = { data, reliable };
    void one;
  }
  const roundTrip: number | null = session.roundTrip;
  const late: number = session.dropped.tooOld;
  void [taken, roundTrip, late];
  // @ts-expect-error A text is not a packet.
  session.send("text");
  // @ts-expect-error There is no such transport.
  await connect("https://play.example.com/bt1/zone", { transport: "udp" });
  session.close(4100, "enough");
  return session.closed;
}

export function isFull(error: unknown): boolean {
  return error instanceof ConnectError && error.code === Code.FULL && error.attempts.length > 0;
}
