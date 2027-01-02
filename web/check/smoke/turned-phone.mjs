// A phone that is turned while its keyboard is open, by the sizes that the page is told of then. An
// iPhone's keyboard sends its letters as a real one does, so what Enter does there depends on
// whether the page knows of the open keyboard (web/src/viewport.rs, web/src/field/routing.rs).

import { ok, sleep } from "./driver/run.mjs";
import { demoUrl, fits, Page } from "./driver/page.mjs";
import { focusComposer, pollEval } from "./driver/phone.mjs";

const SCREEN = { screenWidth: 402, screenHeight: 874 };
const IPHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/27.4 Mobile/15E148 Safari/604.1";
// The page learns from a size that stayed for a moment, and looks every 250 ms.
const STAYS = 1000;

// The demo on an iPhone's screen, with the focus in the message box: `size` is what the keyboard
// and a turn leave of the page. It does not wait for the page to take it, as an iPhone's may know
// better.
async function phone(name, userAgent = "") {
  const page = await Page.open(name, null, 402, 812);
  await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  const size = (width, height) => page.cmd("Emulation.setDeviceMetricsOverride", {
    width, height, ...SCREEN, deviceScaleFactor: 1, mobile: true,
  });
  await size(402, 812);
  if (userAgent) await page.cmd("Emulation.setUserAgentOverride", { userAgent, platform: "iPhone" });
  await page.navigate(demoUrl);
  await page.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on a phone to turn");
  await page.waitGeometry((x) => x.rows > 25 && fits(x));
  await sleep(STAYS);
  await focusComposer(page);
  // What takes the focus from the field closes a phone's keyboard, and giving it back opens it. And
  // the sizes the field has with the focus: [of the page, its width, its height].
  await page.eval(`(() => {
    window.__lost = 0;
    window.__sizes = [];
    const text = document.getElementById("field-text");
    text.addEventListener("blur", () => { window.__lost += 1; });
    new ResizeObserver(() => {
      const at = text.getBoundingClientRect();
      if (document.activeElement === text) window.__sizes.push([Math.round(document.body.getBoundingClientRect().height), Math.round(at.width), Math.round(at.height)]);
    }).observe(text);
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
  box: Math.round(document.getElementById("field").getBoundingClientRect().bottom),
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
      // The picture of the size before fits, too: without the first two waits Enter could come before
      // the page knows of the keyboard, and would send.
      await page.waitSize(width, height);
      await pollEval(async () => (await look(page)).open, 5000);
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

// The sizes that an iPhone tells of, in their order: turned with its keyboard open it says from then
// on only what the strip beside a real keyboard takes (68 of 812, 68 of 402), and the whole
// keyboard lies over the page (web/src/viewport/after_turn.rs).
async function turnedAndBack({ page, size }) {
  const seen = [];
  const note = async (at) => seen.push({ at, ...(await letterAndEnter(page)) });
  await size(402, 416);
  await sleep(STAYS);
  await note("open");
  for (const height of [334, 6, 334, 110, 334]) {
    await size(874, height);
    await sleep(50);
  }
  await sleep(STAYS);
  await note("sideways");
  await size(402, 520);
  await sleep(50);
  await size(402, 744);
  await sleep(300);
  await note("back, the strip alone");
  await size(402, 416);
  await sleep(STAYS);
  await note("back");
  // The keyboard goes and leaves the focus in the field.
  await size(402, 812);
  await sleep(300);
  seen.push({ at: "gone with the focus in the field", ...(await look(page)) });
  await page.eval("document.activeElement.blur()");
  await size(402, 744);
  await sleep(300);
  seen.push({ at: "without the focus, the strip alone", ...(await look(page)) });
  await size(402, 812);
  await sleep(STAYS);
  seen.push({ at: "without the focus", ...(await look(page)) });
  await focusComposer(page);
  await size(402, 744);
  await sleep(300);
  await note("opened again, the strip alone");
  return seen;
}

const short = (seen) => JSON.stringify(seen.map((s) => [s.at, s.text, s.height, s.box, s.open, s.typing]));

export async function keyboardOfATurnedIphone() {
  const turned = await phone("turned-iphone", IPHONE);
  try {
    const { page } = turned;
    const seen = await turnedAndBack(turned);
    const at = (what) => seen.find((s) => s.at === what);
    const sizes = await page.eval("window.__sizes");
    ok("an iPhone that is turned with its keyboard open: the field over the message box never shrinks to nothing while it has the focus",
      sizes.length > 2 && sizes.every(([, width, height]) => width > 100 && height > 10), JSON.stringify(sizes));
    const typed = ["open", "sideways", "back, the strip alone", "back", "opened again, the strip alone"].map(at);
    ok("an iPhone that was turned with its keyboard open: Enter is a new line at every moment and at the next opening",
      typed.every((s) => s.text === "a\n" && s.typing && s.open), short(typed));
    const before = ["open", "sideways", "back, the strip alone", "back", "gone with the focus in the field"].map(at);
    ok("an iPhone that is turned with its keyboard open: the page never takes the focus from the message box, which would open the keyboard anew",
      before.every((s) => s.lost === 0), JSON.stringify(before.map((s) => [s.at, s.lost])));
    const covered = ["back, the strip alone", "opened again, the strip alone"].map(at);
    ok("an iPhone that was turned with its keyboard open: the message box stays above the whole keyboard where iOS tells only of a strip",
      covered.every((s) => s.height === 416 && s.box <= 416), short(covered));
    const whole = ["gone with the focus in the field", "without the focus"].map(at);
    ok("an iPhone whose keyboard has gone, with the focus or without it: the page is whole",
      whole.every((s) => s.height === 812 && !s.open), short(whole));
    const strip = at("without the focus, the strip alone");
    ok("an iPhone without a focus in a field: the page has the height that iOS tells of",
      strip.height === 744 && !strip.open, short([strip]));
    // A focus while the keyboard is there. The page looks every 250 ms anyway, so once proves little.
    const focused = await page.eval(`(async () => {
      const field = document.getElementById("field-text");
      const height = () => Math.round(document.body.getBoundingClientRect().height);
      const wait = (ms) => new Promise((done) => setTimeout(done, ms));
      const found = [];
      for (let i = 0; i < 4; i++) {
        field.blur();
        await wait(600);
        const without = height();
        field.focus();
        await wait(60);
        found.push([without, height()]);
      }
      return found;
    })()`);
    ok("an iPhone whose keyboard is there as a field gets the focus: the message box is above it at once",
      focused.every(([without, height]) => without === 744 && height === 416), JSON.stringify(focused));
    // Cmd alone, which the phone's own keyboard does not have, and which goes no further in the app.
    await page.key("Meta", "MetaLeft", 91, 4);
    await sleep(100);
    const real = await look(page);
    const sent = await letterAndEnter(page);
    ok("an iPhone with a real keyboard after all: Cmd gives the page its height back, and Enter sends",
      real.height === 744 && !real.open && sent.text === "" && sent.typing, short([{ at: "Cmd", ...real }, { at: "Enter", ...sent }]));
  } finally {
    await turned.page.close().catch(() => {});
  }

  const other = await phone("turned-android");
  try {
    const last = (await turnedAndBack(other)).at(-1);
    ok("another phone that tells of the same sizes is believed",
      last.height === 744 && !last.open && last.text === "", short([last]));
  } finally {
    await other.page.close().catch(() => {});
  }

  // A real keyboard from the start: the strip is all there is.
  const real = await phone("iphone-real-keyboard", IPHONE);
  try {
    const seen = [];
    for (const [width, height] of [[402, 744], [874, 334], [402, 744]]) {
      await real.size(width, height);
      await sleep(STAYS);
      seen.push({ at: `${width}x${height}`, told: height, ...(await letterAndEnter(real.page)) });
    }
    ok("an iPhone with a real keyboard from the start: the page keeps the height it is told, turned or not, and Enter sends",
      seen.every((s) => s.height === s.told && !s.open && s.text === ""), short(seen));
  } finally {
    await real.page.close().catch(() => {});
  }
}
