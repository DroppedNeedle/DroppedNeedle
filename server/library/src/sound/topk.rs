//! Bounded top-K max-heap helper used by [`super::SoundIndex`] nearest-neighbour
//! queries.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use super::models::SoundTrack;

/// Entry held in a bounded max-heap (largest `rank_dist` at the root so the
/// worst candidate is evicted in O(log K)).
#[derive(Clone, Copy)]
pub(super) struct TopKEntry {
    pub(super) rank_dist: f32,
    pub(super) raw_dist: f32,
    pub(super) at: usize,
}

impl PartialEq for TopKEntry {
    fn eq(&self, other: &Self) -> bool {
        self.at == other.at
            && self.rank_dist.to_bits() == other.rank_dist.to_bits()
            && self.raw_dist.to_bits() == other.raw_dist.to_bits()
    }
}

impl Eq for TopKEntry {}

impl PartialOrd for TopKEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TopKEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        self.rank_dist
            .total_cmp(&other.rank_dist)
            .then_with(|| self.raw_dist.total_cmp(&other.raw_dist))
            .then_with(|| self.at.cmp(&other.at))
    }
}

#[inline]
pub(super) fn push_bounded_topk(
    heap: &mut BinaryHeap<TopKEntry>,
    entry: TopKEntry,
    cap: usize,
    tracks: &[SoundTrack],
) {
    if cap == 0 {
        return;
    }
    if heap.len() < cap {
        heap.push(entry);
    } else if let Some(&worst) = heap.peek() {
        let better = entry
            .rank_dist
            .total_cmp(&worst.rank_dist)
            .then_with(|| entry.raw_dist.total_cmp(&worst.raw_dist))
            .then_with(|| tracks[entry.at].track_id.cmp(&tracks[worst.at].track_id))
            == Ordering::Less;
        if better {
            let _ = heap.pop();
            heap.push(entry);
        }
    }
}
