// The page of `--dev`. The game's packets are described in src/gateway/arena.rs.
import { connect } from "./browser-transport.js";

const byId = (id) => document.getElementById(id);
const arena = byId("arena");
const pen = arena.getContext("2d");
const WIDTH = 1600, HEIGHT = 900;
const KEYS = {
  ArrowLeft: 1, KeyA: 1, ArrowRight: 2, KeyD: 2, ArrowUp: 4, KeyW: 4, ArrowDown: 8, KeyS: 8,
};

let session = null;
let keys = 0;
let pointer = null;
let worlds = [];
let received = [];
let delays = [];
let attempt = 0;

const server = new URLSearchParams(location.search).get("server") ?? "arena";
const wanted = new URLSearchParams(location.search).get("transport");
if (wanted) {
  for (const input of byId("transports").querySelectorAll("input")) {
    input.checked = input.value === wanted;
  }
}

async function play() {
  const mine = ++attempt;
  session?.close();
  session = null;
  worlds = [];
  received = [];
  delays = [];
  say("Connecting");
  const transport = document.querySelector("[name=transport]:checked").value;
  try {
    const dev = await (await fetch("dev.json")).json();
    const opened = await connect(dev.url + server, {
      transport,
      webSocketUrl: dev.webSocketUrl + server,
      certificateHash: dev.certificateHash,
    });
    if (mine !== attempt) return opened.close();
    session = opened;
  } catch (error) {
    if (mine === attempt) say(`No connection: ${error.message}`, true);
    return;
  }
  byId("notice").hidden = true;
  byId("transport").textContent =
    session.transport === "webtransport" ? "WebTransport" : "WebSocket";
  session.onmessage = arrived;
  const end = await session.closed;
  if (mine === attempt) {
    session = null;
    say(`The session ended: ${end.reason || end.by}`, true);
  }
}

function say(text, again = false) {
  byId("words").textContent = text;
  byId("again").hidden = !again;
  byId("notice").hidden = false;
  byId("transport").textContent = "none";
}

function arrived(data) {
  const now = performance.now();
  const view = new DataView(data.buffer, data.byteOffset, data.byteLength);
  if (data[0] === 2 && data.length === 5) {
    const delay = (now >>> 0) - view.getUint32(1);
    delays.push([now, Math.max(0, delay)]);
  } else if (data[0] === 3) {
    const count = view.getUint32(1);
    received.push([now, count]);
    // A packet that was overtaken shows an old world.
    if (worlds.length > 0 && worlds.at(-1).count > count) return;
    const ships = new Map();
    for (let n = 0, at = 11; n < data[10]; n++, at += 8) {
      ships.set(data[at], {
        x: view.getUint16(at + 1),
        y: view.getUint16(at + 3),
        turn: (data[at + 5] / 256) * Math.PI * 2,
        score: data[at + 6],
        drone: (data[at + 7] & 1) > 0,
        thrust: (data[at + 7] & 2) > 0,
      });
    }
    worlds.push({ now, count, me: data[5], spark: [view.getUint16(6), view.getUint16(8)], ships });
    if (worlds.length > 12) worlds.shift();
  }
}

// Thirty times a second the keys, twice a second a question for the delay.
let ticks = 0;
setInterval(() => {
  if (!session) return;
  session.send(new Uint8Array([1, keys | steer()]));
  if (ticks++ % 15 === 0) {
    const question = new Uint8Array(5);
    question[0] = 2;
    new DataView(question.buffer).setUint32(1, performance.now() >>> 0);
    session.send(question);
  }
}, 33);

function steer() {
  const world = worlds.at(-1);
  const me = world?.ships.get(world.me);
  if (!pointer || !me) return 0;
  const [dx, dy] = [pointer.x - me.x, pointer.y - me.y];
  return (dx < -24 ? 1 : 0) | (dx > 24 ? 2 : 0) | (dy < -24 ? 4 : 0) | (dy > 24 ? 8 : 0);
}

addEventListener("keydown", (event) => {
  const key = KEYS[event.code];
  if (!key || event.ctrlKey || event.metaKey || event.altKey) return;
  if (event.target instanceof HTMLInputElement && event.code.startsWith("Arrow")) return;
  keys |= key;
  event.preventDefault();
});
addEventListener("keyup", (event) => (keys &= ~(KEYS[event.code] ?? 0)));
addEventListener("blur", () => (keys = 0));
const place = (event) => {
  const box = arena.getBoundingClientRect();
  return {
    x: ((event.clientX - box.left) / box.width) * WIDTH,
    y: ((event.clientY - box.top) / box.height) * HEIGHT,
  };
};
arena.addEventListener("pointerdown", (event) => {
  arena.setPointerCapture(event.pointerId);
  pointer = place(event);
});
arena.addEventListener("pointermove", (event) => (pointer &&= place(event)));
for (const type of ["pointerup", "pointercancel"]) {
  arena.addEventListener(type, () => (pointer = null));
}
byId("transports").addEventListener("change", (event) => {
  event.target.blur();
  play();
});
byId("again").addEventListener("click", play);

// Where a ship is, a little in the past, between two worlds.
function between(id, then) {
  const later = worlds.findIndex((world) => world.now >= then);
  const b = later < 0 ? worlds.at(-1) : worlds[later];
  const a = later > 0 ? worlds[later - 1] : b;
  const [from, to] = [a.ships.get(id), b.ships.get(id)];
  if (!from || !to || a === b) return to ?? from;
  const part = Math.min(1, Math.max(0, (then - a.now) / (b.now - a.now)));
  const turn = Math.atan2(Math.sin(to.turn - from.turn), Math.cos(to.turn - from.turn));
  return {
    ...to,
    x: from.x + (to.x - from.x) * part,
    y: from.y + (to.y - from.y) * part,
    turn: from.turn + turn * part,
  };
}

function draw() {
  requestAnimationFrame(draw);
  const sharp = Math.min(devicePixelRatio || 1, 2);
  const wide = Math.round(arena.clientWidth * sharp);
  if (arena.width !== wide) {
    arena.width = wide;
    arena.height = Math.round((wide * HEIGHT) / WIDTH);
  }
  pen.setTransform(arena.width / WIDTH, 0, 0, arena.width / WIDTH, 0, 0);
  pen.fillStyle = "#101f33";
  pen.fillRect(0, 0, WIDTH, HEIGHT);
  pen.strokeStyle = "#1b2f4a";
  pen.lineWidth = 2;
  pen.beginPath();
  for (let x = 100; x < WIDTH; x += 100) pen.moveTo(x, 0), pen.lineTo(x, HEIGHT);
  for (let y = 100; y < HEIGHT; y += 100) pen.moveTo(0, y), pen.lineTo(WIDTH, y);
  pen.stroke();

  const world = worlds.at(-1);
  if (!world) return;
  const now = performance.now();
  drawSpark(world.spark, now);
  for (const id of world.ships.keys()) {
    const ship = between(id, now - 50);
    if (ship) drawShip(ship, id === world.me, now);
  }
}

function drawSpark([x, y], now) {
  const size = 13 + Math.sin(now / 180) * 2;
  pen.save();
  pen.translate(x, y);
  pen.strokeStyle = "#f2c14e55";
  pen.lineWidth = 3;
  pen.beginPath();
  pen.arc(0, 0, 26 + Math.sin(now / 180) * 4, 0, Math.PI * 2);
  pen.stroke();
  pen.rotate(now / 900);
  pen.fillStyle = "#f2c14e";
  pen.beginPath();
  for (let n = 0; n < 8; n++) {
    const far = n % 2 ? size * 0.42 : size * 1.25;
    pen.lineTo(Math.cos((n * Math.PI) / 4) * far, Math.sin((n * Math.PI) / 4) * far);
  }
  pen.fill();
  pen.restore();
}

function drawShip(ship, mine, now) {
  const colour = mine ? "#ff7a4d" : ship.drone ? "#7f96b3" : "#6fd3b5";
  pen.save();
  pen.translate(ship.x, ship.y);
  pen.save();
  pen.rotate(ship.turn);
  if (ship.thrust) {
    pen.fillStyle = "#f2c14e";
    pen.beginPath();
    pen.moveTo(-14, -6);
    pen.lineTo(-27 - (Math.sin(now / 30) + 1) * 5, 0);
    pen.lineTo(-14, 6);
    pen.fill();
  }
  pen.fillStyle = colour;
  pen.beginPath();
  pen.moveTo(26, 0);
  pen.lineTo(-18, -17);
  pen.lineTo(-9, 0);
  pen.lineTo(-18, 17);
  pen.fill();
  pen.fillStyle = "#101f33";
  pen.beginPath();
  pen.arc(4, 0, 4.5, 0, Math.PI * 2);
  pen.fill();
  pen.restore();
  pen.fillStyle = mine ? "#e8edf3" : "#9db0c7";
  pen.font = "600 20px system-ui, sans-serif";
  pen.textAlign = "center";
  const name = mine ? "you" : ship.drone ? "drone" : "player";
  pen.fillText(`${name} ${ship.score}`, 0, ship.y > HEIGHT - 70 ? -34 : 48);
  pen.restore();
}

setInterval(() => {
  const now = performance.now();
  received = received.filter(([when]) => now - when < 10_000);
  delays = delays.filter(([when]) => now - when < 30_000);
  const live = session && received.length > 1;
  const recent = delays.slice(-4).map(([, delay]) => delay);
  const mean = recent.reduce((sum, delay) => sum + delay, 0) / recent.length;
  byId("delay").textContent = live && recent.length ? `${mean.toFixed(0)} ms` : "–";
  if (live) {
    const counts = received.map(([, count]) => count);
    const expected = Math.max(...counts) - Math.min(...counts) + 1;
    const lost = Math.max(0, 1 - new Set(counts).size / expected);
    byId("loss").textContent = `${(lost * 100).toFixed(1)} %`;
    const second = received.filter(([when]) => now - when < 1000).length;
    byId("rate").textContent = `${second}`;
  } else {
    byId("loss").textContent = byId("rate").textContent = "–";
  }
  drawHistory(now);
}, 500);

function drawHistory(now) {
  const canvas = byId("history");
  const sharp = devicePixelRatio || 1;
  const [wide, high] = [canvas.clientWidth, 44];
  canvas.width = wide * sharp;
  canvas.height = high * sharp;
  const line = canvas.getContext("2d");
  line.scale(sharp, sharp);
  const top = Math.max(20, ...delays.map(([, delay]) => delay)) * 1.15;
  byId("scale").textContent = `Delay, last 30 s, 0 to ${top.toFixed(0)} ms`;
  line.strokeStyle = "#2a4060";
  line.beginPath();
  line.moveTo(0, high - 1.5);
  line.lineTo(wide, high - 1.5);
  line.stroke();
  line.strokeStyle = "#ff7a4d";
  line.lineWidth = 2;
  line.lineJoin = "round";
  line.beginPath();
  for (const [when, delay] of delays) {
    line.lineTo(wide * (1 - (now - when) / 30_000), high - 3 - (delay / top) * (high - 6));
  }
  line.stroke();
}

play();
draw();
