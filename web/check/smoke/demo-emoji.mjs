// Emoji in the demo: the picker, big emoji in the messages, a phone's sheet.

import { ok, sleep, until } from "./driver/run.mjs";
import { demoUrl, GRID, Page } from "./driver/page.mjs";

// Whether the emoji window goes away. One that stays open is false.
const emojiCloses = (page) =>
  until(() => page.eval("document.getElementById('emoji-overlay')?.hidden === true"), 5000);

// Desktop 1920x1080 emoji picker size cap + single-layer #backdrop dim
// overlay (zero per-cell Modifier::DIM churn across background grid cells, zero steady-
// frame #backdrop mutations, works in both dark and light themes with zero CSP issues).
export async function emojiPicker() {
  const deskEmoji = await Page.open("demo-emoji-backdrop", demoUrl, 1920, 1080);
  try {
    await deskEmoji.waitText("Rooms");
    await sleep(150);
    const backdropState = () => deskEmoji.eval(`(() => {
      const bd = document.getElementById('backdrop');
      if (!bd) return null;
      const cs = getComputedStyle(bd);
      const rects = [...bd.querySelectorAll('.mr-backdrop-rect')]
        .filter((el) => !el.hidden && getComputedStyle(el).display !== 'none')
        .map((el) => {
          const r = el.getBoundingClientRect();
          return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height, bg: getComputedStyle(el).backgroundColor };
        });
      return {
        hidden: bd.hidden === true,
        display: cs.display,
        opacity: parseFloat(cs.opacity),
        pointerEvents: cs.pointerEvents,
        rects,
      };
    })()`);
    const findPopupBox = (needle) => deskEmoji.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      const rows = [...g.children];
      for (let ri = 0; ri < rows.length; ri++) {
        const cells = [...rows[ri].children];
        for (let l = 0; l < cells.length; l++) {
          if (cells[l].textContent !== '╭') continue;
          let r = l + 1;
          while (r < cells.length && cells[r].textContent !== '╮') r++;
          if (r >= cells.length) continue;
          const title = cells.slice(l, r + 1).map((c) => c.textContent || '').join('');
          if (!title.includes(${JSON.stringify(needle)})) continue;
          const lr = cells[l].getBoundingClientRect();
          const rr = cells[r].getBoundingClientRect();
          let bottom = lr.bottom;
          for (let bi = ri + 1; bi < rows.length; bi++) {
            const bcells = [...rows[bi].children];
            if (bcells[l]?.textContent === '╰') {
              bottom = bcells[l].getBoundingClientRect().bottom;
              break;
            }
          }
          return { left: lr.left, top: lr.top, right: rr.right, bottom };
        }
      }
      return null;
    })()`);

    const idleBd = await backdropState();
    const totalSpans = await deskEmoji.eval(`document.querySelectorAll('#term_ratzilla_grid span').length`);
    // Observe grid span style mutations while opening the emoji picker.
    await deskEmoji.eval(`(() => {
      window.__gridMutations = new Set();
      window.__gridObserver = new MutationObserver((list) => {
        for (const m of list) { if (m.target.tagName === 'SPAN') window.__gridMutations.add(m.target); }
      });
      window.__gridObserver.observe(document.getElementById('term_ratzilla_grid'), { attributes: true, attributeFilter: ['style'], subtree: true });
      return true;
    })()`);

    // 1. Standalone `r` opens native #quick-react-pill (7 slots + +, chat NOT dimmed);
    //    clicking `+` morphs straight into native #emoji-overlay. Measure first-open time
    //    at 4× CPU throttling (cold TofuProbe strip-batching).
    const pollTrue = async (fn, ms) => {
      const end = Date.now() + ms;
      while (Date.now() < end) {
        if (await fn()) return true;
        await sleep(15);
      }
      return false;
    };
    const openPill = async (page) => {
      await page.key("2", "Digit2", 50, 1); // Alt-2 focus timeline
      await page.key("r", "KeyR", 82, 0, "r");
      // The pill comes with the next frame, which a busy machine draws late.
      return pollTrue(() => page.eval(`(() => {
        const p = document.getElementById('quick-react-pill');
        return !!p && !p.hidden && p.querySelectorAll('[data-qr-slot]').length === 7
          && !!p.querySelector('[data-qr-more]');
      })()`), 5000);
    };
    // The milliseconds from the click on `+` to the picker with its cells, or null if it
    // did not come.
    const timeFirstOpen = async (page) => {
      await page.cmd("Emulation.setCPUThrottlingRate", { rate: 4 });
      try {
        const t0 = Date.now();
        await page.eval(`document.querySelector('#quick-react-pill [data-qr-more]')?.click()`);
        const came = await pollTrue(() => page.eval(`(() => {
          const ov = document.getElementById('emoji-overlay');
          const qr = document.getElementById('quick-react-pill');
          return !!ov && !ov.hidden && (!qr || qr.hidden) && ov.querySelectorAll('.mr-ep-cell').length > 0;
        })()`), 10000);
        return came ? Date.now() - t0 : null;
      } finally {
        await page.cmd("Emulation.setCPUThrottlingRate", { rate: 1 }).catch(() => {});
      }
    };
    const qrOpen = await openPill(deskEmoji);
    const qrBd = await backdropState();
    const beforeCancelText = await deskEmoji.text();
    const promptMs = 1500;
    const firstOpens = [await timeFirstOpen(deskEmoji)];
    const morphedToPicker = firstOpens[0] !== null;
    // Other work on the machine can make one opening slow, but not each of three; a picker
    // that is slow itself is slow every time. Only a page of its own opens it cold again.
    while (morphedToPicker && firstOpens.length < 3 && !firstOpens.some((ms) => ms !== null && ms < promptMs)) {
      const again = await Page.open(`demo-emoji-first-open-${firstOpens.length + 1}`, demoUrl, 1920, 1080);
      try {
        await again.waitText("Rooms");
        await sleep(150);
        firstOpens.push(await openPill(again) ? await timeFirstOpen(again) : null);
      } finally {
        await again.close();
      }
    }
    ok("S3 emoji-overlay: first open completes promptly at 4x CPU throttle",
      firstOpens.every((ms) => ms !== null) && Math.min(...firstOpens) < promptMs,
      `firstOpenMs=${firstOpens.join(",")}`);

    // Focus Cancel (#emoji-close) in React mode and press Enter (with text "\\r" so CDP
    // fires Blink's native <button> activation just like a real keyboard) -> must close
    // WITHOUT sending any reaction.
    await deskEmoji.eval(`document.getElementById('emoji-close')?.focus()`);
    const cancelInfo = await deskEmoji.eval(`({
      label: document.getElementById('emoji-close')?.textContent ?? '',
      activeId: document.activeElement?.id ?? '',
    })`);
    await deskEmoji.key("Enter", "Enter", 13, 0, "\r");
    await sleep(120);
    const closedByCancel = await emojiCloses(deskEmoji);
    const afterCancelText = await deskEmoji.text();
    ok("S3 emoji-overlay: Enter on Cancel in React mode closes without sending a reaction",
      cancelInfo.label === "Cancel" && cancelInfo.activeId === "emoji-close" && closedByCancel && afterCancelText === beforeCancelText,
      `cancelLabel=${cancelInfo.label}, activeId=${cancelInfo.activeId}, closed=${closedByCancel}, textUnchanged=${afterCancelText === beforeCancelText}`);
    ok("quick-react pill: standalone r floats 7 slots + '+' without dimming and '+' morphs into #emoji-overlay",
      qrOpen && qrBd?.hidden === true && morphedToPicker,
      `qrOpen=${qrOpen}, qrHiddenBd=${qrBd?.hidden}, morphed=${morphedToPicker}`);

    // 2. Context menu (`m`) floats #quick-react-pill above menu; clicking a slot reacts and closes.
    await deskEmoji.key("2", "Digit2", 50, 1); // Alt-2 focus timeline
    await deskEmoji.key("m", "KeyM", 77, 0, "m");
    await sleep(120);
    const menuQrOk = await deskEmoji.eval(`(() => {
      const p = document.getElementById('quick-react-pill');
      return !!p && !p.hidden && p.querySelectorAll('[data-qr-slot]').length === 7;
    })()`);
    await deskEmoji.eval(`document.querySelector('#quick-react-pill [data-qr-slot="0"]')?.click()`);
    const menuQrClosed = await until(() => deskEmoji.eval(`(() => {
      const p = document.getElementById('quick-react-pill');
      return !p || p.hidden;
    })()`), 5000);
    const reacted = await deskEmoji.waitText("👍", 5000);
    ok("quick-react pill: context menu floats pill above menu and clicking slot reacts and closes",
      menuQrOk && menuQrClosed && reacted,
      `menuQrOk=${menuQrOk}, closed=${menuQrClosed}`);

    // 3. Desktop native #emoji-overlay: auto-focus search, flat search filter, restore
    //    sectioned grid, category tab jump, Alt-Arrow step, full-viewport #backdrop without
    //    span churn, Esc close. Clear mutations accumulated by Steps 1 & 2 first.
    await deskEmoji.eval(`window.__gridMutations.clear()`);
    await deskEmoji.key("e", "KeyE", 69, 1); // Alt-E
    await sleep(120);
    const openMutated = await deskEmoji.eval(`(() => { const n = window.__gridMutations.size; window.__gridMutations.clear(); return n; })()`);
    const openBd = await backdropState();
    const pickerOpenInfo = await deskEmoji.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      const s = document.getElementById('emoji-search');
      const secs = ov ? ov.querySelectorAll('.mr-ep-section').length : 0;
      const tabs = ov ? [...ov.querySelectorAll('.mr-ep-tab')].map((el) => el.textContent) : [];
      return {
        open: !!ov && !ov.hidden,
        sheet: !!ov && ov.classList.contains('mr-ep-sheet'),
        focusedSearch: document.activeElement === s,
        secs,
        hasAllTab: tabs.includes('All'),
        hasFlagsTab: tabs.includes('🏁'),
      };
    })()`);

    const gridMetrics = await deskEmoji.eval(`(() => {
      const g = ${GRID}; if (!g || !g.children.length) return null;
      const first = g.firstElementChild.firstElementChild.getBoundingClientRect();
      const last = g.lastElementChild.lastElementChild.getBoundingClientRect();
      return {
        left: first.left, top: first.top, right: last.right, bottom: last.bottom,
        width: last.right - first.left, height: last.bottom - first.top,
        cellW: first.width, cellH: first.height,
      };
    })()`);
    const rectCoversPoint = (rects, x, y) => rects.some((r) =>
      x >= r.left - 0.5 && x <= r.right + 0.5 && y >= r.top - 0.5 && y <= r.bottom + 0.5
    );
    const rectOverlapsBox = (rects, box) => !box || rects.some((r) =>
      r.right > box.left + 1.5 && r.left < box.right - 1.5 && r.bottom > box.top + 1.5 && r.top < box.bottom - 1.5
    );
    const stripsCoverOutsideExact = (rects, box) => {
      if (!box || !gridMetrics) return false;
      for (let i = 0; i < rects.length; i++) {
        for (let j = i + 1; j < rects.length; j++) {
          const a = rects[i], b = rects[j];
          if (a.right > b.left + 1.5 && a.left < b.right - 1.5 && a.bottom > b.top + 1.5 && a.top < b.bottom - 1.5) {
            return false;
          }
        }
      }
      const stripArea = rects.reduce((s, r) => s + r.width * r.height, 0);
      const boxArea = (box.right - box.left) * (box.bottom - box.top);
      const expected = gridMetrics.width * gridMetrics.height - boxArea;
      const tol = 2 * (gridMetrics.width + gridMetrics.height);
      if (Math.abs(stripArea - expected) > tol) return false;
      const cx = (box.left + box.right) / 2;
      const cy = (box.top + box.bottom) / 2;
      const { cellW, cellH } = gridMetrics;
      const outside = [
        [cx, box.top - cellH / 2],
        [cx, box.bottom + cellH / 2],
        [box.left - cellW / 2, cy],
        [box.right + cellW / 2, cy],
      ].filter(([x, y]) =>
        x >= gridMetrics.left && x <= gridMetrics.right && y >= gridMetrics.top && y <= gridMetrics.bottom
      );
      if (!outside.every(([x, y]) => rectCoversPoint(rects, x, y))) return false;
      const inside = [
        [box.left + cellW / 2, box.top + cellH / 2],
        [box.right - cellW / 2, box.bottom - cellH / 2],
      ];
      return inside.every(([x, y]) => !rectCoversPoint(rects, x, y));
    };

    // Observe #emoji-overlay mutations over 600 ms while open and idle (must be 0).
    await sleep(80);
    const steadyEpMut = await deskEmoji.eval(`new Promise((resolve) => {
      const ov = document.getElementById('emoji-overlay');
      let count = 0;
      const obs = new MutationObserver((list) => { count += list.length; });
      obs.observe(ov, { childList: true, attributes: true, characterData: true, subtree: true });
      setTimeout(() => { obs.disconnect(); resolve(count); }, 600);
    })`);
    ok("S3 emoji-overlay: steady-state idle picker performs zero DOM mutations",
      steadyEpMut === 0,
      `mutations=${steadyEpMut}`);

    // Observe #backdrop while searching inside #emoji-search.
    await deskEmoji.eval(`(() => {
      window.__backdropMutations = 0;
      window.__backdropObserver = new MutationObserver((list) => { window.__backdropMutations += list.length; });
      window.__backdropObserver.observe(document.getElementById('backdrop'), { childList: true, attributes: true, subtree: true });
      return true;
    })()`);
    // Type 'r', 'a' into the auto-focused #emoji-search, Shift+click a visible tile
    // (real mousePressed/mouseReleased with Shift modifier so mousedown focus guard runs),
    // then type 't' and verify #emoji-search retained focus and updated query to 'rat'.
    await deskEmoji.key("r", "KeyR", 82, 0, "r");
    await deskEmoji.key("a", "KeyA", 65, 0, "a");
    await sleep(120);
    const shiftTarget = await deskEmoji.eval(`(() => {
      const cells = [...document.querySelectorAll('#emoji-overlay .mr-ep-cell')];
      const cell = cells.find((el) => el.textContent === '🐀') ?? cells[0];
      if (!cell) return null;
      const r = cell.getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height / 2, picked: cell.textContent || '' };
    })()`);
    if (shiftTarget) {
      await deskEmoji.cmd("Input.dispatchMouseEvent", {
        type: "mousePressed",
        x: shiftTarget.x,
        y: shiftTarget.y,
        button: "left",
        buttons: 1,
        clickCount: 1,
        modifiers: 8,
      });
      await deskEmoji.cmd("Input.dispatchMouseEvent", {
        type: "mouseReleased",
        x: shiftTarget.x,
        y: shiftTarget.y,
        button: "left",
        buttons: 0,
        clickCount: 1,
        modifiers: 8,
      });
    }
    await sleep(100);
    await deskEmoji.key("t", "KeyT", 84, 0, "t");
    await sleep(120);
    const shiftPick = shiftTarget ? { clicked: true, picked: shiftTarget.picked } : { clicked: false, picked: "" };
    const afterShiftFocus = await deskEmoji.eval(`({
      activeId: document.activeElement?.id ?? '',
      searchVal: document.getElementById('emoji-search')?.value ?? '',
    })`);
    const searchInfo = await deskEmoji.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      const secs = ov ? ov.querySelectorAll('.mr-ep-section').length : -1;
      const glyphs = ov ? [...ov.querySelectorAll('.mr-ep-cell')].map((el) => el.textContent || '') : [];
      return { secs, hasRat: glyphs.includes('🐀'), count: glyphs.length, firstGlyph: glyphs[0] ?? '' };
    })()`);
    const stillOpenAfterShift = await deskEmoji.eval(`!document.getElementById('emoji-overlay').hidden`);
    ok("S3 emoji-overlay: Shift+click keeps #emoji-search focused so typing continues filtering",
      afterShiftFocus.activeId === "emoji-search" && afterShiftFocus.searchVal === "rat"
      && stillOpenAfterShift && searchInfo.secs === 0 && searchInfo.count > 0,
      JSON.stringify({ afterShiftFocus, stillOpenAfterShift, searchInfo }));
    // Click Flags tab while searching -> clears query, restores sectioned grid, and performs
    // the deferred scroll jump straight to Flags.
    await deskEmoji.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      const flagsTab = [...ov.querySelectorAll('.mr-ep-tab')].find((el) => el.textContent === '🏁');
      if (flagsTab) flagsTab.click();
      return !!flagsTab;
    })()`);
    await sleep(120);
    const clearedInfo = await deskEmoji.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      const flagsTab = [...ov.querySelectorAll('.mr-ep-tab')].find((el) => el.textContent === '🏁');
      return {
        secs: ov.querySelectorAll('.mr-ep-section').length,
        flagsActive: !!flagsTab && flagsTab.classList.contains('active'),
        scrollTop: document.getElementById('emoji-scroll')?.scrollTop ?? 0,
        searchVal: document.getElementById('emoji-search')?.value ?? null,
      };
    })()`);
    // Alt-ArrowLeft steps back one category tab from Flags.
    await deskEmoji.key("ArrowLeft", "ArrowLeft", 37, 1);
    await sleep(80);
    const altLeftTab = await deskEmoji.eval(`document.querySelector('#emoji-overlay .mr-ep-tab.active')?.textContent ?? ''`);
    const steadyBdMut = await deskEmoji.eval(`(() => { window.__backdropObserver.disconnect(); return window.__backdropMutations; })()`);
    await deskEmoji.eval(`window.__gridMutations.clear()`);
    await deskEmoji.key("Escape", "Escape", 27);
    await sleep(120);
    const closeMutated = await deskEmoji.eval(`(() => { window.__gridObserver.disconnect(); return window.__gridMutations.size; })()`);
    const closedBd = await backdropState();
    const afterCloseHidden = await deskEmoji.eval(`document.getElementById('emoji-overlay').hidden === true`);
    // Verify the picked glyph landed inside the "3 Message" composer box itself (not merely
    // matching pre-existing timeline text).
    const draftHasPicked = shiftPick.picked ? await deskEmoji.eval(`(() => {
      const g = ${GRID}; if (!g) return false;
      const rows = [...g.children].map((r) => [...r.children].map((c) => c.textContent || '').join(''));
      const start = rows.findIndex((r) => r.includes('3 Message'));
      if (start < 0) return false;
      const end = rows.findIndex((r, i) => i > start && r.includes('╰'));
      const body = rows.slice(start + 1, end > start ? end : rows.length).join('');
      return body.includes(${JSON.stringify(shiftPick.picked)});
    })()`) : false;

    ok("S3 emoji-overlay: desktop popover auto-focuses search, filters flat results, Shift+click stays open, tab jump clears search & scrolls, Alt-Arrow steps tab, and #backdrop stays quiet",
      idleBd?.hidden === true && idleBd?.display === "none"
      && pickerOpenInfo.open && !pickerOpenInfo.sheet && pickerOpenInfo.focusedSearch
      && pickerOpenInfo.secs >= 9 && !pickerOpenInfo.hasAllTab && pickerOpenInfo.hasFlagsTab
      && openBd && !openBd.hidden && openBd.rects.length >= 1 && Math.abs(openBd.opacity - 0.5) < 0.02
      && searchInfo.secs === 0 && searchInfo.count > 0
      && shiftPick.clicked && shiftPick.picked.length > 0 && stillOpenAfterShift && draftHasPicked
      && clearedInfo.secs >= 9 && clearedInfo.flagsActive && clearedInfo.scrollTop > 0
      && altLeftTab.length > 0 && altLeftTab !== "🏁"
      && totalSpans > 8000 && openMutated < 2000 && closeMutated < 2000
      && steadyBdMut === 0 && afterCloseHidden && closedBd?.hidden === true && closedBd?.display === "none",
      JSON.stringify({ pickerOpenInfo, searchInfo, shiftPick, stillOpenAfterShift, draftHasPicked, clearedInfo, altLeftTab, openMutated, closeMutated, steadyBdMut }));

    // Focused tile arrow navigation: tiles carry tabindex="-1" (not Tab stops), and when
    // a tile is focused (e.g. by a screen reader), ArrowRight steps from THAT tile and
    // carries focus + .selected along so Enter picks the highlighted tile, not the old one.
    const draftBodyNow = () => deskEmoji.eval(`(() => {
      const g = ${GRID}; if (!g) return '';
      const rows = [...g.children].map((r) => [...r.children].map((c) => c.textContent || '').join(''));
      const start = rows.findIndex((r) => r.includes('3 Message'));
      if (start < 0) return '';
      const end = rows.findIndex((r, i) => i > start && r.includes('╰'));
      return rows.slice(start + 1, end > start ? end : rows.length).join('');
    })()`);
    const beforeTileDraft = await draftBodyNow();
    await deskEmoji.key("e", "KeyE", 69, 1); // Alt-E
    await sleep(120);
    const tileSetup = await deskEmoji.eval(`((existing) => {
      const cells = [...document.querySelectorAll('#emoji-overlay .mr-ep-cell')];
      const allTabNeg = cells.length > 0 && cells.every((el) => el.getAttribute('tabindex') === '-1');
      const grids = [...document.querySelectorAll('#emoji-overlay .mr-ep-grid')];
      let orig = null;
      let next = null;
      let origIdx = -1;
      for (const grid of grids) {
        const gridCells = [...grid.querySelectorAll('.mr-ep-cell')];
        for (let i = 2; i + 1 < gridCells.length; i++) {
          const a = gridCells[i].textContent || '';
          const b = gridCells[i + 1].textContent || '';
          if (a && b && a !== b && !existing.includes(a) && !existing.includes(b)) {
            orig = gridCells[i];
            next = gridCells[i + 1];
            origIdx = i;
            break;
          }
        }
        if (orig) break;
      }
      if (!orig || !next) return { allTabNeg, ok: false, count: cells.length };
      orig.focus();
      return {
        allTabNeg,
        ok: document.activeElement === orig,
        origIdx,
        origGlyph: orig.textContent || '',
        nextGlyph: next.textContent || '',
        origDataIdx: orig.getAttribute('data-emoji-idx'),
        nextDataIdx: next.getAttribute('data-emoji-idx'),
      };
    })(${JSON.stringify(beforeTileDraft)})`);
    if (tileSetup.ok) {
      await deskEmoji.key("ArrowRight", "ArrowRight", 39);
      await sleep(80);
    }
    const afterArrow = tileSetup.ok ? await deskEmoji.eval(`(() => {
      const active = document.activeElement;
      const orig = document.querySelector('#emoji-overlay [data-emoji-idx="${tileSetup.origDataIdx}"]');
      const next = document.querySelector('#emoji-overlay [data-emoji-idx="${tileSetup.nextDataIdx}"]');
      return {
        activeDataIdx: active?.getAttribute?.('data-emoji-idx') ?? null,
        nextSelected: !!next && next.classList.contains('selected'),
        origSelected: !!orig && orig.classList.contains('selected'),
      };
    })()`) : { activeDataIdx: null, nextSelected: false, origSelected: false };
    if (tileSetup.ok) {
      await deskEmoji.key("Enter", "Enter", 13, 0, "\r");
      await sleep(120);
    }
    const tileClosed = await emojiCloses(deskEmoji);
    const afterTileDraft = await draftBodyNow();
    ok("S3 emoji-overlay: tiles use tabindex=-1 and ArrowRight moves focus + selection so Enter picks the highlighted tile",
      tileSetup.allTabNeg && tileSetup.ok
      && afterArrow.activeDataIdx === tileSetup.nextDataIdx
      && afterArrow.nextSelected && !afterArrow.origSelected
      && tileClosed
      && afterTileDraft.includes(tileSetup.nextGlyph)
      && !afterTileDraft.includes(tileSetup.origGlyph),
      JSON.stringify({ tileSetup, afterArrow, tileClosed, afterTileDraft }));

    // Centered Command Palette shows 4 #backdrop strips covering everything outside it;
    // pointer events pass through #backdrop to #term spans and clicking a dimmed cell closes it;
    // F3 light theme tints #backdrop with rat-light --mr-bg.
    await deskEmoji.key("p", "KeyP", 80, 2); // Ctrl-P
    const palOpen = await deskEmoji.waitText("Command palette", 5000);
    await sleep(100);
    const palBd = await backdropState();
    const palBox = await findPopupBox("Command palette");
    const palCutoutClean = !!palBox && palBd && !palBd.hidden && palBd.rects.length === 4
      && !rectOverlapsBox(palBd.rects, palBox)
      && stripsCoverOutsideExact(palBd.rects, palBox);
    // Probe a dimmed cell left of the palette: covered by #backdrop, elementFromPoint hits a #term SPAN,
    // and clicking it closes the palette and hides #backdrop.
    const dimX = palBox ? palBox.left - 3 * gridMetrics.cellW : 40;
    const dimY = palBox ? palBox.top + gridMetrics.cellH : 40;
    const dimCovered = !!palBd && rectCoversPoint(palBd.rects, dimX, dimY);
    const dimHitSpan = await deskEmoji.eval(`(() => {
      const el = document.elementFromPoint(${dimX}, ${dimY});
      const term = document.getElementById('term');
      return !!el && el.tagName === 'SPAN' && !!term && term.contains(el);
    })()`);
    await deskEmoji.click(dimX, dimY);
    const palClosedByBackdropClick = await deskEmoji.waitGone("Command palette", 5000);
    let palClosedBd = null;
    await until(async () => {
      palClosedBd = await backdropState();
      return palClosedBd?.hidden === true;
    }, 5000);

    await deskEmoji.key("F3", "F3", 114);
    const lightOn = await deskEmoji.waitText("rat-light", 5000);
    await deskEmoji.key("e", "KeyE", 69, 1);
    await sleep(120);
    const lightBd = await backdropState();
    await deskEmoji.key("Escape", "Escape", 27);
    await sleep(100);
    const lightTintOk = lightOn && lightBd && !lightBd.hidden && lightBd.rects.length >= 1
      && lightBd.rects.every((r) => r.bg === "rgb(244, 241, 234)");

    ok("S3 backdrop overlay: centered palette uses 4 exact cutout strips, clicks pass through #backdrop to close palette, and rat-light theme tints #backdrop with light --mr-bg",
      palOpen && palCutoutClean && dimCovered && dimHitSpan && palClosedByBackdropClick
      && palClosedBd?.hidden === true && lightTintOk,
      `palOpen=${palOpen}, palRects=${palBd?.rects?.length}, palClean=${palCutoutClean}, dimCovered=${dimCovered}, dimHitSpan=${dimHitSpan}, closedByClick=${palClosedByBackdropClick}, lightOn=${lightOn}, lightBg=${lightBd?.rects?.[0]?.bg}`);
  } finally {
    await deskEmoji.close();
  }
}

// Big emoji: a message of one to five emoji and nothing else is drawn by the page over
// blank cells, one span each; under a popup it is gone, and back when that closes.
export async function bigEmoji() {
  const jumboPage = await Page.open("demo-jumbo", demoUrl, 1100, 700);
  try {
    await jumboPage.waitText("Rooms");
    const say = async (text) => {
      await jumboPage.eval(`(() => {
        const dt = new DataTransfer();
        dt.setData("text/plain", ${JSON.stringify(text)});
        document.dispatchEvent(new ClipboardEvent("paste", { clipboardData: dt, bubbles: true, cancelable: true }));
        return true;
      })()`);
      await sleep(100);
      await jumboPage.key("Enter", "Enter", 13);
      await sleep(150);
    };
    // Each one on the page: its text, its cells, and how far it is from them (in pixels).
    const jumbo = () => jumboPage.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      return [...document.querySelectorAll('#avatars .mr-jumbo')].filter((el) => !el.hidden).map((el) => {
        const v = (name) => Number(el.style.getPropertyValue(name));
        const [x, y, w, h, skip, total] = ['x', 'y', 'w', 'h', 'skip', 'total-h'].map((n) => v('--mr-av-' + n));
        const first = g.children[y].children[x].getBoundingClientRect();
        const last = g.children[y + h - 1].children[x + w - 1].getBoundingClientRect();
        const box = el.getBoundingClientRect();
        const row = box.height / total;
        const under = [];
        for (let r = y; r < y + h; r++) {
          for (let c = x; c < x + w; c++) under.push(g.children[r].children[c].textContent);
        }
        const cs = getComputedStyle(el);
        const hit = document.elementFromPoint((first.left + last.right) / 2, (first.top + last.bottom) / 2);
        return {
          text: el.textContent, w, h, skip, total,
          off: Math.max(Math.abs(box.left - first.left), Math.abs(box.right - last.right),
            Math.abs(box.top + skip * row - first.top), Math.abs(box.top + (skip + h) * row - last.bottom)),
          blank: under.every((t) => t.trim() === ''),
          fits: el.scrollWidth <= el.clientWidth + 1 && parseFloat(cs.fontSize) > 1.5 * row,
          through: !!hit && document.getElementById('term').contains(hit),
          clipped: cs.clipPath !== 'none',
        };
      });
    })()`);
    const good = (list) => Array.isArray(list)
      && list.every((e) => e.off < 1.5 && e.blank && e.fits && e.through && e.clipped);

    await say("🎉 is no big one");
    const none = await jumbo();
    await say("🎉");
    await say("🦄👍🏽❤️");
    const three = await jumbo();
    ok("big emoji: a message of emoji only is drawn over its blank cells (three rows, or two), clicks go through",
      none?.length === 0 && good(three) && three.length === 4
      && three.map((e) => e.text).join(" ") === "🎉 🦄 👍🏽 ❤️"
      && three.map((e) => e.total).join() === "3,2,2,2",
      `none=${none?.length}, ${JSON.stringify(three)}`);
    await jumboPage.screenshot("3-jumbo.png");

    await jumboPage.key("F2", "F2", 113);
    const settingsOpen = await jumboPage.waitText("Big emoji", 5000) || await jumboPage.waitText("Appearance", 5000);
    await sleep(100);
    const covered = await jumbo();
    await jumboPage.key("Escape", "Escape", 27);
    await jumboPage.waitGone("Appearance", 5000);
    await sleep(100);
    const back = await jumbo();
    ok("big emoji: none lies over a popup, and all are back when it closes",
      settingsOpen && good(covered) && covered.length < 4 && good(back) && back.length === 4,
      `covered=${covered?.length}, back=${back?.length}`);

    // A menu is cut out of the layer they are in: they stay big beside it and under its edge.
    const spot = back?.[1];
    if (spot) {
      const at = await jumboPage.eval(`(() => {
        const r = [...document.querySelectorAll('#avatars .mr-jumbo')].filter((el) => !el.hidden)[1].getBoundingClientRect();
        return [r.left + r.width / 2, r.top + r.height / 2];
      })()`);
      await jumboPage.cmd("Input.dispatchMouseEvent", { type: "mousePressed", x: at[0], y: at[1], button: "right", clickCount: 1 });
      await jumboPage.cmd("Input.dispatchMouseEvent", { type: "mouseReleased", x: at[0], y: at[1], button: "right", clickCount: 1 });
    }
    const menuOpen = await jumboPage.waitText("Copy text", 5000);
    await sleep(100);
    const beside = await jumbo();
    const clip = await jumboPage.eval(`getComputedStyle(document.getElementById('avatars')).clipPath`);
    await jumboPage.screenshot("3-jumbo-menu.png");
    await jumboPage.key("Escape", "Escape", 27);
    await jumboPage.waitGone("Copy text", 5000);
    ok("big emoji: those beside a menu, and one that it covers in part, stay big, and the menu is cut out of their layer",
      menuOpen && Array.isArray(beside) && beside.length >= 2 && beside.every((e) => e.off < 1.5 && e.fits)
      && beside.some((e) => !e.blank) && String(clip).startsWith("path("),
      `before=${back?.length}, beside=${JSON.stringify(beside)}, clip=${String(clip).slice(0, 60)}`);

    // Scrolled in steps of three rows: cut at the timeline's edges, never over anything else.
    for (let i = 0; i < 8; i++) await say(i % 2 ? "🎉" : "🦄🦄🦄");
    let cut = 0;
    let aligned = true;
    for (let i = 0; i < 12; i++) {
      await jumboPage.cmd("Input.dispatchMouseEvent", { type: "mouseWheel", x: 700, y: 300, deltaX: 0, deltaY: -60 });
      await sleep(80);
      const now = await jumbo();
      aligned = aligned && good(now);
      cut += (now ?? []).filter((e) => e.h < e.total).length;
    }
    ok("big emoji: scrolled, each stays on its cells and is cut at the timeline's edges",
      aligned && cut > 0, `aligned=${aligned}, cut=${cut}`);
  } finally {
    await jumboPage.close();
  }
}

// Phone bottom-sheet #emoji-overlay: opens with #emoji-search UNFOCUSED (soft keyboard
// closed!), tapping an emoji in Compose mode inserts AND keeps sheet open for multi-insert,
// Done button closes cleanly.
export async function emojiSheet() {
  const phoneEmoji = await Page.open("phone-emoji-sheet", null, 390, 844);
  try {
    await phoneEmoji.cmd("Emulation.setDeviceMetricsOverride", {
      width: 390, height: 844, deviceScaleFactor: 2, mobile: true,
    });
    await phoneEmoji.cmd("Emulation.setTouchEmulationEnabled", {
      enabled: true, configuration: "mobile", maxTouchPoints: 2,
    });
    await phoneEmoji.navigate(demoUrl);
    await phoneEmoji.waitText("Rooms");
    await sleep(150);
    await phoneEmoji.key("e", "KeyE", 69, 1);
    await sleep(150);
    const openState = await phoneEmoji.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      const s = document.getElementById('emoji-search');
      const cell = ov?.querySelector('.mr-ep-cell');
      const secHead = ov?.querySelector('.mr-ep-sec-head');
      const tabs = document.getElementById('emoji-tabs');
      const tabBtns = tabs ? [...tabs.querySelectorAll('.mr-ep-tab')] : [];
      const lastTab = tabBtns.at(-1);
      const tabsRect = tabs?.getBoundingClientRect();
      const lastTabRect = lastTab?.getBoundingClientRect();
      return {
        open: !!ov && !ov.hidden,
        sheet: !!ov && ov.classList.contains('mr-ep-sheet'),
        searchFocused: document.activeElement === s,
        cellUserSelect: cell ? getComputedStyle(cell).userSelect : null,
        secHeadUserSelect: secHead ? getComputedStyle(secHead).userSelect : null,
        searchUserSelect: s ? getComputedStyle(s).userSelect : null,
        tabsCount: tabBtns.length,
        tabsScrollW: tabs ? tabs.scrollWidth : -1,
        tabsClientW: tabs ? tabs.clientWidth : -1,
        lastTabFits: !!tabsRect && !!lastTabRect && lastTabRect.right <= tabsRect.right + 0.5,
      };
    })()`);
    // Resize open bottom sheet to landscape (844x390, mobile: true) and verify responsive
    // column count, compact cell size, and >= 2 visible rows in #emoji-scroll.
    await phoneEmoji.cmd("Emulation.setDeviceMetricsOverride", {
      width: 844, height: 390, deviceScaleFactor: 2, mobile: true,
    });
    await sleep(150);
    const landscapeState = await phoneEmoji.eval(`(() => {
      const grid = document.querySelector('#emoji-overlay .mr-ep-grid');
      const sc = document.getElementById('emoji-scroll');
      const cells = grid ? [...grid.querySelectorAll('.mr-ep-cell')] : [];
      if (!grid || !sc || cells.length === 0) return { cols: 0, cellW: 0, cellH: 0, scrollH: 0 };
      const firstRect = cells[0].getBoundingClientRect();
      const cols = cells.filter((c) => Math.abs(c.getBoundingClientRect().top - firstRect.top) < 2).length;
      return {
        cols,
        cellW: firstRect.width,
        cellH: firstRect.height,
        scrollH: sc.clientHeight,
      };
    })()`);
    await phoneEmoji.eval(`(() => {
      const btn = document.querySelector('#emoji-overlay .mr-ep-cell');
      if (btn) btn.click();
      return !!btn;
    })()`);
    await sleep(120);
    const stayedOpen = await phoneEmoji.eval(`!document.getElementById('emoji-overlay').hidden`);
    // Scroll down via a later category tab, close, reopen, and verify scrollTop resets to 0
    // with the first tab active, and verify hover rules are gated by (hover: hover).
    const scrolledTab = await phoneEmoji.eval(`(() => {
      const tabs = [...document.querySelectorAll('#emoji-tabs .mr-ep-tab')];
      const target = tabs.find((b) => (b.getAttribute('aria-label') || '').includes('Animals')) || tabs[3];
      if (!target) return { clicked: false, scrollTop: 0 };
      target.click();
      return { clicked: true, label: target.getAttribute('aria-label') || '', scrollTop: 0 };
    })()`);
    await sleep(150);
    scrolledTab.scrollTop = await phoneEmoji.eval(`document.getElementById('emoji-scroll')?.scrollTop ?? -1`);
    await phoneEmoji.eval(`document.getElementById('emoji-close')?.click()`);
    const closedByDone = await emojiCloses(phoneEmoji);
    await phoneEmoji.key("e", "KeyE", 69, 1);
    await sleep(150);
    const reopenState = await phoneEmoji.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      const sc = document.getElementById('emoji-scroll');
      const tabs = [...document.querySelectorAll('#emoji-tabs .mr-ep-tab')];
      const first = tabs[0];
      const hoverAudit = { tabInHover: 0, tabOutside: 0, cellInHover: 0, cellOutside: 0 };
      const walk = (rules, inHover) => {
        for (const r of rules) {
          if (r.type === CSSRule.MEDIA_RULE) {
            const cond = r.conditionText || r.media?.mediaText || '';
            walk(r.cssRules, inHover || /\\(\\s*hover\\s*:\\s*hover\\s*\\)/.test(cond));
          } else if (r.type === CSSRule.STYLE_RULE) {
            const sel = r.selectorText || '';
            if (sel.includes('.mr-ep-tab:hover')) {
              if (inHover) hoverAudit.tabInHover++;
              else hoverAudit.tabOutside++;
            }
            if (sel.includes('.mr-ep-cell:hover')) {
              if (inHover) hoverAudit.cellInHover++;
              else hoverAudit.cellOutside++;
            }
          }
        }
      };
      for (const sheet of document.styleSheets) {
        try { walk(sheet.cssRules, false); } catch {}
      }
      return {
        open: !!ov && !ov.hidden,
        scrollTop: sc ? sc.scrollTop : -1,
        firstActive: !!first && first.classList.contains('active') && first.getAttribute('aria-selected') === 'true',
        hoverAudit,
      };
    })()`);
    await phoneEmoji.eval(`document.getElementById('emoji-close')?.click()`);
    const closedAgain = await emojiCloses(phoneEmoji);
    ok("phone emoji sheet: opens unfocused (.mr-ep-sheet), portrait tabs fit, disables grid selection, scales in landscape, compose tap stays open, Done closes, reopen resets scrollTop, touch hover gated",
      openState.open && openState.sheet && !openState.searchFocused
        && openState.cellUserSelect === "none"
        && openState.secHeadUserSelect === "none"
        && openState.searchUserSelect === "text"
        && openState.tabsCount > 0
        && openState.tabsScrollW <= openState.tabsClientW + 1
        && openState.lastTabFits
        && landscapeState.cols >= 10
        && landscapeState.cellW > 0 && landscapeState.cellW <= 64
        && landscapeState.cellH > 0 && landscapeState.cellH <= 64
        && landscapeState.scrollH >= landscapeState.cellH * 1.9
        && stayedOpen && closedByDone
        && scrolledTab.clicked && scrolledTab.scrollTop > 0
        && reopenState.open && reopenState.scrollTop === 0 && reopenState.firstActive
        && reopenState.hoverAudit.tabInHover > 0 && reopenState.hoverAudit.tabOutside === 0
        && reopenState.hoverAudit.cellInHover > 0 && reopenState.hoverAudit.cellOutside === 0
        && closedAgain,
      JSON.stringify({ openState, landscapeState, stayedOpen, scrolledTab, closedByDone, reopenState, closedAgain }));
  } finally {
    await phoneEmoji.close();
  }
}
