// A file as a client sends it into an encrypted room: the server gets it encrypted, and the
// message has the key.

import { createCipheriv, createHash, randomBytes } from "node:crypto";
import { noted } from "./run.mjs";
import { upload } from "./server.mjs";

const base64 = (bytes) => bytes.toString("base64").replace(/=+$/, "");

// `body` is for the server, `file` for the message, which still wants the `url` in it.
export function encrypted(bytes) {
  const key = randomBytes(32);
  const iv = Buffer.concat([randomBytes(8), Buffer.alloc(8)]);
  const cipher = createCipheriv("aes-256-ctr", key, iv);
  const body = Buffer.concat([cipher.update(bytes), cipher.final()]);
  const k = key.toString("base64url");
  noted.secret("key", k);
  return {
    body,
    file: {
      key: { kty: "oct", key_ops: ["encrypt", "decrypt"], alg: "A256CTR", k, ext: true },
      iv: base64(iv),
      hashes: { sha256: base64(createHash("sha256").update(body).digest()) },
      v: "v2",
    },
  };
}

// Uploads it, and gives the `file` of the message.
export async function uploadEncrypted(token, name, bytes) {
  const { body, file } = encrypted(bytes);
  return { ...file, url: await upload(token, name, body) };
}
