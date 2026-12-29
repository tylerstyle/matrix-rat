// The invisible text field that lies over the message box: it gives a phone its keyboard, its
// suggestions and its selection. Return, line breaks and marked text are in typing.mjs.

import { noted, ok, pageUrl, sleep } from "./driver/run.mjs";
import { send } from "./driver/devtools.mjs";
import { demoUrl, fits, GRID, Page, sizeNote } from "./driver/page.mjs";

// --- 2d. Invisible phone overlay field & mr.text_field=always (Task 129 / step 15) ---

export async function field() {
  // On a computer #field is invisible and takes no click by default; mr.text_field = "always"
  // restores step 15's visible 52 px row + Send button (greyed while empty, enabled once typed).
  const desk = await Page.open("field-desk", demoUrl, 900, 600);
  await desk.waitText("Rooms");
  const deskDefault = await desk.fieldState();
  const deskSendBlock = await desk.sendBlockState();
  ok("desktop fine pointer: #field is an invisible overlay that takes no click, and there is no phone Send block",
    deskDefault.overlay === true && deskDefault.pointerEvents === "none" && deskDefault.overlayFocused === false &&
    deskSendBlock.visible === false && deskDefault.send?.visible === false &&
    deskDefault.mountedCount === 1 && deskDefault.sec === null && deskDefault.passwordCount === 0,
    `overlay=${deskDefault.overlay}, events=${deskDefault.pointerEvents}, sendBlock=${deskSendBlock.visible}, mounted=${deskDefault.mountedCount}, pw=${deskDefault.passwordCount}`);

  await desk.eval("localStorage.setItem('mr.text_field', 'always')");
  await desk.navigate(demoUrl);
  await desk.waitText("Rooms");
  const deskAlwaysG = await desk.waitGeometry((x) => x.rows > 0 && x.field !== null && !x.field.overlay && fits(x));
  const deskAlways = await desk.fieldState();
  await desk.eval("document.getElementById('field-text').focus()");
  await desk.cmd("Input.insertText", { text: "bar-check" });
  await desk.waitText("bar-check", 5000);
  const deskTyped = await desk.fieldState();
  await desk.screenshot("6f-field-always-bar.png");
  ok("mr.text_field=always restores visible 52 px #field bar with 16 px font and Send disabled until non-empty",
    deskAlways.visible && !deskAlways.overlay && Math.abs(deskAlways.height - 52) < 0.5 &&
    deskAlways.ta?.fontSize === "16px" && deskAlways.send?.text === "Send" &&
    deskAlways.send?.visible === true && deskAlways.send?.disabled === true &&
    deskTyped.send?.disabled === false && fits(deskAlwaysG),
    `${sizeNote(deskAlwaysG)}, h=${deskAlways.height}px, emptyDisabled=${deskAlways.send?.disabled}, typedDisabled=${deskTyped.send?.disabled}`);
  // Restored S4 case: clicking timeline blurs Composer, then clicking #field-text directly
  // focuses it and activates Composer again.
  await desk.click(deskAlwaysG.term.left + deskAlwaysG.columns * 0.6 * deskAlwaysG.cellW,
    deskAlwaysG.term.top + deskAlwaysG.rows * 0.4 * deskAlwaysG.cellH);
  await sleep(80);
  const deskBlurred = await desk.fieldState();
  const fieldTextPt = await desk.eval(`(() => {
    const r = document.getElementById('field-text').getBoundingClientRect();
    return [r.left + r.width / 2, r.top + r.height / 2];
  })()`);
  await desk.click(fieldTextPt[0], fieldTextPt[1]);
  await sleep(80);
  const deskDirect = await desk.fieldState();
  const deskDirectCur = await desk.gridCursor();
  ok("tapping #field-text directly (mr.text_field=always) focuses it and activates Composer",
    deskBlurred.activeId !== "field-text" && deskDirect.activeId === "field-text" && deskDirectCur?.count === 1,
    `blurred=${deskBlurred.activeId || "-"}, direct=${deskDirect.activeId || "-"}, cur=${deskDirectCur?.count}`);
  await desk.close();

  // M1: phone with mr.keybar=never falls back to visible 52 px Bar with Send button so
  // Send stays reachable while soft-keyboard Enter inserts line breaks.
  const noKbPhone = await Page.open("field-phone-nokb", null, 390, 844);
  await noKbPhone.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await noKbPhone.size(390, 844, true);
  await noKbPhone.navigate(pageUrl);
  await noKbPhone.eval("localStorage.setItem('mr.keybar', 'never')");
  await noKbPhone.navigate(demoUrl);
  await noKbPhone.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on phone with mr.keybar=never");
  const noKbG = await noKbPhone.waitGeometry((x) => x.rows > 20 && x.field !== null && !x.field.overlay && fits(x));
  const noKbState = await noKbPhone.fieldState();
  const noKbBar = await noKbPhone.keybarState();
  const noKbTaPt = await noKbPhone.eval(`(() => {
    const r = document.getElementById('field-text').getBoundingClientRect();
    return [r.left + r.width / 2, r.top + r.height / 2];
  })()`);
  await noKbPhone.tap(noKbTaPt[0], noKbTaPt[1], 30);
  await noKbPhone.cmd("Input.insertText", { text: "nokb-send" });
  await noKbPhone.waitText("nokb-send", 5000);
  await noKbPhone.pressSend(31);
  await sleep(120);
  const noKbAfter = await noKbPhone.fieldState();
  ok("phone with mr.keybar=never falls back to visible #field bar with working Send button",
    !noKbBar.visible && noKbState.visible && !noKbState.overlay &&
    Math.abs(noKbState.height - 52) < 0.5 && noKbState.send?.visible === true &&
    noKbAfter.ta?.value === "" && fits(noKbG),
    `kbVisible=${noKbBar.visible}, overlay=${noKbState.overlay}, h=${noKbState.height}px, afterLen=${noKbAfter.ta?.value?.length}`);
  await noKbPhone.close();

  // Phone coarse pointer: invisible overlay #field over focused text cells, engine-drawn
  // key bar directly above "3 Message", composition text live in grid, key bar Send submits
  // while keeping focus, paste works via native overlay AND composer context menu.
  const phone = await Page.open("field-phone", null, 390, 844);
  await phone.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await phone.size(390, 844, true);
  await phone.navigate(demoUrl);
  await phone.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on phone");
  const g = await phone.waitGeometry((x) => x.rows > 25 && fits(x));
  const initial = await phone.fieldState();
  const initialKb = await phone.keybarState();
  const initialSb = await phone.sendBlockState();
  ok("phone uses invisible overlay #field (opacity 1, 16 px, no unsolicited focus), 3-row key bar (☰ left .. Pst right) with inert margins, and muted 6x3 Send block",
    initial.visible && initial.overlay && initial.opacity === "1" && initial.pointerEvents === "none" &&
    initial.ta?.fontSize === "16px" && initial.ta?.enterHint === "enter" &&
    initial.activeId !== "field-text" && initial.send?.visible === false &&
    initialKb.visible && initialKb.aboveComposer && initialKb.submit === null &&
    initialKb.heightRows === 3 && initialKb.heightPx >= 48 &&
    initialKb.topMarginBlank && initialKb.botMarginBlank &&
    initialKb.cols.palette < initialKb.cols.esc && initialKb.cols.right < initialKb.cols.paste &&
    initialSb.visible && initialSb.widthCells === 6 && initialSb.heightRows === 3 &&
    initialSb.heightPx >= 48 && initialSb.enabled === false,
    `active=${initial.activeId || "-"}, opacity=${initial.opacity}, pe=${initial.pointerEvents}, kb=${initialKb.heightRows}r/${Math.round(initialKb.heightPx)}px, sendBlock=${initialSb.widthCells}x${initialSb.heightRows}/${Math.round(initialSb.heightPx || 0)}px/${initialSb.enabled}`);

  // Tapping the inert margin rows above and below the key bar does nothing and keeps focus unchanged.
  const textBeforeMarginTap = await phone.text();
  if (initialKb.topMarginPt && initialKb.botMarginPt) {
    await phone.tap(initialKb.topMarginPt[0], initialKb.topMarginPt[1], 7);
    await sleep(60);
    await phone.tap(initialKb.botMarginPt[0], initialKb.botMarginPt[1], 8);
    await sleep(60);
  }
  const afterMarginTapField = await phone.fieldState();
  const textAfterMarginTap = await phone.text();
  ok("phone key bar 3.2b: tapping top and bottom inert margin rows does nothing and does not focus field",
    !!initialKb.topMarginPt && !!initialKb.botMarginPt &&
    afterMarginTapField.activeId !== "field-text" && textAfterMarginTap === textBeforeMarginTap,
    `active=${afterMarginTapField.activeId || "-"}, unchanged=${textAfterMarginTap === textBeforeMarginTap}`);

  // Tapping the empty (disabled) Send block does nothing and keeps focus unchanged.
  const textBeforeEmptyTap = await phone.text();
  await phone.pressSendBlock(9);
  await sleep(100);
  const afterEmptyTapField = await phone.fieldState();
  const textAfterEmptyTap = await phone.text();
  ok("phone Send block (Task 146): tapping when draft is empty does nothing and does not focus field",
    afterEmptyTapField.activeId !== "field-text" && textAfterEmptyTap === textBeforeEmptyTap,
    `active=${afterEmptyTapField.activeId || "-"}, unchanged=${textAfterEmptyTap === textBeforeEmptyTap}`);

  // Tap directly on the "3 Message" box in #term: focuses invisible #field-text synchronously,
  // enables pointer-events on overlay, and positions overlay directly over "3 Message" cells.
  const composerTitle = await phone.find("3 Message");
  const composerX = g.term.left + (g.columns * 0.5) * g.cellW;
  const composerY = composerTitle ? composerTitle[1] + g.cellH : g.term.top + (g.rows - 2.5) * g.cellH;
  await phone.tap(composerX, composerY, 10);
  await sleep(100);
  const afterTap = await phone.fieldState();
  const overComposer = afterTap.rect !== null && composerTitle !== null &&
    Math.abs(afterTap.rect.top - (composerTitle[1] + g.cellH / 2)) < g.cellH * 1.2 &&
    afterTap.rect.width >= g.cellW * 10;
  ok("touch tap on 3 Message synchronously focuses invisible #field-text positioned over the composer cells",
    afterTap.activeId === "field-text" && afterTap.overlayFocused === true &&
    afterTap.pointerEvents === "auto" && overComposer &&
    afterTap.mountedCount === 1 && afterTap.line === null && afterTap.sec === null && afterTap.passwordCount === 0,
    `active=${afterTap.activeId || "-"}, pe=${afterTap.pointerEvents}, rect=${JSON.stringify(afterTap.rect)}, mounted=${afterTap.mountedCount}, pw=${afterTap.passwordCount}`);

  // Type plain text via CDP Input.insertText, verify IME composition shows LIVE in grid
  // while composing, then commit and verify Send lights up and grid cursor shows.
  await phone.cmd("Input.insertText", { text: "hello " });
  await phone.cmd("Input.imeSetComposition", { text: "nihao", selectionStart: 5, selectionEnd: 5 });
  const composingInGrid = await phone.waitText("hello nihao", 3000);
  await phone.cmd("Input.insertText", { text: "你好" });
  const typedReachedEngine = await phone.waitFor((t) => /hello\s+你\s*好/.test(t), "hello 你好 in composer", 5000);
  const duringDraft = await phone.fieldState();
  const draftKb = await phone.keybarState();
  const draftSb = await phone.sendBlockState();
  const draftCur = await phone.gridCursor();
  ok("insertText and live IME composition show in the grid, with cursor and enabled phone Send block",
    composingInGrid && typedReachedEngine && duringDraft.ta?.value === "hello 你好" &&
    duringDraft.activeId === "field-text" && draftKb.submit === null &&
    (draftKb.paste?.label === "Pst" || draftKb.paste?.label === "Paste") &&
    draftSb.visible && draftSb.enabled === true && draftCur?.count === 1,
    `composing=${composingInGrid}, value=${JSON.stringify(duringDraft.ta?.value)}, sendEnabled=${draftSb.enabled}, paste=${draftKb.paste?.label}, cur=${draftCur?.count}`);
  await phone.screenshot("6e-field-phone.png");

  // Record pointerdown preventDefault on #term when tapping the phone Send block.
  await phone.eval(`(() => {
    window.__termDown = [];
    document.getElementById('term').addEventListener('pointerdown', (e) => {
      window.__termDown.push(e.defaultPrevented);
    });
    return true;
  })()`);

  // Tapping the phone Send block submits the message, clears #field-text, keeps keyboard open,
  // and dims the Send block again.
  await phone.pressSendBlock(11);
  await sleep(150);
  const afterSendOpen = await phone.fieldState();
  const afterSendSb = await phone.sendBlockState();
  const sendPrevented = await phone.eval("window.__termDown.at(-1) === true");
  const sentInTimeline = (await phone.text()).split("3 Message")[0].includes("hello");
  ok("phone Send block pointerdown preventDefault sends message, clears field, keeps keyboard open, dims block",
    sendPrevented && sentInTimeline && afterSendOpen.activeId === "field-text" && afterSendOpen.ta?.value === "" &&
    afterSendSb.visible && afterSendSb.enabled === false,
    `prevented=${sendPrevented}, sent=${sentInTimeline}, active=${afterSendOpen.activeId}, sendEnabled=${afterSendSb.enabled}`);

  // Soft-keyboard Enter in Composer inserts a line break instead of sending; grid key bar
  // arrows move .mr-cursor without blurring #field-text; grid Send submits the multi-line draft.
  await phone.cmd("Input.insertText", { text: "line-one" });
  await phone.waitText("line-one", 5000);
  const softEnter = await phone.eval(`(() => {
    const ta = document.getElementById('field-text');
    const kd = new KeyboardEvent('keydown', { key: 'Enter', code: '', keyCode: 13, cancelable: true, bubbles: true });
    ta.dispatchEvent(kd);
    const bi = new InputEvent('beforeinput', { inputType: 'insertLineBreak', cancelable: true, bubbles: true });
    ta.dispatchEvent(bi);
    return { kdPrevented: kd.defaultPrevented, biPrevented: bi.defaultPrevented };
  })()`);
  await phone.cmd("Input.insertText", { text: "\nline-two" });
  const hasTwoLines = await phone.waitFor((t) => t.includes("line-one") && t.includes("line-two"), "multi-line draft in composer", 5000);
  const multiDraft = await phone.fieldState();
  await sleep(80);
  const pCur0 = await phone.gridCursor();
  await phone.pressBar("left", 19);
  await sleep(80);
  const pCurL = await phone.gridCursor();
  const focusAfterArrow = (await phone.fieldState()).activeId;
  await phone.pressBar("right", 20);
  await sleep(80);
  const pCurR = await phone.gridCursor();
  ok("phone composer: soft-keyboard Enter breaks line, grid keybar arrows move cursor and keep focus",
    softEnter.kdPrevented === false && softEnter.biPrevented === false &&
    hasTwoLines && multiDraft.ta?.value === "line-one\nline-two" &&
    focusAfterArrow === "field-text" &&
    pCur0?.count === 1 && pCurL?.count === 1 && pCurR?.count === 1 &&
    pCurL.x === pCur0.x - 1 && pCurR.x === pCur0.x,
    `kdPrev=${softEnter.kdPrevented}, biPrev=${softEnter.biPrevented}, focus=${focusAfterArrow}, cur=(${pCur0?.x}->${pCurL?.x}->${pCurR?.x})`);
  await phone.pressSendBlock(21);
  await sleep(150);

  // Task 142 Item 1: Android Gboard exact events on coarse pointer:
  // Letters arrive as keydown Unidentified / code "" / keyCode 229 + insertText;
  // Enter arrives as keydown Enter / code "Enter" / keyCode 13 (isComposing false).
  // Before any hardware letter is seen, Gboard's Enter MUST insert a new line (two lines
  // in composer, nothing sent).
  const sendGboardText = async (str) => {
    for (const ch of str) {
      await phone.cmd("Input.dispatchKeyEvent", {
        type: "rawKeyDown",
        key: "Unidentified",
        code: "",
        windowsVirtualKeyCode: 229,
        nativeVirtualKeyCode: 229,
      });
      await phone.cmd("Input.insertText", { text: ch });
      await phone.cmd("Input.dispatchKeyEvent", {
        type: "keyUp",
        key: "Unidentified",
        code: "",
        windowsVirtualKeyCode: 229,
        nativeVirtualKeyCode: 229,
      });
    }
  };
  await sendGboardText("gboard1");
  await phone.waitText("gboard1", 5000);
  await phone.cmd("Input.dispatchKeyEvent", {
    type: "keyDown",
    key: "Enter",
    code: "Enter",
    windowsVirtualKeyCode: 13,
    nativeVirtualKeyCode: 13,
    text: "\r",
    unmodifiedText: "\r",
  });
  await phone.cmd("Input.dispatchKeyEvent", {
    type: "keyUp",
    key: "Enter",
    code: "Enter",
    windowsVirtualKeyCode: 13,
    nativeVirtualKeyCode: 13,
  });
  await sendGboardText("gboard2");
  await sleep(150);
  const gboardField = await phone.fieldState();
  const gboardText = await phone.text();
  const gboardInTimeline = gboardText.split("3 Message")[0].includes("gboard1");
  ok("phone composer (Task 142): Gboard Unidentified/229 letters + Enter (code=Enter, keyCode=13) inserts new line and sends nothing",
    gboardField.ta?.value === "gboard1\ngboard2" &&
    gboardText.includes("gboard1") && gboardText.includes("gboard2") &&
    !gboardInTimeline && gboardField.activeId === "field-text",
    `val=${JSON.stringify(gboardField.ta?.value)}, sent=${gboardInTimeline}, active=${gboardField.activeId}`);
  await phone.pressSendBlock(21);
  await sleep(150);

  // Task 142 Item 1: Once a physical hardware printable key (length 1, keyCode != 229) is
  // seen on the field, hardware Enter (code=Enter) in Composer sends immediately.
  await phone.type("hw-enter-msg");
  await phone.waitText("hw-enter-msg", 5000);
  await phone.key("Enter", "Enter", 13);
  await sleep(150);
  const afterHwEnter = await phone.fieldState();
  const hwSent = (await phone.text()).split("3 Message")[0].includes("hw-enter-msg");
  ok("phone composer (Task 142): hardware printable letter followed by Enter (code=Enter) sends and clears field",
    afterHwEnter.ta?.value === "" && afterHwEnter.activeId === "field-text" && hwSent,
    `len=${afterHwEnter.ta?.value?.length}, active=${afterHwEnter.activeId}, sent=${hwSent}`);

  // L1: focused overlay <textarea> keeps computed font-size >= 16px against iOS zoom while
  // matching grid cell advance and line height so a tap on line 2+ lands on the exact same
  // character as the engine's own click mapping.
  await phone.cmd("Input.insertText", { text: "abcdefghijkl\n0123456789xy" });
  await phone.waitText("0123456789xy", 5000);
  await sleep(100);
  const line2Cell = await phone.eval(`(() => {
    const g = ${GRID}; if (!g) return null;
    for (const row of g.children) {
      const cells = [...row.children];
      const line = cells.map(s => s.textContent || ' ').join('');
      const idx = line.indexOf('0123456789xy');
      if (idx >= 0) {
        const r = cells[idx + 5].getBoundingClientRect(); // '5' -> byte offset 13 + 5 = 18
        return { x: r.left + r.width * 0.2, y: r.top + r.height * 0.5 };
      }
    }
    return null;
  })()`);
  let overlaySel = -1;
  let engineSel = -1;
  const overlayFont = (await phone.fieldState()).ta?.fontSize;
  if (line2Cell) {
    // 1. Tap on line 2 while #field-text is focused (pointer-events: auto -> native textarea hit-test).
    await phone.tap(line2Cell.x, line2Cell.y, 31);
    await sleep(100);
    overlaySel = await phone.eval("document.getElementById('field-text').selectionStart");
    // 2. Blur by tapping timeline (pointer-events: none), then tap exact same cell on #term
    //    so the engine's own click mapping places the cursor and syncs #field-text.
    await phone.tap(g.term.left + g.columns * 0.5 * g.cellW, g.term.top + g.rows * 0.3 * g.cellH, 32);
    await sleep(100);
    await phone.tap(line2Cell.x, line2Cell.y, 33);
    await sleep(100);
    engineSel = await phone.eval("document.getElementById('field-text').selectionStart");
  }
  ok("focused overlay tap on line 2+ lands on same character as engine click mapping (font-size 16px)",
    overlayFont === "16px" && overlaySel === 18 && engineSel === 18,
    `font=${overlayFont}, overlayCaret=${overlaySel}, engineCaret=${engineSel}`);
  await phone.eval("document.getElementById('field-text').select(); true");
  await phone.key("Backspace", "Backspace", 8);
  await phone.waitGone("0123456789xy", 5000);

  // L6: a touch swipe starting on a grid key-bar cell (e.g. ↑) stays a swipe and does NOT
  // press ↑ (which on an empty focused composer would jump focus to Timeline and blur #field-text).
  const kbBeforeSwipe = await phone.keybarState();
  const upPt = kbBeforeSwipe.keys.up;
  const textBeforeKbSwipe = await phone.text();
  if (upPt) {
    await phone.swipe(upPt[0], upPt[1], Math.max(g.term.top + 40, upPt[1] - g.cellH * 8), 10, 34);
    await sleep(100);
  }
  const activeAfterKbSwipe = (await phone.fieldState()).activeId;
  const scrolledOrKeptFocus = activeAfterKbSwipe === "field-text";
  ok("touch swipe starting on grid key-bar ↑ stays a swipe and does not fire ↑",
    !!upPt && scrolledOrKeptFocus && (await phone.text()) !== undefined,
    `active=${activeAfterKbSwipe || "-"}, changed=${(await phone.text()) !== textBeforeKbSwipe}`);

  // S1: real ClipboardEvent("paste", { clipboardData }) through focused overlay #field-text
  // is left to the native field (defaultPrevented === false), and a real Chromium paste command
  // delivers clipboard text into the engine composer. (The OS Paste callout UI itself is not
  // testable headless.)
  const syntheticPaste = await phone.eval(`(() => {
    const ta = document.getElementById('field-text');
    ta.focus();
    const dt = new DataTransfer();
    dt.setData('text/plain', 'native-overlay-paste');
    const ev = new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true });
    ta.dispatchEvent(ev);
    return { defaultPrevented: ev.defaultPrevented };
  })()`);
  // Seed the browser clipboard cleanly via native Ctrl-C inside #field-text (where Ctrl-C is
  // FieldKeyAction::Native), clear #field-text, then paste via CDP native paste command so
  // Chromium fires a real trusted ClipboardEvent("paste") + native input into the engine.
  await phone.cmd("Input.insertText", { text: "native-overlay-paste" });
  await phone.waitText("native-overlay-paste", 5000);
  await phone.eval("document.getElementById('field-text').select(); true");
  await phone.cmd("Input.dispatchKeyEvent", {
    type: "rawKeyDown", key: "c", code: "KeyC", windowsVirtualKeyCode: 67, modifiers: 2, commands: ["copy"],
  });
  await phone.cmd("Input.dispatchKeyEvent", { type: "keyUp", key: "c", code: "KeyC", windowsVirtualKeyCode: 67, modifiers: 2 });
  await phone.key("Backspace", "Backspace", 8);
  await phone.waitGone("native-overlay-paste", 5000);
  await phone.eval(`(() => {
    const ta = document.getElementById('field-text');
    ta.focus();
    window.__nativePasteEvents = 0;
    ta.addEventListener('paste', (e) => {
      if (e.clipboardData?.getData('text/plain') === 'native-overlay-paste' && !e.defaultPrevented) {
        window.__nativePasteEvents++;
      }
    }, { once: true });
    return true;
  })()`);
  await phone.cmd("Input.dispatchKeyEvent", {
    type: "rawKeyDown", key: "v", code: "KeyV", windowsVirtualKeyCode: 86, modifiers: 2, commands: ["paste"],
  });
  await phone.cmd("Input.dispatchKeyEvent", { type: "keyUp", key: "v", code: "KeyV", windowsVirtualKeyCode: 86, modifiers: 2 });
  const nativeOverlayPasted = await phone.waitText("native-overlay-paste", 5000);
  const nativePasteCount = await phone.eval("window.__nativePasteEvents");
  await phone.eval("document.getElementById('field-text').select(); true");
  await phone.key("Backspace", "Backspace", 8);
  await phone.waitGone("native-overlay-paste", 5000);

  // Key-bar Ctrl latch joined with soft-keyboard beforeinput("P") -> opens Command palette,
  // moves key bar directly above status line with "Run" enabled, clears Ctrl latch.
  await phone.pressBar("ctrl", 12);
  await sleep(60);
  const latchBefore = await phone.keybarState();
  const latchPrevented = await phone.eval(`(() => {
    const ta = document.getElementById('field-text');
    const ev = new InputEvent('beforeinput', { inputType: 'insertText', data: 'P', cancelable: true, bubbles: true });
    ta.dispatchEvent(ev);
    return ev.defaultPrevented;
  })()`);
  const paletteOpened = await phone.waitText("Command palette", 5000);
  await sleep(60);
  const paletteField = await phone.fieldState();
  const paletteCur = await phone.gridCursor();
  const paletteKb = await phone.keybarState();
  // S3: overlay rect over Command palette query cells matches exact focused cells.
  const paletteCells = await phone.eval(`(() => {
    const g = ${GRID}; if (!g) return null;
    for (const row of g.children) {
      const cells = [...row.children];
      const line = cells.map(s => s.textContent || ' ').join('');
      const q = line.indexOf('⌕');
      if (q >= 0) {
        const rBorder = line.indexOf('│', q);
        if (rBorder > q + 3) {
          const tl = cells[q + 2].getBoundingClientRect();
          const br = cells[rBorder - 2].getBoundingClientRect();
          return { left: tl.left, top: tl.top, right: br.right, bottom: br.bottom };
        }
      }
    }
    return null;
  })()`);
  const paletteRectErr = !paletteField.rect || !paletteCells ? 999 : Math.max(
    Math.abs(paletteField.rect.left - paletteCells.left),
    Math.abs(paletteField.rect.top - paletteCells.top),
    Math.abs(paletteField.rect.right - paletteCells.right),
    Math.abs(paletteField.rect.bottom - paletteCells.bottom),
  );
  // Unmatched palette query: Enter / insertLineBreak does nothing and stays in palette.
  await phone.cmd("Input.insertText", { text: "zzzz-none" });
  await sleep(80);
  await phone.eval(`(() => {
    const line = document.getElementById('field-line');
    line.dispatchEvent(new InputEvent('beforeinput', { inputType: 'insertLineBreak', cancelable: true, bubbles: true }));
    return true;
  })()`);
  await sleep(80);
  const stillInPalette = (await phone.text()).includes("Command palette");
  // Clear back to "help" -> beforeinput(insertLineBreak) runs Help.
  await phone.eval(`(() => {
    const line = document.getElementById('field-line');
    line.value = 'help';
    line.setSelectionRange(4, 4);
    line.dispatchEvent(new Event('input', { bubbles: true }));
    return true;
  })()`);
  await sleep(80);
  const lineBreakPrevented = await phone.eval(`(() => {
    const line = document.getElementById('field-line');
    const ev = new InputEvent('beforeinput', { inputType: 'insertLineBreak', cancelable: true, bubbles: true });
    line.dispatchEvent(ev);
    return ev.defaultPrevented;
  })()`);
  const helpFromPalette = await phone.waitText("This help", 5000);
  await sleep(60);
  const helpKb = await phone.keybarState();
  ok("beforeinput joins grid Ctrl latch: opens palette keeping key bar above 3 Message (overlay aligned), unmatched Enter stays in palette, Enter runs Help",
    latchBefore.ctrl?.state === "latched" && latchPrevented === true && paletteOpened &&
    paletteRectErr < 1.5 &&
    paletteField.activeId === "field-line" &&
    paletteField.mountedCount === 1 && paletteField.ta === null && paletteField.sec === null &&
    paletteField.line?.type === "search" && paletteField.line?.inputMode === "search" &&
    paletteField.line?.placeholder === "Find a command" && paletteField.line?.enterHint === "go" &&
    paletteKb.aboveComposer && paletteKb.heightRows === 3 &&
    (paletteKb.paste?.label === "Pst" || paletteKb.paste?.label === "Paste") &&
    paletteKb.paste?.enabled === true && paletteKb.pasteGap >= 1 &&
    paletteCur?.count === 1 && paletteKb.ctrl?.state === "off" &&
    stillInPalette &&
    lineBreakPrevented === true && helpFromPalette &&
    helpKb.visible && helpKb.aboveComposer &&
    helpKb.paste?.label === paletteKb.paste?.label && helpKb.paste?.enabled === false && helpKb.paste?.dimmed === true &&
    helpKb.cols.esc === paletteKb.cols.esc,
    `palRow=${paletteKb.row}/${paletteKb.rows}, aboveComposer=${paletteKb.aboveComposer}/${helpKb.aboveComposer}, palRectErr=${paletteRectErr.toFixed(2)}px, helpPaste=${helpKb.paste?.label}/${helpKb.paste?.enabled}, escCols=${paletteKb.cols.esc}/${helpKb.cols.esc}`);
  await phone.pressBar("esc", 13);
  await phone.waitGone("This help", 5000);

  // Task 142 Item 2: at shrunk phone height (390x446, soft keyboard up) with Command
  // palette AND Create-room dialog open, the key bar stays directly above "3 Message"
  // and the composer box keeps its bottom border row directly above the status line.
  await phone.cmd("Emulation.setDeviceMetricsOverride", {
    width: 390, height: 446, deviceScaleFactor: 2, mobile: true,
  });
  await sleep(150);
  const checkPopupLayout390x446 = async () => {
    const kb = await phone.keybarState();
    const borderInfo = await phone.eval(`(() => {
      const g = ${GRID}; if (!g || g.children.length < 4) return null;
      const rows = [...g.children].map((r) => [...r.children].map((s) => s.textContent || " ").join(""));
      const msgRow = rows.findIndex((t) => t.includes("3 Message"));
      const botRow = rows[rows.length - 2] || "";
      return { rows: rows.length, msgRow, botRow, hasBottomBorder: botRow.includes("╰") && botRow.includes("╯") };
    })()`);
    return { kb, borderInfo };
  };
  await phone.pressBar("palette", 26);
  const palShrunkOpen = await phone.waitText("Command palette", 5000);
  await sleep(80);
  const palShrunk = await checkPopupLayout390x446();
  ok("shrunk phone (390x446) with Command palette: key bar stays above 3 Message and box keeps bottom border",
    palShrunkOpen && palShrunk.kb.visible && palShrunk.kb.aboveComposer &&
    palShrunk.borderInfo?.msgRow === palShrunk.kb.composerRow &&
    palShrunk.borderInfo?.hasBottomBorder === true,
    `kbRow=${palShrunk.kb.row}/${palShrunk.kb.rows}, msgRow=${palShrunk.borderInfo?.msgRow}, composerRow=${palShrunk.kb.composerRow}, bot=${JSON.stringify(palShrunk.borderInfo?.botRow)}`);
  // From the Command palette, open Create-room dialog ("Create a room…").
  await phone.eval(`(() => {
    const line = document.getElementById('field-line');
    line.value = 'create a room';
    line.setSelectionRange(line.value.length, line.value.length);
    line.dispatchEvent(new Event('input', { bubbles: true }));
    return true;
  })()`);
  await phone.waitText("Create a room…", 5000);
  await phone.key("Enter", "Enter", 13);
  const createOpen = await phone.waitText("Create a room", 5000);
  await sleep(80);
  const createShrunk = await checkPopupLayout390x446();
  ok("shrunk phone (390x446) with Create-room dialog: key bar stays above 3 Message and box keeps bottom border",
    createOpen && createShrunk.kb.visible && createShrunk.kb.aboveComposer &&
    createShrunk.borderInfo?.msgRow === createShrunk.kb.composerRow &&
    createShrunk.borderInfo?.hasBottomBorder === true,
    `kbRow=${createShrunk.kb.row}/${createShrunk.kb.rows}, msgRow=${createShrunk.borderInfo?.msgRow}, composerRow=${createShrunk.kb.composerRow}, bot=${JSON.stringify(createShrunk.borderInfo?.botRow)}`);
  await phone.pressBar("esc", 28);
  await phone.waitGone("Create a room", 5000);
  // Restore phone viewport height for the remaining checks.
  await phone.cmd("Emulation.setDeviceMetricsOverride", {
    width: 390, height: 844, deviceScaleFactor: 2, mobile: true,
  });
  await sleep(150);

  // No-composer view (narrow Rooms list): Alt + ← moves to Rooms list and places 3-row key bar
  // above the status line with 1-row top margin (with Pst/Paste on right for the room filter, no Submit).
  await phone.pressBar("alt", 23);
  await sleep(40);
  await phone.pressBar("left", 24);
  const inRooms = await phone.waitText("1 Rooms", 5000);
  await sleep(60);
  const roomsKb = await phone.keybarState();
  await phone.screenshot("6c-phone-rooms-keybar.png");
  ok("no-composer view (narrow Rooms list) places 3-row grid key bar above status line with top margin",
    inRooms && roomsKb.visible && roomsKb.aboveStatus && !roomsKb.aboveComposer &&
    roomsKb.heightRows === 3 && roomsKb.topMarginBlank &&
    (roomsKb.paste?.label === "Pst" || roomsKb.paste?.label === "Paste") && roomsKb.submit === null,
    `row=${roomsKb.row}/${roomsKb.rows}(${roomsKb.heightRows}r), paste=${roomsKb.paste?.label}`);
  // Return to chat by pressing Enter on the selected room.
  await phone.key("Enter", "Enter", 13);
  await phone.waitText("3 Message", 5000);

  // Tapping timeline blurs #field-text (overlay pointer-events -> none) and hides cursor;
  // tapping Send block while closed sends a pending draft AND keeps keyboard closed.
  const composerTitle2 = await phone.find("3 Message");
  if (composerTitle2) {
    await phone.tap(composerX, composerTitle2[1] + g.cellH, 13);
    await sleep(100);
    await phone.cmd("Input.insertText", { text: "send-from-timeline" });
    await phone.waitText("send-from-timeline", 5000);
  }
  const msgX = g.term.left + g.columns * 0.5 * g.cellW;
  const msgY = g.term.top + g.rows * 0.35 * g.cellH;
  await phone.tap(msgX, msgY, 14);
  await sleep(150);
  const afterTimelineTap = await phone.fieldState();
  const timelineCur = await phone.gridCursor();
  const timelineKb = await phone.keybarState();
  await phone.screenshot("6h-phone-timeline-dimmed-paste.png");
  // Task 149 item 3: tapping dimmed Paste on Timeline focus is completely inert (no toast, no paste).
  const textBeforeDimPaste = await phone.text();
  if (timelineKb.keys?.paste) {
    await phone.tap(timelineKb.keys.paste[0], timelineKb.keys.paste[1], 141);
    await sleep(120);
  }
  const textAfterDimPaste = await phone.text();
  ok("phone Timeline focus (Task 149): Paste is dimmed and inert at identical column while ☰..→ stay put",
    (timelineKb.paste?.label === "Pst" || timelineKb.paste?.label === "Paste") &&
    timelineKb.paste?.enabled === false && timelineKb.paste?.dimmed === true &&
    timelineKb.cols.esc === draftKb.cols.esc && timelineKb.cols.palette === draftKb.cols.palette &&
    textAfterDimPaste === textBeforeDimPaste &&
    !textAfterDimPaste.includes("Paste cancelled") && !textAfterDimPaste.includes("clipboard"),
    `paste=${timelineKb.paste?.label}/${timelineKb.paste?.enabled}/${timelineKb.paste?.dimmed}, escCol=${timelineKb.cols.esc}/${draftKb.cols.esc}, unchanged=${textAfterDimPaste === textBeforeDimPaste}`);
  await phone.pressSendBlock(15);
  await sleep(150);
  const afterSendClosed = await phone.fieldState();
  const sentFromTimeline = (await phone.text()).split("3 Message")[0].includes("send-from-timeline");
  ok("tapping timeline blurs overlay #field-text (pointer-events none) and tapping Send block sends while keeping keyboard closed",
    afterTimelineTap.activeId !== "field-text" && afterTimelineTap.pointerEvents === "none" &&
    timelineCur?.count === 0 && sentFromTimeline && afterSendClosed.activeId !== "field-text",
    `timeline=${afterTimelineTap.activeId || "-"}, pe=${afterTimelineTap.pointerEvents}, cur=${timelineCur?.count}, sent=${sentFromTimeline}`);

  // Phone Paste path 2: composer long-press menu offers "Paste" -> navigator.clipboard.readText()
  // inside live user activation (S2), plus Task 149 item 5 empty "" clipboard toast.
  await phone.eval(`(() => {
    window.__clipReads = 0;
    window.__clipReadActive = null;
    window.__clipQueue = ["", "menu-paste-phone"];
    const clip = {
      readText: () => {
        window.__clipReads++;
        window.__clipReadActive = navigator.userActivation?.isActive ?? false;
        return Promise.resolve(window.__clipQueue.shift() ?? "");
      },
      writeText: () => Promise.resolve(),
    };
    Object.defineProperty(navigator, "clipboard", { configurable: true, get: () => clip });
    return true;
  })()`);
  const compBorder = await phone.find("3 Message");
  if (compBorder) {
    await phone.tap(composerX, compBorder[1] + g.cellH, 25);
    await sleep(100);
  }
  await phone.pressBar("paste", 251);
  const emptyClipToast = await phone.waitText("The clipboard is empty", 5000);
  if (compBorder) {
    // Long-press the right half of the composer top border (clear of focused #field-text's
    // touch-adjustment radius) to open the composer context menu.
    await phone.longPress(compBorder[0] + g.cellW * 28, compBorder[1], 600, 26);
  }
  const hasPasteMenu = await phone.waitText("Paste", 5000);
  const pasteMenuPt = hasPasteMenu ? await phone.find("Paste") : null;
  if (pasteMenuPt) {
    await phone.tap(pasteMenuPt[0], pasteMenuPt[1], 27);
  }
  const menuPasted = await phone.waitText("menu-paste-phone", 5000);
  const clipReads = await phone.eval("window.__clipReads");
  const clipReadActive = await phone.eval("window.__clipReadActive");
  ok("phone Paste works via focused overlay (real paste event), empty clipboard toast, AND composer menu Paste inside userActivation",
    syntheticPaste.defaultPrevented === false && nativePasteCount === 1 && nativeOverlayPasted &&
    emptyClipToast && hasPasteMenu && menuPasted && clipReads === 2 && clipReadActive === true,
    `synPrev=${syntheticPaste.defaultPrevented}, nativePaste=${nativePasteCount}/${nativeOverlayPasted}, emptyToast=${emptyClipToast}, menu=${hasPasteMenu}, pasted=${menuPasted}, reads=${clipReads}, active=${clipReadActive}`);

  // Task 160 item 2 (touch): Alt tap toggles Off <-> Latched (never locks), touch
  // long-press (>= 450 ms) locks with toast "Alt is locked: tap Alt to release" and
  // distinct inverted+underlined style, and a tap releases it.
  await phone.pressBar("alt", 271);
  await sleep(60);
  const phoneAltTap1 = await phone.keybarState();
  await phone.pressBar("alt", 272);
  await sleep(60);
  const phoneAltTap2 = await phone.keybarState();
  await phone.holdBar("alt", 550, 273);
  await sleep(80);
  const phoneAltLocked = await phone.keybarState();
  const altLockToast = await phone.waitText("Alt is locked: tap Alt to release", 3000);
  await phone.pressBar("alt", 274);
  await sleep(60);
  const phoneAltReleased = await phone.keybarState();
  ok("phone touch Alt: tap toggles Off <-> Latched, long-press (>= 450 ms) locks with toast, tap releases",
    phoneAltTap1.alt?.state === "latched" && phoneAltTap2.alt?.state === "off" &&
    phoneAltLocked.alt?.state === "locked" && altLockToast &&
    phoneAltReleased.alt?.state === "off" &&
    phoneAltTap1.alt?.bg !== phoneAltLocked.alt?.bg,
    `${phoneAltTap1.alt?.state} -> ${phoneAltTap2.alt?.state} -> hold=${phoneAltLocked.alt?.state}(toast=${altLockToast}) -> ${phoneAltReleased.alt?.state}`);

  // Task 160 item 3: first-tap Paste survives Chrome's clipboard permission prompt:
  // (a) readText resolves after 1.5 s with blur, visibilitychange (hidden->visible), and
  //     focus in between -> lands once in the composer;
  // (b) Android Chrome NotAllowedError ("Document is not focused") while unfocused with
  //     clipboard-read permission granted -> retries once on focus and lands on first tap.
  await phone.pressSendBlock(2745); // sends prior draft and leaves composer empty & focused
  await sleep(100);
  if (compBorder) {
    await phone.tap(composerX, compBorder[1] + g.cellH, 275);
    await sleep(80);
  }
  await phone.eval(`(() => {
    window.__origHidden = Object.getOwnPropertyDescriptor(Document.prototype, 'hidden');
    window.__origVis = Object.getOwnPropertyDescriptor(Document.prototype, 'visibilityState');
    window.__origHasFocus = Document.prototype.hasFocus;
    window.__origPerm = navigator.permissions;
    let fakeHidden = false;
    let fakeFocused = true;
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => fakeHidden });
    Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => fakeHidden ? 'hidden' : 'visible' });
    document.hasFocus = () => fakeFocused;
    window.__promptReads = 0;
    const clip = {
      readText: () => {
        window.__promptReads++;
        return new Promise((resolve) => {
          setTimeout(() => {
            fakeFocused = false;
            document.getElementById('field-text')?.blur();
            window.dispatchEvent(new Event('blur'));
            fakeHidden = true;
            document.dispatchEvent(new Event('visibilitychange'));
          }, 250);
          setTimeout(() => {
            fakeHidden = false;
            fakeFocused = true;
            document.dispatchEvent(new Event('visibilitychange'));
            window.dispatchEvent(new Event('focus'));
          }, 800);
          setTimeout(() => resolve('delayed-prompt-paste-1'), 1500);
        });
      },
      writeText: () => Promise.resolve(),
    };
    Object.defineProperty(navigator, 'clipboard', { configurable: true, get: () => clip });
    return true;
  })()`);
  await phone.pressBar("paste", 276);
  const delayedLanded = await phone.waitText("delayed-prompt-paste-1", 5000);
  await sleep(150);
  const delayedVal = await phone.eval("document.getElementById('field-text')?.value ?? ''");
  const delayedReads = await phone.eval("window.__promptReads");
  const delayedCount = delayedVal.split("delayed-prompt-paste-1").length - 1;
  ok("phone Paste (delayed 1.5 s across blur + visibilitychange + focus): lands once on first tap",
    delayedLanded && delayedCount === 1 && delayedReads === 1,
    `landed=${delayedLanded}, count=${delayedCount}, reads=${delayedReads}`);

  // (b) NotAllowedError while blurred right after Allow -> retries once when focus returns.
  await phone.pressSendBlock(2765);
  await sleep(100);
  if (compBorder) {
    await phone.tap(composerX, compBorder[1] + g.cellH, 277);
    await sleep(80);
  }
  await phone.eval(`(() => {
    let fakeFocused = true;
    document.hasFocus = () => fakeFocused;
    window.__retryReads = 0;
    Object.defineProperty(navigator, 'permissions', {
      configurable: true,
      get: () => ({ query: () => Promise.resolve({ state: 'granted' }) }),
    });
    const clip = {
      readText: () => {
        window.__retryReads++;
        if (window.__retryReads === 1) {
          return new Promise((_, reject) => {
            setTimeout(() => {
              fakeFocused = false;
              window.dispatchEvent(new Event('blur'));
              reject(new DOMException('Document is not focused.', 'NotAllowedError'));
              setTimeout(() => {
                fakeFocused = true;
                window.dispatchEvent(new Event('focus'));
              }, 200);
            }, 100);
          });
        }
        return Promise.resolve('focus-retry-paste-2');
      },
      writeText: () => Promise.resolve(),
    };
    Object.defineProperty(navigator, 'clipboard', { configurable: true, get: () => clip });
    return true;
  })()`);
  await phone.pressBar("paste", 278);
  const retryLanded = await phone.waitText("focus-retry-paste-2", 5000);
  await sleep(150);
  const retryVal = await phone.eval("document.getElementById('field-text')?.value ?? ''");
  const retryReads = await phone.eval("window.__retryReads");
  const retryCount = retryVal.split("focus-retry-paste-2").length - 1;
  await phone.eval(`(() => {
    delete document.hidden;
    delete document.visibilityState;
    if (window.__origHasFocus) document.hasFocus = window.__origHasFocus;
    if (window.__origPerm) Object.defineProperty(navigator, 'permissions', { configurable: true, get: () => window.__origPerm });
    return true;
  })()`);
  ok("phone Paste (Android Chrome NotAllowedError while blurred after Allow): retries on focus and lands once on first tap",
    retryLanded && retryCount === 1 && retryReads === 2,
    `landed=${retryLanded}, count=${retryCount}, reads=${retryReads}`);

  // Task 183 Part 2: non-collapsed selection in focused overlay #field-text paints the
  // selected range in the grid with --mr-primary (Role::Pill non-bold), hides mr-cursor,
  // and clears highlight + restores mr-cursor when collapsed.
  await phone.pressSendBlock(279);
  await sleep(100);
  if (compBorder) {
    await phone.tap(composerX, compBorder[1] + g.cellH, 280);
    await sleep(100);
  }
  const selField = await phone.fieldState();
  await phone.cmd("Input.insertText", { text: "hello world here" });
  await phone.waitText("hello world here", 5000);
  await sleep(80);
  const selCurBefore = await phone.gridCursor();
  const selSb = await phone.sendBlockState();
  const readWordHighlight = () => phone.eval(`(() => {
    const g = ${GRID}; if (!g) return null;
    for (const row of g.children) {
      const cells = [...row.children];
      const line = cells.map((s) => s.textContent || ' ').join('');
      const idx = line.indexOf('hello world here');
      if (idx >= 0) {
        const bgs = (from, to) => cells.slice(idx + from, idx + to).map((c) => getComputedStyle(c).backgroundColor);
        return { idx, helloBgs: bgs(0, 6), worldBgs: bgs(6, 11), hereBgs: bgs(11, 16) };
      }
    }
    return null;
  })()`);
  await phone.eval(`(() => {
    const ta = document.getElementById('field-text');
    ta.focus();
    ta.setSelectionRange(6, 11);
    ta.dispatchEvent(new Event('select', { bubbles: true }));
    document.dispatchEvent(new Event('selectionchange'));
    return true;
  })()`);
  await sleep(100);
  const selCurHidden = await phone.gridCursor();
  const selPainted = await readWordHighlight();
  const primaryBg = selSb.bg;
  const worldHighlighted = !!selPainted && !!primaryBg &&
    selPainted.worldBgs.every((bg) => bg === primaryBg) &&
    selPainted.helloBgs.every((bg) => bg !== primaryBg) &&
    selPainted.hereBgs.every((bg) => bg !== primaryBg);
  // The key bar's Left goes to the start of the selected text (6), whatever the app's caret was (16).
  await phone.pressBar("left", 281);
  await sleep(80);
  const selCurAfterLeft = await phone.gridCursor();
  const leftToStart = selCurBefore?.count === 1 && selCurAfterLeft?.count === 1 &&
    selCurAfterLeft.y === selCurBefore.y && selCurAfterLeft.x === selCurBefore.x - 10;
  // Re-select range, then collapse to (11, 11) + selectionchange -> clears highlight and restores cursor.
  await phone.eval(`(() => {
    const ta = document.getElementById('field-text');
    ta.setSelectionRange(6, 11);
    ta.dispatchEvent(new Event('select', { bubbles: true }));
    document.dispatchEvent(new Event('selectionchange'));
    return true;
  })()`);
  await sleep(80);
  const rePainted = await readWordHighlight();
  const reCurHidden = await phone.gridCursor();
  await phone.eval(`(() => {
    const ta = document.getElementById('field-text');
    ta.setSelectionRange(11, 11);
    document.dispatchEvent(new Event('selectionchange'));
    return true;
  })()`);
  await sleep(100);
  const selCleared = await readWordHighlight();
  const selCurRestored = await phone.gridCursor();
  const highlightCleared = !!selCleared && !!primaryBg &&
    selCleared.worldBgs.every((bg) => bg !== primaryBg);
  ok("phone composer selection (Task 183 Part 2): opacity=1, range paints --mr-primary, hides mr-cursor, Left goes to its start, collapse clears highlight & restores cursor",
    selField.opacity === "1" && worldHighlighted && selCurHidden?.count === 0 && leftToStart &&
    reCurHidden?.count === 0 && rePainted?.worldBgs.every((bg) => bg === primaryBg) &&
    highlightCleared && selCurRestored?.count === 1 &&
    selCurRestored.x === selCleared.idx + 11,
    `opacity=${selField.opacity}, worldBg=${selPainted?.worldBgs?.[0]}/${primaryBg}, curHidden=${selCurHidden?.count}, left=${selCurBefore?.x}->${selCurAfterLeft?.x}, restored=${selCurRestored?.count}@${selCurRestored?.x}`);

  // Login screen on phone: key bar sits directly above status line with "Next"; overlay rect
  // matches Homeserver, Username, and Password cells (M3/S3); tapping Username focuses overlay;
  // tapping grid "Next" swaps to <input id="field-secret" type="password"> with "Log in" keeping
  // focus open; leaving Password immediately clears #field-secret.
  const loginFieldCells = (label) => phone.eval(`(() => {
    const g = ${GRID}; if (!g) return null;
    for (const row of g.children) {
      const cells = [...row.children];
      const line = cells.map(s => s.textContent || ' ').join('');
      const idx = line.indexOf(${JSON.stringify(label)});
      if (idx >= 0) {
        const rBorder = line.indexOf('│', idx);
        if (rBorder > idx + 14) {
          const tl = cells[idx + 13].getBoundingClientRect();
          const br = cells[rBorder - 2].getBoundingClientRect();
          return { left: tl.left, top: tl.top, right: br.right, bottom: br.bottom };
        }
      }
    }
    return null;
  })()`);
  const boxErr = (a, b) => !a || !b ? 999 : Math.max(
    Math.abs(a.left - b.left), Math.abs(a.top - b.top),
    Math.abs(a.right - b.right), Math.abs(a.bottom - b.bottom),
  );
  await phone.navigate(pageUrl);
  await phone.waitText("Log in to Matrix", 20000);
  await sleep(60);
  const loginKb = await phone.keybarState();
  const loginBoxBottom = await phone.eval(`(() => {
    const rows = [...document.querySelectorAll('#term_ratzilla_grid pre')].map((p) => p.textContent);
    const compTop = rows.findIndex((r) => r.includes('3 Message'));
    if (compTop < 0) return { compTop, hasBottomBorder: false };
    const bottom = rows.slice(compTop + 1, rows.length - 1).find((r) => r.includes('╰') && r.includes('╯'));
    return { compTop, hasBottomBorder: !!bottom };
  })()`);
  const onHome = await phone.fieldState();
  const homeErr = boxErr(onHome.rect, await loginFieldCells("Homeserver"));
  // Task 142 item 5: a 40-char Homeserver address at phone width scrolls horizontally to
  // keep the caret visible with a leading `…` marker and uses single-line overlay styling.
  const homePt = await phone.find("Homeserver");
  let longHome = { hasEllipsis: false, showsEnd: false, hasLineClass: false, row: "" };
  if (homePt) {
    await phone.tap(homePt[0] + g.cellW * 15, homePt[1], 16);
    await sleep(100);
    await phone.key("u", "KeyU", 85, 2); // Ctrl-U clears default "matrix.org"
    await sleep(60);
    await phone.cmd("Input.insertText", { text: "https://local-homeserver.example.org:443" });
    await sleep(120);
    longHome = await phone.eval(`(() => {
      const row = [...document.querySelectorAll('#term_ratzilla_grid pre')]
        .map((p) => p.textContent).find((r) => r.includes('Homeserver')) ?? '';
      const f = document.getElementById('field');
      return {
        row,
        hasEllipsis: row.includes('…'),
        showsEnd: row.includes('example.org:443'),
        hasLineClass: !!f?.classList.contains('mr-field-line'),
      };
    })()`);
  }
  ok("Login screen (phone): 40-char Homeserver scrolls with caret and shows leading ellipsis",
    longHome.hasEllipsis && longHome.showsEnd && longHome.hasLineClass,
    `row=${JSON.stringify(longHome.row)}, lineClass=${longHome.hasLineClass}`);

  // Task 144 item 2 & 8(b): focused `.mr-field-line` keeps `pointer-events: none` (and
  // `#field.mr-field-overlay` uses `opacity: 1` for full-opacity iOS edit callouts), so a tap
  // past the leading `…` goes through `#term` -> `LineEdit::place()` -> `setSelectionRange`
  // onto the exact tapped grapheme.
  const fullAddr = "https://local-homeserver.example.org:443";
  const tapSpec = await phone.eval(`(() => {
    const f = document.getElementById('field');
    const st = f ? getComputedStyle(f) : null;
    const rows = [...document.querySelectorAll('#term_ratzilla_grid pre')];
    const rowIdx = rows.findIndex((p) => p.textContent.includes('Homeserver') && p.textContent.includes('…'));
    if (rowIdx < 0) return { ok: false };
    const cells = [...rows[rowIdx].children];
    const line = cells.map((s) => s.textContent || ' ').join('');
    const ellCol = line.indexOf('…');
    const targetSub = 'example.org';
    const subCol = line.indexOf(targetSub, ellCol + 1);
    if (ellCol < 0 || subCol < 0) return { ok: false, line };
    // Tap the 'x' inside 'example.org' (subCol + 1).
    const tapCol = subCol + 1;
    const rect = cells[tapCol].getBoundingClientRect();
    return {
      ok: true,
      pointerEvents: st?.pointerEvents ?? '',
      opacity: st?.opacity ?? '',
      x: (rect.left + rect.right) / 2,
      y: (rect.top + rect.bottom) / 2,
      tapCol,
      ellCol,
    };
  })()`);
  let tappedCaret = -1;
  const expectedCaret = fullAddr.indexOf("example.org") + 1;
  if (tapSpec.ok) {
    await phone.tap(tapSpec.x, tapSpec.y, 26);
    await sleep(120);
    tappedCaret = await phone.eval("document.getElementById('field-line')?.selectionStart ?? -1");
  }
  ok("Login screen (phone): focused .mr-field-line keeps pointer-events:none, opacity 1, and tap past leading ellipsis lands on exact grapheme",
    tapSpec.ok && tapSpec.pointerEvents === "none" && Number(tapSpec.opacity) === 1 &&
    tappedCaret === expectedCaret,
    `pe=${tapSpec.pointerEvents}, op=${tapSpec.opacity}, caret=${tappedCaret}/${expectedCaret}`);

  const loginFieldPt = await phone.find("Username");
  if (loginFieldPt) {
    await phone.tap(loginFieldPt[0] + g.cellW * 10, loginFieldPt[1], 17);
    await sleep(100);
  }
  const onUser = await phone.fieldState();
  const userErr = boxErr(onUser.rect, await loginFieldCells("Username"));
  await phone.cmd("Input.insertText", { text: "alice" });
  await sleep(80);
  // Record focusin relatedTarget across Username (field-line) -> Password (field-secret)
  // to prove the new control is attached and focused before the old control is detached.
  const loginFocusStart = await phone.eval(`(() => {
    const startActive = document.activeElement?.id ?? null;
    const events = [];
    const onFocusIn = (e) => {
      events.push({
        target: e.target?.id ?? null,
        relatedTarget: e.relatedTarget?.id ?? null,
      });
    };
    window.__mrLoginFocusSwaps = { events, onFocusIn };
    document.addEventListener('focusin', onFocusIn);
    return startActive;
  })()`);
  // Soft-keyboard Enter (beforeinput insertLineBreak) advances from Username to Password.
  await phone.eval(`(() => {
    const line = document.getElementById('field-line');
    line.dispatchEvent(new InputEvent('beforeinput', { inputType: 'insertLineBreak', cancelable: true, bubbles: true }));
    return true;
  })()`);
  await sleep(120);
  const loginFocusSwaps = await phone.eval(`(() => {
    const state = window.__mrLoginFocusSwaps;
    delete window.__mrLoginFocusSwaps;
    if (state) document.removeEventListener('focusin', state.onFocusIn);
    return state ? state.events : [];
  })()`);
  const onPass = await phone.fieldState();
  const passErr = boxErr(onPass.rect, await loginFieldCells("Password"));
  const passKb = await phone.keybarState();
  // Task 144 item 8(a): Paste key on phone key bar reads clipboard inside the tap gesture
  // and pastes into the focused secret field (#field-secret).
  await send("Browser.grantPermissions", {
    permissions: ["clipboardReadWrite", "clipboardSanitizedWrite"],
    origin: new URL(pageUrl).origin,
    browserContextId: phone.browserContextId,
  });
  noted.secret("password", "pw-bar-paste-smoke");
  await phone.eval("navigator.clipboard.writeText('pw-bar-paste-smoke')");
  await phone.pressBar("paste", 27);
  await sleep(150);
  const passPasted = await phone.eval("document.getElementById('field-secret')?.value ?? ''");
  ok("Login screen (phone): key bar Paste key pastes clipboard text into Password secret field",
    (passKb.paste?.label === "Pst" || passKb.paste?.label === "Paste") && passPasted === "pw-bar-paste-smoke",
    `pasteKey=${passKb.paste?.label}, matched=${passPasted === "pw-bar-paste-smoke"}`);
  await phone.key("u", "KeyU", 85, 2); // Ctrl-U clears before existing typing check
  await sleep(80);
  const loginPasteBtn = await phone.find("Paste text");
  let loginPasteActive = "";
  let loginPasteVal = "";
  if (loginPasteBtn) {
    await phone.tap(loginPasteBtn[0], loginPasteBtn[1], 28);
    await sleep(150);
    loginPasteActive = await phone.eval("document.activeElement?.id ?? ''");
    loginPasteVal = await phone.eval("document.getElementById('field-secret')?.value ?? ''");
    await phone.key("u", "KeyU", 85, 2);
    await sleep(80);
  }
  ok("Login screen (phone): tapping \"Paste text\" fills Password and keeps #field-secret focused",
    !!loginPasteBtn && loginPasteActive === "field-secret" && loginPasteVal === "pw-bar-paste-smoke",
    `found=${!!loginPasteBtn}, active=${loginPasteActive}, matched=${loginPasteVal === "pw-bar-paste-smoke"}`);
  noted.secret("password", "pw-smoke-field-test");
  await phone.cmd("Input.insertText", { text: "pw-smoke-field-test" });
  await sleep(100);
  const passTyped = await phone.fieldState();
  await phone.screenshot("6f-field-password.png");
  // Keep a handle to the detached secret node to confirm it is wiped and neutralized on leave.
  await phone.eval("window.__mrSecRef = document.getElementById('field-secret'); true");
  // Leave Password via Shift-Tab -> #field-secret must be cleared, neutralized, and detached.
  await phone.key("Tab", "Tab", 9, 8);
  await sleep(120);
  const leftPass = await phone.fieldState();
  const secDetached = await phone.eval(`(() => {
    const s = window.__mrSecRef;
    delete window.__mrSecRef;
    return s ? {
      connected: s.isConnected,
      value: s.value,
      type: s.type,
      placeholder: s.getAttribute('placeholder'),
      ariaLabel: s.getAttribute('aria-label'),
      autocomplete: s.getAttribute('autocomplete'),
      disabled: s.disabled,
    } : null;
  })()`);
  ok("Login screen: key bar above composer, overlay aligned on Homeserver/Username/Password, Enter swaps to secret, leaving wipes & detaches it",
    loginKb.visible && loginKb.aboveComposer && loginBoxBottom.hasBottomBorder &&
    (loginKb.paste?.label === "Pst" || loginKb.paste?.label === "Paste") && loginKb.pasteGap >= 1 &&
    homeErr < 1.5 && userErr < 1.5 && passErr < 1.5 &&
    onHome.mountedCount === 1 && onHome.ta === null && onHome.sec === null && onHome.passwordCount === 0 &&
    onHome.line?.type === "text" && onHome.line?.inputMode === "url" && onHome.line?.enterHint === "next" &&
    onUser.activeId === "field-line" && onUser.overlay === true &&
    onUser.mountedCount === 1 && onUser.ta === null && onUser.sec === null && onUser.passwordCount === 0 &&
    onUser.line?.type === "text" && onUser.line?.autocomplete === "username" && onUser.line?.enterHint === "next" &&
    onPass.activeId === "field-secret" && onPass.mountedCount === 1 &&
    loginFocusStart === "field-line" &&
    loginFocusSwaps.length === 1 &&
    loginFocusSwaps[0].target === "field-secret" &&
    loginFocusSwaps[0].relatedTarget === "field-line" &&
    onPass.ta === null && onPass.line === null && !onPass.sec?.hidden &&
    onPass.sec?.type === "password" && onPass.sec?.autocomplete === "current-password" &&
    onPass.sec?.autocorrect === "off" && onPass.sec?.autocapitalize === "off" &&
    onPass.sec?.spellcheck === "false" && onPass.sec?.fontSize === "16px" &&
    onPass.sec?.data1pIgnore === false &&
    (passKb.paste?.label === "Pst" || passKb.paste?.label === "Paste") && passTyped.sec?.valueLen === 19 &&
    leftPass.sec === null && leftPass.passwordCount === 0 && leftPass.mountedCount === 1 &&
    leftPass.activeId === "field-line" &&
    !!secDetached && !secDetached.connected && secDetached.value === "" &&
    secDetached.type === "text" && secDetached.placeholder === null &&
    secDetached.ariaLabel === null && secDetached.autocomplete === "off" && secDetached.disabled === true,
    `loginRow=${loginKb.row}/${loginKb.rows}, compTop=${loginBoxBottom.compTop}, hasBottom=${loginBoxBottom.hasBottomBorder}, rectErr=(H:${homeErr.toFixed(1)},U:${userErr.toFixed(1)},P:${passErr.toFixed(1)}), home=${onHome.line?.type}/${onHome.line?.inputMode}, user=${onUser.activeId}/${onUser.line?.autocomplete}, pass=${onPass.activeId}/${onPass.sec?.autocomplete}, swap=${loginFocusStart}->${JSON.stringify(loginFocusSwaps)}, typedLen=${passTyped.sec?.valueLen}, left=${leftPass.activeId}/${leftPass.mountedCount}/pw=${leftPass.passwordCount}, secDetached=${JSON.stringify(secDetached)}`);
  await phone.close();

  // --- Candidate 4 (web3-ime): Safari post-compositionend Enter guard, 1-tick re-read &
  // cancellation, and hybrid pointerType modality ---
  const imePage = await Page.open("ime-desktop", null, 1280, 800);
  await imePage.navigate(pageUrl);
  await imePage.eval("localStorage.setItem('mr.text_field', 'always')");
  await imePage.navigate(demoUrl);
  await imePage.waitText("3 Message", 5000);
  await imePage.eval("document.getElementById('field-text').focus(); true");
  await sleep(100);

  // (a) Non-Safari (Chrome / Android Gboard order): compositionstart -> compositionend ->
  // immediate keydown("Enter", keyCode: 13, isComposing: false) within 5 ms MUST send
  // on the first Return (the 50 ms post-compositionend guard is scoped to desktop Safari).
  const chromeEnterPrevented = await imePage.eval(`(() => {
    const ta = document.getElementById('field-text');
    ta.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
    ta.value = 'chrome-ime-send';
    ta.dispatchEvent(new CompositionEvent('compositionend', { data: 'chrome-ime-send', bubbles: true }));
    const kd = new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', keyCode: 13, isComposing: false, cancelable: true, bubbles: true });
    ta.dispatchEvent(kd);
    return kd.defaultPrevented;
  })()`);
  await sleep(150);
  const chromeSent = (await imePage.text()).split("3 Message")[0].includes("chrome-ime-send");
  const chromeCleared = (await imePage.eval("document.getElementById('field-text').value")) === "";
  ok("IME (a): in Chromium (non-Safari), immediate Enter after compositionend sends on the first Return",
    chromeEnterPrevented && chromeSent && chromeCleared,
    `prevented=${chromeEnterPrevented}, sent=${chromeSent}, cleared=${chromeCleared}`);

  // (d) 1-tick re-read after compositionend picks up late DOM updates; Send, Esc, and room
  // change cancel the pending re-read so sent/discarded text is never resurrected.
  await imePage.eval(`(() => {
    const ta = document.getElementById('field-text');
    ta.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
    ta.value = 'late-base';
    ta.dispatchEvent(new CompositionEvent('compositionend', { data: 'late-base', bubbles: true }));
    ta.value = 'ime-late-漢字';
    return true;
  })()`);
  const latePickedUp = await imePage.waitFor((t) => /ime-late-漢\s*字/.test(t), "ime-late-漢字 in composer", 3000);
  await imePage.key("c", "KeyC", 67, 2); // Ctrl-C clears draft before testing cancellations
  await sleep(100);

  // Send cancels pending re-read: mutate ta.value right after compositionend (before
  // Submit) and verify Submit sends & clears it and the 1-tick re-read never brings it back.
  const sendDiag = await imePage.eval(`(() => {
    const ta = document.getElementById('field-text');
    const sendBtn = document.getElementById('field-send');
    ta.focus();
    ta.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
    ta.value = 'send-clean';
    ta.dispatchEvent(new CompositionEvent('compositionend', { data: 'send-clean', bubbles: true }));
    ta.value = 'send-clean-late';
    sendBtn.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 1, pointerType: 'mouse', button: 0, bubbles: true, cancelable: true }));
    return { valAfterSend: ta.value, active: document.activeElement?.id ?? '' };
  })()`);
  await sleep(150);
  const sendText = await imePage.text();
  const sendDelivered = sendText.split("3 Message")[0].includes("send-clean");
  const sendNotResurrected = !sendText.split("3 Message")[1]?.includes("send-clean") &&
    (await imePage.eval("document.getElementById('field-text').value")) === "";

  // Esc cancels pending re-read when closing Command Palette (target changes back to Composer).
  await imePage.key("p", "KeyP", 80, 2); // Ctrl-P opens Command palette
  const escPalOpen = await imePage.waitText("Command palette", 3000);
  await imePage.eval(`(() => {
    const line = document.getElementById('field-line');
    line.focus();
    line.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
    line.value = 'esc-cmd';
    line.dispatchEvent(new CompositionEvent('compositionend', { data: 'esc-cmd', bubbles: true }));
    line.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', keyCode: 27, cancelable: true, bubbles: true }));
    return true;
  })()`);
  const escClosed = await imePage.waitGone("Command palette", 3000);
  await sleep(150);
  const escGrid = await imePage.text();
  const escNotResurrected = escPalOpen && escClosed && !escGrid.includes("esc-cmd") &&
    (await imePage.eval("document.getElementById('field-text').value")) === "";

  // Room change (#rust -> #design) cancels pending re-read before the 1-tick async wakeup runs.
  const otherRoomPt = await imePage.find("design", 0, 35);
  const roomDiag = await imePage.eval(`(() => {
    const ta = document.getElementById('field-text');
    ta.focus();
    ta.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
    ta.value = 'room-draft';
    ta.dispatchEvent(new CompositionEvent('compositionend', { data: 'room-draft', bubbles: true }));
    const pt = ${JSON.stringify(otherRoomPt)};
    if (pt) {
      const term = document.getElementById('term');
      term.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 1, pointerType: 'mouse', button: 0, clientX: pt[0], clientY: pt[1], bubbles: true, cancelable: true }));
      term.dispatchEvent(new PointerEvent('pointerup', { pointerId: 1, pointerType: 'mouse', button: 0, clientX: pt[0], clientY: pt[1], bubbles: true, cancelable: true }));
    } else {
      ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', code: 'ArrowDown', keyCode: 40, altKey: true, cancelable: true, bubbles: true }));
    }
    return { valAfterRoom: ta.value, activeAfterRoom: document.activeElement?.id ?? '' };
  })()`);
  await sleep(150);
  const roomText = await imePage.text();
  const roomSwitched = roomText.split("\n")[0]?.includes("#design") ?? false;
  const roomNotResurrected = roomSwitched && !roomText.includes("room-draft") &&
    (await imePage.eval("document.getElementById('field-text').value")) === "";
  ok("IME (d): 1-tick post-compositionend re-read picks up late DOM value, and Send/Esc/room-change cancel it without resurrection",
    latePickedUp && sendDelivered && sendNotResurrected && escNotResurrected && roomNotResurrected,
    `late=${latePickedUp}, send=${sendDelivered}/${sendNotResurrected}(${JSON.stringify(sendDiag)}), esc=${escNotResurrected}, room=${roomSwitched}/${roomNotResurrected}(${JSON.stringify(roomDiag)})`);
  await imePage.close();

  // (b) Hybrid pointer modality on desktop (coarse === false, mr.text_field = auto):
  // synthetic touch pointerdown makes #field a phone's overlay, and mouse pointerdown a
  // computer's again, with the attributes of each.
  const hybrid = await Page.open("ime-hybrid", null, 1280, 800);
  await hybrid.navigate(demoUrl);
  await hybrid.waitText("3 Message", 5000);
  const hybridCoarse = await hybrid.eval("window.matchMedia('(pointer: coarse)').matches");
  const hybridBefore = await hybrid.fieldState();
  const compPt = await hybrid.find("3 Message");
  const geo = await hybrid.geometry();
  const tapX = compPt ? compPt[0] : geo.term.left + geo.columns * 0.5 * geo.cellW;
  const tapY = compPt ? compPt[1] + geo.cellH : geo.term.top + (geo.rows - 2.5) * geo.cellH;
  await hybrid.eval(`(() => {
    const term = document.getElementById('term');
    term.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 41, pointerType: 'touch', clientX: ${tapX}, clientY: ${tapY}, bubbles: true, cancelable: true }));
    term.dispatchEvent(new PointerEvent('pointerup', { pointerId: 41, pointerType: 'touch', clientX: ${tapX}, clientY: ${tapY}, bubbles: true, cancelable: true }));
    return true;
  })()`);
  await sleep(100);
  const hybridKind = () => hybrid.eval(`(() => {
    const ta = document.getElementById('field-text');
    return [document.getElementById('field').classList.contains('mr-field-desktop'),
      ta?.getAttribute('spellcheck'), ta?.getAttribute('data-gramm'), ta?.getAttribute('tabindex')].join(); })()`);
  const hybridTouch = await hybrid.fieldState();
  const hybridTouchKind = await hybridKind();
  await hybrid.eval(`(() => {
    const target = document.activeElement?.id === 'field-text'
      ? document.getElementById('field-text')
      : document.getElementById('term');
    target.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 42, pointerType: 'mouse', button: 0, clientX: ${tapX}, clientY: ${tapY}, bubbles: true, cancelable: true }));
    target.dispatchEvent(new PointerEvent('pointerup', { pointerId: 42, pointerType: 'mouse', button: 0, clientX: ${tapX}, clientY: ${tapY}, bubbles: true, cancelable: true }));
    return true;
  })()`);
  await sleep(100);
  const hybridMouse = await hybrid.fieldState();
  const hybridMouseKind = await hybridKind();
  ok("IME (b): hybrid pointerdown touch makes #field a phone's overlay on desktop and mouse a computer's again",
    hybridCoarse === false && hybridBefore.pointerEvents === "none" &&
    hybridTouch.overlay === true && hybridTouch.pointerEvents === "auto" && hybridTouch.activeId === "field-text" &&
    hybridTouchKind === "false,true,," &&
    hybridMouse.overlay === true && hybridMouse.pointerEvents === "none" && hybridMouse.activeId === "field-text" &&
    hybridMouseKind === "true,false,false,-1",
    `coarse=${hybridCoarse}, before=${hybridBefore.pointerEvents}, touch=${hybridTouch.pointerEvents}/${hybridTouch.activeId}/${hybridTouchKind}, mouse=${hybridMouse.pointerEvents}/${hybridMouse.activeId}/${hybridMouseKind}`);
  await hybrid.close();

  // Task 268: iOS WebKit gives the focus to a text control whose selection is set inside a
  // tap, which woke the keyboard's accessory bar (^ v ✓) with no keyboard under it.
  // Headless Chromium does not, so the page does it here: a setSelectionRange on
  // #field-text or #field-secret without the focus focuses the control first, and is
  // counted. Taps that leave the keyboard closed (the timeline, "‹ Rooms", a room) give
  // the field new values but set no such selection and leave no field control focused.
  const iosBar = await Page.open("field-ios-bar", null, 390, 844);
  try {
    await iosBar.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await iosBar.size(390, 844, true);
    await iosBar.navigate(demoUrl);
    await iosBar.waitText("‹ Rooms");
    const ig = await iosBar.waitGeometry((x) => x.rows > 25 && fits(x));
    await iosBar.eval(`(() => {
      window.__mrSel = { focused: 0, unfocused: 0 };
      for (const proto of [HTMLTextAreaElement.prototype, HTMLInputElement.prototype]) {
        const setSelectionRange = proto.setSelectionRange;
        proto.setSelectionRange = function (...args) {
          if (this.id === "field-text" || this.id === "field-line" || this.id === "field-secret") {
            if (document.activeElement === this) {
              window.__mrSel.focused++;
            } else {
              window.__mrSel.unfocused++;
              this.focus();
            }
          }
          return setSelectionRange.apply(this, args);
        };
      }
      return true;
    })()`);
    const noField = (f) => f.activeId !== "field-text" && f.activeId !== "field-line" && f.activeId !== "field-secret";
    const iTitle = await iosBar.find("3 Message");
    const iTapX = ig.term.left + ig.columns * 0.5 * ig.cellW;
    await iosBar.tap(iTapX, iTitle ? iTitle[1] + ig.cellH : ig.term.top + (ig.rows - 2.5) * ig.cellH, 31);
    await sleep(100);
    const iOpen = await iosBar.fieldState();
    await iosBar.cmd("Input.insertText", { text: "ios-bar-draft" });
    const iTyped = await iosBar.waitText("ios-bar-draft", 5000);
    // The timeline: the keyboard closes.
    await iosBar.tap(iTapX, ig.term.top + ig.rows * 0.35 * ig.cellH, 32);
    await sleep(150);
    const iTimeline = await iosBar.fieldState();
    // "‹ Rooms": the room filter becomes the field's target, a new (empty) value.
    const iChevron = await iosBar.findInRow("‹ Rooms", 0);
    if (iChevron) await iosBar.tap(iChevron[0], iChevron[1], 33);
    const iListed = await iosBar.waitText("1 Rooms", 5000);
    await sleep(150);
    const iList = await iosBar.fieldState();
    // Another room: its composer, without the draft.
    const iDesign = await iosBar.find("design");
    if (iDesign) await iosBar.tap(iDesign[0], iDesign[1], 34);
    const iInDesign = await iosBar.waitFor(
      (t) => t.split("\n").slice(0, 2).join("\n").includes("#design"), "#design opened", 5000);
    await sleep(300);
    const iRoom = await iosBar.fieldState();
    const iSel = JSON.parse((await iosBar.eval("JSON.stringify(window.__mrSel)")) || "null");
    ok("iOS accessory bar (Task 268): taps that keep the keyboard closed set no caret in an unfocused field and leave no field control focused",
      iOpen.activeId === "field-text" && iTyped && !!iSel && iSel.focused > 0 && iSel.unfocused === 0 &&
      noField(iTimeline) && !!iChevron && iListed && noField(iList) &&
      iList.line?.value === "" && iList.line?.type === "search" && iList.line?.inputMode === "search" &&
      iList.sec === null && iList.passwordCount === 0 &&
      !!iDesign && iInDesign && noField(iRoom),
      `open=${iOpen.activeId || "-"}, timeline=${iTimeline.activeId || "-"}, list=${iList.activeId || "-"}/${JSON.stringify(iList.line?.value)}/${iList.line?.type}, room=${iRoom.activeId || "-"}, sel=${JSON.stringify(iSel)}`);
  } finally {
    await iosBar.close();
  }
}
