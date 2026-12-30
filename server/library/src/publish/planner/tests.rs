use std::collections::BTreeMap;

use crate::publish::PublishError;

use super::*;

struct SharedDeviceProbe {
    free: u64,
    headroom: u64,
    undo: std::path::PathBuf,
}

impl SpaceProbe for SharedDeviceProbe {
    fn free_bytes(&self, _root_id: &str) -> Result<u64, PublishError> {
        Ok(self.free)
    }

    fn root_space(&self, _root_id: &str) -> Result<DeviceSpace, PublishError> {
        Ok(DeviceSpace {
            device: Some(42),
            free: self.free,
        })
    }

    fn path_space(&self, _path: &std::path::Path) -> Result<Option<DeviceSpace>, PublishError> {
        Ok(Some(DeviceSpace {
            device: Some(42),
            free: self.free,
        }))
    }

    fn undo_dir(&self) -> Option<std::path::PathBuf> {
        Some(self.undo.clone())
    }

    fn headroom_bytes(&self) -> u64 {
        self.headroom
    }
}

fn mk_item(id: &str, dest_root: &str, staged: u64, recycle: Option<&str>) -> PlanItem {
    PlanItem {
        track_id: id.to_owned(),
        kind: PlanKind::Move,
        format: crate::tags::AudioFormat::Flac,
        source_root: "src".to_owned(),
        source_rel: format!("{id}.flac"),
        dest_root: dest_root.to_owned(),
        dest_rel: format!("out/{id}.flac"),
        fingerprint: FileFingerprint {
            size: 10_000,
            sha256: "abc".to_owned(),
            stat: None,
        },
        identity: ReleaseIdentity {
            release_mbid: "r".to_owned(),
            release_group_mbid: "rg".to_owned(),
            recording_mbid: "rec".to_owned(),
            release_track_mbid: "rt".to_owned(),
            album_identity_revision: 1,
            mapping_revision: 1,
        },
        override_revision: 0,
        capabilities: vec![Capability::CrossRootMove],
        managed_updates: Default::default(),
        staged_bytes_estimate: staged,
        sidecars: Vec::new(),
        outputs: Vec::new(),
        removals: Vec::new(),
        sealed: None,
        source_stat_revision: None,
        normalize_tags: false,
        raw_header_restore: None,
        adopt: None,
        replaces: recycle.map(|path| Replacement {
            sha256: "old".to_owned(),
            track_id: None,
            recycle_to: path.to_owned(),
        }),
    }
}

#[test]
fn only_a_restore_goes_on_without_readable_tags() {
    let moved = mk_item("t1", "root-a", 1, None);
    let mut header = moved.clone();
    header.raw_header_restore = Some(RawHeaderRestore {
        snapshot: crate::tags::save::RawHeaderSnapshot {
            format: crate::tags::AudioFormat::Mp3,
            blob_sha256: "header".to_owned(),
            header_kind: crate::tags::save::RawHeaderKind::Mp3Envelope,
            original_audio_digest: "audio".to_owned(),
        },
        expected_source_sha256: "original".to_owned(),
    });
    let mut edited = moved.clone();
    edited.managed_updates.set_pictures(Vec::new());
    for (what, item, restoring, goes_on) in [
        ("an ordinary move", &moved, false, false),
        ("a restore that only moves", &moved, true, true),
        ("a restore of the stored header", &header, true, true),
        ("a restore that writes tags", &edited, true, false),
    ] {
        let state = item.before_state(Err("unreadable"), restoring);
        assert_eq!(state.is_ok(), goes_on, "{what}");
        let held = TagDocument {
            version: 7,
            ..TagDocument::empty()
        };
        assert_eq!(
            item.before_state::<()>(Ok(held.clone()), restoring),
            Ok(held),
            "{what}"
        );
    }
}

#[test]
fn disk_preflight_aggregates_same_device_and_enforces_headroom() {
    let bundle = PlanBundle {
        id: "b1".to_owned(),
        items: vec![
            mk_item("t1", "root-a", 40_000, Some("/shared/bin/entry/t1.flac")),
            mk_item("t2", "root-b", 40_000, None),
        ],
        profile_revision: 1,
        naming_revision: 1,
        policy_revision: 1,
        put_back: None,
        added: None,
        removal: None,
        from_match: false,
        commit_as_undone: false,
    };
    // Total on shared dev 42 = 40_000 (root-a) + 40_000 (root-b)
    // + 2 * STAGED_HEADROOM_BYTES (undo) + 64 MiB headroom (same-device
    // recycle on dev 42 is a zero-copy rename and adds 0 bytes).
    let headroom = droppedneedle_kernel::disk::DISK_FULL_BELOW;
    let expected_total = 40_000 + 40_000 + 2 * STAGED_HEADROOM_BYTES + headroom;

    let tight = SharedDeviceProbe {
        free: expected_total - 1,
        headroom,
        undo: std::path::PathBuf::from("/shared/undo"),
    };
    assert!(matches!(
        DiskPreflight::check(&bundle, &tight),
        Err(PublishError::Space { needed, .. }) if needed == expected_total
    ));

    let enough = SharedDeviceProbe {
        free: expected_total,
        headroom,
        undo: std::path::PathBuf::from("/shared/undo"),
    };
    assert!(DiskPreflight::check(&bundle, &enough).is_ok());
}

#[test]
fn disk_preflight_same_device_removal_is_free_while_cross_device_charges_headroom() {
    struct PerPathProbe {
        root_dev: u64,
        root_free: u64,
        bin_dev: u64,
        bin_free: u64,
        undo_dev: u64,
        undo_free: u64,
        headroom: u64,
    }

    impl SpaceProbe for PerPathProbe {
        fn free_bytes(&self, _root_id: &str) -> Result<u64, PublishError> {
            Ok(self.root_free)
        }
        fn root_space(&self, _root_id: &str) -> Result<DeviceSpace, PublishError> {
            Ok(DeviceSpace {
                device: Some(self.root_dev),
                free: self.root_free,
            })
        }
        fn path_space(&self, path: &std::path::Path) -> Result<Option<DeviceSpace>, PublishError> {
            if path.starts_with("/undo") {
                Ok(Some(DeviceSpace {
                    device: Some(self.undo_dev),
                    free: self.undo_free,
                }))
            } else {
                Ok(Some(DeviceSpace {
                    device: Some(self.bin_dev),
                    free: self.bin_free,
                }))
            }
        }
        fn undo_dir(&self) -> Option<std::path::PathBuf> {
            Some(std::path::PathBuf::from("/undo"))
        }
        fn headroom_bytes(&self) -> u64 {
            self.headroom
        }
    }

    let removal_bundle = PlanBundle {
        id: "rem1".to_owned(),
        items: Vec::new(),
        profile_revision: 0,
        naming_revision: 0,
        policy_revision: 0,
        put_back: None,
        added: None,
        removal: Some(Removal {
            items: vec![RemoveItem {
                track_id: "t1".to_owned(),
                seal: RemoveSeal {
                    root_id: "music".to_owned(),
                    relative_path: "Artist/Album/01.flac".to_owned(),
                    stat_revision: "1".to_owned(),
                    album_id: "alb1".to_owned(),
                    album_revision: None,
                    album_release_group_mbid: None,
                    album_release_mbid: None,
                    mapping_revision: None,
                    recording_mbid: None,
                    release_track_mbid: None,
                },
                file: Some(RemoveFile {
                    path: "/music/Artist/Album/01.flac".to_owned(),
                    fingerprint: FileFingerprint {
                        size: 20_000,
                        sha256: "abc".to_owned(),
                        stat: None,
                    },
                    stat: crate::publish::paths::FileStat {
                        dev: 7,
                        ino: 1,
                        size: 20_000,
                        mtime_ns: 0,
                        ctime_ns: 0,
                    },
                    recycle_to: "/bin/entry/01.flac".to_owned(),
                }),
            }],
            sidecars: Vec::new(),
            album_removed: None,
            reason_code: "REMOVE".to_owned(),
            actor: None,
            undo: None,
            guard: None,
            holder_check: HolderCheck::None,
        }),
        from_match: false,
        commit_as_undone: false,
    };
    let headroom = droppedneedle_kernel::disk::DISK_FULL_BELOW;

    // Same-device removal is a zero-copy rename(2): must succeed even on a full disk.
    let same_dev_full = PerPathProbe {
        root_dev: 7,
        root_free: 0,
        bin_dev: 7,
        bin_free: 0,
        undo_dev: 9,
        undo_free: u64::MAX,
        headroom,
    };
    assert!(
        DiskPreflight::check(&removal_bundle, &same_dev_full).is_ok(),
        "same-device removal must not fail on a full disk"
    );

    // Cross-device removal must charge file size + headroom and use a logical label.
    let cross_dev_short = PerPathProbe {
        root_dev: 7,
        root_free: u64::MAX,
        bin_dev: 8,
        bin_free: 20_000 + headroom - 1,
        undo_dev: 9,
        undo_free: u64::MAX,
        headroom,
    };
    match DiskPreflight::check(&removal_bundle, &cross_dev_short) {
        Err(PublishError::Space {
            root_id,
            needed,
            free,
        }) => {
            assert_eq!(root_id, "recycle bin");
            assert_eq!(needed, 20_000 + headroom);
            assert_eq!(free, 20_000 + headroom - 1);
        }
        other => panic!("expected cross-device recycle space error, got {other:?}"),
    }

    let cross_dev_ok = PerPathProbe {
        bin_free: 20_000 + headroom,
        ..cross_dev_short
    };
    assert!(DiskPreflight::check(&removal_bundle, &cross_dev_ok).is_ok());
}

#[test]
fn deferred_stat_pinned_fingerprint_recheck_enforces_fail_closed() {
    let base_stat = FileStat {
        dev: 1,
        ino: 42,
        size: 1234,
        mtime_ns: 1_700_000_000_000_000_000,
        ctime_ns: 1_700_000_000_000_000_000,
    };
    let identity = ReleaseIdentity {
        release_mbid: "r".to_owned(),
        release_group_mbid: "rg".to_owned(),
        recording_mbid: "rec".to_owned(),
        release_track_mbid: "rt".to_owned(),
        album_identity_revision: 1,
        mapping_revision: 1,
    };
    let mk_sealed = |fingerprint: FileFingerprint| {
        let bundle = PlanBundle {
            id: "b-deferred".to_owned(),
            items: vec![PlanItem {
                track_id: "t1".to_owned(),
                kind: PlanKind::SamePath,
                format: crate::tags::AudioFormat::Flac,
                source_root: "music".to_owned(),
                source_rel: "01.flac".to_owned(),
                dest_root: "music".to_owned(),
                dest_rel: "01.flac".to_owned(),
                fingerprint,
                identity: identity.clone(),
                override_revision: 0,
                capabilities: vec![Capability::Metadata],
                managed_updates: Default::default(),
                sidecars: Vec::new(),
                staged_bytes_estimate: 1234,
                adopt: None,
                replaces: None,
                outputs: Vec::new(),
                removals: Vec::new(),
                sealed: None,
                source_stat_revision: None,
                normalize_tags: false,
                raw_header_restore: None,
            }],
            profile_revision: 1,
            naming_revision: 1,
            policy_revision: 1,
            put_back: None,
            added: None,
            removal: None,
            from_match: true,
            commit_as_undone: false,
        };
        SealedPreview::seal(bundle, "tok".to_owned(), 1, 100)
    };
    let mk_live = |fp: FileFingerprint| SealRecheck {
        fingerprints: BTreeMap::from([("t1".to_owned(), fp)]),
        identities: BTreeMap::from([("t1".to_owned(), identity.clone())]),
        overrides: BTreeMap::from([("t1".to_owned(), 0)]),
        profile_revision: 1,
        naming_revision: 1,
        policy_revision: 1,
        settings_revision: 1,
        today_day: 50,
        token_hash: "tok".to_owned(),
    };

    // 1. Deferred stat-pinned fingerprint matches exact live stat + non-empty sha256.
    let deferred = mk_sealed(FileFingerprint {
        size: base_stat.size,
        sha256: String::new(),
        stat: Some(base_stat),
    });
    let live_ok = mk_live(FileFingerprint {
        size: base_stat.size,
        sha256: "a".repeat(64),
        stat: Some(base_stat),
    });
    assert!(deferred.recheck(&live_ok).is_ok());

    // 2. Modified stat (mtime, ctime, size, ino, dev) fails closed with StaleFile.
    for mutated in [
        FileStat {
            mtime_ns: base_stat.mtime_ns + 1,
            ..base_stat
        },
        FileStat {
            ctime_ns: base_stat.ctime_ns + 1,
            ..base_stat
        },
        FileStat {
            size: base_stat.size + 1,
            ..base_stat
        },
        FileStat {
            ino: base_stat.ino + 1,
            ..base_stat
        },
        FileStat {
            dev: base_stat.dev + 1,
            ..base_stat
        },
    ] {
        let live_changed = mk_live(FileFingerprint {
            size: mutated.size,
            sha256: "a".repeat(64),
            stat: Some(mutated),
        });
        assert!(
            matches!(
                deferred.recheck(&live_changed),
                Err(SealError::StaleFile(_))
            ),
            "mutated stat {mutated:?} must fail closed"
        );
    }

    // 3. Deferred fingerprint with empty sha256 AND stat: None fails closed.
    let unpinned = mk_sealed(FileFingerprint {
        size: base_stat.size,
        sha256: String::new(),
        stat: None,
    });
    assert!(matches!(
        unpinned.recheck(&live_ok),
        Err(SealError::StaleFile(_))
    ));

    // 4. Live fingerprint with empty sha256 fails closed even when stat matches.
    let live_no_hash = mk_live(FileFingerprint {
        size: base_stat.size,
        sha256: String::new(),
        stat: Some(base_stat),
    });
    assert!(matches!(
        deferred.recheck(&live_no_hash),
        Err(SealError::StaleFile(_))
    ));

    // 5. Legacy full-hash fingerprint with stat: None matches live with stat: Some(_).
    let legacy = mk_sealed(FileFingerprint {
        size: base_stat.size,
        sha256: "a".repeat(64),
        stat: None,
    });
    assert!(legacy.recheck(&live_ok).is_ok());
}

#[test]
fn source_stat_freshness_predicates_fail_closed() {
    use super::super::journal::{FileJournal, JournalKind, JournalState, MgmtState};

    let mut item = mk_item("t1", "music", 1024, None);
    // Unsealed -> fails closed.
    assert!(!item.source_stat_matches_scanned());
    assert!(!item.syncs_stat(true, false));

    // Sealed without source_stat_revision (pre-upgrade bundle_json) -> fails closed.
    item.sealed = Some(SealedRow {
        album_id: "alb".to_owned(),
        stat_revision: "100:200".to_owned(),
        album_release_group_mbid: "rg".to_owned(),
        album_release_mbid: Some("rel".to_owned()),
        recording_mbid: Some("rec".to_owned()),
        release_track_mbid: Some("rt".to_owned()),
    });
    assert!(!item.source_stat_matches_scanned());

    // Matching S2 == S1 -> fresh.
    item.source_stat_revision = Some("100:200".to_owned());
    assert!(item.source_stat_matches_scanned());
    assert!(item.syncs_stat(false, false));
    assert!(item.syncs_stat(true, true));
    assert!(!item.syncs_stat(false, true));

    // Mismatched S2 != S1 -> fails closed.
    item.source_stat_revision = Some("100:201".to_owned());
    assert!(!item.source_stat_matches_scanned());
    assert!(!item.syncs_stat(true, false));

    // Empty invalidated seal -> fails closed even if source_stat_revision == "".
    item.sealed.as_mut().unwrap().stat_revision.clear();
    item.source_stat_revision = Some(String::new());
    assert!(!item.source_stat_matches_scanned());

    // Bundle helper: adopted rows excluded, missing plan/item fails closed.
    item.sealed.as_mut().unwrap().stat_revision = "100:200".to_owned();
    item.source_stat_revision = Some("100:200".to_owned());
    let bundle = PlanBundle {
        id: "b1".to_owned(),
        items: vec![item],
        profile_revision: 1,
        naming_revision: 1,
        policy_revision: 1,
        put_back: None,
        added: None,
        removal: None,
        from_match: false,
        commit_as_undone: false,
    };
    let mk_row = |commit_as: MgmtState, staged_sha: &str| FileJournal {
        id: "j1".to_owned(),
        bundle_id: "b1".to_owned(),
        kind: JournalKind::Audio,
        source: Some(("music".to_owned(), "a.flac".to_owned())),
        dest_root: "music".to_owned(),
        dest_rel: "b.flac".to_owned(),
        staged: "/tmp/s".to_owned(),
        backup: None,
        source_backup: None,
        source_sha256: Some("sha-src".to_owned()),
        staged_sha256: staged_sha.to_owned(),
        track_id: Some("t1".to_owned()),
        commit_as: Some(commit_as),
        state: JournalState::Cleaned,
        seq: 0,
        replaces: None,
    };
    // Clean pure move -> synced (false).
    let move_row = mk_row(MgmtState::Managed, "sha-src");
    assert!(!bundle_has_unsynced_audio(
        Some(&bundle),
        std::slice::from_ref(&move_row)
    ));
    // Missing plan on non-adopted audio -> unsynced (true).
    assert!(bundle_has_unsynced_audio(
        None,
        std::slice::from_ref(&move_row)
    ));
    // Manual tag edit -> unsynced (true).
    let tag_row = mk_row(MgmtState::Managed, "sha-new");
    assert!(bundle_has_unsynced_audio(
        Some(&bundle),
        std::slice::from_ref(&tag_row)
    ));
    // Adopted import with tag edit -> excluded (false).
    let imported_row = mk_row(MgmtState::Imported, "sha-new");
    assert!(!bundle_has_unsynced_audio(
        Some(&bundle),
        std::slice::from_ref(&imported_row)
    ));
    assert!(!bundle_has_unsynced_audio(
        None,
        std::slice::from_ref(&imported_row)
    ));

    // Large bundle (> 16 items) exercises the HashMap lookup path.
    let mut large_items = Vec::with_capacity(20);
    let mut large_rows = Vec::with_capacity(20);
    for idx in 0..20 {
        let mut it = bundle.items[0].clone();
        it.track_id = format!("t{idx}");
        large_items.push(it);
        let mut row = mk_row(MgmtState::Managed, "sha-src");
        row.id = format!("j{idx}");
        row.track_id = Some(format!("t{idx}"));
        row.seq = idx as i64;
        large_rows.push(row);
    }
    let mut large_bundle = bundle.clone();
    large_bundle.items = large_items;
    assert!(!bundle_has_unsynced_audio(Some(&large_bundle), &large_rows));
    large_bundle.items[19].source_stat_revision = Some("100:999".to_owned());
    assert!(bundle_has_unsynced_audio(Some(&large_bundle), &large_rows));
}
