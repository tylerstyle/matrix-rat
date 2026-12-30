// Accounts on the test server and logins without a page. alice and bob are there in every run; a
// part that would disturb others makes accounts for itself: `newAccount` is the single step,
// `throwaway` has everything a new part needs and tidies up at its end.
// A login typed on a page is in login.mjs.

import { noted, sessionUrl, sleep } from "./run.mjs";
import { Page } from "./page.mjs";
import { ask, leaveForGood } from "./server.mjs";
import { fillInLogin, keptBy } from "./login.mjs";

// A login of the check's own, without a page: what the server says to it (`access_token`,
// `user_id`, `device_id`), or {}. `device` is the name it has in the account's list.
export async function logInAtServer(user, password, device) {
  noted.secret("password", password);
  const { json } = await ask("POST", "login", null, {
    type: "m.login.password",
    identifier: { type: "m.id.user", user },
    password,
    initial_device_display_name: device,
  });
  noted.answered(json);
  return json ?? {};
}
// What a part does with such a login at its end. Without a token there is nothing to do.
export async function leaveAndLogOut(token, rooms = []) {
  if (!token) return;
  await leaveForGood(token, rooms);
  await ask("POST", "logout", token, {}).catch(() => {});
}

// The end of an account that one part made: out of its rooms, and all its logins over, the pages'
// too.
export async function endAccount(token, rooms) {
  await leaveForGood(token, rooms);
  await ask("POST", "logout/all", token, {}).catch(() => {});
}

// The answer, if it is a good one. Any other ends the part here, where it can be said why.
export function need(what, answer) {
  if (!answer.ok) throw new Error(`${what}: ${answer.status} ${answer.json?.errcode ?? ""}`);
  return answer;
}
// A new account on the test server, with a login of the check's own: what `logInAtServer` gives,
// and its `username`.
export async function newAccount(user, password, device = "smoke setup") {
  noted.secret("password", password);
  noted.named("user", user);
  const body = { username: user, password, inhibit_login: true };
  let made = await ask("POST", "register", null, body);
  if (made.status === 401 && made.json?.session) {
    body.auth = { type: "m.login.registration_token",
      token: process.env.MATRIX_RAT_TEST_REG_TOKEN || "devtoken", session: made.json.session };
    made = await ask("POST", "register", null, body);
  }
  need("an account of the check's own", made);
  const login = await logInAtServer(user, password, device);
  if (!login.access_token) throw new Error(`its login: ${login.errcode ?? "no token"}`);
  return { ...login, username: user };
}

// `by` uses up a one-time key of the page whose saved login is `record`.
export const claimKey = (by, record) =>
  ask("POST", "keys/claim", by, { one_time_keys: { [record.user]: { [record.device]: "signed_curve25519" } } });
// The app fills up to 50 one-time keys at the server. Tuwunel can hold 100 after a login (its
// first answer still counts none, and the app uploads again): the ones over are used up here,
// so that the use of one more changes the account in the page's store, and uploads.
export async function useUpSpareKeys(by, record) {
  const { json } = await ask("POST", "keys/upload", record.tokens.access, {});
  for (let n = json?.one_time_key_counts?.signed_curve25519 ?? 0; n > 50; n--) await claimKey(by, record);
}

// Accounts of its own for one part, made at the server and logged out at its end.
export function throwaway(prefix) {
  const mark = `${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 6)}`;
  const pass = `${prefix}_${mark}_pw7`;
  const made = [];
  const register = async (who) => {
    const auth = await newAccount(`${prefix}_${who}_${mark}`, pass);
    made.push(auth);
    return auth;
  };
  const login = async (page, { username }) => {
    await page.navigate(sessionUrl);
    await fillInLogin(page, username, pass);
  };
  // The page as a phone, logged in with the form.
  const loginOnPhone = async (page, who) => {
    await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await page.cmd("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
    await login(page, who);
  };
  // A page for `use`, closed however that ends. What must not be in the console is noted
  // before. (A page that a dialog holds answers nothing.)
  const inPage = async (name, use, [width, height] = [390, 844]) => {
    const page = await Page.open(name, null, width, height);
    try {
      return await use(page);
    } finally {
      await Promise.race([keptBy(page).catch(() => {}), sleep(5000)]);
      await page.close().catch(() => {});
    }
  };
  const close = async () => {
    for (const { access_token: token } of made) {
      const rooms = await ask("GET", "joined_rooms", token).catch(() => null);
      await endAccount(token, rooms?.json?.joined_rooms ?? []);
    }
  };
  return { mark, pass, register, login, loginOnPhone, inPage, close };
}
