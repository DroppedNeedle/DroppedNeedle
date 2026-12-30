//! OpenSubsonic transcoding v1: the getTranscodeDecision policy and the
//! sealed parameters getTranscodeStream accepts.
//!
//! The decision is pure: it compares one track with the client's
//! direct-play, transcoding and codec profiles. The parameters it hands
//! out are sealed with the config key and expire after five minutes; they
//! name the user and the file, so they cannot be replayed for another
//! track or account.

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde::{Deserialize, Serialize};

use super::error::SubsonicError;
use super::media::client_info::{CodecLimitation, DirectPlayProfile};
use super::records::{ClientInfo, StreamDetailsData, TranscodeDecisionData};
use super::views::ViewTrack;
use crate::audio_format::{FormatSpec, format_spec};
use droppedneedle_kernel::runtime_config::{Crypto, crypto::CIPHER_PREFIX};
use droppedneedle_media::stream::transcode::{
    MIN_BITRATE_KBPS, OutFormat, UNCAPPED_SENTINEL_KBPS, effective_bitrate_kbps,
};

/// How long sealed parameters stay valid.
const TOKEN_TTL_SECONDS: i64 = 5 * 60;
/// Output formats the transcoder produces.
const OUTPUT_FORMATS: [&str; 2] = ["mp3", "opus"];
/// Protocols a profile may name.
const PROTOCOLS: [&str; 2] = ["http", "hls"];
/// Limitation names a codec profile may use.
const LIMITATION_NAMES: [&str; 5] = [
    "audioChannels",
    "audioBitrate",
    "audioProfile",
    "audioSamplerate",
    "audioBitdepth",
];
/// Comparisons a limitation may use.
const COMPARISONS: [&str; 4] = ["Equals", "NotEquals", "LessThanEqual", "GreaterThanEqual"];

/// Server-side switches the decision honors.
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    /// Transcoding allowed at all.
    pub transcoding_enabled: bool,
    /// ffmpeg present.
    pub ffmpeg_available: bool,
    /// Server quality ceiling, kbps.
    pub max_bitrate_kbps: i64,
}

/// What the sealed parameters let the stream route do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Token {
    user_id: String,
    file_id: String,
    direct: bool,
    out_format: Option<String>,
    bitrate_kbps: Option<i64>,
    expires_at: i64,
}

fn invalid(message: &str) -> SubsonicError {
    SubsonicError::new(10, message)
}

fn known_protocol(protocol: &str) -> bool {
    PROTOCOLS
        .iter()
        .any(|known| protocol.eq_ignore_ascii_case(known))
}

/// Profile channel limit: `0` and `None` both mean no limit.
fn max_channels(value: Option<i64>) -> Option<i64> {
    value.filter(|&max| max > 0)
}

/// Map a transcoding profile's `(audioCodec, container)` to a format our
/// transcoder produces.
fn transcode_output(audio_codec: &str, container: &str) -> Option<OutFormat> {
    match (
        audio_codec.to_ascii_lowercase().as_str(),
        container.to_ascii_lowercase().as_str(),
    ) {
        ("mp3", "" | "mp3") => Some(OutFormat::Mp3),
        ("opus", "" | "ogg" | "opus") => Some(OutFormat::Opus),
        _ => None,
    }
}

/// Reject malformed client descriptions with code 10.
pub fn validate(client: &ClientInfo) -> Result<(), SubsonicError> {
    let bad_text = |value: &str| value.is_empty() || value.len() > 256;
    if bad_text(&client.name) || bad_text(&client.platform) {
        return Err(invalid("Invalid transcode client information"));
    }
    for value in [
        client.max_audio_bitrate,
        client.max_transcoding_audio_bitrate,
    ]
    .into_iter()
    .flatten()
    {
        // 0 means "no limit" (Feishin sends it).
        if value != 0 && !(1..=1_000_000_000).contains(&value) {
            return Err(invalid("Invalid transcode bitrate"));
        }
    }
    if client.direct_play_profiles.len() > 100 || client.transcoding_profiles.len() > 100 {
        return Err(invalid("Too many transcode profiles"));
    }
    // 0 means "no limit" (Symfonium sends it).
    let bad_channels = |value: Option<i64>| value.is_some_and(|n| !(0..=128).contains(&n));
    for profile in &client.direct_play_profiles {
        if profile
            .protocols
            .iter()
            .any(|protocol| !known_protocol(protocol))
            || bad_channels(profile.max_audio_channels)
        {
            return Err(invalid("Invalid direct-play profile"));
        }
    }
    for profile in &client.transcoding_profiles {
        if !known_protocol(&profile.protocol) || bad_channels(profile.max_audio_channels) {
            return Err(invalid("Invalid transcoding profile"));
        }
    }
    for profile in &client.codec_profiles {
        if profile.profile_type != "AudioCodec" || profile.limitations.len() > 100 {
            return Err(invalid("Invalid codec profile"));
        }
        for limitation in &profile.limitations {
            if !LIMITATION_NAMES.contains(&limitation.name.as_str())
                || !COMPARISONS.contains(&limitation.comparison.as_str())
                || limitation.values.is_empty()
                || limitation.values.len() > 100
            {
                return Err(invalid("Invalid codec limitation"));
            }
        }
    }
    Ok(())
}

fn channels(track: &ViewTrack) -> i64 {
    track.channels.unwrap_or(2)
}

fn direct_profile_matches(
    profile: &DirectPlayProfile,
    track: &ViewTrack,
    spec: Option<FormatSpec<'_>>,
) -> bool {
    let container_ok = profile.containers.is_empty()
        || spec.is_some_and(|spec| {
            profile
                .containers
                .iter()
                .any(|candidate| spec.matches_container(candidate))
        });
    let codec_ok = profile.audio_codecs.is_empty()
        || spec.is_some_and(|spec| {
            profile
                .audio_codecs
                .iter()
                .any(|candidate| spec.matches_codec(candidate))
        });
    container_ok
        && codec_ok
        && (profile.protocols.is_empty()
            || profile
                .protocols
                .iter()
                .any(|protocol| protocol.eq_ignore_ascii_case("http")))
        && max_channels(profile.max_audio_channels).is_none_or(|max| channels(track) <= max)
}

fn track_effective_kbps(track: &ViewTrack) -> Option<i64> {
    let size = (track.file_size_bytes > 0).then_some(track.file_size_bytes as u64);
    effective_bitrate_kbps(track.bitrate, size, track.duration_seconds)
}

fn limitation_allows(limitation: &CodecLimitation, track: &ViewTrack) -> bool {
    let actual = match limitation.name.as_str() {
        "audioChannels" => track.channels,
        "audioBitrate" => track_effective_kbps(track).map(|kbps| kbps.saturating_mul(1000)),
        "audioSamplerate" => track.sample_rate,
        "audioBitdepth" => track.bit_depth,
        _ => None,
    };
    let Some(actual) = actual else {
        return false;
    };
    let text = actual.to_string();
    match limitation.comparison.as_str() {
        "Equals" => limitation.values.contains(&text),
        "NotEquals" => !limitation.values.contains(&text),
        comparison => {
            let Some(expected) = limitation
                .values
                .first()
                .and_then(|value| value.parse::<f64>().ok())
            else {
                return false;
            };
            let actual = actual as f64;
            if comparison == "LessThanEqual" {
                actual <= expected
            } else {
                actual >= expected
            }
        }
    }
}

fn codec_profiles_allow(
    client: &ClientInfo,
    track: &ViewTrack,
    spec: Option<FormatSpec<'_>>,
) -> bool {
    client
        .codec_profiles
        .iter()
        .filter(|profile| spec.is_some_and(|spec| spec.matches_codec(&profile.name)))
        .flat_map(|profile| profile.limitations.iter())
        .filter(|limitation| limitation.required)
        .all(|limitation| limitation_allows(limitation, track))
}

/// What the decision allows, before sealing.
#[derive(Debug, Clone)]
pub struct Decision {
    /// The wire answer, without parameters.
    pub answer: TranscodeDecisionData,
    /// `(direct, out format, bitrate kbps)` to seal, when anything plays.
    pub grant: Option<(bool, Option<String>, Option<i64>)>,
}

/// Match one track against the client's profiles: direct
/// play, or the output format and ceiling a transcode asks the stream
/// gateway for.
pub fn negotiate(track: &ViewTrack, client: &ClientInfo, policy: Policy) -> Decision {
    let spec = track
        .file_format
        .as_deref()
        .and_then(|raw| format_spec(raw, track.bit_depth));
    let mut direct = client
        .direct_play_profiles
        .iter()
        .any(|profile| direct_profile_matches(profile, track, spec))
        && codec_profiles_allow(client, track, spec);
    if direct
        && let Some(max) = client.max_audio_bitrate
        && max > 0
        && max.saturating_add(500) / 1000 < UNCAPPED_SENTINEL_KBPS
    {
        let over_cap = match track_effective_kbps(track) {
            Some(kbps) => kbps.saturating_mul(1000) > max,
            None => true,
        };
        if over_cap {
            direct = false;
        }
    }
    let matched = client.transcoding_profiles.iter().find_map(|profile| {
        if !profile.protocol.eq_ignore_ascii_case("http") {
            return None;
        }
        let output = transcode_output(&profile.audio_codec, &profile.container)?;
        let channel_cap = max_channels(profile.max_audio_channels);
        if channel_cap.is_some_and(|max| channels(track) > max) {
            return None;
        }
        Some((output, channel_cap))
    });
    let can_transcode = matched.is_some() && policy.transcoding_enabled && policy.ffmpeg_available;
    let unknown = || "unknown".to_owned();
    let source = StreamDetailsData {
        protocol: "http".to_owned(),
        container: spec.map_or_else(unknown, |spec| spec.container.to_ascii_lowercase()),
        codec: spec.map_or_else(unknown, |spec| spec.codec.to_ascii_lowercase()),
        audio_channels: track.channels,
        audio_bitrate: track.bitrate.map(|kbps| kbps.saturating_mul(1000)),
        audio_samplerate: track.sample_rate,
        audio_bitdepth: track.bit_depth,
    };
    if direct {
        return Decision {
            answer: TranscodeDecisionData {
                can_direct_play: true,
                can_transcode: false,
                source_stream: Some(source),
                ..TranscodeDecisionData::default()
            },
            grant: Some((true, None, None)),
        };
    }
    let Some((output, channel_cap)) = matched.filter(|_| can_transcode) else {
        return Decision {
            answer: TranscodeDecisionData {
                can_direct_play: false,
                can_transcode: false,
                transcode_reason: vec!["No supported transcoding profile".to_owned()],
                error_reason: Some("No compatible playback path".to_owned()),
                source_stream: Some(source),
                ..TranscodeDecisionData::default()
            },
            grant: None,
        };
    };
    let to_kbps = |bps: i64| bps.saturating_add(500) / 1000;
    let mut ceilings = vec![policy.max_bitrate_kbps];
    for limit in [
        client.max_audio_bitrate,
        client.max_transcoding_audio_bitrate,
    ]
    .into_iter()
    .flatten()
    .filter(|limit| *limit > 0)
    {
        ceilings.push(to_kbps(limit));
    }
    let bitrate = ceilings
        .into_iter()
        .min()
        .unwrap_or(320)
        .max(MIN_BITRATE_KBPS);
    let codec = output.name().to_owned();
    Decision {
        answer: TranscodeDecisionData {
            can_direct_play: false,
            can_transcode: true,
            transcode_reason: vec!["Source is outside direct-play profiles".to_owned()],
            source_stream: Some(source),
            transcode_stream: Some(StreamDetailsData {
                protocol: "http".to_owned(),
                container: output.container().to_owned(),
                codec: codec.clone(),
                audio_channels: Some(
                    channel_cap.map_or_else(|| channels(track), |max| channels(track).min(max)),
                ),
                audio_bitrate: Some(bitrate.saturating_mul(1000)),
                audio_samplerate: None,
                audio_bitdepth: None,
            }),
            ..TranscodeDecisionData::default()
        },
        grant: Some((false, Some(codec), Some(bitrate))),
    }
}

/// Seal the grant for one user and file as unpadded base64url so query
/// parameters never need escaping. `None` when the key refuses, which the
/// caller logs: the decision then ships without parameters.
pub fn seal(
    crypto: &Crypto,
    user_id: &str,
    file_id: &str,
    grant: (bool, Option<String>, Option<i64>),
    now_unix: i64,
) -> Option<String> {
    let token = Token {
        user_id: user_id.to_owned(),
        file_id: file_id.to_owned(),
        direct: grant.0,
        out_format: grant.1,
        bitrate_kbps: grant.2,
        expires_at: now_unix + TOKEN_TTL_SECONDS,
    };
    let json = serde_json::to_string(&token).ok()?;
    let stored = match crypto.encrypt(&json) {
        Ok(stored) => stored,
        Err(error) => {
            tracing::error!(?error, "transcode parameters could not be sealed");
            return None;
        }
    };
    let Some(blob) = stored
        .strip_prefix(CIPHER_PREFIX)
        .and_then(|encoded| STANDARD.decode(encoded).ok())
    else {
        tracing::error!("transcode parameters had unexpected cipher encoding");
        return None;
    };
    Some(URL_SAFE_NO_PAD.encode(blob))
}

/// Open sealed parameters for one user and file. Anything forged, expired,
/// meant for someone or something else, or inconsistent is `None`.
pub fn open(
    crypto: &Crypto,
    sealed: &str,
    user_id: &str,
    file_id: &str,
    now_unix: i64,
) -> Option<(bool, Option<String>, Option<i64>)> {
    let blob = URL_SAFE_NO_PAD.decode(sealed).ok()?;
    let stored = format!("{CIPHER_PREFIX}{}", STANDARD.encode(blob));
    let json = crypto.decrypt(&stored).ok()?;
    let token: Token = serde_json::from_str(&json).ok()?;
    let consistent = if token.direct {
        token.out_format.is_none() && token.bitrate_kbps.is_none()
    } else {
        token
            .out_format
            .as_deref()
            .is_some_and(|format| OUTPUT_FORMATS.contains(&format))
            && token
                .bitrate_kbps
                .is_some_and(|kbps| (64..=1_000_000).contains(&kbps))
    };
    (token.user_id == user_id
        && token.file_id == file_id
        && token.expires_at >= now_unix
        && consistent)
        .then_some((token.direct, token.out_format, token.bitrate_kbps))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subsonic::media::client_info::TranscodingProfile;

    fn flac() -> ViewTrack {
        ViewTrack {
            file_id: "t1".to_owned(),
            file_format: Some("flac".to_owned()),
            bitrate: Some(900),
            channels: Some(2),
            ..ViewTrack::default()
        }
    }

    fn mp3_only() -> ClientInfo {
        ClientInfo {
            name: "Player".to_owned(),
            platform: "android".to_owned(),
            direct_play_profiles: vec![DirectPlayProfile {
                containers: vec!["mp3".to_owned()],
                audio_codecs: Vec::new(),
                protocols: vec!["http".to_owned()],
                max_audio_channels: None,
            }],
            transcoding_profiles: vec![TranscodingProfile {
                container: "mp3".to_owned(),
                audio_codec: "mp3".to_owned(),
                protocol: "http".to_owned(),
                max_audio_channels: None,
            }],
            max_transcoding_audio_bitrate: Some(192_000),
            ..ClientInfo::default()
        }
    }

    #[test]
    fn unplayable_source_transcodes_under_the_lowest_ceiling() {
        let policy = Policy {
            transcoding_enabled: true,
            ffmpeg_available: true,
            max_bitrate_kbps: 320,
        };
        let decision = negotiate(&flac(), &mp3_only(), policy);
        assert!(decision.answer.can_transcode && !decision.answer.can_direct_play);
        assert_eq!(
            decision.grant,
            Some((false, Some("mp3".to_owned()), Some(192)))
        );
    }

    #[test]
    fn sealed_parameters_bind_user_file_and_time() {
        let crypto = Crypto::from_key_bytes(&[3u8; 32]).unwrap();
        let grant = (false, Some("mp3".to_owned()), Some(192));
        let url_safe = |value: &str| {
            !value.is_empty()
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        };
        let sealed = seal(&crypto, "u1", "t1", grant.clone(), 1_000).unwrap();
        assert!(url_safe(&sealed), "token not unpadded base64url: {sealed}");
        for round in 0..16 {
            let token = seal(&crypto, "u1", "t1", grant.clone(), 1_000 + round).unwrap();
            assert!(url_safe(&token), "token not unpadded base64url: {token}");
            assert_eq!(
                open(&crypto, &token, "u1", "t1", 1_100),
                Some(grant.clone())
            );
        }
        assert_eq!(open(&crypto, &sealed, "u1", "t1", 1_100), Some(grant));
        assert_eq!(
            open(&crypto, &sealed, "u2", "t1", 1_100),
            None,
            "other user"
        );
        assert_eq!(
            open(&crypto, &sealed, "u1", "t2", 1_100),
            None,
            "other file"
        );
        assert_eq!(open(&crypto, &sealed, "u1", "t1", 2_000), None, "expired");
        let blob = URL_SAFE_NO_PAD.decode(&sealed).unwrap();
        let legacy = format!("{CIPHER_PREFIX}{}", STANDARD.encode(&blob));
        let standard_bare = STANDARD.encode(&blob);
        let padded = format!("{sealed}=");
        let with_plus = format!("{sealed}+");
        let with_slash = format!("{sealed}/");
        let with_space = format!(" {sealed}");
        let mut tampered_bytes = blob;
        let last = tampered_bytes.len() - 1;
        tampered_bytes[last] ^= 1;
        let tampered = URL_SAFE_NO_PAD.encode(&tampered_bytes);
        for bad in [
            "",
            "v3:forged",
            legacy.as_str(),
            standard_bare.as_str(),
            padded.as_str(),
            with_plus.as_str(),
            with_slash.as_str(),
            with_space.as_str(),
            tampered.as_str(),
        ] {
            assert_eq!(
                open(&crypto, bad, "u1", "t1", 1_100),
                None,
                "accepted {bad}"
            );
        }
    }

    fn policy() -> Policy {
        Policy {
            transcoding_enabled: true,
            ffmpeg_available: true,
            max_bitrate_kbps: 320,
        }
    }

    fn symfonium(max_audio_bitrate: Option<i64>) -> ClientInfo {
        ClientInfo {
            name: "Symfonium".to_owned(),
            platform: "Android".to_owned(),
            max_audio_bitrate,
            direct_play_profiles: vec![DirectPlayProfile {
                containers: vec![
                    "flac".to_owned(),
                    "mp3".to_owned(),
                    "ogg".to_owned(),
                    "opus".to_owned(),
                ],
                audio_codecs: Vec::new(),
                protocols: Vec::new(),
                max_audio_channels: Some(0),
            }],
            transcoding_profiles: vec![
                TranscodingProfile {
                    container: "ogg".to_owned(),
                    audio_codec: "opus".to_owned(),
                    protocol: "http".to_owned(),
                    max_audio_channels: Some(0),
                },
                TranscodingProfile {
                    container: "mp3".to_owned(),
                    audio_codec: "mp3".to_owned(),
                    protocol: "http".to_owned(),
                    max_audio_channels: Some(0),
                },
            ],
            ..ClientInfo::default()
        }
    }

    #[test]
    fn symfonium_payload_direct_plays_uncapped_and_transcodes_when_capped() {
        let uncapped = symfonium(Some(0));
        assert!(validate(&uncapped).is_ok());
        let direct = negotiate(&flac(), &uncapped, policy());
        assert!(direct.answer.can_direct_play && !direct.answer.can_transcode);
        assert_eq!(direct.grant, Some((true, None, None)));

        let capped = symfonium(Some(128_000));
        assert!(validate(&capped).is_ok());
        let transcoded = negotiate(&flac(), &capped, policy());
        assert!(!transcoded.answer.can_direct_play && transcoded.answer.can_transcode);
        assert_eq!(
            transcoded.grant,
            Some((false, Some("opus".to_owned()), Some(128)))
        );
        let stream = transcoded.answer.transcode_stream.expect("transcodeStream");
        assert_eq!(stream.container, "ogg");
        assert_eq!(stream.codec, "opus");
        assert_eq!(stream.audio_channels, Some(2));
        assert_eq!(stream.audio_bitrate, Some(128_000));
    }

    #[test]
    fn max_audio_channels_zero_means_unlimited_and_preserves_track_channels() {
        let mut surround = flac();
        surround.channels = Some(6);

        let uncapped_direct = symfonium(Some(0));
        assert!(validate(&uncapped_direct).is_ok());
        assert!(
            negotiate(&surround, &uncapped_direct, policy())
                .answer
                .can_direct_play
        );

        for max_channels in [Some(0), None] {
            let client = ClientInfo {
                name: "Player".to_owned(),
                platform: "Android".to_owned(),
                transcoding_profiles: vec![TranscodingProfile {
                    container: "ogg".to_owned(),
                    audio_codec: "opus".to_owned(),
                    protocol: "http".to_owned(),
                    max_audio_channels: max_channels,
                }],
                ..ClientInfo::default()
            };
            assert!(validate(&client).is_ok(), "{max_channels:?}");
            let decision = negotiate(&surround, &client, policy());
            assert!(decision.answer.can_transcode, "{max_channels:?}");
            assert_eq!(
                decision.answer.transcode_stream.unwrap().audio_channels,
                Some(6),
                "{max_channels:?}"
            );
        }

        // A positive cap still excludes tracks with more channels and caps the reported count.
        let stereo_cap = ClientInfo {
            name: "Player".to_owned(),
            platform: "Android".to_owned(),
            transcoding_profiles: vec![TranscodingProfile {
                container: "mp3".to_owned(),
                audio_codec: "mp3".to_owned(),
                protocol: "http".to_owned(),
                max_audio_channels: Some(2),
            }],
            ..ClientInfo::default()
        };
        assert!(
            !negotiate(&surround, &stereo_cap, policy())
                .answer
                .can_transcode
        );
        let stereo_decision = negotiate(&flac(), &stereo_cap, policy());
        assert_eq!(
            stereo_decision
                .answer
                .transcode_stream
                .unwrap()
                .audio_channels,
            Some(2)
        );
    }

    #[test]
    fn invalid_max_audio_channels_are_rejected() {
        for bad in [-1, 129] {
            let direct = ClientInfo {
                name: "Player".to_owned(),
                platform: "Android".to_owned(),
                direct_play_profiles: vec![DirectPlayProfile {
                    containers: vec!["flac".to_owned()],
                    audio_codecs: Vec::new(),
                    protocols: vec!["http".to_owned()],
                    max_audio_channels: Some(bad),
                }],
                ..ClientInfo::default()
            };
            let err = validate(&direct).expect_err("direct invalid");
            assert_eq!(err.code, 10);
            assert_eq!(err.message, "Invalid direct-play profile");

            let transcode = ClientInfo {
                name: "Player".to_owned(),
                platform: "Android".to_owned(),
                transcoding_profiles: vec![TranscodingProfile {
                    container: "mp3".to_owned(),
                    audio_codec: "mp3".to_owned(),
                    protocol: "http".to_owned(),
                    max_audio_channels: Some(bad),
                }],
                ..ClientInfo::default()
            };
            let err = validate(&transcode).expect_err("transcode invalid");
            assert_eq!(err.code, 10);
            assert_eq!(err.message, "Invalid transcoding profile");
        }
    }

    #[test]
    fn protocol_validation_and_matching_are_case_insensitive() {
        let direct = ClientInfo {
            name: "Player".to_owned(),
            platform: "Android".to_owned(),
            direct_play_profiles: vec![DirectPlayProfile {
                containers: vec!["flac".to_owned()],
                audio_codecs: Vec::new(),
                protocols: vec!["HTTP".to_owned(), "HLS".to_owned()],
                max_audio_channels: Some(0),
            }],
            ..ClientInfo::default()
        };
        assert!(validate(&direct).is_ok());
        assert!(negotiate(&flac(), &direct, policy()).answer.can_direct_play);

        let transcode = ClientInfo {
            name: "Player".to_owned(),
            platform: "Android".to_owned(),
            transcoding_profiles: vec![TranscodingProfile {
                container: "mp3".to_owned(),
                audio_codec: "mp3".to_owned(),
                protocol: "HTTP".to_owned(),
                max_audio_channels: Some(0),
            }],
            ..ClientInfo::default()
        };
        assert!(validate(&transcode).is_ok());
        assert!(
            negotiate(&flac(), &transcode, policy())
                .answer
                .can_transcode
        );

        let bad_direct = ClientInfo {
            name: "Player".to_owned(),
            platform: "Android".to_owned(),
            direct_play_profiles: vec![DirectPlayProfile {
                containers: vec!["flac".to_owned()],
                audio_codecs: Vec::new(),
                protocols: vec!["ftp".to_owned()],
                max_audio_channels: None,
            }],
            ..ClientInfo::default()
        };
        assert_eq!(
            validate(&bad_direct)
                .expect_err("bad direct protocol")
                .message,
            "Invalid direct-play profile"
        );

        let bad_transcode = ClientInfo {
            name: "Player".to_owned(),
            platform: "Android".to_owned(),
            transcoding_profiles: vec![TranscodingProfile {
                container: "mp3".to_owned(),
                audio_codec: "mp3".to_owned(),
                protocol: "ftp".to_owned(),
                max_audio_channels: None,
            }],
            ..ClientInfo::default()
        };
        assert_eq!(
            validate(&bad_transcode)
                .expect_err("bad transcode protocol")
                .message,
            "Invalid transcoding profile"
        );
    }

    #[test]
    fn transcode_output_pairs_match_real_containers() {
        for (codec, container, want_codec, want_container) in [
            ("opus", "ogg", "opus", "ogg"),
            ("opus", "opus", "opus", "ogg"),
            ("OPUS", "", "opus", "ogg"),
            ("mp3", "mp3", "mp3", "mp3"),
            ("MP3", "", "mp3", "mp3"),
        ] {
            let client = ClientInfo {
                name: "Player".to_owned(),
                platform: "Android".to_owned(),
                transcoding_profiles: vec![TranscodingProfile {
                    container: container.to_owned(),
                    audio_codec: codec.to_owned(),
                    protocol: "http".to_owned(),
                    max_audio_channels: None,
                }],
                ..ClientInfo::default()
            };
            let decision = negotiate(&flac(), &client, policy());
            assert!(decision.answer.can_transcode, "{codec}/{container}");
            let stream = decision.answer.transcode_stream.expect("transcodeStream");
            assert_eq!(stream.codec, want_codec, "{codec}/{container}");
            assert_eq!(stream.container, want_container, "{codec}/{container}");
            assert_eq!(
                decision.grant,
                Some((false, Some(want_codec.to_owned()), Some(320))),
                "{codec}/{container}"
            );
        }

        for (codec, container) in [("opus", "webm"), ("mp3", "ogg"), ("aac", "mp4")] {
            let client = ClientInfo {
                name: "Player".to_owned(),
                platform: "Android".to_owned(),
                transcoding_profiles: vec![TranscodingProfile {
                    container: container.to_owned(),
                    audio_codec: codec.to_owned(),
                    protocol: "http".to_owned(),
                    max_audio_channels: None,
                }],
                ..ClientInfo::default()
            };
            assert!(
                !negotiate(&flac(), &client, policy()).answer.can_transcode,
                "{codec}/{container} should not match"
            );
        }
    }
}
