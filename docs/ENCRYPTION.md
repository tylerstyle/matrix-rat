# Encryption and your devices

How to keep your encrypted messages readable, how to verify devices and people, and what each warning means.

## The short version

- **Set up recovery and keep the recovery key safe**, away from the devices it protects. It opens your older messages on a new
  device, and it helps when all your devices are gone. ([How](#recovery-key-and-key-backup))
- **Verify every new device of yours**, by comparing emoji with another one or by entering the recovery key.
  ([How](#verifying-a-device-of-yours))
- **Look at the list of your sessions now and then**, and sign out what you do not know. ([How](#your-sessions))

All of this is in the settings (`F2`, under **Account**) and in the command palette (`Ctrl-P`).

## What the warnings mean

### In the status line

Click the warning to do something about it.

| It says | It means | What to do |
|---|---|---|
| `⚠ unverified device — verify` | Nobody can be sure yet that this device is yours. Older messages may stay locked. | [Verify it](#verifying-a-device-of-yours). |
| `⚠ keys missing — fix` | This device is verified, but did not get your signing keys. It cannot verify other devices or people, and older messages may stay locked. | Verify it again with another device, or enter your recovery key. |
| `⚠ your identity was replaced — details` | Your account has another encryption identity than the one this device knew. | If that was not you, act at once: [what to do](#when-your-own-identity-was-replaced). |
| `⚠ this device's keys are gone — details` | Your server has lost this device's keys. Others cannot encrypt for it. | [Read on here](#when-the-server-lost-this-devices-keys). |
| `⚠ encryption not set up — set up` | Your account has no encryption identity yet. | Click it, or better [set up recovery](#recovery-key-and-key-backup), which does both. |
| `◆ verification request — answer` | A device or a person wants to compare emoji with you. | Answer it, if you expect it. |

Where there is little room the words are shorter, such as `⚠ identity replaced`.

### Above a chat

| It says | What to do |
|---|---|
| `⚠ Bob's identity changed` | [Ask Bob](#when-somebodys-identity-changes) another way, then accept it. |
| `⚠ Bob's verified identity changed` | The same, but take it more seriously: you had verified Bob. |
| `⚠ Bob: your verification no longer counts` | [Your own identity was replaced](#when-your-own-identity-was-replaced). Verify this device first, then Bob. |
| `⚠ 3 people's identities changed` | **Details** lists them; deal with them one by one. |

### On a message

Press `i` on the message for details.

| It says | It means |
|---|---|
| `⚠` beside the name, *from an unverified device* | The sender has not verified the device it came from. If it matters, ask them another way. |
| `⚠` beside the name, *sender is no longer verified: see their details* | You had verified them, and that does not hold any more: their identity changed, or yours did. |
| `⚠` beside the name, *sent on the sender's behalf (not this room's bridge)* | Somebody else sent it in their name. Messages that come through the room's own bridge have no such mark. |
| *not encrypted* | It came without encryption into an encrypted room, so your server could read it. |
| *sender not confirmed* | Its key did not come straight from the sender's device. Usual for older messages on a new device. |

### In place of a message

A message that cannot be read says why. Press `d` on it to look for its key once more.

| It says | What to do |
|---|---|
| *the key for this message has not arrived* | Wait a moment. If it says that your recovery key may bring it, enter that: **Enter recovery key…** in the message's menu. |
| *sent before this device was logged in* | Verify this device or enter your recovery key, whichever it names. Without a key backup, only a [key file](#message-keys-in-a-file) from another device helps. |
| *sent before you joined the room* | Nothing, unless somebody shares the keys with you. |
| *the sender shares keys with verified devices only* | Verify this device. |
| *the sender's device did not share the key* | Try again later: the key may still come from another device of yours, or from the sender. |
| *Not decrypted: the sender is no longer verified*, or *sent from a device …* | It is not shown because its sender does not pass the checks. See the sender's details. |

## Verifying a device of yours

A new login asks for your recovery key. That is one way, comparing emoji is the other:

1. Click `⚠ unverified device — verify` in the status line, or open **Settings → Encryption**.
2. Accept the request on another device of yours that is verified.
3. Compare the emoji on both screens. Press **They match** on the other device first, then on the new one.

**If the emoji match and this device still is not verified,** the other device was not verified itself, or your encryption was reset
a short time ago. Do it again with a device that is verified, or enter your recovery key.

Some apps do not keep your account's main key with the recovery key. Then the recovery key opens your older messages, but you still
have to compare emoji. matrix-rat tells you.

**If no verified device and no recovery key are left,** your encryption identity has to be reset. matrix-rat cannot do that; use
another app such as Element. Older messages that no device can read any more are lost then.

## Recovery key and key backup

With a key backup, your server keeps the keys to your messages, encrypted. Only your **recovery key** opens it. Log in on a new
device, enter the key, and your older messages are readable there.

**Settings → Key backup** says in plain words whether there is a backup, whether this device uses it, and what is missing.

| Key | Does |
|---|---|
| `s` | sets up key backup and recovery |
| `k` | enters your recovery key on this device |
| `r` | makes a new recovery key; the old one stops working |
| `c` | [catches messages](#catching-messages-while-you-are-logged-out) while you are logged out |
| `e`, `i` | exports or imports [message keys](#message-keys-in-a-file) (terminal app) |

**Setting it up:** press `s`. Your server may ask for your password, or for your approval on its web page.

**The key is shown once.** Copy it (`c`) or save it as a text file (`s`), put it somewhere safe, and choose **I've saved it**. If
matrix-rat ends before that, the next start says so and offers to make a new one. Copies stay in your clipboard (and a clipboard
manager), in the terminal's scrollback and in the browser's downloads: clean up there.

**Lost the key?** Make a new one with `r`, on a verified device that has all your keys.

**When it is greyed,** it says why. The two reasons that need another app:

- *a backup from another app is there*: matrix-rat does not replace it. Connect it in that app (Element: **Settings → Encryption**), or
  verify this device with one that uses it.
- *this device lacks signing keys*: set it up in the app that created your encryption identity.

If one of your verified devices sets up a new backup, the others get its key from it, encrypted. You do not have to type anything.

## Your sessions

**Settings → Sessions** lists where your account is logged in, with a warning for every session that is not verified.

| Key | Does |
|---|---|
| `v` | verifies it by comparing emoji |
| `r` | renames it |
| `Del` | signs it out; your server asks for your password, or on its web page |
| `a` | shows the addresses the sessions were last seen at |
| `n` | [adds a device with a QR code](#adding-a-device-with-a-qr-code) |

While this device is not verified itself, the list only repeats what the server claims ("says verified"). A session's name was
chosen by whoever logged in there, so it proves nothing.

## Adding a device with a QR code

A new phone or computer can log in without your password or recovery key:

1. Press `n` in **Settings → Sessions**. matrix-rat shows a QR code.
2. Scan it with the new device. In Element X that is **Sign in with QR code** on its login screen.
3. The new device shows two digits. Type them here.
4. Approve the login on your server's page: `o` opens it, `c` copies its address.

The new device is then logged in and verified, and has your keys. Older messages come from your key backup.

**Whoever scans this code and gets your approval is in your account.** Scan it only with a device of your own, and never show it to
somebody who asks for it. If the digits do not fit, it stops: somebody else may have scanned the code. matrix-rat also warns when the
address of the approval page is not at the server you log in at.

**What it needs:** a server that offers it, a matrix-rat that logged in **by the browser** and not with a password, and this device
verified, with your signing keys. Otherwise the entry is greyed and says what is missing. The code needs a window of 80×24;
if it needs a larger one, it says which size.

**Be quick:** a code works for a few minutes, and with a Continuwuity server in its default settings only for about one. Have the new
device ready first. `Esc` stops it at any step. If you had approved the login already it may still go through; sign it out in the
list then.

**The other way round,** the terminal app can [log in with a QR code](GUIDE.md#with-a-qr-code) that another device scans. That code decides whose
account you get: whoever scans it logs this app in to *their* account. So there, too, only a device of your own.

## Verifying other people

Click the person's name, choose **Verify user**, and compare the emoji with them, best in the same room or on a call.

Both sides have to use a device that is verified itself. If yours is not, matrix-rat says so before it asks them. If theirs is not,
they do not count as verified, and it says that too.

The chat keeps a line, "Asked to verify", with how it ended. That is about the one request. Whether somebody is verified stands at
their name.

## When somebody's identity changes

Most of the time they have reset their encryption or lost all their devices. It can also mean that somebody is listening in.

1. **Ask them another way**, on the phone for example.
2. Then press **Accept** above the chat, or verify them again. If you had verified them, the button is **Withdraw verification**.

The command palette and their details (under **Security**) offer the same. It counts in every room at once.

**Nothing is held back meanwhile: what you write reaches all of their devices, the new ones too.** Accepting only stops the warning; it
does not verify them. matrix-rat watches the room that is open, if it is encrypted.

## When your own identity was replaced

**If you did not reset your encryption, and did not set it up in another app, somebody else may be in your account.** Before you verify
anything:

1. Look through your sessions (**Settings → Sessions**) and sign out what you do not know.
2. Change your password.

**If it was you,** verify this device again, with a device that is verified or with your new recovery key. After that, verify the
people again whom you had verified. Until you do, their rooms say that your verification no longer counts.

## When the server lost this device's keys

This happens when the device was signed out and logged in again as the same one, with some servers. matrix-rat looks at each start.
If the server does not answer, it says nothing and looks again at the next one.

- **"This device had been signed out, and others could not encrypt for it. That is mended now."** matrix-rat has sent the keys again.
  What was sent to you in between stays unreadable here, unless your key backup has its keys.
- **"Others cannot encrypt for this device"** and `⚠ this device's keys are gone` that stays: only a new login helps. **Have your
  recovery key ready first**, because messages that are not in your key backup are lost with it. Then **Settings → Log out**, and
  log in.

## Sharing past messages when you invite someone

In an encrypted room whose history is open to new members, the invitation has a switch, **Share past messages**. It is **on** by
default: the person can then read what was written before they came. Switch it off (`Tab`, then `Space`, or a click) and they read only
what comes after. Accepting a request to join shares in the same way, and says so.

**Keys once sent cannot be taken back.** Only the person's own verified devices can open them; somebody without one gets the invitation
and nothing else. If sharing fails, the person is not invited, and you can try again or invite without. If only the invitation fails,
their devices may have the keys already; matrix-rat says so.

The switch goes off by itself, with the reason, when the person's identity changed or your server does not say which one they have.
Ask them before you turn it on again. Somebody whose verification no longer holds gets no past messages until you verify them again or
withdraw it.

## Catching messages while you are logged out

If no device of yours is logged in, nobody is there to receive the keys of new messages, and you can never read those. **Catch
messages** closes that gap: your server holds a stored device that receives the keys, locked with your recovery key.

Turn it on with `c` in **Settings → Key backup**. It asks for your recovery key and holds for your whole account. After your next
login, enter the recovery key, and what waited is fetched. A device that logged in by QR code or emoji never had the key: enter it
under **Catch messages**.

- **It needs** recovery, a verified device, and a server with dehydrated devices (MSC3814). Tuwunel has that, many others do not.
  Where something is missing, the button is grey and says what.
- The stored device is not in your list of sessions and cannot verify anything.
- **After a new recovery key made in another app,** enter the new one under **Catch messages**. If matrix-rat makes the new key and
  messages would be lost, it says so first.
- Past messages that somebody shares with an invitation while you are logged out everywhere are not caught.

## Message keys in a file

`e` in **Settings → Key backup** writes all message keys of this device to a file, `i` reads one from matrix-rat or Element. This is
for the terminal app.

**Whoever has the file and its passphrase can read your encrypted messages.** Take a long passphrase (8 characters at least), and delete
the file when it has done its job. It does not overwrite anything, and cannot be written to a FAT-formatted stick.

## Passwords and keys in memory

matrix-rat wipes passwords, passphrases and the recovery key from its own memory once they are sent or their field is closed. It
cannot wipe copies elsewhere: your terminal, the clipboard, and what the system writes to swap or a crash dump. The recovery key is
shown in the clear while you type it.

Where the key to your message store is kept is a [setting](SETTINGS.md#where-the-key-to-your-messages-is-kept).
