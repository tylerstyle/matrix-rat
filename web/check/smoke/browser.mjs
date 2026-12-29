// What the app has from the browser around it: its storage and caches as the doctor shows them, the
// light or dark scheme, the permission for notifications, the clipboard. And that it refuses to run
// in another page's frame.

import { deflateSync } from "node:zlib";
import { consoleLines, info, noted, ok, pageUrl, sessionUrl, sleep } from "./driver/run.mjs";
import { send } from "./driver/devtools.mjs";
import { demoUrl, Page } from "./driver/page.mjs";
import { afterLogin, isSyncedScreen } from "./driver/login.mjs";

// --- 2f. The doctor's caches (docs/developers/WEB-PHASE-3.md, B4) ----------------------

export async function doctor() {
  // In ?demo: the doctor opens, the site's storage estimate resolves, nothing is missing.
  const dr = await Page.open("doctor-demo", null, 390, 844);
  await dr.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await dr.size(390, 844, true);
  await dr.navigate(demoUrl);
  await dr.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn for the doctor");
  await dr.pressBar("palette", 80);
  await dr.waitText("Command palette", 5000);
  await dr.cmd("Input.insertText", { text: "what the app found" });
  await dr.waitText("What the app found here", 5000);
  await dr.key("Enter", "Enter", 13);
  const demoOpened = await dr.waitText("What the app found", 5000);
  const demoCaches = await dr.waitFor((t) => t.includes("Caches") && t.includes("Site storage"), "the Caches section", 5000);
  const demoResolved = await dr.waitFor((t) => /Site storage\s+\S/.test(t) && !t.includes("measuring"), "the site storage estimate", 10000);
  const demoText = await dr.text();
  const siteLine = demoText.split("\n").find((l) => l.includes("Site storage")) ?? "";
  await dr.screenshot("6j-doctor-demo.png");
  ok("the doctor in ?demo shows the Caches section, the site's storage resolves, and nothing is missing",
    demoOpened && demoCaches && demoResolved && /(of|used|up to|not available)/.test(siteLine) &&
    !demoText.includes("Media cache") && demoText.includes("Nothing is missing"),
    `site=${JSON.stringify(siteLine.trim().slice(0, 60))}`);
  await dr.pressBar("esc", 81);
  const demoClosed = await dr.waitGone("What the app found", 5000);
  ok("the doctor closes with Esc", demoClosed);
  await dr.close();

  if (!sessionUrl) {
    info("the doctor with a session (part 2f) needs a session page URL: skipped");
  } else {
    // Logged in: a room with 300 messages and 5 pictures; the doctor under a 4x slower
    // processor shows the stores, the media cache, the site's storage and the cached media,
    // and the page is timed while it measures.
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
    const makePng = (w, h, shade) => {
      const raw = Buffer.alloc((w * 4 + 1) * h);
      for (let y = 0; y < h; y++) {
        const row = y * (w * 4 + 1);
        for (let x = 0; x < w; x++) {
          const p = row + 1 + x * 4;
          raw[p] = (x * 3 + shade) & 255; raw[p + 1] = (y * 3 + shade * 2) & 255; raw[p + 2] = shade; raw[p + 3] = 255;
        }
      }
      const ihdr = Buffer.alloc(13);
      ihdr.writeUInt32BE(w, 0);
      ihdr.writeUInt32BE(h, 4);
      ihdr[8] = 8; ihdr[9] = 6;
      return Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), pngChunk("IHDR", ihdr),
        pngChunk("IDAT", deflateSync(raw)), pngChunk("IEND", Buffer.alloc(0))]);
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
      return { ok: res.ok, status: res.status, json: await res.json().catch(() => null) };
    };
    noted.secret("password", "bobpass");
    const bob = (await cs("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user: "bob" },
      password: "bobpass",
      initial_device_display_name: "smoke doctor setup",
    })).json;
    const bobToken = bob?.access_token ?? "";
    if (bobToken) noted.secret("token", bobToken);
    if (bob?.device_id) noted.named("device", bob.device_id);
    let roomId = null;
    let doctorToken = "";
    try {
      const created = await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
        name: "Doctor Cache Room",
        preset: "private_chat",
      });
      roomId = created.json?.room_id ?? null;
      const encRoom = encodeURIComponent(roomId ?? "");
      const tag = Date.now();
      for (let start = 1; roomId && start <= 295; start += 16) {
        const batch = [];
        for (let i = start; i < Math.min(start + 16, 296); i++) {
          batch.push(cs("PUT", `/_matrix/client/v3/rooms/${encRoom}/send/m.room.message/doc-${tag}-${i}`, bobToken, {
            msgtype: "m.text",
            body: `doctor-cache-message ${i}`,
          }));
        }
        await Promise.all(batch);
      }
      for (let n = 1; roomId && n <= 5; n++) {
        const png = makePng(160, 120, 40 * n);
        const up = await cs("POST", `/_matrix/media/v3/upload?filename=doctor-${n}.png`, bobToken, png, "image/png");
        await cs("PUT", `/_matrix/client/v3/rooms/${encRoom}/send/m.room.message/docp-${tag}-${n}`, bobToken, {
          msgtype: "m.image",
          body: `doctor-${n}.png`,
          url: up.json?.content_uri,
          info: { mimetype: "image/png", w: 160, h: 120, size: png.length },
        });
      }

      const live = await Page.open("doctor-session", sessionUrl, 1280, 800);
      try {
        await live.waitText("Log in to Matrix", 60000);
        await live.clearField();
        await live.type(homeserver);
        await live.key("Tab", "Tab", 9);
        await live.type("bob");
        await live.key("Tab", "Tab", 9);
        await live.type("bobpass");
        await live.key("Enter", "Enter", 13);
        // What bob's account puts over everything by itself (OFFERS) goes away first,
        // or it takes the room filter's keys.
        const syncedLive = await live.waitFor((t) => isSyncedScreen(t), "the doctor session's sync", 60000) &&
          (await afterLogin(live, "bob"));
        const doctorRec = (await live.eval(`(() => { try { return JSON.parse(localStorage.getItem('mr.session')); } catch (e) { return null; } })()`));
        if (doctorRec) {
          noted.kept(doctorRec);
          doctorToken = doctorRec.tokens?.access ?? "";
        }
        await live.key("k", "KeyK", 75, 2);
        await sleep(100);
        await live.type("Doctor Cache Room");
        await live.waitFor((t) => t.split("\n").slice(2).some((l) => l.slice(0, 26).includes("Doctor Cache")),
          "the doctor room in the list", 8000);
        await live.key("Enter", "Enter", 13);
        const opened = await live.waitFor((t) => t.includes("#Doctor Cache Room") &&
          (t.includes("doctor-cache-message 295") || t.includes("doctor-5.png") || t.includes("doctor-cache-message")),
          "the doctor room's newest messages", 30000);
        // Scroll back so the older messages are loaded and cached too (the first load only
        // brings the newest), then to the newest again, whose pictures load and are cached.
        const spot = await live.find("doctor-cache-message");
        if (spot) await live.click(spot[0], spot[1]);
        let oldestSeen = 0;
        for (let step = 0; step < 60; step++) {
          const numbers = [...(await live.text()).matchAll(/doctor-cache-message (\d+)/g)].map((m) => Number(m[1]));
          if (numbers.length) oldestSeen = Math.min(...numbers);
          if (oldestSeen > 0 && oldestSeen <= 20) break;
          await live.key("PageUp", "PageUp", 33);
          await sleep(300);
        }
        await live.key("End", "End", 35);
        await sleep(3000);
        info(`doctor room: scrolled back to message ${oldestSeen} of 295`);

        // The phone's profile: its size and a processor 4 times slower.
        await live.size(390, 844, true);
        await sleep(300);
        await live.cmd("Emulation.setCPUThrottlingRate", { rate: 4 });
        await live.eval(`(() => {
          window.__doc = { maxFrameGap: 0, maxLongTask: 0, longTasks: 0 };
          let last = performance.now();
          const tick = (now) => {
            window.__doc.maxFrameGap = Math.max(window.__doc.maxFrameGap, now - last);
            last = now;
            requestAnimationFrame(tick);
          };
          requestAnimationFrame(tick);
          try {
            new PerformanceObserver((list) => {
              for (const e of list.getEntries()) {
                window.__doc.longTasks++;
                window.__doc.maxLongTask = Math.max(window.__doc.maxLongTask, e.duration);
              }
            }).observe({ type: "longtask" });
          } catch (e) {}
          return true;
        })()`);
        await sleep(300);
        await live.key("p", "KeyP", 80, 2);
        await live.waitText("Command palette", 10000);
        await live.type("what the app found");
        await live.waitText("What the app found here", 10000);
        // Timed from here: only opening the doctor and what it measures.
        await sleep(400);
        await live.eval("window.__doc.maxFrameGap = 0; window.__doc.maxLongTask = 0; window.__doc.longTasks = 0; true");
        const started = Date.now();
        await live.key("Enter", "Enter", 13);
        const showed = await live.waitText("What the app found", 10000);
        // On a phone the Caches section ends below the first screen (since 1.6 the push row
        // and its hint come before it), and End stays in the phone's text field: ↓ while it
        // waits, so the end, with Cached media, is in view as the rows grow.
        const scrolledUntil = async (test, what, ms) => {
          const end = Date.now() + ms;
          let text = "";
          while (Date.now() < end) {
            for (let i = 0; i < 4; i++) await live.key("ArrowDown", "ArrowDown", 40);
            text = await live.text().catch(() => "");
            if (test(text)) return true;
            await sleep(400);
          }
          info(`[doctor-session] timed out waiting for ${what}; top line: ${text.split("\n")[0]?.trim()}`);
          return false;
        };
        // Everything measured resolves: no row still says "measuring…".
        const resolved = await scrolledUntil((t) => t.includes("Cached media") && t.includes("Site storage") &&
          t.includes("Media cache") && !t.includes("measuring"), "the doctor's measurements", 60000);
        const wallMs = Date.now() - started;
        await sleep(300);
        const stats = await live.eval("window.__doc");
        await live.cmd("Emulation.setCPUThrottlingRate", { rate: 1 });
        const lines = await live.text();
        // Without the frame of the popup: what a narrow screen wraps reads on.
        const squashed = lines.replace(/[│╭╮╰╯─\s]+/g, " ");
        const cached = lines.split("\n").find((l) => l.includes("Cached media")) ?? "";
        const mediaCache = lines.split("\n").find((l) => l.includes("Media cache")) ?? "";
        await live.screenshot("6k-doctor-session.png");
        const items = Number(/\((\d+) items?\)/.exec(cached)?.[1] ?? 0);
        info(`doctor at 4x: wall ${wallMs} ms, longest frame gap ${Math.round(stats?.maxFrameGap ?? -1)} ms, ` +
          `longest long task ${Math.round(stats?.maxLongTask ?? -1)} ms (${stats?.longTasks ?? "?"} long tasks), ` +
          `scrolled back to ${oldestSeen}, ` +
          `cached media line ${JSON.stringify(cached.trim().slice(0, 60))}`);
        ok("the doctor in a live session (phone, 4x slower): the stores, the cached media and the site's storage resolve",
          syncedLive && !!opened && showed && resolved && items >= 1 && !/\b0 B \(/.test(cached) &&
          !/Media cache\s+0 B/.test(mediaCache) && squashed.includes("Other stores") &&
          squashed.includes("cannot be measured here"),
          `items=${items}, media=${JSON.stringify(mediaCache.trim().slice(0, 40))}, other=${squashed.includes("cannot be measured here")}`);
        // Closed and opened again: it measures again, and the page is fine.
        await live.key("Escape", "Escape", 27);
        await live.waitGone("What the app found", 5000);
        await live.key("p", "KeyP", 80, 2);
        await live.waitText("Command palette", 10000);
        await live.type("what the app found");
        await live.waitText("What the app found here", 10000);
        await live.key("Enter", "Enter", 13);
        await live.waitText("What the app found", 10000);
        const again = await scrolledUntil((t) => t.includes("Cached media") && !t.includes("measuring"), "the second measuring", 60000);
        ok("the doctor opened again measures again", again);
        await live.key("Escape", "Escape", 27);
      } finally {
        await live.close();
      }
    } finally {
      if (roomId) {
        const encRoom = encodeURIComponent(roomId);
        await cs("POST", `/_matrix/client/v3/rooms/${encRoom}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encRoom}/forget`, bobToken, {}).catch(() => {});
      }
      if (bobToken) await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
      // The browser's own device, so no stale one is left on the account.
      if (doctorToken) await cs("POST", "/_matrix/client/v3/logout", doctorToken, {}).catch(() => {});
    }
  }
}

// --- 3. In a frame: refused ----------------------------------------------------------

export async function framed() {
  // A page of the same origin without the page's content security policy (smoke.sh's
  // /frame-check) holds the demo in a frame.
  const page = await Page.open("framed", new URL("frame-check", pageUrl).href);
  let framed = null;
  for (let i = 0; i < 100 && !framed?.shown; i++) {
    await sleep(100);
    framed = await page.eval(`(() => { const d = document.getElementById('framed')?.contentDocument;
      const o = d?.getElementById('overlay'); if (!o) return null;
      return { shown: !o.hidden, text: d.getElementById('overlay-text').textContent,
        grid: !!d.getElementById('term_ratzilla_grid') }; })()`);
  }
  ok("in a frame the page refuses to run", !!framed?.shown && !framed.grid && framed.text.includes("page of its own"),
    framed?.text ?? "no frame");
  await page.screenshot("7-framed.png");
}

// --- 4. Stored settings and the colour scheme ----------------------------------------

export async function scheme() {
  const chromeColors = `(() => {
    const bg = (id) => {
      const el = id === 'body' ? document.body : document.getElementById(id);
      return el ? getComputedStyle(el).backgroundColor : null;
    };
    const metaLight = document.getElementById('theme-color-light')?.getAttribute('content') ?? null;
    const metaDark = document.getElementById('theme-color-dark')?.getAttribute('content') ?? null;
    return {
      body: bg('body'),
      bar: bg('bar'),
      field: bg('field'),
      fieldText: bg('field-text'),
      send: bg('field-send'),
      metaLight,
      metaDark,
    };
  })()`;

  // Empty mr.config + prefers-color-scheme: light -> default partner is rat-light (newsprint
  // paper #f4f1ea / surface #e9e5da), and both the grid (including its phone key bar) and
  // the page frame (body, #bar, theme-color) follow rat-light; switching to dark moves
  // both back to rat-dark (#16161d / #1f1f28).
  const frame = await Page.open("scheme-frame", null, 390, 844, "light");
  await frame.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
  await frame.size(390, 844, true);
  await frame.navigate(demoUrl);
  await frame.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "demo drawn in rat-light");
  let lightGrid = await frame.background();
  for (let i = 0; i < 40 && lightGrid !== "rgb(244, 241, 234)"; i++) {
    await sleep(100);
    lightGrid = await frame.background();
  }
  const lightChrome = await frame.eval(chromeColors);
  const lightKb = await frame.keybarState();
  ok("with empty mr.config on light scheme, grid, key bar, and page chrome follow rat-light paper",
    lightGrid === "rgb(244, 241, 234)" && lightChrome.body === "rgb(244, 241, 234)" &&
    lightChrome.bar === "rgb(233, 229, 218)" &&
    lightKb.visible && lightKb.aboveComposer &&
    lightChrome.metaLight === "#f4f1ea" && lightChrome.metaDark === "#f4f1ea",
    `grid=${lightGrid}, bar=${lightChrome.bar}, kbEsc=${lightKb.esc?.bg}, meta=${lightChrome.metaLight}`);
  await frame.screenshot("8b-rat-light-phone.png");

  await frame.scheme("dark");
  let darkGrid = lightGrid;
  for (let i = 0; i < 50 && darkGrid !== "rgb(22, 22, 29)"; i++) {
    await sleep(100);
    darkGrid = await frame.background();
  }
  const darkChrome = await frame.eval(chromeColors);
  const darkKb = await frame.keybarState();
  ok("switching to dark moves grid, key bar, and page chrome to rat-dark",
    darkGrid === "rgb(22, 22, 29)" && darkChrome.body === "rgb(22, 22, 29)" &&
    darkChrome.bar === "rgb(31, 31, 40)" &&
    darkKb.visible && darkKb.esc?.bg !== lightKb.esc?.bg &&
    darkChrome.metaDark === "#16161d" && darkChrome.metaLight === "#16161d",
    `grid=${darkGrid}, bar=${darkChrome.bar}, kbEsc=${darkKb.esc?.bg}, meta=${darkChrome.metaDark}`);

  // Restored S4 case: visible #field bar (mr.text_field=always) follows theme colours for
  // #field, #field-text, and #field-send (both disabled surface-high and enabled primary)
  // in rat-light and rat-dark.
  await frame.eval("localStorage.setItem('mr.text_field', 'always')");
  await frame.scheme("light");
  await frame.navigate(demoUrl);
  await frame.waitFor((t) => t.includes("📎") || t.includes("Rooms"), "bar mode in rat-light");
  let barLightGrid = await frame.background();
  for (let i = 0; i < 40 && barLightGrid !== "rgb(244, 241, 234)"; i++) {
    await sleep(100);
    barLightGrid = await frame.background();
  }
  const barLightDisabled = await frame.eval(chromeColors);
  await frame.eval("document.getElementById('field-text').focus(); true");
  await frame.cmd("Input.insertText", { text: "a" });
  await sleep(80);
  const barLight = await frame.eval(chromeColors);
  await frame.scheme("dark");
  let barDarkGrid = barLightGrid;
  for (let i = 0; i < 50 && barDarkGrid !== "rgb(22, 22, 29)"; i++) {
    await sleep(100);
    barDarkGrid = await frame.background();
  }
  const barDark = await frame.eval(chromeColors);
  ok("visible #field bar (#field, #field-text, #field-send) follows rat-light and rat-dark colours",
    barLightDisabled.send === "rgb(220, 214, 198)" &&
    barLight.field === "rgb(233, 229, 218)" && barLight.fieldText === "rgb(244, 241, 234)" &&
    barLight.send === "rgb(36, 71, 107)" &&
    barDark.field === "rgb(31, 31, 40)" && barDark.fieldText === "rgb(22, 22, 29)" &&
    barDark.send === "rgb(127, 180, 202)",
    `light=(${barLight.field}, ${barLight.fieldText}, dis=${barLightDisabled.send}/en=${barLight.send}), dark=(${barDark.field}, ${barDark.fieldText}, ${barDark.send})`);
  await frame.close();

  // The settings come from the browser's storage (mr.config): a theme for a light system.
  const page = await Page.open("scheme", null, 1280, 800, "dark");
  // Stored in the demo's own document, before its first script: the app's own page never runs
  // in this storage. It keeps its colours, and once more as it is being left, some
  // milliseconds after the next document has started.
  await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source:
    `localStorage.setItem('mr.config', 'theme_light = "solarized-light"\\n')` });
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  const dark = await page.background();
  await page.scheme("light");
  let light = dark;
  for (let i = 0; i < 50 && light === dark; i++) {
    await sleep(100);
    light = await page.background();
  }
  const solChrome = await page.eval(chromeColors);
  ok("the stored settings are read and the theme and page bar follow the system's scheme",
    light === "rgb(253, 246, 227)" && solChrome.bar === "rgb(238, 232, 213)",
    `${dark} -> ${light}, bar=${solChrome.bar}`);
  await page.screenshot("8-light.png");
  await page.scheme("dark");
  let again = light;
  for (let i = 0; i < 50 && again === light; i++) {
    await sleep(100);
    again = await page.background();
  }
  const backChrome = await page.eval(chromeColors);
  ok("and back to dark", again === dark && backChrome.bar === "rgb(31, 31, 40)",
    `${again}, bar=${backChrome.bar}`);
  const demoKept = await page.eval(`Object.keys(localStorage).filter((k) => k.startsWith('mr.page_colors'))
    .map((k) => k + "=" + localStorage.getItem(k))`);
  ok("the demo keeps no colours for the next start", demoKept.length === 0, demoKept.join(","));
  await page.close();

  // A light theme on a dark system: from the second start on the page has its colours
  // before the app runs, not only after it (web/early.js). Seen before the first script of
  // the app, then with the stylesheet there, while the splash screen is up.
  const splash = await Page.open("scheme-splash", null, 390, 844, "dark");
  await splash.navigate(pageUrl);
  await splash.eval(`localStorage.setItem('mr.config', 'theme = "rat-light"\\n')`);
  await splash.cmd("Page.addScriptToEvaluateOnNewDocument", { source: `
    window.__mrEarly = {};
    const metas = () => ['theme-color-dark', 'theme-color-light']
      .map((id) => document.getElementById(id)?.getAttribute('content') ?? '-').join(' ');
    document.addEventListener('readystatechange', () => {
      if (document.readyState !== 'interactive') return;
      const style = document.documentElement.style;
      window.__mrEarly.parsed = [style.getPropertyValue('--mr-bg'), style.getPropertyValue('--mr-fg'),
        style.getPropertyValue('color-scheme'), metas()].join(' ');
    });
    document.addEventListener('DOMContentLoaded', () => {
      const splash = document.getElementById('splash');
      window.__mrEarly.styled = [getComputedStyle(document.body).backgroundColor,
        splash && !splash.hidden ? getComputedStyle(splash).backgroundColor : 'no splash'].join(' ');
    });` });
  const early = async () => {
    await splash.navigate(pageUrl);
    await splash.waitText("Log in to Matrix", 60000);
    let grid = null;
    for (let i = 0; i < 50 && grid !== "rgb(244, 241, 234)"; i++) {
      await sleep(100);
      grid = await splash.eval("getComputedStyle(document.body).backgroundColor");
    }
    return { ...(await splash.eval("window.__mrEarly")), then: grid };
  };
  const first = await early();
  const kept = await splash.eval("[localStorage.getItem('mr.page_colors.dark'), localStorage.getItem('mr.page_colors.light')]");
  const second = await early();
  ok("a light theme on a dark system: the page keeps its colours for the next start",
    first.then === "rgb(244, 241, 234)" && kept.every((k) => k?.startsWith("light #f4f1ea ")),
    `${first.then}, kept=${JSON.stringify(kept)}`);
  ok("and the next start is light from its first paint, splash screen and browser bars too",
    second.parsed === "#f4f1ea #000000 light #f4f1ea #f4f1ea" &&
    second.styled === "rgb(244, 241, 234) rgb(244, 241, 234)",
    JSON.stringify({ first, second }));
  // Not what it keeps, but something else: nothing of it is used.
  await splash.eval("localStorage.setItem('mr.page_colors.dark', 'light url(https://example.org) - - - - - - - -')");
  const planted = await early();
  ok("anything else in the place of the colours is not used",
    planted.parsed.trim() === "#16161d #f4f1ea" && planted.styled.startsWith("rgb(22, 22, 29)"),
    JSON.stringify(planted));
  await splash.close();
}

// --- 5b. The browser's answer about notifications, links and copy (step 18, part 1) --

const keyC = (page) => page.key("c", "KeyC", 67, 0, "c");

export async function notificationsAllowed() {
  // Granted: the answer is in the row, and a reload finds it already (nothing is asked
  // again).
  const page = await Page.open("granted", demoUrl);
  await page.waitText("Rooms");
  await page.key("F2", "F2", 113);
  const allow = (await page.waitText("Allow notifications")) ? await page.find("Allow notifications") : null;
  ok("not asked yet: the settings offer Allow", !!allow);
  await send("Browser.grantPermissions", {
    permissions: ["notifications"], origin: new URL(pageUrl).origin, browserContextId: page.browserContextId,
  });
  if (allow) await page.click(allow[0], allow[1]);
  const said = await page.waitText("allowed", 5000);
  ok("allowed: the row says so, and Allow is gone", said && !(await page.text()).includes("Allow notifications"));
  await page.screenshot("9-allowed.png");
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  await page.key("F2", "F2", 113);
  const again = await page.waitText("allowed", 5000);
  ok("after a reload the row already says allowed, with nothing to ask",
    again && !(await page.text()).includes("Allow notifications"));
}

export async function noNotifications() {
  // A browser without notifications (an iPhone's tab): said, nothing to ask.
  const page = await Page.open("no-notifications", null);
  await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: "delete window.Notification;" });
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  await page.key("F2", "F2", 113);
  const said = await page.waitText("not available", 5000);
  ok("without the Notification API: the row says not available, with no Allow",
    said && !(await page.text()).includes("Allow notifications"));
  await page.screenshot("10-no-notifications.png");
}

export async function noClipboard() {
  // Copy where the page has no clipboard (plain http, not a secure context).
  const plain = new URL(demoUrl);
  plain.hostname = "plain.test";
  const page = await Page.open("plain-http", plain.href);
  await page.waitText("Rooms");
  const none = await page.eval("!window.isSecureContext && navigator.clipboard === undefined");
  ok("plain http: the page has no clipboard", none === true);
  await page.key("ArrowUp", "ArrowUp", 38);
  await keyC(page);
  ok("no clipboard: the app says it could not copy", await page.waitText("Could not copy", 5000));
  ok("and the console names the kind only", consoleLines.some((line) => line.includes("matrix-rat: no clipboard here")));
  await page.screenshot("11-no-clipboard.png");
}

export async function refusedCopy() {
  // Copy that the browser refuses.
  const page = await Page.open("refused-copy", demoUrl);
  await page.waitText("Rooms");
  await page.eval(`Object.defineProperty(navigator, "clipboard", { configurable: true, value: {
    writeText: () => Promise.reject(new DOMException("secret-clipboard-reason", "NotAllowedError")) } }); true`);
  await page.key("ArrowUp", "ArrowUp", 38);
  await keyC(page);
  ok("a refused copy: the app says it could not copy", await page.waitText("Could not copy", 5000));
  ok("and the console names the kind, not the reason",
    consoleLines.some((line) => line.includes("matrix-rat: the browser refused to copy")) &&
    !consoleLines.some((line) => line.includes("secret-clipboard-reason") || line.includes("NotAllowedError")));
}
