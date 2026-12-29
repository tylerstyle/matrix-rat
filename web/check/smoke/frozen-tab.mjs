// A tab the browser froze, and that wakes: it goes on, loads again, or has stopped because another
// tab took the session. The last three parts repeat this many times, at chosen moments, and run
// only when they are asked for by name.

import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { consoleLines, info, knownParts, noted, ok, only, sessionUrl, sleep, watch } from "./driver/run.mjs";
import { eventListeners, waitEvent } from "./driver/devtools.mjs";
import { Page } from "./driver/page.mjs";
import { afterStart, isSyncedScreen } from "./driver/login.mjs";
import { askServer, claimKey, logInOn, newAccount, useUpSpareKeys } from "./driver/accounts.mjs";

// Put into a page before its own scripts, with a binding `__raceNow`: tells when the page is
// at one of the moments of the store race (below), and stays there until it is frozen.
const RACE = `(() => {
  const st = window.__race = { mode: null, marks: [], puts: [], uploads: 0 };
  const signal = (what) => {
    if (st.mode !== what) return;
    st.mode = null;
    st.marks.push(["signal", Date.now()]);
    window.__raceNow(what);
    // The order to freeze is here before anything else gets its turn.
    const until = performance.now() + 150;
    while (performance.now() < until) { /* stays */ }
  };
  for (const kind of ["freeze", "resume"]) {
    document.addEventListener(kind, () => st.marks.push([kind, Date.now()]), true);
  }
  for (const name of ["arrayBuffer", "text"]) {
    const orig = Response.prototype[name];
    Response.prototype[name] = function () {
      const read = orig.apply(this, arguments);
      const url = this.url;
      if (url.includes("/sync")) read.then(() => signal("answer"), () => {});
      if (url.includes("/keys/upload")) read.then(() => { st.uploads += 1; signal("upload"); }, () => {});
      return read;
    };
  }
  const put = IDBObjectStore.prototype.put;
  IDBObjectStore.prototype.put = function (value, key) {
    const request = put.apply(this, arguments);
    if (this.name === "core" && key === "account") {
      st.puts.push(Date.now());
      signal("put");
    }
    return request;
  };
})()`;
// The bytes of the account in the crypto store of `record`'s login, as a hash, read from a
// page of the origin that runs nothing of the app's.
const accountOf = (reader, record) => reader.eval(`(async () => {
  const db = await new Promise((done, fail) => {
    const req = indexedDB.open(${JSON.stringify(`${record.store}::matrix-sdk-crypto`)});
    req.onsuccess = () => done(req.result);
    req.onerror = () => fail(req.error);
  });
  try {
    const value = await new Promise((done, fail) => {
      const req = db.transaction("core", "readonly").objectStore("core").get("account");
      req.onsuccess = () => done(req.result);
      req.onerror = () => fail(req.error);
    });
    // Nothing there would be the same before and after, and say that all is well.
    if (value === undefined) throw new Error("no account in the store");
    const plain = JSON.stringify(value, (_, v) => v instanceof ArrayBuffer ? [...new Uint8Array(v)]
      : ArrayBuffer.isView(v) ? [...new Uint8Array(v.buffer, v.byteOffset, v.byteLength)] : v);
    const hash = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(plain));
    return [...new Uint8Array(hash)].map((b) => b.toString(16).padStart(2, "0")).join("");
  } finally { db.close(); }
})()`);
// One try of the store race (below) on `tabA`, which `reader` lies over: why it does not
// count, or whether tab A's older account came over tab B's, how long after waking tab A
// wrote it, and whether it stopped.
async function raceOnce({ tabA, reader, record, mode, news, user, settle }) {
  const signalled = waitEvent("Runtime.bindingCalled", (e) => e.sessionId === tabA.sessionId, 45000).catch(() => null);
  await tabA.eval(`window.__race.mode = ${JSON.stringify(mode)}; window.__race.marks = []; window.__race.puts = []; true`);
  await news();
  const seen = await signalled;
  await tabA.cmd("Page.setWebLifecycleState", { state: "frozen" });
  await sleep(400);
  const tabB = await Page.open("race-b", null, 1280, 800, "dark", tabA.browserContextId);
  let running = false;
  let uploaded = false;
  try {
    await tabB.cmd("Page.addScriptToEvaluateOnNewDocument", { source: RACE.replace("window.__raceNow(what);", "") });
    await tabB.navigate(sessionUrl);
    const choice = await tabB.waitOverlay((o) => o.shown && o.button === "Use here", "Use here");
    if (choice?.button === "Use here") await tabB.clickOverlayButton();
    running = (await tabB.waitFor((t) => isSyncedScreen(t), "the session in tab B", 60000)) && (await afterStart(tabB, user));
    const uploadsBefore = await tabB.eval("window.__race.uploads");
    // Tab B has to write its account, which it does when it puts a new one-time key at the
    // server. The use of one key need not lead there. How many are left comes with the answer
    // to a sync, and Continuwuity answers a request that waits when a key is used up, but not
    // one asked just after that: it waits for the next event, up to 30 s. The read receipt of
    // the message is one, and with a popup over the room there is none. And where more than 50
    // are left, no new key is wanted. So the next one is used up, until tab B did it.
    for (let tries = 0; tries < 8 && !uploaded; tries++) {
      await news();
      for (let n = 0; n < 20 && !uploaded; n++) {
        await sleep(100);
        uploaded = (await tabB.eval("window.__race.uploads")) > uploadsBefore;
      }
    }
    await sleep(1000);
  } finally {
    await tabB.close().catch(() => {});
  }
  await sleep(500);
  const ofB = await accountOf(reader, record);
  await tabA.cmd("Page.setWebLifecycleState", { state: "active" });
  const stop = await tabA.waitOverlay((o) => o.shown && o.text.includes("this page stopped"), "tab A's stop", 10000);
  await sleep(settle);
  const after = await accountOf(reader, record);
  const { marks, puts } = await tabA.eval("({ marks: window.__race.marks, puts: window.__race.puts })");
  const froze = marks.find(([kind]) => kind === "freeze")?.[1] ?? 0;
  const woke = marks.find(([kind]) => kind === "resume")?.[1] ?? Infinity;
  return {
    missed: seen && froze && running && uploaded ? "" : `seen=${!!seen},froze=${!!froze},running=${running},uploaded=${uploaded}`,
    over: after !== ofB,
    late: puts.filter((at) => at >= woke).map((at) => at - woke),
    stopped: !!stop?.shown,
  };
}
// Put before a page's own scripts: its gate before the stores (`web/db_gate.js`) is never
// armed, so that nothing is refused.
const UNGATED = `(() => {
  let gate = null;
  Object.defineProperty(window, "__mrDbGate", {
    get: () => gate,
    set: (real) => { gate = Object.freeze({ ...real, arm() {} }); },
  });
})();`;

// What the parts about a frozen tab share.
const linesOf = (said) => consoleLines.filter((line) => line.includes(`matrix-rat: ${said}`)).length;
const LOADS_AGAIN = "a write was refused while the page was frozen: this page loads again";
const RUNS_ON = "page resumed: re-acquired worker lock and resumed sync";
const STOPS = "a write was refused while the page was frozen: this page stopped";
const SLEPT = "The browser put this page to sleep in the middle of its work.";
// Whether the browser would ask before leaving the page: the app's answer to `beforeunload`.
const wouldAsk = (page) => page.eval(`(() => {
  const leaving = document.createEvent("BeforeUnloadEvent");
  leaving.initEvent("beforeunload", false, true);
  window.dispatchEvent(leaving);
  return leaving.defaultPrevented;
})()`);
async function openRoomBy(page, name) {
  await page.key("k", "KeyK", 75, 2);
  await page.type(name.toLowerCase());
  if (await page.waitFor((t) => t.split("\n").slice(2).some((l) => l.slice(0, 28).includes(name)), `${name} in the list`, 30000)) {
    await page.key("Enter", "Enter", 13);
  }
  return page.waitFor((t) => t.split("\n")[0].includes(name), `the room ${name}`, 15000);
}
// Whether `said` is in the composer, and not among the messages above it.
const isWritten = (screen, said) => {
  const [above, below] = screen.split("3 Message");
  return below !== undefined && below.includes(said) && !above.includes(said);
};

// --- 9b. A tab that the browser froze, and that wakes: it runs on, it loads again, or it has stopped ---
export async function wake() {
  const run = Math.random().toString(36).slice(2, 8);
  const password = `wake-${run}-pass`;
  const user = `wake_tab_${run}`;
  const own = await newAccount(user, password);
  const sender = await newAccount(`wake_by_${run}`, password);
  const room = (await askServer(sender.token, "POST", "createRoom", { name: "Wake", preset: "private_chat", invite: [own.id] })).json?.room_id ?? "";
  noted.named("room", room);
  await askServer(own.token, "POST", `join/${encodeURIComponent(room)}`, {});
  const tab = await Page.open("wake", null);
  const dir = mkdtempSync(join(tmpdir(), "mr-wake-"));
  writeFileSync(join(dir, "wake-notes.txt"), "notes");
  let over = null;
  try {
    await tab.cmd("Runtime.addBinding", { name: "__raceNow" });
    await tab.cmd("Page.setInterceptFileChooserDialog", { enabled: true });
    await tab.cmd("Page.addScriptToEvaluateOnNewDocument", { source: RACE });
    await tab.navigate(sessionUrl);
    const { loggedIn, record } = await logInOn(tab, user, password);
    const opened = await openRoomBy(tab, "Wake");
    await useUpSpareKeys(sender.token, record);
    let sent = 0;
    const news = async () => {
      await claimKey(sender.token, record);
      sent += 1;
      await askServer(sender.token, "PUT", `rooms/${encodeURIComponent(room)}/send/m.room.message/wake_${run}_${sent}`, { msgtype: "m.text", body: `news-${sent}` });
    };
    // In the background as a real tab: another one of its window lies over it.
    over = await Page.open("wake-over", new URL("manifest.webmanifest", sessionUrl).href, 1280, 800, "dark", tab.browserContextId, false);
    await tab.cmd("Emulation.setFocusEmulationEnabled", { enabled: false });
    const freeze = async () => {
      await over.cmd("Page.bringToFront");
      await sleep(300);
      await tab.cmd("Page.setWebLifecycleState", { state: "frozen" });
      await sleep(500);
    };
    // As when its user comes back: shown, which wakes it.
    const wake = async (said) => {
      const before = linesOf(said);
      await tab.cmd("Page.bringToFront");
      await tab.cmd("Page.setWebLifecycleState", { state: "active" });
      for (let n = 0; n < 50 && linesOf(said) === before; n++) await sleep(100);
      return linesOf(said) - before;
    };
    await tab.eval("window.__sameDocument = true");

    await freeze();
    const ranOn = await wake(RUNS_ON);
    await news();
    const syncsOn = await tab.waitText("news-1", 15000);
    const same = await tab.eval("window.__sameDocument === true");
    ok("wake: a tab that was frozen while nothing was written runs on, and syncs, without loading again",
      loggedIn && opened && ranOn === 1 && syncsOn && same && !(await tab.overlay()).shown,
      `ran on=${ranOn}, synced=${syncsOn}, same document=${same}`);

    await tab.type("half a sentence");
    await sleep(2500);
    const startsBefore = linesOf("session restored");
    await freeze();
    const refused = await tab.eval(`(() => { try { indexedDB.open("mr-check"); return ""; } catch (err) { return err.name; } })()`);
    const again = await wake(LOADS_AGAIN);
    const back = await tab.waitFor((t) => isSyncedScreen(t) && t.split("\n")[0].includes("Wake") && isWritten(t, "half a sentence"),
      "the room and its draft after the reload", 30000);
    const starts = linesOf("session restored") - startsBefore;
    const anew = await tab.eval("window.__sameDocument === undefined");
    ok("wake: a tab that was refused a write while it was frozen loads again once, with the same room and its draft",
      refused === "AbortError" && again === 1 && back && starts === 1 && anew,
      `refused=${refused}, said=${again}, back=${back}, starts=${starts}, new document=${anew}`);

    // Where the browser would ask before the page is left, it does not load again by itself:
    // it stops, and says what is to be done again. Its Reload link does the rest.
    const refusedAndStops = async () => {
      // It has not loaded again by itself just now, which would be reason enough to stop.
      await tab.eval("sessionStorage.removeItem('mr.load_again'); window.__sameDocument = true");
      const starts = linesOf("session restored");
      await freeze();
      const why = await tab.eval(`(() => { try { indexedDB.open("mr-check"); return ""; } catch (err) { return err.name; } })()`);
      const stopped = await wake(STOPS);
      await sleep(1500);
      const same = await tab.eval("window.__sameDocument === true").catch(() => false);
      return { why, stopped, stays: same && linesOf("session restored") === starts, ...(await tab.overlay()) };
    };
    const reloadByHand = async (what) => {
      await tab.eval("document.getElementById('overlay-link')?.click(); true").catch(() => {});
      return tab.waitFor((t) => isSyncedScreen(t) && t.split("\n")[0].includes("Wake"), what, 30000);
    };
    const pickFile = async () => {
      const chosen = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === tab.sessionId, 15000).catch(() => null);
      await tab.key("a", "KeyA", 65, 1);
      const chooser = await chosen;
      if (chooser) await tab.cmd("DOM.setFileInputFiles", { backendNodeId: chooser.backendNodeId, files: [join(dir, "wake-notes.txt")] });
      return !!chooser && (await tab.waitFor((t) => t.includes("wake-notes.txt") && t.includes("✕"), "the picked file", 10000));
    };
    const askedBefore = await wouldAsk(tab);

    // A page the browser keeps for the back button (Safari does, with one like this) begins no
    // write there, and shown again it loads anew without asking, whatever is not sent: with the
    // gate shut it could not go on if the user said no.
    const heldBack = (await pickFile()) && (await wouldAsk(tab));
    const askedToLeave = waitEvent("Page.javascriptDialogOpening", (d) => d.sessionId === tab.sessionId, 6000).then(async () => {
      await tab.cmd("Page.handleJavaScriptDialog", { accept: true }).catch(() => {});
      return true;
    }, () => false);
    await tab.eval("window.__sameDocument = true");
    const keptRefused = await tab.eval(`(() => {
      window.dispatchEvent(new PageTransitionEvent("pagehide", { persisted: true }));
      let refused = "";
      try { indexedDB.open("mr-check"); } catch (err) { refused = err.name; }
      setTimeout(() => window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: true })), 100);
      return refused;
    })()`);
    const keptAsked = await askedToLeave;
    const keptBack = await tab.waitFor((t) => isSyncedScreen(t) && t.split("\n")[0].includes("Wake"), "the page kept for the back button", 30000);
    const keptAnew = await tab.eval("window.__sameDocument === undefined");
    ok("wake: a page kept for the back button begins no write, and loads itself again without asking when it is shown",
      heldBack && keptRefused === "AbortError" && !keptAsked && keptBack && keptAnew,
      `would ask=${heldBack}, refused=${keptRefused}, asked=${keptAsked}, back=${keptBack}, new document=${keptAnew}`);

    const waits = await pickFile();
    const askedWithFile = await wouldAsk(tab);
    const withFile = await refusedAndStops();
    const fileBack = await reloadByHand("the room after the reload by hand");
    ok("wake: with a file picked and not sent, for which the browser would ask, the tab does not load again by itself: it says that the file has to be added again",
      waits && !askedBefore && askedWithFile && withFile.why === "AbortError" && withFile.stopped === 1 && withFile.stays &&
        withFile.linkText === "Reload" && withFile.text === `${SLEPT} Reload to continue. Files or a recording that were not sent have to be added again.` && fileBack,
      `waits=${waits}, would ask=${askedBefore}/${askedWithFile}, refused=${withFile.why}, said=${withFile.stopped}, stays=${withFile.stays}, text=${withFile.text}, back=${fileBack}`);

    // A message begun to somebody there is no chat with yet, whose chat the server is still
    // making, is stored nowhere: the stopped page offers it.
    const making = [];
    const paused = {
      method: "Fetch.requestPaused",
      predicate: (d) => d.sessionId === tab.sessionId,
      resolve: (params) => {
        eventListeners.push(paused);
        making.push(params.requestId);
      },
    };
    const withBegun = {};
    eventListeners.push(paused);
    try {
      await tab.cmd("Fetch.enable", { patterns: [{ urlPattern: "*/createRoom*", requestStage: "Request" }] });
      await tab.key("p", "KeyP", 80, 2);
      await tab.waitText("Command palette", 10000);
      await tab.type("Start a direct chat");
      await tab.key("Enter", "Enter", 13);
      await tab.waitText("User ID", 10000);
      await tab.type(`@nobody_${run}:${own.id.split(":").slice(1).join(":")}`);
      await tab.key("Enter", "Enter", 13);
      for (let n = 0; n < 100 && making.length === 0; n++) await sleep(100);
      await tab.type("begun for you");
      withBegun.begun = making.length === 1 && (await tab.waitText("begun for you", 10000));
      withBegun.wouldAsk = await wouldAsk(tab);
      Object.assign(withBegun, await refusedAndStops());
      withBegun.offered = await tab.eval(`(() => {
        const button = document.getElementById("overlay-draft");
        return !button.hidden && button.textContent === "Copy unsent draft" && button.__mrDraft === "begun for you";
      })()`);
      withBegun.back = await reloadByHand("the room after the reload with a message begun");
    } finally {
      await tab.cmd("Fetch.disable").catch(() => {});
      const at = eventListeners.indexOf(paused);
      if (at >= 0) eventListeners.splice(at, 1);
    }
    ok("wake: with a message begun for a chat that is not there yet the tab does not load again by itself: it says so, and offers the message",
      withBegun.begun && withBegun.wouldAsk && withBegun.why === "AbortError" && withBegun.stopped === 1 && withBegun.stays &&
        withBegun.linkText === "Reload" && withBegun.offered && withBegun.back &&
        withBegun.text === `${SLEPT} Reload to continue. The message you began for a new chat is stored nowhere: take it along with “Copy unsent draft”, or write it again.`,
      `begun=${withBegun.begun}, would ask=${withBegun.wouldAsk}, refused=${withBegun.why}, said=${withBegun.stopped}, stays=${withBegun.stays}, text=${withBegun.text}, offers it=${withBegun.offered}, back=${withBegun.back}`);

    // A recovery key on the screen is not shown again: after the reload the app offers a new
    // one, once nothing is written in the composer.
    const composer = await tab.find("3 Message");
    if (composer) await tab.click(composer[0], composer[1] + (await tab.geometry()).cellH);
    await tab.key("End", "End", 35);
    for (let n = 0; n < "half a sentence".length; n++) await tab.key("Backspace", "Backspace", 8);
    const keyShown = async (title) => {
      const shown = await tab.waitFor((t) => t.includes(title) || t.includes("account password"), title, 30000);
      if (shown && (await tab.text()).includes("account password")) {
        await sleep(1200);
        await tab.type(password);
        await tab.key("Enter", "Enter", 13);
        await tab.waitText(title, 30000);
      }
      const flat = (await tab.text()).replace(/[│╭╮╰╯─]/g, " ").replace(/\s+/g, " ");
      const key = /\b(Es[1-9A-HJ-NP-Za-km-z]{2}(?:\s+[1-9A-HJ-NP-Za-km-z]{4}){11})\b/.exec(flat)?.[1] ?? "";
      if (key) {
        noted.recoveryKey(key);
      }
      return flat.includes(title) && !!key;
    };
    // The page of the key backup, once it shows `button` and may do it; then that button.
    const onKeyBackup = async (button, also = () => true) => {
      await tab.key("p", "KeyP", 80, 2);
      await tab.waitText("Command palette", 10000);
      await tab.type("Key backup");
      await tab.key("Enter", "Enter", 13);
      const there = await tab.waitFor((t) => t.includes(button) && !t.includes("not known yet") && also(t), `${button} on the page of the key backup`, 20000);
      const at = await tab.find(button);
      if (at) await tab.click(at[0], at[1]);
      return there && !!at;
    };
    await onKeyBackup("Set up recovery…");
    await tab.waitText("Setting up recovery backs up", 10000);
    await sleep(1200);
    await tab.key("Enter", "Enter", 13);
    const shownFirst = await keyShown("Your recovery key");
    const askedWithKey = await wouldAsk(tab);
    const withKey = await refusedAndStops();
    ok("wake: with a recovery key on the screen the tab does not load again by itself: it says how to make a new one",
      shownFirst && askedWithKey && withKey.why === "AbortError" && withKey.stopped === 1 && withKey.stays && withKey.linkText === "Reload" &&
        withKey.text === `${SLEPT} Reload to continue. If you did not save your new recovery key, make a new one: open Settings, then Key backup.`,
      `shown=${shownFirst}, would ask=${askedWithKey}, refused=${withKey.why}, said=${withKey.stopped}, stays=${withKey.stays}, text=${withKey.text}`);
    const keyBack = await reloadByHand("the room after the reload with a key");
    // By itself, at that start; put away, and then at the place the stopped page named.
    const offered = await tab.waitText("Make a new key", 25000);
    await sleep(1200);
    await tab.key("Escape", "Escape", 27);
    await tab.waitGone("Make a new key", 5000);
    const notGood = await onKeyBackup("Reset recovery key…", (t) => t.includes("you have not said") && !t.includes("your recovery key unlocks"));
    // It takes the place of another key: that is asked twice, and Enter falls on the button
    // that changes nothing.
    const makeNew = async (page) => {
      const there = await tab.waitText(page, 10000);
      await sleep(1200);
      const at = await tab.find("Make a new key");
      if (at) await tab.click(at[0], at[1]);
      return there && !!at;
    };
    const askedTwice = (await makeNew("takes the place of the one you have")) && (await makeNew("Keep the old key"));
    const shownAnew = await keyShown("Your new recovery key");
    ok("wake: the start after it offers a new recovery key, the key backup does not call the lost one good, and a new one can be made there",
      keyBack && offered && notGood && askedTwice && shownAnew,
      `back=${keyBack}, offered=${offered}, not called good=${notGood}, asked twice=${askedTwice}, made=${shownAnew}`);
    const savedAt = await tab.find("I've saved it");
    await sleep(1200);
    if (savedAt) await tab.click(savedAt[0], savedAt[1]);
    await tab.waitGone("Your new recovery key", 10000);
    for (let n = 0; n < 4 && (await tab.text()).includes("Key backup"); n++) {
      await tab.key("Escape", "Escape", 27);
      await sleep(300);
    }

    await afterStart(tab, user);
    await over.cmd("Page.bringToFront");
    await sleep(1000);
    const race = await raceOnce({ tabA: tab, reader: over, record, mode: "put", news, user, settle: 1000 });
    ok("wake: a tab frozen in a write of its keys leaves those of the tab that took over as they are, and stops",
      race.missed === "" && !race.over && race.late.length === 0 && race.stopped,
      `missed=${race.missed}, written over=${race.over}, writes after waking=${race.late.length}, stopped=${race.stopped}`);
  } finally {
    if (over) await over.close().catch(() => {});
    await tab.close().catch(() => {});
    rmSync(dir, { recursive: true, force: true });
    for (const { token } of [own, sender]) {
      await askServer(token, "POST", `rooms/${encodeURIComponent(room)}/leave`, {}).catch(() => {});
      await askServer(token, "POST", "logout/all", {}).catch(() => {});
    }
  }
}

// --- 10. Opt-in (SMOKE_ONLY=store-race, or store-race-<moment> for one): a tab that wakes, and the account in the store ---
// Tab A is frozen while it handles a sync's answer; tab B takes the session over, moves
// the account on (a one-time key is claimed, so it uploads a new one) and is closed; A
// wakes. Whether A then writes its older account over B's shows in the bytes of the
// crypto store's account, read from a third page of the origin before and after. A is
// frozen at three moments, each TRIES times (less where it wrote over it three times):
//   put     its write of the account has begun;
//   answer  the answer is read, and nothing of it is handled yet but what needs no store;
//   upload  the answer to its upload of keys is read, which the account has yet to take in.
// store-race-ungated (or store-race-ungated-<moment>) is the check of this check: with the
// gate of tab A's page out of the way its older account must be found over B's. Not at
// "upload": there nothing was seen to be written after waking without the gate either (the
// app ends its sync as it freezes), and the count alone is told.
const RACE_MOMENTS = ["put", "answer", "upload"];
export const raceRuns = ["store-race", "store-race-ungated"].flatMap((part) => {
  for (const name of [part, ...RACE_MOMENTS.map((m) => `${part}-${m}`)]) knownParts.add(name);
  return RACE_MOMENTS.filter((m) => only?.has(part) || only?.has(`${part}-${m}`))
    .map((mode) => ({ mode, gated: part === "store-race" }));
});
export async function storeRace() {
  const TRIES = 10;
  const call = async (...asked) => (await askServer(...asked)).json;
  const loginOf = async (user) => {
    const answer = await call("", "POST", "login", { type: "m.login.password",
      identifier: { type: "m.id.user", user }, password: `${user}pass`, initial_device_display_name: "smoke store-race" });
    noted.secret("token", answer?.access_token);
    return answer?.access_token ?? "";
  };
  noted.secret("password", "bobpass", "alicepass");
  const alice = await loginOf("alice");
  const tabA = await Page.open("race-a", null, 1280, 800);
  const context = tabA.browserContextId;
  let reader = null;
  let bob = "";
  let room = "";
  try {
    await tabA.cmd("Runtime.addBinding", { name: "__raceNow" });
    await tabA.cmd("Page.addScriptToEvaluateOnNewDocument", { source: RACE });
    let ungated = null;
    const loadA = async (gated) => {
      if (!gated && !ungated) {
        ungated = (await tabA.cmd("Page.addScriptToEvaluateOnNewDocument", { source: UNGATED })).identifier;
      } else if (gated && ungated) {
        await tabA.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: ungated });
        ungated = null;
      }
      await tabA.navigate(sessionUrl);
    };
    await loadA(raceRuns[0].gated);
    const { loggedIn, record } = await logInOn(tabA, "bob", "bobpass");
    bob = record.tokens.access;
    room = (await call(bob, "POST", "createRoom", { name: "Race", preset: "private_chat" }))?.room_id ?? "";
    noted.named("room", room);
    // A page of the origin that runs nothing of the app's.
    reader = await Page.open("race-reader", new URL("manifest.webmanifest", sessionUrl).href, 1280, 800, "dark", context, false);
    await useUpSpareKeys(alice, record);
    // Something for the sync to bring, and a one-time key less on the server.
    let sent = 0;
    const news = async () => {
      await claimKey(alice, record);
      sent += 1;
      await call(bob, "PUT", `rooms/${encodeURIComponent(room)}/send/m.room.message/race_${Date.now()}_${sent}`, { msgtype: "m.text", body: "news" });
    };
    await tabA.cmd("Emulation.setFocusEmulationEnabled", { enabled: false });
    await reader.cmd("Page.bringToFront");
    const restored = () => consoleLines.filter((line) => line.includes("matrix-rat: session restored")).length;
    // Tab A stays in the background, where a page draws nothing: its own line says that it runs.
    const startA = async (gated) => {
      const before = restored();
      await loadA(gated);
      for (let n = 0; n < 300 && restored() === before; n++) await sleep(100);
      await sleep(3000);
    };
    let gatedNow = raceRuns[0].gated;
    for (const { mode, gated } of raceRuns) {
      const label = `store-race${gated ? "" : "-ungated"} "${mode}"`;
      if (gated !== gatedNow) await startA(gated);
      gatedNow = gated;
      let tried = 0;
      let over = 0;
      let late = 0;
      let noticed = 0;
      let lateMost = 0;
      const missed = [];
      for (let i = 0; i < TRIES && over < 3; i++) {
        watch(`${label}, ${i + 1}`);
        const one = await raceOnce({ tabA, reader, record, mode, news, user: "bob", settle: 2500 });
        if (one.missed) {
          missed.push(one.missed);
        } else {
          tried += 1;
          info(`${label} ${tried}: ${one.over ? "written over" : "as tab B left it"}, ${one.late.length} write(s) after waking`);
          if (one.over) over += 1;
          if (one.late.length > 0) late += 1;
          lateMost = Math.max(lateMost, ...one.late);
          if (one.stopped) noticed += 1;
        }
        await startA(gated);
      }
      info(`${label}: ${tried} tries, the account written over in ${over}, tab A wrote it after waking in ${late}` +
        ` (at most ${lateMost} ms after), tab A stopped in ${noticed}${missed.length ? `; not counted: ${missed.join(" | ")}` : ""}`);
      if (gated) {
        ok(`${label}: a tab that wakes leaves the other tab's account as it is, and stops`,
          loggedIn && tried >= 5 && over === 0 && late === 0 && noticed === tried,
          `written over in ${over} of ${tried}, written at all in ${late}, stopped in ${noticed}`);
      } else if (mode === "upload") {
        ok(`${label}: counted without the gate`, loggedIn && tried >= 5, `written over in ${over} of ${tried}`);
      } else {
        ok(`${label}: without the gate the check sees the older account written over the other tab's`,
          loggedIn && over > 0, `${over} of ${tried}`);
      }
    }
  } finally {
    watch("store-race, the end");
    await tabA.close().catch(() => {});
    if (reader) await reader.close().catch(() => {});
    if (room) {
      await call(bob, "POST", `rooms/${encodeURIComponent(room)}/leave`, {}).catch(() => {});
      await call(bob, "POST", `rooms/${encodeURIComponent(room)}/forget`, {}).catch(() => {});
    }
    for (const token of [bob, alice]) if (token) await call(token, "POST", "logout", {}).catch(() => {});
  }
}

// --- 11. Opt-in (SMOKE_ONLY=wake-count, or wake-count-<case> for one): what the gate at the database has to refuse ---
// The page's gate shuts the databases to writing while the page is frozen and until it knows,
// awake again, that the session is still its own (`on_resume`). A write refused then costs a
// reload. This counts, on a page nobody takes the session from, how often that is: the page's
// own gate is out of the way, the script below stands in its place, refuses nothing, and
// notes from `freeze` until `on_resume` has settled each write transaction begun, each
// database opened or deleted, and the write transactions still open at the freeze. Of those
// the gate aborts the ones with a request still waiting; Chromium refuses to abort one
// whose requests are all answered, as it is being written already. Each case freezes and
// wakes its page TRIES times:
//   idle       nothing happens meanwhile;
//   idle-long  nothing, but for longer than the server holds a sync request open;
//   news       a message and the use of a one-time key wait for the page as it wakes;
//   mid-sync   frozen while a sync's answer is handled: as its first write begins, in the
//              next try its second, up to the fifth (or once all of it is handled);
//   phone      as news, on a phone's screen with a CPU four times slower.
// With "-ended" at the end of the name, the script also ends the open sync requests as the
// page freezes.
const WAKE_CASES = {
  idle: { asleep: 1500 },
  "idle-long": { asleep: 35000 },
  news: { asleep: 1500, news: true },
  "mid-sync": { asleep: 1500, news: true, mid: true },
  phone: { asleep: 1500, news: true, phone: true },
};
export const wakeRuns = [false, true].map((ended) => Object.keys(WAKE_CASES).filter((name) => {
  const parts = ended ? ["wake-count", `wake-count-${name}-ended`] : ["wake-count", `wake-count-${name}`];
  for (const known of parts) knownParts.add(known);
  return parts.some((asked) => only?.has(asked));
}));
export async function wakeCount() {
  const TRIES = 20;
  const run = Math.random().toString(36).slice(2, 8);
  const password = `wake-${run}-pass`;
  noted.secret("password", password);
  const GATE = (endSyncs) => `(() => {
    const st = window.__gate = { shut: false, froze: 0, woke: 0, settled: 0, begun: [], open: [],
      syncsOpen: 0, syncsEnded: 0, endedLate: 0, ranFrozen: 0, answersLate: 0, spans: [], armed: null, last: 0 };
    const now = () => performance.now();
    // "crypto", "event_cache", ...: the name's first half is this login's own, and all there
    // is of the state store's name.
    const kind = (name) => (/::(.+)$/.exec(String(name))?.[1] ?? "state").replace(/^matrix-sdk-/, "");
    const writes = new Map();
    const syncs = new Set();
    const note = (what) => {
      st.last = now();
      if (st.shut) st.begun.push([what, st.woke ? Math.round(now() - st.woke) : -1]);
    };
    // The answer being handled: when it was read, its last write so far, how many it had.
    const answer = () => st.spans[st.spans.length - 1];
    const midSync = () => {
      st.armed = null;
      window.__gateNow("mid-sync");
      // The order to freeze is here before most else gets its turn.
      const until = now() + 150;
      while (now() < until) { /* stays */ }
    };
    // A sync's request that is over while the page freezes or sleeps.
    const syncEnded = () => {
      st.syncsEnded += 1;
      if (st.ranFrozen) st.endedLate += 1;
    };
    const begin =IDBDatabase.prototype.transaction;
    IDBDatabase.prototype.transaction = function (stores, mode) {
      const tx = begin.apply(this, arguments);
      if (mode !== undefined && mode !== "readonly") {
        const names = typeof stores === "string" ? [stores] : [...stores];
        const what = "write " + kind(this.name) + "(" + names.join("+") + ")";
        note(what);
        writes.set(tx, { what, requests: [], committed: false });
        const ended = () => {
          writes.delete(tx);
          st.last = now();
          if (!st.shut && answer()) answer()[1] = now();
        };
        tx.addEventListener("complete", ended);
        tx.addEventListener("abort", ended);
        if (!st.shut && answer()) answer()[2] += 1;
        if (st.armed && answer()?.[0] > st.armed.at && answer()[2] >= st.armed.write) midSync();
      }
      return tx;
    };
    for (const [proto, methods] of [
      [IDBObjectStore.prototype, ["add", "put", "delete", "clear", "get", "getKey", "getAll", "getAllKeys", "count", "openCursor", "openKeyCursor"]],
      [IDBIndex.prototype, ["get", "getKey", "getAll", "getAllKeys", "count", "openCursor", "openKeyCursor"]],
      [IDBCursor.prototype, ["update", "delete"]],
    ]) {
      for (const method of methods) {
        const real = proto[method];
        proto[method] = function () {
          const request = real.apply(this, arguments);
          writes.get(request.transaction)?.requests.push(request);
          return request;
        };
      }
    }
    // The SDK commits by itself: from then on nothing can undo the write, though its requests
    // still wait for their answers.
    const commit = IDBTransaction.prototype.commit;
    IDBTransaction.prototype.commit = function () {
      const write = writes.get(this);
      if (write) write.committed = true;
      return commit.apply(this, arguments);
    };
    for (const method of ["open", "deleteDatabase"]) {
      const real = IDBFactory.prototype[method];
      IDBFactory.prototype[method] = function (name) {
        note((method === "open" ? "open " : "delete ") + kind(name));
        return real.apply(this, arguments);
      };
    }
    const realFetch = window.fetch;
    window.fetch = function (input, init) {
      const url = typeof input === "string" ? input : (input && input.url) || String(input);
      if (!/\\/sync(\\?|$)/.test(url)) return realFetch.apply(this, arguments);
      let request = new Request(input, init);
      const sync = { end: null };
      request.signal.addEventListener("abort", () => {
        if (syncs.delete(sync) && st.shut && !st.woke) syncEnded();
      }, { once: true });
      if (${endSyncs}) {
        const own = new AbortController();
        const theirs = request.signal;
        if (theirs.aborted) own.abort(theirs.reason);
        else theirs.addEventListener("abort", () => own.abort(theirs.reason), { once: true });
        request = new Request(request, { signal: own.signal });
        sync.end = () => {
          syncs.delete(sync);
          syncEnded();
          own.abort();
        };
      }
      syncs.add(sync);
      const asked = realFetch.call(this, request);
      asked.then((res) => { res.__sync = sync; }, () => { syncs.delete(sync); });
      if (st.armed && answer()?.[0] > st.armed.at && answer()[2] > 0) midSync();
      return asked;
    };
    for (const name of ["arrayBuffer", "text"]) {
      const real = Response.prototype[name];
      Response.prototype[name] = function () {
        const read = real.apply(this, arguments);
        const sync = this.__sync;
        if (sync) read.then(() => {
          syncs.delete(sync);
          st.last = now();
          if (st.shut) st.answersLate += 1;
          else st.spans.push([now(), 0, 0]);
        }, () => { syncs.delete(sync); });
        return read;
      };
    }
    document.addEventListener("freeze", () => {
      st.shut = true;
      st.froze = now();
      st.woke = st.settled = st.syncsEnded = st.endedLate = st.ranFrozen = st.answersLate = 0;
      st.begun = [];
      st.open = [...writes.values()].map(({ what, requests, committed }) =>
        [what, committed ? 0 : requests.filter((r) => r.readyState === "pending").length]);
      st.syncsOpen = syncs.size;
      for (const sync of [...syncs]) if (sync.end) sync.end();
      // A task of its own: it runs only after the wake, unless the page is not quite asleep.
      const { port1, port2 } = new MessageChannel();
      port1.onmessage = () => { if (!st.woke) st.ranFrozen = now(); };
      port2.postMessage(0);
    }, true);
    document.addEventListener("resume", () => { st.woke = now(); }, true);
    // The word of on_resume, said in the same turn that opens the app's own write fence.
    const log = console.log;
    console.log = function (line) {
      if (st.woke && !st.settled && String(line).includes("page resumed: re-acquired worker lock")) {
        st.settled = now();
        st.shut = false;
      }
      return log.apply(this, arguments);
    };
    // A sync waits at the server, and nothing has been written for a second.
    window.__gateCalm = () => !st.shut && syncs.size > 0 && writes.size === 0 && now() - st.last > 1000;
  })()`;
  const median = (values) => {
    const sorted = [...values].sort((a, b) => a - b);
    return sorted.length ? sorted[Math.floor(sorted.length / 2)] : 0;
  };
  const tally = (names) => {
    const counts = new Map();
    for (const name of names) counts.set(name, (counts.get(name) ?? 0) + 1);
    return [...counts].sort((a, b) => b[1] - a[1]).map(([name, n]) => `${n}x ${name}`).join(", ") || "nothing";
  };
  const sender = await newAccount(`wake_sender_${run}`, password);
  const countWakes = async (name, ended) => {
    const { asleep, news, mid, phone } = WAKE_CASES[name];
    const label = ended ? `${name}-ended` : name;
    const user = `wake_${label.replaceAll("-", "_")}_${run}`;
    const own = await newAccount(user, password);
    const room = (await askServer(sender.token, "POST", "createRoom", { name: "Wake", preset: "private_chat", invite: [own.id] })).json?.room_id ?? "";
    noted.named("room", room);
    await askServer(own.token, "POST", `join/${encodeURIComponent(room)}`, {});
    const page = await Page.open(`wake-${label}`, null, 1280, 800);
    let spacer = null;
    try {
      await page.cmd("Runtime.addBinding", { name: "__gateNow" });
      await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: UNGATED + GATE(ended) });
      await page.navigate(sessionUrl);
      const { loggedIn, record } = await logInOn(page, user, password);
      if (phone) {
        await page.size(390, 844, true);
        await page.cmd("Emulation.setCPUThrottlingRate", { rate: 4 });
      }
      await useUpSpareKeys(sender.token, record);
      let sent = 0;
      const tell = async () => {
        await claimKey(sender.token, record);
        sent += 1;
        await askServer(sender.token, "PUT", `rooms/${encodeURIComponent(room)}/send/m.room.message/wake_${run}_${sent}`, { msgtype: "m.text", body: `news ${sent}` });
      };
      const calm = async () => {
        for (let n = 0; n < 300; n++) {
          if (await page.eval("window.__gateCalm()").catch(() => false)) return true;
          await sleep(100);
        }
        return false;
      };
      // In the background as a real tab: another one of its window lies over it.
      spacer = await Page.open(`wake-${label}-over`, null, 1280, 800, "dark", page.browserContextId, false);
      await page.cmd("Emulation.setFocusEmulationEnabled", { enabled: false });
      const tries = [];
      const missed = [];
      for (let i = 0; i < TRIES; i++) {
        watch(`wake-count ${label}, ${i + 1}`);
        const quiet = await calm();
        await spacer.cmd("Page.bringToFront");
        await sleep(300);
        const hidden = await page.eval("document.visibilityState === 'hidden'");
        let seen = true;
        if (mid) {
          const signalled = waitEvent("Runtime.bindingCalled", (e) => e.sessionId === page.sessionId, 30000).catch(() => null);
          await page.eval(`window.__gate.armed = { at: performance.now(), write: ${1 + (i % 5)} }; true`);
          await tell();
          seen = !!(await signalled);
        }
        await page.cmd("Page.setWebLifecycleState", { state: "frozen" });
        await sleep(300);
        if (news && !mid) await tell();
        await sleep(asleep);
        // As when its user comes back: shown, which wakes it.
        await page.cmd("Page.bringToFront");
        await page.cmd("Page.setWebLifecycleState", { state: "active" });
        let one = null;
        for (let n = 0; n < 100 && !one?.settled; n++) {
          await sleep(100);
          one = await page.eval("(({ spans, ...rest }) => rest)(window.__gate)");
        }
        if (quiet && hidden && seen && one?.froze && one.woke && one.settled) tries.push(one);
        else missed.push(`quiet=${quiet},hidden=${hidden},seen=${seen},froze=${!!one?.froze},woke=${!!one?.woke},settled=${!!one?.settled}`);
      }
      const answers = (await page.eval("window.__gate.spans")).filter(([, until]) => until > 0);
      const spans = answers.map(([at, until]) => until - at);
      const again = await calm();
      const late = (one) => one.begun.filter(([, at]) => at >= 0);
      const early = (one) => one.begun.filter(([, at]) => at < 0);
      const cut = (one) => one.open.some(([, waiting]) => waiting > 0);
      const hit = tries.flatMap((one, i) => (one.begun.length > 0 || cut(one) ? [i + 1] : []));
      const settled = tries.map((one) => one.settled - one.woke);
      info(`wake-count ${label}: refused in ${hit.length} of ${tries.length}${hit.length ? `, try ${hit.join(", ")}` : ""}` +
        ` (begun awake in ${tries.filter((one) => late(one).length > 0).length}, begun while freezing in ${tries.filter((one) => early(one).length > 0).length},` +
        ` cut off by the freeze in ${tries.filter(cut).length})`);
      info(`wake-count ${label}: begun awake: ${tally(tries.flatMap((one) => late(one).map(([what]) => what)))}`);
      info(`wake-count ${label}: begun while freezing: ${tally(tries.flatMap((one) => early(one).map(([what]) => what)))}`);
      info(`wake-count ${label}: open at the freeze: ${tally(tries.flatMap((one) => one.open.map(([what, waiting]) => `${what}${waiting ? "" : " being written already"}`)))}`);
      info(`wake-count ${label}: on_resume settled after ${median(settled).toFixed(0)} ms (at most ${Math.max(0, ...settled).toFixed(0)});` +
        ` sync requests open at the freeze ${tally(tries.map((one) => `${one.syncsOpen}`))}, ended before the sleep ${tally(tries.map((one) => `${one.syncsEnded - one.endedLate}`))}, in it ${tally(tries.map((one) => `${one.endedLate}`))};` +
        ` a task ran in the sleep in ${tries.filter((one) => one.ranFrozen > 0).length};` +
        ` answers read before it settled ${tally(tries.map((one) => `${one.answersLate}`))};` +
        ` an answer has ${median(answers.map(([, , writes]) => writes))} write(s), the last over ${median(spans).toFixed(0)} ms after it` +
        ` (at most ${Math.max(0, ...spans).toFixed(0)}, ${spans.length} answers)` +
        `${missed.length ? `; not counted: ${missed.join(" | ")}` : ""}`);
      ok(`wake-count ${label}: every wake was counted, and the page syncs on`, loggedIn && tries.length === TRIES && again,
        `${tries.length} of ${TRIES}, synced again=${again}`);
    } finally {
      if (spacer) await spacer.close().catch(() => {});
      await page.close().catch(() => {});
      for (const { token } of [own, sender]) await askServer(token, "POST", `rooms/${encodeURIComponent(room)}/leave`, {}).catch(() => {});
      await askServer(own.token, "POST", "logout/all", {}).catch(() => {});
    }
  };
  // One after the other: they share the check's one watch, and the slowed phone its processor.
  for (const [ended, names] of [[false, wakeRuns[0]], [true, wakeRuns[1]]]) {
    for (const name of names) {
      await countWakes(name, ended).catch((e) =>
        ok(`wake-count ${name}${ended ? "-ended" : ""}: ran to its end`, false, String(e?.message ?? e).slice(0, 80)));
    }
  }
  await askServer(sender.token, "POST", "logout", {});
}

// --- 12. Opt-in (SMOKE_ONLY=wake-again, wake-again-sync or wake-again-send): what a reload after a refused write keeps ---
// A page in an encrypted room is frozen in the middle of its work, by a script that stays at
// the chosen place until the order to freeze is there. After waking, its worker lock comes
// back 0.4 s late, as on a slow device: the work goes on before the page is known to be the
// session's, its own gate refuses the next write, and it loads again. (The write at the
// chosen place itself is mostly committed already, and stored.) Every message has a room key
// of its own (`rotation_period_msgs`), so a key that was lost shows at once.
//   sync  while a sync's answer is handled, which brings a message, its room key and the use
//         of a one-time key: as the first write begins, in the next try the second, up to the
//         fifth. After it the message is there, the draft is sent, and another one is read.
//   send  after a message was sent: as the first write after Enter begins, up to the sixth, or
//         as its request goes out. After it the message is in the room once, or it is back
//         in the composer, from where it is sent. A page frozen before its send queue said
//         that it has the message does not load again by itself: it stops, says to look
//         whether the message was sent, and its Reload link is clicked here.
export const againRuns = ["sync", "send"].filter((kind) => {
  for (const name of ["wake-again", `wake-again-${kind}`]) knownParts.add(name);
  return only?.has("wake-again") || only?.has(`wake-again-${kind}`);
});
export async function wakeAgain() {
  // So many reloads of each kind are asked for, in at most twice as many tries: where the
  // chosen write is the last of its answer, nothing is left to refuse, and the page runs on.
  const WANTED = { sync: 20, send: 14 };
  const CUT = `(() => {
    const st = window.__cut = { at: null, read: false, writes: 0, last: 0, slow: false };
    const ask = LockManager.prototype.request;
    LockManager.prototype.request = function (name, ...rest) {
      if (name !== "mr.worker" || !st.slow) return ask.call(this, name, ...rest);
      st.slow = false;
      return new Promise((done) => setTimeout(done, 400)).then(() => ask.call(this, name, ...rest));
    };
    const now = () => {
      st.at = null;
      st.slow = true;
      window.__cutNow("");
      // The order to freeze is here before most else gets its turn.
      const until = performance.now() + 150;
      while (performance.now() < until) { /* stays */ }
    };
    const begin = IDBDatabase.prototype.transaction;
    IDBDatabase.prototype.transaction = function (stores, mode) {
      const tx = begin.apply(this, arguments);
      if (mode !== undefined && mode !== "readonly") {
        const ended = () => { st.last = performance.now(); };
        ended();
        tx.addEventListener("complete", ended);
        if (st.at?.write && (st.at.kind === "send" || st.read) && ++st.writes >= st.at.write) now();
      }
      return tx;
    };
    for (const name of ["arrayBuffer", "text"]) {
      const real = Response.prototype[name];
      Response.prototype[name] = function () {
        const read = real.apply(this, arguments);
        if (this.url.includes("/sync")) read.then(() => { st.read = !!st.at; }, () => {});
        return read;
      };
    }
    const realFetch = window.fetch;
    window.fetch = function (input) {
      const url = typeof input === "string" ? input : (input && input.url) || String(input);
      const answer = realFetch.apply(this, arguments);
      if (st.at?.request && url.includes("/send/m.room.encrypted/")) now();
      return answer;
    };
    window.__cutCalm = () => performance.now() - st.last > 1000;
  })()`;
  const run = Math.random().toString(36).slice(2, 8);
  const password = `again-${run}-pass`;
  const user = `again_${run}`;
  const friendName = `again_friend_${run}`;
  const own = await newAccount(user, password);
  const friendOwn = await newAccount(friendName, password);
  const room = (await askServer(friendOwn.token, "POST", "createRoom", { name: "Again", preset: "private_chat", invite: [own.id],
    initial_state: [{ type: "m.room.encryption", state_key: "", content: { algorithm: "m.megolm.v1.aes-sha2", rotation_period_msgs: 1 } }] })).json?.room_id ?? "";
  noted.named("room", room);
  await askServer(own.token, "POST", `join/${encodeURIComponent(room)}`, {});
  const page = await Page.open("again", null);
  const friend = await Page.open("again-friend", null);
  let over = null;
  try {
    await page.cmd("Runtime.addBinding", { name: "__cutNow" });
    await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: CUT });
    await page.navigate(sessionUrl);
    const { loggedIn, record } = await logInOn(page, user, password);
    await friend.navigate(sessionUrl);
    const friendIn = await logInOn(friend, friendName, password);
    // The logins of the check's own would get every key too.
    for (const { token } of [own, friendOwn]) await askServer(token, "POST", "logout", {});
    const ready = loggedIn && friendIn.loggedIn && (await openRoomBy(page, "Again")) && (await openRoomBy(friend, "Again"));
    const by = friendIn.record.tokens.access;
    await useUpSpareKeys(by, record);
    const composer = async (of) => {
      const cell = await of.find("3 Message");
      if (cell) await of.click(cell[0], cell[1] + (await of.geometry()).cellH);
    };
    const say = async (of, text) => {
      await composer(of);
      await of.type(text);
      await of.key("Enter", "Enter", 13);
    };
    const reads = (of, text, wait = 30000) => of.waitFor((t) => (t.split("3 Message")[0] ?? "").includes(text), "the other side's message", wait);
    await say(friend, "hello-there");
    await say(page, "hello-back");
    const bothRead = (await reads(page, "hello-there")) && (await reads(friend, "hello-back"));
    over = await Page.open("again-over", new URL("manifest.webmanifest", sessionUrl).href, 1280, 800, "dark", page.browserContextId, false);
    await page.cmd("Emulation.setFocusEmulationEnabled", { enabled: false });
    let asked = 0;
    // The page is not to ask; does it, the answer is to stay, and the check ends there.
    const askedToStay = async () => {
      asked += 1;
      await page.cmd("Page.handleJavaScriptDialog", { accept: false }).catch(() => {});
    };
    // From waking to the new document of those that loaded again by themselves, in ms.
    const reloads = [];
    const calm = async () => {
      for (let n = 0; n < 200 && !(await page.eval("window.__cutCalm()").catch(() => false)); n++) await sleep(100);
    };
    const hide = async () => {
      await over.cmd("Page.bringToFront");
      await sleep(300);
    };
    // Frozen at `at`, which `cause` brings about, and awake again: "again", "stopped", "on"
    // or "". `stops` are the words of the pages that stopped.
    const stops = [];
    const cutAt = async (at, cause) => {
      await page.eval(`Object.assign(window.__cut, { read: false, writes: 0, at: ${JSON.stringify(at)} }); true`);
      const signalled = waitEvent("Runtime.bindingCalled", (e) => e.sessionId === page.sessionId, 30000).catch(() => null);
      const caused = cause();
      const seen = await signalled;
      if (seen) await page.cmd("Page.setWebLifecycleState", { state: "frozen" });
      await caused;
      if (!seen) return "";
      await sleep(1500);
      const ways = { again: LOADS_AGAIN, stopped: STOPS, on: RUNS_ON };
      const before = Object.values(ways).map(linesOf);
      const came = () => Object.keys(ways).find((_, i) => linesOf(Object.values(ways)[i]) > before[i]) ?? "";
      void waitEvent("Page.javascriptDialogOpening", (e) => e.sessionId === page.sessionId, 8000).then(askedToStay, () => {});
      const newDocument = waitEvent("Page.frameNavigated", (e) => e.sessionId === page.sessionId && !e.params?.frame?.parentId, 10000)
        .then(() => Date.now(), () => 0);
      await page.cmd("Page.bringToFront");
      const woke = Date.now();
      await page.cmd("Page.setWebLifecycleState", { state: "active" });
      for (let n = 0; n < 100 && !came(); n++) await sleep(100);
      if (came() === "again") {
        const at = await newDocument;
        if (at > 0) reloads.push(at - woke);
      }
      if (came() === "stopped") {
        await sleep(1000);
        stops.push((await page.overlay()).text);
        await page.eval("document.getElementById('overlay-link')?.click(); true").catch(() => {});
      }
      return came();
    };
    const isBack = (t) => isSyncedScreen(t) && t.split("\n")[0].includes("Again");
    // Two reloads within half a minute are the most a page does by itself: each try is a day of its own.
    const newDay = () => page.eval("sessionStorage.removeItem('mr.load_again'); true");
    // How many events of this account came to the room since the last time this was asked.
    const inRoom = new Set();
    const newInRoom = async () => {
      const { json } = await askServer(by, "GET", `rooms/${encodeURIComponent(room)}/messages?dir=b&limit=100`);
      const known = inRoom.size;
      for (const { type, sender, event_id: id } of json?.chunk ?? []) {
        if (type === "m.room.encrypted" && sender === own.id) inRoom.add(id);
      }
      return inRoom.size - known;
    };
    const deviceIs = async () => (await page.eval("JSON.parse(localStorage.getItem('mr.session')).device")) === record.device;
    for (const kind of againRuns) {
      const wanted = WANTED[kind];
      await newInRoom();
      let [tries, again, whole, ranOn, starts] = [0, 0, 0, 0, 0];
      stops.length = 0;
      const outcomes = new Map();
      const wrong = [];
      while (again < wanted && tries < wanted * 2) {
        tries += 1;
        watch(`wake-again ${kind}, ${tries}`);
        await calm();
        const mark = `${kind}-${tries}-${run}`;
        await composer(page);
        await page.type(mark);
        // Written already, so that only its sending is left for the moment to freeze at.
        if (kind === "sync") {
          await composer(friend);
          await friend.type(`mid-${tries}-${run}`);
        }
        await sleep(2500);
        await calm();
        await hide();
        const startsBefore = linesOf("session restored");
        let how = "";
        if (kind === "sync") {
          how = await cutAt({ kind, write: 1 + ((tries - 1) % 5) }, () =>
            Promise.all([claimKey(by, record), friend.key("Enter", "Enter", 13)]));
        } else {
          const n = (tries - 1) % 7;
          how = await cutAt(n < 6 ? { kind, write: n + 1 } : { kind, request: true }, () =>
            // The page is in the background, where no key of DevTools' gets to.
            page.eval(`(document.activeElement ?? document.body).dispatchEvent(new KeyboardEvent("keydown",
              { key: "Enter", code: "Enter", bubbles: true, cancelable: true })); true`));
        }
        if (asked > 0) {
          wrong.push(`${tries}: asked whether to leave`);
          break;
        }
        const back = await page.waitFor(isBack, `the page after try ${tries}`, 45000);
        let fine = back && (await deviceIs());
        let what = "";
        if (kind === "sync") {
          // The message that was being handled, the draft, and one more each way.
          const mid = await reads(page, `mid-${tries}-${run}`);
          const draft = await page.waitFor((t) => isWritten(t, mark), "the draft", 15000);
          await composer(page);
          await page.key("Enter", "Enter", 13);
          const arrived = await reads(friend, mark);
          await say(friend, `back-${tries}-${run}`);
          const read = await reads(page, `back-${tries}-${run}`);
          fine = fine && mid && draft && arrived && read;
          what = fine ? "all there" : `message=${mid},draft=${draft},sent=${arrived},read=${read}`;
        } else {
          // In the room by itself, or in the composer again; sent from there then.
          let arrived = await reads(friend, mark, 12000);
          const written = isWritten(await page.text(), mark) || (await page.text()).split("3 Message")[1]?.includes(mark);
          what = arrived ? (written ? "sent, and also in the composer" : "sent by itself") : written ? "back in the composer" : "gone";
          if (written && !arrived) {
            await composer(page);
            await page.key("Enter", "Enter", 13);
            arrived = await reads(friend, mark);
          } else if (written) {
            await composer(page);
            await page.key("End", "End", 35);
            for (let n = 0; n < mark.length; n++) await page.key("Backspace", "Backspace", 8);
          }
          const added = await newInRoom();
          fine = fine && arrived && added === 1;
          what += `, ${added} in the room`;
        }
        const started = linesOf("session restored") - startsBefore;
        if (how === "again" || how === "stopped") {
          again += 1;
          starts += started;
          if (fine && started === 1) whole += 1;
          else wrong.push(`${tries}: ${what}, starts=${started}`);
        } else {
          ranOn += how === "on" ? 1 : 0;
          if (!fine) wrong.push(`${tries} (${how || "not frozen"}): ${what}`);
        }
        info(`wake-again ${kind} ${tries}: ${how === "again" ? "loaded again" : how === "stopped" ? "stopped, loaded again by hand" : how === "on" ? "ran on" : "not frozen"}, ${what}`);
        outcomes.set(what, (outcomes.get(what) ?? 0) + 1);
        await newDay();
      }
      const lastSent = `${SLEPT} Reload to continue. Then look in the chat whether your last message was sent.`;
      info(`wake-again ${kind}: ${tries} tries, loaded again in ${again} (by hand in ${stops.length}), ran on in ${ranOn}; ` +
        [...outcomes].map(([what, n]) => `${n}x ${what}`).join("; ") +
        (reloads.length ? `; ${reloads.length} by themselves after at most ${Math.max(...reloads)} ms, the median ${reloads.sort((a, b) => a - b)[reloads.length >> 1]} ms` : ""));
      reloads.length = 0;
      ok(`wake-again ${kind}: a page that loads again after a refused write has lost nothing`,
        ready && bothRead && again >= wanted && whole === again && starts === again && asked === 0 && wrong.length === 0 &&
          stops.every((text) => kind === "send" && text === lastSent),
        `${whole} of ${again}, by hand=${stops.length}, starts=${starts}, asked whether to leave=${asked}` +
          `${wrong.length ? `; ${wrong.join(" | ")}` : ""}${stops.some((text) => text !== lastSent) ? `; ${stops.join(" | ")}` : ""}`);
      if (asked > 0) break;
    }
  } finally {
    if (over) await over.close().catch(() => {});
    await page.close().catch(() => {});
    await friend.close().catch(() => {});
    for (const name of [user, friendName]) {
      const login = { type: "m.login.password", identifier: { type: "m.id.user", user: name }, password };
      const { json } = await askServer("", "POST", "login", login).catch(() => ({ json: null }));
      if (!json?.access_token) continue;
      noted.secret("token", json.access_token);
      await askServer(json.access_token, "POST", `rooms/${encodeURIComponent(room)}/leave`, {}).catch(() => {});
      await askServer(json.access_token, "POST", "logout/all", {}).catch(() => {});
    }
  }
}
