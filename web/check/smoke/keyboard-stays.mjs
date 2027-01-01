// The phone's keyboard after a tap: what begins something to write opens it, what leaves the user in
// the message box leaves it as it is, and anything else closes it (web/src/field/focus.rs). It is
// open as long as the page's text field has the focus.

import { ok, sleep } from "./driver/run.mjs";
import { demoUrl, fits, Page } from "./driver/page.mjs";
import { findCenter, focusComposer, tapText, touchId } from "./driver/phone.mjs";

const OWN = "Good to know";
const OTHERS = "Morning! Is";

export async function keyboardAfterTaps() {
  const page = await Page.open("keyboard-after-taps", null, 390, 844);
  await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await page.size(390, 844, true);

  // Each case begins on a new page, with #rust open and the keyboard closed.
  const inRust = async () => {
    await page.navigate(demoUrl);
    await page.waitText("Rooms");
    await page.waitGeometry((g) => g.rows > 25 && fits(g));
    await tapText(page, "‹ Rooms");
    await page.waitText(" design");
    await tapText(page, " rust", 0, 25);
    await page.waitText(OWN);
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
  const keyboard = () => page.eval(`(() => {
    const el = document.activeElement;
    const open = el?.closest?.("#field") && el.getAttribute("inputmode") !== "none";
    return { open: open ? el.id : "", ...window.__keys };
  })()`);
  const write = async () => {
    await focusComposer(page);
    if ((await keyboard()).open !== "field-text") throw new Error("a tap into the message box opens no keyboard");
  };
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
  for (const [message, entry, shows] of [
    [OWN, "Edit", "Editing"], [OTHERS, "Reply ", "Replying"], [OTHERS, "Reply in thread", "Thread"],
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
      else await page.eval("document.activeElement?.blur()");
      await sleep(300);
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
  const inDesign = () => page.waitText("#design", 5000);
  for (const [what, tap, shows = async () => true] of [
    ["a message", () => tapText(page, OTHERS)],
    ["nothing", async () => {
      const [x, y] = await findCenter(page, "3 Message");
      await page.tap(x, y - (await page.geometry()).cellH, touchId());
    }],
    ["a message's menu", () => press(OTHERS)],
    ["a room", async () => {
      await tapText(page, "‹ Rooms");
      await page.waitText(" design");
      await sleep(300);
      await tapText(page, " design", 0, 25);
    }, inDesign],
    // (Of the row above the chat, where a room is its first letter and what is new there.)
    ["a room of the row", () => tapText(page, "D ⁵"), inDesign],
  ]) {
    for (const open of [true, false]) {
      await inRust();
      if (open) await write();
      await sleep(300);
      const before = await keyboard();
      await tap();
      const there = await shows();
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
  await page.close();
}
