//! Bounded speaker queue state and play-count deduplication.
//!
//! Caps queue size per session ([`MAX_QUEUE_TRACKS`] = 900), total queued
//! tracks across all active sessions ([`MAX_GLOBAL_QUEUED_TRACKS`] = 16,384),
//! and per-session scrobble deduplication memory ([`BoundedCountedSet`] = 1,024).

use std::collections::{HashSet, VecDeque};

use super::transport::SpeakerTrack;

/// Maximum tracks held in one speaker session queue.
pub const MAX_QUEUE_TRACKS: usize = 900;

/// Maximum total queued tracks across all active speaker sessions globally.
pub const MAX_GLOBAL_QUEUED_TRACKS: usize = 16_384;

/// Maximum counted `item_id`s retained per session for scrobble deduplication.
pub const MAX_COUNTED_ITEMS: usize = 1_024;

/// FIFO-bounded set preventing unbounded memory growth during long sessions.
#[derive(Debug, Clone)]
pub struct BoundedCountedSet {
    cap: usize,
    order: VecDeque<String>,
    items: HashSet<String>,
}

impl Default for BoundedCountedSet {
    fn default() -> Self {
        Self::with_capacity(MAX_COUNTED_ITEMS)
    }
}

impl BoundedCountedSet {
    /// Create a set bounded to at most `cap` entries.
    #[must_use]
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            order: VecDeque::new(),
            items: HashSet::new(),
        }
    }

    /// Insert `item_id`. Returns `true` if it was not already present.
    pub fn insert(&mut self, item_id: String) -> bool {
        if self.items.contains(&item_id) {
            return false;
        }
        while self.order.len() >= self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.items.remove(&oldest);
            }
        }
        self.order.push_back(item_id.clone());
        self.items.insert(item_id);
        true
    }

    /// Number of entries currently tracked.
    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// True when no entries are tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Bounded per-session queue state.
#[derive(Debug, Clone)]
pub struct QueueState {
    /// Ordered queued tracks (capped at [`MAX_QUEUE_TRACKS`]).
    pub tracks: Vec<SpeakerTrack>,
    /// Zero-based index of the currently playing track.
    pub current_index: usize,
    /// Monotonic version incremented on every queue mutation.
    pub version: u64,
    /// Track slots whose play has already been recorded.
    pub counted: BoundedCountedSet,
}

impl QueueState {
    /// Construct a new queue starting at `start_index`.
    #[must_use]
    pub fn new(mut tracks: Vec<SpeakerTrack>, start_index: usize) -> Self {
        if tracks.len() > MAX_QUEUE_TRACKS {
            tracks.truncate(MAX_QUEUE_TRACKS);
        }
        let current_index = if tracks.is_empty() {
            0
        } else {
            start_index.min(tracks.len() - 1)
        };
        Self {
            tracks,
            current_index,
            version: 1,
            counted: BoundedCountedSet::default(),
        }
    }

    /// Currently active track, if any.
    #[must_use]
    pub fn current(&self) -> Option<&SpeakerTrack> {
        self.tracks.get(self.current_index)
    }

    /// Next track after `current_index`, for lookahead prefetching.
    #[must_use]
    pub fn next_track(&self) -> Option<&SpeakerTrack> {
        self.tracks.get(self.current_index.saturating_add(1))
    }

    /// Find a queued track by its slot `item_id`.
    #[must_use]
    pub fn find_item(&self, item_id: &str) -> Option<&SpeakerTrack> {
        self.tracks.iter().find(|t| t.item_id == item_id)
    }

    /// Mark `item_id` as counted ONLY if it exists in this session's queue and
    /// has not already been counted.
    pub fn mark_counted(&mut self, item_id: &str) -> bool {
        if !self.tracks.iter().any(|t| t.item_id == item_id) {
            return false;
        }
        self.counted.insert(item_id.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_track(i: usize) -> SpeakerTrack {
        SpeakerTrack {
            item_id: format!("slot-{i}"),
            track_id: format!("track-{i}"),
            title: format!("Song {i}"),
            artist_name: "Artist".to_owned(),
            album_id: "alb-1".to_owned(),
            album_title: "Album".to_owned(),
            duration_ms: 180_000,
            format: "flac".to_owned(),
            codec: "flac".to_owned(),
            sample_rate: Some(44_100),
            bit_depth: Some(16),
            channels: Some(2),
            bit_rate: None,
            cover_available: true,
            converted: false,
            target_rate: 44_100,
            target_bits: 16,
        }
    }

    #[test]
    fn bounded_counted_set_caps_at_limit_and_evicts_fifo() {
        let mut set = BoundedCountedSet::with_capacity(MAX_COUNTED_ITEMS);
        for i in 0..(MAX_COUNTED_ITEMS + 200) {
            assert!(set.insert(format!("item-{i}")));
        }
        assert_eq!(set.len(), MAX_COUNTED_ITEMS);
        // Recent item is still deduplicated.
        assert!(!set.insert(format!("item-{}", MAX_COUNTED_ITEMS + 199)));
        // Oldest evicted item can be inserted again without growing past cap.
        assert!(set.insert("item-0".to_owned()));
        assert_eq!(set.len(), MAX_COUNTED_ITEMS);
    }

    #[test]
    fn queue_mark_counted_ignores_unknown_items_and_truncates_at_max() {
        let tracks: Vec<_> = (0..(MAX_QUEUE_TRACKS + 50)).map(sample_track).collect();
        let mut q = QueueState::new(tracks, 0);
        assert_eq!(q.tracks.len(), MAX_QUEUE_TRACKS);
        assert!(!q.mark_counted("not-in-queue"));
        assert!(q.mark_counted("slot-0"));
        assert!(!q.mark_counted("slot-0"));
    }
}
