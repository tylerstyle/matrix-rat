// The first moments of a page: the login screen, and what an earlier login, a test build or a
// newer version of the app left in the browser. A login itself is in session.mjs and logins.mjs.

import { consoleLines, homeserver, noted, ok, pageUrl, sessionUrl, sleep } from "./driver/run.mjs";
import { networkUrls } from "./driver/network.mjs";
import { demoUrl, Page } from "./driver/page.mjs";
import { KEPT, timesSaid } from "./driver/login.mjs";
import { ask } from "./driver/server.mjs";
import { logInAtServer } from "./driver/accounts.mjs";

// --- Without ?demo: the login screen; answers of a login by the browser --------------

export async function plain() {
  const page = await Page.open("plain", pageUrl);
  const login = await page.waitText("Log in to Matrix");
  ok("without ?demo: the login screen", login);
  const text = await page.text();
  ok("the login screen offers the browser login on a loopback address", text.includes("Log in with browser"));
  ok("the browser login screen shows Paste text", text.includes("Paste text") && (await page.find("Paste text")) !== null);
  ok("without ?demo: no overlay", !(await page.overlay()).shown);
  const plainG = await page.geometry();
  const bar = await page.bar();
  ok("while running, #bar is hidden and #term starts at top 0 (bar version kept for stopped mode)",
    plainG.barHidden && plainG.term.top === 0 && /^matrix-rat \d+\.\d+\.\d+$/.test(bar),
    `top=${plainG.term.top}, hidden=${plainG.barHidden}, bar=${bar}`);
  const kept = await page.eval(KEPT);
  ok("nothing is kept before a login", !kept.record && !kept.passphrase && !kept.pending);
  await page.screenshot("1-login.png");

  // An answer with no login under way in this tab: named, and out of the address.
  for (const query of ["?code=c0de&state=5tate", "?error=access_denied&state=5tate"]) {
    await page.navigate(new URL(query, pageUrl).href);
    const named = await page.waitText("No OAuth login was started here");
    const search = await page.eval("location.search");
    ok(`an answer with no login under way is named and cleaned (${query.split("=")[0]})`,
      named && search === "", search ? "the address keeps its query" : "");
  }
  await page.screenshot("1-orphan.png");

  // A login under way in this tab (as login_browser leaves it in sessionStorage), and
  // its client id in the cache.
  const redirect = new URL(pageUrl).origin + new URL(pageUrl).pathname;
  const pending = (state) => JSON.stringify({
    homeserver: "https://matrix.example.org/", issuer: "https://account.example.org/",
    client_id: "01SMOKECLIENT", token_endpoint: "https://account.example.org/token",
    revocation_endpoint: "https://account.example.org/revoke",
    redirect_uri: redirect, state, verifier: "v".repeat(43), device_id: "SMOKEDEVICE",
    iss_required: false, typed_homeserver: "typed.example.net" });
  const cache = JSON.stringify({
    [`https://account.example.org/ https://matrix.example.org/ ${redirect}`]: "01SMOKECLIENT" });
  // Each case a login of its own, as real ones are: a login taken stays marked as such
  // (mr.oauth.under_way), and an answer with its state finishes nothing.
  const underWay = async (query, state) => {
    await page.eval(`(() => { sessionStorage.setItem('mr.oauth.pending', ${JSON.stringify(pending(state))});
      localStorage.setItem('mr.oauth.clients', ${JSON.stringify(cache)}); return true; })()`);
    await page.navigate(new URL(query, pageUrl).href);
  };

  // The answer of another login (its state): refused, without a request.
  await underWay("?code=c0de&state=0ther", "5tate1");
  ok("an answer whose state is not the login's is refused",
    await page.waitText("is not for the login"));
  // The answer names another account service (RFC 9207's iss): refused, without a request.
  await underWay(`?code=c0de&state=5tate2&iss=${encodeURIComponent("https://other.example/")}`, "5tate2");
  ok("an answer from another account service (iss) is refused",
    await page.waitText("not from the"));
  // The account service said no (error=access_denied, the right state).
  await underWay("?error=access_denied&state=5tate3", "5tate3");
  ok("error=access_denied is named", await page.waitText("not completed (access_denied)"));
  ok("the homeserver typed for it is on the login screen again",
    (await page.text()).includes("typed.example.net"));
  let after = await page.eval(KEPT);
  ok("the login under way is taken once; the client id stays", !after.pending && after.clients !== null);
  // No answer at all (Back, or a reload on the account service's page): the login did
  // not come back, and its client id goes.
  await underWay("", "5tate4");
  ok("a login that did not come back is named", await page.waitText("did not come back"));
  after = await page.eval(KEPT);
  ok("and its client id is dropped from the cache", !after.pending && after.clients === null);
  await page.screenshot("1-not-back.png");

  // The account service gives tokens, and the homeserver is asked whose they are (all
  // faked: nothing leaves the page). `whoami` is its answer, `revokes` the status of each
  // answer to a revocation, `token` what the account service answers in place of tokens. What the
  // page asked for, and what its login screen says then. (Status 0: nobody answers.)
  noted.secret("token", "smoke-access-1", "smoke-refresh-1");
  const comesBack = async (state, login, whoami, revokes, said, token = null) => {
    const script = await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: `(() => {
      const origFetch = window.fetch;
      const revokes = ${JSON.stringify(revokes)};
      const token = ${JSON.stringify(token)};
      window.__back = { tokens: 0, whoami: 0, revoked: [] };
      const answer = (url, status, body) => {
        const resp = new Response(JSON.stringify(body),
          { status, headers: { 'Content-Type': 'application/json' } });
        Object.defineProperty(resp, 'url', { value: url });
        return resp;
      };
      window.fetch = async function (input, init) {
        const url = typeof input === 'string' ? input : (input && input.url) || '';
        if (url === 'https://account.example.org/token') {
          window.__back.tokens += 1;
          if (token?.status === 0) throw new TypeError('faked: no answer');
          if (token) return answer(url, token.status, token.body);
          return answer(url, 200, { access_token: 'smoke-access-1', refresh_token: 'smoke-refresh-1',
            token_type: 'Bearer', expires_in: 300 });
        }
        if (url === 'https://matrix.example.org/_matrix/client/v3/account/whoami') {
          window.__back.whoami += 1;
          if (${whoami.status} === 0) throw new TypeError('faked: no answer');
          return answer(url, ${whoami.status}, ${JSON.stringify(whoami.body)});
        }
        if (url === 'https://account.example.org/revoke') {
          const form = new URLSearchParams(await new Request(input, init).text());
          window.__back.revoked.push(form.get('token_type_hint') +
            (form.get('token') === 'smoke-refresh-1' ? ' (the refresh token)' : ' (another)'));
          return answer(url, revokes.shift() || 400, {});
        }
        return origFetch(input, init);
      }; })()` });
    await page.eval(`(() => { sessionStorage.setItem('mr.oauth.pending',
      ${JSON.stringify(JSON.stringify({ ...JSON.parse(pending(state)), ...login }))}); return true; })()`);
    await page.navigate(new URL(`?code=c0de&state=${state}`, pageUrl).href);
    const there = await page.waitFor((text) => timesSaid(text, said) > 0, JSON.stringify(said), 30000);
    const asked = await page.eval("window.__back");
    await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: script.identifier });
    return { there, asked, text: await page.text() };
  };
  const again = { reauth: true, reauth_user: "@me:example.org" };
  const loggedOut = "The login was not kept: its new session was logged out again.";
  let came;
  for (const [what, status, errcode, said] of [
    ["has a problem", 500, "M_UNKNOWN", "Could not log in: the server has a problem; try again later."],
    ["is not reached", 0, "", "Could not log in: the server could not be reached."],
    ["says no", 403, "M_FORBIDDEN", "The homeserver refused the new login; try again here."],
  ]) {
    const unsaid = { status, body: { errcode, error: "faked" } };
    // A login again whose user the homeserver does not say may be of the device whose keys
    // are here: it is not ended.
    came = await comesBack(`5tate5.${status}`, again, unsaid, [200], said);
    ok(`a login again that the homeserver does not confirm, as it ${what}, is not revoked: it may be the device in use`,
      came.there && came.asked?.tokens === 1 && came.asked?.whoami === 1 && came.asked?.revoked.length === 0 &&
        timesSaid(came.text, "The login was not kept") === 0,
      JSON.stringify({ there: came.there, ...came.asked }));
    // A new login is: with its refresh token alone, and it is said once. A server may refuse
    // the second token of a login that is over.
    came = await comesBack(`5tate6.${status}`, {}, unsaid, [200, 400], said);
    ok(`a new login that the homeserver does not confirm, as it ${what}, is revoked with one token, and said to be, once`,
      came.there && came.asked?.revoked.join() === "refresh_token (the refresh token)" &&
        timesSaid(came.text, loggedOut) === 1 && timesSaid(came.text, "The login was not kept") === 1,
      JSON.stringify({ there: came.there, ...came.asked, said: timesSaid(came.text, loggedOut) }));
    await page.screenshot(`1-not-confirmed-${status}.png`);
  }
  // The account service gives no tokens: it has refused the login only where it says so, on the login
  // screen and in the console.
  const [refused, nothing] = ["the token request was refused", "nothing came of the token request"];
  for (const [what, status, body, said, logged] of [
    ["has a problem", 503, "faked", "Could not log in: the server has a problem; try again later.", nothing],
    ["has too much to do", 429, {}, "Could not log in: the server asks to slow down; try again in a moment.", nothing],
    ["is not reached", 0, "", "The account service could not be reached; try again here.", nothing],
    ["says no", 400, { error: "invalid_grant" }, "The login was not completed (invalid_grant); try again here.", refused],
  ]) {
    const before = consoleLines.length;
    came = await comesBack(`5tate20.${status}`, {}, { status: 500, body: {} }, [], said, { status, body });
    const lines = consoleLines.slice(before).filter((line) => line.includes("the token request"));
    ok(`an account service that ${what} (${status}) is said to have refused the login only if it did`,
      came.there && came.asked?.tokens === 1 && came.asked?.whoami === 0 && lines.length === 1 && lines[0].includes(logged),
      JSON.stringify({ there: came.there, ...came.asked, lines }));
    await page.screenshot(`1-no-tokens-${status}.png`);
  }
  // A login again as another account, the session gone meanwhile (logged out in another
  // tab), and the account service does not end it: whose list of devices has it, and no
  // word of a "Log out", which this screen has not.
  came = await comesBack("5tate7", again,
    { status: 200, body: { user_id: "@other:example.org", device_id: "SMOKEDEVICE" } }, [400],
    "You logged in as @other:example.org");
  ok("a login again as another account, the session gone, names both and whose list of devices may have it",
    came.there && came.asked?.revoked.length === 1 &&
      timesSaid(came.text, "but this login was for @me:example.org. Log in again as the one you want.") === 1 &&
      timesSaid(came.text, "but its new session may be left in the list of devices of @other:example.org: sign it out there.") === 1 &&
      timesSaid(came.text, "Log out") === 0,
    JSON.stringify({ there: came.there, ...came.asked }));
  await page.screenshot("1-other-account.png");
  // A login again, and meanwhile the saved session is one this page cannot use (another
  // tab with a newer build wrote it, or it cannot be read): it stays as it is. The device
  // the login was for is not ended, its keys may be here; another device is, once.
  let turn = 8;
  for (const [what, session, stays] of [
    ["of another version", JSON.stringify({ version: 4294967295 }), "was written by a newer matrix-rat; it was kept."],
    ["that cannot be read", "not a record", "The saved session could not be read; it was kept."]]) {
    for (const [device, revoked] of [["SMOKEDEVICE", ""], ["OTHERDEVICE", "refresh_token (the refresh token)"]]) {
      await page.eval(`(() => { localStorage.setItem('mr.session', ${JSON.stringify(session)}); return true; })()`);
      came = await comesBack(`5tate${turn++}`, again,
        { status: 200, body: { user_id: "@me:example.org", device_id: device } }, [200],
        "The saved session here is another one, or could not be read.");
      const same = await page.eval(`localStorage.getItem('mr.session') === ${JSON.stringify(session)}`);
      ok(`a login again beside a saved session ${what} ${revoked ? "is revoked once for another device" : "is not revoked for the device it was for"}`,
        came.there && same && came.asked?.whoami === 1 && came.asked?.revoked.join() === revoked &&
          timesSaid(came.text, "The login was not kept") === (revoked ? 1 : 0) && timesSaid(came.text, stays) === 1,
        JSON.stringify({ there: came.there, same, ...came.asked }));
    }
  }
  await page.screenshot("1-not-this-session.png");
  await page.eval("(() => { localStorage.removeItem('mr.session'); return true; })()");
  after = await page.eval(KEPT);
  ok("nothing of a login that is not kept stays in the page", !after.record && !after.passphrase && !after.pending);
  await registers(page);
}

// What the login screen says where the account service does not register this page (all of it
// faked): refused it has only where it says so, and not while it has a problem of its own.
async function registers(page) {
  const [homeserver, service] = ["https://matrix.example.org", "https://account.example.org"];
  const metadata = {
    issuer: `${service}/`, authorization_endpoint: `${service}/authorize`, token_endpoint: `${service}/token`,
    registration_endpoint: `${service}/register`, revocation_endpoint: `${service}/revoke`,
    response_types_supported: ["code"], response_modes_supported: ["query", "fragment"],
    grant_types_supported: ["authorization_code", "refresh_token"], code_challenge_methods_supported: ["S256"],
  };
  const versions = { versions: ["v1.15"], unstable_features: { "org.matrix.simplified_msc3575": true } };
  for (const [what, status, body, said] of [
    ["is down", 503, "<html>Service Unavailable</html>", "Could not log in: the server's answer could not be read."],
    ["has a problem", 500, '{"error":"server_error"}', "Could not log in: the server has a problem; try again later."],
    ["says no", 400, '{"error":"invalid_client_metadata"}', "The account service refused to register this page."],
  ]) {
    const script = await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: `(() => {
      const origFetch = window.fetch;
      window.__asked = 0;
      window.fetch = async function (input, init) {
        const url = typeof input === 'string' ? input : (input && input.url) || '';
        const at = [${JSON.stringify(homeserver)}, ${JSON.stringify(service)}].find((it) => url.startsWith(it));
        if (!at) return origFetch(input, init);
        const path = url.slice(at.length);
        let [status, body] = [404, '{"errcode":"M_NOT_FOUND","error":"faked"}'];
        if (path === '/_matrix/client/versions') [status, body] = [200, ${JSON.stringify(JSON.stringify(versions))}];
        if (path.endsWith('/auth_metadata')) [status, body] = [200, ${JSON.stringify(JSON.stringify(metadata))}];
        if (path === '/register') {
          window.__asked += 1;
          [status, body] = [${status}, ${JSON.stringify(body)}];
        }
        const answer = new Response(body, { status, headers: { 'Content-Type': 'application/json' } });
        Object.defineProperty(answer, 'url', { value: url });
        return answer;
      }; })()` });
    await page.eval("(() => { localStorage.removeItem('mr.oauth.clients'); return true; })()");
    await page.navigate(pageUrl);
    await page.waitText("Log in to Matrix");
    await page.clearField();
    await page.type(homeserver);
    const button = await page.find("Log in with browser");
    if (button) await page.click(button[0], button[1]);
    const there = await page.waitFor((text) => timesSaid(text, said) > 0, JSON.stringify(said), 15000);
    const asked = await page.eval("window.__asked");
    await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: script.identifier });
    ok(`an account service that ${what} (${status}) is said to have refused the page only if it did`,
      there && asked === 1, JSON.stringify({ button: button !== null, asked }));
  }
  await page.screenshot("1-not-registered.png");
}

// --- The test build's leftovers: offline / refused / corrupt -------------------------

export async function leftovers() {
  const openDb = (name) => `new Promise((resolve, reject) => {
    const req = indexedDB.open(${JSON.stringify(name)}, 1);
    req.onsuccess = () => { req.result.close(); resolve(true); };
    req.onerror = () => reject(req.error);
  })`;

  // Seed on the origin via ?demo (which does not run session cleanup), then open plain pageUrl.
  const page = await Page.open("leftovers", demoUrl);
  await page.waitText("Rooms");

  const refusedToken = "mrw-secret-refused-token-19";
  const refusedPass = "mrw-secret-refused-passphrase-19";
  const refusedOauth = "mrw-secret-refused-oauth-19";
  const refusedStore = "mrw-leftover-test";
  const refusedHost = "evil.leftover.invalid";
  noted.secret("token", refusedToken, refusedOauth);
  noted.secret("passphrase", refusedPass);
  noted.secret("store", refusedStore);
  noted.secret("host", refusedHost);
  noted.named("device", "OLDTESTDEV");

  const seededSession = JSON.stringify({
    homeserver: `http://${refusedHost}/`,
    store: refusedStore,
    auth: {
      kind: "password",
      session: {
        user_id: "@old:evil.leftover.invalid",
        device_id: "OLDTESTDEV",
        access_token: refusedToken,
      },
    },
  });
  await page.eval(`(async () => {
    localStorage.setItem('mrw.session', ${JSON.stringify(seededSession)});
    localStorage.setItem('mrw.passphrase', ${JSON.stringify(refusedPass)});
    localStorage.setItem('mrw.oauth', ${JSON.stringify(refusedOauth)});
    sessionStorage.setItem('mrw.oauth', ${JSON.stringify(refusedOauth)});
    localStorage.setItem('mr.config', 'theme = "default"\\n');
    localStorage.setItem('mr.keep', 'sentinel-keep');
    await ${openDb(refusedStore)};
    await ${openDb(`${refusedStore}::matrix-sdk-crypto`)};
    await ${openDb(`backup-${refusedStore}-1764300000000`)};
    await ${openDb("mr-keep-test")};
    return true;
  })()`);

  const urlsBefore = networkUrls.length;
  await page.navigate(pageUrl);
  const loginShown = await page.waitText("Log in to Matrix");
  const afterRefused = await page.eval(`(async () => {
    const dbs = (await indexedDB.databases()).map((d) => d.name);
    return {
      mrwSession: localStorage.getItem('mrw.session'),
      mrwPass: localStorage.getItem('mrw.passphrase'),
      mrwLocalOauth: localStorage.getItem('mrw.oauth'),
      mrwSessionOauth: sessionStorage.getItem('mrw.oauth'),
      mrConfig: localStorage.getItem('mr.config'),
      mrKeep: localStorage.getItem('mr.keep'),
      mrwDbs: dbs.filter((n) => n.startsWith('mrw-') || n.startsWith('backup-mrw-')),
      hasMrKeepDb: dbs.includes('mr-keep-test'),
    };
  })()`);
  const contactedRefused = networkUrls.slice(urlsBefore).some((u) => u.includes(refusedHost));
  ok("test build leftovers (refused http homeserver): mrw.* and mrw-* deleted, mr.* and mr-* kept, no logout sent",
    loginShown &&
    afterRefused.mrwSession === null &&
    afterRefused.mrwPass === null &&
    afterRefused.mrwLocalOauth === null &&
    afterRefused.mrwSessionOauth === null &&
    afterRefused.mrwDbs.length === 0 &&
    afterRefused.mrConfig === 'theme = "default"\n' &&
    afterRefused.mrKeep === "sentinel-keep" &&
    afterRefused.hasMrKeepDb &&
    !contactedRefused &&
    consoleLines.some((l) => l.includes("matrix-rat: skipped logging out the test build's device (homeserver refused)")) &&
    consoleLines.some((l) => l.includes("matrix-rat: removed the test build's leftovers")),
    `mrwDbs=${afterRefused.mrwDbs.length}, mrKeepDb=${afterRefused.hasMrKeepDb}, contacted=${contactedRefused}`);

  // Corrupt mrw.session JSON: still deletes every mrw.* key and mrw-* database while keeping mr.*.
  await page.eval(`(async () => {
    localStorage.setItem('mrw.session', '{not valid json');
    localStorage.setItem('mrw.passphrase', 'corrupt-pass');
    sessionStorage.setItem('mrw.oauth', 'corrupt-oauth');
    await ${openDb("mrw-corrupt-test")};
    return true;
  })()`);
  await page.navigate(pageUrl);
  const loginAfterCorrupt = await page.waitText("Log in to Matrix");
  const afterCorrupt = await page.eval(`(async () => {
    const dbs = (await indexedDB.databases()).map((d) => d.name);
    return {
      mrwSession: localStorage.getItem('mrw.session'),
      mrwPass: localStorage.getItem('mrw.passphrase'),
      mrwSessionOauth: sessionStorage.getItem('mrw.oauth'),
      mrConfig: localStorage.getItem('mr.config'),
      mrKeep: localStorage.getItem('mr.keep'),
      mrwDbs: dbs.filter((n) => n.startsWith('mrw-') || n.startsWith('backup-mrw-')),
      hasMrKeepDb: dbs.includes('mr-keep-test'),
    };
  })()`);
  ok("test build leftovers (corrupt mrw.session): mrw.* and mrw-* deleted, mr.* and mr-* kept",
    loginAfterCorrupt &&
    afterCorrupt.mrwSession === null &&
    afterCorrupt.mrwPass === null &&
    afterCorrupt.mrwSessionOauth === null &&
    afterCorrupt.mrwDbs.length === 0 &&
    afterCorrupt.mrConfig === 'theme = "default"\n' &&
    afterCorrupt.mrKeep === "sentinel-keep" &&
    afterCorrupt.hasMrKeepDb,
    `mrwDbs=${afterCorrupt.mrwDbs.length}, mrKeepDb=${afterCorrupt.hasMrKeepDb}`);

  // A newer matrix-rat's page: its mark (mr.format) stops this build before it deletes,
  // opens or changes anything, names the version to use, and offers no login. The
  // store not in use would otherwise go at this start.
  const newerStore = "mr-0123456789abcdef01234567";
  const unusedStore = "mr-ffffffffffffffffffffffff";
  const newerMark = '{"format":99,"since":"9.1.0"}';
  const newerRecord = '{"version":7,"from":"the future"}';
  // What is there already (the kept mr-keep-test of the parts above) stays too.
  const dbsBefore = await page.eval(`(async () =>
    (await indexedDB.databases()).map((d) => d.name).filter((n) => n.startsWith('mr-')))()`);
  await page.eval(`(async () => {
    localStorage.setItem('mr.format', ${JSON.stringify(newerMark)});
    localStorage.setItem('mr.session', ${JSON.stringify(newerRecord)});
    localStorage.setItem('mr.passphrase', 'newer-passphrase');
    await ${openDb(newerStore)};
    await ${openDb(`${newerStore}::matrix-sdk-crypto`)};
    await ${openDb(unusedStore)};
    return true;
  })()`);
  await page.navigate(pageUrl);
  const newerShown = await page.waitText("9.1.0");
  const newerScreen = await page.text();
  const afterNewer = await page.eval(`(async () => {
    const dbs = (await indexedDB.databases()).map((d) => d.name);
    return {
      mark: localStorage.getItem('mr.format'),
      record: localStorage.getItem('mr.session'),
      passphrase: localStorage.getItem('mr.passphrase'),
      dbs: dbs.filter((n) => n.startsWith('mr-')).sort(),
    };
  })()`);
  const newerDbs = [...new Set([...dbsBefore, newerStore, `${newerStore}::matrix-sdk-crypto`, unusedStore])].sort();
  const newerChecks = {
    named: newerShown,
    tryAgain: newerScreen.includes("Try again"),
    noLogin: !newerScreen.includes("Log in with browser"),
    kept: afterNewer.mark === newerMark && afterNewer.record === newerRecord &&
      afterNewer.passphrase === "newer-passphrase",
    dbs: JSON.stringify(afterNewer.dbs) === JSON.stringify(newerDbs),
    said: consoleLines.some((l) => l.includes("matrix-rat: a newer matrix-rat's session and stores: kept, nothing opened")),
  };
  ok("a newer matrix-rat's page: stopped before anything is deleted or opened, the version named, no login offered",
    Object.values(newerChecks).every(Boolean),
    `${Object.entries(newerChecks).filter(([, v]) => !v).map(([k]) => k).join(" ") || "all met"}; dbs=${afterNewer.dbs.length} of ${newerDbs.length}`);

  // A browser that cannot list its databases (no indexedDB.databases()): the saved
  // session's crypto store is asked for by name, and stores that are gone are not made
  // anew (they would give an old device new keys).
  const goneStore = "mr-aaaaaaaaaaaaaaaaaaaaaaaa";
  const goneToken = "mrw-secret-unlisted-token";
  noted.secret("token", goneToken);
  noted.secret("host", "unlisted.invalid");
  noted.secret("device", "UNLISTEDDEV");
  const goneRecord = JSON.stringify({
    version: 1, homeserver: "http://unlisted.invalid/", store: goneStore, login: { kind: "password" },
    user: "@a:unlisted.invalid", device: "UNLISTEDDEV", tokens: { access: goneToken },
  });
  const noList = await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
    source: "window.__mrDatabases = IDBFactory.prototype.databases; " +
      "Object.defineProperty(IDBFactory.prototype, 'databases', { value: undefined, configurable: true });",
  });
  await page.eval(`(() => {
    localStorage.clear();
    localStorage.setItem('mr.session', ${JSON.stringify(goneRecord)});
    localStorage.setItem('mr.passphrase', 'unlisted-passphrase');
    return true;
  })()`);
  const linesBefore = consoleLines.length;
  await page.navigate(pageUrl);
  const goneSaid = await page.waitFor(
    () => consoleLines.slice(linesBefore).some((l) => l.includes("matrix-rat: the saved session's stores are gone")),
    "the stores said to be gone");
  await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: noList.identifier });
  const afterGone = await page.eval(`(async () => {
    const dbs = (await window.__mrDatabases.call(indexedDB)).map((d) => d.name);
    return { made: dbs.filter((n) => n.startsWith(${JSON.stringify(goneStore)})),
      record: localStorage.getItem('mr.session') !== null,
      passphrase: localStorage.getItem('mr.passphrase') !== null };
  })()`);
  ok("no list of databases: stores that are gone are found so, not made anew, and the session is kept",
    goneSaid && afterGone.made.length === 0 && afterGone.record && afterGone.passphrase &&
    !consoleLines.slice(linesBefore).some((l) => l.includes("stores could not be checked")),
    `made=${afterGone.made.length}`);

  // Stores of a newer version without the mark (as a build from before the mark leaves
  // them): the browser refuses to open them at this build's version (its VersionError,
  // as the SDK passes it on), and the page says a newer matrix-rat wrote them and keeps
  // them. The SDK has no type for that error, only its text: an SDK that words it
  // otherwise fails here instead of having the stores taken for unreadable ones.
  const versionStore = "mr-cccccccccccccccccccccccc";
  const versionToken = "mrw-secret-version-token";
  noted.secret("token", versionToken);
  noted.secret("host", "version.invalid");
  noted.secret("device", "VERSIONDEV");
  const versionRecord = JSON.stringify({
    version: 1, homeserver: "http://version.invalid/", store: versionStore, login: { kind: "password" },
    user: "@a:version.invalid", device: "VERSIONDEV", tokens: { access: versionToken },
  });
  const versionDbs = [`${versionStore}::matrix-sdk-state`, `${versionStore}::matrix-sdk-crypto`];
  const openAt = (name, version) => `new Promise((resolve, reject) => {
    const req = indexedDB.open(${JSON.stringify(name)}, ${version});
    req.onsuccess = () => { req.result.close(); resolve(true); };
    req.onerror = () => reject(req.error);
  })`;
  await page.eval(`(async () => {
    localStorage.clear();
    localStorage.setItem('mr.session', ${JSON.stringify(versionRecord)});
    localStorage.setItem('mr.passphrase', 'version-passphrase');
    await ${openAt(versionDbs[0], 999)};
    await ${openAt(versionDbs[1], 1)};
    return true;
  })()`);
  const versionFrom = consoleLines.length;
  await page.navigate(pageUrl);
  const versionShown = await page.waitText("written by a newer matrix-rat", 30000);
  const versionScreen = await page.text();
  const afterVersion = await page.eval(`(async () => {
    const dbs = (await indexedDB.databases()).map((d) => d.name);
    return { kept: ${JSON.stringify(versionDbs)}.every((n) => dbs.includes(n)),
      record: localStorage.getItem('mr.session') === ${JSON.stringify(versionRecord)},
      passphrase: localStorage.getItem('mr.passphrase') === 'version-passphrase' };
  })()`);
  const versionChecks = {
    shown: versionShown,
    said: consoleLines.slice(versionFrom).some((l) => l.includes("matrix-rat: the local stores are of a newer version")),
    notUnreadable: !consoleLines.slice(versionFrom).some((l) => l.includes("matrix-rat: the local stores could not be opened")),
    tryAgain: versionScreen.includes("Try again"),
    noLogin: !versionScreen.includes("Log in with browser"),
    kept: afterVersion.kept && afterVersion.record && afterVersion.passphrase,
  };
  ok("stores of a newer version without the mark: the browser's refusal is told as a newer matrix-rat's, and they are kept",
    Object.values(versionChecks).every(Boolean),
    Object.entries(versionChecks).filter(([, v]) => !v).map(([k]) => k).join(" ") || "all met");
  // They are this check's own: gone again before the next start, from a page that holds
  // no stores (the demo), so that no later count of the stores meets them.
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  await page.eval(`(async () => {
    localStorage.clear();
    for (const name of ${JSON.stringify(versionDbs)}) {
      await new Promise((resolve) => {
        const req = indexedDB.deleteDatabase(name);
        req.onsuccess = req.onerror = req.onblocked = () => resolve(true);
      });
    }
    return true;
  })()`);

  // What a check below made goes again before the next one, from a page that holds no
  // stores (the demo): the storage, and the databases of the stores named.
  const dropStores = async (stores) => {
    await page.navigate(demoUrl);
    await page.waitText("Rooms");
    await page.eval(`(async () => {
      localStorage.clear();
      const list = window.__mrDatabases ?? IDBFactory.prototype.databases;
      const names = (await list.call(indexedDB)).map((d) => d.name)
        .filter((n) => ${JSON.stringify(stores)}.some((s) => n.startsWith(s)));
      for (const name of names) {
        await new Promise((resolve) => {
          const req = indexedDB.deleteDatabase(name);
          req.onsuccess = req.onerror = req.onblocked = () => resolve(true);
        });
      }
      return true;
    })()`);
  };
  const recordOf = (store, host, device, extra) => JSON.stringify({
    version: 1, homeserver: `http://${host}/`, store, login: { kind: "password" },
    user: `@a:${host}`, device, ...extra,
  });

  // Each store has its own way of saying it is of a newer version: the crypto store
  // checks its version itself (no VersionError then), the event cache's and the media
  // store's come as a transaction's error. One store newer at a time, the others as
  // this build leaves them (the state store not there yet): each is told as a newer
  // matrix-rat's, and kept.
  for (const [kind, store, newerDb] of [
    ["the crypto store", "mr-c1c1c1c1c1c1c1c1c1c1c1c1", "matrix-sdk-crypto"],
    ["the event cache", "mr-e1e1e1e1e1e1e1e1e1e1e1e1", "event_cache"],
    ["the media store", "mr-d1d1d1d1d1d1d1d1d1d1d1d1", "media"],
  ]) {
    const token = `mrw-secret-newer-${newerDb}-token`;
    noted.secret("token", token);
    const record = recordOf(store, "newer.invalid", "NEWERDEV", { tokens: { access: token } });
    const bumped = `${store}::${newerDb}`;
    const crypto = `${store}::matrix-sdk-crypto`;
    await page.eval(`(async () => {
      localStorage.clear();
      localStorage.setItem('mr.session', ${JSON.stringify(record)});
      localStorage.setItem('mr.passphrase', 'newer-passphrase');
      if (${JSON.stringify(bumped)} !== ${JSON.stringify(crypto)}) await ${openAt(crypto, 1)};
      await ${openAt(bumped, 999)};
      return true;
    })()`);
    const from = consoleLines.length;
    await page.navigate(pageUrl);
    const shown = await page.waitText("written by a newer matrix-rat", 30000);
    const screen = await page.text();
    const after = await page.eval(`(async () => {
      const dbs = await indexedDB.databases();
      return { bumped: dbs.find((d) => d.name === ${JSON.stringify(bumped)})?.version ?? 0,
        record: localStorage.getItem('mr.session') === ${JSON.stringify(record)},
        passphrase: localStorage.getItem('mr.passphrase') === 'newer-passphrase' };
    })()`);
    const checks = {
      shown,
      said: consoleLines.slice(from).some((l) => l.includes("matrix-rat: the local stores are of a newer version")),
      notUnreadable: !consoleLines.slice(from).some((l) => l.includes("matrix-rat: the local stores could not be opened")),
      noLogin: !screen.includes("Log in with browser"),
      kept: after.bumped === 999 && after.record && after.passphrase,
    };
    ok(`${kind} alone of a newer version: told as a newer matrix-rat's, and kept`,
      Object.values(checks).every(Boolean),
      Object.entries(checks).filter(([, v]) => !v).map(([k]) => k).join(" ") || "all met");
    await dropStores([store]);
  }

  // No list of databases, and the question whether the crypto store is there outlasts
  // the start's wait: a page that still holds it open while it is being deleted holds
  // the question back. The start does not wait for ever, and the question that is
  // answered late makes no empty crypto store (new keys for an old device) and stops
  // nothing (its handlers are the page's, not the dropped future's).
  const lateStore = "mr-1a1a1a1a1a1a1a1a1a1a1a1a";
  const lateCrypto = `${lateStore}::matrix-sdk-crypto`;
  const lateToken = "mrw-secret-late-token";
  noted.secret("token", lateToken);
  const lateRecord = recordOf(lateStore, "late.invalid", "LATEDEV", { tokens: { access: lateToken } });
  const unlisted = await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
    source: "window.__mrDatabases = IDBFactory.prototype.databases; " +
      "Object.defineProperty(IDBFactory.prototype, 'databases', { value: undefined, configurable: true });",
  });
  const holder = await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
    source: `window.__mrRelease = () => false;
      (() => {
        const req = indexedDB.open(${JSON.stringify(lateCrypto)}, 1);
        req.onsuccess = () => {
          const db = req.result;
          db.onversionchange = () => {};
          indexedDB.deleteDatabase(${JSON.stringify(lateCrypto)});
          window.__mrRelease = () => { db.close(); return true; };
        };
      })();`,
  });
  await page.eval(`(() => {
    localStorage.clear();
    localStorage.setItem('mr.session', ${JSON.stringify(lateRecord)});
    localStorage.setItem('mr.passphrase', 'late-passphrase');
    return true;
  })()`);
  const lateFrom = consoleLines.length;
  await page.navigate(pageUrl);
  const lateTold = await page.waitFor(
    () => consoleLines.slice(lateFrom).some((l) => l.includes("matrix-rat: the saved session's stores could not be checked: kept")),
    "the stores not checked in time", 30000);
  await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: holder.identifier });
  const released = await page.eval("window.__mrRelease()");
  // The deletion goes on, then the question held back behind it.
  await sleep(3000);
  const afterLate = await page.eval(`(async () => {
    const dbs = (await window.__mrDatabases.call(indexedDB)).map((d) => d.name);
    return { made: dbs.filter((n) => n.startsWith(${JSON.stringify(lateStore)})),
      record: localStorage.getItem('mr.session') === ${JSON.stringify(lateRecord)},
      passphrase: localStorage.getItem('mr.passphrase') === 'late-passphrase' };
  })()`);
  const lateLines = consoleLines.slice(lateFrom);
  const lateChecks = {
    told: lateTold,
    released,
    noEmptyStore: afterLate.made.length === 0,
    kept: afterLate.record && afterLate.passphrase,
    noPanic: !lateLines.some((l) => l.includes("closure invoked") || l.includes("stopped by a panic")),
  };
  ok("no list of databases, a question answered after the start's wait: no empty crypto store made, nothing stopped",
    Object.values(lateChecks).every(Boolean),
    `${Object.entries(lateChecks).filter(([, v]) => !v).map(([k]) => k).join(" ") || "all met"}; made=${afterLate.made.length}`);

  // No list of databases, a crypto store that is there: found so, and the session goes
  // on (here: asked to log in again, as its record says), never taken for gone.
  const thereStore = "mr-2b2b2b2b2b2b2b2b2b2b2b2b";
  const thereRecord = recordOf(thereStore, "there.invalid", "THEREDEV", { soft_logout: true });
  await page.eval(`(async () => {
    localStorage.clear();
    localStorage.setItem('mr.session', ${JSON.stringify(thereRecord)});
    localStorage.setItem('mr.passphrase', 'there-passphrase');
    await ${openAt(`${thereStore}::matrix-sdk-crypto`, 1)};
    return true;
  })()`);
  const thereFrom = consoleLines.length;
  await page.navigate(pageUrl);
  const thereShown = await page.waitText("Re-authenticate", 30000);
  const thereDbs = await page.eval(`(async () =>
    (await window.__mrDatabases.call(indexedDB)).map((d) => d.name)
      .filter((n) => n.startsWith(${JSON.stringify(thereStore)})))()`);
  ok("no list of databases, a crypto store that is there: found so, and the session asks to log in again",
    thereShown && thereDbs.length === 1 &&
    !consoleLines.slice(thereFrom).some((l) => l.includes("matrix-rat: the saved session's stores are gone")),
    `dbs=${thereDbs.length}`);
  await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: unlisted.identifier });
  await dropStores([lateStore, thereStore]);

  // The key of the stores that the browser will not let be read just now: the stores
  // and the session are kept as they are, and the start says why (never "gone").
  const keyStore = "mr-3c3c3c3c3c3c3c3c3c3c3c3c";
  const keyToken = "mrw-secret-unread-key-token";
  noted.secret("token", keyToken);
  const keyRecord = recordOf(keyStore, "unread.invalid", "UNREADDEV", { tokens: { access: keyToken } });
  await page.eval(`(async () => {
    localStorage.clear();
    localStorage.setItem('mr.session', ${JSON.stringify(keyRecord)});
    localStorage.setItem('mr.passphrase', 'unread-passphrase');
    await ${openAt(`${keyStore}::matrix-sdk-crypto`, 1)};
    return true;
  })()`);
  const noKey = await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
    source: "{ const getItem = Storage.prototype.getItem; " +
      "Storage.prototype.getItem = function (name) { " +
      "if (name === 'mr.passphrase') throw new DOMException('not now', 'SecurityError'); " +
      "return getItem.call(this, name); }; }",
  });
  const keyFrom = consoleLines.length;
  await page.navigate(pageUrl);
  const keyTold = await page.waitFor(
    () => consoleLines.slice(keyFrom).some((l) => l.includes("matrix-rat: the stores' passphrase could not be read: kept")),
    "the key not read", 30000);
  const keyTryAgain = await page.waitText("Try again", 10000);
  await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: noKey.identifier });
  const afterKey = await page.eval(`(async () => {
    const dbs = (await indexedDB.databases()).map((d) => d.name);
    return { db: dbs.includes(${JSON.stringify(`${keyStore}::matrix-sdk-crypto`)}),
      record: localStorage['mr.session'] === ${JSON.stringify(keyRecord)},
      passphrase: localStorage['mr.passphrase'] === 'unread-passphrase' };
  })()`);
  ok("a key of the stores the browser will not let be read: the session and its stores kept, Try again offered",
    keyTold && keyTryAgain && afterKey.db && afterKey.record && afterKey.passphrase &&
    !consoleLines.slice(keyFrom).some((l) => l.includes("matrix-rat: the stores' passphrase is missing")),
    Object.entries(afterKey).filter(([, v]) => !v).map(([k]) => k).join(" ") || "kept");
  await dropStores([keyStore]);

  // A browser whose list of databases never comes: the start waits a few seconds for
  // it, not for ever, and deletes nothing.
  const noAnswer = await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
    source: "IDBFactory.prototype.databases = function () { return new Promise(() => {}); };",
  });
  await page.eval(`(() => { localStorage.clear(); return true; })()`);
  const listFrom = consoleLines.length;
  const listStart = Date.now();
  await page.navigate(pageUrl);
  const loginAfterList = await page.waitText("Log in to Matrix", 40000);
  const listWaited = Date.now() - listStart;
  await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: noAnswer.identifier });
  ok("a list of databases that never comes: the start goes on to the login screen after a few seconds",
    loginAfterList && listWaited < 40000 &&
    consoleLines.slice(listFrom).some((l) => l.includes("matrix-rat: the databases could not be listed: none deleted")),
    `${listWaited} ms`);

  // A browser whose IndexedDB does not answer a deletion: the start waits a few seconds
  // for it, not for ever, asks no more of it (one deletion asked for, of two), and
  // leaves the rest for the next start.
  const wedged = await page.cmd("Page.addScriptToEvaluateOnNewDocument", {
    source: "window.__mrDeletes = 0; IDBFactory.prototype.deleteDatabase = function () { " +
      "window.__mrDeletes += 1; return {}; };",
  });
  await page.eval(`(async () => {
    localStorage.clear();
    await ${openDb("mr-bbbbbbbbbbbbbbbbbbbbbbbb")};
    await ${openDb("mr-bbbbbbbbbbbbbbbbbbbbbbbb::matrix-sdk-crypto")};
    return true;
  })()`);
  const wedgedFrom = consoleLines.length;
  const wedgedStart = Date.now();
  await page.navigate(pageUrl);
  const loginAfterWedge = await page.waitText("Log in to Matrix", 30000);
  const waited = Date.now() - wedgedStart;
  await page.cmd("Page.removeScriptToEvaluateOnNewDocument", { identifier: wedged.identifier });
  const deletesAsked = await page.eval("window.__mrDeletes");
  ok("a deletion IndexedDB does not answer: the start goes on to the login screen after a few seconds",
    loginAfterWedge && waited < 20000 && deletesAsked === 1 &&
    consoleLines.slice(wedgedFrom).some((l) => l.includes("matrix-rat: a database was not deleted in time")),
    `${waited} ms, ${deletesAsked} deletion(s) asked for`);
  await page.close();
}

// --- The test build's leftovers: live logout on dev homeserver -----------------------

export async function leftoversLive() {
  const { access_token: oldToken = "", device_id: oldDevice = "", user_id: oldUser = "" } =
    await logInAtServer("alice", "alicepass", "matrix-rat web (test build)");
  const oldStore = "mrw-0a1b2c3d4e5f";
  const oldPass = "deadbeef".repeat(8);
  const oldOauth = "mrw-live-oauth-secret-19";
  noted.secret("token", oldOauth);
  noted.secret("store", oldStore);
  noted.secret("passphrase", oldPass);

  const beforeWhoami = await ask("GET", "account/whoami", oldToken);

  const openDb = (name) => `new Promise((resolve, reject) => {
    const req = indexedDB.open(${JSON.stringify(name)}, 1);
    req.onsuccess = () => { req.result.close(); resolve(true); };
    req.onerror = () => reject(req.error);
  })`;
  const leftoverPage = await Page.open("leftover-live", new URL("?demo", sessionUrl).href);
  await leftoverPage.waitText("Rooms", 60000);
  const oldSaved = JSON.stringify({
    homeserver,
    store: oldStore,
    auth: {
      kind: "password",
      session: {
        user_id: oldUser,
        device_id: oldDevice,
        access_token: oldToken,
      },
    },
  });
  await leftoverPage.eval(`(async () => {
    localStorage.setItem('mrw.session', ${JSON.stringify(oldSaved)});
    localStorage.setItem('mrw.passphrase', ${JSON.stringify(oldPass)});
    localStorage.setItem('mrw.oauth', ${JSON.stringify(oldOauth)});
    sessionStorage.setItem('mrw.oauth', ${JSON.stringify(oldOauth)});
    localStorage.setItem('mr.config', 'theme = "default"\\n');
    await ${openDb(oldStore)};
    await ${openDb(`${oldStore}::matrix-sdk-crypto`)};
    await ${openDb("mr-live-keep")};
    return true;
  })()`);

  await leftoverPage.navigate(sessionUrl);
  const ready = await leftoverPage.waitText("Log in to Matrix", 60000);
  const state = await leftoverPage.eval(`(async () => {
    const dbs = (await indexedDB.databases()).map((d) => d.name);
    return {
      mrwSession: localStorage.getItem('mrw.session'),
      mrwPass: localStorage.getItem('mrw.passphrase'),
      mrwLocalOauth: localStorage.getItem('mrw.oauth'),
      mrwSessionOauth: sessionStorage.getItem('mrw.oauth'),
      mrConfig: localStorage.getItem('mr.config'),
      mrwDbs: dbs.filter((n) => n.startsWith('mrw-') || n.startsWith('backup-mrw-')),
      hasMrKeepDb: dbs.includes('mr-live-keep'),
    };
  })()`);

  const afterWhoami = await ask("GET", "account/whoami", oldToken);
  const loggedOutOnServer = !!oldToken && beforeWhoami.status === 200 && afterWhoami.status === 401 &&
    afterWhoami.json?.errcode === "M_UNKNOWN_TOKEN";

  ok("test build leftovers (live homeserver): mrw.* and mrw-* deleted and mr.* kept",
    ready &&
    state.mrwSession === null &&
    state.mrwPass === null &&
    state.mrwLocalOauth === null &&
    state.mrwSessionOauth === null &&
    state.mrwDbs.length === 0 &&
    state.mrConfig === 'theme = "default"\n' &&
    state.hasMrKeepDb &&
    consoleLines.some((l) => l.includes("matrix-rat: logged out the test build's device")),
    `mrwDbs=${state.mrwDbs.length}, mrKeepDb=${state.hasMrKeepDb}`);
  ok("test build leftovers (live homeserver): old access_token revoked (whoami -> 401 M_UNKNOWN_TOKEN)",
    loggedOutOnServer,
    `before=${beforeWhoami.status}, after=${afterWhoami.status} ${afterWhoami.json?.errcode ?? ""}`);
  await leftoverPage.close();
}
