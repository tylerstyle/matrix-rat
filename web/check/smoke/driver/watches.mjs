// Scripts put into a page before it loads (`Page.addScriptToEvaluateOnNewDocument`), which keep
// what more than one part wants to know of it. The syncs of a page are in syncs.mjs.

// The WebAssembly memories the page makes. They never shrink, so their size is the most the app
// ever held. In the page: `__wasmBytes()`.
export const WATCH_WASM = `(() => {
  const memories = [];
  const Memory = WebAssembly.Memory;
  function TrackedMemory(desc) {
    const memory = new Memory(desc);
    memories.push(memory);
    return memory;
  }
  TrackedMemory.prototype = Memory.prototype;
  WebAssembly.Memory = TrackedMemory;
  const keep = (result) => {
    const memory = (result?.instance ?? result)?.exports?.memory;
    if (memory instanceof Memory && !memories.includes(memory)) memories.push(memory);
    return result;
  };
  for (const name of ["instantiate", "instantiateStreaming"]) {
    const instantiate = WebAssembly[name];
    if (instantiate) WebAssembly[name] = function () { return instantiate.apply(this, arguments).then(keep); };
  }
  window.__wasmBytes = () => memories.reduce((most, memory) => Math.max(most, memory.buffer.byteLength), 0);
})();`;
export const wasmBytes = (page) => page.eval("window.__wasmBytes?.() ?? 0");

// The addresses (blob:) the page gives to files it holds, with their types, and those it takes
// back. In the page: `__blobUrls`.
export const WATCH_BLOB_URLS = `(() => {
  const log = window.__blobUrls = { created: [], revoked: [] };
  const create = URL.createObjectURL;
  URL.createObjectURL = function (object) {
    const url = create.call(URL, object);
    log.created.push({ url, type: (object && object.type) || "" });
    return url;
  };
  const revoke = URL.revokeObjectURL;
  URL.revokeObjectURL = function (url) {
    log.revoked.push(url);
    return revoke.call(URL, url);
  };
})();`;
