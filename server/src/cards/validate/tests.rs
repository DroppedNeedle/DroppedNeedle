use std::collections::BTreeMap;

use super::super::models::{
    CardAction, CardPluginCapability, CustomBlockCode, MAX_CUSTOM_BLOCK_HEIGHT,
    MAX_CUSTOM_BLOCK_HTML_BYTES, MIN_CUSTOM_BLOCK_HEIGHT, VisualBand, VisualBlock, VisualBlockKind,
    VisualSource,
};
use super::*;

#[test]
fn code_manifest_requires_dn_card_script_and_validates_fields() {
    assert!(validate_code_html("<div>Hello</div>", None).is_err());

    let valid = r#"<!doctype html>
<script id="dn-card" type="application/json">
{
  "api": 1,
  "name": "Hi-Fi Deck",
  "sizes": ["half", "three_quarter"],
  "rows": [1, 2],
  "stock": "paper",
  "reads": ["player.now", "library.albums"],
  "does": ["play", "queue", "control", "open", "favorite", "rate"],
  "storage": true,
  "plugins": [{ "plugin": "home-assistant", "method": "POST", "path": "amp/power" }],
  "feeds": ["living-room-amp"],
  "settings": [{ "id": "room", "type": "text", "label": "Room name", "default": "Den" }]
}
</script>
<script type="module">console.log(window.dn);</script>"#;
    let parsed = validate_code_html(valid, None).expect("valid manifest");
    assert_eq!(parsed.name, "Hi-Fi Deck");
    assert_eq!(parsed.stock, CardStock::Paper);
    assert_eq!(parsed.default_width, WidgetWidth::Half);
    assert_eq!(parsed.default_rows, 1);
    assert!(parsed.capabilities.storage);
    assert!(!parsed.capabilities.uses_personal_sources);

    // Omitting sizes on a paper card defaults to half + three_quarter (omitting full).
    let paper_default_sizes =
        r#"<script type="application/json" id="dn-card">{"api":1,"name":"Paper"}</script>"#;
    let parsed_paper =
        validate_code_html(paper_default_sizes, Some(CardStock::Paper)).expect("paper default");
    assert_eq!(
        parsed_paper.capabilities.sizes,
        vec![WidgetWidth::Half, WidgetWidth::ThreeQuarter]
    );

    // Reject unknown read id (camelCase from old draft must be rejected).
    let bad_read = r#"<script type="application/json" id="dn-card">{"api":1,"name":"X","reads":["smartPlaylists.list"]}</script>"#;
    assert!(validate_code_html(bad_read, None).is_err());

    // Accept canonical snake_case smart_playlists.list and flag uses_personal_sources.
    let smart_read = r#"<script type="application/json" id="dn-card">{"api":1,"name":"X","reads":["smart_playlists.list"]}</script>"#;
    let smart = validate_code_html(smart_read, None).expect("snake_case smart_playlists.list");
    assert!(smart.capabilities.uses_personal_sources);

    // Accept Sound & Audio Health reads; sound.clock is strictly caller-private.
    let sound_clock_read = r#"<script type="application/json" id="dn-card">{"api":1,"name":"Clock","reads":["sound.clock"]}</script>"#;
    let sound_clock = validate_code_html(sound_clock_read, None).expect("sound.clock read");
    assert!(sound_clock.capabilities.uses_personal_sources);

    let sound_tags_health = r#"<script type="application/json" id="dn-card">{"api":1,"name":"Tags","reads":["sound.tags","admin.audio_health"]}</script>"#;
    let parsed_tags =
        validate_code_html(sound_tags_health, None).expect("sound.tags + audio_health");
    assert!(!parsed_tags.capabilities.uses_personal_sources);

    // Reject control characters other than \t, \r, \n.
    let with_nul = "<script type=\"application/json\" id=\"dn-card\">{\"api\":1,\"name\":\"X\"}</script>\u{0007}";
    assert!(validate_code_html(with_nul, None).is_err());
}

#[test]
fn content_hash_changes_on_metadata_edit() {
    let h1 = compute_content_hash(1, "A", "", CardStock::Plain, WidgetWidth::Half, 1, "{}");
    let h2 = compute_content_hash(1, "B", "", CardStock::Plain, WidgetWidth::Half, 1, "{}");
    let h3 = compute_content_hash(1, "A", "", CardStock::Paper, WidgetWidth::Half, 1, "{}");
    assert_eq!(h1.len(), 64);
    assert_ne!(h1, h2);
    assert_ne!(h1, h3);
}

fn visual_with_blocks(sources: Vec<VisualSource>, blocks: Vec<VisualBlock>) -> CardDefinition {
    use super::super::models::{VisualBandRatio, VisualColumn};
    CardDefinition::Visual(VisualCardDefinition {
        version: 1,
        sources,
        bands: vec![VisualBand {
            id: "b1".to_owned(),
            ratio: VisualBandRatio::One,
            columns: vec![VisualColumn { blocks }],
        }],
    })
}

fn custom_block(id: &str, code: CustomBlockCode) -> VisualBlock {
    VisualBlock {
        id: id.to_owned(),
        kind: VisualBlockKind::Custom,
        source: None,
        field: None,
        text: None,
        show_at: Vec::new(),
        options: BTreeMap::new(),
        code: Some(code),
    }
}

fn base_code(html: &str) -> CustomBlockCode {
    CustomBlockCode {
        html: html.to_owned(),
        height: None,
        reads: Vec::new(),
        does: Vec::new(),
        storage: false,
        plugins: Vec::new(),
        feeds: Vec::new(),
    }
}

#[test]
fn visual_custom_blocks_roll_up_capabilities_and_allow_stored_budget() {
    use super::super::models::{CustomCardScope, PluginMethod, ResolvedCardMeta};

    let plugin_a = CardPluginCapability {
        plugin: "home-assistant".to_owned(),
        method: PluginMethod::Post,
        path: "amp/power".to_owned(),
    };
    let plugin_b = CardPluginCapability {
        plugin: "amp-bridge".to_owned(),
        method: PluginMethod::Get,
        path: "status".to_owned(),
    };

    let mut code1 = base_code("<div>\t\nHello\r\n</div>");
    code1.height = Some(MIN_CUSTOM_BLOCK_HEIGHT);
    code1.reads = vec!["player.now".to_owned(), "smart_playlists.list".to_owned()];
    code1.does = vec![CardAction::Play, CardAction::Control];
    code1.storage = true;
    code1.plugins = vec![plugin_a.clone()];
    code1.feeds = vec!["living-room-amp".to_owned()];

    let mut code2 = base_code("<section>Second block</section>");
    code2.height = Some(MAX_CUSTOM_BLOCK_HEIGHT);
    // Overlapping capabilities across distinct blocks deduplicate cleanly.
    code2.reads = vec!["player.now".to_owned(), "library.stats".to_owned()];
    code2.does = vec![CardAction::Play, CardAction::Favorite];
    code2.plugins = vec![plugin_a.clone(), plugin_b.clone()];
    code2.feeds = vec!["living-room-amp".to_owned(), "vinyl-blog".to_owned()];

    let def = visual_with_blocks(
        vec![VisualSource {
            id: "a".to_owned(),
            read: "listening.recent".to_owned(),
            params: BTreeMap::new(),
            label: None,
        }],
        vec![custom_block("c1", code1), custom_block("c2", code2)],
    );

    let validated = validate_card(
        CustomCardKind::Visual,
        "Studio + Code",
        "",
        CardStock::Bordered,
        WidgetWidth::Half,
        1,
        def,
    )
    .expect("valid custom blocks");

    let caps = &validated.capabilities;
    assert!(caps.has_custom_code);
    assert!(caps.uses_personal_sources);
    assert!(caps.storage);
    assert_eq!(
        caps.reads,
        vec![
            "library.stats",
            "listening.recent",
            "player.now",
            "smart_playlists.list",
        ]
    );
    assert_eq!(
        caps.does,
        vec![CardAction::Play, CardAction::Control, CardAction::Favorite]
    );
    assert_eq!(caps.plugins, vec![plugin_b, plugin_a]);
    assert_eq!(caps.feeds, vec!["living-room-amp", "vinyl-blog"]);
    assert!(card_runs_code(validated.kind, caps));

    let meta = ResolvedCardMeta {
        id: "cc_1".to_owned(),
        scope: CustomCardScope::Personal,
        kind: CustomCardKind::Visual,
        stock: CardStock::Bordered,
        title: "Studio + Code".to_owned(),
        content_hash: "0".repeat(64),
        capabilities: caps.clone(),
    };
    assert!(meta.runs_code());

    // Three 16 KiB custom blocks with escaped quotes exceed 64 KiB JSON but stay under 131,200 B.
    let big_html = format!("<div data-x=\"{}\">ok</div>", "\"".repeat(15_000));
    assert!(big_html.len() <= MAX_CUSTOM_BLOCK_HTML_BYTES);
    let big_def = visual_with_blocks(
        Vec::new(),
        vec![
            custom_block("c1", base_code(&big_html)),
            custom_block("c2", base_code(&big_html)),
            custom_block("c3", base_code(&big_html)),
        ],
    );
    let big_validated = validate_card(
        CustomCardKind::Visual,
        "Three Large Blocks",
        "",
        CardStock::Plain,
        WidgetWidth::Half,
        1,
        big_def,
    )
    .expect("three 16 KiB blocks fit under MAX_STORED_DEFINITION_BYTES");
    assert!(big_validated.definition_json.len() > MAX_DEFINITION_BYTES as usize);
    assert!(big_validated.definition_json.len() <= MAX_STORED_DEFINITION_BYTES);
}

#[test]
fn visual_custom_blocks_reject_invalid_payloads_and_limits() {
    use super::super::models::PluginMethod;

    let check_err = |def: CardDefinition, needle: &str| {
        let err = validate_card(
            CustomCardKind::Visual,
            "Bad Card",
            "",
            CardStock::Plain,
            WidgetWidth::Half,
            1,
            def,
        )
        .expect_err("expected validation failure");
        assert!(
            err.message.contains(needle),
            "expected error containing {needle:?}, got {:?}",
            err.message
        );
    };

    // Pure visual card has has_custom_code = false.
    let pure = validate_card(
        CustomCardKind::Visual,
        "Pure",
        "",
        CardStock::Plain,
        WidgetWidth::Half,
        1,
        visual_with_blocks(
            Vec::new(),
            vec![VisualBlock {
                id: "h1".to_owned(),
                kind: VisualBlockKind::Headline,
                source: None,
                field: None,
                text: Some("Hi".to_owned()),
                show_at: Vec::new(),
                options: BTreeMap::new(),
                code: None,
            }],
        ),
    )
    .expect("pure visual");
    assert!(!pure.capabilities.has_custom_code);
    assert!(!card_runs_code(pure.kind, &pure.capabilities));

    // 1. Custom block missing code payload.
    check_err(
        visual_with_blocks(
            Vec::new(),
            vec![VisualBlock {
                id: "c1".to_owned(),
                kind: VisualBlockKind::Custom,
                source: None,
                field: None,
                text: None,
                show_at: Vec::new(),
                options: BTreeMap::new(),
                code: None,
            }],
        ),
        "must include a code payload",
    );

    // 2. Non-custom block carrying a code payload.
    check_err(
        visual_with_blocks(
            Vec::new(),
            vec![VisualBlock {
                id: "h1".to_owned(),
                kind: VisualBlockKind::Headline,
                source: None,
                field: None,
                text: Some("Hi".to_owned()),
                show_at: Vec::new(),
                options: BTreeMap::new(),
                code: Some(base_code("<p>hi</p>")),
            }],
        ),
        "Only custom blocks may carry a code payload.",
    );

    // 3. Empty / whitespace-only HTML.
    check_err(
        visual_with_blocks(Vec::new(), vec![custom_block("c1", base_code("   \n\t "))]),
        "HTML cannot be empty",
    );

    // 4. HTML > 16 KiB.
    let huge = "a".repeat(MAX_CUSTOM_BLOCK_HTML_BYTES + 1);
    check_err(
        visual_with_blocks(Vec::new(), vec![custom_block("c1", base_code(&huge))]),
        "16384-byte limit",
    );

    // 5. Control char in HTML.
    check_err(
        visual_with_blocks(
            Vec::new(),
            vec![custom_block("c1", base_code("<div>\u{0007}</div>"))],
        ),
        "control characters",
    );

    // 6. Height below min (39) and above max (481).
    let mut low_h = base_code("<div>hi</div>");
    low_h.height = Some(MIN_CUSTOM_BLOCK_HEIGHT - 1);
    check_err(
        visual_with_blocks(Vec::new(), vec![custom_block("c1", low_h)]),
        "height must be between",
    );
    let mut high_h = base_code("<div>hi</div>");
    high_h.height = Some(MAX_CUSTOM_BLOCK_HEIGHT + 1);
    check_err(
        visual_with_blocks(Vec::new(), vec![custom_block("c1", high_h)]),
        "height must be between",
    );

    // 7. More than 3 custom blocks.
    check_err(
        visual_with_blocks(
            Vec::new(),
            vec![
                custom_block("c1", base_code("<div>1</div>")),
                custom_block("c2", base_code("<div>2</div>")),
                custom_block("c3", base_code("<div>3</div>")),
                custom_block("c4", base_code("<div>4</div>")),
            ],
        ),
        "at most 3 custom code blocks",
    );

    // 8. Unknown read, duplicate read in one block, and > MAX_READS merged.
    let mut bad_read = base_code("<div>hi</div>");
    bad_read.reads = vec!["not.a.read".to_owned()];
    check_err(
        visual_with_blocks(Vec::new(), vec![custom_block("c1", bad_read)]),
        "Unknown read feed",
    );

    let mut dup_read = base_code("<div>hi</div>");
    dup_read.reads = vec!["player.now".to_owned(), "player.now".to_owned()];
    check_err(
        visual_with_blocks(Vec::new(), vec![custom_block("c1", dup_read)]),
        "Duplicate read feed",
    );

    let mut many_reads_1 = base_code("<div>1</div>");
    many_reads_1.reads = vec![
        "library.stats".to_owned(),
        "library.albums".to_owned(),
        "library.artists".to_owned(),
        "library.tracks".to_owned(),
        "library.genres".to_owned(),
    ];
    let mut many_reads_2 = base_code("<div>2</div>");
    many_reads_2.reads = vec![
        "library.decades".to_owned(),
        "library.formats".to_owned(),
        "player.now".to_owned(),
        "discover.pick".to_owned(),
    ];
    check_err(
        visual_with_blocks(
            Vec::new(),
            vec![
                custom_block("c1", many_reads_1),
                custom_block("c2", many_reads_2),
            ],
        ),
        "at most 8 reads",
    );

    // 9. Duplicate action within block.
    let mut dup_action = base_code("<div>hi</div>");
    dup_action.does = vec![CardAction::Play, CardAction::Play];
    check_err(
        visual_with_blocks(Vec::new(), vec![custom_block("c1", dup_action)]),
        "must not repeat actions",
    );

    // 10. Invalid plugin name, invalid plugin path, duplicate plugin.
    let mut bad_plugin = base_code("<div>hi</div>");
    bad_plugin.plugins = vec![CardPluginCapability {
        plugin: "Bad_Plugin".to_owned(),
        method: PluginMethod::Get,
        path: "ok".to_owned(),
    }];
    check_err(
        visual_with_blocks(Vec::new(), vec![custom_block("c1", bad_plugin)]),
        "Invalid plugin name",
    );

    let mut bad_path = base_code("<div>hi</div>");
    bad_path.plugins = vec![CardPluginCapability {
        plugin: "amp".to_owned(),
        method: PluginMethod::Get,
        path: "../secret".to_owned(),
    }];
    check_err(
        visual_with_blocks(Vec::new(), vec![custom_block("c1", bad_path)]),
        "Invalid plugin route path",
    );

    let mut dup_plugin = base_code("<div>hi</div>");
    let p = CardPluginCapability {
        plugin: "amp".to_owned(),
        method: PluginMethod::Get,
        path: "status".to_owned(),
    };
    dup_plugin.plugins = vec![p.clone(), p];
    check_err(
        visual_with_blocks(Vec::new(), vec![custom_block("c1", dup_plugin)]),
        "must not repeat the same plugin route",
    );

    // 11. Invalid feed slug, duplicate feed slug, and > MAX_FEEDS merged.
    let mut bad_feed = base_code("<div>hi</div>");
    bad_feed.feeds = vec!["Bad_Slug".to_owned()];
    check_err(
        visual_with_blocks(Vec::new(), vec![custom_block("c1", bad_feed)]),
        "Invalid feed slug",
    );

    let mut dup_feed = base_code("<div>hi</div>");
    dup_feed.feeds = vec!["my-feed".to_owned(), "my-feed".to_owned()];
    check_err(
        visual_with_blocks(Vec::new(), vec![custom_block("c1", dup_feed)]),
        "Duplicate feed slug",
    );

    let mut feeds_1 = base_code("<div>1</div>");
    feeds_1.feeds = vec![
        "feed-1".to_owned(),
        "feed-2".to_owned(),
        "feed-3".to_owned(),
    ];
    let mut feeds_2 = base_code("<div>2</div>");
    feeds_2.feeds = vec!["feed-4".to_owned(), "feed-5".to_owned()];
    check_err(
        visual_with_blocks(
            Vec::new(),
            vec![custom_block("c1", feeds_1), custom_block("c2", feeds_2)],
        ),
        "at most 4 named feeds",
    );
}
