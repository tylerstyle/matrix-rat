// The notifications of a page that is logged in: when one is shown and with which words, what a
// click on it opens and in which tab, and when it goes again. Those that come while the app is
// closed are in service-worker.mjs.

import { consoleLines, noted, ok, sessionUrl, sleep } from "./driver/run.mjs";
import { evalInWorker, send } from "./driver/devtools.mjs";
import { GRID, Page } from "./driver/page.mjs";
import { afterStart, isSyncedScreen, putAwayOffers } from "./driver/login.mjs";

// Notifications through the active service worker (step 18 part 2):
// 1) Message in another room calls registration.showNotification with terminal title/body,
//    icon-192.png and badge-96.png.
// 2) Clicking the notification (real sw.js notificationclick) closes it, focuses and opens that room.
// 3) notification_preview = false hides sender, room and message text.
// 4) Without an active worker: falls back to new Notification (with onclick), and when
//    new Notification throws (Android Chrome) reports cleanly once without panicking.
export async function sessionNotifications({ homeserver, page, read, synced }) {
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
  noted.secret("password", "bobpass");
  if (bobToken) noted.secret("token", bobToken);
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
