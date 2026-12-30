<!-- Checked against the server's Subsonic and Jellyfin APIs and the Connect Apps pages, not yet against each app. -->

# Connect your music app

DroppedNeedle answers the OpenSubsonic and Jellyfin APIs, so music apps can play your library as if it were a Subsonic or Jellyfin server. This page says what to enter in each app.

## Contents

- [Before you start](#before-you-start)
- [What to enter](#what-to-enter)
- [Each app](#each-app)
- [Signing in from the browser](#signing-in-from-the-browser)
- [What apps get](#what-apps-get)
- [Share links](#share-links)

## Before you start

1. **An admin turns the APIs on.** Both are off until an admin switches them on under Settings > Apps and keys > Music apps: "OpenSubsonic API" for Subsonic apps, "Jellyfin-compatible API" for Jellyfin apps. Transcoding is set there too, and its "On-the-fly transcoding" switch also lets the web player transcode tracks your browser can't play ([Supported formats](library.md#supported-formats)). Just after the Jellyfin-compatible API is turned on, Jellyfin apps may be told the server is busy for a short while, longer on a large library.
2. **You make an app password.** Under Profile > Apps and sharing > App-passwords, give it a name (such as `Symfonium (phone)`) and create it. The password is shown only this once; if you lose it, revoke it and make a new one. Make one per app or device, up to 25, so you can revoke one without signing the others out. Your account password never works in a music app.

## What to enter

Profile > Apps and sharing > Connect an app shows the server address for each API that is on, with a copy button. They are your DroppedNeedle address followed by the API's path:

| Server type in the app | Server URL | Username | Password |
|-|-|-|-|
| Subsonic or OpenSubsonic | `https://music.example.com/subsonic` | Your DroppedNeedle username | The app password |
| Jellyfin | `https://music.example.com/jellyfin` | Your DroppedNeedle username | The app password |

With `BASE_PATH` set, it goes before the API's path: `https://example.com/music/subsonic` and `https://example.com/music/jellyfin`. Use the address the app can reach: the one your reverse proxy serves, or the server's own address and port (`http://192.168.1.5:8688/subsonic`) on your network.

Apps that use OpenSubsonic API keys can send the app password as the key instead of a username and password.

## Each app

| App | Server type to pick | Notes |
|-|-|-|
| Symfonium | OpenSubsonic | Its Jellyfin mode is not tested with DroppedNeedle |
| Finamp | Jellyfin | Transcoded playback uses HLS, which needs transcoding on under Settings > Apps and keys > Music apps |
| Feishin | OpenSubsonic | Shows word-by-word lyrics, singers, background vocals and translations where your lyrics files carry them |
| Arpeggi | Subsonic | |
| Jellify | Jellyfin | |
| Manet | Jellyfin | |
| Music Assistant | OpenSubsonic | Enter the address in three fields, see below. Its Jellyfin provider is not tested with DroppedNeedle |

### Music Assistant

Music Assistant (Home Assistant's music server) asks for the address in three fields:

- **Base URL:** `https://music.example.com`, with no path and no port.
- **Port:** only when it is not 80 or 443.
- **Path:** `subsonic`, or `music/subsonic` with `BASE_PATH` set to `/music`.

Put the app password in the API key field. To have plays count here, add Music Assistant's "Subsonic Scrobbler" plugin. Leave Music Assistant's own ListenBrainz and Last.fm scrobbling off while DroppedNeedle forwards your plays, or each play counts twice.

On a computer you can also install the web UI itself as an app, in its own window: see [Install as an app](install-as-an-app.md).

## Signing in from the browser

An admin registers the app once under Settings > Apps and keys > Sign-in from apps. In the app, choose browser sign-in, sign in to your DroppedNeedle server as usual, review the access shown and tap Allow. A Subsonic or Jellyfin app gets an app password that you can revoke under Profile > Apps and sharing > App-passwords. An app registered for the DroppedNeedle API gets a device session that you can revoke under Profile > Account > Signed in. Some of these, on a TV or console, show a short code to approve instead ([Sessions](accounts-and-sign-in.md#sessions)). See [Signing in apps from the browser](app-connect.md).

## What apps get

Apps list your own playlists and those shared with you, plus other people's public playlists if you turn on the switch under Profile > Apps and sharing, and your saved smart playlists read-only under their own switch there (on by default; a smart playlist with no limit shows its first 10,000 songs; edit them in DroppedNeedle). Plays in an app count like plays in the web player, and ratings sync with Subsonic apps. Stars and ratings from an app are the same hearts and ratings as in the web UI, so Discover learns from them too. A track rating set from an app follows your **One rating for every copy** setting under Profile > Your music, so with it on every verified copy of the song gets it.

Administrators can look up server play counts with
`POST /api/v3/library/play-totals`. Send up to 250 local IDs across the
`artists`, `albums` and `tracks` arrays. The response has counts by ID
and omits items with zero plays.

Clients using the native v3 API can also filter `GET /api/v3/library/tracks`,
`GET /api/v3/library/albums`, `GET /api/v3/library/artists`, and their matching
`/letters` endpoints with a JSON-encoded `rule_group` query parameter (up to 16
track rules or 8 album or artist rules, and 4096 bytes) with `match: "all"` or
`match: "any"`. `TrackRuleGroup` and `AlbumRuleGroup` accept `rating`,
`favorite`, `artist`, `genre`, and `year` (`is`, `at_least`, `at_most`, or
`between` over 1800-2100; tracks filter `local_tracks.year` while albums filter
the album release year). `TrackRuleGroup` also accepts `album_artist` (`is` or
`is not`), `date_added` (`in_last` or `not_in_last` over 1-36,500 days),
`duration` (`at_least`, `at_most`, or `between` in inclusive seconds up to
86,400), `lossless`, `play_count` (`is`, `at_least` >= 1, `at_most`, or
`between` over 0-1,000,000), and `last_played` (`in_last`, `not_in_last`, or
`never` over 1-36,500 days; `not_in_last` includes never-played tracks), plus
one nested level of `all`/`any` subgroups in `groups`. Play counts and
last-played times read strictly from the caller's personal listening history
(`library_play_history`) and never count playback events, imported listens, or
play marks. `ArtistRuleGroup` accepts `rating` and `favorite` only. Cursors
returned with a `rule_group` are bound to that rule group, pin the first page's
clock for up to 24 hours when a `last_played` window or `date_added` rule is
active, and return HTTP 400 if reused after changing the rules or after the
pinned clock expires.

Discover keeps playlists for you in your apps: "This week's set" (the albums of your weekly set your library holds), "From your shelves" (your own albums played a lot but not lately, and the ones you asked for and never played) and one for each of your Daily Mixes (its tracks your library holds, named as the mix). The app makes them and changes them by itself; you can play them in your apps but not edit them, and the web UI doesn't list them, as Discover shows them there already. A list whose section you switched off on Discover is left out, and "Playlists in my apps" under Profile > Home and Discover turns them all off. "Forget my history" removes them.

While you are in a [Jam](jams.md), yours or somebody's, it is one of your playlists in a Subsonic app, named as the Jam. It starts at the song playing now. Add songs to it there, and they join the Jam as they would on the web: the host's go to the end, anyone else's wait for the host's OK or take their turn. Renaming it, taking songs out and deleting it are for DroppedNeedle, and the app is told so. An app sees what others changed when it loads the playlist again. The playlist goes when you leave the Jam or it ends. Some apps, Supersonic for one, only offer playlists you own when you add a song, so they show somebody else's Jam but can't add to it. An app that saves a playlist by taking every song out and putting them back, as Symfonium does, can show a Jam but not add to it, not even your own. Jellyfin apps don't list Jams.

If you host the Jam, you can also play it from a Subsonic app that says when it pauses (Symfonium 15 or newer, Feishin, Supersonic and Tempus, with scrobbling switched on): pause the Jam in DroppedNeedle, open its playlist in the app and press Play. Other Subsonic apps play the songs without moving the Jam; see [Playing from a music app](jams.md#playing-from-a-music-app).

Similar songs (Subsonic `getSimilarSongs`) and instant mixes (Jellyfin's Instant Mix and Similar) come from your library only, and honour your private skip learning profile so recently skipped songs rest in your connected apps too. Once an admin turns on sound analysis (Settings > Library) and it has analysed nine in ten of your tracks, they are the tracks that sound like the song, album or artist; until then, and for a track it hasn't analysed yet, the album artist's own tracks. While it has, Subsonic apps that support the OpenSubsonic `sonicSimilarity` extension can also ask for tracks that sound alike and for a path of songs from one track to another, OpenSubsonic track responses expose the curated sound tags in `moods`, and Jellyfin items expose them in `Tags`. An artist's similar artists list the artists in your library that Discover found close to it. A track is transcoded only when the app asks for another format or a lower bitrate. A Jellyfin app gets at most 20,000 items per request, and apps that page through a list get the rest. The details, including sign-in limits, pictures and ids, are in [Music apps](discovery.md#music-apps).

### Your queue on every device

The web player and Subsonic apps that save their play queue share one saved queue. Start an album in an app, open DroppedNeedle in the browser, and the web player picks up from the same song and spot, paused, saying which app the queue came from, with Undo. It works the other way too: the web player saves its queue a moment after it changes, when you pause and when you leave the tab, so an app that loads its saved queue carries on from there.

- While the web player is playing or loading a song, it keeps its own queue, and its next save takes over.
- While its player is open and paused, the web player follows a save as it happens, or when you come back to the tab. Once you close the player, it saves nothing and waits until you next open DroppedNeedle.
- Only library songs are shared. YouTube and preview songs stay in that browser.
- A queue you left at a YouTube video waits there, paused, when you open DroppedNeedle again. A video you played on its own starts again.
- A queue holds up to 500 songs; the web player saves the current one and the songs around it. A song the library no longer holds is left out when the queue is resumed, and if it was the current song, the next one plays from its start.
- While you host a [Jam](jams.md) or listen along to one, the web player saves nothing. When you stop listening, your own queue is back. When you end your own Jam, its songs become your queue.
- Jellyfin apps don't save a play queue, so they don't share it.

A client signed in to the native v3 API reads and replaces the same queue with `GET` and `PUT /api/v3/me/play-queue`. Every save, from an app or the web player, reaches the person's open tabs as `play_queue_changed` on `/api/v3/events/stream`.

### Saved smart playlists

Saved smart playlists show in your OpenSubsonic and Jellyfin apps as read-only playlists while **Smart playlists** is on under Profile > Apps and sharing (on by default). A smart playlist with no limit shows its first 10,000 songs, and its song count and length match the songs shown. Apps can't edit, delete or share them; edit them in DroppedNeedle. A smart playlist an app already holds still opens by id with the switch off.

A client signed in to the native v3 API can save up to 100 private smart playlists built from track rule groups. Send a `name`, a `rule_group` (`match`: `"all"` or `"any"`, with 1 to 16 rules across `rating`, `favorite`, `artist`, `album_artist`, `genre`, `year`, `date_added`, `duration`, `lossless`, `play_count`, and `last_played`, and optionally one nested level of `all`/`any` subgroups in `groups`), an optional `sort` (`title`, `date_added`, `artist`, `album`, `random`, `play_count`, `rating`, or `last_played`; default `title`), an optional `order` (`asc` or `desc`; default `asc`), and an optional `limit` (`1` to `10000`) to `POST /api/v3/smart-playlists`. For example:

```json
{
  "name": "Five stars",
  "rule_group": {
    "match": "all",
    "rules": [{ "field": "rating", "op": "at_least", "value": 5 }]
  },
  "sort": "title",
  "order": "asc",
  "limit": null
}
```

The response includes the playlist's `id`, `revision`, live `track_count` (capped at `limit`), up to 4 distinct album `cover_urls`, and `artist_names` for any artist or album-artist rules. List the listener's definitions with `GET /api/v3/smart-playlists`, or use `GET`, `PUT` and `DELETE` on `/api/v3/smart-playlists/{id}` to read, replace or remove a definition.

Convert a Navidrome `.nsp` file into an unsaved draft with `POST /api/v3/smart-playlists/import`, sending `{ "content": "...", "file_name": "..." }` (`content` at most 64 KB). The response has a `draft` (`SmartPlaylistInput` or null when no rule can be used), `artist_names` for the draft's artist ids, `kept` and `total` rule counts, a `direction` (`exact`, `wider`, `narrower`, or `mixed`) saying how the draft's songs may compare with the file's, and `notes` listing every dropped, approximated, or ignored rule or setting with its source JSON and effect. Nothing is saved; adjust the draft and create it through `POST /api/v3/smart-playlists`. An unreadable file returns HTTP 400.

Each definition has a `revision` starting at 1. Send the revision you read as `expected_revision` on a `PUT` or `DELETE` to guard against edits from another device. A stale revision returns HTTP 409; read the current definition before retrying a change.

Clients can send a UUID as `idempotency_key` on create. Retrying the same request returns its existing playlist with HTTP 200. Reusing that key with a different request, or for a deleted playlist within 30 days of the original create, returns HTTP 409. Deleted playlist receipts expire 30 days after the original create so keys are not held forever.

Read matching tracks at `GET /api/v3/smart-playlists/{id}/tracks?limit=50`. Follow `next_cursor` as the next request's `cursor` until it is null. A page holds at most 500 tracks, ordered by the playlist's saved `sort` and `order` and capped at its `limit`. Reads reflect current ratings, favourites, personal listening history, artist merges and file availability. A random playlist accepts an optional `seed` on the first page only; the same seed returns the same shuffle, and cursor pages continue that shuffle without repeating tracks. When a playlist uses a `last_played` window or `date_added` rule, or sorts by `play_count` or `last_played`, cursors pin the first page's snapshot clock for up to 24 hours so recency cutoffs and personal play counts hold steady across pages. Start at the first page again after editing the playlist or after a cursor expires.

## Share links

A share link is a link to songs that anyone can open, with no account. It opens a page that shows what was shared: one song in its sleeve, an album with its track list, or a playlist with each song's cover. A song or an album also shows its genre when its files are tagged with one. Make one with **Share link** in the menu of a song, an album or a playlist in the web app, which shows the link with buttons to share or copy it, or with a Subsonic app's Share button (Arpeggi has one). The web app makes links, and links open, with the OpenSubsonic API off; a Subsonic app needs it on to make them. The page offers no download button, but it plays the original files, so whoever has the link can save them. **Open in** links, under a shared song or in each song's menu, search for it on Spotify, Apple Music, YouTube Music and Deezer, for a friend who listens there.

- **Off until an admin turns it on,** under Settings > Sign-in and access > Share links. Only admins and trusted users can make links, and only those the download setting under Settings > Sign-in and access lets download. A link stops working when its owner loses either.
- **Every link expires.** The app can ask for a date; with none, or one later than the admin allows ("Longest a link lasts", 365 days unless changed), the link lasts that longest time. Lowering it closes links already older than the new limit. The app can change a link's description and expiry later.
- **A link plays only what was shared:** the songs it was made with, from a song, an album or a playlist, and nothing else on the server. A song later removed from the library leaves the page.
- **Your links** are listed in Profile > Apps and sharing > Share links, each named for the song, album or playlist it shares, with how many songs it holds, when it stops working and how often it was opened, to send again or delete. Admin API keys can't make, list or delete share links.
- **Stopping a link:** delete it there or from the app. Links also stop when they expire, while share links are off, and if the server's data key is replaced. A preview a chat app already showed may keep its name and cover after the link stops.
- **The player:** **Play** and **Shuffle**, or tap a song to play from there. A song's menu has **Play next** and **Add to queue**. The player bar at the foot has previous, play, next, a scrubber, shuffle and repeat (off, the queue, or the song), and its queue button shows what's playing, the songs you queued (drag them, move them with the arrow keys on their handle, or take them out), and what comes next. On a phone, shuffle and repeat sit in the queue. A one-song page has just play/pause and the scrubber. A long list (20 songs or more) has a **Find a song** box. The queue lives in the page only. With scripts off in the browser, each song keeps a plain player.
- **Save to a music service:** off by default. An admin can turn on **Save to a music service** under Settings > Sign-in and access > Share links to add a **Save to** row on album and playlist share pages: Spotify, Apple Music, YouTube Music and Other services. A press sends the songs' titles, artists, albums and ISRCs (from the files' tags) to [Soundiiz](https://soundiiz.com), a separate service, and opens its page with the songs. There the visitor signs in to their service, checks the matches and saves the playlist, under Soundiiz's own terms and plan limits (its free plan saves one playlist at a time). A page sends its first 200 songs. Soundiiz keeps the list 24 hours, so each page and service asks it once a day at most (unless the share's title or songs change), however many people press. Signing in there opens a pop-up, which some chat apps' built-in browsers block: open the page in your browser then.
- **Link previews:** a chat app that shows previews shows what was shared: the song, album or playlist's name and a line such as "Album · Artist · 2025 · Trip Hop" or "Playlist · 24 songs · 1 h 32 min". Its cover shows too once a public `https` address is set, since a preview needs the cover's full address. A link to songs picked in an app says how many there are.
- **The address:** links use the first `https` address under Settings > Network > [Public address](reverse-proxy-and-security.md#public-address), else the address the app or browser used. For links that work outside your network, your reverse proxy only has to publish addresses that start with `/share/` (after any `BASE_PATH`); the rest of the server can stay private.
- **Jam guest links:** a [Jam's](jams.md#guests) guest link follows the same Share links switch, the same role and download rules, and the same `/share/` path (`/share/jam/...`). It opens behind a 6-digit code so people without an account can see the Jam and suggest library songs, with no audio.

The page counts its visits, at most one a minute, which the app can show; a chat app fetching its preview counts as one. Each address may open share pages at the rate limit for requests without sign-in.
