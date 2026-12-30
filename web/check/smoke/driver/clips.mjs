// Videos that the check makes itself: a page paints a canvas and the browser records it, so that
// neither a file of somebody's nor another program is needed.

// A WebM recorded in `page`: `paint`, the text of a function `(ctx, frame) => …`, paints each of
// the `frames`, `pause` ms apart.
export async function recordClip(page, { width, height, frames, pause, paint }) {
  const recorded = await page.eval(`(async () => {
    const canvas = document.createElement("canvas");
    canvas.width = ${width};
    canvas.height = ${height};
    const ctx = canvas.getContext("2d");
    const paint = ${paint};
    paint(ctx, 0);
    const stream = canvas.captureStream(15);
    const vp8 = "video/webm;codecs=vp8";
    const recorder = new MediaRecorder(stream, { mimeType: MediaRecorder.isTypeSupported(vp8) ? vp8 : "video/webm" });
    const chunks = [];
    recorder.ondataavailable = (e) => { if (e.data && e.data.size > 0) chunks.push(e.data); };
    const stopped = new Promise((resolve) => { recorder.onstop = resolve; });
    recorder.start();
    for (let frame = 1; frame <= ${frames}; frame++) {
      await new Promise((r) => setTimeout(r, ${pause}));
      paint(ctx, frame);
    }
    recorder.stop();
    await stopped;
    stream.getTracks().forEach((t) => t.stop());
    let bin = "";
    for (const byte of new Uint8Array(await new Blob(chunks).arrayBuffer())) bin += String.fromCharCode(byte);
    return btoa(bin);
  })()`);
  return Buffer.from(recorded || "", "base64");
}
