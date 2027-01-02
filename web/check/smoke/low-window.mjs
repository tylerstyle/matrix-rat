// A window with more fields and buttons than a phone on its side has rows for above its keyboard: a
// swipe brings the others into sight, and typing brings back the field it is for
// (engine/src/scroll/controls.rs). It stays there, also where the swipe was quick and still goes on by
// itself: a word that is dictated, swiped or picked comes without a key that would end that, and a tap
// on the page's own field is none on the grid.

import { ok, sleep } from "./driver/run.mjs";
import { demoUrl, fits, Page } from "./driver/page.mjs";

const BUTTON = "Create room";
// Longer than any swipe goes on by itself.
const SWIPE_IS_OVER = 2500;
// Pixels in a millisecond: a slower one ends with the finger (MIN_GLIDE_VELOCITY in
// web/src/pointer/touch.rs, and a bit).
const QUICK = 0.3;

// A phone with the window for a new room open, on its side and `height` pixels high. `at`: the middle of
// its grid.
async function lowWindow(page, height) {
  await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await page.size(390, 844, true);
  await page.navigate(demoUrl);
  await page.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on a phone");
  await page.waitGeometry((x) => x.rows > 25 && fits(x));
  await page.pressBar("palette", 950);
  await page.waitText("Command palette", 5000);
  await sleep(80);
  await page.cmd("Input.insertText", { text: "create a room" });
  await page.waitText("Create a room…", 5000);
  await page.key("Enter", "Enter", 13);
  const opened = await page.waitText(BUTTON, 5000);
  await page.size(844, height, true);
  const low = await page.waitGeometry((x) => x.rows > 0 && x.rows < 12 && fits(x));
  await sleep(200);
  const at = { x: low.term.left + low.columns * low.cellW / 2, y: low.term.top + low.rows * low.cellH / 2 };
  return { opened, low, at };
}

// A swipe to the end of the window that goes on by itself: its speed.
async function quickSwipe(page, { low, at }) {
  let speed = 0;
  for (let tries = 0; speed <= QUICK && tries < 5; tries += 1) {
    const began = performance.now();
    await page.swipe(at.x, at.y + low.cellH, at.y - 3 * low.cellH, 2, 960 + tries);
    speed = (4 * low.cellH) / (performance.now() - began);
  }
  return speed;
}

export async function swipeInALowWindow() {
  await typingInALowWindow();
  await tappingOnTheField();
}

async function typingInALowWindow() {
  const page = await Page.open("low-window", null, 390, 844);
  try {
    const shown = await lowWindow(page, 150);
    const { opened, low, at } = shown;
    const see = async () => {
      const text = await page.text();
      return {
        name: text.includes("Name"), button: text.includes(BUTTON),
        typing: await page.eval("document.activeElement?.id ?? ''"),
      };
    };
    const before = await see();
    let swipes = 0;
    let after = before;
    while (!after.button && swipes < 6) {
      await page.swipe(at.x, at.y + low.cellH, at.y - low.cellH, 6, 951 + swipes);
      swipes += 1;
      await sleep(150);
      after = await see();
    }
    await page.cmd("Input.insertText", { text: "Rats" });
    const back = await page.waitText("Rats", 5000);
    ok("low-window: on a phone on its side a swipe brings the button of a new room into sight, and typing the field",
      opened && before.name && !before.button && after.button && after.typing === before.typing && back,
      JSON.stringify({ rows: low.rows, before, swipes, after, back }));

    const speed = await quickSwipe(page, shown);
    await page.cmd("Input.insertText", { text: " and mice" });
    await sleep(SWIPE_IS_OVER);
    const stays = (await page.text()).includes("Rats and mice");
    ok("low-window: what is typed ends a quick swipe, and its field stays in sight",
      speed > QUICK && stays, JSON.stringify({ pixelsPerMs: Number(speed.toFixed(2)), stays }));
  } finally {
    await page.close().catch(() => {});
  }
}

async function tappingOnTheField() {
  const page = await Page.open("low-window-field", null, 390, 844);
  try {
    await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
      source: "try { localStorage.setItem('mr.text_field', 'always'); } catch (_) {}",
    });
    // (The field has 52 pixels below the grid.)
    const shown = await lowWindow(page, 202);
    await page.cmd("Input.insertText", { text: "Rats" });
    const typed = await page.waitText("Rats", 5000);
    const field = await page.eval(`(() => {
      const r = document.getElementById("field-line").getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2, height: r.height };
    })()`);
    const speed = await quickSwipe(page, shown);
    await page.tap(field.x, field.y, 970);
    await sleep(SWIPE_IS_OVER);
    const stays = (await page.text()).includes("Rats");
    ok("low-window: a tap on the page's own field ends a quick swipe, and what it stands for stays in sight",
      typed && field.height > 0 && speed > QUICK && stays,
      JSON.stringify({ rows: shown.low.rows, typed, field, pixelsPerMs: Number(speed.toFixed(2)), stays }));
  } finally {
    await page.close().catch(() => {});
  }
}
