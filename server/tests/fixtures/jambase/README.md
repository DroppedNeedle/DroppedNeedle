# JamBase answers

Hand-written in the shapes of the JamBase Data API v3
(`https://api.data.jambase.com/v3`), as checked against the live API on
2026-12-14. They are not recordings: the JamBase terms forbid redistributing
its data, so every name, id, venue and link here is made up. Only the field
names, nesting and value forms follow the live answers.

- `artist_with_events.json`: `GET /artists/id/musicbrainz:<mbid>?expandUpcomingEvents=true`.
  HTTP 200. An artist with one Concert (venue-local start without an offset,
  a primary and a secondary ticket link) and one Festival (dates only, two
  performers with their festival day).
- `artist_no_events.json`: the same route for an artist with no upcoming
  events. HTTP 200, `x-numUpcomingEvents` 0 and `events` as an empty list.
- `artist_unknown.json`: the same route for a MusicBrainz id JamBase does not
  know. HTTP 400 with the error code `identifier_invalid`; JamBase does not
  bill it.
- `artists_search.json`: `GET /artists?artistName=<name>&perPage=25`.
  HTTP 200. Two name-search candidates: one with a `sameAs` MusicBrainz link
  and upcoming events, one without a MusicBrainz link and no upcoming events.
- `artist_merged.json`: the same artist route for a merged JamBase artist.
  HTTP 200 with `deletionStatus` `merged` and `mergedInto` pointing at the
  surviving JamBase artist id.
- `quota.json`: `GET /quota`. HTTP 200. The Developer plan's calls for the
  current period. Free.
