// Videos: the picture that stands for one when it is sent, and playing one over the app.

import { execFileSync } from "node:child_process";
import { createCipheriv, createHash, randomBytes } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { deflateSync } from "node:zlib";
import { noted, ok, sessionUrl, sleep } from "./driver/run.mjs";
import { waitEvent } from "./driver/devtools.mjs";
import { Page } from "./driver/page.mjs";
import { afterLogin, isSyncedScreen } from "./driver/login.mjs";

// --- 5a-5. Video poster frame on upload (Task 199) -----------------------------------
// A real 960x540 VP8 WebM video (recorded in headless Chromium via canvas.captureStream
// + MediaRecorder) uploaded from the browser extracts video dimensions and a JPEG poster
// capped at THUMBNAIL (800x450), revokes its blob: URL and drops the detached <video>.
// A corrupt .mp4 fails open: revokes its blob: URL and uploads without poster or error.

export async function videoPoster() {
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
  const VIDEO_WATCH = `(() => {
    const log = window.__mrVideo = {
      created: [],
      revoked: [],
      videos: [],
      fileBitmaps: 0,
      toBlobCalls: 0,
      toDataUrlCalls: 0,
      workerTimesMs: [],
      dataUrlTimesMs: [],
    };
    const origToBlob = HTMLCanvasElement.prototype.toBlob;
    HTMLCanvasElement.prototype.toBlob = function () {
      log.toBlobCalls++;
      return origToBlob.apply(this, arguments);
    };
    const origToDataUrl = HTMLCanvasElement.prototype.toDataURL;
    HTMLCanvasElement.prototype.toDataURL = function () {
      log.toDataUrlCalls++;
      const t0 = performance.now();
      const out = origToDataUrl.apply(this, arguments);
      log.dataUrlTimesMs.push(Number((performance.now() - t0).toFixed(2)));
      return out;
    };
    const origPost = Worker.prototype.postMessage;
    const inflight = new WeakMap();
    Worker.prototype.postMessage = function (msg, transfer) {
      if (msg && typeof msg.id === "number" && msg.bitmap) {
        let map = inflight.get(this);
        if (!map) {
          map = new Map();
          inflight.set(this, map);
          this.addEventListener("message", (ev) => {
            const id = ev && ev.data && ev.data.id;
            const started = map.get(id);
            if (started !== undefined) {
              map.delete(id);
              log.workerTimesMs.push(Number((performance.now() - started).toFixed(2)));
            }
          });
        }
        map.set(msg.id, performance.now());
      }
      return origPost.call(this, msg, transfer);
    };
    // The wasm memories the page makes (as the send-memory part), to see what a send
    // grows them by.
    window.__wasmMemories = [];
    const OrigMemory = WebAssembly.Memory;
    function TrackedMemory(desc) {
      const mem = new OrigMemory(desc);
      window.__wasmMemories.push(mem);
      return mem;
    }
    TrackedMemory.prototype = OrigMemory.prototype;
    WebAssembly.Memory = TrackedMemory;
    const keep = (res) => {
      const inst = res && res.instance ? res.instance : res;
      const mem = inst && inst.exports && inst.exports.memory;
      if (mem instanceof OrigMemory && !window.__wasmMemories.includes(mem)) window.__wasmMemories.push(mem);
      return res;
    };
    const origInst = WebAssembly.instantiate;
    WebAssembly.instantiate = function () { return origInst.apply(this, arguments).then(keep); };
    const origStreaming = WebAssembly.instantiateStreaming;
    if (origStreaming) {
      WebAssembly.instantiateStreaming = function () { return origStreaming.apply(this, arguments).then(keep); };
    }
    // A picture decoded by the browser from the picked file itself (a picture's small
    // version), not from bytes the app holds.
    const origBitmap = window.createImageBitmap;
    window.createImageBitmap = function (source, ...rest) {
      if (source instanceof File) log.fileBitmaps++;
      return origBitmap.call(window, source, ...rest);
    };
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
    const origCreateEl = Document.prototype.createElement;
    Document.prototype.createElement = function (tag, opts) {
      const el = origCreateEl.call(this, tag, opts);
      if (String(tag).toLowerCase() === "video") log.videos.push(el);
      return el;
    };
  })();`;
  const videoWatchState = (page) => page.eval(`(() => {
    const log = window.__mrVideo;
    const vUrls = log ? log.created.filter((c) => /^video\\//i.test(c.type)) : [];
    const revokedSet = new Set(log ? log.revoked : []);
    return {
      videoUrlsCreated: vUrls.length,
      videoUrlsRevoked: vUrls.filter((c) => revokedSet.has(c.url)).length,
      videosCreated: log ? log.videos.length : 0,
      anyConnected: log ? log.videos.some((v) => v.isConnected) : false,
      anyHasSrc: log ? log.videos.some((v) => v.hasAttribute("src")) : false,
      toBlobCalls: log ? log.toBlobCalls : -1,
      toDataUrlCalls: log ? log.toDataUrlCalls : -1,
      workerTimesMs: log ? log.workerTimesMs.slice() : [],
      dataUrlTimesMs: log ? log.dataUrlTimesMs.slice() : [],
    };
  })()`);

  const posterDir = mkdtempSync(join(tmpdir(), "mr-video-poster-"));
  let bobAuth = null;
  let roomId = null;
  const genPage = await Page.open("video-gen", "about:blank", 640, 480, "dark");
  const videoPage = await Page.open("video-poster", null, 1280, 800, "dark");
  try {
    // Record a real 960x540 VP8 WebM clip in headless Chromium so no external tool is needed.
    const webmB64 = await genPage.eval(`(async () => {
      const c = document.createElement("canvas");
      c.width = 960;
      c.height = 540;
      const ctx = c.getContext("2d");
      const paint = (i) => {
        ctx.fillStyle = i % 2 === 0 ? "#2d6cdf" : "#e06c3a";
        ctx.fillRect(0, 0, c.width, c.height);
        ctx.fillStyle = "#f4f1ea";
        ctx.fillRect(120 + i * 30, 120, 240, 240);
      };
      paint(0);
      const stream = c.captureStream(15);
      const mime = MediaRecorder.isTypeSupported("video/webm;codecs=vp8")
        ? "video/webm;codecs=vp8"
        : "video/webm";
      const rec = new MediaRecorder(stream, { mimeType: mime });
      const chunks = [];
      rec.ondataavailable = (e) => { if (e.data && e.data.size > 0) chunks.push(e.data); };
      const stopped = new Promise((resolve) => { rec.onstop = resolve; });
      rec.start();
      for (let i = 1; i <= 6; i++) {
        await new Promise((r) => setTimeout(r, 60));
        paint(i);
      }
      rec.stop();
      await stopped;
      stream.getTracks().forEach((t) => t.stop());
      const buf = new Uint8Array(await new Blob(chunks, { type: "video/webm" }).arrayBuffer());
      let bin = "";
      for (let i = 0; i < buf.length; i++) bin += String.fromCharCode(buf[i]);
      return btoa(bin);
    })()`);
    await genPage.close().catch(() => {});
    const webmBytes = Buffer.from(webmB64 || "", "base64");
    const webmPath = join(posterDir, "clip.webm");
    writeFileSync(webmPath, webmBytes);
    const corruptBytes = Buffer.from("not a valid mp4 container at all");
    const corruptPath = join(posterDir, "corrupt.mp4");
    writeFileSync(corruptPath, corruptBytes);
    // A 12 MP picture (4000x3000, RGB, no alpha): 48 MB of pixels, a small file.
    const PHOTO = [4000, 3000];
    const makeGradientPng = (w, h, detailed = false) => {
      const table = Array.from({ length: 256 }, (_, n) => {
        let c = n;
        for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
        return c >>> 0;
      });
      const crc32 = (buf) => {
        let c = 0xffffffff;
        for (const b of buf) c = table[(c ^ b) & 0xff] ^ (c >>> 8);
        return (c ^ 0xffffffff) >>> 0;
      };
      const chunk = (type, data) => {
        const len = Buffer.alloc(4);
        len.writeUInt32BE(data.length, 0);
        const body = Buffer.concat([Buffer.from(type, "ascii"), data]);
        const crc = Buffer.alloc(4);
        crc.writeUInt32BE(crc32(body), 0);
        return Buffer.concat([len, body, crc]);
      };
      const raw = Buffer.alloc((w * 3 + 1) * h);
      for (let y = 0; y < h; y++) {
        const row = y * (w * 3 + 1);
        for (let x = 0; x < w; x++) {
          const p = row + 1 + x * 3;
          if (detailed) {
            raw[p] = (x * 7 + y * 3) & 255;
            raw[p + 1] = (y * 11 + x * 5) & 255;
            raw[p + 2] = (x * 13 + y * 17) & 255;
          } else {
            raw[p] = (x >> 4) & 255;
            raw[p + 1] = (y >> 4) & 255;
            raw[p + 2] = 160;
          }
        }
      }
      const ihdr = Buffer.alloc(13);
      ihdr.writeUInt32BE(w, 0);
      ihdr.writeUInt32BE(h, 4);
      ihdr[8] = 8; ihdr[9] = 2;
      return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), chunk("IHDR", ihdr),
        chunk("IDAT", deflateSync(raw)), chunk("IEND", Buffer.alloc(0))]);
    };
    const photoBytes = makeGradientPng(PHOTO[0], PHOTO[1], false);
    const photoPath = join(posterDir, "photo.png");
    writeFileSync(photoPath, photoBytes);
    const fallbackBytes = makeGradientPng(1600, 1200, true);
    const hungPath = join(posterDir, "hung.png");
    writeFileSync(hungPath, fallbackBytes);
    const fallbackPath = join(posterDir, "fallback.png");
    writeFileSync(fallbackPath, fallbackBytes);
    ok("video-poster: synthetic 960x540 WebM fixture created in Chromium",
      webmBytes.length > 256 && webmBytes[0] === 0x1a && webmBytes[1] === 0x45,
      `${webmBytes.length} B`);

    await videoPage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: VIDEO_WATCH });
    noted.secret("password", "bobpass");
    bobAuth = (await cs("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user: "bob" },
      password: "bobpass",
      initial_device_display_name: "smoke video-poster setup",
    })).json;
    const bobToken = bobAuth?.access_token;
    noted.answered(bobAuth);
    const created = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Video Poster Room",
      preset: "private_chat",
    });
    roomId = created.json?.room_id;
    if (roomId) noted.named("room", roomId);

    await videoPage.navigate(sessionUrl);
    await videoPage.waitText("Log in to Matrix", 60000);
    await videoPage.clearField();
    await videoPage.type(homeserver);
    await videoPage.key("Tab", "Tab", 9);
    await videoPage.type("bob");
    await videoPage.key("Tab", "Tab", 9);
    await videoPage.type("bobpass");
    await videoPage.key("Enter", "Enter", 13);
    // What bob's account puts over everything by itself (OFFERS) goes away first,
    // or it takes the room filter's keys.
    const synced = await videoPage.waitFor(
      (t) => isSyncedScreen(t),
      "synced session for video-poster",
      60000,
    ) && (await afterLogin(videoPage, "bob"));
    const sess = await videoPage.eval(`(() => {
      let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
      return { r, p: localStorage.getItem('mr.passphrase') };
    })()`);
    if (sess?.r) {
      noted.kept(sess.r);
    }
    if (sess?.p) noted.secret("passphrase", sess.p);

    await videoPage.key("k", "KeyK", 75, 2);
    await videoPage.type("video poster");
    await videoPage.waitFor(
      (t) => t.split("\n").slice(3).some((l) => l.slice(0, 24).toLowerCase().includes("video poster")),
      "filtered video poster room",
      15000,
    );
    await videoPage.key("Enter", "Enter", 13);
    const opened = synced && (await videoPage.waitFor(
      (t) => t.split("\n")[0].includes("#Video Poster Room"),
      "opened video poster room",
      15000,
    ));

    await videoPage.cmd("DOM.enable");
    await videoPage.cmd("Page.setInterceptFileChooserDialog", { enabled: true });

    const waitEventInRoom = async (bodyName, timeoutMs = 20000) => {
      const end = Date.now() + timeoutMs;
      while (Date.now() < end) {
        const res = await cs(
          "GET",
          `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/messages?dir=b&limit=10`,
          bobToken,
        );
        const ev = (res.json?.chunk || []).find(
          (e) => e.type === "m.room.message" && e.content?.body === bodyName,
        );
        if (ev) return ev;
        await sleep(250);
      }
      return null;
    };

    // 1. Real 960x540 WebM -> poster extracted, scaled to 800x450 JPEG, URL revoked, <video> dropped.
    const chooser1P = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === videoPage.sessionId);
    await videoPage.key("a", "KeyA", 65, 1); // Alt-A
    const chooser1 = await chooser1P.catch(() => null);
    if (chooser1) {
      await videoPage.cmd("DOM.setFileInputFiles", {
        backendNodeId: chooser1.backendNodeId,
        files: [webmPath],
      });
    }
    const webmChip = opened && !!chooser1 && (await videoPage.waitFor(
      (t) => t.includes("clip.webm") && t.includes("✕"),
      "clip.webm attached",
      15000,
    ));
    const watchAfterWebm = await videoWatchState(videoPage);
    ok("video-poster: picking WebM extracts poster, revokes blob URL and drops detached <video>",
      webmChip && watchAfterWebm.videoUrlsCreated === 1 && watchAfterWebm.videoUrlsRevoked === 1 &&
        watchAfterWebm.videosCreated === 1 && !watchAfterWebm.anyConnected && !watchAfterWebm.anyHasSrc &&
        watchAfterWebm.toBlobCalls === 0,
      JSON.stringify(watchAfterWebm));

    await videoPage.key("Enter", "Enter", 13);
    await videoPage.waitGone("✕", 10000);
    const webmEv = roomId ? await waitEventInRoom("clip.webm", 20000) : null;
    const wInfo = webmEv?.content?.info || {};
    const tInfo = wInfo.thumbnail_info || {};
    const thumbUrl = wInfo.thumbnail_url || "";
    let thumbIsJpeg = false;
    let thumbHasPicture = false;
    if (thumbUrl.startsWith("mxc://") && bobToken) {
      const mxcParts = thumbUrl.slice("mxc://".length).split("/");
      if (mxcParts.length === 2) {
        noted.named("medium", mxcParts[1]);
        const dl = await fetch(
          `${homeserver}/_matrix/client/v1/media/download/${encodeURIComponent(mxcParts[0])}/${encodeURIComponent(mxcParts[1])}`,
          { headers: { Authorization: `Bearer ${bobToken}` } },
        );
        if (dl.ok) {
          const bytes = Buffer.from(await dl.arrayBuffer());
          thumbIsJpeg = bytes.length > 32 && bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff;
          if (thumbIsJpeg) {
            // Real phones sent black posters (a frame drawn before it was paintable): decode
            // the JPEG in a blank page and require it not to be black to the eye, by the
            // rule the app sends by (is_blank_frame: mean of each pixel's brightest channel
            // at least 8 of 255, transparent pixels counting 0).
            const checkPage = await Page.open("video-poster-check", "about:blank", 320, 240, "dark");
            try {
              thumbHasPicture = (await checkPage.eval(`(async () => {
                const bin = atob(${JSON.stringify(bytes.toString("base64"))});
                const buf = new Uint8Array(bin.length);
                for (let i = 0; i < bin.length; i++) buf[i] = bin.charCodeAt(i);
                const bmp = await createImageBitmap(new Blob([buf], { type: "image/jpeg" }));
                const c = document.createElement("canvas");
                c.width = bmp.width;
                c.height = bmp.height;
                const ctx = c.getContext("2d");
                ctx.drawImage(bmp, 0, 0);
                bmp.close();
                const d = ctx.getImageData(0, 0, c.width, c.height).data;
                let sum = 0;
                for (let i = 0; i < d.length; i += 4) {
                  if (d[i + 3] > 0) sum += Math.max(d[i], d[i + 1], d[i + 2]);
                }
                return d.length > 0 && sum >= 8 * (d.length / 4);
              })()`)) === true;
            } finally {
              await checkPage.close().catch(() => {});
            }
          }
        }
      }
    }
    ok("video-poster: uploaded WebM m.video carries 960x540 dims and an 800x450 JPEG poster with a picture",
      webmEv?.content?.msgtype === "m.video" &&
        wInfo.w === 960 && wInfo.h === 540 && wInfo.size === webmBytes.length &&
        tInfo.mimetype === "image/jpeg" && tInfo.w === 800 && tInfo.h === 450 &&
        Number(tInfo.size) > 0 && thumbIsJpeg && thumbHasPicture,
      `msgtype=${webmEv?.content?.msgtype} dims=${wInfo.w}x${wInfo.h} thumb=${tInfo.w}x${tInfo.h} ${tInfo.mimetype} (${tInfo.size} B, jpeg=${thumbIsJpeg}, picture=${thumbHasPicture})`);

    // 2. Corrupt MP4 -> fails open cleanly, revokes blob URL, uploads m.video without poster.
    const chooser2P = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === videoPage.sessionId);
    await videoPage.key("a", "KeyA", 65, 1); // Alt-A
    const chooser2 = await chooser2P.catch(() => null);
    if (chooser2) {
      await videoPage.cmd("DOM.setFileInputFiles", {
        backendNodeId: chooser2.backendNodeId,
        files: [corruptPath],
      });
    }
    const corruptChip = opened && !!chooser2 && (await videoPage.waitFor(
      (t) => t.includes("corrupt.mp4") && t.includes("✕"),
      "corrupt.mp4 attached",
      10000,
    ));
    const watchAfterCorrupt = await videoWatchState(videoPage);
    ok("video-poster: corrupt video fails open, revokes blob URL and drops detached <video>",
      corruptChip && watchAfterCorrupt.videoUrlsCreated === 2 && watchAfterCorrupt.videoUrlsRevoked === 2 &&
        watchAfterCorrupt.videosCreated === 2 && !watchAfterCorrupt.anyConnected && !watchAfterCorrupt.anyHasSrc,
      JSON.stringify(watchAfterCorrupt));

    await videoPage.key("Enter", "Enter", 13);
    await videoPage.waitGone("✕", 10000);
    const corruptEv = roomId ? await waitEventInRoom("corrupt.mp4", 20000) : null;
    const cInfo = corruptEv?.content?.info || {};
    ok("video-poster: corrupt video uploads normally as m.video without poster or bogus dims",
      corruptEv?.content?.msgtype === "m.video" &&
        cInfo.size === corruptBytes.length &&
        cInfo.w === undefined && cInfo.h === undefined &&
        !cInfo.thumbnail_url && !cInfo.thumbnail_file && !cInfo.thumbnail_info,
      `msgtype=${corruptEv?.content?.msgtype} size=${cInfo.size} w=${cInfo.w} thumb=${!!cInfo.thumbnail_url}`);

    // 3. A 12 MP picture: its small version is made by the browser from the picked file
    //    (createImageBitmap of the File), never by decoding it in wasm memory, which never
    //    shrinks (a phone's 48 MP photo would take some 150 MB there, and an iPhone reloads the
    //    page). The m.image carries the size from its header and an 800x600 JPEG.
    const wasmMem = () => videoPage.eval(
      "(window.__wasmMemories || []).reduce((m, mem) => Math.max(m, mem.buffer.byteLength), 0)");
    const fileBitmaps = () => videoPage.eval("window.__mrVideo ? window.__mrVideo.fileBitmaps : -1");
    const bitmapsBefore = await fileBitmaps();
    const memBefore = await wasmMem();
    const chooser3P = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === videoPage.sessionId);
    await videoPage.key("a", "KeyA", 65, 1); // Alt-A
    const chooser3 = await chooser3P.catch(() => null);
    if (chooser3) {
      await videoPage.cmd("DOM.setFileInputFiles", {
        backendNodeId: chooser3.backendNodeId,
        files: [photoPath],
      });
    }
    const photoChip = opened && !!chooser3 && (await videoPage.waitFor(
      (t) => t.includes("photo.png") && t.includes("✕"),
      "photo.png attached",
      20000,
    ));
    await videoPage.key("Enter", "Enter", 13);
    await videoPage.waitGone("✕", 20000);
    const photoEv = roomId ? await waitEventInRoom("photo.png", 30000) : null;
    const memAfter = await wasmMem();
    const bitmapsAfter = await fileBitmaps();
    const phInfo = photoEv?.content?.info || {};
    const phThumb = phInfo.thumbnail_info || {};
    const phThumbUrl = phInfo.thumbnail_url || "";
    let phThumbIsJpeg = false;
    if (phThumbUrl.startsWith("mxc://") && bobToken) {
      const mxcParts = phThumbUrl.slice("mxc://".length).split("/");
      if (mxcParts.length === 2) {
        noted.named("medium", mxcParts[1]);
        const dl = await fetch(
          `${homeserver}/_matrix/client/v1/media/download/${encodeURIComponent(mxcParts[0])}/${encodeURIComponent(mxcParts[1])}`,
          { headers: { Authorization: `Bearer ${bobToken}` } },
        );
        if (dl.ok) {
          const bytes = Buffer.from(await dl.arrayBuffer());
          phThumbIsJpeg = bytes.length > 32 && bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff &&
            bytes.length === Number(phThumb.size);
        }
      }
    }
    const watchAfterPhoto = await videoWatchState(videoPage);
    ok("video-poster: a 12 MP picture goes with its header's size and an 800x600 JPEG the browser made from the file",
      photoChip && photoEv?.content?.msgtype === "m.image" &&
        phInfo.w === PHOTO[0] && phInfo.h === PHOTO[1] && phInfo.size === photoBytes.length &&
        phThumb.mimetype === "image/jpeg" && phThumb.w === 800 && phThumb.h === 600 && phThumbIsJpeg &&
        bitmapsAfter - bitmapsBefore === 1 && watchAfterPhoto.toBlobCalls === 0 &&
        watchAfterPhoto.workerTimesMs.length >= 2,
      `chip=${photoChip} msgtype=${photoEv?.content?.msgtype} dims=${phInfo.w}x${phInfo.h} ` +
        `thumb=${phThumb.w}x${phThumb.h} ${phThumb.mimetype} (${phThumb.size} B, jpeg=${phThumbIsJpeg}) ` +
        `file bitmaps=${bitmapsAfter - bitmapsBefore} toBlob=${watchAfterPhoto.toBlobCalls} ` +
        `workerMs=${JSON.stringify(watchAfterPhoto.workerTimesMs)}`);
    // The blurred preview others see until they have it (a BlurHash of 4 by 3 waves, 28 of
    // its characters), made of the same canvas as the small version.
    const isPreview = (hash) => typeof hash === "string" && /^L[0-9A-Za-z#$%*+,\-.:;=?@[\]^_{|}~]{27}$/.test(hash);
    ok("video-poster: the video and the picture go with a blurred preview, the one without a frame does not",
      isPreview(wInfo["xyz.amorgan.blurhash"]) && isPreview(phInfo["xyz.amorgan.blurhash"]) &&
        cInfo["xyz.amorgan.blurhash"] === undefined,
      `video=${isPreview(wInfo["xyz.amorgan.blurhash"])} picture=${isPreview(phInfo["xyz.amorgan.blurhash"])} ` +
        `without=${cInfo["xyz.amorgan.blurhash"] === undefined}`);
    ok("video-poster: sending a 12 MP picture grows the wasm memory by less than half of its 48 MB of pixels",
      memBefore > 0 && memAfter - memBefore < (PHOTO[0] * PHOTO[1] * 4) / 2,
      `${(memBefore / 1e6).toFixed(1)} MB -> ${(memAfter / 1e6).toFixed(1)} MB`);

    // 4. Worker never answers -> 1 s worker timeout fires, falls back to toDataURL in < 3.5 s (zero toBlob calls).
    const beforeHung = await videoWatchState(videoPage);
    await videoPage.eval(`(() => {
      window.__origPostForHung = Worker.prototype.postMessage;
      Worker.prototype.postMessage = function (msg) {
        if (msg && typeof msg.id === "number" && msg.bitmap) {
          try { msg.bitmap.close(); } catch (_) {}
          return;
        }
        return window.__origPostForHung.apply(this, arguments);
      };
      return true;
    })()`);
    let hungChip = false;
    let hungElapsedMs = -1;
    let hungEv = null;
    try {
      const chooserHungP = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === videoPage.sessionId);
      await videoPage.key("a", "KeyA", 65, 1); // Alt-A
      const chooserHung = await chooserHungP.catch(() => null);
      const hungStart = Date.now();
      if (chooserHung) {
        await videoPage.cmd("DOM.setFileInputFiles", {
          backendNodeId: chooserHung.backendNodeId,
          files: [hungPath],
        });
      }
      hungChip = opened && !!chooserHung && (await videoPage.waitFor(
        (t) => t.includes("hung.png") && t.includes("✕"),
        "hung.png attached",
        10000,
      ));
      hungElapsedMs = Date.now() - hungStart;
      await videoPage.key("Enter", "Enter", 13);
      await videoPage.waitGone("✕", 20000);
      hungEv = roomId ? await waitEventInRoom("hung.png", 30000) : null;
    } finally {
      await videoPage.eval(`(() => {
        if (window.__origPostForHung) {
          Worker.prototype.postMessage = window.__origPostForHung;
          delete window.__origPostForHung;
        }
        return true;
      })()`).catch(() => {});
    }
    const afterHung = await videoWatchState(videoPage);
    const hungThumb = hungEv?.content?.info?.thumbnail_info || {};
    ok("video-poster: when Worker never answers, 1 s timeout falls back to toDataURL under 3.5 s with zero toBlob calls",
      hungChip && hungElapsedMs >= 0 && hungElapsedMs < 3500 &&
        hungEv?.content?.msgtype === "m.image" &&
        hungThumb.mimetype === "image/jpeg" && hungThumb.w === 800 && hungThumb.h === 600 &&
        afterHung.toDataUrlCalls > beforeHung.toDataUrlCalls &&
        afterHung.toBlobCalls === 0,
      `chip=${hungChip} elapsed=${hungElapsedMs}ms thumb=${hungThumb.w}x${hungThumb.h} ${hungThumb.mimetype} ` +
        `toDataUrl=${beforeHung.toDataUrlCalls}->${afterHung.toDataUrlCalls} ` +
        `toBlob=${afterHung.toBlobCalls}`);

    // 5. Worker replies `unsupported` -> falls back cleanly to bounded toDataURL (still zero toBlob calls).
    const beforeFallback = await videoWatchState(videoPage);
    await videoPage.eval(`(() => {
      window.__origPostForFallback = Worker.prototype.postMessage;
      Worker.prototype.postMessage = function (msg) {
        if (msg && typeof msg.id === "number" && msg.bitmap) {
          const id = msg.id;
          try { msg.bitmap.close(); } catch (_) {}
          setTimeout(() => {
            this.dispatchEvent(new MessageEvent("message", { data: { id, status: "unsupported" } }));
          }, 0);
          return;
        }
        return window.__origPostForFallback.apply(this, arguments);
      };
      return true;
    })()`);
    let fbChip = false;
    let fbEv = null;
    try {
      const chooser4P = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === videoPage.sessionId);
      await videoPage.key("a", "KeyA", 65, 1); // Alt-A
      const chooser4 = await chooser4P.catch(() => null);
      if (chooser4) {
        await videoPage.cmd("DOM.setFileInputFiles", {
          backendNodeId: chooser4.backendNodeId,
          files: [fallbackPath],
        });
      }
      fbChip = opened && !!chooser4 && (await videoPage.waitFor(
        (t) => t.includes("fallback.png") && t.includes("✕"),
        "fallback.png attached",
        20000,
      ));
      await videoPage.key("Enter", "Enter", 13);
      await videoPage.waitGone("✕", 20000);
      fbEv = roomId ? await waitEventInRoom("fallback.png", 30000) : null;
    } finally {
      await videoPage.eval(`(() => {
        if (window.__origPostForFallback) {
          Worker.prototype.postMessage = window.__origPostForFallback;
          delete window.__origPostForFallback;
        }
        return true;
      })()`).catch(() => {});
    }
    const afterFallback = await videoWatchState(videoPage);
    const fbThumb = fbEv?.content?.info?.thumbnail_info || {};
    ok("video-poster: when Worker replies unsupported, thumbnail encodes via toDataURL with zero toBlob calls",
      fbChip && fbEv?.content?.msgtype === "m.image" &&
        fbThumb.mimetype === "image/jpeg" && fbThumb.w === 800 && fbThumb.h === 600 &&
        afterFallback.toDataUrlCalls > beforeFallback.toDataUrlCalls &&
        afterFallback.toBlobCalls === 0,
      `chip=${fbChip} thumb=${fbThumb.w}x${fbThumb.h} ${fbThumb.mimetype} ` +
        `toDataUrl=${beforeFallback.toDataUrlCalls}->${afterFallback.toDataUrlCalls} ` +
        `toBlob=${afterFallback.toBlobCalls} dataUrlMs=${JSON.stringify(afterFallback.dataUrlTimesMs)}`);
  } finally {
    await genPage.close().catch(() => {});
    await videoPage.close().catch(() => {});
    const bobToken = bobAuth?.access_token;
    if (bobToken) {
      if (roomId) {
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, bobToken, {}).catch(() => {});
      }
      await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
    }
    rmSync(posterDir, { recursive: true, force: true });
  }
}

// --- 5a-6. Browser video playback overlay (Task 235) ---------------------------------

export async function video() {
  const homeserver = new URL(sessionUrl).origin;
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
  const makeSilentWav = (ms = 200) => {
    const rate = 8000;
    const samples = Math.floor((rate * ms) / 1000);
    const buf = Buffer.alloc(44 + samples);
    buf.write("RIFF", 0);
    buf.writeUInt32LE(36 + samples, 4);
    buf.write("WAVEfmt ", 8);
    buf.writeUInt32LE(16, 16);
    buf.writeUInt16LE(1, 20);
    buf.writeUInt16LE(1, 22);
    buf.writeUInt32LE(rate, 24);
    buf.writeUInt32LE(rate, 28);
    buf.writeUInt16LE(1, 32);
    buf.writeUInt16LE(8, 34);
    buf.write("data", 36);
    buf.writeUInt32LE(samples, 40);
    buf.fill(0x80, 44);
    return buf;
  };
  const VIDEO_PLAY_WATCH = `(() => {
    const log = window.__mrVidPlay = {
      plays: [],
      created: [],
      revoked: [],
      resizes: 0,
      syntheticResize: false,
      rafCallbacks: 0,
      mediaFetches: 0,
      holdNext: false,
      held: [],
      titleMutations: 0,
      msgMutations: 0,
      noticeMutations: 0,
      downloads: [],
      tabDefaultPrevented: [],
    };
    const origRaf = window.requestAnimationFrame.bind(window);
    window.requestAnimationFrame = function (cb) {
      return origRaf(function (ts) {
        log.rafCallbacks += 1;
        return cb(ts);
      });
    };
    window.addEventListener("resize", () => {
      if (!log.syntheticResize) log.resizes += 1;
    });
    window.addEventListener("keydown", (e) => {
      if (e.key === "Tab" && !e.ctrlKey && !e.altKey && !e.metaKey) {
        log.tabDefaultPrevented.push(e.defaultPrevented);
      }
    }, false);
    const origAnchorClick = HTMLAnchorElement.prototype.click;
    HTMLAnchorElement.prototype.click = function () {
      if (this.hasAttribute("download")) {
        log.downloads.push({ name: this.getAttribute("download") || "", href: this.getAttribute("href") || "" });
        return;
      }
      return origAnchorClick.call(this);
    };
    const watchNodes = () => {
      const pairs = [
        ["video-title", "titleMutations"],
        ["video-message", "msgMutations"],
        ["video-notice", "noticeMutations"],
      ];
      for (const [id, key] of pairs) {
        const el = document.getElementById(id);
        if (!el || el.__mrObserved) continue;
        el.__mrObserved = true;
        new MutationObserver(() => { log[key] += 1; })
          .observe(el, {
            childList: true,
            characterData: true,
            subtree: true,
            attributes: true,
            attributeFilter: ["hidden"],
          });
      }
    };
    if (document.readyState === "loading") {
      document.addEventListener("DOMContentLoaded", watchNodes, { once: true });
    } else {
      watchNodes();
    }
    const origFetch = window.fetch.bind(window);
    window.fetch = function (input, init) {
      const url = typeof input === "string" ? input : (input && input.url) || "";
      const signal = (init && init.signal) || (input && typeof input === "object" && input.signal) || null;
      if (/\\/media\\/(?:v3\\/)?download\\//.test(url)) {
        log.mediaFetches += 1;
        if (log.holdNext) {
          log.holdNext = false;
          let release;
          const gate = new Promise((resolve) => { release = resolve; });
          const rec = { aborted: !!(signal && signal.aborted), release };
          log.held.push(rec);
          if (signal) {
            signal.addEventListener("abort", () => { rec.aborted = true; }, { once: true });
          }
          return gate.then(() => {
            if (signal && signal.aborted) {
              rec.aborted = true;
              return Promise.reject(new DOMException("Aborted", "AbortError"));
            }
            return origFetch(input, init);
          });
        }
      }
      return origFetch(input, init);
    };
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
      if (this.id === "video-player") {
        const made = log.created.find((c) => c.url === this.src);
        log.plays.push({
          type: made ? made.type : (this.src ? "other" : "none"),
          active: navigator.userActivation ? navigator.userActivation.isActive : null,
        });
      }
      return play.call(this);
    };
  })();`;
  const vidState = (page) => page.eval(`(() => {
    const log = window.__mrVidPlay || {
      plays: [], created: [], revoked: [], resizes: 0, rafCallbacks: 0, mediaFetches: 0, held: [],
      titleMutations: 0, msgMutations: 0, noticeMutations: 0, downloads: [], tabDefaultPrevented: [],
    };
    const overlay = document.getElementById("video-overlay");
    const card = document.getElementById("video-card");
    const titleEl = document.getElementById("video-title");
    const player = document.getElementById("video-player");
    const msg = document.getElementById("video-message");
    const noticeEl = document.getElementById("video-notice");
    const dl = document.getElementById("video-download");
    const ms = navigator.mediaSession;
    const active = document.activeElement;
    const revokedSet = new Set(log.revoked);
    // Not the silent WAV that unlocks playback, nor the room pictures' PNGs (1.6.1: each
    // avatar is an <img> on a blob: URL of its own, kept while it may be shown again).
    const nonSilent = log.created.filter((c) => c.type !== "audio/wav" && c.type !== "image/png");
    const vidUrls = log.created.filter((c) => /^video\\//i.test(c.type));
    const oRect = overlay && !overlay.hidden ? overlay.getBoundingClientRect() : null;
    const cRect = card && overlay && !overlay.hidden ? card.getBoundingClientRect() : null;
    const tRect = titleEl && overlay && !overlay.hidden ? titleEl.getBoundingClientRect() : null;
    return {
      overlayVisible: !!overlay && !overlay.hidden,
      failed: !!overlay && overlay.classList.contains("mr-video-failed"),
      tap: !!overlay && overlay.classList.contains("mr-video-tap"),
      covered: !!overlay && overlay.classList.contains("mr-video-covered"),
      ariaBusy: overlay ? overlay.getAttribute("aria-busy") : null,
      ariaModal: overlay ? overlay.getAttribute("aria-modal") : null,
      ariaHidden: overlay ? overlay.getAttribute("aria-hidden") : null,
      inert: !!overlay && overlay.hasAttribute("inert"),
      activeId: active ? active.id : null,
      focusInOverlay: !!(overlay && active && overlay.contains(active)),
      playerHidden: !!player && player.classList.contains("mr-video-hidden"),
      hasSrc: !!player && player.hasAttribute("src"),
      controls: !!player && player.controls,
      playsInline: !!player && (player.playsInline || player.hasAttribute("playsinline")),
      readyState: player ? player.readyState : 0,
      videoWidth: player ? player.videoWidth : 0,
      videoHeight: player ? player.videoHeight : 0,
      paused: player ? player.paused : true,
      ended: player ? player.ended : false,
      t: player ? player.currentTime : -1,
      loop: !!player && player.loop,
      muted: !!player && player.muted,
      message: msg && !msg.hidden ? (msg.textContent || "") : "",
      downloadVisible: !!dl && !dl.hidden,
      title: ms && ms.metadata ? ms.metadata.title : null,
      artist: ms && ms.metadata ? ms.metadata.artist : null,
      playback: ms ? ms.playbackState : null,
      plays: log.plays,
      videoTypes: vidUrls.map((c) => c.type),
      videoUrlsCreated: vidUrls.length,
      videoUrlsRevoked: vidUrls.filter((c) => revokedSet.has(c.url)).length,
      nonSilentCreated: nonSilent.length,
      nonSilentRevoked: nonSilent.filter((c) => revokedSet.has(c.url)).length,
      resizes: log.resizes,
      rafCallbacks: log.rafCallbacks,
      mediaFetches: log.mediaFetches,
      heldCount: log.held.length,
      heldAborted: log.held.map((h) => h.aborted),
      overlayTitle: titleEl ? (titleEl.textContent || "") : "",
      overlayNotice: noticeEl && !noticeEl.hidden ? (noticeEl.textContent || "") : "",
      titleMutations: log.titleMutations,
      msgMutations: log.msgMutations,
      noticeMutations: log.noticeMutations,
      downloads: log.downloads,
      tabDefaultPrevented: log.tabDefaultPrevented,
      scrollX: window.scrollX,
      scrollY: window.scrollY,
      overlayRect: oRect ? { top: oRect.top, left: oRect.left, right: oRect.right, bottom: oRect.bottom } : null,
      cardRect: cRect ? { top: cRect.top, left: cRect.left, right: cRect.right, bottom: cRect.bottom } : null,
      titleRect: tRect ? { top: tRect.top, left: tRect.left, right: tRect.right, bottom: tRect.bottom } : null,
    };
  })()`);
  const waitVid = async (page, pred, timeout = 15000) => {
    const end = Date.now() + timeout;
    let s = null;
    while (Date.now() < end) {
      s = await vidState(page).catch(() => null);
      if (s && pred(s)) return s;
      await sleep(100);
    }
    return s;
  };
  // Of the videos' blob URLs, those made after the first `since`: how many, and how many
  // of them are revoked. A download's own URL, made before, is revoked a minute after it,
  // whenever that falls, so counts over all of them would not tell.
  const videoBlobsSince = (page, since) => page.eval(`(() => {
    const log = window.__mrVidPlay;
    if (!log) return null;
    const revoked = new Set(log.revoked);
    const made = log.created.filter((c) => /^video\\//i.test(c.type)).slice(${since});
    return { made: made.length, revoked: made.filter((c) => revoked.has(c.url)).length };
  })()`);
  const waitVideoBlobsSince = async (page, since, pred, timeout = 5000) => {
    const end = Date.now() + timeout;
    let b = null;
    while (Date.now() < end) {
      b = await videoBlobsSince(page, since).catch(() => null);
      if (b && pred(b)) return b;
      await sleep(100);
    }
    return b;
  };
  // Task 235d (B1): force `count` real app draw()/VideoOut::sync() frames via window
  // resize (`shell.ask_frame()`) and count executed requestAnimationFrame callbacks so
  // live-region dedupe checks never pass on an idle screen.
  const forceSteadyFrames = async (page, count = 2) => {
    const start = (await vidState(page)).rafCallbacks;
    for (let i = 1; i <= count; i++) {
      await page.eval(`(() => {
        window.__mrVidPlay.syntheticResize = true;
        try { window.dispatchEvent(new Event("resize")); }
        finally { window.__mrVidPlay.syntheticResize = false; }
      })()`);
      await waitVid(page, (s) => s.rafCallbacks >= start + i, 2000);
    }
    return (await vidState(page)).rafCallbacks - start;
  };
  const selectMsg = async (page, needle) => {
    await page.key("2", "Digit2", 50, 1); // Alt-2 -> timeline
    await sleep(100);
    await page.key("End", "End", 35);
    await sleep(100);
    const pos = await page.find(needle);
    if (!pos) return false;
    await page.click(pos[0], pos[1]);
    return true;
  };

  let bobAuth = null;
  let roomId = null;
  const genPage = await Page.open("vid-play-gen", "about:blank", 640, 480, "dark");
  const deskPage = await Page.open("video-desktop", null, 1280, 800, "dark");
  const phonePage = await Page.open("video-phone", null, 390, 844, "dark");
  try {
    const webmB64 = await genPage.eval(`(async () => {
      const c = document.createElement("canvas");
      c.width = 320;
      c.height = 240;
      const ctx = c.getContext("2d");
      const paint = (i) => {
        ctx.fillStyle = i % 2 === 0 ? "#24476b" : "#c85a32";
        ctx.fillRect(0, 0, c.width, c.height);
        ctx.fillStyle = "#f4f1ea";
        ctx.fillRect(20 + (i * 12) % 200, 60, 80, 80);
      };
      paint(0);
      const stream = c.captureStream(15);
      const mime = MediaRecorder.isTypeSupported("video/webm;codecs=vp8")
        ? "video/webm;codecs=vp8"
        : "video/webm";
      const rec = new MediaRecorder(stream, { mimeType: mime });
      const chunks = [];
      rec.ondataavailable = (e) => { if (e.data && e.data.size > 0) chunks.push(e.data); };
      const stopped = new Promise((resolve) => { rec.onstop = resolve; });
      rec.start();
      for (let i = 1; i <= 28; i++) {
        await new Promise((r) => setTimeout(r, 100));
        paint(i);
      }
      rec.stop();
      await stopped;
      stream.getTracks().forEach((t) => t.stop());
      const buf = new Uint8Array(await new Blob(chunks, { type: "video/webm" }).arrayBuffer());
      let bin = "";
      for (let i = 0; i < buf.length; i++) bin += String.fromCharCode(buf[i]);
      return btoa(bin);
    })()`);
    await genPage.close().catch(() => {});
    const webmBytes = Buffer.from(webmB64 || "", "base64");

    // Generate a real H.264/AAC QuickTime .mov (ftypqt  ) when ffmpeg + libx264 are present,
    // so we prove Chromium (where canPlayType("video/quicktime") === "") plays it via the
    // video/mp4 Blob fallback.
    let movBytes = null;
    const movDir = mkdtempSync(join(tmpdir(), "mr-smoke-mov-"));
    try {
      const movPath = join(movDir, "clip.mov");
      execFileSync("ffmpeg", [
        "-y", "-hide_banner", "-loglevel", "error",
        "-f", "lavfi", "-i", "testsrc2=size=320x240:rate=15:duration=2.0",
        "-f", "lavfi", "-i", "anullsrc=r=44100:cl=mono",
        "-t", "2.0",
        "-c:v", "libx264", "-pix_fmt", "yuv420p", "-profile:v", "baseline", "-movflags", "+faststart",
        "-c:a", "aac", "-shortest",
        "-f", "mov", movPath,
      ], { stdio: "ignore", timeout: 20000 });
      const buf = readFileSync(movPath);
      if (buf.length > 256 && buf.subarray(4, 12).toString("ascii") === "ftypqt  ") {
        movBytes = buf;
      }
    } catch (_) {
      movBytes = null;
    } finally {
      rmSync(movDir, { recursive: true, force: true });
    }

    // 10e: watch room name and every video fixture file name in the console privacy sweep.
    noted.named(
      "name",
      "Video Play Room",
      "demo-clip.webm",
      "bridge-gif.webm",
      "clip.mov",
      "broken.webm",
      "no-track.bin",
      "legacy.avi",
      "slow-cancel.webm",
      "phone-big.webm",
      "giant.webm",
    );

    noted.secret("password", "bobpass");
    bobAuth = (await cs("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user: "bob" },
      password: "bobpass",
      initial_device_display_name: "smoke video setup",
    })).json;
    const bobToken = bobAuth?.access_token;
    noted.answered(bobAuth);
    const created = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Video Play Room",
      preset: "private_chat",
    });
    roomId = created.json?.room_id;
    if (roomId) noted.named("room", roomId);

    const uploadEncryptedVideo = async (txn, filename, bytes, info) => {
      const keyBytes = randomBytes(32);
      const ivBytes = Buffer.concat([randomBytes(8), Buffer.alloc(8)]);
      const cipher = createCipheriv("aes-256-ctr", keyBytes, ivBytes);
      const ciphertext = Buffer.concat([cipher.update(bytes), cipher.final()]);
      const up = await cs("POST", `/_matrix/media/v3/upload?filename=${encodeURIComponent(filename)}`,
        bobToken, ciphertext, "application/octet-stream");
      const mxc = up.json?.content_uri;
      if (mxc) noted.named("medium", mxc.replace(/^mxc:\/\/[^/]+\//, ""));
      noted.secret("key", b64url(keyBytes));
      return cs("PUT",
        `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/send/m.room.message/${txn}`,
        bobToken, {
          msgtype: "m.video",
          body: filename,
          file: {
            url: mxc,
            key: { kty: "oct", key_ops: ["encrypt", "decrypt"], alg: "A256CTR", k: b64url(keyBytes), ext: true },
            iv: b64std(ivBytes),
            hashes: { sha256: b64std(createHash("sha256").update(ciphertext).digest()) },
            v: "v2",
          },
          info,
        });
    };

    const corruptWebm = Buffer.concat([
      Buffer.from([0x1a, 0x45, 0xdf, 0xa3, 0x9f, 0x42, 0x82, 0x84]),
      Buffer.from("webm-not-a-valid-stream-at-all"),
    ]);
    const audioOnlyWav = makeSilentWav(250);
    const sentGood = roomId && webmBytes.length > 256
      ? await uploadEncryptedVideo("vid-good", "demo-clip.webm", webmBytes, {
        mimetype: "video/webm", size: webmBytes.length, w: 320, h: 240,
      }) : { ok: false };
    // As a bridge sends a GIF: a video with its mark.
    const sentGif = roomId && webmBytes.length > 256
      ? await uploadEncryptedVideo("vid-gif", "bridge-gif.webm", webmBytes, {
        mimetype: "video/webm", size: webmBytes.length, w: 320, h: 240, "fi.mau.gif": true,
      }) : { ok: false };
    const sentMov = !movBytes ? { ok: true }
      : (roomId ? await uploadEncryptedVideo("vid-mov", "clip.mov", movBytes, {
        mimetype: "video/quicktime", size: movBytes.length, w: 320, h: 240,
      }) : { ok: false });
    const sentBad = roomId ? await uploadEncryptedVideo("vid-bad", "broken.webm", corruptWebm, {
      mimetype: "video/webm", size: corruptWebm.length,
    }) : { ok: false };
    const sentAudioOnly = roomId ? await uploadEncryptedVideo("vid-zero", "no-track.bin", audioOnlyWav, {
      size: audioOnlyWav.length,
    }) : { ok: false };
    // 10c: upload VALID WebM bytes labelled video/x-msvideo so removing the pre-fetch refusal
    // would actually fetch and decode the clip instead of failing on sniff.
    const sentAvi = roomId && webmBytes.length > 256
      ? await uploadEncryptedVideo("vid-avi", "legacy.avi", webmBytes, {
        mimetype: "video/x-msvideo", size: webmBytes.length,
      }) : { ok: false };
    const sentSlow = roomId && webmBytes.length > 256
      ? await uploadEncryptedVideo("vid-slow", "slow-cancel.webm", webmBytes, {
        mimetype: "video/webm", size: webmBytes.length, w: 320, h: 240,
      }) : { ok: false };
    const sentPhoneBig = roomId ? await uploadEncryptedVideo("vid-pbig", "phone-big.webm", Buffer.from("x"), {
      mimetype: "video/webm", size: 150_000_000,
    }) : { ok: false };
    const sentGiant = roomId ? await uploadEncryptedVideo("vid-giant", "giant.webm", Buffer.from("x"), {
      mimetype: "video/webm", size: 300_000_000,
    }) : { ok: false };
    ok("video: encrypted video fixtures posted to test room",
      !!(sentGood.ok && sentGif.ok && sentMov.ok && sentBad.ok && sentAudioOnly.ok && sentAvi.ok && sentSlow.ok && sentPhoneBig.ok && sentGiant.ok),
      `webm=${webmBytes.length} B mov=${movBytes ? movBytes.length : "none"}`);

    const loginAndOpen = async (page) => {
      await page.navigate(sessionUrl);
      await page.waitText("Log in to Matrix", 60000);
      await page.clearField();
      await page.type(homeserver);
      await page.key("Tab", "Tab", 9);
      await page.type("bob");
      await page.key("Tab", "Tab", 9);
      await page.type("bobpass");
      await page.key("Enter", "Enter", 13);
      await page.waitFor((t) => isSyncedScreen(t), "synced session for video", 60000);
      // What bob's account puts over everything by itself (OFFERS) goes away first,
      // or it takes the room filter's keys.
      await afterLogin(page, "bob");
      const sess = await page.eval(`(() => {
        let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
        return { r, p: localStorage.getItem('mr.passphrase') };
      })()`);
      if (sess?.r) {
        noted.kept(sess.r);
      }
      if (sess?.p) noted.secret("passphrase", sess.p);
      await page.key("k", "KeyK", 75, 2);
      await page.type("video play");
      await page.waitFor(
        (t) => t.split("\n").slice(3).some((l) => l.slice(0, 24).toLowerCase().includes("video play")),
        "filtered video play room",
        15000,
      );
      await page.key("Enter", "Enter", 13);
      await page.waitFor(
        (t) => t.split("\n").slice(0, 3).some((l) => l.includes("Video Play Room")),
        "opened video play room",
        15000,
      );
      await page.waitText("giant.webm", 15000);
    };

    // Desktop checks.
    await deskPage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: VIDEO_PLAY_WATCH });
    await loginAndOpen(deskPage);

    // 10a: select demo-clip.webm and open its message menu -> offers "Play video" and
    // "Download original" (never "View picture").
    await deskPage.key("2", "Digit2", 50, 1);
    await sleep(150);
    for (let i = 0; i < 12; i++) {
      await deskPage.key("ArrowUp", "ArrowUp", 38);
      await sleep(40);
    }
    await deskPage.key("m", "KeyM", 77, 0, "m");
    const menuUp = await deskPage.waitFor(
      (t) => t.includes("Play video") && t.includes("Download original"),
      "video message menu",
      5000,
    );
    const menuText = await deskPage.text();
    ok("video: message context menu offers Play video and Download original (not View picture)",
      !!menuUp && menuText.includes("Play video") && menuText.includes("Download original") &&
        !menuText.includes("View picture"),
      `menuUp=${!!menuUp}`);
    await deskPage.key("Escape", "Escape", 27);
    await sleep(150);

    // Open demo-clip.webm with `o` -> unlocks synchronously in gesture, decrypts, decodes 320x240, plays.
    await deskPage.key("o", "KeyO", 79, 0, "o");
    const playing = await waitVid(deskPage,
      (s) => s.overlayVisible && !s.playerHidden && s.videoWidth === 320 && s.videoHeight === 240 && (s.t > 0 || s.ended),
      15000);
    const unlockPlay = playing?.plays?.[0];
    const realPlay = playing?.plays?.find((p) => p.type === "video/webm");
    ok("video: unlocks in gesture, opens over chat with controls/playsinline, decodes and plays encrypted WebM",
      !!playing && playing.overlayVisible && !playing.playerHidden && !playing.failed &&
        playing.controls && playing.playsInline &&
        playing.videoWidth === 320 && playing.videoHeight === 240 && (playing.t > 0 || playing.ended) &&
        unlockPlay?.type === "audio/wav" && unlockPlay?.active === true && !!realPlay,
      JSON.stringify({
        vis: playing?.overlayVisible, hidden: playing?.playerHidden,
        dims: `${playing?.videoWidth}x${playing?.videoHeight}`, t: playing?.t, ended: playing?.ended,
        unlock: unlockPlay, real: realPlay,
      }));
    ok("video: Media Session exposes only generic Video / matrix-rat metadata",
      playing?.title === "Video" && playing?.artist === "matrix-rat",
      `title=${playing?.title} artist=${playing?.artist}`);

    // Finding #7 + N2: #video-player gets focus when visible, Tab stays native (not
    // preventDefault'd, so Chromium's <video controls> buttons stay keyboard-reachable),
    // and focusin pulls focus back into #video-overlay when focus escapes outside it.
    await deskPage.eval(`window.__mrVidPlay.tabDefaultPrevented = [];`);
    await deskPage.key("Tab", "Tab", 9);
    await sleep(60);
    const afterFirstTab = await vidState(deskPage);
    // Focus leaving the overlay forward lands on #video-close; after Shift+Tab, on #video-download.
    const reclaimedFwd = await deskPage.eval(`(() => {
      const term = document.getElementById("term");
      term.tabIndex = 0;
      term.focus();
      const id = document.activeElement ? document.activeElement.id : null;
      term.removeAttribute("tabindex");
      return id;
    })()`);
    await deskPage.key("Tab", "Tab", 9, 8); // Shift+Tab records reverse direction natively
    await sleep(40);
    const reclaimedBack = await deskPage.eval(`(() => {
      const term = document.getElementById("term");
      term.tabIndex = 0;
      term.focus();
      const id = document.activeElement ? document.activeElement.id : null;
      term.removeAttribute("tabindex");
      return id;
    })()`);
    const tabFlags = (await vidState(deskPage)).tabDefaultPrevented;
    await deskPage.eval(`document.getElementById("video-player")?.focus();`);
    await sleep(40);
    ok("video: focuses #video-player, keeps Tab native for <video controls>, and reclaims escaped focus via focusin",
      playing?.activeId === "video-player" &&
        tabFlags.length >= 2 && tabFlags.every((p) => p === false) &&
        afterFirstTab.focusInOverlay &&
        reclaimedFwd === "video-close" &&
        reclaimedBack === "video-download",
      JSON.stringify({
        initial: playing?.activeId, afterFirstTab: afterFirstTab.activeId,
        tabFlags, reclaimedFwd, reclaimedBack,
      }));

    // Help popup over video marks overlay aria-modal=false, aria-hidden=true, inert and blurs it.
    await deskPage.key("F1", "F1", 112);
    const covered = await waitVid(deskPage, (s) => s.covered && s.inert, 5000);
    await deskPage.key("Escape", "Escape", 27);
    const uncovered = await waitVid(deskPage, (s) => !s.covered && !s.inert, 5000);
    ok("video: covering modal sets aria-modal=false, aria-hidden=true, inert and restores focus on close",
      !!covered && covered.covered && covered.ariaModal === "false" && covered.ariaHidden === "true" &&
        covered.inert && !covered.focusInOverlay &&
        !!uncovered && !uncovered.covered && uncovered.ariaModal === "true" &&
        uncovered.ariaHidden === null && !uncovered.inert && uncovered.activeId === "video-player",
      JSON.stringify({
        cov: covered && { modal: covered.ariaModal, hidden: covered.ariaHidden, inert: covered.inert, inOv: covered.focusInOverlay },
        unc: uncovered && { modal: uncovered.ariaModal, hidden: uncovered.ariaHidden, inert: uncovered.inert, active: uncovered.activeId },
      }));

    // 10b: visibilitychange(hidden) pauses an actively playing clip (require before === false).
    const pausedOnHide = await deskPage.eval(`(async () => {
      const p = document.getElementById("video-player");
      if (p.ended || p.paused || p.currentTime > 1.8) {
        p.currentTime = 0;
        await p.play();
      }
      const before = p.paused;
      Object.defineProperty(document, "hidden", { configurable: true, get: () => true });
      document.dispatchEvent(new Event("visibilitychange"));
      const after = p.paused;
      delete document.hidden;
      document.dispatchEvent(new Event("visibilitychange"));
      return { before, after, ended: p.ended, overlayOpen: !document.getElementById("video-overlay").hidden };
    })()`);
    ok("video: pauses actively playing clip on visibilitychange(hidden) and keeps overlay open",
      pausedOnHide.before === false && pausedOnHide.after === true && pausedOnHide.overlayOpen === true,
      JSON.stringify(pausedOnHide));

    // Esc closes overlay, stops playback, revokes blob URL, clears Media Session, 0 resize events (#5).
    const beforeEsc = await vidState(deskPage);
    await deskPage.key("Escape", "Escape", 27);
    const afterEsc = await waitVid(deskPage,
      (s) => !s.overlayVisible && !s.hasSrc && s.videoUrlsCreated === s.videoUrlsRevoked, 8000);
    await sleep(150);
    const afterEscSettled = await vidState(deskPage);
    ok("video: Esc closes overlay, clears src, revokes blob URL, clears Media Session, 0 resizes, scroll (0,0)",
      !!afterEsc && !afterEsc.overlayVisible && !afterEsc.hasSrc &&
        afterEsc.videoUrlsCreated === 1 && afterEsc.videoUrlsRevoked === 1 &&
        afterEsc.title === null && afterEsc.scrollX === 0 && afterEsc.scrollY === 0 &&
        afterEscSettled.resizes === beforeEsc.resizes,
      JSON.stringify({
        vis: afterEsc?.overlayVisible, src: afterEsc?.hasSrc,
        made: afterEsc?.videoUrlsCreated, rev: afterEsc?.videoUrlsRevoked,
        title: afterEsc?.title, resizes: [beforeEsc.resizes, afterEscSettled.resizes],
        scroll: [afterEsc?.scrollX, afterEsc?.scrollY],
      }));

    // Reopen and close via Close button (0 resizes).
    const beforeBtn = await vidState(deskPage);
    await deskPage.key("o", "KeyO", 79, 0, "o");
    await waitVid(deskPage, (s) => s.overlayVisible && !s.playerHidden, 12000);
    await deskPage.eval(`document.getElementById("video-close").click()`);
    const afterBtn = await waitVid(deskPage,
      (s) => !s.overlayVisible && !s.hasSrc && s.videoUrlsRevoked === s.videoUrlsCreated, 8000);
    ok("video: Close button stops playback and revokes blob URL without resize",
      !!afterBtn && !afterBtn.overlayVisible && !afterBtn.hasSrc &&
        afterBtn.videoUrlsCreated === beforeBtn.videoUrlsCreated + 1 &&
        afterBtn.videoUrlsRevoked === afterBtn.videoUrlsCreated &&
        afterBtn.resizes === beforeBtn.resizes,
      JSON.stringify({ made: afterBtn?.videoUrlsCreated, rev: afterBtn?.videoUrlsRevoked, resizes: [beforeBtn.resizes, afterBtn?.resizes] }));

    // Reopen: drag starting on #video-title and released on backdrop MUST NOT close (#8);
    // genuine click directly on backdrop closes and revokes blob URL.
    const beforeBackdrop = await vidState(deskPage);
    await deskPage.key("o", "KeyO", 79, 0, "o");
    const openForBackdrop = await waitVid(deskPage,
      (s) => s.overlayVisible && !s.playerHidden && !!s.overlayRect && !!s.titleRect, 12000);
    let stayedOpenAfterDrag = false;
    if (openForBackdrop?.overlayRect && openForBackdrop?.titleRect) {
      const tx = (openForBackdrop.titleRect.left + openForBackdrop.titleRect.right) / 2;
      const ty = (openForBackdrop.titleRect.top + openForBackdrop.titleRect.bottom) / 2;
      const bx = openForBackdrop.overlayRect.left + 2;
      const by = openForBackdrop.overlayRect.top + 2;
      await deskPage.cmd("Input.dispatchMouseEvent", { type: "mouseMoved", x: tx, y: ty });
      await deskPage.mouse("mousePressed", tx, ty, { buttons: 1 });
      await deskPage.cmd("Input.dispatchMouseEvent", { type: "mouseMoved", x: bx, y: by, buttons: 1 });
      await deskPage.mouse("mouseReleased", bx, by);
      await sleep(200);
      const mid = await vidState(deskPage);
      stayedOpenAfterDrag = !!(mid.overlayVisible && mid.hasSrc);
      await deskPage.click(bx, by);
    }
    const afterBackdrop = await waitVid(deskPage,
      (s) => !s.overlayVisible && !s.hasSrc && s.videoUrlsRevoked === s.videoUrlsCreated, 8000);
    ok("video: drag from card title to backdrop stays open; direct backdrop click closes and revokes URL",
      stayedOpenAfterDrag && !!afterBackdrop && !afterBackdrop.overlayVisible && !afterBackdrop.hasSrc &&
        afterBackdrop.videoUrlsCreated === beforeBackdrop.videoUrlsCreated + 1 &&
        afterBackdrop.videoUrlsRevoked === afterBackdrop.videoUrlsCreated,
      JSON.stringify({ stayedOpenAfterDrag, made: afterBackdrop?.videoUrlsCreated, rev: afterBackdrop?.videoUrlsRevoked }));

    // Finding #2: real H.264/AAC QuickTime .mov (ftypqt  ) plays in Chromium via video/mp4 fallback
    // even though canPlayType("video/quicktime") returns "".
    if (movBytes) {
      const qtSupport = await deskPage.eval(`document.getElementById("video-player").canPlayType("video/quicktime")`);
      const beforeMov = await vidState(deskPage);
      await selectMsg(deskPage, "clip.mov");
      const movPlaying = await waitVid(deskPage,
        (s) => s.overlayVisible && !s.playerHidden && s.videoWidth === 320 && s.videoHeight === 240 && (s.t > 0 || s.ended),
        15000);
      const lastType = movPlaying?.videoTypes?.[movPlaying.videoTypes.length - 1];
      await deskPage.key("Escape", "Escape", 27);
      const afterMov = await waitVid(deskPage,
        (s) => !s.overlayVisible && !s.hasSrc && s.videoUrlsRevoked === s.videoUrlsCreated, 8000);
      ok("video: H.264 QuickTime .mov (ftypqt) plays via video/mp4 fallback when canPlayType(quicktime) is empty",
        qtSupport === "" && !!movPlaying && !movPlaying.failed &&
          movPlaying.videoWidth === 320 && movPlaying.videoHeight === 240 &&
          lastType === "video/mp4" &&
          !!afterMov && afterMov.videoUrlsCreated === beforeMov.videoUrlsCreated + 1 &&
          afterMov.videoUrlsRevoked === afterMov.videoUrlsCreated &&
          afterMov.resizes === beforeMov.resizes,
        JSON.stringify({
          qtSupport, lastType, dims: `${movPlaying?.videoWidth}x${movPlaying?.videoHeight}`,
          t: movPlaying?.t, failed: movPlaying?.failed, msg: movPlaying?.message,
        }));
    } else {
      ok("video: H.264 QuickTime .mov (ftypqt) fixture generated with ffmpeg/libx264", false,
        "ffmpeg with libx264 is missing or failed to generate a QuickTime .mov fixture");
    }

    // Corrupt WebM -> runtime decode error -> clear message + focused Download original, no black box, URL revoked.
    const beforeBad = await vidState(deskPage);
    await selectMsg(deskPage, "broken.webm");
    const badState = await waitVid(deskPage, (s) => s.overlayVisible && s.failed, 12000);
    // N3 + B1: force real draw()/sync() frames while displaying non-empty Failed card text
    // and verify #video-title, #video-message, and #video-notice are NOT rewritten.
    const failMutBefore = {
      title: badState?.titleMutations ?? 0,
      msg: badState?.msgMutations ?? 0,
      notice: badState?.noticeMutations ?? 0,
    };
    const failFrames = await forceSteadyFrames(deskPage, 2);
    const failMutAfterState = await vidState(deskPage);
    ok("video: corrupt video shows clear message and focused Download original (never black box) and revokes URL",
      !!badState && badState.failed && badState.playerHidden && !badState.hasSrc &&
        badState.downloadVisible && badState.activeId === "video-download" &&
        badState.message.includes("Download original") &&
        badState.videoUrlsCreated === beforeBad.videoUrlsCreated + 1 &&
        badState.videoUrlsRevoked === badState.videoUrlsCreated,
      JSON.stringify({
        failed: badState?.failed, hidden: badState?.playerHidden, src: badState?.hasSrc,
        active: badState?.activeId, msg: badState?.message,
        made: badState?.videoUrlsCreated, rev: badState?.videoUrlsRevoked,
      }));
    ok("video: live regions (#video-title, #video-message, #video-notice) stay quiet across forced frames on Failed card",
      failFrames >= 2 && failMutBefore.title > 0 && failMutBefore.msg > 0 &&
        badState?.overlayTitle === "broken.webm" &&
        failMutAfterState.titleMutations === failMutBefore.title &&
        failMutAfterState.msgMutations === failMutBefore.msg &&
        failMutAfterState.noticeMutations === failMutBefore.notice,
      JSON.stringify({
        frames: failFrames,
        before: failMutBefore,
        after: {
          title: failMutAfterState.titleMutations,
          msg: failMutAfterState.msgMutations,
          notice: failMutAfterState.noticeMutations,
        },
        msgLen: badState?.message?.length ?? 0,
      }));
    await deskPage.key("Escape", "Escape", 27);
    await waitVid(deskPage, (s) => !s.overlayVisible, 5000);

    // Audio-only WAV masquerading as m.video (0x0 videoWidth/videoHeight) -> rejected as unsupported, never black box.
    const beforeZero = await vidState(deskPage);
    await selectMsg(deskPage, "no-track.bin");
    const zeroState = await waitVid(deskPage, (s) => s.overlayVisible && s.failed, 12000);
    ok("video: audio-only 0x0 decode rejected with clear message (no black box) and URL revoked",
      !!zeroState && zeroState.failed && zeroState.playerHidden && !zeroState.hasSrc &&
        zeroState.downloadVisible && zeroState.message.includes("Download original") &&
        zeroState.nonSilentCreated === beforeZero.nonSilentCreated + 1 &&
        zeroState.nonSilentRevoked === zeroState.nonSilentCreated,
      JSON.stringify({
        failed: zeroState?.failed, hidden: zeroState?.playerHidden, src: zeroState?.hasSrc,
        made: zeroState?.nonSilentCreated, rev: zeroState?.nonSilentRevoked, msg: zeroState?.message,
      }));
    await deskPage.key("Escape", "Escape", 27);
    await waitVid(deskPage, (s) => !s.overlayVisible, 5000);

    // 10c: valid WebM bytes labelled video/x-msvideo -> refused BEFORE fetch (0 media fetches, 0 new blobs).
    const beforeAvi = await vidState(deskPage);
    await selectMsg(deskPage, "legacy.avi");
    const aviState = await waitVid(deskPage, (s) => s.overlayVisible && s.failed, 8000);
    ok("video: valid WebM labelled AVI is refused before fetch (0 media fetches, 0 video blobs)",
      !!aviState && aviState.failed && aviState.playerHidden && aviState.downloadVisible &&
        aviState.message.includes("AVI") &&
        aviState.mediaFetches === beforeAvi.mediaFetches &&
        aviState.videoUrlsCreated === beforeAvi.videoUrlsCreated,
      `msg=${aviState?.message} fetches=${aviState?.mediaFetches}/${beforeAvi.mediaFetches} blobs=${aviState?.videoUrlsCreated}/${beforeAvi.videoUrlsCreated}`);
    await deskPage.key("Escape", "Escape", 27);
    await waitVid(deskPage, (s) => !s.overlayVisible, 5000);

    // 10d: closing during an in-flight delayed fetch aborts AbortSignal, releases element, and late release does not reopen.
    const beforeCancel = await vidState(deskPage);
    await deskPage.eval(`window.__mrVidPlay.holdNext = true;`);
    await selectMsg(deskPage, "slow-cancel.webm");
    const loadingState = await waitVid(deskPage,
      (s) => s.overlayVisible && !s.failed && s.playerHidden && s.ariaBusy === "true" &&
        s.overlayTitle === "slow-cancel.webm" && s.heldCount === beforeCancel.heldCount + 1,
      10000);
    // N1 + N3 + B1: while Loading, Download original is hidden, `s` starts no second fetch,
    // and non-empty title/"Loading video…" text is not rewritten across forced draw frames.
    await deskPage.key("s", "KeyS", 83);
    const loadMutBefore = await vidState(deskPage);
    const loadFrames = await forceSteadyFrames(deskPage, 2);
    const loadMutAfter = await vidState(deskPage);
    ok("video: while loading Download original is hidden, s starts no parallel fetch, and live regions stay quiet across forced frames",
      !!loadingState && !loadingState.downloadVisible &&
        loadingState.message.includes("Loading video") &&
        loadFrames >= 2 &&
        loadMutAfter.mediaFetches === loadingState.mediaFetches &&
        loadMutAfter.downloads.length === beforeCancel.downloads.length &&
        loadMutAfter.titleMutations === loadMutBefore.titleMutations &&
        loadMutAfter.msgMutations === loadMutBefore.msgMutations &&
        loadMutAfter.noticeMutations === loadMutBefore.noticeMutations,
      JSON.stringify({
        dl: loadingState?.downloadVisible, msg: loadingState?.message, frames: loadFrames,
        fetches: [loadingState?.mediaFetches, loadMutAfter.mediaFetches],
        muts: [
          [loadMutBefore.titleMutations, loadMutAfter.titleMutations],
          [loadMutBefore.msgMutations, loadMutAfter.msgMutations],
          [loadMutBefore.noticeMutations, loadMutAfter.noticeMutations],
        ],
      }));
    await deskPage.key("Escape", "Escape", 27);
    const afterCancel = await waitVid(deskPage,
      (s) => !s.overlayVisible && !s.hasSrc && s.heldAborted[s.heldAborted.length - 1] === true,
      8000);
    await deskPage.eval(`const h = window.__mrVidPlay.held; if (h.length) h[h.length - 1].release();`);
    await sleep(350);
    const afterLate = await vidState(deskPage);
    ok("video: Esc while loading aborts in-flight fetch, releases src, and ignores late completion",
      !!loadingState && loadingState.activeId === "video-close" &&
        !!afterCancel && !afterCancel.overlayVisible && !afterCancel.hasSrc &&
        afterCancel.heldAborted[afterCancel.heldAborted.length - 1] === true &&
        !afterLate.overlayVisible && !afterLate.hasSrc &&
        afterLate.videoUrlsCreated === beforeCancel.videoUrlsCreated &&
        afterLate.nonSilentCreated === beforeCancel.nonSilentCreated &&
        afterLate.resizes === beforeCancel.resizes,
      JSON.stringify({
        loadActive: loadingState?.activeId, loadBusy: loadingState?.ariaBusy,
        aborted: afterCancel?.heldAborted, lateVis: afterLate.overlayVisible,
        lateSrc: afterLate.hasSrc, blobs: [beforeCancel.videoUrlsCreated, afterLate.videoUrlsCreated],
      }));

    // Finding #1: over desktop cap (300 MB > 250 MB) -> refused before fetch, Download original hidden, advises terminal app.
    const beforeGiant = await vidState(deskPage);
    await selectMsg(deskPage, "giant.webm");
    const giantState = await waitVid(deskPage, (s) => s.overlayVisible && s.failed, 8000);
    ok("video: over desktop cap (300 MB) refused before fetch, hides Download original, advises terminal app",
      !!giantState && giantState.failed && giantState.playerHidden && !giantState.downloadVisible &&
        giantState.activeId === "video-close" &&
        giantState.message.includes("too large") && giantState.message.includes("terminal app") &&
        !giantState.message.includes("Download original") &&
        giantState.mediaFetches === beforeGiant.mediaFetches &&
        giantState.videoUrlsCreated === beforeGiant.videoUrlsCreated,
      `msg=${giantState?.message} dl=${giantState?.downloadVisible} active=${giantState?.activeId} fetches=${giantState?.mediaFetches}/${beforeGiant.mediaFetches}`);
    await deskPage.key("Escape", "Escape", 27);
    await waitVid(deskPage, (s) => !s.overlayVisible, 5000);

    // N1: while Playing, Download original / `s` saves from the already-loaded Blob with
    // zero extra media fetch (and notice live region stays quiet on steady frames once shown).
    await selectMsg(deskPage, "demo-clip.webm");
    const playForDl = await waitVid(deskPage,
      (s) => s.overlayVisible && !s.failed && !s.playerHidden && s.videoWidth === 320, 15000);
    const fetchesBeforeDl = playForDl?.mediaFetches ?? -1;
    const dlsBefore = playForDl?.downloads?.length ?? 0;
    await deskPage.key("s", "KeyS", 83);
    const afterDl = await waitVid(
      deskPage,
      (s) => s.downloads.length === dlsBefore + 1 && s.noticeMutations > 0,
      5000,
    );
    await sleep(60);
    const noticeBefore = await vidState(deskPage);
    const noticeFrames = await forceSteadyFrames(deskPage, 2);
    const afterDlSteady = await vidState(deskPage);
    const dlRec = afterDl?.downloads?.[dlsBefore];
    ok("video: Download original while playing saves from existing Blob with zero extra fetch (and quiet notice across forced frames)",
      !!playForDl && !!afterDl &&
        noticeFrames >= 2 &&
        afterDlSteady.mediaFetches === fetchesBeforeDl &&
        dlRec?.name === "demo-clip.webm" &&
        dlRec?.href?.startsWith("blob:") &&
        noticeBefore.noticeMutations > 0 &&
        noticeBefore.overlayNotice.includes("Downloading demo-clip.webm") &&
        afterDlSteady.titleMutations === noticeBefore.titleMutations &&
        afterDlSteady.msgMutations === noticeBefore.msgMutations &&
        afterDlSteady.noticeMutations === noticeBefore.noticeMutations,
      JSON.stringify({
        frames: noticeFrames,
        fetches: [fetchesBeforeDl, afterDlSteady.mediaFetches],
        dlRec,
        muts: [
          [noticeBefore.titleMutations, afterDlSteady.titleMutations],
          [noticeBefore.msgMutations, afterDlSteady.msgMutations],
          [noticeBefore.noticeMutations, afterDlSteady.noticeMutations],
        ],
      }));
    await deskPage.key("Escape", "Escape", 27);
    await waitVid(deskPage, (s) => !s.overlayVisible && !s.hasSrc, 5000);

    // A bridge's GIF plays over and over in silence (from the gallery too, below).
    const gifPlays = (s) => s.overlayVisible && !s.failed && !s.playerHidden && s.videoWidth === 320 && s.t > 0;
    await selectMsg(deskPage, "bridge-gif.webm");
    const chatGif = await waitVid(deskPage, gifPlays, 15000);
    ok("video: a bridge's GIF (fi.mau.gif) loops in silence, played from the chat",
      !!chatGif && gifPlays(chatGif) && chatGif.loop && chatGif.muted,
      JSON.stringify({ vis: chatGif?.overlayVisible, loop: chatGif?.loop, muted: chatGif?.muted, t: chatGif?.t }));
    await deskPage.key("Escape", "Escape", 27);
    await waitVid(deskPage, (s) => !s.overlayVisible && !s.hasSrc, 5000);

    // 1.5 (polish-15): Play on a video of the gallery ("Media and files") plays it in the
    // same player over the chat; Esc comes back to the gallery's viewer on that entry, and
    // Esc again to its list. demo-clip.webm went first: it is the list's last entry.
    await deskPage.key("p", "KeyP", 80, 2);
    await deskPage.waitText("Command palette", 5000);
    await deskPage.type("media and files");
    const galleryInPalette = await deskPage.waitFor(
      (t) => t.includes("⌕ media and files") && t.includes("Media and files of this room"),
      "the palette filtered to the gallery",
      5000,
    );
    await deskPage.key("Enter", "Enter", 13);
    const galleryWalked = await deskPage.waitFor(
      (t) => t.includes("Media and files —") && t.includes("That is all, back to the room's start"),
      "gallery walked back to the room's start",
      30000,
    );
    await deskPage.key("End", "End", 35);
    await sleep(80);
    await deskPage.key("ArrowUp", "ArrowUp", 38);
    await sleep(80);
    await deskPage.key("Enter", "Enter", 13);
    const galleryViewer = await deskPage.waitFor(
      (t) => t.includes("demo-clip.webm") && t.includes("Enter play"),
      "gallery viewer on demo-clip.webm",
      8000,
    );
    const beforeGalleryPlay = await vidState(deskPage);
    await deskPage.key("Enter", "Enter", 13);
    const galleryPlaying = await waitVid(deskPage,
      (s) => s.overlayVisible && !s.failed && !s.playerHidden && s.videoWidth === 320 && s.videoHeight === 240,
      15000);
    await deskPage.key("Escape", "Escape", 27);
    const galleryClosed = await waitVid(deskPage, (s) => !s.overlayVisible && !s.hasSrc, 5000);
    // Its blob URL: one made, and revoked as it closed.
    const galleryBlobs = await waitVideoBlobsSince(deskPage, beforeGalleryPlay.videoUrlsCreated,
      (b) => b.made > 0 && b.revoked === b.made);
    const backInViewer = await deskPage.waitFor(
      (t) => t.includes("demo-clip.webm") && t.includes("Enter play"),
      "back in the gallery viewer",
      5000,
    );
    await deskPage.key("Escape", "Escape", 27);
    const backInList = await deskPage.waitFor(
      (t) => t.includes("Enter open · s save · Esc close"),
      "back in the gallery list",
      5000,
    );
    ok("video: Play on a video of the gallery plays it in the player (its blob URL revoked at the close), and Esc comes back to the gallery's viewer, then its list",
      !!galleryInPalette && !!galleryWalked && !!galleryViewer && !!galleryPlaying && !galleryPlaying.failed &&
        !!galleryClosed && !galleryClosed.overlayVisible && !galleryClosed.hasSrc &&
        galleryBlobs?.made === 1 && galleryBlobs?.revoked === 1 &&
        !!backInViewer && !!backInList,
      JSON.stringify({
        palette: !!galleryInPalette, walked: !!galleryWalked, viewer: !!galleryViewer,
        blobs: galleryBlobs,
        playing: galleryPlaying && {
          vis: galleryPlaying.overlayVisible, failed: galleryPlaying.failed,
          dims: `${galleryPlaying.videoWidth}x${galleryPlaying.videoHeight}`,
          fetches: [beforeGalleryPlay.mediaFetches, galleryPlaying.mediaFetches],
        },
        closed: galleryClosed && { vis: galleryClosed.overlayVisible, src: galleryClosed.hasSrc },
        viewerAgain: !!backInViewer, list: !!backInList,
      }));

    // The walk's entries, which took the place of the chat's, say the same of a video: the
    // GIF above that one loops in silence, and that one did not; a kind the browser cannot
    // play is refused before anything is fetched.
    await deskPage.key("ArrowUp", "ArrowUp", 38);
    await sleep(80);
    await deskPage.key("Enter", "Enter", 13);
    const gifViewer = !!await deskPage.waitText("· bridge-gif.webm", 8000);
    await deskPage.key("Enter", "Enter", 13);
    const galleryGif = await waitVid(deskPage, gifPlays, 15000);
    await deskPage.key("Escape", "Escape", 27);
    await waitVid(deskPage, (s) => !s.overlayVisible && !s.hasSrc, 5000);
    const gifViewerAgain = !!await deskPage.waitText("· bridge-gif.webm", 5000);
    ok("video: a bridge's GIF loops in silence, played from the gallery (an ordinary video does not)",
      gifViewer && !!galleryGif && gifPlays(galleryGif) && galleryGif.loop && galleryGif.muted &&
        !!galleryPlaying && !galleryPlaying.loop && !galleryPlaying.muted && gifViewerAgain,
      JSON.stringify({
        viewer: gifViewer, again: gifViewerAgain,
        gif: galleryGif && { vis: galleryGif.overlayVisible, loop: galleryGif.loop, muted: galleryGif.muted, t: galleryGif.t },
        ordinary: galleryPlaying && { loop: galleryPlaying.loop, muted: galleryPlaying.muted },
      }));
    // Newer ones, one by one, up to the video that says it is an AVI.
    let aviViewer = false;
    for (let i = 0; i < 6 && !aviViewer; i++) {
      await deskPage.key("ArrowRight", "ArrowRight", 39);
      await sleep(150);
      aviViewer = (await deskPage.text()).includes("· legacy.avi");
    }
    const beforeGalleryAvi = await vidState(deskPage);
    await deskPage.key("Enter", "Enter", 13);
    const galleryAvi = await waitVid(deskPage, (s) => s.overlayVisible && s.failed, 8000);
    ok("video: a video labelled AVI is refused before fetch from the gallery too, in the chat's words",
      aviViewer && !!galleryAvi && galleryAvi.failed && galleryAvi.downloadVisible &&
        galleryAvi.message === aviState?.message &&
        galleryAvi.mediaFetches === beforeGalleryAvi.mediaFetches &&
        galleryAvi.videoUrlsCreated === beforeGalleryAvi.videoUrlsCreated,
      `viewer=${aviViewer} msg=${galleryAvi?.message} fetches=${galleryAvi?.mediaFetches}/${beforeGalleryAvi.mediaFetches} blobs=${galleryAvi?.videoUrlsCreated}/${beforeGalleryAvi.videoUrlsCreated}`);
    await deskPage.key("Escape", "Escape", 27);
    await waitVid(deskPage, (s) => !s.overlayVisible, 5000);
    await deskPage.waitText("· legacy.avi", 5000);
    await deskPage.key("Escape", "Escape", 27);
    await deskPage.waitText("Enter open · s save · Esc close", 5000);
    await deskPage.key("Escape", "Escape", 27);
    await deskPage.waitGone("Media and files —", 5000);

    // H1: fullscreen <video> + Ctrl-P exits fullscreen before opening Command Palette.
    const beforeFsPlay = await vidState(deskPage);
    await selectMsg(deskPage, "demo-clip.webm");
    const fsPlay = await waitVid(deskPage, (s) => s.overlayVisible && !s.failed && s.videoWidth > 0, 15000);
    await deskPage.eval(`(() => {
      window.__mrFsExits = 0;
      window.__mrFsOrigEl = Object.getOwnPropertyDescriptor(Document.prototype, "fullscreenElement");
      window.__mrFsOrigExit = Document.prototype.exitFullscreen;
      Object.defineProperty(document, "fullscreenElement", {
        configurable: true,
        get() { return window.__mrFsExits === 0 ? document.getElementById("video-player") : null; },
      });
      document.exitFullscreen = () => { window.__mrFsExits += 1; return Promise.resolve(); };
    })()`);
    let fsPalOpen = false;
    let fsExits = 0;
    let fsCovered = false;
    try {
      await deskPage.key("p", "KeyP", 80, 2);
      fsPalOpen = await deskPage.waitText("Command palette", 5000);
      fsExits = await deskPage.eval("window.__mrFsExits");
      fsCovered = (await deskPage.eval("document.getElementById('video-overlay')?.classList.contains('mr-video-covered') === true")) === true;
    } finally {
      await deskPage.eval(`(() => {
        delete document.fullscreenElement;
        if (window.__mrFsOrigExit) document.exitFullscreen = window.__mrFsOrigExit;
        else delete document.exitFullscreen;
      })()`);
    }
    ok("video: Ctrl-P in fullscreen exits fullscreen before opening Command palette (H1)",
      !!fsPlay && fsPalOpen && fsExits >= 1 && fsCovered,
      JSON.stringify({ fsPlay: !!fsPlay, fsPalOpen, fsExits, fsCovered }));
    await deskPage.key("Escape", "Escape", 27);
    await deskPage.waitGone("Command palette", 5000);

    // M2: pagehide closes both DOM and engine video so a subsequent draw (bfcache restore)
    // does NOT re-open a dead <video> without a src/Blob.
    await deskPage.eval(`window.dispatchEvent(new PageTransitionEvent("pagehide", { persisted: true }));`);
    await sleep(150);
    await deskPage.eval(`window.dispatchEvent(new Event("resize"));`);
    await sleep(150);
    const afterPagehideVid = await vidState(deskPage);
    const pagehideBlobs = await waitVideoBlobsSince(
      deskPage,
      beforeFsPlay.videoUrlsCreated,
      (b) => b.made > 0 && b.revoked === b.made,
    );
    ok("video: pagehide clears engine and DOM video so redraw/bfcache does not re-open a dead player (M2)",
      !afterPagehideVid.overlayVisible && !afterPagehideVid.hasSrc &&
        pagehideBlobs?.made === 1 && pagehideBlobs?.revoked === 1,
      JSON.stringify({
        vis: afterPagehideVid.overlayVisible,
        src: afterPagehideVid.hasSrc,
        blobs: pagehideBlobs,
      }));

    // Phone viewport (390x844, coarse pointer): 150 MB hits phone 100 MB cap, Download original hidden, key bar uncovered & Esc closes.
    await phonePage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await phonePage.size(390, 844, true);
    await phonePage.cmd("Page.addScriptToEvaluateOnNewDocument", { source: VIDEO_PLAY_WATCH });
    await loginAndOpen(phonePage);
    await selectMsg(phonePage, "phone-big.webm");
    const phoneCap = await waitVid(phonePage, (s) => s.overlayVisible && s.failed && !!s.overlayRect, 8000);
    const escChip = await phonePage.find("Esc");
    const aboveKeybar = !!(phoneCap?.overlayRect && escChip && phoneCap.overlayRect.bottom <= escChip[1] + 2);
    ok("video: phone 100 MB cap refuses 150 MB clip before fetch, hides Download original, keeps key bar uncovered",
      !!phoneCap && phoneCap.failed && phoneCap.mediaFetches === 0 && phoneCap.videoUrlsCreated === 0 &&
        !phoneCap.downloadVisible && phoneCap.message.includes("on phones") &&
        phoneCap.message.includes("terminal app") && !phoneCap.message.includes("Download original") &&
        aboveKeybar,
      `msg=${phoneCap?.message} dl=${phoneCap?.downloadVisible} bottom=${phoneCap?.overlayRect?.bottom} escY=${escChip?.[1]}`);
    if (escChip) await phonePage.click(escChip[0], escChip[1]);
    const phoneClosed = await waitVid(phonePage, (s) => !s.overlayVisible, 5000);
    ok("video: tapping phone key bar Esc closes video overlay with zero scroll",
      !!phoneClosed && !phoneClosed.overlayVisible && phoneClosed.scrollX === 0 && phoneClosed.scrollY === 0,
      JSON.stringify({ vis: phoneClosed?.overlayVisible, scroll: [phoneClosed?.scrollX, phoneClosed?.scrollY] }));
  } finally {
    await genPage.close().catch(() => {});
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
