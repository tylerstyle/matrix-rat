// The service worker (web/sw.js): the app starts without the network, takes over a new build, and
// shows notifications that are pushed while it is closed.

import { createHash, createHmac, randomBytes } from "node:crypto";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { info, noted, ok, pageUrl, sleep } from "./driver/run.mjs";
import { state } from "./driver/network.mjs";
import { evalInWorker, send, waitEvent, workerLog } from "./driver/devtools.mjs";
import { demoUrl, fits, GRID, Page, sizeNote } from "./driver/page.mjs";

// --- 7. The service worker (step 17) -------------------------------------------------

// A built worker's name, version and files (as tools/post_build.py wrote them).
function workerOf(dir) {
  const text = readFileSync(`${dir}/sw.js`, "utf8");
  const build = JSON.parse(text.match(/const BUILD = (".*?");/)?.[1] ?? '""');
  const files = JSON.parse(text.match(/const FILES = (\[[\s\S]*?\]);\n/)?.[1] ?? "[]");
  const onDemand = JSON.parse(text.match(/const ON_DEMAND = (\[[\s\S]*?\]);\n/)?.[1] ?? "[]");
  return { build, files, onDemand, version: build.slice(0, build.lastIndexOf("-")) };
}
// Every file of a build, as the worker names them.
function filesOf(dir) {
  return readdirSync(dir, { recursive: true })
    .filter((file) => statSync(`${dir}/${file}`).isFile())
    .map((file) => `./${file.split("\\").join("/")}`)
    .sort();
}
const integrity = (file) => `sha384-${createHash("sha384").update(readFileSync(file)).digest("base64")}`;
// The check's own addresses on the server (check/serve.py), asked from here, not the page.
const server = async (what) => (await fetch(new URL(what, pageUrl))).json();
// The paths asked of the server since the last call (each entry is "<path> <status>").
const requests = async () => (await server("__requests")).map((entry) => entry.split(" ")[0]);
// The worker's caches as a page sees them: each one's name and the addresses kept in it.
const CACHES = `(async () => { const all = {}; for (const name of await caches.keys())
  all[name] = (await (await caches.open(name)).keys()).map((r) => r.url).sort(); return all; })()`;
const REGISTRATION = `navigator.serviceWorker.getRegistration().then((r) => r ? { scope: r.scope,
  active: r.active?.state ?? null, waiting: !!r.waiting, installing: r.installing?.state ?? null,
  viaCache: r.updateViaCache } : null)`;
const prefix = `matrix-rat ${pageUrl} `;
const addresses = (built) => built.files.map(([path]) => new URL(path, pageUrl).href).sort();
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const origin = new URL(pageUrl).origin;
const homeserver = new URL("_matrix/client/versions", pageUrl).href;
const VERSIONS = `fetch(${JSON.stringify(homeserver)}, { cache: "no-store" }).then((r) => r.json()).then(() => "answered", () => "failed")`;

// --- Notifications while the app is closed (Web Push) ---------------------------------

// Headless Chromium reaches no push service: the pushes are made here as the worker gets
// them (a PushEvent with the gateway's payload), and so are the taps on them.
export async function push() {
  const page = await Page.open("push", demoUrl);
  await page.cmd("ServiceWorker.enable");
  await page.waitText("Rooms");
  let registration = null;
  for (let i = 0; i < 150 && registration?.active !== "activated"; i++) {
    await sleep(100);
    registration = await page.eval(REGISTRATION);
  }
  await send("Browser.grantPermissions", {
    permissions: ["notifications"],
    origin,
    browserContextId: page.browserContextId,
  });
  const key = randomBytes(32).toString("hex");
  const roomId = "!pushroom-secret:example.org";
  const roomName = "Push Secret Room";
  const senderName = "Push Secret Sender";
  noted.secret("key", key);
  noted.secret("room", roomId);
  noted.secret("name", roomName, senderName);
  // The page's notify::room_tag: HMAC-SHA256 over "room", the id and "", each after its
  // length (8 bytes, little-endian); the first 16 bytes in hex.
  const tagOf = (hexKey, room) => {
    const mac = createHmac("sha256", Buffer.from(hexKey, "hex"));
    for (const piece of ["room", room, ""]) {
      const bytes = Buffer.from(piece, "utf8");
      const length = Buffer.alloc(8);
      length.writeBigUInt64LE(BigInt(bytes.length));
      mac.update(length);
      mac.update(bytes);
    }
    return mac.digest().subarray(0, 16).toString("hex");
  };
  const tag = tagOf(key, roomId);
  const roomTag = `mr-room-${tag}`;
  const inWorker = (expression) => evalInWorker(page.browserContextId, pageUrl, expression);
  const postKey = (value) =>
    page.eval(`navigator.serviceWorker.ready.then((r) => {
      r.active.postMessage({ type: "push-key", key: ${JSON.stringify(value)} });
      return true;
    })`);
  const keptKey = async (want) => {
    let kept = null;
    for (let i = 0; i < 50; i++) {
      kept = await inWorker("readPushKey().then((k) => k ?? null)").catch(() => "unread");
      if (kept === want) break;
      await sleep(100);
    }
    return kept;
  };
  // A push as the worker gets it; what is shown afterwards (the earlier ones closed).
  const push = (data) =>
    inWorker(`(async () => {
      for (const n of await self.registration.getNotifications()) n.close();
      const ev = new PushEvent("push", ${data === undefined ? "{}" : `{ data: ${JSON.stringify(data)} }`});
      // Script-made ExtendableEvents forbid the native waitUntil: the promise is kept.
      const waited = [];
      ev.waitUntil = (p) => waited.push(Promise.resolve(p));
      self.dispatchEvent(ev);
      await Promise.all(waited);
      return (await self.registration.getNotifications()).map((n) => ({
        title: n.title, body: n.body, tag: n.tag, icon: n.icon, badge: n.badge, data: n.data,
      }));
    })()`);
  // A tap on the newest notification, with openWindow and focus counted, not done.
  const tap = () =>
    inWorker(`(async () => {
      const all = await self.registration.getNotifications();
      const n = all[all.length - 1];
      if (!n) return null;
      const ev = new NotificationEvent("notificationclick", { notification: n });
      const waited = [];
      ev.waitUntil = (p) => waited.push(Promise.resolve(p));
      const opened = [];
      let focused = 0;
      const origOpen = self.clients.openWindow;
      const origFocus = WindowClient.prototype.focus;
      self.clients.openWindow = (url) => { opened.push(String(url)); return Promise.resolve(null); };
      WindowClient.prototype.focus = function () { focused++; return Promise.resolve(this); };
      try {
        self.dispatchEvent(ev);
        await Promise.all(waited);
      } finally {
        self.clients.openWindow = origOpen;
        WindowClient.prototype.focus = origFocus;
      }
      return { opened, focused, left: (await self.registration.getNotifications()).length };
    })()`);

  await postKey(key);
  ok("the page hands the service worker its tag key, which it keeps for its scope",
    registration?.active === "activated" && (await keptKey(key)) === key);
  // Only a top-level window of this origin and scope is the app's: it alone hands over
  // the key, hears of a push, or is offered a tapped notification.
  const windows = await inWorker(`[
    isAppWindow({ frameType: "top-level", url: SCOPE }),
    isAppWindow({ frameType: "top-level", url: SCOPE + "?demo" }),
    isAppWindow({ frameType: "nested", url: SCOPE }),
    isAppWindow({ frameType: "auxiliary", url: SCOPE }),
    isAppWindow({ frameType: "top-level", url: "https://other.example/" }),
    isAppWindow({ frameType: "top-level", url: "not a url" }),
    isAppWindow(null),
  ]`).catch(() => null);
  ok("only a top-level window of the app's origin and scope counts as the app's",
    JSON.stringify(windows) === JSON.stringify([true, true, false, false, false, false, false]),
    JSON.stringify(windows));

  const icon = new URL("icons/icon-192.png", pageUrl).href;
  const badge = new URL("icons/badge-96.png", pageUrl).href;
  const payload = { room_id: roomId, event_id: "$push1", room_name: roomName, sender_display_name: senderName, unread: 3 };
  let shown = await push(JSON.stringify(payload));
  let mine = shown.filter((n) => n.tag === roomTag);
  ok("a push shows the room's name and who wrote, from our own icons, tagged as the page tags the room",
    shown.length === 1 && mine.length === 1 && mine[0].title === roomName &&
      mine[0].body === `New message from ${senderName}` && mine[0].icon === icon && mine[0].badge === badge &&
      mine[0].data?.room_id === roomId && mine[0].data?.push === true && mine[0].data?.tag === tag &&
      mine[0].data?.kind === "notice",
    `${shown.length} shown, ${mine.length} with the room's tag`);
  shown = await push(JSON.stringify({ room_id: roomId, sender_display_name: senderName }));
  ok("without the room's name the sender's is the title",
    shown.length === 1 && shown[0].tag === roomTag && shown[0].title === senderName &&
      shown[0].body === `New message from ${senderName}`);
  shown = await push(JSON.stringify({
    room_id: roomId,
    room_name: "Push\u202e Secret\u0007 Room",
    sender_display_name: "\u200bPush Secret Sender",
  }));
  ok("control, invisible and direction characters are taken out of the names",
    shown.length === 1 && shown[0].title === roomName && shown[0].body === `New message from ${senderName}`);
  // The joiners stay, as in the page's notifications: an emoji of several (ZWJ) and a
  // Persian word (ZWNJ).
  const joined = "Push Secret \u{1f469}\u200d\u{1f4bb} \u0645\u06cc\u200c\u062e\u0648\u0627\u0645";
  noted.secret("name", joined);
  shown = await push(JSON.stringify({ room_id: roomId, room_name: joined, sender_display_name: joined }));
  ok("the joiners of emoji and scripts stay in the names (ZWJ, ZWNJ)",
    shown.length === 1 && shown[0].title === joined && shown[0].body === `New message from ${joined}`);

  // Whatever comes, a notification is shown (iOS takes a silent subscription back).
  const bad = [
    [undefined, "matrix-rat"],
    ["", "matrix-rat"],
    ["not json", "matrix-rat"],
    ["[1, 2]", "matrix-rat"],
    ["x".repeat(5000), "matrix-rat"],
    [JSON.stringify({ room_id: "no sigil", room_name: roomName }), roomName],
    [JSON.stringify({ room_id: `!${"a".repeat(300)}` }), "matrix-rat"],
  ];
  const badShown = [];
  for (const [data, title] of bad) {
    const got = await push(data);
    badShown.push(got.length === 1 && got[0].tag === "mr-push" && got[0].title === title &&
      got[0].body === "New message" && got[0].data?.push === true && typeof got[0].data?.room_id !== "string");
  }
  ok("a push that cannot be read still shows a notification: New message, untagged by room",
    badShown.every(Boolean), badShown.map((good) => (good ? "shown" : "WRONG")).join(" "));

  // A tap with no page of the session: the app opens with the room's tag in the
  // fragment, never the room itself.
  await push(JSON.stringify(payload));
  const tapped = await tap();
  ok("a tap with no page of the session opens the app with only the room's opaque tag in the address",
    tapped?.opened.length === 1 && tapped.opened[0] === `${pageUrl}#notice=${tag}` &&
      !tapped.opened[0].includes("pushroom") && tapped.left === 0,
    tapped ? `${tapped.opened.length} opened, ${tapped.focused} focused` : "no notification");
  await push(undefined);
  const tappedPlain = await tap();
  ok("a tap on a push without a room brings the app's window to the front, opening none",
    tappedPlain?.opened.length === 0 && tappedPlain.focused === 1,
    tappedPlain ? `${tappedPlain.opened.length} opened, ${tappedPlain.focused} focused` : "no notification");

  // Push off (or a logout): the key goes, and a push no longer names the room's tag.
  await postKey(null);
  const forgot = await keptKey(null);
  shown = await push(JSON.stringify(payload));
  ok("without the key the worker tags no room, and still shows the push",
    forgot === null && shown.length === 1 && shown[0].tag === "mr-push" && shown[0].data?.tag === null &&
      shown[0].title === roomName);
  await inWorker("self.registration.getNotifications().then((all) => { all.forEach((n) => n.close()); return true; })");
  await page.close();

  // The app opened for a tap reads the tag and takes it out of the address at once
  // (with no session here it opens nothing: the room is matched after the login).
  const tapUrl = `${pageUrl}#notice=${tag}`;
  const opened = await Page.open("push-open", tapUrl);
  const loginShown = await opened.waitText("Log in to Matrix", 60000);
  const address = await opened.eval("({ hash: location.hash, path: location.pathname, search: location.search })");
  ok("the app opened for a tap takes the room's tag out of the address",
    loginShown && address.hash === "" && address.path === new URL(pageUrl).pathname && address.search === "",
    `hash ${address.hash === "" ? "gone" : "kept"}`);
  await opened.close();
  const other = await Page.open("push-other", `${pageUrl}#notice=not-a-tag`);
  await other.waitText("Log in to Matrix", 60000);
  ok("another fragment is left alone", (await other.eval("location.hash")) === "#notice=not-a-tag");
  await other.close();
}

export async function worker() {
  const dist = process.env.SMOKE_DIST;
  const next = process.env.SMOKE_NEXT || null;
  const built = workerOf(dist);
  const onDemandPaths = built.onDemand.map(([path]) => path);
  const onDisk = filesOf(dist).filter((file) => file !== "./sw.js" && !onDemandPaths.includes(file));
  const listed = built.files.map(([path]) => path);
  const wrong = built.files.filter(([path, sri]) => !onDisk.includes(path) || integrity(`${dist}/${path}`) !== sri);
  const wrongOnDemand = built.onDemand.filter(
    ([path, sri]) => !/^\.\/syntaxes-[0-9a-f]{16}\.packdump$/.test(path) || integrity(`${dist}/${path}`) !== sri,
  );
  ok("the build wrote its name, precached files, and on-demand syntax pack with integrities into the worker",
    /^\d+\.\d+\.\d+(-[\w.]+)?-[0-9a-f]{16}$/.test(built.build) && same(listed, onDisk) && wrong.length === 0 &&
      built.onDemand.length === 1 && wrongOnDemand.length === 0,
    `${built.build}: ${listed.join(" ")} | onDemand: ${onDemandPaths.join(" ")}`);
  ok("the worker's file list includes the notification icon and monochrome badge",
    listed.includes("./icons/icon-192.png") && listed.includes("./icons/badge-96.png"));
  const own = new Set([new URL(pageUrl).pathname, ...built.files.map(([path]) => new URL(path, pageUrl).pathname)]);
  const syntaxesRel = onDemandPaths[0];
  const syntaxesPath = new URL(syntaxesRel, pageUrl).pathname;
  const syntaxesHref = new URL(syntaxesRel, pageUrl).href;
  const barText = (b) => `matrix-rat ${b.version}`;

  // Cold first visit under live host headers (immutable 1y, no ETag/Last-Modified on
  // wasm/fonts/icons; no-cache on entry files): the page and the service worker's install
  // must share the disk HTTP cache so the wasm and preloaded fonts are each fetched only
  // once, not twice. Uses the fresh temporary profile's default context ("default")
  // because Chromium's incognito context uses an in-memory HTTP cache whose per-entry
  // cap rejects an uncompressed ~19 MiB wasm file.
  const wasmRel = listed.find((p) => p.endsWith("_bg.wasm"));
  const wasmPath = new URL(wasmRel, pageUrl).pathname;
  const boldFontPath = new URL("./fonts/DejaVuSansMono-Bold.woff2", pageUrl).pathname;
  await server("__live_headers");
  let cold = null;
  try {
    await server("__requests");
    cold = await Page.open("worker-cold-live-headers", demoUrl, 1280, 800, "dark", "default");
    await cold.cmd("ServiceWorker.enable");
    await cold.waitText("Rooms");
    let coldReg = null;
    for (let i = 0; i < 150 && coldReg?.active !== "activated"; i++) {
      await sleep(100);
      coldReg = await cold.eval(REGISTRATION);
    }
    const coldHasOffer = (await cold.text()).includes("Update available");
    const coldAsked = await requests();
    const wasmCount = coldAsked.filter((p) => p === wasmPath).length;
    const boldCount = coldAsked.filter((p) => p === boldFontPath).length;
    const synCount = coldAsked.filter((p) => p === syntaxesPath).length;
    ok("cold first visit under immutable/no-ETag headers downloads wasm and bold font only once, skips lazy syntaxes, and shows no spurious update banner",
      coldReg?.active === "activated" && !coldHasOffer && wasmCount === 1 && boldCount === 1 && synCount === 0,
      `active=${coldReg?.active}, offer=${coldHasOffer}, wasm=${wasmCount} (${wasmPath}), bold=${boldCount}, syntaxes=${synCount}`);
  } finally {
    if (cold) {
      await cold.eval(`(async () => {
        for (const r of await navigator.serviceWorker.getRegistrations()) await r.unregister();
        for (const name of await caches.keys()) await caches.delete(name);
      })()`).catch(() => {});
      await cold.close().catch(() => {});
    }
    await server("__default_headers");
  }

  // Corrupted HTTP cache entry for an SRI-pinned file: sw.js tries cache:"default" first,
  // catches the integrity failure, retries once with cache:"reload", and installs cleanly.
  const badgePath = new URL("./icons/badge-96.png", pageUrl).pathname;
  state.expectSriRetry = true;
  try {
    const poison = await Page.open("worker-sri-retry", new URL("passthrough-check", pageUrl).href);
    await server("__corrupt_once/icons/badge-96.png");
    const poisoned = await poison.eval(`fetch(${JSON.stringify(badgePath)}).then((r) => r.text())`);
    await server("__requests");
    await poison.cmd("ServiceWorker.enable");
    await poison.navigate(demoUrl);
    await poison.waitText("Rooms");
    let retryReg = null;
    for (let i = 0; i < 150 && retryReg?.active !== "activated"; i++) {
      await sleep(100);
      retryReg = await poison.eval(REGISTRATION);
    }
    const retryAsked = await requests();
    const cachedMagic = await poison.eval(`(async () => {
      const c = await caches.open(${JSON.stringify(prefix + built.build)});
      const r = await c.match(${JSON.stringify(new URL("./icons/badge-96.png", pageUrl).href)});
      if (!r) return null;
      const b = new Uint8Array(await r.arrayBuffer());
      return Array.from(b.slice(0, 4));
    })()`);
    ok("a corrupted HTTP cache copy fails SRI on install and recovers via one cache-reload retry",
      poisoned === "corrupted-cache-entry" && retryReg?.active === "activated" &&
        retryAsked.includes(badgePath) && same(cachedMagic, [0x89, 0x50, 0x4e, 0x47]),
      `poisoned=${poisoned}, active=${retryReg?.active}, refetched=${retryAsked.includes(badgePath)}, magic=${JSON.stringify(cachedMagic)}`);
    await poison.close();
  } finally {
    state.expectSriRetry = false;
    await server("__default_headers");
  }

  // The page the worker keeps has no preload of the wasm (sw.js, WASM_PRELOAD): the loader's
  // own fetch gets the wasm's answer, and with it the compiled code Chromium has kept. From
  // a host that sends the build as the live one does (its headers, compressed) and from one
  // that sends it as it is, with an ETag. A first visit is the network's, preload included.
  const builtPage = readFileSync(`${dist}/index.html`, "utf8");
  const wasmPreload = JSON.parse(
    readFileSync(`${dist}/sw.js`, "utf8").match(/^const WASM_PRELOAD = (".*");$/m)?.[1] ?? '""');
  const LOADED = `(() => {
    const askedBy = (end) => performance.getEntriesByType("resource")
      .filter((e) => new URL(e.name).pathname.endsWith(end)).map((e) => e.initiatorType);
    const links = (which) => document.querySelectorAll("link" + which).length;
    return { wasm: askedBy("_bg.wasm"), fonts: askedBy(".woff2"), wasmPreloads: links("[rel=preload][as=fetch]"),
      fontPreloads: links("[rel=preload][as=font]"), modulePreloads: links("[rel=modulepreload]") }; })()`;
  const KEPT_PAGE = `(async () => { const cache = await caches.open(${JSON.stringify(prefix + built.build)});
    const kept = await cache.match(${JSON.stringify(new URL("./index.html", pageUrl).href)});
    return kept ? { headers: Object.fromEntries(kept.headers), text: await kept.text() } : null; })()`;
  // One start of the app: what the page loaded, and the answer it came with.
  const start = async (tab) => {
    const answer = waitEvent("Network.responseReceived",
      (d) => d.sessionId === tab.sessionId && d.params.type === "Document", 20000)
      .then(({ response }) => response, () => null);
    await tab.navigate(demoUrl);
    const drawn = await tab.waitText("Rooms");
    const response = await answer;
    const headers = Object.fromEntries(Object.entries(response?.headers ?? {}).map(([name, value]) => [name.toLowerCase(), value]));
    return { drawn, fromWorker: response?.fromServiceWorker === true, headers, ...(await tab.eval(LOADED)) };
  };
  for (const encoding of ["br", "gzip", null]) {
    const host = encoding ? `sent as the live host does, with ${encoding}` : "sent as it is, with an ETag";
    if (encoding) {
      await server("__live_headers");
      await server(`__encode/${encoding}`);
    }
    const tab = await Page.open(`worker-kept-${encoding ?? "plain"}`, null);
    try {
      await tab.cmd("ServiceWorker.enable");
      const first = await start(tab);
      let ready = null;
      for (let i = 0; i < 150 && ready?.active !== "activated"; i++) {
        await sleep(100);
        ready = await tab.eval(REGISTRATION);
      }
      ok(`${host}: a first visit gets the page from the network, with its preload of the wasm`,
        first.drawn && !first.fromWorker && !!first.headers["content-type"] && (first.headers["content-encoding"] ?? null) === encoding &&
          !!first.headers.etag === (encoding === null) && !!first.headers["last-modified"] === (encoding === null) &&
          first.wasmPreloads === 1 && same(first.wasm, ["link"]),
        JSON.stringify({ ...first, headers: undefined, encoding: first.headers["content-encoding"] ?? null }));
      const again = await start(tab);
      ok(`${host}: started again, the worker's page asks for the wasm once, by the loader's fetch, and preloads the rest as before`,
        again.drawn && again.fromWorker && again.wasmPreloads === 0 && same(again.wasm, ["fetch"]) &&
          again.fontPreloads === 2 && same(again.fonts, ["link", "link"]) && again.modulePreloads === 1,
        JSON.stringify({ ...again, headers: undefined }));
      const keptPage = await tab.eval(KEPT_PAGE);
      const about = ["content-encoding", "content-length", "content-range", "accept-ranges", "etag", "last-modified",
        "content-digest", "repr-digest", "digest", "content-md5", "link"];
      const stale = [...new Set([again.headers, keptPage?.headers ?? {}].flatMap((all) => about.filter((name) => name in all)))];
      const lost = Object.keys(first.headers).filter((name) => !about.includes(name) &&
        (name === "date" ? !again.headers.date : first.headers[name] !== again.headers[name]));
      const secure = encoding === null || (/frame-ancestors 'none'/.test(again.headers["content-security-policy"] ?? "") &&
        again.headers["referrer-policy"] === "no-referrer" && again.headers["x-content-type-options"] === "nosniff" &&
        again.headers["x-robots-tag"] === "noindex");
      ok(`${host}: the worker's page has every header of the host's, but none about the bytes it sent`,
        again.fromWorker && secure && stale.length === 0 && same(lost, []) &&
          /^text\/html/.test(again.headers["content-type"] ?? ""),
        `about the old bytes: ${stale.join(" ") || "none"}; lost: ${lost.join(" ") || "none"}; kept: ${Object.keys(again.headers).join(" ")}`);
      ok(`${host}: the kept page is the build's, without that one tag`,
        wasmPreload !== "" && builtPage.split(wasmPreload).length === 2 &&
          keptPage?.text === builtPage.replace(wasmPreload, ""),
        `${keptPage?.text.length} of ${builtPage.length} characters, the tag has ${wasmPreload.length}`);
      await server("__requests");
      state.cut = true;
      await tab.cmd("Network.emulateNetworkConditions", { offline: true, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
      const offline = await start(tab);
      const askedOffline = (await requests()).filter((path) => path !== "/sw.js");
      await tab.cmd("Network.emulateNetworkConditions", { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
      state.cut = false;
      ok(`${host}: it starts without the network`, offline.drawn && offline.fromWorker && askedOffline.length === 0,
        `reached the server: ${askedOffline.join(" ") || "nothing"}`);
    } finally {
      state.cut = false;
      await tab.close().catch(() => {});
      await server("__default_headers");
    }
  }

  const page = await Page.open("worker", demoUrl);
  await page.cmd("ServiceWorker.enable");
  await page.waitText("Rooms");
  let registration = null;
  for (let i = 0; i < 150 && registration?.active !== "activated"; i++) {
    await sleep(100);
    registration = await page.eval(REGISTRATION);
  }
  ok("the worker registers for the page's directory, its file never from the HTTP cache, and activates",
    registration?.scope === pageUrl && registration.viaCache === "none" && registration.active === "activated",
    JSON.stringify(registration));
  ok("the first visit stays the network's: the worker does not take the page over",
    (await page.eval("navigator.serviceWorker.controller === null")) === true);
  let kept = await page.eval(CACHES);
  ok("the build's files are kept in one cache named for the build, under their own addresses only",
    same(Object.keys(kept), [prefix + built.build]) && same(kept[prefix + built.build], addresses(built)),
    Object.entries(kept).map(([name, urls]) => `${name.slice(prefix.length)}: ${urls.length} files`).join(", "));

  // Loaded again: the worker controls the page and gives it every file of the build.
  await server("__requests");
  page.responses();
  await page.navigate(demoUrl);
  const drawn = await page.waitText("Rooms");
  const controlled = await page.eval("navigator.serviceWorker.controller !== null");
  const got = page.responses().filter((r) => r.origin === origin && own.has(r.path));
  const asked = (await requests()).filter((path) => own.has(path));
  ok("loaded again, the page is the worker's: every file of the build from its cache, none from the server",
    drawn && controlled && got.length >= 5 && got.every((r) => r.fromWorker) &&
      got.some((r) => r.path.endsWith(".wasm")) && asked.length === 0,
    `from the worker: ${got.filter((r) => r.fromWorker).map((r) => r.path).join(" ")}; ` +
      `from the server: ${asked.join(" ") || "none"}`);

  // The homeserver's address (here the server's /_matrix/, as behind trunk serve's proxy):
  // the same origin, not a file of the build.
  page.responses();
  const twice = [await page.eval(VERSIONS), await page.eval(VERSIONS)];
  const matrixGot = page.responses().filter((r) => r.path === new URL(homeserver).pathname);
  const matrixAsked = (await requests()).filter((path) => path === new URL(homeserver).pathname);
  ok("a request to the homeserver's address passes through the worker to the network",
    same(twice, ["answered", "answered"]) && matrixGot.length === 2 && matrixGot.every((r) => !r.fromWorker) &&
      matrixAsked.length === 2,
    `${matrixAsked.length} of 2 reached the server, ${matrixGot.filter((r) => r.fromWorker).length} answered by the worker`);

  // Another origin, from a page in the worker's scope that is not a file of the build
  // (and has no content security policy, which would refuse the request before any worker
  // saw it).
  page.responses();
  await page.navigate(new URL("passthrough-check", pageUrl).href);
  const pageGot = page.responses().filter((r) => r.path === "/passthrough-check");
  const inScope = await page.eval("navigator.serviceWorker.controller !== null");
  const otherUrl = new URL("other", process.env.SMOKE_OTHER).href;
  const otherAnswer = await page.eval(`fetch(${JSON.stringify(otherUrl)}, { cache: "no-store" }).then((r) => r.text(), () => "failed")`);
  const otherGot = page.responses().filter((r) => r.origin === new URL(otherUrl).origin);
  const otherAsked = await requests();
  ok("a page that is not the build's, and a request to another origin, pass through the worker",
    inScope && pageGot.length === 1 && !pageGot[0].fromWorker && otherAnswer === "from the other origin" &&
      otherGot.length === 1 && !otherGot[0].fromWorker &&
      otherAsked.includes("/passthrough-check") && otherAsked.includes("other:/other"),
    `controlled: ${inScope}; the page and the other origin answered by the worker: ` +
      `${pageGot.filter((r) => r.fromWorker).length + otherGot.filter((r) => r.fromWorker).length}`);

  // A login's answer comes back as the page's address with ?code=…&state=…: the page loads
  // from the cache, and no cache ever holds such an address.
  page.responses();
  await page.navigate(new URL("?code=x&state=y", pageUrl).href);
  const answerGot = page.responses().filter((r) => r.path === new URL(pageUrl).pathname);
  let answerBar = await page.update();
  for (let i = 0; i < 100 && answerBar.version !== barText(built); i++) {
    await sleep(100);
    answerBar = await page.update();
  }
  // Step 11's start takes the answer out of the address (no login of this tab is under
  // way: it says so) while the page itself comes from the worker.
  const answerNamed = await page.waitText("No OAuth login was started here");
  const answerSearch = await page.eval("location.search");
  kept = await page.eval(CACHES);
  const keys = Object.values(kept).flat();
  ok("the address of a login's answer loads the page from the cache, is cleaned by the start, and no cache holds it",
    answerGot.length === 1 && answerGot[0].fromWorker && answerBar.version === barText(built) &&
      answerNamed && answerSearch === "" &&
      keys.length > 0 && keys.every((key) => !key.includes("code=") && !key.includes("?") && !key.includes("#")),
    `${answerBar.version}; the address's query: ${answerSearch === "" ? "gone" : "kept"}; ${keys.length} kept addresses, none with a query`);

  // Offline: the network cut for the page; it starts again from the cache. Matrix needs
  // the network.
  await server("__requests");
  state.cut = true;
  const network = (offline) => page.cmd("Network.emulateNetworkConditions",
    { offline, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  await network(true);
  await page.navigate(demoUrl);
  const offlineDrawn = await page.waitText("Rooms");
  const offlineBar = await page.update();
  const offlineMatrix = await page.eval(VERSIONS);
  const reached = await requests();
  await page.screenshot("9-offline.png");
  await network(false);
  state.cut = false;
  ok("offline, a reload starts the demo from the cache; the homeserver cannot be reached",
    offlineDrawn && offlineBar.version === barText(built) && offlineMatrix === "failed" &&
      reached.filter((path) => path !== "/sw.js").length === 0,
    `${offlineBar.version}; the homeserver: ${offlineMatrix}; reached the server: ${reached.join(" ") || "nothing"}`);

  // Lazy syntect packdump: not fetched on code-free rooms, fetched once with SRI on the
  // first fenced code block, automatically highlights the block, and serves from Cache
  // Storage offline on reload.
  const sendRustFence = async (tab, bodyLine) => {
    await tab.type("```rust");
    await tab.key("Enter", "Enter", 13, 8); // Shift+Enter newline
    await tab.type(bodyLine);
    await tab.key("Enter", "Enter", 13, 8);
    await tab.type("```");
    await tab.key("Enter", "Enter", 13);
  };
  const codeHighlighted = (tab, needle) =>
    tab.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      for (const row of g.children) {
        const cells = [...row.children];
        const txt = cells.map((s) => s.textContent || ' ').join('');
        const idx = txt.indexOf(${JSON.stringify(needle)});
        if (idx < 0) continue;
        const fnCol = idx;
        const numCol = txt.indexOf('42', idx);
        if (numCol < 0) continue;
        const cFn = getComputedStyle(cells[fnCol]).color;
        const cNum = getComputedStyle(cells[numCol]).color;
        return { cFn, cNum, distinct: cFn !== cNum };
      }
      return null;
    })()`);

  await server("__requests");
  await sendRustFence(page, "fn hello() -> u32 { 42 }");
  let hl = null;
  for (let i = 0; i < 80; i++) {
    hl = await codeHighlighted(page, "fn hello()");
    if (hl?.distinct) break;
    await sleep(100);
  }
  const synFirstAsked = (await requests()).filter((p) => p === syntaxesPath).length;
  const synCached = (await page.eval(CACHES))[prefix + built.build]?.includes(syntaxesHref) === true;
  ok("first fenced code block fetches lazy syntaxes once with SRI, highlights automatically, and caches in SW",
    synFirstAsked === 1 && hl?.distinct === true && synCached,
    `fetched=${synFirstAsked}, hl=${JSON.stringify(hl)}, cached=${synCached}`);

  await server("__requests");
  state.cut = true;
  await network(true);
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  await sendRustFence(page, "fn offline() -> u32 { 42 }");
  let hlOff = null;
  for (let i = 0; i < 80; i++) {
    hlOff = await codeHighlighted(page, "fn offline()");
    if (hlOff?.distinct) break;
    await sleep(100);
  }
  const synOfflineAsked = (await requests()).filter((p) => p !== "/sw.js");
  await network(false);
  state.cut = false;
  ok("after caching, fenced code blocks highlight offline from SW Cache Storage with zero server requests",
    hlOff?.distinct === true && synOfflineAsked.length === 0,
    `hlOff=${JSON.stringify(hlOff)}, asked=${synOfflineAsked.join(" ") || "none"}`);

  // From one build to the next (check/next-build.sh): a second tab, then the next build at
  // the same address. Also keep a lone uncontrolled first-visit tab open across the swap
  // to verify it offers the later build and Reload actually loads Build 2.
  if (next) {
    const nextBuilt = workerOf(next);
    const firstVisit = await Page.open("worker-first-visit", demoUrl);
    await firstVisit.cmd("ServiceWorker.enable");
    const dedupFirst = await Page.open("worker-dedup-first", demoUrl);
    await dedupFirst.cmd("ServiceWorker.enable");
    let dedupCtrl = null;
    let firstVisitReg = null;
    try {
      await firstVisit.waitText("Rooms");
      for (let i = 0; i < 150 && firstVisitReg?.active !== "activated"; i++) {
        await sleep(100);
        firstVisitReg = await firstVisit.eval(REGISTRATION);
      }
      const firstUncontrolled = await firstVisit.eval("navigator.serviceWorker.controller === null");
      const firstSpuriousOffer = (await firstVisit.text()).includes("Update available");

      await dedupFirst.waitText("Rooms");
      let dedupReg = null;
      for (let i = 0; i < 150 && dedupReg?.active !== "activated"; i++) {
        await sleep(100);
        dedupReg = await dedupFirst.eval(REGISTRATION);
      }
      // Open a controlled sibling in dedupFirst's browser context BEFORE the swap so Build 2
      // stays in `registration.waiting` (instead of auto-activating) when dedupFirst updates.
      dedupCtrl = await Page.open("worker-dedup-ctrl", demoUrl, 1280, 800, "dark", dedupFirst.browserContextId);
      await dedupCtrl.waitText("Rooms");

      const second = await Page.open("worker, second tab", demoUrl, 1280, 800, "dark", page.context);
      const drawn = [await second.waitText("Rooms")];
      await page.navigate(demoUrl);
      drawn.push(await page.waitText("Rooms"));
      await server("__requests");
      await server("__swap");
    // The next build's .wasm is held back, so its worker is still installing while the
    // pages start to watch it (a real network: the files take seconds to come).
    await server("__hold_wasm");
    let installing = null;
    let midBar = null;
    try {
      // The next page load asks for the worker's file: the next build's.
      await second.navigate(demoUrl);
      drawn.push(await second.waitText("Rooms"));
      for (let i = 0; i < 150 && (installing === null || installing.installing === null); i++) {
        await sleep(100);
        installing = await second.eval(REGISTRATION);
      }
      // This tab starts after the worker's `updatefound`: it finds the worker installing.
      await page.navigate(demoUrl);
      drawn.push(await page.waitText("Rooms"));
      await sleep(500);
      installing = await page.eval(REGISTRATION);
      midBar = await page.update();
    } finally {
      await server("__release_wasm");
    }
    const statusOffer = async (tab) => tab.eval(`(() => {
      const g = ${GRID}; if (!g || g.children.length === 0) return { text: '', reload: null };
      const last = g.children[g.children.length - 1];
      const cells = [...last.children];
      const text = cells.map((s) => s.textContent || ' ').join('');
      const idx = text.indexOf(' Reload ');
      let reload = null;
      if (idx >= 0) {
        const first = cells[idx].getBoundingClientRect();
        const end = cells[idx + ' Reload '.length - 1].getBoundingClientRect();
        const cx = (first.left + end.right) / 2;
        const cy = (first.top + first.bottom) / 2;
        const hit = document.elementFromPoint(cx, cy);
        const bd = document.getElementById('backdrop');
        const backdropCoversReload = !!bd && !bd.hidden && [...bd.querySelectorAll('.mr-backdrop-rect')]
          .filter((el) => !el.hidden && getComputedStyle(el).display !== 'none')
          .some((el) => {
            const r = el.getBoundingClientRect();
            return cx >= r.left && cx <= r.right && cy >= r.top && cy <= r.bottom;
          });
        const dimmed = backdropCoversReload || cells.slice(idx, idx + ' Reload '.length)
          .some((c) => parseFloat(getComputedStyle(c).opacity) < 0.8);
        reload = {
          left: first.left,
          right: end.right,
          cx,
          cy,
          width: innerWidth,
          dimmed,
          hittable: !!hit && document.getElementById('term')?.contains(hit) === true,
        };
      }
      const barEl = document.getElementById('bar');
      return {
        text,
        hasOffer: text.includes('Update available') && idx >= 0,
        reload,
        barHidden: barEl?.hidden === true,
        barHeight: barEl?.getBoundingClientRect().height ?? -1,
      };
    })()`);
    const offered = async (tab) => {
      let state = await statusOffer(tab);
      let bar = await tab.update();
      for (let i = 0; i < 300 && (!state.hasOffer || bar.button === null); i++) {
        await sleep(100);
        state = await statusOffer(tab);
        bar = await tab.update();
      }
      return { ...state, bar };
    };
    const midStatus = await statusOffer(page);
    ok("a page that starts while the next build is still installing does not offer it yet",
      installing?.installing !== null && !installing.waiting && midBar?.button === null && !midStatus.hasOffer,
      JSON.stringify(installing));
    const offer = await offered(page);
    if (!offer.hasOffer) {
      info(`registration: ${JSON.stringify(await page.eval(REGISTRATION))}`);
      info(`asked of the server since the swap: ${(await server("__requests")).join(" ")}`);
      info(`the worker's versions: ${workerLog.join("; ")}`);
    }
    ok("the next build's worker installs and waits, and the engine status line offers it with #bar hidden (both tabs drawn)",
      offer.hasOffer && offer.barHidden && offer.barHeight === 0 &&
        offer.bar.version === barText(built) && drawn.every(Boolean),
      `${offer.bar.version} | ${offer.text.trim()}`);
    // Without an offer the rest cannot be checked.
    if (offer.hasOffer) {
      await page.screenshot("10-update-offered.png");
      // On a phone: 360 px wide. #bar stays hidden, grid fits from top 0, and the
      // status-line Update available + Reload pill fit inside 360 px and are hittable.
      await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 5 });
      await page.cmd("Emulation.setDeviceMetricsOverride", { width: 360, height: 640, deviceScaleFactor: 1, mobile: true });
      await sleep(500);
      const phone = await page.waitGeometry(fits);
      const narrow = await statusOffer(page);
      ok("on a 360 px phone viewport #bar stays hidden, the grid fits, and the status-line Reload pill fits and is hittable",
        narrow.barHidden && narrow.barHeight === 0 && fits(phone) &&
          narrow.hasOffer && narrow.reload !== null &&
          narrow.reload.left >= 0 && narrow.reload.right <= narrow.reload.width && narrow.reload.hittable,
        JSON.stringify(narrow));
      await page.screenshot("10-update-phone.png");
      await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: false });
      await page.size(1280, 800);
      await sleep(500);
      const desktop = await page.waitGeometry(fits);
      ok("back on desktop #bar stays hidden and the grid fills from top 0",
        desktop.barHidden && desktop.barHeight === 0 && desktop.term.top === 0 && fits(desktop),
        sizeNote(desktop));
      const secondOffer = await offered(second);
      ok("the other tab offers it in its status line too",
        secondOffer.hasOffer && secondOffer.barHidden && secondOffer.bar.version === barText(built),
        `${secondOffer.bar.version} | ${secondOffer.text.trim()}`);
      kept = await page.eval(CACHES);
      ok("while it waits, both builds are kept", same(Object.keys(kept).sort(), [prefix + built.build, prefix + nextBuilt.build].sort()) &&
        same(kept[prefix + nextBuilt.build], addresses(nextBuilt)),
        Object.keys(kept).map((name) => name.slice(prefix.length)).join(", "));

      // Never by itself: loaded again without Reload, the page still runs the first build.
      await sleep(1000);
      await page.navigate(demoUrl);
      const stillDrawn = await page.waitText("Rooms");
      const still = await offered(page);
      const waiting = (await page.eval(REGISTRATION))?.waiting === true;
      ok("the new build never takes over by itself: loaded again, the page runs the first build and offers the next",
        stillDrawn && still.hasOffer && still.bar.version === barText(built) && waiting,
        `${still.bar.version} | waiting: ${waiting}`);

      // Command Palette offers 'Reload for new build' while an update is waiting.
      await page.key("p", "KeyP", 80, 2);
      await page.waitText("Command palette");
      await page.type("reload");
      const reloadChoice = await page.waitText("Reload for new build");
      ok("Command Palette offers 'Reload for new build' while an update is waiting", reloadChoice);
      await page.key("Escape", "Escape", 27);
      await page.waitGone("Command palette");

      // Fix 3 (Report A): status-line Update Reload pill remains un-dimmed and clickable
      // even while a modal with a backdrop (Help) is open; clicking Reload activates Build 2.
      await page.key("F1", "F1", 112);
      await page.waitText("This help");
      await sleep(100);
      const modalOffer = await statusOffer(page);
      ok("status-line Update Reload pill stays un-dimmed and hittable over an open modal with backdrop",
        modalOffer.hasOffer && modalOffer.reload !== null && !modalOffer.reload.dimmed && modalOffer.reload.hittable,
        JSON.stringify(modalOffer));
      if (modalOffer.reload) {
        await page.click(modalOffer.reload.cx, modalOffer.reload.cy);
      } else {
        await page.key("p", "KeyP", 80, 2);
        await page.waitText("Command palette");
        await page.type("reload");
        await page.waitText("Reload for new build");
        await page.key("Enter", "Enter", 13);
      }
      const updated = async (tab) => {
        let bar = null;
        for (let i = 0; i < 300 && bar?.version !== barText(nextBuilt); i++) {
          await sleep(100);
          bar = await tab.update().catch(() => null);
        }
        return bar ?? { version: "none", shown: false };
      };
      const after = await updated(page);
      const afterDrawn = await page.waitText("Rooms");
      const afterStatus = await statusOffer(page);
      await page.key("F1", "F1", 112);
      const nextHelp = await page.waitText(barText(nextBuilt));
      await page.key("Escape", "Escape", 27);
      await page.waitGone("This help");
      ok("Reload brings the next build: Help shows Build 2's version and the status-line offer is gone",
        after.version === barText(nextBuilt) && !after.shown && !afterStatus.hasOffer &&
          afterStatus.barHidden && afterDrawn && nextHelp,
        `${offer.bar.version} -> ${after.version}`);
      await page.screenshot("11-updated.png");
      const secondAfter = await updated(second);
      const secondAfterDrawn = await second.waitText("Rooms");
      const secondAfterStatus = await statusOffer(second);
      ok("the other tab follows: it loads again in the next build and its offer is gone",
        secondAfter.version === barText(nextBuilt) && !secondAfter.shown &&
          !secondAfterStatus.hasOffer && secondAfterDrawn,
        secondAfter.version);
      kept = await page.eval(CACHES);
      ok("the first build's cache is gone", same(Object.keys(kept), [prefix + nextBuilt.build]) &&
        same(kept[prefix + nextBuilt.build], addresses(nextBuilt)),
        Object.keys(kept).map((name) => name.slice(prefix.length)).join(", "));

      // Lone uncontrolled first-visit page: Build 2 is now served, so asking the
      // registration for an update installs and auto-activates Build 2 without a waiting
      // worker; the status line must still offer Reload and clicking Reload must load
      // Build 2 cleanly.
      await firstVisit.eval(`navigator.serviceWorker.getRegistration().then((r) => r?.update()).catch(() => {})`);
      const firstOffer = await offered(firstVisit);
      const stillUncontrolled = await firstVisit.eval("navigator.serviceWorker.controller === null");
      if (firstOffer.reload) {
        await firstVisit.click(firstOffer.reload.cx, firstOffer.reload.cy);
      }
      const firstAfter = await updated(firstVisit);
      const firstAfterDrawn = await firstVisit.waitText("Rooms");
      const firstControlledAfter = await firstVisit.eval("navigator.serviceWorker.controller !== null");
      const firstAfterStatus = await statusOffer(firstVisit);
      ok("uncontrolled first-visit page offers a later build and Reload loads the next build",
        firstVisitReg?.active === "activated" && firstUncontrolled && !firstSpuriousOffer &&
          firstOffer.hasOffer && firstOffer.reload !== null && stillUncontrolled &&
          firstAfter.version === barText(nextBuilt) && firstAfterDrawn &&
          firstControlledAfter && !firstAfterStatus.hasOffer,
        `${firstOffer.bar.version} -> ${firstAfter.version} (uncontrolled=${firstUncontrolled}/${stillUncontrolled}, controlledAfter=${firstControlledAfter})`);

      // Uncontrolled page with a pinned waiting worker: clicking Reload twice against the
      // same waiting worker must attach at most ONE `statechange` listener before reloading.
      await dedupFirst.eval(`navigator.serviceWorker.getRegistration().then((r) => r?.update()).catch(() => {})`);
      const dedupOffer1 = await offered(dedupFirst);
      const dedupHasWaiting = await dedupFirst.eval(`navigator.serviceWorker.getRegistration().then((r) => !!r?.waiting && navigator.serviceWorker.controller === null)`);
      // Spy AFTER Build 2 is already waiting so only `activate()` listeners are counted;
      // fail the first `postMessage("activate")` so Reload is offered again for a second click.
      await dedupFirst.eval(`(() => {
        const st = { statechangeAdds: 0, postCalls: 0 };
        const save = () => sessionStorage.setItem("mr.test_sw_dedup", JSON.stringify(st));
        save();
        const origAdd = ServiceWorker.prototype.addEventListener;
        ServiceWorker.prototype.addEventListener = function(type, fn, opts) {
          if (type === "statechange") {
            st.statechangeAdds += 1;
            save();
          }
          return origAdd.call(this, type, fn, opts);
        };
        const origPost = ServiceWorker.prototype.postMessage;
        ServiceWorker.prototype.postMessage = function(msg) {
          if (msg === "activate") {
            st.postCalls += 1;
            save();
            if (st.postCalls === 1) throw new Error("simulated first activate failure");
          }
          return origPost.apply(this, arguments);
        };
      })()`);
      if (dedupOffer1.reload) {
        await dedupFirst.click(dedupOffer1.reload.cx, dedupOffer1.reload.cy);
      }
      // Wait for first attempt to fail and return the status-line Reload button.
      let dedupOffer2 = null;
      for (let i = 0; i < 60; i++) {
        await sleep(100);
        const raw = await dedupFirst.eval(`sessionStorage.getItem("mr.test_sw_dedup")`);
        const parsed = raw ? JSON.parse(raw) : null;
        const cur = await statusOffer(dedupFirst);
        if (parsed?.postCalls >= 1 && cur.hasOffer && cur.reload) {
          dedupOffer2 = cur;
          break;
        }
      }
      if (dedupOffer2?.reload) {
        await dedupFirst.click(dedupOffer2.reload.cx, dedupOffer2.reload.cy);
      }
      const dedupAfter = await updated(dedupFirst);
      const dedupAfterDrawn = await dedupFirst.waitText("Rooms");
      const dedupStats = await dedupFirst.eval(`(() => {
        const raw = sessionStorage.getItem("mr.test_sw_dedup");
        sessionStorage.removeItem("mr.test_sw_dedup");
        return raw ? JSON.parse(raw) : null;
      })()`);
      ok("repeated Reload clicks on an uncontrolled page attach at most one statechange listener to the waiting worker",
        dedupHasWaiting && !!dedupOffer2?.reload &&
          dedupStats?.postCalls >= 2 && dedupStats?.statechangeAdds === 1 &&
          dedupAfter.version === barText(nextBuilt) && dedupAfterDrawn,
        `hasWaiting=${dedupHasWaiting}, stats=${JSON.stringify(dedupStats)}, after=${dedupAfter.version}`);
    }
    } finally {
      if (dedupCtrl) await dedupCtrl.close().catch(() => {});
      await dedupFirst.close().catch(() => {});
      await firstVisit.close().catch(() => {});
    }
  } else {
    info("no SMOKE_NEXT: the update from one build to the next is not checked");
  }
}
