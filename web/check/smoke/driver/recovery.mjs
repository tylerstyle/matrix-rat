// The recovery key of an account: set up through the app's own windows, and the pages that come
// after it put away.

import { noted, sleep } from "./run.mjs";
import { ask } from "./server.mjs";

// Takes up the offer to set up recovery that a login brings: whether that went to its end (`why`
// says where it stopped), and the key. `press` presses a place of the page: a click, or a tap.
export async function setUpRecoveryOn(page, password, press = (x, y) => page.click(x, y)) {
  const failed = (why) => ({ ok: false, key: null, why });
  if (!(await page.waitText("Set up recovery", 25000))) return failed("no Set up recovery offer");
  await sleep(1000);
  await page.key("Enter", "Enter", 13);
  const next = await page.waitFor(
    (t) => t.includes("Your recovery key") || t.includes("account password"),
    "UIAA password or recovery key",
    30000,
  );
  if (!next) return failed("timed out after Set up");
  if ((await page.text()).includes("account password")) {
    await sleep(900);
    await page.type(password);
    await page.key("Enter", "Enter", 13);
    if (!(await page.waitText("Your recovery key", 30000))) return failed("timed out after password");
  }
  // The key stands in the window in two rows, between its frame.
  const words = (await page.text()).replace(/[│╭╮╰╯─]/g, " ").replace(/\s+/g, " ");
  const key = /\b(Es[1-9A-HJ-NP-Za-km-z]{2}(?:\s+[1-9A-HJ-NP-Za-km-z]{4}){11})\b/.exec(words)?.[1] ?? null;
  noted.recoveryKey(key);
  await sleep(1300);
  const saved = await page.find("I've saved it");
  if (saved) {
    await press(saved[0], saved[1]);
  } else {
    await page.key("Tab", "Tab", 9);
    await page.key("Tab", "Tab", 9);
    await page.key("Enter", "Enter", 13);
  }
  const closed = await page.waitGone("Your recovery key", 10000);
  const after = await putAwayKeyPages(page);
  const why = !key ? "key not parsed" : !closed ? "key dialog stayed open" : after;
  return { ok: why === "ok", key, why };
}

// What "I've saved it" of a new recovery key leads to: the state of the key backup, or
// first an offer, where the server has a place for a device that catches messages while
// the account is logged out everywhere (MSC3814: Tuwunel has it, Continuwuity 26.11 has
// not). The offer takes every key until it is answered; "Not now" (Esc) turns nothing on.
const CATCH_OFFER = "Catch messages while logged out";
let catchPlace = null;
async function serverHasCatchPlace() {
  if (catchPlace === null) {
    const answer = await ask("GET", "/_matrix/client/unstable/org.matrix.msc3814.v1/dehydrated_device");
    // Without a token: 401 where the address is known. Any other answer is no place: should
    // the offer come all the same, `putAwayKeyPages` says so.
    catchPlace = answer.status === 401 && answer.json?.errcode !== "M_UNRECOGNIZED";
  }
  return catchPlace;
}

// Puts away what follows a saved recovery key. "ok" when the offer came where the server
// has the place, and only there, also when it came late, and none of the pages is open.
export async function putAwayKeyPages(page) {
  const has = await serverHasCatchPlace();
  let offered = has && (await page.waitText(CATCH_OFFER, 5000));
  let open = null;
  for (let i = 0; i < 5; i++) {
    const text = await page.text();
    open = [CATCH_OFFER, "Key backup", "Set up recovery"].find((title) => text.includes(title)) ?? null;
    if (open === CATCH_OFFER) offered = true;
    if (open === null || i === 4) break;
    await page.key("Escape", "Escape", 27);
    await sleep(300);
  }
  if (offered !== has) return `"${CATCH_OFFER}" offered: ${offered}, the server has the place: ${has}`;
  return open === null ? "ok" : `"${open}" stayed open`;
}
