// The notifications of a page that is logged in: when one is shown and with which words, what a
// click on it opens and in which tab, and when it goes again. Those that come while the app is
// closed are in service-worker.mjs.

import { consoleLines, homeserver, ok, sessionUrl, sleep } from "./driver/run.mjs";
import { evalInWorker, send } from "./driver/devtools.mjs";
import { keptBy, startAgain } from "./driver/login.mjs";
import { ask, createRoom, joinRoom, leaveForGood, sendMessage } from "./driver/server.mjs";
import { leaveAndLogOut, logInAtServer } from "./driver/accounts.mjs";
import { switchToRoom } from "./driver/chat.mjs";
import { installShowSpy, waitShown } from "./driver/notices.mjs";
import { noticesWithoutWorker } from "./session-notifications-fallback.mjs";
import { clicksWithSeveralTabs } from "./session-notifications-tabs.mjs";

// Notifications through the active service worker:
// 1) Message in another room calls registration.showNotification with terminal title/body,
//    icon-192.png and badge-96.png.
// 2) Clicking the notification (real sw.js notificationclick) closes it, focuses and opens that room.
// 3) notification_preview = false hides sender, room and message text.
// 4) Without an active worker: falls back to new Notification (with onclick), and when
//    new Notification throws (Android Chrome) reports cleanly once without panicking.
export async function sessionNotifications(page) {
  const currentToken = (await keptBy(page))?.tokens?.access;
  const { access_token: bobToken, user_id: bobUserId } = await logInAtServer("bob", "bobpass", "smoke notify sender");
  const bobSend = (roomId, body) => sendMessage(bobToken, roomId, { msgtype: "m.text", body });
  let loungeId = null;
  let awayId = "";
  let secondId = "";
  try {
    const joined = await ask("GET", "joined_rooms", currentToken);
    for (const roomId of joined.json?.joined_rooms ?? []) {
      const nameRes = await ask("GET", `rooms/${encodeURIComponent(roomId)}/state/m.room.name`, currentToken);
      if (nameRes.json?.name === "Test Lounge") {
        loungeId = roomId;
        break;
      }
    }
    if (loungeId && bobToken) await joinRoom(bobToken, loungeId);
    awayId = await createRoom(currentToken, "Notice Away");
    secondId = await createRoom(currentToken, "Notice Second", { invite: bobUserId ? [bobUserId] : [] });
    if (secondId && bobToken) await joinRoom(bobToken, secondId);

    await send("Browser.grantPermissions", {
      permissions: ["notifications"],
      origin: homeserver,
      browserContextId: page.browserContextId,
    });

    // Reload once with permission already granted and SW controlling so App starts with
    // NotificationPermission::Granted and active registration ready.
    await startAgain(page, "alice", "synced with notifications granted");
    const swReady = await page.eval("navigator.serviceWorker.controller !== null");
    await installShowSpy(page);
    const onAway = await switchToRoom(page, "Notice Away");
    // Let OwnMembers finish if needed before Bob writes into Test Lounge.
    await sleep(1500);
    const bobProfile = bobUserId
      ? await ask("GET", `profile/${encodeURIComponent(bobUserId)}/displayname`, bobToken)
      : { json: {} };
    const bobName = bobProfile.json?.displayname || "bob";
    const msg1 = "hello from another room";
    await bobSend(loungeId, msg1);
    const shown1 = await waitShown(page, 1);
    let lastLoungeNoticeAt = Date.now();
    const first = shown1[0] ?? null;
    const expectedIcon = new URL("icons/icon-192.png", sessionUrl).href;
    const expectedBadge = new URL("icons/badge-96.png", sessionUrl).href;
    const titleOk = first?.title === `${bobName} in Test Lounge`;
    const bodyOk = first?.options?.body === msg1;
    const iconsOk =
      first?.options?.icon === expectedIcon && first?.options?.badge === expectedBadge;
    const tag1 = first?.options?.tag ?? "";
    const tagOk =
      typeof tag1 === "string" &&
      tag1.startsWith("mr-room-") &&
      !tag1.includes(loungeId) &&
      first?.options?.renotify === true;
    const dataOk =
      first?.options?.data?.room_id === loungeId && first?.options?.data?.kind === "notice";
    const noticeKey1 = await page.eval("localStorage.getItem('mr.notice_key')");
    const noticeKeyOk = typeof noticeKey1 === "string" && /^[0-9a-f]{64}$/.test(noticeKey1);
    ok(
      "notification in another room goes through active service worker with title, body, icon, badge, keyed opaque tag and renotify",
      swReady && onAway && titleOk && bodyOk && iconsOk && tagOk && dataOk && noticeKeyOk,
      first
        ? `title=${JSON.stringify(first.title)}, tag=${tag1 ? "opaque" : "missing"}, keyLen=${noticeKey1?.length ?? 0}, renotify=${first.options?.renotify}`
        : "no notification",
    );

    // Tag replacing & closing on room open: wait past App's 5 s per-room rate limit, then
    // send a second message in the same room. It reuses the exact same opaque tag (replacing
    // the first so getNotifications({ tag }).length === 1 with the new body), and opening
    // the room directly in the app closes it (length -> 0).
    const waitTagCooldown = 5500 - (Date.now() - lastLoungeNoticeAt);
    if (waitTagCooldown > 0) await sleep(waitTagCooldown);
    const msg1b = "second message replaces same-room tag";
    await bobSend(loungeId, msg1b);
    const shown2 = await waitShown(page, 2);
    lastLoungeNoticeAt = Date.now();
    const secondNote = shown2[1] ?? null;
    const sameTag = !!tag1 && secondNote?.options?.tag === tag1 && secondNote?.options?.renotify === true;
    const liveBeforeOpen = tag1
      ? await evalInWorker(
          page.browserContextId,
          homeserver,
          `(async () => {
            const list = await self.registration.getNotifications({ tag: ${JSON.stringify(tag1)} });
            return { count: list.length, body: list[0]?.body ?? null };
          })()`,
        )
      : { count: -1, body: null };
    const openedLoungeDirect = await switchToRoom(page, "Test Lounge");
    let countAfterOpen = -1;
    if (tag1) {
      const endClose = Date.now() + 8000;
      while (Date.now() < endClose) {
        countAfterOpen = await evalInWorker(
          page.browserContextId,
          homeserver,
          `(async () => (await self.registration.getNotifications({ tag: ${JSON.stringify(tag1)} })).length)()`,
        );
        if (countAfterOpen === 0) break;
        await sleep(100);
      }
    }
    ok(
      "per-room opaque tag replaces earlier notices and opening the room closes them",
      sameTag && liveBeforeOpen.count === 1 && liveBeforeOpen.body === msg1b && openedLoungeDirect && countAfterOpen === 0,
      `sameTag=${sameTag}, beforeOpen=${liveBeforeOpen.count}/${JSON.stringify(liveBeforeOpen.body)}, opened=${openedLoungeDirect}, afterOpen=${countAfterOpen}`,
    );

    // Forged navigator.serviceWorker messages (null source, wrong origin, non-worker source)
    // must be ignored by the page's listener, while the EXACT same payload from the real
    // active service worker controller (positive control) DOES open the room.
    await switchToRoom(page, "Notice Away");
    await sleep(500);
    await page.eval(`(() => {
      const payload = { type: "notice-click", kind: "notice", room_id: ${JSON.stringify(loungeId)}, event_id: null, thread: null };
      navigator.serviceWorker.dispatchEvent(new MessageEvent("message", { data: payload, origin: location.origin, source: null }));
      navigator.serviceWorker.dispatchEvent(new MessageEvent("message", { data: payload, origin: location.origin, source: new MessageChannel().port1 }));
      navigator.serviceWorker.dispatchEvent(new MessageEvent("message", { data: payload, origin: "https://evil.example", source: navigator.serviceWorker.controller }));
      return true;
    })()`);
    await sleep(500);
    const stayedOnAwayAfterForge = (await page.text()).split("\n")[0].includes("Notice Away");
    await page.eval(`(() => {
      const payload = { type: "notice-click", kind: "notice", room_id: ${JSON.stringify(loungeId)}, event_id: null, thread: null };
      navigator.serviceWorker.dispatchEvent(new MessageEvent("message", { data: payload, origin: location.origin, source: navigator.serviceWorker.controller }));
      return true;
    })()`);
    const realSourceOpened = await page.waitFor(
      (t) => t.split("\n")[0].includes("Test Lounge"),
      "Test Lounge opened by real controller source (positive control)",
      10000,
    );
    ok(
      "forged serviceWorker message (null source, non-worker source, or wrong origin) is rejected while real controller source opens the room",
      stayedOnAwayAfterForge && realSourceOpened,
      `rejectedForged=${stayedOnAwayAfterForge}, positiveControlOpened=${realSourceOpened}`,
    );
    await switchToRoom(page, "Notice Away");
    await sleep(500);

    await clicksWithSeveralTabs({ page, tag1, loungeId, bobSend, lastLoungeNoticeAt });

    // Preview off (`notification_preview = false` in mr.config): hides sender, room and message text.
    const hiddenText = "secret-preview-off-payload-99";
    await page.eval(`localStorage.setItem('mr.config', 'notification_preview = false\\n')`);
    await startAgain(page, "alice", "synced with preview off");
    await installShowSpy(page);
    await switchToRoom(page, "Notice Away");
    await sleep(1500);
    await bobSend(loungeId, hiddenText);
    const shownOff = await waitShown(page, 1);
    const offNote = shownOff[0] ?? null;
    const noticeKeyAfterReload = await page.eval("localStorage.getItem('mr.notice_key')");
    const previewHidden =
      offNote?.title === "matrix-rat" &&
      offNote?.options?.body === "New message" &&
      !offNote.title.includes(bobName) &&
      !offNote.title.includes("Test Lounge") &&
      !offNote.options.body.includes(hiddenText) &&
      offNote.options?.data?.room_id === loungeId &&
      noticeKeyAfterReload === noticeKey1 &&
      offNote?.options?.tag === tag1;
    ok(
      "notification preview off hides sender, room and message text (and keyed tag stays stable across reload)",
      previewHidden,
      offNote
        ? `title=${JSON.stringify(offNote.title)}, body=${JSON.stringify(offNote.options?.body)}, keyStable=${noticeKeyAfterReload === noticeKey1}, tagStable=${offNote?.options?.tag === tag1}`
        : "no notification",
    );
    // Close lingering notifications before next check and restore mr.config.
    await evalInWorker(
      page.browserContextId,
      homeserver,
      `(async () => { for (const n of await self.registration.getNotifications()) n.close(); return true; })()`,
    ).catch(() => {});
    await page.eval(`localStorage.removeItem('mr.config')`);

    // Privacy: neither message body, room ID, opaque notification tag, nor notice key leaked onto the console.
    const leakedNotice = [msg1, msg1b, hiddenText, loungeId, tag1, noticeKey1].filter((v) =>
      v && consoleLines.some((line) => line.includes(v)),
    );
    ok("notification content, room IDs, tags and notice key never reach the console", leakedNotice.length === 0);

    await noticesWithoutWorker({ page, tag1, loungeId, secondId, bobSend });
  } finally {
    // Switch away from Notice Away and leave the unopened secondId before awayId: leaving
    // the open room first makes the app auto-open secondId just as the harness leaves and
    // forgets it out-of-band, which can race secondId's initial `/messages` (403 on Tuwunel).
    await switchToRoom(page, "Test Lounge").catch(() => {});
    if (currentToken) await leaveForGood(currentToken, [secondId, awayId]);
    await leaveAndLogOut(bobToken, [secondId]);
  }
  // Reload cleanly with service worker restored before the rest of the session.
  await startAgain(page, "alice", "clean session reload after notification checks");
}
