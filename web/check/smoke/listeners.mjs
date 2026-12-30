// The listeners that the app adds to the page as it starts: each of them once, with its options and
// in its order. For some the order matters (web/src/listen.rs says which), and no other check would
// notice one that is there twice. Whoever adds a listener in web/src/ adds it here too.

import { consoleLines, ok } from "./driver/run.mjs";
import { demoUrl, Page } from "./driver/page.mjs";

// Whose listener, then the kinds in the order they are added. "!" is one that says it is not passive
// (it may keep the browser from scrolling and zooming), "1" one that the browser takes off again
// after its first event.
const LISTENERS = `
window: resize
visualViewport: resize scroll
window: resize
document: keydown paste
#term: pointerdown pointermove pointerup pointercancel pointerleave mousedown
window: pointerup pointercancel
#term: touchend!
document: gesturestart! gesturechange! gestureend! touchstart! touchmove!
window: touchend touchcancel
#term: lostpointercapture contextmenu wheel!
(pointer: coarse): change
(resolution: 1dppx): change1
#field-text: pointerdown beforeinput input compositionstart compositionend focus blur select click
#field-line: pointerdown beforeinput input compositionstart compositionend focus blur select click
#field-secret: pointerdown beforeinput input compositionstart compositionend focus blur select click
#field-secret: pointerdown beforeinput input compositionstart compositionend focus blur select click
document: selectionchange pointerup
#field-send: pointerdown contextmenu
window: resize
visualViewport: resize scroll
window: focus blur
document: visibilitychange
window: pagehide pagehide popstate online offline pageshow beforeunload
(prefers-color-scheme: light): change
#file-picker: change cancel
document: dragenter dragover drop
document: freeze resume
(prefers-reduced-motion: reduce): change
audio: loadedmetadata durationchange playing pause timeupdate seeked ended error
#video-player: loadeddata playing pause timeupdate ended error
#video-close: click
#video-download: click
#video-overlay: pointerdown pointercancel click
window: resize
#video-player: webkitendfullscreen
document: fullscreenchange focusin
#emoji-overlay: pointerdown pointercancel click
#emoji-panel: mousedown pointerdown
#quick-react-pill: pointerdown
#emoji-panel: click
#quick-react-pill: click
#emoji-panel: wheel
#quick-react-pill: wheel
#emoji-close: click
#emoji-search: input
#emoji-overlay: keydown
#emoji-scroll: scroll click pointerover pointerleave
#emoji-tabs: click
#quick-react-pill: click
`;

// Run before a page's own scripts: writes down every listener that is added.
const WATCH = `(() => {
  const added = window.__mrListeners = [];
  const nameOf = (target) => {
    if (target === window) return "window";
    if (target === document) return "document";
    if (target === window.visualViewport) return "visualViewport";
    if (target instanceof MediaQueryList) return target.media;
    return target.id ? "#" + target.id : (target.localName ?? target.constructor.name);
  };
  const own = EventTarget.prototype.addEventListener;
  EventTarget.prototype.addEventListener = function (kind, handler, options) {
    const o = typeof options === "object" && options ? options : { capture: options };
    const marks = (o.passive === false ? "!" : "") + (o.passive ? "p" : "") + (o.once ? "1" : "") + (o.capture ? "c" : "");
    added.push(nameOf(this ?? window) + ": " + kind + marks);
    return own.call(this, kind, handler, options);
  };
})();`;

// Run before WATCH: a browser that refuses one of the listeners (what the emoji window does while the
// mouse is over a tile).
const REFUSED = "#emoji-scroll: pointerover";
const REFUSE = `(() => {
  const own = EventTarget.prototype.addEventListener;
  EventTarget.prototype.addEventListener = function (kind, ...rest) {
    if ("#" + this?.id + ": " + kind === "${REFUSED}") throw new TypeError("refused");
    return own.call(this, kind, ...rest);
  };
})();`;

const IPHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_2_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.2 Mobile/15E148 Safari/604.1";

const WANTED = LISTENERS.trim().split("\n").flatMap((line) => {
  const [whose, kinds] = line.split(/: (?=[^:]*$)/);
  return kinds.split(" ").map((kind) => `${whose}: ${kind}`);
});

export async function listeners() {
  const added = await listenersOfTheApp([WATCH]);
  const at = Array.from({ length: Math.max(added.length, WANTED.length) }, (_, i) => i)
    .find((i) => added[i] !== WANTED[i]);
  ok("every listener of the app is added once, with its options and in its order", at === undefined,
    at === undefined ? `${added.length}` : `number ${at + 1} is ${added[at] ?? "none"}, wanted ${WANTED[at] ?? "none"}; all: ${added.join(", ")}`);

  // An iPhone could take the focus from the text field for it (listen/pointers.rs).
  const onAnIphone = await listenersOfTheApp([WATCH], IPHONE);
  ok("on an iPhone the grid does not listen for the mouse, and all else is the same",
    onAnIphone.join() === added.filter((one) => one !== "#term: mousedown").join(),
    `${onAnIphone.length} of ${added.length}`);

  const said = () => consoleLines.filter((line) => line.includes("matrix-rat: a listener could not be added: pointerover")).length;
  const before = said();
  const asked = await listenersOfTheApp([REFUSE, WATCH]);
  ok("a listener that the browser refuses is named in the log, and the app goes on to the others",
    said() === before + 1 && asked.join() === added.join(),
    `said ${said() - before} times, ${asked.length} of ${added.length} asked for`);
}

// What the app adds as it starts in the demo, with `scripts` run before its own, in a browser that
// says that it is `userAgent`.
async function listenersOfTheApp(scripts, userAgent = null) {
  const page = await Page.open("listeners", null, 1280, 800);
  if (userAgent) await page.cmd("Emulation.setUserAgentOverride", { userAgent });
  for (const source of scripts) await page.cmd("Page.addScriptToEvaluateOnNewDocument", { source });
  await page.navigate(demoUrl);
  await page.waitText("Rooms");
  const all = await page.eval("window.__mrListeners");
  await page.close();
  // The app adds its own in one go: nothing of the page's start and nothing that comes later
  // (pictures, the service worker) is among them.
  return all.slice(all.indexOf(WANTED[0]), all.lastIndexOf(WANTED.at(-1)) + 1);
}
