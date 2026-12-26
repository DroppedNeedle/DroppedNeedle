//! The production `GatewayAudio` adapter over a scripted stream engine:
//! each protocol's fault mapping, that the translated parameters reach the
//! engine unchanged, and that the answer is framed by the plan the engine
//! ran. Range and HEAD framing is pinned on every stream route by the
//! library journey's range matrix.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use droppedneedle_compat::audio::GatewayAudio;
use droppedneedle_compat::body::AudioBody;
use droppedneedle_compat::subsonic::stream::{ServeError, serve};
use droppedneedle_media::stream::engine::{
    AudioSource, MediaBody, StreamEngine, StreamFault, StreamMedia, StreamOpen, StreamParams,
};

/// Scripted engine: scripted files, recorded opens, scripted faults.
#[derive(Clone)]
struct StubEngine {
    files: HashMap<String, (Vec<u8>, String, bool)>,
    opens: Arc<Mutex<Vec<StreamOpen>>>,
}

impl StubEngine {
    fn new() -> Self {
        let bytes: Vec<u8> = (0..100u8).collect();
        Self {
            files: HashMap::from([
                (
                    "song.mp3".to_owned(),
                    (bytes, "audio/mpeg".to_owned(), false),
                ),
                (
                    "landed.mp3".to_owned(),
                    (b"TRANSCODED".to_vec(), "audio/ogg".to_owned(), true),
                ),
            ]),
            opens: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn recorded(&self) -> Vec<StreamOpen> {
        self.opens.lock().expect("opens lock").clone()
    }
}

impl StreamEngine for StubEngine {
    async fn open_stream(
        &self,
        request: StreamOpen,
        _head_only: bool,
    ) -> Result<StreamMedia, StreamFault> {
        self.opens.lock().expect("opens lock").push(request.clone());
        match request.key.as_str() {
            "busy.mp3" => return Err(StreamFault::Capacity),
            "db-busy.mp3" => {
                return Err(StreamFault::Busy {
                    cause: "database busy".to_owned(),
                });
            }
            "refused.mp3" => return Err(StreamFault::Refused),
            "denied.mp3" => {
                return Err(StreamFault::Forbidden {
                    message: "Playback not allowed".to_owned(),
                });
            }
            "broken.mp3" => {
                return Err(StreamFault::Internal {
                    cause: "read /srv/music/broken.mp3: I/O error".to_owned(),
                });
            }
            _ => {}
        }
        let (bytes, content_type, transcoded) = self
            .files
            .get(&request.key)
            .cloned()
            .ok_or(StreamFault::NotFound)?;
        Ok(StreamMedia {
            content_type,
            total_len: if transcoded { 0 } else { bytes.len() as u64 },
            transcoded,
            estimated_len: transcoded.then_some(4_000),
            etag: None,
            body: MediaBody::Bytes(bytes),
            lease: None,
        })
    }
}

fn adapter(engine: &StubEngine) -> GatewayAudio<StubEngine> {
    GatewayAudio::new(Arc::new(engine.clone()))
}

fn header(headers: &[(String, String)], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.clone())
}

fn opus(estimate: bool) -> StreamParams {
    StreamParams {
        format: Some("opus".to_owned()),
        max_bitrate_kbps: Some(96),
        start_seconds: 12.5,
        estimate_content_length: estimate,
    }
}

#[tokio::test]
async fn adapters_map_faults_once_and_frame_by_the_plan_run() {
    let engine = StubEngine::new();
    let audio = adapter(&engine).for_caller("u1", true);
    let original = StreamParams::original();

    // Each fault maps once: a full pool is 429 with Retry-After, an
    // unknown id 404 or 70, a track the playback rule refuses the same, a
    // refusal 403 or 50, a server fault a logged 500 or code 0 with the
    // fixed text.
    let busy = serve(&audio, "busy.mp3", &original, None, false, None)
        .await
        .expect_err("pool full");
    assert!(matches!(busy, ServeError::CapacityFull));
    let busy = audio
        .play_jellyfin("busy.mp3", &original, None, false)
        .await;
    assert_eq!(busy.status, 429);
    assert_eq!(header(&busy.headers, "Retry-After").as_deref(), Some("1"));
    // Transient DB busy answers 503 + Retry-After: 1 on both Jellyfin and Subsonic
    // and never falls back to a plugin stream.
    let db_busy_jf = audio
        .play_jellyfin("db-busy.mp3", &original, None, false)
        .await;
    assert_eq!(db_busy_jf.status, 503);
    assert_eq!(
        header(&db_busy_jf.headers, "Retry-After").as_deref(),
        Some("1")
    );
    let Err(ServeError::Subsonic(db_busy_sub)) =
        serve(&audio, "db-busy.mp3", &original, None, false, None).await
    else {
        panic!("db-busy.mp3: expected Subsonic ServerFault::Busy");
    };
    assert_eq!(db_busy_sub.code, 0);
    assert!(db_busy_sub.is_server_fault());
    let (rendered_busy, _) = droppedneedle_compat::subsonic::failure(
        db_busy_sub,
        "stream",
        droppedneedle_compat::subsonic::SubsonicFormat::Json,
        None,
        &droppedneedle_compat::subsonic::Settings::default(),
    );
    assert_eq!(rendered_busy.status, 503);
    assert_eq!(
        header(&rendered_busy.headers, "Retry-After").as_deref(),
        Some("1")
    );
    for (key, jellyfin, subsonic) in [
        ("missing.mp3", 404, 70),
        ("refused.mp3", 404, 70),
        ("denied.mp3", 403, 50),
        ("broken.mp3", 500, 0),
    ] {
        let answer = audio.play_jellyfin(key, &original, None, false).await;
        assert_eq!(answer.status, jellyfin, "{key}");
        let Err(ServeError::Subsonic(error)) =
            serve(&audio, key, &original, None, false, None).await
        else {
            panic!("{key}: a protocol error");
        };
        assert_eq!(error.code, subsonic, "{key}");
        assert!(!error.message.contains("/srv/"), "{key}: {}", error.message);
    }
    // An unknown id is tried again as a plugin's; a refused one never is,
    // and the caller's rule reaches the engine.
    let tried = |key: &str| -> Vec<(AudioSource, bool)> {
        engine
            .recorded()
            .into_iter()
            .filter(|open| open.key == key)
            .map(|open| (open.source, open.restricted))
            .collect()
    };
    let (local, plugin) = ((AudioSource::Local, true), (AudioSource::Plugin, true));
    assert_eq!(tried("missing.mp3"), [local, plugin, local, plugin]);
    assert_eq!(tried("refused.mp3"), [local, local]);
    assert_eq!(tried("db-busy.mp3"), [local, local]);

    // The translated parameters reach the engine unchanged.
    let before = engine.recorded().len();
    audio
        .play_jellyfin("landed.mp3", &opus(false), None, false)
        .await;
    assert_eq!(engine.recorded()[before].params, opus(false));

    // A transcode landing is served whole as a live stream, never honours a
    // range, and never emits an estimated Content-Length on either protocol.
    let landed = audio
        .play_jellyfin("landed.mp3", &opus(true), Some("bytes=0-1"), false)
        .await;
    assert_eq!(landed.status, 200);
    assert_eq!(
        header(&landed.headers, "Accept-Ranges").as_deref(),
        Some("none")
    );
    assert!(header(&landed.headers, "Content-Length").is_none());
    assert!(matches!(landed.body, AudioBody::Live(_)));
    assert_eq!(landed.body.collect().await.unwrap(), b"TRANSCODED");
    for estimate in [true, false] {
        let served = serve(&audio, "landed.mp3", &opus(estimate), None, false, None)
            .await
            .expect("transcodes");
        assert_eq!(served.content_type, "audio/ogg");
        assert!(header(&served.headers, "Content-Length").is_none());
        assert_eq!(
            header(&served.headers, "Cache-Control").as_deref(),
            Some("no-store")
        );
        assert!(matches!(served.body, AudioBody::Live(_)));
        assert_eq!(served.body.collect().await.unwrap(), b"TRANSCODED");
    }

    // A transcode request the engine served direct is framed as direct.
    let direct = audio
        .play_jellyfin("song.mp3", &opus(false), Some("bytes=0-1"), false)
        .await;
    assert_eq!(direct.status, 206);
    assert_eq!(
        header(&direct.headers, "Accept-Ranges").as_deref(),
        Some("bytes")
    );
    let served = serve(
        &audio,
        "song.mp3",
        &opus(true),
        Some("bytes=0-1"),
        false,
        None,
    )
    .await
    .expect("serves");
    assert_eq!(
        (served.status, served.content_type.as_str()),
        (206, "audio/mpeg")
    );
    assert_eq!(
        header(&served.headers, "Content-Length").as_deref(),
        Some("2")
    );
}

use crate::common::bundles::NoRemote;

#[tokio::test]
async fn real_gateway_streams_the_asked_span_from_the_file() {
    use droppedneedle_media::stream::leases::TranscodeGate;
    use droppedneedle_media::stream::transcode::{FfmpegTranscoder, ProcessSpawner};

    let root = crate::common::bundles::StreamFolder::new("compat-stream").await;
    root.put("song.mp3", &(0..100u8).collect::<Vec<_>>());
    let gateway = Arc::new(root.gateway(
        NoRemote,
        FfmpegTranscoder::new(
            ProcessSpawner::with_path("ffmpeg".into()),
            Arc::new(TranscodeGate::new()),
        ),
        false,
    ));
    let audio = GatewayAudio::new(gateway).for_caller("u1", false);

    let got = audio
        .play_jellyfin(
            "song.mp3",
            &StreamParams::original(),
            Some("bytes=10-19"),
            false,
        )
        .await;
    assert_eq!(got.status, 206);
    assert!(
        matches!(got.body, AudioBody::Live(_)),
        "files stream, never load whole"
    );
    assert_eq!(
        got.body.collect().await.unwrap(),
        (10..20u8).collect::<Vec<_>>()
    );

    let served = serve(
        &audio,
        "song.mp3",
        &StreamParams::original(),
        Some("bytes=-5"),
        false,
        None,
    )
    .await
    .expect("serves");
    assert_eq!(
        header(&served.headers, "Content-Length").as_deref(),
        Some("5")
    );
    assert_eq!(
        served.body.collect().await.unwrap(),
        (95..100u8).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn unscoped_share_audio_never_falls_back_to_plugin() {
    let engine = StubEngine::new();
    let unscoped = adapter(&engine);
    let err = serve(
        &unscoped,
        "missing.mp3",
        &StreamParams::original(),
        None,
        false,
        None,
    )
    .await
    .expect_err("missing local track fails");
    assert!(matches!(err, ServeError::Subsonic(e) if e.code == 70));
    let jf = unscoped
        .play_jellyfin("missing.mp3", &StreamParams::original(), None, false)
        .await;
    assert_eq!(jf.status, 404);
    let tried: Vec<AudioSource> = engine.recorded().into_iter().map(|r| r.source).collect();
    assert_eq!(
        tried,
        vec![AudioSource::Local, AudioSource::Local],
        "unscoped share audio must never fall back to AudioSource::Plugin"
    );
}

#[tokio::test]
async fn restricted_compat_plugin_fallback_enforces_may_play() {
    use crate::common::ScratchDir;
    use crate::common::plugin_fakes::FakeLauncher;
    use crate::common::probe::Probe as _;
    use droppedneedle_kernel::jobs::queue::JobQueue;
    use droppedneedle_library::scan::coordinator::SharedResolver;
    use droppedneedle_library::scan::models::EffectivePolicy;
    use droppedneedle_library::scan::roots::{LibraryRoot, RootRegistry};
    use droppedneedle_media::stream::gateway::{Gateway, PluginStreams};
    use droppedneedle_media::stream::leases::TranscodeGate;
    use droppedneedle_media::stream::local_files::LibraryFiles;
    use droppedneedle_media::stream::transcode::{FfmpegTranscoder, ProcessSpawner};
    use droppedneedle_plugins::host::PluginHost;
    use droppedneedle_plugins::protocol::methods;

    let root = crate::common::bundles::StreamFolder::new("compat-plugin-may-play").await;
    root.put("secret.flac", b"UNAPPROVED-LIBRARY-TRACK");
    let platform = root.platform();
    let plugins_dir = ScratchDir::new("compat-plugin-dir");
    let plugin_folder = plugins_dir.join("p1");
    std::fs::create_dir_all(&plugin_folder).unwrap();
    std::fs::write(
        plugin_folder.join("plugin.toml"),
        "[plugin]\n\
         name = \"p1\"\n\
         api_version = 2\n\
         entrypoint = \"plugin:P1\"\n\
         capabilities = [\"streaming_source\"]\n",
    )
    .unwrap();

    let launcher = Arc::new(FakeLauncher::new());
    let queue = JobQueue::new(platform.db.clone(), platform.clock.clone());
    let host = PluginHost::new(
        plugins_dir.to_path_buf(),
        Arc::clone(&platform.settings),
        launcher.clone(),
        droppedneedle_plugins::wiring::tick_store(platform),
        crate::common::library::library_core(platform, queue),
    );
    host.load_all();
    host.update_settings("p1", true, HashMap::new()).unwrap();
    launcher.runtime("p1").answer(
        methods::RESOLVE_STREAM,
        Ok(serde_json::json!({
            "path": root.path().join("secret.flac").to_string_lossy()
        })),
    );

    let roots = SharedResolver::new(RootRegistry::new(
        vec![LibraryRoot::new(
            "root-stream",
            root.path().to_path_buf(),
            EffectivePolicy::Automatic,
        )],
        true,
        "rev-compat-plugin",
    ));
    let gateway = Arc::new(Gateway::new(
        LibraryFiles::new(platform.db.clone(), platform.clock.clone(), roots),
        PluginStreams {
            host: Arc::clone(&host),
            no_redirect: platform.http.public_direct_no_redirect().clone(),
            spool_dir: platform.config.temp_dir.clone(),
        },
        NoRemote,
        FfmpegTranscoder::new(
            ProcessSpawner::with_path("ffmpeg".into()),
            Arc::new(TranscodeGate::new()),
        ),
        platform.settings.live(),
        false,
    ));
    let restricted = GatewayAudio::new(Arc::clone(&gateway)).for_caller("u-restricted", true);

    // Request a non-local id so compat falls through from Local (NotFound) to Plugin.
    let sub = serve(
        &restricted,
        "mbid-recording-1",
        &StreamParams::original(),
        None,
        false,
        None,
    )
    .await
    .expect_err("unapproved library file via plugin must be refused on Subsonic");
    assert!(matches!(sub, ServeError::Subsonic(e) if e.code == 70));

    let jf = restricted
        .play_jellyfin("mbid-recording-1", &StreamParams::original(), None, false)
        .await;
    assert_eq!(
        jf.status, 404,
        "unapproved library file via plugin must return 404 on Jellyfin"
    );

    // Once the album is added for u-restricted, both Subsonic and Jellyfin serve it.
    platform.db.exec(
        "INSERT INTO auth_users (id, display_name, role, library_mode, created_at) \
         VALUES ('u-restricted', 'Restricted User', 'user', 'own', 0)",
        [],
    );
    platform.db.exec(
        "INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) \
         VALUES ('u-restricted', 'album-stream', 'added', 0)",
        [],
    );
    let sub_ok = serve(
        &restricted,
        "mbid-recording-1",
        &StreamParams::original(),
        None,
        false,
        None,
    )
    .await
    .expect("approved library file via plugin succeeds on Subsonic");
    assert_eq!(
        sub_ok.body.collect().await.unwrap(),
        b"UNAPPROVED-LIBRARY-TRACK"
    );
    let jf_ok = restricted
        .play_jellyfin("mbid-recording-1", &StreamParams::original(), None, false)
        .await;
    assert_eq!(jf_ok.status, 200);
    assert_eq!(
        jf_ok.body.collect().await.unwrap(),
        b"UNAPPROVED-LIBRARY-TRACK"
    );
}

#[test]
fn transcode_decision_matches_aac_alac_vorbis_direct() {
    use droppedneedle_compat::jellyfin::builders::media_source;
    use droppedneedle_compat::jellyfin::views::TrackView;
    use droppedneedle_compat::subsonic::advanced::{Policy, negotiate};
    use droppedneedle_compat::subsonic::media::client_info::{
        CodecLimitation, CodecProfile, DirectPlayProfile, TranscodingProfile,
    };
    use droppedneedle_compat::subsonic::records::ClientInfo;
    use droppedneedle_compat::subsonic::views::ViewTrack;

    let policy = Policy {
        transcoding_enabled: true,
        ffmpeg_available: true,
        max_bitrate_kbps: 320,
    };
    let mp3_tx = TranscodingProfile {
        container: "mp3".to_owned(),
        audio_codec: "mp3".to_owned(),
        protocol: "http".to_owned(),
        max_audio_channels: None,
    };
    let make_track = |fmt: &str, bit_depth: Option<i64>, bitrate: Option<i64>| ViewTrack {
        file_id: "f1".to_owned(),
        title: "Track".to_owned(),
        file_format: Some(fmt.to_owned()),
        bit_depth,
        bitrate,
        duration_seconds: 180.0,
        channels: Some(2),
        ..ViewTrack::default()
    };
    let make_client = |containers: &[&str], codecs: &[&str], max_bps: Option<i64>| ClientInfo {
        name: "Test".to_owned(),
        platform: "Test".to_owned(),
        max_audio_bitrate: max_bps,
        max_transcoding_audio_bitrate: None,
        direct_play_profiles: vec![DirectPlayProfile {
            containers: containers.iter().map(|s| (*s).to_owned()).collect(),
            audio_codecs: codecs.iter().map(|s| (*s).to_owned()).collect(),
            protocols: vec!["http".to_owned()],
            max_audio_channels: None,
        }],
        transcoding_profiles: vec![mp3_tx.clone()],
        codec_profiles: Vec::new(),
    };

    // AAC in m4a: direct-plays for m4a/aac, transcodes for m4a/alac.
    let aac = make_track("m4a", None, Some(256));
    let dec = negotiate(&aac, &make_client(&["m4a", "mp4"], &["aac"], None), policy);
    assert!(
        dec.answer.can_direct_play,
        "AAC m4a must direct-play: {:?}",
        dec.answer
    );
    let src = dec.answer.source_stream.as_ref().expect("source_stream");
    assert_eq!((src.container.as_str(), src.codec.as_str()), ("m4a", "aac"));
    let mismatch = negotiate(&aac, &make_client(&["m4a"], &["alac"], None), policy);
    assert!(!mismatch.answer.can_direct_play && mismatch.answer.can_transcode);

    // ALAC in m4a: direct-plays for m4a/alac, transcodes for m4a/aac.
    let alac = make_track("m4a", Some(16), Some(900));
    let dec = negotiate(&alac, &make_client(&["m4a"], &["alac"], None), policy);
    assert!(
        dec.answer.can_direct_play,
        "ALAC m4a must direct-play: {:?}",
        dec.answer
    );
    let src = dec.answer.source_stream.as_ref().expect("source_stream");
    assert_eq!(
        (src.container.as_str(), src.codec.as_str()),
        ("m4a", "alac")
    );
    let mismatch = negotiate(&alac, &make_client(&["m4a", "mp4"], &["aac"], None), policy);
    assert!(!mismatch.answer.can_direct_play && mismatch.answer.can_transcode);

    // Vorbis in ogg: direct-plays for ogg/vorbis, transcodes for ogg/opus.
    let vorbis = make_track("ogg", None, Some(192));
    let dec = negotiate(&vorbis, &make_client(&["ogg"], &["vorbis"], None), policy);
    assert!(
        dec.answer.can_direct_play,
        "Vorbis ogg must direct-play: {:?}",
        dec.answer
    );
    let src = dec.answer.source_stream.as_ref().expect("source_stream");
    assert_eq!(
        (src.container.as_str(), src.codec.as_str()),
        ("ogg", "vorbis")
    );
    let mismatch = negotiate(&vorbis, &make_client(&["ogg"], &["opus"], None), policy);
    assert!(!mismatch.answer.can_direct_play && mismatch.answer.can_transcode);

    // Opus in .opus: direct-plays for container=ogg, codec=opus.
    let opus = make_track("opus", None, Some(128));
    let dec = negotiate(&opus, &make_client(&["ogg"], &["opus"], None), policy);
    assert!(
        dec.answer.can_direct_play,
        "Opus must direct-play for ogg/opus: {:?}",
        dec.answer
    );
    let src = dec.answer.source_stream.as_ref().expect("source_stream");
    assert_eq!(
        (src.container.as_str(), src.codec.as_str()),
        ("opus", "opus")
    );

    // CodecProfile named "aac" applies to AAC-in-m4a and rejects 256kbps when <= 192000.
    let mut limited = make_client(&["m4a"], &["aac"], None);
    limited.codec_profiles.push(CodecProfile {
        profile_type: "AudioCodec".to_owned(),
        name: "aac".to_owned(),
        limitations: vec![CodecLimitation {
            name: "audioBitrate".to_owned(),
            comparison: "LessThanEqual".to_owned(),
            values: vec!["192000".to_owned()],
            required: true,
        }],
    });
    let dec = negotiate(&aac, &limited, policy);
    assert!(
        !dec.answer.can_direct_play && dec.answer.can_transcode,
        "aac codecProfile bitrate cap must apply to AAC-in-m4a: {:?}",
        dec.answer
    );

    // Unknown source bitrate with explicit maxAudioBitrate cap must transcode,
    // and corrupt tiny durations / i64::MAX ceilings must never overflow or wrap.
    let unknown = make_track("flac", Some(16), None);
    let dec = negotiate(
        &unknown,
        &make_client(&["flac"], &["flac"], Some(128_000)),
        policy,
    );
    assert!(
        !dec.answer.can_direct_play && dec.answer.can_transcode,
        "unknown bitrate under maxAudioBitrate=128000 must transcode: {:?}",
        dec.answer
    );
    let mut corrupt = make_track("flac", Some(16), None);
    corrupt.file_size_bytes = 2_400_000;
    corrupt.duration_seconds = 1e-300;
    let dec_cap = negotiate(
        &corrupt,
        &make_client(&["flac"], &["flac"], Some(128_000)),
        policy,
    );
    assert!(
        !dec_cap.answer.can_direct_play && dec_cap.answer.can_transcode,
        "corrupt duration under maxAudioBitrate=128000 must fall back to transcode: {:?}",
        dec_cap.answer
    );
    let dec_max = negotiate(
        &corrupt,
        &make_client(&["flac"], &["flac"], Some(i64::MAX)),
        policy,
    );
    assert!(
        dec_max.answer.can_direct_play,
        "i64::MAX ceiling must saturate as uncapped sentinel without overflowing: {:?}",
        dec_max.answer
    );

    // Jellyfin media_source reports container vs codec accurately for ogg/vorbis, m4a/aac, m4a/alac.
    for (fmt, bit_depth, want_codec) in [
        ("ogg", None, "vorbis"),
        ("m4a", None, "aac"),
        ("m4a", Some(16), "alac"),
    ] {
        let tv = TrackView {
            file_id: "f1".to_owned(),
            title: "T".to_owned(),
            file_format: Some(fmt.to_owned()),
            bit_depth,
            ..TrackView::default()
        };
        let ms = media_source(&tv, "item-1", true);
        assert_eq!(
            ms.media_streams[0].codec.as_deref(),
            Some(want_codec),
            "Jellyfin media_stream codec for {fmt}/{bit_depth:?}"
        );
    }
}
