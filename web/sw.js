// matrix-rat's service worker (docs/WEB-PHASE-2.md §5, "The service worker"), written by
// hand. It keeps the app's own files of one build in a cache named for that build and
// answers the requests for exactly those files from it, so the app starts without the
// network (Matrix itself needs it). Every other request (the homeserver's, another
// origin's, any other path, anything but GET) is not touched: the browser fetches it as
// if there were no worker.
//
// tools/post_build.py fills in BUILD and FILES for each build and puts the result into
// dist/. A new build is a new worker (its bytes differ): it installs next to the running
// one and waits until a page of the app tells it to take over, after the user chose
// Reload in the top bar (web/src/service_worker.rs). It never takes over by itself. When
// it does, the older builds' caches go.
//
// Only the files' own addresses are ever cache keys: never a request, never an address
// with a query or a fragment (an account service sends the page back with `?code=…`).
// Nothing is logged.
"use strict";

// This build: its version and a digest of its files and of this worker (post_build.py).
const BUILD = /* build */ "";
// Every file of the build but this one: its path relative to the worker, and the
// subresource integrity of its content (post_build.py).
const FILES = /* files */ [];

// The worker serves its scope wherever that is: / under `trunk serve`, /matrix-rat/ on
// GitHub Pages. Its caches are named for that scope, so two copies of the app on one
// origin never delete each other's.
const SCOPE = self.registration.scope;
const PREFIX = `matrix-rat ${SCOPE} `;
const CACHE = PREFIX + BUILD;

// The path of each file, as a request names it, to the address it is kept under. The
// scope itself is the page: "./" is "./index.html", whatever query the address has.
const KEYS = new Map();
for (const [path] of FILES) {
  const url = new URL(path, SCOPE);
  KEYS.set(url.pathname, url.href);
}
const PAGE = new URL("./index.html", SCOPE).href;
KEYS.set(new URL("./", SCOPE).pathname, PAGE);

// Installing: every file, checked against the build's integrity. "no-cache": the HTTP
// cache's copy is used only after the server confirms it (GitHub Pages keeps files for 10
// minutes, and index.html's name stays the same from build to build). One file that does
// not come, or not as built, fails the install; the browser tries again at its next
// check, and the build that runs goes on running.
self.addEventListener("install", (event) => {
  event.waitUntil(
    (async () => {
      // Everything first, the cache after: a file that fails leaves no empty cache. No
      // redirect either: a redirected response kept for ./index.html would fail a
      // navigation served from the cache.
      const fetched = await Promise.all(
        FILES.map(async ([path, integrity]) => {
          const url = new URL(path, SCOPE).href;
          const response = await fetch(url, { cache: "no-cache", redirect: "error", integrity });
          if (!response.ok || response.redirected) {
            throw new Error("a file of the build did not come");
          }
          return [url, response];
        }),
      );
      const cache = await caches.open(CACHE);
      try {
        await Promise.all(fetched.map(([url, response]) => cache.put(url, response)));
      } catch (error) {
        // Half a build must not stay under this build's name.
        await caches.delete(CACHE).catch(() => {});
        throw error;
      }
    })(),
  );
  // No skipWaiting() here: a new build waits for the page's word ("activate").
});

// Taking over: the caches of this scope's other builds go.
self.addEventListener("activate", (event) => {
  event.waitUntil(
    (async () => {
      const names = await caches.keys();
      await Promise.all(
        names
          .filter((name) => name.startsWith(PREFIX) && name !== CACHE)
          .map((name) => caches.delete(name)),
      );
    })(),
  );
});

// What the app's pages say (only pages of this origin can).
self.addEventListener("message", (event) => {
  switch (event.data) {
    // The user chose Reload, and nothing is being sent: this build takes over now.
    case "activate":
      event.waitUntil(self.skipWaiting());
      break;
    // Step 18 adds its messages here.
    default:
      break;
  }
});

// The build's own files, from the cache; nothing else.
self.addEventListener("fetch", (event) => {
  const request = event.request;
  if (request.method !== "GET") return;
  const url = new URL(request.url);
  if (url.origin !== self.location.origin) return;
  const key = KEYS.get(url.pathname);
  if (key === undefined) return;
  event.respondWith(
    (async () => {
      try {
        const cached = await (await caches.open(CACHE)).match(key);
        if (cached) return cached;
      } catch {
        // No cache storage here: as without the worker.
      }
      // Not kept (the browser may drop a cache when the disk is full): from the network,
      // and not stored.
      return fetch(request);
    })(),
  );
});

// Notifications while the app is open (docs/WEB-PHASE-2.md §2): a click closes the
// notification, focuses an open window of this app and tells it which room (or saved
// reminder) to open. Same-origin windows of this scope only; nothing is logged.
self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const data = event.notification.data;
  if (!data || typeof data !== "object" || typeof data.room_id !== "string") {
    return;
  }
  const message = {
    type: "notice-click",
    kind: typeof data.kind === "string" ? data.kind : "notice",
    room_id: data.room_id,
    event_id: typeof data.event_id === "string" ? data.event_id : null,
    thread: typeof data.thread === "string" ? data.thread : null,
  };
  event.waitUntil(
    (async () => {
      const inScope = (list) =>
        list.filter((client) => {
          try {
            return new URL(client.url).origin === self.location.origin && client.url.startsWith(SCOPE);
          } catch {
            return false;
          }
        });
      let list = inScope(
        await self.clients.matchAll({ type: "window", includeUncontrolled: false }),
      );
      if (list.length === 0) {
        // First visit before reload: the worker is active and showed the notification,
        // while the page itself is not yet controlled.
        list = inScope(
          await self.clients.matchAll({ type: "window", includeUncontrolled: true }),
        );
      }
      const target =
        list.find((client) => client.focused) ??
        list.find((client) => client.visibilityState === "visible") ??
        list[0];
      if (!target) return;
      if (typeof target.focus === "function") {
        await target.focus().catch(() => {});
      }
      target.postMessage(message);
    })(),
  );
});
