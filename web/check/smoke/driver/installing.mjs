// Browsers in which the app's notifications cannot go their usual way, as scripts to load before
// the page's own.

// `new Notification` throws, as Chrome's does on Android. `counter` counts the tries.
export const notificationThrows = (counter, words) => `
  window.${counter} = 0;
  function ThrowingNotification() {
    window.${counter}++;
    throw new TypeError("${words}");
  }
  ThrowingNotification.permission = "granted";
  ThrowingNotification.requestPermission = () => Promise.resolve("granted");
  window.Notification = ThrowingNotification;`;

// A page whose service worker is still being installed, as on a first visit: a script to load
// before the page's own. The app's notifications wait for the worker then. `__resolveSwReady()`
// says that it is ready; `__readyAsked` counts who waits, `__pendingShown` holds what was shown
// through it, and `__pendingThrows` counts notifications that were tried without it, which this
// page refuses as Chrome on Android does.

export const WORKER_INSTALLING = `(() => {
  window.__pendingShown = [];
  window.__readyAsked = 0;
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
  Object.defineProperty(ServiceWorkerContainer.prototype, "ready", {
    configurable: true,
    get: () => {
      window.__readyAsked++;
      return readyPromise;
    },
  });
  ServiceWorkerContainer.prototype.register = () => Promise.resolve(installingReg);
  ${notificationThrows("__pendingThrows", "Illegal constructor")}
})();`;
