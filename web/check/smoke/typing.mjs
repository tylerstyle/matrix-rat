// Typing: what Return does on a phone and what becomes of marked text there, dead keys and input
// methods on a computer, and a key that is held down.

import { ok, pageUrl, sleep, until } from "./driver/run.mjs";
import { demoUrl, fits, GRID, Page, sizeNote } from "./driver/page.mjs";
import { WINDOW_READ } from "./driver/login.mjs";
import { ask, needRoom } from "./driver/server.mjs";
import { need, throwaway } from "./driver/accounts.mjs";
import { enterOnATurnedPhone, keyboardOfATurnedIphone } from "./turned-phone.mjs";

// --- "Enter on phones", and typing on a phone of a OnePlus's size --------------------

export async function kb() {
  const kb = await Page.open("kb-phone", null, 390, 844);
  await kb.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await kb.size(390, 844, true);
  await kb.navigate(demoUrl);
  await kb.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on the keyboard phone");
  await kb.waitGeometry((x) => x.rows > 25 && fits(x));
  const tapComposer = async (id) => {
    const geo = await kb.geometry();
    const title = await kb.find("3 Message");
    if (!title) throw new Error("no message box to tap");
    await kb.tap(geo.term.left + geo.columns * 0.5 * geo.cellW, title[1] + geo.cellH, id);
    await sleep(120);
  };

  // "Enter on phones", flipped at run time through the command palette.
  const flipSetting = async (touchId, toast) => {
    await kb.pressBar("palette", touchId);
    await kb.waitText("Command palette", 5000);
    await kb.cmd("Input.insertText", { text: "enter on phones" });
    await kb.waitText("Enter on phones", 5000);
    await kb.key("Enter", "Enter", 13);
    return kb.waitText(toast, 5000);
  };
  const lineBreak = () => kb.eval(`(() => {
    const ta = document.getElementById('field-text');
    const ev = new InputEvent('beforeinput', { inputType: 'insertLineBreak', cancelable: true, bubbles: true });
    ta.dispatchEvent(ev);
    return ev.defaultPrevented;
  })()`);
  const clearField = async () => {
    await kb.eval("document.getElementById('field-text').select(); true");
    await kb.key("Backspace", "Backspace", 8);
    await sleep(100);
  };
  await tapComposer(61);
  const byDefault = await kb.fieldState();
  await kb.cmd("Input.insertText", { text: "ret-default" });
  await kb.waitText("ret-default", 5000);
  const defaultBreakPrevented = await lineBreak();
  const defaultKeyPrevented = await kb.eval(`(() => {
    const ta = document.getElementById('field-text');
    const ev = new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', keyCode: 13, cancelable: true, bubbles: true });
    ta.dispatchEvent(ev);
    return ev.defaultPrevented;
  })()`);
  const defaultValue = (await kb.fieldState()).ta?.value;
  await clearField();
  ok("Enter on phones, default new line: Return says \"enter\" and the soft keyboard's line break is left to the box",
    byDefault.ta?.enterHint === "enter" && defaultBreakPrevented === false && defaultKeyPrevented === false &&
    defaultValue === "ret-default",
    `hint=${byDefault.ta?.enterHint}, beforeinput=${defaultBreakPrevented}, keydown=${defaultKeyPrevented}`);

  const toastSend = await flipSetting(62, "Enter on phones: send");
  await tapComposer(63);
  const sendField = await kb.fieldState();
  const emptyPrevented = await lineBreak();
  const emptyValue = (await kb.fieldState()).ta?.value;
  await kb.cmd("Input.insertText", { text: "ret-beforeinput-send" });
  await kb.waitText("ret-beforeinput-send", 5000);
  const sendPrevented = await lineBreak();
  const sentByBeforeInput = await kb.waitFor((t) => t.split("3 Message")[0].includes("ret-beforeinput-send"), "message sent by Return", 5000);
  const afterBeforeInput = await kb.fieldState();
  await kb.cmd("Input.insertText", { text: "ret-keydown-send" });
  await kb.waitText("ret-keydown-send", 5000);
  const keydownPrevented = await kb.eval(`(() => {
    const ta = document.getElementById('field-text');
    const ev = new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', keyCode: 13, cancelable: true, bubbles: true });
    ta.dispatchEvent(ev);
    return ev.defaultPrevented;
  })()`);
  const sentByKeydown = await kb.waitFor((t) => t.split("3 Message")[0].includes("ret-keydown-send"), "message sent by keydown Return", 5000);
  const afterKeydown = await kb.fieldState();
  ok("Enter on phones, set to send at run time: enterkeyhint is \"send\", Return sends (beforeinput and keydown), an empty box stays empty, the keyboard stays",
    toastSend && sendField.ta?.enterHint === "send" &&
    emptyPrevented === true && emptyValue === "" &&
    sendPrevented === true && sentByBeforeInput && afterBeforeInput.ta?.value === "" && afterBeforeInput.activeId === "field-text" &&
    keydownPrevented === true && sentByKeydown && afterKeydown.ta?.value === "" && afterKeydown.activeId === "field-text",
    `hint=${sendField.ta?.enterHint}, empty=${emptyPrevented}/${JSON.stringify(emptyValue)}, beforeinput=${sendPrevented}/${sentByBeforeInput}, keydown=${keydownPrevented}/${sentByKeydown}, active=${afterKeydown.activeId}`);

  // A latched Alt goes with the Return: a line break, nothing sent.
  await kb.cmd("Input.insertText", { text: "ret-line1" });
  await kb.waitText("ret-line1", 5000);
  await kb.pressBar("alt", 64);
  await sleep(80);
  const altLatched = await kb.keybarState();
  const altPrevented = await lineBreak();
  await sleep(120);
  const altSpent = await kb.keybarState();
  await kb.cmd("Input.insertText", { text: "ret-line2" });
  await kb.waitText("ret-line2", 5000);
  const twoLines = await kb.fieldState();
  const notSent = !(await kb.text()).split("3 Message")[0].includes("ret-line1");
  ok("Enter on phones: the key bar's Alt before Return gives a line break while the setting sends",
    altLatched.alt?.state === "latched" && altPrevented === true && altSpent.alt?.state === "off" &&
    twoLines.ta?.value === "ret-line1\nret-line2" && notSent && twoLines.activeId === "field-text",
    `alt=${altLatched.alt?.state}->${altSpent.alt?.state}, prevented=${altPrevented}, value=${JSON.stringify(twoLines.ta?.value)}, notSent=${notSent}`);
  await clearField();

  // The shape of a OnePlus phone, 384 wide, 725 high and 446 with the keyboard up, with
  // Return set to send.
  const fieldNow = () => kb.eval(`(() => { const t = document.getElementById('field-text') || document.getElementById('field-line') || document.getElementById('field-secret');
    return { value: t?.value ?? '', start: t?.selectionStart ?? 0, end: t?.selectionEnd ?? 0,
      id: t?.id ?? '', type: t?.type ?? '', inputMode: t?.getAttribute('inputmode') ?? '',
      enterHint: t?.getAttribute('enterkeyhint') ?? '', autocorrect: t?.getAttribute('autocorrect') ?? '',
      spellcheck: t?.getAttribute('spellcheck') ?? '', autocapitalize: t?.getAttribute('autocapitalize') ?? '',
      active: document.activeElement?.id ?? '', placeholder: t?.getAttribute('placeholder') ?? '',
      passwordCount: document.querySelectorAll('input[type="password"]').length,
      hasSecret: document.getElementById('field-secret') !== null }; })()`);
  const tapMessage = async (id) => {
    for (const needle of ["Has anyone", "event cache", "this week", "bob"]) {
      const at = await kb.find(needle);
      if (at) { await kb.tap(at[0], at[1], id); return needle; }
    }
    throw new Error("no message to tap");
  };
  const longPressBox = async (id) => {
    const geo = await kb.geometry();
    const title = await kb.find("3 Message");
    if (!title) throw new Error("no message box to press");
    await kb.longPress(geo.term.left + geo.cellW * 8, title[1] + geo.cellH, 650, id);
  };
  const lineBreakFromMenu = async (id) => {
    const menu = await kb.waitText("Line break", 5000);
    const at = await kb.find("Line break");
    if (!menu || !at) return false;
    await kb.tap(at[0], at[1], id);
    await sleep(250);
    return true;
  };
  await kb.size(384, 725, true);
  await sleep(250);
  await kb.eval("document.getElementById('field-text').blur(); true");
  await sleep(200);
  await tapComposer(70);
  await kb.size(384, 446, true);
  await sleep(250);
  await kb.waitFor(
    (t) => (t.split("\n").at(-1) ?? "").includes("@1"),
    "short viewport bottom bar after toast clears",
    5000,
  );
  const shortBar = await kb.eval(`(() => {
    const b = document.getElementById('bar');
    const t = document.getElementById('term');
    return { kbClass: document.body.classList.contains('mr-kb-open'),
      hidden: b?.hidden === true,
      height: b ? b.getBoundingClientRect().height : 0,
      termTop: t ? t.getBoundingClientRect().top : -1 };
  })()`);
  const shortText = await kb.text();
  const shortLines = shortText.split("\n");
  const hasRoomsBar = (shortLines[0] ?? "").includes("‹ Rooms");
  const shortBottom = shortLines[shortLines.length - 1] ?? "";
  const hasStatusLine = shortBottom.includes("@1") && !/demo data|rat-dark|●|◌|○|✕/.test(shortBottom);
  ok("short phone viewport (384x446) hides #bar and keeps rooms bar and status line",
    !shortBar.kbClass && shortBar.hidden && shortBar.height === 0 && shortBar.termTop === 0 &&
      hasRoomsBar && hasStatusLine,
    `kbClass=${shortBar.kbClass}, barHidden=${shortBar.hidden}, barHeight=${shortBar.height}, termTop=${shortBar.termTop}, roomsBar=${hasRoomsBar}, statusLine=${hasStatusLine}`);

  // "Line break" in the palette, with the keyboard up: it goes in at the caret, the
  // keyboard stays up and the field keeps its focus (typed, and tapped without typing).
  await kb.cmd("Input.insertText", { text: "aa" });
  await kb.waitText("aa", 5000);
  // Record focusin relatedTarget across Composer (field-text) -> Palette (field-line) ->
  // Composer (field-text) to prove attach+focus happens before detach on every swap.
  const breakSwapStart = await kb.eval(`(() => {
    const startActive = document.activeElement?.id ?? null;
    const events = [];
    const onFocusIn = (e) => {
      events.push({
        target: e.target?.id ?? null,
        relatedTarget: e.relatedTarget?.id ?? null,
      });
    };
    window.__mrBreakFocusSwaps = { events, onFocusIn };
    document.addEventListener('focusin', onFocusIn);
    return startActive;
  })()`);
  let breakSwaps = [];
  let breakPalette = false;
  let breakListed = false;
  let breakDuring = {};
  let breakClosed = false;
  let breakAfter = {};
  try {
    await kb.pressBar("palette", 71);
    breakPalette = await kb.waitText("Command palette", 5000);
    breakListed = await kb.waitText("Line break", 5000);
    breakDuring = await fieldNow();
    await kb.cmd("Input.insertText", { text: "line" });
    await sleep(150);
    await kb.key("Enter", "Enter", 13);
    breakClosed = await kb.waitGone("Command palette", 5000);
    await sleep(150);
    breakAfter = await fieldNow();
  } finally {
    breakSwaps = await kb.eval(`(() => {
      const state = window.__mrBreakFocusSwaps;
      delete window.__mrBreakFocusSwaps;
      if (state) document.removeEventListener('focusin', state.onFocusIn);
      return state ? state.events : [];
    })()`);
  }
  await kb.cmd("Input.insertText", { text: "bb" });
  await sleep(150);
  await kb.pressBar("palette", 72);
  await kb.waitText("Command palette", 5000);
  const breakRow = await kb.find("Line break");
  if (breakRow) await kb.tap(breakRow[0], breakRow[1], 73);
  const breakClosed2 = await kb.waitGone("Command palette", 5000);
  await sleep(250);
  const breakTapped = await fieldNow();
  await kb.screenshot("6l-oneplus-palette-line-break.png");
  ok("Line break in the palette (the key bar's ☰) with the keyboard up goes in at the caret, and the keyboard and the field's focus stay",
    breakPalette && breakListed && breakDuring.active === "field-line" &&
    breakDuring.type === "search" && breakDuring.inputMode === "search" &&
    !breakDuring.hasSecret && breakDuring.passwordCount === 0 &&
    breakSwapStart === "field-text" &&
    breakSwaps.length === 2 &&
    breakSwaps[0].target === "field-line" && breakSwaps[0].relatedTarget === "field-text" &&
    breakSwaps[1].target === "field-text" && breakSwaps[1].relatedTarget === "field-line" &&
    breakClosed && breakAfter.value === "aa\n" && breakAfter.start === 3 && breakAfter.active === "field-text" &&
    !!breakRow && breakClosed2 && breakTapped.value === "aa\nbb\n" && breakTapped.start === 6 &&
    breakTapped.active === "field-text",
    `during=${breakDuring.active}/${breakDuring.type}/${breakDuring.inputMode}/sec=${breakDuring.hasSecret}, swaps=${breakSwapStart}->${JSON.stringify(breakSwaps)}, typed=${JSON.stringify(breakAfter.value)}@${breakAfter.start}/${breakAfter.active}, tapped=${JSON.stringify(breakTapped.value)}@${breakTapped.start}/${breakTapped.active}`);

  // Typed text, a word selected by a long press, the keyboard closed by a tap on a
  // message, then the menu's Line break: at the caret the field had, not at the start.
  await clearField();
  await kb.cmd("Input.insertText", { text: "aa\nbb" });
  await kb.waitText("bb", 5000);
  const pressTyped = await fieldNow();
  await kb.eval(`(() => { const t = document.getElementById('field-text'); t.setSelectionRange(0, 2);
    document.dispatchEvent(new Event('selectionchange')); t.dispatchEvent(new Event('select')); return true; })()`);
  await sleep(200);
  const pressRange = await fieldNow();
  await tapMessage(74);
  await kb.size(384, 725, true);
  await sleep(300);
  const pressBlurred = await fieldNow();
  await longPressBox(75);
  const pressMenu = await lineBreakFromMenu(76);
  const pressEnd = await fieldNow();
  await kb.screenshot("6m-oneplus-menu-line-break.png");
  // And with a caret in the middle of the draft.
  await tapComposer(77);
  await clearField();
  await kb.cmd("Input.insertText", { text: "aa\nbb" });
  await kb.waitText("bb", 5000);
  await kb.eval(`(() => { const t = document.getElementById('field-text'); t.setSelectionRange(2, 2);
    document.dispatchEvent(new Event('selectionchange')); return true; })()`);
  await sleep(200);
  await tapMessage(78);
  await sleep(300);
  await longPressBox(79);
  const pressMenu2 = await lineBreakFromMenu(80);
  const pressMiddle = await fieldNow();
  // The keyboard is closed, so the field has no focus and its own caret is left alone
  // (1.6.1: iOS focuses a field whose caret is set inside a tap); the app keeps its caret:
  // a second Line break from the menu goes in right after the first.
  await longPressBox(181);
  const pressMenu3 = await lineBreakFromMenu(182);
  const pressAgain = await fieldNow();
  ok("the menu's Line break goes in at the last caret (a word selected, the keyboard closed by a tap on a message), at the end and in the middle",
    pressTyped.start === 5 && pressRange.start === 0 && pressRange.end === 2 && pressBlurred.active !== "field-text" &&
    pressMenu && pressEnd.value === "aa\nbb\n" &&
    pressMenu2 && pressMiddle.value === "aa\n\nbb" && pressMiddle.active !== "field-text" &&
    pressMenu3 && pressAgain.value === "aa\n\n\nbb" && pressAgain.active !== "field-text",
    `range=${pressRange.start}-${pressRange.end}, end=${JSON.stringify(pressEnd.value)}, middle=${JSON.stringify(pressMiddle.value)}/${pressMiddle.active}, ` +
      `again=${JSON.stringify(pressAgain.value)}/${pressAgain.active}`);
  await tapComposer(183);
  await clearField();

  // Selected text and the key bar: the app's own caret stands elsewhere all the while. What a
  // key does goes for the selected text, in the message box and in a one-line field, and an
  // arrow gives the range up in the field too: the next letter must not replace it all.
  const select = async (from, to) => {
    await kb.eval(`(() => { const t = document.activeElement; t.setSelectionRange(${from}, ${to});
      document.dispatchEvent(new Event('selectionchange')); t.dispatchEvent(new Event('select')); return true; })()`);
    await sleep(150);
  };
  const boxText = async (text, from, to) => {
    await clearField();
    await kb.cmd("Input.insertText", { text });
    await kb.waitText(text, 5000);
    await select(from, to);
  };
  const said = (f) => `${JSON.stringify(f.value)}@${f.start}-${f.end}`;
  await boxText("old draft kept here", 4, 9);
  await kb.pressBar("ctrl", 1901);
  await sleep(100);
  await kb.key("Backspace", "Backspace", 8);
  await sleep(200);
  const selPart = await fieldNow();
  const selPartDrawn = await kb.waitText("old  kept here", 3000);
  // The Ctrl is used up: a letter is a letter.
  await kb.cmd("Input.insertText", { text: "p" });
  await sleep(150);
  const selUsedUp = await fieldNow();
  await boxText("old draft kept here", 0, 19);
  await kb.pressBar("ctrl", 1902);
  await sleep(100);
  await kb.key("Backspace", "Backspace", 8);
  await sleep(200);
  const selAll = await fieldNow();
  ok("phone, text selected, Ctl lit, backspace: the selected text goes, not a word at the old caret",
    selPart.value === "old  kept here" && selPart.start === 4 && selPart.end === 4 && selPartDrawn &&
    selUsedUp.value === "old p kept here" && selAll.value === "",
    `part=${said(selPart)}, then ${said(selUsedUp)}, all=${said(selAll)}`);

  await boxText("one two three", 0, 13);
  await kb.pressBar("left", 1903);
  await sleep(200);
  const selLeft = await fieldNow();
  await kb.cmd("Input.insertText", { text: "X" });
  await sleep(200);
  const selLeftTyped = await fieldNow();
  await boxText("one two three", 4, 7);
  await kb.pressBar("right", 1904);
  await sleep(200);
  const selRight = await fieldNow();
  await kb.cmd("Input.insertText", { text: "Y" });
  await sleep(200);
  const selRightTyped = await fieldNow();
  const selRightDrawn = await kb.waitText("one twoY three", 3000);
  ok("phone, text selected, an arrow of the key bar: the caret goes to that end, and the next letter replaces nothing",
    selLeft.start === 0 && selLeft.end === 0 && selLeftTyped.value === "Xone two three" &&
    selRight.start === 7 && selRight.end === 7 && selRightTyped.value === "one twoY three" && selRightDrawn,
    `left=${said(selLeft)} ${said(selLeftTyped)}, right=${said(selRight)} ${said(selRightTyped)}`);

  await boxText("old draft kept here", 4, 9);
  await kb.pressBar("alt", 1905);
  await sleep(100);
  await lineBreak();
  await sleep(200);
  const selBreak = await fieldNow();
  await kb.eval(`(() => {
    window.__clipBefore = Object.getOwnPropertyDescriptor(navigator, 'clipboard');
    Object.defineProperty(navigator, 'clipboard', { configurable: true, get: () => ({
      readText: () => Promise.resolve(window.__clipText), writeText: () => Promise.resolve() }) });
    window.__clipText = 'new words'; return true; })()`);
  await boxText("old draft kept here", 4, 9);
  await kb.pressBar("paste", 1906);
  const selPasteDrawn = await kb.waitText("old new words kept here", 5000);
  const selPaste = await fieldNow();
  // An empty clipboard: nothing is pasted, so nothing goes.
  await kb.eval("window.__clipText = ''; true");
  await boxText("old draft kept here", 4, 9);
  await kb.pressBar("paste", 1907);
  const selNoneSaid = await kb.waitText("No text in the clipboard", 5000);
  const selNoPaste = await fieldNow();
  ok("phone, text selected: a line break (Alt and Return) and Pst take its place, an empty clipboard leaves it and is told",
    selBreak.value === "old \n kept here" && selBreak.start === 5 &&
    selPasteDrawn && selPaste.value === "old new words kept here" && selPaste.start === 13 && selPaste.end === 13 &&
    selNoneSaid && selNoPaste.value === "old draft kept here",
    `break=${said(selBreak)}, paste=${said(selPaste)}, empty=${said(selNoPaste)}, told=${selNoneSaid}`);

  // What takes its place is the same text: the field's own range goes all the same, or the next
  // letter would replace it.
  await kb.eval("window.__clipText = 'one two'; true");
  await boxText("one two", 0, 7);
  await kb.pressBar("paste", 1914);
  await sleep(400);
  const selSame = await fieldNow();
  await kb.cmd("Input.insertText", { text: "X" });
  await sleep(200);
  const selSameTyped = await fieldNow();
  await clearField();
  await kb.cmd("Input.insertText", { text: "a" });
  await kb.pressBar("alt", 1915);
  await sleep(100);
  await lineBreak();
  await sleep(150);
  await kb.cmd("Input.insertText", { text: "b" });
  await sleep(150);
  await select(1, 2);
  await kb.pressBar("alt", 1916);
  await sleep(100);
  await lineBreak();
  await sleep(200);
  const selSameBreak = await fieldNow();
  await kb.cmd("Input.insertText", { text: "X" });
  await sleep(200);
  const selSameBreakTyped = await fieldNow();
  ok("phone, text selected: the same text pasted, or a line break for a line break, leaves nothing selected",
    selSame.value === "one two" && selSame.start === 7 && selSame.end === 7 && selSameTyped.value === "one twoX" &&
    selSameBreak.value === "a\nb" && selSameBreak.start === 2 && selSameBreak.end === 2 && selSameBreakTyped.value === "a\nXb",
    `paste=${said(selSame)} ${said(selSameTyped)}, break=${said(selSameBreak)} ${said(selSameBreakTyped)}`);
  await clearField();

  // The same in a one-line field, of whose range the app knows nothing.
  await kb.pressBar("palette", 1908);
  await kb.waitText("Command palette", 5000);
  const lineText = async (text, from, to) => {
    await kb.eval("document.getElementById('field-line').select(); true");
    await kb.key("Backspace", "Backspace", 8);
    await kb.cmd("Input.insertText", { text });
    await kb.waitText(text, 5000);
    await select(from, to);
  };
  await lineText("room info here", 5, 9);
  await kb.pressBar("ctrl", 1909);
  await sleep(100);
  await kb.key("Backspace", "Backspace", 8);
  await sleep(200);
  const selLine = await fieldNow();
  const selLineDrawn = await kb.waitText("room  here", 3000);
  await lineText("room info here", 0, 14);
  await kb.pressBar("left", 1910);
  await sleep(200);
  await kb.cmd("Input.insertText", { text: "X" });
  await sleep(200);
  const selLineLeft = await fieldNow();
  await kb.eval("window.__clipText = 'new'; true");
  await lineText("room info here", 5, 9);
  await kb.pressBar("paste", 1911);
  const selLineDrawnPaste = await kb.waitText("room new here", 5000);
  const selLinePaste = await fieldNow();
  await kb.eval(`(() => { delete navigator.clipboard;
    if (window.__clipBefore) Object.defineProperty(navigator, 'clipboard', window.__clipBefore); return true; })()`);
  ok("phone, text selected in a one-line field: Ctl and backspace, an arrow and Pst do the same",
    selLine.id === "field-line" && selLine.value === "room  here" && selLine.start === 5 && selLineDrawn &&
    selLineLeft.value === "Xroom info here" &&
    selLineDrawnPaste && selLinePaste.value === "room new here" && selLinePaste.start === 8,
    `delete=${said(selLine)}, left=${said(selLineLeft)}, paste=${said(selLinePaste)}`);
  await kb.pressBar("esc", 1912);
  await sleep(200);
  await tapComposer(1913);
  await clearField();

  // A tap on a field's label focuses the field (and so opens a phone's keyboard).
  const openFromPalette = async (query, title, id) => {
    await kb.pressBar("palette", id);
    await kb.waitText("Command palette", 5000);
    await kb.cmd("Input.insertText", { text: query });
    await sleep(150);
    await kb.key("Enter", "Enter", 13);
    return kb.waitText(title, 5000);
  };
  const tapLabel = async (label, id) => {
    await kb.eval("document.activeElement?.blur?.(); true");
    await sleep(200);
    const cur = await fieldNow();
    const blurred = cur.active !== "field-text" && cur.active !== "field-line" && cur.active !== "field-secret";
    const at = await kb.find(label);
    if (at) await kb.tap(at[0], at[1], id);
    await sleep(250);
    const now = await fieldNow();
    return {
      blurred,
      found: !!at,
      active: now.active,
      placeholder: now.placeholder,
      autocorrect: now.autocorrect,
      spellcheck: now.spellcheck,
      autocapitalize: now.autocapitalize,
    };
  };
  const labelRoom = await openFromPalette("create a room", "Topic", 82);
  const labelTopic = await tapLabel("Topic", 83);
  const labelName = await tapLabel("Name", 84);
  await kb.key("Escape", "Escape", 27);
  await kb.waitGone("Topic", 5000);
  const labelPoll = await openFromPalette("start a poll", "Question", 85);
  const labelAnswer = await tapLabel("Answer 1", 86);
  const labelQuestion = await tapLabel("Question", 87);
  await kb.screenshot("6n-oneplus-label-tap.png");
  await kb.key("Escape", "Escape", 27);
  await kb.waitGone("Question", 5000);
  const isProse = (f) => f.autocorrect === "on" && f.spellcheck === "true" && f.autocapitalize === "sentences";
  // A name is not corrected: a keyboard does that at Enter, unseen.
  const isName = (f) => f.autocorrect === "off" && f.spellcheck === "false" && f.autocapitalize === "sentences";
  ok("a tap on a field's label (Create a room: Topic, Name; the poll: Answer 1, Question) focuses #field-line with prose attrs, those of a name for Name",
    labelRoom && labelTopic.blurred && labelTopic.active === "field-line" && labelTopic.placeholder === "Topic" && isProse(labelTopic) &&
    labelName.blurred && labelName.active === "field-line" && labelName.placeholder === "Name" && isName(labelName) &&
    labelPoll && labelAnswer.blurred && labelAnswer.active === "field-line" && labelAnswer.placeholder === "Answer" && isProse(labelAnswer) &&
    labelQuestion.blurred && labelQuestion.active === "field-line" && labelQuestion.placeholder === "Question" && isProse(labelQuestion),
    `topic=${labelTopic.active}/${labelTopic.placeholder}/${labelTopic.autocorrect}, name=${labelName.active}/${labelName.placeholder}/${labelName.autocorrect}, answer=${labelAnswer.active}/${labelAnswer.placeholder}, question=${labelQuestion.active}/${labelQuestion.placeholder}`);

  // At OnePlus geometry (384x725, 15px, 41 cols, 25-col composer box),
  // a full 25-char line "Select these words please" must NOT wrap onto line 2 or scroll
  // scrollTop down, and tapping at chars 5, 12, 20, 8 must move BOTH textarea.selectionStart
  // AND engine cursor to those exact positions (both at 15px and 23px).
  await kb.size(384, 725, true);
  await sleep(250);
  await tapComposer(88);
  await clearField();
  const sample25 = "Select these words please";
  await kb.cmd("Input.insertText", { text: sample25 });
  await kb.waitText(sample25, 5000);
  await sleep(120);
  const boxMetrics15 = await kb.eval(`(() => {
    const ta = document.getElementById('field-text');
    return { scrollTop: ta.scrollTop, scrollHeight: ta.scrollHeight, clientHeight: ta.clientHeight };
  })()`);
  const tapPositions15 = [];
  for (const pos of [5, 12, 20, 8]) {
    const pt = await kb.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      for (const row of g.children) {
        const cells = [...row.children];
        const line = cells.map(s => s.textContent || ' ').join('');
        const idx = line.indexOf(${JSON.stringify(sample25)});
        if (idx >= 0) {
          const r = cells[idx + ${pos}].getBoundingClientRect();
          return { x: r.left + r.width * 0.25, y: r.top + r.height * 0.5, startCol: idx };
        }
      }
      return null;
    })()`);
    if (pt) {
      await kb.tap(pt.x, pt.y, 90 + pos);
      await sleep(120);
      const st = await fieldNow();
      const cur = await kb.gridCursor();
      tapPositions15.push({ pos, sel: st.start, curX: cur?.x ?? -1, expectedX: pt.startCol + pos });
    }
  }
  await kb.cmd("Input.insertText", { text: "!" });
  await sleep(100);
  const afterInsertAt8 = (await fieldNow()).value;
  const caret15Ok = boxMetrics15.scrollTop === 0 &&
    boxMetrics15.scrollHeight <= boxMetrics15.clientHeight + 2 &&
    tapPositions15.length === 4 &&
    tapPositions15.every((p) => p.sel === p.pos && p.curX === p.expectedX) &&
    afterInsertAt8 === "Select t!hese words please";
  ok("phone composer at 15px (25-col box): 25-char line stays single-line (scrollTop=0) and taps at 5,12,20,8 place caret & insert accurately",
    caret15Ok,
    `scroll=${boxMetrics15.scrollTop}/${boxMetrics15.scrollHeight}vs${boxMetrics15.clientHeight}, taps=${JSON.stringify(tapPositions15)}, inserted=${JSON.stringify(afterInsertAt8)}`);
  await clearField();

  // Step text size to 23px via F2 Settings ("Text size") -> the key bar at 27 columns keeps
  // ≡ Esc Ctl Alt ↵ ← ↑ ↓ → Pst, and taps on wrapped lines land where they should.
  const stepTextSize = async (steps) => {
    await kb.key("F2", "F2", 113);
    await kb.waitText("Text size", 5000);
    for (let i = 0; i < 8; i++) {
      if ((await kb.text()).includes("› Text size")) break;
      await kb.key("ArrowDown", "ArrowDown", 40);
      await sleep(40);
    }
    const key = steps > 0 ? ["ArrowRight", 39] : ["ArrowLeft", 37];
    for (let i = 0; i < Math.abs(steps); i++) {
      await kb.key(key[0], key[0], key[1]);
      await sleep(30);
    }
    await kb.key("Escape", "Escape", 27);
    await kb.waitGone("Text size", 5000);
    await sleep(200);
  };
  await stepTextSize(8); // 15 -> 23px
  const g23 = await kb.waitGeometry((x) => x.columns >= 25 && x.columns <= 29 && fits(x));
  await sleep(100);
  const kb23 = await kb.keybarState();
  const kb23Keys = ["palette", "esc", "ctrl", "alt", "enter", "left", "up", "down", "right", "paste"];
  const kb23All = kb23Keys.every((k) => Array.isArray(kb23.keys[k]));
  const kb23RightHittable = kb23.keys.right ? await kb.eval(`(() => {
    const el = document.elementFromPoint(${kb23.keys.right[0]}, ${kb23.keys.right[1]});
    return !!el && document.getElementById('term')?.contains(el) === true;
  })()`) : false;
  ok("phone at 23px (384px, ~27 cols): key bar drops Tab first and keeps ≡ Esc Ctl Alt ↵ ← ↑ ↓ → Pst visible & hittable",
    g23.columns >= 25 && g23.columns <= 29 && kb23.visible && kb23All &&
    kb23.cols.tab === undefined && kb23.paste?.label === "Pst" && kb23RightHittable,
    `${sizeNote(g23)}, cols=${JSON.stringify(kb23.cols)}, line=${JSON.stringify(kb23.line)}`);

  const sample23 = "Select bright words please";
  await tapComposer(115);
  await kb.cmd("Input.insertText", { text: sample23 });
  await kb.waitText("words", 5000);
  await sleep(120);
  const tap23 = await kb.eval(`(() => {
    const g = ${GRID}; if (!g) return null;
    for (const row of g.children) {
      const cells = [...row.children];
      const line = cells.map(s => s.textContent || ' ').join('');
      const idx = line.indexOf('words');
      if (idx >= 0) {
        const r = cells[idx + 2].getBoundingClientRect(); // 'r' in 'words' -> char 16
        return { x: r.left + r.width * 0.25, y: r.top + r.height * 0.5, col: idx + 2 };
      }
    }
    return null;
  })()`);
  let tap23Sel = -1;
  let tap23CurX = -1;
  if (tap23) {
    await kb.tap(tap23.x, tap23.y, 116);
    await sleep(120);
    tap23Sel = (await fieldNow()).start;
    tap23CurX = (await kb.gridCursor())?.x ?? -1;
  }
  ok("phone composer at 23px: wrapped multi-line tap in composer places caret & cursor accurately",
    !!tap23 && tap23Sel === 16 && tap23CurX === tap23.col,
    `sel=${tap23Sel}, curX=${tap23CurX}/${tap23?.col}`);
  await clearField();
  await stepTextSize(-8); // 23 -> 15px
  await kb.waitGeometry((x) => x.columns >= 40 && fits(x));
  await sleep(100);

  // Room info & "▸ Room settings" on phone viewport (384x725):
  // - Opening Room info (from Palette AND from closed keyboard) does NOT auto-focus Filter
  // - Tapping "▸ Room settings" keeps keyboard closed
  // - Tapping "Members" filter focuses field-line (type=search, no password input); tapping "▸ Room settings" blurs it again.
  await tapMessage(117);
  await sleep(150);
  const openRoomInfoFromPalette = await openFromPalette("room info", "Room info", 118);
  await sleep(150);
  const infoFromPalFocus = (await fieldNow()).active;
  const settingsExpandPt = await kb.find("Room settings");
  if (settingsExpandPt) await kb.tap(settingsExpandPt[0], settingsExpandPt[1], 119);
  const whoCanJoinShown = await kb.waitText("Who can join", 5000);
  await sleep(150);
  const afterExpandFocus = (await fieldNow()).active;
  const settingsCollapsePt = await kb.find("Room settings");
  if (settingsCollapsePt) await kb.tap(settingsCollapsePt[0], settingsCollapsePt[1], 120);
  const whoCanJoinGone = await kb.waitGone("Who can join", 5000);
  await sleep(150);
  const membersFilterPt = (await kb.find("type to filter")) ?? (await kb.find("Members  ⌕"));
  if (membersFilterPt) await kb.tap(membersFilterPt[0], membersFilterPt[1], 121);
  await sleep(150);
  const afterMembersState = await fieldNow();
  const afterMembersFocus = afterMembersState.active;
  const settingsReexpandPt = await kb.find("Room settings");
  if (settingsReexpandPt) await kb.tap(settingsReexpandPt[0], settingsReexpandPt[1], 122);
  const whoCanJoinReopened = await kb.waitText("Who can join", 5000);
  await sleep(150);
  const afterCollapseFocus = (await fieldNow()).active;
  await kb.key("Escape", "Escape", 27);
  await kb.waitGone("Room info", 5000);
  // Also verify opening Room info when keyboard starts closed (tapping Room info in palette).
  await kb.pressBar("palette", 123);
  await kb.waitText("Command palette", 5000);
  await kb.cmd("Input.insertText", { text: "room info" });
  await sleep(150);
  const infoPalRow = await kb.find("Room info");
  if (infoPalRow) await kb.tap(infoPalRow[0], infoPalRow[1], 124);
  const infoFromClosedOpen = await kb.waitText("Room info", 5000);
  await sleep(150);
  const infoFromClosedFocus = (await fieldNow()).active;
  await kb.key("Escape", "Escape", 27);
  await kb.waitGone("Room info", 5000);
  const notFieldId = (id) => id !== "field-text" && id !== "field-line" && id !== "field-secret";
  ok("phone: Room info & Room settings never auto-focus Filter, Members filter tap focuses search #field-line, and non-text row blurs",
    openRoomInfoFromPalette && notFieldId(infoFromPalFocus) &&
    whoCanJoinShown && notFieldId(afterExpandFocus) &&
    whoCanJoinGone && afterMembersFocus === "field-line" &&
    afterMembersState.type === "search" && afterMembersState.inputMode === "search" &&
    !afterMembersState.hasSecret && afterMembersState.passwordCount === 0 &&
    whoCanJoinReopened && notFieldId(afterCollapseFocus) &&
    infoFromClosedOpen && notFieldId(infoFromClosedFocus),
    `pal=${infoFromPalFocus || "-"}, expand=${afterExpandFocus || "-"}, members=${afterMembersFocus || "-"}/${afterMembersState.type}/${afterMembersState.inputMode}/sec=${afterMembersState.hasSecret}, blurOnSettings=${afterCollapseFocus || "-"}, tapOpen=${infoFromClosedFocus || "-"}`);

  // Verify Find in room mounts #field-line with type=search, inputmode=search, enterkeyhint=search, and no password input.
  await kb.key("f", "KeyF", 70, 2);
  const findOpen = await kb.waitText(" Find ", 5000);
  await sleep(100);
  const findState = await fieldNow();
  await kb.key("Escape", "Escape", 27);
  await kb.waitGone(" Find ", 5000);
  ok("mobile keyboard: Find in room mounts #field-line (type=search, inputmode=search, enterkeyhint=search) with no password input",
    findOpen && findState.active === "field-line" &&
    findState.placeholder === "Find in room" &&
    findState.type === "search" && findState.inputMode === "search" &&
    findState.enterHint === "search" && !findState.hasSecret && findState.passwordCount === 0,
    `state=${JSON.stringify(findState)}`);

  // "Find a room" from focused composer keeps #field-line focused
  // (Gboard Go / beforeinput insertLineBreak, key bar ↵, and tapping the palette row),
  // typing filters rooms without an extra tap, Palette -> Esc and Palette -> Find in room
  // -> Esc preserve #field-line focus, and blurring #field-line keeps Palette -> Esc blurred.
  const isFilterRooms = (s) => s.active === "field-line" && s.placeholder === "Filter rooms" &&
    s.type === "search" && s.inputMode === "search" && !s.hasSecret && s.passwordCount === 0;
  const openFindARoomPalette = async (id) => {
    await kb.pressBar("palette", id);
    await kb.waitText("Command palette", 5000);
    await kb.cmd("Input.insertText", { text: "find a room" });
    await kb.waitText("Find a room", 5000);
    await sleep(100);
  };
  await tapComposer(125);
  await openFindARoomPalette(126);
  await kb.eval(`(() => {
    const el = document.getElementById('field-line');
    el.dispatchEvent(new InputEvent('beforeinput', { inputType: 'insertLineBreak', cancelable: true, bubbles: true }));
    return true;
  })()`);
  await kb.waitGone("Command palette", 5000);
  await sleep(150);
  const roomsGoState = await fieldNow();
  await kb.cmd("Input.insertText", { text: "design" });
  await kb.waitGone("off-topic", 5000);
  const roomsFilteredVal = (await fieldNow()).value;
  await kb.key("Escape", "Escape", 27); // clear filter
  await sleep(100);
  await kb.key("Escape", "Escape", 27); // back to open room composer
  await kb.waitText("3 Message", 5000);
  await tapComposer(127);

  await openFindARoomPalette(128);
  await kb.pressBar("enter", 129);
  await kb.waitGone("Command palette", 5000);
  await sleep(150);
  const roomsBarState = await fieldNow();
  await kb.key("Escape", "Escape", 27);
  await kb.waitText("3 Message", 5000);
  await tapComposer(130);

  await openFindARoomPalette(131);
  const roomsRowPt = await kb.find("Find a room");
  if (roomsRowPt) await kb.tap(roomsRowPt[0], roomsRowPt[1], 132);
  await kb.waitGone("Command palette", 5000);
  await sleep(150);
  const roomsTapState = await fieldNow();

  // From focused rooms filter -> Palette -> Esc preserves #field-line focus.
  await kb.pressBar("palette", 133);
  await kb.waitText("Command palette", 5000);
  await kb.key("Escape", "Escape", 27);
  await kb.waitGone("Command palette", 5000);
  await sleep(150);
  const roomsPalEscState = await fieldNow();

  // From focused rooms filter -> Palette -> "Find in this room" -> Esc preserves #field-line focus.
  const inRoomOpen = await openFromPalette("find in this room", " Find ", 134);
  await sleep(100);
  const inRoomState = await fieldNow();
  await kb.key("Escape", "Escape", 27);
  await kb.waitGone(" Find ", 5000);
  await sleep(150);
  const inRoomEscState = await fieldNow();

  // After explicit blur on #field-line (hiding Gboard), Palette -> Esc stays blurred.
  await kb.eval("document.getElementById('field-line').blur(); true");
  await sleep(150);
  await kb.pressBar("palette", 135);
  await kb.waitText("Command palette", 5000);
  await kb.key("Escape", "Escape", 27);
  await kb.waitGone("Command palette", 5000);
  await sleep(150);
  const roomsBlurEscState = await fieldNow();
  // Return to the open room with composer focused for subsequent checks.
  await kb.key("Escape", "Escape", 27);
  await kb.waitText("3 Message", 5000);
  await tapComposer(136);
  ok("phone: Find a room keeps #field-line focused (Go, key bar ↵, tap), Palette/Search Esc preserve focus, and blur stays closed",
    isFilterRooms(roomsGoState) && roomsFilteredVal === "design" &&
    isFilterRooms(roomsBarState) && !!roomsRowPt && isFilterRooms(roomsTapState) &&
    isFilterRooms(roomsPalEscState) &&
    inRoomOpen && inRoomState.active === "field-line" && inRoomState.placeholder === "Find in room" &&
    isFilterRooms(inRoomEscState) &&
    notFieldId(roomsBlurEscState.active),
    `go=${JSON.stringify(roomsGoState)}, val=${JSON.stringify(roomsFilteredVal)}, bar=${roomsBarState.active}/${roomsBarState.placeholder}, tap=${roomsTapState.active}/${roomsTapState.placeholder}, palEsc=${roomsPalEscState.active}/${roomsPalEscState.placeholder}, find=${inRoomState.active}/${inRoomState.placeholder}, findEsc=${inRoomEscState.active}/${inRoomEscState.placeholder}, blurEsc=${roomsBlurEscState.active || "-"}`);

  await kb.size(390, 844, true);
  await sleep(250);
  await tapComposer(88);

  // While the composer draft starts with "/" (a slash command, excluding "//"),
  // phone autocorrect / spellcheck / autocapitalize turn off and flip right back on after.
  await clearField();
  const readCorrections = () => kb.eval(`(() => {
    const ta = document.getElementById('field-text');
    return {
      autocorrect: ta?.getAttribute('autocorrect'),
      spellcheck: ta?.getAttribute('spellcheck'),
      autocapitalize: ta?.getAttribute('autocapitalize'),
      val: ta?.value ?? '',
    };
  })()`);
  const corrPlain = await readCorrections();
  await kb.cmd("Input.insertText", { text: "/goto 2026-11-30" });
  await kb.waitText("/goto 2026-11-30", 5000);
  await sleep(80);
  const corrCmd = await readCorrections();
  await clearField();
  await kb.cmd("Input.insertText", { text: "//literal" });
  await kb.waitText("//literal", 5000);
  await sleep(80);
  const corrEsc = await readCorrections();
  await clearField();
  await kb.cmd("Input.insertText", { text: "/" });
  await sleep(80);
  const corrSlash = await readCorrections();
  await clearField();
  await sleep(80);
  const corrCleared = await readCorrections();
  const isOn = (c) => c.autocorrect === "on" && c.spellcheck === "true" && c.autocapitalize === "sentences";
  const isOff = (c) => c.autocorrect === "off" && c.spellcheck === "false" && c.autocapitalize === "off";
  ok("phone: composer disables autocorrect/spellcheck/autocapitalize during /commands and restores after (and for //)",
    isOn(corrPlain) && isOff(corrCmd) && isOn(corrEsc) && isOff(corrSlash) && isOn(corrCleared),
    `plain=${JSON.stringify(corrPlain)}, cmd=${JSON.stringify(corrCmd)}, esc=${JSON.stringify(corrEsc)}, slash=${JSON.stringify(corrSlash)}, cleared=${JSON.stringify(corrCleared)}`);

  const toastBack = await flipSetting(65, "Enter on phones: new line");
  await tapComposer(66);
  const backField = await kb.fieldState();
  const backPrevented = await lineBreak();
  ok("Enter on phones, set back to new line at run time: enterkeyhint is \"enter\" again and the line break is the box's",
    toastBack && backField.ta?.enterHint === "enter" && backPrevented === false,
    `hint=${backField.ta?.enterHint}, beforeinput=${backPrevented}`);
  await kb.close();
  await enterOnATurnedPhone();
  await keyboardOfATurnedIphone();

  // ↵ (Enter) on the key bar, between Alt and ←. With the keyboard
  // closed, the bar's ↓ reaches a Settings entry and ↵ changes it as Enter does, and the
  // keyboard stays closed; in the message box ↵ does what the phone keyboard's Enter does
  // (Settings → Enter on phones: a line break by default, or send), and Alt then ↵ is a
  // line break either way.
  const ek = await Page.open("enter-key-phone", null, 390, 844);
  await ek.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await ek.size(390, 844, true);
  await ek.navigate(demoUrl);
  await ek.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on the Enter key phone");
  const ekG = await ek.waitGeometry((x) => x.rows > 25 && fits(x));
  await sleep(100);
  const ekKb = await ek.keybarState();
  const ekAll = ["palette", "esc", "tab", "ctrl", "alt", "enter", "left", "up", "down", "right", "paste"]
    .every((k) => Array.isArray(ekKb.keys[k]));
  ok("Enter key (1.4.2): ↵ sits between Alt and ← as a tile as wide as the arrows, every key kept",
    ekKb.visible && ekAll && ekKb.cols.alt < ekKb.cols.enter && ekKb.cols.enter < ekKb.cols.left &&
    ekKb.enterWidth >= 3 && ekKb.enterWidth === ekKb.arrowWidths[0],
    `${sizeNote(ekG)}, line=${JSON.stringify(ekKb.line)}, enter=${ekKb.enterWidth}, arrows=${JSON.stringify(ekKb.arrowWidths)}`);

  const rowOf = async (label) => (await ek.text()).split("\n").find((l) => l.includes(label)) ?? "";
  const noKeyboard = (f) => f.activeId !== "field-text" && f.activeId !== "field-line" && f.activeId !== "field-secret";
  await ek.key("F2", "F2", 113);
  await ek.waitText("Text size", 5000);
  let reached = false;
  for (let i = 0; i < 40 && !reached; i++) {
    await ek.pressBar("down", 90);
    await sleep(60);
    reached = (await ek.text()).includes("› Enter on phones");
  }
  const ekBefore = await rowOf("Enter on phones");
  const ekFieldBefore = await ek.fieldState();
  await ek.pressBar("enter", 91);
  await sleep(150);
  const ekAfter = await rowOf("Enter on phones");
  const ekFieldAfter = await ek.fieldState();
  await ek.pressBar("enter", 92);
  await sleep(150);
  const ekBack = await rowOf("Enter on phones");
  const ekStillOpen = (await ek.text()).includes("Text size");
  ok("Enter key (1.4.2): with the keyboard closed, the bar's ↓ reaches Settings → Enter on phones and ↵ changes it (and back), the keyboard stays closed",
    reached && ekBefore.includes("new line") && ekAfter.includes("send") && !ekAfter.includes("new line") &&
    ekBack.includes("new line") && ekStillOpen && noKeyboard(ekFieldBefore) && noKeyboard(ekFieldAfter) &&
    noKeyboard(await ek.fieldState()),
    `reached=${reached}, before=${JSON.stringify(ekBefore.trim())}, after=${JSON.stringify(ekAfter.trim())}, back=${JSON.stringify(ekBack.trim())}, active=${ekFieldAfter.activeId || "-"}`);
  await ek.pressBar("esc", 93);
  await ek.waitGone("Text size", 5000);

  // In the message box ↵ does what the phone keyboard's Enter does. By default (new line):
  // a line break at the caret, nothing sent, the keyboard stays open; Alt then ↵ too.
  const ekValue = async (want, ms = 3000) => {
    const end = Date.now() + ms;
    let f = await ek.fieldState();
    while (f.ta?.value !== want && Date.now() < end) {
      await sleep(50);
      f = await ek.fieldState();
    }
    return f;
  };
  const ekCaret = () => ek.eval("document.getElementById('field-text')?.selectionStart ?? -1");
  // The grid (and with it the key bar's Alt) is drawn a frame after the box shows the text.
  const ekAltOff = async (ms = 3000) => {
    const end = Date.now() + ms;
    let kb = await ek.keybarState();
    while (kb.alt?.state !== "off" && Date.now() < end) {
      await sleep(50);
      kb = await ek.keybarState();
    }
    return kb;
  };
  const ekInTimeline = async (needle) => (await ek.text()).split("3 Message")[0].includes(needle);
  const ekTitle = await ek.find("3 Message");
  if (!ekTitle) throw new Error("no message box to tap");
  await ek.tap(ekG.term.left + ekG.columns * 0.5 * ekG.cellW, ekTitle[1] + ekG.cellH, 94);
  await sleep(120);
  await ek.cmd("Input.insertText", { text: "ek-nl-1" });
  await ek.waitText("ek-nl-1", 5000);
  await ek.pressBar("enter", 95);
  const ekBreak = await ekValue("ek-nl-1\n");
  const ekBreakCaret = await ekCaret();
  await ek.cmd("Input.insertText", { text: "ek-nl-2" });
  await ek.waitText("ek-nl-2", 5000);
  const ekTyped = await ekValue("ek-nl-1\nek-nl-2");
  await ek.pressBar("alt", 96);
  await sleep(80);
  await ek.pressBar("enter", 97);
  const ekAltBreak = await ekValue("ek-nl-1\nek-nl-2\n");
  const ekAltSpent = await ekAltOff();
  await ek.cmd("Input.insertText", { text: "ek-nl-3" });
  await ek.waitText("ek-nl-3", 5000);
  const ekThree = await ekValue("ek-nl-1\nek-nl-2\nek-nl-3");
  const ekNotSent = !(await ekInTimeline("ek-nl-1"));
  ok("Enter key (1.4.2): in the message box the bar's ↵ is a line break at the caret, as the phone keyboard's Enter (Enter on phones: new line), nothing sent, the keyboard stays open; Alt then ↵ too",
    ekBreak.ta?.value === "ek-nl-1\n" && ekBreakCaret === 8 && ekBreak.activeId === "field-text" &&
    ekTyped.ta?.value === "ek-nl-1\nek-nl-2" && ekAltBreak.ta?.value === "ek-nl-1\nek-nl-2\n" &&
    ekAltSpent.alt?.state === "off" && ekThree.ta?.value === "ek-nl-1\nek-nl-2\nek-nl-3" &&
    ekThree.activeId === "field-text" && ekNotSent,
    `break=${JSON.stringify(ekBreak.ta?.value)}@${ekBreakCaret}/${ekBreak.activeId}, typed=${JSON.stringify(ekTyped.ta?.value)}, alt=${JSON.stringify(ekAltBreak.ta?.value)}/${ekAltSpent.alt?.state}, three=${JSON.stringify(ekThree.ta?.value)}/${ekThree.activeId}, notSent=${ekNotSent}`);

  // Settings → Enter on phones: send, with the bar's ↓ and ↵ as above. Then ↵ sends from the
  // message box and keeps the keyboard, and Alt then ↵ is still a line break, nothing sent.
  await ek.key("F2", "F2", 113);
  await ek.waitText("Text size", 5000);
  let ekToSend = (await ek.text()).includes("› Enter on phones");
  for (let i = 0; i < 40 && !ekToSend; i++) {
    await ek.pressBar("down", 98);
    await sleep(60);
    ekToSend = (await ek.text()).includes("› Enter on phones");
  }
  await ek.pressBar("enter", 99);
  await sleep(150);
  const ekSendRow = await rowOf("Enter on phones");
  await ek.pressBar("esc", 100);
  await ek.waitGone("Text size", 5000);
  // A tap past the end of the draft's last line opens the keyboard with the caret at its end.
  const ekLast = await ek.find("ek-nl-3");
  if (!ekLast) throw new Error("the draft is not in the message box");
  await ek.tap(ekG.term.left + ekG.columns * 0.5 * ekG.cellW, ekLast[1], 101);
  await sleep(120);
  const ekReopened = await ek.fieldState();
  await ek.pressBar("alt", 102);
  await sleep(80);
  await ek.pressBar("enter", 103);
  const ekSendAlt = await ekValue("ek-nl-1\nek-nl-2\nek-nl-3\n");
  await ek.cmd("Input.insertText", { text: "ek-s-4" });
  await ek.waitText("ek-s-4", 5000);
  const ekFour = await ekValue("ek-nl-1\nek-nl-2\nek-nl-3\nek-s-4");
  const ekFourNotSent = !(await ekInTimeline("ek-nl-1"));
  await ek.pressBar("enter", 104);
  const ekSent = await ek.waitFor((t) => t.split("3 Message")[0].includes("ek-s-4"), "message sent by the bar's ↵ (Enter on phones: send)", 5000);
  const ekAfterSend = await ekValue("");
  ok("Enter key (1.4.2): with Enter on phones: send, the bar's ↵ sends from the message box and keeps the keyboard; Alt then ↵ is still a line break, nothing sent",
    ekToSend && ekSendRow.includes("send") && !ekSendRow.includes("new line") &&
    ekReopened.activeId === "field-text" && ekSendAlt.ta?.value === "ek-nl-1\nek-nl-2\nek-nl-3\n" &&
    ekFour.ta?.value === "ek-nl-1\nek-nl-2\nek-nl-3\nek-s-4" && ekFourNotSent &&
    ekSent && ekAfterSend.ta?.value === "" && ekAfterSend.activeId === "field-text",
    `reached=${ekToSend}, row=${JSON.stringify(ekSendRow.trim())}, reopened=${ekReopened.activeId || "-"}, alt=${JSON.stringify(ekSendAlt.ta?.value)}, four=${JSON.stringify(ekFour.ta?.value)}, notSent=${ekFourNotSent}, sent=${ekSent}, after=${JSON.stringify(ekAfterSend.ta?.value)}/${ekAfterSend.activeId}`);
  // The page had a browser context of its own and closes now: no later check reads "send".
  await ek.close();

  // An Enter that is pressed again counts at once in a menu, however soon it comes, and one
  // that is held down does nothing in the window it opened. A reaction, which others see,
  // is sent by neither.
  const desk = await Page.open("kb-enter", demoUrl, 1280, 800);
  try {
    await desk.waitText("Rooms");
    // Every keydown of Enter: when it came, and whether the key was held then.
    await desk.eval(`(() => {
      window.__enters = [];
      addEventListener('keydown', (ev) => {
        if (ev.key === 'Enter') window.__enters.push({ at: performance.now(), held: ev.repeat });
      }, true);
      return true;
    })()`);
    const enter = () => desk.key("Enter", "Enter", 13);
    const holdEnter = () => desk.hold("Enter", "Enter", 13, 15);
    // Runs `press` at the entry of the palette, the newest message selected (or in `pane`).
    const fromPalette = async (entry, shown, press, pane = 2) => {
      await desk.key(`${pane}`, `Digit${pane}`, 48 + pane, 1);
      await desk.key("p", "KeyP", 80, 2);
      const open = await desk.waitText("Command palette", 5000);
      await desk.type(entry);
      const found = await desk.waitText(shown, 5000);
      await desk.eval("window.__enters.length = 0; true");
      await press();
      return open && found ? desk.eval("window.__enters") : [];
    };
    const reactions = async () => ((await desk.text()).match(/\p{Extended_Pictographic}\s+\d+/gu) ?? []).join(",");
    const shows = (id) => desk.eval(`document.getElementById('${id}')?.hidden === false`);

    const twice = await fromPalette("menu for", "Menu for what has the focus", async () => {
      await enter();
      await enter();
    });
    const replied = await desk.waitText("Replying to", 5000);
    const apart = twice.length === 2 ? Math.round(twice[1].at - twice[0].at) : null;
    ok("Enter, and Enter again within 200 ms: the menu that the first one opened has its first entry run",
      replied && twice.length === 2 && twice.every((key) => !key.held) && apart < 200 && !(await desk.text()).includes("Message details"),
      `enters=${twice.length}, apart=${apart} ms, replied=${replied}`);
    await desk.key("Escape", "Escape", 27);
    await desk.waitGone("Replying to", 5000);

    const held = await fromPalette("menu for", "Menu for what has the focus", holdEnter);
    const menuStays = await desk.waitText("Message details", 5000);
    const heldReplied = (await desk.text()).includes("Replying to");
    await enter();
    const repliedAfter = await desk.waitText("Replying to", 5000);
    ok("An Enter that is held down leaves the menu it opened as it is, and the next press runs the entry",
      menuStays && !heldReplied && repliedAfter && held.filter((key) => key.held).length === 15,
      `held=${held.filter((key) => key.held).length}, menu=${menuStays}, replied=${heldReplied}, after=${repliedAfter}`);
    await desk.key("Escape", "Escape", 27);
    await desk.waitGone("Replying to", 5000);

    const before = await reactions();
    const quick = await fromPalette("react with", "React with an emoji", async () => {
      await enter();
      await enter();
    });
    await sleep(300);
    const pillStays = await shows("quick-react-pill");
    const afterQuick = await reactions();
    // Its last slot opens the page's own window, which takes Enter itself.
    for (let i = 0; i < 7; i++) await desk.key("ArrowRight", "ArrowRight", 39);
    await holdEnter();
    await sleep(300);
    const windowStays = await shows("emoji-overlay");
    const afterHeld = await reactions();
    await sleep(WINDOW_READ);
    await enter();
    await sleep(300);
    const windowClosed = !(await shows("emoji-overlay"));
    const afterPress = await reactions();
    ok("A reaction is sent by no Enter that comes right after the one that offered it, nor by one that is held down in the page's emoji window; a later press sends it",
      quick.length === 2 && pillStays && afterQuick === before && windowStays && afterHeld === before && windowClosed && afterPress !== before,
      `pill=${pillStays}, window=${windowStays}, closed=${windowClosed}, reactions=${JSON.stringify([before, afterQuick, afterHeld, afterPress])}`);

    // What stands in the message box goes out by a press of its own only.
    const inChat = async (words) => (await desk.text()).split("3 Message")[0].includes(words);
    const goesOut = async (draft) => {
      await enter();
      return desk.waitFor((t) => t.split("3 Message")[0].includes(draft), "the draft sent", 5000);
    };
    const drafts = { palette: "held-draft-one", reply: "held-draft-two" };
    await desk.key("3", "Digit3", 51, 1);
    await desk.type(drafts.palette);
    const down = await fromPalette("big emoji", "Big emoji", holdEnter, 3);
    const closed = await desk.waitGone("Command palette", 5000);
    await sleep(300);
    const early = await inChat(drafts.palette);
    const later = await goesOut(drafts.palette);
    await desk.type(drafts.reply);
    await desk.key("2", "Digit2", 50, 1);
    await holdEnter();
    const begun = await desk.waitText("Replying to", 5000);
    await sleep(300);
    const earlyReply = await inChat(drafts.reply);
    const laterReply = await goesOut(drafts.reply);
    ok("An Enter that is held down at an entry of the palette or at a message does not send the draft in the message box; the next press does",
      down.filter((key) => key.held).length === 15 && closed && !early && later && begun && !earlyReply && laterReply,
      `held=${down.filter((key) => key.held).length}, closed=${closed}, early=${early}, later=${later}, reply=${begun}, early=${earlyReply}, later=${laterReply}`);
  } finally {
    await desk.close();
  }
}

// --- Typing on a computer: dead keys, input methods, and no difference without them ---

export async function desktopTyping() {
  const opened = new Set();
  try {
    // What the page's scripts are not told: the compositions of the field ("(" for a start, what
    // came of it with ")"), and how often anything reads what the field for a secret holds.
    const WATCH = `(() => {
      window.__composed = [];
      addEventListener("compositionstart", () => window.__composed.push("("), true);
      addEventListener("compositionend", (e) => window.__composed.push(e.data + ")"), true);
      const value = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value");
      window.__valueOf = (e) => e instanceof HTMLInputElement ? value.get.call(e) : e?.value;
      window.__secretReads = 0;
      Object.defineProperty(HTMLInputElement.prototype, "value", { ...value, get() {
        if (this.id === "field-secret") window.__secretReads++;
        return value.get.call(this);
      } });
    })()`;
    const openPage = async (name) => {
      const page = await Page.open(name, null, 1280, 800);
      opened.add(page);
      await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: WATCH });
      return page;
    };
    const closePage = async (page) => {
      opened.delete(page);
      await page.close();
    };
    // A computer's page, with the field (the default) or without it.
    const openDesk = async (name, mode = null, agent = null) => {
      const page = await openPage(name);
      if (agent) await page.cmd("Emulation.setUserAgentOverride", { userAgent: agent, platform: "MacIntel" });
      await page.navigate(pageUrl);
      if (mode) await page.eval(`localStorage.setItem("mr.text_field", ${JSON.stringify(mode)}); true`);
      await page.navigate(demoUrl);
      await page.waitText("3 Message");
      return page;
    };
    const frames = (page) =>
      page.eval("new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(done, 20))))");
    // The app draws a moment after a key, and later on a busy machine: waits for the screen that
    // is meant to come, so that what is read then is not the one before.
    const drawn = async (page, right, what) => {
      await page.waitFor(right, what, 5000);
      await frames(page);
    };
    const inBox = (right) => (text) => right.test(text.split("3 Message").at(-1) ?? "");
    // A dead key as Chromium sends it, and what the system's input method makes of it.
    const deadKey = (page, code = "Equal", modifiers = 0) => page.key("Dead", code, 229, modifiers);
    const shown = (page, text) =>
      page.cmd("Input.imeSetComposition", { text, selectionStart: text.length, selectionEnd: text.length });
    const composed = (page, text) => page.cmd("Input.insertText", { text });
    const accent = async (page, sign, letter) => {
      await deadKey(page);
      await shown(page, sign);
      await composed(page, letter);
    };
    // What the field has, with its caret, and what has the focus.
    const held = (page) => page.eval(`(() => {
      const e = document.activeElement;
      return { id: e?.id ?? "", value: window.__valueOf(e) ?? null, at: e?.selectionStart ?? -1, to: e?.selectionEnd ?? -1 };
    })()`);
    // Reads until it is right or the time is up; what was read last.
    const settled = async (read, right, ms = 5000) => {
      const end = Date.now() + ms;
      let got = await read();
      while (!right(got) && Date.now() < end) {
        await sleep(50);
        got = await read();
      }
      return got;
    };
    const heldOnce = (page, right) => settled(() => held(page), right);
    // Shift in the middle of a composition, as a browser tells it that does not count it to that,
    // and the app at work before the letter comes.
    const shiftBetween = async (page) => {
      await page.eval(`document.activeElement.dispatchEvent(new KeyboardEvent("keydown",
        { key: "Shift", code: "ShiftLeft", keyCode: 16, which: 16, shiftKey: true, bubbles: true, cancelable: true })); true`);
      for (const x of [300, 500, 700]) await page.cmd("Input.dispatchMouseEvent", { type: "mouseMoved", x, y: 200 });
      await frames(page);
    };
    const compositions = (page) => page.eval("window.__composed.splice(0).join(' ')");
    const boxText = async (page) => (await page.text()).split("3 Message").at(-1) ?? "";
    const clearDraft = async (page) => {
      await page.key("c", "KeyC", 67, 2);
      await frames(page);
    };

    const desk = await openDesk("desk-typing");
    const calm = await desk.fieldState();
    const calmCursor = await desk.gridCursor();
    ok("typing on a computer: the invisible field has the focus with the message box, lies over it, and takes no click",
      calm.visible && calm.overlay && !calm.overlayFocused && calm.pointerEvents === "none" && calm.mountedCount === 1 &&
      calm.activeId === "field-text" && calm.passwordCount === 0 && calmCursor?.count === 1 &&
      calm.rect.width > 100 && calm.rect.height > 10,
      `visible=${calm.visible}, events=${calm.pointerEvents}, active=${calm.activeId}, mounted=${calm.mountedCount}, cursor=${calmCursor?.count}, ${Math.round(calm.rect?.width)}x${Math.round(calm.rect?.height)}`);

    // "café", with the accent shown while it waits for its letter, and Enter at once.
    await desk.type("caf");
    await deadKey(desk);
    await shown(desk, "´");
    await desk.waitText("caf´", 3000);
    const waiting = await heldOnce(desk, (field) => field.value === "caf´");
    await composed(desk, "é");
    await desk.key("Enter", "Enter", 13);
    const sentAccent = await desk.waitFor((t) => t.split("3 Message")[0].includes("café"), "café sent", 5000);
    const afterAccent = await heldOnce(desk, (field) => field.value === "");
    ok("typing on a computer: dead keys show the accent, make the letter, and an Enter right after sends it whole",
      waiting.value === "caf´" && sentAccent && !(await desk.text()).includes("caf´") &&
      afterAccent.id === "field-text" && afterAccent.value === "",
      `waiting=${JSON.stringify(waiting.value)}, sent=${sentAccent}, after=${JSON.stringify(afterAccent.value)}/${afterAccent.id}`);

    // An input method: the word changes while it is composed, and the Enter that takes a
    // candidate is the input method's.
    await desk.type("a ");
    await shown(desk, "に");
    await shown(desk, "にほ");
    await shown(desk, "にほん");
    await desk.cmd("Input.dispatchKeyEvent",
      { type: "rawKeyDown", key: "Enter", code: "Enter", windowsVirtualKeyCode: 229, nativeVirtualKeyCode: 229 });
    await composed(desk, "日本");
    const candidate = await heldOnce(desk, (field) => field.value === "a 日本");
    await desk.type("!");
    const exclaimed = await heldOnce(desk, (field) => field.value === "a 日本!");
    await drawn(desk, inBox(/a 日\s*本\s*!/), "the composed word in the box");
    const composedBox = await boxText(desk);
    const sentByEnter = /[日本にほん]/.test((await desk.text()).split("3 Message")[0]);
    ok("typing on a computer: an input method composes in the message box, and its Enter sends nothing",
      candidate.value === "a 日本" && exclaimed.value === "a 日本!" &&
      /a 日\s*本\s*!/.test(composedBox) && !sentByEnter,
      `candidate=${JSON.stringify(candidate.value)}, then=${JSON.stringify(exclaimed.value)}, box=${JSON.stringify(composedBox.slice(0, 60))}, sent=${sentByEnter}`);
    await clearDraft(desk);
    const cleared = await heldOnce(desk, (field) => field.value === "");

    // What the browser could do in a field of its own: nothing of it happens. (Cut in one go
    // with the selection, before the app has taken that back; undo right after an accent, the one
    // thing that the browser itself has typed there.)
    await desk.type("draft");
    await heldOnce(desk, (field) => field.value === "draft");
    const chord = async (key, code, keyCode, ...commands) => {
      const common = { key, code, windowsVirtualKeyCode: keyCode, nativeVirtualKeyCode: keyCode, modifiers: 4 };
      await desk.cmd("Input.dispatchKeyEvent", { type: "rawKeyDown", commands, ...common });
      await desk.cmd("Input.dispatchKeyEvent", { type: "keyUp", ...common });
      await frames(desk);
      return held(desk);
    };
    const chords = [
      await chord("a", "KeyA", 65, "selectAll"),
      await chord("x", "KeyX", 88, "selectAll", "cut"),
      await chord("Backspace", "Backspace", 8, "deleteToBeginningOfLine"),
      await chord("ArrowLeft", "ArrowLeft", 37, "moveToBeginningOfLine"),
    ];
    await accent(desk, "´", "é");
    const kept = await heldOnce(desk, (field) => field.value === "drafté");
    const undone = await chord("z", "KeyZ", 90, "undo");
    await drawn(desk, inBox(/drafté/), "the accent after the draft");
    ok("typing on a computer: the browser's own select all, cut, undo and delete do nothing in the field, and an accent after them goes to the caret",
      cleared.value === "" && chords.every((c) => c.value === "draft" && c.at === 5 && c.to === 5) &&
      kept.value === "drafté" && undone.value === "drafté" && (await boxText(desk)).includes("drafté"),
      `cleared=${JSON.stringify(cleared.value)}, chords=${chords.map((c) => `${c.value}@${c.at}-${c.to}`)}, then=${JSON.stringify(kept.value)}, undo=${JSON.stringify(undone.value)}`);

    // Clicks, the emoji picker and a popup: the field has the focus again, and only one control
    // is in the page.
    const g = await desk.geometry();
    await desk.click(g.term.left + g.columns * 0.6 * g.cellW, g.term.top + g.rows * 0.4 * g.cellH);
    const inMessages = await settled(() => desk.fieldState(), (field) => field.mountedCount === 0);
    const title = await desk.find("3 Message");
    await desk.click(title[0], title[1] + g.cellH);
    const clickedBack = await heldOnce(desk, (field) => field.id === "field-text");
    await desk.eval("document.activeElement.blur(); true");
    // The page's own focus got lost, and nothing changes in the app: the click brings it back.
    await desk.click(title[0], title[1] + g.cellH);
    const clickedAgain = await heldOnce(desk, (field) => field.id === "field-text");
    await desk.key("e", "KeyE", 69, 1);
    const inEmoji = await heldOnce(desk, (field) => field.id === "emoji-search");
    await desk.key("Escape", "Escape", 27);
    const afterEmoji = await heldOnce(desk, (field) => field.id === "field-text");
    await desk.key("p", "KeyP", 80, 2);
    await desk.waitText("Command palette", 5000);
    await heldOnce(desk, (field) => field.id === "field-line");
    await accent(desk, "¨", "ü");
    const inPalette = await settled(() => desk.fieldState(), (field) => field.line?.value === "ü");
    await desk.key("Escape", "Escape", 27);
    await desk.waitGone("Command palette", 5000);
    const afterPalette = await heldOnce(desk, (field) => field.id === "field-text" && field.value === "drafté");
    // The app has taken a dead key (Alt with it), the browser begins its accent all the same and
    // never says that it is over. After a click elsewhere and back the field is as new: an emoji
    // of the system's comes in without a key.
    await deadKey(desk, "Equal", 1);
    await desk.eval(`document.activeElement.dispatchEvent(new CompositionEvent("compositionstart", { bubbles: true })); true`);
    await desk.click(g.term.left + g.columns * 0.6 * g.cellW, g.term.top + g.rows * 0.4 * g.cellH);
    await heldOnce(desk, (field) => field.id === "");
    await desk.click(title[0], title[1] + g.cellH);
    await heldOnce(desk, (field) => field.id === "field-text");
    await composed(desk, "😀");
    const inserted = await heldOnce(desk, (field) => field.value?.includes("😀"));
    ok("typing on a computer: after an accent that nobody wanted and that never ended, an emoji of the system's still comes in",
      inserted.value?.replace("😀", "") === "drafté", `box=${JSON.stringify(inserted.value)}`);
    ok("typing on a computer: the field follows the app through clicks, the emoji picker and the palette",
      inMessages.activeId === "" && inMessages.mountedCount === 0 && clickedBack.id === "field-text" &&
      clickedAgain.id === "field-text" && inEmoji.id === "emoji-search" && afterEmoji.id === "field-text" &&
      inPalette.activeId === "field-line" && inPalette.mountedCount === 1 && inPalette.line?.value === "ü" &&
      afterPalette.id === "field-text" && afterPalette.value === "drafté",
      `messages=${inMessages.activeId || "-"}/${inMessages.mountedCount}, back=${clickedBack.id}, again=${clickedAgain.id}, emoji=${inEmoji.id}, closed=${afterEmoji.id}, palette=${inPalette.activeId}/${JSON.stringify(inPalette.line?.value)}, then=${afterPalette.id}/${JSON.stringify(afterPalette.value)}`);
    await clearDraft(desk);

    // A long draft: the field has the part around the caret, and nothing is lost of the rest.
    const pasteInto = (page, text) => page.eval(`(() => {
      const data = new DataTransfer();
      data.setData("text/plain", ${JSON.stringify(text)});
      const event = new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true });
      (document.activeElement ?? document.body).dispatchEvent(event);
      return event.defaultPrevented; })()`);
    const lines = Array.from({ length: 400 }, (_, i) => `Zeile ${i}: Grüße aus Köln, viele Wörter.`);
    const long = lines.join("\n");
    await heldOnce(desk, (field) => field.value === "");
    const pasteTaken = await pasteInto(desk, long);
    await heldOnce(desk, (field) => field.value?.endsWith("Wörter."));
    for (let i = 0; i < 30; i++) await desk.key("ArrowUp", "ArrowUp", 38);
    await desk.key("Home", "Home", 36);
    await heldOnce(desk, (field) => field.value?.startsWith("Zeile 369:", field.at));
    await compositions(desk);
    await deadKey(desk);
    await shown(desk, "`");
    await heldOnce(desk, (field) => field.value?.[field.at - 1] === "`");
    await shiftBetween(desk);
    await shown(desk, "À");
    await composed(desk, "À");
    const partly = await heldOnce(desk, (field) => field.value?.[field.at - 1] === "À");
    const partlyMade = await compositions(desk);
    await drawn(desk, inBox(/ÀZeile 369: Grüße/), "the accent in the long draft");
    const longScreen = await boxText(desk);
    await desk.key("Enter", "Enter", 13);
    const longSent = await desk.waitFor((t) => t.split("3 Message")[0].includes("Zeile 399"), "the long draft sent", 8000);
    const afterLong = await heldOnce(desk, (field) => field.value === "");
    // The whole text that was sent: the message, copied.
    await desk.eval(`Object.defineProperty(navigator, "clipboard", { configurable: true,
      value: { writeText: (text) => { window.__copied = text; return Promise.resolve(); } } }); true`);
    const sentAt = await desk.find("Zeile 398");
    if (sentAt) await desk.click(sentAt[0], sentAt[1]);
    await settled(() => held(desk), (field) => field.id === "");
    await desk.key("c", "KeyC", 67, 0, "c");
    const copied = await settled(() => desk.eval("window.__copied ?? ''"), (text) => text !== "");
    const meant = lines.map((line, i) => (i === 369 ? `À${line}` : line)).join("\n");
    let same = 0;
    while (same < meant.length && copied[same] === meant[same]) same++;
    ok("typing on a computer: in a long draft the field holds the part around the caret, an accent goes to its place, also with a Shift before its letter, and nothing of the rest is lost",
      pasteTaken && partly.value.length < 3000 && partly.value.startsWith("ÀZeile 369:", partly.at - 1) && partlyMade === "( À)" &&
      /ÀZeile 369: Grüße/.test(longScreen) && longSent && afterLong.value === "" && copied === meant,
      `pasted=${pasteTaken}, held=${partly.value.length} of ${long.length}, at=${JSON.stringify(partly.value.slice(partly.at - 1, partly.at + 10))}, composed=${JSON.stringify(partlyMade)}, sent=${longSent}, left=${afterLong.value?.length}, copied=${copied.length} of ${meant.length}, the same up to ${same}`);
    await closePage(desk);

    // A password: accents too, and nothing of it is ever in the page.
    {
      const login = await openPage("desk-login");
      await login.navigate(pageUrl);
      await login.waitText("Log in to Matrix", 20000);
      const label = await login.find("Password");
      const cell = (await login.geometry()).cellW;
      await login.click(label[0] + 14 * cell, label[1]);
      await heldOnce(login, (field) => field.id === "field-secret");
      // How many characters the app shows as dots.
      const dots = async () => ((await login.text()).split("\n").find((row) => row.includes("Password")) ?? "").split("•").length - 1;
      const dotsOnce = async (count) => {
        for (let i = 0; i < 100 && (await dots()) !== count; i++) await sleep(50);
        await frames(login);
        return dots();
      };
      const empty = [await held(login)];
      await login.type("se");
      await dotsOnce(2);
      await compositions(login);
      await deadKey(login);
      await shown(login, "´");
      await shiftBetween(login);
      const accentWaits = await dotsOnce(2);
      await shown(login, "É");
      await composed(login, "É");
      await login.type("2");
      const typed = await dotsOnce(4);
      empty.push(await held(login));
      const made = await compositions(login);
      // What a password manager does: the browser fills the field, and says so.
      await login.eval(`(() => {
        const field = document.activeElement;
        field.value = "savedpassword";
        field.dispatchEvent(new InputEvent("input", { inputType: "insertReplacementText", data: "savedpassword", bubbles: true }));
        field.value = "savedpassword";
        field.dispatchEvent(new Event("input", { bubbles: true }));
        return true; })()`);
      const filled = await dotsOnce(4);
      empty.push(await held(login));
      await shown(login, "に");
      await composed(login, "日本");
      await login.key("Backspace", "Backspace", 8);
      const composedDots = await dotsOnce(5);
      empty.push(await held(login));
      // It is one input, and says to the browser and to password managers what it is not.
      const kind = await login.eval(`(() => { const e = document.activeElement;
        const marks = ["autocomplete", "data-1p-ignore", "data-lpignore", "data-bwignore", "data-form-type"];
        return [e.type, ...marks.map((name) => String(e.getAttribute(name))),
          document.querySelectorAll("#field input, #field textarea").length].join(); })()`);
      const reads = await login.eval("window.__secretReads");
      ok("typing on a computer: a password takes accents, also with a Shift before the letter, the field for it is always empty and never read, and what the browser fills in is dropped",
        empty.every((field) => field.id === "field-secret" && field.value === "") && accentWaits === 2 && typed === 4 &&
        made === "( É)" && filled === 4 && composedDots === 5 && kind === "password,off,,true,true,other,1" && reads === 0,
        `field=${empty.map((field) => `${field.id}/${field.value?.length}`)}, dots=${[accentWaits, typed, filled, composedDots]}, composed=${JSON.stringify(made)}, kind=${kind}, reads=${reads}`);

      // An accent waits for its letter in the name when the app goes to the password, as when a
      // window opens by itself: the browser ends it in the field that is left, and it stays there.
      const user = await login.find("Username");
      await login.click(user[0] + 14 * cell, user[1]);
      await heldOnce(login, (field) => field.id === "field-line");
      await login.type("ann");
      await deadKey(login);
      await shown(login, "´");
      await login.waitText("ann´", 5000);
      await compositions(login);
      await login.eval(`document.activeElement.dispatchEvent(new KeyboardEvent("keydown",
        { key: "Tab", code: "Tab", keyCode: 9, which: 9, bubbles: true, cancelable: true })); true`);
      const inPassword = await heldOnce(login, (field) => field.id === "field-secret");
      const endedThere = await compositions(login);
      await login.type("3");
      const dotsAfter = await dotsOnce(6);
      const nameKept = await login.waitText("ann´", 5000);
      ok("typing on a computer: an accent that waits in one field when the app goes to the password stays out of that",
        inPassword.id === "field-secret" && inPassword.value === "" && endedThere === "´)" && dotsAfter === 6 && nameKept,
        `then=${inPassword.id || "-"}/${inPassword.value?.length}, ended=${JSON.stringify(endedThere)}, dots=${dotsAfter}, name kept=${nameKept}`);
      await closePage(login);
    }

    // Who types no accent notices nothing: the same keys, clicks and pastes with the field and
    // without it (mr.text_field=never) give the same screen, the same text and the same caret.
    {
      const pages = [await openDesk("desk-never", "never"), await openDesk("desk-auto")];
      let seed = 20261225;
      const below = (n) => {
        seed ^= seed << 13; seed ^= seed >>> 17; seed ^= seed << 5;
        return (seed >>> 0) % n;
      };
      const named = [["Backspace", 8], ["ArrowLeft", 37], ["ArrowRight", 39], ["ArrowUp", 38], ["ArrowDown", 40],
        ["Home", 36], ["End", 35], ["Delete", 46], ["Escape", 27], ["Tab", 9], ["Enter", 13], ["PageUp", 33]];
      const geo = await pages[0].geometry();
      let wrong = null;
      let steps = 0;
      let typedInto = 0;
      // The clock in the status line may go on between the two.
      const screen = async (page) => (await page.text()).replace(/\b\d\d:\d\d\b/g, "--:--");
      for (; steps < 220 && !wrong; steps++) {
        const kind = below(20);
        let what;
        let act;
        if (kind < 10) {
          const ch = "abcdefghijklmnopqrstuvwxyz  .:/@"[below(32)];
          what = JSON.stringify(ch);
          act = (page) => page.type(ch);
        } else if (kind < 14) {
          const [key, code] = named[below(named.length)];
          const modifiers = below(6) === 0 ? 2 : below(6) === 0 ? 8 : 0;
          what = `${key}/${modifiers}`;
          act = (page) => page.key(key, key, code, modifiers, key === "Enter" && !modifiers ? "\r" : "");
        } else if (kind < 16) {
          // Not those that load the page anew, close it or open one.
          const ch = "abcdefghijkmopsuxyz"[below(19)];
          what = `ctrl-${ch}`;
          act = (page) => page.key(ch, `Key${ch.toUpperCase()}`, ch.toUpperCase().charCodeAt(0), 2);
        } else if (kind < 17) {
          const text = ["Grüße", "zwei\nZeilen", "https://example.org/a "][below(3)];
          what = `paste ${JSON.stringify(text)}`;
          act = (page) => pasteInto(page, text);
        } else {
          const [column, row] = [below(geo.columns), below(geo.rows)];
          what = `click ${column},${row}`;
          act = (page) => page.click(geo.term.left + (column + 0.5) * geo.cellW, geo.term.top + (row + 0.5) * geo.cellH);
        }
        for (const page of pages) await act(page);
        for (const page of pages) await frames(page);
        let a = "";
        let b = "";
        let [ca, cb] = [null, null];
        for (let look = 0; look < 40; look++) {
          [a, b] = [await screen(pages[0]), await screen(pages[1])];
          [ca, cb] = [await pages[0].gridCursor(), await pages[1].gridCursor()];
          if (a === b && ca?.x === cb?.x && ca?.y === cb?.y) break;
          await sleep(100);
        }
        if (a !== b || ca?.x !== cb?.x || ca?.y !== cb?.y) {
          const rows = a.split("\n").map((row, i) => [row, b.split("\n")[i]]).filter(([x, y]) => x !== y).slice(0, 3);
          wrong = `step ${steps} (${what}): cursor ${ca?.x},${ca?.y} and ${cb?.x},${cb?.y}, rows ${JSON.stringify(rows)}`;
        }
        const field = await held(pages[1]);
        if (field.id.startsWith("field-") && field.value) typedInto++;
      }
      const never = await pages[0].fieldState();
      ok("typing on a computer: keys, clicks and pastes do the same with the field as without it (mr.text_field=never)",
        !wrong && !never.visible && never.mountedCount === 0 && typedInto > 60,
        wrong ?? `${steps} steps, ${typedInto} with text in the field, never: ${never.visible ? "shown" : "no field"}`);
      for (const page of pages) await closePage(page);
    }

    // On a Mac Option with E, U, I or N begins an accent where text is typed, and is the shortcut
    // it was in the room list and where the user has bound the key.
    {
      const MAC = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/159.0.0.0 Safari/537.36";
      const mac = await openDesk("desk-mac", null, MAC);
      const option = (code) => deadKey(mac, code, 1);
      await option("KeyN");
      await shown(mac, "˜");
      await composed(mac, "ñ");
      const typed = await heldOnce(mac, (field) => field.value === "ñ");
      // The room list: not in the field until something is typed into its filter.
      await clearDraft(mac);
      const rooms = await mac.find("1 Rooms") ?? await mac.find("Rooms");
      await mac.click(rooms[0], rooms[1]);
      const inRooms = await heldOnce(mac, (field) => field.id === "");
      await option("KeyE");
      const pickerOpen = await mac.eval(`new Promise((done) => { const t0 = Date.now(); const look = () =>
        !document.getElementById("emoji-overlay").hidden ? done(true) : Date.now() - t0 > 3000 ? done(false) : setTimeout(look, 30); look(); })`);
      // The picker is for the message box and goes back there.
      await mac.key("Escape", "Escape", 27);
      await heldOnce(mac, (field) => field.id === "field-text");
      await mac.click(rooms[0], rooms[1]);
      await heldOnce(mac, (field) => field.id === "");
      await mac.type("d");
      const filtering = await heldOnce(mac, (field) => field.id === "field-line" && field.value === "d");
      await mac.key("Backspace", "Backspace", 8);
      const emptied = await heldOnce(mac, (field) => field.id === "");
      ok("typing on a Mac: Option-N begins an accent in the message box, and Option-E is the emoji picker's key in the room list while its filter has no text",
        typed.value === "ñ" && inRooms.id === "" && pickerOpen && filtering.id === "field-line" && filtering.value === "d" &&
        emptied.id === "",
        `box=${JSON.stringify(typed.value)}, rooms=${inRooms.id || "-"}, picker=${pickerOpen}, filter=${filtering.id || "-"}/${JSON.stringify(filtering.value)}, emptied=${emptied.id || "-"}`);

      // Bound by the user to something else in the key editor, Option-E is that in the message
      // box too, and what the system composes from it comes nowhere.
      await mac.key("Escape", "Escape", 27);
      const box = await mac.find("3 Message");
      await mac.click(box[0], box[1]);
      await heldOnce(mac, (field) => field.id === "field-text");
      await clearDraft(mac);
      await heldOnce(mac, (field) => field.value === "");
      await mac.key("p", "KeyP", 80, 2);
      await mac.waitText("Command palette", 5000);
      await mac.type("key bindings");
      await heldOnce(mac, (field) => field.value === "key bindings");
      await frames(mac);
      await mac.key("Enter", "Enter", 13);
      const editorOpen = await mac.waitText("Enter rebind", 5000);
      await sleep(WINDOW_READ);
      // The first row, which is chosen when the editor opens, is "Next pane".
      await mac.key("Enter", "Enter", 13);
      const asksKey = await mac.waitText("Press new key", 5000);
      await option("KeyE");
      await drawn(mac, (t) => t.includes("Enter replace") || t.includes("Bound Alt-E"), "the answer to the new key");
      if ((await mac.text()).includes("Enter replace")) await mac.key("Enter", "Enter", 13);
      const boundIt = await mac.waitText("Bound Alt-E to Next pane", 3000);
      await mac.key("Escape", "Escape", 27);
      await mac.waitGone("Key bindings", 5000);
      await mac.click(box[0], box[1]);
      await mac.type("caf");
      await heldOnce(mac, (field) => field.value === "caf");
      await option("KeyE");
      // The key has gone to the next pane, and the field with it: where nothing has the focus the
      // browser may refuse to compose.
      await shown(mac, "´").catch(() => {});
      await composed(mac, "é").catch(() => {});
      const nextPane = await heldOnce(mac, (field) => field.id === "");
      await drawn(mac, inBox(/caf/), "the letters before the bound key");
      const boundScreen = await boxText(mac);
      await mac.click(box[0], box[1]);
      const boundBox = await heldOnce(mac, (field) => field.id === "field-text");
      ok("typing on a Mac: Option-E that the user has bound does that in the message box too, and types nothing",
        editorOpen && asksKey && boundIt && nextPane.id === "" && boundScreen.includes("caf") && !boundScreen.includes("café") &&
        boundBox.id === "field-text" && boundBox.value === "caf",
        `editor=${editorOpen}/${asksKey}/${boundIt}, then=${nextPane.id || "no field"}, box=${JSON.stringify(boundBox.value)}/${boundBox.id}`);
      await closePage(mac);
    }
  } finally {
    for (const page of opened) await page.close().catch(() => {});
  }
}

// --- A key that is held down --------------------------------------------------------
// The browser presses it again and again, and says that it is held. It does once what it does:
// the window that it opened stays open, and a call opens in one tab.
export async function heldKeys() {
  const its = throwaway("hk");
  try {
    const a = await its.register("a");
    const id = await needRoom(a.access_token, "Held Keys");
    const member = encodeURIComponent(`_${a.user_id}_${a.device_id}_m.call`);
    need("a call", await ask("PUT", `rooms/${encodeURIComponent(id)}/state/m.call.member/${member}`,
      a.access_token, {
        application: "m.call", call_id: "", scope: "m.room", device_id: a.device_id,
        created_ts: Date.now(), expires: 3600000,
        focus_active: { type: "livekit", focus_selection: "oldest_membership" },
        foci_preferred: [{ type: "livekit", livekit_service_url: "https://livekit.example.org" }],
      }));
    await its.inPage("held-keys", async (page) => {
      await its.login(page, a);
      await page.waitText("Held Keys", 90000);
      const offered = await page.waitText("Set up recovery", 30000);
      await sleep(1000);
      await page.key("Escape", "Escape", 27);
      const ready = offered && (await page.waitGone("Set up recovery", 5000)) &&
        (await page.waitText("call in progress", 60000));
      ok("held-keys: the room with a call is open", ready, `offered=${offered}`);
      // To the messages.
      await page.key("2", "Digit2", 50, 1);
      await page.eval(`(() => {
        window.__opened = 0;
        window.open = () => { window.__opened += 1; return null; };
        return true;
      })()`);
      await page.hold("V", "KeyV", 86, 25, 8, "V");
      const opened = await until(() => page.eval("window.__opened > 0"), 20000);
      await sleep(2000);
      const times = await page.eval("window.__opened");
      const typed = (await page.text()).includes("VV");
      ok("held-keys: a held V opens the call once", opened && times === 1 && !typed, `opened=${times}, typed=${typed}`);
      for (const [name, code, keyCode, shows, modifiers, key] of [
        ["F2", "F2", 113, "Follow dark/light", 0, "F2"],
        ["F4", "F4", 115, "Invite someone", 0, "F4"],
        ["Ctrl-P", "KeyP", 80, "Command palette", 2, "p"],
      ]) {
        const seen = [];
        // An even and an odd number of times: a window that opens and closes is closed after one.
        for (const times of [24, 25]) {
          await page.hold(key, code, keyCode, times, modifiers);
          await sleep(500);
          seen.push((await page.text()).includes(shows));
          await page.key(key, code, keyCode, modifiers);
          seen.push(await page.waitGone(shows, 5000));
        }
        ok(`held-keys: the window that a held ${name} opens stays open, and closes with the next press`,
          seen.every(Boolean), JSON.stringify(seen));
      }
    }, [1280, 800]);
  } catch (error) {
    ok("held-keys: the check came to its end", false, error.message);
  } finally {
    await its.close();
  }
}
