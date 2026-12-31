// Pictures in the chat and in the viewer: animated ones in the demo, and real ones from a server,
// which the browser decodes. Avatars, videos and the sending of pictures have files of their own
// (avatars.mjs, video.mjs, files.mjs).

import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { deflateSync } from "node:zlib";
import { downloadsDir, ok, sessionUrl, sleep } from "./driver/run.mjs";
import { waitEvent } from "./driver/devtools.mjs";
import { demoUrl, fits, GRID, keepDownloads, Page } from "./driver/page.mjs";
import { afterStart, isSyncedScreen, logInOn } from "./driver/login.mjs";
import { ask, createRoom, sendMessage, upload } from "./driver/server.mjs";
import { leaveAndLogOut, logInAtServer } from "./driver/accounts.mjs";
import { switchToRoom } from "./driver/chat.mjs";
import { borderedPng, gif, gifFrameHead, png, pngAround } from "./driver/images.mjs";
import { uploadEncrypted } from "./driver/encrypted-file.mjs";

// --- Animated pictures in the browser (GIF overlay, settings, viewer, reduced motion) ---

export async function gifBrowser() {
  const animState = (p) => p.eval(`(() => {
    const anims = [...document.querySelectorAll("#avatars .mr-picture-anim")];
    const imgs = anims.map((el) => {
      const img = el.querySelector("img.mr-picture-anim-img");
      const r = el.getBoundingClientRect();
      return {
        viewer: el.classList.contains("mr-picture-viewer"),
        src: img?.getAttribute("src") ?? "",
        complete: !!img?.complete,
        naturalWidth: img?.naturalWidth ?? 0,
        naturalHeight: img?.naturalHeight ?? 0,
        rect: { x: r.x, y: r.y, w: r.width, h: r.height },
      };
    });
    const canvases = [...document.querySelectorAll("#avatars canvas.mr-picture")].map((c) => {
      const r = c.getBoundingClientRect();
      return {
        viewer: c.classList.contains("mr-picture-viewer"),
        zoom: parseFloat(c.getAttribute("data-zoom") ?? "0"),
        w: c.width,
        h: c.height,
        rect: { x: r.x, y: r.y, w: r.width, h: r.height },
      };
    });
    return { anims: imgs, canvases };
  })()`);
  const waitAnim = async (p, pred, desc, ms = 6000) => {
    const end = Date.now() + ms;
    let last = null;
    while (Date.now() < end) {
      last = await animState(p);
      if (pred(last)) return last;
      await sleep(80);
    }
    return last;
  };
  const openOffTopic = async (p) => {
    await p.key("k", "KeyK", 75, 2); // Ctrl-K room filter
    await sleep(80);
    for (const [ch, code, keyCode] of [
      ["o", "KeyO", 79], ["f", "KeyF", 70], ["f", "KeyF", 70], ["-", "Minus", 189],
      ["t", "KeyT", 84], ["o", "KeyO", 79], ["p", "KeyP", 80], ["i", "KeyI", 73], ["c", "KeyC", 67],
    ]) {
      await p.key(ch, code, keyCode, 0, ch);
    }
    await sleep(100);
    await p.key("Enter", "Enter", 13);
    await p.waitText("This one plays.", 8000);
  };
  const stepAnimatedSetting = async (p, expectLabel) => {
    await p.key("F2", "F2", 113);
    await p.waitText("Animated pictures", 5000);
    const row = await p.find("Animated pictures");
    if (!row) {
      await p.key("Escape", "Escape", 27);
      return false;
    }
    // Clicking a cycle row advances it once immediately.
    await p.click(row[0] + 40, row[1]);
    const hit = await p.waitFor(
      (t) => new RegExp(`Animated pictures\\s+◂\\s+${expectLabel}\\s+▸`).test(t),
      `Animated pictures set to ${expectLabel}`,
      3000,
    );
    await p.key("Escape", "Escape", 27);
    await p.waitGone("Animated pictures", 5000);
    return hit;
  };

  const gifPage = await Page.open("gif-browser", demoUrl, 1280, 800);
  try {
    await gifPage.waitText("Rooms", 10000);
    await openOffTopic(gifPage);

    // Auto (default): orbit.gif mounts as .mr-picture-anim img[src^="blob:"].
    const autoState = await waitAnim(
      gifPage,
      (s) => s.anims.some((a) => !a.viewer && a.src.startsWith("blob:") && a.complete && a.naturalWidth > 0),
      "auto anim mounts",
    );
    const autoAnim = autoState.anims.find((a) => !a.viewer);
    ok("gif-browser: Auto mounts .mr-picture-anim img[src^='blob:'] with loaded GIF in off-topic",
      !!autoAnim && autoAnim.src.startsWith("blob:") && autoAnim.complete && autoAnim.naturalWidth > 0,
      JSON.stringify(autoState));

    // Switch Settings -> Animated pictures -> on click: unmounts anim, shows still canvas.
    const setClick = await stepAnimatedSetting(gifPage, "on click");
    const clickStill = await waitAnim(
      gifPage,
      (s) => s.anims.length === 0 && s.canvases.some((c) => !c.viewer && c.w > 0 && c.h > 0),
      "on click stops auto play",
    );
    ok("gif-browser: switching Animated pictures to on click swaps back to still canvas",
      setClick && clickStill.anims.length === 0 && clickStill.canvases.some((c) => !c.viewer && c.w > 0),
      JSON.stringify({ setClick, clickStill }));

    // First click on orbit.gif plays it inline; second click opens viewer playing at 1x.
    const picRect = clickStill.canvases.find((c) => !c.viewer)?.rect;
    if (picRect) {
      await gifPage.click(picRect.x + picRect.w * 0.5, picRect.y + picRect.h * 0.5);
    }
    const clickPlaying = await waitAnim(
      gifPage,
      (s) => s.anims.some((a) => !a.viewer && a.src.startsWith("blob:") && a.complete && a.naturalWidth > 0),
      "first click plays inline",
    );
    ok("gif-browser: first click in on click mode plays orbit.gif inline",
      clickPlaying.anims.some((a) => !a.viewer && a.src.startsWith("blob:") && a.complete && a.naturalWidth > 0),
      JSON.stringify(clickPlaying));

    const playRect = clickPlaying.anims.find((a) => !a.viewer)?.rect;
    if (playRect) {
      await gifPage.click(playRect.x + playRect.w * 0.5, playRect.y + playRect.h * 0.5);
    }
    const viewerPlaying = await waitAnim(
      gifPage,
      (s) => s.anims.some((a) => a.viewer && a.src.startsWith("blob:") && a.complete && a.naturalWidth > 0),
      "second click opens viewer playing",
    );
    ok("gif-browser: second click opens viewer playing .mr-picture-anim at 1x zoom",
      viewerPlaying.anims.some((a) => a.viewer && a.src.startsWith("blob:") && a.complete && a.naturalWidth > 0),
      JSON.stringify(viewerPlaying));

    // Pinch-zoom inside viewer swaps back to zoomed still canvas.
    const gViewer = await gifPage.geometry();
    const vcx = gViewer.term.left + gViewer.columns * gViewer.cellW * 0.5;
    const vcy = gViewer.term.top + gViewer.rows * gViewer.cellH * 0.5;
    await gifPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 2 });
    await gifPage.pinch(vcx, vcy, 40, 120, 6);
    const viewerZoomed = await waitAnim(
      gifPage,
      (s) => s.anims.length === 0 && s.canvases.some((c) => c.viewer && c.zoom > 1.5),
      "viewer zoom swaps back to still canvas",
    );
    await gifPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: false });
    ok("gif-browser: zooming viewer swaps .mr-picture-anim back to zoomed still canvas",
      viewerZoomed.anims.length === 0 && viewerZoomed.canvases.some((c) => c.viewer && c.zoom > 1.5),
      JSON.stringify(viewerZoomed));

    await gifPage.key("Escape", "Escape", 27);
    await sleep(150);

    // Switch Settings -> off: unmounts anim and keeps still canvas.
    const setOff = await stepAnimatedSetting(gifPage, "off");
    const offState = await waitAnim(
      gifPage,
      (s) => s.anims.length === 0 && s.canvases.some((c) => !c.viewer && c.w > 0),
      "off keeps still canvas",
    );
    ok("gif-browser: switching Animated pictures to off keeps still canvas",
      setOff && offState.anims.length === 0 && offState.canvases.some((c) => !c.viewer && c.w > 0),
      JSON.stringify({ setOff, offState }));

    // Switch back to auto; verify modal cover (F1) and room switch unmount immediately.
    const setAuto = await stepAnimatedSetting(gifPage, "auto");
    const backAuto = await waitAnim(
      gifPage,
      (s) => s.anims.some((a) => !a.viewer && a.src.startsWith("blob:")),
      "auto remounts",
    );
    await gifPage.key("F1", "F1", 112);
    await gifPage.waitText("This help", 5000);
    const coveredState = await waitAnim(gifPage, (s) => s.anims.length === 0, "help unmounts anim");
    await gifPage.key("Escape", "Escape", 27);
    await gifPage.waitGone("This help", 5000);
    const uncoveredState = await waitAnim(
      gifPage,
      (s) => s.anims.some((a) => !a.viewer && a.src.startsWith("blob:")),
      "closing help remounts anim",
    );
    // Window blur swaps animated <img> back to still <canvas> synchronously (without waiting for rAF).
    const blurredSync = await gifPage.eval(`(() => {
      window.dispatchEvent(new Event("blur"));
      return {
        anims: document.querySelectorAll("#avatars .mr-picture-anim").length,
        stills: [...document.querySelectorAll("#avatars canvas.mr-picture")]
          .filter((c) => !c.classList.contains("mr-picture-viewer") && c.width > 0 && c.height > 0).length,
      };
    })()`);
    await gifPage.eval(`window.dispatchEvent(new Event("focus"))`);
    const refocusedState = await waitAnim(
      gifPage,
      (s) => s.anims.some((a) => !a.viewer && a.src.startsWith("blob:")),
      "window focus remounts anim",
    );
    ok("gif-browser: window blur swaps .mr-picture-anim to still canvas synchronously and focus restores it",
      blurredSync.anims === 0 && blurredSync.stills > 0 &&
      refocusedState.anims.some((a) => !a.viewer && a.src.startsWith("blob:")),
      JSON.stringify({ blurredSync, refocused: refocusedState.anims.length }));
    await gifPage.key("k", "KeyK", 75, 2);
    await sleep(80);
    for (const [ch, code, keyCode] of [["r", "KeyR", 82], ["u", "KeyU", 85], ["s", "KeyS", 83], ["t", "KeyT", 84]]) {
      await gifPage.key(ch, code, keyCode, 0, ch);
    }
    await sleep(100);
    await gifPage.key("Enter", "Enter", 13);
    await gifPage.waitGone("This one plays.", 5000);
    const roomSwitched = await waitAnim(gifPage, (s) => s.anims.length === 0, "room switch unmounts anim");
    ok("gif-browser: Help overlay and room switch unmount .mr-picture-anim cleanly",
      setAuto && backAuto.anims.length > 0 && coveredState.anims.length === 0 &&
      uncoveredState.anims.length > 0 && roomSwitched.anims.length === 0,
      JSON.stringify({
        setAuto,
        back: backAuto.anims.length,
        covered: coveredState.anims.length,
        uncovered: uncoveredState.anims.length,
        switched: roomSwitched.anims.length,
      }));
  } finally {
    await gifPage.close();
  }

  // On a phone the viewer dims the message field below the key bar: that must not stop
  // the GIF in it (the desktop has no key bar and dims nothing there).
  const gifPhone = await Page.open("gif-phone", null, 390, 844);
  try {
    await gifPhone.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await gifPhone.size(390, 844, true);
    await gifPhone.navigate(demoUrl);
    await gifPhone.waitText("Rooms");
    await gifPhone.waitGeometry((x) => x.rows > 25 && fits(x));
    const toRooms = await gifPhone.find("Rooms");
    if (toRooms) await gifPhone.tap(toRooms[0], toRooms[1], 90);
    await gifPhone.waitText("1 Rooms", 5000);
    const offTopic = await gifPhone.find("off-topic");
    if (offTopic) await gifPhone.tap(offTopic[0], offTopic[1], 91);
    await gifPhone.waitText("This one plays.", 8000);
    const plays = (a) => a.src.startsWith("blob:") && a.complete && a.naturalWidth > 0;
    const inChat = await waitAnim(gifPhone, (s) => s.anims.some((a) => !a.viewer && plays(a)), "plays in the chat");
    const box = inChat.anims.find((a) => !a.viewer)?.rect;
    if (box) await gifPhone.tap(box.x + box.w * 0.5, box.y + box.h * 0.5, 92);
    const inViewer = await waitAnim(gifPhone, (s) => s.anims.some((a) => a.viewer && plays(a)), "plays in the viewer");
    const dimmed = await gifPhone.eval(
      `[...document.querySelectorAll("#backdrop .mr-backdrop-rect")].filter((el) => !el.hidden).length`);
    ok("gif-browser: on a phone a tap opens the viewer and the GIF plays there, with the message field dimmed",
      !!box && inViewer.anims.some((a) => a.viewer && plays(a)) && dimmed > 0,
      JSON.stringify({ box, dimmed, inViewer }));
    await gifPhone.screenshot("gif-phone-viewer.png");
  } finally {
    await gifPhone.close();
  }

  // prefers-reduced-motion: reduce pauses Auto to still canvas and resumes live when cleared.
  const rmPage = await Page.open("gif-reduced-motion", null, 1280, 800);
  try {
    await rmPage.cmd("Emulation.setEmulatedMedia", {
      features: [{ name: "prefers-reduced-motion", value: "reduce" }],
    });
    await rmPage.navigate(demoUrl);
    await rmPage.waitText("Rooms", 10000);
    await openOffTopic(rmPage);
    await sleep(300);
    const reducedState = await waitAnim(
      rmPage,
      (s) => s.canvases.some((c) => !c.viewer && c.w > 0),
      "reduced motion shows still canvas",
    );
    await rmPage.cmd("Emulation.setEmulatedMedia", {
      features: [{ name: "prefers-reduced-motion", value: "no-preference" }],
    });
    const resumedState = await waitAnim(
      rmPage,
      (s) => s.anims.some((a) => !a.viewer && a.src.startsWith("blob:") && a.complete && a.naturalWidth > 0),
      "clearing reduced motion plays live",
    );
    ok("gif-browser: prefers-reduced-motion pauses Auto to still canvas and resumes live when cleared",
      reducedState.anims.length === 0 &&
      reducedState.canvases.some((c) => !c.viewer && c.w > 0) &&
      resumedState.anims.some((a) => !a.viewer && a.src.startsWith("blob:") && a.complete && a.naturalWidth > 0),
      JSON.stringify({ reducedState, resumedState }));
  } finally {
    await rmPage.close();
  }
}

// --- Browser createImageBitmap decode + header guard: live homeserver ----------------

export async function decode() {
  const makeBombJpeg = (w, h) => Buffer.from([
    0xff, 0xd8, 0xff, 0xc0, 0x00, 0x0b, 0x08,
    (h >> 8) & 0xff, h & 0xff, (w >> 8) & 0xff, w & 0xff,
    0x01, 0x01, 0x11, 0x00, 0xff, 0xd9,
  ]);
  // The start of a good GIF, and then no picture.
  const makeCorruptGif = (w, h) => Buffer.concat([
    gif(w, h, [[0, 0, 0], [200, 60, 60]], []).subarray(0, 19),
    gifFrameHead(w, h),
    Buffer.from([0x08, 0xff, 0xff, 0xff, 0xfe, 0xfd, 0xfc, 0xfb, 0xfa, 0x00, 0x3b]),
  ]);

  let bobToken = "";
  // A picture as a message. `size` is what the message says of its width and height, if anything.
  const sendPicture = async (room, name, bytes, mimetype, size = {}) => sendMessage(bobToken, room, {
    msgtype: "m.image", body: name, url: await upload(bobToken, name, bytes, mimetype),
    info: { mimetype, ...size, size: bytes.length },
  });
  const sendEncryptedPicture = async (room, name, bytes, mimetype, size = {}) => sendMessage(bobToken, room, {
    msgtype: "m.image", body: name, file: await uploadEncrypted(bobToken, name, bytes),
    info: { mimetype, ...size, size: bytes.length },
  });
  // A video that is none, with a picture that stands for it.
  const sendVideo = async (room, name, bytes, duration, thumbnail, size) => sendMessage(bobToken, room, {
    msgtype: "m.video", body: name, url: await upload(bobToken, name, bytes, "video/mp4"),
    info: {
      mimetype: "video/mp4", ...size, size: bytes.length, duration,
      thumbnail_url: await upload(bobToken, `${name}-thumbnail.png`, thumbnail, "image/png"),
      thumbnail_info: { mimetype: "image/png", ...size, size: thumbnail.length },
    },
  });

  const createdRooms = [];
  const decPage = await Page.open("decode", sessionUrl, 1280, 800, "dark");

  try {
    // Generate real JPEG (240x80, left=red right=blue) and WebP (100x60) via Chromium's canvas.
    const encodedFixtures = await decPage.eval(`(async () => {
      const toBytes = (canvas, mime) => new Promise((resolve) => {
        canvas.toBlob(async (blob) => {
          const buf = new Uint8Array(await blob.arrayBuffer());
          let bin = "";
          for (let i = 0; i < buf.length; i++) bin += String.fromCharCode(buf[i]);
          resolve(btoa(bin));
        }, mime, 0.95);
      });
      const jc = document.createElement("canvas");
      jc.width = 240; jc.height = 80;
      const jctx = jc.getContext("2d");
      jctx.fillStyle = "rgb(230, 30, 30)";
      jctx.fillRect(0, 0, 120, 80);
      jctx.fillStyle = "rgb(30, 60, 230)";
      jctx.fillRect(120, 0, 120, 80);
      const jpgB64 = await toBytes(jc, "image/jpeg");
      jc.width = 0; jc.height = 0;

      const wc = document.createElement("canvas");
      wc.width = 100; wc.height = 60;
      const wctx = wc.getContext("2d");
      wctx.fillStyle = "rgb(40, 200, 120)";
      wctx.fillRect(0, 0, 100, 60);
      const webpB64 = await toBytes(wc, "image/webp");
      wc.width = 0; wc.height = 0;
      return { jpgB64, webpB64 };
    })()`);
    const rawJpg = Buffer.from(encodedFixtures.jpgB64, "base64");
    const exifApp1 = Buffer.from([
      0xff, 0xe1, 0x00, 0x22,
      0x45, 0x78, 0x69, 0x66, 0x00, 0x00,
      0x4d, 0x4d, 0x00, 0x2a,
      0x00, 0x00, 0x00, 0x08,
      0x00, 0x01,
      0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x06, 0x00, 0x00,
      0x00, 0x00, 0x00, 0x00,
    ]);
    const exifJpg = Buffer.concat([rawJpg.subarray(0, 2), exifApp1, rawJpg.subarray(2)]);
    const webpBuf = Buffer.from(encodedFixtures.webpB64, "base64");
    const pngBuf = borderedPng(120, 80, [224, 132, 48, 255], [48, 64, 128, 255]);
    const gifBuf = gif(120, 80, [[0, 0, 0], [180, 90, 220]], [1]);
    const plainAnimGifBuf = gif(640, 480, [[0, 0, 0], [40, 180, 220], [230, 160, 40], [255, 255, 255]], [1, 2]);
    const corruptGifBuf = makeCorruptGif(120, 80);
    const bombPng = pngAround(30000, 30000, deflateSync(Buffer.from([0, 0, 0, 0, 0])));
    const bombJpg = makeBombJpeg(30000, 30000);
    const corruptBuf = Buffer.from("not a real image at all -- corrupt payload");

    bobToken = (await logInAtServer("bob", "bobpass", "smoke decode setup")).access_token;
    const newRoom = async (name) => {
      const room = await createRoom(bobToken, name);
      createdRooms.push(room);
      return room;
    };

    const formats = await newRoom("Decode Formats Room");
    await sendPicture(formats, "sample.png", pngBuf, "image/png", { w: 120, h: 80 });
    await sendEncryptedPicture(formats, "sample.webp", webpBuf, "image/webp", { w: 100, h: 60 });
    await sendEncryptedPicture(formats, "sample.gif", gifBuf, "image/gif", { w: 120, h: 80 });

    // An animated GIF that is not encrypted and larger than the viewer's 480x360, so that the
    // server could make a small one of it.
    await sendPicture(await newRoom("Plain GIF Room"), "plain-anim.gif", plainAnimGifBuf, "image/gif", { w: 640, h: 480 });

    // A JPEG of 240x80 that says of itself that it is seen turned, so 80x240; the message says
    // nothing of its size.
    await sendEncryptedPicture(await newRoom("Decode EXIF Room"), "exif-portrait.jpg", exifJpg, "image/jpeg");

    // A photo, a sticker one can see through, and a video's picture.
    const real = await newRoom("Real Pictures Room");
    await sendPicture(real, "real-photo.png", borderedPng(200, 120, [40, 190, 80, 255]), "image/png", { w: 200, h: 120 });
    const sticker = borderedPng(120, 80, [0, 0, 0, 0], [220, 40, 200, 255]);
    await ask("PUT", `rooms/${encodeURIComponent(real)}/send/m.sticker/real-sticker`, bobToken, {
      body: "transparent sticker", url: await upload(bobToken, "sticker.png", sticker, "image/png"),
      info: { mimetype: "image/png", w: 120, h: 80, size: sticker.length },
    });
    await sendVideo(real, "clip.mp4", Buffer.from("fake-mp4-payload"), 5000,
      borderedPng(240, 160, [30, 50, 140, 255]), { w: 240, h: 160 });

    // Two pictures with a video between them, to step through in the viewer.
    const steps = await newRoom("Viewer Steps Room");
    await sendPicture(steps, "first.png", borderedPng(200, 120, [210, 80, 60, 255]), "image/png", { w: 200, h: 120 });
    await sendVideo(steps, "between.mp4", Buffer.from("fake-mp4-steps"), 3000,
      borderedPng(160, 100, [40, 180, 90, 255]), { w: 160, h: 100 });
    await sendPicture(steps, "second.png", borderedPng(200, 120, [50, 150, 220, 255]), "image/png", { w: 200, h: 120 });

    // What must be refused: two that say they are 30000x30000, and two that are none.
    const refuse = await newRoom("Decode Refusal Room");
    await sendEncryptedPicture(refuse, "bomb.png", bombPng, "image/png");
    await sendEncryptedPicture(refuse, "bomb.jpg", bombJpg, "image/jpeg");
    await sendEncryptedPicture(refuse, "corrupt-gif.gif", corruptGifBuf, "image/gif", { w: 120, h: 80 });
    await sendEncryptedPicture(refuse, "corrupt.png", corruptBuf, "image/png");

    // 50 different ones, to see how much memory they take.
    const fifty = await newRoom("Decode 50 Room");
    for (let i = 0; i < 50; i++) {
      const picture = borderedPng(120, 80, [(i * 5) % 255, (i * 11 + 40) % 255, (i * 17 + 80) % 255, 255]);
      await sendEncryptedPicture(fifty, `batch-${String(i).padStart(2, "0")}.png`, picture, "image/png", { w: 120, h: 80 });
    }

    const { loggedIn } = await logInOn(decPage, "bob", "bobpass", { rooms: false });

    const openRoom = async (name) =>
      (await decPage.text()).split("\n")[0].includes(`#${name}`) || switchToRoom(decPage, name);

    const scanHalfblocks = () => decPage.eval(`(() => {
      const g = ${GRID};
      if (!g) return { count: 0 };
      let count = 0;
      for (const row of g.children) {
        for (const s of row.children) {
          const t = s.textContent || '';
          if (t === '▀' || t === '▄') count++;
        }
      }
      return { count };
    })()`);

    const scanPictures = () => decPage.eval(`(() => {
      const box = document.getElementById("avatars");
      if (!box) return { count: 0, inlineCount: 0, viewerCount: 0, items: [], halfblocks: 0, viewerClass: false };
      const g = ${GRID};
      let halfblocks = 0;
      if (g) {
        for (const row of g.children) {
          for (const s of row.children) {
            const t = s.textContent || "";
            if (t === "▀" || t === "▄") halfblocks++;
          }
        }
      }
      const canvases = [...box.querySelectorAll("canvas.mr-picture")];
      const items = canvases.map((c) => {
        const st = c.style;
        const rect = c.getBoundingClientRect();
        const cw = c.width;
        const ch = c.height;
        let topPx = null, midPx = null, botPx = null, edgePx = null, playCornerDiff = false;
        let gridNonSpace = 0;
        if (cw > 0 && ch > 0) {
          const ctx = c.getContext("2d");
          if (ctx) {
            topPx = [...ctx.getImageData(Math.floor(cw / 2), Math.max(0, Math.floor(ch * 0.15)), 1, 1).data];
            midPx = [...ctx.getImageData(Math.floor(cw / 2), Math.floor(ch / 2), 1, 1).data];
            botPx = [...ctx.getImageData(Math.floor(cw / 2), Math.min(ch - 1, Math.floor(ch * 0.85)), 1, 1).data];
            edgePx = [...ctx.getImageData(1, Math.floor(ch / 2), 1, 1).data];
            // Sample bottom-left play-mark pill region vs top-left interior.
            const tl = [...ctx.getImageData(Math.floor(cw * 0.5), Math.floor(ch * 0.3), 1, 1).data];
            for (let py = Math.max(0, ch - Math.max(8, Math.floor(ch * 0.2))); py < ch; py += 2) {
              for (let px = 0; px < Math.min(cw, Math.max(18, Math.floor(cw * 0.35))); px += 2) {
                const d = ctx.getImageData(px, py, 1, 1).data;
                if (Math.abs(d[0] - tl[0]) + Math.abs(d[1] - tl[1]) + Math.abs(d[2] - tl[2]) > 40) {
                  playCornerDiff = true;
                  break;
                }
              }
              if (playCornerDiff) break;
            }
          }
        }
        const ax = parseInt(st.getPropertyValue("--mr-av-x") || "0", 10);
        const ay = parseInt(st.getPropertyValue("--mr-av-y") || "0", 10);
        const aw = parseInt(st.getPropertyValue("--mr-av-w") || "0", 10);
        const ah = parseInt(st.getPropertyValue("--mr-av-h") || "0", 10);
        if (g && aw > 0 && ah > 0) {
          for (let r = ay; r < ay + ah; r++) {
            const row = g.children[r];
            if (!row) continue;
            for (let col = ax; col < ax + aw; col++) {
              const span = row.children[col];
              if (span && (span.textContent || " ") !== " ") gridNonSpace++;
            }
          }
        }
        return {
          isViewer: c.classList.contains("mr-picture-viewer"),
          hasInlineStyle: c.hasAttribute("style"),
          x: ax, y: ay, w: aw, h: ah,
          bw: cw, bh: ch,
          rectW: +rect.width.toFixed(1), rectH: +rect.height.toFixed(1),
          topPx, midPx, botPx, edgePx, playCornerDiff, gridNonSpace,
        };
      });
      return {
        count: items.length,
        inlineCount: items.filter((i) => !i.isViewer).length,
        viewerCount: items.filter((i) => i.isViewer).length,
        items,
        halfblocks,
        viewerClass: document.getElementById("term")?.classList.contains("mr-viewer-open") ?? false,
      };
    })()`);

    // Decode Formats Room: PNG and WebP render as real <canvas class="mr-picture">,
    // and GIF plays as .mr-picture-anim img[src^="blob:"] with zero half-blocks.
    const openedFormats = await openRoom("Decode Formats Room");
    let formatsReady = false;
    let formatsSnap = null;
    let formatsAnims = [];
    let lastFormatsTxt = "";
    for (let i = 0; i < 120; i++) {
      lastFormatsTxt = await decPage.text();
      formatsSnap = await scanPictures();
      formatsAnims = await decPage.eval(`[...document.querySelectorAll("#avatars .mr-picture-anim:not(.mr-picture-viewer) img.mr-picture-anim-img")].map((img) => ({
        src: img.getAttribute("src") ?? "",
        complete: !!img.complete,
        nw: img.naturalWidth,
        nh: img.naturalHeight,
      }))`);
      if (
        !lastFormatsTxt.includes("An event this app cannot read") &&
        !lastFormatsTxt.includes("sample.png") &&
        !lastFormatsTxt.includes("sample.webp") &&
        !lastFormatsTxt.includes("sample.gif") &&
        formatsSnap.inlineCount === 2 &&
        formatsAnims.length === 1 &&
        formatsAnims[0].src.startsWith("blob:") &&
        formatsAnims[0].complete &&
        formatsAnims[0].nw > 0 &&
        formatsAnims[0].nh > 0 &&
        formatsSnap.halfblocks === 0 &&
        formatsSnap.items.every((it) => it.bw > 0 && it.bh > 0 && it.midPx?.[3] === 255 && it.gridNonSpace === 0)
      ) {
        formatsReady = true;
        break;
      }
      await sleep(100);
    }
    ok("decode: PNG and WebP render real <canvas class=\"mr-picture\"> and GIF plays as .mr-picture-anim (zero half-blocks)",
      loggedIn && openedFormats && formatsReady,
      `canvases=${formatsSnap?.inlineCount ?? 0}, anims=${formatsAnims.length}, halfblocks=${formatsSnap?.halfblocks ?? -1}${formatsReady ? "" : " text=" + JSON.stringify(lastFormatsTxt)}`);

    // Plain GIF Room: unencrypted 640x480 GIF (server-thumbnailed) plays inline via
    // live StoreAnimBlob AND plays in the viewer (.mr-picture-anim.mr-picture-viewer).
    const openedPlainGif = await openRoom("Plain GIF Room");
    let plainInlineOk = false;
    let plainInlineAnims = [];
    for (let i = 0; i < 150; i++) {
      plainInlineAnims = await decPage.eval(`[...document.querySelectorAll("#avatars .mr-picture-anim:not(.mr-picture-viewer) img.mr-picture-anim-img")].map((img) => ({
        src: img.getAttribute("src") ?? "",
        complete: !!img.complete,
        nw: img.naturalWidth,
        nh: img.naturalHeight,
        loading: img.closest(".mr-picture-anim")?.classList.contains("mr-picture-anim-loading") ?? false,
      }))`);
      if (
        plainInlineAnims.length === 1 &&
        plainInlineAnims[0].src.startsWith("blob:") &&
        plainInlineAnims[0].complete &&
        plainInlineAnims[0].nw === 640 &&
        plainInlineAnims[0].nh === 480 &&
        !plainInlineAnims[0].loading
      ) {
        plainInlineOk = true;
        break;
      }
      await sleep(100);
    }
    await decPage.key("2", "Digit2", 50, 1);
    await sleep(100);
    await decPage.key("ArrowUp", "ArrowUp", 38);
    await sleep(100);
    await decPage.key("o", "KeyO", 79);
    let plainViewerOk = false;
    let plainViewerAnims = [];
    for (let i = 0; i < 120; i++) {
      plainViewerAnims = await decPage.eval(`[...document.querySelectorAll("#avatars .mr-picture-anim.mr-picture-viewer img.mr-picture-anim-img")].map((img) => ({
        src: img.getAttribute("src") ?? "",
        complete: !!img.complete,
        nw: img.naturalWidth,
        nh: img.naturalHeight,
        loading: img.closest(".mr-picture-anim")?.classList.contains("mr-picture-anim-loading") ?? false,
      }))`);
      if (
        plainViewerAnims.length === 1 &&
        plainViewerAnims[0].src.startsWith("blob:") &&
        plainViewerAnims[0].complete &&
        plainViewerAnims[0].nw === 640 &&
        plainViewerAnims[0].nh === 480 &&
        !plainViewerAnims[0].loading
      ) {
        plainViewerOk = true;
        break;
      }
      await sleep(100);
    }
    await decPage.key("Escape", "Escape", 27);
    await sleep(120);
    ok("decode: unencrypted thumbnailed GIF plays inline (live StoreAnimBlob) and in the viewer",
      openedPlainGif && plainInlineOk && plainViewerOk,
      `opened=${openedPlainGif} inline=${JSON.stringify(plainInlineAnims)} viewer=${JSON.stringify(plainViewerAnims)}`);

    // A preview that the server answers with success and without a byte, as one does while it
    // makes it for someone else, is none: the picture is shown from its file.
    const previewless = await newRoom("Empty Preview Room");
    const previewlessUrl = await upload(bobToken, "no-preview.png", pngBuf, "image/png");
    await decPage.eval(`(() => {
      const real = window.fetch;
      const picture = ${JSON.stringify(previewlessUrl?.split("/").pop() ?? "no address")};
      const seen = (window.__previews = { real, asked: 0 });
      window.fetch = (input, init) => {
        const url = typeof input === "string" ? input : (input?.url ?? "");
        if (!url.includes("/thumbnail/") || !url.includes(picture)) return real.call(window, input, init);
        seen.asked++;
        return Promise.resolve(new Response("", { status: 200, headers: { "content-type": "image/png" } }));
      };
      return true;
    })()`);
    try {
      await sendMessage(bobToken, previewless, {
        msgtype: "m.image", body: "no-preview.png", url: previewlessUrl,
        info: { mimetype: "image/png", w: 120, h: 80, size: pngBuf.length },
      });
      const opened = await openRoom("Empty Preview Room");
      let withoutPreview = null;
      for (let i = 0; i < 100; i++) {
        withoutPreview = await scanPictures();
        if (withoutPreview.inlineCount === 1 && withoutPreview.halfblocks === 0) break;
        await sleep(100);
      }
      const asked = await decPage.eval("window.__previews.asked");
      const row = (await decPage.text()).split("\n").find((l) => l.includes("no-preview.png"))?.trim() ?? null;
      ok("decode: a preview without a byte is none, and the picture comes from its file",
        opened && withoutPreview?.inlineCount === 1 && asked === 1,
        `opened=${opened} canvases=${withoutPreview?.inlineCount} previews asked=${asked} row=${JSON.stringify(row)}`);
    } finally {
      await decPage.eval("window.fetch = window.__previews.real; true").catch(() => {});
    }

    // Decode EXIF Room: 240x80 JPEG + Rotate90 renders as 80x240 portrait <canvas> (top red, bottom blue) + viewer canvas + Download original + tap-to-close.
    await keepDownloads(decPage);
    const openedExif = await openRoom("Decode EXIF Room");
    let exifReady = false;
    let exifSnap = null;
    for (let i = 0; i < 120; i++) {
      const txt = await decPage.text();
      exifSnap = await scanPictures();
      if (!txt.includes("exif-portrait.jpg") && exifSnap.inlineCount === 1 && exifSnap.items[0].bw > 0) {
        exifReady = true;
        break;
      }
      await sleep(100);
    }
    const exifItem = exifSnap?.items?.[0];
    const exifPortraitShape = !!exifItem && exifItem.w <= 10 && exifItem.h >= 10 && exifItem.rectH > exifItem.rectW;
    const exifTopRedBotBlue = !!exifItem?.topPx && !!exifItem?.botPx &&
      exifItem.topPx[0] > 170 && exifItem.topPx[2] < 80 &&
      exifItem.botPx[2] > 170 && exifItem.botPx[0] < 80;
    // Open viewer on the EXIF picture using timeline Up + o.
    await decPage.key("2", "Digit2", 50, 1); // Alt-2 focus timeline
    await sleep(100);
    await decPage.key("ArrowUp", "ArrowUp", 38);
    await sleep(100);
    await decPage.key("o", "KeyO", 79);
    const exifViewerTitle = await decPage.waitText("exif-portrait.jpg · 80×240", 10000);
    let viewerCanvasSnap = null;
    for (let i = 0; i < 80; i++) {
      viewerCanvasSnap = await scanPictures();
      if (viewerCanvasSnap.viewerCount === 1 && viewerCanvasSnap.inlineCount === 0 && viewerCanvasSnap.viewerClass) {
        break;
      }
      await sleep(100);
    }
    // While the picture viewer is open, #term keeps touch-action: none (NEVER
    // browser page pinch-zoom), two-finger pinch zooms ONLY canvas.mr-picture-viewer (data-zoom
    // > 1.5) with visualViewport.scale === 1, and --mr-font-size stays unchanged.
    const viewerTouchAction = await decPage.eval(`getComputedStyle(document.getElementById("term")).touchAction`);
    const viewerFontBefore = await decPage.eval(`getComputedStyle(document.documentElement).getPropertyValue("--mr-font-size").trim()`);
    const gViewer = await decPage.geometry();
    const vcx = gViewer.term.left + gViewer.columns * gViewer.cellW * 0.5;
    const vcy = gViewer.term.top + gViewer.rows * gViewer.cellH * 0.5;
    await decPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 2 });
    await decPage.pinch(vcx, vcy, 40, 120, 6);
    await sleep(150);
    const zoomedState = await decPage.eval(`(() => {
      const c = document.querySelector("#avatars canvas.mr-picture-viewer");
      return {
        zoom: parseFloat(c?.getAttribute("data-zoom") ?? "0"),
        vvScale: window.visualViewport?.scale ?? 1,
        cls: document.getElementById("term")?.className ?? "",
      };
    })()`);
    const viewerFontAfter = await decPage.eval(`getComputedStyle(document.documentElement).getPropertyValue("--mr-font-size").trim()`);
    ok("decode: picture viewer keeps touch-action: none, pinch zooms picture canvas (data-zoom > 1.5), and leaves visualViewport.scale === 1 & --mr-font-size unchanged",
      viewerCanvasSnap?.viewerClass === true && viewerTouchAction === "none" &&
      zoomedState.zoom > 1.5 && Math.abs(zoomedState.vvScale - 1.0) < 0.01 &&
      !zoomedState.cls.includes("mr-page-zoomed") &&
      viewerFontBefore === "15px" && viewerFontAfter === viewerFontBefore,
      `viewerClass=${viewerCanvasSnap?.viewerClass} touchAction=${viewerTouchAction} dataZoom=${zoomedState.zoom} vvScale=${zoomedState.vvScale} font=${viewerFontBefore}->${viewerFontAfter}`);

    // Ctrl-P (palette) and F1 (help) open over the zoomed viewer, hide the
    // canvas while covered, and preserve exact data-zoom when closed with Esc.
    await decPage.key("p", "KeyP", 80, 2);
    const palOverViewer = await decPage.waitText("Command palette", 5000);
    const hiddenUnderPal = (await scanPictures()).viewerCount === 0;
    await decPage.key("Escape", "Escape", 27);
    const palClosed = await decPage.waitGone("Command palette", 5000);
    await sleep(100);
    const zoomAfterPal = await decPage.eval(`parseFloat(document.querySelector("#avatars canvas.mr-picture-viewer")?.getAttribute("data-zoom") ?? "0")`);
    await decPage.key("F1", "F1", 112);
    const helpOverViewer = await decPage.waitText("This help", 5000);
    const hiddenUnderHelp = (await scanPictures()).viewerCount === 0;
    await decPage.key("Escape", "Escape", 27);
    const helpClosed = await decPage.waitGone("This help", 5000);
    await sleep(100);
    const zoomAfterHelp = await decPage.eval(`parseFloat(document.querySelector("#avatars canvas.mr-picture-viewer")?.getAttribute("data-zoom") ?? "0")`);
    ok("decode (Task 195): Ctrl-P palette and F1 help open over zoomed viewer, hide canvas while covered, and restore exact zoom on Esc",
      palOverViewer && hiddenUnderPal && palClosed && Math.abs(zoomAfterPal - zoomedState.zoom) < 0.01 &&
      helpOverViewer && hiddenUnderHelp && helpClosed && Math.abs(zoomAfterHelp - zoomedState.zoom) < 0.01,
      `pal=${palOverViewer}/${hiddenUnderPal}/${palClosed} z=${zoomedState.zoom}->${zoomAfterPal}, help=${helpOverViewer}/${hiddenUnderHelp}/${helpClosed} z->${zoomAfterHelp}`);

    // Touch tap on " Download original " triggers browser download with exact original bytes while keeping viewer open.
    const dlBtnPt = await decPage.find("Download original");
    let viewerDlBegin = null;
    let viewerDlDone = null;
    if (dlBtnPt) {
      const willBeginP = waitEvent("Browser.downloadWillBegin", () => true, 30000);
      const completedP = downloadsDir
        ? waitEvent("Browser.downloadProgress", (d) => d.params.state === "completed" || d.params.state === "canceled", 30000)
        : Promise.resolve(null);
      await decPage.tap(dlBtnPt[0], dlBtnPt[1], 1);
      viewerDlBegin = await willBeginP;
      viewerDlDone = await completedP;
    }
    const viewerStillOpenAfterDl = (await decPage.text()).includes("exif-portrait.jpg · 80×240") &&
      (await scanPictures()).viewerCount === 1;
    const viewerSavedBytes = downloadsDir && viewerDlBegin?.suggestedFilename
      ? (() => {
          const p = join(downloadsDir, viewerDlBegin.suggestedFilename);
          return existsSync(p) ? readFileSync(p) : null;
        })()
      : null;
    const viewerBytesMatch = !downloadsDir || (viewerSavedBytes !== null && viewerSavedBytes.equals(exifJpg));
    ok("decode: tapping \"Download original\" in picture viewer downloads exact original bytes and keeps viewer open",
      !!dlBtnPt && viewerDlBegin?.suggestedFilename === "exif-portrait.jpg" &&
      (!downloadsDir || viewerDlDone?.state === "completed") && viewerBytesMatch && viewerStillOpenAfterDl,
      `btn=${!!dlBtnPt}, name=${viewerDlBegin?.suggestedFilename ?? "-"}, bytes=${viewerSavedBytes?.length ?? 0}/${exifJpg.length}, open=${viewerStillOpenAfterDl}`);

    // Touch tap the viewer backdrop directly over the viewer canvas -> closes viewer & destroys viewer canvas,
    // leaving visualViewport.scale === 1 and grid taps working immediately.
    const vc = viewerCanvasSnap?.items?.[0];
    if (vc) {
      const tapPt = await decPage.eval(`(() => {
        const c = document.querySelector("#avatars canvas.mr-picture-viewer");
        if (!c) return null;
        const r = c.getBoundingClientRect();
        return [r.left + r.width / 2, r.top + r.height / 2];
      })()`);
      if (tapPt) {
        await decPage.tap(tapPt[0], tapPt[1], 2);
      }
    }
    const viewerClosed = await decPage.waitGone("exif-portrait.jpg · 80×240");
    await sleep(100);
    const vvAfterViewerClose = await decPage.eval(`window.visualViewport?.scale ?? 1`);
    const afterCloseSnap = await scanPictures();
    // Touch tap on the chat grid still works after viewer pinch + download + backdrop tap.
    const formatsRoomPt = await decPage.find("Decode Formats", 0, 26);
    if (formatsRoomPt) {
      await decPage.tap(formatsRoomPt[0], formatsRoomPt[1], 3);
    }
    const tappedGridAfterViewer = !!formatsRoomPt && (await decPage.waitFor(
      (t) => t.split("\n")[0].includes("#Decode Formats Room"),
      "tapped Decode Formats Room after viewer",
      5000,
    ));
    await decPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: false });
    ok("decode: EXIF Rotate90 JPEG renders oriented portrait <canvas> (80x240, top red, bottom blue) and viewer opens/closes on tap",
      openedExif && exifReady && exifPortraitShape && exifTopRedBotBlue && exifViewerTitle &&
      viewerCanvasSnap?.viewerCount === 1 && viewerCanvasSnap?.viewerClass &&
      viewerClosed && Math.abs(vvAfterViewerClose - 1.0) < 0.01 &&
      afterCloseSnap.viewerCount === 0 && !afterCloseSnap.viewerClass && tappedGridAfterViewer,
      `box=${exifItem?.w}x${exifItem?.h} top=${exifItem?.topPx} bot=${exifItem?.botPx} viewer=${viewerCanvasSnap?.viewerCount} closed=${viewerClosed} vv=${vvAfterViewerClose} gridTap=${tappedGridAfterViewer}`);

    // Real Pictures Room: photo, transparent sticker (zero grid half-blocks/text underneath), video play mark, scroll clip, and popup occlusion.
    const openedReal = await openRoom("Real Pictures Room");
    let realReady = false;
    let realSnap = null;
    for (let i = 0; i < 120; i++) {
      const txt = await decPage.text();
      realSnap = await scanPictures();
      if (
        !txt.includes("real-photo.png") &&
        !txt.includes("transparent sticker") &&
        realSnap.inlineCount === 3 &&
        realSnap.halfblocks === 0 &&
        realSnap.items.every((it) => it.bw > 0 && it.gridNonSpace === 0)
      ) {
        realReady = true;
        break;
      }
      await sleep(100);
    }
    // Sticker is 120x80 (~14x5 cells, transparent center alpha=0, opaque magenta edge alpha=255, zero grid glyphs underneath).
    const stickerCanvas = realSnap?.items?.find((it) => it.midPx?.[3] === 0 && it.edgePx?.[3] === 255);
    // Video is 240x160 with playCornerDiff true (play badge drawn in canvas).
    const videoCanvas = realSnap?.items?.find((it) => it.playCornerDiff && it.midPx?.[2] > 100);
    // Scroll slightly so a picture is clipped partially out of view (height shrinks cleanly).
    await decPage.size(1280, 420);
    await sleep(150);
    const smallSnap = await scanPictures();
    const gReal = await decPage.geometry();
    const wheelX = gReal.term.left + gReal.columns * gReal.cellW * 0.7;
    const wheelY = gReal.term.top + gReal.rows * gReal.cellH * 0.4;
    await decPage.cmd("Input.dispatchMouseEvent", { type: "mouseWheel", x: wheelX, y: wheelY, deltaX: 0, deltaY: -120 });
    await sleep(150);
    const clippedSnap = await scanPictures();
    const clippedOk = clippedSnap.inlineCount >= 1 &&
      (clippedSnap.items.some((it) => it.h < smallSnap.items[0]?.h || it.y !== smallSnap.items[0]?.y) || clippedSnap.items.length !== smallSnap.items.length);
    await decPage.size(1280, 800);
    await sleep(150);
    // Open Command Palette (Ctrl-P) over the pictures -> all canvases must occlude (count === 0), never float over popup.
    await decPage.key("p", "KeyP", 80, 2);
    await decPage.waitText("Command palette", 5000);
    await sleep(100);
    const occludedSnap = await scanPictures();
    await decPage.key("Escape", "Escape", 27);
    await decPage.waitGone("Command palette");
    await sleep(100);
    const restoredSnap = await scanPictures();
    ok("realpics: photo, transparent sticker (clean cleared cells), video play mark, clipped scroll, and popup occlusion",
      openedReal && realReady && !!stickerCanvas && !!videoCanvas &&
      clippedOk && occludedSnap.count === 0 && restoredSnap.inlineCount === 3,
      `ready=${realReady} sticker=${!!stickerCanvas} video=${!!videoCanvas} clipped=${clippedOk} occluded=${occludedSnap.count} restored=${restoredSnap.inlineCount}`);

    // Popup clipping check: right-click an inline picture to open the context menu + Quick-React
    // Pill overlapping part of the picture, confirm the `<canvas class="mr-picture-inline">` stays
    // mounted in `#avatars` behind a CSP-clean `clip-path: path(evenodd, ...)`, and confirm closing
    // the menu clears `--mr-avatars-clip` back to `none`.
    const menuTarget = await decPage.eval(`(() => {
      const els = [...document.querySelectorAll('#avatars canvas.mr-picture-inline')];
      els.sort((a, b) => a.getBoundingClientRect().top - b.getBoundingClientRect().top);
      const pick = els[Math.min(1, els.length - 1)] || els[0];
      if (!pick) return null;
      const r = pick.getBoundingClientRect();
      return { x: r.left + Math.min(r.width * 0.65, r.width - 6), y: r.top + Math.min(12, r.height * 0.5) };
    })()`);
    let menuClipCheck = null;
    if (menuTarget) {
      await decPage.cmd("Input.dispatchMouseEvent", { type: "mousePressed", x: menuTarget.x, y: menuTarget.y, button: "right", clickCount: 1 });
      await decPage.cmd("Input.dispatchMouseEvent", { type: "mouseReleased", x: menuTarget.x, y: menuTarget.y, button: "right", clickCount: 1 });
      await decPage.waitFor((t) => t.includes("Reply") && t.includes("Copy"), "context menu over inline picture", 5000);
      await sleep(100);
      menuClipCheck = await decPage.eval(`(() => {
        const box = document.getElementById('avatars');
        const br = box.getBoundingClientRect();
        const clipPath = getComputedStyle(box).clipPath || '';
        const clipVar = box.style.getPropertyValue('--mr-avatars-clip').trim();
        const holes = [...clipPath.matchAll(/M\\s*([\\d.-]+)[,\\s]+([\\d.-]+)\\s*H\\s*([\\d.-]+)\\s*V\\s*([\\d.-]+)\\s*H\\s*[\\d.-]+\\s*Z/gi)]
          .slice(1)
          .map((m) => ({
            left: br.left + Number(m[1]),
            top: br.top + Number(m[2]),
            right: br.left + Number(m[3]),
            bottom: br.top + Number(m[4]),
          }));
        const pics = [...box.querySelectorAll('canvas.mr-picture-inline')];
        const partiallyClipped = pics.some((el) => {
          const r = el.getBoundingClientRect();
          return holes.some((h) => {
            const inter = r.left < h.right - 0.5 && r.right > h.left + 0.5 && r.top < h.bottom - 0.5 && r.bottom > h.top + 0.5;
            const fullyIn = r.left >= h.left - 0.5 && r.right <= h.right + 0.5 && r.top >= h.top - 0.5 && r.bottom <= h.bottom + 0.5;
            return inter && !fullyIn;
          });
        });
        return {
          inlineCount: pics.length,
          clipPath,
          clipVarSet: clipVar.length > 0,
          holeCount: holes.length,
          partiallyClipped,
        };
      })()`);
      await decPage.key("Escape", "Escape", 27);
      await decPage.waitGone("Reply", 5000);
      await sleep(100);
    }
    const afterMenuClip = await decPage.eval(`(() => {
      const box = document.getElementById('avatars');
      return {
        clipPath: getComputedStyle(box).clipPath || '',
        clipVar: box.style.getPropertyValue('--mr-avatars-clip').trim(),
        inlineCount: box.querySelectorAll('canvas.mr-picture-inline').length,
      };
    })()`);
    ok("realpics: context menu clips #avatars with path(evenodd, ...) keeping inline picture mounted and clears on close",
      !!menuClipCheck && menuClipCheck.inlineCount >= 1 &&
      menuClipCheck.clipPath.startsWith("path(") && menuClipCheck.clipPath.includes("evenodd") &&
      menuClipCheck.clipVarSet && menuClipCheck.holeCount >= 1 && menuClipCheck.partiallyClipped &&
      afterMenuClip.clipPath === "none" && afterMenuClip.clipVar === "" && afterMenuClip.inlineCount === 3,
      `open=${JSON.stringify(menuClipCheck)}, closed=${JSON.stringify(afterMenuClip)}`);

    // The emoji picker is an element of the page above the pictures: they stay sharp behind
    // it, and are dimmed with the rest.
    await decPage.key("e", "KeyE", 69, 1); // Alt-E
    let pickerOpen = false;
    for (let i = 0; i < 50 && !pickerOpen; i++) {
      await sleep(100);
      pickerOpen = await decPage.eval("document.getElementById('emoji-overlay')?.hidden === false");
    }
    await sleep(200);
    const behindPicker = await scanPictures();
    const dimsBehind = await decPage.eval("document.getElementById('backdrop')?.hidden === false");
    await decPage.key("Escape", "Escape", 27);
    await sleep(200);
    const afterPicker = await scanPictures();
    ok("realpics: the pictures stay sharp behind the emoji picker",
      pickerOpen && dimsBehind && behindPicker.inlineCount === 3 && behindPicker.halfblocks === 0 &&
      behindPicker.items.every((it) => it.bw > 0) && afterPicker.inlineCount === 3,
      `open=${pickerOpen} dims=${dimsBehind} behind=${behindPicker.inlineCount}/${behindPicker.halfblocks} after=${afterPicker.inlineCount}`);

    // Timeline picture viewer (pictures only, Left=older, Right=newer,
    // ‹/› click, 1x touch swipe vs zoomed pan, Esc back to chat) + flipped gallery viewer.
    const openedSteps = await openRoom("Viewer Steps Room");
    let stepsReady = false;
    for (let i = 0; i < 120; i++) {
      const snap = await scanPictures();
      if (snap.inlineCount === 3 && snap.items.every((it) => it.bw > 0)) {
        stepsReady = true;
        break;
      }
      await sleep(100);
    }
    // Open newest picture (second.png) via Alt-2 -> o: Alt-2 selects the newest message (second.png),
    // and the timeline viewer shows 2/2 (skipping between.mp4!).
    await decPage.key("2", "Digit2", 50, 1);
    await sleep(100);
    await decPage.key("o", "KeyO", 79);
    const tlOpenSecond = await decPage.waitFor(
      (t) => t.includes("2/2 · second.png") && t.includes("Esc close"),
      "timeline viewer on 2/2 second.png",
      10000,
    );
    // Click on-screen `‹` (older) -> skips between.mp4 straight to 1/2 · first.png, then `›` -> 2/2 · second.png!
    const leftArrowPt = await decPage.find("‹");
    if (leftArrowPt) {
      await decPage.click(leftArrowPt[0], leftArrowPt[1]);
    }
    const tlClickOlder = !!leftArrowPt && (await decPage.waitText("1/2 · first.png", 8000));
    const rightArrowPt = await decPage.find("›");
    if (rightArrowPt) {
      await decPage.click(rightArrowPt[0], rightArrowPt[1]);
    }
    const tlClickNewer = !!rightArrowPt && (await decPage.waitText("2/2 · second.png", 8000));
    // ArrowLeft -> older (1/2 · first.png), ArrowRight -> newer (2/2 · second.png).
    await decPage.key("ArrowLeft", "ArrowLeft", 37);
    const tlKeyOlder = await decPage.waitText("1/2 · first.png", 8000);
    await decPage.key("ArrowRight", "ArrowRight", 39);
    const tlKeyNewer = await decPage.waitText("2/2 · second.png", 8000);
    // Touch swipe at 1.0x zoom: swipe right -> older (1/2 · first.png), swipe left -> newer (2/2 · second.png),
    // then swipe right -> older (1/2 · first.png).
    const gStep = await decPage.geometry();
    const scx = gStep.term.left + gStep.columns * gStep.cellW * 0.5;
    const scy = gStep.term.top + gStep.rows * gStep.cellH * 0.5;
    await decPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 2 });
    await decPage.swipeX(scx - 110, scx + 110, scy, 8, 21);
    const tlSwipeOlder = await decPage.waitText("1/2 · first.png", 8000);
    await decPage.swipeX(scx + 110, scx - 110, scy, 8, 22);
    const tlSwipeNewer = await decPage.waitText("2/2 · second.png", 8000);
    await decPage.swipeX(scx - 110, scx + 110, scy, 8, 23);
    const tlSwipeOlder2 = await decPage.waitText("1/2 · first.png", 8000);
    // Wait for first.png viewer canvas to render, then pinch-zoom > 1.5x and drag horizontally:
    // MUST pan without stepping!
    let firstCanvasReady = false;
    for (let i = 0; i < 80; i++) {
      const snap = await scanPictures();
      if (snap.viewerCount === 1) {
        firstCanvasReady = true;
        break;
      }
      await sleep(100);
    }
    let zoomBeforeDrag = 0;
    let zoomAfterDrag = 0;
    let zoomedDragDidNotStep = false;
    let stepResetsZoom = false;
    if (firstCanvasReady) {
      await decPage.pinch(scx, scy, 40, 120, 6);
      await sleep(150);
      zoomBeforeDrag = await decPage.eval(`parseFloat(document.querySelector("#avatars canvas.mr-picture-viewer")?.getAttribute("data-zoom") ?? "0")`);
      await decPage.swipeX(scx + 110, scx - 110, scy, 8, 24);
      await sleep(200);
      const txtAfterZoomDrag = await decPage.text();
      zoomAfterDrag = await decPage.eval(`parseFloat(document.querySelector("#avatars canvas.mr-picture-viewer")?.getAttribute("data-zoom") ?? "0")`);
      zoomedDragDidNotStep = zoomBeforeDrag > 1.5 && zoomAfterDrag > 1.5 && txtAfterZoomDrag.includes("1/2 · first.png");
      // Stepping with ArrowRight while zoomed resets zoom cleanly to 1.0x on the next picture.
      await decPage.key("ArrowRight", "ArrowRight", 39);
      const steppedToSecond = await decPage.waitText("2/2 · second.png", 8000);
      await sleep(150);
      const zoomAfterStep = await decPage.eval(`parseFloat(document.querySelector("#avatars canvas.mr-picture-viewer")?.getAttribute("data-zoom") ?? "0")`);
      stepResetsZoom = steppedToSecond && Math.abs(zoomAfterStep - 1.0) < 0.01;
    }
    await decPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: false });
    // Esc returns straight to chat (NOT Gallery list!).
    await decPage.key("Escape", "Escape", 27);
    const tlEscToChat = await decPage.waitFor(
      (t) => !t.includes("2/2 · second.png") && !t.includes("1/2 · first.png") && t.includes("#Viewer Steps Room") && !t.includes("Media and files —"),
      "Esc from timeline viewer back to chat",
      5000,
    );
    ok("viewer-steps: timeline viewer steps pictures only (‹/› click, Left=older/Right=newer, 1x touch swipe vs zoomed pan, Esc to chat)",
      openedSteps && stepsReady && !!tlOpenSecond && tlClickOlder && tlClickNewer && tlKeyOlder && tlKeyNewer &&
      tlSwipeOlder && tlSwipeNewer && tlSwipeOlder2 && firstCanvasReady && zoomedDragDidNotStep && stepResetsZoom && !!tlEscToChat,
      `open=${!!tlOpenSecond} click=${tlClickOlder}/${tlClickNewer} keys=${tlKeyOlder}/${tlKeyNewer} swipe=${tlSwipeOlder}/${tlSwipeNewer}/${tlSwipeOlder2} zoom=${zoomBeforeDrag}->${zoomAfterDrag} stay=${zoomedDragDidNotStep} reset=${stepResetsZoom} esc=${!!tlEscToChat}`);

    // Gallery viewer in Viewer Steps Room: flipped Left=older / Right=newer (3/3 second -> 2/3 between.mp4 -> 1/3 first -> 2/3 between.mp4, Esc -> list).
    await decPage.key("p", "KeyP", 80, 2);
    await decPage.waitText("Command palette", 5000);
    await decPage.type("media and files");
    await decPage.waitText("Media and files of this room", 5000);
    await decPage.key("Enter", "Enter", 13);
    const galStepsWalked = await decPage.waitFor(
      (t) => t.includes("Media and files —") && t.includes("That is all, back to the room's start"),
      "Viewer Steps gallery walked",
      30000,
    );
    await decPage.key("Enter", "Enter", 13);
    const galTopNewest = await decPage.waitFor(
      (t) => t.includes("3/3 · second.png") && t.includes("Esc back"),
      "gallery viewer on 3/3 second.png",
      8000,
    );
    await decPage.key("ArrowLeft", "ArrowLeft", 37);
    const galLeftVideo = await decPage.waitFor(
      (t) => t.includes("2/3 · between.mp4") && t.includes("Enter play"),
      "gallery viewer Left -> 2/3 between.mp4",
      8000,
    );
    await decPage.key("ArrowLeft", "ArrowLeft", 37);
    const galLeftOldest = await decPage.waitText("1/3 · first.png", 8000);
    await decPage.key("ArrowRight", "ArrowRight", 39);
    const galRightVideo = await decPage.waitText("2/3 · between.mp4", 8000);
    // Gallery viewer 1.0x horizontal touch swipe: swipe right -> older (1/3 first.png), swipe left -> newer (2/3 between.mp4).
    await decPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 2 });
    await decPage.swipeX(scx - 110, scx + 110, scy, 8, 25);
    const galSwipeOlder = await decPage.waitText("1/3 · first.png", 8000);
    await decPage.swipeX(scx + 110, scx - 110, scy, 8, 26);
    const galSwipeNewer = await decPage.waitText("2/3 · between.mp4", 8000);
    await decPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: false });
    await decPage.key("Escape", "Escape", 27);
    const galEscToList = await decPage.waitText("Media and files —", 5000);
    await decPage.key("Escape", "Escape", 27);
    await decPage.waitGone("Media and files —", 5000);
    ok("viewer-steps: gallery viewer flipped direction + 1x touch swipe (Left=older 3/3->2/3->1/3, Right=newer 1/3->2/3, Esc back to gallery list)",
      !!galStepsWalked && !!galTopNewest && !!galLeftVideo && galLeftOldest && galRightVideo && galSwipeOlder && galSwipeNewer && !!galEscToList,
      `walked=${!!galStepsWalked} top=${!!galTopNewest} leftVid=${!!galLeftVideo} oldest=${galLeftOldest} rightVid=${galRightVideo} swipe=${galSwipeOlder}/${galSwipeNewer} esc=${!!galEscToList}`);

    // Decode Refusal Room: 30000x30000 PNG, 30000x30000 JPEG, and corrupt bytes are refused cleanly and Save works.
    await keepDownloads(decPage);
    const openedRefuse = await openRoom("Decode Refusal Room");
    const bombPngRefused = await decPage.waitText("bomb.png — too large to show here", 15000);
    const bombJpgRefused = await decPage.waitText("bomb.jpg — too large to show here", 15000);
    const corruptRefused = await decPage.waitFor(
      (t) => t.includes("corrupt.png — not a picture") || t.includes("corrupt.png — the file is damaged"),
      "corrupt.png refused",
      15000,
    );
    let corruptGifState = { anims: 0, canvases: 0 };
    let corruptGifOk = false;
    for (let i = 0; i < 100; i++) {
      corruptGifState = await decPage.eval(`(() => {
        const anims = document.querySelectorAll("#avatars .mr-picture-anim").length;
        const canvases = [...document.querySelectorAll("#avatars canvas.mr-picture")]
          .filter((c) => c.width > 0 && c.height > 0).length;
        return { anims, canvases };
      })()`);
      const corruptGifText = await decPage.text();
      if (
        corruptGifState.anims === 0 &&
        (corruptGifState.canvases > 0 || /corrupt-gif\.gif\s+—/.test(corruptGifText))
      ) {
        corruptGifOk = true;
        break;
      }
      await sleep(100);
    }
    const refuseText = (bombPngRefused && bombJpgRefused && corruptRefused && corruptGifOk) ? "" : await decPage.text();
    await decPage.key("2", "Digit2", 50, 1);
    await sleep(100);
    await decPage.key("ArrowUp", "ArrowUp", 38);
    await sleep(100);
    const saveDownloadP = waitEvent("Browser.downloadWillBegin", () => true, 15000).catch(() => null);
    await decPage.key("s", "KeyS", 83);
    const saveDownload = await saveDownloadP;
    ok("decode: 30000x30000 PNG/JPEG and corrupt bytes are refused cleanly and Save stays usable",
      openedRefuse && bombPngRefused && bombJpgRefused && corruptRefused && corruptGifOk && !!saveDownload,
      `opened=${openedRefuse} bombPng=${bombPngRefused} bombJpg=${bombJpgRefused} corrupt=${corruptRefused} corruptGif=${JSON.stringify(corruptGifState)}/${corruptGifOk} download=${saveDownload?.suggestedFilename ?? "none"}${refuseText ? " text=" + JSON.stringify(refuseText) : ""}`);

    // 50 distinct image decodes: verify bounded wasm linear memory growth.
    const readWasmMem = async () => {
      const proto = await decPage.cmd("Runtime.evaluate", {
        expression: "WebAssembly.Memory.prototype",
        returnByValue: false,
      });
      const objs = await decPage.cmd("Runtime.queryObjects", {
        prototypeObjectId: proto.result.objectId,
      });
      const res = await decPage.cmd("Runtime.callFunctionOn", {
        objectId: objs.objects.objectId,
        functionDeclaration: "function() { return this.map((m) => m.buffer.byteLength); }",
        returnByValue: true,
      });
      await decPage.cmd("Runtime.releaseObject", { objectId: proto.result.objectId }).catch(() => {});
      await decPage.cmd("Runtime.releaseObject", { objectId: objs.objects.objectId }).catch(() => {});
      const sizes = res?.result?.value ?? [];
      return sizes.length ? Math.max(...sizes) : 0;
    };

    const memBefore = await readWasmMem();
    const openedFifty = await openRoom("Decode 50 Room");
    // Wait for visible newest batch to decode, then PageUp through all 50 images so every
    // single one is requested, header-checked, createImageBitmap-decoded, and sampled.
    const waitNoSpinner = async () => {
      for (let w = 0; w < 80; w++) {
        const txt = await decPage.text();
        if (txt.includes("An event this app cannot read")) return false;
        if (!/[⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏] batch-\d+\.png/.test(txt) && !/\bbatch-\d+\.png\b/.test(txt)) {
          const snap = await scanPictures();
          if (snap.inlineCount >= 1 && snap.halfblocks === 0) return true;
        }
        await sleep(100);
      }
      return false;
    };
    let fiftyClean = await waitNoSpinner();
    await decPage.key("2", "Digit2", 50, 1);
    for (let step = 0; step < 18 && fiftyClean; step++) {
      await decPage.key("PageUp", "PageUp", 33);
      await sleep(150);
      if (!(await waitNoSpinner())) {
        fiftyClean = false;
      }
    }
    const memAfter = await readWasmMem();
    const memDelta = memAfter - memBefore;
    // Leave 50-picture room to a room without real pictures -> zero stale <canvas class="mr-picture"> remain.
    const leftFifty = await openRoom("Decode Refusal Room");
    await sleep(150);
    const afterLeaveSnap = await scanPictures();
    const hbCheck = await scanHalfblocks();
    ok("decode: 50 distinct image decodes leave wasm linear memory bounded (<= 4 MiB growth) and zero stale canvases after leaving room",
      openedFifty && fiftyClean && leftFifty && afterLeaveSnap.count === 0 && hbCheck.count === 0 && memBefore > 0 && memDelta <= 4 * 1024 * 1024,
      `before=${(memBefore / 1048576).toFixed(2)} MiB after=${(memAfter / 1048576).toFixed(2)} MiB delta=${(memDelta / 1024).toFixed(1)} KiB stale=${afterLeaveSnap.count}`);

    // A valid-header PNG whose IDAT fails inside createImageBitmap
    // must NOT flip the page into Safari < 17 fallback mode; a subsequent > 12 MP (12.6 MP)
    // encrypted PNG still decodes and displays cleanly as a real <canvas> picture.
    const fallbackRoom = await newRoom("Decode Fallback Room");
    let badRefused = false;
    let hugeDecoded = false;
    let fallbackNote = "setup failed";
    if (fallbackRoom) {
      await sendEncryptedPicture(fallbackRoom, "bad-idat.png",
        pngAround(64, 64, Buffer.from([0x00, 0x01, 0x02, 0x03, 0xff, 0xfe])), "image/png", { w: 64, h: 64 });
      const openedFallback = await openRoom("Decode Fallback Room");
      badRefused = openedFallback && (await decPage.waitFor(
        (t) => t.includes("bad-idat.png — could not be loaded") || t.includes("bad-idat.png — the file is damaged"),
        "bad-idat.png decode error",
        15000,
      ));
      const grey = [0x80];
      await sendEncryptedPicture(fallbackRoom, "huge-13mp.png", png(4200, 3000, () => grey), "image/png", { w: 4200, h: 3000 });
      for (let w = 0; w < 100 && badRefused && !hugeDecoded; w++) {
        await sleep(150);
        const snap = await scanPictures();
        const txt = await decPage.text();
        fallbackNote = `inline=${snap.inlineCount} tooLarge=${txt.includes("too large to display in this browser")}`;
        if (txt.includes("too large to display in this browser")) break;
        if (snap.inlineCount >= 1) hugeDecoded = true;
      }
    }
    ok("decode: undecodable image leaves ImageBitmapOptions resize enabled so a >12 MP photo still decodes (M1)",
      badRefused && hugeDecoded,
      `badFailed=${badRefused} hugeDecoded=${hugeDecoded} ${fallbackNote}`);

    // Pinch-to-resize in a persisted logged-in session writes text_size into mr.config and survives reload.
    const gPinch = await decPage.geometry();
    await decPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 2 });
    await decPage.pinch(
      gPinch.term.left + gPinch.columns * gPinch.cellW * 0.5,
      gPinch.term.top + gPinch.rows * gPinch.cellH * 0.5,
      40,
      110,
      8,
    );
    await decPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: false });
    await sleep(200);
    const pinchedFont = await decPage.eval(`getComputedStyle(document.documentElement).getPropertyValue("--mr-font-size").trim()`);
    const storedCfg = await decPage.eval(`localStorage.getItem("mr.config") || ""`);
    await decPage.navigate(sessionUrl);
    await decPage.waitFor(
      (t) => isSyncedScreen(t, false),
      "reloaded session synced",
      15000,
    ) && (await afterStart(decPage, "bob"));
    const reloadedFont = await decPage.eval(`getComputedStyle(document.documentElement).getPropertyValue("--mr-font-size").trim()`);
    const expectedPx = parseInt(pinchedFont, 10);
    ok("pinch-to-resize persists text_size in mr.config and survives reload",
      expectedPx > 15 && storedCfg.includes(`text_size = ${expectedPx}`) && reloadedFont === pinchedFont,
      `pinched=${pinchedFont} stored=${storedCfg.includes(`text_size = ${expectedPx}`)} reloaded=${reloadedFont}`);
  } finally {
    await leaveAndLogOut(bobToken, createdRooms);
    await decPage.close().catch(() => {});
  }
}
