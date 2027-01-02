// Touches close to the text field on a phone. Chrome moves one onto the nearest thing that it takes
// for one to tap, as the text field is, and it has to stay on what the finger is on
// (web/src/listen/pointers.rs, the `mousedown` that does nothing).

import { ok, sleep } from "./driver/run.mjs";
import { demoUrl, fits, GRID, Page } from "./driver/page.mjs";

const TEXT = "hello world here";

export async function nearTheTextField() {
  const page = await Page.open("near-the-text-field", null, 390, 844);
  await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await page.size(390, 844, true);
  await page.navigate(demoUrl);
  await page.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on a phone");
  const geo = await page.waitGeometry((x) => x.rows > 25 && fits(x));
  // With the size of a finger's tip: Chrome looks as far around a touch as it is large.
  const touch = async (x, y, holdMs = 40) => {
    const touchPoints = [{ x, y, radiusX: 11, radiusY: 11, id: 1 }];
    await page.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints });
    await sleep(holdMs);
    await page.cmd("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  };
  const until = async (is, ms = 2000) => {
    for (let waited = 0; waited < ms; waited += 50) {
      const what = await is();
      if (what) return what;
      await sleep(50);
    }
    return null;
  };
  const field = () => page.eval(`(() => {
    const f = document.getElementById("field-text");
    return { value: f.value, start: f.selectionStart, end: f.selectionEnd,
      focused: document.activeElement === f, blurs: window.__blurs };
  })()`);

  // Chrome on Android tints what is pressed and listens for the mouse: for the grid that would be the
  // whole screen (web/style.css). A browser without a screen does not paint it, so the colour is asked for.
  const tints = await page.eval(`(() => {
    const cell = ${GRID}.children[9].children[9];
    return [document.getElementById("term"), cell].map((el) => getComputedStyle(el).webkitTapHighlightColor);
  })()`);
  ok("a finger that presses the grid does not tint it",
    tints.every((tint) => tint === "rgba(0, 0, 0, 0)"), tints.join(" and "));

  const box = await page.find("3 Message");
  await page.tap(geo.term.left + geo.columns * 0.5 * geo.cellW, box[1] + geo.cellH, 1);
  await until(async () => (await field()).focused);
  await page.cmd("Input.insertText", { text: TEXT });
  await page.waitText(TEXT, 5000);
  await page.eval(`(() => {
    window.__blurs = 0;
    document.getElementById("field-text").addEventListener("blur", () => { window.__blurs += 1; });
    window.__touched = null;
    document.addEventListener("pointerdown", (e) => { window.__touched = e.target; }, true);
  })()`);

  // The cross of a file with a short name is above the beginning of the text.
  const cross = () => page.eval(`(() => {
    const g = ${GRID};
    for (const row of g.children) {
      const cells = [...row.children];
      const name = cells.map((c) => c.textContent || " ").join("").indexOf("a.png");
      const at = name < 0 ? null : cells.slice(name).find((c) => c.textContent === "✕");
      if (!at) continue;
      const r = at.getBoundingClientRect();
      return { x: r.left + r.width / 2, top: r.top, height: r.height };
    }
    return null;
  })()`);
  const attach = () => page.eval(`(() => {
    const data = new DataTransfer();
    data.items.add(new File([new Uint8Array(11000)], "a.png", { type: "image/png" }));
    const event = new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true });
    document.getElementById("field-text").dispatchEvent(event);
  })()`);
  // The cross leaves the keyboard as it is (keyboard-stays.mjs). Only a text field with the focus
  // draws touches to it; one without lets them through to the grid.
  const writing = async () => {
    const at = await page.find(TEXT);
    if (!(await field()).focused) await touch(at[0], at[1]);
    if (!(await until(async () => (await field()).focused))) throw new Error("the text field does not get the focus");
    // (The next touch is not to be the second one of a double tap.)
    await sleep(600);
  };
  const taken = [];
  for (const share of [0.25, 0.5, 0.75, 0.95]) {
    if (!(await cross())) await attach();
    if (!(await until(cross, 5000))) throw new Error("no cross beside the file's name");
    await writing();
    const now = await cross();
    await touch(now.x, now.top + now.height * share);
    const gone = !!(await until(async () => !(await cross())));
    const on = await page.eval("window.__touched?.id || window.__touched?.localName");
    taken.push(`${share}: ${gone ? "" : "not "}gone, touched ${on}`);
  }
  const after = await field();
  ok("the cross of a file right above the text takes the file off wherever a finger touches it",
    taken.every((one) => one.includes(": gone")) && after.value === TEXT,
    `${taken.join("; ")}; text kept=${after.value === TEXT}`);
  if (await cross()) {
    await writing();
    const at = await cross();
    await touch(at.x, at.top + 1);
    await until(async () => !(await cross()));
  }
  await writing();
  await page.eval("window.__blurs = 0");

  // A finger on the text itself: on the border before the 9th letter, high and low in the row.
  const line = await page.find(TEXT);
  const [left, top] = [line[0] - geo.cellW / 2, line[1] - geo.cellH / 2];
  const carets = [];
  for (const share of [0.1, 0.5, 0.9]) {
    await page.eval(`document.getElementById("field-text").setSelectionRange(${TEXT.length}, ${TEXT.length})`);
    await touch(left + geo.cellW * 8, top + geo.cellH * share);
    await until(async () => (await field()).start === 8);
    const { start, end, focused } = await field();
    carets.push({ share, start, end, focused });
    // (Not a double tap.)
    await sleep(600);
  }
  const tapped = await field();
  ok("a tap on the text puts the cursor where the finger is, and the keyboard stays",
    carets.every((one) => one.start === 8 && one.end === 8 && one.focused) && tapped.blurs === 0,
    `${carets.map((one) => `${one.share}: ${one.start}-${one.end}`).join(", ")}; left ${tapped.blurs} times`);

  // A finger that stays on the text: the browser selects the word below it, and brings its menu. A
  // browser without a screen does neither, but such a touch has to be the text field's as a whole.
  await page.eval(`(() => {
    window.__stay = [];
    for (const kind of ["pointerdown", "touchstart", "pointercancel", "touchend", "pointerup"]) {
      window.addEventListener(kind, (e) => {
        window.__stay = [...window.__stay, kind + " " + e.target?.id + (e.defaultPrevented ? " stopped" : "")];
      });
    }
  })()`);
  await touch(left + geo.cellW * 8, top + geo.cellH * 0.5, 900);
  await sleep(200);
  const stay = await page.eval("window.__stay");
  const held = await field();
  ok("a finger that stays on the text is the text field's from its beginning to its end",
    [...stay].sort().join() === "pointerdown field-text,pointerup field-text,touchend field-text,touchstart field-text" &&
      held.focused && held.blurs === 0,
    `${stay.join(", ")}; left ${held.blurs} times`);
  await page.eval(`document.getElementById("field-text").setSelectionRange(${TEXT.length}, ${TEXT.length})`);
  await sleep(300);

  // The middle, and 2 px within every side.
  const spots = ({ left, top, right, bottom }) => {
    const [x, y] = [(left + right) / 2, (top + bottom) / 2];
    return [[x, y], [left + 2, y], [right - 2, y], [x, top + 2], [x, bottom - 2]];
  };

  const sent = [];
  for (let i = 0; i < 5; i++) {
    const text = i === 0 ? TEXT : `send ${i} there`;
    if (i > 0) {
      await page.cmd("Input.insertText", { text });
      await until(async () => (await field()).value === text);
    }
    await sleep(300);
    const [x, y] = spots(await page.sendBlockState())[i];
    await touch(x, y);
    sent.push(!!(await until(async () => (await field()).value === "")));
  }
  const written = await page.text();
  ok("Send takes a finger in its middle and near each of its sides",
    sent.every(Boolean) && written.includes("send 4 there"), `sent ${sent.join(", ")}`);

  // The row of emoji that floats over the chat is the page's own, not of the grid.
  const slot = () => page.eval(`(() => {
    const r = document.querySelector('#quick-react-pill:not([hidden]) [data-qr-slot="3"]')?.getBoundingClientRect();
    return r && r.width > 0 ? { left: r.left, top: r.top, right: r.right, bottom: r.bottom } : null;
  })()`);
  const hits = [];
  for (let i = 0; i < 5; i++) {
    await page.key("2", "Digit2", 50, 1);
    await page.key("r", "KeyR", 82, 0, "r");
    if (!(await until(slot, 5000))) throw new Error("the row of emoji does not open");
    // (It has settled where it stays.)
    await sleep(400);
    const [x, y] = spots(await slot())[i];
    await touch(x, y);
    const on = await page.eval(`window.__touched?.closest?.("[data-qr-slot]")?.getAttribute("data-qr-slot") ?? "none"`);
    const closed = !!(await until(async () => !(await slot())));
    hits.push(`${on}${closed ? "" : " (still open)"}`);
  }
  ok("an emoji of the row over the chat takes a finger in its middle and near each of its sides",
    hits.every((one) => one === "3"), `touched ${hits.join(", ")}`);
  await belowTheLastRow(page, touch);
  await page.close();
}

// The page is seldom as high as a whole number of rows: below the last one is a strip that is none, and
// with the keyboard open a finger easily comes down there. Held there, it would be the browser's, which
// takes the focus from the text field and so the phone's keyboard away. (A browser without a screen does
// not do that: what is asked is whether the touch is left to it.)
async function belowTheLastRow(page, touch) {
  let strip = 0;
  let geo = null;
  for (let height = 440; strip < 6 && height < 470; height += 3) {
    await page.size(390, height, true);
    geo = await page.waitGeometry((g) => g.rows > 0 && g.rows < 30 && fits(g));
    strip = geo.term.bottom - geo.lastBottom;
  }
  await page.eval(`(() => {
    window.__strip = null;
    window.addEventListener("pointerdown", (e) => {
      window.__strip = { on: e.target?.id, prevented: e.defaultPrevented };
    }, { once: true });
  })()`);
  await touch(geo.term.left + 100, geo.lastBottom + strip / 2, 650);
  const seen = await page.eval("window.__strip");
  ok("a finger held in the strip below the last row is not left to the browser",
    strip >= 6 && seen?.prevented === true && seen.on !== "field-text",
    JSON.stringify({ strip: Number(strip.toFixed(1)), seen }));
}
