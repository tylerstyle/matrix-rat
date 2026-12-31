// Older messages, loaded page by page as somebody scrolls back. The SDK asks for the time zone again
// for every message that is loaded, and the browser is to be asked once (web/time_zone.js). This
// counts the questions, for a time in milliseconds would waver from run to run.

import { ok, sleep } from "./driver/run.mjs";
import { need, throwaway } from "./driver/accounts.mjs";
import { ask, joinRoom, needRoom, sendMessage } from "./driver/server.mjs";
import { afterStart, isSyncedScreen, keptBy } from "./driver/login.mjs";
import { openRoomOn } from "./driver/chat.mjs";

// Before the page's own scripts: what reaches the browser, and how many pages the server was asked for.
const COUNT_ANSWERS = `(() => {
  const count = window.__zone = { made: 0, options: 0, asked: 0, pages: 0 };
  const own = Intl.DateTimeFormat;
  const { resolvedOptions } = own.prototype;
  own.prototype.resolvedOptions = function () { count.options++; return resolvedOptions.call(this); };
  Intl.DateTimeFormat = new Proxy(own, {
    construct(...what) { count.made++; return Reflect.construct(...what); },
  });
  const { fetch } = window;
  window.fetch = function (input) {
    if (new URL(input.url ?? input, location.href).pathname.endsWith("/messages")) count.pages++;
    return fetch.apply(this, arguments);
  };
})()`;
// In the page that runs: how often the app asks.
const COUNT_QUESTIONS = `(() => {
  Intl.DateTimeFormat = new Proxy(Intl.DateTimeFormat, {
    construct(before, names) { window.__zone.asked++; return Reflect.construct(before, names); },
  });
})()`;

const MESSAGES = 280;
const named = (n) => `older ${String(n).padStart(3, "0")}`;
const lowest = async (page) =>
  Math.min(...[...(await page.text()).matchAll(/older (\d{3})/g)].map((found) => Number(found[1])));
// Scrolls back until the message `to` is on the screen, or one before it.
async function scrollBack(page, to) {
  for (let step = 0; step < 100; step++) {
    if ((await lowest(page)) <= to) return true;
    await page.key("PageUp", "PageUp", 33);
    await sleep(250);
  }
  return false;
}
// What a clock in `timeZone` shows, for each minute from `first` to `last`.
function clockTimes(timeZone, first, last) {
  const clock = new Intl.DateTimeFormat("en-GB", { timeZone, hour: "2-digit", minute: "2-digit" });
  const times = new Set([clock.format(last)]);
  for (let at = first; at < last; at += 60000) times.add(clock.format(at));
  return times;
}

export async function olderMessages() {
  const its = throwaway("om");
  try {
    const [reads, writes] = [await its.register("reads"), await its.register("writes")];
    const room = await needRoom(reads.access_token, "Older Messages", { invite: [writes.user_id] });
    need("the other one, joined", await joinRoom(writes.access_token, room));
    // In turn, so that a name with the time is on every screen; the last ones are the reader's
    // own, so that nothing is unread.
    const events = [];
    for (let n = 0; n < MESSAGES; n += 5) {
      const { access_token: by } = (MESSAGES - n) / 5 % 2 ? reads : writes;
      const five = [0, 1, 2, 3, 4].map((i) => sendMessage(by, room, { msgtype: "m.text", body: named(n + i) }));
      for (const sent of await Promise.all(five)) events.push(need("a message", sent).json.event_id);
    }
    const sentAt = async (event) => need("when it was sent", await ask("GET",
      `rooms/${encodeURIComponent(room)}/event/${encodeURIComponent(event)}`, reads.access_token)).json.origin_server_ts;
    const [first, last] = [await sentAt(events[0]), await sentAt(events.at(-1))];

    await its.inPage("older-messages", async (page) => {
      await page.cmd("Emulation.setTimezoneOverride", { timezoneId: "Europe/Berlin" });
      await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: COUNT_ANSWERS });
      await its.login(page, reads);
      const synced = (await page.waitFor((t) => isSyncedScreen(t), "the login", 60000)) &&
        (await afterStart(page, reads.username));
      await keptBy(page);
      const opened = synced && (await openRoomOn(page, "Older Messages")) &&
        (await page.waitText(named(MESSAGES - 1), 30000));
      const at = await page.find(named(MESSAGES - 1), 26);
      if (at) await page.click(at[0], at[1]);

      await page.eval(COUNT_QUESTIONS);
      const count = () => page.eval("({ ...window.__zone })");
      const before = await count();
      const back = await scrollBack(page, 120);
      const after = await count();
      const [made, options, asked, pages] = ["made", "options", "asked", "pages"].map((what) => after[what] - before[what]);
      const said = JSON.stringify({ opened, back, pages, asked, made, options, before });
      ok("older-messages: while pages of them load, the browser is asked for its time zone once at most",
        opened && back && pages >= 2 && made <= 1 && options <= 1, said);
      // If this fails, the SDK does better, or jiff does: then web/time_zone.js can go.
      ok("older-messages: the SDK still asks for the time zone for every message", asked > MESSAGES, said);

      // Somebody who travels: what loads from here on has the time of the new place, whatever was
      // kept of the old one. (Its clock is no whole hour from the other's.)
      await page.cmd("Emulation.setTimezoneOverride", { timezoneId: "Asia/Kathmandu" });
      const kept = await page.eval("new Intl.DateTimeFormat().resolvedOptions().timeZone");
      const top = await scrollBack(page, 0);
      const shown = [...(await page.text()).matchAll(/● \S.*?\b(\d\d:\d\d)\b/g)].map((found) => found[1]);
      const there = clockTimes("Asia/Kathmandu", first, last);
      ok("older-messages: their times are those of the browser's clock, not of the zone that was kept",
        top && shown.length > 0 && shown.every((time) => there.has(time)),
        JSON.stringify({ top, shown, there: [...there], kept }));
    }, [1280, 800]);
  } catch (error) {
    ok("older-messages: the check came to its end", false, error.message);
  } finally {
    await its.close();
  }
}
