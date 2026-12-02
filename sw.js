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
const BUILD = "1.3.0-089c7e6bd00f4aaa";
// Every file of the build but this one: its path relative to the worker, and the
// subresource integrity of its content (post_build.py).
const FILES = [
  [
    "./fonts/DejaVuSansMono-Bold.woff2",
    "sha384-ByOT5JL5ZOKohe+HuL4Bk6tAlp5hZu+VIfe6nBCNe4rPiWPRGyxv1fFJLYJJVUTt"
  ],
  [
    "./fonts/DejaVuSansMono.woff2",
    "sha384-w4y+/9itFGK6zPAuxk6WsItlpCPjXGo//ru/WOgQ79d248MjMxJGJus85WFYA05A"
  ],
  [
    "./fonts/LICENSE",
    "sha384-grgle1y36XevlzjmAQ76+4tlxta1TkKWZ2GjVsyDXIcbdQIPjTxkl0eFDvB9Qe06"
  ],
  [
    "./icons/apple-touch-icon.png",
    "sha384-JZrPApVcTUC+bQC1Om3f0QZZ9f9hryMm0hUZo7kjNUoae06QH3ygm5Q+fjNpzytm"
  ],
  [
    "./icons/badge-96.png",
    "sha384-lG402s4AKnz0CvURBFh+Vzd3qkkTNhXqdFICFNdsvOmUnQuWtCkd2w5hfsaDVG51"
  ],
  [
    "./icons/icon-192.png",
    "sha384-zQDFmBRQjyiGSXBiCO7YALr+wEAYLQS2Hf6SwkRiuqJpGXP00iP1IMAo+5pt8LdP"
  ],
  [
    "./icons/icon-512.png",
    "sha384-L1RIAtP61r7JaSHpJc4Il6wspUKYdWwekGCzNOsHRYMUGYMoOen4hpJAr82myfxA"
  ],
  [
    "./icons/icon-maskable-512.png",
    "sha384-SVMv9qsQ8WAilrvlgbnowSBOgHD9MlP7VbC2tbo54xOhfGHFzDqFTVEDks2p8H53"
  ],
  [
    "./index.html",
    "sha384-vw++ZopZhGRGFTn9J2Z4TTSmAPw+wMB+DlkrHGc71T02GskhH5UeKIGltEW9yQ9A"
  ],
  [
    "./loader-356998453c91fd1a.js",
    "sha384-DxdatxmzzgFgR5r47MGq5KlJbYl6+zU9x+0xdAovLQjkrJkgIBBdD8IbNj+0yB+R"
  ],
  [
    "./manifest.webmanifest",
    "sha384-A8Os+Fd7nVKsz7Vb2e/L+4C+9Pa5NL2qyOsFkrpSiPtyzidiCtFMYscCGovE/lA0"
  ],
  [
    "./matrix-rat-web-46269e8c59aa4432.js",
    "sha384-zwg3pm6xfF4JajdeYKiT9kqILj6JAxieSL/AyTe9my/g9r5oldo2bYiQXoXQMRKv"
  ],
  [
    "./matrix-rat-web-46269e8c59aa4432_bg.wasm",
    "sha384-jUuTxHKS5rtwIwb+ZxKtdOFmtoMgQWx5nhQv4b/4WfEEa4mL5fkI3KaK90I4m+Dl"
  ],
  [
    "./style-d8b15bf7de6ce057.css",
    "sha384-djK9b3ZuMLcyzKzNH44tNZ8pSUylSWr3Ywxumwa8aqltB584NVsTimwu28U+CMM4"
  ]
];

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
// notification, probes top-level in-scope windows to find the one owning the live session
// (opening SCOPE if none owns it, with nothing of the room in the URL), focuses it, and
// posts the target back to it. Same-origin windows of this scope only; nothing is logged.
const PROBE_TIMEOUT_MS = 1000;
const OPEN_POLL_MS = 500;
const OPEN_WAIT_MS = 20000;

function probeWindow(client, timeoutMs) {
  return new Promise((resolve) => {
    let channel;
    try {
      channel = new MessageChannel();
    } catch {
      resolve({ owns: false, ready: false, pending: false, answered: true });
      return;
    }
    let settled = false;
    const finish = (result) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      channel.port1.onmessage = null;
      try {
        channel.port1.close();
      } catch {
        // Ignore close errors.
      }
      resolve(result);
    };
    const timer = setTimeout(
      () => finish({ owns: false, ready: false, pending: false, answered: false }),
      timeoutMs,
    );
    channel.port1.onmessage = (ev) => {
      const d = ev.data;
      const owns = !!(d && typeof d === "object" && d.owns === true);
      const ready = owns && d.ready !== false;
      const pending = !owns && !!(d && typeof d === "object" && d.pending === true);
      finish({ owns, ready, pending, answered: true });
    };
    try {
      client.postMessage({ type: "notice-probe" }, [channel.port2]);
    } catch {
      finish({ owns: false, ready: false, pending: false, answered: true });
    }
  });
}

function sleepMs(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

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
      const isTopLevelInScope = (client) => {
        if (client.frameType !== "top-level") return false;
        try {
          return new URL(client.url).origin === self.location.origin && client.url.startsWith(SCOPE);
        } catch {
          return false;
        }
      };

      const getCandidates = async () =>
        (
          await self.clients.matchAll({ type: "window", includeUncontrolled: true })
        ).filter(isTopLevelInScope);

      // Probe all clients in parallel, resolving immediately as soon as any window
      // satisfies `predicate` so a frozen/loading tab cannot delay focusing an owner or
      // delivering a click by up to `timeoutMs`. Any remaining probes finish or time out
      // on their own (closing their MessageChannel ports in `probeWindow`) and their
      // results are ignored. If no window matches, resolves with the full `round` once
      // every probe settles.
      const probeUntil = (clients, timeoutMs, predicate) => {
        if (clients.length === 0) {
          return Promise.resolve({ match: null, round: [] });
        }
        return new Promise((resolve) => {
          const round = new Array(clients.length);
          let remaining = clients.length;
          let settled = false;
          for (let i = 0; i < clients.length; i += 1) {
            const client = clients[i];
            probeWindow(client, timeoutMs).then((ans) => {
              if (settled) return;
              const entry = { client, ...ans };
              if (predicate(entry)) {
                settled = true;
                resolve({ match: entry, round: null });
                return;
              }
              round[i] = entry;
              remaining -= 1;
              if (remaining === 0) {
                settled = true;
                resolve({ match: null, round });
              }
            });
          }
        });
      };

      const focusClient = async (client) => {
        if (client && typeof client.focus === "function") {
          await client.focus().catch(() => {});
        }
      };

      // Chromium (`service_worker_window_client.cc` / `service_worker_clients.cc`) allows
      // at most ONE window interaction (`focus()` OR `openWindow()`) per notification
      // click (`ConsumeWindowInteraction()`). Every top-level matrix-rat page answers
      // `notice-probe` from the start of `start.rs`: pages still deciding session
      // ownership (fonts, Web Locks, takeover, `Shell::start` before `attach_shell`)
      // answer `{ owns: false, pending: true }`, while `?demo`, "Use here", and stopped
      // pages answer `{ owns: false, pending: false }`. Because Web Locks allow at most
      // one session owner, any `owns` answer (ready or restoring) immediately decides
      // branch 1 without waiting for slower/frozen tabs; only when no window owns does
      // the first round wait for all probes to collect `unresolved` for branches 3/4.
      const candidates = await getCandidates();
      const { match: owner, round: probed } = await probeUntil(
        candidates,
        PROBE_TIMEOUT_MS,
        (entry) => entry.owns,
      );

      // 1 & 2. Known live owner: spend the single action on `focus()` immediately while
      // user activation lasts; if still restoring, wait (<= 20 s) for ready and post.
      if (owner) {
        await focusClient(owner.client);
        let current = owner.client;
        if (!owner.ready) {
          const deadline = Date.now() + OPEN_WAIT_MS;
          let ready = false;
          while (Date.now() < deadline) {
            await sleepMs(OPEN_POLL_MS);
            const refreshed =
              typeof self.clients.get === "function"
                ? await self.clients.get(current.id).catch(() => null)
                : current;
            if (!refreshed) return;
            current = refreshed;
            const ans = await probeWindow(current, PROBE_TIMEOUT_MS);
            if (ans.answered && !ans.owns && !ans.pending) return;
            if (ans.owns && ans.ready) {
              ready = true;
              break;
            }
          }
          if (!ready) return;
        }
        current.postMessage(message);
        return;
      }

      const unresolved = probed.filter((entry) => !entry.answered || entry.pending);

      // 3. No owner and every candidate definitively answered `{ owns: false, pending: false }`
      // (or none exist): spend the single action on `openWindow(SCOPE)`, then probe all
      // in-scope top-level windows (including the opened one) until an owner is ready.
      // Never call `focus()` after `openWindow()` because the single window interaction is
      // already spent.
      if (candidates.length === 0 || unresolved.length === 0) {
        if (typeof self.clients.openWindow !== "function") return;
        const opened = await self.clients.openWindow(SCOPE).catch(() => null);
        if (!opened) return;
        const deadline = Date.now() + OPEN_WAIT_MS;
        while (Date.now() < deadline) {
          const started = Date.now();
          const live = await getCandidates();
          // Include the handle returned by openWindow if it is still live and not yet in matchAll.
          const pool = [...live];
          if (opened.id && !pool.some((c) => c.id === opened.id)) {
            const refreshed =
              typeof self.clients.get === "function"
                ? await self.clients.get(opened.id).catch(() => null)
                : opened;
            if (refreshed) pool.push(refreshed);
          } else if (!opened.id && pool.length === 0) {
            pool.push(opened);
          }
          const { match: readyOwner } = await probeUntil(
            pool,
            PROBE_TIMEOUT_MS,
            (entry) => entry.owns && entry.ready,
          );
          if (readyOwner) {
            readyOwner.client.postMessage(message);
            return;
          }
          const remaining = OPEN_POLL_MS - (Date.now() - started);
          if (remaining > 0) await sleepMs(remaining);
        }
        return;
      }

      // 4. Some candidates timed out (loading wasm / frozen) or answered `pending: true`
      // (still starting / acquiring locks before `attach_shell`): spend the single window
      // action on `focus()` for the most recently focused unresolved candidate (`matchAll`
      // order), then within the shared `OPEN_WAIT_MS` (~20 s) bound probe ALL live
      // in-scope top-level windows on each round (the focused tab included). Each round
      // resolves immediately as soon as any window answers `owns && ready` so a frozen
      // or loading tab cannot delay delivery. That way a ready owner in the background
      // gets the click at once even while the focused tab stays pending or frozen, and
      // a focused tab that lost the lock and then took over via "Use here" while the
      // other tab was still restoring is still probed and gets the click once ready —
      // always with NO second window action. Drop the click only when no live window
      // owns, is pending, or timed out, or at the shared deadline.
      const target = unresolved[0].client;
      await focusClient(target);
      const deadline = Date.now() + OPEN_WAIT_MS;
      while (Date.now() < deadline) {
        const started = Date.now();
        const live = await getCandidates();
        if (live.length === 0) return;
        const { match: readyOwner, round } = await probeUntil(
          live,
          PROBE_TIMEOUT_MS,
          (entry) => entry.owns && entry.ready,
        );
        if (readyOwner) {
          readyOwner.client.postMessage(message);
          return;
        }
        if (!round.some((e) => e.owns || e.pending || !e.answered)) return;
        const remaining = OPEN_POLL_MS - (Date.now() - started);
        if (remaining > 0) await sleepMs(remaining);
      }
    })(),
  );
});
