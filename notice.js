// The notice that replaces matrix-rat's browser app on this address (it moved to
// https://tergelius.de/matrix-rat/app/). One button removes what the app kept on this
// origin: its databases (keys, session, caches), local storage, the service worker and its
// caches. Nothing is sent anywhere; the old session is signed out from the new app
// (Settings, Sessions). Nothing is logged.
"use strict";

// The app's databases are named "<store>::<part>"; the store prefix is in the saved
// session ("mr.session", engine/src/matrix/auth/record.rs). These parts are deleted by name
// where the browser cannot list its databases (engine/src/matrix/auth/leftovers.rs).
const PARTS = ["::matrix-sdk-state", "::matrix-sdk-crypto", "::matrix-sdk-crypto-meta", "::event_cache", "::media"];

function knownDatabases() {
  const names = [];
  try {
    const record = JSON.parse(localStorage.getItem("mr.session") || "null");
    const store = record && typeof record.store === "string" ? record.store : "";
    if (/^mr-[0-9a-f]+$/.test(store)) {
      for (const part of PARTS) names.push(store + part);
    }
  } catch (e) {}
  return names;
}

function deleteDatabase(name) {
  return new Promise((done) => {
    let request;
    try {
      request = indexedDB.deleteDatabase(name);
    } catch (e) {
      done("error");
      return;
    }
    request.onsuccess = () => done(null);
    request.onerror = () => done("error");
    // Another tab of this address still has it open.
    request.onblocked = () => done("blocked");
  });
}

async function clearOrigin() {
  const problems = new Set();
  // Read before anything is cleared: the names of the databases.
  const names = new Set(knownDatabases());
  if (self.indexedDB) {
    if (typeof indexedDB.databases === "function") {
      try {
        for (const db of await indexedDB.databases()) if (db.name) names.add(db.name);
      } catch (e) {}
    }
    for (const result of await Promise.all([...names].map(deleteDatabase))) {
      if (result) problems.add(result);
    }
  }
  if (navigator.serviceWorker) {
    try {
      for (const reg of await navigator.serviceWorker.getRegistrations()) await reg.unregister();
    } catch (e) { problems.add("error"); }
  }
  if (self.caches) {
    try {
      for (const name of await caches.keys()) await caches.delete(name);
    } catch (e) { problems.add("error"); }
  }
  // Last: the saved session told the database names.
  if (!problems.has("blocked")) {
    try { localStorage.clear(); } catch (e) { problems.add("error"); }
    try { sessionStorage.clear(); } catch (e) { problems.add("error"); }
  }
  return problems;
}

document.addEventListener("DOMContentLoaded", () => {
  const button = document.getElementById("clear");
  const status = document.getElementById("status");
  button.hidden = false;
  button.addEventListener("click", async () => {
    if (!confirm("Remove matrix-rat's data from this address on this device? Your account and messages are not affected; make sure you can log in at the new address first.")) return;
    button.disabled = true;
    status.textContent = "Removing…";
    const problems = await clearOrigin();
    if (problems.size === 0) {
      status.textContent = "Done: nothing of matrix-rat is left at this address on this device.";
      return;
    }
    button.disabled = false;
    status.textContent = problems.has("blocked")
      ? "Not finished: matrix-rat is still open in another tab or window of this address. Close it, then press the button again."
      : "Partly done. Press the button again, or clear this site's data in your browser's settings.";
  });
});
