# Last.fm answers

Recorded error answers from `GET https://ws.audioscrobbler.com/2.0/`, fetched
with the app's User-Agent and `format=json`. No API key is in any URL or body
(Last.fm never echoes it), and no file holds personal data.

| File | Query (besides `api_key` and `format=json`) | Status |
| --- | --- | --- |
| `invalid_key.json` | `method=artist.getInfo&artist=Radiohead`, sent with the key `0000` (recorded 2026-10-26) | 403, error 10 |
| `pro_required.json` | `method=chart.getTopArtists&limit=1`, non-Pro key (recorded 2026-12-01) | 403, error 33 |

DroppedNeedle uses Last.fm only for account linking (`auth.getToken`,
`auth.getSession`) and scrobbling (`track.scrobble`, `track.updateNowPlaying`).
Error 10 (`invalid_key.json`) and error 33 (`pro_required.json`) remain
recorded to verify Last.fm error-envelope classification.
