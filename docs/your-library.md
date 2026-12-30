# Your library

Everyone on a server has a library of their own: the albums and songs they asked for or added, out of what the server holds. Adding a song or an album the server already holds is instant and downloads nothing. Removing one takes it out of your library only; the files stay. How the server scans and identifies its albums is [The library](library.md).

## Contents

- [Whole or own](#whole-or-own)
- [What the marks mean](#what-the-marks-mean)
- [Adding albums](#adding-albums)
- [Single songs](#single-songs)
- [Removing albums](#removing-albums)
- [When your adds need approval](#when-your-adds-need-approval)
- [Music apps](#music-apps)
- [For admins](#for-admins)
- [For apps and scripts](#for-apps-and-scripts)

## Whole or own

Each account has one of two libraries, set by an admin:

- **Whole library**: every album on the server, including new ones as they land, less any you removed. Accounts made before this version, and the first admin, have it.
- **Own library**: only the albums and songs you asked for or added. New accounts start here unless an admin changed the default.

Music joins an own library when you would expect it to: an album you request lands, a manual search pick downloads, a followed artist's auto-download or a Weekly Mix album lands, a song you asked for lands, or you put a song in one of your own playlists (one you built, imported or keep in sync from Spotify). A song joins alone, without the rest of its album. Playlists other people share with you, mixes and radio play in full but add nothing. Albums the import folder or a scan brought in show in whole libraries; own libraries get them by Add.

Library > Albums, Artists and Tracks show your library. The switch under the title shows **On the server** instead: every album the server holds, with Add on the ones you don't have. Artists and tracks follow your albums and songs. Favourites, Home's library shelves, radio, Daily Mixes, your Weekly Mix and the lists on rotation draw from your library. Search, Discover, new releases, charts such as Popular and Trending, and your history list everything as before and mark what isn't yours, with Add where the server holds it.

## What the marks mean

| Mark | Meaning |
|-|-|
| In your library | Yours. It shows in your lists and plays. |
| On the server | The server has the files but it isn't in your library. Add is instant, with no download. On an album of yours, it marks a song you don't have. |
| Waiting for approval | You asked to add it and an admin decides. Tiles say "Waiting". |
| Requested | The server doesn't have it yet, so it downloads. |

## Adding albums

Press **Add to my library** on an album page, or **Add** on an album on the server: in the Library's On the server view, in search, in an artist's Discography, and on Discover and Home. Nothing downloads. On Discover, a pick the server already holds carries an "On the server" sticker, and **Keep** adds it.

To add many albums at once from **Library > Albums > On the server**, use **Not in my library** to narrow the list to albums you don't have yet, press **Select** beside it, and tick albums individually, hold **Shift** to select a range, or press **Select all** to add every album matching your current search, filters, and Smart Rules (you can still untick exceptions). Adding everything matching adds what the server already holds without starting background downloads for partial albums.

When the server holds only part of an album, adding a single album or explicit pick adds what is there and requests the rest, which counts against your request quota and waits for approval like any request of yours. Requesting an album the server already holds in full adds it the same way. To take only what is there, press **Add only these N** beside Add: nothing is requested.

## Single songs

An album is yours whole or in part. Whole, songs that reach it later are yours too, except ones you took out. In part, you have only the songs you chose, and later ones stay out.

- **Add**: a song's menu has **Add to my library** on an album's page, on the server view of Library > Tracks and in search, and **Add song** on a playlist. Nothing downloads. On an album of yours, a song you don't have shows in muted ink with its own Add.
- **Ask**: requesting one song brings that song into your library, not its album, whether the server has it already or downloads it.
- **Remove**: **Remove from my library** in a song's menu takes that song out and leaves the rest. Taking out the last song you have of an album on its page asks to remove the album.

An album you have a part of counts your tracks, such as "9 of 12 tracks", and playing, shuffling or queueing it takes only those. A song you don't have still plays from its own row. **Add whole album** in the album's menu makes all of it yours, and requests what the server lacks like any Add.

## Removing albums

**Remove from my library** is in an album's menu. The files never move, and the album stays on the server for everyone else. The toast has **Undo**, which puts back exactly what you had, a part as that part, and downloads nothing. Add brings the whole album back later. If your adds need approval, Remove asks first and has no Undo, since adding it back waits for an admin. This holds for songs too. Your hearts, ratings and plays stay.

On either library, nothing automatic brings a removed album or song back: not a scan, not a playlist, not a download someone else asked for. Your own Add does, and so does your own request for it landing, or an admin's add for you.

An admin's **Remove from server...** is a different action: it removes the album for everyone. When someone else added it to their library, the dialog says so and asks before it removes it for everyone. The same goes for removing one song's file or files not on the edition, which trusted people can do too; they can't remove what someone else has, only an admin can. A whole library counts here only for what its owner added themselves.

## When your adds need approval

An admin can make a plain user's adds wait for approval on an own library (on a whole library adds are always instant, and trusted people and admins never wait). Then:

- **Add** becomes **Ask to add**, and the album shows "Waiting for approval" until an admin decides. **Cancel ask** takes the ask back.
- **Remove from my library** asks first, with no Undo: adding it back is a new ask. Songs are asked for, cancelled and removed the same way.
- An album waiting for approval, or one on the server you haven't been given, doesn't play yet, in your own playlists either. Its songs show in muted ink on its page and in search.
- Playlists other people share with you and Jams play in full, each song as long as its owner can play it. You can't add a song you can't play to someone else's playlist or to a Jam.
- Your mixes, Discover lists and radio leave out albums not approved for you. Discover shows them with Ask.
- A manual search pick downloads as anyone's does, then waits as an ask.

When an admin decides, you get a notice: "3 of 4 albums added to your library", or "An admin declined Salt and Static". A declined album goes back to "On the server", and you can ask again.

## Music apps

Subsonic and Jellyfin apps show only your library. They have no way to add an album or a song; use the web app, and it shows in your apps once it is yours. Of an album you have in part, apps show only your songs. An album waiting for approval doesn't play in apps either.

## For admins

**Settings > Users**: the button on a person's row (Library, quota and custom CSS) opens their **Library**, Whole or Own, and **Adds need approval**, which applies on Own only. The row says which they have. Switching someone to Own starts their library from what they requested and their own playlists, so it is never empty by surprise. Switching back to Whole removes nothing.

**Settings > Users > New accounts** sets what a new account starts with: Own library (the default) or Whole library, and whether its adds need approval. It applies when an account is made, by you or by a Plex, Jellyfin or single sign-on sign-in. Existing accounts keep their own setting.

**Requests > Approvals** has one "Add from the server" card per person whose adds wait. Open it to see the albums ("3 songs of Winter Psalms" when they ask for only those songs), untick any you don't want, then Approve: the ticked albums join their library at once and the unticked are declined. Nothing downloads. The Approvals badge counts each person's card once.

**In nobody's library** is a third view on Library > Albums, Artists and Tracks, for admins: the albums nobody can browse to. Anyone on a whole library counts as having every album they haven't removed, so while one such person hasn't removed an album, it isn't listed. The view is usually empty, and says who has the whole library when it is. Songs everyone removed stay on disk until you remove them or turn on auto-recycling under **Settings > Storage and cache > Retention**; songs nobody ever removed stay on disk until you remove them.

**Auto-recycle songs nobody has** (**Settings > Storage and cache > Retention**, off by default): when enabled, songs that everyone explicitly removed from their libraries wait for the configured grace period (default 30 days) and then move to the recycle bin on the regular clean-up pass. Songs nobody ever removed (such as freshly scanned tracks), songs held or requested by any account (including untouched whole-library accounts), and songs in user playlists, active share links, live Jams, active wanted watches, or open requests are never touched. Moved files stay recoverable via **Put back** in the Recycle Bin for its retention window, and turning the switch off clears all pending countdowns immediately.

**Add to someone's library...** is in an album's menu, and in the nobody view on each album (in both Grid and List views) and on albums you select. You can tick individual albums, hold **Shift** to select a range, or press **Select all** to pick every album matching your active search, filters, and Smart Rules (unticking any exceptions). Tick the people to add them for. It never waits for approval, and it brings back an album a person removed; they can remove it again. People who already have a single album show ticked and locked.

## For apps and scripts

The [OpenAPI document](accounts-and-sign-in.md#scripts-and-the-api) has the full shapes.

- **`place`** says where an album or a song stands in the caller's library: `yours`, `waiting` (an ask an admin decides), `on_server` (the server holds it, the caller doesn't), or `not_held`. It is on library albums and tracks, search and suggest rows, album and artist pages, releases, Home and Discover rows, and library membership (`places`). A song has its own `place`: on an album that is `yours`, one the caller doesn't have is `on_server`, or `waiting`. Request answers carry it when the server already held the music. **`mine_track_count`** on an album is how many of its songs the caller has, present only when that is fewer than `track_count`.
- **`in_library`** keeps its meaning, "the server holds it", and is superseded by `place`. New code should read `place`.
- **`view`** on `GET /api/v3/library/albums`, `/artists`, `/tracks`, their letters, `/albums/formats`, `/genres` and `/decades`: `mine` (the default), `server`, `not_mine`, or `nobody` (admins only, 403 otherwise).
- **`POST /api/v3/me/library/albums`** with `{ "album_ids": [...] }` (1 to 100 local album ids) adds albums, and answers each id's `place` in the order given; an id the server holds nothing of answers `not_held`. **`POST /api/v3/me/library/albums/from-view`** with `{ "filter": { ... }, "exclude_ids": [...] }` bulk-adds every album on the server not yet in the caller's library matching the active filters (up to 1,000 exclusions), without starting downloads for partial copies. **`DELETE /api/v3/me/library/albums`** with `{ "album_ids": [...] }` removes them, or cancels an ask still waiting, and answers `removed`: what the caller had of each. **`POST /api/v3/me/library/restore`** with `{ "albums": [...] }` (1 to 100 of those entries) puts exactly that back, without downloads.
- **`POST /api/v3/me/library/tracks`** with `{ "track_ids": [...] }` (1 to 500 local track ids) adds only those songs, without downloads, and answers each one's `place` in the order given. **`DELETE`** on the same path takes them out, or cancels an ask for them. The last song of a part takes the album along.
- **Removing from the server** (`DELETE /api/v3/library/albums/{id}` and `/library/tracks/{id}`, `POST /api/v3/library/albums/{album_id}/edition/extras/remove`) answers 409 `OTHERS_HAVE_IT` when someone else has the music in their library. Only an admin's `for_everyone=true` removes it then.
- **`GET /api/v3/me`** and the admin account list carry `library_mode` (`whole` or `own`) and `adds_need_approval`.
- The event stream sends **`library_changed`** to a person when an admin decides their asks, adds albums for them or changes their library setting.
- Admin only: `PUT /api/v3/admin/users/{id}/library`, `POST /api/v3/admin/users/library/albums` (1 to 100 albums for 1 to 50 accounts), `POST /api/v3/admin/users/library/albums/from-view` (every matching album in nobody's library minus up to 1,000 `exclude_ids`, for 1 to 50 accounts), and `GET /api/v3/admin/users/library/albums/{album_id}` (every account and its place), which API keys can't reach; `GET`/`PUT /api/v3/settings/new-accounts`; and `POST /api/v3/requests/approvals/library-adds/{user_id}/decide` with `approve_ids` and `reject_ids` (chunked for large cards).
