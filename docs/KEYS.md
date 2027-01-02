# Keys

Every key of matrix-rat, and how to change them. In the program, `F1` shows the same list with your own
changes in it.

## The ten that matter

| Key | Does |
|---|---|
| `Enter` | sends what you wrote. On a message: replies to it |
| `Shift-Enter` or `Alt-Enter` | line break |
| `↑` | goes from the message box into the messages, and on to older ones |
| `m` | on a message: the menu of what you can do with it |
| `Esc` | one step back: closes a window, gives up a reply, leaves a thread, closes the chat |
| `Ctrl-K` | finds a room |
| `Alt-N` | opens the next room with something new |
| `Ctrl-P` | the command palette: finds any command by its name |
| `F1`, `F2` | all keys, settings |
| `Ctrl-Q` | quits. It asks first if that loses something, such as a voice message that you have not sent |

The mouse works, too: click to focus or open, right-click for a menu, scroll anything, drag the edge of
the room list.

In the tables below, the last column is the action's name in the config file. You need it only to
[change a key](#changing-keys).

## Everywhere

| Key | Does | Action |
|---|---|---|
| `Tab`, `Shift-Tab` | next, previous pane | `focus_next`, `focus_prev` |
| `Alt-1`, `Alt-2`, `Alt-3` | room list, messages, message box | `focus_sidebar`, `focus_timeline`, `focus_composer` |
| `Alt-←`, `Alt-→` | to the room list, back to the chat | `focus_left`, `focus_right` |
| `Alt-↑`, `Alt-↓` | to the messages, to the message box | `focus_up`, `focus_down` |
| `Esc` | one step back | `back` |
| `PgUp`, `PgDn` | scroll the messages | `page_up`, `page_down` |
| `Ctrl-K`, `Alt-R` | find a room | `focus_room_filter` |
| `Ctrl-↑`, `Ctrl-↓` | previous, next room | `room_prev`, `room_next` |
| `Alt-N` | room with the newest notifications; again for the next one | `room_active` |
| `Alt-P` | the room you were in before | `last_room` |
| `Alt-U` | first unread message | `jump_to_unread` |
| `Alt-X` | what was not sent in this room and holds up the rest | `go_to_not_sent` |
| `Alt-O` | show only unread rooms | `filter_unread` |
| `Alt-D` | show only people | `filter_people` |
| `Alt-S` | next space, then all rooms | `space_next` |
| `Ctrl-B` | hide or show the room list | `toggle_sidebar` |
| `Ctrl-N` | join a room, start a chat, create a room or a space | `new_room` |
| `F4` | room info, room settings, members | `room_info` |
| `Ctrl-F` | find in this room | `search` |
| `Ctrl-G` | search all rooms | `search_all` |
| `Alt-E` | emoji picker | `emoji` |
| `Alt-A` | attach a file | `attach` |
| `Alt-M` | start or stop recording a voice message | `record_voice` |
| `Menu` | menu for what has the focus | `context_menu` |
| `Ctrl-P` | command palette | `palette` |
| `F1` | all keys | `help` |
| `F2` | settings | `settings` |
| `F3` | next theme | `cycle_theme` |
| `Ctrl-Z` | suspend to the shell (`fg` brings it back) | `suspend` |
| `Ctrl-Q` | quit | `quit` |

`Ctrl-C` does not quit. It clears what you are writing, with the files attached to it.

`Esc` with nothing left to step back from closes the chat and goes to the room list. If you do not want
that, turn off **Esc closes the chat** in the settings.

## Room list

| Key | Does | Action |
|---|---|---|
| `↑`, `↓` | previous, next room | `sidebar_up`, `sidebar_down` |
| `Enter` | open the room and start typing | `sidebar_open` |
| any letter | filters the list by name (`Esc` clears it) | |
| `?` | all keys | `help` |

Once the filter has text, or after `Ctrl-K`, `Alt-R` or a click on it, every letter and character goes into
it, also those that are keys in the list. When you empty the filter, they are keys again.

## Messages

These work while a message is selected.

| Key | Does | Action |
|---|---|---|
| `↑`, `↓` | older, newer message; `↓` from the newest goes to the message box | `select_older`, `select_newer` |
| `End` | newest message | `jump_to_newest` |
| `Enter` | reply | `reply` |
| `t` | open its thread, or start one | `open_thread` |
| `r` | react | `react` |
| `e` | edit (your own) | `edit` |
| `Del` | delete | `delete` |
| `c` | copy the text | `copy` |
| `C` | copy a code block | `copy_code` |
| `o`, `v` | open the link, picture or file | `open` |
| `O` | open the picture or file in your desktop's program | `open_external` |
| `s` | save the picture or file | `save` |
| `p` | go to the message it replies to | `jump_to_reply` |
| `b` | save for later; again: take off the list | `save_for_later` |
| `B` | your saved messages and reminders | `saved_messages` |
| `P` | pinned messages of the room | `open_pinned` |
| `T` | threads of the room | `threads` |
| `i` | details: who, when, edits, who has read it | `message_details` |
| `m` | menu | `context_menu` |
| `d` | try decrypting again | `retry_decryption` |
| `V` | open the room's call in the browser | `open_call` |
| `x` | play or stop a voice or audio message | `play_audio` |
| `Space` | pause or go on (with mpv, or in the browser) | `pause_audio` |
| `←`, `→` | 5 seconds back, forward (with mpv, or in the browser) | `audio_back`, `audio_forward` |
| `X` | playback speed: 1×, 1.25×, 1.5×, 2× | `audio_speed` |
| `W` | transcribe a voice or audio message, [once set up](SETTINGS.md#transcripts-and-translations) | `transcribe` |
| `L` | translate, [once set up](SETTINGS.md#transcripts-and-translations) | `translate` |
| `?` | all keys | `help` |

## Message box

| Key | Does | Action |
|---|---|---|
| `Enter` | send | `send` |
| `Shift-Enter`, `Alt-Enter` | line break | `newline` |
| `↑` in the first line | into the messages | `select_older` |
| `Alt-V` | write in your editor | `compose_in_editor` |
| `Alt-I` | attach the picture in the clipboard | `paste_picture` |
| `Alt-L` | listen to the voice message waiting to be sent | `play_voice_note` |
| `Tab` or `Enter` | take the marked completion | |
| `Backspace` in an empty box | take off the last attached file | |
| `Ctrl-A`, `Ctrl-E` | start, end of the line | |
| `Ctrl-←`, `Ctrl-→` | a word back, forward | |
| `Ctrl-W` | delete the word before the cursor | |

If `Shift-Enter` sends instead, your terminal does not tell it from `Enter`. Use `Alt-Enter`.

## Windows

The line at the bottom of each window names its keys. These hold in all that list something:

| Key | Does |
|---|---|
| `↑`, `↓`, `PgUp`, `PgDn` | move |
| `Ctrl-N`, `Ctrl-P` | down, up. In the command palette it is `Alt-P` for up, because `Ctrl-P` closes it |
| `j`, `k` | down, up, where no text field takes the letters |
| `Home`, `End` | first, last, unless you are in a text field |
| `Esc` | close |

| Where | Keys |
|---|---|
| Picture viewer | `←` `→` or `h` `l` older, newer picture · `s` save · `O` open in another program · `Esc` back |
| Quick reactions (`r`) | `1` to `7` react · `+`, `Space` or a letter for all emoji |
| Emoji picker | type to search · `Alt-←` `Alt-→` (or with `Shift`) previous, next section · `Shift-Enter` insert and stay · `Tab` use this pack in all rooms |
| Message details (`i`) | `v` the event as the server sent it · `c` copy |
| Saved messages (`B`) | `Enter` go there · `r` reminder · `Del` remove |
| Pinned messages (`P`) | `Enter` go there · `Del` unpin |
| Threads (`T`) | type to filter · `Tab` only mine · `Enter` open |
| Media and files | `Enter` open · `s` save |
| Members, in room info (`F4`) | type to filter · `Enter` user info · `Alt-R` role · `Alt-B` ban · `Alt-I` ignore or stop ignoring · `Del` remove, or lift a ban |
| Join requests, in room info | `Enter` accept · `Del` decline · `Alt-B` decline and ban |
| Rooms of a space, in its info | `Enter` open · `Space` suggest or not, while the filter is empty · `Del` twice: take out of the space |

**A question wants a key of its own.** The `Enter` that led to a question does not answer it, however long
you hold it down. Let go, and press again a moment later. A double click does not answer it either.

**A list in a window that has just changed** does not take a click for a moment, so that you never hit
the wrong entry. Lists in which a key acts at once take no key then, either. An answer of a poll and a
reaction wait, too, if something else stood there just before. And if one of them stood there just before, a click is
not for what came after it. The status line says so. Look, then try again.

## Actions without a key

You reach these from a menu or with `Ctrl-P`. Give any of them a key if you use it often.

| Action | Does | Belongs under |
|---|---|---|
| `close_chat` | close the chat and show the room list | `global` |
| `toggle_unread` | mark the room as read or unread | `global` |
| `mark_all_read` | mark all rooms as read | `global` |
| `jump_to_date` | jump to a date | `global` |
| `space_prev` | previous space | `global` |
| `space_info` | the space's info and rooms | `global` |
| `gallery` | media and files of this room | `global` |
| `create_poll` | start a poll | `global` |
| `stickers` | send a sticker | `global` |
| `send_notice` | send a notice | `global` |
| `invite_user` | invite someone to this room | `global` |
| `leave_room` | leave this room | `global` |
| `accept_invite`, `decline_invite` | accept, decline an invitation | `global` |
| `withdraw_knock` | withdraw your request to join | `global` |
| `close_thread` | close the thread | `global` |
| `archive_room` | write this room to a Markdown file | `global` |
| `catch_up` | summarise what is unread | `global` |
| `decline_call` | decline a call | `global` |
| `doctor` | what the app found here | `global` |
| `start_verification` | verify this device, or see its encryption | `global` |
| `identity_changes` | people whose identity changed | `global` |
| `accept_identity` | accept a changed identity | `global` |
| `withdraw_verification` | withdraw a verification | `global` |
| `sidebar_top`, `sidebar_bottom` | first, last room | `sidebar` |
| `jump_to_oldest` | oldest loaded message | `timeline` |
| `delete_with_reason` | delete, with a reason | `timeline` |
| `forward_message` | forward to another room | `timeline` |
| `pin_message` | pin or unpin | `timeline` |
| `remind_me` | remind me of this message | `timeline` |
| `user_info` | who wrote it | `timeline` |
| `transcribe_again`, `translate_again` | make a new transcript, translation | `timeline` |
| `go_to_new_room`, `go_to_old_room` | from a replaced room to the new one, and back | `timeline` |
| `edit_last` | edit your last message | `composer` |
| `cancel_compose` | give up a reply or an edit | `composer` |

## Changing keys

**In the program:** `F2`, then **Key bindings**. `Enter` on an action, then press the new key. `Del`
takes the key away, and `r` brings the default back. `R` puts all keys back to the default preset, also
if you use the vim one.

**In the file** `~/.config/matrix-rat/config.toml`:

```toml
preset = "vim"            # or "default"; leave it out for the default

[keys.global]
settings = "f5"
cycle_theme = "none"      # no key; [] does the same

[keys.timeline]
reply = ["enter", "R"]    # two keys

[keys.composer]
edit_last = "f8"
```

There are four places: `[keys.global]` for everywhere, `[keys.sidebar]` for the room list,
`[keys.timeline]` for the messages, `[keys.composer]` for the message box. An action usually goes under
the place whose table it stands in above. Under another place, its key counts there.

- A key set for one place wins there over the same key in `global`.
- If you give one key to two actions in the same place, the later one in the file gets it, and
  matrix-rat says so when it starts.
- Letters without `Ctrl` or `Alt` always type in the message box. You cannot bind them there.
- If you take away every key for `quit`, `Ctrl-Q` comes back, so that you cannot lock yourself in.
- The key that opens the settings, the palette, a search, the room info or a menu also closes it,
  whichever key you choose.

### How keys are written

| | |
|---|---|
| With | `ctrl-`, `alt-`, `shift-`, as in `ctrl-q`, `alt-up`, `shift-enter` |
| Named | `enter`, `esc`, `tab`, `backtab` (`Shift-Tab`), `space`, `backspace`, `del`, `ins`, `home`, `end`, `pgup`, `pgdn`, `up`, `down`, `left`, `right`, `menu`, `f1` to `f12` |
| Characters | any single one: `e`, `R`, `/`, `?` |

Terminals cannot tell some keys apart, so matrix-rat refuses these:

- `ctrl-i`, `ctrl-m` and `ctrl-[`: for a terminal they are `Tab`, `Enter` and `Esc`.
- `ctrl-c`: it always clears what you are writing.
- `shift-` with a character: write `"R"`, not `"shift-r"`. Together with `ctrl-` or `alt-`, leave
  `shift-` out.

## The vim preset

`preset = "vim"`, or the preset in **Settings → Key bindings**, keeps all keys above and adds these:

| Where | Keys |
|---|---|
| Room list | `j` `k` down, up · `g` `G` first, last room · `l` to the messages · `i` to the message box · `/` find in this room |
| Messages | `j` `k` newer, older message · `g` `G` oldest, newest · `h` to the room list · `l` or `i` to the message box · `/` find in this room |
| Message box | `Esc` to the messages |

Some things change with it:

- `Esc` goes back and forth between the message box and the messages. It no longer gives up a reply or an
  edit, leaves a thread, or closes the chat. For that, give `back` a key under `[keys.composer]`, for
  example `back = "alt-q"`.
- `Ctrl-C` gives up a reply or an edit, too. With a reply, it also clears what you typed and attached.
- `i` no longer opens the message details. Give `message_details` another key if you want one.

## In the browser

Browsers keep some keys for themselves, `Ctrl-N` among them. Use the command palette for those. Not
there at all: quitting and suspending, `Ctrl-G`, `Alt-V`, `Alt-I`, `O`, `W` and `L`. `Alt-M` and `Alt-L`
work once **Record voice messages** is on in the settings. For phones, the key bar, and accents on a Mac
see [BROWSER.md](BROWSER.md).
