// Drives the page in headless Chromium over the DevTools protocol (Node: its built-in
// WebSocket and fetch, no npm packages). See check/smoke.sh.
//
//   node check/smoke.mjs <page URL> <DevTools port> [screenshot dir] [session page URL]
//
// Each part runs in a browser context of its own (its own storage, its own Web Locks); a
// second page in the same context checks that one page at a time runs the session.
// Prints only steps, results and the page's console lines (which name kinds only).
//
// The session (part 5) runs only with a session page URL: the page served with a proxy
// to the dev homeserver at its own origin (`trunk serve`, web/Trunk.toml), on whose
// test account it logs in.
//
// Below are the parts in the order they run, each a function of a file in check/smoke/. What they
// drive the browser with is in check/smoke/driver/. SMOKE_ONLY=<part[,part...]> runs some of them.

import { fixturesDir, info, oauthHomeserver, only, part, results, sessionUrl } from "./smoke/driver/run.mjs";
import { ws } from "./smoke/driver/devtools.mjs";
import { leftovers, leftoversLive, plain } from "./smoke/start.mjs";
import { demo } from "./smoke/demo.mjs";
import { emojiTap, emojiWeb } from "./smoke/emoji.mjs";
import { decode, gifBrowser } from "./smoke/pictures.mjs";
import { keybar, touch, viewport } from "./smoke/touch.mjs";
import { field } from "./smoke/text-field.mjs";
import { desktopTyping, heldKeys, kb } from "./smoke/typing.mjs";
import {
  doctor, framed, noClipboard, noNotifications, notificationsAllowed, refusedCopy, scheme,
} from "./smoke/browser.mjs";
import { listeners } from "./smoke/listeners.mjs";
import { session } from "./smoke/session.mjs";
import { oauth, oldLogins, sessionEnd } from "./smoke/logins.mjs";
import { lateNotice } from "./smoke/late-notice.mjs";
import { avatars } from "./smoke/avatars.mjs";
import { playback, voice } from "./smoke/voice-messages.mjs";
import { video, videoPoster } from "./smoke/video.mjs";
import { bigUpload, downloadMemory, sendMemory } from "./smoke/big-files.mjs";
import { files, pictureMetadata } from "./smoke/files.mjs";
import { push, worker } from "./smoke/service-worker.mjs";
import { olmUnwedge } from "./smoke/encryption.mjs";
import { crashNote, crashNotePanic } from "./smoke/crash-note.mjs";
import { browserCrashSafety } from "./smoke/crash-safety.mjs";
import { againRuns, raceRuns, storeRace, wake, wakeAgain, wakeCount, wakeRuns } from "./smoke/frozen-tab.mjs";
import { phoneLive } from "./smoke/phone-live.mjs";
import { firstRoom, newChat } from "./smoke/chats.mjs";
import { wholeRun } from "./smoke/whole-run.mjs";

// Without ?demo: the login screen, and the answers of a login by the browser.
if (part("plain")) await plain();

// What a test build or a newer version left in the browser: deleted, or kept and named.
if (part("leftovers")) await leftovers();

// The demo: drawn, keys, a click, the wheel, a resize, the title.
if (part("demo")) await demo();

// A phone's emoji window answers a tap.
if (part("emoji-tap")) await emojiTap();

// Animated pictures: in the chat, in the viewer, switched off, with reduced motion.
if (part("gif-browser")) await gifBrowser();

// By finger: a tap selects, a long press opens the menu, a swipe scrolls.
if (part("touch")) await touch();

// The bar of keys that the app draws for a phone.
if (part("keybar")) await keybar();

// The app fits what the keyboard, a zoom and the notch leave of a phone's screen.
if (part("viewport")) await viewport();

// The invisible text field over the message box, which gives a phone its keyboard.
if (part("field")) await field();

// Typing on a phone: what Return does, line breaks, marked text.
if (part("kb")) await kb();

// Typing on a computer: dead keys and input methods.
if (part("desktop-typing")) await desktopTyping();

// The app's doctor shows what the browser keeps of it: caches and storage.
if (part("doctor")) await doctor();

// Every listener of the page is there once, and in its order.
if (part("listeners")) await listeners();

// In another page's frame the app refuses to start.
if (part("framed")) await framed();

// Stored settings, and the system's light or dark scheme.
if (part("scheme")) await scheme();

// One login: reload, offline start, notifications, a second tab, soft logout, rooms, logout.
if (sessionUrl && part("session")) await session();
else if (part("session")) info("the session (part 5) needs a session page URL: skipped");

// A login on the page of a real account service, with SMOKE_OAUTH_HOMESERVER.
if (oauthHomeserver && part("oauth")) await oauth();
else if (oauthHomeserver === "" && only?.has("oauth")) info("the OAuth part needs SMOKE_OAUTH_HOMESERVER (check/oauth-servers.sh): skipped");

// What a test build left of a login is logged out at the server too.
if (sessionUrl && part("leftovers-live")) await leftoversLive();
else if (part("leftovers-live")) info("test build leftovers (part 5a) needs a session page URL: skipped");

// Several logins of one account: the newest stays, the others go after 30 days.
if (sessionUrl && part("old-logins")) await oldLogins();
else if (part("old-logins")) info("old-logins needs a session page URL: skipped");

// The small pictures of people and rooms.
if (sessionUrl && part("avatars")) await avatars();
else if (part("avatars")) info("the avatars check (part 5a-2) needs a session page URL: skipped");

// Pictures from the server: drawn, zoomed, turned the right way, refused when broken or too large.
if (sessionUrl && part("decode")) await decode();
else if (part("decode")) info("the browser decode check (part 5a-3) needs a session page URL: skipped");

// Voice and audio messages play in the page.
if (sessionUrl && part("playback")) await playback();
else if (part("playback")) info("the browser playback check (part 5a-4) needs a session page URL: skipped");

// A video that is sent gets its size and a picture that stands for it.
if (sessionUrl && part("video-poster")) await videoPoster();
else if (part("video-poster")) info("the browser video-poster check (part 5a-5) needs a session page URL: skipped");

// Sending large files hardly grows the app's memory.
if (sessionUrl && part("send-memory")) await sendMemory();
else if (part("send-memory")) info("the send-memory check (part 5a-5b) needs a session page URL: skipped");

// A file over 20 MB is read, encrypted and sent in slices.
if (sessionUrl && part("big-upload")) await bigUpload();
else if (part("big-upload")) info("the big-upload check (part 5a-5c) needs a session page URL: skipped");

// A file that is saved or played passes the app in pieces, and is checked.
if (sessionUrl && part("download-memory")) await downloadMemory();
else if (part("download-memory")) info("the download-memory check (part 5a-5c2) needs a session page URL: skipped");

// A photo leaves without its place and its camera.
if (sessionUrl && part("picture-metadata")) await pictureMetadata();
else if (part("picture-metadata")) info("the picture-metadata check (part 5a-5d) needs a session page URL: skipped");

// Videos play over the app.
if (sessionUrl && part("video")) await video();
else if (part("video")) info("the browser video check (part 5a-6) needs a session page URL: skipped");

// Emoji that are pictures, from a room's own pack.
if (sessionUrl && part("emoji-web")) await emojiWeb();
else if (part("emoji-web")) info("the custom emoji web check (part 5a-6b) needs a session page URL: skipped");

// Recording a voice message, and sending it.
if (sessionUrl && part("voice")) await voice();
else if (part("voice")) info("the browser voice check (part 5a-7) needs a session page URL: skipped");

// The browser's answer about notifications, and copying where it cannot or will not.
if (part("links")) await notificationsAllowed();
if (part("links")) await noNotifications();
if (part("links")) await noClipboard();
if (part("links")) await refusedCopy();

// Files: chosen, dropped, pasted, too large, saved.
if (fixturesDir && part("files")) await files();
else if (part("files")) info("the files check (part 6) needs SMOKE_FIXTURES: skipped");

// Notifications while the app is closed.
if (part("push")) await push();

// The service worker: an offline start, its caches, and with SMOKE_NEXT an update to a second build.
if (part("worker")) await worker();

// A lost encryption session between two devices heals with the next message.
if (sessionUrl && part("olm-unwedge")) await olmUnwedge();
else if (part("olm-unwedge")) info("the Olm unwedge check (part 5d) needs a session page URL: skipped");

// A crash shows its window and keeps a note for the next start.
if (part("crash-note")) await crashNote();

// The same with a real panic: only by name, and with a page built for it (smoke.sh).
if (only?.has("crash-note-panic")) await crashNotePanic();

// What a tab that crashed or froze lets go of, so that another can start.
if (part("browser-crash-safety")) await browserCrashSafety();

// The end of a session: a freeze, a logout, and what the other tabs do.
if (sessionUrl && part("session-end")) await sessionEnd();
if (sessionUrl && part("session-end")) await lateNotice();
else if (part("session-end")) info("session-end needs a session page URL: skipped");

// A tab that the browser froze, and that wakes.
if (sessionUrl && part("wake")) await wake();
else if (part("wake")) info("the wake check (part 9b) needs a session page URL: skipped");

// Only by name: whether a tab that wakes writes its older account over the newer one.
if (sessionUrl && raceRuns.length > 0) await storeRace();

// Only by name: how often a tab that wakes would have a write refused.
if (sessionUrl && wakeRuns.some((names) => names.length > 0)) await wakeCount();

// Only by name: what a reload after a refused write keeps.
if (sessionUrl && againRuns.length > 0) await wakeAgain();

// A phone with real accounts: login, find, emoji, sessions, verification.
if (sessionUrl && part("phone-live")) await phoneLive();
else if (part("phone-live")) info("the phone live check needs a session page URL: skipped");

// A new chat, and what is typed while the server still makes it.
if (sessionUrl && part("new-chat")) await newChat();
else if (part("new-chat")) info("the new chat check needs a session page URL: skipped");

// The room that is open after a login.
if (sessionUrl && part("first-room")) await firstRoom();
else if (part("first-room")) info("the first room check needs a session page URL: skipped");

// A key that is held down acts once.
if (sessionUrl && part("held-keys")) await heldKeys();
else if (part("held-keys")) info("the held keys check needs a session page URL: skipped");

// The whole run: no error on the console, no request that failed without a reason, nothing private in either.
await wholeRun();

ws.close();
const failed = results.filter((r) => !r.pass).length;
console.log(`${results.length - failed} passed, ${failed} failed`);
process.exit(failed ? 1 : 0);
