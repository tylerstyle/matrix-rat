// A login on a page: the form, whether the app has synced, the windows that open by themselves
// after it and have to be put away before the next key, and the way to log out. Accounts made for
// one part, and logins without a page, are in accounts.mjs.

import { info, noted, sessionUrl, sleep } from "./run.mjs";

// Types a login into the form, and sends it. The address is the page's own, which passes its
// requests on to the test homeserver.
export async function fillInLogin(page, user, password) {
  noted.secret("password", password);
  await page.waitText("Log in to Matrix", 60000);
  await page.clearField();
  await page.type(await page.eval("location.origin"));
  await page.key("Tab", "Tab", 9);
  await page.type(user);
  await page.key("Tab", "Tab", 9);
  await page.type(password);
  await page.key("Enter", "Enter", 13);
  newLogin.add(page);
}
// The pages with a login typed into the form whose offer has not been looked after yet.
const newLogin = new WeakSet();
// What the page keeps of its login (`{ user, device, store, tokens, … }`), or null. All that must
// not come out is noted, also the passphrase of its stores.
export async function keptBy(page) {
  const { record, passphrase } = await page.eval(`(() => {
    let record = null;
    try { record = JSON.parse(localStorage.getItem("mr.session")); } catch {}
    return { record, passphrase: localStorage.getItem("mr.passphrase") };
  })()`);
  noted.kept(record);
  noted.secret("passphrase", passphrase);
  return record;
}
// Logs in on a page's login screen: whether it synced and its screen is free, and what the page
// keeps of the login. An account without a room says `rooms: false`: a list with rooms in it is
// otherwise the sign of the first sync.
export async function logInOn(page, user, password, { rooms = true } = {}) {
  await fillInLogin(page, user, password);
  const loggedIn = (await page.waitFor((t) => isSyncedScreen(t, rooms), `the login on ${page.name}`, 60000)) &&
    (await afterStart(page, user));
  return { loggedIn, record: await keptBy(page) };
}

// What a start of the app may put over everything by itself, depending on what the test
// account's server holds (which an earlier run may have changed, and which
// scripts/dev-homeserver-clean.sh takes away again):
// - "Set up recovery" (1.6, "Set up" focused): a fresh login to an account with neither
//   recovery nor a key backup, once the account's state is known shortly after the first
//   sync. "Not now" (Esc) puts it away for that login: its stores remember it.
// - "Unlock encrypted history": an account with recovery whose key this device does not
//   have, at every start of the app. "Later" (Esc) puts it away for that start.
// An Enter would answer either and typed text would go into the second one's field, so
// keys meant for anything else wait until it is put away. A check never takes one up.
const OFFERS = ["Set up recovery", "Unlock encrypted history"];
// Waits up to `wait` ms for either offer and puts it away. What came (or null), and
// whether the screen is free of it.
export async function putAwayOffers(page, wait = 20000) {
  newLogin.delete(page);
  const offered = (t) => OFFERS.find((offer) => t.includes(offer)) ?? null;
  const end = Date.now() + wait;
  let text = await page.text().catch(() => "");
  while (!offered(text) && Date.now() < end) {
    await sleep(200);
    text = await page.text().catch(() => "");
  }
  const offer = offered(text);
  if (!offer) return { offer: null, free: true };
  info(`[${page.name}] put away "${offer}"`);
  let free = false;
  for (let i = 0; i < 3 && !free; i++) {
    await page.key("Escape", "Escape", 27);
    free = await page.waitGone(offer, 5000);
  }
  // The offer took the message box away by itself: for 0.7 s after that a tap on the key bar
  // does nothing (`BAR_RESTS` in engine/src/app/typed.rs). Nobody is that quick, a check is.
  await sleep(700);
  return { offer, free };
}
// What each test account's starts offered, as last seen: "" for nothing.
export const offersSeen = new Map();
// After a start of the app that has synced: puts away what it offers, and says whether the screen
// is free. How long it waits for an offer depends on the start:
// - After a login typed into the form (`fillInLogin`) the window comes a moment later. It waits for
//   it, unless the account was seen to be offered nothing at an earlier login of this run.
// - A reload, another tab, "Use here" or a login again after a soft logout has the stores of a
//   login. It waits only when the account was seen to be asked for its recovery key at every
//   start; otherwise it puts away what is there now.
export async function afterStart(page, account, wait = 20000) {
  const typed = newLogin.has(page);
  const seen = offersSeen.get(account);
  const comes = typed ? seen !== "" : seen === OFFERS[1];
  const { offer, free } = await putAwayOffers(page, comes ? wait : 0);
  // One login without it does not take back that the account is offered something: the next one
  // would not wait, and the window would come over what the check types.
  if (typed && (offer || !seen)) offersSeen.set(account, offer ?? "");
  return free;
}

// The app starts once more in the same page. Whether the session is back and the screen free.
export async function startAgain(page, account, what, ms = 60000) {
  await page.navigate(sessionUrl);
  return (await page.waitFor((t) => isSyncedScreen(t), what, ms)) && (await afterStart(page, account));
}

// The Enter that opened a window counts for a moment longer (`GUARD` in `engine/src/verify.rs`,
// 700 ms): a press in it waits this long, as somebody does who reads the window first.
export const WINDOW_READ = 800;

// The settings' own words, without what is beside them, on one line.
export function settingsWords(text) {
  const lines = text.split("\n");
  const top = lines.find((line) => line.includes("╭ Settings")) ?? "";
  const left = Math.max(top.indexOf("╭ Settings"), 0);
  const right = top.indexOf("╮", left);
  return lines.map((line) => line.slice(left + 1, right < 0 ? 0 : right)).join(" ").replace(/\s+/g, " ");
}

// "Log out" in the palette opens the settings at that row, and Enter there asks. `open` opens
// the palette. Whether it asked.
export async function askLogOut(page, open = () => page.key("p", "KeyP", 80, 2)) {
  await open();
  await page.waitText("Command palette", 10000);
  await page.type("log out");
  await sleep(300);
  await page.key("Enter", "Enter", 13);
  if (!(await page.waitText("╭ Settings", 10000))) return false;
  await sleep(WINDOW_READ);
  await page.key("Enter", "Enter", 13);
  return page.waitFor((t) => /(Enter|Tap) again logs out/.test(settingsWords(t)), "the logout's question", 10000);
}

// The same, and the next Enter logs out.
export async function logOut(page, open) {
  if (await askLogOut(page, open)) await page.key("Enter", "Enter", 13);
}

// How often the screen `text` says `said`, over the breaks of its lines and the frame.
export function timesSaid(text, said) {
  const letters = (t) => t.replace(/[^A-Za-z0-9@]/g, "");
  return letters(text).split(letters(said)).length - 1;
}

export function isSyncedScreen(t, requireRooms = true) {
  const bottom = t.split("\n").slice(-2).join("\n");
  return t.includes("Rooms")
    && (!requireRooms || !t.includes("no rooms yet"))
    && !t.includes("Log in to Matrix")
    && !t.includes("Re-authenticate")
    && !/connecting…|no answer|offline|stopped|sync error/.test(bottom);
}

// The record, the passphrase, a login under way and the client cache, as booleans.
export const KEPT = `(() => ({ record: localStorage.getItem('mr.session') !== null,
  passphrase: localStorage.getItem('mr.passphrase') !== null,
  pending: sessionStorage.getItem('mr.oauth.pending') !== null,
  clients: localStorage.getItem('mr.oauth.clients') }))()`;
