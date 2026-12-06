//! Notices sent to people's phones, through ntfy and Discord webhooks,
//! when a request they made reaches the library or fails.
//!
//! **Who gets what.** Each person sets on their profile a topic on the
//! admin's ntfy server, a Discord webhook, or both, and which notices they
//! want ([`store`]). The admin's switch and ntfy server are the
//! `notification_settings` section; while it is off nothing is sent.
//!
//! **Queueing** ([`queue_settled`]). A notice is queued in the transaction
//! that settles its request, one job per person and target (kinds
//! `notify.ntfy` and `notify.discord`), for everyone who asked for the
//! request and wants that notice. Its text is written then, from the
//! request's names. A followed artist's release and an upgrade were
//! nobody's ask and queue nothing. A job is keyed by the request's settle
//! (its generation), so one settle queues one notice per person and
//! target, and a request that settles again (failed, then retried and
//! imported) queues again.
//!
//! **Sending** ([`jobs`]). A job reads the person's targets and the
//! admin's settings when it runs, so a target removed or a notice switched
//! off since it was queued is not sent. A refused token, a deleted webhook
//! or a notice the service refuses fails the job for good; no answer, a
//! server error or a rate limit is tried again, backing off to once an
//! hour, for about a day. A job runs at least once, so a send whose answer
//! was lost is sent again.

pub mod http;
pub mod jobs;
pub(crate) mod sql;
pub mod store;

use std::time::Duration;

use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

use crate::requests::settle::Fulfilled;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::jobs::queue::{JobError, JobKind, JobQueue, KindSpec};

/// First retry delay; each later one doubles, up to [`BACKOFF_CAP`].
pub const BACKOFF_FIRST: Duration = Duration::from_secs(60);
/// Longest retry delay.
pub const BACKOFF_CAP: Duration = Duration::from_secs(3600);
/// Tries per notice: six to reach an hour, then one an hour, about a day.
pub const MAX_ATTEMPTS: u32 = 30;

/// What happened to a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    /// It reached the library.
    Ready,
    /// It failed.
    Failed,
}

droppedneedle_kernel::spelled!(Event {
    Ready => "ready",
    Failed => "failed",
});

/// Where one notice goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// A topic on the admin's ntfy server.
    Ntfy,
    /// A Discord webhook.
    Discord,
}

droppedneedle_kernel::spelled!(Target {
    Ntfy => "ntfy",
    Discord => "discord",
});

impl Target {
    /// The job kind its notices wait as.
    pub const fn kind(self) -> JobKind {
        match self {
            Self::Ntfy => JobKind::new("notify.ntfy"),
            Self::Discord => JobKind::new("notify.discord"),
        }
    }

    /// How its notice jobs run.
    pub const fn spec(self) -> KindSpec {
        KindSpec::new(self.kind())
            .max_attempts(MAX_ATTEMPTS)
            .backoff(BACKOFF_FIRST, BACKOFF_CAP)
            .keep_done(Duration::from_secs(24 * 3600))
    }
}

/// A notice job's payload: who it is for and what it says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoticePayload {
    /// The person it goes to.
    pub user_id: String,
    /// What happened, so a notice switched off since is not sent.
    pub event: Event,
    /// The heading.
    pub title: String,
    /// The line under it.
    pub message: String,
}

/// The heading and line of `event` about `name` by `artist`.
fn text(event: Event, name: &str, artist: &str) -> (String, String) {
    match event {
        Event::Ready => (
            "Ready to play".to_owned(),
            format!("{name} by {artist} is in the library."),
        ),
        Event::Failed => (
            "Request failed".to_owned(),
            format!("{name} by {artist} could not be downloaded."),
        ),
    }
}

/// Queue, in `tx`, the notices about requests a write settled: each of
/// `fulfilled` reached the library and each of `failed` (stored keys)
/// failed.
///
/// # Errors
///
/// The database failed.
pub fn queue_settled(
    queue: &JobQueue,
    tx: &Transaction<'_>,
    fulfilled: &[Fulfilled],
    failed: &[String],
) -> Result<(), DbError> {
    let ready = fulfilled
        .iter()
        .map(|row| (Event::Ready, row.stored_key.as_str()));
    let failed = failed.iter().map(|key| (Event::Failed, key.as_str()));
    for (event, key) in ready.chain(failed) {
        queue_one(queue, tx, event, key)?;
    }
    Ok(())
}

/// Queue one settled request's notices for everyone who asked for it and
/// wants `event`.
fn queue_one(
    queue: &JobQueue,
    tx: &Transaction<'_>,
    event: Event,
    key: &str,
) -> Result<(), DbError> {
    let request = tx
        .prepare_cached(sql::REQUEST_NAMES.text())?
        .query_row(params![key], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .optional()?;
    let Some((name, artist, generation)) = request else {
        return Ok(());
    };
    let (title, message) = text(event, &name, &artist);
    let mut statement = tx.prepare_cached(sql::WANTING.text())?;
    let wanting = statement
        .query_map(params![key, event], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, bool>(1)?,
                row.get::<_, bool>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (user_id, ntfy, discord) in wanting {
        let job_key = format!("{}:{key}:{generation}:{user_id}", event.as_str());
        let payload = NoticePayload {
            user_id,
            event,
            title: title.clone(),
            message: message.clone(),
        };
        for (target, set) in [(Target::Ntfy, ntfy), (Target::Discord, discord)] {
            if !set {
                continue;
            }
            match queue.enqueue(tx, target.kind(), &job_key, &payload) {
                Ok(_) => {}
                Err(JobError::Db(error)) => return Err(error),
                // A key or payload out of bounds never fails the settle.
                Err(error) => {
                    tracing::warn!(%error, target = target.as_str(), "a notice was not queued");
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Event, text};

    #[test]
    fn a_notice_names_the_request_and_its_artist() {
        assert_eq!(
            text(Event::Ready, "Album", "Artist"),
            (
                "Ready to play".to_owned(),
                "Album by Artist is in the library.".to_owned()
            )
        );
        assert_eq!(
            text(Event::Failed, "Song", "Artist").1,
            "Song by Artist could not be downloaded."
        );
    }
}
