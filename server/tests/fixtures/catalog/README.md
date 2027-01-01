# Catalog fixtures

The `mb_*.json` files are MusicBrainz answers that the catalog page tests
read through the in-repo mock (`server/testkit/src/musicbrainz.rs`). Except
for `mb_artist_releases_band.json`, which says below where it was recorded,
their origin is unknown. They were added with the catalog page tests on
2026-10-06 as recorded payloads, and no request, date, server or version was
noted with them. None is known to be made up.

- `mb_artist.json`: Radiohead, for `artist/{mbid}` with
  `inc=aliases+tags+url-rels`.
- `mb_artist_release_groups.json`: Radiohead's release groups, for
  `release-group?artist={mbid}` with `inc=artist-credits`.
- `mb_release_cd.json`: the OK Computer CD, for `release/{mbid}` with
  `inc=labels+recordings+url-rels`.
- `mb_release_group.json`: OK Computer, for `release-group/{mbid}` with
  `inc=artist-credits+media+releases+url-rels`.
- `mb_search_artists.json`: an artist search, with no include.
- `mb_artist_releases_band.json`: Ben Caplan & The Casual Smokers' releases, for
  `release?artist={mbid}` with `inc=release-groups+artist-credits`, recorded from musicbrainz.org on
  2026-11-05. The band is credited on both releases, its album's release group on
  Ben Caplan alone, so the band has no release group of its own.
- `mb_search_release_groups.json`: a release-group search, with no include.

None is re-recorded here. The answers recorded on 2026-10-21 come from the
BrainzMash mirror (see `server/tests/fixtures/musicbrainz/README.md`). The
catalog tests read these values, so the files stay as they are.

`upstreams.json` holds the other answers the catalog page tests serve
(ListenBrainz, Last.fm, iTunes and one MusicBrainz release), keyed by name.
TheAudioDB, Wikidata, Wikipedia and Commons are served from their recorded
answers in `tests/fixtures/audiodb` and `tests/fixtures/wikidata`.
Special:EntityData's answer for an unknown id was never recorded: the fake
answers a path it does not know with a bare 404, which the client reads as
absence without decoding the body.

`replay/` is made up, for the Discover replay (`tests/catalog/discover_replay.rs`):
`listens/2026/*.jsonl` is a short timeline in the shape of a ListenBrainz
export's month files, zipped by the scoring test, and `lastfm_top_artists.json`
is a Last.fm `user.getTopArtists` answer in the shape the replay reads for a
Last.fm-only person. No artist, id or count in them is real.

`mb_label_search.json` and `mb_label_releases.json` are synthetic label identity
fixtures. They deliberately include two same-name labels, a co-labelled edition,
and a catalogue number, without depending on live network metadata.
