// matrix-rat's service worker (docs/developers/WEB-PHASE-2.md §5, "The service worker"), written by
// hand. It keeps the app's own files of one build in a cache named for that build and
// answers the requests for exactly those files from it, so the app starts without the
// network (Matrix itself needs it). Every other request (the homeserver's, another
// origin's, any other path, anything but GET) is not touched: the browser fetches it as
// if there were no worker.
//
// tools/post_build.py fills in the constants below for each build and puts the result into
// dist/. A new build is a new worker (its bytes differ): it installs next to the running
// one and waits until a page of the app tells it to take over, after the user chose
// Reload in the top bar (web/src/service_worker.rs). It never takes over by itself. When
// it does, the older builds' caches go.
//
// The page is kept without its preload of the wasm (WASM_PRELOAD), every other file as it
// came. Chromium hands out the compiled code it has kept for a wasm once, together with
// the answer, and a preload's answer is often there before the loader asks: the code is
// lost, and the wasm compiled again. The page from the network, which a first visit gets,
// has its preload.
//
// Only the files' own addresses are ever cache keys: never a request, never an address
// with a query or a fragment (an account service sends the page back with `?code=…`).
// Nothing is logged.
"use strict";

// This build: its version and a digest of its files and of this worker (post_build.py).
const BUILD = /* build */ "";
// Every file of the build precached during install: its path relative to the worker, and
// the subresource integrity of its content (post_build.py).
const FILES = /* files */ [];
// Optional build assets fetched only on demand (never during install) and cached in this
// build's CACHE on first fetch so they work offline afterwards (e.g. syntax grammars).
const ON_DEMAND = /* on_demand */ [];
// The page's preload of the wasm, the tag as it stands in index.html (post_build.py).
const WASM_PRELOAD = /* wasm_preload */ "";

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

const ON_DEMAND_MAP = new Map();
for (const [path, integrity] of ON_DEMAND) {
  const url = new URL(path, SCOPE);
  ON_DEMAND_MAP.set(url.pathname, { key: url.href, path, integrity });
}

// Unhashed entry files whose name stays the same from build to build: always revalidate
// during install (GitHub Pages keeps files for 10 minutes). Every other file in FILES is
// either content-hashed or pinned by SHA-384 integrity, so install can reuse the browser's
// HTTP cache ("default") instead of downloading the ~7 MiB wasm a second time on first
// visit when the host sends `immutable` without ETag/Last-Modified. If a cached copy fails
// SRI (corrupted cache or an updated unhashed font/icon), retry once with "reload".
const REVALIDATE_ON_INSTALL = new Set(["./index.html", "./manifest.webmanifest"]);

async function fetchForInstall(url, path, integrity) {
  if (REVALIDATE_ON_INSTALL.has(path)) {
    const response = await fetch(url, { cache: "no-cache", redirect: "error", integrity });
    if (!response.ok || response.redirected) {
      throw new Error("a file of the build did not come");
    }
    return response;
  }
  try {
    const response = await fetch(url, { cache: "default", redirect: "error", integrity });
    if (response.ok && !response.redirected) {
      return response;
    }
  } catch {
    // Fall through to one cache-bypassing retry (e.g. stale or corrupted HTTP cache entry
    // failed SRI).
  }
  const retry = await fetch(url, { cache: "reload", redirect: "error", integrity });
  if (!retry.ok || retry.redirected) {
    throw new Error("a file of the build did not come");
  }
  return retry;
}

// What the host says of the bytes it sent, which the page as it is kept no longer has, and
// "link", which can ask for the wasm as the tag does (the page names all it needs itself).
// Every other header stays: the content security policy as the host sends it (with
// frame-ancestors, which the page's meta element cannot say), nosniff, the referrer policy.
const NOT_KEPT = [
  "content-encoding", "content-length", "content-range", "accept-ranges", "etag", "last-modified",
  "content-digest", "repr-digest", "digest", "content-md5", "link",
];

// The page as it is kept: without its preload of the wasm. A page that does not have the
// tag exactly once is not as built.
async function pageToKeep(response) {
  const around = (await response.text()).split(WASM_PRELOAD);
  if (around.length !== 2) throw new Error("the page is not as built");
  const headers = new Headers(response.headers);
  for (const name of NOT_KEPT) headers.delete(name);
  return new Response(around.join(""), { headers });
}

// Installing: every file, checked against the build's integrity. One file that does not
// come, or not as built, fails the install; the browser tries again at its next check,
// and the build that runs goes on running.
self.addEventListener("install", (event) => {
  event.waitUntil(
    (async () => {
      // Everything first, the cache after: a file that fails leaves no empty cache. No
      // redirect either: a redirected response kept for ./index.html would fail a
      // navigation served from the cache.
      const fetched = await Promise.all(
        FILES.map(async ([path, integrity]) => {
          const url = new URL(path, SCOPE).href;
          const response = await fetchForInstall(url, path, integrity);
          return [url, url === PAGE ? await pageToKeep(response) : response];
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

// A window of the app: top-level, of this origin, in this scope. Only these hand over
// the tag key, get a push's words, or are offered a tapped notification.
function isAppWindow(client) {
  if (!client || client.frameType !== "top-level" || typeof client.url !== "string") return false;
  try {
    return new URL(client.url).origin === self.location.origin && client.url.startsWith(SCOPE);
  } catch {
    return false;
  }
}

// What the app's pages say (only pages of this origin can).
self.addEventListener("message", (event) => {
  const data = event.data;
  // Notifications while the app is closed: the page's tag key, or none (see "push").
  if (data && typeof data === "object" && data.type === "push-key") {
    if (!isAppWindow(event.source)) return;
    const key = typeof data.key === "string" && PUSH_KEY.test(data.key) ? data.key : null;
    event.waitUntil(keepPushKey(key).catch(() => {}));
    return;
  }
  switch (data) {
    // The user chose Reload, and nothing is being sent: this build takes over now.
    case "activate":
      event.waitUntil(self.skipWaiting());
      break;
    default:
      break;
  }
});

// The build's own files, from the cache; on-demand assets cached on first fetch; nothing else.
self.addEventListener("fetch", (event) => {
  const request = event.request;
  if (request.method !== "GET") return;
  const url = new URL(request.url);
  if (url.origin !== self.location.origin) return;
  const key = KEYS.get(url.pathname);
  if (key !== undefined) {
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
    return;
  }
  const onDemand = ON_DEMAND_MAP.get(url.pathname);
  if (onDemand === undefined) return;
  event.respondWith(
    (async () => {
      let cache = null;
      try {
        cache = await caches.open(CACHE);
        const cached = await cache.match(onDemand.key);
        if (cached) return cached;
      } catch {
        cache = null;
      }
      const response = await fetchForInstall(onDemand.key, onDemand.path, onDemand.integrity);
      if (cache) {
        try {
          await cache.put(onDemand.key, response.clone());
        } catch {
          // Best-effort offline cache; still return the verified response.
        }
      }
      return response;
    })(),
  );
});

// Notifications while the app is closed (Web Push, see docs/NOTIFICATIONS.md):
// the user's homeserver hands each notification to the push gateway its server runs,
// which encrypts who wrote in which room (never what) for this browser alone. A push is
// ALWAYS shown, a payload that cannot be read too, as "New message": iOS takes back a
// subscription whose pushes show nothing. The notification is tagged as the page tags a
// room's own (keyed with the session's key, which the page hands over while push is on),
// so each replaces the other, and opening the room closes both.
const ICON = new URL("icons/icon-192.png", SCOPE).href;
const BADGE = new URL("icons/badge-96.png", SCOPE).href;
// The tag of a push whose room is not known, or while no key is.
const PUSH_TAG = "mr-push";
// A push is at most 4096 bytes; the gateway's payload at most 3072.
const PUSH_TEXT_MAX = 4096;
// Names as the gateway cuts them (it is ours, but the names are other people's).
const PUSH_NAME_MAX = 64;
const PUSH_KEY = /^[0-9a-f]{64}$/;
const PUSH_KEY_WAIT_MS = 2000;
const PUSH_DB = "matrix-rat-push";
const PUSH_STORE = "keys";

// Control characters, invisible ones and those that turn the direction of text, as the
// page's notify.rs takes out. The joiners (U+200C, U+200D) stay: emoji such as 👩‍💻 and
// Persian, Arabic or Indic names need them.
const UNSAFE = /[\u0000-\u001f\u007f-\u009f\u00ad\u061c\u200b\u200e\u200f\u2028-\u202e\u2060-\u206f\ufeff\ufff9-\ufffb]/g;

function cleanName(value) {
  if (typeof value !== "string") return "";
  const line = value.slice(0, PUSH_TEXT_MAX).replace(UNSAFE, "").trim();
  const chars = Array.from(line);
  return chars.length > PUSH_NAME_MAX ? `${chars.slice(0, PUSH_NAME_MAX - 1).join("")}…` : line;
}

// A room id as the page takes one: "!", printable ASCII, at most 255 bytes.
function validRoomId(value) {
  return typeof value === "string" && /^![\x21-\x7e]{1,254}$/.test(value);
}

// What a push's notification shows: the room's name or the sender's, and who wrote.
// Anything unreadable gives "New message" from "matrix-rat".
function pushNotice(text) {
  let payload = null;
  if (typeof text === "string" && text.length <= PUSH_TEXT_MAX) {
    try {
      payload = JSON.parse(text);
    } catch {
      payload = null;
    }
  }
  if (!payload || typeof payload !== "object" || Array.isArray(payload)) payload = {};
  const room = cleanName(payload.room_name);
  const sender = cleanName(payload.sender_display_name);
  return {
    title: room || sender || "matrix-rat",
    body: sender ? `New message from ${sender}` : "New message",
    roomId: validRoomId(payload.room_id) ? payload.room_id : null,
    unread: Number.isSafeInteger(payload.unread) && payload.unread > 0 ? payload.unread : 0,
  };
}

// The page's tag key, kept for this scope in a database of its own (not in the build's
// caches, which go with each build).
function pushDb() {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open(PUSH_DB, 1);
    request.onupgradeneeded = () => request.result.createObjectStore(PUSH_STORE);
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
    request.onblocked = () => reject(new Error("blocked"));
  });
}

async function withPushStore(mode, action) {
  const db = await pushDb();
  try {
    return await new Promise((resolve, reject) => {
      const tx = db.transaction(PUSH_STORE, mode);
      const request = action(tx.objectStore(PUSH_STORE));
      tx.oncomplete = () => resolve(request.result);
      tx.onerror = () => reject(tx.error);
      tx.onabort = () => reject(tx.error);
    });
  } finally {
    db.close();
  }
}

function keepPushKey(key) {
  return withPushStore("readwrite", (store) => (key ? store.put(key, SCOPE) : store.delete(SCOPE)));
}

function readPushKey() {
  return withPushStore("readonly", (store) => store.get(SCOPE));
}

function hexOf(bytes) {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

// The room's tag, as the page's notify::room_tag writes it (without "mr-room-"): HMAC-
// SHA256 with the key over "room", the room id and "", each after its length (8 bytes,
// little-endian); the first 16 bytes, in hex.
async function roomTag(keyHex, roomId) {
  if (typeof keyHex !== "string" || !PUSH_KEY.test(keyHex)) return null;
  const raw = new Uint8Array(32);
  for (let i = 0; i < 32; i += 1) raw[i] = parseInt(keyHex.slice(2 * i, 2 * i + 2), 16);
  const key = await crypto.subtle.importKey("raw", raw, { name: "HMAC", hash: "SHA-256" }, false, ["sign"]);
  const parts = ["room", roomId, ""].map((part) => new TextEncoder().encode(part));
  const framed = new Uint8Array(parts.reduce((total, part) => total + 8 + part.length, 0));
  let at = 0;
  for (const part of parts) {
    // The upper four bytes of the length stay 0.
    new DataView(framed.buffer, at, 8).setUint32(0, part.length, true);
    at += 8;
    framed.set(part, at);
    at += part.length;
  }
  const mac = new Uint8Array(await crypto.subtle.sign("HMAC", key, framed));
  return hexOf(mac.subarray(0, 16));
}

// At most `ms` for `promise`; then null.
function within(ms, promise) {
  return Promise.race([promise, new Promise((resolve) => setTimeout(() => resolve(null), ms))]);
}

// The app's windows: top-level, of this origin and scope.
async function appWindows() {
  const all = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
  return all.filter(isAppWindow);
}

self.addEventListener("push", (event) => {
  let text = null;
  try {
    text = event.data ? event.data.text() : null;
  } catch {
    text = null;
  }
  const notice = pushNotice(text);
  event.waitUntil(
    (async () => {
      let tag = null;
      if (notice.roomId) {
        try {
          tag = await within(PUSH_KEY_WAIT_MS, readPushKey().then((key) => roomTag(key, notice.roomId)));
        } catch {
          tag = null;
        }
      }
      const data = notice.roomId
        ? { kind: "notice", room_id: notice.roomId, event_id: null, thread: null, push: true, tag }
        : { push: true, tag: null };
      try {
        await self.registration.showNotification(notice.title, {
          body: notice.body,
          icon: ICON,
          badge: BADGE,
          tag: tag ? `mr-room-${tag}` : PUSH_TAG,
          renotify: true,
          data,
        });
      } catch {
        // Not allowed any more: the browser takes the subscription back itself.
      }
      if (notice.unread > 0 && typeof self.navigator.setAppBadge === "function") {
        await self.navigator.setAppBadge(notice.unread).catch(() => {});
      }
      // A page in front closes the one for the room it shows.
      try {
        for (const client of await appWindows()) client.postMessage({ type: "push-shown" });
      } catch {
        // No page: nothing to close.
      }
    })(),
  );
});

// The browser renewed or dropped the subscription: a new one is made with the same
// key where the browser made none, and the app's pages set its pusher (a page that
// starts later does so at its start).
self.addEventListener("pushsubscriptionchange", (event) => {
  event.waitUntil(
    (async () => {
      const key = event.oldSubscription?.options?.applicationServerKey || null;
      if (!event.newSubscription && key) {
        await self.registration.pushManager
          .subscribe({ userVisibleOnly: true, applicationServerKey: key })
          .catch(() => null);
      }
      try {
        for (const client of await appWindows()) client.postMessage({ type: "push-changed" });
      } catch {
        // No page: the next start sets the pusher.
      }
    })(),
  );
});

// Notifications while the app is open (docs/developers/WEB-PHASE-2.md §2): a click closes the
// notification, probes top-level in-scope windows to find the one owning the live session
// (opening SCOPE if none owns it, with nothing of the room in the URL: for a push's
// notification, its room's opaque tag in the fragment, which the page reads), focuses
// it, and posts the target back to it. Same-origin windows of this scope only; nothing
// is logged.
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
  // A push's notification whose room is not known: the app, in front or opened.
  if (data && typeof data === "object" && data.push === true && typeof data.room_id !== "string") {
    event.waitUntil(
      (async () => {
        const [first] = await appWindows();
        if (first && typeof first.focus === "function") {
          await first.focus().catch(() => {});
        } else if (typeof self.clients.openWindow === "function") {
          await self.clients.openWindow(SCOPE).catch(() => null);
        }
      })(),
    );
    return;
  }
  if (!data || typeof data !== "object" || typeof data.room_id !== "string") {
    return;
  }
  // A push's notification carries its room's tag: an app opened for it reads the room
  // from the fragment (never the room's id or name in the address).
  const pushTag =
    data.push === true && typeof data.tag === "string" && /^[0-9a-f]{32}$/.test(data.tag) ? data.tag : null;
  const message = {
    type: "notice-click",
    kind: typeof data.kind === "string" ? data.kind : "notice",
    room_id: data.room_id,
    event_id: typeof data.event_id === "string" ? data.event_id : null,
    thread: typeof data.thread === "string" ? data.thread : null,
  };
  event.waitUntil(
    (async () => {
      const getCandidates = async () =>
        (
          await self.clients.matchAll({ type: "window", includeUncontrolled: true })
        ).filter(isAppWindow);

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
        if (pushTag) {
          // The page opens the room itself once its rooms are there, however long its
          // start takes.
          await self.clients.openWindow(`${SCOPE}#notice=${pushTag}`).catch(() => null);
          return;
        }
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
