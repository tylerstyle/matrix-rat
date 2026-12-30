// A phone's fingers: tapping text, the palette from the key bar, the message box, a login typed there.

import { info, sessionUrl, sleep } from "./run.mjs";
import { GRID } from "./page.mjs";
import { fillInLogin, isSyncedScreen, keptBy } from "./login.mjs";

let nextTouchId = 500;
// Each touch has a number of its own.
export const touchId = () => nextTouchId++;

// The page is a phone of this size from now on.
export async function setPhoneMetrics(page, width, height) {
  await page.cmd("Emulation.setTouchEmulationEnabled", {
    enabled: true, configuration: "mobile", maxTouchPoints: 2,
  });
  await page.cmd("Emulation.setDeviceMetricsOverride", {
    width, height, deviceScaleFactor: 2, mobile: true,
  });
  await sleep(180);
}

// Where some text stands: the middle of it, its top and bottom, its left and right; only what begins
// in the columns `from` to `to`.
export const findCenter = (page, needle, from = 0, to = 100000) => page.eval(`(() => {
  const g = ${GRID}; if (!g) return null;
  const needle = ${JSON.stringify(needle)};
  for (const row of g.children) {
    const cells = [...row.children];
    const line = cells.map(s => s.textContent || ' ').join('');
    const i = line.indexOf(needle, ${from});
    if (i >= 0 && i < ${to}) {
      const j = Math.min(cells.length - 1, i + Math.max(0, needle.length - 1));
      const r1 = cells[i].getBoundingClientRect();
      const r2 = cells[j].getBoundingClientRect();
      return [(r1.left + r2.right) / 2, (r1.top + r2.bottom) / 2, r1.top, r1.bottom, r1.left, r2.right];
    }
  }
  return null;
})()`);

// Taps some text, and says where it stood.
export async function tapText(page, needle, from = 0, to = 100000) {
  const pt = await findCenter(page, needle, from, to);
  if (!pt) return null;
  await page.tap(pt[0], pt[1], touchId());
  return pt;
}

// Asks until there is an answer; a question that fails is asked again.
export async function pollEval(fn, ms = 15000, step = 100) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    try {
      const v = await fn();
      if (v) return v;
    } catch {}
    await sleep(step);
  }
  return null;
}

// Logs in on a page as somebody does it, and says whether it came to the rooms.
export async function loginViaUi(page, user, password, requireRooms = true) {
  await page.navigate(sessionUrl);
  await fillInLogin(page, user, password);
  const synced = await page.waitFor((t) => isSyncedScreen(t, requireRooms), `synced session for ${page.name}`, 60000);
  return { synced, rec: await keptBy(page) };
}

// Whether a room of this name is open.
export const hasRoomHeader = (t, roomName) =>
  t.split("\n").slice(0, 3).some((l) => l.includes(roomName));

// Opens the palette with the key bar (or with Ctrl-P), types into it and runs what it finds.
export async function openPaletteAndPick(page, query, expectLabel, useBar = true) {
  if (useBar) {
    const kb = await page.keybarState();
    const pt = kb.keys?.palette;
    const hit = pt ? await page.eval(`document.elementFromPoint(${pt[0]}, ${pt[1]})?.textContent || ''`) : null;
    await page.pressBar("palette", touchId());
    const okBar = await page.waitText("Command palette", 4000);
    if (!okBar) {
      info(`[${page.name}] bar ☰ missed palette: pt=${JSON.stringify(pt)} col=${kb.cols?.palette} hit=${JSON.stringify(hit)} line=${JSON.stringify(kb.line)}`);
      return false;
    }
  } else {
    await page.key("p", "KeyP", 80, 2);
    if (!(await page.waitText("Command palette", 8000))) return false;
  }
  await sleep(80);
  await page.type(query);
  const matched = await page.waitFor(
    (t) => t.includes(expectLabel),
    `palette entry ${expectLabel}`,
    8000,
  );
  if (!matched) {
    await page.key("Escape", "Escape", 27);
    return false;
  }
  await sleep(80);
  await page.key("Enter", "Enter", 13);
  await page.waitGone("Command palette", 8000);
  await sleep(120);
  return true;
}

// Taps (or clicks) the message box.
export async function focusComposer(page, useTouch = true) {
  const g = await page.geometry();
  const cell = await page.find("3 Message");
  if (!cell) return false;
  const x = cell[0] + g.cellW * 2;
  const y = cell[1] + g.cellH;
  if (useTouch) await page.tap(x, y, touchId());
  else await page.click(x, y);
  await sleep(120);
  return true;
}
