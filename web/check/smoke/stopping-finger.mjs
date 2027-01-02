// A list that runs on by itself after a quick swipe, and the finger that stops it: that one aims at
// nothing. What lies under it by then is not opened by a tap, nor does a long press bring its menu. The
// next finger counts again, and so does one that comes down where nothing runs (the key bar).
// (`TouchGesture::only_stops` in web/src/pointer/touch.rs)

import { ok, sleep } from "./driver/run.mjs";
import { demoUrl, fits, Page } from "./driver/page.mjs";
import { touchId } from "./driver/phone.mjs";

const WINDOW = "Command palette";

export async function aFingerThatStops() {
  const page = await Page.open("stopping-finger", null, 390, 844);
  try {
    await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await page.size(390, 844, true);
    await page.navigate(demoUrl);
    await page.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on a phone");
    const geo = await page.waitGeometry((x) => x.rows > 25 && fits(x));
    const at = { x: geo.term.left + geo.columns * geo.cellW / 2, y: geo.term.top + geo.rows * geo.cellH / 2 };

    // The window with the longest list of all: every row does something and closes it.
    const open = async () => {
      let isOpen = (await page.text()).includes(WINDOW);
      for (let tries = 0; !isOpen && tries < 3; tries += 1) {
        // (A tap that did count may have opened another window instead.)
        if (tries > 0) await page.key("Escape", "Escape", 27);
        await page.pressBar("palette", touchId());
        isOpen = await page.waitText(WINDOW, 3000);
      }
      if (!isOpen) throw new Error("no palette");
      await sleep(900);
    };
    // A quick swipe there and back as often as it takes: does the list run after it? `touch` comes
    // down then. What the list showed as it did, and a while later.
    const whileItRuns = async (touch) => {
      for (let tries = 0; tries < 6; tries += 1) {
        await open();
        const way = tries % 2 === 0 ? -1 : 1;
        await page.swipe(at.x, at.y - way * 4 * geo.cellH, at.y + way * 4 * geo.cellH, 3, touchId());
        const first = await page.text();
        await sleep(60);
        const second = await page.text();
        await touch();
        await sleep(100);
        const stopped = await page.text();
        await sleep(400);
        const later = await page.text();
        if (first !== second) return { tries, open: stopped.includes(WINDOW) && later.includes(WINDOW), still: stopped === later };
      }
      return { tries: "the list never ran" };
    };

    const tap = await whileItRuns(() => page.tap(at.x, at.y, touchId()));
    const held = await whileItRuns(() => page.longPress(at.x, at.y, 650, touchId()));
    ok("stopping-finger: a finger that stops a list that runs by itself does nothing else, as a tap or held",
      tap.open && tap.still && held.open && held.still, JSON.stringify({ tap, held }));

    await open();
    await page.tap(at.x, at.y, touchId());
    const taken = await page.waitGone(WINDOW, 5000);
    ok("stopping-finger: the next tap on the list is one again", taken);
  } finally {
    await page.close().catch(() => {});
  }
}
