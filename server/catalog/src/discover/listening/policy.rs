//! Which listening service answers, per user and per ListenBrainz health.
//!
//! Every Discover feature asks [`SourcePolicy`] instead of deciding on its
//! own, so the queue, the page, home, radio and the charts choose the same
//! way.

use super::rows::{ListenSource, UserMusic};

/// One user's accounts plus ListenBrainz's health, read once per build or
/// request.
#[derive(Debug, Clone)]
pub struct SourcePolicy {
    user: UserMusic,
    popularity_down: bool,
}

impl SourcePolicy {
    /// The policy for `user` while ListenBrainz popularity reads are down
    /// (`popularity_down`) or up.
    pub fn new(user: UserMusic, popularity_down: bool) -> Self {
        Self {
            user,
            popularity_down,
        }
    }

    /// The user's accounts.
    pub fn user(&self) -> &UserMusic {
        &self.user
    }

    /// Whether the user has linked a ListenBrainz account.
    pub fn ready(&self, source: ListenSource) -> bool {
        match source {
            ListenSource::Listenbrainz => self.user.listenbrainz.is_some(),
        }
    }

    /// The listening service that answers: always ListenBrainz.
    pub fn asked(&self, _asked: ListenSource) -> ListenSource {
        ListenSource::Listenbrainz
    }

    /// Whose listening a build follows: ListenBrainz.
    pub fn listening(&self) -> ListenSource {
        ListenSource::Listenbrainz
    }

    /// Whether ListenBrainz refuses popularity reads right now.
    pub fn popularity_down(&self) -> bool {
        self.popularity_down
    }
}
