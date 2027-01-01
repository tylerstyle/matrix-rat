// A draft that the store has not taken yet as its page goes: the page leaves it in the browser's
// storage, and the next one has it, here or in another tab. So the store is kept busy each time,
// longer than a page needs to go.

import { ok, sessionUrl, sleep } from "./driver/run.mjs";
import { Page } from "./driver/page.mjs";
import { afterStart, isSyncedScreen, startAgain } from "./driver/login.mjs";
import { openRoomOn } from "./driver/chat.mjs";

const LEFT = "mr.pending_drafts";
const leftOn = (page) => page.eval(`localStorage.getItem(${JSON.stringify(LEFT)})`);

// Keeps the store of the rooms busy for so long: a write of its own holds it, and the app's waits for
// that one. Answers once it holds it.
const HOLD = `(async (ms) => {
  for (const { name } of await indexedDB.databases()) {
    const db = await new Promise((done) => {
      const request = indexedDB.open(name);
      request.onsuccess = () => done(request.result);
      request.onerror = () => done(null);
    });
    if (!db) continue;
    db.onversionchange = () => db.close();
    if (![...db.objectStoreNames].includes("kv")) { db.close(); continue; }
    return new Promise((held) => {
      const until = performance.now() + ms;
      const store = db.transaction(["kv"], "readwrite").objectStore("kv");
      const again = () => { if (performance.now() < until) store.get("-").onsuccess = again; };
      store.get("-").onsuccess = () => { held(true); again(); };
    });
  }
  return false;
})`;

// Notes in each new document, before the app's own scripts, whether a page has left something.
const NOTE = `if (top === self) window.__foundLeft = (() => {
  try { return localStorage.getItem(${JSON.stringify(LEFT)}) !== null; } catch { return false; }
})();`;

// The session's page with a room of the name `room` in its list, for which the message box is empty.
export async function draftsLeft(page, room) {
  const { identifier } = await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: NOTE });
  const found = (on) => on.eval("window.__foundLeft === true");
  const typeHeld = async (on, text) => {
    await on.key("3", "Digit3", 51, 1);
    await sleep(50);
    await on.type(text);
    await on.waitText(text, 5000);
    return on.eval(`${HOLD}(1500)`);
  };
  // The draft is there, whole and once; and when the store has it, nothing is left beside it.
  const isThere = async (on, draft) => {
    const there = (await openRoomOn(on, room)) && (await on.waitText(draft, 10000));
    let left = true;
    for (let i = 0; i < 100 && left; i++) {
      await sleep(100);
      left = (await leftOn(on)) !== null;
    }
    const first = draft.split(" ")[0];
    const times = (await on.text()).split(first).length - 1;
    return { well: there && times === 1 && !left, said: `there=${there}, times=${times}, stillLeft=${left}` };
  };
  const tabs = [];
  const openTab = async (name) => {
    const tab = await Page.open(name, null, 1280, 800, "dark", page.context);
    tabs.push(tab);
    await tab.cmd("Page.addScriptToEvaluateOnNewDocument", { source: NOTE });
    await tab.navigate(sessionUrl);
    const runs = (await tab.waitFor((t) => isSyncedScreen(t), `synced in ${name}`, 60000)) && (await afterStart(tab, "alice"));
    return { tab, runs };
  };
  try {
    let draft = `left-${Date.now()}`;
    const held = await typeHeld(page, draft);
    await startAgain(page, "alice", "synced after a reload with a busy store");
    const wasLeft = await found(page);
    const first = await isThere(page, draft);
    ok("a draft that the store has not taken as the page goes is there after the reload", held && wasLeft && first.well,
      `held=${held}, left=${wasLeft}, ${first.said}`);
    await startAgain(page, "alice", "synced after one more reload");
    const second = await isThere(page, draft);
    ok("the store has it from then on, and nothing is left beside it", !(await found(page)) && second.well, second.said);

    // Two reloads, the second as soon as the first page shows anything.
    const held2 = await typeHeld(page, " twice");
    draft += " twice";
    await page.navigate(sessionUrl);
    await page.waitFor((t) => t.trim().length > 0, "the first of two pages", 30000);
    const early = !isSyncedScreen(await page.text());
    await startAgain(page, "alice", "synced after two quick reloads");
    const twice = await isThere(page, draft);
    ok("a draft survives two quick reloads", held2 && twice.well,
      `held=${held2}, beforeTheSync=${early}, leftAgain=${await found(page)}, ${twice.said}`);

    // This page goes elsewhere, and can be come back to. Another tab takes its draft in, goes on with
    // it, and is closed; so does a third one.
    const held3 = await typeHeld(page, " here");
    draft += " here";
    await page.eval(`window.addEventListener("pageshow", (e) => { if (e.persisted) sessionStorage.setItem("smoke.shown_again", "1"); }); true`);
    await page.navigate("about:blank");
    const other = await openTab("drafts-other");
    const inOther = await isThere(other.tab, draft);
    const held4 = await typeHeld(other.tab, " there");
    draft += " there";
    await other.tab.close();
    const third = await openTab("drafts-third");
    const closed = await found(third.tab);
    const inThird = await isThere(third.tab, draft);
    ok("a draft is there in another tab once its page has gone", held3 && other.runs && inOther.well, inOther.said);
    ok("a draft typed right before its window is closed is there when the app is opened again",
      held4 && third.runs && closed && inThird.well, `held=${held4}, left=${closed}, ${inThird.said}`);
    const held5 = await typeHeld(third.tab, " more");
    draft += " more";
    await third.tab.close();
    await page.newDocument(() => page.eval("history.back(); true"));
    const back = (await page.waitFor((t) => isSyncedScreen(t), "synced after Back", 60000)) && (await afterStart(page, "alice"));
    const shownAgain = await page.eval(`(() => { const s = sessionStorage.getItem("smoke.shown_again"); sessionStorage.removeItem("smoke.shown_again"); return s !== null; })()`);
    const afterBack = await isThere(page, draft);
    ok("Back in the page that left it: what another tab wrote since stands, whole and once", held5 && back && afterBack.well,
      `back=${back}, fromTheCache=${shownAgain}, ${afterBack.said}`);

    // What is there may be another page's by the time a page has let go of the login: it was frozen
    // by the browser, or another tab took over.
    const plant = (on) => on.eval(`localStorage.setItem(${JSON.stringify(LEFT)}, "of another page"); true`);
    await plant(page);
    await page.eval(`document.dispatchEvent(new Event("freeze"));
      window.dispatchEvent(new PageTransitionEvent("pagehide", { persisted: false })); true`);
    const afterFreeze = await leftOn(page);
    await page.navigate("about:blank");
    const taker = await openTab("drafts-taker");
    await page.navigate(sessionUrl);
    await page.waitOverlay((o) => o.shown && o.button !== null, "Use here in the first page");
    await page.clickOverlayButton();
    const taken = await page.waitFor((t) => isSyncedScreen(t), "the session in the first page", 60000);
    const stopped = await taker.tab.waitOverlay((o) => o.shown && o.linkText === "Reload", "the other page's stop");
    await plant(page);
    await taker.tab.navigate("about:blank");
    const afterStop = await leftOn(page);
    ok("a page that is frozen or has stopped leaves alone what another one left",
      afterFreeze === "of another page" && taken && !!stopped?.shown && afterStop === "of another page",
      `frozen=${afterFreeze !== null}, stopped=${afterStop !== null}`);

    // The demo is no page of the session, and what nobody can read goes at the next start.
    await page.navigate(`${sessionUrl}?demo`);
    await page.waitFor((t) => t.trim().length > 0, "the demo", 30000);
    await plant(page);
    await page.navigate(`${sessionUrl}?demo`);
    await page.waitFor((t) => t.trim().length > 0, "the demo again", 30000);
    const afterDemo = await leftOn(page);
    await startAgain(page, "alice", "synced after the demo");
    const afterStartAgain = await isThere(page, draft);
    ok("the demo leaves it alone, too, and what cannot be read goes at the next start",
      afterDemo === "of another page" && afterStartAgain.well, `demo=${afterDemo !== null}, ${afterStartAgain.said}`);
    // The next check has an empty box. (A key that is pressed as the draft comes leaves it: first a
    // look at it.)
    await sleep(1000);
    await page.key("3", "Digit3", 51, 1);
    await sleep(50);
    await page.key("c", "KeyC", 67, 2);
    await page.waitGone(draft, 5000);
    await sleep(1600);
  } finally {
    for (const tab of tabs) await tab.close().catch(() => {});
    await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier }).catch(() => {});
  }
}
