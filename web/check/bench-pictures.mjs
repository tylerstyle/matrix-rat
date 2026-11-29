// Measures browser half-block picture decoding, drawing, and scrolling under CDP CPU
// throttling (rates 1, 4, and 6 — simulating a phone).
//
//   node check/bench-pictures.mjs <page URL> <DevTools port> [screenshot dir]
//
// Requires a build with `--features bench-pictures`.

import { writeFileSync } from "node:fs";

const [pageUrl, debugPort, shots, mode] = process.argv.slice(2);
const DEBUG = `http://127.0.0.1:${debugPort}`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const GRID = "document.getElementById('term_ratzilla_grid')";

setTimeout(() => {
  console.error("FAIL  bench-pictures timed out after 8 minutes");
  process.exit(1);
}, 480000).unref();

const version = await (await fetch(`${DEBUG}/json/version`)).json();
const ws = new WebSocket(version.webSocketDebuggerUrl);
await new Promise((resolve, reject) => {
  ws.onopen = resolve;
  ws.onerror = reject;
});

let nextId = 1;
const pending = new Map();
const errors = [];
ws.onmessage = (message) => {
  const data = JSON.parse(message.data);
  if (data.id && pending.has(data.id)) {
    const { resolve, reject } = pending.get(data.id);
    pending.delete(data.id);
    data.error ? reject(new Error(data.error.message)) : resolve(data.result);
  } else if (data.method === "Runtime.exceptionThrown") {
    errors.push(`[exception] ${data.params.exceptionDetails.text}`);
  } else if (data.method === "Runtime.consoleAPICalled" && data.params.type === "error") {
    const text = data.params.args.map((a) => a.value ?? a.description ?? "").join(" ");
    errors.push(`[error] ${text}`);
  }
};
function send(method, params = {}, sessionId) {
  const id = nextId++;
  ws.send(JSON.stringify({ id, method, params, sessionId }));
  return new Promise((resolve, reject) => pending.set(id, { resolve, reject }));
}

function stats(arr) {
  if (!arr.length) return { n: 0, min: 0, p50: 0, mean: 0, p95: 0, max: 0, sum: 0 };
  const s = [...arr].sort((a, b) => a - b);
  const sum = s.reduce((a, b) => a + b, 0);
  const pick = (q) => s[Math.min(s.length - 1, Math.floor(q * (s.length - 1)))];
  return {
    n: s.length,
    min: +s[0].toFixed(2),
    p50: +pick(0.5).toFixed(2),
    mean: +(sum / s.length).toFixed(2),
    p95: +pick(0.95).toFixed(2),
    max: +s[s.length - 1].toFixed(2),
    sum: +sum.toFixed(2),
  };
}

class BenchPage {
  static async open(url, width, height) {
    const { browserContextId } = await send("Target.createBrowserContext");
    const { targetId } = await send("Target.createTarget", { url: "about:blank", browserContextId });
    const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
    const page = new BenchPage(sessionId, browserContextId);
    await page.cmd("Runtime.enable");
    await page.cmd("Page.enable");
    await page.cmd("Emulation.setFocusEmulationEnabled", { enabled: true });
    await page.cmd("Emulation.setDeviceMetricsOverride", {
      width,
      height,
      deviceScaleFactor: 1,
      mobile: width < 500,
    });
    await page.cmd("Page.navigate", { url });
    for (let i = 0; i < 200; i++) {
      await sleep(100);
      const ready = await page
        .eval(`!!(window.wasmBindings?.bench_prepare && ${GRID})`)
        .catch(() => false);
      if (ready) return page;
    }
    throw new Error("bench page did not become ready");
  }
  constructor(sessionId, browserContextId) {
    this.sessionId = sessionId;
    this.browserContextId = browserContextId;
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
      throw new Error(`evaluate failed: ${r.exceptionDetails.text}`);
    }
    return r.result.value;
  }
  async throttle(rate) {
    await this.cmd("Emulation.setCPUThrottlingRate", { rate });
  }
  async halfblockCount() {
    return this.eval(`(() => { const g = ${GRID}; if (!g) return 0;
      let n = 0; for (const r of g.children) for (const s of r.children) {
        const t = s.textContent || ''; if (t === '▀' || t === '▄') n++;
      } return n; })()`);
  }
  async screenshot(file) {
    if (!shots) return;
    const { data } = await this.cmd("Page.captureScreenshot", { format: "png" });
    writeFileSync(`${shots}/${file}`, Buffer.from(data, "base64"));
  }
  async close() {
    await send("Target.disposeBrowserContext", { browserContextId: this.browserContextId });
  }
}

const benchUrl = new URL("?bench-pictures", pageUrl).href;

// Measure a single viewport + CPU throttling rate.
async function measureProfile(label, width, height, rates, takeShot = false) {
  console.log(`\n=== ${label} (${width}x${height}) ===`);
  const page = await BenchPage.open(benchUrl, width, height);

  // Warmup run (unthrottled) so wasm JIT/tier-up doesn't skew the first measurement.
  await page.throttle(1);
  await page.eval(`window.wasmBindings.bench_prepare(1, 320, 240, 160, 120, false, false)`);
  await page.eval(`window.wasmBindings.bench_decode_and_draw()`);

  const summary = {};
  for (const rate of rates) {
    await page.throttle(rate);
    await sleep(50);

    // (a) 1 thumbnail (JPEG 160x120 -> 32x12 cells; repeat 5 times and report median/max).
    const oneJpeg = { total: [], decode: [], draw: [], bytes: 0, cells: 0 };
    for (let run = 0; run < 5; run++) {
      const prep = JSON.parse(
        await page.eval(`window.wasmBindings.bench_prepare(1, 320, 240, 160, 120, false, false)`)
      );
      oneJpeg.bytes = prep.bytes[0];
      const res = JSON.parse(await page.eval(`window.wasmBindings.bench_decode_and_draw()`));
      oneJpeg.total.push(res.totalMs);
      oneJpeg.decode.push(res.decodeMs[0]);
      oneJpeg.draw.push(res.drawMs.reduce((a, b) => a + b, 0));
      oneJpeg.cells = await page.halfblockCount();
    }

    // (a-png) 1 thumbnail (PNG 160x120 -> 32x12 cells; 5 runs).
    const onePng = { total: [], decode: [], draw: [], bytes: 0 };
    for (let run = 0; run < 5; run++) {
      const prep = JSON.parse(
        await page.eval(`window.wasmBindings.bench_prepare(1, 320, 240, 160, 120, false, true)`)
      );
      onePng.bytes = prep.bytes[0];
      const res = JSON.parse(await page.eval(`window.wasmBindings.bench_decode_and_draw()`));
      onePng.total.push(res.totalMs);
      onePng.decode.push(res.decodeMs[0]);
      onePng.draw.push(res.drawMs.reduce((a, b) => a + b, 0));
    }

    // (b1) Screen of 10 thumbnails visible together (compact 160x60 stickers -> 16x3 cells each,
    //      decoded from 160x120 JPEGs, 3 runs).
    const tenScreen = { total: [], maxDecode: [], maxDraw: [], sumDecode: [], sumDraw: [], frames: [], cells: 0 };
    for (let run = 0; run < 3; run++) {
      await page.eval(`window.wasmBindings.bench_prepare(10, 160, 60, 160, 120, true, false)`);
      const res = JSON.parse(await page.eval(`window.wasmBindings.bench_decode_and_draw()`));
      tenScreen.total.push(res.totalMs);
      tenScreen.maxDecode.push(Math.max(...res.decodeMs));
      tenScreen.sumDecode.push(res.decodeMs.reduce((a, b) => a + b, 0));
      tenScreen.maxDraw.push(res.drawMs.length ? Math.max(...res.drawMs) : 0);
      tenScreen.sumDraw.push(res.drawMs.reduce((a, b) => a + b, 0));
      tenScreen.frames.push(res.drawMs.length);
      tenScreen.cells = await page.halfblockCount();
    }
    if (takeShot && rate === rates[0]) {
      await page.screenshot("bench-10-screen.png");
    }

    // (b2) Burst of 10 standard photo thumbnails (320x240 display -> up to 32x12 cells each,
    //      decoded from 160x120 JPEGs) + (c) scrolling across them!
    const tenPhotos = { total: [], maxDecode: [], maxDraw: [], sumDecode: [], sumDraw: [], frames: [], cells: 0 };
    for (let run = 0; run < 3; run++) {
      await page.eval(`window.wasmBindings.bench_prepare(10, 320, 240, 160, 120, false, false)`);
      const res = JSON.parse(await page.eval(`window.wasmBindings.bench_decode_and_draw()`));
      tenPhotos.total.push(res.totalMs);
      tenPhotos.maxDecode.push(Math.max(...res.decodeMs));
      tenPhotos.sumDecode.push(res.decodeMs.reduce((a, b) => a + b, 0));
      tenPhotos.maxDraw.push(res.drawMs.length ? Math.max(...res.drawMs) : 0);
      tenPhotos.sumDraw.push(res.drawMs.reduce((a, b) => a + b, 0));
      tenPhotos.frames.push(res.drawMs.length);
      tenPhotos.cells = await page.halfblockCount();
    }
    if (takeShot && rate === rates[0]) {
      await page.screenshot("bench-10-photos.png");
    }

    // (c) Scroll across the 10 cached photo thumbnails: 40 wheel events (20 up, 20 down),
    //     waiting for one requestAnimationFrame per scroll step so we measure real
    //     end-to-end frame time (Rust + DOM mutation + Chromium layout/paint) AND Rust draw time.
    await page.eval(`window.wasmBindings.bench_reset_draws()`);
    const center = await page.eval(`(() => { const r = document.getElementById('term').getBoundingClientRect();
      return [r.left + r.width * 0.65, r.top + r.height * 0.5]; })()`);
    const rafDeltas = [];
    for (let step = 0; step < 40; step++) {
      const deltaY = step < 20 ? -120 : 120;
      const t0 = await page.eval(`performance.now()`);
      await page.cmd("Input.dispatchMouseEvent", {
        type: "mouseWheel",
        x: center[0],
        y: center[1],
        deltaX: 0,
        deltaY,
      });
      const dt = await page.eval(
        `new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(performance.now() - ${t0}))))`
      );
      // Note: two rAFs measure commit + paint latency of the frame; also measure single-rAF step below.
      rafDeltas.push(dt);
    }
    const scrollDraws = JSON.parse(await page.eval(`window.wasmBindings.bench_take_draws()`));

    // Also measure continuous rAF-to-rAF intervals during rapid scrolling (1 wheel event per rAF).
    await page.eval(`window.wasmBindings.bench_reset_draws()`);
    const burstRaf = [];
    await page.eval(`(() => { window.__rafTimes = []; window.__rafRunning = true;
      const tick = (t) => { window.__rafTimes.push(t); if (window.__rafRunning) requestAnimationFrame(tick); };
      requestAnimationFrame(tick); })()`);
    for (let step = 0; step < 30; step++) {
      const deltaY = step < 15 ? -120 : 120;
      await page.cmd("Input.dispatchMouseEvent", {
        type: "mouseWheel",
        x: center[0],
        y: center[1],
        deltaX: 0,
        deltaY,
      });
      await sleep(16);
    }
    await sleep(60);
    const rawRaf = await page.eval(`(() => { window.__rafRunning = false; return window.__rafTimes; })()`);
    for (let i = 1; i < rawRaf.length; i++) burstRaf.push(rawRaf[i] - rawRaf[i - 1]);
    const burstDraws = JSON.parse(await page.eval(`window.wasmBindings.bench_take_draws()`));

    const row = {
      rate,
      oneJpeg: {
        bytes: oneJpeg.bytes,
        cells: oneJpeg.cells,
        decode: stats(oneJpeg.decode),
        draw: stats(oneJpeg.draw),
        total: stats(oneJpeg.total),
      },
      onePng: {
        bytes: onePng.bytes,
        decode: stats(onePng.decode),
        draw: stats(onePng.draw),
        total: stats(onePng.total),
      },
      tenScreen: {
        cells: tenScreen.cells,
        frames: stats(tenScreen.frames),
        sumDecode: stats(tenScreen.sumDecode),
        maxDecode: stats(tenScreen.maxDecode),
        sumDraw: stats(tenScreen.sumDraw),
        maxDraw: stats(tenScreen.maxDraw),
        total: stats(tenScreen.total),
      },
      tenPhotos: {
        cells: tenPhotos.cells,
        frames: stats(tenPhotos.frames),
        sumDecode: stats(tenPhotos.sumDecode),
        maxDecode: stats(tenPhotos.maxDecode),
        sumDraw: stats(tenPhotos.sumDraw),
        maxDraw: stats(tenPhotos.maxDraw),
        total: stats(tenPhotos.total),
      },
      scrollStep: {
        rustDraw: stats(scrollDraws),
        commitPaint2Raf: stats(rafDeltas),
      },
      scrollContinuous: {
        rustDraw: stats(burstDraws),
        rafInterval: stats(burstRaf),
      },
    };
    summary[`rate_${rate}`] = row;

    console.log(`--- CPU throttling ${rate}x ---`);
    console.log(
      `  (a) 1 JPEG (160x120, ${row.oneJpeg.bytes} B -> ${row.oneJpeg.cells} cells): ` +
        `decode p50=${row.oneJpeg.decode.p50}ms (max ${row.oneJpeg.decode.max}ms), ` +
        `draw p50=${row.oneJpeg.draw.p50}ms (max ${row.oneJpeg.draw.max}ms), ` +
        `end-to-end p50=${row.oneJpeg.total.p50}ms (max ${row.oneJpeg.total.max}ms)`
    );
    console.log(
      `  (a) 1 PNG  (160x120, ${row.onePng.bytes} B): ` +
        `decode p50=${row.onePng.decode.p50}ms (max ${row.onePng.decode.max}ms), ` +
        `draw p50=${row.onePng.draw.p50}ms (max ${row.onePng.draw.max}ms), ` +
        `end-to-end p50=${row.onePng.total.p50}ms (max ${row.onePng.total.max}ms)`
    );
    console.log(
      `  (b1) 10 compact thumbs on screen (${row.tenScreen.cells} cells, ${row.tenScreen.frames.p50} frames): ` +
        `sumDecode p50=${row.tenScreen.sumDecode.p50}ms (max 1-thumb ${row.tenScreen.maxDecode.max}ms), ` +
        `sumDraw p50=${row.tenScreen.sumDraw.p50}ms (max 1-frame ${row.tenScreen.maxDraw.max}ms), ` +
        `wall p50=${row.tenScreen.total.p50}ms`
    );
    console.log(
      `  (b2) 10 photo thumbs burst (${row.tenPhotos.cells} visible cells, ${row.tenPhotos.frames.p50} frames): ` +
        `sumDecode p50=${row.tenPhotos.sumDecode.p50}ms (max 1-thumb ${row.tenPhotos.maxDecode.max}ms), ` +
        `sumDraw p50=${row.tenPhotos.sumDraw.p50}ms (max 1-frame ${row.tenPhotos.maxDraw.max}ms), ` +
        `wall p50=${row.tenPhotos.total.p50}ms`
    );
    console.log(
      `  (c) Scroll across 10 cached photos (step-by-step): ` +
        `rustDraw p50=${row.scrollStep.rustDraw.p50}ms p95=${row.scrollStep.rustDraw.p95}ms max=${row.scrollStep.rustDraw.max}ms | ` +
        `continuous rAF interval p50=${row.scrollContinuous.rafInterval.p50}ms p95=${row.scrollContinuous.rafInterval.p95}ms max=${row.scrollContinuous.rafInterval.max}ms ` +
        `(rustDraw p50=${row.scrollContinuous.rustDraw.p50}ms max=${row.scrollContinuous.rustDraw.max}ms)`
    );
  }

  await page.close();
  return summary;
}

// Measure single-task decode time and wasm linear memory (before/after) on a fresh
// browser context per (fixture, rate) for encrypted-room image sizes (phone viewport).
async function measureEncryptedDecodes(rates) {
  const fixtures = [
    { name: "800x600.jpg", w: 800, h: 600, png: false, label: "800x600 JPEG (Element thumb)" },
    { name: "1200x1000.jpg", w: 1200, h: 1000, png: false, label: "1200x1000 JPEG (1.2 MP cap)" },
    { name: "1200x1000.png", w: 1200, h: 1000, png: true, label: "1200x1000 PNG (1.2 MP cap)" },
    { name: "1600x1200.jpg", w: 1600, h: 1200, png: false, label: "1600x1200 JPEG (1.9 MP)" },
    { name: "1600x1200.png", w: 1600, h: 1200, png: true, label: "1600x1200 PNG (1.9 MP)" },
    { name: "4032x3024.jpg", w: 4032, h: 3024, png: false, label: "4032x3024 JPEG (12 MP)" },
    { name: "4032x3024.png", w: 4032, h: 3024, png: true, label: "4032x3024 PNG (12 MP)" },
  ];

  // Generate fixtures once on a throwaway unthrottled page and POST them to our local
  // fixture server so measured pages start with clean, un-grown wasm linear memory.
  console.log("\n=== Generating encrypted-room test fixtures (throwaway page) ===");
  const gen = await BenchPage.open(benchUrl, 390, 844);
  await gen.throttle(1);
  const fixtureBytes = {};
  for (const f of fixtures) {
    const size = await gen.eval(`(async () => {
      const bytes = window.wasmBindings.bench_generate_bytes(${f.w}, ${f.h}, ${f.png});
      const r = await fetch('/fixture/${f.name}', { method: 'POST', body: bytes });
      if (!r.ok) throw new Error('fixture POST failed: ' + r.status);
      return bytes.length;
    })()`);
    fixtureBytes[f.name] = size;
    console.log(`  generated ${f.name}: ${(size / 1024).toFixed(1)} kB`);
  }
  await gen.close();

  const fmtMiB = (b) => `${(b / (1024 * 1024)).toFixed(2)} MiB`;
  const out = {};
  console.log("\n=== Encrypted-room single decode + wasm linear memory (Phone 390x844, fresh context each) ===");
  for (const f of fixtures) {
    out[f.name] = { label: f.label, fileBytes: fixtureBytes[f.name], uncapped: {}, capped4x: null };
    for (const rate of rates) {
      const page = await BenchPage.open(benchUrl, 390, 844);
      // Warm up tiny JPEG/PNG paths? No: keep wasm memory completely untouched, just
      // read idle linear memory before fetching & decoding.
      const memIdle = await page.eval(`window.wasmBindings.bench_wasm_memory_bytes()`);
      await page.eval(`(async () => {
        window.__fixture = new Uint8Array(await (await fetch('/fixture/${f.name}')).arrayBuffer());
      })()`);
      await page.throttle(rate);
      await sleep(50);
      const res = JSON.parse(
        await page.eval(`window.wasmBindings.bench_decode_raw(window.__fixture, false)`)
      );
      const memAfterJs = await page.eval(`window.wasmBindings.bench_wasm_memory_bytes()`);
      await page.close();
      out[f.name].uncapped[`rate_${rate}`] = {
        ...res,
        memIdle,
        memAfterJs,
      };
      console.log(
        `  ${f.label.padEnd(30)} @${rate}x: ` +
          `single-task=${res.ms.toFixed(1)} ms | ` +
          `wasm mem idle=${fmtMiB(memIdle)} -> before=${fmtMiB(res.memBefore)} -> after=${fmtMiB(memAfterJs)} ` +
          `(+${fmtMiB(memAfterJs - memIdle)})`
      );
    }

    // Also verify browser-capped behaviour at 4x on a fresh context.
    const capPage = await BenchPage.open(benchUrl, 390, 844);
    const memIdle = await capPage.eval(`window.wasmBindings.bench_wasm_memory_bytes()`);
    await capPage.eval(`(async () => {
      window.__fixture = new Uint8Array(await (await fetch('/fixture/${f.name}')).arrayBuffer());
    })()`);
    await capPage.throttle(4);
    await sleep(50);
    const capRes = JSON.parse(
      await capPage.eval(`window.wasmBindings.bench_decode_raw(window.__fixture, true)`)
    );
    const memAfterJs = await capPage.eval(`window.wasmBindings.bench_wasm_memory_bytes()`);
    await capPage.close();
    out[f.name].capped4x = { ...capRes, memIdle, memAfterJs };
    console.log(
      `  ${f.label.padEnd(30)} @4x [BROWSER CAP]: ` +
        `${capRes.ok ? "ALLOWED" : "REJECTED (" + capRes.error + ")"} in ${capRes.ms.toFixed(1)} ms | ` +
        `wasm mem ${fmtMiB(memIdle)} -> ${fmtMiB(memAfterJs)} (+${fmtMiB(memAfterJs - memIdle)})`
    );
    // For the 12 MP camera JPEG, also measure BROWSER CAP at 6x (timeline 160x120 & viewer 480x360)
    // and 4x viewer (480x360) on fresh contexts.
    if (f.name === "4032x3024.jpg") {
      out[f.name].cappedCamera = {};
      for (const [tag, rate, viewer] of [
        ["inline_6x", 6, false],
        ["viewer_4x", 4, true],
        ["viewer_6x", 6, true],
      ]) {
        const p = await BenchPage.open(benchUrl, 390, 844);
        const idle = await p.eval(`window.wasmBindings.bench_wasm_memory_bytes()`);
        await p.eval(`(async () => {
          window.__fixture = new Uint8Array(await (await fetch('/fixture/${f.name}')).arrayBuffer());
        })()`);
        await p.throttle(rate);
        await sleep(50);
        const r = JSON.parse(
          await p.eval(`window.wasmBindings.bench_decode_raw_for(window.__fixture, true, ${viewer})`)
        );
        const after = await p.eval(`window.wasmBindings.bench_wasm_memory_bytes()`);
        await p.close();
        out[f.name].cappedCamera[tag] = { ...r, memIdle: idle, memAfterJs: after };
        console.log(
          `  ${(f.label + " [" + tag + "]").padEnd(30)} @${rate}x [BROWSER CAP]: ` +
            `${r.ok ? "ALLOWED (" + r.origW + "x" + r.origH + ")" : "REJECTED (" + r.error + ")"} in ${r.ms.toFixed(1)} ms | ` +
            `wasm mem ${fmtMiB(idle)} -> ${fmtMiB(after)} (+${fmtMiB(after - idle)})`
        );
      }
    }
  }
  return out;
}

// Measure room-list frame times at CPU 4x across 120 rooms (so every single one of the 24
// wheel steps moves — never hitting the end of the list): BEFORE (avatars disabled) vs
// AFTER (browser avatar canvases enabled) for both steady frames and moving scroll frames,
// in both 2x1 (`room_previews=false`) and 4x2 (`room_previews=true`, clipped halves) modes.
async function measureAvatars(label, width, height, dpr, rate, roomPreviews) {
  const modeTag = roomPreviews ? "4x2 previews" : "2x1 compact";
  console.log(`\n=== Avatars ${label} ${modeTag} (${width}x${height} @${dpr}x DPR, CPU ${rate}x) ===`);
  const page = await BenchPage.open(benchUrl, width, height);
  await page.cmd("Emulation.setDeviceMetricsOverride", {
    width,
    height,
    deviceScaleFactor: dpr,
    mobile: width < 500,
  });
  await sleep(150);

  // Warm up wasm JIT unthrottled.
  await page.throttle(1);
  await page.eval(`window.wasmBindings.bench_prepare_avatars(5, true, ${roomPreviews})`);
  await page.eval(`window.wasmBindings.bench_decode_avatars()`);

  await page.throttle(rate);
  await sleep(50);

  const ROOM_COUNT = 120;
  const SCROLL_STEPS = 24;

  const runCase = async (enabled, shotName) => {
    await page.eval(`window.wasmBindings.bench_prepare_avatars(${ROOM_COUNT}, ${enabled}, ${roomPreviews})`);
    const loaded = JSON.parse(await page.eval(`window.wasmBindings.bench_decode_avatars()`));

    // Attach MutationObserver on #avatars to verify 0 DOM work on steady frames and keyed
    // reuse on every moving scroll step.
    await page.eval(`(() => {
      window.__avMut = { total: 0, added: 0, removed: 0, attrs: 0 };
      if (window.__avObs) window.__avObs.disconnect();
      window.__avObs = new MutationObserver((list) => {
        for (const m of list) {
          window.__avMut.total++;
          window.__avMut.added += m.addedNodes.length;
          window.__avMut.removed += m.removedNodes.length;
          if (m.type === 'attributes') window.__avMut.attrs++;
        }
      });
      const el = document.getElementById('avatars');
      if (el) window.__avObs.observe(el, { childList: true, attributes: true, subtree: true });
      return true;
    })()`);

    // Steady frames (20 dirty redraws without moving any avatar).
    const steadyDraws = JSON.parse(await page.eval(`window.wasmBindings.bench_steady_draws(20)`));
    const steadyMut = await page.eval(`({ ...window.__avMut })`);

    // Scroll frames: 24 wheel steps (12 down, 12 up) across 120 rooms, verifying EVERY step
    // changes `sidebar.scroll` and measuring per-moving-step canvas reuse + clipped halves.
    await page.eval(`(() => { window.__avMut = { total: 0, added: 0, removed: 0, attrs: 0 }; return true; })()`);
    await page.eval(`window.wasmBindings.bench_reset_draws()`);
    const sidebarPoint = await page.eval(`(() => {
      const r = document.getElementById('term').getBoundingClientRect();
      return [r.left + Math.min(80, r.width * 0.2), r.top + r.height * 0.5];
    })()`);
    const scrollRaf = [];
    let movedSteps = 0;
    let totalVisible = 0;
    let totalReused = 0;
    let clippedSteps = 0;
    for (let step = 0; step < SCROLL_STEPS; step++) {
      const deltaY = step < SCROLL_STEPS / 2 ? 120 : -120;
      const beforeScroll = await page.eval(`window.wasmBindings.bench_sidebar_scroll()`);
      const prevMut = await page.eval(`({ added: window.__avMut.added, removed: window.__avMut.removed })`);
      const visibleBefore = await page.eval(`document.getElementById('avatars')?.children.length ?? 0`);
      const t0 = await page.eval(`performance.now()`);
      await page.cmd("Input.dispatchMouseEvent", {
        type: "mouseWheel",
        x: sidebarPoint[0],
        y: sidebarPoint[1],
        deltaX: 0,
        deltaY,
      });
      const dt = await page.eval(
        `new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve(performance.now() - ${t0}))))`
      );
      const afterScroll = await page.eval(`window.wasmBindings.bench_sidebar_scroll()`);
      const stepState = await page.eval(`(() => {
        const box = document.getElementById('avatars');
        const kids = box ? [...box.children] : [];
        const clipped = kids.filter((c) => c.classList.contains('mr-avatar-clip-top') || c.classList.contains('mr-avatar-clip-bottom')).length;
        return { count: kids.length, clipped, added: window.__avMut.added, removed: window.__avMut.removed };
      })()`);
      if (afterScroll !== beforeScroll) {
        movedSteps++;
        const stepRemoved = stepState.removed - prevMut.removed;
        totalVisible += visibleBefore;
        totalReused += Math.max(0, visibleBefore - stepRemoved);
        if (stepState.clipped > 0) clippedSteps++;
      }
      scrollRaf.push(dt);
    }
    const scrollDraws = JSON.parse(await page.eval(`window.wasmBindings.bench_take_draws()`));
    const scrollMut = await page.eval(`({ ...window.__avMut })`);
    const canvasesNow = await page.eval(`document.getElementById('avatars')?.children.length ?? 0`);
    if (shotName) await page.screenshot(shotName);
    if (movedSteps !== SCROLL_STEPS) {
      errors.push(`Avatars ${label} ${modeTag} (${enabled ? "ON" : "OFF"}): only ${movedSteps}/${SCROLL_STEPS} scroll steps moved`);
    }

    const avgVisible = movedSteps > 0 ? +(totalVisible / movedSteps).toFixed(1) : 0;
    const avgReused = movedSteps > 0 ? +(totalReused / movedSteps).toFixed(1) : 0;
    const avgAdded = movedSteps > 0 ? +(scrollMut.added / movedSteps).toFixed(1) : 0;
    const avgRemoved = movedSteps > 0 ? +(scrollMut.removed / movedSteps).toFixed(1) : 0;
    const reusePct = totalVisible > 0 ? +((totalReused / totalVisible) * 100).toFixed(1) : 0;

    const out = {
      enabled,
      roomPreviews,
      rooms: ROOM_COUNT,
      canvases: loaded.canvases,
      canvasesAfterScroll: canvasesNow,
      movedSteps,
      scrollSteps: SCROLL_STEPS,
      clippedSteps,
      reusePerStep: { avgVisible, avgReused, avgAdded, avgRemoved, reusePct },
      decode: stats(loaded.decodeMs),
      initialDraw: stats(loaded.drawMs),
      steadyDraw: stats(steadyDraws),
      steadyMutations: steadyMut,
      scrollDraw: stats(scrollDraws),
      scrollCommit2Raf: stats(scrollRaf),
      scrollMutations: scrollMut,
    };
    const tag = enabled ? "AFTER  (avatars ON) " : "BEFORE (avatars OFF)";
    console.log(
      `  ${tag}: canvases=${out.canvases} moved=${movedSteps}/${SCROLL_STEPS} (clippedSteps=${clippedSteps}) | ` +
        `steady rustDraw p50=${out.steadyDraw.p50} p95=${out.steadyDraw.p95} max=${out.steadyDraw.max} ms (DOM mut=${steadyMut.total}) | ` +
        `scroll rustDraw p50=${out.scrollDraw.p50} p95=${out.scrollDraw.p95} max=${out.scrollDraw.max} ms ` +
        `commit2rAF p50=${out.scrollCommit2Raf.p50} p95=${out.scrollCommit2Raf.p95} max=${out.scrollCommit2Raf.max} ms | ` +
        `reuse/step=${avgReused}/${avgVisible} (${reusePct}%, +${avgAdded}/-${avgRemoved} canvases/step, attrs=${scrollMut.attrs})`
    );
    return out;
  };

  const slug = `${label.toLowerCase()}-${roomPreviews ? "4x2" : "2x1"}`;
  const before = await runCase(false, null);
  const after = await runCase(true, `bench-avatars-${slug}.png`);
  await page.close();
  return { before, after };
}

const results = {};
if (mode === "--avatars-only") {
  results.avatarsDesktop2x1 = await measureAvatars("Desktop", 1280, 480, 2, 4, false);
  results.avatarsDesktop4x2 = await measureAvatars("Desktop", 1280, 480, 2, 4, true);
  results.avatarsPhone2x1 = await measureAvatars("Phone", 390, 520, 2, 4, false);
  results.avatarsPhone4x2 = await measureAvatars("Phone", 390, 520, 2, 4, true);
} else {
  if (mode !== "--large-only") {
    results.phone = await measureProfile("Phone viewport", 390, 844, [1, 4, 6], false);
    results.desktop = await measureProfile("Desktop viewport", 1280, 800, [1, 4, 6], true);
  }
  results.encrypted = await measureEncryptedDecodes([1, 4, 6]);
}

if (shots) {
  writeFileSync(`${shots}/bench-results.json`, JSON.stringify(results, null, 2));
}
if (errors.length) {
  console.error("Browser errors during benchmark:\n" + errors.join("\n"));
  process.exit(1);
}
ws.close();
