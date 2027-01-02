// Drives the page in headless Chromium over the DevTools protocol (Node: its built-in
// WebSocket and fetch, no npm packages). See check/smoke.sh.
//
//   node check/smoke.mjs <page URL> <DevTools port> [screenshot dir] [session page URL]
//
// Each part runs in a browser context of its own (its own storage, its own Web Locks); a
// second page in the same context checks that one page at a time runs the session.
// Prints only steps, results and the page's console lines (which name kinds only).
//
// The session runs only with a session page URL: the page served with a proxy
// to the dev homeserver at its own origin (`trunk serve`, web/Trunk.toml), on whose
// test account it logs in.
//
// Below are the parts in the order they run, each a function of a file in check/smoke/. What they
// drive the browser with is in check/smoke/driver/. SMOKE_ONLY=<part[,part...]> runs some of them.

import {
  fixturesDir, oauthHomeserver, part, partByName, partWith, results, sessionUrl, watch,
} from "./smoke/driver/run.mjs";
import { checkPathSanitizer } from "./smoke/driver/network.mjs";
import { connect, disconnect } from "./smoke/driver/devtools.mjs";
import { leftovers, leftoversLive, plain } from "./smoke/start.mjs";
import { demo } from "./smoke/demo.mjs";
import { emojiTap, emojiWeb } from "./smoke/emoji.mjs";
import { decode, gifBrowser } from "./smoke/pictures.mjs";
import { keybar, touch, viewport } from "./smoke/touch.mjs";
import { field } from "./smoke/text-field.mjs";
import { desktopTyping, heldKeys, kb } from "./smoke/typing.mjs";
import { movingChat } from "./smoke/moving-chat.mjs";
import {
  doctor, framed, noClipboard, noNotifications, notificationsAllowed, refusedCopy, scheme,
} from "./smoke/browser.mjs";
import { listeners } from "./smoke/listeners.mjs";
import { session } from "./smoke/session.mjs";
import { oauth, oldLogins, sessionEnd } from "./smoke/logins.mjs";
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
import { olderMessages } from "./smoke/older-messages.mjs";
import { wholeRun } from "./smoke/whole-run.mjs";

// A part that logs in: it needs the session page.
const live = (name) => partWith("a session page URL", sessionUrl, name);

watch("the check's start");
checkPathSanitizer();
await connect();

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
if (live("session")) await session();

// A login on the page of a real account service.
if (partWith("SMOKE_OAUTH_HOMESERVER (check/oauth-servers.sh)", oauthHomeserver, "oauth")) await oauth();

// What a test build left of a login is logged out at the server too.
if (live("leftovers-live")) await leftoversLive();

// Several logins of one account: the newest stays, the others go after 30 days.
if (live("old-logins")) await oldLogins();

// The small pictures of people and rooms.
if (live("avatars")) await avatars();

// Pictures from the server: drawn, zoomed, turned the right way, refused when broken or too large.
if (live("decode")) await decode();

// Voice and audio messages play in the page.
if (live("playback")) await playback();

// A video that is sent gets its size and a picture that stands for it.
if (live("video-poster")) await videoPoster();

// Sending large files hardly grows the app's memory.
if (live("send-memory")) await sendMemory();

// A file over 20 MB is read, encrypted and sent in slices.
if (live("big-upload")) await bigUpload();

// A file that is saved or played passes the app in pieces, and is checked.
if (live("download-memory")) await downloadMemory();

// A photo leaves without its place and its camera.
if (live("picture-metadata")) await pictureMetadata();

// Videos play over the app.
if (live("video")) await video();

// Emoji that are pictures, from a room's own pack.
if (live("emoji-web")) await emojiWeb();

// Recording a voice message, and sending it.
if (live("voice")) await voice();

// The browser's answer about notifications, and copying where it cannot or will not.
if (part("links")) await notificationsAllowed();
if (part("links")) await noNotifications();
if (part("links")) await noClipboard();
if (part("links")) await refusedCopy();

// Files: chosen, dropped, pasted, too large, saved.
if (partWith("SMOKE_FIXTURES", fixturesDir, "files")) await files();

// Notifications while the app is closed.
if (part("push")) await push();

// The service worker: an offline start, its caches, and with SMOKE_NEXT an update to a second build.
if (part("worker")) await worker();

// A lost encryption session between two devices heals with the next message.
if (live("olm-unwedge")) await olmUnwedge();

// A crash shows its window and keeps a note for the next start.
if (part("crash-note")) await crashNote();

// The same with a real panic: only by name, and with a page built for it (smoke.sh).
if (partByName("crash-note-panic")) await crashNotePanic();

// What a tab that crashed or froze lets go of, so that another can start.
if (part("browser-crash-safety")) await browserCrashSafety();

// The end of a session: a freeze, a logout, and what the other tabs do.
if (live("session-end")) await sessionEnd();

// A tab that the browser froze, and that wakes.
if (live("wake")) await wake();

// Only by name (store-race, store-race-ungated): whether a tab that wakes writes its older account over the newer one.
if (sessionUrl && raceRuns.length > 0) await storeRace();

// Only by name (wake-count): how often a tab that wakes would have a write refused.
if (sessionUrl && wakeRuns.some((names) => names.length > 0)) await wakeCount();

// Only by name (wake-again): what a reload after a refused write keeps.
if (sessionUrl && againRuns.length > 0) await wakeAgain();

// A phone with real accounts: login, find, emoji, sessions, verification.
if (live("phone-live")) await phoneLive();

// A new chat, and what is typed while the server still makes it.
if (live("new-chat")) await newChat();

// The room that is open after a login.
if (live("first-room")) await firstRoom();

// Scrolling back loads older messages, and the browser is asked for its time zone once.
if (live("older-messages")) await olderMessages();

// A key that is held down acts once.
if (live("held-keys")) await heldKeys();

// A finger that stays on a message while another one comes.
if (live("moving-chat")) await movingChat();

// The whole run: no error on the console, no request that failed without a reason, nothing private in either.
await wholeRun();

disconnect();
const failed = results.filter((r) => !r.pass).length;
console.log(`${results.length - failed} passed, ${failed} failed`);
process.exit(failed ? 1 : 0);
