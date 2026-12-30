// The keys of the key bar while a finger or the mouse stays on them: an arrow goes on as on a
// keyboard, every other key counts once, as the finger leaves it. Also with a picture open, which
// fingers move and change. (Ctrl and Alt, which lock then, are in touch.mjs.)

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

// The key bar stays under an open picture, where a finger moves the picture that is zoomed, and goes
// to the next one with a swipe. One that comes down on a key does neither.
export async function heldUnderAPicture() {
  const page = await Page.open("held-under-a-picture", null, 390, 844);
  await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await page.size(390, 844, true);
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  await page.waitGeometry((x) => x.rows > 25 && fits(x));
  const touch = (type, touchPoints) => page.cmd("Input.dispatchTouchEvent", { type, touchPoints });
  const until = async (is) => {
    for (let i = 0; i < 60; i++) {
      const what = await is();
      if (what) return what;
      await sleep(100);
    }
    return null;
  };
  const key = async (name) => {
    const at = await until(async () => (await page.keybarState()).keys?.[name]);
    if (!at) throw new Error(`no ${name} on the key bar under the picture`);
    return { x: at[0], y: at[1] };
  };
  // The middle of the picture in the chat, or of the one that is open.
  const picture = (open) => page.eval(`(() => {
    const all = [...document.querySelectorAll("#avatars .mr-picture, #avatars .mr-picture-anim")];
    const it = all.find((el) => el.classList.contains("mr-picture-viewer") === ${open});
    const r = it?.getBoundingClientRect();
    return r && r.width > 0 ? { x: r.left + r.width / 2, y: r.top + r.height / 2 } : null;
  })()`);
  const openIt = async () => {
    const at = await until(() => picture(false));
    if (at) await page.tap(at.x, at.y, 3);
    return until(() => picture(true));
  };
  // How the zoomed picture stands, which does not play then. (Of a step to another one, that there is none of, words tell.)
  const stands = () => page.eval(`(() => {
    const it = document.querySelector("#avatars canvas.mr-picture-viewer");
    const r = it?.getBoundingClientRect();
    return r ? JSON.stringify([it.getAttribute("data-zoom"), r.x, r.y, r.width, r.height, it.toDataURL()]) : "";
  })()`);
  const words = () => page.text();
  // Down on Tab a little above and left of its middle, there for a while or not, a little down and to
  // the right on the same key, and then to a side of it. (The picture that is open has one half above
  // the other: that it goes up or down can be seen, to the side not always.)
  const rollAndSlide = async (look, wait, beside, id) => {
    const on = await key("tab");
    const at = (dx) => [{ x: on.x + dx, y: on.y + Math.max(-7, Math.min(7, dx)), id }];
    const before = await look();
    await touch("touchStart", at(-7));
    await sleep(wait);
    for (const dx of [-1, 7]) {
      await touch("touchMove", at(dx));
      await sleep(20);
    }
    await sleep(120);
    const rolled = await look();
    for (const part of [0.3, 0.7, 1]) {
      await touch("touchMove", at(7 + (beside - 7) * part));
      await sleep(20);
    }
    await sleep(120);
    const slid = await look();
    await touch("touchEnd", []);
    await sleep(300);
    return [rolled, slid, await look()].map((now) => now !== "" && now === before);
  };

  const toRooms = await page.find("Rooms");
  await page.tap(toRooms[0], toRooms[1], 1);
  await page.waitText("1 Rooms", 5000);
  const room = await page.find("off-topic");
  await page.tap(room[0], room[1], 2);
  await page.waitText("This one plays.", 8000);

  // Zoomed: it would move with the finger.
  let open = await openIt();
  if (!open) throw new Error("the picture did not open");
  await page.pinch(open.x, open.y, 40, 120, 6);
  const zoomed = await until(() => page.eval(
    `Number(document.querySelector("#avatars canvas.mr-picture-viewer")?.getAttribute("data-zoom")) > 1.5`));
  await sleep(300);
  const movesBy = async (dy) => {
    const before = await stands();
    await page.swipe(open.x, open.y - dy / 2, open.y + dy / 2, 6, 21);
    await sleep(200);
    const after = await stands();
    return before !== "" && after !== "" && before !== after;
  };
  const upAndDown = async () => [await movesBy(-60), await movesBy(60)];
  const moves = await upAndDown();
  const stayed = await rollAndSlide(stands, 600, 120, 20);
  const still = await upAndDown();
  ok("a zoomed picture stays where it is while a finger rolls on a key of the key bar and slides off it",
    !!zoomed && stayed.every((same) => same) && [...moves, ...still].every((is) => is),
    `zoomed: ${!!zoomed}, the same after roll, slide, lift: ${stayed}; a finger on the picture moves it up and down: before ${moves}, after ${still}`);

  // Not zoomed: a swipe to the left goes to the newer one, and there is none.
  await page.key("Escape", "Escape", 27);
  await until(async () => !(await picture(true)));
  open = await openIt();
  await sleep(200);
  const quick = await rollAndSlide(words, 0, -120, 23);
  const slow = await rollAndSlide(words, 600, -120, 24);
  const same = await page.text();
  // A second finger ends what the first one held, and nothing comes of either.
  const esc = await key("esc");
  await touch("touchStart", [{ ...esc, id: 25 }]);
  await sleep(600);
  await touch("touchStart", [{ ...esc, id: 25 }, { x: open.x + 60, y: open.y, id: 26 }]);
  for (const dx of [30, 0, -60]) {
    await sleep(20);
    await touch("touchMove", [{ ...esc, id: 25 }, { x: open.x + dx, y: open.y, id: 26 }]);
  }
  await touch("touchEnd", []);
  await sleep(300);
  const two = !!(await picture(true)) && (await page.text()) === same;
  await page.swipeX(open.x + 60, open.x - 60, open.y, 6, 27);
  const steps = await until(async () => (await page.text()) !== same);
  ok("no other picture is asked for by a finger that slides off a key of the key bar, nor beside one that holds it",
    [...quick, ...slow].every((is) => is) && two && !!steps,
    `the same after a quick slide: ${quick}, after a slow one: ${slow}, with two fingers: ${two}; a swipe on the picture asks: ${!!steps}`);

  // Rolled on Esc, and lifted there: it counts.
  await touch("touchStart", [{ x: esc.x - 7, y: esc.y, id: 28 }]);
  await sleep(600);
  for (const dx of [-1, 7]) {
    await touch("touchMove", [{ x: esc.x + dx, y: esc.y, id: 28 }]);
    await sleep(20);
  }
  const openHeld = !!(await picture(true));
  await touch("touchEnd", []);
  const closed = await until(async () => !(await picture(true)));
  ok("a finger that rolls on Esc under a picture closes the picture as it lifts",
    openHeld && !!closed, `open while held: ${openHeld}, closed after: ${!!closed}`);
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
