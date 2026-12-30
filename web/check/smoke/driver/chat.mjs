// What a part does with the app's own keys around a chat: opens it, and picks files for it.

import { sleep } from "./run.mjs";
import { waitEvent } from "./devtools.mjs";
import { putAwayOffers } from "./login.mjs";

// Whether the room of this name comes. On a phone, the title is below the bar.
const showsRoom = (page, name) => page.waitFor((t) => {
  const rows = t.split("\n");
  return rows.slice(0, rows[0].length < 80 ? 3 : 1).some((row) => row.includes(name));
}, `the room ${name}`, 15000);

// Opens the room `name` through the filter of the list (Ctrl-K), where it is first whatever
// invites stand above the rooms. Whether its name is in the title then; a room that never comes
// into the list is not opened, for Enter would take another one. The filter stays.
export async function openRoomOn(page, name) {
  // An offer of the account's that came late would take the keys (OFFERS in login.mjs).
  await putAwayOffers(page, 0);
  await page.key("k", "KeyK", 75, 2);
  await page.type(name.toLowerCase());
  // The list is 26 columns wide, and cuts a long name.
  const start = name.toLowerCase().slice(0, 12);
  const listed = await page.waitFor(
    (t) => t.split("\n").slice(2).some((row) => row.slice(0, 28).toLowerCase().includes(start)),
    `${name} in the list`,
    30000,
  );
  if (!listed) return false;
  await page.key("Enter", "Enter", 13);
  return showsRoom(page, name);
}

// The same for a page that goes from one room to another: the whole list is there again afterwards.
export async function switchToRoom(page, name) {
  const opened = await openRoomOn(page, name);
  await page.key("k", "KeyK", 75, 2);
  await page.key("Escape", "Escape", 27);
  // On a phone the list was in front of the room for that.
  await sleep(100);
  return opened && showsRoom(page, name);
}

// Alt-A, and these files picked in the browser's window: whether it opened. The page has to have
// `Page.setInterceptFileChooserDialog` on.
export async function attachFiles(page, paths) {
  const opened = waitEvent("Page.fileChooserOpened", (d) => d.sessionId === page.sessionId, 15000).catch(() => null);
  await page.key("a", "KeyA", 65, 1);
  const chooser = await opened;
  if (!chooser) return false;
  await page.cmd("DOM.setFileInputFiles", { backendNodeId: chooser.backendNodeId, files: paths });
  return true;
}
