// The app with made-up rooms (?demo), which needs no server: drawing, keys, the mouse, a resize,
// the title, the viewer, popups on a phone. What a real account adds is in session.mjs.

import { info, ok, sleep } from "./driver/run.mjs";
import { CLOSE_WATCHER_SPY, demoUrl, fits, GRID, Page, sizeNote } from "./driver/page.mjs";

// --- The demo: drawn, keys, a click, the wheel, a resize, the title ------------------

export async function demo() {
  const page = await Page.open("demo", demoUrl);
  const drawn = await page.waitText("Rooms");
  const cspMeta = await page.eval(`document.querySelector('meta[http-equiv="Content-Security-Policy"]')?.getAttribute('content') ?? ''`);
  ok("?demo: served Content-Security-Policy omits style-src-attr",
    cspMeta.includes("style-src 'self'") && !cspMeta.includes("style-src-attr"),
    cspMeta ? "checked" : "missing");
  const g = await page.geometry();
  ok("?demo: the grid is drawn and fills #term with #bar hidden", drawn && fits(g), sizeNote(g));
  const bar = await page.bar();
  ok("?demo: #bar is hidden while running (version kept in DOM)", g.barHidden && /^matrix-rat \d+\.\d+\.\d+$/.test(bar), bar);
  const overlay = await page.overlay();
  ok("?demo: no overlay", !overlay.shown);
  const desktopBar = await page.keybarState();
  ok("?demo (fine pointer): no HTML #keybar and grid key bar hidden by default",
    desktopBar.hasHtml === false && desktopBar.visible === false);
  const fontOk = await page.eval("document.fonts.check('15px MatrixRatMono') && document.fonts.check('bold 15px MatrixRatMono')");
  ok("the bundled font is loaded, regular and bold", fontOk === true);

  // web-perf-1.9: pre-Wasm #splash is hidden after first draw, viewport-fit=cover meta is
  // set, and fine-pointer hover cursors update cleanly with zero steady-frame class churn.
  const splashAndViewport = await page.eval(`(() => {
    const splash = document.getElementById('splash');
    const vp = document.querySelector('meta[name="viewport"]')?.getAttribute('content') ?? '';
    return {
      splashExists: !!splash,
      splashHidden: !!splash?.hidden,
      viewportFitCover: vp.includes('viewport-fit=cover'),
    };
  })()`);
  ok("?demo: #splash exists and is hidden once first frame renders",
    splashAndViewport.splashExists && splashAndViewport.splashHidden,
    JSON.stringify(splashAndViewport));
  ok("?demo: <meta name=\"viewport\"> includes viewport-fit=cover",
    splashAndViewport.viewportFitCover);

  const cursorPts = await page.eval(`(() => {
    const g = ${GRID};
    if (!g || !g.children.length) return null;
    const rows = [...g.children].map((r) => [...r.children].map((s) => s.textContent || ' ').join(''));
    const center = (rowIdx, colIdx) => {
      const cell = g.children[rowIdx]?.children[colIdx];
      if (!cell) return null;
      const r = cell.getBoundingClientRect();
      return [r.left + r.width / 2, r.top + r.height / 2];
    };
    const roomRow = rows.findIndex((r) => r.slice(0, 25).includes(' rust'));
    const splitCol = (() => {
      const r = rows[0].indexOf('╮');
      return r >= 0 ? r : rows[0].indexOf('┐');
    })();
    const compRow = rows.findIndex((r) => r.includes('3 Message'));
    const tlStart = splitCol >= 0 ? splitCol + 2 : 30;
    let bare = null;
    for (let y = 2; y < (compRow > 2 ? compRow : rows.length - 2) && !bare; y++) {
      const tail = rows[y].slice(tlStart, rows[y].length - 3);
      if (tail.trim().length === 0) bare = center(y, Math.min(rows[y].length - 4, tlStart + 10));
    }
    return {
      room: roomRow >= 0 ? center(roomRow, 6) : null,
      splitter: splitCol >= 0 ? center(2, splitCol) : null,
      composer: compRow >= 0 && rows[compRow + 1]
        ? center(compRow + 1, Math.min(rows[compRow + 1].length - 3, tlStart + 4))
        : null,
      bare,
    };
  })()`);
  const termCursorClass = () => page.eval(`(() => {
    const c = document.getElementById('term')?.classList;
    return {
      pointer: !!c?.contains('mr-cursor-pointer'),
      text: !!c?.contains('mr-cursor-text'),
      colResize: !!c?.contains('mr-cursor-col-resize'),
    };
  })()`);
  let hoverRoom = null, hoverSplit = null, dragSplit = null, origSplitCol = -1, newSplitCol = -1,
    releaseSplit = null, dragBareToSplit = null, releaseBareToSplit = null,
    hoverComp = null, hoverBare = null, hoverLeave = null,
    hoverUnderPopup = null, hoverAfterPopup = null, idleClassMutations = -1;
  if (cursorPts?.room && cursorPts?.splitter && cursorPts?.composer && cursorPts?.bare) {
    await page.cmd("Input.dispatchMouseEvent", { type: "mouseMoved", x: cursorPts.room[0], y: cursorPts.room[1] });
    hoverRoom = await termCursorClass();
    await page.cmd("Input.dispatchMouseEvent", { type: "mouseMoved", x: cursorPts.splitter[0], y: cursorPts.splitter[1] });
    hoverSplit = await termCursorClass();
    // Dragging the splitter preserves col-resize across redraws even after the splitter
    // leaves the starting cell, and release refreshes the cursor for the released cell.
    const splitInfo = await page.eval(`(() => {
      const g = ${GRID};
      if (!g || !g.children.length) return null;
      const r0 = [...g.children[0].children].map((s) => s.textContent || ' ').join('');
      const col = r0.indexOf('╮') >= 0 ? r0.indexOf('╮') : r0.indexOf('┐');
      const cell = g.children[2]?.children[col + 2];
      if (col < 0 || !cell) return null;
      const r = cell.getBoundingClientRect();
      return { col, right2: [r.left + r.width / 2, r.top + r.height / 2] };
    })()`);
    if (splitInfo) {
      origSplitCol = splitInfo.col;
      await page.cmd("Input.dispatchMouseEvent", {
        type: "mousePressed", x: cursorPts.splitter[0], y: cursorPts.splitter[1],
        button: "left", buttons: 1, clickCount: 1,
      });
      await page.cmd("Input.dispatchMouseEvent", {
        type: "mouseMoved", x: splitInfo.right2[0], y: splitInfo.right2[1],
        button: "left", buttons: 1,
      });
      await sleep(80);
      dragSplit = await termCursorClass();
      newSplitCol = await page.eval(`(() => {
        const g = ${GRID};
        if (!g || !g.children.length) return -1;
        const r0 = [...g.children[0].children].map((s) => s.textContent || ' ').join('');
        return r0.indexOf('╮') >= 0 ? r0.indexOf('╮') : r0.indexOf('┐');
      })()`);
      await page.cmd("Input.dispatchMouseEvent", {
        type: "mouseReleased", x: splitInfo.right2[0], y: splitInfo.right2[1],
        button: "left", buttons: 0, clickCount: 1,
      });
      await sleep(80);
      releaseSplit = await termCursorClass();
      // Restore the original sidebar width so later checks keep default layout.
      await page.cmd("Input.dispatchMouseEvent", {
        type: "mousePressed", x: splitInfo.right2[0], y: splitInfo.right2[1],
        button: "left", buttons: 1, clickCount: 1,
      });
      await page.cmd("Input.dispatchMouseEvent", {
        type: "mouseMoved", x: cursorPts.splitter[0], y: cursorPts.splitter[1],
        button: "left", buttons: 1,
      });
      await page.cmd("Input.dispatchMouseEvent", {
        type: "mouseReleased", x: cursorPts.splitter[0], y: cursorPts.splitter[1],
        button: "left", buttons: 0, clickCount: 1,
      });
      await sleep(80);
    }
    await page.cmd("Input.dispatchMouseEvent", { type: "mouseMoved", x: cursorPts.composer[0], y: cursorPts.composer[1] });
    hoverComp = await termCursorClass();
    await page.cmd("Input.dispatchMouseEvent", { type: "mouseMoved", x: cursorPts.bare[0], y: cursorPts.bare[1] });
    hoverBare = await termCursorClass();
    await page.eval(`(() => {
      window.__mrCursorMut = 0;
      window.__mrCursorObs = new MutationObserver((list) => { window.__mrCursorMut += list.length; });
      window.__mrCursorObs.observe(document.getElementById('term'), { attributes: true, attributeFilter: ['class'] });
    })()`);
    await sleep(250);
    idleClassMutations = await page.eval(`(() => { window.__mrCursorObs?.disconnect(); return window.__mrCursorMut; })()`);
    // Dragging from a bare cell onto the splitter keeps default mid-drag, then updates
    // to col-resize immediately on release without an extra mouseMoved.
    await page.cmd("Input.dispatchMouseEvent", {
      type: "mousePressed", x: cursorPts.bare[0], y: cursorPts.bare[1],
      button: "left", buttons: 1, clickCount: 1,
    });
    await page.cmd("Input.dispatchMouseEvent", {
      type: "mouseMoved", x: cursorPts.splitter[0], y: cursorPts.splitter[1],
      button: "left", buttons: 1,
    });
    await sleep(80);
    dragBareToSplit = await termCursorClass();
    await page.cmd("Input.dispatchMouseEvent", {
      type: "mouseReleased", x: cursorPts.splitter[0], y: cursorPts.splitter[1],
      button: "left", buttons: 0, clickCount: 1,
    });
    await sleep(80);
    releaseBareToSplit = await termCursorClass();
    await page.cmd("Input.dispatchMouseEvent", { type: "mouseMoved", x: cursorPts.room[0], y: cursorPts.room[1] });
    // Opening and closing Help with keys updates hover cursor without moving the pointer.
    await page.key("F1", "F1", 112);
    await page.waitText("This help");
    await sleep(80);
    hoverUnderPopup = await termCursorClass();
    await page.key("Escape", "Escape", 27);
    await page.waitGone("This help");
    await sleep(80);
    hoverAfterPopup = await termCursorClass();
    await page.eval(`document.getElementById('term')?.dispatchEvent(new PointerEvent('pointerleave', { pointerType: 'mouse', bubbles: false }))`);
    hoverLeave = await termCursorClass();
  }
  const only = (c, k) => !!c && c.pointer === (k === 'pointer') && c.text === (k === 'text') && c.colResize === (k === 'colResize');
  ok("?demo: hover cursors switch between pointer, col-resize, text, and default with zero idle class mutations and update under a resting pointer",
    only(hoverRoom, 'pointer') && only(hoverSplit, 'colResize') &&
    origSplitCol >= 0 && newSplitCol === origSplitCol + 2 &&
    only(dragSplit, 'colResize') && only(releaseSplit, 'colResize') &&
    only(dragBareToSplit, 'none') && only(releaseBareToSplit, 'colResize') &&
    only(hoverComp, 'text') && only(hoverBare, 'none') &&
    only(hoverUnderPopup, 'none') && only(hoverAfterPopup, 'pointer') &&
    only(hoverLeave, 'none') && idleClassMutations === 0,
    JSON.stringify({
      hoverRoom, hoverSplit, origSplitCol, newSplitCol, dragSplit, releaseSplit,
      dragBareToSplit, releaseBareToSplit, hoverComp, hoverBare,
      hoverUnderPopup, hoverAfterPopup, hoverLeave, idleClassMutations,
    }));

  // Visible text cursor in the browser grid (CSS class mr-cursor, moves with Left/Right,
  // hides when Help has focus, shows in modal line fields). Restore composer focus after
  // the hover check's bare-cell drag moved focus to the timeline.
  await page.key("3", "Digit3", 51, 1);
  await page.type("abcd");
  await page.waitText("abcd");
  await sleep(80);
  const cEnd = await page.gridCursor();
  await page.key("ArrowLeft", "ArrowLeft", 37);
  await page.key("ArrowLeft", "ArrowLeft", 37);
  await sleep(80);
  const cLeft = await page.gridCursor();
  await page.key("ArrowRight", "ArrowRight", 39);
  await sleep(80);
  const cRight = await page.gridCursor();
  await page.key("F1", "F1", 112);
  await page.waitText("This help");
  await sleep(80);
  const cHelp = await page.gridCursor();
  await page.key("Escape", "Escape", 27);
  await page.waitGone("This help");
  await page.key("c", "KeyC", 67, 2);
  await page.waitGone("abcd");
  ok("visible text cursor (.mr-cursor) in grid follows Left/Right and hides in Help",
    cEnd?.count === 1 && cLeft?.count === 1 && cRight?.count === 1 &&
    cLeft.y === cEnd.y && cLeft.x === cEnd.x - 2 && cRight.x === cEnd.x - 1 &&
    cHelp?.count === 0,
    `end=(${cEnd?.x},${cEnd?.y}) left=(${cLeft?.x},${cLeft?.y}) right=(${cRight?.x},${cRight?.y}) help=${cHelp?.count}`);

  let title = await page.title();
  for (let i = 0; i < 50 && !/^matrix-rat \(\d+\)$/.test(title); i++) {
    await sleep(100);
    title = await page.title();
  }
  ok("the title has the unread count", /^matrix-rat \(\d+\)$/.test(title), title);
  await page.screenshot("2-demo.png");

  // A key: F1 opens the help, Escape closes it.
  await page.key("F1", "F1", 112);
  const help = await page.waitText("This help");
  ok("a key reaches the app: F1 opens the help", help);
  // The browser platform hides what the browser cannot do: Quit, Suspend, search
  // everywhere (whose Ctrl-G stays the browser's).
  const helpText = await page.text();
  const hidden = ["Ctrl-Q", "Suspend to the shell", "Search all rooms"].filter((h) => helpText.includes(h));
  ok("the help lists no action the browser hides", help && hidden.length === 0, hidden.join(", ") || "none listed");
  ok("Help shows matrix-rat version on its top border", /matrix-rat \d+\.\d+\.\d+/.test(helpText));
  await page.screenshot("3-help.png");
  await page.key("Escape", "Escape", 27);
  ok("Escape closes it", await page.waitGone("This help"));

  // Track defaultPrevented on bubble-phase keydown (after the shell's document listener).
  // Record the app's exact defaultPrevented decision first, then stop unprevented Ctrl
  // browser shortcuts (reload, find bar, DevTools inspector) from disrupting the rest of
  // this test page.
  await page.eval(`(() => {
    window.__keys = [];
    window.addEventListener("keydown", (e) => {
      window.__keys.push({ key: e.key, ctrl: e.ctrlKey, prevented: e.defaultPrevented });
      if (!e.defaultPrevented && e.ctrlKey) e.preventDefault();
    });
    return true;
  })()`);
  const lastKey = () => page.eval("window.__keys.at(-1) ?? null");

  // Chords bound in the browser: Ctrl-P, Ctrl-F and Ctrl-K reach the app with defaultPrevented.
  await page.key("p", "KeyP", 80, 2);
  const ctrlP = await lastKey();
  ok("Ctrl-P reaches the app with defaultPrevented: the palette",
    (await page.waitText("Command palette")) && ctrlP?.prevented === true,
    `prevented=${ctrlP?.prevented}`);
  // Typed into the palette: "quit" finds no Quit.
  for (const [ch, code, keyCode] of [["q", "KeyQ", 81], ["u", "KeyU", 85], ["i", "KeyI", 73], ["t", "KeyT", 84]]) {
    await page.key(ch, code, keyCode, 0, ch);
  }
  const typed = await page.waitText("quit", 5000);
  await sleep(300);
  const palette = await page.text();
  ok("the palette finds no Quit", typed && !palette.includes("Quit"));
  await page.screenshot("3-palette.png");
  await page.key("Escape", "Escape", 27);
  await page.waitGone("Command palette");

  await page.key("f", "KeyF", 70, 2);
  const ctrlF = await lastKey();
  ok("Ctrl-F reaches the app with defaultPrevented: find in room",
    (await page.waitText("Enter older")) && ctrlF?.prevented === true,
    `prevented=${ctrlF?.prevented}`);
  await page.key("Escape", "Escape", 27);
  await page.waitGone("Enter older");

  // Paste reaches the composer while the grid takes keys (focus is on the composer).
  // Ctrl-V itself must not be prevented so the browser fires the paste event.
  await page.key("v", "KeyV", 86, 2);
  const ctrlV = await lastKey();
  ok("Ctrl-V stays the browser's (default not prevented)", ctrlV?.prevented === false,
    `prevented=${ctrlV?.prevented}`);
  const pasteResult = await page.eval(`(() => {
    const dt = new DataTransfer();
    dt.setData("text/plain", "pasted-from-smoke");
    const ev = new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true });
    document.dispatchEvent(ev);
    return ev.defaultPrevented;
  })()`);
  const pasted = await page.waitText("pasted-from-smoke", 5000);
  ok("paste reaches the composer", pasted && pasteResult === true, `prevented=${pasteResult}`);
  // Ctrl-Shift-C (DevTools inspector) must stay the browser's and NOT clear the draft.
  await page.key("C", "KeyC", 67, 2 | 8);
  const ctrlShiftC = await lastKey();
  await sleep(150);
  ok("Ctrl-Shift-C stays the browser's and keeps the draft",
    ctrlShiftC?.prevented === false && (await page.text()).includes("pasted-from-smoke"),
    `prevented=${ctrlShiftC?.prevented}`);
  // Clear the draft with Ctrl-C (which is bound while the draft is non-empty).
  await page.key("c", "KeyC", 67, 2);
  const ctrlC = await lastKey();
  ok("Ctrl-C clears a non-empty draft",
    (await page.waitGone("pasted-from-smoke", 5000)) && ctrlC?.prevented === true,
    `prevented=${ctrlC?.prevented}`);
  // Ctrl-Shift-K (Firefox Web Console) must stay the browser's and NOT focus the filter.
  await page.key("K", "KeyK", 75, 2 | 8);
  const ctrlShiftK = await lastKey();
  ok("Ctrl-Shift-K stays the browser's (default not prevented)",
    ctrlShiftK?.prevented === false,
    `prevented=${ctrlShiftK?.prevented}`);

  await page.key("k", "KeyK", 75, 2);
  const ctrlK = await lastKey();
  for (const [ch, code, keyCode] of [["r", "KeyR", 82], ["u", "KeyU", 85], ["s", "KeyS", 83], ["t", "KeyT", 84]]) {
    await page.key(ch, code, keyCode, 0, ch);
  }
  const filtered = await page.waitFor((t) => t.includes("rust") && !t.includes("off-topic"), "room filter narrowed to rust", 5000);
  ok("Ctrl-K reaches the app with defaultPrevented: room filter",
    filtered && ctrlK?.prevented === true,
    `prevented=${ctrlK?.prevented}`);
  await page.key("Escape", "Escape", 27);
  await page.waitText("off-topic");

  // Chords the browser keeps: Ctrl-G (hidden SearchEverywhere), Ctrl-R (reload), Ctrl-Q (hidden Quit).
  await page.key("g", "KeyG", 71, 2);
  const ctrlG = await lastKey();
  await sleep(250);
  const afterG = await page.text();
  ok("Ctrl-G stays the browser's (default not prevented, no search all rooms)",
    ctrlG?.prevented === false && !afterG.includes("Search all rooms"),
    `prevented=${ctrlG?.prevented}`);

  await page.key("r", "KeyR", 82, 2);
  const ctrlR = await lastKey();
  await sleep(250);
  ok("Ctrl-R stays the browser's (default not prevented)",
    ctrlR?.prevented === false && (await page.text()).includes("Rooms"),
    `prevented=${ctrlR?.prevented}`);

  await page.key("q", "KeyQ", 81, 2);
  const ctrlQ = await lastKey();
  await sleep(300);
  const still = await page.overlay();
  ok("Ctrl-Q stays the browser's and does not close the app",
    ctrlQ?.prevented === false && !still.shown && (await page.text()).includes("Rooms"),
    `prevented=${ctrlQ?.prevented}`);

  // "Allow notifications" in the settings asks the browser, inside the click.
  await page.eval(`(() => { window.__asked = [];
    const ask = Notification.requestPermission.bind(Notification);
    Notification.requestPermission = () => {
      window.__asked.push(navigator.userActivation ? navigator.userActivation.isActive : null);
      return ask(); };
    return true; })()`);
  await page.key("F2", "F2", 113);
  const allow = (await page.waitText("Allow notifications")) ? await page.find("Allow notifications") : null;
  if (allow) {
    await page.click(allow[0], allow[1]);
    await sleep(500);
  }
  const asked = await page.eval("window.__asked");
  ok("Allow notifications asks the browser, inside the click", !!allow && asked.length === 1 && asked[0] === true,
    allow ? `asked ${asked.length} time(s), in the gesture: ${asked.join(", ") || "-"}` : "no Allow in the settings");
  // What the browser answered is in the row. (A headless browser has nobody to ask: its
  // answer is whatever `Notification.permission` says now.)
  const permission = await page.eval("Notification.permission");
  if (permission === "default") {
    ok("not answered: the row still offers Allow", (await page.text()).includes("Allow notifications"), permission);
  } else {
    const said = permission === "granted" ? "allowed" : "blocked";
    const shown = await page.waitText(said, 5000);
    ok(`the browser's answer reaches the row: ${said}, and Allow is gone`,
      shown && !(await page.text()).includes("Allow notifications"), `Notification.permission is ${permission}`);
  }
  await page.screenshot("3-settings.png");
  await page.key("Escape", "Escape", 27);
  await page.waitGone("Notification keywords");

  // A click on a room in the room list (its first 25 columns) opens it.
  const target = ["design", "off-topic", "nixos", "bob"];
  let clicked = null;
  for (const name of target) {
    const at = await page.find(` ${name}`, 0, 25);
    if (at) {
      clicked = name;
      await page.click(at[0] + g.cellW * 2, at[1]);
      break;
    }
  }
  const opened = clicked && (await page.waitFor((t) => t.split("\n")[0].includes(`#${clicked}`) || t.split("\n")[0].includes(` ${clicked} `), `${clicked} opened`));
  ok("a click reaches the app: the room clicked in the list opens", !!opened, clicked ?? "no room found");
  const after = await page.title();
  info(`title before the click: ${title}, after: ${after}`);
  await page.screenshot("4-room.png");

  // Half-block pictures in #design: timeline thumbnail and full-screen viewer.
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

  // Grid cell geometry: emoji, CJK, braille spinner, and the failed-
  // image placeholder (`🖼  ...`) must keep every span at column * cellW (±0.5 px), keep
  // uniform row height/top, align the right border with plain rows above/below, and paint
  // selected-row background across both cells of wide glyphs without a hole.
  const composerCell = await page.find("3 Message");
  if (composerCell) {
    await page.click(composerCell[0], composerCell[1] + g.cellH);
  }
  await page.eval(`(() => {
    const dt = new DataTransfer();
    dt.setData("text/plain", "mix 😀🎉 你好 ⠋ 🖼  photo.jpg — too large");
    document.dispatchEvent(new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }));
    return true;
  })()`);
  await page.waitText("photo.jpg — too large", 5000);
  await page.key("Enter", "Enter", 13);
  await page.waitFor((t) => {
    const lines = t.split("\n");
    return lines.some((l) => l.includes("mix") && l.includes("photo.jpg — too large") && !l.includes("3 Message"));
  }, "mixed emoji/CJK/braille/placeholder message sent", 5000);
  // Click the sent message so it gets the selected-row background, then inspect geometry.
  const sentAt = await page.find("photo.jpg", 26);
  if (sentAt) {
    await page.click(sentAt[0], sentAt[1]);
    await sleep(150);
  }
  const gridGeom = await page.eval(`(() => {
    const g = ${GRID};
    const rootStyle = getComputedStyle(document.documentElement);
    const cssCellW = parseFloat(rootStyle.getPropertyValue("--mr-cell-w"));
    const cssCellH = parseFloat(rootStyle.getPropertyValue("--mr-cell-h"));
    const cssScale = parseFloat(rootStyle.getPropertyValue("--mr-wide-scale"));
    const rows = [...g.children];
    const gridLeft = g.getBoundingClientRect().left;
    let targetRowIdx = -1;
    let composerRowIdx = -1;
    for (let r = 0; r < rows.length; r++) {
      const txt = [...rows[r].children].map(s => s.textContent || "").join("");
      if (txt.includes("mix") && txt.includes("photo.jpg")) targetRowIdx = r;
      if (txt.includes("📎") && txt.includes("🙂")) composerRowIdx = r;
    }
    const checkRow = (r) => {
      if (r < 0 || r >= rows.length) return null;
      const spans = [...rows[r].children];
      const rowRect = rows[r].getBoundingClientRect();
      let maxLeftErr = 0, maxTopErr = 0, maxHeightErr = 0;
      const wideSpans = [];
      for (let c = 0; c < spans.length; c++) {
        const rect = spans[c].getBoundingClientRect();
        const errL = Math.abs((rect.left - gridLeft) - c * cssCellW);
        const errT = Math.abs(rect.top - rowRect.top);
        const errH = Math.abs(rect.height - cssCellH);
        if (errL > maxLeftErr) maxLeftErr = errL;
        if (errT > maxTopErr) maxTopErr = errT;
        if (errH > maxHeightErr) maxHeightErr = errH;
        if (spans[c].classList.contains("mr-wide")) {
          wideSpans.push({
            col: c,
            sym: spans[c].textContent || "",
            width: rect.width,
            bg: getComputedStyle(spans[c]).backgroundColor,
            tailMarked: spans[c + 1]?.classList.contains("mr-wide-tail") ?? false,
          });
        }
      }
      const rightEdge = spans[spans.length - 1].getBoundingClientRect().right;
      const aboveRight = r > 0 ? rows[r - 1].lastElementChild.getBoundingClientRect().right : rightEdge;
      const belowRight = r + 1 < rows.length ? rows[r + 1].lastElementChild.getBoundingClientRect().right : rightEdge;
      const plainCell = spans.slice(26).find(s => s.textContent === "m");
      return {
        row: r,
        cols: spans.length,
        maxLeftErr: +maxLeftErr.toFixed(3),
        maxTopErr: +maxTopErr.toFixed(3),
        maxHeightErr: +maxHeightErr.toFixed(3),
        borderDiffAbove: +Math.abs(rightEdge - aboveRight).toFixed(3),
        borderDiffBelow: +Math.abs(rightEdge - belowRight).toFixed(3),
        plainBg: plainCell ? getComputedStyle(plainCell).backgroundColor : null,
        wideSpans,
      };
    };
    return {
      cssCellW,
      cssCellH,
      cssScale,
      target: checkRow(targetRowIdx),
      composer: checkRow(composerRowIdx),
    };
  })()`);
  const wideSyms = (gridGeom.target?.wideSpans ?? []).map((w) => w.sym);
  const allWideWidthOk = (gridGeom.target?.wideSpans ?? []).every(
    (w) => Math.abs(w.width - gridGeom.cssCellW * 2) <= 0.5 && w.tailMarked &&
      (w.col < 26 || !gridGeom.target.plainBg || w.bg === gridGeom.target.plainBg)
  );
  ok("grid cells lock to column * cellW on emoji, CJK, braille spinner, and image placeholder rows",
    gridGeom.cssCellW > 0 && gridGeom.cssCellH > 0 &&
    gridGeom.cssScale >= 0.5 && gridGeom.cssScale <= 1.0 &&
    !!gridGeom.target && !!gridGeom.composer &&
    gridGeom.target.maxLeftErr <= 0.5 &&
    gridGeom.target.maxTopErr <= 0.5 &&
    gridGeom.target.maxHeightErr <= 0.5 &&
    gridGeom.target.borderDiffAbove <= 0.5 &&
    gridGeom.target.borderDiffBelow <= 0.5 &&
    gridGeom.composer.maxLeftErr <= 0.5 &&
    gridGeom.composer.borderDiffAbove <= 0.5 &&
    wideSyms.includes("😀") && wideSyms.includes("你") && wideSyms.includes("🖼") &&
    allWideWidthOk,
    `cell=${gridGeom.cssCellW?.toFixed(2)}x${gridGeom.cssCellH?.toFixed(2)} scale=${gridGeom.cssScale} ` +
    `targetErr=(L:${gridGeom.target?.maxLeftErr} T:${gridGeom.target?.maxTopErr} H:${gridGeom.target?.maxHeightErr} ` +
    `R:${gridGeom.target?.borderDiffAbove}/${gridGeom.target?.borderDiffBelow}) wide=[${wideSyms.join(",")}] bgMatch=${allWideWidthOk}`);
  await page.screenshot("4d-emoji-geometry.png");

  // A resize: the grid is measured and drawn again at the new size.
  await page.size(900, 600);
  const smaller = await page.waitGeometry((x) => x.columns < g.columns && x.rows < g.rows && fits(x));
  ok("a window resize draws the grid again at the new size", smaller.columns < g.columns && smaller.rows < g.rows && fits(smaller),
    `${sizeNote(g)} -> ${sizeNote(smaller)}`);
  await page.screenshot("5-resized.png");
  await page.size(1280, 800);
  const back = await page.waitGeometry((x) => x.columns === g.columns && x.rows === g.rows && fits(x));
  ok("and back", back.columns === g.columns && back.rows === g.rows && fits(back), sizeNote(back));

  // The wheel over the messages scrolls them in pixel mode (deltaMode === 0): in a small
  // window, where the messages of #rust do not fit.
  await page.size(720, 420);
  const small = await page.waitGeometry((x) => x.rows < 24 && fits(x));
  const rust = await page.find(" rust", 0, 25);
  if (rust) await page.click(rust[0] + small.cellW * 2, rust[1]);
  await page.waitFor((t) => t.split("\n")[0].includes("#rust"), "#rust opened");
  await sleep(300);
  await page.eval(`(() => {
    window.__wheels = [];
    document.getElementById("term").addEventListener("wheel", (e) => {
      window.__wheels.push({ mode: e.deltaMode, dy: e.deltaY, prevented: e.defaultPrevented });
    });
    return true;
  })()`);
  const before = await page.text();
  const [x, y] = [small.term.left + small.columns * small.cellW * 0.7, small.term.top + small.rows * small.cellH * 0.4];
  for (let i = 0; i < 3; i++) {
    await page.cmd("Input.dispatchMouseEvent", { type: "mouseWheel", x, y, deltaX: 0, deltaY: -100 });
  }
  const scrolled = await page.waitFor((t) => t !== before, "the messages to scroll", 5000);
  const wheels = await page.eval("window.__wheels");
  const pixelWheel = wheels.length >= 3 && wheels.every((w) => w.mode === 0 && w.prevented === true);
  ok("the wheel in pixel mode scrolls the messages", scrolled && pixelWheel,
    `${sizeNote(small)}, ${wheels.length} events, mode=${wheels[0]?.mode ?? "-"}`);
  await page.screenshot("6-wheel.png");

  // Alt-P (last_room) switches back to the previously visited room (#rust -> #design -> #rust).
  await page.key("p", "KeyP", 80, 1);
  const altPToDesign = await page.waitFor((t) => t.split("\n")[0].includes("#design"), "Alt-P switched back to #design", 5000);
  await page.key("p", "KeyP", 80, 1);
  const altPToRust = await page.waitFor((t) => t.split("\n")[0].includes("#rust"), "Alt-P toggled back to #rust", 5000);
  ok("Alt-P switches back to the previously visited room",
    altPToDesign && altPToRust,
    `toDesign=${altPToDesign}, toRust=${altPToRust}`);

  // Badging API: setAppBadge matches tab title count when window_title
  // is on, clears on toggle off, re-sets on toggle on, and ignores rejected promises.
  const badgePage = await Page.open("demo-badge", null, 1280, 800, "dark", page.context);
  try {
    await badgePage.cmd("Page.addScriptToEvaluateOnNewDocument", {
      source: `(() => {
        window.__badgeCalls = [];
        navigator.setAppBadge = (n) => {
          window.__badgeCalls.push(["set", n]);
          return Promise.reject(new Error("stub-rejected"));
        };
        navigator.clearAppBadge = () => {
          window.__badgeCalls.push(["clear", 0]);
          return Promise.resolve();
        };
      })()`,
    });
    await badgePage.navigate(demoUrl);
    await badgePage.waitText("Rooms", 20000);
    let badgeTitle = await badgePage.title();
    for (let i = 0; i < 50 && !/^matrix-rat \(\d+\)$/.test(badgeTitle); i++) {
      await sleep(100);
      badgeTitle = await badgePage.title();
    }
    const expectedCount = Number(badgeTitle.match(/\((\d+)\)/)?.[1] ?? "0");
    await sleep(100);
    const afterBoot = await badgePage.eval("window.__badgeCalls.slice()");
    const hasInitialSet = expectedCount > 0 && afterBoot.some((c) => c[0] === "set" && c[1] === expectedCount);
    // Toggle Window title off via Command Palette -> clearAppBadge()
    await badgePage.key("p", "KeyP", 80, 2);
    await badgePage.waitText("Command palette");
    await badgePage.type("Window title");
    await sleep(100);
    await badgePage.key("Enter", "Enter", 13);
    await sleep(200);
    const titleOff = await badgePage.title();
    const afterOff = await badgePage.eval("window.__badgeCalls.slice()");
    const clearedOnOff = titleOff === "matrix-rat" && afterOff.at(-1)?.[0] === "clear";
    // Toggle Window title back on -> setAppBadge(expectedCount)
    await badgePage.key("p", "KeyP", 80, 2);
    await badgePage.waitText("Command palette");
    await badgePage.type("Window title");
    await sleep(100);
    await badgePage.key("Enter", "Enter", 13);
    await sleep(200);
    const titleOn = await badgePage.title();
    const afterOn = await badgePage.eval("window.__badgeCalls.slice()");
    const setAgain = titleOn === `matrix-rat (${expectedCount})` &&
      afterOn.at(-1)?.[0] === "set" && afterOn.at(-1)?.[1] === expectedCount;
    ok("Badging API: setAppBadge matches tab title count, clears when Window title toggles off, and ignores rejected promises",
      hasInitialSet && clearedOnOff && setAgain,
      `count=${expectedCount}, calls=${JSON.stringify(afterOn)}`);
  } finally {
    await badgePage.close();
  }

  // Browser phone and monitor bottom bars, and the top `‹ Rooms` button.
  const phoneBars = await Page.open("demo-bars-phone", null, 390, 844);
  try {
    await phoneBars.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await phoneBars.size(390, 844, true);
    await phoneBars.navigate(demoUrl);
    await phoneBars.waitText("‹ Rooms");
    await phoneBars.waitGeometry((x) => x.rows > 25 && fits(x));
    const pText = await phoneBars.text();
    const pLines = pText.split("\n");
    const pTop = pLines[0] ?? "";
    const pBot = pLines[pLines.length - 1] ?? "";
    const atIdx = pBot.indexOf("@1");
    const leftPad = atIdx;
    const rightPad = pBot.length - atIdx - 2;
    const phoneTopOk = pTop.includes("‹ Rooms") && !pTop.includes("☰ Rooms");
    const phoneBotOk = atIdx >= 0 && Math.abs(leftPad - rightPad) <= 1
      && !/[●◌○✕]/.test(pBot) && !/F1|F2|F3|Ctrl-P|☰ rooms|demo data/.test(pBot);
    const rowPos = () => phoneBars.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      const rows = [...g.children].map((r) => r.textContent || "");
      return { total: rows.length, composer: rows.findIndex((r) => r.includes("3 Message")),
        keybar: rows.findIndex((r) => r.includes("Esc") && r.includes("Tab")) };
    })()`);
    const beforeRows = await rowPos();
    const chevPt = await phoneBars.findInRow("‹ Rooms", 0);
    if (chevPt) await phoneBars.tap(chevPt[0], chevPt[1], 81);
    const openedList = await phoneBars.waitText("1 Rooms", 5000);
    const rustPt = await phoneBars.find("rust");
    if (rustPt) await phoneBars.tap(rustPt[0], rustPt[1], 82);
    await phoneBars.waitText("‹ Rooms", 5000);
    // Expanded tap target on phone bottom bar — tapping 2 cells right of "@1"'s
    // text (blank padding cell) still hits StatusMentions and jumps to #design.
    const atOffPt = await phoneBars.eval(`(() => {
      const g = ${GRID}; if (!g || !g.children.length) return null;
      const row = g.children[g.children.length - 1];
      const cells = [...row.children];
      const line = cells.map((s) => s.textContent || " ").join("");
      const i = line.indexOf("@1");
      if (i < 0 || i + 3 >= cells.length) return null;
      const blank = (cells[i + 3].textContent || "").trim() === "";
      const r = cells[i + 3].getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2, blank };
    })()`);
    if (atOffPt) await phoneBars.tap(atOffPt.x, atOffPt.y, 83);
    const jumpedDesign = await phoneBars.waitFor(
      (t) => t.split("\n").slice(0, 2).join("\n").includes("#design"),
      "jump to #design from 2 cells right of @1",
      5000,
    );
    await sleep(150);
    const afterLines = (await phoneBars.text()).split("\n");
    const afterBot = afterLines[afterLines.length - 1] ?? "";
    const afterRows = await rowPos();
    ok("demo phone bars: ‹ Rooms opens list, @1 is centered without sync dot, tapping 2 cells right of @1 jumps to #design leaving 1 blank bottom row with stationary composer/keybar",
      phoneTopOk && phoneBotOk && openedList && !!atOffPt?.blank && jumpedDesign && afterBot.trim() === ""
      && afterRows?.total === beforeRows?.total
      && afterRows?.composer === beforeRows?.composer
      && afterRows?.keybar === beforeRows?.keybar,
      `top=${phoneTopOk}, bot=${JSON.stringify(pBot)}, pads=${leftPad}/${rightPad}, list=${openedList}, atOff=${JSON.stringify(atOffPt)}, jump=${jumpedDesign}, rows=${JSON.stringify(beforeRows)}->${JSON.stringify(afterRows)}`);
  } finally {
    await phoneBars.close();
  }

  const monBars = await Page.open("demo-bars-monitor", demoUrl, 1280, 800);
  try {
    await monBars.waitText("Rooms");
    const mText = await monBars.text();
    const mBot = mText.split("\n").at(-1) ?? "";
    const monBotOk = mBot.includes("@1 in 1 room")
      && mBot.includes("Ctrl-P commands")
      && mBot.includes("F1 help")
      && mBot.includes("F2 settings")
      && mBot.includes("F3 rat-dark")
      && !mBot.includes("● demo data")
      && !mBot.includes("Enter send");
    const monAtPt = await monBars.findInRow("@1 in 1 room", -1);
    if (monAtPt) await monBars.click(monAtPt[0], monAtPt[1]);
    const monJumped = await monBars.waitFor((t) => (t.split("\n")[0] ?? "").includes("#design"), "monitor jump to #design", 5000);
    const palPt = await monBars.findInRow("Ctrl-P commands", -1);
    if (palPt) await monBars.click(palPt[0], palPt[1]);
    const monPal = await monBars.waitText("Command palette", 5000);
    ok("demo monitor bar: shows @1 in 1 room and 4 fixed right buttons, clicking @1 opens #design, clicking Ctrl-P commands opens palette",
      monBotOk && monJumped && monPal,
      `bot=${JSON.stringify(mBot)}, jump=${monJumped}, pal=${monPal}`);
  } finally {
    await monBars.close();
  }

  // Desktop 1920x1080 emoji picker size cap + single-layer #backdrop dim
  // overlay (zero per-cell Modifier::DIM churn across background grid cells, zero steady-
  // frame #backdrop mutations, works in both dark and light themes with zero CSP issues).
  const deskEmoji = await Page.open("demo-emoji-backdrop", demoUrl, 1920, 1080);
  try {
    await deskEmoji.waitText("Rooms");
    await sleep(150);
    const backdropState = () => deskEmoji.eval(`(() => {
      const bd = document.getElementById('backdrop');
      if (!bd) return null;
      const cs = getComputedStyle(bd);
      const rects = [...bd.querySelectorAll('.mr-backdrop-rect')]
        .filter((el) => !el.hidden && getComputedStyle(el).display !== 'none')
        .map((el) => {
          const r = el.getBoundingClientRect();
          return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height, bg: getComputedStyle(el).backgroundColor };
        });
      return {
        hidden: bd.hidden === true,
        display: cs.display,
        opacity: parseFloat(cs.opacity),
        pointerEvents: cs.pointerEvents,
        rects,
      };
    })()`);
    const findPopupBox = (needle) => deskEmoji.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      const rows = [...g.children];
      for (let ri = 0; ri < rows.length; ri++) {
        const cells = [...rows[ri].children];
        for (let l = 0; l < cells.length; l++) {
          if (cells[l].textContent !== '╭') continue;
          let r = l + 1;
          while (r < cells.length && cells[r].textContent !== '╮') r++;
          if (r >= cells.length) continue;
          const title = cells.slice(l, r + 1).map((c) => c.textContent || '').join('');
          if (!title.includes(${JSON.stringify(needle)})) continue;
          const lr = cells[l].getBoundingClientRect();
          const rr = cells[r].getBoundingClientRect();
          let bottom = lr.bottom;
          for (let bi = ri + 1; bi < rows.length; bi++) {
            const bcells = [...rows[bi].children];
            if (bcells[l]?.textContent === '╰') {
              bottom = bcells[l].getBoundingClientRect().bottom;
              break;
            }
          }
          return { left: lr.left, top: lr.top, right: rr.right, bottom };
        }
      }
      return null;
    })()`);

    const idleBd = await backdropState();
    const totalSpans = await deskEmoji.eval(`document.querySelectorAll('#term_ratzilla_grid span').length`);
    // Observe grid span style mutations while opening the emoji picker.
    await deskEmoji.eval(`(() => {
      window.__gridMutations = new Set();
      window.__gridObserver = new MutationObserver((list) => {
        for (const m of list) { if (m.target.tagName === 'SPAN') window.__gridMutations.add(m.target); }
      });
      window.__gridObserver.observe(document.getElementById('term_ratzilla_grid'), { attributes: true, attributeFilter: ['style'], subtree: true });
      return true;
    })()`);

    // 1. Standalone `r` opens native #quick-react-pill (7 slots + +, chat NOT dimmed);
    //    clicking `+` morphs straight into native #emoji-overlay. Measure first-open time
    //    at 4× CPU throttling (cold TofuProbe strip-batching).
    const pollTrue = async (fn, ms) => {
      const end = Date.now() + ms;
      while (Date.now() < end) {
        if (await fn()) return true;
        await sleep(15);
      }
      return false;
    };
    const openPill = async (page) => {
      await page.key("2", "Digit2", 50, 1); // Alt-2 focus timeline
      await page.key("r", "KeyR", 82, 0, "r");
      // The pill comes with the next frame, which a busy machine draws late.
      return pollTrue(() => page.eval(`(() => {
        const p = document.getElementById('quick-react-pill');
        return !!p && !p.hidden && p.querySelectorAll('[data-qr-slot]').length === 7
          && !!p.querySelector('[data-qr-more]');
      })()`), 5000);
    };
    // The milliseconds from the click on `+` to the picker with its cells, or null if it
    // did not come.
    const timeFirstOpen = async (page) => {
      await page.cmd("Emulation.setCPUThrottlingRate", { rate: 4 });
      try {
        const t0 = Date.now();
        await page.eval(`document.querySelector('#quick-react-pill [data-qr-more]')?.click()`);
        const came = await pollTrue(() => page.eval(`(() => {
          const ov = document.getElementById('emoji-overlay');
          const qr = document.getElementById('quick-react-pill');
          return !!ov && !ov.hidden && (!qr || qr.hidden) && ov.querySelectorAll('.mr-ep-cell').length > 0;
        })()`), 10000);
        return came ? Date.now() - t0 : null;
      } finally {
        await page.cmd("Emulation.setCPUThrottlingRate", { rate: 1 }).catch(() => {});
      }
    };
    const qrOpen = await openPill(deskEmoji);
    const qrBd = await backdropState();
    const beforeCancelText = await deskEmoji.text();
    const promptMs = 1500;
    const firstOpens = [await timeFirstOpen(deskEmoji)];
    const morphedToPicker = firstOpens[0] !== null;
    // Other work on the machine can make one opening slow, but not each of three; a picker
    // that is slow itself is slow every time. Only a page of its own opens it cold again.
    while (morphedToPicker && firstOpens.length < 3 && !firstOpens.some((ms) => ms !== null && ms < promptMs)) {
      const again = await Page.open(`demo-emoji-first-open-${firstOpens.length + 1}`, demoUrl, 1920, 1080);
      try {
        await again.waitText("Rooms");
        await sleep(150);
        firstOpens.push(await openPill(again) ? await timeFirstOpen(again) : null);
      } finally {
        await again.close();
      }
    }
    ok("S3 emoji-overlay: first open completes promptly at 4x CPU throttle",
      firstOpens.every((ms) => ms !== null) && Math.min(...firstOpens) < promptMs,
      `firstOpenMs=${firstOpens.join(",")}`);

    // Focus Cancel (#emoji-close) in React mode and press Enter (with text "\\r" so CDP
    // fires Blink's native <button> activation just like a real keyboard) -> must close
    // WITHOUT sending any reaction.
    await deskEmoji.eval(`document.getElementById('emoji-close')?.focus()`);
    const cancelInfo = await deskEmoji.eval(`({
      label: document.getElementById('emoji-close')?.textContent ?? '',
      activeId: document.activeElement?.id ?? '',
    })`);
    await deskEmoji.key("Enter", "Enter", 13, 0, "\r");
    await sleep(120);
    const closedByCancel = await deskEmoji.eval(`document.getElementById('emoji-overlay')?.hidden === true`);
    const afterCancelText = await deskEmoji.text();
    ok("S3 emoji-overlay: Enter on Cancel in React mode closes without sending a reaction",
      cancelInfo.label === "Cancel" && cancelInfo.activeId === "emoji-close" && closedByCancel && afterCancelText === beforeCancelText,
      `cancelLabel=${cancelInfo.label}, activeId=${cancelInfo.activeId}, closed=${closedByCancel}, textUnchanged=${afterCancelText === beforeCancelText}`);
    ok("quick-react pill: standalone r floats 7 slots + '+' without dimming and '+' morphs into #emoji-overlay",
      qrOpen && qrBd?.hidden === true && morphedToPicker,
      `qrOpen=${qrOpen}, qrHiddenBd=${qrBd?.hidden}, morphed=${morphedToPicker}`);

    // 2. Context menu (`m`) floats #quick-react-pill above menu; clicking a slot reacts and closes.
    await deskEmoji.key("2", "Digit2", 50, 1); // Alt-2 focus timeline
    await deskEmoji.key("m", "KeyM", 77, 0, "m");
    await sleep(120);
    const menuQrOk = await deskEmoji.eval(`(() => {
      const p = document.getElementById('quick-react-pill');
      return !!p && !p.hidden && p.querySelectorAll('[data-qr-slot]').length === 7;
    })()`);
    await deskEmoji.eval(`document.querySelector('#quick-react-pill [data-qr-slot="0"]')?.click()`);
    await sleep(120);
    const menuQrClosed = await deskEmoji.eval(`(() => {
      const p = document.getElementById('quick-react-pill');
      return !p || p.hidden;
    })()`);
    const reactedText = await deskEmoji.text();
    ok("quick-react pill: context menu floats pill above menu and clicking slot reacts and closes",
      menuQrOk && menuQrClosed && reactedText.includes("👍"),
      `menuQrOk=${menuQrOk}, closed=${menuQrClosed}`);

    // 3. Desktop native #emoji-overlay: auto-focus search, flat search filter, restore
    //    sectioned grid, category tab jump, Alt-Arrow step, full-viewport #backdrop without
    //    span churn, Esc close. Clear mutations accumulated by Steps 1 & 2 first.
    await deskEmoji.eval(`window.__gridMutations.clear()`);
    await deskEmoji.key("e", "KeyE", 69, 1); // Alt-E
    await sleep(120);
    const openMutated = await deskEmoji.eval(`(() => { const n = window.__gridMutations.size; window.__gridMutations.clear(); return n; })()`);
    const openBd = await backdropState();
    const pickerOpenInfo = await deskEmoji.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      const s = document.getElementById('emoji-search');
      const secs = ov ? ov.querySelectorAll('.mr-ep-section').length : 0;
      const tabs = ov ? [...ov.querySelectorAll('.mr-ep-tab')].map((el) => el.textContent) : [];
      return {
        open: !!ov && !ov.hidden,
        sheet: !!ov && ov.classList.contains('mr-ep-sheet'),
        focusedSearch: document.activeElement === s,
        secs,
        hasAllTab: tabs.includes('All'),
        hasFlagsTab: tabs.includes('🏁'),
      };
    })()`);

    const gridMetrics = await deskEmoji.eval(`(() => {
      const g = ${GRID}; if (!g || !g.children.length) return null;
      const first = g.firstElementChild.firstElementChild.getBoundingClientRect();
      const last = g.lastElementChild.lastElementChild.getBoundingClientRect();
      return {
        left: first.left, top: first.top, right: last.right, bottom: last.bottom,
        width: last.right - first.left, height: last.bottom - first.top,
        cellW: first.width, cellH: first.height,
      };
    })()`);
    const rectCoversPoint = (rects, x, y) => rects.some((r) =>
      x >= r.left - 0.5 && x <= r.right + 0.5 && y >= r.top - 0.5 && y <= r.bottom + 0.5
    );
    const rectOverlapsBox = (rects, box) => !box || rects.some((r) =>
      r.right > box.left + 1.5 && r.left < box.right - 1.5 && r.bottom > box.top + 1.5 && r.top < box.bottom - 1.5
    );
    const stripsCoverOutsideExact = (rects, box) => {
      if (!box || !gridMetrics) return false;
      for (let i = 0; i < rects.length; i++) {
        for (let j = i + 1; j < rects.length; j++) {
          const a = rects[i], b = rects[j];
          if (a.right > b.left + 1.5 && a.left < b.right - 1.5 && a.bottom > b.top + 1.5 && a.top < b.bottom - 1.5) {
            return false;
          }
        }
      }
      const stripArea = rects.reduce((s, r) => s + r.width * r.height, 0);
      const boxArea = (box.right - box.left) * (box.bottom - box.top);
      const expected = gridMetrics.width * gridMetrics.height - boxArea;
      const tol = 2 * (gridMetrics.width + gridMetrics.height);
      if (Math.abs(stripArea - expected) > tol) return false;
      const cx = (box.left + box.right) / 2;
      const cy = (box.top + box.bottom) / 2;
      const { cellW, cellH } = gridMetrics;
      const outside = [
        [cx, box.top - cellH / 2],
        [cx, box.bottom + cellH / 2],
        [box.left - cellW / 2, cy],
        [box.right + cellW / 2, cy],
      ].filter(([x, y]) =>
        x >= gridMetrics.left && x <= gridMetrics.right && y >= gridMetrics.top && y <= gridMetrics.bottom
      );
      if (!outside.every(([x, y]) => rectCoversPoint(rects, x, y))) return false;
      const inside = [
        [box.left + cellW / 2, box.top + cellH / 2],
        [box.right - cellW / 2, box.bottom - cellH / 2],
      ];
      return inside.every(([x, y]) => !rectCoversPoint(rects, x, y));
    };

    // Observe #emoji-overlay mutations over 600 ms while open and idle (must be 0).
    await sleep(80);
    const steadyEpMut = await deskEmoji.eval(`new Promise((resolve) => {
      const ov = document.getElementById('emoji-overlay');
      let count = 0;
      const obs = new MutationObserver((list) => { count += list.length; });
      obs.observe(ov, { childList: true, attributes: true, characterData: true, subtree: true });
      setTimeout(() => { obs.disconnect(); resolve(count); }, 600);
    })`);
    ok("S3 emoji-overlay: steady-state idle picker performs zero DOM mutations",
      steadyEpMut === 0,
      `mutations=${steadyEpMut}`);

    // Observe #backdrop while searching inside #emoji-search.
    await deskEmoji.eval(`(() => {
      window.__backdropMutations = 0;
      window.__backdropObserver = new MutationObserver((list) => { window.__backdropMutations += list.length; });
      window.__backdropObserver.observe(document.getElementById('backdrop'), { childList: true, attributes: true, subtree: true });
      return true;
    })()`);
    // Type 'r', 'a' into the auto-focused #emoji-search, Shift+click a visible tile
    // (real mousePressed/mouseReleased with Shift modifier so mousedown focus guard runs),
    // then type 't' and verify #emoji-search retained focus and updated query to 'rat'.
    await deskEmoji.key("r", "KeyR", 82, 0, "r");
    await deskEmoji.key("a", "KeyA", 65, 0, "a");
    await sleep(120);
    const shiftTarget = await deskEmoji.eval(`(() => {
      const cells = [...document.querySelectorAll('#emoji-overlay .mr-ep-cell')];
      const cell = cells.find((el) => el.textContent === '🐀') ?? cells[0];
      if (!cell) return null;
      const r = cell.getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2, picked: cell.textContent || '' };
    })()`);
    if (shiftTarget) {
      await deskEmoji.cmd("Input.dispatchMouseEvent", {
        type: "mousePressed",
        x: shiftTarget.x,
        y: shiftTarget.y,
        button: "left",
        buttons: 1,
        clickCount: 1,
        modifiers: 8,
      });
      await deskEmoji.cmd("Input.dispatchMouseEvent", {
        type: "mouseReleased",
        x: shiftTarget.x,
        y: shiftTarget.y,
        button: "left",
        buttons: 0,
        clickCount: 1,
        modifiers: 8,
      });
    }
    await sleep(100);
    await deskEmoji.key("t", "KeyT", 84, 0, "t");
    await sleep(120);
    const shiftPick = shiftTarget ? { clicked: true, picked: shiftTarget.picked } : { clicked: false, picked: "" };
    const afterShiftFocus = await deskEmoji.eval(`({
      activeId: document.activeElement?.id ?? '',
      searchVal: document.getElementById('emoji-search')?.value ?? '',
    })`);
    const searchInfo = await deskEmoji.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      const secs = ov ? ov.querySelectorAll('.mr-ep-section').length : -1;
      const glyphs = ov ? [...ov.querySelectorAll('.mr-ep-cell')].map((el) => el.textContent || '') : [];
      return { secs, hasRat: glyphs.includes('🐀'), count: glyphs.length, firstGlyph: glyphs[0] ?? '' };
    })()`);
    const stillOpenAfterShift = await deskEmoji.eval(`!document.getElementById('emoji-overlay').hidden`);
    ok("S3 emoji-overlay: Shift+click keeps #emoji-search focused so typing continues filtering",
      afterShiftFocus.activeId === "emoji-search" && afterShiftFocus.searchVal === "rat"
      && stillOpenAfterShift && searchInfo.secs === 0 && searchInfo.count > 0,
      JSON.stringify({ afterShiftFocus, stillOpenAfterShift, searchInfo }));
    // Click Flags tab while searching -> clears query, restores sectioned grid, and performs
    // the deferred scroll jump straight to Flags.
    await deskEmoji.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      const flagsTab = [...ov.querySelectorAll('.mr-ep-tab')].find((el) => el.textContent === '🏁');
      if (flagsTab) flagsTab.click();
      return !!flagsTab;
    })()`);
    await sleep(120);
    const clearedInfo = await deskEmoji.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      const flagsTab = [...ov.querySelectorAll('.mr-ep-tab')].find((el) => el.textContent === '🏁');
      return {
        secs: ov.querySelectorAll('.mr-ep-section').length,
        flagsActive: !!flagsTab && flagsTab.classList.contains('active'),
        scrollTop: document.getElementById('emoji-scroll')?.scrollTop ?? 0,
        searchVal: document.getElementById('emoji-search')?.value ?? null,
      };
    })()`);
    // Alt-ArrowLeft steps back one category tab from Flags.
    await deskEmoji.key("ArrowLeft", "ArrowLeft", 37, 1);
    await sleep(80);
    const altLeftTab = await deskEmoji.eval(`document.querySelector('#emoji-overlay .mr-ep-tab.active')?.textContent ?? ''`);
    const steadyBdMut = await deskEmoji.eval(`(() => { window.__backdropObserver.disconnect(); return window.__backdropMutations; })()`);
    await deskEmoji.eval(`window.__gridMutations.clear()`);
    await deskEmoji.key("Escape", "Escape", 27);
    await sleep(120);
    const closeMutated = await deskEmoji.eval(`(() => { window.__gridObserver.disconnect(); return window.__gridMutations.size; })()`);
    const closedBd = await backdropState();
    const afterCloseHidden = await deskEmoji.eval(`document.getElementById('emoji-overlay').hidden === true`);
    // Verify the picked glyph landed inside the "3 Message" composer box itself (not merely
    // matching pre-existing timeline text).
    const draftHasPicked = shiftPick.picked ? await deskEmoji.eval(`(() => {
      const g = ${GRID}; if (!g) return false;
      const rows = [...g.children].map((r) => [...r.children].map((c) => c.textContent || '').join(''));
      const start = rows.findIndex((r) => r.includes('3 Message'));
      if (start < 0) return false;
      const end = rows.findIndex((r, i) => i > start && r.includes('╰'));
      const body = rows.slice(start + 1, end > start ? end : rows.length).join('');
      return body.includes(${JSON.stringify(shiftPick.picked)});
    })()`) : false;

    ok("S3 emoji-overlay: desktop popover auto-focuses search, filters flat results, Shift+click stays open, tab jump clears search & scrolls, Alt-Arrow steps tab, and #backdrop stays quiet",
      idleBd?.hidden === true && idleBd?.display === "none"
      && pickerOpenInfo.open && !pickerOpenInfo.sheet && pickerOpenInfo.focusedSearch
      && pickerOpenInfo.secs >= 9 && !pickerOpenInfo.hasAllTab && pickerOpenInfo.hasFlagsTab
      && openBd && !openBd.hidden && openBd.rects.length >= 1 && Math.abs(openBd.opacity - 0.5) < 0.02
      && searchInfo.secs === 0 && searchInfo.count > 0
      && shiftPick.clicked && shiftPick.picked.length > 0 && stillOpenAfterShift && draftHasPicked
      && clearedInfo.secs >= 9 && clearedInfo.flagsActive && clearedInfo.scrollTop > 0
      && altLeftTab.length > 0 && altLeftTab !== "🏁"
      && totalSpans > 8000 && openMutated < 2000 && closeMutated < 2000
      && steadyBdMut === 0 && afterCloseHidden && closedBd?.hidden === true && closedBd?.display === "none",
      JSON.stringify({ pickerOpenInfo, searchInfo, shiftPick, stillOpenAfterShift, draftHasPicked, clearedInfo, altLeftTab, openMutated, closeMutated, steadyBdMut }));

    // Focused tile arrow navigation: tiles carry tabindex="-1" (not Tab stops), and when
    // a tile is focused (e.g. by a screen reader), ArrowRight steps from THAT tile and
    // carries focus + .selected along so Enter picks the highlighted tile, not the old one.
    const draftBodyNow = () => deskEmoji.eval(`(() => {
      const g = ${GRID}; if (!g) return '';
      const rows = [...g.children].map((r) => [...r.children].map((c) => c.textContent || '').join(''));
      const start = rows.findIndex((r) => r.includes('3 Message'));
      if (start < 0) return '';
      const end = rows.findIndex((r, i) => i > start && r.includes('╰'));
      return rows.slice(start + 1, end > start ? end : rows.length).join('');
    })()`);
    const beforeTileDraft = await draftBodyNow();
    await deskEmoji.key("e", "KeyE", 69, 1); // Alt-E
    await sleep(120);
    const tileSetup = await deskEmoji.eval(`((existing) => {
      const cells = [...document.querySelectorAll('#emoji-overlay .mr-ep-cell')];
      const allTabNeg = cells.length > 0 && cells.every((el) => el.getAttribute('tabindex') === '-1');
      const grids = [...document.querySelectorAll('#emoji-overlay .mr-ep-grid')];
      let orig = null;
      let next = null;
      let origIdx = -1;
      for (const grid of grids) {
        const gridCells = [...grid.querySelectorAll('.mr-ep-cell')];
        for (let i = 2; i + 1 < gridCells.length; i++) {
          const a = gridCells[i].textContent || '';
          const b = gridCells[i + 1].textContent || '';
          if (a && b && a !== b && !existing.includes(a) && !existing.includes(b)) {
            orig = gridCells[i];
            next = gridCells[i + 1];
            origIdx = i;
            break;
          }
        }
        if (orig) break;
      }
      if (!orig || !next) return { allTabNeg, ok: false, count: cells.length };
      orig.focus();
      return {
        allTabNeg,
        ok: document.activeElement === orig,
        origIdx,
        origGlyph: orig.textContent || '',
        nextGlyph: next.textContent || '',
        origDataIdx: orig.getAttribute('data-emoji-idx'),
        nextDataIdx: next.getAttribute('data-emoji-idx'),
      };
    })(${JSON.stringify(beforeTileDraft)})`);
    if (tileSetup.ok) {
      await deskEmoji.key("ArrowRight", "ArrowRight", 39);
      await sleep(80);
    }
    const afterArrow = tileSetup.ok ? await deskEmoji.eval(`(() => {
      const active = document.activeElement;
      const orig = document.querySelector('#emoji-overlay [data-emoji-idx="${tileSetup.origDataIdx}"]');
      const next = document.querySelector('#emoji-overlay [data-emoji-idx="${tileSetup.nextDataIdx}"]');
      return {
        activeDataIdx: active?.getAttribute?.('data-emoji-idx') ?? null,
        nextSelected: !!next && next.classList.contains('selected'),
        origSelected: !!orig && orig.classList.contains('selected'),
      };
    })()`) : { activeDataIdx: null, nextSelected: false, origSelected: false };
    if (tileSetup.ok) {
      await deskEmoji.key("Enter", "Enter", 13, 0, "\r");
      await sleep(120);
    }
    const tileClosed = await deskEmoji.eval(`document.getElementById('emoji-overlay')?.hidden === true`);
    const afterTileDraft = await draftBodyNow();
    ok("S3 emoji-overlay: tiles use tabindex=-1 and ArrowRight moves focus + selection so Enter picks the highlighted tile",
      tileSetup.allTabNeg && tileSetup.ok
      && afterArrow.activeDataIdx === tileSetup.nextDataIdx
      && afterArrow.nextSelected && !afterArrow.origSelected
      && tileClosed
      && afterTileDraft.includes(tileSetup.nextGlyph)
      && !afterTileDraft.includes(tileSetup.origGlyph),
      JSON.stringify({ tileSetup, afterArrow, tileClosed, afterTileDraft }));

    // Centered Command Palette shows 4 #backdrop strips covering everything outside it;
    // pointer events pass through #backdrop to #term spans and clicking a dimmed cell closes it;
    // F3 light theme tints #backdrop with rat-light --mr-bg.
    await deskEmoji.key("p", "KeyP", 80, 2); // Ctrl-P
    const palOpen = await deskEmoji.waitText("Command palette", 5000);
    await sleep(100);
    const palBd = await backdropState();
    const palBox = await findPopupBox("Command palette");
    const palCutoutClean = !!palBox && palBd && !palBd.hidden && palBd.rects.length === 4
      && !rectOverlapsBox(palBd.rects, palBox)
      && stripsCoverOutsideExact(palBd.rects, palBox);
    // Probe a dimmed cell left of the palette: covered by #backdrop, elementFromPoint hits a #term SPAN,
    // and clicking it closes the palette and hides #backdrop.
    const dimX = palBox ? palBox.left - 3 * gridMetrics.cellW : 40;
    const dimY = palBox ? palBox.top + gridMetrics.cellH : 40;
    const dimCovered = !!palBd && rectCoversPoint(palBd.rects, dimX, dimY);
    const dimHitSpan = await deskEmoji.eval(`(() => {
      const el = document.elementFromPoint(${dimX}, ${dimY});
      const term = document.getElementById('term');
      return !!el && el.tagName === 'SPAN' && !!term && term.contains(el);
    })()`);
    await deskEmoji.click(dimX, dimY);
    const palClosedByBackdropClick = await deskEmoji.waitGone("Command palette", 5000);
    await sleep(100);
    const palClosedBd = await backdropState();

    await deskEmoji.key("F3", "F3", 114);
    const lightOn = await deskEmoji.waitText("rat-light", 5000);
    await deskEmoji.key("e", "KeyE", 69, 1);
    await sleep(120);
    const lightBd = await backdropState();
    await deskEmoji.key("Escape", "Escape", 27);
    await sleep(100);
    const lightTintOk = lightOn && lightBd && !lightBd.hidden && lightBd.rects.length >= 1
      && lightBd.rects.every((r) => r.bg === "rgb(244, 241, 234)");

    ok("S3 backdrop overlay: centered palette uses 4 exact cutout strips, clicks pass through #backdrop to close palette, and rat-light theme tints #backdrop with light --mr-bg",
      palOpen && palCutoutClean && dimCovered && dimHitSpan && palClosedByBackdropClick
      && palClosedBd?.hidden === true && lightTintOk,
      `palOpen=${palOpen}, palRects=${palBd?.rects?.length}, palClean=${palCutoutClean}, dimCovered=${dimCovered}, dimHitSpan=${dimHitSpan}, closedByClick=${palClosedByBackdropClick}, lightOn=${lightOn}, lightBg=${lightBd?.rects?.[0]?.bg}`);
  } finally {
    await deskEmoji.close();
  }

  // Big emoji: a message of one to five emoji and nothing else is drawn by the page over
  // blank cells, one span each; under a popup it is gone, and back when that closes.
  const jumboPage = await Page.open("demo-jumbo", demoUrl, 1100, 700);
  try {
    await jumboPage.waitText("Rooms");
    const say = async (text) => {
      await jumboPage.eval(`(() => {
        const dt = new DataTransfer();
        dt.setData("text/plain", ${JSON.stringify(text)});
        document.dispatchEvent(new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }));
        return true;
      })()`);
      await sleep(100);
      await jumboPage.key("Enter", "Enter", 13);
      await sleep(150);
    };
    // Each one on the page: its text, its cells, and how far it is from them (in pixels).
    const jumbo = () => jumboPage.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      return [...document.querySelectorAll('#avatars .mr-jumbo')].filter((el) => !el.hidden).map((el) => {
        const v = (name) => Number(el.style.getPropertyValue(name));
        const [x, y, w, h, skip, total] = ['x', 'y', 'w', 'h', 'skip', 'total-h'].map((n) => v('--mr-av-' + n));
        const first = g.children[y].children[x].getBoundingClientRect();
        const last = g.children[y + h - 1].children[x + w - 1].getBoundingClientRect();
        const box = el.getBoundingClientRect();
        const row = box.height / total;
        const under = [];
        for (let r = y; r < y + h; r++) {
          for (let c = x; c < x + w; c++) under.push(g.children[r].children[c].textContent);
        }
        const cs = getComputedStyle(el);
        const hit = document.elementFromPoint((first.left + last.right) / 2, (first.top + last.bottom) / 2);
        return {
          text: el.textContent, w, h, skip, total,
          off: Math.max(Math.abs(box.left - first.left), Math.abs(box.right - last.right),
            Math.abs(box.top + skip * row - first.top), Math.abs(box.top + (skip + h) * row - last.bottom)),
          blank: under.every((t) => t.trim() === ''),
          fits: el.scrollWidth <= el.clientWidth + 1 && parseFloat(cs.fontSize) > 1.5 * row,
          through: !!hit && document.getElementById('term').contains(hit),
          clipped: cs.clipPath !== 'none',
        };
      });
    })()`);
    const good = (list) => Array.isArray(list)
      && list.every((e) => e.off < 1.5 && e.blank && e.fits && e.through && e.clipped);

    await say("🎉 is no big one");
    const none = await jumbo();
    await say("🎉");
    await say("🦄👍🏽❤️");
    const three = await jumbo();
    ok("big emoji: a message of emoji only is drawn over its blank cells (three rows, or two), clicks go through",
      none?.length === 0 && good(three) && three.length === 4
      && three.map((e) => e.text).join(" ") === "🎉 🦄 👍🏽 ❤️"
      && three.map((e) => e.total).join() === "3,2,2,2",
      `none=${none?.length}, ${JSON.stringify(three)}`);
    await jumboPage.screenshot("3-jumbo.png");

    await jumboPage.key("F2", "F2", 113);
    const settingsOpen = await jumboPage.waitText("Big emoji", 5000) || await jumboPage.waitText("Appearance", 5000);
    await sleep(100);
    const covered = await jumbo();
    await jumboPage.key("Escape", "Escape", 27);
    await jumboPage.waitGone("Appearance", 5000);
    await sleep(100);
    const back = await jumbo();
    ok("big emoji: none lies over a popup, and all are back when it closes",
      settingsOpen && good(covered) && covered.length < 4 && good(back) && back.length === 4,
      `covered=${covered?.length}, back=${back?.length}`);

    // A menu is cut out of the layer they are in: they stay big beside it and under its edge.
    const spot = back?.[1];
    if (spot) {
      const at = await jumboPage.eval(`(() => {
        const r = [...document.querySelectorAll('#avatars .mr-jumbo')].filter((el) => !el.hidden)[1].getBoundingClientRect();
        return [r.left + r.width / 2, r.top + r.height / 2];
      })()`);
      await jumboPage.cmd("Input.dispatchMouseEvent", { type: "mousePressed", x: at[0], y: at[1], button: "right", clickCount: 1 });
      await jumboPage.cmd("Input.dispatchMouseEvent", { type: "mouseReleased", x: at[0], y: at[1], button: "right", clickCount: 1 });
    }
    const menuOpen = await jumboPage.waitText("Copy text", 5000);
    await sleep(100);
    const beside = await jumbo();
    const clip = await jumboPage.eval(`getComputedStyle(document.getElementById('avatars')).clipPath`);
    await jumboPage.screenshot("3-jumbo-menu.png");
    await jumboPage.key("Escape", "Escape", 27);
    await jumboPage.waitGone("Copy text", 5000);
    ok("big emoji: those beside a menu, and one that it covers in part, stay big, and the menu is cut out of their layer",
      menuOpen && Array.isArray(beside) && beside.length >= 2 && beside.every((e) => e.off < 1.5 && e.fits)
      && beside.some((e) => !e.blank) && String(clip).startsWith("path("),
      `before=${back?.length}, beside=${JSON.stringify(beside)}, clip=${String(clip).slice(0, 60)}`);

    // Scrolled in steps of three rows: cut at the timeline's edges, never over anything else.
    for (let i = 0; i < 8; i++) await say(i % 2 ? "🎉" : "🦄🦄🦄");
    let cut = 0;
    let aligned = true;
    for (let i = 0; i < 12; i++) {
      await jumboPage.cmd("Input.dispatchMouseEvent", { type: "mouseWheel", x: 700, y: 300, deltaX: 0, deltaY: -60 });
      await sleep(80);
      const now = await jumbo();
      aligned = aligned && good(now);
      cut += (now ?? []).filter((e) => e.h < e.total).length;
    }
    ok("big emoji: scrolled, each stays on its cells and is cut at the timeline's edges",
      aligned && cut > 0, `aligned=${aligned}, cut=${cut}`);
  } finally {
    await jumboPage.close();
  }

  // Phone bottom-sheet #emoji-overlay: opens with #emoji-search UNFOCUSED (soft keyboard
  // closed!), tapping an emoji in Compose mode inserts AND keeps sheet open for multi-insert,
  // Done button closes cleanly.
  const phoneEmoji = await Page.open("phone-emoji-sheet", null, 390, 844);
  try {
    await phoneEmoji.cmd("Emulation.setDeviceMetricsOverride", {
      width: 390, height: 844, deviceScaleFactor: 2, mobile: true,
    });
    await phoneEmoji.cmd("Emulation.setTouchEmulationEnabled", {
      enabled: true, configuration: "mobile", maxTouchPoints: 2,
    });
    await phoneEmoji.navigate(demoUrl);
    await phoneEmoji.waitText("Rooms");
    await sleep(150);
    await phoneEmoji.key("e", "KeyE", 69, 1);
    await sleep(150);
    const openState = await phoneEmoji.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      const s = document.getElementById('emoji-search');
      const cell = ov?.querySelector('.mr-ep-cell');
      const secHead = ov?.querySelector('.mr-ep-sec-head');
      const tabs = document.getElementById('emoji-tabs');
      const tabBtns = tabs ? [...tabs.querySelectorAll('.mr-ep-tab')] : [];
      const lastTab = tabBtns.at(-1);
      const tabsRect = tabs?.getBoundingClientRect();
      const lastTabRect = lastTab?.getBoundingClientRect();
      return {
        open: !!ov && !ov.hidden,
        sheet: !!ov && ov.classList.contains('mr-ep-sheet'),
        searchFocused: document.activeElement === s,
        cellUserSelect: cell ? getComputedStyle(cell).userSelect : null,
        secHeadUserSelect: secHead ? getComputedStyle(secHead).userSelect : null,
        searchUserSelect: s ? getComputedStyle(s).userSelect : null,
        tabsCount: tabBtns.length,
        tabsScrollW: tabs ? tabs.scrollWidth : -1,
        tabsClientW: tabs ? tabs.clientWidth : -1,
        lastTabFits: !!tabsRect && !!lastTabRect && lastTabRect.right <= tabsRect.right + 0.5,
      };
    })()`);
    // Resize open bottom sheet to landscape (844x390, mobile: true) and verify responsive
    // column count, compact cell size, and >= 2 visible rows in #emoji-scroll.
    await phoneEmoji.cmd("Emulation.setDeviceMetricsOverride", {
      width: 844, height: 390, deviceScaleFactor: 2, mobile: true,
    });
    await sleep(150);
    const landscapeState = await phoneEmoji.eval(`(() => {
      const grid = document.querySelector('#emoji-overlay .mr-ep-grid');
      const sc = document.getElementById('emoji-scroll');
      const cells = grid ? [...grid.querySelectorAll('.mr-ep-cell')] : [];
      if (!grid || !sc || cells.length === 0) return { cols: 0, cellW: 0, cellH: 0, scrollH: 0 };
      const firstRect = cells[0].getBoundingClientRect();
      const cols = cells.filter((c) => Math.abs(c.getBoundingClientRect().top - firstRect.top) < 2).length;
      return {
        cols,
        cellW: firstRect.width,
        cellH: firstRect.height,
        scrollH: sc.clientHeight,
      };
    })()`);
    await phoneEmoji.eval(`(() => {
      const btn = document.querySelector('#emoji-overlay .mr-ep-cell');
      if (btn) btn.click();
      return !!btn;
    })()`);
    await sleep(120);
    const stayedOpen = await phoneEmoji.eval(`!document.getElementById('emoji-overlay').hidden`);
    // Scroll down via a later category tab, close, reopen, and verify scrollTop resets to 0
    // with the first tab active, and verify hover rules are gated by (hover: hover).
    const scrolledTab = await phoneEmoji.eval(`(() => {
      const tabs = [...document.querySelectorAll('#emoji-tabs .mr-ep-tab')];
      const target = tabs.find((b) => (b.getAttribute('aria-label') || '').includes('Animals')) || tabs[3];
      if (!target) return { clicked: false, scrollTop: 0 };
      target.click();
      return { clicked: true, label: target.getAttribute('aria-label') || '', scrollTop: 0 };
    })()`);
    await sleep(150);
    scrolledTab.scrollTop = await phoneEmoji.eval(`document.getElementById('emoji-scroll')?.scrollTop ?? -1`);
    await phoneEmoji.eval(`document.getElementById('emoji-close')?.click()`);
    await sleep(120);
    const closedByDone = await phoneEmoji.eval(`document.getElementById('emoji-overlay').hidden === true`);
    await phoneEmoji.key("e", "KeyE", 69, 1);
    await sleep(150);
    const reopenState = await phoneEmoji.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      const sc = document.getElementById('emoji-scroll');
      const tabs = [...document.querySelectorAll('#emoji-tabs .mr-ep-tab')];
      const first = tabs[0];
      const hoverAudit = { tabInHover: 0, tabOutside: 0, cellInHover: 0, cellOutside: 0 };
      const walk = (rules, inHover) => {
        for (const r of rules) {
          if (r.type === CSSRule.MEDIA_RULE) {
            const cond = r.conditionText || r.media?.mediaText || '';
            walk(r.cssRules, inHover || /\\(\\s*hover\\s*:\\s*hover\\s*\\)/.test(cond));
          } else if (r.type === CSSRule.STYLE_RULE) {
            const sel = r.selectorText || '';
            if (sel.includes('.mr-ep-tab:hover')) {
              if (inHover) hoverAudit.tabInHover++;
              else hoverAudit.tabOutside++;
            }
            if (sel.includes('.mr-ep-cell:hover')) {
              if (inHover) hoverAudit.cellInHover++;
              else hoverAudit.cellOutside++;
            }
          }
        }
      };
      for (const sheet of document.styleSheets) {
        try { walk(sheet.cssRules, false); } catch {}
      }
      return {
        open: !!ov && !ov.hidden,
        scrollTop: sc ? sc.scrollTop : -1,
        firstActive: !!first && first.classList.contains('active') && first.getAttribute('aria-selected') === 'true',
        hoverAudit,
      };
    })()`);
    await phoneEmoji.eval(`document.getElementById('emoji-close')?.click()`);
    await sleep(120);
    const closedAgain = await phoneEmoji.eval(`document.getElementById('emoji-overlay').hidden === true`);
    ok("phone emoji sheet: opens unfocused (.mr-ep-sheet), portrait tabs fit, disables grid selection, scales in landscape, compose tap stays open, Done closes, reopen resets scrollTop, touch hover gated",
      openState.open && openState.sheet && !openState.searchFocused
        && openState.cellUserSelect === "none"
        && openState.secHeadUserSelect === "none"
        && openState.searchUserSelect === "text"
        && openState.tabsCount > 0
        && openState.tabsScrollW <= openState.tabsClientW + 1
        && openState.lastTabFits
        && landscapeState.cols >= 10
        && landscapeState.cellW > 0 && landscapeState.cellW <= 64
        && landscapeState.cellH > 0 && landscapeState.cellH <= 64
        && landscapeState.scrollH >= landscapeState.cellH * 1.9
        && stayedOpen && closedByDone
        && scrolledTab.clicked && scrolledTab.scrollTop > 0
        && reopenState.open && reopenState.scrollTop === 0 && reopenState.firstActive
        && reopenState.hoverAudit.tabInHover > 0 && reopenState.hoverAudit.tabOutside === 0
        && reopenState.hoverAudit.cellInHover > 0 && reopenState.hoverAudit.cellOutside === 0
        && closedAgain,
      JSON.stringify({ openState, landscapeState, stayedOpen, scrolledTab, closedByDone, reopenState, closedAgain }));
  } finally {
    await phoneEmoji.close();
  }
}
