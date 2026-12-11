# ListenBrainz answers

Recorded answers from `https://api.listenbrainz.org`, with the app's
User-Agent. The public answers were fetched on 2026-11-02; the account answers
on 2026-11-03, for the throwaway account `DroppedNeedle`. Every request was
read-only; the two POSTs are lookups that change nothing. The recording log
names no token for the account reads. Each file holds the body as answered,
unchanged except re-indented, apart from the two popularity lists below. None
holds a key, token or personal data. Names, tags and links are catalogue data.

- `recording_metadata_post.json`: HTTP 200 to `POST /1/metadata/recording/`
  for recording `9e2ad5bc-c6f9-40d2-a36f-3122ee2072a3` (Karma Police) with
  `inc=release`. The same read as a GET answered the same bytes.
- `release_group_metadata.json`: HTTP 200 to `GET /1/metadata/release_group/`
  with `release_group_mbids=b1392450-e666-3926-a536-22c65f834433` (OK Computer)
  and `inc=artist tag release`.
- `release_group_metadata_unknown.json`: HTTP 200 to the same read with
  `release_group_mbids=00000000-0000-4000-8000-000000000000`. The answer is `{}`.
- `popularity_release_group_post.json`: HTTP 200 to
  `POST /1/popularity/release-group` for OK Computer.
- `top_release_groups_radiohead.json`: HTTP 200 to
  `GET /1/popularity/top-release-groups-for-artist/a74b1b7f-71a5-4011-9441-d0b5e4122711`.
  All 347 rows, the bytes as received. The endpoint takes no limit.
- `top_recordings_radiohead.json`: HTTP 200 to
  `GET /1/popularity/top-recordings-for-artist/a74b1b7f-71a5-4011-9441-d0b5e4122711`.
  All 2170 rows, the bytes as received; three have a null `release_mbid` and
  `release_name`. The endpoint takes no limit.
- `validate_token_invalid.json`: HTTP 200 to `GET /1/validate-token` with a
  made-up token. A refused token is `valid: false` on a 200, not a 401.
- `listen_count_unknown_user.json`: the body of the HTTP 404 to
  `GET /1/user/droppedneedle-no-such-user-fixture/listen-count`.
- `listens_unknown_user.json`: the body of the HTTP 404 to
  `GET /1/user/droppedneedle-no-such-user-fixture/listens?count=1`.
- `sitewide_artists.json`: HTTP 200 to `GET /1/stats/sitewide/artists` with
  `count=5`. Each row names one `artist_mbid`, not a list.
- `sitewide_release_groups.json`: HTTP 200 to
  `GET /1/stats/sitewide/release-groups` with `count=5`.

Account answers, 2026-11-03, for `DroppedNeedle` (listen count 28, three loved
recordings, no releases, similar users or recommended playlists yet):

- `listen_count_account.json`: HTTP 200 to `GET /1/user/DroppedNeedle/listen-count`.
- `listens_account.json`: HTTP 200 to `GET /1/user/DroppedNeedle/listens?count=3`.
  Three listens, newest first.
- `feedback_account.json`: HTTP 200 to
  `GET /1/feedback/user/DroppedNeedle/get-feedback?score=1&count=5`. Three rows,
  each with `track_metadata` null: this request asks for no metadata.
- `similar_users_account.json`: HTTP 200 to `GET /1/user/DroppedNeedle/similar-users`.
  An empty list.
- `recommendation_playlists_account.json`: HTTP 200 to
  `GET /1/user/DroppedNeedle/playlists/recommendations`. An empty list.

Another user's answer, 2026-11-07, because the throwaway account's genre stats
are still not computed:

- `genre_activity_user.json`: HTTP 200 to `GET /1/stats/user/rob/genre-activity`,
  a public account's stats. Re-indented, and `user_id` replaced with
  `listenbrainz-user`; nothing else changed. One row per genre and hour.

Scored similar artists and artist popularity, 2026-11-22, with the app's
User-Agent and no token. The labs reads are from
`https://labs.api.listenbrainz.org`, each with
`algorithm=session_based_days_7500_session_300_contribution_5_threshold_10_limit_100_filter_True_skip_30`
unless said otherwise:

- `labs_similar_artists_radiohead.json`: HTTP 200 to
  `GET /similar-artists/json?artist_mbids=a74b1b7f-71a5-4011-9441-d0b5e4122711`.
  100 rows, highest score first, each with `artist_mbid`, `name`, `comment`,
  `type`, `gender`, `score` and `reference_mbid`; Radiohead is not among
  them. The same shape as 23 earlier lists read that day, one of which had
  rows with `reference_mbid` null.
- `labs_similar_artists_unknown.json`: HTTP 200 to the same read with
  `artist_mbids=00000000-0000-4000-8000-000000000000`. The answer is `[]`.
- `labs_unknown_algorithm.html`: the body of the HTTP 400 to the Radiohead
  read with `algorithm=droppedneedle_no_such_algorithm`, an HTML page
  (`text/html`) saying the `algorithm` value is not one it has and listing
  the six it has. Kept byte for byte.
- `popularity_artist_post.json`: HTTP 200 to `POST /1/popularity/artist` on
  `https://api.listenbrainz.org` with `artist_mbids` for
  `00000000-0000-4000-8000-000000000000`, Queen, Red Hot Chili Peppers,
  Radiohead and The Rolling Stones, sorted. One row per id in that order; the
  unknown id's counts are both null.
- `popularity_release_group_radiohead_post.json`: HTTP 200 to
  `POST /1/popularity/release-group` on `https://api.listenbrainz.org` with the
  347 `release_group_mbids` of `top_release_groups_radiohead.json`, sorted, in
  one call. The bytes as received: one row per id in that order, 20 of them
  with both counts null.

Sitewide fresh releases, 2026-11-25, with the app's User-Agent and no token:

- `fresh_releases_sitewide.json`: HTTP 200 to `GET /1/explore/fresh-releases/`
  with `days=90`, `past=true`, `future=false` and `sort=release_date`. The
  answer was 15,885,421 bytes (it took 15 seconds to arrive) holding 36,684
  rows, oldest first, from 2026-08-27 to 2026-11-25, and `total_count`
  36,684. Kept: seven of those rows as answered, chosen for their kinds (a
  single with no cover, an EP, a row with no primary type, an audiobook
  credited to two artists, an album, a live EP and a single with tags), with
  `total_count` as answered; the other 36,677 rows are cut. Re-indented,
  nothing else changed. Every row carried `release_group_mbid`,
  `artist_mbids` and a `YYYY-MM-DD` `release_date`; 650 had no
  `release_group_primary_type` and 3,528 had a `release_group_secondary_type`,
  one name as a string. The same read with `days=7` answered HTTP 200 with
  769,743 bytes and 1,784 rows, from 2026-11-18 to 2026-11-25, in the same
  shape; it is not kept.

Recommended recordings and the lookup of their tracks, 2026-12-11, with the
app's User-Agent and no token. The throwaway account has none (HTTP 204 with
an empty body; an unknown user answers HTTP 404), so the first is a public
account's answer with everything about the person made up:

- `recording_recommendations_user.json`: the shape of the HTTP 200 to
  `GET /1/cf/recommendation/user/{user}/recording`, edited by hand. Six of the
  recordings are kept, in an order of our own. `user_name`, the counts,
  `last_updated` and every `score` and `latest_listened_at` are made up (the
  times are round), and `model_id` and `model_url` are cut.
  `latest_listened_at` is null, as answered for a recording never listened to,
  on two rows.
- `recording_metadata_artist_post.json`: HTTP 200 to
  `POST /1/metadata/recording/` with `inc=artist release`. Re-indented, and cut
  to four of the recordings; nothing else changed.

A hand-made export file, 2026-11-23:

- `history_export.zip`: a ListenBrainz export ZIP in the layout of a real
  one (an export made at listenbrainz.org on 2026-11-22, read on its
  owner's machine and not kept): `user.json`, `feedback.jsonl` and
  `listens/2026/1.jsonl` and `listens/2026/2.jsonl`, one listen a line,
  with the real file's keys and value types (`listened_at` a float of whole
  seconds, `mbid_mapping` null on some lines, the submitter's ids in
  `additional_info` on others). Five invented listens by invented artists;
  the ids are made up and name nothing in MusicBrainz. No real person's
  listens.

Export answers, written, not recorded: making an export changes the
account, so none is made to record one. Each file is the answer's shape as
ListenBrainz describes it (`docs/users/api/export.rst`) and its code writes
it (`listenbrainz/db/user_data_export.py`, `_row_to_dict`, and
`webserver/errors.py` for the 400), read at listenbrainz-server 6a2ea2a24 on
2026-11-23. The ids, times and file names are invented. Replace them with
recordings once an export of a test account is made by hand.

- `export_waiting.json`: the answer to `POST /1/export/`, the docs' own
  example.
- `export_completed.json`: `GET /1/export/{id}` once the export is made,
  `available_until` with microseconds as Python writes it.
- `export_list.json`: `GET /1/export/list`, newest first: one export of a
  range being made, one whole export made.
- `export_already_requested.json`: the body of the HTTP 400 to
  `POST /1/export/` while one export is pending.

No file: HTTP 204 with an empty body while a new account's stats are not
computed yet. Recorded for `GET /1/stats/user/DroppedNeedle/artists?count=5`,
`.../recordings?count=5`, `.../release-groups?count=5` and
`GET /1/stats/user/DroppedNeedle/genre-activity`.

Not recorded yet:

- `get-feedback` with `metadata=true`, which the loved-recordings and
  loved-artist reads send. The `track_metadata` shape is unverified.
- The 200 answers of the user `artists`, `release-groups` and `recordings`
  stats. On 2026-11-07 a public account's answers to these, with `range` and
  `offset`, were checked against the models and decoded, but not kept.
- A row of `similar-users` or `playlists/recommendations`: the account's
  lists are empty.
- `/1/playlist/{id}`: the account has no recommended playlist to take an id from.
- The answer to a good token at `/1/validate-token`: only a made-up token is
  recorded.
