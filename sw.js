// matrix-rat moved to https://tergelius.de/matrix-rat/app/. This worker replaces the old
// app's worker on this address and retires it: it takes over at once (its own code, no page
// needs to ask), deletes the app's caches for this scope, takes the open pages (the app
// reloads itself when its worker changes, and waits while a message is being sent) and
// unregisters itself last. It answers no requests, so every load gets the notice.
"use strict";

const PREFIX = `matrix-rat ${self.registration.scope} `;

self.addEventListener("install", (event) => {
  event.waitUntil(self.skipWaiting());
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    (async () => {
      try {
        for (const name of await caches.keys()) {
          if (name.startsWith(PREFIX)) await caches.delete(name);
        }
      } catch (e) {}
      try { await self.clients.claim(); } catch (e) {}
      try { await self.registration.unregister(); } catch (e) {}
    })(),
  );
});
