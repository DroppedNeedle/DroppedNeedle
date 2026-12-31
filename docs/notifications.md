# Notifications and webhooks

DroppedNeedle can send outbound alerts to [ntfy](https://ntfy.sh), Discord webhooks, and generic HTTP webhooks.

- **Server-wide switch and ntfy host** live under **Settings > Services > Notifications**.
- **Admin targets** (for server events like approvals waiting, held imports, and album upgrades) live under **Settings > Services > Admin notifications**.
- **Personal targets** (each person's own ntfy topic and Discord webhook for their requests, wanted albums, and followed artists) live under **Profile > Linked accounts > Notifications**.

Notifications are off by default until an admin enables them in Settings.

## Admin setup

1. Open **Settings > Services > Notifications**.
2. If you want people or admin targets to use ntfy, enter your ntfy server address (for example `https://ntfy.sh` or your own self-hosted server).
   - Public HTTPS addresses work out of the box.
   - To reach a self-hosted ntfy server on your private network or over plain HTTP (such as `http://ntfy:8080`), turn on **Allow private / LAN server**.
   - If your ntfy server requires authentication, enter an access token (`tk_...` or bearer token). The token is stored encrypted and sent as `Authorization: Bearer <token>`.
3. Press **Test ntfy server** to verify reachability before turning notifications on.
4. Turn on **Allow notifications** and save.

If you change the ntfy server to a different host later, DroppedNeedle clears the saved access token (unless you type a new one), pauses every person's ntfy topic, and drops unsent ntfy alerts so topics and credentials are never sent to the wrong server. People can review and re-enable their ntfy topic in Profile.

### Admin targets

Open **Settings > Services > Admin notifications** to add up to 10 named destinations. Each target can be:

- **ntfy** - publishes to a topic on the server-wide ntfy host.
- **Discord** - posts plain text messages (with embeds and mentions suppressed) to a `discord.com` or `discordapp.com` webhook URL.
- **Webhook** - posts JSON to an HTTPS endpoint (or an HTTP / private-network endpoint when **Allow private / LAN address** is enabled on that target), with an optional HMAC-SHA256 signing secret.

Each admin target chooses any combination of three server events:

| Event | When it fires |
|---|---|
| `approval_waiting` | A request, batch, or restricted-library add needs approval. |
| `import_held` | A download or drop import lands in Held for review (including plain-English forensic hold reasons when Audio Verification holds a suspect transcode, corrupt FLAC MD5 checksum, or dynamic range regression). |
| `album_upgraded` | An automatic upgrade replaces an album with a better copy. |

## Personal notifications

Every signed-in person can open **Profile > Linked accounts > Notifications** to add:

- One **ntfy topic** on the server's configured ntfy host (when an admin has set one).
- One **Discord webhook URL** (stored encrypted; only the masked webhook ID is shown after saving).

Both destinations share six instant-save event switches:

| Event | When it fires |
|---|---|
| `request_ready` | Your requested album or track is ready in your library. |
| `request_failed` | A download failed with no automatic retries left. |
| `request_decided` | An admin approved or declined your request. |
| `wanted_arrived` | A wanted album was found and added to your library. |
| `follow_release_queued` | A new release from a followed artist was queued automatically. |
| `follow_release_out` | A followed artist's new release is out: once a release, on its day (or within the week, if the server was off), whether or not it downloads. A release your follow queued sends `follow_release_queued` instead. Off until you switch it on. |

Use **Send test** to verify your configured destinations. Test sends are rate-limited to prevent abuse.

## Coalescing and delivery health

Alerts are written to a durable outbox inside the same database transaction as the event that triggered them, so alerts survive restarts.

- **Burst coalescing**: alerts wait briefly (about 2 seconds) and pace bursts (at least 15 seconds between sends per destination). If several events happen together, DroppedNeedle folds them into one summary instead of spamming your channel.
- **Retry and circuit breaker**: temporary network errors and `429 Too Many Requests` responses back off automatically. After 10 consecutive failures, or immediately on `404`/`410` (removed webhook) or repeated `401`/`403` authentication errors, the destination is paused and shows **Needs you** (in Profile with a **Re-enable** button; in Settings via **Edit** -> **Enabled**).

## Generic webhook payload and HMAC verification

Generic webhook targets receive an HTTP `POST` with `Content-Type: application/json`:

```json
{
  "schema_version": 1,
  "event": "approval_waiting",
  "sent_at": 1735689600,
  "total_count": 1,
  "title": "Approval waiting",
  "summary": "Alice requested Kind of Blue by Miles Davis.",
  "items": [
    {
      "event": "approval_waiting",
      "payload": {
        "artist": "Miles Davis",
        "title": "Kind of Blue",
        "requester_name": "Alice"
      }
    }
  ]
}
```

Test deliveries send `"event": "test"` with `"total_count": 1` and `"items": []`.

When a signing secret is configured on a webhook target, DroppedNeedle adds:

```text
X-DroppedNeedle-Signature: sha256=<lowercase hex HMAC-SHA256 of raw request body>
```

Verify the signature against the exact raw UTF-8 request bytes using a constant-time comparison before parsing the JSON body.

## Network and privacy rules

- Redirects are disabled for all outbound notification requests; a `3xx` response fails rather than following a redirect to another host.
- Unless an admin explicitly opts into private/LAN access on the ntfy server or a specific admin webhook, only public HTTPS destinations are permitted. Cloud metadata and link-local addresses (`169.254.0.0/16`, `fe80::/10`) are always blocked.
- Discord webhook URLs are strictly validated to `https://discord.com/api/webhooks/<id>/<token>` (and `discordapp.com` / `ptb.` / `canary.` equivalents), with an optional `?thread_id=<17-20 digits>` query parameter.
- Notification management endpoints require a browser session and are not accessible with API keys.
