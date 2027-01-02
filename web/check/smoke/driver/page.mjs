// One tab with the app in it: opens it, presses keys, clicks and touches, reads the text on its
// grid, waits for something to be there, takes a picture of it. How somebody logs in with it is in
// login.mjs.

import { writeFileSync } from "node:fs";
import { downloadsDir, info, pageUrl, shots, sleep } from "./run.mjs";
import { send, waitEvent } from "./devtools.mjs";
import { responses } from "./network.mjs";

// Run before a page's own scripts: keeps the page's close watchers, so that a check can ask the
// last one to close, as a phone's Back does (`requestClose`).
export const CLOSE_WATCHER_SPY = `(() => {
  const Native = window.CloseWatcher;
  if (typeof Native !== "function") return;
  const state = { hasNative: true, created: 0, destroyed: 0, watchers: [] };
  window.__mrCloseWatcherSpy = state;
  window.CloseWatcher = class extends Native {
    constructor(opts) {
      super(opts);
      state.created += 1;
      state.watchers.push(this);
    }
    destroy() {
      state.destroyed += 1;
      return super.destroy();
    }
  };
})();`;

// Every content security policy violation on the console: the directive and the kind of
// what was blocked, never its address.
const CSP_WATCH = `document.addEventListener("securitypolicyviolation", (e) =>
  console.warn("csp-violation: " + e.effectiveDirective + " " + (String(e.blockedURI).split(":")[0] || "-")));`;

export const GRID = "document.getElementById('term_ratzilla_grid')";

export class Page {
  // A tab in a browser context of its own (its own storage, Web Locks and service
  // workers), or in the given one's.
  static async open(name, url, width = 1280, height = 800, scheme = "dark", context = null, newWindow = true) {
    // Pass context = "default" to use the temporary profile's disk-backed HTTP cache
    // (Chromium's incognito createBrowserContext uses an in-memory cache whose max
    // single-entry size rejects the uncompressed ~19 MiB wasm during local smoke runs).
    const useDefaultContext = context === "default";
    const browserContextId = useDefaultContext
      ? null
      : (context ?? (await send("Target.createBrowserContext")).browserContextId);
    // A window of its own by default: a tab behind another one is hidden, and a hidden page
    // draws no frames (and gives no screenshot). Pass newWindow=false when testing real
    // single-window tab focus ordering.
    const createParams = { url: "about:blank", newWindow };
    if (browserContextId) createParams.browserContextId = browserContextId;
    const { targetId } = await send("Target.createTarget", createParams);
    const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
    const page = new Page(name, sessionId, browserContextId);
    page.context = browserContextId;
    page.targetId = targetId;
    await page.cmd("Runtime.enable");
    await page.cmd("Log.enable");
    await page.cmd("Network.enable");
    await page.cmd("Page.enable");
    await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source: CSP_WATCH });
    await page.cmd("Emulation.setFocusEmulationEnabled", { enabled: true });
    await page.size(width, height);
    await page.scheme(scheme);
    if (url) await page.navigate(url);
    return page;
  }
  constructor(name, sessionId, browserContextId) {
    this.name = name;
    this.sessionId = sessionId;
    this.browserContextId = browserContextId;
  }
  // Closes the tab, and comes back when the browser has let go of it. The answer to the closing
  // alone comes too early: lines about requests that failed just before can follow it, and would
  // count for the next check. Once the tab is let go, none come any more.
  async close() {
    const letGo = waitEvent("Target.detachedFromTarget", ({ params }) => params.sessionId === this.sessionId)
      .then(() => true, () => false);
    await send("Target.closeTarget", { targetId: this.targetId });
    if (!(await letGo)) info(`[${this.name}] the browser did not let go of the closed tab`);
  }
  cmd(method, params = {}) {
    return send(method, params, this.sessionId);
  }
  // Another size for the page, and a wait until it has it (waitSize).
  async size(width, height, mobile = false, more = {}) {
    await this.cmd("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile, ...more });
    await this.waitSize(width, height);
  }
  // Waits until the app has been told of a new size: its own listener puts that on the body. Until
  // then the old picture is there, whole and fitting, and a key or a tap meets a page that still
  // takes itself for as large as before. A page without the app has nothing to be told.
  async waitSize(width, height, timeout = 5000) {
    const end = Date.now() + timeout;
    let has = null;
    while (Date.now() < end) {
      has = await this.eval(`(() => {
        if (!document.getElementById("term")) return null;
        const body = document.body.getBoundingClientRect();
        return [Math.round(body.width), Math.round(body.height)];
      })()`);
      if (!has || (has[0] === width && has[1] === height)) return;
      await sleep(20);
    }
    info(`[${this.name}] was given ${width}x${height} and has ${has.join("x")}`);
  }
  scheme(value) {
    return this.cmd("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value }] });
  }
  async eval(expression) {
    const r = await this.cmd("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
    if (r.exceptionDetails) throw new Error("evaluate failed");
    return r.result.value;
  }
  // Goes to an address and waits until the new document is there.
  navigate(url) {
    return this.newDocument(() => this.cmd("Page.navigate", { url }));
  }
  async newDocument(go) {
    await this.eval("window.__old = 1").catch(() => {});
    await go();
    for (let i = 0; i < 200; i++) {
      await sleep(100);
      const old = await this.eval("document.readyState === 'complete' ? window.__old : 1").catch(() => 1);
      if (old === undefined) return;
    }
  }
  // The grid as text, one line per row.
  text() {
    return this.eval(`(() => { const g = ${GRID}; if (!g) return '';
      return [...g.children].map(r => [...r.children].map(s => s.textContent || ' ').join('')).join('\\n'); })()`);
  }
  async waitFor(predicate, what, timeout = 20000) {
    const end = Date.now() + timeout;
    let text = "";
    while (Date.now() < end) {
      text = await this.text().catch(() => "");
      if (predicate(text)) return true;
      await sleep(100);
    }
    info(`[${this.name}] timed out waiting for ${what}; top line: ${text.split("\n")[0]?.trim()}`);
    return false;
  }
  waitText(needle, timeout) {
    return this.waitFor((t) => t.includes(needle), JSON.stringify(needle), timeout);
  }
  waitGone(needle, timeout) {
    return this.waitFor((t) => t.length > 0 && !t.includes(needle), `${JSON.stringify(needle)} gone`, timeout);
  }
  // The grid's size and how it sits in #term.
  geometry() {
    return this.eval(`(() => { const g = ${GRID}; const t = document.getElementById('term').getBoundingClientRect();
      const barEl = document.getElementById('bar');
      const bar = barEl.getBoundingClientRect();
      const body = document.body.getBoundingClientRect();
      const fld = document.getElementById('field');
      const fldVisible = !!fld && !fld.hidden;
      const fldOverlay = fldVisible && fld.classList.contains('mr-field-overlay');
      const fldRect = fldVisible ? fld.getBoundingClientRect() : null;
      const row = g?.firstElementChild; const cell = row?.firstElementChild?.getBoundingClientRect();
      const last = g?.lastElementChild?.getBoundingClientRect();
      return { rows: g ? g.children.length : 0, columns: row ? row.children.length : 0,
        cellW: cell?.width ?? 0, cellH: cell?.height ?? 0, lastBottom: last?.bottom ?? 0,
        rowRight: row ? row.lastElementChild.getBoundingClientRect().right : 0,
        term: { top: t.top, bottom: t.bottom, left: t.left, right: t.right },
        barBottom: bar.bottom, barHeight: bar.height, barHidden: barEl.hidden === true,
        bodyTop: body.top, bodyBottom: body.bottom,
        hasHtmlKeybar: document.getElementById('keybar') !== null,
        field: fldRect ? { top: fldRect.top, bottom: fldRect.bottom, left: fldRect.left,
          width: fldRect.width, height: fldRect.height, overlay: fldOverlay } : null }; })()`);
  }
  fieldState() {
    return this.eval(`(() => {
      const f = document.getElementById('field');
      const ta = document.getElementById('field-text');
      const line = document.getElementById('field-line');
      const sec = document.getElementById('field-secret');
      const send = document.getElementById('field-send');
      const fs = f ? getComputedStyle(f) : null;
      const fr = f && !f.hidden ? f.getBoundingClientRect() : null;
      return {
        visible: !!f && !f.hidden,
        overlay: !!f && f.classList.contains('mr-field-overlay'),
        overlayFocused: !!f && f.classList.contains('mr-field-focused'),
        opacity: fs?.opacity ?? "",
        pointerEvents: fs?.pointerEvents ?? "",
        height: fr ? fr.height : 0,
        rect: fr ? { left: fr.left, top: fr.top, right: fr.right, bottom: fr.bottom, width: fr.width, height: fr.height } : null,
        activeId: document.activeElement?.id ?? "",
        mountedCount: f ? f.querySelectorAll('textarea, input').length : 0,
        passwordCount: document.querySelectorAll('input[type="password"]').length,
        ta: ta ? {
          hidden: ta.hidden,
          disabled: ta.disabled,
          value: ta.value,
          placeholder: ta.getAttribute('placeholder'),
          inputMode: ta.getAttribute('inputmode'),
          enterHint: ta.getAttribute('enterkeyhint'),
          fontSize: getComputedStyle(ta).fontSize,
        } : null,
        line: line ? {
          hidden: line.hidden,
          disabled: line.disabled,
          type: line.type,
          inputMode: line.getAttribute('inputmode'),
          autocomplete: line.getAttribute('autocomplete'),
          autocorrect: line.getAttribute('autocorrect'),
          autocapitalize: line.getAttribute('autocapitalize'),
          spellcheck: line.getAttribute('spellcheck'),
          enterHint: line.getAttribute('enterkeyhint'),
          value: line.value,
          placeholder: line.getAttribute('placeholder'),
          fontSize: getComputedStyle(line).fontSize,
        } : null,
        sec: sec ? {
          hidden: sec.hidden,
          disabled: sec.disabled,
          type: sec.type,
          inputMode: sec.getAttribute('inputmode'),
          autocomplete: sec.getAttribute('autocomplete'),
          autocorrect: sec.getAttribute('autocorrect'),
          autocapitalize: sec.getAttribute('autocapitalize'),
          spellcheck: sec.getAttribute('spellcheck'),
          enterHint: sec.getAttribute('enterkeyhint'),
          data1pIgnore: sec.hasAttribute('data-1p-ignore'),
          dataLpIgnore: sec.getAttribute('data-lpignore'),
          dataBwIgnore: sec.getAttribute('data-bwignore'),
          valueLen: sec.value.length,
          fontSize: getComputedStyle(sec).fontSize,
        } : null,
        send: send ? {
          text: send.textContent,
          disabled: send.disabled,
          visible: getComputedStyle(send).display !== 'none',
        } : null,
      };
    })()`);
  }
  sendBlockState() {
    return this.eval(`(() => {
      const g = ${GRID};
      if (!g) return { visible: false };
      const rows = [...g.children];
      let glyphRow = -1, glyphCol = -1;
      for (let r = rows.length - 1; r >= 0; r--) {
        const cells = [...rows[r].children];
        for (let c = cells.length - 1; c >= 0; c--) {
          if (cells[c].textContent === '➤') {
            glyphRow = r;
            glyphCol = c;
            break;
          }
        }
        if (glyphRow >= 0) break;
      }
      if (glyphRow < 0) return { visible: false };
      const glyphCell = rows[glyphRow].children[glyphCol];
      const st = getComputedStyle(glyphCell);
      const bg = st.backgroundColor;
      const fg = st.color;
      const cells = [...rows[glyphRow].children];
      let leftCol = glyphCol, rightCol = glyphCol;
      while (leftCol > 0 && getComputedStyle(cells[leftCol - 1]).backgroundColor === bg) leftCol--;
      while (rightCol + 1 < cells.length && getComputedStyle(cells[rightCol + 1]).backgroundColor === bg) rightCol++;
      let topRow = glyphRow, botRow = glyphRow;
      while (topRow > 0 && getComputedStyle(rows[topRow - 1].children[glyphCol]).backgroundColor === bg) topRow--;
      while (botRow + 1 < rows.length && getComputedStyle(rows[botRow + 1].children[glyphCol]).backgroundColor === bg) botRow++;
      const tl = rows[topRow].children[leftCol].getBoundingClientRect();
      const br = rows[botRow].children[rightCol].getBoundingClientRect();
      const fw = parseInt(st.fontWeight, 10) || 400;
      const opacity = parseFloat(st.opacity);
      return {
        visible: true,
        row: glyphRow,
        col: glyphCol,
        topRow,
        botRow,
        leftCol,
        rightCol,
        widthCells: rightCol - leftCol + 1,
        heightRows: botRow - topRow + 1,
        left: tl.left,
        top: tl.top,
        right: br.right,
        bottom: br.bottom,
        widthPx: br.right - tl.left,
        heightPx: br.bottom - tl.top,
        center: [(tl.left + br.right) / 2, (tl.top + br.bottom) / 2],
        bg,
        fg,
        enabled: fw >= 600,
        dimmed: opacity < 0.75,
      };
    })()`);
  }
  async pressSendBlock(touchId = null) {
    const sb = await this.sendBlockState();
    if (!sb.visible || !sb.center) throw new Error("phone Send block not visible");
    if (touchId !== null) {
      await this.tap(sb.center[0], sb.center[1], touchId);
    } else {
      await this.click(sb.center[0], sb.center[1]);
    }
  }
  async pressSend(touchId = null) {
    const pt = await this.eval(`(() => {
      const b = document.getElementById('field-send');
      if (!b || b.hidden || getComputedStyle(b).display === 'none') return null;
      const r = b.getBoundingClientRect();
      return r.width > 0 && r.height > 0 ? [r.left + r.width / 2, r.top + r.height / 2] : null;
    })()`);
    if (pt) {
      if (touchId !== null) {
        await this.tap(pt[0], pt[1], touchId);
      } else {
        await this.click(pt[0], pt[1]);
      }
      return;
    }
    const sb = await this.sendBlockState();
    if (sb.visible && sb.center) {
      await this.pressSendBlock(touchId);
      return;
    }
    await this.key("Enter", "Enter", 13);
  }
  gridCursor() {
    return this.eval(`(() => {
      const g = ${GRID}; if (!g) return null;
      const marked = [...g.querySelectorAll('span.mr-cursor')];
      if (marked.length !== 1) return { count: marked.length, x: -1, y: -1, text: '' };
      const span = marked[0];
      const row = span.parentElement;
      const y = [...g.children].indexOf(row);
      const x = [...row.children].indexOf(span);
      return { count: 1, x, y, text: span.textContent || '' };
    })()`);
  }
  keybarState() {
    return this.eval(`(() => {
      const g = ${GRID};
      const hasHtml = document.getElementById('keybar') !== null;
      const empty = (rowsLen = 0) => ({ hasHtml, visible: false, row: -1, topRow: -1, botRow: -1, heightRows: 0, heightPx: 0, rows: rowsLen, composerRow: -1, aboveComposer: false, aboveStatus: false, topMarginRow: -1, botMarginRow: -1, topMarginBlank: false, botMarginBlank: false, topMarginPt: null, botMarginPt: null, keys: {}, cols: {}, esc: null, ctrl: null, alt: null, paste: null, submit: null, palEscGap: -1, pasteGap: -1, arrowWidths: [], arrowGaps: [], enterWidth: 0, ctrlLabel: '', paletteWidth: 0, paletteLabel: '', line: '' });
      if (!g) return empty(0);
      const rows = [...g.children];
      const rowText = (r) => [...rows[r].children].map(s => s.textContent || ' ').join('');
      let found = -1;
      let line = '';
      for (let r = rows.length - 1; r >= 0; r--) {
        const t = rowText(r);
        if (t.includes('Esc') && t.includes('←') && t.includes('→') && (t.includes('☰') || t.includes('≡'))) {
          found = r;
          line = t;
          break;
        }
      }
      if (found < 0) {
        return empty(rows.length);
      }
      const cells = [...rows[found].children];
      const centerOf = (start, len) => {
        const a = cells[start].getBoundingClientRect();
        const b = cells[Math.min(start + len - 1, cells.length - 1)].getBoundingClientRect();
        return [(a.left + b.right) / 2, (a.top + a.bottom) / 2];
      };
      const styleAt = (c) => {
        const st = getComputedStyle(cells[c]);
        return {
          bg: st.backgroundColor,
          fg: st.color,
          dec: st.textDecorationLine,
          opacity: parseFloat(st.opacity),
        };
      };
      const keys = {};
      const cols = {};
      const escIdx = line.indexOf('Esc');
      const head = escIdx >= 0 ? line.slice(0, escIdx) : line;
      const palTok = head.includes('☰') ? ['☰', 2] : ['≡', 1];
      const palGlyphIdx = head.indexOf(palTok[0]);
      // Ctrl is "Ctl" on narrow bars; ↵ (Enter) sits between Alt and ←.
      const tokens = [
        ['esc', ['Esc']], ['tab', ['Tab']], ['ctrl', ['Ctrl', 'Ctl']], ['alt', ['Alt']],
        ['enter', ['↵']], ['left', ['←']], ['up', ['↑']], ['down', ['↓']], ['right', ['→']],
      ];
      let pos = Math.max(0, escIdx);
      let ctrlLabel = '';
      for (const [id, alts] of tokens) {
        for (const tok of alts) {
          const idx = line.indexOf(tok, pos);
          if (idx >= 0) {
            cols[id] = idx;
            keys[id] = centerOf(idx, tok.length);
            pos = idx + tok.length;
            if (id === 'ctrl') ctrlLabel = tok;
            break;
          }
        }
      }
      const escStyle = cols.esc !== undefined ? styleAt(cols.esc) : null;
      // Measure contiguous chip span around a key glyph using its tile background.
      const tileSpan = (symCol) => {
        if (symCol === undefined || symCol < 0 || !escStyle) return null;
        const bg = styleAt(symCol).bg;
        let l = symCol, r = symCol;
        while (l > 0 && styleAt(l - 1).bg === bg) l--;
        while (r + 1 < cells.length && styleAt(r + 1).bg === bg) r++;
        return { start: l, end: r + 1, width: r - l + 1 };
      };
      const palChip = tileSpan(palGlyphIdx);
      if (palGlyphIdx >= 0) {
        cols.palette = palChip ? palChip.start : palGlyphIdx;
        keys.palette = palChip ? centerOf(palChip.start, palChip.width) : centerOf(palGlyphIdx, palTok[1]);
      }
      const palEscGap = palChip && cols.esc !== undefined ? cols.esc - palChip.end : -1;
      const arrowChips = ['left', 'up', 'down', 'right'].map((k) => tileSpan(cols[k]));
      const arrowGaps = [];
      for (let i = 0; i + 1 < arrowChips.length; i++) {
        if (arrowChips[i] && arrowChips[i + 1]) {
          arrowGaps.push(arrowChips[i + 1].start - arrowChips[i].end);
        }
      }
      const rightChip = arrowChips[3];
      const tailStart = rightChip ? rightChip.end : pos;
      let paste = null;
      let pasteGap = -1;
      const tail = line.slice(tailStart);
      const pasteMatch = tail.match(/(?:^|\\s)(Paste|Pst)(?=\\s|$)/);
      if (pasteMatch) {
        const tok = pasteMatch[1];
        const pasteCol = tailStart + pasteMatch.index + pasteMatch[0].indexOf(tok);
        cols.paste = pasteCol;
        keys.paste = centerOf(pasteCol, tok.length);
        const pStyle = styleAt(pasteCol);
        const dimmed = pStyle.opacity < 0.75 || (escStyle !== null && pStyle.fg !== escStyle.fg);
        paste = { label: tok, width: tok.length, enabled: !dimmed, dimmed, ...pStyle };
        pasteGap = rightChip ? pasteCol - rightChip.end : -1;
      }
      const classify = (c) => {
        if (c === undefined || !escStyle) return null;
        const st = styleAt(c);
        if (st.dec.includes('underline')) return { state: 'locked', ...st };
        if (st.bg !== escStyle.bg || st.fg !== escStyle.fg) return { state: 'latched', ...st };
        return { state: 'off', ...st };
      };
      let topRow = found, botRow = found;
      if (escStyle && cols.esc !== undefined) {
        while (topRow > 0 && getComputedStyle(rows[topRow - 1].children[cols.esc]).backgroundColor === escStyle.bg) topRow--;
        while (botRow + 1 < rows.length && getComputedStyle(rows[botRow + 1].children[cols.esc]).backgroundColor === escStyle.bg) botRow++;
      }
      const tl = rows[topRow].children[cols.esc ?? 0].getBoundingClientRect();
      const br = rows[botRow].children[cols.esc ?? 0].getBoundingClientRect();
      const heightRows = botRow - topRow + 1;
      const heightPx = br.bottom - tl.top;
      const topMarginRow = topRow > 0 ? topRow - 1 : -1;
      const botMarginRow = botRow + 1 < rows.length ? botRow + 1 : -1;
      const paneStart = cols.palette ?? 0;
      const paneText = (r) => rowText(r).slice(paneStart);
      const topMarginBlank = topMarginRow >= 0 && paneText(topMarginRow).trim() === '';
      const botMarginBlank = botMarginRow >= 0 && paneText(botMarginRow).trim() === '';
      const isComposerHeader = (t) => t.includes('3 Message') || t.includes('3 Thread reply');
      let composerRow = -1;
      if (botRow + 1 < rows.length && isComposerHeader(paneText(botRow + 1))) {
        composerRow = botRow + 1;
      } else if (botRow + 2 < rows.length && botMarginBlank && isComposerHeader(paneText(botRow + 2))) {
        composerRow = botRow + 2;
      }
      const marginPt = (r) => {
        if (r < 0) return null;
        const mid = paneStart + Math.floor((rows[r].children.length - paneStart) / 2);
        const c = rows[r].children[mid].getBoundingClientRect();
        return [(c.left + c.right) / 2, (c.top + c.bottom) / 2];
      };
      return {
        hasHtml,
        visible: true,
        row: found,
        topRow,
        botRow,
        heightRows,
        heightPx,
        rows: rows.length,
        composerRow,
        aboveComposer: composerRow >= 0,
        aboveStatus: botRow === rows.length - 2,
        topMarginRow,
        botMarginRow,
        topMarginBlank,
        botMarginBlank,
        topMarginPt: marginPt(topMarginRow),
        botMarginPt: marginPt(botMarginRow),
        keys,
        cols,
        esc: escStyle,
        ctrl: classify(cols.ctrl),
        alt: classify(cols.alt),
        paste,
        palEscGap,
        pasteGap,
        arrowWidths: arrowChips.map((c) => c?.width ?? 0),
        arrowGaps,
        enterWidth: tileSpan(cols.enter)?.width ?? 0,
        ctrlLabel,
        paletteWidth: palChip?.width ?? 0,
        paletteLabel: palTok[0],
        submit: null,
        line: line.trimEnd(),
      };
    })()`);
  }
  async pressBar(dataKey, touchId = null) {
    const kb = await this.keybarState();
    const pt = kb.keys?.[dataKey];
    if (!pt) throw new Error(`grid keybar key ${dataKey} not visible (line=${JSON.stringify(kb.line)})`);
    if (touchId !== null) {
      await this.tap(pt[0], pt[1], touchId);
    } else {
      await this.click(pt[0], pt[1]);
    }
  }
  async holdBar(dataKey, holdMs = 550, touchId = null) {
    const kb = await this.keybarState();
    const pt = kb.keys?.[dataKey];
    if (!pt) throw new Error(`grid keybar key ${dataKey} not visible (line=${JSON.stringify(kb.line)})`);
    if (touchId !== null) {
      await this.longPress(pt[0], pt[1], holdMs, touchId);
    } else {
      await this.cmd("Input.dispatchMouseEvent", { type: "mouseMoved", x: pt[0], y: pt[1] });
      await this.mouse("mousePressed", pt[0], pt[1]);
      await sleep(holdMs);
      await this.mouse("mouseReleased", pt[0], pt[1]);
    }
  }
  async waitGeometry(predicate, timeout = 10000) {
    const end = Date.now() + timeout;
    let g;
    while (Date.now() < end) {
      g = await this.geometry();
      if (predicate(g)) return g;
      await sleep(100);
    }
    return g;
  }
  // Where a text is on the grid, in CSS pixels (the centre of its first cell); in the
  // given columns only, if `from` and `to` are given.
  find(needle, from = 0, to = 100000) {
    return this.eval(`(() => { const g = ${GRID}; if (!g) return null;
      for (const row of g.children) { const cells = [...row.children];
        const line = cells.map(s => s.textContent || ' ').join('');
        const i = line.indexOf(${JSON.stringify(needle)}, ${from});
        if (i >= 0 && i < ${to}) { const r = cells[i].getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; } }
      return null; })()`);
  }
  findInRow(needle, rowIndex = -1, from = 0, to = 100000) {
    return this.eval(`(() => { const g = ${GRID}; if (!g || !g.children.length) return null;
      const idx = ${rowIndex} < 0 ? g.children.length + ${rowIndex} : ${rowIndex};
      const row = g.children[idx]; if (!row) return null;
      const cells = [...row.children];
      const line = cells.map(s => s.textContent || ' ').join('');
      const i = line.indexOf(${JSON.stringify(needle)}, ${from});
      if (i >= 0 && i < ${to}) { const r = cells[i].getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; }
      return null; })()`);
  }
  // Presses the first `needle` in row `rowIndex`: a click, or a tap with `touchId`.
  //
  // The app takes a press where its last drawn frame had things, and a status line can
  // be drawn anew between reading it here and the press: a notice that comes in moves
  // what follows it, a toast takes the place of it. The press then lands on something
  // else, and the check fails for a reason that is not the app's. So the row is read
  // again in the page as the press comes in, before the app sees it: when the needle is
  // no longer where it was, the press is held back from the app (`landed` false) and
  // nothing was done, for the caller to read the row and press again. A tap is acted on
  // as it ends, with the cell where it began, so for a tap it is read then too; a tap
  // held back as it ends is dropped by the app (it loses its pointer capture). `pt` is
  // null when the needle is not in the row.
  async pressInRow(needle, rowIndex = -1, touchId = null) {
    const found = await this.eval(`(() => {
      const rowText = () => { const g = ${GRID}; if (!g || !g.children.length) return null;
        const row = g.children[${rowIndex} < 0 ? g.children.length + ${rowIndex} : ${rowIndex}];
        return row ? [...row.children].map(s => s.textContent || ' ').join('') : null; };
      const needle = ${JSON.stringify(needle)};
      const seen = rowText(); const i = seen === null ? -1 : seen.indexOf(needle);
      if (i < 0) return null;
      const g = ${GRID}; const row = g.children[${rowIndex} < 0 ? g.children.length + ${rowIndex} : ${rowIndex}];
      const r = row.children[i].getBoundingClientRect();
      const press = { seen, at: [], held: false };
      window.__mrPress = press;
      const phases = ${touchId === null} ? ['pointerdown'] : ['pointerdown', 'pointerup'];
      for (const type of phases) {
        document.addEventListener(type, (event) => {
          const now = rowText();
          press.at.push(now);
          if (press.held || now === null || !now.startsWith(needle, i)) {
            press.held = true;
            event.stopImmediatePropagation();
            event.preventDefault();
          }
        }, { capture: true, once: true });
      }
      return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
    if (!found) return { pt: null, landed: false, seen: null, at: [] };
    if (touchId === null) await this.click(found[0], found[1]);
    else await this.tap(found[0], found[1], touchId);
    const { seen, at, held } = await this.eval("window.__mrPress");
    const landed = !held && at.length === (touchId === null ? 1 : 2);
    return { pt: found, landed, seen, at };
  }
  // Presses `needle` in row `rowIndex` as `pressInRow` does, again while a press was held
  // back because the row changed under it (at most `tries` presses). The last press.
  async pressInRowSteady(needle, rowIndex = -1, touchId = null, tries = 3) {
    let press = await this.pressInRow(needle, rowIndex, touchId);
    for (let n = 1; n < tries && press.pt && !press.landed; n++) {
      info(`[${this.name}] the row changed under the press on ${JSON.stringify(needle)} ` +
        `(${JSON.stringify(press.seen?.trim())} -> ${JSON.stringify(press.at.map((row) => row?.trim()))}); pressing again`);
      press = await this.pressInRow(needle, rowIndex, touchId);
    }
    return press;
  }
  async mouse(type, x, y, extra = {}) {
    await this.cmd("Input.dispatchMouseEvent", { type, x, y, button: "left", clickCount: 1, ...extra });
  }
  async click(x, y) {
    await this.cmd("Input.dispatchMouseEvent", { type: "mouseMoved", x, y });
    await this.mouse("mousePressed", x, y);
    await this.mouse("mouseReleased", x, y);
  }
  // A key, as a keyboard sends it: keydown (with its text, for a character), keyup.
  async key(key, code, keyCode, modifiers = 0, text = "") {
    const common = { key, code, windowsVirtualKeyCode: keyCode, nativeVirtualKeyCode: keyCode, modifiers };
    await this.cmd("Input.dispatchKeyEvent", { type: text ? "keyDown" : "rawKeyDown", text, ...common });
    await this.cmd("Input.dispatchKeyEvent", { type: "keyUp", ...common });
  }
  // A key that stays down: pressed, and after a moment told as held so many times.
  async hold(key, code, keyCode, times, modifiers = 0, text = "") {
    const common = { key, code, windowsVirtualKeyCode: keyCode, nativeVirtualKeyCode: keyCode, modifiers };
    const type = text ? "keyDown" : "rawKeyDown";
    await this.cmd("Input.dispatchKeyEvent", { type, text, ...common });
    await sleep(400);
    for (let i = 0; i < times; i++) {
      await this.cmd("Input.dispatchKeyEvent", { type, text, autoRepeat: true, ...common });
      await sleep(40);
    }
    await this.cmd("Input.dispatchKeyEvent", { type: "keyUp", ...common });
  }
  // Text, a key per character (the shell reads `key`).
  async type(text) {
    for (const ch of text) {
      const upper = ch.toUpperCase();
      const code = /[a-z]/i.test(ch) ? `Key${upper}` : /[0-9]/.test(ch) ? `Digit${ch}` : "";
      await this.key(ch, code, /[a-z0-9]/i.test(ch) ? upper.charCodeAt(0) : 0, 0, ch);
    }
  }
  // Empties the login screen's field that has the focus.
  async clearField() {
    await this.key("End", "End", 35);
    for (let i = 0; i < 40; i++) await this.key("Backspace", "Backspace", 8);
  }
  async tap(x, y, id = 1) {
    await this.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x, y, id }] });
    await sleep(40);
    await this.cmd("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  }
  async longPress(x, y, holdMs = 600, id = 2) {
    await this.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x, y, id }] });
    await sleep(holdMs);
    await this.cmd("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  }
  async swipe(x, startY, endY, steps = 10, id = 3) {
    await this.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x, y: startY, id }] });
    for (let i = 1; i <= steps; i++) {
      const y = startY + ((endY - startY) * i) / steps;
      await sleep(15);
      await this.cmd("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: [{ x, y, id }] });
    }
    await sleep(15);
    await this.cmd("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  }
  async swipeX(startX, endX, y, steps = 10, id = 4) {
    await this.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x: startX, y, id }] });
    for (let i = 1; i <= steps; i++) {
      const x = startX + ((endX - startX) * i) / steps;
      await sleep(15);
      await this.cmd("Input.dispatchTouchEvent", { type: "touchMove", touchPoints: [{ x, y, id }] });
    }
    await sleep(15);
    await this.cmd("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  }
  async pinch(cx, cy, startHalfSpan, endHalfSpan, steps = 8) {
    const p1 = { x: cx - startHalfSpan, y: cy, id: 10 };
    const p2 = { x: cx + startHalfSpan, y: cy, id: 11 };
    await this.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [p1] });
    await sleep(10);
    await this.cmd("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [p1, p2] });
    for (let i = 1; i <= steps; i++) {
      const half = startHalfSpan + ((endHalfSpan - startHalfSpan) * i) / steps;
      await sleep(16);
      await this.cmd("Input.dispatchTouchEvent", {
        type: "touchMove",
        touchPoints: [
          { x: cx - half, y: cy, id: 10 },
          { x: cx + half, y: cy, id: 11 },
        ],
      });
    }
    await sleep(16);
    await this.cmd("Input.dispatchTouchEvent", {
      type: "touchEnd",
      touchPoints: [{ x: cx - endHalfSpan, y: cy, id: 10 }],
    });
    await sleep(16);
    await this.cmd("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
  }
  title() {
    return this.eval("document.title");
  }
  overlay() {
    return this.eval(`(() => { const o = document.getElementById('overlay');
      const a = document.getElementById('overlay-link');
      const b = document.getElementById('overlay-button');
      const s = document.getElementById('overlay-secondary');
      return { shown: !o.hidden, text: document.getElementById('overlay-text').textContent,
        link: a.hidden ? null : a.getAttribute('href'), linkText: a.textContent,
        button: b.hidden ? null : b.textContent,
        secondary: s && !s.hidden ? s.textContent : null, grid: !!${GRID} }; })()`);
  }
  async waitOverlay(predicate, what, timeout = 20000) {
    const end = Date.now() + timeout;
    let overlay = null;
    while (Date.now() < end) {
      overlay = await this.overlay().catch(() => null);
      if (overlay && predicate(overlay)) return overlay;
      await sleep(100);
    }
    info(`[${this.name}] timed out waiting for ${what}; overlay: ${overlay?.shown ? overlay.text : "none"}`);
    return overlay;
  }
  // A real click on the overlay's button.
  async clickOverlayButton() {
    const at = await this.eval(`(() => { const r = document.getElementById('overlay-button').getBoundingClientRect();
      return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
    await this.click(at[0], at[1]);
  }
  // The user's tap on the stopped page's Reload, and the start it leads to.
  async tapReload() {
    const at = await this.eval(`(() => { const r = document.getElementById('overlay-link').getBoundingClientRect();
      return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
    await this.newDocument(() => this.click(at[0], at[1]));
  }
  async clickOverlaySecondary() {
    const at = await this.eval(`(() => { const r = document.getElementById('overlay-secondary').getBoundingClientRect();
      return [r.left + r.width / 2, r.top + r.height / 2]; })()`);
    await this.click(at[0], at[1]);
  }
  bar() {
    return this.eval("document.getElementById('bar').textContent");
  }
  // The bar's version and its update prompt (the words, and the button's if shown).
  update() {
    return this.eval(`(() => { const u = document.getElementById('bar-update');
      const b = document.getElementById('bar-reload');
      return { version: document.getElementById('bar-version').textContent,
        shown: !!u && !u.hidden, text: document.getElementById('bar-update-text')?.textContent ?? '',
        button: b && !b.hidden ? b.textContent : null }; })()`);
  }
  // The responses this tab got since the last call.
  responses() {
    const mine = responses.filter((r) => r.session === this.sessionId);
    responses.splice(0, responses.length, ...responses.filter((r) => r.session !== this.sessionId));
    return mine;
  }
  // The background of a cell in the grid's middle.
  background() {
    return this.eval(`(() => { const g = ${GRID}; const row = g?.children[Math.floor(g.children.length / 2)];
      const cell = row?.children[Math.floor(row.children.length / 2)];
      return cell ? getComputedStyle(cell).backgroundColor : null; })()`);
  }
  async screenshot(file) {
    if (!shots) return;
    // A tab behind another draws no frame to take.
    await this.cmd("Page.bringToFront");
    const { data } = await this.cmd("Page.captureScreenshot", { format: "png" });
    writeFileSync(`${shots}/${file}`, Buffer.from(data, "base64"));
  }
}

// The grid fills #term: it starts at body's top (#bar is hidden), and less than a cell
// is left over at the right and the bottom.
export function fits(g) {
  return g.rows > 0 && g.columns > 0 && g.barHidden === true &&
    Math.abs(g.barHeight) < 0.5 && Math.abs(g.term.top - g.bodyTop) < 0.5 &&
    g.lastBottom <= g.term.bottom + 0.5 && g.term.bottom - g.lastBottom < g.cellH &&
    g.rowRight <= g.term.right + 0.5 && g.term.right - g.rowRight < g.cellW;
}
export const sizeNote = (g) => `${g.columns}x${g.rows} cells of ${g.cellW.toFixed(2)}x${g.cellH.toFixed(2)} px`;
export const demoUrl = new URL("?demo", pageUrl).href;

// What a page downloads goes into the folder SMOKE_DOWNLOADS, where a part can read it. Without the
// folder nothing changes.
export async function keepDownloads(page) {
  if (!downloadsDir) return;
  await send("Browser.setDownloadBehavior", {
    behavior: "allow",
    browserContextId: page.browserContextId,
    downloadPath: downloadsDir,
    eventsEnabled: true,
  });
}
