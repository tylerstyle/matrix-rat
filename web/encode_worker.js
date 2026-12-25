"use strict";

self.onmessage = async (event) => {
  const data = event && event.data;
  if (!data || typeof data !== "object") return;
  const { id, bitmap, mime, quality, maxBytes } = data;
  let bitmapClosed = false;
  const closeBitmap = () => {
    if (bitmapClosed) return;
    bitmapClosed = true;
    if (bitmap && typeof bitmap.close === "function") {
      try {
        bitmap.close();
      } catch (_) {}
    }
  };
  let canvas = null;
  const clearCanvas = () => {
    if (!canvas) return;
    const c = canvas;
    canvas = null;
    try {
      c.width = 0;
      c.height = 0;
    } catch (_) {}
  };
  if (
    typeof OffscreenCanvas === "undefined" ||
    typeof OffscreenCanvas.prototype.convertToBlob !== "function"
  ) {
    closeBitmap();
    self.postMessage({ id, status: "unsupported" });
    return;
  }
  if (
    !bitmap ||
    typeof bitmap.width !== "number" ||
    typeof bitmap.height !== "number" ||
    !Number.isFinite(bitmap.width) ||
    !Number.isFinite(bitmap.height) ||
    bitmap.width <= 0 ||
    bitmap.height <= 0 ||
    typeof mime !== "string" ||
    !mime ||
    typeof maxBytes !== "number" ||
    !Number.isFinite(maxBytes) ||
    maxBytes < 0
  ) {
    closeBitmap();
    self.postMessage({ id, status: "error" });
    return;
  }
  try {
    canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
    const ctx = canvas.getContext("2d");
    if (!ctx) {
      closeBitmap();
      clearCanvas();
      self.postMessage({ id, status: "unsupported" });
      return;
    }
    ctx.drawImage(bitmap, 0, 0);
    closeBitmap();
    const lowerMime = mime.toLowerCase();
    const opts = { type: mime };
    if (
      (lowerMime === "image/jpeg" || lowerMime === "image/webp") &&
      typeof quality === "number" &&
      Number.isFinite(quality)
    ) {
      opts.quality = quality;
    }
    const blob = await canvas.convertToBlob(opts);
    clearCanvas();
    if (!blob || !(blob.size > 0)) {
      self.postMessage({ id, status: "error" });
      return;
    }
    if (blob.type && blob.type.toLowerCase() !== lowerMime) {
      self.postMessage({ id, status: "error" });
      return;
    }
    if (blob.size > maxBytes) {
      self.postMessage({ id, status: "oversized" });
      return;
    }
    const buf = await blob.arrayBuffer();
    if (buf.byteLength > maxBytes) {
      self.postMessage({ id, status: "oversized" });
      return;
    }
    self.postMessage({ id, status: "ok", buf }, [buf]);
  } catch (_) {
    closeBitmap();
    clearCanvas();
    self.postMessage({ id, status: "error" });
  }
};
