// A click on a notification while the app is open in several tabs: the one that has the session gets it.

import { homeserver, ok, sessionUrl, sleep } from "./driver/run.mjs";
import { evalInWorker, send } from "./driver/devtools.mjs";
import { GRID, Page } from "./driver/page.mjs";
import { afterStart, isSyncedScreen } from "./driver/login.mjs";
import { switchToRoom } from "./driver/chat.mjs";
import {
  activateOnly, clickActionLog, fireSwNoticeClick, installClickSpy, installShowSpy, swWindowOrder,
  waitShown,
} from "./driver/notices.mjs";
import {
  clickThenUseHere, clickWhileOwnerStarts, clickWhileTwoStart, clickWithReadyOwnerBehind,
  clickWithRestoringOwner, clickWithSilentTab,
} from "./session-notifications-starting-tabs.mjs";

// Beside the owner of the session (`page`) the demo is open in one tab, and another tab asks "Use
// here". The old rule, the focused or visible or first tab, would choose wrong each time: the click
// goes to the owner alone, also after the session went to another tab, while the owner is slow to
// answer (sw.js asks each tab over a MessageChannel) and while it is still starting.
export async function clicksWithSeveralTabs({ page, tag1, loungeId, bobSend, lastLoungeNoticeAt }) {
  let demoTab = null;
  let elsewhereTab = null;
  let staleUseHereTab = null;
  try {
    // Open companion tabs in the SAME browser window (`newWindow = false`) so headless
    // Chromium enforces exclusive single-tab focus (`document.hasFocus()` and
    // `WindowClient.focused` / `clients.matchAll` ordering match a real multi-tab browser).
    demoTab = await Page.open("notify-demo", `${sessionUrl}?demo`, 800, 600, "dark", page.context, false);
    await demoTab.waitFor((t) => t.includes("Rooms") && t.includes("design"), "notify demo loaded", 30000);
    elsewhereTab = await Page.open("notify-elsewhere", sessionUrl, 800, 600, "dark", page.context, false);
    await elsewhereTab.waitOverlay((o) => o.shown && o.button !== null, "notify elsewhere overlay");
    await installClickSpy(demoTab, "demo");
    await installClickSpy(elsewhereTab, "elsewhere");
    await installClickSpy(page, "owner");

    await clickInOwnersTab({ page, demoTab, elsewhereTab, loungeId, bobSend, lastLoungeNoticeAt });
    await clickAfterTakeover({ page, demoTab, elsewhereTab, tag1, loungeId, bobSend });

    staleUseHereTab = await Page.open("notify-stale-use-here", sessionUrl, 800, 600, "dark", page.context, false);
    await clickWithSlowOwner({ page, demoTab, elsewhereTab, staleUseHereTab, tag1, loungeId });

    await elsewhereTab.close();
    elsewhereTab = null;
    const open = { page, demoTab, staleUseHereTab, tag1, loungeId };
    await clickWithoutOwner(open);
    await clickWhileOwnerStarts(open);
    await clickWhileTwoStart(open);
    await clickThenUseHere(open);
    await clickWithReadyOwnerBehind(open);
    await clickWithSilentTab(open);
    await clickWithRestoringOwner(open);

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
    if (elsewhereTab) await elsewhereTab.close().catch(() => {});
    if (demoTab) await demoTab.close().catch(() => {});
    await send("Target.activateTarget", { targetId: page.targetId }).catch(() => {});
    await page.cmd("Page.bringToFront").catch(() => {});
    await page.cmd("Emulation.setFocusEmulationEnabled", { enabled: true }).catch(() => {});
  }
}

// Make non-owner `elsewhereTab` ("Use here") the ONLY focused tab so it sits BEFORE
// the unfocused owner `page` in `clients.matchAll` order.
async function clickInOwnersTab({ page, demoTab, elsewhereTab, loungeId, bobSend, lastLoungeNoticeAt }) {
  await activateOnly(elsewhereTab, [page, demoTab, elsewhereTab]);
  const elsewhereHasFocus1 = await elsewhereTab.eval("document.hasFocus()");
  const ownerHasFocus1 = await page.eval("document.hasFocus()");
  const demoHasFocus1 = await demoTab.eval("document.hasFocus()");
  const swOrder1 = await swWindowOrder(page);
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
  await waitShown(page, shownBeforeClick + 1);
  const clickResult = await fireSwNoticeClick(page);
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
}

// Now let elsewhereTab take over so `page` becomes stopped, focus `?demo`, then click
// a notice while both stopped `page` and focused `?demo` remain open.
async function clickAfterTakeover({ page, demoTab, elsewhereTab, tag1, loungeId, bobSend }) {
  await activateOnly(elsewhereTab, [page, demoTab, elsewhereTab]);
  await installShowSpy(elsewhereTab);
  const takeoverAt = Date.now();
  await elsewhereTab.clickOverlayButton();
  const tookOverNotify = await elsewhereTab.waitFor((t) => isSyncedScreen(t), "elsewhereTab synced for notify", 60000) &&
    (await afterStart(elsewhereTab, "alice"));
  const takeoverSyncedAt = Date.now();
  const pageStoppedNow = !!(await page.waitOverlay((o) => o.shown, "page stopped after notify takeover"))?.shown;
  const openedAway2 = await switchToRoom(elsewhereTab, "Notice Away");
  await sleep(1500);
  await page.eval("window.__swNoticeClicks = 0");
  await demoTab.eval("window.__swNoticeClicks = 0");
  await elsewhereTab.eval("window.__swNoticeClicks = 0");
  await activateOnly(demoTab, [page, demoTab, elsewhereTab]);
  const demoHasFocus2 = await demoTab.eval("document.hasFocus()");
  const owner2HasFocus2 = await elsewhereTab.eval("document.hasFocus()");
  const stoppedHasFocus2 = await page.eval("document.hasFocus()");
  const swOrder2 = await swWindowOrder(page);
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
  const click2 = noteReady ? await fireSwNoticeClick(page) : null;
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
      for (const marker of ["sync error", "connecting…", "no answer", "offline", "stopped"]) {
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
    const diagOpenedLounge = await switchToRoom(elsewhereTab, "Test Lounge").catch(() => false);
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
}

// An owner that answers late: a "Use here" tab (`staleUseHereTab`) has the focus and comes before the
// live owner (`elsewhereTab`), whose answer to the worker's question is held back past
// PROBE_TIMEOUT_MS (1500 ms > 1000 ms). `staleUseHereTab` answers `{ owns: false }` at once from
// start.rs, so sw.js does NOT focus it or open a second window: it focuses ONLY the timed-out owner
// (1 focus, 0 openWindow) and delivers the click.
async function clickWithSlowOwner({ page, demoTab, elsewhereTab, staleUseHereTab, tag1, loungeId }) {
  await staleUseHereTab.waitOverlay((o) => o.shown && o.button !== null, "stale Use-here overlay");
  await installClickSpy(staleUseHereTab, "stale");
  await activateOnly(elsewhereTab, [page, demoTab, elsewhereTab, staleUseHereTab]);
  await switchToRoom(elsewhereTab, "Notice Away");
  await sleep(500);
  await activateOnly(staleUseHereTab, [page, demoTab, elsewhereTab, staleUseHereTab]);
  const staleHasFocus3 = await staleUseHereTab.eval("document.hasFocus()");
  const owner2HasFocus3 = await elsewhereTab.eval("document.hasFocus()");
  const swOrder3 = await swWindowOrder(page);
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
    const lateClick = await fireSwNoticeClick(page);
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
}

// Nobody has the session any more: its tab is closed, while `staleUseHereTab` (which still asks
// "Use here" and has no shell) is open and focused beside `?demo`. Every tab answers
// `{ owns: false }` from start.rs, so sw.js takes the single-action `openWindow(SCOPE)` path (0 focus
// calls, exactly 1 openWindow call) and opens Test Lounge in the new window.
async function clickWithoutOwner({ page, demoTab, staleUseHereTab, tag1, loungeId }) {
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
    const clickPromise = fireSwNoticeClick(page);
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
}
