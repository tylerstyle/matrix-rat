// Drives the page in headless Chromium over the DevTools protocol (Node: its built-in
// WebSocket and fetch, no npm packages). See check/smoke.sh.
//
//   node check/smoke.mjs <page URL> <DevTools port> [screenshot dir]
//
// Each part runs in a browser context of its own (its own storage). Prints only steps,
// results and the page's console lines (which name kinds only).

import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const [pageUrl, debugPort, shots] = process.argv.slice(2);
const fixturesDir = process.env.SMOKE_FIXTURES || "";
const downloadsDir = process.env.SMOKE_DOWNLOADS || "";
const downloadDemoUrl = process.env.SMOKE_DOWNLOAD_URL || "";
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
    const page = new Page(name, sessionId, browserContextId);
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
  constructor(name, sessionId, browserContextId) {
    this.name = name;
    this.sessionId = sessionId;
    this.browserContextId = browserContextId;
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

// --- 5. Files in the shell (step 16): picker, drop, paste, too-large, download -------

if (fixturesDir) {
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

  // 5a. Clicking the paperclip opens the hidden file picker inside the gesture;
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
  await page.screenshot("9-files-attached.png");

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

  // 5b. Cancelling the picker leaves the app and existing chips untouched, and the picker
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

  // 5c. Avatar picker: opens with accept="image/*" and multiple=false inside the gesture.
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

  // 5d. Drop of a file (dragover + drop): non-file dragover ignored, file dragover
  // prevented with dropEffect="copy", drop attaches chip in composer.
  const dropResult = await page.eval(`(() => {
    const term = document.getElementById('term');
    const textDt = new DataTransfer();
    textDt.setData('text/plain', 'not a file');
    const textOver = new DragEvent('dragover', { bubbles: true, cancelable: true, dataTransfer: textDt });
    term.dispatchEvent(textOver);

    const fileDt = new DataTransfer();
    fileDt.items.add(new File(['dropped content\\n'], 'dropped.txt', { type: 'text/plain' }));
    const dropEffects = [];
    const desc = Object.getOwnPropertyDescriptor(DataTransfer.prototype, 'dropEffect');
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
      textOverPrevented: textOver.defaultPrevented,
      fileOverPrevented: fileOver.defaultPrevented,
      dropEffects,
      dropPrevented: dropEv.defaultPrevented,
    };
  })()`);
  const droppedShown = await page.waitFor(
    (t) => t.includes("dropped.txt") && t.includes("✕"),
    "dropped.txt chip",
  );
  ok("drag and drop: file dragover/drop prevented and attached; text drag left alone",
    droppedShown && !dropResult.textOverPrevented && dropResult.fileOverPrevented &&
      dropResult.dropEffects.includes("copy") && dropResult.dropPrevented,
    JSON.stringify(dropResult));

  // 5e. Paste of a file: text-only paste is NOT prevented (left for step 13); an unnamed
  // pasted PNG image IS prevented and attached under fallback name "image.png".
  const pasteResult = await page.eval(`(() => {
    const textDt = new DataTransfer();
    textDt.setData('text/plain', 'plain pasted text');
    const textPaste = new ClipboardEvent('paste', { bubbles: true, cancelable: true, clipboardData: textDt });
    document.dispatchEvent(textPaste);

    const fileDt = new DataTransfer();
    const png = Uint8Array.from(atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII='), c => c.charCodeAt(0));
    fileDt.items.add(new File([png], '', { type: 'image/png' }));
    const filePaste = new ClipboardEvent('paste', { bubbles: true, cancelable: true, clipboardData: fileDt });
    document.dispatchEvent(filePaste);
    return {
      textPastePrevented: textPaste.defaultPrevented,
      filePastePrevented: filePaste.defaultPrevented,
    };
  })()`);
  const pastedShown = await page.waitFor(
    (t) => t.includes("image.png") && t.includes("✕"),
    "pasted image.png chip",
  );
  ok("paste: unnamed pasted picture attaches as image.png; text-only paste untouched",
    pastedShown && !pasteResult.textPastePrevented && pasteResult.filePastePrevented,
    JSON.stringify(pasteResult));

  // 5f. Too-large file (>100 MB): named in UI as too large, NEVER read (0 arrayBuffer calls).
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
  await page.screenshot("10-too-large.png");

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

// 5g. Download caught via CDP Browser.setDownloadBehavior: filename, exact binary bytes,
// and delayed URL.revokeObjectURL after the download starts.
if (downloadsDir) {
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

// --- The console -----------------------------------------------------------------

const bad = consoleLines.filter((line) => /exception|csp-violation|panic|\[error\]|browser error/i.test(line));
ok("no exception, CSP violation, panic or error on the console", bad.length === 0);
console.log("console:");
for (const line of consoleLines) console.log(`  ${line}`);

ws.close();
const failed = results.filter((r) => !r.pass).length;
console.log(`${results.length - failed} passed, ${failed} failed`);
process.exit(failed ? 1 : 0);
