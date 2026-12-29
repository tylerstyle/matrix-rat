// Notifications, seen from the page and from the service worker: what was shown, a click on it, and
// which of several tabs the worker chooses then.

import { homeserver, sessionUrl, sleep } from "./run.mjs";
import { evalInWorker, send } from "./devtools.mjs";
import { Page } from "./page.mjs";

// Notes every notification that a page shows from now on, and still shows it.
export const installShowSpy = (tab) =>
  tab.eval(`(() => {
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

// Waits for that many of them, and gives what was shown.
export async function waitShown(page, count = 1, timeout = 25000) {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    const st = await page.eval("({ n: window.__shown?.length ?? 0, done: window.__shownDone ?? 0 })");
    if (st.n >= count && st.done >= count) return page.eval("window.__shown");
    await sleep(100);
  }
  return page.eval("window.__shown ?? []");
}

// Shows the notification that the app shows for a message in a room, without a message.
export const showNotice = (page, tag, roomId, body) =>
  evalInWorker(page.browserContextId, homeserver, `(async () => {
    await self.registration.showNotification("Test Lounge", {
      body: ${JSON.stringify(body)},
      tag: ${JSON.stringify(tag)},
      renotify: true,
      data: { kind: "notice", room_id: ${JSON.stringify(roomId)}, event_id: null, thread: null },
    });
    return true;
  })()`);

// What each click on a notification did, over the whole part.
export const clickActionLog = [];

// Clicks the newest notification, as the browser would, and says what the worker did then.
export async function fireSwNoticeClick(page) {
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
}

// Counts the clicks that the worker hands to a tab, and gives the tab a name for `swWindowOrder`.
export const installClickSpy = (tab, role) =>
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

// One tab has the focus, and none of the others.
export async function activateOnly(target, allTabs) {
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
}

// The tabs in the order in which the worker finds them, by the names they were given.
export const swWindowOrder = (page) =>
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

// Opens a tab that waits at its start, before it has the session: `__releaseStartupLock()` lets it go
// on. It may say for longer that it is not ready (`holdRestoring`), count its answers to the worker
// (`countReadyReplies`), or stop answering (`allowMuteProbes`, then `__muteNoticeProbes`).
export async function openHeldTab(page, name, role, opts = {}) {
  const tab = await Page.open(name, null, 1280, 800, "dark", page.context, false);
  try {
    return { tab, held: await holdAtItsStart(tab, role, opts) };
  } catch (error) {
    await tab.close().catch(() => {});
    throw error;
  }
}
async function holdAtItsStart(tab, role, opts) {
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
  return held;
}

// What a tab answers when the worker asks whether the session is its own.
export const probeByRole = (page, role) =>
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
