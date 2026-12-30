//! Unit tests for SABnzbd path remapping, NZB validation, and response scrubbing.

use std::path::{Path, PathBuf};

use super::client::{NZB_HEAD_BYTES, looks_like_nzb, release_gone_status, snippet_of};
use super::mount::{category_dir, exact_local_storage, is_absolute_dir, posix_parts};
use crate::usenet::sabnzbd_models::Category;

#[test]
fn a_storage_path_cannot_climb_out_of_the_mount() {
    assert_eq!(
        posix_parts("/complete/../../etc/./job\\..\\x"),
        ["complete", "etc", "job", "x"]
    );
}

#[test]
fn only_a_document_rooted_in_nzb_looks_like_one() {
    const DOCTYPE: &str = r#"<!DOCTYPE nzb PUBLIC "-//newzBin//DTD NZB 1.1//EN" "http://www.newzbin.com/DTD/nzb/nzb-1.1.dtd">"#;
    let long_comment = format!("<!-- {} -->", "x".repeat(2_000));
    let truncated_prologue = format!(
        r#"<?xml version="1.0"?><!-- {}"#,
        "x".repeat(NZB_HEAD_BYTES)
    );
    let nzbs = [
        r#"<nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file/></nzb>"#.to_owned(),
        format!(r#"<?xml version="1.0" encoding="utf-8"?>{DOCTYPE}<nzb>"#),
        format!("<?xml version=\"1.0\"?>\r\n{DOCTYPE}\r\n<nzb>"),
        format!("\u{feff}<?xml version=\"1.0\"?>{DOCTYPE}<nzb>"),
        "  \n<?XML version=\"1.0\"?><NZB>".to_owned(),
        r#"<?xml version="1.0"?><n:nzb xmlns:n="http://www.newzbin.com/DTD/2003/nzb">"#.to_owned(),
        r#"<?xml version="1.0"?><!-- <error code="300"/> --><nzb>"#.to_owned(),
        format!(r#"<?xml version="1.0"?>{long_comment}{DOCTYPE}<nzb>"#),
        r#"<?xml version="1.0"?><!DOCTYPE nzb [ <!ENTITY a "x>y"> ]><nzb>"#.to_owned(),
        // The head fills NZB_HEAD_BYTES inside the prologue: the earlier test decides.
        truncated_prologue[..NZB_HEAD_BYTES].to_owned(),
        "text ahead <nzb>".to_owned(),
    ];
    for nzb in &nzbs {
        assert!(looks_like_nzb(nzb.as_bytes()), "{nzb:.80}");
    }
    let others = [
        r#"<?xml version="1.0" encoding="UTF-8"?><error code="300" description="No such item"/>"#
            .to_owned(),
        "<?xml version=\"1.0\"?>\n<error code=\"300\"/>".to_owned(),
        "\u{feff}<?xml version=\"1.0\"?><ERROR code=\"300\"/>".to_owned(),
        r#"<?xml version="1.0"?><newznab:error code="300"/>"#.to_owned(),
        format!(r#"<?xml version="1.0"?>{long_comment}<error code="300"/>"#),
        r#"<?xml version="1.0"?>No such item"#.to_owned(),
        r#"<?xml version="1.0"?><rss><nzb/></rss>"#.to_owned(),
        "<html><body>API limit reached</body></html>".to_owned(),
        r#"{"error":"nzb"}"#.to_owned(),
        String::new(),
    ];
    for other in &others {
        assert!(!looks_like_nzb(other.as_bytes()), "{other:.80}");
    }
}

#[test]
fn a_missing_release_is_told_from_a_refusal() {
    let gone = br#"<?xml version="1.0"?><error code="300" description="No such item"/>"#;
    let key =
        br#"<?xml version="1.0"?><error code="100" description="Incorrect user credentials"/>"#;
    let limit = br#"<?xml version="1.0"?><error code="500" description="Request limit reached"/>"#;
    let disabled = br#"<?xml version="1.0"?><error code="410" description="Indexer is disabled"/>"#;
    for (status, body, expected) in [
        (404, &b""[..], true),
        (410, b"", true),
        (404, b"<html>", true),
        (400, gone, true),
        (422, gone, true),
        (404, limit, false),
        (404, key, false),
        (410, disabled, false),
        (410, limit, false),
        (400, key, false),
        (400, b"", false),
        (401, gone, false),
        (403, gone, false),
        (429, gone, false),
        (500, gone, false),
        (503, gone, false),
    ] {
        assert_eq!(release_gone_status(status, body), expected, "{status}");
    }
}

#[test]
fn a_body_is_scrubbed_before_it_is_cut() {
    let key = "0123456789abcdef0123456789abcdef";
    let body = format!("{}https://x/fetch/{key}", "-".repeat(180));
    let snippet = snippet_of(body.as_bytes());
    assert!(!snippet.contains("0123"), "{snippet}");
}

#[test]
fn is_absolute_dir_accepts_only_safe_absolute_roots() {
    for valid in [
        "/media/music/complete",
        "/media/music/complete/",
        "D:\\Music\\Complete",
        "D:/Music/Complete",
        "\\\\nas\\music",
        "//nas/music",
        "\\\\nas\\music\\sub",
    ] {
        assert!(is_absolute_dir(valid), "expected valid: {valid:?}");
    }
    for invalid in [
        "",
        "music",
        "/",
        "\\",
        "/.",
        "/..",
        "/media/music/..",
        "D:\\Music\\..",
        "\\\\nas\\music\\..",
        "/media/music/complete*",
        "/media/music/complete/*",
        "D:music",
        "\\music",
        "\\\\nas",
        "\\\\nas\\",
        "//nas",
        "//nas/.",
    ] {
        assert!(!is_absolute_dir(invalid), "expected invalid: {invalid:?}");
    }
}

#[test]
fn exact_local_storage_rejects_empty_root_parent_segments_and_siblings() {
    let mount = Path::new("/mount");
    assert_eq!(
        exact_local_storage(
            mount,
            "/media/music/complete/",
            "/media/music/complete/droppedneedle-t1-0",
        ),
        Some(PathBuf::from("/mount/droppedneedle-t1-0"))
    );
    assert_eq!(
        exact_local_storage(
            mount,
            "D:\\Music\\Complete",
            "D:\\Music\\Complete\\droppedneedle-t1-0",
        ),
        Some(PathBuf::from("/mount/droppedneedle-t1-0"))
    );
    assert_eq!(
        exact_local_storage(
            mount,
            "\\\\nas\\music",
            "\\\\nas\\music\\droppedneedle-t1-0",
        ),
        Some(PathBuf::from("/mount/droppedneedle-t1-0"))
    );
    assert_eq!(
        exact_local_storage(
            Path::new(""),
            "/media/music/complete",
            "/media/music/complete/droppedneedle-t1-0",
        ),
        None,
        "empty mount must never probe relative to the working directory"
    );
    for (root, storage) in [
        ("/", "/media/music/complete/droppedneedle-t1-0"),
        ("\\", "/media/music/complete/droppedneedle-t1-0"),
        ("/.", "/media/music/complete/droppedneedle-t1-0"),
        ("/..", "/media/music/complete/droppedneedle-t1-0"),
        (
            "/media/music/..",
            "/media/music/complete/droppedneedle-t1-0",
        ),
        (
            "/media/music/complete",
            "/media/music/complete/../other/droppedneedle-t1-0",
        ),
        (
            "/media/music/complete",
            "/media/music/complete-2/droppedneedle-t1-0",
        ),
        ("/media/music/complete", "/media/music/complete"),
    ] {
        assert_eq!(
            exact_local_storage(mount, root, storage),
            None,
            "expected None for root={root:?}, storage={storage:?}"
        );
    }
}

#[test]
fn category_dir_prefers_exact_name_before_case_folding() {
    let categories = vec![
        Category {
            name: "AUDIO".to_owned(),
            dir: "/media/folded".to_owned(),
            ..Category::default()
        },
        Category {
            name: "audio".to_owned(),
            dir: "/media/exact".to_owned(),
            ..Category::default()
        },
    ];
    assert_eq!(category_dir(&categories, "audio"), Some("/media/exact"));
    assert_eq!(category_dir(&categories, "Audio"), Some("/media/folded"));
    assert_eq!(category_dir(&categories, ""), None);
}
