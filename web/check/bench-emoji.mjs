// Measures the emoji picker of the browser app on its demo (`?demo`: no homeserver, no
// account) in headless Chromium over CDP, at two desktop viewports and a phone one:
//
//   1. opening the composer's picker (Alt-E) and closing it (Esc),
//   2. opening it for a reaction (↑ to the newest message, then r),
//   3. typing a five-letter search into it, letter by letter,
//   4. scrolling its grid (PageDown/PageUp, wheel steps, a burst of wheel steps or a swipe),
//   5. the page's DOM while it is open (nodes, wide cells, JS heap).
//
// Every input is timed in the page: from the event (a capture listener on window) to the
// end of the frame that shows its result (a requestAnimationFrame callback queued after the
// app's, then a MessageChannel task, which runs after style, layout and paint). The parts:
// the app's input handler, the wait for the frame, the app's draw, and the browser's
// rendering. Long tasks, long animation frames and Event Timing entries (to presentation,
// raster included) come with each input. Raster runs off the main thread, after all that:
// Chromium leaves out some Event Timing entries (at 1920x1080 none came for search keys or
// PageDown), so the trace pass reports raster CPU time and when the last raster task ended.
// The CDP metric deltas ("cdp") include the bench's own wait for Event Timing.
//
// Optional passes: a trace per input (main-thread self time by kind, raster time),
// a CPU profile of steps 1-3 at 1920x1080, a CSS A/B of the wide cells (BENCH_EXPERIMENTS),
// and taps on emoji in the phone's window (BENCH_TAPS): from the click to after the paint of
// the frame in which the emoji stands in the message, and of the one in which the tile has
// the outline, on a processor slowed down BENCH_CPU times (4).
//
//   node check/bench-emoji.mjs <page URL> <DevTools port> <label> [out dir]
//   node check/bench-emoji.mjs --compare <results.json>...
//
// Environment: BENCH_RUNS (10), BENCH_VIEWPORTS (d1920,d1366,p412), BENCH_TRACE=1,
// BENCH_PROFILE=1, BENCH_EXPERIMENTS=1, BENCH_TAPS=1 (alone with BENCH_VIEWPORTS=).

import { readFileSync, writeFileSync } from "node:fs";

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function stats(values) {
  const arr = values.filter((v) => typeof v === "number" && Number.isFinite(v));
  if (!arr.length) return { n: 0, p50: null, p95: null, max: null, mean: null };
  const s = [...arr].sort((a, b) => a - b);
  const pick = (q) => s[Math.min(s.length - 1, Math.round(q * (s.length - 1)))];
  const sum = s.reduce((a, b) => a + b, 0);
  return {
    n: s.length,
    p50: +pick(0.5).toFixed(1),
    p95: +pick(0.95).toFixed(1),
    max: +s[s.length - 1].toFixed(1),
    mean: +(sum / s.length).toFixed(1),
  };
}

function tapLine(name, t) {
  const f = (v) => (v.n ? `${v.p50}/${v.p95}/${v.max} ms (n=${v.n})` : "never");
  return (
    `Taps ${name} (phone, processor slowed ${t.cpu}x), median/p95/max: in the message ${f(t.message)}, ` +
    `outline on the tile ${f(t.outline)}, processor time of the main thread per tap ${f(t.task)}, of it script ${f(t.script)}, ` +
    `style ${f(t.style)}, layout ${f(t.layout)}; taps not shown in the message: ${t.missed}`
  );
}

// --- Comparing result files ----------------------------------------------------------

if (process.argv[2] === "--compare") {
  const files = process.argv.slice(3);
  const all = files.map((f) => JSON.parse(readFileSync(f, "utf8")));
  const steps = [
    ["openComposerCold", "open composer picker (first, cold)"],
    ["openComposer", "open composer picker (warm)"],
    ["closeComposer", "close picker (Esc)"],
    ["openReaction", "open reaction picker"],
    ["typing", "search keystroke (all 5)"],
    ["typing1", "search keystroke 1 ('s')"],
    ["pageDownCold", "PageDown (first pass)"],
    ["pageDownWarm", "PageDown/Up (later passes)"],
    ["wheel", "wheel step"],
  ];
  const fmt = (v) => (v === null || v === undefined ? "-" : String(v));
  console.log("| build | viewport | step | n | median ms | p95 ms | max ms | long tasks (count/max ms) | handler / draw / render ms (median) | Event Timing median ms |");
  console.log("|---|---|---|---|---|---|---|---|---|---|");
  for (const r of all) {
    for (const [vk, vp] of Object.entries(r.viewports)) {
      for (const [key, name] of steps) {
        const s = vp.summary?.[key];
        if (!s || !s.total.n) continue;
        console.log(
          `| ${r.label} | ${vp.viewport.name} | ${name} | ${s.total.n} | ${fmt(s.total.p50)} | ${fmt(s.total.p95)} | ${fmt(s.total.max)} | ` +
            `${s.longTasks.count}/${fmt(s.longTasks.max)} | ${fmt(s.handler.p50)} / ${fmt(s.draw.p50)} / ${fmt(s.render.p50)} | ${fmt(s.eventTiming.p50)} |`
        );
      }
    }
  }
  console.log("\n| build | viewport | grid cols x rows | .mr-wide cells open / closed | grid spans | DOM nodes open / closed | JS heap MB open | burst: interval p50/p95/max ms, busy p50/p95 ms, changed frames, >20 ms | colour emoji |");
  console.log("|---|---|---|---|---|---|---|---|---|");
  for (const r of all) {
    for (const vp of Object.values(r.viewports)) {
      const d = vp.dom;
      const b = vp.summary?.burst;
      const bb = vp.summary?.burstBusy;
      const bf = vp.summary?.burstFrames;
      console.log(
        `| ${r.label} | ${vp.viewport.name} | ${vp.grid.columns}x${vp.grid.rows} | ${d.open.wide} / ${d.closed.wide} | ${d.open.spans} | ` +
          `${d.open.nodes} / ${d.closed.nodes} | ${(d.open.heapUsed / 1048576).toFixed(1)} | ` +
          `${b ? `${fmt(b.p50)}/${fmt(b.p95)}/${fmt(b.max)}, ${fmt(bb?.p50)}/${fmt(bb?.p95)}, ${bf?.changed}, ${bf?.over20ms}` : "-"} | ${vp.colorEmoji} |`
      );
    }
  }
  for (const r of all) {
    for (const [vk, t] of Object.entries(r.traces ?? {})) {
      console.log(`\nTrace ${r.label} ${vk}: median ms per input (main-thread self time by kind; raster on tile workers)`);
      console.log("| step | n | handler | draw (rAF) | style | layout | paint | gc | other | main total | raster CPU | input to raster done |");
      console.log("|---|---|---|---|---|---|---|---|---|---|---|---|");
      for (const [step, s] of Object.entries(t ?? {})) {
        console.log(
          `| ${step} | ${s.n} | ${s.handler} | ${s.draw} | ${s.style} | ${s.layout} | ${s.paint} | ${s.gc} | ${s.other} | ${s.main} | ${s.raster} | ${s.rasterDone} |`
        );
      }
    }
    if (r.profile) {
      console.log(`\nCPU profile ${r.label} (${r.profile.viewport}, sampled ${r.profile.totalMs} ms busy):`);
      for (const f of r.profile.top) console.log(`  ${f.ms.toFixed(1)} ms  ${f.pct.toFixed(1)}%  ${f.name}`);
      console.log(`  by kind: ${JSON.stringify(r.profile.kinds)}`);
    }
    if (r.taps) console.log(`\n${tapLine(r.label, r.taps)}`);
    for (const [name, e] of Object.entries(r.experiments ?? {})) {
      console.log(`\nExperiment ${r.label} ${name}: ${JSON.stringify(e)}`);
    }
  }
  process.exit(0);
}

// --- Running ---------------------------------------------------------------------------

const [pageUrl, debugPort, label, outDir] = process.argv.slice(2);
if (!pageUrl || !debugPort || !label) {
  console.error("usage: node check/bench-emoji.mjs <page URL> <DevTools port> <label> [out dir]");
  process.exit(2);
}
const DEBUG = `http://127.0.0.1:${debugPort}`;
const RUNS = Math.max(3, Number(process.env.BENCH_RUNS || 10));
const VIEWPORT_KEYS = (process.env.BENCH_VIEWPORTS ?? "d1920,d1366,p412").split(",").filter(Boolean);
const TRACE = process.env.BENCH_TRACE === "1";
const PROFILE = process.env.BENCH_PROFILE === "1";
const EXPERIMENTS = process.env.BENCH_EXPERIMENTS === "1";
const TAPS = process.env.BENCH_TAPS === "1";
const CPU = Math.max(1, Number(process.env.BENCH_CPU || 4));
// How long to wait for an input's Event Timing entry (it comes after presentation).
const ET_WAIT = Number(process.env.BENCH_ET_WAIT || 700);
const GRID = "document.getElementById('term_ratzilla_grid')";
const QUERY = "smile";
const ALT = 1;

const VIEWPORTS = {
  d1920: { name: "desktop 1920x1080", width: 1920, height: 1080, dpr: 1, touch: false },
  d1366: { name: "desktop 1366x768", width: 1366, height: 768, dpr: 1, touch: false },
  p412: { name: "phone 412x915", width: 412, height: 915, dpr: 2.625, touch: true },
};

setTimeout(() => {
  console.error("FAIL  bench-emoji timed out after 25 minutes");
  process.exit(1);
}, 25 * 60 * 1000).unref();

const version = await (await fetch(`${DEBUG}/json/version`)).json();
const ws = new WebSocket(version.webSocketDebuggerUrl);
await new Promise((resolve, reject) => {
  ws.onopen = resolve;
  ws.onerror = reject;
});

let nextId = 1;
const pending = new Map();
const errors = [];
const listeners = new Set();
ws.onmessage = (message) => {
  const data = JSON.parse(message.data);
  if (data.id && pending.has(data.id)) {
    const { resolve, reject } = pending.get(data.id);
    pending.delete(data.id);
    data.error ? reject(new Error(data.error.message)) : resolve(data.result);
    return;
  }
  if (data.method === "Runtime.exceptionThrown") {
    errors.push(`[exception] ${data.params.exceptionDetails.text}`);
  }
  for (const listener of listeners) listener(data);
};
function send(method, params = {}, sessionId) {
  const id = nextId++;
  ws.send(JSON.stringify({ id, method, params, sessionId }));
  return new Promise((resolve, reject) => pending.set(id, { resolve, reject }));
}

// Installed before the app's own script: times every armed input to the frame that shows
// its result, and keeps long tasks, long animation frames and Event Timing entries.
const INSTRUMENT = `(() => {
  const B = window.__mrBench = { armed: null, longtasks: [], loaf: [], events: [] };
  for (const kind of ["keydown", "wheel"]) {
    window.addEventListener(kind, (e) => {
      const a = B.armed;
      if (!a || a.kind !== kind || a.tIn !== undefined) return;
      a.tIn = performance.now();
      a.stamp = e.timeStamp;
      if (a.mark) performance.mark(a.mark);
      // Queued before the app asks for its frame: runs first in that frame.
      requestAnimationFrame(() => { if (a.tFrame === undefined) a.tFrame = performance.now(); });
    }, { capture: true, passive: true });
    window.addEventListener(kind, () => {
      const a = B.armed;
      if (!a || a.kind !== kind || a.tIn === undefined || a.tHandled !== undefined) return;
      a.tHandled = performance.now();
      a.frames = 0;
      const frame = () => requestAnimationFrame(() => {
        // Queued after the app asked for its frame: runs after its draw.
        const tRaf = performance.now();
        const channel = new MessageChannel();
        channel.port1.onmessage = () => {
          const tPaint = performance.now();
          a.frames += 1;
          if (a.tRaf === undefined) { a.tRaf = tRaf; a.tPaint = tPaint; }
          const grid = document.getElementById("term_ratzilla_grid");
          const ok = !a.marker || (!!grid && grid.textContent.includes(a.marker)) === !a.gone;
          if (ok || a.frames >= 12) {
            a.ok = ok;
            a.tRafOk = tRaf;
            a.tPaintOk = tPaint;
            a.done = true;
            a.resolve();
          } else {
            frame();
          }
        };
        channel.port2.postMessage(0);
      });
      frame();
    }, { passive: true });
  }
  const observe = (type, sink, extra) => {
    try {
      new PerformanceObserver((list) => { for (const e of list.getEntries()) sink(e); })
        .observe(Object.assign({ type, buffered: true }, extra || {}));
    } catch (_) {}
  };
  observe("longtask", (e) => B.longtasks.push({ start: e.startTime, dur: e.duration }));
  observe("long-animation-frame", (e) => B.loaf.push({
    start: e.startTime, dur: e.duration, renderStart: e.renderStart,
    styleAndLayoutStart: e.styleAndLayoutStart, blocking: e.blockingDuration,
    scripts: (e.scripts || []).map((s) => ({ invoker: s.invoker, type: s.invokerType,
      dur: s.duration, forced: s.forcedStyleAndLayoutDuration })),
  }));
  observe("event", (e) => B.events.push({ name: e.name, start: e.startTime, dur: e.duration,
    pStart: e.processingStart, pEnd: e.processingEnd }), { durationThreshold: 16 });
})();`;

class BenchPage {
  static async open(vp, { bypassCsp = false, css = null, threadTime = false } = {}) {
    const { browserContextId } = await send("Target.createBrowserContext");
    const { targetId } = await send("Target.createTarget", {
      url: "about:blank",
      browserContextId,
      newWindow: true,
    });
    const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
    const page = new BenchPage(sessionId, browserContextId, vp);
    await page.cmd("Runtime.enable");
    await page.cmd("Page.enable");
    await page.cmd("Performance.enable", threadTime ? { timeDomain: "threadTicks" } : {});
    await page.cmd("Emulation.setFocusEmulationEnabled", { enabled: true });
    if (vp.touch) {
      await page.cmd("Emulation.setTouchEmulationEnabled", {
        enabled: true,
        configuration: "mobile",
        maxTouchPoints: 5,
      });
    }
    await page.cmd("Emulation.setDeviceMetricsOverride", {
      width: vp.width,
      height: vp.height,
      deviceScaleFactor: vp.dpr,
      mobile: vp.touch,
    });
    if (bypassCsp) await page.cmd("Page.setBypassCSP", { enabled: true });
    await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: INSTRUMENT });
    await page.cmd("Page.navigate", { url: new URL("?demo", pageUrl).href });
    let drawn = false;
    for (let i = 0; i < 300 && !drawn; i++) {
      await sleep(100);
      drawn = await page
        .eval(`(() => { const g = ${GRID}; return !!g && /Rooms|📎/.test(g.textContent); })()`)
        .catch(() => false);
    }
    if (!drawn) throw new Error(`the demo was not drawn at ${vp.name}`);
    await page.eval("document.fonts.ready.then(() => true)");
    if (css) {
      await page.eval(`(() => { const s = document.createElement("style");
        s.textContent = ${JSON.stringify(css)}; document.head.appendChild(s); return true; })()`);
    }
    // Let the demo settle (first frames, font metrics, the unread count).
    await sleep(1500);
    return page;
  }
  constructor(sessionId, browserContextId, vp) {
    this.sessionId = sessionId;
    this.browserContextId = browserContextId;
    this.vp = vp;
  }
  cmd(method, params = {}) {
    return send(method, params, this.sessionId);
  }
  async eval(expression) {
    const r = await this.cmd("Runtime.evaluate", {
      expression,
      returnByValue: true,
      awaitPromise: true,
    });
    if (r.exceptionDetails) {
      throw new Error(`evaluate failed: ${r.exceptionDetails.text} ${r.exceptionDetails.exception?.description ?? ""}`);
    }
    return r.result.value;
  }
  async key(key, code, keyCode, modifiers = 0, text = "") {
    const common = { key, code, windowsVirtualKeyCode: keyCode, nativeVirtualKeyCode: keyCode, modifiers };
    await this.cmd("Input.dispatchKeyEvent", { type: text ? "keyDown" : "rawKeyDown", text, ...common });
    await this.cmd("Input.dispatchKeyEvent", { type: "keyUp", ...common });
  }
  letter(ch) {
    const upper = ch.toUpperCase();
    return this.key(ch, `Key${upper}`, upper.charCodeAt(0), 0, ch);
  }
  wheel(x, y, deltaY) {
    return this.cmd("Input.dispatchMouseEvent", { type: "mouseWheel", x, y, deltaX: 0, deltaY });
  }
  text() {
    return this.eval(`(() => { const g = ${GRID}; return g ? g.textContent : ""; })()`);
  }
  async waitText(predicate, timeout = 5000) {
    const end = Date.now() + timeout;
    while (Date.now() < end) {
      if (predicate(await this.text())) return true;
      await sleep(50);
    }
    return false;
  }
  // Where a text is on the grid (the centre of its first cell) and the cell size.
  find(needle) {
    return this.eval(`(() => { const g = ${GRID}; if (!g) return null;
      for (const row of g.children) { const cells = [...row.children];
        const line = cells.map((s) => s.textContent || " ").join("");
        const i = line.indexOf(${JSON.stringify(needle)});
        if (i >= 0) { const r = cells[i].getBoundingClientRect();
          return { x: r.left + r.width / 2, y: r.top + r.height / 2, w: r.width, h: r.height }; } }
      return null; })()`);
  }
  gridSize() {
    return this.eval(`(() => { const g = ${GRID}; const row = g?.firstElementChild;
      return { rows: g ? g.children.length : 0, columns: row ? row.children.length : 0 }; })()`);
  }
  // Whether the system's emoji font draws in colour here (else the glyphs are monochrome
  // or boxes, which paint differently).
  colorEmoji() {
    return this.eval(`(() => { const c = document.createElement("canvas"); c.width = 40; c.height = 40;
      const x = c.getContext("2d"); x.font = "32px sans-serif"; x.textBaseline = "top"; x.fillText("😀", 2, 2);
      const d = x.getImageData(0, 0, 40, 40).data; let coloured = 0;
      for (let i = 0; i < d.length; i += 4) { if (d[i + 3] > 0 && (Math.abs(d[i] - d[i + 1]) > 30 || Math.abs(d[i + 1] - d[i + 2]) > 30)) coloured++; }
      return coloured > 20; })()`);
  }
  async domCounts() {
    const counts = await this.eval(`(() => { const g = ${GRID};
      return { nodes: document.getElementsByTagName("*").length,
        spans: g ? g.querySelectorAll("span").length : 0,
        wide: g ? g.querySelectorAll(".mr-wide").length : 0,
        wideTail: g ? g.querySelectorAll(".mr-wide-tail").length : 0 }; })()`);
    const heap = await this.cmd("Runtime.getHeapUsage");
    const { metrics } = await this.cmd("Performance.getMetrics");
    const m = Object.fromEntries(metrics.map((x) => [x.name, x.value]));
    return {
      ...counts,
      heapUsed: heap.usedSize,
      heapTotal: heap.totalSize,
      layoutObjects: m.LayoutObjects,
      cdpNodes: m.Nodes,
    };
  }
  async metrics() {
    const { metrics } = await this.cmd("Performance.getMetrics");
    return Object.fromEntries(metrics.map((x) => [x.name, x.value]));
  }
  // Arms the page for one input, sends it, and waits for the frame that shows its result.
  async measure(kind, dispatch, { marker = null, gone = false, mark: given = null, settle = 120 } = {}) {
    // In a traced pass every input is marked, so each one's window ends at the next.
    this.marks = (this.marks ?? 0) + 1;
    const mark = given ?? (this.autoMark ? `mrb:auto:${this.marks}` : null);
    await this.eval(`(() => { const a = { kind: ${JSON.stringify(kind)}, marker: ${JSON.stringify(marker)},
      gone: ${gone}, mark: ${JSON.stringify(mark)} };
      a.promise = new Promise((r) => { a.resolve = r; });
      window.__mrBench.armed = a; return true; })()`);
    const before = await this.metrics();
    await dispatch();
    const a = await this.eval(`(() => { const a = window.__mrBench.armed;
      return Promise.race([a.promise, new Promise((r) => setTimeout(r, 5000))]).then(() => {
        const { promise, resolve, ...plain } = a; return plain; }); })()`);
    // Event Timing entries (16 ms and longer) arrive after presentation, which waits for
    // raster: wait for this input's entry (or BENCH_ET_WAIT ms), then the settle time.
    await this.eval(`new Promise((resolve) => { const B = window.__mrBench; const a = B.armed; const t0 = performance.now();
      const check = () => {
        const found = B.events.some((e) => Math.abs(e.start - (a.stamp ?? -1e9)) < 1.5 && e.name === a.kind);
        if (found || a.stamp === undefined || performance.now() - t0 > ${ET_WAIT}) resolve(true); else setTimeout(check, 10);
      };
      check(); })`);
    await sleep(settle);
    const after = await this.metrics();
    const extra = await this.eval(`(() => { const B = window.__mrBench; const a = B.armed;
      const from = (a.tIn ?? 0) - 1, to = (a.tPaintOk ?? a.tIn ?? 0) + 1;
      const lt = B.longtasks.filter((t) => t.start + t.dur >= from && t.start <= to);
      const lf = B.loaf.filter((f) => f.start + f.dur >= from && f.start <= to);
      const ev = B.events.filter((e) => Math.abs(e.start - (a.stamp ?? -1e9)) < 1.5 && e.name === a.kind);
      B.armed = null;
      return { lt, lf, ev }; })()`);
    const ms = (k) => (after[k] - before[k]) * 1000;
    const r = {
      ok: a.ok === true,
      frames: a.frames ?? 0,
      total: a.tPaintOk !== undefined ? a.tPaintOk - a.tIn : null,
      firstFrame: a.tPaint !== undefined ? a.tPaint - a.tIn : null,
      handler: a.tHandled !== undefined ? a.tHandled - a.tIn : null,
      wait: a.tFrame !== undefined && a.tHandled !== undefined ? Math.max(0, a.tFrame - a.tHandled) : null,
      draw: a.tFrame !== undefined && a.tRaf !== undefined ? a.tRaf - a.tFrame : null,
      render: a.tRaf !== undefined ? a.tPaint - a.tRaf : null,
      eventTiming: extra.ev.length ? Math.max(...extra.ev.map((e) => e.dur)) : null,
      longTasks: extra.lt.map((t) => +t.dur.toFixed(1)),
      loaf: extra.lf.map((f) => ({
        dur: +f.dur.toFixed(1),
        beforeRender: +(f.renderStart - f.start).toFixed(1),
        rafToStyle: +(f.styleAndLayoutStart - f.renderStart).toFixed(1),
        styleLayoutPaint: +(f.start + f.dur - f.styleAndLayoutStart).toFixed(1),
        scripts: f.scripts.map((s) => `${s.type}:${s.invoker}=${Math.round(s.dur)}ms(forced ${Math.round(s.forced)})`),
      })),
      cdp: {
        task: +ms("TaskDuration").toFixed(1),
        script: +ms("ScriptDuration").toFixed(1),
        style: +ms("RecalcStyleDuration").toFixed(1),
        layout: +ms("LayoutDuration").toFixed(1),
        styleCount: after.RecalcStyleCount - before.RecalcStyleCount,
        layoutCount: after.LayoutCount - before.LayoutCount,
      },
    };
    if (!r.ok) errors.push(`${this.vp.name}: ${kind} ${marker ?? ""} not shown within ${r.frames} frames`);
    return r;
  }
  async screenshot(file) {
    if (!outDir) return;
    const { data } = await this.cmd("Page.captureScreenshot", { format: "png" });
    writeFileSync(`${outDir}/${file}`, Buffer.from(data, "base64"));
  }
  async close() {
    await send("Target.disposeBrowserContext", { browserContextId: this.browserContextId });
  }
}

const OPEN = { marker: "Enter insert" };
const REACT = { marker: "Enter react" };

async function openComposerPicker(page, opts = {}) {
  return page.measure("keydown", () => page.key("e", "KeyE", 69, ALT), { ...OPEN, ...opts });
}
async function closePicker(page, marker, opts = {}) {
  return page.measure("keydown", () => page.key("Escape", "Escape", 27), { marker, gone: true, ...opts });
}
async function typeQuery(page, out, opts = {}) {
  for (let k = 0; k < QUERY.length; k++) {
    const r = await page.measure("keydown", () => page.letter(QUERY[k]), {
      marker: `⌕ ${QUERY.slice(0, k + 1)}`,
      ...opts,
      mark: opts.mark ? `${opts.mark}-${k + 1}` : null,
    });
    out.push({ ...r, position: k + 1 });
  }
}

// Times continuous scrolling while inputs arrive every ~16 ms and after: per frame, the
// interval to the previous one and the main thread's busy time from the start of the frame
// (a callback queued before the app's draw) to after paint; frames whose grid text changed
// are told apart (a MutationObserver on text and children, not on styles, to stay light).
async function burst(page, inputs, tail = 400) {
  await page.eval(`(() => { const B = window.__mrBench; B.frames = []; B.rafOn = true; B.mut = 0;
    const g = document.getElementById("term_ratzilla_grid");
    if (B.obs) B.obs.disconnect();
    B.obs = new MutationObserver((list) => { B.mut += list.length; });
    if (g) B.obs.observe(g, { subtree: true, childList: true, characterData: true });
    const tick = (t) => {
      const start = performance.now(); const mutBefore = B.mut;
      const channel = new MessageChannel();
      channel.port1.onmessage = () => { B.frames.push({ t, busy: performance.now() - start, changed: B.mut !== mutBefore }); };
      channel.port2.postMessage(0);
      if (B.rafOn) requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick); return true; })()`);
  const t0 = await page.eval("performance.now()");
  for (const input of inputs) {
    await input();
    await sleep(16);
  }
  await sleep(tail);
  const out = await page.eval(`(() => { const B = window.__mrBench; B.rafOn = false; B.obs.disconnect();
    const lt = B.longtasks.filter((t) => t.start >= ${t0}).map((t) => t.dur);
    return { frames: B.frames, lt }; })()`);
  const intervals = [];
  for (let i = 1; i < out.frames.length; i++) intervals.push(out.frames[i].t - out.frames[i - 1].t);
  const changed = out.frames.filter((f) => f.changed);
  return {
    intervals,
    busy: changed.map((f) => f.busy),
    changedFrames: changed.length,
    frames: out.frames.length,
    longFrames: intervals.filter((d) => d > 20).length,
    longTasks: out.lt,
  };
}

function summarize(runs) {
  const all = (k) => runs.map((r) => r[k]);
  const lts = runs.flatMap((r) => r.longTasks);
  return {
    ok: runs.every((r) => r.ok),
    total: stats(all("total")),
    firstFrame: stats(all("firstFrame")),
    handler: stats(all("handler")),
    wait: stats(all("wait")),
    draw: stats(all("draw")),
    render: stats(all("render")),
    eventTiming: stats(all("eventTiming")),
    frames: stats(all("frames")),
    longTasks: { count: lts.length, perRun: +(lts.length / Math.max(1, runs.length)).toFixed(2), max: lts.length ? Math.max(...lts) : null },
    cdp: {
      task: stats(runs.map((r) => r.cdp.task)),
      script: stats(runs.map((r) => r.cdp.script)),
      style: stats(runs.map((r) => r.cdp.style)),
      layout: stats(runs.map((r) => r.cdp.layout)),
    },
  };
}

function line(name, s) {
  const f = (x) => (x === null ? "-" : x);
  return (
    `  ${name.padEnd(28)} n=${String(s.total.n).padStart(2)} median ${f(s.total.p50)} ms, p95 ${f(s.total.p95)}, max ${f(s.total.max)}` +
    ` | handler ${f(s.handler.p50)} draw ${f(s.draw.p50)} render ${f(s.render.p50)} (wait ${f(s.wait.p50)})` +
    ` | ET ${f(s.eventTiming.p50)} | LT ${s.longTasks.count} (max ${f(s.longTasks.max)})` +
    ` | cdp script ${f(s.cdp.script.p50)} style ${f(s.cdp.style.p50)} layout ${f(s.cdp.layout.p50)} task ${f(s.cdp.task.p50)}` +
    (s.ok ? "" : "  [NOT ALL SHOWN]")
  );
}

// A point inside the picker's grid, a few rows under its search line.
async function gridPoint(page) {
  const at = await page.find("type to search");
  if (!at) return null;
  return { x: at.x + at.w * 6, y: at.y + at.h * (page.vp.touch ? 6 : 5), h: at.h };
}

async function benchViewport(key) {
  const vp = VIEWPORTS[key];
  console.log(`\n=== ${label}: ${vp.name} (DPR ${vp.dpr}${vp.touch ? ", touch" : ""}) ===`);
  const page = await BenchPage.open(vp);
  const result = {
    viewport: vp,
    grid: await page.gridSize(),
    colorEmoji: await page.colorEmoji(),
    dom: {},
    runs: {},
    summary: {},
  };
  await page.screenshot(`${label}-${key}-0-demo.png`);
  result.dom.closed = await page.domCounts();

  // 1. The composer's picker, opened and closed RUNS times; the first is cold.
  const open = [];
  const close = [];
  for (let i = 0; i < RUNS; i++) {
    open.push(await openComposerPicker(page));
    if (i === 0) {
      result.dom.open = await page.domCounts();
      await page.screenshot(`${label}-${key}-1-picker.png`);
    }
    close.push(await closePicker(page, OPEN.marker));
    await sleep(80);
  }
  result.runs.openComposer = open;
  result.runs.closeComposer = close;

  // 2. The reaction picker on the newest message.
  await page.key("ArrowUp", "ArrowUp", 38);
  await sleep(250);
  const react = [];
  for (let i = 0; i < RUNS; i++) {
    react.push(await page.measure("keydown", () => page.letter("r"), REACT));
    if (i === 0) await page.screenshot(`${label}-${key}-2-react.png`);
    if (!react.at(-1).ok) break;
    await closePicker(page, REACT.marker);
    await sleep(80);
  }
  result.runs.openReaction = react;
  // Back to the composer (one Esc: a second one would close the chat).
  await page.key("Escape", "Escape", 27);
  await sleep(250);

  // 3. A five-letter search, letter by letter, in a fresh picker each pass.
  const typing = [];
  const passes = Math.max(3, Math.ceil(RUNS / 2));
  for (let pass = 0; pass < passes; pass++) {
    const opened = await openComposerPicker(page);
    if (!opened.ok) break;
    const keys = [];
    await typeQuery(page, keys);
    typing.push(...keys.map((r) => ({ ...r, pass })));
    if (pass === 0) {
      result.dom.searched = await page.domCounts();
      await page.screenshot(`${label}-${key}-3-search.png`);
    }
    await closePicker(page, OPEN.marker);
    await sleep(80);
  }
  result.runs.typing = typing;

  // 4. Scrolling the grid: PageDown/PageUp, wheel steps (desktop) or a swipe (phone),
  //    and a burst; the first pass brings emoji not drawn yet into view.
  const pageKeys = [];
  const wheels = [];
  const bursts = [];
  for (let pass = 0; pass < 3; pass++) {
    const opened = await openComposerPicker(page);
    if (!opened.ok) break;
    for (const [k, code, kc] of [["PageDown", "PageDown", 34], ["PageUp", "PageUp", 33]]) {
      for (let i = 0; i < 6; i++) {
        const before = await page.text();
        const r = await page.measure("keydown", () => page.key(k, code, kc));
        r.moved = (await page.text()) !== before;
        pageKeys.push({ ...r, pass, key: k });
      }
    }
    const at = await gridPoint(page);
    if (at && !vp.touch) {
      for (const dy of [120, 120, 120, 120, 120, 120, -120, -120, -120, -120, -120, -120]) {
        const before = await page.text();
        const r = await page.measure("wheel", () => page.wheel(at.x, at.y, dy));
        r.moved = (await page.text()) !== before;
        wheels.push({ ...r, pass });
      }
      const inputs = [];
      for (let i = 0; i < 30; i++) inputs.push(() => page.wheel(at.x, at.y, i < 15 ? 120 : -120));
      bursts.push(await burst(page, inputs));
    } else if (at) {
      // A swipe up over the grid and back down, a touch point every ~16 ms.
      const id = 7;
      const steps = 12;
      const inputs = [() => page.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x: at.x, y: at.y + at.h * 8, id }] })];
      for (let i = 1; i <= steps; i++) {
        const y = at.y + at.h * 8 - (at.h * 8 * i) / steps;
        inputs.push(() => page.cmd("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: [{ x: at.x, y, id }] }));
      }
      inputs.push(() => page.cmd("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] }));
      bursts.push(await burst(page, inputs, 800));
    }
    await closePicker(page, OPEN.marker);
    await sleep(80);
  }
  result.runs.pageKeys = pageKeys;
  result.runs.wheel = wheels;
  result.runs.bursts = bursts.map((b) => ({
    frames: b.frames,
    changedFrames: b.changedFrames,
    longFrames: b.longFrames,
    intervals: stats(b.intervals),
    busy: stats(b.busy),
    longTasks: b.longTasks,
  }));

  const s = result.summary;
  s.openComposerCold = summarize(open.slice(0, 1));
  s.openComposer = summarize(open.slice(1));
  s.closeComposer = summarize(close.slice(1));
  s.openReaction = summarize(react);
  s.typing = summarize(typing);
  for (let k = 1; k <= QUERY.length; k++) s[`typing${k}`] = summarize(typing.filter((r) => r.position === k));
  // Only the presses that moved the grid: at its end a press changes nothing.
  s.pageDownCold = summarize(pageKeys.filter((r) => r.moved && r.pass === 0 && r.key === "PageDown"));
  s.pageDownWarm = summarize(pageKeys.filter((r) => r.moved && r.pass > 0));
  s.wheel = summarize(wheels.filter((r) => r.moved));
  s.burst = stats(bursts.flatMap((b) => b.intervals));
  s.burstBusy = stats(bursts.flatMap((b) => b.busy));
  s.burstFrames = {
    frames: bursts.reduce((a, b) => a + b.frames, 0),
    changed: bursts.reduce((a, b) => a + b.changedFrames, 0),
    over20ms: bursts.reduce((a, b) => a + b.longFrames, 0),
  };
  s.burstLongTasks = bursts.flatMap((b) => b.longTasks);
  s.pageKeysMoved = `${pageKeys.filter((r) => r.moved).length}/${pageKeys.length}`;
  s.wheelMoved = `${wheels.filter((r) => r.moved).length}/${wheels.length}`;

  console.log(`  grid ${result.grid.columns}x${result.grid.rows}, colour emoji: ${result.colorEmoji}`);
  console.log(`  DOM closed: ${JSON.stringify(result.dom.closed)}`);
  console.log(`  DOM open:   ${JSON.stringify(result.dom.open)}`);
  console.log(`  DOM search: ${JSON.stringify(result.dom.searched)}`);
  for (const [k, name] of [
    ["openComposerCold", "open composer (cold)"],
    ["openComposer", "open composer (warm)"],
    ["closeComposer", "close (Esc)"],
    ["openReaction", "open reaction"],
    ["typing", "search keystroke"],
    ["typing1", "  letter 1"],
    ["typing2", "  letter 2"],
    ["typing3", "  letter 3"],
    ["typing4", "  letter 4"],
    ["typing5", "  letter 5"],
    ["pageDownCold", "PageDown (first pass)"],
    ["pageDownWarm", "PageDown/Up (warm)"],
    ["wheel", "wheel step"],
  ]) {
    if (s[k].total.n) console.log(line(name, s[k]));
  }
  console.log(
    `  ${vp.touch ? "swipe" : "wheel burst"}: frame interval median ${s.burst.p50} ms, p95 ${s.burst.p95}, max ${s.burst.max}; ` +
      `busy per changed frame median ${s.burstBusy.p50} ms, p95 ${s.burstBusy.p95}, max ${s.burstBusy.max}; ` +
      `frames ${s.burstFrames.frames}, changed ${s.burstFrames.changed}, intervals over 20 ms ${s.burstFrames.over20ms}; ` +
      `long tasks ${s.burstLongTasks.length}; moved keys ${s.pageKeysMoved}, wheel ${s.wheelMoved}`
  );
  const coldLoaf = open[0]?.loaf ?? [];
  if (coldLoaf.length) console.log(`  cold open long frames: ${JSON.stringify(coldLoaf)}`);
  const typeLoaf = typing.find((r) => r.loaf.length)?.loaf;
  if (typeLoaf) console.log(`  a search keystroke's long frame: ${JSON.stringify(typeLoaf)}`);
  await page.close();
  return result;
}

// --- Trace: main-thread self time by kind and raster time per input ------------------

const RENDER_KIND = {
  UpdateLayoutTree: "style",
  RecalculateStyles: "style",
  ParseAuthorStyleSheet: "style",
  Layout: "layout",
  PrePaint: "paint",
  Paint: "paint",
  PaintImage: "paint",
  Layerize: "paint",
  UpdateLayer: "paint",
  UpdateLayerTree: "paint",
  CompositeLayers: "paint",
  Commit: "paint",
  MinorGC: "gc",
  MajorGC: "gc",
  "V8.GC_SCAVENGER": "gc",
  "V8.GC_MARK_COMPACTOR": "gc",
  "BlinkGC.AtomicPhase": "gc",
};
const SCRIPT_ROOT = { EventDispatch: "handler", FireAnimationFrame: "draw" };

function analyzeTrace(events, runs) {
  const threadName = new Map();
  for (const e of events) {
    if (e.ph === "M" && e.name === "thread_name") threadName.set(`${e.pid}:${e.tid}`, e.args?.name);
  }
  const rafCount = new Map();
  for (const e of events) {
    if (e.name === "FireAnimationFrame") {
      const k = `${e.pid}:${e.tid}`;
      rafCount.set(k, (rafCount.get(k) ?? 0) + 1);
    }
  }
  const mainKey = [...rafCount.entries()].sort((a, b) => b[1] - a[1])[0]?.[0];
  if (!mainKey) return null;
  const mainPid = Number(mainKey.split(":")[0]);

  // Main-thread intervals (complete events, and begin/end pairs).
  const intervals = [];
  const open = new Map();
  for (const e of events) {
    if (`${e.pid}:${e.tid}` !== mainKey) continue;
    if (e.ph === "X" && typeof e.dur === "number") {
      intervals.push({ name: e.name, start: e.ts, end: e.ts + e.dur });
    } else if (e.ph === "B") {
      const stack = open.get(e.name) ?? [];
      stack.push(e.ts);
      open.set(e.name, stack);
    } else if (e.ph === "E") {
      const start = open.get(e.name)?.pop();
      if (start !== undefined) intervals.push({ name: e.name, start, end: e.ts });
    }
  }
  intervals.sort((a, b) => a.start - b.start || b.end - a.end);
  // Self time and kind of each interval: rendering kinds are their own, the app's input
  // handler and frame are theirs, anything else takes its parent's (or "other").
  const stack = [];
  for (const iv of intervals) {
    while (stack.length && stack.at(-1).end <= iv.start) stack.pop();
    const parent = stack.at(-1);
    iv.kind = RENDER_KIND[iv.name] ?? SCRIPT_ROOT[iv.name] ?? parent?.kind ?? "other";
    iv.self = iv.end - iv.start;
    if (parent) parent.self -= Math.min(iv.end, parent.end) - iv.start;
    stack.push(iv);
  }
  // Raster runs on the renderer's tile workers, or elsewhere with the GPU disabled: any
  // process. GPU tasks (the display compositor) are counted apart.
  const raster = events.filter((e) => e.ph === "X" && e.name === "RasterTask");
  const gpu = events.filter((e) => e.ph === "X" && e.name === "GPUTask");
  const marks = new Map();
  for (const e of events) {
    if (typeof e.name === "string" && e.name.startsWith("mrb:") && !marks.has(e.name)) marks.set(e.name, e.ts);
  }
  const markTimes = [...marks.values()].sort((a, b) => a - b);
  const perRun = [];
  for (const run of runs) {
    const t0 = marks.get(run.mark);
    if (t0 === undefined || run.total === null) continue;
    // Raster can finish well after the main thread: the window runs 900 ms past it, or
    // to the next input.
    const next = markTimes.find((t) => t > t0) ?? Infinity;
    const t1 = Math.min(t0 + (run.total + 900) * 1000, next);
    const sums = { handler: 0, draw: 0, style: 0, layout: 0, paint: 0, gc: 0, other: 0 };
    for (const iv of intervals) {
      if (iv.start >= t0 && iv.start < t1) sums[iv.kind] = (sums[iv.kind] ?? 0) + iv.self / 1000;
    }
    // Raster CPU time, and when the last raster task ended (from the input): no frame
    // with this input's result can be shown before that.
    let rasterMs = 0;
    let rasterDone = null;
    for (const e of raster) {
      if (e.ts >= t0 && e.ts < t1) {
        rasterMs += e.dur / 1000;
        rasterDone = Math.max(rasterDone ?? 0, (e.ts + e.dur - t0) / 1000);
      }
    }
    let gpuMs = 0;
    for (const e of gpu) if (e.ts >= t0 && e.ts < t1) gpuMs += e.dur / 1000;
    perRun.push({ step: run.step, ...sums, raster: rasterMs, rasterDone, gpu: gpuMs });
  }
  const bySteps = {};
  for (const step of [...new Set(perRun.map((r) => r.step))]) {
    const rows = perRun.filter((r) => r.step === step);
    const med = (k) => stats(rows.map((r) => r[k])).p50;
    bySteps[step] = {
      n: rows.length,
      handler: med("handler"),
      draw: med("draw"),
      style: med("style"),
      layout: med("layout"),
      paint: med("paint"),
      gc: med("gc"),
      other: med("other"),
      // Without "other": it holds the bench's own timers (the Event Timing wait).
      main: stats(rows.map((r) => r.handler + r.draw + r.style + r.layout + r.paint + r.gc)).p50,
      raster: med("raster"),
      rasterDone: med("rasterDone"),
      gpu: med("gpu"),
    };
  }
  return { threads: { main: threadName.get(mainKey) ?? mainKey, pid: mainPid }, steps: bySteps };
}

async function tracePass(key, pageOptions = {}, name = "") {
  const vp = VIEWPORTS[key];
  const page = await BenchPage.open(vp, pageOptions);
  page.autoMark = true;
  const events = [];
  let complete;
  const done = new Promise((r) => (complete = r));
  const listener = (data) => {
    if (data.sessionId !== page.sessionId) return;
    if (data.method === "Tracing.dataCollected") events.push(...data.params.value);
    if (data.method === "Tracing.tracingComplete") complete();
  };
  listeners.add(listener);
  await page.cmd("Tracing.start", {
    categories: "devtools.timeline,disabled-by-default-devtools.timeline,blink.user_timing",
    transferMode: "ReportEvents",
  });
  const runs = [];
  const n = 5;
  const opts = (step, i) => ({ mark: `mrb:${step}:${i}`, settle: 500 });
  // A first open and close, not counted: the cold one is in the timed pass.
  await openComposerPicker(page, { settle: 300 });
  await closePicker(page, OPEN.marker, { settle: 300 });
  for (let i = 0; i < n; i++) {
    runs.push({ step: "openComposer", ...(await openComposerPicker(page, opts("openComposer", i))), mark: `mrb:openComposer:${i}` });
    runs.push({ step: "closeComposer", ...(await closePicker(page, OPEN.marker, opts("closeComposer", i))), mark: `mrb:closeComposer:${i}` });
  }
  await page.key("ArrowUp", "ArrowUp", 38);
  await sleep(250);
  for (let i = 0; i < n; i++) {
    const r = await page.measure("keydown", () => page.letter("r"), { ...REACT, ...opts("openReaction", i) });
    runs.push({ step: "openReaction", ...r, mark: `mrb:openReaction:${i}` });
    if (!r.ok) break;
    await closePicker(page, REACT.marker, { settle: 300 });
  }
  await page.key("Escape", "Escape", 27);
  await sleep(250);
  for (let pass = 0; pass < 3; pass++) {
    await openComposerPicker(page, { settle: 300 });
    const keys = [];
    await typeQuery(page, keys, { mark: `mrb:typing:${pass}`, settle: 500 });
    keys.forEach((r) => runs.push({ step: `typing${r.position}`, ...r, mark: `mrb:typing:${pass}-${r.position}` }));
    await closePicker(page, OPEN.marker, { settle: 300 });
  }
  await openComposerPicker(page, { settle: 300 });
  for (let i = 0; i < 6; i++) {
    const r = await page.measure("keydown", () => page.key("PageDown", "PageDown", 34), opts("pageDown", i));
    runs.push({ step: "pageDown", ...r, mark: `mrb:pageDown:${i}` });
  }
  await closePicker(page, OPEN.marker, { settle: 300 });
  await page.cmd("Tracing.end");
  await done;
  listeners.delete(listener);
  await page.close();
  const analysis = analyzeTrace(events, runs);
  console.log(`\n--- trace ${label} ${vp.name}${name ? ` ${name}` : ""}: median ms per input (${events.length} trace events) ---`);
  if (analysis) {
    for (const [step, s] of Object.entries(analysis.steps)) console.log(`  ${step.padEnd(14)} ${JSON.stringify(s)}`);
  }
  return analysis?.steps ?? null;
}

// --- CPU profile of steps 1-3 at 1920x1080 ---------------------------------------------

async function profilePass() {
  const vp = VIEWPORTS.d1920;
  const page = await BenchPage.open(vp);
  await page.cmd("Profiler.enable");
  await page.cmd("Profiler.setSamplingInterval", { interval: 100 });
  await page.cmd("Profiler.start");
  for (let i = 0; i < 5; i++) {
    await openComposerPicker(page);
    await closePicker(page, OPEN.marker);
  }
  await page.key("ArrowUp", "ArrowUp", 38);
  await sleep(250);
  for (let i = 0; i < 5; i++) {
    const r = await page.measure("keydown", () => page.letter("r"), REACT);
    if (!r.ok) break;
    await closePicker(page, REACT.marker);
  }
  await page.key("Escape", "Escape", 27);
  await sleep(250);
  for (let pass = 0; pass < 3; pass++) {
    await openComposerPicker(page);
    await typeQuery(page, []);
    await closePicker(page, OPEN.marker);
  }
  const { profile } = await page.cmd("Profiler.stop");
  await page.close();
  const byId = new Map(profile.nodes.map((n) => [n.id, n]));
  const self = new Map();
  const kinds = { wasm: 0, js: 0, program: 0, gc: 0 };
  let total = 0;
  for (let i = 0; i < profile.samples.length; i++) {
    const node = byId.get(profile.samples[i]);
    const dt = (profile.timeDeltas[i + 1] ?? 100) / 1000;
    const cf = node.callFrame;
    if (cf.functionName === "(idle)") continue;
    const file = cf.url ? cf.url.split("/").pop().slice(0, 40) : "";
    const name = `${cf.functionName || "(anonymous)"}${file ? ` [${file}]` : ""}`;
    self.set(name, (self.get(name) ?? 0) + dt);
    total += dt;
    if (cf.functionName === "(program)") kinds.program += dt;
    else if (cf.functionName === "(garbage collector)") kinds.gc += dt;
    else if (cf.url.startsWith("wasm://") || cf.url.endsWith(".wasm")) kinds.wasm += dt;
    else kinds.js += dt;
  }
  const top = [...self.entries()]
    .sort((a, b) => b[1] - a[1])
    .slice(0, 15)
    .map(([name, ms]) => ({ name, ms, pct: (ms / total) * 100 }));
  console.log(`\n--- CPU profile ${label} ${vp.name}, steps 1-3 (${total.toFixed(0)} ms busy) ---`);
  for (const f of top) console.log(`  ${f.ms.toFixed(1).padStart(8)} ms ${f.pct.toFixed(1).padStart(5)}%  ${f.name}`);
  for (const k of Object.keys(kinds)) kinds[k] = +kinds[k].toFixed(1);
  console.log(`  by kind (ms): ${JSON.stringify(kinds)}`);
  return { viewport: vp.name, totalMs: +total.toFixed(1), top, kinds };
}

// --- CSS A/B of the wide cells at 1920x1080 ----------------------------------------------

const VARIANTS = {
  asShipped: null,
  // The wide cells without their own positioned layer (z-index), same widths.
  wideNotPositioned:
    "#term_ratzilla_grid pre > span.mr-wide { position: static !important; z-index: auto !important; }",
  // The wide cells' glyphs not painted at all (layout as shipped).
  wideGlyphsHidden: "#term_ratzilla_grid pre > span.mr-wide { visibility: hidden !important; }",
};

async function experimentPass() {
  const out = {};
  for (const [name, css] of Object.entries(VARIANTS)) {
    const page = await BenchPage.open(VIEWPORTS.d1920, { bypassCsp: true, css });
    const open = [];
    for (let i = 0; i < RUNS; i++) {
      open.push(await openComposerPicker(page));
      await closePicker(page, OPEN.marker);
    }
    const typing = [];
    for (let pass = 0; pass < 3; pass++) {
      await openComposerPicker(page);
      await typeQuery(page, typing);
      await closePicker(page, OPEN.marker);
    }
    const pageKeys = [];
    for (let pass = 0; pass < 2; pass++) {
      await openComposerPicker(page);
      for (let i = 0; i < 6; i++) pageKeys.push(await page.measure("keydown", () => page.key("PageDown", "PageDown", 34)));
      for (let i = 0; i < 6; i++) pageKeys.push(await page.measure("keydown", () => page.key("PageUp", "PageUp", 33)));
      await closePicker(page, OPEN.marker);
    }
    await page.close();
    const pick = (s) => ({
      p50: s.total.p50,
      p95: s.total.p95,
      render: s.render.p50,
      draw: s.draw.p50,
      handler: s.handler.p50,
      eventTiming: s.eventTiming.p50,
      eventTimingN: s.eventTiming.n,
      LT: s.longTasks.count,
    });
    out[name] = {
      openCold: pick(summarize(open.slice(0, 1))),
      open: pick(summarize(open.slice(1))),
      typing: pick(summarize(typing)),
      pageKeys: pick(summarize(pageKeys)),
    };
    console.log(`\n--- experiment ${label} ${name}: ${JSON.stringify(out[name])}`);
    if (TRACE) out[name].trace = await tracePass("d1920", { bypassCsp: true, css }, name);
  }
  return out;
}

// --- Taps in the phone's window ------------------------------------------------------

// Each tap goes to another emoji that is nowhere on the page yet, so its place in the drawn
// message tells that it arrived. The first tap is left out: it is the cold one.
async function tapPass() {
  // The page's own processor time per tap: what else the machine does is not in it.
  const page = await BenchPage.open(VIEWPORTS.p412, { threadTime: true });
  try {
    await page.key("e", "KeyE", 69, ALT);
    await sleep(1500);
    const tiles = await page.eval(`(() => {
      const grid = ${GRID}.textContent;
      const view = document.getElementById("emoji-scroll").getBoundingClientRect();
      const seen = new Set();
      return [...document.querySelectorAll("#emoji-scroll .mr-ep-cell")].filter((cell) => {
        const r = cell.getBoundingClientRect();
        const glyph = cell.textContent;
        if (r.top < view.top + 40 || r.bottom > view.bottom || [...glyph].length !== 1 ||
            grid.includes(glyph) || seen.has(glyph)) return false;
        seen.add(glyph);
        return true;
      }).map((cell) => { const r = cell.getBoundingClientRect();
        return { x: r.left + r.width / 2, y: r.top + r.height / 2, glyph: cell.textContent,
          index: cell.getAttribute("data-emoji-idx") }; });
    })()`);
    if (tiles.length < 10) throw new Error(`only ${tiles.length} emoji to tap`);
    await page.eval(`(() => {
      window.addEventListener("click", () => {
        const t = window.__mrTap;
        if (!t || t.start !== undefined) return;
        t.start = performance.now();
        const frame = () => requestAnimationFrame(() => {
          const channel = new MessageChannel();
          channel.port1.onmessage = () => {
            const now = performance.now() - t.start;
            t.frames += 1;
            if (t.message === null && ${GRID}.textContent.includes(t.glyph)) t.message = now;
            const marked = document.querySelector("#emoji-scroll .mr-ep-cell.selected");
            if (t.outline === null && marked?.getAttribute("data-emoji-idx") === t.index) t.outline = now;
            if ((t.message !== null && t.outline !== null) || t.frames >= 20) t.resolve(); else frame();
          };
          channel.port2.postMessage(0);
        });
        frame();
      }, { capture: true });
    })()`);
    await page.cmd("Emulation.setCPUThrottlingRate", { rate: CPU });
    const taps = [];
    for (const tile of tiles) {
      await page.eval(`(() => { const t = { glyph: ${JSON.stringify(tile.glyph)}, index: ${JSON.stringify(tile.index)},
        frames: 0, message: null, outline: null };
        t.done = new Promise((r) => { t.resolve = r; }); window.__mrTap = t; })()`);
      const before = await page.metrics();
      const at = [{ x: tile.x, y: tile.y, id: 1 }];
      await page.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: at });
      await page.cmd("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
      const tap = await page.eval(`Promise.race([window.__mrTap.done, new Promise((r) => setTimeout(r, 3000))])
        .then(() => ({ message: window.__mrTap.message, outline: window.__mrTap.outline }))`);
      await sleep(250);
      const after = await page.metrics();
      const ms = (k) => (after[k] - before[k]) * 1000;
      taps.push({ ...tap, task: ms("TaskDuration"), script: ms("ScriptDuration"),
        style: ms("RecalcStyleDuration"), layout: ms("LayoutDuration") });
    }
    const warm = taps.slice(1);
    const all = (k) => stats(warm.map((t) => t[k]));
    const out = { cpu: CPU, runs: taps, missed: warm.filter((t) => t.message === null).length };
    for (const k of ["message", "outline", "task", "script", "style", "layout"]) out[k] = all(k);
    console.log(tapLine(label, out));
    await page.screenshot(`${label}-taps.png`);
    return out;
  } finally {
    await page.close();
  }
}

const results = { label, runs: RUNS, chromium: version.Browser, viewports: {}, traces: {} };
// A part that fails is reported and the others still run.
async function attempt(what, run) {
  try {
    return await run();
  } catch (err) {
    errors.push(`${what}: ${err.message}`);
    console.error(`FAIL  ${what}: ${err.message}`);
    return null;
  }
}
for (const key of VIEWPORT_KEYS) {
  const r = await attempt(VIEWPORTS[key]?.name ?? key, () => benchViewport(key));
  if (r) results.viewports[key] = r;
}
if (TRACE) {
  for (const key of ["d1920", "p412"].filter((k) => VIEWPORT_KEYS.includes(k))) {
    results.traces[key] = await attempt(`trace ${key}`, () => tracePass(key));
  }
}
if (PROFILE) results.profile = await attempt("profile", profilePass);
if (TAPS) results.taps = await attempt("taps", tapPass);
if (EXPERIMENTS) results.experiments = await attempt("experiments", experimentPass);

if (outDir) writeFileSync(`${outDir}/bench-emoji-${label}.json`, JSON.stringify(results, null, 2));
if (errors.length) console.error("Problems during the benchmark:\n" + [...new Set(errors)].join("\n"));
ws.close();
