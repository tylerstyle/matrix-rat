// The phone's keyboard after a tap: what begins something to write opens it, what leaves the user in
// the message box leaves it as it is, and anything else closes it (web/src/field/focus.rs). It is
// open as long as the page's text field has the focus.

import { ok, sleep } from "./driver/run.mjs";
import { demoUrl, fits, Page } from "./driver/page.mjs";
import { findCenter, focusComposer, tapText, touchId } from "./driver/phone.mjs";

const OWN = "Good to know";
const OTHERS = "Morning! Is";
const PALETTE = "Command palette";
// What is begun in the message box, and the tap that gives it up.
const BEGUN = [["Editing", "✕"], ["Replying", "✕"], ["a.txt", "✕"], ["Thread reply", "← back"]];

export async function keyboardAfterTaps() {
  const page = await Page.open("keyboard-after-taps", null, 390, 844);
  await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await page.size(390, 844, true);

  const keyboard = () => page.eval(`(() => {
    const el = document.activeElement;
    const open = el?.closest?.("#field") && el.getAttribute("inputmode") !== "none";
    return { open: open ? el.id : "", ...window.__keys };
  })()`);
  // A new page, for each group of cases.
  const load = async () => {
    await page.navigate(demoUrl);
    await page.waitText("Rooms");
    await page.waitGeometry((g) => g.rows > 25 && fits(g));
    // How often the field gets the focus and loses it, and whether it gets it before the page is
    // through with the finger's leaving: iOS opens its keyboard for nothing later.
    await page.eval(`(() => {
      window.__keys = { inTap: 0, later: 0, lost: 0 };
      let tap = false;
      window.addEventListener("pointerup", () => { tap = true; }, true);
      window.addEventListener("pointerup", () => { tap = false; });
      const field = document.getElementById("field-text");
      field.addEventListener("focus", () => { window.__keys[tap ? "inTap" : "later"] += 1; });
      field.addEventListener("blur", () => { window.__keys.lost += 1; });
    })()`);
  };
  // #rust, with nothing begun in its message box and the keyboard closed: each case begins there.
  const inRust = async () => {
    for (const [begun, tap] of BEGUN) {
      if (!(await page.find(begun))) continue;
      await tapText(page, tap);
      if (!(await page.waitGone(begun, 5000))) throw new Error(`still there from the case before: ${begun}`);
    }
    await tapText(page, "‹ Rooms");
    await page.waitText(" design");
    await tapText(page, " rust", 0, 25);
    await page.waitText(OWN);
    await sleep(100);
    const now = await keyboard();
    if (now.open) throw new Error(`the keyboard is open in a room that was just opened: ${now.open}`);
  };
  const write = async () => {
    await focusComposer(page);
    if ((await keyboard()).open !== "field-text") throw new Error("a tap into the message box opens no keyboard");
  };
  // The phone's own key that closes its keyboard. (The next tap may be quicker than the app's own
  // beat: nothing waits here.)
  const putAway = () => page.eval("document.activeElement?.blur()");
  const press = async (words) => {
    const at = await findCenter(page, words);
    await page.longPress(at[0], at[1], 650, touchId());
  };
  const choose = async (message, entry) => {
    await press(message);
    if (!(await page.waitText(entry, 5000))) throw new Error(`no ${entry} in the menu`);
    await sleep(300);
    await tapText(page, entry);
  };
  const attach = async () => {
    await page.eval(`(() => {
      const data = new DataTransfer();
      data.items.add(new File(["some notes"], "a.txt", { type: "text/plain" }));
      const event = new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true });
      document.getElementById("field-text").dispatchEvent(event);
    })()`);
    if (!(await page.waitText("a.txt", 5000))) throw new Error("the file is not attached");
  };
  // What a case did to the focus since `from`, in words.
  const since = (from, now) =>
    `${now.open || "no field"}, focus ${now.inTap - from.inTap} in the tap, ${now.later - from.later} later, lost ${now.lost - from.lost}`;

  const opened = [];
  await load();
  for (const [message, entry, shows] of [
    [OWN, "Edit", "Editing"], [OTHERS, "Reply ", "Replying"], [OTHERS, "Reply in thread", "Thread reply"],
  ]) {
    await inRust();
    const before = await keyboard();
    await choose(message, entry);
    const there = await page.waitText(shows, 5000);
    await sleep(400);
    const now = await keyboard();
    opened.push({
      fits: there && !before.open && now.open === "field-text"
        && now.inTap - before.inTap === 1 && now.later === before.later && now.lost === before.lost,
      says: `${entry.trim()}: ${since(before, now)}`,
    });
  }
  ok("Edit and a reply out of a message's menu open the keyboard, once and within the tap",
    opened.every((one) => one.fits), opened.map((one) => one.says).join("; "));

  const kept = [];
  await load();
  for (const [what, prepare, tap, gone] of [
    ["the cross of a file", attach, () => tapText(page, "✕"), "a.txt"],
    ["the cross of a reply", () => choose(OTHERS, "Reply "), () => tapText(page, "✕"), "Replying"],
    ["the cross of a change", () => choose(OWN, "Edit"), () => tapText(page, "✕"), "Editing"],
    ["a reaction", async () => {}, () => tapText(page, "👍"), null],
  ]) {
    for (const open of [true, false]) {
      await inRust();
      await prepare();
      await sleep(300);
      if (open) await write();
      else await putAway();
      const before = await keyboard();
      await tap();
      const done = !gone || await page.waitGone(gone, 5000);
      await sleep(400);
      const now = await keyboard();
      kept.push({
        fits: done && !!before.open === open && now.open === before.open
          && now.inTap === before.inTap && now.later === before.later && now.lost === before.lost,
        says: `${what}, ${open ? "open" : "closed"} before: ${since(before, now)}`,
      });
    }
  }
  ok("a tap that leaves the user in the message box leaves the keyboard as it is",
    kept.every((one) => one.fits), kept.map((one) => one.says).join("; "));

  const closed = [];
  await load();
  for (const [what, tap, shows = async () => true] of [
    // (Of the row above the chat, where a room is its first letter and what is new there. That is
    // gone once it was opened, so these come first, and each has a room of its own.)
    ["a room of the row", (open) => tapText(page, open ? "D ⁵" : "B ²"),
      (open) => page.waitText(open ? "#design" : "The usual place?", 5000)],
    ["a message", () => tapText(page, OTHERS)],
    ["nothing", async () => {
      const [x, y] = await findCenter(page, "3 Message");
      await page.tap(x, y - (await page.geometry()).cellH, touchId());
    }],
    ["a message's menu, closed again", async () => {
      await press(OTHERS);
      await page.waitText("Reply in thread", 5000);
      await sleep(300);
      await tapText(page, "3 Message");
    }, () => page.waitGone("Reply in thread", 5000)],
    ["a room", async () => {
      await tapText(page, "‹ Rooms");
      await page.waitText(" design");
      await sleep(300);
      await tapText(page, " design", 0, 25);
    }, () => page.waitText("#design", 5000)],
  ]) {
    for (const open of [true, false]) {
      await inRust();
      if (open) await write();
      const before = await keyboard();
      await tap(open);
      const there = await shows(open);
      await sleep(500);
      const now = await keyboard();
      closed.push({
        fits: there && !!before.open === open && !now.open && now.inTap === before.inTap && now.later === before.later,
        says: `${what}, ${open ? "open" : "closed"} before: ${since(before, now)}`,
      });
    }
  }
  ok("a tap on a room, a message, its menu or nothing closes the keyboard and opens none",
    closed.every((one) => one.fits), closed.map((one) => one.says).join("; "));

  // The palette has a field of its own over the message box. From the key bar, with real touches.
  await load();
  const bar = async (key) => (await page.keybarState()).keys[key];
  const openPalette = async (at) => {
    await page.tap(at[0], at[1], touchId());
    if (!(await page.waitText(PALETTE, 5000))) throw new Error("the key bar opens no palette");
    await sleep(100);
    if ((await keyboard()).open !== "field-line") throw new Error("the palette has no keyboard");
  };
  const tapEsc = async () => {
    const at = await bar("esc");
    await page.tap(at[0], at[1], touchId());
  };
  // (The row of rooms lies beside the window, out of reach.)
  const tapBeside = () => tapText(page, "‹ Rooms");
  const goThere = [
    ["a tap on it", () => tapText(page, " design")],
    ["Go", () => page.eval(`document.getElementById("field-line").dispatchEvent(
      new InputEvent("beforeinput", { inputType: "insertLineBreak", cancelable: true, bubbles: true }))`)],
    ["↵ of the key bar", async () => {
      const at = await bar("enter");
      await page.tap(at[0], at[1], touchId());
    }],
  ];
  let seen = [];
  const look = async (what, wanted, shows) => {
    const there = await page.waitGone(PALETTE, 5000) && await page.waitText(shows, 5000);
    await sleep(400);
    const now = await keyboard();
    seen.push({ fits: there && now.open === wanted, says: `${what}: ${now.open || "no field"}` });
  };
  for (const open of [true, false]) {
    const before = open ? "open" : "closed";
    for (const [how, close] of [["Esc", tapEsc], ["a tap beside it", tapBeside]]) {
      await inRust();
      if (open) await write();
      await openPalette(await bar("palette"));
      await close();
      await look(`closed by ${how}, ${before} before`, open ? "field-text" : "", OWN);
    }
    for (const [how, go] of goThere) {
      await inRust();
      if (open) await write();
      await openPalette(await bar("palette"));
      await page.cmd("Input.insertText", { text: "desig" });
      await page.waitText(" design", 5000);
      await sleep(100);
      await go();
      await look(`a room by ${how}, ${before} before`, "", "New palette is up");
    }
  }
  ok("the palette leaves the keyboard as it was, and a room that is opened from it shows none",
    seen.every((one) => one.fits), seen.map((one) => one.says).join("; "));

  // More than once: the app's own beat, four times a second, may come between the two.
  seen = [];
  for (let i = 0; i < 4; i += 1) {
    await inRust();
    await write();
    const at = await bar("palette");
    await putAway();
    await openPalette(at);
    await tapEsc();
    await look("before the palette", "", OWN);

    await inRust();
    await write();
    await openPalette(at);
    const beside = await findCenter(page, "‹ Rooms");
    await putAway();
    await page.tap(beside[0], beside[1], touchId());
    await look("in the palette", "", OWN);
  }
  ok("a keyboard that was put away stays away when the palette closes, however quick the next tap is",
    seen.every((one) => one.fits), seen.map((one) => one.says).join("; "));

  // A real keyboard, whose keys come while nothing covers the page: a room that is opened has the
  // focus in its message box, so that an accent goes in at once. The phone's own keyboard is what
  // makes the page lower; what it sends, or sent before Android's Back closed it, counts for nothing.
  await load();
  seen = [];
  const openDesign = async (what, wanted) => {
    await openPalette(await bar("palette"));
    await page.key("d", "KeyD", 68, 0, "d");
    await page.cmd("Input.insertText", { text: "esig" });
    await page.waitText(" design", 5000);
    await sleep(100);
    await page.key("Enter", "Enter", 13);
    await look(what, wanted, "#design");
  };
  const own = async (open) => {
    await page.size(390, open ? 446 : 844, true);
    await page.waitGeometry((g) => (open ? g.rows < 30 : g.rows > 35) && fits(g));
    await sleep(300);
  };
  await inRust();
  await openDesign("a real one", "field-text");
  await page.cmd("Input.insertText", { text: "é voilà" });
  const accent = await page.waitText("é voilà", 5000);
  await page.clearField();
  await inRust();
  await write();
  await own(true);
  await openDesign("the phone's own", "");
  await inRust();
  await write();
  await page.key("a", "KeyA", 65, 0, "a");
  await own(false);
  const back = await keyboard();
  await tapText(page, "B ²");
  await look("the phone's own, after Back", "", "The usual place?");
  ok("at a real keyboard an opened room takes an accent at once, and the phone's own is not taken for one",
    accent && back.open === "field-text" && seen.every((one) => one.fits),
    `accent=${accent}, after Back=${back.open || "no field"}; ${seen.map((one) => one.says).join("; ")}`);
  await page.close();
}
