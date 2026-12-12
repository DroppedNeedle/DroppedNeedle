//! The Jam's order after its host's app saved its play queue.
//!
//! The app saves its whole queue, which is the Jam as the app last read it
//! with the app's own changes on top. The app's changes apply only to the
//! songs it has seen: a seen song missing from the save was taken out, a
//! song the save holds that the app never saw was added, and the seen
//! songs keep the save's order. A seen song someone else took out since
//! stays out. Songs others added since the app's read, and songs waiting
//! for the host's OK, stay, each after the song it followed.

/// A song of a Jam: its place and its library track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Item {
    pub item_id: i64,
    pub track_id: String,
}

/// One place in the merged order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Slot {
    /// A song the Jam has.
    Kept(i64),
    /// A library track the app added.
    New(String),
}

/// What became of one of the save's entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Entry {
    /// It is the song at this place in the merged order.
    At(usize),
    /// It is this seen song, which someone else took out since.
    Gone(Item),
}

/// What a save does to the Jam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Merged {
    /// Every song in its new order.
    pub order: Vec<Slot>,
    /// The songs the app took out.
    pub removed: Vec<i64>,
    /// The save's entries, each as it came out.
    pub entries: Vec<Entry>,
}

/// Merges `saved` (the app's track ids, in order) into `jam` (every song of
/// the Jam, in order), given `seen`, the songs the app holds from its last
/// read or save.
pub(super) fn merge(jam: &[Item], seen: &[Item], saved: &[String]) -> Merged {
    let in_jam = |item_id: i64| jam.iter().any(|item| item.item_id == item_id);
    // Each entry is the first seen song of its track not matched yet, else
    // new; matching repeats in order keeps a track queued twice apart.
    let mut matched = vec![false; seen.len()];
    let mut order = Vec::new();
    let mut entries = Vec::with_capacity(saved.len());
    for track_id in saved {
        let found = seen
            .iter()
            .enumerate()
            .position(|(index, item)| !matched[index] && item.track_id == *track_id);
        let slot = match found {
            Some(index) => {
                matched[index] = true;
                let item = &seen[index];
                if !in_jam(item.item_id) {
                    entries.push(Entry::Gone(item.clone()));
                    continue;
                }
                Slot::Kept(item.item_id)
            }
            None => Slot::New(track_id.clone()),
        };
        order.push(slot);
        entries.push(Entry::At(order.len() - 1));
    }
    let removed: Vec<i64> = seen
        .iter()
        .zip(&matched)
        .filter(|(item, matched)| !**matched && in_jam(item.item_id))
        .map(|(item, _)| item.item_id)
        .collect();
    let was_seen = |item_id: i64| seen.iter().any(|item| item.item_id == item_id);

    // Each song the app never saw goes back after the song it followed in
    // the Jam among those that stay (the start when none).
    let mut after: Option<i64> = None;
    let mut run = 0;
    for item in jam {
        if was_seen(item.item_id) {
            if !removed.contains(&item.item_id) {
                after = Some(item.item_id);
                run = 0;
            }
            continue;
        }
        let anchor = after
            .and_then(|id| order.iter().position(|slot| *slot == Slot::Kept(id)))
            .map_or(0, |index| index + 1);
        let at = anchor + run;
        order.insert(at, Slot::Kept(item.item_id));
        for entry in &mut entries {
            if let Entry::At(place) = entry
                && *place >= at
            {
                *place += 1;
            }
        }
        run += 1;
    }
    Merged {
        order,
        removed,
        entries,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(list: &[(i64, &str)]) -> Vec<Item> {
        list.iter()
            .map(|(item_id, track_id)| Item {
                item_id: *item_id,
                track_id: (*track_id).to_owned(),
            })
            .collect()
    }

    fn tracks(list: &[&str]) -> Vec<String> {
        list.iter().map(|track| (*track).to_owned()).collect()
    }

    #[test]
    fn the_apps_reorder_add_and_removal_apply_and_others_songs_stay_where_they_were() {
        let seen = items(&[(1, "a"), (2, "b"), (3, "c")]);
        // Since the app's read, a member added "x" after "b".
        let jam = items(&[(1, "a"), (2, "b"), (9, "x"), (3, "c")]);
        // The app moved "c" up, took "b" out and added "d".
        let merged = merge(&jam, &seen, &tracks(&["a", "c", "d"]));
        assert_eq!(merged.removed, vec![2]);
        assert_eq!(
            merged.order,
            vec![
                Slot::Kept(1),
                Slot::Kept(9),
                Slot::Kept(3),
                Slot::New("d".to_owned())
            ],
            "x followed b, which went, so it stays after a"
        );
        assert_eq!(
            merged.entries,
            vec![Entry::At(0), Entry::At(2), Entry::At(3)]
        );
    }

    #[test]
    fn a_save_with_nothing_changed_leaves_the_order() {
        let jam = items(&[(1, "a"), (2, "b")]);
        let merged = merge(&jam, &jam, &tracks(&["a", "b"]));
        assert_eq!(merged.order, vec![Slot::Kept(1), Slot::Kept(2)]);
        assert!(merged.removed.is_empty());
    }

    #[test]
    fn a_track_twice_matches_each_seen_song_once_in_order() {
        let jam = items(&[(1, "a"), (2, "b"), (3, "a")]);
        let merged = merge(&jam, &jam, &tracks(&["a", "a", "b"]));
        assert_eq!(
            merged.order,
            vec![Slot::Kept(1), Slot::Kept(3), Slot::Kept(2)]
        );
        assert!(merged.removed.is_empty());
    }

    #[test]
    fn a_song_someone_removed_since_the_read_is_not_brought_back() {
        let seen = items(&[(1, "a"), (2, "b")]);
        let jam = items(&[(1, "a")]);
        let merged = merge(&jam, &seen, &tracks(&["a", "b"]));
        assert_eq!(merged.order, vec![Slot::Kept(1)]);
        assert_eq!(
            merged.entries,
            vec![Entry::At(0), Entry::Gone(seen[1].clone())],
            "the app still holds it, and its next save must not bring it back either"
        );
        assert!(merged.removed.is_empty());
    }
}
