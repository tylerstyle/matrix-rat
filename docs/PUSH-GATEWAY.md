# A push gateway for your server

For people who run a Matrix homeserver and want [Notifications when closed](NOTIFICATIONS.md#in-the-browser-when-closed-web-push) (Web Push) for their users in the matrix-rat browser app.

A browser can be woken for a notification while the app's tab is closed (Web Push), but not by a Matrix homeserver directly: the homeserver hands the notification to a Matrix push gateway, which forwards it to the browser's push service (Apple's, Google's, Mozilla's, or Microsoft's). `matrix-rat push-gateway` is such a gateway for the browser app's pushers (app ID `de.tergelius.matrix_rat.web`).

---

## What reaches the browser

Only **who wrote in which room, never what**: the room's ID and name, the event's ID, the sender's display name, and the unread count, as a small piece of JSON (names cleaned and cut to 64 columns, 3 KB at most).

- The message itself (the notification's `content`, and in an encrypted room its ciphertext) is left behind unread.
- A notification that only brings new unread counts is answered and not sent on (iOS revokes a push subscription after a few pushes that display no notification).
- What is sent is encrypted for that one browser (RFC 8291, a fresh key and salt for each message), so the push service sees only its size and time, and signed with the gateway's key (VAPID, RFC 8292), so the push service knows it is yours.

---

## Setup

1. **Generate the VAPID key:**
   ```sh
   matrix-rat push-gateway keygen /var/lib/matrix-rat-push/vapid.key
   ```
   Writes the private key to a new file readable only by its owner (mode `0600`; an existing file is never overwritten) and prints its public key. `matrix-rat push-gateway public-key FILE` prints it again later. Keep this file: generating a new key invalidates existing browser subscriptions.

2. **Run the gateway:**
   ```sh
   matrix-rat push-gateway run \
     --listen 127.0.0.1:8787 \
     --key /var/lib/matrix-rat-push/vapid.key \
     --subject mailto:you@example.org
   ```
   It needs no Matrix login and no profile, creates no folders, and can run as an unprivileged service without a home directory. Because `keygen` writes the key with mode `0600` owned by whoever ran it, a systemd `DynamicUser` service should pass the key via `LoadCredential` instead of reading `/var/lib/…` directly:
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
   It serves until `SIGTERM`, `SIGHUP` or `Ctrl-C`, then stops accepting new requests and waits up to 15 seconds for in-flight deliveries to finish. If the HTTP listener fails, it exits non-zero so `Restart=on-failure` restarts it.

3. **Expose it through your reverse proxy — for your homeserver only:**
   Proxy `https://<your-server>/_matrix/push/v1/notify` to the gateway's `--listen` address, **restricting access to your homeserver's own IP address** (see [Why a public address that only the server may use](#why-a-public-address-that-only-the-server-may-use)).

4. **Announce it in `/.well-known/matrix/client`** beside `m.homeserver`:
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
   Ensure `/.well-known/matrix/client` serves `Access-Control-Allow-Origin: *` (as required for Matrix browser clients). The browser app offers **Settings → Notifications when closed** only to accounts whose own server announces this entry, and only on devices where the user switches it on.

---

## Commands

| Command | Does |
|---|---|
| `matrix-rat push-gateway keygen FILE` | Creates a new VAPID key at `FILE` (mode `0600`, refuses to overwrite) and prints its public key. |
| `matrix-rat push-gateway public-key FILE` | Prints the base64url VAPID public key for `FILE`. |
| `matrix-rat push-gateway run --listen ADDRESS --key FILE --subject CONTACT` | Serves Matrix push notifications on `ADDRESS` (such as `127.0.0.1:8787`). `CONTACT` is a `mailto:` address or `https:` URL included in every VAPID token so push services can reach you about traffic. |

---

## Why a public address that only the server may use

Homeservers refuse to send push notifications to gateways on private or loopback addresses (Tuwunel's `ip_range_denylist`, Synapse's IP blacklist) so nobody can use a pusher to probe internal networks. The gateway therefore has to be reached at a public HTTPS address through your reverse proxy.

At the same time, anyone who can POST to that endpoint could make your gateway send VAPID-signed pushes to arbitrary subscriptions and burn your key's reputation with push services. Your reverse proxy must therefore allow **only your homeserver itself** by source IP (for example, a `remote_ip` matcher in Caddy) and reject everyone else. Check your proxy access log to see which exact address your homeserver connects from when calling its own public hostname — behind a router it may be a public IP or a specific local interface IP; allow only that address, not a whole network.

---

## Limits, delivery rules, and logging

- **Incoming connections:** HTTP/1.1, one request per connection (every answer says `Connection: close`, so no homeserver or proxy reuses a connection the gateway is about to close), at most 128 at once (one more is closed at once). A request's headers must arrive within 10 seconds of the connection opening, so clients that never finish hold no place for long.
- **Incoming requests:** Must be JSON of at most 64 KiB (if `Content-Type` is given, it must be `application/json`, with no duplicate `Content-Type` headers), body read within 10 seconds, at most 8 devices per notification; anything else is refused with a Matrix error. At most 32 notifications are delivered at once; a body that is still arriving does not count toward them.
- **Outgoing push delivery:** Sends only over `https` on port 443 to Apple (`*.push.apple.com`), Google (`fcm.googleapis.com`), Mozilla (`updates.push.services.mozilla.com`), and Microsoft (`*.notify.windows.com`), with no redirects and no environment HTTP proxy. Timeouts: 5 seconds to connect, 10 seconds total per delivery, reading at most 4 KiB of the response.
- **Rejected pushkeys:** Returns `rejected` pushkeys to the homeserver for wrong `app_id`, invalid/disallowed endpoints or keys, and subscriptions the push service reports gone (`404`, `410`), so the homeserver deletes stale pushers. Transient push-service errors (`429`, `5xx`, timeouts) and VAPID auth errors (`401`, `403`) do **not** reject the pusher — a bad key file will not wipe all users' pushers.
- **One more try:** A push service that answers `429` or `5xx`, or cannot be reached, is asked once more for that device, after the pause it names in `Retry-After` (in seconds; 1 second if it names none), within the 20 seconds a delivery has. One that asks for more than 5 seconds, or for a pause that is not a number of seconds (such as a date), is not asked again, and a delivery that timed out is not repeated (the service may have taken it). The homeserver gets `200` as before: the gateway does the retrying itself, so how a homeserver handles an error answer (which differs between servers) does not come into it.
- **Privacy-safe logging:** Logs counts and failure kinds only to stderr (systemd journal): device counts, delivered/gone/unusable/failed totals, and push-service status codes. Never logs IDs, names, endpoints, keys, or raw error text. `MATRIX_RAT_LOG` sets the log level (`matrix_rat=debug` adds detail, still with nothing private).

---

See also: [Notifications in matrix-rat](NOTIFICATIONS.md) · [README](../README.md)
