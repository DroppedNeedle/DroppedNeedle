use super::*;

#[cfg(test)]
mod shuffle_seed_tests {
    use super::*;

    #[test]
    fn seed_map_stays_capped() {
        let seeds = ShuffleSeeds::default();
        for caller in 0..ShuffleSeeds::CAP + 10 {
            seeds.tracks(&caller.to_string(), &TrackQuery::default(), 0);
        }
        let held = seeds
            .seeds
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len();
        assert_eq!(held, ShuffleSeeds::CAP);
    }
}

#[cfg(test)]
mod tagged_song_count_tests {
    use super::{DiscTotals, tagged_song_count};

    fn disc(disc: u32, total_tracks: Option<u32>, total_discs: Option<u32>) -> DiscTotals {
        DiscTotals {
            disc,
            total_tracks,
            total_discs,
        }
    }

    /// The tagged song count adds each disc's total, and is unknown while a
    /// disc in the run has no files or no total. A disc numbered zero is
    /// the first.
    #[test]
    fn tagged_song_count_follows_the_discs() {
        let cases: [(&str, Vec<DiscTotals>, Option<u32>); 12] = [
            ("one disc", vec![disc(1, Some(12), None)], Some(12)),
            (
                "one disc of one",
                vec![disc(1, Some(12), Some(1))],
                Some(12),
            ),
            (
                "two discs",
                vec![disc(1, Some(12), Some(2)), disc(2, Some(9), Some(2))],
                Some(21),
            ),
            (
                "two discs, count untold",
                vec![disc(1, Some(12), None), disc(2, Some(9), None)],
                Some(21),
            ),
            (
                "the second disc has no files",
                vec![disc(1, Some(12), Some(2))],
                None,
            ),
            (
                "the first disc has no files",
                vec![disc(2, Some(9), Some(2))],
                None,
            ),
            (
                "a gap",
                vec![disc(1, Some(12), None), disc(3, Some(10), None)],
                None,
            ),
            (
                "a disc without a total",
                vec![disc(1, Some(12), Some(2)), disc(2, None, Some(2))],
                None,
            ),
            ("no total", vec![disc(1, None, None)], None),
            ("no discs", vec![], None),
            ("disc zero", vec![disc(0, Some(7), None)], Some(7)),
            (
                "disc zero split",
                vec![disc(0, None, None), disc(1, Some(7), None)],
                Some(7),
            ),
        ];
        for (case, discs, want) in cases {
            assert_eq!(tagged_song_count(&discs), want, "{case}");
        }
    }
}
