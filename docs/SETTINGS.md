# Settings and themes

How to make matrix-rat look and behave the way you like: the settings menu, the file behind it, and every setting there is.

## How settings work

Everything is optional. Press `F2` for the settings menu; the command palette (`Ctrl-P`) finds single settings by name.

What you change in the menu counts at once. It is written into **`~/.config/matrix-rat/config.toml`**, and your comments there stay.

You can also edit that file yourself. Then a changed theme shows at once, and everything else counts from the next start:

```toml
theme = "nord"
date_style = "iso"
download_dir = "~/Downloads/chat"
quick_reactions = ["👍", ":rocket:", "fire"]
```

- **A value matrix-rat does not understand** keeps its default, and is named when the app starts. The one exception is
  `remove_picture_metadata`, which counts as on. The rest of the file still works.
- **A file that is not valid TOML** stops the start.
- **If the file is a link** (from home-manager, say), the file it points to is written and the link stays. Where that file cannot
  be written, a change in the menu lasts until you quit, and the app says so.
- **In the browser** the settings are kept in the browser's storage, on that device. There is no file to edit, so the settings
  marked "file only" below are for the terminal app.

## Themes

`F3` goes through the thirteen built-in themes: `rat-dark` (the default), `rat-light`, `catppuccin-mocha`, `catppuccin-latte`,
`gruvbox-dark`, `gruvbox-light`, `tokyo-night`, `nord`, `dracula`, `rose-pine`, `solarized-light`, `high-contrast` and `terminal`.

- `high-contrast` is black and white with a few strong colours. `terminal` uses your terminal's own colours.
- **One theme by day, another by night:** switch on **Follow dark/light** in the settings and choose a dark and a light theme.
  They follow your desktop. Without that, `rat-dark` still turns into `rat-light` on a light desktop.
- **No colours at all:** set the environment variable `NO_COLOR`. What is selected is then shown reversed or underlined.

<div align="center">
<img src="screenshots/theme.svg" alt="A thread, in another theme" width="860">
</div>

**Your own themes** go into `~/.config/matrix-rat/themes/` as `<name>.toml`, and are loaded again the moment they change. So tools
that take colours from your wallpaper can recolour matrix-rat while it runs. Templates for **Noctalia**, **matugen**, **wallust** and
**pywal** are built in. How to set them up, and how to write a theme by hand, is in
[Colouring matrix-rat from your desktop](../contrib/themes/README.md).

## Every setting

The first value is the default. "In the menu" is the name of the row in the settings (`F2`).

### Look

| Setting | In the menu | What it does |
|---|---|---|
| `theme` | Theme | `"rat-dark"`, another built-in theme, or the name of a file of yours in `themes/` |
| `theme_dark`, `theme_light` | Dark theme, Light theme | the themes for a dark and a light desktop; not set: `theme` counts |
| `sidebar_width` | Room list width | `24` columns; at least 16, at most half the window. You can also drag the divider |
| `sidebar_hidden` | (`Ctrl-B`) | `false`; `true` puts the room list away |
| `rooms_bar` | Rooms bar | `true`: while the room list is out of sight, a line above the chat leads back to it and shows the rooms with new notifications |
| `room_previews` | Room previews | `true`: the latest message under each room, and larger room pictures |
| `link_previews` | Link previews | `"off"`, `"unencrypted"` (rooms without encryption only) or `"all"`: title and description of the first link in a message. **Your homeserver fetches the link, so it learns which links you see** |
| `date_style` | Date style | the date beside messages from earlier days: `"day-month"` (`16 Dec`, with the year after twelve months), `"dd.mm.yy"`, `"iso"` (`2025-12-16`), `"us"` (`12/16/25`) or `"off"` |
| `images` | file only | `"auto"` (real pictures where the terminal can), `"halfblocks"` (always coloured blocks) or `"off"` |
| `animated_images` | Animated pictures | `"auto"` plays GIFs and moving stickers while you see them, `"click"` once you open them, `"off"` never |
| `big_emoji` | Big emoji | `true`: a message of one to five emoji and nothing else is drawn big, where the terminal can (kitty 0.40 or later) and in the browser |
| `skin_tone` | Skin tone | `"default"`, `"light"`, `"medium-light"`, `"medium"`, `"medium-dark"` or `"dark"`, for the emoji you pick |
| `quick_reactions` | file only | one to seven emoji for the quick reactions, as emoji or by name; not set: 👍 ❤️ 😂 🎉 😮 😢 🔥 |

### Keys and mouse

| Setting | In the menu | What it does |
|---|---|---|
| `preset`, `[keys]` | Key bindings | see [Keys](KEYS.md) |
| `mouse` | Mouse | `true`; with `false` you can select text with the mouse as in any terminal, but not click |
| `esc_closes_chat` | Esc closes the chat | `true`: `Esc` in the message box closes the chat, once no reply, edit or thread is left to step back from. `false`: it stops there |

### What others see, and what you send

| Setting | In the menu | What it does |
|---|---|---|
| `typing_notices` | Typing notices | `true`: others see when you are typing |
| `read_receipts` | Read receipts | `true`: others see how far you have read. With `false` only your server knows, so that unread counts clear on your other devices |
| `read_markers` | Read markers | `true`: messages show who has read up to there |
| `remove_picture_metadata` | Remove picture metadata | `false`; `true` takes the place, the time and the camera out of pictures you send, see [below](#picture-metadata) |

### Notifications

More on these in [Notifications](NOTIFICATIONS.md).

| Setting | In the menu | What it does |
|---|---|---|
| `notifications` | Notifications | `"auto"`, `"desktop"`, `"terminal"` or `"off"`; the menu knows on and off |
| `do_not_disturb` | Do not disturb | `false`; `true`: no notifications for now |
| `window_title` | Unread count in title | `true`: the window's title is `matrix-rat (3)` while three messages wait. Never a room's name. `false` leaves the title alone |
| `notification_preview` | file only | `true`; `false` hides text, names and pictures in notifications |
| `notification_icon` | file only | `"color"`, `"outline"` or `"generic"` (your desktop's own) |
| `notification_click_command` | file only | a shell command that brings the terminal window to the front when you click a notification |

### Files and search

| Setting | In the menu | What it does |
|---|---|---|
| `download_dir` | Download folder | where `s` saves files; empty: your desktop's download folder |
| `search_history` | Search history | `true`: fetches about three months of messages in the background, so that `Ctrl-G` finds them. Costs data and disk space |
| `secret_store` | file only | where the key to your message store is kept, see [below](#where-the-key-to-your-messages-is-kept) |

### Sound, transcripts and summaries

These name programs on your computer. [Which ones are used](#programs-for-sound), and how to set up
[transcripts and translations](#transcripts-and-translations), is explained further down.

| Setting | In the menu | What it does |
|---|---|---|
| `audio_player` | Audio player | `"auto"`, or a command that plays voice messages |
| `audio_speed` | Playback speed | `"1x"`, `"1.25x"`, `"1.5x"` or `"2x"` |
| `audio_recorder` | Voice recorder | `"auto"`, or a command that records |
| `transcribe_command` | Transcribe with | `"auto"` (whisper.cpp), or a command that writes down what is said |
| `transcribe_model` | Whisper model | the model file for whisper.cpp; empty: `"auto"` transcribes nothing |
| `translate_command` | Translate with | a command that translates; empty: not offered |
| `translate_language` | Translate into | `"en"`; a code or a name, as your command wants it |
| `keep_notes` | Keep transcripts | `false`; `true` keeps transcripts and translations after you quit, **in a file that is not encrypted** |
| `summary_command` | Summary command | a command that summarises messages for [Catch up](GUIDE.md#catch-up); empty: not offered |

### Only in the browser app

| Setting | In the menu | What it does |
|---|---|---|
| `text_size` | Text size | `15` pixels, from 10 to 24; two fingers on the chat do the same |
| `phone_enter` | Enter on phones | `"newline"` or `"send"`: what Enter does on a phone's keyboard |
| `record_voice` | Record voice messages | `false`; `true` offers recording, and asks for the microphone the first time |
| `push_when_closed` | Notifications when closed | `false`; see [Notifications](NOTIFICATIONS.md#in-the-browser-when-closed-web-push) |

## Where the key to your messages is kept

Your messages and encryption keys lie in an encrypted store on your disk. `secret_store` says where the key to that store is:

- `"file"` (default): in a file beside the store that only your user can read. It works everywhere, also over SSH. Whoever can
  read your files can open the store.
- `"keyring"`: in your desktop's keyring. Without the desktop session (over SSH, on a console) or with the keyring locked, the
  account does not open.
- `"auto"`: in the keyring when it answers, otherwise in the file. **Once the key is in the keyring, the account opens only where the
  keyring answers**, so perhaps not over SSH.

After a change, the key moves at the next start.

## Picture metadata

A photo often holds the place where it was taken, the time, the camera, and a small copy of itself. **matrix-rat sends pictures as
they are, unless you turn on Remove picture metadata.**

With it on, only what is needed to show the picture right stays: how it is turned, and its colour information (a colour profile
can name the screen a screenshot was made on). The picture is not re-encoded and looks the same, but the extra brightness of an
HDR photo and the video part of a motion photo are gone.

- **It works for** JPEG, PNG, WebP, GIF and BMP, wherever a picture goes out: in messages, as your profile picture or a room's, and
  from [agents and scripts](AUTOMATION.md) (restart `matrix-rat serve` after a change).
- **Other pictures are not sent** then: HEIC, AVIF, TIFF, JPEG XL, SVG, camera raw files and damaged ones, and in the browser
  pictures over 20 MB. You are told, and your text stays in the message box.
- **It does not cover** videos (which can hold the place too), documents, archives, file names, what is to be seen in the picture,
  or pictures you forward: those go on as they are in the room.

## Programs for sound

matrix-rat has no sound library built in; it starts a program you have. `matrix-rat doctor` and the settings say what was found.
A command of your own is split into words like `$EDITOR`, and no shell runs.

**Playing** (`audio_player`): `"auto"` takes the first of `mpv`, `ffplay`, `pw-play`, `paplay` and `aplay`. Best install mpv: only
with it can you pause, jump, and change the speed while it plays. For a command of your own, such as `"mpv --volume=70"`, the file is
added at the end. It must play the file and then quit.

**Recording** (`audio_recorder`): `"auto"` takes the first of `parec`, `parecord`, `pw-record`, `ffmpeg` and `arecord` that fits your
sound system, if a microphone seems to be there. `opusenc` (package `opus-tools`) or `ffmpeg` is needed as well. With
`opusenc`, the room can see its name and version in the file. Nothing else in it tells about your computer.

To pick a microphone, name the command yourself:

```toml
audio_recorder = "parec --device=<your microphone> --raw --format=s16le --rate=48000 --channels=1"
# or, with PipeWire 1.4 or newer:
audio_recorder = "pw-record --target=<your microphone> --raw --format=s16 --rate=48000 --channels=1 -"
```

It must write raw sound (signed 16-bit little-endian, mono, 48 kHz) to its standard output and end on `SIGTERM`.

**Over SSH** neither is offered, since speakers and microphone would be those of the far computer. Only a recorder you name yourself
is used all the same.

## Transcripts and translations

matrix-rat can write down what a voice message says (`W`) and translate a message (`L`), with programs you choose. Only you see the
result, as text under the message. **Nothing runs until you ask for it on that message**, and nothing is sent to the room. The same
key stops a running program, and hides or shows a finished text. This is for the terminal app.

### Transcribing

It happens on your computer, with [whisper.cpp](https://github.com/ggml-org/whisper.cpp):

1. Install it. The program is called `whisper-cli`; the package in nixpkgs is `whisper-cpp`.
2. Fetch a model, from whisper.cpp's page or with `whisper-cpp-download-ggml-model` from the package.
3. Name the file: `transcribe_model = "~/models/ggml-base.bin"`.

Have `ffmpeg` installed too. Without it, whisper.cpp reads voice messages only if it was built with FFmpeg support (the nixpkgs
package on Linux is). With `ffmpeg`, the first 30 minutes of a sound are transcribed.

A command of your own in `transcribe_command` gets the sound file as its last argument. It must write the text to its standard
output and end with exit code 0.

### Translating

Name a command in `translate_command`. It gets the text on its standard input and writes the translation to its standard output.
The language is in its arguments where you write `{lang}`, and in the variable `MATRIX_RAT_TRANSLATE_TO`.

**If the command asks an online service, the text of the message leaves your computer, also from an encrypted room.** Whom you
trust with it is your choice.

Two examples; neither is tested with matrix-rat:

```toml
# On your computer, with Argos Translate (after `argospm install translate-de_en`):
translate_command = "argos-translate --from-lang de --to-lang {lang}"
translate_language = "en"

# With an online service (Google, by default), through translate-shell:
translate_command = "trans -b -no-ansi -t {lang}"
```

The settings menu shows the command, so **keep a service's key out of it**. Put the key into the environment, or into a small script
that you name as the command.

A voice message can be translated once it has a transcript. **Translate again** and **Transcribe again**, in the message's menu
and in the command palette, make a new one.

### Limits, and keeping them

A program gets 15 minutes to transcribe and 2 minutes to translate, two run at once, and sounds over 100 MB are left out. At most
16,000 characters go to a translator, and at most 8,000 come back.

By default the texts are gone when you quit. With `keep_notes = true` the 200 newest are kept in `notes.json` in the profile's data
folder. **That file holds the text of messages, also from encrypted rooms, without encryption**; only your user can read it.
Switching the setting off or logging out deletes it.

## Several accounts

One profile is one account. `matrix-rat --profile work` starts the profile `work`; without `--profile` it is `default`. A new name
starts with the login form. Names are made of letters, digits, `-` and `_`, 64 at most.

- **Each profile has its own** login, messages, encryption keys and logs, in `~/.local/share/matrix-rat/<profile>/` and
  `~/.local/state/matrix-rat/<profile>/` (or under `XDG_DATA_HOME` and `XDG_STATE_HOME`).
- **All profiles share** the settings file and the themes.
- **Different profiles run side by side**, one window each. **The same one cannot be opened twice:** the second start ends with
  `matrix-rat is already running with profile "work"`. A running `matrix-rat serve` holds its profile in the same way.
- **`matrix-rat --demo`** has a profile of its own and starts beside the others.
- **To list them:** `ls ~/.local/share/matrix-rat/`.

### Logging out, and removing a profile

**Log out** in the settings (`F2`) ends the session on your server. It deletes the login, the stored messages, your drafts and the
encryption keys of this profile. **Have your recovery key first:** the keys may exist nowhere else.

It asks once more before it does so, and says what you would lose:

- **"3 messages are not sent yet: logging out drops them."** This counts every room, also one you have not opened, and files,
  stickers and polls too. Go back, and wait until they are out. "Some messages", without a number, may be an edit, a
  deletion, a reaction or a vote, a message that is being forwarded, or something that is just being handed over. If it says that some messages **may** not be sent yet, matrix-rat cannot tell; treat it the same way.
- **"2 files are not sent yet: logging out drops them."** They are in a message box, in this or another chat, and you have not
  pressed `Enter`; or you have, and they are still being read or uploaded; or a big one failed to upload in the browser. As soon as a
  file only waits for its turn to be sent, it is counted as a message. A voice message that you have recorded, or are recording, is
  named as well.
- **"2 drafts are not sent yet: logging out drops them."** These are texts that you have begun, in every room and thread, also one you
  have not opened since the start, or to somebody you have no chat with yet. With both it says "3 messages and 2 drafts". A message that you are editing is not counted.
- **Encrypted messages may not open again**, because key backup is not on. [Set it up](ENCRYPTION.md#recovery-key-and-key-backup) first.
- **"Logging out also deletes 12 saved messages."** That [list](GUIDE.md#saved-messages-and-reminders) and its reminders are on this
  device only, and the next login does not bring them back.
- **Earlier logins** of the same account that are [kept here](#getting-an-earlier-login-back) go as well.

The emoji you used last and the transcripts and translations kept on this device are deleted, too. The question does not name them.

A logout at the login screen says the same.

**To remove the profile altogether,** log out, quit, and delete what is left:
`rm -r ~/.local/share/matrix-rat/work ~/.local/state/matrix-rat/work`. If you only delete the folders, the session stays listed on your
account, and its key stays in your keyring if you use that.

### Getting an earlier login back

When a saved session does not open and you log in anew instead, the earlier one is not deleted. It is set aside with its keys in the
profile's folder, as `store.previous.1` (then `.2`, up to 20). To use it again:

1. Quit matrix-rat.
2. Move `store` and `session.json` out of the profile's folder into a folder of their own. Do not delete them.
3. Move `store` and `session.json` from `store.previous.1` to their place.

Messages that waited to be sent in that login go out then, also those that came back to you as drafts meanwhile. Your
drafts are the ones that login had when it ended.

**Log out** deletes the set-aside logins of the same account. Those of other accounts stay. The browser app sets logins aside as well,
but cannot open one again. All but the newest of each account are deleted there after 30 days at the earliest.
