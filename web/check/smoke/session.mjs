// One login from its beginning to its end: the login, a reload, a start without the network, a
// second tab, a login the server ended, the logout. The notifications and the rooms of the same
// session are in session-notifications.mjs and session-rooms.mjs, which are called from here.

import { info, noted, ok, sessionUrl, sleep } from "./driver/run.mjs";
import { responses, state } from "./driver/network.mjs";
import { send, waitEvent } from "./driver/devtools.mjs";
import { Page } from "./driver/page.mjs";
import { afterStart, isSyncedScreen, KEPT, logOut, offersSeen, putAwayOffers, timesSaid } from "./driver/login.mjs";
import { sessionNotifications } from "./session-notifications.mjs";
import { sessionRooms } from "./session-rooms.mjs";

// --- 5. The session: login, reload, soft logout, logout ------------------------------

export async function session() {
  const page = await Page.open("session", sessionUrl);
  ok("session page: the login screen", await page.waitText("Log in to Matrix", 60000));
  // The dev homeserver behind the page's own origin; its test account.
  const homeserver = new URL(sessionUrl).origin;
  await page.clearField();
  await page.type(homeserver);
  await page.key("Tab", "Tab", 9);
  await page.type("alice");
  await page.key("Tab", "Tab", 9);
  await page.type("alicepass");
  noted.secret("password", "alicepass");
  await page.key("Enter", "Enter", 13);
  // The status line's "synced" and the account's rooms in the list (the test account has
  // some; before the first sync the app shows an empty list).
  const synced = (t) => isSyncedScreen(t);
  const loggedIn = await page.waitFor(synced, "the synced room list", 60000);
  ok("a password login shows the room list", loggedIn);
  // What the account's state offers by itself (OFFERS) goes away before any key: "Set up
  // recovery" for this login (its stores remember it, so the reloads, the second page
  // and the soft logout below never meet it again), "Unlock encrypted history" for this
  // start (afterStart puts it away at the next ones).
  const firstOffer = await putAwayOffers(page);
  offersSeen.set("alice", firstOffer.offer ?? "");
  ok("what a fresh login puts over everything by itself (an offer to set up recovery, or to unlock with the recovery key) goes away with Esc",
    firstOffer.free, firstOffer.offer ?? "nothing offered");
  // The list fills as the sync goes on: the picture a little later.
  await sleep(3000);
  await page.screenshot("9-logged-in.png");

  // What the login kept: read here, compared, never printed.
  const read = `(() => { let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
    return { r, p: localStorage.getItem('mr.passphrase') }; })()`;
  const dbs = `indexedDB.databases().then((l) => l.map((d) => d.name))`;
  const { r: record, p: passphrase } = await page.eval(read);
  const names = await page.eval(dbs);
  if (record) {
    noted.kept(record);
  }
  if (passphrase) noted.secret("passphrase", passphrase);
  ok("the record: format 1, a password login, its tokens, new stores",
    record?.version === 1 && record?.login?.kind === "password" && !!record?.tokens?.access &&
    /^mr-[0-9a-f]{24}$/.test(record?.store ?? "") && !record?.soft_logout);
  ok("the passphrase is random and kept apart", /^[0-9a-f]{64}$/.test(passphrase ?? ""));
  const ours = names.filter((n) => record && n.startsWith(`${record.store}::`));
  ok("the stores are in IndexedDB under the record's prefix", ours.length >= 2, `${ours.length} databases`);

  // A reload restores the session: no login screen.
  await page.navigate(sessionUrl);
  let sawLogin = false;
  const restored = await page.waitFor((t) => {
    sawLogin ||= t.includes("Log in to Matrix");
    return synced(t);
  }, "the restored session's sync", 60000);
  const again = await page.eval(read);
  ok("a reload restores the session without the login screen", restored && !sawLogin &&
    again.r?.store === record?.store && again.r?.device === record?.device);
  await sleep(3000);
  await page.screenshot("9-restored.png");

  // Offline (step 17's worker with step 11's session): the worker keeps the build's files,
  // the stores keep the rooms: a reload with no network starts the session and lists them.
  const ACTIVE = `navigator.serviceWorker.getRegistration().then((r) => r?.active?.state ?? null)`;
  let workerActive = null;
  for (let i = 0; i < 150 && workerActive !== "activated"; i++) {
    workerActive = await page.eval(ACTIVE).catch(() => null);
    if (workerActive !== "activated") await sleep(100);
  }
  // A page the worker does not control yet (the first visit) is loaded once more, online,
  // so that the page and every file of it come from the worker.
  if ((await page.eval("navigator.serviceWorker.controller === null")) === true) {
    await page.navigate(sessionUrl);
    await page.waitFor(synced, "the session under the worker", 60000);
  }
  const controlledHere = (await page.eval("navigator.serviceWorker.controller !== null")) === true;
  state.cut = true;
  const offline = (value) => page.cmd("Network.emulateNetworkConditions",
    { offline: value, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
  // The status line says so as soon as the browser knows, not when a request fails; and it
  // did not say so before.
  const bottomSays = (t, word) => t.split("\n").slice(-2).join("\n").includes(word);
  const wasSynced = await page.waitFor((t) => synced(t) && !bottomSays(t, "offline"), "synced before", 60000);
  await offline(true);
  const saidOffline = await page.waitFor((t) => bottomSays(t, "offline"), "offline without a network", 2000);
  await offline(false);
  ok("without a network the status line says offline at once, and synced again once it is back",
    wasSynced && saidOffline && await page.waitFor(synced, "the sync with the network back", 20000));
  await offline(true);
  await page.navigate(sessionUrl);
  const offlineRooms = await page.waitFor((t) => t.includes("Rooms") && !t.includes("no rooms yet") &&
    !t.includes("Log in to Matrix") && !t.includes("Re-authenticate") && t.includes("Test Lounge"),
    "the stored rooms with no network", 30000);
  await page.screenshot("9-session-offline.png");
  const offlineRecord = (await page.eval(read)).r;
  await offline(false);
  await sleep(300);
  state.cut = false;
  ok("offline, a reload starts the real session from the worker and the stores, with its stored rooms",
    workerActive === "activated" && controlledHere && offlineRooms && offlineRecord?.store === record?.store,
    `worker: ${workerActive}, controlled: ${controlledHere}`);
  await page.navigate(sessionUrl);
  ok("back online the session syncs again", await page.waitFor(synced, "the sync after the network is back", 60000));

  await sessionNotifications({ homeserver, page, read, synced });

  // Task 193 live session checks: no "● synced" on bottom bar, Settings Connection shows
  // "● synced", and live @2 across 2 rooms jumps through both on phone.
  {
    const hsCall = async (method, path, token, body = undefined) => {
      const headers = { "Content-Type": "application/json" };
      if (token) headers.Authorization = `Bearer ${token}`;
      const res = await fetch(`${homeserver}${path}`, {
        method,
        headers,
        body: body === undefined ? undefined : JSON.stringify(body),
      });
      return { ok: res.ok, status: res.status, json: await res.json().catch(() => ({})) };
    };
    const sess = await page.eval(read);
    const currentToken = sess.r?.tokens?.access;
    const aliceUserId = sess.r?.user;
    const syncedBot = (await page.text()).split("\n").at(-1) ?? "";
    const noSyncedOnBot = !syncedBot.includes("● synced");
    await page.key("F2", "F2", 113);
    const settingsOpened = await page.waitText("Settings", 10000);
    const settingsText = await page.text();
    const connRowOk = settingsText
      .split("\n")
      .some((l) => l.includes("Connection") && l.includes("● synced"));
    await page.key("Escape", "Escape", 27);
    await page.waitGone("Settings", 10000);
    ok("live session: bottom bar omits ● synced while Settings Connection shows ● synced",
      noSyncedOnBot && settingsOpened && connRowOk,
      `noSynced=${noSyncedOnBot}, settings=${settingsOpened}, conn=${connRowOk}`);

    let bobToken = "";
    const barRooms = [];
    let jumpedFirst = false;
    let jumpedSecond = false;
    let monSawOne = false;
    let readMs = 0;
    let oneMs = 0;
    let atOne = "";
    try {
      // Ensure Test Lounge is open so created rooms stay unread in background.
      await page.key("k", "KeyK", 75, 2);
      await page.type("test lounge");
      if (await page.waitText("Test Lounge", 15000)) {
        await page.key("Enter", "Enter", 13);
      }
      await page.waitFor((t) => (t.split("\n")[0] ?? "").includes("Test Lounge"), "Test Lounge open", 15000);
      await page.key("k", "KeyK", 75, 2);
      await page.key("Escape", "Escape", 27);

      const bobLogin = await hsCall("POST", "/_matrix/client/v3/login", null, {
        type: "m.login.password",
        identifier: { type: "m.id.user", user: "bob" },
        password: "bobpass",
        initial_device_display_name: "smoke bars sender",
      });
      bobToken = bobLogin.json?.access_token ?? "";
      const bobUserId = bobLogin.json?.user_id ?? "";
      if (bobToken) noted.secret("token", bobToken);

      // The two rooms made below have to be the only ones with mentions, or `@2 in 2 rooms`
      // is reached by one of them and some other room before the second one is there.
      // The test homeserver's admin room, which alice (its first user) cannot leave, gets
      // an `@room` notice from the server whenever a test reports an event. So her rooms
      // are marked read first; then the first room is made, and its mention is waited for
      // alone before the second room is made: any other room still counted fails it there.
      const readFrom = Date.now();
      const joinedBefore = await hsCall("GET", "/_matrix/client/v3/joined_rooms", currentToken);
      for (const rid of joinedBefore.json?.joined_rooms ?? []) {
        const room = encodeURIComponent(rid);
        const last = await hsCall("GET", `/_matrix/client/v3/rooms/${room}/messages?dir=b&limit=1`, currentToken);
        const eventId = last.json?.chunk?.[0]?.event_id;
        if (eventId) {
          await hsCall("POST", `/_matrix/client/v3/rooms/${room}/read_markers`, currentToken, {
            "m.fully_read": eventId,
            "m.read": eventId,
          });
        }
      }
      readMs = Date.now() - readFrom;

      const makeBarRoom = async (name) => {
        const res = await hsCall("POST", "/_matrix/client/v3/createRoom", currentToken, {
          name,
          preset: "public_chat",
          invite: bobUserId ? [bobUserId] : [],
        });
        const rid = res.json?.room_id;
        if (!rid) return;
        barRooms.push(rid);
        if (bobToken) {
          await hsCall("POST", `/_matrix/client/v3/join/${encodeURIComponent(rid)}`, bobToken, {});
          await hsCall(
            "PUT",
            `/_matrix/client/v3/rooms/${encodeURIComponent(rid)}/send/m.room.message/smoke-bar-${Date.now()}-${barRooms.length}`,
            bobToken,
            {
              msgtype: "m.text",
              body: `${aliceUserId || "@alice"} ping ${name}`,
              "m.mentions": aliceUserId ? { user_ids: [aliceUserId] } : {},
            },
          );
        }
      };
      // The rows of the room list (the left pane) that show a count, and the status line.
      const counted = (t) => {
        const lines = t.split("\n");
        const rows = lines.filter((line) => /^[│┃][^│┃]*\s\d+\+?\s*[│┃]/.test(line));
        return [(lines.at(-1) ?? "").trim(), ...rows.map((line) => (line.split(/[│┃]/)[1] ?? "").trim())];
      };

      await makeBarRoom("Mention Bar One");
      // The first room's mention alone: the status line counts one mention in one room while
      // that room's row in the room list shows its count. The row's count and the room's
      // mentions come with the same room summary, so the one mention counted is that room's
      // (another room's mention, counted before the first room is there, does not pass).
      const oneFrom = Date.now();
      monSawOne = await page.waitFor((t) => {
        const [bot, ...rows] = counted(t);
        // Without a picture the row begins with the room's initial. (The room has the picture
        // of bob, its only other member, if he has one.)
        return bot.includes("@1 in 1 room") && rows.some((row) => /^(M\s+)?Mention B/.test(row));
      }, "live monitor @1 in 1 room, Mention Bar One's", 30000);
      oneMs = Date.now() - oneFrom;
      if (!monSawOne) atOne = `, at @1=${JSON.stringify(counted(await page.text()))}`;
      await makeBarRoom("Mention Bar Two");

      const monSawTwo = await page.waitFor(
        (t) => (t.split("\n").at(-1) ?? "").includes("@2 in 2 rooms"),
        "live monitor @2 in 2 rooms",
        30000,
      );
      await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
      await page.size(390, 844, true);
      const phoneSawTwo = await page.waitFor((t) => {
        const lines = t.split("\n");
        const top = lines[0] ?? "";
        const bot = lines[lines.length - 1] ?? "";
        const trimmed = bot.trim();
        if (!trimmed.startsWith("@2")) return false;
        const leftPad = bot.indexOf(trimmed);
        const rightPad = bot.length - leftPad - trimmed.length;
        return top.includes("‹ Rooms") && Math.abs(leftPad - rightPad) <= 1 && !/[●◌○✕]/.test(bot);
      }, "live phone ‹ Rooms and centered @2", 15000);
      const phoneBot = ((await page.text()).split("\n").at(-1) ?? "");
      // The status line is drawn anew whenever something in it changes: a tap aimed at it
      // just before then lands on something else (`pressInRowSteady`).
      const tapTwo = await page.pressInRowSteady("@2", -1, 91);
      jumpedFirst = await page.waitFor((t) => {
        const lines = t.split("\n");
        const hdr = lines.slice(0, 2).join("\n");
        const bot = lines[lines.length - 1] ?? "";
        return (hdr.includes("Mention Bar One") || hdr.includes("Mention Bar Two")) && bot.includes("@1");
      }, "tap @2 jumps to first mentioned room", 15000);
      const afterFirst = await page.text();
      const firstHeader = afterFirst.split("\n").slice(0, 2).join("\n");
      const tapOne = await page.pressInRowSteady("@1", -1, 92);
      jumpedSecond = await page.waitFor((t) => {
        const hdr = t.split("\n").slice(0, 2).join("\n");
        const other = firstHeader.includes("Mention Bar One") ? "Mention Bar Two" : "Mention Bar One";
        return hdr.includes(other);
      }, "tap @1 jumps to second mentioned room", 15000);
      // What the screen showed after each tap, for a failure to say where it went.
      const shown = (t) => {
        const lines = t.split("\n");
        return [lines[0], lines[1], lines.at(-1)].map((line) => (line ?? "").trim());
      };
      const after = jumpedFirst && jumpedSecond ? ""
        : `, after first=${JSON.stringify(shown(afterFirst))}, after second=${JSON.stringify(shown(await page.text()))}`;
      ok("live session @2 across 2 rooms: monitor shows @2 in 2 rooms, phone shows centered @2 + ‹ Rooms and taps through both",
        monSawOne && monSawTwo && phoneSawTwo && tapTwo.landed && jumpedFirst && tapOne.landed && jumpedSecond,
        `one=${monSawOne} (marked read in ${readMs} ms, @1 seen after ${oneMs} ms)${atOne}, mon=${monSawTwo}, phone=${phoneSawTwo}, bot=${JSON.stringify(phoneBot)}, tapped=${tapTwo.landed}/${tapOne.landed}, ` +
        `first=${jumpedFirst}, second=${jumpedSecond}${after}`);
    } finally {
      // Wait for the browser's mark-read sequence (m.read -> m.fully_read) on the rooms we
      // just jumped into to finish before leaving them out-of-band via currentToken;
      // otherwise `/leave` lands on the homeserver while `m.fully_read` is still in flight
      // and the server answers `403 Forbidden` before `/sync` tells the app we left.
      const expectedFullyRead = (jumpedFirst ? 1 : 0) + (jumpedSecond ? 1 : 0);
      if (barRooms.length > 0 && expectedFullyRead > 0) {
        const hasReceiptResp = (rid, kind) =>
          responses.some((r) => {
            if (r.session !== page.sessionId || !r.path.includes(`/receipt/${kind}/`)) return false;
            let decoded = r.path;
            try {
              decoded = decodeURIComponent(r.path);
            } catch {}
            return decoded.includes(`/rooms/${rid}/receipt/${kind}/`);
          });
        const receiptDeadline = Date.now() + 10000;
        while (Date.now() < receiptDeadline) {
          const done = barRooms.filter((rid) => hasReceiptResp(rid, "m.fully_read")).length;
          if (done >= expectedFullyRead) break;
          await sleep(50);
        }
      }
      await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: false }).catch(() => {});
      await page.size(1280, 800, false).catch(() => {});
      await page.waitGeometry((x) => x.columns >= 100).catch(() => {});
      // Switch back to Test Lounge before leaving barRooms out-of-band: leaving the currently
      // open room in barRooms makes the app auto-open the other barRooms room right as the loop
      // leaves and forgets it, racing its initial `/messages` (403 on Tuwunel).
      try {
        await page.key("k", "KeyK", 75, 2);
        await page.type("test lounge");
        if (await page.waitText("Test Lounge", 5000)) {
          await page.key("Enter", "Enter", 13);
        }
        await page.waitFor((t) => (t.split("\n")[0] ?? "").includes("Test Lounge"), "Test Lounge before leaving barRooms", 5000);
        await page.key("k", "KeyK", 75, 2);
        await page.key("Escape", "Escape", 27);
      } catch {}
      for (const rid of barRooms) {
        if (currentToken) {
          await hsCall("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(rid)}/leave`, currentToken, {}).catch(() => {});
          await hsCall("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(rid)}/forget`, currentToken, {}).catch(() => {});
        }
        if (bobToken) {
          await hsCall("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(rid)}/leave`, bobToken, {}).catch(() => {});
          await hsCall("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(rid)}/forget`, bobToken, {}).catch(() => {});
        }
      }
      if (bobToken) {
        await hsCall("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
      }
    }
  }

  // Something is being written in the first page when it stops; the stopped page
  // offers to copy it, never showing it.
  const unsentDraft = "unsent-draft-smoke-c36";
  noted.secret("text", unsentDraft);
  await page.key("3", "Digit3", 51, 1); // Alt-3 focus composer
  await sleep(100);
  await page.type(unsentDraft);
  const unsentTyped = await page.waitText(unsentDraft, 5000);

  // One page runs the session: a second page of the origin (the same browser) says so
  // and offers "Use here"; taking over stops the first page, which says so.
  const second = await Page.open("second", sessionUrl, 1280, 800, "dark", page.context);
  const elsewhere = await second.waitOverlay((o) => o.shown && o.button !== null, "Use here");
  const elsewhereBarShown = await second.eval("!document.getElementById('bar').hidden && document.getElementById('bar').getBoundingClientRect().height > 0");
  ok("a second page says matrix-rat is open elsewhere and offers Use here, running nothing (with #bar visible)",
    !!elsewhere?.shown && elsewhere.text.includes("open in another tab or window") &&
    elsewhere.button === "Use here" && !elsewhere.grid && elsewhereBarShown, elsewhere?.text ?? "no overlay");
  await second.screenshot("10-elsewhere.png");
  await second.clickOverlayButton();
  const tookOver = await second.waitFor(synced, "the session in the second page", 60000) &&
    (await afterStart(second, "alice"));
  const tookOverBarHidden = await second.eval("document.getElementById('bar').hidden === true");
  ok("Use here: the second page runs the session (#bar hides again)",
    tookOver && !(await second.overlay()).shown && tookOverBarHidden);
  const stopped = await page.waitOverlay((o) => o.shown, "the first page's stop");
  const stoppedBarShown = await page.eval("!document.getElementById('bar').hidden && document.getElementById('bar').getBoundingClientRect().height > 0");
  ok("the first page stopped and says so, with Reload and #bar visible",
    !!stopped?.shown && stopped.text.includes("this page stopped") && stopped.linkText === "Reload" &&
    stopped.button === null && stoppedBarShown, stopped?.text ?? "no overlay");
  const draftOffer = await page.eval(`(() => { const b = document.getElementById('overlay-draft');
    const r = b.getBoundingClientRect(); const draft = ${JSON.stringify(unsentDraft)};
    const stored = Object.values(localStorage).concat(Object.values(sessionStorage))
      .some((value) => String(value).includes(draft));
    return { shown: !b.hidden, label: b.textContent, at: [r.left + r.width / 2, r.top + r.height / 2],
      onOverlay: document.getElementById('overlay').textContent.includes(draft), stored }; })()`);
  await send("Browser.grantPermissions", {
    permissions: ["clipboardReadWrite", "clipboardSanitizedWrite"],
    origin: new URL(sessionUrl).origin,
    browserContextId: page.browserContextId,
  });
  await page.eval("navigator.clipboard.writeText('').then(() => true, () => false)");
  if (draftOffer.shown) await page.click(draftOffer.at[0], draftOffer.at[1]);
  await sleep(200);
  const draftCopied = await page.eval("navigator.clipboard.readText().catch(() => '')");
  const draftLabel = await page.eval("document.getElementById('overlay-draft').textContent");
  ok("the stopped page offers Copy unsent draft, which copies what was being written without showing or storing it, and says Copied",
    unsentTyped && draftOffer.shown && draftOffer.label === "Copy unsent draft" && !draftOffer.onOverlay &&
      !draftOffer.stored && draftCopied === unsentDraft && draftLabel === "Copied",
    `typed=${unsentTyped}, shown=${draftOffer.shown}, label=${draftOffer.label}, onOverlay=${draftOffer.onOverlay}, ` +
      `stored=${draftOffer.stored}, copied=${draftCopied === unsentDraft}, after=${draftLabel}`);
  // Where the browser refuses the copy: it says so, and shows the text selected, for a copy
  // by hand.
  await page.eval("navigator.clipboard.writeText = () => Promise.reject(new DOMException('refused', 'NotAllowedError')); true");
  if (draftOffer.shown) await page.click(draftOffer.at[0], draftOffer.at[1]);
  await sleep(200);
  const draftByHand = await page.eval(`(() => { const draft = ${JSON.stringify(unsentDraft)};
    const status = document.getElementById('overlay-draft-status');
    const field = document.getElementById('overlay-draft-text'); const r = field.getBoundingClientRect();
    const stored = Object.values(localStorage).concat(Object.values(sessionStorage))
      .some((value) => String(value).includes(draft));
    return { status: status.hidden ? null : status.textContent, shown: !field.hidden && r.height > 0,
      value: field.value === draft, selected: document.activeElement === field &&
        field.selectionStart === 0 && field.selectionEnd === draft.length,
      label: document.getElementById('overlay-draft').textContent, stored }; })()`);
  ok("a refused copy says Couldn't copy and shows the draft selected, for a copy by hand",
    draftByHand.status === "Couldn't copy; select the text and copy it by hand" && draftByHand.shown &&
      draftByHand.value && draftByHand.selected && draftByHand.label === "Copy unsent draft" && !draftByHand.stored,
    JSON.stringify({ ...draftByHand, value: draftByHand.value }));
  const moved = await second.eval(read);
  if (moved.r) noted.kept(moved.r);
  ok("the session went over as it was: the same device, stores and passphrase",
    moved.r?.device === record?.device && moved.r?.store === record?.store &&
    moved.p === passphrase && !!moved.r?.tokens?.access && !moved.r?.soft_logout);
  await sleep(2000);
  await page.screenshot("10-stopped.png");
  await second.screenshot("10-taken-over.png");
  // Reload on the stopped page is the answer "Use here" already: one tap, and the session runs
  // there. The page it was taken from stops and stays so.
  await page.tapReload();
  const backWithOneTap = (await page.waitFor(synced, "the session back with one tap", 60000)) && (await afterStart(page, "alice"));
  const secondStopped = await second.waitOverlay((o) => o.shown && o.text.includes("this page stopped"), "the second page's stop");
  await sleep(3000);
  const markLeft = await page.eval("sessionStorage.getItem('mr.take_back')");
  ok("one tap on the stopped page's Reload takes the session back; the other page stops, and neither takes it again by itself",
    backWithOneTap && !!secondStopped?.shown && secondStopped.linkText === "Reload" && markLeft === null &&
      !(await page.overlay()).shown && (await second.overlay()).text === secondStopped.text,
    `back=${backWithOneTap}, second=${secondStopped?.text ?? "no overlay"}, mark=${markLeft === null ? "used up" : "left"}`);
  // A copy of the tab has a copy of its storage, and asks: the tap was for that one start.
  await page.eval("sessionStorage.setItem('smoke.copied', '1'); true");
  const copyThere = waitEvent("Target.targetCreated", (e) => e.params?.targetInfo?.openerId === page.targetId, 10000).catch(() => null);
  await page.cmd("Runtime.evaluate", { expression: "window.open(location.href); true", userGesture: true });
  const copyTarget = (await copyThere)?.targetInfo.targetId;
  let copyAsks = null;
  let copyHas = null;
  if (copyTarget) {
    const { sessionId } = await send("Target.attachToTarget", { targetId: copyTarget, flatten: true });
    const copy = new Page("copy", sessionId, page.browserContextId);
    copy.targetId = copyTarget;
    copyAsks = await copy.waitOverlay((o) => o.shown && o.button !== null, "Use here in the copy of the tab");
    copyHas = await copy.eval("sessionStorage.getItem('smoke.copied')");
    await copy.close();
  }
  await page.eval("sessionStorage.removeItem('smoke.copied'); true");
  ok("a copy of the tab that took the session back asks, as any other tab",
    copyHas === "1" && copyAsks?.button === "Use here" && !(await page.overlay()).shown,
    `copied=${copyHas === "1"}, says=${copyAsks?.text ?? "no overlay"}`);
  // Loaded again by the browser or by its own key, the stopped page asks, too.
  await second.newDocument(() => second.cmd("Page.reload"));
  const reloadAsks = await second.waitOverlay((o) => o.shown && o.button !== null, "Use here after a reload by hand");
  ok("a stopped page that is loaded again without the tap on its Reload asks",
    reloadAsks?.button === "Use here" && !(await page.overlay()).shown, reloadAsks?.text ?? "no overlay");
  await second.clickOverlayButton();
  await second.waitFor(synced, "the session in the second page again", 60000);
  await page.waitOverlay((o) => o.shown && o.linkText === "Reload", "the first page's second stop");
  // The second page goes; Reload on the first: the session is its own again.
  await second.close();
  await page.tapReload();
  ok("Reload on the first page, the second gone: the session runs there again",
    (await page.waitFor(synced, "the session back in the first page", 60000)) && (await afterStart(page, "alice")));
  // The draft written before the stop was stored and came back: it goes, so that what
  // follows starts with an empty composer.
  if (await page.waitText(unsentDraft, 5000)) {
    // Keys pressed as it comes were not meant for it, and leave it: somebody who has seen
    // it pauses longer than this.
    await sleep(1000);
    await page.key("3", "Digit3", 51, 1); // Alt-3 focus composer
    await sleep(100);
    await page.key("c", "KeyC", 67, 2); // Ctrl-C clears the composer
    await page.waitGone(unsentDraft, 5000);
    await sleep(1600);
  }

  // A soft logout's mark (as mark_soft_logout writes it): the next start asks to log in
  // again, and the same device and stores are kept.
  await page.eval(`(() => { const r = JSON.parse(localStorage.getItem('mr.session'));
    r.soft_logout = true; delete r.tokens; localStorage.setItem('mr.session', JSON.stringify(r)); return true; })()`);
  await page.navigate(sessionUrl);
  ok("a soft logout's mark asks to log in again", await page.waitText("Re-authenticate session", 60000));
  await page.screenshot("9-reauth.png");
  // A server that answers this login again with another account (faked here, with a
  // token of its own): the page refuses it, logs that login out and changes nothing.
  const beforeOther = await page.eval("JSON.stringify(Object.entries(localStorage).sort())");
  await page.eval(`(() => {
    const origFetch = window.fetch;
    window.__origFetchOther = origFetch;
    window.__other = { logins: 0, logouts: 0, asked: 0 };
    const answer = (url, body, status = 200) => {
      const resp = new Response(JSON.stringify(body),
        { status, headers: { 'Content-Type': 'application/json' } });
      Object.defineProperty(resp, 'url', { value: url });
      return Promise.resolve(resp);
    };
    window.fetch = function (input, init) {
      const url = typeof input === 'string' ? input : (input && input.url) || '';
      const method = ((init && init.method) || (input && input.method) || 'GET').toUpperCase();
      if (method === 'POST' && url.endsWith('/_matrix/client/v3/login')) {
        window.__other.logins += 1;
        return answer(url, { user_id: '@other:example.org', device_id: ${JSON.stringify(record?.device)},
          access_token: 'not-a-token' });
      }
      const sent = new Headers((init && init.headers) || (input && input.headers) || {});
      if (sent.get('Authorization') !== 'Bearer not-a-token') return origFetch(input, init);
      if (method === 'POST' && url.endsWith('/_matrix/client/v3/logout')) {
        window.__other.logouts += 1;
        return answer(url, {});
      }
      // What else that login asks for: the server does not know its token.
      window.__other.asked += 1;
      if (url.endsWith('/_matrix/client/versions')) return origFetch(url);
      return answer(url, { errcode: 'M_NOT_FOUND', error: 'faked' }, 404);
    };
    return true; })()`);
  await page.type("alicepass");
  await page.key("Enter", "Enter", 13);
  const otherSaid = (await page.waitText("You logged in as @other:example.org", 30000)) &&
    (await page.waitText("Re-authenticate session"));
  await sleep(500);
  const other = await page.eval("window.__other");
  const otherOut = timesSaid(await page.text(), "The login was not kept: its new session was logged out again.");
  const afterOther = await page.eval("JSON.stringify(Object.entries(localStorage).sort())");
  await page.screenshot("9-reauth-other-account.png");
  await page.eval("window.fetch = window.__origFetchOther; true");
  ok("a login again that ends in another account is refused, logged out once, and changes nothing",
    otherSaid && otherOut === 1 && other?.logins === 1 && other?.logouts === 1 && afterOther === beforeOther,
    JSON.stringify({ otherSaid, otherOut, ...other, same: afterOther === beforeOther }));
  await page.type("alicepass");
  await page.key("Enter", "Enter", 13);
  const back = await page.waitFor(synced, "the sync after logging in again", 60000) &&
    (await afterStart(page, "alice"));
  const renewed = await page.eval(read);
  if (renewed.r) noted.kept(renewed.r);
  ok("logging in again keeps the device and the stores; the mark goes", back &&
    renewed.r?.device === record?.device && renewed.r?.store === record?.store &&
    !renewed.r?.soft_logout && !!renewed.r?.tokens?.access && renewed.p === passphrase);

  // Fix 5 (Report E): /goto YYYY-MM-DD on live Continuwuity via /messages fallback.
  await page.key("k", "KeyK", 75, 2);
  await page.type("test lounge");
  await page.waitText("Test Lounge", 10000);
  await page.key("Enter", "Enter", 13);
  await page.waitFor((t) => t.split("\n")[0].includes("Test Lounge"), "Test Lounge open for /goto", 15000);
  await page.key("k", "KeyK", 75, 2);
  await page.key("Escape", "Escape", 27);
  await page.key("3", "Digit3", 51, 1); // Alt-3 focus composer
  await sleep(100);
  await page.type("goto-check-msg");
  await page.key("Enter", "Enter", 13);
  await page.waitText("goto-check-msg", 15000);
  const nowDate = new Date();
  const todayIso = `${nowDate.getFullYear()}-${String(nowDate.getMonth() + 1).padStart(2, "0")}-${String(nowDate.getDate()).padStart(2, "0")}`;
  await page.type(`/goto ${todayIso}`);
  await page.key("Enter", "Enter", 13);
  await page.waitGone(`/goto ${todayIso}`, 5000);
  await sleep(1000);
  const gotoTodayText = await page.text();
  const gotoTodayOk = gotoTodayText.includes("Test Lounge") &&
    !gotoTodayText.includes("Could not look up that date") &&
    !gotoTodayText.includes("Homeserver does not support");
  await page.key("3", "Digit3", 51, 1); // Alt-3 focus composer again
  await sleep(100);
  await page.type("/goto 2099-01-01");
  await page.key("Enter", "Enter", 13);
  const gotoFutureToast = await page.waitText("That date is in the future", 15000);
  await page.key("c", "KeyC", 67, 2); // Ctrl-C clear composer draft
  await sleep(100);
  ok("/goto YYYY-MM-DD works on Continuwuity via /messages fallback (today succeeds, 2099-01-01 shows future toast)",
    gotoTodayOk && gotoFutureToast,
    `todayOk=${gotoTodayOk}, futureToast=${gotoFutureToast}`);

  // Logout: the palette's Log out, confirmed. The page reloads itself, and its start
  // deletes the stores.
  await page.eval("window.__beforeLogout = 1");
  await logOut(page);
  let reloaded = false;
  for (let i = 0; i < 300 && !reloaded; i++) {
    await sleep(100);
    reloaded = (await page.eval("document.readyState === 'complete' && window.__beforeLogout === undefined").catch(() => false)) === true;
  }
  ok("logout reloads the page", reloaded);
  ok("after the logout: the login screen", await page.waitText("Log in to Matrix", 60000));
  const afterLogout = await page.eval(`(() => ({
    local: Object.keys(localStorage).sort(),
    session: Object.keys(sessionStorage).sort(),
    mrSession: localStorage.getItem('mr.session'),
    mrPass: localStorage.getItem('mr.passphrase'),
    mrNoticeKey: localStorage.getItem('mr.notice_key'),
    mrHomeserver: localStorage.getItem('mr.homeserver'),
    mrOauthPending: sessionStorage.getItem('mr.oauth.pending'),
    mrOauthClients: localStorage.getItem('mr.oauth.clients'),
    mrNote: sessionStorage.getItem('mr.note'),
    mrOpenRoom: sessionStorage.getItem('mr.open_room'),
    mrwKeys: [...Object.keys(localStorage), ...Object.keys(sessionStorage)].filter((k) => k.startsWith('mrw.')),
  }))()`);
  const expectedHomeserver = homeserver.replace(/\/$/, "");
  const prefilledAfterLogout = await page.waitText(expectedHomeserver, 5000);
  const loginTextAfterLogout = await page.text();
  const accountKeysGone =
    afterLogout.mrSession === null &&
    afterLogout.mrPass === null &&
    afterLogout.mrNoticeKey === null &&
    afterLogout.mrOauthPending === null &&
    afterLogout.mrOauthClients === null &&
    afterLogout.mrNote === null &&
    afterLogout.mrOpenRoom === null &&
    afterLogout.mrwKeys.length === 0;
  ok("all session/account mr.* and mrw.* storage keys are gone after logout (only mr.homeserver URL kept & prefilled)",
    accountKeysGone && afterLogout.mrHomeserver === expectedHomeserver &&
    prefilledAfterLogout && !loginTextAfterLogout.includes("Homeserver   matrix.org"),
    `local=[${afterLogout.local.join(",")}], session=[${afterLogout.session.join(",")}], prefilled=${prefilledAfterLogout}`);
  let left = [];
  for (let i = 0; i < 100; i++) {
    left = (await page.eval(dbs)).filter((n) =>
      n.startsWith("mr-") || n.startsWith("mrw-") || n.startsWith("backup-mr-") || n.startsWith("backup-mrw-"));
    if (left.length === 0) break;
    await sleep(100);
  }
  ok("the next start deleted every IndexedDB database of the account", left.length === 0, `${left.length} left`);
  await page.screenshot("9-logged-out.png");

  // Task 163 item 1 (smoke): a planted mr.homeserver with control characters is refused
  // (falls back to matrix.org), and logging in by typing a bare server name (resolved via
  // .well-known to the local homeserver) remembers and prefills that exact bare name after
  // reload and logout (never the resolved client.homeserver() URL).
  await page.eval("localStorage.setItem('mr.homeserver', 'evil.example\\t\\nbar'); true");
  await page.navigate(sessionUrl);
  await page.waitText("Log in to Matrix", 60000);
  const badHsText = await page.text();
  ok("planted mr.homeserver containing control characters is refused (falls back to matrix.org)",
    badHsText.includes("matrix.org") && !badHsText.includes("evil.example"),
    `hasDefault=${badHsText.includes("matrix.org")}, leakedBad=${badHsText.includes("evil.example")}`);

  // The re-authenticate form's "Log out" (Esc shows what it loses): log in again typing a
  // bare server name (`bare-demo.example`, resolved via .well-known to `homeserver`), then
  // soft-logout, reload into Re-authenticate, and log out.
  const bareName = "bare-demo.example";
  await page.eval(`(() => {
    const origFetch = window.fetch.bind(window);
    window.fetch = function (input, init) {
      const url = typeof input === 'string' ? input : (input && input.url) || '';
      if (url === 'https://${bareName}/.well-known/matrix/client') {
        const resp = new Response(
          JSON.stringify({ 'm.homeserver': { base_url: ${JSON.stringify(homeserver)} } }),
          { status: 200, headers: { 'Content-Type': 'application/json' } }
        );
        Object.defineProperty(resp, 'url', { value: url });
        return Promise.resolve(resp);
      }
      return origFetch(input, init);
    };
    return true;
  })()`);
  await page.clearField();
  await page.type(bareName);
  await page.key("Tab", "Tab", 9);
  await page.type("alice");
  await page.key("Tab", "Tab", 9);
  await page.type("alicepass");
  await page.key("Enter", "Enter", 13);
  ok("logged in again for the re-authenticate form's Log out",
    await page.waitFor(synced, "the synced room list", 60000));
  const last = await page.eval(read);
  const bareStored = await page.eval("localStorage.getItem('mr.homeserver')");
  if (last.r) noted.kept(last.r);
  if (last.p) noted.secret("passphrase", last.p);
  await page.eval(`(() => { const r = JSON.parse(localStorage.getItem('mr.session'));
    window.__token = r.tokens.access; r.soft_logout = true; delete r.tokens;
    localStorage.setItem('mr.session', JSON.stringify(r)); return true; })()`);
  const token = await page.eval("window.__token");
  await page.navigate(sessionUrl);
  ok("the mark asks to log in again; the form offers Log out",
    (await page.waitText("Re-authenticate session", 60000)) && (await page.text()).includes("Log out"));
  const ended = await page.eval(`fetch('/_matrix/client/v3/logout', { method: 'POST',
    headers: { Authorization: 'Bearer ' + ${JSON.stringify(token)}, 'Content-Type': 'application/json' },
    body: '{}' }).then((r) => r.ok)`);
  info(`the server ended that login: ${ended}`);
  await page.eval("window.__beforeLogout = 1");
  await page.key("Escape", "Escape", 27);
  ok("Esc shows what Log out loses", (await page.waitText("Log out here?")) &&
    (await page.text()).includes("backed up"));
  await page.screenshot("11-reauth-logout.png");
  // Esc then Enter never logs out: Enter is the form's own login again (an empty
  // password here, which the server refuses).
  await page.key("Enter", "Enter", 13);
  await sleep(500);
  await page.waitFor((t) => !t.includes("Re-authenticating"), "the login again's answer", 30000);
  const stayed = (await page.eval("window.__beforeLogout").catch(() => undefined)) === 1;
  const still = await page.eval(KEPT);
  ok("Esc then Enter does not log out", stayed && still.record && still.passphrase &&
    (await page.text()).includes("Re-authenticate session"));
  // Tab to "Log out" (its footer says so), then Enter.
  for (let i = 0; i < 4 && !(await page.text()).includes("Enter log out"); i++) {
    await page.key("Tab", "Tab", 9);
    await sleep(200);
  }
  ok("Tab to Log out: Enter logs out, the footer says", (await page.text()).includes("Enter log out"));
  await page.screenshot("11-reauth-logout-focused.png");
  await page.key("Enter", "Enter", 13);
  let reloadedAgain = false;
  for (let i = 0; i < 300 && !reloadedAgain; i++) {
    await sleep(100);
    reloadedAgain = (await page.eval("document.readyState === 'complete' && window.__beforeLogout === undefined").catch(() => false)) === true;
  }
  ok("Log out on the re-authenticate form reloads the page", reloadedAgain);
  ok("the login screen says the session went here only",
    (await page.waitText("Log in to Matrix", 60000)) && (await page.waitText("session had expired")));
  const bareAfterLogout = await page.eval("localStorage.getItem('mr.homeserver')");
  const barePrefilled = await page.waitText(bareName, 5000);
  const bareScreen = await page.text();
  ok("logging in with a bare homeserver name remembers and prefills that exact name after logout (not the resolved URL)",
    bareStored === bareName && bareAfterLogout === bareName && barePrefilled &&
    last.r?.homeserver?.startsWith(expectedHomeserver) && !bareScreen.includes(expectedHomeserver),
    `stored=${bareStored}, afterLogout=${bareAfterLogout}, resolved=${last.r?.homeserver}, prefilled=${barePrefilled}`);
  const goneToo = await page.eval(KEPT);
  ok("the record and the passphrase are gone", !goneToo.record && !goneToo.passphrase);
  left = [];
  for (let i = 0; i < 100; i++) {
    left = (await page.eval(dbs)).filter((n) => n.startsWith("mr-"));
    if (left.length === 0) break;
    await sleep(100);
  }
  ok("and the next start deleted its stores", left.length === 0, `${left.length} left`);
  await page.screenshot("11-logged-out.png");

  await sessionRooms({ homeserver, page, read, synced });
}
