// A click on a notification while one of several tabs is still starting.

import { homeserver, ok, sessionUrl, sleep } from "./driver/run.mjs";
import { evalInWorker } from "./driver/devtools.mjs";
import { Page } from "./driver/page.mjs";
import { activateOnly, fireSwNoticeClick, openHeldTab, probeByRole, swWindowOrder } from "./driver/notices.mjs";

// Starting owner held before attach_shell: open a fresh session
// tab and hold its first `mr.page` lock request (after start.rs installs the early
// listener with `pending: true`, before `attach_shell()`). Even with a focused
// "Use here" tab in front, sw.js must NOT call `openWindow()`, must focus ONLY the
// pending owner, wait through `pending: true`, and deliver the click once ready.
export async function clickWhileOwnerStarts({ page, demoTab, staleUseHereTab, tag1, loungeId }) {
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
    const startingClickPromise = fireSwNoticeClick(page);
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
}

// Two pending starting tabs race: hold two fresh session tabs
// before `attach_shell`, with `raceLoserTab` focused (index 0 in matchAll) so sw.js
// spends its single `focus()` on `raceLoserTab`. When `raceWinnerTab` acquires the
// lock and `raceLoserTab` answers final `{ owns: false, pending: false }`, sw.js
// keeps probing remaining in-scope windows within the same 20 s bound and delivers
// the click once to `raceWinnerTab` with focus=1, open=0.
export async function clickWhileTwoStart({ page, demoTab, staleUseHereTab, tag1, loungeId }) {
  let raceWinnerTab = null;
  let raceLoserTab = null;
  try {

    const wRes = await openHeldTab(page, "notify-race-winner", "race-winner");
    raceWinnerTab = wRes.tab;
    const lRes = await openHeldTab(page, "notify-race-loser", "race-loser");
    raceLoserTab = lRes.tab;
    await staleUseHereTab.eval("window.__swNoticeClicks = 0");
    await activateOnly(raceLoserTab, [page, demoTab, staleUseHereTab, raceWinnerTab, raceLoserTab]);
    const loserHasFocus = await raceLoserTab.eval("document.hasFocus()");
    const swRaceOrder = await swWindowOrder(page);
    const winnerProbe0 = await probeByRole(page, "race-winner");
    const loserProbe0 = await probeByRole(page, "race-loser");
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
    const raceClickPromise = fireSwNoticeClick(page);
    // Let sw.js finish its first probe round and spend its single focus() on raceLoserTab.
    await sleep(300);
    // Release raceWinnerTab first and confirm it owns the session before releasing raceLoserTab
    // so raceLoserTab deterministically loses the lock and answers `{ owns: false, pending: false }`.
    await raceWinnerTab.eval("window.__releaseStartupLock()");
    const ownEnd = Date.now() + 15000;
    let winnerOwned = false;
    while (Date.now() < ownEnd && !winnerOwned) {
      const p = await probeByRole(page, "race-winner");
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
}

// The focused loser initially answers `{ owns: false, pending: false }`
// and shows "Use here" while the winner is still restoring (`{ owns: true, ready: false }`);
// the user clicks "Use here" in the focused loser -> sw.js keeps probing ALL live windows
// (never shutting out the focused tab) and delivers the click once to the loser once ready.
export async function clickThenUseHere({ page, demoTab, staleUseHereTab, tag1, loungeId }) {
  let takeoverWinnerTab = null;
  let takeoverLoserTab = null;
  try {
    const twRes = await openHeldTab(page, "notify-takeover-winner", "takeover-winner", { holdRestoring: true });
    takeoverWinnerTab = twRes.tab;
    const tlRes = await openHeldTab(page, "notify-takeover-loser", "takeover-loser");
    takeoverLoserTab = tlRes.tab;
    await staleUseHereTab.eval("window.__swNoticeClicks = 0");
    await activateOnly(takeoverLoserTab, [page, demoTab, staleUseHereTab, takeoverWinnerTab, takeoverLoserTab]);
    const tlFocused = await takeoverLoserTab.eval("document.hasFocus()");
    const swTakeoverOrder = await swWindowOrder(page);
    const twProbe0 = await probeByRole(page, "takeover-winner");
    const tlProbe0 = await probeByRole(page, "takeover-loser");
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
    const takeoverClickPromise = fireSwNoticeClick(page);
    // Let sw.js run initial probe and spend its single focus() on takeoverLoserTab.
    await sleep(300);
    // Winner acquires the lock first and stays restoring (`owns: true, ready: false`).
    await takeoverWinnerTab.eval("window.__releaseStartupLock()");
    let winnerRestoring = false;
    const twEnd = Date.now() + 15000;
    while (Date.now() < twEnd && !winnerRestoring) {
      const p = await probeByRole(page, "takeover-winner");
      if (p && p.owns === true && p.ready === false) winnerRestoring = true;
      else await sleep(100);
    }
    // Loser now loses the lock, shows "Use here", and answers final `{ owns: false, pending: false }`.
    await takeoverLoserTab.eval("window.__releaseStartupLock()");
    const tlShowedUseHere = !!(await takeoverLoserTab.waitOverlay(
      (o) => o.shown && o.button !== null,
      "takeoverLoserTab Use-here overlay",
    ))?.shown;
    const tlProbeFalse = await probeByRole(page, "takeover-loser");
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
}

// A ready owner in the background while the focused tab stays pending
// gets the click at once (<= 2 probe rounds) without waiting for the focused tab to settle.
export async function clickWithReadyOwnerBehind({ page, demoTab, staleUseHereTab, tag1, loungeId }) {
  let bgOwnerTab = null;
  let stuckPendingTab = null;
  try {
    const bgRes = await openHeldTab(page, "notify-bg-owner", "bg-owner", { countReadyReplies: true });
    bgOwnerTab = bgRes.tab;
    const stRes = await openHeldTab(page, "notify-stuck-pending", "stuck-pending");
    stuckPendingTab = stRes.tab;
    await staleUseHereTab.eval("window.__swNoticeClicks = 0");
    await activateOnly(stuckPendingTab, [page, demoTab, staleUseHereTab, bgOwnerTab, stuckPendingTab]);
    const stFocused = await stuckPendingTab.eval("document.hasFocus()");
    const swBgOrder = await swWindowOrder(page);
    const bgProbe0 = await probeByRole(page, "bg-owner");
    const stProbe0 = await probeByRole(page, "stuck-pending");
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
    const bgClickPromise = fireSwNoticeClick(page);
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
    const stuckStillPending = await probeByRole(page, "stuck-pending");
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
}

// When a frozen/silent tab stalls its probe until PROBE_TIMEOUT_MS (1 s),
// sw.js resolves the Branch 4 round as soon as the ready owner replies (`owns && ready`)
// instead of waiting for the frozen tab's timeout.
export async function clickWithSilentTab({ page, demoTab, staleUseHereTab, tag1, loungeId }) {
  let fastOwnerTab = null;
  let frozenProbeTab = null;
  try {
    const foRes = await openHeldTab(page, "notify-fast-owner", "fast-owner", { countReadyReplies: true });
    fastOwnerTab = foRes.tab;
    const frRes = await openHeldTab(page, "notify-frozen-probe", "frozen-probe", { allowMuteProbes: true });
    frozenProbeTab = frRes.tab;
    await staleUseHereTab.eval("window.__swNoticeClicks = 0");
    await activateOnly(frozenProbeTab, [page, demoTab, staleUseHereTab, fastOwnerTab, frozenProbeTab]);
    const frFocused = await frozenProbeTab.eval("document.hasFocus()");
    const swFrozenOrder = await swWindowOrder(page);
    const foProbe0 = await probeByRole(page, "fast-owner");
    const frProbe0 = await probeByRole(page, "frozen-probe");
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
    const fastClickPromise = fireSwNoticeClick(page);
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
}

// On the FIRST probe round, any live owner (even still restoring,
// `{ owns: true, ready: false }`) ends the round immediately and gets `focus()`
// within < 500 ms without waiting for a frozen/silent tab's 1 s probe timeout,
// then receives the click once ready with one window action.
export async function clickWithRestoringOwner({ page, demoTab, staleUseHereTab, tag1, loungeId }) {
  let firstRoundOwnerTab = null;
  let firstRoundFrozenTab = null;
  try {
    const frOwnerRes = await openHeldTab(page, "notify-r1-owner", "r1-owner", { holdRestoring: true });
    firstRoundOwnerTab = frOwnerRes.tab;
    const frFrozenRes = await openHeldTab(page, "notify-r1-frozen", "r1-frozen", { allowMuteProbes: true });
    firstRoundFrozenTab = frFrozenRes.tab;
    await staleUseHereTab.eval("window.__swNoticeClicks = 0");
    // Let the owner acquire the session and stay in restoring (`owns: true, ready: false`).
    await firstRoundOwnerTab.eval("window.__releaseStartupLock()");
    let r1OwnerRestoring = false;
    const r1OwnEnd = Date.now() + 15000;
    while (Date.now() < r1OwnEnd && !r1OwnerRestoring) {
      const p = await probeByRole(page, "r1-owner");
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
    const r1FrozenOrder = await swWindowOrder(page);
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
    const r1ClickPromise = fireSwNoticeClick(page);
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
}
