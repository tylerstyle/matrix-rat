// The phone's Back while its keyboard is open: it closes the keyboard, and only the next one the
// window over it, with all that was typed there (web/src/back.rs). There is no such keyboard here and
// no key for Back. So the page is made lower, as the keyboard does it, and asked as a phone's browser
// asks it: by its close watcher, or by the history where the browser has none.

import { ok, sleep } from "./driver/run.mjs";
import { CLOSE_WATCHER_SPY, demoUrl, fits, Page } from "./driver/page.mjs";
import { focusComposer, pollEval, tapText, touchId } from "./driver/phone.mjs";

const WINDOW = "Start a poll";
const TYPED = "Soup or pasta";
// Each with what it does to the page before it starts, Back, and how often the page asks for Back now.
const WAYS = [
  {
    name: "a close watcher", prepare: CLOSE_WATCHER_SPY,
    back: "window.__mrCloseWatcherSpy.watchers.at(-1).requestClose()",
    asks: "window.__mrCloseWatcherSpy.created - window.__mrCloseWatcherSpy.destroyed",
  },
  {
    name: "the history", prepare: "delete window.CloseWatcher;",
    back: "history.back()",
    asks: "history.state?.mrOverlay === 1 ? 1 : 0",
  },
];

export async function backOverTheKeyboard() {
  for (const way of WAYS) {
    const page = await Page.open("phone-back", null, 390, 844);
    try {
      await onePhone(page, way);
    } finally {
      await page.close().catch(() => {});
    }
  }
}

async function onePhone(page, way) {
  await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: way.prepare });
  await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await page.size(390, 844, true);
  await page.navigate(demoUrl);
  await page.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn on a phone");
  await page.waitGeometry((g) => g.rows > 25 && fits(g));

  const look = () => page.eval(`(() => {
    const el = document.activeElement;
    const field = ["INPUT", "TEXTAREA"].includes(el?.tagName) ? el : null;
    return {
      field: field?.id ?? "", value: field?.value ?? "",
      keyboard: document.body.classList.contains("mr-kbd-open"), asks: ${way.asks},
    };
  })()`);
  const until = async (wanted) => {
    await pollEval(async () => wanted(await look()), 3000);
    return look();
  };
  const keyboard = async (open) => {
    await page.size(390, open ? 446 : 844, true);
    await page.waitGeometry((g) => (open ? g.rows < 30 : g.rows > 35) && fits(g));
    return until((now) => now.keyboard === open);
  };
  // The poll's window, opened from the message box with the keyboard under it, and its question.
  const openWindow = async () => {
    await focusComposer(page);
    const before = await keyboard(true);
    await page.cmd("Input.insertText", { text: "/poll" });
    await page.waitText("/poll", 5000);
    await sleep(100);
    await tapText(page, "➤");
    if (!(await page.waitText(WINDOW, 5000))) throw new Error("no window for a poll");
    await page.cmd("Input.insertText", { text: TYPED });
    await page.waitText(TYPED, 5000);
    return { before, over: await until((now) => now.asks === 1 && now.value === TYPED) };
  };
  const there = async () => {
    const text = await page.text();
    return text.includes(WINDOW) && text.includes(TYPED);
  };

  const { before, over } = await openWindow();
  await page.eval(`${way.back}; true`);
  const first = await until((now) => now.field === "" && now.asks === 1);
  await sleep(400);
  const kept = await there();
  // The phone's keyboard goes, as no field has the focus. A tap on the text has it back.
  await keyboard(false);
  await tapText(page, TYPED);
  const again = await until((now) => now.value === TYPED);
  await keyboard(true);
  // And now the phone closes its keyboard itself, which leaves the focus where it is.
  const alone = await keyboard(false);
  await page.eval(`${way.back}; true`);
  const closed = await page.waitGone(WINDOW, 5000);
  ok(`phone-back: asked by ${way.name}, a window over the open keyboard stays for the first Back, and its text too`,
    before.keyboard && over.keyboard && over.field !== "" && over.value === TYPED && over.asks === 1
      && kept && first.field === "" && first.asks === 1 && again.field === over.field && again.value === TYPED,
    JSON.stringify({ before, over, kept, first, again }));
  ok(`phone-back: asked by ${way.name}, Back closes the window at once where the keyboard is closed`,
    alone.field !== "" && !alone.keyboard && closed, JSON.stringify({ alone, closed }));

  // The page goes by its height, and may be wrong: here it stays low, and the field has the focus
  // again. The second Back closes the window all the same.
  await openWindow();
  await page.eval(`${way.back}; true`);
  await until((now) => now.field === "" && now.asks === 1);
  const stays = await there();
  await tapText(page, TYPED);
  const wrong = await until((now) => now.value === TYPED);
  await page.eval(`${way.back}; true`);
  const gone = await page.waitGone(WINDOW, 5000);
  ok(`phone-back: asked by ${way.name}, a keyboard that only seems to be open takes one Back and no more`,
    stays && wrong.field !== "" && wrong.keyboard && gone, JSON.stringify({ stays, wrong, gone }));
  await keyboard(false);

  if (way === WAYS[0]) await emojiSearch(page, way, { until, keyboard });
}

// The emoji window has a field of its own beside the app's.
async function emojiSearch(page, way, { until, keyboard }) {
  const open = () => page.eval(`!(document.getElementById("emoji-overlay")?.hidden ?? true)`);
  await page.key("e", "KeyE", 69, 1);
  if (!(await pollEval(open, 5000))) throw new Error("the emoji window does not open");
  await sleep(200);
  const at = await page.eval(`(() => {
    const r = document.getElementById("emoji-search").getBoundingClientRect();
    return [r.left + r.width / 2, r.top + r.height / 2];
  })()`);
  await page.tap(at[0], at[1], touchId());
  await page.cmd("Input.insertText", { text: "rat" });
  await until((now) => now.value === "rat");
  const before = await keyboard(true);
  await page.eval(`${way.back}; true`);
  const first = await until((now) => now.field === "" && now.asks === 1);
  await sleep(300);
  const stays = await open();
  const query = await page.eval(`document.getElementById("emoji-search").value`);
  await page.eval(`${way.back}; true`);
  const closed = await pollEval(async () => !(await open()), 5000);
  ok("phone-back: the search for an emoji loses the keyboard with the first Back, and the window goes with the second",
    before.field === "emoji-search" && before.keyboard && stays && query === "rat" && first.field === "" && !!closed,
    JSON.stringify({ before, first, stays, query, closed }));
}
