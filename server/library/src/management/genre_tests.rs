use super::*;
use crate::matching::Genre;
use droppedneedle_kernel::runtime_config::sections::GenreAlias;

fn release(genres: &[(&str, u32)]) -> Release {
    Release {
        genres: genres
            .iter()
            .map(|(name, count)| Genre {
                name: (*name).to_owned(),
                count: Some(*count),
            })
            .collect(),
        ..Release::default()
    }
}

fn settings(mode: GenreMode, sources: Vec<GenreSource>) -> GenreManagementSettings {
    GenreManagementSettings {
        mode,
        sources,
        ..GenreManagementSettings::default()
    }
}

/// `project` per mode, source and list: MusicBrainz genres are
/// canonicalized and capped, a source that did not answer keeps the
/// file's genres verbatim, Fill missing leaves existing genres alone,
/// Merge keeps existing genres as written and appends new provider
/// genres, and the deny list filters provider candidates.
#[test]
fn genres_follow_mode_sources_and_lists() {
    let replace = || settings(GenreMode::Replace, vec![GenreSource::Musicbrainz]);
    let capped = GenreManagementSettings {
        maximum_count: 2,
        ..replace()
    };
    let deferring = settings(
        GenreMode::Replace,
        vec![GenreSource::Musicbrainz, GenreSource::Listenbrainz],
    );
    let fill = settings(GenreMode::FillMissing, vec![GenreSource::Musicbrainz]);
    let merge = settings(GenreMode::Merge, vec![GenreSource::Musicbrainz]);
    let denying = GenreManagementSettings {
        denylist: vec!["Rock".to_owned()],
        ..replace()
    };
    let alias = |source: &str, target: &str| GenreAlias {
        source: source.to_owned(),
        target: target.to_owned(),
        targets: Vec::new(),
    };
    // "Rap" is not in the vocabulary; "metal" is.
    let collapsing = GenreManagementSettings {
        aliases: vec![
            alias("pop rap", "Rap"),
            alias("trap", "Rap"),
            alias("viking metal", "Metal"),
        ],
        allowlist: vec!["rap".to_owned(), "metal".to_owned()],
        ..replace()
    };
    #[allow(clippy::type_complexity)]
    let cases: [(
        &str,
        &GenreManagementSettings,
        &[(&str, u32)],
        &[&str],
        &[&str],
        Option<&[&str]>,
        Option<bool>,
    ); 7] = [
        (
            "canonicalized and capped",
            &capped,
            &[("alt rock", 3), ("Shoegaze", 2), ("jazz", 1)],
            &["Pop"],
            &["alternative rock", "shoegaze"],
            None,
            Some(false),
        ),
        (
            "a deferred source",
            &deferring,
            &[("rock", 3)],
            &["Pop"],
            &["Pop"],
            Some(&["listenbrainz"]),
            Some(true),
        ),
        (
            "fill missing, file has genres",
            &fill,
            &[("rock", 3)],
            &["Jazz"],
            &["Jazz"],
            None,
            Some(true),
        ),
        (
            "fill missing, file has none",
            &fill,
            &[("rock", 3)],
            &[],
            &["rock"],
            None,
            Some(false),
        ),
        (
            "merge",
            &merge,
            &[("rock", 3)],
            &["Jazz"],
            &["Jazz", "rock"],
            None,
            Some(false),
        ),
        (
            "deny list",
            &denying,
            &[("rock", 3), ("jazz", 2)],
            &[],
            &["jazz"],
            None,
            None,
        ),
        (
            "aliases collapse onto the target's own spelling",
            &collapsing,
            &[
                ("pop rap", 4),
                ("trap", 3),
                ("viking metal", 2),
                ("jazz", 1),
            ],
            &[],
            &["Rap", "metal"],
            None,
            None,
        ),
    ];
    for (label, settings, genres, existing, expected, deferred, preserved) in cases {
        let existing: Vec<String> = existing.iter().map(|name| (*name).to_owned()).collect();
        let projection = project(
            settings,
            &release(genres),
            &RemoteGenres::default(),
            &existing,
        );
        assert_eq!(projection.genres, expected, "{label}");
        if let Some(deferred) = deferred {
            assert_eq!(projection.deferred, deferred, "{label}");
        }
        if let Some(preserved) = preserved {
            assert_eq!(projection.preserved_existing, preserved, "{label}");
        }
    }
}

/// A source the admin switched off is not a source: it neither defers
/// nor keeps the file's genres, and the others answer. One that could
/// not be reached still defers, and the file keeps its genres verbatim.
#[test]
fn a_switched_off_source_is_left_out_but_an_unreachable_one_defers() {
    let sources = settings(
        GenreMode::Replace,
        vec![GenreSource::Musicbrainz, GenreSource::Listenbrainz],
    );
    let existing = vec!["Pop".to_owned()];
    let answer = |listenbrainz| {
        project(
            &sources,
            &release(&[("rock", 3)]),
            &RemoteGenres { listenbrainz },
            &existing,
        )
    };
    let off = answer(SourceGenres::Off);
    assert_eq!(off.genres, ["rock"]);
    assert!(off.deferred.is_empty(), "switched off defers nothing");
    assert!(!off.preserved_existing);
    let unreachable = answer(SourceGenres::Unanswered);
    assert_eq!(unreachable.genres, ["Pop"]);
    assert_eq!(unreachable.deferred, ["listenbrainz"]);
    assert!(unreachable.preserved_existing);
}

/// Fill missing leaves any file with non-blank genres untouched:
/// spelling, count, denylist/allowlist, and unreachable remote sources
/// never rewrite, truncate, or defer it. Blank-only values count as
/// missing and are filled from providers.
#[test]
fn fill_missing_keeps_existing_genres_untouched() {
    let base = GenreManagementSettings {
        mode: GenreMode::FillMissing,
        sources: vec![GenreSource::Musicbrainz, GenreSource::Listenbrainz],
        canonicalize: false,
        maximum_count: 1,
        denylist: vec!["Progressive Rock".to_owned()],
        allowlist: vec!["jazz".to_owned()],
        ..GenreManagementSettings::default()
    };
    let existing = vec!["Progressive Rock".to_owned(), "Art Rock".to_owned()];
    let kept = project(
        &base,
        &release(&[("jazz", 3)]),
        &RemoteGenres::default(),
        &existing,
    );
    assert_eq!(kept.genres, existing);
    assert!(kept.deferred.is_empty());
    assert!(kept.preserved_existing);

    let blank_only = vec!["   ".to_owned()];
    let filled = project(
        &base,
        &release(&[("jazz", 3)]),
        &RemoteGenres {
            listenbrainz: SourceGenres::Off,
        },
        &blank_only,
    );
    assert_eq!(filled.genres, ["jazz"]);
    assert!(!filled.preserved_existing);
}

/// Replace keeps the file's spelling verbatim when no provider returns
/// any matching candidate.
#[test]
fn replace_empty_provider_preserves_existing_verbatim() {
    let replace = settings(GenreMode::Replace, vec![GenreSource::Musicbrainz]);
    let existing = vec!["Pop".to_owned()];
    let projection = project(&replace, &release(&[]), &RemoteGenres::default(), &existing);
    assert_eq!(projection.genres, ["Pop"]);
    assert!(projection.preserved_existing);
}

/// Merge keeps the file's existing genres in their written spelling and
/// order (never truncating past `maximum_count`), deduplicates provider
/// tags against them through aliases and folding, and appends normalized
/// new provider genres up to `maximum_count`.
#[test]
fn merge_keeps_existing_verbatim_and_appends_normalized_provider_genres() {
    let merge = settings(GenreMode::Merge, vec![GenreSource::Musicbrainz]);
    let overlap = project(
        &merge,
        &release(&[("progressive rock", 3), ("art rock", 2)]),
        &RemoteGenres::default(),
        &["Progressive Rock".to_owned()],
    );
    assert_eq!(overlap.genres, ["Progressive Rock", "art rock"]);
    assert!(!overlap.preserved_existing);

    let only_overlap = project(
        &merge,
        &release(&[("progressive rock", 3)]),
        &RemoteGenres::default(),
        &["Progressive Rock".to_owned()],
    );
    assert_eq!(only_overlap.genres, ["Progressive Rock"]);
    assert!(only_overlap.preserved_existing);

    let aliased = GenreManagementSettings {
        mode: GenreMode::Merge,
        sources: vec![GenreSource::Musicbrainz],
        canonicalize: true,
        aliases: vec![GenreAlias {
            source: "prog".to_owned(),
            target: "progressive rock".to_owned(),
            targets: Vec::new(),
        }],
        preferred_casing: vec!["PROG ROCK".to_owned(), "Alternative Rock".to_owned()],
        ..GenreManagementSettings::default()
    };
    let merged_alias = project(
        &aliased,
        &release(&[("prog", 4), ("alt rock", 3)]),
        &RemoteGenres::default(),
        &["Progressive Rock".to_owned()],
    );
    assert_eq!(
        merged_alias.genres,
        ["Progressive Rock", "Alternative Rock"]
    );
    assert!(!merged_alias.preserved_existing);

    let capped = GenreManagementSettings {
        mode: GenreMode::Merge,
        sources: vec![GenreSource::Musicbrainz],
        maximum_count: 1,
        ..GenreManagementSettings::default()
    };
    let kept_over_cap = project(
        &capped,
        &release(&[("jazz", 3)]),
        &RemoteGenres::default(),
        &["Rock".to_owned(), "Pop".to_owned()],
    );
    assert_eq!(kept_over_cap.genres, ["Rock", "Pop"]);
    assert!(kept_over_cap.preserved_existing);
}

/// Merge does not defer remote sources it never needs to consult because
/// the file already met or reached `maximum_count`.
#[test]
fn merge_skips_deferring_unvisited_remote_sources_once_cap_is_reached() {
    let at_cap = GenreManagementSettings {
        mode: GenreMode::Merge,
        sources: vec![GenreSource::Musicbrainz, GenreSource::Listenbrainz],
        maximum_count: 1,
        ..GenreManagementSettings::default()
    };
    let over_cap = project(
        &at_cap,
        &release(&[("jazz", 3)]),
        &RemoteGenres::default(),
        &["Rock".to_owned(), "Pop".to_owned()],
    );
    assert_eq!(over_cap.genres, ["Rock", "Pop"]);
    assert!(over_cap.deferred.is_empty());
    assert!(over_cap.preserved_existing);

    let filled_before_remote = GenreManagementSettings {
        mode: GenreMode::Merge,
        sources: vec![GenreSource::Musicbrainz, GenreSource::Listenbrainz],
        maximum_count: 2,
        ..GenreManagementSettings::default()
    };
    let filled = project(
        &filled_before_remote,
        &release(&[("jazz", 3)]),
        &RemoteGenres::default(),
        &["Rock".to_owned()],
    );
    assert_eq!(filled.genres, ["Rock", "jazz"]);
    assert!(filled.deferred.is_empty());
    assert!(!filled.preserved_existing);
}

/// Multi-target aliases, loose punctuation folding, opt-in hierarchy
/// rollup, smart TitleCase, DAG cycle/cap guard, `preview_list` limit
/// overflow reporting, and `only_local_answer` with `ExistingLocal`.
#[test]
fn multi_target_loose_folding_and_hierarchy_rollup() {
    // 1. 1-to-many ordered alias + loose punctuation folding + TitleCase.
    let multi = GenreManagementSettings {
        mode: GenreMode::Replace,
        sources: vec![GenreSource::ExistingLocal],
        casing: GenreCasing::TitleCase,
        maximum_count: 5,
        aliases: vec![GenreAlias {
            source: "Pop Rock".to_owned(),
            target: "Rock".to_owned(),
            targets: vec!["Rock".to_owned(), "Pop Rock".to_owned()],
        }],
        ..GenreManagementSettings::default()
    };
    let proj = project(
        &multi,
        &release(&[]),
        &RemoteGenres::default(),
        &[
            "Pop/Rock".to_owned(),
            "hip-hop".to_owned(),
            "rnb".to_owned(),
        ],
    );
    assert_eq!(proj.genres, ["Rock", "Pop Rock", "Hip Hop", "R&B"]);

    // 1b. Loose/compact self-retention (`Pop-Rock -> ["Rock", "Pop Rock"]` and
    // `broad_canonical` pack on `hip-hop` / `Hip Hop` / `r & b` / `R&B`).
    let loose_self = GenreManagementSettings {
        mode: GenreMode::Replace,
        sources: vec![GenreSource::ExistingLocal],
        casing: GenreCasing::TitleCase,
        aliases: vec![GenreAlias {
            source: "Pop-Rock".to_owned(),
            target: "Rock".to_owned(),
            targets: vec!["Rock".to_owned(), "Pop Rock".to_owned()],
        }],
        ..GenreManagementSettings::default()
    };
    let loose_proj = project(
        &loose_self,
        &release(&[]),
        &RemoteGenres::default(),
        &["Pop-Rock".to_owned()],
    );
    assert_eq!(loose_proj.genres, ["Rock", "Pop Rock"]);

    let broad_pack = crate::management::genre_starters::starter_packs()
        .into_iter()
        .find(|p| p.id == "broad_canonical")
        .expect("broad_canonical starter");
    let broad_settings = GenreManagementSettings {
        mode: GenreMode::Replace,
        sources: vec![GenreSource::ExistingLocal],
        collapse_subgenres: broad_pack.collapse_subgenres,
        casing: broad_pack.casing,
        maximum_count: broad_pack.maximum_count,
        aliases: broad_pack.aliases,
        denylist: broad_pack.denylist,
        allowlist: broad_pack.allowlist,
        preferred_casing: broad_pack.preferred_casing,
        ..GenreManagementSettings::default()
    };
    for (input, expected) in [
        ("hip-hop", "Hip Hop"),
        ("Hip Hop", "Hip Hop"),
        ("r & b", "R&B"),
        ("R&B", "R&B"),
    ] {
        let p = project(
            &broad_settings,
            &release(&[]),
            &RemoteGenres::default(),
            &[input.to_owned()],
        );
        assert_eq!(p.genres, [expected], "broad_canonical on {input}");
    }

    // 1c. PreserveInput keeps vocabulary canonicalization / loose matches while
    // preserving input casing when identity is unchanged.
    let preserve = GenreManagementSettings {
        mode: GenreMode::Replace,
        sources: vec![GenreSource::ExistingLocal],
        casing: GenreCasing::PreserveInput,
        ..GenreManagementSettings::default()
    };
    let preserved = project(
        &preserve,
        &release(&[]),
        &RemoteGenres::default(),
        &[
            "alt rock".to_owned(),
            "Pop/Rock".to_owned(),
            "My Custom Tag".to_owned(),
        ],
    );
    assert_eq!(
        preserved.genres,
        ["alternative rock", "pop rock", "My Custom Tag"]
    );

    // 2. Opt-in hierarchy rollup (`collapse_subgenres: true`), stopping at allowlist.
    let rollup = GenreManagementSettings {
        mode: GenreMode::Replace,
        sources: vec![GenreSource::Musicbrainz],
        collapse_subgenres: true,
        casing: GenreCasing::TitleCase,
        ..GenreManagementSettings::default()
    };
    let rolled = project(
        &rollup,
        &release(&[("atmospheric black metal", 3), ("dream pop", 2)]),
        &RemoteGenres::default(),
        &[],
    );
    assert_eq!(rolled.genres, ["Metal", "Pop"]);

    let rollup_allow = GenreManagementSettings {
        allowlist: vec!["black metal".to_owned(), "pop".to_owned()],
        ..rollup.clone()
    };
    let rolled_allow = project(
        &rollup_allow,
        &release(&[("atmospheric black metal", 3), ("dream pop", 2)]),
        &RemoteGenres::default(),
        &[],
    );
    assert_eq!(rolled_allow.genres, ["Black Metal", "Pop"]);

    // 3. Chained alias cycle / fanout terminates safely within 64-visit budget.
    let cyclic = GenreManagementSettings {
        mode: GenreMode::Replace,
        sources: vec![GenreSource::Musicbrainz],
        aliases: vec![
            GenreAlias {
                source: "a".to_owned(),
                target: "b".to_owned(),
                targets: vec!["b".to_owned(), "c".to_owned()],
            },
            GenreAlias {
                source: "b".to_owned(),
                target: "a".to_owned(),
                targets: vec!["a".to_owned(), "d".to_owned()],
            },
        ],
        ..GenreManagementSettings::default()
    };
    let cyc_proj = project(
        &cyclic,
        &release(&[("a", 5)]),
        &RemoteGenres::default(),
        &[],
    );
    assert!(cyc_proj.genres.contains(&"c".to_owned()));
    assert!(cyc_proj.genres.contains(&"d".to_owned()));

    // Diamond DAG fanout (`d{i}a`/`d{i}b -> [d{i+1}a, d{i+1}b]` for 25 levels = 2^25 paths)
    // and a 70-node chain stay bounded by MAX_ALIAS_EXPANSION_VISITS (64), never reaching `c70`.
    let mut dag_aliases = Vec::new();
    for i in 0..25 {
        for side in ['a', 'b'] {
            dag_aliases.push(GenreAlias {
                source: format!("d{i}{side}"),
                target: format!("d{}a", i + 1),
                targets: vec![format!("d{}a", i + 1), format!("d{}b", i + 1)],
            });
        }
    }
    let dag = GenreManagementSettings {
        mode: GenreMode::Replace,
        sources: vec![GenreSource::Musicbrainz],
        maximum_count: 100,
        aliases: dag_aliases,
        ..GenreManagementSettings::default()
    };
    let dag_proj = project(&dag, &release(&[("d0a", 5)]), &RemoteGenres::default(), &[]);
    assert!(!dag_proj.genres.is_empty());

    let chain_aliases: Vec<GenreAlias> = (0..70)
        .map(|i| GenreAlias {
            source: format!("c{i}"),
            target: format!("c{}", i + 1),
            targets: Vec::new(),
        })
        .collect();
    let chain = GenreManagementSettings {
        mode: GenreMode::Replace,
        sources: vec![GenreSource::Musicbrainz],
        maximum_count: 10,
        aliases: chain_aliases,
        ..GenreManagementSettings::default()
    };
    let chain_proj = project(
        &chain,
        &release(&[("c0", 5)]),
        &RemoteGenres::default(),
        &[],
    );
    assert_eq!(chain_proj.genres, ["c64"]);
    assert!(!chain_proj.genres.contains(&"c70".to_owned()));

    // 4. `ExistingLocal` + unanswered `Listenbrainz` still defers and keeps existing verbatim.
    let local_and_lb = GenreManagementSettings {
        mode: GenreMode::Replace,
        sources: vec![GenreSource::ExistingLocal, GenreSource::Listenbrainz],
        casing: GenreCasing::TitleCase,
        ..GenreManagementSettings::default()
    };
    let deferred = project(
        &local_and_lb,
        &release(&[]),
        &RemoteGenres {
            listenbrainz: SourceGenres::Unanswered,
        },
        &["shoegaze".to_owned()],
    );
    assert!(deferred.preserved_existing);
    assert_eq!(deferred.genres, ["shoegaze"]);
    assert_eq!(deferred.deferred, ["listenbrainz"]);

    // 5. `preview_list` reports outputs and `excluded_by_limit`.
    let preview_settings = GenreManagementSettings {
        maximum_count: 2,
        casing: GenreCasing::TitleCase,
        aliases: vec![GenreAlias {
            source: "Pop Rock".to_owned(),
            target: "Rock".to_owned(),
            targets: vec!["Rock".to_owned(), "Pop Rock".to_owned()],
        }],
        ..GenreManagementSettings::default()
    };
    let preview = preview_list(
        &preview_settings,
        &["Pop/Rock".to_owned(), "Jazz".to_owned(), "---".to_owned()],
    );
    assert_eq!(preview.output_genres, ["Rock", "Pop Rock"]);
    assert_eq!(preview.excluded_by_limit, ["Jazz", "---"]);

    let default_title = GenreManagementSettings {
        casing: GenreCasing::TitleCase,
        ..GenreManagementSettings::default()
    };
    let default_rules = CompiledGenreRules::compile(&default_title);
    let default_picks = canonical_genre_suggestions(&default_title, &default_rules);
    assert_eq!(
        &default_picks[..4],
        ["Rock", "Pop", "Hip Hop", "Electronic"]
    );

    let custom = GenreManagementSettings {
        casing: GenreCasing::TitleCase,
        allowlist: vec!["Shoegaze".to_owned()],
        aliases: vec![GenreAlias {
            source: "alt-rock".to_owned(),
            target: "Alt Rock".to_owned(),
            targets: vec!["Alt Rock".to_owned()],
        }],
        ..GenreManagementSettings::default()
    };
    let custom_rules = CompiledGenreRules::compile(&custom);
    let custom_picks = canonical_genre_suggestions(&custom, &custom_rules);
    assert_eq!(&custom_picks[..3], ["Alt Rock", "Shoegaze", "Rock"]);
}

/// Static vocabulary invariant: all parent chains are acyclic and reach a
/// canonical MusicBrainz root within `MAX_PARENT_HOPS`, empty punctuation
/// folds return `None`, and ambiguous loose/compact keys stay exact-only.
#[test]
fn vocabulary_parents_are_acyclic_and_compact_keys_unambiguous() {
    let vocab = vocabulary();
    assert!(vocab.display.len() >= 2_177);
    assert!(vocab.parents.len() >= 1_000);
    for (child, parent) in &vocab.parents {
        assert!(vocab.display.contains_key(child), "missing child {child}");
        assert!(
            vocab.display.contains_key(parent),
            "missing parent {parent}"
        );
        let mut seen = HashSet::new();
        let mut cur = child.as_str();
        let mut hops = 0usize;
        while let Some(next) = vocab.parents.get(cur) {
            assert!(seen.insert(cur), "cycle detected at {cur}");
            cur = next.as_str();
            hops += 1;
            assert!(hops <= MAX_PARENT_HOPS, "parent chain too deep for {child}");
        }
    }
    assert_eq!(fold_loose("---///..."), None);
    assert_eq!(fold_compact("  '-/  "), None);
    // Distinct MB canonical genres sharing a loose/compact key must not collide.
    assert!(vocab.display.contains_key("hyper techno"));
    assert!(vocab.display.contains_key("hypertechno"));
    assert!(!vocab.compact_display.contains_key("hypertechno"));
    assert!(vocab.display.contains_key("kaseko"));
    assert!(vocab.display.contains_key("kasékò"));
    assert!(!vocab.loose_display.contains_key("kaseko"));
}
