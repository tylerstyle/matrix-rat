// One run of the Chromium check: what it was called with (arguments and SMOKE_ variables), which
// parts are asked for, its results, and the limit of 8 minutes for each part. `ok` is one check,
// `info` a line that is none. The names of the parts and their order are in smoke.mjs.

import { LookedFor } from "../../looked-for.mjs";

export const [pageUrl, , , sessionUrl] = process.argv.slice(2);
const [, debugPort, shotsArg] = process.argv.slice(2);
export const shots = shotsArg || "";
export const fixturesDir = process.env.SMOKE_FIXTURES || "";
export const downloadsDir = process.env.SMOKE_DOWNLOADS || "";
// The address the test homeserver is reached at: the session page's own, which passes its
// requests on. "" without a session page.
export const homeserver = sessionUrl ? new URL(sessionUrl).origin : "";

export const oauthHomeserver = process.env.SMOKE_OAUTH_HOMESERVER || "";

export const DEBUG = `http://127.0.0.1:${debugPort}`;
export const results = [];
export const consoleLines = [];

// What must never appear on the console (`noted.named`), nor in an address asked for either
// (`noted.secret`).
export const noted = new LookedFor();

export function ok(step, pass, detail = "") {
  results.push({ step, pass });
  console.log(`${pass ? "PASS" : "FAIL"}  ${step}${detail ? "  (" + detail + ")" : ""}`);
}

export function info(text) {
  console.log(`      ${text}`);
}
export const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

export async function until(test, ms = 15000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await test()) return true;
    await sleep(50);
  }
  return false;
}

// A step that hangs (a frame that never loads) ends the check: no part may take more than
// 8 minutes. Per part, since the whole run outgrew one 8-minute limit in 1.6 (big sends).
let watchdog = null;
export function watch(what) {
  clearTimeout(watchdog);
  watchdog = setTimeout(() => {
    console.log(`FAIL  ${what} took more than 8 minutes`);
    console.log("console:");
    for (const line of consoleLines) console.log(`  ${noted.masked(line)}`);
    process.exit(1);
  }, 480000);
  watchdog.unref();
}

// SMOKE_ONLY=<part[,part...]>: one or more comma-separated parts (plain, leftovers, old-logins, demo,
// emoji-tap, gif-browser, touch, keybar, viewport, field, kb, desktop-typing, doctor, framed, scheme, session,
// leftovers-live, avatars, decode, playback, video-poster, send-memory, big-upload,
// download-memory, picture-metadata, video, emoji-web, voice, links, files, push, worker,
// olm-unwedge, crash-note, browser-crash-safety, session-end, wake, phone-live, new-chat,
// first-room, held-keys; opt-in oauth, store-race, store-race-ungated, wake-count, wake-again and
// crash-note-panic).
const onlyList = process.env.SMOKE_ONLY
  ? process.env.SMOKE_ONLY.split(",").map((s) => s.trim()).filter(Boolean)
  : [];
export const only = onlyList.length ? new Set(onlyList) : null;
export const knownParts = new Set(["oauth", "crash-note-panic"]);
export const part = (name) => {
  knownParts.add(name);
  const on = !only || only.has(name);
  if (on) watch(`the part "${name}"`);
  return on;
};
