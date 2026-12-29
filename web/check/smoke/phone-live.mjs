// A phone with real accounts, three of them: login, the find bar, emoji, sessions, addresses,
// verification. A phone in the demo is in touch.mjs, text-field.mjs and typing.mjs.

import { info, noted, ok, sessionUrl, sleep } from "./driver/run.mjs";
import { expectedFailures, networkUrls } from "./driver/network.mjs";
import { eventListeners } from "./driver/devtools.mjs";
import { GRID, Page } from "./driver/page.mjs";
import { fillInLogin, isSyncedScreen, KEPT, keptBy, putAwayOffers, WINDOW_READ } from "./driver/login.mjs";
import { ask, createRoom, joinRoom, sendMessage, upload } from "./driver/server.mjs";
import { leaveAndLogOut, logInAtServer, newAccount } from "./driver/accounts.mjs";
import { switchToRoom } from "./driver/chat.mjs";
import { borderedPng, gif } from "./driver/images.mjs";
import { setUpRecoveryOn } from "./driver/recovery.mjs";

// --- What was once wrong on a phone with real accounts, from the login to a verification ---
// (More of a phone is in touch.mjs, typing.mjs and text-field.mjs, without an account.)

export async function phoneLive() {
  const runTag = `${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 6)}`;
  const aUser = `ph_a_${runTag}`;
  const bUser = `ph_b_${runTag}`;
  const cUser = `ph_c_${runTag}`;
  const phPass = `ph_${runTag}_pw9`;
  const phAliasLocal = `ph-al-${runTag}`;
  noted.named("room", phAliasLocal);

  let nextTouchId = 500;
  const touchId = () => nextTouchId++;

  const setPhoneMetrics = async (page, width, height) => {
    await page.cmd("Emulation.setTouchEmulationEnabled", {
      enabled: true, configuration: "mobile", maxTouchPoints: 2,
    });
    await page.cmd("Emulation.setDeviceMetricsOverride", {
      width, height, deviceScaleFactor: 2, mobile: true,
    });
    await sleep(180);
  };

  const findCenter = (page, needle, from = 0, to = 100000) => page.eval(`(() => {
    const g = ${GRID}; if (!g) return null;
    const needle = ${JSON.stringify(needle)};
    for (const row of g.children) {
      const cells = [...row.children];
      const line = cells.map(s => s.textContent || ' ').join('');
      const i = line.indexOf(needle, ${from});
      if (i >= 0 && i < ${to}) {
        const j = Math.min(cells.length - 1, i + Math.max(0, needle.length - 1));
        const r1 = cells[i].getBoundingClientRect();
        const r2 = cells[j].getBoundingClientRect();
        return [(r1.left + r2.right) / 2, (r1.top + r2.bottom) / 2, r1.top, r1.bottom, r1.left, r2.right];
      }
    }
    return null;
  })()`);

  const tapText = async (page, needle, from = 0, to = 100000) => {
    const pt = await findCenter(page, needle, from, to);
    if (!pt) return null;
    await page.tap(pt[0], pt[1], touchId());
    return pt;
  };

  const pollEval = async (fn, ms = 15000, step = 100) => {
    const end = Date.now() + ms;
    while (Date.now() < end) {
      try {
        const v = await fn();
        if (v) return v;
      } catch {}
      await sleep(step);
    }
    return null;
  };

  const loginViaUi = async (page, user, password, requireRooms = true) => {
    await page.navigate(sessionUrl);
    await fillInLogin(page, user, password);
    const synced = await page.waitFor((t) => isSyncedScreen(t, requireRooms), `synced session for ${page.name}`, 60000);
    return { synced, rec: await keptBy(page) };
  };

  const hasRoomHeader = (t, roomName) =>
    t.split("\n").slice(0, 3).some((l) => l.includes(roomName));

  const openPaletteAndPick = async (page, query, expectLabel, useBar = true) => {
    if (useBar) {
      const kb = await page.keybarState();
      const pt = kb.keys?.palette;
      const hit = pt ? await page.eval(`document.elementFromPoint(${pt[0]}, ${pt[1]})?.textContent || ''`) : null;
      await page.pressBar("palette", touchId());
      const okBar = await page.waitText("Command palette", 4000);
      if (!okBar) {
        info(`[${page.name}] bar ☰ missed palette: pt=${JSON.stringify(pt)} col=${kb.cols?.palette} hit=${JSON.stringify(hit)} line=${JSON.stringify(kb.line)}`);
        return false;
      }
    } else {
      await page.key("p", "KeyP", 80, 2);
      if (!(await page.waitText("Command palette", 8000))) return false;
    }
    await sleep(80);
    await page.type(query);
    const matched = await page.waitFor(
      (t) => t.includes(expectLabel),
      `palette entry ${expectLabel}`,
      8000,
    );
    if (!matched) {
      await page.key("Escape", "Escape", 27);
      return false;
    }
    await sleep(80);
    await page.key("Enter", "Enter", 13);
    await page.waitGone("Command palette", 8000);
    await sleep(120);
    return true;
  };

  const focusComposer = async (page, useTouch = true) => {
    const g = await page.geometry();
    const cell = await page.find("3 Message");
    if (!cell) return false;
    const x = cell[0] + g.cellW * 2;
    const y = cell[1] + g.cellH;
    if (useTouch) await page.tap(x, y, touchId());
    else await page.click(x, y);
    await sleep(120);
    return true;
  };

  const animState = (p) => p.eval(`(() => {
    const anims = [...document.querySelectorAll("#avatars .mr-picture-anim")].map((el) => {
      const img = el.querySelector("img.mr-picture-anim-img");
      const r = el.getBoundingClientRect();
      return {
        viewer: el.classList.contains("mr-picture-viewer"),
        src: img ? img.src : "",
        complete: !!img && img.complete,
        naturalWidth: img ? img.naturalWidth : 0,
        rect: { x: r.left, y: r.top, w: r.width, h: r.height },
      };
    });
    const canvases = [...document.querySelectorAll("#avatars canvas.mr-picture")].map((c) => {
      const r = c.getBoundingClientRect();
      return {
        viewer: c.classList.contains("mr-picture-viewer"),
        w: c.width,
        h: c.height,
        hidden: c.hidden,
        rect: { x: r.left, y: r.top, w: r.width, h: r.height },
      };
    });
    return { anims, canvases };
  })()`);

  const R_ALPHA = "Phone Alpha";
  const R_BETA = "Phone Beta";
  const R_CLOBBY = "C Lobby";

  let [aTmp, bTmp, cTmp, spare] = [{}, {}, {}, {}];
  let [alphaId, betaId, cLobbyId] = ["", "", ""];
  let aPage = null;
  let cPage = null;
  let dPage = null;

  try {
    aTmp = await newAccount(aUser, phPass, "smoke phone setup A");
    bTmp = await newAccount(bUser, phPass, "smoke phone setup B");
    cTmp = await newAccount(cUser, phPass, "smoke phone setup C");

    // Pre-create Room 2 ("Phone Beta") first, then Room 1 ("Phone Alpha") with a newer
    // message from ph_b so "Phone Alpha" sorts above "Phone Beta".
    betaId = await createRoom(aTmp.access_token, R_BETA);
    await sendMessage(aTmp.access_token, betaId, { msgtype: "m.text", body: "beta ready" });
    alphaId = await createRoom(aTmp.access_token, R_ALPHA, { invite: [bTmp.user_id] });
    await joinRoom(bTmp.access_token, alphaId);
    await sendMessage(bTmp.access_token, alphaId, { msgtype: "m.text", body: "alpha latest" });
    cLobbyId = await createRoom(cTmp.access_token, R_CLOBBY);

    const setupOk = !!(alphaId && betaId && cLobbyId);
    ok("phone-live setup: three throwaway accounts and isolated rooms created", setupOk,
      `rooms=${!!alphaId}/${!!betaId}/${!!cLobbyId}`);

    // --- Cancelled in-flight login sends automatic logout and saves no session -------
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

    // --- Clean live sync & reload keeps non-topmost room + draft ---------------------
    info("phone-live: a reload keeps the room and the draft");
    aPage = await Page.open("phone-a", null, 390, 844);
    await aPage.cmd("Page.bringToFront");
    await setPhoneMetrics(aPage, 390, 844);
    const aLogin = await loginViaUi(aPage, aUser, phPass, true);
    const aSyncText = await aPage.text();
    const aRecSetup = await setUpRecoveryOn(aPage, phPass, (x, y) => aPage.tap(x, y, touchId()));

    // Open "Phone Beta" (older / non-topmost), type a draft, reload while watching every
    // frame for a "No rooms yet." flash between splash and "Connecting…", and verify
    // "Phone Beta" + draft survive the reload.
    const betaOpened = await switchToRoom(aPage, R_BETA);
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
      (t) => hasRoomHeader(t, R_BETA),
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

    // --- Find bar -> Command palette (☰ & Ctrl-P) + "Find a room" focus --------------
    info("phone-live: the find bar and the palette");
    await aPage.cmd("Page.bringToFront");
    const alphaOpened = await switchToRoom(aPage, R_ALPHA);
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
    const alphaStill = await aPage.waitFor((t) => hasRoomHeader(t, R_ALPHA), "room intact after Esc", 5000);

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

    // --- Live emoji sheet over a real uploaded photo ---------------------------------
    // An emoji with a skin tone that the font has no picture for is drawn as two, the emoji and a patch
    // of colour, and the sheet leaves it out. Which ones those are depends on the font of the machine.
    // Sequences of several emoji are not looked at: some fonts draw those wider than one emoji.
    const UNCOMPOSED = `
      const pen = document.createElement('canvas').getContext('2d');
      pen.font = '20px ' + getComputedStyle(cells[0] ?? document.body).fontFamily;
      const single = pen.measureText('\\u{1F600}').width;
      const uncomposed = (txt) => single > 0 && /[\\u{1F3FB}-\\u{1F3FF}]/u.test(txt) && !txt.includes('\\u{200D}')
        && pen.measureText(txt).width > single * 1.5;`;
    info("phone-live: the emoji window");
    const photoPng = borderedPng(64, 64, [36, 130, 224, 255], [240, 200, 64, 255]);
    const photoMxc = await upload(bTmp.access_token, "phone_photo.png", photoPng, "image/png");
    const photoSend = photoMxc ? await sendMessage(bTmp.access_token, alphaId, {
      msgtype: "m.image",
      body: "phone_photo.png",
      url: photoMxc,
      info: { w: 64, h: 64, mimetype: "image/png", size: photoPng.length },
    }) : { ok: false };
    const photoCanvasReady = await pollEval(() => aPage.eval(`(() => {
      return [...document.querySelectorAll('#avatars canvas.mr-picture')]
        .some((c) => !c.classList.contains('mr-picture-viewer') && !c.hidden && c.width > 0 && c.height > 0);
    })()`), 25000, 150);

    // Open emoji picker sheet (Alt-E) over the live photo.
    await aPage.key("e", "KeyE", 69, 1);
    const sheetState = await pollEval(() => aPage.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      const s = document.getElementById('emoji-search');
      const cell = ov?.querySelector('.mr-ep-cell');
      const tabs = document.getElementById('emoji-tabs');
      const tabBtns = tabs ? [...tabs.querySelectorAll('.mr-ep-tab')] : [];
      const lastTab = tabBtns.at(-1);
      const tabsRect = tabs?.getBoundingClientRect();
      const lastTabRect = lastTab?.getBoundingClientRect();
      const photoVisible = [...document.querySelectorAll('#avatars canvas.mr-picture')]
        .some((c) => !c.classList.contains('mr-picture-viewer') && !c.hidden && c.width > 0 && c.height > 0);
      const bd = document.getElementById('backdrop');
      const bdList = bd && !bd.hidden
        ? [...bd.querySelectorAll('.mr-backdrop-rect')].filter((el) => !el.hidden).map((el) => {
            const br = el.getBoundingClientRect();
            return [Math.round(br.left), Math.round(br.top), Math.round(br.width), Math.round(br.height)];
          })
        : [];
      const bdRects = bdList.length;
      const cells = ov ? [...ov.querySelectorAll('.mr-ep-cell')] : [];
      ${UNCOMPOSED}
      const badGlyphs = cells.filter((el) => {
        const txt = (el.textContent || '').trim();
        return !txt || uncomposed(txt);
      }).length;
      if (!ov || ov.hidden || !ov.classList.contains('mr-ep-sheet') || !cell) return null;
      return {
        open: true,
        sheet: true,
        searchFocused: document.activeElement === s,
        photoVisible,
        bdRects,
        bdList,
        cellUserSelect: getComputedStyle(cell).userSelect,
        tabsCount: tabBtns.length,
        tabsScrollW: tabs ? tabs.scrollWidth : -1,
        tabsClientW: tabs ? tabs.clientWidth : -1,
        lastTabFits: !!tabsRect && !!lastTabRect && lastTabRect.right <= tabsRect.right + 0.5,
        cellCount: cells.length,
        badGlyphs,
      };
    })()`), 10000, 100);

    // At narrow portrait 320x800, verify all 9 emoji sheet tabs fit without clipping the flags tab.
    // On headless hosts with narrower fallback emoji glyphs than Android's color emoji font,
    // 0ba1003a's unshrunk tabs can still fit at 320px; with wider color emoji glyphs they clip.
    await setPhoneMetrics(aPage, 320, 800);
    const narrowTabFit = await pollEval(() => aPage.eval(`(() => {
      const tabs = document.getElementById('emoji-tabs');
      const tabBtns = tabs ? [...tabs.querySelectorAll('.mr-ep-tab')] : [];
      const lastTab = tabBtns.at(-1);
      const tabsRect = tabs?.getBoundingClientRect();
      const lastTabRect = lastTab?.getBoundingClientRect();
      if (!tabs || !tabsRect || !lastTabRect || tabBtns.length === 0) return null;
      return {
        tabsCount: tabBtns.length,
        tabsScrollW: tabs.scrollWidth,
        tabsClientW: tabs.clientWidth,
        lastTabFits: lastTabRect.right <= tabsRect.right + 0.5,
      };
    })()`), 6000, 100);

    // Rotate to sideways 844x390 and inspect compact landscape grid.
    await setPhoneMetrics(aPage, 844, 390);
    const landState = await pollEval(() => aPage.eval(`(() => {
      const grid = document.querySelector('#emoji-overlay .mr-ep-grid');
      const sc = document.getElementById('emoji-scroll');
      const cells = grid ? [...grid.querySelectorAll('.mr-ep-cell')] : [];
      if (!grid || !sc || cells.length === 0) return null;
      const firstRect = cells[0].getBoundingClientRect();
      const cols = cells.filter((c) => Math.abs(c.getBoundingClientRect().top - firstRect.top) < 2).length;
      if (cols < 10) return null;
      return { cols, cellW: firstRect.width, cellH: firstRect.height, scrollH: sc.clientHeight };
    })()`), 8000, 100);
    if (!landState) {
      info(`[phone-a] landState=null: ${await aPage.eval("JSON.stringify({ iw: innerWidth, ih: innerHeight, ovHidden: document.getElementById('emoji-overlay')?.hidden, sheet: document.getElementById('emoji-overlay')?.classList.contains('mr-ep-sheet') })")}`);
    }

    // Scroll down via Animals tab, close, reopen, verify scrollTop === 0 & first tab active.
    await aPage.eval(`(() => {
      const tabs = [...document.querySelectorAll('#emoji-tabs .mr-ep-tab')];
      const target = tabs.find((b) => (b.getAttribute('aria-label') || '').includes('Animals')) || tabs[3];
      if (target) target.click();
    })()`);
    await sleep(150);
    const scrolledTop = await aPage.eval("document.getElementById('emoji-scroll')?.scrollTop ?? -1");
    await aPage.eval("document.getElementById('emoji-close')?.click()");
    await pollEval(() => aPage.eval("document.getElementById('emoji-overlay')?.hidden === true"), 3000, 50);
    await setPhoneMetrics(aPage, 390, 844);
    await aPage.key("e", "KeyE", 69, 1);
    const reopenState = await pollEval(() => aPage.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      const sc = document.getElementById('emoji-scroll');
      const first = document.querySelector('#emoji-tabs .mr-ep-tab');
      if (!ov || ov.hidden) return null;
      return {
        scrollTop: sc ? sc.scrollTop : -1,
        firstActive: !!first && first.classList.contains('active') && first.getAttribute('aria-selected') === 'true',
      };
    })()`), 6000, 100);
    await aPage.eval("document.getElementById('emoji-close')?.click()");
    await pollEval(() => aPage.eval("document.getElementById('emoji-overlay')?.hidden === true"), 3000, 50);

    // Switch Skin tone via Palette (cycles Default -> Light immediately with toast),
    // verify emoji sheet renders cleanly with no empty and no uncomposed
    // skin-tone boxes, then restore Default via Settings (ArrowLeft).
    const skinOpened = await openPaletteAndPick(aPage, "Skin tone", "Skin tone", true);
    const skinSwitched = skinOpened && await aPage.waitText("Light", 4000);
    await aPage.key("e", "KeyE", 69, 1);
    const tonedCheck = await pollEval(() => aPage.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      if (!ov || ov.hidden) return null;
      const cells = [...ov.querySelectorAll('.mr-ep-cell')];
      if (cells.length === 0) return null;
      ${UNCOMPOSED}
      const badGlyphs = cells.filter((el) => {
        const txt = (el.textContent || '').trim();
        return !txt || uncomposed(txt);
      }).length;
      const hasToned = cells.some((el) => /[\\u{1F3FB}-\\u{1F3FF}]/u.test(el.textContent || ''));
      return { total: cells.length, badGlyphs, hasToned };
    })()`), 8000, 100);
    await aPage.eval("document.getElementById('emoji-close')?.click()");
    await sleep(120);
    // Restore Default skin tone cleanly via the remaining 5 palette steps.
    if (skinSwitched) {
      for (let i = 0; i < 5; i++) {
        await openPaletteAndPick(aPage, "Skin tone", "Skin tone", true);
        await sleep(80);
      }
      await aPage.waitText("Default", 4000);
    }
    ok("phone-live F3/F4/F5/F11/F12: live emoji sheet over photo keeps photo visible, tabs fit, selection off, skin tone clean, landscape compact, reopen resets scroll",
      photoSend.ok && !!photoCanvasReady && !!sheetState &&
      !sheetState.searchFocused && sheetState.photoVisible && sheetState.bdRects <= 4 &&
      sheetState.cellUserSelect === "none" && sheetState.tabsCount > 0 &&
      sheetState.tabsScrollW <= sheetState.tabsClientW + 1 && sheetState.lastTabFits &&
      !!narrowTabFit && narrowTabFit.tabsScrollW <= narrowTabFit.tabsClientW + 1 && narrowTabFit.lastTabFits &&
      sheetState.cellCount > 0 && sheetState.badGlyphs === 0 &&
      !!landState && landState.cols >= 10 &&
      landState.cellW > 0 && landState.cellW <= 64 &&
      landState.cellH > 0 && landState.cellH <= 64 &&
      landState.scrollH >= landState.cellH * 1.9 &&
      scrolledTop > 0 && !!reopenState && reopenState.scrollTop === 0 && reopenState.firstActive &&
      skinSwitched && !!tonedCheck && tonedCheck.badGlyphs === 0 && tonedCheck.hasToned,
      JSON.stringify({ photoSend: photoSend.status, photoCanvasReady, sheetState, narrowTabFit, landState, scrolledTop, reopenState, skinSwitched, tonedCheck }));

    // --- Live big emoji beside context menu + animated GIF in viewer on phone --------
    info("phone-live: a big emoji and an animated picture");
    const gifBuf = gif(16, 16, [[0, 0, 0], [220, 48, 48], [48, 180, 220], [255, 255, 255]], [1, 2]);
    const gifMxc = await upload(bTmp.access_token, "phone_anim.gif", gifBuf, "image/gif");
    const jumboSend = await sendMessage(bTmp.access_token, alphaId, { msgtype: "m.text", body: "🎉" });
    const gifSend = gifMxc ? await sendMessage(bTmp.access_token, alphaId, {
      msgtype: "m.image",
      body: "phone_anim.gif",
      url: gifMxc,
      info: { w: 16, h: 16, mimetype: "image/gif", size: gifBuf.length },
    }) : { ok: false };

    const readLiveJumbo = () => aPage.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      return [...document.querySelectorAll('#avatars .mr-jumbo')].filter((el) => !el.hidden).map((el) => {
        const v = (name) => Number(el.style.getPropertyValue(name));
        const [x, y, w, h, skip, total] = ['x', 'y', 'w', 'h', 'skip', 'total-h'].map((n) => v('--mr-av-' + n));
        const first = g.children[y]?.children[x]?.getBoundingClientRect();
        const last = g.children[y + h - 1]?.children[x + w - 1]?.getBoundingClientRect();
        if (!first || !last) return { text: el.textContent, off: 99, fits: false };
        const box = el.getBoundingClientRect();
        const row = box.height / total;
        const cs = getComputedStyle(el);
        return {
          text: el.textContent,
          off: Math.max(Math.abs(box.left - first.left), Math.abs(box.right - last.right),
            Math.abs(box.top + skip * row - first.top), Math.abs(box.top + (skip + h) * row - last.bottom)),
          fits: el.scrollWidth <= el.clientWidth + 1 && parseFloat(cs.fontSize) > 1.5 * row,
          x: (first.left + last.right) / 2,
          y: (first.top + last.bottom) / 2,
        };
      });
    })()`);
    const jumboReady = await pollEval(async () => {
      const list = await readLiveJumbo();
      return Array.isArray(list) && list.some((e) => e.text === "🎉" && e.off < 1.5 && e.fits) ? list : null;
    }, 20000, 150);
    let menuOpen = false;
    let beside = null;
    let jumboClip = "";
    if (jumboReady) {
      const j = jumboReady.find((e) => e.text === "🎉");
      await aPage.longPress(j.x, j.y, 600, touchId());
      menuOpen = await aPage.waitText("Copy text", 6000);
      await sleep(120);
      beside = await readLiveJumbo();
      jumboClip = await aPage.eval("getComputedStyle(document.getElementById('avatars')).clipPath");
      await aPage.key("Escape", "Escape", 27);
      await aPage.waitGone("Copy text", 5000);
    }

    const inlineGif = await pollEval(async () => {
      const st = await animState(aPage);
      return st.anims.find((a) => !a.viewer && a.src.startsWith("blob:") && a.complete && a.naturalWidth > 0) ?? null;
    }, 25000, 150);
    let viewerGif = null;
    let pausedInPal = false;
    let resumedAfterPal = false;
    if (inlineGif) {
      const r = inlineGif.rect;
      const hitGif = await aPage.eval(`document.elementFromPoint(${r.x + r.w / 2}, ${r.y + r.h / 2})?.tagName || ''`);
      await aPage.tap(r.x + r.w / 2, r.y + r.h / 2, touchId());
      viewerGif = await pollEval(async () => {
        const st = await animState(aPage);
        return st.anims.find((a) => a.viewer && a.src.startsWith("blob:") && a.complete && a.naturalWidth > 0) ?? null;
      }, 10000, 150);
      if (!viewerGif) {
        await aPage.click(r.x + r.w / 2, r.y + r.h / 2);
        const clickViewer = !!(await pollEval(async () => {
          const st = await animState(aPage);
          return st.anims.find((a) => a.viewer && a.src.startsWith("blob:") && a.complete && a.naturalWidth > 0) ?? null;
        }, 4000, 150));
        if (clickViewer) {
          await aPage.key("Escape", "Escape", 27);
          await sleep(150);
        }
        const afterTap = await animState(aPage);
        info(`[phone-a] GIF tap did not open viewer (clickViewer=${clickViewer}): rect=${JSON.stringify(r)} hit=${hitGif} anims=${JSON.stringify(afterTap.anims)} canvases=${afterTap.canvases.length} top=${JSON.stringify((await aPage.text()).split("\n").slice(0, 3))}`);
      }
      if (viewerGif) {
        await aPage.pressBar("palette", touchId());
        const palOverGif = await aPage.waitText("Command palette", 6000);
        pausedInPal = palOverGif && !!(await pollEval(async () => {
          const st = await animState(aPage);
          return st.anims.length === 0;
        }, 6000, 100));
        await aPage.key("Escape", "Escape", 27);
        await aPage.waitGone("Command palette", 6000);
        resumedAfterPal = !!(await pollEval(async () => {
          const st = await animState(aPage);
          return st.anims.some((a) => a.viewer && a.src.startsWith("blob:") && a.complete && a.naturalWidth > 0);
        }, 8000, 150));
        await aPage.key("Escape", "Escape", 27);
        await sleep(150);
      }
    }
    ok("phone-live F6/F7: big emoji stays jumbo beside context menu, and animated GIF plays in viewer, pauses under palette, and resumes",
      jumboSend.ok && gifSend.ok && !!jumboReady && menuOpen &&
      Array.isArray(beside) && beside.some((e) => e.text === "🎉" && e.off < 1.5 && e.fits) &&
      String(jumboClip).startsWith("path(") &&
      !!inlineGif && !!viewerGif && pausedInPal && resumedAfterPal,
      JSON.stringify({ jumboReady: !!jumboReady, menuOpen, besideCount: beside?.length ?? 0, clip: String(jumboClip).slice(0, 32), inlineGif: !!inlineGif, viewerGif: !!viewerGif, pausedInPal, resumedAfterPal }));

    // --- Sessions popup upright (390x844) and short sideways (844x260) ---------------
    info("phone-live: the sessions");
    spare = await logInAtServer(aUser, phPass, "Phone Spare");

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

    // --- Room info -> Room settings: addresses, encryption, who can join (sideways too) ---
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

    // --- First-contact verification with phone as receiver ---------------------------
    info("phone-live: a verification at the first contact");
    cPage = await Page.open("phone-c-desktop", null, 1280, 800);
    const cLogin = await loginViaUi(cPage, cUser, phPass, true);
    const cRecSetup = await setUpRecoveryOn(cPage, phPass);
    const cOpenedLobby = await switchToRoom(cPage, R_CLOBBY);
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

      if (verifyBtnPt) await cPage.click(verifyBtnPt[0], verifyBtnPt[1]);
      cRequested = await cPage.waitFor(
        (t) => /Verification requested|Waiting for|You asked to verify|invitation/i.test(t),
        "ph_c verification request sent",
        15000,
      );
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
      await switchToRoom(aPage, R_ALPHA);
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
      JSON.stringify({ cSync: cLogin.synced, cRec: cRecSetup.why, whoisReady, cRequested, inviteListed, sawSyncCount, sawUnknownSyncCount, heldEncSyncCount, utdSeen, popupBeforeKey, autoPopup, verifyShortOk, aCompare, cCompare, aNamesLen: aNames.length, cNamesLen: cNames.length, sasMatched, aDone, cDone, postVerifySync, stillVerified }));

    // --- What is typed goes only where it was meant to go ----------------------------
    // ph_c logs in on a phone as well and verifies it with emoji. The signing keys its other
    // device sends then are held until half of a recovery key is typed.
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
      const ended = { room: await switchToRoom(dPage, R_CLOBBY) };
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
      ok("phone-live: a message does not go on in the login form that opens as the session ends, and the page's field holds nothing of it",
        ended.room && ended.focused && ended.written && phones.length === 1 && ended.removed && ended.moved &&
        ended.goesOn && ended.nothingLeft && (!ended.asksAgain || ended.dots === 1) && ended.sent === 0,
        JSON.stringify(ended));
    } finally {
      await releaseKeys();
      await cPage.cmd("Fetch.disable").catch(() => {});
      const at = eventListeners.indexOf(keysEntry);
      if (at >= 0) eventListeners.splice(at, 1);
    }
  } finally {
    if (dPage) await dPage.close().catch(() => {});
    if (cPage) await cPage.close().catch(() => {});
    if (aPage) await aPage.close().catch(() => {});
    await leaveAndLogOut(spare.access_token);
    await leaveAndLogOut(aTmp.access_token, [alphaId, betaId]);
    await leaveAndLogOut(bTmp.access_token, [alphaId]);
    await leaveAndLogOut(cTmp.access_token, [cLobbyId]);
  }
}
