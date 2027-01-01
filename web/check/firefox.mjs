// The round in Firefox: the main flows of the built page, from outside, against a test
// homeserver, driven by playwright (the other suite, smoke.mjs, speaks Chrome's own protocol
// and runs in Chromium only). check/firefox.sh starts it and says how; check/firefox.nix has
// the browsers and the programs.
//
// With `--browser chromium` the same checks run in Chromium: to tell the app from the browser
// and from the driver when one fails.
//
// Accounts and rooms are made for the run (registration token `devtoken`, or
// MATRIX_RAT_TEST_REG_TOKEN), and the accounts are deactivated at its end.
import { createRequire } from "node:module";
import http from "node:http";
import { execFile, spawn } from "node:child_process";
import { createCipheriv, createHash, randomBytes } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { extname, join, resolve, sep } from "node:path";
import { copyFile, readFile } from "node:fs/promises";
import { promisify } from "node:util";
import { gzipSync } from "node:zlib";

// --- What is asked for ---

const USAGE =
  "usage: firefox.mjs <dist> <homeserver port> [--only part,part] [--browser firefox|chromium] [--shots folder] [--port n] [--console]";
const usage = (why) => {
  if (why) console.error(`firefox.mjs: ${why}`);
  console.error(USAGE);
  process.exit(2);
};
const parsePort = (label, raw) => {
  if (!/^\d+$/.test(raw)) usage(`${label} must be a port number, got ${JSON.stringify(raw)}`);
  const port = Number(raw);
  if (!Number.isInteger(port) || port < 1 || port > 65535) usage(`${label} out of range: ${raw}`);
  return port;
};

let onlyArg = null;
let kind = "firefox";
let shots = null;
let sitePort = 8391;
let wholeConsole = false;
const positional = [];
const argv = process.argv.slice(2);
for (let i = 0; i < argv.length; i++) {
  const arg = argv[i];
  const take = (flag) => {
    const value = argv[++i];
    if (value === undefined || value === "" || value.startsWith("-"))
      usage(`${flag} requires a value`);
    return value;
  };
  if (arg === "--only") onlyArg = take(arg);
  else if (arg === "--browser") kind = take(arg);
  else if (arg === "--shots") shots = take(arg);
  else if (arg === "--port") sitePort = parsePort("--port", take(arg));
  else if (arg === "--console") wholeConsole = true;
  else if (arg.startsWith("-")) usage(`unknown option ${arg}`);
  else positional.push(arg);
}
if (positional.length !== 2) usage("expected <dist> and <homeserver port>");
const [distArg, serverPortRaw] = positional;
const serverPort = String(parsePort("homeserver port", serverPortRaw));
if (!["firefox", "chromium"].includes(kind)) usage(`unknown browser ${JSON.stringify(kind)}`);
const asked = onlyArg === null ? [] : onlyArg.split(",").filter(Boolean);
if (onlyArg !== null && asked.length === 0) usage("--only requires at least one part");
const dist = resolve(distArg);
if (shots) mkdirSync(shots, { recursive: true });

const require = createRequire(import.meta.url);
const playwright = require(process.env.PLAYWRIGHT || "playwright-core");
// (Never a call that blocks: the page's server runs in this program.)
const command = promisify(execFile);
const work = mkdtempSync(join(tmpdir(), "mr-firefox-"));
const run = Math.random().toString(36).slice(2, 7);
// The programs that run beside the browser, ended with this one.
const helpers = new Set();

// --- What is said ---

const began = Date.now();
const results = [];
let partNow = "setup";
const secrets = new Set();
const hide = (text) => {
  let out = String(text);
  for (const value of secrets) if (value) out = out.split(value).join("…");
  return out;
};
const clock = () => `${((Date.now() - began) / 1000).toFixed(0)}s`;
function ok(what, pass, detail = "") {
  results.push({ part: partNow, what, pass: !!pass });
  console.log(`${pass ? "ok" : "FAILED"} ${partNow}: ${what}${detail === "" ? "" : ` [${hide(detail)}]`}`);
  return !!pass;
}
const notRun = (what, why) => {
  results.push({ part: partNow, what, pass: null });
  console.log(`not run ${partNow}: ${what} (${why})`);
};
const info = (text) => console.log(`   ${partNow} ${clock()}: ${hide(text)}`);
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
async function until(test, ms = 15000, every = 100) {
  const end = Date.now() + ms;
  for (;;) {
    const value = await Promise.resolve()
      .then(test)
      .catch(() => null);
    if (value) return value;
    if (Date.now() > end) return null;
    await sleep(every);
  }
}

// --- The page's server: the build as the live host sends it, and the homeserver behind it ---

const TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript",
  ".css": "text/css",
  ".wasm": "application/wasm",
  ".woff2": "font/woff2",
  ".webmanifest": "application/manifest+json",
  ".png": "image/png",
};
const HEADERS = {
  "Content-Security-Policy":
    "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; worker-src 'self'; " +
    "connect-src 'self' https:; img-src 'self' data: blob:; media-src blob:; style-src 'self'; font-src 'self'; " +
    "manifest-src 'self'; base-uri 'self'; form-action 'none'; object-src 'none'; frame-ancestors 'none'",
  "Referrer-Policy": "no-referrer",
  "X-Content-Type-Options": "nosniff",
  "X-Robots-Tag": "noindex",
};
const base = /<base href="([^"]*)"/.exec(readFileSync(join(dist, "index.html"), "utf8"))?.[1] ?? "/";
const origin = `http://127.0.0.1:${sitePort}`;
const pageUrl = origin + base;
// How the homeserver answers: "well", "gone" (connections break), "silent" (no answer), or
// "bad" (a proxy without its server: 502). `all`: "gone" stands for no network at all.
// `instead` changes the answer to the questions that its `which` picks, and counts them (`seen`). `how`: "nothing" is
// success without a byte; "packed" is what the server sends if it has it, compressed, which here makes it larger, so
// that its `Content-Length` is more than what the app reads.
const site = { server: "well", all: "well", cutEnded: 0, badEnded: 0, asked: [], open: new Set() };
const web = http.createServer(async (ask, answer) => {
  const path = ask.url.split("?")[0];
  const record = { at: Date.now(), method: ask.method, path, by: ask.headers.authorization };
  site.asked.push(record);
  if (site.all === "gone") {
    answer.socket.destroy();
    return;
  }
  if (path.startsWith("/_matrix/") || path.startsWith("/.well-known/")) {
    if (site.server === "gone") {
      answer.socket.destroy();
      return;
    }
    if (site.server === "silent") return;
    if (site.server === "bad") {
      answer.writeHead(502);
      answer.end();
      return;
    }
    if (site.slow && site.slow.path.test(path) && (site.slow.who?.(ask) ?? true) && !ask.waited) {
      ask.waited = true;
      ask.pause();
      const slow = site.slow;
      slow.seen++;
      if (slow.wait) await slow.wait(ask);
      else await sleep(slow.ms);
    }
    record.sent = Date.now();
    const instead = site.instead?.which(ask) ? site.instead : null;
    if (instead) instead.seen++;
    if (instead?.how === "nothing") {
      Object.assign(record, { done: Date.now(), status: 200, type: "image/jpeg", bytes: 0, ended: true });
      answer.writeHead(200, { "Content-Type": "image/jpeg" });
      answer.end();
      return;
    }
    const on = http.request(
      {
        host: "127.0.0.1",
        port: serverPort,
        path: ask.url,
        method: ask.method,
        headers: {
          ...ask.headers,
          host: `127.0.0.1:${serverPort}`,
          ...(instead ? { "accept-encoding": "identity" } : {}),
        },
      },
      (said) => {
        Object.assign(record, { done: Date.now(), status: said.statusCode, bytes: 0 });
        record.type = said.headers["content-type"];
        const pack = instead && said.statusCode === 200;
        const parts = [];
        said.on("data", (part) => {
          record.bytes += part.length;
          if (pack) parts.push(part);
        });
        said.on("end", () => {
          record.ended = true;
          if (!pack) return;
          const { "transfer-encoding": _, ...heads } = said.headers;
          const packed = gzipSync(Buffer.concat(parts), { level: 0 });
          const length = { "content-encoding": "gzip", "content-length": packed.length };
          answer.writeHead(said.statusCode, { ...heads, ...length });
          answer.end(packed);
        });
        if (pack) {
          said.on("error", () => answer.destroy());
          return;
        }
        answer.writeHead(said.statusCode, said.headers);
        said.pipe(answer);
      },
    );
    on.on("error", () => answer.destroy());
    answer.on("close", () => on.destroy());
    ask.pipe(on);
    return;
  }
  // A page of the same origin that runs nothing of the app's: to look into its stores from beside.
  if (path === "/beside") {
    answer.writeHead(200, { "Content-Type": "text/html" });
    answer.end("<!doctype html><title>beside</title>");
    return;
  }
  let file = path.startsWith(base) ? join(dist, decodeURIComponent(path.slice(base.length))) : "";
  if (file && existsSync(file) && statSync(file).isDirectory()) file = join(file, "index.html");
  if (!file.startsWith(dist + sep) || !existsSync(file)) {
    answer.writeHead(404, HEADERS);
    answer.end();
    return;
  }
  const entry = /(index\.html|sw\.js|manifest\.webmanifest)$/.test(file);
  answer.writeHead(200, {
    ...HEADERS,
    "Content-Type": TYPES[extname(file)] ?? "application/octet-stream",
    "Cache-Control": entry ? "no-cache" : "public, max-age=31536000, immutable",
  });
  answer.end(readFileSync(file));
});
web.on("connection", (socket) => {
  site.open.add(socket);
  socket.once("close", () => site.open.delete(socket));
});
const isCut = () => site.all === "gone" || site.server === "gone";
const isBad = () => site.server === "bad";
// The homeserver goes away (its open connections with it), or is back.
const serverIs = (how) => {
  const now = Date.now();
  if (isCut() && how !== "gone") site.cutEnded = now;
  if (isBad() && how !== "bad") site.badEnded = now;
  site.server = how;
  if (how === "gone") for (const socket of site.open) socket.destroy();
};
// No network at all for `context`: the browser knows (`navigator.onLine`), and nothing answers.
const network = async (context, on) => {
  if (isCut() && on) site.cutEnded = Date.now();
  site.all = on ? "well" : "gone";
  if (!on) for (const socket of site.open) socket.destroy();
  await context.setOffline(!on);
};

// --- The homeserver, asked directly ---

const hs = `http://127.0.0.1:${serverPort}`;
async function api(method, path, token, body, type = "application/json") {
  const headers = token ? { Authorization: `Bearer ${token}` } : {};
  if (body !== undefined) headers["Content-Type"] = type;
  const answer = await fetch(`${hs}/_matrix/${path}`, {
    method,
    headers,
    signal: AbortSignal.timeout(60000),
    body: body === undefined || Buffer.isBuffer(body) ? body : JSON.stringify(body),
  });
  return { status: answer.status, json: await answer.json().catch(() => null) };
}
const need = (what, answer) => {
  if (answer.status >= 300)
    throw new Error(`${what}: the server said ${answer.status} ${answer.json?.errcode ?? ""}`);
  return answer.json;
};
const accounts = [];
// A new account, with a login of the check's own for what is done from outside.
async function account(name, { password = `pw-${randomBytes(6).toString("hex")}` } = {}) {
  const user = `ff-${name}-${run}`;
  const body = { username: user, password, inhibit_login: true };
  let made = await api("POST", "client/v3/register", null, body);
  if (made.status === 401 && made.json?.session) {
    body.auth = {
      type: "m.login.registration_token",
      session: made.json.session,
      token: process.env.MATRIX_RAT_TEST_REG_TOKEN || "devtoken",
    };
    made = await api("POST", "client/v3/register", null, body);
  }
  need(`the account ${name}`, made);
  const login = need(
    "a login",
    await api("POST", "client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user },
      password,
      initial_device_display_name: "check",
    }),
  );
  const one = { name, user, password, id: login.user_id, token: login.access_token, device: login.device_id };
  secrets.add(one.token).add(one.password);
  accounts.push(one);
  return one;
}
async function deactivate(one) {
  const auth = {
    type: "m.login.password",
    identifier: { type: "m.id.user", user: one.user },
    password: one.password,
  };
  const ask = () => api("POST", "client/v3/account/deactivate", one.token, { auth });
  let said = await ask();
  if (said.status === 401) {
    if (said.json?.session) auth.session = said.json.session;
    else {
      // The check's own login is gone (a part logged out everywhere): one more.
      const login = await api("POST", "client/v3/login", null, {
        type: "m.login.password",
        identifier: auth.identifier,
        password: one.password,
      });
      one.token = login.json?.access_token;
    }
    said = await ask();
    if (said.status === 401 && said.json?.session && !auth.session) {
      auth.session = said.json.session;
      said = await ask();
    }
  }
  return said.status < 300;
}
const inRoom = (room) => `client/v3/rooms/${encodeURIComponent(room)}`;
async function room(owner, name, { encrypted = false, members = [] } = {}) {
  const made = need(
    "a room",
    await api("POST", "client/v3/createRoom", owner.token, {
      name,
      preset: "private_chat",
      invite: members.map((one) => one.id),
      initial_state: encrypted
        ? [{ type: "m.room.encryption", state_key: "", content: { algorithm: "m.megolm.v1.aes-sha2" } }]
        : [],
    }),
  );
  for (const one of members)
    need("a join", await api("POST", `client/v3/join/${encodeURIComponent(made.room_id)}`, one.token, {}));
  return made.room_id;
}
let sent = 0;
const say = async (one, where, body, more = {}) =>
  need(
    "a message",
    await api("PUT", `${inRoom(where)}/send/m.room.message/${run}-${sent++}`, one.token, {
      msgtype: "m.text",
      body,
      ...more,
    }),
  ).event_id;
// A file in a room; `sealed`: encrypted as in an encrypted room.
async function post(one, where, name, bytes, msgtype, infoOf = {}, { sealed = true, more = {} } = {}) {
  let body = bytes;
  let file = null;
  if (sealed) {
    const key = randomBytes(32);
    const iv = Buffer.concat([randomBytes(8), Buffer.alloc(8)]);
    const cipher = createCipheriv("aes-256-ctr", key, iv);
    body = Buffer.concat([cipher.update(bytes), cipher.final()]);
    file = {
      v: "v2",
      key: {
        kty: "oct",
        key_ops: ["encrypt", "decrypt"],
        alg: "A256CTR",
        k: key.toString("base64url"),
        ext: true,
      },
      iv: iv.toString("base64").replace(/=+$/, ""),
      hashes: { sha256: createHash("sha256").update(body).digest("base64").replace(/=+$/, "") },
    };
  }
  const { content_uri: url } = need(
    "an upload",
    await api("POST", "media/v3/upload", one.token, body, "application/octet-stream"),
  );
  return need(
    "a file",
    await api("PUT", `${inRoom(where)}/send/m.room.message/${run}-${sent++}`, one.token, {
      msgtype,
      body: name,
      ...(file ? { file: { ...file, url } } : { url }),
      info: { size: bytes.length, ...infoOf },
      ...more,
    }),
  ).event_id;
}
// The room's newest messages as the server has them, newest first.
const history = async (one, where, limit = 30) =>
  need("the messages", await api("GET", `${inRoom(where)}/messages?dir=b&limit=${limit}`, one.token)).chunk;

// --- The browser ---

// The microphone is a made-up one that hums, and nobody is asked about it.
const PREFS = {
  "browser.shell.checkDefaultBrowser": false,
  "app.update.enabled": false,
  "media.navigator.streams.fake": true,
  "media.navigator.permission.disabled": true,
};
const launchOptions = (more = {}) => ({
  headless: true,
  env: {
    ...process.env,
    ...(kind === "firefox" && process.env.FIREFOX_LIBS
      ? { LD_LIBRARY_PATH: [process.env.FIREFOX_LIBS, process.env.LD_LIBRARY_PATH].filter(Boolean).join(":") }
      : {}),
    ...(kind === "chromium" && process.env.CHROMIUM_FONTS
      ? { FONTCONFIG_FILE: process.env.CHROMIUM_FONTS }
      : {}),
  },
  ...(kind === "firefox"
    ? { firefoxUserPrefs: PREFS }
    : { args: ["--no-sandbox", "--use-fake-device-for-media-stream", "--use-fake-ui-for-media-stream"] }),
  ...more,
});
// A sound server of the run's own whose loudspeaker is nowhere, so that sounds play in their time and nobody hears them.
let speaker = null;
async function soundServer() {
  if (speaker !== null) return;
  speaker = false;
  const socket = join(work, "pulse.sock");
  speaker = spawn(
    "pulseaudio",
    [
      "-n",
      "--daemonize=no",
      "--use-pid-file=no",
      "--exit-idle-time=-1",
      "--disable-shm=yes",
      "-L",
      "module-null-sink sink_name=nowhere",
      "-L",
      `module-native-protocol-unix auth-anonymous=1 socket=${socket}`,
    ],
    { stdio: "ignore", env: { ...process.env, HOME: work, XDG_RUNTIME_DIR: work, XDG_CONFIG_HOME: work } },
  );
  speaker.on("error", () => {});
  helpers.add(speaker);
  if (await until(() => existsSync(socket), 5000)) process.env.PULSE_SERVER = `unix:${socket}`;
  else throw new Error("the silent sound server does not start");
}
let shared = null;
const browser = async () => {
  if (!shared) {
    await soundServer();
    shared = await playwright[kind].launch(launchOptions());
  }
  return shared;
};

// Kept in the page before anything of the app runs: what its security policy refused.
function watch() {
  if (window.top !== window) return;
  window.__csp = [];
  addEventListener("securitypolicyviolation", (e) =>
    window.__csp.push(`${e.effectiveDirective} ${String(e.blockedURI).slice(0, 80)}`),
  );
}

// Of an address of the page's server its path, and whether that is a file of the page and not the homeserver's.
const pathOf = (url) => (url?.startsWith(`${origin}/`) ? new URL(url).pathname : "");
const ownFile = (url) => pathOf(url) !== "" && !/^\/(_matrix|\.well-known)\//.test(pathOf(url));

const consoleLines = [];
class Tab {
  constructor(name, page) {
    this.name = name;
    this.page = page;
    this.lines = [];
    // When this tab was last loaded again while it was still loading (`reloadWhileLoading`).
    this.cutShort = 0;
    const keep = (level, text, url = "") => {
      const now = Date.now();
      const line = {
        at: now,
        part: partNow,
        tab: name,
        level,
        text: String(text).slice(0, 400),
        url,
        duringCut: isCut() || now - site.cutEnded < 3000,
        duringBad: isBad() || now - site.badEnded < 3000,
        duringReload: now - this.cutShort < 3000,
      };
      this.lines.push(line);
      consoleLines.push(line);
    };
    page.on("console", (said) => keep(said.type(), said.text(), said.location()?.url));
    // Not every browser writes a line about a file that is missing, so the answers are looked at as well.
    page.on("response", (answer) => {
      if (answer.status() >= 400 && ownFile(answer.url()))
        keep("error", `${answer.status()} for ${pathOf(answer.url())}`, answer.url());
    });
    page.on("pageerror", (error) => keep("exception", error?.message ?? error));
    page.on("crash", () => keep("exception", "the page crashed"));
  }
  // Loads the tab again in the middle of loading it. Firefox writes an error for the file that was
  // on its way then; nobody waits for it any more (see `knownError`).
  async reloadWhileLoading() {
    this.cutShort = Date.now();
    await this.page.reload({ waitUntil: "commit" });
  }
  eval(code, arg) {
    return this.page.evaluate(code, arg);
  }
  // The grid as text, one line per row.
  text() {
    return this.page.evaluate(() =>
      [...(document.getElementById("term_ratzilla_grid")?.children ?? [])]
        .map((line) => [...line.children].map((cell) => cell.textContent || " ").join(""))
        .join("\n"),
    );
  }
  // Waits for a text (or a pattern, or a test of the screen's text): the screen, or null and a line that says what was missing.
  async wait(test, ms = 15000, what = null) {
    const hit =
      typeof test === "string"
        ? (t) => t.includes(test)
        : test instanceof RegExp
          ? (t) => test.test(t)
          : test;
    const end = Date.now() + ms;
    for (;;) {
      const screen = await this.text().catch(() => "");
      if (screen && hit(screen)) return screen;
      if (Date.now() > end) break;
      await sleep(80);
    }
    info(`[${this.name}] waited ${ms} ms in vain for ${what ?? JSON.stringify(String(test).slice(0, 80))}`);
    return null;
  }
  gone(text, ms = 15000) {
    return this.wait((t) => !t.includes(text), ms, `${JSON.stringify(text)} to go`);
  }
  async press(...keys) {
    for (const key of keys) await this.page.keyboard.press(key);
  }
  type(text, delay = 0) {
    return this.page.keyboard.type(text, { delay });
  }
  // Where a text stands: its first cell's middle, and the cell's size. `from`/`to`: columns, `row`: one row
  // (from the end if negative), `last`: the lowest one.
  find(needle, { from = 0, to = 100000, row = null, last = false } = {}) {
    return this.page.evaluate(
      ({ needle, from, to, row, last }) => {
        const all = [...(document.getElementById("term_ratzilla_grid")?.children ?? [])];
        let rows = all.map((line, y) => [line, y]);
        if (row !== null) rows = [rows.at(row)];
        if (last) rows.reverse();
        for (const [line, y] of rows) {
          const cells = [...line.children];
          const starts = [];
          let text = "";
          for (const cell of cells) {
            starts.push(text.length);
            text += cell.textContent || " ";
          }
          for (let i = text.indexOf(needle); i >= 0; i = text.indexOf(needle, i + 1)) {
            const x = starts.indexOf(i);
            if (x < from || x >= to) continue;
            const b = cells[x].getBoundingClientRect();
            return {
              x: b.left + b.width / 2,
              y: b.top + b.height / 2,
              w: b.width,
              h: b.height,
              column: x,
              row: y,
            };
          }
        }
        return null;
      },
      { needle, from, to, row, last },
    );
  }
  async click(needle, how = {}) {
    const at = await until(() => this.find(needle, how), how.wait ?? 5000);
    if (!at) {
      info(`[${this.name}] nothing to click: ${JSON.stringify(needle)}`);
      return null;
    }
    if (how.touch) await this.page.touchscreen.tap(at.x, at.y);
    else
      await this.page.mouse.click(at.x + (how.dx ?? 0) * at.w, at.y + (how.dy ?? 0) * at.h, {
        button: how.button ?? "left",
        clickCount: how.count ?? 1,
      });
    return at;
  }
  overlay() {
    return this.page.evaluate(() => {
      const overlay = document.getElementById("overlay");
      const seen = (e) => e.getClientRects().length > 0 && getComputedStyle(e).visibility !== "hidden";
      if (!overlay || overlay.hidden || !seen(overlay)) return { shown: false, text: "", buttons: [] };
      const buttons = [...overlay.querySelectorAll("button, a")].filter(seen).map((b) => b.innerText.trim());
      return { shown: true, text: overlay.innerText, buttons };
    });
  }
  pressOverlay(label) {
    return this.page
      .locator("#overlay button, #overlay a", { hasText: label })
      .first()
      .click({ timeout: 5000 });
  }
  async shot(name) {
    if (shots)
      await this.page
        .screenshot({ path: join(shots, `${partNow}-${name}.png`) })
        .catch((e) => info(`no picture: ${e.message.split("\n")[0]}`));
  }
  async dump(why) {
    const text = await this.text().catch(() => "");
    console.log(
      `--- ${partNow} [${this.name}] ${why}\n${hide(text)
        .split("\n")
        .map((l) => l.trimEnd())
        .filter((l) => /[^\s│╭╮╰╯─]/.test(l))
        .join("\n")}\n---`,
    );
    await this.shot(`dump-${results.length}`);
  }
}

// --- The app's screens ---

const bottom = (t) => t.split("\n").slice(-2).join("\n");
const synced = (t) =>
  t.includes("Rooms") &&
  !t.includes("Log in to Matrix") &&
  !/connecting…|no answer|offline|stopped|sync error/.test(bottom(t));
const BOX = /3 (?:Message|Thread reply) ─/;
const chatOf = (t) => t.split(BOX)[0];
const boxOf = (t) => t.split(BOX).slice(1).join("");
const OFFERS = ["Set up recovery", "Unlock encrypted history"];
// What a start puts over everything by itself goes away with Esc.
async function putAwayOffers(tab, ms = 0) {
  const offered = (t) => OFFERS.find((offer) => t.includes(offer));
  const end = Date.now() + ms;
  for (;;) {
    const offer = offered(await tab.text().catch(() => ""));
    if (offer) {
      await tab.press("Escape");
      await tab.gone(offer, 5000);
      await sleep(750); // The message box rests that long after a window that opened by itself.
      return offer;
    }
    if (Date.now() > end) return null;
    await sleep(150);
  }
}
const contexts = new Set();
async function newContext(more = {}) {
  const context = await (
    await browser()
  ).newContext({ viewport: { width: 1280, height: 720 }, acceptDownloads: true, ...more });
  contexts.add(context);
  context.on("close", () => contexts.delete(context));
  await context.addInitScript(watch);
  // Copying: everyday Chromium allows it to the tab in front by itself, this driver's does not. (Naming one
  // right takes away the others, so the microphone is named, too.)
  if (kind === "chromium") await context.grantPermissions(["clipboard-write", "microphone"], { origin });
  return context;
}
async function openTab(context, name, url = pageUrl) {
  const tab = new Tab(name, await context.newPage());
  if (url) await tab.page.goto(url, { waitUntil: "commit" });
  return tab;
}
async function logIn(tab, one, { offers = 20000 } = {}) {
  if (!(await tab.wait("Log in to Matrix", 60000))) return false;
  await tab.press("End");
  for (let i = 0; i < 40; i++) await tab.press("Backspace");
  await tab.type(origin);
  await tab.press("Tab");
  await tab.type(one.user);
  await tab.press("Tab");
  await tab.type(one.password);
  await tab.press("Enter");
  const through = !!(await tab.wait(synced, 90000, "the login to be synced"));
  if (!through) {
    await tab.dump("no login");
    return false;
  }
  await putAwayOffers(tab, offers);
  return true;
}
async function openRoom(tab, name) {
  await putAwayOffers(tab);
  await tab.press("Control+k");
  await tab.type(name.toLowerCase());
  if (
    !(await tab.wait(
      (t) =>
        t
          .split("\n")
          .slice(2)
          .some((l) => l.slice(0, 24).includes(name.slice(0, 12))),
      30000,
      `${name} in the list`,
    ))
  )
    return false;
  await tab.press("Enter");
  return !!(await tab.wait((t) => t.split("\n")[0].includes(name), 15000, `the room ${name}`));
}
// An account's seat for the parts that share one: logged in once, in a context of its own.
const seats = new Map();
async function seat(name) {
  if (!seats.has(name)) {
    const one = await account(name);
    const context = await newContext();
    const tab = await openTab(context, name);
    if (!(await logIn(tab, one))) throw new Error(`${name} could not log in`);
    seats.set(name, { one, context, tab });
  }
  return seats.get(name);
}

// --- The parts ---

const parts = {};

// 1. The first visit, the login, and a second start of the browser with the same profile.
parts.start = async () => {
  const profile = join(work, "profile");
  const one = await account("start");
  const lobby = await room(one, `Start ${run}`);
  await say(one, lobby, "the first line to read");
  const start = async () => {
    const context = await playwright[kind].launchPersistentContext(
      profile,
      launchOptions({ viewport: { width: 1280, height: 720 } }),
    );
    await context.addInitScript(watch);
    const at = Date.now();
    const tab = new Tab("start", context.pages()[0] ?? (await context.newPage()));
    await tab.page.goto(pageUrl, { waitUntil: "commit" });
    return { context, tab, at };
  };
  const quiet = async (tab, when) => {
    const csp = await tab.eval("window.__csp");
    ok(`${when}: nothing was refused by the page's security policy`, csp?.length === 0, csp?.join("; "));
    const errors = tab.lines.filter((line) => /exception|error/.test(line.level) && !knownError(line));
    ok(
      `${when}: no exception and no error on the console`,
      errors.length === 0,
      errors
        .map((line) => `${line.text} ${line.text.includes(pathOf(line.url)) ? "" : pathOf(line.url)}`.trim())
        .join(" | "),
    );
    tab.lines.length = 0;
  };
  let { context, tab, at } = await start();
  try {
    info(`${kind} ${context.browser()?.version() ?? ""}`);
    ok("the first visit shows the login", await tab.wait("Log in to Matrix", 60000), `${Date.now() - at} ms`);
    ok("no overlay lies over it", !(await tab.overlay()).shown);
    ok(
      "the gate before the page's databases stands",
      await tab.eval("typeof window.__mrDbGate === 'object' && window.__mrDbGate !== null"),
    );
    const worker = await until(
      () =>
        tab.eval("navigator.serviceWorker.getRegistration().then((r) => r?.active?.state === 'activated')"),
      60000,
    );
    ok("the service worker installs itself", worker);
    const kept = await tab.page.evaluate(async (pageUrl) => {
      for (const name of await caches.keys()) {
        const cache = await caches.open(name);
        for (const ask of await cache.keys())
          if (ask.url === pageUrl || ask.url.endsWith("/index.html")) {
            const text = await (await cache.match(ask)).text();
            return { preload: /rel="?preload"?[^>]*as="?fetch/.test(text), length: text.length };
          }
      }
      return null;
    }, pageUrl);
    ok(
      "it keeps the page, without the preload of the program",
      kept && !kept.preload && kept.length > 1000,
      JSON.stringify(kept),
    );
    ok("the login goes through", await logIn(tab, one));
    ok(
      "the room can be read",
      (await openRoom(tab, `Start ${run}`)) && (await tab.wait("the first line to read")),
    );
    const stores = await tab.eval(`indexedDB.databases().then((all) => ({ all: all.length,
      ours: all.filter((d) => d.name.startsWith(JSON.parse(localStorage.getItem("mr.session")).store)).length }))`);
    ok("the login's stores are in the browser's list of databases", stores.ours >= 2, JSON.stringify(stores));
    await tab.shot("logged-in");
    await quiet(tab, "first visit and login");
    await sleep(1500);
    await context.close();

    site.asked.length = 0;
    ({ context, tab, at } = await start());
    let login = false;
    const seen = (t) => {
      login ||= t.includes("Log in to Matrix");
      return t.includes("the first line to read");
    };
    const again = await tab.wait(seen, 60000, "the open room at the second start");
    ok(
      "the second start opens the room that was open, without a login",
      again && !login,
      `${Date.now() - at} ms until its message can be read`,
    );
    ok("it is synced", await tab.wait(synced, 60000), `${Date.now() - at} ms`);
    ok(
      "the service worker served it",
      (await tab.eval("!!navigator.serviceWorker.controller")) &&
        !site.asked.some((ask) => /\.wasm$/.test(ask.path)),
      site.asked
        .filter((ask) => !ask.path.startsWith("/_matrix"))
        .map((ask) => ask.path.split("/").pop())
        .join(" "),
    );
    await quiet(tab, "second start");

    // Away and back with the browser's own buttons: the page comes back by itself (Firefox keeps pages for them).
    // The emoji window is open as it goes.
    const emojiOpen = () => tab.eval("document.getElementById('emoji-overlay')?.hidden === false");
    await tab.press("Alt+E");
    const opened = await until(emojiOpen, 5000);
    await tab.page.goto(`${origin}/beside`);
    await tab.page.goBack({ waitUntil: "commit" });
    ok(
      "back from another page, the room is there again and synced, and the emoji window is closed",
      opened &&
        (await tab.wait((t) => t.includes("the first line to read") && synced(t), 60000)) &&
        !(await tab.overlay()).shown &&
        !(await emojiOpen()),
      JSON.stringify({ opened: !!opened, overlay: (await tab.overlay()).text.slice(0, 200) }),
    );
    await quiet(tab, "back from another page");
  } finally {
    await context.close().catch(() => {});
  }
};

// Two accounts in one encrypted room, both logged in to a browser of their own; made once for the run.
let talkRoom = null;
async function talk() {
  const ann = await seat("ann");
  const bob = await seat("bob");
  if (!talkRoom) {
    talkRoom = { name: `Talk ${run}` };
    talkRoom.id = await room(ann.one, talkRoom.name, { encrypted: true, members: [bob.one] });
  }
  for (const { tab } of [ann, bob]) {
    if (!(await tab.text()).split("\n")[0].includes(talkRoom.name) && !(await openRoom(tab, talkRoom.name)))
      throw new Error(`${tab.name} is not in the room`);
    await toBox(tab);
  }
  return { ann, bob, id: talkRoom.id };
}
// Nothing open, and an empty message box with the focus.
async function toBox(tab) {
  await putAwayOffers(tab);
  await tab.press("Alt+3");
  if (!/write|Message/.test(boxOf(await tab.text()))) await tab.press("Control+c");
}
const squeeze = (text) => text.replace(/[\s│]|📎|🙂/gu, "");
// What the clipboard gets, from a page beside the app, by the browser's own copy key.
async function onClipboard(context, text) {
  const beside = await context.newPage();
  await beside.goto(`${origin}/beside`);
  await beside.evaluate((value) => {
    const area = document.body.appendChild(document.createElement("textarea"));
    area.value = value;
    area.focus();
    area.select();
  }, text);
  await beside.keyboard.press("Control+c");
  await beside.close();
}

// 2. What a chat is: send, receive, reply, edit, react, delete, a thread; the message box.
const inChat = (words) => (t) => chatOf(t).includes(words);
const inBox = (words) => (t) => boxOf(t).includes(words);
// Whether a row with `words` has `above` in one of the two rows over it.
const under = (words, above) => (t) => {
  const rows = chatOf(t).split("\n");
  const at = rows.findLastIndex((row) => row.includes(words));
  return (
    at > 0 &&
    rows
      .slice(Math.max(0, at - 2), at)
      .join("")
      .includes(above)
  );
};
parts.chat = async () => {
  const { ann, bob, id } = await talk();
  const both = async (what, test, ms = 15000) => {
    const [a, b] = await Promise.all([
      ann.tab.wait(test, ms, `${what} (ann)`),
      bob.tab.wait(test, ms, `${what} (bob)`),
    ]);
    return ok(what, a && b, a && b ? "" : `ann: ${!!a}, bob: ${!!b}`);
  };
  const line = async (tab, text) => {
    await tab.type(text);
    await tab.wait(inBox(text.slice(0, 40)), 5000);
    await tab.press("Enter");
  };
  await line(ann.tab, "first words of ann");
  await both("a message sent with Enter arrives", inChat("first words of ann"));
  ok(
    "the server has it encrypted",
    await until(async () =>
      (await history(ann.one, id)).some((e) => e.type === "m.room.encrypted" && e.sender === ann.one.id),
    ),
  );
  await line(bob.tab, "an answer of bob");
  await both("the answer arrives", inChat("an answer of bob"));

  await ann.tab.press("ArrowUp", "Enter");
  ok("Enter on a message begins a reply", await ann.tab.wait("Replying to", 5000));
  await line(ann.tab, "a reply to it");
  await both("a reply shows what it answers", under("a reply to it", "an answer of bob"));
  await ann.tab.press("ArrowUp", "e");
  ok(
    "e on an own message changes it",
    (await ann.tab.wait("Editing your message", 5000)) && (await ann.tab.wait(inBox("a reply to it"), 5000)),
  );
  await ann.tab.type(", changed");
  await ann.tab.press("Enter");
  await both(
    "the edit arrives",
    (t) => chatOf(t).includes("a reply to it, changed") && chatOf(t).includes("(edited)"),
  );

  await bob.tab.press("ArrowUp", "r");
  ok(
    "r offers reactions",
    await until(
      () =>
        bob.tab.eval(`(() => { const pill = document.getElementById("quick-react-pill");
    return !pill.hidden && pill.innerText.includes("👍"); })()`),
      5000,
    ),
  );
  await bob.tab.type("rocket");
  await until(
    () => bob.tab.eval(`document.querySelectorAll("#emoji-overlay:not([hidden]) .mr-ep-cell").length > 0`),
    5000,
  );
  await bob.tab.shot("react-search");
  await bob.tab.press("Enter");
  await both("a reaction picked by its name arrives", inChat("🚀"));
  await toBox(ann.tab);

  await line(ann.tab, "this one goes again");
  await both("a message to delete", inChat("this one goes again"));
  await ann.tab.press("ArrowUp", "Delete");
  await both(
    "it is deleted on both sides",
    (t) => !chatOf(t).includes("this one goes again") && /[Dd]eleted/.test(chatOf(t)),
  );

  await toBox(ann.tab);
  await line(ann.tab, "the head of a thread");
  await both("a message for a thread", inChat("the head of a thread"));
  await ann.tab.press("ArrowUp", "t");
  ok("t opens its thread", await ann.tab.wait((t) => /Thread/.test(t.split("\n")[0]), 10000, "the thread"));
  await sleep(300);
  await line(ann.tab, "said in the thread");
  await toBox(ann.tab);
  await ann.tab.press("Escape");
  await both(
    "the answer stands in the thread, and the chat counts it",
    (t) =>
      /#Talk/.test(t.split("\n")[0]) && !/Thread ·/.test(t) && /1 reply .*said in the thread/.test(chatOf(t)),
  );
};

// 3. The message box, as somebody uses it who writes fast.
parts.box = async () => {
  const { ann, bob } = await talk();
  const arrives = async (text) => {
    const came = await bob.tab.wait(
      (t) => squeeze(chatOf(t)).includes(squeeze(text)),
      15000,
      "the text at the other side",
    );
    if (!came) for (const { tab } of [ann, bob]) await tab.dump("it did not arrive");
    return came;
  };
  const fast = Array.from({ length: 60 }, (_, n) => `word${n}`).join(" ");
  await ann.tab.type(fast);
  ok(
    "400 keys without a pause all stand in the box",
    await ann.tab.wait((t) => squeeze(boxOf(t)).includes(squeeze(fast)), 5000),
  );
  await ann.tab.press("Enter");
  ok("and arrive", await arrives(fast));

  // Somebody else writes meanwhile: the list and the messages are drawn anew under the keys.
  const slow = "typed while the other one writes too and nothing of it is lost";
  let writing = true;
  const other = (async () => {
    for (let n = 0; writing && n < 30; n++) {
      await bob.tab.type(`bob ${n}`);
      await bob.tab.press("Enter");
      await sleep(60);
    }
  })();
  await ann.tab.type(slow, 45);
  writing = false;
  await other;
  ok(
    "keys and messages that come at the same time do not disturb each other",
    await ann.tab.wait((t) => squeeze(boxOf(t)).includes(squeeze(slow)), 5000),
  );
  await ann.tab.press("Enter");
  ok("and that arrives too", await arrives(slow));

  await ann.tab.type("upper");
  await ann.tab.press("Shift+Enter");
  await ann.tab.type("lower");
  ok(
    "Shift-Enter breaks the line",
    await ann.tab.wait((t) => {
      const rows = boxOf(t).split("\n");
      const at = rows.findIndex((row) => row.includes("upper"));
      return at >= 0 && rows[at + 1]?.includes("lower");
    }, 5000),
  );
  await ann.tab.press("Home", "ArrowUp", "End", "Backspace", "Delete");
  ok("arrows, Home, End, Backspace and Delete work in it", await ann.tab.wait(inBox("uppelower"), 5000));
  await ann.tab.press("End", "Control+w");
  ok(
    "Ctrl-W reaches the box from this driver (a real keyboard's closes the tab)",
    await ann.tab.wait((t) => !boxOf(t).includes("uppelower"), 3000),
  );
  await ann.tab.press("Control+c");

  // A narrow page has the phone's window, which covers the box and stays open.
  await ann.tab.page.setViewportSize({ width: 500, height: 800 });
  await ann.tab.press("Alt+e");
  const tiles = `[...document.querySelectorAll("#emoji-overlay.mr-ep-sheet:not([hidden]) .mr-ep-cell")]`;
  await until(() => ann.tab.eval(`${tiles}.length > 20`), 5000);
  const third = await ann.tab.eval(`(() => { const r = ${tiles}[2]?.getBoundingClientRect();
    return r ? { x: r.left + r.width / 2, y: r.top + r.height / 2 } : null; })()`);
  if (third) await ann.tab.page.mouse.click(third.x, third.y);
  ok(
    "a click in the phone's emoji window has the outline and stands in its line of the message",
    !!third &&
      (await until(
        () =>
          ann.tab.eval(`${tiles}[2]?.classList.contains("selected") &&
            document.getElementById("emoji-draft").getBoundingClientRect().height > 20 &&
            document.getElementById("emoji-draft-before").textContent === ${tiles}[2].textContent`),
        5000,
      )),
  );
  await ann.tab.shot("emoji-phone");
  await ann.tab.press("Escape");
  ok(
    "closed, it keeps nothing of the message",
    await until(
      () =>
        ann.tab.eval(`document.getElementById("emoji-overlay").hidden &&
          document.getElementById("emoji-draft").textContent === ""`),
      5000,
    ),
  );
  await ann.tab.page.setViewportSize({ width: 1280, height: 720 });
  await ann.tab.press("Control+c");

  await ann.tab.press("Alt+e");
  const open = await until(() => ann.tab.eval(`!document.getElementById("emoji-overlay").hidden`), 5000);
  await ann.tab.type("cheese");
  await until(
    () => ann.tab.eval(`document.querySelectorAll("#emoji-overlay .mr-ep-cell").length < 20`),
    5000,
  );
  await ann.tab.shot("emoji");
  await ann.tab.press("Enter");
  ok("an emoji comes in with the picker", open && (await ann.tab.wait(inBox("🧀"), 5000)));
  await ann.tab.type(" ratfood");
  ok("and the box has the keys again", await ann.tab.wait((t) => /🧀 *ratfood/.test(boxOf(t)), 5000));
  await ann.tab.press("Enter");
  ok("it arrives", await arrives("🧀 ratfood"));

  const lines = [
    "erste Zeile: äöüß ÄÖÜ €",
    "  second, with two blanks before",
    "",
    "fourth: 日本語 and 👩‍👩‍👧 and é",
  ];
  await onClipboard(ann.context, lines.join("\n"));
  await ann.tab.page.bringToFront();
  await ann.tab.press("Control+v");
  const pasted = await ann.tab.wait(
    (t) => boxOf(t).includes("erste Zeile") && boxOf(t).includes("fourth:"),
    5000,
  );
  ok(
    "Ctrl-V pastes several lines, each on its own",
    pasted &&
      boxOf(pasted)
        .split("\n")
        .filter((row) => /erste|second|fourth/.test(row)).length === 3,
  );
  await ann.tab.shot("paste");
  ok(
    "umlauts, wide characters and blanks as they were",
    pasted &&
      ["äöüß ÄÖÜ €", "  second, with"].every((part) => boxOf(pasted).includes(part)) &&
      squeeze(boxOf(pasted)).includes("日本語"),
  );
  await sleep(1000);
  const early = [];
  for (const { tab } of [ann, bob])
    if (chatOf(await tab.text()).includes("erste Zeile")) early.push(tab.name);
  ok("they are not sent before Enter", early.length === 0, early.join(", "));
  await ann.tab.press("Enter");
  ok(
    "and all of them with it",
    await bob.tab.wait((t) => {
      const rows = chatOf(t).split("\n");
      const at = rows.findLastIndex((row) => row.includes("erste Zeile"));
      return (
        at > 0 &&
        rows
          .slice(at, at + 5)
          .join("")
          .includes("fourth:")
      );
    }, 15000),
  );

  await ann.tab.type("kept words");
  await ann.tab.press("Control+z");
  await ann.tab.type(" and more");
  ok(
    "Ctrl-Z, which the app does not have, takes nothing away and leaves the keys here",
    await ann.tab.wait(inBox("kept words and more"), 5000),
  );
  await ann.tab.press("Control+c");
  ok("Ctrl-C empties the box", await ann.tab.wait((t) => !boxOf(t).includes("kept"), 5000));
};

// A browser with a window on a screen that nobody sees, and a keyboard that is one to it: what is
// pressed goes through the window system and the browser first, not just to the page.
async function realKeyboard(profile, layout) {
  const screen = spawn(
    "Xvfb",
    ["-displayfd", "3", "-screen", "0", "1400x900x24", "-dpi", "96", "-nolisten", "tcp"],
    { stdio: ["ignore", "ignore", "ignore", "pipe"] },
  );
  helpers.add(screen);
  const number = await new Promise((done, fail) => {
    let said = "";
    screen.stdio[3].on("data", (data) => {
      said += data;
      if (said.includes("\n")) done(said.trim());
    });
    screen.once("exit", () => fail(new Error("no virtual screen")));
    setTimeout(() => fail(new Error("the virtual screen does not start")), 20000).unref();
  });
  const onScreen = { DISPLAY: `:${number}`, GDK_BACKEND: "x11", MOZ_ENABLE_WAYLAND: "0" };
  const env = { ...process.env, ...onScreen };
  const xdo = async (...words) => (await command("xdotool", words, { env, timeout: 20000 })).stdout.trim();
  // (No option of the layout before stays.)
  const keyboard = (words) => command("setxkbmap", ["-option", "", ...words.split(" ")], { env });
  let context = null;
  const stop = async () => {
    await context?.close().catch(() => {});
    screen.kill();
    helpers.delete(screen);
  };
  try {
    const options = launchOptions();
    const everyday =
      kind === "chromium" && process.env.CHROMIUM
        ? { executablePath: process.env.CHROMIUM, args: [...options.args, "--ozone-platform=x11"] }
        : {};
    context = await playwright[kind].launchPersistentContext(profile, {
      ...options,
      ...everyday,
      headless: false,
      env: { ...options.env, ...onScreen },
      viewport: null,
    });
    await context.addInitScript(watch);
    await context.addInitScript(() => {
      window.__keys = [];
      addEventListener(
        "keydown",
        (e) => {
          const said = { key: e.key, composing: e.isComposing, taken: null };
          window.__keys.push(said);
          setTimeout(() => (said.taken = e.defaultPrevented), 0);
        },
        true,
      );
    });
    await keyboard(layout);
  } catch (error) {
    await stop();
    throw error;
  }
  // Keys by their X names, one after the other: "dead_acute e".
  const keys = (names, delay = 40) => xdo("key", "--delay", String(delay), ...names.split(" "));
  const type = (text, delay = 40) => xdo("type", "--delay", String(delay), "--", text);
  // The app's newest window gets the keys.
  const toWindow = async () => {
    const found = await xdo("search", "--onlyvisible", "--name", "matrix-rat");
    await xdo("windowfocus", "--sync", found.split("\n").pop());
  };
  // A click at a place of the page, where the pointer is on the screen.
  const click = async (tab, at) => {
    const over = await tab.page.evaluate(() => ({
      x: window.mozInnerScreenX ?? screenX + (outerWidth - innerWidth) / 2,
      y: window.mozInnerScreenY ?? screenY + outerHeight - innerHeight,
      ratio: devicePixelRatio,
    }));
    const [x, y] = [(over.x + at.x) * over.ratio, (over.y + at.y) * over.ratio].map(Math.round);
    await xdo("mousemove", "--sync", String(x), String(y), "click", "1");
    await sleep(200);
  };
  const intoBox = async (tab) => {
    const box = await until(() => tab.find("3 Message", { last: true }), 5000);
    // By way of the messages, so that the page gives its field the focus once more: playwright tells the
    // page that the window has the focus before it has. A field that got it then is not known to the
    // window system's input method, and dead keys lose their accents there.
    await click(tab, { x: box.x, y: box.y - 200 });
    await click(tab, box);
  };
  // The whole screen as a picture, the browser's own windows with it (--shots, with ImageMagick).
  const picture = async (name) => {
    if (shots)
      await command("import", ["-window", "root", join(shots, `${partNow}-${name}.png`)], { env }).catch(
        (e) => info(`no picture of the screen: ${e.message.split("\n")[1] ?? e.message}`),
      );
  };
  return {
    context,
    xdo,
    keyboard,
    keys,
    type,
    toWindow,
    click,
    intoBox,
    picture,
    stop,
  };
}

// 4. Real keys, through the window system: which of the documented ones come to the app.
parts.keys = async () => {
  const one = await account("keys");
  const name = `Keys ${run}`;
  const where = await room(one, name);
  for (let n = 1; n <= 3; n++) await say(one, where, `line ${n}`);
  const real = await realKeyboard(join(work, "keys-profile"), "us");
  const { context, xdo } = real;
  try {
    const tab = new Tab("keys", context.pages()[0] ?? (await context.newPage()));
    tab.page.on("filechooser", () => {}); // Heard, so that the driver keeps the window for a file away.
    await tab.page.goto(pageUrl, { waitUntil: "commit" });
    if (!(await logIn(tab, one)) || !(await openRoom(tab, name))) throw new Error("no login or no room");
    await real.toWindow();
    await real.intoBox(tab);
    const has = () => tab.eval("({ focus: document.hasFocus(), height: innerHeight })");
    const full = (await has()).height;
    const windows = context.pages().length;
    const press = async (key) => {
      await tab.eval("window.__keys.length = 0; true");
      await xdo("key", "--clearmodifiers", key);
      await sleep(200);
      const seen = (await tab.eval("window.__keys")).filter(
        (k) => !/^(Control|Alt|Shift|Meta|AltGraph)$/.test(k.key),
      );
      const now = await has();
      return {
        reached: seen.length > 0,
        taken: seen.some((k) => k.taken),
        keys: seen,
        browser: [
          now.focus ? "" : "the page has no focus",
          now.height === full ? "" : `the page is ${full - now.height} px lower`,
          context.pages().length === windows ? "" : "another window or tab",
        ]
          .filter(Boolean)
          .join(", "),
      };
    };
    // Every documented key, what it is to show (on the grid, or a test in the page), and the keys that put
    // things back. Not among them: Ctrl-N and Ctrl-W, which a browser keeps for itself.
    const shows = (words) => (t) => words.test(t);
    const head = (words) => (t) => words.test(t.split("\n")[0]);
    const KEYS = [
      ["ctrl+k", shows(/type to filter/), "Escape"],
      ["ctrl+p", shows(/Command palette/), "Escape"],
      ["ctrl+f", shows(/╭ Find ─/), "Escape"],
      ["ctrl+b", head(/‹ Rooms/), "ctrl+b"],
      ["F1", shows(/╭ Keys/), "Escape"],
      ["F2", shows(/╭ Settings/), "Escape"],
      ["F3", null],
      ["F4", shows(/Members|members/), "Escape"],
      ["alt+1", null],
      ["alt+2", null],
      ["alt+3", null],
      ["alt+Left", null],
      ["alt+Right", null],
      ["alt+Up", null],
      ["alt+Down", null],
      ["alt+e", "!document.getElementById('emoji-overlay').hidden", "Escape"],
      ["alt+s", null],
      ["alt+o", shows(/● Unread/), "alt+o"],
      ["alt+d", shows(/● People/), "alt+d"],
      ["alt+n", null],
      ["alt+p", null],
      ["alt+u", null],
      ["alt+a", null],
      ["ctrl+Up", null],
      ["ctrl+Down", null],
      ["Tab", null],
      ["shift+Tab", null],
      ["Prior", null],
      ["Next", null],
      ["Escape", null],
    ];
    for (const [key, test, back] of KEYS) {
      const r = await press(key);
      const shown =
        !test ||
        !!(typeof test === "string"
          ? await until(() => tab.eval(test), 3000)
          : await tab.wait(test, 3000, `what ${key} shows`));
      ok(
        `${key} comes to the app${test ? " and does its work" : ""}`,
        r.reached && r.taken && !r.browser && shown,
        r.reached && r.taken && !r.browser && shown
          ? ""
          : `reached ${r.reached}, taken ${r.taken}, shown ${shown} ${r.browser}`,
      );
      if (!shown) await tab.dump(key);
      // (A key that did not switch something on would do so the second time.)
      if (back && (shown || back === "Escape")) await press(back);
      if (r.browser) {
        // Back into the page, whatever the browser opened.
        for (const page of context.pages()) if (page !== tab.page) await page.close().catch(() => {});
        await xdo("key", "Escape");
        await real.intoBox(tab);
      }
    }
    // Keys that have no meaning in a place: they may do nothing, but not call something of the browser's
    // that takes the next ones (Firefox: ' and / open its own search).
    for (const [place, key] of [
      ["the messages", "alt+2"],
      ["the room list", "alt+1"],
    ]) {
      for (const sign of ["apostrophe", "slash"]) {
        await press("alt+3");
        await press(key);
        const r = await press(sign);
        await real.type("zz");
        await sleep(300);
        const after = await has();
        const seen = (await tab.eval("window.__keys")).map((k) => k.key).join("");
        ok(
          `${sign} in ${place} does not take the keys away from the app`,
          r.reached && after.height === full && after.focus && seen.includes("zz"),
          `taken ${r.taken}; keys that came: ${seen}; ${r.browser}`,
        );
        await tab.shot(`${sign}-${key}`);
        await xdo("key", "Escape");
        await sleep(300);
        if (!(await tab.find("3 Message"))) await openRoom(tab, name);
        await real.intoBox(tab);
      }
    }
    await press("alt+3");
    await press("ctrl+c");
    await real.type(`it's a/b "quote" #1`);
    ok("the same signs go into a message", await tab.wait(inBox(`it's a/b "quote" #1`), 5000));
    await press("ctrl+c");

    // A German keyboard.
    await real.keyboard("de");
    await real.keys("adiaeresis odiaeresis udiaeresis Adiaeresis ssharp EuroSign at braceleft backslash");
    ok("umlauts and what AltGr makes come in", await tab.wait(inBox("äöüÄß€@{\\"), 5000));
    await press("ctrl+c");
  } finally {
    await real.stop();
  }
};

// 5. Dead keys: ´ then e. A German keyboard has them, and the international US one, where ' and " are dead too.
parts.accents = async () => {
  const one = await account("accents");
  const name = `Accents ${run}`;
  const where = await room(one, name);
  await say(one, where, "line 1");
  const real = await realKeyboard(join(work, "accents-profile"), "de");
  const { context } = real;
  try {
    const tab = new Tab("accents", context.pages()[0] ?? (await context.newPage()));
    await tab.page.goto(pageUrl, { waitUntil: "commit" });
    if (!(await logIn(tab, one)) || !(await openRoom(tab, name))) throw new Error("no login or no room");
    await real.toWindow();
    await real.intoBox(tab);
    const came = async () =>
      JSON.stringify((await tab.eval("window.__keys")).map((k) => [k.key, k.composing, k.taken]));
    const clean = async () => {
      await real.keys("ctrl+c");
      await sleep(1200);
      await tab.eval("window.__keys.length = 0; true");
    };
    const typed = async (what, words, keys) => {
      await real.keys(keys);
      const there = await tab.wait(inBox(words), 4000);
      const row = (boxOf(await tab.text()).split("\n")[1] ?? "").replace(/[│📎🙂]/gu, "").trim();
      ok(what, there, there ? "" : `the box has ${JSON.stringify(row)}; ${await came()}`);
      await clean();
    };
    await typed("a plain letter comes in, so the keys do reach the box", "h", "h");
    await typed("dead keys make their letters", "hélôà", "h dead_acute e l dead_circumflex o dead_grave a");
    await typed("a dead key and the space bar make the sign itself", "a^b", "a dead_circumflex space b");
    await real.keyboard("de -option compose:menu");
    await typed("the Compose key makes its letters", "né", "n Multi_key apostrophe e");
    await real.keyboard("us -variant intl");
    await typed(
      "international US keyboard: ' and the space bar make an apostrophe",
      "it's",
      "i t dead_acute space s",
    );
    await typed('international US keyboard: " and u make ü', "für", "f dead_diaeresis u r");
    await real.keyboard("de");
    await real.keys("c a f dead_acute e Return");
    ok(
      "a dead key, its letter and Enter right after it: sent with the letter",
      await until(async () => (await history(one, where)).some((e) => e.content?.body === "café"), 5000),
      await came(),
    );

    // The page's own text field shown always (localStorage mr.text_field), after a click into it.
    await tab.eval("localStorage.setItem('mr.text_field', 'always')");
    await tab.page.reload({ waitUntil: "commit" });
    await tab.wait((t) => synced(t) && chatOf(t).includes("line 1"), 60000, "the room after the reload");
    await putAwayOffers(tab, 3000);
    await real.toWindow();
    await real.intoBox(tab);
    await sleep(300);
    await real.keys("dead_circumflex e dead_circumflex space Return", 120);
    ok(
      "with the text field shown always, too",
      await until(async () => (await history(one, where)).some((e) => e.content?.body === "ê^"), 5000),
    );

    // A password with ^ in it, typed at the login on a German keyboard, where that is a dead key.
    // Under another origin, so that it is a login of its own.
    const two = await account("caret", { password: `${run}^x1` });
    const elsewhere = origin.replace("127.0.0.1", "localhost");
    const login = new Tab("caret", await context.newPage());
    await login.page.goto(elsewhere + base, { waitUntil: "commit" });
    await login.wait("Log in to Matrix", 60000);
    await real.toWindow();
    await login.press("End");
    for (let i = 0; i < 40; i++) await login.press("Backspace");
    await login.type(elsewhere);
    await login.press("Tab");
    await login.type(two.user);
    await login.press("Tab");
    const enter = async (sign) => {
      await real.type(run);
      await sign();
      await real.type("x1");
      await sleep(300);
      const dots = ((await login.text()).match(/Password +(•+)/)?.[1] ?? "").length;
      await real.keys("Return");
      const said = await login.wait(
        (t) => synced(t) || t.includes("refused"),
        45000,
        "an answer to the login",
      );
      return { dots, meant: two.password.length, in: !!said && synced(said) };
    };
    const typedIt = await enter(() => real.keys("dead_circumflex space"));
    ok("a password with ^ in it logs in on a German keyboard", typedIt.in, JSON.stringify(typedIt));
    if (!typedIt.in) {
      // Is it the ^ alone? The same again, with only that sign from the driver.
      for (let i = 0; i < 12; i++) await login.press("Backspace");
      const helped = await enter(() => login.type("^"));
      ok("the same with the ^ from the driver does, so it is that sign", helped.in, JSON.stringify(helped));
      if (!helped.in) await login.dump("refused again");
    }
  } finally {
    await real.stop();
  }
};

// 6. The mouse: click, wheel, drag, right click, copying a text, a link.
const lineSeen = (t) => {
  const all = [...chatOf(t).matchAll(/scroll line (\d+)/g)].map((m) => +m[1]);
  return all.length ? [Math.min(...all), Math.max(...all)] : null;
};
// Two new rooms in the list, at rest: `first` over `second`, each with its last message under it. Before that the list
// still moves, and a click goes to whatever is under the mouse then.
const listAtRest = (first, second) => (t) => {
  const rows = t.split("\n").map((row) => row.slice(0, 24));
  const at = (name, line) => rows.findIndex((row, y) => row.includes(name) && rows[y + 1]?.includes(line));
  const above = at(...first);
  return above >= 0 && above < at(...second);
};
parts.mouse = async () => {
  const { one, tab, context } = await seat("ann");
  const long = `Long ${run}`;
  const other = `Other ${run}`;
  const where = await room(one, long);
  for (let n = 1; n <= 80; n++) await say(one, where, `scroll line ${n}`);
  await say(one, where, `a link: ${origin}/beside and *words* after it`);
  const away = await room(one, other);
  await say(one, away, "the other room's line");
  await tab.press("Alt+3");
  const rest = listAtRest([other.slice(0, 11), "You: the other"], [long.slice(0, 10), "You: a link"]);
  await tab.wait(rest, 15000, "the new rooms in the list, the newest on top");
  await tab.click(other.slice(0, 11), { to: 24 });
  ok("a click opens a room", await tab.wait(inChat("the other room's line"), 15000));
  await tab.click(long.slice(0, 10), { to: 24 });
  ok("and another one", await tab.wait(inChat("scroll line 80"), 15000));

  const middle = await tab.find("scroll line 7", { from: 24 });
  const moved = async (what, act) => {
    const from = lineSeen(await tab.text());
    await act();
    const to = await tab.wait(
      (t) => {
        const now = lineSeen(t);
        return now && now[0] !== from[0];
      },
      4000,
      `${what} to move the messages`,
    );
    await sleep(400);
    const now = lineSeen(await tab.text());
    return { from, now, rows: from[0] - now[0], ok: !!to };
  };
  await tab.page.mouse.move(middle.x, middle.y);
  const pixels = await moved("the wheel", () => tab.page.mouse.wheel(0, -120));
  ok(
    "the wheel goes back in the messages",
    pixels.ok && pixels.rows > 0 && pixels.rows <= 12,
    JSON.stringify(pixels),
  );
  const byLine = await moved("the wheel in lines", () =>
    tab.eval(({ x, y }) => {
      document.elementFromPoint(x, y).dispatchEvent(
        new WheelEvent("wheel", {
          deltaY: -3,
          deltaMode: 1,
          clientX: x,
          clientY: y,
          bubbles: true,
          cancelable: true,
        }),
      );
      return true;
    }, middle),
  );
  ok(
    "a wheel that counts in lines, too",
    byLine.ok && byLine.rows > 0 && byLine.rows <= 12,
    JSON.stringify(byLine),
  );
  const down = await moved("the wheel down", async () => {
    for (let i = 0; i < 12; i++) {
      await tab.page.mouse.wheel(0, 240);
      await sleep(30);
    }
  });
  ok("and forward to the newest", down.now?.[1] === 80, JSON.stringify(down));
  // Back again, but over the room list: the way in which the messages could move from here.
  const place = await tab.find("Rooms", { to: 24, row: 3 });
  await tab.page.mouse.move(place.x, place.y + 60);
  for (let i = 0; i < 6; i++) {
    await tab.page.mouse.wheel(0, -240);
    await sleep(30);
  }
  await sleep(500);
  const still = lineSeen(await tab.text());
  ok("over the room list it leaves the messages alone", still?.[1] === 80, JSON.stringify(still));

  // The divider between the list and the chat.
  const edge = await tab.find("╮╭", { row: 0 });
  await tab.page.mouse.move(edge.x, edge.y + 200);
  await tab.page.mouse.down();
  await tab.page.mouse.move(edge.x + edge.w * 4, edge.y + 200, { steps: 4 });
  await tab.page.mouse.move(edge.x + edge.w * 10, edge.y + 200, { steps: 4 });
  await tab.page.mouse.up();
  await sleep(300);
  const wide = await tab.find("╮╭", { row: 0 });
  ok(
    "a drag of the divider makes the list wider",
    wide.column - edge.column >= 8,
    `${edge.column} -> ${wide.column}`,
  );
  await tab.page.mouse.move(wide.x, wide.y + 200);
  await tab.page.mouse.down();
  await tab.page.mouse.move(edge.x, edge.y + 200, { steps: 6 });
  await tab.page.mouse.up();

  await tab.click("scroll line 79", { from: 20, button: "right" });
  const menu = await tab.wait("Copy text", 5000);
  ok("a right click opens the app's menu", menu);
  await tab.shot("menu");
  await tab.click("Copy text");
  await sleep(300);
  const clip = await clipboard(context);
  ok("Copy text puts the message on the clipboard", clip === "scroll line 79", JSON.stringify(clip));
  await tab.page.bringToFront();
  await tab.press("Alt+3", "ArrowUp", "ArrowUp", "c");
  await sleep(300);
  const byKey = await clipboard(context);
  ok("c copies the selected message", byKey === "scroll line 80", JSON.stringify(byKey));
  await tab.page.bringToFront();

  const opened = context.waitForEvent("page", { timeout: 8000 }).catch(() => null);
  await tab.click(`${origin}/beside`, { from: 20 });
  const link = await opened;
  ok(
    "a click on a link opens it in a tab of its own",
    link && link.url().endsWith("/beside"),
    link ? "" : "no tab came",
  );
  await link?.close();
  await tab.page.bringToFront();
};
// What is on the clipboard, read by a paste into a page beside the app.
async function clipboard(context) {
  const beside = await context.newPage();
  await beside.goto(`${origin}/beside`);
  await beside.evaluate(() => document.body.appendChild(document.createElement("textarea")).focus());
  await beside.keyboard.press("Control+v");
  await sleep(150);
  const text = await beside.evaluate(() => document.querySelector("textarea").value);
  await beside.close();
  return text;
}

// 7. The app's own Paste button. Firefox asks with a small "Paste" button of its own at the pointer,
// each time; what comes from another place is on the clipboard, so that it does ask.
parts.paste = async () => {
  const real = await realKeyboard(join(work, "paste-profile"), "us");
  const { context, xdo } = real;
  try {
    await context.addInitScript(() => {
      const clipboard = navigator.clipboard;
      if (!clipboard?.readText) return;
      const read = clipboard.readText.bind(clipboard);
      window.__reads = [];
      clipboard.readText = () => {
        const one = { how: null };
        window.__reads.push(one);
        return read().then(
          (text) => ((one.how = `text ${text.length}`), text),
          (error) => {
            one.how = error.name;
            throw error;
          },
        );
      };
    });
    const tab = new Tab("paste", context.pages()[0] ?? (await context.newPage()));
    await tab.page.goto(pageUrl, { waitUntil: "commit" });
    await tab.wait("Log in to Matrix", 60000);
    const beside = await context.newPage();
    await beside.goto(`${origin.replace("127.0.0.1", "localhost")}/beside`);
    await beside.evaluate(() => {
      const area = document.body.appendChild(document.createElement("textarea"));
      area.value = "from.elsewhere";
      area.focus();
      area.select();
    });
    await beside.keyboard.press("Control+c");
    await beside.close();
    await tab.page.bringToFront();
    await real.toWindow();
    const reads = () => tab.eval("window.__reads");
    const field = await tab.find("Username");
    await real.click(tab, { x: field.x + field.w * 14, y: field.y });
    const button = await until(() => tab.find("Paste text"), 5000);
    ok("the login offers Paste text", button);
    if (!button) return;
    // Refused: the app says so, asks once only, and the keys still come to it.
    await real.click(tab, button);
    const asked = await until(async () => (await reads()).length > 0, 5000);
    ok("Paste text asks the browser for the clipboard", asked);
    await sleep(700);
    info(`the browser asks first: ${(await reads())[0]?.how === null}`);
    await real.picture("asked");
    await xdo("key", "Escape");
    const refused = await until(async () => (await reads())[0]?.how, 5000);
    const said = await tab.wait(
      /clipboard|could not paste|refused|Ctrl-V|paste failed/i,
      5000,
      "a word about the refusal",
    );
    await real.picture("refused");
    info(`refused: ${JSON.stringify(await reads())}; "${word(await tab.text())}"`);
    ok("the browser's no is answered", refused && said);
    await sleep(4000);
    ok(
      "and the app does not ask a second time by itself",
      (await reads()).length === 1,
      `${(await reads()).length} reads`,
    );
    await real.picture("later");
    await real.type("abc");
    ok("the keys still go into the field", await tab.wait(/Username\s+abc/, 4000));
    await real.keys("BackSpace BackSpace BackSpace");
    // Allowed: the text comes in, once. Firefox asks with a button beside the pointer. Chromium asks in a window
    // of its own, where a click would hit by luck only: it has the yes before it asks.
    if (kind === "chromium") await context.grantPermissions(["clipboard-read"], { origin });
    const before = (await reads()).length;
    await real.click(tab, button);
    await until(async () => (await reads()).length > before, 5000);
    await sleep(900);
    await real.picture("asked-again");
    if ((await reads())[before]?.how === null)
      await xdo("mousemove_relative", "--sync", "14", "14", "click", "1");
    const came = await tab.wait("from.elsewhere", 6000);
    ok("the browser's yes brings the text in", came);
    ok("once", came && came.split("from.elsewhere").length === 2, JSON.stringify(await reads()));
    await real.picture("allowed");
  } finally {
    await real.stop();
  }
};

// 8. Pictures. Made by ffmpeg, twice as wide as high, red on the left and blue on the right: a wrong side,
// a squeezed or an empty one shows.
async function picture(name, size, codec) {
  const path = join(work, name);
  const half = `s=${size[0] / 2}x${size[1]}:d=1`;
  const from = `-f lavfi -i color=red:${half} -f lavfi -i color=blue:${half}`;
  const both = "-filter_complex [0][1]hstack,noise=alls=12:allf=t -frames:v 1";
  await command("ffmpeg", [...`-loglevel error -y ${from} ${both}`.split(" "), ...codec, path]);
  return path;
}
// The pictures the page draws over its grid: their size on the screen and a point left and right of the middle.
const pictures = (tab) =>
  tab.page.evaluate(() =>
    [...document.querySelectorAll("#avatars canvas.mr-picture")]
      .filter((c) => c.width > 0 && c.getClientRects().length)
      .map((c) => {
        const r = c.getBoundingClientRect();
        const look = (at) => {
          const d = c
            .getContext("2d")
            .getImageData(Math.floor(c.width * at), Math.floor(c.height / 2), 1, 1).data;
          return d[0] > 150 && d[2] < 110 ? "red" : d[2] > 150 && d[0] < 110 ? "blue" : [...d].join(",");
        };
        return {
          x: r.x,
          y: r.y,
          w: r.width,
          h: r.height,
          ratio: r.width / r.height,
          left: look(0.25),
          right: look(0.75),
          viewer: c.classList.contains("mr-picture-viewer"),
        };
      }),
  );
const right = (p) => p && p.left === "red" && p.right === "blue" && Math.abs(p.ratio - 2) < 0.12;
// What the page gives its workers and gets from them.
function watchWorkers() {
  const Real = window.Worker;
  window.__workers = [];
  window.Worker = new Proxy(Real, {
    construct(Kind, args) {
      const worker = new Kind(...args);
      const one = { script: String(args[0]).split("/").pop(), asked: 0, said: [] };
      window.__workers.push(one);
      const post = worker.postMessage.bind(worker);
      worker.postMessage = (...message) => {
        one.asked++;
        return post(...message);
      };
      worker.addEventListener("message", (e) => one.said.push(e.data?.status));
      worker.addEventListener("error", () => one.said.push("error event"));
      return worker;
    },
  });
}
parts.pictures = async () => {
  const { ann, bob } = await talk();
  const jpeg = await picture("photo-of-ann.jpg", [2400, 1200], ["-q:v", "3"]);
  const webp = await picture("web-picture.webp", [1600, 800], ["-c:v", "libwebp", "-quality", "80"]);
  const png = await picture("drawing.png", [1200, 600], []);
  const face = await picture("face.png", [400, 200], []);
  // Not encrypted: what the server has can be looked at.
  let where = null;
  const together = async (name) => {
    where = await room(ann.one, name, { members: [bob.one] });
    for (const { tab } of [ann, bob])
      if (!(await openRoom(tab, name))) throw new Error(`${tab.name} is not in the room`);
  };
  await together(`Pics ${run}`);
  await ann.tab.page.evaluate(watchWorkers);
  const sent = (what) =>
    until(async () => (await history(ann.one, where)).find((e) => e.content?.body === what), 20000);
  const load = async (uri) => {
    const [server, id] = uri.replace("mxc://", "").split("/");
    const res = await fetch(`${origin}/_matrix/client/v1/media/download/${server}/${id}`, {
      headers: { authorization: `Bearer ${ann.one.token}` },
    });
    return Buffer.from(await res.arrayBuffer());
  };
  const kindOf = (bytes) =>
    bytes.subarray(0, 3).equals(Buffer.from([0xff, 0xd8, 0xff]))
      ? "image/jpeg"
      : bytes.subarray(1, 4).toString() === "PNG"
        ? "image/png"
        : bytes.subarray(8, 12).toString() === "WEBP"
          ? "image/webp"
          : "?";
  const newest = async (tab, many) =>
    until(async () => {
      const all = (await pictures(tab)).filter((p) => !p.viewer);
      return all.length >= many && right(all.at(-1)) ? all.at(-1) : null;
    }, 20000);
  const waits = (what) =>
    ann.tab.wait(
      (t) => boxOf(t).includes(what) || chatOf(t).split("\n").slice(-6).join("").includes(what),
      10000,
      `${what} waits to be sent`,
    );
  // What stands there instead of a picture that is not shown: how many pictures there are, what its row says, and what
  // the pages were answered for it (`from`: from this question on, where nobody can read its addresses). No addresses.
  const pages = new Map();
  for (const { tab } of [ann, bob]) pages.set(`Bearer ${(await kept(tab)).token}`, tab.name);
  const answers = (event, from) => {
    const end = (uri) => uri?.split("/").pop();
    const [file, small] = [end(event?.content?.url), end(event?.content?.info?.thumbnail_url)];
    const about = site.asked.slice(from).filter((ask) => {
      const media = ask.method === "GET" && /\/media\/(v3\/)?(thumbnail|download)\//.test(ask.path);
      return media && (!file || [file, small].includes(end(ask.path)));
    });
    return about.map((ask) => {
      const what = ask.path.includes("/thumbnail/") ? "preview" : end(ask.path) === small ? "small version" : "file";
      const came = `${ask.status ?? "no answer"} ${ask.type ?? "without a type"}, ${ask.bytes ?? 0} bytes`;
      return `${pages.get(ask.by) ?? "another"}: ${what} ${came}${ask.ended ? "" : ", not to its end"}`;
    });
  };
  const whatStands = async (tab, event, from = 0) => {
    const all = (await pictures(tab)).filter((p) => !p.viewer);
    const file = event?.content?.body ?? ".jpg";
    const row = chatOf(await tab.text())
      .split("\n")
      .findLast((l) => l.includes(file));
    return JSON.stringify({
      pictures: all.length,
      newest: all.at(-1),
      row: row?.trim(),
      answers: answers(event, from),
    });
  };
  const shows = async (what, tab, event, from) => {
    const picture = await newest(tab, many);
    ok(what, picture, picture ? JSON.stringify(picture) : await whatStands(tab, event, from));
  };
  let many = 0;
  const goes = async (how, file, type) => {
    many++;
    await ann.tab.press("Enter");
    const event = await sent(file);
    const about = event?.content?.info ?? {};
    ok(
      `${how}: sent as a picture, with its size`,
      event?.content?.msgtype === "m.image" && about.w === about.h * 2 && about.mimetype === type,
      JSON.stringify({ type: event?.content?.msgtype, ...about, thumbnail_url: undefined }),
    );
    await shows(`${how}: the other side shows it, right way round and not squeezed`, bob.tab, event);
    await shows(`${how}: and so does the sender`, ann.tab, event);
    return event;
  };

  // The file button.
  const asks = ann.tab.page.waitForEvent("filechooser", { timeout: 8000 }).catch(() => null);
  await ann.tab.click("📎", { last: true });
  const chooser = await asks;
  if (ok("the file button opens the browser's file window", chooser)) {
    await chooser.setFiles(jpeg);
    ok("the picture waits in the message box", await waits("photo-of-ann.jpg"));
    const event = await goes("file button, JPEG", "photo-of-ann.jpg", "image/jpeg");
    const small = event?.content?.info?.thumbnail_info;
    const bytes = event?.content?.info?.thumbnail_url ? await load(event.content.info.thumbnail_url) : null;
    ok(
      "its small version is a smaller picture of the same shape, of the kind it says",
      bytes &&
        small.w < 2400 &&
        Math.abs(small.w / small.h - 2) < 0.05 &&
        kindOf(bytes) === small.mimetype &&
        bytes.length === small.size,
      bytes
        ? `${small.w}x${small.h} ${small.mimetype}, really ${kindOf(bytes)}, ${bytes.length} bytes`
        : "none was sent",
    );
  }

  // Pasted, by the browser's own paste key.
  const bytes = (await readFile(png)).toString("base64");
  const beside = await ann.context.newPage();
  await beside.goto(`${origin}/beside`);
  const copied = await beside.evaluate(async (data) => {
    document.body.appendChild(document.createElement("button")).focus();
    try {
      const blob = await (await fetch(`data:image/png;base64,${data}`)).blob();
      await navigator.clipboard.write([new ClipboardItem({ "image/png": blob })]);
      return "yes";
    } catch (error) {
      return String(error);
    }
  }, bytes);
  await beside.close();
  await ann.tab.page.bringToFront();
  if (copied !== "yes") notRun("a pasted picture", `the driver cannot copy one: ${copied}`);
  else {
    await toBox(ann.tab);
    await ann.tab.press("Control+v");
    await sleep(1500);
    const event =
      (many++,
      await ann.tab.press("Enter"),
      await until(async () => {
        const last = (await history(ann.one, where)).find((e) => e.type === "m.room.message");
        return last?.content?.msgtype === "m.image" && last.content.body !== "photo-of-ann.jpg" ? last : null;
      }, 20000));
    ok(
      "a pasted picture is sent as one",
      event?.content?.info?.w === 1200 && event.content.info.h === 600,
      JSON.stringify(event?.content?.info ?? null),
    );
    await shows("and shown on the other side", bob.tab, event);
  }

  // Dropped. The drop itself is made up here: no driver can drag a file in from outside.
  const drop = async (path, type) => {
    const data = (await readFile(path)).toString("base64");
    const at = await ann.tab.find("3 Message");
    await ann.tab.page.evaluate(
      async ({ data, name, type, x, y }) => {
        const carried = new DataTransfer();
        carried.items.add(new File([Uint8Array.from(atob(data), (c) => c.charCodeAt(0))], name, { type }));
        const target = document.elementFromPoint(x, y);
        for (const kind of ["dragenter", "dragover", "drop"])
          target.dispatchEvent(
            new DragEvent(kind, {
              dataTransfer: carried,
              bubbles: true,
              cancelable: true,
              clientX: x,
              clientY: y,
            }),
          );
      },
      { data, name: path.split("/").pop(), type, x: at.x, y: at.y },
    );
  };
  await toBox(ann.tab);
  await drop(webp, "image/webp");
  if (ok("a dropped picture waits in the message box", await waits("web-picture.webp")))
    await goes("dropped, WebP", "web-picture.webp", "image/webp");
  const worked = (await ann.tab.eval("window.__workers")).filter((w) => /encode/.test(w.script));
  ok(
    "the small versions were made in the worker, each of them",
    worked.length > 0 &&
      worked.every((w) => w.asked === w.said.length && w.said.every((status) => status === "ok")),
    JSON.stringify(worked),
  );
  await bob.tab.shot("chat");

  // The viewer.
  const shown = (await pictures(bob.tab)).filter((p) => !p.viewer).at(-1);
  if (ok("the newest picture still stands in the chat", shown)) {
    await bob.tab.page.mouse.click(shown.x + shown.w / 2, shown.y + shown.h / 2);
    const large = await until(async () => (await pictures(bob.tab)).find((p) => p.viewer && right(p)), 15000);
    ok("a click on it opens the viewer, larger", large && large.w > shown.w * 1.5, JSON.stringify(large));
    await bob.tab.shot("viewer");
    await bob.tab.press("Escape");
    ok("Escape closes it", await until(async () => !(await pictures(bob.tab)).some((p) => p.viewer), 5000));
  }

  // A preview that came compressed has fewer bytes than its answer says, and is whole. One that came without a byte, as
  // servers answer while they make it for someone else, is none: the picture comes another way, and the preview is
  // asked for again the next time.
  const name = `Previews ${run}`;
  await together(name);
  many = 0;
  const reader = `Bearer ${(await kept(bob.tab)).token}`;
  const preview = (ask) =>
    ask.method === "GET" &&
    /\/thumbnail\/.*method=scale/.test(ask.url) &&
    ask.headers.authorization === reader;
  let last = null;
  // What Bob is answered: the compressed one and nothing else, or the empty one and then what is shown instead.
  for (const [how, title, answered] of [
    ["packed", "a compressed preview", /^bob: preview 200 image\/\w+, [1-9]\d* bytes$/],
    [
      "nothing",
      "a preview without a byte",
      /^bob: preview 200 image\/jpeg, 0 bytes; bob: (small version|file) 200 image\/\w+, [1-9]\d* bytes$/,
    ],
  ]) {
    const file = `${how}.jpg`;
    await copyFile(jpeg, join(work, file));
    await toBox(ann.tab);
    await drop(join(work, file), "image/jpeg");
    if (!ok(`${title}: the picture waits to be sent`, await waits(file))) continue;
    const instead = { which: preview, how, seen: 0 };
    site.instead = instead;
    try {
      last = await goes(title, file, "image/jpeg");
    } finally {
      site.instead = null;
    }
    const his = answers(last).filter((said) => said.startsWith("bob: "));
    ok(`${title}: that is what was answered`, instead.seen === 1 && answered.test(his.join("; ")), his.join("; "));
  }
  const from = site.asked.length;
  await bob.tab.page.reload({ waitUntil: "commit" });
  await bob.tab.wait(synced, 60000);
  await putAwayOffers(bob.tab, 3000);
  await openRoom(bob.tab, name);
  await shows("after a reload the picture whose preview was empty is shown again", bob.tab, last, from);
  const again = answers(last, from).some((said) => /^bob: preview 200 image\/\w+, \d{4,} bytes$/.test(said));
  ok("and its preview was asked for again", again, answers(last, from).join("; "));

  // In an encrypted room.
  for (const { tab } of [ann, bob]) await openRoom(tab, talkRoom.name);
  await toBox(ann.tab);
  await drop(jpeg, "image/jpeg");
  await waits("photo-of-ann.jpg");
  const since = site.asked.length;
  many = 1;
  await ann.tab.press("Enter");
  await shows("a picture in an encrypted room is shown on the other side", bob.tab, null, since);

  // A profile picture, set in the app and seen by the other.
  const face64 = await api(
    "POST",
    "media/v3/upload?filename=face.png",
    ann.one.token,
    await readFile(face),
    "image/png",
  );
  const uri = need("the picture", face64).content_uri;
  need(
    "the profile picture",
    await api("PUT", `client/v3/profile/${encodeURIComponent(ann.one.id)}/avatar_url`, ann.one.token, {
      avatar_url: uri,
    }),
  );
  const faces = (tab) =>
    tab.page.evaluate(() =>
      [...document.querySelectorAll("#avatars .mr-avatar-img")]
        .filter((i) => i.complete && i.naturalWidth > 0 && i.getClientRects().length)
        .map((i) => ({ w: i.naturalWidth, h: i.naturalHeight, x: Math.round(i.getBoundingClientRect().x) })),
    );
  await ann.tab.type("a line with a face");
  await ann.tab.press("Enter");
  ok(
    "a profile picture is shown on the other side",
    await until(async () => (await faces(bob.tab)).length > 0, 20000),
    JSON.stringify(await faces(bob.tab)),
  );
  await bob.tab.shot("face");
};

// 9. A large file, a video, sounds.
// What plays, how it ends, and what the page made to be played.
function watchSounds() {
  const log = (window.__sound = { plays: 0, ended: 0, error: null, el: null, made: [] });
  const play = HTMLMediaElement.prototype.play;
  HTMLMediaElement.prototype.play = function () {
    log.plays++;
    if (log.el !== this && (this.tagName === "AUDIO" || !document.contains(this))) {
      log.el = this;
      this.addEventListener("ended", () => log.ended++);
      this.addEventListener("error", () => (log.error = this.error?.message ?? "?"));
    }
    return play.call(this);
  };
  const make = URL.createObjectURL;
  URL.createObjectURL = function (from) {
    log.made.push([from?.type ?? "", from?.size ?? 0]);
    return make.call(URL, from);
  };
}
const film = (tab) =>
  tab.page.evaluate(() => {
    const p = document.getElementById("video-player");
    const o = document.getElementById("video-overlay");
    return (
      p && {
        shown: o && !o.hidden,
        ready: p.readyState,
        at: p.currentTime,
        length: p.duration,
        w: p.videoWidth,
        h: p.videoHeight,
        paused: p.paused,
        src: !!p.getAttribute("src"),
        says: document.getElementById("video-message")?.innerText?.trim() || "",
      }
    );
  });
parts.media = async () => {
  const { one, tab, context } = await seat("ann");
  const make = async (name, words) => {
    const path = join(work, name);
    await command("ffmpeg", [...`-loglevel error -y ${words}`.split(" "), path], { maxBuffer: 1e7 });
    return readFile(path);
  };
  const moving = "-f lavfi -i testsrc2=s=640x360:r=25:d=12 -f lavfi -i sine=f=440:d=12";
  const vp9 = "-c:v libvpx-vp9 -deadline realtime -cpu-used 8 -b:v 600k -c:a libopus";
  const h264 = "-c:v libx264 -preset ultrafast -pix_fmt yuv420p -c:a aac -movflags +faststart";
  const webm = await make("clip.webm", `${moving} ${vp9}`);
  const mp4 = await make("clip.mp4", `${moving} ${h264}`);
  const voice = await make("voice.ogg", "-f lavfi -i sine=f=330:d=4 -ac 1 -c:a libopus");
  const m4a = await make("voice.m4a", "-f lavfi -i sine=f=330:d=4 -ac 1 -c:a aac");
  const big = randomBytes(50_000_000);
  const name = `Media ${run}`;
  const where = await room(one, name);
  const spoken = {
    more: {
      "org.matrix.msc3245.voice": {},
      "org.matrix.msc1767.audio": { duration: 4000, waveform: Array(40).fill(300) },
    },
  };
  await post(one, where, "ff-large.bin", big, "m.file", { mimetype: "application/octet-stream" });
  await post(one, where, "ff-clip.webm", webm, "m.video", {
    mimetype: "video/webm",
    w: 640,
    h: 360,
    duration: 12000,
  });
  await post(one, where, "ff-clip.mp4", mp4, "m.video", {
    mimetype: "video/mp4",
    w: 640,
    h: 360,
    duration: 12000,
  });
  await tab.page.evaluate(watchSounds);
  if (!(await openRoom(tab, name))) throw new Error("the room does not open");
  ok("the files are listed", await tab.wait(inChat("ff-clip.mp4"), 15000));
  await tab.shot("files");

  // Saved, twice: the second time it may come out of what is kept.
  const save = async (file, bytes, ms = 90000) => {
    const comes = tab.page.waitForEvent("download", { timeout: ms }).catch(() => null);
    const from = Date.now();
    await tab.click(file, { from: 24 });
    await sleep(150);
    await tab.press("s");
    const got = await comes;
    const path = got && (await got.path().catch(() => null));
    return {
      took: Date.now() - from,
      name: got?.suggestedFilename(),
      same:
        !!path &&
        createHash("sha256")
          .update(await readFile(path))
          .digest("hex") === createHash("sha256").update(bytes).digest("hex"),
    };
  };
  for (const time of ["", " again"]) {
    const saved = await save("ff-large.bin", big);
    ok(
      `50 MB are saved${time}, byte for byte, by their name`,
      saved.same && saved.name === "ff-large.bin",
      JSON.stringify(saved),
    );
    await tab.press("Alt+3");
  }

  // Videos.
  const plays = async (file) => {
    await tab.click(file, { from: 24 });
    let at = await until(async () => {
      const now = await film(tab);
      return now?.shown && now.at > 0.4 ? now : null;
    }, 20000);
    if (!at) {
      info(`${file}: ${JSON.stringify(await film(tab))}`);
      if ((await film(tab))?.shown === false) {
        await tab.press("o");
        at = await until(async () => {
          const now = await film(tab);
          return now?.shown && now.at > 0.4 ? now : null;
        }, 15000);
      }
    }
    await tab.shot(file.replace(".", "-"));
    return at;
  };
  const video = async (file) => {
    const at = await plays(file);
    ok(
      `${file}: plays in the page`,
      at && at.w === 640 && at.h === 360,
      JSON.stringify(at ?? (await film(tab))),
    );
    if (at) {
      const sought = await tab.page.evaluate(
        () =>
          new Promise((done) => {
            const p = document.getElementById("video-player");
            const stop = setTimeout(() => done(null), 8000);
            p.addEventListener(
              "seeked",
              () => {
                clearTimeout(stop);
                done(p.currentTime);
              },
              { once: true },
            );
            p.currentTime = 9;
          }),
      );
      ok(`${file}: goes to another place`, sought !== null && Math.abs(sought - 9) < 1, String(sought));
      ok(
        `${file}: and plays on from there`,
        await until(async () => (await film(tab)).at > 9.4, 6000),
        JSON.stringify(await film(tab)),
      );
    }
    await tab.press("Escape");
    ok(
      `${file}: Escape closes it and lets go of it`,
      await until(async () => {
        const now = await film(tab);
        return !now.shown && !now.src;
      }, 5000),
      JSON.stringify(await film(tab)),
    );
    await tab.press("Alt+3");
    await tab.type("after");
    ok(`${file}: the keys are the app's again`, await tab.wait(inBox("after"), 3000));
    await tab.press("Control+c");
  };
  await video("ff-clip.webm");
  const can = await tab.page.evaluate(() => {
    const v = document.createElement("video");
    return {
      mp4: v.canPlayType('video/mp4; codecs="avc1.42E01E"'),
      ogg: v.canPlayType('audio/ogg; codecs="opus"'),
      m4a: v.canPlayType('audio/mp4; codecs="mp4a.40.2"'),
    };
  });
  info(`this browser says: H.264 "${can.mp4}", Ogg/Opus "${can.ogg}", AAC "${can.m4a}"`);
  if (can.mp4) await video("ff-clip.mp4");
  else {
    await tab.click("ff-clip.mp4", { from: 24 });
    const word = await tab.wait(
      /could not play|cannot play|can't play|Download original|not supported/i,
      6000,
      "a word about the video",
    );
    ok(
      "ff-clip.mp4: this browser cannot play it, and the app says so",
      word || (await film(tab)).says,
      JSON.stringify([
        word && word.split("\n").pop().trim().slice(0, 90),
        (await film(tab)).shown,
        (await film(tab)).says,
      ]),
    );
    await tab.shot("no-h264");
    await tab.press("Escape", "Alt+3");
  }

  // Sounds.
  const sound = async (file, bytes, type) => {
    await post(one, where, file, bytes, "m.audio", { mimetype: type, duration: 4000 }, spoken);
    await sleep(1500);
    const before = await tab.eval("({ plays: __sound.plays, ended: __sound.ended })");
    await tab.press("Alt+3", "ArrowUp", "x");
    const at = await until(
      () =>
        tab.eval(
          `__sound.plays > ${before.plays} && __sound.el && !__sound.el.paused && __sound.el.currentTime > 0.5 && { at: __sound.el.currentTime, length: __sound.el.duration }`,
        ),
      10000,
    );
    ok(
      `${file}: a voice message plays`,
      at,
      JSON.stringify(
        at ||
          (await tab.eval(
            "({ plays: __sound.plays, error: __sound.error, at: __sound.el?.currentTime, ready: __sound.el?.readyState, paused: __sound.el?.paused, made: __sound.made.slice(-2) })",
          )),
      ),
    );
    await tab.shot("voice");
    if (!at) await tab.dump("voice");
    else
      ok(
        `${file}: and comes to its end`,
        await until(async () => (await tab.eval("__sound.ended")) > before.ended, 9000),
      );
    await tab.press("Alt+3");
  };
  await sound("ff-voice.ogg", voice, "audio/ogg");
  await sound("ff-voice.m4a", m4a, "audio/mp4");
};

// 10. A voice message recorded here, with a microphone that hums. Firefox writes Ogg itself, Chromium WebM; what goes out
// is to be Ogg/Opus.
parts.record = async () => {
  const { one, tab } = await seat("ann");
  const name = `Voice ${run}`;
  const where = await room(one, name);
  if (!(await openRoom(tab, name))) throw new Error("the room does not open");
  await tab.press("Control+p");
  await tab.type("record voice messages");
  await tab.wait("Record voice messages", 5000);
  await tab.press("Enter");
  ok(
    "recording can be switched on",
    await tab.wait("recording enabled", 5000),
    (await tab.text()).split("\n").pop().trim().slice(0, 80),
  );
  info(
    `this browser records: ${JSON.stringify(await tab.eval("['audio/webm;codecs=opus','audio/ogg;codecs=opus'].filter((t) => MediaRecorder.isTypeSupported(t))"))}`,
  );
  await tab.press("Alt+3", "Alt+m");
  const runs = await tab.wait((t) => /0:0[2-9]/.test(boxOf(t) + bottom(t)), 15000, "the recording to run");
  ok("Alt-M records", runs);
  await tab.shot("recording");
  await sleep(1500);
  ok("and it goes on until it is ended", /● 0:0\d/.test(boxOf(await tab.text())));
  await tab.press("Alt+m");
  const ended = await tab.wait(
    (t) => /Voice message · 0:0\d/.test(boxOf(t)) && !/● 0:0\d/.test(boxOf(t)),
    8000,
    "the recording to wait in the box",
  );
  ok("Alt-M again ends it, and it waits in the message box", ended);
  await sleep(1500);
  await tab.shot("recorded");
  ok("nothing is sent by itself", !(await history(one, where)).some((e) => e.type === "m.room.message"));
  await tab.press("Enter");
  const event = await until(
    async () => (await history(one, where)).find((e) => e.content?.msgtype === "m.audio"),
    20000,
  );
  const about = event?.content?.info ?? {};
  ok(
    "Enter sends it as a voice message",
    event &&
      event.content["org.matrix.msc3245.voice"] &&
      /audio\/ogg/.test(about.mimetype) &&
      about.duration > 2000,
    JSON.stringify(about),
  );
  if (!event) {
    await tab.dump("nothing sent");
    return;
  }
  const [server, id] = event.content.url.replace("mxc://", "").split("/");
  const res = await fetch(`${origin}/_matrix/client/v1/media/download/${server}/${id}`, {
    headers: { authorization: `Bearer ${one.token}` },
  });
  const path = join(work, "recorded.ogg");
  writeFileSync(path, Buffer.from(await res.arrayBuffer()));
  const probe = JSON.parse(
    (await command("ffprobe", ["-v", "error", "-show_format", "-show_streams", "-of", "json", path]))
      .stdout || "{}",
  );
  const loud = (
    await command("ffmpeg", ["-hide_banner", "-i", path, "-af", "volumedetect", "-f", "null", "-"])
  ).stderr;
  const [seconds, level] = [+probe.format?.duration, +(loud.match(/mean_volume: (-?[\d.]+)/)?.[1] ?? -99)];
  ok(
    "it is Ogg with Opus, as long as it says, and not silent",
    probe.format?.format_name === "ogg" &&
      probe.streams?.[0]?.codec_name === "opus" &&
      Math.abs(seconds * 1000 - about.duration) < 400 &&
      level > -50,
    JSON.stringify({
      format: probe.format?.format_name,
      codec: probe.streams?.[0]?.codec_name,
      seconds,
      says: about.duration,
      level,
    }),
  );
};

// 11. Two tabs of one browser: the session goes over and back, ten times, in an encrypted room, and a message each time.
const ELSEWHERE = "open in another tab";
parts.tabs = async () => {
  const bob = await seat("bob");
  const one = await account("tabs");
  const name = `Tabs ${run}`;
  await room(one, name, { encrypted: true, members: [bob.one] });
  const context = await newContext();
  const first = await openTab(context, "tab 1");
  if (!(await logIn(first, one)) || !(await openRoom(first, name))) throw new Error("no login or no room");
  if (!(await openRoom(bob.tab, name))) throw new Error("bob is not in the room");
  const second = await openTab(context, "tab 2");
  const offered = await until(async () => {
    const o = await second.overlay();
    return o.shown && o.text.includes(ELSEWHERE) ? o : null;
  }, 30000);
  ok(
    "a second tab says that the app is open elsewhere, and offers to use it here",
    offered && offered.buttons.includes("Use here"),
    JSON.stringify(offered && offered.buttons),
  );
  let [runs, waits] = [first, second];
  const took = [];
  const go = async (n, { reload = false } = {}) => {
    const from = Date.now();
    // The new tab is asked; the tab that was left goes on with the one tap on its Reload.
    const { buttons } = await waits.overlay();
    await waits.pressOverlay(buttons.includes("Use here") ? "Use here" : "Reload");
    if (reload) {
      await sleep(150);
      await waits.reloadWhileLoading();
      await until(async () => {
        const o = await waits.overlay();
        if (o.buttons.includes("Use here")) {
          await waits.pressOverlay("Use here").catch(() => {});
          return true;
        }
        return synced(await waits.text());
      }, 20000);
    }
    const there = await waits.wait(
      (t) => synced(t) && t.split("\n")[0].includes(name),
      40000,
      "the room in the other tab",
    );
    took.push(Date.now() - from);
    const stopped = await until(async () => {
      const o = await runs.overlay();
      return o.shown ? o : null;
    }, 15000);
    if (!there || !stopped) {
      ok(
        `time ${n}: goes over`,
        false,
        JSON.stringify({ there: !!there, stopped, waits: await waits.overlay() }),
      );
      await waits.dump(`time ${n}`);
      return false;
    }
    await waits.page.bringToFront();
    await putAwayOffers(waits);
    await waits.press("Alt+3");
    await waits.type(`message ${n} of the tabs`);
    await waits.press("Enter");
    const came = await bob.tab.wait(inChat(`message ${n} of the tabs`), 20000);
    if (!came) {
      ok(`time ${n}: its message is read on the other side`, false);
      await waits.dump(`time ${n}`);
      await bob.tab.dump(`time ${n}`);
      return false;
    }
    if (n === 1) {
      ok(
        "the tab that was left says so and shows nothing of the chats",
        /another tab/.test(stopped.text) && !chatOf(await runs.text()).includes("message"),
        JSON.stringify([stopped.text.slice(0, 120), stopped.buttons]),
      );
    }
    if (!stopped.buttons.includes("Reload")) {
      ok(`time ${n}: the left tab offers to go on in it`, false, JSON.stringify(stopped.buttons));
      return false;
    }
    [runs, waits] = [waits, runs];
    return true;
  };
  let done = 0;
  for (let n = 1; n <= 10; n++) {
    if (!(await go(n))) break;
    done++;
  }
  ok(
    "ten times over and back, with one tap each, and each time a message that is read on the other side",
    done === 10,
    `${done} times; ms until the room was there: ${took.join(", ")}`,
  );
  if (done < 10) return;
  ok("a reload in the middle of it does no harm", await go(11, { reload: true }), `${took.at(-1)} ms`);
  const chat = await bob.tab.text();
  ok(
    "no message is unreadable, none came twice",
    !/nable to decrypt|not decrypt/i.test(chat) &&
      (chatOf(chat).match(/message 11 of the tabs/g) ?? []).length === 1,
  );

  // The running tab does not answer for 25 seconds, like one that sleeps.
  const asleep = runs.page
    .evaluate(() => {
      const end = Date.now() + 25000;
      while (Date.now() < end);
      return true;
    })
    .catch(() => null);
  await sleep(300);
  const alive = await Promise.race([waits.eval("1 + 1"), sleep(3000).then(() => null)]);
  if (alive !== 2)
    notRun(
      "a tab that sleeps while the other wants the session",
      "both tabs run in one process here, so both stand still",
    );
  else {
    const from = Date.now();
    await waits.pressOverlay("Reload");
    await sleep(2000);
    info(`after 2 s: ${JSON.stringify(await waits.overlay())}`);
    const offer = await until(async () => {
      const o = await waits.overlay();
      return o.buttons.some((b) => /Retry/.test(b)) ? o : null;
    }, 16000);
    const over = synced(await waits.text());
    ok(
      "a sleeping tab: the other one takes over or says so within its 12 seconds",
      offer || over,
      `${Date.now() - from} ms, ${JSON.stringify(offer && [offer.text.slice(0, 160), offer.buttons])}`,
    );
    await asleep;
    if (offer) {
      await waits.pressOverlay("Retry");
    }
    ok(
      "and has the session once that one is awake",
      await waits.wait((t) => synced(t) && t.split("\n")[0].includes(name), 30000),
    );
    await putAwayOffers(waits);
    await waits.press("Alt+3");
    await waits.type("after the sleep");
    await waits.press("Enter");
    ok("its message is read on the other side", await bob.tab.wait(inChat("after the sleep"), 20000));
    ok(
      "the one that slept has stopped",
      await until(async () => (await runs.overlay()).shown, 10000),
      JSON.stringify((await runs.overlay()).text.slice(0, 100)),
    );
  }
};

// 12. Without a network, and with a server that is away: in each of the ways one can be.
const AWAY = /offline|no answer|connecting…|sync error/;
const word = (t) => t.split("\n").pop().trim().split(/ {3,}/)[0].slice(0, 60);
// What both parts about it need: a room that is not encrypted, so that the check can write there
// past the page, and the ways to go away, to come back and to see that all goes on.
async function awayFrom(called) {
  const { ann, bob } = await talk();
  const { tab, context } = ann;
  await tab.wait(synced, 20000);
  const back = async (what, restore, text) => {
    const from = Date.now();
    await restore();
    const there = await tab.wait(
      (t) => synced(t) && chatOf(t).includes(text),
      90000,
      `what came meanwhile (${what})`,
    );
    ok(`${what}: back again, with what was written meanwhile`, there, `${Date.now() - from} ms`);
    return there;
  };
  const away = async (what, ms, leave, seconds) => {
    const from = Date.now();
    await leave();
    const said = await tab.wait((t) => AWAY.test(bottom(t)), ms, `the status line to say so (${what})`);
    ok(
      `${what}: the status line says so`,
      said,
      said ? `"${word(said)}" after ${Date.now() - from} ms` : `"${word(await tab.text())}"`,
    );
    await say(bob.one, plain, `written while ${what}`);
    const words = new Set();
    while (Date.now() - from < seconds * 1000) {
      await sleep(1000);
      words.add(word(await tab.text()));
    }
    info(`${what}, for ${seconds} s: ${[...words].join(" | ")}`);
  };
  const goesOn = async () => {
    await toBox(tab);
    await tab.type("and all goes on");
    await tab.press("Enter");
    ok(
      "and all goes on",
      await until(
        async () => (await history(ann.one, plain)).some((e) => e.content?.body === "and all goes on"),
        15000,
      ),
    );
  };
  const name = `${called} ${run}`;
  const plain = await room(ann.one, name, { members: [bob.one] });
  if (!(await openRoom(tab, name))) throw new Error("the room does not open");
  return { ann, tab, context, name, plain, away, back, goesOn };
}
parts.offline = async () => {
  const { ann, tab, context, name, plain, away, back, goesOn } = await awayFrom("Away");
  try {
    await away("no network", 45000, () => network(context, false), 10);
    await toBox(tab);
    await tab.type("written without a network");
    await tab.press("Enter");
    await sleep(1500);
    ok(
      "a message written without a network stands in the chat",
      chatOf(await tab.text()).includes("written without a network"),
    );
    await tab.shot("no-network");
    // The page loaded again without a network: from what the service worker kept. (The page that was there
    // shows the same, so it has to be another one. And the browser's own cache can open the app for a
    // while, too, so the service worker has to be the one in charge of it.)
    await tab.eval("window.__beforeReload = true");
    const loaded = await tab.page.reload({ waitUntil: "commit", timeout: 15000 }).then(
      () => "yes",
      (e) => e.message.split("\n")[0],
    );
    const kept = await tab.wait(
      (t) => chatOf(t).includes("created the room") || chatOf(t).includes("written"),
      30000,
      "the kept room",
    );
    const other = await tab.eval("window.__beforeReload === undefined").catch(() => false);
    const worker = await tab.eval("!!navigator.serviceWorker.controller").catch(() => false);
    ok(
      "loaded again without a network, the app opens and shows the room",
      loaded === "yes" && other && worker && kept && kept.split("\n")[0].includes(name),
      `loaded: ${loaded}, another page: ${other}, by the service worker: ${worker}, ${kept ? word(kept) : "no room"}`,
    );
    await tab.shot("no-network-reload");
    if (await back("no network", () => network(context, true), "written while no network")) {
      const once = await until(async () => {
        const all = (await history(ann.one, plain)).filter(
          (e) => e.content?.body === "written without a network",
        );
        return all.length ? all.length : null;
      }, 30000);
      await sleep(3000);
      const many = (await history(ann.one, plain)).filter(
        (e) => e.content?.body === "written without a network",
      ).length;
      ok("the message written without one is sent, once", once && many === 1, `${many} times on the server`);
      if (many !== 1) await tab.dump("after the network came back");
    }
  } finally {
    await network(context, true);
  }
  await away("the server is gone", 45000, () => serverIs("gone"), 15);
  await back("the server is gone", () => serverIs("well"), "written while the server is gone");
  await goesOn();
};
parts.away = async () => {
  const { away, back, goesOn } = await awayFrom("Silent");
  await away(
    "the server answers with an error",
    45000,
    () => {
      serverIs("bad");
      site.cutEnded = Date.now();
      for (const socket of site.open) socket.destroy();
    },
    5,
  );
  await back(
    "the server answers with an error",
    () => serverIs("well"),
    "written while the server answers with an error",
  );
  await away(
    "the server is silent",
    110000,
    () => {
      serverIs("silent");
    },
    0,
  );
  await back(
    "the server is silent",
    () => {
      serverIs("well");
    },
    "written while the server is silent",
  );
  await goesOn();
};

// 13. What is begun and not sent.
parts.drafts = async () => {
  const bob = await seat("bob");
  const one = await account("drafts");
  const name = `Drafts ${run}`;
  const where = await room(one, name);
  await say(one, where, "a line of the room");
  const context = await newContext();
  const tab = await openTab(context, "drafts");
  if (!(await logIn(tab, one)) || !(await openRoom(tab, name))) throw new Error("no login or no room");
  await toBox(tab);
  const again = async () => {
    await tab.page.reload({ waitUntil: "commit" });
  };
  const boxHas =
    (...words) =>
    (t) => {
      const box = boxOf(t);
      let at = -1;
      return words.every((one) => {
        const next = box.indexOf(one, at + 1);
        const well = next > at;
        at = next;
        return well;
      });
    };
  const nothingSent = async () =>
    (await history(one, where)).filter((e) => e.type === "m.room.message").length === 1;
  tab.page.on("dialog", (dialog) => {
    info(`the browser asks (${dialog.type()})`);
    dialog.accept().catch(() => {});
  });
  await tab.type("a draft with a first line");
  await tab.press("Shift+Enter");
  await tab.type("and a second line");
  await sleep(3000);
  await again();
  ok(
    "a draft is there again after a reload, both lines",
    await tab.wait(boxHas("a draft with a first line", "and a second line"), 30000),
  );
  await tab.type(" and more");
  await sleep(100);
  await again();
  ok(
    "what was typed a moment before the reload, too",
    await tab.wait(boxHas("a draft with a first line", "and a second line and more"), 30000),
    boxOf(await tab.text())
      .split("\n")
      .slice(1, 4)
      .join("/")
      .replace(/[│─\s]+/g, " ")
      .trim(),
  );

  // The store is busy as the page goes, and has not taken the draft by then: another write holds it
  // (as `HOLD` in `smoke/drafts-left.mjs`).
  await tab.type(" and the last words");
  await tab.wait(boxHas("and the last words"), 5000);
  const held = await tab.page.evaluate(async (ms) => {
    for (const { name } of await indexedDB.databases()) {
      const db = await new Promise((done) => {
        const request = indexedDB.open(name);
        request.onsuccess = () => done(request.result);
        request.onerror = () => done(null);
      });
      if (!db) continue;
      db.onversionchange = () => db.close();
      if (![...db.objectStoreNames].includes("kv")) {
        db.close();
        continue;
      }
      return new Promise((done) => {
        const until = performance.now() + ms;
        const store = db.transaction(["kv"], "readwrite").objectStore("kv");
        const again = () => {
          if (performance.now() < until) store.get("-").onsuccess = again;
        };
        store.get("-").onsuccess = () => {
          done(true);
          again();
        };
      });
    }
    return false;
  }, 1500);
  await again();
  const last = await tab.wait(boxHas("a draft with a first line", "and more and the last words"), 30000);
  ok("what was typed while the store was busy, too", held && last, `held ${held}`);
  const emptied = await until(
    () => tab.page.evaluate(() => localStorage.getItem("mr.pending_drafts") === null),
    15000,
  );
  ok("and nothing is left beside the store once that has it", emptied);

  // Typed as soon as the box can take a key, again and again: the draft may come after it.
  let late = 0;
  let wrong = 0;
  for (let i = 1; i <= 6; i++) {
    await tab.press("Alt+3", "Control+c");
    await sleep(300);
    await tab.type(`stored ${i}`);
    await sleep(2500);
    await again();
    await until(
      async () => {
        const t = await tab.text().catch(() => "");
        return t.split("\n")[0].includes(name) && /3 Message/.test(t);
      },
      30000,
      10,
    );
    const before = boxOf(await tab.text()).includes(`stored ${i}`);
    await tab.type(` early ${i}`);
    if (!before) late++;
    const both = await tab.wait(
      (t) => boxOf(t).includes(`stored ${i}`) && boxOf(t).includes(`early ${i}`),
      15000,
    );
    if (!both) {
      wrong++;
      await tab.dump(`draft ${i}`);
    }
  }
  ok(
    "a draft and what was typed before it came are both there, six times",
    wrong === 0,
    `${late} times typed before the draft was there, ${wrong} wrong`,
  );
  ok("and nothing of it was sent", await nothingSent());
  await tab.press("Alt+3", "Control+c");
  await sleep(3000);

  // Typed while the server makes a new chat.
  const had = need("the rooms", await api("GET", "client/v3/joined_rooms", one.token)).joined_rooms;
  site.slow = { path: /\/createRoom$/, ms: 4000, seen: 0 };
  let asked, opened;
  try {
    await tab.press("Control+p");
    await tab.type("Start a direct chat");
    await tab.wait("Start a direct chat", 5000);
    await sleep(300);
    await tab.press("Enter");
    ok("the window for a new chat opens", await tab.wait("User ID", 8000));
    await tab.type(bob.one.id);
    await tab.press("Enter");
    asked = await until(() => site.slow.seen > 0, 10000);
    await tab.type("typed while the chat is made");
    await sleep(700);
    await tab.shot("chat-in-the-making");
    info(`meanwhile the screen shows it: ${(await tab.text()).includes("typed while the chat is made")}`);
    opened = await tab.wait(
      (t) => !t.includes("Start a direct chat") && boxOf(t).includes("typed while the chat is made"),
      30000,
      "the new chat with the text",
    );
  } finally {
    site.slow = null;
  }
  ok(
    "what is typed while a new chat is made stands in that chat's message box",
    asked && opened,
    `asked ${asked}`,
  );
  if (!opened) await tab.dump("new chat");
  const made = await until(
    async () =>
      need("the rooms", await api("GET", "client/v3/joined_rooms", one.token)).joined_rooms.find(
        (id) => !had.includes(id),
      ),
    15000,
  );
  const texts = async () =>
    (await history(one, made)).filter((e) => /^m\.room\.(message|encrypted)$/.test(e.type)).length;
  ok("and nothing was sent by itself", made && (await texts()) === 0);
  await sleep(1500); // For a second an Enter still belongs to the window that was there before.
  await tab.press("Enter");
  const went = await until(async () => (await texts()) === 1, 15000);
  await sleep(1500);
  const all = await texts();
  ok("Enter sends it, once", went && all === 1, `${all} on the server`);
  if (all !== 1) {
    await tab.dump("after Enter");
    info(JSON.stringify((await history(one, made)).map((e) => e.type)));
  }
};

// 14. The end of a login: logged out by the user, ended by the server, and in again.
const flat = (t) => t.replace(/[│╭╮╰╯─]/g, " ").replace(/\s+/g, " ");
// The offer of a first login: a new recovery key, said on the screen once.
async function newRecoveryKey(tab, one) {
  if (!(await tab.wait("Set up recovery", 30000))) return null;
  await sleep(1000);
  await tab.press("Enter");
  let t = await tab.wait(/Your recovery key|account password/, 30000);
  if (t && !t.includes("Your recovery key")) {
    await sleep(900);
    await tab.type(one.password);
    await tab.press("Enter");
    t = await tab.wait("Your recovery key", 30000);
  }
  const key = t && /\b(Es[1-9A-HJ-NP-Za-km-z]{2}(?:\s+[1-9A-HJ-NP-Za-km-z]{4}){11})\b/.exec(flat(t))?.[1];
  if (!key) {
    await tab.dump("no recovery key");
    return null;
  }
  secrets.add(key);
  await sleep(1300);
  await tab.click("I've saved it");
  await tab.gone("Your recovery key", 10000);
  await sleep(1000);
  await tab.press("Escape");
  return key;
}
const kept = (tab) =>
  tab.page.evaluate(async () => {
    const json = (key) => {
      try {
        return JSON.parse(localStorage.getItem(key));
      } catch (e) {
        return null;
      }
    };
    const names = (await indexedDB.databases()).map((d) => d.name).filter((n) => n.startsWith("mr-"));
    const aside = [];
    for (let n = 1; n <= 20; n++) {
      const r = json(`mr.previous.${n}.session`);
      if (r)
        aside.push({
          n,
          store: r.store,
          key: localStorage.getItem(`mr.previous.${n}.passphrase`) !== null,
          at: r.set_aside_at ?? null,
          dbs: names.filter((d) => r.store && d.startsWith(r.store)).length,
        });
    }
    const running = json("mr.session");
    return {
      running: running?.store ?? null,
      token: running?.tokens?.access ?? null,
      passphrase: localStorage.getItem("mr.passphrase") !== null,
      aside,
      dbs: names.length,
      ofRunning: names.filter((d) => running?.store && d.startsWith(running.store)).length,
    };
  });
const short = (k) =>
  JSON.stringify({
    running: !!k.running,
    passphrase: k.passphrase,
    databases: k.dbs,
    ofRunning: k.ofRunning,
    aside: k.aside.map((a) => ({ n: a.n, key: a.key, databases: a.dbs, dated: a.at !== null })),
  });
parts.logout = async () => {
  const bob = await seat("bob");
  const one = await account("logout");
  const name = `Logout ${run}`;
  await room(one, name, { encrypted: true, members: [bob.one] });
  const context = await newContext();
  const tab = await openTab(context, "logout");
  if (!(await logIn(tab, one, { offers: 0 }))) throw new Error("no login");
  const key = await newRecoveryKey(tab, one);
  if (!ok("a first login makes a recovery key", key)) return;
  await putAwayOffers(tab, 2000);
  if (!(await openRoom(tab, name)) || !(await openRoom(bob.tab, name)))
    throw new Error("the room does not open");
  await toBox(bob.tab);
  await bob.tab.type("written before the logout");
  await bob.tab.press("Enter");
  ok("an encrypted message arrives", await tab.wait(inChat("written before the logout"), 20000));
  await sleep(4000); // Its key goes into the backup.

  // The palette opens the settings at "Log out". There one Enter asks and the next one does
  // it: no other key is pressed, since most of them move in that list.
  const logOut = async () => {
    await tab.press("Control+p");
    if (!(await tab.wait("Command palette", 5000))) return null;
    await tab.type("log out");
    await sleep(400);
    await tab.press("Enter");
    if (!(await tab.wait("╭ Settings", 5000))) return null;
    await sleep(800); // For a moment an Enter still belongs to the palette that was there before.
    await tab.press("Enter");
    const asks = await tab.wait("Enter again logs out", 5000);
    await tab.shot("logout-asks");
    if (!asks) return null;
    await tab.press("Enter");
    return asks.match(/Enter again logs out[^│]*/)[0].trim();
  };
  info(`before: ${short(await kept(tab))}`);
  const asked = await logOut();
  ok("Log out asks first", asked, asked ?? "");
  const out = asked && (await tab.wait("Log in to Matrix", 30000));
  ok("Log out leads to the login window", out);
  if (!out) {
    await tab.dump("log out");
    return;
  }
  const after = await until(async () => {
    const k = await kept(tab).catch(() => null);
    return k && !k.running && !k.passphrase && k.dbs === 0 ? k : null;
  }, 15000);
  ok("and nothing of the login is left in the browser", after, short(await kept(tab)));
  ok(
    "the server has ended it",
    await until(
      async () => need("the sessions", await api("GET", "client/v3/devices", one.token)).devices.length === 1,
      5000,
    ),
  );

  // In again, a new device: the recovery key opens what was written before.
  if (!(await logIn(tab, one, { offers: 0 }))) {
    ok("log in again", false);
    return;
  }
  ok("logged in again, the app asks for the recovery key", await tab.wait("Unlock encrypted history", 30000));
  await tab.shot("unlock");
  await sleep(1000);
  await tab.type(key.replace(/\s+/g, " "));
  await sleep(300);
  await tab.press("Enter");
  ok("the window goes with the right key", await tab.gone("Unlock encrypted history", 30000));
  await sleep(1500);
  await putAwayOffers(tab, 2000);
  if (!(await openRoom(tab, name))) await tab.dump("the room after the login");
  ok("what was written before can be read", await tab.wait(inChat("written before the logout"), 45000));

  // The server ends the login (as "sign out" from another device does), twice; in again each time.
  const ended = [];
  for (let n = 1; n <= 2; n++) {
    const now = await kept(tab);
    ended.push(now.running);
    need("the end", await api("POST", "client/v3/logout", now.token, {}));
    const said = await tab.wait("Log in to Matrix", 45000);
    if (
      !ok(
        `time ${n}: when the server ends the login, the app asks to log in`,
        said,
        said
          ? flat(said)
              .match(/Log in to Matrix.{0,200}/)[0]
              .replace(/_+/g, "_")
          : "",
      )
    ) {
      await tab.dump("ended");
      return;
    }
    await sleep(2000); // What is typed as a window opens by itself was meant for the one before, and goes nowhere until a pause.
    if (n === 1) await tab.shot("ended");
    if (!(await logIn(tab, one, { offers: 0 }))) {
      ok(`time ${n}: in again`, false);
      return;
    }
    await sleep(3000);
    await putAwayOffers(tab, 3000);
    const k = await kept(tab);
    ok(
      `time ${n}: in again, and the ended login is set aside with its key and stores`,
      k.running !== ended.at(-1) && k.aside.some((a) => a.store === ended.at(-1) && a.key && a.dbs > 0),
      short(k),
    );
  }
  // Both are made old: the older one goes, the newest stays.
  await tab.page.evaluate((stores) => {
    for (let n = 1; n <= 20; n++) {
      const at = `mr.previous.${n}.session`;
      const r = JSON.parse(localStorage.getItem(at));
      if (!r) continue;
      r.set_aside_at = Math.floor(Date.now() / 1000) - (r.store === stores[0] ? 50 : 40) * 86400;
      localStorage.setItem(at, JSON.stringify(r));
    }
  }, ended);
  const start = async () => {
    await tab.page.reload({ waitUntil: "commit" });
    await tab.wait(synced, 60000);
    await sleep(4000);
    await putAwayOffers(tab, 2000);
  };
  await start();
  await start();
  const last = await kept(tab);
  ok(
    "old logins: after two starts the older one is gone, the newest stays with its key and stores",
    last.aside.length === 1 &&
      last.aside[0].store === ended[1] &&
      last.aside[0].key &&
      last.aside[0].dbs > 0 &&
      last.dbs === last.ofRunning + last.aside[0].dbs,
    short(last),
  );
};

// 15. Two browsers of one account check each other with emoji.
// Two browsers of one new account, the second not verified yet, brought to where both show the emoji.
// `check` is `ok`, or for a part that needs this only as its beginning, something that throws.
async function comparing(name, check = ok) {
  const one = await account(name);
  const first = await openTab(await newContext(), `${name}, browser 1`);
  if (!(await logIn(first, one, { offers: 0 })) || !(await newRecoveryKey(first, one)))
    throw new Error("the first login does not stand");
  await putAwayOffers(first, 2000);
  const second = await openTab(await newContext(), `${name}, browser 2`);
  if (!(await logIn(second, one, { offers: 0 }))) throw new Error("the second login does not stand");
  check(
    "a second browser is asked for the recovery key",
    await second.wait("Unlock encrypted history", 30000),
  );
  check(
    "and stands as not verified",
    /unverified device/.test(bottom(await second.text())),
    word(await second.text()),
  );
  await sleep(1000);
  await second.press("Escape");
  await sleep(800);
  await second.press("Control+p");
  await second.type("verify device");
  await sleep(400);
  await second.press("Enter");
  check("it asks the others", await second.wait("Waiting for one of your other devices", 15000));
  // "A device that has just logged in can take a minute to become known to the others: if nothing shows up there, ask again."
  const from = Date.now();
  let asks = 1;
  let shows = await until(async () => (await first.text()).includes("asks this one to"), 25000);
  while (!shows && asks < 3) {
    asks++;
    info(`nothing after ${Date.now() - from} ms, asked again`);
    await second.click("Ask again");
    shows = await until(async () => (await first.text()).includes("asks this one to"), 25000);
  }
  check("the first browser is asked", shows, `${asks} times asked, after ${Date.now() - from} ms`);
  await sleep(1500);
  if (!shows) {
    await first.dump("not asked");
    return null;
  }
  await first.click("Accept");
  // Either side may have to begin the comparison.
  const compare = (tab) =>
    until(
      async () => {
        const t = await tab.text();
        if (t.includes("They match")) return true;
        if (t.includes("Compare emoji")) {
          await sleep(1200);
          await tab.click("Compare emoji", { wait: 500 });
        }
        return false;
      },
      40000,
      300,
    );
  const both = await Promise.all([compare(first), compare(second)]);
  if (!check("both sides show emoji to compare", both[0] && both[1], JSON.stringify(both))) {
    await first.dump("compare");
    await second.dump("compare");
    return null;
  }
  return { first, second };
}
parts.verify = async () => {
  const pair = await comparing("verify");
  if (!pair) return;
  const { first, second } = pair;
  const names = async (tab) =>
    (
      flat(await tab.text())
        .match(/ompare with[\s\S]*?(?=If so|They match)/)?.[0]
        .match(/[A-Z][a-z]+(?: [a-z]+)?/g) ?? []
    ).slice(-7);
  const [here, there] = [await names(first), await names(second)];
  ok(
    "the same seven on both",
    here.length === 7 && here.join() === there.join(),
    `${here.length} and ${there.length}, the same: ${here.join() === there.join()}`,
  );
  await first.shot("emoji");
  await sleep(1300);
  // The one that is verified already says it first, as somebody does who begins there. Both at once is
  // the part `together`.
  await first.click("They match", { last: true });
  await first.gone("They match", 5000);
  await sleep(1500);
  await second.click("They match", { last: true });
  const end = (tab) =>
    tab.wait(
      (t) =>
        /verified/i.test(t) &&
        !t.includes("They match") &&
        !t.includes("Waiting for") &&
        !/unverified/.test(bottom(t)),
      40000,
      "a good end",
    );
  const ends = await Promise.all([end(first), end(second)]);
  ok(
    "both sides end well",
    ends[0] && ends[1],
    ends
      .map(
        (t) =>
          t &&
          flat(t)
            .match(/[^.]{0,60}verified[^.]{0,40}/i)?.[0]
            .trim(),
      )
      .join(" | "),
  );
  if (!ends[0] || !ends[1]) {
    await first.dump("the end");
    await second.dump("the end");
  }
  await sleep(2500);
  for (const tab of [first, second]) {
    await tab.press("Escape");
    await sleep(400);
  }
  const verified = (t) =>
    !/unverified|not set up|keys missing/.test(bottom(t)) && !t.includes("Unlock encrypted history");
  ok(
    "the new browser stands as verified",
    await second.wait(verified, 10000, "no word about an unverified device"),
    word(await second.text()),
  );
  await second.page.reload({ waitUntil: "commit" });
  await second.wait(synced, 60000);
  // For some seconds, so that nothing comes up a moment later either.
  let after = "";
  for (let i = 0; i < 20 && !after; i++) {
    await sleep(500);
    const t = await second.text();
    if (!verified(t)) after = t;
  }
  if (!ok("and after a reload", !after, after && word(after))) await second.dump("after the reload");
};

// "They match" is said in the new browser first while its `mac` is held back in `site.slow`,
// then in the old browser so that the new one sends its `done` before its own `mac` reaches
// the old one: the old one has to take the `done` once more, sign the new one at once, and the
// new one has to ask again for keys that it asked for too early. Three pairs: in Firefox a
// single one can get its keys by luck, even if the app does none of this.
parts.together = async () => {
  const must = (what, pass) => {
    if (!pass) throw new Error(`not reached: ${what}`);
    return pass;
  };
  // (All of them come to an end, so that none goes on beside the next part when another one fails.)
  const begun = await Promise.allSettled(
    ["together1", "together2", "together3"].map((name) => comparing(name, must)),
  );
  for (const one of begun) if (one.status === "rejected") throw one.reason;
  const pairs = begun.map((one) => one.value);
  await sleep(1500);
  for (const pair of pairs) {
    pair.by = `Bearer ${(await kept(pair.second)).token}`;
    const firstAt = await pair.first.find("They match", { last: true });
    const secondAt = await pair.second.find("They match", { last: true });
    pair.pressFirst = () => pair.first.page.mouse.click(firstAt.x, firstAt.y);
    pair.pressSecond = () => pair.second.page.mouse.click(secondAt.x, secondAt.y);
  }
  const step = (name) => new RegExp(`/sendToDevice/m\\.key\\.verification\\.${name}/`);
  site.asked.length = 0;
  const slow = {
    path: step("mac"),
    seen: 0,
    who: (ask) => pairs.some((p) => p.by === ask.headers.authorization),
    wait: async (ask) => {
      const by = ask.headers.authorization;
      // Hold each new browser's `mac` until its own `done` has reached and been answered by
      // the homeserver (plus 200 ms so `done` arrives ahead of `mac`), bounded at 10 s.
      const hit = await until(
        () =>
          site.slow !== slow ||
          site.asked.some((e) => e.by === by && step("done").test(e.path) && e.done !== undefined),
        10000,
        20,
      );
      if (hit && site.slow === slow) await sleep(200);
    },
  };
  site.slow = slow;
  let from = Date.now();
  try {
    // Click the new browsers first and wait until their `mac` requests are parked in `site.slow`
    // before clicking the old ones. Otherwise an old browser's `mac` can arrive before the new
    // browser's `Sas::confirm()` runs, making the SDK send `[mac, done]` sequentially in one loop
    // (where holding `mac` would block `done` instead of letting `done` overtake `mac`).
    await Promise.all(pairs.map((pair) => pair.pressSecond()));
    await until(() => slow.seen >= pairs.length, 15000, 20);
    from = Date.now();
    await Promise.all(pairs.map((pair) => pair.pressFirst()));
    // Until the keys were asked for a second time, should the first time have been too early.
    const stands = (t) =>
      /verified/i.test(t) && !/unverified/.test(bottom(t)) && !/Not verified yet|Waiting for/.test(t);
    const ends = await Promise.all(
      pairs.map(async ({ second }) =>
        (await second.wait(stands, 15000, "a good end")) ? Date.now() - from : null,
      ),
    );
    const forwarded = (by, name) =>
      site.asked.find((ask) => ask.by === by && step(name).test(ask.path))?.sent;
    const early = pairs.filter(({ by }) => {
      const done = forwarded(by, "done");
      const mac = forwarded(by, "mac");
      return Number.isFinite(done) && Number.isFinite(mac) && done < mac;
    }).length;
    ok(
      "the new ones' `done` goes ahead of their `mac`",
      early === pairs.length,
      `${early} of ${pairs.length}`,
    );
    ok("each new browser is verified soon", ends.every(Boolean), `after ${ends.join(", ")} ms`);
  } finally {
    site.slow = null;
  }
  await sleep(Math.max(0, 25000 - (Date.now() - from)));
  const left = await Promise.all(
    pairs.map(async ({ second }) => {
      await second.page.reload({ waitUntil: "commit" });
      await second.wait(synced, 60000);
      for (let i = 0; i < 20; i++) {
        await sleep(500);
        const t = await second.text();
        if (/unverified|not set up|keys missing/.test(bottom(t))) return word(t);
        if (t.includes("Unlock encrypted history")) return "asks for the recovery key";
      }
      return "";
    }),
  );
  if (!ok("and has its keys, also after a reload", !left.some(Boolean), left.filter(Boolean).join(" | ")))
    for (const [i, { first, second }] of pairs.entries())
      if (left[i]) {
        await first.dump("the old one of a pair without keys");
        await second.dump("the new one of a pair without keys");
      }
};

// --- The run ---

// What a browser writes about answers that are as they should be.
function knownError(line) {
  if (line.level !== "error") return false;
  // The question whether the account's server offers push: no web server stands behind the test server's name.
  // (Firefox names the address in the text, Chromium beside it.)
  const push = "https://localhost/.well-known/matrix/client";
  if (line.url === push || line.text.includes(push)) return true;
  // The check loaded the tab again in the middle of loading it: the file that the service worker was
  // handing over is reported, or half a file whose hash is not the whole one's. A page that is really
  // broken does not come up, and the step fails.
  if (
    line.duringReload &&
    /"(?:Failed to load .* A ServiceWorker intercepted the request|None of the .* hashes in the integrity attribute match)/.test(
      line.text,
    )
  )
    return true;
  // Homeserver requests only (never the page's own files or app console.error lines).
  if (pathOf(line.url) === "" || ownFile(line.url)) return false;
  // The homeserver's word for what an account has not (yet).
  if (/status of 40[14]\b/.test(line.text)) return true;
  // Intentional network/socket cuts (`offline`: setOffline / serverIs("gone"), or sockets dropped entering `bad`).
  if (
    line.duringCut &&
    /net::ERR_(?:INTERNET_DISCONNECTED|EMPTY_RESPONSE|CONNECTION_RESET|CONNECTION_CLOSED)\b/.test(line.text)
  )
    return true;
  // Intentional 502 responses (`away`: serverIs("bad")).
  if (line.duringBad && /status of 502\b/.test(line.text)) return true;
  return false;
}
// What a part may leave behind, however it ended: an answer held back, a browser without a network, and
// contexts that are no seat's. A part need not close its own.
async function tidy() {
  const now = Date.now();
  if (isCut()) site.cutEnded = now;
  if (isBad()) site.badEnded = now;
  site.server = site.all = "well";
  site.slow = null;
  const stay = new Set([...seats.values()].map((one) => one.context));
  await Promise.all(
    [...contexts].map((context) =>
      stay.has(context)
        ? context.setOffline(false).catch(() => {})
        : Promise.race([context.close().catch(() => {}), sleep(30000)]),
    ),
  );
}
await new Promise((up, down) => {
  web.once("error", down);
  web.listen(sitePort, "127.0.0.1", up);
});
process.on("SIGTERM", () => process.exit(143));
process.on("SIGINT", () => process.exit(130));
process.on("exit", () => {
  for (const program of helpers) program.kill();
  rmSync(work, { recursive: true, force: true });
});
const unknown = asked.filter((name) => !parts[name]);
if (unknown.length) {
  console.error(`no such part: ${unknown.join(", ")}; there are ${Object.keys(parts).join(", ")}`);
  process.exit(2);
}
for (const name of asked.length ? asked : Object.keys(parts)) {
  partNow = name;
  const from = Date.now();
  try {
    await parts[name]();
  } catch (error) {
    ok(
      "the part runs to its end",
      false,
      String(error?.stack ?? error)
        .split("\n")
        .slice(0, 3)
        .join(" "),
    );
    for (const { tab } of seats.values()) await tab.dump("as the part broke off").catch(() => {});
  } finally {
    await tidy();
  }
  info(`took ${((Date.now() - from) / 1000).toFixed(0)} s`);
}
partNow = "console";
const loud = consoleLines.filter((line) => line.level === "exception" || /panic/i.test(line.text));
ok(
  "no exception and no panic in any page",
  loud.length === 0,
  loud
    .slice(0, 5)
    .map((line) => `${line.part}/${line.tab}: ${line.text}`)
    .join(" | "),
);
const formatConsoleError = (line) => {
  const where = pathOf(line.url) || line.url;
  return `${line.part}/${line.tab}: ${line.text} ${where && !line.text.includes(where) ? where : ""}`.trim();
};
const errors = consoleLines.filter((line) => line.level === "error" && !knownError(line));
ok(
  "no unexpected error on the console in any page",
  errors.length === 0,
  errors.slice(0, 5).map(formatConsoleError).join(" | "),
);
if (errors.length > 5) for (const line of errors) info(`unexpected error ${formatConsoleError(line)}`);
const told = [...secrets].filter((value) => consoleLines.some((line) => line.text.includes(value)));
ok("no password and no token on the console", told.length === 0, `${secrets.size} looked for`);
if (wholeConsole)
  for (const line of consoleLines)
    console.log(
      `   ${line.part}/${line.tab} ${((line.at - began) / 1000).toFixed(1)} ${line.level}: ${hide(line.text)}`,
    );
partNow = "end";
for (const { context } of seats.values()) await context.close().catch(() => {});
await shared?.close().catch(() => {});
let left = 0;
for (const one of accounts) if (!(await deactivate(one).catch(() => false))) left += 1;
ok("the run's accounts are deactivated", left === 0, `${accounts.length - left} of ${accounts.length}`);
const failed = results.filter((one) => one.pass === false);
const skipped = results.filter((one) => one.pass === null).length;
for (const one of failed) console.log(`FAILED ${one.part}: ${one.what}`);
console.log(
  `${results.length - failed.length - skipped} passed, ${failed.length} failed, ${skipped} not run (${kind}, ${clock()})`,
);
process.exit(failed.length ? 1 : 0);
