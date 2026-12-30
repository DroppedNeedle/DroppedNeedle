# Sonos speakers

Play your local library from DroppedNeedle directly to Sonos S1 and S2 speakers on your local network over UPnP (port 1400). No Sonos developer account or cloud connection is required.

## Turn it on

1. Open **Settings > Hardware > Sonos** (admin).
2. Turn on **Local network speakers** and save.
3. Choose **Who can control local speakers**: everyone on the server (default) or admins and curators only. Track access rules (`own` vs `whole` library) still apply per account regardless of this choice.
4. Click **Find speakers** to scan your LAN and confirm discovered rooms and S1/S2 firmware generations. Discovery warns if speakers cannot reach DroppedNeedle automatically.

When local network speakers are turned off, DroppedNeedle stops local speaker playback and immediately revokes all active local speaker sessions and audio links. Sonos Cloud stays available if it is enabled; speaker controls and speaker API calls are off only when both local network speakers and Sonos Cloud are off.

## Docker bridge and VLAN setups

Automatic UDP SSDP discovery works out of the box when DroppedNeedle runs on the host network or shares the LAN broadcast domain with your speakers.

If DroppedNeedle runs in Docker bridge mode, behind a reverse proxy, or on another VLAN, open the **Network overrides** section in **Settings > Hardware > Sonos**:

- **Speaker IP addresses**: add at least one private LAN IP address of a Sonos speaker (for example `192.168.1.42`). DroppedNeedle reads the entire Sonos household topology from any single speaker IP, up to 16 seed IPs.
- **Local server address**: set the LAN URL Sonos speakers can reach directly (for example `http://192.168.1.10:8688`). Needed when you browse DroppedNeedle over `localhost` or a public reverse-proxy domain that speakers cannot reach on the LAN.

For security, DroppedNeedle only sends UPnP SOAP requests to validated private LAN IP addresses on port 1400 (RFC 1918 IPv4 and IPv6 ULA) and rejects public, loopback, link-local, or hostname targets.

## Playing and grouping rooms

- Open the speaker icon in the player bar (desktop) or **Play on speaker** in the mobile Now Playing sheet to pick a room or switch back to **This browser**.
- **Mixed queues**: Sonos plays local library tracks only. When a queue contains YouTube, preview, or remote server tracks alongside local tracks, non-local tracks are skipped with a notice.
- **Multi-room grouping**: while playing to a LAN room, tick or untick other rooms under **Group rooms** to join or leave the active group. Invisible surround satellites and Sub units are hidden automatically, and the active group lead stays selected until you stop or switch rooms.
- **Release control**: click **Let [Room] play on by itself** to hand the loaded queue off to the speaker and return the player bar to your browser without stopping playback. The queued tracks keep streaming cleanly until the queue finishes, another app takes over the speaker, the session expires, or an admin disables local speakers.

## Audio quality and S1 vs S2 ceilings

DroppedNeedle inspects each track's actual codec, sample rate, bit depth, and channel count against the target room's firmware generation:

- **Sonos S2 rooms** (all members running S2): direct-play FLAC and ALAC up to 24-bit / 48 kHz, plus MP3 and AAC (up to 48 kHz stereo).
- **Sonos S1 rooms** (or mixed S1/S2 groups): capped at 16-bit / 48 kHz so S1 hardware never silently fails on 24-bit FLAC or ALAC files.
- **Automatic FLAC conversion**: tracks above 48 kHz, above the room's bit-depth ceiling, multi-channel tracks, tracks with unknown sample rate or channel count, or unsupported codecs (such as Opus, Vorbis, WAV, AIFF, or WMA) are converted to seekable FLAC in a bounded disk cache (`<cache_dir>/speaker-audio`, up to 256 MB) so seeking works cleanly on Sonos.
- Click the **Signal Path** badge in the player bar while playing to Sonos to see whether the current track is streaming direct (`Sonos Direct`) or converted (`Sonos FLAC`), and confirmation that browser EQ/DSP is bypassed.
- You can view and clear the speaker audio cache under **Settings > Storage and cache > Cached data**.

## Sonos Cloud (optional, for remote servers)

Local network playback needs no Sonos account and no public internet address. If DroppedNeedle runs on a remote server that cannot reach your speakers over the LAN, you can optionally enable **Sonos Cloud Control** under **Settings > Hardware > Sonos**. Each listener then links their own Sonos account under **Profile > Linked accounts > Sonos**.

What you need:

- A Sonos developer integration (client key and client secret) created at the Sonos developer portal.
- A public HTTPS address for DroppedNeedle with a valid certificate that accepts TLS 1.2. Set it as **Speaker address** in **Settings > Hardware > Sonos**.
- A reverse proxy that forwards `/sonos/` to DroppedNeedle without a login gate. Sonos speakers fetch queue metadata, audio and cover art directly from `/sonos/`, and post playback events to `/sonos/events`. They cannot sign in to your proxy.

Register both addresses from **Settings > Hardware > Sonos** in your Sonos developer integration:

- **Redirect URI**: `<speaker address>/api/v3/sonos/oauth/callback` (include the deployment base path after the speaker address if DroppedNeedle is served under one, for example `<speaker address>/music/api/v3/sonos/oauth/callback`)
- **Event callback URL**: `<speaker address>/sonos/events` (include the deployment base path after the speaker address if DroppedNeedle is served under one, for example `<speaker address>/music/sonos/events`)

Then turn on **Enable Sonos Cloud**, save, and have each listener open **Profile > Linked accounts > Sonos** and click **Connect Sonos**. The Sonos sign-in returns to DroppedNeedle's Profile page. Disconnecting in Profile removes the stored tokens and immediately stops any active Cloud sessions for that listener.

Cloud playback is S2-only with the same 48 kHz / 24-bit / stereo ceiling and automatic FLAC conversion as local playback. Room grouping is available for local network speakers only. Sonos Cloud OAuth tokens are encrypted at rest with DroppedNeedle's instance key, and all Sonos Cloud calls are user-initiated (there is no background polling).

## Cold-start note for soundbars

Some older soundbars (such as Playbase or Playbar) can take up to 12 seconds to wake from TV/optical input and open their first audio stream. DroppedNeedle waits during initial track preparation and returns `503 Retry-After` if a conversion is still finishing so the speaker retries cleanly.
