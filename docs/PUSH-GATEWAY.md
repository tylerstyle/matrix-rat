# A push gateway for your server

For people who run a Matrix homeserver: how to give your users [notifications while the browser app is
closed](NOTIFICATIONS.md#in-the-browser-when-closed-web-push).

A homeserver cannot wake a browser itself. It hands the notification to a push gateway, and that passes it to the push service of the
browser's maker (Apple, Google, Mozilla or Microsoft). `matrix-rat push-gateway` is such a gateway. It serves matrix-rat's browser app and
no other (app ID `de.tergelius.matrix_rat.web`).

## What it passes on

**Who wrote in which room, never what.** That is the ID and name of the room, the ID of the event, the sender's name and the number of
unread messages.

- Your homeserver sends the message along, too (encrypted, if the room is). The gateway leaves it behind unread.
- What goes out is encrypted for that one browser (RFC 8291). The push service sees its size and the time.
- It is signed with your gateway's key (VAPID, RFC 8292), so the push service knows that it comes from you.

## Setting it up

### 1. Make the key

```sh
matrix-rat push-gateway keygen /var/lib/matrix-rat-push/vapid.key
```

This writes the private key to a new file that only its owner can read (mode `0600`), and prints the public key. An existing file is never
overwritten.

**Keep this file.** With a new key, every browser that was signed up before gets no more notifications.

### 2. Run the gateway

```sh
matrix-rat push-gateway run \
  --listen 127.0.0.1:8787 \
  --key /var/lib/matrix-rat-push/vapid.key \
  --subject mailto:you@example.org
```

It needs no Matrix login, no profile, no home directory and no special rights. As a systemd service with `DynamicUser` it cannot read the
key file itself, so hand it over with `LoadCredential`:

```ini
[Service]
DynamicUser=yes
LoadCredential=vapid.key:/var/lib/matrix-rat-push/vapid.key
ExecStart=/path/to/matrix-rat push-gateway run \
  --listen 127.0.0.1:8787 \
  --key ${CREDENTIALS_DIRECTORY}/vapid.key \
  --subject mailto:you@example.org
Restart=on-failure
```

It stops on `SIGTERM`, `SIGHUP` or `Ctrl-C`, and gives what is on its way up to 15 seconds. If it can no longer listen, it exits with an
error, so that systemd starts it again.

### 3. Let your homeserver reach it, and nobody else

In your reverse proxy, pass `https://<your-server>/_matrix/push/v1/notify` on to the gateway's `--listen` address. **Allow only your
homeserver's own IP address there**, and refuse everybody else.

- **Why a public address:** homeservers refuse to send notifications to private and loopback addresses, so that nobody can use them to
  probe an internal network (Tuwunel's `ip_range_denylist`, Synapse's IP blacklist).
- **Why only your homeserver:** anybody else who could post there could send notifications signed with your key, and ruin its standing
  with the push services.
- **How:** by source address, for example with a `remote_ip` matcher in Caddy. Look into the proxy's access log to see which address your
  homeserver comes from when it calls its own public name. Behind a router that can be the public address or a local one. Allow that one
  address, not a whole network.

### 4. Announce it

Add the gateway to `/.well-known/matrix/client`, beside `m.homeserver`:

```json
{
  "m.homeserver": {
    "base_url": "https://matrix.example.org"
  },
  "de.tergelius.matrix_rat.push": {
    "url": "https://matrix.example.org/_matrix/push/v1/notify",
    "vapid_public_key": "<the public key keygen printed>"
  }
}
```

The file has to be served with `Access-Control-Allow-Origin: *`, as for every Matrix client in a browser.

The browser app reads this each time it starts, and after a login. Your users then find **Settings → Notifications when closed**, and each
switches it on for each device.

## Commands

| Command | Does |
|---|---|
| `matrix-rat push-gateway keygen FILE` | makes a new key in `FILE` and prints its public key; refuses to overwrite |
| `matrix-rat push-gateway public-key FILE` | prints the public key of `FILE` again |
| `matrix-rat push-gateway run --listen ADDRESS --key FILE --subject CONTACT` | runs the gateway on `ADDRESS`. `CONTACT` is a `mailto:` address or an `https:` page. The push services get it with every notification, so that they can reach you |

## When something goes wrong

The log goes to stderr (the journal, under systemd). It counts devices and what became of them (delivered, gone, unusable, failed), with the
status codes of the push services. It never holds IDs, names, addresses or keys. `MATRIX_RAT_LOG=matrix_rat=debug` says more, and still
nothing private.

- **A subscription that is gone** (`404`, `410`) or cannot be used is reported to your homeserver as rejected, which then deletes it. So is one
  with another app ID.
- **A push service that is busy** (`429`, `5xx`) or cannot be reached is asked once more: after the pause it names in `Retry-After`, or
  after 1 second if there is no such header. If the header asks for more than 5 seconds, or holds anything but a number of seconds (a
  date, say), that notification is given up.
- **A push service that was reached and did not answer in time** is not asked again, since it may have the notification already.
- **An error with your key** (`401`, `403`) deletes nothing. A wrong key file does not cost your users their subscriptions.

In all these cases your homeserver gets a `200`: the gateway does the repeating itself.

## Limits

| What | Limit |
|---|---|
| Connections | HTTP/1.1, one request each, 128 at once; the headers within 10 seconds |
| A request | JSON, 64 KiB, within 10 seconds, 8 devices at most. `Content-Type`, if there is one, must be `application/json` |
| Notifications handled at once | 32 |
| What goes to a browser | 3 KiB; names are cut to 64 columns |
| A delivery | 5 seconds to connect, 10 seconds for one try, 20 seconds in all |
| Where it sends to | `https` on port 443: `*.push.apple.com`, `fcm.googleapis.com`, `updates.push.services.mozilla.com`, `*.notify.windows.com`. No redirects, and no HTTP proxy from the environment |

A notification that only brings a new number of unread messages is answered, but not passed on: iOS ends a subscription after a few pushes
that show nothing.
