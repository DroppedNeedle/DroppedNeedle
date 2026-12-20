use super::*;
use crate::local::models::ListOrder;
use crate::local::rules::SmartPlaylistSort;
use serde_json::{Value, json};

fn lookup(entries: &[(&str, &[(&str, &str)])]) -> HashMap<String, Vec<ArtistMatch>> {
    entries
        .iter()
        .map(|(folded, artists)| {
            (
                (*folded).to_owned(),
                artists
                    .iter()
                    .map(|(id, name)| ArtistMatch {
                        id: (*id).to_owned(),
                        display_name: (*name).to_owned(),
                    })
                    .collect(),
            )
        })
        .collect()
}

fn convert_with(
    content: &str,
    lookup: &HashMap<String, Vec<ArtistMatch>>,
    file_name: Option<&str>,
) -> NspImport {
    let decoded = decode(content, file_name).expect("decodes");
    convert(decoded, lookup).expect("converts")
}

fn convert_text(content: &str) -> NspImport {
    convert_with(content, &HashMap::new(), None)
}

fn has_note(result: &NspImport, reason: NspReason, effect: NoteEffect) -> bool {
    result
        .notes
        .iter()
        .any(|note| note.reason == reason && note.effect == effect)
}

fn draft_rules(result: &NspImport) -> Value {
    let draft = result.draft.as_ref().expect("draft");
    serde_json::to_value(&draft.rule_group).expect("serializes")
}

fn assert_rules(content: &str, expected: Value) {
    let result = convert_text(content);
    assert_eq!(draft_rules(&result), expected, "{content}");
}

#[test]
fn converts_nsp_files() {
    // rating
    assert_rules(
        r#"{"all":[{"is":{"rating":4}}]}"#,
        json!({"match":"all","rules":[{"field":"rating","op":"is","value":4}]}),
    );
    assert_rules(
        r#"{"all":[{"is":{"rating":0}}]}"#,
        json!({"match":"all","rules":[{"field":"rating","op":"is_unrated"}]}),
    );
    assert_rules(
        r#"{"all":[{"isNot":{"rating":0}}]}"#,
        json!({"match":"all","rules":[{"field":"rating","op":"at_least","value":1}]}),
    );
    assert_rules(
        r#"{"all":[{"isNot":{"rating":3}}]}"#,
        json!({"match":"any","rules":[
            {"field":"rating","op":"is_unrated"},
            {"field":"rating","op":"at_most","value":2},
            {"field":"rating","op":"at_least","value":4}
        ]}),
    );
    assert_rules(
        r#"{"all":[{"gt":{"rating":3}}]}"#,
        json!({"match":"all","rules":[{"field":"rating","op":"at_least","value":4}]}),
    );
    assert_rules(
        r#"{"all":[{"lt":{"rating":1}}]}"#,
        json!({"match":"all","rules":[{"field":"rating","op":"is_unrated"}]}),
    );
    assert_rules(
        r#"{"all":[{"lt":{"rating":4}}]}"#,
        json!({"match":"any","rules":[
            {"field":"rating","op":"is_unrated"},
            {"field":"rating","op":"at_most","value":3}
        ]}),
    );
    assert_rules(
        r#"{"all":[{"inTheRange":{"rating":[0,3]}}]}"#,
        json!({"match":"any","rules":[
            {"field":"rating","op":"is_unrated"},
            {"field":"rating","op":"at_most","value":3}
        ]}),
    );
    assert_rules(
        r#"{"all":[{"inTheRange":{"rating":[2,4]}}]}"#,
        json!({"match":"all","rules":[
            {"field":"rating","op":"at_least","value":2},
            {"field":"rating","op":"at_most","value":4}
        ]}),
    );
    assert_rules(
        r#"{"all":[{"inTheRange":{"rating":[1,5]}}]}"#,
        json!({"match":"all","rules":[{"field":"rating","op":"at_most","value":5}]}),
    );
    let invalid = convert_text(r#"{"all":[{"is":{"loved":true}},{"is":{"rating":6}}]}"#);
    assert_eq!(draft_rules(&invalid)["rules"].as_array().unwrap().len(), 1);
    assert!(has_note(
        &invalid,
        NspReason::InvalidValue,
        NoteEffect::Wider
    ));

    // loved
    assert_rules(
        r#"{"all":[{"is":{"loved":true}}]}"#,
        json!({"match":"all","rules":[{"field":"favorite","value":true}]}),
    );
    assert_rules(
        r#"{"all":[{"isNot":{"loved":false}}]}"#,
        json!({"match":"all","rules":[{"field":"favorite","value":true}]}),
    );

    // playcount
    assert_rules(
        r#"{"all":[{"is":{"playcount":5}}]}"#,
        json!({"match":"all","rules":[{"field":"play_count","op":"is","value":5}]}),
    );
    assert_rules(
        r#"{"all":[{"isNot":{"playcount":0}}]}"#,
        json!({"match":"all","rules":[{"field":"play_count","op":"at_least","value":1}]}),
    );
    assert_rules(
        r#"{"all":[{"isNot":{"playcount":5}}]}"#,
        json!({"match":"any","rules":[
            {"field":"play_count","op":"at_most","value":4},
            {"field":"play_count","op":"at_least","value":6}
        ]}),
    );
    assert_rules(
        r#"{"all":[{"gt":{"playcount":2}}]}"#,
        json!({"match":"all","rules":[{"field":"play_count","op":"at_least","value":3}]}),
    );
    assert_rules(
        r#"{"all":[{"lt":{"playcount":3}}]}"#,
        json!({"match":"all","rules":[{"field":"play_count","op":"at_most","value":2}]}),
    );
    assert_rules(
        r#"{"all":[{"inTheRange":{"playcount":[1,10]}}]}"#,
        json!({"match":"all","rules":[{"field":"play_count","op":"between","min":1,"max":10}]}),
    );
    let matches_everything = convert_text(r#"{"all":[{"gt":{"playcount":-1}}]}"#);
    assert!(matches_everything.draft.is_none());
    assert!(has_note(
        &matches_everything,
        NspReason::MatchesEverything,
        NoteEffect::Same
    ));
    let too_many = convert_text(r#"{"all":[{"is":{"loved":true}},{"is":{"playcount":1000001}}]}"#);
    assert!(has_note(
        &too_many,
        NspReason::InvalidValue,
        NoteEffect::Wider
    ));

    // lastplayed / dateadded
    assert_rules(
        r#"{"all":[{"inTheLast":{"lastplayed":30}}]}"#,
        json!({"match":"all","rules":[{"field":"last_played","op":"in_last","days":30}]}),
    );
    assert_rules(
        r#"{"all":[{"notInTheLast":{"lastplayed":7}}]}"#,
        json!({"match":"all","rules":[{"field":"last_played","op":"not_in_last","days":7}]}),
    );
    assert_rules(
        r#"{"all":[{"inTheLast":{"dateadded":90}}]}"#,
        json!({"match":"all","rules":[{"field":"date_added","op":"in_last","days":90}]}),
    );
    assert_rules(
        r#"{"all":[{"notInTheLast":{"dateadded":30}}]}"#,
        json!({"match":"all","rules":[{"field":"date_added","op":"not_in_last","days":30}]}),
    );

    // before/after
    let fixed =
        convert_text(r#"{"all":[{"is":{"loved":true}},{"before":{"dateadded":"2020-01-01"}}]}"#);
    assert!(has_note(&fixed, NspReason::FixedDate, NoteEffect::Wider));
    assert_eq!(fixed.direction, ImportDirection::Wider);

    // year
    assert_rules(
        r#"{"all":[{"is":{"year":1990}}]}"#,
        json!({"match":"all","rules":[{"field":"year","op":"is","value":1990}]}),
    );
    assert_rules(
        r#"{"all":[{"gt":{"year":1990}}]}"#,
        json!({"match":"all","rules":[{"field":"year","op":"at_least","value":1991}]}),
    );
    let year_gt_max =
        convert_text(r#"{"all":[{"is":{"loved":true}},{"gt":{"year":9223372036854775807}}]}"#);
    assert_eq!(
        draft_rules(&year_gt_max),
        json!({"match":"all","rules":[{"field":"favorite","value":true}]})
    );
    assert!(has_note(
        &year_gt_max,
        NspReason::InvalidValue,
        NoteEffect::Wider
    ));
    let year_lt_min =
        convert_text(r#"{"all":[{"is":{"loved":true}},{"lt":{"year":-9223372036854775808}}]}"#);
    assert_eq!(
        draft_rules(&year_lt_min),
        json!({"match":"all","rules":[{"field":"favorite","value":true}]})
    );
    assert!(has_note(
        &year_lt_min,
        NspReason::InvalidValue,
        NoteEffect::Wider
    ));
    assert_rules(
        r#"{"all":[{"lt":{"year":2000}}]}"#,
        json!({"match":"all","rules":[{"field":"year","op":"at_most","value":1999}]}),
    );
    assert_rules(
        r#"{"all":[{"inTheRange":{"year":[1990,1999]}}]}"#,
        json!({"match":"all","rules":[{"field":"year","op":"between","min":1990,"max":1999}]}),
    );
    assert_rules(
        r#"{"all":[{"isNot":{"year":2000}}]}"#,
        json!({"match":"any","rules":[
            {"field":"year","op":"at_most","value":1999},
            {"field":"year","op":"at_least","value":2001}
        ]}),
    );

    // genre, playlist references, unknown fields and unsupported operators
    assert_rules(
        r#"{"all":[{"is":{"genre":" Rock "}}]}"#,
        json!({"match":"all","rules":[{"field":"genre","op":"is","value":"Rock"}]}),
    );
    assert_rules(
        r#"{"all":[{"isNot":{"genre":"Rock"}}]}"#,
        json!({"match":"all","rules":[{"field":"genre","op":"is_not","value":"Rock"}]}),
    );
    let unsupported = convert_text(
        r#"{"all":[{"is":{"loved":true}},{"contains":{"genre":"Roc"}},{"inPlaylist":{"id":"p1"}},{"is":{"bpm":110}}]}"#,
    );
    assert!(has_note(
        &unsupported,
        NspReason::UnsupportedOperator,
        NoteEffect::Wider
    ));
    assert!(has_note(
        &unsupported,
        NspReason::PlaylistReference,
        NoteEffect::Wider
    ));
    assert!(has_note(
        &unsupported,
        NspReason::UnknownField,
        NoteEffect::Wider
    ));

    // artists
    let artists = lookup(&[
        ("aurora", &[("ah1", "Aurora")]),
        ("duo", &[("d1", "Duo"), ("d2", "Duo")]),
        (
            "many",
            &[
                ("m1", "Many"),
                ("m2", "Many"),
                ("m3", "Many"),
                ("m4", "Many"),
                ("m5", "Many"),
            ],
        ),
    ]);
    let one = convert_with(
        r#"{"all":[{"is":{"artist":"  Aurora  "}}]}"#,
        &artists,
        None,
    );
    assert_eq!(
        draft_rules(&one),
        json!({"match":"all","rules":[{"field":"artist","op":"is","artist_id":"ah1"}]})
    );
    assert_eq!(
        one.artist_names.get("ah1").map(String::as_str),
        Some("Aurora")
    );
    let album_artist = convert_with(
        r#"{"all":[{"is":{"albumartist":"Aurora"}}]}"#,
        &artists,
        None,
    );
    assert_eq!(
        draft_rules(&album_artist),
        json!({"match":"all","rules":[{"field":"album_artist","op":"is","artist_id":"ah1"}]})
    );
    let ambiguous_ids = convert_with(r#"{"all":[{"is":{"artist":"Duo"}}]}"#, &artists, None);
    assert_eq!(
        draft_rules(&ambiguous_ids),
        json!({"match":"any","rules":[
            {"field":"artist","op":"is","artist_id":"d1"},
            {"field":"artist","op":"is","artist_id":"d2"}
        ]})
    );
    let excluded_ids = convert_with(r#"{"all":[{"isNot":{"artist":"Duo"}}]}"#, &artists, None);
    assert_eq!(
        draft_rules(&excluded_ids),
        json!({"match":"all","rules":[
            {"field":"artist","op":"is_not","artist_id":"d1"},
            {"field":"artist","op":"is_not","artist_id":"d2"}
        ]})
    );
    let missing = convert_with(r#"{"all":[{"is":{"artist":"Nobody"}}]}"#, &artists, None);
    assert!(missing.draft.is_none());
    assert!(has_note(
        &missing,
        NspReason::ArtistNotFound,
        NoteEffect::Same
    ));
    let missing_negated =
        convert_with(r#"{"all":[{"isNot":{"artist":"Nobody"}}]}"#, &artists, None);
    assert!(missing_negated.draft.is_none());
    assert!(has_note(
        &missing_negated,
        NspReason::ArtistNotFound,
        NoteEffect::Same
    ));
    let missing_negated_all = convert_with(
        r#"{"all":[{"is":{"loved":true}},{"isNot":{"artist":"Nobody"}}]}"#,
        &artists,
        None,
    );
    assert_eq!(
        draft_rules(&missing_negated_all),
        json!({"match":"all","rules":[{"field":"favorite","value":true}]})
    );
    assert_eq!(missing_negated_all.direction, ImportDirection::Exact);
    let missing_negated_any = convert_with(
        r#"{"any":[{"is":{"loved":true}},{"isNot":{"artist":"Nobody"}}]}"#,
        &artists,
        None,
    );
    assert!(missing_negated_any.draft.is_none());
    assert!(has_note(
        &missing_negated_any,
        NspReason::ArtistNotFound,
        NoteEffect::Same
    ));
    assert_eq!(missing_negated_any.direction, ImportDirection::Exact);
    let not_found_in_any = convert_with(
        r#"{"any":[{"is":{"artist":"Nobody"}},{"is":{"genre":"Rock"}}]}"#,
        &artists,
        None,
    );
    assert_eq!(
        draft_rules(&not_found_in_any),
        json!({"match":"all","rules":[{"field":"genre","op":"is","value":"Rock"}]})
    );
    assert_eq!(not_found_in_any.direction, ImportDirection::Exact);
    let too_ambiguous = convert_with(
        r#"{"all":[{"is":{"loved":true}},{"is":{"artist":"Many"}}]}"#,
        &artists,
        None,
    );
    assert_eq!(
        draft_rules(&too_ambiguous),
        json!({"match":"all","rules":[{"field":"favorite","value":true}]})
    );
    assert!(has_note(
        &too_ambiguous,
        NspReason::ArtistAmbiguous,
        NoteEffect::Wider
    ));
    let case_insensitive = convert_with(r#"{"ALL":[{"IS":{"ARTIST":"AURORA"}}]}"#, &artists, None);
    assert_eq!(
        draft_rules(&case_insensitive),
        json!({"match":"all","rules":[{"field":"artist","op":"is","artist_id":"ah1"}]})
    );

    // multi-key operator objects are conjunctions
    assert_rules(
        r#"{"all":[{"is":{"loved":true,"genre":"Rock"}}]}"#,
        json!({"match":"all","rules":[
            {"field":"genre","op":"is","value":"Rock"},
            {"field":"favorite","value":true}
        ]}),
    );
    let partial = convert_text(r#"{"all":[{"is":{"genre":"Rock","duration":99999}}]}"#);
    assert_eq!(
        draft_rules(&partial),
        json!({"match":"all","rules":[{"field":"genre","op":"is","value":"Rock"}]})
    );
    assert!(has_note(
        &partial,
        NspReason::InvalidValue,
        NoteEffect::Wider
    ));

    // duration
    let duration_gt = convert_text(r#"{"all":[{"gt":{"duration":300.5}}]}"#);
    assert_eq!(
        draft_rules(&duration_gt),
        json!({"match":"all","rules":[{"field":"duration","op":"at_least","value":300}]})
    );
    assert!(has_note(
        &duration_gt,
        NspReason::FormatApproximated,
        NoteEffect::Wider
    ));
    assert_eq!(duration_gt.direction, ImportDirection::Wider);
    let duration_lt = convert_text(r#"{"all":[{"lt":{"duration":300.5}}]}"#);
    assert_eq!(
        draft_rules(&duration_lt),
        json!({"match":"all","rules":[{"field":"duration","op":"at_most","value":301}]})
    );
    assert!(has_note(
        &duration_lt,
        NspReason::FormatApproximated,
        NoteEffect::Wider
    ));
    assert_rules(
        r#"{"all":[{"is":{"duration":180}}]}"#,
        json!({"match":"all","rules":[{"field":"duration","op":"between","min":180,"max":180}]}),
    );
    assert_rules(
        r#"{"all":[{"inTheRange":{"duration":[0,600]}}]}"#,
        json!({"match":"all","rules":[{"field":"duration","op":"between","min":0,"max":600}]}),
    );
    let tiny_duration = convert_text(r#"{"all":[{"gt":{"duration":0.5}}]}"#);
    assert!(tiny_duration.draft.is_none());
    assert!(has_note(
        &tiny_duration,
        NspReason::MatchesEverything,
        NoteEffect::Same
    ));

    // filetype
    let flac = convert_text(r#"{"all":[{"is":{"filetype":"flac"}}]}"#);
    assert_eq!(
        draft_rules(&flac),
        json!({"match":"all","rules":[{"field":"lossless","value":true}]})
    );
    assert!(has_note(
        &flac,
        NspReason::FormatApproximated,
        NoteEffect::Wider
    ));
    let mp3 = convert_text(r#"{"all":[{"is":{"filetype":"mp3"}}]}"#);
    assert_eq!(
        draft_rules(&mp3),
        json!({"match":"all","rules":[{"field":"lossless","value":false}]})
    );
    let flac_not = convert_text(r#"{"all":[{"isNot":{"filetype":"flac"}}]}"#);
    assert_eq!(
        draft_rules(&flac_not),
        json!({"match":"all","rules":[{"field":"lossless","value":false}]})
    );
    assert!(has_note(
        &flac_not,
        NspReason::FormatApproximated,
        NoteEffect::Narrower
    ));
    let m4a = convert_text(r#"{"all":[{"is":{"loved":true}},{"is":{"filetype":"m4a"}}]}"#);
    assert!(has_note(
        &m4a,
        NspReason::UnsupportedOperator,
        NoteEffect::Wider
    ));

    // sort, order, limit, limitPercent and offset
    let sorted =
        convert_text(r#"{"all":[{"is":{"loved":true}}],"sort":"-rating,title","order":"asc"}"#);
    let sorted_draft = sorted.draft.as_ref().unwrap();
    assert_eq!(sorted_draft.sort, SmartPlaylistSort::Rating);
    assert_eq!(sorted_draft.order, ListOrder::Desc);
    assert!(has_note(
        &sorted,
        NspReason::SortKeysDropped,
        NoteEffect::Same
    ));
    let album_artist_sort = convert_text(r#"{"all":[{"is":{"loved":true}}],"sort":"albumartist"}"#);
    assert_eq!(
        album_artist_sort.draft.as_ref().unwrap().sort,
        SmartPlaylistSort::Artist
    );
    assert_eq!(
        album_artist_sort.draft.as_ref().unwrap().order,
        ListOrder::Asc
    );
    assert!(has_note(
        &album_artist_sort,
        NspReason::SortApproximated,
        NoteEffect::Same
    ));
    let album_artist_desc =
        convert_text(r#"{"all":[{"is":{"loved":true}}],"sort":"-albumartist"}"#);
    assert_eq!(
        album_artist_desc.draft.as_ref().unwrap().sort,
        SmartPlaylistSort::Artist
    );
    assert_eq!(
        album_artist_desc.draft.as_ref().unwrap().order,
        ListOrder::Desc
    );
    assert!(has_note(
        &album_artist_desc,
        NspReason::SortApproximated,
        NoteEffect::Same
    ));
    let unknown_sort = convert_text(r#"{"all":[{"is":{"loved":true}}],"sort":"bogus","limit":10}"#);
    assert_eq!(unknown_sort.direction, ImportDirection::Mixed);
    let order_desc =
        convert_text(r#"{"all":[{"is":{"loved":true}}],"sort":"title","order":"desc"}"#);
    assert_eq!(order_desc.draft.as_ref().unwrap().order, ListOrder::Desc);
    let limit_sensitive =
        convert_text(r#"{"all":[{"is":{"loved":true}},{"is":{"bpm":110}}],"limit":10}"#);
    assert_eq!(limit_sensitive.direction, ImportDirection::Mixed);
    let clamped = convert_text(r#"{"all":[{"is":{"loved":true}}],"limit":20000}"#);
    assert_eq!(clamped.draft.as_ref().unwrap().limit, Some(10_000));
    assert!(has_note(
        &clamped,
        NspReason::LimitClamped,
        NoteEffect::Narrower
    ));
    assert_eq!(clamped.direction, ImportDirection::Narrower);
    let percent = convert_text(r#"{"all":[{"is":{"loved":true}}],"limitPercent":25}"#);
    assert_eq!(percent.draft.as_ref().unwrap().limit, None);
    assert!(has_note(
        &percent,
        NspReason::LimitPercent,
        NoteEffect::Wider
    ));
    assert_eq!(percent.direction, ImportDirection::Wider);
    let offset = convert_text(r#"{"all":[{"is":{"loved":true}}],"offset":10}"#);
    assert!(has_note(
        &offset,
        NspReason::UnusedSetting,
        NoteEffect::Wider
    ));
    assert_eq!(offset.direction, ImportDirection::Wider);
    let offset_limited = convert_text(r#"{"all":[{"is":{"loved":true}}],"offset":10,"limit":5}"#);
    assert_eq!(offset_limited.direction, ImportDirection::Mixed);

    // Both root lists follow Navidrome's precedence: any wins when non-empty.
    let both = convert_text(r#"{"all":[{"is":{"loved":true}}],"any":[{"is":{"genre":"Rock"}}]}"#);
    assert_eq!(
        draft_rules(&both),
        json!({"match":"all","rules":[{"field":"genre","op":"is","value":"Rock"}]})
    );
    assert!(has_note(&both, NspReason::OtherRootList, NoteEffect::Same));

    // Empty root matches everything, and name fallback comes from the file name.
    let empty = convert_with(r#"{"all":[]}"#, &HashMap::new(), Some("late-night.nsp"));
    assert!(empty.draft.is_none());
    assert!(has_note(
        &empty,
        NspReason::MatchesEverything,
        NoteEffect::Same
    ));
    let named = convert_with(
        r#"{"all":[{"is":{"loved":true}}]}"#,
        &HashMap::new(),
        Some("late-night.nsp"),
    );
    assert_eq!(named.draft.as_ref().unwrap().name, "late-night");

    // Flattening, pruning, depth and the 16-leaf budget.
    let flattened = convert_text(
        r#"{"any":[{"any":[{"is":{"genre":"Rock"}},{"is":{"genre":"Jazz"}}]},{"is":{"loved":true}}]}"#,
    );
    assert_eq!(
        draft_rules(&flattened),
        json!({"match":"any","rules":[
            {"field":"genre","op":"is","value":"Rock"},
            {"field":"genre","op":"is","value":"Jazz"},
            {"field":"favorite","value":true}
        ]})
    );
    let pruned = convert_text(
        r#"{"all":[{"is":{"loved":true}},{"any":[{"is":{"bpm":110}},{"is":{"comment":"x"}}]}]}"#,
    );
    assert_eq!(
        draft_rules(&pruned),
        json!({"match":"all","rules":[{"field":"favorite","value":true}]})
    );
    assert_eq!(pruned.kept, 1);
    assert_eq!(pruned.total, 3);
    assert_eq!(pruned.direction, ImportDirection::Wider);
    assert_eq!(
        pruned
            .notes
            .iter()
            .filter(|note| note.outcome == NspOutcome::Dropped)
            .count(),
        1,
        "one note per outermost removal"
    );
    let any_identity_dropped = convert_text(
        r#"{"all":[{"is":{"loved":true}},{"any":[{"is":{"artist":"Nobody"}},{"is":{"bpm":120}}]}]}"#,
    );
    assert_eq!(
        draft_rules(&any_identity_dropped),
        json!({"match":"all","rules":[{"field":"favorite","value":true}]})
    );
    assert_eq!(any_identity_dropped.direction, ImportDirection::Wider);
    let all_identity_dropped = convert_text(
        r#"{"any":[{"is":{"loved":true}},{"all":[{"isNot":{"artist":"Nobody"}},{"is":{"bpm":120}}]}]}"#,
    );
    assert_eq!(
        draft_rules(&all_identity_dropped),
        json!({"match":"all","rules":[{"field":"favorite","value":true}]})
    );
    assert_eq!(all_identity_dropped.direction, ImportDirection::Narrower);
    let deep = convert_text(
        r#"{"all":[{"any":[{"is":{"genre":"Rock"}},{"all":[{"is":{"genre":"Jazz"}},{"is":{"genre":"Blues"}}]}]}]}"#,
    );
    assert_eq!(
        draft_rules(&deep),
        json!({"match":"all","rules":[{"field":"genre","op":"is","value":"Rock"}]})
    );
    assert!(has_note(&deep, NspReason::TooDeep, NoteEffect::Narrower));
    let jazz = convert_text(
        r#"{"all":[{"any":[{"is":{"genre":"Rock"}},{"all":[{"is":{"genre":"Jazz"}},{"is":{"genre":"Blues"}}]}]}]}"#,
    );
    assert!(
        jazz.notes
            .iter()
            .any(|note| note.reason == NspReason::TooDeep && note.source.contains("\"Jazz\""))
    );
    let seventeen = (0..17)
        .map(|index| format!(r#"{{"is":{{"genre":"G{index}"}}}}"#))
        .collect::<Vec<_>>()
        .join(",");
    let budgeted = convert_text(&format!(r#"{{"all":[{seventeen}]}}"#));
    assert_eq!(budgeted.kept, 16);
    assert_eq!(budgeted.total, 17);
    assert_eq!(
        draft_rules(&budgeted)["rules"].as_array().unwrap().len(),
        16
    );
    assert!(has_note(
        &budgeted,
        NspReason::TooManyRules,
        NoteEffect::Wider
    ));
    let budget_with_notes = convert_text(&format!(
        r#"{{"all":[{},{{"gt":{{"duration":300.5}}}}]}}"#,
        (0..16)
            .map(|index| format!(r#"{{"is":{{"genre":"B{index}"}}}}"#))
            .collect::<Vec<_>>()
            .join(",")
    ));
    assert_eq!(budget_with_notes.kept, 16);
    assert!(has_note(
        &budget_with_notes,
        NspReason::FormatApproximated,
        NoteEffect::Wider
    ));
    assert!(has_note(
        &budget_with_notes,
        NspReason::TooManyRules,
        NoteEffect::Wider
    ));
}

#[test]
fn rejects_oversized_deep_and_large_nsp_files() {
    let oversized = format!(
        r#"{{"all":[{{"is":{{"genre":"{}"}}}}]}}"#,
        "a".repeat(MAX_NSP_BYTES)
    );
    let error = decode(&oversized, None).err().expect("oversized rejected");
    assert!(error.contains("larger than 64 KB"), "{error}");

    let malformed = decode("{not json", None).err().expect("malformed rejected");
    assert!(
        malformed.contains("Not a readable .nsp file"),
        "{malformed}"
    );

    let missing = decode(r#"{"name":"No rules"}"#, None)
        .err()
        .expect("missing roots rejected");
    assert!(missing.contains("all or any"), "{missing}");

    let mut value = json!({"is":{"genre":"Leaf"}});
    for index in 0..17 {
        let mode = if index % 2 == 0 { "any" } else { "all" };
        value = json!({mode: [value, {"is":{"genre":format!("N{index}")}}]});
    }
    let nested = json!({"all":[value]}).to_string();
    assert!(decode(&nested, None).is_err(), "depth cap rejects");

    let many = (0..257)
        .map(|_| json!({"is":{"loved":true}}))
        .collect::<Vec<_>>();
    let too_many = json!({"all": many}).to_string();
    let error = decode(&too_many, None).err().expect("node cap rejects");
    assert!(error.contains("too many"), "{error}");

    // A source snippet is cut on a char boundary at 200 bytes.
    let long = "é".repeat(120);
    let result = convert_text(&format!(
        r#"{{"all":[{{"is":{{"loved":true}}}},{{"is":{{"bpm":"{long}"}}}}]}}"#
    ));
    let note = result
        .notes
        .iter()
        .find(|note| note.reason == NspReason::UnknownField)
        .expect("unknown field note");
    assert!(note.source.len() <= MAX_SOURCE_BYTES);
    assert!(!note.source.is_empty());
}
