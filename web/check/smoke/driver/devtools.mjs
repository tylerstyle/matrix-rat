// The connection to Chromium over the DevTools protocol: commands (`send`), events (`waitEvent`),
// and the listener that writes down every page's console and requests. Also the service worker,
// asked from here (`evalInWorker`). A single page has its own file, page.mjs.

import { consoleLines, DEBUG, results } from "./run.mjs";
import {
  leftRooms, mediaOf, networkLines, networkUrls, responses, roomOf, sanitizeNetworkPath, sessionOrigin,
  state,
} from "./network.mjs";

let ws = null;
// Before the first part. The browser is started by smoke.sh.
export async function connect() {
  const version = await (await fetch(`${DEBUG}/json/version`)).json();
  ws = new WebSocket(version.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    ws.onopen = resolve;
    ws.onerror = reject;
  });
  ws.onmessage = heard;
  await send("Target.setDiscoverTargets", { discover: true });
}
export const disconnect = () => ws.close();

let nextId = 1;
const pending = new Map();
export const eventListeners = [];

export function waitEvent(method, predicate = () => true, timeout = 10000) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      const i = eventListeners.indexOf(entry);
      if (i >= 0) eventListeners.splice(i, 1);
      reject(new Error(`timed out waiting for ${method}`));
    }, timeout);
    const entry = {
      method,
      predicate,
      resolve(params) {
        clearTimeout(timer);
        resolve(params);
      },
    };
    eventListeners.push(entry);
  });
}
function heard(message) {
  const data = JSON.parse(message.data);
  const mark = state.cut ? "[offline] " : "";
  const from = workers.has(data.sessionId) ? "[worker] " : "";
  if (data.id && pending.has(data.id)) {
    const { resolve, reject } = pending.get(data.id);
    pending.delete(data.id);
    data.error ? reject(new Error(data.error.message)) : resolve(data.result);
  } else if (data.method === "Runtime.consoleAPICalled") {
    const text = data.params.args.map((a) => a.value ?? a.description ?? "").join(" ");
    consoleLines.push(`${mark}${from}[${data.params.type}] ${text}`);
  } else if (data.method === "Runtime.exceptionThrown") {
    const details = data.params.exceptionDetails;
    consoleLines.push(`${mark}${from}[exception] ${details.text} ${details.exception?.description?.split("\n")[0] ?? ""}`);
  } else if (data.method === "Network.requestWillBeSent") {
    networkUrls.push(data.params.request.url);
  } else if (data.method === "Log.entryAdded") {
    // The page's own files only: their path says which one failed.
    const entry = data.params.entry;
    const url = entry.url;
    const pathname = url?.startsWith("http") ? new URL(url).pathname : "";
    if (entry.source === "network") {
      // Matrix API paths carry user, room, alias, event, session, device and media IDs: redact them.
      const shown = sanitizeNetworkPath(pathname);
      const media = sessionOrigin && pathname && new URL(url).origin === sessionOrigin ? mediaOf(pathname) : null;
      // Rooms are only compared here, at once, and never kept or printed.
      const room = roomOf(pathname);
      const left = room !== null && leftRooms.has(room);
      const after = results.at(-1)?.step ?? "the start";
      networkLines.push({ level: entry.level, text: entry.text, path: shown, offline: state.cut, media, left, after });
      consoleLines.push(`${mark}[network ${entry.level}] ${entry.text} (${shown})`);
    } else {
      consoleLines.push(`${mark}[browser ${entry.level}] ${entry.text}${pathname ? ` (${pathname})` : ""}`);
    }
  } else if (data.method === "Network.responseReceived") {
    const url = new URL(data.params.response.url);
    responses.push({ session: data.sessionId, origin: url.origin, path: url.pathname,
      fromWorker: data.params.response.fromServiceWorker === true });
  } else if (data.method === "ServiceWorker.workerErrorReported") {
    // The worker's own errors: its message and line only (the worker logs nothing).
    const error = data.params.errorMessage;
    const sriMark = state.expectSriRetry ? "[sri-retry] " : "";
    consoleLines.push(`${mark}${sriMark}[worker error] ${error.errorMessage} (line ${error.lineNumber})`);
  } else if (data.method === "ServiceWorker.workerVersionUpdated") {
    for (const version of data.params.versions) {
      const state = `${version.status}/${version.runningStatus}`;
      if (versionStates.get(version.versionId) !== state) {
        versionStates.set(version.versionId, state);
        workerLog.push(`version ${version.versionId}: ${state}`);
      }
    }
  } else if (data.method === "Target.targetCreated" && data.params.targetInfo.type === "service_worker") {
    // The service worker's own console and exceptions, as the pages'.
    const info = data.params.targetInfo;
    send("Target.attachToTarget", { targetId: info.targetId, flatten: true })
      .then(({ sessionId }) => {
        workers.add(sessionId);
        workerTargets.set(info.targetId, { sessionId, url: info.url, browserContextId: info.browserContextId });
        return send("Runtime.enable", {}, sessionId);
      })
      .catch(() => {});
  } else if (data.method === "Target.targetDestroyed") {
    const entry = workerTargets.get(data.params.targetId);
    if (entry) {
      workers.delete(entry.sessionId);
      workerTargets.delete(data.params.targetId);
    }
  }
  if (data.method) {
    for (let i = eventListeners.length - 1; i >= 0; i--) {
      const listener = eventListeners[i];
      if (listener.method === data.method && listener.predicate(data)) {
        eventListeners.splice(i, 1);
        listener.resolve(data.params);
      }
    }
  }
}
const workers = new Set();
const workerTargets = new Map();
export async function evalInWorker(browserContextId, urlPrefix, expression) {
  const matches = (entry) =>
    (!entry.browserContextId || entry.browserContextId === browserContextId) &&
    entry.url.startsWith(urlPrefix);
  let target = [...workerTargets.values()].find(matches);
  if (!target) {
    const { targetInfos } = await send("Target.getTargets");
    const found = targetInfos.find((t) => t.type === "service_worker" && matches(t));
    if (!found) throw new Error("service worker target not found");
    const { sessionId } = await send("Target.attachToTarget", { targetId: found.targetId, flatten: true });
    workers.add(sessionId);
    target = { sessionId, url: found.url, browserContextId: found.browserContextId };
    workerTargets.set(found.targetId, target);
    await send("Runtime.enable", {}, sessionId);
  }
  const r = await send("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true }, target.sessionId);
  if (r.exceptionDetails) throw new Error("worker evaluate failed");
  return r.result.value;
}
// The service worker's versions as DevTools reports them (ServiceWorker.enable), for when
// a check of the worker fails.
const versionStates = new Map();
export const workerLog = [];

export function send(method, params = {}, sessionId) {
  const id = nextId++;
  ws.send(JSON.stringify({ id, method, params, sessionId }));
  return new Promise((resolve, reject) => pending.set(id, { resolve, reject }));
}
