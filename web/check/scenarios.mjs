// Plays the worker's scenarios (engine/src/worker_scenarios.rs) in a headless Chromium of its
// own; check/scenarios.sh builds them, starts this and says how.
//
// Each round has a new browser with an empty profile (on the disk, as a user's is: a private
// window keeps its databases in memory) and two new accounts (registration token `devtoken`, or
// MATRIX_RAT_TEST_REG_TOKEN), which are deactivated after it, also when this is told to stop.
import { randomBytes } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import http from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Browser } from "./piped-browser.mjs";

// Each with its parts, between which the page is loaded anew. `forgets`: the first part ends
// with a logout, of which the browser keeps nothing. `signsOut`: the app's device is signed out
// elsewhere, for good (see `isGone`). `uploads`: how often the app sends its device's own keys,
// in all parts together.
const SCENARIOS = {
  "joins-a-lively-room": { parts: ["joins-a-lively-room"] },
  "sends-in-order": { parts: ["sends-in-order"] },
  "written-while-offline": { parts: ["written-while-offline"] },
  "another-account-after-a-logout": { parts: ["logs-out", "logs-in-after"], forgets: true },
  "waits-as-the-session-ends": {
    parts: ["ends-as-two-wait", "another-in-between", "logs-in-again", "starts-once-more"],
    signsOut: true,
  },
  "drafts-as-the-session-ends": {
    parts: ["begins-three", "ends-unopened", "another-in-between", "finds-all-three", "starts-with-all-three"],
    signsOut: true,
  },
  "waits-for-a-login-again": { parts: ["expires-as-two-wait", "says-so-and-sends"] },
  "device-forgotten-by-the-server": { parts: ["forgotten-and-kept", "starts-with-its-keys"], uploads: 2 },
};

const stopWith = (why) => {
  console.error(`scenarios.mjs: ${why}`);
  process.exit(2);
};
const usage = (why) => {
  console.error("usage: scenarios.mjs <built> <homeserver port> [--only name,name] [--rounds n] [--port n] [--longest seconds]");
  stopWith(why);
};
const number = (what, raw, most) => {
  if (!/^\d+$/.test(raw ?? "") || Number(raw) < 1 || Number(raw) > most) usage(`${what} is a number`);
  return Number(raw);
};
let rounds = 1;
let sitePort = 8691;
// More than any round takes, the start of the browser included.
let longest = 240;
let names = Object.keys(SCENARIOS);
const positional = [];
const argv = process.argv.slice(2);
while (argv.length) {
  const arg = argv.shift();
  if (arg === "--rounds") rounds = number(arg, argv.shift(), 100);
  else if (arg === "--port") sitePort = number(arg, argv.shift(), 65535);
  else if (arg === "--longest") longest = number(arg, argv.shift(), 3600);
  else if (arg === "--only") names = (argv.shift() ?? "").split(",").filter(Boolean);
  else if (arg.startsWith("-")) usage(`unknown option ${arg}`);
  else positional.push(arg);
}
if (positional.length !== 2) usage("expected <built> and <homeserver port>");
const wrong = names.find((name) => !Object.hasOwn(SCENARIOS, name));
if (wrong !== undefined || !names.length) usage(`the scenarios are ${Object.keys(SCENARIOS).join(", ")}`);
const serverPort = number("the homeserver port", positional[1], 65535);
const [module, wasm] = ["worker_scenarios.js", "worker_scenarios_bg.wasm"].map((file) => {
  try {
    return readFileSync(join(positional[0], file));
  } catch {
    return stopWith(`${file} is not there: build it first`);
  }
});

// --- What must not come out ---

// Who plays and where, and what the page logs in with.
const secrets = new Set();
const hide = (text) => [...secrets].reduce((out, secret) => out.split(secret).join("…"), text);
// The rooms and messages that a text names.
const noteIds = (text) => {
  for (const [id] of text.matchAll(/[!$][\w-]{16,}(?::[\w.:-]+)?/g)) secrets.add(id);
};

// --- The homeserver, asked directly ---

async function api(path, token, body) {
  const answer = await fetch(`http://127.0.0.1:${serverPort}/_matrix/client/v3/${path}`, {
    method: "POST",
    headers: { "Content-Type": "application/json", ...(token && { Authorization: `Bearer ${token}` }) },
    signal: AbortSignal.timeout(20000),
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
  const { user_id: id, access_token: token } = made.json;
  for (const secret of [id, username, password, token]) secrets.add(secret);
  return { id, password, token };
}
async function deactivate({ id, password, token }) {
  const auth = { type: "m.login.password", identifier: { type: "m.id.user", user: id }, password };
  const gone = await proving("account/deactivate", token, {}, auth);
  if (gone.status >= 300) throw new Error(`the server said ${gone.status}`);
}

// --- The page's server: the module and its page, and the homeserver behind them ---

const PAGE = '<!doctype html><title>scenarios</title><script type="module" src="/scenario.js"></script>';
const SCRIPT = `
import init, { play_worker_scenario } from "/built/worker_scenarios.js";
globalThis.ready = init().then(() => play_worker_scenario);
`;
const FILES = {
  "/": ["text/html; charset=utf-8", PAGE],
  "/scenario.js": ["text/javascript", SCRIPT],
  "/built/worker_scenarios.js": ["text/javascript", module],
  "/built/worker_scenarios_bg.wasm": ["application/wasm", wasm],
};
// As the app's page has it, but for the homeserver, which is at the page's own address here.
const origin = `http://127.0.0.1:${sitePort}`;
const CSP = "default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'";
// Everybody but the app asks the homeserver under this path, which is never cut.
const ELSEWHERE = "/elsewhere";

// What the app asked for and has no whole answer to, and whether its way is cut.
const underway = new Set();
let cut = false;
// The scenario that is played.
let played = "";
// The app's device is signed out elsewhere, and the app keeps it. "ended": until it logs in
// again, the server's answers say so (as those of Tuwunel up to 2.1.1 do, on any server).
// "lost": its first question for its own keys finds none (Continuwuity gives those of a device
// that it forgot out again once there is a login on it).
let forgotten = "";
// How often the app got an answer when it looked for its own keys, how often it sent them, and who
// waits for a look. (What the end of the session answers is neither.)
let [keyLooks, keyUploads, lookers] = [0, 0, []];
// What the driver answers itself; it has the whole body then.
function ownAnswer({ method, headers }, path, body) {
  if (forgotten === "ended") {
    if (method === "POST" && path.endsWith("/login")) forgotten = "lost";
    // (What it asks without a token has nothing to do with its session.)
    else if (headers.authorization || path.endsWith("/refresh")) {
      return [401, { errcode: "M_UNKNOWN_TOKEN", error: "ended", soft_logout: true }];
    }
  }
  // (Only this question names a device.)
  if (path.endsWith("/keys/query") && body.includes('["') && forgotten === "lost") {
    forgotten = "";
    return [200, { device_keys: {} }];
  }
  return null;
}
// What a scenario can ask for (`stage` in worker_scenarios.rs).
const STAGE = {
  "/stage/cut": () => {
    cut = true;
    for (const answer of underway) answer.destroy();
  },
  "/stage/mend": () => {
    cut = false;
  },
  "/stage/look": async () => looks.push(await look()),
  "/stage/forget": () => {
    forgotten = "ended";
    for (const answer of underway) answer.destroy();
  },
  // Until the app has looked for its own keys since the page was loaded, and has the answer.
  "/stage/looked": () => keyLooks || new Promise((done) => lookers.push(done)),
};

// The refresh of a device that was signed out. Tuwunel says "forbidden", which does not tell
// that the device is gone, and with which the app asks to log in on it again and keeps its
// store. Told as the specification has it, the session has ended for good on every server: that
// is what those scenarios are about, and nothing else is told so.
const REFRESH = /^\/_matrix\/client\/[^/]+\/refresh$/;
const isGone = (ask, said) =>
  SCENARIOS[played]?.signsOut &&
  said.statusCode === 403 &&
  ask.method === "POST" &&
  REFRESH.test(ask.url.split("?")[0]);

// `ofTheApp`: not what somebody else asks (`ELSEWHERE`). `body`: what was read of the question
// already, all of it.
function handOn(ask, answer, ofTheApp, body) {
  const token = /^Bearer (.+)$/.exec(ask.headers.authorization ?? "")?.[1];
  if (token) secrets.add(token);
  noteIds(ask.url.replace(/%[0-9a-f]{2}/gi, (one) => String.fromCharCode(parseInt(one.slice(1), 16))));
  const headers = { ...ask.headers, host: `127.0.0.1:${serverPort}` };
  // (Its answers are looked through for ids.)
  delete headers["accept-encoding"];
  const to = { host: "127.0.0.1", port: serverPort, path: ask.url, method: ask.method, headers };
  const on = http.request(to, (said) => {
    const all = [];
    said.on("data", (piece) => all.push(piece));
    said.on("end", () => noteIds(Buffer.concat(all).toString()));
    said.on("error", () => answer.destroy());
    if (ofTheApp && isGone(ask, said)) {
      said.resume();
      answer.writeHead(401, { "Content-Type": "application/json" });
      return answer.end(JSON.stringify({ errcode: "M_UNKNOWN_TOKEN", error: "no such token" }));
    }
    answer.writeHead(said.statusCode, said.headers);
    said.pipe(answer);
  });
  on.on("error", () => answer.destroy());
  answer.on("close", () => on.destroy());
  if (body) on.end(body);
  else ask.pipe(on);
}
// The app's questions about its session and its keys, which are read here first.
const READ = ["/login", "/keys/query", "/keys/upload"];
async function readFirst(path, ask, answer) {
  const pieces = [];
  for await (const piece of ask) pieces.push(piece);
  const body = Buffer.concat(pieces);
  // (Its way may have been cut meanwhile.)
  if (answer.destroyed) return undefined;
  const own = ownAnswer(ask, path, body);
  const ended = own?.[0] === 401;
  if (path.endsWith("/keys/upload") && body.includes('"device_keys"') && !ended) keyUploads++;
  if (path.endsWith("/keys/query") && body.includes('["') && !ended) {
    answer.on("finish", () => {
      keyLooks++;
      for (const done of lookers.splice(0)) done();
    });
  }
  if (!own) return handOn(ask, answer, true, body);
  return answer.writeHead(own[0], { "Content-Type": "application/json" }).end(JSON.stringify(own[1]));
}
const site = http.createServer((ask, answer) => {
  if (ask.url.startsWith(`${ELSEWHERE}/`)) {
    ask.url = ask.url.slice(ELSEWHERE.length);
    return handOn(ask, answer, false);
  }
  const path = ask.url.split("?")[0];
  if (path.startsWith("/_matrix/") || path.startsWith("/.well-known/")) {
    if (cut) return answer.destroy();
    underway.add(answer);
    answer.on("close", () => underway.delete(answer));
    if (forgotten === "ended" || READ.some((end) => path.endsWith(end))) {
      return readFirst(path, ask, answer).catch(() => answer.destroy());
    }
    return handOn(ask, answer, true);
  }
  if (Object.hasOwn(STAGE, path)) {
    const done = (status) => () => answer.writeHead(status).end();
    return Promise.resolve(STAGE[path]()).then(done(204), done(500));
  }
  const [type, body] = FILES[path] ?? [];
  if (!body) return answer.writeHead(404).end();
  const headers = { "Content-Type": type, "Content-Security-Policy": CSP, "Cache-Control": "no-store" };
  return answer.writeHead(200, headers).end(body);
});

// --- A round ---

// The browser makes a socket in its profile's folder, whose whole path has 107 characters at most.
const temp = tmpdir().length > 40 ? "/tmp" : tmpdir();
// The browser of the round that is played, and whether this was told to stop.
let browser = null;
let stopped = false;
const goOn = () => {
  if (stopped) throw new Error("told to stop");
};

// What the round's browser keeps, at each moment that was looked at.
let looks = [];
const KEPT = `indexedDB.databases().then((all) => ({
  databases: all.map(({ name }) => name),
  entries: [...Object.entries(localStorage), ...Object.entries(sessionStorage)],
}))`;
async function look() {
  const { ok, value } = await browser.evaluate(KEPT);
  if (!ok) throw new Error("the browser does not say what it keeps");
  return value;
}
// Kept over a logout, on purpose: the server's address, and the form of what is kept.
const STAY = ["mr.homeserver", "mr.format"];
// The texts in an entry: it is one, or JSON.
function textsOf(entry) {
  const texts = (value) => {
    if (value && typeof value === "object") return Object.values(value).flatMap(texts);
    return typeof value === "string" ? [value] : [];
  };
  try {
    return [entry, ...texts(JSON.parse(entry))];
  } catch {
    return [entry];
  }
}
// What `later` still has of the login that `first` saw: databases by their kind, and entries by
// their name.
function stillThere(first, later, who) {
  const databases = later.databases.filter((name) => first.databases.includes(name));
  const kinds = databases.map((name) => `the database ${name.replace(/^mr-[0-9a-f]{24}/, "…")}`);
  const texts = first.entries.filter(([name]) => !STAY.includes(name)).flatMap(([, value]) => textsOf(value));
  // (Not a word like "password", nor the homeserver, which is that of both.)
  const hers = texts.filter((text) => text.length > 9 && !text.startsWith(origin));
  hers.push(who.id.slice(1).split(":")[0], ...first.databases.map((name) => name.split("::")[0]));
  const entries = later.entries.filter((entry) => hers.some((text) => entry.join(" ").includes(text)));
  return [...kinds, ...entries.map(([name]) => `the entry ${name}`)];
}

// What was seen in the end; it throws if that is not as it should be.
async function play(name, cast) {
  const { parts, forgets, uploads } = SCENARIOS[name];
  [cut, looks, played, forgotten, keyUploads] = [false, [], name, "", 0];
  let seen;
  for (const part of parts) {
    [keyLooks, lookers] = [0, []];
    await browser.open(`${origin}/`);
    const given = [part, JSON.stringify(cast)].map((one) => JSON.stringify(one)).join(", ");
    const { ok, value } = await browser.evaluate(`ready.then((play) => play(${given}))`);
    if (!ok) throw new Error(String(value));
    seen = value;
  }
  // (Somebody is logged in at the end. Without its databases the worker was not on the stores
  // that this is about.)
  const end = await look();
  if (!end.databases.length) throw new Error(`${seen}, and the browser keeps no database`);
  seen += `, ${end.databases.length} databases`;
  if (uploads && keyUploads !== uploads) throw new Error(`${seen}, and the app sent its keys ${keyUploads} times`);
  if (!forgets) return seen;
  // While ann was logged in, and at the login screen after her logout.
  const [first, atLogin, ...more] = looks;
  if (!atLogin || more.length || !first.databases.length) throw new Error("ann was not looked at");
  // (With nobody logged in there is no other entry, whatever it says and since when.)
  const others = atLogin.entries.filter(([name]) => !STAY.includes(name)).map(([name]) => `the entry ${name}`);
  const out = new Set([...stillThere(first, atLogin, cast.ann), ...others]);
  const left = [[...out], stillThere(first, end, cast.ann)];
  if (left.some((one) => one.length)) {
    const [before, after] = left.map((one) => one.join(", ") || "nothing");
    throw new Error(`${seen}. Left of ann after the logout: ${before}; after the next login: ${after}`);
  }
  if (atLogin.databases.length) throw new Error("there is a database with nobody logged in");
  return `${seen}, nothing left of ann's ${first.databases.length} databases and ${first.entries.length} entries`;
}
async function round(name) {
  // What there is to clean up, the last first.
  const cleaning = [];
  let said;
  let lines = [];
  try {
    const cast = { homeserver: origin, elsewhere: `${origin}${ELSEWHERE}` };
    for (const who of ["ann", "bob"]) {
      goOn();
      const made = await account(who);
      cleaning.unshift([`the account of ${who}`, () => deactivate(made)]);
      cast[who] = { id: made.id, password: made.password };
    }
    goOn();
    const profile = mkdtempSync(join(temp, "mr-scenario-"));
    // (What the browser had under way can still be written for a moment.)
    const how = { recursive: true, force: true, maxRetries: 10, retryDelay: 200 };
    cleaning.unshift(["the browser's profile", () => rmSync(profile, how)]);
    browser = new Browser(profile);
    ({ lines } = browser);
    const late = setTimeout(() => browser.fail("it took too long"), longest * 1000);
    try {
      said = { ok: true, seen: await play(name, cast) };
    } finally {
      clearTimeout(late);
      await browser.end();
      browser = null;
    }
  } catch (err) {
    said = { ok: false, seen: err.message };
  }
  const left = [];
  for (const [what, clean] of cleaning) {
    try {
      await clean();
    } catch (err) {
      left.push(`${what} is left: ${err.code ?? err.message}`);
    }
  }
  return { ...said, lines, left };
}

for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) {
  process.on(signal, () => {
    stopped = true;
    browser?.fail("told to stop");
  });
}
await new Promise((done) => {
  site.on("error", (err) => stopWith(`no page on port ${sitePort}: ${err.code}`));
  site.listen(sitePort, "127.0.0.1", done);
});
let [passed, failed] = [0, 0];
const began = Date.now();
for (const name of names) {
  for (let n = 1; n <= rounds && !stopped; n++) {
    const start = Date.now();
    const { ok, seen, lines, left } = await round(name);
    const took = ((Date.now() - start) / 1000).toFixed(1);
    console.log(`${ok ? "ok" : "FAILED"} ${name} ${n}/${rounds}: ${hide(seen)} [${took} s]`);
    const clean = !lines.some((line) => hide(line) !== line);
    if (!clean) console.log("FAILED the console says who plays, or where, or what the page logs in with");
    for (const what of left) console.log(`FAILED ${hide(what)}`);
    if (!ok || !clean) for (const line of lines) console.log(`   console: ${hide(line).slice(0, 300)}`);
    if (ok && clean && !left.length) passed++;
    else failed++;
  }
}
const took = ((Date.now() - began) / 1000).toFixed(0);
console.log(`${passed} passed, ${failed} failed, ${took} s${stopped ? ", told to stop" : ""}`);
site.closeAllConnections?.();
site.close();
process.exit(failed || stopped ? 1 : 0);
