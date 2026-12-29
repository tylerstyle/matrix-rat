// Large files, sent and saved: the app's memory never shrinks, so they must pass it in pieces.
// Choosing files and dropping them is in files.mjs.

import { createCipheriv, createHash, randomBytes } from "node:crypto";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { downloadsDir, info, noted, ok, sessionUrl, sleep } from "./driver/run.mjs";
import { send, waitEvent } from "./driver/devtools.mjs";
import { Page } from "./driver/page.mjs";
import { afterLogin, afterStart, isSyncedScreen, putAwayOffers } from "./driver/login.mjs";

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
export async function sendMemory() {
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
    noted.secret("password", "bobpass");
    bobAuth = (await cs("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user: "bob" },
      password: "bobpass",
      initial_device_display_name: "smoke send-memory setup",
    })).json;
    const bobToken = bobAuth?.access_token;
    noted.answered(bobAuth);
    roomId = (await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Send Memory Room",
      preset: "private_chat",
      initial_state: [{
        type: "m.room.encryption",
        state_key: "",
        content: { algorithm: "m.megolm.v1.aes-sha2" },
      }],
    })).json?.room_id;
    if (roomId) noted.named("room", roomId);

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
      noted.kept(sess.r);
    }
    if (sess?.p) noted.secret("passphrase", sess.p);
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
export async function bigUpload() {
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
  noted.named("name", NAME);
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
      noted.secret("password", password);
      const auth = (await cs("POST", "/_matrix/client/v3/login", null, {
        type: "m.login.password",
        identifier: { type: "m.id.user", user },
        password,
        initial_device_display_name: "smoke big-upload setup",
      })).json;
      noted.answered(auth);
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
    if (roomId) noted.named("room", roomId);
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
        noted.kept(kept.r);
      }
      if (kept?.p) noted.secret("passphrase", kept.p);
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
}

// --- 5a-5c2. A file from the server passes the app in pieces (download-memory) -------

// A file to save or to play is not held whole in the app's memory, which never shrinks:
// it goes through it in pieces, and those wait in Blobs until all came and the check sum
// of an encrypted one fitted. Bob's session here, in a room of its own with files a setup
// device sent. Checked:
// a 50 MB encrypted file is saved byte for byte while the wasm memory hardly grows, and
// an unencrypted one whose last piece is short too; of a file, and of a video, with one
// bit wrong nothing gets an address or is put together, and the user reads what went
// wrong; a video given up in the middle, and one under way when another tab takes the session
// over, leave no request, no address and no piece behind; a video that came in pieces
// plays, and is saved from the player byte for byte; and a page a sender dressed up as a
// file or a video gets no type a browser would run. SMOKE_MEMORY_MB: another size.
export async function downloadMemory() {
  const homeserver = new URL(sessionUrl).origin;
  const b64url = (buf) => buf.toString("base64").replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  const b64std = (buf) => buf.toString("base64").replace(/=+$/, "");
  const sha256 = (buf) => createHash("sha256").update(buf).digest();
  const mb = (bytes) => `${(bytes / 1e6).toFixed(1)} MB`;
  const cs = async (method, path, token, body, type = "application/json") => {
    const headers = {};
    if (token) headers.Authorization = `Bearer ${token}`;
    if (body !== undefined) headers["Content-Type"] = type;
    const res = await fetch(`${homeserver}${path}`, {
      method,
      headers,
      body: body === undefined || Buffer.isBuffer(body) ? body : JSON.stringify(body),
    });
    const json = await res.json().catch(() => null);
    return { ok: res.ok, status: res.status, json };
  };
  // The page's wasm memories; every Blob made, whether it still lives and whether it was
  // put together from others; the downloads from the server, and whether they were
  // aborted; every address given to a Blob.
  const MEMORY_WATCH = `(() => {
    const log = window.__mrMem = { wasmPeak: 0, fetches: [], urls: [] };
    const memories = [];
    const OrigMemory = WebAssembly.Memory;
    function TrackedMemory(desc) {
      const mem = new OrigMemory(desc);
      memories.push(mem);
      return mem;
    }
    TrackedMemory.prototype = OrigMemory.prototype;
    WebAssembly.Memory = TrackedMemory;
    const keep = (res) => {
      const inst = res && res.instance ? res.instance : res;
      const mem = inst && inst.exports && inst.exports.memory;
      if (mem instanceof OrigMemory && !memories.includes(mem)) memories.push(mem);
      return res;
    };
    const origInst = WebAssembly.instantiate;
    WebAssembly.instantiate = function () { return origInst.apply(this, arguments).then(keep); };
    const origStreaming = WebAssembly.instantiateStreaming;
    if (origStreaming) {
      WebAssembly.instantiateStreaming = function () { return origStreaming.apply(this, arguments).then(keep); };
    }
    log.wasm = () => memories.reduce((m, mem) => Math.max(m, mem.buffer.byteLength), 0);
    setInterval(() => { log.wasmPeak = Math.max(log.wasmPeak, log.wasm()); }, 20);

    const blobs = [];
    const OrigBlob = window.Blob;
    function TrackedBlob(parts, options) {
      const blob = new OrigBlob(parts || [], options || {});
      const whole = !!parts && parts.length > 0 && Array.from(parts).every((part) => part instanceof OrigBlob);
      blobs.push({ ref: new WeakRef(blob), size: blob.size, type: blob.type, whole });
      return blob;
    }
    TrackedBlob.prototype = OrigBlob.prototype;
    window.Blob = TrackedBlob;
    // Those of a megabyte at least together count: pictures of the page are smaller.
    log.living = () => blobs.filter((b) => b.ref.deref()).reduce((sum, b) => sum + b.size, 0);
    log.made = () => ({
      pieces: blobs.filter((b) => !b.whole && b.size > 0 && b.type === "").length,
      largest: blobs.filter((b) => !b.whole && b.type === "").reduce((m, b) => Math.max(m, b.size), 0),
      wholes: blobs.filter((b) => b.whole).map((b) => ({ size: b.size, type: b.type })),
    });

    const origFetch = window.fetch.bind(window);
    window.fetch = function (input, init) {
      const url = typeof input === "string" ? input : (input && input.url) || "";
      const signal = (init && init.signal) || (input && typeof input === "object" && input.signal) || null;
      if (/\\/media\\/(?:v3\\/)?download\\//.test(url)) {
        const one = { aborted: !!signal && signal.aborted };
        log.fetches.push(one);
        if (signal) signal.addEventListener("abort", () => { one.aborted = true; }, { once: true });
      }
      return origFetch(input, init);
    };
    const create = URL.createObjectURL;
    URL.createObjectURL = function (object) {
      const url = create.call(URL, object);
      log.urls.push({ type: (object && object.type) || "", size: (object && object.size) || 0 });
      return url;
    };
  })();`;
  const SIZE = Math.round(Number(process.env.SMOKE_MEMORY_MB || 50) * 1e6);
  const big = randomBytes(SIZE);
  // Some pieces of 512 KiB and a short one.
  const plain = randomBytes(3 * 512 * 1024 + 4321);
  const wrong = randomBytes(2_000_000);
  const slow = Buffer.concat([
    Buffer.from([0x1a, 0x45, 0xdf, 0xa3, 0x9f, 0x42, 0x82, 0x84]),
    Buffer.from("webm"),
    randomBytes(20_000_000),
  ]);
  const html = Buffer.from("<html><script>document.title = 'ran'</script></html>");
  const names = {
    big: "dm-big.bin", plain: "dm-plain.bin", wrong: "dm-wrong.bin", page: "dm-page.html",
    clip: "dm-clip.webm", wrongClip: "dm-wrong.webm", slow: "dm-slow.webm", dressed: "dm-dressed.webm",
  };
  noted.named("name", ...Object.values(names), "Download Memory Room");

  let bobToken = null;
  let roomId = null;
  let taker = null;
  const genPage = await Page.open("dm-gen", "about:blank", 640, 480, "dark");
  const page = await Page.open("download-memory", null, 1280, 900, "dark");
  const throttle = (bytes) => page.cmd("Network.emulateNetworkConditions",
    { offline: false, latency: 0, downloadThroughput: bytes, uploadThroughput: -1 });
  try {
    const clipB64 = await genPage.eval(`(async () => {
      const c = document.createElement("canvas");
      c.width = 320;
      c.height = 240;
      const ctx = c.getContext("2d");
      const rec = new MediaRecorder(c.captureStream(15), { mimeType: "video/webm;codecs=vp8" });
      const chunks = [];
      rec.ondataavailable = (e) => { if (e.data && e.data.size > 0) chunks.push(e.data); };
      const stopped = new Promise((resolve) => { rec.onstop = resolve; });
      rec.start();
      for (let i = 0; i < 20; i++) {
        ctx.fillStyle = i % 2 === 0 ? "#24476b" : "#c85a32";
        ctx.fillRect(0, 0, c.width, c.height);
        await new Promise((r) => setTimeout(r, 100));
      }
      rec.stop();
      await stopped;
      const buf = new Uint8Array(await new Blob(chunks).arrayBuffer());
      let bin = "";
      for (let i = 0; i < buf.length; i++) bin += String.fromCharCode(buf[i]);
      return btoa(bin);
    })()`);
    await genPage.close().catch(() => {});
    // The clip, with an element players skip (EBML's Void) behind it: 6 MB, so many pieces.
    const padding = Buffer.alloc(6_000_000, 0x5a);
    const voidHead = Buffer.from([0xec, 0x01, 0, 0, 0, 0, 0, 0, 0]);
    voidHead.writeUIntBE(padding.length, 3, 6);
    const clip = Buffer.concat([Buffer.from(clipB64 || "", "base64"), voidHead, padding]);

    noted.secret("password", "bobpass");
    const auth = (await cs("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user: "bob" },
      password: "bobpass",
      initial_device_display_name: "smoke download-memory setup",
    })).json;
    bobToken = auth?.access_token ?? null;
    if (bobToken) noted.secret("token", bobToken);
    if (auth?.device_id) noted.named("device", auth.device_id);
    if (auth?.user_id) noted.named("user", auth.user_id);
    roomId = (await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Download Memory Room",
      preset: "private_chat",
    })).json?.room_id ?? null;
    if (roomId) noted.named("room", roomId);
    // `spoil`: one bit of what the server has is not what the check sum is over.
    const post = async (name, bytes, { mime, encrypted = true, spoil = false }) => {
      let file = null;
      let body = bytes;
      if (encrypted) {
        const key = randomBytes(32);
        const iv = Buffer.concat([randomBytes(8), Buffer.alloc(8)]);
        const cipher = createCipheriv("aes-256-ctr", key, iv);
        body = Buffer.concat([cipher.update(bytes), cipher.final()]);
        noted.secret("key", b64url(key));
        file = {
          key: { kty: "oct", key_ops: ["encrypt", "decrypt"], alg: "A256CTR", k: b64url(key), ext: true },
          iv: b64std(iv),
          hashes: { sha256: b64std(sha256(body)) },
          v: "v2",
        };
        if (spoil) body[body.length - 1] ^= 1;
      }
      const url = (await cs("POST", `/_matrix/media/v3/upload?filename=${encodeURIComponent(name)}`,
        bobToken, body, "application/octet-stream")).json?.content_uri;
      if (!url) return false;
      noted.named("medium", url.replace(/^mxc:\/\/[^/]+\//, ""));
      return (await cs("PUT",
        `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/send/m.room.message/${encodeURIComponent(name)}`,
        bobToken, {
          msgtype: name.endsWith(".webm") ? "m.video" : "m.file",
          body: name,
          ...(file ? { file: { ...file, url } } : { url }),
          info: { mimetype: mime, size: bytes.length },
        })).ok;
    };
    const posted = !!roomId && clip.length > padding.length + 1000 && [
      await post(names.big, big, { mime: "application/octet-stream" }),
      await post(names.plain, plain, { mime: "application/octet-stream", encrypted: false }),
      await post(names.wrong, wrong, { mime: "application/octet-stream", spoil: true }),
      await post(names.page, html, { mime: "text/html" }),
      await post(names.clip, clip, { mime: "video/webm" }),
      await post(names.wrongClip, clip, { mime: "video/webm", spoil: true }),
      await post(names.slow, slow, { mime: "video/webm" }),
      await post(names.dressed, html, { mime: "text/html" }),
    ].every(Boolean);

    await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: MEMORY_WATCH });
    await page.navigate(sessionUrl);
    await page.waitText("Log in to Matrix", 60000);
    await page.clearField();
    await page.type(homeserver);
    await page.key("Tab", "Tab", 9);
    await page.type("bob");
    await page.key("Tab", "Tab", 9);
    await page.type("bobpass");
    await page.key("Enter", "Enter", 13);
    const synced = await page.waitFor((t) => isSyncedScreen(t), "synced session for download-memory", 60000) &&
      (await afterLogin(page, "bob"));
    const kept = await page.eval(`(() => {
      let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
      return { r, p: localStorage.getItem('mr.passphrase') };
    })()`);
    if (kept?.r) {
      noted.kept(kept.r);
    }
    if (kept?.p) noted.secret("passphrase", kept.p);
    await page.key("k", "KeyK", 75, 2);
    await page.type("download memory");
    await page.waitFor(
      (t) => t.split("\n").slice(3).some((l) => l.slice(0, 26).toLowerCase().includes("download me")),
      "filtered download memory room",
      30000,
    );
    await page.key("Enter", "Enter", 13);
    const opened = synced && (await page.waitText(names.dressed, 30000));
    ok("download-memory: the files are in the room", posted && opened, `posted=${posted} opened=${opened}`);
    if (downloadsDir) {
      await send("Browser.setDownloadBehavior", {
        behavior: "allow",
        browserContextId: page.browserContextId,
        downloadPath: downloadsDir,
        eventsEnabled: true,
      });
    } else {
      info("download-memory: no SMOKE_DOWNLOADS folder: what is saved is not compared");
    }

    const state = () => page.eval(`(() => {
      const log = window.__mrMem;
      return { wasm: log.wasm(), wasmPeak: log.wasmPeak, fetches: log.fetches.slice(), urls: log.urls.slice(),
        living: log.living(), ...log.made() };
    })()`);
    const waitState = async (pred, timeout) => {
      const end = Date.now() + timeout;
      let s = null;
      while (Date.now() < end) {
        s = await state().catch(() => null);
        if (s && pred(s)) return { ...s, met: true };
        await sleep(50);
      }
      return { ...(s ?? {}), met: false };
    };
    // What of the page's Blobs nothing refers to any more is let go of now. (Those of more
    // than a megabyte in all are files; the page's pictures are far smaller.)
    const living = async () => {
      let left = -1;
      for (let i = 0; i < 20; i++) {
        await page.cmd("HeapProfiler.collectGarbage");
        await sleep(100);
        left = (await state()).living;
        if (left < 1e6) break;
      }
      return left;
    };
    const video = () => page.eval(`(() => {
      const overlay = document.getElementById("video-overlay");
      const player = document.getElementById("video-player");
      return {
        shown: !overlay.hidden,
        failed: overlay.classList.contains("mr-video-failed"),
        message: document.getElementById("video-message").textContent,
        width: player.videoWidth,
        at: player.currentTime,
        ended: player.ended,
      };
    })()`);
    const waitVideo = async (pred, timeout) => {
      const end = Date.now() + timeout;
      let v = null;
      while (Date.now() < end) {
        v = await video().catch(() => null);
        if (v && pred(v)) return { ...v, met: true };
        await sleep(100);
      }
      return { ...(v ?? {}), met: false };
    };
    const closeVideo = async () => {
      await page.key("Escape", "Escape", 27);
      return (await waitVideo((v) => !v.shown, 8000)).met;
    };
    const click = async (name) => {
      const at = await page.find(name, 26);
      if (at) await page.click(at[0], at[1]);
      return !!at;
    };
    const finished = (timeout) => waitEvent(
      "Browser.downloadProgress",
      (d) => d.params.state === "completed" || d.params.state === "canceled",
      timeout,
    ).catch(() => null);
    const savedHash = (name) => {
      const path = join(downloadsDir, name);
      const hash = existsSync(path) ? sha256(readFileSync(path)).toString("hex") : null;
      rmSync(path, { force: true });
      return hash;
    };
    const askToSave = async (name) => {
      if (!(await click(name))) return false;
      await sleep(100);
      await page.key("m", "KeyM", 77, 0, "m");
      if (!(await page.waitText("Download original", 5000))) return false;
      const entry = await page.find("Download original", 26);
      if (entry) await page.click(entry[0], entry[1]);
      return !!entry;
    };
    const save = async (name, timeout = 180000) => {
      const done = finished(timeout);
      if (!(await askToSave(name))) return { asked: false };
      const end = await done;
      return { asked: true, end: end?.state ?? null, hash: end ? savedHash(name) : null };
    };

    if (opened && downloadsDir) {
      await sleep(3000);
      const before = await state();
      const began = Date.now();
      const saved = await save(names.big);
      const took = ((Date.now() - began) / 1000).toFixed(1);
      const after = await state();
      const growth = Math.max(after.wasm, after.wasmPeak) - before.wasm;
      info(`download-memory: ${mb(SIZE)} encrypted saved in ${took} s; wasm memory ${mb(before.wasm)} before, ` +
        `${mb(after.wasm)} after; ${after.pieces - before.pieces} pieces, the largest ${after.largest} bytes`);
      ok(`download-memory: a ${mb(SIZE)} encrypted file is saved byte for byte`,
        saved.end === "completed" && saved.hash === sha256(big).toString("hex"),
        JSON.stringify({ asked: saved.asked, end: saved.end, same: saved.hash === sha256(big).toString("hex") }));
      ok("download-memory: the wasm memory grows by 3 MB at most for it", growth <= 3e6, `+${mb(growth)}`);

      const savedPlain = await save(names.plain, 30000);
      ok("download-memory: an unencrypted file with a short last piece is saved byte for byte",
        savedPlain.end === "completed" && savedPlain.hash === sha256(plain).toString("hex"),
        JSON.stringify({ end: savedPlain.end, same: savedPlain.hash === sha256(plain).toString("hex") }));

      const urls = (await state()).urls.length;
      const savedPage = await save(names.page, 30000);
      const pageUrls = (await state()).urls.slice(urls).filter((u) => u.size === html.length);
      ok("download-memory: a page sent as a file is saved without a type a browser would run",
        savedPage.end === "completed" && savedPage.hash === sha256(html).toString("hex") &&
          pageUrls.length === 1 && pageUrls[0].type === "application/octet-stream",
        JSON.stringify({ end: savedPage.end, urls: pageUrls }));
    }

    if (opened) {
      // One bit is wrong, in the last piece.
      const before = await state();
      const asked = await askToSave(names.wrong);
      const said = asked && (await page.waitText("Could not save: the download failed", 30000));
      await sleep(1500);
      const after = await state();
      const downloaded = !!downloadsDir && savedHash(names.wrong) !== null;
      ok("download-memory: a file whose check sum does not fit is not put together, gets no address, and says so",
        said && after.pieces > before.pieces && after.wholes.length === before.wholes.length &&
          !after.urls.slice(before.urls.length).some((u) => u.size >= 1e6) && !downloaded,
        JSON.stringify({ asked, said, pieces: after.pieces - before.pieces,
          wholes: after.wholes.slice(before.wholes.length), downloaded }));

      const beforeClip = await state();
      await click(names.wrongClip);
      const failed = await waitVideo((v) => v.shown && v.failed, 30000);
      const afterClip = await state();
      ok("download-memory: nor is a video, and the player says it could not be decrypted",
        failed.met && failed.message.includes("Could not download or decrypt this video") &&
          afterClip.pieces > beforeClip.pieces && afterClip.wholes.length === beforeClip.wholes.length &&
          !afterClip.urls.slice(beforeClip.urls.length).some((u) => u.size >= 1e6 || u.type.startsWith("video/")),
        JSON.stringify({ message: failed.message, pieces: afterClip.pieces - beforeClip.pieces,
          wholes: afterClip.wholes.slice(beforeClip.wholes.length) }));
      await closeVideo();

      const beforePlay = await state();
      await click(names.clip);
      const playing = await waitVideo((v) => v.shown && !v.failed && v.width === 320 && (v.at > 0 || v.ended), 30000);
      const afterPlay = await state();
      const played = afterPlay.urls.slice(beforePlay.urls.length).filter((u) => u.type.startsWith("video/"));
      ok("download-memory: a video that came in many pieces plays",
        playing.met && afterPlay.pieces - beforePlay.pieces >= 12 &&
          played.length === 1 && played[0].type === "video/webm" && played[0].size === clip.length,
        JSON.stringify({ playing, pieces: afterPlay.pieces - beforePlay.pieces, played }));
      if (downloadsDir) {
        const done = finished(30000);
        await page.key("s", "KeyS", 83);
        const end = (await done)?.state ?? null;
        const hash = savedHash(names.clip);
        ok("download-memory: and is saved from the player byte for byte, without another request",
          end === "completed" && hash === sha256(clip).toString("hex") &&
            (await state()).fetches.length === afterPlay.fetches.length,
          JSON.stringify({ end, same: hash === sha256(clip).toString("hex") }));
      }
      await closeVideo();

      const beforeDressed = await state();
      await click(names.dressed);
      const refused = await waitVideo((v) => v.shown && v.failed, 30000);
      const dressed = (await state()).urls.slice(beforeDressed.urls.length).filter((u) => u.size === html.length);
      ok("download-memory: a page sent as a video reaches the player without a type of its sender's",
        refused.met && dressed.length === 1 && dressed[0].type === "",
        JSON.stringify({ message: refused.message, dressed }));
      await closeVideo();
      info(`download-memory: the page's Blobs before the slow video: ${mb(await living())}`);

      // In the middle of a slow video.
      const underWay = async () => {
        const base = await living();
        const start = await state();
        // Its 20 MB take over a minute so. The waits for the other tab are over before, or
        // have failed by themselves: it is still under way when what ends it comes, however
        // busy the machine is.
        await throttle(300_000);
        await click(names.slow);
        const half = await waitState((s) => s.pieces >= start.pieces + 4, 40000);
        return { base, start, half };
      };
      // The pieces that came were there, or nothing would be proved by their going.
      const wasHeld = (one) => one.half.met && one.half.living - one.start.living >= 3 * 512 * 1024;
      const nothingLeft = (start, end) => end.fetches.length === start.fetches.length + 1 &&
        end.fetches.at(-1).aborted && end.wholes.length === start.wholes.length &&
        !end.urls.slice(start.urls.length).some((u) => u.size >= 1e6);
      const summary = (one, end, left) => JSON.stringify({
        half: one.half.met, pieces: end.pieces - one.start.pieces, held: one.half.living - one.start.living,
        fetches: end.fetches.slice(one.start.fetches.length), wholes: end.wholes.length - one.start.wholes.length,
        left, before: one.base,
      });

      const given = await underWay();
      const closed = await closeVideo();
      const aborted = await waitState((s) => s.fetches.at(-1)?.aborted === true, 5000);
      await throttle(-1);
      await sleep(1000);
      const leftOver = await living();
      const afterGiven = await state();
      ok("download-memory: a video given up in the middle leaves no request, no address and no piece behind",
        wasHeld(given) && closed && aborted.met &&
          nothingLeft(given.start, afterGiven) && leftOver - given.base < 512 * 1024,
        summary(given, afterGiven, leftOver));

      // Another tab takes the session over, and this page stops.
      const taken = await underWay();
      taker = await Page.open("dm-taker", sessionUrl, 1280, 800, "dark", page.context);
      const elsewhere = await taker.waitOverlay((o) => o.shown && o.button !== null, "Use here");
      await taker.clickOverlayButton();
      const stopped = await page.waitOverlay((o) => o.shown, "the page's stop");
      await waitState((s) => s.fetches.at(-1)?.aborted === true, 5000);
      await throttle(-1);
      const leftAfter = await living();
      const afterTaken = await state();
      ok("download-memory: nor does one that is under way when another tab takes the session over",
        wasHeld(taken) && !!elsewhere?.shown && !!stopped?.shown && nothingLeft(taken.start, afterTaken) &&
          leftAfter - taken.base < 512 * 1024,
        summary(taken, afterTaken, leftAfter));
    }
  } finally {
    await throttle(-1).catch(() => {});
    await genPage.close().catch(() => {});
    await taker?.close().catch(() => {});
    await page.close().catch(() => {});
    if (bobToken) {
      if (roomId) {
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, bobToken, {}).catch(() => {});
      }
      await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
    }
  }
}
