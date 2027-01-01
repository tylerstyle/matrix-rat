# Working around the SDK and the servers

"The SDK" is `matrix-sdk` with its sister crates, all pinned to exactly 0.21.0. This page says where it,
the homeservers and a few other crates need care: what goes wrong without our code, and when that code
can go. Read it before you take out something that looks needless, before you call the SDK directly, and
before you raise its version.

Unless it says otherwise, a file is in `engine/src/matrix/`. The comment at its head tells the whole
story.

## Before you work around something new

1. Look into the SDK's issues, pull requests and `main` first. It may be known, or mended already.
2. Put the workaround in a file of its own. Its head says what the SDK does, in which version, with the
   issue's number, and what happens without us.
3. Give it a test that fails without it. If the SDK itself has to be watched, write a test that fails
   **once the SDK does better**, as `dehydrated_sdk.rs` does.
4. If a call must not be used any more, ban it in [`clippy.toml`](../../clippy.toml), see below.
5. Add a line here.

Send nothing to `matrix-rust-sdk` that an AI wrote ([DECISIONS.md](DECISIONS.md#the-project)).

## Raising the version of the SDK

- Raise all four pins in `Cargo.toml` together, and the locks of both workspaces (`Cargo.lock`,
  `fuzz/Cargo.lock`).
- `grep -rn '0\.21' engine/src --include='*.rs'` finds the places that were written for one version.
- Tests that are about the SDK and not about us: `dehydrated_sdk.rs`, `outbox/sdk_tests.rs` (what the
  rules of sending count on) and, in `session/stores/tests.rs`,
  `the_state_store_keeps_custom_values_in_the_clear_and_the_crypto_store_does_not`. If one fails, do not
  just make it fit. Its head says what has to be thought over.
- Run the tests against both homeservers, and the browser's scenarios ([TESTING.md](TESTING.md)).

## Loading messages and keeping up with the server

| File | Without it | Can go when |
|---|---|---|
| `paging.rs` | Loading older or newer messages can panic ("The chunk is not found"), and whoever waits for the page waits for good. With it, it is a failed load. After one of older messages the event caches are cleared too, at most every five minutes. In the browser no panic can be caught: there the page stops. | #5416 is fixed |
| `sync_retry.rs` | A sync that keeps failing is started again at once, without end. Ours waits 1, 2, 4 and up to 30 seconds. And some failures never pass by themselves: after two of the app's own in a row, or two answers 500 of the server, ours starts the event cache or the sync anew. | the SDK has growing pauses, and gets over such failures |
| `requests.rs` | A request that the server answers with "slow down" or an error of its own is tried again for up to 15 minutes, and what stands behind it waits. Ours tries once more. | stays, it is our choice |
| `event_cache_failed` in the worker | A room's new messages are in the SDK's memory before they are stored. If that fails once, every later sync of the room fails. This tells `sync_retry.rs` that the event cache has to start anew. | the SDK takes back what it could not store |
| `token_rejected` in the worker | A server that refuses to renew the login with "forbidden" (403) leaves the app offline for good, with no way to log in. Ours takes it for a session that has ended and keeps the device. | the SDK takes that answer for the end of the session |
| `stop_sync` in the worker | A sync that is stopped right after its start goes on. Ours waits a moment, and tells it again. | the SDK's `stop` cannot be missed |
| `latest.rs` | A room can miss its line in the room list after the first sync. And an edited message is judged by the encryption of the original, not of the edit. | the SDK listens before the first answer comes in, and looks at the edit's own encryption |
| `convert/repeats.rs`, `EventDedup` | Nothing that we know of. An event that is twice in a timeline is shown once. The causes were mended in the SDK by 0.21.0 (#7284, #7570). | nobody has seen its line in the log for a few releases |
| `search_history.rs` | Search in busy rooms does not reach back 13 weeks. The SDK takes ten batches for each room and week. | the SDK has no such limit |
| `web/time_zone.js` | In the browser every page of older messages makes the app stand still, the longer the more are loaded: on a phone more than a second with 1,500 of them. The SDK puts dividers between the days, which we do not use and cannot switch off. For them it asks jiff for the time zone at every message, and jiff asks the browser each time: it has no clock there to keep an answer by, and without a time zone database it keeps none anyway. Ours keeps the browser's answer for five minutes. | the browser check `older-messages` says that the SDK no longer asks at every message: because it lets us leave the dividers out, or because jiff keeps the answer, also the one that it knows no such zone |
| `media_store.rs` | In the browser a file takes about 21 times its size in memory while it is stored. Ours keeps large ones out of the SDK's store. | the SDK encrypts and stores the bytes as they are, without JSON and base64 |

## Rooms and members

| File | Without it | Can go when |
|---|---|---|
| `late_members.rs` | Somebody who has just joined cannot read what is written next, on a server that tells of them in the timeline only. | the SDK takes member changes from the timeline |
| `late_members/since_encrypted.rs`, `late_members/on_its_way.rs` | On such a server, when a room becomes encrypted, its messages are encrypted for whoever was in it when its list of members was fetched last. | the same |
| `late_devices.rs` | What waited during an outage goes out before new devices are known, and these can never read it. | the SDK asks after an outage by itself, with a time limit |
| `direct/members.rs` | A page of the browser app that was frozen writes a list of members into its stores that it had asked for before. Where it may not write any more, `web/db_gate.js` refuses that, and a page that is still the owner has to load again. (How the two go together: `matrix/fence.rs`.) | the SDK's stores know a write fence |
| `direct/identities.rs` | The same for who somebody is and which devices they have. | the same |
| `late_devices.rs`, `CryptoHandle::ask_for_devices` | The same for the devices of the people in a room, which are asked for after an outage. | the same |
| `direct/timelines.rs` | The same for whether a room is encrypted. The SDK asks for that by itself when it opens the first timeline of a room that was only just joined. | the same |
| `direct/timelines.rs`, `Door::open_timeline_at` | A message that is jumped to as the write fence goes up cannot be opened again in this session: the SDK keeps an entry for the messages around it, without the messages. | the SDK makes the entry only once the messages are there, as it does for rooms and threads |
| `names.rs` | Rooms are called "2 people", or after somebody who is no longer invited. | the SDK works the name out again when the members are loaded, and when one changes in the timeline |
| `still_joined.rs` | A room that was just joined looks like an invitation, also after a restart. | a late answer no longer wins over a join |
| `left.rs` | A room that was left comes back into the list. | an answer that was late, or names the room once more, no longer brings it back |
| `notify/own_members.rs` | No notifications and no counts in rooms where the server does not send our own membership. Ours fetches the members once. | servers send it |
| `notify/thrown_away.rs` | Right after a join we are told of messages from before it. While the SDK takes the room for an invitation still, it tells of its messages and does not keep them. Ours asks the server for their order. | a late answer no longer wins over a join, or the SDK keeps the messages |
| `creators.rs` | In a room of version 12 its maker looks like somebody without rights, as long as the room's first event is not in the store. | the SDK asks for that event |
| `bridge.rs` | The name of the bridge is missing, and its messages have a warning mark. The SDK does not ask for the bridge's state, and does not take in a change of it that comes in the timeline. | the SDK does both |
| `levels.rs`, `own_lists.rs` | A change of one entry (a role, an ignored person) takes back what another client changed meanwhile. The SDK starts from its own store, which can be behind. Ours starts from what the server has now. | the SDK does so too, and keeps fields that it does not know |

## Encryption

| File | Without it | Can go when |
|---|---|---|
| `unwedge.rs` | An encryption session between two devices that broke stays broken, and messages say "sender not confirmed". Two gaps stay, see [the known limits](PLAN.md#4-known-limits). | #3427 and #7488 are fixed |
| `own_keys.rs` | The server has lost this device's keys, and nobody can write to it any more. The keys are sent anew. | the SDK looks after them |
| `recovery.rs` | Setting up recovery leaves an account without a cross-signing identity, and a new recovery key leaves a copy of the secrets for the old one. | the SDK does both |
| `invite.rs` | An invitation hands over the keys to past messages without asking. | the SDK lets the caller choose for each invitation |
| `verify/elsewhere.rs`, `verify/late.rs` | A request to verify stays open that another device has answered, or never shows because its key came late. | the SDK sees both |
| `dehydrated.rs` | The device that catches messages while the user is logged out is replaced each week without being emptied: the keys in it are lost. | the SDK's `start` empties the old one first. No test tells us. |
| `dehydrated/drain.rs` | When that device is emptied, a worse copy of a key takes the place of a better one. | the test in `dehydrated_sdk.rs` fails |
| `crypto_handle.rs` | Nothing of ours reaches the store of keys and the verifications of the running client. The files for verifying, devices, keys and leaving a room need it. | the SDK opens both to us |

## Sending

| File | Without it | Can go when |
|---|---|---|
| `outbox/gate.rs` | The SDK's switch for all rooms starts every queue, also where something has to wait. | stays: only one place may turn a queue on |
| `refused_token.rs` | A message that was refused because the session was over blocks its room after the next login. | the SDK takes the mark off after any login |
| `rooms/as_written.rs` | In a room that is opened anew, texts that wait stand above the photos that were sent before them. | the SDK lists both in one order |
| `rooms/noted.rs` | A change of a message that is just being sent waits beside the queue. The SDK makes the edit once the message has arrived. If it has not got the message in its cache then, it asks the server, and if that gives nothing it drops the change with a line in its log. Not mended: in a room of which nothing has come yet, such as one just joined, a change that was refused and thrown away goes on being shown until a sync brings the message. | the SDK keeps the change, or tells of it |
| `rooms/refused.rs`, `held_up/refused.rs` | The SDK wakes the task that sends before it announces what there is to send (`main` is the same on 2027-01-01). Right behind a message that has just gone out, the next message, file or deletion may be refused first. The timeline drops that news, as it knows nothing of the kind yet, and then shows it as on its way for good, with nothing to try again. The same comes of news that the timeline misses: no more than 32 wait for it. Not mended, as nothing is lost: if the server *takes* a message before it is announced, a second one stands beside it as on its way, until a sync brings the message with the number it was sent with. | the SDK announces first, and the timeline looks into the queue after it has missed news |
| `rooms/refused.rs`, `held_up/refused.rs`, `convert/unsent_edit.rs` | The server refuses an edit of a message that was just being sent, a reaction to one (if a sync brings the message before the answer to the request), or a vote. The timeline does not know it, so there is no mark, the chat shows the old text, nothing can be tried again or thrown away, and all that is sent in the room later waits behind it. | the timeline tells of all that was refused, and of votes too |
| `held_up/refused.rs`, `rooms/to_show.rs` | A vote that waits to be sent is counted in its poll, and nothing says that the others do not see it yet. | the timeline tells how far a vote is |
| `rooms/polls.rs` | A poll is ended by the time of this computer's clock, and votes are missing or too many. | the SDK takes the server's time |
| `rooms/changed_polls.rs` | A poll that is changed before the server has it goes on showing the old question and answers until a sync brings it, and its old `✕` if it had been refused. | the timeline takes in the change of a poll in the queue as it does that of a text |

## Streams, wakers and errors

- **Never keep a stream of the SDK half polled.** Some hold a connection to the store while they are
  asked for the next item, and there are only a few. In a `select!` beside other work that needs one,
  both wait for good. Give the stream a task of its own, like `Changes` in `identity.rs`.
- **Poll with the task's own waker.** `now_or_never` and a waker that does nothing leave a chain in the
  SDK's room list that overflows the stack when it is dropped. Use `next_now` and `now` from
  `engine/src/wakers.rs`.
- **Poll a state of the SDK only after it woke you.** Each poll that finds nothing new leaves one more
  waker with it (`eyeball`'s `Subscriber`), for as long as the value stays. In a loop that turns for
  other reasons too, wrap it in `Woken` from the same file.
- **An error of the SDK is not `Send` in the browser.** `.sdk()?` (`SdkResult` in `sdk_error.rs`) makes
  an `anyhow::Error` of it.
- **The cause of an error of the SDK is not always in its `source()`.** Many of its types pass on the
  source of the error in them and not that error, so a walk along the causes misses a request that
  failed. `logsafe::request` finds it.
- **`get_room_preview` hides why it failed.** It asks in several ways and says at last that it knows too
  little, also where nobody answered. `matrix/directory.rs` takes the reason from its own request beside it.
- **Nothing secret goes into the state store as a custom value.** The terminal's store writes it as it
  is. The store of keys encrypts it.

## Calls that clippy refuses

`clippy.toml` bans calls and says for each what to use instead. The groups:

| Banned | Use |
|---|---|
| Whatever blocks its thread: `sleep`, `join`, `block_on`, waiting for a program | a task, or a thread of its own |
| `Terminal::clear` of ratatui: it asks the terminal for the cursor | `terminal::clear` in `engine/src/shell/` |
| `paginate_backwards`, `paginate_forwards` | `paging::backwards`, `paging::forwards` |
| `Room::display_name`: it can overwrite the name that the sync has just stored | `matrix::room_display_name` |
| `Room::leave` | `manage::leaving`, which decides on the older rooms that go along |
| Whatever loads the members of a room: `members`, `get_member` and others | `Door::load_members`, or `Door::anew_after_the_fence` |
| Asking for somebody's identity: `request_user_identity` | `Door::ask_for_identity`, or `Door::ask_for_identity_whenever` where the answer is missed as long as it is not there |
| Asking whether a room is encrypted: `latest_encryption_state`, `request_encryption_state` | `Door::encrypted` before something goes there, `Door::encrypted_now` for whoever only wants to know |
| Opening a timeline: `TimelineBuilder::build`, `RoomExt::timeline` | `Door::open_timeline`, within `Door::unless_fenced` where nobody can wait, as in the worker's loop. `Door::open_timeline_at` for one at a message |
| Decoding a picture without a limit | `images::decode_pixels` |
| Turning a send queue on or off, `Client::resume` | tell the `Outbox` what happened |
| `now_or_never` and wakers that do nothing | `engine/src/wakers.rs` |

A `watch::Ref` must not live across an `.await`: it is a read lock on the value. In the browser the
clocks of `std` panic, so [`scripts/wasm32/clippy.toml`](../../scripts/wasm32/clippy.toml) bans them
there as well: use `crate::time`. The two files are kept alike by a test, so put a new ban into both.

Where a banned call is right, say why: `#[expect(clippy::disallowed_methods, reason = "…")]`.

## Crates that are kept here with changes

Each has a `PATCHES.md` with every change, its reason and its tests. Read it before you update the
crate.

| Crate | What is different | Can go when |
|---|---|---|
| [`eyeball-im-util` 0.11.0](../../engine/vendor/eyeball-im-util/PATCHES.md) | Items that are equal are sorted by their place, so that thousands of rooms that are alike need no deep stack. | it breaks ties itself, or `imbl` no longer goes one level deeper for each equal item |
| [`ruma-html` 0.10.0](../../engine/vendor/ruma-html/PATCHES.md) | Limits for the size, depth and attributes of a message's HTML, and a check of the schemes in every attribute. | a release has both |
| [`syntect` 5.3.0](../../engine/vendor/syntect/PATCHES.md) | A line of code cannot take for ever to colour. Fewer features. | a release after 5.3.0 has `parse_line_with_timeout` (#708) and the mended loops (#706, #725) |
| [`ratzilla`](../../web/vendor/ratzilla/PATCHES.md) | It draws the browser app: only the part we use, styles that the page's strict security policy allows, dimmed colours, speed, wide characters. | see "Drop when" under each entry |

The first two replace the crate everywhere, by `[patch.crates-io]` in `Cargo.toml` and again in
`fuzz/Cargo.toml`. The others are dependencies by path.

Unmaintained crates that come with others are listed in [`deny.toml`](../../deny.toml), each with the
reason why it may stay.

## Homeservers

The app is tested against Continuwuity (26.11) and Tuwunel (2.1). A test that passes on one can fail on
the other, because they differ.

Continuwuity:

- tells who joined or left a room in the timeline only, not among the room's state (`late_members.rs`,
  `names.rs`);
- does not know `$ME`, so our own membership of a room does not come along (`still_joined.rs`,
  `notify/own_members.rs`, `notify/thrown_away.rs`);
- can hold back for half a minute that somebody has a new device (`late_devices.rs`);
- gives no refresh tokens;
- sends only the text of a thread's newest reply, so the list of threads shows no "who and when";
- lets one address ask 30 times a minute without a login, which a login by QR code can reach
  (`requests.rs`);
- now and then fails on one position of a sync, again and again (`sync_retry.rs`, and
  [TESTING.md](TESTING.md#against-a-homeserver) for what that does to a test).

Tuwunel:

- gives refresh tokens;
- up to 2.1.1 answers "forbidden" when a device that was signed out renews its login. The app keeps the
  device then, and after the next login the server has no keys of it (`own_keys.rs`);
- answers 403 when older messages are asked for in a room that was left.

Do not write code for one server by its name. Look at what the answer says, as these files do.
