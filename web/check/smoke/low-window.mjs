// A window with more fields and buttons than a phone on its side has rows for above its keyboard: a
// swipe brings the others into sight, and typing brings back the field it is for
// (engine/src/scroll/controls.rs).

import { ok, sleep } from "./driver/run.mjs";
import { demoUrl, fits, Page } from "./driver/page.mjs";

const BUTTON = "Create room";

export async function swipeInALowWindow() {
  const page = await Page.open("low-window", null, 390, 844);
  try {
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
    await page.size(844, 150, true);
    const low = await page.waitGeometry((x) => x.rows > 0 && x.rows < 12 && fits(x));
    await sleep(200);
    const at = { x: low.term.left + low.columns * low.cellW / 2, y: low.term.top + low.rows * low.cellH / 2 };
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
  } finally {
    await page.close().catch(() => {});
  }
}
