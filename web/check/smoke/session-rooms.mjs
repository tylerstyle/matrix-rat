// A room in a real session: sending, receiving, a file saved, older messages, a draft that outlives
// a reload, the syncs of a page that comes back. Ends with the logout, after which nothing of the
// session may be left in the browser.

import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { downloadsDir, info, noted, ok, sessionUrl, sleep } from "./driver/run.mjs";
import { send, waitEvent } from "./driver/devtools.mjs";
import { fits, Page, sizeNote } from "./driver/page.mjs";
import { afterLogin, afterStart, isSyncedScreen, logOut } from "./driver/login.mjs";

// Step 12 live room checks (after reload/offline/reauth so Step 12 Check never sits above
// Test Lounge in IndexedDB during the offline check): pre-seed 65 messages, log in, open
// room, send with desktop keys, receive live from bob, Save file download + delayed revoke,
// scroll back via server back-pagination, resize keeping selected message visible, and
// log out cleanly leaving zero mr.*/mrw.* keys or IndexedDB databases behind.
export async function sessionRooms({ homeserver, page, read, synced }) {
  const cs = async (method, path, token, body = undefined, contentType = "application/json") => {
    const headers = {};
    if (token) headers.Authorization = `Bearer ${token}`;
    if (body !== undefined) headers["Content-Type"] = contentType;
    const res = await fetch(`${homeserver}${path}`, {
      method,
      headers,
      body: body === undefined ? undefined : (contentType === "application/json" ? JSON.stringify(body) : body),
    });
    const data = await res.json().catch(() => null);
    return { status: res.status, ok: res.ok, data };
  };
  const bobLogin = await cs("POST", "/_matrix/client/v3/login", null, {
    type: "m.login.password",
    identifier: { type: "m.id.user", user: "bob" },
    password: "bobpass",
    initial_device_display_name: "step12-smoke-bob",
  });
  const bobToken = bobLogin.data?.access_token ?? "";
  if (bobToken) noted.secret("token", bobToken);
  if (bobLogin.data?.device_id) noted.named("device", bobLogin.data.device_id);
  let step12Room = null;
  let step12AliceToken = "";
  try {
    if (bobToken) {
      const alicePre = await cs("POST", "/_matrix/client/v3/login", null, {
        type: "m.login.password",
        identifier: { type: "m.id.user", user: "alice" },
        password: "alicepass",
        initial_device_display_name: "step12-smoke-alice-seed",
      });
      const alicePreToken = alicePre.data?.access_token ?? "";
      if (alicePreToken) noted.secret("token", alicePreToken);
      if (alicePre.data?.device_id) noted.named("device", alicePre.data.device_id);
      const created = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
        name: "Step 12 Check",
        preset: "public_chat",
      });
      step12Room = created.data?.room_id ?? null;
      if (step12Room && alicePreToken) {
        const encRoom = encodeURIComponent(step12Room);
        const seedTag = Date.now();
        for (let start = 1; start <= 64; start += 10) {
          const batch = [];
          for (let i = start; i < Math.min(start + 10, 65); i++) {
            const tag = String(i).padStart(2, "0");
            batch.push(cs("PUT", `/_matrix/client/v3/rooms/${encRoom}/send/m.room.message/s12h-${seedTag}-${i}`, bobToken, {
              msgtype: "m.text",
              body: `step12-hist-${tag}`,
            }));
          }
          await Promise.all(batch);
        }
        const joined = await cs("POST", `/_matrix/client/v3/join/${encRoom}`, alicePreToken, {});
        if (!joined.ok) info(`step12 join failed: status=${joined.status}`);
        await cs("PUT", `/_matrix/client/v3/rooms/${encRoom}/send/m.room.message/s12h-${seedTag}-65`, bobToken, {
          msgtype: "m.text",
          body: "step12-hist-65",
        });
      }
      if (alicePreToken) {
        await cs("POST", "/_matrix/client/v3/logout", alicePreToken, {}).catch(() => {});
      }
    }

    await page.clearField();
    await page.type(homeserver);
    await page.key("Tab", "Tab", 9);
    await page.type("alice");
    await page.key("Tab", "Tab", 9);
    await page.type("alicepass");
    await page.key("Enter", "Enter", 13);
    await page.waitFor(synced, "Step 12 live synced room list", 60000);
    // A fresh login again (the stores went with the logout): what the account offers by
    // itself (OFFERS) comes once more, and would take the room filter's keys or, after
    // the reloads below, the palette's "log out".
    await afterLogin(page, "alice");
    const s12Rec = (await page.eval(read)).r;
    if (s12Rec) {
      step12AliceToken = s12Rec.tokens?.access ?? "";
      noted.kept(s12Rec);
    }

    // Filter the live room list via Ctrl-K (alice may hold many pending invites above Rooms)
    // and open "Step 12 Check".
    await page.key("k", "KeyK", 75, 2);
    await sleep(100);
    await page.type("Step 12 Check");
    const roomInList = !!step12Room && (await page.waitFor(
      (t) => t.split("\n").slice(2).some((l) => l.slice(0, 26).includes("Step 12 Check")),
      "Step 12 Check in filtered room list",
      30000,
    ));
    if (roomInList) {
      await page.key("Enter", "Enter", 13);
    }
    const roomOpened = roomInList && (await page.waitFor(
      (t) => t.split("\n")[0].includes("Step 12 Check") && t.includes("step12-hist-65"),
      "Step 12 Check opened with newest seeded message",
      30000,
    ));
    const oldestHiddenInitially = roomOpened && !(await page.text()).includes("step12-hist-01");
    ok("live session: opening a room shows its newest messages", roomOpened && oldestHiddenInitially,
      `opened=${roomOpened}, hist01NotYetLoaded=${oldestHiddenInitially}`);

    // Send a message with desktop keys and verify it reaches both timeline (above composer) and server.
    await page.key("3", "Digit3", 51, 1);
    await sleep(50);
    const sentText = `step12-sent-${Date.now()}`;
    await page.type(sentText);
    await page.key("Enter", "Enter", 13);
    const sentInGrid = await page.waitFor(
      (t) => {
        const lines = t.split("\n");
        const compIdx = lines.findIndex((l) => l.includes("3 Message"));
        const timelineLines = compIdx > 0 ? lines.slice(0, compIdx) : lines;
        return timelineLines.some((l) => l.includes(sentText));
      },
      "sent message in live timeline",
      30000,
    );
    let sentOnServer = false;
    if (step12Room && bobToken) {
      const encRoom = encodeURIComponent(step12Room);
      for (let i = 0; i < 30 && !sentOnServer; i++) {
        const recent = await cs("GET", `/_matrix/client/v3/rooms/${encRoom}/messages?dir=b&limit=5`, bobToken);
        sentOnServer = (recent.data?.chunk ?? []).some((e) => e.content?.body === sentText);
        if (!sentOnServer) await sleep(200);
      }
    }
    ok("live session: sending with desktop keys delivers message to timeline and server",
      sentInGrid && sentOnServer,
      `grid=${sentInGrid}, server=${sentOnServer}`);

    // Receive a message posted by the second test account (bob) without a reload.
    const recvText = `step12-recv-${Date.now()}`;
    if (step12Room && bobToken) {
      const encRoom = encodeURIComponent(step12Room);
      await cs("PUT", `/_matrix/client/v3/rooms/${encRoom}/send/m.room.message/s12r-${Date.now()}`, bobToken, {
        msgtype: "m.text",
        body: recvText,
      });
    }
    const receivedLive = await page.waitText(recvText, 30000);
    ok("live session: receiving a message from another account appears without reload", receivedLive);

    // Real file download (replaces smoke-download): bob uploads a small binary file and posts
    // it; alice opens the message's context menu -> Save; CDP captures exact name and bytes.
    if (downloadsDir && step12Room && bobToken) {
      await send("Browser.setDownloadBehavior", {
        behavior: "allow",
        browserContextId: page.browserContextId,
        downloadPath: downloadsDir,
        eventsEnabled: true,
      });
      await page.eval(`(() => {
        window.__dl = { created: [], revoked: [], timers: [], expectTimer: false };
        window.__dlOrig = {
          create: URL.createObjectURL.bind(URL),
          revoke: URL.revokeObjectURL.bind(URL),
          setTimeout: window.setTimeout.bind(window),
        };
        URL.createObjectURL = (blob) => {
          const u = window.__dlOrig.create(blob);
          window.__dl.created.push(u);
          window.__dl.expectTimer = true;
          return u;
        };
        URL.revokeObjectURL = (u) => {
          window.__dl.revoked.push(u);
          return window.__dlOrig.revoke(u);
        };
        window.setTimeout = (fn, ms, ...args) => {
          if (window.__dl.expectTimer && typeof ms === 'number' && ms >= 50000) {
            window.__dl.expectTimer = false;
            window.__dl.timers.push({ fn: () => fn(...args), ms });
            return 0;
          }
          return window.__dlOrig.setTimeout(fn, ms, ...args);
        };
        return true;
      })()`);

      const fileName = "live-check.bin";
      const payload = Buffer.concat([
        Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0xff, 0x42]),
        Buffer.from("matrix-rat live browser download check\n", "utf8"),
      ]);
      const up = await cs(
        "POST",
        `/_matrix/media/v3/upload?filename=${encodeURIComponent(fileName)}`,
        bobToken,
        payload,
        "application/octet-stream",
      );
      const mxc = up.data?.content_uri ?? "";
      if (mxc) {
        const encRoom = encodeURIComponent(step12Room);
        await cs("PUT", `/_matrix/client/v3/rooms/${encRoom}/send/m.room.message/s12f-${Date.now()}`, bobToken, {
          msgtype: "m.file",
          body: fileName,
          filename: fileName,
          url: mxc,
          info: { mimetype: "application/octet-stream", size: payload.length },
        });
      }
      const fileShown = !!mxc && (await page.waitText(fileName, 30000));
      const filePt = fileShown ? await page.find(fileName, 26) : null;
      let willBegin = null;
      let completed = null;
      if (filePt) {
        await page.click(filePt[0], filePt[1]);
        await sleep(100);
        await page.key("m", "KeyM", 77, 0, "m");
        const menuUp = await page.waitFor((t) => t.includes("Reply") && t.includes("Download original"), "file message menu", 5000);
        // (Of the test's own room: what is there in place of the menu.)
        if (!menuUp) info(`the screen without the menu of the file:\n${await page.text()}`);
        const savePt = menuUp ? await page.find("Download original", 26) : null;
        if (savePt) {
          const willBeginP = waitEvent("Browser.downloadWillBegin", () => true, 30000);
          const completedP = waitEvent(
            "Browser.downloadProgress",
            (d) => d.params.state === "completed" || d.params.state === "canceled",
            30000,
          );
          await page.click(savePt[0], savePt[1]);
          willBegin = await willBeginP;
          completed = await completedP;
        }
      }
      const savedPath = join(downloadsDir, fileName);
      const savedBytes = existsSync(savedPath) ? readFileSync(savedPath) : null;
      const bytesMatch = savedBytes !== null && savedBytes.equals(payload);
      const beforeRevoke = await page.eval(
        "({ created: window.__dl.created.slice(), revoked: window.__dl.revoked.slice(), timerMs: window.__dl.timers.map(t => t.ms) })",
      );
      await page.eval(`(() => {
        for (const t of window.__dl.timers) t.fn();
        return true;
      })()`);
      await sleep(100);
      const afterRevoke = await page.eval(`(() => {
        const revoked = window.__dl.revoked.slice();
        URL.createObjectURL = window.__dlOrig.create;
        URL.revokeObjectURL = window.__dlOrig.revoke;
        window.setTimeout = window.__dlOrig.setTimeout;
        return revoked;
      })()`);
      const revokedSameUrl =
        beforeRevoke.created.length === 1 &&
        beforeRevoke.created[0].startsWith("blob:") &&
        beforeRevoke.revoked.length === 0 &&
        beforeRevoke.timerMs.length === 1 &&
        afterRevoke.length === 1 &&
        afterRevoke[0] === beforeRevoke.created[0];
      ok("live session download (Save): Browser.setDownloadBehavior receives exact filename and binary bytes",
        willBegin?.suggestedFilename === fileName && completed?.state === "completed" && bytesMatch,
        `name=${willBegin?.suggestedFilename ?? "-"}, state=${completed?.state ?? "-"}, bytes=${savedBytes?.length ?? 0}/${payload.length}`);
      ok("live session download (Save): blob URL stays valid until download starts and is revoked on timer",
        revokedSameUrl,
        `delay=${beforeRevoke.timerMs.join(",")}ms, revoked=${afterRevoke.length}`);
    }

    // Scroll back in the live room: older messages load from the server via back-pagination.
    const recvPt = await page.find(recvText, 26);
    if (recvPt) {
      await page.click(recvPt[0], recvPt[1]);
    }
    let loadedOldest = false;
    for (let step = 0; step < 25 && !loadedOldest; step++) {
      await page.key("PageUp", "PageUp", 33);
      await sleep(250);
      loadedOldest = (await page.text()).includes("step12-hist-01");
    }
    ok("live session: scrolling back loads older messages from the server", loadedOldest);

    // Resize while a message is selected: rows/cols follow and the selected message stays visible.
    await page.key("End", "End", 35);
    await page.waitText(recvText, 10000);
    const selPt = await page.find(recvText, 26);
    if (selPt) {
      await page.click(selPt[0], selPt[1]);
      await sleep(100);
    }
    const gBefore = await page.geometry();
    await page.size(900, 520);
    const gSmall = await page.waitGeometry((x) => x.columns < gBefore.columns && x.rows < gBefore.rows && fits(x));
    await sleep(100);
    const keptSmall = (await page.text()).includes(recvText);
    await page.size(1280, 800);
    const gRestored = await page.waitGeometry((x) => x.columns === gBefore.columns && x.rows === gBefore.rows && fits(x));
    await sleep(100);
    const keptRestored = (await page.text()).includes(recvText);
    ok("live session: resize updates rows/cols and keeps the selected message visible",
      gSmall.columns < gBefore.columns && gSmall.rows < gBefore.rows && fits(gSmall) && keptSmall &&
      gRestored.columns === gBefore.columns && gRestored.rows === gBefore.rows && fits(gRestored) && keptRestored,
      `${sizeNote(gBefore)} -> ${sizeNote(gSmall)} -> ${sizeNote(gRestored)}, kept=${keptSmall}/${keptRestored}`);
    await page.screenshot("9b-step12-live.png");

    // Step 10 (Candidate 3 parts 3, 4, 5, 7):
    // 1. Draft flushed immediately on visibilitychange(hidden) (before the idle save) and survives reload.
    const openStep12Room = async () => {
      await page.key("k", "KeyK", 75, 2);
      await sleep(100);
      await page.type("Step 12 Check");
      const foundRoom = await page.waitFor(
        (t) => t.split("\n").slice(2).some((l) => l.slice(0, 26).includes("Step 12 Check")),
        "Step 12 Check after reload",
        30000,
      );
      if (foundRoom) await page.key("Enter", "Enter", 13);
      return foundRoom && await page.waitFor(
        (t) => t.split("\n")[0].includes("Step 12 Check"),
        "Step 12 Check opened after reload",
        30000,
      );
    };
    await page.key("3", "Digit3", 51, 1);
    await sleep(50);
    const visDraft = `s10vis-${Date.now()}`;
    await page.type(visDraft);
    await page.waitText(visDraft, 5000);
    await page.eval(`(() => {
      Object.defineProperty(document, "hidden", { configurable: true, get: () => true });
      document.dispatchEvent(new Event("visibilitychange"));
      return true;
    })()`);
    await sleep(200);
    await page.navigate(sessionUrl);
    await page.waitFor(synced, "synced after visibilitychange draft flush", 60000);
    await afterStart(page, "alice");
    const visRoomReopened = await openStep12Room();
    const visDraftRestored = visRoomReopened && await page.waitText(visDraft, 10000);
    ok("visibilitychange(hidden) flushes typed draft immediately (survives reload before the idle save)",
      visDraftRestored, `draft=${visDraft}`);

    // 2. Draft flushed immediately on pagehide (before the idle save) and survives reload.
    await page.key("3", "Digit3", 51, 1);
    await sleep(50);
    const phSuffix = "-ph";
    await page.type(phSuffix);
    const phDraft = `${visDraft}${phSuffix}`;
    await page.waitText(phDraft, 5000);
    await page.eval(`window.dispatchEvent(new PageTransitionEvent("pagehide", { persisted: false }))`);
    await sleep(200);
    await page.navigate(sessionUrl);
    await page.waitFor(synced, "synced after pagehide draft flush", 60000);
    await afterStart(page, "alice");
    const phRoomReopened = await openStep12Room();
    const phDraftRestored = phRoomReopened && await page.waitText(phDraft, 10000);
    ok("pagehide flushes typed draft immediately (survives reload before the idle save)",
      phDraftRestored, `draft=${phDraft}`);

    // 2b. A real reload a moment after typing, before the idle save and with no
    // pause after the page's own beforeunload and pagehide: the draft is still there.
    await page.key("3", "Digit3", 51, 1);
    await sleep(50);
    const reloadSuffix = "-rl";
    await page.type(reloadSuffix);
    const reloadDraft = `${phDraft}${reloadSuffix}`;
    await page.waitText(reloadDraft, 5000);
    await page.navigate(sessionUrl);
    await page.waitFor(synced, "synced after a reload right after typing", 60000);
    await afterStart(page, "alice");
    const reloadRoomReopened = await openStep12Room();
    const reloadDraftRestored = reloadRoomReopened && await page.waitText(reloadDraft, 10000);
    ok("a draft typed a moment before a reload survives it (stored at beforeunload)",
      reloadDraftRestored, `draft=${reloadDraft}`);

    // 2c. A reload opens the room that was open, whichever has the newest message (phone
    // finding F16): two rooms, of which one at most is on top of the list.
    const reopened = [];
    for (const name of ["Test Lounge", "Step 12 Check"]) {
      await page.key("k", "KeyK", 75, 2);
      await sleep(100);
      await page.type(name);
      await page.waitFor((t) => t.split("\n").slice(2).some((l) => l.slice(0, 26).includes(name)),
        `${name} in the filtered list`, 30000);
      await page.key("Enter", "Enter", 13);
      const opened = await page.waitFor((t) => t.split("\n")[0].includes(name), `${name} opened`, 30000);
      await page.navigate(sessionUrl);
      await page.waitFor(synced, `synced after a reload in ${name}`, 60000);
      await afterStart(page, "alice");
      reopened.push(opened && await page.waitFor((t) => t.split("\n")[0].includes(name),
        `${name} open again after the reload`, 10000));
    }
    ok("a reload opens the room that was open before", reopened.every(Boolean), JSON.stringify(reopened));
    // Clear the draft so it does not linger: once it has come back, and after a look at it
    // (see the session part's draft of the stopped page).
    if (await page.waitText(phDraft, 5000)) await sleep(1000);
    await page.key("3", "Digit3", 51, 1);
    await sleep(50);
    await page.key("c", "KeyC", 67, 2);
    await page.waitGone(phDraft, 5000);
    await sleep(1600);

    // 3. Sync nudge on return from background (visibilitychange visible, online, pageshow non-persisted):
    //    leaves a healthy running sync (< 10 s since last response) alone, restarts a stale sync
    //    (>= 10 s without a response), and rate-limits bursts.
    //    One SyncService stop+start keeps `pos` on both sliding-sync connections and puts
    //    RoomListService (`conn_id: "room-list"`) through Terminated -> Recovering (timeout=0,
    //    Selective 0..=19) -> Running (timeout=0 Growing(100) batch(es), then steady timeout=30000),
    //    while EncryptionSyncService (`conn_id: "encryption"`, no lists) always uses timeout=30000.
    //    Steady-state server replies only trigger timeout=30000 follow-ups, so counting room-list
    //    recovery starts and in-flight AbortErrors distinguishes 0 / 1 / 2+ restarts regardless of
    //    how quickly the homeserver answers long-polls.
    const summarizeSyncPhase = (log, phase) => {
      const started = log.filter((e) => e.phase === phase);
      const abortedInPhase = log.filter((e) => e.abortedInPhase === phase).length;
      const selfAborted = started.filter((e) => e.aborted && e.abortedInPhase === phase).length;
      const timeout0 = started.filter((e) => e.timeout0).length;
      const longPoll = started.filter((e) => !e.timeout0).length;
      const roomList = started.filter((e) => e.connId === "room-list" || e.timeout0);
      let recoveryStarts = 0;
      let inRecovery = false;
      let recoverySteps = 0;
      let prevEnd = null;
      for (const e of roomList) {
        if (e.timeout0) {
          const curEnd = Array.isArray(e.ranges) && Array.isArray(e.ranges[0])
            ? Number(e.ranges[0][1])
            : null;
          // Within one recovery: step 1 is Selective [0,19], step 2 is Growing(100) batch 1,
          // and any step 3+ only occurs if N > 100 rooms (previous end >= 99, strictly growing).
          const isGrowingContinuation = inRecovery && (
            recoverySteps < 2
            || (prevEnd !== null && prevEnd >= 99 && curEnd !== null && curEnd > prevEnd)
          );
          if (!isGrowingContinuation) {
            recoveryStarts += 1;
            inRecovery = true;
            recoverySteps = 1;
          } else {
            recoverySteps += 1;
          }
          prevEnd = curEnd;
          if (e.aborted && e.abortedInPhase === phase) {
            inRecovery = false;
            recoverySteps = 0;
            prevEnd = null;
          }
        } else {
          inRecovery = false;
          recoverySteps = 0;
          prevEnd = null;
        }
      }
      const steadyRoomList = roomList.some((e) => !e.timeout0);
      const encLongPolls = started.filter((e) => e.connId === "encryption" && !e.timeout0).length;
      const allHavePos = started.every((e) => e.hasPos);
      // Which went without one, for the message: connection, timeout, answered or aborted.
      const noPos = started.filter((e) => !e.hasPos)
        .map((e) => `${e.connId ?? "?"}:${e.timeout}:${e.ok ? "ok" : e.aborted ? "ab" : "-"}`).join(",");
      return {
        total: started.length,
        timeout0,
        longPoll,
        recoveryStarts,
        abortedInPhase,
        selfAborted,
        steadyRoomList,
        encLongPolls,
        allHavePos,
        noPos,
      };
    };
    const readSyncPhase = async (phase) => {
      const log = await page.eval(`(async () => {
        const s = window.__syncNudge;
        if (s && s.pendingParses.length) await Promise.all(s.pendingParses.splice(0));
        return s ? s.log : [];
      })()`);
      return summarizeSyncPhase(log, phase);
    };
    await page.eval(`(() => {
      const state = window.__syncNudge = {
        phase: "init",
        respAt: Date.now(),
        log: [],
        pendingParses: [],
      };
      const origFetch = window.fetch.bind(window);
      window.__origSyncFetch = origFetch;
      window.fetch = function (input, init) {
        const url = typeof input === "string" ? input : (input && input.url) || "";
        if (url.includes("/_matrix/client/") && url.includes("/sync")) {
          const params = new URL(url, location.href).searchParams;
          const timeout = params.get("timeout");
          const entry = {
            phase: state.phase,
            at: Date.now(),
            timeout,
            timeout0: timeout === "0",
            hasPos: params.has("pos"),
            connId: timeout === "0" ? "room-list" : null,
            ranges: null,
            aborted: false,
            abortedInPhase: null,
            ok: false,
          };
          state.log.push(entry);
          const recordBody = (body) => {
            if (!body || typeof body !== "object") return;
            if (typeof body.conn_id === "string") entry.connId = body.conn_id;
            const r = body.lists && body.lists.all_rooms && body.lists.all_rooms.ranges;
            if (Array.isArray(r)) entry.ranges = r;
          };
          try {
            if (typeof Request !== "undefined" && input instanceof Request) {
              const p = input.clone().json().then(recordBody, () => {});
              state.pendingParses.push(p);
            } else if (init && typeof init.body === "string") {
              recordBody(JSON.parse(init.body));
            } else if (init && ArrayBuffer.isView(init.body)) {
              recordBody(JSON.parse(new TextDecoder().decode(init.body)));
            }
          } catch {}
          const sig = (input && input.signal) || (init && init.signal) || null;
          return origFetch(input, init).then((res) => {
            if (res && res.ok) {
              entry.ok = true;
              state.respAt = Date.now();
            }
            return res;
          }, (err) => {
            if (err && err.name === "AbortError" && !(sig && sig.reason === "reqwest::errors::TimedOut")) {
              entry.aborted = true;
              entry.abortedInPhase = state.phase;
            }
            throw err;
          });
        }
        return origFetch(input, init);
      };
      return true;
    })()`);
    // Quiet since the last answer the page saw. A request that starts also follows an
    // answer on its connection: one to a request made before this watch began, which
    // the app counts but the watch did not see.
    const syncQuietFor = `(() => { const s = window.__syncNudge;
      return Date.now() - Math.max(s.respAt, ...s.log.map((e) => e.at)); })()`;
    let fresh, burst, cooldown, second;
    let encPos = false;
    let encPosWait = 0;
    let encPosSinceLoad = 0;
    try {
      await sleep(2200);
      await page.eval(`window.__syncNudge.phase = "fresh"; true`);
      await page.eval(`(() => {
        Object.defineProperty(document, "hidden", { configurable: true, get: () => false });
        document.dispatchEvent(new Event("visibilitychange"));
        window.dispatchEvent(new Event("online"));
        window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: false }));
        return true;
      })()`);
      await sleep(400);
      fresh = await readSyncPhase("fresh");

      await page.eval(`window.__syncNudge.phase = "wait1"; true`);
      // A restart keeps the `pos` a connection has. After a load the encryption connection's
      // first request has none, and the server may hold it for its whole long poll (30 s)
      // when there is nothing to say: until that answer, every restart sends it without one
      // again, and there is nothing to keep. So the check goes on once that connection's
      // requests carry a `pos`, counting the quiet time from the answer that gave it.
      const encPosFrom = Date.now();
      while (Date.now() - encPosFrom < 45000) {
        const seen = await page.eval(`(async () => {
          const s = window.__syncNudge;
          if (s.pendingParses.length) await Promise.all(s.pendingParses.splice(0));
          const first = s.log.find((e) => e.connId === "encryption" && e.hasPos);
          if (!first) return null;
          s.respAt = Math.max(s.respAt, first.at);
          return Math.round(performance.now() - (Date.now() - first.at));
        })()`);
        if (seen !== null) {
          encPos = true;
          encPosSinceLoad = seen;
          break;
        }
        await sleep(250);
      }
      encPosWait = Date.now() - encPosFrom;
      for (let i = 0; i < 50; i += 1) {
        if ((await page.eval(syncQuietFor)) >= 11000) break;
        await sleep(500);
      }

      await page.eval(`window.__syncNudge.phase = "burst"; true`);
      const burstAt = Date.now();
      await page.eval(`(() => {
        Object.defineProperty(document, "hidden", { configurable: true, get: () => false });
        document.dispatchEvent(new Event("visibilitychange"));
        window.dispatchEvent(new Event("online"));
        return true;
      })()`);
      // Fire pageshow 80 ms later inside the same burst so a broken rate limit cannot hide a
      // second restart behind same-tick IndexedDB cancellation before window.fetch runs.
      await sleep(80);
      await page.eval(`window.dispatchEvent(new PageTransitionEvent("pageshow", { persisted: false })); true`);
      while (Date.now() - burstAt < 1100) {
        const snap = await readSyncPhase("burst");
        if (snap.steadyRoomList && snap.encLongPolls >= 1 && Date.now() - burstAt >= 400) break;
        await sleep(50);
      }
      await sleep(300);
      burst = await readSyncPhase("burst");

      await page.eval(`window.__syncNudge.phase = "cooldown"; true`);
      await page.eval(`window.dispatchEvent(new Event("online")); true`);
      await sleep(300);
      cooldown = await readSyncPhase("cooldown");

      await page.eval(`window.__syncNudge.phase = "wait2"; true`);
      for (let i = 0; i < 50; i += 1) {
        if ((await page.eval(syncQuietFor)) >= 11000) break;
        await sleep(500);
      }

      await page.eval(`window.__syncNudge.phase = "second"; true`);
      const secondAt = Date.now();
      await page.eval(`window.dispatchEvent(new Event("online")); true`);
      while (Date.now() - secondAt < 3000) {
        const snap = await readSyncPhase("second");
        if (snap.steadyRoomList && snap.encLongPolls >= 1 && Date.now() - secondAt >= 400) break;
        await sleep(50);
      }
      second = await readSyncPhase("second");
    } finally {
      await page.eval(`if (window.__origSyncFetch) { window.fetch = window.__origSyncFetch; } true`).catch(() => {});
    }
    const fmtPhase = (s) => `rec=${s.recoveryStarts}/t0=${s.timeout0}/ab=${s.abortedInPhase}/selfAb=${s.selfAborted}/tot=${s.total}`;
    ok("sync nudge on visibilitychange/online/pageshow restarts stale sync without disturbing fresh sync",
      fresh.recoveryStarts === 0 && fresh.timeout0 === 0 && fresh.abortedInPhase === 0 &&
      burst.recoveryStarts === 1 && burst.selfAborted === 0 && burst.abortedInPhase <= 2 &&
      encPos && burst.steadyRoomList && burst.encLongPolls >= 1 && burst.allHavePos &&
      cooldown.recoveryStarts === 0 && cooldown.timeout0 === 0 && cooldown.abortedInPhase === 0 &&
      second.recoveryStarts === 1 && second.selfAborted === 0 &&
      second.abortedInPhase >= 1 && second.abortedInPhase <= 2 &&
      second.steadyRoomList && second.encLongPolls >= 1 && second.allHavePos,
      `encPos=${encPos} (waited ${encPosWait} ms, ${encPosSinceLoad} ms after the load), fresh(${fmtPhase(fresh)}), burst(${fmtPhase(burst)}, steady=${burst.steadyRoomList}, enc=${burst.encLongPolls}, pos=${burst.allHavePos} [${burst.noPos}]), cooldown(${fmtPhase(cooldown)}), second(${fmtPhase(second)}, steady=${second.steadyRoomList}, enc=${second.encLongPolls}, pos=${second.allHavePos} [${second.noPos}])`);

    // Leave & forget Step 12 Check before logging out so the token is still valid, then
    // trigger an unread message in Test Lounge (so BadgeSync goes > 0) and cleanly log
    // out the Step 12 live session (verifying setAppBadge > 0 and clearAppBadge on logout).
    await page.eval(`(() => {
      window.__s12Logout = 1;
      window.__s12Badges = [];
      sessionStorage.removeItem("__s12_badge_cleared");
      navigator.setAppBadge = (n) => {
        window.__s12Badges.push(n);
        return Promise.resolve();
      };
      navigator.clearAppBadge = () => {
        sessionStorage.setItem("__s12_badge_cleared", "1");
        return Promise.resolve();
      };
      return true;
    })()`);
    let badgeRoomId = null;
    let badgeDiag = { roomMade: false, joinOk: null, sendOk: null, title: "" };
    if (bobToken && step12AliceToken) {
      const createdBadge = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
        name: "Step 10 Badge Check",
        preset: "public_chat",
      });
      badgeRoomId = createdBadge.data?.room_id ?? null;
      badgeDiag.roomMade = badgeRoomId !== null;
      if (badgeRoomId) {
        const encBadge = encodeURIComponent(badgeRoomId);
        const j = await cs("POST", `/_matrix/client/v3/join/${encBadge}`, step12AliceToken, {}).catch(() => ({ ok: false }));
        badgeDiag.joinOk = j.ok;
        const s = await cs("PUT", `/_matrix/client/v3/rooms/${encBadge}/send/m.room.message/s12badge-${Date.now()}`, bobToken, {
          msgtype: "m.text",
          body: "badge-unread-ping",
        });
        badgeDiag.sendOk = s.ok;
      }
    }
    let gotUnreadBadge = false;
    for (let i = 0; i < 200; i++) {
      const badges = await page.eval("window.__s12Badges.slice()");
      if (badges.some((n) => n > 0)) {
        gotUnreadBadge = true;
        break;
      }
      await sleep(100);
    }
    badgeDiag.title = await page.title();
    if (badgeRoomId && step12AliceToken) {
      const encBadge = encodeURIComponent(badgeRoomId);
      await cs("POST", `/_matrix/client/v3/rooms/${encBadge}/leave`, step12AliceToken, {}).catch(() => {});
      await cs("POST", `/_matrix/client/v3/rooms/${encBadge}/forget`, step12AliceToken, {}).catch(() => {});
    }
    if (badgeRoomId && bobToken) {
      const encBadge = encodeURIComponent(badgeRoomId);
      await cs("POST", `/_matrix/client/v3/rooms/${encBadge}/leave`, bobToken, {}).catch(() => {});
      await cs("POST", `/_matrix/client/v3/rooms/${encBadge}/forget`, bobToken, {}).catch(() => {});
    }
    if (step12Room && step12AliceToken) {
      const encRoom = encodeURIComponent(step12Room);
      await cs("POST", `/_matrix/client/v3/rooms/${encRoom}/leave`, step12AliceToken, {}).catch(() => {});
      await cs("POST", `/_matrix/client/v3/rooms/${encRoom}/forget`, step12AliceToken, {}).catch(() => {});
      step12AliceToken = "";
    }
    await logOut(page);
    for (let i = 0; i < 300; i++) {
      await sleep(100);
      if ((await page.eval("document.readyState === 'complete' && window.__s12Logout === undefined").catch(() => false)) === true) {
        break;
      }
    }
    await page.waitText("Log in to Matrix", 60000);
    const logoutClearedBadge = await page.eval(`(() => {
      const v = sessionStorage.getItem("__s12_badge_cleared");
      sessionStorage.removeItem("__s12_badge_cleared");
      return { cleared: v === "1", note: sessionStorage.getItem("mr.note"), hs: localStorage.getItem("mr.homeserver") };
    })()`);
    ok("live session calls setAppBadge on unread and clearAppBadge before reload on logout (mr.note null, mr.homeserver kept)",
      gotUnreadBadge && logoutClearedBadge.cleared === true && logoutClearedBadge.note === null &&
      typeof logoutClearedBadge.hs === "string" && logoutClearedBadge.hs.length > 0,
      JSON.stringify({ gotUnreadBadge, ...logoutClearedBadge, ...badgeDiag }));

    // Task 144 item 8(a): Recovery key field on a phone — tapping the key bar's Paste key
    // with clipboard permission granted pastes the recovery key into #field-secret.
    const bobUserId = bobLogin.data?.user_id ?? "";
    let setFakeRecKey = false;
    if (bobToken && bobUserId) {
      const encBob = encodeURIComponent(bobUserId);
      const prevRec = await cs("GET", `/_matrix/client/v3/user/${encBob}/account_data/m.secret_storage.default_key`, bobToken);
      if (!prevRec.data?.key) {
        const putRes = await cs("PUT", `/_matrix/client/v3/user/${encBob}/account_data/m.secret_storage.default_key`, bobToken, {
          key: "smoke-task144-rec-key",
        });
        setFakeRecKey = putRes.ok;
      }
    }
    const recPhone = await Page.open("phone-recovery-paste", null, 390, 844);
    try {
      await recPhone.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
      await recPhone.size(390, 844, true);
      await send("Browser.grantPermissions", {
        permissions: ["clipboardReadWrite", "clipboardSanitizedWrite"],
        origin: new URL(sessionUrl).origin,
        browserContextId: recPhone.browserContextId,
      });
      await recPhone.navigate(sessionUrl);
      await recPhone.waitText("Log in to Matrix", 20000);
      await recPhone.clearField();
      await recPhone.type(homeserver);
      await recPhone.key("Tab", "Tab", 9);
      await recPhone.type("bob");
      await recPhone.key("Tab", "Tab", 9);
      await recPhone.type("bobpass");
      // Marks the element the password was typed into, for the check of the key's below.
      const passwordMarked = await recPhone.eval(`(() => {
        const s = document.getElementById('field-secret');
        if (s?.type !== 'password') return false;
        s.__mrWasPassword = true;
        return true;
      })()`);
      await recPhone.key("Enter", "Enter", 13);
      const bobReady = await recPhone.waitFor(
        (t) => t.includes("Unlock encrypted history") || isSyncedScreen(t, false),
        "bob synced or recovery prompt on phone",
        60000,
      );
      if (bobReady) {
        let openedRecovery = await recPhone.waitFor(
          (t) => t.includes("Unlock encrypted history") && t.includes("Recovery key"),
          "recovery key modal",
          15000,
        );
        if (!openedRecovery) {
          await recPhone.pressBar("palette", 40);
          await recPhone.waitText("Command palette", 10000);
          await recPhone.type("Key backup");
          await recPhone.key("Enter", "Enter", 13);
          await recPhone.waitText("Key backup and recovery", 10000);
          const enterKeyPt = await recPhone.find("Enter recovery key");
          if (enterKeyPt) await recPhone.tap(enterKeyPt[0], enterKeyPt[1], 41);
          openedRecovery = await recPhone.waitFor(
            (t) => t.includes("Unlock encrypted history") && t.includes("Recovery key"),
            "recovery key modal via Key backup",
            5000,
          );
        }
        const recKb = await recPhone.keybarState();
        const recField = openedRecovery ? await recPhone.fieldState() : null;
        // Chrome offers to save as a password what is typed into an element that once was a
        // password field, whatever its type is now.
        const keyInFresh = await recPhone.eval(`(() => {
          const s = document.getElementById('field-secret');
          return s ? { type: s.type, wasPassword: s.__mrWasPassword === true } : null;
        })()`);
        ok("phone Recovery key: its field was never a password field (a browser would offer to save the key)",
          passwordMarked && openedRecovery && keyInFresh?.type === "text" && !keyInFresh.wasPassword,
          JSON.stringify({ passwordMarked, openedRecovery, keyInFresh }));
        if (openedRecovery) {
          await recPhone.screenshot("6g-phone-recovery-keybar.png");
        }
        const sampleKey = "EsTx 1234 ABCD EFGH";
        noted.recoveryKey(sampleKey);
        let pastedVal = "";
        let gridHasKey = false;
        if (openedRecovery && recKb.keys?.paste) {
          await recPhone.eval(`navigator.clipboard.writeText(${JSON.stringify(sampleKey)})`);
          // The window opened by itself, over the message box: the key bar rests for 700 ms.
          await sleep(1000);
          await recPhone.pressBar("paste", 42);
          await sleep(200);
          pastedVal = await recPhone.eval("document.getElementById('field-secret')?.value ?? ''");
          gridHasKey = (await recPhone.text()).includes("1234 ABCD EFGH");
        }
        ok("phone Recovery key (Task 144 item 8): Paste key reads clipboard and fills Recovery key field (autocomplete=off, PM-ignore attrs)",
          openedRecovery && (recKb.paste?.label === "Pst" || recKb.paste?.label === "Paste") && recKb.pasteGap >= 1 &&
          recKb.arrowWidths.every((w) => w === 3) && recKb.arrowGaps.every((g) => g >= 1) &&
          recField?.mountedCount === 1 && recField?.sec?.type === "text" &&
          recField?.sec?.autocomplete === "off" && recField?.sec?.data1pIgnore === true &&
          recField?.sec?.dataLpIgnore === "true" && recField?.sec?.dataBwIgnore === "true" &&
          pastedVal === sampleKey && gridHasKey,
          `opened=${openedRecovery}, pasteKey=${recKb.paste?.label}, gap=${recKb.pasteGap}, sec=${JSON.stringify(recField?.sec)}, secretMatched=${pastedVal === sampleKey}, gridHasKey=${gridHasKey}`);
        // Task 181: "Paste text" button at the bottom of the Recovery key popup runs
        // navigator.clipboard.readText() inside the tap's user activation, fills the field,
        // and keeps #field-secret focused (A3).
        const sampleKey2 = "EsTx 5678 WXYZ";
        noted.recoveryKey(sampleKey2);
        let pasteBtnFound = false;
        let pasteBtnActive = false;
        let pasteBtnVal = "";
        let pasteBtnGrid = false;
        let pasteBtnFocusBefore = "";
        let pasteBtnFocusAfter = "";
        if (openedRecovery) {
          await recPhone.key("u", "KeyU", 85, 2); // Ctrl-U clears the field before testing the button
          await sleep(150);
          pasteBtnFocusBefore = await recPhone.eval("document.activeElement?.id ?? ''");
          if (pasteBtnFocusBefore !== "field-secret") {
            const recFieldPt = await recPhone.find("Recovery key");
            if (recFieldPt) {
              await recPhone.tap(recFieldPt[0] + 40, recFieldPt[1], 44);
              await sleep(100);
              pasteBtnFocusBefore = await recPhone.eval("document.activeElement?.id ?? ''");
            }
          }
          await recPhone.eval(`(() => {
            window.__mrRecPasteActive = false;
            const orig = navigator.clipboard.readText.bind(navigator.clipboard);
            navigator.clipboard.readText = () => {
              window.__mrRecPasteActive = !!(navigator.userActivation && navigator.userActivation.isActive);
              return Promise.resolve(${JSON.stringify(sampleKey2)});
            };
            window.__mrRecRestoreClip = () => { navigator.clipboard.readText = orig; };
            return true;
          })()`);
          const pasteBtn = await recPhone.find("Paste text");
          pasteBtnFound = !!pasteBtn;
          if (pasteBtn) {
            await recPhone.tap(pasteBtn[0], pasteBtn[1], 45);
            await sleep(250);
            pasteBtnActive = await recPhone.eval("window.__mrRecPasteActive === true");
            pasteBtnVal = await recPhone.eval("document.getElementById('field-secret')?.value ?? ''");
            pasteBtnGrid = (await recPhone.text()).includes("5678 WXYZ");
            pasteBtnFocusAfter = await recPhone.eval("document.activeElement?.id ?? ''");
          }
          await recPhone.eval("window.__mrRecRestoreClip && window.__mrRecRestoreClip(); true");
        }
        ok("phone Recovery key (Task 181): Paste text button at bottom of popup reads clipboard in gesture, fills field, and keeps #field-secret focused",
          openedRecovery && pasteBtnFound && pasteBtnActive && pasteBtnVal === sampleKey2 && pasteBtnGrid &&
          pasteBtnFocusBefore === "field-secret" && pasteBtnFocusAfter === "field-secret",
          `found=${pasteBtnFound}, active=${pasteBtnActive}, matched=${pasteBtnVal === sampleKey2}, grid=${pasteBtnGrid}, focus=${pasteBtnFocusBefore}->${pasteBtnFocusAfter}`);
        // Step 10 bfcache audit: pagehide immediately wipes #field-secret in the DOM.
        let secretWipedOnHide = false;
        if (openedRecovery && pasteBtnVal === sampleKey2) {
          secretWipedOnHide = (await recPhone.eval(`(() => {
            window.dispatchEvent(new PageTransitionEvent("pagehide", { persisted: true }));
            return document.getElementById("field-secret")?.value ?? "nonempty";
          })()`)) === "";
        }
        ok("bfcache audit: pagehide immediately wipes #field-secret in the DOM",
          openedRecovery && secretWipedOnHide,
          `wiped=${secretWipedOnHide}`);
        await recPhone.pressBar("esc", 43);
        await sleep(150);
        await recPhone.eval("window.__recLogout = 1");
        await logOut(recPhone, () => recPhone.pressBar("palette", 44));
        for (let i = 0; i < 150; i++) {
          await sleep(100);
          if ((await recPhone.eval("document.readyState === 'complete' && window.__recLogout === undefined").catch(() => false)) === true) {
            break;
          }
        }
        await recPhone.waitText("Log in to Matrix", 30000);
      } else {
        ok("phone Recovery key (Task 144 item 8): Paste key reads clipboard and fills Recovery key field",
          false, "bob failed to sync");
      }
    } finally {
      await recPhone.close();
      if (setFakeRecKey && bobToken && bobUserId) {
        const encBob = encodeURIComponent(bobUserId);
        await cs("PUT", `/_matrix/client/v3/user/${encBob}/account_data/m.secret_storage.default_key`, bobToken, {}).catch(() => {});
      }
    }
  } finally {
    if (step12Room) {
      const encRoom = encodeURIComponent(step12Room);
      if (step12AliceToken) {
        await cs("POST", `/_matrix/client/v3/rooms/${encRoom}/leave`, step12AliceToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encRoom}/forget`, step12AliceToken, {}).catch(() => {});
      }
      if (bobToken) {
        await cs("POST", `/_matrix/client/v3/rooms/${encRoom}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encRoom}/forget`, bobToken, {}).catch(() => {});
      }
    }
    if (bobToken) {
      await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
    }
  }
}
