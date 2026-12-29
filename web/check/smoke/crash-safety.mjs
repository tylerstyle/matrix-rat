// What a tab that crashed, froze or stopped lets go of: microphone and sound, its locks, its syncs,
// so that the next tab can start. And how a session gets out of a damaged cache.

import { consoleLines, info, noted, ok, pageUrl, sessionUrl, sleep } from "./driver/run.mjs";
import { demoUrl, Page } from "./driver/page.mjs";
import { afterLogin, afterStart, isSyncedScreen } from "./driver/login.mjs";
import { stoppedItsSyncs, stopWhileSyncing, syncWords, WATCH_SYNCS } from "./driver/syncs.mjs";

// --- H4: browser-crash-safety (A7-8, A7-9, A1-7, A1-8, A1-9) ---------------------

export async function browserCrashSafety() {
  noted.secret("text", "CANARY_H4_SECRET", "CANARY_H4_OOM", "CANARY_H4_REJ");
  noted.secret("user", "@h4secret:evil.invalid");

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
          fieldGone: !document.getElementById('field'),
          hadSecretBefore,
          secretVal: sec?.value ?? 'x',
          secretDetached: !document.getElementById('field-secret') && sec?.isConnected === false,
          videoGone: !document.getElementById('video-overlay'),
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
        trapRes.fieldGone && trapRes.hadSecretBefore && trapRes.secretVal === "" &&
        trapRes.secretDetached && trapRes.videoGone &&
        trapRes.resetHiddenNoSession && /^[0-9]+$/.test(trapRes.crashLoop) &&
        tabBStarted && tabBElapsed < 15000,
        `before=${JSON.stringify(beforeLocks)}, after=${JSON.stringify(afterLocks)}, detached=${trapRes.audioDetached}, audio=${trapRes.audioPlayingBefore}->${trapRes.audioPausedAfter}, overlay=${trapRes.overlayShown}, storedMatch=${trapRes.stored === trapRes.noteText}, noCanary=${noCanary}, fieldGone=${trapRes.fieldGone}, sec=${trapRes.hadSecretBefore}/${JSON.stringify(trapRes.secretVal)}/detached=${trapRes.secretDetached}, videoGone=${trapRes.videoGone}, resetHidden=${trapRes.resetHiddenNoSession}, loop=${JSON.stringify(trapRes.crashLoop)}, tabB=${tabBStarted} (${tabBElapsed}ms)`);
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
          fieldGone: !!fld && !fld.isConnected,
          barShown,
          activated: window.__swActivated || 0,
          deadWasmClickCalled,
        };
      })()`);
      ok("browser-crash-safety: unhandledrejection records stack-overflow without leaks and #bar-reload activates waiting SW in pure JS without dead Wasm",
        swCheck.overlayShown && swCheck.stored.includes("where: stack-overflow\n") &&
        !swCheck.stored.includes("CANARY_H4") && !swCheck.stored.includes("evil.invalid") &&
        swCheck.secretVal === "" && swCheck.fieldGone &&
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
      noted.secret("password", "bobpass");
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
        noted.kept(before.rec);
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
      await afterStart(blockedTab, "bob");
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
        await afterStart(noLocksResetTab, "bob");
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
        await afterStart(lateGrantTab, "bob");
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
      await afterStart(blockedTab, "bob");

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
        (await afterStart(blockedTab, "bob"));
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
        (await afterStart(blockedTab, "bob"));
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
      // Before Tab B loads, so that the trap check below sees every `/sync` end BEFORE
      // `mr.worker` is released.
      await tabB.cmd("Page.addScriptToEvaluateOnNewDocument", { source: WATCH_SYNCS });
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
        (await afterStart(tabB, "bob"));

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
      //     every running `/sync` must have ended BEFORE `mr.worker` releases, and
      //     even a freshly sent room message must trigger zero further `/sync` requests.
      const m1Res = await stopWhileSyncing(tabB, `(() => {
        window.dispatchEvent(new PromiseRejectionEvent("unhandledrejection", {
          promise: Promise.resolve(),
          reason: new Error("CANARY_H4_REJ"),
        }));
        return true;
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
      const syncsAfterTrap = await tabB.eval("window.__syncs?.all.length ?? -1");
      ok("browser-crash-safety: unhandledrejection in logged-in tab ends every /sync before releasing mr.worker and issues zero further /sync",
        stoppedItsSyncs(m1Res) && syncsAfterTrap === m1Res.started &&
        m1Res.overlayShown &&
        m1Res.note.includes("where: unhandled-rejection\n") &&
        !m1Res.note.includes("CANARY_H4_REJ"),
        JSON.stringify({ ...syncWords(m1Res), afterMessage: syncsAfterTrap, overlayShown: m1Res.overlayShown }));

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
    // With the locks gone, the tab's entry in mr.tab_owner takes their place: whether the page
    // may still write as that goes is told in smoke.gate. A full storage is one that takes no
    // such entry until the page is frozen.
    const hideLocksScript = `(() => {
      if (!location.protocol.startsWith("http")) return;
      Object.defineProperty(Navigator.prototype, "locks", { configurable: true, get: () => undefined });
      const remove = Storage.prototype.removeItem;
      Storage.prototype.removeItem = function (key) {
        const named = key === "mr.tab_owner" && this.getItem(key) !== null;
        remove.apply(this, arguments);
        if (!named) return;
        let may = true;
        try { indexedDB.open("mr-check"); } catch (_) { may = false; }
        this.setItem("smoke.gate", may ? "open" : "shut");
      };
      if (sessionStorage.getItem("smoke.full") === null) return;
      let full = true;
      document.addEventListener("freeze", () => { full = false; }, true);
      const set = Storage.prototype.setItem;
      Storage.prototype.setItem = function (key) {
        if (full && key === "mr.tab_owner") throw new DOMException("full", "QuotaExceededError");
        return set.apply(this, arguments);
      };
    })()`;
    const noLockA = await Page.open("h4-nolocks-a", "", 1280, 800);
    let noLockB = null;
    let over = null;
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
        gate: localStorage.getItem('smoke.gate'),
      }))()`);
      ok("browser-crash-safety: A1-8/L1/Nit5 navigator.locks=undefined keeps one-tab warning, heartbeats mr.tab_owner, hands off cleanly, and cleans keys on exit once nothing new is written",
        tabAReady && fallbackLogsAfter > fallbackLogsBefore &&
        tabAState.barNote === "Open matrix-rat in one tab only" &&
        /^[0-9a-f]{16}:[0-9]+$/.test(tabAState.owner) &&
        choice?.shown && choice.text.includes("open in another tab or window") &&
        choice.button === "Use here" && !choice.grid &&
        !!tabAStopped?.shown && tabBReady &&
        keysAfterExit.owner === null && keysAfterExit.bus === null && keysAfterExit.gate === "shut",
        `fallbackLogs=${fallbackLogsAfter - fallbackLogsBefore}, barNote=${tabAState.barNote}, owner=${tabAState.owner}, keysAfterExit=${JSON.stringify(keysAfterExit)}`);

      // Tab A stopped as Tab B took over. One tap on its Reload takes the session back here,
      // too; loaded again without that tap, a tab asks.
      await noLockB.navigate(sessionUrl);
      const tabBRunsAgain = await noLockB.waitText("Log in to Matrix", 30000);
      await noLockA.tapReload();
      const tabABack = await noLockA.waitText("Log in to Matrix", 30000);
      const tabBStopped = await noLockB.waitOverlay((o) => o.shown && o.text.includes("this page stopped"),
        "Tab B stopped by the tap on Tab A's Reload", 15000);
      await noLockB.newDocument(() => noLockB.cmd("Page.reload"));
      const tabBAsks = await noLockB.waitOverlay((o) => o.shown && o.button !== null, "Use here after a reload by hand", 15000);
      const tabAStays = !(await noLockA.overlay()).shown;
      await noLockA.navigate("about:blank");
      ok("browser-crash-safety: without Web Locks, one tap on the stopped tab's Reload takes the session back, and a reload by hand asks",
        tabBRunsAgain && tabABack && !!tabBStopped?.shown && tabBAsks?.button === "Use here" && tabAStays,
        `B ran=${tabBRunsAgain}, A back=${tabABack}, B stopped=${!!tabBStopped?.shown}, B asks=${tabBAsks?.button ?? "nothing"}, A stays=${tabAStays}`);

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

      // Awake again, a tab has the session only while mr.tab_owner still names it. Here nobody
      // took over: its own entry is there, and it goes on. (Another tab of its window lies
      // over it: a page in front is not frozen.)
      const owner = () => noLockB.eval("localStorage.getItem('mr.tab_owner')");
      const frozenLines = () => consoleLines.filter((l) => l.endsWith("matrix-rat: page frozen: paused sync")).length;
      await noLockB.eval("localStorage.removeItem('mr.tab_owner')");
      await noLockB.cmd("Page.bringToFront");
      await noLockB.navigate(sessionUrl);
      const startedAgain = await noLockB.waitText("Log in to Matrix", 30000);
      const ownId = ((await owner()) ?? "").split(":")[0];
      over = await Page.open("h4-nolocks-c", new URL("manifest.webmanifest", sessionUrl).href, 1280, 800,
        "dark", noLockA.browserContextId, false);
      await over.cmd("Page.bringToFront");
      await noLockB.cmd("Emulation.setFocusEmulationEnabled", { enabled: false });
      const frozenBefore = frozenLines();
      await noLockB.cmd("Page.setWebLifecycleState", { state: "frozen" });
      await sleep(500);
      await noLockB.cmd("Page.setWebLifecycleState", { state: "active" });
      await sleep(4500);
      const goesOn = !(await noLockB.overlay()).shown;
      const sameOwner = ((await owner()) ?? "").startsWith(`${ownId}:`);
      const frozenOnce = frozenLines() - frozenBefore;
      ok("browser-crash-safety: without Web Locks, a tab that wakes and finds its own entry goes on",
        startedAgain && /^[0-9a-f]{16}$/.test(ownId) && frozenOnce === 1 && goesOn && sameOwner,
        `started=${startedAgain}, frozen=${frozenOnce}, goesOn=${goesOn}, sameOwner=${sameOwner}`);

      // And here another tab took over while it was frozen and was closed, which leaves nobody
      // named. (The entry is taken away by hand: another tab would start only once it is old.)
      await noLockB.cmd("Page.setWebLifecycleState", { state: "frozen" });
      await sleep(500);
      const frozenTwice = frozenLines() - frozenBefore;
      await over.eval("localStorage.removeItem('mr.tab_owner')");
      await noLockB.cmd("Page.setWebLifecycleState", { state: "active" });
      const movedOn = (o) => o.shown && o.text.includes("moved to another tab");
      const wokeStopped = await noLockB.waitOverlay(movedOn, "the waking tab's stop with nobody named", 10000);
      const ownerLeft = await owner();
      ok("browser-crash-safety: without Web Locks, a tab that wakes and finds nobody named stops, and names itself no more",
        frozenTwice === 2 && !!wokeStopped && movedOn(wokeStopped) && ownerLeft === null,
        `frozen=${frozenTwice}, stopped=${!!wokeStopped?.shown}, nobodyNamed=${ownerLeft === null}`);

      // The same without a freeze the page is told of (Safari and Firefox tell of none): the
      // next heartbeat finds its entry gone.
      await noLockB.cmd("Page.bringToFront");
      await noLockB.navigate(sessionUrl);
      const runsAgain = await noLockB.waitText("Log in to Matrix", 30000);
      await over.eval("localStorage.removeItem('mr.tab_owner')");
      const beatStopped = await noLockB.waitOverlay(movedOn, "the stop at the next heartbeat", 10000);
      const ownerAfterBeat = await owner();
      ok("browser-crash-safety: without Web Locks, a running tab whose entry is gone stops at its next heartbeat",
        runsAgain && !!beatStopped && movedOn(beatStopped) && ownerAfterBeat === null,
        `runs=${runsAgain}, stopped=${!!beatStopped?.shown}, nobodyNamed=${ownerAfterBeat === null}`);

      // A tab that could not write its entry yet (a full storage) is frozen, and then there is
      // room. Asked meanwhile who has the session, it neither answers nor writes its entry
      // now: awake again it would take that for its own, whoever took over in between. (A page
      // frozen by DevTools still hears what it is asked, as a real one does before `resume`.)
      await noLockB.cmd("Page.bringToFront");
      await noLockB.eval("sessionStorage.setItem('smoke.full', '1'); true");
      await noLockB.navigate(sessionUrl);
      const runsUnnamed = (await noLockB.waitText("Log in to Matrix", 30000)) && (await owner()) === null;
      await over.cmd("Page.bringToFront");
      const frozenThen = frozenLines();
      await noLockB.cmd("Page.setWebLifecycleState", { state: "frozen" });
      await sleep(500);
      const answers = await over.eval(`new Promise((done) => {
        const channel = new BroadcastChannel("mr.tab");
        let answers = 0;
        channel.onmessage = (ev) => { if (String(ev.data).startsWith("alive:")) answers += 1; };
        channel.postMessage("probe:0123456789abcdef");
        setTimeout(() => { channel.close(); done(answers); }, 1000);
      })`);
      const namedAsleep = await owner();
      await noLockB.cmd("Page.setWebLifecycleState", { state: "active" });
      const unnamedStopped = await noLockB.waitOverlay(movedOn, "the waking tab's stop with no entry of its own", 10000);
      ok("browser-crash-safety: without Web Locks, a frozen tab answers nobody and writes no entry, and stops when it wakes with none",
        runsUnnamed && frozenLines() - frozenThen === 1 && answers === 0 && namedAsleep === null &&
          !!unnamedStopped && movedOn(unnamedStopped) && (await owner()) === null,
        `runs=${runsUnnamed}, frozen=${frozenLines() - frozenThen}, answers=${answers}, named=${namedAsleep !== null}, stopped=${!!unnamedStopped?.shown}`);
    } finally {
      if (over) await over.close().catch(() => {});
      if (noLockB) await noLockB.close().catch(() => {});
      await noLockA.close().catch(() => {});
    }

    // 5. A start that fails once its worker has begun (here the text field is missing): the
    //    page lets go of its locks when the worker has ended, and writes nothing from then on.
    const failing = await Page.open("start-fails", "", 1280, 800);
    try {
      await failing.cmd("Page.addScriptToEvaluateOnNewDocument", { source: `(() => {
        const get = Document.prototype.getElementById;
        Document.prototype.getElementById = function (id) { return id === "field-text" ? null : get.call(this, id); };
        window.__released = [];
        const ask = LockManager.prototype.request;
        LockManager.prototype.request = function (name, options, hold) {
          return ask.call(this, name, options, (lock) => {
            const held = hold(lock);
            if (lock && String(name).startsWith("mr.")) Promise.resolve(held).then(() => {
              let may = true;
              try { indexedDB.open("mr-check"); } catch (_) { may = false; }
              window.__released.push([name, may]);
            });
            return held;
          });
        };
      })()` });
      await failing.navigate(sessionUrl);
      const said = await failing.waitOverlay((o) => o.shown && o.text.includes("could not start"), "a start that fails", 30000);
      let released = [];
      for (let n = 0; n < 50 && released.length < 2; n++) {
        await sleep(100);
        released = await failing.eval("window.__released");
      }
      ok("browser-crash-safety: a start that fails lets go of its locks only once it writes nothing more",
        !!said?.shown && released.length === 2 && released.every(([, may]) => !may),
        `said=${!!said?.shown}, released=${JSON.stringify(released)}`);
    } finally {
      await failing.close().catch(() => {});
    }
  }
}
