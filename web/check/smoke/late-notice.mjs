// A notification that still waits for the service worker as its login ends: it is of a chat that
// nobody here is logged in to any more, and stays away. That it waits, and is shown once the
// worker is ready, is in session-notifications.mjs.

import { noted, ok, sleep, until } from "./driver/run.mjs";
import { send } from "./driver/devtools.mjs";
import { throwaway } from "./driver/accounts.mjs";
import { WORKER_INSTALLING } from "./driver/installing.mjs";
import { afterLogin, isSyncedScreen } from "./driver/login.mjs";
import { expectedFailures } from "./driver/network.mjs";

export async function lateNotice() {
  const its = throwaway("ln");
  try {
    const [reads, writes] = [await its.register("reads"), await its.register("writes")];
    // Two rooms of two people each: a message in both is news in the one that is not open.
    const rooms = [];
    for (const name of ["Late One", "Late Two"]) {
      const made = its.need(name, await its.api("POST", "createRoom", writes.access_token,
        { name, preset: "private_chat", invite: [reads.user_id] }));
      rooms.push(encodeURIComponent(made.json.room_id));
      noted.named("room", made.json.room_id);
      its.need(`${name}, joined`, await its.api("POST", `join/${rooms.at(-1)}`, reads.access_token, {}));
    }
    await its.inPage("late-notice", async (page) => {
      await send("Browser.grantPermissions", {
        permissions: ["notifications"], origin: its.origin, browserContextId: page.browserContextId,
      });
      await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: WORKER_INSTALLING });
      await its.login(page, reads);
      const synced = (await page.waitFor((t) => isSyncedScreen(t), "the login", 60000)) &&
        (await afterLogin(page, reads.username)) && (await page.waitText("Late Two", 30000));
      const record = await page.eval("JSON.parse(localStorage.getItem('mr.session'))");
      noted.kept(record);
      // (A message of an app's start is old news.)
      await sleep(2000);
      const watched = () => page.eval(
        "({ asked: window.__readyAsked, shown: window.__pendingShown.length, tried: window.__pendingThrows })");
      const before = await watched();
      const began = Date.now();
      for (const [n, room] of rooms.entries()) {
        its.need("a message", await its.api("PUT", `rooms/${room}/send/m.room.message/late${n}`, writes.access_token,
          { msgtype: "m.text", body: "for a login that ends" }));
      }
      const waits = await until(async () => (await watched()).asked > before.asked, 6000);
      const waiting = await watched();
      const WAITS = "session-end: a message's notification waits while the service worker is installed";
      ok(WAITS, synced && !!waits && waiting.shown === 0 && waiting.tried === 0,
        JSON.stringify({ synced, before, waiting }));
      // The server ends the login. (Whatever the app asks for just then is refused.)
      expectedFailures.push({ under: "/_matrix/client/", status: 401, after: WAITS });
      await its.api("POST", "logout", record.tokens.access, {});
      const over = await page.waitText("Log in to Matrix", 20000);
      const took = Date.now() - began;
      await page.eval("window.__resolveSwReady()");
      await sleep(1500);
      const after = await watched();
      // (It waits for ten seconds: a slower end would say nothing here.)
      ok("session-end: a notification that still waited as its login ended is not shown",
        over && took < 9500 && after.shown === 0 && after.tried === 0,
        JSON.stringify({ over, took, after }));
    }, [1280, 800]);
  } catch (error) {
    ok("session-end: the check of a late notification came to its end", false, error.message);
  } finally {
    await its.close();
  }
}
