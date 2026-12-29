// Notifications in a browser whose service worker is not there yet, does not start, or does not exist.

import { consoleLines, ok, sleep } from "./driver/run.mjs";
import { startAgain } from "./driver/login.mjs";
import { switchToRoom } from "./driver/chat.mjs";

export async function noticesWithoutWorker({ page, tag1, loungeId, secondId, bobSend }) {
  await showsOnceWorkerIsReady({ page, tag1, loungeId, bobSend });
  await saysThatWorkerFailed({ page, loungeId, bobSend });
  await fallsBackToThePage({ page, tag1, loungeId, secondId, bobSend });
  await saysThatNothingWorks({ page, loungeId, secondId, bobSend });
}

// Starts the app once more in a browser that `script` has changed, with a room open in which the
// next message will not be. The browser is as before when `check` is over.
async function startedWith(page, script, what, check) {
  const added = await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: script });
  try {
    await startAgain(page, "alice", what);
    await switchToRoom(page, "Notice Away");
    await sleep(1500);
    await check();
  } finally {
    await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: added.identifier });
  }
}

// `new Notification` throws, as Chrome's does on Android. `counter` counts the tries.
const notificationThrows = (counter, words) => `
      window.${counter} = 0;
      function ThrowingNotification() {
        window.${counter}++;
        throw new TypeError("${words}");
      }
      ThrowingNotification.permission = "granted";
      ThrowingNotification.requestPermission = () => Promise.resolve("granted");
      window.Notification = ThrowingNotification;`;

// WorkerPending path (Android Chrome first visit while sw.js is installing):
// waits on navigator.serviceWorker.ready and delivers through showNotification instead of
// dropping or falling back to throwing new Notification.
async function showsOnceWorkerIsReady({ page, tag1, loungeId, bobSend }) {
  await startedWith(page, `(() => {
    window.__pendingShown = [];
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
    ${notificationThrows("__pendingThrows", "Illegal constructor")}
  })();`, "synced with pending serviceWorker.ready", async () => {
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
  });
}

// Service worker register() failure + throwing new Notification: toasts truthful words once.
async function saysThatWorkerFailed({ page, loungeId, bobSend }) {
  await startedWith(page, `(() => {
    Object.defineProperty(ServiceWorkerContainer.prototype, "controller", { configurable: true, get: () => null });
    Object.defineProperty(ServiceWorkerContainer.prototype, "ready", { configurable: true, get: () => new Promise(() => {}) });
    ServiceWorkerContainer.prototype.register = () => Promise.reject(new Error("sw-reg-secret-err"));
    ${notificationThrows("__regFailThrows", "Illegal constructor")}
  })();`, "synced with rejected sw.register", async () => {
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
  });
}

// Fallback 1: without navigator.serviceWorker, falls back to new Notification with ONE
// shared onclick handler across notifications (no per-notification closure leak).
async function fallsBackToThePage({ page, tag1, loungeId, secondId, bobSend }) {
  await startedWith(page, `(() => {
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
  })();`, "synced without serviceWorker (fallback)", async () => {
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
  });
}

// Fallback 2 (Android Chrome Illegal constructor): no panic, logs and toasts ONCE across multiple notices.
async function saysThatNothingWorks({ page, loungeId, secondId, bobSend }) {
  await startedWith(page, `(() => {
    Object.defineProperty(Navigator.prototype, "serviceWorker", { configurable: true, get: () => undefined });
    ${notificationThrows("__throws", "Illegal constructor secret-notify-err")}
  })();`, "synced with throwing Notification", async () => {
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
  });
}
