# Library Management

Library Management writes MusicBrainz Picard-style tags, artwork and lyrics, and names and files your music safely against interrupted writes with one-click Undo. It lives on the **Library Management** page (admins), organized into three tabs: **Organize**, **Rules** and **Activity**. A status line under the page title counts albums scanned, matched and up to date, with a link to [Check albums](library.md) while some wait to be identified; **Scan library** at the top right scans for changes, and **Full rescan** is in the **Tools** menu. Automatic management stays off until an admin turns it on for a library folder. How albums are scanned, matched and checked (including **Duplicates** on Check albums) is in [Your library](library.md).

## Contents

- [Organize, previews and selective apply](#organize-previews-and-selective-apply)
- [Rules, presets and the live receipt](#rules-presets-and-the-live-receipt)
- [Naming, path rules and tagging scripts](#naming-path-rules-and-tagging-scripts)
- [Tags, credits and artist names](#tags-credits-and-artist-names)
- [Artwork](#artwork)
- [Lyrics](#lyrics)
- [Scrubbing and tag repair](#scrubbing-and-tag-repair)
- [The tag editor](#the-tag-editor)
- [Activity, Undo and restore](#activity-undo-and-restore)
- [Editions and the edition sheet](#editions-and-the-edition-sheet)
- [Automatic management and the 5-album sample check](#automatic-management-and-the-5-album-sample-check)
- [Hand edits, takeover and "left unmanaged"](#hand-edits-takeover-and-left-unmanaged)
- [Retag joins](#retag-joins)
- [Safe placement and the recycle bin](#safe-placement-and-the-recycle-bin)

## Organize, previews and selective apply

The **Organize** tab opens directly on your library's live status. A band at the top sums up the saved setup: **Automatic** says whether automatic organizing is on and after what (or for how many folders), and **Rules** names the rule set each folder uses or which folders are left alone. Each half links to that part of the **Rules** tab. Under it are how many albums are up to date, how many clean albums are ready to organize, and how many need your call; the last one jumps to the albums that need you.

The line under the card says what the next run covers, such as "This run: Whole library · each folder's rules". Use **Change** to narrow it to one library folder, run every folder under one rule set instead of **Each folder's rules**, or include albums already organized under the current rules. A run covers only folders DroppedNeedle organizes: folders left alone are marked in the folder list and can't be picked, and while every folder is left alone the run buttons wait until you turn one on in **Rules**.

From live status you have three ways to run:

- **Try it on 5 albums**: organizes 5 ready albums straight away under the same safety gates as automatic management so you can check the results in your player first, with one-click **Undo** right on the banner before organizing the rest.
- **Review changes first**: builds a local, cache-only preview with nothing written yet and opens the album-grouped review workspace.
- **Organize N albums**: organizes all ready albums in the chosen scope behind a one-click paper confirmation (no typed `CONFIRM`), leaving albums that need your call untouched. The confirmation names the rule set it uses, or says each folder uses its own saved one, only the kinds of change those rule sets have switched on (moves, renames, tags, cover art), and the last day the run can be undone.

The review workspace groups albums into **Ready**, **Needs a check** and **No changes**, and opens on the first of them that holds albums. **Close review** in the bar above it closes the preview. It paginates strictly by album so an album's tracks are never split across pages. Under **Ready**, riskier edits (**Worth a look**: artist folder moves, cover replacements, wide tag edits) expand first while routine filename and tag tidy-ups stay collapsed under **Routine**. You can uncheck individual albums (selective apply), expand an album to inspect its tracks, click any track to inspect field-by-field diffs in the side drawer, and apply the selected albums in one click. A warning is counted once per album however many of its files carry it, and a warning every listed album shares is said once above the list. The apply confirmation gives the album and file counts and only the kinds of change the plan holds and its rule set has switched on.

Under **Needs a check**, you can resolve an album inline without leaving the preview: pick an edition in the Edition sheet, organize an unmatched album from its existing file tags, or hand back an externally edited album. Resolving an album re-plans only that album in place and moves it straight into **Ready**.

An album is always changed as a whole: cover art, cue sheets, rip logs and lyrics files matching the rule set's sidecar patterns (including `*.lrc`, `*.ttml`, `*.m3u` and `*.m3u8`) move with it, multi-disc external `cover.jpg` is placed at the album root rather than inside a disc subfolder, intra-album track swaps and shifts resolve safely without false path collisions, and case-only renames work too. A file that moves is copied and verified before the old file is unlinked, empty folders left behind are removed, and written files keep their permission bits. If any files fail during a run, **Re-plan failed** builds a fresh retry preview for just the failed albums.

A preview of more than one album leaves out albums DroppedNeedle already organized under the same rule set, naming scripts and tagging scripts whose edition, track matches, kept overrides and files have not changed since. Turn on **Include already organized** in the scope popover to re-check them too. A preview expires after its retention window (24 hours by default); a day later its item rows are cleared while the run summary stays in **Activity**.

To organize a single album without leaving its page, admins can open **Organize this album...** from the album's `...` menu (or **Organize files & folders...** from the edition sheet). Turning **Local library** off under Settings > Library pauses all file writes, previews and automatic management until it is turned back on.

## Rules, presets and the live receipt

The **Rules** tab has three parts: **Folders and automatic organizing** at the top, **What gets changed** with a **live preview receipt** beside the controls (or in a sheet on narrow screens) that shows what your draft rules would change on a real album from your library before you save anything, and **Upkeep** at the bottom. Remote lookups that are skipped during live previews show as "Fetched when organizing". Flipping a switch briefly highlights the receipt row it changes, and pointing at a group of switches outlines its part of the receipt.

Four built-in presets sit above the granular controls:

- **Names and folders**: renames and moves audio files and sidecars while leaving embedded tags, genres and artwork untouched.
- **Names, folders and missing tags** (default on fresh installs): organizes folders and filenames and fills missing tags, genres and artwork without overwriting existing values.
- **Tag files only**: writes canonical MusicBrainz tags, genres and embedded cover art in place without renaming or moving files.
- **Everything**: writes full tags, MusicBrainz and ListenBrainz genres, embedded and external edition covers, lyrics, ReplayGain and folder organization.

Existing saved profiles from earlier installs stay untouched. Flipping any of the granular switches under **Where files live**, **What is inside files** or **Artwork** customizes the active rule set with a live diff count and a **Reset** action. **Rename files** formats track filenames with the naming script, **Move into folders** files albums into folders inside their library folder, **Write tags** writes MusicBrainz tags into the files, **Genres** writes genre tags from MusicBrainz or ListenBrainz, **Lyrics & ReplayGain** adds lyrics and volume leveling tags, and **Embed cover art** writes the front cover into each file. Use **Customize naming**, **Customize tags** and **Customize artwork** to open the **Customize rules** sheet for scripts, conditional path rules, per-field modes, genre lists, lyrics, ReplayGain and artwork formats. **Done** carries the sheet's edits back to the Rules tab; **Save rules** there keeps them.

Two switches decide which edge-case albums are organized:

- **Also organize best-guess matches** (under **Which albums**, beside the rule set; moved here from Settings > Editions): includes albums whose match is still an unconfirmed best guess instead of holding them in **Organize** for your call. It applies to every rule set, to runs you start from **Organize** and to automatic ones.
- **Also organize unmatched albums from local tags** (inside **Automatic organizing**, once for each rule set the automatic folders use): lets automatic management move and rename albums with no MusicBrainz match using their existing file tags only. It only changes automatic runs: an **Organize** run you start, and the Tag Editor, already work on unmatched albums from their tags without minting fake MusicBrainz IDs.

New downloads and import-folder drops land using the **Import naming script** and four independent import switches (**Write tags on import**, **Embed cover art on import**, **Save cover image beside tracks**, **Move sidecar files on import**) under **Settings > Library**, kept separate from **Local metadata** so turning off import tag writes never disables MusicBrainz identification. When automatic Library Management is also enabled on the destination folder, imports coordinate with it so files are written once instead of twice.

A rule set's field table has one row per tag, and each row says where its value comes from. From the album's edition: title, album, artist, artists, artist sort, album artist, album artists, album artist sort, track and disc numbers and totals, disc subtitle, date, original date, release status, country and type, compilation (set for Various Artists releases), ASIN, media, label, catalog number, barcode, ISRC, and the MusicBrainz recording, release track, release, release group, artist and album artist IDs. From the recording's and its works' credits (see [Credits and works](#credits-and-works)): work, MusicBrainz work ID, composer, lyricist, conductor, performer, arranger, remixer and producer, and engineer, mixer, DJ-mixer, writer and director.

MusicBrainz has no value for title sort, album sort, comment, copyright, encoded by, or the movement name, number and count, and DroppedNeedle never makes one up: the file keeps its value, "Replace" with "clear" removes it, and a tagging script or the tag editor can set it.

The two AcoustID fields come from the file's audio. The fingerprint is the Chromaprint print of its first two minutes, the same one identification uses, kept so a file is decoded once while it stays the same. The AcoustID ID is looked up with your AcoustID key and written only when AcoustID links that print to the file's own MusicBrainz recording. Without a key, or with one AcoustID refuses, the file keeps its AcoustID ID and the preview says so, and an album managed automatically goes ahead without IDs. While AcoustID can't be reached, asks for a pause or answers with another error, or the library settings can't be read, the file also keeps its ID and the preview says why; an album managed automatically waits for AcoustID and is looked at again by itself, and its prints are kept so the audio is not decoded again. An answer is reused for ten minutes, so the automatic check and the run that follows it ask once. A file shorter than a second gets a fingerprint but no ID. Prints count toward a run's half hour of audio analysis. Neither field is ever cleared, and merge is not offered.

The genre row mirrors the Genres switch and mode. Merge is offered for multi-valued fields. MP4 files have no place for performer or arranger: when a rule set or tagging script would set one there, the preview says so and the file keeps what it has.

Rule sets can be created, duplicated, renamed, deleted (custom rule sets), exported and imported from the `...` menu on **Rules**. Export produces a `.dnprofile` file and a copyable `DNLP2:` text code carrying the rule set and its scripts. Import previews what the rule set will do before saving it as an inactive custom rule set.

## Naming, path rules and tagging scripts

One script language names files, evaluates conditional path rules and edits tags. It is used in the import naming script (Settings > Library) and in a rule set's naming scripts, conditional path rules and tagging scripts (Library Management > Rules > Customize naming / Customize tags).

### While you write

Under every script box:

- **The example** shows what the script does to a sample track, a moment after you stop typing. For a naming script it is the path the file gets, for a tagging script the tags that change (tags the script leaves alone are not listed). The part your last change altered is highlighted for a second.
- **One disc, Two discs, Name shared** switch the sample: Radiohead's _OK Computer_ (one disc), The Smashing Pumpkins' _Mellon Collie and the Infinite Sadness_ (two discs, with the edition note "remastered") and Alice Cooper's _Killer_ (an artist name MusicBrainz tells apart with "1964-1975 American rock band"). Switch between them to see a conditional piece appear and disappear.
- **Blocks** put a value or a ready-made piece at the cursor, and select what they put there. Each shows its value for the sample, or "empty here". A tagging script also has line blocks: Set a tag, Add to a tag, Remove a tag and Only when. Set a tag and Add to a tag leave the cursor in the quotes, ready for the value. Undo takes the last block or fix back.
- **Mistakes** show as you type, with the line and column. A misspelt value name offers the nearest real one, such as `title` for `titel`, with a button that puts it in. The last good example stays, dimmed, until the script works again.
- **An empty folder name** for one of the samples shows as a warning with the empty part marked: an import with that path would stop (see [Import naming script](downloads.md#import-naming-script)), and Library Management would leave that file where it is.

The example uses the default path settings. A profile's own path settings, and real collisions, show in a preview.

### Naming scripts

A naming script is one line. Text outside braces is kept as written, and `/` starts a new folder. Inside braces:

- `{name}` is a value, such as `{albumartist}` or `{title}`.
- `{track:02d}` writes a number at least two digits wide, padded with zeros (`02`). `{track:3}` pads with spaces. This works on `track`, `disc`, `track_number`, `disc_number`, `total_tracks`, `total_discs` and `medium_number`.
- Anything else is an expression: a function call such as `{default(album_artist_sort, albumartist)}`, text in quotes (`"text"` or `'text'`, with `\n`, `\t`, `\\`, `\"` and `\u00e9` escapes), a whole number, or a list such as `[artist, title]`. An expression can't hold a `}`.

The script must give a relative path: it can't start with `/` or have a `.` or `..` part. Consecutive slashes produced by an empty optional folder segment collapse cleanly (`//` becomes `/`). Each value is cleaned as it goes in: a `/` or `\` inside a value becomes `_`, so only the script's own `/` make folders. With the default path settings the path is then made safe for Windows too:

- `<`, `>`, `:`, `"`, `|`, `?`, `*` and control characters become `_`;
- spaces and dots at the start or end of a name are dropped, and a Windows device name (`CON`, `NUL`, `COM1` and so on) gets a `_` in front;
- each folder and file name is cut to 240 bytes, keeping the extension; the whole path may be 4096 bytes;
- text is put in Unicode NFC form.

A rule set's path settings can change these (transliterate non-ASCII letters, spaces to underscores, the replacement character, the length limits, the extension's case). The import naming script always uses the defaults. A name that comes out empty for an album (a value with nothing in it, with nothing else in that folder name) means the file can't be placed: an import stops with "The import naming script gave no usable path", and Library Management leaves the file where it is. Use a ready-made block that adds a piece only when there is one, such as "Edition note in brackets". The import naming script's file name must also end in `.{ext}`.

A rule set has a default single-disc naming script, an optional multi-disc naming script, and an ordered list of conditional **Path rules** (under **Customize naming**). Each path rule pairs a naming-language condition expression (such as `equals(compilation, "1")` or `contains(release_type, "soundtrack")`) with its own destination template. Path rules are checked from top to bottom before the default scripts, and the first matching rule wins.

### Values

Every tag the file will have is a value under its field name (see [Rules, presets and the live receipt](#rules-presets-and-the-live-receipt)): `title`, `album`, `artist`, `artists`, `artist_sort`, `album_artist`, `album_artists`, `album_artist_sort`, `track_number`, `total_tracks`, `disc_number`, `total_discs`, `disc_subtitle`, `date`, `original_date`, `release_status`, `release_country`, `release_type`, `compilation`, `asin`, `media`, `label`, `catalog_number`, `barcode`, `isrc`, the `musicbrainz_..._id` fields, and in Library Management also `genre` and the credit fields (`composer`, `conductor` and the rest) when the profile writes them. A tag with one value is text, a tag with several is a list, which reads as its values joined by `; `. Tag values are text: `total_discs` is `"1"`, not `1`.

Naming scripts can also read these. Tagging scripts read `year`, `artist_display`, `album_artist_display`, `genres` and `primary_genre` too.

| Value | What it holds | On the one-disc sample |
| --- | --- | --- |
| `albumartist` | The album artist credit, or the track artist when there is none | Radiohead |
| `artist`, `artist_display` | The track artist credit, such as "Kanye West & Jay-Z" | Radiohead |
| `album_artist`, `album_artist_display` | The album artist credit | Radiohead |
| `artists` | Each track artist's name, as a list | Radiohead |
| `album_artists` | Each album artist's name, as a list | Radiohead |
| `primary_album_artist` | The first artist credited on the album's MusicBrainz release, named under the profile's artist naming when it writes artist names, else as credited; the album artist credit when the release credits none | Radiohead |
| `artist_sorts`, `album_artist_sorts` | The artist sort and album artist sort tags, as lists | Radiohead |
| `albumartist_disambiguation` | MusicBrainz's comment telling the first album artist apart from others of the name | (empty; "1964-1975 American rock band" on Name shared) |
| `artist_disambiguation` | The same for the first track artist | (empty) |
| `initial` | The album artist's first letter, past a leading "The", in capitals; `#` when it isn't a letter | R |
| `year` | The first four characters of `date` (the edition's release date) | 1997 |
| `album_disambiguation` | MusicBrainz's note telling the edition apart ("deluxe edition") | (empty; "remastered" on Two discs) |
| `release_type` | The release group's primary type then its secondary types, in lower case: `album`, `single`, `ep`, `broadcast`, `other`, with `compilation`, `live`, `soundtrack`, `remix` and the like after it | album |
| `track`, `disc` | The track and disc number, as numbers | 2, 1 |
| `medium_number` | The disc number, as a number | 1 |
| `medium`, `medium_format` | The disc's format | CD |
| `musicbrainz_id` | The release group's MusicBrainz ID | b1392450-... |
| `artist_mbid` | The first track artist's MusicBrainz ID | a74b1b7f-... |
| `genre`, `primary_genre` | The first genre tag | (empty on imports) |
| `genres` | Every genre tag, as a list | (empty on imports) |
| `ext`, `extension` | The file's extension, without the dot | flac |
| `codec` | The file's format, such as `flac` or `mp3` | flac |
| `quality` | `lossless` for a lossless file, else the bit rate, such as `320kbps` | lossless |
| `bitrate` | Kilobits a second | 1000 |
| `sample_rate`, `bit_depth` | Hertz and bits, empty when unknown | 44100, 16 |

`albumartist_disambiguation` and `artist_disambiguation` come from the release MusicBrainz sent. For an album identified before they were kept, a profile whose naming script reads either one looks up the album's artists on MusicBrainz when it plans the album (once a week at most, the same lookup a profile writing MusicBrainz artist names makes), so its preview and automatic runs see them. Imports of new downloads have them from the start. While MusicBrainz can't be asked, those albums wait rather than being named without them.

### Functions

Each function has the names in its row; they work the same. A value counts as empty when it is missing, empty text or an empty list. In a test, empty, `0` and `false` count as no.

| Function | What it gives | Example |
| --- | --- | --- |
| `default(a, b, ...)`, `fallback` | The first one that isn't empty | `default(original_date, date)` |
| `conditional(test, then, else)`, `if` | `then` when `test` is yes, else `else` | `conditional(is_empty(year), "", year)` |
| `is_empty(x)`, `empty` | Whether `x` is empty | `is_empty(album_disambiguation)` |
| `equals(a, b)`, `eq` | Whether `a` and `b` are the same. Text and numbers differ: `equals(total_discs, "1")`, but `equals(disc, 1)` | `equals(total_discs, "1")` |
| `contains(x, part)` | Whether text holds `part`, or a list holds the value `part` | `contains(release_type, "live")` |
| `not(x)` | The opposite of `x` | `not(is_empty(label))` |
| `all(a, b, ...)`, `and` | Whether every one is yes | `and(compilation, is_empty(disc_subtitle))` |
| `any(a, b, ...)`, `or` | Whether one is yes | `or(contains(release_type, "live"), contains(album, "Live"))` |
| `concat(a, b, ...)` | The values joined with nothing between | `concat(" (", year, ")")` |
| `join(list, separator)` | A list's values joined by `separator`, `; ` when it is left out | `join(artists, ", ")` |
| `first(list)` | A list's first value | `first(release_type)` |
| `slice(x, start, end)` | Characters (or list values) from `start` up to `end`; counted from 0, a negative number counts from the end, `end` can be left out | `slice(date, 0, 4)` |
| `pad(x, width, fill)` | `x` with `fill` (one character, `0` when left out) in front up to `width` | `pad(disc, 2)` |
| `replace(x, from, to)` | `x` with every `from` changed to `to` | `replace(album, ":", " -")` |
| `lower(x)`, `upper(x)` | In lower or upper case | `upper(release_type)` |
| `title(x)` | Each word with a capital first letter and the rest in lower case, keeping contractions like `"Don't"` natural | `title("don't stop")` gives `"Don't Stop"` |
| `sortname(x)`, `sort_name` | A leading "The", "A" or "An" moved to the end | `sortname("The Cure")` gives "Cure, The" |
| `ascii_fold(x)`, `asciifold` | Transliterates accents, Latin ligatures and non-Latin scripts into ASCII | `ascii_fold("Björk")` gives `"Bjork"`, `ascii_fold("Straße")` gives `"Strasse"` |
| `path_safe(x, replacement)`, `pathsafe` | `<>:"/\|?*` and control characters changed to `replacement` (`_` when left out) | `path_safe(title, "-")` |

A script may be up to 32,768 characters, nest functions 20 deep, and make values of up to 8,192 characters.

### Tagging scripts

A tagging script changes the tags a profile writes, after the profile's fields and before the file is written. It has one statement a line, and the profile runs its tagging scripts in the order they are attached. Values a person saved in the tag editor or as overrides win over every script.

- `set title = title(title)` sets a tag to an expression's value (no braces; the expression is as in a naming script). A `set` whose value is empty leaves the tag as it is; use `delete` to clear a tag.
- `append genre = "Alternative Rock"` adds a value to a tag that can hold several: the artist and album artist tags and their sort names, release type, label, catalog number, ISRC, the MusicBrainz artist, album artist and work IDs, the credit fields, genre and comment.
- `delete comment` removes a tag.
- `if equals(total_discs, "1"):` starts lines that run only when the test is yes; `else:` starts the lines for no, and `end` closes it. Indenting is up to you.
- A line starting with `#` is a note, and blank lines are skipped.

A tagging script reads and writes tags by their field names. It may also use `albumartist`, `albumartists`, `track`, `disc`, `year` and `publisher`, which set and read `album_artist`, `album_artists`, `track_number`, `disc_number`, `date` and `label` (`year` reads as the date's first four characters, and `set year = ...` writes the date, so the file keeps only what the script gives, such as a four-digit year). It can't read the values only naming scripts have (`quality`, `initial` and the like).

A tagging script can read the file's other tags as `custom.NAME`: `custom.MOOD` is the file's MOOD tag (a Vorbis comment, an ID3 `TXXX` frame or an MP4 freeform item, whatever its capitals), and empty when the file has none or spells the Vorbis key two ways. It can't change them: a script that sets or deletes a `custom.` tag is refused when it is saved, and one saved before that rule leaves those lines out and says so in the run's warnings.

```
set album = concat(album, " [", upper(first(release_type)), "]")
if equals(total_discs, "1"):
    delete disc_subtitle
end
delete comment
```

### Recipes

The disc number only on albums of more than one disc, as Lidarr's single-disc and multi-disc formats do:

```
{albumartist}/{album}{conditional(is_empty(year), "", concat(" (", year, ")"))}/{conditional(equals(total_discs, "1"), "", concat(pad(disc, 2), "-"))}{track:02d} - {title}.{ext}
```

gives `Radiohead/OK Computer (1997)/02 - Paranoid Android.flac` and `The Smashing Pumpkins/Mellon Collie and the Infinite Sadness (2012)/02-02 - Bodies.flac`. To put each disc in a folder of its own, give a profile a multi-disc script such as `{albumartist}/{album}/Disc {disc}/{track:02d} - {title}.{ext}`: a `/` that an expression gives becomes `_`, so a conditional can't make a folder.

- Two artists of one name kept apart: `{albumartist}{conditional(is_empty(albumartist_disambiguation), "", concat(" (", albumartist_disambiguation, ")"))}/...` gives `Alice Cooper (1964-1975 American rock band)/...`.
- The edition in the album folder: `{album}{conditional(is_empty(album_disambiguation), "", concat(" (", album_disambiguation, ")"))}`.
- The year the album first came out, not the edition's: `{slice(default(original_date, date), 0, 4)}`.
- Release type in the folder: `{album} [{title(first(release_type))}]` gives `OK Computer [Album]`.
- Letter folders: `{initial}/{albumartist}/...` gives `R/Radiohead/...`.
- One folder per main artist: `{primary_album_artist}/...` files an album by "A Day to Remember & Someone" under `A Day to Remember/...`.
- Sort-name artist folders: `{default(album_artist_sort, albumartist)}/...` gives `Beatles, The/...`.

### Coming from Lidarr

| Lidarr | Here |
| --- | --- |
| `{Artist Name}` | `{albumartist}` |
| `{Artist NameThe}` | `{sortname(albumartist)}` |
| `{Artist CleanName}` | `{albumartist}` (characters a name can't hold become `_`); `{ascii_fold(albumartist)}` also drops accents |
| `{Artist Disambiguation}` | `{albumartist_disambiguation}` |
| `{Album Title}` | `{album}` |
| `{Album Type}` | `{title(first(release_type))}` |
| `{Album Disambiguation}` | `{album_disambiguation}` |
| `{Release Year}` | `{slice(default(original_date, date), 0, 4)}`, or `{year}` for the edition's year |
| `{Track Title}` | `{title}` |
| `{Track ArtistName}` | `{artist}` |
| `{track:00}` | `{track:02d}` |
| `{medium:00}` | `{disc:02d}` |
| `{Medium Format}` | `{medium_format}` |
| `{Quality Title}` | `{quality}` or `{codec}` |
| `{MediaInfo AudioCodec}` | `{codec}` |
| `{MediaInfo AudioBitRate}` | `{bitrate}` (kilobits a second) |
| `{MediaInfo AudioSampleRate}` | `{sample_rate}` |
| `{MediaInfo AudioBitsPerSample}` | `{bit_depth}` |

A Lidarr format such as `{Artist Name}/{Album Title} ({Release Year})/{Artist Name} - {Album Title} - {track:00} - {Track Title}` becomes:

```
{albumartist}/{album} ({slice(default(original_date, date), 0, 4)})/{albumartist} - {album} - {track:02d} - {title}.{ext}
```

## Tags, credits and artist names

### Tags and ID3 versions

A retag under Library Management writes the full set of MusicBrainz tags from the release the album was identified as, with the tag names Picard uses, so other players and taggers recognize the files. That includes each track's ISRC codes when MusicBrainz has them. WAV and AAC files are read-only and keep their tags.

A pure ID3v2.3 MP3 stays ID3v2.3 whenever every written text tag holds a single value (multiple ISRCs in `TSRC` and multiple involved-people credits in `IPLS` also stay ID3v2.3). It upgrades cleanly to ID3v2.4 whenever its existing tag already mixes in ID3v2.4 or multi-valued text frames, or whenever a write saves multiple values in a text tag such as artists, album artists, MusicBrainz artist IDs, genres, composers, labels, or other credits. The old format's year and day, original year, sort name and involved-people tags move to their ID3v2.4 places; where an old and a new tag hold different values, both stay and the new one is read. The preview of a management run warns for each upgraded file, and blocks cleanly if an unmovable `LINK` or chapter frame prevents upgrading. A few old players read only ID3v2.3. Undo and "Restore original state" put the values back; the tag stays ID3v2.4 (except when **Normalize tags** captured original raw bytes). Running **Rescan files** fixes already-slashed or semicolon-joined ID3v2.3 artist lists in the catalog without writing files whenever matching MusicBrainz artist IDs are present, and running **Organize** on those albums upgrades their tags to ID3v2.4 on disk.

### Credits and works

Composer, lyricist, conductor, performer, arranger, remixer and producer come from the MusicBrainz relationships of the track's recording and of the works it performs, under the name the artist is credited as on that recording, as Picard writes them (with "Artist credit style" set to "Canonical names", under the artist's own MusicBrainz name). A performer is written the way Picard writes it, "Glenn Gould (piano)", "Ringo Starr (lead vocals)", "Beyoncé (guest vocals)", with the instrument list ID3 players read. Work is the performed work's title (left as it is when a recording performs several, as in a medley), and MusicBrainz work ID lists every performed work. The profile's Relationships settings choose which credit types are written; a type that is off, or the whole switch, leaves the file's tag as it is, and work and work ID are written either way. The credits are fetched once per album when a profile first writes them and kept with the album's edition for a week. When MusicBrainz can't be reached, a preview writes everything else and keeps the file's credits, saying so, and an album managed automatically waits and is looked at again by itself. Credits are never cleared because they could not be fetched; "Replace" with "clear" only removes a credit MusicBrainz says the track does not have. Custom editions keep the files' credits.

"Other roles", in the Relationships settings, writes the other credits Picard writes: engineer (MusicBrainz's engineer, audio, sound and live sound credits; mastering and recording engineers are not written, as in Picard), mixer, DJ-mixer, writer and director, each in its Picard tag (`ENGINEER`, `MIXER`, `DJMIXER`, `WRITER` and `DIRECTOR` in FLAC and Ogg; the ID3 involved-people list and `TXXX:Writer` and `TXXX:DIRECTOR` in MP3; `----:ENGINEER` and the like, `----:writer` and `©dir` in M4A). It also writes the credits Picard files under the main roles: a librettist as lyricist, an orchestrator or instrument or vocal arranger as arranger, and a chorus master, concertmaster or performing orchestra as a performer, "Berliner Philharmoniker (orchestra)". Such a credit needs its main role ticked too: an orchestra is written only when Performer is also on. A DJ-mixer credited for one disc of a release is not written. The Picard and Complete presets tick "Other roles", and a profile saved with "Other roles" ticked before this version starts writing these credits at the album's next run, with the five new field rows added on replace; on any other profile, ticking it writes the five only where their field rows are on. Albums managed before have their credits fetched again once.

### Artist names

The profile's "Artist credit style" picks how the artist, artists, artist sort, album artist, album artists and album artist sort tags (and the credits) name an artist, as Picard does: as the release credits them ("Release credits", the default), or under each artist's own MusicBrainz name ("Canonical names"). With "Translate artist names" on, an artist is written under their primary alias in the first of your preferred locales MusicBrainz has one for ("en, en-GB, ja"; a locale also matches its regional variants, and a full match for a later locale beats a regional one for an earlier), with that alias's sort name. An artist with no such alias whose name is not in Latin script reads their sort name turned round ("Sakamoto, Ryuichi" becomes "Ryuichi Sakamoto"); with no preferred locale only that applies. Composers, performers and the other credits have no aliases in MusicBrainz's answer, so they are translated that way only. Various Artists is never translated. The artists' names and aliases are fetched once per album, in the same MusicBrainz request as the credits, and kept with the album's edition for a week. When MusicBrainz can't be reached, a preview keeps the file's artist tags and says so, and an album managed automatically waits and is looked at again by itself. When MusicBrainz now credits a release differently from the edition it was identified as, the artist tags are left as they are until it is identified again. The folder names follow the album artist, so a translated album artist moves the album folder, as a preview shows and Undo puts back. Profiles that already set these options start using them at the album's next run, and albums managed before have their credits fetched again once.

### Genres

With the profile's Genres section on, the genre tag is filled from the sources you list, in order: MusicBrainz (the release's, release group's and recordings' genres above the vote floor), ListenBrainz, and the genres the file already has. Provider genres are spelled the way MusicBrainz's genre list spells them, aliases ("hip-hop", "dnb") become the canonical genre, and the allow, deny and casing lists apply. "Fill missing" leaves files that already have a genre untouched (spelling, count and format included) and only fills files with none. "Merge" keeps the file's existing genres as written and appends missing normalized provider genres up to the maximum count without truncating existing genres. "Replace" overwrites the file's genres with normalized provider genres. When ListenBrainz can't be reached and only MusicBrainz answered under "Replace", the file keeps its genres as written and the preview says why. A source switched off in Settings is not asked: the genres come from the other sources, with no warning. ListenBrainz needs no account and is asked unless an admin turned its recommendations off under Settings > ListenBrainz; its answer for an album is kept for two weeks. As ListenBrainz is on by default, the default profile (MusicBrainz, then ListenBrainz) also writes ListenBrainz's genres when automatic management next takes an album.

### ReplayGain

With the profile's ReplayGain on, the preview measures each album's loudness (EBU R128 against -18 LUFS, the ReplayGain 2.0 reference) and writes track gain and peak, plus album gain and peak when "album aware" is on. "Preserve" never writes, "fill missing" only measures albums where a file lacks the values, "replace" always measures. Files are decoded one at a time, so a large album takes a while but never loads the machine more than one file at a time; an album that takes longer than ten minutes is left as it is and says so, and a run stops measuring after half an hour in all (later albums are measured next time). A file that stops decoding part way is not measured. Album gain and peak are only written when the whole album is in the run: picking single files writes their track values and leaves the album values as they are. A file the background loudness pass has measured (see [Library](library.md)) is not decoded at all: the preview uses that measurement, so it takes no time, and a file measured once is not decoded again while it stays the same. With "required" on, a file that could not be measured waits.

## Artwork

With the rule set's artwork enabled, the preview takes the album's front cover the way the pages do: the album's own art first while "Prefer local cover art" is on (under Settings > Library > Covers), else the Cover Art Archive's for the release, then its release group's. Only the front cover is written. **Embed cover art** puts it into each file as the front cover, sized and encoded as the rule set says, and keeps the file's other pictures; a file that already has this cover is left alone, and with **Never replace with smaller artwork** a larger cover stays, so a second run changes nothing. M4A files store no picture types: their first picture counts as the front cover. **Save cover image beside tracks** writes `cover.jpg` (or `.png`, `.webp`) into the album root folder (even for multi-disc albums split into `Disc 01` / `Disc 02` subfolders), unless a `cover.*` file or a cover file matching the rule set's local file patterns is already there; an existing file is never overwritten unless **Use edition's archive cover** is on. Undo puts the old embedded pictures back and deletes the cover file it wrote, unless someone changed it since.

**Use edition's archive cover** works whenever either **Embed cover art** or **Save cover image beside tracks** is enabled (it does not require saving a folder cover file). It uses the Cover Art Archive's front cover for the album's accepted exact MusicBrainz edition (not a best guess or custom track list, and not marked as looking wrong), even over local art. When saving a folder cover and the album's own folder holds one `cover.jpg`, `.jpeg`, `.png` or `.webp` that differs, that file is replaced in its own name and format: the old one goes to the recycle bin and its bytes (up to 25 MB; a larger file is kept as it is) are saved with the run so Undo and Restore originals can put it back. A folder shared with another album, or holding more than one `cover.*`, keeps its cover. If the archive has no cover for the release the usual cover is used and no file is replaced; if it can't be reached nothing changes.

When an album had no cover on Cover Art Archive before and one is added later, admins can press **Refresh cover** in the album page's `...` menu or inside **Organize this album...** (when the active rule set manages artwork). It clears only that album's cached Cover Art Archive entries and miss markers, fetches fresh front art at user priority, and re-plans the single-album preview straight away. When you drop or replace a local folder cover (`cover.jpg`, `folder.png` and the like) on disk and scan the library, Library Management detects the changed folder cover hash and re-checks the album on the next preview or organize run whenever the rule set embeds local folder art; unmatched albums with a scanned folder cover also embed that image into their tracks without writing a duplicate cover file beside it, honouring **Never replace with smaller artwork** and supporting Undo.

## Lyrics

With the rule set's Lyrics on, the preview asks LRCLIB for each file by its exact title, artist, album and length (within two seconds). Plain lyrics go into the file's lyrics tag; synced lyrics go into a `.lrc` file next to the track, named like it, with a time for each line (no word timings). No `.lrc` is written for a track that will have a `.ttml` file with timed lyrics beside it, named like it, once the run is done, since lyrics are read from the `.ttml` first; such a file also counts as lyrics for "required". A `.ttml` that can't be read or has no timings doesn't count, and a track renamed away from its `.ttml`, or moved to another folder than the one its `.ttml` goes to, gets its `.lrc`. "Preserve existing" keeps lyrics a file already has, and an existing `.lrc` file is never overwritten. LRCLIB is asked at most once a second, its answers are kept for 30 days ("no lyrics" for a day), and when it asks for a pause every lookup waits that long. When LRCLIB can't be reached the preview says so; with "required" on, a file without lyrics waits. Undo takes the lyrics tag back off and deletes the `.lrc` file it wrote, unless someone changed that file since.

## Scrubbing and tag repair

With **Scrub unmanaged tags** on, a run removes tags outside the fields Library Management knows (encoder notes, custom `TXXX` frames, ID3 URL, private and object frames), except the ones listed under preserved fields and a built-in protected set that is never scrubbed: ratings (`POPM` / rating), `BPM`, `Mood`, `InitialKey` and Apple gapless/SoundCheck tags (`iTunNORM`, `iTunSMPB`, `iTunPGAP`), plus publisher, ID3 grouping (`TIT1`, `GRP1`) and MusicBrainz/AcoustID IDs. Only tags that can be written back cleanly are removed; removed values are saved with the run's undo and original backups so Undo and Restore originals put them back byte for byte. Embedded pictures stay unless **Preserve embedded art during scrub** is off.

With **Repair tags** on (opt-in under **Write tags** or **Customize tags**), DroppedNeedle can repair structural tag issues such as leading ID3 tags on FLAC files, legacy or mixed ID3 headers and duplicate comment blocks. Before committing a repaired file, DroppedNeedle verifies via an audio frame digest that raw audio data is completely unchanged, and stores only the header/metadata bytes in the undo directory so Undo can restore them without copying full audio files.

## The tag editor

The tag editor shows a file's tags next to any local override you kept for it, and works on both matched and unmatched albums (operating on unmatched albums from their local tags without inventing fake MusicBrainz IDs). Change a tag and pick how to keep it: **Save as local override** writes it and keeps it so later Library Management runs leave it alone; **Write once** only writes it; **Reset to canonical** drops the kept value and puts the edition's value back. Album tags change every file of the album. Saving writes in one click from the drawer and shows an **Undo** toast; undoing a saved edit also puts the kept override back the way it was.

## Activity, Undo and restore

The **Activity** tab combines organize runs and library scans into one timeline filtered by **All**, **Organized** or **Scans**, with automatic runs grouped by day so background work never buries manual runs. Scans that found nothing new, changed or missing fold the same way into one row a day ("12 scans, no changes"), with **Show** to list them. Click **Details** on any row to inspect the run's summary receipt and album diffs in the side drawer (with technical IDs collapsed under **Technical details**); a scan's receipt also shows when it started and how long it took.

Press **Undo...** on any eligible organize run to undo it in one click behind a paper confirmation (no typed `CONFIRM`):

- If every album from that run is untouched since, Undo runs immediately and moves files, tags, artwork and sidecars back.
- If any album was edited in another app since the run, a **Mixed undo** sheet lets you undo all clean albums in one click while leaving externally edited albums untouched.

The first time Library Management changes a file it keeps the file's original tags, artwork and sidecars. **Restore originals** (in **Activity** and the header **Tools** menu) opens a sheet to preview restoring chosen albums back to their original state. Once you no longer need those saved originals, **Purge original backups** (in the header **Tools** menu) shows how many tracks and bytes will be freed and asks you to type `CONFIRM`. Typed `CONFIRM` is reserved strictly for truly irreversible deletions: **Purge original backups** and **Empty Recycle Bin**.

Files a plugin added to the library are listed under "Library files" on that plugin's card in Settings > Plugins. An admin can undo one there: the file is deleted only while it still holds what the plugin wrote, and the folder is scanned again so its track goes missing. See [PLUGINS.md](../PLUGINS.md).

## Editions and the edition sheet

Every album page of your library shows the album's edition on a plate under the artist and year: its name, who picked it ("Your choice", "Picked by DroppedNeedle" or "Best guess"), its year, country and formats, and how many of its tracks your files hold, with any that are missing or that you have in another version.

The album's track list follows the same edition. A track one of your files sits on shows that file's length. On the album page each track shows the file the edition puts on it, even before the file's own tags are written. A track no file holds is marked "Missing" with the edition's length, and when you have it in another version, "Your version" and that file's length show under its title. Files the edition has no track for are listed once, under "Unmatched files", each saying why: "Another version of track 2", "Second copy of track 3" or "Not on this edition". The "In Library" badge counts the edition's tracks your files hold, out of all of them. The year beside the artist is when the album was first released; the plate shows the edition's own year.

Curators (admins and trusted users) press the plate, or open the album with `?edition=choose`, to open the edition sheet. Each candidate edition shows its **match percentage**, full edition facts (date, country, format, label, catalog number, barcode, disambiguation and status) and plain-language **penalty reasons** explaining why a candidate scored lower or higher. Selecting a candidate shows a **differences-only** track comparison beside your files (`N of M tracks match`, highlighting only differing, missing or extra tracks) so you can verify an edition in seconds. You can also toggle **Lock track grouping** to keep scans from re-grouping or splitting a hand-organized album.

"Use this edition" places your files on it, and in a manual folder offers **Write tags to N files** right from the sheet (or **Organize files & folders...** for admins) as well as **Keep my tags, just file it** when resolving an unmatched album in an organize preview. What is written follows the folder's Library Management rule set, and every edition change keeps an Undo until files join the album.

"That's right" confirms a best guess, and "Let DroppedNeedle choose" hands the album back to automatic best fit ("Let DroppedNeedle look again" on an album with no edition). On a custom edition it ends the custom edition. Its undo stays after DroppedNeedle has picked again, and puts your edition back, custom edition included. Once files join the album after an edition change (a download placed on the edition, or a second copy joined at a scan's end), that change's Undo goes, as it would take them off their tracks; choose another edition instead. Taking an album's MusicBrainz match off from Needs you is undone the same way: undo puts back the match, its files' matches, the custom edition and any matching to the files that was waiting. Until you undo it, pick an edition or choose "Let DroppedNeedle look again", the album keeps its own tags: identification doesn't look at it again by itself, even when its files change. With several copies of an album, the plate shows the copy the page shows and the sheet asks which copy you mean. On a phone the sheet fills the screen: pick an edition from the list, and "All editions" takes you back; Undo and "Let DroppedNeedle choose" sit at the end of either step. Your pick sticks: later scans, retags, moves and downloads never replace it.

### Making your copy the edition

When an edition you pick has tracks your files don't hold, the sheet shows "Make your copy this edition" with two switches, both on by default, that count the tracks they cover: **Get the 3 missing tracks** and **Replace 2 tracks you have in another version**, say. "Use this edition" then starts the download by itself, and the sheet lists each track it asks for under Next steps: waiting, fetching, added, failed, or held for you to check on the Downloads page. If it can't start (not enough disk space, for example), the reason shows there with "Try again", and the edition you chose stays chosen. While the download runs, Stop cancels it. When it fails or is stopped with tracks still missing, Retry starts a new download for just those tracks. The list shows while the download runs and after it fails or stops, also after you close the sheet and open it again, and the album page marks those tracks Fetching, Failed or Held instead of Missing while it runs or after it failed. With no download source set up, the download waits and starts by itself once one is saved; the sheet says so, with a link to the download settings. For the edition you already have, the same box offers the two as buttons. Replacing your versions comes in the same download as the missing tracks, so it needs **Get the N missing tracks** on when there are any.

**Get the N missing tracks** is one download for the album: it searches for the whole album, takes only the missing files from the most complete album folder it finds, and checks them against your edition. Tracks you already have that sit below your quality cutoff ride along in the same download, and each is replaced only if the new file is better.

With "Replace tracks you have in another version", a track you have in another version (the same title and artist, but not this edition's recording or length) is fetched in this edition's version too. When the new file is as good as yours or better, yours goes to the recycle bin and the new one takes its place, with its plays, favorites, ratings and playlist entries. When it is worse, yours stays and the new file is held; import the held file from the Downloads page or the album page and it replaces yours after all, with yours going to the recycle bin. Without it, or on an album DroppedNeedle leaves alone, your versions stay and are not fetched. The tracks it fetches join this copy of the album, in the folder with its other files, and are placed on its edition, even when your files carry another edition's tags. If you change the edition before they arrive, they still join this copy, as files the new edition has no track for. It needs enough free disk space where downloads land, and it says so plainly when there is not. With no download source set up it is held, and it starts by itself once a source is saved. It waits while another download of the album is still running.

### Files not on the edition

For the edition you have, "Move ... not on this edition to the recycle bin" lists the second copies and the files the edition has no track for; after you confirm, they move to the recycle bin, and "Put back", in the sheet or under "In the recycle bin" on the album's page, returns them. "Put back" does not replace a file that has since taken one of their places: then nothing is put back and the files stay in the recycle bin until you move that file out of the way. When the recycle bin is on the same disk as the album, each file moves back without being copied, so even a large album takes moments; across disks it is copied and checked. Each file comes back with its permission bits and modified time, and its track is listed again straight away, with its plays, favorites and ratings. A file whose copy is no longer in the recycle bin as it was (gone, or changed there) stays out, and the page names it; the rest come back. A file you already moved back by hand is listed again with them. If none are left, nothing changes. A file that was still waiting to move into the recycle bin comes back from where it waited. A file in a recycle bin that is no longer the one set in the settings comes back, and its copy is left there. Put back never follows a link someone made inside the library folder after the removal. If it stops part way (a crash, a full disk), it is finished or undone on restart, and the copies stay in the recycle bin until the files are home. Files left in the recycle bin are deleted once they are older than the recycle retention (30 days by default, set under "History and recycle bin" on the Rules tab), or when an admin empties the recycle bin.

### Matching a file by hand

On the edition you have, a curator can put a file the edition did not place on a track no file holds: "Match to a track" on the file's row, or "It's this track" on a row showing another version. The file then counts as that track: later scans keep it, its tags and name follow the edition like any other file's, and when it takes the place of a file that went missing, that file's plays, ratings, favorites and playlist entries move to it. A track another file holds can't be taken. Matching a file on an edition DroppedNeedle picked makes the edition your choice, as "That's right" does, and clears its "Looks wrong" marks. If DroppedNeedle wrote the file that went missing, it can't tell the new file from your own retag of it, so it leaves the album as you have it until you choose "Manage it again". "Undo match" on the row puts the file back as it was; plays, ratings and favorites that moved stay. Once DroppedNeedle has written the track's tags to the file, the button gives way to a note: undo that write first (an automatic write is undone by an admin from **Activity** on **Library Management**), then the match.

### Using an edition no file fits

Files that carry too little, such as titles like "Track 01" and no MusicBrainz IDs, fit no track of any edition, even the one you know is right. "Use anyway" takes that edition all the same: it becomes your choice for the album, no file is placed on it, and any track a file had from an earlier guess is dropped. Then match each file by hand. Each file's row suggests a track: the one its disc and track number name, or, when the files carry no numbers and there are as many files as tracks, the track at its place in file order. Nothing is matched until you say so; "Match as suggested" matches every suggested file at once. Until the first file is matched, the album says the edition you chose doesn't match its files, and undoing the only match says so again. A download never replaces a file that isn't matched yet, and DroppedNeedle writes no tags or names by itself until every file has its track. "Undo last change" puts back the edition the album had, with its files' tracks, and forgets the matches made since. Taking an edition settles a wanted album as owned, and undo doesn't bring the want back. Anything DroppedNeedle wrote to the files in the meantime is undone from **Activity** on **Library Management**.

### Custom editions and leave unmanaged

When none of the editions is right, admins find two ways out under "None of these is right", at the end of the sheet's list. Each says what it does before you press it and takes effect at once; if one can't go through, the reason shows in its place. "Keep your own track list" (with a release selected) makes a custom edition. A custom edition keeps your files as they are, under the release group of a release you pick: their names, numbers and order are recorded, and no release is chosen. It is refused, with the reason, when the release's title or artist contradicts your files, when it belongs to another release group than the album's match, or when the files lack an album title, an album artist or a disc and track number of their own. "Leave this album unmanaged" drops the album's exact edition (its release group stays) and keeps Library Management away from its files until you press "Manage it again", which the album page then shows under its header. Both can be undone like any edition change: undo puts back the edition, the custom edition and "leave unmanaged" as they were. Only an admin can undo "Leave this album unmanaged", as only an admin can press "Manage it again". Choosing an edition or a custom edition for an album you left unmanaged keeps it unmanaged; "Manage it again" is the one way back.

An album you sealed as a custom edition (its files as they are, under a release group) is managed from what was sealed: the album and track names, numbers, year and genre recorded then. No release or release-track ID is written, and the file keeps any it has. If files were added to or removed from the album since, it waits until you seal it again. Automatic management leaves custom editions alone unless **Include Custom editions** is on for the library folder.

### Undoing an automatic edition

An admin undoes an edition Prepare identities accepted by itself with **Undo** on the report's **Auto-accepted** tab (under the album's **Edition** sheet or the Prepare identities report on Library Management). The album and its tracks go back to exactly what they were before, except that an album that had no match is marked as undone; it keeps its own tags, and identification leaves it alone until someone picks an edition or asks DroppedNeedle to look again. Tracks you matched by hand are left alone. Once anything else changes the album, the undo is no longer offered. Curators can also use **Undo last change** in the edition sheet. An edition a scan picked has no undo: choose the right one in the edition sheet. "Album history" on the album page lists each edition the app picked or moved the album to, a match it took off, and the undo.

### Undoing a split-album fold

When v2 split an album in two and every file of one half is tagged with the other half's release, the catalog cleanup folds that half into the other album and drops the match v2 gave it (see [Library](library.md)). The album page lists the fold under "Album history", and a curator can undo it there with Undo. The folded album comes back with its files, its v2 match, its "leave unmanaged" and its takeover mark, and the cleanup never folds it again. Both albums' histories list the undo. Plays, favorites, ratings, playlist entries and field overrides that moved to the album that kept the files stay there. Undo is not offered for a fold made before this version, or once a moved file was matched by a person, left the album or went missing.

The same Undo takes back the join of two copies of one edition at the end of a scan (see [Library](library.md#album-organization)). The joined copy comes back with its files, its match and its files' matches, its "leave unmanaged", its takeover mark and the mark that its files were retagged by hand, and later scans keep the two apart. Its own links, and those of albums joined into it earlier, open it again. Plays, favorites, ratings and playlist entries that moved to the album that kept the files stay there, and so do files Library Management moved since. Undo also takes back the "leave unmanaged" the join copied onto the album that kept the files, while a taken-over mark copied there stays. Undo is not offered once a moved file was matched by hand, left the album, or got another match than the edition's placement of it.

### Edition preferences

Edition preferences (Settings > Editions) decide between editions that fit your files equally well, and which edition is fetched for an album you don't have yet: release types to avoid (live and compilations by default), status (official first), format (digital, then CD, then vinyl), country (your store region, then worldwide), earliest or latest date, and standard or deluxe. Your own pick always wins, then the fit to your files, then these. Whether best-guess matches are organized automatically is configured under **Library Management > Rules**.

## Automatic management and the 5-album sample check

At the top of the **Rules** tab, each library folder has its own card with **Let DroppedNeedle organize this folder**. Off, the folder is left alone. On, its albums are organized when you ask, from **Organize**. **Folder overrides** on the card picks another rule set or naming override for that folder.

Under the folder cards, **Automatic organizing** turns automatic runs on. With one folder, turning it on shows the folder's triggers: **New downloads**, **Import folder and uploads** and **New scanned albums** (plus optional **Include custom editions**); keep at least one on. With several folders, each organized folder gets its own switch and triggers, and the last automatic folder's switch stays on: turn **Automatic organizing** off instead. Turning **Automatic organizing** off puts every automatic folder back to organizing when you ask, while folders that are left alone stay that way. Turning it on again before saving turns it back on for the folders that had it, with the triggers you had chosen; otherwise it turns on for every organized folder. A folder you stop organizing and turn back on before saving comes back automatic if it was. Saving while it is off clears the triggers. It can't be turned on until at least one folder is organized.

Narrowing or harmless edits save straight away via **Save rules**, and editing an unrelated library folder never invalidates other folders' activations. Turning on automation or widening what automatic work writes switches the save bar to **Review and turn on** and opens the **5-album Sample Check** sheet:

- Shows up to 5 stratified real albums from each widened folder (standard, multi-disc, compilation, with artwork, unmatched, best guess) with their planned path and tag changes before anything is written.
- Includes a **Preview entire folder instead** option for anyone who wants an exhaustive full-folder dry run.
- When waiting unorganized albums already exist in the folder, asks first, above the samples, whether to **Organize them now** or apply rules to **Only new music**. **Only new music** is chosen until you pick otherwise.
- Turns on automatic management in one click (no typed `CONFIRM`), and any automatic run can be undone from **Activity**.

Once enabled, an album that lands or gets identified in an automatic folder is organized using the folder's rule set once identification finishes and no scan is running. Albums whose match is still a best guess wait unless **Also organize best-guess matches** is on, unmatched albums wait unless **Also organize unmatched albums from local tags** is on, and albums you restored to their originals stay as they are. An album in a folder or path rule set to Local metadata keeps its own tags: Library Management never retags or renames it automatically or manually, while the tag editor still writes fields you change there. Management never moves a file under an Excluded path. After a successful commit, DroppedNeedle refreshes its own catalog inline and updates its live watcher state without forcing a full-root rescan, carrying forward loudness measurements and sound analyses whenever audio frames stay unchanged. With **Media server refresh** on under **Upkeep** on the Rules tab, and **Refresh when using** on for the run's rule set, the media servers switched on there (Plex, Jellyfin, Navidrome; only connected ones are listed) are asked to rescan after runs finish. It can't be turned on until a media server is connected in Settings.

**History and recycle bin**, also under **Upkeep**, folds into one line with its current values (undo history, previews, recycle bin retention and folder). It opens by itself while the recycle bin folder needs confirming or while you have unsaved changes there.

### Check existing matches and prepare identities

"Check existing matches" (admins, the Repair card in Library Management) asks MusicBrainz about albums that were matched automatically or carried over from v2, and writes a report: per album, whether the match still holds, with a short reason and what to do. Nothing changes until you press "Apply safe repairs". Applying only removes matches where none of the files fit the release any more; those albums are then matched again, and each one can be undone from its album page. Editions someone picked by hand are listed but never removed.

Prepare identities (admins, Library Management) checks that every album file management may touch has an exact edition with each file placed on its track. Applying the report places the files where the edition supports it and uses the suggested edition for albums that have none (undo from the album page, as with any edition change). Each album in the report's "Choose edition" and "Needs review" lists has a "Choose edition" link to its edition sheet. You can also dismiss the report. With "Automatic edition acceptance" on in a Library Management profile, an album with no exact edition gets the suggested one on its own when it clearly fits: it scores at least 0.95, the matcher would accept it, and no other edition comes within 0.05 or ties it. Every edition that fits must also fit closely, not only the best one. An album someone picked an edition for is never changed this way, and neither is one someone took the match off, whose automatic edition was undone, or whose review was rejected or dismissed: the report still suggests the edition, held with the reason "person declined", and applying the report uses it. Because the bar is higher than for an ordinary automatic match, the edition is applied as confirmed, and it can be undone from the report or the album page, which also brings back the album's earlier match (an album that had none is marked as undone and left for a person). Albums in folders set to keep their own tags are never looked up for either check. Both checks run in the background, can be paused, resumed or stopped, wait for scans, and retry albums later when MusicBrainz doesn't answer.

## Hand edits, takeover and "left unmanaged"

When you retag files that DroppedNeedle has tagged, it takes that as you taking over. The album keeps its edition, plays, favorites, ratings and playlist entries, DroppedNeedle stops retagging and renaming it, and the album page and Library Management show it as left unmanaged. So is an album you chose an edition for and then renamed by retagging its files, even if DroppedNeedle never wrote them. It keeps the edition, and "Manage it again" writes it.

New files that appear in the folder of an album you left unmanaged, kept as a custom edition or took over, or in a folder next to it, in the same scan that sees that album's files go, are left alone the same way when their lengths fit the files that went: DroppedNeedle cannot tell whether you retagged and renamed them. Library Management offers to merge the two albums. When a scan finds most of a library folder's files gone at once, it marks none of them missing, in case a drive is not mounted. The same goes for a drive or network share mounted inside a library folder: when a scan finds it empty, none of its files are marked missing and its albums are never merged into a copy you added in the meantime. If you removed that drive, share or those files on purpose, confirm the missing files for that folder on the Scanning tab: DroppedNeedle runs a scan that marks the vanished files missing in the catalog (without touching files on disk, while keeping play history, favorites and ratings) and lifts the hold once the scan finishes. Until a scan finds the folder as expected again or you confirm the missing files, DroppedNeedle does not retag or rename files that appeared in it since, in case they are your own retag, and Library Management lists those albums with the reason. If such a new album holds the same edition's tracks as an album whose files went since, the new album is left unmanaged at once as your retag when DroppedNeedle wrote the old album, when you chose the old album's edition (and not the new album's), or when the old album was left unmanaged, by you or after a change outside. A new album whose match is not settled when the folder is let go (a best guess, no match yet, or waiting for review) gets the same check once its match is settled, before DroppedNeedle writes anything to it. "Manage it again" hands it back.

"Manage it again" on the album page hands it back: the files are then retagged and renamed from the album's edition, which overwrites your changes. When handing every album back from Library Management cannot read an album's files after eight tries, the album is left unmanaged again and its page says the hand-back stopped. A rename or tag edit you make in the app to a file you changed outside does not hand the album back. A tag edit in the app writes every tag DroppedNeedle manages from the edition, not only the one you edit, so its preview shows the values you changed by hand going back. Picard or beets renaming files as they retag counts as a retag.

A preview or a restore of the originals that covers more than one album leaves out an album with a file you changed outside that DroppedNeedle has not noticed yet, with the reason; in a folder managed automatically, that album is also left unmanaged. Preview or restore that album by itself to overwrite your changes. A file changed outside never counts as already organized, even when the tagger kept its size and modified time. Changes DroppedNeedle does not manage do not count: a tag outside the profile's fields (unless the profile scrubs unmanaged tags, which would remove it), or a file you only moved, which it puts back where the naming rules say. Undoing one of DroppedNeedle's own runs in a folder it manages automatically also leaves the album unmanaged, so the run is not done again by itself. A tagger that runs on a schedule counts like a person: it takes an album over again the next time it runs after you hand the album back.

A FLAC file you replace at the same path with a new copy of the same recording, such as a re-rip or a higher-resolution copy, does not count as a hand edit. It counts as a new copy when its disc and track number are the same, its MusicBrainz recording ID matches the old file's (or, when either file has none, its title tag matches the old file's title tag and the lengths are within 5 seconds), and its sample rate, bit depth or channel count differs or its length moved by more than a second. DroppedNeedle then treats it as a file it has never written: in a folder it manages automatically it writes the album's edition into it, unless another file DroppedNeedle wrote on that album has gone missing, or the album is already unmanaged. The album page lists the new copy under "Album history". Undoing that run puts your copy back as it came and leaves the album unmanaged. Other formats, a copy with the same sound properties, and a copy the scan files under another album still count as a hand edit.

Restoring your music or the DroppedNeedle database from a backup makes every album DroppedNeedle wrote in between look changed from outside. It leaves those albums unmanaged and overwrites nothing. "Manage all again" on Library Management hands them back in one go.

## Retag joins

Moving, renaming or retagging music files yourself is fine. The next scan sees a moved file as the same track and a moved or retagged album as the same album, so favorites, ratings, play history, playlists and album matches stay put. A file moved to another folder keeps its plays, favorites, ratings and playlist entries whichever folder a scan reads first. When the new folder is read first, they move a scan after the one that sees the old file gone. An artist stays the same artist when its name changes in the tags, for example when Library Management translates or standardizes names. When an album is matched to a MusicBrainz release, by DroppedNeedle or by you, each artist credited on it is linked to its MusicBrainz artist, as long as the album's credits line up with the release's one for one and each name matches the release's (as credited, or one of the artist's MusicBrainz names). Files that carry MusicBrainz artist IDs link their artists too. A linked artist keeps its favorites, plays, links and MusicBrainz page through a rename, and takes the new name once none of its files uses the old one. DroppedNeedle changes or removes a link it made when the album's match changes or the files name another artist, and never changes a link you made, except to follow an artist MusicBrainz merged into another. Two artist records MusicBrainz IDs in their files prove to be one artist are merged at the end of a scan, and the admin's duplicate artists list shows it. If MusicBrainz has merged an artist since your files were tagged, the old ID in your files and MusicBrainz's current ID count as the same artist. DroppedNeedle asks MusicBrainz about an artist ID only when it disagrees with a matched release or with other files, or when two artists in your library share a name, to show which is which. It keeps the old ID on file and never changes your files for it. Library Management writes the current ID the next time it writes the album, if your profile writes MusicBrainz IDs.

Other music put at a file's path, for example another album copied over an old one with the same file names, or a disc ripped over an old rip, comes in as a new track when its length differs by more than 5 seconds and its MusicBrainz recording ID differs too. When either file has no recording ID, the title tags must differ instead; a title taken from a file name never counts. The old track keeps its plays, favorites, ratings and playlist entries and shows as missing, and the album page lists it under "Album history". Putting the old file back brings the old track back.

A file you retag and rename in one go comes back as a new track. Once it is matched to the same track of the same album's edition as the file it replaced, its plays, ratings, favorites, playlist entries and saved places in player apps move to it, and the old track's links and the ids player apps saved open it. The same happens when one of two copies of a track is deleted, or, on an album whose edition DroppedNeedle chose, when a download brings back a track whose file is gone. A file a scan adds to an album whose edition is set is placed on that edition's track when its own MusicBrainz ids say which one: its release track id, or its release and recording ids at the same disc and track number. Names alone never place a file. A copy a scan saw beside the original takes the original's place when the original is deleted. This move cannot be undone. The album page lists these moves, and the albums joined into it, under "Album history" for 180 days.

Two copies of an album in different folders (say a FLAC and an MP3 copy) stay two albums; copies of one edition with no track in common are joined at the end of a scan (see [Library](library.md#album-organization)). A retag that more than one scan sees (half the files today and the rest tomorrow, or a scan stopped half way) is joined into one album, under the new name, once a scan has seen the rest; the old album's links still open it. Until then the half already retagged is left the way the old album was, so if you had left that album unmanaged, DroppedNeedle does not touch the new half either. An album you took the match off stays that way when its retagged files are joined or seen half retagged: a match DroppedNeedle found for them in the meantime is dropped.

Retagging the files you keep and deleting the rest is joined a scan later, or a day later when you deleted half the album or more. An album you retag to a new name with its MusicBrainz ids removed and rename in one go first comes back as a new album. Once DroppedNeedle matches the new album to the same edition as the old one, the two are joined under the new name, the old album's links open it, and its tracks keep their plays, favorites, ratings and playlist entries. If the new album is matched to another edition, choose the old album's edition for it and they are joined then. If DroppedNeedle had written the old album's files, it then leaves the joined album alone until you choose Manage it again. A retag begun before this version is not joined this way.

Some retags are not joined by the scan, because a wrong guess would put an edition on the wrong files: when the old and the new album each have a different edition someone chose, when the old album has a custom edition, or when some of its tracks were moved to another album earlier (an album split in two looks the same as one renamed). Admins see these pairs on Library Management, under the albums left unmanaged, as "N pairs of albums might each be one album retagged", and on both albums' pages. Each card says why, and offers "Merge into one album" or "Keep them apart". When both albums have a chosen edition, you pick which one to keep first. Merging keeps the new album and moves the old album's favorite, plays and playlist entries to it; its links open the new album. A custom edition on the old album does not carry over and can't be put back, and the card says so before you merge. If the old album's chosen edition is kept and DroppedNeedle never wrote these files, the album is left unmanaged until you choose "Manage it again", which writes that edition's tags. "Keep them apart" marks them as two albums, and later scans leave them so until the tracks go back to the old album; the old album's history then says that answer no longer applies. If either album changed since the card was shown, the merge is refused and the card asks you to look again.

## Safe placement and the recycle bin

When a preview can't place a file because another file already sits at its new path, open the file and settle it: keep both where they are, put the new file next to the old one under another name, or move one of the two to the recycle bin (the one in the way, so the new file takes its place, or the new one). Each choice is a small preview of its own, and the recycle bin keeps the file in a dated folder. This is the recycle bin folder set under "History and recycle bin" on the Rules tab, or the library folder's `.recycle` (see [the library guide](library.md)). A new file you send to the recycle bin this way can be put back from its album's page; an old file the new one replaced can only be moved back by hand, since the new file holds its place (the Recycle Bin page lists it). When the new file takes the old one's place, the old file is set aside first and only goes to the recycle bin once the new one is in; if the write stops part way (a crash, a full disk), the old file is put back or the write is finished on restart, never lost. The result names the folder in the recycle bin. Files are never overwritten.

### Adding files safely

DroppedNeedle adds a file to a library folder only when its name is free, so it cannot replace a file another program put there in the meantime. A few disks give it no way to do that (no hard links, and no rename that refuses a taken name). It checks a library folder the first time it writes there, and for such a disk the folder's card on the Rules tab of Library Management shows a warning, "Files can be overwritten in this library": The disk under "<library name>" has no way to add a file only when its name is free. DroppedNeedle checks that the name is free and then moves the file in. If another program creates a file with that name in the moment between, that file is replaced. Keep other programs from writing to this library while DroppedNeedle manages it, or move it to a disk that supports hard links, such as ext4 or an NFS share. Library Management keeps working in such a folder. A folder nothing has been written to yet says "Not checked yet". "Check again" runs the check now: it creates a folder named `.droppedneedle-management-probe` at the top of the library folder and removes it again. If the check cannot finish (a full or read-only disk, a share that does not answer), it says so and the last result stays. The result is kept until the server restarts or the list of library folders changes.

### Interrupted writes and leftover files

If the server stops during a run, at the next start each album whose files were all staged is finished and any other album is put back as it was. A write that fails or is put back removes the folders it made for its files, once they are empty; a folder that was there before is never removed. If DroppedNeedle ever stops in the middle of writing files and can't tell for sure how to finish or undo it, it leaves everything in place and lists the write under "Some file writes need you" on the Library Management page, with the files involved. Check the files are where they should be, then mark the write as handled. You can do that once each file holds what the write put there or what was there before it (you undid it by hand), or is gone. Anything else is refused and names the file. Marking it changes nothing on disk, records what it found and starts a scan. Until you do, a scan keeps the write's tracks listed as they are, with their plays and favorites, even when their files are missing, and does not list a file the write moved as a new track. Once you mark it handled, the scan follows the move. A write it has been retrying for more than a day (a library folder that is missing, read-only or full) is listed there too, as still being retried; it keeps trying. And every few hours it looks through each library folder for hidden working files (their names start with `.droppedneedle-management-`) that are more than a day old and that no write accounts for, which a power cut can leave behind. It lists them as leftover temporary files, keeps the list across restarts, and never deletes or moves one itself. A folder it could not read, or found empty (a disk or share that is not mounted), keeps its earlier list and is looked through once it can be, and a file you delete leaves the list within minutes. After that start and an id, each name carries the file's own name, cut short if it is long. A name ending in `.bak` is a file as it was before the write and is complete; one ending in `.tmp`, or with `.staging` before the file type, is a copy that was still being made and may be cut short. If the file with the normal name beside it plays, delete the hidden one; if it is missing, copy the hidden one to the normal name and check it plays before deleting anything.
