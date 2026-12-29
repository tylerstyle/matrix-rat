// Accounts on the test server that a part makes for itself, so that it disturbs no other:
// `throwaway` has everything a new part needs and tidies up at its end, `askServer` and
// `newAccount` are the single steps. The accounts every run finds there are alice and bob.

import { noted, sessionUrl, sleep } from "./run.mjs";
import { Page } from "./page.mjs";
import { afterLogin, isSyncedScreen } from "./login.mjs";

// The test server asked without a page.
export async function askServer(token, method, path, body) {
  const res = await fetch(`${new URL(sessionUrl).origin}/_matrix/client/v3/${path}`, {
    method,
    headers: { ...(token ? { Authorization: `Bearer ${token}` } : {}), "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(15000),
  });
  return { status: res.status, json: await res.json().catch(() => null) };
}
// `by` uses up a one-time key of the page whose saved login is `record`.
export const claimKey = (by, record) =>
  askServer(by, "POST", "keys/claim", { one_time_keys: { [record.user]: { [record.device]: "signed_curve25519" } } });
// The app fills up to 50 one-time keys at the server. Tuwunel can hold 100 after a login (its
// first answer still counts none, and the app uploads again): the ones over are used up here,
// so that the use of one more changes the account in the page's store, and uploads.
export async function useUpSpareKeys(by, record) {
  const { json } = await askServer(record.tokens.access, "POST", "keys/upload", {});
  for (let n = json?.one_time_key_counts?.signed_curve25519 ?? 0; n > 50; n--) await claimKey(by, record);
}

// A new account on the test server for one part, with a login of the check's own.
export async function newAccount(user, password) {
  noted.secret("password", password);
  const body = { username: user, password, inhibit_login: true };
  let made = await askServer("", "POST", "register", body);
  if (made.status === 401 && made.json?.session) {
    body.auth = { type: "m.login.registration_token",
      token: process.env.MATRIX_RAT_TEST_REG_TOKEN || "devtoken", session: made.json.session };
    made = await askServer("", "POST", "register", body);
  }
  const { json } = await askServer("", "POST", "login", { type: "m.login.password",
    identifier: { type: "m.id.user", user }, password, initial_device_display_name: "smoke wake" });
  noted.answered(json);
  return { token: json?.access_token ?? "", id: json?.user_id ?? "" };
}
// Logs in on a page's login screen: whether it synced and its screen is free, and what the
// page keeps of the login.
export async function logInOn(page, user, password) {
  await page.waitText("Log in to Matrix", 60000);
  await page.clearField();
  await page.type(new URL(sessionUrl).origin);
  await page.key("Tab", "Tab", 9);
  await page.type(user);
  await page.key("Tab", "Tab", 9);
  await page.type(password);
  await page.key("Enter", "Enter", 13);
  const loggedIn = (await page.waitFor((t) => isSyncedScreen(t), `the login on ${page.name}`, 60000)) &&
    (await afterLogin(page, user));
  const record = await page.eval("JSON.parse(localStorage.getItem('mr.session'))");
  noted.kept(record);
  return { loggedIn, record };
}

// Accounts of its own for one part, made at the server and logged out at its end.
export function throwaway(prefix) {
  const homeserver = new URL(sessionUrl).origin;
  const regToken = process.env.MATRIX_RAT_TEST_REG_TOKEN || "devtoken";
  const mark = `${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 6)}`;
  const pass = `${prefix}_${mark}_pw7`;
  noted.secret("password", pass);
  const made = [];
  const api = async (method, path, token, body) => {
    const headers = { "Content-Type": "application/json" };
    if (token) headers.Authorization = `Bearer ${token}`;
    const res = await fetch(`${homeserver}/_matrix/client/v3/${path}`, {
      method, headers, body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(15000),
    });
    return { ok: res.ok, status: res.status, json: await res.json().catch(() => null) };
  };
  // The answer, if it is a good one. Any other ends the part here, where it can be said why.
  const need = (what, answer) => {
    if (!answer.ok) throw new Error(`${what}: ${answer.status} ${answer.json?.errcode ?? ""}`);
    return answer;
  };
  // Its name, and what the server says to a login of the check's own.
  const register = async (who) => {
    const username = `${prefix}_${who}_${mark}`;
    noted.named("user", username);
    const body = { username, password: pass, inhibit_login: true };
    let reg = await api("POST", "register", null, body);
    if (reg.status === 401 && reg.json?.session) {
      body.auth = { type: "m.login.registration_token", token: regToken, session: reg.json.session };
      reg = await api("POST", "register", null, body);
    }
    need("an account of the check's own", reg);
    const login = need("its login", await api("POST", "login", null, {
      type: "m.login.password", identifier: { type: "m.id.user", user: username }, password: pass,
      initial_device_display_name: "smoke setup",
    }));
    const auth = { ...login.json, username };
    noted.answered(auth);
    made.push(auth);
    return auth;
  };
  // The page as a phone, logged in with the form.
  const loginOnPhone = async (page, who) => {
    await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await page.cmd("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
    await login(page, who);
  };
  const login = async (page, { username }) => {
    await page.navigate(sessionUrl);
    await page.waitText("Log in to Matrix", 60000);
    await page.clearField();
    await page.type(homeserver);
    await page.key("Tab", "Tab", 9);
    await page.type(username);
    await page.key("Tab", "Tab", 9);
    await page.type(pass);
    await page.key("Enter", "Enter", 13);
  };
  const keepSecrets = async (page) => {
    const kept = await page.eval("JSON.parse(localStorage.getItem('mr.session') || 'null')");
    if (!kept) return;
    noted.kept(kept);
  };
  // A page for `use`, closed however that ends. What must not be in the console is noted
  // before. (A page that a dialog holds answers nothing.)
  const inPage = async (name, use, [width, height] = [390, 844]) => {
    const page = await Page.open(name, null, width, height);
    try {
      return await use(page);
    } finally {
      await Promise.race([keepSecrets(page).catch(() => {}), sleep(5000)]);
      await page.close().catch(() => {});
    }
  };
  const close = async () => {
    for (const auth of made) {
      if (!auth.access_token) continue;
      const rooms = await api("GET", "joined_rooms", auth.access_token).catch(() => null);
      for (const id of rooms?.json?.joined_rooms ?? []) {
        await api("POST", `rooms/${encodeURIComponent(id)}/leave`, auth.access_token, {}).catch(() => {});
        await api("POST", `rooms/${encodeURIComponent(id)}/forget`, auth.access_token, {}).catch(() => {});
      }
      await api("POST", "logout/all", auth.access_token, {}).catch(() => {});
    }
  };
  return { mark, pass, origin: homeserver, api, need, register, login, loginOnPhone, inPage, close };
}
