// Other ways into a session and out of it: a login on the page of an account service (OAuth), logins
// that were made one over the other, and what every open tab does when the login ends.

import { consoleLines, info, noted, oauthHomeserver, ok, pageUrl, sessionUrl, sleep, until } from "./driver/run.mjs";
import { expectedFailures } from "./driver/network.mjs";
import { evalInWorker, send } from "./driver/devtools.mjs";
import { Page } from "./driver/page.mjs";
import { afterLogin, afterStart, askLogOut, isSyncedScreen, KEPT, logOut, settingsWords } from "./driver/login.mjs";

// --- 5c. OAuth by redirect against a real account service -------------------------
// With SMOKE_OAUTH_HOMESERVER: check/oauth-servers.sh's Synapse, which delegates its logins
// to MAS (as matrix.org does), each on an https origin of its own with a self-signed
// certificate (smoke.sh starts Chromium with --ignore-certificate-errors then). The whole
// login as a person does it: the button, MAS's login and consent pages, the way back, the
// session; a reload; the logout revokes the tokens at MAS; a refused consent.

export async function oauth() {
  // MAS's pages ask for a favicon it does not have.
  expectedFailures.push({ path: "/favicon.ico", status: 404 });
  const page = await Page.open("oauth", pageUrl);
  const pageOrigin = new URL(pageUrl).origin;
  ok("oauth: the login screen", await page.waitText("Log in to Matrix", 60000));
  const metadata = await page.eval(`fetch(${JSON.stringify(oauthHomeserver)} +
    '/_matrix/client/v1/auth_metadata').then((r) => r.json())`);
  const issuer = new URL(metadata.issuer).origin;
  info(`account service: ${issuer}`);
  // Where the tab is, also while it navigates (an evaluation then may fail).
  const at = async (origin, timeout = 30000) => {
    for (let i = 0; i < timeout / 100; i++) {
      const here = await page.eval("location.origin + '|' + document.readyState").catch(() => "");
      if (here === `${origin}|complete`) return true;
      await sleep(100);
    }
    return false;
  };
  // MAS's pages: their forms' buttons (texts only).
  const buttons = () => page.eval(`[...document.querySelectorAll('button, input[type=submit]')]
    .map((b) => (b.textContent || b.value || '').trim()).filter(Boolean)`);
  const press = (pattern) => page.eval(`(() => {
    const b = [...document.querySelectorAll('button, input[type=submit], a')]
      .find((b) => ${pattern}.test((b.textContent || b.value || '').trim()));
    if (!b) return false; b.click(); return true; })()`);
  const startBrowserLogin = async () => {
    await page.clearField();
    await page.type(oauthHomeserver);
    const button = await page.find("Log in with browser");
    if (!button) return false;
    await page.click(button[0], button[1]);
    return true;
  };

  ok("oauth: the login screen offers Log in with browser", await startBrowserLogin());
  ok("oauth: the page goes to the account service", await at(issuer));
  let form = false;
  for (let i = 0; i < 100 && !form; i++) {
    form = await page.eval("!!document.querySelector('input[name=username]')").catch(() => false);
    if (!form) await sleep(100);
  }
  ok("oauth: MAS asks for the account", form);
  noted.secret("password", "oauthpass");
  await page.eval(`(() => {
    const set = (name, value) => { const el = document.querySelector('input[name=' + name + ']');
      el.value = value; el.dispatchEvent(new Event('input', { bubbles: true })); };
    set('username', 'oauthuser'); set('password', 'oauthpass');
    document.querySelector('input[name=username]').form.requestSubmit(); return true; })()`);
  // The consent page (MAS asks before a new client gets the account).
  let consent = [];
  for (let i = 0; i < 100; i++) {
    await sleep(100);
    if (!(await at(issuer, 1000))) continue;
    const pathname = await page.eval("location.pathname").catch(() => "");
    if (pathname.startsWith("/login")) continue;
    consent = await buttons().catch(() => []);
    if (consent.length) break;
  }
  info(`consent page buttons: ${JSON.stringify(consent)}`);
  await page.screenshot("13-oauth-consent.png");
  ok("oauth: MAS asks for consent and it is given", await press("/^(continue|allow|consent)/i"));
  ok("oauth: back at the page", await at(pageOrigin));
  const synced = (t) => isSyncedScreen(t, false);
  ok("oauth: the session syncs", await page.waitFor(synced, "the OAuth session's sync", 60000));
  await page.screenshot("13-oauth-synced.png");
  const read = `(() => { let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
    return r; })()`;
  const record = await page.eval(read);
  if (record) {
    noted.kept(record);
  }
  ok("oauth: the record says an OAuth login, the issuer, a client id, both tokens",
    record?.login?.kind === "oauth" && record?.login?.issuer?.startsWith(issuer) &&
    !!record?.login?.client_id && !!record?.tokens?.access && !!record?.tokens?.refresh);
  const search = await page.eval("location.search");
  ok("oauth: the answer (code, state) is out of the address", search === "");
  const pendingLeft = await page.eval("sessionStorage.getItem('mr.oauth.pending') === null");
  ok("oauth: the login under way is taken", pendingLeft);
  // Its copy goes; a mark without the login's secrets stays for half an hour.
  const underWay = `(() => { const text = localStorage.getItem('mr.oauth.under_way');
    return text === null || Object.values(JSON.parse(text)).every((entry) => entry.pending == null); })()`;
  ok("oauth: and its copy", (await page.eval(underWay)) === true);

  await page.navigate(pageUrl);
  let sawLogin = false;
  const restored = await page.waitFor((t) => {
    sawLogin ||= t.includes("Log in to Matrix");
    return synced(t);
  }, "the restored OAuth session", 60000);
  ok("oauth: a reload restores the session", restored && !sawLogin);

  // Logout: the palette's Log out, confirmed (as part 5). Then both tokens are dead at the
  // servers: Synapse refuses the access token, MAS the refresh token.
  const tokens = (await page.eval(read))?.tokens ?? record?.tokens ?? {};
  noted.secret("token", tokens.access, tokens.refresh);
  await page.eval("window.__beforeLogout = 1");
  await logOut(page);
  let reloaded = false;
  for (let i = 0; i < 300 && !reloaded; i++) {
    await sleep(100);
    reloaded = (await page.eval("document.readyState === 'complete' && window.__beforeLogout === undefined").catch(() => false)) === true;
  }
  ok("oauth: logout reloads to the login screen", reloaded && (await page.waitText("Log in to Matrix", 60000)));
  expectedFailures.push({ path: "/_matrix/client/v3/account/whoami", status: 401 },
    { path: "/oauth2/token", status: 400 }, { path: "/oauth2/token", status: 401 });
  const whoami = await page.eval(`fetch(${JSON.stringify(oauthHomeserver)} + '/_matrix/client/v3/account/whoami',
    { headers: { Authorization: 'Bearer ' + ${JSON.stringify(tokens.access ?? "")} } }).then((r) => r.status)`);
  ok("oauth: after the logout Synapse refuses the old access token", whoami === 401, `HTTP ${whoami}`);
  const refreshed = await page.eval(`fetch(${JSON.stringify(metadata.token_endpoint)}, { method: 'POST',
    headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
    body: new URLSearchParams({ grant_type: 'refresh_token', refresh_token: ${JSON.stringify(tokens.refresh ?? "")},
      client_id: ${JSON.stringify(record?.login?.client_id ?? "")} }) }).then((r) => r.status)`);
  ok("oauth: and MAS refuses the old refresh token", refreshed === 400 || refreshed === 401, `HTTP ${refreshed}`);
  const kept = await page.eval(KEPT);
  ok("oauth: the record and the passphrase are gone", !kept.record && !kept.passphrase);

  // A refused consent: MAS still knows the browser (its own cookie), so it may go straight to
  // the consent page; Cancel there comes back as error=access_denied. This second login
  // also covers Chrome's back/forward cache, which then hands the page a stale
  // sessionStorage holding the first login under way (oauth::UNDER_WAY): the answer must
  // still find its own.
  ok("oauth: Log in with browser again", await startBrowserLogin());
  ok("oauth: at the account service again", await at(issuer));
  let again = [];
  for (let i = 0; i < 100; i++) {
    await sleep(100);
    if (!(await at(issuer, 1000))) continue;
    const onLogin = await page.eval("!!document.querySelector('input[name=username]')").catch(() => false);
    if (onLogin) {
      await page.eval(`(() => {
        const set = (name, value) => { const el = document.querySelector('input[name=' + name + ']');
          el.value = value; el.dispatchEvent(new Event('input', { bubbles: true })); };
        set('username', 'oauthuser'); set('password', 'oauthpass');
        document.querySelector('input[name=username]').form.requestSubmit(); return true; })()`);
      continue;
    }
    again = await buttons().catch(() => []);
    if (again.some((b) => /^continue/i.test(b))) break;
  }
  info(`second consent page buttons: ${JSON.stringify(again)}`);
  // Cancel is a link under the buttons.
  ok("oauth: Cancel on the consent page", await press("/^cancel$/i"));
  ok("oauth: back at the page after Cancel", await at(pageOrigin));
  ok("oauth: the refusal is named", await page.waitText("not completed (access_denied)", 30000));
  ok("oauth: the refused login's copy is taken", (await page.eval(underWay)) === true);
  await page.screenshot("13-oauth-refused.png");
}

// --- 5a-1. Old logins: the newest of the account stays, the others go after 30 days --
// Three logins of one account (its own, not alice's), each over the one before. Their dates
// are set back, as after 30 days; the stores are real ones.

export async function oldLogins() {
  const homeserver = new URL(sessionUrl).origin;
  const runTag = `${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 6)}`;
  const user = `ol_${runTag}`;
  const password = `ol_${runTag}_pw9`;
  const roomName = `Old logins ${Date.now() % 100000}`;
  noted.secret("password", password);
  noted.named("user", user);
  const api = async (method, path, token, body) => {
    const res = await fetch(`${homeserver}/_matrix/client/v3/${path}`, {
      method,
      headers: { "Content-Type": "application/json", ...(token ? { Authorization: `Bearer ${token}` } : {}) },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(15000),
    });
    return { ok: res.ok, status: res.status, json: await res.json().catch(() => null) };
  };
  const DAY = 24 * 60 * 60;
  const nowSecs = () => Math.floor(Date.now() / 1000);
  const REMOVED = "old logins removed, their stores go at the next start";
  const linesBefore = consoleLines.length;
  const removedLines = () => consoleLines.slice(linesBefore).filter((line) => line.includes(REMOVED));

  // What the page keeps, by the stores of the logins (`logins`, in their order): never printed.
  const page = await Page.open("old-logins", null);
  // Puts the page to sleep in the middle of what a start deletes, where asked to: the second
  // database is under way, the next ones are not asked for yet.
  await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: `(() => {
    const ask = IDBFactory.prototype.deleteDatabase;
    let asked = 0;
    IDBFactory.prototype.deleteDatabase = function (...args) {
      const request = Reflect.apply(ask, this, args);
      asked += 1;
      if (asked === 2 && sessionStorage.getItem("smoke.sleep")) {
        sessionStorage.removeItem("smoke.sleep");
        Promise.resolve().then(() => {
          document.dispatchEvent(new Event("freeze"));
          window.__asleep = true;
        });
      }
      return request;
    };
  })()` });
  const logins = [];
  const keeps = async () => {
    const kept = await page.eval(`(async () => {
      const json = (key) => { try { return JSON.parse(localStorage.getItem(key)); } catch (e) { return null; } };
      const places = [];
      for (let n = 1; n <= 20; n++) {
        const record = json("mr.previous." + n + ".session");
        const key = localStorage.getItem("mr.previous." + n + ".passphrase") !== null;
        if (record || key) places.push({ n, store: record?.store ?? null, at: record?.set_aside_at ?? null, key });
      }
      return { running: json("mr.session")?.store ?? null, places, noted: json("mr.logged_out") ?? [],
        dbs: (await indexedDB.databases()).map((d) => d.name).filter((name) => name.startsWith("mr-")) };
    })()`);
    const which = (store) => "ABC"[logins.findIndex((login) => login.store === store)] ?? "?";
    return {
      running: kept.running === null ? "" : which(kept.running),
      aside: kept.places.map((place) => `${which(place.store)}${place.key ? "" : " without its key"}`).join(),
      dates: Object.fromEntries(kept.places.map((place) => [which(place.store), place.at])),
      noted: kept.noted.map(which).join(),
      stores: logins.filter((login) => kept.dbs.includes(`${login.store}::matrix-sdk-crypto`))
        .map((login) => which(login.store)).join(),
      ofA: kept.dbs.filter((name) => logins[0] && name.startsWith(logins[0].store)).length,
      others: kept.dbs.filter((name) => !logins.some((login) => name.startsWith(`${login.store}`))).length,
    };
  };
  const waitKeeps = async (done, timeout = 20000) => {
    const end = Date.now() + timeout;
    let now = await keeps();
    while (!done(now) && Date.now() < end) {
      await sleep(200);
      now = await keeps();
    }
    return now;
  };
  // `change` is given the record of each session set aside, and its login's letter.
  const changeRecords = (change) => page.eval(`(() => {
    const stores = ${JSON.stringify(logins.map((login) => login.store))};
    for (let n = 1; n <= 20; n++) {
      const key = "mr.previous." + n + ".session";
      const record = JSON.parse(localStorage.getItem(key));
      if (!record) continue;
      (${change})(record, "ABC"[stores.indexOf(record.store)]);
      localStorage.setItem(key, JSON.stringify(record));
    }
    return true;
  })()`);
  const logIn = async () => {
    await page.waitText("Log in to Matrix", 60000);
    await page.clearField();
    await page.type(homeserver);
    await page.key("Tab", "Tab", 9);
    await page.type(user);
    await page.key("Tab", "Tab", 9);
    await page.type(password);
    await page.key("Enter", "Enter", 13);
    const synced = (await page.waitFor((t) => isSyncedScreen(t), "a login's first sync", 60000)) &&
      (await afterLogin(page, user));
    const record = await page.eval("JSON.parse(localStorage.getItem('mr.session'))");
    if (record) {
      noted.kept(record);
      noted.secret("passphrase", await page.eval("localStorage.getItem('mr.passphrase')"));
      logins.push({ store: record.store, token: record.tokens?.access ?? "" });
    }
    return synced && !!record;
  };
  // The running session as the server's end of it leaves it, and the login screen.
  const endLogin = async () => {
    await page.eval(`(() => {
      const record = JSON.parse(localStorage.getItem("mr.session"));
      record.ended = true;
      delete record.tokens;
      localStorage.setItem("mr.session", JSON.stringify(record));
    })()`);
    await page.navigate(sessionUrl);
    const there = await page.waitText("Log in to Matrix", 60000);
    await api("POST", "logout", logins.at(-1)?.token, {}).catch(() => {});
    return there;
  };
  const startAgain = async () => {
    await page.navigate(sessionUrl);
    return (await page.waitFor((t) => isSyncedScreen(t), "the session after a reload", 60000)) &&
      (await afterStart(page, user));
  };
  const openRoom = async (text) => {
    await page.key("k", "KeyK", 75, 2);
    await page.type(roomName.toLowerCase());
    if (await page.waitText(roomName, 30000)) await page.key("Enter", "Enter", 13);
    const opened = await page.waitFor((t) => t.split("\n")[0].includes(roomName), "the room of the old logins", 30000);
    return opened && (!text || (await page.waitText(text, 30000)));
  };
  // Another tab, which has one of the databases open.
  let holder = null;
  let setup = null;
  let roomId = "";
  // How many encrypted events the room has on the server, and whether it has others that
  // are messages.
  const onServer = async () => {
    const got = await api("GET", `rooms/${encodeURIComponent(roomId)}/messages?dir=b&limit=50`, setup);
    const types = (got.json?.chunk ?? []).map((event) => event.type);
    return { encrypted: types.filter((type) => type === "m.room.encrypted").length, plain: types.includes("m.room.message") };
  };
  const say = async (text, count) => {
    await page.key("3", "Digit3", 51, 1); // Alt-3 focus composer
    await sleep(100);
    await page.type(text);
    await page.key("Enter", "Enter", 13);
    let there = await onServer();
    for (let i = 0; i < 100 && there.encrypted < count; i++) {
      await sleep(200);
      there = await onServer();
    }
    return there.encrypted === count && !there.plain && (await page.waitText(text, 10000));
  };
  try {
    const registration = { username: user, password, inhibit_login: true };
    let registered = await api("POST", "register", null, registration);
    if (registered.status === 401 && registered.json?.session) {
      registration.auth = { type: "m.login.registration_token",
        token: process.env.MATRIX_RAT_TEST_REG_TOKEN || "devtoken", session: registered.json.session };
      registered = await api("POST", "register", null, registration);
    }
    const auth = (await api("POST", "login", null, { type: "m.login.password",
      identifier: { type: "m.id.user", user }, password, initial_device_display_name: "smoke old-logins setup" })).json;
    setup = auth?.access_token ?? null;
    noted.answered(auth);
    if (setup) {
      roomId = (await api("POST", "createRoom", setup, { name: roomName, preset: "private_chat",
        initial_state: [{ type: "m.room.encryption", state_key: "", content: { algorithm: "m.megolm.v1.aes-sha2" } }] })).json?.room_id ?? "";
      noted.named("room", roomId);
    }

    // Three logins. The dates come with the setting aside, and nothing goes yet.
    const began = nowSecs();
    await page.navigate(sessionUrl);
    const allIn = registered.ok && !!roomId &&
      (await logIn()) && (await endLogin()) && (await logIn()) && (await endLogin()) && (await logIn());
    await sleep(2000);
    const three = await keeps();
    ok("old-logins: each login sets the one before it aside, with a date, its key and its stores",
      allIn && three.running === "C" && three.aside === "A,B" && three.stores === "A,B,C" && three.noted === "" &&
        three.dates.A >= began && three.dates.B > three.dates.A && three.dates.B <= nowSecs() && removedLines().length === 0,
      JSON.stringify({ allIn, ...three, dates: Object.values(three.dates).map((at) => at - began) }));

    // As matrix-rat 1.9.1 leaves them: without dates. They get them now.
    await changeRecords("(record) => { delete record.set_aside_at; }");
    const before = nowSecs();
    const dated = (await startAgain()) &&
      (await waitKeeps((now) => now.dates.A !== null && now.dates.B !== null));
    ok("old-logins: those of an older build get their dates at the first sync, and stay",
      !!dated && dated.aside === "A,B" && dated.stores === "A,B,C" && dated.noted === "" &&
        dated.dates.A >= before - 1 && dated.dates.B > dated.dates.A && dated.dates.B <= nowSecs() && removedLines().length === 0,
      JSON.stringify({ ...dated, dates: Object.values(dated?.dates ?? {}).map((at) => at && at - before) }));

    const first = `the first secret of the third login ${Date.now()}`;
    const second = `and its second ${Date.now()}`;
    noted.secret("text", first, second);
    const wrote = (await openRoom()) && (await say(first, 1));

    // More than 30 days later: the older one's entries go once the session has synced, its
    // databases at the start after that.
    await changeRecords(`(record, login) => { record.set_aside_at -= (login === "A" ? 40 : 35) * ${DAY}; }`);
    const later = (await startAgain()) && (await waitKeeps((now) => now.aside !== "A,B"));
    const said = removedLines();
    ok("old-logins: after 30 days the older one's entries go once the session runs, and its stores are noted",
      wrote && !!later && later.running === "C" && later.aside === "B" && later.noted === "A" && later.stores === "A,B,C" &&
        said.length === 1 && said[0].endsWith(`${REMOVED}: 1`),
      JSON.stringify({ wrote, ...later, dates: undefined, said: said.length }));

    // Another tab has one of its databases open: the browser cannot delete that one now, so
    // it stays noted for the start after. The rest go.
    holder = await Page.open("old-logins-holder", new URL("manifest.webmanifest", sessionUrl).href,
      1280, 800, "dark", page.context);
    const held = await holder.eval(`new Promise((resolve) => {
      const request = indexedDB.open(${JSON.stringify(`${logins[0]?.store}::matrix-sdk-crypto`)});
      request.onsuccess = () => { window.__held = request.result; resolve(true); };
      request.onerror = () => resolve(false);
    })`);
    // And this start goes to sleep in the middle: the rest is not deleted then, nor forgotten.
    await page.eval("sessionStorage.setItem('smoke.sleep', '1')");
    await page.navigate(sessionUrl);
    let slept = false;
    for (let i = 0; i < 300 && !slept; i++) {
      await sleep(100);
      slept = (await page.eval("window.__asleep === true").catch(() => false)) === true;
    }
    // What was under way comes to its end, and then nothing more goes.
    if (slept) await waitKeeps((now) => now.ofA < later.ofA, 5000);
    await sleep(1000);
    const asleep = await keeps();
    ok("old-logins: a start that goes to sleep in the middle of deleting leaves the rest, still noted, and nothing else is gone",
      slept && asleep.running === "C" && asleep.aside === "B" && asleep.noted === "A" && asleep.stores === "A,B,C" &&
        asleep.ofA > 1 && asleep.ofA < later.ofA && asleep.others === 0,
      JSON.stringify({ slept, ...asleep, dates: undefined }));
    // It wakes, and loads itself again: that start goes on with it.
    await page.eval("document.dispatchEvent(new Event('resume'))");
    let anew = false;
    for (let i = 0; i < 300 && !anew; i++) {
      await sleep(100);
      anew = (await page.eval("document.readyState === 'complete' && window.__asleep === undefined").catch(() => false)) === true;
    }
    const woke = anew && (await page.waitFor((t) => isSyncedScreen(t), "the session after the sleep", 60000)) &&
      (await afterStart(page, user));
    const blocked = woke && (await keeps());
    await holder.eval("window.__held?.close()");
    await holder.close();
    holder = null;
    ok("old-logins: awake, it loads again and deletes the rest; one that another tab still uses stays noted, for the start after",
      held && !!blocked && blocked.running === "C" && blocked.aside === "B" && blocked.noted === "A" &&
        blocked.stores === "A,B,C" && later.ofA > 1 && blocked.ofA === 1,
      JSON.stringify({ held, anew, ...blocked, dates: undefined }));

    const again = (await startAgain()) && (await keeps());
    const reads = (await openRoom(first)) && (await say(second, 2)) && (await page.waitText(first, 5000));
    ok("old-logins: then nothing of it is left, and nothing else is gone: the session runs on and reads its encrypted messages",
      !!again && again.running === "C" && again.aside === "B" && again.noted === "" && again.stores === "B,C" &&
        again.ofA === 0 && again.others === 0 && reads,
      JSON.stringify({ ...again, dates: undefined, reads }));
    await page.screenshot("old-logins.png");

    // The logout still takes the newest one with it, and says so.
    const asks = await askLogOut(page);
    const counts = settingsWords(await page.text()).match(/Logging out also deletes the .*? login/)?.[0] ?? "";
    await page.key("Enter", "Enter", 13);
    const out = await page.waitText("Log in to Matrix", 60000);
    const none = await waitKeeps((now) => now.stores === "" && now.noted === "");
    ok("old-logins: a logout deletes the newest one too, and its confirmation counts that one alone",
      asks && counts === "Logging out also deletes the store kept here from an earlier login" && out && none.running === "" && none.aside === "" && none.stores === "" && none.noted === "",
      JSON.stringify({ asks, counts, out, ...none, dates: undefined }));
  } finally {
    await holder?.close().catch(() => {});
    await page.close().catch(() => {});
    if (setup && roomId) {
      await api("POST", `rooms/${encodeURIComponent(roomId)}/leave`, setup, {}).catch(() => {});
      await api("POST", `rooms/${encodeURIComponent(roomId)}/forget`, setup, {}).catch(() => {});
    }
    for (const token of [...logins.map((login) => login.token), setup]) {
      if (token) await api("POST", "logout", token, {}).catch(() => {});
    }
  }
}

// --- 9. The end of a session: a freeze, a logout, another tab's --------------------
// Tokens refreshed while the page was frozen are in the record once it runs again; the
// notifications go with the login (and only with it); a tab that stopped shows nothing of
// the chat any more, and lets go of all it held when the login ends in the other tab (a
// logout, or the server's end of it), and only then. A page whose own session ends goes on
// as it is, and holds nothing of the chat behind its login screen.
export async function sessionEnd() {
  const homeserver = new URL(sessionUrl).origin;
  const inOldDocument = "window.__endOld === 1";
  // The three a login may have left: a room's, a reminder's, one without a tag.
  const showNotifications = (page) => page.eval(`(async () => {
    const reg = await navigator.serviceWorker.ready;
    // Without requireInteraction the headless browser closes them itself after a while.
    await reg.showNotification("room", { tag: "mr-room-" + "0".repeat(32), requireInteraction: true });
    await reg.showNotification("reminder", { tag: "mr-rem-" + "1".repeat(32), requireInteraction: true });
    await reg.showNotification("untagged", { requireInteraction: true });
    return (await reg.getNotifications()).length;
  })()`);
  const notifications = (page) => page.eval(`(async () => {
    const reg = await navigator.serviceWorker.getRegistration();
    return reg ? (await reg.getNotifications()).length : -1;
  })()`).catch(() => -1);
  const waitNotifications = async (page, want, timeout = 5000) => {
    const end = Date.now() + timeout;
    let count = await notifications(page);
    while (count !== want && Date.now() < end) {
      await sleep(100);
      count = await notifications(page);
    }
    return count;
  };
  const openRoom = async (page, name, marker) => {
    await page.key("k", "KeyK", 75, 2);
    await page.type(name.toLowerCase());
    if (await page.waitText(name, 30000)) await page.key("Enter", "Enter", 13);
    return page.waitText(marker, 30000);
  };
  const linesWith = (text) => consoleLines.filter((line) => line.includes(text)).length;

  const tabA = await Page.open("end-a", null);
  let tabB = null;
  let tabC = null;
  let laterToken = "";
  let spacer = null;
  let token = "";
  let roomId = "";
  try {
    // The test server gives a password login no refresh token: the page's own fetch adds
    // one, says once that the access token ran out, and answers the refresh when the page
    // wakes, before the app can have its worker lock again.
    await tabA.cmd("Page.addScriptToEvaluateOnNewDocument", {
      source: `(() => {
        const st = window.__endTokens = { arm: false, access: null, refused: 0, asked: 0, answered: 0, go: null, slowLock: false };
        const answer = (url, status, body) => {
          const res = new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });
          Object.defineProperty(res, "url", { value: url });
          return res;
        };
        const origFetch = window.fetch;
        window.fetch = async function (input, init) {
          const url = typeof input === "string" ? input : (input && input.url) || "";
          const method = String((init && init.method) || (input && input.method) || "GET").toUpperCase();
          if (method === "POST" && url.endsWith("/v3/login")) {
            const res = await origFetch.apply(this, arguments);
            const body = await res.json();
            if (body.access_token) {
              st.access = body.access_token;
              body.refresh_token = "smoke-refresh-one";
            }
            return answer(url, res.status, body);
          }
          if (st.arm && method === "PUT" && url.includes("/send/")) {
            st.arm = false;
            st.refused += 1;
            return answer(url, 401, { errcode: "M_UNKNOWN_TOKEN", error: "expired", soft_logout: true });
          }
          if (method === "POST" && url.endsWith("/v3/refresh")) {
            st.asked += 1;
            await new Promise((go) => { st.go = go; });
            st.answered += 1;
            return answer(url, 200, { access_token: st.access, refresh_token: "smoke-refresh-two" });
          }
          return origFetch.apply(this, arguments);
        };
        document.addEventListener("resume", () => {
          if (!st.go) return;
          st.slowLock = true;
          st.go();
          st.go = null;
        }, true);
        const origRequest = LockManager.prototype.request;
        LockManager.prototype.request = function (name) {
          if (name !== "mr.worker" || !st.slowLock) return origRequest.apply(this, arguments);
          st.slowLock = false;
          return new Promise((done) => setTimeout(done, 500)).then(() => origRequest.apply(this, arguments));
        };
      })()`,
    });
    await tabA.navigate(sessionUrl);
    await tabA.waitText("Log in to Matrix", 60000);
    noted.secret("password", "bobpass");
    noted.secret("token", "smoke-refresh-one", "smoke-refresh-two");
    await tabA.clearField();
    await tabA.type(homeserver);
    await tabA.key("Tab", "Tab", 9);
    await tabA.type("bob");
    await tabA.key("Tab", "Tab", 9);
    await tabA.type("bobpass");
    await tabA.key("Enter", "Enter", 13);
    const loggedIn = (await tabA.waitFor((t) => isSyncedScreen(t), "the session-end login", 60000)) &&
      (await afterLogin(tabA, "bob"));
    const record = await tabA.eval("JSON.parse(localStorage.getItem('mr.session'))");
    if (record) {
      noted.kept(record);
      token = record.tokens?.access ?? "";
    }
    const roomName = `End ${Date.now() % 100000}`;
    const marker = `end-known-message-${Date.now()}`;
    const draft = `end-unsent-draft-${Date.now()}`;
    noted.secret("text", marker, draft);
    const api = (method, path, body, as = token) => fetch(`${homeserver}/_matrix/client/v3/${path}`, {
      method,
      headers: { Authorization: `Bearer ${as}`, "Content-Type": "application/json" },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(10000),
    });
    const created = await api("POST", "createRoom", { name: roomName, preset: "private_chat" });
    roomId = created.ok ? (await created.json()).room_id : "";
    await api("PUT", `rooms/${encodeURIComponent(roomId)}/send/m.room.message/end_${Date.now()}`,
      { msgtype: "m.text", body: marker });
    const roomOpen = await openRoom(tabA, roomName, marker);

    // 9a. A message is refused for a token that ran out, the refresh is under way, and
    //     the page freezes; the answer comes as it wakes, before its worker lock is back. If
    //     the SDK wants to store something by then, that is refused, and the page loads
    //     again. Either way the record has the new tokens, and the message is sent once.
    const refreshOf = (page) => page.eval("JSON.parse(localStorage.getItem('mr.session') || '{}').tokens?.refresh ?? null");
    const refreshBefore = await refreshOf(tabA);
    await tabA.key("3", "Digit3", 51, 1); // Alt-3 focus composer
    await sleep(100);
    const oldTokenText = "a message with an old token";
    await tabA.type(oldTokenText);
    await tabA.eval("window.__endTokens.arm = true");
    await tabA.key("Enter", "Enter", 13);
    let refreshing = false;
    for (let i = 0; i < 100 && !refreshing; i++) {
      await sleep(100);
      refreshing = await tabA.eval("window.__endTokens.go !== null");
    }
    const frozenBefore = linesWith("page frozen: paused sync and released worker lock");
    const resumedBefore = linesWith("page resumed: re-acquired worker lock and resumed sync");
    const LOADS = "a write was refused while the page was frozen: this page loads again";
    const loadsBefore = linesWith(LOADS);
    await tabA.cmd("Emulation.setFocusEmulationEnabled", { enabled: false });
    spacer = await Page.open("end-spacer", "about:blank", 1280, 800, "dark", tabA.browserContextId, false);
    await sleep(200);
    await tabA.cmd("Page.setWebLifecycleState", { state: "frozen" });
    await sleep(500);
    await tabA.cmd("Page.setWebLifecycleState", { state: "active" });
    let [resumed, loadsAgain] = [false, false];
    for (let i = 0; i < 100 && !resumed && !loadsAgain; i++) {
      await sleep(100);
      resumed = linesWith("page resumed: re-acquired worker lock and resumed sync") > resumedBefore;
      loadsAgain = linesWith(LOADS) > loadsBefore;
    }
    let refreshAfter = null;
    // Well inside the 30 s after which a save that failed is tried again.
    for (let i = 0; i < 50 && refreshAfter !== "smoke-refresh-two"; i++) {
      await sleep(100);
      refreshAfter = await refreshOf(tabA).catch(() => null);
    }
    const inRoom = async () => {
      const res = await fetch(`${homeserver}/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/messages?dir=b&limit=20`,
        { headers: { Authorization: `Bearer ${token}` }, signal: AbortSignal.timeout(10000) }).catch(() => null);
      const { chunk = [] } = res?.ok ? await res.json() : {};
      return chunk.filter((event) => event.content?.body === oldTokenText).length;
    };
    for (let i = 0; i < 60 && (await inRoom()) === 0; i++) await sleep(250);
    // A page in the background that loaded again draws nothing.
    await spacer.close();
    spacer = null;
    await tabA.cmd("Page.bringToFront");
    const back = await tabA.waitFor((t) => isSyncedScreen(t) && t.includes(oldTokenText), "the page after its sleep", 30000);
    await sleep(1000);
    const sent = await inRoom();
    // The counts of a page that loaded again went with it.
    const tokens = await tabA.eval("(({ refused, asked, answered }) => ({ refused, asked, answered }))(window.__endTokens ?? {})");
    ok("session-end: tokens refreshed while the page was frozen are in the record once it runs again",
      loggedIn && roomOpen && refreshBefore === "smoke-refresh-one" && refreshing &&
        linesWith("page frozen: paused sync and released worker lock") > frozenBefore &&
        resumed !== loadsAgain && (loadsAgain || tokens.answered === 1) && back && sent === 1 &&
        refreshAfter === "smoke-refresh-two",
      JSON.stringify({ loggedIn, roomOpen, refreshing, resumed, loadsAgain, back, sent, ...tokens,
        before: refreshBefore === "smoke-refresh-one", after: refreshAfter === "smoke-refresh-two" }));
    await tabA.cmd("Emulation.setFocusEmulationEnabled", { enabled: true });

    // 9b. The notifications stay while the login does: at another start, at one that
    //     cannot read the record, and at one that asks to log in again.
    await send("Browser.grantPermissions", {
      permissions: ["notifications"],
      origin: homeserver,
      browserContextId: tabA.browserContextId,
    });
    const shown = await showNotifications(tabA);
    const raw = await tabA.eval("localStorage.getItem('mr.session')");
    const stay = {};
    const startWith = async (name, record, there) => {
      await tabA.eval(`localStorage.setItem('mr.session', ${JSON.stringify(record)}); true`);
      await tabA.navigate(sessionUrl);
      const up = await tabA.waitFor(there, name, 60000);
      await sleep(1500);
      stay[name] = up ? await notifications(tabA) : -1;
    };
    await startWith("a damaged record", "{", (t) => t.includes("The saved session could not be read"));
    const soft = { ...JSON.parse(raw), soft_logout: true };
    delete soft.tokens;
    await startWith("a login again", JSON.stringify(soft), (t) => t.includes("Re-authenticate session"));
    await startWith("the session", raw, (t) => isSyncedScreen(t));
    ok("session-end: notifications stay at a start with the session, with one that cannot be read, and with one to log in to again",
      shown === 3 && Object.values(stay).every((count) => count === 3), JSON.stringify({ shown, ...stay }));

    // 9c. Another tab takes the session over: the stopped tab offers what was being
    //     written, names what its Reload loses, and holds none of the chat's text.
    await afterStart(tabA, "bob");
    const roomAgain = await openRoom(tabA, roomName, marker);
    await tabA.key("3", "Digit3", 51, 1);
    await sleep(100);
    await tabA.type(draft);
    const typed = await tabA.waitText(draft, 5000);
    await tabA.eval(`(() => {
      const dt = new DataTransfer();
      dt.items.add(new File(["a note"], "end-note.txt", { type: "text/plain" }));
      document.getElementById("term").dispatchEvent(
        new DragEvent("drop", { bubbles: true, cancelable: true, dataTransfer: dt }));
    })()`);
    const fileWaits = await tabA.waitText("end-note.txt", 8000);
    tabB = await Page.open("end-b", sessionUrl, 1280, 800, "dark", tabA.browserContextId);
    const choice = await tabB.waitOverlay((o) => o.shown && o.button === "Use here", "Use here");
    if (choice?.button === "Use here") await tabB.clickOverlayButton();
    const running = (await tabB.waitFor((t) => isSyncedScreen(t), "the session in the other tab", 60000)) &&
      (await afterStart(tabB, "bob"));
    const stopped = await tabA.waitOverlay((o) => o.shown && o.text.includes("this page stopped"), "the first tab's stop");
    const left = `(() => ({ term: document.getElementById('term')?.textContent.length ?? 0,
      marker: document.body.textContent.includes(${JSON.stringify(marker)}),
      draft: !document.getElementById('overlay-draft').hidden }))()`;
    const afterStop = await tabA.eval(left);
    ok("session-end: a tab that stopped keeps nothing of the chat on the page, and offers the unsent draft",
      roomAgain && typed && running && !!stopped?.shown && afterStop.term === 0 && !afterStop.marker && afterStop.draft,
      JSON.stringify({ roomAgain, typed, running, stopped: !!stopped?.shown, ...afterStop }));
    ok("session-end: a tab that stopped for another names the file its Reload loses",
      fileWaits && stopped?.text === "matrix-rat was opened in another tab or window; this page stopped. Reload to use it here. " +
        "Files or a recording that were not sent have to be added again.",
      JSON.stringify({ fileWaits, text: stopped?.text }));
    await tabA.screenshot("end-stopped.png");

    // 9d. The logout in the other tab. (A third tab waits at "Use here" meanwhile: for 9f.)
    tabC = await Page.open("end-c", sessionUrl, 1280, 800, "dark", tabA.browserContextId);
    const waits = await tabC.waitOverlay((o) => o.shown && o.button === "Use here", "Use here");
    const shownAgain = await showNotifications(tabB);
    await tabA.eval("window.__endOld = 1");
    await tabB.eval(`(() => {
      window.__endOld = 1;
      const orig = ServiceWorkerRegistration.prototype.getNotifications;
      ServiceWorkerRegistration.prototype.getNotifications = function (filter) {
        if (!(filter && filter.tag)) sessionStorage.setItem("smoke.asked", "1");
        return orig.apply(this, arguments);
      };
    })()`);
    await tabB.cmd("Page.bringToFront");
    await logOut(tabB);
    const reloaded = async (page, timeout) => {
      const end = Date.now() + timeout;
      while (Date.now() < end) {
        await sleep(100);
        if ((await page.eval(`document.readyState === 'complete' && !(${inOldDocument})`).catch(() => false)) === true) return true;
      }
      return false;
    };
    const loggedOut = (await reloaded(tabB, 30000)) && (await tabB.waitText("Log in to Matrix", 60000));
    const askedAtLogout = await tabB.eval("sessionStorage.getItem('smoke.asked') === '1'");
    const leftAfterLogout = await waitNotifications(tabB, 0);
    ok("session-end: a logout closes every notification of the app's, a reminder's too",
      shownAgain >= 3 && loggedOut && askedAtLogout && leftAfterLogout === 0,
      JSON.stringify({ shownAgain, loggedOut, askedAtLogout, leftAfterLogout }));
    const tabAReloaded = await reloaded(tabA, 10000);
    const said = await tabA.waitOverlay((o) => o.shown && o.text.includes("logged out in another tab"), "the logout's word", 10000);
    const afterEnd = await tabA.eval(left);
    // Neither the mark of that reload nor the room this tab had open.
    const leftKeys = await tabA.eval("Object.keys(sessionStorage).filter((k) => k.startsWith('mr.'))");
    await sleep(1000);
    const overlayB = await tabB.overlay();
    ok("session-end: the logout loads the stopped tab again: no draft on offer, and the tab that logged out has the login screen",
      tabAReloaded && !!said?.shown && said.text === "matrix-rat was logged out in another tab or window; this page stopped. Reload to use it here." &&
        said.linkText === "Reload" && said.button === null && !said.grid &&
        afterEnd.term === 0 && !afterEnd.marker && !afterEnd.draft && leftKeys.length === 0 && !overlayB.shown,
      JSON.stringify({ tabAReloaded, text: said?.text, ...afterEnd, leftKeys, otherTab: overlayB.shown ? overlayB.text : null }));
    await tabA.screenshot("end-logged-out-elsewhere.png");
    // The service worker asks the pages whose a click on a notification is, and waits for
    // one that does not answer as for one that is still starting.
    const answers = await evalInWorker(tabA.browserContextId, homeserver, `(async () => {
      const list = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
      return Promise.all(list.map((client) => new Promise((resolve) => {
        const channel = new MessageChannel();
        setTimeout(() => resolve("none"), 1000);
        channel.port1.onmessage = (ev) => resolve(ev.data.pending ? "starting" : "answered");
        client.postMessage({ type: "notice-probe" }, [channel.port2]);
      })));
    })()`);
    ok("session-end: every tab answers the service worker, also the one that says it was logged out",
      answers.length === 3 && answers.every((answer) => answer === "answered"), answers.join(" "));

    // 9e. Notifications that outlived the logout (the page was gone before the browser
    //     had listed them): the next start without a session closes them.
    const shownWithout = await showNotifications(tabB);
    await tabB.navigate(sessionUrl);
    const loginScreen = await tabB.waitText("Log in to Matrix", 60000);
    const leftAfterStart = await waitNotifications(tabB, 0);
    ok("session-end: a start without a session closes the notifications an earlier login left",
      shownWithout === 3 && loginScreen && leftAfterStart === 0,
      JSON.stringify({ shownWithout, loginScreen, leftAfterStart }));

    // 9f. The tab that waited at "Use here" during the logout takes over and logs in; then
    //     it is taken over itself. That login lives: the tab offers its unsent draft, and
    //     says nothing of a logout.
    await tabC.cmd("Page.bringToFront");
    if (waits?.button === "Use here") await tabC.clickOverlayButton();
    await tabC.waitText("Log in to Matrix", 60000);
    await tabC.clearField();
    await tabC.type(homeserver);
    await tabC.key("Tab", "Tab", 9);
    await tabC.type("bob");
    await tabC.key("Tab", "Tab", 9);
    await tabC.type("bobpass");
    await tabC.key("Enter", "Enter", 13);
    const loggedInAgain = (await tabC.waitFor((t) => isSyncedScreen(t), "the login after the logout", 60000)) &&
      (await afterLogin(tabC, "bob"));
    const later = await tabC.eval("JSON.parse(localStorage.getItem('mr.session'))");
    if (later) {
      laterToken = later.tokens?.access ?? "";
      noted.kept(later);
    }
    const roomThere = await openRoom(tabC, roomName, marker);
    await tabC.key("3", "Digit3", 51, 1);
    await sleep(100);
    await tabC.type(draft);
    const typedAgain = await tabC.waitText(draft, 5000);
    await tabC.eval("window.__endOld = 1");
    // What this page makes of pictures and lets go of again, for 9g.
    await tabB.cmd("Page.addScriptToEvaluateOnNewDocument", {
      source: `(() => {
        const held = window.__endHeld = { bitmaps: new Set(), urls: new Map() };
        const make = window.createImageBitmap;
        window.createImageBitmap = async function () {
          const bitmap = await make.apply(this, arguments);
          held.bitmaps.add(bitmap);
          return bitmap;
        };
        const close = ImageBitmap.prototype.close;
        ImageBitmap.prototype.close = function () {
          held.bitmaps.delete(this);
          return close.apply(this, arguments);
        };
        const [create, revoke] = [URL.createObjectURL, URL.revokeObjectURL];
        URL.createObjectURL = function (object) {
          const url = create.apply(this, arguments);
          held.urls.set(url, object.type);
          return url;
        };
        URL.revokeObjectURL = function (url) {
          held.urls.delete(url);
          return revoke.apply(this, arguments);
        };
      })()`,
    });
    await tabB.navigate(sessionUrl);
    const choiceB = await tabB.waitOverlay((o) => o.shown && o.button === "Use here", "Use here");
    await tabB.cmd("Page.bringToFront");
    if (choiceB?.button === "Use here") await tabB.clickOverlayButton();
    const runsInB = (await tabB.waitFor((t) => isSyncedScreen(t), "the later session in the other tab", 60000)) &&
      (await afterStart(tabB, "bob"));
    const stoppedC = await tabC.waitOverlay((o) => o.shown && o.text.includes("this page stopped"), "the later tab's stop");
    const sameC = await tabC.eval(inOldDocument);
    const afterStopC = await tabC.eval(left);
    ok("session-end: a tab that saw a logout and was logged in to again keeps its unsent draft at a later takeover",
      loggedInAgain && roomThere && typedAgain && runsInB && sameC === true &&
        stoppedC?.text === "matrix-rat was opened in another tab or window; this page stopped. Reload to use it here." &&
        afterStopC.term === 0 && !afterStopC.marker && afterStopC.draft,
      JSON.stringify({ loggedInAgain, roomThere, typedAgain, runsInB, sameC, text: stoppedC?.text, ...afterStopC }));

    // 9g. The server ends that login (its device is logged out from elsewhere). A server may
    //     refuse the refresh of its tokens with a 403 then, as Tuwunel does: the app cannot
    //     tell that from a login that only has to be confirmed, and asks for the password of
    //     the same device. That login may live, so the stopped tab stays as it is, with its
    //     draft; logged out there, it is over for both.
    //     That tab goes on in the same page. It has a picture, a draft and the emoji picker
    //     open as its session ends, and the picture was just saved: the page alone keeps the
    //     address of a download, for a minute.
    const holds = () => tabB.eval(`(() => {
      const hidden = (id) => document.getElementById(id).hidden;
      return {
        text: document.body.textContent.includes(${JSON.stringify(marker)}),
        draft: document.body.textContent.includes(${JSON.stringify(draft)}) ||
          [...document.querySelectorAll("input, textarea")].some((el) => el.value.includes(${JSON.stringify(draft)})),
        layers: document.getElementById("avatars").children.length,
        picker: document.getElementById("emoji-scroll").children.length,
        open: ["emoji-overlay", "quick-react-pill", "backdrop", "video-overlay"].filter((id) => !hidden(id)),
        bitmaps: window.__endHeld.bitmaps.size,
        urls: [...window.__endHeld.urls.values()].filter((type) => type !== "audio/wav").length,
        // The clip of silence that readies the video element at a tap: it stays for the next login.
        silent: [...window.__endHeld.urls.values()].filter((type) => type === "audio/wav").length,
      };
    })()`);
    const picture = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAAlC+aJAAAATklEQVR42u3PMQ0AAAgDsEmb/wtJSOAmaVIDzbSvRUBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEDgsuHaATwYqCyFAAAAAElFTkSuQmCC", "base64");
    const uploaded = await fetch(`${homeserver}/_matrix/media/v3/upload?filename=end.png`, {
      method: "POST",
      headers: { Authorization: `Bearer ${laterToken}`, "Content-Type": "image/png" },
      body: picture,
      signal: AbortSignal.timeout(10000),
    });
    if (!uploaded.ok) throw new Error(`session-end: the server took no picture (${uploaded.status})`);
    const mxc = (await uploaded.json()).content_uri;
    await api("PUT", `rooms/${encodeURIComponent(roomId)}/send/m.room.message/end_picture_${Date.now()}`, {
      msgtype: "m.image", body: "end.png", url: mxc,
      info: { mimetype: "image/png", w: 64, h: 64, size: picture.length },
    }, laterToken);
    const openInB = await openRoom(tabB, roomName, marker);
    let before = await holds();
    for (let i = 0; i < 100 && before.bitmaps === 0; i++) {
      await sleep(100);
      before = await holds();
    }
    await send("Browser.setDownloadBehavior", { behavior: "deny", browserContextId: tabB.browserContextId });
    const urlsAtFirst = before.urls;
    await tabB.key("2", "Digit2", 50, 1);
    await tabB.key("End", "End", 35);
    await tabB.key("s", "KeyS", 83);
    for (let i = 0; i < 100 && before.urls === urlsAtFirst; i++) {
      await sleep(100);
      before = await holds();
    }
    const savedInB = before.urls > urlsAtFirst;
    // And a video, whose window (with the file's name) was open and is closed again. It need
    // not play for that.
    await api("PUT", `rooms/${encodeURIComponent(roomId)}/send/m.room.message/end_video_${Date.now()}`, {
      msgtype: "m.video", body: `${marker}.webm`, url: mxc, info: { mimetype: "video/webm", size: picture.length },
    }, laterToken);
    const videoName = () => tabB.eval("document.getElementById('video-title').textContent");
    await tabB.waitText(`${marker}.webm`, 15000);
    await tabB.key("End", "End", 35);
    await tabB.key("o", "KeyO", 79, 0, "o");
    const namedInB = await until(async () => (await videoName()).includes(marker), 10000);
    await tabB.key("Escape", "Escape", 27);
    const closedInB = await until(async () => !(await holds()).open.includes("video-overlay"), 5000);
    const nameLeft = await videoName();
    const NAME_GONE = "session-end: the window of a video that is closed keeps no name of its file";
    ok(NAME_GONE,
      !!namedInB && !!closedInB && nameLeft === "",
      JSON.stringify({ namedInB: !!namedInB, closedInB: !!closedInB, left: nameLeft.length }));
    await tabB.key("3", "Digit3", 51, 1);
    await sleep(100);
    if (!(await tabB.text()).includes(draft)) await tabB.type(draft);
    await tabB.waitText(draft, 5000);
    const typedInB = (await holds()).draft;
    await tabB.key("e", "KeyE", 69, 1); // Alt-E
    for (let i = 0; i < 30 && before.picker === 0; i++) {
      await sleep(100);
      before = await holds();
    }
    // (Whatever the app asks for just then is refused, with the sync.)
    expectedFailures.push({ under: "/_matrix/client/", status: 401, after: NAME_GONE });
    await api("POST", "logout", {}, laterToken);
    await tabB.waitFor((t) => t.includes("Log in to Matrix") || t.includes("Re-authenticate session"), "the login's end", 60000);
    // (The login form has a backdrop of its own.)
    const opened = (held) => held.open.some((id) => id !== "backdrop");
    let after = await holds();
    for (let i = 0; i < 30 && (after.layers || after.bitmaps || after.urls || after.picker || opened(after)); i++) {
      await sleep(100);
      after = await holds();
    }
    const asksAgain = (await tabB.text()).includes("Re-authenticate session");
    if (asksAgain) {
      expectedFailures.push({ path: "/_matrix/client/v3/refresh", status: 403, after: NAME_GONE });
      const soft = await tabB.eval("(({ soft_logout: soft, tokens }) => ({ soft, tokens: !!tokens }))(JSON.parse(localStorage.getItem('mr.session')))");
      await sleep(3000);
      const [stillC, overlayC, leftC] = [await tabC.eval(inOldDocument), await tabC.overlay(), await tabC.eval(left)];
      ok("session-end: while a login the server ended waits for its password, the stopped tab stays and keeps its unsent draft",
        soft.soft === true && !soft.tokens && stillC === true && overlayC.text === stoppedC?.text && overlayC.linkText === "Reload" &&
          leftC.term === 0 && !leftC.marker && leftC.draft,
        JSON.stringify({ ...soft, same: stillC, text: overlayC.text, ...leftC }));
      expectedFailures.push({ under: "/_matrix/client/", status: 401,
        after: "session-end: while a login the server ended waits for its password, the stopped tab stays and keeps its unsent draft" });
      // Tab to "Log out" (its footer says so), then Enter.
      for (let i = 0; i < 4 && !(await tabB.text()).includes("Enter log out"); i++) {
        await tabB.key("Tab", "Tab", 9);
        await sleep(200);
      }
      if ((await tabB.text()).includes("Enter log out")) await tabB.key("Enter", "Enter", 13);
    }
    const endedInB = await tabB.waitText("Log in to Matrix", 60000);
    const tabCReloaded = await reloaded(tabC, 10000);
    const saidC = await tabC.waitOverlay((o) => o.shown && o.text.includes("logged out in another tab"), "the end's word", 10000);
    const afterEndC = await tabC.eval(left);
    ok("session-end: a login that the server ended loads the stopped tab again, too",
      sameC === true && endedInB && tabCReloaded && !!saidC?.shown && afterEndC.term === 0 && !afterEndC.marker && !afterEndC.draft,
      JSON.stringify({ asksAgain, endedInB, tabCReloaded, text: saidC?.text, ...afterEndC }));
    ok("session-end: a page whose session the server ended holds nothing of the chat behind its login screen",
      openInB && savedInB && typedInB && before.text && before.layers > 0 && before.bitmaps > 0 && before.picker > 0 &&
        before.open.includes("emoji-overlay") &&
        !after.text && !after.draft && after.layers === 0 && after.picker === 0 && !opened(after) &&
        after.bitmaps === 0 && after.urls === 0 && after.silent <= 1,
      JSON.stringify({ openInB, savedInB, typedInB, before, after }));
    // A page that is loaded with a room to open again and finds nobody logged in forgets that
    // room. When it loaded itself again stays, or it could do that without end.
    const loadedAt = await tabB.eval(`(() => {
      const now = String(Math.floor(Date.now() / 1000));
      sessionStorage.setItem("mr.open_room", ${JSON.stringify(roomId)});
      sessionStorage.setItem("mr.load_again", now);
      return now;
    })()`);
    await tabB.navigate(sessionUrl);
    const loginAsked = await tabB.waitText("Log in to Matrix", 60000);
    const remembered = await tabB.eval(
      "({ room: sessionStorage.getItem('mr.open_room') !== null, times: sessionStorage.getItem('mr.load_again') })");
    ok("session-end: a page loaded where the login is over forgets the room it had open",
      loginAsked && !remembered.room && remembered.times === loadedAt,
      JSON.stringify({ loginAsked, room: remembered.room, times: remembered.times === loadedAt }));
  } finally {
    if (spacer) await spacer.close().catch(() => {});
    if (tabC) await tabC.close().catch(() => {});
    if (tabB) await tabB.close().catch(() => {});
    await tabA.close().catch(() => {});
    if (token) {
      // The app's own logout ended this token when all went well: a login of its own then.
      const login = await fetch(`${homeserver}/_matrix/client/v3/login`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ type: "m.login.password", identifier: { type: "m.id.user", user: "bob" },
          password: "bobpass", initial_device_display_name: "smoke session-end cleanup" }),
        signal: AbortSignal.timeout(10000),
      }).then((res) => res.json()).catch(() => null);
      for (const old of [token, laterToken, login?.access_token]) {
        if (!old) continue;
        noted.secret("token", old);
        const post = (path) => fetch(`${homeserver}/_matrix/client/v3/${path}`, {
          method: "POST",
          headers: { Authorization: `Bearer ${old}`, "Content-Type": "application/json" },
          body: "{}",
          signal: AbortSignal.timeout(10000),
        }).catch(() => {});
        if (old === login?.access_token && roomId) {
          await post(`rooms/${encodeURIComponent(roomId)}/leave`);
          await post(`rooms/${encodeURIComponent(roomId)}/forget`);
        }
        await post("logout");
      }
    }
  }
}
