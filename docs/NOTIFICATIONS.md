# Notifications

How matrix-rat tells you about new messages: in the terminal, in the browser, and while the browser app is closed.

**Which messages notify you** is decided by the notification settings of your account, which all your Matrix apps share: mentions, direct
chats, keywords, and what you chose for a room. There is never a notification for the room you are reading.

| Where | How to switch it on | What it shows |
|---|---|---|
| Terminal on a Linux desktop | on from the start | sender, room picture and the text |
| Terminal over SSH | on from the start | a plain notification through your terminal |
| Browser, page open | **Settings → Notifications**, then **Allow** | sender, room and the text |
| Browser, page closed | **Settings → Notifications when closed** | who wrote in which room, **never the text** |

## Keywords, and some quiet

- **Keywords** notify you like a mention, for example your nickname or a project. Open **Settings → Notification keywords**. `Enter` adds
  one, `Del` twice removes it. They are kept on your homeserver, which can read them, and Element and other apps use the same list.
- **Do not disturb** silences matrix-rat on this device until you switch it off. It is in the settings and the command palette (`Ctrl-P`,
  type `dnd`), and the status line shows it. It does not stop the notifications for the closed browser app.

## In the terminal

**Clicking a notification** opens its room, if your desktop supports that. On [niri](https://github.com/YaLTeR/niri) the terminal window
comes to the front, too. On other desktops you name a command for that in `~/.config/matrix-rat/config.toml`:

```toml
# Hyprland:
notification_click_command = "hyprctl dispatch focuswindow class:kitty"
# sway:
notification_click_command = "swaymsg '[app_id=\"kitty\"] focus'"
```

**To hide what is written,** set `notification_preview = false` in the same file. Notifications then show no text, no names and no
pictures.

**The unread count** is in the window's title, as `matrix-rat (3)`. Muted rooms and invitations do not count.

How notifications are sent, which icon they have, and how to switch the title off is in [Settings](SETTINGS.md#notifications).

## In the browser, while the page is open

Open **Settings → Notifications** (`F2`) and choose **Allow**, here and when the browser asks. A click on a notification opens its room. If
you installed it as an app, its icon shows the unread count.

A phone may put the page to sleep in the background. Notifications then come late, or not at all. For that there is the next setting.

## In the browser when closed (Web Push)

**Settings → Notifications when closed** wakes your browser for a notification although matrix-rat is closed. It is off by default, and
holds for this device only.

**What it needs:**

- **Your homeserver has to offer it.** If it does not, the setting is grey and says "Your server offers no push for this app.", and nothing
  is sent anywhere. If the server is yours, you can [set it up](PUSH-GATEWAY.md).
- **iPhone and iPad:** iOS 16.4 or later, and matrix-rat [on your Home Screen](BROWSER.md#install-it-as-an-app). It does not work in a
  Safari tab.
- **Android and computers:** Chrome, Edge, Firefox or Safari.

**Who learns what:**

- **On your screen:** the name of the room or the sender, and "New message from …". There is one notification for each room; a new one
  takes the place of the old one.
- **Your browser's maker** (Apple, Google, Mozilla or Microsoft) passes the notification on. It sees when one comes and how big it is, not
  what is in it.
- **Your homeserver** stores the address at which your browser can be reached, as long as this is on.
- **Your server's push gateway** sees who wrote in which room. The homeserver hands it the message as well, which stays encrypted if the
  room is. The gateway drops it unread and passes no text on.

**To end it,** switch the setting off, log out, or take back the permission in your browser. Your homeserver is then told to forget this
device.
