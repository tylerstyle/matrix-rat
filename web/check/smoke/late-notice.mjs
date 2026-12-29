// A notification that still waits for the service worker as its login ends. If nobody is logged in
// here any more, it stays away: whoever sits here now is not to read it. If the login only has to
// be confirmed with its password, it is the same login that goes on: it is shown, as those stay
// that are on the screen already. (That one waits at all, and is shown once the worker is ready,
// is in session-notifications.mjs.)

import { noted, ok, sleep, until } from "./driver/run.mjs";
import { send } from "./driver/devtools.mjs";
import { throwaway } from "./driver/accounts.mjs";
import { WORKER_INSTALLING } from "./driver/installing.mjs";
import { afterLogin, isSyncedScreen } from "./driver/login.mjs";

// `__endLogin(soft)`: from here on the server refuses whatever the page asks for as somebody who
// is logged in, also what is under way, and says how that login ended. The page is told so by its
// own `fetch`, because the servers differ: Tuwunel refuses the refresh of a device that is gone
// with a 403, from which the app cannot tell that it is gone.
const SERVER_ENDS_LOGIN = `(() => {
  let [end, over] = [null, false];
  const ended = new Promise((done) => { end = done; });
  window.__endLogin = (soft) => {
    over = true;
    end(soft);
  };
  const asked = window.fetch;
  window.fetch = function (input, init) {
    const url = typeof input === "string" ? input : input.url;
    const headers = new Headers((init && init.headers) || (input && input.headers) || {});
    if (!headers.has("authorization") && !url.endsWith("/v3/refresh")) return asked.apply(this, arguments);
    const refused = ended.then((soft) => {
      const body = { errcode: "M_UNKNOWN_TOKEN", error: "ended", soft_logout: soft };
      const answer = new Response(JSON.stringify(body), { status: 401, headers: { "Content-Type": "application/json" } });
      Object.defineProperty(answer, "url", { value: url });
      return answer;
    });
    return over ? refused : Promise.race([refused, asked.apply(this, arguments)]);
  };
})()`;

const ENDS = [
  {
    says: "session-end: a notification that still waited as its login ended is not shown",
    soft: false, screen: "Log in to Matrix", shown: false,
  },
  {
    says: "session-end: a notification that still waited as its login was to be confirmed again is shown",
    soft: true, screen: "Re-authenticate session", shown: true,
  },
];

export async function lateNotice() {
  const its = throwaway("ln");
  try {
    const writes = await its.register("writes");
    for (const { says, soft, screen, shown } of ENDS) {
      // Somebody of their own for each end, with rooms of their own: what was written for the
      // other one is still news at a login a minute later.
      const reads = await its.register(soft ? "confirms" : "leaves");
      // Two rooms of two people each: a message in both is news in the one that is not open.
      const rooms = [];
      for (const name of ["Late One", "Late Two"]) {
        const made = its.need(name, await its.api("POST", "createRoom", writes.access_token,
          { name, preset: "private_chat", invite: [reads.user_id] }));
        rooms.push(encodeURIComponent(made.json.room_id));
        noted.named("room", made.json.room_id);
        its.need(`${name}, joined`, await its.api("POST", `join/${rooms.at(-1)}`, reads.access_token, {}));
      }
      await its.inPage(`late-notice-${soft ? "soft" : "over"}`, async (page) => {
        await send("Browser.grantPermissions", {
          permissions: ["notifications"], origin: its.origin, browserContextId: page.browserContextId,
        });
        await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: WORKER_INSTALLING });
        await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: SERVER_ENDS_LOGIN });
        await its.login(page, reads);
        const synced = (await page.waitFor((t) => isSyncedScreen(t), "the login", 60000)) &&
          (await afterLogin(page, reads.username)) && (await page.waitText("Late Two", 30000));
        noted.kept(await page.eval("JSON.parse(localStorage.getItem('mr.session'))"));
        // (A message of an app's start is old news.)
        await sleep(2000);
        const watched = () => page.eval(
          "({ asked: window.__readyAsked, shown: window.__pendingShown.length, tried: window.__pendingThrows })");
        const before = await watched();
        const began = Date.now();
        for (const [n, room] of rooms.entries()) {
          its.need("a message", await its.api("PUT", `rooms/${room}/send/m.room.message/late_${soft}_${n}`,
            writes.access_token, { msgtype: "m.text", body: "for a login that ends" }));
        }
        const waits = await until(async () => (await watched()).asked > before.asked, 6000);
        const waiting = await watched();
        await page.eval(`window.__endLogin(${soft})`);
        const over = await page.waitText(screen, 20000);
        const took = Date.now() - began;
        await page.eval("window.__resolveSwReady()");
        await sleep(1500);
        const after = await watched();
        // (It waits for ten seconds: a slower end would say nothing here.)
        ok(says, synced && !!waits && waiting.shown === 0 && waiting.tried === 0 && over && took < 9500 &&
          (after.shown > 0) === shown && after.tried === 0,
          JSON.stringify({ synced, before, waiting, over, took, after }));
      }, [1280, 800]);
    }
  } catch (error) {
    ok("session-end: the check of a late notification came to its end", false, error.message);
  } finally {
    await its.close();
  }
}
