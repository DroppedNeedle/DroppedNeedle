-- Reusable custom Home cards (visual and code), per-user card-private KV
-- state, and admin-configured named read-only external feeds. All three
-- tables are owned by [app].

CREATE TABLE app_custom_cards (
    id TEXT PRIMARY KEY,
    owner_user_id TEXT REFERENCES auth_users(id) ON DELETE CASCADE,
    updated_by_user_id TEXT REFERENCES auth_users(id) ON DELETE SET NULL,
    scope TEXT NOT NULL CHECK (scope IN ('personal', 'house')),
    kind TEXT NOT NULL CHECK (kind IN ('visual', 'code')),
    stock TEXT NOT NULL DEFAULT 'plain' CHECK (stock IN ('plain', 'bordered', 'paper', 'torn')),
    title TEXT NOT NULL CHECK (length(title) BETWEEN 1 AND 60),
    description TEXT NOT NULL DEFAULT '' CHECK (length(description) <= 200),
    schema_version INTEGER NOT NULL DEFAULT 1 CHECK (schema_version >= 1),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision >= 1),
    default_width TEXT NOT NULL DEFAULT 'half' CHECK (default_width IN ('quarter', 'half', 'three_quarter', 'full')),
    default_rows INTEGER NOT NULL DEFAULT 1 CHECK (default_rows BETWEEN 1 AND 3),
    capabilities_json TEXT NOT NULL CHECK (json_valid(capabilities_json) AND octet_length(capabilities_json) <= 4096),
    definition_json TEXT NOT NULL CHECK (json_valid(definition_json) AND octet_length(definition_json) <= 131200),
    content_hash TEXT NOT NULL CHECK (length(content_hash) = 64 AND content_hash NOT GLOB '*[^0-9a-f]*'),
    source_kind TEXT NOT NULL DEFAULT 'authored' CHECK (source_kind IN ('authored', 'ejected', 'imported', 'house_copy')),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    CHECK ((scope = 'personal' AND owner_user_id IS NOT NULL) OR (scope = 'house' AND owner_user_id IS NULL)),
    CHECK (kind = 'visual' OR stock IN ('plain', 'bordered', 'paper'))
) STRICT;

-- Leading owner_user_id covers the FK and serves personal library listings.
CREATE INDEX idx_app_custom_cards_owner
    ON app_custom_cards(owner_user_id, updated_at DESC)
    WHERE owner_user_id IS NOT NULL;

-- Leading updated_by_user_id covers the SET NULL FK.
CREATE INDEX idx_app_custom_cards_updated_by
    ON app_custom_cards(updated_by_user_id)
    WHERE updated_by_user_id IS NOT NULL;

-- Serves house card catalog lookups without scanning personal cards.
CREATE INDEX idx_app_custom_cards_house
    ON app_custom_cards(updated_at DESC)
    WHERE scope = 'house';

CREATE TABLE app_custom_card_state (
    user_id TEXT NOT NULL REFERENCES auth_users(id) ON DELETE CASCADE,
    card_id TEXT NOT NULL REFERENCES app_custom_cards(id) ON DELETE CASCADE,
    key TEXT NOT NULL CHECK (length(key) BETWEEN 1 AND 64),
    value_json TEXT NOT NULL CHECK (json_valid(value_json) AND octet_length(value_json) <= 16384),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, card_id, key)
) STRICT;

-- PK covers user_id FK; explicit index covers card_id CASCADE FK.
CREATE INDEX idx_app_custom_card_state_card
    ON app_custom_card_state(card_id);

CREATE TABLE app_card_feeds (
    slug TEXT PRIMARY KEY CHECK (
        length(slug) BETWEEN 1 AND 48
        AND slug GLOB '[a-z0-9]*'
        AND slug NOT GLOB '*[^a-z0-9-]*'
    ),
    description TEXT NOT NULL DEFAULT '' CHECK (length(description) <= 200),
    url TEXT NOT NULL CHECK (octet_length(url) BETWEEN 8 AND 2048),
    format TEXT NOT NULL CHECK (format IN ('json', 'rss')),
    header_name TEXT NOT NULL DEFAULT '' CHECK (octet_length(header_name) <= 128),
    header_value_ciphertext TEXT NOT NULL DEFAULT '' CHECK (octet_length(header_value_ciphertext) <= 4096),
    cache_ttl_seconds INTEGER NOT NULL DEFAULT 300 CHECK (cache_ttl_seconds BETWEEN 60 AND 86400),
    allow_lan INTEGER NOT NULL DEFAULT 0 CHECK (allow_lan IN (0, 1)),
    allow_members INTEGER NOT NULL DEFAULT 0 CHECK (allow_members IN (0, 1)),
    updated_by_user_id TEXT REFERENCES auth_users(id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

-- Leading updated_by_user_id covers the SET NULL FK.
CREATE INDEX idx_app_card_feeds_updated_by
    ON app_card_feeds(updated_by_user_id)
    WHERE updated_by_user_id IS NOT NULL;

PRAGMA user_version = 207;
