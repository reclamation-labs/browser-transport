// Real headless browsers against the real gateway. Run with:
//     cargo test --test browser -- --ignored b6_chrome
import assert from "node:assert/strict";
import { after, afterEach, before, beforeEach, test as plainTest } from "node:test";
import {
  Browser, badNetwork, blankPage, browserName, cleanUp, closeTabs, deafServer, listen, python, silentServer,
  startDev, startEcho, startGateway,
} from "./harness.mjs";

const BOTH = ["webtransport", "websocket"];
let browser, blank, dev, direct, said;

const test = (name, work) => plainTest(name, { timeout: 90_000 }, work);

before(async () => {
  const echo = await python("echo.py", "0");
  dev = await startDev("--server", echo.found[1]);
  direct = await startEcho();
  blank = await blankPage();
  browser = await Browser.start();
  console.log(`testing in ${browserName}: ${browser.version}`);
});
after(cleanUp);

// One run has to tell the cause, also on a computer that nobody can visit.
beforeEach(() => (said = listen()));
afterEach(async (context) => {
  if (context.passed || !browser) return;
  const numbers = await fetch(`${dev.page}metrics`).then((answer) => answer.text(), String);
  const counted = numbers.split("\n").filter((line) => !line.startsWith("#") && !line.endsWith(" 0"));
  console.log(`${context.name} failed in ${browser.version}\n${said()}\n--- numbers\n${counted.join("\n")}`);
  await closeTabs();
});

/**
 * A page with the client loaded and helpers to use it. `facts` say where to
 * connect: to the gateway, or to a server built on the library.
 */
async function page(facts = dev.dev) {
  const tab = await browser.open(blank);
  await tab.run(async (facts) => {
    Object.assign(window, await import("/browser-transport.js"));
    window.to = (name, options = {}) =>
      connect((options.url ?? facts.url) + name, {
        webSocketUrl: facts.webSocketUrl + name,
        certificateHash: facts.certificateHash,
        // A slow computer is not a blocked network.
        webTransportTimeout: 15_000,
        ...options,
      });
    // Something that is different for each number and size.
    window.bytes = (size, n) => Uint8Array.from({ length: size }, (_, at) => (at * 31 + n * 7) & 255);
    window.same = (a, b) => a.length === b.length && a.every((one, at) => one === b[at]);
    window.next = async (session) => (await session[Symbol.asyncIterator]().next()).value;
    window.soon = async (work) => {
      const end = performance.now() + 15_000;
      while (!work()) {
        if (performance.now() > end) throw new Error(`never became true: ${work}`);
        await new Promise((resolve) => setTimeout(resolve, 5));
      }
    };
  }, facts);
  return tab;
}

/**
 * Sends packets of these sizes through the gateway and an unchanged echo, each
 * until it comes back, and returns what would explain a failure. With `older`
 * the browser is asked for its datagrams as a stream of bytes, as Chrome before
 * version 159 gives them by itself.
 */
async function echoed(tab, transport, sizes, older = false) {
  return tab.run(async (transport, sizes, older) => {
    const Real = WebTransport;
    let real = null, streams = null;
    window.WebTransport = function (url, options) {
      real = new Real(url, older ? { ...options, datagramsReadableType: "bytes" } : options);
      return real;
    };
    let session;
    try {
      session = await to("zone", { transport });
    } finally {
      window.WebTransport = Real;
    }
    let end = "open";
    session.closed.then((one) => (end = one));
    // The path is measured shortly after the start. 1,200 bytes fit then.
    if (transport === "webtransport") await soon(() => session.maxDatagramSize >= 1000);
    const tries = [], wrong = [];
    for (const wanted of sizes) {
      const size = { datagram: session.maxDatagramSize, packet: session.maxPacketSize }[wanted] ?? wanted;
      const sent = bytes(size, size);
      let back = null;
      session.onmessage = (data) => {
        if (data.length === size) back = data;
      };
      let count = 0;
      for (; !back && count < 200; count++) {
        session.send(sent);
        await new Promise((resolve) => setTimeout(resolve, 10));
      }
      tries.push(`${size}: ${back ? count : "never"}`);
      if (!back || !same(back, sent)) wrong.push(size);
    }
    const facts = {
      tries, end, dropped: session.dropped, used: session.transport,
      largest: session.maxDatagramSize, packet: session.maxPacketSize,
    };
    if (real) {
      facts.stats = await real.getStats?.().then((all) => all.datagrams, String);
      // Only a stream of bytes can be read by a reader with a buffer. Asked of
      // a second one, because the reader of the first is taken.
      const other = new Real(real.url ?? "https://127.0.0.1:9/", older ? { datagramsReadableType: "bytes" } : {});
      other.ready.catch(() => {});
      other.closed.catch(() => {});
      try {
        other.datagrams.readable.getReader({ mode: "byob" });
        streams = "bytes";
      } catch {
        streams = "default";
      }
      other.close();
      facts.streams = streams;
    }
    session.close(4100, "enough");
    return { wrong, facts, end: await session.closed };
  }, transport, sizes, older);
}

// What follows tells causes apart when one of them fails: an empty packet, the
// first session of a browser, or packets as such.
test("b1_g4_the_first_session_of_a_browser_without_an_empty_packet", async () => {
  const tab = await page();
  const { wrong, facts } = await echoed(tab, "webtransport", [1, 2, 100, 512, 1000, "datagram", "packet"]);
  console.log("first session", JSON.stringify(facts));
  assert.deepEqual(wrong, [], JSON.stringify(facts));
  await tab.close();
});

/** The browser's own WebTransport, without our client: what it does, step by step. */
async function bare(one, url, hash) {
  const tab = await one.open(blank);
  const found = await tab.run(async (url, hash) => {
    const why = (error) => ({
      error: String(error), source: error?.source, streamErrorCode: error?.streamErrorCode,
    });
    const options = {};
    if (hash) {
      const value = Uint8Array.from(hash.match(/../g), (pair) => parseInt(pair, 16));
      options.serverCertificateHashes = [{ algorithm: "sha-256", value }];
    }
    const began = performance.now();
    const steps = {};
    let transport;
    try {
      transport = new WebTransport(url, options);
    } catch (error) {
      return { made: why(error) };
    }
    transport.closed.then((end) => (steps.closed = end), (error) => (steps.closed = why(error)));
    const late = new Promise((resolve) => setTimeout(resolve, 10_000, "no answer"));
    steps.ready = await Promise.race([transport.ready.then(() => true, why), late]);
    steps.after = Math.round(performance.now() - began);
    steps.largest = transport.datagrams.maxDatagramSize;
    await new Promise((resolve) => setTimeout(resolve, 100));
    transport.close();
    return steps;
  }, url, hash);
  await tab.close();
  return found;
}

test("b6_the_browser_takes_our_handshake_and_a_certificate_by_its_hash", async () => {
  const ours = [`${direct.url}echo`, direct.certificateHash];
  const other = [`https://${process.env.BARE}/`, process.env.HASH];
  const found = await bare(browser, ...ours);
  console.log("handshake", browser.version, JSON.stringify(found));
  if (found.ready !== true) {
    // Is it our handshake, the hash, or WebTransport as such?
    console.log("another server, with a hash", JSON.stringify(await bare(browser, ...other)));
    const trusting = await Browser.start({ trusting: true });
    console.log("ours, trusted without a hash", JSON.stringify(await bare(trusting, ours[0])));
    console.log("another, trusted without a hash", JSON.stringify(await bare(trusting, other[0])));
    if (browserName === "firefox") {
      const telling = await Browser.start({ log: true });
      await bare(telling, ...ours);
      console.log(`what Firefox wrote down\n${telling.network()}`);
    }
  }
  assert.equal(found.ready, true, JSON.stringify(found));
});

for (const older of [false, true]) {
  const kind = older ? "a_stream_of_bytes" : "the_usual_stream";
  test(`b1_g4_empty_packets_silence_nobody_with_${kind}`, async () => {
    const tab = await page();
    for (const sizes of [[0, 1, 0, 0, 2, "datagram", "packet"], [1, 0, 2, 0]]) {
      const { wrong, facts } = await echoed(tab, "webtransport", sizes, older);
      console.log(kind, JSON.stringify(facts));
      assert.deepEqual(wrong, [], JSON.stringify(facts));
      if (older) assert.equal(facts.streams, "bytes");
    }
    await tab.close();
  });
}

test("b1_what_this_browser_does_with_a_bare_empty_datagram", async () => {
  // Not our code: a server that sends empty datagrams, and the browser itself.
  const tab = await browser.open(blank);
  const found = await tab.run(async (url, hash) => {
    const value = Uint8Array.from(hash.match(/../g), (pair) => parseInt(pair, 16));
    const found = {};
    for (const older of [false, true]) {
      const options = { serverCertificateHashes: [{ algorithm: "sha-256", value }] };
      if (older) options.datagramsReadableType = "bytes";
      const transport = new WebTransport(url, options);
      await transport.ready;
      const { datagrams } = transport;
      const writer = (datagrams.createWritable?.() ?? datagrams.writable).getWriter();
      const reader = datagrams.readable.getReader();
      let state = "open";
      reader.closed.then(() => (state = "closed"), (error) => (state = String(error)));
      const seen = [];
      (async () => {
        for (;;) {
          const { value, done } = await reader.read();
          if (done) return;
          seen.push(value.length);
        }
      })().catch((error) => seen.push(String(error)));
      const send = async (size) => {
        for (let n = 0; n < 10; n++) {
          await writer.write(new Uint8Array(size));
          await new Promise((resolve) => setTimeout(resolve, 20));
        }
      };
      await send(5);
      const before = seen.includes(5);
      await send(0);
      await send(6);
      found[older ? "bytes" : "usual"] = { before, empty: seen.includes(0), after: seen.includes(6), reader: state };
      transport.close();
    }
    return found;
  }, `https://${process.env.BARE}/`, process.env.HASH);
  // `after: false` is the fault that the protocol goes round. It is written
  // down here, not judged, because it belongs to the browser.
  console.log("bare empty datagrams", browser.version, JSON.stringify(found));
  assert.ok(found.usual.before, JSON.stringify(found));
  await tab.close();
});

test("b4_b1_no_message_waits_for_ever_when_a_websocket_ends", async () => {
  const deaf = await deafServer();
  for (const how of ["the page closes", "the connection dies"]) {
    const tab = await page();
    await tab.run(async (url) => {
      window.polls = 0;
      const wait = window.setTimeout;
      window.setTimeout = (work, time) => {
        polls++;
        return wait(work, time);
      };
      window.session = await connect(url, { transport: "websocket" });
      window.sent = [];
      // Until neither the browser nor the system takes more.
      for (let full = 0; full < 5; ) {
        const one = session.sendMessage(new Uint8Array(65_000));
        const end = one.then(() => "taken", (error) => error.message);
        const soonest = new Promise((resolve) => wait(resolve, 100, "waits"));
        if ((await Promise.race([end, soonest])) === "too many messages are waiting") full++;
        else sent.push(end);
        session.send(new Uint8Array(100));
      }
    }, deaf.url);
    const waits = await tab.run(() => soon(() => polls > 5).then(() => true));
    assert.ok(waits, how);
    if (how === "the page closes") await tab.run(() => session.close());
    deaf.cut();
    const result = await tab.run(async () => {
      const never = new Promise((resolve) => setTimeout(resolve, 5000, "some never settle"));
      const all = await Promise.race([Promise.all(sent), never]);
      if (all === "some never settle") return all;
      await session.closed;
      const later = await session.sendMessage(new Uint8Array(1)).catch((error) => error.message);
      await new Promise((resolve) => setTimeout(resolve, 100));
      const before = polls;
      await new Promise((resolve) => setTimeout(resolve, 500));
      // One is the timer of this test itself.
      return { ends: [...new Set(all)].sort(), later, polls: polls - before - 1 };
    });
    const ended = "the session has ended";
    assert.notEqual(result, "some never settle", how);
    assert.ok(result.ends.includes(ended), JSON.stringify(result));
    assert.ok(result.ends.every((one) => one === ended || one === "taken"), JSON.stringify(result));
    assert.deepEqual({ later: result.later, polls: result.polls }, { later: ended, polls: 0 }, how);
    await tab.close();
  }
});

for (const transport of BOTH) {
  test(`b1_connecting_can_be_given_up_${transport}`, async () => {
    const tab = await page();
    const silent = await silentServer();
    const result = await tab.run(async (transport, url) => {
      const reason = new Error("changed my mind");
      const why = (work) => work.then(() => "connected", (error) => (error === reason ? "the reason" : String(error)));
      const early = await why(to("zone", { transport, signal: AbortSignal.abort(reason) }));
      const going = new AbortController();
      const began = performance.now();
      setTimeout(() => going.abort(reason), 200);
      // Nobody answers there, on neither transport.
      const options = { transport, signal: going.signal, webSocketUrl: url.replace("http", "ws") };
      const late = await why(connect(url.replace("http", "https"), options));
      const quick = performance.now() - began < 2500;
      // Too late to matter.
      const after = new AbortController();
      const session = await to("zone", { transport, signal: after.signal });
      after.abort(reason);
      await new Promise((resolve) => setTimeout(resolve, 50));
      const open = session.send(new Uint8Array(1));
      session.close();
      return { early, late, quick, open };
    }, transport, silent);
    assert.deepEqual(result, { early: "the reason", late: "the reason", quick: true, open: true });
    await tab.close();
  });
}

for (const [half, reason] of [
  ["reader", "the browser stopped receiving packets"],
  ["writer", "the browser stopped sending packets"],
]) {
  test(`b1_a_session_whose_${half}_of_datagrams_ends_does_not_look_open`, async () => {
    const tab = await page(direct);
    const result = await tab.run(async (half) => {
      const Real = WebTransport;
      let stop;
      // The browser's transport, with streams that the test can break.
      window.WebTransport = function (url, options) {
        const real = new Real(url, options);
        const { datagrams } = real;
        const reading = new TransformStream({ start: (one) => half === "reader" && (stop = () => one.terminate()) });
        const writing = new TransformStream({ start: (one) => half === "writer" && (stop = () => one.error(new Error("broken"))) });
        const ignore = () => {};
        datagrams.readable.pipeTo(reading.writable).catch(ignore);
        writing.readable.pipeTo(datagrams.createWritable?.() ?? datagrams.writable).catch(ignore);
        const fake = {
          readable: reading.readable,
          writable: writing.writable,
          createWritable: () => writing.writable,
          get maxDatagramSize() { return datagrams.maxDatagramSize; },
        };
        return new Proxy(real, {
          get(_, name) {
            if (name === "datagrams") return fake;
            const value = real[name];
            return typeof value === "function" ? value.bind(real) : value;
          },
        });
      };
      const session = await to("echo", { transport: "webtransport" });
      window.WebTransport = Real;
      let heard = 0;
      session.onmessage = () => heard++;
      const sending = setInterval(() => session.send(bytes(3, 3)), 10);
      await soon(() => heard > 0);
      const began = performance.now();
      stop();
      const late = new Promise((resolve) => setTimeout(resolve, 10_000, "still open"));
      const end = await Promise.race([session.closed, late]);
      clearInterval(sending);
      return { end, quick: performance.now() - began < 9000, sent: session.send(bytes(1, 1)) };
    }, half);
    assert.deepEqual(result, { end: { code: null, reason, by: "lost" }, quick: true, sent: false });
    await tab.close();
  });
}

for (const transport of BOTH) {
  test(`b1_g4_e1_packets_go_through_an_unchanged_python_echo_${transport}`, async () => {
    const tab = await page();
    const sizes = [0, 1, 2, 100, 512, 1000, "datagram", "packet"];
    const { wrong, facts, end } = await echoed(tab, transport, sizes);
    console.log(transport, JSON.stringify(facts));
    assert.deepEqual(wrong, [], JSON.stringify(facts));
    assert.equal(facts.used, transport);
    assert.deepEqual(end, { code: 4100, reason: "enough", by: "page" });
    await tab.close();
  });

  test(`b4_l2_messages_keep_their_borders_and_order_${transport}`, async () => {
    const tab = await page(direct);
    const result = await tab.run(async (transport) => {
      const session = await to("echo", { transport });
      const sizes = Array.from({ length: 200 }, (_, n) => (n * 37) % 1500);
      sizes.push(0, 1, session.maxMessageSize);
      let wrong = 0, count = 0;
      const done = new Promise((resolve) => {
        session.onmessage = (data, reliable) => {
          if (!reliable || !same(data, bytes(sizes[count], count))) wrong++;
          if (++count === sizes.length) resolve();
        };
      });
      for (const [n, size] of sizes.entries()) await session.sendMessage(bytes(size, n));
      await done;
      const tooLarge = await session.sendMessage(new Uint8Array(session.maxMessageSize + 1)).catch(
        (error) => error.name,
      );
      session.close();
      return { wrong, count, tooLarge };
    }, transport);
    assert.deepEqual(result, { wrong: 0, count: 203, tooLarge: "RangeError" });
    await tab.close();
  });

  test(`b3_a_flood_from_the_page_is_dropped_and_counted_${transport}`, async () => {
    const tab = await page();
    const result = await tab.run(async (transport) => {
      const session = await to("echo", { transport });
      // All in one turn: the transport cannot take any of them yet.
      for (let n = 0; n < 1000; n++) session.send(new Uint8Array(100));
      const { tooMany } = session.dropped;
      const refused = session.send(new Uint8Array(session.maxPacketSize + 1));
      const { tooLarge } = session.dropped;
      session.close();
      return { tooMany, refused, tooLarge, after: session.send(new Uint8Array(1)) };
    }, transport);
    assert.ok(result.tooMany >= 960 && result.tooMany < 1000, `${result.tooMany}`);
    assert.equal(result.refused, false);
    assert.equal(result.tooLarge, 1);
    assert.equal(result.after, false);
    await tab.close();
  });

  test(`b5_the_round_trip_is_reported_${transport}`, async () => {
    const tab = await page();
    const measured = await tab.run(async (transport) => {
      const session = await to("echo", { transport });
      await soon(() => session.roundTrip !== null);
      const { roundTrip } = session;
      session.close();
      return roundTrip;
    }, transport);
    assert.ok(measured > 0 && measured < 1000, `${measured}`);
    await tab.close();
  });

  test(`b1_g2_a_refusal_has_a_reason_${transport}`, async () => {
    const tab = await page();
    // One after the other, more often than there are places for refusals.
    const errors = await tab.run(async (transport) => {
      const errors = [];
      for (let n = 0; n < 20; n++) {
        await to("nowhere", { transport }).catch(({ name, code, attempts }) => errors.push({ name, code, attempts }));
      }
      return errors;
    }, transport);
    assert.equal(errors.length, 20);
    for (const error of errors) {
      const attempts = [{ transport, reason: "there is no server of that name" }];
      assert.deepEqual(error, { name: "ConnectError", code: 4008, attempts });
    }
    await tab.close();
  });

  test(`e1_the_python_arena_is_played_${transport}`, async () => {
    const arena = await python("arena.py", "0");
    const own = await startDev("--server", arena.found[1]);
    const tab = await browser.open(`${own.page}?server=zone&transport=${transport}`);
    // The page plays it: the ship moves right while the key is held.
    await tab.until(() => document.getElementById("delay").textContent.endsWith("ms"));
    const [name, moved] = await tab.run(async (facts, transport) => {
      const { connect } = await import("/browser-transport.js");
      const session = await connect(`${facts.url}zone`, {
        transport,
        webSocketUrl: `${facts.webSocketUrl}zone`,
        certificateHash: facts.certificateHash,
      });
      const keys = setInterval(() => session.send(new Uint8Array([1, 2])), 20);
      let first = null;
      for await (const { data } of session) {
        if (data[0] !== 3) continue;
        const view = new DataView(data.buffer, data.byteOffset);
        for (let n = 0, at = 11; n < data[10]; n++, at += 8) {
          if (data[at] !== data[5]) continue;
          first ??= view.getUint16(at + 1);
          const moved = view.getUint16(at + 1) - first;
          // At the right wall there is nowhere to go.
          if (moved > 50 || view.getUint16(at + 1) >= 1550) {
            clearInterval(keys);
            session.close();
            return [session.transport, true];
          }
        }
      }
      return [session.transport, false];
    }, own.dev, transport);
    assert.equal(name, transport);
    assert.ok(moved);
    await tab.close();
    await own.stop();
    await arena.stop();
  });
}

for (const transport of BOTH) {
  test(`b1_an_error_in_the_page_does_not_stop_the_session_${transport}`, async () => {
    const tab = await page(direct);
    const result = await tab.run(async (transport) => {
      const errors = [];
      window.onerror = (message) => {
        errors.push(message);
        return true;
      };
      const session = await to("echo", { transport });
      const seen = { packets: 0, messages: 0 };
      session.onmessage = (data, reliable) => {
        seen[reliable ? "messages" : "packets"]++;
        throw new Error("a mistake in the page");
      };
      for (let n = 0; n < 5; n++) await session.sendMessage(bytes(5, n));
      const sending = setInterval(() => session.send(bytes(5, 5)), 10);
      await soon(() => seen.messages === 5 && seen.packets >= 5);
      clearInterval(sending);
      // What waits for a handler is delivered in the same way.
      session.onmessage = null;
      for (let n = 0; n < 3; n++) await session.sendMessage(bytes(6, n));
      await new Promise((resolve) => setTimeout(resolve, 300));
      let late = 0;
      session.onmessage = () => {
        late++;
        throw new Error("a mistake in the page");
      };
      await soon(() => late >= 3);
      session.close();
      return { errors: errors.length >= 13, text: errors[0] };
    }, transport);
    assert.ok(result.errors);
    assert.match(result.text, /a mistake in the page/);
    await tab.close();
  });

  test(`b1_what_arrives_has_a_buffer_of_its_own_${transport}`, async () => {
    const tab = await page(direct);
    const shapes = await tab.run(async (transport) => {
      const session = await to("echo", { transport });
      const shapes = {};
      session.onmessage = (data, reliable) => {
        shapes[reliable] = [data.byteOffset, data.length, data.buffer.byteLength];
      };
      const sending = setInterval(() => session.send(bytes(3, 1)), 10);
      await session.sendMessage(bytes(4, 1));
      await soon(() => shapes.true && shapes.false);
      clearInterval(sending);
      session.close();
      return shapes;
    }, transport);
    assert.deepEqual(shapes, { true: [0, 4, 4], false: [0, 3, 3] });
    await tab.close();
  });

  test(`b1_all_readers_end_and_nothing_comes_after_close_${transport}`, async () => {
    const tab = await page(direct);
    const result = await tab.run(async (transport) => {
      const read = await to("echo", { transport });
      let ended = 0;
      const readers = [1, 2, 3].map(async () => {
        for await (const _ of read);
        ended++;
      });
      await new Promise((resolve) => setTimeout(resolve, 50));
      read.close();
      await Promise.race([Promise.all(readers), new Promise((resolve) => setTimeout(resolve, 5000))]);

      const session = await to("echo", { transport });
      let after = 0, closed = false;
      session.onmessage = () => {
        if (closed) after++;
        closed = true;
        session.close();
      };
      for (let n = 0; n < 20; n++) session.sendMessage(bytes(5, n)).catch(() => {});
      await session.closed;
      await new Promise((resolve) => setTimeout(resolve, 500));
      return { ended, after };
    }, transport);
    assert.deepEqual(result, { ended: 3, after: 0 });
    await tab.close();
  });

  test(`b4_g4_the_last_messages_and_the_code_of_a_page_arrive_${transport}`, async () => {
    const echo = await python("echo.py", "0");
    const own = await startDev("--server", echo.found[1]);
    const tab = await page(own.dev);
    await tab.run(async (transport) => {
      for (let n = 0; n < 10; n++) {
        const session = await to("zone", { transport });
        for (let n = 0; n < 10; n++) session.sendMessage(bytes(20_000, n)).catch(() => {});
        session.close(4100 + n, "enough");
      }
    }, transport);
    const numbers = () => fetch(`${own.page}metrics`).then((answer) => answer.text());
    const done = /ended_total\{code="other"\} 10\n/;
    const end = Date.now() + 45_000;
    while (!done.test(await numbers())) {
      assert.ok(Date.now() < end, await numbers());
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
    assert.match(await numbers(), /packets_total\{direction="to_server"\} 100\n/);
    assert.doesNotMatch(await numbers(), /code="lost"/);
    await tab.close();
    await own.stop();
    await echo.stop();
  });

  test(`b1_g8_a_page_that_only_watches_stays_unless_it_does_not_want_to_${transport}`, async () => {
    const echo = await python("echo.py", "0");
    const gateway = await startGateway(`
      listen = "127.0.0.1:0"
      origins = ["${new URL(blank).origin}"]
      servers = { zone = "${echo.found[1]}" }
      limits = { idle_seconds = 3 }`);
    const watching = await Browser.start({ trusting: true });
    const tab = await watching.open(blank);
    const result = await tab.run(async (url, transport, certificateHash) => {
      const { connect } = await import("/browser-transport.js");
      const open = (options) => connect(url, { transport, certificateHash, ...options });
      const [stays, leaves] = await Promise.all([open(), open({ keepAlive: false })]);
      const { code, by } = await leaves.closed;
      const after = new Promise((resolve) => setTimeout(resolve, 5000, "open"));
      const state = await Promise.race([stays.closed, after]);
      stays.close();
      return { code, by, state };
    }, `https://${gateway.found[1]}/bt1/zone`, transport, process.env.HASH);
    assert.deepEqual(result, { code: 4002, by: "server", state: "open" });
    await tab.close();
  });
}

for (const transport of BOTH) {
  test(`b1_g4_a_page_that_is_closed_ends_its_session_${transport}`, async () => {
    const echo = await python("echo.py", "0");
    const own = await startDev("--server", echo.found[1]);
    const tab = await page(own.dev);
    await tab.run(async (transport) => {
      window.session = await to("zone", { transport });
      window.sending = setInterval(() => session.send(bytes(4, 4)), 20);
      await next(session);
    }, transport);
    const open = () => fetch(`${own.page}metrics`)
      .then((answer) => answer.text())
      .then((all) => Number(all.match(new RegExp(`sessions\\{transport="${transport}"\\} (\\d+)`))[1]));
    assert.equal(await open(), 1);
    await tab.close();
    const began = Date.now();
    // A goodbye that is lost costs 30 seconds of silence.
    while ((await open()) !== 0) {
      assert.ok(Date.now() - began < 45_000, own.output());
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
    console.log(`${transport} ended ${Date.now() - began} ms after its page`);
    await own.stop();
    await echo.stop();
  });
}

// A minute in the browser that only CI has, less where the suite is run often.
const PLAY_SECONDS = Number(process.env.PLAY_SECONDS ?? (browserName === "firefox" ? 60 : 10));

test("e1_b4_a_long_session_loses_next_to_nothing", async () => {
  const tab = await page();
  const all = await tab.run(async (seconds, direct) => {
    const play = async (server, transport) => {
      const facts = server === "library" ? { url: direct.url, webSocketUrl: `${direct.webSocketUrl}echo`,
        certificateHash: direct.certificateHash } : {};
      const session = await to(server === "library" ? "echo" : "zone", { transport, ...facts });
      let end = null;
      session.closed.then((one) => (end = one));
      const packets = new Set(), messages = new Set();
      let gap = 0, last = performance.now(), wrong = 0;
      session.onmessage = (data) => {
        const view = new DataView(data.buffer, data.byteOffset);
        const n = view.getUint32(1);
        if (!same(data.subarray(5), bytes(95, n))) wrong++;
        (data[0] === 1 ? packets : messages).add(n);
        gap = Math.max(gap, performance.now() - last);
        last = performance.now();
      };
      const make = (kind, n) => {
        const data = new Uint8Array(100);
        data[0] = kind;
        new DataView(data.buffer).setUint32(1, n);
        data.set(bytes(95, n), 5);
        return data;
      };
      const began = performance.now();
      let sent = 0, told = 0;
      while (performance.now() - began < seconds * 1000 && !end) {
        session.send(make(1, sent++));
        if (sent % 50 === 0) await session.sendMessage(make(2, told++));
        await new Promise((resolve) => setTimeout(resolve, 20));
      }
      // What is still on its way.
      await new Promise((resolve) => setTimeout(resolve, 1000));
      const counted = {
        server, transport: session.transport, sent, lost: sent - packets.size, told,
        messagesLost: told - messages.size, wrong, end, gap: Math.round(gap),
        roundTrip: session.roundTrip, dropped: session.dropped,
      };
      session.close();
      return counted;
    };
    return Promise.all(["gateway", "library"].flatMap((server) =>
      ["webtransport", "websocket"].map((transport) => play(server, transport))));
  }, PLAY_SECONDS, direct);
  for (const one of all) console.log(`${PLAY_SECONDS} seconds`, JSON.stringify(one));
  for (const one of all) {
    const facts = JSON.stringify(one);
    assert.equal(one.end, null, facts);
    assert.equal(one.wrong, 0, facts);
    assert.ok(one.sent > PLAY_SECONDS * 10, facts);
    // On one computer. Behind the gateway UDP carries the messages too.
    assert.ok(one.lost <= one.sent * 0.02, facts);
    assert.ok(one.server === "library" ? one.messagesLost === 0 : one.messagesLost <= 1, facts);
  }
  await tab.close();
});

test("e2_a_bad_network_loses_packets_and_no_messages", async () => {
  const at = new URL(direct.url).host;
  const bad = await badNetwork(at, { loss: 0.05, delay: 20, jitter: 15, repeat: 0.05 }, 20261230);
  const tab = await page(direct);
  const result = await tab.run(async (url) => {
    const session = await to("echo", { transport: "webtransport", url, webTransportTimeout: 15_000 });
    const seen = new Set();
    let wrong = 0, order = 0, late = 0;
    const answered = new Promise((resolve) => {
      session.onmessage = (data) => {
        const n = new DataView(data.buffer, data.byteOffset).getUint32(1);
        if (!same(data.subarray(5), bytes(data.length - 5, n))) wrong++;
        if (data[0] === 1) seen.add(n);
        else if (n === order) order++;
        else late++;
        if (order === 200) resolve();
      };
    });
    const make = (kind, n) => {
      const data = new Uint8Array(5 + (n % 400));
      data[0] = kind;
      new DataView(data.buffer).setUint32(1, n);
      data.set(bytes(n % 400, n), 5);
      return data;
    };
    for (let n = 0; n < 600; n++) {
      session.send(make(1, n));
      if (n % 3 === 0) await session.sendMessage(make(2, n / 3));
      // Far above a game's pace, congestion control would hold packets back.
      await new Promise((resolve) => setTimeout(resolve, 10));
    }
    await answered;
    await soon(() => session.roundTrip !== null);
    const facts = { packets: seen.size, wrong, order, roundTrip: session.roundTrip };
    session.close();
    return facts;
  }, `https://${bad.address}/bt1/`);
  console.log("bad network", bad.counts, result);
  assert.equal(result.wrong, 0, "a packet was cut or mixed");
  assert.equal(result.order, 200, "the messages came in order");
  assert.ok(result.packets < 600, "packets were lost");
  assert.ok(result.packets > 200, "many packets arrived");
  assert.ok(result.roundTrip >= 40, "the delay of the network is in the round trip");
  assert.ok(bad.counts.lost > 0 && bad.counts.repeated > 0);
  await tab.close();
});

test("b2_g6_websocket_takes_over_when_udp_is_blocked", async () => {
  const at = new URL(dev.dev.url).host;
  const blocked = await badNetwork(at, { loss: 1 });
  const tab = await page();
  const result = await tab.run(async (url) => {
    const begin = performance.now();
    const session = await to("echo", { url, webTransportTimeout: 700 });
    const took = performance.now() - begin;
    session.send(bytes(10, 1));
    const { data } = await next(session);
    session.close();
    const forced = await to("echo", { url, transport: "webtransport", webTransportTimeout: 300 }).catch(
      ({ code, attempts }) => ({ code, tried: attempts.map((one) => one.transport) }),
    );
    return { transport: session.transport, attempts: session.attempts, took, same: same(data, bytes(10, 1)), forced };
  }, `https://${blocked.address}/bt1/`);
  assert.equal(result.transport, "websocket");
  assert.deepEqual(result.attempts, [
    { transport: "webtransport", reason: "no answer within 700 ms" },
  ]);
  assert.ok(result.took >= 690 && result.took < 6000, `${result.took}`);
  assert.ok(result.same);
  assert.deepEqual(result.forced, { code: null, tried: ["webtransport"] });
  await tab.close();
});

test("b2_webtransport_comes_first", async () => {
  const tab = await page();
  const used = await tab.run(async () => {
    const session = await to("echo");
    session.close();
    return session.transport;
  });
  assert.equal(used, "webtransport");
  await tab.close();
});

test("b2_a_wrong_certificate_gives_another_reason_than_silence", async () => {
  const tab = await page();
  const attempts = await tab.run(async () => {
    const session = await to("echo", { certificateHash: "00".repeat(32) });
    session.close();
    return session.attempts;
  });
  assert.equal(attempts.length, 1);
  assert.doesNotMatch(attempts[0].reason, /no answer/);
  await tab.close();
});

test("b1_a_page_that_opens_and_closes_quickly_does_not_confuse_itself", async () => {
  const tab = await page();
  const result = await tab.run(async () => {
    const ends = [];
    for (let n = 0; n < 20; n++) {
      const transport = n % 2 ? "webtransport" : "websocket";
      const session = await to("echo", { transport });
      // Before, during and after the first packets.
      await new Promise((resolve) => setTimeout(resolve, (n * 7) % 23));
      session.close(4100 + n);
      ends.push((await session.closed).code);
    }
    const last = await to("echo");
    last.send(bytes(9, 9));
    const { data } = await next(last);
    last.close();
    return { ends, works: same(data, bytes(9, 9)) };
  });
  assert.deepEqual(result.ends, Array.from({ length: 20 }, (_, n) => 4100 + n));
  assert.ok(result.works);
  const numbers = () => fetch(`${dev.page}metrics`).then((answer) => answer.text());
  // Longer than the 30 seconds of silence after which the gateway gives up a
  // browser whose goodbye was lost.
  const end = Date.now() + 45_000;
  while (!/sessions\{transport="webtransport"\} 0\n.*sessions\{transport="websocket"\} 0\n/s.test(await numbers())) {
    assert.ok(Date.now() < end, await numbers());
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  await tab.close();
});

test("b6_the_client_works_in_a_worker", async () => {
  const tab = await page();
  const used = await tab.run(async (facts, client) => {
    const code = `
      import { connect } from "${client}";
      onmessage = async ({ data }) => {
        const used = [];
        for (const transport of ["webtransport", "websocket"]) {
          const session = await connect(data.url + "echo", {
            transport,
            webSocketUrl: data.webSocketUrl + "echo",
            certificateHash: data.certificateHash,
          });
          session.send(new Uint8Array([1]));
          for await (const { data } of session) if (data[0] === 1) break;
          used.push(session.transport);
          session.close();
        }
        postMessage(used);
      };`;
    const url = URL.createObjectURL(new Blob([code], { type: "text/javascript" }));
    const worker = new Worker(url, { type: "module" });
    return new Promise((resolve, reject) => {
      worker.onmessage = ({ data }) => resolve(data);
      worker.onerror = (event) => reject(new Error(event.message));
      worker.postMessage(facts);
    });
  }, dev.dev, `${blank}browser-transport.js`);
  assert.deepEqual(used, BOTH);
  await tab.close();
});

test("g11_b1_the_page_learns_that_the_game_server_is_gone", async () => {
  const echo = await python("echo.py", "0");
  const gateway = await startGateway(`
    listen = "127.0.0.1:0"
    origins = ["${new URL(blank).origin}"]
    servers = { zone = "${echo.found[1]}" }
    limits = { server_gone_seconds = 1 }`);
  const tab = await page();
  const url = `https://${gateway.found[1]}/bt1/`;
  await tab.run(async (url, certificateHash) => {
    window.session = await to("zone", { transport: "webtransport", url, certificateHash });
    window.sending = setInterval(() => session.send(bytes(4, 4)), 20);
    await next(session);
  }, url, process.env.HASH);
  await echo.stop();
  const end = await tab.run(async () => {
    const end = await session.closed;
    clearInterval(sending);
    return end;
  });
  assert.deepEqual(end, { code: 4003, reason: "the game server does not answer", by: "server" });
  await tab.close();
});

test("g7_a_foreign_page_cannot_connect", async () => {
  const gateway = await startGateway(`
    listen = "127.0.0.1:0"
    origins = ["https://play.example.com"]
    servers = { zone = "127.0.0.1:9" }`);
  const tab = await page();
  const error = await tab.run(async (url, certificateHash) => {
    const { code, attempts } = await to("zone", { transport: "webtransport", url, certificateHash }).catch((e) => e);
    return { code, tried: attempts.length };
  }, `https://${gateway.found[1]}/bt1/`, process.env.HASH);
  assert.deepEqual(error, { code: null, tried: 1 });
  await tab.close();
});

test("g6_g10_websocket_with_tls_on_the_same_port", async () => {
  // Browsers accept certificate hashes for WebTransport only. This browser, with
  // a profile of its own, is told to accept the test's certificate.
  const trusting = await Browser.start({ trusting: true });
  const echo = await python("echo.py", "0");
  const gateway = await startGateway(`
    listen = "127.0.0.1:0"
    origins = ["${new URL(blank).origin}"]
    servers = { zone = "${echo.found[1]}" }`);
  const tab = await trusting.open(blank);
  const result = await tab.run(async (url) => {
    const { connect } = await import("/browser-transport.js");
    const session = await connect(url, { transport: "websocket" });
    session.send(new Uint8Array([1, 2, 3]));
    for await (const { data } of session) {
      session.close();
      return [session.transport, ...data];
    }
  }, `https://${gateway.found[1]}/bt1/zone`);
  assert.deepEqual(result, ["websocket", 1, 2, 3]);
});

test("e5_the_page_shows_delay_and_loss", async () => {
  const tab = await browser.open(dev.page);
  await tab.until(() => document.getElementById("delay").textContent.endsWith("ms"));
  await tab.until(() => document.getElementById("loss").textContent.endsWith("%"));
  const shown = await tab.run(() => ({
    transport: document.getElementById("transport").textContent,
    notice: document.getElementById("notice").hidden,
  }));
  assert.deepEqual(shown, { transport: "WebTransport", notice: true });
  if (process.env.SCREENSHOT) {
    await tab.run(() => {
      dispatchEvent(new KeyboardEvent("keydown", { code: "ArrowRight" }));
      return new Promise((resolve) => setTimeout(resolve, 6000));
    });
    await tab.screenshot(process.env.SCREENSHOT);
  }
  await tab.close();
});
