// A store that is busy as its page goes, for the checks that a draft survives it: those in Chromium
// (smoke/drafts-left.mjs) and in Firefox (firefox.mjs). Both run these texts in the page.

// Where a page leaves the drafts that the store has not taken yet.
export const LEFT = "mr.pending_drafts";

// Keeps the store of the rooms busy for so many milliseconds: a write of its own holds it, and the
// app's waits for that one. Answers once it holds it.
export const HOLD = `(async (ms) => {
  for (const { name } of await indexedDB.databases()) {
    const db = await new Promise((done) => {
      const request = indexedDB.open(name);
      request.onsuccess = () => done(request.result);
      request.onerror = request.onblocked = () => done(null);
    });
    if (!db) continue;
    db.onversionchange = () => db.close();
    if (![...db.objectStoreNames].includes("kv")) { db.close(); continue; }
    return new Promise((held) => {
      const until = performance.now() + ms;
      const write = db.transaction(["kv"], "readwrite");
      write.oncomplete = write.onabort = write.onerror = () => db.close();
      const store = write.objectStore("kv");
      const again = () => { if (performance.now() < until) store.get("-").onsuccess = again; };
      store.get("-").onsuccess = () => { held(true); again(); };
    });
  }
  return false;
})`;

// Notes in each new document, before the app's own scripts, whether a page has left something.
export const NOTE = `if (top === self) window.__foundLeft = (() => {
  try { return localStorage.getItem(${JSON.stringify(LEFT)}) !== null; } catch { return false; }
})();`;
export const FOUND = "window.__foundLeft === true";
