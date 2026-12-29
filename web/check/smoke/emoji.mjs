// The emoji window on a phone, and the emoji that are pictures from a room's own pack.

import { noted, ok, sessionUrl, sleep } from "./driver/run.mjs";
import { expectedFailures } from "./driver/network.mjs";
import { demoUrl, GRID, Page } from "./driver/page.mjs";
import { afterLogin, isSyncedScreen } from "./driver/login.mjs";

// --- 2a'. The emoji window of a phone answers a tap: the outline, the flash and the line with
// the message (demo) ---

export async function emojiTap() {
  // What the window shows, and where.
  const look = (page) => page.eval(`(() => {
    const el = (id) => document.getElementById(id);
    const box = (node) => { const r = node?.getBoundingClientRect() ?? new DOMRect();
      return { left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height }; };
    const line = el('emoji-draft');
    const marked = [...document.querySelectorAll('#emoji-scroll .mr-ep-cell.selected')];
    return {
      open: !el('emoji-overlay').hidden,
      sheet: el('emoji-overlay').classList.contains('mr-ep-sheet'),
      line: line && getComputedStyle(line).display !== 'none' ? box(line) : null,
      caret: box(line?.querySelector('.mr-ep-draft-caret')),
      dir: line ? getComputedStyle(line).direction : '',
      sides: [box(el('emoji-draft-before')), box(el('emoji-draft-after'))],
      before: el('emoji-draft-before')?.textContent ?? '',
      after: el('emoji-draft-after')?.textContent ?? '',
      hint: line ? getComputedStyle(line, '::after').content : '',
      said: el('emoji-said')?.textContent ?? '',
      marked: marked.map((cell) => Number(cell.getAttribute('data-emoji-idx'))),
      panel: box(el('emoji-panel')),
      search: box(el('emoji-search')),
      done: box(el('emoji-close')),
      scrollTop: el('emoji-scroll').scrollTop,
      gridHeight: el('emoji-scroll').clientHeight,
      footer: getComputedStyle(el('emoji-footer')).display !== 'none' ? el('emoji-footer').textContent : null,
      flashes: window.__flashes ?? [],
    };
  })()`);
  const lookUntil = async (page, good, ms = 4000) => {
    const end = Date.now() + ms;
    let now = await look(page);
    while (!good(now) && Date.now() < end) {
      await sleep(25);
      now = await look(page);
    }
    return now;
  };
  // The n-th tile in sight of a group (its title), or of the search's results.
  const tile = (page, group, n) => page.eval(`(() => {
    const scroll = document.getElementById('emoji-scroll');
    const all = [...scroll.querySelectorAll('.mr-ep-section')];
    const from = ${JSON.stringify(group)} === null ? scroll
      : all.find((sec) => sec.querySelector('.mr-ep-sec-head')?.textContent?.toUpperCase().includes(${JSON.stringify((group ?? "").toUpperCase())}));
    if (!from) return null;
    const cells = [...from.querySelectorAll('.mr-ep-cell')].filter((cell) => {
      const r = cell.getBoundingClientRect();
      return document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2)?.closest('.mr-ep-cell') === cell;
    });
    const cell = cells[${n}];
    if (!cell) return null;
    const r = cell.getBoundingClientRect();
    return { x: r.left + r.width / 2, y: r.top + r.height / 2, index: Number(cell.getAttribute('data-emoji-idx')),
      glyph: cell.textContent, name: cell.getAttribute('aria-label') };
  })()`);
  // Where the tiles are laid out (the flash's own movement is none of that) and how far it is scrolled.
  const places = (page) => page.eval(`document.getElementById('emoji-scroll').scrollTop + ':' +
    [...document.querySelectorAll('#emoji-scroll .mr-ep-cell')].slice(0, 80)
      .map((cell) => cell.textContent + cell.offsetLeft + ',' + cell.offsetTop).join(' ')`);
  const boxText = (page) => page.eval(`(() => {
    const g = ${GRID}; if (!g) return '';
    const rows = [...g.children].map((r) => [...r.children].map((c) => c.textContent || '').join(''));
    const start = rows.findIndex((r) => /Message|Thread reply/.test(r) && r.includes('╭'));
    const end = rows.findIndex((r, i) => i > start && r.includes('╰'));
    return start < 0 ? '' : rows.slice(start + 1, end > start ? end : rows.length).join('').replace(/[│\\s]/g, '');
  })()`);
  // The fonts that drew the text of an element, each with its number of glyphs.
  const fontsOf = async (page, selector) => {
    await page.cmd("DOM.enable");
    await page.cmd("CSS.enable");
    const { root } = await page.cmd("DOM.getDocument", { depth: 0 });
    const { nodeId } = await page.cmd("DOM.querySelector", { nodeId: root.nodeId, selector });
    if (!nodeId) return [];
    const { fonts } = await page.cmd("CSS.getPlatformFontsForNode", { nodeId });
    return fonts.map((font) => [font.familyName, font.glyphCount]);
  };
  const metrics = (page, width, height) => page.cmd("Emulation.setDeviceMetricsOverride", {
    width, height, deviceScaleFactor: 2, mobile: true,
  });
  const openPhone = async (name, width, height, scheme = "dark") => {
    const page = await Page.open(name, null, width, height, scheme);
    await metrics(page, width, height);
    await page.cmd("Emulation.setTouchEmulationEnabled", { enabled: true, configuration: "mobile", maxTouchPoints: 2 });
    await page.navigate(demoUrl);
    await page.waitText("Rooms");
    await page.eval(`(() => { window.__flashes = [];
      document.getElementById('emoji-scroll').addEventListener('animationstart', (e) => window.__flashes.push(e.animationName)); })()`);
    return page;
  };
  const openWindow = async (page) => {
    await page.key("e", "KeyE", 69, 1);
    return lookUntil(page, (now) => now.open && now.marked.length === 1);
  };
  const closeWindow = async (page) => {
    const { done } = await look(page);
    await page.tap(done.left + done.width / 2, done.top + done.height / 2);
    return lookUntil(page, (now) => !now.open);
  };

  const phone = await openPhone("emoji-tap", 390, 844);
  try {
    const empty = await openWindow(phone);
    await phone.screenshot("emoji-tap-390-dark-0.png");
    ok("emoji tap: the sheet has a line for the message from the start, empty with a hint",
      empty.sheet && empty.line?.height >= 28 && empty.before === "" && empty.after === "" &&
        empty.hint.includes("Your message appears here") && empty.said === "",
      JSON.stringify({ sheet: empty.sheet, line: empty.line, hint: empty.hint }));

    const before = await places(phone);
    const first = await tile(phone, "Smileys", 9);
    await phone.tap(first.x, first.y);
    const one = await lookUntil(phone, (now) => now.before !== "");
    ok("emoji tap: the outline goes to the emoji that was tapped, and the line shows it in the message",
      one.marked.length === 1 && one.marked[0] === first.index && one.marked[0] !== empty.marked[0] &&
        one.before === first.glyph && one.hint === "none" && one.open,
      JSON.stringify({ tapped: first.index, was: empty.marked, marked: one.marked, same: one.before === first.glyph, hint: one.hint }));
    ok("emoji tap: nothing moves with the first emoji: the sheet, the line, the grid",
      JSON.stringify([one.panel, one.line, one.scrollTop, one.gridHeight]) ===
        JSON.stringify([empty.panel, empty.line, empty.scrollTop, empty.gridHeight]) && (await places(phone)) === before,
      JSON.stringify({ panel: one.panel, line: one.line, scrollTop: one.scrollTop }));
    const { flashes: lit } = await lookUntil(phone, (now) => now.flashes.length >= 2);
    ok("emoji tap: the emoji lights up and moves a little",
      lit.length === 2 && lit.some((n) => n.includes("lit")) && lit.some((n) => n.includes("pop")), lit.join(","));

    await phone.tap(first.x, first.y);
    const two = await lookUntil(phone, (now) => now.before.length > one.before.length && now.flashes.length === 4);
    ok("emoji tap: the same emoji once more lights up again and is told from the first",
      two.before === first.glyph.repeat(2) && two.marked[0] === first.index && two.flashes.length === 4 &&
        one.said === `${first.name} added` && two.said === `${first.name} added, 2 times`,
      JSON.stringify({ flashes: two.flashes.length, said: [one.said, two.said] }));

    // Another group, further down.
    await phone.eval(`[...document.querySelectorAll('#emoji-tabs .mr-ep-tab')]
      .find((tab) => tab.textContent === '🐾')?.click()`);
    const there = await lookUntil(phone, (now) => now.scrollTop > 0);
    const animal = await tile(phone, "Animals", 3);
    if (!animal) throw new Error(`no animal in sight at ${there.scrollTop}`);
    await phone.tap(animal.x, animal.y);
    const three = await lookUntil(phone, (now) => now.before.endsWith(animal.glyph));
    await phone.screenshot("emoji-tap-390-dark-1.png");
    const written = first.glyph.repeat(2) + animal.glyph;
    ok("emoji tap: in another group too, and the grid stays where it was scrolled to",
      three.before === written && three.marked.length === 1 && three.marked[0] === animal.index &&
        three.scrollTop === there.scrollTop && three.said === `${animal.name} added`,
      JSON.stringify({ tapped: animal.index, marked: three.marked, scrollTop: [there.scrollTop, three.scrollTop] }));

    const closed = await closeWindow(phone);
    await sleep(100);
    const inBox = await boxText(phone);
    ok("emoji tap: after Done the message box holds what the line showed, and the window nothing of it",
      !closed.open && inBox.startsWith(written) && closed.before === "" && closed.after === "" && closed.said === "",
      JSON.stringify({ open: closed.open, same: inBox.startsWith(written), left: closed.before.length + closed.after.length + closed.said.length }));

    // Now it stands among the recent ones as well: the outline goes to the one that was tapped,
    // and the recent row keeps its order under the finger.
    const again = await openWindow(phone);
    const row = await places(phone);
    const recent = await tile(phone, "Recent", 1);
    const twin = await phone.eval(`Number([...document.querySelectorAll('#emoji-scroll .mr-ep-cell')]
      .filter((cell) => cell.textContent === ${JSON.stringify(recent?.glyph ?? "")})[1]?.getAttribute('data-emoji-idx') ?? -1)`);
    await phone.tap(recent.x, recent.y);
    const onRecent = await lookUntil(phone, (now) => now.before.endsWith(recent.glyph) && now.before !== again.before);
    const rowAfter = await places(phone);
    ok("emoji tap: of an emoji that stands twice the tapped one has the outline, and the recent row stays as it is",
      again.before === written && twin > recent.index && onRecent.marked.length === 1 && onRecent.marked[0] === recent.index &&
        rowAfter === row,
      JSON.stringify({ kept: again.before === written, tapped: recent.index, twin, marked: onRecent.marked, row: rowAfter === row }));

    // Many: the line is cut at its start, and the place of the next one stays in sight.
    for (let i = 0; i < 24; i++) await phone.tap(recent.x, recent.y);
    const many = await lookUntil(phone, (now) => now.before.length >= onRecent.before.length + 24 * recent.glyph.length);
    const cut = await phone.eval(`document.getElementById('emoji-draft-before')?.getBoundingClientRect().left ?? 0`);
    await phone.screenshot("emoji-tap-390-dark-2.png");
    ok("emoji tap: a long message is cut at its start, with the place of the next emoji in sight",
      !!many.line && many.before === onRecent.before + recent.glyph.repeat(24) && cut < many.line.left &&
        many.line.height === empty.line?.height && many.caret.left > many.line.left && many.caret.right <= many.line.right,
      JSON.stringify({ taps: 24, start: Math.round(cut), line: many.line, caret: many.caret }));
    await closeWindow(phone);

    // The caret within the text: the next emoji goes in there.
    for (let i = 0; i < 2; i++) await phone.key("ArrowLeft", "ArrowLeft", 37);
    const within = await openWindow(phone);
    const next = await tile(phone, "Smileys", 3);
    await phone.tap(next.x, next.y);
    // (With the two animations of this tap, or they would count as the draw's below.)
    const put = await lookUntil(phone, (now) => now.before !== within.before && now.flashes.length >= within.flashes.length + 2);
    ok("emoji tap: with the caret within the text, the mark stands there and the emoji goes in before it",
      within.after === recent.glyph.repeat(2) && put.before === within.before + next.glyph && put.after === within.after &&
        put.caret.right <= (put.line?.right ?? 0) - 20,
      JSON.stringify({ after: within.after.length, grew: put.before.length - within.before.length, caret: put.caret, line: put.line }));

    // The page goes away with the window open: nothing of the message stays in it, and a draw
    // after that does not open it again.
    await phone.eval(`window.dispatchEvent(new PageTransitionEvent('pagehide'))`);
    const gone = await look(phone);
    await phone.eval("window.dispatchEvent(new Event('resize')); true");
    await sleep(300);
    const drawn = await look(phone);
    ok("emoji tap: when the page is left, the window closes with the message, and stays closed when the app draws again",
      put.open && put.before.length > 0 && gone.before === "" && gone.after === "" && gone.said === "" &&
        !gone.open && !drawn.open && drawn.before === "" && drawn.said === "" && drawn.flashes.length === put.flashes.length,
      JSON.stringify({ left: gone.before.length + gone.after.length + gone.said.length, open: [put.open, gone.open, drawn.open],
        said: drawn.said.length, flashes: [put.flashes.length, drawn.flashes.length] }));
    // Left for another page with the window open, and back with the browser's own button.
    await openWindow(phone);
    await phone.navigate("about:blank");
    await phone.eval("history.back(); true").catch(() => {});
    const back = await phone.waitText("Rooms", 30000);
    const shut = await look(phone);
    const anew = await openWindow(phone);
    ok("emoji tap: back from another page the app is there with the window closed, and it opens again",
      back && !shut.open && shut.before === "" && anew.open && anew.marked.length === 1 && anew.said === "",
      JSON.stringify({ back, open: [shut.open, anew.open], marked: anew.marked.length }));
  } finally {
    await phone.close();
  }

  // Digits, # and * stay the text's, and an emoji comes from the font of the tiles.
  const fonts = await openPhone("emoji-tap-fonts", 390, 844);
  try {
    await fonts.key("3", "Digit3", 51, 1);
    await fonts.type("a1234567890#*");
    const typed = await openWindow(fonts);
    const text = await fontsOf(fonts, "#emoji-draft-before");
    const wanted = await fonts.eval(`getComputedStyle(document.getElementById('emoji-draft') ?? document.body).fontVariantEmoji`);
    const at = await tile(fonts, "Smileys", 1);
    const onTile = await fontsOf(fonts, `#emoji-scroll [data-emoji-idx="${at.index}"]`);
    await fonts.tap(at.x, at.y);
    const tapped = await lookUntil(fonts, (now) => now.before !== typed.before);
    const both = await fontsOf(fonts, "#emoji-draft-before");
    const coloured = onTile.length === 1 && /emoji/i.test(onTile[0][0]);
    await fonts.screenshot("emoji-tap-fonts.png");
    ok("emoji tap: in the line digits, # and * are drawn by the text's font, and a smiley by the tiles' where that has colour",
      typed.before === "a1234567890#*" && wanted === "unicode" && text.length === 1 && text[0][1] === 13 && !/emoji/i.test(text[0][0]) &&
        tapped.before === typed.before + at.glyph && both.some(([name, count]) => name === text[0][0] && count >= 13) &&
        (!coloured || both.some(([name, count]) => name === onTile[0][0] && count === 1)),
      JSON.stringify({ wanted, text, tile: onTile, both }));
  } finally {
    await fonts.close();
  }

  // Text that runs from right to left: the line does, too, and holds on to its end.
  const hebrew = await openPhone("emoji-tap-rtl", 390, 844);
  try {
    await hebrew.key("3", "Digit3", 51, 1);
    await hebrew.type("שלום");
    const short = await openWindow(hebrew);
    await closeWindow(hebrew);
    await hebrew.type(" נביא את הגבינה ואת היין ואתם תביאו את הלחם אל האגם");
    const long = await openWindow(hebrew);
    const at = await tile(hebrew, "Smileys", 1);
    await hebrew.tap(at.x, at.y);
    const tapped = await lookUntil(hebrew, (now) => now.before !== long.before);
    await hebrew.screenshot("emoji-tap-rtl.png");
    await closeWindow(hebrew);
    // (Which of the two keys goes back in such a text is the browser's business.)
    for (let i = 0; i < 9; i++) await hebrew.key("ArrowLeft", "ArrowLeft", 37);
    let within = await openWindow(hebrew);
    if (within.after === "") {
      await closeWindow(hebrew);
      for (let i = 0; i < 9; i++) await hebrew.key("ArrowRight", "ArrowRight", 39);
      within = await openWindow(hebrew);
    }
    await hebrew.screenshot("emoji-tap-rtl-within.png");
    // The end of what stands before the mark is at its left side, right at the mark.
    const ends = (now) => now.dir === "rtl" && now.caret.left >= now.line.left && now.caret.right <= now.line.right &&
      Math.abs(now.sides[0].left - now.caret.right) <= 2;
    ok("emoji tap: a message in Hebrew starts at the right, and a long one is cut there, with its end and the mark in sight",
      !!short.line && ends(short) && short.line.right - short.sides[0].right <= 14 && short.sides[0].width > 0 &&
        ends(long) && long.sides[0].right > long.line.right && ends(tapped) && tapped.before === long.before + at.glyph &&
        tapped.caret.left < tapped.line.left + 20,
      JSON.stringify({ dir: long.dir, short: short.sides[0], long: long.sides[0], caret: tapped.caret, line: tapped.line }));
    ok("emoji tap: with the mark within it, the two sides of the text do not overlap",
      !!within.line && ends(within) && within.after !== "" && within.before + within.after === tapped.before && within.sides[1].width >= 40 &&
        within.sides[1].right <= within.caret.left + 2 && within.sides[1].left >= within.line.left - 0.5,
      JSON.stringify({ after: within.after.length, sides: within.sides, caret: within.caret, line: within.line }));
    // The fade is at the start of the text; a browser that cannot be asked which side that is
    // (:dir) gets none, not one over the mark.
    const fades = await hebrew.eval(`(() => {
      const found = [];
      const look = (rules, asked) => { for (const rule of rules) {
        if (rule.selectorText?.includes(".mr-ep-draft-side") && rule.style.maskImage) found.push(asked);
        else if (rule.cssRules) look(rule.cssRules, asked || (rule instanceof CSSSupportsRule && rule.conditionText.includes(":dir(rtl)")));
      } };
      for (const sheet of document.styleSheets) look(sheet.cssRules, false);
      return { found, now: getComputedStyle(document.querySelector(".mr-ep-draft-side")).maskImage };
    })()`);
    ok("emoji tap: the fade of the line is at the side the text starts from, and only where the browser can tell",
      fades.found.length === 2 && fades.found.every((asked) => asked) && fades.now.includes("to left"), JSON.stringify(fades));
  } finally {
    await hebrew.close();
  }

  // Less movement asked for: the colour alone. And a reaction has no line.
  const calm = await openPhone("emoji-tap-calm", 390, 844);
  try {
    await calm.cmd("Emulation.setEmulatedMedia", { features: [
      { name: "prefers-color-scheme", value: "dark" }, { name: "prefers-reduced-motion", value: "reduce" },
    ] });
    await openWindow(calm);
    const at = await tile(calm, "Smileys", 9);
    await calm.tap(at.x, at.y);
    const lit = await lookUntil(calm, (now) => now.flashes.length > 0);
    await sleep(60);
    const flashes = (await look(calm)).flashes;
    ok("emoji tap: with less motion asked for, the emoji lights up and does not move",
      lit.marked[0] === at.index && flashes.length === 1 && flashes[0].includes("lit"), flashes.join(","));
    await closeWindow(calm);
    await calm.key("2", "Digit2", 50, 1);
    await calm.key("r", "KeyR", 82, 0, "r");
    await lookUntil(calm, () => false, 200);
    await calm.eval(`document.querySelector('#quick-react-pill [data-qr-more]')?.click()`);
    const react = await lookUntil(calm, (now) => now.open);
    ok("emoji tap: a reaction closes the window at the tap, so it has no line and nothing of the message",
      react.open && react.line === null && react.before === "" && !react.hint.includes("Your message"),
      JSON.stringify({ open: react.open, line: react.line, text: react.before.length }));
  } finally {
    await calm.close();
  }

  // Small and low screens, with and without the keyboard of the search field: the line takes
  // no height from the emoji, and everything stays inside.
  for (const [what, width, height, name] of [
    ["375x667", 375, 667, "se"],
    ["375x667 with the keyboard up", 375, 387, "se-keyboard"],
    ["667x375", 667, 375, "667"],
    ["667x375 with the keyboard up", 667, 190, "667-keyboard"],
  ]) {
    const page = await openPhone(`emoji-tap-${name}`, width, height);
    try {
      const opened = await openWindow(page);
      await page.screenshot(`emoji-tap-${name}-dark-0.png`);
      // On the lowest screen the first row may show its upper half only, by the height of the fonts.
      await page.eval(`document.querySelector('#emoji-scroll .mr-ep-cell')?.scrollIntoView({ block: 'end' })`);
      const at = await tile(page, "Smileys", 2);
      if (at) await page.tap(at.x, at.y);
      const tapped = await lookUntil(page, (now) => now.before !== "");
      await page.screenshot(`emoji-tap-${name}-dark-1.png`);
      const cut = await page.eval(`getComputedStyle(document.getElementById('emoji-search')).textOverflow`);
      // The window for a reaction is the one without the line.
      const without = await page.eval(`(() => { const o = document.getElementById('emoji-overlay'); o.classList.add('mr-ep-react');
        const h = document.getElementById('emoji-scroll').clientHeight; o.classList.remove('mr-ep-react'); return h; })()`);
      ok(`emoji tap: at ${what} the line costs the emoji no height, and a hint without room ends in dots`,
        !!opened.line && tapped.gridHeight >= without && tapped.gridHeight === opened.gridHeight && opened.panel.top >= 0 &&
          opened.line.right <= width && opened.line.width >= 100 && opened.search.width >= 100 && cut === "ellipsis" &&
          tapped.before === at?.glyph && tapped.caret.right <= tapped.line.right,
        JSON.stringify({ cut, tapped: at?.index ?? null, grid: [opened.gridHeight, tapped.gridHeight], without, panel: opened.panel.top,
          line: opened.line, search: opened.search.width }));
    } finally {
      await page.close();
    }
  }
  for (const [name, width, height] of [["390", 390, 844], ["667", 667, 375]]) {
    const page = await openPhone(`emoji-tap-${name}-light`, width, height, "light");
    try {
      await openWindow(page);
      await page.screenshot(`emoji-tap-${name}-light-0.png`);
      for (const n of [1, 9, 4]) {
        const at = await tile(page, "Smileys", n);
        if (at) await page.tap(at.x, at.y);
      }
      await lookUntil(page, (now) => now.said !== "");
      await sleep(250);
      await page.screenshot(`emoji-tap-${name}-light-1.png`);
    } finally {
      await page.close();
    }
  }

  // What the device cannot draw has no tile: neither one that is empty, nor the box of a missing
  // letter. Looked at as a picture, over the first screens.
  const points = (glyph) => [...glyph].map((c) => c.codePointAt(0).toString(16)).join("-");
  const emptyTiles = async (page) => {
    await page.cmd("Page.bringToFront");
    const { data } = await page.cmd("Page.captureScreenshot", { format: "png" });
    return page.eval(`(async () => {
      const shot = new Image();
      shot.src = "data:image/png;base64,${data}";
      await shot.decode();
      const canvas = document.createElement("canvas");
      [canvas.width, canvas.height] = [shot.width, shot.height];
      const ctx = canvas.getContext("2d", { willReadFrequently: true });
      ctx.drawImage(shot, 0, 0);
      const scale = shot.width / innerWidth;
      const view = document.getElementById("emoji-scroll").getBoundingClientRect();
      const empty = [];
      let seen = 0;
      for (const cell of document.querySelectorAll("#emoji-scroll .mr-ep-cell")) {
        const r = cell.getBoundingClientRect();
        // Whole in sight, and without its edge: the marked one has an outline there.
        if (r.top < view.top || r.bottom > view.bottom) continue;
        const [x, y, w, h] = [r.left + r.width * 0.2, r.top + r.height * 0.2, r.width * 0.6, r.height * 0.6].map((v) => Math.round(v * scale));
        if (document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2)?.closest(".mr-ep-cell") !== cell) continue;
        const pixels = ctx.getImageData(x, y, w, h).data;
        let ink = 0;
        for (let i = 4; i < pixels.length; i += 4) {
          if (Math.max(...[0, 1, 2].map((c) => Math.abs(pixels[i + c] - pixels[c]))) > 24) ink++;
        }
        seen++;
        if (ink < 4) empty.push(cell.textContent);
      }
      return { seen, empty };
    })()`);
  };
  const allTiles = (page) => page.eval("[...document.querySelectorAll('#emoji-scroll .mr-ep-cell')].map((cell) => cell.textContent)");
  const tiles = await openPhone("emoji-tap-tiles", 390, 844, "dark");
  let shown = [];
  try {
    await openWindow(tiles);
    shown = await allTiles(tiles);
    const screens = [];
    for (let i = 0; i < 6; i++) {
      screens.push(await emptyTiles(tiles));
      await tiles.eval("(() => { const s = document.getElementById('emoji-scroll'); s.scrollTop += s.clientHeight - 60; })()");
      await sleep(250);
    }
    await tiles.screenshot("emoji-tap-tiles.png");
    ok("emoji tap: no tile without a picture among the first screens",
      screens.every((one) => one.seen > 20 && one.empty.length === 0) && shown.length > 500,
      JSON.stringify({ all: shown.length, seen: screens.map((one) => one.seen), empty: screens.flatMap((one) => one.empty).map(points) }));
  } finally {
    await tiles.close();
  }
  // A font that has no box for a letter it lacks, on any machine: the canvas draws nothing for
  // such a letter, nothing for one emoji and nothing for a flag. And a canvas that gives nothing
  // back at all. The emoji was used before, and so was another one: both are among the last used.
  const [thumb, joy, flag] = ["\u{1F44D}", "\u{1F602}", "\u{1F1E9}\u{1F1EA}"];
  const drawsNothingFor = (which) => `(() => {
    const real = CanvasRenderingContext2D.prototype.fillText;
    CanvasRenderingContext2D.prototype.fillText = function (text, ...at) {
      if (!(${which})(text)) return real.call(this, text, ...at);
    };
  })()`;
  const tilesWhere = async (which) => {
    const page = await Page.open("emoji-tap-font", null, 390, 844);
    try {
      await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: drawsNothingFor(which) });
      await page.navigate(demoUrl);
      await page.waitText("Rooms", 30000);
      for (const glyph of [thumb, joy]) {
        await page.key("2", "Digit2", 50, 1);
        await page.key("r", "KeyR", 82, 0, "r");
        for (let i = 0; i < 100 && !(await page.eval(`(() => {
          const slot = [...document.querySelectorAll('#quick-react-pill:not([hidden]) [data-qr-slot]')].find((el) => el.textContent.includes(${JSON.stringify(glyph)}));
          slot?.click();
          return !!slot; })()`)); i++) await sleep(50);
        await sleep(150);
      }
      await openWindow(page);
      const all = await allTiles(page);
      const recent = await page.eval(`(() => {
        const first = document.querySelector('#emoji-scroll .mr-ep-section');
        return /recent/i.test(first.querySelector('.mr-ep-sec-head').textContent) ? [...first.querySelectorAll('.mr-ep-cell')].map((cell) => cell.textContent) : null; })()`);
      await page.eval(`(() => { const s = document.getElementById('emoji-search'); s.value = "tears of joy";
        s.dispatchEvent(new InputEvent('input', { bubbles: true })); })()`);
      await sleep(400);
      return { all, recent, found: await allTiles(page) };
    } finally {
      await page.close();
    }
  };
  const noBox = await tilesWhere(`(text) => /^\\u{10FFFD}+$/u.test(text) || ${JSON.stringify([joy, flag])}.includes(text)`);
  const noCanvas = await tilesWhere("() => true");
  const told = (tiles) => ({ all: tiles.all.length, recent: tiles.recent?.length, found: tiles.found.length });
  ok("emoji tap: an emoji that draws nothing has no tile where the font has no box for it either, in no group, not among the last used and in no search; flags stay",
    ![...noBox.all, ...noBox.found].includes(joy) && noBox.recent?.join() === thumb && noBox.all.includes(flag) && noBox.all.length > 500,
    JSON.stringify(told(noBox)));
  ok("emoji tap: where the canvas gives nothing back, every emoji has its tile",
    noCanvas.recent?.join() === [joy, thumb].join() && noCanvas.found.includes(joy) && noCanvas.all.length > shown.length && noCanvas.all.length > noBox.all.length,
    JSON.stringify({ ...told(noCanvas), shown: shown.length, notShown: noCanvas.all.filter((glyph) => !shown.includes(glyph)).slice(0, 40).map(points) }));

  // At a computer the message box is in sight beside the window: no line, and the footer names
  // the emoji as before. Shift keeps the window open, and the outline goes to the click.
  const desk = await Page.open("emoji-tap-desk", demoUrl, 1280, 800);
  try {
    await desk.waitText("Rooms");
    const opened = await openWindow(desk);
    const at = await tile(desk, null, 11);
    for (const type of ["mousePressed", "mouseReleased"]) {
      await desk.cmd("Input.dispatchMouseEvent", {
        type, x: at.x, y: at.y, button: "left", buttons: type === "mousePressed" ? 1 : 0, clickCount: 1, modifiers: 8,
      });
    }
    const picked = await lookUntil(desk, (now) => now.marked[0] === at.index);
    await sleep(100);
    const inBox = await boxText(desk);
    await desk.screenshot("emoji-tap-desk-1.png");
    ok("emoji tap: Shift+click at a computer moves the outline to the emoji, the footer names it, and the box shows it",
      !opened.sheet && picked.open && picked.marked.length === 1 && picked.marked[0] === at.index &&
        picked.footer?.includes(at.name) && picked.line === null && picked.before === "" && inBox.startsWith(at.glyph),
      JSON.stringify({ tapped: at.index, marked: picked.marked, line: picked.line, box: inBox.startsWith(at.glyph) }));
  } finally {
    await desk.close();
  }
}

// --- 5a-6b. Browser custom emoji pictures (m.room.image_pack + inline <img>) ----------

export async function emojiWeb() {
  const homeserver = new URL(sessionUrl).origin;
  const cs = async (method, path, token, body, contentType = "application/json") => {
    const headers = {};
    if (token) headers.Authorization = `Bearer ${token}`;
    if (body !== undefined && body !== null) headers["Content-Type"] = contentType;
    const res = await fetch(`${homeserver}${path}`, {
      method,
      headers,
      body: body === undefined || body === null
        ? undefined
        : (Buffer.isBuffer(body) ? body : JSON.stringify(body)),
      signal: AbortSignal.timeout(15000),
    });
    const text = await res.text();
    let json = null;
    try { json = text ? JSON.parse(text) : null; } catch {}
    return { ok: res.ok, status: res.status, json, text };
  };
  let bobToken = null;
  let roomId = null;
  const emotePage = await Page.open("emoji-web-custom", null, 1280, 800);
  try {
    const login = await cs("POST", "/_matrix/client/v3/login", null, {
      type: "m.login.password",
      identifier: { type: "m.id.user", user: "bob" },
      password: "bobpass",
      initial_device_display_name: "smoke emoji-web",
    });
    bobToken = login.json?.access_token ?? null;
    if (bobToken) noted.secret("token", bobToken);
    if (login.json?.user_id) noted.named("user", login.json.user_id);

    const created = bobToken ? await cs("POST", "/_matrix/client/v3/createRoom", bobToken, {
      name: "Emoji Web Room",
      preset: "private_chat",
    }) : { ok: false };
    roomId = created.json?.room_id ?? null;
    if (roomId) noted.named("room", roomId);

    // 1x1 solid orange PNG custom emoji (valid magic bytes, tiny static payload).
    const tinyPng = Buffer.from(
      "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
      "base64",
    );
    const up = roomId ? await cs(
      "POST", "/_matrix/media/v3/upload?filename=ratblob.png", bobToken, tinyPng, "image/png",
    ) : { ok: false };
    const mxc = up.json?.content_uri ?? null;
    if (mxc) noted.named("medium", mxc.replace(/^mxc:\/\/[^/]+\//, ""));

    const packRes = mxc ? await cs(
      "PUT",
      `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/state/m.room.image_pack/`,
      bobToken,
      {
        pack: { display_name: "Smoke Pack" },
        images: { ratblob: { url: mxc, body: "smoke blob" } },
      },
    ) : { ok: false };
    // Second large pack (260 distinct tiny PNGs) to verify viewport-bounded DOM <img> mounting.
    // Includes two disjoint 8-item prefixes ("zxqalpha0..7" and "zxqbeta0..7") matching zero
    // Unicode emoji so equal-index search replacement can be verified without scrolling.
    const bigImages = {};
    let bigUploaded = 0;
    if (roomId) {
      const totalBig = 260;
      const batch = 16;
      for (let start = 0; start < totalBig; start += batch) {
        const end = Math.min(totalBig, start + batch);
        const jobs = [];
        for (let i = start; i < end; i++) {
          const shortcode = i < 8
            ? `zxqalpha${i}`
            : (i < 16 ? `zxqbeta${i - 8}` : `e${String(i).padStart(3, "0")}`);
          const body = i < 8
            ? `alpha ${i}`
            : (i < 16 ? `beta ${i - 8}` : `big ${i}`);
          const tagged = Buffer.concat([tinyPng, Buffer.from(shortcode)]);
          jobs.push(
            cs("POST", `/_matrix/media/v3/upload?filename=${shortcode}.png`, bobToken, tagged, "image/png")
              .then((res) => {
                const uri = res.json?.content_uri;
                if (uri) {
                  noted.named("medium", uri.replace(/^mxc:\/\/[^/]+\//, ""));
                  bigImages[shortcode] = { url: uri, body };
                  bigUploaded++;
                }
              }),
          );
        }
        await Promise.all(jobs);
      }
    }
    const bigPackRes = bigUploaded >= 250 ? await cs(
      "PUT",
      `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/state/m.room.image_pack/big`,
      bobToken,
      {
        pack: { display_name: "Big Smoke Pack" },
        images: bigImages,
      },
    ) : { ok: false, status: 0 };
    const msgRes = mxc ? await cs(
      "PUT",
      `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/send/m.room.message/ew-1`,
      bobToken,
      {
        msgtype: "m.text",
        body: "hi :ratblob:",
        format: "org.matrix.custom.html",
        formatted_body: `hi <img data-mx-emoticon src="${mxc}" alt=":ratblob:" title=":ratblob:" height="32" />`,
      },
    ) : { ok: false };
    ok("emoji-web: custom emote pack and inline emoticon message posted",
      !!(packRes.ok && bigPackRes.ok && msgRes.ok),
      `pack=${packRes.status}, bigPack=${bigPackRes.status} (${bigUploaded}), msg=${msgRes.status}`);

    await emotePage.navigate(sessionUrl);
    await emotePage.waitText("Log in to Matrix", 60000);
    await emotePage.clearField();
    await emotePage.type(homeserver);
    await emotePage.key("Tab", "Tab", 9);
    await emotePage.type("bob");
    await emotePage.key("Tab", "Tab", 9);
    await emotePage.type("bobpass");
    await emotePage.key("Enter", "Enter", 13);
    await emotePage.waitFor((t) => isSyncedScreen(t), "synced session for emoji-web", 60000);
    await afterLogin(emotePage, "bob");
    await emotePage.key("k", "KeyK", 75, 2); // Ctrl-K room filter
    await sleep(100);
    await emotePage.type("Emoji Web Room");
    await emotePage.waitFor(
      (t) => t.split("\n").slice(2).some((l) => l.slice(0, 26).includes("Emoji Web")),
      "Emoji Web Room in the list",
      8000,
    );
    await emotePage.key("Enter", "Enter", 13);
    await emotePage.waitFor(
      (t) => t.includes("#Emoji Web Room") && t.includes("hi "),
      "Emoji Web Room message",
      20000,
    );

    const pollEval = async (fn, ms) => {
      const end = Date.now() + ms;
      while (Date.now() < end) {
        if (await fn()) return true;
        await sleep(50);
      }
      return false;
    };

    // Inline timeline custom emoji renders as square blob: <img> inside #avatars.
    const timelineEmote = await pollEval(() => emotePage.eval(`(() => {
      const wrap = document.querySelector('#avatars .mr-avatar-emote');
      const img = wrap ? wrap.querySelector('img') : null;
      if (!img || !img.complete || img.naturalWidth <= 0) return false;
      const cs = getComputedStyle(wrap);
      const ics = getComputedStyle(img);
      return img.src.startsWith('blob:') && cs.borderRadius === '0px' && ics.objectFit === 'contain';
    })()`), 20000);

    // Open #emoji-overlay, scroll to Custom packs, verify toggle + square blob: <img> tile
    // and that mounted <img> count stays bounded (<= 128) while off-screen tiles keep fallback.
    await emotePage.key("e", "KeyE", 69, 1);
    const packsReady = await pollEval(() => emotePage.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      return !!ov && !ov.hidden && ov.querySelectorAll('.mr-ep-pack-toggle').length >= 2;
    })()`), 20000);
    // Scroll to the first custom pack header ("Smoke Pack").
    await emotePage.eval(`(() => {
      const sc = document.getElementById('emoji-scroll');
      const sec = [...document.querySelectorAll('#emoji-overlay .mr-ep-section')]
        .find((el) => el.textContent?.includes('Smoke Pack') && !el.textContent?.includes('Big Smoke Pack'));
      if (sc && sec) { sc.scrollTop = sec.offsetTop; sc.dispatchEvent(new Event('scroll')); }
    })()`);
    const pickerEmote = await pollEval(() => emotePage.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      if (!ov || ov.hidden) return false;
      const toggle = ov.querySelector('.mr-ep-pack-toggle');
      const img = ov.querySelector('.mr-ep-emote-img');
      if (!toggle || !img || !img.complete || img.naturalWidth <= 0) return false;
      const r = img.getBoundingClientRect();
      return img.src.startsWith('blob:')
        && getComputedStyle(img).objectFit === 'contain'
        && r.width > 0 && r.width <= 36
        && r.height > 0 && r.height <= 36;
    })()`), 20000);
    // Scroll into "Big Smoke Pack" (first to the section header, then mid-pack after a
    // frame) and check DOM <img> bound + fallbacks.
    await emotePage.eval(`new Promise((resolve) => {
      const sc = document.getElementById('emoji-scroll');
      const sec = [...document.querySelectorAll('#emoji-overlay .mr-ep-section')]
        .find((el) => el.textContent?.includes('Big Smoke Pack'));
      if (!sc || !sec) return resolve(false);
      sc.scrollTop = sec.offsetTop;
      sc.dispatchEvent(new Event('scroll'));
      requestAnimationFrame(() => {
        sc.scrollTop = sec.offsetTop + Math.floor(sec.offsetHeight / 2);
        sc.dispatchEvent(new Event('scroll'));
        resolve(true);
      });
    })`);
    const midPackBound = await pollEval(() => emotePage.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      if (!ov || ov.hidden) return false;
      const imgs = ov.querySelectorAll('img.mr-ep-emote-img');
      const fbs = ov.querySelectorAll('.mr-ep-custom-fb');
      return imgs.length >= 40 && imgs.length <= 128 && fbs.length > 0;
    })()`), 30000);
    const boundCounts = await emotePage.eval(`({
      packsReady: ${packsReady},
      imgs: document.querySelectorAll('#emoji-overlay img.mr-ep-emote-img').length,
      fbs: document.querySelectorAll('#emoji-overlay .mr-ep-custom-fb').length,
      totalCustom: document.querySelectorAll('#emoji-overlay .mr-ep-cell-custom').length,
    })`);

    // Equal-index search replacement without scrolling: switch #emoji-search in one step
    // to "zxqalpha" (8 custom hits, indices 0..8), wait for all 8 blob: <img> tiles, then
    // switch in one step to "zxqbeta" (8 different custom hits, same indices 0..8) and
    // verify all 8 load new blob: URLs with zero scroll events.
    const setSearchOnce = (val) => emotePage.eval(`(() => {
      const s = document.getElementById('emoji-search');
      if (!s) return false;
      s.value = ${JSON.stringify(val)};
      s.dispatchEvent(new Event('input', { bubbles: true }));
      return true;
    })()`);
    const readCustomSearch = () => emotePage.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      if (!ov || ov.hidden) return { total: 0, custom: 0, loaded: 0, srcs: [], labels: [] };
      const cells = [...ov.querySelectorAll('.mr-ep-cell')];
      const customCells = [...ov.querySelectorAll('.mr-ep-cell-custom')];
      const imgs = customCells.map((el) => el.querySelector('img.mr-ep-emote-img'));
      const loaded = imgs.filter((img) => img && img.complete && img.naturalWidth > 0 && img.src.startsWith('blob:')).length;
      return {
        total: cells.length,
        custom: customCells.length,
        loaded,
        srcs: imgs.map((img) => img ? img.src : '').sort(),
        labels: customCells.map((el) => el.getAttribute('aria-label') || '').sort(),
      };
    })()`);
    await setSearchOnce("zxqalpha");
    const alphaLoaded = await pollEval(async () => {
      const st = await readCustomSearch();
      return st.total === 8 && st.custom === 8 && st.loaded === 8
        && st.labels.every((l) => l.startsWith("zxqalpha"));
    }, 20000);
    const alphaState = await readCustomSearch();
    await emotePage.eval(`new Promise((resolve) => {
      requestAnimationFrame(() => requestAnimationFrame(() => {
        window.__ewScrollCount = 0;
        const sc = document.getElementById('emoji-scroll');
        if (sc) {
          window.__ewOnScroll = () => { window.__ewScrollCount++; };
          sc.addEventListener('scroll', window.__ewOnScroll);
        }
        resolve(sc ? sc.scrollTop : -1);
      }));
    })`);
    await setSearchOnce("zxqbeta");
    const betaLoaded = await pollEval(async () => {
      const st = await readCustomSearch();
      return st.total === 8 && st.custom === 8 && st.loaded === 8
        && st.labels.every((l) => l.startsWith("zxqbeta"));
    }, 20000);
    const betaState = await readCustomSearch();
    const betaScrollCount = await emotePage.eval(`(() => {
      const sc = document.getElementById('emoji-scroll');
      if (sc && window.__ewOnScroll) sc.removeEventListener('scroll', window.__ewOnScroll);
      return window.__ewScrollCount ?? -1;
    })()`);
    const distinctSrcs = betaState.srcs.every((src) => src.startsWith("blob:") && !alphaState.srcs.includes(src));
    await emotePage.cmd("Emulation.setDeviceMetricsOverride", {
      width: 844, height: 390, deviceScaleFactor: 2, mobile: true,
    });
    await emotePage.cmd("Emulation.setTouchEmulationEnabled", {
      enabled: true, configuration: "mobile", maxTouchPoints: 2,
    });
    const landscapeEmote = await pollEval(() => emotePage.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      const img = ov?.querySelector('img.mr-ep-emote-img');
      if (!ov || ov.hidden || !ov.classList.contains('mr-ep-sheet') || !img || !img.complete) return false;
      const r = img.getBoundingClientRect();
      return r.width > 0 && r.width <= 36 && r.height > 0 && r.height <= 36;
    })()`), 5000);
    const landscapeEmoteInfo = await emotePage.eval(`(() => {
      const ov = document.getElementById('emoji-overlay');
      const img = ov?.querySelector('img.mr-ep-emote-img');
      const r = img?.getBoundingClientRect();
      return {
        sheet: !!ov && ov.classList.contains('mr-ep-sheet'),
        w: r ? r.width : 0,
        h: r ? r.height : 0,
      };
    })()`);
    // Tapped there, a custom emoji stands in the line as it does in the message box.
    const customTile = await emotePage.eval(`(() => {
      const cell = document.querySelectorAll('#emoji-scroll .mr-ep-cell-custom')[1];
      const r = cell?.getBoundingClientRect();
      return r ? { x: r.left + r.width / 2, y: r.top + r.height / 2, name: cell.getAttribute('aria-label') } : null;
    })()`);
    if (customTile) await emotePage.tap(customTile.x, customTile.y);
    const customShown = !!customTile && await pollEval(() => emotePage.eval(`(() => {
      const marked = [...document.querySelectorAll('#emoji-scroll .mr-ep-cell.selected')];
      return marked.length === 1 && marked[0].getAttribute('aria-label') === ${JSON.stringify(customTile.name)}
        && document.getElementById('emoji-draft-before').textContent.trimEnd().endsWith(':' + ${JSON.stringify(customTile.name)} + ':');
    })()`), 5000);
    await emotePage.key("Escape", "Escape", 27);
    const customInBox = !!customTile && await emotePage.waitText(`:${customTile.name}:`, 5000);
    ok("emoji-web: a tapped custom emoji has the outline and stands in the line and in the message box by its name",
      customShown && customInBox, JSON.stringify({ tile: !!customTile, customShown, customInBox }));
    // The login ends elsewhere while the window is open on a written message (at the end, below).
    const endWithWindow = async () => {
      const ENDED = "emoji-web: a login that ends with the window open leaves nothing of the message in it";
      // Only until this check has been said: the page is closed before that.
      const allowed = (path) => expectedFailures.push({ ...path,
        after: "emoji-web: equal-index search switch loads new custom emoji pictures without scrolling" });
      const line = () => emotePage.eval(`({ open: !document.getElementById('emoji-overlay').hidden,
        text: ['emoji-draft', 'emoji-said', 'emoji-footer', 'emoji-scroll'].map((id) => document.getElementById(id).textContent.length),
        draft: document.getElementById('emoji-draft-before').textContent.length })`);
      // The message box shows the text behind the open window, too, and the window keeps the
      // keys until it is gone.
      await pollEval(async () => !(await line()).open, 5000);
      await emotePage.key("e", "KeyE", 69, 1);
      let spot = null;
      await pollEval(async () => (spot = await emotePage.eval(`(() => {
        const r = document.querySelector('#emoji-overlay:not([hidden]) .mr-ep-cell')?.getBoundingClientRect();
        return r ? { x: r.left + r.width / 2, y: r.top + r.height / 2 } : null;
      })()`)) !== null, 5000);
      if (spot) await emotePage.tap(spot.x, spot.y);
      await pollEval(() => emotePage.eval(`document.getElementById('emoji-said').textContent !== ''`), 5000);
      const written = await line();
      const kept = await emotePage.eval("JSON.parse(localStorage.getItem('mr.session'))?.tokens?.access ?? ''");
      if (kept) noted.secret("token", kept);
      // (Whatever the app asks for just then is refused, with the sync.)
      allowed({ under: "/_matrix/client/", status: 401 });
      const out = kept ? await cs("POST", "/_matrix/client/v3/logout", kept, {}) : { ok: false };
      const asked = await emotePage.waitFor((t) => t.includes("Log in to Matrix") || t.includes("Re-authenticate session"), "the login's end", 60000);
      if ((await emotePage.text()).includes("Re-authenticate session")) {
        allowed({ path: "/_matrix/client/v3/refresh", status: 403 });
      }
      const left = await line();
      await emotePage.close();
      ok(ENDED, written.open && written.draft > 0 && out.ok && asked && !left.open && left.text.every((length) => length === 0),
        JSON.stringify({ written, out: out.ok, asked, left }));
    };

    ok("emoji-web: custom emoji renders as square blob: <img> in timeline and #emoji-overlay",
      !!timelineEmote && !!pickerEmote,
      `timeline=${!!timelineEmote}, picker=${!!pickerEmote}`);
    ok("emoji-web: custom emoji image stays capped (<= 36px) in landscape phone sheet",
      !!landscapeEmote,
      JSON.stringify(landscapeEmoteInfo));
    ok("emoji-web: large 260-emoji pack bounds mounted <img> tiles to <= 128 with fallbacks",
      !!midPackBound && boundCounts.imgs > 0 && boundCounts.imgs <= 128 && boundCounts.fbs > 0,
      JSON.stringify(boundCounts));
    ok("emoji-web: equal-index search switch loads new custom emoji pictures without scrolling",
      !!alphaLoaded && !!betaLoaded && distinctSrcs && betaScrollCount === 0,
      JSON.stringify({ alphaLoaded, betaLoaded, distinctSrcs, betaScrollCount, alphaLabels: alphaState.labels, betaLabels: betaState.labels }));
    await endWithWindow();
  } finally {
    await emotePage.close().catch(() => {});
    if (bobToken) {
      if (roomId) {
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/leave`, bobToken, {}).catch(() => {});
        await cs("POST", `/_matrix/client/v3/rooms/${encodeURIComponent(roomId)}/forget`, bobToken, {}).catch(() => {});
      }
      await cs("POST", "/_matrix/client/v3/logout", bobToken, {}).catch(() => {});
    }
  }
}
