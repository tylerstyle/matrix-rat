// The demo's pictures in the viewer, on a computer and on a phone.

import { ok, sleep } from "./driver/run.mjs";
import { CLOSE_WATCHER_SPY, demoUrl, fits, GRID, Page } from "./driver/page.mjs";

// Half-block pictures in #design: timeline thumbnail and full-screen viewer.
export async function pictureViewer({ page, g }) {
  const designAt = await page.find(" design", 0, 25);
  if (designAt) {
    await page.click(designAt[0] + g.cellW * 2, designAt[1]);
    await page.waitFor((t) => t.split("\n")[0].includes("#design"), "#design opened");
  }
  const waitHalfblocks = async (minCells, timeout = 10000) => {
    const end = Date.now() + timeout;
    let stats = { count: 0, coloured: 0, badHtml: 0, first: null };
    while (Date.now() < end) {
      stats = await page.eval(`(() => { const g = ${GRID}; if (!g) return { count: 0, coloured: 0, badHtml: 0, first: null };
        let count = 0, coloured = 0, badHtml = 0, first = null;
        for (const row of g.children) {
          for (const s of row.children) {
            const t = s.textContent || '';
            if (/<[A-Za-z/!?]/.test(t)) badHtml++;
            if (t === '▀' || t === '▄') {
              count++;
              const st = s.getAttribute('style') || '';
              if (st.includes('color:') && st.includes('background-color:')) coloured++;
              if (!first) { const r = s.getBoundingClientRect(); first = [r.left + r.width / 2, r.top + r.height / 2]; }
            }
          }
        }
        return { count, coloured, badHtml, first }; })()`);
      if (stats.count >= minCells) return stats;
      await sleep(100);
    }
    return stats;
  };
  const inlinePic = await waitHalfblocks(100);
  ok("half-block picture renders in #design with coloured cells and valid html",
    inlinePic.count >= 100 && inlinePic.coloured === inlinePic.count && inlinePic.badHtml === 0,
    `${inlinePic.count} half-block cells, ${inlinePic.coloured} coloured, ${inlinePic.badHtml} bad`);
  await page.screenshot("4b-picture.png");

  if (inlinePic.first) {
    await page.click(inlinePic.first[0], inlinePic.first[1]);
  }
  const viewerPic = await waitHalfblocks(inlinePic.count + 1);
  const viewerTitle = (await page.text()).includes("palette.png · 1280×720");
  ok("clicking the picture opens the half-block viewer",
    viewerTitle && viewerPic.count > inlinePic.count && viewerPic.coloured === viewerPic.count && viewerPic.badHtml === 0,
    `${viewerPic.count} half-block cells in viewer`);
  await page.screenshot("4c-viewer.png");
  // Desktop Ctrl-P & F1 open palette/help over viewer, Esc returns to viewer.
  await page.key("p", "KeyP", 80, 2);
  const deskPalOverViewer = await page.waitText("Command palette", 5000);
  await page.key("Escape", "Escape", 27);
  const deskPalClosed = await page.waitGone("Command palette", 5000);
  const deskViewerAfterPal = (await page.text()).includes("palette.png · 1280×720");
  await page.key("F1", "F1", 112);
  const deskHelpOverViewer = await page.waitText("This help", 5000);
  await page.key("Escape", "Escape", 27);
  const deskHelpClosed = await page.waitGone("This help", 5000);
  const deskViewerAfterHelp = (await page.text()).includes("palette.png · 1280×720");
  ok("Task 195: desktop Ctrl-P and F1 open palette/help over the viewer and Esc returns to viewer",
    deskPalOverViewer && deskPalClosed && deskViewerAfterPal && deskHelpOverViewer && deskHelpClosed && deskViewerAfterHelp,
    `pal=${deskPalOverViewer}/${deskPalClosed}/${deskViewerAfterPal} help=${deskHelpOverViewer}/${deskHelpClosed}/${deskViewerAfterHelp}`);
  await page.key("Escape", "Escape", 27);
  await page.waitGone("palette.png · 1280×720");

  // ☰ in the key bar + F1/Ctrl-P open palette/help over the viewer.
  const phoneViewer = await Page.open("demo-phone-viewer", null, 390, 844);
  try {
    await phoneViewer.cmd("Page.addScriptToEvaluateOnNewDocument", { source: CLOSE_WATCHER_SPY });
    await phoneViewer.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await phoneViewer.size(390, 844, true);
    await phoneViewer.navigate(demoUrl);
    await phoneViewer.waitText("Rooms");
    await phoneViewer.waitGeometry((x) => x.rows > 25 && fits(x));
    const backBtn = await phoneViewer.find("Rooms");
    if (backBtn) await phoneViewer.tap(backBtn[0], backBtn[1], 70);
    await phoneViewer.waitText("1 Rooms", 5000);
    const desPt = await phoneViewer.find("design");
    if (desPt) await phoneViewer.tap(desPt[0], desPt[1], 71);
    await phoneViewer.waitFor((t) => t.split("\n").slice(0, 2).join("\n").includes("#design"), "phone #design opened", 5000);
    // Tap the inline half-block picture in #design to open the viewer.
    const picPt = await phoneViewer.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      for (const row of g.children) {
        for (const s of row.children) {
          if (s.textContent === '▀' || s.textContent === '▄') {
            const r = s.getBoundingClientRect();
            return [r.left + r.width / 2, r.top + r.height / 2];
          }
        }
      }
      return null;
    })()`);
    if (picPt) await phoneViewer.tap(picPt[0], picPt[1], 72);
    const pViewerOpen = await phoneViewer.waitText("palette.png", 5000);
    const menuKeyPt = await phoneViewer.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      for (const row of g.children) {
        const line = [...row.children].map((s) => s.textContent || " ").join("");
        if (!line.includes("Esc") || !line.includes("☰")) continue;
        const i = line.indexOf("☰");
        const r = row.children[i].getBoundingClientRect();
        return [r.left + r.width / 2, r.top + r.height / 2];
      }
      return null;
    })()`);
    if (menuKeyPt) await phoneViewer.tap(menuKeyPt[0], menuKeyPt[1], 73);
    const pPalOpen = await phoneViewer.waitText("Command palette", 5000);
    await phoneViewer.key("Escape", "Escape", 27);
    const pPalClosed = await phoneViewer.waitGone("Command palette", 5000);
    const pStillViewer1 = (await phoneViewer.text()).includes("palette.png");
    await phoneViewer.key("F1", "F1", 112);
    const pHelpOpen = await phoneViewer.waitText("This help", 5000);
    await phoneViewer.key("Escape", "Escape", 27);
    const pHelpClosed = await phoneViewer.waitGone("This help", 5000);
    const pStillViewer2 = (await phoneViewer.text()).includes("palette.png");
    ok("Task 195: phone key bar ☰ and F1 open palette/help over the picture viewer and Esc returns to viewer",
      pViewerOpen && !!menuKeyPt && pPalOpen && pPalClosed && pStillViewer1 && pHelpOpen && pHelpClosed && pStillViewer2,
      `open=${pViewerOpen} menu=${!!menuKeyPt} pal=${pPalOpen}/${pPalClosed}/${pStillViewer1} help=${pHelpOpen}/${pHelpClosed}/${pStillViewer2}`);

    // Benign Chromium ResizeObserver loop notifications must never stop the page.
    await phoneViewer.eval(`window.dispatchEvent(new ErrorEvent("error", {
      message: "ResizeObserver loop completed with undelivered notifications.",
      error: null,
    }))`);
    await sleep(100);
    const roOverlay = await phoneViewer.overlay();
    const roNote = await phoneViewer.eval("localStorage.getItem('mr.crash_note')");
    ok("benign ResizeObserver loop ErrorEvent does not stop the page or record a crash note",
      !roOverlay.shown && roNote === null,
      `shown=${roOverlay.shown}, note=${roNote}`);

    // Android Back (native CloseWatcher path on Chrome 126+):
    // 1. Opening nested Palette over Viewer holds one CloseWatcher and never pushes history.state.mrOverlay.
    // 2. Physical Escape closes ONLY Palette (Viewer stays open; zero double-close).
    // 3. Re-opening Palette and calling watcher.requestClose() twice in a row (zero taps in
    //    between) closes Palette, creates a 2nd CloseWatcher without user activation, and
    //    closes Viewer while keeping #design open.
    const urlBeforeBack = await phoneViewer.eval("location.href");
    if (menuKeyPt) await phoneViewer.tap(menuKeyPt[0], menuKeyPt[1], 74);
    const nestedPalOpen1 = await phoneViewer.waitText("Command palette", 5000);
    const cwState1 = await phoneViewer.eval(`(() => {
      const s = window.__mrCloseWatcherSpy;
      return s ? { hasNative: s.hasNative, created: s.created, destroyed: s.destroyed, active: s.created - s.destroyed } : null;
    })()`);
    const sentinelOnCw = await phoneViewer.eval("history.state?.mrOverlay === 1");
    await phoneViewer.key("Escape", "Escape", 27);
    const escPalClosed = await phoneViewer.waitGone("Command palette", 5000);
    await sleep(150);
    const escViewerStillOpen = (await phoneViewer.text()).includes("palette.png");
    const cwStateAfterEsc = await phoneViewer.eval(`(() => {
      const s = window.__mrCloseWatcherSpy;
      return s ? { created: s.created, destroyed: s.destroyed, active: s.created - s.destroyed } : null;
    })()`);
    if (menuKeyPt) await phoneViewer.tap(menuKeyPt[0], menuKeyPt[1], 75);
    const nestedPalOpen2 = await phoneViewer.waitText("Command palette", 5000);
    const cwBeforeReq1 = await phoneViewer.eval(`(() => {
      const s = window.__mrCloseWatcherSpy;
      return s ? { created: s.created, destroyed: s.destroyed, active: s.created - s.destroyed } : null;
    })()`);
    await phoneViewer.eval("window.__mrCloseWatcherSpy.watchers.at(-1).requestClose()");
    const req1PalClosed = await phoneViewer.waitGone("Command palette", 5000);
    const req1ViewerStillOpen = (await phoneViewer.text()).includes("palette.png");
    let cwAfterReq1 = null;
    for (let i = 0; i < 20; i++) {
      cwAfterReq1 = await phoneViewer.eval(`(() => {
        const s = window.__mrCloseWatcherSpy;
        return s ? { created: s.created, destroyed: s.destroyed, active: s.created - s.destroyed } : null;
      })()`);
      if (cwAfterReq1 && cwBeforeReq1 && cwAfterReq1.created === cwBeforeReq1.created + 1 && cwAfterReq1.active === 1) break;
      await sleep(50);
    }
    await phoneViewer.eval("window.__mrCloseWatcherSpy.watchers.at(-1).requestClose()");
    const req2ViewerClosed = await phoneViewer.waitGone("palette.png", 5000);
    const designStillHere = await phoneViewer.waitFor(
      (t) => t.split("\n").slice(0, 2).join("\n").includes("#design"),
      "#design visible after CloseWatcher.requestClose()",
      5000,
    );
    const cwAfterReq2 = await phoneViewer.eval(`(() => {
      const s = window.__mrCloseWatcherSpy;
      return s ? { created: s.created, destroyed: s.destroyed, active: s.created - s.destroyed } : null;
    })()`);
    const backOverlay = await phoneViewer.overlay();
    const urlAfterBack = await phoneViewer.eval("location.href");
    const sentinelAfterCw = await phoneViewer.eval("history.state?.mrOverlay === 1");
    ok("Android Back (CloseWatcher) prevents Escape double-close and closes nested palette + viewer on consecutive requestClose() calls",
      !!cwState1?.hasNative && nestedPalOpen1 && cwState1.active === 1 && !sentinelOnCw &&
      escPalClosed && escViewerStillOpen &&
      cwStateAfterEsc?.created === cwState1.created && cwStateAfterEsc?.active === 1 &&
      nestedPalOpen2 && cwBeforeReq1?.created === cwState1.created && cwBeforeReq1?.active === 1 &&
      req1PalClosed && req1ViewerStillOpen &&
      cwAfterReq1?.created === cwBeforeReq1.created + 1 && cwAfterReq1?.active === 1 &&
      req2ViewerClosed && designStillHere &&
      cwAfterReq2?.created === cwAfterReq1.created && cwAfterReq2?.active === 0 &&
      !backOverlay.shown && urlAfterBack === urlBeforeBack && !sentinelAfterCw,
      `cw1=${JSON.stringify(cwState1)} sent=${sentinelOnCw} esc=${escPalClosed}/${escViewerStillOpen}/${JSON.stringify(cwStateAfterEsc)} req1=${req1PalClosed}/${req1ViewerStillOpen}/${JSON.stringify(cwAfterReq1)} req2=${req2ViewerClosed}/${designStillHere}/${JSON.stringify(cwAfterReq2)} overlay=${backOverlay.shown} sameUrl=${urlAfterBack === urlBeforeBack} sentAfter=${sentinelAfterCw}`);
  } finally {
    await phoneViewer.close();
  }

  // Fallback OverlayHistory path when window.CloseWatcher is unavailable (Firefox / Safari).
  const phoneFallback = await Page.open("demo-phone-fallback", null, 390, 844);
  try {
    await phoneFallback.cmd("Page.addScriptToEvaluateOnNewDocument", {
      source: "delete window.CloseWatcher;",
    });
    await phoneFallback.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await phoneFallback.size(390, 844, true);
    await phoneFallback.navigate(demoUrl);
    await phoneFallback.waitText("Rooms");
    await phoneFallback.waitGeometry((x) => x.rows > 25 && fits(x));
    const noCw = await phoneFallback.eval("typeof window.CloseWatcher === 'undefined'");
    const fbRooms = await phoneFallback.find("Rooms");
    if (fbRooms) await phoneFallback.tap(fbRooms[0], fbRooms[1], 76);
    await phoneFallback.waitText("1 Rooms", 5000);
    const fbDesign = await phoneFallback.find("design");
    if (fbDesign) await phoneFallback.tap(fbDesign[0], fbDesign[1], 77);
    await phoneFallback.waitFor((t) => t.split("\n").slice(0, 2).join("\n").includes("#design"), "fallback #design opened", 5000);
    const fbPic = await phoneFallback.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      for (const row of g.children) {
        for (const s of row.children) {
          if (s.textContent === '▀' || s.textContent === '▄') {
            const r = s.getBoundingClientRect();
            return [r.left + r.width / 2, r.top + r.height / 2];
          }
        }
      }
      return null;
    })()`);
    if (fbPic) await phoneFallback.tap(fbPic[0], fbPic[1], 78);
    const fbViewerOpen = await phoneFallback.waitText("palette.png", 5000);
    const fbMenu = await phoneFallback.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      for (const row of g.children) {
        const line = [...row.children].map((s) => s.textContent || " ").join("");
        if (!line.includes("Esc") || !line.includes("☰")) continue;
        const i = line.indexOf("☰");
        const r = row.children[i].getBoundingClientRect();
        return [r.left + r.width / 2, r.top + r.height / 2];
      }
      return null;
    })()`);
    const fbUrlBefore = await phoneFallback.eval("location.href");
    if (fbMenu) await phoneFallback.tap(fbMenu[0], fbMenu[1], 79);
    const fbPalOpen = await phoneFallback.waitText("Command palette", 5000);
    const fbSent1 = await phoneFallback.eval("history.state?.mrOverlay === 1");
    await phoneFallback.eval("history.back()");
    const fbPalClosed = await phoneFallback.waitGone("Command palette", 5000);
    const fbViewerStillOpen = (await phoneFallback.text()).includes("palette.png");
    let fbSent2 = false;
    for (let i = 0; i < 20; i++) {
      fbSent2 = await phoneFallback.eval("history.state?.mrOverlay === 1");
      if (fbSent2) break;
      await sleep(50);
    }
    await phoneFallback.eval("history.back()");
    const fbViewerClosed = await phoneFallback.waitGone("palette.png", 5000);
    const fbDesignHere = await phoneFallback.waitFor(
      (t) => t.split("\n").slice(0, 2).join("\n").includes("#design"),
      "#design visible after fallback history.back()",
      5000,
    );
    const fbOverlay = await phoneFallback.overlay();
    const fbUrlAfter = await phoneFallback.eval("location.href");
    const fbSentAfter = await phoneFallback.eval("history.state?.mrOverlay === 1");
    ok("Android Back (OverlayHistory fallback without CloseWatcher) closes nested palette and viewer and leaves no sentinel",
      noCw && fbViewerOpen && !!fbMenu && fbPalOpen && fbSent1 && fbPalClosed &&
      fbViewerStillOpen && fbSent2 && fbViewerClosed && fbDesignHere && !fbOverlay.shown &&
      fbUrlAfter === fbUrlBefore && !fbSentAfter,
      `noCw=${noCw} pal=${fbPalOpen}/${fbSent1}/${fbPalClosed} viewer=${fbViewerOpen}/${fbViewerStillOpen}/${fbSent2}/${fbViewerClosed} design=${fbDesignHere} overlay=${fbOverlay.shown} sameUrl=${fbUrlAfter === fbUrlBefore} sentAfter=${fbSentAfter}`);
  } finally {
    await phoneFallback.close();
  }
}
