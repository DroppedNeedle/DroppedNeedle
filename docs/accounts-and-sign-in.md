# Accounts and sign-in

Who can do what, the ways people sign in, and how to get back in when a password or single sign-on fails. Music apps sign in differently: see [Connect your music app](connect-your-app.md).

## Contents

- [Users and roles](#users-and-roles)
- [Sessions](#sessions)
- [Forgotten passwords and recovery](#forgotten-passwords-and-recovery)
- [Single sign-on (OIDC)](#single-sign-on-oidc)
- [Signing in with Plex or Jellyfin](#signing-in-with-plex-or-jellyfin)
- [Scripts and the API](#scripts-and-the-api)

## Users and roles

| Role | Requests | Admin |
|-|-|-|
| Admin | Requests start immediately, no approval | Everything: users, approvals, all settings |
| Trusted | Requests start immediately, no approval | Library curation: editions, matches, the review queue, drop imports, removing tracks, the Recycle Bin (not emptying it) and upgrades. No settings or users |
| User | Requests wait for admin approval | Nothing admin side |

Each account also has a library of its own, whole or own, and an admin can make a User's adds from the server wait for approval on an own library: see [Your library](your-library.md#for-admins).

Only an admin removes whole albums, and, in the review queue, uses **Take out of library**, **Put back in library** and **Look again**.

Asking for an album a User's request already waits for joins that request. If it waits for room in its owner's quota, a trusted user's or admin's ask starts it when the asker has room. If it waits for approval, it keeps waiting until an admin approves it under Requests > Approvals, even when a trusted user or an admin joined.

The first account is always admin. Later accounts are created by an admin or automatically on first Jellyfin, Plex, or OIDC sign-in (start as User unless OIDC role mapping assigns Trusted or Admin). Plex, Jellyfin and OIDC sign-in are switched on and off in the UI. Username and password sign-in is on unless the server is started with `ALLOW_PASSWORD_LOGIN=false` (see [Configuration](configuration.md)); then the sign-in page offers only the other methods, and passwords cannot be set, changed or recovered. First-admin setup and app passwords still work.

Local passwords must be at least 8 characters by default. Admins can change the minimum length (4 to 64 characters) under Settings > Sign-in and access > Passwords; it applies when passwords are created, changed or reset, and existing shorter passwords keep working on sign-in.

Deleting an account under Settings > Users also deletes its play history.

Any signed-in user can see other users' display names, and nothing else about them, when sharing a playlist. Only names people chose are listed: someone shows up there once they save a display name under Profile, when an admin typed one other than their username while making their account, or once an admin renames them under Settings > Users (the pencil on their row). A name that came from Jellyfin, Plex or single sign-on is never listed until one of those happens. Someone's private playlist shows to everyone else on the Playlists page under Shared with you as a locked row with its track count and its owner's display name if they chose one, never its name, cover or songs; **Only me** in Share says so. Shared and public playlists name their owner the same way in the web UI and in music apps.

## Sessions

Sessions last 30 days and end with the account if an admin deletes it. "Sign out everywhere" on Profile > Account > Signed in signs every browser and device out of your account; an admin can do it for anyone from Settings > Users. App passwords are separate and keep working. More in [Signing out everywhere](reverse-proxy-and-security.md#signing-out-everywhere).

Some apps on a TV, console or computer show a short code to link the device instead of asking for a password. Open the link they show (or scan their QR code), or go to `/connect/device` on your DroppedNeedle address and type the code. Check the code and the device name match what the device shows, then tap Allow. Only allow a device you started signing in yourself and have in front of you. The device then appears under Profile > Account > Signed in, where you can revoke it. If an app is allowed to approve codes from a signed-in phone, revoking or signing out that phone also signs out any devices it approved.

## Forgotten passwords and recovery

Forgot a password? An admin makes a one-time recovery code for the account under Settings > Users, and "Forgot password?" on the sign-in page takes it. If no admin can sign in either (for example single sign-on stopped working), make the code on the host. Stop the server first, because the command refuses to run while it is up:

```bash
docker compose stop droppedneedle
docker compose run --rm droppedneedle droppedneedle-tool recovery-code USERNAME
docker compose up -d droppedneedle
```

`droppedneedle` is the service name in your compose file; use yours if it differs.

Without Compose (Unraid, Portainer, Synology, where `docker` needs `sudo` over SSH), stop the container and run the command with `docker run`:

```bash
docker stop droppedneedle
docker run --rm -e PUID=1000 -e PGID=1000 \
  -v /path/to/config:/app/config -v /path/to/cache:/app/cache \
  droppedneedle/droppedneedle:TAG droppedneedle-tool recovery-code USERNAME
docker start droppedneedle
```

Use the server's own values:

- Its PUID and PGID (99 and 100 on Unraid), so the files keep their owner.
- The host folders it mounts at `/app/config` and `/app/cache` (on Unraid, the template's Config and Data paths).
- Any `ROOT_APP_DIR`, `CONFIG_DIR`, `CACHE_DIR` or `LIBRARY_DB_PATH` it sets, each as `-e NAME=value`. A `LIBRARY_DB_PATH` outside `/app/cache` needs its own `-v` as well.
- The image it runs, in place of `droppedneedle/droppedneedle:TAG`: `docker inspect -f '{{.Config.Image}}' droppedneedle` prints it. If you pulled a newer one since and the container has not been recreated, use the id `docker inspect -f '{{.Image}}' droppedneedle` prints instead. A newer image may upgrade the database, and the server then refuses to start on it.

`droppedneedle` is the container's name; use yours if it differs.

The code works once, for 15 minutes: open "Forgot password?" on the sign-in page and enter the username, the code and a new password. `USERNAME` is the DroppedNeedle username, which can differ from the name the account has with an OIDC provider; `droppedneedle-tool recovery-code --list-admins` prints the admin usernames.

An account that only signs in through OIDC, Plex or Jellyfin has no password yet. Signed in, its owner can add one under Profile > Account with **Set a password**. Otherwise the host command says the account has none, and the code then gives it its first password; its other sign-in stays linked. A code made by an admin under Settings > Users is only for accounts that already have a password. It is still simpler to keep one admin with a username and password.

If the server runs with `ALLOW_PASSWORD_LOGIN=false`, the code cannot be used until you start it again with `ALLOW_PASSWORD_LOGIN=true` (or without the variable). Turn it back off once you are in.

The command asks for no password of its own: anyone with access to the machine and its data folders can run it.

## Single sign-on (OIDC)

Any OpenID Connect provider works (Authelia, Keycloak, Authentik, Pocket ID, and others):

1. In your provider, create a client for DroppedNeedle. Set its redirect URI to `https://your-droppedneedle-url/api/v3/auth/oidc/callback`. If you serve DroppedNeedle under a sub-path with `BASE_PATH`, put that in front: `https://example.com/music/api/v3/auth/oidc/callback`.
2. Under Settings > Sign-in and access > Single sign-on, enter the issuer URL, the client ID, the client secret (leave it empty for a public client), and the same redirect URI. Keep `openid` in the scopes; `openid email profile` is the default.
3. Test, switch it on and save. A single sign-on button appears on the login page.

To match your provider's name or add a short note for your users, open **Sign-in page text** under Settings > Sign-in and access > Single sign-on. You can set a custom **Button label** (up to 60 characters, default `Continue with SSO`) and **Intro text** above the button (up to 200 characters, default `Sign in using your organisation's single sign-on provider.`). Both are plain text, fall back to the defaults when left blank, and are only served on `/login` while single sign-on is switched on. The tab label itself stays **SSO**.

When everyone signs in through your provider, turn on "Go straight to SSO" there as well: the login page then starts single sign-on right away instead of showing the sign-in methods. `/login?local` still shows them, for an admin who can't use single sign-on. Signing out lands on `/login?local`, so the provider doesn't sign you straight back in. A single sign-on that fails when your provider sends you back, or that can't reach the provider, lands on the sign-in page too, with a short message on the single sign-on tab: **Continue with SSO** tries again, and the password tab is still there while password sign-in is on. A session that runs out goes to `/login` and signs in again by itself. "Sign out everywhere" ends DroppedNeedle's sessions, not your provider's, so another device sent to sign in again may go straight back in through single sign-on. The switch does nothing while single sign-on is off.

To assign **Trusted** or **Admin** roles from your identity provider, turn on **Map roles from SSO** under Settings > Sign-in and access > Single sign-on:

- **Claim path** (default `groups`): names the claim holding a person's groups or roles. Flat claim names (`groups`, `roles`), literal colon or dotted keys (such as Zitadel's `urn:zitadel:iam:org:project:roles`, read from the object's keys), and dot-separated nested paths (such as Keycloak's `realm_access.roles` or `resource_access.<client>.roles`, up to 8 segments) all work. For providers like Authelia and Pocket ID that only send groups when requested, add `groups` to **Scopes** above (for example `openid email profile groups`).
- **Trusted groups** and **Admin groups**: exact, case-sensitive group or role names, one per row (spaces and commas are supported; up to 50 per list). Precedence is `admin > trusted > user`. Leave **Admin groups** blank to keep admin promotion manual, or **Trusted groups** blank to skip automatic trusted roles.
- **Update role on every sign-in** (off by default): while off, mapped roles apply on first sign-in only so manual role changes under Settings > Users stay intact. Turn it on to sync roles from SSO on every sign-in for existing OIDC-linked accounts.
- Safety guards: the first account on an empty install always becomes admin regardless of group claims; linking an existing account by verified email never promotes or changes its role; continuous sync never demotes the last remaining admin, never demotes existing admins when **Admin groups** is blank, and never demotes existing trusted accounts when **Trusted groups** is blank. Demoting an admin via SSO immediately revokes their admin API keys. While role mapping is on, if your provider advertises a `userinfo_endpoint`, DroppedNeedle requires a reachable `userinfo` response whose `sub` matches the verified `id_token` (otherwise sign-in fails closed instead of falling back or demoting accounts).

Things worth knowing:

- Use https for the provider. Plain http only works when the provider runs on the same machine or on your local network (a 10.x, 172.16-31.x, 192.168.x, 100.64-127.x or IPv6 local address, or `localhost`), and that applies to every address in its discovery document too. A v2 setup that used plain http to a public address stops working until you switch the provider to https; the server log and the Test button say so. DroppedNeedle also does not follow redirects from the provider, so enter its final URL.
- The issuer URL is the one your provider lists as `issuer` at `/.well-known/openid-configuration`. DroppedNeedle checks that the two match and refuses to log in if they don't.
- DroppedNeedle checks the signature, audience, expiry and nonce of every login token against the keys your provider publishes, so the server needs to reach your provider directly, not only your browser.
- A sign-in only joins an existing DroppedNeedle account when the provider says the email address is verified. Otherwise it creates a new account.
- The first account on a fresh install becomes the admin, whichever way it signs in. While a v2 backup is kept and no account exists yet, first-admin setup must run on `/setup` with the code from the server log before OIDC, Jellyfin or Plex sign-in can be used.
- Coming from v2? v3 does not answer v2's callback, `/api/v1/auth/oidc/callback`. Add the v3 address at your provider before you upgrade, or as you upgrade if it allows only one. The upgrade stops until you have, and changes the address under Settings > Sign-in and access for you when it ends in v2's path; otherwise enter the new one there after the upgrade.

## Signing in with Plex or Jellyfin

Turn on **Allow login with Plex** under Settings > Services > Plex (with a valid `http://` or `https://` Plex URL and token saved), or **Sign in with Jellyfin** under Settings > Services > Jellyfin, whose URL must be an http or https address. Jellyfin sign-in works without **Use Jellyfin**, as Plex sign-in works without **Use Plex**, so a Jellyfin server you use only for accounts doesn't need its music shown in DroppedNeedle. The login page then shows the matching tab, and the sign-in only works while the switch is on.

- Jellyfin checks the username and password against your Jellyfin server. A redirect from it to another host or port is not followed, so the password goes nowhere else, and the sign-in fails until the Jellyfin URL is the address the server answers on.
- Plex sends the user to plex.tv to approve the sign-in, then verifies that the account has access to the configured Plex server. Only accounts that can reach that server get in, and if DroppedNeedle cannot reach the server to check, nobody gets in until it can.
- Plex login always requires a valid `http://` or `https://` Plex URL (with no credentials, query, or fragment) and a Plex token under Settings > Services > Plex, even when **Use Plex** itself is switched off. Saving **Allow login with Plex** without both is refused, and if an older database already carried the switch without a valid URL and token, Plex sign-in stays off until both are set.

Either way the user's own media account is linked for playback, so plays count for them without extra setup. Admins can also pre-create accounts for everyone on the media server from Settings > Users > Import; those people then sign in with Plex or Jellyfin and land in their account.

## Scripts and the API

The OpenAPI document is served at `/openapi.json` on your instance. Apart from sign-in, setup and the OAuth callbacks, every `/api/v3/*` route takes a Bearer token, a session cookie or an admin API key; the Wrapped API takes its own key. Everything under `/api/v3/settings/*` needs Admin, except reading the Connect Apps settings, and `/health` stays public for the container check.

### API keys

Admins can create long-lived, named API keys under Settings > Apps and keys > API keys for dashboards (Homepage, Homarr, Grafana) and automation scripts. Each key starts with `dnk_`, is shown once on creation, and is stored only as a SHA-256 hash. Send the key in either header:

```bash
curl -H "X-Api-Key: dnk_..." https://music.example.com/api/v3/library/stats
curl -H "Authorization: Bearer dnk_..." https://music.example.com/api/v3/library/stats
```

`/health` stays public and needs no key, so uptime monitors work without one.

Each key is created with one of three scopes:

| Scope | What it can reach |
|-|-|
| **Stats & health** | Read-only allowlist of summary and status endpoints: library stats, system health, version, library activity, download activity summary, active request and approval counts, queue/cache/provider stats, active problems, current scan run, and cache sync status. |
| **Read-only** | `GET` and `HEAD` requests across the API, excluding settings, plugins, backups, setup, diagnostics, Spotify/Lidarr/ListenBrainz import, custom cards, layouts, appearance and CSS themes, notifications, share links, Jam guest links, and user/auth/connection routes. |
| **Full access** | Full admin API access for automation scripts, except managing API keys, accounts, sessions, passwords, personal connections, share links, Jam guest links, auth/security/federated-login/media-server/download-client/indexer/appearance settings, Spotify and Lidarr import, backups, custom cards and card feeds, page layouts, CSS themes, notifications, plugins, and the live event stream. |

Note that `/api/v3/library/stats` includes the creating admin account's favorite counts, and that a key reads the library as its creating admin's library: pass `view=server` to read everything the server holds. The library routes are in [Your library](your-library.md#for-apps-and-scripts).

Keys can be set to never expire (the default) or to expire after 30 days, 90 days, or 1 year. Every key runs as its creating admin account and stops working immediately if you revoke it, if it expires, or if that account is deleted or demoted from admin (demotion revokes the account's keys so they do not come back if the account is promoted again). API keys are independent of browser sessions: "Sign out everywhere" and password changes do not revoke them.

### Tokens for scripts

A script or command-line tool should keep a token, not the account's password. It sends the token in an `Authorization: Bearer <token>` header. There are two ways to get one:

- Sign in with `POST /api/v3/auth/login`, sending `"transport": "bearer"` with the username and password. The answer's `token` field holds the token. Leave the transport out and the server sets a cookie and returns no token. With `ALLOW_PASSWORD_LOGIN=false` the login route answers 403. An account that signs in only through Jellyfin sends its Jellyfin username and password to `POST /api/v3/auth/jellyfin/login` instead, with the same `transport` field, while Jellyfin sign-in is switched on.
- From a signed-in session, `POST /api/v3/auth/device-sessions` with a `label` of 1 to 80 characters that names the script mints a token for it. The answer's `token` field holds the token. Minting a label that is already in use replaces the old token, which stops working at once. A device token cannot mint another one. The web UI has no screen for this yet.

Sign in once from a shell (this needs `jq`). The password is read from a prompt, not written into the script:

```bash
printf "Password: "; read -rs DN_PASSWORD; echo; export DN_PASSWORD
TOKEN=$(jq -nc '{username: "alice", password: $ENV.DN_PASSWORD, transport: "bearer"}' \
  | curl -fsS https://music.example.com/api/v3/auth/login \
      -H "Content-Type: application/json" -d @- \
  | jq -r .token)
unset DN_PASSWORD
```

A token lasts 30 days from when it was issued, and there is no refresh. After that the script signs in again, or a new device token is minted. The server keeps only a hash of each token, so a lost token cannot be shown again. Every token shows in Profile > Account > Signed in, and "Sign out everywhere" ends them all. Apps registered for the DroppedNeedle API can also request a device session using [browser sign-in](app-connect.md). Apps registered for Subsonic or Jellyfin receive an app password valid only on those compatibility APIs.

### Wrapped API

The Wrapped API lets an outside service, such as a newsletterr instance, read your users' year in review. It is not the page each person sees for themselves ([Your year in review](year-in-review.md)): that one counts plays made here, and the key cannot read it. An admin sets it up under Settings > Apps and keys > Wrapped API: press "Generate new key", save, and paste the same key into the other service. While no key is saved, every Wrapped request is refused.

The service sends the key in an `X-Wrapped-API-Key` header and needs no account. It can read:

| Route | What it answers |
|-|-|
| `GET /api/v3/wrapped/users` | Every user's id and display name, their email address when one is set, and whether they linked ListenBrainz |
| `GET /api/v3/wrapped/user/{user_id}` | One user's year so far: their top 10 artists, songs, albums and genres, how many songs they loved (counted up to 100) and an estimate of their listens |
| `GET /api/v3/wrapped/server` | A leaderboard of those estimates for every user with data, and ListenBrainz's top artist and album across all its listeners this year |

The numbers come from each user's own ListenBrainz account, linked under Profile > Scrobbling. A user with no ListenBrainz link, or an id that matches no user, gets an empty answer (`has_data` false), not an error, and so does everyone while "ListenBrainz recommendations" is off under Settings > Services > ListenBrainz. The listen estimate adds up the top artists only, not every play.

Anyone with the key can read every user's name and email address, so keep it like a password. Generating and saving a new key shuts the old one out at once.
