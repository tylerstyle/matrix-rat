// The test homeserver, asked without a page: requests, and what most parts ask it for (a room, a
// message, a file). Logins and accounts are in accounts.mjs.

import { homeserver, info, noted } from "./run.mjs";
import { leftRooms, roomOf } from "./network.mjs";

// One request. A path that does not begin with "/" is below the client API. The body is sent as
// JSON, or as it is if it is a Buffer (with its `type`); without one there is none. `json` is null
// for an answer that is none. A server that does not answer ends the part after a minute: the
// largest file of a part is 50 MB.
export async function ask(method, path, token, body, type = "application/json") {
  const url = new URL(path, `${homeserver}/_matrix/client/v3/`);
  if (/\/(?:leave|kick|ban)$/.test(url.pathname)) leftRooms.add(roomOf(url.pathname));
  const headers = {};
  if (token) headers.Authorization = `Bearer ${token}`;
  if (body !== undefined) headers["Content-Type"] = type;
  const res = await fetch(url, {
    method,
    headers,
    body: body === undefined || Buffer.isBuffer(body) ? body : JSON.stringify(body),
    signal: AbortSignal.timeout(60000),
  });
  return { ok: res.ok, status: res.status, json: await res.json().catch(() => null) };
}

// For `createRoom`: the room is encrypted.
export const ENCRYPTED = {
  initial_state: [{ type: "m.room.encryption", state_key: "", content: { algorithm: "m.megolm.v1.aes-sha2" } }],
};
// A new room: its id, or "" where the server refused. `more` is the rest of the request.
export async function createRoom(token, name, more) {
  const { id, refused } = await askForRoom(token, name, more);
  if (!id) info(refused);
  return id;
}
// The same for a part that can do nothing without the room: it ends there, with the reason.
export async function needRoom(token, name, more) {
  const { id, refused } = await askForRoom(token, name, more);
  if (!id) throw new Error(refused);
  return id;
}
async function askForRoom(token, name, more = {}) {
  const { status, json } = await ask("POST", "createRoom", token, { name, preset: "private_chat", ...more });
  const id = json?.room_id ?? "";
  noted.named("room", id);
  return { id, refused: `the server made no room: ${status} ${json?.errcode ?? ""}` };
}
export const joinRoom = (token, room) => ask("POST", `join/${encodeURIComponent(room)}`, token, {});
// Out of the rooms, and none of them left in the account's list.
export async function leaveForGood(token, rooms) {
  for (const room of rooms.filter(Boolean)) {
    for (const step of ["leave", "forget"]) {
      await ask("POST", `rooms/${encodeURIComponent(room)}/${step}`, token, {}).catch(() => {});
    }
  }
}

let sent = 0;
// The server keeps one message of each name, so every message has its own.
export const sendMessage = (token, room, content) => ask("PUT",
  `rooms/${encodeURIComponent(room)}/send/m.room.message/check-${Date.now()}-${sent++}`, token, content);
// The newest events of a room, the last one first.
export async function newestEvents(token, room, limit = 50) {
  const { json } = await ask("GET", `rooms/${encodeURIComponent(room)}/messages?dir=b&limit=${limit}`, token);
  return json?.chunk ?? [];
}

// A file for the server to keep: its address (mxc://server/id), or null.
export async function upload(token, name, bytes, type = "application/octet-stream") {
  const { json } = await ask("POST", `/_matrix/media/v3/upload?filename=${encodeURIComponent(name)}`, token, bytes, type);
  const address = json?.content_uri ?? null;
  noted.named("medium", address?.split("/").at(-1));
  return address;
}
// The bytes the server has under an address: none if it has nothing there.
export async function download(token, address) {
  const [server, id] = (address ?? "").replace("mxc://", "").split("/");
  if (!server || !id) return Buffer.alloc(0);
  noted.named("medium", id);
  const res = await fetch(
    `${homeserver}/_matrix/client/v1/media/download/${encodeURIComponent(server)}/${encodeURIComponent(id)}`,
    { headers: { Authorization: `Bearer ${token}` }, signal: AbortSignal.timeout(60000) },
  );
  return res.ok ? Buffer.from(await res.arrayBuffer()) : Buffer.alloc(0);
}
