// Starting a chat, with what is typed while the server still makes it, and the room that is open
// after a login.

import { info, noted, ok, sleep, until } from "./driver/run.mjs";
import { expectedFailures, networkUrls } from "./driver/network.mjs";
import { eventListeners, waitEvent } from "./driver/devtools.mjs";
import { CLOSE_WATCHER_SPY } from "./driver/page.mjs";
import { afterLogin, isSyncedScreen } from "./driver/login.mjs";
import { throwaway } from "./driver/accounts.mjs";

// --- A new chat -------------------------------------------------------------------
// What is typed while the server still makes the chat goes on in that chat's message box,
// on a phone with a word open in the keyboard, and nothing is sent by itself. The answer
// to `createRoom` is held back here; the first time it is an error.
export async function newChat() {
  const its = throwaway("nc");
  const { mark, api, need } = its;
  const sentCount = () =>
    networkUrls.filter((url) => /\/rooms\/[^/]+\/send\/m\.room\.(message|encrypted)\//.test(url)).length;
  // The page's field that has the focus.
  const field = (page) => page.eval(`(() => {
    const el = document.activeElement;
    return { id: el?.id ?? "", value: el?.value ?? null, name: el?.getAttribute?.("placeholder") ?? "" };
  })()`);

  // Ten people are found, half of them in view: a swipe brings the others, and picks nobody.
  // The answer to the search is made here, the tenth in it is `b`: ten accounts that can find
  // each other are slow to make.
  const people = async (page, b, openDirect) => {
    const server = b.user_id.split(":").slice(1).join(":");
    const results = Array.from({ length: 10 }, (_, n) => ({
      user_id: n < 9 ? `@rat${n}:${server}` : b.user_id, display_name: `Rat ${n}`,
    }));
    const search = {
      method: "Fetch.requestPaused",
      predicate: (data) => data.sessionId === page.sessionId,
      resolve: (params) => {
        eventListeners.push(search);
        page.cmd("Fetch.fulfillRequest", {
          requestId: params.requestId,
          responseCode: 200,
          responseHeaders: [
            { name: "Content-Type", value: "application/json" },
            { name: "Access-Control-Allow-Origin", value: "*" },
          ],
          body: Buffer.from(JSON.stringify({ results, limited: true })).toString("base64"),
        }).catch(() => {});
      },
    };
    const seen = {};
    // Whom the list shows, and the signs in it: the marks for more, the highlight.
    const list = (t) => {
      const rows = t.split("\n").filter((row) => /Rat \d/.test(row)).join("\n");
      return [...rows.matchAll(/Rat (\d)|[▲▼›]/g)].map((m) => m[1] ?? m[0]).join("");
    };
    // From one name on the screen to `rows` rows above it (below it, if negative).
    const swipe = async (name, rows, id) => {
      const [at, g] = [await page.find(name), await page.geometry()];
      if (!at) throw new Error(`${name} is not on the screen`);
      await page.swipe(at[0], at[1], at[1] - rows * g.cellH, 10, id);
    };
    const inWindow = async (people) =>
      (await page.waitFor((t) => list(t) === people, `the people ${people}`, 5000)) &&
      (await field(page)).value === "rat";
    eventListeners.push(search);
    try {
      await page.cmd("Fetch.enable", { patterns: [{ urlPattern: "*/user_directory/search*", requestStage: "Request" }] });
      seen.window = await openDirect();
      await page.cmd("Input.insertText", { text: "rat" });
      seen.five = await inWindow("01234▼");
      seen.more = (await page.text()).includes("More people match: type more");
      await swipe("Rat 4", 8, 880);
      seen.last = await inWindow("5▲6789");
      await page.screenshot("new-chat-people.png");
      await swipe("Rat 5", -8, 881);
      seen.first = await inWindow("01234▼");
      await swipe("Rat 4", 8, 882);
      seen.lastAgain = await inWindow("5▲6789");
      // (Not while the list still glides.)
      await sleep(1500);
      const at = await page.find("Rat 9");
      if (at) await page.tap(at[0], at[1], 883);
      seen.tenth = await page.waitFor((t) => t.includes("User info") && t.includes("@nc_b_"), "the tenth person's profile", 5000);
      for (let i = 0; i < 3 && /User info|Start a direct chat/.test(await page.text()); i++) {
        await page.key("Escape", "Escape", 27);
        await sleep(500);
      }
      seen.closed = !/User info|Start a direct chat/.test(await page.text());
    } finally {
      await page.cmd("Fetch.disable").catch(() => {});
      const at = eventListeners.indexOf(search);
      if (at >= 0) eventListeners.splice(at, 1);
    }
    ok("new-chat: a swipe goes through the people found to the tenth, who is picked with a tap",
      Object.values(seen).every(Boolean), JSON.stringify(seen));
  };

  const talk = async (page, a, b) => {
    let touchId = 900;
    // The window that asks for a person's address.
    const openDirect = async () => {
      await page.key("p", "KeyP", 80, 2);
      if (!(await page.waitText("Command palette", 8000))) return false;
      await page.type("Start a direct chat");
      await sleep(300);
      await page.key("Enter", "Enter", 13);
      return (await page.waitText("User ID", 10000));
    };
    const insert = (text) => page.cmd("Input.insertText", { text });
    const compose = (text) => page.cmd("Input.imeSetComposition", {
      text, selectionStart: text.length, selectionEnd: text.length,
    });
    // The requests for a new room, held until `answer` says what comes back.
    const held = [];
    let roomId = "";
    const createEntry = {
      method: "Fetch.requestPaused",
      predicate: (data) => data.sessionId === page.sessionId,
      resolve: (params) => {
        eventListeners.push(createEntry);
        held.push(params.requestId);
      },
    };
    // What comes back for the one that waits.
    const answer = async (method, params = {}) => {
      if (held.length !== 1) throw new Error(`${held.length} requests for a room are waiting`);
      await page.cmd(method, { requestId: held.shift(), ...params });
    };
    const all = (seen) => Object.values(seen).every(Boolean);
    let seen = {};
    try {
      const lobby = need("a room", await api("POST", "createRoom", a.access_token,
        { name: "New Chat Lobby", preset: "private_chat" })).json.room_id;
      noted.named("room", lobby);
      await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: CLOSE_WATCHER_SPY });
      await its.loginOnPhone(page, a);
      seen.synced = (await page.waitFor((t) => isSyncedScreen(t, true), "the new-chat login", 60000)) &&
        (await afterLogin(page, a.username));
      await people(page, b, openDirect);

      eventListeners.push(createEntry);
      await page.cmd("Fetch.enable", { patterns: [{ urlPattern: "*/createRoom*", requestStage: "Request" }] });
      const sentBefore = sentCount();
      seen.window = await openDirect();
      await insert(b.user_id);
      await page.key("Enter", "Enter", 13);
      seen.asked = await until(() => held.length === 1);

      // Written while the server makes the chat: the page's field is there, with the focus. Its
      // Enter breaks the line.
      const waiting = await field(page);
      seen.field = waiting.id === "field-text" && waiting.name === "Message" && waiting.value === "";
      await insert("Hello Bob");
      await page.key("Enter", "Enter", 13, 0, "\r");
      await insert("are you ");
      seen.written = await until(async () => (await page.text()).includes("Hello Bob↵are you"));
      ok("new-chat: the window takes the message while the server makes the chat", all(seen), JSON.stringify(seen));

      // Text selected in it: a key goes for that, as in the message box.
      seen = {};
      const select = async (from, to) => {
        await page.eval(`(() => { const t = document.getElementById("field-text"); t.setSelectionRange(${from}, ${to});
          document.dispatchEvent(new Event("selectionchange")); t.dispatchEvent(new Event("select")); return true; })()`);
        await sleep(150);
      };
      const range = () => page.eval(`(() => { const t = document.getElementById("field-text");
        return [t.value, t.selectionStart, t.selectionEnd].join("|"); })()`);
      await select(6, 9);
      await page.pressBar("ctrl", touchId++);
      await sleep(100);
      await page.key("Backspace", "Backspace", 8);
      seen.deleted = await until(async () => (await range()) === "Hello \nare you |6|6");
      await insert("Bob");
      seen.typed = await until(async () => (await range()) === "Hello Bob\nare you |9|9");
      // A line break for the line break: the same text, and nothing selected any more.
      await select(9, 10);
      await page.key("Enter", "Enter", 13, 0, "\r");
      seen.broken = await until(async () => (await range()) === "Hello Bob\nare you |10|10");
      await select(18, 18);
      const SELECTED = "new-chat: a key goes for the text selected in that message";
      ok(SELECTED, all(seen),
        JSON.stringify({ ...seen, now: await range() }));

      // The server says no: the address and the error are back, and the text waits.
      seen = {};
      expectedFailures.push({ path: "/_matrix/client/v3/createRoom", status: 500, after: SELECTED });
      await answer("Fetch.fulfillRequest", {
        responseCode: 500,
        responseHeaders: [{ name: "Content-Type", value: "application/json" }],
        body: Buffer.from(JSON.stringify({ errcode: "M_UNKNOWN", error: "not now" })).toString("base64"),
      });
      seen.failed = await page.waitText("Could not", 30000);
      const back = await page.text();
      seen.kept = back.includes("Start chat") && back.includes("Hello Bob↵are you");
      // What was still being typed as the window went back is not typed into the address.
      await insert("late");
      await sleep(3200);
      seen.address = (await field(page)).value === b.user_id;
      ok("new-chat: when the server refuses, the message waits for the next try, and the address is as it was",
        all(seen), JSON.stringify(seen));
      seen = {};
      await page.key("Enter", "Enter", 13);
      seen.askedAgain = await until(() => held.length === 1);
      await insert("the");
      seen.goesOn = (await field(page)).value === "Hello Bob\nare you the";

      // It comes, with a word open in the keyboard, which goes on through the change.
      await insert(" ");
      let word = "s";
      await compose(word);
      const shows = await page.eval(`(() => { const el = document.getElementById("field-text");
        window.__ncBlurs = 0; el.addEventListener("blur", () => { window.__ncBlurs += 1; }); return el.value; })()`);
      seen.composing = shows === "Hello Bob\nare you the s";
      await answer("Fetch.continueRequest");
      seen.opened = false;
      for (let i = 0; i < 200 && !seen.opened; i++) {
        if (word.length < 40) word += "o";
        await compose(word);
        await sleep(60);
        seen.opened = !(await page.text()).includes("Start a direct chat");
      }
      for (let i = 0; i < 3; i++) {
        word += "n";
        await compose(word);
      }
      await insert(word);
      // Enter, as it was in the window, just after: a new line.
      await page.key("Enter", "Enter", 13, 0, "\r");
      await sleep(300);
      const box = await field(page);
      const text = `Hello Bob\nare you the ${word}\n`;
      seen.inTheBox = box.id === "field-text" && box.value === text;
      seen.keyboardStayed = (await page.eval("window.__ncBlurs")) === 0;
      const rooms = await api("GET", "joined_rooms", a.access_token);
      roomId = (rooms.json?.joined_rooms ?? []).find((id) => id !== lobby) ?? "";
      noted.named("room", roomId);
      await sleep(1500);
      seen.nothingSent = sentCount() === sentBefore;
      ok("new-chat: what is typed while the server makes the chat goes on in that chat's message box, and nothing is sent",
        all(seen), JSON.stringify({ ...seen, chars: box.value?.length, want: text.length }));
      await page.screenshot("new-chat-box.png");

      // The user sends it, once.
      await page.pressSend(touchId++);
      const sentOnce = await until(() => sentCount() === sentBefore + 1);
      const empty = await until(async () => (await field(page)).value === "");
      ok("new-chat: the user sends it there", !!roomId && sentOnce && empty, JSON.stringify({ room: !!roomId, sentOnce, empty }));

      // The window is closed before the answer: that asks first, as the page does before it goes.
      // Then nothing opens, and what was typed is gone.
      const closed = {};
      closed.window = await openDirect();
      // (Somebody there is no chat with yet: a name that nobody has.)
      await insert(`@nobody_${mark}:${b.user_id.split(":").slice(1).join(":")}`);
      await page.key("Enter", "Enter", 13);
      closed.asked = await until(() => held.length === 1);
      await insert("not for");
      const there = async () => {
        const text = await page.text();
        return text.includes("Start a direct chat") && text.includes("not for");
      };
      // On the screen first: a page that is asked about draws nothing until the answer.
      closed.written = await until(there, 5000);
      const asksAgain = () => page.waitFor((t) => /(Tap again to drop|Esc again drops) your message/.test(t),
        "the window asks before the message goes", 5000);
      const leaving = waitEvent(
        "Page.javascriptDialogOpening",
        (d) => d.sessionId === page.sessionId && d.params.type === "beforeunload",
        8000,
      ).catch(() => null);
      page.cmd("Page.reload").catch(() => {});
      // (Without the question the page is on its way out: there is nothing left to look at.)
      if (!(await leaving)) throw new Error("the page was loaded again and did not ask");
      await page.cmd("Page.handleJavaScriptDialog", { accept: false });
      closed.keptByReload = await until(there, 3000);
      await page.key("Escape", "Escape", 27);
      closed.escAsks = await asksAgain();
      closed.keptByEsc = await there();
      // A tap on the page's own field, at the end of the line, where the caret is.
      const over = await page.eval(`(() => { const el = document.getElementById("field-text");
        const r = el.getBoundingClientRect();
        const x = r.right - 8, y = r.top + r.height / 2;
        return { x, y, itself: document.elementFromPoint(x, y) === el }; })()`);
      if (over.itself) await page.tap(over.x, over.y, touchId++);
      closed.tapGoesOn = over.itself && (await page.waitFor((t) => t.includes("not for") && !t.includes("your message"),
        "a tap on the field takes the question back", 5000));
      await page.key("Escape", "Escape", 27);
      closed.escAsksAnew = await asksAgain();
      await insert(" anybody");
      closed.goesOn = await page.waitFor((t) => t.includes("not for anybody") && !t.includes("your message"),
        "typing on takes the question back", 5000);
      // Two quick taps by finger on Esc of the key bar only ask: the page brings each as the key
      // it stands for, not as a click. (On a busy machine they may come too far apart to be a
      // double tap: then once more.)
      const twice = { ms: Infinity };
      for (let i = 0; i < 5 && twice.ms > 600; i++) {
        await sleep(800);
        const esc = (await page.keybarState()).keys?.esc;
        if (!esc) break;
        const from = Date.now();
        await page.tap(esc[0], esc[1], touchId++);
        await sleep(60);
        await page.tap(esc[0], esc[1], touchId++);
        twice.ms = Date.now() - from;
        twice.asks = await asksAgain();
        await sleep(400);
        twice.kept = (await page.text()).includes("not for anybody");
        await insert(" yet");
        twice.goesOn = await page.waitFor((t) => t.includes(" yet") && !t.includes("your message"),
          "typing on takes the question back once more", 5000);
        if (!twice.kept) break;
      }
      ok("new-chat: two quick taps by finger on Esc of the key bar ask before the message goes, and keep it",
        twice.ms <= 600 && all({ asks: twice.asks, kept: twice.kept, goesOn: twice.goesOn }), JSON.stringify(twice));
      // The phone's Back, twice: the first asks, and what the second closes is there by then.
      const phoneBack = () => page.eval("window.__mrCloseWatcherSpy.watchers.at(-1).requestClose()");
      const watchers = () => page.eval(`(() => {
        const s = window.__mrCloseWatcherSpy;
        return s?.hasNative ? { created: s.created, active: s.created - s.destroyed } : null;
      })()`);
      const first = await watchers();
      closed.watched = first?.active === 1;
      await phoneBack();
      closed.backAsks = await asksAgain();
      closed.keptByBack = await there();
      closed.watchedAgain = await until(async () => {
        const now = await watchers();
        return !!first && now?.created === first.created + 1 && now.active === 1;
      }, 3000);
      await phoneBack();
      closed.gone = await page.waitGone("Start a direct chat", 5000);
      await answer("Fetch.continueRequest");
      await sleep(3000);
      const after = await page.text();
      closed.nothingLeft = !after.includes("not for anybody") && !((await field(page)).value ?? "").includes("not for");
      closed.sent = sentCount() === sentBefore + 1;
      ok("new-chat: closing the window or loading the page again asks before what is typed goes; an answer after that opens nothing",
        all(closed), JSON.stringify(closed));
    } finally {
      await page.cmd("Fetch.disable").catch(() => {});
      const at = eventListeners.indexOf(createEntry);
      if (at >= 0) eventListeners.splice(at, 1);
    }
  };
  try {
    const [a, b] = [await its.register("a"), await its.register("b")];
    await its.inPage("new-chat", (page) => talk(page, a, b));
  } catch (error) {
    ok("new-chat: the check came to its end", false, error.message);
  } finally {
    await its.close();
  }
}

// --- The first room ---------------------------------------------------------------
// After a login on a slow phone, the window that asks for the recovery key is put away while
// the server's first answer is still being taken in, and nothing else is done: the topmost
// room opens then, not the one that happened to come first.
export async function firstRoom() {
  const its = throwaway("fr");
  let touchId = 950;
  try {
    const a = await its.register("a");
    // As many rooms as an answer holds, each with some messages; the last one has the newest.
    const ids = [];
    for (let i = 0; i < 24; i++) {
      const made = its.need(`room ${i}`, await its.api("POST", "createRoom", a.access_token,
        { name: `Chip ${i}`, preset: "private_chat" }));
      ids.push(made.json.room_id);
    }
    noted.named("room", ...ids);
    const say = async (id, n) => its.need(`message ${n}`, await its.api("PUT",
      `rooms/${encodeURIComponent(id)}/send/m.room.message/m${n}`, a.access_token,
      { msgtype: "m.text", body: `message ${n}, with a few more words, so that it takes two lines on a phone` }));
    for (let n = 0; n < 12; n++) await Promise.all(ids.map((id) => say(id, n)));
    await say(ids.at(-1), 99);

    // Another device sets up recovery, so that a login asks for the key.
    await its.inPage("first-room-setup", async (page) => {
      await its.loginOnPhone(page, a);
      const seen = { offered: await page.waitText("Set up recovery", 60000) };
      await sleep(1000);
      await page.key("Enter", "Enter", 13);
      await page.waitFor((t) => t.includes("Your recovery key") || t.includes("account password"), "password or key", 30000);
      if ((await page.text()).includes("account password")) {
        await sleep(900);
        await page.type(its.pass);
        await page.key("Enter", "Enter", 13);
      }
      seen.made = await page.waitText("Your recovery key", 30000);
      await sleep(1300);
      const saved = await page.find("I've saved it");
      if (saved) await page.tap(saved[0], saved[1], touchId++);
      seen.saved = !!saved && (await page.waitGone("Your recovery key", 10000));
      ok("first-room: recovery is set up", Object.values(seen).every(Boolean), JSON.stringify(seen));
    });

    // Each says what it did: a step that was not there to take is no way at all.
    const ways = {
      "“Later” tapped at once": async (page) => {
        const later = await page.find("Later");
        if (later) await page.tap(later[0], later[1], touchId++);
        return { later: !!later };
      },
      // The page moves the focus from the key's field to the message box by itself.
      "the key's field tapped, and Esc on the key bar": async (page) => {
        const label = await page.find("Recovery key");
        if (label) await page.tap(label[0], label[1], touchId++);
        const focused = await until(() => page.eval("document.activeElement?.id === 'field-secret'"), 3000);
        // The key bar rests for 700 ms, as the window took the message box away by itself.
        await sleep(1000);
        await page.pressBar("esc", touchId++);
        return { label: !!label, focused };
      },
    };
    // A room that is open for 15 s stays (`FIRST_ROOM_MOST` in the app, whose clock may have
    // begun some ticks before ours). Where the answer took longer, on a busy machine, the room
    // says nothing about the way: once more, then.
    const STAYS = 14000;
    const goes = async (way, putAway, triesLeft) => {
      const again = await its.inPage("first-room", async (page) => {
        await page.cmd("Emulation.setCPUThrottlingRate", { rate: 9 });
        await its.loginOnPhone(page, a);
        const asked = await page.waitText("Unlock encrypted history", 90000);
        // (The time does not run while the window is there.)
        const since = Date.now();
        const did = await putAway(page);
        const gone = await page.waitGone("Unlock encrypted history", 10000);
        // The page remembers the room once it is settled which one it is.
        const opened = () => page.eval("sessionStorage.getItem('mr.open_room')");
        const early = (await opened()) !== null;
        await until(opened, 60000);
        const waited = Date.now() - since;
        const at = ids.indexOf(await opened());
        await page.cmd("Emulation.setCPUThrottlingRate", { rate: 1 });
        const seen = JSON.stringify({ asked, ...did, gone, early, waited, room: at, of: ids.length });
        const done = asked && Object.values(did).every(Boolean) && gone;
        if (done && at >= 0 && at < ids.length - 1 && waited >= STAYS && triesLeft > 0) {
          info(`first-room: ${way}: the answer took too long, once more  (${seen})`);
          return true;
        }
        ok(`first-room: ${way}: the topmost room opens`, done && at === ids.length - 1, seen);
        return false;
      });
      if (again) await goes(way, putAway, triesLeft - 1);
    };
    for (const [way, putAway] of Object.entries(ways)) await goes(way, putAway, 2);
  } catch (error) {
    ok("first-room: the check came to its end", false, error.message);
  } finally {
    await its.close();
  }
}
