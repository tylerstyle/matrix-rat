// Keeps what the browser says of its time zone, so that it is asked once and not for every message.
//
// The SDK puts dividers between the days of a chat, and asks jiff for the time zone for every message
// that is loaded, several times for each page of older ones. In the browser jiff asks `Intl` each
// time: it means to keep the answer for five minutes, but has no clock here to count them, and it
// throws the answer away, for our build leaves out the database to look a zone's name up in. With
// 1,500 messages loaded a phone stood still for more than a second at every page.
//
// - Kept for five minutes, as jiff would: who travels gets a new answer without a reload.
// - Only for who names neither a locale nor an option. Everybody else gets the browser's own.
// - Nothing that the app shows depends on it: its dates and times come from the browser's `Date`
//   (`engine/src/time.rs`), and it draws dividers of its own.
//
// When it can go: docs/developers/SDK-WORKAROUNDS.md. tools/post_build.py puts it into the page's
// loader, ahead of the app.
(() => {
  const KEPT_FOR = 5 * 60 * 1000;
  let kept = null;
  let since = 0;

  // `[]` and `{}` are what comes from Rust where it names nothing.
  const namesNothing = (locales, options) =>
    (locales === undefined || (Array.isArray(locales) && locales.length === 0)) &&
    (options === undefined ||
      (options !== null && Object.getPrototypeOf(options) === Object.prototype && Reflect.ownKeys(options).length === 0));

  const format = new Proxy(Intl.DateTimeFormat, {
    construct(own, asked, by) {
      if (by !== format || !namesNothing(asked[0], asked[1])) return Reflect.construct(own, asked, by);
      const now = performance.now();
      if (kept === null || now - since >= KEPT_FOR) {
        kept = new own();
        since = now;
        // Its options as well: they take the browser a tenth of the time, but were asked for as often.
        const options = kept.resolvedOptions();
        Object.defineProperty(kept, "resolvedOptions", { value: () => ({ ...options }) });
      }
      return kept;
    },
  });
  // Where an extension of the browser's has locked it, it stays as it is, and the page starts.
  Reflect.set(Intl, "DateTimeFormat", format);
})();
