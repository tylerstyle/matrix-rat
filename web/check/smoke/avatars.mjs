// The small pictures of people and rooms: that they lie exactly over their place in the grid, go
// where a popup covers them, and can be changed.

import { deflateSync } from "node:zlib";
import { noted, ok, sessionUrl, sleep } from "./driver/run.mjs";
import { GRID, Page } from "./driver/page.mjs";
import { afterLogin, isSyncedScreen, logOut } from "./driver/login.mjs";

// --- 5a-2. Browser picture avatars (Task 130): live dev homeserver ------------------

export async function avatars() {
  const homeserver = new URL(sessionUrl).origin;
  const crcTable = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = (c & 1) ? (0xedb88320 ^ (c >>> 1)) : (c >>> 1);
    crcTable[n] = c >>> 0;
  }
  const crc32 = (buf) => {
    let c = 0xffffffff;
    for (const b of buf) c = crcTable[(c ^ b) & 0xff] ^ (c >>> 8);
    return (c ^ 0xffffffff) >>> 0;
  };
  const pngChunk = (type, data) => {
    const t = Buffer.from(type, "ascii");
    const len = Buffer.alloc(4);
    len.writeUInt32BE(data.length, 0);
    const body = Buffer.concat([t, data]);
    const crc = Buffer.alloc(4);
    crc.writeUInt32BE(crc32(body), 0);
    return Buffer.concat([len, body, crc]);
  };
  const makePng = (w, h, fill, border) => {
    const raw = Buffer.alloc((w * 4 + 1) * h);
    for (let y = 0; y < h; y++) {
      const row = y * (w * 4 + 1);
      raw[row] = 0;
      for (let x = 0; x < w; x++) {
        const edge = x < 8 || y < 8 || x >= w - 8 || y >= h - 8;
        const [r, g, b, a] = edge ? border : fill;
        const p = row + 1 + x * 4;
        raw[p] = r; raw[p + 1] = g; raw[p + 2] = b; raw[p + 3] = a;
      }
    }
    const ihdr = Buffer.alloc(13);
    ihdr.writeUInt32BE(w, 0);
    ihdr.writeUInt32BE(h, 4);
    ihdr[8] = 8; ihdr[9] = 6; // 8-bit RGBA
    return Buffer.concat([
      Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
      pngChunk("IHDR", ihdr),
      pngChunk("IDAT", deflateSync(raw)),
      pngChunk("IEND", Buffer.alloc(0)),
    ]);
  };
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
  const csLogin = async (user, password) => {
    noted.secret("password", password);
    const r = await cs("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user },
      password,
      initial_device_display_name: "smoke avatars setup",
    });
    noted.answered(r.json);
    return r.json;
  };
  const csUpload = async (token, name, bytes) => {
    const r = await cs(
      "POST",
      `/_matrix/media/v3/upload?filename=${encodeURIComponent(name)}`,
      token,
      bytes,
      "image/png",
    );
    return r.json?.content_uri ?? null;
  };

  let aliceAuth = null;
  let bobAuth = null;
  let prevAliceAvatar = null;
  let prevBobAvatar = null;
  let prevDirect = null;
  let dirRoomId = null;
  let l4Alias = null;
  const createdRooms = [];
  const avPage = await Page.open("avatars", sessionUrl, 1280, 800, "dark");
  await avPage.cmd("Emulation.setDeviceMetricsOverride", {
    width: 1280,
    height: 800,
    deviceScaleFactor: 2,
    mobile: false,
  });
  // Spy on PNG blob: URL creation/revocation and persist across logout reload so the
  // logout check proves every created avatar blob: URL was explicitly revoked.
  await avPage.eval(`(() => {
    const key = 'mr.smoke.avBlobs';
    const state = { created: [], revoked: [] };
    const save = () => {
      try { sessionStorage.setItem(key, JSON.stringify(state)); } catch (e) {}
    };
    save();
    const origCreate = URL.createObjectURL.bind(URL);
    const origRevoke = URL.revokeObjectURL.bind(URL);
    URL.createObjectURL = (obj) => {
      const u = origCreate(obj);
      if (obj && obj.type === 'image/png') {
        state.created.push(u);
        save();
      }
      return u;
    };
    URL.revokeObjectURL = (u) => {
      if (state.created.includes(u) && !state.revoked.includes(u)) {
        state.revoked.push(u);
        save();
      }
      return origRevoke(u);
    };
    window.__avBlobState = state;
    return true;
  })()`);

  try {
    aliceAuth = await csLogin("alice", "alicepass");
    bobAuth = await csLogin("bob", "bobpass");
    const aliceToken = aliceAuth?.access_token;
    const bobToken = bobAuth?.access_token;
    const aliceId = aliceAuth?.user_id;
    const bobId = bobAuth?.user_id;
    if (aliceId) noted.named("user", aliceId);
    if (bobId) noted.named("user", bobId);

    prevAliceAvatar = (await cs("GET", `/_matrix/client/v3/profile/${encodeURIComponent(aliceId)}/avatar_url`, aliceToken)).json?.avatar_url ?? null;
    prevBobAvatar = (await cs("GET", `/_matrix/client/v3/profile/${encodeURIComponent(bobId)}/avatar_url`, bobToken)).json?.avatar_url ?? null;
    const bobDisplayRes = await cs("GET", `/_matrix/client/v3/profile/${encodeURIComponent(bobId)}/displayname`, bobToken);
    const bobDisplayName = (bobDisplayRes.ok && typeof bobDisplayRes.json?.displayname === "string" && bobDisplayRes.json.displayname.trim())
      ? bobDisplayRes.json.displayname.trim()
      : "bob";
    const prevDirectRes = await cs("GET", `/_matrix/client/v3/user/${encodeURIComponent(bobId)}/account_data/m.direct`, bobToken);
    prevDirect = prevDirectRes.ok && prevDirectRes.json && !prevDirectRes.json.errcode ? prevDirectRes.json : {};

    const roomPng = makePng(96, 96, [32, 104, 224, 255], [240, 200, 64, 255]);
    const alicePng = makePng(96, 96, [224, 48, 84, 255], [248, 240, 220, 255]);
    const bobPng = makePng(96, 96, [24, 168, 144, 255], [200, 248, 236, 255]);
    const photoPng = makePng(120, 80, [224, 132, 48, 255], [48, 64, 128, 255]);

    const roomMxc = await csUpload(bobToken, "room-avatar.png", roomPng);
    const aliceMxc = await csUpload(aliceToken, "alice-avatar.png", alicePng);
    const bobMxc = await csUpload(bobToken, "bob-avatar.png", bobPng);
    const photoMxc = await csUpload(bobToken, "photo.png", photoPng);

    await cs("PUT", `/_matrix/client/v3/profile/${encodeURIComponent(aliceId)}/avatar_url`, aliceToken, { avatar_url: aliceMxc });
    await cs("PUT", `/_matrix/client/v3/profile/${encodeURIComponent(bobId)}/avatar_url`, bobToken, { avatar_url: bobMxc });

    // Create 20 filler rooms with roomMxc so bob's sidebar overflows vertically even on a
    // clean homeserver at 1280x800 (making scroll + clipped top/bottom halves deterministic).
    for (let i = 1; i <= 20; i++) {
      const r = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
        name: `Scroll Filler ${String(i).padStart(2, "0")}`,
        preset: "private_chat",
        initial_state: [{ type: "m.room.avatar", state_key: "", content: { url: roomMxc } }],
      });
      if (r.json?.room_id) createdRooms.push(r.json.room_id);
    }

    // Create a direct chat with alice so alice appears in bob's People list with her user
    // avatar, and send an unread message from alice so the DM appears in the rooms bar.
    const dmRoom = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      is_direct: true,
      preset: "trusted_private_chat",
      invite: [aliceId],
    });
    const dmRoomId = dmRoom.json?.room_id;
    if (dmRoomId) {
      createdRooms.push(dmRoomId);
      await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(dmRoomId)}/join`, aliceToken, {});
      const nextDirect = { ...prevDirect, [aliceId]: [...(prevDirect[aliceId] ?? []), dmRoomId] };
      await cs("PUT", `/_matrix/client/v3/user/${encodeURIComponent(bobId)}/account_data/m.direct`, bobToken, nextDirect);
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(dmRoomId)}/send/m.room.message/av-dm-1`, aliceToken, {
        msgtype: "m.text",
        body: "unread ping for rooms bar",
      });
    }

    // Create a public room with alice so Continuwuity's user directory indexes alice (and
    // her avatar_url) for the People search + User info popup checks. Unlisted & deleted in finally.
    const dirRoom = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Directory Room",
      preset: "public_chat",
      visibility: "public",
      invite: [aliceId],
      initial_state: [{ type: "m.room.avatar", state_key: "", content: { url: roomMxc } }],
    });
    if (dirRoom.json?.room_id) {
      dirRoomId = dirRoom.json.room_id;
      createdRooms.push(dirRoomId);
      await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(dirRoomId)}/join`, aliceToken, {});
    }

    // Create a room with a unique random alias (`#g<6 base36>:localhost`) and matching name
    // (so room completion keeps secondary empty -> 24-col popup width) for the L4 phone
    // partial-overlap check; retry once on `M_ROOM_IN_USE`.
    const randomBase36 = () => Math.random().toString(36).slice(2, 8).padEnd(6, "0");
    let l4Local = `g${randomBase36()}`;
    let l4Room = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: `#${l4Local}:localhost`,
      preset: "private_chat",
      room_alias_name: l4Local,
    });
    if (l4Room.json?.errcode === "M_ROOM_IN_USE") {
      l4Local = `g${randomBase36()}`;
      l4Room = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
        name: `#${l4Local}:localhost`,
        preset: "private_chat",
        room_alias_name: l4Local,
      });
    }
    if (l4Room.json?.room_id) {
      createdRooms.push(l4Room.json.room_id);
      l4Alias = `#${l4Local}:localhost`;
    }

    // Create "Avatar Room" (as bob alone) with room avatar + one image message (for viewer
    // and Room picture popup checks; solo room so room.avatar_url() is unmistakably roomMxc).
    const avRoom = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Avatar Room",
      preset: "private_chat",
      initial_state: [{ type: "m.room.avatar", state_key: "", content: { url: roomMxc } }],
    });
    const avRoomId = avRoom.json?.room_id;
    if (avRoomId) {
      createdRooms.push(avRoomId);
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(avRoomId)}/send/m.room.message/av-photo-1`, bobToken, {
        msgtype: "m.image",
        body: "photo.png",
        url: photoMxc,
        info: { mimetype: "image/png", w: 120, h: 80, size: photoPng.length },
      });
    }

    // Log in as bob in the browser (bob has far fewer pending invites than alice on the
    // shared dev homeserver so sync settles in a single pass).
    await avPage.waitText("Log in to Matrix", 60000);
    await avPage.clearField();
    await avPage.type(homeserver);
    await avPage.key("Tab", "Tab", 9);
    await avPage.type("bob");
    await avPage.key("Tab", "Tab", 9);
    await avPage.type("bobpass");
    await avPage.key("Enter", "Enter", 13);

    // What bob's account puts over everything by itself (OFFERS) goes away first,
    // or it covers the chat whose pictures are checked and takes the keys.
    const syncedAv = await avPage.waitFor(
      (t) => isSyncedScreen(t, false),
      "synced session for avatars",
      60000,
    ) && (await afterLogin(avPage, "bob"));
    const avSess = await avPage.eval(`(() => {
      let r = null; try { r = JSON.parse(localStorage.getItem('mr.session')); } catch (e) {}
      return { r, p: localStorage.getItem('mr.passphrase') };
    })()`);
    if (avSess?.r) {
      noted.kept(avSess.r);
    }
    if (avSess?.p) noted.secret("passphrase", avSess.p);

    // Scroll the sidebar to People + Avatar Room (at top on a clean homeserver; scrolling
    // past pending Invites if any exist on a shared homeserver).
    const readSidebarPoint = () => avPage.eval(`(() => {
      const r = document.getElementById('term').getBoundingClientRect();
      return [r.left + Math.min(80, r.width * 0.25), r.top + r.height * 0.5];
    })()`);
    const sidebarPoint = await readSidebarPoint();
    const readSidebarText = () => avPage.eval(`(() => {
      const g = ${GRID};
      if (!g) return "";
      return [...g.children].map((pre) => (pre.textContent || "").slice(0, 26)).join("\\n");
    })()`);
    const scrollToTargetRooms = async (needPeople = true) => {
      await avPage.key("1", "Digit1", 49, 1); // Alt-1 focus sidebar
      await sleep(120);
      const pt = await readSidebarPoint();
      const ready = (st) => st.includes("Avatar Room") && (!needPeople || /^│ People\s*│/m.test(st));
      // Scroll back up to the top of the room list first (mouseWheel works even while the
      // sidebar filter field holds keyboard focus).
      for (let up = 0; up < 15; up++) {
        if (ready(await readSidebarText())) return true;
        await avPage.cmd("Input.dispatchMouseEvent", {
          type: "mouseWheel",
          x: pt[0],
          y: pt[1],
          deltaX: 0,
          deltaY: -600,
        });
        await sleep(60);
      }
      // On a DB with pending Invites above People, scroll down until People + Avatar Room show.
      for (let step = 0; step < 25; step++) {
        if (ready(await readSidebarText())) return true;
        await avPage.cmd("Input.dispatchMouseEvent", {
          type: "mouseWheel",
          x: pt[0],
          y: pt[1],
          deltaX: 0,
          deltaY: 120,
        });
        await sleep(80);
      }
      return ready(await readSidebarText());
    };
    let bothInSidebar = false;
    for (let attempt = 0; attempt < 20; attempt++) {
      if (await scrollToTargetRooms(true)) {
        bothInSidebar = true;
        break;
      }
      await sleep(300);
    }
    // Let initial sync finish settling all newly created rooms before measuring/clicking.
    await sleep(600);

    const readAvatars = () => avPage.eval(`(() => {
      const box = document.getElementById('avatars');
      const grid = ${GRID};
      if (!box || !grid) return { count: 0, legacyCanvasCount: 0, items: [], rows: [] };
      const rows = [...grid.children].map((pre, y) => ({ y, text: pre.textContent || '' }));
      const legacyCanvasCount = box.querySelectorAll('canvas.mr-avatar').length;
      const probe = document.createElement('canvas');
      probe.width = 1;
      probe.height = 1;
      const pctx = probe.getContext('2d', { willReadFrequently: true });
      const sampleCenter = (img) => {
        if (!img || !img.complete || img.naturalWidth <= 0 || img.naturalHeight <= 0 || !pctx) return null;
        pctx.clearRect(0, 0, 1, 1);
        pctx.drawImage(img, Math.floor(img.naturalWidth / 2), Math.floor(img.naturalHeight / 2), 1, 1, 0, 0, 1, 1);
        const d = pctx.getImageData(0, 0, 1, 1).data;
        return [d[0], d[1], d[2], d[3]];
      };
      const items = [...box.querySelectorAll('.mr-avatar')].map((el) => {
        const img = el.querySelector('img.mr-avatar-img');
        const r = el.getBoundingClientRect();
        const cs = getComputedStyle(el);
        const ir = img ? img.getBoundingClientRect() : null;
        const ics = img ? getComputedStyle(img) : null;
        return {
          tag: el.tagName,
          imgTag: img?.tagName ?? null,
          src: img?.getAttribute('src') ?? '',
          complete: !!img?.complete,
          naturalWidth: img?.naturalWidth ?? 0,
          naturalHeight: img?.naturalHeight ?? 0,
          draggable: img?.draggable ?? null,
          decoding: img?.getAttribute('decoding') ?? null,
          classes: [...el.classList],
          rect: { left: r.left, top: r.top, right: r.right, bottom: r.bottom, w: r.width, h: r.height },
          imgRect: ir ? { left: ir.left, top: ir.top, right: ir.right, bottom: ir.bottom, w: ir.width, h: ir.height } : null,
          imgMarginTop: ics ? parseFloat(ics.marginTop) || 0 : 0,
          borderRadius: cs.borderRadius,
          overflow: cs.overflow,
          corners: {
            tl: cs.borderTopLeftRadius,
            tr: cs.borderTopRightRadius,
            bl: cs.borderBottomLeftRadius,
            br: cs.borderBottomRightRadius,
          },
          pointerEvents: cs.pointerEvents,
          imgPointerEvents: ics?.pointerEvents ?? null,
          imgUserSelect: ics?.userSelect ?? ics?.webkitUserSelect ?? null,
          px: sampleCenter(img),
        };
      });
      const tileAtRow = (rowY, tileCols) => {
        const tileCol = 2;
        const tileRows = tileCols >= 4 ? 2 : 1;
        const topPre = grid.children[rowY];
        const botPre = grid.children[rowY + tileRows - 1];
        if (!topPre || !botPre || tileCols < 2 || tileCol + tileCols - 1 >= topPre.children.length) return null;
        const a = topPre.children[tileCol].getBoundingClientRect();
        const b = botPre.children[tileCol + tileCols - 1].getBoundingClientRect();
        return { y: rowY, col: tileCol, cols: tileCols, rows: tileRows, left: a.left, top: a.top, right: b.right, bottom: b.bottom };
      };
      const sidebarTileRectFor = (needle) => {
        const hit = rows.find((row) => row.text.slice(0, 26).includes(needle));
        if (!hit) return null;
        const idx = hit.text.slice(0, 26).indexOf(needle);
        return tileAtRow(hit.y, idx - 3);
      };
      const peopleTileRect = () => {
        // The first DM row directly beneath the "People" section header (never confused with
        // pending Invites above it). Count leading spaces before the name (cleared tile + 1
        // gap space -> 3 spaces for 2x1, 5 spaces for 4x2) so names starting with a digit
        // like "2 people" never misclassify as 4x2.
        const hdr = rows.find((row) => /^│ People\\s*│/.test(row.text.slice(0, 26)));
        if (!hdr || hdr.y + 1 >= rows.length) return null;
        const rowText = rows[hdr.y + 1].text.slice(0, 26);
        const leadSpaces = (rowText.slice(2).match(/^(\\s*)/)?.[1] ?? "").length;
        const cols = leadSpaces >= 5 ? 4 : 2;
        return tileAtRow(hdr.y + 1, cols);
      };
      return {
        count: items.length,
        legacyCanvasCount,
        items,
        roomTile: sidebarTileRectFor('Avatar Room'),
        peerTile: peopleTileRect(),
      };
    })()`);

    // Wait for both the room avatar, alice's user avatar, and bob's composer avatar to render.
    let snap = null;
    for (let i = 0; i < 150; i++) {
      snap = await readAvatars();
      const hasRoom = snap.items.some((c) => c.classes.includes("mr-avatar-room") && c.px && c.px[2] > 180);
      const hasPeer = snap.items.some((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[0] > 180);
      if (hasRoom && hasPeer) break;
      await sleep(100);
    }
    const closeRect = (a, b) => !!a && !!b &&
      Math.abs(a.left - b.left) <= 1.0 && Math.abs(a.top - b.top) <= 1.0 &&
      Math.abs(a.right - b.right) <= 1.0 && Math.abs(a.bottom - b.bottom) <= 1.0;

    // Open Avatar Room reliably (re-read its current row right before clicking and verify
    // the chat title switches to "#Avatar Room").
    for (let tries = 0; tries < 5; tries++) {
      snap = await readAvatars();
      if (snap?.roomTile) {
        await avPage.click(snap.roomTile.right + 20, (snap.roomTile.top + snap.roomTile.bottom) / 2);
      }
      if (await avPage.waitText("#Avatar Room", 3000)) break;
      await scrollToTargetRooms(true);
      await sleep(150);
    }
    await sleep(250);
    snap = await readAvatars();

    const validBlobImg = (c) => !!c &&
      c.tag === "DIV" && c.imgTag === "IMG" &&
      c.src.startsWith("blob:") && c.complete &&
      c.naturalWidth === 96 && c.naturalHeight === 96 &&
      c.overflow === "hidden" && c.pointerEvents === "none" &&
      c.imgPointerEvents === "none" && c.imgUserSelect === "none" &&
      c.draggable === false;

    const roomAvatar = snap?.items.find((c) => c.classes.includes("mr-avatar-room") && closeRect(c.rect, snap.roomTile));
    const peerAvatar = snap?.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[0] > 180 && closeRect(c.rect, snap.peerTile));
    const ownAvatar = snap?.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[1] > 130 && c.px[0] < 80);
    const createdBlobs = await avPage.eval("window.__avBlobState.created.slice()");
    ok("avatars: room list <img> on blob: URL (rounded square) aligns within 1 px with zero avatar canvases",
      syncedAv && bothInSidebar && snap.legacyCanvasCount === 0 && validBlobImg(roomAvatar) &&
        closeRect(roomAvatar.rect, snap.roomTile) && roomAvatar.px?.[2] > 180 &&
        createdBlobs.includes(roomAvatar.src) &&
        roomAvatar.borderRadius !== "0px" && roomAvatar.borderRadius !== "50%",
      roomAvatar ? `legacy=${snap.legacyCanvasCount} nat=${roomAvatar.naturalWidth}x${roomAvatar.naturalHeight} rect=${JSON.stringify(roomAvatar.rect)} tile=${JSON.stringify(snap.roomTile)} r=${roomAvatar.borderRadius} px=${roomAvatar.px} pe=${roomAvatar.imgPointerEvents} us=${roomAvatar.imgUserSelect} drag=${roomAvatar.draggable}` : `both=${bothInSidebar} count=${snap?.count ?? 0}`);
    ok("avatars: people list <img> on blob: URL (circular) aligns within 1 px",
      syncedAv && bothInSidebar && snap.legacyCanvasCount === 0 && validBlobImg(peerAvatar) &&
        closeRect(peerAvatar.rect, snap.peerTile) && peerAvatar.px?.[0] > 180 &&
        createdBlobs.includes(peerAvatar.src) && peerAvatar.borderRadius === "50%",
      peerAvatar ? `nat=${peerAvatar.naturalWidth}x${peerAvatar.naturalHeight} rect=${JSON.stringify(peerAvatar.rect)} tile=${JSON.stringify(snap.peerTile)} r=${peerAvatar.borderRadius} px=${peerAvatar.px}` : `both=${bothInSidebar} count=${snap?.count ?? 0}`);
    ok("avatars: composer own-profile pill <img> on blob: URL (circular) renders with right pixels",
      validBlobImg(ownAvatar) && ownAvatar.px?.[1] > 130 && ownAvatar.px?.[0] < 80 &&
        createdBlobs.includes(ownAvatar.src) && ownAvatar.borderRadius === "50%",
      ownAvatar ? `nat=${ownAvatar.naturalWidth}x${ownAvatar.naturalHeight} r=${ownAvatar.borderRadius} px=${ownAvatar.px}` : `count=${snap?.count ?? 0}`);
    await avPage.screenshot("14-avatars-sidebar.png");

    // DPR-only changes (1x -> 3x -> 2x, no resize): native <img> elements stay aligned
    // within 1 px with the exact same cached blob: URLs and zero canvas churn.
    const blobsBeforeDpr = await avPage.eval("window.__avBlobState.created.length");
    const checkDpr = async (dpr) => {
      await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 1280, height: 800, deviceScaleFactor: dpr, mobile: false });
      await sleep(150);
      return await readAvatars();
    };
    const snap1x = await checkDpr(1);
    const room1x = snap1x.items.find((c) => c.classes.includes("mr-avatar-room") && closeRect(c.rect, snap1x.roomTile));
    const own1x = snap1x.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[1] > 130 && c.px[0] < 80);
    await avPage.screenshot("14-avatars-dpr-1x.png");
    const snap3x = await checkDpr(3);
    const room3x = snap3x.items.find((c) => c.classes.includes("mr-avatar-room") && closeRect(c.rect, snap3x.roomTile));
    const own3x = snap3x.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[1] > 130 && c.px[0] < 80);
    await avPage.screenshot("14-avatars-dpr-3x.png");
    const snap2xAgain = await checkDpr(2);
    const room2xAgain = snap2xAgain.items.find((c) => c.classes.includes("mr-avatar-room") && closeRect(c.rect, snap2xAgain.roomTile));
    const own2xAgain = snap2xAgain.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[1] > 130 && c.px[0] < 80);
    const blobsAfterDpr = await avPage.eval("window.__avBlobState.created.length");
    ok("avatars: DPR-only changes (1x -> 3x -> 2x) keep <img> alignment and reuse cached blob: URLs",
      snap1x.legacyCanvasCount === 0 && snap3x.legacyCanvasCount === 0 && snap2xAgain.legacyCanvasCount === 0 &&
        validBlobImg(room1x) && validBlobImg(own1x) &&
        validBlobImg(room3x) && validBlobImg(own3x) &&
        validBlobImg(room2xAgain) && validBlobImg(own2xAgain) &&
        room1x.src === roomAvatar.src && room3x.src === roomAvatar.src && room2xAgain.src === roomAvatar.src &&
        own1x.src === ownAvatar.src && own3x.src === ownAvatar.src && own2xAgain.src === ownAvatar.src &&
        blobsAfterDpr === blobsBeforeDpr,
      `blobs=${blobsBeforeDpr}->${blobsAfterDpr}, r1=${!!room1x}, r3=${!!room3x}, r2=${!!room2xAgain}`);

    // Clipped top and bottom halves in 4x2 preview mode: shrink height briefly so the
    // 12+ avatar-bearing rooms overflow well past the top pending invites, then scroll
    // down by odd wheel steps (3 rows) so both top and bottom edges clip 4x2 avatars.
    let sawClipTop = null;
    let sawClipBottom = null;
    await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 1280, height: 500, deviceScaleFactor: 2, mobile: false });
    await sleep(200);
    await avPage.key("1", "Digit1", 49, 1);
    await sleep(100);
    await avPage.key("Home", "Home", 36);
    await sleep(150);
    const clipSidebarPt = await avPage.eval(`(() => {
      const r = document.getElementById('term').getBoundingClientRect();
      return [r.left + 80, r.top + r.height * 0.5];
    })()`);
    for (let step = 0; step < 18 && (!sawClipTop || !sawClipBottom); step++) {
      await avPage.cmd("Input.dispatchMouseEvent", {
        type: "mouseWheel",
        x: clipSidebarPt[0],
        y: clipSidebarPt[1],
        deltaX: 0,
        deltaY: 120,
      });
      await sleep(120);
      const cur = await readAvatars();
      if (!sawClipTop) sawClipTop = cur.items.find((c) => c.classes.includes("mr-avatar-clip-top")) ?? null;
      if (!sawClipBottom) sawClipBottom = cur.items.find((c) => c.classes.includes("mr-avatar-clip-bottom")) ?? null;
      if (sawClipTop && sawClipBottom) break;
    }
    if (!sawClipTop || !sawClipBottom) {
      // Flip viewport height by 1 row (~18 px) to flip sidebar inner-height parity if needed.
      await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 1280, height: 482, deviceScaleFactor: 2, mobile: false });
      await sleep(180);
      for (let step = 0; step < 10 && (!sawClipTop || !sawClipBottom); step++) {
        await avPage.cmd("Input.dispatchMouseEvent", {
          type: "mouseWheel",
          x: clipSidebarPt[0],
          y: clipSidebarPt[1],
          deltaX: 0,
          deltaY: step < 5 ? -120 : 120,
        });
        await sleep(120);
        const cur = await readAvatars();
        if (!sawClipTop) sawClipTop = cur.items.find((c) => c.classes.includes("mr-avatar-clip-top")) ?? null;
        if (!sawClipBottom) sawClipBottom = cur.items.find((c) => c.classes.includes("mr-avatar-clip-bottom")) ?? null;
      }
    }
    // Scrolling back up over already-seen rooms changes clipped <-> unclipped tiles purely
    // in CSS without creating extra blob: URLs.
    const blobsBeforeScrollBack = await avPage.eval("window.__avBlobState.created.length");
    for (let up = 0; up < 6; up++) {
      await avPage.cmd("Input.dispatchMouseEvent", {
        type: "mouseWheel",
        x: clipSidebarPt[0],
        y: clipSidebarPt[1],
        deltaX: 0,
        deltaY: -120,
      });
      await sleep(60);
    }
    const blobsAfterScrollBack = await avPage.eval("window.__avBlobState.created.length");
    await avPage.screenshot("14-avatars-clipped.png");
    await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 1280, height: 800, deviceScaleFactor: 2, mobile: false });
    await sleep(200);
    const topFlat = !!sawClipTop &&
      sawClipTop.corners.tl === "0px" && sawClipTop.corners.tr === "0px" &&
      sawClipTop.corners.bl !== "0px" && sawClipTop.corners.br !== "0px";
    const bottomFlat = !!sawClipBottom &&
      sawClipBottom.corners.bl === "0px" && sawClipBottom.corners.br === "0px" &&
      sawClipBottom.corners.tl !== "0px" && sawClipBottom.corners.tr !== "0px";
    const clippedImgGeometryOk = (c, expectNegMargin) => !!c && validBlobImg(c) &&
      c.rect.h < c.rect.w * 0.7 &&
      !!c.imgRect && Math.abs(c.imgRect.h - c.rect.h * 2) <= 2.0 &&
      (expectNegMargin ? c.imgMarginTop < -5 : Math.abs(c.imgMarginTop) <= 1.0);
    ok("avatars: clipped top and bottom halves clip full <img> by CSS with flat edge and reused blob: URL",
      clippedImgGeometryOk(sawClipTop, true) && clippedImgGeometryOk(sawClipBottom, false) &&
        topFlat && bottomFlat && blobsAfterScrollBack === blobsBeforeScrollBack,
      `top=${sawClipTop ? `box=${sawClipTop.rect.w.toFixed(1)}x${sawClipTop.rect.h.toFixed(1)} imgH=${sawClipTop.imgRect?.h?.toFixed(1)} mt=${sawClipTop.imgMarginTop} corners=${JSON.stringify(sawClipTop.corners)}` : "none"}, bottom=${sawClipBottom ? `box=${sawClipBottom.rect.w.toFixed(1)}x${sawClipBottom.rect.h.toFixed(1)} imgH=${sawClipBottom.imgRect?.h?.toFixed(1)} mt=${sawClipBottom.imgMarginTop} corners=${JSON.stringify(sawClipBottom.corners)}` : "none"}, blobs=${blobsBeforeScrollBack}->${blobsAfterScrollBack}`);

    // Return sidebar to top so People DM and Avatar Room are visible again.
    await scrollToTargetRooms(true);
    await sleep(150);

    // L1: Theme change to `terminal` (room_active uses REVERSED without bg): verify the open
    // room's cleared avatar cells share the exact same blue effective background as the row's
    // reversed gap cell (no page-dark square behind rounded corners).
    const runPalette = async (query) => {
      await avPage.key("p", "KeyP", 80, 2);
      await avPage.waitText("Command palette");
      await avPage.type(query);
      await sleep(250);
      await avPage.key("Enter", "Enter", 13);
      await sleep(300);
    };
    await runPalette("Theme: terminal");
    const termCheck = await avPage.eval(`(() => {
      const grid = ${GRID};
      if (!grid) return { ok: false, reason: "no grid" };
      const rows = [...grid.children].map((pre, y) => ({ y, pre, text: (pre.textContent || "").slice(0, 26) }));
      const hit = rows.find((r) => r.text.includes("Avatar Room"));
      if (!hit) return { ok: false, reason: "Avatar Room not visible" };
      const idx = hit.text.indexOf("Avatar Room");
      const tileCols = idx - 3;
      const gapSpan = hit.pre.children[2 + tileCols];
      const tileSpan = hit.pre.children[2];
      const tileSpan2 = hit.pre.children[2 + tileCols - 1];
      const gapBg = getComputedStyle(gapSpan).backgroundColor;
      const tileBg = getComputedStyle(tileSpan).backgroundColor;
      const tileBg2 = getComputedStyle(tileSpan2).backgroundColor;
      const pageBg = getComputedStyle(document.body).backgroundColor;
      return {
        ok: true,
        tileCols,
        gapBg,
        tileBg,
        tileBg2,
        pageBg,
        tileText: tileSpan.textContent,
        sameAsRow: tileBg === gapBg && tileBg2 === gapBg && tileBg !== pageBg && tileBg !== "rgba(0, 0, 0, 0)",
      };
    })()`);
    await avPage.screenshot("14-avatars-terminal-theme.png");
    ok("avatars: terminal theme reversed active row clears avatar cells to row's effective blue bg (L1)",
      !!termCheck?.ok && termCheck.sameAsRow && termCheck.tileText === " ",
      JSON.stringify(termCheck));
    await runPalette("Theme: rat-dark");

    // 2x1 compact mode (`room_previews=false`): sidebar avatars shrink to 1 row tall and
    // align within 1 px of their 2x1 tiles.
    await runPalette("toggle room previews");
    await scrollToTargetRooms(true);
    await sleep(150);
    const snap2x1 = await readAvatars();
    const room2x1 = snap2x1.items.find((c) => c.classes.includes("mr-avatar-room") && closeRect(c.rect, snap2x1.roomTile));
    const peer2x1 = snap2x1.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[0] > 180 && closeRect(c.rect, snap2x1.peerTile));
    await avPage.screenshot("14-avatars-2x1.png");
    ok("avatars: 2x1 mode (room_previews off) renders 1-row <img> avatars aligned within 1 px",
      snap2x1.legacyCanvasCount === 0 && validBlobImg(room2x1) && validBlobImg(peer2x1) &&
        snap2x1.roomTile?.cols === 2 && snap2x1.roomTile?.rows === 1 &&
        room2x1.rect.h <= 24 && peer2x1.rect.h <= 24,
      `room2x1=${room2x1?.rect?.w?.toFixed(1)}x${room2x1?.rect?.h?.toFixed(1)} tile=${JSON.stringify(snap2x1.roomTile)}, peer2x1=${peer2x1?.rect?.w?.toFixed(1)}x${peer2x1?.rect?.h?.toFixed(1)}`);
    // Toggle room previews back on for remaining desktop checks.
    await runPalette("toggle room previews");
    await scrollToTargetRooms(true);
    await sleep(150);

    const waitAvatarCount = async (pred, timeout = 10000) => {
      const deadline = Date.now() + timeout;
      let cur = 0;
      while (Date.now() < deadline) {
        cur = await avPage.eval("document.querySelectorAll('#avatars > .mr-avatar').length");
        if (pred(cur)) return { ok: true, count: cur };
        await sleep(50);
      }
      return { ok: false, count: cur };
    };

    // Disappears under Help and comes back when closed.
    await avPage.key("F1", "F1", 112);
    const helpOpened = await avPage.waitText("This help");
    const underHelp = await waitAvatarCount((n) => n === 0);
    await avPage.screenshot("14-avatars-under-help.png");
    await avPage.key("Escape", "Escape", 27);
    await avPage.waitGone("This help");
    const afterHelp = await waitAvatarCount((n) => n >= 3);
    ok("avatars: disappear under Help and return when closed",
      helpOpened && underHelp.ok && afterHelp.ok,
      `under=${underHelp.count}, after=${afterHelp.count}`);

    // Disappears under a modal (command palette) and comes back when closed.
    await avPage.key("p", "KeyP", 80, 2);
    await avPage.waitText("Command palette");
    const underPalette = await waitAvatarCount((n) => n === 0);
    await avPage.key("Escape", "Escape", 27);
    await avPage.waitGone("Command palette");
    const afterPalette = await waitAvatarCount((n) => n >= 3);
    ok("avatars: disappear under a modal (command palette) and return when closed",
      underPalette.ok && afterPalette.ok,
      `under=${underPalette.count}, after=${afterPalette.count}`);

    // Own profile modal hides background sidebar avatars while placing its own circular user avatar.
    await runPalette("Profile");
    const profileOpen = await avPage.waitText("Your profile");
    let modalSnap = null;
    for (let i = 0; i < 80; i++) {
      modalSnap = await readAvatars();
      if (modalSnap.count === 1 && modalSnap.items[0].classes.includes("mr-avatar-user")) break;
      await sleep(100);
    }
    await avPage.screenshot("14-avatars-profile-modal.png");
    // R3-9 / U-N2 wasm wiring: dropping two image files on an open avatar picker refuses
    // multi-file picks BEFORE calling `File.prototype.arrayBuffer` (`reads === 0`).
    await avPage.eval(`(() => {
      window.__avMultiDropReads = 0;
      window.__avOrigArrayBuffer = File.prototype.arrayBuffer;
      File.prototype.arrayBuffer = function () {
        window.__avMultiDropReads++;
        return window.__avOrigArrayBuffer.apply(this, arguments);
      };
      const dt = new DataTransfer();
      dt.items.add(new File([new Uint8Array(64 * 1024)], 'av1.png', { type: 'image/png' }));
      dt.items.add(new File([new Uint8Array(64 * 1024)], 'av2.png', { type: 'image/png' }));
      document.getElementById('term').dispatchEvent(
        new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: dt }),
      );
      return true;
    })()`);
    const multiDropRefused = await avPage.waitText("Choose a single image file.", 8000);
    const multiDropReads = await avPage.eval(`(() => {
      if (window.__avOrigArrayBuffer) {
        File.prototype.arrayBuffer = window.__avOrigArrayBuffer;
        delete window.__avOrigArrayBuffer;
      }
      return window.__avMultiDropReads;
    })()`);
    ok("avatars: dropping two files on avatar picker refuses without calling File.prototype.arrayBuffer (U-N2/R3-9)",
      multiDropRefused && multiDropReads === 0,
      `refused=${multiDropRefused}, reads=${multiDropReads}`);
    await avPage.key("Escape", "Escape", 27);
    await avPage.waitGone("Your profile");
    const afterProfile = await waitAvatarCount((n) => n >= 3);
    ok("avatars: profile modal suppresses background avatars and renders its own user avatar",
      profileOpen && modalSnap?.count === 1 && modalSnap.items[0].classes.includes("mr-avatar-user") && afterProfile.ok,
      `modalCount=${modalSnap?.count ?? 0}, after=${afterProfile.count}`);

    // People search popup ("Start a direct chat") + User info popup (clicking " info " on alice).
    await runPalette("Start a direct chat");
    const searchOpen = await avPage.waitText("Start a direct chat", 8000);
    // With the server's name: a search gives ten people at most, and accounts of other tests
    // whose names begin with "alice" (`@alice-1:…`) come before her.
    await avPage.type(aliceId.slice(1));
    const foundAlice = await avPage.waitText("@alice:", 10000);
    let peopleModalSnap = null;
    for (let i = 0; i < 80; i++) {
      peopleModalSnap = await readAvatars();
      if (peopleModalSnap.items.some((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[0] > 180)) break;
      await sleep(100);
    }
    const searchAliceCanvas = peopleModalSnap?.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[0] > 180);
    await avPage.screenshot("14-avatars-people-search.png");
    ok("avatars: people search popup suppresses background and renders alice's user avatar",
      searchOpen && foundAlice && !!searchAliceCanvas && peopleModalSnap.count <= 4,
      `open=${searchOpen}, found=${foundAlice}, count=${peopleModalSnap?.count ?? 0}, px=${searchAliceCanvas?.px}`);

    // Select alice in people search and open her User info popup.
    await avPage.key("ArrowDown", "ArrowDown", 40);
    await sleep(250);
    const infoBtn = await avPage.find(" info ");
    if (infoBtn) {
      await avPage.click(infoBtn[0], infoBtn[1]);
    }
    const userInfoOpen = !!infoBtn && (await avPage.waitText("Actions", 8000));
    let userInfoSnap = null;
    for (let i = 0; i < 80; i++) {
      userInfoSnap = await readAvatars();
      if (userInfoSnap.count === 1 && userInfoSnap.items[0].classes.includes("mr-avatar-user") && userInfoSnap.items[0].px?.[0] > 180) break;
      await sleep(100);
    }
    await avPage.screenshot("14-avatars-userinfo.png");
    // Close only the open modal(s), never closing #Avatar Room behind them.
    if (userInfoOpen) {
      await avPage.key("Escape", "Escape", 27);
      await avPage.waitGone("Actions", 5000);
    }
    if ((await avPage.text()).includes("Start a direct chat")) {
      await avPage.key("Escape", "Escape", 27);
      await avPage.waitGone("Start a direct chat", 5000);
    }
    const afterUserInfo = await waitAvatarCount((n) => n >= 3);
    ok("avatars: user info popup suppresses background and renders alice's circular user avatar",
      userInfoOpen && userInfoSnap?.count === 1 && userInfoSnap.items[0].classes.includes("mr-avatar-user") &&
        userInfoSnap.items[0].px?.[0] > 180 && afterUserInfo.ok,
      `infoBtn=${!!infoBtn}, count=${userInfoSnap?.count ?? 0}, px=${userInfoSnap?.items?.[0]?.px}, after=${afterUserInfo.count}`);

    // Room picture popup (Room info -> expand Room settings -> Room picture): renders Avatar Room's avatar.
    await runPalette("Room info");
    const roomInfoOpen = await avPage.waitText("Room info", 8000);
    const settingsRow = await avPage.find("Room settings");
    if (settingsRow) {
      await avPage.click(settingsRow[0], settingsRow[1]);
      await avPage.waitText("Room picture", 5000);
    }
    const picRow = await avPage.find("Room picture");
    if (picRow) {
      await avPage.click(picRow[0], picRow[1]);
    }
    const roomPicOpen = !!picRow && (await avPage.waitText("Picture set", 8000));
    let roomPicSnap = null;
    for (let i = 0; i < 80; i++) {
      roomPicSnap = await readAvatars();
      if (roomPicSnap.count === 1 && roomPicSnap.items[0].classes.includes("mr-avatar-room") && roomPicSnap.items[0].px?.[2] > 180) break;
      await sleep(100);
    }
    await avPage.screenshot("14-avatars-room-picture.png");
    if (roomPicOpen) {
      await avPage.key("Escape", "Escape", 27);
      await avPage.waitGone("Picture set", 5000);
    }
    if ((await avPage.text()).includes("Room info")) {
      await avPage.key("Escape", "Escape", 27);
      await avPage.waitGone("Room info", 5000);
    }
    const afterRoomPic = await waitAvatarCount((n) => n >= 3);
    ok("avatars: room picture popup suppresses background and renders room's rounded-square avatar",
      roomInfoOpen && roomPicOpen && roomPicSnap?.count === 1 &&
        roomPicSnap.items[0].classes.includes("mr-avatar-room") && roomPicSnap.items[0].px?.[2] > 180 && afterRoomPic.ok,
      `settingsRow=${!!settingsRow}, picRow=${!!picRow}, count=${roomPicSnap?.count ?? 0}, px=${roomPicSnap?.items?.[0]?.px}, after=${afterRoomPic.count}`);

    // Open Avatar Room's photo in the full-window Picture Viewer: avatars vanish and return.
    let picPos = null;
    for (let i = 0; i < 150; i++) {
      picPos = await avPage.eval(`(() => {
        const pic = document.querySelector('#avatars > canvas.mr-picture-inline');
        if (pic && pic.width > 0 && pic.height > 0) {
          const r = pic.getBoundingClientRect();
          if (r.width > 0 && r.height > 0) return [r.left + r.width / 2, r.top + r.height / 2];
        }
        const grid = ${GRID};
        if (!grid) return null;
        for (const pre of grid.children) {
          for (let col = 26; col < pre.children.length; col++) {
            const t = pre.children[col].textContent || '';
            if (t === '▀' || t === '▄') {
              const r = pre.children[col].getBoundingClientRect();
              return [r.left + r.width / 2, r.top + r.height / 2];
            }
          }
        }
        return null;
      })()`);
      if (picPos) break;
      await sleep(100);
    }
    if (picPos) {
      await avPage.click(picPos[0], picPos[1]);
    }
    const viewerOpened = await avPage.waitText("photo.png · 120×80", 10000);
    const underViewer = await waitAvatarCount((n) => n === 0);
    await avPage.screenshot("14-avatars-under-viewer.png");
    await avPage.key("Escape", "Escape", 27);
    await avPage.waitGone("photo.png · 120×80");
    const afterViewer = await waitAvatarCount((n) => n >= 3);
    ok("avatars: disappear under the picture viewer and return when closed",
      !!picPos && viewerOpened && underViewer.ok && afterViewer.ok,
      `pic=${!!picPos}, viewer=${viewerOpened}, under=${underViewer.count}, after=${afterViewer.count}`);

    // Steady frame: typing in the composer redraws the grid without touching #avatars DOM.
    await avPage.key("3", "Digit3", 51, 1); // Alt-3 composer
    await sleep(150);
    await avPage.eval(`(() => {
      window.__steadyAvMut = 0;
      window.__steadyAvObs = new MutationObserver((list) => { window.__steadyAvMut += list.length; });
      window.__steadyAvObs.observe(document.getElementById('avatars'), { childList: true, attributes: true, subtree: true });
      return true;
    })()`);
    await avPage.type("hi");
    await sleep(150);
    await avPage.key("Backspace", "Backspace", 8);
    await avPage.key("Backspace", "Backspace", 8);
    await sleep(150);
    const steadyMut = await avPage.eval("(() => { window.__steadyAvObs.disconnect(); return window.__steadyAvMut; })()");
    ok("avatars: zero DOM mutations in #avatars on steady redraws",
      steadyMut === 0,
      `mutations=${steadyMut}`);

    // Scroll the sidebar and verify a tracked avatar element follows its tile row within 1 px
    // and reuses the exact same DOM <div> and <img> nodes with the same blob: src.
    await scrollToTargetRooms(true);
    const tracked = await avPage.eval(`(() => {
      const box = document.getElementById('avatars');
      const grid = ${GRID};
      if (!box || !grid) return null;
      const cellH = grid.children[0]?.getBoundingClientRect().height || 18;
      // Pick a full 4x2 sidebar room avatar in the lower half so scrolling down 6 rows moves
      // it up by ~108 px while keeping it fully visible inside the sidebar.
      const candidates = [...box.children]
        .filter((el) => el.classList.contains('mr-avatar-room') && !el.classList.contains('mr-avatar-clip-top') && !el.classList.contains('mr-avatar-clip-bottom'))
        .map((el) => {
          const r = el.getBoundingClientRect();
          const rowY = [...grid.children].findIndex((pre) => Math.abs(pre.getBoundingClientRect().top - r.top) <= 1.5);
          return { el, r, rowY };
        })
        .filter((c) => c.rowY >= 12 && c.rowY <= grid.children.length - 6);
      const chosen = candidates[candidates.length - 1] || candidates[0];
      if (!chosen) return null;
      window.__trackedAvatarEl = chosen.el;
      window.__trackedAvatarImg = chosen.el.querySelector('img.mr-avatar-img');
      window.__trackedAvatarSrc = window.__trackedAvatarImg?.getAttribute('src') ?? '';
      return { y: chosen.rowY, top: chosen.r.top, cellH };
    })()`);
    for (let s = 0; s < 2; s++) {
      await avPage.cmd("Input.dispatchMouseEvent", {
        type: "mouseWheel",
        x: sidebarPoint[0],
        y: sidebarPoint[1],
        deltaX: 0,
        deltaY: 120,
      });
      await sleep(80);
    }
    await sleep(250);
    const afterScroll = await avPage.eval(`(() => {
      const box = document.getElementById('avatars');
      const grid = ${GRID};
      const c = window.__trackedAvatarEl;
      const img = window.__trackedAvatarImg;
      if (!box || !grid || !c || !img) return { ok: false, hasEl: !!c, hasImg: !!img };
      const r = c.getBoundingClientRect();
      const rowY = [...grid.children].findIndex((pre) => Math.abs(pre.getBoundingClientRect().top - r.top) <= 1.5);
      if (rowY < 0 || rowY + 1 >= grid.children.length) return { ok: false, reused: c.parentElement === box, rowY, top: r.top };
      const cellW = grid.children[rowY].children[2].getBoundingClientRect().width;
      const tileCols = Math.round(r.width / cellW);
      const tileRows = tileCols >= 4 ? 2 : 1;
      const a = grid.children[rowY].children[2].getBoundingClientRect();
      const b = grid.children[rowY + tileRows - 1].children[2 + tileCols - 1].getBoundingClientRect();
      return {
        ok: true,
        reused: c.parentElement === box && img.parentElement === c && img.getAttribute('src') === window.__trackedAvatarSrc,
        y: rowY,
        top: r.top,
        tile: { left: a.left, top: a.top, right: b.right, bottom: b.bottom },
        rect: { left: r.left, top: r.top, right: r.right, bottom: r.bottom },
      };
    })()`);
    await avPage.screenshot("14-avatars-scrolled.png");
    const moved = !!tracked && !!afterScroll.ok && Math.abs(afterScroll.top - tracked.top) >= 15;
    ok("avatars: follow sidebar scroll within 1 px of tile cells with keyed <img> reuse",
      moved && afterScroll.reused && closeRect(afterScroll.rect, afterScroll.tile),
      `beforeY=${tracked?.y} (${tracked?.top?.toFixed(1)}px), afterY=${afterScroll.y} (${afterScroll.top?.toFixed(1)}px), reused=${afterScroll.reused}`);

    // Resize: shrink and restore viewport, checking alignment stays within 1 px.
    await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 960, height: 640, deviceScaleFactor: 2, mobile: false });
    await sleep(300);
    await scrollToTargetRooms(true);
    await sleep(150);
    const resizedSnap = await readAvatars();
    const resizedRoom = resizedSnap.items.find((c) => c.classes.includes("mr-avatar-room") && closeRect(c.rect, resizedSnap.roomTile));
    const resizedPeer = resizedSnap.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[0] > 180 && closeRect(c.rect, resizedSnap.peerTile));
    ok("avatars: stay aligned within 1 px after viewport resize (1280x800 -> 960x640)",
      !!resizedRoom && !!resizedPeer && closeRect(resizedRoom.rect, resizedSnap.roomTile) && closeRect(resizedPeer.rect, resizedSnap.peerTile),
      `room=${!!resizedRoom}, peer=${!!resizedPeer}, count=${resizedSnap.count}`);
    await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 1280, height: 800, deviceScaleFactor: 2, mobile: false });
    await sleep(250);

    // People quick-filter (Alt-D): isolates People list with alice's circular avatar aligned within 1 px.
    await avPage.key("d", "KeyD", 68, 1);
    await sleep(250);
    const peopleOnly = await readAvatars();
    const peerFiltered = peopleOnly.items.find((c) => c.classes.includes("mr-avatar-user") && c.px && c.px[0] > 180);
    ok("avatars: People filter view keeps user avatar aligned within 1 px of tile",
      !!peerFiltered && closeRect(peerFiltered.rect, peopleOnly.peerTile),
      peerFiltered ? `rect=${JSON.stringify(peerFiltered.rect)} tile=${JSON.stringify(peopleOnly.peerTile)}` : `count=${peopleOnly.count}`);
    await avPage.key("d", "KeyD", 68, 1);
    await sleep(200);

    // One-pane phone layout (390x700 coarse pointer):
    //   1. Rooms bar (the "☰ Rooms" row) renders unread DM avatar aligned within 1 px.
    //   2. Invisible `#field.mr-field-overlay` sits over composer cells within 1 px inside `#term-wrap`.
    //   3. L4: 2-line draft completion popup over composer's own-profile pill occludes its canvas
    //      cleanly (and restores it once dismissed).
    //   4. One-pane Rooms list renders phone sidebar avatars aligned within 1 px.
    if (dmRoomId) {
      // Send a live DM message mentioning bob while #Avatar Room is open so dmRoom notifies
      // and appears in the one-pane rooms bar with alice's circular avatar.
      await cs("PUT", `/_matrix/client/v3/rooms/${encodeURIComponent(dmRoomId)}/send/m.room.message/av-dm-live`, aliceToken, {
        msgtype: "m.text",
        body: "bob ping for rooms bar",
      });
    }
    await avPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 390, height: 700, deviceScaleFactor: 2, mobile: true });
    await sleep(350);
    // Focus composer in #Avatar Room on phone chat view by tapping inside the "3 Message" box.
    await avPage.key("3", "Digit3", 51, 1);
    await sleep(200);
    const compHdrPt = await avPage.find("3 Message");
    if (compHdrPt) {
      await avPage.tap(compHdrPt[0], compHdrPt[1] + 18, 40);
      await sleep(150);
    }
    const readPhoneChat = () => avPage.eval(`(() => {
      const box = document.getElementById('avatars');
      const grid = ${GRID};
      const field = document.getElementById('field');
      if (!box || !grid || !field) return { ok: false };
      const rows = [...grid.children].map((pre, y) => ({ y, pre, text: pre.textContent || '' }));
      const barRow = rows.find((r) => r.text.includes('‹ Rooms') || r.text.includes('☰ Rooms'));
      const barRect = barRow ? barRow.pre.getBoundingClientRect() : null;
      const probe = document.createElement('canvas');
      probe.width = 1;
      probe.height = 1;
      const pctx = probe.getContext('2d', { willReadFrequently: true });
      const items = [...box.querySelectorAll('.mr-avatar')].map((el) => {
        const img = el.querySelector('img.mr-avatar-img');
        const r = el.getBoundingClientRect();
        let px = [0, 0, 0, 0];
        if (img && img.complete && img.naturalWidth > 0 && img.naturalHeight > 0 && pctx) {
          pctx.clearRect(0, 0, 1, 1);
          pctx.drawImage(img, Math.floor(img.naturalWidth / 2), Math.floor(img.naturalHeight / 2), 1, 1, 0, 0, 1, 1);
          const d = pctx.getImageData(0, 0, 1, 1).data;
          px = [d[0], d[1], d[2], d[3]];
        }
        return { classes: [...el.classList], rect: { left: r.left, top: r.top, right: r.right, bottom: r.bottom, w: r.width, h: r.height }, px };
      });
      const barCanvas = barRect ? items.find((c) => Math.abs(c.rect.top - barRect.top) <= 1.5) : null;
      // Verify the rooms-bar canvas sits over a 2-cell tile on the rooms-bar row.
      let barTile = null;
      if (barCanvas && barRow) {
        const col = Math.round((barCanvas.rect.left - barRect.left) / barRow.pre.children[0].getBoundingClientRect().width);
        if (col >= 0 && col + 1 < barRow.pre.children.length) {
          const a = barRow.pre.children[col].getBoundingClientRect();
          const b = barRow.pre.children[col + 1].getBoundingClientRect();
          barTile = { left: a.left, top: a.top, right: b.right, bottom: b.bottom };
        }
      }
      // Verify #field.mr-field-overlay aligns over ComposerText (cols 2 .. before " 📎") inside #term-wrap.
      const compHdr = rows.find((r) => r.text.includes('3 Message'));
      let fieldTile = null;
      if (compHdr && compHdr.y + 1 < rows.length) {
        const innerPre = grid.children[compHdr.y + 1];
        const spans = [...innerPre.children];
        const clipCol = spans.findIndex((s) => (s.textContent || '').includes('📎'));
        const a = spans[2].getBoundingClientRect();
        const lastCol = clipCol > 3 ? clipCol - 2 : spans.length - 3;
        const b = spans[lastCol].getBoundingClientRect();
        fieldTile = { left: a.left, top: a.top, right: b.right, bottom: b.bottom };
      }
      const fr = field.getBoundingClientRect();
      const compTop = compHdr ? compHdr.pre.getBoundingClientRect().top : -1;
      const ownPill = compTop >= 0
        ? items.find((c) => c.classes.includes('mr-avatar-user') && c.px[1] > 130 && c.px[0] < 80 && Math.abs(c.rect.top - compTop) <= 1.5)
        : null;
      const ownPillCol = (ownPill && compHdr && compHdr.pre.children.length > 0)
        ? Math.round((ownPill.rect.left - compHdr.pre.getBoundingClientRect().left) / compHdr.pre.children[0].getBoundingClientRect().width)
        : -1;
      return {
        ok: true,
        barRowY: barRow?.y ?? -1,
        barText: barRow?.text ?? '',
        barCanvas,
        barTile,
        ownPill,
        ownPillCol,
        compHdrY: compHdr?.y ?? -1,
        fieldOverlay: field.classList.contains('mr-field-overlay'),
        fieldRect: { left: fr.left, top: fr.top, right: fr.right, bottom: fr.bottom },
        fieldTile,
      };
    })()`);
    let phoneChat = null;
    for (let i = 0; i < 100; i++) {
      phoneChat = await readPhoneChat();
      if (phoneChat?.barCanvas && phoneChat?.ownPill) break;
      await sleep(100);
    }
    await avPage.screenshot("14-avatars-phone-chat.png");
    ok("avatars: phone one-pane rooms bar renders avatar aligned within 1 px",
      !!phoneChat?.ok && !!phoneChat.barCanvas && closeRect(phoneChat.barCanvas.rect, phoneChat.barTile),
      phoneChat?.barCanvas ? `bar=${JSON.stringify(phoneChat.barCanvas.rect)} tile=${JSON.stringify(phoneChat.barTile)} row=${phoneChat.barRowY}` : JSON.stringify(phoneChat));
    ok("avatars: invisible phone #field.mr-field-overlay still aligns within 1 px inside #term-wrap",
      !!phoneChat?.ok && phoneChat.fieldOverlay && closeRect(phoneChat.fieldRect, phoneChat.fieldTile),
      `overlay=${phoneChat?.fieldOverlay}, field=${JSON.stringify(phoneChat?.fieldRect)}, tile=${JSON.stringify(phoneChat?.fieldTile)}`);

    // L4 (3.2b phone + narrow fine-pointer):
    //   1) On phone with 3.2b key bar active, a 2-line draft's completion popup sits ABOVE
    //      the top inert margin row so it never occludes the key bar or composer own-profile pill.
    //   2) In narrow one-pane view without a key bar (fine pointer), the 24-col Rooms
    //      completion popup sits on the composer border and partially straddles the 2-cell
    //      composer own-profile pill: own-profile avatar canvas is occluded, the UNCOVERED
    //      half of the 2-cell tile restores its coloured initial cell (not blank), and
    //      dismissing with Escape restores the avatar canvas.
    await avPage.cmd("Input.insertText", { text: "line one\n#g" });
    await sleep(250);
    const phonePopupClear = await avPage.eval(`(() => {
      const grid = ${GRID};
      const rows = [...grid.children].map((pre, y) => ({ y, pre, text: pre.textContent || '' }));
      const hasPopup = rows.some((r) => r.text.includes('Rooms') && (r.text.includes('╭') || r.text.includes('┌')));
      const kbIdx = rows.findIndex((r) => r.text.includes('Esc') && r.text.includes('Ctrl') && (r.text.includes('☰') || r.text.includes('≡')));
      const popupRows = rows.filter((r) => (r.text.includes('╭') || r.text.includes('│') || r.text.includes('╰')) && r.y < kbIdx);
      const maxPopupY = popupRows.reduce((m, r) => Math.max(m, r.y), -1);
      return { hasPopup, kbIdx, maxPopupY, topMarginClear: kbIdx >= 2 && maxPopupY < kbIdx - 1 };
    })()`);
    const phoneClearOwn = await readPhoneChat();
    ok("avatars: phone 3.2b completion popup stays above top margin without occluding key bar or own pill",
      !!phonePopupClear?.hasPopup && phonePopupClear.topMarginClear && !!phoneClearOwn?.ownPill,
      JSON.stringify({ phonePopupClear, hasOwn: !!phoneClearOwn?.ownPill }));
    await avPage.key("Escape", "Escape", 27);
    await sleep(80);
    await avPage.clearField();
    await sleep(100);

    // Narrow one-pane fine-pointer check for L4 partial overlap occlusion over ownPill:
    let l4Width = 390;
    if (phoneChat?.ownPillCol >= 0 && phoneChat.ownPillCol < 25) {
      l4Width = Math.min(500, 390 + (26 - phoneChat.ownPillCol) * 10);
    }
    const setupL4Viewport = async (widthPx) => {
      await avPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: false });
      await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: widthPx, height: 700, deviceScaleFactor: 2, mobile: false });
      await sleep(250);
      const chat = await readPhoneChat();
      const compPt = await avPage.find("3 Message");
      if (compPt) {
        await avPage.click(compPt[0], compPt[1] + 18);
        await sleep(100);
      }
      return chat;
    };
    let l4PhoneChat = await setupL4Viewport(l4Width);
    let l4Check = null;
    const makePadCandidates = (pillCol, popupW) => {
      const base = pillCol >= 0 ? Math.max(0, pillCol - popupW) : 0;
      return [...new Set([base, Math.max(0, base - 1), base + 1, Math.max(0, base - 2), base + 2])];
    };
    const makeL4Prefix = (pad) => (pad <= 0 ? "" : "a".repeat(pad - 1) + " ");
    const triedPads = new Set();
    const padQueue = makePadCandidates(l4PhoneChat?.ownPillCol ?? -1, 24);
    let resizedForWidePopup = false;
    let l4Attempts = 0;
    while (padQueue.length > 0 && l4Attempts < 12) {
      const pad = padQueue.shift();
      if (triedPads.has(pad)) continue;
      triedPads.add(pad);
      if (l4Attempts > 0) {
        await avPage.key("Escape", "Escape", 27);
        await sleep(80);
        await avPage.key("c", "KeyC", 67, 2);
        await sleep(80);
      }
      l4Attempts++;
      await avPage.type("line one");
      await avPage.key("Enter", "Enter", 13, 8);
      await avPage.type(`${makeL4Prefix(pad)}#g`);
      await sleep(250);
      l4Check = await avPage.eval(`(() => {
        const box = document.getElementById('avatars');
        const grid = ${GRID};
        const rows = [...grid.children].map((pre, y) => ({ y, pre, text: pre.textContent || '' }));
        const popupHdr = rows.find((r) => r.text.includes('Rooms') && (r.text.includes('╭') || r.text.includes('┌')));
        const hasPopup = !!popupHdr;
        let popupWidth = 0;
        let popupLeft = -1;
        if (popupHdr) {
          const openCh = popupHdr.text.includes('╭') ? '╭' : '┌';
          const closeCh = openCh === '╭' ? '╮' : '┐';
          const l = popupHdr.text.indexOf(openCh);
          const r = popupHdr.text.indexOf(closeCh, l + 1);
          if (l >= 0 && r > l) {
            popupLeft = l;
            popupWidth = r - l + 1;
          }
        }
        const barRow = rows.find((r) => r.text.includes('‹ Rooms') || r.text.includes('☰ Rooms'));
        const barBottom = barRow ? barRow.pre.getBoundingClientRect().bottom : 0;
        // Count avatar tiles only (.mr-avatar), not inline timeline pictures
        // (canvas.mr-picture-inline also lives inside #avatars): the completion popup
        // punches a CSS clip-path cutout out of #avatars so the partially covered own-profile
        // avatar stays mounted and sharp on its uncovered half.
        const avatarEls = [...box.querySelectorAll('.mr-avatar')];
        const pictureCanvases = box.querySelectorAll('canvas.mr-picture').length;
        const belowBarAvatars = avatarEls.filter((el) => el.getBoundingClientRect().top >= barBottom - 1.5);
        const canvasesBelowRoomsBar = belowBarAvatars.length;
        const boxRect = box.getBoundingClientRect();
        const clipPath = getComputedStyle(box).clipPath || '';
        const clipVar = box.style.getPropertyValue('--mr-avatars-clip').trim();
        const holes = [...clipPath.matchAll(/M\\s*([\\d.-]+)[,\\s]+([\\d.-]+)\\s*H\\s*([\\d.-]+)\\s*V\\s*([\\d.-]+)\\s*H\\s*[\\d.-]+\\s*Z/gi)]
          .slice(1)
          .map((m) => ({
            left: boxRect.left + Number(m[1]),
            top: boxRect.top + Number(m[2]),
            right: boxRect.left + Number(m[3]),
            bottom: boxRect.top + Number(m[4]),
          }));
        const clippedAvatar = belowBarAvatars.some((el) => {
          const r = el.getBoundingClientRect();
          return holes.some((h) => {
            const inter = r.left < h.right - 0.5 && r.right > h.left + 0.5 && r.top < h.bottom - 0.5 && r.bottom > h.top + 0.5;
            const fullyIn = r.left >= h.left - 0.5 && r.right <= h.right + 0.5 && r.top >= h.top - 0.5 && r.bottom <= h.bottom + 0.5;
            return inter && !fullyIn;
          });
        });
        // Locate the composer top border via the LAST row naming bob's actual display name.
        const bobLabel = ${JSON.stringify(bobDisplayName)};
        const pillRow = rows.findLast((r) => r.text.includes(bobLabel) && r.text.includes('╮'));
        const pageBg = getComputedStyle(document.body).backgroundColor;
        let uncoveredCell = null;
        let coveredByPopup = false;
        if (pillRow) {
          const nameCol = pillRow.text.lastIndexOf(bobLabel);
          // Layout is " [tile0][tile1] <bobLabel> ": tile cells sit at nameCol-3 and nameCol-2.
          const c0 = pillRow.pre.children[nameCol - 3];
          const c1 = pillRow.pre.children[nameCol - 2];
          if (c0 && c1) {
            const t0 = c0.textContent || '';
            const t1 = c1.textContent || '';
            const cs0 = getComputedStyle(c0);
            const cs1 = getComputedStyle(c1);
            const bg0 = cs0.backgroundColor;
            const bg1 = cs1.backgroundColor;
            const bold = (cs) => cs.fontWeight === 'bold' || Number(cs.fontWeight) >= 700;
            const isPopupEdge = (t, cs, bg) => t !== ' ' || (bg !== pageBg && !bold(cs));
            const isCleared = (t, cs, bg) => t === ' ' && !bold(cs) && bg === pageBg;
            if (isPopupEdge(t0, cs0, bg0) && isCleared(t1, cs1, bg1)) {
              coveredByPopup = true;
              uncoveredCell = { col: nameCol - 2, text: t1, bg: bg1, weight: cs1.fontWeight, pageBg, coveredText: t0 };
            } else if (isCleared(t0, cs0, bg0) && isPopupEdge(t1, cs1, bg1)) {
              coveredByPopup = true;
              uncoveredCell = { col: nameCol - 3, text: t0, bg: bg0, weight: cs0.fontWeight, pageBg, coveredText: t1 };
            }
          }
        }
        return {
          hasPopup,
          popupLeft,
          popupWidth,
          canvasesBelowRoomsBar,
          totalAvatarCanvases: avatarEls.length,
          pictureCanvases,
          totalCanvases: box.children.length,
          clipPath,
          clipVarSet: clipVar.length > 0,
          clippedAvatar,
          holeCount: holes.length,
          coveredByPopup,
          uncoveredCell,
          pillRowText: pillRow?.text ?? '',
        };
      })()`);
      if (l4Check?.hasPopup && l4Check.clippedAvatar && l4Check.coveredByPopup && l4Check.uncoveredCell) break;
      // complete.rs sizes the #g completion popup dynamically up to 44 cols from matching room
      // names/aliases. If the real rendered popup is wider than our initial 24-col guess, re-aim
      // using its measured width (and widen the one-pane viewport up to 520 px / ~57 cols if
      // needed so ownPill still has room to sit at the popup's right border).
      if (l4Check?.hasPopup && l4Check.popupWidth > 0) {
        if (!resizedForWidePopup && l4PhoneChat?.ownPillCol >= 0 && l4Check.popupWidth > l4PhoneChat.ownPillCol) {
          resizedForWidePopup = true;
          await avPage.key("Escape", "Escape", 27);
          await sleep(80);
          await avPage.key("c", "KeyC", 67, 2);
          await sleep(80);
          l4Width = 520;
          l4PhoneChat = await setupL4Viewport(l4Width);
          triedPads.clear();
          padQueue.length = 0;
          padQueue.push(...makePadCandidates(l4PhoneChat?.ownPillCol ?? -1, l4Check.popupWidth));
          l4Attempts = 0;
        } else if (l4Check.popupWidth !== 24) {
          for (const nextPad of makePadCandidates(l4PhoneChat?.ownPillCol ?? -1, l4Check.popupWidth)) {
            if (!triedPads.has(nextPad) && !padQueue.includes(nextPad)) {
              padQueue.unshift(nextPad);
            }
          }
        }
      }
    }
    await avPage.screenshot("14-avatars-phone-l4.png");
    await avPage.key("Escape", "Escape", 27);
    await sleep(100);
    await avPage.key("c", "KeyC", 67, 2);
    await sleep(150);
    await avPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 390, height: 700, deviceScaleFactor: 2, mobile: true });
    await sleep(250);
    const afterL4 = await readPhoneChat();
    const afterL4Clip = await avPage.eval(`getComputedStyle(document.getElementById('avatars')).clipPath`);
    ok("avatars: 2-line completion popup clips #avatars around cutout keeping own-profile avatar mounted (L4)",
      !!l4PhoneChat?.ownPill && !!l4Check?.hasPopup && l4Check.canvasesBelowRoomsBar === 1 &&
        l4Check.clipPath.startsWith("path(") && l4Check.clipPath.includes("evenodd") &&
        l4Check.clipVarSet && l4Check.clippedAvatar &&
        l4Check.coveredByPopup && !!l4Check.uncoveredCell &&
        afterL4Clip === "none" && !!afterL4?.ownPill,
      `before=${!!l4PhoneChat?.ownPill}, during=${JSON.stringify(l4Check)}, afterClip=${afterL4Clip}, restored=${!!afterL4?.ownPill}`);

    // Switch to phone one-pane Rooms list and verify avatars align within 1 px and reuse
    // cached blob: URLs across fast room enter/leave cycles.
    await scrollToTargetRooms(false);
    await sleep(150);
    const phoneRooms = await readAvatars();
    const phoneRoomAvatar = phoneRooms.items.find((c) => c.classes.includes("mr-avatar-room") && closeRect(c.rect, phoneRooms.roomTile));
    const blobsAfterPhoneRooms = await avPage.eval("window.__avBlobState.created.length");
    if (phoneRooms?.roomTile) {
      await avPage.tap(phoneRooms.roomTile.right + 20, (phoneRooms.roomTile.top + phoneRooms.roomTile.bottom) / 2, 30);
      await sleep(80);
      await avPage.key("1", "Digit1", 49, 1);
      await sleep(150);
    }
    const phoneRoomsAfterTrip = await readAvatars();
    const phoneRoomAfterTrip = phoneRoomsAfterTrip.items.find((c) => c.classes.includes("mr-avatar-room") && closeRect(c.rect, phoneRoomsAfterTrip.roomTile));
    const blobsAfterTrip = await avPage.eval("window.__avBlobState.created.length");
    await avPage.screenshot("14-avatars-phone-rooms.png");
    ok("avatars: phone one-pane Rooms list aligns within 1 px and reuses cached blob: URLs on fast enter/leave",
      phoneRooms.legacyCanvasCount === 0 && phoneRoomsAfterTrip.legacyCanvasCount === 0 &&
        phoneRooms.count >= 2 && validBlobImg(phoneRoomAvatar) && closeRect(phoneRoomAvatar.rect, phoneRooms.roomTile) &&
        validBlobImg(phoneRoomAfterTrip) && phoneRoomAfterTrip.src === phoneRoomAvatar.src &&
        phoneRoomAfterTrip.px?.[2] > 180 && blobsAfterTrip === blobsAfterPhoneRooms,
      `count=${phoneRooms.count}, room=${!!phoneRoomAvatar}, sameSrc=${phoneRoomAfterTrip?.src === phoneRoomAvatar?.src}, blobs=${blobsAfterPhoneRooms}->${blobsAfterTrip}`);

    // Restore desktop metrics before oversized-avatar DownscaleAvatar + logout checks.
    await avPage.cmd("Emulation.setTouchEmulationEnabled", { enabled: false });
    await avPage.cmd("Emulation.setDeviceMetricsOverride", { width: 1280, height: 800, deviceScaleFactor: 2, mobile: false });
    await sleep(250);

    // Oversized (600x600 > 512) un-thumbnailed avatar fallbacks exercise the full
    // OsRequest::DownscaleAvatar -> AvatarDownscaleQueue (concurrency = 1) ->
    // downscale_avatar_blob -> static 96x96 PNG <img> pipeline end-to-end in Chromium
    // (H1/M3/L5/N1/R3-2). Three distinct 600x600 rooms match the same "Big Av" sidebar filter
    // simultaneously while `window.createImageBitmap` is instrumented with a 60 ms hold
    // (timing-based concurrency check: concurrent downscales on f3a0c4d overlap and report
    // maxConcurrent > 1) and the first 96x96 encode worker job replies `oversized` once to exercise
    // `AvatarScaleError::RetryLater` backoff recovery (`R3-2`, `R3-9`).
    const bigAvDefs = [
      { name: "Big Av1", px: [48, 200, 96, 255] },
      { name: "Big Av2", px: [48, 200, 196, 255] },
      { name: "Big Av3", px: [128, 220, 48, 255] },
    ];
    const bigAvIds = [];
    const bigAvMxcs = [];
    for (const def of bigAvDefs) {
      const png = makePng(600, 600, def.px, [240, 240, 48, 255]);
      const mxc = await csUpload(bobToken, `${def.name.replace(/\s+/g, "-")}.png`, png);
      if (mxc) {
        bigAvMxcs.push({ ...def, mxc });
        bigAvIds.push(mxc.split("/").pop());
      }
    }
    let scaledAvOk = false;
    let scaledAvConcOk = false;
    let scaledAvInfo = "setup failed";
    if (bigAvMxcs.length === 3 && bigAvIds.length === 3) {
      await avPage.eval(`(() => {
        const origFetch = window.fetch.bind(window);
        const targets = ${JSON.stringify(bigAvIds)};
        window.fetch = function (input, init) {
          const url = typeof input === "string" ? input : (input && input.url) || "";
          if (url.includes("/thumbnail/") && targets.some((t) => url.includes(t))) {
            return Promise.resolve(new Response("", { status: 404 }));
          }
          return origFetch(input, init);
        };
        window.__avOrigCreateBitmap = window.createImageBitmap.bind(window);
        window.__avOrigToBlob = HTMLCanvasElement.prototype.toBlob;
        window.__avOrigPostMessage = Worker.prototype.postMessage;
        window.__avBitmapStats = { active: 0, maxConcurrent: 0, calls: 0, transientFails: 0, toBlobCalls: 0 };
        HTMLCanvasElement.prototype.toBlob = function (...rest) {
          window.__avBitmapStats.toBlobCalls++;
          return window.__avOrigToBlob.call(this, ...rest);
        };
        Worker.prototype.postMessage = function (msg, transfer) {
          if (
            msg && msg.bitmap && msg.bitmap.width <= 96 && msg.bitmap.height <= 96 &&
            window.__avBitmapStats.transientFails === 0
          ) {
            window.__avBitmapStats.transientFails++;
            const id = msg.id;
            try { msg.bitmap.close(); } catch (_) {}
            setTimeout(() => {
              this.dispatchEvent(new MessageEvent("message", { data: { id, status: "oversized" } }));
            }, 0);
            return;
          }
          return window.__avOrigPostMessage.call(this, msg, transfer);
        };
        window.createImageBitmap = function (...args) {
          if (args[0] instanceof HTMLCanvasElement) {
            return window.__avOrigCreateBitmap(...args);
          }
          const st = window.__avBitmapStats;
          st.calls++;
          st.active++;
          if (st.active > st.maxConcurrent) st.maxConcurrent = st.active;
          return window.__avOrigCreateBitmap(...args).then(
            (bmp) => new Promise((resolve) => setTimeout(() => { st.active--; resolve(bmp); }, 60)),
            (err) => { st.active--; throw err; },
          );
        };
        return true;
      })()`);
      let roomsCreated = 0;
      for (const def of bigAvMxcs) {
        const created = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
          name: def.name,
          preset: "private_chat",
          initial_state: [{ type: "m.room.avatar", state_key: "", content: { url: def.mxc } }],
        });
        if (created.json?.room_id) {
          createdRooms.push(created.json.room_id);
          roomsCreated++;
        }
      }
      if (roomsCreated === 3) {
        await avPage.key("k", "KeyK", 75, 2);
        await avPage.type("Big Av");
        const foundScaled = await avPage.waitFor(
          (t) => {
            const body = t.split("\n").slice(2);
            return body.some((l) => l.includes("Big Av1")) &&
              body.some((l) => l.includes("Big Av2")) &&
              body.some((l) => l.includes("Big Av3"));
          },
          "all 3 Big Av rooms in sidebar",
          20000,
        );
        if (foundScaled) {
          for (let i = 0; i < 120 && !scaledAvOk; i++) {
            await sleep(150);
            const probe = await avPage.eval(`(() => {
              const imgs = [...document.querySelectorAll('#avatars .mr-avatar-room img.mr-avatar-img')];
              const out = [];
              for (const img of imgs) {
                if (!img.complete || img.naturalWidth <= 0) continue;
                const c = document.createElement('canvas');
                c.width = img.naturalWidth;
                c.height = img.naturalHeight;
                const ctx = c.getContext('2d');
                ctx.drawImage(img, 0, 0);
                const d = ctx.getImageData(Math.floor(c.width / 2), Math.floor(c.height / 2), 1, 1).data;
                out.push({ nw: img.naturalWidth, nh: img.naturalHeight, px: [d[0], d[1], d[2], d[3]] });
              }
              return out;
            })()`);
            const stats = await avPage.eval("window.__avBitmapStats");
            const matches96 = (probe || []).filter((p) => p.nw === 96 && p.nh === 96 && p.px[1] > 170);
            scaledAvInfo = JSON.stringify({ matches96: matches96.length, stats, probe });
            if (matches96.length >= 3) {
              scaledAvOk = true;
              scaledAvConcOk = !!stats && stats.calls >= 4 && stats.maxConcurrent === 1 &&
                stats.transientFails === 1 && stats.toBlobCalls === 0;
            }
          }
          await avPage.key("Enter", "Enter", 13);
        }
      }
      await avPage.eval(`(() => {
        if (window.__avOrigCreateBitmap) {
          window.createImageBitmap = window.__avOrigCreateBitmap;
          delete window.__avOrigCreateBitmap;
        }
        if (window.__avOrigToBlob) {
          HTMLCanvasElement.prototype.toBlob = window.__avOrigToBlob;
          delete window.__avOrigToBlob;
        }
        if (window.__avOrigPostMessage) {
          Worker.prototype.postMessage = window.__avOrigPostMessage;
          delete window.__avOrigPostMessage;
        }
        return true;
      })()`).catch(() => {});
    }
    ok("avatars: three concurrent 600x600 un-thumbnailed avatars serialize through DownscaleAvatar (maxConcurrent=1) and recover from RetryLater to 96x96 PNG imgs",
      scaledAvOk && scaledAvConcOk, scaledAvInfo);

    // Logout: reload returns to the login screen with ZERO avatar elements left AND every
    // created avatar blob: URL explicitly revoked before reload.
    await avPage.eval("window.__beforeAvLogout = 1");
    await logOut(avPage);
    let avLoggedOut = false;
    for (let i = 0; i < 300 && !avLoggedOut; i++) {
      await sleep(100);
      avLoggedOut = (await avPage.eval("document.readyState === 'complete' && window.__beforeAvLogout === undefined").catch(() => false)) === true;
    }
    const backToLogin = avLoggedOut && (await avPage.waitText("Log in to Matrix", 60000));
    const avatarsAfterLogout = await avPage.eval("document.getElementById('avatars')?.children.length ?? -1");
    const blobAudit = await avPage.eval(`(() => {
      try {
        const s = JSON.parse(sessionStorage.getItem('mr.smoke.avBlobs') || 'null');
        if (!s) return { ok: false, reason: 'missing' };
        const unrevoked = s.created.filter((u) => !s.revoked.includes(u));
        return { ok: true, created: s.created.length, revoked: s.revoked.length, unrevoked: unrevoked.length };
      } catch (e) {
        return { ok: false, reason: String(e) };
      }
    })()`);
    ok("avatars: logout leaves zero avatar elements behind and revokes every cached blob: URL",
      backToLogin && avatarsAfterLogout === 0 && blobAudit?.ok && blobAudit.created >= 3 && blobAudit.unrevoked === 0,
      `reloaded=${avLoggedOut}, login=${backToLogin}, els=${avatarsAfterLogout}, blobs=${JSON.stringify(blobAudit)}`);
  } finally {
    const aliceToken = aliceAuth?.access_token;
    const bobToken = bobAuth?.access_token;
    const aliceId = aliceAuth?.user_id;
    const bobId = bobAuth?.user_id;
    // (An empty address takes a picture away; a request without one is refused.)
    if (aliceToken && aliceId) {
      await cs("PUT", `/_matrix/client/v3/profile/${encodeURIComponent(aliceId)}/avatar_url`, aliceToken, { avatar_url: prevAliceAvatar ?? "" }).catch(() => {});
      for (const roomId of createdRooms) {
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, aliceToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, aliceToken, {}).catch(() => {});
      }
      await cs("POST", "/_matrix/client/v3/logout", aliceToken, {}).catch(() => {});
    }
    if (bobToken && bobId) {
      await cs("PUT", `/_matrix/client/v3/profile/${encodeURIComponent(bobId)}/avatar_url`, bobToken, { avatar_url: prevBobAvatar ?? "" }).catch(() => {});
      if (prevDirect) {
        await cs("PUT", `/_matrix/client/v3/user/${encodeURIComponent(bobId)}/account_data/m.direct`, bobToken, prevDirect).catch(() => {});
      }
      if (dirRoomId) {
        await cs("PUT", `/_matrix/client/v3/directory/list/room/${encodeURIComponent(dirRoomId)}`, bobToken, { visibility: "private" }).catch(() => {});
      }
      if (l4Alias) {
        await cs("DELETE", `/_matrix/client/v3/directory/room/${encodeURIComponent(l4Alias)}`, bobToken).catch(() => {});
      }
      for (const roomId of createdRooms) {
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, bobToken, {}).catch(() => {});
      }
      await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
    }
    await avPage.close().catch(() => {});
  }
}
