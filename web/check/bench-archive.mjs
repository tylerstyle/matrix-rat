// Measures 5,000-message room archiving ("As far back as it goes") in headless Chromium
// at a phone viewport (390x844 @2x, touch) under CDP CPU throttling (1x, 4x, 6x), both
// cold and warm, and verifies that archiving does not grow the open room's timeline.
//
// How to run (inside `nix-shell web/shell.nix` with a local dev homeserver on 6167
// seeded with alice/alicepass and bob/bobpass, `trunk serve --release --cargo-profile web
// --address 127.0.0.1 --port 8109`, and Chromium listening on --remote-debugging-port=9239):
//
//   node web/check/bench-archive.mjs http://127.0.0.1:8109/ 9239
//
// Optional env vars:
//   BENCH_RATES=1,4,6         CPU throttling rates to measure (default: 1,4,6)
//   BENCH_MESSAGES=5000       Messages to seed in the benchmark room (default: 5000)
//   BENCH_HOMESERVER=<url>    Direct homeserver URL for seeding (default: page origin)
//   BENCH_ROOM_ID=<id>        Reuse an already-seeded room ID instead of seeding 5,000 messages

import { mkdtempSync, readdirSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const [sessionUrl, debugPort] = process.argv.slice(2);
if (!sessionUrl || !debugPort) {
  console.error("usage: node web/check/bench-archive.mjs <session URL> <DevTools port>");
  process.exit(2);
}

const RATES = (process.env.BENCH_RATES || "1,4,6")
  .split(",")
  .map((s) => Number(s.trim()))
  .filter((n) => Number.isFinite(n) && n >= 1);
const COUNT = Number(process.env.BENCH_MESSAGES || "5000");
const HOMESERVER = (process.env.BENCH_HOMESERVER || new URL(sessionUrl).origin).replace(/\/$/, "");
const DEBUG = `http://127.0.0.1:${debugPort}`;
const GRID = "document.getElementById('term_ratzilla_grid')";
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

setTimeout(() => {
  console.error("FAIL  bench-archive timed out after 15 minutes");
  process.exit(1);
}, 900000).unref();

// --- CS API helper to seed the 5,000-message benchmark room ---

async function cs(method, path, body = null, token = null) {
  const headers = { "Content-Type": "application/json" };
  if (token) headers.Authorization = `Bearer ${token}`;
  const res = await fetch(`${HOMESERVER}${path}`, {
    method,
    headers,
    body: body === null ? undefined : JSON.stringify(body),
  });
  const json = await res.json().catch(() => ({}));
  if (!res.ok) {
    throw new Error(`CS ${method} ${path} failed (${res.status}): ${JSON.stringify(json)}`);
  }
  return json;
}

async function csLogin(user, password) {
  return cs("POST", "/_matrix/client/v3/login", {
    type: "m.login.password",
    identifier: { type: "m.id.user", user },
    password,
  });
}

async function seedRoom(roomName, total) {
  const t0 = Date.now();
  const alice = await csLogin("alice", "alicepass");
  const bob = await csLogin("bob", "bobpass");
  const created = await cs(
    "POST",
    "/_matrix/client/v3/createRoom",
    {
      name: roomName,
      preset: "private_chat",
      invite: [alice.user_id],
    },
    bob.access_token,
  );
  const roomId = created.room_id;
  await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/join`, {}, alice.access_token);

  const encRoom = encodeURIComponent(roomId);
  const concurrency = 16;
  let next = 1;
  async function sendMsg(i) {
    const body =
      i % 5 === 0
        ? `Bench message #${i}: checking *markdown* and \`code\` wrapping in archive export.\nSecond line of item #${i} with [link](https://example.org/${i}) and > quote.`
        : `Bench message #${i}: realistic archive payload with timestamp marker and enough words to fill a typical chat line cleanly.`;
    const txn = `bench-${Date.now()}-${i}-${Math.random().toString(36).slice(2, 8)}`;
    return cs(
      "PUT",
      `/_matrix/client/v3/rooms/${encRoom}/send/m.room.message/${encodeURIComponent(txn)}`,
      { msgtype: "m.text", body },
      bob.access_token,
    );
  }
  async function worker() {
    while (true) {
      const i = next++;
      if (i >= total) return;
      await sendMsg(i);
    }
  }
  await Promise.all(Array.from({ length: concurrency }, () => worker()));
  // Send the final message sequentially so it is guaranteed to be the room's newest
  // event, then mark it read for alice so the SDK's automatic read-receipt backfill does
  // not paginate the room concurrently during the cold archive measurement.
  const last = await sendMsg(total);
  await cs(
    "POST",
    `/_matrix/client/v3/rooms/${encRoom}/receipt/m.read/${encodeURIComponent(last.event_id)}`,
    {},
    alice.access_token,
  );
  const secs = ((Date.now() - t0) / 1000).toFixed(1);
  console.log(`Seeded "${roomName}" with ${total} messages in ${secs}s`);
  return roomId;
}

// --- CDP client ---

const version = await (await fetch(`${DEBUG}/json/version`)).json();
const ws = new WebSocket(version.webSocketDebuggerUrl);
await new Promise((resolve, reject) => {
  ws.onopen = resolve;
  ws.onerror = reject;
});

let nextCmdId = 1;
const pending = new Map();
const downloadEvents = new Map();

ws.onmessage = (msg) => {
  const data = JSON.parse(msg.data);
  if (data.id && pending.has(data.id)) {
    const { resolve, reject } = pending.get(data.id);
    pending.delete(data.id);
    data.error ? reject(new Error(data.error.message)) : resolve(data.result);
  } else if (data.method === "Browser.downloadWillBegin") {
    downloadEvents.set(data.params.guid, {
      suggestedFilename: data.params.suggestedFilename,
      state: "inProgress",
    });
  } else if (data.method === "Browser.downloadProgress") {
    const cur = downloadEvents.get(data.params.guid) || {};
    cur.state = data.params.state;
    cur.receivedBytes = data.params.receivedBytes;
    downloadEvents.set(data.params.guid, cur);
  }
};

function send(method, params = {}, sessionId) {
  const id = nextCmdId++;
  ws.send(JSON.stringify({ id, method, params, sessionId }));
  return new Promise((resolve, reject) => pending.set(id, { resolve, reject }));
}

const MEM_HOOK = `(() => {
  window.__wasmMemories = [];
  const OrigMemory = WebAssembly.Memory;
  function TrackedMemory(desc) {
    const mem = new OrigMemory(desc);
    window.__wasmMemories.push(mem);
    return mem;
  }
  TrackedMemory.prototype = OrigMemory.prototype;
  WebAssembly.Memory = TrackedMemory;

  const origInst = WebAssembly.instantiate;
  WebAssembly.instantiate = async function(mod, imports) {
    const res = await origInst.apply(this, arguments);
    const inst = res && res.instance ? res.instance : res;
    if (inst && inst.exports && inst.exports.memory instanceof WebAssembly.Memory) {
      if (!window.__wasmMemories.includes(inst.exports.memory)) {
        window.__wasmMemories.push(inst.exports.memory);
      }
    }
    return res;
  };
  const origInstStreaming = WebAssembly.instantiateStreaming;
  if (origInstStreaming) {
    WebAssembly.instantiateStreaming = async function(resp, imports) {
      const res = await origInstStreaming.apply(this, arguments);
      if (res && res.instance && res.instance.exports && res.instance.exports.memory instanceof WebAssembly.Memory) {
        if (!window.__wasmMemories.includes(res.instance.exports.memory)) {
          window.__wasmMemories.push(res.instance.exports.memory);
        }
      }
      return res;
    };
  }
})();`;

class Page {
  static async open(downloadDir) {
    const { browserContextId } = await send("Target.createBrowserContext");
    await send("Browser.setDownloadBehavior", {
      behavior: "allowAndName",
      browserContextId,
      downloadPath: downloadDir,
      eventsEnabled: true,
    });
    const { targetId } = await send("Target.createTarget", {
      url: "about:blank",
      browserContextId,
      newWindow: true,
    });
    const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
    const page = new Page(sessionId, browserContextId, targetId);
    await page.cmd("Runtime.enable");
    await page.cmd("Page.enable");
    await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: MEM_HOOK });
    await page.cmd("Emulation.setFocusEmulationEnabled", { enabled: true });
    await page.cmd("Emulation.setTouchEmulationEnabled", {
      enabled: true,
      configuration: "mobile",
      maxTouchPoints: 2,
    });
    await page.cmd("Emulation.setDeviceMetricsOverride", {
      width: 390,
      height: 844,
      deviceScaleFactor: 2,
      mobile: true,
    });
    return page;
  }

  constructor(sessionId, browserContextId, targetId) {
    this.sessionId = sessionId;
    this.browserContextId = browserContextId;
    this.targetId = targetId;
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

  async navigate(url) {
    await this.cmd("Page.navigate", { url });
  }

  async throttle(rate) {
    await this.cmd("Emulation.setCPUThrottlingRate", { rate });
  }

  async text() {
    return this.eval(`(() => {
      const g = ${GRID};
      if (!g) return "";
      return [...g.children].map(r => [...r.children].map(s => s.textContent || " ").join("")).join("\\n");
    })()`);
  }

  async waitFor(pred, label, timeoutMs = 60000) {
    const deadline = Date.now() + timeoutMs;
    let last = "";
    while (Date.now() < deadline) {
      last = await this.text().catch(() => "");
      if (pred(last)) return last;
      await sleep(100);
    }
    throw new Error(`Timed out waiting for ${label}; screen sample:\n${last.slice(0, 600)}`);
  }

  async key(key, code, keyCode, modifiers = 0, text = "") {
    const common = {
      key,
      code,
      windowsVirtualKeyCode: keyCode,
      nativeVirtualKeyCode: keyCode,
      modifiers,
    };
    await this.cmd("Input.dispatchKeyEvent", {
      type: text ? "keyDown" : "rawKeyDown",
      text,
      ...common,
    });
    await this.cmd("Input.dispatchKeyEvent", {
      type: "keyUp",
      ...common,
    });
  }

  async type(str) {
    for (const ch of str) {
      const upper = ch.toUpperCase();
      const code = /[a-z]/i.test(ch) ? `Key${upper}` : /[0-9]/.test(ch) ? `Digit${ch}` : "";
      await this.key(ch, code, /[a-z0-9]/i.test(ch) ? upper.charCodeAt(0) : 0, 0, ch);
    }
  }

  async clearField() {
    await this.key("End", "End", 35);
    for (let i = 0; i < 40; i++) await this.key("Backspace", "Backspace", 8);
  }

  async wasmMemMiB() {
    const bytes = await this.eval(`(() => {
      const mems = window.__wasmMemories || [];
      let total = 0;
      for (const m of mems) {
        try { total += m.buffer.byteLength; } catch {}
      }
      return total;
    })()`);
    return bytes / (1024 * 1024);
  }

  async jsHeapMiB() {
    const metrics = await this.cmd("Performance.getMetrics").catch(() => null);
    if (!metrics) return 0;
    const found = metrics.metrics.find((m) => m.name === "JSHeapUsedSize");
    return found ? found.value / (1024 * 1024) : 0;
  }

  async startProbe() {
    await this.eval(`(() => {
      window.__bench = {
        longTasks: [],
        rafCount: 0,
        maxRafGap: 0,
        lastRaf: performance.now(),
        timerTicks: 0,
        maxTimerLateness: 0,
        expectedTimer: performance.now() + 50,
        peakWasm: 0,
        progressValues: new Set(),
        running: true,
      };
      window.__benchTimer = setInterval(() => {
        if (!window.__bench.running) return;
        const now = performance.now();
        const late = Math.max(0, now - window.__bench.expectedTimer);
        if (late > window.__bench.maxTimerLateness) {
          window.__bench.maxTimerLateness = late;
        }
        window.__bench.timerTicks++;
        window.__bench.expectedTimer = now + 50;
      }, 50);
      const sampleMem = () => {
        let total = 0;
        for (const m of window.__wasmMemories || []) {
          try { total += m.buffer.byteLength; } catch {}
        }
        if (total > window.__bench.peakWasm) window.__bench.peakWasm = total;
      };
      sampleMem();
      window.__benchObs = new PerformanceObserver((list) => {
        for (const e of list.getEntries()) {
          window.__bench.longTasks.push(e.duration);
        }
        sampleMem();
      });
      window.__benchObs.observe({ entryTypes: ["longtask"] });
      const tick = (now) => {
        if (!window.__bench.running) return;
        const gap = now - window.__bench.lastRaf;
        if (window.__bench.rafCount > 0 && gap > window.__bench.maxRafGap) {
          window.__bench.maxRafGap = gap;
        }
        window.__bench.lastRaf = now;
        window.__bench.rafCount++;
        sampleMem();
        const g = ${GRID};
        if (g) {
          const txt = (g.textContent || "").replace(/[│╭╮╰╯─\\s]+/g, " ");
          const m = txt.match(/Loading messages… (\\d+)/);
          if (m) window.__bench.progressValues.add(Number(m[1]));
        }
        requestAnimationFrame(tick);
      };
      requestAnimationFrame(tick);
      return true;
    })()`);
  }

  async stopProbe() {
    return this.eval(`(() => {
      window.__bench.running = false;
      try { clearInterval(window.__benchTimer); } catch {}
      try { window.__benchObs.disconnect(); } catch {}
      let cur = 0;
      for (const m of window.__wasmMemories || []) {
        try { cur += m.buffer.byteLength; } catch {}
      }
      if (cur > window.__bench.peakWasm) window.__bench.peakWasm = cur;
      const tasks = window.__bench.longTasks;
      return {
        longestTaskMs: tasks.length ? Math.max(...tasks) : 0,
        tasksGe200: tasks.filter((d) => d >= 200).length,
        tasksGe500: tasks.filter((d) => d >= 500).length,
        totalLongTasks: tasks.length,
        rafCount: window.__bench.rafCount,
        maxRafGapMs: window.__bench.maxRafGap,
        timerTicks: window.__bench.timerTicks,
        maxTimerLatenessMs: window.__bench.maxTimerLateness,
        peakWasmMiB: window.__bench.peakWasm / (1024 * 1024),
        afterWasmMiB: cur / (1024 * 1024),
        progressTicks: window.__bench.progressValues.size,
      };
    })()`);
  }

  async close() {
    await send("Target.disposeBrowserContext", { browserContextId: this.browserContextId }).catch(() => {});
  }
}

async function openArchivePopup(page) {
  // Open Command Palette via Ctrl+P, filter unambiguously to "Archive this room"
  // (the benchmark room itself is named "Archive 5K Bench"), and press Enter.
  await page.key("p", "KeyP", 80, 2);
  await page.waitFor((t) => t.includes("Command palette") || t.includes("Type to search"), "command palette", 15000);
  await page.type("archive this room");
  await page.waitFor((t) => t.includes("Archive this room"), "Archive this room in palette", 15000);
  await page.key("Enter", "Enter", 13);
  await page.waitFor((t) => t.includes("How far back?"), "Archive popup asking", 15000);
  // For its first 0.7 s the question takes no Enter (`GUARD` in engine/src/verify.rs).
  await sleep(1000);
}

async function runArchive(page, downloadDir, { spanSteps, rate, label, expectCount }) {
  const beforeFiles = new Set(readdirSync(downloadDir));
  downloadEvents.clear();

  await openArchivePopup(page);
  for (let i = 0; i < spanSteps; i++) {
    await page.key("ArrowDown", "ArrowDown", 40);
    await sleep(40);
  }

  await page.cmd("Performance.enable").catch(() => {});
  const beforeWasmMiB = await page.wasmMemMiB();
  const beforeHeapMiB = await page.jsHeapMiB();

  await page.throttle(rate);
  await page.startProbe();
  const t0 = Date.now();
  await page.key("Enter", "Enter", 13);

  // Wait for popup to show "Archived ... — downloading ..."
  const doneText = await page.waitFor(
    (t) => {
      const flat = t.replace(/[│╭╮╰╯─\n]+/g, " ");
      return flat.includes("Archived ") && flat.includes("downloading");
    },
    `${label} archive done`,
    300000,
  );
  const wallMs = Date.now() - t0;

  // Wait for CDP download completion.
  let dlFile = null;
  const dlEnd = Date.now() + 30000;
  while (Date.now() < dlEnd) {
    const completed = [...downloadEvents.entries()].find(([, v]) => v.state === "completed");
    if (completed) {
      const [guid] = completed;
      const files = readdirSync(downloadDir).filter((f) => !beforeFiles.has(f) && !f.endsWith(".crdownload"));
      if (files.includes(guid)) {
        dlFile = join(downloadDir, guid);
        break;
      }
      if (files.length > 0) {
        dlFile = join(downloadDir, files[0]);
        break;
      }
    }
    await sleep(100);
  }

  const probe = await page.stopProbe();
  await page.throttle(1);
  const afterHeapMiB = await page.jsHeapMiB();

  // Close the Done popup.
  await page.key("Enter", "Enter", 13);
  await page.waitFor((t) => !t.includes("Archived "), "Archive popup closed", 15000);

  if (!dlFile) {
    throw new Error(`${label}: download did not complete`);
  }
  const bytes = statSync(dlFile).size;
  const content = readFileSync(dlFile, "utf8");
  const match = doneText.replace(/[│╭╮╰╯─\s]+/g, " ").match(/Archived ([\d,]+) message/);
  const reportedMsgs = match ? Number(match[1].replace(/,/g, "")) : -1;

  if (expectCount) {
    if (!content.includes("Bench message #1:") || !content.includes(`Bench message #${expectCount}:`)) {
      throw new Error(`${label}: downloaded Markdown missing #1 or #${expectCount}`);
    }
  }

  return {
    label,
    rate,
    wallSec: +(wallMs / 1000).toFixed(2),
    longestTaskMs: +probe.longestTaskMs.toFixed(1),
    tasksGe200: probe.tasksGe200,
    tasksGe500: probe.tasksGe500,
    beforeWasmMiB: +beforeWasmMiB.toFixed(2),
    peakWasmMiB: +probe.peakWasmMiB.toFixed(2),
    afterWasmMiB: +probe.afterWasmMiB.toFixed(2),
    beforeHeapMiB: +beforeHeapMiB.toFixed(2),
    afterHeapMiB: +afterHeapMiB.toFixed(2),
    rafCount: probe.rafCount,
    maxRafGapMs: +probe.maxRafGapMs.toFixed(1),
    timerTicks: probe.timerTicks,
    maxTimerLatenessMs: +probe.maxTimerLatenessMs.toFixed(1),
    progressTicks: probe.progressTicks,
    fileBytes: bytes,
    reportedMsgs,
  };
}

async function loginAndOpenBenchRoom(page, roomName) {
  await page.navigate(sessionUrl);
  await page.waitFor((t) => t.includes("Log in to Matrix"), "login screen", 60000);
  const origin = new URL(sessionUrl).origin;
  await page.clearField();
  await page.type(origin);
  await page.key("Tab", "Tab", 9);
  await page.type("alice");
  await page.key("Tab", "Tab", 9);
  await page.type("alicepass");
  await page.key("Enter", "Enter", 13);
  await page.waitFor(
    (t) => {
      const bottom = t.split("\n").slice(-2).join("\n");
      return t.includes("Rooms") && !t.includes("Log in to Matrix") && !t.includes("no rooms yet")
        && !/connecting…|offline|stopped|sync error/.test(bottom);
    },
    "synced room list",
    60000,
  );
  // Filter room list via Ctrl+K and open the benchmark room.
  await page.key("k", "KeyK", 75, 2);
  await sleep(100);
  await page.type(roomName);
  await page.waitFor((t) => t.includes(roomName), `${roomName} in room filter`, 20000);
  await page.key("Enter", "Enter", 13);
  await page.waitFor((t) => t.includes("Bench message #"), "bench messages shown", 30000);
  await sleep(500);
}

const roomName = "Archive 5K Bench";
if (!process.env.BENCH_ROOM_ID) {
  await seedRoom(roomName, COUNT);
}

const downloadRoot = mkdtempSync(join(tmpdir(), "mr-bench-archive-"));
const results = [];
let escCancelResult = null;
let timelineGrew = false;

try {
  for (const rate of RATES) {
    const dir = mkdtempSync(join(downloadRoot, `rate-${rate}x-`));
    const page = await Page.open(dir);
    try {
      await loginAndOpenBenchRoom(page, roomName);

      // Measure "What is loaded now" BEFORE running the 5K archive.
      const loadedBefore = await runArchive(page, dir, {
        spanSteps: 0,
        rate: 1,
        label: `${rate}x-loaded-before`,
        expectCount: null,
      });

      // Cold 5K archive ("As far back as it goes" = 3 ArrowDown steps from "What is loaded now").
      const cold = await runArchive(page, dir, {
        spanSteps: 3,
        rate,
        label: `${rate}x-cold`,
        expectCount: COUNT,
      });

      // Measure "What is loaded now" AFTER the 5K archive: must NOT have grown!
      const loadedAfter = await runArchive(page, dir, {
        spanSteps: 0,
        rate: 1,
        label: `${rate}x-loaded-after`,
        expectCount: null,
      });
      const grew = loadedAfter.reportedMsgs !== loadedBefore.reportedMsgs;
      if (grew) timelineGrew = true;
      cold.loadedBefore = loadedBefore.reportedMsgs;
      cold.loadedAfter = loadedAfter.reportedMsgs;
      cold.timelineGrew = grew;
      results.push(cold);

      // Warm 5K archive immediately in the same session.
      const warm = await runArchive(page, dir, {
        spanSteps: 3,
        rate,
        label: `${rate}x-warm`,
        expectCount: COUNT,
      });
      const loadedAfterWarm = await runArchive(page, dir, {
        spanSteps: 0,
        rate: 1,
        label: `${rate}x-loaded-after-warm`,
        expectCount: null,
      });
      const grewWarm = loadedAfterWarm.reportedMsgs !== loadedAfter.reportedMsgs;
      if (grewWarm) timelineGrew = true;
      warm.loadedBefore = loadedAfter.reportedMsgs;
      warm.loadedAfter = loadedAfterWarm.reportedMsgs;
      warm.timelineGrew = grewWarm;
      results.push(warm);

      // At 4x, also verify Esc cancels mid-archive promptly with no download emitted.
      if (rate === 4) {
        downloadEvents.clear();
        await openArchivePopup(page);
        for (let i = 0; i < 3; i++) {
          await page.key("ArrowDown", "ArrowDown", 40);
          await sleep(40);
        }
        await page.throttle(4);
        await page.key("Enter", "Enter", 13);
        const hasLoading = (t) => /Loading messages/.test(t.replace(/[│╭╮╰╯─\s]+/g, " "));
        await page.waitFor(hasLoading, "archive loading for Esc cancel", 15000);
        const tEsc = Date.now();
        await page.key("Escape", "Escape", 27);
        await page.waitFor((t) => !hasLoading(t), "Esc closed archive popup", 15000);
        const cancelMs = Date.now() - tEsc;
        await page.throttle(1);
        await sleep(1500);
        escCancelResult = {
          cancelMs,
          downloadsAfterCancel: downloadEvents.size,
        };
      }
    } finally {
      await page.close();
    }
  }
} finally {
  rmSync(downloadRoot, { recursive: true, force: true });
  ws.close();
}

console.log("\n| Run | CPU | Wall (s) | Longest task (ms) | Tasks >= 200ms | Tasks >= 500ms | Max 50ms timer late (ms) | Wasm MiB (before->peak->after) | JS heap (before->after) | File B (msgs) | rAFs (maxGap ms) | Progress ticks | Open room (before->after) |");
console.log("| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- | --- | --- | ---: | --- |");
for (const r of results) {
  console.log(
    `| ${r.label} | ${r.rate}x | ${r.wallSec} | ${r.longestTaskMs} | ${r.tasksGe200} | ${r.tasksGe500} | ${r.maxTimerLatenessMs} (${r.timerTicks}) | ${r.beforeWasmMiB}->${r.peakWasmMiB}->${r.afterWasmMiB} | ${r.beforeHeapMiB}->${r.afterHeapMiB} | ${r.fileBytes} (${r.reportedMsgs}) | ${r.rafCount} (${r.maxRafGapMs}) | ${r.progressTicks} | ${r.loadedBefore}->${r.loadedAfter} |`,
  );
}
console.log("\nBENCH_ARCHIVE_JSON=" + JSON.stringify({ results, escCancelResult, timelineGrew }));

if (timelineGrew) {
  console.error("FAIL  open room timeline grew during archive!");
  process.exit(1);
}
if (escCancelResult && escCancelResult.downloadsAfterCancel !== 0) {
  console.error("FAIL  cancelled archive still triggered a download!");
  process.exit(1);
}
console.log("PASS  bench-archive complete (open room timeline did not grow)");
