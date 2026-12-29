// Sound: playing voice and audio messages, and recording a voice message. The browser runs with a
// made-up microphone (see smoke.sh).

import { createCipheriv, createHash, randomBytes } from "node:crypto";
import { noted, ok, sessionUrl, sleep } from "./driver/run.mjs";
import { waitEvent } from "./driver/devtools.mjs";
import { demoUrl, Page } from "./driver/page.mjs";
import { afterLogin, afterStart, isSyncedScreen, logOut } from "./driver/login.mjs";

// --- 5a-4. Voice and audio messages play in the page (1.4) ---------------------------
// A small Ogg/Opus voice message (made here: Ogg pages of Opus silence) plays in the
// page's one <audio> element from a Blob URL: readied inside the key that starts it,
// its position advances, Space pauses and resumes, the arrows seek, a click on the
// bottom bar's playback item pauses it, at its end the app resets and the Blob URL is
// revoked, and the lock screen names no one. What the app shows of it: the message's
// mark in the timeline (`▶` idle, `■ 0:03 / 0:12` playing, `paused`) and the monitor
// bar's playback item (`▶ voice 0:03 / 0:12`, `‖ voice …`, gone once it ended); the bar
// has no key hints and says nothing of a sync that is fine (web4-bars). A browser that
// says it cannot play Ogg/Opus (a faked canPlayType) gets the toast and no fetch.

export async function playback() {
  const homeserver = new URL(sessionUrl).origin;
  const oggCrcTable = new Uint32Array(256);
  for (let i = 0; i < 256; i++) {
    let r = i << 24;
    for (let k = 0; k < 8; k++) r = (r & 0x80000000) ? ((r << 1) ^ 0x04c11db7) : (r << 1);
    oggCrcTable[i] = r >>> 0;
  }
  const oggCrc = (buf) => {
    let crc = 0;
    for (const b of buf) crc = ((crc << 8) ^ oggCrcTable[((crc >>> 24) ^ b) & 0xff]) >>> 0;
    return crc >>> 0;
  };
  // One Ogg page of `packets` (flags: 2 first page, 4 last page).
  const oggPage = (packets, granule, seq, flags) => {
    const lacing = [];
    for (const p of packets) {
      let n = p.length;
      while (n >= 255) { lacing.push(255); n -= 255; }
      lacing.push(n);
    }
    const header = Buffer.alloc(27 + lacing.length);
    header.write("OggS", 0, "ascii");
    header[5] = flags;
    header.writeBigUInt64LE(BigInt(granule), 6);
    header.writeUInt32LE(0x6d725261, 14);
    header.writeUInt32LE(seq, 18);
    header[26] = lacing.length;
    lacing.forEach((l, i) => { header[27 + i] = l; });
    const page = Buffer.concat([header, ...packets]);
    page.writeUInt32LE(oggCrc(page), 22);
    return page;
  };
  // `seconds` of Opus silence (20 ms CELT frames), mono, 48 kHz, as Element records.
  const makeOpus = (seconds) => {
    const head = Buffer.alloc(19);
    head.write("OpusHead", 0, "ascii");
    head[8] = 1; head[9] = 1;
    head.writeUInt16LE(312, 10);
    head.writeUInt32LE(48000, 12);
    const vendor = Buffer.from("matrix-rat smoke", "ascii");
    const tags = Buffer.alloc(16 + vendor.length);
    tags.write("OpusTags", 0, "ascii");
    tags.writeUInt32LE(vendor.length, 8);
    vendor.copy(tags, 12);
    const pages = [oggPage([head], 0, 0, 2), oggPage([tags], 0, 1, 0)];
    const frames = seconds * 50;
    const silence = Buffer.from([0xf8, 0xff, 0xfe]);
    let done = 0;
    let seq = 2;
    while (done < frames) {
      const n = Math.min(50, frames - done);
      done += n;
      pages.push(oggPage(Array.from({ length: n }, () => silence), done * 960, seq++, done === frames ? 4 : 0));
    }
    return Buffer.concat(pages);
  };
  const b64url = (buf) => buf.toString("base64").replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
  const b64std = (buf) => buf.toString("base64").replace(/=+$/, "");
  const cs = async (method, path, token, body, contentType = "application/json") => {
    const headers = {};
    if (token) headers.Authorization = `Bearer ${token}`;
    if (body !== undefined) headers["Content-Type"] = contentType;
    const res = await fetch(`${homeserver}${path}`, {
      method,
      headers,
      body: body === undefined ? undefined : (Buffer.isBuffer(body) ? body : JSON.stringify(body)),
    });
    const json = await res.json().catch(() => null);
    return { ok: res.ok, status: res.status, json };
  };
  // What the page's sound does, seen from the page: every play() (the Blob's type, and
  // whether the user's gesture was active), the object URLs made and revoked, and the
  // element's ends. Kept in the page; only counts and kinds are printed.
  const AUDIO_WATCH = `(() => {
    const log = window.__mrAudio = { plays: [], created: [], revoked: [], ended: 0, element: null };
    const create = URL.createObjectURL;
    URL.createObjectURL = function (object) {
      const url = create.call(URL, object);
      log.created.push({ url, type: (object && object.type) || "" });
      return url;
    };
    const revoke = URL.revokeObjectURL;
    URL.revokeObjectURL = function (url) {
      log.revoked.push(url);
      return revoke.call(URL, url);
    };
    const play = HTMLMediaElement.prototype.play;
    HTMLMediaElement.prototype.play = function () {
      if (log.element !== this) {
        log.element = this;
        this.addEventListener("ended", () => { log.ended += 1; });
      }
      const made = log.created.find((c) => c.url === this.src);
      log.plays.push({ type: made ? made.type : (this.src ? "other" : "none"),
        active: navigator.userActivation ? navigator.userActivation.isActive : null });
      return play.call(this);
    };
  })();`;
  const NO_OGG = `(() => {
    const ask = HTMLMediaElement.prototype.canPlayType;
    HTMLMediaElement.prototype.canPlayType = function (type) {
      return /ogg/i.test(type) ? "" : ask.call(this, type);
    };
  })();`;
  const audioState = (page) => page.eval(`(() => {
    const log = window.__mrAudio;
    const el = log && log.element;
    const ms = navigator.mediaSession;
    const sound = log ? log.created.filter((c) => c.type === "audio/ogg") : [];
    return {
      plays: log ? log.plays : [],
      ended: log ? log.ended : 0,
      oggMade: sound.length,
      oggRevoked: sound.filter((c) => log.revoked.includes(c.url)).length,
      hasEl: !!el,
      src: !!el && el.hasAttribute("src"),
      blobSrc: !!el && String(el.src).startsWith("blob:"),
      inDocument: !!el && el.isConnected,
      t: el ? el.currentTime : -1,
      duration: el ? el.duration : -1,
      paused: el ? el.paused : true,
      rate: el ? el.playbackRate : null,
      preservesPitch: el ? el.preservesPitch : null,
      title: ms && ms.metadata ? ms.metadata.title : null,
      artist: ms && ms.metadata ? ms.metadata.artist : null,
      album: ms && ms.metadata ? ms.metadata.album : null,
      playback: ms ? ms.playbackState : null,
    };
  })()`);
  const waitAudio = async (page, predicate, timeout = 10000) => {
    const end = Date.now() + timeout;
    let state = null;
    while (Date.now() < end) {
      state = await audioState(page).catch(() => null);
      if (state && predicate(state)) return state;
      await sleep(100);
    }
    return state;
  };
  const statusLine = async (page) => {
    const lines = (await page.text()).split("\n");
    return lines[lines.length - 1] || "";
  };
  // The voice message's row in the timeline (not the top bar, not the bottom bar):
  // `▶` before its name while idle, `■ 0:03 / 0:12` (and `paused`) while it plays (the
  // length as the element reports it).
  const voiceRow = async (page) => {
    const lines = (await page.text()).split("\n").slice(1, -1);
    const playing = lines.find((l) => /■ \d+:\d\d( \/ \d+:\d\d)?/.test(l));
    if (playing) return { playing: true, paused: playing.includes("paused"), idle: false };
    const idle = lines.some((l) => l.includes("Voice message") && /▶\s/.test(l));
    return { playing: false, paused: false, idle };
  };
  // The monitor bar's playback item, if it shows one.
  const barItem = (line) => {
    const m = line.match(/([▶‖]) voice (\d+:\d\d)/);
    return m ? { icon: m[1], at: m[2] } : null;
  };

  let bobAuth = null;
  let roomId = null;
  const playPage = await Page.open("playback", null, 1280, 800, "dark");
  try {
    await playPage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: AUDIO_WATCH });
    noted.secret("password", "bobpass");
    bobAuth = (await cs("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user: "bob" },
      password: "bobpass",
      initial_device_display_name: "smoke playback setup",
    })).json;
    const bobToken = bobAuth?.access_token;
    noted.answered(bobAuth);
    const opus = makeOpus(12);
    const created = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Playback Room",
      preset: "private_chat",
    });
    roomId = created.json?.room_id;
    if (roomId) noted.named("room", roomId);
    // The voice message, encrypted as a file (AES-256-CTR), as Element sends one.
    const keyBytes = randomBytes(32);
    const ivBytes = Buffer.concat([randomBytes(8), Buffer.alloc(8)]);
    const cipher = createCipheriv("aes-256-ctr", keyBytes, ivBytes);
    const ciphertext = Buffer.concat([cipher.update(opus), cipher.final()]);
    const upload = await cs("POST", "/_matrix/media/v3/upload?filename=voice.ogg", bobToken, ciphertext,
      "application/octet-stream");
    const mxc = upload.json?.content_uri;
    // The media ID is in the address the page downloads it from: kept off the console only.
    if (mxc) noted.named("medium", mxc.replace(/^mxc:\/\/[^/]+\//, ""));
    noted.secret("key", b64url(keyBytes));
    const sent = roomId && mxc ? await cs("PUT",
      `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/send/m.room.message/play-voice`, bobToken, {
        msgtype: "m.audio",
        body: "Voice message",
        file: {
          url: mxc,
          key: { kty: "oct", key_ops: ["encrypt", "decrypt"], alg: "A256CTR", k: b64url(keyBytes), ext: true },
          iv: b64std(ivBytes),
          hashes: { sha256: b64std(createHash("sha256").update(ciphertext).digest()) },
          v: "v2",
        },
        info: { mimetype: "audio/ogg", size: opus.length, duration: 12000 },
        "org.matrix.msc1767.audio": { duration: 12000, waveform: [100, 400, 800, 1000, 600, 300, 900, 200] },
        "org.matrix.msc3245.voice": {},
      }) : { ok: false };
    ok("playback: the test room has an encrypted Ogg/Opus voice message", !!sent.ok, `${opus.length} B`);

    const logIn = async () => {
      await playPage.waitText("Log in to Matrix", 60000);
      await playPage.clearField();
      await playPage.type(homeserver);
      await playPage.key("Tab", "Tab", 9);
      await playPage.type("bob");
      await playPage.key("Tab", "Tab", 9);
      await playPage.type("bobpass");
      await playPage.key("Enter", "Enter", 13);
      // The bar says nothing of a sync that is fine (web4-bars): the rooms are there and
      // no connection trouble is shown.
      // What bob's account puts over everything by itself (OFFERS) goes away first,
      // or it takes the room filter's keys.
      return (await playPage.waitFor((t) => isSyncedScreen(t), "synced session for playback", 60000)) &&
        (await afterLogin(playPage, "bob"));
    };
    const openRoom = async () => {
      await playPage.key("k", "KeyK", 75, 2);
      await playPage.type("playback");
      await playPage.waitFor(
        (t) => t.split("\n").slice(3).some((l) => l.slice(0, 24).toLowerCase().includes("playback")),
        "filtered playback room",
        15000,
      );
      await playPage.key("Enter", "Enter", 13);
      const opened = await playPage.waitFor((t) => t.split("\n")[0].includes("#Playback Room"), "opened playback room", 15000);
      await playPage.waitText("Voice message", 15000);
      // The timeline, its newest message: the voice message.
      await playPage.key("2", "Digit2", 50, 1);
      await sleep(150);
      await playPage.key("ArrowUp", "ArrowUp", 38);
      await sleep(150);
      return opened;
    };
    await playPage.navigate(sessionUrl);
    const synced = await logIn();
    const sess = await playPage.eval(`(() => {
      let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
      return { r, p: localStorage.getItem('mr.passphrase') };
    })()`);
    if (sess?.r) {
      noted.kept(sess.r);
    }
    if (sess?.p) noted.secret("passphrase", sess.p);
    const opened = synced && (await openRoom());
    const idleRow = await voiceRow(playPage);
    const idleBar = await statusLine(playPage);
    ok("playback: the voice message is offered to play in the browser (its ▶ mark, no playback item in the bar)",
      opened && idleRow.idle && !barItem(idleBar) && !idleBar.includes("voice"),
      `opened=${opened} idle=${idleRow.idle} bar=${idleBar.trim()}`);

    // x: readied inside the key, then the bytes play from a Blob URL.
    await playPage.key("x", "KeyX", 88);
    let st = await waitAudio(playPage, (s) => s.plays.some((p) => p.type === "audio/ogg") && s.t > 0.3 && !s.paused, 15000);
    const first = st?.plays?.[0];
    ok("playback: x readies the page's audio element inside the key (play() with user activation) and plays the Ogg/Opus from a Blob URL",
      !!first && first.type === "audio/wav" && first.active === true && !!st?.blobSrc && st?.oggMade === 1 && !st?.inDocument,
      `first=${first?.type}/${first?.active} plays=${st?.plays?.map((p) => p.type).join(",")} blob=${st?.blobSrc} t=${st?.t?.toFixed(2)}`);
    const t1 = st?.t ?? 0;
    await sleep(900);
    st = await audioState(playPage);
    const length = st.duration;
    ok("playback: its position advances and its length is known (12 s)",
      st.t > t1 + 0.5 && Math.abs(length - 12) < 0.5,
      `t ${t1.toFixed(2)} -> ${st.t.toFixed(2)}, duration ${Number(length).toFixed(2)}`);
    const playingRow = await voiceRow(playPage);
    const playingLine = await statusLine(playPage);
    const playingItem = barItem(playingLine);
    ok("playback: while it plays the timeline shows '■ 0:0x / 0:12' and the bar '▶ voice 0:0x / 0:12' (no key hints)",
      playingRow.playing && !playingRow.paused && playingItem?.icon === "▶"
        && !/x stop|Space pause|seek/.test(playingLine),
      `row=${JSON.stringify(playingRow)} bar=${playingLine.trim()}`);
    ok("playback: the lock screen (Media Session) says only 'Voice message' by 'matrix-rat'",
      st.title === "Voice message" && st.artist === "matrix-rat" && !st.album && st.playback === "playing",
      `title=${st.title} artist=${st.artist} state=${st.playback}`);

    // Space pauses and resumes.
    await playPage.key(" ", "Space", 32);
    st = await waitAudio(playPage, (s) => s.paused, 5000);
    const pausedAt = st?.t ?? -1;
    await sleep(600);
    const still = await audioState(playPage);
    const pausedLine = await statusLine(playPage);
    const pausedRow = await voiceRow(playPage);
    await playPage.key(" ", "Space", 32);
    const resumed = await waitAudio(playPage, (s) => !s.paused && s.t > pausedAt + 0.2, 5000);
    ok("playback: Space pauses (the position stays; 'paused' in the timeline, '‖ voice' in the bar) and resumes",
      !!st?.paused && Math.abs(still.t - pausedAt) < 0.05 && pausedRow.paused && barItem(pausedLine)?.icon === "‖"
        && !resumed?.paused,
      `paused at ${pausedAt.toFixed(2)}, ${still.t.toFixed(2)} after 600 ms, row=${JSON.stringify(pausedRow)} bar=${pausedLine.trim()} resumed=${!resumed?.paused}`);

    // The arrows seek by 5 s.
    const before = (await audioState(playPage)).t;
    await playPage.key("ArrowRight", "ArrowRight", 39);
    const forward = await waitAudio(playPage, (s) => s.t >= before + 4.5, 5000);
    await playPage.key("ArrowLeft", "ArrowLeft", 37);
    const back = await waitAudio(playPage, (s) => s.t < (forward?.t ?? 0) - 4, 5000);
    ok("playback: Right seeks forward and Left back by 5 s",
      (forward?.t ?? 0) >= before + 4.5 && (back?.t ?? 99) < (forward?.t ?? 0) - 4,
      `${before.toFixed(2)} -> ${forward?.t?.toFixed(2)} -> ${back?.t?.toFixed(2)}`);

    // Playback speed: X and clicking the speed pill on the bar step 1x -> 1.25x -> 1.5x
    // live on the <audio> element (pitch kept) and persist across plays.
    ok("playback: initial playbackRate is 1 with preservesPitch enabled and '1×' on the bar",
      st.rate === 1 && st.preservesPitch === true && playingLine.includes("1×"),
      `rate=${st.rate} pitch=${st.preservesPitch} bar=${playingLine.trim()}`);
    await playPage.key("X", "KeyX", 88, 8);
    const rate125 = await waitAudio(playPage, (s) => s.rate === 1.25, 5000);
    const bar125 = await playPage.waitFor((t) => (t.split("\n").at(-1) ?? "").includes("1.25×"),
      "1.25x on the bar", 5000);
    const pill125 = await playPage.findInRow("1.25×", -1);
    if (pill125) await playPage.click(pill125[0], pill125[1]);
    const rate15 = await waitAudio(playPage, (s) => s.rate === 1.5, 5000);
    const bar15 = await playPage.waitFor((t) => (t.split("\n").at(-1) ?? "").includes("1.5×"),
      "1.5x on the bar", 5000);
    ok("playback: X and clicking the bottom bar's speed pill change playbackRate live (1.25x -> 1.5x) keeping preservesPitch",
      rate125?.rate === 1.25 && rate125?.preservesPitch === true && bar125
        && !!pill125 && rate15?.rate === 1.5 && rate15?.preservesPitch === true && bar15,
      `1.25=${rate125?.rate}/${bar125} pill=${JSON.stringify(pill125)} 1.5=${rate15?.rate}/${rate15?.preservesPitch}/${bar15}`);

    // To its end: the app resets, the Blob URL is revoked, the lock screen is cleared.
    await playPage.key("ArrowRight", "ArrowRight", 39);
    await playPage.key("ArrowRight", "ArrowRight", 39);
    const endState = await waitAudio(playPage, (s) => s.ended >= 1 && !s.src, 12000);
    await sleep(300);
    const endLine = await statusLine(playPage);
    const endRow = await voiceRow(playPage);
    ok("playback: at its end the app resets (the ▶ mark again, no playback item in the bar), the element lets its source go and the Blob URL is revoked",
      endState?.ended >= 1 && !endState?.src && endState?.oggRevoked === 1 && endRow.idle && !barItem(endLine),
      `ended=${endState?.ended} src=${endState?.src} revoked=${endState?.oggRevoked}/${endState?.oggMade} row=${JSON.stringify(endRow)} bar=${endLine.trim()}`);
    const cleared = await audioState(playPage);
    ok("playback: the lock screen is cleared once it ended", cleared.title === null && cleared.playback === "none",
      `title=${cleared.title} state=${cleared.playback}`);

    // Reload the page to verify audio_speed persisted in mr.config across reloads, then
    // press x (a fresh Blob on the reloaded page) — remembered speed (1.5x) still applies;
    // X cycles 1.5x -> 2x -> 1x live; a click on the bar's playback item pauses it in the
    // page (App::click_status_playback -> OsRequest::AudioControl); x again stops it.
    await playPage.navigate(sessionUrl);
    const speedReloaded = await playPage.waitFor((t) => isSyncedScreen(t), "reloaded session for playback speed", 30000) &&
      (await afterStart(playPage, "bob"));
    const speedReopened = speedReloaded && (await openRoom());
    const storedCfg = await playPage.eval(`localStorage.getItem('mr.config') || ''`);
    await playPage.key("x", "KeyX", 88);
    st = await waitAudio(playPage, (s) => s.oggMade === 1 && s.t > 0.2 && !s.paused, 15000);
    const reloadedBar = await statusLine(playPage);
    ok("playback: audio_speed (1.5x) persists in mr.config across reload and applies on next play with preservesPitch",
      speedReopened && storedCfg.includes('audio_speed = "1.5x"')
        && st?.rate === 1.5 && st?.preservesPitch === true && reloadedBar.includes("1.5×"),
      `reopened=${speedReopened} cfg=${storedCfg.includes('audio_speed = "1.5x"')} rate=${st?.rate} pitch=${st?.preservesPitch} bar=${reloadedBar.trim()}`);
    await playPage.key("X", "KeyX", 88, 8);
    const rate2 = await waitAudio(playPage, (s) => s.rate === 2, 5000);
    await playPage.key("X", "KeyX", 88, 8);
    const rate1 = await waitAudio(playPage, (s) => s.rate === 1, 5000);
    ok("playback: X cycles 1.5x -> 2x -> 1x live",
      rate2?.rate === 2 && rate1?.rate === 1 && rate1?.preservesPitch === true,
      `2x=${rate2?.rate} 1x=${rate1?.rate} pitch=${rate1?.preservesPitch}`);
    await playPage.waitFor((t) => barItem(t.split("\n").at(-1) ?? "")?.icon === "▶", "the bar's playback item", 5000);
    const itemPt = await playPage.findInRow("▶ voice", -1);
    if (itemPt) await playPage.click(itemPt[0], itemPt[1]);
    const clickPaused = await waitAudio(playPage, (s) => s.paused && !!s.src, 5000);
    const clickAt = clickPaused?.t ?? -1;
    await sleep(500);
    const clickStill = await audioState(playPage);
    const clickBarShown = await playPage.waitFor((t) => barItem(t.split("\n").at(-1) ?? "")?.icon === "‖",
      "the bar's paused item", 5000);
    const clickRow = await voiceRow(playPage);
    ok("playback: a click on the bottom bar's '▶ voice' item pauses it in the page (the position stays, '‖ voice', 'paused')",
      !!itemPt && !!clickPaused?.paused && Math.abs(clickStill.t - clickAt) < 0.05 && clickBarShown && clickRow.paused,
      `at=${JSON.stringify(itemPt)} paused=${clickPaused?.paused} t ${clickAt.toFixed(2)} -> ${clickStill.t.toFixed(2)} row=${JSON.stringify(clickRow)}`);
    await playPage.key("x", "KeyX", 88);
    const stopped = await waitAudio(playPage, (s) => s.paused && !s.src && s.oggRevoked === 1, 5000);
    await sleep(300);
    const stoppedLine = await statusLine(playPage);
    const stoppedRow = await voiceRow(playPage);
    ok("playback: x again plays it again, and x stops it (source let go, Blob URL revoked, the ▶ mark again, no bar item)",
      st?.oggMade === 1 && !!stopped?.paused && !stopped?.src && stopped?.oggRevoked === 1
        && stoppedRow.idle && !barItem(stoppedLine),
      `made=${st?.oggMade} revoked=${stopped?.oggRevoked} src=${stopped?.src} row=${JSON.stringify(stoppedRow)} bar=${stoppedLine.trim()}`);

    // A browser that cannot play Ogg/Opus (an iPhone before iOS 18.4): told so, nothing fetched.
    await playPage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: NO_OGG });
    await playPage.navigate(sessionUrl);
    const resynced = await playPage.waitFor((t) => isSyncedScreen(t), "reloaded session for playback", 30000) &&
      (await afterStart(playPage, "bob"));
    const reopened = resynced && (await openRoom());
    await playPage.key("x", "KeyX", 88);
    const toast = await playPage.waitText("This browser can't play Ogg/Opus; use Download original", 5000);
    await sleep(800);
    const refused = await audioState(playPage);
    ok("playback: where canPlayType says no to Ogg/Opus, x says why and fetches nothing (no Blob, no play())",
      reopened && toast && refused.oggMade === 0 && refused.plays.length === 0,
      `toast=${toast} blobs=${refused.oggMade} plays=${refused.plays.length}`);
  } finally {
    const bobToken = bobAuth?.access_token;
    if (bobToken) {
      if (roomId) {
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, bobToken, {}).catch(() => {});
      }
      await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
    }
    await playPage.close().catch(() => {});
  }
}

// --- 5a-7. Browser voice message recording (Task 236) --------------------------------
// Behind the browser-only "Record voice messages" switch (off by default). Requires
// headless Chromium launched with --use-fake-device-for-media-stream and
// --use-fake-ui-for-media-stream. Checks:
//  1. Default OFF: no mic glyph, no Help / palette entry, Alt-M is a no-op, 0 getUserMedia calls.
//  2. Unsupported browser (no MediaRecorder): setting says "not available", stays off, 0 getUserMedia.
//  3. Toggle ON: setting persists, mic glyph shown, still 0 getUserMedia until first recording.
//  4. Permission denied (NotAllowedError): clear message pointing to browser settings.
//  5. Discard (Esc): cancels recording cleanly, stops every MediaStreamTrack ("ended").
//  6. Record ~2.5 s -> stop (tracks "ended") -> listen preview (audio/ogg Blob, NO Media Session!)
//     -> send -> verify m.audio + org.matrix.msc3245.voice + audio/ogg starting with OggS / OpusHead
//     + duration + MSC3246 waveform -> play sent voice message via existing playback (`x`).
//  7. Room change while recording: stops every MediaStreamTrack ("ended").
//  8. Phone key bar (390x844, coarse pointer): "Rec" absent when OFF, shown when ON, tap to record/stop.

export async function voice() {
  const homeserver = new URL(sessionUrl).origin;
  const cs = async (method, path, token, body, contentType = "application/json") => {
    const headers = {};
    if (token) headers.Authorization = `Bearer ${token}`;
    if (body !== undefined) headers["Content-Type"] = contentType;
    const res = await fetch(`${homeserver}${path}`, {
      method,
      headers,
      body: body === undefined ? undefined : (Buffer.isBuffer(body) ? body : JSON.stringify(body)),
    });
    const json = await res.json().catch(() => null);
    return { ok: res.ok, status: res.status, json };
  };
  const VOICE_WATCH = `(() => {
    const log = window.__mrVoice = {
      gumCalls: 0,
      gumConstraints: [],
      mrOptions: [],
      denyNext: false,
      holdGum: false,
      heldGum: [],
      holdNextArrayBuffer: false,
      heldArrayBuffers: [],
      suppressNextOnstop: false,
      recorders: [],
      tracks: [],
      stopCalls: 0,
      markStopKey: null,
      created: [],
      revoked: [],
      plays: [],
      element: null,
    };
    if (navigator.mediaDevices && navigator.mediaDevices.getUserMedia) {
      const origGum = navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);
      navigator.mediaDevices.getUserMedia = async function (constraints) {
        log.gumCalls += 1;
        const audio = constraints && constraints.audio;
        log.gumConstraints.push({
          audioType: typeof audio,
          audio: audio && typeof audio === "object"
            ? {
                echoCancellation: audio.echoCancellation,
                noiseSuppression: audio.noiseSuppression,
                autoGainControl: audio.autoGainControl,
              }
            : audio,
          hasVideo: !!(constraints && constraints.video),
        });
        if (log.denyNext) {
          log.denyNext = false;
          throw new DOMException("Permission denied", "NotAllowedError");
        }
        if (log.holdGum) {
          log.holdGum = false;
          await new Promise((resolve) => { log.heldGum.push(resolve); });
        }
        const stream = await origGum(constraints);
        for (const track of stream.getTracks()) {
          log.tracks.push(track);
          const origStop = track.stop.bind(track);
          track.stop = function () {
            log.stopCalls += 1;
            if (log.markStopKey) {
              try { sessionStorage.setItem(log.markStopKey, String(log.stopCalls)); } catch (_) {}
            }
            return origStop();
          };
        }
        return stream;
      };
    }
    if (typeof window.MediaRecorder === "function") {
      const OrigMR = window.MediaRecorder;
      const WrappedMR = function (stream, opts) {
        log.mrOptions.push(
          opts
            ? { mimeType: opts.mimeType, audioBitsPerSecond: opts.audioBitsPerSecond }
            : null,
        );
        const rec = opts !== undefined ? new OrigMR(stream, opts) : new OrigMR(stream);
        const entry = { rec, suppressOnstop: false, origOnstop: null };
        log.recorders.push(entry);
        const origStop = rec.stop.bind(rec);
        rec.stop = function () {
          if (log.suppressNextOnstop) {
            log.suppressNextOnstop = false;
            entry.suppressOnstop = true;
            // Suppress only onstop so the 2 s failsafe salvages the collected 1 s chunks.
            rec.onstop = null;
          }
          return origStop();
        };
        return rec;
      };
      WrappedMR.prototype = OrigMR.prototype;
      WrappedMR.isTypeSupported = (t) => OrigMR.isTypeSupported(t);
      window.MediaRecorder = WrappedMR;
    }
    if (typeof Blob === "function" && typeof Blob.prototype.arrayBuffer === "function") {
      const origArrayBuffer = Blob.prototype.arrayBuffer;
      Blob.prototype.arrayBuffer = function () {
        if (log.holdNextArrayBuffer) {
          log.holdNextArrayBuffer = false;
          return new Promise((resolve) => {
            log.heldArrayBuffers.push(() => resolve(origArrayBuffer.call(this)));
          });
        }
        return origArrayBuffer.call(this);
      };
    }
    const create = URL.createObjectURL;
    URL.createObjectURL = function (object) {
      const url = create.call(URL, object);
      log.created.push({ url, type: (object && object.type) || "" });
      return url;
    };
    const revoke = URL.revokeObjectURL;
    URL.revokeObjectURL = function (url) {
      log.revoked.push(url);
      return revoke.call(URL, url);
    };
    const play = HTMLMediaElement.prototype.play;
    HTMLMediaElement.prototype.play = function () {
      if (this.tagName === "AUDIO") {
        log.element = this;
        const made = log.created.find((c) => c.url === this.src);
        log.plays.push({ type: made ? made.type : (this.src ? "other" : "none") });
      }
      return play.call(this);
    };
  })();`;
  const voiceState = (page) => page.eval(`(() => {
    const log = window.__mrVoice || {
      gumCalls: 0, gumConstraints: [], mrOptions: [], tracks: [], stopCalls: 0, created: [], revoked: [], plays: [], element: null,
    };
    const el = log.element;
    const ms = navigator.mediaSession;
    const ogg = log.created.filter((c) => c.type === "audio/ogg");
    const states = log.tracks.map((t) => t.readyState);
    return {
      gumCalls: log.gumCalls,
      gumConstraints: log.gumConstraints,
      mrOptions: log.mrOptions,
      trackCount: log.tracks.length,
      trackStates: states,
      allEnded: states.every((s) => s === "ended"),
      stopCalls: log.stopCalls,
      oggMade: ogg.length,
      oggRevoked: ogg.filter((c) => log.revoked.includes(c.url)).length,
      plays: log.plays,
      paused: el ? el.paused : true,
      hasSrc: !!el && el.hasAttribute("src"),
      t: el ? el.currentTime : -1,
      duration: el ? el.duration : -1,
      msTitle: ms && ms.metadata ? ms.metadata.title : null,
      msArtist: ms && ms.metadata ? ms.metadata.artist : null,
      msState: ms ? ms.playbackState : null,
    };
  })()`);
  const waitVoice = async (page, pred, timeout = 12000) => {
    const end = Date.now() + timeout;
    let s = null;
    while (Date.now() < end) {
      s = await voiceState(page).catch(() => null);
      if (s && pred(s)) return s;
      await sleep(100);
    }
    return s;
  };
  const openVoiceSettingRow = async (page) => {
    await page.key("F2", "F2", 113);
    await page.waitText("Settings", 8000);
    for (let i = 0; i < 45; i++) {
      const txt = await page.text();
      if (txt.includes("› Record voice messages")) {
        const line = txt.split("\n").find((l) => l.includes("Record voice messages")) || "";
        return { found: true, line };
      }
      await page.key("ArrowDown", "ArrowDown", 40);
      await sleep(30);
    }
    return { found: false, line: "" };
  };

  noted.named("name", "Voice Record Room");
  let bobAuth = null;
  let roomId = null;
  const deskPage = await Page.open("voice-desktop", null, 1280, 800, "dark");
  const unsupPage = await Page.open("voice-unsupported", null, 1280, 800, "dark");
  const phonePage = await Page.open("voice-phone", null, 390, 844, "dark");
  try {
    noted.secret("password", "bobpass");
    bobAuth = (await cs("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user: "bob" },
      password: "bobpass",
      initial_device_display_name: "smoke voice setup",
    })).json;
    const bobToken = bobAuth?.access_token;
    noted.answered(bobAuth);
    const created = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Voice Record Room",
      preset: "private_chat",
    });
    roomId = created.json?.room_id;
    if (roomId) noted.named("room", roomId);

    // 2. Unsupported browser (MediaRecorder removed before load): switch says "not available", stays off, 0 getUserMedia.
    await unsupPage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: VOICE_WATCH });
    await unsupPage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: "delete window.MediaRecorder;" });
    await unsupPage.navigate(demoUrl);
    await unsupPage.waitText("Rooms", 30000);
    const unsupRow = await openVoiceSettingRow(unsupPage);
    let unsupToast = false;
    let unsupAfter = "";
    if (unsupRow.found) {
      await unsupPage.key("Enter", "Enter", 13);
      unsupToast = await unsupPage.waitText("MediaRecorder", 4000);
      unsupAfter = (await unsupPage.text()).split("\n").find((l) => l.includes("Record voice messages")) || "";
    }
    const unsupSt = await voiceState(unsupPage);
    ok("voice: unsupported browser (no MediaRecorder) shows 'not available', explains why, stays off, 0 getUserMedia",
      unsupRow.found && unsupRow.line.includes("not available") &&
        unsupToast && unsupAfter.includes("not available") && unsupSt.gumCalls === 0,
      JSON.stringify({ row: unsupRow.line.trim(), toast: unsupToast, after: unsupAfter.trim(), gum: unsupSt.gumCalls }));
    await unsupPage.close().catch(() => {});

    // 1. Desktop session: default OFF -> hidden in composer, Help, palette; Alt-M is a no-op; 0 getUserMedia.
    await deskPage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: VOICE_WATCH });
    await deskPage.navigate(sessionUrl);
    await deskPage.waitText("Log in to Matrix", 60000);
    await deskPage.clearField();
    await deskPage.type(homeserver);
    await deskPage.key("Tab", "Tab", 9);
    await deskPage.type("bob");
    await deskPage.key("Tab", "Tab", 9);
    await deskPage.type("bobpass");
    await deskPage.key("Enter", "Enter", 13);
    // What bob's account puts over everything by itself (OFFERS) goes away first,
    // or it takes the room filter's keys.
    const synced = await deskPage.waitFor((t) => isSyncedScreen(t), "synced session for voice", 60000) &&
      (await afterLogin(deskPage, "bob"));
    const sess = await deskPage.eval(`(() => {
      let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
      return { r, p: localStorage.getItem('mr.passphrase') };
    })()`);
    if (sess?.r) {
      noted.kept(sess.r);
    }
    if (sess?.p) noted.secret("passphrase", sess.p);

    await deskPage.key("k", "KeyK", 75, 2);
    await deskPage.type("voice record");
    await deskPage.waitFor(
      (t) => t.split("\n").slice(3).some((l) => l.slice(0, 24).toLowerCase().includes("voice record")),
      "filtered voice record room",
      15000,
    );
    await deskPage.key("Enter", "Enter", 13);
    const opened = synced && (await deskPage.waitFor(
      (t) => t.split("\n")[0].includes("#Voice Record Room"),
      "opened voice record room",
      15000,
    ));

    const offText = await deskPage.text();
    const noMicOff = !offText.includes("🎤");
    // Help (F1) has no "Record a voice message".
    await deskPage.key("F1", "F1", 112);
    await deskPage.waitText("Keys", 5000);
    const helpOff = !(await deskPage.text()).includes("Record a voice message");
    await deskPage.key("Escape", "Escape", 27);
    await sleep(100);
    // Command palette (Ctrl-P) has no "Record a voice message".
    await deskPage.key("p", "KeyP", 80, 2);
    await deskPage.waitText("Command palette", 5000);
    await deskPage.type("record a voice");
    await sleep(120);
    const paletteOff = !(await deskPage.text()).includes("Record a voice message");
    await deskPage.key("Escape", "Escape", 27);
    await sleep(100);
    // Alt-M does nothing when OFF.
    await deskPage.key("m", "KeyM", 77, 1);
    await sleep(250);
    const offSt = await voiceState(deskPage);
    ok("voice: default OFF hides mic button, Help and palette entries; Alt-M is a no-op with 0 getUserMedia calls",
      opened && noMicOff && helpOff && paletteOff && offSt.gumCalls === 0 && !(await deskPage.text()).includes("starting…"),
      JSON.stringify({ opened, noMicOff, helpOff, paletteOff, gum: offSt.gumCalls }));

    // 3. Toggle "Record voice messages" ON: setting updates, mic glyph appears, STILL 0 getUserMedia.
    const rowOff = await openVoiceSettingRow(deskPage);
    let rowOnLine = "";
    if (rowOff.found) {
      await deskPage.key("Enter", "Enter", 13);
      await deskPage.waitFor(
        (t) => (t.split("\n").find((l) => l.includes("Record voice messages")) || "").includes("on"),
        "record voice toggled on",
        4000,
      );
      rowOnLine = (await deskPage.text()).split("\n").find((l) => l.includes("Record voice messages")) || "";
    }
    await deskPage.key("Escape", "Escape", 27);
    await sleep(120);
    const onSt = await voiceState(deskPage);
    const onText = await deskPage.text();
    ok("voice: toggling setting ON shows composer mic glyph without calling getUserMedia yet",
      rowOff.found && rowOff.line.includes("off") && rowOnLine.includes("on") &&
        onSt.gumCalls === 0 && onText.includes("🎤"),
      JSON.stringify({ before: rowOff.line.trim(), after: rowOnLine.trim(), gum: onSt.gumCalls, hasMic: onText.includes("🎤") }));

    // 4. Denied microphone permission shows clear recovery instructions pointing to browser settings.
    await deskPage.eval(`window.__mrVoice.denyNext = true;`);
    await deskPage.key("m", "KeyM", 77, 1);
    const deniedToast = await deskPage.waitFor(
      (t) => t.includes("Microphone access was denied") && t.includes("browser settings"),
      "microphone denied toast",
      5000,
    );
    const deniedSt = await voiceState(deskPage);
    ok("voice: denied microphone shows clear instructions on allowing permission in browser settings",
      deniedToast && deniedSt.gumCalls === 1 && deniedSt.trackCount === 0,
      JSON.stringify({ deniedToast, gum: deniedSt.gumCalls, tracks: deniedSt.trackCount }));

    // 5. Discard with Esc cancels cleanly and stops all MediaStreamTracks ("ended").
    await deskPage.key("m", "KeyM", 77, 1);
    const recStarted1 = await deskPage.waitFor((t) => /● 0:0\d/.test(t), "running recording timer (discard)", 10000);
    await deskPage.key("Escape", "Escape", 27);
    const recCleared1 = await deskPage.waitFor((t) => !/● 0:0\d/.test(t) && !t.includes("starting…"), "recording discarded", 5000);
    const afterDiscard = await waitVoice(deskPage, (s) => s.trackCount >= 1 && s.allEnded, 5000);
    ok("voice: Esc discards active recording without chip and stops every MediaStreamTrack",
      recStarted1 && recCleared1 && !(await deskPage.text()).includes("Voice message ·") &&
        !!afterDiscard && afterDiscard.trackCount >= 1 && afterDiscard.allEnded && afterDiscard.stopCalls >= 1,
      JSON.stringify({
        started: recStarted1, cleared: recCleared1,
        tracks: afterDiscard?.trackStates, stops: afterDiscard?.stopCalls,
      }));

    // 6. Record ~2.5 s -> stop -> listen preview (NO Media Session!) -> send -> inspect Ogg/Opus -> play sent message.
    const tracksBeforeRec = (await voiceState(deskPage)).trackCount;
    await deskPage.key("m", "KeyM", 77, 1);
    const recRunning = await deskPage.waitFor((t) => /● 0:0[2-9]/.test(t), "recording reaches >= 2 s", 12000);
    await sleep(450);
    await deskPage.key("m", "KeyM", 77, 1);
    const draftChip = await deskPage.waitFor(
      (t) => t.includes("Voice message · 0:0") && t.includes("▶") && t.includes("✕"),
      "waiting voice message draft chip",
      10000,
    );
    const afterStop = await waitVoice(deskPage, (s) => s.trackCount > tracksBeforeRec && s.allEnded, 5000);
    ok("voice: recording ~2.5 s produces composer voice draft chip and stops all mic tracks",
      recRunning && draftChip && !!afterStop && afterStop.allEnded && afterStop.msTitle === null,
      JSON.stringify({
        running: recRunning, chip: draftChip, tracks: afterStop?.trackStates,
        msTitle: afterStop?.msTitle, msState: afterStop?.msState,
      }));
    // A voice message waiting to be sent is lost with the page, so loading
    // it again (or closing it) asks first; staying keeps the message.
    const leaveAsked = waitEvent(
      "Page.javascriptDialogOpening",
      (d) => d.sessionId === deskPage.sessionId && d.params.type === "beforeunload",
      8000,
    ).catch(() => null);
    deskPage.cmd("Page.reload").catch(() => {});
    const asked = await leaveAsked;
    if (asked) await deskPage.cmd("Page.handleJavaScriptDialog", { accept: false }).catch(() => {});
    const keptAfterAsking = asked
      ? await deskPage.waitFor((t) => t.includes("Voice message · 0:0"), "the voice message still waits", 5000)
      : false;
    ok("voice: a voice message waiting to be sent makes reloading the page ask first, and staying keeps it",
      !!asked && keptAfterAsking,
      JSON.stringify({ asked: !!asked, kept: keptAfterAsking }));

    const lastGum = afterStop?.gumConstraints?.at(-1) || null;
    const lastMr = afterStop?.mrOptions?.at(-1) || null;
    const rawMicOk = !!lastGum && lastGum.audioType === "object" && !lastGum.hasVideo &&
      lastGum.audio?.echoCancellation === false &&
      lastGum.audio?.noiseSuppression === false &&
      lastGum.audio?.autoGainControl === false;
    const mrBitrateOk = !!lastMr && lastMr.mimeType === "audio/webm;codecs=opus" &&
      lastMr.audioBitsPerSecond === 64000;
    ok("voice: getUserMedia disables call processing with plain false flags and MediaRecorder requests 64 kbps",
      rawMicOk && mrBitrateOk,
      JSON.stringify({ gum: lastGum, mr: lastMr }));

    // Listen to the unsent draft with Alt-L: plays audio/ogg Blob, NEVER touches Media Session.
    await deskPage.key("3", "Digit3", 51, 1); // ensure composer focus
    await sleep(80);
    await deskPage.key("l", "KeyL", 76, 1); // Alt-L -> PlayVoiceNote
    const previewPlaying = await waitVoice(
      deskPage,
      (s) => s.oggMade >= 1 && !s.paused && s.t > 0.15,
      8000,
    );
    await deskPage.key("l", "KeyL", 76, 1); // stop preview
    const previewStopped = await waitVoice(
      deskPage,
      (s) => s.paused && !s.hasSrc && s.oggRevoked === s.oggMade,
      5000,
    );
    ok("voice: previewing unsent voice draft plays audio/ogg Blob with zero Media Session metadata and revokes URL on stop",
      !!previewPlaying && previewPlaying.oggMade === 1 && !previewPlaying.paused &&
        previewPlaying.msTitle === null && previewPlaying.msArtist === null &&
        (!previewPlaying.msState || previewPlaying.msState === "none") &&
        !!previewStopped && previewStopped.oggRevoked === 1,
      JSON.stringify({
        made: previewPlaying?.oggMade, t: previewPlaying?.t?.toFixed(2),
        ms: [previewPlaying?.msTitle, previewPlaying?.msArtist, previewPlaying?.msState],
        revoked: previewStopped?.oggRevoked,
      }));

    // Send with Enter and inspect uploaded Matrix event + raw media bytes.
    await deskPage.key("Enter", "Enter", 13);
    const chipSent = await deskPage.waitGone("✕", 12000);
    let voiceEv = null;
    const endPoll = Date.now() + 20000;
    while (Date.now() < endPoll && roomId && bobToken) {
      const res = await cs(
        "GET",
        `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/messages?dir=b&limit=10`,
        bobToken,
      );
      const found = (res.json?.chunk || []).find(
        (e) => e.type === "m.room.message" && e.content?.msgtype === "m.audio",
      );
      if (found) {
        voiceEv = found;
        break;
      }
      await sleep(250);
    }
    const vContent = voiceEv?.content || {};
    const vInfo = vContent.info || {};
    const mscAudio = vContent["org.matrix.msc1767.audio"] || {};
    const hasVoiceFlag = vContent["org.matrix.msc3245.voice"] !== undefined;
    const waveform = Array.isArray(mscAudio.waveform) ? mscAudio.waveform : [];
    const waveformOk = waveform.length > 0 && waveform.every((v) => Number.isInteger(v) && v >= 0 && v <= 1024);
    const mxc = vContent.url || "";
    let oggHeaderOk = false;
    let opusHeadOk = false;
    let oggLen = 0;
    let leakedChrome = false;
    if (mxc.startsWith("mxc://") && bobToken) {
      const mxcParts = mxc.slice("mxc://".length).split("/");
      if (mxcParts.length === 2) {
        noted.named("medium", mxcParts[1]);
        const dl = await fetch(
          `${homeserver}/_matrix/client/v1/media/download/${encodeURIComponent(mxcParts[0])}/${encodeURIComponent(mxcParts[1])}`,
          { headers: { Authorization: `Bearer ${bobToken}` } },
        );
        if (dl.ok) {
          const bytes = Buffer.from(await dl.arrayBuffer());
          oggLen = bytes.length;
          oggHeaderOk = bytes.length >= 47 && bytes.subarray(0, 4).toString("ascii") === "OggS";
          opusHeadOk = bytes.length >= 36 && bytes.subarray(28, 36).toString("ascii") === "OpusHead";
          leakedChrome = bytes.includes(Buffer.from("Chrome"));
        }
      }
    }
    ok("voice: sent Matrix event is m.audio voice message (audio/ogg, OggS/OpusHead, duration, waveform, no browser tag)",
      chipSent && vContent.msgtype === "m.audio" && vContent.body === "voice-message.ogg" &&
        hasVoiceFlag && vInfo.mimetype === "audio/ogg" && Number(vInfo.duration) >= 1500 &&
        waveformOk && oggHeaderOk && opusHeadOk && !leakedChrome,
      JSON.stringify({
        chipSent, msgtype: vContent.msgtype, body: vContent.body, voice: hasVoiceFlag,
        mime: vInfo.mimetype, duration: vInfo.duration, waveLen: waveform.length,
        oggLen, oggHeaderOk, opusHeadOk, leakedChrome,
      }));

    // Existing audio playback (`x`) plays back our remuxed Ogg/Opus voice message cleanly.
    await deskPage.key("2", "Digit2", 50, 1); // Alt-2 -> timeline
    await sleep(120);
    await deskPage.key("End", "End", 35);
    await sleep(120);
    await deskPage.key("x", "KeyX", 88);
    const sentPlaying = await waitVoice(
      deskPage,
      (s) => s.oggMade >= 2 && !s.paused && s.t > 0.15 && s.duration > 1.0,
      12000,
    );
    await deskPage.key("x", "KeyX", 88);
    const sentStopped = await waitVoice(deskPage, (s) => s.paused && !s.hasSrc && s.oggRevoked === s.oggMade, 5000);
    ok("voice: sent remuxed Ogg/Opus voice message plays cleanly via existing audio playback (x)",
      !!sentPlaying && !sentPlaying.paused && sentPlaying.duration >= 1.5 &&
        sentPlaying.msTitle === "Voice message" && !!sentStopped && sentStopped.oggRevoked === sentStopped.oggMade,
      JSON.stringify({
        made: sentPlaying?.oggMade, dur: sentPlaying?.duration?.toFixed(2),
        t: sentPlaying?.t?.toFixed(2), msTitle: sentPlaying?.msTitle, revoked: sentStopped?.oggRevoked,
      }));

    // 7. Switching rooms while recording stops every MediaStreamTrack.
    const tracksBeforeSwitch = (await voiceState(deskPage)).trackCount;
    await deskPage.key("m", "KeyM", 77, 1);
    const recSwitch = await deskPage.waitFor((t) => /● 0:0\d/.test(t), "recording before room switch", 10000);
    await deskPage.key("k", "KeyK", 75, 2);
    await deskPage.type("test lounge");
    await deskPage.waitFor(
      (t) => t.split("\n").slice(3).some((l) => l.slice(0, 24).toLowerCase().includes("test lounge")),
      "filtered Test Lounge",
      10000,
    );
    await deskPage.key("Enter", "Enter", 13);
    await deskPage.waitFor((t) => t.split("\n")[0].includes("Test Lounge"), "switched to Test Lounge", 10000);
    const afterSwitch = await waitVoice(
      deskPage,
      (s) => s.trackCount > tracksBeforeSwitch && s.allEnded,
      6000,
    );
    ok("voice: switching room during recording stops all MediaStreamTracks",
      recSwitch && !!afterSwitch && afterSwitch.allEnded,
      JSON.stringify({ started: recSwitch, tracks: afterSwitch?.trackStates }));

    // 7b. Finding 1 (HIGH) + 7(e): window blur while getUserMedia permission prompt is
    // pending must NOT cancel the first recording; visibilitychange -> hidden stops it
    // cleanly and KEEPS the take as a draft chip.
    const tracksBeforeBlur = (await voiceState(deskPage)).trackCount;
    await deskPage.eval(`window.__mrVoice.holdGum = true;`);
    await deskPage.key("m", "KeyM", 77, 1);
    const startingShown = await deskPage.waitText("starting…", 5000);
    await deskPage.eval(`window.dispatchEvent(new Event("blur"));`);
    await sleep(180);
    const stillStarting = (await deskPage.text()).includes("starting…");
    await deskPage.eval(`(() => { const r = window.__mrVoice.heldGum.shift(); if (r) r(); })()`);
    const ranAfterBlur = await deskPage.waitFor((t) => /● 0:0[1-9]/.test(t), "recording >= 1 s after blur", 10000);
    await sleep(200);
    // Simulate visibilitychange -> hidden (stopping the take cleanly and keeping its draft).
    await deskPage.eval(`(() => {
      Object.defineProperty(document, "hidden", { value: true, configurable: true });
      document.dispatchEvent(new Event("visibilitychange"));
      delete document.hidden;
    })()`);
    const afterVisHide = await waitVoice(
      deskPage,
      (s) => s.trackCount > tracksBeforeBlur && s.allEnded,
      6000,
    );
    const visDraftKept = await deskPage.waitFor(
      (t) => t.includes("Voice message · 0:0") && t.includes("✕") && !/● 0:0\d/.test(t) && !t.includes("saving…"),
      "draft kept after visibilitychange(hidden)",
      6000,
    );
    ok("voice: window blur during pending getUserMedia keeps recording alive; visibilitychange(hidden) stops and keeps draft",
      startingShown && stillStarting && ranAfterBlur && !!afterVisHide && afterVisHide.allEnded && visDraftKept,
      JSON.stringify({ startingShown, stillStarting, ranAfterBlur, visDraftKept, tracks: afterVisHide?.trackStates }));
    const visX = await deskPage.find("✕");
    if (visX) {
      await deskPage.click(visX[0], visX[1]);
      await deskPage.waitGone("✕", 4000);
    }

    // 7c. Finding 2 (MEDIUM): pagehide (bfcache) releases mic tracks AND clears engine take (never stuck in Saving).
    const tracksBeforeHide = (await voiceState(deskPage)).trackCount;
    await deskPage.key("m", "KeyM", 77, 1);
    const recBeforeHide = await deskPage.waitFor((t) => /● 0:0\d/.test(t), "recording before pagehide", 10000);
    await deskPage.eval(`window.dispatchEvent(new PageTransitionEvent("pagehide", { persisted: true }));`);
    const afterPagehide = await waitVoice(
      deskPage,
      (s) => s.trackCount > tracksBeforeHide && s.allEnded,
      5000,
    );
    const clearedAfterHide = await deskPage.waitFor(
      (t) => !/● 0:0\d/.test(t) && !t.includes("saving…") && !t.includes("starting…"),
      "engine cleared after pagehide",
      5000,
    );
    // Prove a new recording can start immediately after simulated bfcache restore.
    await deskPage.key("m", "KeyM", 77, 1);
    const recAfterRestore = await deskPage.waitFor((t) => /● 0:0\d/.test(t), "new take after pagehide", 10000);
    await deskPage.key("Escape", "Escape", 27);
    await waitVoice(deskPage, (s) => s.allEnded, 5000);
    ok("voice: pagehide (bfcache) stops mic tracks and clears engine take without sticking in Saving",
      recBeforeHide && !!afterPagehide && afterPagehide.allEnded && clearedAfterHide && recAfterRestore,
      JSON.stringify({ recBeforeHide, clearedAfterHide, recAfterRestore, tracks: afterPagehide?.trackStates }));

    // 7d. Finding 3 + 7: 2 s stop failsafe salvages collected timeslice chunks when onstop never fires.
    const tracksBeforeFail = (await voiceState(deskPage)).trackCount;
    await deskPage.key("m", "KeyM", 77, 1);
    await deskPage.waitFor((t) => /● 0:0[1-9]/.test(t), "recording >= 1 s before failsafe", 10000);
    await sleep(450);
    await deskPage.eval(`window.__mrVoice.suppressNextOnstop = true;`);
    await deskPage.key("m", "KeyM", 77, 1);
    const salvagedChip = await deskPage.waitFor(
      (t) => t.includes("Voice message · 0:0") && t.includes("✕"),
      "2 s failsafe salvaged draft chip",
      8000,
    );
    const afterFailsafe = await waitVoice(
      deskPage,
      (s) => s.trackCount > tracksBeforeFail && s.allEnded,
      5000,
    );
    ok("voice: 2 s stop failsafe salvages collected WebM/Opus chunks into a draft chip and stops mic tracks",
      salvagedChip && !!afterFailsafe && afterFailsafe.allEnded,
      JSON.stringify({ salvagedChip, tracks: afterFailsafe?.trackStates }));
    const salvX = await deskPage.find("✕");
    if (salvX) {
      await deskPage.click(salvX[0], salvX[1]);
      await deskPage.waitGone("✕", 4000);
    }

    // 7e. Finding 7: MediaRecorder.onerror tears down mic tracks and reports error cleanly.
    const tracksBeforeErr = (await voiceState(deskPage)).trackCount;
    await deskPage.key("m", "KeyM", 77, 1);
    await deskPage.waitFor((t) => /● 0:0\d/.test(t), "recording before onerror", 10000);
    await deskPage.eval(`(() => {
      const e = window.__mrVoice.recorders.at(-1);
      if (e && e.rec && typeof e.rec.onerror === "function") e.rec.onerror(new Event("error"));
    })()`);
    const errToast = await deskPage.waitText("could not be encoded", 5000);
    const afterErr = await waitVoice(deskPage, (s) => s.trackCount > tracksBeforeErr && s.allEnded, 5000);
    ok("voice: MediaRecorder.onerror shows clear toast and stops all mic tracks",
      errToast && !!afterErr && afterErr.allEnded,
      JSON.stringify({ errToast, tracks: afterErr?.trackStates }));

    // 7f. Finding 7: live size-cap abort stops mic tracks and reports too large.
    const tracksBeforeCap = (await voiceState(deskPage)).trackCount;
    await deskPage.key("m", "KeyM", 77, 1);
    await deskPage.waitFor((t) => /● 0:0\d/.test(t), "recording before size cap", 10000);
    await deskPage.eval(`(() => {
      const e = window.__mrVoice.recorders.at(-1);
      if (e && e.rec && typeof e.rec.ondataavailable === "function") {
        const fakeBlob = new Blob([]);
        Object.defineProperty(fakeBlob, "size", { value: 17 * 1024 * 1024 });
        e.rec.ondataavailable(new BlobEvent("dataavailable", { data: fakeBlob }));
      }
    })()`);
    const capToast = await deskPage.waitText("grew too large", 5000);
    const afterCap = await waitVoice(deskPage, (s) => s.trackCount > tracksBeforeCap && s.allEnded, 5000);
    ok("voice: exceeding 16 MiB size cap aborts capture immediately and stops all mic tracks",
      capToast && !!afterCap && afterCap.allEnded,
      JSON.stringify({ capToast, tracks: afterCap?.trackStates }));

    // 7g-pre (N1): spontaneous onstop awaiting arrayBuffer() followed by Stop (Alt-M)
    // must NOT reply Cancelled and lose the finished take.
    const tracksBeforeFin = (await voiceState(deskPage)).trackCount;
    await deskPage.key("m", "KeyM", 77, 1);
    await deskPage.waitFor((t) => /● 0:0[1-9]/.test(t), "recording >= 1 s before N1 stop-in-finalize", 10000);
    await sleep(250);
    await deskPage.eval(`(() => {
      window.__mrVoice.holdNextArrayBuffer = true;
      const e = window.__mrVoice.recorders.at(-1);
      if (e && e.rec) e.rec.stop();
    })()`);
    let heldAb = false;
    for (let i = 0; i < 60 && !heldAb; i++) {
      await sleep(50);
      heldAb = (await deskPage.eval("window.__mrVoice.heldArrayBuffers.length > 0")) === true;
    }
    // Engine is still Running while finalize_take awaits arrayBuffer(); Alt-M sends Stop.
    await deskPage.key("m", "KeyM", 77, 1);
    await sleep(180);
    const stillSavingDuringFin = (await deskPage.text()).includes("saving…");
    await deskPage.eval(`(() => { const r = window.__mrVoice.heldArrayBuffers.shift(); if (r) r(); })()`);
    const finDraftKept = await deskPage.waitFor(
      (t) => t.includes("Voice message · 0:0") && t.includes("✕"),
      "finished draft kept after Stop during finalize_take",
      6000,
    );
    const afterFin = await waitVoice(deskPage, (s) => s.trackCount > tracksBeforeFin && s.allEnded, 5000);
    ok("voice: Stop arriving while finalize_take awaits arrayBuffer keeps the finished draft (N1)",
      heldAb && stillSavingDuringFin && finDraftKept && !!afterFin && afterFin.allEnded,
      JSON.stringify({ heldAb, stillSavingDuringFin, finDraftKept, tracks: afterFin?.trackStates }));
    const finX = await deskPage.find("✕");
    if (finX) {
      await deskPage.click(finX[0], finX[1]);
      await deskPage.waitGone("✕", 4000);
    }

    // 7h (7d): suspended AudioContext (Safari/iOS WebKit) never polls AnalyserNode and
    // never triggers a false "Only silence was recorded" toast.
    await deskPage.eval(`(() => {
      window.__mrVoiceSuspReads = 0;
      window.__mrVoiceOrigState = Object.getOwnPropertyDescriptor(BaseAudioContext.prototype, "state");
      window.__mrVoiceOrigRead = AnalyserNode.prototype.getByteTimeDomainData;
      Object.defineProperty(BaseAudioContext.prototype, "state", {
        configurable: true,
        get() { return "suspended"; },
      });
      AnalyserNode.prototype.getByteTimeDomainData = function (arr) {
        window.__mrVoiceSuspReads += 1;
        arr.fill(128);
      };
    })()`);
    let suspDraftKept = false;
    let suspReads = -1;
    let suspNoSilenceToast = false;
    try {
      await deskPage.key("m", "KeyM", 77, 1);
      await deskPage.waitFor((t) => /● 0:0[1-9]/.test(t), "recording >= 1 s with suspended AudioContext", 10000);
      await sleep(250);
      await deskPage.key("m", "KeyM", 77, 1);
      suspDraftKept = await deskPage.waitFor(
        (t) => t.includes("Voice message · 0:0") && t.includes("✕"),
        "draft kept with suspended AudioContext",
        6000,
      );
      suspReads = await deskPage.eval("window.__mrVoiceSuspReads");
      suspNoSilenceToast = !(await deskPage.text()).includes("Only silence");
    } finally {
      await deskPage.eval(`(() => {
        if (window.__mrVoiceOrigState) Object.defineProperty(BaseAudioContext.prototype, "state", window.__mrVoiceOrigState);
        if (window.__mrVoiceOrigRead) AnalyserNode.prototype.getByteTimeDomainData = window.__mrVoiceOrigRead;
      })()`);
    }
    ok("voice: suspended AudioContext skips AnalyserNode polling and avoids false silence warning",
      suspDraftKept && suspReads === 0 && suspNoSilenceToast,
      JSON.stringify({ suspDraftKept, suspReads, suspNoSilenceToast }));
    const suspX = await deskPage.find("✕");
    if (suspX) {
      await deskPage.click(suspX[0], suspX[1]);
      await deskPage.waitGone("✕", 4000);
    }

    // 7g. Finding 7: logout while recording stops every mic track before reloading to login.
    await deskPage.key("m", "KeyM", 77, 1);
    await deskPage.waitFor((t) => /● 0:0\d/.test(t), "recording before logout", 10000);
    await deskPage.eval(`(() => {
      sessionStorage.removeItem("__mrVoiceLogoutStop");
      window.__mrVoice.markStopKey = "__mrVoiceLogoutStop";
      window.__beforeVoiceLogout = 1;
    })()`);
    await logOut(deskPage);
    let loggedOut = false;
    for (let i = 0; i < 200 && !loggedOut; i++) {
      await sleep(100);
      loggedOut = (await deskPage.eval("document.readyState === 'complete' && window.__beforeVoiceLogout === undefined").catch(() => false)) === true;
    }
    const loginAgain = loggedOut && (await deskPage.waitText("Log in to Matrix", 30000));
    const stoppedBeforeReload = await deskPage.eval("sessionStorage.getItem('__mrVoiceLogoutStop') !== null").catch(() => false);
    ok("voice: logout during recording stops mic tracks before reloading to the login screen",
      loggedOut && loginAgain && stoppedBeforeReload,
      JSON.stringify({ loggedOut, loginAgain, stoppedBeforeReload }));

    // 8. Phone key bar (390x844, coarse pointer): "Rec" absent when OFF, appears when ON,
    // tap Rec starts recording and tap " ■ " stops it into a real draft chip (no Esc fallback!).
    await phonePage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await phonePage.size(390, 844, true);
    await phonePage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: VOICE_WATCH });
    await phonePage.navigate(demoUrl);
    await phonePage.waitText("Rooms", 30000);
    // Open the first demo room so the composer & phone key bar are visible.
    await phonePage.key("Enter", "Enter", 13);
    await phonePage.waitText("Message", 10000);
    const recChipOff = await phonePage.find("Rec");
    const phoneRow = await openVoiceSettingRow(phonePage);
    if (phoneRow.found) {
      await phonePage.key("Enter", "Enter", 13);
      await phonePage.waitFor(
        (t) => (t.split("\n").find((l) => l.includes("Record voice messages")) || "").includes("on"),
        "phone record voice toggled on",
        4000,
      );
    }
    await phonePage.key("Escape", "Escape", 27);
    await phonePage.waitGone("Record voice messages", 5000);
    await phonePage.waitText("Rec", 5000);
    const recChipOn = await phonePage.find("Rec");
    const phoneGumBeforeTap = (await voiceState(phonePage)).gumCalls;
    let phoneRecorded = false;
    let stopChipFound = false;
    let phoneDraftChip = false;
    if (recChipOn) {
      await phonePage.click(recChipOn[0], recChipOn[1]);
      phoneRecorded = await phonePage.waitFor((t) => /● 0:0[1-9]/.test(t) && t.includes(" ■ "), "phone recording >= 1 s with stop chip", 10000);
      await sleep(300);
      const stopChip = await phonePage.find(" ■ ");
      stopChipFound = !!stopChip;
      if (stopChip) {
        await phonePage.click(stopChip[0], stopChip[1]);
        phoneDraftChip = await phonePage.waitFor(
          (t) => t.includes("Voice message · 0:0") && t.includes("✕"),
          "phone voice draft chip after tapping stop",
          8000,
        );
      }
    }
    const phoneAfter = await waitVoice(phonePage, (s) => s.trackCount >= 1 && s.allEnded, 6000);
    ok("voice: phone key bar hides Rec when OFF, shows Rec when ON, tap Rec starts and tap ■ keeps draft",
      !recChipOff && !!recChipOn && phoneGumBeforeTap === 0 &&
        phoneRecorded && stopChipFound && phoneDraftChip && !!phoneAfter && phoneAfter.allEnded,
      JSON.stringify({
        off: !!recChipOff, on: !!recChipOn, gumBefore: phoneGumBeforeTap,
        recorded: phoneRecorded, stopChipFound, phoneDraftChip, tracks: phoneAfter?.trackStates,
      }));

    // 8b. H3: tapping phone key bar " ■ " stops active recording even while a modal (Palette) is open.
    const phoneDraftX = await phonePage.find("✕");
    if (phoneDraftX) {
      await phonePage.click(phoneDraftX[0], phoneDraftX[1]);
      await phonePage.waitGone("✕", 4000);
    }
    const tracksBeforeModalStop = (await voiceState(phonePage)).trackCount;
    const recAgain = await phonePage.find("Rec");
    let modalStopStarted = false;
    let modalPalOpen = false;
    let modalStopEnded = null;
    if (recAgain) {
      await phonePage.click(recAgain[0], recAgain[1]);
      modalStopStarted = await phonePage.waitFor((t) => /● 0:0\d/.test(t) && t.includes(" ■ "), "phone recording before modal", 10000);
      const palChip = (await phonePage.find("≡")) ?? (await phonePage.find("☰"));
      if (palChip) {
        await phonePage.click(palChip[0], palChip[1]);
        modalPalOpen = await phonePage.waitText("Command palette", 5000);
      }
      const stopOverModal = await phonePage.find(" ■ ");
      if (stopOverModal) {
        await phonePage.click(stopOverModal[0], stopOverModal[1]);
        modalStopEnded = await waitVoice(
          phonePage,
          (s) => s.trackCount > tracksBeforeModalStop && s.allEnded,
          6000,
        );
      }
    }
    ok("voice: tapping phone key bar ■ stops recording even while Command palette modal is open (H3)",
      modalStopStarted && modalPalOpen && !!modalStopEnded && modalStopEnded.allEnded,
      JSON.stringify({ modalStopStarted, modalPalOpen, tracks: modalStopEnded?.trackStates }));
  } finally {
    await unsupPage.close().catch(() => {});
    await deskPage.close().catch(() => {});
    await phonePage.close().catch(() => {});
    const bobToken = bobAuth?.access_token;
    if (bobToken) {
      if (roomId) {
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, bobToken, {}).catch(() => {});
      }
      await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
    }
  }
}
