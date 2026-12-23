// Runs before the page is painted for the first time, long before the app does: gives the
// page the colours of the theme the app will start with, which it kept at its last start
// (page.rs, kept_colors). Without them style.css follows the system's dark or light mode,
// and the page would load dark for a light theme on a dark system, or the other way round.
//
// A classic script that blocks: a module or a deferred one would run after the first paint.
// tools/post_build.py gives it a name with its hash and puts it into the page's head. What
// is kept is only colours; anything else in its place is not used.
(() => {
  "use strict";
  // In the order they are kept in.
  const NAMES = [
    "--mr-bg",
    "--mr-surface",
    "--mr-surface-high",
    "--mr-fg",
    "--mr-muted",
    "--mr-outline",
    "--mr-primary",
    "--mr-on-primary",
    "--mr-accent",
  ];
  const KEPT = /^(?:dark|light|-)(?: (?:#[0-9a-f]{6}|-)){9}$/;
  try {
    const light = matchMedia("(prefers-color-scheme: light)").matches;
    const kept = localStorage.getItem(light ? "mr.page_colors.light" : "mr.page_colors.dark");
    if (typeof kept !== "string" || !KEPT.test(kept)) return;
    const [look, ...colors] = kept.split(" ");
    const style = document.documentElement.style;
    NAMES.forEach((name, at) => {
      if (colors[at] !== "-") style.setProperty(name, colors[at]);
    });
    if (look !== "-") style.setProperty("color-scheme", look);
    // The browser's own bars, as dom.rs (apply_page_colors) colours them.
    const bars = colors[0] !== "-" ? colors[0] : colors[1];
    if (bars === "-") return;
    for (const id of ["theme-color-dark", "theme-color-light"]) {
      const meta = document.getElementById(id);
      if (meta) meta.setAttribute("content", bars);
    }
  } catch (_) {
    // No storage, or none allowed: the page starts in the system's colours.
  }
})();
