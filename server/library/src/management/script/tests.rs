use std::collections::BTreeMap;

use droppedneedle_kernel::runtime_config::sections::PathCompatibilitySettings;

use super::*;

fn vars(pairs: &[(&str, Value)]) -> Variables {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect()
}

/// `render_path` over a source, variables and the compatibility
/// settings: the Picard template renders and cleans, an empty
/// component or a bad format is refused, and a `..` value is replaced,
/// never followed.
#[test]
fn paths_render_or_are_refused() {
    let picard = vars(&[
        ("albumartist", Value::Text("AC/DC".into())),
        ("album", Value::Text("Back in Black".into())),
        ("year", Value::Text("1980".into())),
        ("album_disambiguation", Value::Text(String::new())),
        ("medium_format", Value::Text("CD".into())),
        ("medium_number", Value::Int(2)),
        ("track", Value::Int(7)),
        ("title", Value::Text("What: Now?".into())),
        ("ext", Value::Text("flac".into())),
    ]);
    let none = Variables::new();
    let not_a_number = vars(&[("track", Value::Text("x".into()))]);
    let dots = vars(&[("album", Value::Text("..".into()))]);
    // `Err(Some(text))`: refused with a message holding `text`.
    #[allow(clippy::type_complexity)]
    let cases: [(&str, &str, &Variables, bool, Result<&str, Option<&str>>); 5] = [
        (
            "picard template",
            crate::management::settings::PICARD_MULTI_DISC_NAMING_SOURCE,
            &picard,
            true,
            Ok("AC_DC/Back in Black (1980)/CD 02/07 - What_ Now_.flac"),
        ),
        ("empty component", "{album}/{title}", &none, true, Err(None)),
        (
            "bad format",
            "{track:02d}",
            &not_a_number,
            true,
            Err(Some("whole number")),
        ),
        ("dots", "{album}/x", &dots, true, Ok("_/x")),
        (
            "dots, not windows-safe",
            "{album}/x",
            &dots,
            false,
            Ok("_../x"),
        ),
    ];
    for (label, source, variables, windows_compatible, expected) in cases {
        let compat = PathCompatibilitySettings {
            windows_compatible,
            ..PathCompatibilitySettings::default()
        };
        let rendered = render_path(source, variables, &compat, "/m");
        match expected {
            Ok(path) => assert_eq!(rendered.expect(label), path, "{label}"),
            Err(text) => {
                let error = rendered.expect_err(label);
                if let Some(text) = text {
                    assert!(error.message.contains(text), "{label}: {}", error.message);
                }
            }
        }
    }
}

#[test]
fn tagging_program_sets_appends_and_branches() {
    let program = compile_tagging(
        "if eq(album, \"X\"):\n  set title = upper(title)\nelse:\n  delete title\nend\nappend genre = \"Rock\"\nset album = \"Y\"",
    )
    .expect("compiles");
    let mut fields = BTreeMap::from([
        ("album".to_owned(), vec!["X".to_owned()]),
        ("title".to_owned(), vec!["song".to_owned()]),
        ("genre".to_owned(), vec!["Pop".to_owned()]),
    ]);
    let protected = std::collections::BTreeSet::from(["album".to_owned()]);
    let refresh = |fields: &BTreeMap<String, Vec<String>>| {
        fields
            .iter()
            .map(|(name, values)| (name.clone(), Value::Text(values.join("; "))))
            .collect()
    };
    run_tagging(
        &program,
        &mut fields,
        &protected,
        &refresh,
        &mut Budget::default(),
    )
    .expect("runs");
    assert_eq!(fields["title"], vec!["SONG"]);
    assert_eq!(fields["genre"], vec!["Pop", "Rock"]);
    assert_eq!(fields["album"], vec!["X"]);
}

/// An empty value changes nothing: a set from a value the file lacks
/// keeps the tag, and only `delete` clears one.
#[test]
fn an_empty_value_leaves_its_field_as_it_is() {
    let program = compile_tagging(
        "set artist = album_artist_display\nset comment = \"\"\nappend genre = \"\"\ndelete title",
    )
    .expect("compiles");
    let mut fields = BTreeMap::from([
        ("artist".to_owned(), vec!["Radiohead".to_owned()]),
        ("comment".to_owned(), vec!["Ripped".to_owned()]),
        ("genre".to_owned(), vec!["Rock".to_owned()]),
        ("title".to_owned(), vec!["Paranoid Android".to_owned()]),
    ]);
    let refresh = |fields: &BTreeMap<String, Vec<String>>| {
        crate::management::profile::tagging_variables(fields, &Variables::new())
    };
    run_tagging(
        &program,
        &mut fields,
        &std::collections::BTreeSet::new(),
        &refresh,
        &mut Budget::default(),
    )
    .expect("runs");
    assert_eq!(fields["artist"], vec!["Radiohead"]);
    assert_eq!(fields["comment"], vec!["Ripped"]);
    assert_eq!(fields["genre"], vec!["Rock"]);
    assert!(fields["title"].is_empty());
}

#[test]
fn script_truncation_preserves_extension_and_blocks_dot_prefix() {
    // Truncating down to a Windows reserved stem (CON) then prefixing must
    // keep the `.flac` extension intact rather than chopping it to `.fla`.
    let win_short = PathCompatibilitySettings {
        windows_compatible: true,
        maximum_component_length: 8,
        ..PathCompatibilitySettings::default()
    };
    let v = vars(&[
        ("title", Value::Text("CON12345".into())),
        ("ext", Value::Text("flac".into())),
    ]);
    let rendered = render_path("{title}.{ext}", &v, &win_short, "/m").expect("renders");
    assert!(
        rendered.ends_with(".flac"),
        "extension must be preserved after reserved-name prefixing, got {rendered:?}"
    );
    assert!(rendered.len() <= 8, "must fit max_bytes, got {rendered:?}");
    assert!(
        !reserved(&rendered),
        "must not remain reserved, got {rendered:?}"
    );

    // Even when windows_compatible = false, `.`, `..`, `.recycle`
    // (case-folded), and `.droppedneedle-*` components must be prefixed.
    let unix = PathCompatibilitySettings {
        windows_compatible: false,
        ..PathCompatibilitySettings::default()
    };
    for (input, forbidden) in [
        (".", "."),
        ("..", ".."),
        (".recycle", ".recycle"),
        (".RECYCLE", ".recycle"),
        (".droppedneedle-management-abc", ".droppedneedle-"),
        (".DROPPEDNEEDLE-foo", ".droppedneedle-"),
    ] {
        let v = vars(&[("album", Value::Text(input.into()))]);
        let rendered = render_path("{album}/track.flac", &v, &unix, "/m")
            .unwrap_or_else(|e| panic!("input {input:?} should prefix safely, got err {e}"));
        let dir = rendered.split('/').next().unwrap();
        assert!(
            dir.starts_with('_'),
            "expected replacement prefix for {input:?}, got {dir:?}"
        );
        assert_ne!(dir.to_lowercase(), forbidden);
        assert!(!dir.to_lowercase().starts_with(".droppedneedle-"));
    }

    // Combined root + relative path exceeding maximum_path_length must be rejected.
    let max_255 = PathCompatibilitySettings {
        maximum_component_length: 255,
        maximum_path_length: 260,
        ..PathCompatibilitySettings::default()
    };
    assert!(
        check_path_limits("deep/sub/song.flac", &max_255, &"/r".repeat(130)).is_err(),
        "combined root + relative path exceeding maximum_path_length must be rejected"
    );
}

#[test]
fn fit_component_never_produces_dotfile_on_empty_stem() {
    // Multi-byte UTF-8 stems that truncate to 0 bytes must not become ".flac".
    let compat_8 = PathCompatibilitySettings {
        windows_compatible: false,
        maximum_component_length: 8,
        ..PathCompatibilitySettings::default()
    };
    let emoji = render_path(
        "{title}.{ext}",
        &vars(&[
            ("title", Value::Text("🎵".into())),
            ("ext", Value::Text("flac".into())),
        ]),
        &compat_8,
        "/m",
    )
    .expect("emoji renders");
    assert_eq!(emoji, "_.flac");

    let compat_7 = PathCompatibilitySettings {
        windows_compatible: false,
        maximum_component_length: 7,
        ..PathCompatibilitySettings::default()
    };
    let cjk = render_path(
        "{title}.{ext}",
        &vars(&[
            ("title", Value::Text("日本語".into())),
            ("ext", Value::Text("flac".into())),
        ]),
        &compat_7,
        "/m",
    )
    .expect("cjk renders");
    assert_eq!(cjk, "_.flac");

    // Space/dot-heavy stem trimmed to empty under windows_compatible must not become ".flac".
    let win_8 = PathCompatibilitySettings {
        windows_compatible: true,
        maximum_component_length: 8,
        ..PathCompatibilitySettings::default()
    };
    let dotted = fit_component_with_extension("   ...", Some(".flac"), 8, true, "_");
    assert_eq!(dotted, "_.flac");

    let rendered_dotted = render_path(
        "{title}.{ext}",
        &vars(&[
            ("title", Value::Text("   ...a".into())),
            ("ext", Value::Text("flac".into())),
        ]),
        &win_8,
        "/m",
    )
    .expect("dotted renders");
    assert!(!rendered_dotted.starts_with('.'), "got {rendered_dotted:?}");

    // When replacement itself won't fit with the extension, fall back without a leading dot.
    let wide_rep = PathCompatibilitySettings {
        windows_compatible: false,
        maximum_component_length: 8,
        separator_replacement: "____".to_owned(),
        ..PathCompatibilitySettings::default()
    };
    let fallback = render_path(
        "{title}.{ext}",
        &vars(&[
            ("title", Value::Text("🎵".into())),
            ("ext", Value::Text("flac".into())),
        ]),
        &wide_rep,
        "/m",
    )
    .expect("fallback renders");
    assert!(!fallback.starts_with('.'), "got {fallback:?}");
    assert!(fallback.len() <= 8, "got {fallback:?}");
}

#[test]
fn path_limits_account_for_staging_temp_and_allow_long_unrenamed_leaf() {
    // Deep directory + short filename whose final path fits 260 bytes,
    // but whose hidden staging temp (.droppedneedle-management-<16>.01.flac.tmp.flac = 59 bytes)
    // overflows 260 bytes.
    let tight_path = PathCompatibilitySettings {
        maximum_component_length: 255,
        maximum_path_length: 260,
        ..PathCompatibilitySettings::default()
    };
    let deep_dir = format!("{}/{}", "a".repeat(105), "b".repeat(105)); // 211 bytes
    let short_rel = format!("{deep_dir}/01.flac"); // abs with "/m" = 2 + 1 + 211 + 1 + 7 = 222 <= 260
    assert!(
        check_path_limits(&short_rel, &tight_path, "/m").is_err(),
        "staging temp expansion in deep directory must be caught by check_path_limits"
    );

    // Valid unrenamed 250-byte leaf filename under maximum_component_length = 255
    // must NOT be falsely rejected (hidden_path caps itself well below 255 bytes).
    let long_leaf_compat = PathCompatibilitySettings {
        maximum_component_length: 255,
        maximum_path_length: 4096,
        ..PathCompatibilitySettings::default()
    };
    let valid_250 = format!("Album/{}.flac", "x".repeat(245));
    assert!(
        check_path_limits(&valid_250, &long_leaf_compat, "/m").is_ok(),
        "valid 250-byte leaf under max_component=255 must be allowed"
    );
}

#[test]
fn empty_segments_collapse_while_edge_slashes_fail_and_acdc_stays_safe() {
    let compat = PathCompatibilitySettings::default();
    let collapsed = render_path(
        "{albumartist}/{album}/{disc_subtitle}/{track:02d} - {title}.{ext}",
        &vars(&[
            ("albumartist", Value::Text("AC/DC".into())),
            ("album", Value::Text("Back in Black".into())),
            ("disc_subtitle", Value::Text(String::new())),
            ("track", Value::Int(1)),
            ("title", Value::Text("Hells Bells".into())),
            ("ext", Value::Text("flac".into())),
        ]),
        &compat,
        "/music",
    )
    .expect("interior empty segment collapses");
    assert_eq!(collapsed, "AC_DC/Back in Black/01 - Hells Bells.flac");

    let look_alikes = vars(&[
        ("albumartist", Value::Text("AC／DC".into())),
        ("album", Value::Text("Who？".into())),
        ("track", Value::Int(1)),
        ("title", Value::Text("Ultra★Star\u{2028}".into())),
        ("ext", Value::Text("flac".into())),
    ]);
    let template = "{albumartist}/{album}/{track:02d} - {title}.{ext}";
    let transliterating_windows = PathCompatibilitySettings {
        replace_non_ascii: true,
        ..PathCompatibilitySettings::default()
    };
    assert_eq!(
        render_path(template, &look_alikes, &transliterating_windows, "/music")
            .expect("look-alikes render"),
        "AC_DC/Who_/01 - Ultra_Star_.flac"
    );
    let transliterating_unix = PathCompatibilitySettings {
        windows_compatible: false,
        ..transliterating_windows.clone()
    };
    assert_eq!(
        render_path(template, &look_alikes, &transliterating_unix, "/music")
            .expect("look-alikes render on unix"),
        "AC_DC/Who?/01 - Ultra*Star_.flac"
    );
    let plain_ascii = vars(&[
        ("albumartist", Value::Text("AC/DC".into())),
        ("album", Value::Text("Who?".into())),
        ("track", Value::Int(1)),
        ("title", Value::Text("Ultra*Star".into())),
        ("ext", Value::Text("flac".into())),
    ]);
    assert_eq!(
        render_path(template, &plain_ascii, &transliterating_windows, "/music")
            .expect("plain ASCII renders"),
        "AC_DC/Who_/01 - Ultra_Star.flac"
    );

    assert!(
        render_path(
            "/{title}.{ext}",
            &vars(&[
                ("title", Value::Text("Song".into())),
                ("ext", Value::Text("flac".into())),
            ]),
            &compat,
            "/music",
        )
        .is_err(),
        "literal leading slash must be refused"
    );
    assert!(
        render_path(
            "\\{title}.{ext}",
            &vars(&[
                ("title", Value::Text("Song".into())),
                ("ext", Value::Text("flac".into())),
            ]),
            &compat,
            "/music",
        )
        .is_err(),
        "literal leading backslash must be refused"
    );
    assert_eq!(
        render_path(
            "{year}/{title}.{ext}",
            &vars(&[
                ("year", Value::Text(String::new())),
                ("title", Value::Text("Song".into())),
                ("ext", Value::Text("flac".into())),
            ]),
            &compat,
            "/music",
        )
        .expect("empty leading optional token collapses"),
        "Song.flac"
    );
    assert!(
        render_path(
            "{album}/{title}",
            &vars(&[
                ("album", Value::Text("Album".into())),
                ("title", Value::Text(String::new())),
            ]),
            &compat,
            "/music",
        )
        .is_err(),
        "trailing slash must still be refused"
    );
}

#[test]
fn deunicode_title_case_contractions_and_initial_function() {
    assert_eq!(ascii_fold("Øresund"), "Oresund");
    assert_eq!(ascii_fold("Straße"), "Strasse");
    assert_eq!(ascii_fold("Łódź"), "Lodz");
    let jp = ascii_fold("坂本龍一");
    assert!(jp.is_ascii() && !jp.trim().is_empty(), "got {jp:?}");

    assert_eq!(title_case("don't stop believing"), "Don't Stop Believing");
    assert_eq!(title_case("it's a test"), "It's A Test");
    assert_eq!(title_case("it\u{2019}s fine"), "It\u{2019}s Fine");
    assert_eq!(title_case("'hello'"), "'Hello'");

    assert_eq!(initial_bucket("The Cure"), "C");
    assert_eq!(initial_bucket("A Perfect Circle"), "P");
    assert_eq!(initial_bucket("An Awesome Wave"), "A");
    assert_eq!(initial_bucket("The"), "T");
    assert_eq!(initial_bucket("Øresund"), "O");
    assert_eq!(initial_bucket("Édith Piaf"), "E");
    assert_eq!(initial_bucket("100 gecs"), "#");

    let expr = compile_expression("initial(\"The Cure\")", 1, 1).expect("compile");
    let val = evaluate(&expr, &Variables::new(), &mut Budget::default()).expect("eval");
    assert_eq!(val, Value::Text("C".into()));
}

#[test]
fn empty_leading_optional_and_vinyl_inch_normalization() {
    let compat = PathCompatibilitySettings::default();

    // 1. Literal leading '/' or '\' must be rejected at parse time.
    assert!(
        compile_naming("/{title}.{ext}").is_err(),
        "literal leading '/' must be rejected at parse time"
    );
    assert!(
        compile_naming("\\{title}.{ext}").is_err(),
        "literal leading '\\' must be rejected at parse time"
    );

    // 2. Empty leading optional segments collapse cleanly like mid-path segments,
    //    while empty leaf filename and all-empty segments remain refused.
    let path = render_path(
        "{release_type}/{albumartist}/{album}/{track:02d} - {title}.{ext}",
        &vars(&[
            ("release_type", Value::Text(String::new())),
            ("albumartist", Value::Text("Radiohead".into())),
            ("album", Value::Text("OK Computer".into())),
            ("track", Value::Int(1)),
            ("title", Value::Text("Airbag".into())),
            ("ext", Value::Text("flac".into())),
        ]),
        &compat,
        "/music",
    )
    .expect("empty leading optional segment must collapse");
    assert_eq!(path, "Radiohead/OK Computer/01 - Airbag.flac");

    assert!(
        render_path(
            "{release_type}/{year}/{disc_subtitle}",
            &vars(&[
                ("release_type", Value::Text(String::new())),
                ("year", Value::Text(String::new())),
                ("disc_subtitle", Value::Text(String::new())),
            ]),
            &compat,
            "/music",
        )
        .is_err(),
        "all-empty path must be rejected"
    );
    assert!(
        render_path(
            "{albumartist}/{album}/{disc_subtitle}",
            &vars(&[
                ("albumartist", Value::Text("Radiohead".into())),
                ("album", Value::Text("OK Computer".into())),
                ("disc_subtitle", Value::Text(String::new())),
            ]),
            &compat,
            "/music",
        )
        .is_err(),
        "blank leaf filename must be rejected"
    );

    // 3. Vinyl/medium inch-mark normalization strips `"` after ASCII digits outside quotes
    //    and round-trips with `scan::naming::is_disc_directory`.
    let render_disc = |medium: &str, title: &str| {
        render_path(
            "{medium_format} {disc:02d}/{title}.{ext}",
            &vars(&[
                ("medium_format", Value::Text(medium.into())),
                ("disc", Value::Int(1)),
                ("title", Value::Text(title.into())),
                ("ext", Value::Text("flac".into())),
            ]),
            &compat,
            "/music",
        )
        .expect("disc path renders")
    };
    let vinyl = render_disc("12\" Vinyl", "Song \"1999\" (Remix)");
    assert_eq!(vinyl, "12 Vinyl 01/Song _1999_ (Remix).flac");
    let disc_dir = vinyl.split('/').next().expect("disc dir");
    assert!(
        crate::scan::naming::is_disc_directory(disc_dir),
        "normalized disc folder '{disc_dir}' must parse as a disc directory"
    );
    assert_eq!(
        render_disc("7\" / 12\" Vinyl", "Track"),
        "7 _ 12 Vinyl 01/Track.flac"
    );
    assert_eq!(
        render_disc("5.25\" Floppy Disk", "Track"),
        "5.25 Floppy Disk 01/Track.flac"
    );
}
