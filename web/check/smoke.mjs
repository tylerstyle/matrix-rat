// Drives the page in headless Chromium over the DevTools protocol (Node: its built-in
// WebSocket and fetch, no npm packages). See check/smoke.sh.
//
//   node check/smoke.mjs <page URL> <DevTools port> [screenshot dir]
//
// Each part runs in a browser context of its own (its own storage). Prints only steps,
// results and the page's console lines (which name kinds only).

import { createHash } from "node:crypto";
import { readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";

const [pageUrl, debugPort, shots] = process.argv.slice(2);
const DEBUG = `http://127.0.0.1:${debugPort}`;
const results = [];
const consoleLines = [];
// Every response a page got: its session, its path and whether the service worker gave it.
const responses = [];
// Set while the network is cut on purpose: what fails then is marked as expected.
let cut = false;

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
  } else if (data.method === "Log.entryAdded") {
    // The page's own files only: their path says which one failed.
    const url = data.params.entry.url;
    const path = url?.startsWith("http") ? ` (${new URL(url).pathname})` : "";
    consoleLines.push(`${mark}[browser ${data.params.entry.level}] ${data.params.entry.text}${path}`);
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
};
const workers = new Set();
// The service worker's versions as DevTools reports them (ServiceWorker.enable), for when
// a check of the worker fails.
const versionStates = new Map();
const workerLog = [];
// SMOKE_ONLY=<part>: only that part (plain, demo, framed, scheme, worker).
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
  // A tab in a browser context of its own (its own storage and service workers), or in
  // the given one's.
  static async open(name, url, width = 1280, height = 800, scheme = "dark", context = null) {
    const browserContextId = context ?? (await send("Target.createBrowserContext")).browserContextId;
    // A window of its own: a tab behind another one is hidden, and a hidden page draws no
    // frames (and gives no screenshot).
    const { targetId } = await send("Target.createTarget", { url: "about:blank", browserContextId, newWindow: true });
    const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
    const page = new Page(name, sessionId);
    page.context = browserContextId;
    await page.cmd("Runtime.enable");
    await page.cmd("Log.enable");
    await page.cmd("Page.enable");
    await page.cmd("Network.enable");
    await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: CSP_WATCH });
    await page.cmd("Emulation.setFocusEmulationEnabled", { enabled: true });
    await page.size(width, height);
    await page.scheme(scheme);
    if (url) await page.navigate(url);
    return page;
  }
  constructor(name, sessionId) {
    this.name = name;
    this.sessionId = sessionId;
  }
  cmd(method, params = {}) {
    return send(method, params, this.sessionId);
  }
  size(width, height) {
    return this.cmd("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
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
      const row = g?.firstElementChild; const cell = row?.firstElementChild?.getBoundingClientRect();
      const last = g?.lastElementChild?.getBoundingClientRect();
      return { rows: g ? g.children.length : 0, columns: row ? row.children.length : 0,
        cellW: cell?.width ?? 0, cellH: cell?.height ?? 0, lastBottom: last?.bottom ?? 0,
        rowRight: row ? row.lastElementChild.getBoundingClientRect().right : 0,
        term: { top: t.top, bottom: t.bottom, left: t.left, right: t.right }, barBottom: bar.bottom }; })()`);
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
  title() {
    return this.eval("document.title");
  }
  overlay() {
    return this.eval(`(() => { const o = document.getElementById('overlay');
      const a = document.getElementById('overlay-link');
      return { shown: !o.hidden, text: document.getElementById('overlay-text').textContent,
        link: a.hidden ? null : a.getAttribute('href'), linkText: a.textContent }; })()`);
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

// --- 1. Without ?demo: a note and a link, no app --------------------------------

if (part("plain")) {
  const page = await Page.open("plain", pageUrl);
  let overlay;
  for (let i = 0; i < 100; i++) {
    overlay = await page.overlay();
    if (overlay.shown) break;
    await sleep(100);
  }
  ok("without ?demo: the page says it runs only the demo, with a link to it",
    overlay.shown && overlay.text.includes("runs only the demo") && overlay.link?.endsWith("?demo"),
    `${overlay.text} / ${overlay.linkText} -> ${overlay.link}`);
  ok("without ?demo: no grid", (await page.eval(`!${GRID}`)) === true);
  const bar = await page.bar();
  ok("the top bar names the version", /^matrix-rat \d+\.\d+\.\d+$/.test(bar), bar);
  await page.screenshot("1-without-demo.png");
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
  const fontOk = await page.eval("document.fonts.check('15px MatrixRatMono') && document.fonts.check('bold 15px MatrixRatMono')");
  ok("the bundled font is loaded, regular and bold", fontOk === true);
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

  // A chord: Ctrl-P opens the palette (and the browser does not print).
  await page.key("p", "KeyP", 80, 2);
  ok("Ctrl-P reaches the app: the palette", await page.waitText("Command palette"));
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
  // Ctrl-Q reaches the app, which does not quit in the browser.
  await page.key("q", "KeyQ", 81, 2);
  await sleep(500);
  const still = await page.overlay();
  ok("Ctrl-Q does not close the app", !still.shown && (await page.text()).includes("Rooms"));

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
  await page.screenshot("3-settings.png");
  await page.key("Escape", "Escape", 27);
  await page.waitGone("Allow notifications");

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

  // A resize: the grid is measured and drawn again at the new size.
  await page.size(900, 600);
  const smaller = await page.waitGeometry((x) => x.columns < g.columns && x.rows < g.rows && fits(x));
  ok("a window resize draws the grid again at the new size", smaller.columns < g.columns && smaller.rows < g.rows && fits(smaller),
    `${sizeNote(g)} -> ${sizeNote(smaller)}`);
  await page.screenshot("5-resized.png");
  await page.size(1280, 800);
  const back = await page.waitGeometry((x) => x.columns === g.columns && x.rows === g.rows && fits(x));
  ok("and back", back.columns === g.columns && back.rows === g.rows && fits(back), sizeNote(back));

  // The wheel over the messages scrolls them: in a small window, where the messages of
  // #rust do not fit.
  await page.size(720, 420);
  const small = await page.waitGeometry((x) => x.rows < 24 && fits(x));
  const rust = await page.find(" rust", 0, 25);
  if (rust) await page.click(rust[0] + small.cellW * 2, rust[1]);
  await page.waitFor((t) => t.split("\n")[0].includes("#rust"), "#rust opened");
  await sleep(300);
  const before = await page.text();
  const [x, y] = [small.term.left + small.columns * small.cellW * 0.7, small.term.top + small.rows * small.cellH * 0.4];
  for (let i = 0; i < 3; i++) {
    await page.cmd("Input.dispatchMouseEvent", { type: "mouseWheel", x, y, deltaX: 0, deltaY: -100 });
  }
  const scrolled = await page.waitFor((t) => t !== before, "the messages to scroll", 5000);
  ok("the wheel reaches the app: the messages scroll", scrolled, sizeNote(small));
  await page.screenshot("6-wheel.png");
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
  ok("the stored settings are read and the theme follows the system's scheme", light !== dark, `${dark} -> ${light}`);
  await page.screenshot("8-light.png");
  await page.scheme("dark");
  let again = light;
  for (let i = 0; i < 50 && again === light; i++) {
    await sleep(100);
    again = await page.background();
  }
  ok("and back to dark", again === dark, again);
}

// --- 5. The service worker -----------------------------------------------------------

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
  kept = await page.eval(CACHES);
  const keys = Object.values(kept).flat();
  ok("the address of a login's answer loads the page from the cache, and no cache holds it",
    answerGot.length === 1 && answerGot[0].fromWorker && answerBar.version === barText(built) &&
      keys.length > 0 && keys.every((key) => !key.includes("code=") && !key.includes("?") && !key.includes("#")),
    `${answerBar.version}; ${keys.length} kept addresses, none with a query`);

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
console.log("console:");
for (const line of consoleLines) console.log(`  ${line}`);

ws.close();
const failed = results.filter((r) => !r.pass).length;
console.log(`${results.length - failed} passed, ${failed} failed`);
process.exit(failed ? 1 : 0);
