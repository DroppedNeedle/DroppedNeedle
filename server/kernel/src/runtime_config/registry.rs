//! The section list: every settings section, once, by kind.
//!
//! The list classes each section (plain or secret; the indexers and the
//! plugins have their own store methods) and is the source of the stored
//! key list, the [`Listed`] impls that [`Live`](super::store::Live) reads
//! through, and the effects table. Adding a section means adding it here.

use super::effects::Effect;
use super::error::ConfigError;
use super::plain::Plain;
use super::secret_sections::*;
use super::sections::*;
use super::store::{ConfigStore, INSTANCE_ID_KEY};

/// A section on the list, which a [`Live`](super::store::Live) handle can
/// read.
pub trait Listed: Section + std::fmt::Debug + Send + Sync + 'static {
    /// Open the section from its stored value (`None` reads as the
    /// default). Plain sections decode; secret sections also decrypt.
    fn open(
        store: &ConfigStore,
        value: Option<&serde_json::Value>,
    ) -> Result<Plain<Self>, ConfigError>;
}

/// Walks the list.
pub trait Visitor {
    /// A section without secrets.
    fn plain<S: PlainSection + Listed>(&mut self);
    /// A section with secret fields.
    fn secret<S: SecretSection + Listed>(&mut self);
    /// The indexers, whose keys sit in a list.
    fn indexers(&mut self);
    /// The plugins, whose secrets the manifests name.
    fn plugins(&mut self);
}

macro_rules! section_list {
    (plain: [$($plain:ty),* $(,)?], secret: [$($secret:ty),* $(,)?] $(,)?) => {
        $(
            impl PlainSection for $plain {}

            impl Listed for $plain {
                fn open(
                    store: &ConfigStore,
                    value: Option<&serde_json::Value>,
                ) -> Result<Plain<Self>, ConfigError> {
                    store.open_plain(value)
                }
            }
        )*
        $(
            impl Listed for $secret {
                fn open(
                    store: &ConfigStore,
                    value: Option<&serde_json::Value>,
                ) -> Result<Plain<Self>, ConfigError> {
                    store.open_secret(value)
                }
            }
        )*

        /// The key of every section on the list.
        pub const SECTION_KEYS: &[&str] = &[
            $(<$plain as Section>::KEY,)*
            $(<$secret as Section>::KEY,)*
            <Indexers as Section>::KEY,
            <Plugins as Section>::KEY,
        ];

        /// Every settings key v3 stores: the sections plus the instance id.
        /// The one-time copy of `config.json` ([`super::ingest`]) copies
        /// only these and names any other key it leaves behind.
        pub const KNOWN_TOP_LEVEL_KEYS: &[&str] = &[
            $(<$plain as Section>::KEY,)*
            $(<$secret as Section>::KEY,)*
            <Indexers as Section>::KEY,
            <Plugins as Section>::KEY,
            INSTANCE_ID_KEY,
        ];

        /// Visit every section on the list.
        pub fn for_each(visitor: &mut impl Visitor) {
            $(visitor.plain::<$plain>();)*
            $(visitor.secret::<$secret>();)*
            visitor.indexers();
            visitor.plugins();
        }
    };
}

section_list! {
    plain: [
        UserPreferences,
        LibraryScanSchedule,
        FilesystemWatcher,
        ImportFolder,
        SoundAnalysisSettings,
        WantedWatcher,
        DeemixConnection,
        SourcePriority,
        UsenetBackendSetting,
        GetIt,
        SecuritySettings,
        NewAccounts,
        PublicAddress,
        ConnectApps,
        AppConnect,
        DownloadPolicy,
        MusicBrainzSettings,
        LyricsSettings,
        ListenBrainzSettings,
        InternalState,
        LibraryManagement,
        EditionPreferences,
        Appearance,
        Backups,
        Personalization,
        CustomCards,
    ],
    secret: [
        YouTubeConnection,
        SpotifySettings,
        EventsSettings,
        WrappedSettings,
        OidcConnection,
        LastFmSettings,
        TypedLibrary,
        AdvancedSettings,
        JellyfinConnection,
        NavidromeConnection,
        PlexConnection,
        SlskdConnection,
        DownloadClients,
        ProwlarrConnection,
        LidarrImportConnection,
        NotificationSettings,
        SonosSettings,
    ],
}

/// Every section that declares effects, with them.
#[must_use]
pub fn effects() -> Vec<(&'static str, &'static [Effect])> {
    struct Collect(Vec<(&'static str, &'static [Effect])>);

    impl Collect {
        fn add<S: Section>(&mut self) {
            if !S::EFFECTS.is_empty() {
                self.0.push((S::KEY, S::EFFECTS));
            }
        }
    }

    impl Visitor for Collect {
        fn plain<S: PlainSection + Listed>(&mut self) {
            self.add::<S>();
        }
        fn secret<S: SecretSection + Listed>(&mut self) {
            self.add::<S>();
        }
        fn indexers(&mut self) {
            self.add::<Indexers>();
        }
        fn plugins(&mut self) {
            self.add::<Plugins>();
        }
    }

    let mut collect = Collect(Vec::new());
    for_each(&mut collect);
    collect.0
}

/// The keys of the sections whose stored value does not read now, in list
/// order: what the work each one controls waits on. Opens nothing twice per
/// revision ([`super::store::Live::get`] keeps what it opened).
pub fn unreadable_sections(store: &ConfigStore) -> Vec<&'static str> {
    struct Unreadable<'a> {
        store: &'a ConfigStore,
        keys: Vec<&'static str>,
    }
    impl Unreadable<'_> {
        fn check<S: Listed>(&mut self) {
            if self.store.live::<S>().get().is_err() {
                self.keys.push(S::KEY);
            }
        }
    }
    impl Visitor for Unreadable<'_> {
        fn plain<S: PlainSection + Listed>(&mut self) {
            self.check::<S>();
        }
        fn secret<S: SecretSection + Listed>(&mut self) {
            self.check::<S>();
        }
        fn indexers(&mut self) {
            if self.store.get_indexers().is_err() {
                self.keys.push(<Indexers as Section>::KEY);
            }
        }
        fn plugins(&mut self) {}
    }
    let mut visitor = Unreadable {
        store,
        keys: Vec::new(),
    };
    for_each(&mut visitor);
    visitor.keys
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use serde::Serialize;
    use serde::de::DeserializeOwned;

    use super::*;
    use crate::runtime_config::Crypto;
    use crate::runtime_config::store::TestDir;

    #[test]
    fn every_key_is_listed_once() {
        let unique: HashSet<&str> = KNOWN_TOP_LEVEL_KEYS.iter().copied().collect();
        assert_eq!(unique.len(), KNOWN_TOP_LEVEL_KEYS.len());
        assert!(!KNOWN_TOP_LEVEL_KEYS.contains(&"key_check"));
    }

    /// Fills every string in `T`'s default with its own sentinel, wherever
    /// a sentinel decodes and is kept (a lenient enum swallows one).
    /// Returns the value and the sentinels its
    /// `Debug` does not show: those sit in `Secret` fields, so this finds
    /// the secrets from the type.
    fn fill<T: Default + Serialize + DeserializeOwned + std::fmt::Debug>(
        tag: &str,
    ) -> (T, Vec<String>) {
        let mut value = serde_json::to_value(T::default()).unwrap();
        let mut paths = Vec::new();
        string_paths(&value, &mut Vec::new(), &mut paths);
        let mut placed = Vec::new();
        for (index, path) in paths.iter().enumerate() {
            let sentinel = format!("sentinel-{tag}-{index}");
            let slot = slot(&mut value, path);
            let before = std::mem::replace(slot, serde_json::Value::String(sentinel.clone()));
            let kept = serde_json::from_value::<T>(value.clone())
                .ok()
                .and_then(|decoded| serde_json::to_string(&decoded).ok())
                .is_some_and(|text| text.contains(sentinel.as_str()));
            if kept {
                placed.push(sentinel);
            } else {
                *self::slot(&mut value, path) = before;
            }
        }
        let filled: T = serde_json::from_value(value).unwrap();
        let shown = format!("{filled:?}");
        let hidden = placed
            .into_iter()
            .filter(|sentinel| !shown.contains(sentinel.as_str()))
            .collect();
        (filled, hidden)
    }

    fn string_paths(value: &serde_json::Value, at: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
        match value {
            serde_json::Value::String(_) => out.push(at.clone()),
            serde_json::Value::Object(map) => {
                for (key, child) in map {
                    at.push(key.clone());
                    string_paths(child, at, out);
                    at.pop();
                }
            }
            _ => {}
        }
    }

    /// Walk every object leaf key whose default JSON shape is a `String`,
    /// `Null` (`Option<String>`), or `Array` (`Vec<String>`) so optional and
    /// multi-valued URL fields cannot slip past origin-binding exhaustiveness.
    fn url_candidate_paths(
        value: &serde_json::Value,
        at: &mut Vec<String>,
        out: &mut Vec<Vec<String>>,
    ) {
        match value {
            serde_json::Value::String(_)
            | serde_json::Value::Null
            | serde_json::Value::Array(_) => {
                if !at.is_empty() {
                    out.push(at.clone());
                }
            }
            serde_json::Value::Object(map) => {
                for (key, child) in map {
                    at.push(key.clone());
                    url_candidate_paths(child, at, out);
                    at.pop();
                }
            }
            _ => {}
        }
    }

    fn slot<'a>(value: &'a mut serde_json::Value, path: &[String]) -> &'a mut serde_json::Value {
        path.iter().fold(value, |at, key| &mut at[key.as_str()])
    }

    fn assert_absent(form: &str, text: &str, sentinels: &[String]) {
        for sentinel in sentinels {
            assert!(
                !text.contains(sentinel.as_str()),
                "{form} form holds secret {sentinel}: {text}"
            );
        }
    }

    struct NoLeaks {
        store: ConfigStore,
    }

    impl Visitor for NoLeaks {
        fn plain<S: PlainSection + Listed>(&mut self) {
            let (_, hidden) = fill::<S>(S::KEY);
            assert!(hidden.is_empty(), "{} holds a secret but is plain", S::KEY);
        }

        fn secret<S: SecretSection + Listed>(&mut self) {
            let (filled, hidden) = fill::<S>(S::KEY);
            assert!(!hidden.is_empty(), "{} shows no secret", S::KEY);
            let sealed = self.store.seal(filled, S::default()).unwrap();
            let stored = serde_json::to_string(&sealed).unwrap();
            assert_absent("stored", &stored, &hidden);
            let masked = self.store.mask_sealed(sealed).unwrap();
            let masked = serde_json::to_string(&masked).unwrap();
            assert_absent("masked", &masked, &hidden);
        }

        fn indexers(&mut self) {
            let (mut indexer, hidden) = fill::<NewznabIndexer>("indexer");
            assert!(!hidden.is_empty(), "an indexer shows no secret");
            indexer.id = String::new();
            self.store.save_indexer_blocking(indexer).unwrap();
            let stored = self.store.stored_text(Indexers::KEY).unwrap();
            assert_absent("stored", &stored, &hidden);
            let masked = serde_json::to_string(&self.store.get_indexers().unwrap()).unwrap();
            assert_absent("masked", &masked, &hidden);
        }

        fn plugins(&mut self) {
            let sentinel = "sentinel-plugin-secret".to_owned();
            let secret_keys: HashSet<String> = HashSet::from(["token".to_owned()]);
            let config = PluginConfig {
                enabled: true,
                settings: HashMap::from([
                    ("token".to_owned(), sentinel.clone()),
                    ("shown".to_owned(), "plain value".to_owned()),
                ]),
            };
            self.store
                .save_plugin_blocking("sentinel", config, &secret_keys)
                .unwrap();
            let stored = self.store.stored_text(Plugins::KEY).unwrap();
            assert_absent("stored", &stored, std::slice::from_ref(&sentinel));
            let masked = self
                .store
                .get_plugin_masked("sentinel", &secret_keys)
                .unwrap();
            let masked = serde_json::to_string(&masked).unwrap();
            assert_absent("masked", &masked, std::slice::from_ref(&sentinel));
        }
    }

    /// Every section on the list, its secrets filled with sentinels, holds
    /// none of them in its stored or its masked form.
    #[test]
    fn no_section_on_the_list_leaks_a_secret() {
        let dir = TestDir::new("leaks");
        let store =
            ConfigStore::scratch(dir.path(), Crypto::from_key_bytes(&[5u8; 32]).unwrap()).unwrap();
        for_each(&mut NoLeaks { store });
    }

    /// URL-like fields on `SecretSection`s that are DroppedNeedle's own OAuth
    /// callback endpoints rather than outbound targets where secrets are sent.
    const NON_TARGET_URL_FIELDS: &[(&str, &str)] = &[
        ("oidc_settings", "redirect_uri"),
        ("spotify_settings", "spotify_redirect_origin"),
        ("sonos_settings", "local_server_url"),
    ];

    fn is_url_like_field_name(path: &str) -> bool {
        let lower = path.to_ascii_lowercase();
        [
            "url", "uri", "issuer", "origin", "server", "endpoint", "host",
        ]
        .iter()
        .any(|cue| lower.contains(cue))
    }

    fn set_dotted(value: &mut serde_json::Value, dotted: &str, next: &str) {
        let parts: Vec<String> = dotted.split('.').map(str::to_owned).collect();
        *slot(value, &parts) = serde_json::Value::String(next.to_owned());
    }

    fn get_dotted<'a>(value: &'a serde_json::Value, dotted: &str) -> &'a str {
        let parts: Vec<&str> = dotted.split('.').collect();
        let found = parts.iter().fold(value, |at, key| &at[*key]);
        found
            .as_str()
            .unwrap_or_else(|| panic!("expected string at {dotted}"))
    }

    struct OriginCoverage {
        store: ConfigStore,
        seen_allowlist: HashSet<(&'static str, &'static str)>,
        tested_origin_bindings: usize,
        tested_indexers: bool,
    }

    impl Visitor for OriginCoverage {
        fn plain<S: PlainSection + Listed>(&mut self) {}

        fn secret<S: SecretSection + Listed>(&mut self) {
            let default_json = serde_json::to_value(S::default()).unwrap();
            let mut raw_paths = Vec::new();
            string_paths(&default_json, &mut Vec::new(), &mut raw_paths);
            let dotted_paths: HashSet<String> =
                raw_paths.iter().map(|parts| parts.join(".")).collect();

            // Identify secret field paths by marking every secret field via `secret_fields()`.
            let mut probe_section = S::default();
            let mut declared_fields: Vec<(&'static str, Option<&'static str>)> = Vec::new();
            for (index, field) in probe_section.secret_fields().into_iter().enumerate() {
                let marker = format!("__secret_marker_{index}__");
                *field.value.expose_mut() = marker;
                let bound_url = match field.binding {
                    SecretBinding::FixedHost => None,
                    SecretBinding::Origin { url_field, .. } => Some(url_field),
                };
                declared_fields.push((field.field, bound_url));
            }
            let marked_json = serde_json::to_value(&probe_section).unwrap();
            let mut secret_paths_ordered: Vec<String> = Vec::new();
            for (index, (field_name, _)) in declared_fields.iter().enumerate() {
                let marker = format!("__secret_marker_{index}__");
                let found = raw_paths
                    .iter()
                    .map(|parts| parts.join("."))
                    .find(|dotted| get_dotted(&marked_json, dotted) == marker)
                    .unwrap_or_else(|| {
                        panic!(
                            "{}: secret field #{index} ({field_name}) did not serialize as a JSON string",
                            S::KEY,
                        )
                    });
                let leaf = found.rsplit('.').next().unwrap();
                assert_eq!(
                    leaf,
                    *field_name,
                    "{}: SecretField.field must match wire JSON leaf key ({found})",
                    S::KEY
                );
                secret_paths_ordered.push(found);
            }
            let secret_path_set: HashSet<&str> =
                secret_paths_ordered.iter().map(String::as_str).collect();

            // Every declared `Origin { url_field }` must name a real string field in `S::default()`.
            let mut bound_url_fields: HashSet<&str> = HashSet::new();
            for (field_name, url_field) in &declared_fields {
                if let Some(url_field) = url_field {
                    assert!(
                        dotted_paths.contains(*url_field),
                        "{}: SecretField({field_name}) names nonexistent url_field {url_field:?}",
                        S::KEY
                    );
                    bound_url_fields.insert(url_field);
                }
            }

            // Every non-secret URL-like field (`String`, `Option<String>` -> `Null`, or
            // `Vec<String>` -> `Array`) must be bound by `SecretBinding::Origin` or
            // explicitly allowlisted in `NON_TARGET_URL_FIELDS`.
            let mut candidate_paths = Vec::new();
            url_candidate_paths(&default_json, &mut Vec::new(), &mut candidate_paths);
            for parts in &candidate_paths {
                let path = parts.join(".");
                if secret_path_set.contains(path.as_str()) {
                    continue;
                }
                if !is_url_like_field_name(&path) {
                    continue;
                }
                if bound_url_fields.contains(path.as_str()) {
                    continue;
                }
                if let Some(entry) = NON_TARGET_URL_FIELDS
                    .iter()
                    .find(|(sec, fld)| *sec == S::KEY && *fld == path.as_str())
                {
                    self.seen_allowlist.insert(*entry);
                    continue;
                }
                panic!(
                    "{}: URL-like field {path:?} is neither bound by SecretBinding::Origin \
                     nor listed in NON_TARGET_URL_FIELDS",
                    S::KEY
                );
            }

            // Live cross-origin / same-origin attack harness for every Origin-bound secret field.
            let sentinel = "origin-harness-sentinel-secret";
            let stored_url = "https://stored.example:8443/base";
            for (index, (field_name, url_field)) in declared_fields.iter().enumerate() {
                let Some(url_field) = *url_field else {
                    continue;
                };
                self.tested_origin_bindings += 1;
                let secret_path = &secret_paths_ordered[index];

                // Build a seeded section JSON (enable ntfy_allow_lan if present so scheme
                // downgrade http:// reaches seal()'s origin check instead of LAN validation).
                let make_json = |url_val: &str, secret_val: &str| {
                    let mut v = default_json.clone();
                    if let Some(obj) = v.as_object_mut()
                        && obj.contains_key("ntfy_allow_lan")
                    {
                        obj.insert("ntfy_allow_lan".to_owned(), serde_json::Value::Bool(true));
                    }
                    set_dotted(&mut v, url_field, url_val);
                    set_dotted(&mut v, secret_path, secret_val);
                    v
                };

                let seed: S = serde_json::from_value(make_json(stored_url, sentinel)).unwrap();
                self.store
                    .save_secret_blocking(seed)
                    .unwrap_or_else(|e| panic!("{} seed failed: {e}", S::KEY));

                let attacks = [
                    "https://evil.example:8443/base",
                    "https://stored.example:9443/base",
                    "http://stored.example:8443/base",
                    "https://stored.example.:8443/base",
                    "https://stored.example@evil.example:8443/base",
                    "https://@stored.example:8443/base",
                    "https://stored.example\\@evil.example:8443/base",
                    "",
                ];
                for bad_url in attacks {
                    let bad_json = make_json(bad_url, crate::runtime_config::SECRET_MASK);
                    let save_in: S = serde_json::from_value(bad_json.clone()).unwrap();
                    let save_err = self.store.save_secret_blocking(save_in).unwrap_err();
                    assert!(
                        matches!(save_err, ConfigError::Validation { .. }),
                        "{}.{field_name} save({bad_url:?}) must fail validation, got {save_err:?}",
                        S::KEY
                    );
                    let err_text = save_err.to_string();
                    assert!(
                        !err_text.contains(sentinel) && !err_text.contains("evil.example"),
                        "{}.{field_name} save error leaked secret/host: {err_text}",
                        S::KEY
                    );

                    let probe_in: crate::runtime_config::Masked<S> =
                        serde_json::from_value(bad_json).unwrap();
                    let unmask_err = self.store.unmask(probe_in).unwrap_err();
                    assert!(
                        matches!(
                            unmask_err,
                            ConfigError::Validation {
                                section,
                                field,
                                ..
                            } if section == S::KEY && field == *field_name
                        ),
                        "{}.{field_name} unmask({bad_url:?}) must fail validation on {field_name}, got {unmask_err:?}",
                        S::KEY
                    );
                    let err_text = unmask_err.to_string();
                    assert!(
                        !err_text.contains(sentinel) && !err_text.contains("evil.example"),
                        "{}.{field_name} unmask error leaked secret/host: {err_text}",
                        S::KEY
                    );
                }

                // Stored secret and URL must still be intact after all rejected saves.
                let mut raw = (*self.store.get_raw::<S>().unwrap()).clone();
                assert_eq!(
                    raw.secret_fields()[index].value.expose(),
                    sentinel,
                    "{}.{field_name} stored secret altered after rejected save",
                    S::KEY
                );

                // Benign same-origin mutations (path edit, uppercase host) must succeed on save & unmask.
                for benign_url in [
                    "https://stored.example:8443/other/path",
                    "https://STORED.EXAMPLE:8443/base",
                ] {
                    let ok_json = make_json(benign_url, crate::runtime_config::SECRET_MASK);
                    let probe_in: crate::runtime_config::Masked<S> =
                        serde_json::from_value(ok_json.clone()).unwrap();
                    let mut resolved = (*self.store.unmask(probe_in).unwrap()).clone();
                    assert_eq!(
                        resolved.secret_fields()[index].value.expose(),
                        sentinel,
                        "{}.{field_name} same-origin unmask({benign_url:?})",
                        S::KEY
                    );
                    let save_in: S = serde_json::from_value(ok_json).unwrap();
                    self.store
                        .save_secret_blocking(save_in)
                        .unwrap_or_else(|e| {
                            panic!(
                                "{}.{field_name} same-origin save({benign_url:?}) failed: {e}",
                                S::KEY
                            )
                        });
                }

                // Default-port equivalence (443 explicit vs implicit) must succeed.
                let default_seed: S =
                    serde_json::from_value(make_json("https://stored.example:443/base", sentinel))
                        .unwrap();
                self.store.save_secret_blocking(default_seed).unwrap();
                let implicit_port = make_json(
                    "https://stored.example/other",
                    crate::runtime_config::SECRET_MASK,
                );
                let probe_in: crate::runtime_config::Masked<S> =
                    serde_json::from_value(implicit_port.clone()).unwrap();
                let mut resolved = (*self.store.unmask(probe_in).unwrap()).clone();
                assert_eq!(resolved.secret_fields()[index].value.expose(), sentinel);
                let save_in: S = serde_json::from_value(implicit_port).unwrap();
                self.store.save_secret_blocking(save_in).unwrap();

                // Clearing secret or replacing with new plaintext on a new origin must succeed.
                let clear_new: S =
                    serde_json::from_value(make_json("https://moved.example:8443/base", ""))
                        .unwrap();
                self.store.save_secret_blocking(clear_new).unwrap();
                let rotate_new: S = serde_json::from_value(make_json(
                    "https://rotated.example:8443/base",
                    "rotated-secret",
                ))
                .unwrap();
                self.store.save_secret_blocking(rotate_new).unwrap();
                let mut rotated = (*self.store.get_raw::<S>().unwrap()).clone();
                assert_eq!(
                    rotated.secret_fields()[index].value.expose(),
                    "rotated-secret"
                );
            }
        }

        fn indexers(&mut self) {
            self.tested_indexers = true;
            let sentinel = "indexer-harness-sentinel";
            let id = self
                .store
                .save_indexer_blocking(NewznabIndexer {
                    name: "Harness".to_owned(),
                    url: "https://stored.example:8443/api".to_owned(),
                    api_key: crate::runtime_config::Secret::new(sentinel),
                    ..NewznabIndexer::default()
                })
                .unwrap();

            for bad_url in [
                "https://evil.example:8443/api",
                "https://stored.example:9443/api",
                "http://stored.example:8443/api",
                "https://stored.example.:8443/api",
                "https://stored.example@evil.example:8443/api",
                "https://@stored.example:8443/api",
                "https://stored.example\\@evil.example:8443/api",
                "",
            ] {
                let bad = NewznabIndexer {
                    id: id.clone(),
                    name: "Harness".to_owned(),
                    url: bad_url.to_owned(),
                    api_key: crate::runtime_config::Secret::new(crate::runtime_config::SECRET_MASK),
                    ..NewznabIndexer::default()
                };
                assert!(
                    matches!(
                        self.store.save_indexer_blocking(bad.clone()),
                        Err(ConfigError::Validation {
                            section: "indexers",
                            field: "api_key",
                            ..
                        })
                    ),
                    "indexer save({bad_url:?}) must fail validation"
                );
                let masked: crate::runtime_config::Masked<NewznabIndexer> =
                    serde_json::from_value(serde_json::to_value(&bad).unwrap()).unwrap();
                assert!(
                    matches!(
                        self.store.unmask_indexer(masked),
                        Err(ConfigError::Validation {
                            section: "indexers",
                            field: "api_key",
                            ..
                        })
                    ),
                    "indexer unmask({bad_url:?}) must fail validation"
                );
            }

            // Same-origin path edit succeeds on both save and unmask.
            let ok = NewznabIndexer {
                id: id.clone(),
                name: "Harness".to_owned(),
                url: "https://STORED.EXAMPLE:8443/v2/api".to_owned(),
                api_key: crate::runtime_config::Secret::new(crate::runtime_config::SECRET_MASK),
                ..NewznabIndexer::default()
            };
            let masked: crate::runtime_config::Masked<NewznabIndexer> =
                serde_json::from_value(serde_json::to_value(&ok).unwrap()).unwrap();
            let resolved = self.store.unmask_indexer(masked).unwrap();
            assert_eq!(resolved.api_key.expose(), sentinel);
            self.store.save_indexer_blocking(ok).unwrap();
        }

        fn plugins(&mut self) {}
    }

    /// Every URL-like field on every `SecretSection` is either origin-bound or
    /// allowlisted, and every origin-bound secret rejects cross-origin masks on
    /// both save and unmask while keeping benign same-origin edits working.
    #[test]
    fn secret_sections_url_origin_coverage() {
        let dir = TestDir::new("origin-coverage");
        let store =
            ConfigStore::scratch(dir.path(), Crypto::from_key_bytes(&[8u8; 32]).unwrap()).unwrap();
        let mut visitor = OriginCoverage {
            store,
            seen_allowlist: HashSet::new(),
            tested_origin_bindings: 0,
            tested_indexers: false,
        };
        for_each(&mut visitor);
        assert_eq!(
            visitor.tested_origin_bindings, 10,
            "expected all 10 Origin-bound secrets across the 9 URL-bearing SecretSections"
        );
        assert!(visitor.tested_indexers);
        for entry in NON_TARGET_URL_FIELDS {
            assert!(
                visitor.seen_allowlist.contains(entry),
                "stale NON_TARGET_URL_FIELDS entry: {entry:?}"
            );
        }
    }

    #[test]
    fn url_candidate_paths_surfaces_optional_and_vec_url_fields() {
        #[derive(Serialize)]
        struct Nested {
            backup_endpoint: Option<String>,
        }
        #[derive(Serialize)]
        struct Sample {
            plain_url: String,
            optional_server: Option<String>,
            fallback_urls: Vec<String>,
            nested: Nested,
            ignored_count: u32,
            ignored_flag: bool,
        }

        let json = serde_json::to_value(Sample {
            plain_url: String::new(),
            optional_server: None,
            fallback_urls: Vec::new(),
            nested: Nested {
                backup_endpoint: None,
            },
            ignored_count: 0,
            ignored_flag: false,
        })
        .unwrap();
        let mut paths = Vec::new();
        url_candidate_paths(&json, &mut Vec::new(), &mut paths);
        let dotted: HashSet<String> = paths.into_iter().map(|p| p.join(".")).collect();
        for expected in [
            "plain_url",
            "optional_server",
            "fallback_urls",
            "nested.backup_endpoint",
        ] {
            assert!(
                dotted.contains(expected),
                "missing candidate {expected:?} in {dotted:?}"
            );
            assert!(
                is_url_like_field_name(expected),
                "expected {expected:?} to match is_url_like_field_name"
            );
        }
        assert!(!dotted.contains("ignored_count"));
        assert!(!dotted.contains("ignored_flag"));
    }
}
