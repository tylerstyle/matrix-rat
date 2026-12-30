// The app with made-up rooms (?demo), which needs no server: drawing, keys, the mouse, a resize,
// the title, the viewer, popups on a phone. What a real account adds is in session.mjs.

import { info, ok, sleep } from "./driver/run.mjs";
import { demoUrl, fits, GRID, Page, sizeNote } from "./driver/page.mjs";
import { bigEmoji, emojiPicker, emojiSheet } from "./demo-emoji.mjs";
import { pictureViewer } from "./demo-viewer.mjs";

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

  await pictureViewer({ page, g });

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

  await badge(page);
  await bottomBars();
  await emojiPicker();
  await bigEmoji();
  await emojiSheet();
}

// Badging API: setAppBadge matches tab title count when window_title
// is on, clears on toggle off, re-sets on toggle on, and ignores rejected promises.
async function badge(page) {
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
}

// Browser phone and monitor bottom bars, and the top `‹ Rooms` button.
async function bottomBars() {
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
}
