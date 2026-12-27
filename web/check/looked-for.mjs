// The values that must not come out: a check notes them down as it goes (a password, a token,
// an id the server gave) and looks for them at its end, in the console lines of the pages and
// in the addresses they asked for. What is found is told by its kind, its length and the line
// it stood in, never by the value.

const KINDS = new Set([
  "password", "token", "passphrase", "store", "key",
  "user", "device", "room", "event", "session", "medium",
  // What people wrote, and how they called a room or a file.
  "text", "name",
  "host", "path",
]);

// A random value shorter than this stands in ordinary words every now and then: a group of
// four characters of a recovery key in one run of some hundreds.
const SHORTEST = 8;
// Shorter, and looked for all the same: the password of an account of the test server. It is
// the same in every run, and no word of the page's has it in it.
const SHORT_BUT_KNOWN = new Set(["bobpass"]);
// What can stand between two groups of a recovery key: nothing, a space, a new line, and what a
// list or an address makes of it (`","`, `+`, `%20`). No letter and no digit, so no word.
const BETWEEN = "(?:%[0-9A-Fa-f]{2}|[^0-9A-Za-z]){0,6}";

export class LookedFor {
  // Each value with its kind, how it can be written (texts, or a pattern), and whether an
  // address must not hold it either.
  #values = new Map();

  // In no console line and in no address.
  secret(kind, ...values) {
    this.#note(kind, true, values);
  }

  // In no console line. The addresses of the Matrix API name these: accounts, devices, rooms.
  named(kind, ...values) {
    this.#note(kind, false, values);
  }

  // A login as the page keeps it.
  kept(login) {
    this.secret("store", login?.store);
    this.secret("token", login?.tokens?.access, login?.tokens?.refresh);
    this.named("user", login?.user);
    this.named("device", login?.device);
  }

  // The server's answer to a login.
  answered(login) {
    this.secret("token", login?.access_token, login?.refresh_token);
    this.named("user", login?.user_id);
    this.named("device", login?.device_id);
  }

  // A recovery key, in groups of four characters: the whole of it, and every two groups next to
  // each other, whatever sign stands between them. One group alone is no use to anybody and is
  // met by chance.
  recoveryKey(key) {
    const groups = (key ?? "").split(/\s+/).filter(Boolean);
    this.secret("key", key, groups.join(""));
    for (let at = 1; at < groups.length; at++) {
      const two = groups.slice(at - 1, at + 1);
      const pattern = two.map((group) => group.replace(/[^0-9A-Za-z]/g, "\\$&")).join(BETWEEN);
      this.#values.set(two.join(""), { kind: "key", forms: [new RegExp(pattern, "g")], inAddresses: true });
    }
  }

  // How many there are.
  get size() {
    return this.#values.size;
  }

  // The kind and the length of each that chance can find.
  tooShort() {
    return [...this.#values]
      .filter(([value]) => value.length < SHORTEST && !SHORT_BUT_KNOWN.has(value))
      .map(([value, { kind }]) => `${kind}, ${value.length} characters`);
  }

  // `line` with "…" in the place of all that is looked for.
  masked(line) {
    let shown = "";
    let from = 0;
    for (const place of this.#places(line, () => true)) {
      shown += `${line.slice(from, place.start)}…`;
      from = place.end;
    }
    return shown + line.slice(from);
  }

  // What stands in the console lines, each with its line.
  inConsole(lines) {
    return this.#found(lines, () => true);
  }

  // What stands in the addresses, each with its address.
  inAddresses(addresses) {
    return this.#found(addresses, (one) => one.inAddresses);
  }

  #note(kind, inAddresses, values) {
    // (Without what was given: it may be the value.)
    if (!KINDS.has(kind)) throw new Error("a value to look for has to be noted with its kind first");
    for (const value of values) {
      if (!value) continue;
      const had = this.#values.get(value);
      // An address has a space, and much else, in another form. (It takes no half of a character.
      // `toWellFormed` would do, but Node 18 does not have it.)
      const whole = value.replace(/\p{Surrogate}/gu, "\ufffd");
      const forms = had?.forms ?? [...new Set([value, encodeURIComponent(whole)])];
      this.#values.set(value, { kind: had?.kind ?? kind, forms, inAddresses: inAddresses || !!had?.inAddresses });
    }
  }

  // Where the values stand in `line`, from its start to its end. Those that overlap are one
  // place, which has the kind and the length of the longest of them.
  #places(line, counts) {
    const places = [];
    for (const [value, one] of this.#values) {
      if (!counts(one)) continue;
      for (const form of one.forms) {
        if (form instanceof RegExp) {
          for (const { 0: text, index } of line.matchAll(form)) {
            places.push({ start: index, end: index + text.length, kind: one.kind, length: text.length });
          }
          continue;
        }
        for (let at = line.indexOf(form); at >= 0; at = line.indexOf(form, at + 1)) {
          places.push({ start: at, end: at + form.length, kind: one.kind, length: value.length });
        }
      }
    }
    places.sort((a, b) => a.start - b.start);
    const apart = [];
    for (const place of places) {
      const last = apart.at(-1);
      if (last && place.start < last.end) {
        last.end = Math.max(last.end, place.end);
        if (place.length > last.length) Object.assign(last, { kind: place.kind, length: place.length });
      } else {
        apart.push(place);
      }
    }
    return apart;
  }

  #found(lines, counts) {
    return lines.flatMap((line) =>
      this.#places(line, counts).map(({ kind, length }) => ({ kind, length, line: this.masked(line) })));
  }
}
