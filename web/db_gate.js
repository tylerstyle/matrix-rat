// The gate before this page's writes to its databases, placed ahead of the crash overlay
// scaffold (web/crash_overlay.js), which shuts it before it lets go of the locks. The browser
// freezes a page wherever it is, and lets it run on after another tab has taken the session
// over: what the SDK was about to store is then older than what the other tab stored since.
// `web/src/lock.rs` shuts the gate as the page freezes, and opens it once the session is known
// to be this page's still.
//
// - It never waits and never queues: a write, and an `open` or `deleteDatabase`, gets an
//   `AbortError` at once. Reading stays free.
// - Writes under way are undone as it shuts. One the browser is finishing already cannot be:
//   it is stored whole, and what another tab reads waits for it. Nothing was refused then.
// - After a refusal the SDK's memory is ahead of its stores: the gate does not open again
//   (`reopen` says so), and the page loads again (`web/src/lock.rs`).
// - What the page had asked the server for before it froze is given up at the write fence, so that
//   its answer is not refused here, nor stored after this opens again. How the two go together is
//   in the head of `engine/src/matrix/fence.rs`.
// - The demo, a page that stopped before its start, and any other page of the origin never arm
//   it: there the browser's own functions stay as they are.
const dbGate = (() => {
  // The writes under way, and the upgrades of a database being opened.
  const begun = new Set();
  let armed = false;
  let isShut = false;
  let forGood = false;
  let wasRefused = false;

  const onEnd = (ev) => {
    begun.delete(ev.target);
  };

  const follow = (tx) => {
    begun.add(tx);
    tx.addEventListener("complete", onEnd);
    tx.addEventListener("abort", onEnd);
  };

  const undo = (tx) => {
    try {
      tx.abort();
      wasRefused = true;
    } catch (_) {
      // Being finished already: it is stored, and nothing was refused.
    }
  };

  const refuse = () => {
    wasRefused = true;
    throw new DOMException("this page may not write now", "AbortError");
  };

  const arm = () => {
    if (armed || typeof IDBDatabase === "undefined" || typeof IDBFactory === "undefined") return;
    armed = true;
    isShut = forGood;
    const { transaction } = IDBDatabase.prototype;
    const { open, deleteDatabase } = IDBFactory.prototype;
    IDBDatabase.prototype.transaction = function (...args) {
      if (args[1] === undefined || args[1] === "readonly") {
        return Reflect.apply(transaction, this, args);
      }
      if (isShut) refuse();
      const tx = Reflect.apply(transaction, this, args);
      follow(tx);
      return tx;
    };
    IDBFactory.prototype.open = function (...args) {
      if (isShut) refuse();
      const request = Reflect.apply(open, this, args);
      // The first listener, ahead of the caller's: it may have been asked for before the gate
      // shut, and an upgrade writes.
      request.addEventListener("upgradeneeded", (ev) => {
        const upgrade = request.transaction;
        if (!isShut) {
          if (upgrade) follow(upgrade);
          return;
        }
        ev.stopImmediatePropagation();
        if (upgrade) undo(upgrade);
      });
      return request;
    };
    IDBFactory.prototype.deleteDatabase = function (...args) {
      if (isShut) refuse();
      return Reflect.apply(deleteDatabase, this, args);
    };
  };

  // For new writes only: those under way may finish.
  const shutForNew = () => {
    if (armed) isShut = true;
  };

  const shut = () => {
    if (!armed) return;
    isShut = true;
    for (const tx of Array.from(begun)) {
      begun.delete(tx);
      undo(tx);
    }
  };

  const shutForGood = () => {
    forGood = true;
    shut();
  };

  // Whether it is open now: not after a refusal, and not once it was shut for good.
  const reopen = () => {
    if (!armed) return true;
    if (forGood || wasRefused) return false;
    isShut = false;
    return true;
  };

  // Whether the frozen page was refused something. What a page is refused that has ended
  // (`shutForGood`) is of no account.
  const refused = () => isShut && wasRefused && !forGood;

  return Object.freeze({ arm, shutForNew, shut, shutForGood, reopen, refused });
})();
window.__mrDbGate = dbGate;
