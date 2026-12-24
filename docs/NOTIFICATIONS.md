# Notifications in matrix-rat

How notifications work across the terminal app, an open browser tab, and a closed browser tab (Web Push), plus keywords and Do not disturb.

| Where you run matrix-rat | How to enable | What it shows | When you click or tap it |
|---|---|---|---|
| **Terminal (Linux desktop)** | On by default (`notifications = "auto"`) | Sender, room picture, and message preview (unless `notification_preview = false`) | Opens that room; focuses the terminal on niri or via `notification_click_command` |
| **Terminal (over SSH / no D-Bus)** | Automatic fallback (`"auto"` or `"terminal"`) | Plain notification through the terminal | — |
| **Browser (tab open)** | **Settings → Notifications → Allow** | Sender, room, and message preview (unless hidden); app badge syncs unread count | Brings the tab running your session to the front in that room |
| **Browser (tab closed, Web Push)** | **Settings → Notifications when closed** (per device; requires your server's push gateway) | Room name (or sender) and `"New message from <sender>"` — **never the message text**; updates app badge | Opens the app in that room (the URL carries only a keyed opaque tag, stripped on load) |

---

## In the terminal

On a Linux desktop, matrix-rat sends desktop notifications over D-Bus with the chat's picture. Notifications are never shown for the room you are currently reading. Over SSH (or where D-Bus notifications are unavailable), matrix-rat falls back to terminal notifications.

- **Clicking a desktop notification** opens its room in the matrix-rat window that showed it (where your desktop's notification daemon supports actions). On [niri](https://github.com/YaLTeR/niri) the terminal window is raised automatically; on other compositors or window managers, set `notification_click_command` in `~/.config/matrix-rat/config.toml`, for example:
  - Hyprland: `notification_click_command = "hyprctl dispatch focuswindow class:kitty"`
  - sway: `notification_click_command = "swaymsg '[app_id=\"kitty\"] focus'"`
- **A notification service that hangs** costs a notification, not matrix-rat: each one (and connecting to the bus) is given 5 seconds; one that does not answer in time, or a desktop that has none, is left alone for a minute (no picture is made for a notification not sent), and in a burst it cannot keep up with, only the newest 32 notifications wait.
- **Icons (`notification_icon`, config file only):** `"color"` (default), `"outline"` (single-colour line drawing), or `"generic"` (the desktop's own new-message icon). matrix-rat's icons are used when installed (the Nix package installs them; see [`assets/`](../assets/README.md)), otherwise the desktop's own icon is used.
- **Hide message content (`notification_preview = false`, config file only):** Hides message text, names, and pictures in notifications.
- **Mode (`notifications`):** `"auto"` (default), `"desktop"`, `"terminal"`, or `"off"`.
- **Unread count in the window title (`window_title`, on by default):** Sets the terminal title to `matrix-rat (3)` while unread notifications wait (excluding muted rooms, invitations, and rooms only marked unread) and restores the previous title on exit.

---

## In the browser (while the page is open)

1. Open **Settings → Notifications** (`F2`) and choose **Allow**.
2. Clicking or tapping a notification brings the tab owning your session to the front and opens that room.
3. Installed browser apps also sync their unread count to the app icon via the Badging API (and clear it when you log out).
4. Logging out closes the notifications that are still showing, reminders too.

Without Web Push enabled, a closed tab receives no notifications, and Android may pause a background tab for a while before delivering them.

---

## In the browser when closed (Web Push)

**Settings → Notifications when closed** (also in the command palette `Ctrl-P`: type `push`) lets your browser wake up and show a notification even when matrix-rat is closed. It is **off by default** and stored per device.

### Requirements

- **Your account's homeserver must offer a push gateway for this app.** At each browser login, matrix-rat checks your account's own server at `https://<your-server>/.well-known/matrix/client` for a `de.tergelius.matrix_rat.push` entry.
  - If your server does not announce one, the setting is greyed out (`"Your server offers no push for this app."`), and nothing leaves your browser for push — people on other servers get no push, and any gateway never sees anything of them.
  - If you run your own homeserver, see [A push gateway for your server](PUSH-GATEWAY.md) to set up `matrix-rat push-gateway`.
- **iPhone and iPad:** Requires **iOS / iPadOS 16.4 or later** and the app added to your Home Screen (**Safari → Share → Add to Home Screen**). Regular Safari tabs cannot receive Web Push; the setting explains this when opened in a Safari tab.
- **Android and desktop:** Works in browsers with the Push API (Chrome, Edge, Firefox, Safari).

### Turning it on and off

- **Switching on:** One tap asks the browser for notification permission (if not already granted), subscribes with your browser's push service (Apple, Google, Mozilla, or Microsoft) using your server's VAPID public key, and sends that subscription's endpoint URL and encryption keys to your homeserver, which stores them as this device's pusher.
- **Switching off:** Turning off **Settings → Notifications when closed**, logging out, or revoking the site's notification permission in your browser removes the push subscription, clears the service worker's tag key, and tells your homeserver to delete this device's pusher.

### Privacy

- **Never the message text:** The push gateway never receives or decrypts your message body. A push notification shows only **the room's name (or the sender's) and `"New message from <sender>"`**.
- **Encrypted to your browser:** The gateway encrypts that small payload for your browser alone (RFC 8291), so the browser's push service sees only timing and size.
- **One notification per room:** Each new push replaces the earlier one for the same room, and opening the room closes it.
- **No room ID in the URL:** Tapping a push notification when the app is closed opens the app with only a per-session keyed opaque tag in the fragment (`#notice=<tag>`), which the page reads and removes from the address bar immediately.
- **App badge:** Where supported, incoming pushes update the app icon's unread badge; an open tab puts its own live count back.

### What gets pushed

Your **homeserver's push rules** decide which messages trigger a push (mentions, direct chats, notification keywords, room mute settings). matrix-rat's own **Notifications** and **Do not disturb** switches apply to the open page only.

---

## Notification keywords and Do not disturb

- **Notification keywords** (**Settings → Notification keywords**, or `Ctrl-P` → `keywords`): Words that notify you like a mention and highlight the room badge. They are stored as push rules on your homeserver, so Element and your other Matrix clients share the same list automatically. Press `Enter` to add a keyword, `Del` twice to remove the selected one.
- **Do not disturb** (**Settings → Do not disturb**, `do_not_disturb = true`, or `Ctrl-P` → `dnd`): Silences matrix-rat's own notifications (desktop, terminal, and the open browser tab) until turned off (the status line shows when it is active). Does not suppress server-side Web Push notifications while the browser tab is closed.

---

See also: [A push gateway for your server](PUSH-GATEWAY.md) · [Browser and phone guide](BROWSER.md) · [README](../README.md)
