// Follows the sync requests of a page, for the checks that a page which stops ends all of them
// before it lets go of its locks.

// --- The syncs of a page ---
// A page has several at once: the room list's and the encryption's wait for news beside each
// other, up to 30 s, and the app asks for the bridges of its rooms on a connection of its own,
// which is answered at once. reqwest aborts the signal of every request it is done with, also
// of one that was answered. So the request that started last says nothing about the others, and
// this follows each until its answer has come whole, it failed, or the app let go of it.
// To be put into the page before it loads.
export const WATCH_SYNCS = `(() => {
  const realFetch = window.fetch;
  const all = [];
  window.__syncs = {
    all,
    running: () => all.filter((sync) => sync.to === null).length,
    // For a check that failed: each one's connection, from when to when, and how it ended.
    said: () => all.slice(-15).map((sync) => sync.by + " " + Math.round(sync.from) + "-" +
      (sync.to === null ? "" : Math.round(sync.to) + " " + sync.how)),
  };
  window.fetch = function (input, init) {
    const url = new URL(input instanceof Request ? input.url : input, location.href);
    if (!url.pathname.endsWith("/sync")) return realFetch.apply(this, arguments);
    const sync = { by: "?", from: performance.now(), to: null, how: "", status: 0 };
    all.push(sync);
    const ended = (how) => {
      if (sync.to !== null) return;
      sync.to = performance.now();
      sync.how = sync.status ? String(sync.status) : how;
    };
    // The connection's name is the app's own word; nothing else of the body is kept.
    const body = input instanceof Request ? input.clone().json() : new Response(init?.body).json();
    body.then(({ conn_id: name }) => { if (/^[a-z-]{1,16}$/.test(name)) sync.by = name; }).catch(() => {});
    const signal = init?.signal ?? (input instanceof Request ? input.signal : null);
    if (signal?.aborted) ended("let go of");
    signal?.addEventListener("abort", () => ended("let go of"), { once: true });
    const asked = realFetch.apply(this, arguments);
    asked.then((answer) => {
      sync.status = answer.status;
      return answer.clone().arrayBuffer();
    }).then(() => ended("answered"), () => ended("failed"));
    return asked;
  };
})()`;
// Does `act` (the text of an expression) in `page`, which has WATCH_SYNCS, while a sync runs, and
// says what became of the page's syncs and Web Locks: once the locks are free none may run any
// more (`left`), and none may start (`started`, `later`).
export const stopWhileSyncing = (page, act) => page.eval(`(async () => {
  const syncs = window.__syncs;
  const wait = (ms) => new Promise((done) => setTimeout(done, ms));
  const held = async () => {
    const names = (await navigator.locks.query()).held.map((lock) => lock.name);
    return ["mr.page", "mr.worker"].filter((name) => names.includes(name)).length;
  };
  const hadLocks = await held() === 2;
  const began = performance.now();
  while (syncs.running() === 0 && performance.now() - began < 8000) await wait(10);
  const running = syncs.running();
  const acted = performance.now();
  const did = ${act};
  let [left, started, freeAfter] = [-1, -1, -1];
  while (freeAfter < 0 && performance.now() - acted < 5000) {
    if (await held() === 0) {
      left = syncs.running();
      started = syncs.all.length;
      freeAfter = Math.round(performance.now() - acted);
    } else await wait(10);
  }
  await wait(600);
  return {
    did, hadLocks, running, freeAfter, left, started, later: syncs.all.length,
    acted: Math.round(acted), said: syncs.said(),
    overlayShown: !document.getElementById("overlay")?.hidden,
    note: localStorage.getItem("mr.crash_note") || "",
  };
})()`);
// Whether all of it was right, and what a check says of it: the times only when it was not.
export const stoppedItsSyncs = (it) => it.hadLocks && it.running > 0 && it.freeAfter >= 0 && it.left === 0 && it.later === it.started;
export const syncWords = (it) => ({
  hadLocks: it.hadLocks, running: it.running, freeAfter: it.freeAfter, left: it.left, syncs: `${it.started}->${it.later}`,
  ...(stoppedItsSyncs(it) ? {} : { acted: it.acted, said: it.said }),
});
