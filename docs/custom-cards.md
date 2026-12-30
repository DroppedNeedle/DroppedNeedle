# Custom cards

Your own cards for Home, beside the built-in widgets. There are two kinds:

- **Studio cards** are built from blocks in the Card Studio. No code, and anyone can make one.
- **Code cards** are one small HTML file that runs in a sealed frame. An admin decides who may make them.

Both are made under **Customise > Add widgets > Custom**, kept in **My cards** (up to 20 each person, 20 more on the house layout), and placed, edited, exported and deleted the same way. Taking a card off Home keeps it in My cards; deleting it takes it off every spot, after saying how many. A card sits on Home at a quarter, half, three-quarters or the full width, up to one to three rows tall (Studio cards hug their content up to their row ceiling; Code cards keep a fixed height).

[Arranging Home](discovery.md#arranging-home) covers the board itself.

## Card Studio

Make one under **Card Studio > Make**. It opens on templates drawn with your own music:

| Template        | What it shows                                     |
| --------------- | ------------------------------------------------- |
| Pick of the day | One album from your library, a new one each day   |
| Crate dig       | The album you have played least lately            |
| Gap hunter      | One artist's albums, with the ones you're missing |
| Lossless ticket | How much of your library is lossless              |
| On repeat       | Your top albums this month, numbered              |
| House notice    | A note for everyone (admins, on the house layout) |
| Blank           | One empty band to build on                        |

Pick one, then change it. The card sits large on a cutting mat at its real size on Home. Pick its width (or Phone), rows and theme above the mat. Beside it sits the right-hand rail with two tabs:

- **Inspector**: the wide **Add block** button at the top, followed by the card's full top-to-bottom hierarchy (bands, columns and blocks). Click any block row to expand its settings in place, or drag rows to reorder them.
- **Card**: the title, the stock, bands and columns, the sources and **Open as code**.

The status line under the sheet says what each change did. Nothing is saved until **Add to Home** (or **Save card** for a card you are editing).

### Bands and columns

A card is up to four **bands**, stacked top to bottom. A band is one, two or three **columns**: one column, two even, wide then narrow, narrow then wide, or three even. A column is a stack of blocks. There is no free placement, so a card looks right at every width.

- Three columns stack into one below three-quarter width; two stack at a quarter.
- **Show at** on a block (1/4, 1/2, 3/4, Full, Phone, all on at first) leaves it out at the sizes you turn off.
- A card never grows past its row ceiling. On Home, Studio cards hug their visible content vertically and collapse empty bands or columns; blocks that exceed the row ceiling drop whole from the end of each column, and the proof says how many ("2 blocks hidden at 1/4").

Click a block on the card (or in the **Hierarchy** list on the right) to expand its settings in place, or click and drag it anywhere on the card: between blocks, across columns, onto a band's left or right edge to place blocks side by side, or onto the drop strip below to start a new band. You can also drag rows directly inside the right-hand **Hierarchy** list to reorder them across bands and columns. Press Escape mid-drag to cancel. Band column layouts, the wide **Add block** button, and each expanded block's Move up, Move down, Duplicate and Delete actions all sit in the right-hand **Inspector** rail. With the keyboard, Space picks a block up on the card, the arrow keys move it (up and down in reading order, left and right to the next column), Enter drops it and Escape puts it back. On a phone the blocks are a list of slips under the proof, with **Add block** and **Card settings**.

### The blocks

| Block       | Draws                                                                                          | At a quarter      |
| ----------- | ---------------------------------------------------------------------------------------------- | ----------------- |
| Kicker      | A small mono label: its own words, a field of its source, or the source's name                 | The same          |
| Headline    | Anton capitals that wrap and never cut a word: its own words or a field                        | A size smaller    |
| Note        | Up to 140 characters as plain text, an ink or acid tape, or a callout                          | The same          |
| Figure      | One count on a barcode ticket, with its word                                                   | The figure alone  |
| Meter       | A real share as a bar (lossless songs), or an artist's albums with the gap                     | The sentence only |
| Tags        | Format (acid when lossless), genre, year, In library                                           | The first two     |
| Cover       | The album cover, small, medium or large, in its sleeve from 1/2 up if you ask; an artist round | No sleeve         |
| Shelf       | The source's items as a numbered list, or a strip of covers                                    | The list          |
| Now playing | The cover, the song and "TRACK 3 OF 9", or a quiet empty frame while nothing plays             | The song          |
| Gig         | The next show as a ticket: the date in Anton, the artist, venue and city                       | Date and city     |
| Buttons     | Up to two of Play, Shuffle and Open                                                            | The first         |
| Rule        | A hairline, a dotted line, or the card's one barcode                                           | The same          |
| Custom code | A sealed HTML/CSS/JS block (40-480px tall, up to 16 KB) when Code cards are enabled            | The same          |

A card has one acid button: its first Play or Shuffle. Every other button is an outline. A second barcode rule draws as a hairline. Data-bound blocks show a quiet empty state on Home by default; turn on **Hide when empty** in the Inspector to collapse a block (and its column, band or card when nothing else shows) while its source is empty.

### Custom blocks

When Code cards are enabled for you, **Add block > Pieces > Custom code** adds up to three sealed HTML/CSS/JS blocks (at most 16 KB each, 40-480px tall, 112px by default) inside any Studio card. Double-click the block on the card or click **Edit code** in the Inspector to open the mini Code Studio for that block:

- **Code**: HTML/CSS/JS editor with a 16 KB readout, **Copy skill**, **Replace from paste** (auto-importing any `dn-block` or `dn-card` capability JSON and stripping its `<script>` tag), **Run** (Cmd+Enter or Ctrl+Enter) and the SDK cheat sheet.
- **Access**: checkboxes for the reads, click-gated actions, storage, plugin routes and named feeds that block may call, plus a one-click **Use card sources** button.
- **Console**: logs, errors and bridge refusals for that block, with **Copy errors for agent**.

Custom blocks run in the same opaque-origin sealed frame and `window.dn` bridge as Code cards. A Studio card that holds a Custom block follows the same **Code cards** policy, counts toward the 4-code-card limit per board, respects `?nocustomcards=1`, and shows a Trust Receipt during import. Pure Studio cards with no Custom blocks run no code and are unaffected.

### Sources: one sentence

A card reads up to three **sources**, A, B and C. Blocks pick fields from them, so a card about one album binds once and its cover, headline, tags and buttons fill themselves. Each source is one sentence of chips:

> **A** Show [1] [albums from my library] · genre [Jazz] · rated [5 stars] · order [shuffled] · changes [each day]

Every chip offers only what your library holds. A source can be:

- albums, songs or artists from your library, with genre, decade, format, rating, favourites and order
- one artist's albums, or the albums missing from one artist
- your library's numbers
- what you played lately, or your top albums this month
- your next Discover pick
- your requests
- gigs from artists you follow
- what's playing
- a smart playlist (on your own Home only)

A shuffled source that **changes each day** or **each week** shows the same albums all that day or week, the same for every visit; **each visit** draws again on every page load. On the house layout each person sees their own music. Sources read only what DroppedNeedle already keeps: they never ask MusicBrainz, ListenBrainz or any other outside service.

A card whose sources hold nothing yet says so in one line made from its sentence ("No 5-star jazz yet"). While a source is reading, its blocks hold a quiet shape of their size, so Home never jumps.

### Stock

How the card sits on Home: **Plain** (unboxed, like the built-in widgets), **Bordered**, **Paper** or **Torn**. Paper and Torn are offered at a quarter, half and three-quarters only.

### Export and import

**Export** saves a Studio card as a `.dncard.json` file:

```json
{
  "format": "droppedneedle.card",
  "version": 1,
  "title": "Gap hunter",
  "description": "",
  "stock": "plain",
  "default_width": "half",
  "default_rows": 2,
  "definition": { "version": 1, "sources": [], "bands": [] }
}
```

The file leaves out which artist or list a source read on your server, but keeps its name. **Import a card** shows the card drawn with your own music before it joins My cards, and picks the artist or smart playlist with exactly that name; for any it can't find, you pick one ("was: Radiohead").

### Open as code

**Card > Open as code** makes a Code card copy of a Studio card, for when you want more than blocks: the bands and fixed words become markup, each source a `dn.read` call, each block a few lines that fill it in. The Studio card stays as it is; a new one is saved to My cards first. It is offered while you may make Code cards.

## Code cards

A Code card is one `.dncard.html` file, at most 64 KB, that draws on Home inside a sealed frame. It has no network of its own and no access to your session: it reads your music and plays it only through the calls it declares, and its actions run only when you click in it.

### Making one

Under **Code card > Make**, start one of two ways:

- **With an agent**: **Copy agent skill** copies how cards work here, with the plugin routes and feeds you may use (names only, never addresses or anything personal). Paste it into your coding agent, say what you want, and paste its reply back: Ctrl+V anywhere in the sheet, or drop the file. The fences and chat around the HTML are left out by themselves.
- **Write by hand**: pick a starter (Blank shell, Now playing or Random album) and press **Start coding**.

The card runs on the proof beside three tabs:

- **Code**: the editor. **Run** with Cmd+Enter or Ctrl+Enter.
- **Trust**: the receipt of what the card reads and does, marked where this server or viewer can't give it something, and what it can never do. **Copy for agent** copies the skill, the code, its errors and its size for your agent.
- **Console**: what the card logged and every call it was refused, with **Copy errors for agent**.

### The file

One file, in this order: the manifest, a `<style>` block, the markup, and one `<script type="module">`.

```html
<script type="application/json" id="dn-card">
  {
    "api": 1,
    "name": "Random album",
    "sizes": ["half", "three_quarter", "full"],
    "rows": [1, 2],
    "reads": ["library.albums"],
    "does": ["play", "open"]
  }
</script>
<style>
  .pick {
    display: grid;
    gap: 0.5rem;
    height: 100%;
  }
</style>
<div class="pick" id="pick"></div>
<script type="module">
  const { items } = await dn.read("library.albums", {
    sort: "random",
    limit: 1,
  });
  document.getElementById("pick").textContent =
    items[0]?.title ?? "No albums yet.";
</script>
```

The manifest's fields:

| Field                           | What it holds                                                                                                                                                      |
| ------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `api`                           | `1` (required)                                                                                                                                                     |
| `name`                          | 1-60 characters (required)                                                                                                                                         |
| `description`                   | Up to 200 characters                                                                                                                                               |
| `sizes`                         | Any of `quarter`, `half`, `three_quarter`, `full`; default `["half", "three_quarter", "full"]`. No `full` with paper stock                                         |
| `default_width`, `default_rows` | Where it lands; default the first of `sizes` and `rows`                                                                                                            |
| `rows`                          | Any of `1`, `2`, `3`; default `[1]`                                                                                                                                |
| `stock`                         | `plain` (default), `bordered` or `paper`                                                                                                                           |
| `reads`                         | Up to 8 read ids (below)                                                                                                                                           |
| `does`                          | Up to 6 of `play`, `queue`, `control`, `open`, `favorite`, `rate`                                                                                                  |
| `storage`                       | `true` to keep notes with `dn.storage`                                                                                                                             |
| `plugins`                       | Up to 8 of `{ "plugin": "name", "method": "GET" \| "POST" \| "DELETE", "path": "a/b" }`                                                                            |
| `feeds`                         | Up to 4 named feed slugs                                                                                                                                           |
| `settings`                      | Up to 6 of `{ "id", "type", "label", "default" }`: `artist`, `genre`, `playlist`, `text`, `number`, `switch` or `choice`. Each spot of the card has its own values |

Declare a word, then call the function of the same name. Anything not declared is refused.

### `window.dn`

| Call                                                                                             | What it does                                                                                                                                                                                                       |
| ------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `dn.read(id, params)`                                                                            | A promise of the read's JSON. Needs the id in `reads`                                                                                                                                                              |
| `dn.feed(slug)`                                                                                  | An admin's named read-only feed. Needs the slug in `feeds`                                                                                                                                                         |
| `dn.plugin.get(plugin, path, query)`, `.post(plugin, path, body)`, `.delete(plugin, path, body)` | An allowed plugin route. Needs it in `plugins`; writes run only inside a click                                                                                                                                     |
| `dn.player.state`                                                                                | `{ playing, state, track, progress, duration, queue_length, queue_index, djMode }`. `track` also carries safe audio specs (`codec`, `bitDepth`, `sampleRate`, `channels`, `drScore`, `lufs`, `signalPathTier`). Needs `player.now` in `reads` |
| `dn.player.play(ref, { shuffle })`, `.queue(ref, { next })`                                      | Plays or queues an album, track, playlist or smart playlist. Needs `play` or `queue`                                                                                                                               |
| `dn.player.toggle()`, `.next()`, `.previous()`, `.seek(seconds)`                                 | Controls playback. Needs `control`                                                                                                                                                                                 |
| `dn.open(path)`                                                                                  | Opens an in-app page: `/library`, `/album`, `/artist`, `/playlists`, `/discover`, `/following`, `/requests`, `/downloads`, `/your-year`, `/genre`, `/popular`, `/trending`, `/your-top` or `/search`. Needs `open` |
| `dn.favorite(ref, on)`, `dn.rate(ref, stars)`                                                    | Hearts or rates an album, artist or track (`stars` 0-5). Needs `favorite` or `rate`                                                                                                                                |
| `dn.storage.get(key)`, `.set(key, value)`, `.delete(key)`, `.list()`, `.clear()`                 | Notes kept for each person and card: 32 keys, 16 KB a value, 64 KB in all. Needs `storage`                                                                                                                         |
| `dn.cover(ref, { size })`                                                                        | A `blob:` URL for a cover at 250 or 500 pixels, or null when there is none                                                                                                                                         |
| `dn.size`                                                                                        | `{ width, rows, look, w, h, phone }`: the card's box in pixels and its look (narrow, medium, wide or full)                                                                                                         |
| `dn.theme`                                                                                       | `{ name, surface, reduced_motion }`                                                                                                                                                                                |
| `dn.settings`                                                                                    | This spot's setting values                                                                                                                                                                                         |
| `dn.spot`                                                                                        | This spot's id                                                                                                                                                                                                     |
| `dn.visible`                                                                                     | Whether the card is on screen                                                                                                                                                                                      |
| `dn.on(event, fn)`                                                                               | `size`, `theme`, `visibility` or `player`; returns a function that stops listening                                                                                                                                 |
| `dn.log(...args)`                                                                                | A line in the Console                                                                                                                                                                                              |

A `ref` is `{ kind, id }` with an id from a read; a track to play or queue also carries its `album_id`. A refused call rejects with `{ code, message }`, where `code` is `undeclared`, `unavailable`, `needs_click`, `rate_limited`, `too_big` or `failed`.

### Reads

Every read answers from what DroppedNeedle already keeps; none asks MusicBrainz or ListenBrainz.

| Read                     | What it holds                                                            | Takes                                                                                                                                                                                                                                |
| ------------------------ | ------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `library.stats`          | Library totals: albums, artists, songs, lossless songs, size, your plays |                                                                                                                                                                                                                                      |
| `library.albums`         | Library albums                                                           | `limit`, `offset`, `sort` (`name`, `date_added`, `year`, `artist`, `random`, `rediscover`), `order`, `seed`, `q`, `artist_id`, `genre`, `decade`, `year_from`, `year_to`, `lossless`, `format`, `rating`, `rating_mode`, `favorites` |
| `library.artists`        | Library artists                                                          | `limit`, `offset`, `sort` (`name`, `album_count`, `appearance_count`, `my_plays`, `date_added`), `order`, `q`, `favorites`, `include_play_stats`                                                                                     |
| `library.tracks`         | Library songs                                                            | `limit`, `offset`, `sort` (`title`, `date_added`, `artist`, `album`, `random`), `order`, `seed`, `q`, `album_id`, `artist_id`, `genre`, `formats`, `lossless`, `favorites`, `include_play_stats`                                     |
| `library.genres`         | Genres with their counts                                                 |                                                                                                                                                                                                                                      |
| `library.decades`        | Decades with their counts                                                |                                                                                                                                                                                                                                      |
| `library.formats`        | Formats with their counts                                                |                                                                                                                                                                                                                                      |
| `library.album_tracks`   | One album's songs                                                        | `album_id`, `limit`, `offset`                                                                                                                                                                                                        |
| `library.artist`         | One artist                                                               | `artist_id`                                                                                                                                                                                                                          |
| `library.artist_albums`  | One artist's albums in the library                                       | `artist_id`, `limit`                                                                                                                                                                                                                 |
| `library.artist_gap`     | One artist's albums the library lacks                                    | `artist_id`, `limit`                                                                                                                                                                                                                 |
| `playlists.list`         | Your playlists                                                           | `limit`                                                                                                                                                                                                                              |
| `playlists.tracks`       | One playlist's songs                                                     | `playlist_id`, `limit`                                                                                                                                                                                                               |
| `smart_playlists.list`   | Your smart playlists (not on house cards)                                | `limit`                                                                                                                                                                                                                              |
| `smart_playlists.tracks` | One smart playlist's songs (not on house cards)                          | `playlist_id`, `limit`                                                                                                                                                                                                               |
| `listening.recent`       | What you played lately                                                   | `limit`                                                                                                                                                                                                                              |
| `listening.top_albums`   | Your top albums this month                                               | `limit`                                                                                                                                                                                                                              |
| `listening.year`         | Your year in review                                                      | `year`                                                                                                                                                                                                                               |
| `discover.pick`          | Your next Discover pick                                                  |                                                                                                                                                                                                                                      |
| `discover.week`          | Your weekly set                                                          |                                                                                                                                                                                                                                      |
| `discover.later`         | Your Later pile                                                          | `limit`                                                                                                                                                                                                                              |
| `following.concerts`     | Gigs from artists you follow                                             | `limit`                                                                                                                                                                                                                              |
| `following.releases`     | New releases from artists you follow                                     | `limit`, `days`, `include_owned`                                                                                                                                                                                                     |
| `requests.mine`          | Your requests                                                            | `limit`                                                                                                                                                                                                                              |
| `player.now`             | What's playing (including audio specs and active Queue DJ mode)          |                                                                                                                                                                                                                                      |
| `sound.clock`            | Your private listening clock summary (not on house cards)                |                                                                                                                                                                                                                                      |
| `sound.tags`             | Curated sound tag counts across the library                              | `view` (`mine`, `server`), `selected`                                                                                                                                                                                                |
| `admin.downloads`        | The download queue (admins)                                              | `limit`, `status`                                                                                                                                                                                                                    |
| `admin.health`           | Server health and problems (admins)                                      |                                                                                                                                                                                                                                      |
| `admin.audio_health`     | Audio health verification counts (admins)                                |                                                                                                                                                                                                                                      |

Lists answer at most 24 items. `seed` with `sort: "random"` reads the same shuffle again.

### Card CSS

The frame sets the page's fonts and live theme colours, so a card matches Dark, Light and Midnight without a colour of its own. These classes are a stable contract:

| Class           | Draws                        |
| --------------- | ---------------------------- |
| `.dn-kicker`    | A small mono label           |
| `.dn-title`     | An Anton headline            |
| `.dn-figure`    | A big tabular number         |
| `.dn-cover`     | A square cover image         |
| `.dn-chip`      | A small status pill          |
| `.dn-btn`       | An outline button            |
| `.dn-btn--play` | The card's one acid button   |
| `.dn-sr-only`   | Text for screen readers only |

Colours come only from the theme's variables: `--color-base-100`, `--color-base-200`, `--color-base-300`, `--color-base-content` and the other `--color-*` tokens, and `--dn-muted`, `--dn-title`, `--dn-action`, `--dn-action-content`, `--dn-line`, `--dn-edge`, `--dn-focus` and the other `--dn-*` tokens. Fonts are `--font-display` (Anton, uppercase, big titles only), `--font-sans` and `--font-mono`. A card on paper stock has `data-surface="paper"` on its `<html>`, and the base colours read as paper there. `data-reduced-motion="true"` on `<html>` (and `dn.theme.reduced_motion`) means no movement.

### What a card can't do

The frame has its own opaque origin and a content-security policy with nothing to connect to:

- No `fetch`, `XMLHttpRequest`, `WebSocket`, `localStorage`, `sessionStorage` or cookies.
- No `window.parent` or `window.top`, no `alert`, `confirm` or `prompt`, no navigation of its own.
- No outside scripts, styles, fonts or images: covers come from `dn.cover`.
- It can't request or download music, touch library files, change settings or sign anyone in.

Calls are limited per card: 30 a minute in bursts of up to 10 and at most 4 at once, covers at 60 a minute, actions at 2 a second, 64 KB a request and 512 KB an answer. A board holds at most four Code cards. A card that doesn't start within 5 seconds, navigates or keeps crashing is stopped with a note and a way to start it again.

If a card breaks Home, open it with `?nocustomcards=1` (for example `https://music.example.com/?nocustomcards=1`): every Code card and Custom block waits for **Start them**, so you can take the bad one off. Pure Studio cards run no code and are not paused.

## For admins

Everything here is under **Settings > Home and look > Code cards**.

- **Code cards**: **Off** (none runs, house ones included), **Admins only** (the default: admins make them, and everyone sees the ones on the house layout) or **Everyone**. The section counts the cards placed and where, and says what a narrower choice would stop before you save it. Studio cards are not affected.
- **Plugin routes for cards**: each route an enabled plugin offers to cards, with a switch. A plugin opts a route in with `cards = true` and an optional `description` in its `plugin.toml` (see [Plugins](../PLUGINS.md)). A card calls an allowed route with `dn.plugin`; one that sends something runs only on a click.
- **Named read-only feeds**: a fixed address that cards read by its name with `dn.feed`. JSON, or RSS and Atom read into JSON on the server. Each has a cache time (1 minute to a day), an optional secret header (kept encrypted, never shown again), a note for card makers that goes into the agent skill, **Allow LAN address** for a service on your own network, and **Allow non-admins** for members' cards and the house cards they see. **Test feed** reads it once and shows the fields that came back. A feed must answer within 5 seconds and 256 KB. A feed with a secret header or a LAN address never follows a redirect to another host; any other follows one only to a public address. No feed reaches a cloud metadata address. When a feed doesn't answer, `dn.feed` fails and the API answers 502 `CARD_FEED_UNAVAILABLE`.

The agent skill names the routes and feeds the person copying it may use, never their addresses. A card's receipt marks a route or feed it declares but can't use here, and while arranging its tape says so ("1 feed off"); the rest of the card keeps working. Feeds and allowed routes are kept while code cards are off.
