// What must hold over the whole run, looked at when all parts are through: no error on the console,
// no request that failed without a reason, and nothing private in either.

import { consoleLines, info, knownParts, noted, ok, only, sessionUrl } from "./driver/run.mjs";
import {
  expectedFailures, networkLines, networkUrls, sanitizeNetworkPath, sessionOrigin,
} from "./driver/network.mjs";
import { MODULE_GONE } from "./crash-note.mjs";

// --- The console -----------------------------------------------------------------
export async function wholeRun() {
  // The network cut on purpose (section 5): the homeserver's request fails, as it should.
  // And the worker SRI-retry check poisons badge-96.png once on purpose so the first install
  // fetch rejects on SRI and recovers via one cache:"reload" retry.
  // And the opt-in crash-note-panic check triggers one real Wasm panic per tab and asserts
  // ONLY the single sanitized location line reaches the console.
  const expected = (line) =>
    (line.startsWith("[offline] ") && /ERR_INTERNET_DISCONNECTED|Failed to fetch/i.test(line)) ||
    (line.startsWith("[sri-retry] [worker error] ") &&
      line.includes("/icons/badge-96.png") &&
      /integrity|SRI/i.test(line)) ||
    // The module that crash-note ends: its listeners and timers go on, and throw.
    line.includes(`[exception] Uncaught RuntimeError: ${MODULE_GONE}`) ||
    (only?.has("crash-note-panic") &&
      (/^\[log\] matrix-rat: stopped by a panic at web\/src\/start\.rs:\d+$/.test(line) ||
       /^\[log\] matrix-rat: this page had stopped before; a task left over panicked at web\/src\/start\.rs:\d+$/.test(line) ||
       /^\[log\] matrix-rat: a write was refused while the page was frozen, and a task panicked over it at web\/src\/start\.rs:\d+$/.test(line) ||
       /^\[exception\] Uncaught RuntimeError: unreachable\b/.test(line)));
  if (only) {
    const unknown = [...only].filter((name) => !knownParts.has(name));
    ok("SMOKE_ONLY names known parts only", unknown.length === 0, unknown.join(", "));
  }
  const cspViolations = consoleLines.filter((line) => line.includes("csp-violation"));
  ok("zero securitypolicyviolation events across the entire run",
    cspViolations.length === 0,
    cspViolations.length ? cspViolations.join("; ") : "0 violations");
  const bad = consoleLines.filter((line) => !expected(line) && /exception|csp-violation|panic|\[error\]|(?:browser|worker) error/i.test(line));
  ok("no exception, CSP violation, panic or error on the console", bad.length === 0);
  // A medium the server does not have fails to load, as it should: Continuwuity answers
  // 400 (M_UNKNOWN) where Tuwunel says 404, and the app then tries the old unauthenticated
  // address, which says 404 (`matrix::media`). Such a room is the shared Test Lounge, where
  // a server test leaves a sticker without a file. So a failed download or thumbnail is
  // expected only for a medium the server, asked here with an account of its own, says it
  // does not have (a 404, or a 400 whose errcode says so: any other 400 is a bad request,
  // which stays unexpected); a failed request of one it has stays unexpected. Each request
  // of the probe is bounded (10 s); one that runs out answers nothing.
  const notThere = (line) => /status of 40[04]\b/.test(line.text);
  const mediaAsked = [...new Set(networkLines
    .filter((line) => line.level === "error" && line.media && notThere(line))
    .map((line) => line.media))];
  const mediaMissing = new Set();
  let mediaUnasked = 0;
  if (mediaAsked.length > 0 && sessionUrl) {
    const hs = sessionOrigin;
    const bounded = () => AbortSignal.timeout(10000);
    const asked = mediaAsked.slice(0, 50);
    mediaUnasked = mediaAsked.length - asked.length;
    let probeToken = null;
    try {
      const login = await fetch(`${hs}/_matrix/client/v3/login`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ type: "m.login.password", identifier: { type: "m.id.user", user: "bob" },
          password: "bobpass", initial_device_display_name: "smoke media probe" }),
        signal: bounded(),
      });
      probeToken = login.ok ? (await login.json()).access_token ?? null : null;
      if (probeToken) noted.secret("token", probeToken);
      for (const medium of probeToken ? asked : []) {
        try {
          const res = await fetch(`${hs}/_matrix/client/v1/media/download/${medium}`,
            { headers: { Authorization: `Bearer ${probeToken}` }, signal: bounded() });
          if (res.status === 400) {
            const err = await res.json().catch(() => null);
            if (err?.errcode === "M_UNKNOWN" || err?.errcode === "M_NOT_FOUND") mediaMissing.add(medium);
          } else {
            await res.arrayBuffer().catch(() => null);
            if (res.status === 404) mediaMissing.add(medium);
          }
        } catch {
          // No answer in time: not taken for missing.
        }
      }
    } catch (e) {
      info("could not ask the server about the media that failed to load");
    } finally {
      if (probeToken) {
        await fetch(`${hs}/_matrix/client/v3/logout`, { method: "POST",
          headers: { Authorization: `Bearer ${probeToken}`, "Content-Type": "application/json" }, body: "{}",
          signal: bounded() })
          .catch(() => {});
      }
    }
  }
  // The browser's lines of failed requests: only the Matrix API's answers that something
  // is not there (the SDK asks for the secret storage's key, which a new account has not;
  // a medium the server has not, as above). (And, while the network is cut on purpose, its
  // own failures.) Also the question, at each session's start, whether the account's
  // server offers push: the test account's server name has no web server behind it
  // (refused), or no such file (404).
  const pushOfferAsked = (line) =>
    line.path === "/.well-known/matrix/client" && /ERR_CONNECTION_REFUSED|status of 404/.test(line.text);
  // Continuwuity 26.11.1 crashes on a sync that comes while an event is being stored ("pdu
  // should have a shortstatehash") and answers 500; the app asks again, and the checks above
  // show that it went on. A few in a run, that is: more would be something else.
  const SYNC_CRASHES_MOST = 6;
  const syncCrashes = networkLines.filter((line) =>
    line.path.endsWith("/org.matrix.simplified_msc3575/sync") && line.text.includes("status of 500"));
  const crashesKnown = syncCrashes.length <= SYNC_CRASHES_MOST;
  if (syncCrashes.length > 0) info(`the server answered ${syncCrashes.length} sync request(s) with 500`);
  const unexpected = networkLines.filter((line) => line.level === "error" &&
    !(line.left && line.text.includes("status of 403")) &&
    !(crashesKnown && syncCrashes.includes(line)) &&
    !(line.text.includes("status of 404") && line.path.startsWith("/_matrix/client/")) &&
    !(line.media && notThere(line) && mediaMissing.has(line.media)) &&
    !pushOfferAsked(line) &&
    !expectedFailures.some((f) => (f.under ? line.path.startsWith(f.under) : line.path === f.path) && line.text.includes(`status of ${f.status}`) && (!f.after || line.after === f.after)) &&
    !(line.offline && /ERR_INTERNET_DISCONNECTED|Failed to fetch/i.test(line.text)));
  ok("failed requests: only the Matrix API's 404s and media the server does not have", unexpected.length === 0,
    `${networkLines.length} line(s) of the browser's, ${unexpected.length} unexpected; ` +
    `${mediaMissing.size} of ${mediaAsked.length} failed media not on the server` +
    (mediaUnasked ? `, ${mediaUnasked} not asked about` : ""));
  for (const line of unexpected.slice(0, 20)) info(`unexpected: ${line.text} (${line.path}), after "${line.after}"`);
  const tooShort = noted.tooShort();
  ok("what is looked for is long enough not to be met by chance", tooShort.length === 0, tooShort.join("; "));
  const leaked = noted.inConsole(consoleLines);
  ok("the console names no password, token, passphrase, store, account or device",
    leaked.length === 0, `${noted.size} values looked for`);
  const inAddresses = noted.inAddresses(networkUrls);
  ok("no password, token, passphrase or store in an address asked for", inAddresses.length === 0);
  // An address without the ids in its path, and of what is asked only the names, but for what
  // was found.
  const addressShown = (address) => {
    const [, origin, path, asked] = /^((?:[a-z]+:)*(?:\/\/[^/?]*)?)([^?]*)\??(.*)$/is.exec(address);
    const names = asked.split("&").filter(Boolean).map((one) => one.includes("…") ? one : one.split("=")[0]);
    return `${origin}${sanitizeNetworkPath(path)}${names.length > 0 ? `?${names.join("&")}` : ""}`.slice(0, 300);
  };
  for (const { kind, length, line } of leaked.slice(0, 20)) info(`on the console: ${kind}, ${length} characters: ${line}`);
  for (const { kind, length, line } of inAddresses.slice(0, 20)) info(`in an address: ${kind}, ${length} characters: ${addressShown(line)}`);
  console.log("console:");
  for (const line of consoleLines) console.log(`  ${noted.masked(line)}`);
}
