// What the pages asked of the network, kept to be looked at when the run ends (whole-run.mjs):
// answers, failed requests and addresses. A path is kept without the ids in it. A part that makes
// a request fail on purpose says so here, in `expectedFailures` or `state`.

import { ok, sessionUrl } from "./run.mjs";

// Every response a page got: its session, its path and whether the service worker gave it.
export const responses = [];

// What a part sets for as long as it breaks something on purpose.
export const state = {
  // Set while the network is cut on purpose: what fails then is marked as expected.
  cut: false,
  // Set while the worker check poisons one HTTP cache entry on purpose to verify
  // sw.js's one-shot cache:"reload" retry on an SRI mismatch.
  expectSriRetry: false,
};

// The browser's own lines of the page's failed requests (a 404 of the Matrix API), and
// the addresses of all its requests, to look for secrets in.
export const networkLines = [];
export const networkUrls = [];
// The rooms the test's own calls have taken an account out of. A page that is still open
// there may have a request under way (a read receipt), which the server then refuses.
export const leftRooms = new Set();
export const roomOf = (pathname) => {
  const m = /^\/_matrix\/client\/v3\/rooms\/([^/]+)\//.exec(pathname);
  return m ? decodeURIComponent(m[1]) : null;
};
export function noteLeftRooms() {
  const plainFetch = globalThis.fetch;
  globalThis.fetch = (input, init) => {
    const pathname = new URL(typeof input === "string" || input instanceof URL ? input : input.url).pathname;
    const room = /\/(?:leave|kick|ban)$/.test(pathname) ? roomOf(pathname) : null;
    if (room !== null) leftRooms.add(room);
    return plainFetch(input, init);
  };
}

// Redacts Matrix identifiers (user, room, alias, event, session, device, media IDs) from
// browser network-error paths before they are logged or stored.
export function sanitizeNetworkPath(pathname) {
  const parts = pathname.split("/");
  let inMediaTail = false;
  return parts
    .map((seg, i) => {
      if (!seg) return seg;
      if (inMediaTail) return "…";
      const prev = i >= 1 ? parts[i - 1] : "";
      const prev2 = i >= 2 ? parts[i - 2] : "";
      const prev3 = i >= 3 ? parts[i - 3] : "";
      // Every segment after /media/<kind>/ or /media/<ver>/<kind>/ (server + media id + filename).
      if (
        (prev2 === "media" || prev3 === "media") &&
        /^(thumbnail|download|preview_url)$/.test(prev)
      ) {
        inMediaTail = true;
        return "…";
      }
      if (/^(user|rooms|profile|devices|join|event|context|relations|redact)$/.test(prev)) {
        return "…";
      }
      if (
        (prev2 === "directory" && prev === "room") ||
        prev2 === "state" ||
        (prev2 === "room_keys" && prev === "keys") ||
        (prev3 === "room_keys" && prev2 === "keys") ||
        prev2 === "receipt" ||
        prev2 === "send"
      ) {
        return "…";
      }
      // Every segment containing Matrix sigils (@ ! # $ :) or their percent-encoded forms.
      if (/[@!#$:]|%(?:40|21|23|24|3a)/i.test(seg)) {
        return "…";
      }
      return seg;
    })
    .join("/");
}
// The medium (`server/id`, as the path has them) a download or thumbnail request was
// for: kept only to ask the server at the end whether it has it (a failed request of a
// medium that is not there is expected), never printed.
export function mediaOf(pathname) {
  const m = /^\/_matrix\/(?:client\/v1\/media|media\/v3)\/(?:download|thumbnail)\/([^/]+)\/([^/]+)/.exec(pathname);
  return m ? `${m[1]}/${m[2]}` : null;
}
// The origin the live session's homeserver is reached at (the page's own, which passes
// it on): only its media are asked about at the end.
export const sessionOrigin = sessionUrl ? new URL(sessionUrl).origin : null;
// Self-test for `sanitizeNetworkPath`: representative Matrix paths must never print IDs.
export function checkPathSanitizer() {
  const cases = [
    ["/_matrix/client/v3/join/!secretRoom:localhost", ["secretRoom", "localhost"]],
    ["/_matrix/client/v3/join/%23secretAlias%3Alocalhost", ["secretAlias", "localhost"]],
    ["/_matrix/client/v3/directory/room/%23pubAlias%3Alocalhost", ["pubAlias", "localhost"]],
    ["/_matrix/client/v3/room_keys/keys/!secretRoom:localhost/sessKey999", ["secretRoom", "sessKey999"]],
    ["/_matrix/client/v3/pushrules/global/room/!secretRoom:localhost", ["secretRoom", "localhost"]],
    ["/_matrix/client/v3/rooms/!r1:localhost/event/$evSecret1", ["r1", "evSecret1"]],
    ["/_matrix/client/v3/rooms/!r1:localhost/context/$evSecret2", ["r1", "evSecret2"]],
    ["/_matrix/client/v3/rooms/!r1:localhost/relations/$evSecret3", ["r1", "evSecret3"]],
    ["/_matrix/client/v3/rooms/!r1:localhost/receipt/m.read/$evSecret4", ["r1", "evSecret4"]],
    ["/_matrix/client/v3/rooms/!r1:localhost/redact/$evSecret5/txnSecret", ["r1", "evSecret5"]],
    ["/_matrix/client/v3/rooms/!r1:localhost/send/m.room.message/txnSecret6", ["r1", "txnSecret6"]],
    ["/_matrix/client/v3/rooms/!r1:localhost/state/m.room.member/%40alice%3Alocalhost", ["r1", "alice"]],
    ["/_matrix/client/v1/media/thumbnail/mediahost.test/secretMediaId42", ["mediahost.test", "secretMediaId42"]],
    ["/_matrix/media/v3/download/mediahost.test/secretMediaId99/secret.png", ["mediahost.test", "secretMediaId99", "secret.png"]],
  ];
  const leaked = [];
  for (const [input, forbidden] of cases) {
    const cleaned = sanitizeNetworkPath(input);
    for (const token of forbidden) {
      if (cleaned.includes(token)) leaked.push(`${input} -> ${cleaned} (leaked ${token})`);
    }
  }
  ok("network-log path sanitizer redacts Matrix user, room, alias, event, session and media IDs",
    leaked.length === 0,
    leaked.length ? leaked.join("; ") : `${cases.length} paths checked`);
}

// Requests a part makes fail on purpose (a dead token's 401): path and status.
export const expectedFailures = [];
