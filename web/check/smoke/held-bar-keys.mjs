// The keys of the key bar while a finger or the mouse stays on them: an arrow goes on as on a
// keyboard, every other key counts once, as the finger leaves it. (Ctrl and Alt, which lock then,
// are in touch.mjs.)

import { ok, sleep } from "./driver/run.mjs";
import { demoUrl, fits, Page } from "./driver/page.mjs";

// Long enough for every step of these checks: the cursor never comes to the beginning.
const LINE = "x".repeat(60);

// Writes down when the text cursor of the message box moved, and where to.
const WATCH_CURSOR = `(() => {
  const field = document.getElementById("field-text");
  let last = field.selectionStart;
  window.__moves = [];
  clearInterval(window.__watching);
  window.__watching = setInterval(() => {
    if (field.selectionStart === last) return;
    last = field.selectionStart;
    window.__moves.push([performance.now(), last]);
  }, 5);
  return last;
})()`;

const middle = (numbers) => [...numbers].sort((a, b) => a - b)[Math.floor(numbers.length / 2)] ?? 0;

export async function heldByFinger() {
  const page = await Page.open("held-bar-keys", null, 390, 844);
  await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await page.size(390, 844, true);
  await page.navigate(demoUrl);
  await page.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on a phone");
  await page.waitGeometry((x) => x.rows > 25 && fits(x));
  const touch = (type, touchPoints) => page.cmd("Input.dispatchTouchEvent", { type, touchPoints });
  const key = async (name) => {
    const at = (await page.keybarState()).keys?.[name];
    if (!at) throw new Error(`no ${name} on the key bar`);
    return { x: at[0], y: at[1] };
  };
  const cursor = () => page.eval("document.getElementById('field-text').selectionStart");
  const value = () => page.eval("document.getElementById('field-text').value");

  const geo = await page.geometry();
  const box = await page.find("3 Message");
  await page.tap(geo.term.left + geo.columns * 0.5 * geo.cellW, box[1] + geo.cellH, 1);
  await sleep(150);
  await page.cmd("Input.insertText", { text: LINE });
  await page.waitText("xxxxxxxx", 5000);

  // An arrow: nothing before the half second, then a step now and then, none after the lift.
  const from = await page.eval(WATCH_CURSOR);
  const left = await key("left");
  const downAt = await page.eval("performance.now()");
  await touch("touchStart", [{ ...left, id: 2 }]);
  await sleep(1500);
  await touch("touchEnd", []);
  await sleep(60);
  const lifted = await cursor();
  await sleep(400);
  const later = await cursor();
  const moves = await page.eval("window.__moves");
  const first = Math.round((moves[0]?.[0] ?? 0) - downAt);
  const apart = middle(moves.slice(1).map(([at], i) => at - moves[i][0]));
  const steps = from - lifted;
  ok("an arrow of the key bar goes on while a finger holds it, and stops with it",
    from === LINE.length && first >= 450 && steps >= 6 && steps <= 14 && apart >= 60 && apart <= 160 && later === lifted,
    `${steps} steps in 1.5 s, the first after ${first} ms, then about every ${Math.round(apart)} ms; after the lift ${later - lifted}`);

  // Held for a moment only: one step, as with a tap, and the lift is not another one.
  const beforeShort = await cursor();
  await touch("touchStart", [{ ...left, id: 3 }]);
  await sleep(530);
  await touch("touchEnd", []);
  await sleep(250);
  const short = beforeShort - (await cursor());
  await page.tap(left.x, left.y, 4);
  await sleep(150);
  const tapped = beforeShort - short - (await cursor());
  ok("an arrow held for just over half a second moves, and one that is tapped moves by one",
    short >= 1 && short <= 3 && tapped === 1, `held=${short}, tapped=${tapped}`);

  // What ends it while the finger is still down.
  const ends = {
    "the finger leaves the key": (on) => touch("touchMove", [{ x: on.x, y: on.y - 200, id: 5 }]),
    "a second finger comes down": (on) => touch("touchStart", [{ ...on, id: 5 }, { x: 60, y: 200, id: 6 }]),
    "the page is hidden": () => page.eval(`(() => {
      Object.defineProperty(document, "hidden", { configurable: true, get: () => true });
      document.dispatchEvent(new Event("visibilitychange"));
      delete document.hidden;
      document.dispatchEvent(new Event("visibilitychange"));
      return true;
    })()`),
  };
  const went = {};
  for (const [what, end] of Object.entries(ends)) {
    await page.cmd("Input.insertText", { text: "yyyyyyyyyyyyyyyy" });
    await sleep(100);
    // (The bar moves up as the message grows by a line.)
    const on = await key("left");
    const before = await cursor();
    await touch("touchStart", [{ ...on, id: 5 }]);
    await sleep(900);
    await end(on);
    await sleep(60);
    const at = await cursor();
    await sleep(500);
    went[what] = { steps: before - at, after: at - (await cursor()) };
    await touch("touchEnd", []);
    await sleep(100);
    went[what].lift = at - went[what].after - (await cursor());
  }
  ok("an arrow stops when the finger leaves it, a second one comes down, or the page is hidden",
    Object.values(went).every(({ steps, after, lift }) => steps >= 2 && after === 0 && lift === 0),
    Object.entries(went).map(([what, n]) => `${what}: ${n.steps}, then ${n.after}, lift ${n.lift}`).join("; "));

  // Every other key: once, as the finger leaves.
  const enter = await key("enter");
  const lines = async () => (await value()).split("\n").length;
  const linesBefore = await lines();
  await touch("touchStart", [{ ...enter, id: 7 }]);
  await sleep(1200);
  const linesHeld = await lines();
  await touch("touchEnd", []);
  await sleep(250);
  const linesAfter = await lines();
  const menu = await key("palette");
  await touch("touchStart", [{ ...menu, id: 8 }]);
  await sleep(800);
  const openHeld = (await page.text()).includes("Command palette");
  await touch("touchEnd", []);
  const opened = await page.waitText("Command palette", 3000);
  const esc = await key("esc");
  await touch("touchStart", [{ ...esc, id: 9 }]);
  await sleep(800);
  await touch("touchMove", [{ x: esc.x, y: esc.y - 200, id: 9 }]);
  await touch("touchEnd", []);
  await sleep(300);
  const slidOff = (await page.text()).includes("Command palette");
  await touch("touchStart", [{ ...(await key("esc")), id: 10 }]);
  await sleep(800);
  const closedHeld = !(await page.text()).includes("Command palette");
  await touch("touchEnd", []);
  const closed = await page.waitGone("Command palette", 3000);
  ok("Enter, the palette's key and Esc count once as the finger leaves, however long it was there, and not beside the key",
    linesHeld === linesBefore && linesAfter === linesBefore + 1 && !openHeld && opened && slidOff && !closedHeld && closed,
    `lines ${linesBefore} -> ${linesHeld} -> ${linesAfter}, opened held=${openHeld} lifted=${opened}, ` +
      `Esc slid off: still open=${slidOff}, closed held=${closedHeld} lifted=${closed}`);
  await page.close();
}

// The same with the mouse, on the page of the part `keybar`, with the message box in use: it presses
// as the button goes down, and an arrow goes on from there.
export async function heldByMouse(page) {
  // (Short enough for one row there.)
  await page.type(LINE.slice(0, 30));
  await sleep(150);
  const at = async () => (await page.gridCursor()).x;
  const before = await at();
  await page.holdBar("left", 60);
  await sleep(150);
  const clicked = before - (await at());
  await page.holdBar("left", 1100);
  await sleep(60);
  const held = before - clicked - (await at());
  await sleep(400);
  const after = before - clicked - held - (await at());
  ok("an arrow of the key bar moves by one for a click, and goes on while the mouse holds it",
    clicked === 1 && held >= 4 && held <= 11 && after === 0, `clicked=${clicked}, held=${held}, after=${after}`);
}
