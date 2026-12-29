// A phone with real accounts, three of them: login, the find bar, emoji, sessions, addresses,
// verification. A phone in the demo is in touch.mjs, text-field.mjs and typing.mjs.

import { info, noted, ok, sessionUrl, sleep } from "./driver/run.mjs";
import { eventListeners } from "./driver/devtools.mjs";
import { Page } from "./driver/page.mjs";
import { fillInLogin, isSyncedScreen, KEPT, keptBy, putAwayOffers, WINDOW_READ } from "./driver/login.mjs";
import { ask, createRoom, joinRoom, sendMessage } from "./driver/server.mjs";
import { leaveAndLogOut, logInAtServer, newAccount } from "./driver/accounts.mjs";
import { switchToRoom } from "./driver/chat.mjs";
import {
  findCenter, focusComposer, hasRoomHeader, loginViaUi, openPaletteAndPick, pollEval,
  setPhoneMetrics, tapText, touchId,
} from "./driver/phone.mjs";
import { setUpRecoveryOn } from "./driver/recovery.mjs";
import { bigEmojiAndAnimation, emojiSheetOverPhoto } from "./phone-live-pictures.mjs";
import { firstContact, typingOn } from "./phone-live-verification.mjs";

// Three new accounts for this run: a phone with two sessions, somebody who writes to it, and
// somebody on a computer who has never met it.
export async function phoneLive() {
  const runTag = `${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 6)}`;
  const aUser = `ph_a_${runTag}`;
  const bUser = `ph_b_${runTag}`;
  const cUser = `ph_c_${runTag}`;
  const phPass = `ph_${runTag}_pw9`;
  const phAliasLocal = `ph-al-${runTag}`;
  noted.named("room", phAliasLocal);

  let [aTmp, bTmp, cTmp, spare] = [{}, {}, {}, {}];
  let [alphaId, betaId, cLobbyId] = ["", "", ""];
  let aPage = null;
  let cPage = null;

  try {
    aTmp = await newAccount(aUser, phPass, "smoke phone setup A");
    bTmp = await newAccount(bUser, phPass, "smoke phone setup B");
    cTmp = await newAccount(cUser, phPass, "smoke phone setup C");

    // Pre-create Room 2 ("Phone Beta") first, then Room 1 ("Phone Alpha") with a newer
    // message from ph_b so "Phone Alpha" sorts above "Phone Beta".
    betaId = await createRoom(aTmp.access_token, "Phone Beta");
    await sendMessage(aTmp.access_token, betaId, { msgtype: "m.text", body: "beta ready" });
    alphaId = await createRoom(aTmp.access_token, "Phone Alpha", { invite: [bTmp.user_id] });
    await joinRoom(bTmp.access_token, alphaId);
    await sendMessage(bTmp.access_token, alphaId, { msgtype: "m.text", body: "alpha latest" });
    cLobbyId = await createRoom(cTmp.access_token, "C Lobby");

    const setupOk = !!(alphaId && betaId && cLobbyId);
    ok("phone-live setup: three throwaway accounts and isolated rooms created", setupOk,
      `rooms=${!!alphaId}/${!!betaId}/${!!cLobbyId}`);

    await cancelledLogin({ aUser, phPass });

    aPage = await Page.open("phone-a", null, 390, 844);
    await reloadKeepsRoomAndDraft({ aPage, aUser, phPass, runTag });
    await findBarAndPalette(aPage);
    await emojiSheetOverPhoto({ aPage, bTmp, alphaId });
    await bigEmojiAndAnimation({ aPage, bTmp, alphaId });
    spare = await logInAtServer(aUser, phPass, "Phone Spare");
    await sessionsWindow(aPage);
    await roomSettings({ aPage, aTmp, alphaId, phAliasLocal });

    cPage = await Page.open("phone-c-desktop", null, 1280, 800);
    await firstContact({ aPage, aTmp, cPage, cTmp, cUser, phPass });
    await typingOn({ cPage, cTmp, cUser, phPass });
  } finally {
    if (cPage) await cPage.close().catch(() => {});
    if (aPage) await aPage.close().catch(() => {});
    await leaveAndLogOut(spare.access_token);
    await leaveAndLogOut(aTmp.access_token, [alphaId, betaId]);
    await leaveAndLogOut(bTmp.access_token, [alphaId]);
    await leaveAndLogOut(cTmp.access_token, [cLobbyId]);
  }
}

// A login that is cancelled while the server still answers: it is logged out again, and no session
// is saved.
async function cancelledLogin({ aUser, phPass }) {
  const cancelPage = await Page.open("phone-phone-cancel", null, 390, 844);
  let cancelFetchEntry = null;
  let cancelReqEntry = null;
  let cancelRespEntry = null;
  let cancelPausedId = null;
  let cancelLoginFinishedId = null;
  let cancelLogoutStatus = null;
  const cancelLogoutIds = new Set();
  const cancelLoginIds = new Set();
  try {
    await setPhoneMetrics(cancelPage, 390, 844);
    await cancelPage.navigate(sessionUrl);
    await cancelPage.waitText("Log in to Matrix", 60000);
    cancelReqEntry = {
      method: "Network.requestWillBeSent",
      predicate: (data) => data.sessionId === cancelPage.sessionId,
      resolve: (params) => {
        eventListeners.push(cancelReqEntry);
        try {
          const p = new URL(params.request.url).pathname;
          if (params.request.method === "POST" && p === "/_matrix/client/v3/logout") {
            cancelLogoutIds.add(params.requestId);
          } else if (params.request.method === "POST" && p === "/_matrix/client/v3/login") {
            cancelLoginIds.add(params.requestId);
          }
        } catch {}
      },
    };
    cancelRespEntry = {
      method: "Network.responseReceived",
      predicate: (data) => data.sessionId === cancelPage.sessionId,
      resolve: (params) => {
        eventListeners.push(cancelRespEntry);
        if (cancelLogoutIds.has(params.requestId)) {
          cancelLogoutStatus = params.response.status;
        } else if (cancelLoginIds.has(params.requestId)) {
          cancelLoginFinishedId = params.requestId;
        }
      },
    };
    cancelFetchEntry = {
      method: "Fetch.requestPaused",
      predicate: (data) => data.sessionId === cancelPage.sessionId,
      resolve: (params) => {
        eventListeners.push(cancelFetchEntry);
        let isPostLogin = false;
        try {
          isPostLogin = params.request.method === "POST" &&
            new URL(params.request.url).pathname === "/_matrix/client/v3/login";
        } catch {}
        if (isPostLogin && !cancelPausedId) {
          cancelPausedId = params.requestId;
        } else {
          cancelPage.cmd("Fetch.continueRequest", { requestId: params.requestId }).catch(() => {});
        }
      },
    };
    eventListeners.push(cancelReqEntry, cancelRespEntry, cancelFetchEntry);
    await cancelPage.cmd("Fetch.enable", {
      patterns: [{ urlPattern: "*/_matrix/client/v3/login*", requestStage: "Request" }],
    });
    await fillInLogin(cancelPage, aUser, phPass);
    const captured = await pollEval(() => !!cancelPausedId, 20000, 50);
    await sleep(100);
    // Cancel in-flight login with Esc.
    await cancelPage.key("Escape", "Escape", 27);
    const formBack = await cancelPage.waitFor(
      (t) => t.includes("Log in to Matrix") && t.includes("Enter continue"),
      "login form usable again after Esc",
      5000,
    );
    if (cancelPausedId) {
      // Nothing is asked for an account whose login is not kept: a request that the server
      // refuses after the logout would be a failure of this suite.
      await cancelPage.cmd("Fetch.continueRequest", { requestId: cancelPausedId }).catch(() => {});
    }
    await cancelPage.cmd("Fetch.disable").catch(() => {});
    const sawLogout = await pollEval(() => cancelLogoutStatus !== null, 20000, 50);
    if (cancelLoginFinishedId) {
      const bodyRes = await cancelPage.cmd("Network.getResponseBody", { requestId: cancelLoginFinishedId }).catch(() => null);
      try {
        const parsed = bodyRes?.body ? JSON.parse(bodyRes.body) : null;
        noted.answered(parsed);
      } catch {}
    }
    await sleep(300);
    await keptBy(cancelPage);
    const cancelSaved = (await cancelPage.eval(KEPT)).record;
    const cancelText = await cancelPage.text();
    ok("phone-live R3: cancelling in-flight login frees form immediately, auto-logs out server session, and saves nothing",
      !!captured && !!formBack && !!sawLogout && cancelLogoutStatus === 200 &&
      !cancelSaved && cancelText.includes("Log in to Matrix"),
      `captured=${!!captured}, formBack=${!!formBack}, logoutStatus=${cancelLogoutStatus}, saved=${cancelSaved}`);
  } finally {
    for (const entry of [cancelFetchEntry, cancelReqEntry, cancelRespEntry]) {
      if (!entry) continue;
      const idx = eventListeners.indexOf(entry);
      if (idx >= 0) eventListeners.splice(idx, 1);
    }
    await cancelPage.cmd("Fetch.disable").catch(() => {});
    await cancelPage.close().catch(() => {});
  }
}

// A reload keeps the room that was open, which is not the topmost, and what was typed in it.
async function reloadKeepsRoomAndDraft({ aPage, aUser, phPass, runTag }) {
  info("phone-live: a reload keeps the room and the draft");
  await aPage.cmd("Page.bringToFront");
  await setPhoneMetrics(aPage, 390, 844);
  const aLogin = await loginViaUi(aPage, aUser, phPass, true);
  const aSyncText = await aPage.text();
  const aRecSetup = await setUpRecoveryOn(aPage, phPass, (x, y) => aPage.tap(x, y, touchId()));

  // Open "Phone Beta" (older / non-topmost), type a draft, reload while watching every
  // frame for a "No rooms yet." flash between splash and "Connecting…", and verify
  // "Phone Beta" + draft survive the reload.
  const betaOpened = await switchToRoom(aPage, "Phone Beta");
  const draft = `ph-draft-${runTag}`;
  await focusComposer(aPage, true);
  await aPage.type(draft);
  const draftShown = await aPage.waitText(draft, 5000);
  await sleep(300);
  const noRoomsWatch = await aPage.cmd("Page.addScriptToEvaluateOnNewDocument", {
    source: `(() => {
      window.__mrSawNoRooms = false;
      const scan = () => {
        if (window.__mrSawNoRooms) return;
        const g = document.getElementById("term_ratzilla_grid");
        if (!g) return;
        if (/no\\s*rooms\\s*yet/i.test(g.textContent || "")) {
          window.__mrSawNoRooms = true;
        }
      };
      const obs = new MutationObserver(scan);
      obs.observe(document, { childList: true, subtree: true, characterData: true });
      scan();
    })();`,
  });
  let reloadedSynced = false;
  let sawNoRoomsFlash = false;
  try {
    await aPage.navigate(sessionUrl);
    reloadedSynced = await aPage.waitFor((t) => isSyncedScreen(t, true), "synced after phone reload", 60000);
    sawNoRoomsFlash = !!(await aPage.eval("window.__mrSawNoRooms"));
  } finally {
    if (noRoomsWatch?.identifier) {
      await aPage.cmd("Page.removeScriptToEvaluateOnNewDocument", {
        identifier: noRoomsWatch.identifier,
      }).catch(() => {});
    }
  }
  ok("phone-live F9: fresh phone login syncs cleanly and reload with a saved session never flashes no rooms yet",
    aLogin.synced && !aSyncText.includes("no rooms yet") && aRecSetup.ok &&
    reloadedSynced && !sawNoRoomsFlash,
    `synced=${aLogin.synced}, noRooms=${aSyncText.includes("no rooms yet")}, reloaded=${reloadedSynced}, sawNoRoomsFlash=${sawNoRoomsFlash}, rec=${aRecSetup.why}`);
  await putAwayOffers(aPage, 3000);
  const reopenedBeta = await aPage.waitFor(
    (t) => hasRoomHeader(t, "Phone Beta"),
    "Phone Beta reopened after reload",
    15000,
  );
  const draftRestored = await aPage.waitFor(
    (t) => t.includes(draft),
    "draft restored after phone reload",
    10000,
  );
  ok("phone-live F16: reload reopens the non-topmost room and restores its draft",
    betaOpened && draftShown && reloadedSynced && reopenedBeta && draftRestored,
    `beta=${betaOpened}, draftShown=${draftShown}, reload=${reloadedSynced}, reopened=${reopenedBeta}, draft=${draftRestored}`);
  // Clear draft cleanly.
  await focusComposer(aPage, true);
  await aPage.key("End", "End", 35);
  await aPage.key("u", "KeyU", 85, 2);
  await sleep(150);
}

// From the find bar to the palette, with the key bar and with Ctrl-P, and "Find a room".
async function findBarAndPalette(aPage) {
  info("phone-live: the find bar and the palette");
  await aPage.cmd("Page.bringToFront");
  const alphaOpened = await switchToRoom(aPage, "Phone Alpha");
  await aPage.key("f", "KeyF", 70, 2);
  const findOpen1 = await aPage.waitFor(
    (t) => t.includes(" Find ") && t.includes("⌕"),
    "find bar",
    6000,
  );
  await aPage.pressBar("palette", touchId());
  const palFromBar = await aPage.waitText("Command palette", 6000);
  await aPage.key("Escape", "Escape", 27);
  const palClosed1 = await aPage.waitGone("Command palette", 6000);
  const alphaStill = await aPage.waitFor((t) => hasRoomHeader(t, "Phone Alpha"), "room intact after Esc", 5000);

  await aPage.key("f", "KeyF", 70, 2);
  const findOpen2 = await aPage.waitFor(
    (t) => t.includes(" Find ") && t.includes("⌕"),
    "find bar (2)",
    6000,
  );
  await aPage.key("p", "KeyP", 80, 2);
  const palFromCtrlP = await aPage.waitText("Command palette", 6000);
  await sleep(80);
  await aPage.type("Find a room");
  const hasFindRoom = await aPage.waitText("Find a room", 6000);
  await aPage.key("Enter", "Enter", 13);
  await aPage.waitGone("Command palette", 6000);
  const findRoomFocus = await pollEval(() => aPage.eval(`(() => {
    const fl = document.getElementById('field-line');
    return !!fl && !fl.hidden && document.activeElement === fl;
  })()`), 5000, 50);
  await aPage.key("Escape", "Escape", 27);
  await sleep(120);
  ok("phone-live F2/R4: find bar yields to palette via key bar ☰ and Ctrl-P, and Find a room keeps #field-line focused",
    alphaOpened && findOpen1 && palFromBar && palClosed1 && alphaStill &&
    findOpen2 && palFromCtrlP && hasFindRoom && !!findRoomFocus,
    JSON.stringify({ alphaOpened, findOpen1, palFromBar, palClosed1, alphaStill, findOpen2, palFromCtrlP, hasFindRoom, findRoomFocus }));
}

// The window with the sessions, upright (390x844) and short and sideways (844x260).
async function sessionsWindow(aPage) {
  info("phone-live: the sessions");
  const sessionsOpened = await openPaletteAndPick(aPage, "Sessions", "Sessions (devices)", true);
  const spareShown = await aPage.waitText("Phone Spare", 15000);
  const upSessionsText = await aPage.text();
  const uprightSessOk = sessionsOpened && spareShown &&
    upSessionsText.includes("Rename") && upSessionsText.includes("Sign out");

  await setPhoneMetrics(aPage, 844, 260);
  await sleep(150);
  const shortSessText = await aPage.text();
  const shortLines = shortSessText.split("\n");
  const selRowIdx = shortLines.findIndex((l) => l.includes("› "));
  const btnRowIdx = shortLines.findIndex((l) => l.includes("Rename") || l.includes("Sign out"));
  const shortSessKept = selRowIdx >= 0 && btnRowIdx > selRowIdx;

  // Select "Phone Spare" and open Sign out confirmation/password step.
  let onSpare = shortLines[selRowIdx]?.includes("Phone Spare") ?? false;
  for (let step = 0; step < 4 && !onSpare; step++) {
    await aPage.key("ArrowDown", "ArrowDown", 40);
    await sleep(100);
    const t = await aPage.text();
    onSpare = t.split("\n").some((l) => l.includes("› ") && l.includes("Phone Spare"));
  }
  if (onSpare) {
    await aPage.key("Delete", "Delete", 46);
  }
  const signOutOpen = await aPage.waitText("Sign out a session", 6000);
  const signOutText = await aPage.text();
  const signOutNamesSpare = signOutOpen && signOutText.includes("Phone Spare");
  await aPage.key("Escape", "Escape", 27);
  await aPage.waitGone("Sign out a session", 5000);
  await aPage.key("Escape", "Escape", 27);
  await aPage.waitGone("Sessions", 5000);
  await setPhoneMetrics(aPage, 390, 844);
  ok("phone-live F1/R2: Sessions fits upright, keeps selected row above buttons at 844x260, and Sign out names the target device",
    uprightSessOk && shortSessKept && onSpare && signOutNamesSpare,
    JSON.stringify({ sessionsOpened, spareShown, uprightSessOk, selRowIdx, btnRowIdx, onSpare, signOutNamesSpare }));
}

// The room settings: addresses, encryption, who can join. Sideways too.
async function roomSettings({ aPage, aTmp, alphaId, phAliasLocal }) {
  info("phone-live: the room settings");
  const infoOpened = await openPaletteAndPick(aPage, "Room info", "Room info and members", true);
  const hasSettingsToggle = await aPage.waitText("Room settings", 10000);
  if (hasSettingsToggle) {
    await tapText(aPage, "Room settings");
    await aPage.waitText("Addresses", 8000);
  }

  // Addresses: create local alias, tap Delete once (check stability + whole confirm), tap again.
  let addrOk = false;
  let addrDiag = {};
  if (await tapText(aPage, "  Addresses")) {
    const addrSubOpen = await aPage.waitFor(
      (t) => t.includes("[Create local]") || t.includes("[Create]"),
      "Addresses subview open",
      8000,
    );
    if (addrSubOpen) {
      // The Address field is focused by default when the subview opens; do not call
      // findCenter("Address ") because Room info behind the popup has "Address     none".
      await aPage.type(phAliasLocal);
      await sleep(100);
    }
    const createBtn = (await findCenter(aPage, "[Create local]")) ? "[Create local]" : "[Create]";
    await tapText(aPage, createBtn);
    const delHit = await pollEval(async () => {
      const longPt = await findCenter(aPage, "[Delete local]");
      if (longPt) return { label: "[Delete local]", pt: longPt };
      const shortPt = await findCenter(aPage, "[Delete]");
      if (shortPt) return { label: "[Delete]", pt: shortPt };
      return null;
    }, 15000, 100);
    const delLabel = delHit?.label ?? "[Delete]";
    const del1 = delHit?.pt ?? null;
    const beforeText = await aPage.text();
    const aliasListed = beforeText.includes(phAliasLocal) && !!del1;
    const topButtonsBefore = beforeText.includes("[Create") && beforeText.includes("[Publish");
    let del2 = null;
    let confirmWhole = false;
    let topButtonsAfter = false;
    let movedPx = 999;
    let deleted = false;
    if (aliasListed && del1) {
      // (The address has just come into the list: until it could be seen there, the app
      // takes no tap on its rows and their buttons.)
      await sleep(WINDOW_READ);
      await aPage.tap(del1[0], del1[1], touchId());
      confirmWhole = await aPage.waitText("Tap again to confirm.", 6000);
      // (A tap right after the one that asked is the second one of a double tap, and no answer.)
      await sleep(WINDOW_READ);
      del2 = await findCenter(aPage, delLabel);
      const afterText = await aPage.text();
      topButtonsAfter = afterText.includes("[Create") && afterText.includes("[Publish");
      if (del2) movedPx = Math.hypot(del2[0] - del1[0], del2[1] - del1[1]);
      await aPage.tap(del1[0], del1[1], touchId());
      // The button is gone as soon as the server has been asked. Until it has answered the
      // app takes no tap on a row of the room's window: the next step waits for the answer.
      deleted = await aPage.waitText("Local address deleted", 15000) &&
        !!(await pollEval(async () => !(await findCenter(aPage, delLabel)), 15000, 100));
    }
    addrOk = addrSubOpen && aliasListed && topButtonsBefore && confirmWhole && topButtonsAfter && movedPx <= 2 && deleted;
    addrDiag = { addrSubOpen, aliasListed, createBtn, delLabel, topButtonsBefore, confirmWhole, topButtonsAfter, movedPx, deleted };
    await aPage.key("Escape", "Escape", 27);
    await aPage.waitText("Room settings", 6000);
  }

  // Encryption: the warning stays whole at upright 390x844 and short 390x240.
  let encOk = false;
  let encDiag = {};
  const joinBefore = await findCenter(aPage, "  Who can join");
  if (await tapText(aPage, "  Encryption")) {
    // Where the tap does nothing, these say why: the rows had just changed, or the app was
    // still waiting for an answer of the server.
    let refused = false;
    let busy = false;
    const encOpen = await aPage.waitFor((t) => {
      refused ||= t.includes("The list just changed");
      busy ||= t.includes("Deleting local address");
      return t.includes("Turn encryption ON");
    }, "the question before encryption is turned on", 6000);
    // An update comes under it that moves no row, and the phone is turned: a tap on a row
    // counts at once after that, though the rows are on other lines than before.
    await ask("PUT",
      `rooms/${encodeURIComponent(alphaId)}/state/m.room.history_visibility/`,
      aTmp.access_token, { history_visibility: "joined" });
    await sleep(2000);
    const flatOf = (t) => t.replace(/[│╭╮╰╯─]/g, " ").replace(/\s+/g, " ");
    const encUpFlat = flatOf(await aPage.text());
    const upWhole = encUpFlat.includes("Turning on encryption cannot be undone.");
    await setPhoneMetrics(aPage, 390, 240);
    const encShortFlat = flatOf(await aPage.text());
    const shortWhole = encShortFlat.includes("This cannot be undone.") ||
      encShortFlat.includes("Turning on encryption cannot be undone.");
    await setPhoneMetrics(aPage, 390, 844);
    encOk = encOpen && upWhole && shortWhole;
    encDiag = { encOpen, refused, busy, upWhole, shortWhole };
    await aPage.key("Escape", "Escape", 27);
    await aPage.waitText("Room settings", 6000);
  }

  // Who can join (short sideways 844x260): open from Room settings, rotate, verify selected choice stays visible.
  let joinRuleOk = false;
  // How far the row has moved, and whether the tap was refused. The list below has a `▸` of
  // its own, so the choice is looked for with its name.
  let joinDiag = {};
  const chosen = "▸ Invite only";
  const updated = (await aPage.text()).includes("From join");
  const joinAt = await tapText(aPage, "  Who can join");
  if (joinAt) {
    let refused = false;
    const openedJoin = await aPage.waitFor((t) => {
      refused ||= t.includes("The list just changed");
      return t.includes(chosen);
    }, "the choices of who can join", 6000);
    const upright = await aPage.text();
    await setPhoneMetrics(aPage, 844, 260);
    await sleep(200);
    joinRuleOk = updated && openedJoin && await aPage.waitText(chosen, 6000);
    if (!joinRuleOk) info(`[phone-a] upright, then on its side:\n${upright}\n${await aPage.text()}`);
    const movedPx = joinBefore && Math.round(joinAt[1] - joinBefore[1]);
    joinDiag = { updated, openedJoin, movedPx, refused };
    await aPage.key("Escape", "Escape", 27);
    await sleep(120);
  }
  await aPage.key("Escape", "Escape", 27);
  await sleep(120);
  await setPhoneMetrics(aPage, 390, 844);
  ok("phone-live R8: Addresses Delete stays fixed with whole confirm & top buttons, Encryption warning stays whole, Who can join keeps selected choice at 844x260",
    infoOpened && hasSettingsToggle && addrOk && encOk && joinRuleOk,
    JSON.stringify({ infoOpened, hasSettingsToggle, addrDiag, encDiag, joinRuleOk, joinDiag }));
}
