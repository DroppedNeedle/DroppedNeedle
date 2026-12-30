//! Supervised speaker background loop: active-session polling, TTL sweep,
//! and instant user-deletion revocation.
//!
//! Idle discipline: when no speaker session is active, this loop performs
//! ZERO timers, ZERO network calls, ZERO SQLite reads, and ZERO CPU - it
//! sleeps on `activity_notify` + `user_deleted_rx` + `stop`.

use std::time::Duration;

use droppedneedle_kernel::jobs::CancellationToken;

use crate::speakers::SpeakerService;

/// Supervisor job name for speaker session polling and housekeeping.
pub const JOB_NAME: &str = "compat-speakers";

/// Poll cadence while at least one local speaker session is actively playing.
const PLAYING_POLL: Duration = Duration::from_secs(2);

/// Poll cadence while local speaker sessions exist but are all paused.
const PAUSED_POLL: Duration = Duration::from_secs(10);

/// Run the supervised speaker loop until `stop` is cancelled.
pub async fn run(service: SpeakerService, stop: CancellationToken) {
    let mut user_deleted = service.events().subscribe_user_deleted();
    let notify = service.activity_notify();

    loop {
        if stop.is_cancelled() {
            return;
        }
        service.sweep_expired().await;

        let next_wait = service.next_poll_interval().await;
        match next_wait {
            None => {
                // Zero active sessions: sleep with zero timers until a session
                // starts, a user is deleted, or the server stops.
                tokio::select! {
                    biased;
                    () = stop.cancelled() => return,
                    deleted = user_deleted.recv() => {
                        if let Ok(user_id) = deleted {
                            service.revoke_user(&user_id).await;
                        }
                    }
                    () = notify.notified() => {}
                }
            }
            Some(playing_any) => {
                let wait = if playing_any {
                    PLAYING_POLL
                } else {
                    PAUSED_POLL
                };
                tokio::select! {
                    biased;
                    () = stop.cancelled() => return,
                    deleted = user_deleted.recv() => {
                        if let Ok(user_id) = deleted {
                            service.revoke_user(&user_id).await;
                        }
                    }
                    () = notify.notified() => {}
                    () = tokio::time::sleep(wait) => {
                        service.poll_local_sessions().await;
                    }
                }
            }
        }
    }
}
