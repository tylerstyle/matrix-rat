# Why things are as they are

Decisions that somebody could undo without knowing that they were made. Look here before you change how
something looks or behaves on purpose. If you want one of them changed, open an issue first. How the
code is put together is in [ARCHITECTURE.md](ARCHITECTURE.md), the reasons behind the browser app in
[WEB-PHASE-2.md](WEB-PHASE-2.md).

## The project

- **The licence is Apache-2.0,** and no code goes in that does not fit. `faro`, another client that
  ideas came from, is AGPL-3.0: take up its ideas, never its code.
- **It is not a fork.** iamb, the best known terminal client, is built around modal keys and knows the
  mouse only for scrolling. No code of it is in here.
- **The three packages are not on crates.io.** The engine has no interface that others could rely on.
- **The home is the project's own Forgejo.** GitHub is a mirror, for issues and releases.
- **A published tag never moves.** A fix is a new release.
- **No Windows build.** [INSTALL.md](../INSTALL.md#on-windows-with-wsl) says how to run it under WSL.
- **Nothing written by an AI goes to `matrix-rust-sdk`,** no code, no issue text, no review. Bugs of the
  SDK are worked around here ([SDK-WORKAROUNDS.md](SDK-WORKAROUNDS.md)).

## Building

- **`matrix-sdk` and its sister crates are pinned exactly.** Every minor release changes interfaces, and
  many workarounds are written for one version.
- **A panic unwinds** in the release build. `panic = "abort"` makes a smaller program, but then one bad
  picture ends the whole app. In the browser a panic always ends the page.
- **The terminal's build is optimised for speed, the browser's for size,** because the page has to
  download it. The crates that encrypt are built for speed in both.
- **`cargo build` at the root leaves the web package out.** trunk builds it, in `web/`.
- **`unwrap` and `expect` are refused outside tests.** A place that cannot fail says why, with
  `#[expect(…, reason = "…")]`.

## The app

- **Few keys, none of them modal,** mouse and arrows first. The `vim` preset is there for who wants it.
- **`↑` from the message box goes into the messages.** It does not begin an edit or a reply.
- **What is typed is Markdown,** plus slash commands. There is no bar with formatting buttons.
- **"Join a room" and browsing public rooms are one entry.** An address goes there, words search.
- **The filter chips above the room list stay visible,** also when no filter is on.
- **In the rooms bar the rooms come before the bar's own label** where the line is short, and counts are
  small raised digits.
- **Messages in a row by one person are parted by a muted `·`,** not by a repeated name.
- **The symbols of the message box are emoji,** for now.
- **Code is coloured with syntect,** whose grammar files have a licence of their own. That was accepted,
  for now.
- **Pictures in the terminal** use the kitty graphics protocol, or coloured half blocks elsewhere. There
  is no sixel and no iTerm2 protocol: `O` opens the picture in the system's viewer.
- **One window for each profile.** Two accounts are two profiles.

## Privacy and safety

- **No unlock prompt in the browser, no lock screen in the terminal.** The computer's own lock is the
  lock.
- **Pictures and videos go out as they were attached,** with their metadata. A setting takes it out of
  pictures.
- **The microphone is not asked for** in the browser before recording is switched on in the settings.
- **A changed encryption identity is a warning.** It never blocks sending.
- **A key backup that another app made without recovery** is neither used nor replaced.
- **A room that was replaced leads to its successor, and the user joins it.** Nothing is joined for
  them. A bridged room cannot be upgraded here, since the bridge may not follow.
- **A push notification of the closed browser app names the room and the sender,** never the text. It
  goes through a gateway of the server's own, to the push services that the gateway knows, and is off
  until the user switches it on on that device.
- **Search through older history is on by default.** For 100,000 messages in 100 rooms that costs about
  236 MB on the disk and half an hour in the background, once.

## Sound, video and bridges

- **Voice messages are Opus at 64 kbit/s, without echo cancellation** and the like. On an iPhone these
  switch the microphone to the narrow sound of a call.
- **A recording in the browser ends after 10 minutes** or at 16 MiB, with a note half a minute before.
- **Playing a video and downloading a file end in the browser at 100 MB on phones and 250 MB on
  computers.** Both have the same limit, so that nobody is offered a download that cannot work. What the
  browser sends ends at 100 MiB everywhere.
- **"via Signal" stands in the header of a bridged room and nowhere else.** A message that the room's
  own bridge encrypted has no warning mark; one that anybody else encrypted for its sender has.

## Not wanted

These were thought about and turned down. Please ask before you build one.

- A plugin system, sticker packs beyond the picker, an image generator, a lock screen, a chat in a
  window of its own, several accounts in one window, a notice in the terminal that there is an update.
- Feeds or Home Assistant that post into rooms: that is a job for the server.
- Sending later (MSC4140), sticky events (MSC4354), ticks for what a bridge delivered, replacing the
  file of a sent message, blocking invitations.
- Ready-made answers for agents, and a mode for ssh from a phone: the browser app serves that better.
- A macOS version, AUR and `.deb` packages, building the browser app from source in Nix.
- **Right-to-left scripts:** ratatui has no support for them, and terminals do not agree with each
  other.
- **A mode for screen readers and pipes, line by line:** worth having, but the app's state would have to
  be free of the terminal first.
- **An encrypted vault:** the SDK's store is encrypted already, with a key from the system's keyring.
- **LiveKit's own library in the terminal,** for calls: it brings a prebuilt WebRTC of over 150 MB.
