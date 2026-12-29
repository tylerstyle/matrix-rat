// Files on their way into the app: from the file window, dropped or pasted, too large. And pictures,
// which leave it without the place and the camera they were taken with.

import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fixturesDir, noted, ok, sessionUrl, sleep } from "./driver/run.mjs";
import { networkUrls } from "./driver/network.mjs";
import { waitEvent } from "./driver/devtools.mjs";
import { demoUrl, Page } from "./driver/page.mjs";
import { afterLogin, isSyncedScreen, putAwayOffers } from "./driver/login.mjs";

// --- 5a-5d. Pictures without their metadata (SMOKE_ONLY=picture-metadata) -----------

// With "Remove picture metadata" on, a photo leaves the page without its place, its camera
// and what follows the picture (a motion photo's video), still turned the way it was and
// with its picture data untouched; a HEIC, which cannot be cleaned, stays in the composer
// and not even an upload of it begins. With the setting off again, the same HEIC goes out
// as it is. The room is not encrypted, so what the server has is what the page sent.
export async function pictureMetadata() {
  const homeserver = new URL(sessionUrl).origin;
  const cs = async (method, path, token, body) => {
    const headers = {};
    if (token) headers.Authorization = `Bearer ${token}`;
    if (body !== undefined) headers["Content-Type"] = "application/json";
    const res = await fetch(`${homeserver}${path}`, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const json = await res.json().catch(() => null);
    return { ok: res.ok, status: res.status, json };
  };
  const PHOTO = "smoke-photo.jpg";
  const HEIC = "smoke-iphone.heic";
  // The files' names are the user's: they must reach no console line.
  noted.named("name", PHOTO, HEIC);

  // What a phone writes into a photo, big-endian: camera, rotation (6: seen turned by a
  // quarter), place. And XMP, which names the place again.
  const MAKE = Buffer.from("SmokeMake\0", "latin1");
  const MODEL = Buffer.from("SmokeCamera 9\0", "latin1");
  const degrees = (...parts) => {
    const out = Buffer.alloc(24);
    parts.forEach(([value, of], i) => {
      out.writeUInt32BE(value, i * 8);
      out.writeUInt32BE(of, i * 8 + 4);
    });
    return out;
  };
  const LATITUDE = degrees([52, 1], [30, 1], [5868, 100]);
  const LONGITUDE = degrees([13, 1], [22, 1], [3972, 100]);
  const exif = () => {
    const entry = (tag, type, count, value) => {
      const out = Buffer.alloc(12);
      out.writeUInt16BE(tag, 0);
      out.writeUInt16BE(type, 2);
      out.writeUInt32BE(count, 4);
      if (Buffer.isBuffer(value)) value.copy(out, 8);
      else if (type === 3) out.writeUInt16BE(value, 8);
      else out.writeUInt32BE(value, 8);
      return out;
    };
    const directory = (...entries) => {
      const count = Buffer.alloc(2);
      count.writeUInt16BE(entries.length, 0);
      return Buffer.concat([count, ...entries, Buffer.alloc(4)]);
    };
    // Four entries each: 2 + 4 * 12 + 4 bytes, the first one after the header's 8.
    const makeAt = 8 + 54;
    const modelAt = makeAt + MAKE.length;
    const gpsAt = modelAt + MODEL.length;
    const latitudeAt = gpsAt + 54;
    return Buffer.concat([
      Buffer.from("Exif\0\0MM\0*\0\0\0\x08", "latin1"),
      directory(
        entry(0x010f, 2, MAKE.length, makeAt),
        entry(0x0110, 2, MODEL.length, modelAt),
        entry(0x0112, 3, 1, 6),
        entry(0x8825, 4, 1, gpsAt),
      ),
      MAKE,
      MODEL,
      directory(
        entry(1, 2, 2, Buffer.from("N\0", "latin1")),
        entry(2, 5, 3, latitudeAt),
        entry(3, 2, 2, Buffer.from("E\0", "latin1")),
        entry(4, 5, 3, latitudeAt + LATITUDE.length),
      ),
      LATITUDE,
      LONGITUDE,
    ]);
  };
  const app1 = (body) => {
    const head = Buffer.from([0xff, 0xe1, 0, 0]);
    head.writeUInt16BE(body.length + 2, 2);
    return Buffer.concat([head, body]);
  };
  const XMP = "GPSLatitude=\"52,30.978N\"";
  const MOTION = "smoke motion photo video";
  const told = {
    make: MAKE.subarray(0, -1),
    model: MODEL.subarray(0, -1),
    latitude: LATITUDE,
    longitude: LONGITUDE,
    xmp: Buffer.from(XMP),
    motion: Buffer.from(MOTION),
  };
  // Which of them `bytes` tells.
  const tells = (bytes) => Object.keys(told).filter((what) => bytes.includes(told[what]));
  // An iPhone's picture as far as anyone looks: its first box says what it is.
  const heic = Buffer.concat([
    Buffer.from("\0\0\0\x18ftypheic\0\0\0\0mif1heic", "latin1"),
    Buffer.from("\0\0\0\x20meta", "latin1"), LATITUDE,
  ]);

  const dir = mkdtempSync(join(tmpdir(), "mr-picture-metadata-"));
  let bobAuth = null;
  let roomId = null;
  const page = await Page.open("picture-metadata", null, 1280, 800, "dark");
  try {
    noted.secret("password", "bobpass");
    bobAuth = (await cs("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user: "bob" },
      password: "bobpass",
      initial_device_display_name: "smoke picture-metadata setup",
    })).json;
    const bobToken = bobAuth?.access_token;
    noted.answered(bobAuth);
    roomId = (await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Photo Place Room",
      preset: "private_chat",
    })).json?.room_id;
    if (roomId) noted.named("room", roomId);

    await page.navigate(sessionUrl);
    await page.waitText("Log in to Matrix", 60000);
    await page.clearField();
    await page.type(homeserver);
    await page.key("Tab", "Tab", 9);
    await page.type("bob");
    await page.key("Tab", "Tab", 9);
    await page.type("bobpass");
    await page.key("Enter", "Enter", 13);
    const synced = await page.waitFor((t) => isSyncedScreen(t), "synced session for picture-metadata", 60000) &&
      (await afterLogin(page, "bob"));
    const sess = await page.eval(`(() => {
      let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
      return { r, p: localStorage.getItem('mr.passphrase') };
    })()`);
    if (sess?.r) {
      noted.kept(sess.r);
    }
    if (sess?.p) noted.secret("passphrase", sess.p);
    await page.key("k", "KeyK", 75, 2);
    await page.type("photo place");
    await page.waitFor(
      (t) => t.split("\n").slice(3).some((l) => l.slice(0, 24).toLowerCase().includes("photo place")),
      "filtered photo place room",
      15000,
    );
    await page.key("Enter", "Enter", 13);
    const opened = synced && (await page.waitFor(
      (t) => t.split("\n")[0].includes("#Photo Place Room"),
      "opened photo place room",
      15000,
    ));

    // The picture itself: 240x80 as it is stored, made by the browser.
    const plain = Buffer.from(await page.eval(`(async () => {
      const canvas = document.createElement("canvas");
      canvas.width = 240; canvas.height = 80;
      const ctx = canvas.getContext("2d");
      ctx.fillStyle = "rgb(230, 30, 30)";
      ctx.fillRect(0, 0, 120, 80);
      ctx.fillStyle = "rgb(30, 60, 230)";
      ctx.fillRect(120, 0, 120, 80);
      const blob = await new Promise((resolve) => canvas.toBlob(resolve, "image/jpeg", 0.9));
      let bin = "";
      for (const byte of new Uint8Array(await blob.arrayBuffer())) bin += String.fromCharCode(byte);
      return btoa(bin);
    })()`), "base64");
    const photo = Buffer.concat([
      plain.subarray(0, 2),
      app1(exif()),
      app1(Buffer.from(`http://ns.adobe.com/xap/1.0/\0<x:xmpmeta exif:${XMP}/>`, "latin1")),
      plain.subarray(2),
      Buffer.from(MOTION),
    ]);
    writeFileSync(join(dir, PHOTO), photo);
    writeFileSync(join(dir, HEIC), heic);
    // The compressed picture, from its scan's header to the end of the image.
    const scan = (jpeg) => jpeg.subarray(jpeg.indexOf(Buffer.from([0xff, 0xda])));

    // The messages the server has of the room, the oldest first.
    const messages = async () => {
      const path = `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/messages?dir=b&limit=50`;
      const chunk = (await cs("GET", path, bobToken)).json?.chunk ?? [];
      return chunk.filter((event) => event.type === "m.room.message").reverse();
    };
    const messageOf = async (name, timeout = 30000) => {
      const end = Date.now() + timeout;
      while (Date.now() < end) {
        const found = (await messages()).find((event) => event.content?.body === name);
        if (found) return found;
        await sleep(250);
      }
      return null;
    };
    const download = async (uri) => {
      const [server, id] = (uri ?? "").replace("mxc://", "").split("/");
      if (!server || !id) return Buffer.alloc(0);
      noted.named("medium", id);
      const res = await fetch(
        `${homeserver}/_matrix/client/v1/media/download/${encodeURIComponent(server)}/${encodeURIComponent(id)}`,
        { headers: { Authorization: `Bearer ${bobToken}` } },
      );
      return res.ok ? Buffer.from(await res.arrayBuffer()) : Buffer.alloc(0);
    };
    // The uploads the page has asked for, of whatever kind.
    const uploads = () => networkUrls
      .filter((url) => /\/_matrix\/(client\/v1\/media|media\/v3)\/(upload|create)(\/|\?|$)/.test(url)).length;
    // Turns the setting over in the command palette; whether it is `to` ("on", "off") then.
    const flip = async (to) => {
      await page.key("p", "KeyP", 80, 2);
      if (!(await page.waitText("Command palette", 5000))) return false;
      await page.type("toggle picture metadata");
      const listed = await page.waitFor(
        (t) => t.includes("⌕ toggle picture metadata") && t.includes("Remove picture metadata"),
        "the palette filtered to the setting",
        5000,
      );
      if (!listed) return false;
      await page.key("Enter", "Enter", 13);
      return page.waitText(`Remove picture metadata: ${to}`, 5000);
    };
    // A file waits in the composer: its name and the ✕ that takes it off, on one line.
    const waits = (name) => (t) => t.split("\n").some((l) => l.includes(name) && l.includes("✕"));
    // Picks `name` with Alt-A; whether it waits in the composer then.
    const pick = async (name) => {
      // An offer that came late is put away first.
      if (!(await putAwayOffers(page, 0)).free) return false;
      const chooserP = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === page.sessionId, 15000);
      await page.key("a", "KeyA", 65, 1);
      const chooser = await chooserP.catch(() => null);
      if (!chooser) return false;
      await page.cmd("DOM.setFileInputFiles", { backendNodeId: chooser.backendNodeId, files: [join(dir, name)] });
      return page.waitFor(waits(name), "the picked file in the composer", 30000);
    };
    await page.cmd("DOM.enable");
    await page.cmd("Page.setInterceptFileChooserDialog", { enabled: true });

    const on = opened && (await putAwayOffers(page, 0)).free && (await flip("on"));
    const uploadsBefore = uploads();
    const picked = on && (await pick(PHOTO));
    if (picked) await page.key("Enter", "Enter", 13);
    const event = picked ? await messageOf(PHOTO) : null;
    const got = await download(event?.content?.url);
    const about = event?.content?.info ?? {};
    const small = about.thumbnail_url ? await download(about.thumbnail_url) : null;
    ok("picture-metadata: a photo reaches the server without its place, its camera and what follows the picture",
      tells(photo).length === Object.keys(told).length && got.length > 0 && tells(got).length === 0 &&
        (small === null || (small.length > 0 && tells(small).length === 0)),
      `on=${on} picked=${picked} sent=${!!event} bytes=${photo.length}->${got.length} ` +
        `still told: ${JSON.stringify(tells(got))} thumbnail=${small?.length ?? "none"}`);
    // As a browser shows it: 80x240, by the rotation that stayed.
    const seen = got.length === 0 ? null : await page.eval(`(async () => {
      const bin = atob(${JSON.stringify(got.toString("base64"))});
      const bytes = Uint8Array.from(bin, (c) => c.charCodeAt(0));
      const bitmap = await createImageBitmap(new Blob([bytes], { type: "image/jpeg" }));
      return [bitmap.width, bitmap.height];
    })()`).catch(() => null);
    ok("picture-metadata: the picture is the same, still turned as it was, and its message tells its size",
      got.length > 0 && scan(got).equals(scan(plain)) && seen?.[0] === 80 && seen?.[1] === 240 &&
        event.content.msgtype === "m.image" && about.mimetype === "image/jpeg" &&
        about.size === got.length && about.w === 80 && about.h === 240,
      `same picture data=${got.length > 0 && scan(got).equals(scan(plain))} seen=${JSON.stringify(seen)} ` +
        `told=${about.w}x${about.h}, ${about.size} bytes, ${about.mimetype}`);
    await page.screenshot("picture-metadata-sent.png").catch(() => {});

    // The composer is empty before the next file is picked.
    const uploadsOfPhoto = uploads() - uploadsBefore;
    const emptied = !!event && (await page.waitFor((t) => !waits(PHOTO)(t), "an empty composer", 15000));
    const uploadsThen = uploads();
    const heicPicked = emptied && (await pick(HEIC));
    if (heicPicked) await page.key("Enter", "Enter", 13);
    const refused = heicPicked && (await page.waitFor(
      (t) => t.includes(`Not sent, its metadata could not be removed: ${HEIC}`),
      "the refusal",
      15000,
    ));
    await page.screenshot("picture-metadata-refused.png").catch(() => {});
    const stays = refused && (await page.waitFor(waits(HEIC), "the refused file in the composer", 5000));
    // Long enough for an upload or a message that should not be.
    await sleep(3000);
    const inRoom = (await messages()).length;
    ok("picture-metadata: a HEIC is refused with the reason, stays in the composer, and nothing of it is sent",
      refused && stays && inRoom === 1 && uploadsOfPhoto >= 1 && uploads() === uploadsThen,
      `picked=${heicPicked} refused=${refused} stays=${stays} messages=${inRoom} ` +
        `uploads: photo ${uploadsOfPhoto}, HEIC ${uploads() - uploadsThen}`);

    // Off again, as the refusal says: the file that waits goes out, and not a byte differs.
    const off = on && (await flip("off"));
    if (off && stays) await page.key("Enter", "Enter", 13);
    const asIs = off && stays ? await messageOf(HEIC) : null;
    const same = (await download(asIs?.content?.url)).equals(heic);
    ok("picture-metadata: with the setting off again, the file that waited goes out as it is",
      off && !!asIs && same, `off=${off} sent=${!!asIs} same=${same}`);
  } finally {
    await page.close().catch(() => {});
    const bobToken = bobAuth?.access_token;
    if (bobToken) {
      if (roomId) {
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, bobToken, {}).catch(() => {});
      }
      await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
    }
    rmSync(dir, { recursive: true, force: true });
  }
}

// --- 6. Files in the shell (step 16): picker, drop, paste, too-large, download -------

export async function files() {
  const page = await Page.open("files", demoUrl);
  await page.waitText("Rooms");
  await page.cmd("DOM.enable");
  await page.cmd("Page.setInterceptFileChooserDialog", { enabled: true });

  // Instrument #file-picker.click() (gesture + attributes) and Blob.prototype.arrayBuffer
  // (to prove >LARGE_FILE files are never read).
  await page.eval(`(() => {
    window.__pickCalls = [];
    window.__reads = [];
    const origClick = HTMLInputElement.prototype.click;
    HTMLInputElement.prototype.click = function () {
      if (this.id === 'file-picker') {
        window.__pickCalls.push({
          active: navigator.userActivation ? navigator.userActivation.isActive : null,
          accept: this.getAttribute('accept'),
          multiple: this.multiple,
        });
      }
      return origClick.apply(this, arguments);
    };
    const origAb = Blob.prototype.arrayBuffer;
    Blob.prototype.arrayBuffer = function () {
      window.__reads.push({ name: typeof this.name === 'string' ? this.name : null, size: this.size });
      return origAb.apply(this, arguments);
    };
    return true;
  })()`);

  const helloPath = join(fixturesDir, "hello.txt");
  const secondPath = join(fixturesDir, "second.txt");
  const avatarPath = join(fixturesDir, "avatar.png");
  const hugePath = join(fixturesDir, "huge.bin");

  // 6a. Clicking the paperclip opens the hidden file picker inside the gesture;
  // DOM.setFileInputFiles attaches multiple files to the composer.
  const clip = await page.find("📎");
  const chooser1P = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === page.sessionId);
  if (clip) await page.click(clip[0], clip[1]);
  const chooser1 = clip ? await chooser1P.catch(() => null) : null;
  const pick1 = (await page.eval("window.__pickCalls[0]")) ?? null;
  if (chooser1) {
    await page.cmd("DOM.setFileInputFiles", {
      backendNodeId: chooser1.backendNodeId,
      files: [helloPath, secondPath],
    });
  }
  const pickedBoth = !!chooser1 && (await page.waitFor(
    (t) => t.includes("hello.txt") && t.includes("second.txt") && t.includes("✕"),
    "both picked chips",
  ));
  ok("file picker: clicking attach opens picker in gesture and attaches multiple files",
    pickedBoth && chooser1?.mode === "selectMultiple" && pick1?.active === true &&
      pick1?.accept === null && pick1?.multiple === true,
    chooser1 ? `mode=${chooser1.mode}, accept=${pick1?.accept}, active=${pick1?.active}` : "no chooser");
  await page.screenshot("12-files-attached.png");

  // Send the attached chips in the demo so the composer clears, then pick hello.txt a
  // second time to verify `input.value = ""` lets the same file trigger `change` again.
  await page.key("Enter", "Enter", 13);
  await page.waitGone("✕", 5000);
  const chooser2P = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === page.sessionId);
  await page.key("a", "KeyA", 65, 1); // Alt-A
  const chooser2 = await chooser2P.catch(() => null);
  if (chooser2) {
    await page.cmd("DOM.setFileInputFiles", {
      backendNodeId: chooser2.backendNodeId,
      files: [helloPath],
    });
  }
  const repicked = !!chooser2 && (await page.waitFor(
    (t) => t.includes("hello.txt") && t.includes("✕"),
    "hello.txt re-attached",
  ));
  ok("file picker: picking the same file a second time still attaches it", repicked);

  // 6b. Cancelling the picker leaves the app and existing chips untouched, and the picker
  // opens cleanly again afterwards.
  const beforeCancel = await page.text();
  const chooser3P = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === page.sessionId);
  await page.key("a", "KeyA", 65, 1); // Alt-A
  const chooser3 = await chooser3P.catch(() => null);
  if (chooser3) {
    await page.cmd("DOM.setFileInputFiles", { backendNodeId: chooser3.backendNodeId, files: [] });
    await page.eval("document.getElementById('file-picker').dispatchEvent(new Event('cancel'))");
  }
  await sleep(300);
  const afterCancel = await page.text();
  const pickerVal = await page.eval("document.getElementById('file-picker').value");
  ok("file picker: cancel leaves the app as it was",
    !!chooser3 && afterCancel === beforeCancel && pickerVal === "");

  // Remove the waiting chip (Backspace in an empty composer) before testing drop/paste.
  await page.key("Backspace", "Backspace", 8);
  await page.waitGone("✕", 5000);

  // 6b2. The browser takes its time to read a file, and another room is opened meanwhile:
  // the file waits in the room it was chosen for.
  const chosenIn = (await page.text()).split("\n")[0];
  await page.eval(`(() => {
    const orig = Blob.prototype.arrayBuffer;
    const gate = new Promise((open) => { window.__openReads = open; });
    Blob.prototype.arrayBuffer = function () {
      return gate.then(() => orig.apply(this, arguments));
    };
    window.__restoreReads = () => { Blob.prototype.arrayBuffer = orig; };
    return true;
  })()`);
  const lateChooserP = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === page.sessionId);
  await page.key("a", "KeyA", 65, 1); // Alt-A
  const lateChooser = await lateChooserP.catch(() => null);
  if (lateChooser) {
    await page.cmd("DOM.setFileInputFiles", {
      backendNodeId: lateChooser.backendNodeId,
      files: [secondPath],
    });
  }
  const readingShown = !!lateChooser && (await page.waitFor(
    (t) => t.includes("Reading"),
    "reading indicator while read is gated",
    5000,
  ));
  const goTo = async (name) => {
    const at = await page.find(name, 0, 25);
    if (at) await page.click(at[0], at[1]);
    return !!at && (await page.waitFor((t) => t.split("\n")[0].includes(name.trim()), `${name} open`, 5000));
  };
  const home = [" rust", " design"].find((name) => chosenIn.includes(name.trim()));
  const elsewhere = home === " rust" ? " design" : " rust";
  const wentOn = await goTo(elsewhere);
  await page.eval("window.__openReads(), window.__restoreReads(), true");
  const waitsThere = await page.waitText("The file waits in the chat you left", 5000);
  const readingGone = !(await page.text()).includes("Reading");
  const notHere = !(await page.text()).includes("second.txt");
  const wentBack = home ? await goTo(home) : false;
  const lateChip = wentBack && (await page.waitFor(
    (t) => t.includes("second.txt") && t.includes("✕"), "the chip where it was chosen", 5000,
  ));
  ok("file picker: a file that is read late waits in the room it was chosen for",
    !!lateChooser && readingShown && wentOn && waitsThere && readingGone && notHere && lateChip,
    JSON.stringify({ chosenIn: chosenIn.trim().slice(0, 40), readingShown, wentOn, waitsThere, readingGone, notHere, wentBack, lateChip }));
  await page.screenshot("12b-file-read-late.png");
  const composerPt = await page.find("Message", 26);
  if (composerPt) await page.click(composerPt[0], composerPt[1]);
  await page.key("Backspace", "Backspace", 8);
  await page.waitGone("✕", 5000);

  // 6c. Avatar picker: opens with accept="image/*" and multiple=false inside the gesture.
  await page.key("F2", "F2", 113);
  const profileRow = (await page.waitText("Profile")) ? await page.find("Profile") : null;
  if (profileRow) await page.click(profileRow[0], profileRow[1]);
  const avatarField = (await page.waitText("Avatar file")) ? await page.find("Avatar file") : null;
  const avatarChooserP = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === page.sessionId);
  if (avatarField) await page.click(avatarField[0], avatarField[1]);
  const avatarChooser = avatarField ? await avatarChooserP.catch(() => null) : null;
  const avatarPick = (await page.eval("window.__pickCalls.at(-1)")) ?? null;
  if (avatarChooser) {
    await page.cmd("DOM.setFileInputFiles", {
      backendNodeId: avatarChooser.backendNodeId,
      files: [avatarPath],
    });
  }
  const avatarReady = !!avatarChooser && (await page.waitText("Picture ready"));
  ok("avatar picker: opens single image/* picker in gesture and loads picture",
    avatarReady && avatarChooser?.mode === "selectSingle" && avatarPick?.active === true &&
      avatarPick?.accept === "image/*" && avatarPick?.multiple === false,
    avatarPick ? `mode=${avatarChooser?.mode}, accept=${avatarPick.accept}, multiple=${avatarPick.multiple}` : "no chooser");
  await page.key("Escape", "Escape", 27);
  await page.waitGone("Avatar file");

  // 6d. Drag and drop: a dropped link (`text/uri-list`) is prevented and ignored (the
  // page stays where it was, nothing attached or pasted); a dropped file sets
  // dropEffect="copy", is prevented, and attaches as a chip in the composer.
  const uriDropResult = await page.eval(`(() => {
    const term = document.getElementById('term');
    const desc = Object.getOwnPropertyDescriptor(DataTransfer.prototype, 'dropEffect');
    const uriDt = new DataTransfer();
    uriDt.setData('text/uri-list', 'https://example.invalid/leave');
    uriDt.setData('text/plain', 'https://example.invalid/leave');
    const uriEffects = [];
    Object.defineProperty(uriDt, 'dropEffect', {
      configurable: true,
      get() { return desc.get.call(this); },
      set(v) { uriEffects.push(v); desc.set.call(this, v); },
    });
    const uriOver = new DragEvent('dragover', { bubbles: true, cancelable: true, dataTransfer: uriDt });
    term.dispatchEvent(uriOver);
    const uriDrop = new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: uriDt });
    term.dispatchEvent(uriDrop);
    return {
      overPrevented: uriOver.defaultPrevented,
      dropPrevented: uriDrop.defaultPrevented,
      uriEffects,
      href: location.href,
    };
  })()`);
  await sleep(250);
  const afterUriDrop = await page.text();
  ok("drag and drop: a dropped text/uri-list is prevented and leaves the page and app alone",
    uriDropResult.overPrevented && uriDropResult.dropPrevented &&
      uriDropResult.uriEffects.includes("none") && uriDropResult.href === demoUrl &&
      !afterUriDrop.includes("example.invalid") && !afterUriDrop.includes("✕"),
    JSON.stringify(uriDropResult));

  const dropResult = await page.eval(`(() => {
    const term = document.getElementById('term');
    const desc = Object.getOwnPropertyDescriptor(DataTransfer.prototype, 'dropEffect');
    const fileDt = new DataTransfer();
    fileDt.items.add(new File(['dropped content\\n'], 'dropped.txt', { type: 'text/plain' }));
    const dropEffects = [];
    Object.defineProperty(fileDt, 'dropEffect', {
      configurable: true,
      get() { return desc.get.call(this); },
      set(v) { dropEffects.push(v); desc.set.call(this, v); },
    });
    const fileOver = new DragEvent('dragover', { bubbles: true, cancelable: true, dataTransfer: fileDt });
    term.dispatchEvent(fileOver);
    const dropEv = new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: fileDt });
    term.dispatchEvent(dropEv);
    return {
      fileOverPrevented: fileOver.defaultPrevented,
      dropEffects,
      dropPrevented: dropEv.defaultPrevented,
    };
  })()`);
  const droppedShown = await page.waitFor(
    (t) => t.includes("dropped.txt") && t.includes("✕"),
    "dropped.txt chip",
  );
  ok("drag and drop: file dragover/drop prevented with copy dropEffect and attached",
    droppedShown && dropResult.fileOverPrevented &&
      dropResult.dropEffects.includes("copy") && dropResult.dropPrevented,
    JSON.stringify(dropResult));

  // 6e. Paste: text-only paste goes to the composer (step 13); a paste carrying a file
  // (even with accompanying text/plain) attaches only the file as a chip (step 16).
  const textPastePrevented = await page.eval(`(() => {
    const textDt = new DataTransfer();
    textDt.setData('text/plain', 'plain-pasted-text');
    const textPaste = new ClipboardEvent('paste', { bubbles: true, cancelable: true, clipboardData: textDt });
    document.dispatchEvent(textPaste);
    return textPaste.defaultPrevented;
  })()`);
  const textPasted = await page.waitText("plain-pasted-text", 5000);
  await page.key("c", "KeyC", 67, 2); // Ctrl-C clears draft
  await page.waitGone("plain-pasted-text", 5000);
  const filePastePrevented = await page.eval(`(() => {
    const fileDt = new DataTransfer();
    const png = Uint8Array.from(atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII='), c => c.charCodeAt(0));
    fileDt.items.add(new File([png], '', { type: 'image/png' }));
    fileDt.setData('text/plain', 'file-name-must-not-paste');
    const filePaste = new ClipboardEvent('paste', { bubbles: true, cancelable: true, clipboardData: fileDt });
    document.dispatchEvent(filePaste);
    return filePaste.defaultPrevented;
  })()`);
  const pastedShown = await page.waitFor(
    (t) => t.includes("image.png") && t.includes("✕"),
    "pasted image.png chip",
  );
  const leakedText = (await page.text()).includes("file-name-must-not-paste");
  ok("paste: text-only paste reaches composer; file paste attaches image.png without pasting text",
    textPasted && textPastePrevented && pastedShown && filePastePrevented && !leakedText,
    `text=${textPasted}, file=${pastedShown}, leakedText=${leakedText}`);

  // 6f. Too-large file (huge.bin, 105,000,000 bytes, just over the 100 MiB the browser
  // sends of one file since 1.6, which a refusal writes as 104 MB): named in UI as too large,
  // NEVER read (0 arrayBuffer calls).
  await page.eval("window.__reads = []");
  const hugeChooserP = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === page.sessionId);
  await page.key("a", "KeyA", 65, 1); // Alt-A
  const hugeChooser = await hugeChooserP.catch(() => null);
  if (hugeChooser) {
    await page.cmd("DOM.setFileInputFiles", {
      backendNodeId: hugeChooser.backendNodeId,
      files: [hugePath],
    });
  }
  const hugeToast = !!hugeChooser && (await page.waitFor(
    (t) => t.includes("huge.bin is") && t.includes("too large to send from the browser (limit 104 MB)"),
    "huge.bin refused"));
  const hugeReads = await page.eval("window.__reads.slice()");
  ok("too-large file (picker): named as too large and never read",
    hugeToast && hugeReads.length === 0,
    `reads=${hugeReads.length}`);
  await page.screenshot("13-too-large.png");

  // Also check a synthetic >100 MB dropped file (150 MB) is refused without reading.
  await page.eval(`(() => {
    window.__reads = [];
    const f = new File(['x'], 'giant.mkv', { type: 'video/x-matroska' });
    Object.defineProperty(f, 'size', { value: 150000000 });
    const dt = new DataTransfer();
    dt.items.add(f);
    const ev = new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt });
    document.dispatchEvent(ev);
    return true;
  })()`);
  const giantToast = await page.waitText("giant.mkv is 150 MB, too large to send");
  const giantReads = await page.eval("window.__reads.slice()");
  ok("too-large file (drop): named as too large and never read",
    giantToast && giantReads.length === 0,
    `reads=${giantReads.length}`);
}
