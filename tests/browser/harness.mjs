// Drives a real browser without packages: Node speaks the DevTools protocol
// with Chrome and Edge, and WebDriver with Firefox. Everything binds 127.0.0.1, the browser gets a
// temporary profile, and only what was started here is stopped.
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import dgram from "node:dgram";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import { createServer as createTcpServer } from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const cleanups = [];
const programs = [];
const tabs = new Set();

/** Undoes everything, the newest first. */
export async function cleanUp() {
  while (cleanups.length > 0) await cleanups.pop()();
}

export function onCleanUp(work) {
  cleanups.push(work);
}

export function folder(name) {
  const made = mkdtempSync(path.join(os.tmpdir(), `browser-transport-${name}-`));
  onCleanUp(() => rmSync(made, { recursive: true, force: true, maxRetries: 20, retryDelay: 100 }));
  return made;
}

/** What the programs say from now on, for the test that fails. */
export function listen() {
  const before = programs.map((one) => one.output().length);
  return (lines = 40) =>
    programs
      .map(({ name, output }, n) => [name, output().slice(before[n] ?? 0).trim().split("\n").slice(-lines)])
      .filter(([, said]) => said[0] !== "")
      .map(([name, said]) => `--- ${name}\n${said.join("\n")}`)
      .join("\n");
}

/** Closes what a failed test left open, so that the next one starts afresh. */
export async function closeTabs() {
  await Promise.all([...tabs].map((tab) => tab.close().catch(() => {})));
}

/** Starts a program and waits for a line of its output that matches. */
export async function start(command, args, ready, options = {}) {
  const child = spawn(command, args, { cwd: root, stdio: ["ignore", "pipe", "pipe"], ...options });
  const gone = new Promise((resolve) => child.once("close", resolve));
  const stop = async () => {
    child.kill();
    await gone;
  };
  onCleanUp(stop);
  let output = "";
  programs.push({ name: `${path.basename(command)} ${child.pid}`, output: () => output });
  const found = await new Promise((resolve, reject) => {
    const look = (chunk) => {
      output += chunk;
      const match = output.match(ready);
      if (match) resolve(match);
    };
    child.stdout.on("data", look);
    child.stderr.on("data", look);
    child.once("error", reject);
    child.once("close", () => reject(new Error(`${command} ended:\n${output}`)));
    setTimeout(() => reject(new Error(`${command} is not ready:\n${output}`)), 30_000).unref();
  });
  return { found, stop, output: () => output };
}

export function python(file, ...args) {
  const command = process.env.PYTHON ?? (process.platform === "win32" ? "python" : "python3");
  const script = path.join(root, "examples/python", file);
  return start(command, ["-u", script, ...args], /on (127\.0\.0\.1:\d+)/);
}

const gateway = process.env.GATEWAY;
if (!gateway || !existsSync(gateway)) {
  throw new Error("run this through: cargo test --test browser -- --ignored b6_chrome");
}

/** Starts the gateway with `--dev` and reads what a page needs to know. */
export async function startDev(...args) {
  const running = await start(gateway, ["--dev", "--port", "0", ...args], /open +(http:\S+)/);
  const page = running.found[1];
  const dev = await (await fetch(`${page}dev.json`)).json();
  return { ...running, page, dev };
}

/** Starts `examples/echo.rs`, a server that browsers reach without a gateway. */
export async function startEcho() {
  const { found } = await start(process.env.ECHO, [], /echo on (\S+) with certificate (\w+)/);
  const [, at, certificateHash] = found;
  return { url: `https://${at}/bt1/`, webSocketUrl: `ws://${at}/bt1/`, certificateHash };
}

/** Starts the gateway with a settings file and the certificate of the test. */
export async function startGateway(settings) {
  const file = path.join(folder("settings"), "gateway.toml");
  const [chain, key] = [process.env.CHAIN, process.env.KEY].map((one) => JSON.stringify(one));
  writeFileSync(file, `${settings}\n[certificate]\nchain = ${chain}\nkey = ${key}\n`);
  return start(gateway, ["--config", file], /listening on (127\.0\.0\.1:\d+)/);
}

const PLACES = {
  chrome: {
    win32: ["Google/Chrome/Application/chrome.exe"],
    linux: ["/usr/bin/google-chrome", "/usr/bin/chromium", "/usr/bin/chromium-browser"],
    darwin: ["/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"],
  },
  edge: {
    win32: ["Microsoft/Edge/Application/msedge.exe"],
    linux: ["/usr/bin/microsoft-edge"],
    darwin: ["/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"],
  },
};

export const browserName = process.env.BROWSER ?? "chrome";

function browserPath() {
  const folders = [process.env.ProgramFiles, process.env["ProgramFiles(x86)"], process.env.LOCALAPPDATA];
  const places = (PLACES[browserName]?.[process.platform] ?? []).flatMap((place) =>
    path.isAbsolute(place) ? [place] : folders.filter(Boolean).map((one) => path.join(one, place)),
  );
  const found = places.find((place) => existsSync(place));
  if (!found) throw new Error(`${browserName} is not installed`);
  return found;
}

/** Chrome or Edge, headless. A trusting one takes every certificate. */
class Chromium {
  #socket;
  #next = 1;
  #open = new Map();

  static async start({ trusting = false } = {}) {
    const profile = folder("profile");
    const running = await start(
      browserPath(),
      [
        "--headless=new",
        "--remote-debugging-port=0",
        `--user-data-dir=${profile}`,
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-background-networking",
        "--disable-component-update",
        "--disable-sync",
        "--window-size=1200,900",
        // The runners of GitHub do not allow Chrome's own sandbox.
        ...(process.env.CI && process.platform === "linux" ? ["--no-sandbox"] : []),
        ...(trusting ? ["--ignore-certificate-errors"] : []),
        "about:blank",
      ],
      /DevTools listening on (ws:\S+)/,
    );
    const browser = new Chromium();
    browser.#socket = new WebSocket(running.found[1]);
    await new Promise((resolve, reject) => {
      browser.#socket.onopen = resolve;
      browser.#socket.onerror = reject;
    });
    browser.#socket.onmessage = ({ data }) => {
      const message = JSON.parse(data);
      const waiting = browser.#open.get(message.id);
      if (!waiting) return;
      browser.#open.delete(message.id);
      if (message.error) waiting.reject(new Error(message.error.message));
      else waiting.resolve(message.result);
    };
    // Asks it to leave by itself, so that its helper processes leave too.
    onCleanUp(() => browser.call("Browser.close").catch(() => {}));
    browser.version = (await browser.call("Browser.getVersion")).product;
    return browser;
  }

  call(method, params = {}, sessionId = undefined) {
    const id = this.#next++;
    return new Promise((resolve, reject) => {
      this.#open.set(id, { resolve, reject });
      this.#socket.send(JSON.stringify({ id, method, params, sessionId }));
    });
  }

  /** Opens a page and waits until it is loaded. */
  async open(url) {
    const { targetId } = await this.call("Target.createTarget", { url });
    const { sessionId } = await this.call("Target.attachToTarget", { targetId, flatten: true });
    const tab = new ChromiumTab(this, sessionId, targetId);
    await tab.until(() => document.readyState === "complete" && location.href !== "about:blank");
    return tab;
  }
}

class Tab {
  constructor() {
    tabs.add(this);
  }

  /** Asks the page again and again until the answer is true. */
  async until(work, ...args) {
    const end = Date.now() + 20_000;
    let last;
    for (;;) {
      const value = await this.run(work, ...args).catch((error) => void (last = error));
      if (value) return value;
      if (Date.now() > end) throw new Error(`never became true: ${work}`, { cause: last });
      await new Promise((resolve) => setTimeout(resolve, 20));
    }
  }

  close() {
    tabs.delete(this);
    return this.leave();
  }
}

class ChromiumTab extends Tab {
  constructor(browser, sessionId, targetId) {
    super();
    Object.assign(this, { browser, sessionId, targetId });
  }

  /** Runs a function in the page and returns what it returns. */
  async run(work, ...args) {
    const expression = `(${work})(...${JSON.stringify(args)})`;
    const { result, exceptionDetails } = await this.browser.call(
      "Runtime.evaluate",
      { expression, awaitPromise: true, returnByValue: true, userGesture: true },
      this.sessionId,
    );
    if (exceptionDetails) {
      throw new Error(exceptionDetails.exception?.description ?? exceptionDetails.text);
    }
    return result.value;
  }

  async screenshot(file) {
    const { data } = await this.browser.call(
      "Page.captureScreenshot",
      { format: "png" },
      this.sessionId,
    );
    writeFileSync(file, Buffer.from(data, "base64"));
  }

  leave() {
    return this.browser.call("Target.closeTarget", { targetId: this.targetId });
  }
}

// Timers of a page that is not in front run as fast as in the one that is, and
// what a page writes to its console is heard here.
const FIREFOX_SETTINGS = {
  "dom.min_background_timeout_value": 4,
  "dom.timeout.enable_budget_timer_throttling": false,
  "devtools.console.stdout.content": true,
};

/** Firefox, headless, through geckodriver, which gives it a profile of its own. */
class Firefox {
  #address;
  /** The window that Firefox begins with. It stays open to the end. */
  #first;
  #last = Promise.resolve();

  /** With `log`, Firefox writes down what its network does. */
  static async start({ trusting = false, log = false } = {}) {
    const browser = new Firefox();
    const env = { ...process.env };
    if (log) {
      browser.logs = folder("log");
      env.MOZ_LOG = "timestamp,sync,nsHttp:5,WebTransport:5,nsWebTransport:5,neqo_http3::*:4,neqo_transport::*:4";
      env.MOZ_LOG_FILE = path.join(browser.logs, "firefox");
    }
    const driver = process.env.GECKODRIVER ?? "geckodriver";
    const { found, output } = await start(driver, ["--port", "0"], /[Ll]istening on (127\.0\.0\.1:\d+)/, { env });
    browser.#address = `http://${found[1]}/session`;
    const { sessionId, capabilities } = await browser.#ask("POST", "", {
      capabilities: {
        alwaysMatch: {
          acceptInsecureCerts: trusting,
          "moz:firefoxOptions": { args: ["-headless"], prefs: FIREFOX_SETTINGS },
        },
      },
    }).catch((error) => {
      throw new Error(`Firefox did not start: ${error.message}\n${output()}`);
    });
    browser.#address += `/${sessionId}`;
    browser.#first = await browser.#ask("GET", "/window");
    // Firefox leaves with its session, before geckodriver is stopped.
    onCleanUp(() => browser.#ask("DELETE", "").catch(() => {}));
    browser.version = `Firefox ${capabilities.browserVersion}, build ${capabilities["moz:buildID"]}, ` +
      `geckodriver ${capabilities["moz:geckodriverVersion"]}`;
    return browser;
  }

  async #ask(method, command, facts = {}) {
    const answer = await fetch(this.#address + command, {
      method,
      headers: { "Content-Type": "application/json" },
      body: method === "POST" ? JSON.stringify(facts) : undefined,
    });
    const { value } = await answer.json();
    if (!answer.ok) throw new Error(`${method} ${command}: ${value.error}: ${value.message}`);
    return value;
  }

  /**
   * WebDriver has one window at a time to which commands go. So whoever has
   * something to say to a window has the browser alone until it is said. The
   * last one may be closed by then, and a closed one cannot even open another.
   */
  turn(handle, work) {
    const ask = (method, command, facts) => this.#ask(method, command, facts);
    const mine = this.#last.then(async () => {
      await ask("POST", "/window", { handle: handle ?? this.#first });
      return work(ask);
    });
    this.#last = mine.catch(() => {});
    return mine;
  }

  /** Opens a page and waits until it is loaded. */
  async open(url) {
    const { handle } = await this.turn(null, (ask) => ask("POST", "/window/new", { type: "window" }));
    const tab = new FirefoxTab(this, handle);
    await this.turn(handle, (ask) => ask("POST", "/url", { url }));
    return tab;
  }

  /** What Firefox wrote down about connections: what went wrong, then the end. */
  network() {
    const lines = readdirSync(this.logs)
      .flatMap((file) => readFileSync(path.join(this.logs, file), "utf8").split("\n"))
      .filter((line) => /http3|webtransport|neqo|quic/i.test(line))
      .map((line) => line.slice(0, 300));
    const wrong = lines.filter((line) => /error|fail|clos|reset|reject|cert|invalid/i.test(line));
    return [`--- ${lines.length} lines`, ...wrong.slice(0, 80), "--- the last", ...lines.slice(-80)].join("\n");
  }
}

class FirefoxTab extends Tab {
  #count = 0;

  constructor(browser, handle) {
    super();
    Object.assign(this, { browser, handle });
  }

  #script(script, ...args) {
    return this.browser.turn(this.handle, (ask) => ask("POST", "/execute/sync", { script, args }));
  }

  /**
   * Runs a function in the page and returns what it returns. It runs as a script
   * of the page itself, not in the space that WebDriver has for its own, and
   * the answer is fetched, so that long work keeps nobody else waiting.
   */
  async run(work, ...args) {
    const id = `answer${this.#count++}`;
    const source = `{
      const tell = (answer) => (window.${id} = JSON.stringify(answer));
      (async () => (${work})(...${JSON.stringify(args)}))().then(
        (value) => tell({ value }),
        (error) => tell({
          error: String(error), code: error?.code, attempts: error?.attempts, stack: error?.stack,
        }),
      );
    }`;
    await this.#script(
      `const script = document.createElement("script");
      script.textContent = arguments[0];
      document.documentElement.append(script);
      script.remove();`,
      source,
    );
    const end = Date.now() + 85_000;
    for (;;) {
      const told = await this.#script(`return window[arguments[0]] ?? null;`, id);
      if (told !== null) {
        const { value, error, ...more } = JSON.parse(told);
        if (error !== undefined) throw new Error(`in the page: ${error} ${JSON.stringify(more, null, 1)}`);
        return value;
      }
      if (Date.now() > end) throw new Error(`the page never answered: ${work}`);
      await new Promise((resolve) => setTimeout(resolve, 20));
    }
  }

  async screenshot(file) {
    const data = await this.browser.turn(this.handle, (ask) => ask("GET", "/screenshot"));
    writeFileSync(file, Buffer.from(data, "base64"));
  }

  leave() {
    return this.browser.turn(this.handle, (ask) => ask("DELETE", "/window"));
  }
}

export const Browser = browserName === "firefox" ? Firefox : Chromium;

/** A web page that does nothing but offer the client library. */
export async function blankPage() {
  const client = readFileSync(path.join(root, "client/browser-transport.js"));
  const server = http.createServer((request, response) => {
    if (request.url === "/browser-transport.js") {
      response.setHeader("Content-Type", "text/javascript");
      return response.end(client);
    }
    response.setHeader("Content-Type", "text/html");
    response.end("<!doctype html><title>blank</title>");
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  onCleanUp(() => {
    server.closeAllConnections();
    return new Promise((resolve) => server.close(resolve));
  });
  return `http://127.0.0.1:${server.address().port}/`;
}

/** Numbers that look random and are the same in every run (mulberry32). */
export function chance(seed) {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/**
 * A bad network between the browser and the gateway's UDP port: loses, repeats,
 * delays and thereby reorders. `rules` can be changed while it runs.
 */
export async function badNetwork(to, rules, seed = 1) {
  const random = chance(seed);
  const [host, port] = to.split(":");
  const front = dgram.createSocket("udp4");
  const backs = new Map();
  const counts = { passed: 0, lost: 0, repeated: 0 };
  let open = true;
  const pass = (send) => {
    if (random() < (rules.loss ?? 0)) return void counts.lost++;
    const copies = random() < (rules.repeat ?? 0) ? 2 : 1;
    counts.repeated += copies - 1;
    counts.passed++;
    for (let n = 0; n < copies; n++) {
      const delay = (rules.delay ?? 0) + random() * (rules.jitter ?? 0);
      setTimeout(() => open && send(), delay);
    }
  };
  front.on("message", (packet, from) => {
    const key = `${from.address}:${from.port}`;
    let back = backs.get(key);
    if (!back) {
      back = dgram.createSocket("udp4");
      back.on("message", (answer) => pass(() => front.send(answer, from.port, from.address)));
      back.on("error", () => {});
      backs.set(key, back);
    }
    pass(() => back.send(packet, Number(port), host));
  });
  front.on("error", () => {});
  await new Promise((resolve) => front.bind(0, "127.0.0.1", resolve));
  onCleanUp(() => {
    open = false;
    front.close();
    for (const back of backs.values()) back.close();
  });
  return { address: `127.0.0.1:${front.address().port}`, counts, rules };
}

/**
 * A WebSocket server that begins a session and then never reads again.
 * `cut` ends its connections without a goodbye.
 */
export async function deafServer() {
  const sockets = new Set();
  const server = createTcpServer((socket) => {
    sockets.add(socket);
    socket.on("error", () => {});
    socket.once("data", (head) => {
      const key = /Sec-WebSocket-Key: (.*)\r\n/i.exec(head.toString())[1];
      const accept = createHash("sha1").update(`${key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest("base64");
      socket.write("HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\n" +
        `Upgrade: websocket\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
      // Limits: no datagrams, packets of 1,400, messages of 65,507, 120 seconds.
      socket.write(Buffer.from([0x82, 13, 0, 0, 0, 5, 0x78, 0, 0, 0xff, 0xe3, 0, 0, 0, 120]));
      socket.pause();
    });
  });
  const url = await listening(server);
  const cut = () => {
    for (const socket of sockets) socket.destroy();
    sockets.clear();
  };
  onCleanUp(() => {
    cut();
    server.close();
  });
  return { url, cut };
}

/** Takes TCP connections and UDP packets on one port, and never says anything. */
export async function silentServer() {
  const sockets = new Set();
  let server, udp;
  // A port that is free for TCP may be reserved for UDP, in long rows on
  // Windows, so chance chooses both.
  for (let turn = 0; ; turn += 1) {
    const port = 20_000 + Math.floor(Math.random() * 40_000);
    server = createTcpServer((socket) => {
      sockets.add(socket);
      socket.on("error", () => {});
    });
    udp = dgram.createSocket("udp4");
    try {
      await begun(server, () => server.listen(port, "127.0.0.1"));
      await begun(udp, () => udp.bind(port, "127.0.0.1"));
      break;
    } catch (error) {
      server.close();
      udp.close();
      if (turn === 100) throw error;
    }
  }
  onCleanUp(() => {
    for (const socket of sockets) socket.destroy();
    server.close();
    udp.close();
  });
  return `http://127.0.0.1:${server.address().port}/bt1/zone`;
}

function begun(socket, begin) {
  return new Promise((resolve, reject) => {
    socket.once("error", reject);
    socket.once("listening", resolve);
    begin();
  });
}

async function listening(server) {
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return `http://127.0.0.1:${server.address().port}/bt1/zone`;
}
