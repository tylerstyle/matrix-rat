// Pure-JS crash-note overlay scaffold & fatal trap guard embedded in the external SHA-384
// SRI loader (tools/post_build.py) so Copy/Clear, Reload, SW activation, Web Lock release,
// and media/secret teardown work even when Wasm has aborted (A7-8, A7-9, Browser N3/N4).
//
// tools/post_build.py puts web/db_gate.js ahead of this file and fills in the constants below.
//
// Privacy & CSP contract:
// - `#overlay-note` and `mr.crash_note` ONLY accept strictly validated allowlisted 8-line
//   crash notes (`isValidNote`, mirroring `engine/src/crash.rs` `CrashNote::parse`).
// - No composer draft text, raw `Error.message`, stack traces, URLs, filenames, or
//   Matrix IDs may ever reach `#overlay`, `#overlay-text`, `mr.crash_note`, or the console.
//   `recordTrap(kind)` takes ONLY a closed kind from `CRASH_TRAP_KINDS`, builds the
//   note via `trapNote(kind)`, and uses a fixed static message from `CRASH_STOPPED_MESSAGES`.
//   The one draft exception: "Copy unsent draft" (`#overlay-draft`) copies the text the
//   module left on the button (`__mrDraft`, a property, never an attribute or stored);
//   only when the browser refuses that copy, after the user's click, is it shown in
//   `#overlay-draft-text` for the user to copy by hand.
// - First crash note of a run wins symmetrically (`runNoteLocked` + `#overlay[data-crash-recorded="1"]`),
//   while safe `teardown()` ALWAYS runs BEFORE that early return on every trap or panic.
const CRASH_NOTE_KEY = /* crash_note_key */ "";
const CRASH_LOOP_KEY = /* crash_loop_key */ "";
const RESET_EVENT_CACHE_KEY = /* reset_event_cache_key */ "";
const CRASH_LOOP_WINDOW_SECS = /* crash_loop_window_secs */ 0;
const CRASH_LOOP_MAX_ENTRIES = /* crash_loop_max_entries */ 0;
const CRASH_NOTE_HEADER = /* crash_note_header */ "";
const CRASH_NOTE_SAVED_HINT = /* crash_note_saved_hint */ "";
const CRASH_NOTE_UNSAVED_HINT = /* crash_note_unsaved_hint */ "";
const LOADER_STOPPED_MSG = /* loader_stopped_msg */ "";
const LOADER_OLD_BROWSER_MSG = /* loader_old_browser_msg */ "";
const LOADER_GENERIC_ERROR_MSG = /* loader_generic_error_msg */ "";
const LOGGED_OUT_ELSEWHERE_MSG = /* logged_out_elsewhere_msg */ "";
const RELOAD_TO_CONTINUE_MSG = /* reload_to_continue_msg */ "";
const LOGGED_OUT_ELSEWHERE_KEY = /* logged_out_elsewhere_key */ "";
const OPEN_ROOM_KEY = /* open_room_key */ "";
const LOAD_AGAIN_KEY = /* load_again_key */ "";
const TAKE_BACK_KEY = /* take_back_key */ "";
const TAKE_BACK_WINDOW_MS = /* take_back_window_ms */ 0;
const PEER_OWNER_KEY = /* peer_owner_key */ "";
const LOAD_AGAIN_WINDOW_SECS = /* load_again_window_secs */ 0;
const LOAD_AGAIN_MAX = /* load_again_max */ 0;
const DRAFT_COPY_LABEL = /* draft_copy_label */ "";
const DRAFT_COPY_DONE = /* draft_copy_done */ "";
const DRAFT_COPY_FAILED = /* draft_copy_failed */ "";
const CRASH_VALID_PARTS = new Set(/* crash_valid_parts */ []);
const CRASH_TRAP_KINDS = new Set(/* crash_trap_kinds */ []);
const CRASH_LOOP_KINDS = new Set(["wasm-oom-or-trap", "stack-overflow"]);
const CRASH_STOPPED_MESSAGES = new Set(/* crash_stopped_messages */ []);
const crashOverlay = (() => {
  const MAX_READ_BYTES = 1024;
  const VERSION_RE = /^[A-Za-z0-9.+-]{1,32}$/;
  const BUILD_RE = /^[A-Za-z0-9.+_() -]{1,64}$/;
  const TARGET_RE = /^[A-Za-z0-9._-]{1,64}$/;
  const WHERE_PATH_RE = /^[A-Za-z0-9._/+-]{1,120}$/;
  const DIGITS_RE = /^[0-9]{1,10}$/;
  const UTC_RE = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})Z$/;
  const ASCII_TEXT_RE = /^[\x20-\x7e\r\n]+$/;
  const byId = (id) => document.getElementById(id);
  let runNoteLocked = false;
  let stopped = false;
  let cleanStopped = false;
  let ownLogin = null;
  let recordTouched = false;
  let teardownRan = false;
  let lockReleasePending = false;
  let stopHandler = null;
  const lockReleases = new Set();
  const mediaStreams = new Set();
  const mediaElements = new Set();

  const isDemoSearch = (search) =>
    typeof search === "string" && /(?:^|[?&])demo(?:=|&|$)/.test(search);

  const hasSavedSession = () => {
    try {
      return (
        typeof localStorage !== "undefined" &&
        !!localStorage &&
        localStorage.getItem("mr.session") !== null
      );
    } catch (_) {
      return false;
    }
  };

  const sessionStorageWritable = () => {
    try {
      if (typeof sessionStorage === "undefined" || !sessionStorage) return false;
      const probe = "mr._probe";
      sessionStorage.setItem(probe, "1");
      sessionStorage.removeItem(probe);
      return true;
    } catch (_) {
      return false;
    }
  };

  const canOfferCacheReset = (isSessionCrash) =>
    !!isSessionCrash &&
    !isDemoSearch(typeof location !== "undefined" ? location.search : "") &&
    hasSavedSession() &&
    sessionStorageWritable();

  const registerStop = (fn) => {
    stopHandler = typeof fn === "function" ? fn : null;
  };
  const unregisterStop = () => {
    stopHandler = null;
  };
  const registerLock = (releaseFn) => {
    if (typeof releaseFn === "function") lockReleases.add(releaseFn);
  };
  const unregisterLock = (releaseFn) => {
    lockReleases.delete(releaseFn);
  };
  // Where the browser has no Web Locks, this tab has the session by an entry of its own in
  // `mr.tab_owner` (web/src/lock.rs): `<16hex>:<ms>`. It goes like a lock, never before the
  // gate is shut for good, also where the module is gone. An entry of another tab stays.
  let peerTab = null;
  const notePeerTab = (id) => {
    peerTab = typeof id === "string" && /^[0-9a-f]{16}$/.test(id) ? id : null;
  };
  const dropPeerEntry = () => {
    if (peerTab === null) return;
    try {
      const owner = localStorage.getItem(PEER_OWNER_KEY) || "";
      if (owner.split(":")[0] === peerTab) localStorage.removeItem(PEER_OWNER_KEY);
    } catch (_) {}
  };
  const registerMediaStream = (stream) => {
    if (stream && typeof stream.getTracks === "function") mediaStreams.add(stream);
  };
  const unregisterMediaStream = (stream) => {
    mediaStreams.delete(stream);
  };
  const registerMediaElement = (el) => {
    if (el && typeof el.pause === "function") mediaElements.add(el);
  };
  const unregisterMediaElement = (el) => {
    mediaElements.delete(el);
  };

  const isValidWherePath = (s) =>
    WHERE_PATH_RE.test(s) && !s.startsWith("/") && !s.includes("..") && !s.includes("//");

  const isValidWhere = (s) => {
    if (typeof s !== "string" || s.length === 0 || s.length > 120) return false;
    const colon = s.indexOf(":");
    if (colon >= 0) {
      return isValidWherePath(s.slice(0, colon)) && DIGITS_RE.test(s.slice(colon + 1));
    }
    return isValidWherePath(s);
  };

  const isValidWhen = (s) => {
    if (s === "unknown") return true;
    const m = UTC_RE.exec(s);
    if (!m) return false;
    const month = Number(m[2]);
    const day = Number(m[3]);
    const hour = Number(m[4]);
    const minute = Number(m[5]);
    const second = Number(m[6]);
    return month >= 1 && month <= 12 && day >= 1 && day <= 31 && hour <= 23 && minute <= 59 && second <= 60;
  };

  const isValidNote = (raw) => {
    if (typeof raw !== "string" || raw.length === 0 || raw.length > MAX_READ_BYTES) return false;
    if (raw.includes("\0") || !ASCII_TEXT_RE.test(raw)) return false;
    let trimmed = raw.endsWith("\n") ? raw.slice(0, -1) : raw;
    if (trimmed.endsWith("\r")) trimmed = trimmed.slice(0, -1);
    const lines = trimmed.split("\n").map((l) => (l.endsWith("\r") ? l.slice(0, -1) : l));
    if (lines.length !== 8 || lines[0] !== CRASH_NOTE_HEADER) return false;
    const seen = Object.create(null);
    for (let i = 1; i < lines.length; i++) {
      const sep = lines[i].indexOf(": ");
      if (sep <= 0) return false;
      const key = lines[i].slice(0, sep);
      const val = lines[i].slice(sep + 2);
      if (Object.prototype.hasOwnProperty.call(seen, key)) return false;
      seen[key] = val;
    }
    return (
      typeof seen.version === "string" && VERSION_RE.test(seen.version) &&
      typeof seen.build === "string" && BUILD_RE.test(seen.build) &&
      typeof seen.target === "string" && TARGET_RE.test(seen.target) &&
      (seen.platform === "terminal" || seen.platform === "browser") &&
      CRASH_VALID_PARTS.has(seen.part) &&
      isValidWhere(seen.where) &&
      isValidWhen(seen.when)
    );
  };

  // What the app had drawn goes when it stops: the overlay only lies over it.
  const emptyScreen = () => {
    for (const id of ["term", "avatars"]) {
      try {
        const el = byId(id);
        if (el) el.textContent = "";
      } catch (_) {}
    }
  };

  // Whose login the saved record is (engine/src/matrix/auth/record.rs): `null` where nobody
  // is logged in (no record, or one whose session the server ended), `undefined` where that
  // cannot be told. By the account and the device: the tokens in it change all the time.
  const savedLogin = () => {
    try {
      const raw = localStorage.getItem("mr.session");
      if (raw === null) return null;
      const { user, device, ended } = JSON.parse(raw);
      if (ended === true) return null;
      if (typeof user === "string" && typeof device === "string") return JSON.stringify([user, device]);
    } catch (_) {}
    return undefined;
  };

  // The app's word that a login runs on this page now (its record is written by then), or
  // that it has ended here. What other tabs did to the record before was about another one.
  const noteOwnLogin = (runs) => {
    ownLogin = (runs === true && savedLogin()) || null;
    recordTouched = false;
  };

  // The login of this page ended in another tab: its record is gone, ended or another
  // login's. A page that stopped still has the chat, and an unsent draft, in its memory: it
  // loads again, which lets go of all of it, and says why (showLoggedOutElsewhere). The room
  // it had open is forgotten, as in the tab that logs out, and so are the times it loaded
  // itself again (loadAgainWithin). Looked at when another tab touches the record and when
  // this page stops: either may come first.
  const reloadIfLoginEnded = () => {
    if (!stopped || !recordTouched || ownLogin === null) return;
    const saved = savedLogin();
    if (saved === undefined || saved === ownLogin) return;
    ownLogin = null;
    try {
      sessionStorage.removeItem(OPEN_ROOM_KEY);
      sessionStorage.removeItem(LOAD_AGAIN_KEY);
    } catch (_) {}
    try {
      sessionStorage.setItem(LOGGED_OUT_ELSEWHERE_KEY, "1");
    } catch (_) {}
    try {
      location.reload();
    } catch (_) {}
  };

  const markCleanStopped = () => {
    stopped = true;
    cleanStopped = true;
    emptyScreen();
    reloadIfLoginEnded();
  };

  let loadAgainTimer = null;
  const callOffLoadAgain = () => {
    if (loadAgainTimer !== null) clearTimeout(loadAgainTimer);
    loadAgainTimer = null;
  };

  // The locks go with the page, the entry in mr.tab_owner does not.
  const loadAgainNow = () => {
    callOffLoadAgain();
    dbGate.shutForGood();
    dropPeerEntry();
    try {
      location.reload();
    } catch (_) {}
  };

  // Whether the page may load again by itself, as the module said last: nothing would be lost
  // (Shell::reload_by_hand). Asked where a trap ended the module, which cannot tell any more.
  // Before its first word there is nothing to lose.
  let byItself = true;
  const noteByItself = (may) => {
    byItself = may === true;
  };

  // A page that was refused a write while it was frozen loads again by itself: after `ms` at
  // the latest, whatever the module does until then, and without asking whether to leave.
  // Not more than LOAD_AGAIN_MAX times within the window, and not where that cannot be
  // counted: `false` then, and the page says "Reload to continue".
  const loadAgainWithin = (ms) => {
    try {
      const now = Math.floor(Date.now() / 1000);
      const raw = sessionStorage.getItem(LOAD_AGAIN_KEY) || "";
      const times = raw.length <= 64 && /^[0-9]+(,[0-9]+)*$/.test(raw) ? raw.split(",").map(Number) : [];
      const recent = times.filter((at) => at <= now && now - at < LOAD_AGAIN_WINDOW_SECS);
      if (recent.length >= LOAD_AGAIN_MAX) return false;
      const next = [...recent, now].join(",");
      sessionStorage.setItem(LOAD_AGAIN_KEY, next);
      if (sessionStorage.getItem(LOAD_AGAIN_KEY) !== next) return false;
    } catch (_) {
      return false;
    }
    stopped = true;
    cleanStopped = true;
    callOffLoadAgain();
    loadAgainTimer = setTimeout(loadAgainNow, ms);
    return true;
  };

  // When "Reload" was tapped on the page before this one, if another tab had taken the session
  // from it (the listener on #overlay-link, below). Taken out of the storage as this script
  // runs, so that it is worth this one start: a later reload and a copy of the tab find
  // nothing. Where it cannot be taken out, it does not count.
  let takeBackAt = null;
  try {
    const at = sessionStorage.getItem(TAKE_BACK_KEY);
    sessionStorage.removeItem(TAKE_BACK_KEY);
    if (at !== null && /^[0-9]{1,16}$/.test(at)) takeBackAt = Number(at);
  } catch (_) {}

  // Whether this start is to take the session back without asking: `true` once, and only for
  // a tap of the last few seconds.
  const takeBackAsked = () => {
    const at = takeBackAt;
    takeBackAt = null;
    const now = Date.now();
    return at !== null && at <= now && now - at <= TAKE_BACK_WINDOW_MS;
  };

  const isBenignResizeObserverError = (ev) => {
    try {
      return (
        !!ev &&
        ev.error == null &&
        typeof ev.message === "string" &&
        ev.message.startsWith("ResizeObserver loop")
      );
    } catch (_) {
      return false;
    }
  };

  const isCrashRecorded = () => {
    if (runNoteLocked) return true;
    const overlay = byId("overlay");
    return !!overlay && overlay.getAttribute("data-crash-recorded") === "1";
  };

  const focusEl = (el) => {
    if (el && !el.hidden && typeof el.focus === "function") {
      try {
        el.focus({ preventScroll: true });
      } catch (_) {
        try {
          el.focus();
        } catch (_) {}
      }
    }
  };

  const refreshStoppedBarUpdate = () => {
    try {
      const sw = navigator && navigator.serviceWorker;
      if (!sw || typeof sw.getRegistration !== "function") return;
      Promise.resolve(sw.getRegistration()).then((reg) => {
        if (!reg || !reg.waiting) return;
        const wrap = byId("bar-update");
        const txt = byId("bar-update-text");
        const btn = byId("bar-reload");
        if (txt) txt.textContent = "Update available";
        if (btn) {
          btn.textContent = "Reload";
          btn.hidden = false;
        }
        if (wrap) wrap.hidden = false;
      }, () => {});
    } catch (_) {}
  };

  const activateWaitingSwOrReload = () => {
    const reloadPage = () => {
      try {
        location.reload();
      } catch (_) {}
    };
    try {
      const sw = navigator && navigator.serviceWorker;
      if (!sw || typeof sw.getRegistration !== "function") {
        reloadPage();
        return;
      }
      const btn = byId("bar-reload");
      const txt = byId("bar-update-text");
      if (btn) btn.hidden = true;
      if (txt) txt.textContent = "Updating…";
      let done = false;
      const onceReload = () => {
        if (done) return;
        done = true;
        reloadPage();
      };
      try {
        if (typeof sw.addEventListener === "function") {
          sw.addEventListener("controllerchange", onceReload, { once: true });
        }
      } catch (_) {}
      Promise.resolve(sw.getRegistration()).then(
        (reg) => {
          const waiting = reg && reg.waiting;
          if (waiting && typeof waiting.postMessage === "function") {
            try {
              waiting.postMessage("activate");
              if (typeof setTimeout === "function") setTimeout(onceReload, 5000);
              return;
            } catch (_) {}
          }
          onceReload();
        },
        onceReload,
      );
    } catch (_) {
      reloadPage();
    }
  };

  // Whoever gets the locks may write: this page may not from here on. Not before either:
  // while it holds them (until its worker has ended, or 3 s) nobody else writes, and a write
  // under way ends well.
  const releaseAllLocks = () => {
    dbGate.shutForGood();
    dropPeerEntry();
    for (const release of Array.from(lockReleases)) {
      lockReleases.delete(release);
      try {
        release();
      } catch (_) {}
    }
  };

  let lockReleaseTimer = null;
  const finishDeferredLocks = () => {
    if (lockReleaseTimer !== null && typeof clearTimeout === "function") {
      try {
        clearTimeout(lockReleaseTimer);
      } catch (_) {}
    }
    lockReleaseTimer = null;
    lockReleasePending = false;
    releaseAllLocks();
  };

  const deferLockRelease = (timeoutMs) => {
    if (lockReleasePending) return true;
    lockReleasePending = true;
    const ms =
      typeof timeoutMs === "number" && timeoutMs > 0 && timeoutMs <= 10000 ? timeoutMs : 3000;
    if (typeof setTimeout === "function") {
      lockReleaseTimer = setTimeout(finishDeferredLocks, ms);
      return true;
    }
    finishDeferredLocks();
    return true;
  };

  const notifyWorkerStopped = () => {
    if (!stopped && !lockReleasePending) return;
    finishDeferredLocks();
  };

  // Always-run safe teardown: runs BEFORE any first-note-wins early return and from
  // Rust's panic hook. When a live Rust stop callback is registered (e.g. a JS-only
  // error/unhandledrejection where Wasm is still alive), it fences and stops the worker
  // BEFORE releasing Web Locks so two tabs cannot share IndexedDB; if Wasm is genuinely
  // trapped/dead (call throws) or takes too long, locks are released after the bounded
  // delay without touching dead Wasm memory.
  const teardown = () => {
    stopped = true;
    const firstRun = !teardownRan;
    teardownRan = true;
    let deferredLockRelease = false;
    if (typeof stopHandler === "function") {
      const fn = stopHandler;
      stopHandler = null;
      try {
        const maybePromise = fn();
        if (maybePromise && typeof maybePromise.then === "function") {
          deferredLockRelease = true;
          deferLockRelease(3000);
          Promise.resolve(maybePromise).then(finishDeferredLocks, finishDeferredLocks);
        }
      } catch (_) {
        deferredLockRelease = false;
      }
    }
    if (!deferredLockRelease && !lockReleasePending) {
      releaseAllLocks();
    }
    for (const el of Array.from(mediaElements)) {
      mediaElements.delete(el);
      try {
        el.pause();
      } catch (_) {}
    }
    for (const stream of Array.from(mediaStreams)) {
      mediaStreams.delete(stream);
      try {
        const tracks = stream.getTracks();
        for (let i = 0; i < tracks.length; i++) {
          if (tracks[i] && typeof tracks[i].stop === "function") {
            try {
              tracks[i].stop();
            } catch (_) {}
          }
        }
      } catch (_) {}
    }
    if (!firstRun) {
      return;
    }
    emptyScreen();
    try {
      window.onbeforeunload = null;
    } catch (_) {}
    try {
      const secret = byId("field-secret");
      if (secret) secret.value = "";
    } catch (_) {}
    try {
      for (const id of ["field-text", "field-line", "field-secret"]) {
        const el = byId(id);
        if (el) {
          el.disabled = true;
          if (typeof el.blur === "function") el.blur();
        }
      }
    } catch (_) {}
    try {
      const active = document.activeElement;
      const overlay = byId("overlay");
      const insideOverlay =
        overlay && active && typeof overlay.contains === "function" && overlay.contains(active);
      if (active && !insideOverlay && typeof active.blur === "function") active.blur();
    } catch (_) {}
    try {
      const field = byId("field");
      if (field) {
        field.hidden = true;
        if (field.classList && typeof field.classList.remove === "function") {
          field.classList.remove("mr-field-overlay", "mr-field-focused", "mr-field-desktop");
        }
      }
    } catch (_) {}
    try {
      const splash = byId("splash");
      if (splash) splash.hidden = true;
    } catch (_) {}
    try {
      const vp = byId("video-player");
      if (vp && typeof vp.pause === "function") vp.pause();
    } catch (_) {}
    try {
      const vo = byId("video-overlay");
      if (vo) vo.hidden = true;
    } catch (_) {}
    try {
      if (typeof document.querySelectorAll === "function") {
        const els = document.querySelectorAll("audio, video");
        for (let i = 0; i < els.length; i++) {
          if (els[i] && typeof els[i].pause === "function") {
            try {
              els[i].pause();
            } catch (_) {}
          }
        }
      }
    } catch (_) {}
    refreshStoppedBarUpdate();
    reloadIfLoginEnded();
  };

  const classifyTrap = (err, fallbackKind) => {
    try {
      if (typeof WebAssembly !== "undefined") {
        if (
          err instanceof WebAssembly.RuntimeError ||
          err instanceof WebAssembly.CompileError ||
          err instanceof WebAssembly.LinkError
        ) {
          return "wasm-oom-or-trap";
        }
      }
      if (err instanceof RangeError) {
        return "stack-overflow";
      }
      const name = err && typeof err === "object" && typeof err.name === "string" ? err.name : "";
      if (name === "RuntimeError" || name === "CompileError" || name === "LinkError") {
        return "wasm-oom-or-trap";
      }
      if (name === "RangeError") {
        return "stack-overflow";
      }
    } catch (_) {}
    return fallbackKind;
  };

  const trapNote = (kind) => {
    const safeWhere = typeof kind === "string" && CRASH_TRAP_KINDS.has(kind) ? kind : "unknown";
    const meta = document.querySelector('meta[name="build"]');
    const rawBuild = meta ? (meta.getAttribute("content") || "").trim() : "";
    const build = BUILD_RE.test(rawBuild) ? rawBuild : "unknown";
    const rawVersion = rawBuild.split("+")[0].trim();
    const version = VERSION_RE.test(rawVersion) ? rawVersion : "unknown";
    let when = "unknown";
    try {
      const iso = new Date().toISOString().slice(0, 19) + "Z";
      if (isValidWhen(iso)) when = iso;
    } catch (_) {}
    return (
      CRASH_NOTE_HEADER + "\n" +
      "version: " + version + "\n" +
      "build: " + build + "\n" +
      "target: wasm32-unknown-unknown\n" +
      "platform: browser\n" +
      "part: js-trap\n" +
      "where: " + safeWhere + "\n" +
      "when: " + when + "\n"
    );
  };

  const hideNote = (keepReset = false) => {
    const note = byId("overlay-note");
    const hint = byId("overlay-hint");
    const actions = byId("overlay-actions");
    const resetBtn = byId("overlay-reset-cache");
    const copyBtn = byId("overlay-copy");
    if (note) {
      note.textContent = "";
      note.hidden = true;
    }
    if (hint) {
      hint.textContent = CRASH_NOTE_SAVED_HINT;
      hint.hidden = true;
    }
    if (actions) actions.hidden = true;
    if (resetBtn && !keepReset) resetBtn.hidden = true;
    if (copyBtn) copyBtn.textContent = "Copy note";
  };

  const showNote = (noteText, saved = true, offerReset = false) => {
    if (!isValidNote(noteText)) {
      if (!isCrashRecorded()) hideNote(false);
      return false;
    }
    if (isCrashRecorded()) return false;
    runNoteLocked = true;
    const overlay = byId("overlay");
    if (overlay) overlay.setAttribute("data-crash-recorded", "1");
    const note = byId("overlay-note");
    const hint = byId("overlay-hint");
    const actions = byId("overlay-actions");
    const resetBtn = byId("overlay-reset-cache");
    const copyBtn = byId("overlay-copy");
    if (note) {
      note.textContent = noteText;
      note.hidden = false;
    }
    if (hint) {
      hint.textContent = saved === false ? CRASH_NOTE_UNSAVED_HINT : CRASH_NOTE_SAVED_HINT;
      hint.hidden = false;
    }
    if (actions) actions.hidden = false;
    if (resetBtn) resetBtn.hidden = !offerReset;
    if (copyBtn) copyBtn.textContent = "Copy note";
    focusEl(copyBtn);
    return true;
  };

  const recordCrashLoop = (nowSecs) => {
    try {
      if (typeof sessionStorage === "undefined" || !sessionStorage) return "";
      const now =
        typeof nowSecs === "number" && Number.isFinite(nowSecs) && nowSecs >= 0
          ? Math.floor(nowSecs)
          : Math.floor(Date.now() / 1000);
      const raw = sessionStorage.getItem(CRASH_LOOP_KEY) || "";
      const recent = [];
      if (raw.length > 0 && raw.length <= 128 && /^[0-9,]+$/.test(raw)) {
        const parts = raw.split(",");
        for (let i = 0; i < parts.length && i < CRASH_LOOP_MAX_ENTRIES * 2; i++) {
          const ts = Number(parts[i]);
          if (Number.isInteger(ts) && ts <= now && now - ts <= CRASH_LOOP_WINDOW_SECS) {
            recent.push(ts);
          }
        }
      }
      recent.push(now);
      while (recent.length > CRASH_LOOP_MAX_ENTRIES) recent.shift();
      const next = recent.join(",");
      sessionStorage.setItem(CRASH_LOOP_KEY, next);
      return next;
    } catch (_) {
      return "";
    }
  };

  const saveNote = (noteText) => {
    if (!isValidNote(noteText) || isCrashRecorded()) return false;
    try {
      localStorage.setItem(CRASH_NOTE_KEY, noteText);
      return true;
    } catch (_) {
      return false;
    }
  };

  const clearNote = () => {
    try {
      localStorage.removeItem(CRASH_NOTE_KEY);
    } catch (_) {}
    // Keep #overlay-reset-cache visible if it was offered (L5).
    hideNote(true);
    focusEl(byId("overlay-link"));
  };

  const showStopped = (message, noteText, saved = true, offerReset = false) => {
    if (cleanStopped) return false;
    teardown();
    if (isCrashRecorded()) return false;
    const safeMsg =
      typeof message === "string" && CRASH_STOPPED_MESSAGES.has(message)
        ? message
        : LOADER_STOPPED_MSG;
    const hasNote = typeof noteText === "string" && noteText.length > 0;
    const bar = byId("bar");
    const text = byId("overlay-text");
    const button = byId("overlay-button");
    const secondary = byId("overlay-secondary");
    const link = byId("overlay-link");
    const overlay = byId("overlay");
    if (bar) bar.hidden = false;
    if (button) button.hidden = true;
    if (secondary) secondary.hidden = true;
    if (text) text.textContent = safeMsg;
    if (link) {
      link.textContent = "Reload";
      link.setAttribute("href", location.href.split("#")[0]);
      link.hidden = false;
    }
    if (overlay) overlay.hidden = false;
    if (hasNote) {
      if (!showNote(noteText, saved, offerReset)) {
        focusEl(link);
        return false;
      }
    } else {
      hideNote(false);
      focusEl(link);
    }
    return true;
  };

  // The start after reloadIfLoginEnded: says why the page stopped, and starts nothing. The
  // tab that logged out is loading again just now, and a start here could take its place.
  // Whether it was that start; the next one is a start like any other.
  const showLoggedOutElsewhere = () => {
    try {
      if (sessionStorage.getItem(LOGGED_OUT_ELSEWHERE_KEY) === null) return false;
      sessionStorage.removeItem(LOGGED_OUT_ELSEWHERE_KEY);
    } catch (_) {
      return false;
    }
    showStopped(LOGGED_OUT_ELSEWHERE_MSG);
    cleanStopped = true;
    // The service worker asks every page whether a click on a notification is for it, and
    // waits for one that does not answer: this one will never have the session.
    try {
      navigator.serviceWorker.addEventListener("message", (ev) => {
        const port = ev.ports && ev.ports[0];
        if (!port || !ev.data || ev.data.type !== "notice-probe") return;
        port.postMessage({ owns: false, ready: false, pending: false });
      });
    } catch (_) {}
    return true;
  };

  // Closed-kind entry point (Browser N3): accepts ONLY a static kind from CRASH_TRAP_KINDS
  // (anything else collapses to "unknown"), runs teardown() unconditionally, builds the note
  // internally via trapNote(kind), and displays only a fixed static overlay message.
  const recordTrap = (kind) => {
    const safeKind = typeof kind === "string" && CRASH_TRAP_KINDS.has(kind) ? kind : "unknown";
    if (cleanStopped) {
      if (CRASH_LOOP_KINDS.has(safeKind)) deferLockRelease(3000);
      return false;
    }
    // What the module trips over after a write was refused while the page was frozen is no
    // crash: the page loads again, or says that it needs to where that would lose something.
    // Asked before the teardown: the gate is shut for good as the locks go, there or once the
    // worker has ended, and says nothing of it any more.
    const refused = dbGate.refused() && !isCrashRecorded();
    teardown();
    if (refused) {
      if (!byItself || !loadAgainWithin(0)) {
        showStopped(RELOAD_TO_CONTINUE_MSG);
        cleanStopped = true;
      }
      return false;
    }
    if (isCrashRecorded()) return false;
    // L5: count only real runtime Wasm/stack crashes toward mr.crash_loop (never load failures
    // or ?demo).
    if (CRASH_LOOP_KINDS.has(safeKind) && !isDemoSearch(typeof location !== "undefined" ? location.search : "")) {
      recordCrashLoop();
    }
    const note = trapNote(safeKind);
    try {
      if (typeof console !== "undefined" && typeof console.log === "function") {
        console.log("matrix-rat: stopped by a trap (" + safeKind + ")");
      }
    } catch (_) {}
    const saved = saveNote(note);
    const isSessionCrash = safeKind !== "module-load-failed";
    const offerReset = canOfferCacheReset(isSessionCrash);
    const msg =
      safeKind === "module-load-failed" ? LOADER_GENERIC_ERROR_MSG : LOADER_STOPPED_MSG;
    return showStopped(msg, note, saved, offerReset);
  };

  const selectNote = () => {
    const note = byId("overlay-note");
    if (!note || typeof window.getSelection !== "function") return;
    try {
      const range = document.createRange();
      range.selectNodeContents(note);
      const sel = window.getSelection();
      if (sel) {
        sel.removeAllRanges();
        sel.addRange(range);
      }
    } catch (_) {}
  };

  const copyBtn = byId("overlay-copy");
  if (copyBtn) {
    copyBtn.addEventListener("click", () => {
      const note = byId("overlay-note");
      const value = note ? note.textContent || "" : "";
      if (!value) return;
      const onFail = () => {
        selectNote();
        copyBtn.textContent = "Copy failed";
      };
      try {
        const cb = navigator.clipboard;
        if (!cb || typeof cb.writeText !== "function") {
          onFail();
          return;
        }
        Promise.resolve(cb.writeText(value)).then(
          () => {
            copyBtn.textContent = "Copied";
          },
          onFail,
        );
      } catch (_) {
        onFail();
      }
    });
  }
  const clearBtn = byId("overlay-clear");
  if (clearBtn) {
    clearBtn.addEventListener("click", clearNote);
  }
  const resetCacheBtn = byId("overlay-reset-cache");
  if (resetCacheBtn) {
    resetCacheBtn.addEventListener("click", () => {
      let scheduled = false;
      try {
        if (typeof sessionStorage !== "undefined" && sessionStorage) {
          sessionStorage.setItem(RESET_EVENT_CACHE_KEY, "1");
          scheduled = true;
        }
      } catch (_) {
        scheduled = false;
      }
      if (!scheduled) {
        resetCacheBtn.hidden = true;
        const hint = byId("overlay-hint");
        if (hint) {
          hint.textContent = "Could not schedule a message cache reset in this browser.";
          hint.hidden = false;
        }
        return;
      }
      try {
        location.reload();
      } catch (_) {}
    });
  }
  // "Reload" on a page that another tab took the session from (`data-take-back`, set by
  // `dom::show_overlay`) answers already what the start would ask ("Use here"). Only a plain
  // tap or Enter of the user's: one that opens another tab would give that tab a copy of the
  // mark. The link does its work either way; without the mark the start asks.
  const overlayLink = byId("overlay-link");
  if (overlayLink) {
    overlayLink.addEventListener("click", (ev) => {
      if (overlayLink.getAttribute("data-take-back") === null) return;
      if (!ev || !ev.isTrusted || ev.button !== 0) return;
      if (ev.ctrlKey || ev.metaKey || ev.shiftKey || ev.altKey) return;
      try {
        sessionStorage.setItem(TAKE_BACK_KEY, String(Date.now()));
      } catch (_) {}
    });
  }
  const barReload = byId("bar-reload");
  if (barReload) {
    barReload.addEventListener(
      "click",
      (ev) => {
        if (!stopped) return;
        if (ev && typeof ev.stopImmediatePropagation === "function") {
          ev.stopImmediatePropagation();
        }
        if (ev && typeof ev.preventDefault === "function") {
          ev.preventDefault();
        }
        activateWaitingSwOrReload();
      },
      true,
    );
  }
  if (typeof window.addEventListener === "function") {
    window.addEventListener(
      "beforeunload",
      (ev) => {
        if (!stopped) return;
        if (ev && typeof ev.stopImmediatePropagation === "function") {
          ev.stopImmediatePropagation();
        }
      },
      true,
    );
    window.addEventListener("error", (ev) => {
      if (ev && ev.target && ev.target !== window) return;
      if (isBenignResizeObserverError(ev)) return;
      recordTrap(classifyTrap(ev && ev.error, "js-error"));
    });
    window.addEventListener("unhandledrejection", (ev) => {
      recordTrap(classifyTrap(ev && ev.reason, "unhandled-rejection"));
    });
    // Other tabs' changes only: the browser tells a page nothing of its own. A key of
    // `null` is a storage emptied as a whole.
    window.addEventListener("storage", (ev) => {
      try {
        if (!ev || ev.storageArea !== localStorage) return;
      } catch (_) {
        return;
      }
      if (ev.key !== null && ev.key !== "mr.session") return;
      recordTouched = true;
      reloadIfLoginEnded();
    });
  }
  // "Copy unsent draft": here, not in the module, which may run no more.
  const draftBtn = byId("overlay-draft");
  if (draftBtn) {
    draftBtn.addEventListener("click", () => {
      const value = typeof draftBtn.__mrDraft === "string" ? draftBtn.__mrDraft : "";
      if (!value) return;
      const onFail = () => {
        draftBtn.textContent = DRAFT_COPY_LABEL;
        const status = byId("overlay-draft-status");
        const field = byId("overlay-draft-text");
        if (status) {
          status.textContent = DRAFT_COPY_FAILED;
          status.hidden = false;
        }
        if (field) {
          field.value = value;
          field.hidden = false;
          try {
            field.focus();
            field.select();
            // iOS Safari selects nothing of a read-only field on select() alone.
            field.setSelectionRange(0, field.value.length);
          } catch (_) {}
        }
      };
      try {
        const cb = navigator.clipboard;
        if (!cb || typeof cb.writeText !== "function") {
          onFail();
          return;
        }
        Promise.resolve(cb.writeText(value)).then(
          () => {
            draftBtn.textContent = DRAFT_COPY_DONE;
            // Copied after a refusal: the failure and the text shown for it go.
            const status = byId("overlay-draft-status");
            const field = byId("overlay-draft-text");
            if (status) {
              status.textContent = "";
              status.hidden = true;
            }
            if (field) {
              field.value = "";
              field.hidden = true;
            }
          },
          onFail,
        );
      } catch (_) {
        onFail();
      }
    });
  }
  // Closed public surface (Browser N3 / Nit 1): never expose raw `saveNote`, `showNote`,
  // or `showStopped` taking arbitrary strings; callers use `recordTrap(closedKind)`.
  return Object.freeze({
    key: CRASH_NOTE_KEY,
    isValidNote,
    isCrashRecorded,
    trapNote,
    hideNote,
    clearNote,
    recordTrap,
    recordCrashLoop,
    markCleanStopped,
    noteByItself,
    loadAgainWithin,
    loadAgainNow,
    callOffLoadAgain,
    takeBackAsked,
    noteOwnLogin,
    notePeerTab,
    showLoggedOutElsewhere,
    teardown,
    deferLockRelease,
    notifyWorkerStopped,
    registerStop,
    unregisterStop,
    registerLock,
    unregisterLock,
    registerMediaStream,
    unregisterMediaStream,
    registerMediaElement,
    unregisterMediaElement,
  });
})();
window.__mrCrashOverlay = crashOverlay;
