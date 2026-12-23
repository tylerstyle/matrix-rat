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

import { execFileSync } from "node:child_process";
import { createCipheriv, createHash, createHmac, randomBytes } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { deflateSync } from "node:zlib";

const [pageUrl, debugPort, shotsArg, sessionUrl] = process.argv.slice(2);
const shots = shotsArg || "";
const fixturesDir = process.env.SMOKE_FIXTURES || "";
const downloadsDir = process.env.SMOKE_DOWNLOADS || "";
const DEBUG = `http://127.0.0.1:${debugPort}`;
const results = [];
const consoleLines = [];
// Every response a page got: its session, its path and whether the service worker gave it.
const responses = [];
// Set while the network is cut on purpose: what fails then is marked as expected.
let cut = false;
// Set while the worker check poisons one HTTP cache entry on purpose to verify
// sw.js's one-shot cache:"reload" retry on an SRI mismatch.
let expectSriRetry = false;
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
// Redacts Matrix identifiers (user, room, alias, event, session, device, media IDs) from
// browser network-error paths before they are logged or stored.
function sanitizeNetworkPath(pathname) {
  const parts = pathname.split("/");
  let inMediaTail = false;
  return parts
    .map((seg, i) => {
      if (!seg) return seg;
      if (inMediaTail) return "…";
      const prev = i >= 1 ? parts[i - 1] : "";
      const prev2 = i >= 2 ? parts[i - 2] : "";
      const prev3 = i >= 3 ? parts[i - 3] : "";
      // Every segment after /media/<kind>/ or /media/<ver>/<kind>/ (server + media id + filename).
      if (
        (prev2 === "media" || prev3 === "media") &&
        /^(thumbnail|download|preview_url)$/.test(prev)
      ) {
        inMediaTail = true;
        return "…";
      }
      if (/^(user|rooms|profile|devices|join|event|context|relations|redact)$/.test(prev)) {
        return "…";
      }
      if (
        (prev2 === "directory" && prev === "room") ||
        prev2 === "state" ||
        (prev2 === "room_keys" && prev === "keys") ||
        (prev3 === "room_keys" && prev2 === "keys") ||
        prev2 === "receipt" ||
        prev2 === "send"
      ) {
        return "…";
      }
      // Every segment containing Matrix sigils (@ ! # $ :) or their percent-encoded forms.
      if (/[@!#$:]|%(?:40|21|23|24|3a)/i.test(seg)) {
        return "…";
      }
      return seg;
    })
    .join("/");
}
// The medium (`server/id`, as the path has them) a download or thumbnail request was
// for: kept only to ask the server at the end whether it has it (a failed request of a
// medium that is not there is expected), never printed.
function mediaOf(pathname) {
  const m = /^\/_matrix\/(?:client\/v1\/media|media\/v3)\/(?:download|thumbnail)\/([^/]+)\/([^/]+)/.exec(pathname);
  return m ? `${m[1]}/${m[2]}` : null;
}
// The origin the live session's homeserver is reached at (the page's own, which passes
// it on): only its media are asked about at the end.
const sessionOrigin = sessionUrl ? new URL(sessionUrl).origin : null;
// Self-test for `sanitizeNetworkPath`: representative Matrix paths must never print IDs.
{
  const cases = [
    ["/_matrix/client/v3/join/!secretRoom:localhost", ["secretRoom", "localhost"]],
    ["/_matrix/client/v3/join/%23secretAlias%3Alocalhost", ["secretAlias", "localhost"]],
    ["/_matrix/client/v3/directory/room/%23pubAlias%3Alocalhost", ["pubAlias", "localhost"]],
    ["/_matrix/client/v3/room_keys/keys/!secretRoom:localhost/sessKey999", ["secretRoom", "sessKey999"]],
    ["/_matrix/client/v3/pushrules/global/room/!secretRoom:localhost", ["secretRoom", "localhost"]],
    ["/_matrix/client/v3/rooms/!r1:localhost/event/$evSecret1", ["r1", "evSecret1"]],
    ["/_matrix/client/v3/rooms/!r1:localhost/context/$evSecret2", ["r1", "evSecret2"]],
    ["/_matrix/client/v3/rooms/!r1:localhost/relations/$evSecret3", ["r1", "evSecret3"]],
    ["/_matrix/client/v3/rooms/!r1:localhost/receipt/m.read/$evSecret4", ["r1", "evSecret4"]],
    ["/_matrix/client/v3/rooms/!r1:localhost/redact/$evSecret5/txnSecret", ["r1", "evSecret5"]],
    ["/_matrix/client/v3/rooms/!r1:localhost/send/m.room.message/txnSecret6", ["r1", "txnSecret6"]],
    ["/_matrix/client/v3/rooms/!r1:localhost/state/m.room.member/%40alice%3Alocalhost", ["r1", "alice"]],
    ["/_matrix/client/v1/media/thumbnail/mediahost.test/secretMediaId42", ["mediahost.test", "secretMediaId42"]],
    ["/_matrix/media/v3/download/mediahost.test/secretMediaId99/secret.png", ["mediahost.test", "secretMediaId99", "secret.png"]],
  ];
  const leaked = [];
  for (const [input, forbidden] of cases) {
    const cleaned = sanitizeNetworkPath(input);
    for (const token of forbidden) {
      if (cleaned.includes(token)) leaked.push(`${input} -> ${cleaned} (leaked ${token})`);
    }
  }
  ok("network-log path sanitizer redacts Matrix user, room, alias, event, session and media IDs",
    leaked.length === 0,
    leaked.length ? leaked.join("; ") : `${cases.length} paths checked`);
}
function info(text) {
  console.log(`      ${text}`);
}
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
// A step that hangs (a frame that never loads) ends the check: no part may take more than
// 8 minutes. Per part, since the whole run outgrew one 8-minute limit in 1.6 (big sends).
let watchdog = null;
function watch(what) {
  clearTimeout(watchdog);
  watchdog = setTimeout(() => {
    console.log(`FAIL  ${what} took more than 8 minutes`);
    console.log("console:");
    for (const line of consoleLines) console.log(`  ${line}`);
    process.exit(1);
  }, 480000);
  watchdog.unref();
}
watch("the check's start");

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
      // Matrix API paths carry user, room, alias, event, session, device and media IDs: redact them.
      const shown = sanitizeNetworkPath(pathname);
      const media = sessionOrigin && pathname && new URL(url).origin === sessionOrigin ? mediaOf(pathname) : null;
      networkLines.push({ level: entry.level, text: entry.text, path: shown, offline: cut, media });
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
    const sriMark = expectSriRetry ? "[sri-retry] " : "";
    consoleLines.push(`${mark}${sriMark}[worker error] ${error.errorMessage} (line ${error.lineNumber})`);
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
    const info = data.params.targetInfo;
    send("Target.attachToTarget", { targetId: info.targetId, flatten: true })
      .then(({ sessionId }) => {
        workers.add(sessionId);
        workerTargets.set(info.targetId, { sessionId, url: info.url, browserContextId: info.browserContextId });
        return send("Runtime.enable", {}, sessionId);
      })
      .catch(() => {});
  } else if (data.method === "Target.targetDestroyed") {
    const entry = workerTargets.get(data.params.targetId);
    if (entry) {
      workers.delete(entry.sessionId);
      workerTargets.delete(data.params.targetId);
    }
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
const workerTargets = new Map();
async function evalInWorker(browserContextId, urlPrefix, expression) {
  const matches = (entry) =>
    (!entry.browserContextId || entry.browserContextId === browserContextId) &&
    entry.url.startsWith(urlPrefix);
  let target = [...workerTargets.values()].find(matches);
  if (!target) {
    const { targetInfos } = await send("Target.getTargets");
    const found = targetInfos.find((t) => t.type === "service_worker" && matches(t));
    if (!found) throw new Error("service worker target not found");
    const { sessionId } = await send("Target.attachToTarget", { targetId: found.targetId, flatten: true });
    workers.add(sessionId);
    target = { sessionId, url: found.url, browserContextId: found.browserContextId };
    workerTargets.set(found.targetId, target);
    await send("Runtime.enable", {}, sessionId);
  }
  const r = await send("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true }, target.sessionId);
  if (r.exceptionDetails) throw new Error("worker evaluate failed");
  return r.result.value;
}
// The service worker's versions as DevTools reports them (ServiceWorker.enable), for when
// a check of the worker fails.
const versionStates = new Map();
const workerLog = [];
// SMOKE_ONLY=<part>: only that part (plain, leftovers, demo, touch, keybar, viewport,
// field, kb, doctor, framed, scheme, session, leftovers-live, avatars, decode, playback,
// video-poster, send-memory, big-upload, video, voice, links, files, push, worker,
// olm-unwedge, crash-note; opt-in crash-note-panic with --features test-crash-hook).
const only = process.env.SMOKE_ONLY || null;
const part = (name) => {
  const on = !only || only === name;
  if (on) watch(`the part "${name}"`);
  return on;
};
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
  static async open(name, url, width = 1280, height = 800, scheme = "dark", context = null, newWindow = true) {
    // Pass context = "default" to use the temporary profile's disk-backed HTTP cache
    // (Chromium's incognito createBrowserContext uses an in-memory cache whose max
    // single-entry size rejects the uncompressed ~19 MiB wasm during local smoke runs).
    const useDefaultContext = context === "default";
    const browserContextId = useDefaultContext
      ? null
      : (context ?? (await send("Target.createBrowserContext")).browserContextId);
    // A window of its own by default: a tab behind another one is hidden, and a hidden page
    // draws no frames (and gives no screenshot). Pass newWindow=false when testing real
    // single-window tab focus ordering.
    const createParams = { url: "about:blank", newWindow };
    if (browserContextId) createParams.browserContextId = browserContextId;
    const { targetId } = await send("Target.createTarget", createParams);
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
      const barEl = document.getElementById('bar');
      const bar = barEl.getBoundingClientRect();
      const body = document.body.getBoundingClientRect();
      const fld = document.getElementById('field');
      const fldVisible = !!fld && !fld.hidden;
      const fldOverlay = fldVisible && fld.classList.contains('mr-field-overlay');
      const fldRect = fldVisible ? fld.getBoundingClientRect() : null;
      const row = g?.firstElementChild; const cell = row?.firstElementChild?.getBoundingClientRect();
      const last = g?.lastElementChild?.getBoundingClientRect();
      return { rows: g ? g.children.length : 0, columns: row ? row.children.length : 0,
        cellW: cell?.width ?? 0, cellH: cell?.height ?? 0, lastBottom: last?.bottom ?? 0,
        rowRight: row ? row.lastElementChild.getBoundingClientRect().right : 0,
        term: { top: t.top, bottom: t.bottom, left: t.left, right: t.right },
        barBottom: bar.bottom, barHeight: bar.height, barHidden: barEl.hidden === true,
        bodyTop: body.top, bodyBottom: body.bottom,
        hasHtmlKeybar: document.getElementById('keybar') !== null,
        field: fldRect ? { top: fldRect.top, bottom: fldRect.bottom, left: fldRect.left,
          width: fldRect.width, height: fldRect.height, overlay: fldOverlay } : null }; })()`);
  }
  fieldState() {
    return this.eval(`(() => {
      const f = document.getElementById('field');
      const ta = document.getElementById('field-text');
      const line = document.getElementById('field-line');
      const sec = document.getElementById('field-secret');
      const send = document.getElementById('field-send');
      const fs = f ? getComputedStyle(f) : null;
      const fr = f && !f.hidden ? f.getBoundingClientRect() : null;
      return {
        visible: !!f && !f.hidden,
        overlay: !!f && f.classList.contains('mr-field-overlay'),
        overlayFocused: !!f && f.classList.contains('mr-field-focused'),
        opacity: fs?.opacity ?? "",
        pointerEvents: fs?.pointerEvents ?? "",
        height: fr ? fr.height : 0,
        rect: fr ? { left: fr.left, top: fr.top, right: fr.right, bottom: fr.bottom, width: fr.width, height: fr.height } : null,
        activeId: document.activeElement?.id ?? "",
        mountedCount: f ? f.querySelectorAll('textarea, input').length : 0,
        passwordCount: document.querySelectorAll('input[type="password"]').length,
        ta: ta ? {
          hidden: ta.hidden,
          disabled: ta.disabled,
          value: ta.value,
          placeholder: ta.getAttribute('placeholder'),
          inputMode: ta.getAttribute('inputmode'),
          enterHint: ta.getAttribute('enterkeyhint'),
          fontSize: getComputedStyle(ta).fontSize,
        } : null,
        line: line ? {
          hidden: line.hidden,
          disabled: line.disabled,
          type: line.type,
          inputMode: line.getAttribute('inputmode'),
          autocomplete: line.getAttribute('autocomplete'),
          autocorrect: line.getAttribute('autocorrect'),
          autocapitalize: line.getAttribute('autocapitalize'),
          spellcheck: line.getAttribute('spellcheck'),
          enterHint: line.getAttribute('enterkeyhint'),
          value: line.value,
          placeholder: line.getAttribute('placeholder'),
          fontSize: getComputedStyle(line).fontSize,
        } : null,
        sec: sec ? {
          hidden: sec.hidden,
          disabled: sec.disabled,
          type: sec.type,
          inputMode: sec.getAttribute('inputmode'),
          autocomplete: sec.getAttribute('autocomplete'),
          autocorrect: sec.getAttribute('autocorrect'),
          autocapitalize: sec.getAttribute('autocapitalize'),
          spellcheck: sec.getAttribute('spellcheck'),
          enterHint: sec.getAttribute('enterkeyhint'),
          data1pIgnore: sec.hasAttribute('data-1p-ignore'),
          dataLpIgnore: sec.getAttribute('data-lpignore'),
          dataBwIgnore: sec.getAttribute('data-bwignore'),
          valueLen: sec.value.length,
          fontSize: getComputedStyle(sec).fontSize,
        } : null,
        send: send ? {
          text: send.textContent,
          disabled: send.disabled,
          visible: getComputedStyle(send).display !== 'none',
        } : null,
      };
    })()`);
  }
  sendBlockState() {
    return this.eval(`(() => {
      const g = ${GRID};
      if (!g) return { visible: false };
      const rows = [...g.children];
      let glyphRow = -1, glyphCol = -1;
      for (let r = rows.length - 1; r >= 0; r--) {
        const cells = [...rows[r].children];
        for (let c = cells.length - 1; c >= 0; c--) {
          if (cells[c].textContent === '➤') {
            glyphRow = r;
            glyphCol = c;
            break;
          }
        }
        if (glyphRow >= 0) break;
      }
      if (glyphRow < 0) return { visible: false };
      const glyphCell = rows[glyphRow].children[glyphCol];
      const st = getComputedStyle(glyphCell);
      const bg = st.backgroundColor;
      const fg = st.color;
      const cells = [...rows[glyphRow].children];
      let leftCol = glyphCol, rightCol = glyphCol;
      while (leftCol > 0 && getComputedStyle(cells[leftCol - 1]).backgroundColor === bg) leftCol--;
      while (rightCol + 1 < cells.length && getComputedStyle(cells[rightCol + 1]).backgroundColor === bg) rightCol++;
      let topRow = glyphRow, botRow = glyphRow;
      while (topRow > 0 && getComputedStyle(rows[topRow - 1].children[glyphCol]).backgroundColor === bg) topRow--;
      while (botRow + 1 < rows.length && getComputedStyle(rows[botRow + 1].children[glyphCol]).backgroundColor === bg) botRow++;
      const tl = rows[topRow].children[leftCol].getBoundingClientRect();
      const br = rows[botRow].children[rightCol].getBoundingClientRect();
      const fw = parseInt(st.fontWeight, 10) || 400;
      const opacity = parseFloat(st.opacity);
      return {
        visible: true,
        row: glyphRow,
        col: glyphCol,
        topRow,
        botRow,
        leftCol,
        rightCol,
        widthCells: rightCol - leftCol + 1,
        heightRows: botRow - topRow + 1,
        left: tl.left,
        top: tl.top,
        right: br.right,
        bottom: br.bottom,
        widthPx: br.right - tl.left,
        heightPx: br.bottom - tl.top,
        center: [(tl.left + br.right) / 2, (tl.top + br.bottom) / 2],
        bg,
        fg,
        enabled: fw >= 600,
        dimmed: opacity < 0.75,
      };
    })()`);
  }
  async pressSendBlock(touchId = null) {
    const sb = await this.sendBlockState();
    if (!sb.visible || !sb.center) throw new Error("phone Send block not visible");
    if (touchId !== null) {
      await this.tap(sb.center[0], sb.center[1], touchId);
    } else {
      await this.click(sb.center[0], sb.center[1]);
    }
  }
  async pressSend(touchId = null) {
    const pt = await this.eval(`(() => {
      const b = document.getElementById('field-send');
      if (!b || b.hidden || getComputedStyle(b).display === 'none') return null;
      const r = b.getBoundingClientRect();
      return r.width > 0 && r.height > 0 ? [r.left + r.width / 2, r.top + r.height / 2] : null;
    })()`);
    if (pt) {
      if (touchId !== null) {
        await this.tap(pt[0], pt[1], touchId);
      } else {
        await this.click(pt[0], pt[1]);
      }
      return;
    }
    const sb = await this.sendBlockState();
    if (sb.visible && sb.center) {
      await this.pressSendBlock(touchId);
      return;
    }
    await this.key("Enter", "Enter", 13);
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
      const g = ${GRID};
      const hasHtml = document.getElementById('keybar') !== null;
      const empty = (rowsLen = 0) => ({ hasHtml, visible: false, row: -1, topRow: -1, botRow: -1, heightRows: 0, heightPx: 0, rows: rowsLen, composerRow: -1, aboveComposer: false, aboveStatus: false, topMarginRow: -1, botMarginRow: -1, topMarginBlank: false, botMarginBlank: false, topMarginPt: null, botMarginPt: null, keys: {}, cols: {}, esc: null, ctrl: null, alt: null, paste: null, submit: null, palEscGap: -1, pasteGap: -1, arrowWidths: [], arrowGaps: [], enterWidth: 0, ctrlLabel: '', paletteWidth: 0, paletteLabel: '', line: '' });
      if (!g) return empty(0);
      const rows = [...g.children];
      const rowText = (r) => [...rows[r].children].map(s => s.textContent || ' ').join('');
      let found = -1;
      let line = '';
      for (let r = rows.length - 1; r >= 0; r--) {
        const t = rowText(r);
        if (t.includes('Esc') && t.includes('←') && t.includes('→') && (t.includes('☰') || t.includes('≡'))) {
          found = r;
          line = t;
          break;
        }
      }
      if (found < 0) {
        return empty(rows.length);
      }
      const cells = [...rows[found].children];
      const centerOf = (start, len) => {
        const a = cells[start].getBoundingClientRect();
        const b = cells[Math.min(start + len - 1, cells.length - 1)].getBoundingClientRect();
        return [(a.left + b.right) / 2, (a.top + a.bottom) / 2];
      };
      const styleAt = (c) => {
        const st = getComputedStyle(cells[c]);
        return {
          bg: st.backgroundColor,
          fg: st.color,
          dec: st.textDecorationLine,
          opacity: parseFloat(st.opacity),
        };
      };
      const keys = {};
      const cols = {};
      const escIdx = line.indexOf('Esc');
      const head = escIdx >= 0 ? line.slice(0, escIdx) : line;
      const palTok = head.includes('☰') ? ['☰', 2] : ['≡', 1];
      const palGlyphIdx = head.indexOf(palTok[0]);
      // Ctrl is "Ctl" on narrow bars; ↵ (Enter) sits between Alt and ←.
      const tokens = [
        ['esc', ['Esc']], ['tab', ['Tab']], ['ctrl', ['Ctrl', 'Ctl']], ['alt', ['Alt']],
        ['enter', ['↵']], ['left', ['←']], ['up', ['↑']], ['down', ['↓']], ['right', ['→']],
      ];
      let pos = Math.max(0, escIdx);
      let ctrlLabel = '';
      for (const [id, alts] of tokens) {
        for (const tok of alts) {
          const idx = line.indexOf(tok, pos);
          if (idx >= 0) {
            cols[id] = idx;
            keys[id] = centerOf(idx, tok.length);
            pos = idx + tok.length;
            if (id === 'ctrl') ctrlLabel = tok;
            break;
          }
        }
      }
      const escStyle = cols.esc !== undefined ? styleAt(cols.esc) : null;
      // Measure contiguous chip span around a key glyph using its tile background.
      const tileSpan = (symCol) => {
        if (symCol === undefined || symCol < 0 || !escStyle) return null;
        const bg = styleAt(symCol).bg;
        let l = symCol, r = symCol;
        while (l > 0 && styleAt(l - 1).bg === bg) l--;
        while (r + 1 < cells.length && styleAt(r + 1).bg === bg) r++;
        return { start: l, end: r + 1, width: r - l + 1 };
      };
      const palChip = tileSpan(palGlyphIdx);
      if (palGlyphIdx >= 0) {
        cols.palette = palChip ? palChip.start : palGlyphIdx;
        keys.palette = palChip ? centerOf(palChip.start, palChip.width) : centerOf(palGlyphIdx, palTok[1]);
      }
      const palEscGap = palChip && cols.esc !== undefined ? cols.esc - palChip.end : -1;
      const arrowChips = ['left', 'up', 'down', 'right'].map((k) => tileSpan(cols[k]));
      const arrowGaps = [];
      for (let i = 0; i + 1 < arrowChips.length; i++) {
        if (arrowChips[i] && arrowChips[i + 1]) {
          arrowGaps.push(arrowChips[i + 1].start - arrowChips[i].end);
        }
      }
      const rightChip = arrowChips[3];
      const tailStart = rightChip ? rightChip.end : pos;
      let paste = null;
      let pasteGap = -1;
      const tail = line.slice(tailStart);
      const pasteMatch = tail.match(/(?:^|\\s)(Paste|Pst)(?=\\s|$)/);
      if (pasteMatch) {
        const tok = pasteMatch[1];
        const pasteCol = tailStart + pasteMatch.index + pasteMatch[0].indexOf(tok);
        cols.paste = pasteCol;
        keys.paste = centerOf(pasteCol, tok.length);
        const pStyle = styleAt(pasteCol);
        const dimmed = pStyle.opacity < 0.75 || (escStyle !== null && pStyle.fg !== escStyle.fg);
        paste = { label: tok, width: tok.length, enabled: !dimmed, dimmed, ...pStyle };
        pasteGap = rightChip ? pasteCol - rightChip.end : -1;
      }
      const classify = (c) => {
        if (c === undefined || !escStyle) return null;
        const st = styleAt(c);
        if (st.dec.includes('underline')) return { state: 'locked', ...st };
        if (st.bg !== escStyle.bg || st.fg !== escStyle.fg) return { state: 'latched', ...st };
        return { state: 'off', ...st };
      };
      let topRow = found, botRow = found;
      if (escStyle && cols.esc !== undefined) {
        while (topRow > 0 && getComputedStyle(rows[topRow - 1].children[cols.esc]).backgroundColor === escStyle.bg) topRow--;
        while (botRow + 1 < rows.length && getComputedStyle(rows[botRow + 1].children[cols.esc]).backgroundColor === escStyle.bg) botRow++;
      }
      const tl = rows[topRow].children[cols.esc ?? 0].getBoundingClientRect();
      const br = rows[botRow].children[cols.esc ?? 0].getBoundingClientRect();
      const heightRows = botRow - topRow + 1;
      const heightPx = br.bottom - tl.top;
      const topMarginRow = topRow > 0 ? topRow - 1 : -1;
      const botMarginRow = botRow + 1 < rows.length ? botRow + 1 : -1;
      const paneStart = cols.palette ?? 0;
      const paneText = (r) => rowText(r).slice(paneStart);
      const topMarginBlank = topMarginRow >= 0 && paneText(topMarginRow).trim() === '';
      const botMarginBlank = botMarginRow >= 0 && paneText(botMarginRow).trim() === '';
      const isComposerHeader = (t) => t.includes('3 Message') || t.includes('3 Thread reply');
      let composerRow = -1;
      if (botRow + 1 < rows.length && isComposerHeader(paneText(botRow + 1))) {
        composerRow = botRow + 1;
      } else if (botRow + 2 < rows.length && botMarginBlank && isComposerHeader(paneText(botRow + 2))) {
        composerRow = botRow + 2;
      }
      const marginPt = (r) => {
        if (r < 0) return null;
        const mid = paneStart + Math.floor((rows[r].children.length - paneStart) / 2);
        const c = rows[r].children[mid].getBoundingClientRect();
        return [(c.left + c.right) / 2, (c.top + c.bottom) / 2];
      };
      return {
        hasHtml,
        visible: true,
        row: found,
        topRow,
        botRow,
        heightRows,
        heightPx,
        rows: rows.length,
        composerRow,
        aboveComposer: composerRow >= 0,
        aboveStatus: botRow === rows.length - 2,
        topMarginRow,
        botMarginRow,
        topMarginBlank,
        botMarginBlank,
        topMarginPt: marginPt(topMarginRow),
        botMarginPt: marginPt(botMarginRow),
        keys,
        cols,
        esc: escStyle,
        ctrl: classify(cols.ctrl),
        alt: classify(cols.alt),
        paste,
        palEscGap,
        pasteGap,
        arrowWidths: arrowChips.map((c) => c?.width ?? 0),
        arrowGaps,
        enterWidth: tileSpan(cols.enter)?.width ?? 0,
        ctrlLabel,
        paletteWidth: palChip?.width ?? 0,
        paletteLabel: palTok[0],
        submit: null,
        line: line.trimEnd(),
      };
    })()`);
  }
  async pressBar(dataKey, touchId = null) {
    const kb = await this.keybarState();
    const pt = kb.keys?.[dataKey];
    if (!pt) throw new Error(`grid keybar key ${dataKey} not visible (line=${JSON.stringify(kb.line)})`);
    if (touchId !== null) {
      await this.tap(pt[0], pt[1], touchId);
    } else {
      await this.click(pt[0], pt[1]);
    }
  }
  async holdBar(dataKey, holdMs = 550, touchId = null) {
    const kb = await this.keybarState();
    const pt = kb.keys?.[dataKey];
    if (!pt) throw new Error(`grid keybar key ${dataKey} not visible (line=${JSON.stringify(kb.line)})`);
    if (touchId !== null) {
      await this.longPress(pt[0], pt[1], holdMs, touchId);
    } else {
      await this.cmd("Input.dispatchMouseEvent", { type: "mouseMoved", x: pt[0], y: pt[1] });
      await this.mouse("mousePressed", pt[0], pt[1]);
      await sleep(holdMs);
      await this.mouse("mouseReleased", pt[0], pt[1]);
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
  findInRow(needle, rowIndex = -1, from = 0, to = 100000) {
    return this.eval(`(() => { const g = ${GRID}; if (!g || !g.children.length) return null;
      const idx = ${rowIndex} < 0 ? g.children.length + ${rowIndex} : ${rowIndex};
      const row = g.children[idx]; if (!row) return null;
      const cells = [...row.children];
      const line = cells.map(s => s.textContent || ' ').join('');
      const i = line.indexOf(${JSON.stringify(needle)}, ${from});
      if (i >= 0 && i < ${to}) { const r = cells[i].getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; }
      return null; })()`);
  }
  // Presses the first `needle` in row `rowIndex`: a click, or a tap with `touchId`.
  //
  // The app takes a press where its last drawn frame had things, and a status line can
  // be drawn anew between reading it here and the press: a notice that comes in moves
  // what follows it, a toast takes the place of it. The press then lands on something
  // else, and the check fails for a reason that is not the app's. So the row is read
  // again in the page as the press comes in, before the app sees it: when the needle is
  // no longer where it was, the press is held back from the app (`landed` false) and
  // nothing was done, for the caller to read the row and press again. A tap is acted on
  // as it ends, with the cell where it began, so for a tap it is read then too; a tap
  // held back as it ends is dropped by the app (it loses its pointer capture). `pt` is
  // null when the needle is not in the row.
  async pressInRow(needle, rowIndex = -1, touchId = null) {
    const found = await this.eval(`(() => {
      const rowText = () => { const g = ${GRID}; if (!g || !g.children.length) return null;
        const row = g.children[${rowIndex} < 0 ? g.children.length + ${rowIndex} : ${rowIndex}];
        return row ? [...row.children].map(s => s.textContent || ' ').join('') : null; };
      const needle = ${JSON.stringify(needle)};
      const seen = rowText(); const i = seen === null ? -1 : seen.indexOf(needle);
      if (i < 0) return null;
      const g = ${GRID}; const row = g.children[${rowIndex} < 0 ? g.children.length + ${rowIndex} : ${rowIndex}];
      const r = row.children[i].getBoundingClientRect();
      const press = { seen, at: [], held: false };
      window.__mrPress = press;
      const phases = ${touchId === null} ? ['pointerdown'] : ['pointerdown', 'pointerup'];
      for (const type of phases) {
        document.addEventListener(type, (event) => {
          const now = rowText();
          press.at.push(now);
          if (press.held || now === null || !now.startsWith(needle, i)) {
            press.held = true;
            event.stopImmediatePropagation();
            event.preventDefault();
          }
        }, { capture: true, once: true });
      }
      return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
    if (!found) return { pt: null, landed: false, seen: null, at: [] };
    if (touchId === null) await this.click(found[0], found[1]);
    else await this.tap(found[0], found[1], touchId);
    const { seen, at, held } = await this.eval("window.__mrPress");
    const landed = !held && at.length === (touchId === null ? 1 : 2);
    return { pt: found, landed, seen, at };
  }
  // Presses `needle` in row `rowIndex` as `pressInRow` does, again while a press was held
  // back because the row changed under it (at most `tries` presses). The last press.
  async pressInRowSteady(needle, rowIndex = -1, touchId = null, tries = 3) {
    let press = await this.pressInRow(needle, rowIndex, touchId);
    for (let n = 1; n < tries && press.pt && !press.landed; n++) {
      info(`[${this.name}] the row changed under the press on ${JSON.stringify(needle)} ` +
        `(${JSON.stringify(press.seen?.trim())} -> ${JSON.stringify(press.at.map((row) => row?.trim()))}); pressing again`);
      press = await this.pressInRow(needle, rowIndex, touchId);
    }
    return press;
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
  async swipeX(startX, endX, y, steps = 10, id = 4) {
    await this.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x: startX, y, id }] });
    for (let i = 1; i <= steps; i++) {
      const x = startX + ((endX - startX) * i) / steps;
      await sleep(15);
      await this.cmd("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: [{ x, y, id }] });
    }
    await sleep(15);
    await this.cmd("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  }
  async pinch(cx, cy, startHalfSpan, endHalfSpan, steps = 8) {
    const p1 = { x: cx - startHalfSpan, y: cy, id: 10 };
    const p2 = { x: cx + startHalfSpan, y: cy, id: 11 };
    await this.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [p1] });
    await sleep(10);
    await this.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [p1, p2] });
    for (let i = 1; i <= steps; i++) {
      const half = startHalfSpan + ((endHalfSpan - startHalfSpan) * i) / steps;
      await sleep(16);
      await this.cmd("Input.dispatchTouchEvent", {
        type: "touchMove",
        touchPoints: [
          { x: cx - half, y: cy, id: 10 },
          { x: cx + half, y: cy, id: 11 },
        ],
      });
    }
    await sleep(16);
    await this.cmd("Input.dispatchTouchEvent", {
      type: "touchEnd",
      touchPoints: [{ x: cx - endHalfSpan, y: cy, id: 10 }],
    });
    await sleep(16);
    await this.cmd("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  }
  title() {
    return this.eval("document.title");
  }
  overlay() {
    return this.eval(`(() => { const o = document.getElementById('overlay');
      const a = document.getElementById('overlay-link');
      const b = document.getElementById('overlay-button');
      const s = document.getElementById('overlay-secondary');
      return { shown: !o.hidden, text: document.getElementById('overlay-text').textContent,
        link: a.hidden ? null : a.getAttribute('href'), linkText: a.textContent,
        button: b.hidden ? null : b.textContent,
        secondary: s && !s.hidden ? s.textContent : null, grid: !!${GRID} }; })()`);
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
  async clickOverlaySecondary() {
    const at = await this.eval(`(() => { const r = document.getElementById('overlay-secondary').getBoundingClientRect();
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

// The grid fills #term: it starts at body's top (#bar is hidden), and less than a cell
// is left over at the right and the bottom.
function fits(g) {
  return g.rows > 0 && g.columns > 0 && g.barHidden === true &&
    Math.abs(g.barHeight) < 0.5 && Math.abs(g.term.top - g.bodyTop) < 0.5 &&
    g.lastBottom <= g.term.bottom + 0.5 && g.term.bottom - g.lastBottom < g.cellH &&
    g.rowRight <= g.term.right + 0.5 && g.term.right - g.rowRight < g.cellW;
}
const sizeNote = (g) => `${g.columns}x${g.rows} cells of ${g.cellW.toFixed(2)}x${g.cellH.toFixed(2)} px`;
const demoUrl = new URL("?demo", pageUrl).href;
// What a start of the app may put over everything by itself, depending on what the test
// account's server holds (which an earlier run may have changed, and which
// scripts/dev-homeserver-clean.sh takes away again):
// - "Set up recovery" (1.6, "Set up" focused): a fresh login to an account with neither
//   recovery nor a key backup, once the account's state is known shortly after the first
//   sync. "Not now" (Esc) puts it away for that login: its stores remember it.
// - "Unlock encrypted history": an account with recovery whose key this device does not
//   have, at every start of the app. "Later" (Esc) puts it away for that start.
// An Enter would answer either and typed text would go into the second one's field, so
// keys meant for anything else wait until it is put away. A check never takes one up.
const OFFERS = ["Set up recovery", "Unlock encrypted history"];
// Waits up to `wait` ms for either offer and puts it away. What came (or null), and
// whether the screen is free of it.
async function putAwayOffers(page, wait = 20000) {
  const offered = (t) => OFFERS.find((offer) => t.includes(offer)) ?? null;
  const end = Date.now() + wait;
  let text = await page.text().catch(() => "");
  while (!offered(text) && Date.now() < end) {
    await sleep(200);
    text = await page.text().catch(() => "");
  }
  const offer = offered(text);
  if (!offer) return { offer: null, free: true };
  info(`[${page.name}] put away "${offer}"`);
  let free = false;
  for (let i = 0; i < 3 && !free; i++) {
    await page.key("Escape", "Escape", 27);
    free = await page.waitGone(offer, 5000);
  }
  return { offer, free };
}
// What each test account's starts offered, as last seen: "" for nothing.
const offersSeen = new Map();
// After a fresh login of `account`: waits for its offer, unless the account was seen to
// offer nothing at an earlier login of this run. Whether the screen is free.
async function afterLogin(page, account, wait = 20000) {
  const { offer, free } = await putAwayOffers(page, offersSeen.get(account) === "" ? 0 : wait);
  offersSeen.set(account, offer ?? "");
  return free;
}
// After another start of the app with the stores of a login (a reload, "Use here", a
// login again after a soft logout): waits only when the account was seen to ask for its
// recovery key at every start; otherwise puts away what is there now. Whether the screen
// is free.
async function afterStart(page, account, wait = 20000) {
  const everyStart = offersSeen.get(account) === OFFERS[1];
  return (await putAwayOffers(page, everyStart ? wait : 0)).free;
}

function isSyncedScreen(t, requireRooms = true) {
  const bottom = t.split("\n").slice(-2).join("\n");
  return t.includes("Rooms")
    && (!requireRooms || !t.includes("no rooms yet"))
    && !t.includes("Log in to Matrix")
    && !t.includes("Re-authenticate")
    && !/connecting…|offline|stopped|sync error/.test(bottom);
}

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
  ok("the browser login screen shows Paste text", text.includes("Paste text") && (await page.find("Paste text")) !== null);
  ok("without ?demo: no overlay", !(await page.overlay()).shown);
  const plainG = await page.geometry();
  const bar = await page.bar();
  ok("while running, #bar is hidden and #term starts at top 0 (bar version kept for stopped mode)",
    plainG.barHidden && plainG.term.top === 0 && /^matrix-rat \d+\.\d+\.\d+$/.test(bar),
    `top=${plainG.term.top}, hidden=${plainG.barHidden}, bar=${bar}`);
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
  // Each case a login of its own, as real ones are: a login taken stays marked as such
  // (mr.oauth.under_way), and an answer with its state finishes nothing.
  const underWay = async (query, state) => {
    await page.eval(`(() => { sessionStorage.setItem('mr.oauth.pending', ${JSON.stringify(pending(state))});
      localStorage.setItem('mr.oauth.clients', ${JSON.stringify(cache)}); return true; })()`);
    await page.navigate(new URL(query, pageUrl).href);
  };

  // The answer of another login (its state): refused, without a request.
  await underWay("?code=c0de&state=0ther", "5tate1");
  ok("an answer whose state is not the login's is refused",
    await page.waitText("is not for the login"));
  // The answer names another account service (RFC 9207's iss): refused, without a request.
  await underWay(`?code=c0de&state=5tate2&iss=${encodeURIComponent("https://other.example/")}`, "5tate2");
  ok("an answer from another account service (iss) is refused",
    await page.waitText("not from the"));
  // The account service said no (error=access_denied, the right state).
  await underWay("?error=access_denied&state=5tate3", "5tate3");
  ok("error=access_denied is named", await page.waitText("not completed (access_denied)"));
  ok("the homeserver typed for it is on the login screen again",
    (await page.text()).includes("typed.example.net"));
  let after = await page.eval(KEPT);
  ok("the login under way is taken once; the client id stays", !after.pending && after.clients !== null);
  // No answer at all (Back, or a reload on the account service's page): the login did
  // not come back, and its client id goes.
  await underWay("", "5tate4");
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

  // A newer matrix-rat's page: its mark (mr.format) stops this build before it deletes,
  // opens or changes anything, names the version to use, and offers no login. The
  // store not in use would otherwise go at this start.
  const newerStore = "mr-0123456789abcdef01234567";
  const unusedStore = "mr-ffffffffffffffffffffffff";
  const newerMark = '{"format":99,"since":"9.1.0"}';
  const newerRecord = '{"version":7,"from":"the future"}';
  // What is there already (the kept mr-keep-test of the parts above) stays too.
  const dbsBefore = await page.eval(`(async () =>
    (await indexedDB.databases()).map((d) => d.name).filter((n) => n.startsWith('mr-')))()`);
  await page.eval(`(async () => {
    localStorage.setItem('mr.format', ${JSON.stringify(newerMark)});
    localStorage.setItem('mr.session', ${JSON.stringify(newerRecord)});
    localStorage.setItem('mr.passphrase', 'newer-passphrase');
    await ${openDb(newerStore)};
    await ${openDb(`${newerStore}::matrix-sdk-crypto`)};
    await ${openDb(unusedStore)};
    return true;
  })()`);
  await page.navigate(pageUrl);
  const newerShown = await page.waitText("9.1.0");
  const newerScreen = await page.text();
  const afterNewer = await page.eval(`(async () => {
    const dbs = (await indexedDB.databases()).map((d) => d.name);
    return {
      mark: localStorage.getItem('mr.format'),
      record: localStorage.getItem('mr.session'),
      passphrase: localStorage.getItem('mr.passphrase'),
      dbs: dbs.filter((n) => n.startsWith('mr-')).sort(),
    };
  })()`);
  const newerDbs = [...new Set([...dbsBefore, newerStore, `${newerStore}::matrix-sdk-crypto`, unusedStore])].sort();
  const newerChecks = {
    named: newerShown,
    tryAgain: newerScreen.includes("Try again"),
    noLogin: !newerScreen.includes("Log in with browser"),
    kept: afterNewer.mark === newerMark && afterNewer.record === newerRecord &&
      afterNewer.passphrase === "newer-passphrase",
    dbs: JSON.stringify(afterNewer.dbs) === JSON.stringify(newerDbs),
    said: consoleLines.some((l) => l.includes("matrix-rat: a newer matrix-rat's session and stores: kept, nothing opened")),
  };
  ok("a newer matrix-rat's page: stopped before anything is deleted or opened, the version named, no login offered",
    Object.values(newerChecks).every(Boolean),
    `${Object.entries(newerChecks).filter(([, v]) => !v).map(([k]) => k).join(" ") || "all met"}; dbs=${afterNewer.dbs.length} of ${newerDbs.length}`);

  // A browser that cannot list its databases (no indexedDB.databases()): the saved
  // session's crypto store is asked for by name, and stores that are gone are not made
  // anew (they would give an old device new keys).
  const goneStore = "mr-aaaaaaaaaaaaaaaaaaaaaaaa";
  const goneToken = "mrw-secret-unlisted-token";
  secret(goneToken, "unlisted.invalid", "UNLISTEDDEV");
  const goneRecord = JSON.stringify({
    version: 1, homeserver: "http://unlisted.invalid/", store: goneStore, login: { kind: "password" },
    user: "@a:unlisted.invalid", device: "UNLISTEDDEV", tokens: { access: goneToken },
  });
  const noList = await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
    source: "window.__mrDatabases = IDBFactory.prototype.databases; " +
      "Object.defineProperty(IDBFactory.prototype, 'databases', { value: undefined, configurable: true });",
  });
  await page.eval(`(() => {
    localStorage.clear();
    localStorage.setItem('mr.session', ${JSON.stringify(goneRecord)});
    localStorage.setItem('mr.passphrase', 'unlisted-passphrase');
    return true;
  })()`);
  const linesBefore = consoleLines.length;
  await page.navigate(pageUrl);
  const goneSaid = await page.waitFor(
    () => consoleLines.slice(linesBefore).some((l) => l.includes("matrix-rat: the saved session's stores are gone")),
    "the stores said to be gone");
  await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: noList.identifier });
  const afterGone = await page.eval(`(async () => {
    const dbs = (await window.__mrDatabases.call(indexedDB)).map((d) => d.name);
    return { made: dbs.filter((n) => n.startsWith(${JSON.stringify(goneStore)})),
      record: localStorage.getItem('mr.session') !== null,
      passphrase: localStorage.getItem('mr.passphrase') !== null };
  })()`);
  ok("no list of databases: stores that are gone are found so, not made anew, and the session is kept",
    goneSaid && afterGone.made.length === 0 && afterGone.record && afterGone.passphrase &&
    !consoleLines.slice(linesBefore).some((l) => l.includes("taken as there")),
    `made=${afterGone.made.length}`);

  // Stores of a newer version without the mark (as a build from before the mark leaves
  // them): the browser refuses to open them at this build's version (its VersionError,
  // as the SDK passes it on), and the page says a newer matrix-rat wrote them and keeps
  // them. The SDK has no type for that error, only its text: an SDK that words it
  // otherwise fails here instead of having the stores taken for unreadable ones.
  const versionStore = "mr-cccccccccccccccccccccccc";
  const versionToken = "mrw-secret-version-token";
  secret(versionToken, "version.invalid", "VERSIONDEV");
  const versionRecord = JSON.stringify({
    version: 1, homeserver: "http://version.invalid/", store: versionStore, login: { kind: "password" },
    user: "@a:version.invalid", device: "VERSIONDEV", tokens: { access: versionToken },
  });
  const versionDbs = [`${versionStore}::matrix-sdk-state`, `${versionStore}::matrix-sdk-crypto`];
  const openAt = (name, version) => `new Promise((resolve, reject) => {
    const req = indexedDB.open(${JSON.stringify(name)}, ${version});
    req.onsuccess = () => { req.result.close(); resolve(true); };
    req.onerror = () => reject(req.error);
  })`;
  await page.eval(`(async () => {
    localStorage.clear();
    localStorage.setItem('mr.session', ${JSON.stringify(versionRecord)});
    localStorage.setItem('mr.passphrase', 'version-passphrase');
    await ${openAt(versionDbs[0], 999)};
    await ${openAt(versionDbs[1], 1)};
    return true;
  })()`);
  const versionFrom = consoleLines.length;
  await page.navigate(pageUrl);
  const versionShown = await page.waitText("written by a newer matrix-rat", 30000);
  const versionScreen = await page.text();
  const afterVersion = await page.eval(`(async () => {
    const dbs = (await indexedDB.databases()).map((d) => d.name);
    return { kept: ${JSON.stringify(versionDbs)}.every((n) => dbs.includes(n)),
      record: localStorage.getItem('mr.session') === ${JSON.stringify(versionRecord)},
      passphrase: localStorage.getItem('mr.passphrase') === 'version-passphrase' };
  })()`);
  const versionChecks = {
    shown: versionShown,
    said: consoleLines.slice(versionFrom).some((l) => l.includes("matrix-rat: the local stores are of a newer version")),
    notUnreadable: !consoleLines.slice(versionFrom).some((l) => l.includes("matrix-rat: the local stores could not be opened")),
    tryAgain: versionScreen.includes("Try again"),
    noLogin: !versionScreen.includes("Log in with browser"),
    kept: afterVersion.kept && afterVersion.record && afterVersion.passphrase,
  };
  ok("stores of a newer version without the mark: the browser's refusal is told as a newer matrix-rat's, and they are kept",
    Object.values(versionChecks).every(Boolean),
    Object.entries(versionChecks).filter(([, v]) => !v).map(([k]) => k).join(" ") || "all met");
  // They are this check's own: gone again before the next start, from a page that holds
  // no stores (the demo), so that no later count of the stores meets them.
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  await page.eval(`(async () => {
    localStorage.clear();
    for (const name of ${JSON.stringify(versionDbs)}) {
      await new Promise((resolve) => {
        const req = indexedDB.deleteDatabase(name);
        req.onsuccess = req.onerror = req.onblocked = () => resolve(true);
      });
    }
    return true;
  })()`);

  // What a check below made goes again before the next one, from a page that holds no
  // stores (the demo): the storage, and the databases of the stores named.
  const dropStores = async (stores) => {
    await page.navigate(demoUrl);
    await page.waitText("Rooms");
    await page.eval(`(async () => {
      localStorage.clear();
      const list = window.__mrDatabases ?? IDBFactory.prototype.databases;
      const names = (await list.call(indexedDB)).map((d) => d.name)
        .filter((n) => ${JSON.stringify(stores)}.some((s) => n.startsWith(s)));
      for (const name of names) {
        await new Promise((resolve) => {
          const req = indexedDB.deleteDatabase(name);
          req.onsuccess = req.onerror = req.onblocked = () => resolve(true);
        });
      }
      return true;
    })()`);
  };
  const recordOf = (store, host, device, extra) => JSON.stringify({
    version: 1, homeserver: `http://${host}/`, store, login: { kind: "password" },
    user: `@a:${host}`, device, ...extra,
  });

  // Each store has its own way of saying it is of a newer version: the crypto store
  // checks its version itself (no VersionError then), the event cache's and the media
  // store's come as a transaction's error. One store newer at a time, the others as
  // this build leaves them (the state store not there yet): each is told as a newer
  // matrix-rat's, and kept.
  for (const [kind, store, newerDb] of [
    ["the crypto store", "mr-c1c1c1c1c1c1c1c1c1c1c1c1", "matrix-sdk-crypto"],
    ["the event cache", "mr-e1e1e1e1e1e1e1e1e1e1e1e1", "event_cache"],
    ["the media store", "mr-d1d1d1d1d1d1d1d1d1d1d1d1", "media"],
  ]) {
    const token = `mrw-secret-newer-${newerDb}-token`;
    secret(token);
    const record = recordOf(store, "newer.invalid", "NEWERDEV", { tokens: { access: token } });
    const bumped = `${store}::${newerDb}`;
    const crypto = `${store}::matrix-sdk-crypto`;
    await page.eval(`(async () => {
      localStorage.clear();
      localStorage.setItem('mr.session', ${JSON.stringify(record)});
      localStorage.setItem('mr.passphrase', 'newer-passphrase');
      if (${JSON.stringify(bumped)} !== ${JSON.stringify(crypto)}) await ${openAt(crypto, 1)};
      await ${openAt(bumped, 999)};
      return true;
    })()`);
    const from = consoleLines.length;
    await page.navigate(pageUrl);
    const shown = await page.waitText("written by a newer matrix-rat", 30000);
    const screen = await page.text();
    const after = await page.eval(`(async () => {
      const dbs = await indexedDB.databases();
      return { bumped: dbs.find((d) => d.name === ${JSON.stringify(bumped)})?.version ?? 0,
        record: localStorage.getItem('mr.session') === ${JSON.stringify(record)},
        passphrase: localStorage.getItem('mr.passphrase') === 'newer-passphrase' };
    })()`);
    const checks = {
      shown,
      said: consoleLines.slice(from).some((l) => l.includes("matrix-rat: the local stores are of a newer version")),
      notUnreadable: !consoleLines.slice(from).some((l) => l.includes("matrix-rat: the local stores could not be opened")),
      noLogin: !screen.includes("Log in with browser"),
      kept: after.bumped === 999 && after.record && after.passphrase,
    };
    ok(`${kind} alone of a newer version: told as a newer matrix-rat's, and kept`,
      Object.values(checks).every(Boolean),
      Object.entries(checks).filter(([, v]) => !v).map(([k]) => k).join(" ") || "all met");
    await dropStores([store]);
  }

  // No list of databases, and the question whether the crypto store is there outlasts
  // the start's wait: a page that still holds it open while it is being deleted holds
  // the question back. The start does not wait for ever, and the question that is
  // answered late makes no empty crypto store (new keys for an old device) and stops
  // nothing (its handlers are the page's, not the dropped future's).
  const lateStore = "mr-1a1a1a1a1a1a1a1a1a1a1a1a";
  const lateCrypto = `${lateStore}::matrix-sdk-crypto`;
  const lateToken = "mrw-secret-late-token";
  secret(lateToken);
  const lateRecord = recordOf(lateStore, "late.invalid", "LATEDEV", { tokens: { access: lateToken } });
  const unlisted = await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
    source: "window.__mrDatabases = IDBFactory.prototype.databases; " +
      "Object.defineProperty(IDBFactory.prototype, 'databases', { value: undefined, configurable: true });",
  });
  const holder = await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
    source: `window.__mrRelease = () => false;
      (() => {
        const req = indexedDB.open(${JSON.stringify(lateCrypto)}, 1);
        req.onsuccess = () => {
          const db = req.result;
          db.onversionchange = () => {};
          indexedDB.deleteDatabase(${JSON.stringify(lateCrypto)});
          window.__mrRelease = () => { db.close(); return true; };
        };
      })();`,
  });
  await page.eval(`(() => {
    localStorage.clear();
    localStorage.setItem('mr.session', ${JSON.stringify(lateRecord)});
    localStorage.setItem('mr.passphrase', 'late-passphrase');
    return true;
  })()`);
  const lateFrom = consoleLines.length;
  await page.navigate(pageUrl);
  const lateTold = await page.waitFor(
    () => consoleLines.slice(lateFrom).some((l) => l.includes("matrix-rat: the saved session's stores could not be checked: kept")),
    "the stores not checked in time", 30000);
  await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: holder.identifier });
  const released = await page.eval("window.__mrRelease()");
  // The deletion goes on, then the question held back behind it.
  await sleep(3000);
  const afterLate = await page.eval(`(async () => {
    const dbs = (await window.__mrDatabases.call(indexedDB)).map((d) => d.name);
    return { made: dbs.filter((n) => n.startsWith(${JSON.stringify(lateStore)})),
      record: localStorage.getItem('mr.session') === ${JSON.stringify(lateRecord)},
      passphrase: localStorage.getItem('mr.passphrase') === 'late-passphrase' };
  })()`);
  const lateLines = consoleLines.slice(lateFrom);
  const lateChecks = {
    told: lateTold,
    released,
    noEmptyStore: afterLate.made.length === 0,
    kept: afterLate.record && afterLate.passphrase,
    noPanic: !lateLines.some((l) => l.includes("closure invoked") || l.includes("stopped by a panic")),
  };
  ok("no list of databases, a question answered after the start's wait: no empty crypto store made, nothing stopped",
    Object.values(lateChecks).every(Boolean),
    `${Object.entries(lateChecks).filter(([, v]) => !v).map(([k]) => k).join(" ") || "all met"}; made=${afterLate.made.length}`);

  // No list of databases, a crypto store that is there: found so, and the session goes
  // on (here: asked to log in again, as its record says), never taken for gone.
  const thereStore = "mr-2b2b2b2b2b2b2b2b2b2b2b2b";
  const thereRecord = recordOf(thereStore, "there.invalid", "THEREDEV", { soft_logout: true });
  await page.eval(`(async () => {
    localStorage.clear();
    localStorage.setItem('mr.session', ${JSON.stringify(thereRecord)});
    localStorage.setItem('mr.passphrase', 'there-passphrase');
    await ${openAt(`${thereStore}::matrix-sdk-crypto`, 1)};
    return true;
  })()`);
  const thereFrom = consoleLines.length;
  await page.navigate(pageUrl);
  const thereShown = await page.waitText("Re-authenticate", 30000);
  const thereDbs = await page.eval(`(async () =>
    (await window.__mrDatabases.call(indexedDB)).map((d) => d.name)
      .filter((n) => n.startsWith(${JSON.stringify(thereStore)})))()`);
  ok("no list of databases, a crypto store that is there: found so, and the session asks to log in again",
    thereShown && thereDbs.length === 1 &&
    !consoleLines.slice(thereFrom).some((l) => l.includes("matrix-rat: the saved session's stores are gone")),
    `dbs=${thereDbs.length}`);
  await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: unlisted.identifier });
  await dropStores([lateStore, thereStore]);

  // The key of the stores that the browser will not let be read just now: the stores
  // and the session are kept as they are, and the start says why (never "gone").
  const keyStore = "mr-3c3c3c3c3c3c3c3c3c3c3c3c";
  const keyToken = "mrw-secret-unread-key-token";
  secret(keyToken);
  const keyRecord = recordOf(keyStore, "unread.invalid", "UNREADDEV", { tokens: { access: keyToken } });
  await page.eval(`(async () => {
    localStorage.clear();
    localStorage.setItem('mr.session', ${JSON.stringify(keyRecord)});
    localStorage.setItem('mr.passphrase', 'unread-passphrase');
    await ${openAt(`${keyStore}::matrix-sdk-crypto`, 1)};
    return true;
  })()`);
  const noKey = await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
    source: "{ const getItem = Storage.prototype.getItem; " +
      "Storage.prototype.getItem = function (name) { " +
      "if (name === 'mr.passphrase') throw new DOMException('not now', 'SecurityError'); " +
      "return getItem.call(this, name); }; }",
  });
  const keyFrom = consoleLines.length;
  await page.navigate(pageUrl);
  const keyTold = await page.waitFor(
    () => consoleLines.slice(keyFrom).some((l) => l.includes("matrix-rat: the stores' passphrase could not be read: kept")),
    "the key not read", 30000);
  const keyTryAgain = await page.waitText("Try again", 10000);
  await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: noKey.identifier });
  const afterKey = await page.eval(`(async () => {
    const dbs = (await indexedDB.databases()).map((d) => d.name);
    return { db: dbs.includes(${JSON.stringify(`${keyStore}::matrix-sdk-crypto`)}),
      record: localStorage['mr.session'] === ${JSON.stringify(keyRecord)},
      passphrase: localStorage['mr.passphrase'] === 'unread-passphrase' };
  })()`);
  ok("a key of the stores the browser will not let be read: the session and its stores kept, Try again offered",
    keyTold && keyTryAgain && afterKey.db && afterKey.record && afterKey.passphrase &&
    !consoleLines.slice(keyFrom).some((l) => l.includes("matrix-rat: the stores' passphrase is missing")),
    Object.entries(afterKey).filter(([, v]) => !v).map(([k]) => k).join(" ") || "kept");
  await dropStores([keyStore]);

  // A browser whose list of databases never comes: the start waits a few seconds for
  // it, not for ever, and deletes nothing.
  const noAnswer = await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
    source: "IDBFactory.prototype.databases = function () { return new Promise(() => {}); };",
  });
  await page.eval(`(() => { localStorage.clear(); return true; })()`);
  const listFrom = consoleLines.length;
  const listStart = Date.now();
  await page.navigate(pageUrl);
  const loginAfterList = await page.waitText("Log in to Matrix", 40000);
  const listWaited = Date.now() - listStart;
  await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: noAnswer.identifier });
  ok("a list of databases that never comes: the start goes on to the login screen after a few seconds",
    loginAfterList && listWaited < 40000 &&
    consoleLines.slice(listFrom).some((l) => l.includes("matrix-rat: the databases could not be listed: none deleted")),
    `${listWaited} ms`);

  // A browser whose IndexedDB does not answer a deletion: the start waits a few seconds
  // for it, not for ever, asks no more of it (one deletion asked for, of two), and
  // leaves the rest for the next start.
  const wedged = await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
    source: "window.__mrDeletes = 0; IDBFactory.prototype.deleteDatabase = function () { " +
      "window.__mrDeletes += 1; return {}; };",
  });
  await page.eval(`(async () => {
    localStorage.clear();
    await ${openDb("mr-bbbbbbbbbbbbbbbbbbbbbbbb")};
    await ${openDb("mr-bbbbbbbbbbbbbbbbbbbbbbbb::matrix-sdk-crypto")};
    return true;
  })()`);
  const wedgedFrom = consoleLines.length;
  const wedgedStart = Date.now();
  await page.navigate(pageUrl);
  const loginAfterWedge = await page.waitText("Log in to Matrix", 30000);
  const waited = Date.now() - wedgedStart;
  await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: wedged.identifier });
  const deletesAsked = await page.eval("window.__mrDeletes");
  ok("a deletion IndexedDB does not answer: the start goes on to the login screen after a few seconds",
    loginAfterWedge && waited < 20000 && deletesAsked === 1 &&
    consoleLines.slice(wedgedFrom).some((l) => l.includes("matrix-rat: a database was not deleted in time")),
    `${waited} ms, ${deletesAsked} deletion(s) asked for`);
  await page.close();
}

// --- 2. The demo: drawn, keys, a click, the wheel, a resize, the title -------------

if (part("demo")) {
  const page = await Page.open("demo", demoUrl);
  const drawn = await page.waitText("Rooms");
  const cspMeta = await page.eval(`document.querySelector('meta[http-equiv="Content-Security-Policy"]')?.getAttribute('content') ?? ''`);
  ok("?demo: served Content-Security-Policy omits style-src-attr",
    cspMeta.includes("style-src 'self'") && !cspMeta.includes("style-src-attr"),
    cspMeta ? "checked" : "missing");
  const g = await page.geometry();
  ok("?demo: the grid is drawn and fills #term with #bar hidden", drawn && fits(g), sizeNote(g));
  const bar = await page.bar();
  ok("?demo: #bar is hidden while running (version kept in DOM)", g.barHidden && /^matrix-rat \d+\.\d+\.\d+$/.test(bar), bar);
  const overlay = await page.overlay();
  ok("?demo: no overlay", !overlay.shown);
  const desktopBar = await page.keybarState();
  ok("?demo (fine pointer): no HTML #keybar and grid key bar hidden by default",
    desktopBar.hasHtml === false && desktopBar.visible === false);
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
  ok("Help shows matrix-rat version on its top border", /matrix-rat \d+\.\d+\.\d+/.test(helpText));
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
  // Task 195 item 2: desktop Ctrl-P & F1 open palette/help over viewer, Esc returns to viewer.
  await page.key("p", "KeyP", 80, 2);
  const deskPalOverViewer = await page.waitText("Command palette", 5000);
  await page.key("Escape", "Escape", 27);
  const deskPalClosed = await page.waitGone("Command palette", 5000);
  const deskViewerAfterPal = (await page.text()).includes("palette.png · 1280×720");
  await page.key("F1", "F1", 112);
  const deskHelpOverViewer = await page.waitText("This help", 5000);
  await page.key("Escape", "Escape", 27);
  const deskHelpClosed = await page.waitGone("This help", 5000);
  const deskViewerAfterHelp = (await page.text()).includes("palette.png · 1280×720");
  ok("Task 195: desktop Ctrl-P and F1 open palette/help over the viewer and Esc returns to viewer",
    deskPalOverViewer && deskPalClosed && deskViewerAfterPal && deskHelpOverViewer && deskHelpClosed && deskViewerAfterHelp,
    `pal=${deskPalOverViewer}/${deskPalClosed}/${deskViewerAfterPal} help=${deskHelpOverViewer}/${deskHelpClosed}/${deskViewerAfterHelp}`);
  await page.key("Escape", "Escape", 27);
  await page.waitGone("palette.png · 1280×720");

  // Task 195 item 2 (phone): ☰ in the key bar + F1/Ctrl-P open palette/help over the viewer.
  const phoneViewer = await Page.open("demo-phone-viewer", null, 390, 844);
  try {
    await phoneViewer.cmd("Page.addScriptToEvaluateOnNewDocument", {
      source: `(() => {
        const Native = window.CloseWatcher;
        if (typeof Native !== "function") return;
        const state = { hasNative: true, created: 0, destroyed: 0, watchers: [] };
        window.__mrCloseWatcherSpy = state;
        window.CloseWatcher = class extends Native {
          constructor(opts) {
            super(opts);
            state.created += 1;
            state.watchers.push(this);
          }
          destroy() {
            state.destroyed += 1;
            return super.destroy();
          }
        };
      })();`,
    });
    await phoneViewer.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await phoneViewer.size(390, 844, true);
    await phoneViewer.navigate(demoUrl);
    await phoneViewer.waitText("Rooms");
    await phoneViewer.waitGeometry((x) => x.rows > 25 && fits(x));
    const backBtn = await phoneViewer.find("Rooms");
    if (backBtn) await phoneViewer.tap(backBtn[0], backBtn[1], 70);
    await phoneViewer.waitText("1 Rooms", 5000);
    const desPt = await phoneViewer.find("design");
    if (desPt) await phoneViewer.tap(desPt[0], desPt[1], 71);
    await phoneViewer.waitFor((t) => t.split("\n").slice(0, 2).join("\n").includes("#design"), "phone #design opened", 5000);
    // Tap the inline half-block picture in #design to open the viewer.
    const picPt = await phoneViewer.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      for (const row of g.children) {
        for (const s of row.children) {
          if (s.textContent === '▀' || s.textContent === '▄') {
            const r = s.getBoundingClientRect();
            return [r.left + r.width / 2, r.top + r.height / 2];
          }
        }
      }
      return null;
    })()`);
    if (picPt) await phoneViewer.tap(picPt[0], picPt[1], 72);
    const pViewerOpen = await phoneViewer.waitText("palette.png", 5000);
    const menuKeyPt = await phoneViewer.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      for (const row of g.children) {
        const line = [...row.children].map((s) => s.textContent || " ").join("");
        if (!line.includes("Esc") || !line.includes("☰")) continue;
        const i = line.indexOf("☰");
        const r = row.children[i].getBoundingClientRect();
        return [r.left + r.width / 2, r.top + r.height / 2];
      }
      return null;
    })()`);
    if (menuKeyPt) await phoneViewer.tap(menuKeyPt[0], menuKeyPt[1], 73);
    const pPalOpen = await phoneViewer.waitText("Command palette", 5000);
    await phoneViewer.key("Escape", "Escape", 27);
    const pPalClosed = await phoneViewer.waitGone("Command palette", 5000);
    const pStillViewer1 = (await phoneViewer.text()).includes("palette.png");
    await phoneViewer.key("F1", "F1", 112);
    const pHelpOpen = await phoneViewer.waitText("This help", 5000);
    await phoneViewer.key("Escape", "Escape", 27);
    const pHelpClosed = await phoneViewer.waitGone("This help", 5000);
    const pStillViewer2 = (await phoneViewer.text()).includes("palette.png");
    ok("Task 195: phone key bar ☰ and F1 open palette/help over the picture viewer and Esc returns to viewer",
      pViewerOpen && !!menuKeyPt && pPalOpen && pPalClosed && pStillViewer1 && pHelpOpen && pHelpClosed && pStillViewer2,
      `open=${pViewerOpen} menu=${!!menuKeyPt} pal=${pPalOpen}/${pPalClosed}/${pStillViewer1} help=${pHelpOpen}/${pHelpClosed}/${pStillViewer2}`);

    // Benign Chromium ResizeObserver loop notifications must never stop the page.
    await phoneViewer.eval(`window.dispatchEvent(new ErrorEvent("error", {
      message: "ResizeObserver loop completed with undelivered notifications.",
      error: null,
    }))`);
    await sleep(100);
    const roOverlay = await phoneViewer.overlay();
    const roNote = await phoneViewer.eval("localStorage.getItem('mr.crash_note')");
    ok("benign ResizeObserver loop ErrorEvent does not stop the page or record a crash note",
      !roOverlay.shown && roNote === null,
      `shown=${roOverlay.shown}, note=${roNote}`);

    // Android Back (native CloseWatcher path on Chrome 126+):
    // 1. Opening nested Palette over Viewer holds one CloseWatcher and never pushes history.state.mrOverlay.
    // 2. Physical Escape closes ONLY Palette (Viewer stays open; zero double-close).
    // 3. Re-opening Palette and calling watcher.requestClose() twice in a row (zero taps in
    //    between) closes Palette, creates a 2nd CloseWatcher without user activation, and
    //    closes Viewer while keeping #design open.
    const urlBeforeBack = await phoneViewer.eval("location.href");
    if (menuKeyPt) await phoneViewer.tap(menuKeyPt[0], menuKeyPt[1], 74);
    const nestedPalOpen1 = await phoneViewer.waitText("Command palette", 5000);
    const cwState1 = await phoneViewer.eval(`(() => {
      const s = window.__mrCloseWatcherSpy;
      return s ? { hasNative: s.hasNative, created: s.created, destroyed: s.destroyed, active: s.created - s.destroyed } : null;
    })()`);
    const sentinelOnCw = await phoneViewer.eval("history.state?.mrOverlay === 1");
    await phoneViewer.key("Escape", "Escape", 27);
    const escPalClosed = await phoneViewer.waitGone("Command palette", 5000);
    await sleep(150);
    const escViewerStillOpen = (await phoneViewer.text()).includes("palette.png");
    const cwStateAfterEsc = await phoneViewer.eval(`(() => {
      const s = window.__mrCloseWatcherSpy;
      return s ? { created: s.created, destroyed: s.destroyed, active: s.created - s.destroyed } : null;
    })()`);
    if (menuKeyPt) await phoneViewer.tap(menuKeyPt[0], menuKeyPt[1], 75);
    const nestedPalOpen2 = await phoneViewer.waitText("Command palette", 5000);
    const cwBeforeReq1 = await phoneViewer.eval(`(() => {
      const s = window.__mrCloseWatcherSpy;
      return s ? { created: s.created, destroyed: s.destroyed, active: s.created - s.destroyed } : null;
    })()`);
    await phoneViewer.eval("window.__mrCloseWatcherSpy.watchers.at(-1).requestClose()");
    const req1PalClosed = await phoneViewer.waitGone("Command palette", 5000);
    const req1ViewerStillOpen = (await phoneViewer.text()).includes("palette.png");
    let cwAfterReq1 = null;
    for (let i = 0; i < 20; i++) {
      cwAfterReq1 = await phoneViewer.eval(`(() => {
        const s = window.__mrCloseWatcherSpy;
        return s ? { created: s.created, destroyed: s.destroyed, active: s.created - s.destroyed } : null;
      })()`);
      if (cwAfterReq1 && cwBeforeReq1 && cwAfterReq1.created === cwBeforeReq1.created + 1 && cwAfterReq1.active === 1) break;
      await sleep(50);
    }
    await phoneViewer.eval("window.__mrCloseWatcherSpy.watchers.at(-1).requestClose()");
    const req2ViewerClosed = await phoneViewer.waitGone("palette.png", 5000);
    const designStillHere = await phoneViewer.waitFor(
      (t) => t.split("\n").slice(0, 2).join("\n").includes("#design"),
      "#design visible after CloseWatcher.requestClose()",
      5000,
    );
    const cwAfterReq2 = await phoneViewer.eval(`(() => {
      const s = window.__mrCloseWatcherSpy;
      return s ? { created: s.created, destroyed: s.destroyed, active: s.created - s.destroyed } : null;
    })()`);
    const backOverlay = await phoneViewer.overlay();
    const urlAfterBack = await phoneViewer.eval("location.href");
    const sentinelAfterCw = await phoneViewer.eval("history.state?.mrOverlay === 1");
    ok("Android Back (CloseWatcher) prevents Escape double-close and closes nested palette + viewer on consecutive requestClose() calls",
      !!cwState1?.hasNative && nestedPalOpen1 && cwState1.active === 1 && !sentinelOnCw &&
      escPalClosed && escViewerStillOpen &&
      cwStateAfterEsc?.created === cwState1.created && cwStateAfterEsc?.active === 1 &&
      nestedPalOpen2 && cwBeforeReq1?.created === cwState1.created && cwBeforeReq1?.active === 1 &&
      req1PalClosed && req1ViewerStillOpen &&
      cwAfterReq1?.created === cwBeforeReq1.created + 1 && cwAfterReq1?.active === 1 &&
      req2ViewerClosed && designStillHere &&
      cwAfterReq2?.created === cwAfterReq1.created && cwAfterReq2?.active === 0 &&
      !backOverlay.shown && urlAfterBack === urlBeforeBack && !sentinelAfterCw,
      `cw1=${JSON.stringify(cwState1)} sent=${sentinelOnCw} esc=${escPalClosed}/${escViewerStillOpen}/${JSON.stringify(cwStateAfterEsc)} req1=${req1PalClosed}/${req1ViewerStillOpen}/${JSON.stringify(cwAfterReq1)} req2=${req2ViewerClosed}/${designStillHere}/${JSON.stringify(cwAfterReq2)} overlay=${backOverlay.shown} sameUrl=${urlAfterBack === urlBeforeBack} sentAfter=${sentinelAfterCw}`);
  } finally {
    await phoneViewer.close();
  }

  // Fallback OverlayHistory path when window.CloseWatcher is unavailable (Firefox / Safari).
  const phoneFallback = await Page.open("demo-phone-fallback", null, 390, 844);
  try {
    await phoneFallback.cmd("Page.addScriptToEvaluateOnNewDocument", {
      source: "delete window.CloseWatcher;",
    });
    await phoneFallback.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await phoneFallback.size(390, 844, true);
    await phoneFallback.navigate(demoUrl);
    await phoneFallback.waitText("Rooms");
    await phoneFallback.waitGeometry((x) => x.rows > 25 && fits(x));
    const noCw = await phoneFallback.eval("typeof window.CloseWatcher === 'undefined'");
    const fbRooms = await phoneFallback.find("Rooms");
    if (fbRooms) await phoneFallback.tap(fbRooms[0], fbRooms[1], 76);
    await phoneFallback.waitText("1 Rooms", 5000);
    const fbDesign = await phoneFallback.find("design");
    if (fbDesign) await phoneFallback.tap(fbDesign[0], fbDesign[1], 77);
    await phoneFallback.waitFor((t) => t.split("\n").slice(0, 2).join("\n").includes("#design"), "fallback #design opened", 5000);
    const fbPic = await phoneFallback.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      for (const row of g.children) {
        for (const s of row.children) {
          if (s.textContent === '▀' || s.textContent === '▄') {
            const r = s.getBoundingClientRect();
            return [r.left + r.width / 2, r.top + r.height / 2];
          }
        }
      }
      return null;
    })()`);
    if (fbPic) await phoneFallback.tap(fbPic[0], fbPic[1], 78);
    const fbViewerOpen = await phoneFallback.waitText("palette.png", 5000);
    const fbMenu = await phoneFallback.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      for (const row of g.children) {
        const line = [...row.children].map((s) => s.textContent || " ").join("");
        if (!line.includes("Esc") || !line.includes("☰")) continue;
        const i = line.indexOf("☰");
        const r = row.children[i].getBoundingClientRect();
        return [r.left + r.width / 2, r.top + r.height / 2];
      }
      return null;
    })()`);
    const fbUrlBefore = await phoneFallback.eval("location.href");
    if (fbMenu) await phoneFallback.tap(fbMenu[0], fbMenu[1], 79);
    const fbPalOpen = await phoneFallback.waitText("Command palette", 5000);
    const fbSent1 = await phoneFallback.eval("history.state?.mrOverlay === 1");
    await phoneFallback.eval("history.back()");
    const fbPalClosed = await phoneFallback.waitGone("Command palette", 5000);
    const fbViewerStillOpen = (await phoneFallback.text()).includes("palette.png");
    let fbSent2 = false;
    for (let i = 0; i < 20; i++) {
      fbSent2 = await phoneFallback.eval("history.state?.mrOverlay === 1");
      if (fbSent2) break;
      await sleep(50);
    }
    await phoneFallback.eval("history.back()");
    const fbViewerClosed = await phoneFallback.waitGone("palette.png", 5000);
    const fbDesignHere = await phoneFallback.waitFor(
      (t) => t.split("\n").slice(0, 2).join("\n").includes("#design"),
      "#design visible after fallback history.back()",
      5000,
    );
    const fbOverlay = await phoneFallback.overlay();
    const fbUrlAfter = await phoneFallback.eval("location.href");
    const fbSentAfter = await phoneFallback.eval("history.state?.mrOverlay === 1");
    ok("Android Back (OverlayHistory fallback without CloseWatcher) closes nested palette and viewer and leaves no sentinel",
      noCw && fbViewerOpen && !!fbMenu && fbPalOpen && fbSent1 && fbPalClosed &&
      fbViewerStillOpen && fbSent2 && fbViewerClosed && fbDesignHere && !fbOverlay.shown &&
      fbUrlAfter === fbUrlBefore && !fbSentAfter,
      `noCw=${noCw} pal=${fbPalOpen}/${fbSent1}/${fbPalClosed} viewer=${fbViewerOpen}/${fbViewerStillOpen}/${fbSent2}/${fbViewerClosed} design=${fbDesignHere} overlay=${fbOverlay.shown} sameUrl=${fbUrlAfter === fbUrlBefore} sentAfter=${fbSentAfter}`);
  } finally {
    await phoneFallback.close();
  }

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

  // Alt-P (last_room) switches back to the previously visited room (#rust -> #design -> #rust).
  await page.key("p", "KeyP", 80, 1);
  const altPToDesign = await page.waitFor((t) => t.split("\n")[0].includes("#design"), "Alt-P switched back to #design", 5000);
  await page.key("p", "KeyP", 80, 1);
  const altPToRust = await page.waitFor((t) => t.split("\n")[0].includes("#rust"), "Alt-P toggled back to #rust", 5000);
  ok("Alt-P switches back to the previously visited room",
    altPToDesign && altPToRust,
    `toDesign=${altPToDesign}, toRust=${altPToRust}`);

  // Badging API (Candidate 3 part 3): setAppBadge matches tab title count when window_title
  // is on, clears on toggle off, re-sets on toggle on, and ignores rejected promises.
  const badgePage = await Page.open("demo-badge", null, 1280, 800, "dark", page.context);
  try {
    await badgePage.cmd("Page.addScriptToEvaluateOnNewDocument", {
      source: `(() => {
        window.__badgeCalls = [];
        navigator.setAppBadge = (n) => {
          window.__badgeCalls.push(["set", n]);
          return Promise.reject(new Error("stub-rejected"));
        };
        navigator.clearAppBadge = () => {
          window.__badgeCalls.push(["clear", 0]);
          return Promise.resolve();
        };
      })()`,
    });
    await badgePage.navigate(demoUrl);
    await badgePage.waitText("Rooms", 20000);
    let badgeTitle = await badgePage.title();
    for (let i = 0; i < 50 && !/^matrix-rat \(\d+\)$/.test(badgeTitle); i++) {
      await sleep(100);
      badgeTitle = await badgePage.title();
    }
    const expectedCount = Number(badgeTitle.match(/\((\d+)\)/)?.[1] ?? "0");
    await sleep(100);
    const afterBoot = await badgePage.eval("window.__badgeCalls.slice()");
    const hasInitialSet = expectedCount > 0 && afterBoot.some((c) => c[0] === "set" && c[1] === expectedCount);
    // Toggle Window title off via Command Palette -> clearAppBadge()
    await badgePage.key("p", "KeyP", 80, 2);
    await badgePage.waitText("Command palette");
    await badgePage.type("Window title");
    await sleep(100);
    await badgePage.key("Enter", "Enter", 13);
    await sleep(200);
    const titleOff = await badgePage.title();
    const afterOff = await badgePage.eval("window.__badgeCalls.slice()");
    const clearedOnOff = titleOff === "matrix-rat" && afterOff.at(-1)?.[0] === "clear";
    // Toggle Window title back on -> setAppBadge(expectedCount)
    await badgePage.key("p", "KeyP", 80, 2);
    await badgePage.waitText("Command palette");
    await badgePage.type("Window title");
    await sleep(100);
    await badgePage.key("Enter", "Enter", 13);
    await sleep(200);
    const titleOn = await badgePage.title();
    const afterOn = await badgePage.eval("window.__badgeCalls.slice()");
    const setAgain = titleOn === `matrix-rat (${expectedCount})` &&
      afterOn.at(-1)?.[0] === "set" && afterOn.at(-1)?.[1] === expectedCount;
    ok("Badging API: setAppBadge matches tab title count, clears when Window title toggles off, and ignores rejected promises",
      hasInitialSet && clearedOnOff && setAgain,
      `count=${expectedCount}, calls=${JSON.stringify(afterOn)}`);
  } finally {
    await badgePage.close();
  }

  // Task 193: browser phone & monitor bottom bars + top `‹ Rooms` button.
  const phoneBars = await Page.open("demo-bars-phone", null, 390, 844);
  try {
    await phoneBars.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await phoneBars.size(390, 844, true);
    await phoneBars.navigate(demoUrl);
    await phoneBars.waitText("‹ Rooms");
    await phoneBars.waitGeometry((x) => x.rows > 25 && fits(x));
    const pText = await phoneBars.text();
    const pLines = pText.split("\n");
    const pTop = pLines[0] ?? "";
    const pBot = pLines[pLines.length - 1] ?? "";
    const atIdx = pBot.indexOf("@1");
    const leftPad = atIdx;
    const rightPad = pBot.length - atIdx - 2;
    const phoneTopOk = pTop.includes("‹ Rooms") && !pTop.includes("☰ Rooms");
    const phoneBotOk = atIdx >= 0 && Math.abs(leftPad - rightPad) <= 1
      && !/[●◌○✕]/.test(pBot) && !/F1|F2|F3|Ctrl-P|☰ rooms|demo data/.test(pBot);
    const rowPos = () => phoneBars.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      const rows = [...g.children].map((r) => r.textContent || "");
      return { total: rows.length, composer: rows.findIndex((r) => r.includes("3 Message")),
        keybar: rows.findIndex((r) => r.includes("Esc") && r.includes("Tab")) };
    })()`);
    const beforeRows = await rowPos();
    const chevPt = await phoneBars.findInRow("‹ Rooms", 0);
    if (chevPt) await phoneBars.tap(chevPt[0], chevPt[1], 81);
    const openedList = await phoneBars.waitText("1 Rooms", 5000);
    const rustPt = await phoneBars.find("rust");
    if (rustPt) await phoneBars.tap(rustPt[0], rustPt[1], 82);
    await phoneBars.waitText("‹ Rooms", 5000);
    // Task 196: expanded tap target on phone bottom bar — tapping 2 cells right of "@1"'s
    // text (blank padding cell) still hits StatusMentions and jumps to #design.
    const atOffPt = await phoneBars.eval(`(() => {
      const g = ${GRID}; if (!g || !g.children.length) return null;
      const row = g.children[g.children.length - 1];
      const cells = [...row.children];
      const line = cells.map((s) => s.textContent || " ").join("");
      const i = line.indexOf("@1");
      if (i < 0 || i + 3 >= cells.length) return null;
      const blank = (cells[i + 3].textContent || "").trim() === "";
      const r = cells[i + 3].getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2, blank };
    })()`);
    if (atOffPt) await phoneBars.tap(atOffPt.x, atOffPt.y, 83);
    const jumpedDesign = await phoneBars.waitFor(
      (t) => t.split("\n").slice(0, 2).join("\n").includes("#design"),
      "jump to #design from 2 cells right of @1",
      5000,
    );
    await sleep(150);
    const afterLines = (await phoneBars.text()).split("\n");
    const afterBot = afterLines[afterLines.length - 1] ?? "";
    const afterRows = await rowPos();
    ok("demo phone bars: ‹ Rooms opens list, @1 is centered without sync dot, tapping 2 cells right of @1 jumps to #design leaving 1 blank bottom row with stationary composer/keybar",
      phoneTopOk && phoneBotOk && openedList && !!atOffPt?.blank && jumpedDesign && afterBot.trim() === ""
      && afterRows?.total === beforeRows?.total
      && afterRows?.composer === beforeRows?.composer
      && afterRows?.keybar === beforeRows?.keybar,
      `top=${phoneTopOk}, bot=${JSON.stringify(pBot)}, pads=${leftPad}/${rightPad}, list=${openedList}, atOff=${JSON.stringify(atOffPt)}, jump=${jumpedDesign}, rows=${JSON.stringify(beforeRows)}->${JSON.stringify(afterRows)}`);
  } finally {
    await phoneBars.close();
  }

  const monBars = await Page.open("demo-bars-monitor", demoUrl, 1280, 800);
  try {
    await monBars.waitText("Rooms");
    const mText = await monBars.text();
    const mBot = mText.split("\n").at(-1) ?? "";
    const monBotOk = mBot.includes("@1 in 1 room")
      && mBot.includes("Ctrl-P commands")
      && mBot.includes("F1 help")
      && mBot.includes("F2 settings")
      && mBot.includes("F3 rat-dark")
      && !mBot.includes("● demo data")
      && !mBot.includes("Enter send");
    const monAtPt = await monBars.findInRow("@1 in 1 room", -1);
    if (monAtPt) await monBars.click(monAtPt[0], monAtPt[1]);
    const monJumped = await monBars.waitFor((t) => (t.split("\n")[0] ?? "").includes("#design"), "monitor jump to #design", 5000);
    const palPt = await monBars.findInRow("Ctrl-P commands", -1);
    if (palPt) await monBars.click(palPt[0], palPt[1]);
    const monPal = await monBars.waitText("Command palette", 5000);
    ok("demo monitor bar: shows @1 in 1 room and 4 fixed right buttons, clicking @1 opens #design, clicking Ctrl-P commands opens palette",
      monBotOk && monJumped && monPal,
      `bot=${JSON.stringify(mBot)}, jump=${monJumped}, pal=${monPal}`);
  } finally {
    await monBars.close();
  }

  // S3 emoji-speed: desktop 1920x1080 emoji picker size cap + single-layer #backdrop dim
  // overlay (zero per-cell Modifier::DIM churn across background grid cells, zero steady-
  // frame #backdrop mutations, works in both dark and light themes with zero CSP issues).
  const s3Page = await Page.open("demo-emoji-backdrop", demoUrl, 1920, 1080);
  try {
    await s3Page.waitText("Rooms");
    await sleep(150);
    const backdropState = () => s3Page.eval(`(() => {
      const bd = document.getElementById('backdrop');
      if (!bd) return null;
      const cs = getComputedStyle(bd);
      const rects = [...bd.querySelectorAll('.mr-backdrop-rect')]
        .filter((el) => !el.hidden && getComputedStyle(el).display !== 'none')
        .map((el) => {
          const r = el.getBoundingClientRect();
          return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height, bg: getComputedStyle(el).backgroundColor };
        });
      return {
        hidden: bd.hidden === true,
        display: cs.display,
        opacity: parseFloat(cs.opacity),
        pointerEvents: cs.pointerEvents,
        rects,
      };
    })()`);
    const findPopupBox = (needle) => s3Page.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      const rows = [...g.children];
      for (let ri = 0; ri < rows.length; ri++) {
        const cells = [...rows[ri].children];
        for (let l = 0; l < cells.length; l++) {
          if (cells[l].textContent !== '╭') continue;
          let r = l + 1;
          while (r < cells.length && cells[r].textContent !== '╮') r++;
          if (r >= cells.length) continue;
          const title = cells.slice(l, r + 1).map((c) => c.textContent || '').join('');
          if (!title.includes(${JSON.stringify(needle)})) continue;
          const lr = cells[l].getBoundingClientRect();
          const rr = cells[r].getBoundingClientRect();
          let bottom = lr.bottom;
          for (let bi = ri + 1; bi < rows.length; bi++) {
            const bcells = [...rows[bi].children];
            if (bcells[l]?.textContent === '╰') {
              bottom = bcells[l].getBoundingClientRect().bottom;
              break;
            }
          }
          return { left: lr.left, top: lr.top, right: rr.right, bottom };
        }
      }
      return null;
    })()`);

    const idleBd = await backdropState();
    const totalSpans = await s3Page.eval(`document.querySelectorAll('#term_ratzilla_grid span').length`);
    // Observe grid span style mutations while opening the emoji picker.
    await s3Page.eval(`(() => {
      window.__s3GridMut = new Set();
      window.__s3GridObs = new MutationObserver((list) => {
        for (const m of list) { if (m.target.tagName === 'SPAN') window.__s3GridMut.add(m.target); }
      });
      window.__s3GridObs.observe(document.getElementById('term_ratzilla_grid'), { attributes: true, attributeFilter: ['style'], subtree: true });
      return true;
    })()`);

    await s3Page.key("e", "KeyE", 69, 1); // Alt-E
    const emojiOpen = await s3Page.waitText("type to search", 5000);
    await sleep(100);
    const openMutated = await s3Page.eval(`(() => { const n = window.__s3GridMut.size; window.__s3GridMut.clear(); return n; })()`);
    const openBd = await backdropState();
    const emojiBox = await findPopupBox("Emoji");
    const emojiWideCount = await s3Page.eval(`document.querySelectorAll('#term_ratzilla_grid .mr-wide').length`);
    const emojiGridText = await s3Page.text();
    const catsFit = emojiGridText.includes("All") && emojiGridText.includes("🏁")
      && !emojiGridText.includes("‹") && !emojiGridText.includes("›");

    const gridMetrics = await s3Page.eval(`(() => {
      const g = ${GRID}; if (!g || !g.children.length) return null;
      const first = g.firstElementChild.firstElementChild.getBoundingClientRect();
      const last = g.lastElementChild.lastElementChild.getBoundingClientRect();
      return {
        left: first.left, top: first.top, right: last.right, bottom: last.bottom,
        width: last.right - first.left, height: last.bottom - first.top,
        cellW: first.width, cellH: first.height,
      };
    })()`);
    const rectCoversPoint = (rects, x, y) => rects.some((r) =>
      x >= r.left - 0.5 && x <= r.right + 0.5 && y >= r.top - 0.5 && y <= r.bottom + 0.5
    );
    const rectOverlapsBox = (rects, box) => !box || rects.some((r) =>
      r.right > box.left + 1.5 && r.left < box.right - 1.5 && r.bottom > box.top + 1.5 && r.top < box.bottom - 1.5
    );
    const stripsCoverOutsideExact = (rects, box) => {
      if (!box || !gridMetrics) return false;
      // 1. Pairwise disjoint strips.
      for (let i = 0; i < rects.length; i++) {
        for (let j = i + 1; j < rects.length; j++) {
          const a = rects[i], b = rects[j];
          if (a.right > b.left + 1.5 && a.left < b.right - 1.5 && a.bottom > b.top + 1.5 && a.top < b.bottom - 1.5) {
            return false;
          }
        }
      }
      // 2. Sum of strip areas matches (grid area - popup area) within ~1 px per edge.
      const stripArea = rects.reduce((s, r) => s + r.width * r.height, 0);
      const boxArea = (box.right - box.left) * (box.bottom - box.top);
      const expected = gridMetrics.width * gridMetrics.height - boxArea;
      const tol = 2 * (gridMetrics.width + gridMetrics.height);
      if (Math.abs(stripArea - expected) > tol) return false;
      // 3. Cells just outside each popup edge (within grid) are covered; corners inside are not.
      const cx = (box.left + box.right) / 2;
      const cy = (box.top + box.bottom) / 2;
      const { cellW, cellH } = gridMetrics;
      const outside = [
        [cx, box.top - cellH / 2],
        [cx, box.bottom + cellH / 2],
        [box.left - cellW / 2, cy],
        [box.right + cellW / 2, cy],
      ].filter(([x, y]) =>
        x >= gridMetrics.left && x <= gridMetrics.right && y >= gridMetrics.top && y <= gridMetrics.bottom
      );
      if (!outside.every(([x, y]) => rectCoversPoint(rects, x, y))) return false;
      const inside = [
        [box.left + cellW / 2, box.top + cellH / 2],
        [box.right - cellW / 2, box.bottom - cellH / 2],
      ];
      return inside.every(([x, y]) => !rectCoversPoint(rects, x, y));
    };
    const emojiCutoutClean = !!emojiBox && openBd && !openBd.hidden
      && openBd.rects.length >= 2 && openBd.rects.length <= 4
      && Math.abs(openBd.opacity - 0.5) < 0.02
      && openBd.pointerEvents === "none"
      && !rectOverlapsBox(openBd.rects, emojiBox)
      && stripsCoverOutsideExact(openBd.rects, emojiBox);

    // Steady open frame (typing a search letter): zero DOM mutations in #backdrop.
    await s3Page.eval(`(() => {
      window.__s3BdMut = 0;
      window.__s3BdObs = new MutationObserver((list) => { window.__s3BdMut += list.length; });
      window.__s3BdObs.observe(document.getElementById('backdrop'), { childList: true, attributes: true, subtree: true });
      return true;
    })()`);
    await s3Page.type("s");
    await sleep(150);
    const steadyBdMut = await s3Page.eval(`(() => { window.__s3BdObs.disconnect(); return window.__s3BdMut; })()`);

    // Close picker: #backdrop hides again with minimal grid span style churn (not all ~12k spans).
    await s3Page.eval(`window.__s3GridMut.clear()`);
    await s3Page.key("Escape", "Escape", 27);
    const emojiClosed = await s3Page.waitGone("type to search", 5000);
    await sleep(100);
    const closeMutated = await s3Page.eval(`(() => { window.__s3GridObs.disconnect(); return window.__s3GridMut.size; })()`);
    const closedBd = await backdropState();

    ok("S3 emoji-speed: 1920x1080 picker caps colour glyphs (<=220 .mr-wide) with all category tabs, #backdrop covers everything outside popup without restyling background grid cells or mutating on search",
      idleBd?.hidden === true && idleBd?.display === "none" && emojiOpen && emojiClosed
      && emojiWideCount > 100 && emojiWideCount <= 220 && catsFit && emojiCutoutClean
      && totalSpans > 8000 && openMutated < 2000 && closeMutated < 2000
      && steadyBdMut === 0 && closedBd?.hidden === true && closedBd?.display === "none",
      `wide=${emojiWideCount}, cats=${catsFit}, cutout=${emojiCutoutClean}, rects=${openBd?.rects?.length}, spans=${totalSpans}, openMut=${openMutated}, closeMut=${closeMutated}, steadyBdMut=${steadyBdMut}`);

    // Centered Command Palette shows 4 #backdrop strips covering everything outside it;
    // pointer events pass through #backdrop to #term spans and clicking a dimmed cell closes it;
    // F3 light theme tints #backdrop with rat-light --mr-bg.
    await s3Page.key("p", "KeyP", 80, 2); // Ctrl-P
    const palOpen = await s3Page.waitText("Command palette", 5000);
    await sleep(100);
    const palBd = await backdropState();
    const palBox = await findPopupBox("Command palette");
    const palCutoutClean = !!palBox && palBd && !palBd.hidden && palBd.rects.length === 4
      && !rectOverlapsBox(palBd.rects, palBox)
      && stripsCoverOutsideExact(palBd.rects, palBox);
    // Probe a dimmed cell left of the palette: covered by #backdrop, elementFromPoint hits a #term SPAN,
    // and clicking it closes the palette and hides #backdrop.
    const dimX = palBox ? palBox.left - 3 * gridMetrics.cellW : 40;
    const dimY = palBox ? palBox.top + gridMetrics.cellH : 40;
    const dimCovered = !!palBd && rectCoversPoint(palBd.rects, dimX, dimY);
    const dimHitSpan = await s3Page.eval(`(() => {
      const el = document.elementFromPoint(${dimX}, ${dimY});
      const term = document.getElementById('term');
      return !!el && el.tagName === 'SPAN' && !!term && term.contains(el);
    })()`);
    await s3Page.click(dimX, dimY);
    const palClosedByBackdropClick = await s3Page.waitGone("Command palette", 5000);
    await sleep(100);
    const palClosedBd = await backdropState();

    await s3Page.key("F3", "F3", 114);
    const lightOn = await s3Page.waitText("rat-light", 5000);
    await s3Page.key("e", "KeyE", 69, 1);
    await s3Page.waitText("type to search", 5000);
    await sleep(100);
    const lightBd = await backdropState();
    await s3Page.key("Escape", "Escape", 27);
    await s3Page.waitGone("type to search", 5000);
    const lightTintOk = lightOn && lightBd && !lightBd.hidden && lightBd.rects.length >= 2
      && lightBd.rects.every((r) => r.bg === "rgb(244, 241, 234)");

    ok("S3 backdrop overlay: centered palette uses 4 exact cutout strips, clicks pass through #backdrop to close palette, and rat-light theme tints #backdrop with light --mr-bg",
      palOpen && palCutoutClean && dimCovered && dimHitSpan && palClosedByBackdropClick
      && palClosedBd?.hidden === true && lightTintOk,
      `palOpen=${palOpen}, palRects=${palBd?.rects?.length}, palClean=${palCutoutClean}, dimCovered=${dimCovered}, dimHitSpan=${dimHitSpan}, closedByClick=${palClosedByBackdropClick}, lightOn=${lightOn}, lightBg=${lightBd?.rects?.[0]?.bg}`);
  } finally {
    await s3Page.close();
  }

  // Big emoji: a message of one to five emoji and nothing else is drawn by the page over
  // blank cells, one span each; under a popup it is gone, and back when that closes.
  const jumboPage = await Page.open("demo-jumbo", demoUrl, 1100, 700);
  try {
    await jumboPage.waitText("Rooms");
    const say = async (text) => {
      await jumboPage.eval(`(() => {
        const dt = new DataTransfer();
        dt.setData("text/plain", ${JSON.stringify(text)});
        document.dispatchEvent(new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }));
        return true;
      })()`);
      await sleep(100);
      await jumboPage.key("Enter", "Enter", 13);
      await sleep(150);
    };
    // Each one on the page: its text, its cells, and how far it is from them (in pixels).
    const jumbo = () => jumboPage.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      return [...document.querySelectorAll('#avatars .mr-jumbo')].filter((el) => !el.hidden).map((el) => {
        const v = (name) => Number(el.style.getPropertyValue(name));
        const [x, y, w, h, skip, total] = ['x', 'y', 'w', 'h', 'skip', 'total-h'].map((n) => v('--mr-av-' + n));
        const first = g.children[y].children[x].getBoundingClientRect();
        const last = g.children[y + h - 1].children[x + w - 1].getBoundingClientRect();
        const box = el.getBoundingClientRect();
        const row = box.height / total;
        const under = [];
        for (let r = y; r < y + h; r++) {
          for (let c = x; c < x + w; c++) under.push(g.children[r].children[c].textContent);
        }
        const cs = getComputedStyle(el);
        const hit = document.elementFromPoint((first.left + last.right) / 2, (first.top + last.bottom) / 2);
        return {
          text: el.textContent, w, h, skip, total,
          off: Math.max(Math.abs(box.left - first.left), Math.abs(box.right - last.right),
            Math.abs(box.top + skip * row - first.top), Math.abs(box.top + (skip + h) * row - last.bottom)),
          blank: under.every((t) => t.trim() === ''),
          fits: el.scrollWidth <= el.clientWidth + 1 && parseFloat(cs.fontSize) > 1.5 * row,
          through: !!hit && document.getElementById('term').contains(hit),
          clipped: cs.clipPath !== 'none',
        };
      });
    })()`);
    const good = (list) => Array.isArray(list)
      && list.every((e) => e.off < 1.5 && e.blank && e.fits && e.through && e.clipped);

    await say("🎉 is no big one");
    const none = await jumbo();
    await say("🎉");
    await say("🦄👍🏽❤️");
    const three = await jumbo();
    ok("big emoji: a message of emoji only is drawn over its blank cells (three rows, or two), clicks go through",
      none?.length === 0 && good(three) && three.length === 4
      && three.map((e) => e.text).join(" ") === "🎉 🦄 👍🏽 ❤️"
      && three.map((e) => e.total).join() === "3,2,2,2",
      `none=${none?.length}, ${JSON.stringify(three)}`);
    await jumboPage.screenshot("3-jumbo.png");

    await jumboPage.key("F2", "F2", 113);
    const settingsOpen = await jumboPage.waitText("Big emoji", 5000) || await jumboPage.waitText("Appearance", 5000);
    await sleep(100);
    const covered = await jumbo();
    await jumboPage.key("Escape", "Escape", 27);
    await jumboPage.waitGone("Appearance", 5000);
    await sleep(100);
    const back = await jumbo();
    ok("big emoji: none lies over a popup, and all are back when it closes",
      settingsOpen && good(covered) && covered.length < 4 && good(back) && back.length === 4,
      `covered=${covered?.length}, back=${back?.length}`);

    // Scrolled in steps of three rows: cut at the timeline's edges, never over anything else.
    for (let i = 0; i < 8; i++) await say(i % 2 ? "🎉" : "🦄🦄🦄");
    let cut = 0;
    let aligned = true;
    for (let i = 0; i < 12; i++) {
      await jumboPage.cmd("Input.dispatchMouseEvent", { type: "mouseWheel", x: 700, y: 300, deltaX: 0, deltaY: -60 });
      await sleep(80);
      const now = await jumbo();
      aligned = aligned && good(now);
      cut += (now ?? []).filter((e) => e.h < e.total).length;
    }
    ok("big emoji: scrolled, each stays on its cells and is cut at the timeline's edges",
      aligned && cut > 0, `aligned=${aligned}, cut=${cut}`);
  } finally {
    await jumboPage.close();
  }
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
  ok("CSS locks overscroll and sets touch-action: none over chat on #term",
    css.touchAction === "none" && css.overscroll === "none",
    `touch-action=${css.touchAction}, overscroll=${css.overscroll}`);

  // A tap on the grid is all ours: its touchend is cancelled, so the browser makes no
  // mouse events and no click of it (on iOS those came ~40 ms after the tap and moved the
  // focus off a one-line field the tap had just focused: no keyboard).
  await page.eval(`(() => {
    window.__mrTap = { ended: 0, prevented: 0, mouse: 0, clicks: 0 };
    document.addEventListener("touchend", (e) => { __mrTap.ended++; if (e.defaultPrevented) __mrTap.prevented++; });
    for (const kind of ["mousedown", "mouseup"]) document.addEventListener(kind, () => { __mrTap.mouse++; }, true);
    document.addEventListener("click", () => { __mrTap.clicks++; }, true);
    return true;
  })()`);

  // Tap on #rust in the room list opens it.
  const rust = await page.find(" rust", 0, 25);
  if (rust) await page.tap(rust[0] + g.cellW * 2, rust[1], 1);
  const openedRust = !!rust && (await page.waitFor((t) => t.split("\n")[0].includes("#rust"), "#rust tapped open"));
  await sleep(300);
  const tapEvents = await page.eval(`JSON.stringify(window.__mrTap)`);
  const tapSeen = JSON.parse(tapEvents || "null");
  ok("a tap on the grid cancels its touchend: no mouse events, no click",
    !!tapSeen && tapSeen.ended > 0 && tapSeen.prevented === tapSeen.ended && tapSeen.mouse === 0 && tapSeen.clicks === 0,
    tapEvents || "no counters");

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

  // Fast swipe fling launches inertia glide beyond the initial swipe, and a new
  // pointerdown stops it immediately.
  await page.key("2", "Digit2", 50, 1); // Alt-2 focus timeline
  await page.key("End", "End", 35);
  await page.waitText("Shipping a TUI client", 5000);
  const fling = async (touchId) => {
    const y0 = startY;
    const y1 = startY + g.cellH * 2.2;
    await page.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x: swipeX, y: y0, id: touchId }] });
    for (let i = 1; i <= 3; i++) {
      await sleep(4);
      await page.cmd("Input.dispatchTouchEvent", {
        type: "touchMove",
        touchPoints: [{ x: swipeX, y: y0 + ((y1 - y0) * i) / 3, id: touchId }],
      });
    }
    await sleep(4);
    await page.cmd("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  };
  await fling(5);
  const rightAfterFling = await page.text();
  await sleep(450);
  const afterGlide = await page.text();
  const glidedFurther = afterGlide !== rightAfterFling;

  // Fling again from bottom, then cancel mid-glide with a new pointerdown.
  await page.key("End", "End", 35);
  await page.waitText("Shipping a TUI client", 5000);
  await fling(6);
  await sleep(30);
  await page.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x: swipeX, y: startY, id: 7 }] });
  await sleep(80);
  const onStopTouch = await page.text();
  await sleep(300);
  const afterStopHold = await page.text();
  await page.cmd("Input.dispatchTouchEvent", { type: "touchCancel", touchPoints: [] });
  ok("touch swipe fling glides beyond initial swipe and a new pointerdown stops the glide",
    glidedFurther && afterStopHold === onStopTouch,
    `glidedFurther=${glidedFurther}, stoppedCleanly=${afterStopHold === onStopTouch}`);

  // Synthetic two-pointer pinch over #term steps --mr-font-size up and down, and
  // Settings "Text size" row updates --mr-font-size.
  const readFontPx = () => page.eval(`(() => {
    const raw = getComputedStyle(document.documentElement).getPropertyValue("--mr-font-size").trim();
    return parseInt(raw, 10) || 0;
  })()`);
  const fontStart = await readFontPx();
  const pinchCx = g.term.left + g.columns * g.cellW * 0.5;
  const pinchCy = g.term.top + g.rows * g.cellH * 0.5;
  await page.pinch(pinchCx, pinchCy, 40, 110, 8);
  await sleep(150);
  const fontAfterOut = await readFontPx();
  await page.pinch(pinchCx, pinchCy, 110, 50, 8);
  await sleep(150);
  const fontAfterIn = await readFontPx();

  await page.key("F2", "F2", 113);
  const hasTextSizeRow = await page.waitText("Text size", 5000);
  for (let i = 0; i < 6; i++) {
    const cur = await page.text();
    if (cur.includes("› Text size")) break;
    await page.key("ArrowDown", "ArrowDown", 40);
    await sleep(40);
  }
  const beforeStep = await readFontPx();
  await page.key("ArrowRight", "ArrowRight", 39);
  await sleep(150);
  const afterStep = await readFontPx();
  await page.key("Escape", "Escape", 27);
  await page.waitGone("Text size", 5000);
  ok("two-pointer pinch and Settings \"Text size\" row update --mr-font-size",
    fontStart === 15 && fontAfterOut > fontStart && fontAfterIn < fontAfterOut &&
    hasTextSizeRow && afterStep === beforeStep + 1,
    `start=${fontStart} out=${fontAfterOut} in=${fontAfterIn} settings=${beforeStep}->${afterStep}`);

  // Touch tap on the grid still works immediately after two-pointer pinch, and also
  // after synthetic Safari gesturestart/gesturechange/gestureend with dropped pointerup.
  const designPt = await page.find(" design", 0, 25);
  if (designPt) await page.tap(designPt[0] + g.cellW * 2, designPt[1], 4);
  const tappedAfterPinch = !!designPt && (await page.waitFor((t) => t.split("\n")[0].includes("#design"), "#design tapped after pinch", 5000));

  const fontBeforeSafari = await readFontPx();
  await page.eval(`(() => {
    const term = document.getElementById("term");
    const r = term.getBoundingClientRect();
    const cx = r.left + r.width / 2;
    const cy = r.top + r.height / 2;
    term.dispatchEvent(new PointerEvent("pointerdown", { pointerType: "touch", pointerId: 91, isPrimary: true, clientX: cx - 30, clientY: cy, bubbles: true, cancelable: true }));
    term.dispatchEvent(new PointerEvent("pointerdown", { pointerType: "touch", pointerId: 92, isPrimary: false, clientX: cx + 30, clientY: cy, bubbles: true, cancelable: true }));
    document.dispatchEvent(new Event("gesturestart", { bubbles: true, cancelable: true }));
    const gc = new Event("gesturechange", { bubbles: true, cancelable: true });
    gc.scale = 1.25;
    document.dispatchEvent(gc);
    document.dispatchEvent(new Event("gestureend", { bubbles: true, cancelable: true }));
    return true;
  })()`);
  await sleep(150);
  const fontAfterSafari = await readFontPx();
  const rustPt2 = await page.find(" rust", 0, 25);
  if (rustPt2) await page.tap(rustPt2[0] + g.cellW * 2, rustPt2[1], 5);
  const tappedAfterSafari = !!rustPt2 && (await page.waitFor((t) => t.split("\n")[0].includes("#rust"), "#rust tapped after Safari gesture", 5000));
  ok("touch tap on grid still works after two-pointer pinch and Safari gesture* with dropped pointerup",
    tappedAfterPinch && fontAfterSafari > fontBeforeSafari && tappedAfterSafari,
    `afterPinch=${tappedAfterPinch}, safariFont=${fontBeforeSafari}->${fontAfterSafari}, afterSafari=${tappedAfterSafari}`);
}

// --- 2c. Engine-drawn key bar and visual viewport (Task 129) -------------------------

if (part("keybar")) {
  // Forced grid key bar on a desktop-sized page (mr.keybar = "always"): test all bar
  // actions, pointerdown preventDefault on #term, Ctrl/Alt latch & lock cycles, no Submit
  // key, and the Send block muted when empty.
  const page = await Page.open("keybar", null, 900, 600);
  await page.navigate(pageUrl);
  await page.eval("localStorage.setItem('mr.keybar', 'always')");
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  const g = await page.waitGeometry((x) => x.rows > 0 && fits(x));
  const kb = await page.keybarState();
  const sb = await page.sendBlockState();
  const hasAll = ["esc", "tab", "ctrl", "alt", "enter", "left", "up", "down", "right", "palette", "paste"]
    .every((k) => Array.isArray(kb.keys[k]));
  ok("grid key bar (mr.keybar=always): no HTML #keybar, 3-row keys (☰ far left .. Paste far right) + inert margins, 6x3 Send block muted when empty",
    !kb.hasHtml && kb.visible && kb.aboveComposer && hasAll && kb.submit === null &&
    kb.heightRows === 3 && kb.heightPx >= 48 && kb.topMarginBlank && kb.botMarginBlank &&
    kb.cols.palette < kb.cols.esc && kb.cols.right < kb.cols.paste &&
    sb.visible && sb.widthCells === 6 && sb.heightRows === 3 && sb.enabled === false && fits(g),
    `${sizeNote(g)}, row=${kb.row}/${kb.rows}(${kb.heightRows}r/${Math.round(kb.heightPx)}px), paste=${kb.paste?.label}, sendBlock=${sb.widthCells}x${sb.heightRows}/${sb.enabled}`);

  // Record pointerdown defaultPrevented on #term for key-bar clicks.
  await page.eval(`(() => {
    window.__kbDown = [];
    document.getElementById('term').addEventListener('pointerdown', (e) => {
      window.__kbDown.push(e.defaultPrevented);
    });
    return true;
  })()`);

  // ☰ opens the command palette (ShellCommand::Palette), keeping the key bar directly
  // above "3 Message" with Run enabled and the composer's bottom border intact; Esc closes it.
  await page.pressBar("palette");
  const openedPalette = await page.waitText("Command palette");
  await sleep(60);
  const palKb = await page.keybarState();
  const palBottomBorder = await page.eval(`(() => {
    const g = ${GRID}; if (!g || g.children.length < 2) return "";
    const row = g.children[g.children.length - 2];
    return [...row.children].map(s => s.textContent || " ").join("");
  })()`);
  const activeAfterBar = await page.eval("document.activeElement?.tagName ?? ''");
  const preventedPalette = await page.eval("window.__kbDown.at(-1) === true");
  ok("grid key bar ☰ opens command palette via pointerdown preventDefault and keeps bar above 3 Message",
    openedPalette && preventedPalette && activeAfterBar !== "BUTTON" &&
    palKb.visible && palKb.aboveComposer && palKb.heightRows === 3 &&
    palBottomBorder.includes("╰") && palBottomBorder.includes("╯") &&
    palKb.paste?.label === "Paste" && palKb.pasteGap >= 2 && palKb.submit === null,
    `prevented=${preventedPalette}, row=${palKb.row}/${palKb.rows}, aboveComposer=${palKb.aboveComposer}, paste=${palKb.paste?.label}, gap=${palKb.pasteGap}`);
  await page.pressBar("esc");
  ok("grid key bar Esc closes the command palette", await page.waitGone("Command palette"));

  // Latched Ctrl + physical 'p' opens palette and clears the latch; next 'p' types plain 'p'.
  await page.pressBar("ctrl");
  await sleep(60);
  const ctrlLatched = await page.keybarState();
  await page.screenshot("6c-keybar.png");
  await page.key("p", "KeyP", 80, 0, "p");
  const paletteFromLatch = await page.waitText("Command palette");
  await sleep(60);
  const ctrlAfter = await page.keybarState();
  for (const [ch, code, keyCode] of [["p", "KeyP", 80], ["x", "KeyX", 88], ["q", "KeyQ", 81]]) {
    await page.key(ch, code, keyCode, 0, ch);
  }
  const plainTyped = await page.waitText("pxq", 5000);
  ok("latched Ctrl + p opens palette, clears latch, and next p types plainly",
    ctrlLatched.ctrl?.state === "latched" && paletteFromLatch &&
    ctrlAfter.ctrl?.state === "off" && plainTyped,
    `before=${ctrlLatched.ctrl?.state}, after=${ctrlAfter.ctrl?.state}`);
  await page.pressBar("esc");
  await page.waitGone("Command palette");

  // Task 160 item 2 (Termux-style latch/lock): tap toggles Off <-> Latched (never locks),
  // long-press (>= 450 ms) locks across keys with a toast, and a tap releases it.
  const headerBefore = (await page.text()).split("\n")[0];
  await page.pressBar("ctrl");
  await sleep(60);
  const ctrlTap1 = await page.keybarState();
  await page.pressBar("ctrl");
  await sleep(60);
  const ctrlTap2 = await page.keybarState();
  await page.holdBar("ctrl", 550);
  await sleep(60);
  const ctrlLocked = await page.keybarState();
  const ctrlLockToast = await page.waitText("Ctrl is locked: tap Ctrl to release", 3000);
  await page.pressBar("down");
  const switchedRoom = await page.waitFor((t) => t.split("\n")[0] !== headerBefore, "room switched by locked Ctrl-Down", 5000);
  await sleep(60);
  const stillLocked = await page.keybarState();
  await page.pressBar("ctrl");
  await sleep(60);
  const ctrlReleased = await page.keybarState();
  ok("Ctrl tap toggles Off <-> Latched, long-press (>= 450 ms) locks with toast across bar ↓, and tap releases",
    ctrlTap1.ctrl?.state === "latched" && ctrlTap2.ctrl?.state === "off" &&
    ctrlLocked.ctrl?.state === "locked" && ctrlLockToast && switchedRoom &&
    stillLocked.ctrl?.state === "locked" && ctrlReleased.ctrl?.state === "off" &&
    ctrlTap1.ctrl?.bg !== ctrlLocked.ctrl?.bg,
    `${ctrlTap1.ctrl?.state} -> ${ctrlTap2.ctrl?.state} -> hold=${ctrlLocked.ctrl?.state}(toast=${ctrlLockToast}) -> ${stillLocked.ctrl?.state} -> ${ctrlReleased.ctrl?.state}`);

  // Latched Alt + bar ← sends Alt-Left (focuses Sidebar) and clears the latch.
  await page.pressBar("alt");
  await sleep(60);
  const altLatched = await page.keybarState();
  await page.pressBar("left");
  await sleep(60);
  const altAfter = await page.keybarState();
  for (const [ch, code, keyCode] of [["r", "KeyR", 82], ["u", "KeyU", 85], ["s", "KeyS", 83], ["t", "KeyT", 84]]) {
    await page.key(ch, code, keyCode, 0, ch);
  }
  const sidebarFocused = await page.waitFor((t) => t.includes("rust") && !t.includes("off-topic"), "Alt-Left focused sidebar filter", 5000);
  ok("latched Alt + bar ← sends Alt-Left (focuses sidebar) and clears latch",
    altLatched.alt?.state === "latched" && altAfter.alt?.state === "off" && sidebarFocused,
    `before=${altLatched.alt?.state}, after=${altAfter.alt?.state}`);
  await page.pressBar("esc");
  await page.waitText("off-topic");
  // Tab from Sidebar cycles focus cleanly (bar Tab reaches the app). Wait a frame between
  // taps because Sidebar -> Timeline hides the left-side Paste key and shifts Tab left.
  await page.pressBar("tab");
  await sleep(60);
  await page.pressBar("tab");
  await sleep(60);
  for (const [ch, code, keyCode] of [
    ["t", "KeyT", 84], ["a", "KeyA", 65], ["b", "KeyB", 66],
    ["-", "Minus", 189], ["o", "KeyO", 79], ["k", "KeyK", 75],
  ]) {
    await page.key(ch, code, keyCode, 0, ch);
  }
  ok("grid key bar Tab cycles focus back to composer", await page.waitText("tab-ok", 5000));
}

if (part("viewport")) {
  // Phone-sized coarse pointer page: engine-drawn key bar directly above "3 Message",
  // invisible overlay #field taking 0 px flex height, and visualViewport shrinking keeps
  // key bar, composer, and status line in view.
  const page = await Page.open("viewport", null, 390, 844);
  await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await page.size(390, 844, true);
  await page.navigate(demoUrl);
  await page.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on phone");
  const full = await page.waitGeometry((x) => x.rows > 25 && fits(x));
  const coarse = await page.eval("window.matchMedia('(pointer: coarse)').matches");
  const kbAuto = await page.keybarState();
  const fldAuto = await page.fieldState();
  ok("coarse pointer draws grid key bar above 3 Message with invisible overlay #field (0 px flex height)",
    coarse === true && !kbAuto.hasHtml && kbAuto.visible === true && kbAuto.aboveComposer &&
    fldAuto.visible === true && fldAuto.overlay === true && fldAuto.opacity === "1" &&
    Math.abs(full.term.bottom - full.bodyBottom) < 1.5 && fits(full),
    `coarse=${coarse}, ${sizeNote(full)}, keybarRow=${kbAuto.row}, opacity=${fldAuto.opacity}`);

  // Type a marker in the composer so we can verify the composer stays visible when shrunk.
  for (const [ch, code, keyCode] of [
    ["s", "KeyS", 83], ["t", "KeyT", 84], ["a", "KeyA", 65], ["y", "KeyY", 89],
    ["-", "Minus", 189], ["v", "KeyV", 86], ["i", "KeyI", 73], ["s", "KeyS", 83],
  ]) {
    await page.key(ch, code, keyCode, 0, ch);
  }
  const hasDraft = await page.waitText("stay-vis", 5000);

  // Helper: compare two DOM rects within tolerance (px).
  const rectErr = (a, b) => !a || !b ? 999 : Math.max(
    Math.abs(a.left - b.left), Math.abs(a.top - b.top),
    Math.abs(a.right - b.right), Math.abs(a.bottom - b.bottom),
  );
  const composerCellsRect = (p) => p.eval(`(() => {
    const g = ${GRID}; if (!g) return null;
    const rows = [...g.children];
    const rTop = rows.findIndex(r => [...r.children].map(s => s.textContent || ' ').join('').includes('3 Message'));
    if (rTop < 0) return null;
    let rBot = -1;
    for (let i = rTop + 1; i < rows.length; i++) {
      if ((rows[i].children[0]?.textContent || '') === '╰') { rBot = i; break; }
    }
    if (rBot <= rTop + 1) return null;
    const firstRow = [...rows[rTop + 1].children];
    const attachCol = firstRow.findIndex(s => (s.textContent || '').includes('📎'));
    const leftCol = 2;
    const rightCol = attachCol > leftCol ? attachCol - 1 : firstRow.length - 2;
    const tl = rows[rTop + 1].children[leftCol].getBoundingClientRect();
    const br = rows[rBot - 1].children[rightCol - 1].getBoundingClientRect();
    return { left: tl.left, top: tl.top, right: br.right, bottom: br.bottom, width: br.right - tl.left, height: br.bottom - tl.top };
  })()`);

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
  const vvKb = await page.keybarState();
  const vvOverlay = (await page.fieldState()).rect;
  const vvCells = await composerCellsRect(page);
  const vvErr = rectErr(vvOverlay, vvCells);
  const composerStillVisible = hasDraft && (await page.text()).includes("stay-vis");
  const bottomFits = Math.abs(vvShrunk.term.bottom - 452) < 1.5;
  ok("visualViewport shrink (no window resize) reduces rows and keeps grid key bar, overlay & composer aligned",
    vvShrunk.rows < full.rows && fits(vvShrunk) && bottomFits && vvKb.visible && vvKb.aboveComposer &&
    composerStillVisible && vvProps.h === "440px" && vvProps.top === "12px" && vvErr < 1.5,
    `${sizeNote(full)} -> ${sizeNote(vvShrunk)}, vv=${vvProps.h}@${vvProps.top}, overlayErr=${vvErr.toFixed(2)}px`);

  // Pure visualViewport offsetTop scroll (no width/height change, no resize event): overlay
  // must shift atomically with #term and stay aligned over the composer cells (M3).
  await page.eval(`(() => {
    window.__vv.offsetTop = 48;
    window.visualViewport.dispatchEvent(new Event("scroll"));
    return true;
  })()`);
  await sleep(60);
  const scrolledOverlay = (await page.fieldState()).rect;
  const scrolledCells = await composerCellsRect(page);
  const scrollErr = rectErr(scrolledOverlay, scrolledCells);
  const movedBy36 = scrolledOverlay && vvOverlay && Math.abs((scrolledOverlay.top - vvOverlay.top) - 36) < 1.5;

  // Clean 0-offset shrunk visual viewport screenshot (simulating soft keyboard below y=440).
  await page.eval(`(() => {
    window.__vv.offsetTop = 0;
    window.visualViewport.dispatchEvent(new Event("scroll"));
    return true;
  })()`);
  await sleep(150);
  const zeroOverlay = (await page.fieldState()).rect;
  const zeroCells = await composerCellsRect(page);
  const zeroErr = rectErr(zeroOverlay, zeroCells);
  ok("visualViewport offsetTop scroll keeps overlay rect aligned with focused cells without resize",
    movedBy36 && scrollErr < 1.5 && zeroErr < 1.5,
    `deltaTop=${scrolledOverlay && vvOverlay ? (scrolledOverlay.top - vvOverlay.top).toFixed(1) : "-"}, err48=${scrollErr.toFixed(2)}px, err0=${zeroErr.toFixed(2)}px`);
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

  // Task 268: iOS standalone web apps sometimes end a keyboard's dismissal without a last
  // visualViewport resize, which left --vv-height short (a blank band the keyboard's height
  // under the grid) until some other event. The shell's beat finds the full height on its
  // own; while the viewport is steady it writes no --vv-* property at all.
  await page.eval(`(() => {
    window.__vvWrites = 0;
    const setProperty = CSSStyleDeclaration.prototype.setProperty;
    CSSStyleDeclaration.prototype.setProperty = function (name, ...rest) {
      if (String(name).startsWith("--vv-")) window.__vvWrites++;
      return setProperty.call(this, name, ...rest);
    };
    Object.assign(window.__vv, { width: 390, height: 440, offsetTop: 0, offsetLeft: 0, scale: 1 });
    window.visualViewport.dispatchEvent(new Event("resize"));
    return true;
  })()`);
  const kbUp = await page.waitGeometry((x) => x.rows > 0 && x.rows < full.rows - 10 && fits(x));
  await sleep(300);
  const writesSteady0 = await page.eval("window.__vvWrites");
  await sleep(1200);
  const steadyWrites = (await page.eval("window.__vvWrites")) - writesSteady0;
  // The keyboard goes away, and no event says so.
  await page.eval("(() => { window.__vv.height = 844; return true; })()");
  const kbGone = await page.waitGeometry((x) => x.rows === full.rows && fits(x), 3000);
  const kbGoneProps = await page.eval(`(() => {
    const s = document.documentElement.style;
    return { h: s.getPropertyValue('--vv-height'), writes: window.__vvWrites };
  })()`);
  ok("a visualViewport that grows back with no event (iOS keyboard gone without a last resize) is pinned again by the beat; a steady one gets no --vv-* writes",
    kbUp.rows < full.rows - 10 && steadyWrites === 0 && kbGone.rows === full.rows && fits(kbGone) &&
    kbGoneProps.h === "844px" && kbGoneProps.writes > writesSteady0,
    `${sizeNote(kbUp)} -> ${sizeNote(kbGone)}, steadyWrites=${steadyWrites}, --vv-height=${JSON.stringify(kbGoneProps.h)}`);

  // Restore native visualViewport properties and verify real CDP device metrics shrink too.
  await page.eval(`(() => {
    for (const prop of ["width", "height", "offsetTop", "offsetLeft", "scale"]) {
      delete window.visualViewport[prop];
    }
    return true;
  })()`);
  await page.size(390, 460, true);
  const cdpShrunk = await page.waitGeometry((x) => x.rows > 0 && x.rows < full.rows - 10 && fits(x));
  const cdpKb = await page.keybarState();
  const cdpComposer = (await page.text()).includes("stay-vis");
  const cdpOverlay = (await page.fieldState()).rect;
  const cdpCells = await composerCellsRect(page);
  const cdpErr = rectErr(cdpOverlay, cdpCells);
  ok("CDP device metrics shrink reduces rows and keeps grid key bar, overlay & composer aligned",
    cdpShrunk.rows < full.rows && fits(cdpShrunk) && cdpComposer && cdpKb.visible && cdpKb.aboveComposer &&
    Math.abs(cdpShrunk.term.bottom - 460) < 1.5 && cdpErr < 1.5,
    `${sizeNote(full)} -> ${sizeNote(cdpShrunk)}, overlayErr=${cdpErr.toFixed(2)}px`);

  // Narrow phone (360x640, ~39 cols): ☰ on left, ↵ and the arrows 2x3, Pst flush right, 6x3 Send block.
  await page.size(360, 640, true);
  const narrowG = await page.waitGeometry((x) => x.columns <= 40 && x.columns >= 36 && fits(x));
  await sleep(80);
  const narrowKb = await page.keybarState();
  const narrowSb = await page.sendBlockState();
  const narrowAll = ["palette", "esc", "tab", "ctrl", "alt", "enter", "left", "up", "down", "right", "paste"]
    .every((k) => Array.isArray(narrowKb.keys[k]));
  ok("narrow phone (36-40 cols) keeps all 11 3-row keys (☰ left .. ↵ ← ↑ ↓ → .. Pst right) with spaced tiles and 6x3 Send block beside 3 Message",
    narrowG.columns >= 36 && narrowG.columns <= 40 && narrowKb.visible && narrowKb.aboveComposer &&
    narrowKb.heightRows === 3 && narrowKb.topMarginBlank && narrowKb.botMarginBlank &&
    narrowAll && (narrowKb.paste?.label === "Pst" || narrowKb.paste?.label === "Paste") &&
    narrowKb.cols.palette < narrowKb.cols.esc && narrowKb.cols.right < narrowKb.cols.paste &&
    narrowKb.arrowWidths.every((w) => w >= 2) && narrowKb.arrowGaps.every((g) => g >= 1) &&
    narrowKb.enterWidth === narrowKb.arrowWidths[0] && narrowKb.submit === null &&
    narrowSb.visible && narrowSb.widthCells === 6 && narrowSb.heightRows === 3,
    `${sizeNote(narrowG)}, line=${JSON.stringify(narrowKb.line)}, arrows=${JSON.stringify(narrowKb.arrowWidths)}/${JSON.stringify(narrowKb.arrowGaps)}, sendBlock=${narrowSb.widthCells}x${narrowSb.heightRows}`);
}

// --- 2d. Invisible phone overlay field & mr.text_field=always (Task 129 / step 15) ---

if (part("field")) {
  // Desktop fine pointer hides #field by default; mr.text_field = "always" restores step 15's
  // visible 52 px row + Send button (greyed while empty, enabled once typed).
  const desk = await Page.open("field-desk", demoUrl, 900, 600);
  await desk.waitText("Rooms");
  const deskDefault = await desk.fieldState();
  const deskSendBlock = await desk.sendBlockState();
  ok("desktop fine pointer hides #field and phone Send block by default",
    deskDefault.visible === false && deskDefault.height === 0 && deskSendBlock.visible === false &&
    deskDefault.mountedCount === 0 && deskDefault.sec === null && deskDefault.passwordCount === 0,
    `visible=${deskDefault.visible}, sendBlock=${deskSendBlock.visible}, mounted=${deskDefault.mountedCount}, pw=${deskDefault.passwordCount}`);

  await desk.eval("localStorage.setItem('mr.text_field', 'always')");
  await desk.navigate(demoUrl);
  await desk.waitText("Rooms");
  const deskAlwaysG = await desk.waitGeometry((x) => x.rows > 0 && x.field !== null && !x.field.overlay && fits(x));
  const deskAlways = await desk.fieldState();
  await desk.eval("document.getElementById('field-text').focus()");
  await desk.cmd("Input.insertText", { text: "bar-check" });
  await desk.waitText("bar-check", 5000);
  const deskTyped = await desk.fieldState();
  await desk.screenshot("6f-field-always-bar.png");
  ok("mr.text_field=always restores visible 52 px #field bar with 16 px font and Send disabled until non-empty",
    deskAlways.visible && !deskAlways.overlay && Math.abs(deskAlways.height - 52) < 0.5 &&
    deskAlways.ta?.fontSize === "16px" && deskAlways.send?.text === "Send" &&
    deskAlways.send?.visible === true && deskAlways.send?.disabled === true &&
    deskTyped.send?.disabled === false && fits(deskAlwaysG),
    `${sizeNote(deskAlwaysG)}, h=${deskAlways.height}px, emptyDisabled=${deskAlways.send?.disabled}, typedDisabled=${deskTyped.send?.disabled}`);
  // Restored S4 case: clicking timeline blurs Composer, then clicking #field-text directly
  // focuses it and activates Composer again.
  await desk.click(deskAlwaysG.term.left + deskAlwaysG.columns * 0.6 * deskAlwaysG.cellW,
    deskAlwaysG.term.top + deskAlwaysG.rows * 0.4 * deskAlwaysG.cellH);
  await sleep(80);
  const deskBlurred = await desk.fieldState();
  const fieldTextPt = await desk.eval(`(() => {
    const r = document.getElementById('field-text').getBoundingClientRect();
    return [r.left + r.width / 2, r.top + r.height / 2];
  })()`);
  await desk.click(fieldTextPt[0], fieldTextPt[1]);
  await sleep(80);
  const deskDirect = await desk.fieldState();
  const deskDirectCur = await desk.gridCursor();
  ok("tapping #field-text directly (mr.text_field=always) focuses it and activates Composer",
    deskBlurred.activeId !== "field-text" && deskDirect.activeId === "field-text" && deskDirectCur?.count === 1,
    `blurred=${deskBlurred.activeId || "-"}, direct=${deskDirect.activeId || "-"}, cur=${deskDirectCur?.count}`);
  await desk.close();

  // M1: phone with mr.keybar=never falls back to visible 52 px Bar with Send button so
  // Send stays reachable while soft-keyboard Enter inserts line breaks.
  const noKbPhone = await Page.open("field-phone-nokb", null, 390, 844);
  await noKbPhone.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await noKbPhone.size(390, 844, true);
  await noKbPhone.navigate(pageUrl);
  await noKbPhone.eval("localStorage.setItem('mr.keybar', 'never')");
  await noKbPhone.navigate(demoUrl);
  await noKbPhone.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on phone with mr.keybar=never");
  const noKbG = await noKbPhone.waitGeometry((x) => x.rows > 20 && x.field !== null && !x.field.overlay && fits(x));
  const noKbState = await noKbPhone.fieldState();
  const noKbBar = await noKbPhone.keybarState();
  const noKbTaPt = await noKbPhone.eval(`(() => {
    const r = document.getElementById('field-text').getBoundingClientRect();
    return [r.left + r.width / 2, r.top + r.height / 2];
  })()`);
  await noKbPhone.tap(noKbTaPt[0], noKbTaPt[1], 30);
  await noKbPhone.cmd("Input.insertText", { text: "nokb-send" });
  await noKbPhone.waitText("nokb-send", 5000);
  await noKbPhone.pressSend(31);
  await sleep(120);
  const noKbAfter = await noKbPhone.fieldState();
  ok("phone with mr.keybar=never falls back to visible #field bar with working Send button",
    !noKbBar.visible && noKbState.visible && !noKbState.overlay &&
    Math.abs(noKbState.height - 52) < 0.5 && noKbState.send?.visible === true &&
    noKbAfter.ta?.value === "" && fits(noKbG),
    `kbVisible=${noKbBar.visible}, overlay=${noKbState.overlay}, h=${noKbState.height}px, afterLen=${noKbAfter.ta?.value?.length}`);
  await noKbPhone.close();

  // Phone coarse pointer: invisible overlay #field over focused text cells, engine-drawn
  // key bar directly above "3 Message", composition text live in grid, key bar Send submits
  // while keeping focus, paste works via native overlay AND composer context menu.
  const phone = await Page.open("field-phone", null, 390, 844);
  await phone.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await phone.size(390, 844, true);
  await phone.navigate(demoUrl);
  await phone.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on phone");
  const g = await phone.waitGeometry((x) => x.rows > 25 && fits(x));
  const initial = await phone.fieldState();
  const initialKb = await phone.keybarState();
  const initialSb = await phone.sendBlockState();
  ok("phone uses invisible overlay #field (opacity 1, 16 px, no unsolicited focus), 3-row key bar (☰ left .. Pst right) with inert margins, and muted 6x3 Send block",
    initial.visible && initial.overlay && initial.opacity === "1" && initial.pointerEvents === "none" &&
    initial.ta?.fontSize === "16px" && initial.ta?.enterHint === "enter" &&
    initial.activeId !== "field-text" && initial.send?.visible === false &&
    initialKb.visible && initialKb.aboveComposer && initialKb.submit === null &&
    initialKb.heightRows === 3 && initialKb.heightPx >= 48 &&
    initialKb.topMarginBlank && initialKb.botMarginBlank &&
    initialKb.cols.palette < initialKb.cols.esc && initialKb.cols.right < initialKb.cols.paste &&
    initialSb.visible && initialSb.widthCells === 6 && initialSb.heightRows === 3 &&
    initialSb.heightPx >= 48 && initialSb.enabled === false,
    `active=${initial.activeId || "-"}, opacity=${initial.opacity}, pe=${initial.pointerEvents}, kb=${initialKb.heightRows}r/${Math.round(initialKb.heightPx)}px, sendBlock=${initialSb.widthCells}x${initialSb.heightRows}/${Math.round(initialSb.heightPx || 0)}px/${initialSb.enabled}`);

  // Tapping the inert margin rows above and below the key bar does nothing and keeps focus unchanged.
  const textBeforeMarginTap = await phone.text();
  if (initialKb.topMarginPt && initialKb.botMarginPt) {
    await phone.tap(initialKb.topMarginPt[0], initialKb.topMarginPt[1], 7);
    await sleep(60);
    await phone.tap(initialKb.botMarginPt[0], initialKb.botMarginPt[1], 8);
    await sleep(60);
  }
  const afterMarginTapField = await phone.fieldState();
  const textAfterMarginTap = await phone.text();
  ok("phone key bar 3.2b: tapping top and bottom inert margin rows does nothing and does not focus field",
    !!initialKb.topMarginPt && !!initialKb.botMarginPt &&
    afterMarginTapField.activeId !== "field-text" && textAfterMarginTap === textBeforeMarginTap,
    `active=${afterMarginTapField.activeId || "-"}, unchanged=${textAfterMarginTap === textBeforeMarginTap}`);

  // Tapping the empty (disabled) Send block does nothing and keeps focus unchanged.
  const textBeforeEmptyTap = await phone.text();
  await phone.pressSendBlock(9);
  await sleep(100);
  const afterEmptyTapField = await phone.fieldState();
  const textAfterEmptyTap = await phone.text();
  ok("phone Send block (Task 146): tapping when draft is empty does nothing and does not focus field",
    afterEmptyTapField.activeId !== "field-text" && textAfterEmptyTap === textBeforeEmptyTap,
    `active=${afterEmptyTapField.activeId || "-"}, unchanged=${textAfterEmptyTap === textBeforeEmptyTap}`);

  // Tap directly on the "3 Message" box in #term: focuses invisible #field-text synchronously,
  // enables pointer-events on overlay, and positions overlay directly over "3 Message" cells.
  const composerTitle = await phone.find("3 Message");
  const composerX = g.term.left + (g.columns * 0.5) * g.cellW;
  const composerY = composerTitle ? composerTitle[1] + g.cellH : g.term.top + (g.rows - 2.5) * g.cellH;
  await phone.tap(composerX, composerY, 10);
  await sleep(100);
  const afterTap = await phone.fieldState();
  const overComposer = afterTap.rect !== null && composerTitle !== null &&
    Math.abs(afterTap.rect.top - (composerTitle[1] + g.cellH / 2)) < g.cellH * 1.2 &&
    afterTap.rect.width >= g.cellW * 10;
  ok("touch tap on 3 Message synchronously focuses invisible #field-text positioned over the composer cells",
    afterTap.activeId === "field-text" && afterTap.overlayFocused === true &&
    afterTap.pointerEvents === "auto" && overComposer &&
    afterTap.mountedCount === 1 && afterTap.line === null && afterTap.sec === null && afterTap.passwordCount === 0,
    `active=${afterTap.activeId || "-"}, pe=${afterTap.pointerEvents}, rect=${JSON.stringify(afterTap.rect)}, mounted=${afterTap.mountedCount}, pw=${afterTap.passwordCount}`);

  // Type plain text via CDP Input.insertText, verify IME composition shows LIVE in grid
  // while composing, then commit and verify Send lights up and grid cursor shows.
  await phone.cmd("Input.insertText", { text: "hello " });
  await phone.cmd("Input.imeSetComposition", { text: "nihao", selectionStart: 5, selectionEnd: 5 });
  const composingInGrid = await phone.waitText("hello nihao", 3000);
  await phone.cmd("Input.insertText", { text: "你好" });
  const typedReachedEngine = await phone.waitFor((t) => /hello\s+你\s*好/.test(t), "hello 你好 in composer", 5000);
  const duringDraft = await phone.fieldState();
  const draftKb = await phone.keybarState();
  const draftSb = await phone.sendBlockState();
  const draftCur = await phone.gridCursor();
  ok("insertText and live IME composition show in the grid, with cursor and enabled phone Send block",
    composingInGrid && typedReachedEngine && duringDraft.ta?.value === "hello 你好" &&
    duringDraft.activeId === "field-text" && draftKb.submit === null &&
    (draftKb.paste?.label === "Pst" || draftKb.paste?.label === "Paste") &&
    draftSb.visible && draftSb.enabled === true && draftCur?.count === 1,
    `composing=${composingInGrid}, value=${JSON.stringify(duringDraft.ta?.value)}, sendEnabled=${draftSb.enabled}, paste=${draftKb.paste?.label}, cur=${draftCur?.count}`);
  await phone.screenshot("6e-field-phone.png");

  // Record pointerdown preventDefault on #term when tapping the phone Send block.
  await phone.eval(`(() => {
    window.__termDown = [];
    document.getElementById('term').addEventListener('pointerdown', (e) => {
      window.__termDown.push(e.defaultPrevented);
    });
    return true;
  })()`);

  // Tapping the phone Send block submits the message, clears #field-text, keeps keyboard open,
  // and dims the Send block again.
  await phone.pressSendBlock(11);
  await sleep(150);
  const afterSendOpen = await phone.fieldState();
  const afterSendSb = await phone.sendBlockState();
  const sendPrevented = await phone.eval("window.__termDown.at(-1) === true");
  const sentInTimeline = (await phone.text()).split("3 Message")[0].includes("hello");
  ok("phone Send block pointerdown preventDefault sends message, clears field, keeps keyboard open, dims block",
    sendPrevented && sentInTimeline && afterSendOpen.activeId === "field-text" && afterSendOpen.ta?.value === "" &&
    afterSendSb.visible && afterSendSb.enabled === false,
    `prevented=${sendPrevented}, sent=${sentInTimeline}, active=${afterSendOpen.activeId}, sendEnabled=${afterSendSb.enabled}`);

  // Soft-keyboard Enter in Composer inserts a line break instead of sending; grid key bar
  // arrows move .mr-cursor without blurring #field-text; grid Send submits the multi-line draft.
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
  await sleep(80);
  const pCur0 = await phone.gridCursor();
  await phone.pressBar("left", 19);
  await sleep(80);
  const pCurL = await phone.gridCursor();
  const focusAfterArrow = (await phone.fieldState()).activeId;
  await phone.pressBar("right", 20);
  await sleep(80);
  const pCurR = await phone.gridCursor();
  ok("phone composer: soft-keyboard Enter breaks line, grid keybar arrows move cursor and keep focus",
    softEnter.kdPrevented === false && softEnter.biPrevented === false &&
    hasTwoLines && multiDraft.ta?.value === "line-one\nline-two" &&
    focusAfterArrow === "field-text" &&
    pCur0?.count === 1 && pCurL?.count === 1 && pCurR?.count === 1 &&
    pCurL.x === pCur0.x - 1 && pCurR.x === pCur0.x,
    `kdPrev=${softEnter.kdPrevented}, biPrev=${softEnter.biPrevented}, focus=${focusAfterArrow}, cur=(${pCur0?.x}->${pCurL?.x}->${pCurR?.x})`);
  await phone.pressSendBlock(21);
  await sleep(150);

  // Task 142 Item 1: Android Gboard exact events on coarse pointer:
  // Letters arrive as keydown Unidentified / code "" / keyCode 229 + insertText;
  // Enter arrives as keydown Enter / code "Enter" / keyCode 13 (isComposing false).
  // Before any hardware letter is seen, Gboard's Enter MUST insert a new line (two lines
  // in composer, nothing sent).
  const sendGboardText = async (str) => {
    for (const ch of str) {
      await phone.cmd("Input.dispatchKeyEvent", {
        type: "rawKeyDown",
        key: "Unidentified",
        code: "",
        windowsVirtualKeyCode: 229,
        nativeVirtualKeyCode: 229,
      });
      await phone.cmd("Input.insertText", { text: ch });
      await phone.cmd("Input.dispatchKeyEvent", {
        type: "keyUp",
        key: "Unidentified",
        code: "",
        windowsVirtualKeyCode: 229,
        nativeVirtualKeyCode: 229,
      });
    }
  };
  await sendGboardText("gboard1");
  await phone.waitText("gboard1", 5000);
  await phone.cmd("Input.dispatchKeyEvent", {
    type: "keyDown",
    key: "Enter",
    code: "Enter",
    windowsVirtualKeyCode: 13,
    nativeVirtualKeyCode: 13,
    text: "\r",
    unmodifiedText: "\r",
  });
  await phone.cmd("Input.dispatchKeyEvent", {
    type: "keyUp",
    key: "Enter",
    code: "Enter",
    windowsVirtualKeyCode: 13,
    nativeVirtualKeyCode: 13,
  });
  await sendGboardText("gboard2");
  await sleep(150);
  const gboardField = await phone.fieldState();
  const gboardText = await phone.text();
  const gboardInTimeline = gboardText.split("3 Message")[0].includes("gboard1");
  ok("phone composer (Task 142): Gboard Unidentified/229 letters + Enter (code=Enter, keyCode=13) inserts new line and sends nothing",
    gboardField.ta?.value === "gboard1\ngboard2" &&
    gboardText.includes("gboard1") && gboardText.includes("gboard2") &&
    !gboardInTimeline && gboardField.activeId === "field-text",
    `val=${JSON.stringify(gboardField.ta?.value)}, sent=${gboardInTimeline}, active=${gboardField.activeId}`);
  await phone.pressSendBlock(21);
  await sleep(150);

  // Task 142 Item 1: Once a physical hardware printable key (length 1, keyCode != 229) is
  // seen on the field, hardware Enter (code=Enter) in Composer sends immediately.
  await phone.type("hw-enter-msg");
  await phone.waitText("hw-enter-msg", 5000);
  await phone.key("Enter", "Enter", 13);
  await sleep(150);
  const afterHwEnter = await phone.fieldState();
  const hwSent = (await phone.text()).split("3 Message")[0].includes("hw-enter-msg");
  ok("phone composer (Task 142): hardware printable letter followed by Enter (code=Enter) sends and clears field",
    afterHwEnter.ta?.value === "" && afterHwEnter.activeId === "field-text" && hwSent,
    `len=${afterHwEnter.ta?.value?.length}, active=${afterHwEnter.activeId}, sent=${hwSent}`);

  // L1: focused overlay <textarea> keeps computed font-size >= 16px against iOS zoom while
  // matching grid cell advance and line height so a tap on line 2+ lands on the exact same
  // character as the engine's own click mapping.
  await phone.cmd("Input.insertText", { text: "abcdefghijkl\n0123456789xy" });
  await phone.waitText("0123456789xy", 5000);
  await sleep(100);
  const line2Cell = await phone.eval(`(() => {
    const g = ${GRID}; if (!g) return null;
    for (const row of g.children) {
      const cells = [...row.children];
      const line = cells.map(s => s.textContent || ' ').join('');
      const idx = line.indexOf('0123456789xy');
      if (idx >= 0) {
        const r = cells[idx + 5].getBoundingClientRect(); // '5' -> byte offset 13 + 5 = 18
        return { x: r.left + r.width * 0.2, y: r.top + r.height * 0.5 };
      }
    }
    return null;
  })()`);
  let overlaySel = -1;
  let engineSel = -1;
  const overlayFont = (await phone.fieldState()).ta?.fontSize;
  if (line2Cell) {
    // 1. Tap on line 2 while #field-text is focused (pointer-events: auto -> native textarea hit-test).
    await phone.tap(line2Cell.x, line2Cell.y, 31);
    await sleep(100);
    overlaySel = await phone.eval("document.getElementById('field-text').selectionStart");
    // 2. Blur by tapping timeline (pointer-events: none), then tap exact same cell on #term
    //    so the engine's own click mapping places the cursor and syncs #field-text.
    await phone.tap(g.term.left + g.columns * 0.5 * g.cellW, g.term.top + g.rows * 0.3 * g.cellH, 32);
    await sleep(100);
    await phone.tap(line2Cell.x, line2Cell.y, 33);
    await sleep(100);
    engineSel = await phone.eval("document.getElementById('field-text').selectionStart");
  }
  ok("focused overlay tap on line 2+ lands on same character as engine click mapping (font-size 16px)",
    overlayFont === "16px" && overlaySel === 18 && engineSel === 18,
    `font=${overlayFont}, overlayCaret=${overlaySel}, engineCaret=${engineSel}`);
  await phone.eval("document.getElementById('field-text').select(); true");
  await phone.key("Backspace", "Backspace", 8);
  await phone.waitGone("0123456789xy", 5000);

  // L6: a touch swipe starting on a grid key-bar cell (e.g. ↑) stays a swipe and does NOT
  // press ↑ (which on an empty focused composer would jump focus to Timeline and blur #field-text).
  const kbBeforeSwipe = await phone.keybarState();
  const upPt = kbBeforeSwipe.keys.up;
  const textBeforeKbSwipe = await phone.text();
  if (upPt) {
    await phone.swipe(upPt[0], upPt[1], Math.max(g.term.top + 40, upPt[1] - g.cellH * 8), 10, 34);
    await sleep(100);
  }
  const activeAfterKbSwipe = (await phone.fieldState()).activeId;
  const scrolledOrKeptFocus = activeAfterKbSwipe === "field-text";
  ok("touch swipe starting on grid key-bar ↑ stays a swipe and does not fire ↑",
    !!upPt && scrolledOrKeptFocus && (await phone.text()) !== undefined,
    `active=${activeAfterKbSwipe || "-"}, changed=${(await phone.text()) !== textBeforeKbSwipe}`);

  // S1: real ClipboardEvent("paste", { clipboardData }) through focused overlay #field-text
  // is left to the native field (defaultPrevented === false), and a real Chromium paste command
  // delivers clipboard text into the engine composer. (The OS Paste callout UI itself is not
  // testable headless.)
  const syntheticPaste = await phone.eval(`(() => {
    const ta = document.getElementById('field-text');
    ta.focus();
    const dt = new DataTransfer();
    dt.setData('text/plain', 'native-overlay-paste');
    const ev = new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true });
    ta.dispatchEvent(ev);
    return { defaultPrevented: ev.defaultPrevented };
  })()`);
  // Seed the browser clipboard cleanly via native Ctrl-C inside #field-text (where Ctrl-C is
  // FieldKeyAction::Native), clear #field-text, then paste via CDP native paste command so
  // Chromium fires a real trusted ClipboardEvent("paste") + native input into the engine.
  await phone.cmd("Input.insertText", { text: "native-overlay-paste" });
  await phone.waitText("native-overlay-paste", 5000);
  await phone.eval("document.getElementById('field-text').select(); true");
  await phone.cmd("Input.dispatchKeyEvent", {
    type: "rawKeyDown", key: "c", code: "KeyC", windowsVirtualKeyCode: 67, modifiers: 2, commands: ["copy"],
  });
  await phone.cmd("Input.dispatchKeyEvent", { type: "keyUp", key: "c", code: "KeyC", windowsVirtualKeyCode: 67, modifiers: 2 });
  await phone.key("Backspace", "Backspace", 8);
  await phone.waitGone("native-overlay-paste", 5000);
  await phone.eval(`(() => {
    const ta = document.getElementById('field-text');
    ta.focus();
    window.__nativePasteEvents = 0;
    ta.addEventListener('paste', (e) => {
      if (e.clipboardData?.getData('text/plain') === 'native-overlay-paste' && !e.defaultPrevented) {
        window.__nativePasteEvents++;
      }
    }, { once: true });
    return true;
  })()`);
  await phone.cmd("Input.dispatchKeyEvent", {
    type: "rawKeyDown", key: "v", code: "KeyV", windowsVirtualKeyCode: 86, modifiers: 2, commands: ["paste"],
  });
  await phone.cmd("Input.dispatchKeyEvent", { type: "keyUp", key: "v", code: "KeyV", windowsVirtualKeyCode: 86, modifiers: 2 });
  const nativeOverlayPasted = await phone.waitText("native-overlay-paste", 5000);
  const nativePasteCount = await phone.eval("window.__nativePasteEvents");
  await phone.eval("document.getElementById('field-text').select(); true");
  await phone.key("Backspace", "Backspace", 8);
  await phone.waitGone("native-overlay-paste", 5000);

  // Key-bar Ctrl latch joined with soft-keyboard beforeinput("P") -> opens Command palette,
  // moves key bar directly above status line with "Run" enabled, clears Ctrl latch.
  await phone.pressBar("ctrl", 12);
  await sleep(60);
  const latchBefore = await phone.keybarState();
  const latchPrevented = await phone.eval(`(() => {
    const ta = document.getElementById('field-text');
    const ev = new InputEvent('beforeinput', { inputType: 'insertText', data: 'P', cancelable: true, bubbles: true });
    ta.dispatchEvent(ev);
    return ev.defaultPrevented;
  })()`);
  const paletteOpened = await phone.waitText("Command palette", 5000);
  await sleep(60);
  const paletteField = await phone.fieldState();
  const paletteCur = await phone.gridCursor();
  const paletteKb = await phone.keybarState();
  // S3: overlay rect over Command palette query cells matches exact focused cells.
  const paletteCells = await phone.eval(`(() => {
    const g = ${GRID}; if (!g) return null;
    for (const row of g.children) {
      const cells = [...row.children];
      const line = cells.map(s => s.textContent || ' ').join('');
      const q = line.indexOf('⌕');
      if (q >= 0) {
        const rBorder = line.indexOf('│', q);
        if (rBorder > q + 3) {
          const tl = cells[q + 2].getBoundingClientRect();
          const br = cells[rBorder - 2].getBoundingClientRect();
          return { left: tl.left, top: tl.top, right: br.right, bottom: br.bottom };
        }
      }
    }
    return null;
  })()`);
  const paletteRectErr = !paletteField.rect || !paletteCells ? 999 : Math.max(
    Math.abs(paletteField.rect.left - paletteCells.left),
    Math.abs(paletteField.rect.top - paletteCells.top),
    Math.abs(paletteField.rect.right - paletteCells.right),
    Math.abs(paletteField.rect.bottom - paletteCells.bottom),
  );
  // Unmatched palette query: Enter / insertLineBreak does nothing and stays in palette.
  await phone.cmd("Input.insertText", { text: "zzzz-none" });
  await sleep(80);
  await phone.eval(`(() => {
    const line = document.getElementById('field-line');
    line.dispatchEvent(new InputEvent('beforeinput', { inputType: 'insertLineBreak', cancelable: true, bubbles: true }));
    return true;
  })()`);
  await sleep(80);
  const stillInPalette = (await phone.text()).includes("Command palette");
  // Clear back to "help" -> beforeinput(insertLineBreak) runs Help.
  await phone.eval(`(() => {
    const line = document.getElementById('field-line');
    line.value = 'help';
    line.setSelectionRange(4, 4);
    line.dispatchEvent(new Event('input', { bubbles: true }));
    return true;
  })()`);
  await sleep(80);
  const lineBreakPrevented = await phone.eval(`(() => {
    const line = document.getElementById('field-line');
    const ev = new InputEvent('beforeinput', { inputType: 'insertLineBreak', cancelable: true, bubbles: true });
    line.dispatchEvent(ev);
    return ev.defaultPrevented;
  })()`);
  const helpFromPalette = await phone.waitText("This help", 5000);
  await sleep(60);
  const helpKb = await phone.keybarState();
  ok("beforeinput joins grid Ctrl latch: opens palette keeping key bar above 3 Message (overlay aligned), unmatched Enter stays in palette, Enter runs Help",
    latchBefore.ctrl?.state === "latched" && latchPrevented === true && paletteOpened &&
    paletteRectErr < 1.5 &&
    paletteField.activeId === "field-line" &&
    paletteField.mountedCount === 1 && paletteField.ta === null && paletteField.sec === null &&
    paletteField.line?.type === "search" && paletteField.line?.inputMode === "search" &&
    paletteField.line?.placeholder === "Find a command" && paletteField.line?.enterHint === "go" &&
    paletteKb.aboveComposer && paletteKb.heightRows === 3 &&
    (paletteKb.paste?.label === "Pst" || paletteKb.paste?.label === "Paste") &&
    paletteKb.paste?.enabled === true && paletteKb.pasteGap >= 1 &&
    paletteCur?.count === 1 && paletteKb.ctrl?.state === "off" &&
    stillInPalette &&
    lineBreakPrevented === true && helpFromPalette &&
    helpKb.visible && helpKb.aboveComposer &&
    helpKb.paste?.label === paletteKb.paste?.label && helpKb.paste?.enabled === false && helpKb.paste?.dimmed === true &&
    helpKb.cols.esc === paletteKb.cols.esc,
    `palRow=${paletteKb.row}/${paletteKb.rows}, aboveComposer=${paletteKb.aboveComposer}/${helpKb.aboveComposer}, palRectErr=${paletteRectErr.toFixed(2)}px, helpPaste=${helpKb.paste?.label}/${helpKb.paste?.enabled}, escCols=${paletteKb.cols.esc}/${helpKb.cols.esc}`);
  await phone.pressBar("esc", 13);
  await phone.waitGone("This help", 5000);

  // Task 142 Item 2: at shrunk phone height (390x446, soft keyboard up) with Command
  // palette AND Create-room dialog open, the key bar stays directly above "3 Message"
  // and the composer box keeps its bottom border row directly above the status line.
  await phone.cmd("Emulation.setDeviceMetricsOverride", {
    width: 390, height: 446, deviceScaleFactor: 2, mobile: true,
  });
  await sleep(150);
  const checkPopupLayout390x446 = async () => {
    const kb = await phone.keybarState();
    const borderInfo = await phone.eval(`(() => {
      const g = ${GRID}; if (!g || g.children.length < 4) return null;
      const rows = [...g.children].map((r) => [...r.children].map((s) => s.textContent || " ").join(""));
      const msgRow = rows.findIndex((t) => t.includes("3 Message"));
      const botRow = rows[rows.length - 2] || "";
      return { rows: rows.length, msgRow, botRow, hasBottomBorder: botRow.includes("╰") && botRow.includes("╯") };
    })()`);
    return { kb, borderInfo };
  };
  await phone.pressBar("palette", 26);
  const palShrunkOpen = await phone.waitText("Command palette", 5000);
  await sleep(80);
  const palShrunk = await checkPopupLayout390x446();
  ok("shrunk phone (390x446) with Command palette: key bar stays above 3 Message and box keeps bottom border",
    palShrunkOpen && palShrunk.kb.visible && palShrunk.kb.aboveComposer &&
    palShrunk.borderInfo?.msgRow === palShrunk.kb.composerRow &&
    palShrunk.borderInfo?.hasBottomBorder === true,
    `kbRow=${palShrunk.kb.row}/${palShrunk.kb.rows}, msgRow=${palShrunk.borderInfo?.msgRow}, composerRow=${palShrunk.kb.composerRow}, bot=${JSON.stringify(palShrunk.borderInfo?.botRow)}`);
  // From the Command palette, open Create-room dialog ("Create a room…").
  await phone.eval(`(() => {
    const line = document.getElementById('field-line');
    line.value = 'create a room';
    line.setSelectionRange(line.value.length, line.value.length);
    line.dispatchEvent(new Event('input', { bubbles: true }));
    return true;
  })()`);
  await phone.waitText("Create a room…", 5000);
  await phone.key("Enter", "Enter", 13);
  const createOpen = await phone.waitText("Create a room", 5000);
  await sleep(80);
  const createShrunk = await checkPopupLayout390x446();
  ok("shrunk phone (390x446) with Create-room dialog: key bar stays above 3 Message and box keeps bottom border",
    createOpen && createShrunk.kb.visible && createShrunk.kb.aboveComposer &&
    createShrunk.borderInfo?.msgRow === createShrunk.kb.composerRow &&
    createShrunk.borderInfo?.hasBottomBorder === true,
    `kbRow=${createShrunk.kb.row}/${createShrunk.kb.rows}, msgRow=${createShrunk.borderInfo?.msgRow}, composerRow=${createShrunk.kb.composerRow}, bot=${JSON.stringify(createShrunk.borderInfo?.botRow)}`);
  await phone.pressBar("esc", 28);
  await phone.waitGone("Create a room", 5000);
  // Restore phone viewport height for the remaining checks.
  await phone.cmd("Emulation.setDeviceMetricsOverride", {
    width: 390, height: 844, deviceScaleFactor: 2, mobile: true,
  });
  await sleep(150);

  // No-composer view (narrow Rooms list): Alt + ← moves to Rooms list and places 3-row key bar
  // above the status line with 1-row top margin (with Pst/Paste on right for the room filter, no Submit).
  await phone.pressBar("alt", 23);
  await sleep(40);
  await phone.pressBar("left", 24);
  const inRooms = await phone.waitText("1 Rooms", 5000);
  await sleep(60);
  const roomsKb = await phone.keybarState();
  await phone.screenshot("6c-phone-rooms-keybar.png");
  ok("no-composer view (narrow Rooms list) places 3-row grid key bar above status line with top margin",
    inRooms && roomsKb.visible && roomsKb.aboveStatus && !roomsKb.aboveComposer &&
    roomsKb.heightRows === 3 && roomsKb.topMarginBlank &&
    (roomsKb.paste?.label === "Pst" || roomsKb.paste?.label === "Paste") && roomsKb.submit === null,
    `row=${roomsKb.row}/${roomsKb.rows}(${roomsKb.heightRows}r), paste=${roomsKb.paste?.label}`);
  // Return to chat by pressing Enter on the selected room.
  await phone.key("Enter", "Enter", 13);
  await phone.waitText("3 Message", 5000);

  // Tapping timeline blurs #field-text (overlay pointer-events -> none) and hides cursor;
  // tapping Send block while closed sends a pending draft AND keeps keyboard closed.
  const composerTitle2 = await phone.find("3 Message");
  if (composerTitle2) {
    await phone.tap(composerX, composerTitle2[1] + g.cellH, 13);
    await sleep(100);
    await phone.cmd("Input.insertText", { text: "send-from-timeline" });
    await phone.waitText("send-from-timeline", 5000);
  }
  const msgX = g.term.left + g.columns * 0.5 * g.cellW;
  const msgY = g.term.top + g.rows * 0.35 * g.cellH;
  await phone.tap(msgX, msgY, 14);
  await sleep(150);
  const afterTimelineTap = await phone.fieldState();
  const timelineCur = await phone.gridCursor();
  const timelineKb = await phone.keybarState();
  await phone.screenshot("6h-phone-timeline-dimmed-paste.png");
  // Task 149 item 3: tapping dimmed Paste on Timeline focus is completely inert (no toast, no paste).
  const textBeforeDimPaste = await phone.text();
  if (timelineKb.keys?.paste) {
    await phone.tap(timelineKb.keys.paste[0], timelineKb.keys.paste[1], 141);
    await sleep(120);
  }
  const textAfterDimPaste = await phone.text();
  ok("phone Timeline focus (Task 149): Paste is dimmed and inert at identical column while ☰..→ stay put",
    (timelineKb.paste?.label === "Pst" || timelineKb.paste?.label === "Paste") &&
    timelineKb.paste?.enabled === false && timelineKb.paste?.dimmed === true &&
    timelineKb.cols.esc === draftKb.cols.esc && timelineKb.cols.palette === draftKb.cols.palette &&
    textAfterDimPaste === textBeforeDimPaste &&
    !textAfterDimPaste.includes("Paste cancelled") && !textAfterDimPaste.includes("clipboard"),
    `paste=${timelineKb.paste?.label}/${timelineKb.paste?.enabled}/${timelineKb.paste?.dimmed}, escCol=${timelineKb.cols.esc}/${draftKb.cols.esc}, unchanged=${textAfterDimPaste === textBeforeDimPaste}`);
  await phone.pressSendBlock(15);
  await sleep(150);
  const afterSendClosed = await phone.fieldState();
  const sentFromTimeline = (await phone.text()).split("3 Message")[0].includes("send-from-timeline");
  ok("tapping timeline blurs overlay #field-text (pointer-events none) and tapping Send block sends while keeping keyboard closed",
    afterTimelineTap.activeId !== "field-text" && afterTimelineTap.pointerEvents === "none" &&
    timelineCur?.count === 0 && sentFromTimeline && afterSendClosed.activeId !== "field-text",
    `timeline=${afterTimelineTap.activeId || "-"}, pe=${afterTimelineTap.pointerEvents}, cur=${timelineCur?.count}, sent=${sentFromTimeline}`);

  // Phone Paste path 2: composer long-press menu offers "Paste" -> navigator.clipboard.readText()
  // inside live user activation (S2), plus Task 149 item 5 empty "" clipboard toast.
  await phone.eval(`(() => {
    window.__clipReads = 0;
    window.__clipReadActive = null;
    window.__clipQueue = ["", "menu-paste-phone"];
    const clip = {
      readText: () => {
        window.__clipReads++;
        window.__clipReadActive = navigator.userActivation?.isActive ?? false;
        return Promise.resolve(window.__clipQueue.shift() ?? "");
      },
      writeText: () => Promise.resolve(),
    };
    Object.defineProperty(navigator, "clipboard", { configurable: true, get: () => clip });
    return true;
  })()`);
  const compBorder = await phone.find("3 Message");
  if (compBorder) {
    await phone.tap(composerX, compBorder[1] + g.cellH, 25);
    await sleep(100);
  }
  await phone.pressBar("paste", 251);
  const emptyClipToast = await phone.waitText("The clipboard is empty", 5000);
  if (compBorder) {
    // Long-press the right half of the composer top border (clear of focused #field-text's
    // touch-adjustment radius) to open the composer context menu.
    await phone.longPress(compBorder[0] + g.cellW * 28, compBorder[1], 600, 26);
  }
  const hasPasteMenu = await phone.waitText("Paste", 5000);
  const pasteMenuPt = hasPasteMenu ? await phone.find("Paste") : null;
  if (pasteMenuPt) {
    await phone.tap(pasteMenuPt[0], pasteMenuPt[1], 27);
  }
  const menuPasted = await phone.waitText("menu-paste-phone", 5000);
  const clipReads = await phone.eval("window.__clipReads");
  const clipReadActive = await phone.eval("window.__clipReadActive");
  ok("phone Paste works via focused overlay (real paste event), empty clipboard toast, AND composer menu Paste inside userActivation",
    syntheticPaste.defaultPrevented === false && nativePasteCount === 1 && nativeOverlayPasted &&
    emptyClipToast && hasPasteMenu && menuPasted && clipReads === 2 && clipReadActive === true,
    `synPrev=${syntheticPaste.defaultPrevented}, nativePaste=${nativePasteCount}/${nativeOverlayPasted}, emptyToast=${emptyClipToast}, menu=${hasPasteMenu}, pasted=${menuPasted}, reads=${clipReads}, active=${clipReadActive}`);

  // Task 160 item 2 (touch): Alt tap toggles Off <-> Latched (never locks), touch
  // long-press (>= 450 ms) locks with toast "Alt is locked: tap Alt to release" and
  // distinct inverted+underlined style, and a tap releases it.
  await phone.pressBar("alt", 271);
  await sleep(60);
  const phoneAltTap1 = await phone.keybarState();
  await phone.pressBar("alt", 272);
  await sleep(60);
  const phoneAltTap2 = await phone.keybarState();
  await phone.holdBar("alt", 550, 273);
  await sleep(80);
  const phoneAltLocked = await phone.keybarState();
  const altLockToast = await phone.waitText("Alt is locked: tap Alt to release", 3000);
  await phone.pressBar("alt", 274);
  await sleep(60);
  const phoneAltReleased = await phone.keybarState();
  ok("phone touch Alt: tap toggles Off <-> Latched, long-press (>= 450 ms) locks with toast, tap releases",
    phoneAltTap1.alt?.state === "latched" && phoneAltTap2.alt?.state === "off" &&
    phoneAltLocked.alt?.state === "locked" && altLockToast &&
    phoneAltReleased.alt?.state === "off" &&
    phoneAltTap1.alt?.bg !== phoneAltLocked.alt?.bg,
    `${phoneAltTap1.alt?.state} -> ${phoneAltTap2.alt?.state} -> hold=${phoneAltLocked.alt?.state}(toast=${altLockToast}) -> ${phoneAltReleased.alt?.state}`);

  // Task 160 item 3: first-tap Paste survives Chrome's clipboard permission prompt:
  // (a) readText resolves after 1.5 s with blur, visibilitychange (hidden->visible), and
  //     focus in between -> lands once in the composer;
  // (b) Android Chrome NotAllowedError ("Document is not focused") while unfocused with
  //     clipboard-read permission granted -> retries once on focus and lands on first tap.
  await phone.pressSendBlock(2745); // sends prior draft and leaves composer empty & focused
  await sleep(100);
  if (compBorder) {
    await phone.tap(composerX, compBorder[1] + g.cellH, 275);
    await sleep(80);
  }
  await phone.eval(`(() => {
    window.__origHidden = Object.getOwnPropertyDescriptor(Document.prototype, 'hidden');
    window.__origVis = Object.getOwnPropertyDescriptor(Document.prototype, 'visibilityState');
    window.__origHasFocus = Document.prototype.hasFocus;
    window.__origPerm = navigator.permissions;
    let fakeHidden = false;
    let fakeFocused = true;
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => fakeHidden });
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => fakeHidden ? 'hidden' : 'visible' });
    document.hasFocus = () => fakeFocused;
    window.__promptReads = 0;
    const clip = {
      readText: () => {
        window.__promptReads++;
        return new Promise((resolve) => {
          setTimeout(() => {
            fakeFocused = false;
            document.getElementById('field-text')?.blur();
            window.dispatchEvent(new Event('blur'));
            fakeHidden = true;
            document.dispatchEvent(new Event('visibilitychange'));
          }, 250);
          setTimeout(() => {
            fakeHidden = false;
            fakeFocused = true;
            document.dispatchEvent(new Event('visibilitychange'));
            window.dispatchEvent(new Event('focus'));
          }, 800);
          setTimeout(() => resolve('delayed-prompt-paste-1'), 1500);
        });
      },
      writeText: () => Promise.resolve(),
    };
    Object.defineProperty(navigator, 'clipboard', { configurable: true, get: () => clip });
    return true;
  })()`);
  await phone.pressBar("paste", 276);
  const delayedLanded = await phone.waitText("delayed-prompt-paste-1", 5000);
  await sleep(150);
  const delayedVal = await phone.eval("document.getElementById('field-text')?.value ?? ''");
  const delayedReads = await phone.eval("window.__promptReads");
  const delayedCount = delayedVal.split("delayed-prompt-paste-1").length - 1;
  ok("phone Paste (delayed 1.5 s across blur + visibilitychange + focus): lands once on first tap",
    delayedLanded && delayedCount === 1 && delayedReads === 1,
    `landed=${delayedLanded}, count=${delayedCount}, reads=${delayedReads}`);

  // (b) NotAllowedError while blurred right after Allow -> retries once when focus returns.
  await phone.pressSendBlock(2765);
  await sleep(100);
  if (compBorder) {
    await phone.tap(composerX, compBorder[1] + g.cellH, 277);
    await sleep(80);
  }
  await phone.eval(`(() => {
    let fakeFocused = true;
    document.hasFocus = () => fakeFocused;
    window.__retryReads = 0;
    Object.defineProperty(navigator, 'permissions', {
      configurable: true,
      get: () => ({ query: () => Promise.resolve({ state: 'granted' }) }),
    });
    const clip = {
      readText: () => {
        window.__retryReads++;
        if (window.__retryReads === 1) {
          return new Promise((_, reject) => {
            setTimeout(() => {
              fakeFocused = false;
              window.dispatchEvent(new Event('blur'));
              reject(new DOMException('Document is not focused.', 'NotAllowedError'));
              setTimeout(() => {
                fakeFocused = true;
                window.dispatchEvent(new Event('focus'));
              }, 200);
            }, 100);
          });
        }
        return Promise.resolve('focus-retry-paste-2');
      },
      writeText: () => Promise.resolve(),
    };
    Object.defineProperty(navigator, 'clipboard', { configurable: true, get: () => clip });
    return true;
  })()`);
  await phone.pressBar("paste", 278);
  const retryLanded = await phone.waitText("focus-retry-paste-2", 5000);
  await sleep(150);
  const retryVal = await phone.eval("document.getElementById('field-text')?.value ?? ''");
  const retryReads = await phone.eval("window.__retryReads");
  const retryCount = retryVal.split("focus-retry-paste-2").length - 1;
  await phone.eval(`(() => {
    delete document.hidden;
    delete document.visibilityState;
    if (window.__origHasFocus) document.hasFocus = window.__origHasFocus;
    if (window.__origPerm) Object.defineProperty(navigator, 'permissions', { configurable: true, get: () => window.__origPerm });
    return true;
  })()`);
  ok("phone Paste (Android Chrome NotAllowedError while blurred after Allow): retries on focus and lands once on first tap",
    retryLanded && retryCount === 1 && retryReads === 2,
    `landed=${retryLanded}, count=${retryCount}, reads=${retryReads}`);

  // Task 183 Part 2: non-collapsed selection in focused overlay #field-text paints the
  // selected range in the grid with --mr-primary (Role::Pill non-bold), hides mr-cursor,
  // leaves composer.cursor intact (O4), and clears highlight + restores mr-cursor when collapsed.
  await phone.pressSendBlock(279);
  await sleep(100);
  if (compBorder) {
    await phone.tap(composerX, compBorder[1] + g.cellH, 280);
    await sleep(100);
  }
  const selField = await phone.fieldState();
  await phone.cmd("Input.insertText", { text: "hello world here" });
  await phone.waitText("hello world here", 5000);
  await sleep(80);
  const selCurBefore = await phone.gridCursor();
  const selSb = await phone.sendBlockState();
  const readWordHighlight = () => phone.eval(`(() => {
    const g = ${GRID}; if (!g) return null;
    for (const row of g.children) {
      const cells = [...row.children];
      const line = cells.map((s) => s.textContent || ' ').join('');
      const idx = line.indexOf('hello world here');
      if (idx >= 0) {
        const bgs = (from, to) => cells.slice(idx + from, idx + to).map((c) => getComputedStyle(c).backgroundColor);
        return { idx, helloBgs: bgs(0, 6), worldBgs: bgs(6, 11), hereBgs: bgs(11, 16) };
      }
    }
    return null;
  })()`);
  await phone.eval(`(() => {
    const ta = document.getElementById('field-text');
    ta.focus();
    ta.setSelectionRange(6, 11);
    ta.dispatchEvent(new Event('select', { bubbles: true }));
    document.dispatchEvent(new Event('selectionchange'));
    return true;
  })()`);
  await sleep(100);
  const selCurHidden = await phone.gridCursor();
  const selPainted = await readWordHighlight();
  const primaryBg = selSb.bg;
  const worldHighlighted = !!selPainted && !!primaryBg &&
    selPainted.worldBgs.every((bg) => bg === primaryBg) &&
    selPainted.helloBgs.every((bg) => bg !== primaryBg) &&
    selPainted.hereBgs.every((bg) => bg !== primaryBg);
  // O4 check: composer.cursor remained at 16 (not 6), so pressing keybar Left moves to 15.
  await phone.pressBar("left", 281);
  await sleep(80);
  const selCurAfterLeft = await phone.gridCursor();
  const o4Intact = selCurBefore?.count === 1 && selCurAfterLeft?.count === 1 &&
    selCurAfterLeft.y === selCurBefore.y && selCurAfterLeft.x === selCurBefore.x - 1;
  // Re-select range, then collapse to (11, 11) + selectionchange -> clears highlight and restores cursor.
  await phone.eval(`(() => {
    const ta = document.getElementById('field-text');
    ta.setSelectionRange(6, 11);
    ta.dispatchEvent(new Event('select', { bubbles: true }));
    document.dispatchEvent(new Event('selectionchange'));
    return true;
  })()`);
  await sleep(80);
  const rePainted = await readWordHighlight();
  const reCurHidden = await phone.gridCursor();
  await phone.eval(`(() => {
    const ta = document.getElementById('field-text');
    ta.setSelectionRange(11, 11);
    document.dispatchEvent(new Event('selectionchange'));
    return true;
  })()`);
  await sleep(100);
  const selCleared = await readWordHighlight();
  const selCurRestored = await phone.gridCursor();
  const highlightCleared = !!selCleared && !!primaryBg &&
    selCleared.worldBgs.every((bg) => bg !== primaryBg);
  ok("phone composer selection (Task 183 Part 2): opacity=1, range paints --mr-primary, hides mr-cursor, keeps O4 caret, collapse clears highlight & restores cursor",
    selField.opacity === "1" && worldHighlighted && selCurHidden?.count === 0 && o4Intact &&
    reCurHidden?.count === 0 && rePainted?.worldBgs.every((bg) => bg === primaryBg) &&
    highlightCleared && selCurRestored?.count === 1 &&
    selCurRestored.x === selCleared.idx + 11,
    `opacity=${selField.opacity}, worldBg=${selPainted?.worldBgs?.[0]}/${primaryBg}, curHidden=${selCurHidden?.count}, o4=${selCurBefore?.x}->${selCurAfterLeft?.x}, restored=${selCurRestored?.count}@${selCurRestored?.x}`);

  // Login screen on phone: key bar sits directly above status line with "Next"; overlay rect
  // matches Homeserver, Username, and Password cells (M3/S3); tapping Username focuses overlay;
  // tapping grid "Next" swaps to <input id="field-secret" type="password"> with "Log in" keeping
  // focus open; leaving Password immediately clears #field-secret.
  const loginFieldCells = (label) => phone.eval(`(() => {
    const g = ${GRID}; if (!g) return null;
    for (const row of g.children) {
      const cells = [...row.children];
      const line = cells.map(s => s.textContent || ' ').join('');
      const idx = line.indexOf(${JSON.stringify(label)});
      if (idx >= 0) {
        const rBorder = line.indexOf('│', idx);
        if (rBorder > idx + 14) {
          const tl = cells[idx + 13].getBoundingClientRect();
          const br = cells[rBorder - 2].getBoundingClientRect();
          return { left: tl.left, top: tl.top, right: br.right, bottom: br.bottom };
        }
      }
    }
    return null;
  })()`);
  const boxErr = (a, b) => !a || !b ? 999 : Math.max(
    Math.abs(a.left - b.left), Math.abs(a.top - b.top),
    Math.abs(a.right - b.right), Math.abs(a.bottom - b.bottom),
  );
  await phone.navigate(pageUrl);
  await phone.waitText("Log in to Matrix", 20000);
  await sleep(60);
  const loginKb = await phone.keybarState();
  const loginBoxBottom = await phone.eval(`(() => {
    const rows = [...document.querySelectorAll('#term_ratzilla_grid pre')].map((p) => p.textContent);
    const compTop = rows.findIndex((r) => r.includes('3 Message'));
    if (compTop < 0) return { compTop, hasBottomBorder: false };
    const bottom = rows.slice(compTop + 1, rows.length - 1).find((r) => r.includes('╰') && r.includes('╯'));
    return { compTop, hasBottomBorder: !!bottom };
  })()`);
  const onHome = await phone.fieldState();
  const homeErr = boxErr(onHome.rect, await loginFieldCells("Homeserver"));
  // Task 142 item 5: a 40-char Homeserver address at phone width scrolls horizontally to
  // keep the caret visible with a leading `…` marker and uses single-line overlay styling.
  const homePt = await phone.find("Homeserver");
  let longHome = { hasEllipsis: false, showsEnd: false, hasLineClass: false, row: "" };
  if (homePt) {
    await phone.tap(homePt[0] + g.cellW * 15, homePt[1], 16);
    await sleep(100);
    await phone.key("u", "KeyU", 85, 2); // Ctrl-U clears default "matrix.org"
    await sleep(60);
    await phone.cmd("Input.insertText", { text: "https://local-homeserver.example.org:443" });
    await sleep(120);
    longHome = await phone.eval(`(() => {
      const row = [...document.querySelectorAll('#term_ratzilla_grid pre')]
        .map((p) => p.textContent).find((r) => r.includes('Homeserver')) ?? '';
      const f = document.getElementById('field');
      return {
        row,
        hasEllipsis: row.includes('…'),
        showsEnd: row.includes('example.org:443'),
        hasLineClass: !!f?.classList.contains('mr-field-line'),
      };
    })()`);
  }
  ok("Login screen (phone): 40-char Homeserver scrolls with caret and shows leading ellipsis",
    longHome.hasEllipsis && longHome.showsEnd && longHome.hasLineClass,
    `row=${JSON.stringify(longHome.row)}, lineClass=${longHome.hasLineClass}`);

  // Task 144 item 2 & 8(b): focused `.mr-field-line` keeps `pointer-events: none` (and
  // `#field.mr-field-overlay` uses `opacity: 1` for full-opacity iOS edit callouts), so a tap
  // past the leading `…` goes through `#term` -> `LineEdit::place()` -> `setSelectionRange`
  // onto the exact tapped grapheme.
  const fullAddr = "https://local-homeserver.example.org:443";
  const tapSpec = await phone.eval(`(() => {
    const f = document.getElementById('field');
    const st = f ? getComputedStyle(f) : null;
    const rows = [...document.querySelectorAll('#term_ratzilla_grid pre')];
    const rowIdx = rows.findIndex((p) => p.textContent.includes('Homeserver') && p.textContent.includes('…'));
    if (rowIdx < 0) return { ok: false };
    const cells = [...rows[rowIdx].children];
    const line = cells.map((s) => s.textContent || ' ').join('');
    const ellCol = line.indexOf('…');
    const targetSub = 'example.org';
    const subCol = line.indexOf(targetSub, ellCol + 1);
    if (ellCol < 0 || subCol < 0) return { ok: false, line };
    // Tap the 'x' inside 'example.org' (subCol + 1).
    const tapCol = subCol + 1;
    const rect = cells[tapCol].getBoundingClientRect();
    return {
      ok: true,
      pointerEvents: st?.pointerEvents ?? '',
      opacity: st?.opacity ?? '',
      x: (rect.left + rect.right) / 2,
      y: (rect.top + rect.bottom) / 2,
      tapCol,
      ellCol,
    };
  })()`);
  let tappedCaret = -1;
  const expectedCaret = fullAddr.indexOf("example.org") + 1;
  if (tapSpec.ok) {
    await phone.tap(tapSpec.x, tapSpec.y, 26);
    await sleep(120);
    tappedCaret = await phone.eval("document.getElementById('field-line')?.selectionStart ?? -1");
  }
  ok("Login screen (phone): focused .mr-field-line keeps pointer-events:none, opacity 1, and tap past leading ellipsis lands on exact grapheme",
    tapSpec.ok && tapSpec.pointerEvents === "none" && Number(tapSpec.opacity) === 1 &&
    tappedCaret === expectedCaret,
    `pe=${tapSpec.pointerEvents}, op=${tapSpec.opacity}, caret=${tappedCaret}/${expectedCaret}`);

  const loginFieldPt = await phone.find("Username");
  if (loginFieldPt) {
    await phone.tap(loginFieldPt[0] + g.cellW * 10, loginFieldPt[1], 17);
    await sleep(100);
  }
  const onUser = await phone.fieldState();
  const userErr = boxErr(onUser.rect, await loginFieldCells("Username"));
  await phone.cmd("Input.insertText", { text: "alice" });
  await sleep(80);
  // Record focusin relatedTarget across Username (field-line) -> Password (field-secret)
  // to prove the new control is attached and focused before the old control is detached.
  const loginFocusStart = await phone.eval(`(() => {
    const startActive = document.activeElement?.id ?? null;
    const events = [];
    const onFocusIn = (e) => {
      events.push({
        target: e.target?.id ?? null,
        relatedTarget: e.relatedTarget?.id ?? null,
      });
    };
    window.__mrLoginFocusSwaps = { events, onFocusIn };
    document.addEventListener('focusin', onFocusIn);
    return startActive;
  })()`);
  // Soft-keyboard Enter (beforeinput insertLineBreak) advances from Username to Password.
  await phone.eval(`(() => {
    const line = document.getElementById('field-line');
    line.dispatchEvent(new InputEvent('beforeinput', { inputType: 'insertLineBreak', cancelable: true, bubbles: true }));
    return true;
  })()`);
  await sleep(120);
  const loginFocusSwaps = await phone.eval(`(() => {
    const state = window.__mrLoginFocusSwaps;
    delete window.__mrLoginFocusSwaps;
    if (state) document.removeEventListener('focusin', state.onFocusIn);
    return state ? state.events : [];
  })()`);
  const onPass = await phone.fieldState();
  const passErr = boxErr(onPass.rect, await loginFieldCells("Password"));
  const passKb = await phone.keybarState();
  // Task 144 item 8(a): Paste key on phone key bar reads clipboard inside the tap gesture
  // and pastes into the focused secret field (#field-secret).
  await send("Browser.grantPermissions", {
    permissions: ["clipboardReadWrite", "clipboardSanitizedWrite"],
    origin: new URL(pageUrl).origin,
    browserContextId: phone.browserContextId,
  });
  secret("pw-bar-paste-smoke");
  await phone.eval("navigator.clipboard.writeText('pw-bar-paste-smoke')");
  await phone.pressBar("paste", 27);
  await sleep(150);
  const passPasted = await phone.eval("document.getElementById('field-secret')?.value ?? ''");
  ok("Login screen (phone): key bar Paste key pastes clipboard text into Password secret field",
    (passKb.paste?.label === "Pst" || passKb.paste?.label === "Paste") && passPasted === "pw-bar-paste-smoke",
    `pasteKey=${passKb.paste?.label}, matched=${passPasted === "pw-bar-paste-smoke"}`);
  await phone.key("u", "KeyU", 85, 2); // Ctrl-U clears before existing typing check
  await sleep(80);
  const loginPasteBtn = await phone.find("Paste text");
  let loginPasteActive = "";
  let loginPasteVal = "";
  if (loginPasteBtn) {
    await phone.tap(loginPasteBtn[0], loginPasteBtn[1], 28);
    await sleep(150);
    loginPasteActive = await phone.eval("document.activeElement?.id ?? ''");
    loginPasteVal = await phone.eval("document.getElementById('field-secret')?.value ?? ''");
    await phone.key("u", "KeyU", 85, 2);
    await sleep(80);
  }
  ok("Login screen (phone): tapping \"Paste text\" fills Password and keeps #field-secret focused",
    !!loginPasteBtn && loginPasteActive === "field-secret" && loginPasteVal === "pw-bar-paste-smoke",
    `found=${!!loginPasteBtn}, active=${loginPasteActive}, matched=${loginPasteVal === "pw-bar-paste-smoke"}`);
  secret("pw-smoke-field-test");
  await phone.cmd("Input.insertText", { text: "pw-smoke-field-test" });
  await sleep(100);
  const passTyped = await phone.fieldState();
  await phone.screenshot("6f-field-password.png");
  // Keep a handle to the detached secret node to confirm it is wiped and neutralized on leave.
  await phone.eval("window.__mrSecRef = document.getElementById('field-secret'); true");
  // Leave Password via Shift-Tab -> #field-secret must be cleared, neutralized, and detached.
  await phone.key("Tab", "Tab", 9, 8);
  await sleep(120);
  const leftPass = await phone.fieldState();
  const secDetached = await phone.eval(`(() => {
    const s = window.__mrSecRef;
    delete window.__mrSecRef;
    return s ? {
      connected: s.isConnected,
      value: s.value,
      type: s.type,
      placeholder: s.getAttribute('placeholder'),
      ariaLabel: s.getAttribute('aria-label'),
      autocomplete: s.getAttribute('autocomplete'),
      disabled: s.disabled,
    } : null;
  })()`);
  ok("Login screen: key bar above composer, overlay aligned on Homeserver/Username/Password, Enter swaps to secret, leaving wipes & detaches it",
    loginKb.visible && loginKb.aboveComposer && loginBoxBottom.hasBottomBorder &&
    (loginKb.paste?.label === "Pst" || loginKb.paste?.label === "Paste") && loginKb.pasteGap >= 1 &&
    homeErr < 1.5 && userErr < 1.5 && passErr < 1.5 &&
    onHome.mountedCount === 1 && onHome.ta === null && onHome.sec === null && onHome.passwordCount === 0 &&
    onHome.line?.type === "text" && onHome.line?.inputMode === "url" && onHome.line?.enterHint === "next" &&
    onUser.activeId === "field-line" && onUser.overlay === true &&
    onUser.mountedCount === 1 && onUser.ta === null && onUser.sec === null && onUser.passwordCount === 0 &&
    onUser.line?.type === "text" && onUser.line?.autocomplete === "username" && onUser.line?.enterHint === "next" &&
    onPass.activeId === "field-secret" && onPass.mountedCount === 1 &&
    loginFocusStart === "field-line" &&
    loginFocusSwaps.length === 1 &&
    loginFocusSwaps[0].target === "field-secret" &&
    loginFocusSwaps[0].relatedTarget === "field-line" &&
    onPass.ta === null && onPass.line === null && !onPass.sec?.hidden &&
    onPass.sec?.type === "password" && onPass.sec?.autocomplete === "current-password" &&
    onPass.sec?.autocorrect === "off" && onPass.sec?.autocapitalize === "off" &&
    onPass.sec?.spellcheck === "false" && onPass.sec?.fontSize === "16px" &&
    onPass.sec?.data1pIgnore === false &&
    (passKb.paste?.label === "Pst" || passKb.paste?.label === "Paste") && passTyped.sec?.valueLen === 19 &&
    leftPass.sec === null && leftPass.passwordCount === 0 && leftPass.mountedCount === 1 &&
    leftPass.activeId === "field-line" &&
    !!secDetached && !secDetached.connected && secDetached.value === "" &&
    secDetached.type === "text" && secDetached.placeholder === null &&
    secDetached.ariaLabel === null && secDetached.autocomplete === "off" && secDetached.disabled === true,
    `loginRow=${loginKb.row}/${loginKb.rows}, compTop=${loginBoxBottom.compTop}, hasBottom=${loginBoxBottom.hasBottomBorder}, rectErr=(H:${homeErr.toFixed(1)},U:${userErr.toFixed(1)},P:${passErr.toFixed(1)}), home=${onHome.line?.type}/${onHome.line?.inputMode}, user=${onUser.activeId}/${onUser.line?.autocomplete}, pass=${onPass.activeId}/${onPass.sec?.autocomplete}, swap=${loginFocusStart}->${JSON.stringify(loginFocusSwaps)}, typedLen=${passTyped.sec?.valueLen}, left=${leftPass.activeId}/${leftPass.mountedCount}/pw=${leftPass.passwordCount}, secDetached=${JSON.stringify(secDetached)}`);
  await phone.close();

  // --- Candidate 4 (web3-ime): Safari post-compositionend Enter guard, 1-tick re-read &
  // cancellation, and hybrid pointerType modality ---
  const imePage = await Page.open("ime-desktop", null, 1280, 800);
  await imePage.navigate(pageUrl);
  await imePage.eval("localStorage.setItem('mr.text_field', 'always')");
  await imePage.navigate(demoUrl);
  await imePage.waitText("3 Message", 5000);
  await imePage.eval("document.getElementById('field-text').focus(); true");
  await sleep(100);

  // (a) Non-Safari (Chrome / Android Gboard order): compositionstart -> compositionend ->
  // immediate keydown("Enter", keyCode: 13, isComposing: false) within 5 ms MUST send
  // on the first Return (the 50 ms post-compositionend guard is scoped to desktop Safari).
  const chromeEnterPrevented = await imePage.eval(`(() => {
    const ta = document.getElementById('field-text');
    ta.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
    ta.value = 'chrome-ime-send';
    ta.dispatchEvent(new CompositionEvent('compositionend', { data: 'chrome-ime-send', bubbles: true }));
    const kd = new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', keyCode: 13, isComposing: false, cancelable: true, bubbles: true });
    ta.dispatchEvent(kd);
    return kd.defaultPrevented;
  })()`);
  await sleep(150);
  const chromeSent = (await imePage.text()).split("3 Message")[0].includes("chrome-ime-send");
  const chromeCleared = (await imePage.eval("document.getElementById('field-text').value")) === "";
  ok("IME (a): in Chromium (non-Safari), immediate Enter after compositionend sends on the first Return",
    chromeEnterPrevented && chromeSent && chromeCleared,
    `prevented=${chromeEnterPrevented}, sent=${chromeSent}, cleared=${chromeCleared}`);

  // (d) 1-tick re-read after compositionend picks up late DOM updates; Send, Esc, and room
  // change cancel the pending re-read so sent/discarded text is never resurrected.
  await imePage.eval(`(() => {
    const ta = document.getElementById('field-text');
    ta.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
    ta.value = 'late-base';
    ta.dispatchEvent(new CompositionEvent('compositionend', { data: 'late-base', bubbles: true }));
    ta.value = 'ime-late-漢字';
    return true;
  })()`);
  const latePickedUp = await imePage.waitFor((t) => /ime-late-漢\s*字/.test(t), "ime-late-漢字 in composer", 3000);
  await imePage.key("c", "KeyC", 67, 2); // Ctrl-C clears draft before testing cancellations
  await sleep(100);

  // Send cancels pending re-read: mutate ta.value right after compositionend (before
  // Submit) and verify Submit sends & clears it and the 1-tick re-read never brings it back.
  const sendDiag = await imePage.eval(`(() => {
    const ta = document.getElementById('field-text');
    const sendBtn = document.getElementById('field-send');
    ta.focus();
    ta.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
    ta.value = 'send-clean';
    ta.dispatchEvent(new CompositionEvent('compositionend', { data: 'send-clean', bubbles: true }));
    ta.value = 'send-clean-late';
    sendBtn.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 1, pointerType: 'mouse', button: 0, bubbles: true, cancelable: true }));
    return { valAfterSend: ta.value, active: document.activeElement?.id ?? '' };
  })()`);
  await sleep(150);
  const sendText = await imePage.text();
  const sendDelivered = sendText.split("3 Message")[0].includes("send-clean");
  const sendNotResurrected = !sendText.split("3 Message")[1]?.includes("send-clean") &&
    (await imePage.eval("document.getElementById('field-text').value")) === "";

  // Esc cancels pending re-read when closing Command Palette (target changes back to Composer).
  await imePage.key("p", "KeyP", 80, 2); // Ctrl-P opens Command palette
  const escPalOpen = await imePage.waitText("Command palette", 3000);
  await imePage.eval(`(() => {
    const line = document.getElementById('field-line');
    line.focus();
    line.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
    line.value = 'esc-cmd';
    line.dispatchEvent(new CompositionEvent('compositionend', { data: 'esc-cmd', bubbles: true }));
    line.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', keyCode: 27, cancelable: true, bubbles: true }));
    return true;
  })()`);
  const escClosed = await imePage.waitGone("Command palette", 3000);
  await sleep(150);
  const escGrid = await imePage.text();
  const escNotResurrected = escPalOpen && escClosed && !escGrid.includes("esc-cmd") &&
    (await imePage.eval("document.getElementById('field-text').value")) === "";

  // Room change (#rust -> #design) cancels pending re-read before the 1-tick async wakeup runs.
  const otherRoomPt = await imePage.find("design", 0, 35);
  const roomDiag = await imePage.eval(`(() => {
    const ta = document.getElementById('field-text');
    ta.focus();
    ta.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
    ta.value = 'room-draft';
    ta.dispatchEvent(new CompositionEvent('compositionend', { data: 'room-draft', bubbles: true }));
    const pt = ${JSON.stringify(otherRoomPt)};
    if (pt) {
      const term = document.getElementById('term');
      term.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 1, pointerType: 'mouse', button: 0, clientX: pt[0], clientY: pt[1], bubbles: true, cancelable: true }));
      term.dispatchEvent(new PointerEvent('pointerup', { pointerId: 1, pointerType: 'mouse', button: 0, clientX: pt[0], clientY: pt[1], bubbles: true, cancelable: true }));
    } else {
      ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', code: 'ArrowDown', keyCode: 40, altKey: true, cancelable: true, bubbles: true }));
    }
    return { valAfterRoom: ta.value, activeAfterRoom: document.activeElement?.id ?? '' };
  })()`);
  await sleep(150);
  const roomText = await imePage.text();
  const roomSwitched = roomText.split("\n")[0]?.includes("#design") ?? false;
  const roomNotResurrected = roomSwitched && !roomText.includes("room-draft") &&
    (await imePage.eval("document.getElementById('field-text').value")) === "";
  ok("IME (d): 1-tick post-compositionend re-read picks up late DOM value, and Send/Esc/room-change cancel it without resurrection",
    latePickedUp && sendDelivered && sendNotResurrected && escNotResurrected && roomNotResurrected,
    `late=${latePickedUp}, send=${sendDelivered}/${sendNotResurrected}(${JSON.stringify(sendDiag)}), esc=${escNotResurrected}, room=${roomSwitched}/${roomNotResurrected}(${JSON.stringify(roomDiag)})`);
  await imePage.close();

  // (b) Hybrid pointer modality on desktop (coarse === false, mr.text_field = auto):
  // synthetic touch pointerdown activates #field overlay, and mouse pointerdown hides it again.
  const hybrid = await Page.open("ime-hybrid", null, 1280, 800);
  await hybrid.navigate(demoUrl);
  await hybrid.waitText("3 Message", 5000);
  const hybridCoarse = await hybrid.eval("window.matchMedia('(pointer: coarse)').matches");
  const hybridBefore = await hybrid.fieldState();
  const compPt = await hybrid.find("3 Message");
  const geo = await hybrid.geometry();
  const tapX = compPt ? compPt[0] : geo.term.left + geo.columns * 0.5 * geo.cellW;
  const tapY = compPt ? compPt[1] + geo.cellH : geo.term.top + (geo.rows - 2.5) * geo.cellH;
  await hybrid.eval(`(() => {
    const term = document.getElementById('term');
    term.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 41, pointerType: 'touch', clientX: ${tapX}, clientY: ${tapY}, bubbles: true, cancelable: true }));
    term.dispatchEvent(new PointerEvent('pointerup', { pointerId: 41, pointerType: 'touch', clientX: ${tapX}, clientY: ${tapY}, bubbles: true, cancelable: true }));
    return true;
  })()`);
  await sleep(100);
  const hybridTouch = await hybrid.fieldState();
  await hybrid.eval(`(() => {
    const target = document.activeElement?.id === 'field-text'
      ? document.getElementById('field-text')
      : document.getElementById('term');
    target.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 42, pointerType: 'mouse', button: 0, clientX: ${tapX}, clientY: ${tapY}, bubbles: true, cancelable: true }));
    target.dispatchEvent(new PointerEvent('pointerup', { pointerId: 42, pointerType: 'mouse', button: 0, clientX: ${tapX}, clientY: ${tapY}, bubbles: true, cancelable: true }));
    return true;
  })()`);
  await sleep(100);
  const hybridMouse = await hybrid.fieldState();
  ok("IME (b): hybrid pointerdown touch activates #field overlay on desktop and mouse hides it again",
    hybridCoarse === false && hybridBefore.visible === false &&
    hybridTouch.visible === true && hybridTouch.overlay === true && hybridTouch.activeId === "field-text" &&
    hybridMouse.visible === false && hybridMouse.activeId !== "field-text",
    `coarse=${hybridCoarse}, beforeVis=${hybridBefore.visible}, touch=${hybridTouch.visible}/${hybridTouch.overlay}/${hybridTouch.activeId}, mouse=${hybridMouse.visible}/${hybridMouse.activeId}`);
  await hybrid.close();

  // Task 268: iOS WebKit gives the focus to a text control whose selection is set inside a
  // tap, which woke the keyboard's accessory bar (^ v ✓) with no keyboard under it.
  // Headless Chromium does not, so the page does it here: a setSelectionRange on
  // #field-text or #field-secret without the focus focuses the control first, and is
  // counted. Taps that leave the keyboard closed (the timeline, "‹ Rooms", a room) give
  // the field new values but set no such selection and leave no field control focused.
  const iosBar = await Page.open("field-ios-bar", null, 390, 844);
  try {
    await iosBar.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await iosBar.size(390, 844, true);
    await iosBar.navigate(demoUrl);
    await iosBar.waitText("‹ Rooms");
    const ig = await iosBar.waitGeometry((x) => x.rows > 25 && fits(x));
    await iosBar.eval(`(() => {
      window.__mrSel = { focused: 0, unfocused: 0 };
      for (const proto of [HTMLTextAreaElement.prototype, HTMLInputElement.prototype]) {
        const setSelectionRange = proto.setSelectionRange;
        proto.setSelectionRange = function (...args) {
          if (this.id === "field-text" || this.id === "field-line" || this.id === "field-secret") {
            if (document.activeElement === this) {
              window.__mrSel.focused++;
            } else {
              window.__mrSel.unfocused++;
              this.focus();
            }
          }
          return setSelectionRange.apply(this, args);
        };
      }
      return true;
    })()`);
    const noField = (f) => f.activeId !== "field-text" && f.activeId !== "field-line" && f.activeId !== "field-secret";
    const iTitle = await iosBar.find("3 Message");
    const iTapX = ig.term.left + ig.columns * 0.5 * ig.cellW;
    await iosBar.tap(iTapX, iTitle ? iTitle[1] + ig.cellH : ig.term.top + (ig.rows - 2.5) * ig.cellH, 31);
    await sleep(100);
    const iOpen = await iosBar.fieldState();
    await iosBar.cmd("Input.insertText", { text: "ios-bar-draft" });
    const iTyped = await iosBar.waitText("ios-bar-draft", 5000);
    // The timeline: the keyboard closes.
    await iosBar.tap(iTapX, ig.term.top + ig.rows * 0.35 * ig.cellH, 32);
    await sleep(150);
    const iTimeline = await iosBar.fieldState();
    // "‹ Rooms": the room filter becomes the field's target, a new (empty) value.
    const iChevron = await iosBar.findInRow("‹ Rooms", 0);
    if (iChevron) await iosBar.tap(iChevron[0], iChevron[1], 33);
    const iListed = await iosBar.waitText("1 Rooms", 5000);
    await sleep(150);
    const iList = await iosBar.fieldState();
    // Another room: its composer, without the draft.
    const iDesign = await iosBar.find("design");
    if (iDesign) await iosBar.tap(iDesign[0], iDesign[1], 34);
    const iInDesign = await iosBar.waitFor(
      (t) => t.split("\n").slice(0, 2).join("\n").includes("#design"), "#design opened", 5000);
    await sleep(300);
    const iRoom = await iosBar.fieldState();
    const iSel = JSON.parse((await iosBar.eval("JSON.stringify(window.__mrSel)")) || "null");
    ok("iOS accessory bar (Task 268): taps that keep the keyboard closed set no caret in an unfocused field and leave no field control focused",
      iOpen.activeId === "field-text" && iTyped && !!iSel && iSel.focused > 0 && iSel.unfocused === 0 &&
      noField(iTimeline) && !!iChevron && iListed && noField(iList) &&
      iList.line?.value === "" && iList.line?.type === "search" && iList.line?.inputMode === "search" &&
      iList.sec === null && iList.passwordCount === 0 &&
      !!iDesign && iInDesign && noField(iRoom),
      `open=${iOpen.activeId || "-"}, timeline=${iTimeline.activeId || "-"}, list=${iList.activeId || "-"}/${JSON.stringify(iList.line?.value)}/${iList.line?.type}, room=${iRoom.activeId || "-"}, sel=${JSON.stringify(iSel)}`);
  } finally {
    await iosBar.close();
  }
}

// --- 2e. "Enter on phones" (D5) and OnePlus fixes (Task 178) ---

if (part("kb")) {
  const kb = await Page.open("kb-phone", null, 390, 844);
  await kb.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await kb.size(390, 844, true);
  await kb.navigate(demoUrl);
  await kb.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on the keyboard phone");
  await kb.waitGeometry((x) => x.rows > 25 && fits(x));
  const tapComposer = async (id) => {
    const geo = await kb.geometry();
    const title = await kb.find("3 Message");
    if (!title) throw new Error("no message box to tap");
    await kb.tap(geo.term.left + geo.columns * 0.5 * geo.cellW, title[1] + geo.cellH, id);
    await sleep(120);
  };

  // D5: "Enter on phones", flipped at run time through the command palette.
  const flipSetting = async (touchId, toast) => {
    await kb.pressBar("palette", touchId);
    await kb.waitText("Command palette", 5000);
    await kb.cmd("Input.insertText", { text: "enter on phones" });
    await kb.waitText("Enter on phones", 5000);
    await kb.key("Enter", "Enter", 13);
    return kb.waitText(toast, 5000);
  };
  const lineBreak = () => kb.eval(`(() => {
    const ta = document.getElementById('field-text');
    const ev = new InputEvent('beforeinput', { inputType: 'insertLineBreak', cancelable: true, bubbles: true });
    ta.dispatchEvent(ev);
    return ev.defaultPrevented;
  })()`);
  const clearField = async () => {
    await kb.eval("document.getElementById('field-text').select(); true");
    await kb.key("Backspace", "Backspace", 8);
    await sleep(100);
  };
  await tapComposer(61);
  const d5Default = await kb.fieldState();
  await kb.cmd("Input.insertText", { text: "d5-default" });
  await kb.waitText("d5-default", 5000);
  const defaultBreakPrevented = await lineBreak();
  const defaultKeyPrevented = await kb.eval(`(() => {
    const ta = document.getElementById('field-text');
    const ev = new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', keyCode: 13, cancelable: true, bubbles: true });
    ta.dispatchEvent(ev);
    return ev.defaultPrevented;
  })()`);
  const defaultValue = (await kb.fieldState()).ta?.value;
  await clearField();
  ok("Enter on phones (D5), default new line: Return says \"enter\" and the soft keyboard's line break is left to the box",
    d5Default.ta?.enterHint === "enter" && defaultBreakPrevented === false && defaultKeyPrevented === false &&
    defaultValue === "d5-default",
    `hint=${d5Default.ta?.enterHint}, beforeinput=${defaultBreakPrevented}, keydown=${defaultKeyPrevented}`);

  const toastSend = await flipSetting(62, "Enter on phones: send");
  await tapComposer(63);
  const sendField = await kb.fieldState();
  const emptyPrevented = await lineBreak();
  const emptyValue = (await kb.fieldState()).ta?.value;
  await kb.cmd("Input.insertText", { text: "d5-beforeinput-send" });
  await kb.waitText("d5-beforeinput-send", 5000);
  const sendPrevented = await lineBreak();
  const sentByBeforeInput = await kb.waitFor((t) => t.split("3 Message")[0].includes("d5-beforeinput-send"), "message sent by Return", 5000);
  const afterBeforeInput = await kb.fieldState();
  await kb.cmd("Input.insertText", { text: "d5-keydown-send" });
  await kb.waitText("d5-keydown-send", 5000);
  const keydownPrevented = await kb.eval(`(() => {
    const ta = document.getElementById('field-text');
    const ev = new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', keyCode: 13, cancelable: true, bubbles: true });
    ta.dispatchEvent(ev);
    return ev.defaultPrevented;
  })()`);
  const sentByKeydown = await kb.waitFor((t) => t.split("3 Message")[0].includes("d5-keydown-send"), "message sent by keydown Return", 5000);
  const afterKeydown = await kb.fieldState();
  ok("Enter on phones (D5), set to send at run time: enterkeyhint is \"send\", Return sends (beforeinput and keydown), an empty box stays empty, the keyboard stays",
    toastSend && sendField.ta?.enterHint === "send" &&
    emptyPrevented === true && emptyValue === "" &&
    sendPrevented === true && sentByBeforeInput && afterBeforeInput.ta?.value === "" && afterBeforeInput.activeId === "field-text" &&
    keydownPrevented === true && sentByKeydown && afterKeydown.ta?.value === "" && afterKeydown.activeId === "field-text",
    `hint=${sendField.ta?.enterHint}, empty=${emptyPrevented}/${JSON.stringify(emptyValue)}, beforeinput=${sendPrevented}/${sentByBeforeInput}, keydown=${keydownPrevented}/${sentByKeydown}, active=${afterKeydown.activeId}`);

  // A latched Alt goes with the Return: a line break, nothing sent.
  await kb.cmd("Input.insertText", { text: "d5-line1" });
  await kb.waitText("d5-line1", 5000);
  await kb.pressBar("alt", 64);
  await sleep(80);
  const altLatched = await kb.keybarState();
  const altPrevented = await lineBreak();
  await sleep(120);
  const altSpent = await kb.keybarState();
  await kb.cmd("Input.insertText", { text: "d5-line2" });
  await kb.waitText("d5-line2", 5000);
  const twoLines = await kb.fieldState();
  const notSent = !(await kb.text()).split("3 Message")[0].includes("d5-line1");
  ok("Enter on phones (D5): the key bar's Alt before Return gives a line break while the setting sends",
    altLatched.alt?.state === "latched" && altPrevented === true && altSpent.alt?.state === "off" &&
    twoLines.ta?.value === "d5-line1\nd5-line2" && notSent && twoLines.activeId === "field-text",
    `alt=${altLatched.alt?.state}->${altSpent.alt?.state}, prevented=${altPrevented}, value=${JSON.stringify(twoLines.ta?.value)}, notSent=${notSent}`);
  await clearField();

  // The OnePlus round (Task 178): the phone's shape there, 384 wide, 725 high and 446 with
  // the keyboard up, with Return set to send.
  const fieldNow = () => kb.eval(`(() => { const t = document.getElementById('field-text') || document.getElementById('field-line') || document.getElementById('field-secret');
    return { value: t?.value ?? '', start: t?.selectionStart ?? 0, end: t?.selectionEnd ?? 0,
      id: t?.id ?? '', type: t?.type ?? '', inputMode: t?.getAttribute('inputmode') ?? '',
      enterHint: t?.getAttribute('enterkeyhint') ?? '', autocorrect: t?.getAttribute('autocorrect') ?? '',
      spellcheck: t?.getAttribute('spellcheck') ?? '', autocapitalize: t?.getAttribute('autocapitalize') ?? '',
      active: document.activeElement?.id ?? '', placeholder: t?.getAttribute('placeholder') ?? '',
      passwordCount: document.querySelectorAll('input[type="password"]').length,
      hasSecret: document.getElementById('field-secret') !== null }; })()`);
  const tapMessage = async (id) => {
    for (const needle of ["Has anyone", "event cache", "this week", "bob"]) {
      const at = await kb.find(needle);
      if (at) { await kb.tap(at[0], at[1], id); return needle; }
    }
    throw new Error("no message to tap");
  };
  const longPressBox = async (id) => {
    const geo = await kb.geometry();
    const title = await kb.find("3 Message");
    if (!title) throw new Error("no message box to press");
    await kb.longPress(geo.term.left + geo.cellW * 8, title[1] + geo.cellH, 650, id);
  };
  const lineBreakFromMenu = async (id) => {
    const menu = await kb.waitText("Line break", 5000);
    const at = await kb.find("Line break");
    if (!menu || !at) return false;
    await kb.tap(at[0], at[1], id);
    await sleep(250);
    return true;
  };
  await kb.size(384, 725, true);
  await sleep(250);
  await kb.eval("document.getElementById('field-text').blur(); true");
  await sleep(200);
  await tapComposer(70);
  await kb.size(384, 446, true);
  await sleep(250);
  await kb.waitFor(
    (t) => (t.split("\n").at(-1) ?? "").includes("@1"),
    "short viewport bottom bar after toast clears",
    5000,
  );
  const shortBar = await kb.eval(`(() => {
    const b = document.getElementById('bar');
    const t = document.getElementById('term');
    return { kbClass: document.body.classList.contains('mr-kb-open'),
      hidden: b?.hidden === true,
      height: b ? b.getBoundingClientRect().height : 0,
      termTop: t ? t.getBoundingClientRect().top : -1 };
  })()`);
  const shortText = await kb.text();
  const shortLines = shortText.split("\n");
  const hasRoomsBar = (shortLines[0] ?? "").includes("‹ Rooms");
  const shortBottom = shortLines[shortLines.length - 1] ?? "";
  const hasStatusLine = shortBottom.includes("@1") && !/demo data|rat-dark|●|◌|○|✕/.test(shortBottom);
  ok("short phone viewport (384x446) hides #bar and keeps rooms bar and status line",
    !shortBar.kbClass && shortBar.hidden && shortBar.height === 0 && shortBar.termTop === 0 &&
      hasRoomsBar && hasStatusLine,
    `kbClass=${shortBar.kbClass}, barHidden=${shortBar.hidden}, barHeight=${shortBar.height}, termTop=${shortBar.termTop}, roomsBar=${hasRoomsBar}, statusLine=${hasStatusLine}`);

  // O3: "Line break" in the palette, with the keyboard up: it goes in at the caret, the
  // keyboard stays up and the field keeps its focus (typed, and tapped without typing).
  await kb.cmd("Input.insertText", { text: "aa" });
  await kb.waitText("aa", 5000);
  // Record focusin relatedTarget across Composer (field-text) -> Palette (field-line) ->
  // Composer (field-text) to prove attach+focus happens before detach on every swap.
  const o3SwapStart = await kb.eval(`(() => {
    const startActive = document.activeElement?.id ?? null;
    const events = [];
    const onFocusIn = (e) => {
      events.push({
        target: e.target?.id ?? null,
        relatedTarget: e.relatedTarget?.id ?? null,
      });
    };
    window.__mrO3FocusSwaps = { events, onFocusIn };
    document.addEventListener('focusin', onFocusIn);
    return startActive;
  })()`);
  let o3Swaps = [];
  let o3Palette = false;
  let o3Listed = false;
  let o3During = {};
  let o3Closed = false;
  let o3After = {};
  try {
    await kb.pressBar("palette", 71);
    o3Palette = await kb.waitText("Command palette", 5000);
    o3Listed = await kb.waitText("Line break", 5000);
    o3During = await fieldNow();
    await kb.cmd("Input.insertText", { text: "line" });
    await sleep(150);
    await kb.key("Enter", "Enter", 13);
    o3Closed = await kb.waitGone("Command palette", 5000);
    await sleep(150);
    o3After = await fieldNow();
  } finally {
    o3Swaps = await kb.eval(`(() => {
      const state = window.__mrO3FocusSwaps;
      delete window.__mrO3FocusSwaps;
      if (state) document.removeEventListener('focusin', state.onFocusIn);
      return state ? state.events : [];
    })()`);
  }
  await kb.cmd("Input.insertText", { text: "bb" });
  await sleep(150);
  await kb.pressBar("palette", 72);
  await kb.waitText("Command palette", 5000);
  const o3Row = await kb.find("Line break");
  if (o3Row) await kb.tap(o3Row[0], o3Row[1], 73);
  const o3Closed2 = await kb.waitGone("Command palette", 5000);
  await sleep(250);
  const o3Tapped = await fieldNow();
  await kb.screenshot("6l-oneplus-palette-line-break.png");
  ok("OnePlus O3: Line break in the palette (the key bar's ☰) with the keyboard up goes in at the caret, and the keyboard and the field's focus stay",
    o3Palette && o3Listed && o3During.active === "field-line" &&
    o3During.type === "search" && o3During.inputMode === "search" &&
    !o3During.hasSecret && o3During.passwordCount === 0 &&
    o3SwapStart === "field-text" &&
    o3Swaps.length === 2 &&
    o3Swaps[0].target === "field-line" && o3Swaps[0].relatedTarget === "field-text" &&
    o3Swaps[1].target === "field-text" && o3Swaps[1].relatedTarget === "field-line" &&
    o3Closed && o3After.value === "aa\n" && o3After.start === 3 && o3After.active === "field-text" &&
    !!o3Row && o3Closed2 && o3Tapped.value === "aa\nbb\n" && o3Tapped.start === 6 &&
    o3Tapped.active === "field-text",
    `during=${o3During.active}/${o3During.type}/${o3During.inputMode}/sec=${o3During.hasSecret}, swaps=${o3SwapStart}->${JSON.stringify(o3Swaps)}, typed=${JSON.stringify(o3After.value)}@${o3After.start}/${o3After.active}, tapped=${JSON.stringify(o3Tapped.value)}@${o3Tapped.start}/${o3Tapped.active}`);

  // O4: typed text, a word selected by a long press, the keyboard closed by a tap on a
  // message, then the menu's Line break: at the caret the field had, not at the start.
  await clearField();
  await kb.cmd("Input.insertText", { text: "aa\nbb" });
  await kb.waitText("bb", 5000);
  const o4Typed = await fieldNow();
  await kb.eval(`(() => { const t = document.getElementById('field-text'); t.setSelectionRange(0, 2);
    document.dispatchEvent(new Event('selectionchange')); t.dispatchEvent(new Event('select')); return true; })()`);
  await sleep(200);
  const o4Range = await fieldNow();
  await tapMessage(74);
  await kb.size(384, 725, true);
  await sleep(300);
  const o4Blurred = await fieldNow();
  await longPressBox(75);
  const o4Menu = await lineBreakFromMenu(76);
  const o4End = await fieldNow();
  await kb.screenshot("6m-oneplus-menu-line-break.png");
  // And with a caret in the middle of the draft.
  await tapComposer(77);
  await clearField();
  await kb.cmd("Input.insertText", { text: "aa\nbb" });
  await kb.waitText("bb", 5000);
  await kb.eval(`(() => { const t = document.getElementById('field-text'); t.setSelectionRange(2, 2);
    document.dispatchEvent(new Event('selectionchange')); return true; })()`);
  await sleep(200);
  await tapMessage(78);
  await sleep(300);
  await longPressBox(79);
  const o4Menu2 = await lineBreakFromMenu(80);
  const o4Middle = await fieldNow();
  // The keyboard is closed, so the field has no focus and its own caret is left alone
  // (1.6.1: iOS focuses a field whose caret is set inside a tap); the app keeps its caret:
  // a second Line break from the menu goes in right after the first.
  await longPressBox(181);
  const o4Menu3 = await lineBreakFromMenu(182);
  const o4Again = await fieldNow();
  ok("OnePlus O4: the menu's Line break goes in at the last caret (a word selected, the keyboard closed by a tap on a message), at the end and in the middle",
    o4Typed.start === 5 && o4Range.start === 0 && o4Range.end === 2 && o4Blurred.active !== "field-text" &&
    o4Menu && o4End.value === "aa\nbb\n" &&
    o4Menu2 && o4Middle.value === "aa\n\nbb" && o4Middle.active !== "field-text" &&
    o4Menu3 && o4Again.value === "aa\n\n\nbb" && o4Again.active !== "field-text",
    `range=${o4Range.start}-${o4Range.end}, end=${JSON.stringify(o4End.value)}, middle=${JSON.stringify(o4Middle.value)}/${o4Middle.active}, ` +
      `again=${JSON.stringify(o4Again.value)}/${o4Again.active}`);
  await tapComposer(183);
  await clearField();

  // O5: a tap on a field's label focuses the field (and so opens a phone's keyboard).
  const openFromPalette = async (query, title, id) => {
    await kb.pressBar("palette", id);
    await kb.waitText("Command palette", 5000);
    await kb.cmd("Input.insertText", { text: query });
    await sleep(150);
    await kb.key("Enter", "Enter", 13);
    return kb.waitText(title, 5000);
  };
  const tapLabel = async (label, id) => {
    await kb.eval("document.activeElement?.blur?.(); true");
    await sleep(200);
    const cur = await fieldNow();
    const blurred = cur.active !== "field-text" && cur.active !== "field-line" && cur.active !== "field-secret";
    const at = await kb.find(label);
    if (at) await kb.tap(at[0], at[1], id);
    await sleep(250);
    const now = await fieldNow();
    return {
      blurred,
      found: !!at,
      active: now.active,
      placeholder: now.placeholder,
      autocorrect: now.autocorrect,
      spellcheck: now.spellcheck,
      autocapitalize: now.autocapitalize,
    };
  };
  const o5Room = await openFromPalette("create a room", "Topic", 82);
  const o5Topic = await tapLabel("Topic", 83);
  const o5Name = await tapLabel("Name", 84);
  await kb.key("Escape", "Escape", 27);
  await kb.waitGone("Topic", 5000);
  const o5Poll = await openFromPalette("start a poll", "Question", 85);
  const o5Answer = await tapLabel("Answer 1", 86);
  const o5Question = await tapLabel("Question", 87);
  await kb.screenshot("6n-oneplus-label-tap.png");
  await kb.key("Escape", "Escape", 27);
  await kb.waitGone("Question", 5000);
  const isProse = (f) => f.autocorrect === "on" && f.spellcheck === "true" && f.autocapitalize === "sentences";
  ok("OnePlus O5: a tap on a field's label (Create a room: Topic, Name; the poll: Answer 1, Question) focuses #field-line with prose attrs",
    o5Room && o5Topic.blurred && o5Topic.active === "field-line" && o5Topic.placeholder === "Topic" && isProse(o5Topic) &&
    o5Name.blurred && o5Name.active === "field-line" && o5Name.placeholder === "Name" && isProse(o5Name) &&
    o5Poll && o5Answer.blurred && o5Answer.active === "field-line" && o5Answer.placeholder === "Answer" && isProse(o5Answer) &&
    o5Question.blurred && o5Question.active === "field-line" && o5Question.placeholder === "Question" && isProse(o5Question),
    `topic=${o5Topic.active}/${o5Topic.placeholder}/${o5Topic.autocorrect}, name=${o5Name.active}/${o5Name.placeholder}, answer=${o5Answer.active}/${o5Answer.placeholder}, question=${o5Question.active}/${o5Question.placeholder}`);

  // Fix 1 (Report C): at OnePlus geometry (384x725, 15px, 41 cols, 25-col composer box),
  // a full 25-char line "Select these words please" must NOT wrap onto line 2 or scroll
  // scrollTop down, and tapping at chars 5, 12, 20, 8 must move BOTH textarea.selectionStart
  // AND engine cursor to those exact positions (both at 15px and 23px).
  await kb.size(384, 725, true);
  await sleep(250);
  await tapComposer(88);
  await clearField();
  const sample25 = "Select these words please";
  await kb.cmd("Input.insertText", { text: sample25 });
  await kb.waitText(sample25, 5000);
  await sleep(120);
  const boxMetrics15 = await kb.eval(`(() => {
    const ta = document.getElementById('field-text');
    return { scrollTop: ta.scrollTop, scrollHeight: ta.scrollHeight, clientHeight: ta.clientHeight };
  })()`);
  const tapPositions15 = [];
  for (const pos of [5, 12, 20, 8]) {
    const pt = await kb.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      for (const row of g.children) {
        const cells = [...row.children];
        const line = cells.map(s => s.textContent || ' ').join('');
        const idx = line.indexOf(${JSON.stringify(sample25)});
        if (idx >= 0) {
          const r = cells[idx + ${pos}].getBoundingClientRect();
          return { x: r.left + r.width * 0.25, y: r.top + r.height * 0.5, startCol: idx };
        }
      }
      return null;
    })()`);
    if (pt) {
      await kb.tap(pt.x, pt.y, 90 + pos);
      await sleep(120);
      const st = await fieldNow();
      const cur = await kb.gridCursor();
      tapPositions15.push({ pos, sel: st.start, curX: cur?.x ?? -1, expectedX: pt.startCol + pos });
    }
  }
  await kb.cmd("Input.insertText", { text: "!" });
  await sleep(100);
  const afterInsertAt8 = (await fieldNow()).value;
  const caret15Ok = boxMetrics15.scrollTop === 0 &&
    boxMetrics15.scrollHeight <= boxMetrics15.clientHeight + 2 &&
    tapPositions15.length === 4 &&
    tapPositions15.every((p) => p.sel === p.pos && p.curX === p.expectedX) &&
    afterInsertAt8 === "Select t!hese words please";
  ok("OnePlus Fix 1 (15px, 25-col box): 25-char line stays single-line (scrollTop=0) and taps at 5,12,20,8 place caret & insert accurately",
    caret15Ok,
    `scroll=${boxMetrics15.scrollTop}/${boxMetrics15.scrollHeight}vs${boxMetrics15.clientHeight}, taps=${JSON.stringify(tapPositions15)}, inserted=${JSON.stringify(afterInsertAt8)}`);
  await clearField();

  // Step text size to 23px via F2 Settings ("Text size") -> check Fix 4 (27-col keybar keeps
  // ≡ Esc Ctl Alt ↵ ← ↑ ↓ → Pst) AND Fix 1 at 23px (wrapped multi-line tap accuracy).
  const stepTextSize = async (steps) => {
    await kb.key("F2", "F2", 113);
    await kb.waitText("Text size", 5000);
    for (let i = 0; i < 8; i++) {
      if ((await kb.text()).includes("› Text size")) break;
      await kb.key("ArrowDown", "ArrowDown", 40);
      await sleep(40);
    }
    const key = steps > 0 ? ["ArrowRight", 39] : ["ArrowLeft", 37];
    for (let i = 0; i < Math.abs(steps); i++) {
      await kb.key(key[0], key[0], key[1]);
      await sleep(30);
    }
    await kb.key("Escape", "Escape", 27);
    await kb.waitGone("Text size", 5000);
    await sleep(200);
  };
  await stepTextSize(8); // 15 -> 23px
  const g23 = await kb.waitGeometry((x) => x.columns >= 25 && x.columns <= 29 && fits(x));
  await sleep(100);
  const kb23 = await kb.keybarState();
  const kb23Keys = ["palette", "esc", "ctrl", "alt", "enter", "left", "up", "down", "right", "paste"];
  const kb23All = kb23Keys.every((k) => Array.isArray(kb23.keys[k]));
  const kb23RightHittable = kb23.keys.right ? await kb.eval(`(() => {
    const el = document.elementFromPoint(${kb23.keys.right[0]}, ${kb23.keys.right[1]});
    return !!el && document.getElementById('term')?.contains(el) === true;
  })()`) : false;
  ok("OnePlus Fix 4 (384px at 23px, ~27 cols): key bar drops Tab first and keeps ≡ Esc Ctl Alt ↵ ← ↑ ↓ → Pst visible & hittable",
    g23.columns >= 25 && g23.columns <= 29 && kb23.visible && kb23All &&
    kb23.cols.tab === undefined && kb23.paste?.label === "Pst" && kb23RightHittable,
    `${sizeNote(g23)}, cols=${JSON.stringify(kb23.cols)}, line=${JSON.stringify(kb23.line)}`);

  const sample23 = "Select bright words please";
  await tapComposer(115);
  await kb.cmd("Input.insertText", { text: sample23 });
  await kb.waitText("words", 5000);
  await sleep(120);
  const tap23 = await kb.eval(`(() => {
    const g = ${GRID}; if (!g) return null;
    for (const row of g.children) {
      const cells = [...row.children];
      const line = cells.map(s => s.textContent || ' ').join('');
      const idx = line.indexOf('words');
      if (idx >= 0) {
        const r = cells[idx + 2].getBoundingClientRect(); // 'r' in 'words' -> char 16
        return { x: r.left + r.width * 0.25, y: r.top + r.height * 0.5, col: idx + 2 };
      }
    }
    return null;
  })()`);
  let tap23Sel = -1;
  let tap23CurX = -1;
  if (tap23) {
    await kb.tap(tap23.x, tap23.y, 116);
    await sleep(120);
    tap23Sel = (await fieldNow()).start;
    tap23CurX = (await kb.gridCursor())?.x ?? -1;
  }
  ok("OnePlus Fix 1 (23px): wrapped multi-line tap in composer places caret & cursor accurately",
    !!tap23 && tap23Sel === 16 && tap23CurX === tap23.col,
    `sel=${tap23Sel}, curX=${tap23CurX}/${tap23?.col}`);
  await clearField();
  await stepTextSize(-8); // 23 -> 15px
  await kb.waitGeometry((x) => x.columns >= 40 && fits(x));
  await sleep(100);

  // Fix 6 (Report F): Room info & "▸ Room settings" on phone viewport (384x725):
  // - Opening Room info (from Palette AND from closed keyboard) does NOT auto-focus Filter
  // - Tapping "▸ Room settings" keeps keyboard closed
  // - Tapping "Members" filter focuses field-line (type=search, no password input); tapping "▸ Room settings" blurs it again.
  await tapMessage(117);
  await sleep(150);
  const openRoomInfoFromPalette = await openFromPalette("room info", "Room info", 118);
  await sleep(150);
  const infoFromPalFocus = (await fieldNow()).active;
  const settingsExpandPt = await kb.find("Room settings");
  if (settingsExpandPt) await kb.tap(settingsExpandPt[0], settingsExpandPt[1], 119);
  const whoCanJoinShown = await kb.waitText("Who can join", 5000);
  await sleep(150);
  const afterExpandFocus = (await fieldNow()).active;
  const settingsCollapsePt = await kb.find("Room settings");
  if (settingsCollapsePt) await kb.tap(settingsCollapsePt[0], settingsCollapsePt[1], 120);
  const whoCanJoinGone = await kb.waitGone("Who can join", 5000);
  await sleep(150);
  const membersFilterPt = (await kb.find("type to filter")) ?? (await kb.find("Members  ⌕"));
  if (membersFilterPt) await kb.tap(membersFilterPt[0], membersFilterPt[1], 121);
  await sleep(150);
  const afterMembersState = await fieldNow();
  const afterMembersFocus = afterMembersState.active;
  const settingsReexpandPt = await kb.find("Room settings");
  if (settingsReexpandPt) await kb.tap(settingsReexpandPt[0], settingsReexpandPt[1], 122);
  const whoCanJoinReopened = await kb.waitText("Who can join", 5000);
  await sleep(150);
  const afterCollapseFocus = (await fieldNow()).active;
  await kb.key("Escape", "Escape", 27);
  await kb.waitGone("Room info", 5000);
  // Also verify opening Room info when keyboard starts closed (tapping Room info in palette).
  await kb.pressBar("palette", 123);
  await kb.waitText("Command palette", 5000);
  await kb.cmd("Input.insertText", { text: "room info" });
  await sleep(150);
  const infoPalRow = await kb.find("Room info");
  if (infoPalRow) await kb.tap(infoPalRow[0], infoPalRow[1], 124);
  const infoFromClosedOpen = await kb.waitText("Room info", 5000);
  await sleep(150);
  const infoFromClosedFocus = (await fieldNow()).active;
  await kb.key("Escape", "Escape", 27);
  await kb.waitGone("Room info", 5000);
  const notFieldId = (id) => id !== "field-text" && id !== "field-line" && id !== "field-secret";
  ok("OnePlus Fix 6: Room info & Room settings never auto-focus Filter, Members filter tap focuses search #field-line, and non-text row blurs",
    openRoomInfoFromPalette && notFieldId(infoFromPalFocus) &&
    whoCanJoinShown && notFieldId(afterExpandFocus) &&
    whoCanJoinGone && afterMembersFocus === "field-line" &&
    afterMembersState.type === "search" && afterMembersState.inputMode === "search" &&
    !afterMembersState.hasSecret && afterMembersState.passwordCount === 0 &&
    whoCanJoinReopened && notFieldId(afterCollapseFocus) &&
    infoFromClosedOpen && notFieldId(infoFromClosedFocus),
    `pal=${infoFromPalFocus || "-"}, expand=${afterExpandFocus || "-"}, members=${afterMembersFocus || "-"}/${afterMembersState.type}/${afterMembersState.inputMode}/sec=${afterMembersState.hasSecret}, blurOnSettings=${afterCollapseFocus || "-"}, tapOpen=${infoFromClosedFocus || "-"}`);

  // Verify Find in room mounts #field-line with type=search, inputmode=search, enterkeyhint=search, and no password input.
  await kb.key("f", "KeyF", 70, 2);
  const findOpen = await kb.waitText(" Find ", 5000);
  await sleep(100);
  const findState = await fieldNow();
  await kb.key("Escape", "Escape", 27);
  await kb.waitGone(" Find ", 5000);
  ok("mobile keyboard: Find in room mounts #field-line (type=search, inputmode=search, enterkeyhint=search) with no password input",
    findOpen && findState.active === "field-line" &&
    findState.placeholder === "Find in room" &&
    findState.type === "search" && findState.inputMode === "search" &&
    findState.enterHint === "search" && !findState.hasSecret && findState.passwordCount === 0,
    `state=${JSON.stringify(findState)}`);

  await kb.size(390, 844, true);
  await sleep(250);
  await tapComposer(88);

  // Task 188: while the composer draft starts with "/" (a slash command, excluding "//"),
  // phone autocorrect / spellcheck / autocapitalize turn off and flip right back on after.
  await clearField();
  const readCorrections = () => kb.eval(`(() => {
    const ta = document.getElementById('field-text');
    return {
      autocorrect: ta?.getAttribute('autocorrect'),
      spellcheck: ta?.getAttribute('spellcheck'),
      autocapitalize: ta?.getAttribute('autocapitalize'),
      val: ta?.value ?? '',
    };
  })()`);
  const corrPlain = await readCorrections();
  await kb.cmd("Input.insertText", { text: "/goto 2026-11-30" });
  await kb.waitText("/goto 2026-11-30", 5000);
  await sleep(80);
  const corrCmd = await readCorrections();
  await clearField();
  await kb.cmd("Input.insertText", { text: "//literal" });
  await kb.waitText("//literal", 5000);
  await sleep(80);
  const corrEsc = await readCorrections();
  await clearField();
  await kb.cmd("Input.insertText", { text: "/" });
  await sleep(80);
  const corrSlash = await readCorrections();
  await clearField();
  await sleep(80);
  const corrCleared = await readCorrections();
  const isOn = (c) => c.autocorrect === "on" && c.spellcheck === "true" && c.autocapitalize === "sentences";
  const isOff = (c) => c.autocorrect === "off" && c.spellcheck === "false" && c.autocapitalize === "off";
  ok("Task 188: composer disables autocorrect/spellcheck/autocapitalize during /commands and restores after (and for //)",
    isOn(corrPlain) && isOff(corrCmd) && isOn(corrEsc) && isOff(corrSlash) && isOn(corrCleared),
    `plain=${JSON.stringify(corrPlain)}, cmd=${JSON.stringify(corrCmd)}, esc=${JSON.stringify(corrEsc)}, slash=${JSON.stringify(corrSlash)}, cleared=${JSON.stringify(corrCleared)}`);

  const toastBack = await flipSetting(65, "Enter on phones: new line");
  await tapComposer(66);
  const backField = await kb.fieldState();
  const backPrevented = await lineBreak();
  ok("Enter on phones (D5), set back to new line at run time: enterkeyhint is \"enter\" again and the line break is the box's",
    toastBack && backField.ta?.enterHint === "enter" && backPrevented === false,
    `hint=${backField.ta?.enterHint}, beforeinput=${backPrevented}`);
  await kb.close();

  // 1.4.2 (the user's idea): ↵ (Enter) on the key bar, between Alt and ←. With the keyboard
  // closed, the bar's ↓ reaches a Settings entry and ↵ changes it as Enter does, and the
  // keyboard stays closed; in the message box ↵ does what the phone keyboard's Enter does
  // (Settings → Enter on phones: a line break by default, or send), and Alt then ↵ is a
  // line break either way.
  const ek = await Page.open("enter-key-phone", null, 390, 844);
  await ek.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await ek.size(390, 844, true);
  await ek.navigate(demoUrl);
  await ek.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on the Enter key phone");
  const ekG = await ek.waitGeometry((x) => x.rows > 25 && fits(x));
  await sleep(100);
  const ekKb = await ek.keybarState();
  const ekAll = ["palette", "esc", "tab", "ctrl", "alt", "enter", "left", "up", "down", "right", "paste"]
    .every((k) => Array.isArray(ekKb.keys[k]));
  ok("Enter key (1.4.2): ↵ sits between Alt and ← as a tile as wide as the arrows, every key kept",
    ekKb.visible && ekAll && ekKb.cols.alt < ekKb.cols.enter && ekKb.cols.enter < ekKb.cols.left &&
    ekKb.enterWidth >= 3 && ekKb.enterWidth === ekKb.arrowWidths[0],
    `${sizeNote(ekG)}, line=${JSON.stringify(ekKb.line)}, enter=${ekKb.enterWidth}, arrows=${JSON.stringify(ekKb.arrowWidths)}`);

  const rowOf = async (label) => (await ek.text()).split("\n").find((l) => l.includes(label)) ?? "";
  const noKeyboard = (f) => f.activeId !== "field-text" && f.activeId !== "field-line" && f.activeId !== "field-secret";
  await ek.key("F2", "F2", 113);
  await ek.waitText("Text size", 5000);
  let reached = false;
  for (let i = 0; i < 40 && !reached; i++) {
    await ek.pressBar("down", 90);
    await sleep(60);
    reached = (await ek.text()).includes("› Enter on phones");
  }
  const ekBefore = await rowOf("Enter on phones");
  const ekFieldBefore = await ek.fieldState();
  await ek.pressBar("enter", 91);
  await sleep(150);
  const ekAfter = await rowOf("Enter on phones");
  const ekFieldAfter = await ek.fieldState();
  await ek.pressBar("enter", 92);
  await sleep(150);
  const ekBack = await rowOf("Enter on phones");
  const ekStillOpen = (await ek.text()).includes("Text size");
  ok("Enter key (1.4.2): with the keyboard closed, the bar's ↓ reaches Settings → Enter on phones and ↵ changes it (and back), the keyboard stays closed",
    reached && ekBefore.includes("new line") && ekAfter.includes("send") && !ekAfter.includes("new line") &&
    ekBack.includes("new line") && ekStillOpen && noKeyboard(ekFieldBefore) && noKeyboard(ekFieldAfter) &&
    noKeyboard(await ek.fieldState()),
    `reached=${reached}, before=${JSON.stringify(ekBefore.trim())}, after=${JSON.stringify(ekAfter.trim())}, back=${JSON.stringify(ekBack.trim())}, active=${ekFieldAfter.activeId || "-"}`);
  await ek.pressBar("esc", 93);
  await ek.waitGone("Text size", 5000);

  // In the message box ↵ does what the phone keyboard's Enter does. By default (new line):
  // a line break at the caret, nothing sent, the keyboard stays open; Alt then ↵ too.
  const ekValue = async (want, ms = 3000) => {
    const end = Date.now() + ms;
    let f = await ek.fieldState();
    while (f.ta?.value !== want && Date.now() < end) {
      await sleep(50);
      f = await ek.fieldState();
    }
    return f;
  };
  const ekCaret = () => ek.eval("document.getElementById('field-text')?.selectionStart ?? -1");
  // The grid (and with it the key bar's Alt) is drawn a frame after the box shows the text.
  const ekAltOff = async (ms = 3000) => {
    const end = Date.now() + ms;
    let kb = await ek.keybarState();
    while (kb.alt?.state !== "off" && Date.now() < end) {
      await sleep(50);
      kb = await ek.keybarState();
    }
    return kb;
  };
  const ekInTimeline = async (needle) => (await ek.text()).split("3 Message")[0].includes(needle);
  const ekTitle = await ek.find("3 Message");
  if (!ekTitle) throw new Error("no message box to tap");
  await ek.tap(ekG.term.left + ekG.columns * 0.5 * ekG.cellW, ekTitle[1] + ekG.cellH, 94);
  await sleep(120);
  await ek.cmd("Input.insertText", { text: "ek-nl-1" });
  await ek.waitText("ek-nl-1", 5000);
  await ek.pressBar("enter", 95);
  const ekBreak = await ekValue("ek-nl-1\n");
  const ekBreakCaret = await ekCaret();
  await ek.cmd("Input.insertText", { text: "ek-nl-2" });
  await ek.waitText("ek-nl-2", 5000);
  const ekTyped = await ekValue("ek-nl-1\nek-nl-2");
  await ek.pressBar("alt", 96);
  await sleep(80);
  await ek.pressBar("enter", 97);
  const ekAltBreak = await ekValue("ek-nl-1\nek-nl-2\n");
  const ekAltSpent = await ekAltOff();
  await ek.cmd("Input.insertText", { text: "ek-nl-3" });
  await ek.waitText("ek-nl-3", 5000);
  const ekThree = await ekValue("ek-nl-1\nek-nl-2\nek-nl-3");
  const ekNotSent = !(await ekInTimeline("ek-nl-1"));
  ok("Enter key (1.4.2): in the message box the bar's ↵ is a line break at the caret, as the phone keyboard's Enter (Enter on phones: new line), nothing sent, the keyboard stays open; Alt then ↵ too",
    ekBreak.ta?.value === "ek-nl-1\n" && ekBreakCaret === 8 && ekBreak.activeId === "field-text" &&
    ekTyped.ta?.value === "ek-nl-1\nek-nl-2" && ekAltBreak.ta?.value === "ek-nl-1\nek-nl-2\n" &&
    ekAltSpent.alt?.state === "off" && ekThree.ta?.value === "ek-nl-1\nek-nl-2\nek-nl-3" &&
    ekThree.activeId === "field-text" && ekNotSent,
    `break=${JSON.stringify(ekBreak.ta?.value)}@${ekBreakCaret}/${ekBreak.activeId}, typed=${JSON.stringify(ekTyped.ta?.value)}, alt=${JSON.stringify(ekAltBreak.ta?.value)}/${ekAltSpent.alt?.state}, three=${JSON.stringify(ekThree.ta?.value)}/${ekThree.activeId}, notSent=${ekNotSent}`);

  // Settings → Enter on phones: send, with the bar's ↓ and ↵ as above. Then ↵ sends from the
  // message box and keeps the keyboard, and Alt then ↵ is still a line break, nothing sent.
  await ek.key("F2", "F2", 113);
  await ek.waitText("Text size", 5000);
  let ekToSend = (await ek.text()).includes("› Enter on phones");
  for (let i = 0; i < 40 && !ekToSend; i++) {
    await ek.pressBar("down", 98);
    await sleep(60);
    ekToSend = (await ek.text()).includes("› Enter on phones");
  }
  await ek.pressBar("enter", 99);
  await sleep(150);
  const ekSendRow = await rowOf("Enter on phones");
  await ek.pressBar("esc", 100);
  await ek.waitGone("Text size", 5000);
  // A tap past the end of the draft's last line opens the keyboard with the caret at its end.
  const ekLast = await ek.find("ek-nl-3");
  if (!ekLast) throw new Error("the draft is not in the message box");
  await ek.tap(ekG.term.left + ekG.columns * 0.5 * ekG.cellW, ekLast[1], 101);
  await sleep(120);
  const ekReopened = await ek.fieldState();
  await ek.pressBar("alt", 102);
  await sleep(80);
  await ek.pressBar("enter", 103);
  const ekSendAlt = await ekValue("ek-nl-1\nek-nl-2\nek-nl-3\n");
  await ek.cmd("Input.insertText", { text: "ek-s-4" });
  await ek.waitText("ek-s-4", 5000);
  const ekFour = await ekValue("ek-nl-1\nek-nl-2\nek-nl-3\nek-s-4");
  const ekFourNotSent = !(await ekInTimeline("ek-nl-1"));
  await ek.pressBar("enter", 104);
  const ekSent = await ek.waitFor((t) => t.split("3 Message")[0].includes("ek-s-4"), "message sent by the bar's ↵ (Enter on phones: send)", 5000);
  const ekAfterSend = await ekValue("");
  ok("Enter key (1.4.2): with Enter on phones: send, the bar's ↵ sends from the message box and keeps the keyboard; Alt then ↵ is still a line break, nothing sent",
    ekToSend && ekSendRow.includes("send") && !ekSendRow.includes("new line") &&
    ekReopened.activeId === "field-text" && ekSendAlt.ta?.value === "ek-nl-1\nek-nl-2\nek-nl-3\n" &&
    ekFour.ta?.value === "ek-nl-1\nek-nl-2\nek-nl-3\nek-s-4" && ekFourNotSent &&
    ekSent && ekAfterSend.ta?.value === "" && ekAfterSend.activeId === "field-text",
    `reached=${ekToSend}, row=${JSON.stringify(ekSendRow.trim())}, reopened=${ekReopened.activeId || "-"}, alt=${JSON.stringify(ekSendAlt.ta?.value)}, four=${JSON.stringify(ekFour.ta?.value)}, notSent=${ekFourNotSent}, sent=${ekSent}, after=${JSON.stringify(ekAfterSend.ta?.value)}/${ekAfterSend.activeId}`);
  // The page had a browser context of its own and closes now: no later check reads "send".
  await ek.close();
}

// --- 2f. The doctor's caches (docs/WEB-PHASE-3.md, B4) ---------------------------------

if (part("doctor")) {
  // In ?demo: the doctor opens, the site's storage estimate resolves, nothing is missing.
  const dr = await Page.open("doctor-demo", null, 390, 844);
  await dr.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await dr.size(390, 844, true);
  await dr.navigate(demoUrl);
  await dr.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn for the doctor");
  await dr.pressBar("palette", 80);
  await dr.waitText("Command palette", 5000);
  await dr.cmd("Input.insertText", { text: "what the app found" });
  await dr.waitText("What the app found here", 5000);
  await dr.key("Enter", "Enter", 13);
  const demoOpened = await dr.waitText("What the app found", 5000);
  const demoCaches = await dr.waitFor((t) => t.includes("Caches") && t.includes("Site storage"), "the Caches section", 5000);
  const demoResolved = await dr.waitFor((t) => /Site storage\s+\S/.test(t) && !t.includes("measuring"), "the site storage estimate", 10000);
  const demoText = await dr.text();
  const siteLine = demoText.split("\n").find((l) => l.includes("Site storage")) ?? "";
  await dr.screenshot("6j-doctor-demo.png");
  ok("the doctor in ?demo shows the Caches section, the site's storage resolves, and nothing is missing",
    demoOpened && demoCaches && demoResolved && /(of|used|up to|not available)/.test(siteLine) &&
    !demoText.includes("Media cache") && demoText.includes("Nothing is missing"),
    `site=${JSON.stringify(siteLine.trim().slice(0, 60))}`);
  await dr.pressBar("esc", 81);
  const demoClosed = await dr.waitGone("What the app found", 5000);
  ok("the doctor closes with Esc", demoClosed);
  await dr.close();

  if (!sessionUrl) {
    info("the doctor with a session (part 2f) needs a session page URL: skipped");
  } else {
    // Logged in: a room with 300 messages and 5 pictures; the doctor under a 4x slower
    // processor shows the stores, the media cache, the site's storage and the cached media,
    // and the page is timed while it measures.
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
    const makePng = (w, h, shade) => {
      const raw = Buffer.alloc((w * 4 + 1) * h);
      for (let y = 0; y < h; y++) {
        const row = y * (w * 4 + 1);
        for (let x = 0; x < w; x++) {
          const p = row + 1 + x * 4;
          raw[p] = (x * 3 + shade) & 255; raw[p + 1] = (y * 3 + shade * 2) & 255; raw[p + 2] = shade; raw[p + 3] = 255;
        }
      }
      const ihdr = Buffer.alloc(13);
      ihdr.writeUInt32BE(w, 0);
      ihdr.writeUInt32BE(h, 4);
      ihdr[8] = 8; ihdr[9] = 6;
      return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), pngChunk("IHDR", ihdr),
        pngChunk("IDAT", deflateSync(raw)), pngChunk("IEND", Buffer.alloc(0))]);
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
      return { ok: res.ok, status: res.status, json: await res.json().catch(() => null) };
    };
    secret("bobpass");
    const bob = (await cs("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user: "bob" },
      password: "bobpass",
      initial_device_display_name: "smoke doctor setup",
    })).json;
    const bobToken = bob?.access_token ?? "";
    if (bobToken) secret(bobToken);
    if (bob?.device_id) secrets.push(bob.device_id);
    let roomId = null;
    let doctorToken = "";
    try {
      const created = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
        name: "Doctor Cache Room",
        preset: "private_chat",
      });
      roomId = created.json?.room_id ?? null;
      const encRoom = encodeURIComponent(roomId ?? "");
      const tag = Date.now();
      for (let start = 1; roomId && start <= 295; start += 16) {
        const batch = [];
        for (let i = start; i < Math.min(start + 16, 296); i++) {
          batch.push(cs("PUT", `/_matrix/client/v3/rooms/${encRoom}/send/m.room.message/doc-${tag}-${i}`, bobToken, {
            msgtype: "m.text",
            body: `doctor-cache-message ${i}`,
          }));
        }
        await Promise.all(batch);
      }
      for (let n = 1; roomId && n <= 5; n++) {
        const png = makePng(160, 120, 40 * n);
        const up = await cs("POST", `/_matrix/media/v3/upload?filename=doctor-${n}.png`, bobToken, png, "image/png");
        await cs("PUT", `/_matrix/client/v3/rooms/${encRoom}/send/m.room.message/docp-${tag}-${n}`, bobToken, {
          msgtype: "m.image",
          body: `doctor-${n}.png`,
          url: up.json?.content_uri,
          info: { mimetype: "image/png", w: 160, h: 120, size: png.length },
        });
      }

      const live = await Page.open("doctor-session", sessionUrl, 1280, 800);
      try {
        await live.waitText("Log in to Matrix", 60000);
        await live.clearField();
        await live.type(homeserver);
        await live.key("Tab", "Tab", 9);
        await live.type("bob");
        await live.key("Tab", "Tab", 9);
        await live.type("bobpass");
        await live.key("Enter", "Enter", 13);
        // What bob's account puts over everything by itself (OFFERS) goes away first,
        // or it takes the room filter's keys.
        const syncedLive = await live.waitFor((t) => isSyncedScreen(t), "the doctor session's sync", 60000) &&
          (await afterLogin(live, "bob"));
        const doctorRec = (await live.eval(`(() => { try { return JSON.parse(localStorage.getItem('mr.session')); } catch (e) { return null; } })()`));
        if (doctorRec) {
          secret(doctorRec.store, doctorRec.tokens?.access, doctorRec.tokens?.refresh);
          secrets.push(doctorRec.user, doctorRec.device);
          doctorToken = doctorRec.tokens?.access ?? "";
        }
        await live.key("k", "KeyK", 75, 2);
        await sleep(100);
        await live.type("Doctor Cache Room");
        await live.waitFor((t) => t.split("\n").slice(2).some((l) => l.slice(0, 26).includes("Doctor Cache")),
          "the doctor room in the list", 8000);
        await live.key("Enter", "Enter", 13);
        const opened = await live.waitFor((t) => t.includes("#Doctor Cache Room") &&
          (t.includes("doctor-cache-message 295") || t.includes("doctor-5.png") || t.includes("doctor-cache-message")),
          "the doctor room's newest messages", 30000);
        // Scroll back so the older messages are loaded and cached too (the first load only
        // brings the newest), then to the newest again, whose pictures load and are cached.
        const spot = await live.find("doctor-cache-message");
        if (spot) await live.click(spot[0], spot[1]);
        let oldestSeen = 0;
        for (let step = 0; step < 60; step++) {
          const numbers = [...(await live.text()).matchAll(/doctor-cache-message (\d+)/g)].map((m) => Number(m[1]));
          if (numbers.length) oldestSeen = Math.min(...numbers);
          if (oldestSeen > 0 && oldestSeen <= 20) break;
          await live.key("PageUp", "PageUp", 33);
          await sleep(300);
        }
        await live.key("End", "End", 35);
        await sleep(3000);
        info(`doctor room: scrolled back to message ${oldestSeen} of 295`);

        // The phone's profile: its size and a processor 4 times slower.
        await live.size(390, 844, true);
        await sleep(300);
        await live.cmd("Emulation.setCPUThrottlingRate", { rate: 4 });
        await live.eval(`(() => {
          window.__doc = { maxFrameGap: 0, maxLongTask: 0, longTasks: 0 };
          let last = performance.now();
          const tick = (now) => {
            window.__doc.maxFrameGap = Math.max(window.__doc.maxFrameGap, now - last);
            last = now;
            requestAnimationFrame(tick);
          };
          requestAnimationFrame(tick);
          try {
            new PerformanceObserver((list) => {
              for (const e of list.getEntries()) {
                window.__doc.longTasks++;
                window.__doc.maxLongTask = Math.max(window.__doc.maxLongTask, e.duration);
              }
            }).observe({ type: "longtask" });
          } catch (e) {}
          return true;
        })()`);
        await sleep(300);
        await live.key("p", "KeyP", 80, 2);
        await live.waitText("Command palette", 10000);
        await live.type("what the app found");
        await live.waitText("What the app found here", 10000);
        // Timed from here: only opening the doctor and what it measures.
        await sleep(400);
        await live.eval("window.__doc.maxFrameGap = 0; window.__doc.maxLongTask = 0; window.__doc.longTasks = 0; true");
        const started = Date.now();
        await live.key("Enter", "Enter", 13);
        const showed = await live.waitText("What the app found", 10000);
        // On a phone the Caches section ends below the first screen (since 1.6 the push row
        // and its hint come before it), and End stays in the phone's text field: ↓ while it
        // waits, so the end, with Cached media, is in view as the rows grow.
        const scrolledUntil = async (test, what, ms) => {
          const end = Date.now() + ms;
          let text = "";
          while (Date.now() < end) {
            for (let i = 0; i < 4; i++) await live.key("ArrowDown", "ArrowDown", 40);
            text = await live.text().catch(() => "");
            if (test(text)) return true;
            await sleep(400);
          }
          info(`[doctor-session] timed out waiting for ${what}; top line: ${text.split("\n")[0]?.trim()}`);
          return false;
        };
        // Everything measured resolves: no row still says "measuring…".
        const resolved = await scrolledUntil((t) => t.includes("Cached media") && t.includes("Site storage") &&
          t.includes("Media cache") && !t.includes("measuring"), "the doctor's measurements", 60000);
        const wallMs = Date.now() - started;
        await sleep(300);
        const stats = await live.eval("window.__doc");
        await live.cmd("Emulation.setCPUThrottlingRate", { rate: 1 });
        const lines = await live.text();
        // Without the frame of the popup: what a narrow screen wraps reads on.
        const squashed = lines.replace(/[│╭╮╰╯─\s]+/g, " ");
        const cached = lines.split("\n").find((l) => l.includes("Cached media")) ?? "";
        const mediaCache = lines.split("\n").find((l) => l.includes("Media cache")) ?? "";
        await live.screenshot("6k-doctor-session.png");
        const items = Number(/\((\d+) items?\)/.exec(cached)?.[1] ?? 0);
        info(`doctor at 4x: wall ${wallMs} ms, longest frame gap ${Math.round(stats?.maxFrameGap ?? -1)} ms, ` +
          `longest long task ${Math.round(stats?.maxLongTask ?? -1)} ms (${stats?.longTasks ?? "?"} long tasks), ` +
          `scrolled back to ${oldestSeen}, ` +
          `cached media line ${JSON.stringify(cached.trim().slice(0, 60))}`);
        ok("the doctor in a live session (phone, 4x slower): the stores, the cached media and the site's storage resolve",
          syncedLive && !!opened && showed && resolved && items >= 1 && !/\b0 B \(/.test(cached) &&
          !/Media cache\s+0 B/.test(mediaCache) && squashed.includes("Other stores") &&
          squashed.includes("cannot be measured here"),
          `items=${items}, media=${JSON.stringify(mediaCache.trim().slice(0, 40))}, other=${squashed.includes("cannot be measured here")}`);
        // Closed and opened again: it measures again, and the page is fine.
        await live.key("Escape", "Escape", 27);
        await live.waitGone("What the app found", 5000);
        await live.key("p", "KeyP", 80, 2);
        await live.waitText("Command palette", 10000);
        await live.type("what the app found");
        await live.waitText("What the app found here", 10000);
        await live.key("Enter", "Enter", 13);
        await live.waitText("What the app found", 10000);
        const again = await scrolledUntil((t) => t.includes("Cached media") && !t.includes("measuring"), "the second measuring", 60000);
        ok("the doctor opened again measures again", again);
        await live.key("Escape", "Escape", 27);
      } finally {
        await live.close();
      }
    } finally {
      if (roomId) {
        const encRoom = encodeURIComponent(roomId);
        await cs("POST", `/_matrix/client/v3/rooms/${encRoom}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encRoom}/forget`, bobToken, {}).catch(() => {});
      }
      if (bobToken) await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
      // The browser's own device, so no stale one is left on the account.
      if (doctorToken) await cs("POST", "/_matrix/client/v3/logout", doctorToken, {}).catch(() => {});
    }
  }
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
      field: bg('field'),
      fieldText: bg('field-text'),
      send: bg('field-send'),
      metaLight,
      metaDark,
    };
  })()`;

  // Empty mr.config + prefers-color-scheme: light -> default partner is rat-light (newsprint
  // paper #f4f1ea / surface #e9e5da), and both the grid (including its phone key bar) and
  // the page frame (body, #bar, theme-color) follow rat-light; switching to dark moves
  // both back to rat-dark (#16161d / #1f1f28).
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
  const lightKb = await frame.keybarState();
  ok("with empty mr.config on light scheme, grid, key bar, and page chrome follow rat-light paper",
    lightGrid === "rgb(244, 241, 234)" && lightChrome.body === "rgb(244, 241, 234)" &&
    lightChrome.bar === "rgb(233, 229, 218)" &&
    lightKb.visible && lightKb.aboveComposer &&
    lightChrome.metaLight === "#f4f1ea" && lightChrome.metaDark === "#f4f1ea",
    `grid=${lightGrid}, bar=${lightChrome.bar}, kbEsc=${lightKb.esc?.bg}, meta=${lightChrome.metaLight}`);
  await frame.screenshot("8b-rat-light-phone.png");

  await frame.scheme("dark");
  let darkGrid = lightGrid;
  for (let i = 0; i < 50 && darkGrid !== "rgb(22, 22, 29)"; i++) {
    await sleep(100);
    darkGrid = await frame.background();
  }
  const darkChrome = await frame.eval(chromeColors);
  const darkKb = await frame.keybarState();
  ok("switching to dark moves grid, key bar, and page chrome to rat-dark",
    darkGrid === "rgb(22, 22, 29)" && darkChrome.body === "rgb(22, 22, 29)" &&
    darkChrome.bar === "rgb(31, 31, 40)" &&
    darkKb.visible && darkKb.esc?.bg !== lightKb.esc?.bg &&
    darkChrome.metaDark === "#16161d" && darkChrome.metaLight === "#16161d",
    `grid=${darkGrid}, bar=${darkChrome.bar}, kbEsc=${darkKb.esc?.bg}, meta=${darkChrome.metaDark}`);

  // Restored S4 case: visible #field bar (mr.text_field=always) follows theme colours for
  // #field, #field-text, and #field-send (both disabled surface-high and enabled primary)
  // in rat-light and rat-dark.
  await frame.eval("localStorage.setItem('mr.text_field', 'always')");
  await frame.scheme("light");
  await frame.navigate(demoUrl);
  await frame.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "bar mode in rat-light");
  let barLightGrid = await frame.background();
  for (let i = 0; i < 40 && barLightGrid !== "rgb(244, 241, 234)"; i++) {
    await sleep(100);
    barLightGrid = await frame.background();
  }
  const barLightDisabled = await frame.eval(chromeColors);
  await frame.eval("document.getElementById('field-text').focus(); true");
  await frame.cmd("Input.insertText", { text: "a" });
  await sleep(80);
  const barLight = await frame.eval(chromeColors);
  await frame.scheme("dark");
  let barDarkGrid = barLightGrid;
  for (let i = 0; i < 50 && barDarkGrid !== "rgb(22, 22, 29)"; i++) {
    await sleep(100);
    barDarkGrid = await frame.background();
  }
  const barDark = await frame.eval(chromeColors);
  ok("visible #field bar (#field, #field-text, #field-send) follows rat-light and rat-dark colours",
    barLightDisabled.send === "rgb(220, 214, 198)" &&
    barLight.field === "rgb(233, 229, 218)" && barLight.fieldText === "rgb(244, 241, 234)" &&
    barLight.send === "rgb(36, 71, 107)" &&
    barDark.field === "rgb(31, 31, 40)" && barDark.fieldText === "rgb(22, 22, 29)" &&
    barDark.send === "rgb(127, 180, 202)",
    `light=(${barLight.field}, ${barLight.fieldText}, dis=${barLightDisabled.send}/en=${barLight.send}), dark=(${barDark.field}, ${barDark.fieldText}, ${barDark.send})`);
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
  const synced = (t) => isSyncedScreen(t);
  const loggedIn = await page.waitFor(synced, "the synced room list", 60000);
  ok("a password login shows the room list", loggedIn);
  // What the account's state offers by itself (OFFERS) goes away before any key: "Set up
  // recovery" for this login (its stores remember it, so the reloads, the second page
  // and the soft logout below never meet it again), "Unlock encrypted history" for this
  // start (afterStart puts it away at the next ones).
  const firstOffer = await putAwayOffers(page);
  offersSeen.set("alice", firstOffer.offer ?? "");
  ok("what a fresh login puts over everything by itself (an offer to set up recovery, or to unlock with the recovery key) goes away with Esc",
    firstOffer.free, firstOffer.offer ?? "nothing offered");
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

  // Notifications through the active service worker (step 18 part 2):
  // 1) Message in another room calls registration.showNotification with terminal title/body,
  //    icon-192.png and badge-96.png.
  // 2) Clicking the notification (real sw.js notificationclick) closes it, focuses and opens that room.
  // 3) notification_preview = false hides sender, room and message text.
  // 4) Without an active worker: falls back to new Notification (with onclick), and when
  //    new Notification throws (Android Chrome) reports cleanly once without panicking.
  {
    const hsCall = async (method, path, token, body = undefined) => {
      const headers = { "Content-Type": "application/json" };
      if (token) headers.Authorization = `Bearer ${token}`;
      const res = await fetch(`${homeserver}${path}`, {
        method,
        headers,
        body: body === undefined ? undefined : JSON.stringify(body),
      });
      return { ok: res.ok, status: res.status, json: await res.json().catch(() => ({})) };
    };
    const currentToken = (await page.eval(read)).r?.tokens?.access;
    const bobLogin = await hsCall("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user: "bob" },
      password: "bobpass",
      initial_device_display_name: "smoke notify sender",
    });
    const bobToken = bobLogin.json?.access_token;
    const bobUserId = bobLogin.json?.user_id;
    secret("bobpass");
    if (bobToken) secret(bobToken);
    let txn = 1;
    const bobSend = (roomId, body) =>
      hsCall(
        "PUT",
        `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/send/m.room.message/smoke-notify-${Date.now()}-${txn++}`,
        bobToken,
        { msgtype: "m.text", body },
      );
    let loungeId = null;
    let awayId = null;
    let secondId = null;
    try {
      const joined = await hsCall("GET", "/_matrix/client/v3/joined_rooms", currentToken);
      for (const roomId of joined.json?.joined_rooms ?? []) {
        const nameRes = await hsCall(
          "GET",
          `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/state/m.room.name`,
          currentToken,
        );
        if (nameRes.json?.name === "Test Lounge") {
          loungeId = roomId;
          break;
        }
      }
      if (loungeId && bobToken) {
        await hsCall("POST", `/_matrix/client/v3/join/${encodeURIComponent(loungeId)}`, bobToken, {});
      }
      const awayRes = await hsCall("POST", "/_matrix/client/v3/createRoom", currentToken, {
        name: "Notice Away",
      });
      awayId = awayRes.json?.room_id ?? null;
      const secondRes = await hsCall("POST", "/_matrix/client/v3/createRoom", currentToken, {
        name: "Notice Second",
        invite: bobUserId ? [bobUserId] : [],
      });
      secondId = secondRes.json?.room_id ?? null;
      if (secondId && bobToken) {
        await hsCall("POST", `/_matrix/client/v3/join/${encodeURIComponent(secondId)}`, bobToken, {});
      }

      await send("Browser.grantPermissions", {
        permissions: ["notifications"],
        origin: homeserver,
        browserContextId: page.browserContextId,
      });

      const openRoomOn = async (targetPage, roomName) => {
        // An offer of the account's that is on screen now goes first (OFFERS).
        await putAwayOffers(targetPage, 0);
        // Use the room filter (Ctrl-K) with a lowercase query so the filtered room sits
        // at cursor 0 regardless of invites above joined rooms, then press Enter to open it.
        await targetPage.key("k", "KeyK", 75, 2);
        await targetPage.type(roomName.toLowerCase());
        const listed = await targetPage.waitText(roomName, 30000);
        if (listed) {
          await targetPage.key("Enter", "Enter", 13);
        }
        const opened = await targetPage.waitFor(
          (t) => t.split("\n")[0].includes(roomName),
          `${roomName} header`,
          15000,
        );
        // Clear the filter so the sidebar is back to normal.
        await targetPage.key("k", "KeyK", 75, 2);
        await targetPage.key("Escape", "Escape", 27);
        return opened;
      };
      const openRoom = (roomName) => openRoomOn(page, roomName);
      const clickActionLog = [];
      const fireSwNoticeClick = async (extraCode = "") => {
        const res = await evalInWorker(
          page.browserContextId,
          homeserver,
          `(async () => {
            const notes = await self.registration.getNotifications();
            if (notes.length === 0) return { found: 0, remaining: 0, waited: 0, focusCalls: 0, openWindowCalls: 0 };
            const n = notes[notes.length - 1];
            const ev = new NotificationEvent("notificationclick", { notification: n });
            // Script-constructed ExtendableEvents forbid native waitUntil; capture the
            // promise sw.js hands to waitUntil and await it directly.
            const waited = [];
            ev.waitUntil = (p) => waited.push(Promise.resolve(p));
            let focusCalls = 0;
            let openWindowCalls = 0;
            let dispatchAt = 0;
            let firstFocusElapsedMs = null;
            const origFocus = typeof WindowClient !== "undefined" ? WindowClient.prototype.focus : null;
            const origOpen = self.clients.openWindow;
            if (origFocus) {
              WindowClient.prototype.focus = function () {
                focusCalls++;
                if (firstFocusElapsedMs === null && dispatchAt > 0) {
                  firstFocusElapsedMs = Math.round(performance.now() - dispatchAt);
                }
                return origFocus.apply(this, arguments);
              };
            }
            self.clients.openWindow = function () {
              openWindowCalls++;
              return origOpen.apply(this, arguments);
            };
            try {
              ${extraCode}
              dispatchAt = performance.now();
              self.dispatchEvent(ev);
              await Promise.all(waited);
            } finally {
              if (origFocus) WindowClient.prototype.focus = origFocus;
              self.clients.openWindow = origOpen;
            }
            const after = await self.registration.getNotifications();
            return { found: notes.length, remaining: after.length, waited: waited.length, focusCalls, openWindowCalls, firstFocusElapsedMs };
          })()`,
        );
        if (res && res.found > 0) {
          clickActionLog.push({ focusCalls: res.focusCalls, openWindowCalls: res.openWindowCalls });
        }
        return res;
      };
      const installShowSpy = (targetPage = page) =>
        targetPage.eval(`(() => {
          window.__shown = [];
          window.__shownDone = 0;
          window.__shownRejected = 0;
          if (!window.__origShowNotification) {
            window.__origShowNotification = ServiceWorkerRegistration.prototype.showNotification;
          }
          const origShow = window.__origShowNotification;
          ServiceWorkerRegistration.prototype.showNotification = function (title, options) {
            window.__shown.push({ title, options, at: Date.now() });
            return Promise.resolve(origShow.apply(this, arguments))
              .catch((err) => { window.__shownRejected++; throw err; })
              .finally(() => { window.__shownDone++; });
          };
          return true;
        })()`);
      const waitShown = async (count = 1, timeout = 25000) => {
        const end = Date.now() + timeout;
        while (Date.now() < end) {
          const st = await page.eval("({ n: window.__shown?.length ?? 0, done: window.__shownDone ?? 0 })");
          if (st.n >= count && st.done >= count) return page.eval("window.__shown");
          await sleep(100);
        }
        return page.eval("window.__shown ?? []");
      };

      // Reload once with permission already granted and SW controlling so App starts with
      // NotificationPermission::Granted and active registration ready.
      await page.navigate(sessionUrl);
      await page.waitFor(synced, "synced with notifications granted", 60000);
      await afterStart(page, "alice");
      const swReady = await page.eval("navigator.serviceWorker.controller !== null");
      await installShowSpy();
      const onAway = await openRoom("Notice Away");
      // Let OwnMembers finish if needed before Bob writes into Test Lounge.
      await sleep(1500);
      const bobProfile = bobUserId
        ? await hsCall("GET", `/_matrix/client/v3/profile/${encodeURIComponent(bobUserId)}/displayname`, bobToken)
        : { json: {} };
      const bobName = bobProfile.json?.displayname || "bob";
      const msg1 = "hello from another room";
      await bobSend(loungeId, msg1);
      const shown1 = await waitShown(1);
      let lastLoungeNoticeAt = Date.now();
      const first = shown1[0] ?? null;
      const expectedIcon = new URL("icons/icon-192.png", sessionUrl).href;
      const expectedBadge = new URL("icons/badge-96.png", sessionUrl).href;
      const titleOk = first?.title === `${bobName} in Test Lounge`;
      const bodyOk = first?.options?.body === msg1;
      const iconsOk =
        first?.options?.icon === expectedIcon && first?.options?.badge === expectedBadge;
      const tag1 = first?.options?.tag ?? "";
      const tagOk =
        typeof tag1 === "string" &&
        tag1.startsWith("mr-room-") &&
        !tag1.includes(loungeId) &&
        first?.options?.renotify === true;
      const dataOk =
        first?.options?.data?.room_id === loungeId && first?.options?.data?.kind === "notice";
      const noticeKey1 = await page.eval("localStorage.getItem('mr.notice_key')");
      const noticeKeyOk = typeof noticeKey1 === "string" && /^[0-9a-f]{64}$/.test(noticeKey1);
      ok(
        "notification in another room goes through active service worker with title, body, icon, badge, keyed opaque tag and renotify",
        swReady && onAway && titleOk && bodyOk && iconsOk && tagOk && dataOk && noticeKeyOk,
        first
          ? `title=${JSON.stringify(first.title)}, tag=${tag1 ? "opaque" : "missing"}, keyLen=${noticeKey1?.length ?? 0}, renotify=${first.options?.renotify}`
          : "no notification",
      );

      // Tag replacing & closing on room open: wait past App's 5 s per-room rate limit, then
      // send a second message in the same room. It reuses the exact same opaque tag (replacing
      // the first so getNotifications({ tag }).length === 1 with the new body), and opening
      // the room directly in the app closes it (length -> 0).
      const waitTagCooldown = 5500 - (Date.now() - lastLoungeNoticeAt);
      if (waitTagCooldown > 0) await sleep(waitTagCooldown);
      const msg1b = "second message replaces same-room tag";
      await bobSend(loungeId, msg1b);
      const shown2 = await waitShown(2);
      lastLoungeNoticeAt = Date.now();
      const secondNote = shown2[1] ?? null;
      const sameTag = !!tag1 && secondNote?.options?.tag === tag1 && secondNote?.options?.renotify === true;
      const liveBeforeOpen = tag1
        ? await evalInWorker(
            page.browserContextId,
            homeserver,
            `(async () => {
              const list = await self.registration.getNotifications({ tag: ${JSON.stringify(tag1)} });
              return { count: list.length, body: list[0]?.body ?? null };
            })()`,
          )
        : { count: -1, body: null };
      const openedLoungeDirect = await openRoom("Test Lounge");
      let countAfterOpen = -1;
      if (tag1) {
        const endClose = Date.now() + 8000;
        while (Date.now() < endClose) {
          countAfterOpen = await evalInWorker(
            page.browserContextId,
            homeserver,
            `(async () => (await self.registration.getNotifications({ tag: ${JSON.stringify(tag1)} })).length)()`,
          );
          if (countAfterOpen === 0) break;
          await sleep(100);
        }
      }
      ok(
        "per-room opaque tag replaces earlier notices and opening the room closes them",
        sameTag && liveBeforeOpen.count === 1 && liveBeforeOpen.body === msg1b && openedLoungeDirect && countAfterOpen === 0,
        `sameTag=${sameTag}, beforeOpen=${liveBeforeOpen.count}/${JSON.stringify(liveBeforeOpen.body)}, opened=${openedLoungeDirect}, afterOpen=${countAfterOpen}`,
      );

      // Forged navigator.serviceWorker messages (null source, wrong origin, non-worker source)
      // must be ignored by the page's listener, while the EXACT same payload from the real
      // active service worker controller (positive control) DOES open the room.
      await openRoom("Notice Away");
      await sleep(500);
      await page.eval(`(() => {
        const payload = { type: "notice-click", kind: "notice", room_id: ${JSON.stringify(loungeId)}, event_id: null, thread: null };
        navigator.serviceWorker.dispatchEvent(new MessageEvent("message", { data: payload, origin: location.origin, source: null }));
        navigator.serviceWorker.dispatchEvent(new MessageEvent("message", { data: payload, origin: location.origin, source: new MessageChannel().port1 }));
        navigator.serviceWorker.dispatchEvent(new MessageEvent("message", { data: payload, origin: "https://evil.example", source: navigator.serviceWorker.controller }));
        return true;
      })()`);
      await sleep(500);
      const stayedOnAwayAfterForge = (await page.text()).split("\n")[0].includes("Notice Away");
      await page.eval(`(() => {
        const payload = { type: "notice-click", kind: "notice", room_id: ${JSON.stringify(loungeId)}, event_id: null, thread: null };
        navigator.serviceWorker.dispatchEvent(new MessageEvent("message", { data: payload, origin: location.origin, source: navigator.serviceWorker.controller }));
        return true;
      })()`);
      const realSourceOpened = await page.waitFor(
        (t) => t.split("\n")[0].includes("Test Lounge"),
        "Test Lounge opened by real controller source (positive control)",
        10000,
      );
      ok(
        "forged serviceWorker message (null source, non-worker source, or wrong origin) is rejected while real controller source opens the room",
        stayedOnAwayAfterForge && realSourceOpened,
        `rejectedForged=${stayedOnAwayAfterForge}, positiveControlOpened=${realSourceOpened}`,
      );
      await openRoom("Notice Away");
      await sleep(500);

      // Multi-window routing (sw.js notice-probe over MessageChannel):
      // 1) With ?demo and an "open elsewhere / Use here" window open alongside the owner `page`,
      //    make a NON-owner (`elsewhereTab`) the focused window so the old focused/visible/first
      //    rule would fail, and verify ONLY `page` receives the click (0 clicks to non-owners).
      // 2) After `elsewhereTab` takes over ("Use here") and `page` stops, focus `?demo` and
      //    verify a second click delivers ONLY to `elsewhereTab` (0 clicks to stopped/`?demo`).
      // 3) Delay the live owner's probe reply past 1 s (1500 ms > PROBE_TIMEOUT_MS): verify
      //    `sw.js` opens ZERO second windows and delivers the click once the owner responds.
      let demoTab = null;
      let elsewhereTab = null;
      try {
        // Open companion tabs in the SAME browser window (`newWindow = false`) so headless
        // Chromium enforces exclusive single-tab focus (`document.hasFocus()` and
        // `WindowClient.focused` / `clients.matchAll` ordering match a real multi-tab browser).
        demoTab = await Page.open("notify-demo", `${sessionUrl}?demo`, 800, 600, "dark", page.context, false);
        await demoTab.waitFor((t) => t.includes("Rooms") && t.includes("design"), "notify demo loaded", 30000);
        elsewhereTab = await Page.open("notify-elsewhere", sessionUrl, 800, 600, "dark", page.context, false);
        await elsewhereTab.waitOverlay((o) => o.shown && o.button !== null, "notify elsewhere overlay");

        const installClickSpy = (tab, role) =>
          tab.eval(`(() => {
            window.__swNoticeClicks = 0;
            window.__smokeRole = ${JSON.stringify(role)};
            if (!window.__swClickSpyInstalled && navigator.serviceWorker) {
              window.__swClickSpyInstalled = true;
              navigator.serviceWorker.addEventListener("message", (ev) => {
                if (ev.data && ev.data.type === "notice-click") window.__swNoticeClicks++;
                if (ev.data && ev.data.type === "smoke-whoami" && ev.ports && ev.ports[0]) {
                  ev.ports[0].postMessage(window.__smokeRole ?? null);
                }
              });
            }
            return true;
          })()`);
        await installClickSpy(demoTab, "demo");
        await installClickSpy(elsewhereTab, "elsewhere");
        await installClickSpy(page, "owner");

        const activateOnly = async (target, allTabs) => {
          for (const t of allTabs) {
            if (t) await t.cmd("Emulation.setFocusEmulationEnabled", { enabled: false }).catch(() => {});
          }
          await send("Target.activateTarget", { targetId: target.targetId });
          await target.cmd("Page.bringToFront");
          await sleep(150);
          // A page busy with its sync can take longer than that to hear that it lost the
          // focus: wait (up to 3 s) until the pages say what the browser did, so that the
          // checks' preconditions below see the focus as it is.
          const hasFocus = (t) => t.eval("document.hasFocus()").catch(() => false);
          for (let i = 0; i < 60; i++) {
            let settled = (await hasFocus(target)) === true;
            for (const t of allTabs) {
              if (settled && t && t !== target) settled = (await hasFocus(t)) !== true;
            }
            if (settled) break;
            await sleep(50);
          }
        };
        const swWindowOrder = () =>
          evalInWorker(
            page.browserContextId,
            homeserver,
            `(async () => {
              const list = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
              const out = [];
              for (const c of list) {
                const role = await new Promise((resolve) => {
                  const ch = new MessageChannel();
                  const timer = setTimeout(() => resolve(null), 500);
                  ch.port1.onmessage = (ev) => { clearTimeout(timer); resolve(ev.data); };
                  try { c.postMessage({ type: "smoke-whoami" }, [ch.port2]); }
                  catch { clearTimeout(timer); resolve(null); }
                });
                out.push({ role, focused: c.focused, vis: c.visibilityState });
              }
              return out;
            })()`,
          );

        // Make non-owner `elsewhereTab` ("Use here") the ONLY focused tab so it sits BEFORE
        // the unfocused owner `page` in `clients.matchAll` order.
        await activateOnly(elsewhereTab, [page, demoTab, elsewhereTab]);
        const elsewhereHasFocus1 = await elsewhereTab.eval("document.hasFocus()");
        const ownerHasFocus1 = await page.eval("document.hasFocus()");
        const demoHasFocus1 = await demoTab.eval("document.hasFocus()");
        const swOrder1 = await swWindowOrder();
        const swElsewhere1 = swOrder1.find((c) => c.role === "elsewhere");
        const swOwner1 = swOrder1.find((c) => c.role === "owner");
        // Diagnostics for a failed precondition: which window each tab is in, and what
        // the page and the worker say of it.
        const windowOf = async (t) => (await send("Browser.getWindowForTarget", { targetId: t.targetId }).catch(() => null))?.windowId ?? null;
        const focusDiag1 = JSON.stringify({
          win: [await windowOf(page), await windowOf(demoTab), await windowOf(elsewhereTab)],
          vis: [await page.eval("document.visibilityState"), await demoTab.eval("document.visibilityState"),
            await elsewhereTab.eval("document.visibilityState")],
          sw: swOrder1,
        });
        const nonOwnerWasFocused1 =
          elsewhereHasFocus1 === true &&
          ownerHasFocus1 === false &&
          demoHasFocus1 === false &&
          swElsewhere1?.focused === true &&
          swOwner1?.focused === false &&
          swOrder1[0]?.role === "elsewhere";

        const waitMultiCooldown = 5500 - (Date.now() - lastLoungeNoticeAt);
        if (waitMultiCooldown > 0) await sleep(waitMultiCooldown);
        const shownBeforeClick = await page.eval("window.__shown.length");
        await bobSend(loungeId, "multi-window click to owner 1");
        await waitShown(shownBeforeClick + 1);
        lastLoungeNoticeAt = Date.now();
        const clickResult = await fireSwNoticeClick();
        // Mirror real WindowClient.focus() so the background owner tab paints its updated frame.
        await activateOnly(page, [page, demoTab, elsewhereTab]);
        const switchedToLounge = await page.waitFor(
          (t) => t.split("\n")[0].includes("Test Lounge"),
          "Test Lounge opened on live owner after notificationclick",
          15000,
        );
        const elsewhereClicks1 = await elsewhereTab.eval("window.__swNoticeClicks");
        const demoClicks1 = await demoTab.eval("window.__swNoticeClicks");
        const ownerClicks1 = await page.eval("window.__swNoticeClicks");
        ok(
          "notificationclick probes top-level windows (Use-here tab focused before owner), skips ?demo and Use-here tabs, and opens the room on the live owner",
          !!clickResult &&
            clickResult.found >= 1 &&
            clickResult.remaining === 0 &&
            clickResult.focusCalls === 1 &&
            clickResult.openWindowCalls === 0 &&
            switchedToLounge &&
            ownerClicks1 === 1 &&
            elsewhereClicks1 === 0 &&
            demoClicks1 === 0 &&
            nonOwnerWasFocused1,
          `found=${clickResult?.found}, remaining=${clickResult?.remaining}, actions(focus=${clickResult?.focusCalls},open=${clickResult?.openWindowCalls}), ownerOpened=${switchedToLounge}, clicks(owner=${ownerClicks1},elsewhere=${elsewhereClicks1},demo=${demoClicks1}), focus(elsewhere=${elsewhereHasFocus1},owner=${ownerHasFocus1},demo=${demoHasFocus1}), swFirst=${swOrder1[0]?.role}${nonOwnerWasFocused1 ? "" : `, ${focusDiag1}`}`,
        );
        await page.cmd("Emulation.setFocusEmulationEnabled", { enabled: true });
        await page.screenshot("9b-notify-clicked.png");

        // Now let elsewhereTab take over so `page` becomes stopped, focus `?demo`, then click
        // a notice while both stopped `page` and focused `?demo` remain open.
        await activateOnly(elsewhereTab, [page, demoTab, elsewhereTab]);
        await installShowSpy(elsewhereTab);
        const takeoverAt = Date.now();
        await elsewhereTab.clickOverlayButton();
        const tookOverNotify = await elsewhereTab.waitFor(synced, "elsewhereTab synced for notify", 60000) &&
          (await afterStart(elsewhereTab, "alice"));
        const takeoverSyncedAt = Date.now();
        const pageStoppedNow = !!(await page.waitOverlay((o) => o.shown, "page stopped after notify takeover"))?.shown;
        const openedAway2 = await openRoomOn(elsewhereTab, "Notice Away");
        await sleep(1500);
        await page.eval("window.__swNoticeClicks = 0");
        await demoTab.eval("window.__swNoticeClicks = 0");
        await elsewhereTab.eval("window.__swNoticeClicks = 0");
        await activateOnly(demoTab, [page, demoTab, elsewhereTab]);
        const demoHasFocus2 = await demoTab.eval("document.hasFocus()");
        const owner2HasFocus2 = await elsewhereTab.eval("document.hasFocus()");
        const stoppedHasFocus2 = await page.eval("document.hasFocus()");
        const swOrder2 = await swWindowOrder();
        const swDemo2 = swOrder2.find((c) => c.role === "demo");
        const swOwner2 = swOrder2.find((c) => c.role === "elsewhere");
        const swStopped2 = swOrder2.find((c) => c.role === "owner");
        const nonOwnerWasFocused2 =
          demoHasFocus2 === true &&
          owner2HasFocus2 === false &&
          stoppedHasFocus2 === false &&
          swDemo2?.focused === true &&
          swOwner2?.focused === false &&
          swStopped2?.focused === false;
        const swNotifCounts = () =>
          evalInWorker(
            page.browserContextId,
            homeserver,
            `(async () => {
              const all = await self.registration.getNotifications();
              return { total: all.length, tagMatch: all.filter((n) => n.tag === ${JSON.stringify(tag1)}).length };
            })()`,
          ).catch(() => ({ total: -1, tagMatch: -1 }));
        const readOwner2Shown = () =>
          elsewhereTab
            .eval(`(() => {
              const s = window.__shown ?? [];
              return {
                n: s.length,
                done: window.__shownDone ?? 0,
                rej: window.__shownRejected ?? 0,
                tagMatch: s.filter((x) => x.options?.tag === ${JSON.stringify(tag1)}).length,
                lastAt: s.length ? s[s.length - 1].at : null,
                swCtrl: navigator.serviceWorker?.controller !== null,
                perm: typeof Notification !== "undefined" ? Notification.permission : "missing",
              };
            })()`)
            .catch(() => ({ n: -1, done: -1, rej: -1, tagMatch: -1, lastAt: null, swCtrl: null, perm: "err" }));
        const swNotesBeforeSend = await swNotifCounts();
        const owner2ShownBefore = await readOwner2Shown();
        const takeoverMsg = "multi-window click after takeover";
        const sendAt = Date.now();
        await bobSend(loungeId, takeoverMsg);
        // Wait for the real SW notification to appear for Test Lounge's tag.
        const waitStart = Date.now();
        const endWaitNote = waitStart + 25000;
        let noteReady = false;
        while (Date.now() < endWaitNote && !noteReady) {
          const n = await evalInWorker(
            page.browserContextId,
            homeserver,
            `(async () => (await self.registration.getNotifications({ tag: ${JSON.stringify(tag1)} })).length)()`,
          );
          if (n >= 1) noteReady = true;
          else await sleep(100);
        }
        const waitedMs = Date.now() - waitStart;
        const click2 = noteReady ? await fireSwNoticeClick() : null;
        await activateOnly(elsewhereTab, [page, demoTab, elsewhereTab]);
        let takeoverDiag = "";
        if (!noteReady) {
          await sleep(200);
          const swNotesAfterWait = await swNotifCounts();
          const owner2ShownAfter = await readOwner2Shown();
          const owner2Text = await elsewhereTab.text().catch(() => "");
          const overlay2 = await elsewhereTab.overlay().catch(() => null);
          const syncStateOf = (t) => {
            if (!t) return "empty";
            if (t.includes("Log in to Matrix") || t.includes("Re-authenticate")) return "login";
            const bottom = t.split("\n").slice(-2).join("\n");
            for (const marker of ["sync error", "connecting…", "offline", "stopped"]) {
              if (bottom.includes(marker)) return marker;
            }
            return isSyncedScreen(t) ? "synced" : "unsynced";
          };
          // Keep row 0 (header) and sidebar-only slices of rows 1..3 so no message text or IDs are logged.
          const topLines = owner2Text
            .split("\n")
            .slice(0, 4)
            .map((line, i) => {
              if (i === 0) return line.trim().slice(0, 100);
              const sep = line.indexOf("│");
              return (sep >= 0 ? line.slice(0, sep) : line).trim().slice(0, 60);
            })
            .filter((line) => line.length > 0);
          const loungeRow = await elsewhereTab
            .eval(`(() => {
              const g = ${GRID};
              if (!g) return { found: false, bold: false, unread: null };
              const rows = [...g.children];
              for (let r = 1; r < rows.length; r++) {
                const cells = [...rows[r].children];
                const text = cells.map((s) => s.textContent || " ").join("");
                const sep = text.indexOf("│");
                const left = sep >= 0 ? text.slice(0, sep) : text;
                let idx = left.indexOf("Test Lounge");
                let matchLen = 11;
                if (idx < 0) {
                  idx = left.indexOf("Test Lou");
                  matchLen = 8;
                }
                if (idx < 0) continue;
                let bold = false;
                let pos = 0;
                for (let c = 0; c < cells.length; c++) {
                  const len = (cells[c].textContent || " ").length;
                  if (pos >= idx && pos < idx + matchLen) {
                    const fw = getComputedStyle(cells[c]).fontWeight;
                    if (fw === "bold" || parseInt(fw, 10) >= 600) {
                      bold = true;
                      break;
                    }
                  }
                  pos += len;
                }
                const after = left.slice(idx + matchLen).trim();
                const badge = after.match(/(@?\\d+\\+?)$/);
                return { found: true, bold, unread: badge ? badge[1] : null };
              }
              return { found: false, bold: false, unread: null };
            })()`)
            .catch(() => ({ found: false, bold: false, unread: null }));
          const diagOpenedLounge = await openRoomOn(elsewhereTab, "Test Lounge").catch(() => false);
          const msgInTimeline =
            diagOpenedLounge &&
            (await elsewhereTab.waitFor((t) => t.includes(takeoverMsg), "takeover message in timeline", 3000));
          const syncSec = ((takeoverSyncedAt - takeoverAt) / 1000).toFixed(1);
          const sendSec = ((sendAt - takeoverAt) / 1000).toFixed(1);
          const endSec = ((Date.now() - takeoverAt) / 1000).toFixed(1);
          const priorAgo =
            owner2ShownBefore.lastAt !== null
              ? `${((sendAt - owner2ShownBefore.lastAt) / 1000).toFixed(1)}s`
              : "none";
          takeoverDiag = `, diag[waited=${waitedMs}ms, sinceTakeover(sync=${syncSec}s,send=${sendSec}s,end=${endSec}s), sync=${syncStateOf(owner2Text)}, openedAway=${openedAway2}, overlay=${overlay2?.shown === true}, swNotes(before=${swNotesBeforeSend.total}/${swNotesBeforeSend.tagMatch},after=${swNotesAfterWait.total}/${swNotesAfterWait.tagMatch}), shown(before=${owner2ShownBefore.n}/${owner2ShownBefore.tagMatch},after=${owner2ShownAfter.n}/${owner2ShownAfter.tagMatch},grew=${owner2ShownAfter.n > owner2ShownBefore.n},done=${owner2ShownAfter.done},rej=${owner2ShownAfter.rej},priorAgo=${priorAgo},swCtrl=${owner2ShownAfter.swCtrl},perm=${owner2ShownAfter.perm}), loungeRow(found=${loungeRow.found},bold=${loungeRow.bold},unread=${loungeRow.unread ?? "none"}), diagOpenLounge=${diagOpenedLounge}, msgInTimeline=${msgInTimeline}, top=${JSON.stringify(topLines)}]`;
        }
        const owner2Opened =
          !!click2 &&
          (await elsewhereTab.waitFor(
            (t) => t.split("\n")[0].includes("Test Lounge"),
            "Test Lounge opened on new owner after takeover",
            15000,
          ));
        const pageClicks2 = await page.eval("window.__swNoticeClicks");
        const demoClicks2 = await demoTab.eval("window.__swNoticeClicks");
        const owner2Clicks = await elsewhereTab.eval("window.__swNoticeClicks");
        ok(
          "after takeover, notificationclick skips stopped and focused ?demo windows and delivers only to the new owner",
          tookOverNotify &&
            pageStoppedNow &&
            noteReady &&
            nonOwnerWasFocused2 &&
            click2?.remaining === 0 &&
            click2?.focusCalls === 1 &&
            click2?.openWindowCalls === 0 &&
            owner2Opened &&
            owner2Clicks === 1 &&
            pageClicks2 === 0 &&
            demoClicks2 === 0,
          `tookOver=${tookOverNotify}, noteReady=${noteReady}, focus(demo=${demoHasFocus2},owner2=${owner2HasFocus2},stopped=${stoppedHasFocus2}), swFocus(demo=${swDemo2?.focused},owner2=${swOwner2?.focused},stopped=${swStopped2?.focused}), actions(focus=${click2?.focusCalls},open=${click2?.openWindowCalls}), owner2Opened=${owner2Opened}, clicks(owner2=${owner2Clicks},stopped=${pageClicks2},demo=${demoClicks2})${takeoverDiag}`,
        );

        // Late-owner case (Task 140/155 item 1): open a "Use here" tab (`staleUseHereTab`) and
        // focus it BEFORE the live owner (`elsewhereTab`), while delaying `elsewhereTab`'s probe
        // reply past PROBE_TIMEOUT_MS (1500 ms > 1000 ms). Because `staleUseHereTab` answers
        // `{ owns: false }` immediately from start.rs, sw.js does NOT focus it or open a second
        // window: it focuses ONLY the timed-out owner (1 focus, 0 openWindow) and delivers the click.
        let staleUseHereTab = null;
        try {
          staleUseHereTab = await Page.open("notify-stale-use-here", sessionUrl, 800, 600, "dark", page.context, false);
          await staleUseHereTab.waitOverlay((o) => o.shown && o.button !== null, "stale Use-here overlay");
          await installClickSpy(staleUseHereTab, "stale");
          await activateOnly(elsewhereTab, [page, demoTab, elsewhereTab, staleUseHereTab]);
          await openRoomOn(elsewhereTab, "Notice Away");
          await sleep(500);
          await activateOnly(staleUseHereTab, [page, demoTab, elsewhereTab, staleUseHereTab]);
          const staleHasFocus3 = await staleUseHereTab.eval("document.hasFocus()");
          const owner2HasFocus3 = await elsewhereTab.eval("document.hasFocus()");
          const swOrder3 = await swWindowOrder();
          const useHereFocusedBeforeLate =
            staleHasFocus3 === true &&
            owner2HasFocus3 === false &&
            swOrder3[0]?.role === "stale" &&
            swOrder3[0]?.focused === true;
          await elsewhereTab.eval(`(() => {
            window.__swNoticeClicks = 0;
            window.__lateDelayed = false;
            window.__origPortPost = MessagePort.prototype.postMessage;
            let delayedOnce = false;
            MessagePort.prototype.postMessage = function(msg, transfer) {
              if (!delayedOnce && msg && typeof msg === "object" && msg.owns === true) {
                delayedOnce = true;
                window.__lateDelayed = true;
                const port = this;
                setTimeout(() => {
                  try { window.__origPortPost.call(port, msg); } catch {}
                }, 1500);
                return;
              }
              return window.__origPortPost.apply(this, arguments);
            };
            return true;
          })()`);
          try {
            await evalInWorker(
              page.browserContextId,
              homeserver,
              `(async () => {
                await self.registration.showNotification("matrix-rat", {
                  body: "late owner click check",
                  tag: ${JSON.stringify(tag1)},
                  renotify: true,
                  data: { kind: "notice", room_id: ${JSON.stringify(loungeId)}, event_id: null, thread: null },
                });
                return true;
              })()`,
            );
            const lateClick = await fireSwNoticeClick();
            await activateOnly(elsewhereTab, [page, demoTab, elsewhereTab, staleUseHereTab]);
            const lateOwnerOpened =
              !!lateClick &&
              (await elsewhereTab.waitFor(
                (t) => t.split("\n")[0].includes("Test Lounge"),
                "Test Lounge opened on late-answering owner",
                15000,
              ));
            const lateDelayed = await elsewhereTab.eval("window.__lateDelayed === true");
            const lateOwnerClicks = await elsewhereTab.eval("window.__swNoticeClicks");
            const staleUseHereClicks1 = await staleUseHereTab.eval("window.__swNoticeClicks");
            ok(
              "late-answering owner (> 1 s probe delay) behind a focused Use-here tab receives the click with 1 focus and 0 openWindow calls",
              !!lateClick &&
                lateClick.remaining === 0 &&
                useHereFocusedBeforeLate &&
                lateDelayed &&
                lateClick.focusCalls === 1 &&
                lateClick.openWindowCalls === 0 &&
                lateOwnerOpened &&
                lateOwnerClicks === 1 &&
                staleUseHereClicks1 === 0,
              `useHereFocused=${useHereFocusedBeforeLate}, swFirst=${swOrder3[0]?.role}, delayed=${lateDelayed}, actions(focus=${lateClick?.focusCalls},open=${lateClick?.openWindowCalls}), ownerOpened=${lateOwnerOpened}, clicks(owner=${lateOwnerClicks},useHere=${staleUseHereClicks1})`,
            );
          } finally {
            await elsewhereTab
              .eval(`(() => { if (window.__origPortPost) { MessagePort.prototype.postMessage = window.__origPortPost; delete window.__origPortPost; } return true; })()`)
              .catch(() => {});
          }

          // Stale "Use here" tab + owner closed (Task 155 item 1): close `elsewhereTab` (the
          // owner) while keeping `staleUseHereTab` (stale "Use here" overlay, no shell) open
          // and focused alongside `?demo`. Every candidate answers `{ owns: false }` from
          // start.rs, so sw.js takes the single-action `openWindow(SCOPE)` path (0 focus calls,
          // exactly 1 openWindow call) and opens Test Lounge in the new window.
          await elsewhereTab.close();
          elsewhereTab = null;
          await activateOnly(page, [page, demoTab, staleUseHereTab]);
          await page.navigate(`${sessionUrl}?demo`);
          await page.waitFor((t) => t.includes("Rooms") && t.includes("design"), "page switched to ?demo for openWindow check", 30000);
          await staleUseHereTab.eval("window.__swNoticeClicks = 0");
          await activateOnly(staleUseHereTab, [page, demoTab, staleUseHereTab]);
          let openedByTest = null;
          try {
            await evalInWorker(
              page.browserContextId,
              homeserver,
              `(async () => {
                self.__owUrls = [];
                self.__owNative = null;
                self.__owNeedCdp = null;
                self.__owOrig = self.clients.openWindow.bind(self.clients);
                self.clients.openWindow = async (url) => {
                  self.__owUrls.push(url);
                  try {
                    const c = await self.__owOrig(url);
                    if (c) { self.__owNative = true; return c; }
                  } catch {
                    // Headless Chromium rejects clients.openWindow without OS user activation.
                  }
                  self.__owNative = false;
                  self.__owNeedCdp = url;
                  const end = Date.now() + 10000;
                  while (Date.now() < end) {
                    const all = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
                    const fresh = all.find((c) => c.url === url && !c.url.includes("?demo") && c.id !== self.__owStaleId);
                    if (fresh) return fresh;
                    await new Promise((r) => setTimeout(r, 100));
                  }
                  return null;
                };
                const existing = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
                self.__owStaleId = existing.find((c) => c.url === self.registration.scope)?.id ?? null;
                await self.registration.showNotification("Test Lounge", {
                  body: "openWindow path",
                  tag: ${JSON.stringify(tag1)},
                  renotify: true,
                  data: { kind: "notice", room_id: ${JSON.stringify(loungeId)}, event_id: null, thread: null },
                });
                return true;
              })()`,
            );
            const clickPromise = fireSwNoticeClick();
            const pollEnd = Date.now() + 6000;
            while (Date.now() < pollEnd) {
              const needUrl = await evalInWorker(page.browserContextId, homeserver, "self.__owNeedCdp ?? null");
              if (needUrl) {
                openedByTest = await Page.open("notify-opened", needUrl, 1280, 800, "dark", page.context);
                break;
              }
              const nativeDone = await evalInWorker(page.browserContextId, homeserver, "self.__owNative === true");
              if (nativeDone) break;
              await sleep(100);
            }
            const owClick = await clickPromise;
            const owInfo = await evalInWorker(
              page.browserContextId,
              homeserver,
              `(() => {
                if (self.__owOrig) self.clients.openWindow = self.__owOrig;
                const info = { urls: self.__owUrls ?? [], native: self.__owNative, scope: self.registration.scope };
                delete self.__owUrls; delete self.__owNative; delete self.__owNeedCdp; delete self.__owOrig; delete self.__owStaleId;
                return info;
              })()`,
            );
            const scopeOnly =
              owInfo.urls.length === 1 &&
              owInfo.urls[0] === owInfo.scope &&
              !owInfo.urls[0].includes(loungeId);
            const openedRoomAfterBoot = openedByTest
              ? await openedByTest.waitFor(
                  (t) => t.split("\n")[0].includes("Test Lounge"),
                  "newly opened window opens Test Lounge after sw.js probe loop",
                  25000,
                )
              : owInfo.native === true;
            const staleUseHereClicks2 = await staleUseHereTab.eval("window.__swNoticeClicks");
            ok(
              "with a stale Use-here tab and owner closed, notificationclick calls openWindow(SCOPE) once (0 focus calls) and opens the room",
              scopeOnly &&
                owClick?.remaining === 0 &&
                owClick?.focusCalls === 0 &&
                owClick?.openWindowCalls === 1 &&
                openedRoomAfterBoot &&
                staleUseHereClicks2 === 0,
              `scopeOnly=${scopeOnly}, actions(focus=${owClick?.focusCalls},open=${owClick?.openWindowCalls}), nativeOpenWindow=${owInfo.native}, openedRoom=${openedRoomAfterBoot}, staleClicks=${staleUseHereClicks2}`,
            );
          } finally {
            if (openedByTest) {
              await openedByTest.close().catch(() => {});
              openedByTest = null;
            }
          }

          // Starting owner held before attach_shell (Task 157 item 1): open a fresh session
          // tab and hold its first `mr.page` lock request (after start.rs installs the early
          // listener with `pending: true`, before `attach_shell()`). Even with a focused
          // "Use here" tab in front, sw.js must NOT call `openWindow()`, must focus ONLY the
          // pending owner, wait through `pending: true`, and deliver the click once ready.
          let startingTab = null;
          try {
            startingTab = await Page.open("notify-starting", null, 1280, 800, "dark", page.context, false);
            await startingTab.cmd("Page.addScriptToEvaluateOnNewDocument", {
              source: `(() => {
                window.__swNoticeClicks = 0;
                window.__smokeRole = "starting";
                if (navigator.serviceWorker) {
                  navigator.serviceWorker.addEventListener("message", (ev) => {
                    if (ev.data && ev.data.type === "notice-click") window.__swNoticeClicks++;
                    if (ev.data && ev.data.type === "smoke-whoami" && ev.ports && ev.ports[0]) {
                      ev.ports[0].postMessage("starting");
                    }
                  });
                }
                window.__holdingStartupLock = false;
                let releaseGate = null;
                const gate = new Promise((resolve) => { releaseGate = resolve; });
                window.__releaseStartupLock = () => { if (releaseGate) releaseGate(); };
                if (typeof LockManager !== "undefined" && LockManager.prototype && LockManager.prototype.request) {
                  const orig = LockManager.prototype.request;
                  let heldOnce = false;
                  LockManager.prototype.request = function (name) {
                    if (!heldOnce && name === "mr.page") {
                      heldOnce = true;
                      window.__holdingStartupLock = true;
                      const selfLocks = this;
                      const args = arguments;
                      return gate.then(() => orig.apply(selfLocks, args));
                    }
                    return orig.apply(this, arguments);
                  };
                }
              })()`,
            });
            await startingTab.navigate(sessionUrl);
            const holdEnd = Date.now() + 15000;
            let heldBeforeAttach = false;
            while (Date.now() < holdEnd && !heldBeforeAttach) {
              heldBeforeAttach = (await startingTab.eval("window.__holdingStartupLock === true").catch(() => false)) === true;
              if (!heldBeforeAttach) await sleep(50);
            }
            // Verify the starting tab answers `{ owns: false, ready: false, pending: true }`.
            const probeWhileStarting = await evalInWorker(
              page.browserContextId,
              homeserver,
              `(async () => {
                const list = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
                for (const c of list) {
                  const role = await new Promise((resolve) => {
                    const ch = new MessageChannel();
                    const t = setTimeout(() => resolve(null), 500);
                    ch.port1.onmessage = (ev) => { clearTimeout(t); resolve(ev.data); };
                    try { c.postMessage({ type: "smoke-whoami" }, [ch.port2]); }
                    catch { clearTimeout(t); resolve(null); }
                  });
                  if (role === "starting") {
                    return await new Promise((resolve) => {
                      const ch = new MessageChannel();
                      const t = setTimeout(() => resolve({ timedOut: true }), 1000);
                      ch.port1.onmessage = (ev) => { clearTimeout(t); resolve(ev.data); };
                      c.postMessage({ type: "notice-probe" }, [ch.port2]);
                    });
                  }
                }
                return null;
              })()`,
            );
            await staleUseHereTab.eval("window.__swNoticeClicks = 0");
            await activateOnly(staleUseHereTab, [page, demoTab, staleUseHereTab, startingTab]);
            await evalInWorker(
              page.browserContextId,
              homeserver,
              `(async () => {
                await self.registration.showNotification("Test Lounge", {
                  body: "starting owner pending check",
                  tag: ${JSON.stringify(tag1)},
                  renotify: true,
                  data: { kind: "notice", room_id: ${JSON.stringify(loungeId)}, event_id: null, thread: null },
                });
                return true;
              })()`,
            );
            const startingClickPromise = fireSwNoticeClick();
            // Hold past PROBE_TIMEOUT_MS so sw.js must wait through `pending: true` without
            // calling `openWindow()` or dropping the click.
            await sleep(1500);
            await startingTab.eval("window.__releaseStartupLock()");
            const startingClick = await startingClickPromise;
            await activateOnly(startingTab, [page, demoTab, staleUseHereTab, startingTab]);
            const startingOpenedRoom =
              !!startingClick &&
              (await startingTab.waitFor(
                (t) => t.split("\n")[0].includes("Test Lounge"),
                "starting owner opens Test Lounge once ready",
                25000,
              ));
            const startingClicks = await startingTab.eval("window.__swNoticeClicks");
            const staleClicksDuringStart = await staleUseHereTab.eval("window.__swNoticeClicks");
            ok(
              "notificationclick while owner is still starting (before attach_shell) waits on pending without openWindow and delivers once ready",
              heldBeforeAttach &&
                probeWhileStarting?.owns === false &&
                probeWhileStarting?.pending === true &&
                startingClick?.remaining === 0 &&
                startingClick?.focusCalls === 1 &&
                startingClick?.openWindowCalls === 0 &&
                startingOpenedRoom &&
                startingClicks === 1 &&
                staleClicksDuringStart === 0,
              `held=${heldBeforeAttach}, probe=${JSON.stringify(probeWhileStarting)}, actions(focus=${startingClick?.focusCalls},open=${startingClick?.openWindowCalls}), opened=${startingOpenedRoom}, clicks(starting=${startingClicks},stale=${staleClicksDuringStart})`,
            );
          } finally {
            if (startingTab) await startingTab.close().catch(() => {});
          }

          const openHeldTab = async (name, role, opts = {}) => {
            const tab = await Page.open(name, null, 1280, 800, "dark", page.context, false);
            const holdRestoring = opts.holdRestoring === true;
            const countReadyReplies = opts.countReadyReplies === true;
            const allowMuteProbes = opts.allowMuteProbes === true;
            await tab.cmd("Page.addScriptToEvaluateOnNewDocument", {
              source: `(() => {
                window.__swNoticeClicks = 0;
                window.__swProbeCount = 0;
                window.__bgReadyReplies = 0;
                window.__firstReadyReplyAt = null;
                window.__firstClickAt = null;
                window.__muteNoticeProbes = false;
                window.__mutedProbeCount = 0;
                window.__holdRestoring = ${holdRestoring};
                window.__smokeRole = ${JSON.stringify(role)};
                if ((${holdRestoring} || ${countReadyReplies} || ${allowMuteProbes}) && typeof MessagePort !== "undefined" && MessagePort.prototype && MessagePort.prototype.postMessage) {
                  const origPortPost = MessagePort.prototype.postMessage;
                  MessagePort.prototype.postMessage = function (msg) {
                    if (${allowMuteProbes} && window.__muteNoticeProbes && msg && typeof msg === "object" && "owns" in msg) {
                      window.__mutedProbeCount++;
                      return;
                    }
                    if (msg && msg.owns === true && window.__holdRestoring) {
                      return origPortPost.call(this, { ...msg, ready: false });
                    }
                    if (${countReadyReplies} && msg && msg.owns === true && msg.ready === true) {
                      window.__bgReadyReplies++;
                      if (window.__firstReadyReplyAt === null) {
                        window.__firstReadyReplyAt = performance.now();
                      }
                    }
                    return origPortPost.apply(this, arguments);
                  };
                }
                if (navigator.serviceWorker) {
                  navigator.serviceWorker.addEventListener("message", (ev) => {
                    if (ev.data && ev.data.type === "notice-click") {
                      window.__swNoticeClicks++;
                      if (window.__firstClickAt === null) {
                        window.__firstClickAt = performance.now();
                      }
                    }
                    if (ev.data && ev.data.type === "notice-probe") window.__swProbeCount++;
                    if (ev.data && ev.data.type === "smoke-whoami" && ev.ports && ev.ports[0]) {
                      ev.ports[0].postMessage(${JSON.stringify(role)});
                    }
                  });
                }
                window.__holdingStartupLock = false;
                let releaseGate = null;
                const gate = new Promise((resolve) => { releaseGate = resolve; });
                window.__releaseStartupLock = () => { if (releaseGate) releaseGate(); };
                if (typeof LockManager !== "undefined" && LockManager.prototype && LockManager.prototype.request) {
                  const orig = LockManager.prototype.request;
                  let heldOnce = false;
                  LockManager.prototype.request = function (lockName) {
                    if (!heldOnce && lockName === "mr.page") {
                      heldOnce = true;
                      window.__holdingStartupLock = true;
                      const selfLocks = this;
                      const args = arguments;
                      return gate.then(() => orig.apply(selfLocks, args));
                    }
                    return orig.apply(this, arguments);
                  };
                }
              })()`,
            });
            await tab.navigate(sessionUrl);
            const end = Date.now() + 15000;
            let held = false;
            while (Date.now() < end && !held) {
              held = (await tab.eval("window.__holdingStartupLock === true").catch(() => false)) === true;
              if (!held) await sleep(50);
            }
            return { tab, held };
          };
          const probeByRole = (role) =>
            evalInWorker(
              page.browserContextId,
              homeserver,
              `(async () => {
                const list = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
                for (const c of list) {
                  const r = await new Promise((resolve) => {
                    const ch = new MessageChannel();
                    const t = setTimeout(() => resolve(null), 500);
                    ch.port1.onmessage = (ev) => { clearTimeout(t); resolve(ev.data); };
                    try { c.postMessage({ type: "smoke-whoami" }, [ch.port2]); }
                    catch { clearTimeout(t); resolve(null); }
                  });
                  if (r === ${JSON.stringify(role)}) {
                    return await new Promise((resolve) => {
                      const ch = new MessageChannel();
                      const t = setTimeout(() => resolve({ timedOut: true }), 1000);
                      ch.port1.onmessage = (ev) => { clearTimeout(t); resolve(ev.data); };
                      c.postMessage({ type: "notice-probe" }, [ch.port2]);
                    });
                  }
                }
                return null;
              })()`,
            );

          // Two pending starting tabs race (Task 159 item 1): hold two fresh session tabs
          // before `attach_shell`, with `raceLoserTab` focused (index 0 in matchAll) so sw.js
          // spends its single `focus()` on `raceLoserTab`. When `raceWinnerTab` acquires the
          // lock and `raceLoserTab` answers final `{ owns: false, pending: false }`, sw.js
          // keeps probing remaining in-scope windows within the same 20 s bound and delivers
          // the click once to `raceWinnerTab` with focus=1, open=0.
          let raceWinnerTab = null;
          let raceLoserTab = null;
          try {

            const wRes = await openHeldTab("notify-race-winner", "race-winner");
            raceWinnerTab = wRes.tab;
            const lRes = await openHeldTab("notify-race-loser", "race-loser");
            raceLoserTab = lRes.tab;
            await staleUseHereTab.eval("window.__swNoticeClicks = 0");
            await activateOnly(raceLoserTab, [page, demoTab, staleUseHereTab, raceWinnerTab, raceLoserTab]);
            const loserHasFocus = await raceLoserTab.eval("document.hasFocus()");
            const swRaceOrder = await swWindowOrder();
            const winnerProbe0 = await probeByRole("race-winner");
            const loserProbe0 = await probeByRole("race-loser");
            const loserFirstAndFocused =
              loserHasFocus === true &&
              swRaceOrder[0]?.role === "race-loser" &&
              swRaceOrder[0]?.focused === true &&
              winnerProbe0?.pending === true &&
              loserProbe0?.pending === true;

            await evalInWorker(
              page.browserContextId,
              homeserver,
              `(async () => {
                await self.registration.showNotification("Test Lounge", {
                  body: "two pending tabs race check",
                  tag: ${JSON.stringify(tag1)},
                  renotify: true,
                  data: { kind: "notice", room_id: ${JSON.stringify(loungeId)}, event_id: null, thread: null },
                });
                return true;
              })()`,
            );
            const raceClickPromise = fireSwNoticeClick();
            // Let sw.js finish its first probe round and spend its single focus() on raceLoserTab.
            await sleep(300);
            // Release raceWinnerTab first and confirm it owns the session before releasing raceLoserTab
            // so raceLoserTab deterministically loses the lock and answers `{ owns: false, pending: false }`.
            await raceWinnerTab.eval("window.__releaseStartupLock()");
            const ownEnd = Date.now() + 15000;
            let winnerOwned = false;
            while (Date.now() < ownEnd && !winnerOwned) {
              const p = await probeByRole("race-winner");
              if (p && p.owns === true) winnerOwned = true;
              else await sleep(100);
            }
            await raceLoserTab.eval("window.__releaseStartupLock()");
            const raceClick = await raceClickPromise;
            const loserShowedUseHere = !!(await raceLoserTab.waitOverlay(
              (o) => o.shown && o.button !== null,
              "raceLoserTab Use-here overlay after losing lock",
            ))?.shown;
            await activateOnly(raceWinnerTab, [page, demoTab, staleUseHereTab, raceWinnerTab, raceLoserTab]);
            const winnerOpenedRoom =
              !!raceClick &&
              (await raceWinnerTab.waitFor(
                (t) => t.split("\n")[0].includes("Test Lounge"),
                "raceWinnerTab opens Test Lounge after raceLoserTab answers false",
                25000,
              ));
            const winnerClicks = await raceWinnerTab.eval("window.__swNoticeClicks");
            const loserClicks = await raceLoserTab.eval("window.__swNoticeClicks");
            const staleRaceClicks = await staleUseHereTab.eval("window.__swNoticeClicks");
            ok(
              "when two pending tabs race and the focused one loses the lock, sw.js delivers once to the other owner (focus=1, open=0)",
              wRes.held &&
                lRes.held &&
                loserFirstAndFocused &&
                winnerOwned &&
                loserShowedUseHere &&
                raceClick?.remaining === 0 &&
                raceClick?.focusCalls === 1 &&
                raceClick?.openWindowCalls === 0 &&
                winnerOpenedRoom &&
                winnerClicks === 1 &&
                loserClicks === 0 &&
                staleRaceClicks === 0,
              `held=(${wRes.held},${lRes.held}), loserFirst=${loserFirstAndFocused}, winnerOwned=${winnerOwned}, loserUseHere=${loserShowedUseHere}, actions(focus=${raceClick?.focusCalls},open=${raceClick?.openWindowCalls}), opened=${winnerOpenedRoom}, clicks(winner=${winnerClicks},loser=${loserClicks},stale=${staleRaceClicks})`,
            );
          } finally {
            if (raceLoserTab) await raceLoserTab.close().catch(() => {});
            if (raceWinnerTab) await raceWinnerTab.close().catch(() => {});
          }

          // Task 162 nit 1: the focused loser initially answers `{ owns: false, pending: false }`
          // and shows "Use here" while the winner is still restoring (`{ owns: true, ready: false }`);
          // the user clicks "Use here" in the focused loser -> sw.js keeps probing ALL live windows
          // (never shutting out the focused tab) and delivers the click once to the loser once ready.
          let takeoverWinnerTab = null;
          let takeoverLoserTab = null;
          try {
            const twRes = await openHeldTab("notify-takeover-winner", "takeover-winner", { holdRestoring: true });
            takeoverWinnerTab = twRes.tab;
            const tlRes = await openHeldTab("notify-takeover-loser", "takeover-loser");
            takeoverLoserTab = tlRes.tab;
            await staleUseHereTab.eval("window.__swNoticeClicks = 0");
            await activateOnly(takeoverLoserTab, [page, demoTab, staleUseHereTab, takeoverWinnerTab, takeoverLoserTab]);
            const tlFocused = await takeoverLoserTab.eval("document.hasFocus()");
            const swTakeoverOrder = await swWindowOrder();
            const twProbe0 = await probeByRole("takeover-winner");
            const tlProbe0 = await probeByRole("takeover-loser");
            const tlFirstPending =
              tlFocused === true &&
              swTakeoverOrder[0]?.role === "takeover-loser" &&
              swTakeoverOrder[0]?.focused === true &&
              twProbe0?.pending === true &&
              tlProbe0?.pending === true;

            await evalInWorker(
              page.browserContextId,
              homeserver,
              `(async () => {
                await self.registration.showNotification("Test Lounge", {
                  body: "loser Use-here takeover while winner restores",
                  tag: ${JSON.stringify(tag1)},
                  renotify: true,
                  data: { kind: "notice", room_id: ${JSON.stringify(loungeId)}, event_id: null, thread: null },
                });
                return true;
              })()`,
            );
            const takeoverClickPromise = fireSwNoticeClick();
            // Let sw.js run initial probe and spend its single focus() on takeoverLoserTab.
            await sleep(300);
            // Winner acquires the lock first and stays restoring (`owns: true, ready: false`).
            await takeoverWinnerTab.eval("window.__releaseStartupLock()");
            let winnerRestoring = false;
            const twEnd = Date.now() + 15000;
            while (Date.now() < twEnd && !winnerRestoring) {
              const p = await probeByRole("takeover-winner");
              if (p && p.owns === true && p.ready === false) winnerRestoring = true;
              else await sleep(100);
            }
            // Loser now loses the lock, shows "Use here", and answers final `{ owns: false, pending: false }`.
            await takeoverLoserTab.eval("window.__releaseStartupLock()");
            const tlShowedUseHere = !!(await takeoverLoserTab.waitOverlay(
              (o) => o.shown && o.button !== null,
              "takeoverLoserTab Use-here overlay",
            ))?.shown;
            const tlProbeFalse = await probeByRole("takeover-loser");
            const tlAnsweredFalse =
              tlProbeFalse?.answered !== false && tlProbeFalse?.owns === false && tlProbeFalse?.pending === false;
            // Reset probe counter once loser is definitively answering final false, then wait
            // for sw.js to send >= 2 probes (so sw.js completes at least one full round seeing
            // loser=false & winner=restoring and starts the next round) before clicking "Use here".
            await takeoverLoserTab.eval("window.__swProbeCount = 0");
            let tlFalseProbes = 0;
            const tlFalseEnd = Date.now() + 5000;
            while (Date.now() < tlFalseEnd) {
              tlFalseProbes = await takeoverLoserTab.eval("window.__swProbeCount");
              if (tlFalseProbes >= 2) break;
              await sleep(25);
            }
            // User taps "Use here" in the focused loser while winner is still restoring.
            // `#overlay-button` by its id: the overlay has other buttons before it (Copy
            // note, Copy unsent draft), hidden here.
            await takeoverLoserTab.eval("document.getElementById('overlay-button')?.click(); true");
            const takeoverClick = await takeoverClickPromise;
            const loserTookOverOpened =
              !!takeoverClick &&
              (await takeoverLoserTab.waitFor(
                (t) => t.split("\n")[0].includes("Test Lounge"),
                "takeoverLoserTab opens Test Lounge after Use here",
                25000,
              ));
            const twClicks = await takeoverWinnerTab.eval("window.__swNoticeClicks");
            const tlClicks = await takeoverLoserTab.eval("window.__swNoticeClicks");
            const staleTakeoverClicks = await staleUseHereTab.eval("window.__swNoticeClicks");
            ok(
              "when focused loser loses lock then takes over via Use here while winner restores, sw.js delivers once to loser (focus=1, open=0)",
              twRes.held &&
                tlRes.held &&
                tlFirstPending &&
                winnerRestoring &&
                tlShowedUseHere &&
                tlAnsweredFalse &&
                tlFalseProbes >= 2 &&
                takeoverClick?.remaining === 0 &&
                takeoverClick?.focusCalls === 1 &&
                takeoverClick?.openWindowCalls === 0 &&
                loserTookOverOpened &&
                tlClicks === 1 &&
                twClicks === 0 &&
                staleTakeoverClicks === 0,
              `held=(${twRes.held},${tlRes.held}), first=${tlFirstPending}, restoring=${winnerRestoring}, false=${tlAnsweredFalse}, falseProbes=${tlFalseProbes}, actions(focus=${takeoverClick?.focusCalls},open=${takeoverClick?.openWindowCalls}), opened=${loserTookOverOpened}, clicks(loser=${tlClicks},winner=${twClicks},stale=${staleTakeoverClicks})`,
            );
          } finally {
            if (takeoverLoserTab) await takeoverLoserTab.close().catch(() => {});
            if (takeoverWinnerTab) await takeoverWinnerTab.close().catch(() => {});
          }

          // Task 162 nit 2: a ready owner in the background while the focused tab stays pending
          // gets the click at once (<= 2 probe rounds) without waiting for the focused tab to settle.
          let bgOwnerTab = null;
          let stuckPendingTab = null;
          try {
            const bgRes = await openHeldTab("notify-bg-owner", "bg-owner", { countReadyReplies: true });
            bgOwnerTab = bgRes.tab;
            const stRes = await openHeldTab("notify-stuck-pending", "stuck-pending");
            stuckPendingTab = stRes.tab;
            await staleUseHereTab.eval("window.__swNoticeClicks = 0");
            await activateOnly(stuckPendingTab, [page, demoTab, staleUseHereTab, bgOwnerTab, stuckPendingTab]);
            const stFocused = await stuckPendingTab.eval("document.hasFocus()");
            const swBgOrder = await swWindowOrder();
            const bgProbe0 = await probeByRole("bg-owner");
            const stProbe0 = await probeByRole("stuck-pending");
            const stFirstPending =
              stFocused === true &&
              swBgOrder[0]?.role === "stuck-pending" &&
              swBgOrder[0]?.focused === true &&
              bgProbe0?.pending === true &&
              stProbe0?.pending === true;
            await stuckPendingTab.eval("window.__swProbeCount = 0");
            await bgOwnerTab.eval("window.__bgReadyReplies = 0");

            await evalInWorker(
              page.browserContextId,
              homeserver,
              `(async () => {
                await self.registration.showNotification("Test Lounge", {
                  body: "background ready owner while focused tab stays pending",
                  tag: ${JSON.stringify(tag1)},
                  renotify: true,
                  data: { kind: "notice", room_id: ${JSON.stringify(loungeId)}, event_id: null, thread: null },
                });
                return true;
              })()`,
            );
            const bgClickPromise = fireSwNoticeClick();
            // Wait until sw.js finishes its initial probe (1) + focusClient + first Branch 4 round (2).
            const probeWaitEnd = Date.now() + 5000;
            while (Date.now() < probeWaitEnd) {
              const cnt = await stuckPendingTab.eval("window.__swProbeCount");
              if (cnt >= 2) break;
              await sleep(25);
            }
            // Release ONLY bgOwnerTab while stuckPendingTab stays pending indefinitely.
            await bgOwnerTab.eval("window.__releaseStartupLock()");
            const bgClick = await bgClickPromise;
            const stuckStillPending = await probeByRole("stuck-pending");
            const bgReadyReplies = await bgOwnerTab.eval("window.__bgReadyReplies");
            await activateOnly(bgOwnerTab, [page, demoTab, staleUseHereTab, bgOwnerTab, stuckPendingTab]);
            const bgOpenedRoom =
              !!bgClick &&
              (await bgOwnerTab.waitFor(
                (t) => t.split("\n")[0].includes("Test Lounge"),
                "bgOwnerTab opens Test Lounge while focused tab stays pending",
                25000,
              ));
            const bgClicks = await bgOwnerTab.eval("window.__swNoticeClicks");
            const stuckClicks = await stuckPendingTab.eval("window.__swNoticeClicks");
            const staleBgClicks = await staleUseHereTab.eval("window.__swNoticeClicks");
            ok(
              "when a background owner becomes ready while the focused tab stays pending, sw.js delivers at once (<= 2 probe rounds, focus=1, open=0)",
              bgRes.held &&
                stRes.held &&
                stFirstPending &&
                stuckStillPending?.pending === true &&
                stuckStillPending?.owns === false &&
                bgReadyReplies >= 1 &&
                bgReadyReplies <= 2 &&
                bgClick?.remaining === 0 &&
                bgClick?.focusCalls === 1 &&
                bgClick?.openWindowCalls === 0 &&
                bgOpenedRoom &&
                bgClicks === 1 &&
                stuckClicks === 0 &&
                staleBgClicks === 0,
              `held=(${bgRes.held},${stRes.held}), first=${stFirstPending}, stuckStillPending=${stuckStillPending?.pending}, readyRounds=${bgReadyReplies}, actions(focus=${bgClick?.focusCalls},open=${bgClick?.openWindowCalls}), opened=${bgOpenedRoom}, clicks(bg=${bgClicks},stuck=${stuckClicks},stale=${staleBgClicks})`,
            );
          } finally {
            if (stuckPendingTab) await stuckPendingTab.close().catch(() => {});
            if (bgOwnerTab) await bgOwnerTab.close().catch(() => {});
          }

          // Task 164 nit 1: when a frozen/silent tab stalls its probe until PROBE_TIMEOUT_MS (1 s),
          // sw.js resolves the Branch 4 round as soon as the ready owner replies (`owns && ready`)
          // instead of waiting for the frozen tab's timeout.
          let fastOwnerTab = null;
          let frozenProbeTab = null;
          try {
            const foRes = await openHeldTab("notify-fast-owner", "fast-owner", { countReadyReplies: true });
            fastOwnerTab = foRes.tab;
            const frRes = await openHeldTab("notify-frozen-probe", "frozen-probe", { allowMuteProbes: true });
            frozenProbeTab = frRes.tab;
            await staleUseHereTab.eval("window.__swNoticeClicks = 0");
            await activateOnly(frozenProbeTab, [page, demoTab, staleUseHereTab, fastOwnerTab, frozenProbeTab]);
            const frFocused = await frozenProbeTab.eval("document.hasFocus()");
            const swFrozenOrder = await swWindowOrder();
            const foProbe0 = await probeByRole("fast-owner");
            const frProbe0 = await probeByRole("frozen-probe");
            const frFirstPending =
              frFocused === true &&
              swFrozenOrder[0]?.role === "frozen-probe" &&
              swFrozenOrder[0]?.focused === true &&
              foProbe0?.pending === true &&
              frProbe0?.pending === true;
            await frozenProbeTab.eval("window.__swProbeCount = 0; window.__mutedProbeCount = 0;");
            await fastOwnerTab.eval("window.__bgReadyReplies = 0; window.__firstReadyReplyAt = null; window.__firstClickAt = null;");

            await evalInWorker(
              page.browserContextId,
              homeserver,
              `(async () => {
                await self.registration.showNotification("Test Lounge", {
                  body: "ready owner not delayed by frozen tab probe timeout",
                  tag: ${JSON.stringify(tag1)},
                  renotify: true,
                  data: { kind: "notice", room_id: ${JSON.stringify(loungeId)}, event_id: null, thread: null },
                });
                return true;
              })()`,
            );
            const fastClickPromise = fireSwNoticeClick();
            // Wait until sw.js finishes initial probe (1) + focusClient + enters Branch 4 (2).
            const frWaitEnd = Date.now() + 5000;
            while (Date.now() < frWaitEnd) {
              const cnt = await frozenProbeTab.eval("window.__swProbeCount");
              if (cnt >= 2) break;
              await sleep(25);
            }
            // Mute probe replies on the focused tab so every subsequent probe stalls for 1000 ms,
            // then release fastOwnerTab and measure ready-reply -> notice-click latency inside fastOwnerTab.
            await frozenProbeTab.eval("window.__muteNoticeProbes = true");
            await fastOwnerTab.eval("window.__releaseStartupLock()");
            const fastClick = await fastClickPromise;
            await activateOnly(fastOwnerTab, [page, demoTab, staleUseHereTab, fastOwnerTab, frozenProbeTab]);
            const fastOpenedRoom =
              !!fastClick &&
              (await fastOwnerTab.waitFor(
                (t) => t.split("\n")[0].includes("Test Lounge"),
                "fastOwnerTab opens Test Lounge without waiting on frozen tab",
                25000,
              ));
            const fastTiming = await fastOwnerTab.eval(
              "({ readyAt: window.__firstReadyReplyAt, clickAt: window.__firstClickAt, readyReplies: window.__bgReadyReplies, clicks: window.__swNoticeClicks })",
            );
            const clickDelayMs =
              typeof fastTiming?.readyAt === "number" && typeof fastTiming?.clickAt === "number"
                ? Math.round(fastTiming.clickAt - fastTiming.readyAt)
                : null;
            const frozenMutedProbes = await frozenProbeTab.eval("window.__mutedProbeCount");
            const frozenClicks = await frozenProbeTab.eval("window.__swNoticeClicks");
            const staleFrozenClicks = await staleUseHereTab.eval("window.__swNoticeClicks");
            ok(
              "when a frozen tab ignores probes (1 s timeout), sw.js delivers immediately on the ready owner's reply (< 500 ms, focus=1, open=0)",
              foRes.held &&
                frRes.held &&
                frFirstPending &&
                frozenMutedProbes >= 1 &&
                fastTiming?.readyReplies === 1 &&
                clickDelayMs !== null &&
                clickDelayMs >= 0 &&
                clickDelayMs < 500 &&
                fastClick?.remaining === 0 &&
                fastClick?.focusCalls === 1 &&
                fastClick?.openWindowCalls === 0 &&
                fastOpenedRoom &&
                fastTiming?.clicks === 1 &&
                frozenClicks === 0 &&
                staleFrozenClicks === 0,
              `held=(${foRes.held},${frRes.held}), first=${frFirstPending}, mutedProbes=${frozenMutedProbes}, readyReplies=${fastTiming?.readyReplies}, clickDelayMs=${clickDelayMs}, actions(focus=${fastClick?.focusCalls},open=${fastClick?.openWindowCalls}), opened=${fastOpenedRoom}, clicks(owner=${fastTiming?.clicks},frozen=${frozenClicks},stale=${staleFrozenClicks})`,
            );
          } finally {
            if (frozenProbeTab) await frozenProbeTab.close().catch(() => {});
            if (fastOwnerTab) await fastOwnerTab.close().catch(() => {});
          }

          // Task 168 nit 1: on the FIRST probe round, any live owner (even still restoring,
          // `{ owns: true, ready: false }`) ends the round immediately and gets `focus()`
          // within < 500 ms without waiting for a frozen/silent tab's 1 s probe timeout,
          // then receives the click once ready with one window action.
          let firstRoundOwnerTab = null;
          let firstRoundFrozenTab = null;
          try {
            const frOwnerRes = await openHeldTab("notify-r1-owner", "r1-owner", { holdRestoring: true });
            firstRoundOwnerTab = frOwnerRes.tab;
            const frFrozenRes = await openHeldTab("notify-r1-frozen", "r1-frozen", { allowMuteProbes: true });
            firstRoundFrozenTab = frFrozenRes.tab;
            await staleUseHereTab.eval("window.__swNoticeClicks = 0");
            // Let the owner acquire the session and stay in restoring (`owns: true, ready: false`).
            await firstRoundOwnerTab.eval("window.__releaseStartupLock()");
            let r1OwnerRestoring = false;
            const r1OwnEnd = Date.now() + 15000;
            while (Date.now() < r1OwnEnd && !r1OwnerRestoring) {
              const p = await probeByRole("r1-owner");
              if (p && p.owns === true && p.ready === false) r1OwnerRestoring = true;
              else await sleep(100);
            }
            // Focus the frozen tab (index 0 in matchAll) and mute its probe replies BEFORE the click.
            await activateOnly(firstRoundFrozenTab, [
              page,
              demoTab,
              staleUseHereTab,
              firstRoundOwnerTab,
              firstRoundFrozenTab,
            ]);
            const r1FrozenOrder = await swWindowOrder();
            const r1FrozenFirst = r1FrozenOrder[0]?.role === "r1-frozen" && r1FrozenOrder[0]?.focused === true;
            await firstRoundFrozenTab.eval("window.__mutedProbeCount = 0; window.__muteNoticeProbes = true;");
            await firstRoundOwnerTab.eval("window.__swNoticeClicks = 0;");

            await evalInWorker(
              page.browserContextId,
              homeserver,
              `(async () => {
                await self.registration.showNotification("Test Lounge", {
                  body: "first round early focus despite frozen tab",
                  tag: ${JSON.stringify(tag1)},
                  renotify: true,
                  data: { kind: "notice", room_id: ${JSON.stringify(loungeId)}, event_id: null, thread: null },
                });
                return true;
              })()`,
            );
            const r1ClickPromise = fireSwNoticeClick();
            // Wait 250 ms (< PROBE_TIMEOUT_MS 1000 ms) so focus() must already have fired on the
            // restoring owner before ready becomes true.
            await sleep(250);
            await firstRoundOwnerTab.eval("window.__holdRestoring = false");
            const r1Click = await r1ClickPromise;
            await activateOnly(firstRoundOwnerTab, [
              page,
              demoTab,
              staleUseHereTab,
              firstRoundOwnerTab,
              firstRoundFrozenTab,
            ]);
            const r1OpenedRoom =
              !!r1Click &&
              (await firstRoundOwnerTab.waitFor(
                (t) => t.split("\n")[0].includes("Test Lounge"),
                "firstRoundOwnerTab opens Test Lounge after fast first-round focus",
                25000,
              ));
            const r1FrozenMuted = await firstRoundFrozenTab.eval("window.__mutedProbeCount");
            const r1OwnerClicks = await firstRoundOwnerTab.eval("window.__swNoticeClicks");
            const r1FrozenClicks = await firstRoundFrozenTab.eval("window.__swNoticeClicks");
            const r1StaleClicks = await staleUseHereTab.eval("window.__swNoticeClicks");
            ok(
              "on the first probe round with a frozen tab, sw.js focuses a live restoring owner immediately (< 500 ms, focus=1, open=0) and delivers once ready",
              frOwnerRes.held &&
                frFrozenRes.held &&
                r1OwnerRestoring &&
                r1FrozenFirst &&
                r1FrozenMuted >= 1 &&
                typeof r1Click?.firstFocusElapsedMs === "number" &&
                r1Click.firstFocusElapsedMs >= 0 &&
                r1Click.firstFocusElapsedMs < 500 &&
                r1Click?.remaining === 0 &&
                r1Click?.focusCalls === 1 &&
                r1Click?.openWindowCalls === 0 &&
                r1OpenedRoom &&
                r1OwnerClicks === 1 &&
                r1FrozenClicks === 0 &&
                r1StaleClicks === 0,
              `held=(${frOwnerRes.held},${frFrozenRes.held}), restoring=${r1OwnerRestoring}, frozenFirst=${r1FrozenFirst}, mutedProbes=${r1FrozenMuted}, focusElapsedMs=${r1Click?.firstFocusElapsedMs}, actions(focus=${r1Click?.focusCalls},open=${r1Click?.openWindowCalls}), opened=${r1OpenedRoom}, clicks(owner=${r1OwnerClicks},frozen=${r1FrozenClicks},stale=${r1StaleClicks})`,
            );
          } finally {
            if (firstRoundFrozenTab) await firstRoundFrozenTab.close().catch(() => {});
            if (firstRoundOwnerTab) await firstRoundOwnerTab.close().catch(() => {});
          }

          const noClickDoubleAction =
            clickActionLog.length >= 10 &&
            clickActionLog.every((c) => !(c.focusCalls > 0 && c.openWindowCalls > 0) && c.focusCalls + c.openWindowCalls <= 1);
          ok(
            "no notificationclick ever calls both focus() and openWindow() (at most one window action per click)",
            noClickDoubleAction,
            JSON.stringify(clickActionLog),
          );
        } finally {
          if (staleUseHereTab) await staleUseHereTab.close().catch(() => {});
        }
      } finally {
        if (elsewhereTab) await elsewhereTab.close().catch(() => {});
        if (demoTab) await demoTab.close().catch(() => {});
        await send("Target.activateTarget", { targetId: page.targetId }).catch(() => {});
        await page.cmd("Page.bringToFront").catch(() => {});
        await page.cmd("Emulation.setFocusEmulationEnabled", { enabled: true }).catch(() => {});
      }

      // Preview off (`notification_preview = false` in mr.config): hides sender, room and message text.
      const hiddenText = "secret-preview-off-payload-99";
      await page.eval(`localStorage.setItem('mr.config', 'notification_preview = false\\n')`);
      await page.navigate(sessionUrl);
      await page.waitFor(synced, "synced with preview off", 60000);
      await afterStart(page, "alice");
      await installShowSpy();
      await openRoom("Notice Away");
      await sleep(1500);
      await bobSend(loungeId, hiddenText);
      const shownOff = await waitShown(1);
      const offNote = shownOff[0] ?? null;
      const noticeKeyAfterReload = await page.eval("localStorage.getItem('mr.notice_key')");
      const previewHidden =
        offNote?.title === "matrix-rat" &&
        offNote?.options?.body === "New message" &&
        !offNote.title.includes(bobName) &&
        !offNote.title.includes("Test Lounge") &&
        !offNote.options.body.includes(hiddenText) &&
        offNote.options?.data?.room_id === loungeId &&
        noticeKeyAfterReload === noticeKey1 &&
        offNote?.options?.tag === tag1;
      ok(
        "notification preview off hides sender, room and message text (and keyed tag stays stable across reload)",
        previewHidden,
        offNote
          ? `title=${JSON.stringify(offNote.title)}, body=${JSON.stringify(offNote.options?.body)}, keyStable=${noticeKeyAfterReload === noticeKey1}, tagStable=${offNote?.options?.tag === tag1}`
          : "no notification",
      );
      // Close lingering notifications before next check and restore mr.config.
      await evalInWorker(
        page.browserContextId,
        homeserver,
        `(async () => { for (const n of await self.registration.getNotifications()) n.close(); return true; })()`,
      ).catch(() => {});
      await page.eval(`localStorage.removeItem('mr.config')`);

      // Privacy: neither message body, room ID, opaque notification tag, nor notice key leaked onto the console.
      const leakedNotice = [msg1, msg1b, hiddenText, loungeId, tag1, noticeKey1].filter((v) =>
        v && consoleLines.some((line) => line.includes(v)),
      );
      ok("notification content, room IDs, tags and notice key never reach the console", leakedNotice.length === 0);

      // WorkerPending path (Android Chrome first visit while sw.js is installing):
      // waits on navigator.serviceWorker.ready and delivers through showNotification instead of
      // dropping or falling back to throwing new Notification.
      const pendingScript = await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
        source: `(() => {
          window.__pendingShown = [];
          window.__pendingThrows = 0;
          let resolveReady = null;
          const readyPromise = new Promise((r) => { resolveReady = r; });
          const installingReg = Object.create(ServiceWorkerRegistration.prototype);
          Object.defineProperty(installingReg, "active", { configurable: true, get: () => null });
          Object.defineProperty(installingReg, "installing", { configurable: true, get: () => null });
          Object.defineProperty(installingReg, "waiting", { configurable: true, get: () => null });
          installingReg.update = () => Promise.resolve();
          installingReg.addEventListener = () => {};
          const activeReg = Object.create(ServiceWorkerRegistration.prototype);
          Object.defineProperty(activeReg, "active", { configurable: true, get: () => ({ state: "activated" }) });
          activeReg.showNotification = (title, options) => {
            window.__pendingShown.push({ title, options });
            return Promise.resolve();
          };
          activeReg.getNotifications = () => Promise.resolve([]);
          window.__resolveSwReady = () => { if (resolveReady) resolveReady(activeReg); return true; };
          Object.defineProperty(ServiceWorkerContainer.prototype, "controller", { configurable: true, get: () => null });
          Object.defineProperty(ServiceWorkerContainer.prototype, "ready", { configurable: true, get: () => readyPromise });
          ServiceWorkerContainer.prototype.register = () => Promise.resolve(installingReg);
          function ThrowingNotification() {
            window.__pendingThrows++;
            throw new TypeError("Illegal constructor");
          }
          ThrowingNotification.permission = "granted";
          ThrowingNotification.requestPermission = () => Promise.resolve("granted");
          window.Notification = ThrowingNotification;
        })();`,
      });
      try {
        await page.navigate(sessionUrl);
        await page.waitFor(synced, "synced with pending serviceWorker.ready", 60000);
        await afterStart(page, "alice");
        await openRoom("Notice Away");
        await sleep(1500);
        const pendingMsg = "arrived while worker installing";
        await bobSend(loungeId, pendingMsg);
        // Give sync time to deliver the event to notify_dom while ready is still pending.
        await sleep(1500);
        const beforeReady = await page.eval("({ shown: window.__pendingShown.length, throws: window.__pendingThrows })");
        await page.eval("window.__resolveSwReady()");
        const endPending = Date.now() + 10000;
        let pendingShown = [];
        while (Date.now() < endPending) {
          pendingShown = await page.eval("window.__pendingShown");
          if (pendingShown.length >= 1) break;
          await sleep(100);
        }
        const afterThrows = await page.eval("window.__pendingThrows");
        const pendingToast = (await page.text()).includes("could not start the app's worker") ||
          (await page.text()).includes("reload once ready");
        ok(
          "while service worker is installing, notification waits for serviceWorker.ready and shows through registration",
          beforeReady.shown === 0 &&
            beforeReady.throws === 0 &&
            afterThrows === 0 &&
            !pendingToast &&
            pendingShown[0]?.options?.body === pendingMsg &&
            pendingShown[0]?.options?.tag === tag1,
          `before=${JSON.stringify(beforeReady)}, afterShown=${pendingShown.length}, afterThrows=${afterThrows}, toast=${pendingToast}`,
        );
      } finally {
        await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: pendingScript.identifier });
      }

      // Service worker register() failure + throwing new Notification: toasts truthful words once.
      const regFailScript = await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
        source: `(() => {
          window.__regFailThrows = 0;
          Object.defineProperty(ServiceWorkerContainer.prototype, "controller", { configurable: true, get: () => null });
          Object.defineProperty(ServiceWorkerContainer.prototype, "ready", { configurable: true, get: () => new Promise(() => {}) });
          ServiceWorkerContainer.prototype.register = () => Promise.reject(new Error("sw-reg-secret-err"));
          function ThrowingNotification() {
            window.__regFailThrows++;
            throw new TypeError("Illegal constructor");
          }
          ThrowingNotification.permission = "granted";
          ThrowingNotification.requestPermission = () => Promise.resolve("granted");
          window.Notification = ThrowingNotification;
        })();`,
      });
      try {
        await page.navigate(sessionUrl);
        await page.waitFor(synced, "synced with rejected sw.register", 60000);
        await afterStart(page, "alice");
        await openRoom("Notice Away");
        await sleep(1500);
        const logStart = consoleLines.length;
        await bobSend(loungeId, "notice after sw register failed");
        const endFail = Date.now() + 25000;
        let failToast = false;
        let failThrows = 0;
        while (Date.now() < endFail && (!failToast || failThrows < 1)) {
          failThrows = await page.eval("window.__regFailThrows");
          if (!failToast && (await page.text()).includes("Notifications could not start the app's worker")) {
            failToast = true;
          }
          if (!failToast || failThrows < 1) await sleep(100);
        }
        const failLogs = consoleLines.slice(logStart);
        const kindLogged = failLogs.filter((l) =>
          l.includes("matrix-rat: notifications could not start the app's service worker"),
        ).length;
        const secretLeaked = failLogs.some((l) => l.includes("sw-reg-secret-err"));
        ok(
          "when sw.register fails and new Notification throws, toasts truthful worker failure once",
          failThrows >= 1 && failToast && kindLogged === 1 && !secretLeaked,
          `throws=${failThrows}, toast=${failToast}, kindLogged=${kindLogged}, secretLeaked=${secretLeaked}`,
        );
      } finally {
        await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: regFailScript.identifier });
      }

      // Fallback 1: without navigator.serviceWorker, falls back to new Notification with ONE
      // shared onclick handler across notifications (no per-notification closure leak).
      const fallbackScript1 = await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
        source: `(() => {
          Object.defineProperty(Navigator.prototype, "serviceWorker", { configurable: true, get: () => undefined });
          window.__fallback = [];
          function StubNotification(title, options) {
            this.title = title;
            this.options = options;
            this.tag = options?.tag ?? "";
            this.data = options?.data ?? null;
            this.closed = false;
            this.onclick = null;
            this.onclose = null;
            this.close = () => { this.closed = true; };
            window.__fallback.push(this);
          }
          StubNotification.permission = "granted";
          StubNotification.requestPermission = () => Promise.resolve("granted");
          window.Notification = StubNotification;
        })();`,
      });
      try {
        await page.navigate(sessionUrl);
        await page.waitFor(synced, "synced without serviceWorker (fallback)", 60000);
        await afterStart(page, "alice");
        await openRoom("Notice Away");
        await sleep(1500);
        const fbMsg1 = "fallback without worker 1";
        const fbMsg2 = "fallback without worker 2";
        await bobSend(loungeId, fbMsg1);
        await bobSend(secondId, fbMsg2);
        const fbEnd = Date.now() + 25000;
        let fbCount = 0;
        while (Date.now() < fbEnd && fbCount < 2) {
          fbCount = await page.eval("window.__fallback.length");
          if (fbCount < 2) await sleep(100);
        }
        const fbShared = fbCount >= 2 && (await page.eval("window.__fallback[0].onclick === window.__fallback[1].onclick && typeof window.__fallback[0].onclick === 'function'"));
        const fbNote = await page.eval(
          "window.__fallback[0] ? { title: window.__fallback[0].title, body: window.__fallback[0].options?.body, room: window.__fallback[0].options?.data?.room_id, tag: window.__fallback[0].tag } : null",
        );
        if (fbCount >= 1) {
          await page.eval("(() => { const n = window.__fallback[0]; n.onclick?.({ currentTarget: n, target: n }); return true; })()");
        }
        const fbOpened =
          fbCount >= 1 &&
          (await page.waitFor((t) => t.split("\n")[0].includes("Test Lounge"), "fallback onclick opens room", 15000));
        const fbClosed = fbCount >= 1 && (await page.eval("window.__fallback[0].closed === true"));
        ok(
          "without a service worker, falls back to new Notification with a single shared onclick handler",
          !!fbNote && fbShared && fbNote.body === fbMsg1 && fbNote.room === loungeId && fbNote.tag === tag1 && fbOpened && fbClosed,
          fbNote ? `shared=${fbShared}, opened=${fbOpened}, closed=${fbClosed}` : "no fallback notification",
        );
      } finally {
        await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: fallbackScript1.identifier });
      }

      // Fallback 2 (Android Chrome Illegal constructor): no panic, logs and toasts ONCE across multiple notices.
      const fallbackScript2 = await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
        source: `(() => {
          Object.defineProperty(Navigator.prototype, "serviceWorker", { configurable: true, get: () => undefined });
          window.__throws = 0;
          function ThrowingNotification() {
            window.__throws++;
            throw new TypeError("Illegal constructor secret-notify-err");
          }
          ThrowingNotification.permission = "granted";
          ThrowingNotification.requestPermission = () => Promise.resolve("granted");
          window.Notification = ThrowingNotification;
        })();`,
      });
      try {
        await page.navigate(sessionUrl);
        await page.waitFor(synced, "synced with throwing Notification", 60000);
        await afterStart(page, "alice");
        await openRoom("Notice Away");
        await sleep(1500);
        const logStart = consoleLines.length;
        await bobSend(loungeId, "first throwing notice");
        await bobSend(secondId, "second throwing notice");
        const endThrow = Date.now() + 25000;
        let throws = 0;
        let toastShown = false;
        while (Date.now() < endThrow && (throws < 2 || !toastShown)) {
          throws = await page.eval("window.__throws");
          if (!toastShown && (await page.text()).includes("Notifications are not available in this browser")) {
            toastShown = true;
          }
          if (throws < 2 || !toastShown) await sleep(100);
        }
        await sleep(400);
        const newLogs = consoleLines.slice(logStart);
        const onceLogs = newLogs.filter((line) =>
          line.includes("matrix-rat: notifications are not available without a service worker"),
        );
        const rawErrLeaked = newLogs.some(
          (line) => line.includes("Illegal constructor") || line.includes("secret-notify-err"),
        );
        const alive = !(await page.overlay()).shown && (await page.text()).includes("Rooms");
        ok(
          "throwing new Notification (Android Chrome) does not panic and logs/notes once",
          throws >= 2 && toastShown && onceLogs.length === 1 && !rawErrLeaked && alive,
          `throws=${throws}, logs=${onceLogs.length}, toast=${toastShown}, alive=${alive}`,
        );
      } finally {
        await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: fallbackScript2.identifier });
      }
    } finally {
      // Switch away from Notice Away and leave the unopened secondId before awayId: leaving
      // the open room first makes the app auto-open secondId just as the harness leaves and
      // forgets it out-of-band, which can race secondId's initial `/messages` (403 on Tuwunel).
      try {
        await page.key("k", "KeyK", 75, 2);
        await page.type("test lounge");
        if (await page.waitText("Test Lounge", 5000)) {
          await page.key("Enter", "Enter", 13);
        }
        await page.waitFor((t) => (t.split("\n")[0] ?? "").includes("Test Lounge"), "Test Lounge before leaving notice rooms", 5000);
        await page.key("k", "KeyK", 75, 2);
        await page.key("Escape", "Escape", 27);
      } catch {}
      for (const roomId of [secondId, awayId]) {
        if (roomId && currentToken) {
          await hsCall("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, currentToken, {}).catch(() => {});
          await hsCall("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, currentToken, {}).catch(() => {});
        }
      }
      if (secondId && bobToken) {
        await hsCall("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(secondId)}/leave`, bobToken, {}).catch(() => {});
        await hsCall("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(secondId)}/forget`, bobToken, {}).catch(() => {});
      }
      if (bobToken) {
        await hsCall("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
      }
    }
    // Reload cleanly with service worker restored before the rest of part 5.
    await page.navigate(sessionUrl);
    await page.waitFor(synced, "clean session reload after notification checks", 60000);
    await afterStart(page, "alice");
  }

  // Task 193 live session checks: no "● synced" on bottom bar, Settings Connection shows
  // "● synced", and live @2 across 2 rooms jumps through both on phone.
  {
    const hsCall = async (method, path, token, body = undefined) => {
      const headers = { "Content-Type": "application/json" };
      if (token) headers.Authorization = `Bearer ${token}`;
      const res = await fetch(`${homeserver}${path}`, {
        method,
        headers,
        body: body === undefined ? undefined : JSON.stringify(body),
      });
      return { ok: res.ok, status: res.status, json: await res.json().catch(() => ({})) };
    };
    const sess = await page.eval(read);
    const currentToken = sess.r?.tokens?.access;
    const aliceUserId = sess.r?.user;
    const syncedBot = (await page.text()).split("\n").at(-1) ?? "";
    const noSyncedOnBot = !syncedBot.includes("● synced");
    await page.key("F2", "F2", 113);
    const settingsOpened = await page.waitText("Settings", 10000);
    const settingsText = await page.text();
    const connRowOk = settingsText
      .split("\n")
      .some((l) => l.includes("Connection") && l.includes("● synced"));
    await page.key("Escape", "Escape", 27);
    await page.waitGone("Settings", 10000);
    ok("live session: bottom bar omits ● synced while Settings Connection shows ● synced",
      noSyncedOnBot && settingsOpened && connRowOk,
      `noSynced=${noSyncedOnBot}, settings=${settingsOpened}, conn=${connRowOk}`);

    let bobToken = "";
    const barRooms = [];
    let jumpedFirst = false;
    let jumpedSecond = false;
    let monSawOne = false;
    let readMs = 0;
    let oneMs = 0;
    let atOne = "";
    try {
      // Ensure Test Lounge is open so created rooms stay unread in background.
      await page.key("k", "KeyK", 75, 2);
      await page.type("test lounge");
      if (await page.waitText("Test Lounge", 15000)) {
        await page.key("Enter", "Enter", 13);
      }
      await page.waitFor((t) => (t.split("\n")[0] ?? "").includes("Test Lounge"), "Test Lounge open", 15000);
      await page.key("k", "KeyK", 75, 2);
      await page.key("Escape", "Escape", 27);

      const bobLogin = await hsCall("POST", "/_matrix/client/v3/login", null, {
        type: "m.login.password",
        identifier: { type: "m.id.user", user: "bob" },
        password: "bobpass",
        initial_device_display_name: "smoke bars sender",
      });
      bobToken = bobLogin.json?.access_token ?? "";
      const bobUserId = bobLogin.json?.user_id ?? "";
      if (bobToken) secret(bobToken);

      // The two rooms made below have to be the only ones with mentions, or `@2 in 2 rooms`
      // is reached by one of them and some other room before the second one is there.
      // The test homeserver's admin room, which alice (its first user) cannot leave, gets
      // an `@room` notice from the server whenever a test reports an event. So her rooms
      // are marked read first; then the first room is made, and its mention is waited for
      // alone before the second room is made: any other room still counted fails it there.
      const readFrom = Date.now();
      const joinedBefore = await hsCall("GET", "/_matrix/client/v3/joined_rooms", currentToken);
      for (const rid of joinedBefore.json?.joined_rooms ?? []) {
        const room = encodeURIComponent(rid);
        const last = await hsCall("GET", `/_matrix/client/v3/rooms/${room}/messages?dir=b&limit=1`, currentToken);
        const eventId = last.json?.chunk?.[0]?.event_id;
        if (eventId) {
          await hsCall("POST", `/_matrix/client/v3/rooms/${room}/read_markers`, currentToken, {
            "m.fully_read": eventId,
            "m.read": eventId,
          });
        }
      }
      readMs = Date.now() - readFrom;

      const makeBarRoom = async (name) => {
        const res = await hsCall("POST", "/_matrix/client/v3/createRoom", currentToken, {
          name,
          preset: "public_chat",
          invite: bobUserId ? [bobUserId] : [],
        });
        const rid = res.json?.room_id;
        if (!rid) return;
        barRooms.push(rid);
        if (bobToken) {
          await hsCall("POST", `/_matrix/client/v3/join/${encodeURIComponent(rid)}`, bobToken, {});
          await hsCall(
            "PUT",
            `/_matrix/client/v3/rooms/${encodeURIComponent(rid)}/send/m.room.message/smoke-bar-${Date.now()}-${barRooms.length}`,
            bobToken,
            {
              msgtype: "m.text",
              body: `${aliceUserId || "@alice"} ping ${name}`,
              "m.mentions": aliceUserId ? { user_ids: [aliceUserId] } : {},
            },
          );
        }
      };
      // The rows of the room list (the left pane) that show a count, and the status line.
      const counted = (t) => {
        const lines = t.split("\n");
        const rows = lines.filter((line) => /^[│┃][^│┃]*\s\d+\+?\s*[│┃]/.test(line));
        return [(lines.at(-1) ?? "").trim(), ...rows.map((line) => (line.split(/[│┃]/)[1] ?? "").trim())];
      };

      await makeBarRoom("Mention Bar One");
      // The first room's mention alone: the status line counts one mention in one room while
      // that room's row in the room list shows its count. The row's count and the room's
      // mentions come with the same room summary, so the one mention counted is that room's
      // (another room's mention, counted before the first room is there, does not pass).
      const oneFrom = Date.now();
      monSawOne = await page.waitFor((t) => {
        const [bot, ...rows] = counted(t);
        return bot.includes("@1 in 1 room") && rows.some((row) => row.startsWith("Mention B"));
      }, "live monitor @1 in 1 room, Mention Bar One's", 30000);
      oneMs = Date.now() - oneFrom;
      if (!monSawOne) atOne = `, at @1=${JSON.stringify(counted(await page.text()))}`;
      await makeBarRoom("Mention Bar Two");

      const monSawTwo = await page.waitFor(
        (t) => (t.split("\n").at(-1) ?? "").includes("@2 in 2 rooms"),
        "live monitor @2 in 2 rooms",
        30000,
      );
      await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
      await page.size(390, 844, true);
      const phoneSawTwo = await page.waitFor((t) => {
        const lines = t.split("\n");
        const top = lines[0] ?? "";
        const bot = lines[lines.length - 1] ?? "";
        const trimmed = bot.trim();
        if (!trimmed.startsWith("@2")) return false;
        const leftPad = bot.indexOf(trimmed);
        const rightPad = bot.length - leftPad - trimmed.length;
        return top.includes("‹ Rooms") && Math.abs(leftPad - rightPad) <= 1 && !/[●◌○✕]/.test(bot);
      }, "live phone ‹ Rooms and centered @2", 15000);
      const phoneBot = ((await page.text()).split("\n").at(-1) ?? "");
      // The status line is drawn anew whenever something in it changes: a tap aimed at it
      // just before then lands on something else (`pressInRowSteady`).
      const tapTwo = await page.pressInRowSteady("@2", -1, 91);
      jumpedFirst = await page.waitFor((t) => {
        const lines = t.split("\n");
        const hdr = lines.slice(0, 2).join("\n");
        const bot = lines[lines.length - 1] ?? "";
        return (hdr.includes("Mention Bar One") || hdr.includes("Mention Bar Two")) && bot.includes("@1");
      }, "tap @2 jumps to first mentioned room", 15000);
      const afterFirst = await page.text();
      const firstHeader = afterFirst.split("\n").slice(0, 2).join("\n");
      const tapOne = await page.pressInRowSteady("@1", -1, 92);
      jumpedSecond = await page.waitFor((t) => {
        const hdr = t.split("\n").slice(0, 2).join("\n");
        const other = firstHeader.includes("Mention Bar One") ? "Mention Bar Two" : "Mention Bar One";
        return hdr.includes(other);
      }, "tap @1 jumps to second mentioned room", 15000);
      // What the screen showed after each tap, for a failure to say where it went.
      const shown = (t) => {
        const lines = t.split("\n");
        return [lines[0], lines[1], lines.at(-1)].map((line) => (line ?? "").trim());
      };
      const after = jumpedFirst && jumpedSecond ? ""
        : `, after first=${JSON.stringify(shown(afterFirst))}, after second=${JSON.stringify(shown(await page.text()))}`;
      ok("live session @2 across 2 rooms: monitor shows @2 in 2 rooms, phone shows centered @2 + ‹ Rooms and taps through both",
        monSawOne && monSawTwo && phoneSawTwo && tapTwo.landed && jumpedFirst && tapOne.landed && jumpedSecond,
        `one=${monSawOne} (marked read in ${readMs} ms, @1 seen after ${oneMs} ms)${atOne}, mon=${monSawTwo}, phone=${phoneSawTwo}, bot=${JSON.stringify(phoneBot)}, tapped=${tapTwo.landed}/${tapOne.landed}, ` +
        `first=${jumpedFirst}, second=${jumpedSecond}${after}`);
    } finally {
      // Wait for the browser's mark-read sequence (m.read -> m.fully_read) on the rooms we
      // just jumped into to finish before leaving them out-of-band via currentToken;
      // otherwise `/leave` lands on the homeserver while `m.fully_read` is still in flight
      // and the server answers `403 Forbidden` before `/sync` tells the app we left.
      const expectedFullyRead = (jumpedFirst ? 1 : 0) + (jumpedSecond ? 1 : 0);
      if (barRooms.length > 0 && expectedFullyRead > 0) {
        const hasReceiptResp = (rid, kind) =>
          responses.some((r) => {
            if (r.session !== page.sessionId || !r.path.includes(`/receipt/${kind}/`)) return false;
            let decoded = r.path;
            try {
              decoded = decodeURIComponent(r.path);
            } catch {}
            return decoded.includes(`/rooms/${rid}/receipt/${kind}/`);
          });
        const receiptDeadline = Date.now() + 10000;
        while (Date.now() < receiptDeadline) {
          const done = barRooms.filter((rid) => hasReceiptResp(rid, "m.fully_read")).length;
          if (done >= expectedFullyRead) break;
          await sleep(50);
        }
      }
      await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: false }).catch(() => {});
      await page.size(1280, 800, false).catch(() => {});
      await page.waitGeometry((x) => x.columns >= 100).catch(() => {});
      // Switch back to Test Lounge before leaving barRooms out-of-band: leaving the currently
      // open room in barRooms makes the app auto-open the other barRooms room right as the loop
      // leaves and forgets it, racing its initial `/messages` (403 on Tuwunel).
      try {
        await page.key("k", "KeyK", 75, 2);
        await page.type("test lounge");
        if (await page.waitText("Test Lounge", 5000)) {
          await page.key("Enter", "Enter", 13);
        }
        await page.waitFor((t) => (t.split("\n")[0] ?? "").includes("Test Lounge"), "Test Lounge before leaving barRooms", 5000);
        await page.key("k", "KeyK", 75, 2);
        await page.key("Escape", "Escape", 27);
      } catch {}
      for (const rid of barRooms) {
        if (currentToken) {
          await hsCall("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(rid)}/leave`, currentToken, {}).catch(() => {});
          await hsCall("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(rid)}/forget`, currentToken, {}).catch(() => {});
        }
        if (bobToken) {
          await hsCall("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(rid)}/leave`, bobToken, {}).catch(() => {});
          await hsCall("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(rid)}/forget`, bobToken, {}).catch(() => {});
        }
      }
      if (bobToken) {
        await hsCall("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
      }
    }
  }

  // Something is being written in the first page when it stops; the stopped page
  // offers to copy it, never showing it.
  const unsentDraft = "unsent-draft-smoke-c36";
  secret(unsentDraft);
  await page.key("3", "Digit3", 51, 1); // Alt-3 focus composer
  await sleep(100);
  await page.type(unsentDraft);
  const unsentTyped = await page.waitText(unsentDraft, 5000);

  // One page runs the session: a second page of the origin (the same browser) says so
  // and offers "Use here"; taking over stops the first page, which says so.
  const second = await Page.open("second", sessionUrl, 1280, 800, "dark", page.context);
  const elsewhere = await second.waitOverlay((o) => o.shown && o.button !== null, "Use here");
  const elsewhereBarShown = await second.eval("!document.getElementById('bar').hidden && document.getElementById('bar').getBoundingClientRect().height > 0");
  ok("a second page says matrix-rat is open elsewhere and offers Use here, running nothing (with #bar visible)",
    !!elsewhere?.shown && elsewhere.text.includes("open in another tab or window") &&
    elsewhere.button === "Use here" && !elsewhere.grid && elsewhereBarShown, elsewhere?.text ?? "no overlay");
  await second.screenshot("10-elsewhere.png");
  await second.clickOverlayButton();
  const tookOver = await second.waitFor(synced, "the session in the second page", 60000) &&
    (await afterStart(second, "alice"));
  const tookOverBarHidden = await second.eval("document.getElementById('bar').hidden === true");
  ok("Use here: the second page runs the session (#bar hides again)",
    tookOver && !(await second.overlay()).shown && tookOverBarHidden);
  const stopped = await page.waitOverlay((o) => o.shown, "the first page's stop");
  const stoppedBarShown = await page.eval("!document.getElementById('bar').hidden && document.getElementById('bar').getBoundingClientRect().height > 0");
  ok("the first page stopped and says so, with Reload and #bar visible",
    !!stopped?.shown && stopped.text.includes("this page stopped") && stopped.linkText === "Reload" &&
    stopped.button === null && stoppedBarShown, stopped?.text ?? "no overlay");
  const draftOffer = await page.eval(`(() => { const b = document.getElementById('overlay-draft');
    const r = b.getBoundingClientRect(); const draft = ${JSON.stringify(unsentDraft)};
    const stored = Object.values(localStorage).concat(Object.values(sessionStorage))
      .some((value) => String(value).includes(draft));
    return { shown: !b.hidden, label: b.textContent, at: [r.left + r.width / 2, r.top + r.height / 2],
      onOverlay: document.getElementById('overlay').textContent.includes(draft), stored }; })()`);
  await send("Browser.grantPermissions", {
    permissions: ["clipboardReadWrite", "clipboardSanitizedWrite"],
    origin: new URL(sessionUrl).origin,
    browserContextId: page.browserContextId,
  });
  await page.eval("navigator.clipboard.writeText('').then(() => true, () => false)");
  if (draftOffer.shown) await page.click(draftOffer.at[0], draftOffer.at[1]);
  await sleep(200);
  const draftCopied = await page.eval("navigator.clipboard.readText().catch(() => '')");
  const draftLabel = await page.eval("document.getElementById('overlay-draft').textContent");
  ok("the stopped page offers Copy unsent draft, which copies what was being written without showing or storing it, and says Copied",
    unsentTyped && draftOffer.shown && draftOffer.label === "Copy unsent draft" && !draftOffer.onOverlay &&
      !draftOffer.stored && draftCopied === unsentDraft && draftLabel === "Copied",
    `typed=${unsentTyped}, shown=${draftOffer.shown}, label=${draftOffer.label}, onOverlay=${draftOffer.onOverlay}, ` +
      `stored=${draftOffer.stored}, copied=${draftCopied === unsentDraft}, after=${draftLabel}`);
  // Where the browser refuses the copy: it says so, and shows the text selected, for a copy
  // by hand.
  await page.eval("navigator.clipboard.writeText = () => Promise.reject(new DOMException('refused', 'NotAllowedError')); true");
  if (draftOffer.shown) await page.click(draftOffer.at[0], draftOffer.at[1]);
  await sleep(200);
  const draftByHand = await page.eval(`(() => { const draft = ${JSON.stringify(unsentDraft)};
    const status = document.getElementById('overlay-draft-status');
    const field = document.getElementById('overlay-draft-text'); const r = field.getBoundingClientRect();
    const stored = Object.values(localStorage).concat(Object.values(sessionStorage))
      .some((value) => String(value).includes(draft));
    return { status: status.hidden ? null : status.textContent, shown: !field.hidden && r.height > 0,
      value: field.value === draft, selected: document.activeElement === field &&
        field.selectionStart === 0 && field.selectionEnd === draft.length,
      label: document.getElementById('overlay-draft').textContent, stored }; })()`);
  ok("a refused copy says Couldn't copy and shows the draft selected, for a copy by hand",
    draftByHand.status === "Couldn't copy; select the text and copy it by hand" && draftByHand.shown &&
      draftByHand.value && draftByHand.selected && draftByHand.label === "Copy unsent draft" && !draftByHand.stored,
    JSON.stringify({ ...draftByHand, value: draftByHand.value }));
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
    (await page.waitFor(synced, "the session back in the first page", 60000)) && (await afterStart(page, "alice")));
  // The draft written before the stop was stored and came back: it goes, so that what
  // follows starts with an empty composer.
  if (await page.waitText(unsentDraft, 5000)) {
    await page.key("3", "Digit3", 51, 1); // Alt-3 focus composer
    await sleep(100);
    await page.key("c", "KeyC", 67, 2); // Ctrl-C clears the composer
    await sleep(1600);
  }

  // A soft logout's mark (as mark_soft_logout writes it): the next start asks to log in
  // again, and the same device and stores are kept.
  await page.eval(`(() => { const r = JSON.parse(localStorage.getItem('mr.session'));
    r.soft_logout = true; delete r.tokens; localStorage.setItem('mr.session', JSON.stringify(r)); return true; })()`);
  await page.navigate(sessionUrl);
  ok("a soft logout's mark asks to log in again", await page.waitText("Re-authenticate session", 60000));
  await page.screenshot("9-reauth.png");
  await page.type("alicepass");
  await page.key("Enter", "Enter", 13);
  const back = await page.waitFor(synced, "the sync after logging in again", 60000) &&
    (await afterStart(page, "alice"));
  const renewed = await page.eval(read);
  if (renewed.r?.tokens) secret(renewed.r.tokens.access, renewed.r.tokens.refresh);
  ok("logging in again keeps the device and the stores; the mark goes", back &&
    renewed.r?.device === record?.device && renewed.r?.store === record?.store &&
    !renewed.r?.soft_logout && !!renewed.r?.tokens?.access && renewed.p === passphrase);

  // Fix 5 (Report E): /goto YYYY-MM-DD on live Continuwuity via /messages fallback.
  await page.key("k", "KeyK", 75, 2);
  await page.type("test lounge");
  await page.waitText("Test Lounge", 10000);
  await page.key("Enter", "Enter", 13);
  await page.waitFor((t) => t.split("\n")[0].includes("Test Lounge"), "Test Lounge open for /goto", 15000);
  await page.key("k", "KeyK", 75, 2);
  await page.key("Escape", "Escape", 27);
  await page.key("3", "Digit3", 51, 1); // Alt-3 focus composer
  await sleep(100);
  await page.type("goto-check-msg");
  await page.key("Enter", "Enter", 13);
  await page.waitText("goto-check-msg", 15000);
  const nowDate = new Date();
  const todayIso = `${nowDate.getFullYear()}-${String(nowDate.getMonth() + 1).padStart(2, "0")}-${String(nowDate.getDate()).padStart(2, "0")}`;
  await page.type(`/goto ${todayIso}`);
  await page.key("Enter", "Enter", 13);
  await page.waitGone(`/goto ${todayIso}`, 5000);
  await sleep(1000);
  const gotoTodayText = await page.text();
  const gotoTodayOk = gotoTodayText.includes("Test Lounge") &&
    !gotoTodayText.includes("Could not look up that date") &&
    !gotoTodayText.includes("Homeserver does not support");
  await page.key("3", "Digit3", 51, 1); // Alt-3 focus composer again
  await sleep(100);
  await page.type("/goto 2099-01-01");
  await page.key("Enter", "Enter", 13);
  const gotoFutureToast = await page.waitText("That date is in the future", 15000);
  await page.key("c", "KeyC", 67, 2); // Ctrl-C clear composer draft
  await sleep(100);
  ok("/goto YYYY-MM-DD works on Continuwuity via /messages fallback (today succeeds, 2099-01-01 shows future toast)",
    gotoTodayOk && gotoFutureToast,
    `todayOk=${gotoTodayOk}, futureToast=${gotoFutureToast}`);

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
  const afterLogout = await page.eval(`(() => ({
    local: Object.keys(localStorage).sort(),
    session: Object.keys(sessionStorage).sort(),
    mrSession: localStorage.getItem('mr.session'),
    mrPass: localStorage.getItem('mr.passphrase'),
    mrNoticeKey: localStorage.getItem('mr.notice_key'),
    mrHomeserver: localStorage.getItem('mr.homeserver'),
    mrOauthPending: sessionStorage.getItem('mr.oauth.pending'),
    mrOauthClients: localStorage.getItem('mr.oauth.clients'),
    mrNote: sessionStorage.getItem('mr.note'),
    mrwKeys: [...Object.keys(localStorage), ...Object.keys(sessionStorage)].filter((k) => k.startsWith('mrw.')),
  }))()`);
  const expectedHomeserver = homeserver.replace(/\/$/, "");
  const prefilledAfterLogout = await page.waitText(expectedHomeserver, 5000);
  const loginTextAfterLogout = await page.text();
  const accountKeysGone =
    afterLogout.mrSession === null &&
    afterLogout.mrPass === null &&
    afterLogout.mrNoticeKey === null &&
    afterLogout.mrOauthPending === null &&
    afterLogout.mrOauthClients === null &&
    afterLogout.mrNote === null &&
    afterLogout.mrwKeys.length === 0;
  ok("all session/account mr.* and mrw.* storage keys are gone after logout (only mr.homeserver URL kept & prefilled)",
    accountKeysGone && afterLogout.mrHomeserver === expectedHomeserver &&
    prefilledAfterLogout && !loginTextAfterLogout.includes("Homeserver   matrix.org"),
    `local=[${afterLogout.local.join(",")}], session=[${afterLogout.session.join(",")}], prefilled=${prefilledAfterLogout}`);
  let left = [];
  for (let i = 0; i < 100; i++) {
    left = (await page.eval(dbs)).filter((n) =>
      n.startsWith("mr-") || n.startsWith("mrw-") || n.startsWith("backup-mr-") || n.startsWith("backup-mrw-"));
    if (left.length === 0) break;
    await sleep(100);
  }
  ok("the next start deleted every IndexedDB database of the account", left.length === 0, `${left.length} left`);
  await page.screenshot("9-logged-out.png");

  // Task 163 item 1 (smoke): a planted mr.homeserver with control characters is refused
  // (falls back to matrix.org), and logging in by typing a bare server name (resolved via
  // .well-known to the local homeserver) remembers and prefills that exact bare name after
  // reload and logout (never the resolved client.homeserver() URL).
  await page.eval("localStorage.setItem('mr.homeserver', 'evil.example\\t\\nbar'); true");
  await page.navigate(sessionUrl);
  await page.waitText("Log in to Matrix", 60000);
  const badHsText = await page.text();
  ok("planted mr.homeserver containing control characters is refused (falls back to matrix.org)",
    badHsText.includes("matrix.org") && !badHsText.includes("evil.example"),
    `hasDefault=${badHsText.includes("matrix.org")}, leakedBad=${badHsText.includes("evil.example")}`);

  // The re-authenticate form's "Log out" (Esc shows what it loses): log in again typing a
  // bare server name (`bare-demo.example`, resolved via .well-known to `homeserver`), then
  // soft-logout, reload into Re-authenticate, and log out.
  const bareName = "bare-demo.example";
  await page.eval(`(() => {
    const origFetch = window.fetch.bind(window);
    window.fetch = function (input, init) {
      const url = typeof input === 'string' ? input : (input && input.url) || '';
      if (url === 'https://${bareName}/.well-known/matrix/client') {
        const resp = new Response(
          JSON.stringify({ 'm.homeserver': { base_url: ${JSON.stringify(homeserver)} } }),
          { status: 200, headers: { 'Content-Type': 'application/json' } }
        );
        Object.defineProperty(resp, 'url', { value: url });
        return Promise.resolve(resp);
      }
      return origFetch(input, init);
    };
    return true;
  })()`);
  await page.clearField();
  await page.type(bareName);
  await page.key("Tab", "Tab", 9);
  await page.type("alice");
  await page.key("Tab", "Tab", 9);
  await page.type("alicepass");
  await page.key("Enter", "Enter", 13);
  ok("logged in again for the re-authenticate form's Log out",
    await page.waitFor(synced, "the synced room list", 60000));
  const last = await page.eval(read);
  const bareStored = await page.eval("localStorage.getItem('mr.homeserver')");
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
  const bareAfterLogout = await page.eval("localStorage.getItem('mr.homeserver')");
  const barePrefilled = await page.waitText(bareName, 5000);
  const bareScreen = await page.text();
  ok("logging in with a bare homeserver name remembers and prefills that exact name after logout (not the resolved URL)",
    bareStored === bareName && bareAfterLogout === bareName && barePrefilled &&
    last.r?.homeserver?.startsWith(expectedHomeserver) && !bareScreen.includes(expectedHomeserver),
    `stored=${bareStored}, afterLogout=${bareAfterLogout}, resolved=${last.r?.homeserver}, prefilled=${barePrefilled}`);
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

  // Step 12 live room checks (after reload/offline/reauth so Step 12 Check never sits above
  // Test Lounge in IndexedDB during the offline check): pre-seed 65 messages, log in, open
  // room, send with desktop keys, receive live from bob, Save file download + delayed revoke,
  // scroll back via server back-pagination, resize keeping selected message visible, and
  // log out cleanly leaving zero mr.*/mrw.* keys or IndexedDB databases behind.
  const cs = async (method, path, token, body = undefined, contentType = "application/json") => {
    const headers = {};
    if (token) headers.Authorization = `Bearer ${token}`;
    if (body !== undefined) headers["Content-Type"] = contentType;
    const res = await fetch(`${homeserver}${path}`, {
      method,
      headers,
      body: body === undefined ? undefined : (contentType === "application/json" ? JSON.stringify(body) : body),
    });
    const data = await res.json().catch(() => null);
    return { status: res.status, ok: res.ok, data };
  };
  const bobLogin = await cs("POST", "/_matrix/client/v3/login", null, {
    type: "m.login.password",
    identifier: { type: "m.id.user", user: "bob" },
    password: "bobpass",
    initial_device_display_name: "step12-smoke-bob",
  });
  const bobToken = bobLogin.data?.access_token ?? "";
  if (bobToken) secret(bobToken);
  if (bobLogin.data?.device_id) secrets.push(bobLogin.data.device_id);
  let step12Room = null;
  let step12AliceToken = "";
  try {
    if (bobToken) {
      const alicePre = await cs("POST", "/_matrix/client/v3/login", null, {
        type: "m.login.password",
        identifier: { type: "m.id.user", user: "alice" },
        password: "alicepass",
        initial_device_display_name: "step12-smoke-alice-seed",
      });
      const alicePreToken = alicePre.data?.access_token ?? "";
      if (alicePreToken) secret(alicePreToken);
      if (alicePre.data?.device_id) secrets.push(alicePre.data.device_id);
      const created = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
        name: "Step 12 Check",
        preset: "public_chat",
      });
      step12Room = created.data?.room_id ?? null;
      if (step12Room && alicePreToken) {
        const encRoom = encodeURIComponent(step12Room);
        const seedTag = Date.now();
        for (let start = 1; start <= 64; start += 10) {
          const batch = [];
          for (let i = start; i < Math.min(start + 10, 65); i++) {
            const tag = String(i).padStart(2, "0");
            batch.push(cs("PUT", `/_matrix/client/v3/rooms/${encRoom}/send/m.room.message/s12h-${seedTag}-${i}`, bobToken, {
              msgtype: "m.text",
              body: `step12-hist-${tag}`,
            }));
          }
          await Promise.all(batch);
        }
        const joined = await cs("POST", `/_matrix/client/v3/join/${encRoom}`, alicePreToken, {});
        if (!joined.ok) info(`step12 join failed: status=${joined.status}`);
        await cs("PUT", `/_matrix/client/v3/rooms/${encRoom}/send/m.room.message/s12h-${seedTag}-65`, bobToken, {
          msgtype: "m.text",
          body: "step12-hist-65",
        });
      }
      if (alicePreToken) {
        await cs("POST", "/_matrix/client/v3/logout", alicePreToken, {}).catch(() => {});
      }
    }

    await page.clearField();
    await page.type(homeserver);
    await page.key("Tab", "Tab", 9);
    await page.type("alice");
    await page.key("Tab", "Tab", 9);
    await page.type("alicepass");
    await page.key("Enter", "Enter", 13);
    await page.waitFor(synced, "Step 12 live synced room list", 60000);
    // A fresh login again (the stores went with the logout): what the account offers by
    // itself (OFFERS) comes once more, and would take the room filter's keys or, after
    // the reloads below, the palette's "log out".
    await afterLogin(page, "alice");
    const s12Rec = (await page.eval(read)).r;
    if (s12Rec) {
      step12AliceToken = s12Rec.tokens?.access ?? "";
      secret(s12Rec.store, s12Rec.tokens?.access, s12Rec.tokens?.refresh);
      secrets.push(s12Rec.user, s12Rec.device);
    }

    // Filter the live room list via Ctrl-K (alice may hold many pending invites above Rooms)
    // and open "Step 12 Check".
    await page.key("k", "KeyK", 75, 2);
    await sleep(100);
    await page.type("Step 12 Check");
    const roomInList = !!step12Room && (await page.waitFor(
      (t) => t.split("\n").slice(2).some((l) => l.slice(0, 26).includes("Step 12 Check")),
      "Step 12 Check in filtered room list",
      30000,
    ));
    if (roomInList) {
      await page.key("Enter", "Enter", 13);
    }
    const roomOpened = roomInList && (await page.waitFor(
      (t) => t.split("\n")[0].includes("Step 12 Check") && t.includes("step12-hist-65"),
      "Step 12 Check opened with newest seeded message",
      30000,
    ));
    const oldestHiddenInitially = roomOpened && !(await page.text()).includes("step12-hist-01");
    ok("live session: opening a room shows its newest messages", roomOpened && oldestHiddenInitially,
      `opened=${roomOpened}, hist01NotYetLoaded=${oldestHiddenInitially}`);

    // Send a message with desktop keys and verify it reaches both timeline (above composer) and server.
    await page.key("3", "Digit3", 51, 1);
    await sleep(50);
    const sentText = `step12-sent-${Date.now()}`;
    await page.type(sentText);
    await page.key("Enter", "Enter", 13);
    const sentInGrid = await page.waitFor(
      (t) => {
        const lines = t.split("\n");
        const compIdx = lines.findIndex((l) => l.includes("3 Message"));
        const timelineLines = compIdx > 0 ? lines.slice(0, compIdx) : lines;
        return timelineLines.some((l) => l.includes(sentText));
      },
      "sent message in live timeline",
      30000,
    );
    let sentOnServer = false;
    if (step12Room && bobToken) {
      const encRoom = encodeURIComponent(step12Room);
      for (let i = 0; i < 30 && !sentOnServer; i++) {
        const recent = await cs("GET", `/_matrix/client/v3/rooms/${encRoom}/messages?dir=b&limit=5`, bobToken);
        sentOnServer = (recent.data?.chunk ?? []).some((e) => e.content?.body === sentText);
        if (!sentOnServer) await sleep(200);
      }
    }
    ok("live session: sending with desktop keys delivers message to timeline and server",
      sentInGrid && sentOnServer,
      `grid=${sentInGrid}, server=${sentOnServer}`);

    // Receive a message posted by the second test account (bob) without a reload.
    const recvText = `step12-recv-${Date.now()}`;
    if (step12Room && bobToken) {
      const encRoom = encodeURIComponent(step12Room);
      await cs("PUT", `/_matrix/client/v3/rooms/${encRoom}/send/m.room.message/s12r-${Date.now()}`, bobToken, {
        msgtype: "m.text",
        body: recvText,
      });
    }
    const receivedLive = await page.waitText(recvText, 30000);
    ok("live session: receiving a message from another account appears without reload", receivedLive);

    // Real file download (replaces smoke-download): bob uploads a small binary file and posts
    // it; alice opens the message's context menu -> Save; CDP captures exact name and bytes.
    if (downloadsDir && step12Room && bobToken) {
      await send("Browser.setDownloadBehavior", {
        behavior: "allow",
        browserContextId: page.browserContextId,
        downloadPath: downloadsDir,
        eventsEnabled: true,
      });
      await page.eval(`(() => {
        window.__dl = { created: [], revoked: [], timers: [], expectTimer: false };
        window.__dlOrig = {
          create: URL.createObjectURL.bind(URL),
          revoke: URL.revokeObjectURL.bind(URL),
          setTimeout: window.setTimeout.bind(window),
        };
        URL.createObjectURL = (blob) => {
          const u = window.__dlOrig.create(blob);
          window.__dl.created.push(u);
          window.__dl.expectTimer = true;
          return u;
        };
        URL.revokeObjectURL = (u) => {
          window.__dl.revoked.push(u);
          return window.__dlOrig.revoke(u);
        };
        window.setTimeout = (fn, ms, ...args) => {
          if (window.__dl.expectTimer && typeof ms === 'number' && ms >= 50000) {
            window.__dl.expectTimer = false;
            window.__dl.timers.push({ fn: () => fn(...args), ms });
            return 0;
          }
          return window.__dlOrig.setTimeout(fn, ms, ...args);
        };
        return true;
      })()`);

      const fileName = "live-check.bin";
      const payload = Buffer.concat([
        Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0xff, 0x42]),
        Buffer.from("matrix-rat live browser download check\n", "utf8"),
      ]);
      const up = await cs(
        "POST",
        `/_matrix/media/v3/upload?filename=${encodeURIComponent(fileName)}`,
        bobToken,
        payload,
        "application/octet-stream",
      );
      const mxc = up.data?.content_uri ?? "";
      if (mxc) {
        const encRoom = encodeURIComponent(step12Room);
        await cs("PUT", `/_matrix/client/v3/rooms/${encRoom}/send/m.room.message/s12f-${Date.now()}`, bobToken, {
          msgtype: "m.file",
          body: fileName,
          filename: fileName,
          url: mxc,
          info: { mimetype: "application/octet-stream", size: payload.length },
        });
      }
      const fileShown = !!mxc && (await page.waitText(fileName, 30000));
      const filePt = fileShown ? await page.find(fileName, 26) : null;
      let willBegin = null;
      let completed = null;
      if (filePt) {
        await page.click(filePt[0], filePt[1]);
        await sleep(100);
        await page.key("m", "KeyM", 77, 0, "m");
        const menuUp = await page.waitFor((t) => t.includes("Reply") && t.includes("Download original"), "file message menu", 5000);
        const savePt = menuUp ? await page.find("Download original", 26) : null;
        if (savePt) {
          const willBeginP = waitEvent("Browser.downloadWillBegin", () => true, 30000);
          const completedP = waitEvent(
            "Browser.downloadProgress",
            (d) => d.params.state === "completed" || d.params.state === "canceled",
            30000,
          );
          await page.click(savePt[0], savePt[1]);
          willBegin = await willBeginP;
          completed = await completedP;
        }
      }
      const savedPath = join(downloadsDir, fileName);
      const savedBytes = existsSync(savedPath) ? readFileSync(savedPath) : null;
      const bytesMatch = savedBytes !== null && savedBytes.equals(payload);
      const beforeRevoke = await page.eval(
        "({ created: window.__dl.created.slice(), revoked: window.__dl.revoked.slice(), timerMs: window.__dl.timers.map(t => t.ms) })",
      );
      await page.eval(`(() => {
        for (const t of window.__dl.timers) t.fn();
        return true;
      })()`);
      await sleep(100);
      const afterRevoke = await page.eval(`(() => {
        const revoked = window.__dl.revoked.slice();
        URL.createObjectURL = window.__dlOrig.create;
        URL.revokeObjectURL = window.__dlOrig.revoke;
        window.setTimeout = window.__dlOrig.setTimeout;
        return revoked;
      })()`);
      const revokedSameUrl =
        beforeRevoke.created.length === 1 &&
        beforeRevoke.created[0].startsWith("blob:") &&
        beforeRevoke.revoked.length === 0 &&
        beforeRevoke.timerMs.length === 1 &&
        afterRevoke.length === 1 &&
        afterRevoke[0] === beforeRevoke.created[0];
      ok("live session download (Save): Browser.setDownloadBehavior receives exact filename and binary bytes",
        willBegin?.suggestedFilename === fileName && completed?.state === "completed" && bytesMatch,
        `name=${willBegin?.suggestedFilename ?? "-"}, state=${completed?.state ?? "-"}, bytes=${savedBytes?.length ?? 0}/${payload.length}`);
      ok("live session download (Save): blob URL stays valid until download starts and is revoked on timer",
        revokedSameUrl,
        `delay=${beforeRevoke.timerMs.join(",")}ms, revoked=${afterRevoke.length}`);
    }

    // Scroll back in the live room: older messages load from the server via back-pagination.
    const recvPt = await page.find(recvText, 26);
    if (recvPt) {
      await page.click(recvPt[0], recvPt[1]);
    }
    let loadedOldest = false;
    for (let step = 0; step < 25 && !loadedOldest; step++) {
      await page.key("PageUp", "PageUp", 33);
      await sleep(250);
      loadedOldest = (await page.text()).includes("step12-hist-01");
    }
    ok("live session: scrolling back loads older messages from the server", loadedOldest);

    // Resize while a message is selected: rows/cols follow and the selected message stays visible.
    await page.key("End", "End", 35);
    await page.waitText(recvText, 10000);
    const selPt = await page.find(recvText, 26);
    if (selPt) {
      await page.click(selPt[0], selPt[1]);
      await sleep(100);
    }
    const gBefore = await page.geometry();
    await page.size(900, 520);
    const gSmall = await page.waitGeometry((x) => x.columns < gBefore.columns && x.rows < gBefore.rows && fits(x));
    await sleep(100);
    const keptSmall = (await page.text()).includes(recvText);
    await page.size(1280, 800);
    const gRestored = await page.waitGeometry((x) => x.columns === gBefore.columns && x.rows === gBefore.rows && fits(x));
    await sleep(100);
    const keptRestored = (await page.text()).includes(recvText);
    ok("live session: resize updates rows/cols and keeps the selected message visible",
      gSmall.columns < gBefore.columns && gSmall.rows < gBefore.rows && fits(gSmall) && keptSmall &&
      gRestored.columns === gBefore.columns && gRestored.rows === gBefore.rows && fits(gRestored) && keptRestored,
      `${sizeNote(gBefore)} -> ${sizeNote(gSmall)} -> ${sizeNote(gRestored)}, kept=${keptSmall}/${keptRestored}`);
    await page.screenshot("9b-step12-live.png");

    // Step 10 (Candidate 3 parts 3, 4, 5, 7):
    // 1. Draft flushed immediately on visibilitychange(hidden) (before the idle save) and survives reload.
    const openStep12Room = async () => {
      await page.key("k", "KeyK", 75, 2);
      await sleep(100);
      await page.type("Step 12 Check");
      const foundRoom = await page.waitFor(
        (t) => t.split("\n").slice(2).some((l) => l.slice(0, 26).includes("Step 12 Check")),
        "Step 12 Check after reload",
        30000,
      );
      if (foundRoom) await page.key("Enter", "Enter", 13);
      return foundRoom && await page.waitFor(
        (t) => t.split("\n")[0].includes("Step 12 Check"),
        "Step 12 Check opened after reload",
        30000,
      );
    };
    await page.key("3", "Digit3", 51, 1);
    await sleep(50);
    const visDraft = `s10vis-${Date.now()}`;
    await page.type(visDraft);
    await page.waitText(visDraft, 5000);
    await page.eval(`(() => {
      Object.defineProperty(document, "hidden", { configurable: true, get: () => true });
      document.dispatchEvent(new Event("visibilitychange"));
      return true;
    })()`);
    await sleep(200);
    await page.navigate(sessionUrl);
    await page.waitFor(synced, "synced after visibilitychange draft flush", 60000);
    await afterStart(page, "alice");
    const visRoomReopened = await openStep12Room();
    const visDraftRestored = visRoomReopened && await page.waitText(visDraft, 10000);
    ok("visibilitychange(hidden) flushes typed draft immediately (survives reload before the idle save)",
      visDraftRestored, `draft=${visDraft}`);

    // 2. Draft flushed immediately on pagehide (before the idle save) and survives reload.
    await page.key("3", "Digit3", 51, 1);
    await sleep(50);
    const phSuffix = "-ph";
    await page.type(phSuffix);
    const phDraft = `${visDraft}${phSuffix}`;
    await page.waitText(phDraft, 5000);
    await page.eval(`window.dispatchEvent(new PageTransitionEvent("pagehide", { persisted: false }))`);
    await sleep(200);
    await page.navigate(sessionUrl);
    await page.waitFor(synced, "synced after pagehide draft flush", 60000);
    await afterStart(page, "alice");
    const phRoomReopened = await openStep12Room();
    const phDraftRestored = phRoomReopened && await page.waitText(phDraft, 10000);
    ok("pagehide flushes typed draft immediately (survives reload before the idle save)",
      phDraftRestored, `draft=${phDraft}`);

    // 2b. A real reload a moment after typing, before the idle save and with no
    // pause after the page's own beforeunload and pagehide: the draft is still there.
    await page.key("3", "Digit3", 51, 1);
    await sleep(50);
    const reloadSuffix = "-rl";
    await page.type(reloadSuffix);
    const reloadDraft = `${phDraft}${reloadSuffix}`;
    await page.waitText(reloadDraft, 5000);
    await page.navigate(sessionUrl);
    await page.waitFor(synced, "synced after a reload right after typing", 60000);
    await afterStart(page, "alice");
    const reloadRoomReopened = await openStep12Room();
    const reloadDraftRestored = reloadRoomReopened && await page.waitText(reloadDraft, 10000);
    ok("a draft typed a moment before a reload survives it (stored at beforeunload)",
      reloadDraftRestored, `draft=${reloadDraft}`);
    // Clear the draft so it does not linger.
    await page.key("3", "Digit3", 51, 1);
    await sleep(50);
    await page.key("c", "KeyC", 67, 2);
    await page.waitGone(phDraft, 5000);
    await sleep(1600);

    // 3. Sync nudge on return from background (visibilitychange visible, online, pageshow non-persisted):
    //    leaves a healthy running sync (< 10 s since last response) alone, restarts a stale sync
    //    (>= 10 s without a response), and rate-limits bursts.
    //    One SyncService stop+start keeps `pos` on both sliding-sync connections and puts
    //    RoomListService (`conn_id: "room-list"`) through Terminated -> Recovering (timeout=0,
    //    Selective 0..=19) -> Running (timeout=0 Growing(100) batch(es), then steady timeout=30000),
    //    while EncryptionSyncService (`conn_id: "encryption"`, no lists) always uses timeout=30000.
    //    Steady-state server replies only trigger timeout=30000 follow-ups, so counting room-list
    //    recovery starts and in-flight AbortErrors distinguishes 0 / 1 / 2+ restarts regardless of
    //    how quickly the homeserver answers long-polls.
    const summarizeSyncPhase = (log, phase) => {
      const started = log.filter((e) => e.phase === phase);
      const abortedInPhase = log.filter((e) => e.abortedInPhase === phase).length;
      const selfAborted = started.filter((e) => e.aborted && e.abortedInPhase === phase).length;
      const timeout0 = started.filter((e) => e.timeout0).length;
      const longPoll = started.filter((e) => !e.timeout0).length;
      const roomList = started.filter((e) => e.connId === "room-list" || e.timeout0);
      let recoveryStarts = 0;
      let inRecovery = false;
      let recoverySteps = 0;
      let prevEnd = null;
      for (const e of roomList) {
        if (e.timeout0) {
          const curEnd = Array.isArray(e.ranges) && Array.isArray(e.ranges[0])
            ? Number(e.ranges[0][1])
            : null;
          // Within one recovery: step 1 is Selective [0,19], step 2 is Growing(100) batch 1,
          // and any step 3+ only occurs if N > 100 rooms (previous end >= 99, strictly growing).
          const isGrowingContinuation = inRecovery && (
            recoverySteps < 2
            || (prevEnd !== null && prevEnd >= 99 && curEnd !== null && curEnd > prevEnd)
          );
          if (!isGrowingContinuation) {
            recoveryStarts += 1;
            inRecovery = true;
            recoverySteps = 1;
          } else {
            recoverySteps += 1;
          }
          prevEnd = curEnd;
          if (e.aborted && e.abortedInPhase === phase) {
            inRecovery = false;
            recoverySteps = 0;
            prevEnd = null;
          }
        } else {
          inRecovery = false;
          recoverySteps = 0;
          prevEnd = null;
        }
      }
      const steadyRoomList = roomList.some((e) => !e.timeout0);
      const encLongPolls = started.filter((e) => e.connId === "encryption" && !e.timeout0).length;
      const allHavePos = started.every((e) => e.hasPos);
      // Which went without one, for the message: connection, timeout, answered or aborted.
      const noPos = started.filter((e) => !e.hasPos)
        .map((e) => `${e.connId ?? "?"}:${e.timeout}:${e.ok ? "ok" : e.aborted ? "ab" : "-"}`).join(",");
      return {
        total: started.length,
        timeout0,
        longPoll,
        recoveryStarts,
        abortedInPhase,
        selfAborted,
        steadyRoomList,
        encLongPolls,
        allHavePos,
        noPos,
      };
    };
    const readSyncPhase = async (phase) => {
      const log = await page.eval(`(async () => {
        const s = window.__syncNudge;
        if (s && s.pendingParses.length) await Promise.all(s.pendingParses.splice(0));
        return s ? s.log : [];
      })()`);
      return summarizeSyncPhase(log, phase);
    };
    await page.eval(`(() => {
      const state = window.__syncNudge = {
        phase: "init",
        respAt: Date.now(),
        log: [],
        pendingParses: [],
      };
      const origFetch = window.fetch.bind(window);
      window.__origSyncFetch = origFetch;
      window.fetch = function (input, init) {
        const url = typeof input === "string" ? input : (input && input.url) || "";
        if (url.includes("/_matrix/client/") && url.includes("/sync")) {
          const params = new URL(url, location.href).searchParams;
          const timeout = params.get("timeout");
          const entry = {
            phase: state.phase,
            at: Date.now(),
            timeout,
            timeout0: timeout === "0",
            hasPos: params.has("pos"),
            connId: timeout === "0" ? "room-list" : null,
            ranges: null,
            aborted: false,
            abortedInPhase: null,
            ok: false,
          };
          state.log.push(entry);
          const recordBody = (body) => {
            if (!body || typeof body !== "object") return;
            if (typeof body.conn_id === "string") entry.connId = body.conn_id;
            const r = body.lists && body.lists.all_rooms && body.lists.all_rooms.ranges;
            if (Array.isArray(r)) entry.ranges = r;
          };
          try {
            if (typeof Request !== "undefined" && input instanceof Request) {
              const p = input.clone().json().then(recordBody, () => {});
              state.pendingParses.push(p);
            } else if (init && typeof init.body === "string") {
              recordBody(JSON.parse(init.body));
            } else if (init && ArrayBuffer.isView(init.body)) {
              recordBody(JSON.parse(new TextDecoder().decode(init.body)));
            }
          } catch {}
          const sig = (input && input.signal) || (init && init.signal) || null;
          return origFetch(input, init).then((res) => {
            if (res && res.ok) {
              entry.ok = true;
              state.respAt = Date.now();
            }
            return res;
          }, (err) => {
            if (err && err.name === "AbortError" && !(sig && sig.reason === "reqwest::errors::TimedOut")) {
              entry.aborted = true;
              entry.abortedInPhase = state.phase;
            }
            throw err;
          });
        }
        return origFetch(input, init);
      };
      return true;
    })()`);
    // Quiet since the last answer the page saw. A request that starts also follows an
    // answer on its connection: one to a request made before this watch began, which
    // the app counts but the watch did not see.
    const syncQuietFor = `(() => { const s = window.__syncNudge;
      return Date.now() - Math.max(s.respAt, ...s.log.map((e) => e.at)); })()`;
    let fresh, burst, cooldown, second;
    let encPos = false;
    let encPosWait = 0;
    let encPosSinceLoad = 0;
    try {
      await sleep(2200);
      await page.eval(`window.__syncNudge.phase = "fresh"; true`);
      await page.eval(`(() => {
        Object.defineProperty(document, "hidden", { configurable: true, get: () => false });
        document.dispatchEvent(new Event("visibilitychange"));
        window.dispatchEvent(new Event("online"));
        window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: false }));
        return true;
      })()`);
      await sleep(400);
      fresh = await readSyncPhase("fresh");

      await page.eval(`window.__syncNudge.phase = "wait1"; true`);
      // A restart keeps the `pos` a connection has. After a load the encryption connection's
      // first request has none, and the server may hold it for its whole long poll (30 s)
      // when there is nothing to say: until that answer, every restart sends it without one
      // again, and there is nothing to keep. So the check goes on once that connection's
      // requests carry a `pos`, counting the quiet time from the answer that gave it.
      const encPosFrom = Date.now();
      while (Date.now() - encPosFrom < 45000) {
        const seen = await page.eval(`(async () => {
          const s = window.__syncNudge;
          if (s.pendingParses.length) await Promise.all(s.pendingParses.splice(0));
          const first = s.log.find((e) => e.connId === "encryption" && e.hasPos);
          if (!first) return null;
          s.respAt = Math.max(s.respAt, first.at);
          return Math.round(performance.now() - (Date.now() - first.at));
        })()`);
        if (seen !== null) {
          encPos = true;
          encPosSinceLoad = seen;
          break;
        }
        await sleep(250);
      }
      encPosWait = Date.now() - encPosFrom;
      for (let i = 0; i < 50; i += 1) {
        if ((await page.eval(syncQuietFor)) >= 11000) break;
        await sleep(500);
      }

      await page.eval(`window.__syncNudge.phase = "burst"; true`);
      const burstAt = Date.now();
      await page.eval(`(() => {
        Object.defineProperty(document, "hidden", { configurable: true, get: () => false });
        document.dispatchEvent(new Event("visibilitychange"));
        window.dispatchEvent(new Event("online"));
        return true;
      })()`);
      // Fire pageshow 80 ms later inside the same burst so a broken rate limit cannot hide a
      // second restart behind same-tick IndexedDB cancellation before window.fetch runs.
      await sleep(80);
      await page.eval(`window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: false })); true`);
      while (Date.now() - burstAt < 1100) {
        const snap = await readSyncPhase("burst");
        if (snap.steadyRoomList && snap.encLongPolls >= 1 && Date.now() - burstAt >= 400) break;
        await sleep(50);
      }
      await sleep(300);
      burst = await readSyncPhase("burst");

      await page.eval(`window.__syncNudge.phase = "cooldown"; true`);
      await page.eval(`window.dispatchEvent(new Event("online")); true`);
      await sleep(300);
      cooldown = await readSyncPhase("cooldown");

      await page.eval(`window.__syncNudge.phase = "wait2"; true`);
      for (let i = 0; i < 50; i += 1) {
        if ((await page.eval(syncQuietFor)) >= 11000) break;
        await sleep(500);
      }

      await page.eval(`window.__syncNudge.phase = "second"; true`);
      const secondAt = Date.now();
      await page.eval(`window.dispatchEvent(new Event("online")); true`);
      while (Date.now() - secondAt < 3000) {
        const snap = await readSyncPhase("second");
        if (snap.steadyRoomList && snap.encLongPolls >= 1 && Date.now() - secondAt >= 400) break;
        await sleep(50);
      }
      second = await readSyncPhase("second");
    } finally {
      await page.eval(`if (window.__origSyncFetch) { window.fetch = window.__origSyncFetch; } true`).catch(() => {});
    }
    const fmtPhase = (s) => `rec=${s.recoveryStarts}/t0=${s.timeout0}/ab=${s.abortedInPhase}/selfAb=${s.selfAborted}/tot=${s.total}`;
    ok("sync nudge on visibilitychange/online/pageshow restarts stale sync without disturbing fresh sync",
      fresh.recoveryStarts === 0 && fresh.timeout0 === 0 && fresh.abortedInPhase === 0 &&
      burst.recoveryStarts === 1 && burst.selfAborted === 0 && burst.abortedInPhase <= 2 &&
      encPos && burst.steadyRoomList && burst.encLongPolls >= 1 && burst.allHavePos &&
      cooldown.recoveryStarts === 0 && cooldown.timeout0 === 0 && cooldown.abortedInPhase === 0 &&
      second.recoveryStarts === 1 && second.selfAborted === 0 &&
      second.abortedInPhase >= 1 && second.abortedInPhase <= 2 &&
      second.steadyRoomList && second.encLongPolls >= 1 && second.allHavePos,
      `encPos=${encPos} (waited ${encPosWait} ms, ${encPosSinceLoad} ms after the load), fresh(${fmtPhase(fresh)}), burst(${fmtPhase(burst)}, steady=${burst.steadyRoomList}, enc=${burst.encLongPolls}, pos=${burst.allHavePos} [${burst.noPos}]), cooldown(${fmtPhase(cooldown)}), second(${fmtPhase(second)}, steady=${second.steadyRoomList}, enc=${second.encLongPolls}, pos=${second.allHavePos} [${second.noPos}])`);

    // Leave & forget Step 12 Check before logging out so the token is still valid, then
    // trigger an unread message in Test Lounge (so BadgeSync goes > 0) and cleanly log
    // out the Step 12 live session (verifying setAppBadge > 0 and clearAppBadge on logout).
    await page.eval(`(() => {
      window.__s12Logout = 1;
      window.__s12Badges = [];
      sessionStorage.removeItem("__s12_badge_cleared");
      navigator.setAppBadge = (n) => {
        window.__s12Badges.push(n);
        return Promise.resolve();
      };
      navigator.clearAppBadge = () => {
        sessionStorage.setItem("__s12_badge_cleared", "1");
        return Promise.resolve();
      };
      return true;
    })()`);
    let badgeRoomId = null;
    let badgeDiag = { roomMade: false, joinOk: null, sendOk: null, title: "" };
    if (bobToken && step12AliceToken) {
      const createdBadge = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
        name: "Step 10 Badge Check",
        preset: "public_chat",
      });
      badgeRoomId = createdBadge.data?.room_id ?? null;
      badgeDiag.roomMade = badgeRoomId !== null;
      if (badgeRoomId) {
        const encBadge = encodeURIComponent(badgeRoomId);
        const j = await cs("POST", `/_matrix/client/v3/join/${encBadge}`, step12AliceToken, {}).catch(() => ({ ok: false }));
        badgeDiag.joinOk = j.ok;
        const s = await cs("PUT", `/_matrix/client/v3/rooms/${encBadge}/send/m.room.message/s12badge-${Date.now()}`, bobToken, {
          msgtype: "m.text",
          body: "badge-unread-ping",
        });
        badgeDiag.sendOk = s.ok;
      }
    }
    let gotUnreadBadge = false;
    for (let i = 0; i < 200; i++) {
      const badges = await page.eval("window.__s12Badges.slice()");
      if (badges.some((n) => n > 0)) {
        gotUnreadBadge = true;
        break;
      }
      await sleep(100);
    }
    badgeDiag.title = await page.title();
    if (badgeRoomId && step12AliceToken) {
      const encBadge = encodeURIComponent(badgeRoomId);
      await cs("POST", `/_matrix/client/v3/rooms/${encBadge}/leave`, step12AliceToken, {}).catch(() => {});
      await cs("POST", `/_matrix/client/v3/rooms/${encBadge}/forget`, step12AliceToken, {}).catch(() => {});
    }
    if (badgeRoomId && bobToken) {
      const encBadge = encodeURIComponent(badgeRoomId);
      await cs("POST", `/_matrix/client/v3/rooms/${encBadge}/leave`, bobToken, {}).catch(() => {});
      await cs("POST", `/_matrix/client/v3/rooms/${encBadge}/forget`, bobToken, {}).catch(() => {});
    }
    if (step12Room && step12AliceToken) {
      const encRoom = encodeURIComponent(step12Room);
      await cs("POST", `/_matrix/client/v3/rooms/${encRoom}/leave`, step12AliceToken, {}).catch(() => {});
      await cs("POST", `/_matrix/client/v3/rooms/${encRoom}/forget`, step12AliceToken, {}).catch(() => {});
      step12AliceToken = "";
    }
    await page.key("p", "KeyP", 80, 2);
    await page.waitText("Command palette");
    await page.type("log out");
    await sleep(300);
    await page.key("Enter", "Enter", 13);
    await sleep(300);
    await page.key("Enter", "Enter", 13);
    await sleep(300);
    await page.key("Enter", "Enter", 13);
    for (let i = 0; i < 300; i++) {
      await sleep(100);
      if ((await page.eval("document.readyState === 'complete' && window.__s12Logout === undefined").catch(() => false)) === true) {
        break;
      }
    }
    await page.waitText("Log in to Matrix", 60000);
    const logoutClearedBadge = await page.eval(`(() => {
      const v = sessionStorage.getItem("__s12_badge_cleared");
      sessionStorage.removeItem("__s12_badge_cleared");
      return { cleared: v === "1", note: sessionStorage.getItem("mr.note"), hs: localStorage.getItem("mr.homeserver") };
    })()`);
    ok("live session calls setAppBadge on unread and clearAppBadge before reload on logout (mr.note null, mr.homeserver kept)",
      gotUnreadBadge && logoutClearedBadge.cleared === true && logoutClearedBadge.note === null &&
      typeof logoutClearedBadge.hs === "string" && logoutClearedBadge.hs.length > 0,
      JSON.stringify({ gotUnreadBadge, ...logoutClearedBadge, ...badgeDiag }));

    // Task 144 item 8(a): Recovery key field on a phone — tapping the key bar's Paste key
    // with clipboard permission granted pastes the recovery key into #field-secret.
    const bobUserId = bobLogin.data?.user_id ?? "";
    let setFakeRecKey = false;
    if (bobToken && bobUserId) {
      const encBob = encodeURIComponent(bobUserId);
      const prevRec = await cs("GET", `/_matrix/client/v3/user/${encBob}/account_data/m.secret_storage.default_key`, bobToken);
      if (!prevRec.data?.key) {
        const putRes = await cs("PUT", `/_matrix/client/v3/user/${encBob}/account_data/m.secret_storage.default_key`, bobToken, {
          key: "smoke-task144-rec-key",
        });
        setFakeRecKey = putRes.ok;
      }
    }
    const recPhone = await Page.open("phone-recovery-paste", null, 390, 844);
    try {
      await recPhone.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
      await recPhone.size(390, 844, true);
      await send("Browser.grantPermissions", {
        permissions: ["clipboardReadWrite", "clipboardSanitizedWrite"],
        origin: new URL(sessionUrl).origin,
        browserContextId: recPhone.browserContextId,
      });
      await recPhone.navigate(sessionUrl);
      await recPhone.waitText("Log in to Matrix", 20000);
      await recPhone.clearField();
      await recPhone.type(homeserver);
      await recPhone.key("Tab", "Tab", 9);
      await recPhone.type("bob");
      await recPhone.key("Tab", "Tab", 9);
      await recPhone.type("bobpass");
      await recPhone.key("Enter", "Enter", 13);
      const bobReady = await recPhone.waitFor(
        (t) => t.includes("Unlock encrypted history") || isSyncedScreen(t, false),
        "bob synced or recovery prompt on phone",
        60000,
      );
      if (bobReady) {
        let openedRecovery = await recPhone.waitFor(
          (t) => t.includes("Unlock encrypted history") && t.includes("Recovery key"),
          "recovery key modal",
          15000,
        );
        if (!openedRecovery) {
          await recPhone.pressBar("palette", 40);
          await recPhone.waitText("Command palette", 10000);
          await recPhone.type("Key backup");
          await recPhone.key("Enter", "Enter", 13);
          await recPhone.waitText("Key backup and recovery", 10000);
          const enterKeyPt = await recPhone.find("Enter recovery key");
          if (enterKeyPt) await recPhone.tap(enterKeyPt[0], enterKeyPt[1], 41);
          openedRecovery = await recPhone.waitFor(
            (t) => t.includes("Unlock encrypted history") && t.includes("Recovery key"),
            "recovery key modal via Key backup",
            5000,
          );
        }
        const recKb = await recPhone.keybarState();
        const recField = openedRecovery ? await recPhone.fieldState() : null;
        if (openedRecovery) {
          await recPhone.screenshot("6g-phone-recovery-keybar.png");
        }
        const sampleKey = "EsTx 1234 ABCD EFGH";
        secret(sampleKey);
        let pastedVal = "";
        let gridHasKey = false;
        if (openedRecovery && recKb.keys?.paste) {
          await recPhone.eval(`navigator.clipboard.writeText(${JSON.stringify(sampleKey)})`);
          await recPhone.pressBar("paste", 42);
          await sleep(200);
          pastedVal = await recPhone.eval("document.getElementById('field-secret')?.value ?? ''");
          gridHasKey = (await recPhone.text()).includes("1234 ABCD EFGH");
        }
        ok("phone Recovery key (Task 144 item 8): Paste key reads clipboard and fills Recovery key field (autocomplete=off, PM-ignore attrs)",
          openedRecovery && (recKb.paste?.label === "Pst" || recKb.paste?.label === "Paste") && recKb.pasteGap >= 1 &&
          recKb.arrowWidths.every((w) => w === 3) && recKb.arrowGaps.every((g) => g >= 1) &&
          recField?.mountedCount === 1 && recField?.sec?.type === "text" &&
          recField?.sec?.autocomplete === "off" && recField?.sec?.data1pIgnore === true &&
          recField?.sec?.dataLpIgnore === "true" && recField?.sec?.dataBwIgnore === "true" &&
          pastedVal === sampleKey && gridHasKey,
          `opened=${openedRecovery}, pasteKey=${recKb.paste?.label}, gap=${recKb.pasteGap}, sec=${JSON.stringify(recField?.sec)}, secretMatched=${pastedVal === sampleKey}, gridHasKey=${gridHasKey}`);
        // Task 181: "Paste text" button at the bottom of the Recovery key popup runs
        // navigator.clipboard.readText() inside the tap's user activation, fills the field,
        // and keeps #field-secret focused (A3).
        const sampleKey2 = "EsTx 5678 WXYZ";
        secret(sampleKey2);
        let pasteBtnFound = false;
        let pasteBtnActive = false;
        let pasteBtnVal = "";
        let pasteBtnGrid = false;
        let pasteBtnFocusBefore = "";
        let pasteBtnFocusAfter = "";
        if (openedRecovery) {
          await recPhone.key("u", "KeyU", 85, 2); // Ctrl-U clears the field before testing the button
          await sleep(150);
          pasteBtnFocusBefore = await recPhone.eval("document.activeElement?.id ?? ''");
          if (pasteBtnFocusBefore !== "field-secret") {
            const recFieldPt = await recPhone.find("Recovery key");
            if (recFieldPt) {
              await recPhone.tap(recFieldPt[0] + 40, recFieldPt[1], 44);
              await sleep(100);
              pasteBtnFocusBefore = await recPhone.eval("document.activeElement?.id ?? ''");
            }
          }
          await recPhone.eval(`(() => {
            window.__mrRecPasteActive = false;
            const orig = navigator.clipboard.readText.bind(navigator.clipboard);
            navigator.clipboard.readText = () => {
              window.__mrRecPasteActive = !!(navigator.userActivation && navigator.userActivation.isActive);
              return Promise.resolve(${JSON.stringify(sampleKey2)});
            };
            window.__mrRecRestoreClip = () => { navigator.clipboard.readText = orig; };
            return true;
          })()`);
          const pasteBtn = await recPhone.find("Paste text");
          pasteBtnFound = !!pasteBtn;
          if (pasteBtn) {
            await recPhone.tap(pasteBtn[0], pasteBtn[1], 45);
            await sleep(250);
            pasteBtnActive = await recPhone.eval("window.__mrRecPasteActive === true");
            pasteBtnVal = await recPhone.eval("document.getElementById('field-secret')?.value ?? ''");
            pasteBtnGrid = (await recPhone.text()).includes("5678 WXYZ");
            pasteBtnFocusAfter = await recPhone.eval("document.activeElement?.id ?? ''");
          }
          await recPhone.eval("window.__mrRecRestoreClip && window.__mrRecRestoreClip(); true");
        }
        ok("phone Recovery key (Task 181): Paste text button at bottom of popup reads clipboard in gesture, fills field, and keeps #field-secret focused",
          openedRecovery && pasteBtnFound && pasteBtnActive && pasteBtnVal === sampleKey2 && pasteBtnGrid &&
          pasteBtnFocusBefore === "field-secret" && pasteBtnFocusAfter === "field-secret",
          `found=${pasteBtnFound}, active=${pasteBtnActive}, matched=${pasteBtnVal === sampleKey2}, grid=${pasteBtnGrid}, focus=${pasteBtnFocusBefore}->${pasteBtnFocusAfter}`);
        // Step 10 bfcache audit: pagehide immediately wipes #field-secret in the DOM.
        let secretWipedOnHide = false;
        if (openedRecovery && pasteBtnVal === sampleKey2) {
          secretWipedOnHide = (await recPhone.eval(`(() => {
            window.dispatchEvent(new PageTransitionEvent("pagehide", { persisted: true }));
            return document.getElementById("field-secret")?.value ?? "nonempty";
          })()`)) === "";
        }
        ok("bfcache audit: pagehide immediately wipes #field-secret in the DOM",
          openedRecovery && secretWipedOnHide,
          `wiped=${secretWipedOnHide}`);
        await recPhone.pressBar("esc", 43);
        await sleep(150);
        await recPhone.eval("window.__recLogout = 1");
        await recPhone.pressBar("palette", 44);
        await recPhone.waitText("Command palette", 10000);
        await recPhone.type("log out");
        await sleep(250);
        await recPhone.key("Enter", "Enter", 13);
        await sleep(250);
        await recPhone.key("Enter", "Enter", 13);
        await sleep(250);
        await recPhone.key("Enter", "Enter", 13);
        for (let i = 0; i < 150; i++) {
          await sleep(100);
          if ((await recPhone.eval("document.readyState === 'complete' && window.__recLogout === undefined").catch(() => false)) === true) {
            break;
          }
        }
        await recPhone.waitText("Log in to Matrix", 30000);
      } else {
        ok("phone Recovery key (Task 144 item 8): Paste key reads clipboard and fills Recovery key field",
          false, "bob failed to sync");
      }
    } finally {
      await recPhone.close();
      if (setFakeRecKey && bobToken && bobUserId) {
        const encBob = encodeURIComponent(bobUserId);
        await cs("PUT", `/_matrix/client/v3/user/${encBob}/account_data/m.secret_storage.default_key`, bobToken, {}).catch(() => {});
      }
    }
  } finally {
    if (step12Room) {
      const encRoom = encodeURIComponent(step12Room);
      if (step12AliceToken) {
        await cs("POST", `/_matrix/client/v3/rooms/${encRoom}/leave`, step12AliceToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encRoom}/forget`, step12AliceToken, {}).catch(() => {});
      }
      if (bobToken) {
        await cs("POST", `/_matrix/client/v3/rooms/${encRoom}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encRoom}/forget`, bobToken, {}).catch(() => {});
      }
    }
    if (bobToken) {
      await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
    }
  }
} else if (part("session")) {
  info("the session (part 5) needs a session page URL: skipped");
}

// --- 5c. OAuth by redirect against a real account service -------------------------
// With SMOKE_OAUTH_HOMESERVER: check/oauth-servers.sh's Synapse, which delegates its logins
// to MAS (as matrix.org does), each on an https origin of its own with a self-signed
// certificate (smoke.sh starts Chromium with --ignore-certificate-errors then). The whole
// login as a person does it: the button, MAS's login and consent pages, the way back, the
// session; a reload; the logout revokes the tokens at MAS; a refused consent.

const oauthHomeserver = process.env.SMOKE_OAUTH_HOMESERVER || "";
// Requests a part makes fail on purpose (a dead token's 401): path and status.
const expectedFailures = [];
if (oauthHomeserver && part("oauth")) {
  // MAS's pages ask for a favicon it does not have.
  expectedFailures.push({ path: "/favicon.ico", status: 404 });
  const page = await Page.open("oauth", pageUrl);
  const pageOrigin = new URL(pageUrl).origin;
  ok("oauth: the login screen", await page.waitText("Log in to Matrix", 60000));
  const metadata = await page.eval(`fetch(${JSON.stringify(oauthHomeserver)} +
    '/_matrix/client/v1/auth_metadata').then((r) => r.json())`);
  const issuer = new URL(metadata.issuer).origin;
  info(`account service: ${issuer}`);
  // Where the tab is, also while it navigates (an evaluation then may fail).
  const at = async (origin, timeout = 30000) => {
    for (let i = 0; i < timeout / 100; i++) {
      const here = await page.eval("location.origin + '|' + document.readyState").catch(() => "");
      if (here === `${origin}|complete`) return true;
      await sleep(100);
    }
    return false;
  };
  // MAS's pages: their forms' buttons (texts only).
  const buttons = () => page.eval(`[...document.querySelectorAll('button, input[type=submit]')]
    .map((b) => (b.textContent || b.value || '').trim()).filter(Boolean)`);
  const press = (pattern) => page.eval(`(() => {
    const b = [...document.querySelectorAll('button, input[type=submit], a')]
      .find((b) => ${pattern}.test((b.textContent || b.value || '').trim()));
    if (!b) return false; b.click(); return true; })()`);
  const startBrowserLogin = async () => {
    await page.clearField();
    await page.type(oauthHomeserver);
    const button = await page.find("Log in with browser");
    if (!button) return false;
    await page.click(button[0], button[1]);
    return true;
  };

  ok("oauth: the login screen offers Log in with browser", await startBrowserLogin());
  ok("oauth: the page goes to the account service", await at(issuer));
  let form = false;
  for (let i = 0; i < 100 && !form; i++) {
    form = await page.eval("!!document.querySelector('input[name=username]')").catch(() => false);
    if (!form) await sleep(100);
  }
  ok("oauth: MAS asks for the account", form);
  secret("oauthpass");
  await page.eval(`(() => {
    const set = (name, value) => { const el = document.querySelector('input[name=' + name + ']');
      el.value = value; el.dispatchEvent(new Event('input', { bubbles: true })); };
    set('username', 'oauthuser'); set('password', 'oauthpass');
    document.querySelector('input[name=username]').form.requestSubmit(); return true; })()`);
  // The consent page (MAS asks before a new client gets the account).
  let consent = [];
  for (let i = 0; i < 100; i++) {
    await sleep(100);
    if (!(await at(issuer, 1000))) continue;
    const pathname = await page.eval("location.pathname").catch(() => "");
    if (pathname.startsWith("/login")) continue;
    consent = await buttons().catch(() => []);
    if (consent.length) break;
  }
  info(`consent page buttons: ${JSON.stringify(consent)}`);
  await page.screenshot("13-oauth-consent.png");
  ok("oauth: MAS asks for consent and it is given", await press("/^(continue|allow|consent)/i"));
  ok("oauth: back at the page", await at(pageOrigin));
  const synced = (t) => isSyncedScreen(t, false);
  ok("oauth: the session syncs", await page.waitFor(synced, "the OAuth session's sync", 60000));
  await page.screenshot("13-oauth-synced.png");
  const read = `(() => { let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
    return r; })()`;
  const record = await page.eval(read);
  if (record) {
    secret(record.store, record.tokens?.access, record.tokens?.refresh);
    secrets.push(record.user, record.device);
  }
  ok("oauth: the record says an OAuth login, the issuer, a client id, both tokens",
    record?.login?.kind === "oauth" && record?.login?.issuer?.startsWith(issuer) &&
    !!record?.login?.client_id && !!record?.tokens?.access && !!record?.tokens?.refresh);
  const search = await page.eval("location.search");
  ok("oauth: the answer (code, state) is out of the address", search === "");
  const pendingLeft = await page.eval("sessionStorage.getItem('mr.oauth.pending') === null");
  ok("oauth: the login under way is taken", pendingLeft);
  // Its copy goes; a mark without the login's secrets stays for half an hour.
  const underWay = `(() => { const text = localStorage.getItem('mr.oauth.under_way');
    return text === null || Object.values(JSON.parse(text)).every((entry) => entry.pending == null); })()`;
  ok("oauth: and its copy", (await page.eval(underWay)) === true);

  await page.navigate(pageUrl);
  let sawLogin = false;
  const restored = await page.waitFor((t) => {
    sawLogin ||= t.includes("Log in to Matrix");
    return synced(t);
  }, "the restored OAuth session", 60000);
  ok("oauth: a reload restores the session", restored && !sawLogin);

  // Logout: the palette's Log out, confirmed (as part 5). Then both tokens are dead at the
  // servers: Synapse refuses the access token, MAS the refresh token.
  const tokens = (await page.eval(read))?.tokens ?? record?.tokens ?? {};
  secret(tokens.access, tokens.refresh);
  await page.eval("window.__beforeLogout = 1");
  await page.key("p", "KeyP", 80, 2);
  await page.waitText("Command palette");
  await page.type("log out");
  for (const _ of [1, 2, 3]) {
    await sleep(300);
    await page.key("Enter", "Enter", 13);
  }
  let reloaded = false;
  for (let i = 0; i < 300 && !reloaded; i++) {
    await sleep(100);
    reloaded = (await page.eval("document.readyState === 'complete' && window.__beforeLogout === undefined").catch(() => false)) === true;
  }
  ok("oauth: logout reloads to the login screen", reloaded && (await page.waitText("Log in to Matrix", 60000)));
  expectedFailures.push({ path: "/_matrix/client/v3/account/whoami", status: 401 },
    { path: "/oauth2/token", status: 400 }, { path: "/oauth2/token", status: 401 });
  const whoami = await page.eval(`fetch(${JSON.stringify(oauthHomeserver)} + '/_matrix/client/v3/account/whoami',
    { headers: { Authorization: 'Bearer ' + ${JSON.stringify(tokens.access ?? "")} } }).then((r) => r.status)`);
  ok("oauth: after the logout Synapse refuses the old access token", whoami === 401, `HTTP ${whoami}`);
  const refreshed = await page.eval(`fetch(${JSON.stringify(metadata.token_endpoint)}, { method: 'POST',
    headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
    body: new URLSearchParams({ grant_type: 'refresh_token', refresh_token: ${JSON.stringify(tokens.refresh ?? "")},
      client_id: ${JSON.stringify(record?.login?.client_id ?? "")} }) }).then((r) => r.status)`);
  ok("oauth: and MAS refuses the old refresh token", refreshed === 400 || refreshed === 401, `HTTP ${refreshed}`);
  const kept = await page.eval(KEPT);
  ok("oauth: the record and the passphrase are gone", !kept.record && !kept.passphrase);

  // A refused consent: MAS still knows the browser (its own cookie), so it may go straight to
  // the consent page; Cancel there comes back as error=access_denied. This second login
  // also covers Chrome's back/forward cache, which then hands the page a stale
  // sessionStorage holding the first login under way (oauth::UNDER_WAY): the answer must
  // still find its own.
  ok("oauth: Log in with browser again", await startBrowserLogin());
  ok("oauth: at the account service again", await at(issuer));
  let again = [];
  for (let i = 0; i < 100; i++) {
    await sleep(100);
    if (!(await at(issuer, 1000))) continue;
    const onLogin = await page.eval("!!document.querySelector('input[name=username]')").catch(() => false);
    if (onLogin) {
      await page.eval(`(() => {
        const set = (name, value) => { const el = document.querySelector('input[name=' + name + ']');
          el.value = value; el.dispatchEvent(new Event('input', { bubbles: true })); };
        set('username', 'oauthuser'); set('password', 'oauthpass');
        document.querySelector('input[name=username]').form.requestSubmit(); return true; })()`);
      continue;
    }
    again = await buttons().catch(() => []);
    if (again.some((b) => /^continue/i.test(b))) break;
  }
  info(`second consent page buttons: ${JSON.stringify(again)}`);
  // Cancel is a link under the buttons.
  ok("oauth: Cancel on the consent page", await press("/^cancel$/i"));
  ok("oauth: back at the page after Cancel", await at(pageOrigin));
  ok("oauth: the refusal is named", await page.waitText("not completed (access_denied)", 30000));
  ok("oauth: the refused login's copy is taken", (await page.eval(underWay)) === true);
  await page.screenshot("13-oauth-refused.png");
} else if (oauthHomeserver === "" && only === "oauth") {
  info("the OAuth part needs SMOKE_OAUTH_HOMESERVER (check/oauth-servers.sh): skipped");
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
  let dirRoomId = null;
  let l4Alias = null;
  const createdRooms = [];
  const avPage = await Page.open("avatars", sessionUrl, 1280, 800, "dark");
  await avPage.cmd("Emulation.setDeviceMetricsOverride", {
    width: 1280,
    height: 800,
    deviceScaleFactor: 2,
    mobile: false,
  });
  // Spy on PNG blob: URL creation/revocation and persist across logout reload so the
  // logout check proves every created avatar blob: URL was explicitly revoked.
  await avPage.eval(`(() => {
    const key = 'mr.smoke.avBlobs';
    const state = { created: [], revoked: [] };
    const save = () => {
      try { sessionStorage.setItem(key, JSON.stringify(state)); } catch (e) {}
    };
    save();
    const origCreate = URL.createObjectURL.bind(URL);
    const origRevoke = URL.revokeObjectURL.bind(URL);
    URL.createObjectURL = (obj) => {
      const u = origCreate(obj);
      if (obj && obj.type === 'image/png') {
        state.created.push(u);
        save();
      }
      return u;
    };
    URL.revokeObjectURL = (u) => {
      if (state.created.includes(u) && !state.revoked.includes(u)) {
        state.revoked.push(u);
        save();
      }
      return origRevoke(u);
    };
    window.__avBlobState = state;
    return true;
  })()`);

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
    const bobDisplayRes = await cs("GET", `/_matrix/client/v3/profile/${encodeURIComponent(bobId)}/displayname`, bobToken);
    const bobDisplayName = (bobDisplayRes.ok && typeof bobDisplayRes.json?.displayname === "string" && bobDisplayRes.json.displayname.trim())
      ? bobDisplayRes.json.displayname.trim()
      : "bob";
    const prevDirectRes = await cs("GET", `/_matrix/client/v3/user/${encodeURIComponent(bobId)}/account_data/m.direct`, bobToken);
    prevDirect = prevDirectRes.ok && prevDirectRes.json && !prevDirectRes.json.errcode ? prevDirectRes.json : {};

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

    // Create 20 filler rooms with roomMxc so bob's sidebar overflows vertically even on a
    // clean homeserver at 1280x800 (making scroll + clipped top/bottom halves deterministic).
    for (let i = 1; i <= 20; i++) {
      const r = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
        name: `Scroll Filler ${String(i).padStart(2, "0")}`,
        preset: "private_chat",
        initial_state: [{ type: "m.room.avatar", state_key: "", content: { url: roomMxc } }],
      });
      if (r.json?.room_id) createdRooms.push(r.json.room_id);
    }

    // Create a direct chat with alice so alice appears in bob's People list with her user
    // avatar, and send an unread message from alice so the DM appears in the rooms bar.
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
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(dmRoomId)}/send/m.room.message/av-dm-1`, aliceToken, {
        msgtype: "m.text",
        body: "unread ping for rooms bar",
      });
    }

    // Create a public room with alice so Continuwuity's user directory indexes alice (and
    // her avatar_url) for the People search + User info popup checks. Unlisted & deleted in finally.
    const dirRoom = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Directory Room",
      preset: "public_chat",
      visibility: "public",
      invite: [aliceId],
      initial_state: [{ type: "m.room.avatar", state_key: "", content: { url: roomMxc } }],
    });
    if (dirRoom.json?.room_id) {
      dirRoomId = dirRoom.json.room_id;
      createdRooms.push(dirRoomId);
      await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(dirRoomId)}/join`, aliceToken, {});
    }

    // Create a room with a unique random alias (`#g<6 base36>:localhost`) and matching name
    // (so room completion keeps secondary empty -> 24-col popup width) for the L4 phone
    // partial-overlap check; retry once on `M_ROOM_IN_USE`.
    const randomBase36 = () => Math.random().toString(36).slice(2, 8).padEnd(6, "0");
    let l4Local = `g${randomBase36()}`;
    let l4Room = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: `#${l4Local}:localhost`,
      preset: "private_chat",
      room_alias_name: l4Local,
    });
    if (l4Room.json?.errcode === "M_ROOM_IN_USE") {
      l4Local = `g${randomBase36()}`;
      l4Room = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
        name: `#${l4Local}:localhost`,
        preset: "private_chat",
        room_alias_name: l4Local,
      });
    }
    if (l4Room.json?.room_id) {
      createdRooms.push(l4Room.json.room_id);
      l4Alias = `#${l4Local}:localhost`;
    }

    // Create "Avatar Room" (as bob alone) with room avatar + one image message (for viewer
    // and Room picture popup checks; solo room so room.avatar_url() is unmistakably roomMxc).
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

    // What bob's account puts over everything by itself (OFFERS) goes away first,
    // or it covers the chat whose pictures are checked and takes the keys.
    const syncedAv = await avPage.waitFor(
      (t) => isSyncedScreen(t, false),
      "synced session for avatars",
      60000,
    ) && (await afterLogin(avPage, "bob"));
    const avSess = await avPage.eval(`(() => {
      let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
      return { r, p: localStorage.getItem('mr.passphrase') };
    })()`);
    if (avSess?.r) {
      secret(avSess.r.store, avSess.r.tokens?.access, avSess.r.tokens?.refresh);
      secrets.push(avSess.r.user, avSess.r.device);
    }
    if (avSess?.p) secret(avSess.p);

    // Scroll the sidebar to People + Avatar Room (at top on a clean homeserver; scrolling
    // past pending Invites if any exist on a shared homeserver).
    const readSidebarPoint = () => avPage.eval(`(() => {
      const r = document.getElementById('term').getBoundingClientRect();
      return [r.left + Math.min(80, r.width * 0.25), r.top + r.height * 0.5];
    })()`);
    const sidebarPoint = await readSidebarPoint();
    const readSidebarText = () => avPage.eval(`(() => {
      const g = ${GRID};
      if (!g) return "";
      return [...g.children].map((pre) => (pre.textContent || "").slice(0, 26)).join("\\n");
    })()`);
    const scrollToTargetRooms = async (needPeople = true) => {
      await avPage.key("1", "Digit1", 49, 1); // Alt-1 focus sidebar
      await sleep(120);
      const pt = await readSidebarPoint();
      const ready = (st) => st.includes("Avatar Room") && (!needPeople || /^│ People\s*│/m.test(st));
      // Scroll back up to the top of the room list first (mouseWheel works even while the
      // sidebar filter field holds keyboard focus).
      for (let up = 0; up < 15; up++) {
        if (ready(await readSidebarText())) return true;
        await avPage.cmd("Input.dispatchMouseEvent", {
          type: "mouseWheel",
          x: pt[0],
          y: pt[1],
          deltaX: 0,
          deltaY: -600,
        });
        await sleep(60);
      }
      // On a DB with pending Invites above People, scroll down until People + Avatar Room show.
      for (let step = 0; step < 25; step++) {
        if (ready(await readSidebarText())) return true;
        await avPage.cmd("Input.dispatchMouseEvent", {
          type: "mouseWheel",
          x: pt[0],
          y: pt[1],
          deltaX: 0,
          deltaY: 120,
        });
        await sleep(80);
      }
      return ready(await readSidebarText());
    };
    let bothInSidebar = false;
    for (let attempt = 0; attempt < 20; attempt++) {
      if (await scrollToTargetRooms(true)) {
        bothInSidebar = true;
        break;
      }
      await sleep(300);
    }
    // Let initial sync finish settling all newly created rooms before measuring/clicking.
    await sleep(600);

    const readAvatars = () => avPage.eval(`(() => {
      const box = document.getElementById('avatars');
      const grid = ${GRID};
      if (!box || !grid) return { count: 0, legacyCanvasCount: 0, items: [], rows: [] };
      const rows = [...grid.children].map((pre, y) => ({ y, text: pre.textContent || '' }));
      const legacyCanvasCount = box.querySelectorAll('canvas.mr-avatar').length;
      const probe = document.createElement('canvas');
      probe.width = 1;
      probe.height = 1;
      const pctx = probe.getContext('2d', { willReadFrequently: true });
      const sampleCenter = (img) => {
        if (!img || !img.complete || img.naturalWidth <= 0 || img.naturalHeight <= 0 || !pctx) return null;
        pctx.clearRect(0, 0, 1, 1);
        pctx.drawImage(img, Math.floor(img.naturalWidth / 2), Math.floor(img.naturalHeight / 2), 1, 1, 0, 0, 1, 1);
        const d = pctx.getImageData(0, 0, 1, 1).data;
        return [d[0], d[1], d[2], d[3]];
      };
      const items = [...box.querySelectorAll('.mr-avatar')].map((el) => {
        const img = el.querySelector('img.mr-avatar-img');
        const r = el.getBoundingClientRect();
        const cs = getComputedStyle(el);
        const ir = img ? img.getBoundingClientRect() : null;
        const ics = img ? getComputedStyle(img) : null;
        return {
          tag: el.tagName,
          imgTag: img?.tagName ?? null,
          src: img?.getAttribute('src') ?? '',
          complete: !!img?.complete,
          naturalWidth: img?.naturalWidth ?? 0,
          naturalHeight: img?.naturalHeight ?? 0,
          draggable: img?.draggable ?? null,
          decoding: img?.getAttribute('decoding') ?? null,
          classes: [...el.classList],
          rect: { left: r.left, top: r.top, right: r.right, bottom: r.bottom, w: r.width, h: r.height },
          imgRect: ir ? { left: ir.left, top: ir.top, right: ir.right, bottom: ir.bottom, w: ir.width, h: ir.height } : null,
          imgMarginTop: ics ? parseFloat(ics.marginTop) || 0 : 0,
          borderRadius: cs.borderRadius,
          overflow: cs.overflow,
          corners: {
            tl: cs.borderTopLeftRadius,
            tr: cs.borderTopRightRadius,
            bl: cs.borderBottomLeftRadius,
            br: cs.borderBottomRightRadius,
          },
          pointerEvents: cs.pointerEvents,
          imgPointerEvents: ics?.pointerEvents ?? null,
          imgUserSelect: ics?.userSelect ?? ics?.webkitUserSelect ?? null,
          px: sampleCenter(img),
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
        // pending Invites above it). Count leading spaces before the name (cleared tile + 1
        // gap space -> 3 spaces for 2x1, 5 spaces for 4x2) so names starting with a digit
        // like "2 people" never misclassify as 4x2.
        const hdr = rows.find((row) => /^│ People\\s*│/.test(row.text.slice(0, 26)));
        if (!hdr || hdr.y + 1 >= rows.length) return null;
        const rowText = rows[hdr.y + 1].text.slice(0, 26);
        const leadSpaces = (rowText.slice(2).match(/^(\\s*)/)?.[1] ?? "").length;
        const cols = leadSpaces >= 5 ? 4 : 2;
        return tileAtRow(hdr.y + 1, cols);
      };
      return {
        count: items.length,
        legacyCanvasCount,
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
      await scrollToTargetRooms(true);
      await sleep(150);
    }
    await sleep(250);
    snap = await readAvatars();

    const validBlobImg = (c) => !!c &&
      c.tag === "DIV" && c.imgTag === "IMG" &&
      c.src.startsWith("blob:") && c.complete &&
      c.naturalWidth === 96 && c.naturalHeight === 96 &&
      c.overflow === "hidden" && c.pointerEvents === "none" &&
      c.imgPointerEvents === "none" && c.imgUserSelect === "none" &&
      c.draggable === false;

    const roomAvatar = snap?.items.find((c) => c.classes.includes("mr-avatar-room") && closeRect(c.rect, snap.roomTile));
    const peerAvatar = snap?.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[0] > 180 && closeRect(c.rect, snap.peerTile));
    const ownAvatar = snap?.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[1] > 130 && c.px[0] < 80);
    const createdBlobs = await avPage.eval("window.__avBlobState.created.slice()");
    ok("avatars: room list <img> on blob: URL (rounded square) aligns within 1 px with zero avatar canvases",
      syncedAv && bothInSidebar && snap.legacyCanvasCount === 0 && validBlobImg(roomAvatar) &&
        closeRect(roomAvatar.rect, snap.roomTile) && roomAvatar.px?.[2] > 180 &&
        createdBlobs.includes(roomAvatar.src) &&
        roomAvatar.borderRadius !== "0px" && roomAvatar.borderRadius !== "50%",
      roomAvatar ? `legacy=${snap.legacyCanvasCount} nat=${roomAvatar.naturalWidth}x${roomAvatar.naturalHeight} rect=${JSON.stringify(roomAvatar.rect)} tile=${JSON.stringify(snap.roomTile)} r=${roomAvatar.borderRadius} px=${roomAvatar.px} pe=${roomAvatar.imgPointerEvents} us=${roomAvatar.imgUserSelect} drag=${roomAvatar.draggable}` : `both=${bothInSidebar} count=${snap?.count ?? 0}`);
    ok("avatars: people list <img> on blob: URL (circular) aligns within 1 px",
      syncedAv && bothInSidebar && snap.legacyCanvasCount === 0 && validBlobImg(peerAvatar) &&
        closeRect(peerAvatar.rect, snap.peerTile) && peerAvatar.px?.[0] > 180 &&
        createdBlobs.includes(peerAvatar.src) && peerAvatar.borderRadius === "50%",
      peerAvatar ? `nat=${peerAvatar.naturalWidth}x${peerAvatar.naturalHeight} rect=${JSON.stringify(peerAvatar.rect)} tile=${JSON.stringify(snap.peerTile)} r=${peerAvatar.borderRadius} px=${peerAvatar.px}` : `both=${bothInSidebar} count=${snap?.count ?? 0}`);
    ok("avatars: composer own-profile pill <img> on blob: URL (circular) renders with right pixels",
      validBlobImg(ownAvatar) && ownAvatar.px?.[1] > 130 && ownAvatar.px?.[0] < 80 &&
        createdBlobs.includes(ownAvatar.src) && ownAvatar.borderRadius === "50%",
      ownAvatar ? `nat=${ownAvatar.naturalWidth}x${ownAvatar.naturalHeight} r=${ownAvatar.borderRadius} px=${ownAvatar.px}` : `count=${snap?.count ?? 0}`);
    await avPage.screenshot("14-avatars-sidebar.png");

    // DPR-only changes (1x -> 3x -> 2x, no resize): native <img> elements stay aligned
    // within 1 px with the exact same cached blob: URLs and zero canvas churn.
    const blobsBeforeDpr = await avPage.eval("window.__avBlobState.created.length");
    const checkDpr = async (dpr) => {
      await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 1280, height: 800, deviceScaleFactor: dpr, mobile: false });
      await sleep(150);
      return await readAvatars();
    };
    const snap1x = await checkDpr(1);
    const room1x = snap1x.items.find((c) => c.classes.includes("mr-avatar-room") && closeRect(c.rect, snap1x.roomTile));
    const own1x = snap1x.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[1] > 130 && c.px[0] < 80);
    await avPage.screenshot("14-avatars-dpr-1x.png");
    const snap3x = await checkDpr(3);
    const room3x = snap3x.items.find((c) => c.classes.includes("mr-avatar-room") && closeRect(c.rect, snap3x.roomTile));
    const own3x = snap3x.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[1] > 130 && c.px[0] < 80);
    await avPage.screenshot("14-avatars-dpr-3x.png");
    const snap2xAgain = await checkDpr(2);
    const room2xAgain = snap2xAgain.items.find((c) => c.classes.includes("mr-avatar-room") && closeRect(c.rect, snap2xAgain.roomTile));
    const own2xAgain = snap2xAgain.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[1] > 130 && c.px[0] < 80);
    const blobsAfterDpr = await avPage.eval("window.__avBlobState.created.length");
    ok("avatars: DPR-only changes (1x -> 3x -> 2x) keep <img> alignment and reuse cached blob: URLs",
      snap1x.legacyCanvasCount === 0 && snap3x.legacyCanvasCount === 0 && snap2xAgain.legacyCanvasCount === 0 &&
        validBlobImg(room1x) && validBlobImg(own1x) &&
        validBlobImg(room3x) && validBlobImg(own3x) &&
        validBlobImg(room2xAgain) && validBlobImg(own2xAgain) &&
        room1x.src === roomAvatar.src && room3x.src === roomAvatar.src && room2xAgain.src === roomAvatar.src &&
        own1x.src === ownAvatar.src && own3x.src === ownAvatar.src && own2xAgain.src === ownAvatar.src &&
        blobsAfterDpr === blobsBeforeDpr,
      `blobs=${blobsBeforeDpr}->${blobsAfterDpr}, r1=${!!room1x}, r3=${!!room3x}, r2=${!!room2xAgain}`);

    // Clipped top and bottom halves in 4x2 preview mode: shrink height briefly so the
    // 12+ avatar-bearing rooms overflow well past the top pending invites, then scroll
    // down by odd wheel steps (3 rows) so both top and bottom edges clip 4x2 avatars.
    let sawClipTop = null;
    let sawClipBottom = null;
    await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 1280, height: 500, deviceScaleFactor: 2, mobile: false });
    await sleep(200);
    await avPage.key("1", "Digit1", 49, 1);
    await sleep(100);
    await avPage.key("Home", "Home", 36);
    await sleep(150);
    const clipSidebarPt = await avPage.eval(`(() => {
      const r = document.getElementById('term').getBoundingClientRect();
      return [r.left + 80, r.top + r.height * 0.5];
    })()`);
    for (let step = 0; step < 18 && (!sawClipTop || !sawClipBottom); step++) {
      await avPage.cmd("Input.dispatchMouseEvent", {
        type: "mouseWheel",
        x: clipSidebarPt[0],
        y: clipSidebarPt[1],
        deltaX: 0,
        deltaY: 120,
      });
      await sleep(120);
      const cur = await readAvatars();
      if (!sawClipTop) sawClipTop = cur.items.find((c) => c.classes.includes("mr-avatar-clip-top")) ?? null;
      if (!sawClipBottom) sawClipBottom = cur.items.find((c) => c.classes.includes("mr-avatar-clip-bottom")) ?? null;
      if (sawClipTop && sawClipBottom) break;
    }
    if (!sawClipTop || !sawClipBottom) {
      // Flip viewport height by 1 row (~18 px) to flip sidebar inner-height parity if needed.
      await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 1280, height: 482, deviceScaleFactor: 2, mobile: false });
      await sleep(180);
      for (let step = 0; step < 10 && (!sawClipTop || !sawClipBottom); step++) {
        await avPage.cmd("Input.dispatchMouseEvent", {
          type: "mouseWheel",
          x: clipSidebarPt[0],
          y: clipSidebarPt[1],
          deltaX: 0,
          deltaY: step < 5 ? -120 : 120,
        });
        await sleep(120);
        const cur = await readAvatars();
        if (!sawClipTop) sawClipTop = cur.items.find((c) => c.classes.includes("mr-avatar-clip-top")) ?? null;
        if (!sawClipBottom) sawClipBottom = cur.items.find((c) => c.classes.includes("mr-avatar-clip-bottom")) ?? null;
      }
    }
    // Scrolling back up over already-seen rooms changes clipped <-> unclipped tiles purely
    // in CSS without creating extra blob: URLs.
    const blobsBeforeScrollBack = await avPage.eval("window.__avBlobState.created.length");
    for (let up = 0; up < 6; up++) {
      await avPage.cmd("Input.dispatchMouseEvent", {
        type: "mouseWheel",
        x: clipSidebarPt[0],
        y: clipSidebarPt[1],
        deltaX: 0,
        deltaY: -120,
      });
      await sleep(60);
    }
    const blobsAfterScrollBack = await avPage.eval("window.__avBlobState.created.length");
    await avPage.screenshot("14-avatars-clipped.png");
    await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 1280, height: 800, deviceScaleFactor: 2, mobile: false });
    await sleep(200);
    const topFlat = !!sawClipTop &&
      sawClipTop.corners.tl === "0px" && sawClipTop.corners.tr === "0px" &&
      sawClipTop.corners.bl !== "0px" && sawClipTop.corners.br !== "0px";
    const bottomFlat = !!sawClipBottom &&
      sawClipBottom.corners.bl === "0px" && sawClipBottom.corners.br === "0px" &&
      sawClipBottom.corners.tl !== "0px" && sawClipBottom.corners.tr !== "0px";
    const clippedImgGeometryOk = (c, expectNegMargin) => !!c && validBlobImg(c) &&
      c.rect.h < c.rect.w * 0.7 &&
      !!c.imgRect && Math.abs(c.imgRect.h - c.rect.h * 2) <= 2.0 &&
      (expectNegMargin ? c.imgMarginTop < -5 : Math.abs(c.imgMarginTop) <= 1.0);
    ok("avatars: clipped top and bottom halves clip full <img> by CSS with flat edge and reused blob: URL",
      clippedImgGeometryOk(sawClipTop, true) && clippedImgGeometryOk(sawClipBottom, false) &&
        topFlat && bottomFlat && blobsAfterScrollBack === blobsBeforeScrollBack,
      `top=${sawClipTop ? `box=${sawClipTop.rect.w.toFixed(1)}x${sawClipTop.rect.h.toFixed(1)} imgH=${sawClipTop.imgRect?.h?.toFixed(1)} mt=${sawClipTop.imgMarginTop} corners=${JSON.stringify(sawClipTop.corners)}` : "none"}, bottom=${sawClipBottom ? `box=${sawClipBottom.rect.w.toFixed(1)}x${sawClipBottom.rect.h.toFixed(1)} imgH=${sawClipBottom.imgRect?.h?.toFixed(1)} mt=${sawClipBottom.imgMarginTop} corners=${JSON.stringify(sawClipBottom.corners)}` : "none"}, blobs=${blobsBeforeScrollBack}->${blobsAfterScrollBack}`);

    // Return sidebar to top so People DM and Avatar Room are visible again.
    await scrollToTargetRooms(true);
    await sleep(150);

    // L1: Theme change to `terminal` (room_active uses REVERSED without bg): verify the open
    // room's cleared avatar cells share the exact same blue effective background as the row's
    // reversed gap cell (no page-dark square behind rounded corners).
    const runPalette = async (query) => {
      await avPage.key("p", "KeyP", 80, 2);
      await avPage.waitText("Command palette");
      await avPage.type(query);
      await sleep(250);
      await avPage.key("Enter", "Enter", 13);
      await sleep(300);
    };
    await runPalette("Theme: terminal");
    const termCheck = await avPage.eval(`(() => {
      const grid = ${GRID};
      if (!grid) return { ok: false, reason: "no grid" };
      const rows = [...grid.children].map((pre, y) => ({ y, pre, text: (pre.textContent || "").slice(0, 26) }));
      const hit = rows.find((r) => r.text.includes("Avatar Room"));
      if (!hit) return { ok: false, reason: "Avatar Room not visible" };
      const idx = hit.text.indexOf("Avatar Room");
      const tileCols = idx - 3;
      const gapSpan = hit.pre.children[2 + tileCols];
      const tileSpan = hit.pre.children[2];
      const tileSpan2 = hit.pre.children[2 + tileCols - 1];
      const gapBg = getComputedStyle(gapSpan).backgroundColor;
      const tileBg = getComputedStyle(tileSpan).backgroundColor;
      const tileBg2 = getComputedStyle(tileSpan2).backgroundColor;
      const pageBg = getComputedStyle(document.body).backgroundColor;
      return {
        ok: true,
        tileCols,
        gapBg,
        tileBg,
        tileBg2,
        pageBg,
        tileText: tileSpan.textContent,
        sameAsRow: tileBg === gapBg && tileBg2 === gapBg && tileBg !== pageBg && tileBg !== "rgba(0, 0, 0, 0)",
      };
    })()`);
    await avPage.screenshot("14-avatars-terminal-theme.png");
    ok("avatars: terminal theme reversed active row clears avatar cells to row's effective blue bg (L1)",
      !!termCheck?.ok && termCheck.sameAsRow && termCheck.tileText === " ",
      JSON.stringify(termCheck));
    await runPalette("Theme: rat-dark");

    // 2x1 compact mode (`room_previews=false`): sidebar avatars shrink to 1 row tall and
    // align within 1 px of their 2x1 tiles.
    await runPalette("toggle room previews");
    await scrollToTargetRooms(true);
    await sleep(150);
    const snap2x1 = await readAvatars();
    const room2x1 = snap2x1.items.find((c) => c.classes.includes("mr-avatar-room") && closeRect(c.rect, snap2x1.roomTile));
    const peer2x1 = snap2x1.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[0] > 180 && closeRect(c.rect, snap2x1.peerTile));
    await avPage.screenshot("14-avatars-2x1.png");
    ok("avatars: 2x1 mode (room_previews off) renders 1-row <img> avatars aligned within 1 px",
      snap2x1.legacyCanvasCount === 0 && validBlobImg(room2x1) && validBlobImg(peer2x1) &&
        snap2x1.roomTile?.cols === 2 && snap2x1.roomTile?.rows === 1 &&
        room2x1.rect.h <= 24 && peer2x1.rect.h <= 24,
      `room2x1=${room2x1?.rect?.w?.toFixed(1)}x${room2x1?.rect?.h?.toFixed(1)} tile=${JSON.stringify(snap2x1.roomTile)}, peer2x1=${peer2x1?.rect?.w?.toFixed(1)}x${peer2x1?.rect?.h?.toFixed(1)}`);
    // Toggle room previews back on for remaining desktop checks.
    await runPalette("toggle room previews");
    await scrollToTargetRooms(true);
    await sleep(150);

    const waitAvatarCount = async (pred, timeout = 10000) => {
      const deadline = Date.now() + timeout;
      let cur = 0;
      while (Date.now() < deadline) {
        cur = await avPage.eval("document.querySelectorAll('#avatars > .mr-avatar').length");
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
    await runPalette("Profile");
    const profileOpen = await avPage.waitText("Your profile");
    let modalSnap = null;
    for (let i = 0; i < 80; i++) {
      modalSnap = await readAvatars();
      if (modalSnap.count === 1 && modalSnap.items[0].classes.includes("mr-avatar-user")) break;
      await sleep(100);
    }
    await avPage.screenshot("14-avatars-profile-modal.png");
    // R3-9 / U-N2 wasm wiring: dropping two image files on an open avatar picker refuses
    // multi-file picks BEFORE calling `File.prototype.arrayBuffer` (`reads === 0`).
    await avPage.eval(`(() => {
      window.__avMultiDropReads = 0;
      window.__avOrigArrayBuffer = File.prototype.arrayBuffer;
      File.prototype.arrayBuffer = function () {
        window.__avMultiDropReads++;
        return window.__avOrigArrayBuffer.apply(this, arguments);
      };
      const dt = new DataTransfer();
      dt.items.add(new File([new Uint8Array(64 * 1024)], 'av1.png', { type: 'image/png' }));
      dt.items.add(new File([new Uint8Array(64 * 1024)], 'av2.png', { type: 'image/png' }));
      document.getElementById('term').dispatchEvent(
        new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt }),
      );
      return true;
    })()`);
    const multiDropRefused = await avPage.waitText("Choose a single image file.", 8000);
    const multiDropReads = await avPage.eval(`(() => {
      if (window.__avOrigArrayBuffer) {
        File.prototype.arrayBuffer = window.__avOrigArrayBuffer;
        delete window.__avOrigArrayBuffer;
      }
      return window.__avMultiDropReads;
    })()`);
    ok("avatars: dropping two files on avatar picker refuses without calling File.prototype.arrayBuffer (U-N2/R3-9)",
      multiDropRefused && multiDropReads === 0,
      `refused=${multiDropRefused}, reads=${multiDropReads}`);
    await avPage.key("Escape", "Escape", 27);
    await avPage.waitGone("Your profile");
    const afterProfile = await waitAvatarCount((n) => n >= 3);
    ok("avatars: profile modal suppresses background avatars and renders its own user avatar",
      profileOpen && modalSnap?.count === 1 && modalSnap.items[0].classes.includes("mr-avatar-user") && afterProfile.ok,
      `modalCount=${modalSnap?.count ?? 0}, after=${afterProfile.count}`);

    // People search popup ("Start a direct chat") + User info popup (clicking " info " on alice).
    await runPalette("Start a direct chat");
    const searchOpen = await avPage.waitText("Start a direct chat", 8000);
    await avPage.type("alice");
    const foundAlice = await avPage.waitText("@alice:", 10000);
    let peopleModalSnap = null;
    for (let i = 0; i < 80; i++) {
      peopleModalSnap = await readAvatars();
      if (peopleModalSnap.items.some((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[0] > 180)) break;
      await sleep(100);
    }
    const searchAliceCanvas = peopleModalSnap?.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[0] > 180);
    await avPage.screenshot("14-avatars-people-search.png");
    ok("avatars: people search popup suppresses background and renders alice's user avatar",
      searchOpen && foundAlice && !!searchAliceCanvas && peopleModalSnap.count <= 4,
      `open=${searchOpen}, found=${foundAlice}, count=${peopleModalSnap?.count ?? 0}, px=${searchAliceCanvas?.px}`);

    // Select alice in people search and open her User info popup.
    await avPage.key("ArrowDown", "ArrowDown", 40);
    await sleep(250);
    const infoBtn = await avPage.find(" info ");
    if (infoBtn) {
      await avPage.click(infoBtn[0], infoBtn[1]);
    }
    const userInfoOpen = !!infoBtn && (await avPage.waitText("Actions", 8000));
    let userInfoSnap = null;
    for (let i = 0; i < 80; i++) {
      userInfoSnap = await readAvatars();
      if (userInfoSnap.count === 1 && userInfoSnap.items[0].classes.includes("mr-avatar-user") && userInfoSnap.items[0].px?.[0] > 180) break;
      await sleep(100);
    }
    await avPage.screenshot("14-avatars-userinfo.png");
    // Close only the open modal(s), never closing #Avatar Room behind them.
    if (userInfoOpen) {
      await avPage.key("Escape", "Escape", 27);
      await avPage.waitGone("Actions", 5000);
    }
    if ((await avPage.text()).includes("Start a direct chat")) {
      await avPage.key("Escape", "Escape", 27);
      await avPage.waitGone("Start a direct chat", 5000);
    }
    const afterUserInfo = await waitAvatarCount((n) => n >= 3);
    ok("avatars: user info popup suppresses background and renders alice's circular user avatar",
      userInfoOpen && userInfoSnap?.count === 1 && userInfoSnap.items[0].classes.includes("mr-avatar-user") &&
        userInfoSnap.items[0].px?.[0] > 180 && afterUserInfo.ok,
      `infoBtn=${!!infoBtn}, count=${userInfoSnap?.count ?? 0}, px=${userInfoSnap?.items?.[0]?.px}, after=${afterUserInfo.count}`);

    // Room picture popup (Room info -> expand Room settings -> Room picture): renders Avatar Room's avatar.
    await runPalette("Room info");
    const roomInfoOpen = await avPage.waitText("Room info", 8000);
    const settingsRow = await avPage.find("Room settings");
    if (settingsRow) {
      await avPage.click(settingsRow[0], settingsRow[1]);
      await avPage.waitText("Room picture", 5000);
    }
    const picRow = await avPage.find("Room picture");
    if (picRow) {
      await avPage.click(picRow[0], picRow[1]);
    }
    const roomPicOpen = !!picRow && (await avPage.waitText("Picture set", 8000));
    let roomPicSnap = null;
    for (let i = 0; i < 80; i++) {
      roomPicSnap = await readAvatars();
      if (roomPicSnap.count === 1 && roomPicSnap.items[0].classes.includes("mr-avatar-room") && roomPicSnap.items[0].px?.[2] > 180) break;
      await sleep(100);
    }
    await avPage.screenshot("14-avatars-room-picture.png");
    if (roomPicOpen) {
      await avPage.key("Escape", "Escape", 27);
      await avPage.waitGone("Picture set", 5000);
    }
    if ((await avPage.text()).includes("Room info")) {
      await avPage.key("Escape", "Escape", 27);
      await avPage.waitGone("Room info", 5000);
    }
    const afterRoomPic = await waitAvatarCount((n) => n >= 3);
    ok("avatars: room picture popup suppresses background and renders room's rounded-square avatar",
      roomInfoOpen && roomPicOpen && roomPicSnap?.count === 1 &&
        roomPicSnap.items[0].classes.includes("mr-avatar-room") && roomPicSnap.items[0].px?.[2] > 180 && afterRoomPic.ok,
      `settingsRow=${!!settingsRow}, picRow=${!!picRow}, count=${roomPicSnap?.count ?? 0}, px=${roomPicSnap?.items?.[0]?.px}, after=${afterRoomPic.count}`);

    // Open Avatar Room's photo in the full-window Picture Viewer: avatars vanish and return.
    let picPos = null;
    for (let i = 0; i < 150; i++) {
      picPos = await avPage.eval(`(() => {
        const pic = document.querySelector('#avatars > canvas.mr-picture-inline');
        if (pic && pic.width > 0 && pic.height > 0) {
          const r = pic.getBoundingClientRect();
          if (r.width > 0 && r.height > 0) return [r.left + r.width / 2, r.top + r.height / 2];
        }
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

    // Scroll the sidebar and verify a tracked avatar element follows its tile row within 1 px
    // and reuses the exact same DOM <div> and <img> nodes with the same blob: src.
    await scrollToTargetRooms(true);
    const tracked = await avPage.eval(`(() => {
      const box = document.getElementById('avatars');
      const grid = ${GRID};
      if (!box || !grid) return null;
      const cellH = grid.children[0]?.getBoundingClientRect().height || 18;
      // Pick a full 4x2 sidebar room avatar in the lower half so scrolling down 6 rows moves
      // it up by ~108 px while keeping it fully visible inside the sidebar.
      const candidates = [...box.children]
        .filter((el) => el.classList.contains('mr-avatar-room') && !el.classList.contains('mr-avatar-clip-top') && !el.classList.contains('mr-avatar-clip-bottom'))
        .map((el) => {
          const r = el.getBoundingClientRect();
          const rowY = [...grid.children].findIndex((pre) => Math.abs(pre.getBoundingClientRect().top - r.top) <= 1.5);
          return { el, r, rowY };
        })
        .filter((c) => c.rowY >= 12 && c.rowY <= grid.children.length - 6);
      const chosen = candidates[candidates.length - 1] || candidates[0];
      if (!chosen) return null;
      window.__trackedAvatarEl = chosen.el;
      window.__trackedAvatarImg = chosen.el.querySelector('img.mr-avatar-img');
      window.__trackedAvatarSrc = window.__trackedAvatarImg?.getAttribute('src') ?? '';
      return { y: chosen.rowY, top: chosen.r.top, cellH };
    })()`);
    for (let s = 0; s < 2; s++) {
      await avPage.cmd("Input.dispatchMouseEvent", {
        type: "mouseWheel",
        x: sidebarPoint[0],
        y: sidebarPoint[1],
        deltaX: 0,
        deltaY: 120,
      });
      await sleep(80);
    }
    await sleep(250);
    const afterScroll = await avPage.eval(`(() => {
      const box = document.getElementById('avatars');
      const grid = ${GRID};
      const c = window.__trackedAvatarEl;
      const img = window.__trackedAvatarImg;
      if (!box || !grid || !c || !img) return { ok: false, hasEl: !!c, hasImg: !!img };
      const r = c.getBoundingClientRect();
      const rowY = [...grid.children].findIndex((pre) => Math.abs(pre.getBoundingClientRect().top - r.top) <= 1.5);
      if (rowY < 0 || rowY + 1 >= grid.children.length) return { ok: false, reused: c.parentElement === box, rowY, top: r.top };
      const cellW = grid.children[rowY].children[2].getBoundingClientRect().width;
      const tileCols = Math.round(r.width / cellW);
      const tileRows = tileCols >= 4 ? 2 : 1;
      const a = grid.children[rowY].children[2].getBoundingClientRect();
      const b = grid.children[rowY + tileRows - 1].children[2 + tileCols - 1].getBoundingClientRect();
      return {
        ok: true,
        reused: c.parentElement === box && img.parentElement === c && img.getAttribute('src') === window.__trackedAvatarSrc,
        y: rowY,
        top: r.top,
        tile: { left: a.left, top: a.top, right: b.right, bottom: b.bottom },
        rect: { left: r.left, top: r.top, right: r.right, bottom: r.bottom },
      };
    })()`);
    await avPage.screenshot("14-avatars-scrolled.png");
    const moved = !!tracked && !!afterScroll.ok && Math.abs(afterScroll.top - tracked.top) >= 15;
    ok("avatars: follow sidebar scroll within 1 px of tile cells with keyed <img> reuse",
      moved && afterScroll.reused && closeRect(afterScroll.rect, afterScroll.tile),
      `beforeY=${tracked?.y} (${tracked?.top?.toFixed(1)}px), afterY=${afterScroll.y} (${afterScroll.top?.toFixed(1)}px), reused=${afterScroll.reused}`);

    // Resize: shrink and restore viewport, checking alignment stays within 1 px.
    await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 960, height: 640, deviceScaleFactor: 2, mobile: false });
    await sleep(300);
    await scrollToTargetRooms(true);
    await sleep(150);
    const resizedSnap = await readAvatars();
    const resizedRoom = resizedSnap.items.find((c) => c.classes.includes("mr-avatar-room") && closeRect(c.rect, resizedSnap.roomTile));
    const resizedPeer = resizedSnap.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[0] > 180 && closeRect(c.rect, resizedSnap.peerTile));
    ok("avatars: stay aligned within 1 px after viewport resize (1280x800 -> 960x640)",
      !!resizedRoom && !!resizedPeer && closeRect(resizedRoom.rect, resizedSnap.roomTile) && closeRect(resizedPeer.rect, resizedSnap.peerTile),
      `room=${!!resizedRoom}, peer=${!!resizedPeer}, count=${resizedSnap.count}`);
    await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 1280, height: 800, deviceScaleFactor: 2, mobile: false });
    await sleep(250);

    // People quick-filter (Alt-D): isolates People list with alice's circular avatar aligned within 1 px.
    await avPage.key("d", "KeyD", 68, 1);
    await sleep(250);
    const peopleOnly = await readAvatars();
    const peerFiltered = peopleOnly.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[0] > 180);
    ok("avatars: People filter view keeps user avatar aligned within 1 px of tile",
      !!peerFiltered && closeRect(peerFiltered.rect, peopleOnly.peerTile),
      peerFiltered ? `rect=${JSON.stringify(peerFiltered.rect)} tile=${JSON.stringify(peopleOnly.peerTile)}` : `count=${peopleOnly.count}`);
    await avPage.key("d", "KeyD", 68, 1);
    await sleep(200);

    // One-pane phone layout (390x700 coarse pointer):
    //   1. Rooms bar (the "☰ Rooms" row) renders unread DM avatar aligned within 1 px.
    //   2. Invisible `#field.mr-field-overlay` sits over composer cells within 1 px inside `#term-wrap`.
    //   3. L4: 2-line draft completion popup over composer's own-profile pill occludes its canvas
    //      cleanly (and restores it once dismissed).
    //   4. One-pane Rooms list renders phone sidebar avatars aligned within 1 px.
    if (dmRoomId) {
      // Send a live DM message mentioning bob while #Avatar Room is open so dmRoom notifies
      // and appears in the one-pane rooms bar with alice's circular avatar.
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(dmRoomId)}/send/m.room.message/av-dm-live`, aliceToken, {
        msgtype: "m.text",
        body: "bob ping for rooms bar",
      });
    }
    await avPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 390, height: 700, deviceScaleFactor: 2, mobile: true });
    await sleep(350);
    // Focus composer in #Avatar Room on phone chat view by tapping inside the "3 Message" box.
    await avPage.key("3", "Digit3", 51, 1);
    await sleep(200);
    const compHdrPt = await avPage.find("3 Message");
    if (compHdrPt) {
      await avPage.tap(compHdrPt[0], compHdrPt[1] + 18, 40);
      await sleep(150);
    }
    const readPhoneChat = () => avPage.eval(`(() => {
      const box = document.getElementById('avatars');
      const grid = ${GRID};
      const field = document.getElementById('field');
      if (!box || !grid || !field) return { ok: false };
      const rows = [...grid.children].map((pre, y) => ({ y, pre, text: pre.textContent || '' }));
      const barRow = rows.find((r) => r.text.includes('‹ Rooms') || r.text.includes('☰ Rooms'));
      const barRect = barRow ? barRow.pre.getBoundingClientRect() : null;
      const probe = document.createElement('canvas');
      probe.width = 1;
      probe.height = 1;
      const pctx = probe.getContext('2d', { willReadFrequently: true });
      const items = [...box.querySelectorAll('.mr-avatar')].map((el) => {
        const img = el.querySelector('img.mr-avatar-img');
        const r = el.getBoundingClientRect();
        let px = [0, 0, 0, 0];
        if (img && img.complete && img.naturalWidth > 0 && img.naturalHeight > 0 && pctx) {
          pctx.clearRect(0, 0, 1, 1);
          pctx.drawImage(img, Math.floor(img.naturalWidth / 2), Math.floor(img.naturalHeight / 2), 1, 1, 0, 0, 1, 1);
          const d = pctx.getImageData(0, 0, 1, 1).data;
          px = [d[0], d[1], d[2], d[3]];
        }
        return { classes: [...el.classList], rect: { left: r.left, top: r.top, right: r.right, bottom: r.bottom, w: r.width, h: r.height }, px };
      });
      const barCanvas = barRect ? items.find((c) => Math.abs(c.rect.top - barRect.top) <= 1.5) : null;
      // Verify the rooms-bar canvas sits over a 2-cell tile on the rooms-bar row.
      let barTile = null;
      if (barCanvas && barRow) {
        const col = Math.round((barCanvas.rect.left - barRect.left) / barRow.pre.children[0].getBoundingClientRect().width);
        if (col >= 0 && col + 1 < barRow.pre.children.length) {
          const a = barRow.pre.children[col].getBoundingClientRect();
          const b = barRow.pre.children[col + 1].getBoundingClientRect();
          barTile = { left: a.left, top: a.top, right: b.right, bottom: b.bottom };
        }
      }
      // Verify #field.mr-field-overlay aligns over ComposerText (cols 2 .. before " 📎") inside #term-wrap.
      const compHdr = rows.find((r) => r.text.includes('3 Message'));
      let fieldTile = null;
      if (compHdr && compHdr.y + 1 < rows.length) {
        const innerPre = grid.children[compHdr.y + 1];
        const spans = [...innerPre.children];
        const clipCol = spans.findIndex((s) => (s.textContent || '').includes('📎'));
        const a = spans[2].getBoundingClientRect();
        const lastCol = clipCol > 3 ? clipCol - 2 : spans.length - 3;
        const b = spans[lastCol].getBoundingClientRect();
        fieldTile = { left: a.left, top: a.top, right: b.right, bottom: b.bottom };
      }
      const fr = field.getBoundingClientRect();
      const compTop = compHdr ? compHdr.pre.getBoundingClientRect().top : -1;
      const ownPill = compTop >= 0
        ? items.find((c) => c.classes.includes('mr-avatar-user') && c.px[1] > 130 && c.px[0] < 80 && Math.abs(c.rect.top - compTop) <= 1.5)
        : null;
      const ownPillCol = (ownPill && compHdr && compHdr.pre.children.length > 0)
        ? Math.round((ownPill.rect.left - compHdr.pre.getBoundingClientRect().left) / compHdr.pre.children[0].getBoundingClientRect().width)
        : -1;
      return {
        ok: true,
        barRowY: barRow?.y ?? -1,
        barText: barRow?.text ?? '',
        barCanvas,
        barTile,
        ownPill,
        ownPillCol,
        compHdrY: compHdr?.y ?? -1,
        fieldOverlay: field.classList.contains('mr-field-overlay'),
        fieldRect: { left: fr.left, top: fr.top, right: fr.right, bottom: fr.bottom },
        fieldTile,
      };
    })()`);
    let phoneChat = null;
    for (let i = 0; i < 100; i++) {
      phoneChat = await readPhoneChat();
      if (phoneChat?.barCanvas && phoneChat?.ownPill) break;
      await sleep(100);
    }
    await avPage.screenshot("14-avatars-phone-chat.png");
    ok("avatars: phone one-pane rooms bar renders avatar aligned within 1 px",
      !!phoneChat?.ok && !!phoneChat.barCanvas && closeRect(phoneChat.barCanvas.rect, phoneChat.barTile),
      phoneChat?.barCanvas ? `bar=${JSON.stringify(phoneChat.barCanvas.rect)} tile=${JSON.stringify(phoneChat.barTile)} row=${phoneChat.barRowY}` : JSON.stringify(phoneChat));
    ok("avatars: invisible phone #field.mr-field-overlay still aligns within 1 px inside #term-wrap",
      !!phoneChat?.ok && phoneChat.fieldOverlay && closeRect(phoneChat.fieldRect, phoneChat.fieldTile),
      `overlay=${phoneChat?.fieldOverlay}, field=${JSON.stringify(phoneChat?.fieldRect)}, tile=${JSON.stringify(phoneChat?.fieldTile)}`);

    // L4 (3.2b phone + narrow fine-pointer):
    //   1) On phone with 3.2b key bar active, a 2-line draft's completion popup sits ABOVE
    //      the top inert margin row so it never occludes the key bar or composer own-profile pill.
    //   2) In narrow one-pane view without a key bar (fine pointer), the 24-col Rooms
    //      completion popup sits on the composer border and partially straddles the 2-cell
    //      composer own-profile pill: own-profile avatar canvas is occluded, the UNCOVERED
    //      half of the 2-cell tile restores its coloured initial cell (not blank), and
    //      dismissing with Escape restores the avatar canvas.
    await avPage.cmd("Input.insertText", { text: "line one\n#g" });
    await sleep(250);
    const phonePopupClear = await avPage.eval(`(() => {
      const grid = ${GRID};
      const rows = [...grid.children].map((pre, y) => ({ y, pre, text: pre.textContent || '' }));
      const hasPopup = rows.some((r) => r.text.includes('Rooms') && (r.text.includes('╭') || r.text.includes('┌')));
      const kbIdx = rows.findIndex((r) => r.text.includes('Esc') && r.text.includes('Ctrl') && (r.text.includes('☰') || r.text.includes('≡')));
      const popupRows = rows.filter((r) => (r.text.includes('╭') || r.text.includes('│') || r.text.includes('╰')) && r.y < kbIdx);
      const maxPopupY = popupRows.reduce((m, r) => Math.max(m, r.y), -1);
      return { hasPopup, kbIdx, maxPopupY, topMarginClear: kbIdx >= 2 && maxPopupY < kbIdx - 1 };
    })()`);
    const phoneClearOwn = await readPhoneChat();
    ok("avatars: phone 3.2b completion popup stays above top margin without occluding key bar or own pill",
      !!phonePopupClear?.hasPopup && phonePopupClear.topMarginClear && !!phoneClearOwn?.ownPill,
      JSON.stringify({ phonePopupClear, hasOwn: !!phoneClearOwn?.ownPill }));
    await avPage.key("Escape", "Escape", 27);
    await sleep(80);
    await avPage.clearField();
    await sleep(100);

    // Narrow one-pane fine-pointer check for L4 partial overlap occlusion over ownPill:
    let l4Width = 390;
    if (phoneChat?.ownPillCol >= 0 && phoneChat.ownPillCol < 25) {
      l4Width = Math.min(500, 390 + (26 - phoneChat.ownPillCol) * 10);
    }
    const setupL4Viewport = async (widthPx) => {
      await avPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: false });
      await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: widthPx, height: 700, deviceScaleFactor: 2, mobile: false });
      await sleep(250);
      const chat = await readPhoneChat();
      const compPt = await avPage.find("3 Message");
      if (compPt) {
        await avPage.click(compPt[0], compPt[1] + 18);
        await sleep(100);
      }
      return chat;
    };
    let l4PhoneChat = await setupL4Viewport(l4Width);
    let l4Check = null;
    const makePadCandidates = (pillCol, popupW) => {
      const base = pillCol >= 0 ? Math.max(0, pillCol - popupW) : 0;
      return [...new Set([base, Math.max(0, base - 1), base + 1, Math.max(0, base - 2), base + 2])];
    };
    const makeL4Prefix = (pad) => (pad <= 0 ? "" : "a".repeat(pad - 1) + " ");
    const triedPads = new Set();
    const padQueue = makePadCandidates(l4PhoneChat?.ownPillCol ?? -1, 24);
    let resizedForWidePopup = false;
    let l4Attempts = 0;
    while (padQueue.length > 0 && l4Attempts < 12) {
      const pad = padQueue.shift();
      if (triedPads.has(pad)) continue;
      triedPads.add(pad);
      if (l4Attempts > 0) {
        await avPage.key("Escape", "Escape", 27);
        await sleep(80);
        await avPage.key("c", "KeyC", 67, 2);
        await sleep(80);
      }
      l4Attempts++;
      await avPage.type("line one");
      await avPage.key("Enter", "Enter", 13, 8);
      await avPage.type(`${makeL4Prefix(pad)}#g`);
      await sleep(250);
      l4Check = await avPage.eval(`(() => {
        const box = document.getElementById('avatars');
        const grid = ${GRID};
        const rows = [...grid.children].map((pre, y) => ({ y, pre, text: pre.textContent || '' }));
        const popupHdr = rows.find((r) => r.text.includes('Rooms') && (r.text.includes('╭') || r.text.includes('┌')));
        const hasPopup = !!popupHdr;
        let popupWidth = 0;
        let popupLeft = -1;
        if (popupHdr) {
          const openCh = popupHdr.text.includes('╭') ? '╭' : '┌';
          const closeCh = openCh === '╭' ? '╮' : '┐';
          const l = popupHdr.text.indexOf(openCh);
          const r = popupHdr.text.indexOf(closeCh, l + 1);
          if (l >= 0 && r > l) {
            popupLeft = l;
            popupWidth = r - l + 1;
          }
        }
        const barRow = rows.find((r) => r.text.includes('‹ Rooms') || r.text.includes('☰ Rooms'));
        const barBottom = barRow ? barRow.pre.getBoundingClientRect().bottom : 0;
        // Count avatar tiles only (.mr-avatar), not inline timeline pictures
        // (canvas.mr-picture-inline also lives inside #avatars): the completion popup
        // punches a CSS clip-path cutout out of #avatars so the partially covered own-profile
        // avatar stays mounted and sharp on its uncovered half.
        const avatarEls = [...box.querySelectorAll('.mr-avatar')];
        const pictureCanvases = box.querySelectorAll('canvas.mr-picture').length;
        const belowBarAvatars = avatarEls.filter((el) => el.getBoundingClientRect().top >= barBottom - 1.5);
        const canvasesBelowRoomsBar = belowBarAvatars.length;
        const boxRect = box.getBoundingClientRect();
        const clipPath = getComputedStyle(box).clipPath || '';
        const clipVar = box.style.getPropertyValue('--mr-avatars-clip').trim();
        const holes = [...clipPath.matchAll(/M\\s*([\\d.-]+)[,\\s]+([\\d.-]+)\\s*H\\s*([\\d.-]+)\\s*V\\s*([\\d.-]+)\\s*H\\s*[\\d.-]+\\s*Z/gi)]
          .slice(1)
          .map((m) => ({
            left: boxRect.left + Number(m[1]),
            top: boxRect.top + Number(m[2]),
            right: boxRect.left + Number(m[3]),
            bottom: boxRect.top + Number(m[4]),
          }));
        const clippedAvatar = belowBarAvatars.some((el) => {
          const r = el.getBoundingClientRect();
          return holes.some((h) => {
            const inter = r.left < h.right - 0.5 && r.right > h.left + 0.5 && r.top < h.bottom - 0.5 && r.bottom > h.top + 0.5;
            const fullyIn = r.left >= h.left - 0.5 && r.right <= h.right + 0.5 && r.top >= h.top - 0.5 && r.bottom <= h.bottom + 0.5;
            return inter && !fullyIn;
          });
        });
        // Locate the composer top border via the LAST row naming bob's actual display name.
        const bobLabel = ${JSON.stringify(bobDisplayName)};
        const pillRow = rows.findLast((r) => r.text.includes(bobLabel) && r.text.includes('╮'));
        const pageBg = getComputedStyle(document.body).backgroundColor;
        let uncoveredCell = null;
        let coveredByPopup = false;
        if (pillRow) {
          const nameCol = pillRow.text.lastIndexOf(bobLabel);
          // Layout is " [tile0][tile1] <bobLabel> ": tile cells sit at nameCol-3 and nameCol-2.
          const c0 = pillRow.pre.children[nameCol - 3];
          const c1 = pillRow.pre.children[nameCol - 2];
          if (c0 && c1) {
            const t0 = c0.textContent || '';
            const t1 = c1.textContent || '';
            const cs0 = getComputedStyle(c0);
            const cs1 = getComputedStyle(c1);
            const bg0 = cs0.backgroundColor;
            const bg1 = cs1.backgroundColor;
            const bold = (cs) => cs.fontWeight === 'bold' || Number(cs.fontWeight) >= 700;
            const isPopupEdge = (t, cs, bg) => t !== ' ' || (bg !== pageBg && !bold(cs));
            const isCleared = (t, cs, bg) => t === ' ' && !bold(cs) && bg === pageBg;
            if (isPopupEdge(t0, cs0, bg0) && isCleared(t1, cs1, bg1)) {
              coveredByPopup = true;
              uncoveredCell = { col: nameCol - 2, text: t1, bg: bg1, weight: cs1.fontWeight, pageBg, coveredText: t0 };
            } else if (isCleared(t0, cs0, bg0) && isPopupEdge(t1, cs1, bg1)) {
              coveredByPopup = true;
              uncoveredCell = { col: nameCol - 3, text: t0, bg: bg0, weight: cs0.fontWeight, pageBg, coveredText: t1 };
            }
          }
        }
        return {
          hasPopup,
          popupLeft,
          popupWidth,
          canvasesBelowRoomsBar,
          totalAvatarCanvases: avatarEls.length,
          pictureCanvases,
          totalCanvases: box.children.length,
          clipPath,
          clipVarSet: clipVar.length > 0,
          clippedAvatar,
          holeCount: holes.length,
          coveredByPopup,
          uncoveredCell,
          pillRowText: pillRow?.text ?? '',
        };
      })()`);
      if (l4Check?.hasPopup && l4Check.clippedAvatar && l4Check.coveredByPopup && l4Check.uncoveredCell) break;
      // complete.rs sizes the #g completion popup dynamically up to 44 cols from matching room
      // names/aliases. If the real rendered popup is wider than our initial 24-col guess, re-aim
      // using its measured width (and widen the one-pane viewport up to 520 px / ~57 cols if
      // needed so ownPill still has room to sit at the popup's right border).
      if (l4Check?.hasPopup && l4Check.popupWidth > 0) {
        if (!resizedForWidePopup && l4PhoneChat?.ownPillCol >= 0 && l4Check.popupWidth > l4PhoneChat.ownPillCol) {
          resizedForWidePopup = true;
          await avPage.key("Escape", "Escape", 27);
          await sleep(80);
          await avPage.key("c", "KeyC", 67, 2);
          await sleep(80);
          l4Width = 520;
          l4PhoneChat = await setupL4Viewport(l4Width);
          triedPads.clear();
          padQueue.length = 0;
          padQueue.push(...makePadCandidates(l4PhoneChat?.ownPillCol ?? -1, l4Check.popupWidth));
          l4Attempts = 0;
        } else if (l4Check.popupWidth !== 24) {
          for (const nextPad of makePadCandidates(l4PhoneChat?.ownPillCol ?? -1, l4Check.popupWidth)) {
            if (!triedPads.has(nextPad) && !padQueue.includes(nextPad)) {
              padQueue.unshift(nextPad);
            }
          }
        }
      }
    }
    await avPage.screenshot("14-avatars-phone-l4.png");
    await avPage.key("Escape", "Escape", 27);
    await sleep(100);
    await avPage.key("c", "KeyC", 67, 2);
    await sleep(150);
    await avPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 390, height: 700, deviceScaleFactor: 2, mobile: true });
    await sleep(250);
    const afterL4 = await readPhoneChat();
    const afterL4Clip = await avPage.eval(`getComputedStyle(document.getElementById('avatars')).clipPath`);
    ok("avatars: 2-line completion popup clips #avatars around cutout keeping own-profile avatar mounted (L4)",
      !!l4PhoneChat?.ownPill && !!l4Check?.hasPopup && l4Check.canvasesBelowRoomsBar === 1 &&
        l4Check.clipPath.startsWith("path(") && l4Check.clipPath.includes("evenodd") &&
        l4Check.clipVarSet && l4Check.clippedAvatar &&
        l4Check.coveredByPopup && !!l4Check.uncoveredCell &&
        afterL4Clip === "none" && !!afterL4?.ownPill,
      `before=${!!l4PhoneChat?.ownPill}, during=${JSON.stringify(l4Check)}, afterClip=${afterL4Clip}, restored=${!!afterL4?.ownPill}`);

    // Switch to phone one-pane Rooms list and verify avatars align within 1 px and reuse
    // cached blob: URLs across fast room enter/leave cycles.
    await scrollToTargetRooms(false);
    await sleep(150);
    const phoneRooms = await readAvatars();
    const phoneRoomAvatar = phoneRooms.items.find((c) => c.classes.includes("mr-avatar-room") && closeRect(c.rect, phoneRooms.roomTile));
    const blobsAfterPhoneRooms = await avPage.eval("window.__avBlobState.created.length");
    if (phoneRooms?.roomTile) {
      await avPage.tap(phoneRooms.roomTile.right + 20, (phoneRooms.roomTile.top + phoneRooms.roomTile.bottom) / 2, 30);
      await sleep(80);
      await avPage.key("1", "Digit1", 49, 1);
      await sleep(150);
    }
    const phoneRoomsAfterTrip = await readAvatars();
    const phoneRoomAfterTrip = phoneRoomsAfterTrip.items.find((c) => c.classes.includes("mr-avatar-room") && closeRect(c.rect, phoneRoomsAfterTrip.roomTile));
    const blobsAfterTrip = await avPage.eval("window.__avBlobState.created.length");
    await avPage.screenshot("14-avatars-phone-rooms.png");
    ok("avatars: phone one-pane Rooms list aligns within 1 px and reuses cached blob: URLs on fast enter/leave",
      phoneRooms.legacyCanvasCount === 0 && phoneRoomsAfterTrip.legacyCanvasCount === 0 &&
        phoneRooms.count >= 2 && validBlobImg(phoneRoomAvatar) && closeRect(phoneRoomAvatar.rect, phoneRooms.roomTile) &&
        validBlobImg(phoneRoomAfterTrip) && phoneRoomAfterTrip.src === phoneRoomAvatar.src &&
        phoneRoomAfterTrip.px?.[2] > 180 && blobsAfterTrip === blobsAfterPhoneRooms,
      `count=${phoneRooms.count}, room=${!!phoneRoomAvatar}, sameSrc=${phoneRoomAfterTrip?.src === phoneRoomAvatar?.src}, blobs=${blobsAfterPhoneRooms}->${blobsAfterTrip}`);

    // Restore desktop metrics before oversized-avatar DownscaleAvatar + logout checks.
    await avPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: false });
    await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 1280, height: 800, deviceScaleFactor: 2, mobile: false });
    await sleep(250);

    // Oversized (600x600 > 512) un-thumbnailed avatar fallbacks exercise the full
    // OsRequest::DownscaleAvatar -> AvatarDownscaleQueue (concurrency = 1) ->
    // downscale_avatar_blob -> static 96x96 PNG <img> pipeline end-to-end in Chromium
    // (H1/M3/L5/N1/R3-2). Three distinct 600x600 rooms match the same "Big Av" sidebar filter
    // simultaneously while `window.createImageBitmap` is instrumented with a 60 ms hold
    // (timing-based concurrency check: concurrent downscales on f3a0c4d overlap and report
    // maxConcurrent > 1) and the first 96x96 canvas `toBlob` returns `null` once to exercise
    // `AvatarScaleError::RetryLater` backoff recovery (`R3-2`, `R3-9`).
    const bigAvDefs = [
      { name: "Big Av1", px: [48, 200, 96, 255] },
      { name: "Big Av2", px: [48, 200, 196, 255] },
      { name: "Big Av3", px: [128, 220, 48, 255] },
    ];
    const bigAvIds = [];
    const bigAvMxcs = [];
    for (const def of bigAvDefs) {
      const png = makePng(600, 600, def.px, [240, 240, 48, 255]);
      const mxc = await csUpload(bobToken, `${def.name.replace(/\s+/g, "-")}.png`, png);
      if (mxc) {
        bigAvMxcs.push({ ...def, mxc });
        bigAvIds.push(mxc.split("/").pop());
      }
    }
    let scaledAvOk = false;
    let scaledAvConcOk = false;
    let scaledAvInfo = "setup failed";
    if (bigAvMxcs.length === 3 && bigAvIds.length === 3) {
      await avPage.eval(`(() => {
        const origFetch = window.fetch.bind(window);
        const targets = ${JSON.stringify(bigAvIds)};
        window.fetch = function (input, init) {
          const url = typeof input === "string" ? input : (input && input.url) || "";
          if (url.includes("/thumbnail/") && targets.some((t) => url.includes(t))) {
            return Promise.resolve(new Response("", { status: 404 }));
          }
          return origFetch(input, init);
        };
        window.__avOrigCreateBitmap = window.createImageBitmap.bind(window);
        window.__avOrigToBlob = HTMLCanvasElement.prototype.toBlob;
        window.__avBitmapStats = { active: 0, maxConcurrent: 0, calls: 0, transientFails: 0 };
        HTMLCanvasElement.prototype.toBlob = function (cb, ...rest) {
          if (this.width <= 96 && this.height <= 96 && window.__avBitmapStats.transientFails === 0) {
            window.__avBitmapStats.transientFails++;
            setTimeout(() => cb(null), 0);
            return;
          }
          return window.__avOrigToBlob.call(this, cb, ...rest);
        };
        window.createImageBitmap = function (...args) {
          const st = window.__avBitmapStats;
          st.calls++;
          st.active++;
          if (st.active > st.maxConcurrent) st.maxConcurrent = st.active;
          return window.__avOrigCreateBitmap(...args).then(
            (bmp) => new Promise((resolve) => setTimeout(() => { st.active--; resolve(bmp); }, 60)),
            (err) => { st.active--; throw err; },
          );
        };
        return true;
      })()`);
      let roomsCreated = 0;
      for (const def of bigAvMxcs) {
        const created = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
          name: def.name,
          preset: "private_chat",
          initial_state: [{ type: "m.room.avatar", state_key: "", content: { url: def.mxc } }],
        });
        if (created.json?.room_id) {
          createdRooms.push(created.json.room_id);
          roomsCreated++;
        }
      }
      if (roomsCreated === 3) {
        await avPage.key("k", "KeyK", 75, 2);
        await avPage.type("Big Av");
        const foundScaled = await avPage.waitFor(
          (t) => {
            const body = t.split("\n").slice(2);
            return body.some((l) => l.includes("Big Av1")) &&
              body.some((l) => l.includes("Big Av2")) &&
              body.some((l) => l.includes("Big Av3"));
          },
          "all 3 Big Av rooms in sidebar",
          20000,
        );
        if (foundScaled) {
          for (let i = 0; i < 120 && !scaledAvOk; i++) {
            await sleep(150);
            const probe = await avPage.eval(`(() => {
              const imgs = [...document.querySelectorAll('#avatars .mr-avatar-room img.mr-avatar-img')];
              const out = [];
              for (const img of imgs) {
                if (!img.complete || img.naturalWidth <= 0) continue;
                const c = document.createElement('canvas');
                c.width = img.naturalWidth;
                c.height = img.naturalHeight;
                const ctx = c.getContext('2d');
                ctx.drawImage(img, 0, 0);
                const d = ctx.getImageData(Math.floor(c.width / 2), Math.floor(c.height / 2), 1, 1).data;
                out.push({ nw: img.naturalWidth, nh: img.naturalHeight, px: [d[0], d[1], d[2], d[3]] });
              }
              return out;
            })()`);
            const stats = await avPage.eval("window.__avBitmapStats");
            const matches96 = (probe || []).filter((p) => p.nw === 96 && p.nh === 96 && p.px[1] > 170);
            scaledAvInfo = JSON.stringify({ matches96: matches96.length, stats, probe });
            if (matches96.length >= 3) {
              scaledAvOk = true;
              scaledAvConcOk = !!stats && stats.calls >= 4 && stats.maxConcurrent === 1 && stats.transientFails === 1;
            }
          }
          await avPage.key("Enter", "Enter", 13);
        }
      }
      await avPage.eval(`(() => {
        if (window.__avOrigCreateBitmap) {
          window.createImageBitmap = window.__avOrigCreateBitmap;
          delete window.__avOrigCreateBitmap;
        }
        if (window.__avOrigToBlob) {
          HTMLCanvasElement.prototype.toBlob = window.__avOrigToBlob;
          delete window.__avOrigToBlob;
        }
        return true;
      })()`).catch(() => {});
    }
    ok("avatars: three concurrent 600x600 un-thumbnailed avatars serialize through DownscaleAvatar (maxConcurrent=1) and recover from RetryLater to 96x96 PNG imgs",
      scaledAvOk && scaledAvConcOk, scaledAvInfo);

    // Logout: reload returns to the login screen with ZERO avatar elements left AND every
    // created avatar blob: URL explicitly revoked before reload.
    await avPage.eval("window.__beforeAvLogout = 1");
    await avPage.key("p", "KeyP", 80, 2);
    await avPage.waitText("Command palette");
    await avPage.type("log out");
    await sleep(250);
    await avPage.key("Enter", "Enter", 13);
    await sleep(250);
    await avPage.key("Enter", "Enter", 13);
    await sleep(250);
    await avPage.key("Enter", "Enter", 13);
    let avLoggedOut = false;
    for (let i = 0; i < 300 && !avLoggedOut; i++) {
      await sleep(100);
      avLoggedOut = (await avPage.eval("document.readyState === 'complete' && window.__beforeAvLogout === undefined").catch(() => false)) === true;
    }
    const backToLogin = avLoggedOut && (await avPage.waitText("Log in to Matrix", 60000));
    const avatarsAfterLogout = await avPage.eval("document.getElementById('avatars')?.children.length ?? -1");
    const blobAudit = await avPage.eval(`(() => {
      try {
        const s = JSON.parse(sessionStorage.getItem('mr.smoke.avBlobs') || 'null');
        if (!s) return { ok: false, reason: 'missing' };
        const unrevoked = s.created.filter((u) => !s.revoked.includes(u));
        return { ok: true, created: s.created.length, revoked: s.revoked.length, unrevoked: unrevoked.length };
      } catch (e) {
        return { ok: false, reason: String(e) };
      }
    })()`);
    ok("avatars: logout leaves zero avatar elements behind and revokes every cached blob: URL",
      backToLogin && avatarsAfterLogout === 0 && blobAudit?.ok && blobAudit.created >= 3 && blobAudit.unrevoked === 0,
      `reloaded=${avLoggedOut}, login=${backToLogin}, els=${avatarsAfterLogout}, blobs=${JSON.stringify(blobAudit)}`);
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
      if (dirRoomId) {
        await cs("PUT", `/_matrix/client/v3/directory/list/room/${encodeURIComponent(dirRoomId)}`, bobToken, { visibility: "private" }).catch(() => {});
      }
      if (l4Alias) {
        await cs("DELETE", `/_matrix/client/v3/directory/room/${encodeURIComponent(l4Alias)}`, bobToken).catch(() => {});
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

// --- 5a-3. Browser createImageBitmap decode + header guard (Step 6): live homeserver ---

if (sessionUrl && part("decode")) {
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
  const makePng = (w, h, fill, border = fill) => {
    const raw = Buffer.alloc((w * 4 + 1) * h);
    for (let y = 0; y < h; y++) {
      const row = y * (w * 4 + 1);
      raw[row] = 0;
      for (let x = 0; x < w; x++) {
        const edge = x < 4 || y < 4 || x >= w - 4 || y >= h - 4;
        const [r, g, b, a] = edge ? border : fill;
        const p = row + 1 + x * 4;
        raw[p] = r; raw[p + 1] = g; raw[p + 2] = b; raw[p + 3] = a;
      }
    }
    const ihdr = Buffer.alloc(13);
    ihdr.writeUInt32BE(w, 0);
    ihdr.writeUInt32BE(h, 4);
    ihdr[8] = 8; ihdr[9] = 6;
    return Buffer.concat([
      Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
      pngChunk("IHDR", ihdr),
      pngChunk("IDAT", deflateSync(raw)),
      pngChunk("IEND", Buffer.alloc(0)),
    ]);
  };
  const makeBombPng = (w, h) => {
    const ihdr = Buffer.alloc(13);
    ihdr.writeUInt32BE(w, 0);
    ihdr.writeUInt32BE(h, 4);
    ihdr[8] = 8; ihdr[9] = 6;
    return Buffer.concat([
      Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
      pngChunk("IHDR", ihdr),
      pngChunk("IDAT", deflateSync(Buffer.from([0, 0, 0, 0, 0]))),
      pngChunk("IEND", Buffer.alloc(0)),
    ]);
  };
  const makeBombJpeg = (w, h) => Buffer.from([
    0xff, 0xd8, 0xff, 0xc0, 0x00, 0x0b, 0x08,
    (h >> 8) & 0xff, h & 0xff, (w >> 8) & 0xff, w & 0xff,
    0x01, 0x01, 0x11, 0x00, 0xff, 0xd9,
  ]);
  const makeGif = (w, h, [r, g, b]) => {
    // Valid GIF89a with 2-color table and uncompressed 3-bit LZW codes (clear=4, pix=1, eoi=5).
    const hdr = Buffer.alloc(19);
    hdr.write("GIF89a", 0, "ascii");
    hdr.writeUInt16LE(w, 6);
    hdr.writeUInt16LE(h, 8);
    hdr[10] = 0x80; // global color table, 2 entries
    hdr[13] = 0; hdr[14] = 0; hdr[15] = 0;
    hdr[16] = r; hdr[17] = g; hdr[18] = b;
    const imgDesc = Buffer.alloc(11);
    imgDesc[0] = 0x2c;
    imgDesc.writeUInt16LE(w, 5);
    imgDesc.writeUInt16LE(h, 7);
    imgDesc[10] = 0x02; // LZW minimum code size = 2 (codes are 3 bits until clear)
    // Pack 3-bit codes into bytes: start with clear(4), emit pixels (1) with periodic clear(4) every 3 pixels, end with eoi(5).
    let bitBuf = 0;
    let bitCnt = 0;
    const stream = [];
    const emit = (code) => {
      bitBuf |= (code & 0x7) << bitCnt;
      bitCnt += 3;
      while (bitCnt >= 8) {
        stream.push(bitBuf & 0xff);
        bitBuf >>= 8;
        bitCnt -= 8;
      }
    };
    emit(4);
    for (let i = 0; i < w * h; i++) {
      emit(1);
      // After clear(4), code 6 is added on pixel 2 and code 7 on pixel 3, which bumps LZW
      // width from 3 bits to 4 bits; clear after every 2 pixels so codes stay 3-bit.
      if ((i + 1) % 2 === 0) emit(4);
    }
    emit(5);
    if (bitCnt > 0) stream.push(bitBuf & 0xff);
    const subBlocks = [];
    for (let off = 0; off < stream.length; off += 255) {
      const slice = stream.slice(off, off + 255);
      subBlocks.push(Buffer.from([slice.length]), Buffer.from(slice));
    }
    return Buffer.concat([hdr, imgDesc, ...subBlocks, Buffer.from([0x00, 0x3b])]);
  };
  const b64url = (buf) => buf.toString("base64").replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  const b64std = (buf) => buf.toString("base64").replace(/=+$/, "");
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
      initial_device_display_name: "smoke decode setup",
    });
    if (r.json?.access_token) secret(r.json.access_token);
    if (r.json?.device_id) secrets.push(r.json.device_id);
    return r.json;
  };
  const csUploadEncrypted = async (token, name, plain) => {
    const keyBytes = randomBytes(32);
    const ivBytes = Buffer.concat([randomBytes(8), Buffer.alloc(8)]);
    const cipher = createCipheriv("aes-256-ctr", keyBytes, ivBytes);
    const ciphertext = Buffer.concat([cipher.update(plain), cipher.final()]);
    const sha256 = createHash("sha256").update(ciphertext).digest();
    const r = await cs(
      "POST",
      `/_matrix/media/v3/upload?filename=${encodeURIComponent(name)}`,
      token,
      ciphertext,
      "application/octet-stream",
    );
    return {
      url: r.json?.content_uri,
      key: { kty: "oct", key_ops: ["encrypt", "decrypt"], alg: "A256CTR", k: b64url(keyBytes), ext: true },
      iv: b64std(ivBytes),
      hashes: { sha256: b64std(sha256) },
      v: "v2",
    };
  };
  const csUploadPlain = async (token, name, bytes, mime) => {
    const r = await cs(
      "POST",
      `/_matrix/media/v3/upload?filename=${encodeURIComponent(name)}`,
      token,
      bytes,
      mime,
    );
    return r.json?.content_uri ?? null;
  };

  let bobAuth = null;
  const createdRooms = [];
  const decPage = await Page.open("decode", sessionUrl, 1280, 800, "dark");

  try {
    // Generate real JPEG (240x80, left=red right=blue) and WebP (100x60) via Chromium's canvas.
    const encodedFixtures = await decPage.eval(`(async () => {
      const toBytes = (canvas, mime) => new Promise((resolve) => {
        canvas.toBlob(async (blob) => {
          const buf = new Uint8Array(await blob.arrayBuffer());
          let bin = "";
          for (let i = 0; i < buf.length; i++) bin += String.fromCharCode(buf[i]);
          resolve(btoa(bin));
        }, mime, 0.95);
      });
      const jc = document.createElement("canvas");
      jc.width = 240; jc.height = 80;
      const jctx = jc.getContext("2d");
      jctx.fillStyle = "rgb(230, 30, 30)";
      jctx.fillRect(0, 0, 120, 80);
      jctx.fillStyle = "rgb(30, 60, 230)";
      jctx.fillRect(120, 0, 120, 80);
      const jpgB64 = await toBytes(jc, "image/jpeg");
      jc.width = 0; jc.height = 0;

      const wc = document.createElement("canvas");
      wc.width = 100; wc.height = 60;
      const wctx = wc.getContext("2d");
      wctx.fillStyle = "rgb(40, 200, 120)";
      wctx.fillRect(0, 0, 100, 60);
      const webpB64 = await toBytes(wc, "image/webp");
      wc.width = 0; wc.height = 0;
      return { jpgB64, webpB64 };
    })()`);
    const rawJpg = Buffer.from(encodedFixtures.jpgB64, "base64");
    const exifApp1 = Buffer.from([
      0xff, 0xe1, 0x00, 0x22,
      0x45, 0x78, 0x69, 0x66, 0x00, 0x00,
      0x4d, 0x4d, 0x00, 0x2a,
      0x00, 0x00, 0x00, 0x08,
      0x00, 0x01,
      0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x06, 0x00, 0x00,
      0x00, 0x00, 0x00, 0x00,
    ]);
    const exifJpg = Buffer.concat([rawJpg.subarray(0, 2), exifApp1, rawJpg.subarray(2)]);
    const webpBuf = Buffer.from(encodedFixtures.webpB64, "base64");
    const pngBuf = makePng(120, 80, [224, 132, 48, 255], [48, 64, 128, 255]);
    const gifBuf = makeGif(120, 80, [180, 90, 220]);
    const bombPng = makeBombPng(30000, 30000);
    const bombJpg = makeBombJpeg(30000, 30000);
    const corruptBuf = Buffer.from("not a real image at all -- corrupt payload");

    bobAuth = await csLogin("bob", "bobpass");
    const bobToken = bobAuth?.access_token;
    const bobId = bobAuth?.user_id;
    if (bobId) secrets.push(bobId);

    // Room 1: Valid PNG (plain), WebP (encrypted), GIF (encrypted).
    const rValid = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Decode Formats Room",
      preset: "private_chat",
    });
    const validRoomId = rValid.json?.room_id;
    if (validRoomId) {
      createdRooms.push(validRoomId);
      const pngMxc = await csUploadPlain(bobToken, "sample.png", pngBuf, "image/png");
      const webpFile = await csUploadEncrypted(bobToken, "sample.webp", webpBuf);
      const gifFile = await csUploadEncrypted(bobToken, "sample.gif", gifBuf);
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(validRoomId)}/send/m.room.message/dec-png`, bobToken, {
        msgtype: "m.image", body: "sample.png", url: pngMxc, info: { mimetype: "image/png", w: 120, h: 80, size: pngBuf.length },
      });
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(validRoomId)}/send/m.room.message/dec-webp`, bobToken, {
        msgtype: "m.image", body: "sample.webp", file: webpFile, info: { mimetype: "image/webp", w: 100, h: 60, size: webpBuf.length },
      });
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(validRoomId)}/send/m.room.message/dec-gif`, bobToken, {
        msgtype: "m.image", body: "sample.gif", file: gifFile, info: { mimetype: "image/gif", w: 120, h: 80, size: gifBuf.length },
      });
    }

    // Room 2: EXIF-rotated JPEG (240x80 raw + Rotate90 -> 80x240 portrait, NO w/h in info).
    const rExif = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Decode EXIF Room",
      preset: "private_chat",
    });
    const exifRoomId = rExif.json?.room_id;
    if (exifRoomId) {
      createdRooms.push(exifRoomId);
      const exifFile = await csUploadEncrypted(bobToken, "exif-portrait.jpg", exifJpg);
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(exifRoomId)}/send/m.room.message/dec-exif`, bobToken, {
        msgtype: "m.image", body: "exif-portrait.jpg", file: exifFile, info: { mimetype: "image/jpeg", size: exifJpg.length },
      });
    }

      // Room 2b: Real Pictures Room (photo + transparent sticker + video thumbnail) for Step 7 checks.
    const rReal = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Real Pictures Room",
      preset: "private_chat",
    });
    const realRoomId = rReal.json?.room_id;
    if (realRoomId) {
      createdRooms.push(realRoomId);
      const photoBuf = makePng(200, 120, [40, 190, 80, 255]);
      const stickerBuf = makePng(120, 80, [0, 0, 0, 0], [220, 40, 200, 255]);
      const videoThumbBuf = makePng(240, 160, [30, 50, 140, 255]);
      const photoMxc = await csUploadPlain(bobToken, "real-photo.png", photoBuf, "image/png");
      const stickerMxc = await csUploadPlain(bobToken, "sticker.png", stickerBuf, "image/png");
      const vthumbMxc = await csUploadPlain(bobToken, "vthumb.png", videoThumbBuf, "image/png");
      const vidMxc = await csUploadPlain(bobToken, "clip.mp4", Buffer.from("fake-mp4-payload"), "video/mp4");
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(realRoomId)}/send/m.room.message/real-photo`, bobToken, {
        msgtype: "m.image", body: "real-photo.png", url: photoMxc, info: { mimetype: "image/png", w: 200, h: 120, size: photoBuf.length },
      });
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(realRoomId)}/send/m.sticker/real-sticker`, bobToken, {
        body: "transparent sticker", url: stickerMxc, info: { mimetype: "image/png", w: 120, h: 80, size: stickerBuf.length },
      });
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(realRoomId)}/send/m.room.message/real-video`, bobToken, {
        msgtype: "m.video",
        body: "clip.mp4",
        url: vidMxc,
        info: {
          mimetype: "video/mp4",
          w: 240,
          h: 160,
          size: 16,
          duration: 5000,
          thumbnail_url: vthumbMxc,
          thumbnail_info: { mimetype: "image/png", w: 240, h: 160, size: videoThumbBuf.length },
        },
      });
    }

    // Room 2c: Viewer Steps Room (first.png, clip.mp4 video, second.png) for timeline + gallery stepping & touch swipe.
    const rSteps = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Viewer Steps Room",
      preset: "private_chat",
    });
    const stepsRoomId = rSteps.json?.room_id;
    if (stepsRoomId) {
      createdRooms.push(stepsRoomId);
      const firstBuf = makePng(200, 120, [210, 80, 60, 255]);
      const secondBuf = makePng(200, 120, [50, 150, 220, 255]);
      const thumbBuf = makePng(160, 100, [40, 180, 90, 255]);
      const firstMxc = await csUploadPlain(bobToken, "first.png", firstBuf, "image/png");
      const secondMxc = await csUploadPlain(bobToken, "second.png", secondBuf, "image/png");
      const thumbMxc = await csUploadPlain(bobToken, "thumb.png", thumbBuf, "image/png");
      const vidMxc = await csUploadPlain(bobToken, "between.mp4", Buffer.from("fake-mp4-steps"), "video/mp4");
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(stepsRoomId)}/send/m.room.message/step-first`, bobToken, {
        msgtype: "m.image", body: "first.png", url: firstMxc, info: { mimetype: "image/png", w: 200, h: 120, size: firstBuf.length },
      });
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(stepsRoomId)}/send/m.room.message/step-video`, bobToken, {
        msgtype: "m.video",
        body: "between.mp4",
        url: vidMxc,
        info: {
          mimetype: "video/mp4",
          w: 160,
          h: 100,
          size: 14,
          duration: 3000,
          thumbnail_url: thumbMxc,
          thumbnail_info: { mimetype: "image/png", w: 160, h: 100, size: thumbBuf.length },
        },
      });
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(stepsRoomId)}/send/m.room.message/step-second`, bobToken, {
        msgtype: "m.image", body: "second.png", url: secondMxc, info: { mimetype: "image/png", w: 200, h: 120, size: secondBuf.length },
      });
    }

    // Room 3: Corrupt bytes, 30000x30000 PNG, 30000x30000 JPEG.
    const rRefuse = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Decode Refusal Room",
      preset: "private_chat",
    });
    const refuseRoomId = rRefuse.json?.room_id;
    if (refuseRoomId) {
      createdRooms.push(refuseRoomId);
      const bombPngFile = await csUploadEncrypted(bobToken, "bomb.png", bombPng);
      const bombJpgFile = await csUploadEncrypted(bobToken, "bomb.jpg", bombJpg);
      const corruptFile = await csUploadEncrypted(bobToken, "corrupt.png", corruptBuf);
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(refuseRoomId)}/send/m.room.message/dec-bomb-png`, bobToken, {
        msgtype: "m.image", body: "bomb.png", file: bombPngFile, info: { mimetype: "image/png", size: bombPng.length },
      });
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(refuseRoomId)}/send/m.room.message/dec-bomb-jpg`, bobToken, {
        msgtype: "m.image", body: "bomb.jpg", file: bombJpgFile, info: { mimetype: "image/jpeg", size: bombJpg.length },
      });
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(refuseRoomId)}/send/m.room.message/dec-corrupt`, bobToken, {
        msgtype: "m.image", body: "corrupt.png", file: corruptFile, info: { mimetype: "image/png", size: corruptBuf.length },
      });
    }

    // Room 4: 50 distinct encrypted PNGs to verify bounded wasm linear memory growth.
    const rFifty = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Decode 50 Room",
      preset: "private_chat",
    });
    const fiftyRoomId = rFifty.json?.room_id;
    if (fiftyRoomId) {
      createdRooms.push(fiftyRoomId);
      for (let i = 0; i < 50; i++) {
        const img = makePng(120, 80, [(i * 5) % 255, (i * 11 + 40) % 255, (i * 17 + 80) % 255, 255]);
        const name = `batch-${String(i).padStart(2, "0")}.png`;
        const file = await csUploadEncrypted(bobToken, name, img);
        await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(fiftyRoomId)}/send/m.room.message/dec-50-${i}`, bobToken, {
          msgtype: "m.image", body: name, file, info: { mimetype: "image/png", w: 120, h: 80, size: img.length },
        });
      }
    }

    // Log in as bob.
    await decPage.waitText("Log in to Matrix", 60000);
    await decPage.clearField();
    await decPage.type(homeserver);
    await decPage.key("Tab", "Tab", 9);
    await decPage.type("bob");
    await decPage.key("Tab", "Tab", 9);
    await decPage.type("bobpass");
    await decPage.key("Enter", "Enter", 13);
    // What bob's account puts over everything by itself (OFFERS) goes away first,
    // or it takes the keys meant for the room.
    const syncedDec = await decPage.waitFor(
      (t) => isSyncedScreen(t, false),
      "synced session for browser decode",
      60000,
    ) && (await afterLogin(decPage, "bob"));
    const decSess = await decPage.eval(`(() => {
      let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
      return { r, p: localStorage.getItem('mr.passphrase') };
    })()`);
    if (decSess?.r) {
      secret(decSess.r.store, decSess.r.tokens?.access, decSess.r.tokens?.refresh);
      secrets.push(decSess.r.user, decSess.r.device);
    }
    if (decSess?.p) secret(decSess.p);

    const openRoomByQuickJump = async (roomName, filterToken) => {
      const currentTop = (await decPage.text()).split("\n")[0] || "";
      if (currentTop.includes(`#${roomName}`)) return true;
      await decPage.key("k", "KeyK", 75, 2); // Ctrl-K Find a room (clears filter + focuses sidebar)
      await decPage.type(filterToken);
      const tokenLower = filterToken.toLowerCase();
      await decPage.waitFor(
        (t) => {
          const lines = t.split("\n");
          const filterLine = (lines[1] || "").slice(0, 24).toLowerCase();
          const hasRoom = lines.slice(3).some((l) => l.slice(0, 24).toLowerCase().includes(tokenLower));
          return filterLine.includes(tokenLower) && hasRoom;
        },
        `filtered room ${filterToken}`,
        10000,
      );
      await decPage.key("Enter", "Enter", 13);
      const opened = await decPage.waitFor(
        (t) => t.split("\n")[0].includes(`#${roomName}`),
        `opened ${roomName}`,
        15000,
      );
      await decPage.key("k", "KeyK", 75, 2);
      await decPage.key("Escape", "Escape", 27);
      return opened;
    };

    const scanHalfblocks = () => decPage.eval(`(() => {
      const g = ${GRID};
      if (!g) return { count: 0 };
      let count = 0;
      for (const row of g.children) {
        for (const s of row.children) {
          const t = s.textContent || '';
          if (t === '▀' || t === '▄') count++;
        }
      }
      return { count };
    })()`);

    const scanPictures = () => decPage.eval(`(() => {
      const box = document.getElementById("avatars");
      if (!box) return { count: 0, inlineCount: 0, viewerCount: 0, items: [], halfblocks: 0, viewerClass: false };
      const g = ${GRID};
      let halfblocks = 0;
      if (g) {
        for (const row of g.children) {
          for (const s of row.children) {
            const t = s.textContent || "";
            if (t === "▀" || t === "▄") halfblocks++;
          }
        }
      }
      const canvases = [...box.querySelectorAll("canvas.mr-picture")];
      const items = canvases.map((c) => {
        const st = c.style;
        const rect = c.getBoundingClientRect();
        const cw = c.width;
        const ch = c.height;
        let topPx = null, midPx = null, botPx = null, edgePx = null, playCornerDiff = false;
        let gridNonSpace = 0;
        if (cw > 0 && ch > 0) {
          const ctx = c.getContext("2d");
          if (ctx) {
            topPx = [...ctx.getImageData(Math.floor(cw / 2), Math.max(0, Math.floor(ch * 0.15)), 1, 1).data];
            midPx = [...ctx.getImageData(Math.floor(cw / 2), Math.floor(ch / 2), 1, 1).data];
            botPx = [...ctx.getImageData(Math.floor(cw / 2), Math.min(ch - 1, Math.floor(ch * 0.85)), 1, 1).data];
            edgePx = [...ctx.getImageData(1, Math.floor(ch / 2), 1, 1).data];
            // Sample bottom-left play-mark pill region vs top-left interior.
            const tl = [...ctx.getImageData(Math.floor(cw * 0.5), Math.floor(ch * 0.3), 1, 1).data];
            for (let py = Math.max(0, ch - Math.max(8, Math.floor(ch * 0.2))); py < ch; py += 2) {
              for (let px = 0; px < Math.min(cw, Math.max(18, Math.floor(cw * 0.35))); px += 2) {
                const d = ctx.getImageData(px, py, 1, 1).data;
                if (Math.abs(d[0] - tl[0]) + Math.abs(d[1] - tl[1]) + Math.abs(d[2] - tl[2]) > 40) {
                  playCornerDiff = true;
                  break;
                }
              }
              if (playCornerDiff) break;
            }
          }
        }
        const ax = parseInt(st.getPropertyValue("--mr-av-x") || "0", 10);
        const ay = parseInt(st.getPropertyValue("--mr-av-y") || "0", 10);
        const aw = parseInt(st.getPropertyValue("--mr-av-w") || "0", 10);
        const ah = parseInt(st.getPropertyValue("--mr-av-h") || "0", 10);
        if (g && aw > 0 && ah > 0) {
          for (let r = ay; r < ay + ah; r++) {
            const row = g.children[r];
            if (!row) continue;
            for (let col = ax; col < ax + aw; col++) {
              const span = row.children[col];
              if (span && (span.textContent || " ") !== " ") gridNonSpace++;
            }
          }
        }
        return {
          isViewer: c.classList.contains("mr-picture-viewer"),
          hasInlineStyle: c.hasAttribute("style"),
          x: ax, y: ay, w: aw, h: ah,
          bw: cw, bh: ch,
          rectW: +rect.width.toFixed(1), rectH: +rect.height.toFixed(1),
          topPx, midPx, botPx, edgePx, playCornerDiff, gridNonSpace,
        };
      });
      return {
        count: items.length,
        inlineCount: items.filter((i) => !i.isViewer).length,
        viewerCount: items.filter((i) => i.isViewer).length,
        items,
        halfblocks,
        viewerClass: document.getElementById("term")?.classList.contains("mr-viewer-open") ?? false,
      };
    })()`);

    // 1. Decode Formats Room: PNG, WebP, GIF all render as real <canvas class="mr-picture"> with zero half-blocks.
    const openedFormats = await openRoomByQuickJump("Decode Formats Room", "formats");
    let formatsReady = false;
    let formatsSnap = null;
    let lastFormatsTxt = "";
    for (let i = 0; i < 120; i++) {
      lastFormatsTxt = await decPage.text();
      formatsSnap = await scanPictures();
      if (
        !lastFormatsTxt.includes("An event this app cannot read") &&
        !lastFormatsTxt.includes("sample.png") &&
        !lastFormatsTxt.includes("sample.webp") &&
        !lastFormatsTxt.includes("sample.gif") &&
        formatsSnap.inlineCount === 3 &&
        formatsSnap.halfblocks === 0 &&
        formatsSnap.items.every((it) => it.bw > 0 && it.bh > 0 && it.midPx?.[3] === 255 && it.gridNonSpace === 0)
      ) {
        formatsReady = true;
        break;
      }
      await sleep(100);
    }
    ok("decode: PNG, WebP, and GIF decode via createImageBitmap and render real <canvas class=\"mr-picture\"> (zero half-blocks)",
      syncedDec && openedFormats && formatsReady,
      `canvases=${formatsSnap?.inlineCount ?? 0}, halfblocks=${formatsSnap?.halfblocks ?? -1}${formatsReady ? "" : " text=" + JSON.stringify(lastFormatsTxt)}`);

    // 2. Decode EXIF Room: 240x80 JPEG + Rotate90 renders as 80x240 portrait <canvas> (top red, bottom blue) + viewer canvas + Download original + tap-to-close.
    if (downloadsDir) {
      await send("Browser.setDownloadBehavior", {
        behavior: "allow",
        browserContextId: decPage.browserContextId,
        downloadPath: downloadsDir,
        eventsEnabled: true,
      });
    }
    const openedExif = await openRoomByQuickJump("Decode EXIF Room", "exif");
    let exifReady = false;
    let exifSnap = null;
    for (let i = 0; i < 120; i++) {
      const txt = await decPage.text();
      exifSnap = await scanPictures();
      if (!txt.includes("exif-portrait.jpg") && exifSnap.inlineCount === 1 && exifSnap.items[0].bw > 0) {
        exifReady = true;
        break;
      }
      await sleep(100);
    }
    const exifItem = exifSnap?.items?.[0];
    const exifPortraitShape = !!exifItem && exifItem.w <= 10 && exifItem.h >= 10 && exifItem.rectH > exifItem.rectW;
    const exifTopRedBotBlue = !!exifItem?.topPx && !!exifItem?.botPx &&
      exifItem.topPx[0] > 170 && exifItem.topPx[2] < 80 &&
      exifItem.botPx[2] > 170 && exifItem.botPx[0] < 80;
    // Open viewer on the EXIF picture using timeline Up + o.
    await decPage.key("2", "Digit2", 50, 1); // Alt-2 focus timeline
    await sleep(100);
    await decPage.key("ArrowUp", "ArrowUp", 38);
    await sleep(100);
    await decPage.key("o", "KeyO", 79);
    const exifViewerTitle = await decPage.waitText("exif-portrait.jpg · 80×240", 10000);
    let viewerCanvasSnap = null;
    for (let i = 0; i < 80; i++) {
      viewerCanvasSnap = await scanPictures();
      if (viewerCanvasSnap.viewerCount === 1 && viewerCanvasSnap.inlineCount === 0 && viewerCanvasSnap.viewerClass) {
        break;
      }
      await sleep(100);
    }
    // Fix 2 (Report B): while picture viewer is open, #term keeps touch-action: none (NEVER
    // browser page pinch-zoom), two-finger pinch zooms ONLY canvas.mr-picture-viewer (data-zoom
    // > 1.5) with visualViewport.scale === 1, and --mr-font-size stays unchanged.
    const viewerTouchAction = await decPage.eval(`getComputedStyle(document.getElementById("term")).touchAction`);
    const viewerFontBefore = await decPage.eval(`getComputedStyle(document.documentElement).getPropertyValue("--mr-font-size").trim()`);
    const gViewer = await decPage.geometry();
    const vcx = gViewer.term.left + gViewer.columns * gViewer.cellW * 0.5;
    const vcy = gViewer.term.top + gViewer.rows * gViewer.cellH * 0.5;
    await decPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 2 });
    await decPage.pinch(vcx, vcy, 40, 120, 6);
    await sleep(150);
    const zoomedState = await decPage.eval(`(() => {
      const c = document.querySelector("#avatars canvas.mr-picture-viewer");
      return {
        zoom: parseFloat(c?.getAttribute("data-zoom") ?? "0"),
        vvScale: window.visualViewport?.scale ?? 1,
        cls: document.getElementById("term")?.className ?? "",
      };
    })()`);
    const viewerFontAfter = await decPage.eval(`getComputedStyle(document.documentElement).getPropertyValue("--mr-font-size").trim()`);
    ok("decode: picture viewer keeps touch-action: none, pinch zooms picture canvas (data-zoom > 1.5), and leaves visualViewport.scale === 1 & --mr-font-size unchanged",
      viewerCanvasSnap?.viewerClass === true && viewerTouchAction === "none" &&
      zoomedState.zoom > 1.5 && Math.abs(zoomedState.vvScale - 1.0) < 0.01 &&
      !zoomedState.cls.includes("mr-page-zoomed") &&
      viewerFontBefore === "15px" && viewerFontAfter === viewerFontBefore,
      `viewerClass=${viewerCanvasSnap?.viewerClass} touchAction=${viewerTouchAction} dataZoom=${zoomedState.zoom} vvScale=${zoomedState.vvScale} font=${viewerFontBefore}->${viewerFontAfter}`);

    // Task 195 item 2: Ctrl-P (palette) and F1 (help) open over the zoomed viewer, hide the
    // canvas while covered, and preserve exact data-zoom when closed with Esc.
    await decPage.key("p", "KeyP", 80, 2);
    const palOverViewer = await decPage.waitText("Command palette", 5000);
    const hiddenUnderPal = (await scanPictures()).viewerCount === 0;
    await decPage.key("Escape", "Escape", 27);
    const palClosed = await decPage.waitGone("Command palette", 5000);
    await sleep(100);
    const zoomAfterPal = await decPage.eval(`parseFloat(document.querySelector("#avatars canvas.mr-picture-viewer")?.getAttribute("data-zoom") ?? "0")`);
    await decPage.key("F1", "F1", 112);
    const helpOverViewer = await decPage.waitText("This help", 5000);
    const hiddenUnderHelp = (await scanPictures()).viewerCount === 0;
    await decPage.key("Escape", "Escape", 27);
    const helpClosed = await decPage.waitGone("This help", 5000);
    await sleep(100);
    const zoomAfterHelp = await decPage.eval(`parseFloat(document.querySelector("#avatars canvas.mr-picture-viewer")?.getAttribute("data-zoom") ?? "0")`);
    ok("decode (Task 195): Ctrl-P palette and F1 help open over zoomed viewer, hide canvas while covered, and restore exact zoom on Esc",
      palOverViewer && hiddenUnderPal && palClosed && Math.abs(zoomAfterPal - zoomedState.zoom) < 0.01 &&
      helpOverViewer && hiddenUnderHelp && helpClosed && Math.abs(zoomAfterHelp - zoomedState.zoom) < 0.01,
      `pal=${palOverViewer}/${hiddenUnderPal}/${palClosed} z=${zoomedState.zoom}->${zoomAfterPal}, help=${helpOverViewer}/${hiddenUnderHelp}/${helpClosed} z->${zoomAfterHelp}`);

    // Touch tap on " Download original " triggers browser download with exact original bytes while keeping viewer open.
    const dlBtnPt = await decPage.find("Download original");
    let viewerDlBegin = null;
    let viewerDlDone = null;
    if (dlBtnPt) {
      const willBeginP = waitEvent("Browser.downloadWillBegin", () => true, 30000);
      const completedP = downloadsDir
        ? waitEvent("Browser.downloadProgress", (d) => d.params.state === "completed" || d.params.state === "canceled", 30000)
        : Promise.resolve(null);
      await decPage.tap(dlBtnPt[0], dlBtnPt[1], 1);
      viewerDlBegin = await willBeginP;
      viewerDlDone = await completedP;
    }
    const viewerStillOpenAfterDl = (await decPage.text()).includes("exif-portrait.jpg · 80×240") &&
      (await scanPictures()).viewerCount === 1;
    const viewerSavedBytes = downloadsDir && viewerDlBegin?.suggestedFilename
      ? (() => {
          const p = join(downloadsDir, viewerDlBegin.suggestedFilename);
          return existsSync(p) ? readFileSync(p) : null;
        })()
      : null;
    const viewerBytesMatch = !downloadsDir || (viewerSavedBytes !== null && viewerSavedBytes.equals(exifJpg));
    ok("decode: tapping \"Download original\" in picture viewer downloads exact original bytes and keeps viewer open",
      !!dlBtnPt && viewerDlBegin?.suggestedFilename === "exif-portrait.jpg" &&
      (!downloadsDir || viewerDlDone?.state === "completed") && viewerBytesMatch && viewerStillOpenAfterDl,
      `btn=${!!dlBtnPt}, name=${viewerDlBegin?.suggestedFilename ?? "-"}, bytes=${viewerSavedBytes?.length ?? 0}/${exifJpg.length}, open=${viewerStillOpenAfterDl}`);

    // Touch tap the viewer backdrop directly over the viewer canvas -> closes viewer & destroys viewer canvas,
    // leaving visualViewport.scale === 1 and grid taps working immediately.
    const vc = viewerCanvasSnap?.items?.[0];
    if (vc) {
      const tapPt = await decPage.eval(`(() => {
        const c = document.querySelector("#avatars canvas.mr-picture-viewer");
        if (!c) return null;
        const r = c.getBoundingClientRect();
        return [r.left + r.width / 2, r.top + r.height / 2];
      })()`);
      if (tapPt) {
        await decPage.tap(tapPt[0], tapPt[1], 2);
      }
    }
    const viewerClosed = await decPage.waitGone("exif-portrait.jpg · 80×240");
    await sleep(100);
    const vvAfterViewerClose = await decPage.eval(`window.visualViewport?.scale ?? 1`);
    const afterCloseSnap = await scanPictures();
    // Touch tap on the chat grid still works after viewer pinch + download + backdrop tap.
    const formatsRoomPt = await decPage.find("Decode Formats", 0, 26);
    if (formatsRoomPt) {
      await decPage.tap(formatsRoomPt[0], formatsRoomPt[1], 3);
    }
    const tappedGridAfterViewer = !!formatsRoomPt && (await decPage.waitFor(
      (t) => t.split("\n")[0].includes("#Decode Formats Room"),
      "tapped Decode Formats Room after viewer",
      5000,
    ));
    await decPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: false });
    ok("decode: EXIF Rotate90 JPEG renders oriented portrait <canvas> (80x240, top red, bottom blue) and viewer opens/closes on tap",
      openedExif && exifReady && exifPortraitShape && exifTopRedBotBlue && exifViewerTitle &&
      viewerCanvasSnap?.viewerCount === 1 && viewerCanvasSnap?.viewerClass &&
      viewerClosed && Math.abs(vvAfterViewerClose - 1.0) < 0.01 &&
      afterCloseSnap.viewerCount === 0 && !afterCloseSnap.viewerClass && tappedGridAfterViewer,
      `box=${exifItem?.w}x${exifItem?.h} top=${exifItem?.topPx} bot=${exifItem?.botPx} viewer=${viewerCanvasSnap?.viewerCount} closed=${viewerClosed} vv=${vvAfterViewerClose} gridTap=${tappedGridAfterViewer}`);

    // 2b. Real Pictures Room: photo, transparent sticker (zero grid half-blocks/text underneath), video play mark, scroll clip, and popup occlusion.
    const openedReal = await openRoomByQuickJump("Real Pictures Room", "real pictures");
    let realReady = false;
    let realSnap = null;
    for (let i = 0; i < 120; i++) {
      const txt = await decPage.text();
      realSnap = await scanPictures();
      if (
        !txt.includes("real-photo.png") &&
        !txt.includes("transparent sticker") &&
        realSnap.inlineCount === 3 &&
        realSnap.halfblocks === 0 &&
        realSnap.items.every((it) => it.bw > 0 && it.gridNonSpace === 0)
      ) {
        realReady = true;
        break;
      }
      await sleep(100);
    }
    // Sticker is 120x80 (~14x5 cells, transparent center alpha=0, opaque magenta edge alpha=255, zero grid glyphs underneath).
    const stickerCanvas = realSnap?.items?.find((it) => it.midPx?.[3] === 0 && it.edgePx?.[3] === 255);
    // Video is 240x160 with playCornerDiff true (play badge drawn in canvas).
    const videoCanvas = realSnap?.items?.find((it) => it.playCornerDiff && it.midPx?.[2] > 100);
    // Scroll slightly so a picture is clipped partially out of view (height shrinks cleanly).
    await decPage.size(1280, 420);
    await sleep(150);
    const smallSnap = await scanPictures();
    const gReal = await decPage.geometry();
    const wheelX = gReal.term.left + gReal.columns * gReal.cellW * 0.7;
    const wheelY = gReal.term.top + gReal.rows * gReal.cellH * 0.4;
    await decPage.cmd("Input.dispatchMouseEvent", { type: "mouseWheel", x: wheelX, y: wheelY, deltaX: 0, deltaY: -120 });
    await sleep(150);
    const clippedSnap = await scanPictures();
    const clippedOk = clippedSnap.inlineCount >= 1 &&
      (clippedSnap.items.some((it) => it.h < smallSnap.items[0]?.h || it.y !== smallSnap.items[0]?.y) || clippedSnap.items.length !== smallSnap.items.length);
    await decPage.size(1280, 800);
    await sleep(150);
    // Open Command Palette (Ctrl-P) over the pictures -> all canvases must occlude (count === 0), never float over popup.
    await decPage.key("p", "KeyP", 80, 2);
    await decPage.waitText("Command palette", 5000);
    await sleep(100);
    const occludedSnap = await scanPictures();
    await decPage.key("Escape", "Escape", 27);
    await decPage.waitGone("Command palette");
    await sleep(100);
    const restoredSnap = await scanPictures();
    ok("realpics: photo, transparent sticker (clean cleared cells), video play mark, clipped scroll, and popup occlusion",
      openedReal && realReady && !!stickerCanvas && !!videoCanvas &&
      clippedOk && occludedSnap.count === 0 && restoredSnap.inlineCount === 3,
      `ready=${realReady} sticker=${!!stickerCanvas} video=${!!videoCanvas} clipped=${clippedOk} occluded=${occludedSnap.count} restored=${restoredSnap.inlineCount}`);

    // Popup clipping check: right-click an inline picture to open the context menu + Quick-React
    // Pill overlapping part of the picture, confirm the `<canvas class="mr-picture-inline">` stays
    // mounted in `#avatars` behind a CSP-clean `clip-path: path(evenodd, ...)`, and confirm closing
    // the menu clears `--mr-avatars-clip` back to `none`.
    const menuTarget = await decPage.eval(`(() => {
      const els = [...document.querySelectorAll('#avatars canvas.mr-picture-inline')];
      els.sort((a, b) => a.getBoundingClientRect().top - b.getBoundingClientRect().top);
      const pick = els[Math.min(1, els.length - 1)] || els[0];
      if (!pick) return null;
      const r = pick.getBoundingClientRect();
      return { x: r.left + Math.min(r.width * 0.65, r.width - 6), y: r.top + Math.min(12, r.height * 0.5) };
    })()`);
    let menuClipCheck = null;
    if (menuTarget) {
      await decPage.cmd("Input.dispatchMouseEvent", { type: "mousePressed", x: menuTarget.x, y: menuTarget.y, button: "right", clickCount: 1 });
      await decPage.cmd("Input.dispatchMouseEvent", { type: "mouseReleased", x: menuTarget.x, y: menuTarget.y, button: "right", clickCount: 1 });
      await decPage.waitFor((t) => t.includes("Reply") && t.includes("Copy"), "context menu over inline picture", 5000);
      await sleep(100);
      menuClipCheck = await decPage.eval(`(() => {
        const box = document.getElementById('avatars');
        const br = box.getBoundingClientRect();
        const clipPath = getComputedStyle(box).clipPath || '';
        const clipVar = box.style.getPropertyValue('--mr-avatars-clip').trim();
        const holes = [...clipPath.matchAll(/M\\s*([\\d.-]+)[,\\s]+([\\d.-]+)\\s*H\\s*([\\d.-]+)\\s*V\\s*([\\d.-]+)\\s*H\\s*[\\d.-]+\\s*Z/gi)]
          .slice(1)
          .map((m) => ({
            left: br.left + Number(m[1]),
            top: br.top + Number(m[2]),
            right: br.left + Number(m[3]),
            bottom: br.top + Number(m[4]),
          }));
        const pics = [...box.querySelectorAll('canvas.mr-picture-inline')];
        const partiallyClipped = pics.some((el) => {
          const r = el.getBoundingClientRect();
          return holes.some((h) => {
            const inter = r.left < h.right - 0.5 && r.right > h.left + 0.5 && r.top < h.bottom - 0.5 && r.bottom > h.top + 0.5;
            const fullyIn = r.left >= h.left - 0.5 && r.right <= h.right + 0.5 && r.top >= h.top - 0.5 && r.bottom <= h.bottom + 0.5;
            return inter && !fullyIn;
          });
        });
        return {
          inlineCount: pics.length,
          clipPath,
          clipVarSet: clipVar.length > 0,
          holeCount: holes.length,
          partiallyClipped,
        };
      })()`);
      await decPage.key("Escape", "Escape", 27);
      await decPage.waitGone("Reply", 5000);
      await sleep(100);
    }
    const afterMenuClip = await decPage.eval(`(() => {
      const box = document.getElementById('avatars');
      return {
        clipPath: getComputedStyle(box).clipPath || '',
        clipVar: box.style.getPropertyValue('--mr-avatars-clip').trim(),
        inlineCount: box.querySelectorAll('canvas.mr-picture-inline').length,
      };
    })()`);
    ok("realpics: context menu clips #avatars with path(evenodd, ...) keeping inline picture mounted and clears on close",
      !!menuClipCheck && menuClipCheck.inlineCount >= 1 &&
      menuClipCheck.clipPath.startsWith("path(") && menuClipCheck.clipPath.includes("evenodd") &&
      menuClipCheck.clipVarSet && menuClipCheck.holeCount >= 1 && menuClipCheck.partiallyClipped &&
      afterMenuClip.clipPath === "none" && afterMenuClip.clipVar === "" && afterMenuClip.inlineCount === 3,
      `open=${JSON.stringify(menuClipCheck)}, closed=${JSON.stringify(afterMenuClip)}`);

    // 2c. Timeline picture viewer (pictures only, Left=older, Right=newer,
    // ‹/› click, 1x touch swipe vs zoomed pan, Esc back to chat) + flipped gallery viewer.
    const openedSteps = await openRoomByQuickJump("Viewer Steps Room", "viewer steps");
    let stepsReady = false;
    for (let i = 0; i < 120; i++) {
      const snap = await scanPictures();
      if (snap.inlineCount === 3 && snap.items.every((it) => it.bw > 0)) {
        stepsReady = true;
        break;
      }
      await sleep(100);
    }
    // Open newest picture (second.png) via Alt-2 -> o: Alt-2 selects the newest message (second.png),
    // and the timeline viewer shows 2/2 (skipping between.mp4!).
    await decPage.key("2", "Digit2", 50, 1);
    await sleep(100);
    await decPage.key("o", "KeyO", 79);
    const tlOpenSecond = await decPage.waitFor(
      (t) => t.includes("2/2 · second.png") && t.includes("Esc close"),
      "timeline viewer on 2/2 second.png",
      10000,
    );
    // Click on-screen `‹` (older) -> skips between.mp4 straight to 1/2 · first.png, then `›` -> 2/2 · second.png!
    const leftArrowPt = await decPage.find("‹");
    if (leftArrowPt) {
      await decPage.click(leftArrowPt[0], leftArrowPt[1]);
    }
    const tlClickOlder = !!leftArrowPt && (await decPage.waitText("1/2 · first.png", 8000));
    const rightArrowPt = await decPage.find("›");
    if (rightArrowPt) {
      await decPage.click(rightArrowPt[0], rightArrowPt[1]);
    }
    const tlClickNewer = !!rightArrowPt && (await decPage.waitText("2/2 · second.png", 8000));
    // ArrowLeft -> older (1/2 · first.png), ArrowRight -> newer (2/2 · second.png).
    await decPage.key("ArrowLeft", "ArrowLeft", 37);
    const tlKeyOlder = await decPage.waitText("1/2 · first.png", 8000);
    await decPage.key("ArrowRight", "ArrowRight", 39);
    const tlKeyNewer = await decPage.waitText("2/2 · second.png", 8000);
    // Touch swipe at 1.0x zoom: swipe right -> older (1/2 · first.png), swipe left -> newer (2/2 · second.png),
    // then swipe right -> older (1/2 · first.png).
    const gStep = await decPage.geometry();
    const scx = gStep.term.left + gStep.columns * gStep.cellW * 0.5;
    const scy = gStep.term.top + gStep.rows * gStep.cellH * 0.5;
    await decPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 2 });
    await decPage.swipeX(scx - 110, scx + 110, scy, 8, 21);
    const tlSwipeOlder = await decPage.waitText("1/2 · first.png", 8000);
    await decPage.swipeX(scx + 110, scx - 110, scy, 8, 22);
    const tlSwipeNewer = await decPage.waitText("2/2 · second.png", 8000);
    await decPage.swipeX(scx - 110, scx + 110, scy, 8, 23);
    const tlSwipeOlder2 = await decPage.waitText("1/2 · first.png", 8000);
    // Wait for first.png viewer canvas to render, then pinch-zoom > 1.5x and drag horizontally:
    // MUST pan without stepping!
    let firstCanvasReady = false;
    for (let i = 0; i < 80; i++) {
      const snap = await scanPictures();
      if (snap.viewerCount === 1) {
        firstCanvasReady = true;
        break;
      }
      await sleep(100);
    }
    let zoomBeforeDrag = 0;
    let zoomAfterDrag = 0;
    let zoomedDragDidNotStep = false;
    let stepResetsZoom = false;
    if (firstCanvasReady) {
      await decPage.pinch(scx, scy, 40, 120, 6);
      await sleep(150);
      zoomBeforeDrag = await decPage.eval(`parseFloat(document.querySelector("#avatars canvas.mr-picture-viewer")?.getAttribute("data-zoom") ?? "0")`);
      await decPage.swipeX(scx + 110, scx - 110, scy, 8, 24);
      await sleep(200);
      const txtAfterZoomDrag = await decPage.text();
      zoomAfterDrag = await decPage.eval(`parseFloat(document.querySelector("#avatars canvas.mr-picture-viewer")?.getAttribute("data-zoom") ?? "0")`);
      zoomedDragDidNotStep = zoomBeforeDrag > 1.5 && zoomAfterDrag > 1.5 && txtAfterZoomDrag.includes("1/2 · first.png");
      // Stepping with ArrowRight while zoomed resets zoom cleanly to 1.0x on the next picture.
      await decPage.key("ArrowRight", "ArrowRight", 39);
      const steppedToSecond = await decPage.waitText("2/2 · second.png", 8000);
      await sleep(150);
      const zoomAfterStep = await decPage.eval(`parseFloat(document.querySelector("#avatars canvas.mr-picture-viewer")?.getAttribute("data-zoom") ?? "0")`);
      stepResetsZoom = steppedToSecond && Math.abs(zoomAfterStep - 1.0) < 0.01;
    }
    await decPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: false });
    // Esc returns straight to chat (NOT Gallery list!).
    await decPage.key("Escape", "Escape", 27);
    const tlEscToChat = await decPage.waitFor(
      (t) => !t.includes("2/2 · second.png") && !t.includes("1/2 · first.png") && t.includes("#Viewer Steps Room") && !t.includes("Media and files —"),
      "Esc from timeline viewer back to chat",
      5000,
    );
    ok("viewer-steps: timeline viewer steps pictures only (‹/› click, Left=older/Right=newer, 1x touch swipe vs zoomed pan, Esc to chat)",
      openedSteps && stepsReady && !!tlOpenSecond && tlClickOlder && tlClickNewer && tlKeyOlder && tlKeyNewer &&
      tlSwipeOlder && tlSwipeNewer && tlSwipeOlder2 && firstCanvasReady && zoomedDragDidNotStep && stepResetsZoom && !!tlEscToChat,
      `open=${!!tlOpenSecond} click=${tlClickOlder}/${tlClickNewer} keys=${tlKeyOlder}/${tlKeyNewer} swipe=${tlSwipeOlder}/${tlSwipeNewer}/${tlSwipeOlder2} zoom=${zoomBeforeDrag}->${zoomAfterDrag} stay=${zoomedDragDidNotStep} reset=${stepResetsZoom} esc=${!!tlEscToChat}`);

    // Gallery viewer in Viewer Steps Room: flipped Left=older / Right=newer (3/3 second -> 2/3 between.mp4 -> 1/3 first -> 2/3 between.mp4, Esc -> list).
    await decPage.key("p", "KeyP", 80, 2);
    await decPage.waitText("Command palette", 5000);
    await decPage.type("media and files");
    await decPage.waitText("Media and files of this room", 5000);
    await decPage.key("Enter", "Enter", 13);
    const galStepsWalked = await decPage.waitFor(
      (t) => t.includes("Media and files —") && t.includes("That is all, back to the room's start"),
      "Viewer Steps gallery walked",
      30000,
    );
    await decPage.key("Enter", "Enter", 13);
    const galTopNewest = await decPage.waitFor(
      (t) => t.includes("3/3 · second.png") && t.includes("Esc back"),
      "gallery viewer on 3/3 second.png",
      8000,
    );
    await decPage.key("ArrowLeft", "ArrowLeft", 37);
    const galLeftVideo = await decPage.waitFor(
      (t) => t.includes("2/3 · between.mp4") && t.includes("Enter play"),
      "gallery viewer Left -> 2/3 between.mp4",
      8000,
    );
    await decPage.key("ArrowLeft", "ArrowLeft", 37);
    const galLeftOldest = await decPage.waitText("1/3 · first.png", 8000);
    await decPage.key("ArrowRight", "ArrowRight", 39);
    const galRightVideo = await decPage.waitText("2/3 · between.mp4", 8000);
    // Gallery viewer 1.0x horizontal touch swipe: swipe right -> older (1/3 first.png), swipe left -> newer (2/3 between.mp4).
    await decPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 2 });
    await decPage.swipeX(scx - 110, scx + 110, scy, 8, 25);
    const galSwipeOlder = await decPage.waitText("1/3 · first.png", 8000);
    await decPage.swipeX(scx + 110, scx - 110, scy, 8, 26);
    const galSwipeNewer = await decPage.waitText("2/3 · between.mp4", 8000);
    await decPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: false });
    await decPage.key("Escape", "Escape", 27);
    const galEscToList = await decPage.waitText("Media and files —", 5000);
    await decPage.key("Escape", "Escape", 27);
    await decPage.waitGone("Media and files —", 5000);
    ok("viewer-steps: gallery viewer flipped direction + 1x touch swipe (Left=older 3/3->2/3->1/3, Right=newer 1/3->2/3, Esc back to gallery list)",
      !!galStepsWalked && !!galTopNewest && !!galLeftVideo && galLeftOldest && galRightVideo && galSwipeOlder && galSwipeNewer && !!galEscToList,
      `walked=${!!galStepsWalked} top=${!!galTopNewest} leftVid=${!!galLeftVideo} oldest=${galLeftOldest} rightVid=${galRightVideo} swipe=${galSwipeOlder}/${galSwipeNewer} esc=${!!galEscToList}`);

    // 3. Decode Refusal Room: 30000x30000 PNG, 30000x30000 JPEG, and corrupt bytes are refused cleanly and Save works.
    if (downloadsDir) {
      await send("Browser.setDownloadBehavior", {
        behavior: "allow",
        browserContextId: decPage.browserContextId,
        downloadPath: downloadsDir,
        eventsEnabled: true,
      });
    }
    const openedRefuse = await openRoomByQuickJump("Decode Refusal Room", "refusal");
    const bombPngRefused = await decPage.waitText("bomb.png — too large to show here", 15000);
    const bombJpgRefused = await decPage.waitText("bomb.jpg — too large to show here", 15000);
    const corruptRefused = await decPage.waitFor(
      (t) => t.includes("corrupt.png — not a picture") || t.includes("corrupt.png — the file is damaged"),
      "corrupt.png refused",
      15000,
    );
    const refuseText = (bombPngRefused && bombJpgRefused && corruptRefused) ? "" : await decPage.text();
    await decPage.key("2", "Digit2", 50, 1);
    await sleep(100);
    await decPage.key("ArrowUp", "ArrowUp", 38);
    await sleep(100);
    const saveDownloadP = waitEvent("Browser.downloadWillBegin", () => true, 15000).catch(() => null);
    await decPage.key("s", "KeyS", 83);
    const saveDownload = await saveDownloadP;
    ok("decode: 30000x30000 PNG/JPEG and corrupt bytes are refused cleanly and Save stays usable",
      openedRefuse && bombPngRefused && bombJpgRefused && corruptRefused && !!saveDownload,
      `opened=${openedRefuse} bombPng=${bombPngRefused} bombJpg=${bombJpgRefused} corrupt=${corruptRefused} download=${saveDownload?.suggestedFilename ?? "none"}${refuseText ? " text=" + JSON.stringify(refuseText) : ""}`);

    // 4. 50 distinct image decodes: verify bounded wasm linear memory growth.
    const readWasmMem = async () => {
      const proto = await decPage.cmd("Runtime.evaluate", {
        expression: "WebAssembly.Memory.prototype",
        returnByValue: false,
      });
      const objs = await decPage.cmd("Runtime.queryObjects", {
        prototypeObjectId: proto.result.objectId,
      });
      const res = await decPage.cmd("Runtime.callFunctionOn", {
        objectId: objs.objects.objectId,
        functionDeclaration: "function() { return this.map((m) => m.buffer.byteLength); }",
        returnByValue: true,
      });
      await decPage.cmd("Runtime.releaseObject", { objectId: proto.result.objectId }).catch(() => {});
      await decPage.cmd("Runtime.releaseObject", { objectId: objs.objects.objectId }).catch(() => {});
      const sizes = res?.result?.value ?? [];
      return sizes.length ? Math.max(...sizes) : 0;
    };

    const memBefore = await readWasmMem();
    const openedFifty = await openRoomByQuickJump("Decode 50 Room", "50 room");
    // Wait for visible newest batch to decode, then PageUp through all 50 images so every
    // single one is requested, header-checked, createImageBitmap-decoded, and sampled.
    const waitNoSpinner = async () => {
      for (let w = 0; w < 80; w++) {
        const txt = await decPage.text();
        if (txt.includes("An event this app cannot read")) return false;
        if (!/[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏] batch-\d+\.png/.test(txt) && !/\bbatch-\d+\.png\b/.test(txt)) {
          const snap = await scanPictures();
          if (snap.inlineCount >= 1 && snap.halfblocks === 0) return true;
        }
        await sleep(100);
      }
      return false;
    };
    let fiftyClean = await waitNoSpinner();
    await decPage.key("2", "Digit2", 50, 1);
    for (let step = 0; step < 18 && fiftyClean; step++) {
      await decPage.key("PageUp", "PageUp", 33);
      await sleep(150);
      if (!(await waitNoSpinner())) {
        fiftyClean = false;
      }
    }
    const memAfter = await readWasmMem();
    const memDelta = memAfter - memBefore;
    // Leave 50-picture room to a room without real pictures -> zero stale <canvas class="mr-picture"> remain.
    const leftFifty = await openRoomByQuickJump("Decode Refusal Room", "refusal");
    await sleep(150);
    const afterLeaveSnap = await scanPictures();
    const hbCheck = await scanHalfblocks();
    ok("decode: 50 distinct image decodes leave wasm linear memory bounded (<= 4 MiB growth) and zero stale canvases after leaving room",
      openedFifty && fiftyClean && leftFifty && afterLeaveSnap.count === 0 && hbCheck.count === 0 && memBefore > 0 && memDelta <= 4 * 1024 * 1024,
      `before=${(memBefore / 1048576).toFixed(2)} MiB after=${(memAfter / 1048576).toFixed(2)} MiB delta=${(memDelta / 1024).toFixed(1)} KiB stale=${afterLeaveSnap.count}`);

    // 5. M1 regression check: a valid-header PNG whose IDAT fails inside createImageBitmap
    // must NOT flip the page into Safari < 17 fallback mode; a subsequent > 12 MP (12.6 MP)
    // encrypted PNG still decodes and displays cleanly as a real <canvas> picture.
    const makeBadIdatPng = (w, h) => {
      const ihdr = Buffer.alloc(13);
      ihdr.writeUInt32BE(w, 0);
      ihdr.writeUInt32BE(h, 4);
      ihdr[8] = 8; ihdr[9] = 6;
      return Buffer.concat([
        Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
        pngChunk("IHDR", ihdr),
        pngChunk("IDAT", Buffer.from([0x00, 0x01, 0x02, 0x03, 0xff, 0xfe])),
        pngChunk("IEND", Buffer.alloc(0)),
      ]);
    };
    const makeSolidGrayPng = (w, h, gray) => {
      const raw = Buffer.alloc((w + 1) * h, gray);
      for (let y = 0; y < h; y++) raw[y * (w + 1)] = 0;
      const ihdr = Buffer.alloc(13);
      ihdr.writeUInt32BE(w, 0);
      ihdr.writeUInt32BE(h, 4);
      ihdr[8] = 8; ihdr[9] = 0; // 8-bit grayscale
      return Buffer.concat([
        Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
        pngChunk("IHDR", ihdr),
        pngChunk("IDAT", deflateSync(raw)),
        pngChunk("IEND", Buffer.alloc(0)),
      ]);
    };
    const rM1 = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Decode M1 Room",
      preset: "private_chat",
    });
    const m1RoomId = rM1.json?.room_id;
    let m1BadFailed = false;
    let m1HugeDecoded = false;
    let m1Note = "setup failed";
    if (m1RoomId) {
      createdRooms.push(m1RoomId);
      const badIdatBuf = makeBadIdatPng(64, 64);
      const badIdatFile = await csUploadEncrypted(bobToken, "bad-idat.png", badIdatBuf);
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(m1RoomId)}/send/m.room.message/dec-m1-bad`, bobToken, {
        msgtype: "m.image", body: "bad-idat.png", file: badIdatFile, info: { mimetype: "image/png", w: 64, h: 64, size: badIdatBuf.length },
      });
      const openedM1 = await openRoomByQuickJump("Decode M1 Room", "m1 room");
      m1BadFailed = openedM1 && (await decPage.waitFor(
        (t) => t.includes("bad-idat.png — could not be loaded") || t.includes("bad-idat.png — the file is damaged"),
        "bad-idat.png decode error",
        15000,
      ));
      const huge13MpBuf = makeSolidGrayPng(4200, 3000, 0x80);
      const huge13MpFile = await csUploadEncrypted(bobToken, "huge-13mp.png", huge13MpBuf);
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(m1RoomId)}/send/m.room.message/dec-m1-huge`, bobToken, {
        msgtype: "m.image", body: "huge-13mp.png", file: huge13MpFile, info: { mimetype: "image/png", w: 4200, h: 3000, size: huge13MpBuf.length },
      });
      for (let w = 0; w < 100 && m1BadFailed && !m1HugeDecoded; w++) {
        await sleep(150);
        const snap = await scanPictures();
        const txt = await decPage.text();
        m1Note = `inline=${snap.inlineCount} tooLarge=${txt.includes("too large to display in this browser")}`;
        if (txt.includes("too large to display in this browser")) break;
        if (snap.inlineCount >= 1) m1HugeDecoded = true;
      }
    }
    ok("decode: undecodable image leaves ImageBitmapOptions resize enabled so a >12 MP photo still decodes (M1)",
      m1BadFailed && m1HugeDecoded,
      `badFailed=${m1BadFailed} hugeDecoded=${m1HugeDecoded} ${m1Note}`);

    // Pinch-to-resize in a persisted logged-in session writes text_size into mr.config and survives reload.
    const gPinch = await decPage.geometry();
    await decPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 2 });
    await decPage.pinch(
      gPinch.term.left + gPinch.columns * gPinch.cellW * 0.5,
      gPinch.term.top + gPinch.rows * gPinch.cellH * 0.5,
      40,
      110,
      8,
    );
    await decPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: false });
    await sleep(200);
    const pinchedFont = await decPage.eval(`getComputedStyle(document.documentElement).getPropertyValue("--mr-font-size").trim()`);
    const storedCfg = await decPage.eval(`localStorage.getItem("mr.config") || ""`);
    await decPage.navigate(sessionUrl);
    await decPage.waitFor(
      (t) => isSyncedScreen(t, false),
      "reloaded session synced",
      15000,
    ) && (await afterStart(decPage, "bob"));
    const reloadedFont = await decPage.eval(`getComputedStyle(document.documentElement).getPropertyValue("--mr-font-size").trim()`);
    const expectedPx = parseInt(pinchedFont, 10);
    ok("pinch-to-resize persists text_size in mr.config and survives reload",
      expectedPx > 15 && storedCfg.includes(`text_size = ${expectedPx}`) && reloadedFont === pinchedFont,
      `pinched=${pinchedFont} stored=${storedCfg.includes(`text_size = ${expectedPx}`)} reloaded=${reloadedFont}`);
  } finally {
    const bobToken = bobAuth?.access_token;
    if (bobToken) {
      for (const roomId of createdRooms) {
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, bobToken, {}).catch(() => {});
      }
      await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
    }
    await decPage.close().catch(() => {});
  }
} else if (part("decode")) {
  info("the browser decode check (part 5a-3) needs a session page URL: skipped");
}

// --- 5a-4. Voice and audio messages play in the page (1.4) ---------------------------
// A small Ogg/Opus voice message (made here: Ogg pages of Opus silence) plays in the
// page's one <audio> element from a Blob URL: readied inside the key that starts it,
// its position advances, Space pauses and resumes, the arrows seek, a click on the
// bottom bar's playback item pauses it, at its end the app resets and the Blob URL is
// revoked, and the lock screen names no one. What the app shows of it: the message's
// mark in the timeline (`▶` idle, `■ 0:03 / 0:12` playing, `paused`) and the monitor
// bar's playback item (`▶ voice 0:03 / 0:12`, `‖ voice …`, gone once it ended); the bar
// has no key hints and says nothing of a sync that is fine (web4-bars). A browser that
// says it cannot play Ogg/Opus (a faked canPlayType) gets the toast and no fetch.

if (sessionUrl && part("playback")) {
  const homeserver = new URL(sessionUrl).origin;
  const oggCrcTable = new Uint32Array(256);
  for (let i = 0; i < 256; i++) {
    let r = i << 24;
    for (let k = 0; k < 8; k++) r = (r & 0x80000000) ? ((r << 1) ^ 0x04c11db7) : (r << 1);
    oggCrcTable[i] = r >>> 0;
  }
  const oggCrc = (buf) => {
    let crc = 0;
    for (const b of buf) crc = ((crc << 8) ^ oggCrcTable[((crc >>> 24) ^ b) & 0xff]) >>> 0;
    return crc >>> 0;
  };
  // One Ogg page of `packets` (flags: 2 first page, 4 last page).
  const oggPage = (packets, granule, seq, flags) => {
    const lacing = [];
    for (const p of packets) {
      let n = p.length;
      while (n >= 255) { lacing.push(255); n -= 255; }
      lacing.push(n);
    }
    const header = Buffer.alloc(27 + lacing.length);
    header.write("OggS", 0, "ascii");
    header[5] = flags;
    header.writeBigUInt64LE(BigInt(granule), 6);
    header.writeUInt32LE(0x6d725261, 14);
    header.writeUInt32LE(seq, 18);
    header[26] = lacing.length;
    lacing.forEach((l, i) => { header[27 + i] = l; });
    const page = Buffer.concat([header, ...packets]);
    page.writeUInt32LE(oggCrc(page), 22);
    return page;
  };
  // `seconds` of Opus silence (20 ms CELT frames), mono, 48 kHz, as Element records.
  const makeOpus = (seconds) => {
    const head = Buffer.alloc(19);
    head.write("OpusHead", 0, "ascii");
    head[8] = 1; head[9] = 1;
    head.writeUInt16LE(312, 10);
    head.writeUInt32LE(48000, 12);
    const vendor = Buffer.from("matrix-rat smoke", "ascii");
    const tags = Buffer.alloc(16 + vendor.length);
    tags.write("OpusTags", 0, "ascii");
    tags.writeUInt32LE(vendor.length, 8);
    vendor.copy(tags, 12);
    const pages = [oggPage([head], 0, 0, 2), oggPage([tags], 0, 1, 0)];
    const frames = seconds * 50;
    const silence = Buffer.from([0xf8, 0xff, 0xfe]);
    let done = 0;
    let seq = 2;
    while (done < frames) {
      const n = Math.min(50, frames - done);
      done += n;
      pages.push(oggPage(Array.from({ length: n }, () => silence), done * 960, seq++, done === frames ? 4 : 0));
    }
    return Buffer.concat(pages);
  };
  const b64url = (buf) => buf.toString("base64").replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  const b64std = (buf) => buf.toString("base64").replace(/=+$/, "");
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
  // What the page's sound does, seen from the page: every play() (the Blob's type, and
  // whether the user's gesture was active), the object URLs made and revoked, and the
  // element's ends. Kept in the page; only counts and kinds are printed.
  const AUDIO_WATCH = `(() => {
    const log = window.__mrAudio = { plays: [], created: [], revoked: [], ended: 0, element: null };
    const create = URL.createObjectURL;
    URL.createObjectURL = function (object) {
      const url = create.call(URL, object);
      log.created.push({ url, type: (object && object.type) || "" });
      return url;
    };
    const revoke = URL.revokeObjectURL;
    URL.revokeObjectURL = function (url) {
      log.revoked.push(url);
      return revoke.call(URL, url);
    };
    const play = HTMLMediaElement.prototype.play;
    HTMLMediaElement.prototype.play = function () {
      if (log.element !== this) {
        log.element = this;
        this.addEventListener("ended", () => { log.ended += 1; });
      }
      const made = log.created.find((c) => c.url === this.src);
      log.plays.push({ type: made ? made.type : (this.src ? "other" : "none"),
        active: navigator.userActivation ? navigator.userActivation.isActive : null });
      return play.call(this);
    };
  })();`;
  const NO_OGG = `(() => {
    const ask = HTMLMediaElement.prototype.canPlayType;
    HTMLMediaElement.prototype.canPlayType = function (type) {
      return /ogg/i.test(type) ? "" : ask.call(this, type);
    };
  })();`;
  const audioState = (page) => page.eval(`(() => {
    const log = window.__mrAudio;
    const el = log && log.element;
    const ms = navigator.mediaSession;
    const sound = log ? log.created.filter((c) => c.type === "audio/ogg") : [];
    return {
      plays: log ? log.plays : [],
      ended: log ? log.ended : 0,
      oggMade: sound.length,
      oggRevoked: sound.filter((c) => log.revoked.includes(c.url)).length,
      hasEl: !!el,
      src: !!el && el.hasAttribute("src"),
      blobSrc: !!el && String(el.src).startsWith("blob:"),
      inDocument: !!el && el.isConnected,
      t: el ? el.currentTime : -1,
      duration: el ? el.duration : -1,
      paused: el ? el.paused : true,
      rate: el ? el.playbackRate : null,
      preservesPitch: el ? el.preservesPitch : null,
      title: ms && ms.metadata ? ms.metadata.title : null,
      artist: ms && ms.metadata ? ms.metadata.artist : null,
      album: ms && ms.metadata ? ms.metadata.album : null,
      playback: ms ? ms.playbackState : null,
    };
  })()`);
  const waitAudio = async (page, predicate, timeout = 10000) => {
    const end = Date.now() + timeout;
    let state = null;
    while (Date.now() < end) {
      state = await audioState(page).catch(() => null);
      if (state && predicate(state)) return state;
      await sleep(100);
    }
    return state;
  };
  const statusLine = async (page) => {
    const lines = (await page.text()).split("\n");
    return lines[lines.length - 1] || "";
  };
  // The voice message's row in the timeline (not the top bar, not the bottom bar):
  // `▶` before its name while idle, `■ 0:03 / 0:12` (and `paused`) while it plays (the
  // length as the element reports it).
  const voiceRow = async (page) => {
    const lines = (await page.text()).split("\n").slice(1, -1);
    const playing = lines.find((l) => /■ \d+:\d\d( \/ \d+:\d\d)?/.test(l));
    if (playing) return { playing: true, paused: playing.includes("paused"), idle: false };
    const idle = lines.some((l) => l.includes("Voice message") && /▶\s/.test(l));
    return { playing: false, paused: false, idle };
  };
  // The monitor bar's playback item, if it shows one.
  const barItem = (line) => {
    const m = line.match(/([▶‖]) voice (\d+:\d\d)/);
    return m ? { icon: m[1], at: m[2] } : null;
  };

  let bobAuth = null;
  let roomId = null;
  const playPage = await Page.open("playback", null, 1280, 800, "dark");
  try {
    await playPage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: AUDIO_WATCH });
    secret("bobpass");
    bobAuth = (await cs("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user: "bob" },
      password: "bobpass",
      initial_device_display_name: "smoke playback setup",
    })).json;
    const bobToken = bobAuth?.access_token;
    if (bobToken) secret(bobToken);
    if (bobAuth?.device_id) secrets.push(bobAuth.device_id);
    if (bobAuth?.user_id) secrets.push(bobAuth.user_id);
    const opus = makeOpus(12);
    const created = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Playback Room",
      preset: "private_chat",
    });
    roomId = created.json?.room_id;
    if (roomId) secrets.push(roomId);
    // The voice message, encrypted as a file (AES-256-CTR), as Element sends one.
    const keyBytes = randomBytes(32);
    const ivBytes = Buffer.concat([randomBytes(8), Buffer.alloc(8)]);
    const cipher = createCipheriv("aes-256-ctr", keyBytes, ivBytes);
    const ciphertext = Buffer.concat([cipher.update(opus), cipher.final()]);
    const upload = await cs("POST", "/_matrix/media/v3/upload?filename=voice.ogg", bobToken, ciphertext,
      "application/octet-stream");
    const mxc = upload.json?.content_uri;
    // The media ID is in the address the page downloads it from: kept off the console only.
    if (mxc) secrets.push(mxc.replace(/^mxc:\/\/[^/]+\//, ""));
    secret(b64url(keyBytes));
    const sent = roomId && mxc ? await cs("PUT",
      `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/send/m.room.message/play-voice`, bobToken, {
        msgtype: "m.audio",
        body: "Voice message",
        file: {
          url: mxc,
          key: { kty: "oct", key_ops: ["encrypt", "decrypt"], alg: "A256CTR", k: b64url(keyBytes), ext: true },
          iv: b64std(ivBytes),
          hashes: { sha256: b64std(createHash("sha256").update(ciphertext).digest()) },
          v: "v2",
        },
        info: { mimetype: "audio/ogg", size: opus.length, duration: 12000 },
        "org.matrix.msc1767.audio": { duration: 12000, waveform: [100, 400, 800, 1000, 600, 300, 900, 200] },
        "org.matrix.msc3245.voice": {},
      }) : { ok: false };
    ok("playback: the test room has an encrypted Ogg/Opus voice message", !!sent.ok, `${opus.length} B`);

    const logIn = async () => {
      await playPage.waitText("Log in to Matrix", 60000);
      await playPage.clearField();
      await playPage.type(homeserver);
      await playPage.key("Tab", "Tab", 9);
      await playPage.type("bob");
      await playPage.key("Tab", "Tab", 9);
      await playPage.type("bobpass");
      await playPage.key("Enter", "Enter", 13);
      // The bar says nothing of a sync that is fine (web4-bars): the rooms are there and
      // no connection trouble is shown.
      // What bob's account puts over everything by itself (OFFERS) goes away first,
      // or it takes the room filter's keys.
      return (await playPage.waitFor((t) => isSyncedScreen(t), "synced session for playback", 60000)) &&
        (await afterLogin(playPage, "bob"));
    };
    const openRoom = async () => {
      await playPage.key("k", "KeyK", 75, 2);
      await playPage.type("playback");
      await playPage.waitFor(
        (t) => t.split("\n").slice(3).some((l) => l.slice(0, 24).toLowerCase().includes("playback")),
        "filtered playback room",
        15000,
      );
      await playPage.key("Enter", "Enter", 13);
      const opened = await playPage.waitFor((t) => t.split("\n")[0].includes("#Playback Room"), "opened playback room", 15000);
      await playPage.waitText("Voice message", 15000);
      // The timeline, its newest message: the voice message.
      await playPage.key("2", "Digit2", 50, 1);
      await sleep(150);
      await playPage.key("ArrowUp", "ArrowUp", 38);
      await sleep(150);
      return opened;
    };
    await playPage.navigate(sessionUrl);
    const synced = await logIn();
    const sess = await playPage.eval(`(() => {
      let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
      return { r, p: localStorage.getItem('mr.passphrase') };
    })()`);
    if (sess?.r) {
      secret(sess.r.store, sess.r.tokens?.access, sess.r.tokens?.refresh);
      secrets.push(sess.r.user, sess.r.device);
    }
    if (sess?.p) secret(sess.p);
    const opened = synced && (await openRoom());
    const idleRow = await voiceRow(playPage);
    const idleBar = await statusLine(playPage);
    ok("playback: the voice message is offered to play in the browser (its ▶ mark, no playback item in the bar)",
      opened && idleRow.idle && !barItem(idleBar) && !idleBar.includes("voice"),
      `opened=${opened} idle=${idleRow.idle} bar=${idleBar.trim()}`);

    // x: readied inside the key, then the bytes play from a Blob URL.
    await playPage.key("x", "KeyX", 88);
    let st = await waitAudio(playPage, (s) => s.plays.some((p) => p.type === "audio/ogg") && s.t > 0.3 && !s.paused, 15000);
    const first = st?.plays?.[0];
    ok("playback: x readies the page's audio element inside the key (play() with user activation) and plays the Ogg/Opus from a Blob URL",
      !!first && first.type === "audio/wav" && first.active === true && !!st?.blobSrc && st?.oggMade === 1 && !st?.inDocument,
      `first=${first?.type}/${first?.active} plays=${st?.plays?.map((p) => p.type).join(",")} blob=${st?.blobSrc} t=${st?.t?.toFixed(2)}`);
    const t1 = st?.t ?? 0;
    await sleep(900);
    st = await audioState(playPage);
    const length = st.duration;
    ok("playback: its position advances and its length is known (12 s)",
      st.t > t1 + 0.5 && Math.abs(length - 12) < 0.5,
      `t ${t1.toFixed(2)} -> ${st.t.toFixed(2)}, duration ${Number(length).toFixed(2)}`);
    const playingRow = await voiceRow(playPage);
    const playingLine = await statusLine(playPage);
    const playingItem = barItem(playingLine);
    ok("playback: while it plays the timeline shows '■ 0:0x / 0:12' and the bar '▶ voice 0:0x / 0:12' (no key hints)",
      playingRow.playing && !playingRow.paused && playingItem?.icon === "▶"
        && !/x stop|Space pause|seek/.test(playingLine),
      `row=${JSON.stringify(playingRow)} bar=${playingLine.trim()}`);
    ok("playback: the lock screen (Media Session) says only 'Voice message' by 'matrix-rat'",
      st.title === "Voice message" && st.artist === "matrix-rat" && !st.album && st.playback === "playing",
      `title=${st.title} artist=${st.artist} state=${st.playback}`);

    // Space pauses and resumes.
    await playPage.key(" ", "Space", 32);
    st = await waitAudio(playPage, (s) => s.paused, 5000);
    const pausedAt = st?.t ?? -1;
    await sleep(600);
    const still = await audioState(playPage);
    const pausedLine = await statusLine(playPage);
    const pausedRow = await voiceRow(playPage);
    await playPage.key(" ", "Space", 32);
    const resumed = await waitAudio(playPage, (s) => !s.paused && s.t > pausedAt + 0.2, 5000);
    ok("playback: Space pauses (the position stays; 'paused' in the timeline, '‖ voice' in the bar) and resumes",
      !!st?.paused && Math.abs(still.t - pausedAt) < 0.05 && pausedRow.paused && barItem(pausedLine)?.icon === "‖"
        && !resumed?.paused,
      `paused at ${pausedAt.toFixed(2)}, ${still.t.toFixed(2)} after 600 ms, row=${JSON.stringify(pausedRow)} bar=${pausedLine.trim()} resumed=${!resumed?.paused}`);

    // The arrows seek by 5 s.
    const before = (await audioState(playPage)).t;
    await playPage.key("ArrowRight", "ArrowRight", 39);
    const forward = await waitAudio(playPage, (s) => s.t >= before + 4.5, 5000);
    await playPage.key("ArrowLeft", "ArrowLeft", 37);
    const back = await waitAudio(playPage, (s) => s.t < (forward?.t ?? 0) - 4, 5000);
    ok("playback: Right seeks forward and Left back by 5 s",
      (forward?.t ?? 0) >= before + 4.5 && (back?.t ?? 99) < (forward?.t ?? 0) - 4,
      `${before.toFixed(2)} -> ${forward?.t?.toFixed(2)} -> ${back?.t?.toFixed(2)}`);

    // Playback speed: X and clicking the speed pill on the bar step 1x -> 1.25x -> 1.5x
    // live on the <audio> element (pitch kept) and persist across plays.
    ok("playback: initial playbackRate is 1 with preservesPitch enabled and '1×' on the bar",
      st.rate === 1 && st.preservesPitch === true && playingLine.includes("1×"),
      `rate=${st.rate} pitch=${st.preservesPitch} bar=${playingLine.trim()}`);
    await playPage.key("X", "KeyX", 88, 8);
    const rate125 = await waitAudio(playPage, (s) => s.rate === 1.25, 5000);
    const bar125 = await playPage.waitFor((t) => (t.split("\n").at(-1) ?? "").includes("1.25×"),
      "1.25x on the bar", 5000);
    const pill125 = await playPage.findInRow("1.25×", -1);
    if (pill125) await playPage.click(pill125[0], pill125[1]);
    const rate15 = await waitAudio(playPage, (s) => s.rate === 1.5, 5000);
    const bar15 = await playPage.waitFor((t) => (t.split("\n").at(-1) ?? "").includes("1.5×"),
      "1.5x on the bar", 5000);
    ok("playback: X and clicking the bottom bar's speed pill change playbackRate live (1.25x -> 1.5x) keeping preservesPitch",
      rate125?.rate === 1.25 && rate125?.preservesPitch === true && bar125
        && !!pill125 && rate15?.rate === 1.5 && rate15?.preservesPitch === true && bar15,
      `1.25=${rate125?.rate}/${bar125} pill=${JSON.stringify(pill125)} 1.5=${rate15?.rate}/${rate15?.preservesPitch}/${bar15}`);

    // To its end: the app resets, the Blob URL is revoked, the lock screen is cleared.
    await playPage.key("ArrowRight", "ArrowRight", 39);
    await playPage.key("ArrowRight", "ArrowRight", 39);
    const endState = await waitAudio(playPage, (s) => s.ended >= 1 && !s.src, 12000);
    await sleep(300);
    const endLine = await statusLine(playPage);
    const endRow = await voiceRow(playPage);
    ok("playback: at its end the app resets (the ▶ mark again, no playback item in the bar), the element lets its source go and the Blob URL is revoked",
      endState?.ended >= 1 && !endState?.src && endState?.oggRevoked === 1 && endRow.idle && !barItem(endLine),
      `ended=${endState?.ended} src=${endState?.src} revoked=${endState?.oggRevoked}/${endState?.oggMade} row=${JSON.stringify(endRow)} bar=${endLine.trim()}`);
    const cleared = await audioState(playPage);
    ok("playback: the lock screen is cleared once it ended", cleared.title === null && cleared.playback === "none",
      `title=${cleared.title} state=${cleared.playback}`);

    // Reload the page to verify audio_speed persisted in mr.config across reloads, then
    // press x (a fresh Blob on the reloaded page) — remembered speed (1.5x) still applies;
    // X cycles 1.5x -> 2x -> 1x live; a click on the bar's playback item pauses it in the
    // page (App::click_status_playback -> OsRequest::AudioControl); x again stops it.
    await playPage.navigate(sessionUrl);
    const speedReloaded = await playPage.waitFor((t) => isSyncedScreen(t), "reloaded session for playback speed", 30000) &&
      (await afterStart(playPage, "bob"));
    const speedReopened = speedReloaded && (await openRoom());
    const storedCfg = await playPage.eval(`localStorage.getItem('mr.config') || ''`);
    await playPage.key("x", "KeyX", 88);
    st = await waitAudio(playPage, (s) => s.oggMade === 1 && s.t > 0.2 && !s.paused, 15000);
    const reloadedBar = await statusLine(playPage);
    ok("playback: audio_speed (1.5x) persists in mr.config across reload and applies on next play with preservesPitch",
      speedReopened && storedCfg.includes('audio_speed = "1.5x"')
        && st?.rate === 1.5 && st?.preservesPitch === true && reloadedBar.includes("1.5×"),
      `reopened=${speedReopened} cfg=${storedCfg.includes('audio_speed = "1.5x"')} rate=${st?.rate} pitch=${st?.preservesPitch} bar=${reloadedBar.trim()}`);
    await playPage.key("X", "KeyX", 88, 8);
    const rate2 = await waitAudio(playPage, (s) => s.rate === 2, 5000);
    await playPage.key("X", "KeyX", 88, 8);
    const rate1 = await waitAudio(playPage, (s) => s.rate === 1, 5000);
    ok("playback: X cycles 1.5x -> 2x -> 1x live",
      rate2?.rate === 2 && rate1?.rate === 1 && rate1?.preservesPitch === true,
      `2x=${rate2?.rate} 1x=${rate1?.rate} pitch=${rate1?.preservesPitch}`);
    await playPage.waitFor((t) => barItem(t.split("\n").at(-1) ?? "")?.icon === "▶", "the bar's playback item", 5000);
    const itemPt = await playPage.findInRow("▶ voice", -1);
    if (itemPt) await playPage.click(itemPt[0], itemPt[1]);
    const clickPaused = await waitAudio(playPage, (s) => s.paused && !!s.src, 5000);
    const clickAt = clickPaused?.t ?? -1;
    await sleep(500);
    const clickStill = await audioState(playPage);
    const clickBarShown = await playPage.waitFor((t) => barItem(t.split("\n").at(-1) ?? "")?.icon === "‖",
      "the bar's paused item", 5000);
    const clickRow = await voiceRow(playPage);
    ok("playback: a click on the bottom bar's '▶ voice' item pauses it in the page (the position stays, '‖ voice', 'paused')",
      !!itemPt && !!clickPaused?.paused && Math.abs(clickStill.t - clickAt) < 0.05 && clickBarShown && clickRow.paused,
      `at=${JSON.stringify(itemPt)} paused=${clickPaused?.paused} t ${clickAt.toFixed(2)} -> ${clickStill.t.toFixed(2)} row=${JSON.stringify(clickRow)}`);
    await playPage.key("x", "KeyX", 88);
    const stopped = await waitAudio(playPage, (s) => s.paused && !s.src && s.oggRevoked === 1, 5000);
    await sleep(300);
    const stoppedLine = await statusLine(playPage);
    const stoppedRow = await voiceRow(playPage);
    ok("playback: x again plays it again, and x stops it (source let go, Blob URL revoked, the ▶ mark again, no bar item)",
      st?.oggMade === 1 && !!stopped?.paused && !stopped?.src && stopped?.oggRevoked === 1
        && stoppedRow.idle && !barItem(stoppedLine),
      `made=${st?.oggMade} revoked=${stopped?.oggRevoked} src=${stopped?.src} row=${JSON.stringify(stoppedRow)} bar=${stoppedLine.trim()}`);

    // A browser that cannot play Ogg/Opus (an iPhone before iOS 18.4): told so, nothing fetched.
    await playPage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: NO_OGG });
    await playPage.navigate(sessionUrl);
    const resynced = await playPage.waitFor((t) => isSyncedScreen(t), "reloaded session for playback", 30000) &&
      (await afterStart(playPage, "bob"));
    const reopened = resynced && (await openRoom());
    await playPage.key("x", "KeyX", 88);
    const toast = await playPage.waitText("This browser can't play Ogg/Opus; use Download original", 5000);
    await sleep(800);
    const refused = await audioState(playPage);
    ok("playback: where canPlayType says no to Ogg/Opus, x says why and fetches nothing (no Blob, no play())",
      reopened && toast && refused.oggMade === 0 && refused.plays.length === 0,
      `toast=${toast} blobs=${refused.oggMade} plays=${refused.plays.length}`);
  } finally {
    const bobToken = bobAuth?.access_token;
    if (bobToken) {
      if (roomId) {
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, bobToken, {}).catch(() => {});
      }
      await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
    }
    await playPage.close().catch(() => {});
  }
} else if (part("playback")) {
  info("the browser playback check (part 5a-4) needs a session page URL: skipped");
}

// --- 5a-5. Video poster frame on upload (Task 199) -----------------------------------
// A real 960x540 VP8 WebM video (recorded in headless Chromium via canvas.captureStream
// + MediaRecorder) uploaded from the browser extracts video dimensions and a JPEG poster
// capped at THUMBNAIL (800x450), revokes its blob: URL and drops the detached <video>.
// A corrupt .mp4 fails open: revokes its blob: URL and uploads without poster or error.

if (sessionUrl && part("video-poster")) {
  const homeserver = new URL(sessionUrl).origin;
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
  const VIDEO_WATCH = `(() => {
    const log = window.__mrVideo = { created: [], revoked: [], videos: [], fileBitmaps: 0 };
    // The wasm memories the page makes (as the send-memory part), to see what a send
    // grows them by.
    window.__wasmMemories = [];
    const OrigMemory = WebAssembly.Memory;
    function TrackedMemory(desc) {
      const mem = new OrigMemory(desc);
      window.__wasmMemories.push(mem);
      return mem;
    }
    TrackedMemory.prototype = OrigMemory.prototype;
    WebAssembly.Memory = TrackedMemory;
    const keep = (res) => {
      const inst = res && res.instance ? res.instance : res;
      const mem = inst && inst.exports && inst.exports.memory;
      if (mem instanceof OrigMemory && !window.__wasmMemories.includes(mem)) window.__wasmMemories.push(mem);
      return res;
    };
    const origInst = WebAssembly.instantiate;
    WebAssembly.instantiate = function () { return origInst.apply(this, arguments).then(keep); };
    const origStreaming = WebAssembly.instantiateStreaming;
    if (origStreaming) {
      WebAssembly.instantiateStreaming = function () { return origStreaming.apply(this, arguments).then(keep); };
    }
    // A picture decoded by the browser from the picked file itself (a picture's small
    // version), not from bytes the app holds.
    const origBitmap = window.createImageBitmap;
    window.createImageBitmap = function (source, ...rest) {
      if (source instanceof File) log.fileBitmaps++;
      return origBitmap.call(window, source, ...rest);
    };
    const create = URL.createObjectURL;
    URL.createObjectURL = function (object) {
      const url = create.call(URL, object);
      log.created.push({ url, type: (object && object.type) || "" });
      return url;
    };
    const revoke = URL.revokeObjectURL;
    URL.revokeObjectURL = function (url) {
      log.revoked.push(url);
      return revoke.call(URL, url);
    };
    const origCreateEl = Document.prototype.createElement;
    Document.prototype.createElement = function (tag, opts) {
      const el = origCreateEl.call(this, tag, opts);
      if (String(tag).toLowerCase() === "video") log.videos.push(el);
      return el;
    };
  })();`;
  const videoWatchState = (page) => page.eval(`(() => {
    const log = window.__mrVideo;
    const vUrls = log ? log.created.filter((c) => /^video\\//i.test(c.type)) : [];
    const revokedSet = new Set(log ? log.revoked : []);
    return {
      videoUrlsCreated: vUrls.length,
      videoUrlsRevoked: vUrls.filter((c) => revokedSet.has(c.url)).length,
      videosCreated: log ? log.videos.length : 0,
      anyConnected: log ? log.videos.some((v) => v.isConnected) : false,
      anyHasSrc: log ? log.videos.some((v) => v.hasAttribute("src")) : false,
    };
  })()`);

  const posterDir = mkdtempSync(join(tmpdir(), "mr-video-poster-"));
  let bobAuth = null;
  let roomId = null;
  const genPage = await Page.open("video-gen", "about:blank", 640, 480, "dark");
  const videoPage = await Page.open("video-poster", null, 1280, 800, "dark");
  try {
    // Record a real 960x540 VP8 WebM clip in headless Chromium so no external tool is needed.
    const webmB64 = await genPage.eval(`(async () => {
      const c = document.createElement("canvas");
      c.width = 960;
      c.height = 540;
      const ctx = c.getContext("2d");
      const paint = (i) => {
        ctx.fillStyle = i % 2 === 0 ? "#2d6cdf" : "#e06c3a";
        ctx.fillRect(0, 0, c.width, c.height);
        ctx.fillStyle = "#f4f1ea";
        ctx.fillRect(120 + i * 30, 120, 240, 240);
      };
      paint(0);
      const stream = c.captureStream(15);
      const mime = MediaRecorder.isTypeSupported("video/webm;codecs=vp8")
        ? "video/webm;codecs=vp8"
        : "video/webm";
      const rec = new MediaRecorder(stream, { mimeType: mime });
      const chunks = [];
      rec.ondataavailable = (e) => { if (e.data && e.data.size > 0) chunks.push(e.data); };
      const stopped = new Promise((resolve) => { rec.onstop = resolve; });
      rec.start();
      for (let i = 1; i <= 6; i++) {
        await new Promise((r) => setTimeout(r, 60));
        paint(i);
      }
      rec.stop();
      await stopped;
      stream.getTracks().forEach((t) => t.stop());
      const buf = new Uint8Array(await new Blob(chunks, { type: "video/webm" }).arrayBuffer());
      let bin = "";
      for (let i = 0; i < buf.length; i++) bin += String.fromCharCode(buf[i]);
      return btoa(bin);
    })()`);
    await genPage.close().catch(() => {});
    const webmBytes = Buffer.from(webmB64 || "", "base64");
    const webmPath = join(posterDir, "clip.webm");
    writeFileSync(webmPath, webmBytes);
    const corruptBytes = Buffer.from("not a valid mp4 container at all");
    const corruptPath = join(posterDir, "corrupt.mp4");
    writeFileSync(corruptPath, corruptBytes);
    // A 12 MP picture (4000x3000, RGB, no alpha): 48 MB of pixels, a small file.
    const PHOTO = [4000, 3000];
    const photoBytes = (() => {
      const table = Array.from({ length: 256 }, (_, n) => {
        let c = n;
        for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
        return c >>> 0;
      });
      const crc32 = (buf) => {
        let c = 0xffffffff;
        for (const b of buf) c = table[(c ^ b) & 0xff] ^ (c >>> 8);
        return (c ^ 0xffffffff) >>> 0;
      };
      const chunk = (type, data) => {
        const len = Buffer.alloc(4);
        len.writeUInt32BE(data.length, 0);
        const body = Buffer.concat([Buffer.from(type, "ascii"), data]);
        const crc = Buffer.alloc(4);
        crc.writeUInt32BE(crc32(body), 0);
        return Buffer.concat([len, body, crc]);
      };
      const [w, h] = PHOTO;
      const raw = Buffer.alloc((w * 3 + 1) * h);
      for (let y = 0; y < h; y++) {
        const row = y * (w * 3 + 1);
        for (let x = 0; x < w; x++) {
          const p = row + 1 + x * 3;
          raw[p] = (x >> 4) & 255; raw[p + 1] = (y >> 4) & 255; raw[p + 2] = 160;
        }
      }
      const ihdr = Buffer.alloc(13);
      ihdr.writeUInt32BE(w, 0);
      ihdr.writeUInt32BE(h, 4);
      ihdr[8] = 8; ihdr[9] = 2;
      return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), chunk("IHDR", ihdr),
        chunk("IDAT", deflateSync(raw)), chunk("IEND", Buffer.alloc(0))]);
    })();
    const photoPath = join(posterDir, "photo.png");
    writeFileSync(photoPath, photoBytes);
    ok("video-poster: synthetic 960x540 WebM fixture created in Chromium",
      webmBytes.length > 256 && webmBytes[0] === 0x1a && webmBytes[1] === 0x45,
      `${webmBytes.length} B`);

    await videoPage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: VIDEO_WATCH });
    secret("bobpass");
    bobAuth = (await cs("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user: "bob" },
      password: "bobpass",
      initial_device_display_name: "smoke video-poster setup",
    })).json;
    const bobToken = bobAuth?.access_token;
    if (bobToken) secret(bobToken);
    if (bobAuth?.device_id) secrets.push(bobAuth.device_id);
    if (bobAuth?.user_id) secrets.push(bobAuth.user_id);
    const created = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Video Poster Room",
      preset: "private_chat",
    });
    roomId = created.json?.room_id;
    if (roomId) secrets.push(roomId);

    await videoPage.navigate(sessionUrl);
    await videoPage.waitText("Log in to Matrix", 60000);
    await videoPage.clearField();
    await videoPage.type(homeserver);
    await videoPage.key("Tab", "Tab", 9);
    await videoPage.type("bob");
    await videoPage.key("Tab", "Tab", 9);
    await videoPage.type("bobpass");
    await videoPage.key("Enter", "Enter", 13);
    // What bob's account puts over everything by itself (OFFERS) goes away first,
    // or it takes the room filter's keys.
    const synced = await videoPage.waitFor(
      (t) => isSyncedScreen(t),
      "synced session for video-poster",
      60000,
    ) && (await afterLogin(videoPage, "bob"));
    const sess = await videoPage.eval(`(() => {
      let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
      return { r, p: localStorage.getItem('mr.passphrase') };
    })()`);
    if (sess?.r) {
      secret(sess.r.store, sess.r.tokens?.access, sess.r.tokens?.refresh);
      secrets.push(sess.r.user, sess.r.device);
    }
    if (sess?.p) secret(sess.p);

    await videoPage.key("k", "KeyK", 75, 2);
    await videoPage.type("video poster");
    await videoPage.waitFor(
      (t) => t.split("\n").slice(3).some((l) => l.slice(0, 24).toLowerCase().includes("video poster")),
      "filtered video poster room",
      15000,
    );
    await videoPage.key("Enter", "Enter", 13);
    const opened = synced && (await videoPage.waitFor(
      (t) => t.split("\n")[0].includes("#Video Poster Room"),
      "opened video poster room",
      15000,
    ));

    await videoPage.cmd("DOM.enable");
    await videoPage.cmd("Page.setInterceptFileChooserDialog", { enabled: true });

    const waitEventInRoom = async (bodyName, timeoutMs = 20000) => {
      const end = Date.now() + timeoutMs;
      while (Date.now() < end) {
        const res = await cs(
          "GET",
          `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/messages?dir=b&limit=10`,
          bobToken,
        );
        const ev = (res.json?.chunk || []).find(
          (e) => e.type === "m.room.message" && e.content?.body === bodyName,
        );
        if (ev) return ev;
        await sleep(250);
      }
      return null;
    };

    // 1. Real 960x540 WebM -> poster extracted, scaled to 800x450 JPEG, URL revoked, <video> dropped.
    const chooser1P = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === videoPage.sessionId);
    await videoPage.key("a", "KeyA", 65, 1); // Alt-A
    const chooser1 = await chooser1P.catch(() => null);
    if (chooser1) {
      await videoPage.cmd("DOM.setFileInputFiles", {
        backendNodeId: chooser1.backendNodeId,
        files: [webmPath],
      });
    }
    const webmChip = opened && !!chooser1 && (await videoPage.waitFor(
      (t) => t.includes("clip.webm") && t.includes("✕"),
      "clip.webm attached",
      15000,
    ));
    const watchAfterWebm = await videoWatchState(videoPage);
    ok("video-poster: picking WebM extracts poster, revokes blob URL and drops detached <video>",
      webmChip && watchAfterWebm.videoUrlsCreated === 1 && watchAfterWebm.videoUrlsRevoked === 1 &&
        watchAfterWebm.videosCreated === 1 && !watchAfterWebm.anyConnected && !watchAfterWebm.anyHasSrc,
      JSON.stringify(watchAfterWebm));

    await videoPage.key("Enter", "Enter", 13);
    await videoPage.waitGone("✕", 10000);
    const webmEv = roomId ? await waitEventInRoom("clip.webm", 20000) : null;
    const wInfo = webmEv?.content?.info || {};
    const tInfo = wInfo.thumbnail_info || {};
    const thumbUrl = wInfo.thumbnail_url || "";
    let thumbIsJpeg = false;
    let thumbHasPicture = false;
    if (thumbUrl.startsWith("mxc://") && bobToken) {
      const mxcParts = thumbUrl.slice("mxc://".length).split("/");
      if (mxcParts.length === 2) {
        secrets.push(mxcParts[1]);
        const dl = await fetch(
          `${homeserver}/_matrix/client/v1/media/download/${encodeURIComponent(mxcParts[0])}/${encodeURIComponent(mxcParts[1])}`,
          { headers: { Authorization: `Bearer ${bobToken}` } },
        );
        if (dl.ok) {
          const bytes = Buffer.from(await dl.arrayBuffer());
          thumbIsJpeg = bytes.length > 32 && bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff;
          if (thumbIsJpeg) {
            // Real phones sent black posters (a frame drawn before it was paintable): decode
            // the JPEG in a blank page and require it not to be black to the eye, by the
            // rule the app sends by (is_blank_frame: mean of each pixel's brightest channel
            // at least 8 of 255, transparent pixels counting 0).
            const checkPage = await Page.open("video-poster-check", "about:blank", 320, 240, "dark");
            try {
              thumbHasPicture = (await checkPage.eval(`(async () => {
                const bin = atob(${JSON.stringify(bytes.toString("base64"))});
                const buf = new Uint8Array(bin.length);
                for (let i = 0; i < bin.length; i++) buf[i] = bin.charCodeAt(i);
                const bmp = await createImageBitmap(new Blob([buf], { type: "image/jpeg" }));
                const c = document.createElement("canvas");
                c.width = bmp.width;
                c.height = bmp.height;
                const ctx = c.getContext("2d");
                ctx.drawImage(bmp, 0, 0);
                bmp.close();
                const d = ctx.getImageData(0, 0, c.width, c.height).data;
                let sum = 0;
                for (let i = 0; i < d.length; i += 4) {
                  if (d[i + 3] > 0) sum += Math.max(d[i], d[i + 1], d[i + 2]);
                }
                return d.length > 0 && sum >= 8 * (d.length / 4);
              })()`)) === true;
            } finally {
              await checkPage.close().catch(() => {});
            }
          }
        }
      }
    }
    ok("video-poster: uploaded WebM m.video carries 960x540 dims and an 800x450 JPEG poster with a picture",
      webmEv?.content?.msgtype === "m.video" &&
        wInfo.w === 960 && wInfo.h === 540 && wInfo.size === webmBytes.length &&
        tInfo.mimetype === "image/jpeg" && tInfo.w === 800 && tInfo.h === 450 &&
        Number(tInfo.size) > 0 && thumbIsJpeg && thumbHasPicture,
      `msgtype=${webmEv?.content?.msgtype} dims=${wInfo.w}x${wInfo.h} thumb=${tInfo.w}x${tInfo.h} ${tInfo.mimetype} (${tInfo.size} B, jpeg=${thumbIsJpeg}, picture=${thumbHasPicture})`);

    // 2. Corrupt MP4 -> fails open cleanly, revokes blob URL, uploads m.video without poster.
    const chooser2P = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === videoPage.sessionId);
    await videoPage.key("a", "KeyA", 65, 1); // Alt-A
    const chooser2 = await chooser2P.catch(() => null);
    if (chooser2) {
      await videoPage.cmd("DOM.setFileInputFiles", {
        backendNodeId: chooser2.backendNodeId,
        files: [corruptPath],
      });
    }
    const corruptChip = opened && !!chooser2 && (await videoPage.waitFor(
      (t) => t.includes("corrupt.mp4") && t.includes("✕"),
      "corrupt.mp4 attached",
      10000,
    ));
    const watchAfterCorrupt = await videoWatchState(videoPage);
    ok("video-poster: corrupt video fails open, revokes blob URL and drops detached <video>",
      corruptChip && watchAfterCorrupt.videoUrlsCreated === 2 && watchAfterCorrupt.videoUrlsRevoked === 2 &&
        watchAfterCorrupt.videosCreated === 2 && !watchAfterCorrupt.anyConnected && !watchAfterCorrupt.anyHasSrc,
      JSON.stringify(watchAfterCorrupt));

    await videoPage.key("Enter", "Enter", 13);
    await videoPage.waitGone("✕", 10000);
    const corruptEv = roomId ? await waitEventInRoom("corrupt.mp4", 20000) : null;
    const cInfo = corruptEv?.content?.info || {};
    ok("video-poster: corrupt video uploads normally as m.video without poster or bogus dims",
      corruptEv?.content?.msgtype === "m.video" &&
        cInfo.size === corruptBytes.length &&
        cInfo.w === undefined && cInfo.h === undefined &&
        !cInfo.thumbnail_url && !cInfo.thumbnail_file && !cInfo.thumbnail_info,
      `msgtype=${corruptEv?.content?.msgtype} size=${cInfo.size} w=${cInfo.w} thumb=${!!cInfo.thumbnail_url}`);

    // 3. A 12 MP picture: its small version is made by the browser from the picked file
    //    (createImageBitmap of the File), never by decoding it in wasm memory, which never
    //    shrinks (a phone's 48 MP photo would take some 150 MB there, and an iPhone reloads the
    //    page). The m.image carries the size from its header and an 800x600 JPEG.
    const wasmMem = () => videoPage.eval(
      "(window.__wasmMemories || []).reduce((m, mem) => Math.max(m, mem.buffer.byteLength), 0)");
    const fileBitmaps = () => videoPage.eval("window.__mrVideo ? window.__mrVideo.fileBitmaps : -1");
    const bitmapsBefore = await fileBitmaps();
    const memBefore = await wasmMem();
    const chooser3P = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === videoPage.sessionId);
    await videoPage.key("a", "KeyA", 65, 1); // Alt-A
    const chooser3 = await chooser3P.catch(() => null);
    if (chooser3) {
      await videoPage.cmd("DOM.setFileInputFiles", {
        backendNodeId: chooser3.backendNodeId,
        files: [photoPath],
      });
    }
    const photoChip = opened && !!chooser3 && (await videoPage.waitFor(
      (t) => t.includes("photo.png") && t.includes("✕"),
      "photo.png attached",
      20000,
    ));
    await videoPage.key("Enter", "Enter", 13);
    await videoPage.waitGone("✕", 20000);
    const photoEv = roomId ? await waitEventInRoom("photo.png", 30000) : null;
    const memAfter = await wasmMem();
    const bitmapsAfter = await fileBitmaps();
    const phInfo = photoEv?.content?.info || {};
    const phThumb = phInfo.thumbnail_info || {};
    const phThumbUrl = phInfo.thumbnail_url || "";
    let phThumbIsJpeg = false;
    if (phThumbUrl.startsWith("mxc://") && bobToken) {
      const mxcParts = phThumbUrl.slice("mxc://".length).split("/");
      if (mxcParts.length === 2) {
        secrets.push(mxcParts[1]);
        const dl = await fetch(
          `${homeserver}/_matrix/client/v1/media/download/${encodeURIComponent(mxcParts[0])}/${encodeURIComponent(mxcParts[1])}`,
          { headers: { Authorization: `Bearer ${bobToken}` } },
        );
        if (dl.ok) {
          const bytes = Buffer.from(await dl.arrayBuffer());
          phThumbIsJpeg = bytes.length > 32 && bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff &&
            bytes.length === Number(phThumb.size);
        }
      }
    }
    ok("video-poster: a 12 MP picture goes with its header's size and an 800x600 JPEG the browser made from the file",
      photoChip && photoEv?.content?.msgtype === "m.image" &&
        phInfo.w === PHOTO[0] && phInfo.h === PHOTO[1] && phInfo.size === photoBytes.length &&
        phThumb.mimetype === "image/jpeg" && phThumb.w === 800 && phThumb.h === 600 && phThumbIsJpeg &&
        bitmapsAfter - bitmapsBefore === 1,
      `chip=${photoChip} msgtype=${photoEv?.content?.msgtype} dims=${phInfo.w}x${phInfo.h} ` +
        `thumb=${phThumb.w}x${phThumb.h} ${phThumb.mimetype} (${phThumb.size} B, jpeg=${phThumbIsJpeg}) ` +
        `file bitmaps=${bitmapsAfter - bitmapsBefore}`);
    // The blurred preview others see until they have it (a BlurHash of 4 by 3 waves, 28 of
    // its characters), made of the same canvas as the small version.
    const isPreview = (hash) => typeof hash === "string" && /^L[0-9A-Za-z#$%*+,\-.:;=?@[\]^_{|}~]{27}$/.test(hash);
    ok("video-poster: the video and the picture go with a blurred preview, the one without a frame does not",
      isPreview(wInfo["xyz.amorgan.blurhash"]) && isPreview(phInfo["xyz.amorgan.blurhash"]) &&
        cInfo["xyz.amorgan.blurhash"] === undefined,
      `video=${isPreview(wInfo["xyz.amorgan.blurhash"])} picture=${isPreview(phInfo["xyz.amorgan.blurhash"])} ` +
        `without=${cInfo["xyz.amorgan.blurhash"] === undefined}`);
    ok("video-poster: sending a 12 MP picture grows the wasm memory by less than half of its 48 MB of pixels",
      memBefore > 0 && memAfter - memBefore < (PHOTO[0] * PHOTO[1] * 4) / 2,
      `${(memBefore / 1e6).toFixed(1)} MB -> ${(memAfter / 1e6).toFixed(1)} MB`);
  } finally {
    await genPage.close().catch(() => {});
    await videoPage.close().catch(() => {});
    const bobToken = bobAuth?.access_token;
    if (bobToken) {
      if (roomId) {
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, bobToken, {}).catch(() => {});
      }
      await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
    }
    rmSync(posterDir, { recursive: true, force: true });
  }
} else if (part("video-poster")) {
  info("the browser video-poster check (part 5a-5) needs a session page URL: skipped");
}

// --- 5a-5b. Sending a large video: the page's wasm memory (send-memory) --------------

// A 50 MB video sent in an encrypted room grew the browser's wasm memory by 27 times its
// size (1.4.3: the SDK's IndexedDB media store encodes a file it keeps as a JSON array of
// numbers, encrypted, in base64), and an iPhone killed the page. Here two files of
// 20 MB (`BIG_FILE`, the largest that still takes this way since 1.6.1; 50 MB before)
// are sent one after the other, and the growth of the wasm memory (which never shrinks)
// is held to a bound. The page's own fetch answers the upload itself (and the question
// of the limit), so the file never leaves the page (the big-upload part sends one to
// the dev homeserver); everything the page does with it before the request is real. Then a file is
// sent and the page reloaded during its upload: it ends as a send that failed, with a
// note, and nothing tries the upload again.
if (sessionUrl && part("send-memory")) {
  const homeserver = new URL(sessionUrl).origin;
  const cs = async (method, path, token, body) => {
    const headers = {};
    if (token) headers.Authorization = `Bearer ${token}`;
    if (body !== undefined) headers["Content-Type"] = "application/json";
    const res = await fetch(`${homeserver}${path}`, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const json = await res.json().catch(() => null);
    return { ok: res.ok, status: res.status, json };
  };
  // The wasm memories the page makes (as check/bench-archive.mjs), and a fetch that answers
  // the upload and the upload limit itself: an upload is held unanswered while
  // `__mrHoldUploads` is set. It counts what it saw.
  const SEND_HOOK = `(() => {
    window.__wasmMemories = [];
    const OrigMemory = WebAssembly.Memory;
    function TrackedMemory(desc) {
      const mem = new OrigMemory(desc);
      window.__wasmMemories.push(mem);
      return mem;
    }
    TrackedMemory.prototype = OrigMemory.prototype;
    WebAssembly.Memory = TrackedMemory;
    const keep = (res) => {
      const inst = res && res.instance ? res.instance : res;
      const mem = inst && inst.exports && inst.exports.memory;
      if (mem instanceof OrigMemory && !window.__wasmMemories.includes(mem)) window.__wasmMemories.push(mem);
      return res;
    };
    const origInst = WebAssembly.instantiate;
    WebAssembly.instantiate = function () { return origInst.apply(this, arguments).then(keep); };
    const origStreaming = WebAssembly.instantiateStreaming;
    if (origStreaming) {
      WebAssembly.instantiateStreaming = function () { return origStreaming.apply(this, arguments).then(keep); };
    }
    const log = window.__mrSend = { config: 0, uploads: 0, held: 0, sent: 0, firstUpload: 0, firstSent: 0, atUpload: [], atSent: [], uploadBytes: [] };
    // The wasm memory's size when an upload goes out and when its event does: where it grew.
    const wasmNow = () => window.__wasmMemories.reduce((m, mem) => Math.max(m, mem.buffer.byteLength), 0);
    // Each size the wasm memory took, and when: the steps of a send between two of the page's tasks.
    log.steps = [];
    setInterval(() => {
      const now = wasmNow();
      if (now && (log.steps.length === 0 || log.steps[log.steps.length - 1][1] !== now)) log.steps.push([Date.now(), now]);
    }, 0);
    // reqwest reads the answer's address, which a made Response lacks.
    const json = (url, body) => {
      const res = new Response(JSON.stringify(body), { status: 200, headers: { "Content-Type": "application/json" } });
      Object.defineProperty(res, "url", { value: new URL(url, location.href).href });
      return res;
    };
    // How many bytes an upload's body carries, counted a chunk at a time (no copy of it
    // kept): reqwest hands \`fetch\` a Request with the body in it.
    const bodyLength = async (input, init) => {
      const body = init && init.body != null ? init.body : input && input.body;
      if (!body) return 0;
      if (typeof body.byteLength === "number") return body.byteLength;
      if (typeof body.size === "number") return body.size;
      if (typeof body.getReader !== "function") return -1;
      const reader = body.getReader();
      let length = 0;
      for (;;) {
        const { done, value } = await reader.read();
        if (done) return length;
        length += value.byteLength;
      }
    };
    const realFetch = window.fetch.bind(window);
    window.fetch = function (input, init) {
      const url = typeof input === "string" ? input : (input && input.url) || "";
      const method = String((init && init.method) || (input && input.method) || "GET").toUpperCase();
      if (/\\/_matrix\\/(client\\/v1\\/media|media\\/v3)\\/config(\\?|$)/.test(url)) {
        log.config++;
        return Promise.resolve(json(url, { "m.upload.size": 209715200 }));
      }
      if (method === "POST" && /\\/_matrix\\/media\\/v3\\/upload(\\?|$)/.test(url)) {
        log.uploads++;
        log.firstUpload ||= Date.now();
        log.atUpload.push(wasmNow());
        if (window.__mrHoldUploads) {
          log.held++;
          return new Promise(() => {});
        }
        const uri = "mxc://localhost/sendmemory" + log.uploads + "t" + Date.now();
        return bodyLength(input, init).catch(() => -1).then((length) => {
          log.uploadBytes.push(length);
          return json(url, { content_uri: uri });
        });
      }
      const answer = realFetch(input, init);
      if (method === "PUT" && /\\/send\\/m\\.room\\.encrypted\\//.test(url)) {
        answer.then((res) => {
          if (res.ok) {
            log.sent++;
            log.firstSent ||= Date.now();
            log.atSent.push(wasmNow());
          }
        }, () => {});
      }
      return answer;
    };
  })();`;
  // SMOKE_SEND_MB: another size, for its numbers (the bounds are for large files, of
  // 20 MB and more: a send's fixed cost of some 10 to 15 MB weighs on smaller ones).
  const SIZE = Math.round(Number(process.env.SMOKE_SEND_MB || 20) * 1e6);
  const SMALL_ONE = 3_000_000;
  const dir = mkdtempSync(join(tmpdir(), "mr-send-memory-"));
  let bobAuth = null;
  let roomId = null;
  const page = await Page.open("send-memory", null, 1280, 800, "dark");
  try {
    for (const [name, size] of [["clip1.mp4", SIZE], ["clip2.mp4", SIZE], ["clip3.mp4", SMALL_ONE]]) {
      writeFileSync(join(dir, name), randomBytes(size));
    }
    await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: SEND_HOOK });
    secret("bobpass");
    bobAuth = (await cs("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user: "bob" },
      password: "bobpass",
      initial_device_display_name: "smoke send-memory setup",
    })).json;
    const bobToken = bobAuth?.access_token;
    if (bobToken) secret(bobToken);
    if (bobAuth?.device_id) secrets.push(bobAuth.device_id);
    if (bobAuth?.user_id) secrets.push(bobAuth.user_id);
    roomId = (await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Send Memory Room",
      preset: "private_chat",
      initial_state: [{
        type: "m.room.encryption",
        state_key: "",
        content: { algorithm: "m.megolm.v1.aes-sha2" },
      }],
    })).json?.room_id;
    if (roomId) secrets.push(roomId);

    const login = async () => {
      await page.waitText("Log in to Matrix", 60000);
      await page.clearField();
      await page.type(homeserver);
      await page.key("Tab", "Tab", 9);
      await page.type("bob");
      await page.key("Tab", "Tab", 9);
      await page.type("bobpass");
      await page.key("Enter", "Enter", 13);
    };
    // After the login (`fresh`) or a reload with its stores.
    const openRoom = async (fresh = true) => {
      const synced = await page.waitFor((t) => isSyncedScreen(t), "synced session for send-memory", 60000) &&
        (await (fresh ? afterLogin(page, "bob") : afterStart(page, "bob")));
      await page.key("k", "KeyK", 75, 2);
      await page.type("send memory");
      await page.waitFor(
        (t) => t.split("\n").slice(3).some((l) => l.slice(0, 24).toLowerCase().includes("send memory")),
        "filtered send memory room",
        15000,
      );
      await page.key("Enter", "Enter", 13);
      return synced && (await page.waitFor(
        (t) => t.split("\n")[0].includes("#Send Memory Room"),
        "opened send memory room",
        15000,
      ));
    };
    await page.navigate(sessionUrl);
    await login();
    const opened = await openRoom();
    const sess = await page.eval(`(() => {
      let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
      return { r, p: localStorage.getItem('mr.passphrase') };
    })()`);
    if (sess?.r) {
      secret(sess.r.store, sess.r.tokens?.access, sess.r.tokens?.refresh);
      secrets.push(sess.r.user, sess.r.device);
    }
    if (sess?.p) secret(sess.p);
    await page.cmd("DOM.enable");
    await page.cmd("Page.setInterceptFileChooserDialog", { enabled: true });

    const wasm = () => page.eval("(window.__wasmMemories || []).reduce((m, mem) => Math.max(m, mem.buffer.byteLength), 0)");
    const counts = () => page.eval("JSON.parse(JSON.stringify(window.__mrSend || {}))");
    const mb = (bytes) => `${(bytes / 1e6).toFixed(0)} MB`;
    // The most memory a page's process has taken so far (its peak resident size, of the
    // largest one): the wasm memory and the JS copies of a file together, as a phone
    // counts them. The browser runs on this machine, without a sandbox.
    const processPeak = async () => {
      const procs = (await send("SystemInfo.getProcessInfo").catch(() => null))?.processInfo ?? [];
      let peak = 0;
      for (const proc of procs.filter((p) => p.type === "renderer")) {
        try {
          const hwm = /VmHWM:\s+(\d+) kB/.exec(readFileSync(`/proc/${proc.id}/status`, "utf8"));
          if (hwm) peak = Math.max(peak, Number(hwm[1]) * 1024);
        } catch {
          // Gone, or not readable: not counted.
        }
      }
      return peak;
    };
    // Picks `name` with Alt-A and sends it with Enter: whether its chip came and went.
    const pickAndSend = async (name) => {
      // An offer that came late is put away first.
      if (!(await putAwayOffers(page, 0)).free) return false;
      const chooserP = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === page.sessionId, 15000);
      await page.key("a", "KeyA", 65, 1);
      const chooser = await chooserP.catch(() => null);
      if (!chooser) return false;
      await page.cmd("DOM.setFileInputFiles", { backendNodeId: chooser.backendNodeId, files: [join(dir, name)] });
      const chip = await page.waitFor((t) => t.includes(name) && t.includes("✕"), `${name} attached`, 60000);
      if (!chip) return false;
      picked.push(await wasm());
      entered = await page.eval("Date.now()");
      await page.key("Enter", "Enter", 13);
      return page.waitGone("✕", 60000);
    };
    let entered = 0;
    const picked = [];
    // Until the page has answered `uploads` uploads and sent `sent` events.
    const waitSent = async (uploads, sent, timeout = 240000) => {
      const end = Date.now() + timeout;
      while (Date.now() < end) {
        const c = await counts().catch(() => ({}));
        if ((c.uploads ?? 0) >= uploads && (c.sent ?? 0) >= sent) return true;
        await sleep(250);
      }
      return false;
    };

    await sleep(5000);
    const before = await wasm();
    const peak0 = await processPeak();
    const sent1 = opened && (await pickAndSend("clip1.mp4")) && (await waitSent(1, 1));
    const firstEntered = entered;
    const first = await counts().catch(() => ({}));
    const secs = (at) => (at ? `${((at - entered) / 1000).toFixed(1)} s` : "never");
    info(`send-memory: the first video's upload began ${secs(first.firstUpload)} after Enter, ` +
      `its event went out ${secs(first.firstSent)} after Enter`);
    if (!sent1) {
      // What the timeline says of it instead (the file's name and the message's state).
      const lines = (await page.text().catch(() => "")).split("\n").filter((l) => /clip1|sending|uploading|not sent/.test(l));
      info(`send-memory: the first video on the screen: ${JSON.stringify(lines.map((l) => l.trim()).slice(-4))}`);
    }
    await sleep(3000);
    const after1 = await wasm();
    const peak1 = await processPeak();
    // Said at once: a slow first send (1.4.3) may leave no time for the rest.
    info(`send-memory: after one ${mb(SIZE)} video the wasm memory is ${mb(after1)} (${mb(before)} before), ` +
      `the page's process peaked at ${mb(peak1)} (${mb(peak0)} before)`);
    const sent2 = sent1 && (await pickAndSend("clip2.mp4")) && (await waitSent(2, 2));
    await sleep(3000);
    const after2 = await wasm();
    const peak2 = await processPeak();
    const growth1 = (after1 - before) / SIZE;
    const growth2 = (after2 - before) / SIZE;
    info(`send-memory: wasm memory ${mb(before)} before, ${mb(after1)} after one ${mb(SIZE)} video ` +
      `(+${growth1.toFixed(2)}x), ${mb(after2)} after a second (+${growth2.toFixed(2)}x)`);
    const steps = await counts().catch(() => ({}));
    info(`send-memory: the wasm memory's steps (ms after the first Enter, MB): ${JSON.stringify((steps.steps ?? [])
      .filter(([t]) => t >= firstEntered - 50).map(([t, size]) => [t - firstEntered, Math.round(size / 1e6)]))}`);
    info(`send-memory: the wasm memory when each file was picked ${JSON.stringify(picked.map(mb))}, when its upload ` +
      `went out ${JSON.stringify((steps.atUpload ?? []).map(mb))}, when its event did ${JSON.stringify((steps.atSent ?? []).map(mb))}`);
    info(`send-memory: the page's process at its peak: ${mb(peak0)} before, ${mb(peak1)} after one ` +
      `(+${((peak1 - peak0) / SIZE).toFixed(2)}x), ${mb(peak2)} after a second (+${((peak2 - peak0) / SIZE).toFixed(2)}x)`);
    const counted = await counts().catch(() => ({}));
    ok(`send-memory: two ${mb(SIZE)} videos go out in an encrypted room`, sent1 && sent2,
      `${counted.uploads ?? 0} uploads, ${counted.sent ?? 0} events`);
    // Each upload carried the whole file (encrypted: as long as the file).
    const whole = (counted.uploadBytes ?? []).filter((length) => length >= SIZE).length;
    ok(`send-memory: each video's upload carries all of its ${mb(SIZE)}`, sent2 && whole >= 2,
      `upload bodies ${JSON.stringify((counted.uploadBytes ?? []).map(mb))}`);
    // 1.4.3: +27 times (and no upload begun after 4 minutes). Now some 5.3 times: the
    // picked file and the copy handed to the SDK (2 times; both let go before the upload),
    // then the SDK's own for the upload, which do not fit in the room those left: the file
    // read back, its encrypted copy (grown by doubling), the request's body.
    ok(`send-memory: one ${mb(SIZE)} video grows the wasm memory by at most 6 times its size`,
      sent1 && growth1 <= 6, `+${growth1.toFixed(2)}x`);
    // The second takes the room the first left.
    ok(`send-memory: a second one right after it grows it by at most 6.5 times one file in all`,
      sent2 && growth2 <= 6.5, `+${growth2.toFixed(2)}x`);

    // A file larger than what is kept across a reload, its upload held, and the page
    // reloaded: no upload again, and the send failed with a note.
    await page.eval("window.__mrHoldUploads = true");
    const held = sent2 && (await pickAndSend("clip3.mp4"));
    let heldSeen = false;
    for (let i = 0; i < 120 && held && !heldSeen; i++) {
      heldSeen = ((await counts().catch(() => ({}))).held ?? 0) >= 1;
      if (!heldSeen) await sleep(250);
    }
    await page.navigate(sessionUrl);
    const reopened = heldSeen && (await openRoom(false));
    // "✕ not sent: the file was lost when the page reloaded. Discard this message, then
    // attach the file again."
    const failed = reopened && (await page.waitFor(
      (t) => t.includes("clip3.mp4") && t.includes("not sent") && t.includes("reload"),
      "the reloaded send's failure", 30000));
    await sleep(8000);
    const afterReload = await counts().catch(() => ({}));
    ok("send-memory: a reload during a large file's upload ends in a failed send with a note, not another upload",
      failed && (afterReload.uploads ?? -1) === 0,
      `held=${heldSeen} reopened=${reopened} failed=${failed} uploads after reload=${afterReload.uploads}`);
    await page.screenshot("send-memory-reload.png").catch(() => {});

    // Selected, Enter (which tries a failed message again) does not try it again but says
    // what works, and no "try again" is offered on the status line. Discarded, it no
    // longer holds up the room: a message after it goes out.
    const statusLine = (t) => t.split("\n").at(-1) ?? "";
    if (failed) await page.key("ArrowUp", "ArrowUp", 38);
    await sleep(500);
    const lostStatus = statusLine(await page.text().catch(() => "")).trim();
    info(`send-memory: the status line with the lost send selected: ${JSON.stringify(lostStatus)}`);
    if (failed) await page.key("Enter", "Enter", 13);
    const notTried = failed && (await page.waitText("Not sent: the file was lost", 5000));
    const lostHints = !lostStatus.includes("try again");
    if (notTried) await page.key("Delete", "Delete", 46);
    const discarded = notTried && (await page.waitGone("not sent", 15000));
    const sentBefore = (await counts().catch(() => ({}))).sent ?? 0;
    if (discarded) {
      await page.key("Escape", "Escape", 27);
      await page.type("after the lost one");
      await page.key("Enter", "Enter", 13);
    }
    const unblocked = discarded && (await waitSent(0, sentBefore + 1, 30000));
    const afterDiscard = await counts().catch(() => ({}));
    ok("send-memory: a lost send is not offered or tried again; discarded, the room sends again",
      lostHints && notTried && discarded && unblocked && (afterDiscard.uploads ?? -1) === 0,
      `hints=${lostHints} enter=${notTried} discarded=${discarded} sent=${unblocked} uploads=${afterDiscard.uploads}`);

    // A1-2 / H3-1 / H3-2 browser check: picking three 11 MB files (33 MB total, each <= 20 MB)
    // in one batch reads ONLY the first whole into wasm (`File.prototype.arrayBuffer` called
    // once), spills the 2nd and 3rd to `Source::Picked`, uploads the spilled files strictly
    // one at a time (`maxConcurrentUploads === 1`; fails on f3a0c4d which ran both spilled
    // big uploads concurrently), and delivers all three in exact pick order.
    const SPILL_SIZE = 11_000_000;
    for (const name of ["spill1.bin", "spill2.bin", "spill3.bin"]) {
      writeFileSync(join(dir, name), Buffer.alloc(SPILL_SIZE, 0x41));
    }
    await page.eval(`(() => {
      window.__spillReads = 0;
      const origRead = File.prototype.arrayBuffer;
      File.prototype.arrayBuffer = function () { window.__spillReads++; return origRead.apply(this, arguments); };
      window.__spillXhr = { active: 0, maxConcurrent: 0, total: 0 };
      window.__spillOrigXhrOpen = XMLHttpRequest.prototype.open;
      window.__spillOrigXhrSend = XMLHttpRequest.prototype.send;
      XMLHttpRequest.prototype.open = function (method, url, ...rest) {
        this.__spillIsUpload = typeof url === "string" && url.includes("/upload");
        return window.__spillOrigXhrOpen.call(this, method, url, ...rest);
      };
      XMLHttpRequest.prototype.send = function (...args) {
        if (this.__spillIsUpload) {
          const st = window.__spillXhr;
          st.total++;
          st.active++;
          if (st.active > st.maxConcurrent) st.maxConcurrent = st.active;
          this.addEventListener("loadend", () => { st.active--; }, { once: true });
        }
        return window.__spillOrigXhrSend.apply(this, args);
      };
      return true;
    })()`);
    const sentBeforeSpill = (await counts().catch(() => ({}))).sent ?? 0;
    const spillChooserP = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === page.sessionId, 15000);
    if (unblocked) await page.key("a", "KeyA", 65, 1);
    const spillChooser = unblocked ? await spillChooserP.catch(() => null) : null;
    if (spillChooser) {
      await page.cmd("DOM.setFileInputFiles", {
        backendNodeId: spillChooser.backendNodeId,
        files: [join(dir, "spill1.bin"), join(dir, "spill2.bin"), join(dir, "spill3.bin")],
      });
    }
    const spillAttached = !!spillChooser && (await page.waitFor(
      (t) => t.includes("spill1.bin") && t.includes("spill2.bin") && t.includes("spill3.bin"),
      "all three 11 MB batch files attached",
      15000,
    ));
    const spillReads = await page.eval("window.__spillReads");
    if (spillAttached) {
      await page.key("Enter", "Enter", 13);
    }
    const spillSent = spillAttached && (await waitSent(0, sentBeforeSpill + 3, 180000));
    const spillOrderOk = spillSent && (await page.waitFor(
      (t) => {
        const i1 = t.indexOf("spill1.bin");
        const i2 = t.indexOf("spill2.bin");
        const i3 = t.indexOf("spill3.bin");
        return i1 >= 0 && i2 > i1 && i3 > i2;
      },
      "spill1/spill2/spill3 landed in pick order",
      30000,
    ));
    const spillXhr = await page.eval(`(() => {
      if (window.__spillOrigXhrOpen) {
        XMLHttpRequest.prototype.open = window.__spillOrigXhrOpen;
        delete window.__spillOrigXhrOpen;
      }
      if (window.__spillOrigXhrSend) {
        XMLHttpRequest.prototype.send = window.__spillOrigXhrSend;
        delete window.__spillOrigXhrSend;
      }
      return window.__spillXhr;
    })()`).catch(() => null);
    const spillSerialOk = !!spillXhr && spillXhr.total === 2 && spillXhr.maxConcurrent === 1;
    ok("send-memory: three 11 MB files spill past 20 MB after 1 whole read, upload serially (maxConcurrent=1), and arrive in exact pick order (A1-2/H3-1/H3-2)",
      spillAttached && spillReads === 1 && spillSent && spillOrderOk && spillSerialOk,
      `attached=${spillAttached} reads=${spillReads} sent=${spillSent} order=${spillOrderOk} xhr=${JSON.stringify(spillXhr)}`);

    // On a touch screen (a coarse pointer, as the video player's phone cap) the browser
    // sends up to 100 MiB of one file as a computer does (1.5: 64 MB): a 70 MB pick is
    // taken, and not read whole (the page holds it; it is read in slices as it is sent,
    // the big-upload part), and a 110 MB one is refused with a note.
    writeFileSync(join(dir, "clip4.mp4"), Buffer.alloc(70_000_000));
    writeFileSync(join(dir, "clip5.mp4"), Buffer.alloc(110_000_000));
    await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    const coarse = await page.eval("window.matchMedia('(pointer: coarse)').matches");
    await sleep(500);
    await page.eval(`(() => {
      window.__reads = 0;
      const read = File.prototype.arrayBuffer;
      File.prototype.arrayBuffer = function () { window.__reads++; return read.apply(this, arguments); };
      return true;
    })()`);
    const touchChooserP = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === page.sessionId, 15000);
    if (reopened) await page.key("a", "KeyA", 65, 1);
    const touchChooser = reopened ? await touchChooserP.catch(() => null) : null;
    if (touchChooser) {
      await page.cmd("DOM.setFileInputFiles", {
        backendNodeId: touchChooser.backendNodeId,
        files: [join(dir, "clip4.mp4"), join(dir, "clip5.mp4")],
      });
    }
    const touchRefused = !!touchChooser && (await page.waitText(
      "clip5.mp4 is 110 MB, too large to send from the browser (limit 104 MB)", 15000));
    const touchTaken = touchRefused && (await page.waitFor(
      (t) => t.includes("clip4.mp4") && t.includes("✕"), "clip4.mp4 attached", 15000));
    const touchReads = await page.eval("window.__reads");
    ok("send-memory: on a touch screen a 70 MB pick is taken but not read whole, a 110 MB one refused with a note",
      coarse && touchRefused && touchTaken && touchReads === 0,
      `coarse=${coarse} chooser=${!!touchChooser} refused=${touchRefused} taken=${touchTaken} reads=${touchReads}`);
    await page.screenshot("send-memory-touch-limit.png").catch(() => {});
  } finally {
    await page.close().catch(() => {});
    const bobToken = bobAuth?.access_token;
    if (bobToken) {
      if (roomId) {
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, bobToken, {}).catch(() => {});
      }
      await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
    }
    rmSync(dir, { recursive: true, force: true });
  }
} else if (part("send-memory")) {
  info("the send-memory check (part 5a-5b) needs a session page URL: skipped");
}

// --- 5a-5c. Sending a big file around the send queue (big-upload) -------------------

// A file over 20 MB (`BIG_FILE`; 50 MB in 1.6.0) is never held whole in the page: its
// slices are read, encrypted in Rust as they come and gathered in a Blob, which the page
// uploads with its own XMLHttpRequest; the message about it then goes through the send
// queue. Here bob sends a 30 MB file of random bytes (between the old cut-off and the
// new one) into an encrypted room, against the real dev homeserver (which must take
// 100 MiB: scripts/dev-homeserver.sh sets it). Checked:
// it went that way (one XHR upload of all of it, no upload of it by the SDK), its place
// in the chat said how far it was, the wasm memory hardly grew, and alice's own session,
// on another page, shows the message, downloads the file and decrypts it whole (the
// key, the counter and the hash of the slices hold). SMOKE_BIG_MB: another size.
if (sessionUrl && part("big-upload")) {
  const homeserver = new URL(sessionUrl).origin;
  const cs = async (method, path, token, body) => {
    const headers = {};
    if (token) headers.Authorization = `Bearer ${token}`;
    if (body !== undefined) headers["Content-Type"] = "application/json";
    const res = await fetch(`${homeserver}${path}`, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const json = await res.json().catch(() => null);
    return { ok: res.ok, status: res.status, json };
  };
  // The wasm memories the page makes (as send-memory does), the page's uploads by
  // XMLHttpRequest (their bodies' sizes) and by fetch (the SDK's), and the events sent.
  const BIG_HOOK = `(() => {
    window.__wasmMemories = [];
    const OrigMemory = WebAssembly.Memory;
    function TrackedMemory(desc) {
      const mem = new OrigMemory(desc);
      window.__wasmMemories.push(mem);
      return mem;
    }
    TrackedMemory.prototype = OrigMemory.prototype;
    WebAssembly.Memory = TrackedMemory;
    const keep = (res) => {
      const inst = res && res.instance ? res.instance : res;
      const mem = inst && inst.exports && inst.exports.memory;
      if (mem instanceof OrigMemory && !window.__wasmMemories.includes(mem)) window.__wasmMemories.push(mem);
      return res;
    };
    const origInst = WebAssembly.instantiate;
    WebAssembly.instantiate = function () { return origInst.apply(this, arguments).then(keep); };
    const origStreaming = WebAssembly.instantiateStreaming;
    if (origStreaming) {
      WebAssembly.instantiateStreaming = function () { return origStreaming.apply(this, arguments).then(keep); };
    }
    const log = window.__mrBig = { xhr: [], xhrDone: [], fetchUploads: 0, sent: 0, wasmPeak: 0, heapPeak: 0 };
    const wasmNow = () => window.__wasmMemories.reduce((m, mem) => Math.max(m, mem.buffer.byteLength), 0);
    setInterval(() => {
      log.wasmPeak = Math.max(log.wasmPeak, wasmNow());
      if (performance.memory) log.heapPeak = Math.max(log.heapPeak, performance.memory.usedJSHeapSize);
    }, 50);
    const upload = /\\/_matrix\\/media\\/v3\\/upload(\\?|$)/;
    const open = XMLHttpRequest.prototype.open;
    XMLHttpRequest.prototype.open = function (method, url) {
      this.__mrUpload = String(method).toUpperCase() === "POST" && upload.test(String(url));
      return open.apply(this, arguments);
    };
    const xhrSend = XMLHttpRequest.prototype.send;
    XMLHttpRequest.prototype.send = function (body) {
      if (this.__mrUpload) {
        log.xhr.push(body && typeof body.size === "number" ? body.size : -1);
        this.addEventListener("loadend", () => log.xhrDone.push(this.status));
      }
      return xhrSend.apply(this, arguments);
    };
    const realFetch = window.fetch.bind(window);
    window.fetch = function (input, init) {
      const url = typeof input === "string" ? input : (input && input.url) || "";
      const method = String((init && init.method) || (input && input.method) || "GET").toUpperCase();
      if (method === "POST" && upload.test(url)) log.fetchUploads++;
      const answer = realFetch(input, init);
      if (method === "PUT" && /\\/send\\/m\\.room\\.encrypted\\//.test(url)) {
        answer.then((res) => { if (res.ok) log.sent++; }, () => {});
      }
      return answer;
    };
  })();`;
  const SIZE = Math.round(Number(process.env.SMOKE_BIG_MB || 30) * 1e6);
  const NAME = "big-upload.bin";
  // The file's name is the user's: it must reach no console line.
  secrets.push(NAME);
  const dir = mkdtempSync(join(tmpdir(), "mr-big-upload-"));
  const original = randomBytes(SIZE);
  writeFileSync(join(dir, NAME), original);
  const originalHash = createHash("sha256").update(original).digest("hex");
  const mb = (bytes) => `${(bytes / 1e6).toFixed(1)} MB`;
  let bobAuth = null;
  let aliceAuth = null;
  let roomId = null;
  let bobPage = null;
  let alicePage = null;
  try {
    // The room: encrypted, bob's, alice in it. The setup devices log out at the end.
    const setup = async (user, password) => {
      secret(password);
      const auth = (await cs("POST", "/_matrix/client/v3/login", null, {
        type: "m.login.password",
        identifier: { type: "m.id.user", user },
        password,
        initial_device_display_name: "smoke big-upload setup",
      })).json;
      if (auth?.access_token) secret(auth.access_token);
      if (auth?.device_id) secrets.push(auth.device_id);
      if (auth?.user_id) secrets.push(auth.user_id);
      return auth;
    };
    bobAuth = await setup("bob", "bobpass");
    aliceAuth = await setup("alice", "alicepass");
    roomId = (await cs("POST", "/_matrix/client/v3/createRoom", bobAuth?.access_token, {
      name: "Big Upload Room",
      preset: "private_chat",
      invite: aliceAuth?.user_id ? [aliceAuth.user_id] : [],
      initial_state: [{
        type: "m.room.encryption",
        state_key: "",
        content: { algorithm: "m.megolm.v1.aes-sha2" },
      }],
    })).json?.room_id;
    if (roomId) secrets.push(roomId);
    const joined = !!roomId &&
      (await cs("POST", `/_matrix/client/v3/join/${encodeURIComponent(roomId)}`, aliceAuth?.access_token, {})).ok;

    // A session in a page: logged in, the room open.
    const session = async (name, user, password) => {
      const page = await Page.open(name, null, 1280, 800, "dark");
      await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: BIG_HOOK });
      await page.navigate(sessionUrl);
      await page.waitText("Log in to Matrix", 60000);
      await page.clearField();
      await page.type(homeserver);
      await page.key("Tab", "Tab", 9);
      await page.type(user);
      await page.key("Tab", "Tab", 9);
      await page.type(password);
      await page.key("Enter", "Enter", 13);
      const synced = await page.waitFor((t) => isSyncedScreen(t), `synced session for ${name}`, 60000) &&
        (await afterLogin(page, user));
      const kept = await page.eval(`(() => {
        let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
        return { r, p: localStorage.getItem('mr.passphrase') };
      })()`);
      if (kept?.r) {
        secret(kept.r.store, kept.r.tokens?.access, kept.r.tokens?.refresh);
        secrets.push(kept.r.user, kept.r.device);
      }
      if (kept?.p) secret(kept.p);
      await page.key("k", "KeyK", 75, 2);
      await page.type("big upload");
      await page.waitFor(
        (t) => t.split("\n").slice(3).some((l) => l.slice(0, 24).toLowerCase().includes("big upload")),
        `filtered big upload room for ${name}`,
        30000,
      );
      await page.key("Enter", "Enter", 13);
      const opened = synced && (await page.waitFor(
        (t) => t.split("\n")[0].includes("#Big Upload Room"),
        `opened big upload room for ${name}`,
        30000,
      ));
      return { page, opened };
    };
    // Alice's session first: the room's key reaches the devices the room has when bob sends.
    const alice = await session("big-upload-alice", "alice", "alicepass");
    alicePage = alice.page;
    const bob = await session("big-upload-bob", "bob", "bobpass");
    bobPage = bob.page;
    const big = () => bobPage.eval("JSON.parse(JSON.stringify(window.__mrBig || {}))");
    const wasm = () => bobPage.eval("(window.__wasmMemories || []).reduce((m, mem) => Math.max(m, mem.buffer.byteLength), 0)");
    const heap = () => bobPage.eval("performance.memory ? performance.memory.usedJSHeapSize : 0");
    // The renderer processes' peak resident size, as send-memory reads it.
    const processPeak = async () => {
      const procs = (await send("SystemInfo.getProcessInfo").catch(() => null))?.processInfo ?? [];
      let peak = 0;
      for (const proc of procs.filter((p) => p.type === "renderer")) {
        try {
          const hwm = /VmHWM:\s+(\d+) kB/.exec(readFileSync(`/proc/${proc.id}/status`, "utf8"));
          if (hwm) peak = Math.max(peak, Number(hwm[1]) * 1024);
        } catch {
          // Gone, or not readable: not counted.
        }
      }
      return peak;
    };

    await sleep(5000);
    const wasmBefore = await wasm();
    const heapBefore = await heap();
    const peakBefore = await processPeak();
    await bobPage.cmd("DOM.enable");
    await bobPage.cmd("Page.setInterceptFileChooserDialog", { enabled: true });
    // An offer that came late is put away first.
    const ready = bob.opened && alice.opened && joined &&
      (await putAwayOffers(bobPage, 0)).free && (await putAwayOffers(alicePage, 0)).free;
    const chooserP = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === bobPage.sessionId, 15000);
    if (ready) await bobPage.key("a", "KeyA", 65, 1);
    const chooser = ready ? await chooserP.catch(() => null) : null;
    if (chooser) {
      await bobPage.cmd("DOM.setFileInputFiles", { backendNodeId: chooser.backendNodeId, files: [join(dir, NAME)] });
    }
    const chip = !!chooser && (await bobPage.waitFor((t) => t.includes(NAME) && t.includes("✕"), `${NAME} attached`, 60000));
    const entered = Date.now();
    if (chip) await bobPage.key("Enter", "Enter", 13);
    // Its place in the chat says how far it is, until its message is in the queue.
    const seen = new Set();
    let gone = false;
    const end = Date.now() + 300000;
    while (chip && Date.now() < end) {
      const t = await bobPage.text().catch(() => "");
      for (const match of t.matchAll(/encrypting…|uploading \d+%/g)) seen.add(match[0]);
      const c = await big().catch(() => ({}));
      if ((c.xhrDone ?? []).length > 0 && (c.sent ?? 0) >= 1 && !/encrypting…|uploading \d+%/.test(t)) {
        gone = true;
        break;
      }
      await sleep(100);
    }
    const took = ((Date.now() - entered) / 1000).toFixed(1);
    await sleep(3000);
    const counted = await big().catch(() => ({}));
    const wasmAfter = await wasm();
    const heapAfter = await heap();
    const peakAfter = await processPeak();
    info(`big-upload: a ${mb(SIZE)} file went out in ${took} s; shown on its way: ${JSON.stringify([...seen].slice(0, 6))}` +
      `${seen.size > 6 ? ` and ${seen.size - 6} more` : ""}`);
    info(`big-upload: wasm memory ${mb(wasmBefore)} before, ${mb(wasmAfter)} after (peak ${mb(counted.wasmPeak ?? 0)}); ` +
      `JS heap (performance.memory, ${heapBefore || heapAfter ? "rounded by the browser" : "not available"}) ` +
      `${mb(heapBefore)} before, ${mb(heapAfter)} after (peak ${mb(counted.heapPeak ?? 0)}); ` +
      `the renderer's peak ${mb(peakBefore)} before, ${mb(peakAfter)} after`);
    info(`big-upload: XHR upload bodies ${JSON.stringify((counted.xhr ?? []).map(mb))}, answered ` +
      `${JSON.stringify(counted.xhrDone ?? [])}; uploads by fetch: ${counted.fetchUploads ?? 0}; events sent: ${counted.sent ?? 0}`);
    ok(`big-upload: a ${mb(SIZE)} file goes around the send queue, in one XHR upload of all of it`,
      chip && (counted.xhr ?? []).length === 1 && counted.xhr[0] === SIZE &&
        (counted.xhrDone ?? [])[0] === 200 && (counted.fetchUploads ?? -1) === 0,
      `opened=${bob.opened}/${alice.opened} joined=${joined} ready=${ready} chooser=${!!chooser} ` +
        `chip=${chip} xhr=${JSON.stringify(counted.xhr)} answers=${JSON.stringify(counted.xhrDone)} fetch=${counted.fetchUploads}`);
    ok("big-upload: its place in the chat says encrypting, then how far the upload is, then goes",
      seen.has("encrypting…") && [...seen].some((s) => s.startsWith("uploading")) && gone,
      `seen=${JSON.stringify([...seen].slice(0, 4))} gone=${gone}`);
    // The old way grew it by some 5 times the file (send-memory); slices of 2 MiB take
    // a few MB. Held to a quarter of the file.
    const growth = Math.max(wasmAfter, counted.wasmPeak ?? 0) - wasmBefore;
    ok(`big-upload: the wasm memory grows by a quarter of the file at most (${mb(SIZE / 4)})`,
      gone && growth <= SIZE / 4, `+${mb(growth)}`);
    await bobPage.screenshot("big-upload-sent.png").catch(() => {});

    // Alice's session: the message shows, and "Download original" gets the file
    // decrypted, byte for byte (the decryption checks the hash over all of it).
    const shown = gone && (await alicePage.waitText(NAME, 60000));
    let saved = null;
    let completed = null;
    if (shown && downloadsDir) {
      await send("Browser.setDownloadBehavior", {
        behavior: "allow",
        browserContextId: alicePage.browserContextId,
        downloadPath: downloadsDir,
        eventsEnabled: true,
      });
      const at = await alicePage.find(NAME, 26);
      if (at) {
        await alicePage.click(at[0], at[1]);
        await sleep(100);
        await alicePage.key("m", "KeyM", 77, 0, "m");
        const menuUp = await alicePage.waitFor((t) => t.includes("Download original"), "file message menu", 5000);
        const savePt = menuUp ? await alicePage.find("Download original", 26) : null;
        if (savePt) {
          const completedP = waitEvent(
            "Browser.downloadProgress",
            (d) => d.params.state === "completed" || d.params.state === "canceled",
            180000,
          );
          await alicePage.click(savePt[0], savePt[1]);
          completed = await completedP.catch(() => null);
        }
      }
      const path = join(downloadsDir, NAME);
      saved = existsSync(path) ? createHash("sha256").update(readFileSync(path)).digest("hex") : null;
      rmSync(path, { force: true });
    } else if (shown) {
      info("big-upload: no SMOKE_DOWNLOADS folder: alice's download is not checked");
    }
    ok("big-upload: another session shows it, downloads it and decrypts it whole",
      shown && completed?.state === "completed" && saved === originalHash,
      `shown=${shown} download=${completed?.state ?? "-"} same=${saved === originalHash}`);
    await alicePage.screenshot("big-upload-received.png").catch(() => {});
  } finally {
    await bobPage?.close().catch(() => {});
    await alicePage?.close().catch(() => {});
    for (const auth of [bobAuth, aliceAuth]) {
      const token = auth?.access_token;
      if (!token) continue;
      if (roomId) {
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, token, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, token, {}).catch(() => {});
      }
      await cs("POST", "/_matrix/client/v3/logout", token, {}).catch(() => {});
    }
    rmSync(dir, { recursive: true, force: true });
  }
} else if (part("big-upload")) {
  info("the big-upload check (part 5a-5c) needs a session page URL: skipped");
}

// --- 5a-6. Browser video playback overlay (Task 235) ---------------------------------

if (sessionUrl && part("video")) {
  const homeserver = new URL(sessionUrl).origin;
  const b64url = (buf) => buf.toString("base64").replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  const b64std = (buf) => buf.toString("base64").replace(/=+$/, "");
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
  const makeSilentWav = (ms = 200) => {
    const rate = 8000;
    const samples = Math.floor((rate * ms) / 1000);
    const buf = Buffer.alloc(44 + samples);
    buf.write("RIFF", 0);
    buf.writeUInt32LE(36 + samples, 4);
    buf.write("WAVEfmt ", 8);
    buf.writeUInt32LE(16, 16);
    buf.writeUInt16LE(1, 20);
    buf.writeUInt16LE(1, 22);
    buf.writeUInt32LE(rate, 24);
    buf.writeUInt32LE(rate, 28);
    buf.writeUInt16LE(1, 32);
    buf.writeUInt16LE(8, 34);
    buf.write("data", 36);
    buf.writeUInt32LE(samples, 40);
    buf.fill(0x80, 44);
    return buf;
  };
  const VIDEO_PLAY_WATCH = `(() => {
    const log = window.__mrVidPlay = {
      plays: [],
      created: [],
      revoked: [],
      resizes: 0,
      syntheticResize: false,
      rafCallbacks: 0,
      mediaFetches: 0,
      holdNext: false,
      held: [],
      titleMutations: 0,
      msgMutations: 0,
      noticeMutations: 0,
      downloads: [],
      tabDefaultPrevented: [],
    };
    const origRaf = window.requestAnimationFrame.bind(window);
    window.requestAnimationFrame = function (cb) {
      return origRaf(function (ts) {
        log.rafCallbacks += 1;
        return cb(ts);
      });
    };
    window.addEventListener("resize", () => {
      if (!log.syntheticResize) log.resizes += 1;
    });
    window.addEventListener("keydown", (e) => {
      if (e.key === "Tab" && !e.ctrlKey && !e.altKey && !e.metaKey) {
        log.tabDefaultPrevented.push(e.defaultPrevented);
      }
    }, false);
    const origAnchorClick = HTMLAnchorElement.prototype.click;
    HTMLAnchorElement.prototype.click = function () {
      if (this.hasAttribute("download")) {
        log.downloads.push({ name: this.getAttribute("download") || "", href: this.getAttribute("href") || "" });
        return;
      }
      return origAnchorClick.call(this);
    };
    const watchNodes = () => {
      const pairs = [
        ["video-title", "titleMutations"],
        ["video-message", "msgMutations"],
        ["video-notice", "noticeMutations"],
      ];
      for (const [id, key] of pairs) {
        const el = document.getElementById(id);
        if (!el || el.__mrObserved) continue;
        el.__mrObserved = true;
        new MutationObserver(() => { log[key] += 1; })
          .observe(el, {
            childList: true,
            characterData: true,
            subtree: true,
            attributes: true,
            attributeFilter: ["hidden"],
          });
      }
    };
    if (document.readyState === "loading") {
      document.addEventListener("DOMContentLoaded", watchNodes, { once: true });
    } else {
      watchNodes();
    }
    const origFetch = window.fetch.bind(window);
    window.fetch = function (input, init) {
      const url = typeof input === "string" ? input : (input && input.url) || "";
      const signal = (init && init.signal) || (input && typeof input === "object" && input.signal) || null;
      if (/\\/media\\/(?:v3\\/)?download\\//.test(url)) {
        log.mediaFetches += 1;
        if (log.holdNext) {
          log.holdNext = false;
          let release;
          const gate = new Promise((resolve) => { release = resolve; });
          const rec = { aborted: !!(signal && signal.aborted), release };
          log.held.push(rec);
          if (signal) {
            signal.addEventListener("abort", () => { rec.aborted = true; }, { once: true });
          }
          return gate.then(() => {
            if (signal && signal.aborted) {
              rec.aborted = true;
              return Promise.reject(new DOMException("Aborted", "AbortError"));
            }
            return origFetch(input, init);
          });
        }
      }
      return origFetch(input, init);
    };
    const create = URL.createObjectURL;
    URL.createObjectURL = function (object) {
      const url = create.call(URL, object);
      log.created.push({ url, type: (object && object.type) || "" });
      return url;
    };
    const revoke = URL.revokeObjectURL;
    URL.revokeObjectURL = function (url) {
      log.revoked.push(url);
      return revoke.call(URL, url);
    };
    const play = HTMLMediaElement.prototype.play;
    HTMLMediaElement.prototype.play = function () {
      if (this.id === "video-player") {
        const made = log.created.find((c) => c.url === this.src);
        log.plays.push({
          type: made ? made.type : (this.src ? "other" : "none"),
          active: navigator.userActivation ? navigator.userActivation.isActive : null,
        });
      }
      return play.call(this);
    };
  })();`;
  const vidState = (page) => page.eval(`(() => {
    const log = window.__mrVidPlay || {
      plays: [], created: [], revoked: [], resizes: 0, rafCallbacks: 0, mediaFetches: 0, held: [],
      titleMutations: 0, msgMutations: 0, noticeMutations: 0, downloads: [], tabDefaultPrevented: [],
    };
    const overlay = document.getElementById("video-overlay");
    const card = document.getElementById("video-card");
    const titleEl = document.getElementById("video-title");
    const player = document.getElementById("video-player");
    const msg = document.getElementById("video-message");
    const noticeEl = document.getElementById("video-notice");
    const dl = document.getElementById("video-download");
    const ms = navigator.mediaSession;
    const active = document.activeElement;
    const revokedSet = new Set(log.revoked);
    // Not the silent WAV that unlocks playback, nor the room pictures' PNGs (1.6.1: each
    // avatar is an <img> on a blob: URL of its own, kept while it may be shown again).
    const nonSilent = log.created.filter((c) => c.type !== "audio/wav" && c.type !== "image/png");
    const vidUrls = log.created.filter((c) => /^video\\//i.test(c.type));
    const oRect = overlay && !overlay.hidden ? overlay.getBoundingClientRect() : null;
    const cRect = card && overlay && !overlay.hidden ? card.getBoundingClientRect() : null;
    const tRect = titleEl && overlay && !overlay.hidden ? titleEl.getBoundingClientRect() : null;
    return {
      overlayVisible: !!overlay && !overlay.hidden,
      failed: !!overlay && overlay.classList.contains("mr-video-failed"),
      tap: !!overlay && overlay.classList.contains("mr-video-tap"),
      covered: !!overlay && overlay.classList.contains("mr-video-covered"),
      ariaBusy: overlay ? overlay.getAttribute("aria-busy") : null,
      ariaModal: overlay ? overlay.getAttribute("aria-modal") : null,
      ariaHidden: overlay ? overlay.getAttribute("aria-hidden") : null,
      inert: !!overlay && overlay.hasAttribute("inert"),
      activeId: active ? active.id : null,
      focusInOverlay: !!(overlay && active && overlay.contains(active)),
      playerHidden: !!player && player.classList.contains("mr-video-hidden"),
      hasSrc: !!player && player.hasAttribute("src"),
      controls: !!player && player.controls,
      playsInline: !!player && (player.playsInline || player.hasAttribute("playsinline")),
      readyState: player ? player.readyState : 0,
      videoWidth: player ? player.videoWidth : 0,
      videoHeight: player ? player.videoHeight : 0,
      paused: player ? player.paused : true,
      ended: player ? player.ended : false,
      t: player ? player.currentTime : -1,
      message: msg && !msg.hidden ? (msg.textContent || "") : "",
      downloadVisible: !!dl && !dl.hidden,
      title: ms && ms.metadata ? ms.metadata.title : null,
      artist: ms && ms.metadata ? ms.metadata.artist : null,
      playback: ms ? ms.playbackState : null,
      plays: log.plays,
      videoTypes: vidUrls.map((c) => c.type),
      videoUrlsCreated: vidUrls.length,
      videoUrlsRevoked: vidUrls.filter((c) => revokedSet.has(c.url)).length,
      nonSilentCreated: nonSilent.length,
      nonSilentRevoked: nonSilent.filter((c) => revokedSet.has(c.url)).length,
      resizes: log.resizes,
      rafCallbacks: log.rafCallbacks,
      mediaFetches: log.mediaFetches,
      heldCount: log.held.length,
      heldAborted: log.held.map((h) => h.aborted),
      overlayTitle: titleEl ? (titleEl.textContent || "") : "",
      overlayNotice: noticeEl && !noticeEl.hidden ? (noticeEl.textContent || "") : "",
      titleMutations: log.titleMutations,
      msgMutations: log.msgMutations,
      noticeMutations: log.noticeMutations,
      downloads: log.downloads,
      tabDefaultPrevented: log.tabDefaultPrevented,
      scrollX: window.scrollX,
      scrollY: window.scrollY,
      overlayRect: oRect ? { top: oRect.top, left: oRect.left, right: oRect.right, bottom: oRect.bottom } : null,
      cardRect: cRect ? { top: cRect.top, left: cRect.left, right: cRect.right, bottom: cRect.bottom } : null,
      titleRect: tRect ? { top: tRect.top, left: tRect.left, right: tRect.right, bottom: tRect.bottom } : null,
    };
  })()`);
  const waitVid = async (page, pred, timeout = 15000) => {
    const end = Date.now() + timeout;
    let s = null;
    while (Date.now() < end) {
      s = await vidState(page).catch(() => null);
      if (s && pred(s)) return s;
      await sleep(100);
    }
    return s;
  };
  // Of the videos' blob URLs, those made after the first `since`: how many, and how many
  // of them are revoked. A download's own URL, made before, is revoked a minute after it,
  // whenever that falls, so counts over all of them would not tell.
  const videoBlobsSince = (page, since) => page.eval(`(() => {
    const log = window.__mrVidPlay;
    if (!log) return null;
    const revoked = new Set(log.revoked);
    const made = log.created.filter((c) => /^video\\//i.test(c.type)).slice(${since});
    return { made: made.length, revoked: made.filter((c) => revoked.has(c.url)).length };
  })()`);
  const waitVideoBlobsSince = async (page, since, pred, timeout = 5000) => {
    const end = Date.now() + timeout;
    let b = null;
    while (Date.now() < end) {
      b = await videoBlobsSince(page, since).catch(() => null);
      if (b && pred(b)) return b;
      await sleep(100);
    }
    return b;
  };
  // Task 235d (B1): force `count` real app draw()/VideoOut::sync() frames via window
  // resize (`shell.ask_frame()`) and count executed requestAnimationFrame callbacks so
  // live-region dedupe checks never pass on an idle screen.
  const forceSteadyFrames = async (page, count = 2) => {
    const start = (await vidState(page)).rafCallbacks;
    for (let i = 1; i <= count; i++) {
      await page.eval(`(() => {
        window.__mrVidPlay.syntheticResize = true;
        try { window.dispatchEvent(new Event("resize")); }
        finally { window.__mrVidPlay.syntheticResize = false; }
      })()`);
      await waitVid(page, (s) => s.rafCallbacks >= start + i, 2000);
    }
    return (await vidState(page)).rafCallbacks - start;
  };
  const selectMsg = async (page, needle) => {
    await page.key("2", "Digit2", 50, 1); // Alt-2 -> timeline
    await sleep(100);
    await page.key("End", "End", 35);
    await sleep(100);
    const pos = await page.find(needle);
    if (!pos) return false;
    await page.click(pos[0], pos[1]);
    return true;
  };

  let bobAuth = null;
  let roomId = null;
  const genPage = await Page.open("vid-play-gen", "about:blank", 640, 480, "dark");
  const deskPage = await Page.open("video-desktop", null, 1280, 800, "dark");
  const phonePage = await Page.open("video-phone", null, 390, 844, "dark");
  try {
    const webmB64 = await genPage.eval(`(async () => {
      const c = document.createElement("canvas");
      c.width = 320;
      c.height = 240;
      const ctx = c.getContext("2d");
      const paint = (i) => {
        ctx.fillStyle = i % 2 === 0 ? "#24476b" : "#c85a32";
        ctx.fillRect(0, 0, c.width, c.height);
        ctx.fillStyle = "#f4f1ea";
        ctx.fillRect(20 + (i * 12) % 200, 60, 80, 80);
      };
      paint(0);
      const stream = c.captureStream(15);
      const mime = MediaRecorder.isTypeSupported("video/webm;codecs=vp8")
        ? "video/webm;codecs=vp8"
        : "video/webm";
      const rec = new MediaRecorder(stream, { mimeType: mime });
      const chunks = [];
      rec.ondataavailable = (e) => { if (e.data && e.data.size > 0) chunks.push(e.data); };
      const stopped = new Promise((resolve) => { rec.onstop = resolve; });
      rec.start();
      for (let i = 1; i <= 28; i++) {
        await new Promise((r) => setTimeout(r, 100));
        paint(i);
      }
      rec.stop();
      await stopped;
      stream.getTracks().forEach((t) => t.stop());
      const buf = new Uint8Array(await new Blob(chunks, { type: "video/webm" }).arrayBuffer());
      let bin = "";
      for (let i = 0; i < buf.length; i++) bin += String.fromCharCode(buf[i]);
      return btoa(bin);
    })()`);
    await genPage.close().catch(() => {});
    const webmBytes = Buffer.from(webmB64 || "", "base64");

    // Generate a real H.264/AAC QuickTime .mov (ftypqt  ) when ffmpeg + libx264 are present,
    // so we prove Chromium (where canPlayType("video/quicktime") === "") plays it via the
    // video/mp4 Blob fallback.
    let movBytes = null;
    const movDir = mkdtempSync(join(tmpdir(), "mr-smoke-mov-"));
    try {
      const movPath = join(movDir, "clip.mov");
      execFileSync("ffmpeg", [
        "-y", "-hide_banner", "-loglevel", "error",
        "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=15:duration=2.0",
        "-f", "lavfi", "-i", "anullsrc=r=44100:cl=mono",
        "-t", "2.0",
        "-c:v", "libx264", "-pix_fmt", "yuv420p", "-profile:v", "baseline", "-movflags", "+faststart",
        "-c:a", "aac", "-shortest",
        "-f", "mov", movPath,
      ], { stdio: "ignore", timeout: 20000 });
      const buf = readFileSync(movPath);
      if (buf.length > 256 && buf.subarray(4, 12).toString("ascii") === "ftypqt  ") {
        movBytes = buf;
      }
    } catch (_) {
      movBytes = null;
    } finally {
      rmSync(movDir, { recursive: true, force: true });
    }

    // 10e: watch room name and every video fixture file name in the console privacy sweep.
    secrets.push(
      "Video Play Room",
      "demo-clip.webm",
      "clip.mov",
      "broken.webm",
      "no-track.bin",
      "legacy.avi",
      "slow-cancel.webm",
      "phone-big.webm",
      "giant.webm",
    );

    secret("bobpass");
    bobAuth = (await cs("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user: "bob" },
      password: "bobpass",
      initial_device_display_name: "smoke video setup",
    })).json;
    const bobToken = bobAuth?.access_token;
    if (bobToken) secret(bobToken);
    if (bobAuth?.device_id) secrets.push(bobAuth.device_id);
    if (bobAuth?.user_id) secrets.push(bobAuth.user_id);
    const created = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Video Play Room",
      preset: "private_chat",
    });
    roomId = created.json?.room_id;
    if (roomId) secrets.push(roomId);

    const uploadEncryptedVideo = async (txn, filename, bytes, info) => {
      const keyBytes = randomBytes(32);
      const ivBytes = Buffer.concat([randomBytes(8), Buffer.alloc(8)]);
      const cipher = createCipheriv("aes-256-ctr", keyBytes, ivBytes);
      const ciphertext = Buffer.concat([cipher.update(bytes), cipher.final()]);
      const up = await cs("POST", `/_matrix/media/v3/upload?filename=${encodeURIComponent(filename)}`,
        bobToken, ciphertext, "application/octet-stream");
      const mxc = up.json?.content_uri;
      if (mxc) secrets.push(mxc.replace(/^mxc:\/\/[^/]+\//, ""));
      secret(b64url(keyBytes));
      return cs("PUT",
        `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/send/m.room.message/${txn}`,
        bobToken, {
          msgtype: "m.video",
          body: filename,
          file: {
            url: mxc,
            key: { kty: "oct", key_ops: ["encrypt", "decrypt"], alg: "A256CTR", k: b64url(keyBytes), ext: true },
            iv: b64std(ivBytes),
            hashes: { sha256: b64std(createHash("sha256").update(ciphertext).digest()) },
            v: "v2",
          },
          info,
        });
    };

    const corruptWebm = Buffer.concat([
      Buffer.from([0x1a, 0x45, 0xdf, 0xa3, 0x9f, 0x42, 0x82, 0x84]),
      Buffer.from("webm-not-a-valid-stream-at-all"),
    ]);
    const audioOnlyWav = makeSilentWav(250);
    const sentGood = roomId && webmBytes.length > 256
      ? await uploadEncryptedVideo("vid-good", "demo-clip.webm", webmBytes, {
        mimetype: "video/webm", size: webmBytes.length, w: 320, h: 240,
      }) : { ok: false };
    const sentMov = !movBytes ? { ok: true }
      : (roomId ? await uploadEncryptedVideo("vid-mov", "clip.mov", movBytes, {
        mimetype: "video/quicktime", size: movBytes.length, w: 320, h: 240,
      }) : { ok: false });
    const sentBad = roomId ? await uploadEncryptedVideo("vid-bad", "broken.webm", corruptWebm, {
      mimetype: "video/webm", size: corruptWebm.length,
    }) : { ok: false };
    const sentAudioOnly = roomId ? await uploadEncryptedVideo("vid-zero", "no-track.bin", audioOnlyWav, {
      size: audioOnlyWav.length,
    }) : { ok: false };
    // 10c: upload VALID WebM bytes labelled video/x-msvideo so removing the pre-fetch refusal
    // would actually fetch and decode the clip instead of failing on sniff.
    const sentAvi = roomId && webmBytes.length > 256
      ? await uploadEncryptedVideo("vid-avi", "legacy.avi", webmBytes, {
        mimetype: "video/x-msvideo", size: webmBytes.length,
      }) : { ok: false };
    const sentSlow = roomId && webmBytes.length > 256
      ? await uploadEncryptedVideo("vid-slow", "slow-cancel.webm", webmBytes, {
        mimetype: "video/webm", size: webmBytes.length, w: 320, h: 240,
      }) : { ok: false };
    const sentPhoneBig = roomId ? await uploadEncryptedVideo("vid-pbig", "phone-big.webm", Buffer.from("x"), {
      mimetype: "video/webm", size: 150_000_000,
    }) : { ok: false };
    const sentGiant = roomId ? await uploadEncryptedVideo("vid-giant", "giant.webm", Buffer.from("x"), {
      mimetype: "video/webm", size: 300_000_000,
    }) : { ok: false };
    ok("video: encrypted video fixtures posted to test room",
      !!(sentGood.ok && sentMov.ok && sentBad.ok && sentAudioOnly.ok && sentAvi.ok && sentSlow.ok && sentPhoneBig.ok && sentGiant.ok),
      `webm=${webmBytes.length} B mov=${movBytes ? movBytes.length : "none"}`);

    const loginAndOpen = async (page) => {
      await page.navigate(sessionUrl);
      await page.waitText("Log in to Matrix", 60000);
      await page.clearField();
      await page.type(homeserver);
      await page.key("Tab", "Tab", 9);
      await page.type("bob");
      await page.key("Tab", "Tab", 9);
      await page.type("bobpass");
      await page.key("Enter", "Enter", 13);
      await page.waitFor((t) => isSyncedScreen(t), "synced session for video", 60000);
      // What bob's account puts over everything by itself (OFFERS) goes away first,
      // or it takes the room filter's keys.
      await afterLogin(page, "bob");
      const sess = await page.eval(`(() => {
        let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
        return { r, p: localStorage.getItem('mr.passphrase') };
      })()`);
      if (sess?.r) {
        secret(sess.r.store, sess.r.tokens?.access, sess.r.tokens?.refresh);
        secrets.push(sess.r.user, sess.r.device);
      }
      if (sess?.p) secret(sess.p);
      await page.key("k", "KeyK", 75, 2);
      await page.type("video play");
      await page.waitFor(
        (t) => t.split("\n").slice(3).some((l) => l.slice(0, 24).toLowerCase().includes("video play")),
        "filtered video play room",
        15000,
      );
      await page.key("Enter", "Enter", 13);
      await page.waitFor(
        (t) => t.split("\n").slice(0, 3).some((l) => l.includes("Video Play Room")),
        "opened video play room",
        15000,
      );
      await page.waitText("giant.webm", 15000);
    };

    // Desktop checks.
    await deskPage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: VIDEO_PLAY_WATCH });
    await loginAndOpen(deskPage);

    // 10a: select demo-clip.webm and open its message menu -> offers "Play video" and
    // "Download original" (never "View picture").
    await deskPage.key("2", "Digit2", 50, 1);
    await sleep(150);
    for (let i = 0; i < 12; i++) {
      await deskPage.key("ArrowUp", "ArrowUp", 38);
      await sleep(40);
    }
    await deskPage.key("m", "KeyM", 77, 0, "m");
    const menuUp = await deskPage.waitFor(
      (t) => t.includes("Play video") && t.includes("Download original"),
      "video message menu",
      5000,
    );
    const menuText = await deskPage.text();
    ok("video: message context menu offers Play video and Download original (not View picture)",
      !!menuUp && menuText.includes("Play video") && menuText.includes("Download original") &&
        !menuText.includes("View picture"),
      `menuUp=${!!menuUp}`);
    await deskPage.key("Escape", "Escape", 27);
    await sleep(150);

    // Open demo-clip.webm with `o` -> unlocks synchronously in gesture, decrypts, decodes 320x240, plays.
    await deskPage.key("o", "KeyO", 79, 0, "o");
    const playing = await waitVid(deskPage,
      (s) => s.overlayVisible && !s.playerHidden && s.videoWidth === 320 && s.videoHeight === 240 && (s.t > 0 || s.ended),
      15000);
    const unlockPlay = playing?.plays?.[0];
    const realPlay = playing?.plays?.find((p) => p.type === "video/webm");
    ok("video: unlocks in gesture, opens over chat with controls/playsinline, decodes and plays encrypted WebM",
      !!playing && playing.overlayVisible && !playing.playerHidden && !playing.failed &&
        playing.controls && playing.playsInline &&
        playing.videoWidth === 320 && playing.videoHeight === 240 && (playing.t > 0 || playing.ended) &&
        unlockPlay?.type === "audio/wav" && unlockPlay?.active === true && !!realPlay,
      JSON.stringify({
        vis: playing?.overlayVisible, hidden: playing?.playerHidden,
        dims: `${playing?.videoWidth}x${playing?.videoHeight}`, t: playing?.t, ended: playing?.ended,
        unlock: unlockPlay, real: realPlay,
      }));
    ok("video: Media Session exposes only generic Video / matrix-rat metadata",
      playing?.title === "Video" && playing?.artist === "matrix-rat",
      `title=${playing?.title} artist=${playing?.artist}`);

    // Finding #7 + N2: #video-player gets focus when visible, Tab stays native (not
    // preventDefault'd, so Chromium's <video controls> buttons stay keyboard-reachable),
    // and focusin pulls focus back into #video-overlay when focus escapes outside it.
    await deskPage.eval(`window.__mrVidPlay.tabDefaultPrevented = [];`);
    await deskPage.key("Tab", "Tab", 9);
    await sleep(60);
    const afterFirstTab = await vidState(deskPage);
    // Focus leaving the overlay forward lands on #video-close; after Shift+Tab, on #video-download.
    const reclaimedFwd = await deskPage.eval(`(() => {
      const term = document.getElementById("term");
      term.tabIndex = 0;
      term.focus();
      const id = document.activeElement ? document.activeElement.id : null;
      term.removeAttribute("tabindex");
      return id;
    })()`);
    await deskPage.key("Tab", "Tab", 9, 8); // Shift+Tab records reverse direction natively
    await sleep(40);
    const reclaimedBack = await deskPage.eval(`(() => {
      const term = document.getElementById("term");
      term.tabIndex = 0;
      term.focus();
      const id = document.activeElement ? document.activeElement.id : null;
      term.removeAttribute("tabindex");
      return id;
    })()`);
    const tabFlags = (await vidState(deskPage)).tabDefaultPrevented;
    await deskPage.eval(`document.getElementById("video-player")?.focus();`);
    await sleep(40);
    ok("video: focuses #video-player, keeps Tab native for <video controls>, and reclaims escaped focus via focusin",
      playing?.activeId === "video-player" &&
        tabFlags.length >= 2 && tabFlags.every((p) => p === false) &&
        afterFirstTab.focusInOverlay &&
        reclaimedFwd === "video-close" &&
        reclaimedBack === "video-download",
      JSON.stringify({
        initial: playing?.activeId, afterFirstTab: afterFirstTab.activeId,
        tabFlags, reclaimedFwd, reclaimedBack,
      }));

    // Help popup over video marks overlay aria-modal=false, aria-hidden=true, inert and blurs it.
    await deskPage.key("F1", "F1", 112);
    const covered = await waitVid(deskPage, (s) => s.covered && s.inert, 5000);
    await deskPage.key("Escape", "Escape", 27);
    const uncovered = await waitVid(deskPage, (s) => !s.covered && !s.inert, 5000);
    ok("video: covering modal sets aria-modal=false, aria-hidden=true, inert and restores focus on close",
      !!covered && covered.covered && covered.ariaModal === "false" && covered.ariaHidden === "true" &&
        covered.inert && !covered.focusInOverlay &&
        !!uncovered && !uncovered.covered && uncovered.ariaModal === "true" &&
        uncovered.ariaHidden === null && !uncovered.inert && uncovered.activeId === "video-player",
      JSON.stringify({
        cov: covered && { modal: covered.ariaModal, hidden: covered.ariaHidden, inert: covered.inert, inOv: covered.focusInOverlay },
        unc: uncovered && { modal: uncovered.ariaModal, hidden: uncovered.ariaHidden, inert: uncovered.inert, active: uncovered.activeId },
      }));

    // 10b: visibilitychange(hidden) pauses an actively playing clip (require before === false).
    const pausedOnHide = await deskPage.eval(`(async () => {
      const p = document.getElementById("video-player");
      if (p.ended || p.paused || p.currentTime > 1.8) {
        p.currentTime = 0;
        await p.play();
      }
      const before = p.paused;
      Object.defineProperty(document, "hidden", { configurable: true, get: () => true });
      document.dispatchEvent(new Event("visibilitychange"));
      const after = p.paused;
      delete document.hidden;
      document.dispatchEvent(new Event("visibilitychange"));
      return { before, after, ended: p.ended, overlayOpen: !document.getElementById("video-overlay").hidden };
    })()`);
    ok("video: pauses actively playing clip on visibilitychange(hidden) and keeps overlay open",
      pausedOnHide.before === false && pausedOnHide.after === true && pausedOnHide.overlayOpen === true,
      JSON.stringify(pausedOnHide));

    // Esc closes overlay, stops playback, revokes blob URL, clears Media Session, 0 resize events (#5).
    const beforeEsc = await vidState(deskPage);
    await deskPage.key("Escape", "Escape", 27);
    const afterEsc = await waitVid(deskPage,
      (s) => !s.overlayVisible && !s.hasSrc && s.videoUrlsCreated === s.videoUrlsRevoked, 8000);
    await sleep(150);
    const afterEscSettled = await vidState(deskPage);
    ok("video: Esc closes overlay, clears src, revokes blob URL, clears Media Session, 0 resizes, scroll (0,0)",
      !!afterEsc && !afterEsc.overlayVisible && !afterEsc.hasSrc &&
        afterEsc.videoUrlsCreated === 1 && afterEsc.videoUrlsRevoked === 1 &&
        afterEsc.title === null && afterEsc.scrollX === 0 && afterEsc.scrollY === 0 &&
        afterEscSettled.resizes === beforeEsc.resizes,
      JSON.stringify({
        vis: afterEsc?.overlayVisible, src: afterEsc?.hasSrc,
        made: afterEsc?.videoUrlsCreated, rev: afterEsc?.videoUrlsRevoked,
        title: afterEsc?.title, resizes: [beforeEsc.resizes, afterEscSettled.resizes],
        scroll: [afterEsc?.scrollX, afterEsc?.scrollY],
      }));

    // Reopen and close via Close button (0 resizes).
    const beforeBtn = await vidState(deskPage);
    await deskPage.key("o", "KeyO", 79, 0, "o");
    await waitVid(deskPage, (s) => s.overlayVisible && !s.playerHidden, 12000);
    await deskPage.eval(`document.getElementById("video-close").click()`);
    const afterBtn = await waitVid(deskPage,
      (s) => !s.overlayVisible && !s.hasSrc && s.videoUrlsRevoked === s.videoUrlsCreated, 8000);
    ok("video: Close button stops playback and revokes blob URL without resize",
      !!afterBtn && !afterBtn.overlayVisible && !afterBtn.hasSrc &&
        afterBtn.videoUrlsCreated === beforeBtn.videoUrlsCreated + 1 &&
        afterBtn.videoUrlsRevoked === afterBtn.videoUrlsCreated &&
        afterBtn.resizes === beforeBtn.resizes,
      JSON.stringify({ made: afterBtn?.videoUrlsCreated, rev: afterBtn?.videoUrlsRevoked, resizes: [beforeBtn.resizes, afterBtn?.resizes] }));

    // Reopen: drag starting on #video-title and released on backdrop MUST NOT close (#8);
    // genuine click directly on backdrop closes and revokes blob URL.
    const beforeBackdrop = await vidState(deskPage);
    await deskPage.key("o", "KeyO", 79, 0, "o");
    const openForBackdrop = await waitVid(deskPage,
      (s) => s.overlayVisible && !s.playerHidden && !!s.overlayRect && !!s.titleRect, 12000);
    let stayedOpenAfterDrag = false;
    if (openForBackdrop?.overlayRect && openForBackdrop?.titleRect) {
      const tx = (openForBackdrop.titleRect.left + openForBackdrop.titleRect.right) / 2;
      const ty = (openForBackdrop.titleRect.top + openForBackdrop.titleRect.bottom) / 2;
      const bx = openForBackdrop.overlayRect.left + 2;
      const by = openForBackdrop.overlayRect.top + 2;
      await deskPage.cmd("Input.dispatchMouseEvent", { type: "mouseMoved", x: tx, y: ty });
      await deskPage.mouse("mousePressed", tx, ty, { buttons: 1 });
      await deskPage.cmd("Input.dispatchMouseEvent", { type: "mouseMoved", x: bx, y: by, buttons: 1 });
      await deskPage.mouse("mouseReleased", bx, by);
      await sleep(200);
      const mid = await vidState(deskPage);
      stayedOpenAfterDrag = !!(mid.overlayVisible && mid.hasSrc);
      await deskPage.click(bx, by);
    }
    const afterBackdrop = await waitVid(deskPage,
      (s) => !s.overlayVisible && !s.hasSrc && s.videoUrlsRevoked === s.videoUrlsCreated, 8000);
    ok("video: drag from card title to backdrop stays open; direct backdrop click closes and revokes URL",
      stayedOpenAfterDrag && !!afterBackdrop && !afterBackdrop.overlayVisible && !afterBackdrop.hasSrc &&
        afterBackdrop.videoUrlsCreated === beforeBackdrop.videoUrlsCreated + 1 &&
        afterBackdrop.videoUrlsRevoked === afterBackdrop.videoUrlsCreated,
      JSON.stringify({ stayedOpenAfterDrag, made: afterBackdrop?.videoUrlsCreated, rev: afterBackdrop?.videoUrlsRevoked }));

    // Finding #2: real H.264/AAC QuickTime .mov (ftypqt  ) plays in Chromium via video/mp4 fallback
    // even though canPlayType("video/quicktime") returns "".
    if (movBytes) {
      const qtSupport = await deskPage.eval(`document.getElementById("video-player").canPlayType("video/quicktime")`);
      const beforeMov = await vidState(deskPage);
      await selectMsg(deskPage, "clip.mov");
      const movPlaying = await waitVid(deskPage,
        (s) => s.overlayVisible && !s.playerHidden && s.videoWidth === 320 && s.videoHeight === 240 && (s.t > 0 || s.ended),
        15000);
      const lastType = movPlaying?.videoTypes?.[movPlaying.videoTypes.length - 1];
      await deskPage.key("Escape", "Escape", 27);
      const afterMov = await waitVid(deskPage,
        (s) => !s.overlayVisible && !s.hasSrc && s.videoUrlsRevoked === s.videoUrlsCreated, 8000);
      ok("video: H.264 QuickTime .mov (ftypqt) plays via video/mp4 fallback when canPlayType(quicktime) is empty",
        qtSupport === "" && !!movPlaying && !movPlaying.failed &&
          movPlaying.videoWidth === 320 && movPlaying.videoHeight === 240 &&
          lastType === "video/mp4" &&
          !!afterMov && afterMov.videoUrlsCreated === beforeMov.videoUrlsCreated + 1 &&
          afterMov.videoUrlsRevoked === afterMov.videoUrlsCreated &&
          afterMov.resizes === beforeMov.resizes,
        JSON.stringify({
          qtSupport, lastType, dims: `${movPlaying?.videoWidth}x${movPlaying?.videoHeight}`,
          t: movPlaying?.t, failed: movPlaying?.failed, msg: movPlaying?.message,
        }));
    } else {
      ok("video: H.264 QuickTime .mov (ftypqt) fixture generated with ffmpeg/libx264", false,
        "ffmpeg with libx264 is missing or failed to generate a QuickTime .mov fixture");
    }

    // Corrupt WebM -> runtime decode error -> clear message + focused Download original, no black box, URL revoked.
    const beforeBad = await vidState(deskPage);
    await selectMsg(deskPage, "broken.webm");
    const badState = await waitVid(deskPage, (s) => s.overlayVisible && s.failed, 12000);
    // N3 + B1: force real draw()/sync() frames while displaying non-empty Failed card text
    // and verify #video-title, #video-message, and #video-notice are NOT rewritten.
    const failMutBefore = {
      title: badState?.titleMutations ?? 0,
      msg: badState?.msgMutations ?? 0,
      notice: badState?.noticeMutations ?? 0,
    };
    const failFrames = await forceSteadyFrames(deskPage, 2);
    const failMutAfterState = await vidState(deskPage);
    ok("video: corrupt video shows clear message and focused Download original (never black box) and revokes URL",
      !!badState && badState.failed && badState.playerHidden && !badState.hasSrc &&
        badState.downloadVisible && badState.activeId === "video-download" &&
        badState.message.includes("Download original") &&
        badState.videoUrlsCreated === beforeBad.videoUrlsCreated + 1 &&
        badState.videoUrlsRevoked === badState.videoUrlsCreated,
      JSON.stringify({
        failed: badState?.failed, hidden: badState?.playerHidden, src: badState?.hasSrc,
        active: badState?.activeId, msg: badState?.message,
        made: badState?.videoUrlsCreated, rev: badState?.videoUrlsRevoked,
      }));
    ok("video: live regions (#video-title, #video-message, #video-notice) stay quiet across forced frames on Failed card",
      failFrames >= 2 && failMutBefore.title > 0 && failMutBefore.msg > 0 &&
        badState?.overlayTitle === "broken.webm" &&
        failMutAfterState.titleMutations === failMutBefore.title &&
        failMutAfterState.msgMutations === failMutBefore.msg &&
        failMutAfterState.noticeMutations === failMutBefore.notice,
      JSON.stringify({
        frames: failFrames,
        before: failMutBefore,
        after: {
          title: failMutAfterState.titleMutations,
          msg: failMutAfterState.msgMutations,
          notice: failMutAfterState.noticeMutations,
        },
        msgLen: badState?.message?.length ?? 0,
      }));
    await deskPage.key("Escape", "Escape", 27);
    await waitVid(deskPage, (s) => !s.overlayVisible, 5000);

    // Audio-only WAV masquerading as m.video (0x0 videoWidth/videoHeight) -> rejected as unsupported, never black box.
    const beforeZero = await vidState(deskPage);
    await selectMsg(deskPage, "no-track.bin");
    const zeroState = await waitVid(deskPage, (s) => s.overlayVisible && s.failed, 12000);
    ok("video: audio-only 0x0 decode rejected with clear message (no black box) and URL revoked",
      !!zeroState && zeroState.failed && zeroState.playerHidden && !zeroState.hasSrc &&
        zeroState.downloadVisible && zeroState.message.includes("Download original") &&
        zeroState.nonSilentCreated === beforeZero.nonSilentCreated + 1 &&
        zeroState.nonSilentRevoked === zeroState.nonSilentCreated,
      JSON.stringify({
        failed: zeroState?.failed, hidden: zeroState?.playerHidden, src: zeroState?.hasSrc,
        made: zeroState?.nonSilentCreated, rev: zeroState?.nonSilentRevoked, msg: zeroState?.message,
      }));
    await deskPage.key("Escape", "Escape", 27);
    await waitVid(deskPage, (s) => !s.overlayVisible, 5000);

    // 10c: valid WebM bytes labelled video/x-msvideo -> refused BEFORE fetch (0 media fetches, 0 new blobs).
    const beforeAvi = await vidState(deskPage);
    await selectMsg(deskPage, "legacy.avi");
    const aviState = await waitVid(deskPage, (s) => s.overlayVisible && s.failed, 8000);
    ok("video: valid WebM labelled AVI is refused before fetch (0 media fetches, 0 video blobs)",
      !!aviState && aviState.failed && aviState.playerHidden && aviState.downloadVisible &&
        aviState.message.includes("AVI") &&
        aviState.mediaFetches === beforeAvi.mediaFetches &&
        aviState.videoUrlsCreated === beforeAvi.videoUrlsCreated,
      `msg=${aviState?.message} fetches=${aviState?.mediaFetches}/${beforeAvi.mediaFetches} blobs=${aviState?.videoUrlsCreated}/${beforeAvi.videoUrlsCreated}`);
    await deskPage.key("Escape", "Escape", 27);
    await waitVid(deskPage, (s) => !s.overlayVisible, 5000);

    // 10d: closing during an in-flight delayed fetch aborts AbortSignal, releases element, and late release does not reopen.
    const beforeCancel = await vidState(deskPage);
    await deskPage.eval(`window.__mrVidPlay.holdNext = true;`);
    await selectMsg(deskPage, "slow-cancel.webm");
    const loadingState = await waitVid(deskPage,
      (s) => s.overlayVisible && !s.failed && s.playerHidden && s.ariaBusy === "true" &&
        s.overlayTitle === "slow-cancel.webm" && s.heldCount === beforeCancel.heldCount + 1,
      10000);
    // N1 + N3 + B1: while Loading, Download original is hidden, `s` starts no second fetch,
    // and non-empty title/"Loading video…" text is not rewritten across forced draw frames.
    await deskPage.key("s", "KeyS", 83);
    const loadMutBefore = await vidState(deskPage);
    const loadFrames = await forceSteadyFrames(deskPage, 2);
    const loadMutAfter = await vidState(deskPage);
    ok("video: while loading Download original is hidden, s starts no parallel fetch, and live regions stay quiet across forced frames",
      !!loadingState && !loadingState.downloadVisible &&
        loadingState.message.includes("Loading video") &&
        loadFrames >= 2 &&
        loadMutAfter.mediaFetches === loadingState.mediaFetches &&
        loadMutAfter.downloads.length === beforeCancel.downloads.length &&
        loadMutAfter.titleMutations === loadMutBefore.titleMutations &&
        loadMutAfter.msgMutations === loadMutBefore.msgMutations &&
        loadMutAfter.noticeMutations === loadMutBefore.noticeMutations,
      JSON.stringify({
        dl: loadingState?.downloadVisible, msg: loadingState?.message, frames: loadFrames,
        fetches: [loadingState?.mediaFetches, loadMutAfter.mediaFetches],
        muts: [
          [loadMutBefore.titleMutations, loadMutAfter.titleMutations],
          [loadMutBefore.msgMutations, loadMutAfter.msgMutations],
          [loadMutBefore.noticeMutations, loadMutAfter.noticeMutations],
        ],
      }));
    await deskPage.key("Escape", "Escape", 27);
    const afterCancel = await waitVid(deskPage,
      (s) => !s.overlayVisible && !s.hasSrc && s.heldAborted[s.heldAborted.length - 1] === true,
      8000);
    await deskPage.eval(`const h = window.__mrVidPlay.held; if (h.length) h[h.length - 1].release();`);
    await sleep(350);
    const afterLate = await vidState(deskPage);
    ok("video: Esc while loading aborts in-flight fetch, releases src, and ignores late completion",
      !!loadingState && loadingState.activeId === "video-close" &&
        !!afterCancel && !afterCancel.overlayVisible && !afterCancel.hasSrc &&
        afterCancel.heldAborted[afterCancel.heldAborted.length - 1] === true &&
        !afterLate.overlayVisible && !afterLate.hasSrc &&
        afterLate.videoUrlsCreated === beforeCancel.videoUrlsCreated &&
        afterLate.nonSilentCreated === beforeCancel.nonSilentCreated &&
        afterLate.resizes === beforeCancel.resizes,
      JSON.stringify({
        loadActive: loadingState?.activeId, loadBusy: loadingState?.ariaBusy,
        aborted: afterCancel?.heldAborted, lateVis: afterLate.overlayVisible,
        lateSrc: afterLate.hasSrc, blobs: [beforeCancel.videoUrlsCreated, afterLate.videoUrlsCreated],
      }));

    // Finding #1: over desktop cap (300 MB > 250 MB) -> refused before fetch, Download original hidden, advises terminal app.
    const beforeGiant = await vidState(deskPage);
    await selectMsg(deskPage, "giant.webm");
    const giantState = await waitVid(deskPage, (s) => s.overlayVisible && s.failed, 8000);
    ok("video: over desktop cap (300 MB) refused before fetch, hides Download original, advises terminal app",
      !!giantState && giantState.failed && giantState.playerHidden && !giantState.downloadVisible &&
        giantState.activeId === "video-close" &&
        giantState.message.includes("too large") && giantState.message.includes("terminal app") &&
        !giantState.message.includes("Download original") &&
        giantState.mediaFetches === beforeGiant.mediaFetches &&
        giantState.videoUrlsCreated === beforeGiant.videoUrlsCreated,
      `msg=${giantState?.message} dl=${giantState?.downloadVisible} active=${giantState?.activeId} fetches=${giantState?.mediaFetches}/${beforeGiant.mediaFetches}`);
    await deskPage.key("Escape", "Escape", 27);
    await waitVid(deskPage, (s) => !s.overlayVisible, 5000);

    // N1: while Playing, Download original / `s` saves from the already-loaded Blob with
    // zero extra media fetch (and notice live region stays quiet on steady frames once shown).
    await selectMsg(deskPage, "demo-clip.webm");
    const playForDl = await waitVid(deskPage,
      (s) => s.overlayVisible && !s.failed && !s.playerHidden && s.videoWidth === 320, 15000);
    const fetchesBeforeDl = playForDl?.mediaFetches ?? -1;
    const dlsBefore = playForDl?.downloads?.length ?? 0;
    await deskPage.key("s", "KeyS", 83);
    const afterDl = await waitVid(
      deskPage,
      (s) => s.downloads.length === dlsBefore + 1 && s.noticeMutations > 0,
      5000,
    );
    await sleep(60);
    const noticeBefore = await vidState(deskPage);
    const noticeFrames = await forceSteadyFrames(deskPage, 2);
    const afterDlSteady = await vidState(deskPage);
    const dlRec = afterDl?.downloads?.[dlsBefore];
    ok("video: Download original while playing saves from existing Blob with zero extra fetch (and quiet notice across forced frames)",
      !!playForDl && !!afterDl &&
        noticeFrames >= 2 &&
        afterDlSteady.mediaFetches === fetchesBeforeDl &&
        dlRec?.name === "demo-clip.webm" &&
        dlRec?.href?.startsWith("blob:") &&
        noticeBefore.noticeMutations > 0 &&
        noticeBefore.overlayNotice.includes("Downloading demo-clip.webm") &&
        afterDlSteady.titleMutations === noticeBefore.titleMutations &&
        afterDlSteady.msgMutations === noticeBefore.msgMutations &&
        afterDlSteady.noticeMutations === noticeBefore.noticeMutations,
      JSON.stringify({
        frames: noticeFrames,
        fetches: [fetchesBeforeDl, afterDlSteady.mediaFetches],
        dlRec,
        muts: [
          [noticeBefore.titleMutations, afterDlSteady.titleMutations],
          [noticeBefore.msgMutations, afterDlSteady.msgMutations],
          [noticeBefore.noticeMutations, afterDlSteady.noticeMutations],
        ],
      }));
    await deskPage.key("Escape", "Escape", 27);
    await waitVid(deskPage, (s) => !s.overlayVisible && !s.hasSrc, 5000);

    // 1.5 (polish-15): Play on a video of the gallery ("Media and files") plays it in the
    // same player over the chat; Esc comes back to the gallery's viewer on that entry, and
    // Esc again to its list. demo-clip.webm went first: it is the list's last entry.
    await deskPage.key("p", "KeyP", 80, 2);
    await deskPage.waitText("Command palette", 5000);
    await deskPage.type("media and files");
    const galleryInPalette = await deskPage.waitFor(
      (t) => t.includes("⌕ media and files") && t.includes("Media and files of this room"),
      "the palette filtered to the gallery",
      5000,
    );
    await deskPage.key("Enter", "Enter", 13);
    const galleryWalked = await deskPage.waitFor(
      (t) => t.includes("Media and files —") && t.includes("That is all, back to the room's start"),
      "gallery walked back to the room's start",
      30000,
    );
    await deskPage.key("End", "End", 35);
    await sleep(80);
    await deskPage.key("ArrowUp", "ArrowUp", 38);
    await sleep(80);
    await deskPage.key("Enter", "Enter", 13);
    const galleryViewer = await deskPage.waitFor(
      (t) => t.includes("demo-clip.webm") && t.includes("Enter play"),
      "gallery viewer on demo-clip.webm",
      8000,
    );
    const beforeGalleryPlay = await vidState(deskPage);
    await deskPage.key("Enter", "Enter", 13);
    const galleryPlaying = await waitVid(deskPage,
      (s) => s.overlayVisible && !s.failed && !s.playerHidden && s.videoWidth === 320 && s.videoHeight === 240,
      15000);
    await deskPage.key("Escape", "Escape", 27);
    const galleryClosed = await waitVid(deskPage, (s) => !s.overlayVisible && !s.hasSrc, 5000);
    // Its blob URL: one made, and revoked as it closed.
    const galleryBlobs = await waitVideoBlobsSince(deskPage, beforeGalleryPlay.videoUrlsCreated,
      (b) => b.made > 0 && b.revoked === b.made);
    const backInViewer = await deskPage.waitFor(
      (t) => t.includes("demo-clip.webm") && t.includes("Enter play"),
      "back in the gallery viewer",
      5000,
    );
    await deskPage.key("Escape", "Escape", 27);
    const backInList = await deskPage.waitFor(
      (t) => t.includes("Enter open · s save · Esc close"),
      "back in the gallery list",
      5000,
    );
    ok("video: Play on a video of the gallery plays it in the player (its blob URL revoked at the close), and Esc comes back to the gallery's viewer, then its list",
      !!galleryInPalette && !!galleryWalked && !!galleryViewer && !!galleryPlaying && !galleryPlaying.failed &&
        !!galleryClosed && !galleryClosed.overlayVisible && !galleryClosed.hasSrc &&
        galleryBlobs?.made === 1 && galleryBlobs?.revoked === 1 &&
        !!backInViewer && !!backInList,
      JSON.stringify({
        palette: !!galleryInPalette, walked: !!galleryWalked, viewer: !!galleryViewer,
        blobs: galleryBlobs,
        playing: galleryPlaying && {
          vis: galleryPlaying.overlayVisible, failed: galleryPlaying.failed,
          dims: `${galleryPlaying.videoWidth}x${galleryPlaying.videoHeight}`,
          fetches: [beforeGalleryPlay.mediaFetches, galleryPlaying.mediaFetches],
        },
        closed: galleryClosed && { vis: galleryClosed.overlayVisible, src: galleryClosed.hasSrc },
        viewerAgain: !!backInViewer, list: !!backInList,
      }));
    await deskPage.key("Escape", "Escape", 27);
    await deskPage.waitGone("Media and files —", 5000);

    // H1: fullscreen <video> + Ctrl-P exits fullscreen before opening Command Palette.
    const beforeFsPlay = await vidState(deskPage);
    await selectMsg(deskPage, "demo-clip.webm");
    const fsPlay = await waitVid(deskPage, (s) => s.overlayVisible && !s.failed && s.videoWidth > 0, 15000);
    await deskPage.eval(`(() => {
      window.__mrFsExits = 0;
      window.__mrFsOrigEl = Object.getOwnPropertyDescriptor(Document.prototype, "fullscreenElement");
      window.__mrFsOrigExit = Document.prototype.exitFullscreen;
      Object.defineProperty(document, "fullscreenElement", {
        configurable: true,
        get() { return window.__mrFsExits === 0 ? document.getElementById("video-player") : null; },
      });
      document.exitFullscreen = () => { window.__mrFsExits += 1; return Promise.resolve(); };
    })()`);
    let fsPalOpen = false;
    let fsExits = 0;
    let fsCovered = false;
    try {
      await deskPage.key("p", "KeyP", 80, 2);
      fsPalOpen = await deskPage.waitText("Command palette", 5000);
      fsExits = await deskPage.eval("window.__mrFsExits");
      fsCovered = (await deskPage.eval("document.getElementById('video-overlay')?.classList.contains('mr-video-covered') === true")) === true;
    } finally {
      await deskPage.eval(`(() => {
        delete document.fullscreenElement;
        if (window.__mrFsOrigExit) document.exitFullscreen = window.__mrFsOrigExit;
        else delete document.exitFullscreen;
      })()`);
    }
    ok("video: Ctrl-P in fullscreen exits fullscreen before opening Command palette (H1)",
      !!fsPlay && fsPalOpen && fsExits >= 1 && fsCovered,
      JSON.stringify({ fsPlay: !!fsPlay, fsPalOpen, fsExits, fsCovered }));
    await deskPage.key("Escape", "Escape", 27);
    await deskPage.waitGone("Command palette", 5000);

    // M2: pagehide closes both DOM and engine video so a subsequent draw (bfcache restore)
    // does NOT re-open a dead <video> without a src/Blob.
    await deskPage.eval(`window.dispatchEvent(new PageTransitionEvent("pagehide", { persisted: true }));`);
    await sleep(150);
    await deskPage.eval(`window.dispatchEvent(new Event("resize"));`);
    await sleep(150);
    const afterPagehideVid = await vidState(deskPage);
    const pagehideBlobs = await waitVideoBlobsSince(
      deskPage,
      beforeFsPlay.videoUrlsCreated,
      (b) => b.made > 0 && b.revoked === b.made,
    );
    ok("video: pagehide clears engine and DOM video so redraw/bfcache does not re-open a dead player (M2)",
      !afterPagehideVid.overlayVisible && !afterPagehideVid.hasSrc &&
        pagehideBlobs?.made === 1 && pagehideBlobs?.revoked === 1,
      JSON.stringify({
        vis: afterPagehideVid.overlayVisible,
        src: afterPagehideVid.hasSrc,
        blobs: pagehideBlobs,
      }));

    // Phone viewport (390x844, coarse pointer): 150 MB hits phone 100 MB cap, Download original hidden, key bar uncovered & Esc closes.
    await phonePage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await phonePage.size(390, 844, true);
    await phonePage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: VIDEO_PLAY_WATCH });
    await loginAndOpen(phonePage);
    await selectMsg(phonePage, "phone-big.webm");
    const phoneCap = await waitVid(phonePage, (s) => s.overlayVisible && s.failed && !!s.overlayRect, 8000);
    const escChip = await phonePage.find("Esc");
    const aboveKeybar = !!(phoneCap?.overlayRect && escChip && phoneCap.overlayRect.bottom <= escChip[1] + 2);
    ok("video: phone 100 MB cap refuses 150 MB clip before fetch, hides Download original, keeps key bar uncovered",
      !!phoneCap && phoneCap.failed && phoneCap.mediaFetches === 0 && phoneCap.videoUrlsCreated === 0 &&
        !phoneCap.downloadVisible && phoneCap.message.includes("on phones") &&
        phoneCap.message.includes("terminal app") && !phoneCap.message.includes("Download original") &&
        aboveKeybar,
      `msg=${phoneCap?.message} dl=${phoneCap?.downloadVisible} bottom=${phoneCap?.overlayRect?.bottom} escY=${escChip?.[1]}`);
    if (escChip) await phonePage.click(escChip[0], escChip[1]);
    const phoneClosed = await waitVid(phonePage, (s) => !s.overlayVisible, 5000);
    ok("video: tapping phone key bar Esc closes video overlay with zero scroll",
      !!phoneClosed && !phoneClosed.overlayVisible && phoneClosed.scrollX === 0 && phoneClosed.scrollY === 0,
      JSON.stringify({ vis: phoneClosed?.overlayVisible, scroll: [phoneClosed?.scrollX, phoneClosed?.scrollY] }));
  } finally {
    await genPage.close().catch(() => {});
    await deskPage.close().catch(() => {});
    await phonePage.close().catch(() => {});
    const bobToken = bobAuth?.access_token;
    if (bobToken) {
      if (roomId) {
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, bobToken, {}).catch(() => {});
      }
      await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
    }
  }
} else if (part("video")) {
  info("the browser video check (part 5a-6) needs a session page URL: skipped");
}

// --- 5a-7. Browser voice message recording (Task 236) --------------------------------
// Behind the browser-only "Record voice messages" switch (off by default). Requires
// headless Chromium launched with --use-fake-device-for-media-stream and
// --use-fake-ui-for-media-stream. Checks:
//  1. Default OFF: no mic glyph, no Help / palette entry, Alt-M is a no-op, 0 getUserMedia calls.
//  2. Unsupported browser (no MediaRecorder): setting says "not available", stays off, 0 getUserMedia.
//  3. Toggle ON: setting persists, mic glyph shown, still 0 getUserMedia until first recording.
//  4. Permission denied (NotAllowedError): clear message pointing to browser settings.
//  5. Discard (Esc): cancels recording cleanly, stops every MediaStreamTrack ("ended").
//  6. Record ~2.5 s -> stop (tracks "ended") -> listen preview (audio/ogg Blob, NO Media Session!)
//     -> send -> verify m.audio + org.matrix.msc3245.voice + audio/ogg starting with OggS / OpusHead
//     + duration + MSC3246 waveform -> play sent voice message via existing playback (`x`).
//  7. Room change while recording: stops every MediaStreamTrack ("ended").
//  8. Phone key bar (390x844, coarse pointer): "Rec" absent when OFF, shown when ON, tap to record/stop.

if (sessionUrl && part("voice")) {
  const homeserver = new URL(sessionUrl).origin;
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
  const VOICE_WATCH = `(() => {
    const log = window.__mrVoice = {
      gumCalls: 0,
      gumConstraints: [],
      mrOptions: [],
      denyNext: false,
      holdGum: false,
      heldGum: [],
      holdNextArrayBuffer: false,
      heldArrayBuffers: [],
      suppressNextOnstop: false,
      recorders: [],
      tracks: [],
      stopCalls: 0,
      markStopKey: null,
      created: [],
      revoked: [],
      plays: [],
      element: null,
    };
    if (navigator.mediaDevices && navigator.mediaDevices.getUserMedia) {
      const origGum = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);
      navigator.mediaDevices.getUserMedia = async function (constraints) {
        log.gumCalls += 1;
        const audio = constraints && constraints.audio;
        log.gumConstraints.push({
          audioType: typeof audio,
          audio: audio && typeof audio === "object"
            ? {
                echoCancellation: audio.echoCancellation,
                noiseSuppression: audio.noiseSuppression,
                autoGainControl: audio.autoGainControl,
              }
            : audio,
          hasVideo: !!(constraints && constraints.video),
        });
        if (log.denyNext) {
          log.denyNext = false;
          throw new DOMException("Permission denied", "NotAllowedError");
        }
        if (log.holdGum) {
          log.holdGum = false;
          await new Promise((resolve) => { log.heldGum.push(resolve); });
        }
        const stream = await origGum(constraints);
        for (const track of stream.getTracks()) {
          log.tracks.push(track);
          const origStop = track.stop.bind(track);
          track.stop = function () {
            log.stopCalls += 1;
            if (log.markStopKey) {
              try { sessionStorage.setItem(log.markStopKey, String(log.stopCalls)); } catch (_) {}
            }
            return origStop();
          };
        }
        return stream;
      };
    }
    if (typeof window.MediaRecorder === "function") {
      const OrigMR = window.MediaRecorder;
      const WrappedMR = function (stream, opts) {
        log.mrOptions.push(
          opts
            ? { mimeType: opts.mimeType, audioBitsPerSecond: opts.audioBitsPerSecond }
            : null,
        );
        const rec = opts !== undefined ? new OrigMR(stream, opts) : new OrigMR(stream);
        const entry = { rec, suppressOnstop: false, origOnstop: null };
        log.recorders.push(entry);
        const origStop = rec.stop.bind(rec);
        rec.stop = function () {
          if (log.suppressNextOnstop) {
            log.suppressNextOnstop = false;
            entry.suppressOnstop = true;
            // Suppress only onstop so the 2 s failsafe salvages the collected 1 s chunks.
            rec.onstop = null;
          }
          return origStop();
        };
        return rec;
      };
      WrappedMR.prototype = OrigMR.prototype;
      WrappedMR.isTypeSupported = (t) => OrigMR.isTypeSupported(t);
      window.MediaRecorder = WrappedMR;
    }
    if (typeof Blob === "function" && typeof Blob.prototype.arrayBuffer === "function") {
      const origArrayBuffer = Blob.prototype.arrayBuffer;
      Blob.prototype.arrayBuffer = function () {
        if (log.holdNextArrayBuffer) {
          log.holdNextArrayBuffer = false;
          return new Promise((resolve) => {
            log.heldArrayBuffers.push(() => resolve(origArrayBuffer.call(this)));
          });
        }
        return origArrayBuffer.call(this);
      };
    }
    const create = URL.createObjectURL;
    URL.createObjectURL = function (object) {
      const url = create.call(URL, object);
      log.created.push({ url, type: (object && object.type) || "" });
      return url;
    };
    const revoke = URL.revokeObjectURL;
    URL.revokeObjectURL = function (url) {
      log.revoked.push(url);
      return revoke.call(URL, url);
    };
    const play = HTMLMediaElement.prototype.play;
    HTMLMediaElement.prototype.play = function () {
      if (this.tagName === "AUDIO") {
        log.element = this;
        const made = log.created.find((c) => c.url === this.src);
        log.plays.push({ type: made ? made.type : (this.src ? "other" : "none") });
      }
      return play.call(this);
    };
  })();`;
  const voiceState = (page) => page.eval(`(() => {
    const log = window.__mrVoice || {
      gumCalls: 0, gumConstraints: [], mrOptions: [], tracks: [], stopCalls: 0, created: [], revoked: [], plays: [], element: null,
    };
    const el = log.element;
    const ms = navigator.mediaSession;
    const ogg = log.created.filter((c) => c.type === "audio/ogg");
    const states = log.tracks.map((t) => t.readyState);
    return {
      gumCalls: log.gumCalls,
      gumConstraints: log.gumConstraints,
      mrOptions: log.mrOptions,
      trackCount: log.tracks.length,
      trackStates: states,
      allEnded: states.every((s) => s === "ended"),
      stopCalls: log.stopCalls,
      oggMade: ogg.length,
      oggRevoked: ogg.filter((c) => log.revoked.includes(c.url)).length,
      plays: log.plays,
      paused: el ? el.paused : true,
      hasSrc: !!el && el.hasAttribute("src"),
      t: el ? el.currentTime : -1,
      duration: el ? el.duration : -1,
      msTitle: ms && ms.metadata ? ms.metadata.title : null,
      msArtist: ms && ms.metadata ? ms.metadata.artist : null,
      msState: ms ? ms.playbackState : null,
    };
  })()`);
  const waitVoice = async (page, pred, timeout = 12000) => {
    const end = Date.now() + timeout;
    let s = null;
    while (Date.now() < end) {
      s = await voiceState(page).catch(() => null);
      if (s && pred(s)) return s;
      await sleep(100);
    }
    return s;
  };
  const openVoiceSettingRow = async (page) => {
    await page.key("F2", "F2", 113);
    await page.waitText("Settings", 8000);
    for (let i = 0; i < 45; i++) {
      const txt = await page.text();
      if (txt.includes("› Record voice messages")) {
        const line = txt.split("\n").find((l) => l.includes("Record voice messages")) || "";
        return { found: true, line };
      }
      await page.key("ArrowDown", "ArrowDown", 40);
      await sleep(30);
    }
    return { found: false, line: "" };
  };

  secrets.push("Voice Record Room");
  let bobAuth = null;
  let roomId = null;
  const deskPage = await Page.open("voice-desktop", null, 1280, 800, "dark");
  const unsupPage = await Page.open("voice-unsupported", null, 1280, 800, "dark");
  const phonePage = await Page.open("voice-phone", null, 390, 844, "dark");
  try {
    secret("bobpass");
    bobAuth = (await cs("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user: "bob" },
      password: "bobpass",
      initial_device_display_name: "smoke voice setup",
    })).json;
    const bobToken = bobAuth?.access_token;
    if (bobToken) secret(bobToken);
    if (bobAuth?.device_id) secrets.push(bobAuth.device_id);
    if (bobAuth?.user_id) secrets.push(bobAuth.user_id);
    const created = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Voice Record Room",
      preset: "private_chat",
    });
    roomId = created.json?.room_id;
    if (roomId) secrets.push(roomId);

    // 2. Unsupported browser (MediaRecorder removed before load): switch says "not available", stays off, 0 getUserMedia.
    await unsupPage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: VOICE_WATCH });
    await unsupPage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: "delete window.MediaRecorder;" });
    await unsupPage.navigate(demoUrl);
    await unsupPage.waitText("Rooms", 30000);
    const unsupRow = await openVoiceSettingRow(unsupPage);
    let unsupToast = false;
    let unsupAfter = "";
    if (unsupRow.found) {
      await unsupPage.key("Enter", "Enter", 13);
      unsupToast = await unsupPage.waitText("MediaRecorder", 4000);
      unsupAfter = (await unsupPage.text()).split("\n").find((l) => l.includes("Record voice messages")) || "";
    }
    const unsupSt = await voiceState(unsupPage);
    ok("voice: unsupported browser (no MediaRecorder) shows 'not available', explains why, stays off, 0 getUserMedia",
      unsupRow.found && unsupRow.line.includes("not available") &&
        unsupToast && unsupAfter.includes("not available") && unsupSt.gumCalls === 0,
      JSON.stringify({ row: unsupRow.line.trim(), toast: unsupToast, after: unsupAfter.trim(), gum: unsupSt.gumCalls }));
    await unsupPage.close().catch(() => {});

    // 1. Desktop session: default OFF -> hidden in composer, Help, palette; Alt-M is a no-op; 0 getUserMedia.
    await deskPage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: VOICE_WATCH });
    await deskPage.navigate(sessionUrl);
    await deskPage.waitText("Log in to Matrix", 60000);
    await deskPage.clearField();
    await deskPage.type(homeserver);
    await deskPage.key("Tab", "Tab", 9);
    await deskPage.type("bob");
    await deskPage.key("Tab", "Tab", 9);
    await deskPage.type("bobpass");
    await deskPage.key("Enter", "Enter", 13);
    // What bob's account puts over everything by itself (OFFERS) goes away first,
    // or it takes the room filter's keys.
    const synced = await deskPage.waitFor((t) => isSyncedScreen(t), "synced session for voice", 60000) &&
      (await afterLogin(deskPage, "bob"));
    const sess = await deskPage.eval(`(() => {
      let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
      return { r, p: localStorage.getItem('mr.passphrase') };
    })()`);
    if (sess?.r) {
      secret(sess.r.store, sess.r.tokens?.access, sess.r.tokens?.refresh);
      secrets.push(sess.r.user, sess.r.device);
    }
    if (sess?.p) secret(sess.p);

    await deskPage.key("k", "KeyK", 75, 2);
    await deskPage.type("voice record");
    await deskPage.waitFor(
      (t) => t.split("\n").slice(3).some((l) => l.slice(0, 24).toLowerCase().includes("voice record")),
      "filtered voice record room",
      15000,
    );
    await deskPage.key("Enter", "Enter", 13);
    const opened = synced && (await deskPage.waitFor(
      (t) => t.split("\n")[0].includes("#Voice Record Room"),
      "opened voice record room",
      15000,
    ));

    const offText = await deskPage.text();
    const noMicOff = !offText.includes("🎤");
    // Help (F1) has no "Record a voice message".
    await deskPage.key("F1", "F1", 112);
    await deskPage.waitText("Keys", 5000);
    const helpOff = !(await deskPage.text()).includes("Record a voice message");
    await deskPage.key("Escape", "Escape", 27);
    await sleep(100);
    // Command palette (Ctrl-P) has no "Record a voice message".
    await deskPage.key("p", "KeyP", 80, 2);
    await deskPage.waitText("Command palette", 5000);
    await deskPage.type("record a voice");
    await sleep(120);
    const paletteOff = !(await deskPage.text()).includes("Record a voice message");
    await deskPage.key("Escape", "Escape", 27);
    await sleep(100);
    // Alt-M does nothing when OFF.
    await deskPage.key("m", "KeyM", 77, 1);
    await sleep(250);
    const offSt = await voiceState(deskPage);
    ok("voice: default OFF hides mic button, Help and palette entries; Alt-M is a no-op with 0 getUserMedia calls",
      opened && noMicOff && helpOff && paletteOff && offSt.gumCalls === 0 && !(await deskPage.text()).includes("starting…"),
      JSON.stringify({ opened, noMicOff, helpOff, paletteOff, gum: offSt.gumCalls }));

    // 3. Toggle "Record voice messages" ON: setting updates, mic glyph appears, STILL 0 getUserMedia.
    const rowOff = await openVoiceSettingRow(deskPage);
    let rowOnLine = "";
    if (rowOff.found) {
      await deskPage.key("Enter", "Enter", 13);
      await deskPage.waitFor(
        (t) => (t.split("\n").find((l) => l.includes("Record voice messages")) || "").includes("on"),
        "record voice toggled on",
        4000,
      );
      rowOnLine = (await deskPage.text()).split("\n").find((l) => l.includes("Record voice messages")) || "";
    }
    await deskPage.key("Escape", "Escape", 27);
    await sleep(120);
    const onSt = await voiceState(deskPage);
    const onText = await deskPage.text();
    ok("voice: toggling setting ON shows composer mic glyph without calling getUserMedia yet",
      rowOff.found && rowOff.line.includes("off") && rowOnLine.includes("on") &&
        onSt.gumCalls === 0 && onText.includes("🎤"),
      JSON.stringify({ before: rowOff.line.trim(), after: rowOnLine.trim(), gum: onSt.gumCalls, hasMic: onText.includes("🎤") }));

    // 4. Denied microphone permission shows clear recovery instructions pointing to browser settings.
    await deskPage.eval(`window.__mrVoice.denyNext = true;`);
    await deskPage.key("m", "KeyM", 77, 1);
    const deniedToast = await deskPage.waitFor(
      (t) => t.includes("Microphone access was denied") && t.includes("browser settings"),
      "microphone denied toast",
      5000,
    );
    const deniedSt = await voiceState(deskPage);
    ok("voice: denied microphone shows clear instructions on allowing permission in browser settings",
      deniedToast && deniedSt.gumCalls === 1 && deniedSt.trackCount === 0,
      JSON.stringify({ deniedToast, gum: deniedSt.gumCalls, tracks: deniedSt.trackCount }));

    // 5. Discard with Esc cancels cleanly and stops all MediaStreamTracks ("ended").
    await deskPage.key("m", "KeyM", 77, 1);
    const recStarted1 = await deskPage.waitFor((t) => /● 0:0\d/.test(t), "running recording timer (discard)", 10000);
    await deskPage.key("Escape", "Escape", 27);
    const recCleared1 = await deskPage.waitFor((t) => !/● 0:0\d/.test(t) && !t.includes("starting…"), "recording discarded", 5000);
    const afterDiscard = await waitVoice(deskPage, (s) => s.trackCount >= 1 && s.allEnded, 5000);
    ok("voice: Esc discards active recording without chip and stops every MediaStreamTrack",
      recStarted1 && recCleared1 && !(await deskPage.text()).includes("Voice message ·") &&
        !!afterDiscard && afterDiscard.trackCount >= 1 && afterDiscard.allEnded && afterDiscard.stopCalls >= 1,
      JSON.stringify({
        started: recStarted1, cleared: recCleared1,
        tracks: afterDiscard?.trackStates, stops: afterDiscard?.stopCalls,
      }));

    // 6. Record ~2.5 s -> stop -> listen preview (NO Media Session!) -> send -> inspect Ogg/Opus -> play sent message.
    const tracksBeforeRec = (await voiceState(deskPage)).trackCount;
    await deskPage.key("m", "KeyM", 77, 1);
    const recRunning = await deskPage.waitFor((t) => /● 0:0[2-9]/.test(t), "recording reaches >= 2 s", 12000);
    await sleep(450);
    await deskPage.key("m", "KeyM", 77, 1);
    const draftChip = await deskPage.waitFor(
      (t) => t.includes("Voice message · 0:0") && t.includes("▶") && t.includes("✕"),
      "waiting voice message draft chip",
      10000,
    );
    const afterStop = await waitVoice(deskPage, (s) => s.trackCount > tracksBeforeRec && s.allEnded, 5000);
    ok("voice: recording ~2.5 s produces composer voice draft chip and stops all mic tracks",
      recRunning && draftChip && !!afterStop && afterStop.allEnded && afterStop.msTitle === null,
      JSON.stringify({
        running: recRunning, chip: draftChip, tracks: afterStop?.trackStates,
        msTitle: afterStop?.msTitle, msState: afterStop?.msState,
      }));
    // A voice message waiting to be sent is lost with the page, so loading
    // it again (or closing it) asks first; staying keeps the message.
    const leaveAsked = waitEvent(
      "Page.javascriptDialogOpening",
      (d) => d.sessionId === deskPage.sessionId && d.params.type === "beforeunload",
      8000,
    ).catch(() => null);
    deskPage.cmd("Page.reload").catch(() => {});
    const asked = await leaveAsked;
    if (asked) await deskPage.cmd("Page.handleJavaScriptDialog", { accept: false }).catch(() => {});
    const keptAfterAsking = asked
      ? await deskPage.waitFor((t) => t.includes("Voice message · 0:0"), "the voice message still waits", 5000)
      : false;
    ok("voice: a voice message waiting to be sent makes reloading the page ask first, and staying keeps it",
      !!asked && keptAfterAsking,
      JSON.stringify({ asked: !!asked, kept: keptAfterAsking }));

    const lastGum = afterStop?.gumConstraints?.at(-1) || null;
    const lastMr = afterStop?.mrOptions?.at(-1) || null;
    const rawMicOk = !!lastGum && lastGum.audioType === "object" && !lastGum.hasVideo &&
      lastGum.audio?.echoCancellation === false &&
      lastGum.audio?.noiseSuppression === false &&
      lastGum.audio?.autoGainControl === false;
    const mrBitrateOk = !!lastMr && lastMr.mimeType === "audio/webm;codecs=opus" &&
      lastMr.audioBitsPerSecond === 64000;
    ok("voice: getUserMedia disables call processing with plain false flags and MediaRecorder requests 64 kbps",
      rawMicOk && mrBitrateOk,
      JSON.stringify({ gum: lastGum, mr: lastMr }));

    // Listen to the unsent draft with Alt-L: plays audio/ogg Blob, NEVER touches Media Session.
    await deskPage.key("3", "Digit3", 51, 1); // ensure composer focus
    await sleep(80);
    await deskPage.key("l", "KeyL", 76, 1); // Alt-L -> PlayVoiceNote
    const previewPlaying = await waitVoice(
      deskPage,
      (s) => s.oggMade >= 1 && !s.paused && s.t > 0.15,
      8000,
    );
    await deskPage.key("l", "KeyL", 76, 1); // stop preview
    const previewStopped = await waitVoice(
      deskPage,
      (s) => s.paused && !s.hasSrc && s.oggRevoked === s.oggMade,
      5000,
    );
    ok("voice: previewing unsent voice draft plays audio/ogg Blob with zero Media Session metadata and revokes URL on stop",
      !!previewPlaying && previewPlaying.oggMade === 1 && !previewPlaying.paused &&
        previewPlaying.msTitle === null && previewPlaying.msArtist === null &&
        (!previewPlaying.msState || previewPlaying.msState === "none") &&
        !!previewStopped && previewStopped.oggRevoked === 1,
      JSON.stringify({
        made: previewPlaying?.oggMade, t: previewPlaying?.t?.toFixed(2),
        ms: [previewPlaying?.msTitle, previewPlaying?.msArtist, previewPlaying?.msState],
        revoked: previewStopped?.oggRevoked,
      }));

    // Send with Enter and inspect uploaded Matrix event + raw media bytes.
    await deskPage.key("Enter", "Enter", 13);
    const chipSent = await deskPage.waitGone("✕", 12000);
    let voiceEv = null;
    const endPoll = Date.now() + 20000;
    while (Date.now() < endPoll && roomId && bobToken) {
      const res = await cs(
        "GET",
        `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/messages?dir=b&limit=10`,
        bobToken,
      );
      const found = (res.json?.chunk || []).find(
        (e) => e.type === "m.room.message" && e.content?.msgtype === "m.audio",
      );
      if (found) {
        voiceEv = found;
        break;
      }
      await sleep(250);
    }
    const vContent = voiceEv?.content || {};
    const vInfo = vContent.info || {};
    const mscAudio = vContent["org.matrix.msc1767.audio"] || {};
    const hasVoiceFlag = vContent["org.matrix.msc3245.voice"] !== undefined;
    const waveform = Array.isArray(mscAudio.waveform) ? mscAudio.waveform : [];
    const waveformOk = waveform.length > 0 && waveform.every((v) => Number.isInteger(v) && v >= 0 && v <= 1024);
    const mxc = vContent.url || "";
    let oggHeaderOk = false;
    let opusHeadOk = false;
    let oggLen = 0;
    let leakedChrome = false;
    if (mxc.startsWith("mxc://") && bobToken) {
      const mxcParts = mxc.slice("mxc://".length).split("/");
      if (mxcParts.length === 2) {
        secrets.push(mxcParts[1]);
        const dl = await fetch(
          `${homeserver}/_matrix/client/v1/media/download/${encodeURIComponent(mxcParts[0])}/${encodeURIComponent(mxcParts[1])}`,
          { headers: { Authorization: `Bearer ${bobToken}` } },
        );
        if (dl.ok) {
          const bytes = Buffer.from(await dl.arrayBuffer());
          oggLen = bytes.length;
          oggHeaderOk = bytes.length >= 47 && bytes.subarray(0, 4).toString("ascii") === "OggS";
          opusHeadOk = bytes.length >= 36 && bytes.subarray(28, 36).toString("ascii") === "OpusHead";
          leakedChrome = bytes.includes(Buffer.from("Chrome"));
        }
      }
    }
    ok("voice: sent Matrix event is m.audio voice message (audio/ogg, OggS/OpusHead, duration, waveform, no browser tag)",
      chipSent && vContent.msgtype === "m.audio" && vContent.body === "voice-message.ogg" &&
        hasVoiceFlag && vInfo.mimetype === "audio/ogg" && Number(vInfo.duration) >= 1500 &&
        waveformOk && oggHeaderOk && opusHeadOk && !leakedChrome,
      JSON.stringify({
        chipSent, msgtype: vContent.msgtype, body: vContent.body, voice: hasVoiceFlag,
        mime: vInfo.mimetype, duration: vInfo.duration, waveLen: waveform.length,
        oggLen, oggHeaderOk, opusHeadOk, leakedChrome,
      }));

    // Existing audio playback (`x`) plays back our remuxed Ogg/Opus voice message cleanly.
    await deskPage.key("2", "Digit2", 50, 1); // Alt-2 -> timeline
    await sleep(120);
    await deskPage.key("End", "End", 35);
    await sleep(120);
    await deskPage.key("x", "KeyX", 88);
    const sentPlaying = await waitVoice(
      deskPage,
      (s) => s.oggMade >= 2 && !s.paused && s.t > 0.15 && s.duration > 1.0,
      12000,
    );
    await deskPage.key("x", "KeyX", 88);
    const sentStopped = await waitVoice(deskPage, (s) => s.paused && !s.hasSrc && s.oggRevoked === s.oggMade, 5000);
    ok("voice: sent remuxed Ogg/Opus voice message plays cleanly via existing audio playback (x)",
      !!sentPlaying && !sentPlaying.paused && sentPlaying.duration >= 1.5 &&
        sentPlaying.msTitle === "Voice message" && !!sentStopped && sentStopped.oggRevoked === sentStopped.oggMade,
      JSON.stringify({
        made: sentPlaying?.oggMade, dur: sentPlaying?.duration?.toFixed(2),
        t: sentPlaying?.t?.toFixed(2), msTitle: sentPlaying?.msTitle, revoked: sentStopped?.oggRevoked,
      }));

    // 7. Switching rooms while recording stops every MediaStreamTrack.
    const tracksBeforeSwitch = (await voiceState(deskPage)).trackCount;
    await deskPage.key("m", "KeyM", 77, 1);
    const recSwitch = await deskPage.waitFor((t) => /● 0:0\d/.test(t), "recording before room switch", 10000);
    await deskPage.key("k", "KeyK", 75, 2);
    await deskPage.type("test lounge");
    await deskPage.waitFor(
      (t) => t.split("\n").slice(3).some((l) => l.slice(0, 24).toLowerCase().includes("test lounge")),
      "filtered Test Lounge",
      10000,
    );
    await deskPage.key("Enter", "Enter", 13);
    await deskPage.waitFor((t) => t.split("\n")[0].includes("Test Lounge"), "switched to Test Lounge", 10000);
    const afterSwitch = await waitVoice(
      deskPage,
      (s) => s.trackCount > tracksBeforeSwitch && s.allEnded,
      6000,
    );
    ok("voice: switching room during recording stops all MediaStreamTracks",
      recSwitch && !!afterSwitch && afterSwitch.allEnded,
      JSON.stringify({ started: recSwitch, tracks: afterSwitch?.trackStates }));

    // 7b. Finding 1 (HIGH) + 7(e): window blur while getUserMedia permission prompt is
    // pending must NOT cancel the first recording; visibilitychange -> hidden stops it
    // cleanly and KEEPS the take as a draft chip.
    const tracksBeforeBlur = (await voiceState(deskPage)).trackCount;
    await deskPage.eval(`window.__mrVoice.holdGum = true;`);
    await deskPage.key("m", "KeyM", 77, 1);
    const startingShown = await deskPage.waitText("starting…", 5000);
    await deskPage.eval(`window.dispatchEvent(new Event("blur"));`);
    await sleep(180);
    const stillStarting = (await deskPage.text()).includes("starting…");
    await deskPage.eval(`(() => { const r = window.__mrVoice.heldGum.shift(); if (r) r(); })()`);
    const ranAfterBlur = await deskPage.waitFor((t) => /● 0:0[1-9]/.test(t), "recording >= 1 s after blur", 10000);
    await sleep(200);
    // Simulate visibilitychange -> hidden (stopping the take cleanly and keeping its draft).
    await deskPage.eval(`(() => {
      Object.defineProperty(document, "hidden", { value: true, configurable: true });
      document.dispatchEvent(new Event("visibilitychange"));
      delete document.hidden;
    })()`);
    const afterVisHide = await waitVoice(
      deskPage,
      (s) => s.trackCount > tracksBeforeBlur && s.allEnded,
      6000,
    );
    const visDraftKept = await deskPage.waitFor(
      (t) => t.includes("Voice message · 0:0") && t.includes("✕") && !/● 0:0\d/.test(t) && !t.includes("saving…"),
      "draft kept after visibilitychange(hidden)",
      6000,
    );
    ok("voice: window blur during pending getUserMedia keeps recording alive; visibilitychange(hidden) stops and keeps draft",
      startingShown && stillStarting && ranAfterBlur && !!afterVisHide && afterVisHide.allEnded && visDraftKept,
      JSON.stringify({ startingShown, stillStarting, ranAfterBlur, visDraftKept, tracks: afterVisHide?.trackStates }));
    const visX = await deskPage.find("✕");
    if (visX) {
      await deskPage.click(visX[0], visX[1]);
      await deskPage.waitGone("✕", 4000);
    }

    // 7c. Finding 2 (MEDIUM): pagehide (bfcache) releases mic tracks AND clears engine take (never stuck in Saving).
    const tracksBeforeHide = (await voiceState(deskPage)).trackCount;
    await deskPage.key("m", "KeyM", 77, 1);
    const recBeforeHide = await deskPage.waitFor((t) => /● 0:0\d/.test(t), "recording before pagehide", 10000);
    await deskPage.eval(`window.dispatchEvent(new PageTransitionEvent("pagehide", { persisted: true }));`);
    const afterPagehide = await waitVoice(
      deskPage,
      (s) => s.trackCount > tracksBeforeHide && s.allEnded,
      5000,
    );
    const clearedAfterHide = await deskPage.waitFor(
      (t) => !/● 0:0\d/.test(t) && !t.includes("saving…") && !t.includes("starting…"),
      "engine cleared after pagehide",
      5000,
    );
    // Prove a new recording can start immediately after simulated bfcache restore.
    await deskPage.key("m", "KeyM", 77, 1);
    const recAfterRestore = await deskPage.waitFor((t) => /● 0:0\d/.test(t), "new take after pagehide", 10000);
    await deskPage.key("Escape", "Escape", 27);
    await waitVoice(deskPage, (s) => s.allEnded, 5000);
    ok("voice: pagehide (bfcache) stops mic tracks and clears engine take without sticking in Saving",
      recBeforeHide && !!afterPagehide && afterPagehide.allEnded && clearedAfterHide && recAfterRestore,
      JSON.stringify({ recBeforeHide, clearedAfterHide, recAfterRestore, tracks: afterPagehide?.trackStates }));

    // 7d. Finding 3 + 7: 2 s stop failsafe salvages collected timeslice chunks when onstop never fires.
    const tracksBeforeFail = (await voiceState(deskPage)).trackCount;
    await deskPage.key("m", "KeyM", 77, 1);
    await deskPage.waitFor((t) => /● 0:0[1-9]/.test(t), "recording >= 1 s before failsafe", 10000);
    await sleep(450);
    await deskPage.eval(`window.__mrVoice.suppressNextOnstop = true;`);
    await deskPage.key("m", "KeyM", 77, 1);
    const salvagedChip = await deskPage.waitFor(
      (t) => t.includes("Voice message · 0:0") && t.includes("✕"),
      "2 s failsafe salvaged draft chip",
      8000,
    );
    const afterFailsafe = await waitVoice(
      deskPage,
      (s) => s.trackCount > tracksBeforeFail && s.allEnded,
      5000,
    );
    ok("voice: 2 s stop failsafe salvages collected WebM/Opus chunks into a draft chip and stops mic tracks",
      salvagedChip && !!afterFailsafe && afterFailsafe.allEnded,
      JSON.stringify({ salvagedChip, tracks: afterFailsafe?.trackStates }));
    const salvX = await deskPage.find("✕");
    if (salvX) {
      await deskPage.click(salvX[0], salvX[1]);
      await deskPage.waitGone("✕", 4000);
    }

    // 7e. Finding 7: MediaRecorder.onerror tears down mic tracks and reports error cleanly.
    const tracksBeforeErr = (await voiceState(deskPage)).trackCount;
    await deskPage.key("m", "KeyM", 77, 1);
    await deskPage.waitFor((t) => /● 0:0\d/.test(t), "recording before onerror", 10000);
    await deskPage.eval(`(() => {
      const e = window.__mrVoice.recorders.at(-1);
      if (e && e.rec && typeof e.rec.onerror === "function") e.rec.onerror(new Event("error"));
    })()`);
    const errToast = await deskPage.waitText("could not be encoded", 5000);
    const afterErr = await waitVoice(deskPage, (s) => s.trackCount > tracksBeforeErr && s.allEnded, 5000);
    ok("voice: MediaRecorder.onerror shows clear toast and stops all mic tracks",
      errToast && !!afterErr && afterErr.allEnded,
      JSON.stringify({ errToast, tracks: afterErr?.trackStates }));

    // 7f. Finding 7: live size-cap abort stops mic tracks and reports too large.
    const tracksBeforeCap = (await voiceState(deskPage)).trackCount;
    await deskPage.key("m", "KeyM", 77, 1);
    await deskPage.waitFor((t) => /● 0:0\d/.test(t), "recording before size cap", 10000);
    await deskPage.eval(`(() => {
      const e = window.__mrVoice.recorders.at(-1);
      if (e && e.rec && typeof e.rec.ondataavailable === "function") {
        const fakeBlob = new Blob([]);
        Object.defineProperty(fakeBlob, "size", { value: 17 * 1024 * 1024 });
        e.rec.ondataavailable(new BlobEvent("dataavailable", { data: fakeBlob }));
      }
    })()`);
    const capToast = await deskPage.waitText("grew too large", 5000);
    const afterCap = await waitVoice(deskPage, (s) => s.trackCount > tracksBeforeCap && s.allEnded, 5000);
    ok("voice: exceeding 16 MiB size cap aborts capture immediately and stops all mic tracks",
      capToast && !!afterCap && afterCap.allEnded,
      JSON.stringify({ capToast, tracks: afterCap?.trackStates }));

    // 7g-pre (N1): spontaneous onstop awaiting arrayBuffer() followed by Stop (Alt-M)
    // must NOT reply Cancelled and lose the finished take.
    const tracksBeforeFin = (await voiceState(deskPage)).trackCount;
    await deskPage.key("m", "KeyM", 77, 1);
    await deskPage.waitFor((t) => /● 0:0[1-9]/.test(t), "recording >= 1 s before N1 stop-in-finalize", 10000);
    await sleep(250);
    await deskPage.eval(`(() => {
      window.__mrVoice.holdNextArrayBuffer = true;
      const e = window.__mrVoice.recorders.at(-1);
      if (e && e.rec) e.rec.stop();
    })()`);
    let heldAb = false;
    for (let i = 0; i < 60 && !heldAb; i++) {
      await sleep(50);
      heldAb = (await deskPage.eval("window.__mrVoice.heldArrayBuffers.length > 0")) === true;
    }
    // Engine is still Running while finalize_take awaits arrayBuffer(); Alt-M sends Stop.
    await deskPage.key("m", "KeyM", 77, 1);
    await sleep(180);
    const stillSavingDuringFin = (await deskPage.text()).includes("saving…");
    await deskPage.eval(`(() => { const r = window.__mrVoice.heldArrayBuffers.shift(); if (r) r(); })()`);
    const finDraftKept = await deskPage.waitFor(
      (t) => t.includes("Voice message · 0:0") && t.includes("✕"),
      "finished draft kept after Stop during finalize_take",
      6000,
    );
    const afterFin = await waitVoice(deskPage, (s) => s.trackCount > tracksBeforeFin && s.allEnded, 5000);
    ok("voice: Stop arriving while finalize_take awaits arrayBuffer keeps the finished draft (N1)",
      heldAb && stillSavingDuringFin && finDraftKept && !!afterFin && afterFin.allEnded,
      JSON.stringify({ heldAb, stillSavingDuringFin, finDraftKept, tracks: afterFin?.trackStates }));
    const finX = await deskPage.find("✕");
    if (finX) {
      await deskPage.click(finX[0], finX[1]);
      await deskPage.waitGone("✕", 4000);
    }

    // 7h (7d): suspended AudioContext (Safari/iOS WebKit) never polls AnalyserNode and
    // never triggers a false "Only silence was recorded" toast.
    await deskPage.eval(`(() => {
      window.__mrVoiceSuspReads = 0;
      window.__mrVoiceOrigState = Object.getOwnPropertyDescriptor(BaseAudioContext.prototype, "state");
      window.__mrVoiceOrigRead = AnalyserNode.prototype.getByteTimeDomainData;
      Object.defineProperty(BaseAudioContext.prototype, "state", {
        configurable: true,
        get() { return "suspended"; },
      });
      AnalyserNode.prototype.getByteTimeDomainData = function (arr) {
        window.__mrVoiceSuspReads += 1;
        arr.fill(128);
      };
    })()`);
    let suspDraftKept = false;
    let suspReads = -1;
    let suspNoSilenceToast = false;
    try {
      await deskPage.key("m", "KeyM", 77, 1);
      await deskPage.waitFor((t) => /● 0:0[1-9]/.test(t), "recording >= 1 s with suspended AudioContext", 10000);
      await sleep(250);
      await deskPage.key("m", "KeyM", 77, 1);
      suspDraftKept = await deskPage.waitFor(
        (t) => t.includes("Voice message · 0:0") && t.includes("✕"),
        "draft kept with suspended AudioContext",
        6000,
      );
      suspReads = await deskPage.eval("window.__mrVoiceSuspReads");
      suspNoSilenceToast = !(await deskPage.text()).includes("Only silence");
    } finally {
      await deskPage.eval(`(() => {
        if (window.__mrVoiceOrigState) Object.defineProperty(BaseAudioContext.prototype, "state", window.__mrVoiceOrigState);
        if (window.__mrVoiceOrigRead) AnalyserNode.prototype.getByteTimeDomainData = window.__mrVoiceOrigRead;
      })()`);
    }
    ok("voice: suspended AudioContext skips AnalyserNode polling and avoids false silence warning",
      suspDraftKept && suspReads === 0 && suspNoSilenceToast,
      JSON.stringify({ suspDraftKept, suspReads, suspNoSilenceToast }));
    const suspX = await deskPage.find("✕");
    if (suspX) {
      await deskPage.click(suspX[0], suspX[1]);
      await deskPage.waitGone("✕", 4000);
    }

    // 7g. Finding 7: logout while recording stops every mic track before reloading to login.
    await deskPage.key("m", "KeyM", 77, 1);
    await deskPage.waitFor((t) => /● 0:0\d/.test(t), "recording before logout", 10000);
    await deskPage.eval(`(() => {
      sessionStorage.removeItem("__mrVoiceLogoutStop");
      window.__mrVoice.markStopKey = "__mrVoiceLogoutStop";
      window.__beforeVoiceLogout = 1;
    })()`);
    await deskPage.key("p", "KeyP", 80, 2);
    await deskPage.waitText("Command palette", 5000);
    await deskPage.type("log out");
    await sleep(200);
    await deskPage.key("Enter", "Enter", 13);
    await sleep(250);
    await deskPage.key("Enter", "Enter", 13);
    await sleep(250);
    await deskPage.key("Enter", "Enter", 13);
    let loggedOut = false;
    for (let i = 0; i < 200 && !loggedOut; i++) {
      await sleep(100);
      loggedOut = (await deskPage.eval("document.readyState === 'complete' && window.__beforeVoiceLogout === undefined").catch(() => false)) === true;
    }
    const loginAgain = loggedOut && (await deskPage.waitText("Log in to Matrix", 30000));
    const stoppedBeforeReload = await deskPage.eval("sessionStorage.getItem('__mrVoiceLogoutStop') !== null").catch(() => false);
    ok("voice: logout during recording stops mic tracks before reloading to the login screen",
      loggedOut && loginAgain && stoppedBeforeReload,
      JSON.stringify({ loggedOut, loginAgain, stoppedBeforeReload }));

    // 8. Phone key bar (390x844, coarse pointer): "Rec" absent when OFF, appears when ON,
    // tap Rec starts recording and tap " ■ " stops it into a real draft chip (no Esc fallback!).
    await phonePage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await phonePage.size(390, 844, true);
    await phonePage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: VOICE_WATCH });
    await phonePage.navigate(demoUrl);
    await phonePage.waitText("Rooms", 30000);
    // Open the first demo room so the composer & phone key bar are visible.
    await phonePage.key("Enter", "Enter", 13);
    await phonePage.waitText("Message", 10000);
    const recChipOff = await phonePage.find("Rec");
    const phoneRow = await openVoiceSettingRow(phonePage);
    if (phoneRow.found) {
      await phonePage.key("Enter", "Enter", 13);
      await phonePage.waitFor(
        (t) => (t.split("\n").find((l) => l.includes("Record voice messages")) || "").includes("on"),
        "phone record voice toggled on",
        4000,
      );
    }
    await phonePage.key("Escape", "Escape", 27);
    await phonePage.waitGone("Record voice messages", 5000);
    await phonePage.waitText("Rec", 5000);
    const recChipOn = await phonePage.find("Rec");
    const phoneGumBeforeTap = (await voiceState(phonePage)).gumCalls;
    let phoneRecorded = false;
    let stopChipFound = false;
    let phoneDraftChip = false;
    if (recChipOn) {
      await phonePage.click(recChipOn[0], recChipOn[1]);
      phoneRecorded = await phonePage.waitFor((t) => /● 0:0[1-9]/.test(t) && t.includes(" ■ "), "phone recording >= 1 s with stop chip", 10000);
      await sleep(300);
      const stopChip = await phonePage.find(" ■ ");
      stopChipFound = !!stopChip;
      if (stopChip) {
        await phonePage.click(stopChip[0], stopChip[1]);
        phoneDraftChip = await phonePage.waitFor(
          (t) => t.includes("Voice message · 0:0") && t.includes("✕"),
          "phone voice draft chip after tapping stop",
          8000,
        );
      }
    }
    const phoneAfter = await waitVoice(phonePage, (s) => s.trackCount >= 1 && s.allEnded, 6000);
    ok("voice: phone key bar hides Rec when OFF, shows Rec when ON, tap Rec starts and tap ■ keeps draft",
      !recChipOff && !!recChipOn && phoneGumBeforeTap === 0 &&
        phoneRecorded && stopChipFound && phoneDraftChip && !!phoneAfter && phoneAfter.allEnded,
      JSON.stringify({
        off: !!recChipOff, on: !!recChipOn, gumBefore: phoneGumBeforeTap,
        recorded: phoneRecorded, stopChipFound, phoneDraftChip, tracks: phoneAfter?.trackStates,
      }));

    // 8b. H3: tapping phone key bar " ■ " stops active recording even while a modal (Palette) is open.
    const phoneDraftX = await phonePage.find("✕");
    if (phoneDraftX) {
      await phonePage.click(phoneDraftX[0], phoneDraftX[1]);
      await phonePage.waitGone("✕", 4000);
    }
    const tracksBeforeModalStop = (await voiceState(phonePage)).trackCount;
    const recAgain = await phonePage.find("Rec");
    let modalStopStarted = false;
    let modalPalOpen = false;
    let modalStopEnded = null;
    if (recAgain) {
      await phonePage.click(recAgain[0], recAgain[1]);
      modalStopStarted = await phonePage.waitFor((t) => /● 0:0\d/.test(t) && t.includes(" ■ "), "phone recording before modal", 10000);
      const palChip = (await phonePage.find("≡")) ?? (await phonePage.find("☰"));
      if (palChip) {
        await phonePage.click(palChip[0], palChip[1]);
        modalPalOpen = await phonePage.waitText("Command palette", 5000);
      }
      const stopOverModal = await phonePage.find(" ■ ");
      if (stopOverModal) {
        await phonePage.click(stopOverModal[0], stopOverModal[1]);
        modalStopEnded = await waitVoice(
          phonePage,
          (s) => s.trackCount > tracksBeforeModalStop && s.allEnded,
          6000,
        );
      }
    }
    ok("voice: tapping phone key bar ■ stops recording even while Command palette modal is open (H3)",
      modalStopStarted && modalPalOpen && !!modalStopEnded && modalStopEnded.allEnded,
      JSON.stringify({ modalStopStarted, modalPalOpen, tracks: modalStopEnded?.trackStates }));
  } finally {
    await unsupPage.close().catch(() => {});
    await deskPage.close().catch(() => {});
    await phonePage.close().catch(() => {});
    const bobToken = bobAuth?.access_token;
    if (bobToken) {
      if (roomId) {
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, bobToken, {}).catch(() => {});
      }
      await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
    }
  }
} else if (part("voice")) {
  info("the browser voice check (part 5a-7) needs a session page URL: skipped");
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

  // 6f. Too-large file (huge.bin, 105,000,000 bytes, just over the 100 MiB the browser
  // sends of one file since 1.6, which a refusal writes as 104 MB): named in UI as too large,
  // NEVER read (0 arrayBuffer calls).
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
  const hugeToast = !!hugeChooser && (await page.waitFor(
    (t) => t.includes("huge.bin is") && t.includes("too large to send from the browser (limit 104 MB)"),
    "huge.bin refused"));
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
  const giantToast = await page.waitText("giant.mkv is 150 MB, too large to send");
  const giantReads = await page.eval("window.__reads.slice()");
  ok("too-large file (drop): named as too large and never read",
    giantToast && giantReads.length === 0,
    `reads=${giantReads.length}`);
}

// --- 7. The service worker (step 17) -------------------------------------------------

// A built worker's name, version and files (as tools/post_build.py wrote them).
function workerOf(dir) {
  const text = readFileSync(`${dir}/sw.js`, "utf8");
  const build = JSON.parse(text.match(/const BUILD = (".*?");/)?.[1] ?? '""');
  const files = JSON.parse(text.match(/const FILES = (\[[\s\S]*?\]);\n/)?.[1] ?? "[]");
  const onDemand = JSON.parse(text.match(/const ON_DEMAND = (\[[\s\S]*?\]);\n/)?.[1] ?? "[]");
  return { build, files, onDemand, version: build.slice(0, build.lastIndexOf("-")) };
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

// --- Notifications while the app is closed (Web Push) ---------------------------------

// Headless Chromium reaches no push service: the pushes are made here as the worker gets
// them (a PushEvent with the gateway's payload), and so are the taps on them.
if (part("push")) {
  const page = await Page.open("push", demoUrl);
  await page.cmd("ServiceWorker.enable");
  await page.waitText("Rooms");
  let registration = null;
  for (let i = 0; i < 150 && registration?.active !== "activated"; i++) {
    await sleep(100);
    registration = await page.eval(REGISTRATION);
  }
  await send("Browser.grantPermissions", {
    permissions: ["notifications"],
    origin,
    browserContextId: page.browserContextId,
  });
  const key = randomBytes(32).toString("hex");
  const roomId = "!pushroom-secret:example.org";
  const roomName = "Push Secret Room";
  const senderName = "Push Secret Sender";
  secret(key, roomId, roomName, senderName);
  // The page's notify::room_tag: HMAC-SHA256 over "room", the id and "", each after its
  // length (8 bytes, little-endian); the first 16 bytes in hex.
  const tagOf = (hexKey, room) => {
    const mac = createHmac("sha256", Buffer.from(hexKey, "hex"));
    for (const piece of ["room", room, ""]) {
      const bytes = Buffer.from(piece, "utf8");
      const length = Buffer.alloc(8);
      length.writeBigUInt64LE(BigInt(bytes.length));
      mac.update(length);
      mac.update(bytes);
    }
    return mac.digest().subarray(0, 16).toString("hex");
  };
  const tag = tagOf(key, roomId);
  const roomTag = `mr-room-${tag}`;
  const inWorker = (expression) => evalInWorker(page.browserContextId, pageUrl, expression);
  const postKey = (value) =>
    page.eval(`navigator.serviceWorker.ready.then((r) => {
      r.active.postMessage({ type: "push-key", key: ${JSON.stringify(value)} });
      return true;
    })`);
  const keptKey = async (want) => {
    let kept = null;
    for (let i = 0; i < 50; i++) {
      kept = await inWorker("readPushKey().then((k) => k ?? null)").catch(() => "unread");
      if (kept === want) break;
      await sleep(100);
    }
    return kept;
  };
  // A push as the worker gets it; what is shown afterwards (the earlier ones closed).
  const push = (data) =>
    inWorker(`(async () => {
      for (const n of await self.registration.getNotifications()) n.close();
      const ev = new PushEvent("push", ${data === undefined ? "{}" : `{ data: ${JSON.stringify(data)} }`});
      // Script-made ExtendableEvents forbid the native waitUntil: the promise is kept.
      const waited = [];
      ev.waitUntil = (p) => waited.push(Promise.resolve(p));
      self.dispatchEvent(ev);
      await Promise.all(waited);
      return (await self.registration.getNotifications()).map((n) => ({
        title: n.title, body: n.body, tag: n.tag, icon: n.icon, badge: n.badge, data: n.data,
      }));
    })()`);
  // A tap on the newest notification, with openWindow and focus counted, not done.
  const tap = () =>
    inWorker(`(async () => {
      const all = await self.registration.getNotifications();
      const n = all[all.length - 1];
      if (!n) return null;
      const ev = new NotificationEvent("notificationclick", { notification: n });
      const waited = [];
      ev.waitUntil = (p) => waited.push(Promise.resolve(p));
      const opened = [];
      let focused = 0;
      const origOpen = self.clients.openWindow;
      const origFocus = WindowClient.prototype.focus;
      self.clients.openWindow = (url) => { opened.push(String(url)); return Promise.resolve(null); };
      WindowClient.prototype.focus = function () { focused++; return Promise.resolve(this); };
      try {
        self.dispatchEvent(ev);
        await Promise.all(waited);
      } finally {
        self.clients.openWindow = origOpen;
        WindowClient.prototype.focus = origFocus;
      }
      return { opened, focused, left: (await self.registration.getNotifications()).length };
    })()`);

  await postKey(key);
  ok("the page hands the service worker its tag key, which it keeps for its scope",
    registration?.active === "activated" && (await keptKey(key)) === key);
  // Only a top-level window of this origin and scope is the app's: it alone hands over
  // the key, hears of a push, or is offered a tapped notification.
  const windows = await inWorker(`[
    isAppWindow({ frameType: "top-level", url: SCOPE }),
    isAppWindow({ frameType: "top-level", url: SCOPE + "?demo" }),
    isAppWindow({ frameType: "nested", url: SCOPE }),
    isAppWindow({ frameType: "auxiliary", url: SCOPE }),
    isAppWindow({ frameType: "top-level", url: "https://other.example/" }),
    isAppWindow({ frameType: "top-level", url: "not a url" }),
    isAppWindow(null),
  ]`).catch(() => null);
  ok("only a top-level window of the app's origin and scope counts as the app's",
    JSON.stringify(windows) === JSON.stringify([true, true, false, false, false, false, false]),
    JSON.stringify(windows));

  const icon = new URL("icons/icon-192.png", pageUrl).href;
  const badge = new URL("icons/badge-96.png", pageUrl).href;
  const payload = { room_id: roomId, event_id: "$push1", room_name: roomName, sender_display_name: senderName, unread: 3 };
  let shown = await push(JSON.stringify(payload));
  let mine = shown.filter((n) => n.tag === roomTag);
  ok("a push shows the room's name and who wrote, from our own icons, tagged as the page tags the room",
    shown.length === 1 && mine.length === 1 && mine[0].title === roomName &&
      mine[0].body === `New message from ${senderName}` && mine[0].icon === icon && mine[0].badge === badge &&
      mine[0].data?.room_id === roomId && mine[0].data?.push === true && mine[0].data?.tag === tag &&
      mine[0].data?.kind === "notice",
    `${shown.length} shown, ${mine.length} with the room's tag`);
  shown = await push(JSON.stringify({ room_id: roomId, sender_display_name: senderName }));
  ok("without the room's name the sender's is the title",
    shown.length === 1 && shown[0].tag === roomTag && shown[0].title === senderName &&
      shown[0].body === `New message from ${senderName}`);
  shown = await push(JSON.stringify({
    room_id: roomId,
    room_name: "Push\u202e Secret\u0007 Room",
    sender_display_name: "\u200bPush Secret Sender",
  }));
  ok("control, invisible and direction characters are taken out of the names",
    shown.length === 1 && shown[0].title === roomName && shown[0].body === `New message from ${senderName}`);
  // The joiners stay, as in the page's notifications: an emoji of several (ZWJ) and a
  // Persian word (ZWNJ).
  const joined = "Push Secret \u{1f469}\u200d\u{1f4bb} \u0645\u06cc\u200c\u062e\u0648\u0627\u0645";
  secret(joined);
  shown = await push(JSON.stringify({ room_id: roomId, room_name: joined, sender_display_name: joined }));
  ok("the joiners of emoji and scripts stay in the names (ZWJ, ZWNJ)",
    shown.length === 1 && shown[0].title === joined && shown[0].body === `New message from ${joined}`);

  // Whatever comes, a notification is shown (iOS takes a silent subscription back).
  const bad = [
    [undefined, "matrix-rat"],
    ["", "matrix-rat"],
    ["not json", "matrix-rat"],
    ["[1, 2]", "matrix-rat"],
    ["x".repeat(5000), "matrix-rat"],
    [JSON.stringify({ room_id: "no sigil", room_name: roomName }), roomName],
    [JSON.stringify({ room_id: `!${"a".repeat(300)}` }), "matrix-rat"],
  ];
  const badShown = [];
  for (const [data, title] of bad) {
    const got = await push(data);
    badShown.push(got.length === 1 && got[0].tag === "mr-push" && got[0].title === title &&
      got[0].body === "New message" && got[0].data?.push === true && typeof got[0].data?.room_id !== "string");
  }
  ok("a push that cannot be read still shows a notification: New message, untagged by room",
    badShown.every(Boolean), badShown.map((good) => (good ? "shown" : "WRONG")).join(" "));

  // A tap with no page of the session: the app opens with the room's tag in the
  // fragment, never the room itself.
  await push(JSON.stringify(payload));
  const tapped = await tap();
  ok("a tap with no page of the session opens the app with only the room's opaque tag in the address",
    tapped?.opened.length === 1 && tapped.opened[0] === `${pageUrl}#notice=${tag}` &&
      !tapped.opened[0].includes("pushroom") && tapped.left === 0,
    tapped ? `${tapped.opened.length} opened, ${tapped.focused} focused` : "no notification");
  await push(undefined);
  const tappedPlain = await tap();
  ok("a tap on a push without a room brings the app's window to the front, opening none",
    tappedPlain?.opened.length === 0 && tappedPlain.focused === 1,
    tappedPlain ? `${tappedPlain.opened.length} opened, ${tappedPlain.focused} focused` : "no notification");

  // Push off (or a logout): the key goes, and a push no longer names the room's tag.
  await postKey(null);
  const forgot = await keptKey(null);
  shown = await push(JSON.stringify(payload));
  ok("without the key the worker tags no room, and still shows the push",
    forgot === null && shown.length === 1 && shown[0].tag === "mr-push" && shown[0].data?.tag === null &&
      shown[0].title === roomName);
  await inWorker("self.registration.getNotifications().then((all) => { all.forEach((n) => n.close()); return true; })");
  await page.close();

  // The app opened for a tap reads the tag and takes it out of the address at once
  // (with no session here it opens nothing: the room is matched after the login).
  const tapUrl = `${pageUrl}#notice=${tag}`;
  const opened = await Page.open("push-open", tapUrl);
  const loginShown = await opened.waitText("Log in to Matrix", 60000);
  const address = await opened.eval("({ hash: location.hash, path: location.pathname, search: location.search })");
  ok("the app opened for a tap takes the room's tag out of the address",
    loginShown && address.hash === "" && address.path === new URL(pageUrl).pathname && address.search === "",
    `hash ${address.hash === "" ? "gone" : "kept"}`);
  await opened.close();
  const other = await Page.open("push-other", `${pageUrl}#notice=not-a-tag`);
  await other.waitText("Log in to Matrix", 60000);
  ok("another fragment is left alone", (await other.eval("location.hash")) === "#notice=not-a-tag");
  await other.close();
}

if (part("worker")) {
  const dist = process.env.SMOKE_DIST;
  const next = process.env.SMOKE_NEXT || null;
  const built = workerOf(dist);
  const onDemandPaths = built.onDemand.map(([path]) => path);
  const onDisk = filesOf(dist).filter((file) => file !== "./sw.js" && !onDemandPaths.includes(file));
  const listed = built.files.map(([path]) => path);
  const wrong = built.files.filter(([path, sri]) => !onDisk.includes(path) || integrity(`${dist}/${path}`) !== sri);
  const wrongOnDemand = built.onDemand.filter(
    ([path, sri]) => !/^\.\/syntaxes-[0-9a-f]{16}\.packdump$/.test(path) || integrity(`${dist}/${path}`) !== sri,
  );
  ok("the build wrote its name, precached files, and on-demand syntax pack with integrities into the worker",
    /^\d+\.\d+\.\d+(-[\w.]+)?-[0-9a-f]{16}$/.test(built.build) && same(listed, onDisk) && wrong.length === 0 &&
      built.onDemand.length === 1 && wrongOnDemand.length === 0,
    `${built.build}: ${listed.join(" ")} | onDemand: ${onDemandPaths.join(" ")}`);
  ok("the worker's file list includes the notification icon and monochrome badge",
    listed.includes("./icons/icon-192.png") && listed.includes("./icons/badge-96.png"));
  const own = new Set([new URL(pageUrl).pathname, ...built.files.map(([path]) => new URL(path, pageUrl).pathname)]);
  const syntaxesRel = onDemandPaths[0];
  const syntaxesPath = new URL(syntaxesRel, pageUrl).pathname;
  const syntaxesHref = new URL(syntaxesRel, pageUrl).href;
  const barText = (b) => `matrix-rat ${b.version}`;

  // Cold first visit under live host headers (immutable 1y, no ETag/Last-Modified on
  // wasm/fonts/icons; no-cache on entry files): the page and the service worker's install
  // must share the disk HTTP cache so the wasm and preloaded fonts are each fetched only
  // once, not twice. Uses the fresh temporary profile's default context ("default")
  // because Chromium's incognito context uses an in-memory HTTP cache whose per-entry
  // cap rejects an uncompressed ~19 MiB wasm file.
  const wasmRel = listed.find((p) => p.endsWith("_bg.wasm"));
  const wasmPath = new URL(wasmRel, pageUrl).pathname;
  const boldFontPath = new URL("./fonts/DejaVuSansMono-Bold.woff2", pageUrl).pathname;
  await server("__live_headers");
  let cold = null;
  try {
    await server("__requests");
    cold = await Page.open("worker-cold-live-headers", demoUrl, 1280, 800, "dark", "default");
    await cold.cmd("ServiceWorker.enable");
    await cold.waitText("Rooms");
    let coldReg = null;
    for (let i = 0; i < 150 && coldReg?.active !== "activated"; i++) {
      await sleep(100);
      coldReg = await cold.eval(REGISTRATION);
    }
    const coldHasOffer = (await cold.text()).includes("Update available");
    const coldAsked = await requests();
    const wasmCount = coldAsked.filter((p) => p === wasmPath).length;
    const boldCount = coldAsked.filter((p) => p === boldFontPath).length;
    const synCount = coldAsked.filter((p) => p === syntaxesPath).length;
    ok("cold first visit under immutable/no-ETag headers downloads wasm and bold font only once, skips lazy syntaxes, and shows no spurious update banner",
      coldReg?.active === "activated" && !coldHasOffer && wasmCount === 1 && boldCount === 1 && synCount === 0,
      `active=${coldReg?.active}, offer=${coldHasOffer}, wasm=${wasmCount} (${wasmPath}), bold=${boldCount}, syntaxes=${synCount}`);
  } finally {
    if (cold) {
      await cold.eval(`(async () => {
        for (const r of await navigator.serviceWorker.getRegistrations()) await r.unregister();
        for (const name of await caches.keys()) await caches.delete(name);
      })()`).catch(() => {});
      await cold.close().catch(() => {});
    }
    await server("__default_headers");
  }

  // Corrupted HTTP cache entry for an SRI-pinned file: sw.js tries cache:"default" first,
  // catches the integrity failure, retries once with cache:"reload", and installs cleanly.
  const badgePath = new URL("./icons/badge-96.png", pageUrl).pathname;
  expectSriRetry = true;
  try {
    const poison = await Page.open("worker-sri-retry", new URL("passthrough-check", pageUrl).href);
    await server("__corrupt_once/icons/badge-96.png");
    const poisoned = await poison.eval(`fetch(${JSON.stringify(badgePath)}).then((r) => r.text())`);
    await server("__requests");
    await poison.cmd("ServiceWorker.enable");
    await poison.navigate(demoUrl);
    await poison.waitText("Rooms");
    let retryReg = null;
    for (let i = 0; i < 150 && retryReg?.active !== "activated"; i++) {
      await sleep(100);
      retryReg = await poison.eval(REGISTRATION);
    }
    const retryAsked = await requests();
    const cachedMagic = await poison.eval(`(async () => {
      const c = await caches.open(${JSON.stringify(prefix + built.build)});
      const r = await c.match(${JSON.stringify(new URL("./icons/badge-96.png", pageUrl).href)});
      if (!r) return null;
      const b = new Uint8Array(await r.arrayBuffer());
      return Array.from(b.slice(0, 4));
    })()`);
    ok("a corrupted HTTP cache copy fails SRI on install and recovers via one cache-reload retry",
      poisoned === "corrupted-cache-entry" && retryReg?.active === "activated" &&
        retryAsked.includes(badgePath) && same(cachedMagic, [0x89, 0x50, 0x4e, 0x47]),
      `poisoned=${poisoned}, active=${retryReg?.active}, refetched=${retryAsked.includes(badgePath)}, magic=${JSON.stringify(cachedMagic)}`);
    await poison.close();
  } finally {
    expectSriRetry = false;
    await server("__default_headers");
  }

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

  // Lazy syntect packdump: not fetched on code-free rooms, fetched once with SRI on the
  // first fenced code block, automatically highlights the block, and serves from Cache
  // Storage offline on reload.
  const sendRustFence = async (tab, bodyLine) => {
    await tab.type("```rust");
    await tab.key("Enter", "Enter", 13, 8); // Shift+Enter newline
    await tab.type(bodyLine);
    await tab.key("Enter", "Enter", 13, 8);
    await tab.type("```");
    await tab.key("Enter", "Enter", 13);
  };
  const codeHighlighted = (tab, needle) =>
    tab.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      for (const row of g.children) {
        const cells = [...row.children];
        const txt = cells.map((s) => s.textContent || ' ').join('');
        const idx = txt.indexOf(${JSON.stringify(needle)});
        if (idx < 0) continue;
        const fnCol = idx;
        const numCol = txt.indexOf('42', idx);
        if (numCol < 0) continue;
        const cFn = getComputedStyle(cells[fnCol]).color;
        const cNum = getComputedStyle(cells[numCol]).color;
        return { cFn, cNum, distinct: cFn !== cNum };
      }
      return null;
    })()`);

  await server("__requests");
  await sendRustFence(page, "fn hello() -> u32 { 42 }");
  let hl = null;
  for (let i = 0; i < 80; i++) {
    hl = await codeHighlighted(page, "fn hello()");
    if (hl?.distinct) break;
    await sleep(100);
  }
  const synFirstAsked = (await requests()).filter((p) => p === syntaxesPath).length;
  const synCached = (await page.eval(CACHES))[prefix + built.build]?.includes(syntaxesHref) === true;
  ok("first fenced code block fetches lazy syntaxes once with SRI, highlights automatically, and caches in SW",
    synFirstAsked === 1 && hl?.distinct === true && synCached,
    `fetched=${synFirstAsked}, hl=${JSON.stringify(hl)}, cached=${synCached}`);

  await server("__requests");
  cut = true;
  await network(true);
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  await sendRustFence(page, "fn offline() -> u32 { 42 }");
  let hlOff = null;
  for (let i = 0; i < 80; i++) {
    hlOff = await codeHighlighted(page, "fn offline()");
    if (hlOff?.distinct) break;
    await sleep(100);
  }
  const synOfflineAsked = (await requests()).filter((p) => p !== "/sw.js");
  await network(false);
  cut = false;
  ok("after caching, fenced code blocks highlight offline from SW Cache Storage with zero server requests",
    hlOff?.distinct === true && synOfflineAsked.length === 0,
    `hlOff=${JSON.stringify(hlOff)}, asked=${synOfflineAsked.join(" ") || "none"}`);

  // From one build to the next (check/next-build.sh): a second tab, then the next build at
  // the same address. Also keep a lone uncontrolled first-visit tab open across the swap
  // to verify it offers the later build and Reload actually loads Build 2.
  if (next) {
    const nextBuilt = workerOf(next);
    const firstVisit = await Page.open("worker-first-visit", demoUrl);
    await firstVisit.cmd("ServiceWorker.enable");
    const dedupFirst = await Page.open("worker-dedup-first", demoUrl);
    await dedupFirst.cmd("ServiceWorker.enable");
    let dedupCtrl = null;
    let firstVisitReg = null;
    try {
      await firstVisit.waitText("Rooms");
      for (let i = 0; i < 150 && firstVisitReg?.active !== "activated"; i++) {
        await sleep(100);
        firstVisitReg = await firstVisit.eval(REGISTRATION);
      }
      const firstUncontrolled = await firstVisit.eval("navigator.serviceWorker.controller === null");
      const firstSpuriousOffer = (await firstVisit.text()).includes("Update available");

      await dedupFirst.waitText("Rooms");
      let dedupReg = null;
      for (let i = 0; i < 150 && dedupReg?.active !== "activated"; i++) {
        await sleep(100);
        dedupReg = await dedupFirst.eval(REGISTRATION);
      }
      // Open a controlled sibling in dedupFirst's browser context BEFORE the swap so Build 2
      // stays in `registration.waiting` (instead of auto-activating) when dedupFirst updates.
      dedupCtrl = await Page.open("worker-dedup-ctrl", demoUrl, 1280, 800, "dark", dedupFirst.browserContextId);
      await dedupCtrl.waitText("Rooms");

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
    const statusOffer = async (tab) => tab.eval(`(() => {
      const g = ${GRID}; if (!g || g.children.length === 0) return { text: '', reload: null };
      const last = g.children[g.children.length - 1];
      const cells = [...last.children];
      const text = cells.map((s) => s.textContent || ' ').join('');
      const idx = text.indexOf(' Reload ');
      let reload = null;
      if (idx >= 0) {
        const first = cells[idx].getBoundingClientRect();
        const end = cells[idx + ' Reload '.length - 1].getBoundingClientRect();
        const cx = (first.left + end.right) / 2;
        const cy = (first.top + first.bottom) / 2;
        const hit = document.elementFromPoint(cx, cy);
        const bd = document.getElementById('backdrop');
        const backdropCoversReload = !!bd && !bd.hidden && [...bd.querySelectorAll('.mr-backdrop-rect')]
          .filter((el) => !el.hidden && getComputedStyle(el).display !== 'none')
          .some((el) => {
            const r = el.getBoundingClientRect();
            return cx >= r.left && cx <= r.right && cy >= r.top && cy <= r.bottom;
          });
        const dimmed = backdropCoversReload || cells.slice(idx, idx + ' Reload '.length)
          .some((c) => parseFloat(getComputedStyle(c).opacity) < 0.8);
        reload = {
          left: first.left,
          right: end.right,
          cx,
          cy,
          width: innerWidth,
          dimmed,
          hittable: !!hit && document.getElementById('term')?.contains(hit) === true,
        };
      }
      const barEl = document.getElementById('bar');
      return {
        text,
        hasOffer: text.includes('Update available') && idx >= 0,
        reload,
        barHidden: barEl?.hidden === true,
        barHeight: barEl?.getBoundingClientRect().height ?? -1,
      };
    })()`);
    const offered = async (tab) => {
      let state = await statusOffer(tab);
      let bar = await tab.update();
      for (let i = 0; i < 300 && (!state.hasOffer || bar.button === null); i++) {
        await sleep(100);
        state = await statusOffer(tab);
        bar = await tab.update();
      }
      return { ...state, bar };
    };
    const midStatus = await statusOffer(page);
    ok("a page that starts while the next build is still installing does not offer it yet",
      installing?.installing !== null && !installing.waiting && midBar?.button === null && !midStatus.hasOffer,
      JSON.stringify(installing));
    const offer = await offered(page);
    if (!offer.hasOffer) {
      info(`registration: ${JSON.stringify(await page.eval(REGISTRATION))}`);
      info(`asked of the server since the swap: ${(await server("__requests")).join(" ")}`);
      info(`the worker's versions: ${workerLog.join("; ")}`);
    }
    ok("the next build's worker installs and waits, and the engine status line offers it with #bar hidden (both tabs drawn)",
      offer.hasOffer && offer.barHidden && offer.barHeight === 0 &&
        offer.bar.version === barText(built) && drawn.every(Boolean),
      `${offer.bar.version} | ${offer.text.trim()}`);
    // Without an offer the rest cannot be checked.
    if (offer.hasOffer) {
      await page.screenshot("10-update-offered.png");
      // On a phone: 360 px wide. #bar stays hidden, grid fits from top 0, and the
      // status-line Update available + Reload pill fit inside 360 px and are hittable.
      await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 5 });
      await page.cmd("Emulation.setDeviceMetricsOverride", { width: 360, height: 640, deviceScaleFactor: 1, mobile: true });
      await sleep(500);
      const phone = await page.waitGeometry(fits);
      const narrow = await statusOffer(page);
      ok("on a 360 px phone viewport #bar stays hidden, the grid fits, and the status-line Reload pill fits and is hittable",
        narrow.barHidden && narrow.barHeight === 0 && fits(phone) &&
          narrow.hasOffer && narrow.reload !== null &&
          narrow.reload.left >= 0 && narrow.reload.right <= narrow.reload.width && narrow.reload.hittable,
        JSON.stringify(narrow));
      await page.screenshot("10-update-phone.png");
      await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: false });
      await page.size(1280, 800);
      await sleep(500);
      const desktop = await page.waitGeometry(fits);
      ok("back on desktop #bar stays hidden and the grid fills from top 0",
        desktop.barHidden && desktop.barHeight === 0 && desktop.term.top === 0 && fits(desktop),
        sizeNote(desktop));
      const secondOffer = await offered(second);
      ok("the other tab offers it in its status line too",
        secondOffer.hasOffer && secondOffer.barHidden && secondOffer.bar.version === barText(built),
        `${secondOffer.bar.version} | ${secondOffer.text.trim()}`);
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
        stillDrawn && still.hasOffer && still.bar.version === barText(built) && waiting,
        `${still.bar.version} | waiting: ${waiting}`);

      // Command Palette offers 'Reload for new build' while an update is waiting.
      await page.key("p", "KeyP", 80, 2);
      await page.waitText("Command palette");
      await page.type("reload");
      const reloadChoice = await page.waitText("Reload for new build");
      ok("Command Palette offers 'Reload for new build' while an update is waiting", reloadChoice);
      await page.key("Escape", "Escape", 27);
      await page.waitGone("Command palette");

      // Fix 3 (Report A): status-line Update Reload pill remains un-dimmed and clickable
      // even while a modal with a backdrop (Help) is open; clicking Reload activates Build 2.
      await page.key("F1", "F1", 112);
      await page.waitText("This help");
      await sleep(100);
      const modalOffer = await statusOffer(page);
      ok("status-line Update Reload pill stays un-dimmed and hittable over an open modal with backdrop",
        modalOffer.hasOffer && modalOffer.reload !== null && !modalOffer.reload.dimmed && modalOffer.reload.hittable,
        JSON.stringify(modalOffer));
      if (modalOffer.reload) {
        await page.click(modalOffer.reload.cx, modalOffer.reload.cy);
      } else {
        await page.key("p", "KeyP", 80, 2);
        await page.waitText("Command palette");
        await page.type("reload");
        await page.waitText("Reload for new build");
        await page.key("Enter", "Enter", 13);
      }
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
      const afterStatus = await statusOffer(page);
      await page.key("F1", "F1", 112);
      const nextHelp = await page.waitText(barText(nextBuilt));
      await page.key("Escape", "Escape", 27);
      await page.waitGone("This help");
      ok("Reload brings the next build: Help shows Build 2's version and the status-line offer is gone",
        after.version === barText(nextBuilt) && !after.shown && !afterStatus.hasOffer &&
          afterStatus.barHidden && afterDrawn && nextHelp,
        `${offer.bar.version} -> ${after.version}`);
      await page.screenshot("11-updated.png");
      const secondAfter = await updated(second);
      const secondAfterDrawn = await second.waitText("Rooms");
      const secondAfterStatus = await statusOffer(second);
      ok("the other tab follows: it loads again in the next build and its offer is gone",
        secondAfter.version === barText(nextBuilt) && !secondAfter.shown &&
          !secondAfterStatus.hasOffer && secondAfterDrawn,
        secondAfter.version);
      kept = await page.eval(CACHES);
      ok("the first build's cache is gone", same(Object.keys(kept), [prefix + nextBuilt.build]) &&
        same(kept[prefix + nextBuilt.build], addresses(nextBuilt)),
        Object.keys(kept).map((name) => name.slice(prefix.length)).join(", "));

      // Lone uncontrolled first-visit page: Build 2 is now served, so asking the
      // registration for an update installs and auto-activates Build 2 without a waiting
      // worker; the status line must still offer Reload and clicking Reload must load
      // Build 2 cleanly.
      await firstVisit.eval(`navigator.serviceWorker.getRegistration().then((r) => r?.update()).catch(() => {})`);
      const firstOffer = await offered(firstVisit);
      const stillUncontrolled = await firstVisit.eval("navigator.serviceWorker.controller === null");
      if (firstOffer.reload) {
        await firstVisit.click(firstOffer.reload.cx, firstOffer.reload.cy);
      }
      const firstAfter = await updated(firstVisit);
      const firstAfterDrawn = await firstVisit.waitText("Rooms");
      const firstControlledAfter = await firstVisit.eval("navigator.serviceWorker.controller !== null");
      const firstAfterStatus = await statusOffer(firstVisit);
      ok("uncontrolled first-visit page offers a later build and Reload loads the next build",
        firstVisitReg?.active === "activated" && firstUncontrolled && !firstSpuriousOffer &&
          firstOffer.hasOffer && firstOffer.reload !== null && stillUncontrolled &&
          firstAfter.version === barText(nextBuilt) && firstAfterDrawn &&
          firstControlledAfter && !firstAfterStatus.hasOffer,
        `${firstOffer.bar.version} -> ${firstAfter.version} (uncontrolled=${firstUncontrolled}/${stillUncontrolled}, controlledAfter=${firstControlledAfter})`);

      // Uncontrolled page with a pinned waiting worker: clicking Reload twice against the
      // same waiting worker must attach at most ONE `statechange` listener before reloading.
      await dedupFirst.eval(`navigator.serviceWorker.getRegistration().then((r) => r?.update()).catch(() => {})`);
      const dedupOffer1 = await offered(dedupFirst);
      const dedupHasWaiting = await dedupFirst.eval(`navigator.serviceWorker.getRegistration().then((r) => !!r?.waiting && navigator.serviceWorker.controller === null)`);
      // Spy AFTER Build 2 is already waiting so only `activate()` listeners are counted;
      // fail the first `postMessage("activate")` so Reload is offered again for a second click.
      await dedupFirst.eval(`(() => {
        const st = { statechangeAdds: 0, postCalls: 0 };
        const save = () => sessionStorage.setItem("mr.test_sw_dedup", JSON.stringify(st));
        save();
        const origAdd = ServiceWorker.prototype.addEventListener;
        ServiceWorker.prototype.addEventListener = function(type, fn, opts) {
          if (type === "statechange") {
            st.statechangeAdds += 1;
            save();
          }
          return origAdd.call(this, type, fn, opts);
        };
        const origPost = ServiceWorker.prototype.postMessage;
        ServiceWorker.prototype.postMessage = function(msg) {
          if (msg === "activate") {
            st.postCalls += 1;
            save();
            if (st.postCalls === 1) throw new Error("simulated first activate failure");
          }
          return origPost.apply(this, arguments);
        };
      })()`);
      if (dedupOffer1.reload) {
        await dedupFirst.click(dedupOffer1.reload.cx, dedupOffer1.reload.cy);
      }
      // Wait for first attempt to fail and return the status-line Reload button.
      let dedupOffer2 = null;
      for (let i = 0; i < 60; i++) {
        await sleep(100);
        const raw = await dedupFirst.eval(`sessionStorage.getItem("mr.test_sw_dedup")`);
        const parsed = raw ? JSON.parse(raw) : null;
        const cur = await statusOffer(dedupFirst);
        if (parsed?.postCalls >= 1 && cur.hasOffer && cur.reload) {
          dedupOffer2 = cur;
          break;
        }
      }
      if (dedupOffer2?.reload) {
        await dedupFirst.click(dedupOffer2.reload.cx, dedupOffer2.reload.cy);
      }
      const dedupAfter = await updated(dedupFirst);
      const dedupAfterDrawn = await dedupFirst.waitText("Rooms");
      const dedupStats = await dedupFirst.eval(`(() => {
        const raw = sessionStorage.getItem("mr.test_sw_dedup");
        sessionStorage.removeItem("mr.test_sw_dedup");
        return raw ? JSON.parse(raw) : null;
      })()`);
      ok("repeated Reload clicks on an uncontrolled page attach at most one statechange listener to the waiting worker",
        dedupHasWaiting && !!dedupOffer2?.reload &&
          dedupStats?.postCalls >= 2 && dedupStats?.statechangeAdds === 1 &&
          dedupAfter.version === barText(nextBuilt) && dedupAfterDrawn,
        `hasWaiting=${dedupHasWaiting}, stats=${JSON.stringify(dedupStats)}, after=${dedupAfter.version}`);
    }
    } finally {
      if (dedupCtrl) await dedupCtrl.close().catch(() => {});
      await dedupFirst.close().catch(() => {});
      await firstVisit.close().catch(() => {});
    }
  } else {
    info("no SMOKE_NEXT: the update from one build to the next is not checked");
  }
}

// --- 5d. Olm unwedge repair (Task 274, Case 6a): lost Olm session heals on sender's next msg ---

if (sessionUrl && part("olm-unwedge")) {
  const homeserver = new URL(sessionUrl).origin;
  const cs = async (method, path, token, body) => {
    const headers = {};
    if (token) headers.Authorization = `Bearer ${token}`;
    if (body !== undefined) headers["Content-Type"] = "application/json";
    const res = await fetch(`${homeserver}${path}`, {
      method,
      headers,
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });
    const text = await res.text();
    let json = null;
    try { json = JSON.parse(text); } catch {}
    return { ok: res.ok, status: res.status, json };
  };
  const readKept = async (page) => {
    const kept = await page.eval(`(() => {
      let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
      return { r, p: localStorage.getItem('mr.passphrase') };
    })()`);
    if (kept?.r) {
      secret(kept.r.store, kept.r.tokens?.access, kept.r.tokens?.refresh);
      secrets.push(kept.r.user, kept.r.device);
    }
    if (kept?.p) secret(kept.p);
    return kept?.r ?? null;
  };
  const loginPage = async (name, user, password, context = null) => {
    secret(password);
    const page = await Page.open(name, null, 1280, 800, "dark", context, true);
    await page.navigate(sessionUrl);
    await page.waitText("Log in to Matrix", 60000);
    await page.clearField();
    await page.type(homeserver);
    await page.key("Tab", "Tab", 9);
    await page.type(user);
    await page.key("Tab", "Tab", 9);
    await page.type(password);
    await page.key("Enter", "Enter", 13);
    const synced = await page.waitFor((t) => isSyncedScreen(t), `synced session for ${name}`, 60000);
    const rec = await readKept(page);
    return { page, synced, rec };
  };
  const setUpRecoveryOn = async (page, password) => {
    const offered = await page.waitText("Set up recovery", 25000);
    if (!offered) return { ok: false, key: null, why: "no Set up recovery offer" };
    await sleep(1000);
    await page.key("Enter", "Enter", 13);
    const next = await page.waitFor(
      (t) => t.includes("Your recovery key") || t.includes("account password"),
      "UIAA password or recovery key",
      30000,
    );
    if (!next) return { ok: false, key: null, why: "timed out after Set up" };
    let t = await page.text();
    if (t.includes("account password")) {
      await sleep(900);
      await page.type(password);
      await page.key("Enter", "Enter", 13);
      const gotKey = await page.waitText("Your recovery key", 30000);
      if (!gotKey) return { ok: false, key: null, why: "timed out after password" };
      t = await page.text();
    }
    const flat = t.replace(/[│╭╮╰╯─]/g, " ").replace(/\s+/g, " ");
    const m = /\b(Es[1-9A-HJ-NP-Za-km-z]{2}(?:\s+[1-9A-HJ-NP-Za-km-z]{4}){11})\b/.exec(flat);
    const key = m ? m[1] : null;
    if (key) {
      secret(key);
      for (const g of key.split(/\s+/)) secrets.push(g);
    }
    await sleep(1300);
    const savedBtn = await page.find("I've saved it");
    if (savedBtn) {
      await page.click(savedBtn[0], savedBtn[1]);
    } else {
      await page.key("Tab", "Tab", 9);
      await page.key("Tab", "Tab", 9);
      await page.key("Enter", "Enter", 13);
    }
    const closedKey = await page.waitGone("Your recovery key", 10000);
    for (let i = 0; i < 3; i++) {
      const cur = await page.text();
      if (!cur.includes("Key backup") && !cur.includes("Set up recovery")) break;
      await page.key("Escape", "Escape", 27);
      await sleep(300);
    }
    return { ok: !!key && closedKey, key, why: key ? (closedKey ? "ok" : "key dialog stayed open") : "key not parsed" };
  };
  const unlockHistoryOn = async (page, recoveryKey) => {
    const offered = await page.waitText("Unlock encrypted history", 25000);
    if (!offered) return { ok: false, why: "no Unlock encrypted history offer" };
    await sleep(1000);
    await page.eval(`(() => {
      const dt = new DataTransfer();
      dt.setData("text/plain", ${JSON.stringify(recoveryKey)});
      document.dispatchEvent(new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }));
      return true;
    })()`);
    await sleep(200);
    await page.key("Enter", "Enter", 13);
    const gone = await page.waitGone("Unlock encrypted history", 30000);
    return { ok: gone, why: gone ? "ok" : "unlock dialog stayed open" };
  };
  const openRoomOn = async (page, roomName) => {
    await page.key("k", "KeyK", 75, 2);
    await page.type(roomName.toLowerCase());
    const listed = await page.waitFor(
      (t) => t.split("\n").slice(2).some((l) => l.slice(0, 28).toLowerCase().includes(roomName.toLowerCase())),
      `filtered ${roomName}`,
      30000,
    );
    if (!listed) return false;
    await page.key("Enter", "Enter", 13);
    const opened = await page.waitFor(
      (t) => t.split("\n")[0].includes(roomName),
      `${roomName} header`,
      15000,
    );
    await page.key("k", "KeyK", 75, 2);
    await page.key("Escape", "Escape", 27);
    return opened;
  };
  const sendMessageOn = async (page, body) => {
    const g = await page.geometry();
    const cell = await page.find("3 Message");
    if (cell) await page.click(cell[0], cell[1] + g.cellH);
    await page.type(body);
    await page.key("Enter", "Enter", 13);
    return page.waitFor(
      (t) => t.split("3 Message")[0].includes(body),
      `sent ${body}`,
      20000,
    );
  };
  const shieldStateFor = (screenText, marker) => {
    const above = screenText.split("3 Message")[0] ?? "";
    const lines = above.split("\n");
    const idx = lines.findIndex((l) => l.includes(marker));
    if (idx < 0) return { visible: false, unconfirmed: false };
    const line = lines[idx];
    const next = lines[idx + 1] ?? "";
    const unconfirmed =
      line.includes("sender not confirmed") ||
      (/^\s*sender not confirmed\b/.test(next) && !next.includes("unw-"));
    return { visible: true, unconfirmed };
  };
  // Clicks a timeline message, presses `i` to open Message details, reads whether
  // "sender not confirmed" is shown inside the modal, and closes it with Escape.
  const detailsUnconfirmedFor = async (page, marker) => {
    const pt = await page.find(marker, 25);
    if (!pt) return { opened: false, unconfirmed: true };
    await page.click(pt[0], pt[1]);
    await sleep(150);
    await page.key("i", "KeyI", 73);
    const opened = await page.waitText("Message details", 5000);
    const modalText = opened ? await page.text() : "";
    // Inspect only the Message details popup lines (between "╭ Message details" and "╰").
    const lines = modalText.split("\n");
    const start = lines.findIndex((l) => l.includes("Message details"));
    let box = "";
    if (start >= 0) {
      for (let i = start; i < lines.length; i++) {
        box += lines[i] + "\n";
        if (i > start && lines[i].includes("╰")) break;
      }
    }
    const unconfirmed = box.includes("sender not confirmed");
    if (opened) {
      await page.key("Escape", "Escape", 27);
      await page.waitGone("Message details", 5000);
    }
    return { opened, unconfirmed };
  };
  const waitEncSessionId = async (token, targetRoomId, senderUserId, timeoutMs = 15000) => {
    const end = Date.now() + timeoutMs;
    while (Date.now() < end) {
      const res = await cs(
        "GET",
        `/_matrix/client/v3/rooms/${encodeURIComponent(targetRoomId)}/messages?dir=b&limit=20`,
        token,
      );
      for (const ev of res.json?.chunk ?? []) {
        if (ev.type === "m.room.encrypted" && ev.sender === senderUserId && ev.content?.session_id) {
          secrets.push(ev.content.session_id);
          if (ev.event_id) secrets.push(ev.event_id);
          return ev.content.session_id;
        }
      }
      await sleep(250);
    }
    return null;
  };
  const waitSessionBackedUp = async (r1Token, targetRoomId, sessionId, timeoutMs = 30000) => {
    if (!sessionId) return false;
    const end = Date.now() + timeoutMs;
    while (Date.now() < end) {
      const ver = await cs("GET", "/_matrix/client/v3/room_keys/version", r1Token);
      const version = ver.json?.version ?? null;
      if (version) {
        const keys = await cs(
          "GET",
          `/_matrix/client/v3/room_keys/keys/${encodeURIComponent(targetRoomId)}/${encodeURIComponent(sessionId)}?version=${encodeURIComponent(version)}`,
          r1Token,
        );
        if (keys.ok && keys.json?.session_data) return true;
      }
      await sleep(400);
    }
    return false;
  };
  const clearOlmSessions = async (ctx) => {
    const admin = await Page.open("unw-idb-admin", `${homeserver}/sw.js`, 400, 300, "dark", ctx, true);
    try {
      return await admin.eval(`(async () => {
        const openDb = (name) => new Promise((res, rej) => {
          const r = indexedDB.open(name);
          r.onsuccess = () => res(r.result);
          r.onerror = () => rej(r.error);
        });
        const reqP = (r) => new Promise((res, rej) => {
          r.onsuccess = () => res(r.result);
          r.onerror = () => rej(r.error);
        });
        const txDone = (tx) => new Promise((res, rej) => {
          tx.oncomplete = () => res();
          tx.onerror = () => rej(tx.error);
          tx.onabort = () => rej(tx.error || new Error("tx aborted"));
        });
        const dbs = await indexedDB.databases();
        let cryptoDb = null;
        for (const entry of dbs) {
          if (!entry.name) continue;
          const db = await openDb(entry.name);
          if (db.objectStoreNames.contains("session") && db.objectStoreNames.contains("inbound_group_sessions3")) {
            cryptoDb = db;
            break;
          }
          db.close();
        }
        if (!cryptoDb) return { ok: false, before: 0, after: 0 };
        try {
          const tx = cryptoDb.transaction(["session"], "readwrite");
          const os = tx.objectStore("session");
          const before = await reqP(os.count());
          os.clear();
          await txDone(tx);
          const tx2 = cryptoDb.transaction(["session"], "readonly");
          const after = await reqP(tx2.objectStore("session").count());
          return { ok: true, before, after };
        } finally {
          cryptoDb.close();
        }
      })()`);
    } finally {
      await admin.close();
    }
  };

  let sPage = null;
  let r1Page = null;
  let r2Page = null;
  const runTag = `${Date.now().toString(36)}${Math.floor(Math.random() * 1000)}`;
  const sUser = `unw_s_${runTag}`;
  const rUser = `unw_r_${runTag}`;
  const testPass = "unwedgepass123";
  secret(testPass);
  secrets.push(sUser, rUser);

  const R_WARM = "UnwWarm";
  const R_LOST = "UnwLost";
  const R_AWAY = "UnwAway";

  try {
    const regToken = process.env.MATRIX_RAT_TEST_REG_TOKEN || "devtoken";
    const registerAndLogin = async (user, password) => {
      const body = { username: user, password, inhibit_login: true };
      let reg = await cs("POST", "/_matrix/client/v3/register", null, body);
      if (reg.status === 401 && reg.json?.session) {
        body.auth = { type: "m.login.registration_token", token: regToken, session: reg.json.session };
        reg = await cs("POST", "/_matrix/client/v3/register", null, body);
      }
      if (!reg.ok) return null;
      const auth = (await cs("POST", "/_matrix/client/v3/login", null, {
        type: "m.login.password",
        identifier: { type: "m.id.user", user },
        password,
        initial_device_display_name: "smoke olm-unwedge setup",
      })).json;
      if (auth?.access_token) secret(auth.access_token);
      if (auth?.device_id) secrets.push(auth.device_id);
      if (auth?.user_id) secrets.push(auth.user_id);
      return auth;
    };
    const sTmp = await registerAndLogin(sUser, testPass);
    const rTmp = await registerAndLogin(rUser, testPass);
    const makeEncRoom = async (name) => {
      const rid = (await cs("POST", "/_matrix/client/v3/createRoom", sTmp?.access_token, {
        name,
        preset: "private_chat",
        invite: rTmp?.user_id ? [rTmp.user_id] : [],
        initial_state: [{
          type: "m.room.encryption",
          state_key: "",
          content: { algorithm: "m.megolm.v1.aes-sha2" },
        }],
      })).json?.room_id ?? null;
      if (rid) secrets.push(rid);
      const joined = !!rid && (await cs("POST", `/_matrix/client/v3/join/${encodeURIComponent(rid)}`, rTmp?.access_token, {})).ok;
      return joined ? rid : null;
    };
    const warmId = await makeEncRoom(R_WARM);
    const lostId = await makeEncRoom(R_LOST);
    const awayId = (await cs("POST", "/_matrix/client/v3/createRoom", rTmp?.access_token, {
      name: R_AWAY,
      preset: "private_chat",
    })).json?.room_id ?? null;
    if (awayId) secrets.push(awayId);
    if (sTmp?.access_token) await cs("POST", "/_matrix/client/v3/logout", sTmp.access_token, {});
    if (rTmp?.access_token) await cs("POST", "/_matrix/client/v3/logout", rTmp.access_token, {});

    const s = await loginPage("unw-S", sUser, testPass);
    sPage = s.page;
    const sRec = await setUpRecoveryOn(sPage, testPass);
    const r1 = await loginPage("unw-R1", rUser, testPass);
    r1Page = r1.page;
    const r1Rec = await setUpRecoveryOn(r1Page, testPass);
    const r2Init = await loginPage("unw-R2", rUser, testPass);
    r2Page = r2Init.page;
    const r2Ctx = r2Page.context;
    const r2Unlock = await unlockHistoryOn(r2Page, r1Rec.key);

    // 1. Warmup: establish a real Olm session between S and R2 so S uses Existing Olm later.
    await openRoomOn(sPage, R_WARM);
    await openRoomOn(r1Page, R_WARM);
    await openRoomOn(r2Page, R_WARM);
    await sleep(2500);
    await sendMessageOn(sPage, "unw-warm-1");
    await r1Page.waitText("unw-warm-1", 25000);
    await r2Page.waitText("unw-warm-1", 25000);
    await sleep(1200);
    const warmSt = shieldStateFor(await r2Page.text(), "unw-warm-1");
    ok("olm-unwedge setup: S, R1 (backup) and R2 established a working Olm link",
      !!warmId && !!lostId && !!awayId && s.synced && sRec.ok && r1.synced && r1Rec.ok &&
      r2Init.synced && r2Unlock.ok && warmSt.visible && !warmSt.unconfirmed,
      `warmUnconf=${warmSt.unconfirmed}`);

    // 2. Close R2 and clear its IndexedDB `session` store (simulating lost Olm session).
    await openRoomOn(r2Page, R_AWAY);
    await sleep(500);
    await r2Page.close();
    r2Page = null;
    const cleared = await clearOlmSessions(r2Ctx);

    // 3. While R2 is closed, S sends m1 in UnwLost (new Megolm session S1); R1 backs S1 up
    //    and closes so R1 cannot gossip/forward the key.
    await openRoomOn(r1Page, R_LOST);
    await openRoomOn(sPage, R_LOST);
    await sendMessageOn(sPage, "unw-lost-m1");
    await r1Page.waitText("unw-lost-m1", 25000);
    const m1Sid = await waitEncSessionId(s.rec?.tokens?.access, lostId, s.rec?.user);
    const backed = await waitSessionBackedUp(r1.rec?.tokens?.access, lostId, m1Sid);
    await r1Page.close();
    r1Page = null;

    // 4. Reopen R2 (never writes a chat message!). R2 fails Olm decrypt on m1's room key,
    //    decrypts m1 via backup ("sender not confirmed"), and Unwedge sends PreKey m.dummy.
    const beforeReopenUrls = networkUrls.length;
    r2Page = await Page.open("unw-R2-reopen", null, 1280, 800, "dark", r2Ctx, true);
    await r2Page.navigate(sessionUrl);
    await r2Page.waitFor((t) => isSyncedScreen(t), "R2 reopened synced", 60000);
    await openRoomOn(r2Page, R_LOST);
    const sawM1 = await r2Page.waitText("unw-lost-m1", 25000);
    await sleep(2500);
    const m1Initial = shieldStateFor(await r2Page.text(), "unw-lost-m1");

    // 5. Wait for R2's Unwedge PreKey m.dummy (/sendToDevice/m.room.encrypted/) to go out,
    //    give it time to reach S, then S sends m2 in the SAME session.
    let unwedgeSent = false;
    const dummyWaitEnd = Date.now() + 15000;
    while (Date.now() < dummyWaitEnd) {
      if (networkUrls.slice(beforeReopenUrls).some((u) => u.includes("/sendToDevice/m.room.encrypted/"))) {
        unwedgeSent = true;
        break;
      }
      await sleep(200);
    }
    const r2Paths = networkUrls.slice(beforeReopenUrls).map((u) => {
      try { return new URL(u).pathname; } catch { return ""; }
    });
    const unwStats = `sync=${r2Paths.filter((p) => p.includes("/sync")).length}/claim=${r2Paths.filter((p) => p.includes("/keys/claim")).length}/kr=${r2Paths.filter((p) => p.includes("/sendToDevice/m.room_key_request/")).length}`;
    await sleep(3000);
    await sendMessageOn(sPage, "unw-lost-m2");
    const sawM2 = await r2Page.waitText("unw-lost-m2", 25000);

    // Verify S used the exact same Megolm session_id for m1 and m2.
    const encRes = await cs(
      "GET",
      `/_matrix/client/v3/rooms/${encodeURIComponent(lostId)}/messages?dir=b&limit=20`,
      s.rec?.tokens?.access,
    );
    const sSids = (encRes.json?.chunk ?? [])
      .filter((e) => e.type === "m.room.encrypted" && e.sender === s.rec?.user && e.content?.session_id)
      .map((e) => e.content.session_id);
    for (const sid of sSids) secrets.push(sid);
    const sameSession = sSids.length === 2 && sSids[0] === sSids[1];

    // Wait up to 12 s for m1's "sender not confirmed" label to clear live.
    let m1Live = shieldStateFor(await r2Page.text(), "unw-lost-m1");
    const waitEnd = Date.now() + 12000;
    while (m1Live.unconfirmed && Date.now() < waitEnd) {
      await sleep(300);
      m1Live = shieldStateFor(await r2Page.text(), "unw-lost-m1");
    }
    const m1DetailsLive = await detailsUnconfirmedFor(r2Page, "unw-lost-m1");
    const m2DetailsLive = await detailsUnconfirmedFor(r2Page, "unw-lost-m2");

    // 6. Reload R2 (same IndexedDB) and confirm both m1 and m2 stay clean.
    await r2Page.navigate(sessionUrl);
    await r2Page.waitFor((t) => isSyncedScreen(t), "R2 reloaded synced", 60000);
    await openRoomOn(r2Page, R_LOST);
    const sawAfterReload = await r2Page.waitText("unw-lost-m2", 25000);
    await sleep(2500);
    const m1Reload = shieldStateFor(await r2Page.text(), "unw-lost-m1");
    const m2DetailsReload = await detailsUnconfirmedFor(r2Page, "unw-lost-m2");

    ok(
      "olm-unwedge: lost Olm session heals automatically on sender's next message (no receiver reply)",
      cleared.ok && cleared.before > 0 && cleared.after === 0 && backed &&
      sawM1 && m1Initial.unconfirmed && unwedgeSent && sawM2 && sameSession &&
      !m1Live.unconfirmed && m1DetailsLive.opened && !m1DetailsLive.unconfirmed &&
      m2DetailsLive.opened && !m2DetailsLive.unconfirmed &&
      sawAfterReload && !m1Reload.unconfirmed && m2DetailsReload.opened && !m2DetailsReload.unconfirmed,
      `cleared=${cleared.before}->${cleared.after}, backed=${backed}, unwSent=${unwedgeSent} (${unwStats}), sameSess=${sameSession}, ` +
      `m1InitUnconf=${m1Initial.unconfirmed}, m1LiveUnconf=${m1Live.unconfirmed}, ` +
      `m1Det=${m1DetailsLive.opened}/${m1DetailsLive.unconfirmed}, m2Det=${m2DetailsLive.opened}/${m2DetailsLive.unconfirmed}, ` +
      `relUnconf=${m1Reload.unconfirmed}, relM2Det=${m2DetailsReload.opened}/${m2DetailsReload.unconfirmed}`,
    );
  } finally {
    if (r2Page) await r2Page.close().catch(() => {});
    if (r1Page) await r1Page.close().catch(() => {});
    if (sPage) await sPage.close().catch(() => {});
  }
}

// --- H10: Local crash note (#overlay pure-JS scaffold + next-start surfacing + Doctor) ---

if (part("crash-note")) {
  const sampleNote = [
    "matrix-rat crash note",
    "version: 1.7.0",
    "build: 1.7.0+deadbee",
    "target: wasm32-unknown-unknown",
    "platform: browser",
    "part: web-shell",
    "where: web/src/shell.rs:123",
    "when: 2026-12-16T15:00:00Z",
  ].join("\n") + "\n";

  const page = await Page.open("crash-note-overlay", pageUrl, 1280, 800);
  try {
    await page.waitText("Log in to Matrix", 30000);
    await send("Browser.grantPermissions", {
      permissions: ["clipboardReadWrite", "clipboardSanitizedWrite"],
      origin: new URL(pageUrl).origin,
      browserContextId: page.browserContextId,
    });

    // 1. Static hidden #overlay crash-note elements, role="alert", & frozen pure-JS scaffold.
    const initial = await page.eval(`(() => {
      const o = document.getElementById('overlay');
      const note = document.getElementById('overlay-note');
      const hint = document.getElementById('overlay-hint');
      const actions = document.getElementById('overlay-actions');
      const copyBtn = document.getElementById('overlay-copy');
      const clearBtn = document.getElementById('overlay-clear');
      const resetBtn = document.getElementById('overlay-reset-cache');
      const api = window.__mrCrashOverlay;
      return {
        overlayHidden: !!o && o.hidden,
        overlayRole: o?.getAttribute('role') ?? '',
        hasAll: !!(note && hint && actions && copyBtn && clearBtn && resetBtn),
        allHidden: !!(note?.hidden && hint?.hidden && actions?.hidden && resetBtn?.hidden),
        hintText: hint?.textContent ?? '',
        apiFrozen: !!api && Object.isFrozen(api) &&
          api.recordCrash === undefined &&
          api.showNote === undefined &&
          api.saveNote === undefined &&
          api.showStopped === undefined &&
          typeof api.isValidNote === 'function' &&
          typeof api.trapNote === 'function' &&
          typeof api.recordTrap === 'function' &&
          typeof api.teardown === 'function' &&
          typeof api.registerStop === 'function' &&
          typeof api.hideNote === 'function' &&
          typeof api.clearNote === 'function',
      };
    })()`);
    ok("crash-note: #overlay has role='alert', scaffold elements hidden by default, and window.__mrCrashOverlay is frozen",
      initial.overlayHidden && initial.overlayRole === "alert" && initial.hasAll &&
      initial.allHidden && initial.apiFrozen &&
      initial.hintText.includes("nothing is sent automatically") &&
      initial.hintText.includes("closes the tab for memory"),
      JSON.stringify(initial));

    // 2. Pure-JS allowlist, closed recordTrap (N3 / Nit 1), first-note-wins, Copy & Clear,
    //    L5 (#overlay-reset-cache shown for session crashes and kept after Clear), and focus (#4, #21).
    const shown = await page.eval(`(() => {
      const api = window.__mrCrashOverlay;
      // Simulate a saved session so L5 session-crash reset button is offered and kept after Clear.
      localStorage.setItem('mr.session', '{"version":1}');
      const hostileRejected =
        !api.isValidNote("draft: secret") &&
        !api.isValidNote("https://evil.invalid/a") &&
        api.trapNote("cdn.example.org/app/loader-ab12.js:12").includes("where: unknown\\n");
      const recorded = api.recordTrap("wasm-oom-or-trap");
      const secondBlocked = !api.recordTrap("js-error");
      const stored = localStorage.getItem('mr.crash_note') || '';
      const rectOf = (id) => {
        const r = document.getElementById(id).getBoundingClientRect();
        return [r.left + r.width / 2, r.top + r.height / 2];
      };
      return {
        hostileRejected,
        recorded,
        secondBlocked,
        stored,
        overlayShown: !document.getElementById('overlay').hidden,
        overlayText: document.getElementById('overlay-text').textContent || '',
        noteShown: !document.getElementById('overlay-note').hidden,
        hintShown: !document.getElementById('overlay-hint').hidden,
        actionsShown: !document.getElementById('overlay-actions').hidden,
        resetShown: !document.getElementById('overlay-reset-cache').hidden,
        noteText: document.getElementById('overlay-note').textContent,
        activeAfterShow: document.activeElement?.id ?? '',
        copyPos: rectOf('overlay-copy'),
        clearPos: rectOf('overlay-clear'),
      };
    })()`);
    await page.click(shown.copyPos[0], shown.copyPos[1]);
    await sleep(150);
    const afterCopy = await page.eval(`(async () => ({
      btnText: document.getElementById('overlay-copy')?.textContent ?? '',
      clip: await navigator.clipboard.readText(),
    }))()`);
    await page.click(shown.clearPos[0], shown.clearPos[1]);
    await sleep(100);
    const afterClear = await page.eval(`(() => {
      const out = {
        stored: localStorage.getItem('mr.crash_note'),
        noteHidden: !!document.getElementById('overlay-note')?.hidden,
        hintHidden: !!document.getElementById('overlay-hint')?.hidden,
        actionsHidden: !!document.getElementById('overlay-actions')?.hidden,
        resetHidden: !!document.getElementById('overlay-reset-cache')?.hidden,
        noteText: document.getElementById('overlay-note')?.textContent ?? 'x',
        activeAfterClear: document.activeElement?.id ?? '',
      };
      localStorage.removeItem('mr.session');
      return out;
    })()`);
    ok("crash-note: pure-JS #overlay validates allowlist, locks first note via closed recordTrap, copies, clears, keeps reset button, and moves focus Copy -> Reload",
      shown.hostileRejected && shown.recorded && shown.secondBlocked &&
      shown.stored.includes("part: js-trap\n") && shown.stored.includes("where: wasm-oom-or-trap\n") &&
      shown.overlayShown && shown.overlayText === "matrix-rat stopped." && shown.noteShown &&
      shown.hintShown && shown.actionsShown && shown.resetShown && shown.noteText === shown.stored &&
      shown.activeAfterShow === "overlay-copy" &&
      afterCopy.btnText === "Copied" && afterCopy.clip === shown.stored &&
      afterClear.stored === null && afterClear.noteHidden && afterClear.hintHidden &&
      afterClear.actionsHidden && !afterClear.resetHidden && afterClear.noteText === "" &&
      afterClear.activeAfterClear === "overlay-link",
      `hostile=${shown.hostileRejected}, lock=${shown.secondBlocked}, resetKept=${!afterClear.resetHidden}, focus=${shown.activeAfterShow}->${afterClear.activeAfterClear}, copy=${afterCopy.btnText}/${afterCopy.clip === shown.stored}`);

    // 3. Finding #19: corrupt/unparseable mr.crash_note is purged on non-demo startup.
    await page.eval(`localStorage.setItem('mr.crash_note', 'corrupt @alice:secret.org')`);
    await page.navigate(pageUrl);
    await page.waitText("Log in to Matrix", 30000);
    const corruptPurged = await page.eval("localStorage.getItem('mr.crash_note')");
    const corruptScreen = await page.text();
    ok("crash-note: corrupt mr.crash_note is removed on startup without showing a pill",
      corruptPurged === null && !corruptScreen.includes("Last run crashed"),
      `stored=${corruptPurged}`);

    // 4. ?demo skips loading mr.crash_note without deleting it; non-demo login shows the pill without hijacking Login.
    await page.eval(`localStorage.setItem('mr.crash_note', ${JSON.stringify(sampleNote)})`);
    await page.navigate(demoUrl);
    await page.waitText("Rooms", 30000);
    const demoText = await page.text();
    const demoKept = await page.eval("localStorage.getItem('mr.crash_note')");
    ok("crash-note: ?demo skips showing the crash note without deleting mr.crash_note",
      !demoText.includes("Last run crashed") && demoKept === sampleNote,
      `shown=${demoText.includes("Last run crashed")}, kept=${demoKept === sampleNote}`);

    await page.navigate(pageUrl);
    const loginShown = await page.waitText("Log in to Matrix", 30000);
    const pillOnLogin = await page.waitFor((t) => t.includes("Last run crashed") && t.includes("View"),
      "non-blocking crash pill on login screen", 10000);
    ok("crash-note: non-demo startup surfaces status pill without hijacking the Login modal",
      loginShown && pillOnLogin);
  } finally {
    await page.close().catch(() => {});
  }

  // 5. Logged-in session: click View pill -> Modal::CrashNote (Copy + Esc) -> Doctor read-only ->
  //    Palette -> Clear -> non-crash show_overlay hiding a stale crash note (#5).
  if (!sessionUrl) {
    info("crash-note live session check needs a session page URL: skipped");
  } else {
    const homeserver = new URL(sessionUrl).origin;
    const live = await Page.open("crash-note-session", sessionUrl, 1280, 800);
    let secondTab = null;
    let sessionToken = "";
    try {
      await send("Browser.grantPermissions", {
        permissions: ["clipboardReadWrite", "clipboardSanitizedWrite"],
        origin: homeserver,
        browserContextId: live.browserContextId,
      });
      await live.waitText("Log in to Matrix", 60000);
      secret("bobpass");
      await live.clearField();
      await live.type(homeserver);
      await live.key("Tab", "Tab", 9);
      await live.type("bob");
      await live.key("Tab", "Tab", 9);
      await live.type("bobpass");
      await live.key("Enter", "Enter", 13);
      const syncedFirst = await live.waitFor((t) => isSyncedScreen(t), "crash-note session login", 60000) &&
        (await afterLogin(live, "bob"));
      const rec = await live.eval(`(() => { try { return JSON.parse(localStorage.getItem('mr.session')); } catch (e) { return null; } })()`);
      if (rec) {
        secret(rec.store, rec.tokens?.access, rec.tokens?.refresh);
        secrets.push(rec.user, rec.device);
        sessionToken = rec.tokens?.access ?? "";
      }

      // Seed mr.crash_note and reload the logged-in session to simulate next start after a crash.
      await live.eval(`localStorage.setItem('mr.crash_note', ${JSON.stringify(sampleNote)})`);
      await live.navigate(sessionUrl);
      const syncedAfter = await live.waitFor((t) => isSyncedScreen(t), "crash-note session reload", 60000) &&
        (await afterLogin(live, "bob"));
      const pillShown = await live.waitFor((t) => t.includes("Last run crashed") && t.includes("View"),
        "crash pill after reload", 10000);

      // Click the View pill on the bottom status row. The notice that this device is not
      // verified can come in after the sync and goes before the pill, which it moves: a
      // click aimed just before then landed on the notice (`pressInRowSteady`).
      const viewPress = await live.pressInRowSteady("View", -1);
      const viewPt = viewPress.pt;
      const modalOpened = await live.waitText("Last crash note", 5000);
      const modalText = await live.text();
      // Copy via 'c' key into the real clipboard.
      await live.eval("navigator.clipboard.writeText('')");
      await live.key("c", "KeyC", 67, 0, "c");
      await sleep(150);
      const modalClip = await live.eval("navigator.clipboard.readText()");
      // Also click the modal's `[ Copy ]` button directly via pointer click (Browser #23).
      await live.eval("navigator.clipboard.writeText('')");
      const copyBtnPt = await live.find(" Copy ");
      if (copyBtnPt) await live.click(copyBtnPt[0], copyBtnPt[1]);
      await sleep(150);
      const modalClickClip = await live.eval("navigator.clipboard.readText()");
      const copiedToast = await live.waitText("Copied the crash note", 3000);
      await live.key("Escape", "Escape", 27);
      const modalClosed = await live.waitGone("Last crash note", 5000);
      ok("crash-note: clicking View opens Modal::CrashNote with honest hint, 'c' and clicking Copy both copy exact note",
        syncedFirst && syncedAfter && pillShown && !!viewPt && viewPress.landed && modalOpened &&
        modalText.includes("web/src/shell.rs:123") &&
        modalText.includes("nothing is sent") &&
        modalText.includes("automatically.") &&
        modalText.includes("no note can be saved.") &&
        modalClip === sampleNote && !!copyBtnPt && modalClickClip === sampleNote &&
        copiedToast && modalClosed,
        `viewPt=${!!viewPt}, landed=${viewPress.landed}, open=${modalOpened}${modalOpened ? "" : `, bot=${JSON.stringify(modalText.split("\n").at(-1)?.trim())}`}, keyClip=${modalClip === sampleNote}, clickPt=${!!copyBtnPt}, clickClip=${modalClickClip === sampleNote}, toast=${copiedToast}, closed=${modalClosed}`);

      // Doctor shows Last crash section and stays strictly read-only.
      await live.key("p", "KeyP", 80, 2);
      await live.waitText("Command palette", 5000);
      await live.type("what the app found");
      await live.waitText("What the app found here", 5000);
      await live.key("Enter", "Enter", 13);
      await live.waitText("What the app found", 5000);
      let doctorSawCrash = false;
      for (let i = 0; i < 12; i++) {
        const dt = await live.text();
        if (dt.includes("Last crash") && dt.includes("web/src/shell.rs:123")) {
          doctorSawCrash = true;
          break;
        }
        for (let k = 0; k < 4; k++) await live.key("ArrowDown", "ArrowDown", 40);
        await sleep(100);
      }
      const stillStoredAfterDoctor = await live.eval("localStorage.getItem('mr.crash_note')");
      await live.key("Escape", "Escape", 27);
      await live.waitGone("What the app found", 5000);
      ok("crash-note: in-app Doctor shows Last crash section without clearing mr.crash_note",
        doctorSawCrash && stillStoredAfterDoctor === sampleNote,
        `saw=${doctorSawCrash}, kept=${stillStoredAfterDoctor === sampleNote}`);

      // Re-open via palette "View last crash note" and press 'd' to Clear.
      await live.key("p", "KeyP", 80, 2);
      await live.waitText("Command palette", 5000);
      await live.type("view last crash note");
      const palHasEntry = await live.waitText("View last crash note", 5000);
      await live.key("Enter", "Enter", 13);
      const reopened = await live.waitText("Last crash note", 5000);
      await live.key("d", "KeyD", 68, 0, "d");
      const clearedClosed = await live.waitGone("Last crash note", 5000);
      const pillGone = await live.waitGone("Last run crashed", 5000);
      const clearedStorage = await live.eval("localStorage.getItem('mr.crash_note')");
      ok("crash-note: palette opens View last crash note and Clear ('d') removes pill and mr.crash_note",
        palHasEntry && reopened && clearedClosed && pillGone && clearedStorage === null,
        `pal=${palHasEntry}, reopen=${reopened}, closed=${clearedClosed}, pillGone=${pillGone}, stored=${clearedStorage}`);

      // Finding #5: non-crash `dom::show_overlay` (session takeover by a second tab) hides
      // any stale crash note on `#overlay`.
      await live.eval(`(() => {
        const note = document.getElementById('overlay-note');
        const hint = document.getElementById('overlay-hint');
        const actions = document.getElementById('overlay-actions');
        const overlay = document.getElementById('overlay');
        note.textContent = ${JSON.stringify(sampleNote)};
        note.hidden = false;
        hint.hidden = false;
        actions.hidden = false;
        document.getElementById('overlay-reset-cache').hidden = false;
        overlay.setAttribute('data-crash-recorded', '1');
      })()`);
      secondTab = await Page.open("crash-note-takeover", sessionUrl, 1280, 800, "dark", live.browserContextId);
      const choice = await secondTab.waitOverlay((o) => o.shown && o.button === "Use here", "Use here prompt", 20000);
      if (choice?.button === "Use here") {
        await secondTab.clickOverlayButton();
      }
      const tookOver = await live.waitOverlay((o) => o.shown && o.text.includes("this page stopped"),
        "non-crash stopped overlay on first tab", 20000);
      const staleHidden = await live.eval(`(() => ({
        noteHidden: !!document.getElementById('overlay-note')?.hidden,
        hintHidden: !!document.getElementById('overlay-hint')?.hidden,
        actionsHidden: !!document.getElementById('overlay-actions')?.hidden,
        resetHidden: !!document.getElementById('overlay-reset-cache')?.hidden,
        noteText: document.getElementById('overlay-note')?.textContent ?? 'x',
        recordedAttr: document.getElementById('overlay')?.getAttribute('data-crash-recorded'),
      }))()`);
      ok("crash-note: non-crash dom::show_overlay hides and clears any stale #overlay-note and #overlay-reset-cache",
        !!tookOver?.shown && staleHidden.noteHidden && staleHidden.hintHidden &&
        staleHidden.actionsHidden && staleHidden.resetHidden && staleHidden.noteText === "" &&
        staleHidden.recordedAttr === null,
        JSON.stringify(staleHidden));

      // Opaque #overlay backdrop prevents frozen #term text from bleeding through, and any
      // late window error/rejection after clean takeover never flips the screen into a crash note.
      const overlayBg = await live.eval("getComputedStyle(document.getElementById('overlay')).backgroundColor");
      const loopBeforeErr = await live.eval("sessionStorage.getItem('mr.crash_loop')");
      await live.eval(`(() => {
        window.dispatchEvent(new ErrorEvent("error", {
          message: "ResizeObserver loop completed with undelivered notifications.",
          error: null,
        }));
        window.dispatchEvent(new ErrorEvent("error", {
          message: "late error after takeover",
          error: new Error("late error after takeover"),
        }));
        const rej = new Event("unhandledrejection");
        rej.reason = new RangeError("late rejection after takeover");
        window.dispatchEvent(rej);
      })()`);
      await sleep(100);
      const afterTakeoverErr = await live.eval(`(() => ({
        text: document.getElementById('overlay-text')?.textContent ?? '',
        noteHidden: !!document.getElementById('overlay-note')?.hidden,
        recordedAttr: document.getElementById('overlay')?.getAttribute('data-crash-recorded'),
        storedNote: localStorage.getItem('mr.crash_note'),
        storedLoop: sessionStorage.getItem('mr.crash_loop'),
      }))()`);
      ok("takeover: #overlay is opaque and late window errors/rejections never overwrite the takeover notice or record a crash note",
        /^rgb\(\s*\d+,\s*\d+,\s*\d+\s*\)$/.test(overlayBg) &&
        afterTakeoverErr.text === tookOver.text &&
        afterTakeoverErr.noteHidden &&
        afterTakeoverErr.recordedAttr === null &&
        afterTakeoverErr.storedNote === null &&
        afterTakeoverErr.storedLoop === loopBeforeErr,
        `bg=${overlayBg} ${JSON.stringify(afterTakeoverErr)}`);
    } finally {
      if (secondTab) await secondTab.close().catch(() => {});
      if (sessionToken) {
        await fetch(`${homeserver}/_matrix/client/v3/logout`, {
          method: "POST",
          headers: { Authorization: `Bearer ${sessionToken}`, "Content-Type": "application/json" },
          body: "{}",
          signal: AbortSignal.timeout(10000),
        }).catch(() => {});
      }
      await live.close().catch(() => {});
    }
  }
}

// --- H10 opt-in: REAL Rust panic inside Wasm (--features test-crash-hook, SMOKE_ONLY=crash-note-panic) ---

if (only === "crash-note-panic") {
  watch('the part "crash-note-panic"');
  secret("CANARY_WASM_PANIC_SECRET", "@alice:secret.org", "/home/alice/private.key");

  // 1. Real Wasm panic with working localStorage: overlay note === mr.crash_note,
  //    Copy and Clear work after the Wasm trap, focus moves Copy -> Reload, and console
  //    shows ONLY the sanitized location line.
  const page = await Page.open("crash-note-panic", null, 1280, 800);
  try {
    await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
      source: "try { localStorage.setItem('mr.text_field', 'always'); } catch (_) {}",
    });
    await page.navigate(pageUrl);
    await page.waitText("Log in to Matrix", 30000);
    await page.key("Tab", "Tab", 9);
    await page.key("Tab", "Tab", 9);
    await sleep(100);
    await send("Browser.grantPermissions", {
      permissions: ["clipboardReadWrite", "clipboardSanitizedWrite"],
      origin: new URL(pageUrl).origin,
      browserContextId: page.browserContextId,
    });
    const hasHook = await page.eval("typeof window.wasmBindings?.test_crash_hook_panic === 'function'");
    ok("crash-note-panic: build exposes opt-in test_crash_hook_panic()", hasHook);
    if (hasHook) {
      await page.eval(`(() => {
        const fld = document.getElementById('field');
        const sec = document.getElementById('field-secret');
        if (fld) fld.hidden = false;
        if (sec) { sec.hidden = false; sec.value = 'CANARY_FIELD_SECRET_PANIC'; sec.focus(); }
      })()`);
      const trapped = await page.eval(`(() => {
        try {
          window.wasmBindings.test_crash_hook_panic();
          return { trapped: false, name: '' };
        } catch (err) {
          return { trapped: true, name: String(err?.name || 'Error') };
        }
      })()`);
      await sleep(150);
      const firstStored = await page.eval("localStorage.getItem('mr.crash_note')");
      // Finding #3 (browser): wait >1s so `when:` would advance, then trigger a SECOND
      // Rust panic in the same tab. `PANICKED` latch must keep the first note byte-for-byte
      // unchanged and emit zero extra panic console lines.
      await sleep(1100);
      const trapped2 = await page.eval(`(() => {
        try {
          window.wasmBindings.test_crash_hook_panic();
          return { trapped: false, name: '' };
        } catch (err) {
          return { trapped: true, name: String(err?.name || 'Error') };
        }
      })()`);
      await sleep(150);
      const afterPanic = await page.eval(`(() => {
        const rectOf = (id) => {
          const r = document.getElementById(id).getBoundingClientRect();
          return [r.left + r.width / 2, r.top + r.height / 2];
        };
        const api = window.__mrCrashOverlay;
        const overwriteBlocked = !api.recordTrap("wasm-oom-or-trap");
        return {
          overlayShown: !document.getElementById('overlay').hidden,
          overlayRole: document.getElementById('overlay').getAttribute('role') || '',
          recordedAttr: document.getElementById('overlay').getAttribute('data-crash-recorded'),
          noteShown: !document.getElementById('overlay-note').hidden,
          hintShown: !document.getElementById('overlay-hint').hidden,
          actionsShown: !document.getElementById('overlay-actions').hidden,
          resetShown: !document.getElementById('overlay-reset-cache').hidden,
          fieldHidden: !!document.getElementById('field')?.hidden,
          secretVal: document.getElementById('field-secret')?.value ?? 'x',
          noteText: document.getElementById('overlay-note').textContent || '',
          hintText: document.getElementById('overlay-hint').textContent || '',
          stored: localStorage.getItem('mr.crash_note'),
          crashLoop: sessionStorage.getItem('mr.crash_loop') || '',
          activeId: document.activeElement?.id || '',
          overwriteBlocked,
          copyPos: rectOf('overlay-copy'),
          clearPos: rectOf('overlay-clear'),
        };
      })()`);

      await page.eval("navigator.clipboard.writeText('')");
      await page.click(afterPanic.copyPos[0], afterPanic.copyPos[1]);
      await sleep(150);
      const afterCopy = await page.eval(`(async () => ({
        btnText: document.getElementById('overlay-copy')?.textContent ?? '',
        clip: await navigator.clipboard.readText(),
      }))()`);

      await page.click(afterPanic.clearPos[0], afterPanic.clearPos[1]);
      await sleep(100);
      const afterClear = await page.eval(`(() => ({
        stored: localStorage.getItem('mr.crash_note'),
        noteHidden: !!document.getElementById('overlay-note')?.hidden,
        hintHidden: !!document.getElementById('overlay-hint')?.hidden,
        actionsHidden: !!document.getElementById('overlay-actions')?.hidden,
        resetHidden: !!document.getElementById('overlay-reset-cache')?.hidden,
        activeId: document.activeElement?.id || '',
      }))()`);

      const sanitizedLogs = consoleLines.filter((l) =>
        /^\[log\] matrix-rat: stopped by a panic at web\/src\/start\.rs:\d+$/.test(l));
      const noCanary = !afterPanic.noteText.includes("CANARY_WASM_PANIC_SECRET") &&
        !afterPanic.noteText.includes("@alice") &&
        !afterPanic.noteText.includes("/home/alice") &&
        !afterPanic.noteText.includes("CANARY_FIELD_SECRET_PANIC");

      ok("crash-note-panic: real Rust panic saves note, wipes #field-secret, hides #field, keeps first note byte-for-byte & 1 log line, Copy/Clear work with dead Wasm",
        trapped.trapped && trapped.name === "RuntimeError" &&
        trapped2.trapped && trapped2.name === "RuntimeError" &&
        firstStored === afterPanic.stored && firstStored === afterPanic.noteText &&
        afterPanic.overlayShown && afterPanic.overlayRole === "alert" &&
        afterPanic.recordedAttr === "1" && afterPanic.noteShown && afterPanic.hintShown &&
        afterPanic.actionsShown && !afterPanic.resetShown &&
        afterPanic.fieldHidden && afterPanic.secretVal === "" &&
        /^[0-9]+$/.test(afterPanic.crashLoop) &&
        afterPanic.noteText.startsWith("matrix-rat crash note\n") &&
        afterPanic.noteText.includes("part: web-shell\n") &&
        afterPanic.noteText.includes("where: web/src/start.rs:") &&
        afterPanic.hintText.includes("Saved locally in this browser only") &&
        afterPanic.activeId === "overlay-copy" && afterPanic.overwriteBlocked &&
        noCanary &&
        afterCopy.btnText === "Copied" && afterCopy.clip === afterPanic.stored &&
        afterClear.stored === null && afterClear.noteHidden && afterClear.hintHidden &&
        afterClear.actionsHidden && afterClear.resetHidden && afterClear.activeId === "overlay-link" &&
        sanitizedLogs.length === 1,
        `trapped=${trapped.name}/${trapped2.name}, sameNote=${firstStored === afterPanic.stored}, resetShown=${afterPanic.resetShown}, fieldHidden=${afterPanic.fieldHidden}, secretEmpty=${afterPanic.secretVal === ""}, loop=${afterPanic.crashLoop}, logs=${sanitizedLogs.length}`);
    }
  } finally {
    await page.close().catch(() => {});
  }

  // 2. Browser N4 symmetric first-note-wins (JS -> Rust): a JS trap recorded FIRST is
  //    preserved byte-for-byte when a subsequent Rust panic runs, while Rust STILL wipes #field-secret.
  const jsFirstPage = await Page.open("crash-note-js-then-rust", null, 1280, 800);
  try {
    await jsFirstPage.cmd("Page.addScriptToEvaluateOnNewDocument", {
      source: "try { localStorage.setItem('mr.text_field', 'always'); } catch (_) {}",
    });
    await jsFirstPage.navigate(pageUrl);
    await jsFirstPage.waitText("Log in to Matrix", 30000);
    await jsFirstPage.key("Tab", "Tab", 9);
    await jsFirstPage.key("Tab", "Tab", 9);
    await sleep(100);
    const logsBefore = consoleLines.filter((l) => /stopped by a panic/.test(l)).length;
    const jsNote = await jsFirstPage.eval(`(() => {
      window.__mrCrashOverlay.recordTrap("js-error");
      return localStorage.getItem('mr.crash_note') || '';
    })()`);
    await sleep(1100);
    const afterRust = await jsFirstPage.eval(`(() => {
      const fld = document.getElementById('field');
      let sec = document.getElementById('field-secret');
      if (fld) fld.hidden = false;
      // Normal stop inside recordTrap detaches #field-secret; mount one solely to exercise
      // the Rust panic hook's own wipe path on a still-mounted secret input.
      if (!sec && fld) {
        sec = document.createElement('input');
        sec.id = 'field-secret';
        sec.type = 'password';
        fld.appendChild(sec);
      }
      if (sec) { sec.hidden = false; sec.value = 'CANARY_JS_THEN_RUST_SECRET'; }
      let trapped = false;
      try {
        window.wasmBindings.test_crash_hook_panic();
      } catch (_) {
        trapped = true;
      }
      return {
        trapped,
        stored: localStorage.getItem('mr.crash_note') || '',
        noteText: document.getElementById('overlay-note')?.textContent || '',
        fieldHidden: !!document.getElementById('field')?.hidden,
        secretVal: document.getElementById('field-secret')?.value ?? 'x',
      };
    })()`);
    const logsAfter = consoleLines.filter((l) => /stopped by a panic/.test(l)).length;
    ok("crash-note-panic: Browser N4 JS-then-Rust preserves first JS-trap note byte-for-byte while still wiping #field-secret",
      afterRust.trapped && jsNote.includes("where: js-error\n") &&
      afterRust.stored === jsNote && afterRust.noteText === jsNote &&
      afterRust.fieldHidden && afterRust.secretVal === "" &&
      logsAfter === logsBefore,
      `trapped=${afterRust.trapped}, preserved=${afterRust.stored === jsNote}, wiped=${afterRust.secretVal === ""}, panicLogsDelta=${logsAfter - logsBefore}`);
  } finally {
    await jsFirstPage.close().catch(() => {});
  }

  // 3. Real Wasm panic when localStorage.setItem throws (quota / private mode, Finding #18):
  //    overlay still displays the sanitized note with honest "Not saved locally ... copy it now" hint.
  const quotaPage = await Page.open("crash-note-panic-quota", pageUrl, 1280, 800);
  try {
    await quotaPage.waitText("Log in to Matrix", 30000);
    await send("Browser.grantPermissions", {
      permissions: ["clipboardReadWrite", "clipboardSanitizedWrite"],
      origin: new URL(pageUrl).origin,
      browserContextId: quotaPage.browserContextId,
    });
    const res = await quotaPage.eval(`(() => {
      const orig = Storage.prototype.setItem;
      Storage.prototype.setItem = () => { throw new DOMException("QuotaExceededError", "QuotaExceededError"); };
      let trapped = false;
      try {
        window.wasmBindings.test_crash_hook_panic();
      } catch (_) {
        trapped = true;
      } finally {
        Storage.prototype.setItem = orig;
      }
      return {
        trapped,
        overlayShown: !document.getElementById('overlay').hidden,
        noteText: document.getElementById('overlay-note').textContent || '',
        hintText: document.getElementById('overlay-hint').textContent || '',
        stored: localStorage.getItem('mr.crash_note'),
      };
    })()`);
    ok("crash-note-panic: real Rust panic under failing localStorage shows honest unsaved hint ('copy it now')",
      res.trapped && res.overlayShown && res.stored === null &&
      res.noteText.includes("where: web/src/start.rs:") &&
      res.hintText.includes("Not saved locally") && res.hintText.includes("copy it now"),
      JSON.stringify({ trapped: res.trapped, stored: res.stored, hint: res.hintText }));
  } finally {
    await quotaPage.close().catch(() => {});
  }

  // 4. Browser N1 / L2: a panic occurring AFTER `STOPPED` was already set (e.g. during
  //    worker shutdown after a failed startup) must STILL record `mr.crash_note` and
  //    release all Web Locks (`lock::let_go_of_all()`) so a second tab can take over
  //    without hanging on unreleased `mr.page`/`mr.worker` locks.
  const stoppedPage = await Page.open("crash-note-panic-stopped", pageUrl, 1280, 800);
  let secondTab = null;
  try {
    await stoppedPage.waitText("Log in to Matrix", 30000);
    await stoppedPage.eval("localStorage.removeItem('mr.crash_note')");
    const hasMarkStopped = await stoppedPage.eval(
      "typeof window.wasmBindings?.test_crash_hook_mark_stopped === 'function'"
    );
    const logsBefore = consoleLines.length;
    let res = { trapped: false, name: "", overlayShown: false, noteText: "", stored: null };
    if (hasMarkStopped) {
      res = await stoppedPage.eval(`(() => {
        window.wasmBindings.test_crash_hook_mark_stopped();
        let trapped = false;
        let name = '';
        try {
          window.wasmBindings.test_crash_hook_panic();
        } catch (err) {
          trapped = true;
          name = String(err?.name || 'Error');
        }
        return {
          trapped,
          name,
          overlayShown: !document.getElementById('overlay').hidden,
          noteShown: !document.getElementById('overlay-note').hidden,
          noteText: document.getElementById('overlay-note').textContent || '',
          stored: localStorage.getItem('mr.crash_note'),
        };
      })()`);
    }
    await sleep(150);
    // Keep `stoppedPage` open so unreleased locks would remain held; open a second tab
    // in the same browser context (same origin & Web Lock manager) and assert it starts
    // straight into the app (or takes over cleanly) without hanging on `mr.worker`.
    secondTab = await Page.open(
      "crash-note-panic-stopped-tab2",
      pageUrl,
      1280,
      800,
      "dark",
      stoppedPage.browserContextId,
    );
    const tab2Started = await secondTab.waitText("Log in to Matrix", 15000).then(() => true, () => false);
    const tab2Overlay = await secondTab.eval(`(() => ({
      hidden: !!document.getElementById('overlay')?.hidden,
      text: document.getElementById('overlay-text')?.textContent ?? '',
    }))()`);
    const newPanicLogs = consoleLines
      .slice(logsBefore)
      .filter((l) => /^\[log\] matrix-rat: stopped by a panic at web\/src\/start\.rs:\d+$/.test(l));
    ok("crash-note-panic: panic after STOPPED=true still saves mr.crash_note and releases Web Locks for a second tab",
      hasMarkStopped && res.trapped && res.name === "RuntimeError" &&
      res.overlayShown && res.noteShown &&
      typeof res.stored === "string" && res.stored === res.noteText &&
      res.stored.includes("where: web/src/start.rs:") &&
      newPanicLogs.length === 1 &&
      tab2Started && tab2Overlay.hidden,
      JSON.stringify({
        hasMarkStopped,
        trapped: res.name,
        stored: !!res.stored,
        newPanicLogs: newPanicLogs.length,
        tab2Started,
        tab2Overlay,
      }));
  } finally {
    if (secondTab) await secondTab.close().catch(() => {});
    await stoppedPage.close().catch(() => {});
  }

  // 5. L4: Real non-panic Wasm `unreachable` trap from a requestAnimationFrame callback
  //    (bypasses Rust's panic hook completely): pure-JS window "error" guard must catch it,
  //    write `where: wasm-oom-or-trap`, and release Web Locks so a second tab starts cleanly!
  const trapPage = await Page.open("crash-note-panic-unreachable", pageUrl, 1280, 800);
  let trapTab2 = null;
  try {
    await trapPage.waitText("Log in to Matrix", 30000);
    await trapPage.eval("localStorage.removeItem('mr.crash_note')");
    const hasUnreachableHook = await trapPage.eval(
      "typeof window.wasmBindings?.test_crash_hook_unreachable_async === 'function'"
    );
    const logsBefore = consoleLines.length;
    if (hasUnreachableHook) {
      await trapPage.eval("window.wasmBindings.test_crash_hook_unreachable_async()");
    }
    const overlayShown = await trapPage.waitOverlay(
      (o) => o.shown && o.text.includes("matrix-rat stopped"),
      "real Wasm unreachable overlay",
      10000,
    );
    await sleep(300);
    const trapState = await trapPage.eval(`(async () => ({
      noteText: document.getElementById('overlay-note')?.textContent || '',
      stored: localStorage.getItem('mr.crash_note') || '',
      locks: (await navigator.locks.query()).held.map((l) => l.name),
    }))()`);
    const slice = consoleLines.slice(logsBefore);
    const rustPanicLogs = slice.filter((l) => l.includes("stopped by a panic"));
    const jsTrapLogs = slice.filter((l) => l.includes("stopped by a trap (wasm-oom-or-trap)"));
    trapTab2 = await Page.open(
      "crash-note-panic-unreachable-tab2",
      pageUrl,
      1280,
      800,
      "dark",
      trapPage.browserContextId,
    );
    const tab2Started = await trapTab2.waitText("Log in to Matrix", 15000).then(() => true, () => false);
    ok("crash-note-panic: real non-panic Wasm unreachable() bypasses Rust hook, JS guard saves wasm-oom-or-trap and releases Web Locks",
      hasUnreachableHook && !!overlayShown?.shown &&
      rustPanicLogs.length === 0 && jsTrapLogs.length === 1 &&
      trapState.stored === trapState.noteText &&
      trapState.stored.includes("part: js-trap\n") &&
      trapState.stored.includes("where: wasm-oom-or-trap\n") &&
      !trapState.locks.includes("mr.page") && !trapState.locks.includes("mr.worker") &&
      tab2Started,
      JSON.stringify({
        hasUnreachableHook,
        rustPanicLogs: rustPanicLogs.length,
        jsTrapLogs: jsTrapLogs.length,
        locks: trapState.locks,
        tab2Started,
      }));
  } finally {
    if (trapTab2) await trapTab2.close().catch(() => {});
    await trapPage.close().catch(() => {});
  }

  // 6. Real Rust panic in a UI handler of a logged-in tab: the worker must obey the
  //    process-wide panic fence, abort its active `/sync` fetch, and stop BEFORE
  //    `mr.page`/`mr.worker` Web Locks are released for another tab.
  //    Uses `pageUrl` (the `--features test-crash-hook` `dist-crash/` build served by
  //    `check/serve.py` with `SMOKE_MATRIX_PROXY` forwarding `/_matrix/*` to the dev
  //    homeserver) rather than `sessionUrl` (which serves the normal non-hooked `dist/`).
  if (sessionUrl) {
    const liveUrl = pageUrl;
    const homeserver = new URL(liveUrl).origin;
    const panicLive = await Page.open("crash-note-panic-live", null, 1280, 800);
    let panicTab2 = null;
    let panicToken = "";
    try {
      await panicLive.cmd("Page.addScriptToEvaluateOnNewDocument", {
        source: `(() => {
          const origFetch = window.fetch;
          const st = window.__panicSync = {
            count: 0,
            activeSignal: null,
            abortAt: -1,
          };
          window.fetch = function(input, init) {
            const url = typeof input === "string" ? input : (input && input.url) || "";
            if (url.includes("/sync")) {
              st.count += 1;
              const sig = (init && init.signal) || (input && input.signal) || null;
              if (sig) {
                st.activeSignal = sig;
                st.abortAt = -1;
                const watchSig = sig;
                watchSig.addEventListener("abort", () => {
                  if (st.activeSignal === watchSig) st.abortAt = performance.now();
                }, { once: true });
              }
            }
            return origFetch.apply(this, arguments);
          };
        })()`,
      });
      await panicLive.navigate(liveUrl);
      await panicLive.waitText("Log in to Matrix", 60000);
      secret("bobpass");
      await panicLive.clearField();
      await panicLive.type(homeserver);
      await panicLive.key("Tab", "Tab", 9);
      await panicLive.type("bob");
      await panicLive.key("Tab", "Tab", 9);
      await panicLive.type("bobpass");
      await panicLive.key("Enter", "Enter", 13);
      const synced = await panicLive.waitFor((t) => isSyncedScreen(t), "logged-in panic tab synced", 60000) &&
        (await afterLogin(panicLive, "bob"));
      const rec = await panicLive.eval("JSON.parse(localStorage.getItem('mr.session') || 'null')");
      if (rec) {
        secret(rec.store, rec.tokens?.access, rec.tokens?.refresh);
        secrets.push(rec.user, rec.device);
        panicToken = rec.tokens?.access ?? "";
      }
      // Wait for an active `/sync` long-poll to be in flight.
      let hasActiveSync = false;
      for (let i = 0; i < 80 && !hasActiveSync; i++) {
        hasActiveSync = await panicLive.eval(
          "!!window.__panicSync?.activeSignal && !window.__panicSync.activeSignal.aborted",
        );
        if (!hasActiveSync) await sleep(100);
      }
      const panicRes = await panicLive.eval(`(async () => {
        const st = window.__panicSync;
        const locksBefore = (await navigator.locks.query()).held.map((l) => l.name);
        const hasHook = typeof window.wasmBindings?.test_crash_hook_panic === "function";
        const btn = document.createElement("button");
        btn.hidden = true;
        document.body.appendChild(btn);
        let trapped = false;
        let trapKind = "";
        btn.addEventListener("click", () => {
          if (!hasHook) return;
          try {
            window.wasmBindings.test_crash_hook_panic();
          } catch (err) {
            trapKind = err?.name || String(err);
            trapped = err instanceof WebAssembly.RuntimeError;
          }
        });
        btn.click();
        btn.remove();
        let locksFreeAt = -1;
        let abortedAtFree = false;
        let syncsAtFree = -1;
        const t0 = performance.now();
        while (performance.now() - t0 < 5000) {
          const held = (await navigator.locks.query()).held.map((l) => l.name);
          if (!held.includes("mr.page") && !held.includes("mr.worker")) {
            locksFreeAt = performance.now();
            abortedAtFree = !!st.activeSignal && st.activeSignal.aborted;
            syncsAtFree = st.count;
            break;
          }
          await new Promise((r) => setTimeout(r, 10));
        }
        await new Promise((r) => setTimeout(r, 600));
        return {
          hasHook,
          trapped,
          trapKind,
          hadLocksBefore: locksBefore.includes("mr.page") && locksBefore.includes("mr.worker"),
          locksFree: locksFreeAt >= 0,
          abortedBeforeOrAtFree: abortedAtFree && st.abortAt > 0 && st.abortAt <= locksFreeAt + 15,
          abortedAtFree,
          syncsAtFree,
          syncsAfter: st.count,
          overlayShown: !document.getElementById("overlay")?.hidden,
          note: localStorage.getItem("mr.crash_note") || "",
        };
      })()`);
      panicTab2 = await Page.open("crash-note-panic-live-tab2", liveUrl, 1280, 800, "dark", panicLive.browserContextId);
      const tab2Synced = await panicTab2.waitFor((t) => isSyncedScreen(t), "tab 2 takes over after logged-in panic", 60000);
      ok("crash-note-panic: real UI-handler panic in logged-in tab aborts active /sync before releasing mr.worker and lets tab 2 take over",
        synced && hasActiveSync && panicRes.hasHook && panicRes.trapped && panicRes.hadLocksBefore &&
        panicRes.locksFree && panicRes.abortedBeforeOrAtFree &&
        panicRes.syncsAfter === panicRes.syncsAtFree &&
        panicRes.overlayShown && panicRes.note.includes("where: web/src/start.rs:") &&
        tab2Synced,
        JSON.stringify({
          synced,
          hasActiveSync,
          hasHook: panicRes.hasHook,
          trapped: panicRes.trapped,
          trapKind: panicRes.trapKind,
          locksFree: panicRes.locksFree,
          abortedAtFree: panicRes.abortedAtFree,
          abortedBeforeOrAtFree: panicRes.abortedBeforeOrAtFree,
          syncs: `${panicRes.syncsAtFree}->${panicRes.syncsAfter}`,
          tab2Synced,
        }));
    } finally {
      if (panicTab2) await panicTab2.close().catch(() => {});
      if (panicToken) {
        await fetch(`${homeserver}/_matrix/client/v3/logout`, {
          method: "POST",
          headers: { Authorization: `Bearer ${panicToken}`, "Content-Type": "application/json" },
          body: "{}",
          signal: AbortSignal.timeout(10000),
        }).catch(() => {});
      }
      await panicLive.close().catch(() => {});
    }
  } else {
    info("crash-note-panic logged-in sync-abort check needs SMOKE_SESSION_URL: skipped");
  }
}

// --- H4: browser-crash-safety (A7-8, A7-9, A1-7, A1-8, A1-9) ---------------------

if (part("browser-crash-safety")) {
  secret("CANARY_H4_SECRET", "CANARY_H4_OOM", "CANARY_H4_REJ", "@h4secret:evil.invalid");

  // 1. Synthetic WebAssembly.RuntimeError while holding mr.page/mr.worker, canary in
  //    #field-secret, and the app's OWN off-DOM AudioOut element (detached from the DOM so
  //    querySelectorAll cannot reach it) -> releases locks, wipes secret, pauses AudioOut,
  //    saves sanitized note, and 2nd tab starts cleanly without deadlock.
  const CAPTURE_APP_AUDIO = `(() => {
    window.__appAudioElements = [];
    const OrigAudio = window.Audio;
    const WrappedAudio = function(...args) {
      const el = new OrigAudio(...args);
      window.__appAudioElements.push(el);
      return el;
    };
    WrappedAudio.prototype = OrigAudio.prototype;
    Object.setPrototypeOf(WrappedAudio, OrigAudio);
    window.Audio = WrappedAudio;
  })()`;
  const MAKE_SILENT_WAV_URL = `(() => {
    const samples = 4000;
    const buf = new ArrayBuffer(44 + samples);
    const dv = new DataView(buf);
    const str = (off, s) => { for (let i = 0; i < s.length; i++) dv.setUint8(off + i, s.charCodeAt(i)); };
    str(0, "RIFF"); dv.setUint32(4, 36 + samples, true); str(8, "WAVEfmt ");
    dv.setUint32(16, 16, true); dv.setUint16(20, 1, true); dv.setUint16(22, 1, true);
    dv.setUint32(24, 8000, true); dv.setUint32(28, 8000, true);
    dv.setUint16(32, 1, true); dv.setUint16(34, 8, true);
    str(36, "data"); dv.setUint32(40, samples, true);
    new Uint8Array(buf, 44).fill(0x80);
    return URL.createObjectURL(new Blob([buf], { type: "audio/wav" }));
  })()`;
  {
    const tabA = await Page.open("h4-trap-a", null, 1280, 800);
    let tabB = null;
    try {
      await tabA.cmd("Page.addScriptToEvaluateOnNewDocument", { source: CAPTURE_APP_AUDIO });
      await tabA.cmd("Page.addScriptToEvaluateOnNewDocument", {
        source: "try { localStorage.setItem('mr.text_field', 'always'); } catch (_) {}",
      });
      await tabA.navigate(pageUrl);
      await tabA.waitText("Log in to Matrix", 30000);
      // Click once for sticky user activation so real <audio>.play() is permitted.
      await tabA.click(100, 100);
      await tabA.key("Tab", "Tab", 9);
      await tabA.key("Tab", "Tab", 9);
      await sleep(100);
      const beforeLocks = await tabA.eval(`navigator.locks.query().then((s) => (s.held || []).map((l) => l.name).sort())`);
      const trapRes = await tabA.eval(`(async () => {
        const appAudio = (window.__appAudioElements || [])[0] || null;
        const audioDetached = !!appAudio && !appAudio.isConnected;
        const audioUrl = ${MAKE_SILENT_WAV_URL};
        let audioPlayingBefore = false;
        if (appAudio) {
          appAudio.src = audioUrl;
          appAudio.loop = true;
          await appAudio.play();
          audioPlayingBefore = !appAudio.paused;
        }
        const fld = document.getElementById('field');
        const sec = document.getElementById('field-secret');
        const vo = document.getElementById('video-overlay');
        const hadSecretBefore = !!sec;
        if (fld) fld.hidden = false;
        if (sec) { sec.hidden = false; sec.value = 'CANARY_H4_SECRET'; sec.focus(); }
        if (vo) vo.hidden = false;
        window.dispatchEvent(new ErrorEvent("error", {
          error: new WebAssembly.RuntimeError("CANARY_H4_OOM @h4secret:evil.invalid"),
          filename: "https://evil.invalid/secret.js",
        }));
        const audioPausedAfter = !!appAudio && appAudio.paused;
        URL.revokeObjectURL(audioUrl);
        return {
          audioDetached,
          audioPlayingBefore,
          audioPausedAfter,
          overlayShown: !document.getElementById('overlay')?.hidden,
          noteText: document.getElementById('overlay-note')?.textContent || '',
          stored: localStorage.getItem('mr.crash_note') || '',
          fieldHidden: !!document.getElementById('field')?.hidden,
          hadSecretBefore,
          secretVal: sec?.value ?? 'x',
          secretDetached: !document.getElementById('field-secret') && sec?.isConnected === false,
          videoHidden: !!document.getElementById('video-overlay')?.hidden,
          resetHiddenNoSession: !!document.getElementById('overlay-reset-cache')?.hidden,
          crashLoop: sessionStorage.getItem('mr.crash_loop') || '',
        };
      })()`);
      await sleep(250);
      const afterLocks = await tabA.eval(`navigator.locks.query().then((s) => (s.held || []).map((l) => l.name).sort())`);
      // Second tab in the same browser context takes over immediately without hanging on mr.worker.
      const t0 = Date.now();
      tabB = await Page.open("h4-trap-b", pageUrl, 1280, 800, "dark", tabA.browserContextId);
      const tabBStarted = await tabB.waitText("Log in to Matrix", 15000);
      const tabBElapsed = Date.now() - t0;
      const noCanary = !trapRes.stored.includes("CANARY_H4") &&
        !trapRes.stored.includes("h4secret") &&
        !trapRes.stored.includes("evil.invalid");
      ok("browser-crash-safety: WebAssembly.RuntimeError releases locks, wipes #field-secret, pauses app's off-DOM AudioOut, and tab B starts without deadlock",
        beforeLocks.includes("mr.page") && beforeLocks.includes("mr.worker") &&
        !afterLocks.includes("mr.page") && !afterLocks.includes("mr.worker") &&
        trapRes.audioDetached && trapRes.audioPlayingBefore && trapRes.audioPausedAfter &&
        trapRes.overlayShown && trapRes.noteText.includes("where: wasm-oom-or-trap\n") &&
        trapRes.stored === trapRes.noteText && noCanary &&
        trapRes.fieldHidden && trapRes.hadSecretBefore && trapRes.secretVal === "" &&
        trapRes.secretDetached && trapRes.videoHidden &&
        trapRes.resetHiddenNoSession && /^[0-9]+$/.test(trapRes.crashLoop) &&
        tabBStarted && tabBElapsed < 15000,
        `before=${JSON.stringify(beforeLocks)}, after=${JSON.stringify(afterLocks)}, detached=${trapRes.audioDetached}, audio=${trapRes.audioPlayingBefore}->${trapRes.audioPausedAfter}, overlay=${trapRes.overlayShown}, storedMatch=${trapRes.stored === trapRes.noteText}, noCanary=${noCanary}, fieldHidden=${trapRes.fieldHidden}, sec=${trapRes.hadSecretBefore}/${JSON.stringify(trapRes.secretVal)}/detached=${trapRes.secretDetached}, videoHidden=${trapRes.videoHidden}, resetHidden=${trapRes.resetHiddenNoSession}, loop=${JSON.stringify(trapRes.crashLoop)}, tabB=${tabBStarted} (${tabBElapsed}ms)`);
    } finally {
      if (tabB) await tabB.close().catch(() => {});
      await tabA.close().catch(() => {});
    }
  }

  // 1b. App's OWN voice-recorder MediaStream registration (started through real Settings +
  //     Alt-M, never registered by the test) AND Drop for AudioOut unregistering its off-DOM
  //     <audio> element when the shell stops cleanly on takeover.
  {
    const micTab = await Page.open("h4-app-mic", null, 1280, 800);
    const dropA = await Page.open("h4-audio-drop-a", null, 1280, 800);
    let dropB = null;
    try {
      await micTab.cmd("Page.addScriptToEvaluateOnNewDocument", {
        source: `(() => {
          window.__appMicStreams = [];
          const md = navigator.mediaDevices;
          if (md && typeof md.getUserMedia === "function") {
            const origGum = md.getUserMedia.bind(md);
            md.getUserMedia = async function(...args) {
              const stream = await origGum(...args);
              window.__appMicStreams.push(stream);
              return stream;
            };
          }
        })()`,
      });
      await micTab.navigate(demoUrl);
      await micTab.waitText("Rooms", 30000);
      await micTab.key("Enter", "Enter", 13);
      await micTab.waitText("Message", 10000);
      // Enable "Record voice messages" via Settings (F2) and start recording via Alt-M.
      await micTab.key("F2", "F2", 113);
      await micTab.waitText("Settings", 8000);
      let foundVoiceRow = false;
      for (let i = 0; i < 45; i++) {
        const txt = await micTab.text();
        if (txt.includes("› Record voice messages")) {
          foundVoiceRow = true;
          break;
        }
        await micTab.key("ArrowDown", "ArrowDown", 40);
        await sleep(30);
      }
      if (foundVoiceRow) {
        await micTab.key("Enter", "Enter", 13);
        await micTab.waitFor(
          (t) => (t.split("\n").find((l) => l.includes("Record voice messages")) || "").includes("on"),
          "voice setting toggled on",
          4000,
        );
      }
      await micTab.key("Escape", "Escape", 27);
      await micTab.waitGone("Record voice messages", 5000);
      await micTab.key("m", "KeyM", 77, 1);
      const recordingLive = await micTab.waitFor((t) => /● 0:0[0-9]/.test(t), "app voice recorder live", 10000);
      const micRes = await micTab.eval(`(() => {
        const streams = window.__appMicStreams || [];
        const liveBefore = streams.length > 0 && streams.every((s) =>
          s.getTracks().length > 0 && s.getTracks().every((t) => t.readyState === "live"));
        window.dispatchEvent(new ErrorEvent("error", {
          error: new WebAssembly.RuntimeError("CANARY_H4_OOM"),
        }));
        const endedAfter = streams.length > 0 && streams.every((s) =>
          s.getTracks().every((t) => t.readyState === "ended"));
        return { streamCount: streams.length, liveBefore, endedAfter };
      })()`);

      // Drop for AudioOut: takeover stops dropA's Shell and drops AudioOut, which must
      // call unregisterMediaElement so a subsequent teardown no longer pauses that element.
      await dropA.cmd("Page.addScriptToEvaluateOnNewDocument", { source: CAPTURE_APP_AUDIO });
      await dropA.navigate(pageUrl);
      await dropA.waitText("Log in to Matrix", 30000);
      await dropA.click(100, 100);
      dropB = await Page.open("h4-audio-drop-b", pageUrl, 1280, 800, "dark", dropA.browserContextId);
      const dropChoice = await dropB.waitOverlay((o) => o.shown && o.button === "Use here", "Use here for AudioOut drop", 15000);
      if (dropChoice?.button === "Use here") await dropB.clickOverlayButton();
      const dropAStopped = await dropA.waitOverlay((o) => o.shown && o.text.includes("this page stopped"), "dropA stopped on takeover", 15000);
      const dropRes = await dropA.eval(`(async () => {
        const appAudio = (window.__appAudioElements || [])[0] || null;
        if (!appAudio || appAudio.isConnected) return { ok: false };
        const audioUrl = ${MAKE_SILENT_WAV_URL};
        appAudio.src = audioUrl;
        appAudio.loop = true;
        await appAudio.play();
        const playingBefore = !appAudio.paused;
        window.__mrCrashOverlay.teardown();
        const stillPlayingAfter = !appAudio.paused;
        appAudio.pause();
        URL.revokeObjectURL(audioUrl);
        return { ok: true, playingBefore, stillPlayingAfter };
      })()`);

      ok("browser-crash-safety: trap stops app's own voice-recorder mic tracks and dropping AudioOut unregisters its off-DOM element",
        foundVoiceRow && recordingLive && micRes.streamCount >= 1 && micRes.liveBefore && micRes.endedAfter &&
        !!dropAStopped?.shown && dropRes.ok && dropRes.playingBefore && dropRes.stillPlayingAfter,
        JSON.stringify({ foundVoiceRow, recordingLive, micRes, dropRes }));
    } finally {
      if (dropB) await dropB.close().catch(() => {});
      await dropA.close().catch(() => {});
      await micTab.close().catch(() => {});
    }
  }

  // 2. A7-8 + A7-9: Synthetic unhandledrejection (RangeError -> stack-overflow) + pure-JS
  //    #bar-reload activating a waiting SW without entering dead Wasm.
  {
    const tab = await Page.open("h4-rej-sw", null, 1280, 800);
    try {
      await tab.cmd("Page.addScriptToEvaluateOnNewDocument", {
        source: "try { localStorage.setItem('mr.text_field', 'always'); } catch (_) {}",
      });
      await tab.navigate(pageUrl);
      await tab.waitText("Log in to Matrix", 30000);
      await tab.key("Tab", "Tab", 9);
      await tab.key("Tab", "Tab", 9);
      await sleep(100);
      const swCheck = await tab.eval(`(async () => {
        let activated = 0;
        let deadWasmClickCalled = false;
        const barReload = document.getElementById('bar-reload');
        barReload.addEventListener('click', () => { deadWasmClickCalled = true; });
        const fakeSw = {
          _listeners: [],
          addEventListener(ev, fn) { if (ev === 'controllerchange') this._listeners.push(fn); },
          getRegistration() {
            return Promise.resolve({
              waiting: {
                postMessage(msg) {
                  if (msg === 'activate') {
                    activated += 1;
                    // Mark before controllerchange fires (do not actually reload in this eval).
                    window.__swActivated = activated;
                  }
                },
              },
            });
          },
        };
        Object.defineProperty(navigator, 'serviceWorker', { configurable: true, get: () => fakeSw });
        const fld = document.getElementById('field');
        const sec = document.getElementById('field-secret');
        if (fld) fld.hidden = false;
        if (sec) { sec.hidden = false; sec.value = 'CANARY_H4_SECRET'; }
        window.dispatchEvent(new PromiseRejectionEvent("unhandledrejection", {
          promise: Promise.resolve(),
          reason: new RangeError("CANARY_H4_REJ @h4secret:evil.invalid"),
        }));
        await new Promise((r) => setTimeout(r, 150));
        const barShown = !document.getElementById('bar-update')?.hidden && !barReload.hidden;
        barReload.click();
        await new Promise((r) => setTimeout(r, 100));
        return {
          overlayShown: !document.getElementById('overlay')?.hidden,
          stored: localStorage.getItem('mr.crash_note') || '',
          secretVal: sec?.value ?? 'x',
          fieldHidden: !!fld?.hidden,
          barShown,
          activated: window.__swActivated || 0,
          deadWasmClickCalled,
        };
      })()`);
      ok("browser-crash-safety: unhandledrejection records stack-overflow without leaks and #bar-reload activates waiting SW in pure JS without dead Wasm",
        swCheck.overlayShown && swCheck.stored.includes("where: stack-overflow\n") &&
        !swCheck.stored.includes("CANARY_H4") && !swCheck.stored.includes("evil.invalid") &&
        swCheck.secretVal === "" && swCheck.fieldHidden &&
        swCheck.barShown && swCheck.activated === 1 && !swCheck.deadWasmClickCalled,
        JSON.stringify(swCheck));
    } finally {
      await tab.close().catch(() => {});
    }
  }

  // 2b. L2 + L4: Real 12 s bounded wait on mr.worker -> timeout shows Retry & Cancel;
  //     Cancel stops cleanly WITHOUT reloading into a retry loop; Retry starts once lock freed.
  {
    const holder = await Page.open("h4-wait-holder", `${pageUrl}?demo`, 1280, 800);
    let takerRetry = null;
    let takerCancel = null;
    try {
      await holder.waitText("matrix-rat", 30000);
      // Hold mr.page and mr.worker from this same-origin helper page.
      await holder.eval(`new Promise((ready) => {
        navigator.locks.request("mr.page", () => new Promise(() => {})).catch(() => {});
        navigator.locks.request("mr.worker", () => new Promise((rel) => {
          window.__releaseWorkerLock = rel;
          ready(true);
        })).catch(() => {});
      })`);

      // Tab 1: tap "Use here", wait past 12 s bound -> Retry + Cancel appear; click Cancel
      // and assert it stays on the SAME document (no reload!) in a plain stopped state.
      takerCancel = await Page.open("h4-wait-cancel", pageUrl, 1280, 800, "dark", holder.browserContextId);
      const useHere1 = await takerCancel.waitOverlay((o) => o.shown && o.button === "Use here", "Use here (cancel)", 15000);
      await takerCancel.eval("window.__stayOnSameDoc = 1");
      if (useHere1?.button === "Use here") await takerCancel.clickOverlayButton();
      const timedOut1 = await takerCancel.waitOverlay(
        (o) => o.shown && o.button === "Retry" && o.secondary === "Cancel",
        "12 s takeover timeout (cancel)",
        20000,
      );
      if (timedOut1?.secondary === "Cancel") await takerCancel.clickOverlaySecondary();
      await sleep(250);
      const cancelledState = await takerCancel.eval(`(() => ({
        sameDoc: window.__stayOnSameDoc === 1,
        shown: !document.getElementById('overlay')?.hidden,
        text: document.getElementById('overlay-text')?.textContent || '',
        linkText: document.getElementById('overlay-link')?.hidden ? null : document.getElementById('overlay-link')?.textContent,
        btnHidden: !!document.getElementById('overlay-button')?.hidden,
        secHidden: !!document.getElementById('overlay-secondary')?.hidden,
      }))()`);
      await takerCancel.close().catch(() => {});
      takerCancel = null;

      // Tab 2: re-acquire mr.page on holder (was stolen by Tab 1), tap "Use here" -> wait
      // past 12 s bound -> release mr.worker -> click Retry -> starts cleanly!
      await holder.eval(`new Promise((ready) => {
        navigator.locks.request("mr.page", () => {
          ready(true);
          return new Promise(() => {});
        }).catch(() => {});
      })`);
      takerRetry = await Page.open("h4-wait-retry", pageUrl, 1280, 800, "dark", holder.browserContextId);
      const useHere2 = await takerRetry.waitOverlay((o) => o.shown && o.button === "Use here", "Use here (retry)", 15000);
      if (useHere2?.button === "Use here") await takerRetry.clickOverlayButton();
      const timedOut2 = await takerRetry.waitOverlay(
        (o) => o.shown && o.button === "Retry" && o.secondary === "Cancel",
        "12 s takeover timeout (retry)",
        20000,
      );
      await holder.eval("window.__releaseWorkerLock?.()");
      if (timedOut2?.button === "Retry") await takerRetry.clickOverlayButton();
      const startedAfterRetry = await takerRetry.waitText("Log in to Matrix", 15000).then(() => true, () => false);
      const retryOverlayHidden = !(await takerRetry.overlay()).shown;
      ok("browser-crash-safety: L2/L4 12 s bounded wait offers Retry and Cancel; Cancel stops without reloading; Retry starts once mr.worker frees",
        timedOut1?.button === "Retry" && timedOut1?.secondary === "Cancel" &&
        cancelledState.sameDoc && cancelledState.shown &&
        cancelledState.text.includes("Takeover cancelled") &&
        cancelledState.linkText === "Reload" &&
        cancelledState.btnHidden && cancelledState.secHidden &&
        timedOut2?.button === "Retry" && timedOut2?.secondary === "Cancel" &&
        startedAfterRetry && retryOverlayHidden,
        JSON.stringify({ cancelledState, startedAfterRetry, retryOverlayHidden }));
    } finally {
      if (takerCancel) await takerCancel.close().catch(() => {});
      if (takerRetry) await takerRetry.close().catch(() => {});
      await holder.close().catch(() => {});
    }
  }

  // 3. Live-session checks: M2 (blocked reset while another tab holds IDB), A1-7 + L4
  //    (crash-loop & #overlay-reset-cache delete real {store}::event_cache records & reload
  //    known message), H1 + A1-8 + A1-9 (CDP freeze takeover + byte-identical mr.session on
  //    unfreeze), M1 (unhandledrejection stops worker before locks free), and L1 + Nit 5
  //    (navigator.locks=undefined fallback with ONE_TAB warning, heartbeat & cleanup).
  if (!sessionUrl) {
    info("browser-crash-safety live session checks need a session page URL: skipped");
  } else {
    const homeserver = new URL(sessionUrl).origin;
    const live = await Page.open("h4-live-a", sessionUrl, 1280, 800);
    let sessionToken = "";
    let blockedTab = null;
    let tabB = null;
    let bgSpacer = null;
    const countEventCacheRecords = async (p, dbName) => p.eval(`(async () => {
      const db = await new Promise((resolve, reject) => {
        const req = indexedDB.open(${JSON.stringify(dbName)});
        req.onsuccess = () => resolve(req.result);
        req.onerror = () => reject(req.error);
      });
      try {
        const names = Array.from(db.objectStoreNames);
        if (names.length === 0) return 0;
        const tx = db.transaction(names, "readonly");
        let total = 0;
        for (const name of names) {
          total += await new Promise((res, rej) => {
            const c = tx.objectStore(name).count();
            c.onsuccess = () => res(c.result);
            c.onerror = () => rej(c.error);
          });
        }
        return total;
      } finally {
        db.close();
      }
    })()`);
    const openH4Room = async (p, roomName, markerText) => {
      await p.key("k", "KeyK", 75, 2);
      await p.type(roomName.toLowerCase());
      const listed = await p.waitText(roomName, 30000);
      if (listed) {
        await p.key("Enter", "Enter", 13);
      }
      return p.waitFor((t) => t.includes(markerText), `room ${roomName} shows ${markerText}`, 30000);
    };
    try {
      await live.waitText("Log in to Matrix", 60000);
      secret("bobpass");
      await live.clearField();
      await live.type(homeserver);
      await live.key("Tab", "Tab", 9);
      await live.type("bob");
      await live.key("Tab", "Tab", 9);
      await live.type("bobpass");
      await live.key("Enter", "Enter", 13);
      const syncedFirst = await live.waitFor((t) => isSyncedScreen(t), "h4 live login", 60000) &&
        (await afterLogin(live, "bob"));
      const before = await live.eval(`(async () => {
        const rec = JSON.parse(localStorage.getItem('mr.session'));
        const pass = localStorage.getItem('mr.passphrase');
        const dbs = (await indexedDB.databases()).map((d) => d.name).sort();
        return { rec, pass, dbs };
      })()`);
      if (before.rec) {
        secret(before.rec.store, before.rec.tokens?.access, before.rec.tokens?.refresh);
        secrets.push(before.rec.user, before.rec.device);
        sessionToken = before.rec.tokens?.access ?? "";
      }
      const store = before.rec?.store ?? "";
      const eventCacheDb = `${store}::event_cache`;
      const cryptoDb = `${store}::matrix-sdk-crypto`;

      // Create a room with a known message so {store}::event_cache has real records and we
      // can verify room history reloads cleanly after cache resets (L4).
      const h4RoomName = `H4 Cache ${Date.now() % 100000}`;
      const h4Marker = `h4-known-msg-${Date.now()}`;
      const createRes = await fetch(`${homeserver}/_matrix/client/v3/createRoom`, {
        method: "POST",
        headers: { Authorization: `Bearer ${sessionToken}`, "Content-Type": "application/json" },
        body: JSON.stringify({ name: h4RoomName, preset: "private_chat" }),
        signal: AbortSignal.timeout(10000),
      });
      const created = createRes.ok ? await createRes.json() : null;
      if (created?.room_id) {
        await fetch(
          `${homeserver}/_matrix/client/v3/rooms/${encodeURIComponent(created.room_id)}/send/m.room.message/h4_${Date.now()}`,
          {
            method: "PUT",
            headers: { Authorization: `Bearer ${sessionToken}`, "Content-Type": "application/json" },
            body: JSON.stringify({ msgtype: "m.text", body: h4Marker }),
            signal: AbortSignal.timeout(10000),
          },
        );
      }
      const sawMarkerInitial = await openH4Room(live, h4RoomName, h4Marker);

      // 3-M2: Blocked cache reset while another matrix-rat tab (`live`) still holds IDB open:
      //       must abandon within bound, NOT hang, report "Couldn't reset the message cache
      //       while another tab uses it", NEVER claim "reset", and complete normal startup!
      const skippedLogsBefore = consoleLines.filter((l) => l.includes("message cache reset skipped")).length;
      const reqLogsBeforeM2 = consoleLines.filter((l) => l.includes("message cache reset as requested")).length;
      blockedTab = await Page.open("h4-m2-blocked", sessionUrl, 1280, 800, "dark", live.browserContextId);
      const useHereM2 = await blockedTab.waitOverlay((o) => o.shown && o.button === "Use here", "Use here for M2 blocked reset", 20000);
      await blockedTab.eval("sessionStorage.setItem('mr.reset_event_cache', '1')");
      const m2Start = Date.now();
      if (useHereM2?.button === "Use here") await blockedTab.clickOverlayButton();
      // Tab A stops (stays open in background, holding mr.idb & IndexedDB connections!).
      const liveStoppedM2 = await live.waitOverlay((o) => o.shown && o.text.includes("this page stopped"), "live stopped for M2", 15000);
      const blockedStarted = await blockedTab.waitFor((t) => isSyncedScreen(t), "M2 blocked reset normal start", 30000);
      const m2Elapsed = Date.now() - m2Start;
      const m2Screen = await blockedTab.text();
      await afterLogin(blockedTab, "bob");
      const skippedLogsAfter = consoleLines.filter((l) => l.includes("message cache reset skipped")).length;
      const reqLogsAfterM2 = consoleLines.filter((l) => l.includes("message cache reset as requested")).length;
      ok("browser-crash-safety: M2 blocked event-cache reset while another tab holds IDB abandons within bound, reports couldn't reset, and continues startup",
        sawMarkerInitial && !!liveStoppedM2?.shown && blockedStarted && m2Elapsed < 25000 &&
        skippedLogsAfter > skippedLogsBefore &&
        reqLogsAfterM2 === reqLogsBeforeM2 &&
        m2Screen.includes("Couldn't reset the message cache while another tab uses it"),
        `elapsed=${m2Elapsed}ms, skippedLog=${skippedLogsAfter - skippedLogsBefore}, falseResetLog=${reqLogsAfterM2 - reqLogsBeforeM2}, sawNotice=${m2Screen.includes("Couldn't reset")}`);

      // Without Web Locks (`navigator.locks = undefined`) while stopped Tab A (`live`)
      // still holds IndexedDB open: cache reset MUST skip `deleteDatabase` completely
      // (zero queued deletes), show the close-other-tabs notice, and start without hanging.
      await blockedTab.close().catch(() => {});
      blockedTab = null;
      const noLocksResetTab = await Page.open("h4-nolocks-reset", null, 1280, 800, "dark", live.browserContextId);
      try {
        await noLocksResetTab.cmd("Page.addScriptToEvaluateOnNewDocument", {
          source: `(() => {
            Object.defineProperty(Navigator.prototype, "locks", { configurable: true, get: () => undefined });
            window.__h4NoLocksDeleteCalls = 0;
            const orig = IDBFactory.prototype.deleteDatabase;
            IDBFactory.prototype.deleteDatabase = function(name) {
              if (typeof name === "string" && name.endsWith("::event_cache")) {
                window.__h4NoLocksDeleteCalls += 1;
              }
              return orig.call(this, name);
            };
            sessionStorage.setItem("mr.reset_event_cache", "1");
          })()`,
        });
        const unsupLogsBefore = consoleLines.filter((l) => l.includes("message cache reset skipped: Web Locks unavailable")).length;
        const unsupStart = Date.now();
        await noLocksResetTab.navigate(sessionUrl);
        const unsupStarted = await noLocksResetTab.waitFor((t) => isSyncedScreen(t), "no-locks reset normal start", 30000);
        const unsupElapsed = Date.now() - unsupStart;
        const unsupScreen = await noLocksResetTab.text();
        await afterLogin(noLocksResetTab, "bob");
        const unsupDeleteCalls = await noLocksResetTab.eval("window.__h4NoLocksDeleteCalls || 0");
        const unsupLogsAfter = consoleLines.filter((l) => l.includes("message cache reset skipped: Web Locks unavailable")).length;
        ok("browser-crash-safety: cache reset without Web Locks skips deleteDatabase, says it cannot be done in this browser, and starts cleanly",
          unsupStarted && unsupElapsed < 25000 && unsupDeleteCalls === 0 &&
          unsupLogsAfter > unsupLogsBefore &&
          unsupScreen.includes("cannot be done in this browser") &&
          !unsupScreen.includes("try again") &&
          !unsupScreen.includes("Message cache was reset"),
          `elapsed=${unsupElapsed}ms, deleteCalls=${unsupDeleteCalls}, skippedLog=${unsupLogsAfter - unsupLogsBefore}`);
      } finally {
        await noLocksResetTab.close().catch(() => {});
      }

      // Close stopped Tab A (`live`) so no matrix-rat tab holds `mr.idb`.
      await live.close().catch(() => {});

      // Late exclusive `mr.idb` lock grant after the 1 s probe timeout: the probe must log
      // "could not check other tabs", skip deleteDatabase, start cleanly, and when the delayed
      // grant arrives later, the callback must return `undefined` (immediate release, not a
      // forever-pending Promise).
      const lateGrantTab = await Page.open("h4-late-idb-grant", null, 1280, 800, "dark", live.browserContextId);
      try {
        await lateGrantTab.cmd("Page.addScriptToEvaluateOnNewDocument", {
          source: `(() => {
            sessionStorage.setItem("mr.reset_event_cache", "1");
            window.__h4LateDeleteCalls = 0;
            window.__h4LateGrant = { called: false, retIsUndefined: false, isPromise: false };
            const origDel = IDBFactory.prototype.deleteDatabase;
            IDBFactory.prototype.deleteDatabase = function(name) {
              if (typeof name === "string" && name.endsWith("::event_cache")) {
                window.__h4LateDeleteCalls += 1;
              }
              return origDel.call(this, name);
            };
            const origReq = LockManager.prototype.request;
            LockManager.prototype.request = function(name, opts, cb) {
              const callback = typeof opts === "function" ? opts : cb;
              const options = typeof opts === "object" && opts ? opts : {};
              if (name === "mr.idb" && options.mode === "exclusive" && typeof callback === "function") {
                return new Promise((resolve) => {
                  setTimeout(() => {
                    const ret = callback({ name: "mr.idb", mode: "exclusive" });
                    window.__h4LateGrant = {
                      called: true,
                      retIsUndefined: ret === undefined,
                      isPromise: ret instanceof Promise,
                    };
                    resolve(ret);
                  }, 1300);
                });
              }
              return origReq.apply(this, arguments);
            };
          })()`,
        });
        const probeLogsBefore = consoleLines.filter((l) => l.includes("message cache reset skipped: could not check other tabs")).length;
        await lateGrantTab.navigate(sessionUrl);
        const lateStarted = await lateGrantTab.waitFor((t) => isSyncedScreen(t), "late idb grant normal start", 30000);
        const lateScreen = await lateGrantTab.text();
        await afterLogin(lateGrantTab, "bob");
        let lateGrant = null;
        for (let i = 0; i < 40; i++) {
          lateGrant = await lateGrantTab.eval("window.__h4LateGrant");
          if (lateGrant?.called) break;
          await sleep(100);
        }
        const lateDeleteCalls = await lateGrantTab.eval("window.__h4LateDeleteCalls || 0");
        const probeLogsAfter = consoleLines.filter((l) => l.includes("message cache reset skipped: could not check other tabs")).length;
        ok("browser-crash-safety: timed-out mr.idb probe logs could not check, skips delete, and releases a late exclusive grant immediately",
          lateStarted && lateDeleteCalls === 0 &&
          probeLogsAfter > probeLogsBefore &&
          lateScreen.includes("Could not check whether another tab uses the message cache") &&
          !lateScreen.includes("Message cache was reset") &&
          lateGrant?.called === true && lateGrant?.retIsUndefined === true && lateGrant?.isPromise === false,
          `deleteCalls=${lateDeleteCalls}, probeLogs=${probeLogsAfter - probeLogsBefore}, lateGrant=${JSON.stringify(lateGrant)}`);
      } finally {
        await lateGrantTab.close().catch(() => {});
      }

      // Open a fresh sole tab (`blockedTab`) for 3a/3b/3c/3d.
      blockedTab = await Page.open("h4-cache-sole", sessionUrl, 1280, 800, "dark", live.browserContextId);
      await blockedTab.waitFor((t) => isSyncedScreen(t), "sole tab synced for cache reset", 60000);
      await afterLogin(blockedTab, "bob");

      // Spy on IDBFactory.prototype.deleteDatabase on future reloads of `blockedTab` so we
      // verify `{store}::event_cache` is genuinely deleted (absent from databases() right on
      // onsuccess while `{store}::matrix-sdk-crypto` stays intact) — L4.
      await blockedTab.cmd("Page.addScriptToEvaluateOnNewDocument", {
        source: `(() => {
          window.__h4DeleteEvents = [];
          const orig = IDBFactory.prototype.deleteDatabase;
          IDBFactory.prototype.deleteDatabase = function(name) {
            const req = orig.call(this, name);
            if (typeof name === "string" && name.endsWith("::event_cache")) {
              req.addEventListener("success", async () => {
                const names = (await indexedDB.databases()).map((d) => d.name);
                window.__h4DeleteEvents.push({ name, stillExists: names.includes(name), hasCrypto: names.some((n) => n.endsWith("::matrix-sdk-crypto")) });
              });
            }
            return req;
          };
        })()`,
      });

      // Ensure {store}::event_cache has records before 3a.
      await openH4Room(blockedTab, h4RoomName, h4Marker);
      const recordsBeforeLoop = await countEventCacheRecords(blockedTab, eventCacheDb);

      // 3a. A1-7 + L4 rapid crash-loop (2nd crash within 60 s) resets ONLY {store}::event_cache,
      //     empties its store, keeps crypto DB & session intact, and reloads known room message.
      const loopLogsBefore = consoleLines.filter((l) => l.includes("message cache reset after repeated crash")).length;
      await blockedTab.eval(`(() => {
        const prior = String(Math.floor(Date.now() / 1000) - 10);
        sessionStorage.setItem('mr.crash_loop', prior);
        window.dispatchEvent(new ErrorEvent("error", { error: new WebAssembly.RuntimeError("CANARY_H4_OOM") }));
        return sessionStorage.getItem('mr.crash_loop');
      })()`);
      await blockedTab.navigate(sessionUrl);
      const syncedAfterLoop = await blockedTab.waitFor((t) => isSyncedScreen(t), "h4 session after rapid crash-loop reset", 60000) &&
        (await afterLogin(blockedTab, "bob"));
      const sawMarkerAfterLoop = await openH4Room(blockedTab, h4RoomName, h4Marker);
      const afterLoop = await blockedTab.eval(`(async () => ({
        rec: JSON.parse(localStorage.getItem('mr.session')),
        pass: localStorage.getItem('mr.passphrase'),
        loopKey: sessionStorage.getItem('mr.crash_loop'),
        resetKey: sessionStorage.getItem('mr.reset_event_cache'),
        deleteEvents: window.__h4DeleteEvents || [],
        dbs: (await indexedDB.databases()).map((d) => d.name).sort(),
      }))()`);
      const loopLogsAfter = consoleLines.filter((l) => l.includes("message cache reset after repeated crash")).length;
      const loopDeletedCleanly = afterLoop.deleteEvents.some((e) => e.name === eventCacheDb && !e.stillExists && e.hasCrypto);
      ok("browser-crash-safety: A1-7/L4 2nd crash within 60 s deletes {store}::event_cache, keeps crypto DB & session, and reloads known room message",
        syncedFirst && syncedAfterLoop && sawMarkerAfterLoop && recordsBeforeLoop > 0 &&
        loopDeletedCleanly &&
        before.dbs.includes(eventCacheDb) && before.dbs.includes(cryptoDb) &&
        afterLoop.dbs.includes(eventCacheDb) && afterLoop.dbs.includes(cryptoDb) &&
        afterLoop.rec?.device === before.rec?.device &&
        afterLoop.rec?.store === store &&
        afterLoop.pass === before.pass &&
        afterLoop.loopKey === null && afterLoop.resetKey === null &&
        loopLogsAfter > loopLogsBefore,
        `beforeRecs=${recordsBeforeLoop}, deleted=${loopDeletedCleanly}, markerAfter=${sawMarkerAfterLoop}, logs=${loopLogsAfter - loopLogsBefore}`);

      // 3b. A1-7 + L4 + L5: clicking #overlay-clear keeps #overlay-reset-cache visible; clicking
      //     #overlay-reset-cache deletes {store}::event_cache, reloads, and known message returns.
      const recordsBeforeBtn = await countEventCacheRecords(blockedTab, eventCacheDb);
      const reqLogsBefore = consoleLines.filter((l) => l.includes("message cache reset as requested")).length;
      const btnPositions = await blockedTab.eval(`(() => {
        window.__mrCrashOverlay.recordTrap("js-error");
        const clearBtn = document.getElementById('overlay-clear');
        const resetBtn = document.getElementById('overlay-reset-cache');
        if (!clearBtn || !resetBtn || resetBtn.hidden) return null;
        const rc = clearBtn.getBoundingClientRect();
        return { clearPos: [rc.left + rc.width / 2, rc.top + rc.height / 2] };
      })()`);
      // Click Clear first -> verify L5 keeps #overlay-reset-cache visible!
      if (btnPositions) await blockedTab.click(btnPositions.clearPos[0], btnPositions.clearPos[1]);
      await sleep(100);
      const resetPosAfterClear = await blockedTab.eval(`(() => {
        const btn = document.getElementById('overlay-reset-cache');
        if (!btn || btn.hidden) return null;
        const r = btn.getBoundingClientRect();
        return [r.left + r.width / 2, r.top + r.height / 2];
      })()`);
      await blockedTab.eval("window.__beforeResetClick = 1");
      if (resetPosAfterClear) await blockedTab.click(resetPosAfterClear[0], resetPosAfterClear[1]);
      let resetReloaded = false;
      for (let i = 0; i < 150 && !resetReloaded; i++) {
        await sleep(100);
        resetReloaded = (await blockedTab.eval("document.readyState === 'complete' && window.__beforeResetClick === undefined").catch(() => false)) === true;
      }
      const syncedAfterBtn = resetReloaded &&
        (await blockedTab.waitFor((t) => isSyncedScreen(t), "h4 session after #overlay-reset-cache click", 60000)) &&
        (await afterLogin(blockedTab, "bob"));
      const sawMarkerAfterBtn = await openH4Room(blockedTab, h4RoomName, h4Marker);
      const afterBtn = await blockedTab.eval(`(() => ({
        rec: JSON.parse(localStorage.getItem('mr.session')),
        pass: localStorage.getItem('mr.passphrase'),
        resetKey: sessionStorage.getItem('mr.reset_event_cache'),
        deleteEvents: window.__h4DeleteEvents || [],
      }))()`);
      const reqLogsAfter = consoleLines.filter((l) => l.includes("message cache reset as requested")).length;
      const btnDeletedCleanly = afterBtn.deleteEvents.some((e) => e.name === eventCacheDb && !e.stillExists && e.hasCrypto);
      ok("browser-crash-safety: A1-7/L4/L5 Clear keeps #overlay-reset-cache visible; clicking it deletes {store}::event_cache and reloads known room message",
        recordsBeforeBtn > 0 && !!resetPosAfterClear && resetReloaded && syncedAfterBtn &&
        sawMarkerAfterBtn && btnDeletedCleanly &&
        afterBtn.rec?.device === before.rec?.device &&
        afterBtn.rec?.store === store &&
        afterBtn.pass === before.pass &&
        afterBtn.resetKey === null &&
        reqLogsAfter > reqLogsBefore,
        `beforeRecs=${recordsBeforeBtn}, keptAfterClear=${!!resetPosAfterClear}, deleted=${btnDeletedCleanly}, markerAfter=${sawMarkerAfterBtn}`);

      // 3c. H1 + A1-8 + A1-9: Freeze Tab A (`blockedTab`), open Tab B, tap "Use here" -> Tab B
      //     takes over in <5 s WITHOUT unfreezing Tab A, updates mr.session (simulating rotated
      //     tokens); unfreezing Tab A shows "This session moved to another tab" AND leaves Tab B's
      //     mr.session byte-identical!
      const freezeLogsBefore = consoleLines.filter((l) => l.includes("page frozen: paused sync and released worker lock")).length;
      const resumeLogsBefore = consoleLines.filter((l) => l.includes("page resumed: re-acquired worker lock")).length;
      await blockedTab.cmd("Emulation.setFocusEmulationEnabled", { enabled: false });
      tabB = await Page.open("h4-freeze-b", "", 1280, 800, "dark", blockedTab.browserContextId, false);
      // Install a fetch `/sync` AbortSignal spy before Tab B loads so the trap check below
      // observes the live in-flight `/sync` long-poll abort BEFORE `mr.worker` is released.
      await tabB.cmd("Page.addScriptToEvaluateOnNewDocument", {
        source: `(() => {
          const origFetch = window.fetch;
          const st = window.__h4SyncSpy = {
            count: 0,
            activeSignal: null,
            abortAt: -1,
          };
          window.fetch = function(input, init) {
            const url = typeof input === "string" ? input : (input && input.url) || "";
            if (url.includes("/sync")) {
              st.count += 1;
              const sig = (init && init.signal) || (input && input.signal) || null;
              if (sig) {
                st.activeSignal = sig;
                st.abortAt = -1;
                const watchSig = sig;
                watchSig.addEventListener("abort", () => {
                  if (st.activeSignal === watchSig) st.abortAt = performance.now();
                }, { once: true });
              }
            }
            return origFetch.apply(this, arguments);
          };
        })()`,
      });
      await sleep(200);
      await blockedTab.cmd("Page.setWebLifecycleState", { state: "frozen" });
      await sleep(300);
      const freezeLogsAfter = consoleLines.filter((l) => l.includes("page frozen: paused sync and released worker lock")).length;

      await tabB.navigate(sessionUrl);
      const choiceB = await tabB.waitOverlay((o) => o.shown && o.button === "Use here", "Use here on frozen Tab A", 20000);
      const takeStart = Date.now();
      if (choiceB?.button === "Use here") {
        await tabB.clickOverlayButton();
      }
      let overlayHiddenAt = -1;
      for (let i = 0; i < 100; i++) {
        const ov = await tabB.overlay().catch(() => ({ shown: true }));
        if (!ov.shown) {
          overlayHiddenAt = Date.now() - takeStart;
          break;
        }
        await sleep(50);
      }
      const tabBSynced = await tabB.waitFor((t) => isSyncedScreen(t), "Tab B synced while Tab A frozen", 60000) &&
        (await afterLogin(tabB, "bob"));

      // Simulate Tab B saving newly rotated tokens to mr.session and snapshot exact raw string.
      const originalSessionRaw = await tabB.eval("localStorage.getItem('mr.session')");
      const expectedTabBSession = await tabB.eval(`(() => {
        const rec = JSON.parse(localStorage.getItem('mr.session'));
        rec.tokens = Object.assign({}, rec.tokens, { refresh: "tab_b_fresh_refresh_h1" });
        const serialized = JSON.stringify(rec);
        localStorage.setItem('mr.session', serialized);
        return serialized;
      })()`);

      // Unfreeze Tab A: must detect takeover cleanly, show "This session moved to another tab",
      // log NO resume, and leave Tab B's mr.session BYTE-IDENTICAL!
      await blockedTab.cmd("Page.setWebLifecycleState", { state: "active" });
      const tabAStopped = await blockedTab.waitOverlay((o) => o.shown && o.text.includes("this page stopped"),
        "Tab A taken-over overlay after unfreeze", 15000);
      await sleep(500);
      const sessionAfterTabAUnfreeze = await tabB.eval("localStorage.getItem('mr.session')");
      // Restore original mr.session cleanly.
      await tabB.eval(`localStorage.setItem('mr.session', ${JSON.stringify(originalSessionRaw)})`);
      const resumeLogsAfter = consoleLines.filter((l) => l.includes("page resumed: re-acquired worker lock")).length;
      ok("browser-crash-safety: H1/A1-8/A1-9 frozen Tab A releases mr.worker so Tab B takes over in <5 s; unfreezing Tab A stops cleanly with mr.session byte-identical",
        freezeLogsAfter > freezeLogsBefore &&
        choiceB?.button === "Use here" &&
        overlayHiddenAt >= 0 && overlayHiddenAt < 5000 &&
        tabBSynced && !!tabAStopped?.shown &&
        tabAStopped.text.includes("This session moved to another tab") &&
        sessionAfterTabAUnfreeze === expectedTabBSession &&
        resumeLogsAfter === resumeLogsBefore,
        `freezeLog=${freezeLogsAfter - freezeLogsBefore}, takeoverMs=${overlayHiddenAt}, tabBSynced=${tabBSynced}, movedText=${tabAStopped?.text}, sessionByteIdentical=${sessionAfterTabAUnfreeze === expectedTabBSession}, resumeLogs=${resumeLogsAfter - resumeLogsBefore}`);

      // Also verify freeze -> unfreeze WITHOUT takeover cleanly re-acquires mr.worker and resumes sync!
      await tabB.cmd("Emulation.setFocusEmulationEnabled", { enabled: false });
      bgSpacer = await Page.open("h4-freeze-spacer", "about:blank", 1280, 800, "dark", blockedTab.browserContextId, false);
      await sleep(200);
      const freeze2Before = consoleLines.filter((l) => l.includes("page frozen: paused sync and released worker lock")).length;
      const resume2Before = consoleLines.filter((l) => l.includes("page resumed: re-acquired worker lock and resumed sync")).length;
      await tabB.cmd("Page.setWebLifecycleState", { state: "frozen" });
      await sleep(250);
      await tabB.cmd("Page.setWebLifecycleState", { state: "active" });
      let resumedOk = false;
      for (let i = 0; i < 60 && !resumedOk; i++) {
        resumedOk = consoleLines.filter((l) => l.includes("page resumed: re-acquired worker lock and resumed sync")).length > resume2Before;
        if (!resumedOk) await sleep(100);
      }
      const freeze2After = consoleLines.filter((l) => l.includes("page frozen: paused sync and released worker lock")).length;
      const tabBStillRunning = !(await tabB.overlay()).shown;
      ok("browser-crash-safety: A1-9 freeze -> unfreeze without takeover re-acquires mr.worker and resumes sync",
        freeze2After > freeze2Before && resumedOk && tabBStillRunning,
        `freeze=${freeze2After - freeze2Before}, resumed=${resumedOk}, stillRunning=${tabBStillRunning}`);

      // 3d. Synthetic unhandledrejection in a logged-in tab fences and stops the worker:
      //     the active `/sync` AbortSignal must abort BEFORE `mr.worker` releases, and
      //     even a freshly sent room message must trigger zero further `/sync` requests.
      let tabBHasActiveSync = false;
      for (let i = 0; i < 80 && !tabBHasActiveSync; i++) {
        tabBHasActiveSync = await tabB.eval(
          "!!window.__h4SyncSpy?.activeSignal && !window.__h4SyncSpy.activeSignal.aborted",
        );
        if (!tabBHasActiveSync) await sleep(100);
      }
      const m1Res = await tabB.eval(`(async () => {
        const st = window.__h4SyncSpy;
        const locksBefore = (await navigator.locks.query()).held.map((l) => l.name);
        window.dispatchEvent(new PromiseRejectionEvent("unhandledrejection", {
          promise: Promise.resolve(),
          reason: new Error("CANARY_H4_REJ"),
        }));
        let locksFreeAt = -1;
        let abortedAtFree = false;
        let syncsAtFree = -1;
        const t0 = performance.now();
        while (performance.now() - t0 < 5000) {
          const held = (await navigator.locks.query()).held.map((l) => l.name);
          if (!held.includes("mr.page") && !held.includes("mr.worker")) {
            locksFreeAt = performance.now();
            abortedAtFree = !!st.activeSignal && st.activeSignal.aborted;
            syncsAtFree = st.count;
            break;
          }
          await new Promise((r) => setTimeout(r, 10));
        }
        return {
          hadLocksBefore: locksBefore.includes("mr.page") && locksBefore.includes("mr.worker"),
          locksFree: locksFreeAt >= 0,
          abortedAtFree,
          abortedBeforeOrAtFree: abortedAtFree && st.abortAt > 0 && st.abortAt <= locksFreeAt + 15,
          syncsAtFree,
          overlayShown: !document.getElementById('overlay')?.hidden,
          note: localStorage.getItem('mr.crash_note') || '',
        };
      })()`);
      // Send a live room message right after locks free: any still-running worker would
      // wake its long-poll and issue a follow-up `/sync` immediately.
      if (created?.room_id && sessionToken) {
        await fetch(
          `${homeserver}/_matrix/client/v3/rooms/${encodeURIComponent(created.room_id)}/send/m.room.message/h4_after_${Date.now()}`,
          {
            method: "PUT",
            headers: { Authorization: `Bearer ${sessionToken}`, "Content-Type": "application/json" },
            body: JSON.stringify({ msgtype: "m.text", body: "post-trap probe" }),
            signal: AbortSignal.timeout(10000),
          },
        ).catch(() => {});
      }
      await sleep(1000);
      const syncsAfterTrap = await tabB.eval("window.__h4SyncSpy?.count ?? -1");
      ok("browser-crash-safety: unhandledrejection in logged-in tab aborts active /sync before releasing mr.worker and issues zero further /sync",
        tabBHasActiveSync && m1Res.hadLocksBefore && m1Res.locksFree &&
        m1Res.abortedBeforeOrAtFree && syncsAfterTrap === m1Res.syncsAtFree &&
        m1Res.overlayShown &&
        m1Res.note.includes("where: unhandled-rejection\n") &&
        !m1Res.note.includes("CANARY_H4_REJ"),
        JSON.stringify({
          tabBHasActiveSync,
          hadLocksBefore: m1Res.hadLocksBefore,
          locksFree: m1Res.locksFree,
          abortedAtFree: m1Res.abortedAtFree,
          abortedBeforeOrAtFree: m1Res.abortedBeforeOrAtFree,
          syncs: `${m1Res.syncsAtFree}->${syncsAfterTrap}`,
          overlayShown: m1Res.overlayShown,
        }));

      // 3e. Blocked deleteDatabase under an exclusive `mr.idb` lock (an external or older-build
      //     same-origin connection holds `{store}::event_cache` without holding `mr.idb`):
      //     deleteDatabase fires `blocked`, store open hits the 5 s bound cleanly without hanging,
      //     and startup surfaces "Could not open the local stores just now".
      if (bgSpacer) { await bgSpacer.close().catch(() => {}); bgSpacer = null; }
      if (tabB) { await tabB.close().catch(() => {}); tabB = null; }
      if (blockedTab) { await blockedTab.close().catch(() => {}); blockedTab = null; }
      const idbHolder = await Page.open(
        "h4-raw-idb-holder",
        new URL("manifest.webmanifest", sessionUrl).href,
        1280,
        800,
        "dark",
        live.browserContextId,
      );
      const boundedTab = await Page.open("h4-blocked-delete-bound", null, 1280, 800, "dark", live.browserContextId);
      try {
        const heldRawIdb = await idbHolder.eval(`new Promise((resolve) => {
          const req = indexedDB.open(${JSON.stringify(eventCacheDb)});
          req.onsuccess = () => { window.__heldEventCacheDb = req.result; resolve(true); };
          req.onerror = () => resolve(false);
        })`);
        await boundedTab.cmd("Page.addScriptToEvaluateOnNewDocument", {
          source: `(() => {
            sessionStorage.setItem("mr.reset_event_cache", "1");
            window.__h4BlockedDel = { called: false, blocked: false };
            const origDel = IDBFactory.prototype.deleteDatabase;
            IDBFactory.prototype.deleteDatabase = function(name) {
              const req = origDel.call(this, name);
              if (typeof name === "string" && name.endsWith("::event_cache")) {
                window.__h4BlockedDel.called = true;
                req.addEventListener("blocked", () => { window.__h4BlockedDel.blocked = true; });
              }
              return req;
            };
          })()`,
        });
        const boundLogsBefore = consoleLines.filter((l) => l.includes("the local stores did not open in time after a blocked reset")).length;
        const boundStart = Date.now();
        await boundedTab.navigate(sessionUrl);
        const sawBoundedNotice = await boundedTab.waitFor(
          (t) => t.includes("Could not open the local stores just now"),
          "5 s bounded store open notice after blocked deleteDatabase",
          20000,
        );
        const boundElapsed = Date.now() - boundStart;
        const boundScreen = await boundedTab.text();
        const blockedDel = await boundedTab.eval("window.__h4BlockedDel || {}");
        const boundLogsAfter = consoleLines.filter((l) => l.includes("the local stores did not open in time after a blocked reset")).length;
        ok("browser-crash-safety: blocked deleteDatabase under exclusive lock hits the 5 s store-open bound cleanly without hanging",
          heldRawIdb && blockedDel.called === true && blockedDel.blocked === true &&
          sawBoundedNotice && boundElapsed < 20000 &&
          boundLogsAfter > boundLogsBefore &&
          boundScreen.includes("Could not open the local stores just now") &&
          !boundScreen.includes("Message cache was reset"),
          `heldRaw=${heldRawIdb}, del=${JSON.stringify(blockedDel)}, elapsed=${boundElapsed}ms, logs=${boundLogsAfter - boundLogsBefore}`);
      } finally {
        await boundedTab.close().catch(() => {});
        await idbHolder.eval("try { window.__heldEventCacheDb?.close(); } catch (_) {}").catch(() => {});
        await idbHolder.close().catch(() => {});
      }
    } finally {
      if (bgSpacer) await bgSpacer.close().catch(() => {});
      if (tabB) await tabB.close().catch(() => {});
      if (blockedTab) await blockedTab.close().catch(() => {});
      if (sessionToken) {
        await fetch(`${homeserver}/_matrix/client/v3/logout`, {
          method: "POST",
          headers: { Authorization: `Bearer ${sessionToken}`, "Content-Type": "application/json" },
          body: "{}",
          signal: AbortSignal.timeout(10000),
        }).catch(() => {});
      }
      await live.close().catch(() => {});
    }

    // 4. A1-8 + L1 + Nit 5 fallback when navigator.locks is absent:
    //    ONE_TAB warning stays visible, mr.tab_owner writes <16hex>:<ts> heartbeat, Tab B sees
    //    "Use here", stops Tab A cleanly, and exiting Tab B cleans up mr.tab_owner/mr.tab_bus.
    const hideLocksScript = `Object.defineProperty(Navigator.prototype, "locks", { configurable: true, get: () => undefined });`;
    const noLockA = await Page.open("h4-nolocks-a", "", 1280, 800);
    let noLockB = null;
    try {
      await noLockA.cmd("Page.addScriptToEvaluateOnNewDocument", { source: hideLocksScript });
      const fallbackLogsBefore = consoleLines.filter((l) => l.includes("using tab channel fallback")).length;
      await noLockA.navigate(sessionUrl);
      const tabAReady = await noLockA.waitText("Log in to Matrix", 30000);
      const fallbackLogsAfter = consoleLines.filter((l) => l.includes("using tab channel fallback")).length;
      const tabAState = await noLockA.eval(`(() => ({
        barNote: document.getElementById('bar-note')?.textContent || '',
        owner: localStorage.getItem('mr.tab_owner') || '',
      }))()`);

      noLockB = await Page.open("h4-nolocks-b", "", 1280, 800, "dark", noLockA.browserContextId);
      await noLockB.cmd("Page.addScriptToEvaluateOnNewDocument", { source: hideLocksScript });
      await noLockB.navigate(sessionUrl);
      const choice = await noLockB.waitOverlay((o) => o.shown && o.button === "Use here",
        "Use here via BroadcastChannel fallback", 15000);
      if (choice?.button === "Use here") {
        await noLockB.clickOverlayButton();
      }
      const tabAStopped = await noLockA.waitOverlay((o) => o.shown && o.text.includes("this page stopped"),
        "Tab A stopped via BroadcastChannel steal", 15000);
      const tabBReady = await noLockB.waitText("Log in to Matrix", 30000);
      // Nit 5: normal page exit (`pagehide`) removes mr.tab_owner and mr.tab_bus!
      await noLockB.navigate("about:blank");
      await sleep(200);
      const keysAfterExit = await noLockA.eval(`(() => ({
        owner: localStorage.getItem('mr.tab_owner'),
        bus: localStorage.getItem('mr.tab_bus'),
      }))()`);
      ok("browser-crash-safety: A1-8/L1/Nit5 navigator.locks=undefined keeps one-tab warning, heartbeats mr.tab_owner, hands off cleanly, and cleans keys on exit",
        tabAReady && fallbackLogsAfter > fallbackLogsBefore &&
        tabAState.barNote === "Open matrix-rat in one tab only" &&
        /^[0-9a-f]{16}:[0-9]+$/.test(tabAState.owner) &&
        choice?.shown && choice.text.includes("open in another tab or window") &&
        choice.button === "Use here" && !choice.grid &&
        !!tabAStopped?.shown && tabBReady &&
        keysAfterExit.owner === null && keysAfterExit.bus === null,
        `fallbackLogs=${fallbackLogsAfter - fallbackLogsBefore}, barNote=${tabAState.barNote}, owner=${tabAState.owner}, keysAfterExit=${JSON.stringify(keysAfterExit)}`);

      // Fallback heartbeat ownership check: if another tab's entry appears in mr.tab_owner
      // (even a STALE one from a successor tab that was itself suspended), the next heartbeat
      // tick must stop this tab instead of overwriting mr.tab_owner.
      await noLockB.navigate(sessionUrl);
      const tabBReopened = await noLockB.waitText("Log in to Matrix", 30000);
      const rivalOwner = await noLockB.eval(`(() => {
        const val = "deadbeef01234567:" + Math.floor(Date.now() - 60000);
        localStorage.setItem("mr.tab_owner", val);
        return val;
      })()`);
      const tabBStoppedOnRival = await noLockB.waitOverlay(
        (o) => o.shown && o.text.includes("moved to another tab"),
        "fallback owner stops when stale rival heartbeat appears",
        10000,
      );
      const ownerAfterTick = await noLockB.eval("localStorage.getItem('mr.tab_owner')");
      ok("browser-crash-safety: fallback heartbeat stops tab instead of overwriting even a stale rival owner",
        tabBReopened && !!tabBStoppedOnRival?.shown && ownerAfterTick === rivalOwner,
        `stopped=${!!tabBStoppedOnRival?.shown}, ownerPreserved=${ownerAfterTick === rivalOwner}`);
    } finally {
      if (noLockB) await noLockB.close().catch(() => {});
      await noLockA.close().catch(() => {});
    }
  }
}

// --- The console -----------------------------------------------------------------

// The network cut on purpose (section 5): the homeserver's request fails, as it should.
// And the worker SRI-retry check poisons badge-96.png once on purpose so the first install
// fetch rejects on SRI and recovers via one cache:"reload" retry.
// And the opt-in crash-note-panic check triggers one real Wasm panic per tab and asserts
// ONLY the single sanitized location line reaches the console.
const expected = (line) =>
  (line.startsWith("[offline] ") && /ERR_INTERNET_DISCONNECTED|Failed to fetch/i.test(line)) ||
  (line.startsWith("[sri-retry] [worker error] ") &&
    line.includes("/icons/badge-96.png") &&
    /integrity|SRI/i.test(line)) ||
  (only === "crash-note-panic" &&
    (/^\[log\] matrix-rat: stopped by a panic at web\/src\/start\.rs:\d+$/.test(line) ||
     /^\[exception\] Uncaught RuntimeError: unreachable\b/.test(line)));
const cspViolations = consoleLines.filter((line) => line.includes("csp-violation"));
ok("zero securitypolicyviolation events across the entire run",
  cspViolations.length === 0,
  cspViolations.length ? cspViolations.join("; ") : "0 violations");
const bad = consoleLines.filter((line) => !expected(line) && /exception|csp-violation|panic|\[error\]|(?:browser|worker) error/i.test(line));
ok("no exception, CSP violation, panic or error on the console", bad.length === 0);
// A medium the server does not have fails to load, as it should: Continuwuity answers
// 400 (M_UNKNOWN) where Tuwunel says 404, and the app then tries the old unauthenticated
// address, which says 404 (`matrix::media`). Such a room is the shared Test Lounge, where
// a server test leaves a sticker without a file. So a failed download or thumbnail is
// expected only for a medium the server, asked here with an account of its own, says it
// does not have (a 404, or a 400 whose errcode says so: any other 400 is a bad request,
// which stays unexpected); a failed request of one it has stays unexpected. Each request
// of the probe is bounded (10 s); one that runs out answers nothing.
const notThere = (line) => /status of 40[04]\b/.test(line.text);
const mediaAsked = [...new Set(networkLines
  .filter((line) => line.level === "error" && line.media && notThere(line))
  .map((line) => line.media))];
const mediaMissing = new Set();
let mediaUnasked = 0;
if (mediaAsked.length > 0 && sessionUrl) {
  const hs = sessionOrigin;
  const bounded = () => AbortSignal.timeout(10000);
  const asked = mediaAsked.slice(0, 50);
  mediaUnasked = mediaAsked.length - asked.length;
  let probeToken = null;
  try {
    const login = await fetch(`${hs}/_matrix/client/v3/login`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ type: "m.login.password", identifier: { type: "m.id.user", user: "bob" },
        password: "bobpass", initial_device_display_name: "smoke media probe" }),
      signal: bounded(),
    });
    probeToken = login.ok ? (await login.json()).access_token ?? null : null;
    if (probeToken) secret(probeToken);
    for (const medium of probeToken ? asked : []) {
      try {
        const res = await fetch(`${hs}/_matrix/client/v1/media/download/${medium}`,
          { headers: { Authorization: `Bearer ${probeToken}` }, signal: bounded() });
        if (res.status === 400) {
          const err = await res.json().catch(() => null);
          if (err?.errcode === "M_UNKNOWN" || err?.errcode === "M_NOT_FOUND") mediaMissing.add(medium);
        } else {
          await res.arrayBuffer().catch(() => null);
          if (res.status === 404) mediaMissing.add(medium);
        }
      } catch {
        // No answer in time: not taken for missing.
      }
    }
  } catch (e) {
    info("could not ask the server about the media that failed to load");
  } finally {
    if (probeToken) {
      await fetch(`${hs}/_matrix/client/v3/logout`, { method: "POST",
        headers: { Authorization: `Bearer ${probeToken}`, "Content-Type": "application/json" }, body: "{}",
        signal: bounded() })
        .catch(() => {});
    }
  }
}
// The browser's lines of failed requests: only the Matrix API's answers that something
// is not there (the SDK asks for the secret storage's key, which a new account has not;
// a medium the server has not, as above). (And, while the network is cut on purpose, its
// own failures.) Also the question, at each session's start, whether the account's
// server offers push: the test account's server name has no web server behind it
// (refused), or no such file (404).
const pushOfferAsked = (line) =>
  line.path === "/.well-known/matrix/client" && /ERR_CONNECTION_REFUSED|status of 404/.test(line.text);
const unexpected = networkLines.filter((line) => line.level === "error" &&
  !(line.text.includes("status of 404") && line.path.startsWith("/_matrix/client/")) &&
  !(line.media && notThere(line) && mediaMissing.has(line.media)) &&
  !pushOfferAsked(line) &&
  !expectedFailures.some((f) => line.path === f.path && line.text.includes(`status of ${f.status}`)) &&
  !(line.offline && /ERR_INTERNET_DISCONNECTED|Failed to fetch/i.test(line.text)));
ok("failed requests: only the Matrix API's 404s and media the server does not have", unexpected.length === 0,
  `${networkLines.length} line(s) of the browser's, ${unexpected.length} unexpected; ` +
  `${mediaMissing.size} of ${mediaAsked.length} failed media not on the server` +
  (mediaUnasked ? `, ${mediaUnasked} not asked about` : ""));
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
