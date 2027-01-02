// A touch screen without its keyboard: taps, swipes and long presses, the bar of keys that the app
// draws, and a screen that shrinks, moves or has a notch. Typing on a phone is in text-field.mjs
// and typing.mjs.

import { ok, pageUrl, sleep } from "./driver/run.mjs";
import { demoUrl, fits, GRID, Page, sizeNote } from "./driver/page.mjs";
import { heldByFinger, heldByMouse, heldUnderAPicture } from "./held-bar-keys.mjs";
import { keyboardAfterTaps } from "./keyboard-stays.mjs";
import { swipeInALowWindow } from "./low-window.mjs";
import { aFingerThatStops } from "./stopping-finger.mjs";
import { nearTheTextField } from "./near-touches.mjs";
import { backOverTheKeyboard } from "./phone-back.mjs";

// --- Touch: tap selects, long press opens context menu, swipe scrolls, page fixed ----

export async function touch() {
  // A finger as the pointer from the start: the top bar is taller then (32 px, style.css),
  // which ratzilla must measure when it makes the grid.
  const page = await Page.open("touch", null, 720, 420);
  await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 2 });
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  const g = await page.waitGeometry((x) => x.rows > 0 && fits(x));

  const css = await page.eval(`(() => {
    const term = getComputedStyle(document.getElementById("term"));
    const body = getComputedStyle(document.body);
    return { touchAction: term.touchAction, overscroll: body.overscrollBehavior };
  })()`);
  ok("CSS locks overscroll and sets touch-action: none over chat on #term",
    css.touchAction === "none" && css.overscroll === "none",
    `touch-action=${css.touchAction}, overscroll=${css.overscroll}`);

  // A tap on the grid is all ours: its touchend is cancelled, so the browser makes no
  // mouse events and no click of it (on iOS those came ~40 ms after the tap and moved the
  // focus off a one-line field the tap had just focused: no keyboard).
  await page.eval(`(() => {
    window.__mrTap = { ended: 0, prevented: 0, mouse: 0, clicks: 0 };
    document.addEventListener("touchend", (e) => { __mrTap.ended++; if (e.defaultPrevented) __mrTap.prevented++; });
    for (const kind of ["mousedown", "mouseup"]) document.addEventListener(kind, () => { __mrTap.mouse++; }, true);
    document.addEventListener("click", () => { __mrTap.clicks++; }, true);
    return true;
  })()`);

  // Tap on #rust in the room list opens it.
  const rust = await page.find(" rust", 0, 25);
  if (rust) await page.tap(rust[0] + g.cellW * 2, rust[1], 1);
  const openedRust = !!rust && (await page.waitFor((t) => t.split("\n")[0].includes("#rust"), "#rust tapped open"));
  await sleep(300);
  const tapEvents = await page.eval(`JSON.stringify(window.__mrTap)`);
  const tapSeen = JSON.parse(tapEvents || "null");
  ok("a tap on the grid cancels its touchend: no mouse events, no click",
    !!tapSeen && tapSeen.ended > 0 && tapSeen.prevented === tapSeen.ended && tapSeen.mouse === 0 && tapSeen.clicks === 0,
    tapEvents || "no counters");

  // A message's own text in the timeline (to the right of the sidebar), never a divider
  // line or a border: whatever the number of rows, a tap on it selects the message.
  const msgPoint = await page.eval(`(() => {
    const g = ${GRID}; if (!g) return null;
    const rows = [...g.children];
    for (let r = 1; r < rows.length - 4; r++) {
      const cells = [...rows[r].children];
      const line = cells.map((s) => s.textContent || " ").join("");
      const c = line.indexOf("Good to know", 26);
      if (c >= 0) {
        const rect = cells[c].getBoundingClientRect();
        return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2, row: r, col: c,
          bg: getComputedStyle(cells[c]).backgroundColor };
      }
    }
    return null;
  })()`);
  let selected = false;
  if (msgPoint) {
    await page.tap(msgPoint.x, msgPoint.y, 2);
    for (let i = 0; i < 30; i++) {
      await sleep(100);
      const nowBg = await page.eval(`(() => {
        const g = ${GRID};
        const cell = g?.children[${msgPoint.row}]?.children[${msgPoint.col}];
        return cell ? getComputedStyle(cell).backgroundColor : null;
      })()`);
      if (nowBg && nowBg !== msgPoint.bg) {
        selected = true;
        break;
      }
    }
  }
  ok("touch tap selects a room and a message", openedRust && selected,
    msgPoint ? `row ${msgPoint.row} col ${msgPoint.col}` : "no message cell");

  // Long press (600 ms) on the message opens the context menu.
  const beforeMenu = await page.text();
  if (msgPoint) {
    await page.longPress(msgPoint.x, msgPoint.y, 600, 3);
  }
  const menuOpened = !!msgPoint && (await page.waitFor((t) => t.includes("Reply") && t.includes("Copy"), "context menu after long press", 5000));
  ok("touch long press opens the context menu", menuOpened);
  await page.screenshot("6b-long-press.png");
  await page.key("Escape", "Escape", 27);
  await page.waitFor((t) => t === beforeMenu, "context menu closed", 5000);

  // Vertical swipe down scrolls toward older messages while the page never scrolls.
  const beforeSwipe = await page.text();
  const swipeX = g.term.left + g.columns * g.cellW * 0.7;
  const startY = g.term.top + g.rows * g.cellH * 0.25;
  const endY = startY + g.cellH * 8;
  await page.swipe(swipeX, startY, endY, 10, 4);
  const swiped = await page.waitFor((t) => t !== beforeSwipe, "messages to scroll on swipe", 5000);
  const offset = await page.eval("({ x: window.scrollX, y: window.scrollY })");
  ok("touch swipe scrolls the messages and keeps page scroll offset at 0",
    swiped && offset.x === 0 && offset.y === 0,
    `scroll=(${offset.x},${offset.y})`);

  // Fast swipe fling launches inertia glide beyond the initial swipe, and a new
  // pointerdown stops it immediately.
  await page.key("2", "Digit2", 50, 1); // Alt-2 focus timeline
  // From the newest message, and how fast: pixels in a millisecond.
  const flingOnce = async (touchId) => {
    await page.key("End", "End", 35);
    await page.waitText("Shipping a TUI client", 5000);
    const y0 = startY;
    const y1 = startY + g.cellH * 2.2;
    const began = performance.now();
    await page.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x: swipeX, y: y0, id: touchId }] });
    for (let i = 1; i <= 3; i++) {
      await sleep(4);
      await page.cmd("Input.dispatchTouchEvent", {
        type: "touchMove",
        touchPoints: [{ x: swipeX, y: y0 + ((y1 - y0) * i) / 3, id: touchId }],
      });
    }
    await sleep(4);
    await page.cmd("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
    return (y1 - y0) / (performance.now() - began);
  };
  // A busy machine can make it a slow one, which ends with the finger (MIN_GLIDE_VELOCITY in
  // web/src/pointer/touch.rs, and a bit).
  const QUICK = 0.3;
  const fling = async (touchId) => {
    let speed = 0;
    for (let tries = 0; speed <= QUICK && tries < 5; tries += 1) speed = await flingOnce(touchId);
    return Number(speed.toFixed(2));
  };
  const speeds = [await fling(5)];
  const rightAfterFling = await page.text();
  await sleep(450);
  const afterGlide = await page.text();
  const glidedFurther = afterGlide !== rightAfterFling;

  // Fling again from bottom, then cancel mid-glide with a new pointerdown.
  speeds.push(await fling(6));
  await sleep(30);
  await page.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x: swipeX, y: startY, id: 7 }] });
  await sleep(80);
  const onStopTouch = await page.text();
  await sleep(300);
  const afterStopHold = await page.text();
  await page.cmd("Input.dispatchTouchEvent", { type: "touchCancel", touchPoints: [] });
  ok("touch swipe fling glides beyond initial swipe and a new pointerdown stops the glide",
    glidedFurther && afterStopHold === onStopTouch,
    `glidedFurther=${glidedFurther}, stoppedCleanly=${afterStopHold === onStopTouch}, px/ms=${speeds.join(" and ")}`);

  // Synthetic two-pointer pinch over #term steps --mr-font-size up and down, and
  // Settings "Text size" row updates --mr-font-size.
  const readFontPx = () => page.eval(`(() => {
    const raw = getComputedStyle(document.documentElement).getPropertyValue("--mr-font-size").trim();
    return parseInt(raw, 10) || 0;
  })()`);
  const fontStart = await readFontPx();
  const pinchCx = g.term.left + g.columns * g.cellW * 0.5;
  const pinchCy = g.term.top + g.rows * g.cellH * 0.5;
  await page.pinch(pinchCx, pinchCy, 40, 110, 8);
  await sleep(150);
  const fontAfterOut = await readFontPx();
  await page.pinch(pinchCx, pinchCy, 110, 50, 8);
  await sleep(150);
  const fontAfterIn = await readFontPx();

  await page.key("F2", "F2", 113);
  const hasTextSizeRow = await page.waitText("Text size", 5000);
  for (let i = 0; i < 6; i++) {
    const cur = await page.text();
    if (cur.includes("› Text size")) break;
    await page.key("ArrowDown", "ArrowDown", 40);
    await sleep(40);
  }
  const beforeStep = await readFontPx();
  await page.key("ArrowRight", "ArrowRight", 39);
  await sleep(150);
  const afterStep = await readFontPx();
  await page.key("Escape", "Escape", 27);
  await page.waitGone("Text size", 5000);
  ok("two-pointer pinch and Settings \"Text size\" row update --mr-font-size",
    fontStart === 15 && fontAfterOut > fontStart && fontAfterIn < fontAfterOut &&
    hasTextSizeRow && afterStep === beforeStep + 1,
    `start=${fontStart} out=${fontAfterOut} in=${fontAfterIn} settings=${beforeStep}->${afterStep}`);

  // Touch tap on the grid still works immediately after two-pointer pinch, and also
  // after synthetic Safari gesturestart/gesturechange/gestureend with dropped pointerup.
  const designPt = await page.find(" design", 0, 25);
  if (designPt) await page.tap(designPt[0] + g.cellW * 2, designPt[1], 4);
  const tappedAfterPinch = !!designPt && (await page.waitFor((t) => t.split("\n")[0].includes("#design"), "#design tapped after pinch", 5000));

  const fontBeforeSafari = await readFontPx();
  await page.eval(`(() => {
    const term = document.getElementById("term");
    const r = term.getBoundingClientRect();
    const cx = r.left + r.width / 2;
    const cy = r.top + r.height / 2;
    term.dispatchEvent(new PointerEvent("pointerdown", { pointerType: "touch", pointerId: 91, isPrimary: true, clientX: cx - 30, clientY: cy, bubbles: true, cancelable: true }));
    term.dispatchEvent(new PointerEvent("pointerdown", { pointerType: "touch", pointerId: 92, isPrimary: false, clientX: cx + 30, clientY: cy, bubbles: true, cancelable: true }));
    document.dispatchEvent(new Event("gesturestart", { bubbles: true, cancelable: true }));
    const gc = new Event("gesturechange", { bubbles: true, cancelable: true });
    gc.scale = 1.25;
    document.dispatchEvent(gc);
    document.dispatchEvent(new Event("gestureend", { bubbles: true, cancelable: true }));
    return true;
  })()`);
  await sleep(150);
  const fontAfterSafari = await readFontPx();
  const rustPt2 = await page.find(" rust", 0, 25);
  if (rustPt2) await page.tap(rustPt2[0] + g.cellW * 2, rustPt2[1], 5);
  const tappedAfterSafari = !!rustPt2 && (await page.waitFor((t) => t.split("\n")[0].includes("#rust"), "#rust tapped after Safari gesture", 5000));
  ok("touch tap on grid still works after two-pointer pinch and Safari gesture* with dropped pointerup",
    tappedAfterPinch && fontAfterSafari > fontBeforeSafari && tappedAfterSafari,
    `afterPinch=${tappedAfterPinch}, safariFont=${fontBeforeSafari}->${fontAfterSafari}, afterSafari=${tappedAfterSafari}`);

  // The room list changes while a finger is on it (here by what is typed into its filter, as news of
  // other rooms do it all the time): the tap opens the room that the finger came down on. It is
  // lifted long before the half second after which it would be a long press.
  const lineOf = (text, name) => text.split("\n").findIndex((line) => line.slice(0, 25).includes(name));
  await page.key("1", "Digit1", 49, 1); // Alt-1: the room list
  await sleep(120);
  const before = await page.text();
  const held = await page.find(" design", 0, 25);
  let during = before;
  if (held) {
    const at = { x: held[0] + g.cellW * 2, y: held[1], id: 8 };
    await page.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [at] });
    await page.type("de");
    for (let i = 0; i < 15 && lineOf(during, " design") === lineOf(before, " design"); i++) {
      await sleep(15);
      during = await page.text();
    }
    await page.cmd("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  }
  const [stood, stands] = [lineOf(before, " design"), lineOf(during, " design")];
  const openedHeld = !!held && (await page.waitFor((t) => t.split("\n")[0].includes("#design"), "#design opened by the finger that was on it", 5000));
  ok("a tap opens the room that the finger came down on, though the list has moved since",
    stood > 0 && stands > 0 && stands !== stood && openedHeld,
    `line ${stood} -> ${stands}, opened=${openedHeld}`);
  await onABorder();
  await nearTheTextField();
  await aFingerThatStops();
  await keyboardAfterTaps();
  await backOverTheKeyboard();
}

// A finger exactly on the border between two rows. On a phone, whose screen is finer than the page's
// pixels, both the border and the place of a touch have a fraction: without it the touch would be in
// the row above.
async function onABorder() {
  const page = await Page.open("touch-border", null, 720, 420);
  await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 2 });
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  // As high as a phone's: 49 pixels of its screen, of which it has 2.8125 to one of the page's. (Rows
  // are as high as a cell that is measured, and a pixel ratio set from here does not change that.)
  await page.eval(`(() => {
    const sheet = new CSSStyleSheet();
    sheet.replaceSync("#term > pre > span { height: 17.4222px; }");
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
    window.dispatchEvent(new Event("resize"));
    return true;
  })()`);
  await page.waitGeometry((x) => x.rows > 0 && Math.abs(x.cellH - 17.4222) < 0.02 && fits(x));
  // Each stands right below another room, which would open in its place.
  const said = [];
  let tapped = 0;
  let wrong = 0;
  for (const name of ["nixos", "matrix-rat", "off-topic"]) {
    const at = await page.eval(`(() => {
      const row = [...${GRID}.children].find((r) =>
        [...r.children].slice(0, 25).map((s) => s.textContent || " ").join("").includes(" ${name}"));
      const r = row?.children[6].getBoundingClientRect();
      return r ? { x: r.left, y: r.top } : null;
    })()`);
    if (!at || at.y % 1 < 0.05) {
      said.push(at ? `${name} at ${at.y}, almost a whole pixel` : `${name} not in the list`);
      continue;
    }
    tapped += 1;
    await page.tap(at.x, at.y, 9);
    const opened = await page.waitFor((t) => t.split("\n")[0].includes(`#${name}`), `#${name} opened at its border`, 3000);
    said.push(`${name} at ${at.y.toFixed(3)}: ${opened ? "opened" : (await page.text()).split("\n")[0].trim()}`);
    if (!opened) wrong += 1;
  }
  ok("a tap exactly on the upper border of a room's row, at a fraction of a pixel, opens that room",
    tapped > 0 && wrong === 0, said.join("; "));
  await page.close();
}

// --- Engine-drawn key bar and visual viewport ----------------------------------------

export async function keybar() {
  // Forced grid key bar on a desktop-sized page (mr.keybar = "always"): test all bar
  // actions, pointerdown preventDefault on #term, Ctrl/Alt latch & lock cycles, no Submit
  // key, and the Send block muted when empty.
  const page = await Page.open("keybar", null, 900, 600);
  await page.navigate(pageUrl);
  await page.eval("localStorage.setItem('mr.keybar', 'always')");
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  const g = await page.waitGeometry((x) => x.rows > 0 && fits(x));
  const kb = await page.keybarState();
  const sb = await page.sendBlockState();
  const hasAll = ["esc", "tab", "ctrl", "alt", "enter", "left", "up", "down", "right", "palette", "paste"]
    .every((k) => Array.isArray(kb.keys[k]));
  ok("grid key bar (mr.keybar=always): no HTML #keybar, 3-row keys (☰ far left .. Paste far right) + inert margins, 6x3 Send block muted when empty",
    !kb.hasHtml && kb.visible && kb.aboveComposer && hasAll && kb.submit === null &&
    kb.heightRows === 3 && kb.heightPx >= 48 && kb.topMarginBlank && kb.botMarginBlank &&
    kb.cols.palette < kb.cols.esc && kb.cols.right < kb.cols.paste &&
    sb.visible && sb.widthCells === 6 && sb.heightRows === 3 && sb.enabled === false && fits(g),
    `${sizeNote(g)}, row=${kb.row}/${kb.rows}(${kb.heightRows}r/${Math.round(kb.heightPx)}px), paste=${kb.paste?.label}, sendBlock=${sb.widthCells}x${sb.heightRows}/${sb.enabled}`);

  // Record pointerdown defaultPrevented on #term for key-bar clicks.
  await page.eval(`(() => {
    window.__kbDown = [];
    document.getElementById('term').addEventListener('pointerdown', (e) => {
      window.__kbDown.push(e.defaultPrevented);
    });
    return true;
  })()`);

  // ☰ opens the command palette (ShellCommand::Palette), keeping the key bar directly
  // above "3 Message" with Run enabled and the composer's bottom border intact; Esc closes it.
  await page.pressBar("palette");
  const openedPalette = await page.waitText("Command palette");
  await sleep(60);
  const palKb = await page.keybarState();
  const palBottomBorder = await page.eval(`(() => {
    const g = ${GRID}; if (!g || g.children.length < 2) return "";
    const row = g.children[g.children.length - 2];
    return [...row.children].map(s => s.textContent || " ").join("");
  })()`);
  const activeAfterBar = await page.eval("document.activeElement?.tagName ?? ''");
  const preventedPalette = await page.eval("window.__kbDown.at(-1) === true");
  ok("grid key bar ☰ opens command palette via pointerdown preventDefault and keeps bar above 3 Message",
    openedPalette && preventedPalette && activeAfterBar !== "BUTTON" &&
    palKb.visible && palKb.aboveComposer && palKb.heightRows === 3 &&
    palBottomBorder.includes("╰") && palBottomBorder.includes("╯") &&
    palKb.paste?.label === "Paste" && palKb.pasteGap >= 2 && palKb.submit === null,
    `prevented=${preventedPalette}, row=${palKb.row}/${palKb.rows}, aboveComposer=${palKb.aboveComposer}, paste=${palKb.paste?.label}, gap=${palKb.pasteGap}`);
  await page.pressBar("esc");
  ok("grid key bar Esc closes the command palette", await page.waitGone("Command palette"));

  // Latched Ctrl + physical 'p' opens palette and clears the latch; next 'p' types plain 'p'.
  await page.pressBar("ctrl");
  await sleep(60);
  const ctrlLatched = await page.keybarState();
  await page.screenshot("6c-keybar.png");
  await page.key("p", "KeyP", 80, 0, "p");
  const paletteFromLatch = await page.waitText("Command palette");
  await sleep(60);
  const ctrlAfter = await page.keybarState();
  for (const [ch, code, keyCode] of [["p", "KeyP", 80], ["x", "KeyX", 88], ["q", "KeyQ", 81]]) {
    await page.key(ch, code, keyCode, 0, ch);
  }
  const plainTyped = await page.waitText("pxq", 5000);
  ok("latched Ctrl + p opens palette, clears latch, and next p types plainly",
    ctrlLatched.ctrl?.state === "latched" && paletteFromLatch &&
    ctrlAfter.ctrl?.state === "off" && plainTyped,
    `before=${ctrlLatched.ctrl?.state}, after=${ctrlAfter.ctrl?.state}`);
  await page.pressBar("esc");
  await page.waitGone("Command palette");

  // Tap toggles Off <-> Latched (never locks),
  // long-press (>= 450 ms) locks across keys with a toast, and a tap releases it.
  const headerBefore = (await page.text()).split("\n")[0];
  await page.pressBar("ctrl");
  await sleep(60);
  const ctrlTap1 = await page.keybarState();
  await page.pressBar("ctrl");
  await sleep(60);
  const ctrlTap2 = await page.keybarState();
  await page.holdBar("ctrl", 550);
  await sleep(60);
  const ctrlLocked = await page.keybarState();
  const ctrlLockToast = await page.waitText("Ctrl is locked: tap Ctrl to release", 3000);
  await page.pressBar("down");
  const switchedRoom = await page.waitFor((t) => t.split("\n")[0] !== headerBefore, "room switched by locked Ctrl-Down", 5000);
  await sleep(60);
  const stillLocked = await page.keybarState();
  await page.pressBar("ctrl");
  await sleep(60);
  const ctrlReleased = await page.keybarState();
  ok("Ctrl tap toggles Off <-> Latched, long-press (>= 450 ms) locks with toast across bar ↓, and tap releases",
    ctrlTap1.ctrl?.state === "latched" && ctrlTap2.ctrl?.state === "off" &&
    ctrlLocked.ctrl?.state === "locked" && ctrlLockToast && switchedRoom &&
    stillLocked.ctrl?.state === "locked" && ctrlReleased.ctrl?.state === "off" &&
    ctrlTap1.ctrl?.bg !== ctrlLocked.ctrl?.bg,
    `${ctrlTap1.ctrl?.state} -> ${ctrlTap2.ctrl?.state} -> hold=${ctrlLocked.ctrl?.state}(toast=${ctrlLockToast}) -> ${stillLocked.ctrl?.state} -> ${ctrlReleased.ctrl?.state}`);

  // Latched Alt + bar ← sends Alt-Left (focuses Sidebar) and clears the latch.
  await page.pressBar("alt");
  await sleep(60);
  const altLatched = await page.keybarState();
  await page.pressBar("left");
  await sleep(60);
  const altAfter = await page.keybarState();
  for (const [ch, code, keyCode] of [["r", "KeyR", 82], ["u", "KeyU", 85], ["s", "KeyS", 83], ["t", "KeyT", 84]]) {
    await page.key(ch, code, keyCode, 0, ch);
  }
  const sidebarFocused = await page.waitFor((t) => t.includes("rust") && !t.includes("off-topic"), "Alt-Left focused sidebar filter", 5000);
  ok("latched Alt + bar ← sends Alt-Left (focuses sidebar) and clears latch",
    altLatched.alt?.state === "latched" && altAfter.alt?.state === "off" && sidebarFocused,
    `before=${altLatched.alt?.state}, after=${altAfter.alt?.state}`);
  await page.pressBar("esc");
  await page.waitText("off-topic");
  // Tab from Sidebar cycles focus cleanly (bar Tab reaches the app). Wait a frame between
  // taps because Sidebar -> Timeline hides the left-side Paste key and shifts Tab left.
  await page.pressBar("tab");
  await sleep(60);
  await page.pressBar("tab");
  await sleep(60);
  for (const [ch, code, keyCode] of [
    ["t", "KeyT", 84], ["a", "KeyA", 65], ["b", "KeyB", 66],
    ["-", "Minus", 189], ["o", "KeyO", 79], ["k", "KeyK", 75],
  ]) {
    await page.key(ch, code, keyCode, 0, ch);
  }
  ok("grid key bar Tab cycles focus back to composer", await page.waitText("tab-ok", 5000));

  await heldByMouse(page);
  await heldByFinger();
  await heldUnderAPicture();
}

export async function viewport() {
  // Phone-sized coarse pointer page: engine-drawn key bar directly above "3 Message",
  // invisible overlay #field taking 0 px flex height, and visualViewport shrinking keeps
  // key bar, composer, and status line in view.
  const page = await Page.open("viewport", null, 390, 844);
  await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await page.size(390, 844, true);
  await page.navigate(demoUrl);
  await page.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on phone");
  const full = await page.waitGeometry((x) => x.rows > 25 && fits(x));
  const coarse = await page.eval("window.matchMedia('(pointer: coarse)').matches");
  const kbAuto = await page.keybarState();
  const fldAuto = await page.fieldState();
  ok("coarse pointer draws grid key bar above 3 Message with invisible overlay #field (0 px flex height)",
    coarse === true && !kbAuto.hasHtml && kbAuto.visible === true && kbAuto.aboveComposer &&
    fldAuto.visible === true && fldAuto.overlay === true && fldAuto.opacity === "1" &&
    Math.abs(full.term.bottom - full.bodyBottom) < 1.5 && fits(full),
    `coarse=${coarse}, ${sizeNote(full)}, keybarRow=${kbAuto.row}, opacity=${fldAuto.opacity}`);

  // Type a marker in the composer so we can verify the composer stays visible when shrunk.
  for (const [ch, code, keyCode] of [
    ["s", "KeyS", 83], ["t", "KeyT", 84], ["a", "KeyA", 65], ["y", "KeyY", 89],
    ["-", "Minus", 189], ["v", "KeyV", 86], ["i", "KeyI", 73], ["s", "KeyS", 83],
  ]) {
    await page.key(ch, code, keyCode, 0, ch);
  }
  const hasDraft = await page.waitText("stay-vis", 5000);

  // Helper: compare two DOM rects within tolerance (px).
  const rectErr = (a, b) => !a || !b ? 999 : Math.max(
    Math.abs(a.left - b.left), Math.abs(a.top - b.top),
    Math.abs(a.right - b.right), Math.abs(a.bottom - b.bottom),
  );
  const composerCellsRect = (p) => p.eval(`(() => {
    const g = ${GRID}; if (!g) return null;
    const rows = [...g.children];
    const rTop = rows.findIndex(r => [...r.children].map(s => s.textContent || ' ').join('').includes('3 Message'));
    if (rTop < 0) return null;
    let rBot = -1;
    for (let i = rTop + 1; i < rows.length; i++) {
      if ((rows[i].children[0]?.textContent || '') === '╰') { rBot = i; break; }
    }
    if (rBot <= rTop + 1) return null;
    const firstRow = [...rows[rTop + 1].children];
    const attachCol = firstRow.findIndex(s => (s.textContent || '').includes('📎'));
    const leftCol = 2;
    const rightCol = attachCol > leftCol ? attachCol - 1 : firstRow.length - 2;
    const tl = rows[rTop + 1].children[leftCol].getBoundingClientRect();
    const br = rows[rBot - 1].children[rightCol - 1].getBoundingClientRect();
    return { left: tl.left, top: tl.top, right: br.right, bottom: br.bottom, width: br.right - tl.left, height: br.bottom - tl.top };
  })()`);

  // Simulate iOS soft keyboard: shrink ONLY window.visualViewport (no native window resize)
  // and dispatch visualViewport 'resize' with an offsetTop shift.
  await page.eval(`(() => {
    const vv = window.visualViewport;
    window.__vv = { width: 390, height: 440, offsetTop: 12, offsetLeft: 0, scale: 1 };
    for (const prop of ["width", "height", "offsetTop", "offsetLeft", "scale"]) {
      Object.defineProperty(vv, prop, { configurable: true, get: () => window.__vv[prop] });
    }
    vv.dispatchEvent(new Event("resize"));
    return true;
  })()`);
  const vvShrunk = await page.waitGeometry((x) => x.rows > 0 && x.rows < full.rows - 10 && fits(x));
  const vvProps = await page.eval(`(() => {
    const s = document.documentElement.style;
    return { h: s.getPropertyValue('--vv-height'), top: s.getPropertyValue('--vv-top') };
  })()`);
  const vvKb = await page.keybarState();
  const vvOverlay = (await page.fieldState()).rect;
  const vvCells = await composerCellsRect(page);
  const vvErr = rectErr(vvOverlay, vvCells);
  const composerStillVisible = hasDraft && (await page.text()).includes("stay-vis");
  const bottomFits = Math.abs(vvShrunk.term.bottom - 452) < 1.5;
  ok("visualViewport shrink (no window resize) reduces rows and keeps grid key bar, overlay & composer aligned",
    vvShrunk.rows < full.rows && fits(vvShrunk) && bottomFits && vvKb.visible && vvKb.aboveComposer &&
    composerStillVisible && vvProps.h === "440px" && vvProps.top === "12px" && vvErr < 1.5,
    `${sizeNote(full)} -> ${sizeNote(vvShrunk)}, vv=${vvProps.h}@${vvProps.top}, overlayErr=${vvErr.toFixed(2)}px`);

  // Pure visualViewport offsetTop scroll (no width/height change, no resize event): overlay
  // must shift atomically with #term and stay aligned over the composer cells.
  await page.eval(`(() => {
    window.__vv.offsetTop = 48;
    window.visualViewport.dispatchEvent(new Event("scroll"));
    return true;
  })()`);
  await sleep(60);
  const scrolledOverlay = (await page.fieldState()).rect;
  const scrolledCells = await composerCellsRect(page);
  const scrollErr = rectErr(scrolledOverlay, scrolledCells);
  const movedBy36 = scrolledOverlay && vvOverlay && Math.abs((scrolledOverlay.top - vvOverlay.top) - 36) < 1.5;

  // Clean 0-offset shrunk visual viewport screenshot (simulating soft keyboard below y=440).
  await page.eval(`(() => {
    window.__vv.offsetTop = 0;
    window.visualViewport.dispatchEvent(new Event("scroll"));
    return true;
  })()`);
  await sleep(150);
  const zeroOverlay = (await page.fieldState()).rect;
  const zeroCells = await composerCellsRect(page);
  const zeroErr = rectErr(zeroOverlay, zeroCells);
  ok("visualViewport offsetTop scroll keeps overlay rect aligned with focused cells without resize",
    movedBy36 && scrollErr < 1.5 && zeroErr < 1.5,
    `deltaTop=${scrolledOverlay && vvOverlay ? (scrolledOverlay.top - vvOverlay.top).toFixed(1) : "-"}, err48=${scrollErr.toFixed(2)}px, err0=${zeroErr.toFixed(2)}px`);
  await page.screenshot("6d-viewport.png");

  // Pinch-zoom (scale > 1.01) drops --vv-height so body keeps its full layout size.
  await page.eval(`(() => {
    window.__vv.scale = 2.0;
    window.__vv.height = 220;
    window.visualViewport.dispatchEvent(new Event("resize"));
    return true;
  })()`);
  const zoomed = await page.waitGeometry((x) => x.rows === full.rows && fits(x));
  const vvZoomed = await page.eval("document.documentElement.style.getPropertyValue('--vv-height')");
  ok("pinch-zoom drops --vv-height and keeps full grid rows",
    vvZoomed === "" && zoomed.rows === full.rows && fits(zoomed),
    `${sizeNote(zoomed)}, --vv-height=${JSON.stringify(vvZoomed)}`);

  // iOS standalone web apps sometimes end a keyboard's dismissal without a last
  // visualViewport resize, which left --vv-height short (a blank band the keyboard's height
  // under the grid) until some other event. The shell's beat finds the full height on its
  // own; while the viewport is steady it writes no --vv-* property at all.
  await page.eval(`(() => {
    window.__vvWrites = 0;
    const setProperty = CSSStyleDeclaration.prototype.setProperty;
    CSSStyleDeclaration.prototype.setProperty = function (name, ...rest) {
      if (String(name).startsWith("--vv-")) window.__vvWrites++;
      return setProperty.call(this, name, ...rest);
    };
    Object.assign(window.__vv, { width: 390, height: 440, offsetTop: 0, offsetLeft: 0, scale: 1 });
    window.visualViewport.dispatchEvent(new Event("resize"));
    return true;
  })()`);
  const kbUp = await page.waitGeometry((x) => x.rows > 0 && x.rows < full.rows - 10 && fits(x));
  await sleep(300);
  const writesSteady0 = await page.eval("window.__vvWrites");
  await sleep(1200);
  const steadyWrites = (await page.eval("window.__vvWrites")) - writesSteady0;
  // The keyboard goes away, and no event says so.
  await page.eval("(() => { window.__vv.height = 844; return true; })()");
  const kbGone = await page.waitGeometry((x) => x.rows === full.rows && fits(x), 3000);
  const kbGoneProps = await page.eval(`(() => {
    const s = document.documentElement.style;
    return { h: s.getPropertyValue('--vv-height'), writes: window.__vvWrites };
  })()`);
  ok("a visualViewport that grows back with no event (iOS keyboard gone without a last resize) is pinned again by the beat; a steady one gets no --vv-* writes",
    kbUp.rows < full.rows - 10 && steadyWrites === 0 && kbGone.rows === full.rows && fits(kbGone) &&
    kbGoneProps.h === "844px" && kbGoneProps.writes > writesSteady0,
    `${sizeNote(kbUp)} -> ${sizeNote(kbGone)}, steadyWrites=${steadyWrites}, --vv-height=${JSON.stringify(kbGoneProps.h)}`);

  // Restore native visualViewport properties and verify real CDP device metrics shrink too.
  await page.eval(`(() => {
    for (const prop of ["width", "height", "offsetTop", "offsetLeft", "scale"]) {
      delete window.visualViewport[prop];
    }
    return true;
  })()`);
  await page.size(390, 460, true);
  const cdpShrunk = await page.waitGeometry((x) => x.rows > 0 && x.rows < full.rows - 10 && fits(x));
  const cdpKb = await page.keybarState();
  const cdpComposer = (await page.text()).includes("stay-vis");
  const cdpOverlay = (await page.fieldState()).rect;
  const cdpCells = await composerCellsRect(page);
  const cdpErr = rectErr(cdpOverlay, cdpCells);
  ok("CDP device metrics shrink reduces rows and keeps grid key bar, overlay & composer aligned",
    cdpShrunk.rows < full.rows && fits(cdpShrunk) && cdpComposer && cdpKb.visible && cdpKb.aboveComposer &&
    Math.abs(cdpShrunk.term.bottom - 460) < 1.5 && cdpErr < 1.5,
    `${sizeNote(full)} -> ${sizeNote(cdpShrunk)}, overlayErr=${cdpErr.toFixed(2)}px`);

  // Narrow phone (360x640, ~39 cols): ☰ on left, ↵ and the arrows 2x3, Pst flush right, 6x3 Send block.
  await page.size(360, 640, true);
  const narrowG = await page.waitGeometry((x) => x.columns <= 40 && x.columns >= 36 && fits(x));
  await sleep(80);
  const narrowKb = await page.keybarState();
  const narrowSb = await page.sendBlockState();
  const narrowAll = ["palette", "esc", "tab", "ctrl", "alt", "enter", "left", "up", "down", "right", "paste"]
    .every((k) => Array.isArray(narrowKb.keys[k]));
  ok("narrow phone (36-40 cols) keeps all 11 3-row keys (☰ left .. ↵ ← ↑ ↓ → .. Pst right) with spaced tiles and 6x3 Send block beside 3 Message",
    narrowG.columns >= 36 && narrowG.columns <= 40 && narrowKb.visible && narrowKb.aboveComposer &&
    narrowKb.heightRows === 3 && narrowKb.topMarginBlank && narrowKb.botMarginBlank &&
    narrowAll && (narrowKb.paste?.label === "Pst" || narrowKb.paste?.label === "Paste") &&
    narrowKb.cols.palette < narrowKb.cols.esc && narrowKb.cols.right < narrowKb.cols.paste &&
    narrowKb.arrowWidths.every((w) => w >= 2) && narrowKb.arrowGaps.every((g) => g >= 1) &&
    narrowKb.enterWidth === narrowKb.arrowWidths[0] && narrowKb.submit === null &&
    narrowSb.visible && narrowSb.widthCells === 6 && narrowSb.heightRows === 3,
    `${sizeNote(narrowG)}, line=${JSON.stringify(narrowKb.line)}, arrows=${JSON.stringify(narrowKb.arrowWidths)}/${JSON.stringify(narrowKb.arrowGaps)}, sendBlock=${narrowSb.widthCells}x${narrowSb.heightRows}`);

  // Safe-area insets (Emulation.setSafeAreaInsetsOverride): #term lies inside the insets,
  // #bar and #overlay clear the top/side/bottom insets, #field.mr-field-overlay stays on
  // the composer's grid cells, and tapping a room still selects the right room.
  const safePage = await Page.open("viewport-safe-area", null, 390, 844);
  try {
    let insetErr = null;
    try {
      await safePage.cmd("Emulation.setSafeAreaInsetsOverride", {
        insets: { top: 24, bottom: 20, left: 12, right: 12 },
      });
    } catch (err) {
      insetErr = err?.message || String(err);
    }
    if (insetErr) {
      ok("safe-area insets: Emulation.setSafeAreaInsetsOverride supported", false, insetErr);
    } else {
      await safePage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
      await safePage.size(390, 844, true);
      await safePage.navigate(demoUrl);
      await safePage.waitFor((t) => t.includes("3 Message") || t.includes("📎"), "demo drawn with safe-area insets");
      const fitsInset = (g) =>
        g.rows > 0 && g.columns > 0 && g.barHidden === true &&
        Math.abs(g.barHeight) < 0.5 &&
        Math.abs(g.term.top - (g.bodyTop + 24)) < 0.5 &&
        g.lastBottom <= g.term.bottom + 0.5 && g.term.bottom - g.lastBottom < g.cellH &&
        g.rowRight <= g.term.right + 0.5 && g.term.right - g.rowRight < g.cellW;
      const sg = await safePage.waitGeometry((x) => x.rows > 20 && fitsInset(x));
      await sleep(80);
      const safeLayout = await safePage.eval(`(() => {
        const iw = window.innerWidth;
        const ih = window.innerHeight;
        const term = document.getElementById('term').getBoundingClientRect();
        const bar = document.getElementById('bar');
        const ov = document.getElementById('overlay');
        const prevBarHidden = bar.hidden;
        const prevOvHidden = ov.hidden;
        bar.hidden = false;
        ov.hidden = false;
        const barRect = bar.getBoundingClientRect();
        const ovRect = ov.getBoundingClientRect();
        const ovCs = getComputedStyle(ov);
        const pad = {
          top: parseFloat(ovCs.paddingTop) || 0,
          right: parseFloat(ovCs.paddingRight) || 0,
          bottom: parseFloat(ovCs.paddingBottom) || 0,
          left: parseFloat(ovCs.paddingLeft) || 0,
        };
        bar.hidden = prevBarHidden;
        ov.hidden = prevOvHidden;
        return {
          iw, ih,
          term: { left: term.left, top: term.top, right: term.right, bottom: term.bottom },
          barTop: barRect.top,
          barBottom: barRect.bottom,
          barHeight: barRect.height,
          ovTop: ovRect.top,
          pad,
        };
      })()`);
      const safeFld = (await safePage.fieldState()).rect;
      const safeCells = await composerCellsRect(safePage);
      const safeErr = rectErr(safeFld, safeCells);

      await safePage.size(900, 600, true);
      const wideG = await safePage.waitGeometry((x) => x.columns >= 60 && fitsInset(x));
      await safePage.waitFor((t) => t.includes(" design") && t.includes(" rust"), "sidebar rooms visible under safe-area insets");
      await sleep(80);
      const topBefore = (await safePage.text()).split("\n")[0] || "";
      const targetName = topBefore.includes("#design") ? "rust" : "design";
      const targetPt = await safePage.find(` ${targetName}`, 0, 28);
      if (targetPt) await safePage.tap(targetPt[0] + wideG.cellW, targetPt[1], 7);
      const tappedRight = !!targetPt && (await safePage.waitFor(
        (t) => (t.split("\n")[0] || "").includes(`#${targetName}`),
        `#${targetName} opened under safe-area insets`,
        5000,
      ));
      const wideTerm = await safePage.geometry();
      const termInside =
        safeLayout.term.left >= 11.5 &&
        safeLayout.term.top >= 23.5 &&
        safeLayout.term.right <= safeLayout.iw - 11.5 &&
        safeLayout.term.bottom <= safeLayout.ih - 19.5;
      const overlayClear =
        safeLayout.barTop >= 23.5 &&
        safeLayout.ovTop >= safeLayout.barBottom - 0.5 &&
        safeLayout.ovTop >= safeLayout.barHeight + 23.5 &&
        safeLayout.pad.left >= 27.5 &&
        safeLayout.pad.right >= 27.5 &&
        safeLayout.pad.bottom >= 35.5;
      ok("safe-area insets: #term, #bar, #overlay, overlay #field, and room taps respect insets",
        fitsInset(sg) && termInside && overlayClear && safeErr <= 2.0 && fitsInset(wideTerm) && tappedRight,
        JSON.stringify({ safeLayout, safeErr: Number(safeErr.toFixed(2)), targetName, tappedRight }));

      // The bottom inset and an open keyboard together, with the numbers measured on an
      // iPhone (a web app on the home screen): 402x812 without the keyboard, 402x416 with it,
      // and a bottom inset of 34 in both. While the keyboard covers that edge the page must
      // not keep the inset free, whether the keyboard shrinks the layout along with the
      // visual viewport (home screen, Android) or the visual viewport alone (Safari).
      await safePage.cmd("Emulation.setSafeAreaInsetsOverride", {
        insets: { top: 0, bottom: 34, left: 0, right: 0 },
      });
      const phoneSize = (width, height) => safePage.cmd("Emulation.setDeviceMetricsOverride", {
        width, height, screenWidth: 402, screenHeight: 874, deviceScaleFactor: 1, mobile: true,
      });
      const bottom = () => safePage.eval(`(() => {
        const rows = document.querySelectorAll('#term_ratzilla_grid > *');
        const body = document.body.getBoundingClientRect();
        const term = document.getElementById('term').getBoundingClientRect();
        const cell = rows.length ? rows[rows.length - 1].getBoundingClientRect() : null;
        return {
          open: document.body.classList.contains('mr-kbd-open'),
          pad: parseFloat(getComputedStyle(document.body).paddingBottom) || 0,
          free: Math.round((body.bottom - term.bottom) * 10) / 10,
          rest: cell ? Math.round((term.bottom - cell.bottom) * 10) / 10 : null,
          cellH: cell ? cell.height : 0,
          height: Math.round(body.height),
          typing: !!document.activeElement && document.activeElement.id === 'field-text',
          visual: window.visualViewport.height,
          layout: document.documentElement.clientHeight,
        };
      })()`);
      const settled = async (want) => {
        let seen = null;
        for (let i = 0; i < 40; i++) {
          seen = await bottom();
          if (want(seen)) return { ok: true, seen };
          await sleep(100);
        }
        return { ok: false, seen };
      };
      const free = (height) => (s) => s.height === height && s.open && s.pad === 0 && s.free < 0.5 &&
        s.rest !== null && s.rest < s.cellH;
      const kept = (height) => (s) => s.height === height && !s.open && s.pad === 34 && s.free >= 33.5;
      await phoneSize(402, 812);
      const before = await settled(kept(812));
      const field = (await safePage.fieldState()).rect;
      await safePage.tap(field.left + field.width / 2, field.top + field.height / 2, 9);
      const typing = await settled((s) => s.typing && kept(812)(s));
      await phoneSize(402, 416);
      const open = await settled(free(416));
      await phoneSize(874, 150);
      const turned = await settled(free(150));
      await phoneSize(402, 416);
      const back = await settled(free(416));
      await phoneSize(402, 812);
      const gone = await settled(kept(812));
      ok("safe-area insets: a keyboard that shrinks the layout too leaves no margin above it, also when turned",
        before.ok && typing.ok && open.ok && turned.ok && back.ok && gone.ok,
        JSON.stringify({ before, typing, open, turned, back, gone }));

      const visualOnly = (height) => safePage.eval(`(() => {
        const vv = window.visualViewport;
        if (${height}) Object.defineProperty(vv, 'height', { configurable: true, get: () => ${height} });
        else delete vv.height;
        vv.dispatchEvent(new Event('resize'));
      })()`);
      await visualOnly(416);
      const over = await settled((s) => s.layout === 812 && free(416)(s));
      await visualOnly(0);
      const overGone = await settled(kept(812));
      ok("safe-area insets: a keyboard over the layout leaves no margin above it",
        over.ok && overGone.ok, JSON.stringify({ over, overGone }));

      // Safari in a tab, with the numbers measured on an iPhone: the layout makes room for the
      // keyboard (714 -> 384), and then the browser scrolls the page by 98 to show the field.
      // The visual viewport ends with the page, at 286, and nothing is drawn below it: an empty
      // strip of 98. The page scrolls itself back. Chrome has nothing to scroll here, so the
      // page is told what an iPhone says; `scrollTo` puts it right, as a finger does there.
      await safePage.cmd("Emulation.setSafeAreaInsetsOverride", {
        insets: { top: 0, bottom: 0, left: 0, right: 0 },
      });
      const moveUp = (by, height) => safePage.eval(`(() => {
        const vv = window.visualViewport;
        const own = (what, name, get) => Object.defineProperty(what, name, { configurable: true, get });
        window.__movedUp = ${by};
        window.__backs = 0;
        // The window's own, so they are put back and not only taken away.
        window.__scrolling = ['scrollY', 'scrollTo'].map((name) => [name, Object.getOwnPropertyDescriptor(window, name)]);
        own(window, 'scrollY', () => window.__movedUp);
        own(vv, 'offsetTop', () => window.__movedUp);
        own(vv, 'height', () => ${height} - window.__movedUp);
        window.scrollTo = () => {
          window.__backs++;
          window.__movedUp = 0;
          setTimeout(() => vv.dispatchEvent(new Event('scroll')), 0);
        };
        vv.dispatchEvent(new Event('scroll'));
      })()`);
      const asChrome = () => safePage.eval(`(() => {
        const vv = window.visualViewport;
        delete vv.offsetTop; delete vv.height;
        for (const [name, was] of window.__scrolling) {
          delete window[name];
          if (was) Object.defineProperty(window, name, was);
        }
        const backs = window.__backs;
        delete window.__movedUp; delete window.__backs; delete window.__scrolling;
        vv.dispatchEvent(new Event('resize'));
        return backs;
      })()`);
      const plain = (height) => (s) => s.height === height && !s.open;
      await phoneSize(402, 714);
      const tabBefore = await settled((s) => s.typing && plain(714)(s));
      await phoneSize(402, 384);
      const tabOpen = await settled(free(384));
      await moveUp(98, 384);
      const tabBack = await settled((s) => s.visual === 384 && free(384)(s));
      const tabBacks = await asChrome();
      await phoneSize(402, 714);
      const tabGone = await settled(plain(714));
      ok("a page that Safari moves up after it made room for the keyboard scrolls itself back",
        tabBefore.ok && tabOpen.ok && tabBack.ok && tabBacks === 1 && tabGone.ok,
        JSON.stringify({ tabBefore, tabOpen, tabBack, tabBacks, tabGone }));

      // Where the keyboard only covers the page, the scroll is what shows the field: it stays.
      await moveUp(330, 714);
      const coverOpen = await settled((s) => s.visual === 384 && free(384)(s));
      await sleep(600);
      const coverBacks = await asChrome();
      const coverGone = await settled(plain(714));
      ok("a page that is scrolled under a keyboard covering it keeps that scroll",
        coverOpen.ok && coverBacks === 0 && coverGone.ok,
        JSON.stringify({ coverOpen, coverBacks, coverGone }));
    }
  } finally {
    await safePage.cmd("Emulation.setSafeAreaInsetsOverride", {
      insets: { top: 0, bottom: 0, left: 0, right: 0 },
    }).catch(() => {});
    await safePage.close().catch(() => {});
  }
  await swipeInALowWindow();
}
