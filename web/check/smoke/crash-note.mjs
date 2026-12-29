// What somebody sees when the app crashes: the crash window, the note it keeps, and the next start.
// A faked crash first, then a real one, for which the page must be built with `test-crash-hook`
// (smoke.sh does it). What a crash must let go of is in crash-safety.mjs.

import { consoleLines, info, noted, ok, pageUrl, sessionUrl, sleep, watch } from "./driver/run.mjs";
import { expectedFailures } from "./driver/network.mjs";
import { eventListeners, send } from "./driver/devtools.mjs";
import { demoUrl, Page } from "./driver/page.mjs";
import { afterLogin, afterStart, isSyncedScreen } from "./driver/login.mjs";
import { stoppedItsSyncs, stopWhileSyncing, syncWords, WATCH_SYNCS } from "./driver/syncs.mjs";

// --- H10: Local crash note (#overlay pure-JS scaffold + next-start surfacing + Doctor) ---

// Where a word still stands in a page: in its text (also cut into the grid's cells), in any
// attribute (labels, titles, alternatives) or in a field. Each place by the elements around it.
const placesOf = (page, word) => page.eval(`(() => {
  const word = ${JSON.stringify(word)};
  const place = (el) => {
    const path = [];
    for (let at = el; at && path.length < 3; at = at.parentElement) path.unshift(at.id ? "#" + at.id : at.localName);
    return path.join(" ");
  };
  return [...document.querySelectorAll("*")].filter((el) =>
    [...el.attributes].some((attr) => attr.value.includes(word)) ||
    (typeof el.value === "string" && el.value.includes(word)) ||
    (el.textContent.includes(word) && ![...el.children].some((child) => child.textContent.includes(word)))).map(place);
})()`);
// A crash with the emoji window open on a phone, over a message, with something searched for:
// nothing of the app is left on the page, only the crash window and the bar above it. `crash` is
// the text of an expression that lets the page crash.
async function crashWithEmojiWindow(name, crash) {
  const [written, sought] = ["zwetschgenkompott", "quittengelee"];
  const page = await Page.open(name, null, 390, 844);
  try {
    await page.cmd("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
    await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await page.navigate(demoUrl);
    await page.waitText("Rooms", 30000);
    await send("Browser.grantPermissions", {
      permissions: ["clipboardReadWrite", "clipboardSanitizedWrite"],
      origin: new URL(pageUrl).origin,
      browserContextId: page.browserContextId,
    });
    await page.key("3", "Digit3", 51, 1);
    await page.type(written);
    await page.waitText(written, 5000);
    await page.key("e", "KeyE", 69, 1);
    const until = async (expression) => {
      let is = false;
      for (let i = 0; i < 100 && !is; i++) {
        is = await page.eval(expression);
        if (!is) await sleep(50);
      }
      return is;
    };
    const middle = (selector) => page.eval(`(() => {
      const r = document.querySelector(${JSON.stringify(selector)})?.getBoundingClientRect() ?? new DOMRect();
      return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
    await until("!document.getElementById('emoji-overlay').hidden && !!document.querySelector('#emoji-scroll .mr-ep-cell')");
    await page.tap(...(await middle("#emoji-scroll .mr-ep-cell")));
    await until("document.getElementById('emoji-said').textContent !== ''");
    const said = await page.eval("document.getElementById('emoji-said').textContent");
    await page.tap(...(await middle("#emoji-search")));
    await page.type(sought);
    await until(`document.getElementById('emoji-search').value === ${JSON.stringify(sought)}`);
    await sleep(200);
    const words = [written, sought, ...(said ? [said] : [])];
    const before = {};
    for (const word of words) before[word] = await placesOf(page, word);
    await page.screenshot(`${name}-before.png`);
    const crashed = await page.eval(crash);
    // What still lives of the app draws once more.
    await page.eval("window.dispatchEvent(new Event('resize')); true");
    await sleep(400);
    const left = [];
    for (const word of words) left.push(...(await placesOf(page, word)));
    const after = await page.eval(`(() => ({
      body: [...document.body.children].map((el) => el.id || el.localName),
      shown: !document.getElementById('overlay').hidden,
      modal: document.querySelectorAll('[aria-modal]').length,
      focus: document.activeElement?.id ?? '',
      draft: !document.getElementById('overlay-draft').hidden,
    }))()`);
    await page.screenshot(`${name}-after.png`);
    let copied = null;
    if (after.draft) {
      await page.tap(...(await middle("#overlay-draft")));
      await until("document.getElementById('overlay-draft').textContent === 'Copied'");
      copied = await page.eval("navigator.clipboard.readText()");
    }
    const here = (word, id) => before[word].some((place) => place.includes(id));
    return {
      ok: here(written, "#emoji-draft-before") && here(written, "term") && here(sought, "#emoji-search") &&
        !!said && here(said, "#emoji-said") &&
        crashed && after.shown && left.length === 0 && JSON.stringify(after.body) === '["bar","overlay"]' &&
        after.modal === 0 && after.focus === "overlay-copy",
      // What "Copy unsent draft" gave, where it is offered.
      draftCopied: copied !== null && copied.startsWith(written),
      told: JSON.stringify({ before: Object.values(before), crashed, left, ...after, copied: copied !== null }),
    };
  } finally {
    await page.close().catch(() => {});
  }
}

// Run before a page's own scripts: a module that can end as after a real trap. Once `window.__gone`
// is set, everything the page asks of it throws, its listeners and timers too.
export const MODULE_GONE = "the module is gone (for the check)";
const MORTAL_MODULE = `(() => {
  const real = WebAssembly.instantiateStreaming;
  WebAssembly.instantiateStreaming = async (...args) => {
    const { instance, module } = await real.apply(WebAssembly, args);
    const exports = {};
    for (const [name, value] of Object.entries(instance.exports)) {
      exports[name] = typeof value !== "function" ? value : (...given) => {
        if (window.__gone) throw new WebAssembly.RuntimeError(${JSON.stringify(MODULE_GONE)});
        return value(...given);
      };
    }
    return { instance: { exports }, module };
  };
})()`;
// A crash while a phone's keyboard is open, which then goes with the text field: the crash window
// has the whole screen, whoever set the page's height before. `crash` is the text of an
// expression that ends the app.
async function crashWithKeyboard(name, [width, height], open, crash) {
  const page = await Page.open(name, null, width, height);
  try {
    await page.cmd("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 2, mobile: true });
    await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: MORTAL_MODULE });
    await page.navigate(demoUrl);
    await page.waitText("Rooms", 30000);
    await page.key("3", "Digit3", 51, 1);
    // As on an iPhone: only the visual viewport shrinks, and moves down a little.
    await page.eval(`(() => {
      window.__vv = { width: ${width}, height: ${open}, offsetTop: 12, offsetLeft: 0, scale: 1 };
      for (const prop of Object.keys(window.__vv)) {
        Object.defineProperty(visualViewport, prop, { configurable: true, get: () => window.__vv[prop] });
      }
      visualViewport.dispatchEvent(new Event("resize"));
    })()`);
    const measure = () => page.eval(`(() => {
      const box = (el) => { const r = el.getBoundingClientRect(); return { left: r.left, top: r.top, width: r.width, height: r.height }; };
      const shown = document.getElementById("overlay");
      return {
        body: box(document.body), window: box(shown), shown: !shown.hidden,
        keyboard: document.body.classList.contains("mr-kbd-open"),
        cut: shown.scrollHeight - shown.clientHeight,
        hidden: [...shown.querySelectorAll("button, a")].filter((el) => {
          const r = el.getBoundingClientRect();
          return r.width > 0 && document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2)?.closest("button, a") !== el;
        }).map((el) => el.id),
      };
    })()`);
    await sleep(300);
    const before = await measure();
    await page.eval(crash);
    await sleep(200);
    // The keyboard goes: once with the page moving first and no word of its last size, as an
    // iPhone's web app does at times, then with it.
    const states = [];
    for (const step of [{ offsetTop: 4 }, { offsetTop: 0, height }]) {
      await page.eval(`Object.assign(window.__vv, ${JSON.stringify(step)});
        visualViewport.dispatchEvent(new Event(${JSON.stringify("height" in step ? "resize" : "scroll")})); true`);
      await sleep(400);
      states.push(await measure());
    }
    await page.screenshot(`${name}.png`);
    const bar = await page.eval("document.getElementById('bar').getBoundingClientRect().height");
    const whole = (now) => now.shown && now.body.left === 0 && now.body.top === 0 && now.body.width === width &&
      now.body.height === height && Math.abs(now.window.top + now.window.height - height) < 1 && now.window.top <= bar + 40;
    return {
      ok: before.keyboard && before.body.height === open && !before.shown && states.every(whole),
      told: JSON.stringify({ before: before.body, after: states.map(({ body, window, cut, hidden }) => ({ body, window, cut, hidden })) }),
    };
  } finally {
    await page.close().catch(() => {});
  }
}

export async function crashNote() {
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

    // 4b. Failed Wasm load takes #splash away and shows unobstructed #bar + #overlay.
    const noWasmPage = await Page.open("crash-note-no-wasm", null, 1280, 800);
    const wasmBlocked = [];
    const onWasmPaused = (params) => {
      const pathname = new URL(params.request.url).pathname;
      wasmBlocked.push(pathname);
      expectedFailures.push({ path: pathname, status: 503 });
      noWasmPage.cmd("Fetch.fulfillRequest", {
        requestId: params.requestId,
        responseCode: 503,
        responseHeaders: [{ name: "Content-Type", value: "text/plain" }],
        body: "",
      }).catch(() => {});
    };
    const fetchEntry = {
      method: "Fetch.requestPaused",
      predicate: (data) => data.sessionId === noWasmPage.sessionId,
      resolve: (params) => {
        onWasmPaused(params);
        eventListeners.push(fetchEntry);
      },
    };
    try {
      await noWasmPage.cmd("Fetch.enable", { patterns: [{ urlPattern: "*.wasm*" }] });
      eventListeners.push(fetchEntry);
      await noWasmPage.navigate(pageUrl);
      const overlayShown = await (async () => {
        const end = Date.now() + 15000;
        while (Date.now() < end) {
          const shown = await noWasmPage.eval("!document.getElementById('overlay')?.hidden").catch(() => false);
          if (shown) return true;
          await sleep(100);
        }
        return false;
      })();
      const noWasmState = await noWasmPage.eval(`(() => {
        const bar = document.getElementById('bar');
        const br = bar ? bar.getBoundingClientRect() : null;
        const hit = br && br.width > 0 && br.height > 0
          ? document.elementFromPoint(br.left + br.width / 2, br.top + br.height / 2)
          : null;
        return {
          splashGone: !document.getElementById('splash'),
          barHidden: !bar || bar.hidden === true,
          barUnobstructed: !!hit && !!bar && (hit === bar || bar.contains(hit)),
          hitId: hit?.id ?? hit?.tagName ?? '',
        };
      })()`);
      ok("crash-note: failed Wasm load takes #splash away and leaves #bar visible and unobstructed",
        wasmBlocked.length > 0 && overlayShown && noWasmState.splashGone &&
        !noWasmState.barHidden && noWasmState.barUnobstructed,
        JSON.stringify({ wasmBlocked: wasmBlocked.length, overlayShown, ...noWasmState }));
      // Its Reload is a plain link that needs no module, and leaves no mark: nobody took a
      // session from this page.
      await noWasmPage.eval(`window.addEventListener('pagehide', () => {
        localStorage.setItem('smoke.mark', sessionStorage.getItem('mr.take_back') ?? 'none'); }); true`);
      await noWasmPage.cmd("Fetch.disable");
      if (overlayShown) await noWasmPage.tapReload();
      const startsAgain = await noWasmPage.waitText("Log in to Matrix", 30000);
      const crashMark = await noWasmPage.eval("localStorage.getItem('smoke.mark')");
      ok("crash-note: Reload on a page whose module did not load starts the app again, as a start like any other",
        startsAgain && crashMark === "none", `starts=${startsAgain}, mark=${crashMark}`);
    } finally {
      const idx = eventListeners.indexOf(fetchEntry);
      if (idx >= 0) eventListeners.splice(idx, 1);
      await noWasmPage.close().catch(() => {});
    }
  } finally {
    await page.close().catch(() => {});
  }

  // 4c. The module is gone (what the page asks of it throws) while the emoji window is open.
  {
    const it = await crashWithEmojiWindow("crash-note-emoji", `(() => {
      window.__mrCrashOverlay.registerStop(() => { throw new WebAssembly.RuntimeError("unreachable"); });
      window.dispatchEvent(new ErrorEvent("error", { error: new WebAssembly.RuntimeError("unreachable") }));
      return true;
    })()`);
    ok("crash-note: a trap with the emoji window open leaves nothing on the page but the crash window, which has the focus", it.ok, it.told);
  }

  // 4d. The module is gone while a phone's keyboard is open.
  for (const [way, size, open] of [["upright", [390, 844], 440], ["sideways", [844, 390], 150]]) {
    const it = await crashWithKeyboard(`crash-note-keyboard-${way}`, size, open, `(() => {
      window.__gone = true;
      window.dispatchEvent(new ErrorEvent("error", { error: new WebAssembly.RuntimeError("unreachable") }));
      return true;
    })()`);
    ok(`crash-note: a trap with a phone's keyboard open (${way}) leaves the crash window the whole screen once the keyboard is gone`, it.ok, it.told);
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
      noted.secret("password", "bobpass");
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
        noted.kept(rec);
        sessionToken = rec.tokens?.access ?? "";
      }

      // Seed mr.crash_note and reload the logged-in session to simulate next start after a crash.
      await live.eval(`localStorage.setItem('mr.crash_note', ${JSON.stringify(sampleNote)})`);
      await live.navigate(sessionUrl);
      const syncedAfter = await live.waitFor((t) => isSyncedScreen(t), "crash-note session reload", 60000) &&
        (await afterStart(live, "bob"));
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

export async function crashNotePanic() {
  watch('the part "crash-note-panic"');
  noted.secret("text", "CANARY_WASM_PANIC_SECRET");
  noted.secret("user", "@alice:secret.org");
  noted.secret("path", "/home/alice/private.key");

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
        window.__secretField = sec;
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
          fieldGone: !document.getElementById('field'),
          secretVal: window.__secretField?.value ?? 'x',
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

      ok("crash-note-panic: real Rust panic saves note, wipes #field-secret, takes #field away, keeps first note byte-for-byte & 1 log line, Copy/Clear work with dead Wasm",
        trapped.trapped && trapped.name === "RuntimeError" &&
        trapped2.trapped && trapped2.name === "RuntimeError" &&
        firstStored === afterPanic.stored && firstStored === afterPanic.noteText &&
        afterPanic.overlayShown && afterPanic.overlayRole === "alert" &&
        afterPanic.recordedAttr === "1" && afterPanic.noteShown && afterPanic.hintShown &&
        afterPanic.actionsShown && !afterPanic.resetShown &&
        afterPanic.fieldGone && afterPanic.secretVal === "" &&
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
        `trapped=${trapped.name}/${trapped2.name}, sameNote=${firstStored === afterPanic.stored}, resetShown=${afterPanic.resetShown}, fieldGone=${afterPanic.fieldGone}, secretEmpty=${afterPanic.secretVal === ""}, loop=${afterPanic.crashLoop}, logs=${sanitizedLogs.length}`);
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
      // recordTrap took the app's fields away; one is put back for the panic hook to find.
      const goneBefore = !document.getElementById('field') && !document.getElementById('field-secret');
      const sec = document.createElement('input');
      sec.id = 'field-secret';
      sec.type = 'password';
      sec.value = 'CANARY_JS_THEN_RUST_SECRET';
      document.body.appendChild(sec);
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
        fieldGone: goneBefore && !sec.isConnected,
        secretVal: sec.value,
      };
    })()`);
    const logsAfter = consoleLines.filter((l) => /stopped by a panic/.test(l)).length;
    ok("crash-note-panic: Browser N4 JS-then-Rust preserves first JS-trap note byte-for-byte while still wiping #field-secret",
      afterRust.trapped && jsNote.includes("where: js-error\n") &&
      afterRust.stored === jsNote && afterRust.noteText === jsNote &&
      afterRust.fieldGone && afterRust.secretVal === "" &&
      logsAfter === logsBefore,
      `trapped=${afterRust.trapped}, preserved=${afterRust.stored === jsNote}, gone=${afterRust.fieldGone}, wiped=${afterRust.secretVal === ""}, panicLogsDelta=${logsAfter - logsBefore}`);
  } finally {
    await jsFirstPage.close().catch(() => {});
  }

  // 2b. A panic with the emoji window open. (The module's last act offers the unsent draft.)
  {
    const it = await crashWithEmojiWindow("crash-note-panic-emoji", `(() => {
      try { window.wasmBindings.test_crash_hook_panic(); } catch (_) { return true; }
      return false;
    })()`);
    ok("crash-note-panic: a panic with the emoji window open leaves nothing on the page but the crash window, which has the focus and still copies the draft",
      it.ok && it.draftCopied, it.told);
  }

  // 2c. A panic with a phone's keyboard open: what still lives of the module follows the page.
  {
    const it = await crashWithKeyboard("crash-note-panic-keyboard", [390, 844], 440, `(() => {
      try { window.wasmBindings.test_crash_hook_panic(); } catch (_) { return true; }
      return false;
    })()`);
    ok("crash-note-panic: a panic with a phone's keyboard open leaves the crash window the whole screen once the keyboard is gone", it.ok, it.told);
  }

  // 2d. A page without the loader's script, as `trunk serve` has it: the module empties it itself.
  const alonePage = await Page.open("crash-note-panic-alone", pageUrl, 1280, 800);
  try {
    await alonePage.waitText("Log in to Matrix", 30000);
    const alone = await alonePage.eval(`(() => {
      const first = document.createElement('div');
      document.body.prepend(first);
      const box = document.createElement('div');
      const [text, area, sound] = ['input', 'textarea', 'audio'].map((tag) => box.appendChild(document.createElement(tag)));
      const loose = document.createElement('input');
      document.body.append(box, loose);
      for (const field of [text, area, loose]) field.value = 'CANARY_ALONE';
      const seen = { blurredFirst: false, paused: false };
      sound.pause = () => { seen.paused = true; };
      area.focus();
      area.addEventListener('blur', () => { seen.blurredFirst = first.isConnected && area.value !== ''; });
      window.__mrCrashOverlay = undefined;
      try { window.wasmBindings.test_crash_hook_panic(); } catch (_) { seen.trapped = true; }
      const left = Array.from(document.body.childNodes, (node) => node.id);
      return { ...seen, left, typed: [text, area, loose].map((field) => field.value).join('') };
    })()`);
    ok("crash-note-panic: without the loader's script the module takes the focus from the field, empties what was typed, stops what plays and takes it all off the page",
      alone.trapped && alone.blurredFirst && alone.paused && alone.typed === "" &&
      alone.left.length > 0 && alone.left.every((id) => ["bar", "overlay"].includes(id)),
      JSON.stringify(alone));
  } finally {
    await alonePage.close().catch(() => {});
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

  // 4b. A tab whose session went to another one ("Use here") had stopped as it should: a panic
  //     of a task left over in it writes neither mr.crash_note nor mr.crash_loop, keeps the
  //     overlay's words, and leaves the other tab alone.
  const leftTab = await Page.open("crash-note-panic-left", pageUrl, 1280, 800);
  let takingTab = null;
  try {
    await leftTab.waitText("Log in to Matrix", 30000);
    takingTab = await Page.open("crash-note-panic-taking", pageUrl, 1280, 800, "dark", leftTab.browserContextId);
    const choice = await takingTab.waitOverlay((o) => o.shown && o.button === "Use here", "Use here", 15000);
    if (choice?.button === "Use here") await takingTab.clickOverlayButton();
    const stopped = await leftTab.waitOverlay((o) => o.shown && o.text.includes("this page stopped"), "the tab's stop", 15000);
    const taken = await takingTab.waitText("Log in to Matrix", 30000);
    await leftTab.eval("localStorage.removeItem('mr.crash_note'); sessionStorage.removeItem('mr.crash_loop')");
    const logsBefore = consoleLines.length;
    const panicked = await leftTab.eval(`(() => {
      try {
        window.wasmBindings.test_crash_hook_panic();
        return "";
      } catch (err) {
        return String(err?.name || "Error");
      }
    })()`);
    await sleep(300);
    const left = await leftTab.eval(`(() => ({
      note: localStorage.getItem('mr.crash_note'),
      loop: sessionStorage.getItem('mr.crash_loop'),
      noteShown: !document.getElementById('overlay-note').hidden,
      recorded: document.getElementById('overlay').getAttribute('data-crash-recorded'),
    }))()`);
    const words = await leftTab.overlay();
    const lines = consoleLines.slice(logsBefore);
    const said = lines.filter((l) => /a task left over panicked at web\/src\/start\.rs:\d+$/.test(l)).length;
    const crashes = lines.filter((l) => l.includes("stopped by a")).length;
    const other = await takingTab.overlay();
    ok("crash-note-panic: a panic in a tab that another one had taken over from leaves no crash note, and its words stay",
      stopped?.shown && taken && panicked === "RuntimeError" &&
      left.note === null && left.loop === null && !left.noteShown && left.recorded === null &&
      words.shown && words.text === stopped.text && words.linkText === "Reload" &&
      said === 1 && crashes === 0 && !other.shown,
      JSON.stringify({ stopped: !!stopped?.shown, taken, panicked, note: left.note !== null, loop: left.loop !== null,
        noteShown: left.noteShown, sameWords: words.text === stopped?.text, said, crashes, otherRuns: !other.shown }));
  } finally {
    if (takingTab) await takingTab.close().catch(() => {});
    await leftTab.close().catch(() => {});
  }

  // 4c. A panic over a write that was refused while the page was frozen is no crash: the page
  //     loads again by itself, twice within half a minute, and then says "Reload to continue".
  //     Neither mr.crash_note nor mr.crash_loop is written, and no lock is left behind.
  const refusedPage = await Page.open("crash-note-panic-refused", pageUrl, 1280, 800);
  try {
    await refusedPage.waitText("Log in to Matrix", 30000);
    await refusedPage.eval("localStorage.removeItem('mr.crash_note'); sessionStorage.removeItem('mr.crash_loop'); sessionStorage.removeItem('mr.load_again')");
    const logsBefore = consoleLines.length;
    const runs = [];
    for (let run = 1; run <= 3; run++) {
      const refused = await refusedPage.eval(`(() => {
        window.__beforePanic = true;
        document.dispatchEvent(new Event("freeze"));
        let refused = "";
        let panicked = "";
        try { indexedDB.open("crash-note-panic-refused"); } catch (err) { refused = String(err?.name || "Error"); }
        try { window.wasmBindings.test_crash_hook_panic(); } catch (err) { panicked = String(err?.name || "Error"); }
        return [refused, panicked, document.getElementById("overlay").getAttribute("data-crash-recorded")];
      })()`);
      let again = false;
      for (let n = 0; n < 50 && !again; n++) {
        await sleep(100);
        again = await refusedPage.eval("window.__beforePanic !== true").catch(() => false);
      }
      const back = again && (await refusedPage.waitText("Log in to Matrix", 30000));
      runs.push({ refused, again, back: !!back });
      if (!again) break;
    }
    const after = await refusedPage.eval(`(async () => ({
      note: localStorage.getItem('mr.crash_note'),
      loop: sessionStorage.getItem('mr.crash_loop'),
      noteShown: !document.getElementById('overlay-note').hidden,
      locks: (await navigator.locks.query()).held.filter((lock) => lock.name.startsWith("mr.")).length,
    }))()`);
    const words = await refusedPage.overlay();
    const lines = consoleLines.slice(logsBefore);
    const said = lines.filter((l) => /and a task panicked over it at web\/src\/start\.rs:\d+$/.test(l)).length;
    const crashes = lines.filter((l) => l.includes("stopped by a")).length;
    ok("crash-note-panic: a panic over a write that was refused while frozen loads the page again, at most twice, and leaves no crash note",
      runs.length === 3 && runs.every(({ refused: [refused, panicked, recorded] }) =>
        refused === "AbortError" && panicked === "RuntimeError" && recorded === null) &&
      runs[0].back && runs[1].back && !runs[2].again &&
      words.shown && words.text.endsWith("Reload to continue.") && words.linkText === "Reload" &&
      after.note === null && after.loop === null && !after.noteShown && after.locks === 0 &&
      said === 3 && crashes === 0,
      JSON.stringify({ runs, text: words.text, note: after.note !== null, loop: after.loop !== null,
        noteShown: after.noteShown, locks: after.locks, said, crashes }));
  } finally {
    await refusedPage.close().catch(() => {});
  }

  // 4d. The same in a browser without Web Locks, where the tab has the session by its entry in
  //     mr.tab_owner. The page loads again before its worker has ended, with nothing of the
  //     module's running any more (here the loader never hears of the worker's end, and the
  //     module not of `pagehide`, so that it is always so). The entry must be gone by then, or
  //     the new start takes it for another tab's. It goes behind a gate that is shut for good.
  const peerPage = await Page.open("crash-note-panic-peer", null, 1280, 800);
  try {
    await peerPage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: `(() => {
      Object.defineProperty(Navigator.prototype, "locks", { configurable: true, get: () => undefined });
      const remove = Storage.prototype.removeItem;
      Storage.prototype.removeItem = function (key) {
        const named = key === "mr.tab_owner" && this.getItem(key) !== null;
        remove.apply(this, arguments);
        if (named) sessionStorage.setItem("smoke.gate", JSON.stringify([window.__mrDbGate.reopen(), window.__mrDbGate.refused()]));
      };
      addEventListener("pagehide", (ev) => { if (window.__beforePanic) ev.stopImmediatePropagation(); }, true);
    })()` });
    await peerPage.navigate(pageUrl);
    await peerPage.waitText("Log in to Matrix", 30000);
    const ownerOf = () => peerPage.eval("(localStorage.getItem('mr.tab_owner') ?? '').split(':')[0]");
    const ownerBefore = await ownerOf();
    const panicked = await peerPage.eval(`(() => {
      window.__beforePanic = true;
      window.__mrCrashOverlay = { ...window.__mrCrashOverlay, notifyWorkerStopped() {} };
      document.dispatchEvent(new Event("freeze"));
      try { indexedDB.open("crash-note-panic-refused"); } catch (_) { /* refused */ }
      try { window.wasmBindings.test_crash_hook_panic(); } catch (err) { return String(err?.name || "Error"); }
      return "";
    })()`);
    const back = await peerPage.waitText("Log in to Matrix", 8000);
    const anew = await peerPage.eval("window.__beforePanic !== true");
    const ownerAfter = await ownerOf();
    const gate = await peerPage.eval("sessionStorage.getItem('smoke.gate')");
    ok("crash-note-panic: without Web Locks, a page that loads again after such a panic has the session itself again, its old entry gone behind a shut gate",
      /^[0-9a-f]{16}$/.test(ownerBefore) && panicked === "RuntimeError" && anew && !!back && !(await peerPage.overlay()).shown &&
        /^[0-9a-f]{16}$/.test(ownerAfter) && ownerAfter !== ownerBefore && gate === "[false,false]",
      JSON.stringify({ named: ownerBefore !== "", panicked, anew, back: !!back, another: ownerAfter !== ownerBefore, gate,
        text: (await peerPage.overlay()).text }));
  } finally {
    await peerPage.close().catch(() => {});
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
      await panicLive.cmd("Page.addScriptToEvaluateOnNewDocument", { source: WATCH_SYNCS });
      await panicLive.navigate(liveUrl);
      await panicLive.waitText("Log in to Matrix", 60000);
      noted.secret("password", "bobpass");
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
        noted.kept(rec);
        panicToken = rec.tokens?.access ?? "";
      }
      const panicRes = await stopWhileSyncing(panicLive, `(() => {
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
        return { hasHook, trapped, trapKind };
      })()`);
      panicTab2 = await Page.open("crash-note-panic-live-tab2", liveUrl, 1280, 800, "dark", panicLive.browserContextId);
      const tab2Synced = await panicTab2.waitFor((t) => isSyncedScreen(t), "tab 2 takes over after logged-in panic", 60000);
      ok("crash-note-panic: real UI-handler panic in logged-in tab ends every /sync before releasing mr.worker, starts none after, and lets tab 2 take over",
        synced && stoppedItsSyncs(panicRes) && panicRes.did.hasHook && panicRes.did.trapped &&
        panicRes.overlayShown && panicRes.note.includes("where: web/src/start.rs:") &&
        tab2Synced,
        JSON.stringify({ synced, ...panicRes.did, ...syncWords(panicRes), tab2Synced }));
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
