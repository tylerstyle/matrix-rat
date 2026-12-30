// Whether the browser checks (web/check) would start: finds in a second what a run says only when
// it has built the page. test_check_modules.py calls it, so it is part of the gate.
//
//   node --experimental-vm-modules --no-warnings web/tools/check_modules.mjs web/check
//
// Every file is read as Node reads it and joined to the files it imports, but no script is run: a
// mistake in the syntax, a file that is not there and a name that is not exported come out here.
// Also: a name that is imported and not used, an export that nobody imports, and a file that does
// something as soon as it is imported (a request, a timer, a line printed). Such work belongs into
// a function, or it runs with every part of the check. Only a script that nobody imports may start.
// Exit code 1 and a line for each fault.

import { spawnSync } from "node:child_process";
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import vm from "node:vm";

const folder = resolve(process.argv[2] ?? ".");
const paths = readdirSync(folder, { recursive: true }).map((name) => join(folder, name)).filter((path) => path.endsWith(".mjs")).sort();
const named = (path) => relative(folder, path);
const faults = new Set();
const finish = (names) => {
  for (const fault of faults) console.log(fault);
  console.log(`${paths.length} files, ${names} imported names, ${faults.size} faults`);
  process.exit(faults.size ? 1 : 0);
};

// What a file finds while it is only being imported: everything that acts says so.
const acts = (what) => function () { throw new Error(`does something when it is imported (${what})`); };
const page = "http://127.0.0.1:1/";
const quiet = vm.createContext({
  URL, URLSearchParams, TextEncoder, TextDecoder, Buffer,
  process: { argv: ["node", "check", page, "1", "", page], env: {}, exit: acts("process.exit"), on: acts("process.on") },
  console: { log: acts("console.log"), error: acts("console.error"), warn: acts("console.warn") },
  ...Object.fromEntries(["fetch", "WebSocket", "setTimeout", "setInterval", "setImmediate", "queueMicrotask"].map((name) => [name, acts(name)])),
});

// --- Each file by itself: its syntax, and the files it imports ---
const modules = new Map(); // path -> module
for (const path of paths) {
  try {
    modules.set(path, new vm.SourceTextModule(readFileSync(path, "utf8"), { identifier: path, context: quiet }));
  } catch (error) {
    // The error does not say where. `node --check` does, in its first line: "<file>:<line>".
    const said = spawnSync(process.execPath, ["--check", path], { encoding: "utf8" }).stderr;
    faults.add(`${named(path)}:${/:(\d+)$/m.exec(said)?.[1] ?? "?"}: ${error.message}`);
  }
}
// The names each file imports, as its `import { a, b as c } from "..."` lines have them. V8 says
// from which files there are imports, so that such a line inside a text for the page is none.
const imports = []; // { path, from, name, local }
for (const [path, module] of modules) {
  const target = (specifier) => (specifier.startsWith(".") ? join(dirname(path), specifier) : specifier);
  const specifiers = new Set(module.dependencySpecifiers);
  const read = new Set();
  const rest = readFileSync(path, "utf8").replace(/^import\b([^;"']*?)\bfrom ["']([^"']+)["'];$/gm, (line, names, specifier) => {
    if (!specifiers.has(specifier)) return line;
    read.add(specifier);
    const list = names.match(/\{([^}]*)\}/)?.[1].split(",").map((one) => one.trim()).filter(Boolean) ?? [names.trim()];
    for (const one of list) {
      const [name, local = name] = one.split(/\s+as\s+/);
      imports.push({ path, from: target(specifier), name, local });
    }
    return "";
  }).replace(/^\s*\/\/.*$/gm, ""); // A name in a comment is not used.
  for (const { local } of imports.filter((one) => one.path === path)) {
    if (!new RegExp(`(?<![\\w$])${local.replaceAll("$", "\\$")}(?![\\w$])`).test(rest)) faults.add(`${named(path)} imports ${local} and does not use it`);
  }
  for (const specifier of specifiers) {
    if (specifier.startsWith(".") && !paths.includes(target(specifier))) faults.add(`${named(path)} imports "${specifier}": there is no such file`);
    else if (!/^(\.|node:)/.test(specifier)) faults.add(`${named(path)} imports "${specifier}": no packages here`);
    else if (!read.has(specifier)) faults.add(`${named(path)}: the import of "${specifier}" is written in a way that is not looked at here`);
  }
}
if (faults.size) finish(imports.length);

// --- All of them joined: the names ---
// Node's own modules, as names that act when they are called.
const builtins = new Map();
for (const specifier of new Set(imports.map((one) => one.from).filter((from) => from.startsWith("node:")))) {
  const names = Object.keys(await import(specifier));
  const made = new vm.SyntheticModule(names, () => names.forEach((name) => made.setExport(name, acts(`${name} of ${specifier}`))),
    { identifier: specifier, context: quiet });
  builtins.set(specifier, made);
}
const joined = (specifier, from) => builtins.get(specifier) ?? modules.get(join(dirname(from.identifier), specifier));
for (const module of modules.values()) {
  if (module.status !== "unlinked") continue;
  try {
    await module.link(joined);
  } catch (error) {
    // "The requested module './x.mjs' does not provide an export named 'y'": who asks for it is not said.
    const [, , name] = /module '([^']+)' does not provide an export named '([^']+)'/.exec(error.message) ?? [];
    const askers = imports.filter((one) => one.name === name && error.message.includes(one.from.split("/").at(-1))).map((one) => named(one.path));
    faults.add(`${[...new Set(askers)].join(", ")}: ${error.message}`);
    finish(imports.length);
  }
}

// --- What is left over, and what begins by itself ---
for (const [path, module] of modules) {
  if (!imports.some((one) => one.from === path)) {
    if (dirname(path) !== folder) faults.add(`${named(path)} is imported by nobody`);
    continue; // A script of its own: it starts when it is called.
  }
  for (const name of Reflect.ownKeys(module.namespace).filter((one) => typeof one === "string")) {
    if (!imports.some((one) => one.from === path && one.name === name)) faults.add(`${named(path)} exports ${name}, which nobody imports`);
  }
  await module.evaluate().catch((error) => {
    // The first line of the stack that is in the folder. A file that imports it fails with it.
    const [, file, line] = error.stack.split("\n").map((one) => /(\/[^():]+\.mjs):(\d+):\d+\)?$/.exec(one)).find((at) => at && paths.includes(at[1])) ?? [];
    faults.add(`${named(file ?? path)}:${line ?? "?"}: ${error.message}`);
  });
}
finish(imports.length);
