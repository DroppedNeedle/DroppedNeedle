//! Running a Jam from one of the host's Subsonic apps (`reportPlayback`).
//!
//! Only reports from apps that report pauses (`starting`, `playing`, `paused`)
//! reach here; `stopped`, scrobbles and saved queues never touch the Jam.
//!
//! Which apps may run a Jam is kept in memory per host, not in SQLite, because
//! it only guards against private listening in an app where the host hasn't
//! opened the Jam's playlist. Opening the Jam's playlist ([`JamService::to_come`])
//! allows that app; taking over or pressing Play on a paused page
//! ([`JamService::playing`]) clears every app; playing something outside the
//! Jam clears that app. After a server restart those in-memory permissions are
//! empty, so an app already named as the line's player still owns the Jam
//! while its song is playing (plus [`RESTART_GRACE_MS`] for late track-change
//! reports) and re-records itself on its first report.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension as _, params};
use sha2::{Digest as _, Sha256};

use droppedneedle_kernel::events::JamPlaying;

use super::change::{Change, jam_of};
use super::service::{JamError, JamService, MAX_POSITION_MS, Result, Who};
use super::sql::{self, FoundRow, JamRow};

const DRIFT_MS: i64 = 3_000;
/// Grace past a song's listed end so an app that was playing across a server
/// restart still advances on the next song (Feishin reports 2 s late, and
/// track lengths are rounded).
const RESTART_GRACE_MS: i64 = 10_000;
const MAX_HOST_APPS: usize = 16;

/// What a host's music app says it is doing right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppReport {
    /// Current library track id.
    pub track_id: String,
    /// Reported position in milliseconds; `None` on `starting` (untrusted).
    pub position_ms: Option<i64>,
    /// True for `starting` and `playing`, false for `paused`.
    pub playing: bool,
}

/// Per-host permissions for the current Jam, kept in memory.
pub(super) struct HostApps {
    jam_id: String,
    apps: HashMap<String, bool>,
}

const APP_PREFIX: &str = "app:";

/// Opaque 20-byte player id (`app:<16 lowercase hex>`) for Subsonic client `c`.
/// Refused by `JamWord::about` (contains `:`) and never leaks raw client names.
pub(super) fn player_id(client: &str) -> String {
    let norm = client.trim().to_lowercase();
    let key = if norm.is_empty() { "compat" } else { &norm };
    format!(
        "{APP_PREFIX}{}",
        hex::encode(&Sha256::digest(key.as_bytes())[..8])
    )
}

/// Whether `player` is one of the host's music apps.
pub(super) fn is_app_player(player: &str) -> bool {
    player.starts_with(APP_PREFIX)
}

/// Where `line` stands at `now` (clamped to `duration_ms`) and ms left (`None`
/// if unknown, negative once over).
fn line_at(line: &JamPlaying, now: i64, duration_ms: Option<i64>) -> (i64, Option<i64>) {
    let elapsed = if line.is_playing {
        (now - line.at_ms).max(0)
    } else {
        0
    };
    let raw = line.position_ms.saturating_add(elapsed);
    (
        duration_ms.map_or(raw, |d| raw.min(d)).max(0),
        duration_ms.map(|d| d - raw),
    )
}

fn prefer_ahead(left: Option<i64>, report: &AppReport) -> bool {
    report.playing
        && report.position_ms.is_none_or(|p| p <= DRIFT_MS)
        && left.is_some_and(|l| l <= DRIFT_MS)
}

/// Pure rule: returns `(word, note_change)` where `note_change` is `Some(true)`
/// to allow the app, `Some(false)` to clear an existing entry, or `None`.
fn heard(
    line: &JamPlaying,
    now: i64,
    (line_spot, left): (i64, Option<i64>),
    me: &str,
    note: Option<bool>,
    report: &AppReport,
    found: Option<FoundRow>,
) -> (Option<JamPlaying>, Option<bool>) {
    let over = left.is_some_and(|l| l < 0);
    let nothing_plays = !line.is_playing || over;
    let still_running = line.is_playing && left.is_none_or(|l| l > -RESTART_GRACE_MS);
    let mine = line.player == me && note.unwrap_or(still_running);
    let open = note == Some(true);
    let pos = report.position_ms.map(|p| p.clamp(0, MAX_POSITION_MS));
    let word = |song_id, position_ms, is_playing| JamPlaying {
        player: me.to_owned(),
        song_id,
        position_ms,
        at_ms: now,
        is_playing,
        fade: None,
        asked: None,
    };
    match (mine, report.playing, found) {
        (true, playing, Some(hit)) => {
            let spot = pos.unwrap_or(if hit.id == line.song_id && !over {
                line_spot
            } else {
                0
            });
            let restart_ran_out = playing && over && pos.is_none();
            let news = hit.id != line.song_id
                || playing != line.is_playing
                || restart_ran_out
                || (spot - line_spot).abs() > DRIFT_MS;
            (
                news.then(|| word(hit.id, spot, playing)),
                note.is_none().then_some(true),
            )
        }
        (true, true, None) => (
            line.is_playing
                .then(|| word(line.song_id, line_spot, false)),
            Some(false),
        ),
        (false, true, Some(hit)) if hit.steps >= 0 && nothing_plays && open => {
            (Some(word(hit.id, pos.unwrap_or(0), true)), None)
        }
        (false, true, hit) if open && hit.as_ref().is_none_or(|h| h.steps < 0) => {
            (None, Some(false))
        }
        _ => (None, None),
    }
}

impl JamService {
    fn evaluate(
        &self,
        conn: &Connection,
        host: &str,
        jam: &JamRow,
        me: &str,
        report: &AppReport,
        now: i64,
    ) -> Result<(Option<JamPlaying>, Option<bool>)> {
        let note = self
            .apps()
            .get(host)
            .filter(|e| e.jam_id == jam.id)
            .and_then(|e| e.apps.get(me).copied());
        if jam.playing.player != me && note != Some(true) {
            return Ok((None, None));
        }
        let secs: Option<f64> = conn
            .prepare_cached(sql::LINE_SECONDS.text())?
            .query_row([jam.playing.song_id], |row| row.get(0))
            .optional()?
            .flatten();
        let duration_ms = secs
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(|s| (s * 1000.0).round() as i64);
        let at = line_at(&jam.playing, now, duration_ms);
        let ahead = i64::from(prefer_ahead(at.1, report));
        let found = conn
            .prepare_cached(sql::FIND.text())?
            .query_row(
                params![jam.playing.song_id, report.track_id, ahead],
                FoundRow::read,
            )
            .optional()?;
        Ok(heard(&jam.playing, now, at, me, note, report, found))
    }

    pub(super) fn open_app(&self, host: &str, jam_id: &str, player: &str) {
        let mut map = self.apps();
        let entry = map.entry(host.to_owned()).or_insert_with(|| HostApps {
            jam_id: jam_id.to_owned(),
            apps: HashMap::new(),
        });
        if entry.jam_id != jam_id {
            entry.jam_id = jam_id.to_owned();
            entry.apps.clear();
        }
        // Cap per-host entries against changing client names.
        if !entry.apps.contains_key(player) && entry.apps.len() >= MAX_HOST_APPS {
            entry.apps.clear();
        }
        entry.apps.insert(player.to_owned(), true);
    }

    fn shut_app(&self, host: &str, jam_id: &str, player: &str) {
        if let Some(open) = self
            .apps()
            .get_mut(host)
            .filter(|e| e.jam_id == jam_id)
            .and_then(|e| e.apps.get_mut(player))
        {
            *open = false;
        }
    }

    pub(super) fn shut_all_apps(&self, host: &str) {
        if let Some(entry) = self.apps().get_mut(host) {
            entry.apps.values_mut().for_each(|open| *open = false);
        }
    }

    /// Consider a `reportPlayback` report from one of `host`'s Subsonic apps.
    pub async fn app_plays(&self, host: &str, client: &str, report: AppReport) -> Result<()> {
        let (jams, user, client_s) = (self.clone(), host.to_owned(), client.to_owned());
        let now = self.clock().now_ms();
        let decided = self
            .db()
            .read("jam.app_plays", move |conn| {
                // One snapshot: the line, its length and the matched song must agree.
                let Some(jam) =
                    jam_of(conn, &Who::Account(user.clone()), now)?.filter(|j| j.me == j.host)
                else {
                    return Ok(None);
                };
                let me = player_id(&client_s);
                let out = jams.evaluate(conn, &user, &jam, &me, &report, now)?;
                Ok::<_, JamError>(Some((jam.id, me, report, out)))
            })
            .await?;
        let Some((jam_id, me, report, (word, note))) = decided else {
            return Ok(());
        };
        if word.is_none() {
            match note {
                Some(true) => self.open_app(host, &jam_id, &me),
                Some(false) => self.shut_app(host, &jam_id, &me),
                None => {}
            }
            return Ok(());
        }
        let (jams, user) = (self.clone(), host.to_owned());
        self.write("jam.app_plays", move |conn, now| {
            let mut jam = match Change::of(conn, &Who::Account(user.clone()), now) {
                Ok(jam) if jam.is_host() => jam,
                Ok(_) | Err(JamError::NotFound) => return Ok(()),
                Err(error) => return Err(error),
            };
            let (word, note) = jams.evaluate(conn, &user, &jam.row, &me, &report, now)?;
            let jam_id = jam.row.id.clone();
            if let Some(word) = word {
                jam.word(word, None)?;
                jam.save(&jams)?;
            }
            if let Some(open) = note {
                let db = jams.db().clone();
                db.on_commit(move || {
                    if open {
                        jams.open_app(&user, &jam_id, &me);
                    } else {
                        jams.shut_app(&user, &jam_id, &me);
                    }
                });
            }
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_id_and_heard_table() {
        let me = player_id("  Feishin ");
        assert_eq!(me, player_id("feishin"));
        assert_eq!(me.len(), 20);
        assert!(is_app_player(&me) && !is_app_player("desk"));
        assert!(me[4..].bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(player_id(""), player_id("compat"));
        assert_ne!(me, player_id("Supersonic"));

        let dur = Some(200_000);
        let t = |secs: i64| 1_000_000 + secs * 1_000;
        let ln = |p: &str, pos: i64, on: bool| JamPlaying {
            player: p.to_owned(),
            song_id: 10,
            position_ms: pos,
            at_ms: 1_000_000,
            is_playing: on,
            fade: None,
            asked: None,
        };
        let r = |playing, position_ms| AppReport {
            track_id: "t".to_owned(),
            position_ms,
            playing,
        };
        let h = |id, steps| Some(FoundRow { id, steps });
        let w = |song_id, position_ms, is_playing, at_ms| {
            Some(JamPlaying {
                player: me.clone(),
                song_id,
                position_ms,
                at_ms,
                is_playing,
                fade: None,
                asked: None,
            })
        };

        #[rustfmt::skip]
        let rows = [
            ("quiet ping",                       ln(&me, 0, true),      t(30),  Some(true),  r(true, Some(32_500)), h(10, 0),  (None, None)),
            ("seek >3s",                         ln(&me, 0, true),      t(30),  Some(true),  r(true, Some(34_000)), h(10, 0),  (w(10, 34_000, true, t(30)), None)),
            ("starting same keeps spot",         ln(&me, 10_000, true), t(30),  Some(true),  r(true, None),         h(10, 0),  (None, None)),
            ("starting ran-out starts at 0",     ln(&me, 0, true),      t(202), Some(true),  r(true, None),         h(10, 0),  (w(10, 0, true, t(202)), None)),
            ("starting new at 0",                ln(&me, 0, true),      t(30),  Some(true),  r(true, None),         h(11, 1),  (w(11, 0, true, t(30)), None)),
            ("steps -1 while mine",              ln(&me, 0, true),      t(5),   Some(true),  r(true, Some(1_000)),  h(9, -1),  (w(9, 1_000, true, t(5)), None)),
            ("mine leaves pauses+shuts",         ln(&me, 10_000, true), t(30),  Some(true),  r(true, Some(0)),      None,      (w(10, 40_000, false, t(30)), Some(false))),
            ("mine leaves paused only shuts",    ln(&me, 40_000, false),t(50),  Some(true),  r(true, Some(0)),      None,      (None, Some(false))),
            ("mine pause",                       ln(&me, 0, true),      t(20),  Some(true),  r(false, Some(20_500)),h(10, 0),  (w(10, 20_500, false, t(20)), None)),
            ("mine pause outside",               ln(&me, 0, true),      t(20),  Some(true),  r(false, Some(5_000)), None,      (None, None)),
            ("open takes paused at 0",           ln("web", 45_000,false),t(20), Some(true),  r(true, None),         h(10, 0),  (w(10, 0, true, t(20)), None)),
            ("cannot take with 1s left",         ln("web", 0, true),    t(199), Some(true),  r(true, None),         h(10, 0),  (None, None)),
            ("takes once over",                  ln("web", 0, true),    t(201), Some(true),  r(true, Some(1_000)),  h(11, 1),  (w(11, 1_000, true, t(201)), None)),
            ("unopened cannot take",             ln("web", 0, false),   t(20),  None,        r(true, Some(0)),      h(10, 0),  (None, None)),
            ("open shuts on non-Jam while page", ln("web", 0, true),    t(20),  Some(true),  r(true, Some(0)),      None,      (None, Some(false))),
            ("open shuts on steps -1 !mine",     ln("web", 0, false),   t(20),  Some(true),  r(true, Some(0)),      h(9, -1),  (None, Some(false))),
            ("unopened non-Jam inserts no note", ln("web", 0, true),    t(20),  None,        r(true, Some(0)),      None,      (None, None)),
            ("pause while shut stays shut",      ln(&me, 0, false),     t(20),  Some(false), r(false, Some(5_000)), h(10, 0),  (None, None)),
            ("restart continues active+opens",   ln(&me, 0, true),      t(50),  None,        r(false, Some(50_000)),h(10, 0),  (w(10, 50_000, false, t(50)), Some(true))),
            ("restart quiet ping records open",  ln(&me, 0, true),      t(30),  None,        r(true, Some(32_500)), h(10, 0),  (None, Some(true))),
            ("restart next song follows at +2s", ln(&me, 0, true),      t(202), None,        r(true, None),         h(11, 1),  (w(11, 0, true, t(202)), Some(true))),
            ("restart never resurrects paused",  ln(&me, 40_000, false),t(50),  None,        r(true, Some(0)),      h(10, 0),  (None, None)),
            ("restart never resurrects +11s",    ln(&me, 0, true),      t(211), None,        r(true, Some(0)),      h(11, 1),  (None, None)),
        ];
        for (why, cur, now, note, rep, found, want) in rows {
            let at = line_at(&cur, now, dur);
            assert_eq!(heard(&cur, now, at, &me, note, &rep, found), want, "{why}");
        }

        let end = ln(&me, 0, true);
        let left = |now, len| line_at(&end, now, len).1;
        assert!(prefer_ahead(left(t(198), dur), &r(true, None)));
        assert!(prefer_ahead(left(t(201), dur), &r(true, Some(2_000))));
        assert!(!prefer_ahead(left(t(198), dur), &r(true, Some(5_000))));
        assert!(!prefer_ahead(left(t(190), dur), &r(true, None)));
        assert!(!prefer_ahead(left(t(198), None), &r(true, None)));
        assert!(!prefer_ahead(left(t(198), dur), &r(false, Some(0))));
    }
}
