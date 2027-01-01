// A finger that stays on a message while the chat moves. The menu opens half a second after the finger
// came down. A message that comes in between moves the chat up by a row, and another one is under the
// finger then. The menu has to be that of the message it was put on (engine/src/app/finger/message.rs).

import { ok, sleep } from "./driver/run.mjs";
import { GRID } from "./driver/page.mjs";
import { need, throwaway } from "./driver/accounts.mjs";
import { needRoom, sendMessage } from "./driver/server.mjs";
import { afterStart, isSyncedScreen } from "./driver/login.mjs";
import { openRoomOn } from "./driver/chat.mjs";
import { findCenter, pollEval, tapText, touchId } from "./driver/phone.mjs";

const AIMED = "the one aimed at";
const ROOM = "Moving Chat";
// Only the menu of a message has it.
const IN_MENU = "Delete";

// Writes down when the finger came down, when the screen had the menu, and when it had the news, with
// the height at which the message aimed at stood then. (A look takes about a millisecond.)
const watchScreen = (page, news) => page.eval(`(() => {
  const rowWith = (words) => [...${GRID}.children].find(
    (row) => [...row.children].map((cell) => cell.textContent || " ").join("").includes(words));
  const seen = window.__moving = { down: null, news: null, menu: null, aimed: null };
  // (The menu first: where both have come since the last look, nobody knows which was there before.)
  const look = () => {
    if (seen.menu === null && rowWith(${JSON.stringify(IN_MENU)})) seen.menu = performance.now();
    if (seen.news === null && rowWith(${JSON.stringify(news)})) {
      seen.news = performance.now();
      const box = rowWith(${JSON.stringify(AIMED)})?.children[0].getBoundingClientRect();
      seen.aimed = box ? box.top + box.height / 2 : null;
    }
  };
  clearInterval(window.__looking);
  window.__looking = setInterval(look, 10);
  addEventListener("pointerdown", () => { look(); seen.down = performance.now(); }, { once: true, capture: true });
})()`);

const written = (page) => page.eval("document.getElementById('field-text').value");

export async function movingChat() {
  const its = throwaway("mc");
  try {
    // All messages are the user's own: their menus have Edit, which says whose menu it is.
    const own = await its.register("own");
    const room = await needRoom(own.access_token, ROOM);
    const say = async (body) =>
      need("a message", await sendMessage(own.access_token, room, { msgtype: "m.text", body }));
    for (const body of ["the one before", AIMED, "the one after"]) await say(body);

    await its.inPage("moving-chat", async (page) => {
      await its.loginOnPhone(page, own);
      const ready = (await page.waitFor((t) => isSyncedScreen(t), "the login", 60000)) &&
        (await afterStart(page, own.username)) && (await openRoomOn(page, ROOM)) &&
        (await page.waitText("the one after", 30000));
      if (!ready) throw new Error("the chat does not open");
      await sleep(1000);

      // Once with the message on the screen before the menu is enough, but not every one is that quick.
      const tries = [];
      for (let n = 1; n <= 8 && tries.filter((one) => one.moved).length < 2; n++) {
        const news = `news ${n}`;
        const at = await findCenter(page, AIMED);
        if (!at) throw new Error("the message is not on the screen");
        await watchScreen(page, news);
        const [x, y] = at;
        await page.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x, y, id: touchId() }] });
        const sent = say(news);
        const opened = await page.waitText(IN_MENU, 5000);
        await sent;
        await page.cmd("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
        if (!opened) throw new Error("a long press opens no menu");
        const { down, news: came, menu, aimed } = await page.eval("window.__moving");
        const inTime = [down, came, menu].every((it) => it !== null) && down < came && came < menu;
        const moved = inTime && aimed !== null && Math.abs(aimed - y) > 5;
        await sleep(300);
        await tapText(page, "Edit");
        const words = await pollEval(() => written(page), 5000);
        tries.push({ moved, inTime, by: aimed === null ? null : Math.round(aimed - y), words });
        await page.key("Escape", "Escape", 27);
        if (!(await pollEval(async () => (await written(page)) === "", 5000))) throw new Error("Esc does not end the change");
        await page.waitText(news, 10000);
        // Back to the newest message, where the next one moves the chat again.
        await tapText(page, AIMED);
        await page.key("End", "End", 35);
        await sleep(600);
      }
      ok("moving-chat: the menu of a long press is that of the message the finger came down on, also if another came meanwhile",
        tries.some((one) => one.moved) && tries.every((one) => one.words === AIMED), JSON.stringify(tries));
    });
  } catch (error) {
    ok("moving-chat: the check came to its end", false, error.message);
  } finally {
    await its.close();
  }
}
