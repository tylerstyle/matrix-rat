// Encryption between two devices whose shared session was lost: the next message mends it.

import { homeserver, noted, ok, sessionUrl, sleep } from "./driver/run.mjs";
import { networkUrls } from "./driver/network.mjs";
import { Page } from "./driver/page.mjs";
import { fillInLogin, isSyncedScreen, keptBy } from "./driver/login.mjs";
import { ask, createRoom, ENCRYPTED, joinRoom, newestEvents } from "./driver/server.mjs";
import { leaveAndLogOut, newAccount } from "./driver/accounts.mjs";
import { switchToRoom } from "./driver/chat.mjs";
import { setUpRecoveryOn } from "./driver/recovery.mjs";

// --- Olm unwedge repair: lost Olm session heals on sender's next msg -----------------

export async function olmUnwedge() {
  // A page logged in, with the windows its account's start offers still open: they are taken up here.
  const loginPage = async (name, user, password, context = null) => {
    const page = await Page.open(name, null, 1280, 800, "dark", context, true);
    await page.navigate(sessionUrl);
    await fillInLogin(page, user, password);
    const synced = await page.waitFor((t) => isSyncedScreen(t), `synced session for ${name}`, 60000);
    return { page, synced, rec: await keptBy(page) };
  };
  const unlockHistoryOn = async (page, recoveryKey) => {
    const offered = await page.waitText("Unlock encrypted history", 25000);
    if (!offered) return { ok: false, why: "no Unlock encrypted history offer" };
    await sleep(1000);
    await page.eval(`(() => {
      const dt = new DataTransfer();
      dt.setData("text/plain", ${JSON.stringify(recoveryKey)});
      document.dispatchEvent(new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }));
      return true;
    })()`);
    await sleep(200);
    await page.key("Enter", "Enter", 13);
    const gone = await page.waitGone("Unlock encrypted history", 30000);
    return { ok: gone, why: gone ? "ok" : "unlock dialog stayed open" };
  };
  const sendMessageOn = async (page, body) => {
    const g = await page.geometry();
    const cell = await page.find("3 Message");
    if (cell) await page.click(cell[0], cell[1] + g.cellH);
    await page.type(body);
    await page.key("Enter", "Enter", 13);
    return page.waitFor(
      (t) => t.split("3 Message")[0].includes(body),
      `sent ${body}`,
      20000,
    );
  };
  const shieldStateFor = (screenText, marker) => {
    const above = screenText.split("3 Message")[0] ?? "";
    const lines = above.split("\n");
    const idx = lines.findIndex((l) => l.includes(marker));
    if (idx < 0) return { visible: false, unconfirmed: false };
    const line = lines[idx];
    const next = lines[idx + 1] ?? "";
    const unconfirmed =
      line.includes("sender not confirmed") ||
      (/^\s*sender not confirmed\b/.test(next) && !next.includes("unw-"));
    return { visible: true, unconfirmed };
  };
  // Clicks a timeline message, presses `i` to open Message details, reads whether
  // "sender not confirmed" is shown inside the modal, and closes it with Escape.
  const detailsUnconfirmedFor = async (page, marker) => {
    const pt = await page.find(marker, 25);
    if (!pt) return { opened: false, unconfirmed: true };
    await page.click(pt[0], pt[1]);
    await sleep(150);
    await page.key("i", "KeyI", 73);
    const opened = await page.waitText("Message details", 5000);
    const modalText = opened ? await page.text() : "";
    // Inspect only the Message details popup lines (between "╭ Message details" and "╰").
    const lines = modalText.split("\n");
    const start = lines.findIndex((l) => l.includes("Message details"));
    let box = "";
    if (start >= 0) {
      for (let i = start; i < lines.length; i++) {
        box += lines[i] + "\n";
        if (i > start && lines[i].includes("╰")) break;
      }
    }
    const unconfirmed = box.includes("sender not confirmed");
    if (opened) {
      await page.key("Escape", "Escape", 27);
      await page.waitGone("Message details", 5000);
    }
    return { opened, unconfirmed };
  };
  const waitEncSessionId = async (token, targetRoomId, senderUserId, timeoutMs = 15000) => {
    const end = Date.now() + timeoutMs;
    while (Date.now() < end) {
      for (const ev of await newestEvents(token, targetRoomId, 20)) {
        if (ev.type === "m.room.encrypted" && ev.sender === senderUserId && ev.content?.session_id) {
          noted.named("session", ev.content.session_id);
          if (ev.event_id) noted.named("event", ev.event_id);
          return ev.content.session_id;
        }
      }
      await sleep(250);
    }
    return null;
  };
  const waitSessionBackedUp = async (r1Token, targetRoomId, sessionId, timeoutMs = 30000) => {
    if (!sessionId) return false;
    const end = Date.now() + timeoutMs;
    while (Date.now() < end) {
      const ver = await ask("GET", "room_keys/version", r1Token);
      const version = ver.json?.version ?? null;
      if (version) {
        const keys = await ask(
          "GET",
          `room_keys/keys/${encodeURIComponent(targetRoomId)}/${encodeURIComponent(sessionId)}?version=${encodeURIComponent(version)}`,
          r1Token,
        );
        if (keys.ok && keys.json?.session_data) return true;
      }
      await sleep(400);
    }
    return false;
  };
  const clearOlmSessions = async (ctx) => {
    const admin = await Page.open("unw-idb-admin", `${homeserver}/sw.js`, 400, 300, "dark", ctx, true);
    try {
      return await admin.eval(`(async () => {
        const openDb = (name) => new Promise((res, rej) => {
          const r = indexedDB.open(name);
          r.onsuccess = () => res(r.result);
          r.onerror = () => rej(r.error);
        });
        const reqP = (r) => new Promise((res, rej) => {
          r.onsuccess = () => res(r.result);
          r.onerror = () => rej(r.error);
        });
        const txDone = (tx) => new Promise((res, rej) => {
          tx.oncomplete = () => res();
          tx.onerror = () => rej(tx.error);
          tx.onabort = () => rej(tx.error || new Error("tx aborted"));
        });
        const dbs = await indexedDB.databases();
        let cryptoDb = null;
        for (const entry of dbs) {
          if (!entry.name) continue;
          const db = await openDb(entry.name);
          if (db.objectStoreNames.contains("session") && db.objectStoreNames.contains("inbound_group_sessions3")) {
            cryptoDb = db;
            break;
          }
          db.close();
        }
        if (!cryptoDb) return { ok: false, before: 0, after: 0 };
        try {
          const tx = cryptoDb.transaction(["session"], "readwrite");
          const os = tx.objectStore("session");
          const before = await reqP(os.count());
          os.clear();
          await txDone(tx);
          const tx2 = cryptoDb.transaction(["session"], "readonly");
          const after = await reqP(tx2.objectStore("session").count());
          return { ok: true, before, after };
        } finally {
          cryptoDb.close();
        }
      })()`);
    } finally {
      await admin.close();
    }
  };

  let sPage = null;
  let r1Page = null;
  let r2Page = null;
  const runTag = `${Date.now().toString(36)}${Math.floor(Math.random() * 1000)}`;
  const sUser = `unw_s_${runTag}`;
  const rUser = `unw_r_${runTag}`;
  const testPass = "unwedgepass123";

  const R_WARM = "UnwWarm";
  const R_LOST = "UnwLost";
  const R_AWAY = "UnwAway";

  try {
    const sTmp = await newAccount(sUser, testPass, "smoke olm-unwedge setup");
    const rTmp = await newAccount(rUser, testPass, "smoke olm-unwedge setup");
    const makeEncRoom = async (name) => {
      const room = await createRoom(sTmp.access_token, name, { ...ENCRYPTED, invite: [rTmp.user_id] });
      return room && (await joinRoom(rTmp.access_token, room)).ok ? room : "";
    };
    const warmId = await makeEncRoom(R_WARM);
    const lostId = await makeEncRoom(R_LOST);
    const awayId = await createRoom(rTmp.access_token, R_AWAY);
    await leaveAndLogOut(sTmp.access_token);
    await leaveAndLogOut(rTmp.access_token);

    const s = await loginPage("unw-S", sUser, testPass);
    sPage = s.page;
    const sRec = await setUpRecoveryOn(sPage, testPass);
    const r1 = await loginPage("unw-R1", rUser, testPass);
    r1Page = r1.page;
    const r1Rec = await setUpRecoveryOn(r1Page, testPass);
    const r2Init = await loginPage("unw-R2", rUser, testPass);
    r2Page = r2Init.page;
    const r2Ctx = r2Page.context;
    const r2Unlock = await unlockHistoryOn(r2Page, r1Rec.key);

    // S sends; R1 and R2 are two browsers of the one who receives.
    // 1. Warmup: establish a real Olm session between S and R2 so S uses Existing Olm later.
    await switchToRoom(sPage, R_WARM);
    await switchToRoom(r1Page, R_WARM);
    await switchToRoom(r2Page, R_WARM);
    await sleep(2500);
    await sendMessageOn(sPage, "unw-warm-1");
    await r1Page.waitText("unw-warm-1", 25000);
    await r2Page.waitText("unw-warm-1", 25000);
    await sleep(1200);
    const warmSt = shieldStateFor(await r2Page.text(), "unw-warm-1");
    ok("olm-unwedge setup: S, R1 (backup) and R2 established a working Olm link",
      !!warmId && !!lostId && !!awayId && s.synced && sRec.ok && r1.synced && r1Rec.ok &&
      r2Init.synced && r2Unlock.ok && warmSt.visible && !warmSt.unconfirmed,
      `warmUnconf=${warmSt.unconfirmed}, recovery S: ${sRec.why}, R1: ${r1Rec.why}, R2: ${r2Unlock.why}`);

    // 2. Close R2 and clear its IndexedDB `session` store (simulating lost Olm session).
    await switchToRoom(r2Page, R_AWAY);
    await sleep(500);
    await r2Page.close();
    r2Page = null;
    const cleared = await clearOlmSessions(r2Ctx);

    // 3. While R2 is closed, S sends m1 in UnwLost (new Megolm session); R1 backs it up
    //    and closes so R1 cannot gossip/forward the key.
    await switchToRoom(r1Page, R_LOST);
    await switchToRoom(sPage, R_LOST);
    await sendMessageOn(sPage, "unw-lost-m1");
    await r1Page.waitText("unw-lost-m1", 25000);
    const m1Sid = await waitEncSessionId(s.rec?.tokens?.access, lostId, s.rec?.user);
    const backed = await waitSessionBackedUp(r1.rec?.tokens?.access, lostId, m1Sid);
    await r1Page.close();
    r1Page = null;

    // 4. Reopen R2 (never writes a chat message!). R2 fails Olm decrypt on m1's room key,
    //    decrypts m1 via backup ("sender not confirmed"), and Unwedge sends PreKey m.dummy.
    const beforeReopenUrls = networkUrls.length;
    r2Page = await Page.open("unw-R2-reopen", null, 1280, 800, "dark", r2Ctx, true);
    await r2Page.navigate(sessionUrl);
    await r2Page.waitFor((t) => isSyncedScreen(t), "R2 reopened synced", 60000);
    await switchToRoom(r2Page, R_LOST);
    const sawM1 = await r2Page.waitText("unw-lost-m1", 25000);
    await sleep(2500);
    const m1Initial = shieldStateFor(await r2Page.text(), "unw-lost-m1");

    // 5. Wait for R2's Unwedge PreKey m.dummy (/sendToDevice/m.room.encrypted/) to go out,
    //    give it time to reach S, then S sends m2 in the SAME session.
    let unwedgeSent = false;
    const dummyWaitEnd = Date.now() + 15000;
    while (Date.now() < dummyWaitEnd) {
      if (networkUrls.slice(beforeReopenUrls).some((u) => u.includes("/sendToDevice/m.room.encrypted/"))) {
        unwedgeSent = true;
        break;
      }
      await sleep(200);
    }
    const r2Paths = networkUrls.slice(beforeReopenUrls).map((u) => {
      try { return new URL(u).pathname; } catch { return ""; }
    });
    const unwStats = `sync=${r2Paths.filter((p) => p.includes("/sync")).length}/claim=${r2Paths.filter((p) => p.includes("/keys/claim")).length}/kr=${r2Paths.filter((p) => p.includes("/sendToDevice/m.room_key_request/")).length}`;
    await sleep(3000);
    await sendMessageOn(sPage, "unw-lost-m2");
    const sawM2 = await r2Page.waitText("unw-lost-m2", 25000);

    // Verify S used the exact same Megolm session_id for m1 and m2.
    const sSids = (await newestEvents(s.rec?.tokens?.access, lostId, 20))
      .filter((e) => e.type === "m.room.encrypted" && e.sender === s.rec?.user && e.content?.session_id)
      .map((e) => e.content.session_id);
    for (const sid of sSids) noted.named("session", sid);
    const sameSession = sSids.length === 2 && sSids[0] === sSids[1];

    // Wait up to 12 s for m1's "sender not confirmed" label to clear live.
    let m1Live = shieldStateFor(await r2Page.text(), "unw-lost-m1");
    const waitEnd = Date.now() + 12000;
    while (m1Live.unconfirmed && Date.now() < waitEnd) {
      await sleep(300);
      m1Live = shieldStateFor(await r2Page.text(), "unw-lost-m1");
    }
    const m1DetailsLive = await detailsUnconfirmedFor(r2Page, "unw-lost-m1");
    const m2DetailsLive = await detailsUnconfirmedFor(r2Page, "unw-lost-m2");

    // 6. Reload R2 (same IndexedDB) and confirm both m1 and m2 stay clean.
    await r2Page.navigate(sessionUrl);
    await r2Page.waitFor((t) => isSyncedScreen(t), "R2 reloaded synced", 60000);
    await switchToRoom(r2Page, R_LOST);
    const sawAfterReload = await r2Page.waitText("unw-lost-m2", 25000);
    await sleep(2500);
    const m1Reload = shieldStateFor(await r2Page.text(), "unw-lost-m1");
    const m2DetailsReload = await detailsUnconfirmedFor(r2Page, "unw-lost-m2");

    ok(
      "olm-unwedge: lost Olm session heals automatically on sender's next message (no receiver reply)",
      cleared.ok && cleared.before > 0 && cleared.after === 0 && backed &&
      sawM1 && m1Initial.unconfirmed && unwedgeSent && sawM2 && sameSession &&
      !m1Live.unconfirmed && m1DetailsLive.opened && !m1DetailsLive.unconfirmed &&
      m2DetailsLive.opened && !m2DetailsLive.unconfirmed &&
      sawAfterReload && !m1Reload.unconfirmed && m2DetailsReload.opened && !m2DetailsReload.unconfirmed,
      `cleared=${cleared.before}->${cleared.after}, backed=${backed}, unwSent=${unwedgeSent} (${unwStats}), sameSess=${sameSession}, ` +
      `m1InitUnconf=${m1Initial.unconfirmed}, m1LiveUnconf=${m1Live.unconfirmed}, ` +
      `m1Det=${m1DetailsLive.opened}/${m1DetailsLive.unconfirmed}, m2Det=${m2DetailsLive.opened}/${m2DetailsLive.unconfirmed}, ` +
      `relUnconf=${m1Reload.unconfirmed}, relM2Det=${m2DetailsReload.opened}/${m2DetailsReload.unconfirmed}`,
    );
  } finally {
    if (r2Page) await r2Page.close().catch(() => {});
    if (r1Page) await r1Page.close().catch(() => {});
    if (sPage) await sPage.close().catch(() => {});
  }
}
