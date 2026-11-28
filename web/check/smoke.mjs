// Drives the page in headless Chromium over the DevTools protocol (Node: its built-in
// WebSocket and fetch, no npm packages). See check/smoke.sh.
//
//   node check/smoke.mjs <page URL> <DevTools port> [screenshot dir]
//
// Each part runs in a browser context of its own (its own storage). Prints only steps,
// results and the page's console lines (which name kinds only).

import { writeFileSync } from "node:fs";

const [pageUrl, debugPort, shots] = process.argv.slice(2);
const DEBUG = `http://127.0.0.1:${debugPort}`;
const results = [];
const consoleLines = [];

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
  console.log("FAIL  the check took more than 4 minutes");
  process.exit(1);
}, 240000).unref();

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
  if (data.id && pending.has(data.id)) {
    const { resolve, reject } = pending.get(data.id);
    pending.delete(data.id);
    data.error ? reject(new Error(data.error.message)) : resolve(data.result);
  } else if (data.method === "Runtime.consoleAPICalled") {
    const text = data.params.args.map((a) => a.value ?? a.description ?? "").join(" ");
    consoleLines.push(`[${data.params.type}] ${text}`);
  } else if (data.method === "Runtime.exceptionThrown") {
    consoleLines.push(`[exception] ${data.params.exceptionDetails.text}`);
  } else if (data.method === "Log.entryAdded") {
    // The page's own files only: their path says which one failed.
    const url = data.params.entry.url;
    const path = url?.startsWith("http") ? ` (${new URL(url).pathname})` : "";
    consoleLines.push(`[browser ${data.params.entry.level}] ${data.params.entry.text}${path}`);
  }
};
function send(method, params = {}, sessionId) {
  const id = nextId++;
  ws.send(JSON.stringify({ id, method, params, sessionId }));
  return new Promise((resolve, reject) => pending.set(id, { resolve, reject }));
}

// Every content security policy violation on the console: the directive and the kind of
// what was blocked, never its address.
const CSP_WATCH = `document.addEventListener("securitypolicyviolation", (e) =>
  console.warn("csp-violation: " + e.effectiveDirective + " " + (String(e.blockedURI).split(":")[0] || "-")));`;

const GRID = "document.getElementById('term_ratzilla_grid')";

class Page {
  static async open(name, url, width = 1280, height = 800, scheme = "dark") {
    const { browserContextId } = await send("Target.createBrowserContext");
    const { targetId } = await send("Target.createTarget", { url: "about:blank", browserContextId });
    const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
    const page = new Page(name, sessionId);
    await page.cmd("Runtime.enable");
    await page.cmd("Log.enable");
    await page.cmd("Page.enable");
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
      const row = g?.firstElementChild; const cell = row?.firstElementChild?.getBoundingClientRect();
      const last = g?.lastElementChild?.getBoundingClientRect();
      return { rows: g ? g.children.length : 0, columns: row ? row.children.length : 0,
        cellW: cell?.width ?? 0, cellH: cell?.height ?? 0, lastBottom: last?.bottom ?? 0,
        rowRight: row ? row.lastElementChild.getBoundingClientRect().right : 0,
        term: { top: t.top, bottom: t.bottom, left: t.left, right: t.right }, barBottom: bar.bottom,
        keybar: kbRect ? { top: kbRect.top, bottom: kbRect.bottom, height: kbRect.height } : null }; })()`);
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
      return { shown: !o.hidden, text: document.getElementById('overlay-text').textContent,
        link: a.hidden ? null : a.getAttribute('href'), linkText: a.textContent }; })()`);
  }
  bar() {
    return this.eval("document.getElementById('bar').textContent");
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

{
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

{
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

{
  const page = await Page.open("touch", demoUrl, 720, 420);
  await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 2 });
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

  // Find a visible message line in the timeline (to the right of the sidebar) and tap it to select.
  const msgPoint = await page.eval(`(() => {
    const g = ${GRID}; if (!g) return null;
    const rows = [...g.children];
    for (let r = 3; r < rows.length - 5; r++) {
      const cells = [...rows[r].children];
      for (let c = 26; c < cells.length - 4; c++) {
        if ((cells[c].textContent || "").trim().length > 0) {
          const rect = cells[c].getBoundingClientRect();
          return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2, row: r, col: c,
            bg: getComputedStyle(cells[c]).backgroundColor };
        }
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

{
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

{
  // Phone-sized coarse pointer page: key bar appears automatically via matchMedia, and
  // visualViewport shrinking (iOS soft keyboard without window resize, plus CDP metrics)
  // gives fewer grid rows while keeping the key bar and composer visible.
  const page = await Page.open("viewport", null, 390, 844);
  await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await page.size(390, 844, true);
  await page.navigate(demoUrl);
  // Wait for the demo chat to render (composer icons appear in narrow chat view).
  await page.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on phone");
  const full = await page.waitGeometry((x) => x.rows > 25 && x.keybar !== null && fits(x));
  const coarse = await page.eval("window.matchMedia('(pointer: coarse)').matches");
  const kbAuto = await page.keybarState();
  ok("coarse pointer shows key bar automatically without mr.keybar override",
    coarse === true && kbAuto.visible === true && full.keybar !== null && fits(full),
    `coarse=${coarse}, ${sizeNote(full)}`);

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
  const barAtBottom = vvShrunk.keybar !== null &&
    Math.abs(vvShrunk.keybar.top - vvShrunk.term.bottom) < 0.5 &&
    Math.abs(vvShrunk.keybar.bottom - 452) < 1.5;
  ok("visualViewport shrink (no window resize) reduces rows and keeps key bar & composer visible",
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
  ok("CDP device metrics shrink reduces rows and keeps key bar & composer visible",
    cdpShrunk.rows < full.rows && fits(cdpShrunk) && cdpComposer && cdpShrunk.keybar !== null &&
    Math.abs(cdpShrunk.keybar.bottom - 460) < 1.5,
    `${sizeNote(full)} -> ${sizeNote(cdpShrunk)}`);
}

// --- 3. In a frame: refused ----------------------------------------------------------

{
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

{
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

// --- The console -----------------------------------------------------------------

const bad = consoleLines.filter((line) => /exception|csp-violation|panic|\[error\]|browser error/i.test(line));
ok("no exception, CSP violation, panic or error on the console", bad.length === 0);
console.log("console:");
for (const line of consoleLines) console.log(`  ${line}`);

ws.close();
const failed = results.filter((r) => !r.pass).length;
console.log(`${results.length - failed} passed, ${failed} failed`);
process.exit(failed ? 1 : 0);
