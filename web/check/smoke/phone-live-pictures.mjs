// A phone with a real account: emoji and pictures.

import { info, ok, sleep } from "./driver/run.mjs";
import { GRID } from "./driver/page.mjs";
import { sendMessage, upload } from "./driver/server.mjs";
import { openPaletteAndPick, pollEval, setPhoneMetrics, touchId } from "./driver/phone.mjs";
import { borderedPng, gif } from "./driver/images.mjs";

// The emoji window over a real photo.
export async function emojiSheetOverPhoto({ aPage, bTmp, alphaId }) {
  // An emoji with a skin tone that the font has no picture for is drawn as two, the emoji and a
  // patch of colour, and the sheet leaves it out. Which ones those are depends on the font of the
  // machine. Sequences of several emoji are not looked at: some fonts draw those wider than one.
  const UNCOMPOSED = `
    const pen = document.createElement('canvas').getContext('2d');
    pen.font = '20px ' + getComputedStyle(cells[0] ?? document.body).fontFamily;
    const single = pen.measureText('\\u{1F600}').width;
    const uncomposed = (txt) => single > 0 && /[\\u{1F3FB}-\\u{1F3FF}]/u.test(txt) && !txt.includes('\\u{200D}')
      && pen.measureText(txt).width > single * 1.5;`;
  info("phone-live: the emoji window");
  const photoPng = borderedPng(64, 64, [36, 130, 224, 255], [240, 200, 64, 255]);
  const photoMxc = await upload(bTmp.access_token, "phone_photo.png", photoPng, "image/png");
  const photoSend = photoMxc ? await sendMessage(bTmp.access_token, alphaId, {
    msgtype: "m.image",
    body: "phone_photo.png",
    url: photoMxc,
    info: { w: 64, h: 64, mimetype: "image/png", size: photoPng.length },
  }) : { ok: false };
  const photoCanvasReady = await pollEval(() => aPage.eval(`(() => {
    return [...document.querySelectorAll('#avatars canvas.mr-picture')]
      .some((c) => !c.classList.contains('mr-picture-viewer') && !c.hidden && c.width > 0 && c.height > 0);
  })()`), 25000, 150);

  // Open emoji picker sheet (Alt-E) over the live photo.
  await aPage.key("e", "KeyE", 69, 1);
  const sheetState = await pollEval(() => aPage.eval(`(() => {
    const ov = document.getElementById('emoji-overlay');
    const s = document.getElementById('emoji-search');
    const cell = ov?.querySelector('.mr-ep-cell');
    const tabs = document.getElementById('emoji-tabs');
    const tabBtns = tabs ? [...tabs.querySelectorAll('.mr-ep-tab')] : [];
    const lastTab = tabBtns.at(-1);
    const tabsRect = tabs?.getBoundingClientRect();
    const lastTabRect = lastTab?.getBoundingClientRect();
    const photoVisible = [...document.querySelectorAll('#avatars canvas.mr-picture')]
      .some((c) => !c.classList.contains('mr-picture-viewer') && !c.hidden && c.width > 0 && c.height > 0);
    const bd = document.getElementById('backdrop');
    const bdList = bd && !bd.hidden
      ? [...bd.querySelectorAll('.mr-backdrop-rect')].filter((el) => !el.hidden).map((el) => {
          const br = el.getBoundingClientRect();
          return [Math.round(br.left), Math.round(br.top), Math.round(br.width), Math.round(br.height)];
        })
      : [];
    const bdRects = bdList.length;
    const cells = ov ? [...ov.querySelectorAll('.mr-ep-cell')] : [];
    ${UNCOMPOSED}
    const badGlyphs = cells.filter((el) => {
      const txt = (el.textContent || '').trim();
      return !txt || uncomposed(txt);
    }).length;
    if (!ov || ov.hidden || !ov.classList.contains('mr-ep-sheet') || !cell) return null;
    return {
      open: true,
      sheet: true,
      searchFocused: document.activeElement === s,
      photoVisible,
      bdRects,
      bdList,
      cellUserSelect: getComputedStyle(cell).userSelect,
      tabsCount: tabBtns.length,
      tabsScrollW: tabs ? tabs.scrollWidth : -1,
      tabsClientW: tabs ? tabs.clientWidth : -1,
      lastTabFits: !!tabsRect && !!lastTabRect && lastTabRect.right <= tabsRect.right + 0.5,
      cellCount: cells.length,
      badGlyphs,
    };
  })()`), 10000, 100);

  // At narrow portrait 320x800, verify all 9 emoji sheet tabs fit without clipping the flags tab.
  // On headless hosts with narrower fallback emoji glyphs than Android's color emoji font,
  // 0ba1003a's unshrunk tabs can still fit at 320px; with wider color emoji glyphs they clip.
  await setPhoneMetrics(aPage, 320, 800);
  const narrowTabFit = await pollEval(() => aPage.eval(`(() => {
    const tabs = document.getElementById('emoji-tabs');
    const tabBtns = tabs ? [...tabs.querySelectorAll('.mr-ep-tab')] : [];
    const lastTab = tabBtns.at(-1);
    const tabsRect = tabs?.getBoundingClientRect();
    const lastTabRect = lastTab?.getBoundingClientRect();
    if (!tabs || !tabsRect || !lastTabRect || tabBtns.length === 0) return null;
    return {
      tabsCount: tabBtns.length,
      tabsScrollW: tabs.scrollWidth,
      tabsClientW: tabs.clientWidth,
      lastTabFits: lastTabRect.right <= tabsRect.right + 0.5,
    };
  })()`), 6000, 100);

  // Rotate to sideways 844x390 and inspect compact landscape grid.
  await setPhoneMetrics(aPage, 844, 390);
  const landState = await pollEval(() => aPage.eval(`(() => {
    const grid = document.querySelector('#emoji-overlay .mr-ep-grid');
    const sc = document.getElementById('emoji-scroll');
    const cells = grid ? [...grid.querySelectorAll('.mr-ep-cell')] : [];
    if (!grid || !sc || cells.length === 0) return null;
    const firstRect = cells[0].getBoundingClientRect();
    const cols = cells.filter((c) => Math.abs(c.getBoundingClientRect().top - firstRect.top) < 2).length;
    if (cols < 10) return null;
    return { cols, cellW: firstRect.width, cellH: firstRect.height, scrollH: sc.clientHeight };
  })()`), 8000, 100);
  if (!landState) {
    info(`[phone-a] landState=null: ${await aPage.eval("JSON.stringify({ iw: innerWidth, ih: innerHeight, ovHidden: document.getElementById('emoji-overlay')?.hidden, sheet: document.getElementById('emoji-overlay')?.classList.contains('mr-ep-sheet') })")}`);
  }

  // Scroll down via Animals tab, close, reopen, verify scrollTop === 0 & first tab active.
  await aPage.eval(`(() => {
    const tabs = [...document.querySelectorAll('#emoji-tabs .mr-ep-tab')];
    const target = tabs.find((b) => (b.getAttribute('aria-label') || '').includes('Animals')) || tabs[3];
    if (target) target.click();
  })()`);
  await sleep(150);
  const scrolledTop = await aPage.eval("document.getElementById('emoji-scroll')?.scrollTop ?? -1");
  await aPage.eval("document.getElementById('emoji-close')?.click()");
  await pollEval(() => aPage.eval("document.getElementById('emoji-overlay')?.hidden === true"), 3000, 50);
  await setPhoneMetrics(aPage, 390, 844);
  await aPage.key("e", "KeyE", 69, 1);
  const reopenState = await pollEval(() => aPage.eval(`(() => {
    const ov = document.getElementById('emoji-overlay');
    const sc = document.getElementById('emoji-scroll');
    const first = document.querySelector('#emoji-tabs .mr-ep-tab');
    if (!ov || ov.hidden) return null;
    return {
      scrollTop: sc ? sc.scrollTop : -1,
      firstActive: !!first && first.classList.contains('active') && first.getAttribute('aria-selected') === 'true',
    };
  })()`), 6000, 100);
  await aPage.eval("document.getElementById('emoji-close')?.click()");
  await pollEval(() => aPage.eval("document.getElementById('emoji-overlay')?.hidden === true"), 3000, 50);

  // Switch Skin tone via Palette (cycles Default -> Light immediately with toast),
  // verify emoji sheet renders cleanly with no empty and no uncomposed
  // skin-tone boxes, then restore Default via Settings (ArrowLeft).
  const skinOpened = await openPaletteAndPick(aPage, "Skin tone", "Skin tone", true);
  const skinSwitched = skinOpened && await aPage.waitText("Light", 4000);
  await aPage.key("e", "KeyE", 69, 1);
  const tonedCheck = await pollEval(() => aPage.eval(`(() => {
    const ov = document.getElementById('emoji-overlay');
    if (!ov || ov.hidden) return null;
    const cells = [...ov.querySelectorAll('.mr-ep-cell')];
    if (cells.length === 0) return null;
    ${UNCOMPOSED}
    const badGlyphs = cells.filter((el) => {
      const txt = (el.textContent || '').trim();
      return !txt || uncomposed(txt);
    }).length;
    const hasToned = cells.some((el) => /[\\u{1F3FB}-\\u{1F3FF}]/u.test(el.textContent || ''));
    return { total: cells.length, badGlyphs, hasToned };
  })()`), 8000, 100);
  await aPage.eval("document.getElementById('emoji-close')?.click()");
  await sleep(120);
  // Restore Default skin tone cleanly via the remaining 5 palette steps.
  if (skinSwitched) {
    for (let i = 0; i < 5; i++) {
      await openPaletteAndPick(aPage, "Skin tone", "Skin tone", true);
      await sleep(80);
    }
    await aPage.waitText("Default", 4000);
  }
  ok("phone-live F3/F4/F5/F11/F12: live emoji sheet over photo keeps photo visible, tabs fit, selection off, skin tone clean, landscape compact, reopen resets scroll",
    photoSend.ok && !!photoCanvasReady && !!sheetState &&
    !sheetState.searchFocused && sheetState.photoVisible && sheetState.bdRects <= 4 &&
    sheetState.cellUserSelect === "none" && sheetState.tabsCount > 0 &&
    sheetState.tabsScrollW <= sheetState.tabsClientW + 1 && sheetState.lastTabFits &&
    !!narrowTabFit && narrowTabFit.tabsScrollW <= narrowTabFit.tabsClientW + 1 && narrowTabFit.lastTabFits &&
    sheetState.cellCount > 0 && sheetState.badGlyphs === 0 &&
    !!landState && landState.cols >= 10 &&
    landState.cellW > 0 && landState.cellW <= 64 &&
    landState.cellH > 0 && landState.cellH <= 64 &&
    landState.scrollH >= landState.cellH * 1.9 &&
    scrolledTop > 0 && !!reopenState && reopenState.scrollTop === 0 && reopenState.firstActive &&
    skinSwitched && !!tonedCheck && tonedCheck.badGlyphs === 0 && tonedCheck.hasToned,
    JSON.stringify({ photoSend: photoSend.status, photoCanvasReady, sheetState, narrowTabFit, landState, scrolledTop, reopenState, skinSwitched, tonedCheck }));
}

// The animated and the still pictures that lie over the grid now.
const animState = (p) => p.eval(`(() => {
  const anims = [...document.querySelectorAll("#avatars .mr-picture-anim")].map((el) => {
    const img = el.querySelector("img.mr-picture-anim-img");
    const r = el.getBoundingClientRect();
    return {
      viewer: el.classList.contains("mr-picture-viewer"),
      src: img ? img.src : "",
      complete: !!img && img.complete,
      naturalWidth: img ? img.naturalWidth : 0,
      rect: { x: r.left, y: r.top, w: r.width, h: r.height },
    };
  });
  const canvases = [...document.querySelectorAll("#avatars canvas.mr-picture")].map((c) => {
    const r = c.getBoundingClientRect();
    return {
      viewer: c.classList.contains("mr-picture-viewer"),
      w: c.width,
      h: c.height,
      hidden: c.hidden,
      rect: { x: r.left, y: r.top, w: r.width, h: r.height },
    };
  });
  return { anims, canvases };
})()`);

// A big emoji beside the menu of its message, and an animated picture in the viewer.
export async function bigEmojiAndAnimation({ aPage, bTmp, alphaId }) {
  info("phone-live: a big emoji and an animated picture");
  const gifBuf = gif(16, 16, [[0, 0, 0], [220, 48, 48], [48, 180, 220], [255, 255, 255]], [1, 2]);
  const gifMxc = await upload(bTmp.access_token, "phone_anim.gif", gifBuf, "image/gif");
  const jumboSend = await sendMessage(bTmp.access_token, alphaId, { msgtype: "m.text", body: "🎉" });
  const gifSend = gifMxc ? await sendMessage(bTmp.access_token, alphaId, {
    msgtype: "m.image",
    body: "phone_anim.gif",
    url: gifMxc,
    info: { w: 16, h: 16, mimetype: "image/gif", size: gifBuf.length },
  }) : { ok: false };

  const readLiveJumbo = () => aPage.eval(`(() => {
    const g = ${GRID}; if (!g) return null;
    return [...document.querySelectorAll('#avatars .mr-jumbo')].filter((el) => !el.hidden).map((el) => {
      const v = (name) => Number(el.style.getPropertyValue(name));
      const [x, y, w, h, skip, total] = ['x', 'y', 'w', 'h', 'skip', 'total-h'].map((n) => v('--mr-av-' + n));
      const first = g.children[y]?.children[x]?.getBoundingClientRect();
      const last = g.children[y + h - 1]?.children[x + w - 1]?.getBoundingClientRect();
      if (!first || !last) return { text: el.textContent, off: 99, fits: false };
      const box = el.getBoundingClientRect();
      const row = box.height / total;
      const cs = getComputedStyle(el);
      return {
        text: el.textContent,
        off: Math.max(Math.abs(box.left - first.left), Math.abs(box.right - last.right),
          Math.abs(box.top + skip * row - first.top), Math.abs(box.top + (skip + h) * row - last.bottom)),
        fits: el.scrollWidth <= el.clientWidth + 1 && parseFloat(cs.fontSize) > 1.5 * row,
        x: (first.left + last.right) / 2,
        y: (first.top + last.bottom) / 2,
      };
    });
  })()`);
  const jumboReady = await pollEval(async () => {
    const list = await readLiveJumbo();
    return Array.isArray(list) && list.some((e) => e.text === "🎉" && e.off < 1.5 && e.fits) ? list : null;
  }, 20000, 150);
  let menuOpen = false;
  let beside = null;
  let jumboClip = "";
  if (jumboReady) {
    const j = jumboReady.find((e) => e.text === "🎉");
    await aPage.longPress(j.x, j.y, 600, touchId());
    menuOpen = await aPage.waitText("Copy text", 6000);
    await sleep(120);
    beside = await readLiveJumbo();
    jumboClip = await aPage.eval("getComputedStyle(document.getElementById('avatars')).clipPath");
    await aPage.key("Escape", "Escape", 27);
    await aPage.waitGone("Copy text", 5000);
  }

  const inlineGif = await pollEval(async () => {
    const st = await animState(aPage);
    return st.anims.find((a) => !a.viewer && a.src.startsWith("blob:") && a.complete && a.naturalWidth > 0) ?? null;
  }, 25000, 150);
  let viewerGif = null;
  let pausedInPal = false;
  let resumedAfterPal = false;
  if (inlineGif) {
    const r = inlineGif.rect;
    const hitGif = await aPage.eval(`document.elementFromPoint(${r.x + r.w / 2}, ${r.y + r.h / 2})?.tagName || ''`);
    await aPage.tap(r.x + r.w / 2, r.y + r.h / 2, touchId());
    viewerGif = await pollEval(async () => {
      const st = await animState(aPage);
      return st.anims.find((a) => a.viewer && a.src.startsWith("blob:") && a.complete && a.naturalWidth > 0) ?? null;
    }, 10000, 150);
    if (!viewerGif) {
      await aPage.click(r.x + r.w / 2, r.y + r.h / 2);
      const clickViewer = !!(await pollEval(async () => {
        const st = await animState(aPage);
        return st.anims.find((a) => a.viewer && a.src.startsWith("blob:") && a.complete && a.naturalWidth > 0) ?? null;
      }, 4000, 150));
      if (clickViewer) {
        await aPage.key("Escape", "Escape", 27);
        await sleep(150);
      }
      const afterTap = await animState(aPage);
      info(`[phone-a] GIF tap did not open viewer (clickViewer=${clickViewer}): rect=${JSON.stringify(r)} hit=${hitGif} anims=${JSON.stringify(afterTap.anims)} canvases=${afterTap.canvases.length} top=${JSON.stringify((await aPage.text()).split("\n").slice(0, 3))}`);
    }
    if (viewerGif) {
      await aPage.pressBar("palette", touchId());
      const palOverGif = await aPage.waitText("Command palette", 6000);
      pausedInPal = palOverGif && !!(await pollEval(async () => {
        const st = await animState(aPage);
        return st.anims.length === 0;
      }, 6000, 100));
      await aPage.key("Escape", "Escape", 27);
      await aPage.waitGone("Command palette", 6000);
      resumedAfterPal = !!(await pollEval(async () => {
        const st = await animState(aPage);
        return st.anims.some((a) => a.viewer && a.src.startsWith("blob:") && a.complete && a.naturalWidth > 0);
      }, 8000, 150));
      await aPage.key("Escape", "Escape", 27);
      await sleep(150);
    }
  }
  ok("phone-live F6/F7: big emoji stays jumbo beside context menu, and animated GIF plays in viewer, pauses under palette, and resumes",
    jumboSend.ok && gifSend.ok && !!jumboReady && menuOpen &&
    Array.isArray(beside) && beside.some((e) => e.text === "🎉" && e.off < 1.5 && e.fits) &&
    String(jumboClip).startsWith("path(") &&
    !!inlineGif && !!viewerGif && pausedInPal && resumedAfterPal,
    JSON.stringify({ jumboReady: !!jumboReady, menuOpen, besideCount: beside?.length ?? 0, clip: String(jumboClip).slice(0, 32), inlineGif: !!inlineGif, viewerGif: !!viewerGif, pausedInPal, resumedAfterPal }));
}
