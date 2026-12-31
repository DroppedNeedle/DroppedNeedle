# Configuration

Everything user-editable lives in the web UI and is stored in the database, so a database backup holds it. The environment is only for container basics. This page lists the environment variables, the folders to persist, where each setting lives in the UI, and how to update.

## Contents

- [Environment variables](#environment-variables)
- [Network and reverse proxy](#network-and-reverse-proxy)
- [Folders to persist](#folders-to-persist)
- [Storage and permissions](#storage-and-permissions)
- [Where settings live](#where-settings-live)
- [Updating and image tags](#updating-and-image-tags)
- [Running without Docker](#running-without-docker)

## Environment variables

| Variable | Default | What it is |
|-|-|-|
| `PUID` | `1000` | File owner inside the container (run `id` on the host) |
| `PGID` | `1000` | File group inside the container |
| `UMASK` | `027` | Creation mask for new files; `002` for trusted group-writable media |
| `PORT` | `8688` | Port the app listens on |
| `BIND_HOST` | `auto` | `auto` listens on IPv4 and IPv6, dropping to IPv4 alone where IPv6 is off. Set `0.0.0.0`, `::`, or one interface IP to pin it |
| `TRUSTED_PROXY_IPS` | `127.0.0.1,::1` | IPs/CIDRs whose `X-Forwarded-*` headers are trusted; point it at your reverse proxy, listing every address family it arrives on. `*` trusts every peer: only behind a proxy that strips spoofed headers |
| `BASE_PATH` | empty | Serve under a sub-path behind a reverse proxy, e.g. `/music`. Letters, digits and `.` `_` `~` `-` only, no trailing slash, and its first segment cannot be `api` |
| `TZ` | unset | Container time zone, as an IANA name such as `Europe/London`. Daily library scans run at their set time in this zone. Unset, they use the system's zone (`/etc/localtime`, UTC in the image); a name the server does not know runs them in UTC, and the scan settings say so |
| `SLSKD_DOWNLOADS_PATH` | `/data/downloads/slskd` | Exact in-container path to slskd completions (the compose example uses `/data/slskd/complete`) |
| `LOG_LEVEL` | `INFO` | `TRACE`, `DEBUG`, `INFO`, `WARNING` (or `WARN`), `ERROR` or `CRITICAL` (the same as `ERROR`). The audio decoders log only errors whatever this says; set `RUST_LOG` to see more |

<details>
<summary>Rarely needed variables</summary>

| Variable | Default | What it is |
|-|-|-|
| `CONTACT_EMAIL` | `contact@droppedneedle.com` | Contact address in the outbound User-Agent; MusicBrainz asks for one, so set your own if you run many lookups |
| `DISCOVER_WARMER_ENABLED` | `true` | Keeps each user's Discover page and weekly set fresh in the background while they use them. `false` builds them only when someone opens the page |
| `ALLOW_PASSWORD_LOGIN` | `true` | Username and password sign-in. `false` turns off password login, recovery and changes, so people sign in only through Plex, Jellyfin or OIDC; first-admin setup, app passwords and the v2 admin password on the upgrade page still work. Set it back to `true` and restart if the identity provider is unreachable, and before using a host recovery code ([Forgotten passwords and recovery](accounts-and-sign-in.md#forgotten-passwords-and-recovery)) |
| `SHUTDOWN_GRACE_PERIOD` | `10` | Seconds to finish open requests and stop background work on shutdown |
| `HTTP_TIMEOUT` | `30` | Outbound request timeout, seconds |
| `HTTP_CONNECT_TIMEOUT` | `10` | Outbound connect timeout, seconds |
| `HTTP_MAX_KEEPALIVE` | `50` | Idle outbound connections kept per host |
| `SSL_CERT_FILE` | unset | PEM file of extra certificate authorities to trust for outbound HTTPS, on top of the built-in public ones; see [Private certificate authority](#private-certificate-authority) |
| `SSL_CERT_DIR` | unset | Colon-separated list of folders of PEM certificate authorities to trust for outbound HTTPS, on top of the built-in public ones; see [Private certificate authority](#private-certificate-authority) |
| `RUST_LOG` | unset | Full log filter (e.g. `info,droppedneedle_library=debug`, or `droppedneedle_auth=debug` for sign-in); wins over `LOG_LEVEL` |
| `LOG_FORMAT` | `text` | `text` writes readable lines; `json` writes one JSON object per line, for a log collector. Anything else stops the start |
| `NO_COLOR` | unset | Set to any value to keep colour codes out of the log. Unset, the log is coloured only when it goes to a terminal, never in `docker logs` |
| `ROOT_APP_DIR` | `/app` | Base for the cache, database, config and web UI paths below, and for `/app/plugins` and `/app/imports` |
| `CACHE_DIR` | `/app/cache` | Database, backups, served web UI, caches |
| `COVER_CACHE_MAX_SIZE_MB` | automatic | Size cap for downloaded and extracted cover art under `CACHE_DIR/covers`; the least recently shown covers go first. Unset, the cap follows the library: 512 MB plus 0.5 MB per album, at least 1 GB, and never more than a quarter of the free space on the cache's disk (counting what the cache holds), with 64 MB as the least. Set it to fix the cap at that many MB |
| `LIBRARY_DB_PATH` | `/app/cache/library.db` | The database file; backups go in `backups/` and Undo's saved copies in `undo/` next to it. `droppedneedle-tool restore` writes a backup back under this file name |
| `CONFIG_DIR` | `/app/config` | Holds `data_enc.key`, the key that seals stored secrets. `CONFIG_FILE_PATH` is no longer read and stops the start: remove it, and if it named a `config.json` outside `ROOT_APP_DIR/config`, move that file there first, beside v2's `.env` |
| `DROPPEDNEEDLE_STATIC_DIR` | `/app/static` | The web UI build shipped in the image |
| `TMPDIR` | `/tmp` | Folder for plugin stream spools, up to 2 GB at once |
| `COMMIT_TAG` | unset | Release version string shown in About and update checks on standalone builds (Docker images and packages set this at build time) |
| `RELEASE_CHANNEL` | `stable` | Update channel (`stable` or `beta`). The `:beta` image sets `beta`; prerelease tags (`v3.5.0-beta.1`) also check beta updates automatically |

</details>

The config folder holds the key that seals stored secrets. A `config/config.json` from an earlier v3 is copied into the database once, at the first start, and left as it was. You can delete it once you are settled on this version; while it is there, a fresh database beside it would copy it in again.

## Network and reverse proxy

The app answers on IPv4 and IPv6, but Docker still has to publish the port on both. `docker port droppedneedle` should list `0.0.0.0:8688` and `[::]:8688`; if only the first appears, turn on IPv6 for the daemon (`"ipv6"` and `"ip6tables"` in `/etc/docker/daemon.json`). Pinning `BIND_HOST` to one interface IP answers only there. The image checks its own health with the server binary (`droppedneedle --health-check`), which asks the address and base path the server listens on, so it works with any `BIND_HOST`.

Behind a reverse proxy, list the proxy in `TRUSTED_PROXY_IPS` and have it pass `Host` and `X-Forwarded-Proto` through. Serve DroppedNeedle over HTTPS through the proxy if you can. Browsers use HTTP/2 only over HTTPS, and HTTP/2 loads cover grids faster than plain HTTP, where six connections per host can all be busy with slow covers. The proxy headers, `BASE_PATH`, the public address, HSTS and the content-security policy are covered in [Reverse proxy and security](reverse-proxy-and-security.md).

### Private certificate authority

If your sign-in provider or another service uses a certificate from your own CA (step-ca, a homelab root), mount the CA's root certificate and name it in `SSL_CERT_FILE`:

```yaml
services:
  droppedneedle:
    environment:
      - SSL_CERT_FILE=/certs/root_ca.crt
    volumes:
      - /path/to/root_ca.crt:/certs/root_ca.crt:ro
```

The server trusts it on top of its built-in public roots. It reads the file at start, so restart after changing it. Without the variable, it reads the system's own store. `SSL_CERT_DIR` names a colon-separated list of folders of PEM files instead.

Plugins get the same variable, but a Python plugin then trusts only what is in that file. If one calls public sites, name a bundle that holds the public roots and yours.

An `UnknownIssuer` error in the log means the certificate's CA is not trusted.

## Folders to persist

| Data | Container path | Notes |
|-|-|-|
| Encryption key (`data_enc.key`) | `/app/config` | Persist it, and keep it with your backups. Settings are in the database, under `/app/cache` |
| Database, backups, cover art and metadata cache | `/app/cache` | Persist it. The `undo` folder beside `library.db` holds the tags, pictures and files Undo and "Restore original state" put back; backups copy it into `backups/undo`, so keep the whole `backups` folder. Provider answers (MusicBrainz, ListenBrainz and the like) live in `metadata-cache.db`, which survives a restart, is not in the backups, and can be deleted safely while the server is stopped |
| Plugins | `/app/plugins` | Persist it or installs vanish on recreate |
| Drop-import uploads | `/app/imports` | Persist it. Uploads wait here until they are matched; without it they live on the container layer and vanish on recreate |
| Media | `/data` | Shared parent for library (`/data/music`) and client completions |

Backups are covered in [Backups and restore](backups-and-restore.md).

## Storage and permissions

Keep `UMASK=027` for a private box. Use `002` when DroppedNeedle and another trusted service in the same group both write the same media. Skip `000`: it makes new files writable by every local account the filesystem allows. `UMASK` shapes new files only; a move can keep the source mode the download client set.

Unraid commonly uses `nobody:users` (PUID 99, PGID 100). Point PUID and PGID at whoever owns the mounted config and cache paths. After a PUID change, back to 1000 included, the next start hands the files the old id owns in `/app/config`, `/app/cache`, `/app/plugins` and `/app/imports` to the new one. The container skips ownership changes it cannot make, which covers FUSE, NFS, CIFS, and rootless setups. A read-only config or cache mount refuses to start before anything gets written. On every start the container also makes `/app/plugins` and `/app/imports` writable by PUID and PGID, mounted or not, so a folder Docker created owned by root works. One it cannot make writable only logs a warning, and a link or a file at either path is left as it is.

`/app/config` and `/app/cache` must be writable and honor SQLite locking, `fsync`, and atomic replacement. Plain bind mounts, named volumes, Unraid pool or disk paths, and TrueNAS datasets with normal permissions all qualify. The database (`/app/cache/library.db` unless `LIBRARY_DB_PATH` moves it) must be on a local filesystem: DroppedNeedle refuses to start with it on NFS, SMB/CIFS or a FUSE mount, whatever locking the mount offers, or behind a symlink.

On Unraid, keep `/app/cache` on a pool path such as `/mnt/cache/appdata/droppedneedle/cache`, as the template does: a `/mnt/user` share is a FUSE mount unless it is set to exclusive access. An exclusive share works too. With no pool, use an array disk path such as `/mnt/disk1/appdata/droppedneedle/cache`: a pool name that does not exist puts the database in memory, and it is gone at the next reboot. If `LIBRARY_DB_PATH` puts the database on a local disk while `/app/cache` is on a network or FUSE mount, or is a symlink, `metadata-cache.db` is kept beside the database instead; if that place is refused too, provider answers are fetched each time and the server log says the provider cache is off. On Docker Desktop for Windows, prefer named volumes for those two paths.

A database on tmpfs or ramfs (a folder held in memory) still starts, but it and its backups are lost when the machine restarts, and a Docker `tmpfs` mount is emptied each time the container stops. The server log warns at boot and Settings > Backups shows a warning. On Unraid this happens when the Data path's `/mnt/cache` names a pool the box does not have. To fix it there, stop the container, move the folder to a pool or disk path such as `/mnt/disk1/appdata/droppedneedle/cache`, point Data at it and start the container again. On a `tmpfs` mount, stopping the container loses everything, so first press Back up now under Settings > Backups and copy the `backups` folder out while the container runs: `docker exec droppedneedle tar -C /app/cache -cf - backups > backups.tar` (`docker cp` cannot read a tmpfs mount). Then stop it, mount a disk folder at `/app/cache`, unpack the copy into that folder with `tar -xf backups.tar -C /path/to/cache`, and [restore the newest backup](backups-and-restore.md#restoring-a-backup) before you start the server.

For the media mount, one shared parent (`/data`) with the library and the download client's completions under it keeps imports fast; see [Download clients](download-clients.md#slskd). Keep each library folder beside the download folders and the import folder, not around or inside one: files there come and go by themselves. Settings > Library still saves such a folder, and warns about it when you save.

### Import folder

The [import folder](downloads.md#import-folder) is a folder you mount read-write and name under Settings > Library. It must not be a library folder, the recycle bin, a download client's or download plugin's folder, `/app/imports`, `/app/config` or `/app/cache`, and must not sit inside or hold one of them: DroppedNeedle checks this on every pass and imports nothing while it overlaps. A finished download never reads or removes anything inside the import folder or the recycle bin, even where a download folder holds them. A read-only mount imports nothing either, because removing what went in is part of the job. On the same disk as the library, files go in faster.

```yaml
services:
  droppedneedle:
    volumes:
      - /mnt/media/music:/data/music
      - /mnt/media/to-import:/data/import   # then set /data/import under Settings > Library
```

## Where settings live

Settings holds what applies to everyone on the server and is for admins. What applies only to you is on your Profile. Settings has six groups of pages, each page a list of rows that fold open; one Save at the foot of a page saves every row you changed on it. Search settings, at the top, finds a single setting by its name or another word for it (say "soulseek" or "hsts") and opens the row it is in. On a phone, Settings opens on the list of pages.

| Setting | Location |
|-|-|
| Library folders, local library on or off, scan schedule, folder watching | Settings > Library > Folders, Scanning |
| Import naming script, what happens on import, the import folder | Settings > Library > File naming, On import, Import folder |
| Storage cap, sound analysis (on or off, and pause) | Settings > Library > Storage cap, Sound analysis |
| Library Management profiles, previews, recovery, the recycle bin folder and retention | Library Management (admin), also reached from the Library Management button on Settings > Library |
| Organizing best-guess matches | Library Management > Rules |
| MusicBrainz server (BrainzMash, official, your own mirror or a community server) | Settings > Metadata > MusicBrainz source |
| AcoustID application and user keys | Settings > Metadata > AcoustID |
| AudioDB artist images: on or off, key, name search fallback, direct remote images | Settings > Metadata > Artist images |
| Local covers first (your own cover art before online covers), online lyrics (LRCLIB switch and optional self-hosted server address; self-hosted skips public 1 req/s and 60/hr app limits) | Settings > Metadata > Local covers first, Online lyrics |
| Edition preferences, release types | Settings > Editions and types |
| The source order, download clients (slskd, SABnzbd, NZBGet), Deemix ([below](#deemix)) | Settings > Sources |
| Newznab indexers or Prowlarr | Settings > Sources > Usenet search |
| Plugin download sources | Settings > Sources > Plugin sources |
| Quality, upgrades, picking a copy, failed requests (the wanted watcher), download behaviour and Usenet retention days | Settings > Quality and upgrades |
| Jellyfin, Navidrome, Plex, YouTube API key | Settings > Services |
| Last.fm scrobbling switch and app key (admin, once per instance; existing keys scrobble free, new keys require Last.fm Pro once) | Settings > Services > Last.fm |
| ListenBrainz recommendations, on by default | Settings > Services > ListenBrainz |
| Custom ListenBrainz-compatible scrobble servers (up to 10, for example Koito or Maloja) | Settings > Services > Scrobble servers |
| Spotify client ID and secret | Settings > Services > Spotify |
| JamBase, Ticketmaster and Skiddle keys, sweep scope and source tie-break order (defaults to JamBase, Ticketmaster, Skiddle). A JamBase Developer key is personal and non-commercial with a soft limit of 1,000 calls a month where JamBase bills overage; DroppedNeedle reads the free `/quota` endpoint (sitting JamBase out if unreadable), holds back a 20-call reserve, paces calls across the days left in the period, and counts only billed calls against the day's pace so free unknown-id misses never spend the allowance. Artists JamBase does not know by MusicBrainz id fall back to a cached name search (a 7-day cache for followed artists and a 30-day negative cache for library-only artists), and cached JamBase artist ids refresh without another search call. Sweeps are serialized so overlapping triggers cannot double-spend, and billed lookups are never auto-retried. Turning a source off hides its gigs immediately (re-enabling restores them without extra calls). Saving starts a sweep of artists not checked in the last 20 hours | Settings > Services > Live events |
| Lidarr import ([below](#lidarr-import)) | Settings > Services > Lidarr import |
| Outbound notifications (ntfy server, Discord and generic webhooks) and admin alert targets ([Notifications and webhooks](notifications.md)) | Settings > Services > Notifications, Admin notifications |
| Sonos local network speakers, access control, Docker/VLAN network overrides, and optional Sonos Cloud Control ([Sonos speakers](sonos.md)) | Settings > Hardware > Sonos |
| Users, roles, quotas, Jellyfin and Plex user import, default limits | Settings > Users |
| Minimum password length, password breach checking, single sign-on (OIDC), who can download library files, share links | Settings > Sign-in and access |
| Subsonic and Jellyfin APIs, transcoding, everyone's app-passwords, apps that sign in through the browser, API keys | Settings > Apps and keys |
| Wrapped API key ([Wrapped API](accounts-and-sign-in.md#wrapped-api)) | Settings > Apps and keys > Wrapped API |
| Who arranges Home, and the house layout | Settings > Home and look > Home layout |
| Who may make Code cards for Home, the plugin routes they may call and the named feeds they read, see [Custom cards](custom-cards.md#for-admins) | Settings > Home and look > Code cards |
| Site CSS for every signed-in page, whether people may add their own, and moderating shared CSS themes | Settings > Home and look > Site CSS |
| Buy links | Settings > Home and look > Buy links |
| Current server problems, worst first ([Health](health.md)), and the setup checklist until it is done | Settings > Health |
| Outbound provider calls, rate limits, background jobs, recent problems (by error ref) and support bundle download | Settings > Health > Diagnostics |
| Database backups | Settings > Backups |
| Library images, speaker audio cache, cache counts and clearing | Settings > Storage and cache > Cached data |
| Request history, ignored albums and clean-up interval | Settings > Storage and cache > Retention |
| Public address, the content-security policy, HSTS | Settings > Network |
| Plugins | Settings > Plugins |
| App version, update check, release notes, supporting development | Settings > About |
| Your Home layout | Customise on Home ([Arranging Home](discovery.md#arranging-home)) |
| Username, email, password and active sessions ("Sign out everywhere") | Profile > Account |
| Theme, popular track flames on album pages and your own CSS (with saved and shared themes, kept on your account along with desktop sidebar expanded state) | Profile > Appearance |
| Sidebar | Profile > Appearance > Sidebar |
| Discover page sections, the weekly set's day, Your Weekly Mix, playlists in your apps, lists on rotation | Profile > Home and Discover |
| Scrobbling accounts, Now Playing and your listening history | Profile > Scrobbling |
| Your own Navidrome, Jellyfin and Plex logins, Spotify | Profile > Linked accounts |
| Personal notification targets (ntfy topic, Discord webhook) and alert switches ([Notifications and webhooks](notifications.md)) | Profile > Linked accounts > Notifications |
| App-passwords, addresses for music apps, share links | Profile > Apps and sharing |
| Showing other people's public playlists and your smart playlists in music apps | Profile > Apps and sharing > Other people's playlists, Smart playlists |
| Your library counts and sources, and sharing ratings across verified copies of a song | Profile > Your music |

The setup guide (Settings > Health > Setup guide, and once by itself after the first account is made) only suggests. It asks nine fixed names on the container network, each at its usual port: `slskd:5030`, `sabnzbd:8080`, `nzbget:6789`, `prowlarr:9696`, `lidarr:8686`, `jellyfin:8096`, `navidrome:4533`, `plex:32400` and `deemix:6595`. The names are looked up through the container's own DNS, so a service shows only when it is on a network the DroppedNeedle container shares. Each gets one request with no key or password, and only to a private or local address. It also looks at the folders mounted into the container and one level inside them, reading folder listings only. Its "Set up" fills in the same form Settings shows, and only that form's Save changes anything. If SABnzbd answers but refuses the name, add `sabnzbd` to its host whitelist (Config > Special in SABnzbd).

A redirect from a Jellyfin, Navidrome or Plex server is followed only on the same host and port, never from https to http, so its token or password never goes anywhere else. A redirect anywhere else fails, and Test says so: use the address the server answers on.

### Deemix

Settings > Sources (admin) has the Deemix row, which saves three values:

- **Turned on**: off by default. Deezer is a download source only while this is on and a URL is set.
- **URL**: Deemix's address, such as `http://deemix:6595` on the private network in [Deemix](download-clients.md#deemix).
- **Downloads folder**: where DroppedNeedle sees Deemix's download folder. The default is `/deemix-downloads`. Set it to the folder mounted as Deemix's `/downloads`.

There is no quality setting: the quality comes from your quality list and your Deezer account. DroppedNeedle never changes Deemix's own settings.

### Lidarr import

Settings > Services > Lidarr import (admin) adds the artists your Lidarr monitors to your follows, so their new releases reach you as they would for any [followed artist](downloads.md#following-artists).

1. Enter your Lidarr address and its API key (in Lidarr under Settings > General > Security), Test, then save. Include any URL Base you set in Lidarr (for example `http://lidarr:8686/lidarr`). A redirect from Lidarr is followed only on the same host and port, never from https to http, so its key never goes anywhere else: use the address Lidarr answers on.
2. Under Artist sync, every artist Lidarr monitors is listed, except any whose MusicBrainz id is not a valid one. If Lidarr sends an artist with no MusicBrainz id at all, the list does not load. Those you already follow are marked Following; the rest are ticked. Untick any you don't want and press Import.

When Lidarr monitors every new album of an artist, the list marks it Auto-download, and the new follow gets auto-download turned on. An artist you already follow keeps its own auto-download setting. The follows go to the admin who runs the import. DroppedNeedle only reads Lidarr's status and artist list and changes nothing in Lidarr. It does not sync by itself: open the row again and import to pick up artists added to Lidarr since.

### Custom CSS

Profile > Appearance > Custom CSS takes your own CSS rules and applies them to the signed-in app once you save (not the sign-in, setup or app connect pages). Your theme, your desktop sidebar expanded state and your CSS are kept on your account, so they follow you to every browser and device you sign in on; each browser also keeps a copy so a reload paints at once. Another account on the same browser does not get them, and signing out takes your CSS off until you sign in again. Up to 20,000 characters. If you used custom CSS or chose a theme before they moved to the account, the first sign-in on that browser moves them up by itself.

The editor checks your CSS as you type, can preview it live before you save, and keeps your last 10 saves on your account (clearing the sheet leaves them there). [Custom CSS](custom-css.md) covers the editor, the variables and the style hooks you can rely on.

An admin can add site CSS under Settings > Home and look > Site CSS (up to 50,000 characters). It loads on every signed-in page on top of the app's own styles, and each person's CSS loads on top of it. The same section has "Let people add their own CSS", on by default: while it is off, nobody's own CSS is applied or can be saved, and their text is kept. An admin can also turn one person's CSS off under Settings > Users (the "Quota and custom CSS" button on their row); the text stays, and they can switch it back on.

Nothing in it may load from elsewhere, so a sheet is refused, with what was not allowed, when it holds `url()` or any other CSS function outside the set that only computes values (colours, gradients, maths such as `calc()` and `var()`, transforms, filters, shapes, timing, grid and selector functions), a backslash, `@import` or `@font-face`. The check reads strings and comments too, so a `url(` inside a comment is refused as well, and a few harmless functions such as `sqrt()` or `@supports selector()` are not on the list.

If your CSS makes the page hard to use, add `?nocustomcss=1` to the address (for example `https://music.example.com/?nocustomcss=1`) and load it. Your CSS and the site CSS stay off until the next full reload, so you can fix yours, turn it off or clear it.

For example, square corners and a softer muted text colour:

```css
:root, [data-theme] {
  --radius-box: 0 !important;
  --radius-field: 0 !important;
  --dn-muted: #8a8f8a !important;
}
```

## Updating and image tags

Update like any other container:

```bash
docker compose pull
docker compose up -d
```

Before a new version changes the database schema, DroppedNeedle writes a verified backup of the database. If an update goes wrong, see [Going back after a failed update](backups-and-restore.md#going-back-after-a-failed-update).

Two moving tags cover the two update channels:

- **`:latest`** (`droppedneedle/droppedneedle:latest`) tracks the newest stable release. Pre-releases never move it, and neither does a patch to an older line once a higher stable version is out.
- **`:beta`** (`droppedneedle/droppedneedle:beta`) tracks the newest release overall, whether beta or stable. Stay on `:beta` to get each new pre-release as well as the stable release once it lands, with in-app update notifications for both.

Every release is also published under its own immutable version tag, such as `droppedneedle/droppedneedle:v3.5.0` or `droppedneedle/droppedneedle:v3.5.0-beta.1`, for pinning.

## Running without Docker

### Debian, Ubuntu, Fedora, RHEL: install the package

Each release on GitHub carries a `.deb` and an `.rpm` for 64-bit Intel and AMD (`amd64`, `x86_64`) and 64-bit ARM (`arm64`, `aarch64`). Download the one for your system from the release and install it with the system's package manager, which also installs `ffmpeg`:

```sh
sudo apt install ./droppedneedle_<version>_amd64.deb      # Debian, Ubuntu
sudo dnf install ./droppedneedle-<version>-1.x86_64.rpm   # Fedora, RHEL, Rocky, AlmaLinux
```

On RHEL, Rocky and AlmaLinux 9 and later, `ffmpeg` comes from EPEL with CodeReady Builder turned on (`sudo dnf install epel-release && sudo dnf config-manager --set-enabled crb`) or from RPM Fusion; on version 8, from RPM Fusion.

The `.deb` starts the server straight away. The `.rpm` does not, as Fedora and RHEL expect: run `sudo systemctl enable --now droppedneedle`. Then open `http://<this machine>:8688`.

| What | Where |
|-|-|
| Server and `droppedneedle-tool` | `/usr/lib/droppedneedle/` |
| Web UI | `/usr/share/droppedneedle/web-ui` |
| Data: database, backups, key, plugins, uploads | `/var/lib/droppedneedle` (the `ROOT_APP_DIR`) |
| Settings | `/etc/droppedneedle/droppedneedle.env`, the variables above. Upgrades keep your changes |
| Logs | the journal: `journalctl -u droppedneedle` |

The server runs as its own `droppedneedle` account under a hardened systemd unit, with umask 027. `systemctl status droppedneedle` shows whether it is running; after changing the settings file, run `sudo systemctl restart droppedneedle`.

The account needs to reach your music. Either give the library folder to a group and add the account to it (`sudo usermod -aG music droppedneedle`), or add the group to the service with `sudo systemctl edit droppedneedle`:

```ini
[Service]
SupplementaryGroups=music
```

Restart the service after either. Folders under `/usr`, `/boot` and `/etc` stay read-only to it.

To upgrade, install the newer package the same way; a running server restarts on the new version, and the database backup before a schema change happens as usual. Removing the package (even a purge) keeps `/var/lib/droppedneedle` and the account; delete them by hand if you no longer need them.

`droppedneedle-tool` runs as the service's account with its settings: for example `sudo droppedneedle-tool recovery-code <user>` (stop the server first, as [Forgotten passwords and recovery](accounts-and-sign-in.md#forgotten-passwords-and-recovery) says).

Coming from a v2 install without Docker: stop v2, set `ROOT_APP_DIR` in the settings file to the folder that holds v2's `config` and `cache`, run `sudo chown -R droppedneedle: <that folder>`, restart the service and open the upgrade page ([Upgrading from v2](upgrading-from-v2.md)).

### Other systems: the release archives

Each release on GitHub also carries Linux builds, for a machine or container without Docker:

| File | What it is |
|-|-|
| `droppedneedle-<version>-x86_64-linux.tar.gz` | The server (`droppedneedle`) and `droppedneedle-tool`, for 64-bit Intel and AMD |
| `droppedneedle-<version>-aarch64-linux.tar.gz` | The same, for 64-bit ARM |
| `droppedneedle-frontend-<version>.tar.gz` | The web UI, in `static/` |
| `SHA256SUMS` | Checksums of these and of the packages |

The files are attached once the image is published, up to an hour after the release appears. `SHA256SUMS` goes up last, so once it is there the set is complete.

They are the binaries the image ships, and the packages above carry them too. They need glibc 2.28 or newer: RHEL, Rocky and AlmaLinux 8, Debian 10, Ubuntu 20.04 or later. Install `ffmpeg` for transcoding (on RHEL 8 and its rebuilds, from RPM Fusion) and, for Python plugins, Python 3.9 or newer, both on `PATH`. RHEL 8's `python3` is 3.6: install `python3.11` and run `sudo alternatives --set python3 /usr/bin/python3.11`.

Set these before starting `droppedneedle`:

- `ROOT_APP_DIR` to a folder the server's account can write. `config`, `cache`, `plugins` and `imports` go inside it, in place of `/app` in the tables above.
- `DROPPEDNEEDLE_STATIC_DIR` to the `static` folder from the web UI archive. The server copies it into the cache at each start, so it can sit where the server's account cannot write.
- `COMMIT_TAG` to the release's version, such as `v3.2.0`. The About page and the update check read it: unset, the server calls itself a dev build and always offers an update.
- `TZ` to your time zone. Unset, scans run in the system's zone (`/etc/localtime`).

Keep `droppedneedle-tool` in the same folder as `droppedneedle`: the v2 upgrade page runs it from there.

Run it as an ordinary account, never root, and only one server per data folder. `PUID`, `PGID` and `UMASK` belong to the image's entrypoint and do nothing here: files belong to the account that runs the server, under its own umask. Use 027 (`UMask=0027` in a systemd unit) to match the image, so the database and backups stay private. The other variables work as in a container.

To update, stop the server, swap in the new release's binaries and web UI, set `COMMIT_TAG`, and start it. The database backup before a schema change happens the same way. Coming from v2, point `ROOT_APP_DIR` at the folder that holds v2's `config` and `cache` and follow [Upgrading from v2](upgrading-from-v2.md). Where that page runs `droppedneedle-tool` in a container, run the same command directly, as the server's account with the same variables.
