// Plays the worker's scenarios (engine/src/worker_scenarios.rs) in a headless Chromium of its
// own; check/scenarios.sh builds them, starts this and says how.
//
// Each round has a new browser with an empty profile (on the disk, as a user's is: a private
// window keeps its databases in memory) and two new accounts (registration token `devtoken`, or
// MATRIX_RAT_TEST_REG_TOKEN), which are deactivated after it. The browser is driven over its
// debugging protocol, as by smoke.mjs, but through a pipe: that needs no port, and no WebSocket,
// which Node 18 does not have.
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import http from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";

const SCENARIOS = ["joins-a-lively-room"];
// More than any scenario takes, the start of the browser included.
const LONGEST = 180000;

const usage = (why) => {
  console.error(`scenarios.mjs: ${why}`);
  console.error("usage: scenarios.mjs <built> <homeserver port> [--only name,name] [--rounds n] [--port n]");
  process.exit(2);
};
const number = (what, raw, most) => {
  if (!/^\d+$/.test(raw ?? "") || Number(raw) < 1 || Number(raw) > most) usage(`${what} is a number`);
  return Number(raw);
};
let rounds = 1;
let sitePort = 8691;
let names = SCENARIOS;
const positional = [];
const argv = process.argv.slice(2);
while (argv.length) {
  const arg = argv.shift();
  if (arg === "--rounds") rounds = number(arg, argv.shift(), 100);
  else if (arg === "--port") sitePort = number(arg, argv.shift(), 65535);
  else if (arg === "--only") names = (argv.shift() ?? "").split(",").filter(Boolean);
  else if (arg.startsWith("-")) usage(`unknown option ${arg}`);
  else positional.push(arg);
}
if (positional.length !== 2) usage("expected <built> and <homeserver port>");
const wrong = names.find((name) => !SCENARIOS.includes(name));
if (wrong !== undefined || !names.length) usage(`the scenarios are ${SCENARIOS.join(", ")}`);
const built = positional[0];
const serverPort = number("the homeserver port", positional[1], 65535);

// --- The homeserver, asked directly ---

async function api(path, token, body) {
  const answer = await fetch(`http://127.0.0.1:${serverPort}/_matrix/client/v3/${path}`, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...(token && { Authorization: `Bearer ${token}` }) },
    signal: AbortSignal.timeout(60000),
    body: JSON.stringify(body),
  });
  return { status: answer.status, json: await answer.json().catch(() => null) };
}
// Asks again with what the server wants to have proved.
async function proving(path, token, body, auth) {
  const first = await api(path, token, body);
  if (first.status !== 401 || !first.json?.session) return first;
  return api(path, token, { ...body, auth: { ...auth, session: first.json.session } });
}
async function account(name) {
  const username = `scene-${name}-${randomBytes(5).toString("hex")}`;
  const password = `pw-${randomBytes(12).toString("hex")}`;
  const made = await proving("register", null, { username, password }, {
    type: "m.login.registration_token",
    token: process.env.MATRIX_RAT_TEST_REG_TOKEN || "devtoken",
  });
  if (made.status >= 300) throw new Error(`no account: the server said ${made.status}`);
  return { id: made.json.user_id, password, token: made.json.access_token };
}
async function deactivate({ id, password, token }) {
  const auth = { type: "m.login.password", identifier: { type: "m.id.user", user: id }, password };
  const gone = await proving("account/deactivate", token, {}, auth);
  if (gone.status >= 300) console.log(`   an account is left: the server said ${gone.status}`);
}

// --- The page's server: the module and its page, and the homeserver behind them ---

const PAGE = '<!doctype html><title>scenarios</title><script type="module" src="/scenario.js"></script>';
const SCRIPT = `
import init, { play_worker_scenario } from "/built/worker_scenarios.js";
globalThis.ready = init().then(() => play_worker_scenario);
`;
const FILES = {
  "/": ["text/html; charset=utf-8", () => PAGE],
  "/scenario.js": ["text/javascript", () => SCRIPT],
  "/built/worker_scenarios.js": ["text/javascript", () => readFileSync(join(built, "worker_scenarios.js"))],
  "/built/worker_scenarios_bg.wasm": [
    "application/wasm",
    () => readFileSync(join(built, "worker_scenarios_bg.wasm")),
  ],
};
// As the app's page has it, but for the homeserver, which is at the page's own address here.
const origin = `http://127.0.0.1:${sitePort}`;
const CSP = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'";
// What must not come out: who plays, and what the page logs in with.
const secrets = new Set();

const site = http.createServer((ask, answer) => {
  const path = ask.url.split("?")[0];
  const token = /^Bearer (.+)$/.exec(ask.headers.authorization ?? "")?.[1];
  if (token) secrets.add(token);
  if (path.startsWith("/_matrix/") || path.startsWith("/.well-known/")) {
    const headers = { ...ask.headers, host: `127.0.0.1:${serverPort}` };
    const to = { host: "127.0.0.1", port: serverPort, path: ask.url, method: ask.method, headers };
    const on = http.request(to, (said) => {
      answer.writeHead(said.statusCode, said.headers);
      said.pipe(answer);
    });
    on.on("error", () => answer.destroy());
    answer.on("close", () => on.destroy());
    ask.pipe(on);
    return;
  }
  const file = FILES[path];
  if (!file) {
    answer.writeHead(404).end();
    return;
  }
  answer.writeHead(200, { "Content-Type": file[0], "Content-Security-Policy": CSP, "Cache-Control": "no-store" });
  answer.end(file[1]());
});

// --- The browser ---

class Browser {
  constructor(profile) {
    const flags = ["--headless=new", "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage"];
    flags.push("--remote-debugging-pipe", `--user-data-dir=${profile}`, "about:blank");
    // (It reads what it is asked from descriptor 3, and answers on 4.)
    this.process = spawn("chromium", flags, { stdio: ["ignore", "ignore", "ignore", "pipe", "pipe"] });
    this.asked = new Map();
    this.next = 1;
    // What the page's console says.
    this.lines = [];
    this.loaded = new Promise((done) => {
      this.isLoaded = done;
    });
    // Rejects once nothing more is to be expected; never as long as all is well.
    this.broken = new Promise((_, reject) => {
      this.fail = (why) => reject(new Error(why));
    });
    this.broken.catch(() => {});
    this.process.on("error", () => this.fail("no browser: chromium did not start"));
    this.process.on("exit", () => this.fail("the browser ended"));
    this.process.stdio[3].on("error", () => this.fail("the browser does not listen"));
    let rest = Buffer.alloc(0);
    this.process.stdio[4].on("data", (piece) => {
      rest = Buffer.concat([rest, piece]);
      for (let end = rest.indexOf(0); end >= 0; end = rest.indexOf(0)) {
        this.hear(JSON.parse(rest.subarray(0, end).toString()));
        rest = rest.subarray(end + 1);
      }
    });
  }
  hear({ id, method, params, result, error }) {
    if (id) {
      const asked = this.asked.get(id);
      this.asked.delete(id);
      if (error) asked.reject(new Error(`the browser refused: ${error.message}`));
      else asked.resolve(result);
    } else if (method === "Page.loadEventFired") {
      this.isLoaded();
    } else if (method === "Runtime.consoleAPICalled") {
      this.lines.push(params.args.map((one) => one.value ?? one.description ?? "").join(" "));
    } else if (method === "Log.entryAdded") {
      this.lines.push(params.entry.text);
    } else if (method === "Runtime.exceptionThrown") {
      // (A panic ends the module: no promise of it settles any more.)
      const thrown = params.exceptionDetails;
      this.lines.push(thrown.exception?.description ?? thrown.text);
      this.fail("the page failed, see its console");
    }
  }
  ask(method, params = {}) {
    const id = this.next++;
    const answer = new Promise((resolve, reject) => this.asked.set(id, { resolve, reject }));
    const { sessionId } = this;
    this.process.stdio[3].write(`${JSON.stringify({ id, method, params, sessionId })}\0`);
    return Promise.race([answer, this.broken]);
  }
  async open(url) {
    const { targetId } = await this.ask("Target.createTarget", { url: "about:blank" });
    this.sessionId = (await this.ask("Target.attachToTarget", { targetId, flatten: true })).sessionId;
    for (const part of ["Page", "Runtime", "Log"]) await this.ask(`${part}.enable`);
    await this.ask("Page.navigate", { url });
    await Promise.race([this.loaded, this.broken]);
  }
  // What `expression` resolves to (`ok`), or rejects with.
  async evaluate(expression) {
    const how = { expression, awaitPromise: true, returnByValue: true };
    const { result, exceptionDetails: thrown } = await this.ask("Runtime.evaluate", how);
    const value = thrown ? (thrown.exception?.value ?? thrown.exception?.description) : result.value;
    return { ok: !thrown, value };
  }
  async end() {
    if (this.process.exitCode !== null || !this.process.kill()) return;
    await new Promise((done) => this.process.once("exit", done));
  }
}

// --- A round ---

let browser = null;
async function inABrowser(name, cast) {
  const profile = mkdtempSync(join(tmpdir(), "mr-scenario-"));
  browser = new Browser(profile);
  const late = setTimeout(() => browser.fail("it took too long"), LONGEST);
  let said;
  try {
    await browser.open(`${origin}/`);
    const given = [name, JSON.stringify(cast)].map((one) => JSON.stringify(one)).join(", ");
    const { ok, value } = await browser.evaluate(`ready.then((play) => play(${given}))`);
    const kept = await browser.evaluate("indexedDB.databases().then((all) => all.length)");
    said = { ok, seen: String(value), databases: kept.value };
  } catch (err) {
    said = { ok: false, seen: err.message };
  }
  clearTimeout(late);
  await browser.end();
  // (Its helpers write for a moment longer.)
  rmSync(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  return { ...said, lines: browser.lines };
}
async function round(name) {
  const [ann, bob] = [await account("ann"), await account("bob")];
  for (const one of [ann, bob]) secrets.add(one.id).add(one.password).add(one.token);
  const who = ({ id, password }) => ({ id, password });
  try {
    return await inABrowser(name, { homeserver: origin, ann: who(ann), bob: who(bob) });
  } finally {
    for (const one of [ann, bob]) await deactivate(one);
  }
}

for (const signal of ["SIGINT", "SIGTERM"]) {
  process.on(signal, () => {
    browser?.process.kill();
    process.exit(1);
  });
}
await new Promise((done) => site.listen(sitePort, "127.0.0.1", done));
const hide = (text) => [...secrets].reduce((out, secret) => out.split(secret).join("…"), text);
let failures = 0;
const began = Date.now();
for (const name of names) {
  for (let n = 1; n <= rounds; n++) {
    const start = Date.now();
    const { ok, seen, databases, lines } = await round(name);
    const clean = !lines.some((line) => hide(line) !== line);
    const took = ((Date.now() - start) / 1000).toFixed(1);
    if (!ok || !clean) failures++;
    console.log(`${ok ? "ok" : "FAILED"} ${name} ${n}/${rounds}: ${hide(seen)} [${took} s, ${databases ?? "?"} databases]`);
    if (!clean) console.log("FAILED the console says who plays, or what the page logs in with");
    if (!ok || !clean) for (const line of lines) console.log(`   console: ${hide(line).slice(0, 300)}`);
  }
}
const played = names.length * rounds;
console.log(`${played - failures} passed, ${failures} failed, ${((Date.now() - began) / 1000).toFixed(0)} s`);
site.closeAllConnections?.();
site.close();
process.exit(failures ? 1 : 0);
