import init, * as bindings from '/matrix-rat/matrix-rat-web-46269e8c59aa4432.js';
const wasm = await init({ module_or_path: '/matrix-rat/matrix-rat-web-46269e8c59aa4432_bg.wasm' });


window.wasmBindings = bindings;


dispatchEvent(new CustomEvent("TrunkApplicationStarted", {detail: {wasm}}));
