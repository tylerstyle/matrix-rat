// A phone that is turned while its keyboard is open, by the sizes that the page is told of then. An
// iPhone's keyboard sends its letters as a real one does, so what Enter does there depends on
// whether the page knows of the open keyboard (web/src/viewport.rs, web/src/field/routing.rs).

import { ok, sleep } from "./driver/run.mjs";
import { demoUrl, fits, Page } from "./driver/page.mjs";
import { focusComposer } from "./driver/phone.mjs";

const SCREEN = { screenWidth: 402, screenHeight: 874 };

// The demo on an iPhone's screen: `size` is what the keyboard and a turn leave of the page.
async function phone(name) {
  const page = await Page.open(name, null, 402, 812);
  await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  const size = (width, height) => page.cmd("Emulation.setDeviceMetricsOverride", {
    width, height, ...SCREEN, deviceScaleFactor: 1, mobile: true,
  });
  await size(402, 812);
  await page.navigate(demoUrl);
  await page.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on a phone to turn");
  await page.waitGeometry((x) => x.rows > 25 && fits(x));
  await focusComposer(page);
  // What takes the focus from the field closes a phone's keyboard, and giving it back opens it.
  await page.eval(`(() => {
    window.__lost = 0;
    document.getElementById("field-text").addEventListener("blur", () => { window.__lost += 1; });
  })()`);
  return { page, size };
}

const look = (page) => page.eval(`(() => ({
  text: document.getElementById("field-text").value,
  typing: document.activeElement?.id === "field-text",
  lost: window.__lost,
  open: document.body.classList.contains("mr-kbd-open"),
  height: Math.round(document.body.getBoundingClientRect().height),
  width: Math.round(document.body.getBoundingClientRect().width),
}))()`);

// Types a letter and presses Enter, and says what became of the text. A page that sends it empties
// the field.
async function letterAndEnter(page) {
  await page.key("a", "KeyA", 65, 0, "a");
  await page.key("Enter", "Enter", 13, 0, "\r");
  await sleep(100);
  const now = await look(page);
  await page.eval("document.getElementById('field-text').select(); true");
  await page.key("Backspace", "Backspace", 8);
  await sleep(60);
  return now;
}

export async function enterOnATurnedPhone() {
  const { page, size } = await phone("turned-phone");
  try {
    // With the right sizes all the time, twice around.
    const seen = [];
    for (const [width, height] of [[402, 416], [874, 150], [402, 416], [874, 150], [402, 416]]) {
      await size(width, height);
      await page.waitGeometry((x) => x.rows > 0 && fits(x));
      seen.push({ at: `${width}x${height}`, ...(await letterAndEnter(page)) });
    }
    ok("a phone that is turned while its keyboard is open: Enter is a new line at every moment, and the message box keeps the keyboard",
      seen.every((s) => s.text === "a\n" && s.typing && s.open && s.lost === 0), JSON.stringify(seen));
    // The keyboard goes, and real keys say that there is another one.
    await size(402, 812);
    await page.waitGeometry((x) => x.rows > 25 && fits(x));
    const real = await letterAndEnter(page);
    ok("a phone whose keyboard is gone, with a real one: Enter sends",
      real.text === "" && real.typing && !real.open, JSON.stringify(real));
  } finally {
    await page.close().catch(() => {});
  }
}
