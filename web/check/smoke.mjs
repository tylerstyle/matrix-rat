// Drives the page in headless Chromium over the DevTools protocol (Node: its built-in
// WebSocket and fetch, no npm packages). See check/smoke.sh.
//
//   node check/smoke.mjs <page URL> <DevTools port> [screenshot dir] [session page URL]
//
// Each part runs in a browser context of its own (its own storage, its own Web Locks); a
// second page in the same context checks that one page at a time runs the session.
// Prints only steps, results and the page's console lines (which name kinds only).
//
// The session (part 5) runs only with a session page URL: the page served with a proxy
// to the dev homeserver at its own origin (`trunk serve`, web/Trunk.toml), on whose
// test account it logs in.

import { createHash } from "node:crypto";
import { existsSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { deflateSync } from "node:zlib";

const [pageUrl, debugPort, shotsArg, sessionUrl] = process.argv.slice(2);
const shots = shotsArg || "";
const fixturesDir = process.env.SMOKE_FIXTURES || "";
const downloadsDir = process.env.SMOKE_DOWNLOADS || "";
const downloadDemoUrl = process.env.SMOKE_DOWNLOAD_URL || "";
const DEBUG = `http://127.0.0.1:${debugPort}`;
const results = [];
const consoleLines = [];
// Every response a page got: its session, its path and whether the service worker gave it.
const responses = [];
// Set while the network is cut on purpose: what fails then is marked as expected.
let cut = false;
// The browser's own lines of the page's failed requests (a 404 of the Matrix API), and
// the addresses of all its requests, to look for secrets in.
const networkLines = [];
const networkUrls = [];
// What must never appear on the console (`secrets`), nor in an address asked for
// (`hidden`, secrets other than account/device IDs which Matrix API paths name).
const secrets = [];
const hidden = [];
const secret = (...values) => {
  secrets.push(...values);
  hidden.push(...values);
};

function ok(step, pass, detail = "") {
  results.push({ step, pass });
  console.log(`${pass ? "PASS" : "FAIL"}  ${step}${detail ? "  (" + detail + ")" : ""}`);
}
function info(text) {
  console.log(`      ${text}`);
}
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
// A step that hangs (a frame that never loads) ends the check.
setTimeout(() => {
  console.log("FAIL  the check took more than 8 minutes");
  console.log("console:");
  for (const line of consoleLines) console.log(`  ${line}`);
  process.exit(1);
}, 480000).unref();

// --- DevTools protocol -------------------------------------------------------------

const version = await (await fetch(`${DEBUG}/json/version`)).json();
const ws = new WebSocket(version.webSocketDebuggerUrl);
await new Promise((resolve, reject) => {
  ws.onopen = resolve;
  ws.onerror = reject;
});
let nextId = 1;
const pending = new Map();
const eventListeners = [];
function waitEvent(method, predicate = () => true, timeout = 10000) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      const i = eventListeners.indexOf(entry);
      if (i >= 0) eventListeners.splice(i, 1);
      reject(new Error(`timed out waiting for ${method}`));
    }, timeout);
    const entry = {
      method,
      predicate,
      resolve(params) {
        clearTimeout(timer);
        resolve(params);
      },
    };
    eventListeners.push(entry);
  });
}
ws.onmessage = (message) => {
  const data = JSON.parse(message.data);
  const mark = cut ? "[offline] " : "";
  const from = workers.has(data.sessionId) ? "[worker] " : "";
  if (data.id && pending.has(data.id)) {
    const { resolve, reject } = pending.get(data.id);
    pending.delete(data.id);
    data.error ? reject(new Error(data.error.message)) : resolve(data.result);
  } else if (data.method === "Runtime.consoleAPICalled") {
    const text = data.params.args.map((a) => a.value ?? a.description ?? "").join(" ");
    consoleLines.push(`${mark}${from}[${data.params.type}] ${text}`);
  } else if (data.method === "Runtime.exceptionThrown") {
    const details = data.params.exceptionDetails;
    consoleLines.push(`${mark}${from}[exception] ${details.text} ${details.exception?.description?.split("\n")[0] ?? ""}`);
  } else if (data.method === "Network.requestWillBeSent") {
    networkUrls.push(data.params.request.url);
  } else if (data.method === "Log.entryAdded") {
    // The page's own files only: their path says which one failed.
    const entry = data.params.entry;
    const url = entry.url;
    const pathname = url?.startsWith("http") ? new URL(url).pathname : "";
    if (entry.source === "network") {
      // The Matrix API's paths name the account, its rooms and devices: not printed.
      const shown = pathname.replace(/\/(user|rooms|profile|devices)\/[^/]+/g, "/$1/…");
      networkLines.push({ level: entry.level, text: entry.text, path: shown, offline: cut });
      consoleLines.push(`${mark}[network ${entry.level}] ${entry.text} (${shown})`);
    } else {
      consoleLines.push(`${mark}[browser ${entry.level}] ${entry.text}${pathname ? ` (${pathname})` : ""}`);
    }
  } else if (data.method === "Network.responseReceived") {
    const url = new URL(data.params.response.url);
    responses.push({ session: data.sessionId, origin: url.origin, path: url.pathname,
      fromWorker: data.params.response.fromServiceWorker === true });
  } else if (data.method === "ServiceWorker.workerErrorReported") {
    // The worker's own errors: its message and line only (the worker logs nothing).
    const error = data.params.errorMessage;
    consoleLines.push(`${mark}[worker error] ${error.errorMessage} (line ${error.lineNumber})`);
  } else if (data.method === "ServiceWorker.workerVersionUpdated") {
    for (const version of data.params.versions) {
      const state = `${version.status}/${version.runningStatus}`;
      if (versionStates.get(version.versionId) !== state) {
        versionStates.set(version.versionId, state);
        workerLog.push(`version ${version.versionId}: ${state}`);
      }
    }
  } else if (data.method === "Target.targetCreated" && data.params.targetInfo.type === "service_worker") {
    // The service worker's own console and exceptions, as the pages'.
    send("Target.attachToTarget", { targetId: data.params.targetInfo.targetId, flatten: true })
      .then(({ sessionId }) => {
        workers.add(sessionId);
        return send("Runtime.enable", {}, sessionId);
      })
      .catch(() => {});
  }
  if (data.method) {
    for (let i = eventListeners.length - 1; i >= 0; i--) {
      const listener = eventListeners[i];
      if (listener.method === data.method && listener.predicate(data)) {
        eventListeners.splice(i, 1);
        listener.resolve(data.params);
      }
    }
  }
};
const workers = new Set();
// The service worker's versions as DevTools reports them (ServiceWorker.enable), for when
// a check of the worker fails.
const versionStates = new Map();
const workerLog = [];
// SMOKE_ONLY=<part>: only that part (plain, leftovers, demo, touch, keybar, viewport,
// field, framed, scheme, session, leftovers-live, avatars, links, files, download, worker).
const only = process.env.SMOKE_ONLY || null;
const part = (name) => !only || only === name;
function send(method, params = {}, sessionId) {
  const id = nextId++;
  ws.send(JSON.stringify({ id, method, params, sessionId }));
  return new Promise((resolve, reject) => pending.set(id, { resolve, reject }));
}

await send("Target.setDiscoverTargets", { discover: true });

// Every content security policy violation on the console: the directive and the kind of
// what was blocked, never its address.
const CSP_WATCH = `document.addEventListener("securitypolicyviolation", (e) =>
  console.warn("csp-violation: " + e.effectiveDirective + " " + (String(e.blockedURI).split(":")[0] || "-")));`;

const GRID = "document.getElementById('term_ratzilla_grid')";

class Page {
  // A tab in a browser context of its own (its own storage, Web Locks and service
  // workers), or in the given one's.
  static async open(name, url, width = 1280, height = 800, scheme = "dark", context = null) {
    const browserContextId = context ?? (await send("Target.createBrowserContext")).browserContextId;
    // A window of its own: a tab behind another one is hidden, and a hidden page draws no
    // frames (and gives no screenshot).
    const { targetId } = await send("Target.createTarget", { url: "about:blank", browserContextId, newWindow: true });
    const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
    const page = new Page(name, sessionId, browserContextId);
    page.context = browserContextId;
    page.targetId = targetId;
    await page.cmd("Runtime.enable");
    await page.cmd("Log.enable");
    await page.cmd("Network.enable");
    await page.cmd("Page.enable");
    await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: CSP_WATCH });
    await page.cmd("Emulation.setFocusEmulationEnabled", { enabled: true });
    await page.size(width, height);
    await page.scheme(scheme);
    if (url) await page.navigate(url);
    return page;
  }
  constructor(name, sessionId, browserContextId) {
    this.name = name;
    this.sessionId = sessionId;
    this.browserContextId = browserContextId;
  }
  close() {
    return send("Target.closeTarget", { targetId: this.targetId });
  }
  cmd(method, params = {}) {
    return send(method, params, this.sessionId);
  }
  size(width, height, mobile = false) {
    return this.cmd("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile });
  }
  scheme(value) {
    return this.cmd("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value }] });
  }
  async eval(expression) {
    const r = await this.cmd("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
    if (r.exceptionDetails) throw new Error("evaluate failed");
    return r.result.value;
  }
  // Goes to an address and waits until the new document is there.
  async navigate(url) {
    await this.eval("window.__old = 1").catch(() => {});
    await this.cmd("Page.navigate", { url });
    for (let i = 0; i < 200; i++) {
      await sleep(100);
      const old = await this.eval("document.readyState === 'complete' ? window.__old : 1").catch(() => 1);
      if (old === undefined) return;
    }
  }
  // The grid as text, one line per row.
  text() {
    return this.eval(`(() => { const g = ${GRID}; if (!g) return '';
      return [...g.children].map(r => [...r.children].map(s => s.textContent || ' ').join('')).join('\\n'); })()`);
  }
  async waitFor(predicate, what, timeout = 20000) {
    const end = Date.now() + timeout;
    let text = "";
    while (Date.now() < end) {
      text = await this.text().catch(() => "");
      if (predicate(text)) return true;
      await sleep(100);
    }
    info(`[${this.name}] timed out waiting for ${what}; top line: ${text.split("\n")[0]?.trim()}`);
    return false;
  }
  waitText(needle, timeout) {
    return this.waitFor((t) => t.includes(needle), JSON.stringify(needle), timeout);
  }
  waitGone(needle, timeout) {
    return this.waitFor((t) => t.length > 0 && !t.includes(needle), `${JSON.stringify(needle)} gone`, timeout);
  }
  // The grid's size and how it sits in #term.
  geometry() {
    return this.eval(`(() => { const g = ${GRID}; const t = document.getElementById('term').getBoundingClientRect();
      const bar = document.getElementById('bar').getBoundingClientRect();
      const kb = document.getElementById('keybar');
      const kbRect = kb && !kb.hidden ? kb.getBoundingClientRect() : null;
      const fld = document.getElementById('field');
      const fldRect = fld && !fld.hidden ? fld.getBoundingClientRect() : null;
      const row = g?.firstElementChild; const cell = row?.firstElementChild?.getBoundingClientRect();
      const last = g?.lastElementChild?.getBoundingClientRect();
      return { rows: g ? g.children.length : 0, columns: row ? row.children.length : 0,
        cellW: cell?.width ?? 0, cellH: cell?.height ?? 0, lastBottom: last?.bottom ?? 0,
        rowRight: row ? row.lastElementChild.getBoundingClientRect().right : 0,
        term: { top: t.top, bottom: t.bottom, left: t.left, right: t.right }, barBottom: bar.bottom,
        keybar: kbRect ? { top: kbRect.top, bottom: kbRect.bottom, height: kbRect.height } : null,
        field: fldRect ? { top: fldRect.top, bottom: fldRect.bottom, height: fldRect.height } : null }; })()`);
  }
  fieldState() {
    return this.eval(`(() => {
      const f = document.getElementById('field');
      const ta = document.getElementById('field-text');
      const sec = document.getElementById('field-secret');
      const send = document.getElementById('field-send');
      return {
        visible: !!f && !f.hidden,
        height: f && !f.hidden ? f.getBoundingClientRect().height : 0,
        activeId: document.activeElement?.id ?? "",
        ta: ta ? {
          hidden: ta.hidden,
          disabled: ta.disabled,
          value: ta.value,
          placeholder: ta.getAttribute('placeholder'),
          enterHint: ta.getAttribute('enterkeyhint'),
          fontSize: getComputedStyle(ta).fontSize,
        } : null,
        sec: sec ? {
          hidden: sec.hidden,
          disabled: sec.disabled,
          type: sec.type,
          autocomplete: sec.getAttribute('autocomplete'),
          autocorrect: sec.getAttribute('autocorrect'),
          autocapitalize: sec.getAttribute('autocapitalize'),
          spellcheck: sec.getAttribute('spellcheck'),
          enterHint: sec.getAttribute('enterkeyhint'),
          valueLen: sec.value.length,
          fontSize: getComputedStyle(sec).fontSize,
        } : null,
        send: send ? {
          text: send.textContent,
          disabled: send.disabled,
        } : null,
      };
    })()`);
  }
  async pressSend(touchId = null) {
    const pt = await this.eval(`(() => {
      const b = document.getElementById('field-send');
      if (!b || b.hidden) return null;
      const r = b.getBoundingClientRect();
      return r.width > 0 && r.height > 0 ? [r.left + r.width / 2, r.top + r.height / 2] : null;
    })()`);
    if (!pt) throw new Error("field-send not visible");
    if (touchId !== null) {
      await this.tap(pt[0], pt[1], touchId);
    } else {
      await this.click(pt[0], pt[1]);
    }
  }
  gridCursor() {
    return this.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      const marked = [...g.querySelectorAll('span.mr-cursor')];
      if (marked.length !== 1) return { count: marked.length, x: -1, y: -1, text: '' };
      const span = marked[0];
      const row = span.parentElement;
      const y = [...g.children].indexOf(row);
      const x = [...row.children].indexOf(span);
      return { count: 1, x, y, text: span.textContent || '' };
    })()`);
  }
  keybarState() {
    return this.eval(`(() => {
      const kb = document.getElementById('keybar');
      const ctrl = document.getElementById('key-ctrl');
      const alt = document.getElementById('key-alt');
      return {
        visible: !!kb && !kb.hidden,
        height: kb && !kb.hidden ? kb.getBoundingClientRect().height : 0,
        buttons: kb ? [...kb.querySelectorAll('button[data-key]')].map(b => b.dataset.key) : [],
        ctrl: ctrl ? { state: ctrl.dataset.state, pressed: ctrl.getAttribute('aria-pressed') } : null,
        alt: alt ? { state: alt.dataset.state, pressed: alt.getAttribute('aria-pressed') } : null,
      };
    })()`);
  }
  buttonCenter(dataKey) {
    return this.eval(`(() => {
      const b = document.querySelector('#keybar button[data-key=' + ${JSON.stringify(dataKey)} + ']');
      if (!b) return null;
      const r = b.getBoundingClientRect();
      return r.width > 0 && r.height > 0 ? [r.left + r.width / 2, r.top + r.height / 2] : null;
    })()`);
  }
  async pressBar(dataKey, touchId = null) {
    const pt = await this.buttonCenter(dataKey);
    if (!pt) throw new Error(`keybar button ${dataKey} not visible`);
    if (touchId !== null) {
      await this.tap(pt[0], pt[1], touchId);
    } else {
      await this.click(pt[0], pt[1]);
    }
  }
  async waitGeometry(predicate, timeout = 10000) {
    const end = Date.now() + timeout;
    let g;
    while (Date.now() < end) {
      g = await this.geometry();
      if (predicate(g)) return g;
      await sleep(100);
    }
    return g;
  }
  // Where a text is on the grid, in CSS pixels (the centre of its first cell); in the
  // given columns only, if `from` and `to` are given.
  find(needle, from = 0, to = 100000) {
    return this.eval(`(() => { const g = ${GRID}; if (!g) return null;
      for (const row of g.children) { const cells = [...row.children];
        const line = cells.map(s => s.textContent || ' ').join('');
        const i = line.indexOf(${JSON.stringify(needle)}, ${from});
        if (i >= 0 && i < ${to}) { const r = cells[i].getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; } }
      return null; })()`);
  }
  async mouse(type, x, y, extra = {}) {
    await this.cmd("Input.dispatchMouseEvent", { type, x, y, button: "left", clickCount: 1, ...extra });
  }
  async click(x, y) {
    await this.cmd("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
    await this.mouse("mousePressed", x, y);
    await this.mouse("mouseReleased", x, y);
  }
  // A key, as a keyboard sends it: keydown (with its text, for a character), keyup.
  async key(key, code, keyCode, modifiers = 0, text = "") {
    const common = { key, code, windowsVirtualKeyCode: keyCode, nativeVirtualKeyCode: keyCode, modifiers };
    await this.cmd("Input.dispatchKeyEvent", { type: text ? "keyDown" : "rawKeyDown", text, ...common });
    await this.cmd("Input.dispatchKeyEvent", { type: "keyUp", ...common });
  }
  // Text, a key per character (the shell reads `key`).
  async type(text) {
    for (const ch of text) {
      const upper = ch.toUpperCase();
      const code = /[a-z]/i.test(ch) ? `Key${upper}` : /[0-9]/.test(ch) ? `Digit${ch}` : "";
      await this.key(ch, code, /[a-z0-9]/i.test(ch) ? upper.charCodeAt(0) : 0, 0, ch);
    }
  }
  // Empties the login screen's field that has the focus.
  async clearField() {
    await this.key("End", "End", 35);
    for (let i = 0; i < 40; i++) await this.key("Backspace", "Backspace", 8);
  }
  async tap(x, y, id = 1) {
    await this.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x, y, id }] });
    await sleep(40);
    await this.cmd("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  }
  async longPress(x, y, holdMs = 600, id = 2) {
    await this.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x, y, id }] });
    await sleep(holdMs);
    await this.cmd("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  }
  async swipe(x, startY, endY, steps = 10, id = 3) {
    await this.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x, y: startY, id }] });
    for (let i = 1; i <= steps; i++) {
      const y = startY + ((endY - startY) * i) / steps;
      await sleep(15);
      await this.cmd("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: [{ x, y, id }] });
    }
    await sleep(15);
    await this.cmd("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  }
  title() {
    return this.eval("document.title");
  }
  overlay() {
    return this.eval(`(() => { const o = document.getElementById('overlay');
      const a = document.getElementById('overlay-link');
      const b = document.getElementById('overlay-button');
      return { shown: !o.hidden, text: document.getElementById('overlay-text').textContent,
        link: a.hidden ? null : a.getAttribute('href'), linkText: a.textContent,
        button: b.hidden ? null : b.textContent, grid: !!${GRID} }; })()`);
  }
  async waitOverlay(predicate, what, timeout = 20000) {
    const end = Date.now() + timeout;
    let overlay = null;
    while (Date.now() < end) {
      overlay = await this.overlay().catch(() => null);
      if (overlay && predicate(overlay)) return overlay;
      await sleep(100);
    }
    info(`[${this.name}] timed out waiting for ${what}; overlay: ${overlay?.shown ? overlay.text : "none"}`);
    return overlay;
  }
  // A real click on the overlay's button.
  async clickOverlayButton() {
    const at = await this.eval(`(() => { const r = document.getElementById('overlay-button').getBoundingClientRect();
      return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
    await this.click(at[0], at[1]);
  }
  bar() {
    return this.eval("document.getElementById('bar').textContent");
  }
  // The bar's version and its update prompt (the words, and the button's if shown).
  update() {
    return this.eval(`(() => { const u = document.getElementById('bar-update');
      const b = document.getElementById('bar-reload');
      return { version: document.getElementById('bar-version').textContent,
        shown: !!u && !u.hidden, text: document.getElementById('bar-update-text')?.textContent ?? '',
        button: b && !b.hidden ? b.textContent : null }; })()`);
  }
  // The responses this tab got since the last call.
  responses() {
    const mine = responses.filter((r) => r.session === this.sessionId);
    responses.splice(0, responses.length, ...responses.filter((r) => r.session !== this.sessionId));
    return mine;
  }
  // The background of a cell in the grid's middle.
  background() {
    return this.eval(`(() => { const g = ${GRID}; const row = g?.children[Math.floor(g.children.length / 2)];
      const cell = row?.children[Math.floor(row.children.length / 2)];
      return cell ? getComputedStyle(cell).backgroundColor : null; })()`);
  }
  async screenshot(file) {
    if (!shots) return;
    // A tab behind another draws no frame to take.
    await this.cmd("Page.bringToFront");
    const { data } = await this.cmd("Page.captureScreenshot", { format: "png" });
    writeFileSync(`${shots}/${file}`, Buffer.from(data, "base64"));
  }
}

// The grid fills #term: it starts at #term's corner, under the bar, and less than a cell
// is left over at the right and the bottom.
function fits(g) {
  return g.rows > 0 && g.columns > 0 && Math.abs(g.term.top - g.barBottom) < 0.5 &&
    g.lastBottom <= g.term.bottom + 0.5 && g.term.bottom - g.lastBottom < g.cellH &&
    g.rowRight <= g.term.right + 0.5 && g.term.right - g.rowRight < g.cellW;
}
const sizeNote = (g) => `${g.columns}x${g.rows} cells of ${g.cellW.toFixed(2)}x${g.cellH.toFixed(2)} px`;
const demoUrl = new URL("?demo", pageUrl).href;

// --- 1. Without ?demo: the login screen; answers of a login by the browser --------

// The record, the passphrase, a login under way and the client cache, as booleans.
const KEPT = `(() => ({ record: localStorage.getItem('mr.session') !== null,
  passphrase: localStorage.getItem('mr.passphrase') !== null,
  pending: sessionStorage.getItem('mr.oauth.pending') !== null,
  clients: localStorage.getItem('mr.oauth.clients') }))()`;

if (part("plain")) {
  const page = await Page.open("plain", pageUrl);
  const login = await page.waitText("Log in to Matrix");
  ok("without ?demo: the login screen", login);
  const text = await page.text();
  ok("the login screen offers the browser login on a loopback address", text.includes("Log in with browser"));
  ok("without ?demo: no overlay", !(await page.overlay()).shown);
  const bar = await page.bar();
  ok("the top bar names the version", /^matrix-rat \d+\.\d+\.\d+$/.test(bar), bar);
  const kept = await page.eval(KEPT);
  ok("nothing is kept before a login", !kept.record && !kept.passphrase && !kept.pending);
  await page.screenshot("1-login.png");

  // An answer with no login under way in this tab: named, and out of the address.
  for (const query of ["?code=c0de&state=5tate", "?error=access_denied&state=5tate"]) {
    await page.navigate(new URL(query, pageUrl).href);
    const named = await page.waitText("No OAuth login was started here");
    const search = await page.eval("location.search");
    ok(`an answer with no login under way is named and cleaned (${query.split("=")[0]})`,
      named && search === "", search ? "the address keeps its query" : "");
  }
  await page.screenshot("1-orphan.png");

  // A login under way in this tab (as login_browser leaves it in sessionStorage), and
  // its client id in the cache.
  const redirect = new URL(pageUrl).origin + new URL(pageUrl).pathname;
  const pending = (state) => JSON.stringify({
    homeserver: "https://matrix.example.org/", issuer: "https://account.example.org/",
    client_id: "01SMOKECLIENT", token_endpoint: "https://account.example.org/token",
    revocation_endpoint: "https://account.example.org/revoke",
    redirect_uri: redirect, state, verifier: "v".repeat(43), device_id: "SMOKEDEVICE",
    iss_required: false, typed_homeserver: "typed.example.net" });
  const cache = JSON.stringify({
    [`https://account.example.org/ https://matrix.example.org/ ${redirect}`]: "01SMOKECLIENT" });
  const underWay = async (query) => {
    await page.eval(`(() => { sessionStorage.setItem('mr.oauth.pending', ${JSON.stringify(pending("5tate"))});
      localStorage.setItem('mr.oauth.clients', ${JSON.stringify(cache)}); return true; })()`);
    await page.navigate(new URL(query, pageUrl).href);
  };

  // The answer of another login (its state): refused, without a request.
  await underWay("?code=c0de&state=0ther");
  ok("an answer whose state is not the login's is refused",
    await page.waitText("is not for the login"));
  // The answer names another account service (RFC 9207's iss): refused, without a request.
  await underWay(`?code=c0de&state=5tate&iss=${encodeURIComponent("https://other.example/")}`);
  ok("an answer from another account service (iss) is refused",
    await page.waitText("not from the"));
  // The account service said no (error=access_denied, the right state).
  await underWay("?error=access_denied&state=5tate");
  ok("error=access_denied is named", await page.waitText("not completed (access_denied)"));
  ok("the homeserver typed for it is on the login screen again",
    (await page.text()).includes("typed.example.net"));
  let after = await page.eval(KEPT);
  ok("the login under way is taken once; the client id stays", !after.pending && after.clients !== null);
  // No answer at all (Back, or a reload on the account service's page): the login did
  // not come back, and its client id goes.
  await underWay("");
  ok("a login that did not come back is named", await page.waitText("did not come back"));
  after = await page.eval(KEPT);
  ok("and its client id is dropped from the cache", !after.pending && after.clients === null);
  await page.screenshot("1-not-back.png");
}

// --- 1b. The test build's leftovers (step 19): offline / refused / corrupt ----------

if (part("leftovers")) {
  const openDb = (name) => `new Promise((resolve, reject) => {
    const req = indexedDB.open(${JSON.stringify(name)}, 1);
    req.onsuccess = () => { req.result.close(); resolve(true); };
    req.onerror = () => reject(req.error);
  })`;

  // Seed on the origin via ?demo (which does not run session cleanup), then open plain pageUrl.
  const page = await Page.open("leftovers", demoUrl);
  await page.waitText("Rooms");

  const refusedToken = "mrw-secret-refused-token-19";
  const refusedPass = "mrw-secret-refused-passphrase-19";
  const refusedOauth = "mrw-secret-refused-oauth-19";
  const refusedStore = "mrw-leftover-test";
  const refusedHost = "evil.leftover.invalid";
  secret(refusedToken, refusedPass, refusedOauth, refusedStore, refusedHost);
  secrets.push("OLDTESTDEV");

  const seededSession = JSON.stringify({
    homeserver: `http://${refusedHost}/`,
    store: refusedStore,
    auth: {
      kind: "password",
      session: {
        user_id: "@old:evil.leftover.invalid",
        device_id: "OLDTESTDEV",
        access_token: refusedToken,
      },
    },
  });
  await page.eval(`(async () => {
    localStorage.setItem('mrw.session', ${JSON.stringify(seededSession)});
    localStorage.setItem('mrw.passphrase', ${JSON.stringify(refusedPass)});
    localStorage.setItem('mrw.oauth', ${JSON.stringify(refusedOauth)});
    sessionStorage.setItem('mrw.oauth', ${JSON.stringify(refusedOauth)});
    localStorage.setItem('mr.config', 'theme = "default"\\n');
    localStorage.setItem('mr.keep', 'sentinel-keep');
    await ${openDb(refusedStore)};
    await ${openDb(`${refusedStore}::matrix-sdk-crypto`)};
    await ${openDb(`backup-${refusedStore}-1764300000000`)};
    await ${openDb("mr-keep-test")};
    return true;
  })()`);

  const urlsBefore = networkUrls.length;
  await page.navigate(pageUrl);
  const loginShown = await page.waitText("Log in to Matrix");
  const afterRefused = await page.eval(`(async () => {
    const dbs = (await indexedDB.databases()).map((d) => d.name);
    return {
      mrwSession: localStorage.getItem('mrw.session'),
      mrwPass: localStorage.getItem('mrw.passphrase'),
      mrwLocalOauth: localStorage.getItem('mrw.oauth'),
      mrwSessionOauth: sessionStorage.getItem('mrw.oauth'),
      mrConfig: localStorage.getItem('mr.config'),
      mrKeep: localStorage.getItem('mr.keep'),
      mrwDbs: dbs.filter((n) => n.startsWith('mrw-') || n.startsWith('backup-mrw-')),
      hasMrKeepDb: dbs.includes('mr-keep-test'),
    };
  })()`);
  const contactedRefused = networkUrls.slice(urlsBefore).some((u) => u.includes(refusedHost));
  ok("test build leftovers (refused http homeserver): mrw.* and mrw-* deleted, mr.* and mr-* kept, no logout sent",
    loginShown &&
    afterRefused.mrwSession === null &&
    afterRefused.mrwPass === null &&
    afterRefused.mrwLocalOauth === null &&
    afterRefused.mrwSessionOauth === null &&
    afterRefused.mrwDbs.length === 0 &&
    afterRefused.mrConfig === 'theme = "default"\n' &&
    afterRefused.mrKeep === "sentinel-keep" &&
    afterRefused.hasMrKeepDb &&
    !contactedRefused &&
    consoleLines.some((l) => l.includes("matrix-rat: skipped logging out the test build's device (homeserver refused)")) &&
    consoleLines.some((l) => l.includes("matrix-rat: removed the test build's leftovers")),
    `mrwDbs=${afterRefused.mrwDbs.length}, mrKeepDb=${afterRefused.hasMrKeepDb}, contacted=${contactedRefused}`);

  // Corrupt mrw.session JSON: still deletes every mrw.* key and mrw-* database while keeping mr.*.
  await page.eval(`(async () => {
    localStorage.setItem('mrw.session', '{not valid json');
    localStorage.setItem('mrw.passphrase', 'corrupt-pass');
    sessionStorage.setItem('mrw.oauth', 'corrupt-oauth');
    await ${openDb("mrw-corrupt-test")};
    return true;
  })()`);
  await page.navigate(pageUrl);
  const loginAfterCorrupt = await page.waitText("Log in to Matrix");
  const afterCorrupt = await page.eval(`(async () => {
    const dbs = (await indexedDB.databases()).map((d) => d.name);
    return {
      mrwSession: localStorage.getItem('mrw.session'),
      mrwPass: localStorage.getItem('mrw.passphrase'),
      mrwSessionOauth: sessionStorage.getItem('mrw.oauth'),
      mrConfig: localStorage.getItem('mr.config'),
      mrKeep: localStorage.getItem('mr.keep'),
      mrwDbs: dbs.filter((n) => n.startsWith('mrw-') || n.startsWith('backup-mrw-')),
      hasMrKeepDb: dbs.includes('mr-keep-test'),
    };
  })()`);
  ok("test build leftovers (corrupt mrw.session): mrw.* and mrw-* deleted, mr.* and mr-* kept",
    loginAfterCorrupt &&
    afterCorrupt.mrwSession === null &&
    afterCorrupt.mrwPass === null &&
    afterCorrupt.mrwSessionOauth === null &&
    afterCorrupt.mrwDbs.length === 0 &&
    afterCorrupt.mrConfig === 'theme = "default"\n' &&
    afterCorrupt.mrKeep === "sentinel-keep" &&
    afterCorrupt.hasMrKeepDb,
    `mrwDbs=${afterCorrupt.mrwDbs.length}, mrKeepDb=${afterCorrupt.hasMrKeepDb}`);
  await page.close();
}

// --- 2. The demo: drawn, keys, a click, the wheel, a resize, the title -------------

if (part("demo")) {
  const page = await Page.open("demo", demoUrl);
  const drawn = await page.waitText("Rooms");
  const g = await page.geometry();
  ok("?demo: the grid is drawn and fills #term", drawn && fits(g), sizeNote(g));
  const bar = await page.bar();
  ok("?demo: the top bar names the version", /^matrix-rat \d+\.\d+\.\d+$/.test(bar), bar);
  const overlay = await page.overlay();
  ok("?demo: no overlay", !overlay.shown);
  const desktopBar = await page.keybarState();
  ok("?demo (fine pointer): key bar is hidden by default", desktopBar.visible === false);
  const fontOk = await page.eval("document.fonts.check('15px MatrixRatMono') && document.fonts.check('bold 15px MatrixRatMono')");
  ok("the bundled font is loaded, regular and bold", fontOk === true);

  // Visible text cursor in the browser grid (CSS class mr-cursor, moves with Left/Right,
  // hides when Help has focus, shows in modal line fields).
  await page.type("abcd");
  await page.waitText("abcd");
  await sleep(80);
  const cEnd = await page.gridCursor();
  await page.key("ArrowLeft", "ArrowLeft", 37);
  await page.key("ArrowLeft", "ArrowLeft", 37);
  await sleep(80);
  const cLeft = await page.gridCursor();
  await page.key("ArrowRight", "ArrowRight", 39);
  await sleep(80);
  const cRight = await page.gridCursor();
  await page.key("F1", "F1", 112);
  await page.waitText("This help");
  await sleep(80);
  const cHelp = await page.gridCursor();
  await page.key("Escape", "Escape", 27);
  await page.waitGone("This help");
  await page.key("c", "KeyC", 67, 2);
  await page.waitGone("abcd");
  ok("visible text cursor (.mr-cursor) in grid follows Left/Right and hides in Help",
    cEnd?.count === 1 && cLeft?.count === 1 && cRight?.count === 1 &&
    cLeft.y === cEnd.y && cLeft.x === cEnd.x - 2 && cRight.x === cEnd.x - 1 &&
    cHelp?.count === 0,
    `end=(${cEnd?.x},${cEnd?.y}) left=(${cLeft?.x},${cLeft?.y}) right=(${cRight?.x},${cRight?.y}) help=${cHelp?.count}`);

  let title = await page.title();
  for (let i = 0; i < 50 && !/^matrix-rat \(\d+\)$/.test(title); i++) {
    await sleep(100);
    title = await page.title();
  }
  ok("the title has the unread count", /^matrix-rat \(\d+\)$/.test(title), title);
  await page.screenshot("2-demo.png");

  // A key: F1 opens the help, Escape closes it.
  await page.key("F1", "F1", 112);
  const help = await page.waitText("This help");
  ok("a key reaches the app: F1 opens the help", help);
  // The browser platform hides what the browser cannot do: Quit, Suspend, search
  // everywhere (whose Ctrl-G stays the browser's).
  const helpText = await page.text();
  const hidden = ["Ctrl-Q", "Suspend to the shell", "Search all rooms"].filter((h) => helpText.includes(h));
  ok("the help lists no action the browser hides", help && hidden.length === 0, hidden.join(", ") || "none listed");
  await page.screenshot("3-help.png");
  await page.key("Escape", "Escape", 27);
  ok("Escape closes it", await page.waitGone("This help"));

  // Track defaultPrevented on bubble-phase keydown (after the shell's document listener).
  // Record the app's exact defaultPrevented decision first, then stop unprevented Ctrl
  // browser shortcuts (reload, find bar, DevTools inspector) from disrupting the rest of
  // this test page.
  await page.eval(`(() => {
    window.__keys = [];
    window.addEventListener("keydown", (e) => {
      window.__keys.push({ key: e.key, ctrl: e.ctrlKey, prevented: e.defaultPrevented });
      if (!e.defaultPrevented && e.ctrlKey) e.preventDefault();
    });
    return true;
  })()`);
  const lastKey = () => page.eval("window.__keys.at(-1) ?? null");

  // Chords bound in the browser: Ctrl-P, Ctrl-F and Ctrl-K reach the app with defaultPrevented.
  await page.key("p", "KeyP", 80, 2);
  const ctrlP = await lastKey();
  ok("Ctrl-P reaches the app with defaultPrevented: the palette",
    (await page.waitText("Command palette")) && ctrlP?.prevented === true,
    `prevented=${ctrlP?.prevented}`);
  // Typed into the palette: "quit" finds no Quit.
  for (const [ch, code, keyCode] of [["q", "KeyQ", 81], ["u", "KeyU", 85], ["i", "KeyI", 73], ["t", "KeyT", 84]]) {
    await page.key(ch, code, keyCode, 0, ch);
  }
  const typed = await page.waitText("quit", 5000);
  await sleep(300);
  const palette = await page.text();
  ok("the palette finds no Quit", typed && !palette.includes("Quit"));
  await page.screenshot("3-palette.png");
  await page.key("Escape", "Escape", 27);
  await page.waitGone("Command palette");

  await page.key("f", "KeyF", 70, 2);
  const ctrlF = await lastKey();
  ok("Ctrl-F reaches the app with defaultPrevented: find in room",
    (await page.waitText("Enter older")) && ctrlF?.prevented === true,
    `prevented=${ctrlF?.prevented}`);
  await page.key("Escape", "Escape", 27);
  await page.waitGone("Enter older");

  // Paste reaches the composer while the grid takes keys (focus is on the composer).
  // Ctrl-V itself must not be prevented so the browser fires the paste event.
  await page.key("v", "KeyV", 86, 2);
  const ctrlV = await lastKey();
  ok("Ctrl-V stays the browser's (default not prevented)", ctrlV?.prevented === false,
    `prevented=${ctrlV?.prevented}`);
  const pasteResult = await page.eval(`(() => {
    const dt = new DataTransfer();
    dt.setData("text/plain", "pasted-from-smoke");
    const ev = new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true });
    document.dispatchEvent(ev);
    return ev.defaultPrevented;
  })()`);
  const pasted = await page.waitText("pasted-from-smoke", 5000);
  ok("paste reaches the composer", pasted && pasteResult === true, `prevented=${pasteResult}`);
  // Ctrl-Shift-C (DevTools inspector) must stay the browser's and NOT clear the draft.
  await page.key("C", "KeyC", 67, 2 | 8);
  const ctrlShiftC = await lastKey();
  await sleep(150);
  ok("Ctrl-Shift-C stays the browser's and keeps the draft",
    ctrlShiftC?.prevented === false && (await page.text()).includes("pasted-from-smoke"),
    `prevented=${ctrlShiftC?.prevented}`);
  // Clear the draft with Ctrl-C (which is bound while the draft is non-empty).
  await page.key("c", "KeyC", 67, 2);
  const ctrlC = await lastKey();
  ok("Ctrl-C clears a non-empty draft",
    (await page.waitGone("pasted-from-smoke", 5000)) && ctrlC?.prevented === true,
    `prevented=${ctrlC?.prevented}`);
  // Ctrl-Shift-K (Firefox Web Console) must stay the browser's and NOT focus the filter.
  await page.key("K", "KeyK", 75, 2 | 8);
  const ctrlShiftK = await lastKey();
  ok("Ctrl-Shift-K stays the browser's (default not prevented)",
    ctrlShiftK?.prevented === false,
    `prevented=${ctrlShiftK?.prevented}`);

  await page.key("k", "KeyK", 75, 2);
  const ctrlK = await lastKey();
  for (const [ch, code, keyCode] of [["r", "KeyR", 82], ["u", "KeyU", 85], ["s", "KeyS", 83], ["t", "KeyT", 84]]) {
    await page.key(ch, code, keyCode, 0, ch);
  }
  const filtered = await page.waitFor((t) => t.includes("rust") && !t.includes("off-topic"), "room filter narrowed to rust", 5000);
  ok("Ctrl-K reaches the app with defaultPrevented: room filter",
    filtered && ctrlK?.prevented === true,
    `prevented=${ctrlK?.prevented}`);
  await page.key("Escape", "Escape", 27);
  await page.waitText("off-topic");

  // Chords the browser keeps: Ctrl-G (hidden SearchEverywhere), Ctrl-R (reload), Ctrl-Q (hidden Quit).
  await page.key("g", "KeyG", 71, 2);
  const ctrlG = await lastKey();
  await sleep(250);
  const afterG = await page.text();
  ok("Ctrl-G stays the browser's (default not prevented, no search all rooms)",
    ctrlG?.prevented === false && !afterG.includes("Search all rooms"),
    `prevented=${ctrlG?.prevented}`);

  await page.key("r", "KeyR", 82, 2);
  const ctrlR = await lastKey();
  await sleep(250);
  ok("Ctrl-R stays the browser's (default not prevented)",
    ctrlR?.prevented === false && (await page.text()).includes("Rooms"),
    `prevented=${ctrlR?.prevented}`);

  await page.key("q", "KeyQ", 81, 2);
  const ctrlQ = await lastKey();
  await sleep(300);
  const still = await page.overlay();
  ok("Ctrl-Q stays the browser's and does not close the app",
    ctrlQ?.prevented === false && !still.shown && (await page.text()).includes("Rooms"),
    `prevented=${ctrlQ?.prevented}`);

  // "Allow notifications" in the settings asks the browser, inside the click.
  await page.eval(`(() => { window.__asked = [];
    const ask = Notification.requestPermission.bind(Notification);
    Notification.requestPermission = () => {
      window.__asked.push(navigator.userActivation ? navigator.userActivation.isActive : null);
      return ask(); };
    return true; })()`);
  await page.key("F2", "F2", 113);
  const allow = (await page.waitText("Allow notifications")) ? await page.find("Allow notifications") : null;
  if (allow) {
    await page.click(allow[0], allow[1]);
    await sleep(500);
  }
  const asked = await page.eval("window.__asked");
  ok("Allow notifications asks the browser, inside the click", !!allow && asked.length === 1 && asked[0] === true,
    allow ? `asked ${asked.length} time(s), in the gesture: ${asked.join(", ") || "-"}` : "no Allow in the settings");
  // What the browser answered is in the row. (A headless browser has nobody to ask: its
  // answer is whatever `Notification.permission` says now.)
  const permission = await page.eval("Notification.permission");
  if (permission === "default") {
    ok("not answered: the row still offers Allow", (await page.text()).includes("Allow notifications"), permission);
  } else {
    const said = permission === "granted" ? "allowed" : "blocked";
    const shown = await page.waitText(said, 5000);
    ok(`the browser's answer reaches the row: ${said}, and Allow is gone`,
      shown && !(await page.text()).includes("Allow notifications"), `Notification.permission is ${permission}`);
  }
  await page.screenshot("3-settings.png");
  await page.key("Escape", "Escape", 27);
  await page.waitGone("Notification keywords");

  // A click on a room in the room list (its first 25 columns) opens it.
  const target = ["design", "off-topic", "nixos", "bob"];
  let clicked = null;
  for (const name of target) {
    const at = await page.find(` ${name}`, 0, 25);
    if (at) {
      clicked = name;
      await page.click(at[0] + g.cellW * 2, at[1]);
      break;
    }
  }
  const opened = clicked && (await page.waitFor((t) => t.split("\n")[0].includes(`#${clicked}`) || t.split("\n")[0].includes(` ${clicked} `), `${clicked} opened`));
  ok("a click reaches the app: the room clicked in the list opens", !!opened, clicked ?? "no room found");
  const after = await page.title();
  info(`title before the click: ${title}, after: ${after}`);
  await page.screenshot("4-room.png");

  // Half-block pictures in #design: timeline thumbnail and full-screen viewer.
  const designAt = await page.find(" design", 0, 25);
  if (designAt) {
    await page.click(designAt[0] + g.cellW * 2, designAt[1]);
    await page.waitFor((t) => t.split("\n")[0].includes("#design"), "#design opened");
  }
  const waitHalfblocks = async (minCells, timeout = 10000) => {
    const end = Date.now() + timeout;
    let stats = { count: 0, coloured: 0, badHtml: 0, first: null };
    while (Date.now() < end) {
      stats = await page.eval(`(() => { const g = ${GRID}; if (!g) return { count: 0, coloured: 0, badHtml: 0, first: null };
        let count = 0, coloured = 0, badHtml = 0, first = null;
        for (const row of g.children) {
          for (const s of row.children) {
            const t = s.textContent || '';
            if (/<[A-Za-z/!?]/.test(t)) badHtml++;
            if (t === '▀' || t === '▄') {
              count++;
              const st = s.getAttribute('style') || '';
              if (st.includes('color:') && st.includes('background-color:')) coloured++;
              if (!first) { const r = s.getBoundingClientRect(); first = [r.left + r.width / 2, r.top + r.height / 2]; }
            }
          }
        }
        return { count, coloured, badHtml, first }; })()`);
      if (stats.count >= minCells) return stats;
      await sleep(100);
    }
    return stats;
  };
  const inlinePic = await waitHalfblocks(100);
  ok("half-block picture renders in #design with coloured cells and valid html",
    inlinePic.count >= 100 && inlinePic.coloured === inlinePic.count && inlinePic.badHtml === 0,
    `${inlinePic.count} half-block cells, ${inlinePic.coloured} coloured, ${inlinePic.badHtml} bad`);
  await page.screenshot("4b-picture.png");

  if (inlinePic.first) {
    await page.click(inlinePic.first[0], inlinePic.first[1]);
  }
  const viewerPic = await waitHalfblocks(inlinePic.count + 1);
  const viewerTitle = (await page.text()).includes("palette.png · 1280×720");
  ok("clicking the picture opens the half-block viewer",
    viewerTitle && viewerPic.count > inlinePic.count && viewerPic.coloured === viewerPic.count && viewerPic.badHtml === 0,
    `${viewerPic.count} half-block cells in viewer`);
  await page.screenshot("4c-viewer.png");
  await page.key("Escape", "Escape", 27);
  await page.waitGone("palette.png · 1280×720");

  // Grid cell geometry (Task 128 item 4): emoji, CJK, braille spinner, and the failed-
  // image placeholder (`🖼  ...`) must keep every span at column * cellW (±0.5 px), keep
  // uniform row height/top, align the right border with plain rows above/below, and paint
  // selected-row background across both cells of wide glyphs without a hole.
  const composerCell = await page.find("3 Message");
  if (composerCell) {
    await page.click(composerCell[0], composerCell[1] + g.cellH);
  }
  await page.eval(`(() => {
    const dt = new DataTransfer();
    dt.setData("text/plain", "mix 😀🎉 你好 ⠋ 🖼  photo.jpg — too large");
    document.dispatchEvent(new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }));
    return true;
  })()`);
  await page.waitText("photo.jpg — too large", 5000);
  await page.key("Enter", "Enter", 13);
  await page.waitFor((t) => {
    const lines = t.split("\n");
    return lines.some((l) => l.includes("mix") && l.includes("photo.jpg — too large") && !l.includes("3 Message"));
  }, "mixed emoji/CJK/braille/placeholder message sent", 5000);
  // Click the sent message so it gets the selected-row background, then inspect geometry.
  const sentAt = await page.find("photo.jpg", 26);
  if (sentAt) {
    await page.click(sentAt[0], sentAt[1]);
    await sleep(150);
  }
  const gridGeom = await page.eval(`(() => {
    const g = ${GRID};
    const rootStyle = getComputedStyle(document.documentElement);
    const cssCellW = parseFloat(rootStyle.getPropertyValue("--mr-cell-w"));
    const cssCellH = parseFloat(rootStyle.getPropertyValue("--mr-cell-h"));
    const cssScale = parseFloat(rootStyle.getPropertyValue("--mr-wide-scale"));
    const rows = [...g.children];
    const gridLeft = g.getBoundingClientRect().left;
    let targetRowIdx = -1;
    let composerRowIdx = -1;
    for (let r = 0; r < rows.length; r++) {
      const txt = [...rows[r].children].map(s => s.textContent || "").join("");
      if (txt.includes("mix") && txt.includes("photo.jpg")) targetRowIdx = r;
      if (txt.includes("📎") && txt.includes("🙂")) composerRowIdx = r;
    }
    const checkRow = (r) => {
      if (r < 0 || r >= rows.length) return null;
      const spans = [...rows[r].children];
      const rowRect = rows[r].getBoundingClientRect();
      let maxLeftErr = 0, maxTopErr = 0, maxHeightErr = 0;
      const wideSpans = [];
      for (let c = 0; c < spans.length; c++) {
        const rect = spans[c].getBoundingClientRect();
        const errL = Math.abs((rect.left - gridLeft) - c * cssCellW);
        const errT = Math.abs(rect.top - rowRect.top);
        const errH = Math.abs(rect.height - cssCellH);
        if (errL > maxLeftErr) maxLeftErr = errL;
        if (errT > maxTopErr) maxTopErr = errT;
        if (errH > maxHeightErr) maxHeightErr = errH;
        if (spans[c].classList.contains("mr-wide")) {
          wideSpans.push({
            col: c,
            sym: spans[c].textContent || "",
            width: rect.width,
            bg: getComputedStyle(spans[c]).backgroundColor,
            tailMarked: spans[c + 1]?.classList.contains("mr-wide-tail") ?? false,
          });
        }
      }
      const rightEdge = spans[spans.length - 1].getBoundingClientRect().right;
      const aboveRight = r > 0 ? rows[r - 1].lastElementChild.getBoundingClientRect().right : rightEdge;
      const belowRight = r + 1 < rows.length ? rows[r + 1].lastElementChild.getBoundingClientRect().right : rightEdge;
      const plainCell = spans.slice(26).find(s => s.textContent === "m");
      return {
        row: r,
        cols: spans.length,
        maxLeftErr: +maxLeftErr.toFixed(3),
        maxTopErr: +maxTopErr.toFixed(3),
        maxHeightErr: +maxHeightErr.toFixed(3),
        borderDiffAbove: +Math.abs(rightEdge - aboveRight).toFixed(3),
        borderDiffBelow: +Math.abs(rightEdge - belowRight).toFixed(3),
        plainBg: plainCell ? getComputedStyle(plainCell).backgroundColor : null,
        wideSpans,
      };
    };
    return {
      cssCellW,
      cssCellH,
      cssScale,
      target: checkRow(targetRowIdx),
      composer: checkRow(composerRowIdx),
    };
  })()`);
  const wideSyms = (gridGeom.target?.wideSpans ?? []).map((w) => w.sym);
  const allWideWidthOk = (gridGeom.target?.wideSpans ?? []).every(
    (w) => Math.abs(w.width - gridGeom.cssCellW * 2) <= 0.5 && w.tailMarked &&
      (w.col < 26 || !gridGeom.target.plainBg || w.bg === gridGeom.target.plainBg)
  );
  ok("grid cells lock to column * cellW on emoji, CJK, braille spinner, and image placeholder rows",
    gridGeom.cssCellW > 0 && gridGeom.cssCellH > 0 &&
    gridGeom.cssScale >= 0.5 && gridGeom.cssScale <= 1.0 &&
    !!gridGeom.target && !!gridGeom.composer &&
    gridGeom.target.maxLeftErr <= 0.5 &&
    gridGeom.target.maxTopErr <= 0.5 &&
    gridGeom.target.maxHeightErr <= 0.5 &&
    gridGeom.target.borderDiffAbove <= 0.5 &&
    gridGeom.target.borderDiffBelow <= 0.5 &&
    gridGeom.composer.maxLeftErr <= 0.5 &&
    gridGeom.composer.borderDiffAbove <= 0.5 &&
    wideSyms.includes("😀") && wideSyms.includes("你") && wideSyms.includes("🖼") &&
    allWideWidthOk,
    `cell=${gridGeom.cssCellW?.toFixed(2)}x${gridGeom.cssCellH?.toFixed(2)} scale=${gridGeom.cssScale} ` +
    `targetErr=(L:${gridGeom.target?.maxLeftErr} T:${gridGeom.target?.maxTopErr} H:${gridGeom.target?.maxHeightErr} ` +
    `R:${gridGeom.target?.borderDiffAbove}/${gridGeom.target?.borderDiffBelow}) wide=[${wideSyms.join(",")}] bgMatch=${allWideWidthOk}`);
  await page.screenshot("4d-emoji-geometry.png");

  // A resize: the grid is measured and drawn again at the new size.
  await page.size(900, 600);
  const smaller = await page.waitGeometry((x) => x.columns < g.columns && x.rows < g.rows && fits(x));
  ok("a window resize draws the grid again at the new size", smaller.columns < g.columns && smaller.rows < g.rows && fits(smaller),
    `${sizeNote(g)} -> ${sizeNote(smaller)}`);
  await page.screenshot("5-resized.png");
  await page.size(1280, 800);
  const back = await page.waitGeometry((x) => x.columns === g.columns && x.rows === g.rows && fits(x));
  ok("and back", back.columns === g.columns && back.rows === g.rows && fits(back), sizeNote(back));

  // The wheel over the messages scrolls them in pixel mode (deltaMode === 0): in a small
  // window, where the messages of #rust do not fit.
  await page.size(720, 420);
  const small = await page.waitGeometry((x) => x.rows < 24 && fits(x));
  const rust = await page.find(" rust", 0, 25);
  if (rust) await page.click(rust[0] + small.cellW * 2, rust[1]);
  await page.waitFor((t) => t.split("\n")[0].includes("#rust"), "#rust opened");
  await sleep(300);
  await page.eval(`(() => {
    window.__wheels = [];
    document.getElementById("term").addEventListener("wheel", (e) => {
      window.__wheels.push({ mode: e.deltaMode, dy: e.deltaY, prevented: e.defaultPrevented });
    });
    return true;
  })()`);
  const before = await page.text();
  const [x, y] = [small.term.left + small.columns * small.cellW * 0.7, small.term.top + small.rows * small.cellH * 0.4];
  for (let i = 0; i < 3; i++) {
    await page.cmd("Input.dispatchMouseEvent", { type: "mouseWheel", x, y, deltaX: 0, deltaY: -100 });
  }
  const scrolled = await page.waitFor((t) => t !== before, "the messages to scroll", 5000);
  const wheels = await page.eval("window.__wheels");
  const pixelWheel = wheels.length >= 3 && wheels.every((w) => w.mode === 0 && w.prevented === true);
  ok("the wheel in pixel mode scrolls the messages", scrolled && pixelWheel,
    `${sizeNote(small)}, ${wheels.length} events, mode=${wheels[0]?.mode ?? "-"}`);
  await page.screenshot("6-wheel.png");
}

// --- 2b. Touch: tap selects, long press opens context menu, swipe scrolls, page fixed --

if (part("touch")) {
  // A finger as the pointer from the start: the top bar is taller then (32 px, style.css),
  // which ratzilla must measure when it makes the grid.
  const page = await Page.open("touch", null, 720, 420);
  await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 2 });
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  const g = await page.waitGeometry((x) => x.rows > 0 && fits(x));

  const css = await page.eval(`(() => {
    const term = getComputedStyle(document.getElementById("term"));
    const body = getComputedStyle(document.body);
    return { touchAction: term.touchAction, overscroll: body.overscrollBehavior };
  })()`);
  ok("CSS locks overscroll and keeps pinch-zoom on #term",
    css.touchAction === "pinch-zoom" && css.overscroll === "none",
    `touch-action=${css.touchAction}, overscroll=${css.overscroll}`);

  // Tap on #rust in the room list opens it.
  const rust = await page.find(" rust", 0, 25);
  if (rust) await page.tap(rust[0] + g.cellW * 2, rust[1], 1);
  const openedRust = !!rust && (await page.waitFor((t) => t.split("\n")[0].includes("#rust"), "#rust tapped open"));

  // A message's own text in the timeline (to the right of the sidebar), never a divider
  // line or a border: whatever the number of rows, a tap on it selects the message.
  const msgPoint = await page.eval(`(() => {
    const g = ${GRID}; if (!g) return null;
    const rows = [...g.children];
    for (let r = 1; r < rows.length - 4; r++) {
      const cells = [...rows[r].children];
      const line = cells.map((s) => s.textContent || " ").join("");
      const c = line.indexOf("Good to know", 26);
      if (c >= 0) {
        const rect = cells[c].getBoundingClientRect();
        return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2, row: r, col: c,
          bg: getComputedStyle(cells[c]).backgroundColor };
      }
    }
    return null;
  })()`);
  let selected = false;
  if (msgPoint) {
    await page.tap(msgPoint.x, msgPoint.y, 2);
    for (let i = 0; i < 30; i++) {
      await sleep(100);
      const nowBg = await page.eval(`(() => {
        const g = ${GRID};
        const cell = g?.children[${msgPoint.row}]?.children[${msgPoint.col}];
        return cell ? getComputedStyle(cell).backgroundColor : null;
      })()`);
      if (nowBg && nowBg !== msgPoint.bg) {
        selected = true;
        break;
      }
    }
  }
  ok("touch tap selects a room and a message", openedRust && selected,
    msgPoint ? `row ${msgPoint.row} col ${msgPoint.col}` : "no message cell");

  // Long press (600 ms) on the message opens the context menu.
  const beforeMenu = await page.text();
  if (msgPoint) {
    await page.longPress(msgPoint.x, msgPoint.y, 600, 3);
  }
  const menuOpened = !!msgPoint && (await page.waitFor((t) => t.includes("Reply") && t.includes("Copy"), "context menu after long press", 5000));
  ok("touch long press opens the context menu", menuOpened);
  await page.screenshot("6b-long-press.png");
  await page.key("Escape", "Escape", 27);
  await page.waitFor((t) => t === beforeMenu, "context menu closed", 5000);

  // Vertical swipe down scrolls toward older messages while the page never scrolls.
  const beforeSwipe = await page.text();
  const swipeX = g.term.left + g.columns * g.cellW * 0.7;
  const startY = g.term.top + g.rows * g.cellH * 0.25;
  const endY = startY + g.cellH * 8;
  await page.swipe(swipeX, startY, endY, 10, 4);
  const swiped = await page.waitFor((t) => t !== beforeSwipe, "messages to scroll on swipe", 5000);
  const offset = await page.eval("({ x: window.scrollX, y: window.scrollY })");
  ok("touch swipe scrolls the messages and keeps page scroll offset at 0",
    swiped && offset.x === 0 && offset.y === 0,
    `scroll=(${offset.x},${offset.y})`);
}

// --- 2c. Key bar and visual viewport -------------------------------------------------

if (part("keybar")) {
  // Forced key bar on a desktop-sized page (mr.keybar = "always"): test all bar actions,
  // pointerdown preventDefault (focus preservation), Ctrl/Alt latch & lock cycles.
  const page = await Page.open("keybar", null, 900, 600);
  await page.navigate(pageUrl);
  await page.eval("localStorage.setItem('mr.keybar', 'always')");
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  const g = await page.waitGeometry((x) => x.rows > 0 && x.keybar !== null && fits(x));
  const kb = await page.keybarState();
  const expectedKeys = ["esc", "tab", "ctrl", "alt", "left", "up", "down", "right", "palette"];
  const barFits = kb.visible && Math.abs(kb.height - 44) < 0.5 &&
    g.keybar !== null && Math.abs(g.keybar.top - g.term.bottom) < 0.5 &&
    JSON.stringify(kb.buttons) === JSON.stringify(expectedKeys);
  ok("key bar (mr.keybar=always): 9 buttons, fixed 44 px height directly below #term",
    barFits && fits(g), `${sizeNote(g)}, keybar=${kb.height}px`);

  // Record pointerdown defaultPrevented on #keybar and verify bar buttons never steal focus.
  await page.eval(`(() => {
    window.__kbDown = [];
    document.getElementById('keybar').addEventListener('pointerdown', (e) => {
      window.__kbDown.push(e.defaultPrevented);
    });
    return true;
  })()`);

  // ☰ opens the command palette (ShellCommand::Palette); Esc closes it.
  await page.pressBar("palette");
  const openedPalette = await page.waitText("Command palette");
  const activeAfterBar = await page.eval("document.activeElement?.tagName ?? ''");
  const preventedPalette = await page.eval("window.__kbDown.at(-1) === true");
  ok("key bar ☰ opens command palette via pointerdown preventDefault without stealing focus",
    openedPalette && preventedPalette && activeAfterBar !== "BUTTON",
    `prevented=${preventedPalette}, active=${activeAfterBar}`);
  await page.pressBar("esc");
  ok("key bar Esc closes the command palette", await page.waitGone("Command palette"));

  // Latched Ctrl + physical 'p' opens palette and clears the latch; next 'p' types plain 'p'.
  await page.pressBar("ctrl");
  const ctrlLatched = await page.keybarState();
  await page.screenshot("6c-keybar.png");
  await page.key("p", "KeyP", 80, 0, "p");
  const paletteFromLatch = await page.waitText("Command palette");
  const ctrlAfter = await page.keybarState();
  for (const [ch, code, keyCode] of [["p", "KeyP", 80], ["x", "KeyX", 88], ["q", "KeyQ", 81]]) {
    await page.key(ch, code, keyCode, 0, ch);
  }
  const plainTyped = await page.waitText("pxq", 5000);
  ok("latched Ctrl + p opens palette, clears latch, and next p types plainly",
    ctrlLatched.ctrl?.state === "latched" && ctrlLatched.ctrl?.pressed === "true" &&
    paletteFromLatch && ctrlAfter.ctrl?.state === "off" && ctrlAfter.ctrl?.pressed === "false" &&
    plainTyped,
    `before=${ctrlLatched.ctrl?.state}/${ctrlLatched.ctrl?.pressed}, after=${ctrlAfter.ctrl?.state}/${ctrlAfter.ctrl?.pressed}`);
  await page.pressBar("esc");
  await page.waitGone("Command palette");

  // Double-tap Ctrl locks it across bar arrows (Ctrl-Down switches room); 3rd tap releases.
  const headerBefore = (await page.text()).split("\n")[0];
  await page.pressBar("ctrl");
  await page.pressBar("ctrl");
  const ctrlLocked = await page.keybarState();
  await page.pressBar("down");
  const switchedRoom = await page.waitFor((t) => t.split("\n")[0] !== headerBefore, "room switched by locked Ctrl-Down", 5000);
  const stillLocked = await page.keybarState();
  await page.pressBar("ctrl");
  const ctrlReleased = await page.keybarState();
  ok("double-tap Ctrl locks across bar ↓ (Ctrl-Down) and 3rd tap releases",
    ctrlLocked.ctrl?.state === "locked" && ctrlLocked.ctrl?.pressed === "true" &&
    switchedRoom && stillLocked.ctrl?.state === "locked" &&
    ctrlReleased.ctrl?.state === "off" && ctrlReleased.ctrl?.pressed === "false",
    `${ctrlLocked.ctrl?.state} -> ${stillLocked.ctrl?.state} -> ${ctrlReleased.ctrl?.state}`);

  // Latched Alt + bar ← sends Alt-Left (focuses Sidebar) and clears the latch.
  await page.pressBar("alt");
  const altLatched = await page.keybarState();
  await page.pressBar("left");
  const altAfter = await page.keybarState();
  // With Sidebar focused, typing "rust" filters out "off-topic".
  for (const [ch, code, keyCode] of [["r", "KeyR", 82], ["u", "KeyU", 85], ["s", "KeyS", 83], ["t", "KeyT", 84]]) {
    await page.key(ch, code, keyCode, 0, ch);
  }
  const sidebarFocused = await page.waitFor((t) => t.includes("rust") && !t.includes("off-topic"), "Alt-Left focused sidebar filter", 5000);
  ok("latched Alt + bar ← sends Alt-Left (focuses sidebar) and clears latch",
    altLatched.alt?.state === "latched" && altLatched.alt?.pressed === "true" &&
    altAfter.alt?.state === "off" && altAfter.alt?.pressed === "false" && sidebarFocused,
    `before=${altLatched.alt?.state}, after=${altAfter.alt?.state}`);
  await page.pressBar("esc");
  await page.waitText("off-topic");
  // Tab from Sidebar cycles focus cleanly (bar Tab reaches the app).
  await page.pressBar("tab");
  await page.pressBar("tab");
  for (const [ch, code, keyCode] of [
    ["t", "KeyT", 84], ["a", "KeyA", 65], ["b", "KeyB", 66],
    ["-", "Minus", 189], ["o", "KeyO", 79], ["k", "KeyK", 75],
  ]) {
    await page.key(ch, code, keyCode, 0, ch);
  }
  ok("key bar Tab cycles focus back to composer", await page.waitText("tab-ok", 5000));
}

if (part("viewport")) {
  // Phone-sized coarse pointer page: key bar appears automatically via matchMedia, and
  // visualViewport shrinking (iOS soft keyboard without window resize, plus CDP metrics)
  // gives fewer grid rows while keeping the key bar and composer visible.
  const page = await Page.open("viewport", null, 390, 844);
  await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await page.size(390, 844, true);
  await page.navigate(demoUrl);
  // Wait for the demo chat to render (composer icons appear in narrow chat view).
  await page.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on phone");
  const full = await page.waitGeometry((x) => x.rows > 25 && x.keybar !== null && x.field !== null && fits(x));
  const coarse = await page.eval("window.matchMedia('(pointer: coarse)').matches");
  const kbAuto = await page.keybarState();
  const fldAuto = await page.fieldState();
  ok("coarse pointer shows key bar and text field automatically without overrides",
    coarse === true && kbAuto.visible === true && full.keybar !== null &&
    fldAuto.visible === true && full.field !== null && Math.abs(full.field.height - 52) < 0.5 &&
    fits(full),
    `coarse=${coarse}, ${sizeNote(full)}, field=${fldAuto.height}px`);

  // Type a marker in the composer so we can verify the composer stays visible when shrunk.
  for (const [ch, code, keyCode] of [
    ["s", "KeyS", 83], ["t", "KeyT", 84], ["a", "KeyA", 65], ["y", "KeyY", 89],
    ["-", "Minus", 189], ["v", "KeyV", 86], ["i", "KeyI", 73], ["s", "KeyS", 83],
  ]) {
    await page.key(ch, code, keyCode, 0, ch);
  }
  const hasDraft = await page.waitText("stay-vis", 5000);

  // Simulate iOS soft keyboard: shrink ONLY window.visualViewport (no native window resize)
  // and dispatch visualViewport 'resize' with an offsetTop shift.
  await page.eval(`(() => {
    const vv = window.visualViewport;
    window.__vv = { width: 390, height: 440, offsetTop: 12, offsetLeft: 0, scale: 1 };
    for (const prop of ["width", "height", "offsetTop", "offsetLeft", "scale"]) {
      Object.defineProperty(vv, prop, { configurable: true, get: () => window.__vv[prop] });
    }
    vv.dispatchEvent(new Event("resize"));
    return true;
  })()`);
  const vvShrunk = await page.waitGeometry((x) => x.rows > 0 && x.rows < full.rows - 10 && fits(x));
  const vvProps = await page.eval(`(() => {
    const s = document.documentElement.style;
    return { h: s.getPropertyValue('--vv-height'), top: s.getPropertyValue('--vv-top') };
  })()`);
  const composerStillVisible = hasDraft && (await page.text()).includes("stay-vis");
  const barAtBottom = vvShrunk.keybar !== null && vvShrunk.field !== null &&
    Math.abs(vvShrunk.keybar.top - vvShrunk.term.bottom) < 0.5 &&
    Math.abs(vvShrunk.field.top - vvShrunk.keybar.bottom) < 0.5 &&
    Math.abs(vvShrunk.field.bottom - 452) < 1.5;
  ok("visualViewport shrink (no window resize) reduces rows and keeps key bar, field & composer visible",
    vvShrunk.rows < full.rows && fits(vvShrunk) && barAtBottom && composerStillVisible &&
    vvProps.h === "440px" && vvProps.top === "12px",
    `${sizeNote(full)} -> ${sizeNote(vvShrunk)}, vv=${vvProps.h}@${vvProps.top}`);

  // Clean 0-offset shrunk visual viewport screenshot (simulating soft keyboard below y=440).
  await page.eval(`(() => {
    window.__vv.offsetTop = 0;
    window.visualViewport.dispatchEvent(new Event("scroll"));
    return true;
  })()`);
  await sleep(150);
  await page.screenshot("6d-viewport.png");

  // Pinch-zoom (scale > 1.01) drops --vv-height so body keeps its full layout size.
  await page.eval(`(() => {
    window.__vv.scale = 2.0;
    window.__vv.height = 220;
    window.visualViewport.dispatchEvent(new Event("resize"));
    return true;
  })()`);
  const zoomed = await page.waitGeometry((x) => x.rows === full.rows && fits(x));
  const vvZoomed = await page.eval("document.documentElement.style.getPropertyValue('--vv-height')");
  ok("pinch-zoom drops --vv-height and keeps full grid rows",
    vvZoomed === "" && zoomed.rows === full.rows && fits(zoomed),
    `${sizeNote(zoomed)}, --vv-height=${JSON.stringify(vvZoomed)}`);

  // Restore native visualViewport properties and verify real CDP device metrics shrink too.
  await page.eval(`(() => {
    for (const prop of ["width", "height", "offsetTop", "offsetLeft", "scale"]) {
      delete window.visualViewport[prop];
    }
    return true;
  })()`);
  await page.size(390, 460, true);
  const cdpShrunk = await page.waitGeometry((x) => x.rows > 0 && x.rows < full.rows - 10 && fits(x));
  const cdpComposer = (await page.text()).includes("stay-vis");
  ok("CDP device metrics shrink reduces rows and keeps key bar, field & composer visible",
    cdpShrunk.rows < full.rows && fits(cdpShrunk) && cdpComposer &&
    cdpShrunk.keybar !== null && cdpShrunk.field !== null &&
    Math.abs(cdpShrunk.field.bottom - 460) < 1.5,
    `${sizeNote(full)} -> ${sizeNote(cdpShrunk)}`);
}

// --- 2d. Native text field and Send button (step 15) ---------------------------------

if (part("field")) {
  // Desktop fine pointer hides #field by default; mr.text_field = "always" shows it.
  const desk = await Page.open("field-desk", demoUrl, 900, 600);
  await desk.waitText("Rooms");
  const deskDefault = await desk.fieldState();
  ok("desktop fine pointer hides #field by default",
    deskDefault.visible === false && deskDefault.height === 0,
    `visible=${deskDefault.visible}`);

  await desk.eval("localStorage.setItem('mr.text_field', 'always')");
  await desk.navigate(demoUrl);
  await desk.waitText("Rooms");
  const deskAlwaysG = await desk.waitGeometry((x) => x.rows > 0 && x.field !== null && fits(x));
  const deskAlways = await desk.fieldState();
  ok("mr.text_field=always shows 52 px #field on desktop with 16 px font and Send label",
    deskAlways.visible && Math.abs(deskAlways.height - 52) < 0.5 &&
    deskAlways.ta?.fontSize === "16px" && deskAlways.send?.text === "Send" &&
    fits(deskAlwaysG),
    `${sizeNote(deskAlwaysG)}, h=${deskAlways.height}px, font=${deskAlways.ta?.fontSize}`);
  await desk.close();

  // Phone coarse pointer: tap on composer focuses #field-text synchronously, IME / insertText
  // updates the engine, Send keeps open open and closed closed, beforeinput joins Ctrl latch.
  const phone = await Page.open("field-phone", null, 390, 844);
  await phone.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await phone.size(390, 844, true);
  await phone.navigate(demoUrl);
  await phone.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on phone");
  const g = await phone.waitGeometry((x) => x.rows > 25 && x.keybar !== null && x.field !== null && fits(x));
  const initial = await phone.fieldState();
  ok("phone shows #field automatically without unsolicited initial focus",
    initial.visible && Math.abs(initial.height - 52) < 0.5 &&
    initial.ta?.fontSize === "16px" && initial.ta?.enterHint === "enter" &&
    initial.activeId !== "field-text" &&
    initial.send?.text === "Send" && initial.send?.disabled === false,
    `active=${initial.activeId || "-"}, enterHint=${initial.ta?.enterHint}, send=${initial.send?.text}`);

  // Tap directly on the composer area at the bottom of #term: must focus #field-text synchronously.
  const composerY = g.term.top + (g.rows - 1.5) * g.cellH;
  const composerX = g.term.left + (g.columns * 0.5) * g.cellW;
  await phone.tap(composerX, composerY, 10);
  await sleep(100);
  const afterTap = await phone.fieldState();
  ok("touch tap on composer in #term synchronously focuses #field-text",
    afterTap.activeId === "field-text",
    `active=${afterTap.activeId || "-"}`);

  // Type plain text via CDP Input.insertText, then IME composition + commit.
  // Wide CJK glyphs occupy two grid cells in ratzilla (the trailing cell is empty, which
  // `page.text()` joins as a space), so match `hello` + `你` + `好` allowing spacer cells.
  await phone.cmd("Input.insertText", { text: "hello " });
  await phone.cmd("Input.imeSetComposition", { text: "nihao", selectionStart: 5, selectionEnd: 5 });
  await sleep(80);
  await phone.cmd("Input.insertText", { text: "你好" });
  const typedReachedEngine = await phone.waitFor((t) => /hello\s+你\s*好/.test(t), "hello 你好 in composer", 5000);
  const duringDraft = await phone.fieldState();
  ok("CDP insertText and IME composition reach the engine and preserve #field-text value",
    typedReachedEngine && duringDraft.ta?.value === "hello 你好" && duringDraft.activeId === "field-text",
    `value=${JSON.stringify(duringDraft.ta?.value)}`);
  await phone.screenshot("6e-field-phone.png");

  // Record pointerdown preventDefault on #field-send.
  await phone.eval(`(() => {
    window.__sendDown = [];
    document.getElementById('field-send').addEventListener('pointerdown', (e) => {
      window.__sendDown.push(e.defaultPrevented);
    });
    return true;
  })()`);

  // Tapping Send submits the message, clears #field-text, and keeps #field-text focused.
  await phone.pressSend(11);
  await sleep(150);
  const afterSendOpen = await phone.fieldState();
  const sendPrevented = await phone.eval("window.__sendDown.at(-1) === true");
  ok("Send button pointerdown preventDefault sends message, clears field, and keeps keyboard open",
    sendPrevented && afterSendOpen.activeId === "field-text" && afterSendOpen.ta?.value === "",
    `prevented=${sendPrevented}, active=${afterSendOpen.activeId}, len=${afterSendOpen.ta?.value?.length}`);

  // Soft-keyboard Enter in Composer inserts a line break instead of sending (both
  // beforeinput insertLineBreak and virtual-keyboard keydown Enter with empty code);
  // only Send sends; hardware keyboard Enter (code="Enter") still sends as in terminal.
  await phone.cmd("Input.insertText", { text: "line-one" });
  await phone.waitText("line-one", 5000);
  const softEnter = await phone.eval(`(() => {
    const ta = document.getElementById('field-text');
    const kd = new KeyboardEvent('keydown', { key: 'Enter', code: '', keyCode: 13, cancelable: true, bubbles: true });
    ta.dispatchEvent(kd);
    const bi = new InputEvent('beforeinput', { inputType: 'insertLineBreak', cancelable: true, bubbles: true });
    ta.dispatchEvent(bi);
    return { kdPrevented: kd.defaultPrevented, biPrevented: bi.defaultPrevented };
  })()`);
  await phone.cmd("Input.insertText", { text: "\nline-two" });
  const hasTwoLines = await phone.waitFor((t) => t.includes("line-one") && t.includes("line-two"), "multi-line draft in composer", 5000);
  const multiDraft = await phone.fieldState();
  // Keybar arrows move the visible grid cursor on phone too.
  await sleep(80);
  const pCur0 = await phone.gridCursor();
  await phone.pressBar("left", 19);
  await sleep(80);
  const pCurL = await phone.gridCursor();
  await phone.pressBar("right", 20);
  await sleep(80);
  const pCurR = await phone.gridCursor();
  ok("phone composer: soft-keyboard Enter allows line breaks and keybar arrows move grid cursor",
    softEnter.kdPrevented === false && softEnter.biPrevented === false &&
    hasTwoLines && multiDraft.ta?.value === "line-one\nline-two" &&
    pCur0?.count === 1 && pCurL?.count === 1 && pCurR?.count === 1 &&
    pCurL.x === pCur0.x - 1 && pCurR.x === pCur0.x,
    `kdPrev=${softEnter.kdPrevented}, biPrev=${softEnter.biPrevented}, cur=(${pCur0?.x}->${pCurL?.x}->${pCurR?.x})`);
  // Send button sends the multi-line message and clears the field.
  await phone.pressSend(21);
  await sleep(150);

  // Hardware keyboard Enter (code="Enter") in Composer still sends immediately.
  await phone.cmd("Input.insertText", { text: "hw-enter-msg" });
  await phone.waitText("hw-enter-msg", 5000);
  await phone.key("Enter", "Enter", 13);
  await sleep(150);
  const afterHwEnter = await phone.fieldState();
  ok("hardware keyboard Enter (code=Enter) in Composer still sends and clears field",
    afterHwEnter.ta?.value === "" && afterHwEnter.activeId === "field-text",
    `len=${afterHwEnter.ta?.value?.length}, active=${afterHwEnter.activeId}`);

  // Key-bar Ctrl latch joined with soft-keyboard beforeinput("P") -> opens Command palette,
  // does not insert 'P', updates Send label to "Run", clears Ctrl latch.
  await phone.pressBar("ctrl", 12);
  const latchBefore = await phone.keybarState();
  const latchPrevented = await phone.eval(`(() => {
    const ta = document.getElementById('field-text');
    const ev = new InputEvent('beforeinput', { inputType: 'insertText', data: 'P', cancelable: true, bubbles: true });
    ta.dispatchEvent(ev);
    return ev.defaultPrevented;
  })()`);
  const paletteOpened = await phone.waitText("Command palette", 5000);
  const paletteField = await phone.fieldState();
  const paletteCur = await phone.gridCursor();
  const latchAfter = await phone.keybarState();
  ok("beforeinput joins keybar Ctrl latch: cancels 'P', opens palette, updates Send to Run",
    latchBefore.ctrl?.state === "latched" && latchPrevented === true && paletteOpened &&
    paletteField.ta?.value === "" && paletteField.ta?.placeholder === "Find a command" &&
    paletteField.ta?.enterHint === "go" && paletteField.send?.text === "Run" &&
    paletteCur?.count === 1 && latchAfter.ctrl?.state === "off",
    `prevented=${latchPrevented}, send=${paletteField.send?.text}, cur=${paletteCur?.count}, latch=${latchAfter.ctrl?.state}`);

  // In a Line field (Command palette), soft-keyboard beforeinput(insertLineBreak) DOES
  // prevent newline and submits (selecting the top command).
  await phone.cmd("Input.insertText", { text: "help" });
  await sleep(80);
  const lineBreakPrevented = await phone.eval(`(() => {
    const ta = document.getElementById('field-text');
    const ev = new InputEvent('beforeinput', { inputType: 'insertLineBreak', cancelable: true, bubbles: true });
    ta.dispatchEvent(ev);
    return ev.defaultPrevented;
  })()`);
  const helpFromPalette = await phone.waitText("This help", 5000);
  ok("Line field (palette): soft-keyboard beforeinput(insertLineBreak) submits",
    lineBreakPrevented === true && helpFromPalette,
    `prevented=${lineBreakPrevented}`);
  await phone.pressBar("esc", 13);
  await phone.waitGone("This help", 5000);

  // Tapping a message in the timeline blurs #field-text and hides grid cursor; tapping Send
  // while blurred keeps it blurred.
  const msgX = g.term.left + g.columns * 0.5 * g.cellW;
  const msgY = g.term.top + g.rows * 0.4 * g.cellH;
  await phone.tap(msgX, msgY, 14);
  await sleep(150);
  const afterTimelineTap = await phone.fieldState();
  const timelineCur = await phone.gridCursor();
  await phone.pressSend(15);
  await sleep(100);
  const afterSendClosed = await phone.fieldState();
  ok("tapping timeline blurs #field-text and hides cursor, and tapping Send while closed keeps keyboard closed",
    afterTimelineTap.activeId !== "field-text" && timelineCur?.count === 0 &&
    afterSendClosed.activeId !== "field-text",
    `timeline=${afterTimelineTap.activeId || "-"}, cur=${timelineCur?.count}, sendClosed=${afterSendClosed.activeId || "-"}`);

  // Tapping #field-text directly refocuses Composer (ShellCommand::FocusText).
  const fieldCenter = await phone.eval(`(() => {
    const r = document.getElementById('field-text').getBoundingClientRect();
    return [r.left + r.width / 2, r.top + r.height / 2];
  })()`);
  await phone.tap(fieldCenter[0], fieldCenter[1], 16);
  await sleep(100);
  const afterDirectTap = await phone.fieldState();
  ok("tapping #field-text directly focuses it and activates Composer",
    afterDirectTap.activeId === "field-text",
    `active=${afterDirectTap.activeId || "-"}`);

  // Login screen on phone: tapping Login input focuses #field-text, Next advances to
  // Password swapping to <input id="field-secret" type="password"> with no autofill leaks
  // while keeping focus open, and leaving Password immediately clears #field-secret.
  await phone.navigate(pageUrl);
  await phone.waitText("Log in to Matrix", 20000);
  const loginInit = await phone.fieldState();
  const loginFieldPt = await phone.find("Username");
  if (loginFieldPt) {
    await phone.tap(loginFieldPt[0] + g.cellW * 10, loginFieldPt[1], 17);
    await sleep(100);
  }
  const onUser = await phone.fieldState();
  await phone.cmd("Input.insertText", { text: "alice" });
  await sleep(80);
  // Tap Send ("Next") while focused -> swaps to #field-secret type=password synchronously!
  await phone.pressSend(18);
  await sleep(120);
  const onPass = await phone.fieldState();
  secret("pw-smoke-field-test");
  await phone.cmd("Input.insertText", { text: "pw-smoke-field-test" });
  await sleep(100);
  const passTyped = await phone.fieldState();
  await phone.screenshot("6f-field-password.png");
  // Leave Password via Shift-Tab -> #field-secret must be cleared immediately and hidden.
  await phone.key("Tab", "Tab", 9, 8);
  await sleep(120);
  const leftPass = await phone.fieldState();
  ok("Login screen: tap focuses Username, Next swaps to password input keeping keyboard open, leaving wipes secret",
    loginInit.send?.text === "Next" && onUser.activeId === "field-text" &&
    onPass.activeId === "field-secret" && !onPass.sec?.hidden && onPass.ta?.hidden &&
    onPass.sec?.type === "password" && onPass.sec?.autocomplete === "off" &&
    onPass.sec?.autocorrect === "off" && onPass.sec?.autocapitalize === "off" &&
    onPass.sec?.spellcheck === "false" && onPass.sec?.fontSize === "16px" &&
    onPass.send?.text === "Log in" && passTyped.sec?.valueLen === 19 &&
    leftPass.sec?.hidden === true && leftPass.sec?.valueLen === 0 &&
    leftPass.activeId === "field-text",
    `user=${onUser.activeId}, pass=${onPass.activeId}/${onPass.sec?.type}/${onPass.send?.text}, typedLen=${passTyped.sec?.valueLen}, leftLen=${leftPass.sec?.valueLen}`);
  await phone.close();
}

// --- 3. In a frame: refused ----------------------------------------------------------

if (part("framed")) {
  // A page of the same origin without the page's content security policy (smoke.sh's
  // /frame-check) holds the demo in a frame.
  const page = await Page.open("framed", new URL("frame-check", pageUrl).href);
  let framed = null;
  for (let i = 0; i < 100 && !framed?.shown; i++) {
    await sleep(100);
    framed = await page.eval(`(() => { const d = document.getElementById('framed')?.contentDocument;
      const o = d?.getElementById('overlay'); if (!o) return null;
      return { shown: !o.hidden, text: d.getElementById('overlay-text').textContent,
        grid: !!d.getElementById('term_ratzilla_grid') }; })()`);
  }
  ok("in a frame the page refuses to run", !!framed?.shown && !framed.grid && framed.text.includes("page of its own"),
    framed?.text ?? "no frame");
  await page.screenshot("7-framed.png");
}

// --- 4. Stored settings and the colour scheme ----------------------------------------

if (part("scheme")) {
  const chromeColors = `(() => {
    const bg = (id) => {
      const el = id === 'body' ? document.body : document.getElementById(id);
      return el ? getComputedStyle(el).backgroundColor : null;
    };
    const metaLight = document.getElementById('theme-color-light')?.getAttribute('content') ?? null;
    const metaDark = document.getElementById('theme-color-dark')?.getAttribute('content') ?? null;
    return {
      body: bg('body'),
      bar: bg('bar'),
      keybar: bg('keybar'),
      field: bg('field'),
      fieldText: bg('field-text'),
      send: bg('field-send'),
      metaLight,
      metaDark,
    };
  })()`;

  // Empty mr.config + prefers-color-scheme: light -> default partner is rat-light (newsprint
  // paper #f4f1ea / surface #e9e5da), and the page frame around the grid (body, #bar,
  // #keybar, #field, #field-send, theme-color) follows rat-light; switching to dark moves
  // both grid and page frame back to rat-dark (#16161d / #1f1f28).
  const frame = await Page.open("scheme-frame", null, 390, 844, "light");
  await frame.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await frame.size(390, 844, true);
  await frame.navigate(demoUrl);
  await frame.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn in rat-light");
  let lightGrid = await frame.background();
  for (let i = 0; i < 40 && lightGrid !== "rgb(244, 241, 234)"; i++) {
    await sleep(100);
    lightGrid = await frame.background();
  }
  const lightChrome = await frame.eval(chromeColors);
  ok("with empty mr.config on light scheme, grid and page chrome follow rat-light paper",
    lightGrid === "rgb(244, 241, 234)" && lightChrome.body === "rgb(244, 241, 234)" &&
    lightChrome.bar === "rgb(233, 229, 218)" && lightChrome.keybar === "rgb(233, 229, 218)" &&
    lightChrome.field === "rgb(233, 229, 218)" && lightChrome.fieldText === "rgb(244, 241, 234)" &&
    lightChrome.send === "rgb(36, 71, 107)" &&
    lightChrome.metaLight === "#e9e5da" && lightChrome.metaDark === "#e9e5da",
    `grid=${lightGrid}, bar=${lightChrome.bar}, send=${lightChrome.send}, meta=${lightChrome.metaLight}`);
  await frame.screenshot("8b-rat-light-phone.png");

  await frame.scheme("dark");
  let darkGrid = lightGrid;
  for (let i = 0; i < 50 && darkGrid !== "rgb(22, 22, 29)"; i++) {
    await sleep(100);
    darkGrid = await frame.background();
  }
  const darkChrome = await frame.eval(chromeColors);
  ok("switching to dark moves both grid and page chrome to rat-dark",
    darkGrid === "rgb(22, 22, 29)" && darkChrome.body === "rgb(22, 22, 29)" &&
    darkChrome.bar === "rgb(31, 31, 40)" && darkChrome.keybar === "rgb(31, 31, 40)" &&
    darkChrome.field === "rgb(31, 31, 40)" && darkChrome.fieldText === "rgb(22, 22, 29)" &&
    darkChrome.send === "rgb(127, 180, 202)" &&
    darkChrome.metaDark === "#1f1f28" && darkChrome.metaLight === "#1f1f28",
    `grid=${darkGrid}, bar=${darkChrome.bar}, send=${darkChrome.send}, meta=${darkChrome.metaDark}`);
  await frame.close();

  // The settings come from the browser's storage (mr.config): a theme for a light system.
  const page = await Page.open("scheme", null, 1280, 800, "dark");
  await page.navigate(pageUrl);
  await page.eval(`localStorage.setItem('mr.config', 'theme_light = "solarized-light"\\n')`);
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  const dark = await page.background();
  await page.scheme("light");
  let light = dark;
  for (let i = 0; i < 50 && light === dark; i++) {
    await sleep(100);
    light = await page.background();
  }
  const solChrome = await page.eval(chromeColors);
  ok("the stored settings are read and the theme and page bar follow the system's scheme",
    light === "rgb(253, 246, 227)" && solChrome.bar === "rgb(238, 232, 213)",
    `${dark} -> ${light}, bar=${solChrome.bar}`);
  await page.screenshot("8-light.png");
  await page.scheme("dark");
  let again = light;
  for (let i = 0; i < 50 && again === light; i++) {
    await sleep(100);
    again = await page.background();
  }
  const backChrome = await page.eval(chromeColors);
  ok("and back to dark", again === dark && backChrome.bar === "rgb(31, 31, 40)",
    `${again}, bar=${backChrome.bar}`);
}

// --- 5. The session: login, reload, soft logout, logout ------------------------------

if (sessionUrl && part("session")) {
  const page = await Page.open("session", sessionUrl);
  ok("session page: the login screen", await page.waitText("Log in to Matrix", 60000));
  // The dev homeserver behind the page's own origin; its test account.
  const homeserver = new URL(sessionUrl).origin;
  await page.clearField();
  await page.type(homeserver);
  await page.key("Tab", "Tab", 9);
  await page.type("alice");
  await page.key("Tab", "Tab", 9);
  await page.type("alicepass");
  secret("alicepass");
  await page.key("Enter", "Enter", 13);
  // The status line's "synced" and the account's rooms in the list (the test account has
  // some; before the first sync the app shows an empty list).
  const synced = (t) => t.includes("● synced") && !t.includes("no rooms yet") &&
    !t.includes("Log in to Matrix") && !t.includes("Re-authenticate");
  const loggedIn = await page.waitFor(synced, "the synced room list", 60000);
  ok("a password login shows the room list", loggedIn);
  // The list fills as the sync goes on: the picture a little later.
  await sleep(3000);
  await page.screenshot("9-logged-in.png");

  // What the login kept: read here, compared, never printed.
  const read = `(() => { let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
    return { r, p: localStorage.getItem('mr.passphrase') }; })()`;
  const dbs = `indexedDB.databases().then((l) => l.map((d) => d.name))`;
  const { r: record, p: passphrase } = await page.eval(read);
  const names = await page.eval(dbs);
  if (record) {
    secret(record.store, record.tokens?.access, record.tokens?.refresh);
    secrets.push(record.user, record.device);
  }
  if (passphrase) secret(passphrase);
  ok("the record: format 1, a password login, its tokens, new stores",
    record?.version === 1 && record?.login?.kind === "password" && !!record?.tokens?.access &&
    /^mr-[0-9a-f]{24}$/.test(record?.store ?? "") && !record?.soft_logout);
  ok("the passphrase is random and kept apart", /^[0-9a-f]{64}$/.test(passphrase ?? ""));
  const ours = names.filter((n) => record && n.startsWith(`${record.store}::`));
  ok("the stores are in IndexedDB under the record's prefix", ours.length >= 2, `${ours.length} databases`);

  // A reload restores the session: no login screen.
  await page.navigate(sessionUrl);
  let sawLogin = false;
  const restored = await page.waitFor((t) => {
    sawLogin ||= t.includes("Log in to Matrix");
    return synced(t);
  }, "the restored session's sync", 60000);
  const again = await page.eval(read);
  ok("a reload restores the session without the login screen", restored && !sawLogin &&
    again.r?.store === record?.store && again.r?.device === record?.device);
  await sleep(3000);
  await page.screenshot("9-restored.png");

  // Offline (step 17's worker with step 11's session): the worker keeps the build's files,
  // the stores keep the rooms: a reload with no network starts the session and lists them.
  const ACTIVE = `navigator.serviceWorker.getRegistration().then((r) => r?.active?.state ?? null)`;
  let workerActive = null;
  for (let i = 0; i < 150 && workerActive !== "activated"; i++) {
    workerActive = await page.eval(ACTIVE).catch(() => null);
    if (workerActive !== "activated") await sleep(100);
  }
  // A page the worker does not control yet (the first visit) is loaded once more, online,
  // so that the page and every file of it come from the worker.
  if ((await page.eval("navigator.serviceWorker.controller === null")) === true) {
    await page.navigate(sessionUrl);
    await page.waitFor(synced, "the session under the worker", 60000);
  }
  const controlledHere = (await page.eval("navigator.serviceWorker.controller !== null")) === true;
  cut = true;
  const offline = (value) => page.cmd("Network.emulateNetworkConditions",
    { offline: value, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  await offline(true);
  await page.navigate(sessionUrl);
  const offlineRooms = await page.waitFor((t) => t.includes("Rooms") && !t.includes("no rooms yet") &&
    !t.includes("Log in to Matrix") && !t.includes("Re-authenticate") && t.includes("Test Lounge"),
    "the stored rooms with no network", 30000);
  await page.screenshot("9-session-offline.png");
  const offlineRecord = (await page.eval(read)).r;
  await offline(false);
  await sleep(300);
  cut = false;
  ok("offline, a reload starts the real session from the worker and the stores, with its stored rooms",
    workerActive === "activated" && controlledHere && offlineRooms && offlineRecord?.store === record?.store,
    `worker: ${workerActive}, controlled: ${controlledHere}`);
  await page.navigate(sessionUrl);
  ok("back online the session syncs again", await page.waitFor(synced, "the sync after the network is back", 60000));

  // One page runs the session: a second page of the origin (the same browser) says so
  // and offers "Use here"; taking over stops the first page, which says so.
  const second = await Page.open("second", sessionUrl, 1280, 800, "dark", page.context);
  const elsewhere = await second.waitOverlay((o) => o.shown && o.button !== null, "Use here");
  ok("a second page says matrix-rat is open elsewhere and offers Use here, running nothing",
    !!elsewhere?.shown && elsewhere.text.includes("open in another tab or window") &&
    elsewhere.button === "Use here" && !elsewhere.grid, elsewhere?.text ?? "no overlay");
  await second.screenshot("10-elsewhere.png");
  await second.clickOverlayButton();
  const tookOver = await second.waitFor(synced, "the session in the second page", 60000);
  ok("Use here: the second page runs the session", tookOver && !(await second.overlay()).shown);
  const stopped = await page.waitOverlay((o) => o.shown, "the first page's stop");
  ok("the first page stopped and says so, with Reload",
    !!stopped?.shown && stopped.text.includes("this page stopped") && stopped.linkText === "Reload" &&
    stopped.button === null, stopped?.text ?? "no overlay");
  const moved = await second.eval(read);
  if (moved.r?.tokens) secret(moved.r.tokens.access, moved.r.tokens.refresh);
  ok("the session went over as it was: the same device, stores and passphrase",
    moved.r?.device === record?.device && moved.r?.store === record?.store &&
    moved.p === passphrase && !!moved.r?.tokens?.access && !moved.r?.soft_logout);
  await sleep(2000);
  await page.screenshot("10-stopped.png");
  await second.screenshot("10-taken-over.png");
  // The second page goes; Reload on the first: the session is its own again.
  await second.close();
  await page.navigate(sessionUrl);
  ok("Reload on the first page, the second gone: the session runs there again",
    await page.waitFor(synced, "the session back in the first page", 60000));

  // A soft logout's mark (as mark_soft_logout writes it): the next start asks to log in
  // again, and the same device and stores are kept.
  await page.eval(`(() => { const r = JSON.parse(localStorage.getItem('mr.session'));
    r.soft_logout = true; delete r.tokens; localStorage.setItem('mr.session', JSON.stringify(r)); return true; })()`);
  await page.navigate(sessionUrl);
  ok("a soft logout's mark asks to log in again", await page.waitText("Re-authenticate session", 60000));
  await page.screenshot("9-reauth.png");
  await page.type("alicepass");
  await page.key("Enter", "Enter", 13);
  const back = await page.waitFor(synced, "the sync after logging in again", 60000);
  const renewed = await page.eval(read);
  if (renewed.r?.tokens) secret(renewed.r.tokens.access, renewed.r.tokens.refresh);
  ok("logging in again keeps the device and the stores; the mark goes", back &&
    renewed.r?.device === record?.device && renewed.r?.store === record?.store &&
    !renewed.r?.soft_logout && !!renewed.r?.tokens?.access && renewed.p === passphrase);

  // Logout: the palette's Log out, confirmed. The page reloads itself, and its start
  // deletes the stores.
  await page.eval("window.__beforeLogout = 1");
  await page.key("p", "KeyP", 80, 2);
  await page.waitText("Command palette");
  await page.type("log out");
  await sleep(300);
  await page.key("Enter", "Enter", 13);
  await sleep(300);
  await page.key("Enter", "Enter", 13);
  await sleep(300);
  await page.key("Enter", "Enter", 13);
  let reloaded = false;
  for (let i = 0; i < 300 && !reloaded; i++) {
    await sleep(100);
    reloaded = (await page.eval("document.readyState === 'complete' && window.__beforeLogout === undefined").catch(() => false)) === true;
  }
  ok("logout reloads the page", reloaded);
  ok("after the logout: the login screen", await page.waitText("Log in to Matrix", 60000));
  const gone = await page.eval(KEPT);
  ok("the record and the passphrase are gone", !gone.record && !gone.passphrase);
  let left = [];
  for (let i = 0; i < 100; i++) {
    left = (await page.eval(dbs)).filter((n) => n.startsWith("mr-"));
    if (left.length === 0) break;
    await sleep(100);
  }
  ok("the next start deleted the stores", left.length === 0, `${left.length} left`);
  await page.screenshot("9-logged-out.png");

  // The re-authenticate form's "Log out" (Esc shows what it loses): a session whose token the
  // server no longer takes goes, here only. Logged in again first; the server ends that
  // login (its token logs out), and the soft logout's mark asks for a login again.
  await page.clearField();
  await page.type(homeserver);
  await page.key("Tab", "Tab", 9);
  await page.type("alice");
  await page.key("Tab", "Tab", 9);
  await page.type("alicepass");
  await page.key("Enter", "Enter", 13);
  ok("logged in again for the re-authenticate form's Log out",
    await page.waitFor(synced, "the synced room list", 60000));
  const last = await page.eval(read);
  if (last.r?.tokens) secret(last.r.tokens.access, last.r.tokens.refresh, last.r.store);
  if (last.p) secret(last.p);
  await page.eval(`(() => { const r = JSON.parse(localStorage.getItem('mr.session'));
    window.__token = r.tokens.access; r.soft_logout = true; delete r.tokens;
    localStorage.setItem('mr.session', JSON.stringify(r)); return true; })()`);
  const token = await page.eval("window.__token");
  await page.navigate(sessionUrl);
  ok("the mark asks to log in again; the form offers Log out",
    (await page.waitText("Re-authenticate session", 60000)) && (await page.text()).includes("Log out"));
  const ended = await page.eval(`fetch('/_matrix/client/v3/logout', { method: 'POST',
    headers: { Authorization: 'Bearer ' + ${JSON.stringify(token)}, 'Content-Type': 'application/json' },
    body: '{}' }).then((r) => r.ok)`);
  info(`the server ended that login: ${ended}`);
  await page.eval("window.__beforeLogout = 1");
  await page.key("Escape", "Escape", 27);
  ok("Esc shows what Log out loses", (await page.waitText("Log out here?")) &&
    (await page.text()).includes("backed up"));
  await page.screenshot("11-reauth-logout.png");
  // Esc then Enter never logs out: Enter is the form's own login again (an empty
  // password here, which the server refuses).
  await page.key("Enter", "Enter", 13);
  await sleep(500);
  await page.waitFor((t) => !t.includes("Re-authenticating"), "the login again's answer", 30000);
  const stayed = (await page.eval("window.__beforeLogout").catch(() => undefined)) === 1;
  const still = await page.eval(KEPT);
  ok("Esc then Enter does not log out", stayed && still.record && still.passphrase &&
    (await page.text()).includes("Re-authenticate session"));
  // Tab to "Log out" (its footer says so), then Enter.
  for (let i = 0; i < 4 && !(await page.text()).includes("Enter log out"); i++) {
    await page.key("Tab", "Tab", 9);
    await sleep(200);
  }
  ok("Tab to Log out: Enter logs out, the footer says", (await page.text()).includes("Enter log out"));
  await page.screenshot("11-reauth-logout-focused.png");
  await page.key("Enter", "Enter", 13);
  let reloadedAgain = false;
  for (let i = 0; i < 300 && !reloadedAgain; i++) {
    await sleep(100);
    reloadedAgain = (await page.eval("document.readyState === 'complete' && window.__beforeLogout === undefined").catch(() => false)) === true;
  }
  ok("Log out on the re-authenticate form reloads the page", reloadedAgain);
  ok("the login screen says the session went here only",
    (await page.waitText("Log in to Matrix", 60000)) && (await page.waitText("session had expired")));
  const goneToo = await page.eval(KEPT);
  ok("the record and the passphrase are gone", !goneToo.record && !goneToo.passphrase);
  left = [];
  for (let i = 0; i < 100; i++) {
    left = (await page.eval(dbs)).filter((n) => n.startsWith("mr-"));
    if (left.length === 0) break;
    await sleep(100);
  }
  ok("and the next start deleted its stores", left.length === 0, `${left.length} left`);
  await page.screenshot("11-logged-out.png");
} else if (part("session")) {
  info("the session (part 5) needs a session page URL: skipped");
}

// --- 5a. The test build's leftovers (step 19): live logout on dev homeserver --------

if (sessionUrl && part("leftovers-live")) {
  const homeserver = new URL(sessionUrl).origin;
  const loginRes = await fetch(`${homeserver}/_matrix/client/v3/login`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      type: "m.login.password",
      identifier: { type: "m.id.user", user: "alice" },
      password: "alicepass",
      initial_device_display_name: "matrix-rat web (test build)",
    }),
  });
  const loginJson = loginRes.ok ? await loginRes.json() : null;
  const oldToken = loginJson?.access_token ?? "";
  const oldDevice = loginJson?.device_id ?? "";
  const oldUser = loginJson?.user_id ?? "";
  const oldStore = "mrw-0a1b2c3d4e5f";
  const oldPass = "deadbeef".repeat(8);
  const oldOauth = "mrw-live-oauth-secret-19";
  if (oldToken) secret(oldToken, oldStore, oldPass, oldOauth);
  if (oldDevice) secrets.push(oldDevice);

  const beforeWhoami = oldToken
    ? await fetch(`${homeserver}/_matrix/client/v3/account/whoami`, {
        headers: { Authorization: `Bearer ${oldToken}` },
      })
    : null;

  const openDb = (name) => `new Promise((resolve, reject) => {
    const req = indexedDB.open(${JSON.stringify(name)}, 1);
    req.onsuccess = () => { req.result.close(); resolve(true); };
    req.onerror = () => reject(req.error);
  })`;
  const leftoverPage = await Page.open("leftover-live", new URL("?demo", sessionUrl).href);
  await leftoverPage.waitText("Rooms", 60000);
  const oldSaved = JSON.stringify({
    homeserver,
    store: oldStore,
    auth: {
      kind: "password",
      session: {
        user_id: oldUser,
        device_id: oldDevice,
        access_token: oldToken,
      },
    },
  });
  await leftoverPage.eval(`(async () => {
    localStorage.setItem('mrw.session', ${JSON.stringify(oldSaved)});
    localStorage.setItem('mrw.passphrase', ${JSON.stringify(oldPass)});
    localStorage.setItem('mrw.oauth', ${JSON.stringify(oldOauth)});
    sessionStorage.setItem('mrw.oauth', ${JSON.stringify(oldOauth)});
    localStorage.setItem('mr.config', 'theme = "default"\\n');
    await ${openDb(oldStore)};
    await ${openDb(`${oldStore}::matrix-sdk-crypto`)};
    await ${openDb("mr-live-keep")};
    return true;
  })()`);

  await leftoverPage.navigate(sessionUrl);
  const ready = await leftoverPage.waitText("Log in to Matrix", 60000);
  const state = await leftoverPage.eval(`(async () => {
    const dbs = (await indexedDB.databases()).map((d) => d.name);
    return {
      mrwSession: localStorage.getItem('mrw.session'),
      mrwPass: localStorage.getItem('mrw.passphrase'),
      mrwLocalOauth: localStorage.getItem('mrw.oauth'),
      mrwSessionOauth: sessionStorage.getItem('mrw.oauth'),
      mrConfig: localStorage.getItem('mr.config'),
      mrwDbs: dbs.filter((n) => n.startsWith('mrw-') || n.startsWith('backup-mrw-')),
      hasMrKeepDb: dbs.includes('mr-live-keep'),
    };
  })()`);

  const afterWhoami = oldToken
    ? await fetch(`${homeserver}/_matrix/client/v3/account/whoami`, {
        headers: { Authorization: `Bearer ${oldToken}` },
      })
    : null;
  const afterWhoamiJson = afterWhoami ? await afterWhoami.json().catch(() => null) : null;
  const loggedOutOnServer =
    beforeWhoami?.status === 200 &&
    afterWhoami?.status === 401 &&
    afterWhoamiJson?.errcode === "M_UNKNOWN_TOKEN";

  ok("test build leftovers (live homeserver): mrw.* and mrw-* deleted and mr.* kept",
    ready &&
    state.mrwSession === null &&
    state.mrwPass === null &&
    state.mrwLocalOauth === null &&
    state.mrwSessionOauth === null &&
    state.mrwDbs.length === 0 &&
    state.mrConfig === 'theme = "default"\n' &&
    state.hasMrKeepDb &&
    consoleLines.some((l) => l.includes("matrix-rat: logged out the test build's device")),
    `mrwDbs=${state.mrwDbs.length}, mrKeepDb=${state.hasMrKeepDb}`);
  ok("test build leftovers (live homeserver): old access_token revoked (whoami -> 401 M_UNKNOWN_TOKEN)",
    loggedOutOnServer,
    `before=${beforeWhoami?.status ?? "-"}, after=${afterWhoami?.status ?? "-"} ${afterWhoamiJson?.errcode ?? ""}`);
  await leftoverPage.close();
}

// --- 5a-2. Browser picture avatars (Task 130): live dev homeserver ------------------

if (sessionUrl && part("avatars")) {
  const homeserver = new URL(sessionUrl).origin;
  const crcTable = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
    crcTable[n] = c >>> 0;
  }
  const crc32 = (buf) => {
    let c = 0xffffffff;
    for (const b of buf) c = crcTable[(c ^ b) & 0xff] ^ (c >>> 8);
    return (c ^ 0xffffffff) >>> 0;
  };
  const pngChunk = (type, data) => {
    const t = Buffer.from(type, "ascii");
    const len = Buffer.alloc(4);
    len.writeUInt32BE(data.length, 0);
    const body = Buffer.concat([t, data]);
    const crc = Buffer.alloc(4);
    crc.writeUInt32BE(crc32(body), 0);
    return Buffer.concat([len, body, crc]);
  };
  const makePng = (w, h, fill, border) => {
    const raw = Buffer.alloc((w * 4 + 1) * h);
    for (let y = 0; y < h; y++) {
      const row = y * (w * 4 + 1);
      raw[row] = 0;
      for (let x = 0; x < w; x++) {
        const edge = x < 8 || y < 8 || x >= w - 8 || y >= h - 8;
        const [r, g, b, a] = edge ? border : fill;
        const p = row + 1 + x * 4;
        raw[p] = r; raw[p + 1] = g; raw[p + 2] = b; raw[p + 3] = a;
      }
    }
    const ihdr = Buffer.alloc(13);
    ihdr.writeUInt32BE(w, 0);
    ihdr.writeUInt32BE(h, 4);
    ihdr[8] = 8; ihdr[9] = 6; // 8-bit RGBA
    return Buffer.concat([
      Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
      pngChunk("IHDR", ihdr),
      pngChunk("IDAT", deflateSync(raw)),
      pngChunk("IEND", Buffer.alloc(0)),
    ]);
  };
  const cs = async (method, path, token, body, contentType = "application/json") => {
    const headers = {};
    if (token) headers.Authorization = `Bearer ${token}`;
    if (body !== undefined) headers["Content-Type"] = contentType;
    const res = await fetch(`${homeserver}${path}`, {
      method,
      headers,
      body: body === undefined ? undefined : (Buffer.isBuffer(body) ? body : JSON.stringify(body)),
    });
    const json = await res.json().catch(() => null);
    return { ok: res.ok, status: res.status, json };
  };
  const csLogin = async (user, password) => {
    secret(password);
    const r = await cs("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user },
      password,
      initial_device_display_name: "smoke avatars setup",
    });
    if (r.json?.access_token) secret(r.json.access_token);
    if (r.json?.device_id) secrets.push(r.json.device_id);
    return r.json;
  };
  const csUpload = async (token, name, bytes) => {
    const r = await cs(
      "POST",
      `/_matrix/media/v3/upload?filename=${encodeURIComponent(name)}`,
      token,
      bytes,
      "image/png",
    );
    return r.json?.content_uri ?? null;
  };

  let aliceAuth = null;
  let bobAuth = null;
  let prevAliceAvatar = null;
  let prevBobAvatar = null;
  let prevDirect = null;
  const createdRooms = [];
  const avPage = await Page.open("avatars", sessionUrl, 1280, 800, "dark");
  await avPage.cmd("Emulation.setDeviceMetricsOverride", {
    width: 1280,
    height: 800,
    deviceScaleFactor: 2,
    mobile: false,
  });

  try {
    aliceAuth = await csLogin("alice", "alicepass");
    bobAuth = await csLogin("bob", "bobpass");
    const aliceToken = aliceAuth?.access_token;
    const bobToken = bobAuth?.access_token;
    const aliceId = aliceAuth?.user_id;
    const bobId = bobAuth?.user_id;
    if (aliceId) secrets.push(aliceId);
    if (bobId) secrets.push(bobId);

    prevAliceAvatar = (await cs("GET", `/_matrix/client/v3/profile/${encodeURIComponent(aliceId)}/avatar_url`, aliceToken)).json?.avatar_url ?? null;
    prevBobAvatar = (await cs("GET", `/_matrix/client/v3/profile/${encodeURIComponent(bobId)}/avatar_url`, bobToken)).json?.avatar_url ?? null;
    prevDirect = (await cs("GET", `/_matrix/client/v3/user/${encodeURIComponent(bobId)}/account_data/m.direct`, bobToken)).json ?? {};

    const roomPng = makePng(96, 96, [32, 104, 224, 255], [240, 200, 64, 255]);
    const alicePng = makePng(96, 96, [224, 48, 84, 255], [248, 240, 220, 255]);
    const bobPng = makePng(96, 96, [24, 168, 144, 255], [200, 248, 236, 255]);
    const photoPng = makePng(120, 80, [224, 132, 48, 255], [48, 64, 128, 255]);

    const roomMxc = await csUpload(bobToken, "room-avatar.png", roomPng);
    const aliceMxc = await csUpload(aliceToken, "alice-avatar.png", alicePng);
    const bobMxc = await csUpload(bobToken, "bob-avatar.png", bobPng);
    const photoMxc = await csUpload(bobToken, "photo.png", photoPng);

    await cs("PUT", `/_matrix/client/v3/profile/${encodeURIComponent(aliceId)}/avatar_url`, aliceToken, { avatar_url: aliceMxc });
    await cs("PUT", `/_matrix/client/v3/profile/${encodeURIComponent(bobId)}/avatar_url`, bobToken, { avatar_url: bobMxc });

    // Create filler rooms first so bob's sidebar overflows and scrolls smoothly.
    for (let i = 1; i <= 10; i++) {
      const r = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
        name: `Scroll Filler ${String(i).padStart(2, "0")}`,
        preset: "private_chat",
      });
      if (r.json?.room_id) createdRooms.push(r.json.room_id);
    }

    // Create a direct chat with alice so alice appears in bob's People list with her user avatar.
    const dmRoom = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      is_direct: true,
      preset: "trusted_private_chat",
      invite: [aliceId],
    });
    const dmRoomId = dmRoom.json?.room_id;
    if (dmRoomId) {
      createdRooms.push(dmRoomId);
      await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(dmRoomId)}/join`, aliceToken, {});
      const nextDirect = { ...prevDirect, [aliceId]: [...(prevDirect[aliceId] ?? []), dmRoomId] };
      await cs("PUT", `/_matrix/client/v3/user/${encodeURIComponent(bobId)}/account_data/m.direct`, bobToken, nextDirect);
    }

    // Create "Avatar Room" (as bob) with room avatar + one image message (for viewer check).
    const avRoom = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Avatar Room",
      preset: "private_chat",
      initial_state: [{ type: "m.room.avatar", state_key: "", content: { url: roomMxc } }],
    });
    const avRoomId = avRoom.json?.room_id;
    if (avRoomId) {
      createdRooms.push(avRoomId);
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(avRoomId)}/send/m.room.message/av-photo-1`, bobToken, {
        msgtype: "m.image",
        body: "photo.png",
        url: photoMxc,
        info: { mimetype: "image/png", w: 120, h: 80, size: photoPng.length },
      });
    }

    // Log in as bob in the browser (bob has far fewer pending invites than alice on the
    // shared dev homeserver so sync settles in a single pass).
    await avPage.waitText("Log in to Matrix", 60000);
    await avPage.clearField();
    await avPage.type(homeserver);
    await avPage.key("Tab", "Tab", 9);
    await avPage.type("bob");
    await avPage.key("Tab", "Tab", 9);
    await avPage.type("bobpass");
    await avPage.key("Enter", "Enter", 13);

    const syncedAv = await avPage.waitFor(
      (t) => t.includes("● synced") && !t.includes("Log in to Matrix") && !t.includes("Re-authenticate"),
      "synced session for avatars",
      60000,
    );
    const avSess = await avPage.eval(`(() => {
      let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
      return { r, p: localStorage.getItem('mr.passphrase') };
    })()`);
    if (avSess?.r) {
      secret(avSess.r.store, avSess.r.tokens?.access, avSess.r.tokens?.refresh);
      secrets.push(avSess.r.user, avSess.r.device);
    }
    if (avSess?.p) secret(avSess.p);

    // Jump to the bottom of the sidebar with Alt-1 + End so `sidebar.cursor` sits on the
    // Rooms/People sections and both `aliceName` (People) and `Avatar Room` (Rooms) are in view.
    const sidebarPoint = await avPage.eval(`(() => {
      const r = document.getElementById('term').getBoundingClientRect();
      return [r.left + 80, r.top + r.height * 0.5];
    })()`);
    const readSidebarText = () => avPage.eval(`(() => {
      const g = ${GRID};
      if (!g) return "";
      return [...g.children].map((pre) => (pre.textContent || "").slice(0, 26)).join("\\n");
    })()`);
    await avPage.key("1", "Digit1", 49, 1); // Alt-1 focus sidebar
    await sleep(150);
    await avPage.key("End", "End", 35); // SidebarBottom: moves cursor + scroll to bottom
    await sleep(250);
    let bothInSidebar = false;
    for (let attempt = 0; attempt < 40; attempt++) {
      const st = await readSidebarText();
      if (st.includes("Avatar Room") && st.includes("│ People ")) {
        bothInSidebar = true;
        break;
      }
      await avPage.key("End", "End", 35);
      await sleep(200);
    }
    // Let initial sync finish settling all newly created rooms before measuring/clicking.
    await sleep(600);

    const readAvatars = () => avPage.eval(`(() => {
      const box = document.getElementById('avatars');
      const grid = ${GRID};
      if (!box || !grid) return { count: 0, items: [], rows: [] };
      const rows = [...grid.children].map((pre, y) => ({ y, text: pre.textContent || '' }));
      const items = [...box.children].map((el) => {
        const r = el.getBoundingClientRect();
        const cs = getComputedStyle(el);
        let px = null;
        if (el.tagName === 'CANVAS' && el.width > 0 && el.height > 0) {
          const ctx = el.getContext('2d');
          const d = ctx.getImageData(Math.floor(el.width / 2), Math.floor(el.height / 2), 1, 1).data;
          px = [d[0], d[1], d[2], d[3]];
        }
        return {
          tag: el.tagName,
          classes: [...el.classList],
          width: el.width,
          height: el.height,
          rect: { left: r.left, top: r.top, right: r.right, bottom: r.bottom, w: r.width, h: r.height },
          borderRadius: cs.borderRadius,
          pointerEvents: cs.pointerEvents,
          px,
        };
      });
      const tileAtRow = (rowY, tileCols) => {
        const tileCol = 2;
        const tileRows = tileCols >= 4 ? 2 : 1;
        const topPre = grid.children[rowY];
        const botPre = grid.children[rowY + tileRows - 1];
        if (!topPre || !botPre || tileCols < 2 || tileCol + tileCols - 1 >= topPre.children.length) return null;
        const a = topPre.children[tileCol].getBoundingClientRect();
        const b = botPre.children[tileCol + tileCols - 1].getBoundingClientRect();
        return { y: rowY, col: tileCol, cols: tileCols, rows: tileRows, left: a.left, top: a.top, right: b.right, bottom: b.bottom };
      };
      const sidebarTileRectFor = (needle) => {
        const hit = rows.find((row) => row.text.slice(0, 26).includes(needle));
        if (!hit) return null;
        const idx = hit.text.slice(0, 26).indexOf(needle);
        return tileAtRow(hit.y, idx - 3);
      };
      const peopleTileRect = () => {
        // The first DM row directly beneath the "People" section header (never confused with
        // pending Invites above it).
        const hdr = rows.find((row) => /^│ People\\s*│/.test(row.text.slice(0, 26)));
        if (!hdr || hdr.y + 1 >= rows.length) return null;
        const rowText = rows[hdr.y + 1].text.slice(0, 26);
        const nameMatch = rowText.slice(2).match(/^(\\s*\\S?\\s+)(\\S)/);
        const cols = nameMatch && nameMatch[1].length >= 5 ? 4 : (rowText.slice(2, 6).trim().length === 0 ? 4 : 2);
        return tileAtRow(hdr.y + 1, cols);
      };
      return {
        count: items.length,
        items,
        roomTile: sidebarTileRectFor('Avatar Room'),
        peerTile: peopleTileRect(),
      };
    })()`);

    // Wait for both the room avatar, alice's user avatar, and bob's composer avatar to render.
    let snap = null;
    for (let i = 0; i < 150; i++) {
      snap = await readAvatars();
      const hasRoom = snap.items.some((c) => c.classes.includes("mr-avatar-room") && c.px && c.px[2] > 180);
      const hasPeer = snap.items.some((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[0] > 180);
      if (hasRoom && hasPeer) break;
      await sleep(100);
    }
    const closeRect = (a, b) => !!a && !!b &&
      Math.abs(a.left - b.left) <= 1.0 && Math.abs(a.top - b.top) <= 1.0 &&
      Math.abs(a.right - b.right) <= 1.0 && Math.abs(a.bottom - b.bottom) <= 1.0;

    // Open Avatar Room reliably (re-read its current row right before clicking and verify
    // the chat title switches to "#Avatar Room").
    for (let tries = 0; tries < 5; tries++) {
      snap = await readAvatars();
      if (snap?.roomTile) {
        await avPage.click(snap.roomTile.right + 20, (snap.roomTile.top + snap.roomTile.bottom) / 2);
      }
      if (await avPage.waitText("#Avatar Room", 3000)) break;
      await avPage.key("End", "End", 35);
      await sleep(250);
    }
    await sleep(250);
    snap = await readAvatars();

    const roomCanvas = snap?.items.find((c) => c.classes.includes("mr-avatar-room") && c.px && c.px[2] > 180);
    const peerCanvas = snap?.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[0] > 180);
    const ownCanvas = snap?.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[1] > 130 && c.px[0] < 80);
    ok("avatars: room list canvas (rounded square, 96x96) aligns exactly over room tile",
      syncedAv && bothInSidebar && !!roomCanvas && closeRect(roomCanvas.rect, snap.roomTile) &&
        roomCanvas.width === 96 && roomCanvas.height === 96 &&
        roomCanvas.pointerEvents === "none" && roomCanvas.borderRadius !== "0px" &&
        roomCanvas.borderRadius !== "50%",
      roomCanvas ? `rect=${JSON.stringify(roomCanvas.rect)} tile=${JSON.stringify(snap.roomTile)} r=${roomCanvas.borderRadius} px=${roomCanvas.px}` : `both=${bothInSidebar} count=${snap?.count ?? 0}`);
    ok("avatars: people list canvas (circular, 96x96) aligns exactly over user tile",
      syncedAv && bothInSidebar && !!peerCanvas && closeRect(peerCanvas.rect, snap.peerTile) &&
        peerCanvas.width === 96 && peerCanvas.height === 96 &&
        peerCanvas.pointerEvents === "none" && peerCanvas.borderRadius === "50%",
      peerCanvas ? `rect=${JSON.stringify(peerCanvas.rect)} tile=${JSON.stringify(snap.peerTile)} r=${peerCanvas.borderRadius} px=${peerCanvas.px}` : `both=${bothInSidebar} count=${snap?.count ?? 0}`);
    ok("avatars: composer own-profile pill canvas (circular, 96x96) renders",
      !!ownCanvas && ownCanvas.width === 96 && ownCanvas.height === 96 &&
        ownCanvas.borderRadius === "50%",
      ownCanvas ? `r=${ownCanvas.borderRadius} px=${ownCanvas.px}` : `count=${snap?.count ?? 0}`);
    await avPage.screenshot("14-avatars-sidebar.png");

    const waitAvatarCount = async (pred, timeout = 10000) => {
      const deadline = Date.now() + timeout;
      let cur = 0;
      while (Date.now() < deadline) {
        cur = await avPage.eval("document.getElementById('avatars')?.children.length ?? -1");
        if (pred(cur)) return { ok: true, count: cur };
        await sleep(50);
      }
      return { ok: false, count: cur };
    };

    // Disappears under Help and comes back when closed.
    await avPage.key("F1", "F1", 112);
    const helpOpened = await avPage.waitText("This help");
    const underHelp = await waitAvatarCount((n) => n === 0);
    await avPage.screenshot("14-avatars-under-help.png");
    await avPage.key("Escape", "Escape", 27);
    await avPage.waitGone("This help");
    const afterHelp = await waitAvatarCount((n) => n >= 3);
    ok("avatars: disappear under Help and return when closed",
      helpOpened && underHelp.ok && afterHelp.ok,
      `under=${underHelp.count}, after=${afterHelp.count}`);

    // Disappears under a modal (command palette) and comes back when closed.
    await avPage.key("p", "KeyP", 80, 2);
    await avPage.waitText("Command palette");
    const underPalette = await waitAvatarCount((n) => n === 0);
    await avPage.key("Escape", "Escape", 27);
    await avPage.waitGone("Command palette");
    const afterPalette = await waitAvatarCount((n) => n >= 3);
    ok("avatars: disappear under a modal (command palette) and return when closed",
      underPalette.ok && afterPalette.ok,
      `under=${underPalette.count}, after=${afterPalette.count}`);

    // Own profile modal hides background sidebar avatars while placing its own circular user avatar.
    await avPage.key("p", "KeyP", 80, 2);
    await avPage.waitText("Command palette");
    await avPage.type("Profile");
    await sleep(250);
    await avPage.key("Enter", "Enter", 13);
    const profileOpen = await avPage.waitText("Your profile");
    let modalSnap = null;
    for (let i = 0; i < 80; i++) {
      modalSnap = await readAvatars();
      if (modalSnap.count === 1 && modalSnap.items[0].classes.includes("mr-avatar-user")) break;
      await sleep(100);
    }
    await avPage.screenshot("14-avatars-profile-modal.png");
    await avPage.key("Escape", "Escape", 27);
    await avPage.waitGone("Your profile");
    const afterProfile = await waitAvatarCount((n) => n >= 3);
    ok("avatars: profile modal suppresses background avatars and renders its own user avatar",
      profileOpen && modalSnap?.count === 1 && modalSnap.items[0].classes.includes("mr-avatar-user") && afterProfile.ok,
      `modalCount=${modalSnap?.count ?? 0}, after=${afterProfile.count}`);

    // Open Avatar Room's photo in the full-window Picture Viewer: avatars vanish and return.
    // Wait for the inline half-block photo to appear in #Avatar Room (already open).
    let picPos = null;
    for (let i = 0; i < 150; i++) {
      picPos = await avPage.eval(`(() => {
        const grid = ${GRID};
        if (!grid) return null;
        for (const pre of grid.children) {
          for (let col = 26; col < pre.children.length; col++) {
            const t = pre.children[col].textContent || '';
            if (t === '▀' || t === '▄') {
              const r = pre.children[col].getBoundingClientRect();
              return [r.left + r.width / 2, r.top + r.height / 2];
            }
          }
        }
        return null;
      })()`);
      if (picPos) break;
      await sleep(100);
    }
    if (picPos) {
      await avPage.click(picPos[0], picPos[1]);
    }
    const viewerOpened = await avPage.waitText("photo.png · 120×80", 10000);
    const underViewer = await waitAvatarCount((n) => n === 0);
    await avPage.screenshot("14-avatars-under-viewer.png");
    await avPage.key("Escape", "Escape", 27);
    await avPage.waitGone("photo.png · 120×80");
    const afterViewer = await waitAvatarCount((n) => n >= 3);
    ok("avatars: disappear under the picture viewer and return when closed",
      !!picPos && viewerOpened && underViewer.ok && afterViewer.ok,
      `pic=${!!picPos}, viewer=${viewerOpened}, under=${underViewer.count}, after=${afterViewer.count}`);

    // Steady frame: typing in the composer redraws the grid without touching #avatars DOM.
    await avPage.key("3", "Digit3", 51, 1); // Alt-3 composer
    await sleep(150);
    await avPage.eval(`(() => {
      window.__steadyAvMut = 0;
      window.__steadyAvObs = new MutationObserver((list) => { window.__steadyAvMut += list.length; });
      window.__steadyAvObs.observe(document.getElementById('avatars'), { childList: true, attributes: true, subtree: true });
      return true;
    })()`);
    await avPage.type("hi");
    await sleep(150);
    await avPage.key("Backspace", "Backspace", 8);
    await avPage.key("Backspace", "Backspace", 8);
    await sleep(150);
    const steadyMut = await avPage.eval("(() => { window.__steadyAvObs.disconnect(); return window.__steadyAvMut; })()");
    ok("avatars: zero DOM mutations in #avatars on steady redraws",
      steadyMut === 0,
      `mutations=${steadyMut}`);

    // Scroll the sidebar and verify the avatar canvas follows its tile row and reuses the
    // exact same DOM <canvas> node (no recreation / re-upload). Track the People DM canvas
    // directly beneath the "People" section header.
    const tracked = await avPage.eval(`(() => {
      const box = document.getElementById('avatars');
      const grid = ${GRID};
      const rows = [...grid.children].map((pre, y) => ({ y, text: (pre.textContent || '').slice(0, 26) }));
      const hdr = rows.find((r) => /^│ People\\s*│/.test(r.text));
      if (!hdr || hdr.y + 1 >= rows.length) return null;
      const rowY = hdr.y + 1;
      const a = grid.children[rowY].children[2].getBoundingClientRect();
      const canvas = [...box.children].find((el) => {
        const r = el.getBoundingClientRect();
        return Math.abs(r.top - a.top) <= 1.5 && Math.abs(r.left - a.left) <= 1.5;
      });
      window.__trackedAvatarCanvas = canvas || null;
      return canvas ? { y: rowY, top: canvas.getBoundingClientRect().top } : null;
    })()`);
    const wheelDelta = (tracked?.y ?? 19) > 15 ? 120 : -120;
    for (let s = 0; s < 3; s++) {
      await avPage.cmd("Input.dispatchMouseEvent", {
        type: "mouseWheel",
        x: sidebarPoint[0],
        y: sidebarPoint[1],
        deltaX: 0,
        deltaY: wheelDelta,
      });
      await sleep(80);
    }
    await sleep(250);
    const afterScroll = await avPage.eval(`(() => {
      const box = document.getElementById('avatars');
      const grid = ${GRID};
      const c = window.__trackedAvatarCanvas;
      const rows = [...grid.children].map((pre, y) => ({ y, text: (pre.textContent || '').slice(0, 26) }));
      const hdr = rows.find((r) => /^│ People\\s*│/.test(r.text));
      if (!hdr || hdr.y + 1 >= rows.length || !c) return { ok: false, hasHdr: !!hdr, hasCanvas: !!c };
      const rowY = hdr.y + 1;
      const tileCols = Math.round(c.getBoundingClientRect().width / grid.children[rowY].children[2].getBoundingClientRect().width);
      const tileRows = tileCols >= 4 ? 2 : 1;
      const a = grid.children[rowY].children[2].getBoundingClientRect();
      const b = grid.children[rowY + tileRows - 1].children[2 + tileCols - 1].getBoundingClientRect();
      const r = c.getBoundingClientRect();
      return {
        ok: true,
        reused: c.parentElement === box,
        y: rowY,
        top: r.top,
        tile: { left: a.left, top: a.top, right: b.right, bottom: b.bottom },
        rect: { left: r.left, top: r.top, right: r.right, bottom: r.bottom },
      };
    })()`);
    await avPage.screenshot("14-avatars-scrolled.png");
    const moved = !!tracked && !!afterScroll.ok && Math.abs(afterScroll.top - tracked.top) >= 15;
    ok("avatars: follow sidebar scroll aligned to tile cells with keyed canvas reuse",
      moved && afterScroll.reused && closeRect(afterScroll.rect, afterScroll.tile),
      `beforeY=${tracked?.y} (${tracked?.top?.toFixed(1)}px), afterY=${afterScroll.y} (${afterScroll.top?.toFixed(1)}px), reused=${afterScroll.reused}`);

    // People quick-filter (Alt-D): isolates People list with alice's circular avatar aligned.
    await avPage.key("d", "KeyD", 68, 1);
    await sleep(250);
    const peopleOnly = await readAvatars();
    const peerFiltered = peopleOnly.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[0] > 180);
    ok("avatars: People filter view keeps user avatar aligned to tile",
      !!peerFiltered && closeRect(peerFiltered.rect, peopleOnly.peerTile),
      peerFiltered ? `rect=${JSON.stringify(peerFiltered.rect)} tile=${JSON.stringify(peopleOnly.peerTile)}` : `count=${peopleOnly.count}`);
    await avPage.key("d", "KeyD", 68, 1);
    await sleep(200);
  } finally {
    const aliceToken = aliceAuth?.access_token;
    const bobToken = bobAuth?.access_token;
    const aliceId = aliceAuth?.user_id;
    const bobId = bobAuth?.user_id;
    if (aliceToken && aliceId) {
      await cs("PUT", `/_matrix/client/v3/profile/${encodeURIComponent(aliceId)}/avatar_url`, aliceToken, prevAliceAvatar ? { avatar_url: prevAliceAvatar } : {}).catch(() => {});
      for (const roomId of createdRooms) {
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, aliceToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, aliceToken, {}).catch(() => {});
      }
      await cs("POST", "/_matrix/client/v3/logout", aliceToken, {}).catch(() => {});
    }
    if (bobToken && bobId) {
      await cs("PUT", `/_matrix/client/v3/profile/${encodeURIComponent(bobId)}/avatar_url`, bobToken, prevBobAvatar ? { avatar_url: prevBobAvatar } : {}).catch(() => {});
      if (prevDirect) {
        await cs("PUT", `/_matrix/client/v3/user/${encodeURIComponent(bobId)}/account_data/m.direct`, bobToken, prevDirect).catch(() => {});
      }
      for (const roomId of createdRooms) {
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, bobToken, {}).catch(() => {});
      }
      await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
    }
    await avPage.close().catch(() => {});
  }
} else if (part("avatars")) {
  info("the avatars check (part 5a-2) needs a session page URL: skipped");
}

// --- 5b. The browser's answer about notifications, links and copy (step 18, part 1) --

const keyC = (page) => page.key("c", "KeyC", 67, 0, "c");

if (part("links")) {
  // Granted: the answer is in the row, and a reload finds it already (nothing is asked
  // again).
  const page = await Page.open("granted", demoUrl);
  await page.waitText("Rooms");
  await page.key("F2", "F2", 113);
  const allow = (await page.waitText("Allow notifications")) ? await page.find("Allow notifications") : null;
  ok("not asked yet: the settings offer Allow", !!allow);
  await send("Browser.grantPermissions", {
    permissions: ["notifications"], origin: new URL(pageUrl).origin, browserContextId: page.browserContextId,
  });
  if (allow) await page.click(allow[0], allow[1]);
  const said = await page.waitText("allowed", 5000);
  ok("allowed: the row says so, and Allow is gone", said && !(await page.text()).includes("Allow notifications"));
  await page.screenshot("9-allowed.png");
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  await page.key("F2", "F2", 113);
  const again = await page.waitText("allowed", 5000);
  ok("after a reload the row already says allowed, with nothing to ask",
    again && !(await page.text()).includes("Allow notifications"));
}

if (part("links")) {
  // A browser without notifications (an iPhone's tab): said, nothing to ask.
  const page = await Page.open("no-notifications", null);
  await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: "delete window.Notification;" });
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  await page.key("F2", "F2", 113);
  const said = await page.waitText("not available", 5000);
  ok("without the Notification API: the row says not available, with no Allow",
    said && !(await page.text()).includes("Allow notifications"));
  await page.screenshot("10-no-notifications.png");
}

if (part("links")) {
  // Copy where the page has no clipboard (plain http, not a secure context).
  const plain = new URL(demoUrl);
  plain.hostname = "plain.test";
  const page = await Page.open("plain-http", plain.href);
  await page.waitText("Rooms");
  const none = await page.eval("!window.isSecureContext && navigator.clipboard === undefined");
  ok("plain http: the page has no clipboard", none === true);
  await page.key("ArrowUp", "ArrowUp", 38);
  await keyC(page);
  ok("no clipboard: the app says it could not copy", await page.waitText("Could not copy", 5000));
  ok("and the console names the kind only", consoleLines.some((line) => line.includes("matrix-rat: no clipboard here")));
  await page.screenshot("11-no-clipboard.png");
}

if (part("links")) {
  // Copy that the browser refuses.
  const page = await Page.open("refused-copy", demoUrl);
  await page.waitText("Rooms");
  await page.eval(`Object.defineProperty(navigator, "clipboard", { configurable: true, value: {
    writeText: () => Promise.reject(new DOMException("secret-clipboard-reason", "NotAllowedError")) } }); true`);
  await page.key("ArrowUp", "ArrowUp", 38);
  await keyC(page);
  ok("a refused copy: the app says it could not copy", await page.waitText("Could not copy", 5000));
  ok("and the console names the kind, not the reason",
    consoleLines.some((line) => line.includes("matrix-rat: the browser refused to copy")) &&
    !consoleLines.some((line) => line.includes("secret-clipboard-reason") || line.includes("NotAllowedError")));
}

// --- 6. Files in the shell (step 16): picker, drop, paste, too-large, download -------

if (fixturesDir && part("files")) {
  const page = await Page.open("files", demoUrl);
  await page.waitText("Rooms");
  await page.cmd("DOM.enable");
  await page.cmd("Page.setInterceptFileChooserDialog", { enabled: true });

  // Instrument #file-picker.click() (gesture + attributes) and Blob.prototype.arrayBuffer
  // (to prove >LARGE_FILE files are never read).
  await page.eval(`(() => {
    window.__pickCalls = [];
    window.__reads = [];
    const origClick = HTMLInputElement.prototype.click;
    HTMLInputElement.prototype.click = function () {
      if (this.id === 'file-picker') {
        window.__pickCalls.push({
          active: navigator.userActivation ? navigator.userActivation.isActive : null,
          accept: this.getAttribute('accept'),
          multiple: this.multiple,
        });
      }
      return origClick.apply(this, arguments);
    };
    const origAb = Blob.prototype.arrayBuffer;
    Blob.prototype.arrayBuffer = function () {
      window.__reads.push({ name: typeof this.name === 'string' ? this.name : null, size: this.size });
      return origAb.apply(this, arguments);
    };
    return true;
  })()`);

  const helloPath = join(fixturesDir, "hello.txt");
  const secondPath = join(fixturesDir, "second.txt");
  const avatarPath = join(fixturesDir, "avatar.png");
  const hugePath = join(fixturesDir, "huge.bin");

  // 6a. Clicking the paperclip opens the hidden file picker inside the gesture;
  // DOM.setFileInputFiles attaches multiple files to the composer.
  const clip = await page.find("📎");
  const chooser1P = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === page.sessionId);
  if (clip) await page.click(clip[0], clip[1]);
  const chooser1 = clip ? await chooser1P.catch(() => null) : null;
  const pick1 = (await page.eval("window.__pickCalls[0]")) ?? null;
  if (chooser1) {
    await page.cmd("DOM.setFileInputFiles", {
      backendNodeId: chooser1.backendNodeId,
      files: [helloPath, secondPath],
    });
  }
  const pickedBoth = !!chooser1 && (await page.waitFor(
    (t) => t.includes("hello.txt") && t.includes("second.txt") && t.includes("✕"),
    "both picked chips",
  ));
  ok("file picker: clicking attach opens picker in gesture and attaches multiple files",
    pickedBoth && chooser1?.mode === "selectMultiple" && pick1?.active === true &&
      pick1?.accept === null && pick1?.multiple === true,
    chooser1 ? `mode=${chooser1.mode}, accept=${pick1?.accept}, active=${pick1?.active}` : "no chooser");
  await page.screenshot("12-files-attached.png");

  // Send the attached chips in the demo so the composer clears, then pick hello.txt a
  // second time to verify `input.value = ""` lets the same file trigger `change` again.
  await page.key("Enter", "Enter", 13);
  await page.waitGone("✕", 5000);
  const chooser2P = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === page.sessionId);
  await page.key("a", "KeyA", 65, 1); // Alt-A
  const chooser2 = await chooser2P.catch(() => null);
  if (chooser2) {
    await page.cmd("DOM.setFileInputFiles", {
      backendNodeId: chooser2.backendNodeId,
      files: [helloPath],
    });
  }
  const repicked = !!chooser2 && (await page.waitFor(
    (t) => t.includes("hello.txt") && t.includes("✕"),
    "hello.txt re-attached",
  ));
  ok("file picker: picking the same file a second time still attaches it", repicked);

  // 6b. Cancelling the picker leaves the app and existing chips untouched, and the picker
  // opens cleanly again afterwards.
  const beforeCancel = await page.text();
  const chooser3P = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === page.sessionId);
  await page.key("a", "KeyA", 65, 1); // Alt-A
  const chooser3 = await chooser3P.catch(() => null);
  if (chooser3) {
    await page.cmd("DOM.setFileInputFiles", { backendNodeId: chooser3.backendNodeId, files: [] });
    await page.eval("document.getElementById('file-picker').dispatchEvent(new Event('cancel'))");
  }
  await sleep(300);
  const afterCancel = await page.text();
  const pickerVal = await page.eval("document.getElementById('file-picker').value");
  ok("file picker: cancel leaves the app as it was",
    !!chooser3 && afterCancel === beforeCancel && pickerVal === "");

  // Remove the waiting chip (Backspace in an empty composer) before testing drop/paste.
  await page.key("Backspace", "Backspace", 8);
  await page.waitGone("✕", 5000);

  // 6c. Avatar picker: opens with accept="image/*" and multiple=false inside the gesture.
  await page.key("F2", "F2", 113);
  const profileRow = (await page.waitText("Profile")) ? await page.find("Profile") : null;
  if (profileRow) await page.click(profileRow[0], profileRow[1]);
  const avatarField = (await page.waitText("Avatar file")) ? await page.find("Avatar file") : null;
  const avatarChooserP = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === page.sessionId);
  if (avatarField) await page.click(avatarField[0], avatarField[1]);
  const avatarChooser = avatarField ? await avatarChooserP.catch(() => null) : null;
  const avatarPick = (await page.eval("window.__pickCalls.at(-1)")) ?? null;
  if (avatarChooser) {
    await page.cmd("DOM.setFileInputFiles", {
      backendNodeId: avatarChooser.backendNodeId,
      files: [avatarPath],
    });
  }
  const avatarReady = !!avatarChooser && (await page.waitText("Picture ready"));
  ok("avatar picker: opens single image/* picker in gesture and loads picture",
    avatarReady && avatarChooser?.mode === "selectSingle" && avatarPick?.active === true &&
      avatarPick?.accept === "image/*" && avatarPick?.multiple === false,
    avatarPick ? `mode=${avatarChooser?.mode}, accept=${avatarPick.accept}, multiple=${avatarPick.multiple}` : "no chooser");
  await page.key("Escape", "Escape", 27);
  await page.waitGone("Avatar file");

  // 6d. Drag and drop: a dropped link (`text/uri-list`) is prevented and ignored (the
  // page stays where it was, nothing attached or pasted); a dropped file sets
  // dropEffect="copy", is prevented, and attaches as a chip in the composer.
  const uriDropResult = await page.eval(`(() => {
    const term = document.getElementById('term');
    const desc = Object.getOwnPropertyDescriptor(DataTransfer.prototype, 'dropEffect');
    const uriDt = new DataTransfer();
    uriDt.setData('text/uri-list', 'https://example.invalid/leave');
    uriDt.setData('text/plain', 'https://example.invalid/leave');
    const uriEffects = [];
    Object.defineProperty(uriDt, 'dropEffect', {
      configurable: true,
      get() { return desc.get.call(this); },
      set(v) { uriEffects.push(v); desc.set.call(this, v); },
    });
    const uriOver = new DragEvent('dragover', { bubbles: true, cancelable: true, dataTransfer: uriDt });
    term.dispatchEvent(uriOver);
    const uriDrop = new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: uriDt });
    term.dispatchEvent(uriDrop);
    return {
      overPrevented: uriOver.defaultPrevented,
      dropPrevented: uriDrop.defaultPrevented,
      uriEffects,
      href: location.href,
    };
  })()`);
  await sleep(250);
  const afterUriDrop = await page.text();
  ok("drag and drop: a dropped text/uri-list is prevented and leaves the page and app alone",
    uriDropResult.overPrevented && uriDropResult.dropPrevented &&
      uriDropResult.uriEffects.includes("none") && uriDropResult.href === demoUrl &&
      !afterUriDrop.includes("example.invalid") && !afterUriDrop.includes("✕"),
    JSON.stringify(uriDropResult));

  const dropResult = await page.eval(`(() => {
    const term = document.getElementById('term');
    const desc = Object.getOwnPropertyDescriptor(DataTransfer.prototype, 'dropEffect');
    const fileDt = new DataTransfer();
    fileDt.items.add(new File(['dropped content\\n'], 'dropped.txt', { type: 'text/plain' }));
    const dropEffects = [];
    Object.defineProperty(fileDt, 'dropEffect', {
      configurable: true,
      get() { return desc.get.call(this); },
      set(v) { dropEffects.push(v); desc.set.call(this, v); },
    });
    const fileOver = new DragEvent('dragover', { bubbles: true, cancelable: true, dataTransfer: fileDt });
    term.dispatchEvent(fileOver);
    const dropEv = new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: fileDt });
    term.dispatchEvent(dropEv);
    return {
      fileOverPrevented: fileOver.defaultPrevented,
      dropEffects,
      dropPrevented: dropEv.defaultPrevented,
    };
  })()`);
  const droppedShown = await page.waitFor(
    (t) => t.includes("dropped.txt") && t.includes("✕"),
    "dropped.txt chip",
  );
  ok("drag and drop: file dragover/drop prevented with copy dropEffect and attached",
    droppedShown && dropResult.fileOverPrevented &&
      dropResult.dropEffects.includes("copy") && dropResult.dropPrevented,
    JSON.stringify(dropResult));

  // 6e. Paste: text-only paste goes to the composer (step 13); a paste carrying a file
  // (even with accompanying text/plain) attaches only the file as a chip (step 16).
  const textPastePrevented = await page.eval(`(() => {
    const textDt = new DataTransfer();
    textDt.setData('text/plain', 'plain-pasted-text');
    const textPaste = new ClipboardEvent('paste', { bubbles: true, cancelable: true, clipboardData: textDt });
    document.dispatchEvent(textPaste);
    return textPaste.defaultPrevented;
  })()`);
  const textPasted = await page.waitText("plain-pasted-text", 5000);
  await page.key("c", "KeyC", 67, 2); // Ctrl-C clears draft
  await page.waitGone("plain-pasted-text", 5000);
  const filePastePrevented = await page.eval(`(() => {
    const fileDt = new DataTransfer();
    const png = Uint8Array.from(atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII='), c => c.charCodeAt(0));
    fileDt.items.add(new File([png], '', { type: 'image/png' }));
    fileDt.setData('text/plain', 'file-name-must-not-paste');
    const filePaste = new ClipboardEvent('paste', { bubbles: true, cancelable: true, clipboardData: fileDt });
    document.dispatchEvent(filePaste);
    return filePaste.defaultPrevented;
  })()`);
  const pastedShown = await page.waitFor(
    (t) => t.includes("image.png") && t.includes("✕"),
    "pasted image.png chip",
  );
  const leakedText = (await page.text()).includes("file-name-must-not-paste");
  ok("paste: text-only paste reaches composer; file paste attaches image.png without pasting text",
    textPasted && textPastePrevented && pastedShown && filePastePrevented && !leakedText,
    `text=${textPasted}, file=${pastedShown}, leakedText=${leakedText}`);

  // 6f. Too-large file (>100 MB): named in UI as too large, NEVER read (0 arrayBuffer calls).
  await page.eval("window.__reads = []");
  const hugeChooserP = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === page.sessionId);
  await page.key("a", "KeyA", 65, 1); // Alt-A
  const hugeChooser = await hugeChooserP.catch(() => null);
  if (hugeChooser) {
    await page.cmd("DOM.setFileInputFiles", {
      backendNodeId: hugeChooser.backendNodeId,
      files: [hugePath],
    });
  }
  const hugeToast = !!hugeChooser && (await page.waitText("huge.bin is too large"));
  const hugeReads = await page.eval("window.__reads.slice()");
  ok("too-large file (picker): named as too large and never read",
    hugeToast && hugeReads.length === 0,
    `reads=${hugeReads.length}`);
  await page.screenshot("13-too-large.png");

  // Also check a synthetic >100 MB dropped file (150 MB) is refused without reading.
  await page.eval(`(() => {
    window.__reads = [];
    const f = new File(['x'], 'giant.mkv', { type: 'video/x-matroska' });
    Object.defineProperty(f, 'size', { value: 150000000 });
    const dt = new DataTransfer();
    dt.items.add(f);
    const ev = new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt });
    document.dispatchEvent(ev);
    return true;
  })()`);
  const giantToast = await page.waitText("giant.mkv is too large");
  const giantReads = await page.eval("window.__reads.slice()");
  ok("too-large file (drop): named as too large and never read",
    giantToast && giantReads.length === 0,
    `reads=${giantReads.length}`);
}

// 6g. Download caught via CDP Browser.setDownloadBehavior: filename, exact binary bytes,
// and delayed URL.revokeObjectURL after the download starts.
if (downloadsDir && part("download")) {
  const targetUrl = downloadDemoUrl || demoUrl;
  const dlPage = await Page.open("download", targetUrl);
  await dlPage.waitText("Rooms");
  const hasHook = await dlPage.eval("typeof window.wasmBindings?.smoke_download === 'function'");
  if (!hasHook) {
    info("download headless case skipped: build has no smoke-download feature (set SMOKE_DOWNLOAD_DIST)");
  } else {
    await send("Browser.setDownloadBehavior", {
      behavior: "allow",
      browserContextId: dlPage.browserContextId,
      downloadPath: downloadsDir,
      eventsEnabled: true,
    });
    await dlPage.eval(`(() => {
      window.__dl = { created: [], revoked: [], timers: [] };
      const origCreate = URL.createObjectURL.bind(URL);
      const origRevoke = URL.revokeObjectURL.bind(URL);
      const origSetTimeout = window.setTimeout.bind(window);
      URL.createObjectURL = (blob) => {
        const u = origCreate(blob);
        window.__dl.created.push(u);
        return u;
      };
      URL.revokeObjectURL = (u) => {
        window.__dl.revoked.push(u);
        return origRevoke(u);
      };
      window.setTimeout = (fn, ms, ...args) => {
        if (typeof ms === 'number' && ms >= 50000) {
          window.__dl.timers.push({ fn: () => fn(...args), ms });
          return 0;
        }
        return origSetTimeout(fn, ms, ...args);
      };
      return true;
    })()`);

    const payload = Buffer.concat([
      Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0xff, 0x42]),
      Buffer.from("matrix-rat browser download check\n", "utf8"),
    ]);
    const fileName = "archive-demo.bin";
    const willBeginP = waitEvent("Browser.downloadWillBegin");
    const completedP = waitEvent(
      "Browser.downloadProgress",
      (d) => d.params.state === "completed" || d.params.state === "canceled",
    );
    await dlPage.eval(
      `window.wasmBindings.smoke_download(${JSON.stringify(fileName)}, "application/octet-stream", new Uint8Array(${JSON.stringify([...payload])}))`,
    );
    const willBegin = await willBeginP;
    const completed = await completedP;
    const savedPath = join(downloadsDir, fileName);
    const savedBytes = existsSync(savedPath) ? readFileSync(savedPath) : null;
    const bytesMatch = savedBytes !== null && savedBytes.equals(payload);
    const beforeRevoke = await dlPage.eval(
      "({ created: window.__dl.created.slice(), revoked: window.__dl.revoked.slice(), timerMs: window.__dl.timers.map(t => t.ms) })",
    );
    await dlPage.eval("for (const t of window.__dl.timers) t.fn(); true");
    const afterRevoke = await dlPage.eval("window.__dl.revoked.slice()");
    const revokedSameUrl =
      beforeRevoke.created.length === 1 &&
      beforeRevoke.created[0].startsWith("blob:") &&
      beforeRevoke.revoked.length === 0 &&
      beforeRevoke.timerMs.length === 1 &&
      afterRevoke.length === 1 &&
      afterRevoke[0] === beforeRevoke.created[0];
    ok("download: Browser.setDownloadBehavior receives exact filename and binary bytes",
      willBegin.suggestedFilename === fileName && completed.state === "completed" && bytesMatch,
      `name=${willBegin.suggestedFilename}, state=${completed.state}, bytes=${savedBytes?.length ?? 0}/${payload.length}`);
    ok("download: blob URL stays valid until download starts and is revoked on timer",
      revokedSameUrl,
      `delay=${beforeRevoke.timerMs.join(",")}ms, revoked=${afterRevoke.length}`);
  }
}

// --- 7. The service worker (step 17) -------------------------------------------------

// A built worker's name, version and files (as tools/post_build.py wrote them).
function workerOf(dir) {
  const text = readFileSync(`${dir}/sw.js`, "utf8");
  const build = JSON.parse(text.match(/const BUILD = (".*?");/)?.[1] ?? '""');
  const files = JSON.parse(text.match(/const FILES = (\[[\s\S]*?\]);\n/)?.[1] ?? "[]");
  return { build, files, version: build.slice(0, build.lastIndexOf("-")) };
}
// Every file of a build, as the worker names them.
function filesOf(dir) {
  return readdirSync(dir, { recursive: true })
    .filter((file) => statSync(`${dir}/${file}`).isFile())
    .map((file) => `./${file.split("\\").join("/")}`)
    .sort();
}
const integrity = (file) => `sha384-${createHash("sha384").update(readFileSync(file)).digest("base64")}`;
// The check's own addresses on the server (check/serve.py), asked from here, not the page.
const server = async (what) => (await fetch(new URL(what, pageUrl))).json();
// The paths asked of the server since the last call (each entry is "<path> <status>").
const requests = async () => (await server("__requests")).map((entry) => entry.split(" ")[0]);
// The worker's caches as a page sees them: each one's name and the addresses kept in it.
const CACHES = `(async () => { const all = {}; for (const name of await caches.keys())
  all[name] = (await (await caches.open(name)).keys()).map((r) => r.url).sort(); return all; })()`;
const REGISTRATION = `navigator.serviceWorker.getRegistration().then((r) => r ? { scope: r.scope,
  active: r.active?.state ?? null, waiting: !!r.waiting, installing: r.installing?.state ?? null,
  viaCache: r.updateViaCache } : null)`;
const prefix = `matrix-rat ${pageUrl} `;
const addresses = (built) => built.files.map(([path]) => new URL(path, pageUrl).href).sort();
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const origin = new URL(pageUrl).origin;
const homeserver = new URL("_matrix/client/versions", pageUrl).href;
const VERSIONS = `fetch(${JSON.stringify(homeserver)}, { cache: "no-store" }).then((r) => r.json()).then(() => "answered", () => "failed")`;

if (part("worker")) {
  const dist = process.env.SMOKE_DIST;
  const next = process.env.SMOKE_NEXT || null;
  const built = workerOf(dist);
  const onDisk = filesOf(dist).filter((file) => file !== "./sw.js");
  const listed = built.files.map(([path]) => path);
  const wrong = built.files.filter(([path, sri]) => !onDisk.includes(path) || integrity(`${dist}/${path}`) !== sri);
  ok("the build wrote its name and every file of it, with its integrity, into the worker",
    /^\d+\.\d+\.\d+(-[\w.]+)?-[0-9a-f]{16}$/.test(built.build) && same(listed, onDisk) && wrong.length === 0,
    `${built.build}: ${listed.join(" ")}`);
  const own = new Set([new URL(pageUrl).pathname, ...built.files.map(([path]) => new URL(path, pageUrl).pathname)]);
  const barText = (b) => `matrix-rat ${b.version}`;

  const page = await Page.open("worker", demoUrl);
  await page.cmd("ServiceWorker.enable");
  await page.waitText("Rooms");
  let registration = null;
  for (let i = 0; i < 150 && registration?.active !== "activated"; i++) {
    await sleep(100);
    registration = await page.eval(REGISTRATION);
  }
  ok("the worker registers for the page's directory, its file never from the HTTP cache, and activates",
    registration?.scope === pageUrl && registration.viaCache === "none" && registration.active === "activated",
    JSON.stringify(registration));
  ok("the first visit stays the network's: the worker does not take the page over",
    (await page.eval("navigator.serviceWorker.controller === null")) === true);
  let kept = await page.eval(CACHES);
  ok("the build's files are kept in one cache named for the build, under their own addresses only",
    same(Object.keys(kept), [prefix + built.build]) && same(kept[prefix + built.build], addresses(built)),
    Object.entries(kept).map(([name, urls]) => `${name.slice(prefix.length)}: ${urls.length} files`).join(", "));

  // Loaded again: the worker controls the page and gives it every file of the build.
  await server("__requests");
  page.responses();
  await page.navigate(demoUrl);
  const drawn = await page.waitText("Rooms");
  const controlled = await page.eval("navigator.serviceWorker.controller !== null");
  const got = page.responses().filter((r) => r.origin === origin && own.has(r.path));
  const asked = (await requests()).filter((path) => own.has(path));
  ok("loaded again, the page is the worker's: every file of the build from its cache, none from the server",
    drawn && controlled && got.length >= 5 && got.every((r) => r.fromWorker) &&
      got.some((r) => r.path.endsWith(".wasm")) && asked.length === 0,
    `from the worker: ${got.filter((r) => r.fromWorker).map((r) => r.path).join(" ")}; ` +
      `from the server: ${asked.join(" ") || "none"}`);

  // The homeserver's address (here the server's /_matrix/, as behind trunk serve's proxy):
  // the same origin, not a file of the build.
  page.responses();
  const twice = [await page.eval(VERSIONS), await page.eval(VERSIONS)];
  const matrixGot = page.responses().filter((r) => r.path === new URL(homeserver).pathname);
  const matrixAsked = (await requests()).filter((path) => path === new URL(homeserver).pathname);
  ok("a request to the homeserver's address passes through the worker to the network",
    same(twice, ["answered", "answered"]) && matrixGot.length === 2 && matrixGot.every((r) => !r.fromWorker) &&
      matrixAsked.length === 2,
    `${matrixAsked.length} of 2 reached the server, ${matrixGot.filter((r) => r.fromWorker).length} answered by the worker`);

  // Another origin, from a page in the worker's scope that is not a file of the build
  // (and has no content security policy, which would refuse the request before any worker
  // saw it).
  page.responses();
  await page.navigate(new URL("passthrough-check", pageUrl).href);
  const pageGot = page.responses().filter((r) => r.path === "/passthrough-check");
  const inScope = await page.eval("navigator.serviceWorker.controller !== null");
  const otherUrl = new URL("other", process.env.SMOKE_OTHER).href;
  const otherAnswer = await page.eval(`fetch(${JSON.stringify(otherUrl)}, { cache: "no-store" }).then((r) => r.text(), () => "failed")`);
  const otherGot = page.responses().filter((r) => r.origin === new URL(otherUrl).origin);
  const otherAsked = await requests();
  ok("a page that is not the build's, and a request to another origin, pass through the worker",
    inScope && pageGot.length === 1 && !pageGot[0].fromWorker && otherAnswer === "from the other origin" &&
      otherGot.length === 1 && !otherGot[0].fromWorker &&
      otherAsked.includes("/passthrough-check") && otherAsked.includes("other:/other"),
    `controlled: ${inScope}; the page and the other origin answered by the worker: ` +
      `${pageGot.filter((r) => r.fromWorker).length + otherGot.filter((r) => r.fromWorker).length}`);

  // A login's answer comes back as the page's address with ?code=…&state=…: the page loads
  // from the cache, and no cache ever holds such an address.
  page.responses();
  await page.navigate(new URL("?code=x&state=y", pageUrl).href);
  const answerGot = page.responses().filter((r) => r.path === new URL(pageUrl).pathname);
  let answerBar = await page.update();
  for (let i = 0; i < 100 && answerBar.version !== barText(built); i++) {
    await sleep(100);
    answerBar = await page.update();
  }
  // Step 11's start takes the answer out of the address (no login of this tab is under
  // way: it says so) while the page itself comes from the worker.
  const answerNamed = await page.waitText("No OAuth login was started here");
  const answerSearch = await page.eval("location.search");
  kept = await page.eval(CACHES);
  const keys = Object.values(kept).flat();
  ok("the address of a login's answer loads the page from the cache, is cleaned by the start, and no cache holds it",
    answerGot.length === 1 && answerGot[0].fromWorker && answerBar.version === barText(built) &&
      answerNamed && answerSearch === "" &&
      keys.length > 0 && keys.every((key) => !key.includes("code=") && !key.includes("?") && !key.includes("#")),
    `${answerBar.version}; the address's query: ${answerSearch === "" ? "gone" : "kept"}; ${keys.length} kept addresses, none with a query`);

  // Offline: the network cut for the page; it starts again from the cache. Matrix needs
  // the network.
  await server("__requests");
  cut = true;
  const network = (offline) => page.cmd("Network.emulateNetworkConditions",
    { offline, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  await network(true);
  await page.navigate(demoUrl);
  const offlineDrawn = await page.waitText("Rooms");
  const offlineBar = await page.update();
  const offlineMatrix = await page.eval(VERSIONS);
  const reached = await requests();
  await page.screenshot("9-offline.png");
  await network(false);
  cut = false;
  ok("offline, a reload starts the demo from the cache; the homeserver cannot be reached",
    offlineDrawn && offlineBar.version === barText(built) && offlineMatrix === "failed" &&
      reached.filter((path) => path !== "/sw.js").length === 0,
    `${offlineBar.version}; the homeserver: ${offlineMatrix}; reached the server: ${reached.join(" ") || "nothing"}`);

  // From one build to the next (check/next-build.sh): a second tab, then the next build at
  // the same address.
  if (next) {
    const nextBuilt = workerOf(next);
    const second = await Page.open("worker, second tab", demoUrl, 1280, 800, "dark", page.context);
    const drawn = [await second.waitText("Rooms")];
    await page.navigate(demoUrl);
    drawn.push(await page.waitText("Rooms"));
    await server("__requests");
    await server("__swap");
    // The next build's .wasm is held back, so its worker is still installing while the
    // pages start to watch it (a real network: the files take seconds to come).
    await server("__hold_wasm");
    let installing = null;
    let midBar = null;
    try {
      // The next page load asks for the worker's file: the next build's.
      await second.navigate(demoUrl);
      drawn.push(await second.waitText("Rooms"));
      for (let i = 0; i < 150 && (installing === null || installing.installing === null); i++) {
        await sleep(100);
        installing = await second.eval(REGISTRATION);
      }
      // This tab starts after the worker's `updatefound`: it finds the worker installing.
      await page.navigate(demoUrl);
      drawn.push(await page.waitText("Rooms"));
      await sleep(500);
      installing = await page.eval(REGISTRATION);
      midBar = await page.update();
    } finally {
      await server("__release_wasm");
    }
    ok("a page that starts while the next build is still installing does not offer it yet",
      installing?.installing !== null && !installing.waiting && midBar?.button === null,
      JSON.stringify(installing));
    const offered = async (tab) => {
      let bar = await tab.update();
      for (let i = 0; i < 300 && bar.button === null; i++) {
        await sleep(100);
        bar = await tab.update();
      }
      return bar;
    };
    const offer = await offered(page);
    if (offer.button === null) {
      info(`registration: ${JSON.stringify(await page.eval(REGISTRATION))}`);
      info(`asked of the server since the swap: ${(await server("__requests")).join(" ")}`);
      info(`the worker's versions: ${workerLog.join("; ")}`);
    }
    ok("the next build's worker installs and waits, and the bar offers it once it has installed (both tabs drawn)",
      offer.shown && offer.text === "Update available, reload?" && offer.button === "Reload" &&
        offer.version === barText(built) && drawn.every(Boolean),
      `${offer.version} | ${offer.text} [${offer.button}]`);
    // Without an offer the rest cannot be checked.
    if (offer.button !== null) {
      await page.screenshot("10-update-offered.png");
      // On a phone: a finger as the pointer, 360 px wide. The version gives way; the prompt
      // and its button stay whole, in a taller bar and a button that can be tapped; the
      // note's gap is gone (it has no text).
      await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 5 });
      await page.cmd("Emulation.setDeviceMetricsOverride", { width: 360, height: 640, deviceScaleFactor: 1, mobile: true });
      await sleep(500);
      const narrow = await page.eval(`(() => { const b = document.getElementById('bar-reload').getBoundingClientRect();
        const t = document.getElementById('bar-update-text').getBoundingClientRect();
        const bar = document.getElementById('bar').getBoundingClientRect();
        const hit = document.elementFromPoint(b.left + b.width / 2, b.top + b.height / 2);
        return { left: t.left, right: b.right, width: innerWidth, height: b.height, bar: bar.height,
          coarse: matchMedia('(pointer: coarse)').matches,
          note: getComputedStyle(document.getElementById('bar-note')).display, hit: hit?.id ?? null }; })()`);
      const phone = await page.waitGeometry(fits);
      ok("on a phone's width the prompt and its button fit in the bar, and the button can be tapped",
        narrow.left >= 0 && narrow.right <= narrow.width && narrow.coarse === true &&
          Math.abs(narrow.bar - 32) < 0.5 && narrow.height >= 28 && narrow.note === "none" &&
          narrow.hit === "bar-reload" && fits(phone), JSON.stringify(narrow));
      await page.screenshot("10-update-phone.png");
      await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: false });
      await page.size(1280, 800);
      await sleep(500);
      const desktop = await page.eval(`({ bar: document.getElementById('bar').getBoundingClientRect().height,
        button: document.getElementById('bar-reload').getBoundingClientRect().height,
        coarse: matchMedia('(pointer: coarse)').matches })`);
      ok("on a desktop the bar stays 20 px and the button 16 px",
        desktop.coarse === false && Math.abs(desktop.bar - 20) < 0.5 && Math.abs(desktop.button - 16) < 0.5,
        JSON.stringify(desktop));
      const secondOffer = await offered(second);
      ok("the other tab offers it too", secondOffer.button === "Reload" && secondOffer.version === barText(built),
        `${secondOffer.version} | ${secondOffer.text}`);
      kept = await page.eval(CACHES);
      ok("while it waits, both builds are kept", same(Object.keys(kept).sort(), [prefix + built.build, prefix + nextBuilt.build].sort()) &&
        same(kept[prefix + nextBuilt.build], addresses(nextBuilt)),
        Object.keys(kept).map((name) => name.slice(prefix.length)).join(", "));

      // Never by itself: loaded again without Reload, the page still runs the first build.
      await sleep(1000);
      await page.navigate(demoUrl);
      const stillDrawn = await page.waitText("Rooms");
      const still = await offered(page);
      const waiting = (await page.eval(REGISTRATION))?.waiting === true;
      ok("the new build never takes over by itself: loaded again, the page runs the first build and offers the next",
        stillDrawn && still.version === barText(built) && still.button === "Reload" && waiting,
        `${still.version} | waiting: ${waiting}`);

      // Keys on the focused Reload button are the button's, not the app's: Escape only
      // lets go of it (the help behind stays), and Enter presses it.
      await page.key("F1", "F1", 112);
      const helpOpen = await page.waitText("This help");
      await page.eval("document.getElementById('bar-reload').focus()");
      await page.key("Escape", "Escape", 27);
      await sleep(300);
      const blurred = await page.eval("document.activeElement?.id !== 'bar-reload'");
      const helpStays = (await page.text()).includes("This help");
      ok("Escape on the focused Reload button lets go of it and does not reach the app",
        helpOpen && blurred === true && helpStays, `blurred: ${blurred}, the help stays: ${helpStays}`);
      await page.key("Escape", "Escape", 27);
      await page.waitGone("This help");

      // Reload, in the bar, from the keyboard: the page loads again in the next build, and
      // so does the other tab.
      await page.eval("document.getElementById('bar-reload').focus()");
      await page.key("Enter", "Enter", 13, 0, "\r");
      const updated = async (tab) => {
        let bar = null;
        for (let i = 0; i < 300 && bar?.version !== barText(nextBuilt); i++) {
          await sleep(100);
          bar = await tab.update().catch(() => null);
        }
        return bar ?? { version: "none", shown: false };
      };
      const after = await updated(page);
      const afterDrawn = await page.waitText("Rooms");
      ok("Reload brings the next build: the bar's version changes, the prompt is gone",
        after.version === barText(nextBuilt) && !after.shown && afterDrawn, `${offer.version} -> ${after.version}`);
      await page.screenshot("11-updated.png");
      const secondAfter = await updated(second);
      ok("the other tab follows: it loads again in the next build", secondAfter.version === barText(nextBuilt) && !secondAfter.shown,
        secondAfter.version);
      kept = await page.eval(CACHES);
      ok("the first build's cache is gone", same(Object.keys(kept), [prefix + nextBuilt.build]) &&
        same(kept[prefix + nextBuilt.build], addresses(nextBuilt)),
        Object.keys(kept).map((name) => name.slice(prefix.length)).join(", "));
    }
  } else {
    info("no SMOKE_NEXT: the update from one build to the next is not checked");
  }
}

// --- The console -----------------------------------------------------------------

// The network cut on purpose (section 5): the homeserver's request fails, as it should.
const expected = (line) => line.startsWith("[offline] ") && /ERR_INTERNET_DISCONNECTED|Failed to fetch/i.test(line);
const bad = consoleLines.filter((line) => !expected(line) && /exception|csp-violation|panic|\[error\]|(?:browser|worker) error/i.test(line));
ok("no exception, CSP violation, panic or error on the console", bad.length === 0);
// The browser's lines of failed requests: only the Matrix API's answers that something
// is not there (the SDK asks for the secret storage's key, which a new account has not).
// (And, while the network is cut on purpose, its own failures.)
const unexpected = networkLines.filter((line) => line.level === "error" &&
  !(line.text.includes("status of 404") && line.path.startsWith("/_matrix/client/")) &&
  !(line.offline && /ERR_INTERNET_DISCONNECTED|Failed to fetch/i.test(line.text)));
ok("failed requests: only the Matrix API's 404s", unexpected.length === 0,
  `${networkLines.length} line(s) of the browser's`);
const leaked = secrets.filter((value) => value && consoleLines.some((line) => line.includes(value)));
ok("the console names no password, token, passphrase, store, account or device",
  leaked.length === 0, `${secrets.filter(Boolean).length} values looked for`);
const inAddresses = hidden.filter((value) => value && networkUrls.some((url) => url.includes(value)));
ok("no password, token, passphrase or store in an address asked for", inAddresses.length === 0);
console.log("console:");
for (const line of consoleLines) console.log(`  ${line}`);

ws.close();
const failed = results.filter((r) => !r.pass).length;
console.log(`${results.length - failed} passed, ${failed} failed`);
process.exit(failed ? 1 : 0);
