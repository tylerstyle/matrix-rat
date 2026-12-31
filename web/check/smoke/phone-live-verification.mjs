// A phone with a real account: verifications, asked for by somebody new and by the own other device.

import { info, ok, sessionUrl, sleep } from "./driver/run.mjs";
import { eventListeners } from "./driver/devtools.mjs";
import { expectedFailures, networkUrls } from "./driver/network.mjs";
import { Page } from "./driver/page.mjs";
import { isSyncedScreen, putAwayOffers, WINDOW_READ } from "./driver/login.mjs";
import { ask } from "./driver/server.mjs";
import { switchToRoom } from "./driver/chat.mjs";
import {
  findCenter, focusComposer, loginViaUi, openPaletteAndPick, pollEval, setPhoneMetrics, tapText,
  touchId,
} from "./driver/phone.mjs";
import { setUpRecoveryOn } from "./driver/recovery.mjs";

// Somebody new asks for a verification, and the phone is the one that is asked.
export async function firstContact({ aPage, aTmp, cPage, cTmp, cUser, phPass }) {
  info("phone-live: a verification at the first contact");
  const cLogin = await loginViaUi(cPage, cUser, phPass, true);
  const cRecSetup = await setUpRecoveryOn(cPage, phPass);
  const cOpenedLobby = await switchToRoom(cPage, "C Lobby");
  await focusComposer(cPage, false);
  await cPage.type(`/whois ${aTmp.user_id}`);
  await cPage.key("Enter", "Enter", 13);
  const whoisReady = await cPage.waitFor(
    (t) => t.includes("Verify user") && t.includes("Enter to run") &&
      !t.includes("Loading profile") && !t.includes("Loading encryption keys"),
    "ph_c User info ready to verify ph_a",
    25000,
  );
  const whoisBefore = await cPage.text();
  const verifyBtnPt = await findCenter(cPage, "Verify user");

  // Hold aPage's conn_id:"encryption" sliding-sync responses before ph_c clicks "Verify user"
  // so both a brand-new invite and an encrypted request (which arrives in the joined DM
  // before its Megolm room key) are deterministically exercised instead of depending on timing.
  // The order is forced here; room-list sync continues unpaused so invite and request land.
  const readReqPostData = (req) => {
    if (!req) return "";
    if (typeof req.postData === "string") return req.postData;
    if (Array.isArray(req.postDataEntries)) {
      return req.postDataEntries
        .map((e) => (e?.bytes ? Buffer.from(e.bytes, "base64").toString("utf8") : ""))
        .join("");
    }
    return "";
  };
  const isEncSyncBody = (body) => {
    if (!body) return false;
    try {
      return JSON.parse(body)?.conn_id === "encryption";
    } catch {
      return /"conn_id"\s*:\s*"encryption"/.test(body);
    }
  };
  const continuePaused = (item) => aPage.cmd(
    item.isResp ? "Fetch.continueResponse" : "Fetch.continueRequest",
    { requestId: item.id },
  ).catch(() => {});
  const encNetReqIds = new Set();
  const heldEncSync = [];
  let holdEncSync = true;
  let encSyncDisabled = false;
  let sawSyncCount = 0;
  let sawUnknownSyncCount = 0;
  let heldEncSyncCount = 0;
  let holdReqEntry = null;
  let holdFetchEntry = null;
  const removeHoldListeners = () => {
    for (const entry of [holdFetchEntry, holdReqEntry]) {
      if (!entry) continue;
      const idx = eventListeners.indexOf(entry);
      if (idx >= 0) eventListeners.splice(idx, 1);
    }
  };
  const releaseEncSync = async () => {
    holdEncSync = false;
    while (heldEncSync.length > 0) {
      const batch = heldEncSync.splice(0, heldEncSync.length);
      await Promise.all(batch.map(continuePaused));
    }
    if (!encSyncDisabled) {
      encSyncDisabled = true;
      await aPage.cmd("Fetch.disable").catch(() => {});
      // Drain any callback that raced with Fetch.disable.
      while (heldEncSync.length > 0) {
        const batch = heldEncSync.splice(0, heldEncSync.length);
        await Promise.all(batch.map(continuePaused));
      }
      removeHoldListeners();
    }
  };

  let autoPopup = false;
  let verifyShortOk = false;
  let cRequested = false;
  // The first click came while the rows of the window were still changing, and the app said so.
  let refused = false;
  let inviteListed = false;
  let utdSeen = false;
  let popupBeforeKey = true;
  let aCompare = false;
  let cCompare = false;
  let aNames = [];
  let cNames = [];
  let sasMatched = false;
  let aDone = false;
  let cDone = false;
  let postVerifySync = false;
  let stillVerified = false;
  const cLabelMatch = cTmp.user_id.split(":")[0].slice(1);
  const flatOf = (t) => t.replace(/[│╭╮╰╯─]/g, " ").replace(/\s+/g, " ");

  try {
    holdReqEntry = {
      method: "Network.requestWillBeSent",
      predicate: (data) => data.sessionId === aPage.sessionId,
      resolve: (params) => {
        if (!encSyncDisabled) eventListeners.push(holdReqEntry);
        try {
          const p = new URL(params.request.url).pathname;
          if (params.request.method === "POST" && p.endsWith("/org.matrix.simplified_msc3575/sync")) {
            if (isEncSyncBody(readReqPostData(params.request))) {
              encNetReqIds.add(params.requestId);
            }
          }
        } catch {}
      },
    };
    holdFetchEntry = {
      method: "Fetch.requestPaused",
      predicate: (data) => data.sessionId === aPage.sessionId,
      resolve: (params) => {
        if (!encSyncDisabled) eventListeners.push(holdFetchEntry);
        const item = {
          id: params.requestId,
          isResp: params.responseStatusCode !== undefined || params.responseErrorReason !== undefined,
        };
        sawSyncCount++;
        const body = readReqPostData(params.request);
        const matched = isEncSyncBody(body) || (params.networkId && encNetReqIds.has(params.networkId));
        if (!body && !matched) sawUnknownSyncCount++;
        if (matched && holdEncSync) {
          heldEncSyncCount++;
          heldEncSync.push(item);
        } else {
          continuePaused(item);
        }
      },
    };
    eventListeners.push(holdReqEntry, holdFetchEntry);
    await aPage.cmd("Fetch.enable", {
      patterns: [{ urlPattern: "*/org.matrix.simplified_msc3575/sync*", requestStage: "Response" }],
    });

    const isRequested = (t) => /Verification requested|Waiting for|You asked to verify|invitation/i.test(t);
    if (verifyBtnPt) await cPage.click(verifyBtnPt[0], verifyBtnPt[1]);
    cRequested = await cPage.waitFor(
      (t) => {
        refused ||= t.includes("The list just changed");
        return refused || isRequested(t);
      },
      "ph_c verification request sent, or the click refused",
      15000,
    );
    // (An answer of the server may have moved the rows right before the click: then nothing is
    // done, and the user is asked to try again, as here.)
    if (refused) {
      await sleep(WINDOW_READ);
      const again = await findCenter(cPage, "Verify user");
      if (again) await cPage.click(again[0], again[1]);
      cRequested = await cPage.waitFor(isRequested, "ph_c verification request sent at the second click", 15000);
    }
    if (!cRequested) {
      const pickPopup = (t) => t.split("\n").filter((l) => /[╭╰].*User|Verify|Loading|no cross-signing|keys|Error|Cannot|Accept|Decline|Waiting|requested|direct/i.test(l)).join(" | ");
      info(`[phone-c-desktop] before=(${pickPopup(whoisBefore)}) click=(${JSON.stringify(verifyBtnPt)}) after=(${pickPopup(await cPage.text())})`);
    }

    // On phone (ph_a): bring back to front so headless Chromium stays at 60 Hz, wait for
    // invite from ph_c, open it, accept the invite, wait for the undecrypted verification
    // request event to land while encryption sync is still held, then release the room key
    // and expect the incoming verification dialog to auto-open.
    await aPage.cmd("Page.bringToFront");
    await setPhoneMetrics(aPage, 390, 844);
    await aPage.key("k", "KeyK", 75, 2);
    await sleep(80);
    await aPage.type(cUser.toLowerCase());
    inviteListed = await aPage.waitFor(
      (t) => t.split("\n").slice(3).some((l) => l.toLowerCase().includes(cUser.toLowerCase())),
      "DM invite from ph_c in room list",
      30000,
    );
    if (inviteListed) {
      await aPage.key("Enter", "Enter", 13);
      const invView = await aPage.waitFor(
        (t) => (t.includes("You are invited") && t.includes(" Accept ")) ||
          (!t.includes("You are invited") && t.includes("Verify") && t.includes("Accept") && t.includes("Decline")),
        "DM invite view or verification popup on ph_a",
        15000,
      );
      if (invView) {
        const invText = await aPage.text();
        if (invText.includes("You are invited") && invText.includes(" Accept ")) {
          await tapText(aPage, " Accept ");
          await aPage.waitGone("You are invited", 15000);
        }
      }
    }

    // Wait until the encrypted request is in the joined DM timeline AND at least one
    // encryption sync response has been paused before checking that no popup opened yet.
    utdSeen = !!(await pollEval(async () => {
      const flat = flatOf(await aPage.text());
      return /unable to decrypt|encrypted message/i.test(flat);
    }, 20000, 100));
    if (heldEncSyncCount === 0) {
      await pollEval(() => heldEncSyncCount > 0, 10000, 50);
    }
    await sleep(500);
    const beforeReleaseText = await aPage.text();
    popupBeforeKey = !beforeReleaseText.includes("You are invited") &&
      beforeReleaseText.includes("Accept") && beforeReleaseText.includes("Decline");
    if (!utdSeen || heldEncSyncCount === 0 || popupBeforeKey) {
      const pick = (t) => t.split("\n").filter((l) => /Verify|Accept|Decline|invited|Unable|decrypt|encrypted|waiting|direct/i.test(l)).join(" | ");
      info(`[phone-a] while the keys are held: sawSync=${sawSyncCount} unknownSync=${sawUnknownSyncCount} heldEnc=${heldEncSyncCount} utdSeen=${utdSeen} popupBeforeKey=${popupBeforeKey} text=(${pick(beforeReleaseText)})`);
    }

    // Now release the held encryption sync response(s) so the Megolm room key arrives after
    // the timeline event.
    await releaseEncSync();

    autoPopup = await aPage.waitFor(
      (t) => !t.includes("You are invited") && t.includes("Accept") && t.includes("Decline"),
      "incoming verification popup auto-opened on ph_a",
      35000,
    );
    if (!autoPopup) {
      const pick = (t) => t.split("\n").filter((l) => /Verify|Accept|Decline|invited|asked|waiting|direct/i.test(l)).join(" | ");
      info(`[phone-a] no verify popup: ${pick(await aPage.text())}`);
    }

    // Rotate ph_a to short sideways 844x260 and ensure peer name stays visible above Accept/Decline.
    if (autoPopup) {
      await setPhoneMetrics(aPage, 844, 260);
      await sleep(250);
      const vLines = (await aPage.text()).split("\n");
      const peerLineIdx = vLines.findIndex((l) => l.includes(cLabelMatch) || l.includes(cUser));
      const acceptLineIdx = vLines.findIndex((l) => l.includes("Accept") && l.includes("Decline"));
      verifyShortOk = peerLineIdx >= 0 && acceptLineIdx > peerLineIdx;
      await setPhoneMetrics(aPage, 390, 844);
      await sleep(1200);
      await tapText(aPage, "Accept");
    }

    // Both sides wait for Start (if shown) or emoji comparison ("They match").
    const driveToCompare = async (page, useTouch) => {
      const end = Date.now() + 40000;
      while (Date.now() < end) {
        const t = await page.text();
        if (t.includes("They match")) return true;
        if (t.includes("Compare emoji")) {
          await sleep(1200);
          const pt = await findCenter(page, "Compare emoji");
          if (pt) {
            if (useTouch) await page.tap(pt[0], pt[1], touchId());
            else await page.click(pt[0], pt[1]);
          }
        }
        await sleep(300);
      }
      return false;
    };
    [aCompare, cCompare] = await Promise.all([
      driveToCompare(aPage, true),
      driveToCompare(cPage, false),
    ]);
    const extractSasNames = (t) => {
      const flat = t.replace(/[│╭╮╰╯─]/g, " ");
      const m = flat.match(/compare[\s\S]*?(?=They match)/i);
      return m ? m[0].match(/[A-Z][a-z]+(?: [a-z]+)?/g) ?? [] : [];
    };
    aNames = aCompare ? extractSasNames(await aPage.text()) : [];
    cNames = cCompare ? extractSasNames(await cPage.text()) : [];
    sasMatched = aNames.length >= 7 && cNames.length >= 7 &&
      aNames.slice(-7).join(",") === cNames.slice(-7).join(",");

    if (aCompare && cCompare) {
      await sleep(1300);
      await tapText(aPage, "They match");
      const cMatchPt = await findCenter(cPage, "They match");
      if (cMatchPt) await cPage.click(cMatchPt[0], cMatchPt[1]);
    }
    aDone = await aPage.waitFor(
      (t) => /\bverified\b|\bDone\b/i.test(t) && !/unverified/i.test(t) && !t.includes("They match"),
      "ph_a verification complete",
      30000,
    );
    cDone = await cPage.waitFor(
      (t) => /\bverified\b|\bDone\b/i.test(t) && !/unverified/i.test(t) && !t.includes("They match"),
      "ph_c verification complete",
      30000,
    );
    await aPage.key("Escape", "Escape", 27);
    await cPage.key("Escape", "Escape", 27);
    await sleep(600);

    // Reload phone (ph_a) and confirm ph_c remains verified.
    await aPage.navigate(sessionUrl);
    postVerifySync = await aPage.waitFor((t) => isSyncedScreen(t, true), "synced after verify reload", 60000);
    await putAwayOffers(aPage, 3000);
    await switchToRoom(aPage, "Phone Alpha");
    await focusComposer(aPage, true);
    await aPage.type(`/whois ${cTmp.user_id}`);
    await aPage.key("Enter", "Enter", 13);
    stillVerified = await aPage.waitFor(
      (t) => /\bverified\b/.test(t) && !t.includes("identity changed") &&
        !t.includes("checking…") && !t.includes("Verify user"),
      "ph_c remains verified after ph_a reload",
      20000,
    );
    await aPage.key("Escape", "Escape", 27);
  } finally {
    await releaseEncSync();
  }
  ok("phone-live R7/F14/R2: first-contact verification auto-pops on phone, shows peer at 844x260, matches 7 SAS emoji, and persists Verified across reload",
    cLogin.synced && cRecSetup.ok && cOpenedLobby && whoisReady && cRequested &&
    inviteListed && heldEncSyncCount > 0 && utdSeen && !popupBeforeKey &&
    !!autoPopup && verifyShortOk && aCompare && cCompare &&
    sasMatched && aDone && cDone && postVerifySync && stillVerified,
    JSON.stringify({ cSync: cLogin.synced, cRec: cRecSetup.why, whoisReady, refused, cRequested, inviteListed, sawSyncCount, sawUnknownSyncCount, heldEncSyncCount, utdSeen, popupBeforeKey, autoPopup, verifyShortOk, aCompare, cCompare, aNamesLen: aNames.length, cNamesLen: cNames.length, sasMatched, aDone, cDone, postVerifySync, stillVerified }));
}

// What is typed goes only where it was meant to go. ph_c logs in on a phone as well and verifies it
// with emoji. The signing keys its other device sends then are held until half of a recovery key is
// typed.
export async function typingOn({ cPage, cTmp, cUser, phPass }) {
  info("phone-live: typing on after the app moved the keys");
  const heldKeys = [];
  let holdKeys = true;
  const keysEntry = {
    method: "Fetch.requestPaused",
    predicate: (data) => data.sessionId === cPage.sessionId,
    resolve: (params) => {
      eventListeners.push(keysEntry);
      if (holdKeys) heldKeys.push(params.requestId);
      else cPage.cmd("Fetch.continueRequest", { requestId: params.requestId }).catch(() => {});
    },
  };
  const releaseKeys = async () => {
    holdKeys = false;
    for (const requestId of heldKeys.splice(0)) {
      await cPage.cmd("Fetch.continueRequest", { requestId }).catch(() => {});
    }
  };
  const sentCount = () =>
    networkUrls.filter((url) => /\/rooms\/[^/]+\/send\/m\.room\.(message|encrypted)\//.test(url)).length;
  // Buttons count a moment after they appeared.
  const pressOn = async (page, needle, useTouch) => {
    await sleep(1200);
    const pt = await findCenter(page, needle);
    if (!pt) return false;
    if (useTouch) await page.tap(pt[0], pt[1], touchId());
    else await page.click(pt[0], pt[1]);
    return true;
  };
  const untilEmoji = (page, useTouch) => pollEval(async () => {
    const t = await page.text();
    if (t.includes("They match")) return true;
    if (t.includes("Compare emoji")) await pressOn(page, "Compare emoji", useTouch);
    return false;
  }, 40000, 300);
  const fieldValues = (page) => page.eval(
    "[...document.querySelectorAll('#field textarea, #field input')].map((el) => el.value).join('|')",
  );
  const insert = (page, text) => page.cmd("Input.insertText", { text });
  // `insert` brings several characters at once, as a swiped word: after a change of the screen
  // the app takes the next one as new when nothing came for this long (3 s there).
  const WORDS_PAUSE = 3200;
  const keysHere = "This device has its keys now";
  const KEYS_CHECK =
    "phone-live: the window for the recovery key says that the keys have come, and what is still being typed goes nowhere";
  const devicesOfC = async () => {
    const answer = await ask("GET", "devices", cTmp.access_token);
    return (answer?.json?.devices ?? []).map((device) => device.device_id);
  };
  const removeDevicesOfC = async (devices) => {
    const path = "/_matrix/client/v3/delete_devices";
    const asked = await ask("POST", path, cTmp.access_token, { devices });
    if (asked.ok || !asked.json?.session) return asked.ok;
    const auth = {
      type: "m.login.password", identifier: { type: "m.id.user", user: cUser },
      password: phPass, session: asked.json.session,
    };
    return (await ask("POST", path, cTmp.access_token, { devices, auth })).ok;
  };
  const typedOn = {};
  let dPage = null;
  try {
    eventListeners.push(keysEntry);
    await cPage.cmd("Fetch.enable", {
      patterns: [{ urlPattern: "*/sendToDevice/m.room.encrypted/*", requestStage: "Request" }],
    });
    const devicesBefore = await devicesOfC();
    dPage = await Page.open("phone-d", null, 390, 844);
    await setPhoneMetrics(dPage, 390, 844);
    await loginViaUi(dPage, cUser, phPass, false);
    typedOn.offered = await dPage.waitText("Unlock encrypted history", 25000);
    await dPage.key("Escape", "Escape", 27);
    await dPage.waitGone("Unlock encrypted history", 5000);
    // The window opened by itself, over the message box: the key bar rests for 700 ms.
    await sleep(1000);
    // (On a phone the entry is cut after its first word.)
    typedOn.asked = await openPaletteAndPick(dPage, "verify device", "Encryption");
    typedOn.incoming = await cPage.waitFor(
      (t) => t.includes("Accept") && t.includes("Decline"), "the request of the phone", 30000);
    await pressOn(cPage, "Accept", false);
    const emoji = await Promise.all([untilEmoji(dPage, true), untilEmoji(cPage, false)]);
    typedOn.emoji = emoji.every(Boolean);
    // The buttons, not the words above them, which name the order: the other device first.
    const matched = [await pressOn(cPage, " They match ", false)];
    matched.push(await pressOn(dPage, " They match ", true));
    typedOn.verified = await dPage.waitText("is now verified", 30000);
    if (!typedOn.verified) {
      const lines = (t) => t.split("\n").filter((l) => /verif|match|confirm|Accept|Close/i.test(l)).join(" | ");
      info(`[phone-d] not verified: pressed=${matched} d=(${lines(await dPage.text())}) c=(${lines(await cPage.text())})`);
    }
    await dPage.key("Escape", "Escape", 27);
    await cPage.key("Escape", "Escape", 27);
    // The window for the recovery key, and half of a key.
    await dPage.waitGone("is now verified", 5000);
    if (!(await dPage.text()).includes("Unlock encrypted history")) {
      await openPaletteAndPick(dPage, "key backup", "Key backup");
      await dPage.waitText("Enter recovery key", 10000);
      await pressOn(dPage, "Enter recovery key", true);
    }
    typedOn.window = await dPage.waitText("Unlock encrypted history", 10000);
    const keyField = await dPage.find("Recovery key");
    if (keyField) await dPage.tap(keyField[0] + 40, keyField[1], touchId());
    await sleep(150);
    await insert(dPage, "EsTx 1234 ");
    typedOn.typed = (await fieldValues(dPage)).includes("EsTx 1234");
    typedOn.held = heldKeys.length;
    const sentBefore = sentCount();
    // It is typed on while the keys arrive, and after.
    await releaseKeys();
    typedOn.keysHere = false;
    for (let i = 0; i < 100 && !typedOn.keysHere; i++) {
      await insert(dPage, "q");
      await sleep(120);
      typedOn.keysHere = (await dPage.text()).includes(keysHere);
    }
    const activeAfter = await dPage.eval("document.activeElement?.id ?? ''");
    await insert(dPage, "qwqw");
    await dPage.type("qwqw");
    await dPage.key("Enter", "Enter", 13);
    await sleep(WORDS_PAUSE);
    await insert(dPage, "q");
    await dPage.type("q");
    await sleep(200);
    typedOn.stays = (await dPage.text()).includes(keysHere);
    await pressOn(dPage, " Close ", true);
    typedOn.closed = await dPage.waitGone(keysHere, 5000);
    await sleep(300);
    const left9 = `${await fieldValues(dPage)}|${await dPage.text()}`;
    typedOn.nothingLeft = !/qwqw|EsTx|qqq/.test(left9);
    typedOn.sent = sentCount() - sentBefore;
    typedOn.activeAfter = activeAfter;
    ok(KEYS_CHECK,
      typedOn.offered && typedOn.asked && typedOn.incoming && typedOn.emoji && typedOn.verified && typedOn.window &&
      typedOn.typed && typedOn.held > 0 && typedOn.keysHere && activeAfter !== "field-text" && typedOn.stays &&
      typedOn.closed && typedOn.nothingLeft && typedOn.sent === 0,
      JSON.stringify(typedOn));

    // A message is being written, the last word still open in the keyboard, when another
    // device logs this one out: the login form opens, and the field is another one. Where
    // the server refuses new tokens with a 403, as Tuwunel does, the app cannot tell that
    // from a login that only has to be confirmed: the form asks for the password.
    const ended = { room: await switchToRoom(dPage, "C Lobby") };
    ended.focused = await focusComposer(dPage, true);
    await insert(dPage, "meet me ");
    const compose = (text) => dPage.cmd("Input.imeSetComposition", {
      text, selectionStart: text.length, selectionEnd: text.length,
    });
    let word = "wxw";
    await compose(word);
    await sleep(150);
    ended.written = (await fieldValues(dPage)).includes("meet me wxw");
    const sentHere = sentCount();
    // (Whatever the app asks for just then is refused, with the sync.)
    expectedFailures.push({ under: "/_matrix/client/", status: 401, after: KEYS_CHECK });
    const phones = (await devicesOfC()).filter((id) => !devicesBefore.includes(id));
    const removing = removeDevicesOfC(phones);
    ended.moved = false;
    // (Test words only.) What the page's fields hold, and when: for a run that fails.
    const fields = () => dPage.eval(
      "[...document.querySelectorAll('#field textarea, #field input')].filter((el) => el.value)" +
      ".map((el) => `${el.id}:${el.value.length}:${el.value.slice(-9)}`).join('|')",
    );
    const seen = [];
    const began = Date.now();
    const look = async (what) => seen.push(`${Date.now() - began} ${what} ${await fields()}`);
    for (let i = 0; i < 100 && !ended.moved; i++) {
      word += "xw";
      await compose(word);
      await sleep(120);
      const now = await dPage.text();
      ended.asksAgain = now.includes("Re-authenticate session");
      ended.moved = ended.asksAgain || now.includes("Log in to Matrix");
      await look(ended.moved ? "moved" : "typed");
    }
    if (ended.asksAgain) expectedFailures.push({ path: "/_matrix/client/v3/refresh", status: 403, after: KEYS_CHECK });
    ended.removed = await removing;
    await look("removed");
    await compose(`${word}xw`);
    await look("composed");
    await insert(dPage, `${word}xw`);
    await look("inserted");
    await sleep(WORDS_PAUSE);
    await look("waited");
    // One more key after the pause: the page's field holds that, and nothing of before.
    await insert(dPage, "z");
    await sleep(300);
    await look("went on");
    ended.goesOn = (await fieldValues(dPage)).includes("z");
    ended.nothingLeft = !/meet me|xwxw/.test(`${await fieldValues(dPage)}|${await dPage.text()}`);
    // The password's field shows dots, not what is in it: the one key, and no more.
    if (ended.asksAgain) ended.dots = ((await dPage.text()).match(/Password +(•*)/)?.[1] ?? "").length;
    ended.sent = sentCount() - sentHere;
    if (!ended.nothingLeft) {
      const lines = (await dPage.text()).split("\n").filter((l) => /meet me|xwxw/.test(l)).map((l) => l.trim());
      info(`[phone-d] left: screen=${JSON.stringify(lines)} fields=${JSON.stringify(seen.slice(-16))}`);
    }
    // What the ended login still asks for is refused, too, and is expected only until the check is said.
    await dPage.close();
    ok("phone-live: a message does not go on in the login form that opens as the session ends, and the page's field holds nothing of it",
      ended.room && ended.focused && ended.written && phones.length === 1 && ended.removed && ended.moved &&
      ended.goesOn && ended.nothingLeft && (!ended.asksAgain || ended.dots === 1) && ended.sent === 0,
      JSON.stringify(ended));
  } finally {
    await releaseKeys();
    await cPage.cmd("Fetch.disable").catch(() => {});
    const at = eventListeners.indexOf(keysEntry);
    if (at >= 0) eventListeners.splice(at, 1);
    if (dPage) await dPage.close().catch(() => {});
  }
}
