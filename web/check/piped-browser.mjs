// A headless Chromium of one's own, driven over its debugging protocol as by smoke.mjs, but
// through a pipe: that needs no port, and no WebSocket, which Node 18 does not have.
import { spawn } from "node:child_process";

export class Browser {
  // What the page's console says.
  lines = [];
  #process;
  #gone;
  #session;
  #next = 1;
  #asked = new Map();
  #loads = new Map();
  #broken;

  constructor(profile) {
    const flags = ["--headless=new", "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage"];
    flags.push("--remote-debugging-pipe", `--user-data-dir=${profile}`, "about:blank");
    // (It reads what it is asked from descriptor 3, and answers on 4. `detached`: with all that
    // it starts it is a process group of its own, which `end` ends as one. What it puts into the
    // temp folder goes with the profile.)
    const stdio = ["ignore", "ignore", "ignore", "pipe", "pipe"];
    const env = { ...process.env, TMPDIR: profile };
    this.#process = spawn("chromium", flags, { stdio, env, detached: true });
    // Rejects once nothing more is to be expected; never as long as all is well.
    this.#broken = new Promise((_, reject) => {
      this.fail = (why) => reject(new Error(why));
    });
    this.#broken.catch(() => {});
    this.#gone = new Promise((done) => {
      this.#process.on("exit", done).on("error", done);
    });
    this.#process.on("error", () => this.fail("no browser: chromium did not start"));
    this.#process.on("exit", () => this.fail("the browser ended"));
    const [, , , asks, answers] = this.#process.stdio;
    asks.on("error", () => this.fail("the browser does not listen"));
    answers.on("error", () => this.fail("the browser cannot be heard"));
    answers.on("close", () => this.fail("the browser says no more"));
    let rest = Buffer.alloc(0);
    answers.on("data", (piece) => {
      rest = Buffer.concat([rest, piece]);
      for (let end = rest.indexOf(0); end >= 0; end = rest.indexOf(0)) {
        try {
          this.#hear(JSON.parse(rest.subarray(0, end).toString()));
        } catch {
          this.fail("the browser said what cannot be read");
        }
        rest = rest.subarray(end + 1);
      }
    });
  }

  #hear({ id, method, params, result, error }) {
    if (id) {
      const asked = this.#asked.get(id);
      this.#asked.delete(id);
      if (error) asked?.reject(new Error(`the browser refused: ${error.message}`));
      else asked?.resolve(result);
    } else if (method === "Page.lifecycleEvent") {
      if (params.name === "load") this.#load(params.loaderId).done();
    } else if (method === "Runtime.consoleAPICalled") {
      this.lines.push(params.args.map((one) => one.value ?? one.description ?? "").join(" "));
    } else if (method === "Log.entryAdded") {
      this.lines.push(params.entry.text);
    } else if (method === "Runtime.exceptionThrown") {
      // (A panic ends the module: no promise of it settles any more.)
      const thrown = params.exceptionDetails;
      this.lines.push(thrown.exception?.description ?? thrown.text);
      this.fail("the page failed, see its console");
    }
  }

  #ask(method, params = {}) {
    const id = this.#next++;
    const answer = new Promise((resolve, reject) => this.#asked.set(id, { resolve, reject }));
    const sessionId = this.#session;
    this.#process.stdio[3].write(`${JSON.stringify({ id, method, params, sessionId })}\0`);
    return Promise.race([answer, this.#broken]);
  }

  // One load of a page. Each has a loader of its own, so that none is taken for another's.
  #load(loader) {
    if (!this.#loads.has(loader)) {
      const load = {};
      load.over = new Promise((done) => {
        load.done = done;
      });
      this.#loads.set(loader, load);
    }
    return this.#loads.get(loader);
  }

  // Loads the page at `url`, anew if it is there already.
  async open(url) {
    if (!this.#session) {
      const { targetId } = await this.#ask("Target.createTarget", { url: "about:blank" });
      const attached = await this.#ask("Target.attachToTarget", { targetId, flatten: true });
      this.#session = attached.sessionId;
      for (const part of ["Page", "Runtime", "Log"]) await this.#ask(`${part}.enable`);
      await this.#ask("Page.setLifecycleEventsEnabled", { enabled: true });
    }
    const { loaderId, errorText } = await this.#ask("Page.navigate", { url });
    if (errorText) throw new Error(`the page did not open: ${errorText}`);
    await Promise.race([this.#load(loaderId).over, this.#broken]);
  }

  // What `expression` resolves to (`ok`), or rejects with.
  async evaluate(expression) {
    const how = { expression, awaitPromise: true, returnByValue: true };
    const { result, exceptionDetails: thrown } = await this.#ask("Runtime.evaluate", how);
    const value = thrown ? (thrown.exception?.value ?? thrown.exception?.description) : result.value;
    return { ok: !thrown, value };
  }

  // Ends it, whatever it is busy with (its profile is thrown away, so nothing has to be saved).
  async end() {
    const { pid } = this.#process;
    if (pid === undefined) return;
    try {
      process.kill(-pid, "SIGKILL");
    } catch {
      // All of it has ended by itself.
    }
    await this.#gone;
  }
}
