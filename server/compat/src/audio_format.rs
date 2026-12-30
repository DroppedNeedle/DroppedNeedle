//! Container and codec normalization shared by OpenSubsonic and Jellyfin
//! playback negotiation.
//!
//! The local catalog stores one lowercase file extension (`file_format`, e.g.
//! `"m4a"`, `"ogg"`, `"opus"`) plus `bit_depth` when the scanner read one from
//! a lossless stream (ALAC inside `.m4a`). Players negotiate containers and
//! codecs separately (`containers: ["m4a", "mp4"]` vs `audioCodecs: ["aac"]`,
//! `containers: ["ogg"]` vs `audioCodecs: ["vorbis"]`), so every compat route
//! maps a stored extension through [`format_spec`] instead of comparing raw
//! suffixes to codec names.

/// Normalized container and codec view of a track's stored file format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatSpec<'a> {
    /// Canonical wire container label (e.g. `"m4a"`, `"ogg"`, `"opus"`).
    pub container: &'a str,
    /// Container aliases accepted during negotiation; empty means match `container` only.
    containers: &'a [&'a str],
    /// Canonical wire audio codec label (e.g. `"aac"`, `"alac"`, `"vorbis"`).
    pub codec: &'a str,
    /// Codec aliases accepted during negotiation; empty means match `codec` only.
    codecs: &'a [&'a str],
}

impl FormatSpec<'_> {
    /// True when `candidate` names a container compatible with this track.
    pub fn matches_container(&self, candidate: &str) -> bool {
        if self.containers.is_empty() {
            candidate.eq_ignore_ascii_case(self.container)
        } else {
            self.containers
                .iter()
                .any(|known| known.eq_ignore_ascii_case(candidate))
        }
    }

    /// True when `candidate` names an audio codec compatible with this track.
    pub fn matches_codec(&self, candidate: &str) -> bool {
        if self.codecs.is_empty() {
            candidate.eq_ignore_ascii_case(self.codec)
        } else {
            self.codecs
                .iter()
                .any(|known| known.eq_ignore_ascii_case(candidate))
        }
    }
}

/// Derive the container and audio codec of a catalog track from its stored
/// `file_format` extension and optional `bit_depth`. Returns `None` when
/// `file_format` is empty.
pub fn format_spec(file_format: &str, bit_depth: Option<i64>) -> Option<FormatSpec<'_>> {
    let raw = file_format.trim();
    if raw.is_empty() {
        return None;
    }
    let lossless = bit_depth.is_some_and(|depth| depth > 0);
    Some(match raw.to_ascii_lowercase().as_str() {
        "m4a" | "mp4" | "m4b" => FormatSpec {
            container: if raw.eq_ignore_ascii_case("m4b") {
                "m4b"
            } else {
                "m4a"
            },
            containers: if raw.eq_ignore_ascii_case("m4b") {
                &["m4b", "m4a", "mp4"]
            } else {
                &["m4a", "mp4"]
            },
            codec: if lossless { "alac" } else { "aac" },
            codecs: if lossless { &["alac"] } else { &["aac"] },
        },
        "ogg" | "oga" => FormatSpec {
            container: "ogg",
            containers: &["ogg", "oga"],
            codec: "vorbis",
            codecs: &["vorbis"],
        },
        "opus" => FormatSpec {
            // Local files carry `.opus` (Ogg-encapsulated Opus); clients list
            // either `"opus"` or `"ogg"` in containers, while `audioCodecs` is
            // strictly `"opus"` so Vorbis `.ogg` never matches an Opus-only rule.
            container: "opus",
            containers: &["opus", "ogg"],
            codec: "opus",
            codecs: &["opus"],
        },
        "flac" => FormatSpec {
            container: "flac",
            containers: &["flac"],
            codec: "flac",
            codecs: &["flac"],
        },
        "mp3" => FormatSpec {
            container: "mp3",
            containers: &["mp3"],
            codec: "mp3",
            codecs: &["mp3"],
        },
        "aac" => FormatSpec {
            container: "aac",
            containers: &["aac"],
            codec: "aac",
            codecs: &["aac"],
        },
        "wav" | "wave" => FormatSpec {
            container: "wav",
            containers: &["wav", "wave"],
            codec: "pcm",
            codecs: &["pcm", "wav", "pcm_s16le", "pcm_s24le", "pcm_s32le"],
        },
        _ => FormatSpec {
            container: raw,
            containers: &[],
            codec: raw,
            codecs: &[],
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_container_and_codec_without_cross_matching() {
        let aac = format_spec("m4a", None).unwrap();
        assert_eq!((aac.container, aac.codec), ("m4a", "aac"));
        assert!(aac.matches_container("mp4") && aac.matches_codec("AAC"));
        assert!(!aac.matches_codec("alac") && !aac.matches_codec("m4a"));

        let alac = format_spec("m4a", Some(16)).unwrap();
        assert_eq!((alac.container, alac.codec), ("m4a", "alac"));
        assert!(alac.matches_container("m4a") && alac.matches_codec("alac"));
        assert!(!alac.matches_codec("aac"));

        let vorbis = format_spec("ogg", None).unwrap();
        assert_eq!((vorbis.container, vorbis.codec), ("ogg", "vorbis"));
        assert!(vorbis.matches_container("ogg") && vorbis.matches_codec("vorbis"));
        assert!(!vorbis.matches_codec("ogg") && !vorbis.matches_codec("opus"));

        let opus = format_spec("opus", None).unwrap();
        assert_eq!((opus.container, opus.codec), ("opus", "opus"));
        assert!(opus.matches_container("ogg") && opus.matches_codec("opus"));
        assert!(!opus.matches_codec("vorbis"));

        assert!(format_spec("   ", None).is_none());
    }
}
