use super::super::vorbis::parse_vorbis_payload;
use super::*;

fn flac_block(kind: u8, last: bool, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + payload.len());
    out.push((if last { 0x80 } else { 0 }) | (kind & 0x7F));
    let len = payload.len() as u32;
    out.extend_from_slice(&len.to_be_bytes()[1..4]);
    out.extend_from_slice(payload);
    out
}

fn vorbis_block(vendor: &str, pairs: &[(&str, &str)]) -> Vec<u8> {
    let owned: Vec<(String, String)> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    encode_vorbis_comment_block(vendor, &owned).expect("encode vorbis")
}

fn build_ogg_page(
    header_type: u8,
    granule: u64,
    serial: u32,
    seqno: u32,
    segments: &[&[u8]],
) -> Vec<u8> {
    let mut lacing = Vec::new();
    let mut body = Vec::new();
    for seg in segments {
        let mut rem = *seg;
        while rem.len() >= 255 {
            lacing.push(255u8);
            body.extend_from_slice(&rem[..255]);
            rem = &rem[255..];
        }
        lacing.push(rem.len() as u8);
        body.extend_from_slice(rem);
    }
    let mut page = Vec::with_capacity(27 + lacing.len() + body.len());
    page.extend_from_slice(b"OggS");
    page.push(0);
    page.push(header_type);
    page.extend_from_slice(&granule.to_le_bytes());
    page.extend_from_slice(&serial.to_le_bytes());
    page.extend_from_slice(&seqno.to_le_bytes());
    page.extend_from_slice(&[0, 0, 0, 0]);
    page.push(lacing.len() as u8);
    page.extend_from_slice(&lacing);
    page.extend_from_slice(&body);
    let crc = ogg_page_crc32(&page);
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    page
}

fn build_ogg_page_raw_lacing(
    header_type: u8,
    granule: u64,
    serial: u32,
    seqno: u32,
    lacing: &[u8],
    body: &[u8],
) -> Vec<u8> {
    let mut page = Vec::with_capacity(27 + lacing.len() + body.len());
    page.extend_from_slice(b"OggS");
    page.push(0);
    page.push(header_type);
    page.extend_from_slice(&granule.to_le_bytes());
    page.extend_from_slice(&serial.to_le_bytes());
    page.extend_from_slice(&seqno.to_le_bytes());
    page.extend_from_slice(&[0, 0, 0, 0]);
    page.push(lacing.len() as u8);
    page.extend_from_slice(lacing);
    page.extend_from_slice(body);
    let crc = ogg_page_crc32(&page);
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    page
}

fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

#[test]
fn flac_leading_id3_and_duplicate_comments_heal_and_round_trip_bit_exact() {
    let mut orig = b"ID3\x03\x00\x00\x00\x00\x00\x04TEST".to_vec();
    orig.extend_from_slice(b"fLaC");
    orig.extend_from_slice(&flac_block(0, false, &[0u8; 34]));
    orig.extend_from_slice(&flac_block(
        4,
        false,
        &vorbis_block("vendor-old", &[("TITLE", "Song"), ("EXTRA", "KeepMe")]),
    ));
    orig.extend_from_slice(&flac_block(
        4,
        true,
        &vorbis_block("vendor-new", &[("TITLE", "Song"), ("ARTIST", "Artist")]),
    ));
    orig.extend_from_slice(b"FLAC_AUDIO_FRAMES_1234567890");
    let orig_sha = hex_sha256(&orig);

    assert!(needs_structural_healing(AudioFormat::Flac, &orig));
    let (snap, env) = capture_raw_header(AudioFormat::Flac, &orig).expect("capture");
    assert_eq!(snap.header_kind, RawHeaderKind::FlacPrefix);

    let healed = heal_container_bytes(AudioFormat::Flac, &orig).expect("heal");
    assert!(healed.starts_with(b"fLaC"), "leading ID3v2 stripped");
    assert!(!needs_structural_healing(AudioFormat::Flac, &healed));
    assert_eq!(
        core_audio_digest(AudioFormat::Flac, &healed).expect("digest"),
        snap.original_audio_digest
    );

    let mut restored = Vec::new();
    reconstruct_raw_header(
        AudioFormat::Flac,
        &env,
        &healed,
        &snap.original_audio_digest,
        &mut restored,
    )
    .expect("reconstruct");
    assert_eq!(hex_sha256(&restored), orig_sha);
    assert_eq!(restored, orig);
}

#[test]
fn mp3_v22_and_mixed_v23_with_id3v1_and_apev2_round_trip_bit_exact() {
    // Build an MP3 with an ID3v2.2 header, MPEG audio core, APEv2 trailer, and ID3v1 trailer.
    let id3v22 = b"ID3\x02\x00\x00\x00\x00\x00\x08TT2\x00\x00\x02\x00A";
    let audio = b"\xFF\xFB\x90\x00MPEG_AUDIO_PAYLOAD_BYTES_0123456789";
    let mut ape = Vec::new();
    // APEv2 header (32B) + 0 items + APEv2 footer (32B); tag_size = 32 (footer only), flags has header bit 0x8000_0000
    let ape_header = {
        let mut h = [0u8; 32];
        h[..8].copy_from_slice(b"APETAGEX");
        h[8..12].copy_from_slice(&2000u32.to_le_bytes());
        h[12..16].copy_from_slice(&32u32.to_le_bytes());
        h[20..24].copy_from_slice(&0xA000_0000u32.to_le_bytes());
        h
    };
    let ape_footer = {
        let mut f = [0u8; 32];
        f[..8].copy_from_slice(b"APETAGEX");
        f[8..12].copy_from_slice(&2000u32.to_le_bytes());
        f[12..16].copy_from_slice(&32u32.to_le_bytes());
        f[20..24].copy_from_slice(&0x8000_0000u32.to_le_bytes());
        f
    };
    ape.extend_from_slice(&ape_header);
    ape.extend_from_slice(&ape_footer);
    let mut id3v1 = [0u8; 128];
    id3v1[..3].copy_from_slice(b"TAG");
    id3v1[3..7].copy_from_slice(b"Song");

    let mut orig = Vec::new();
    orig.extend_from_slice(id3v22);
    orig.extend_from_slice(audio);
    orig.extend_from_slice(&ape);
    orig.extend_from_slice(&id3v1);
    let orig_sha = hex_sha256(&orig);

    assert!(needs_structural_healing(AudioFormat::Mp3, &orig));
    let (snap, env) = capture_raw_header(AudioFormat::Mp3, &orig).expect("capture");
    assert_eq!(snap.header_kind, RawHeaderKind::Mp3Envelope);

    // Simulate rewrite to clean ID3v2.4 with trailers stripped.
    let mut rewritten =
        b"ID3\x04\x00\x00\x00\x00\x00\x0cTIT2\x00\x00\x00\x02\x00\x00\x03B".to_vec();
    rewritten.extend_from_slice(audio);
    assert_eq!(
        core_audio_digest(AudioFormat::Mp3, &rewritten).expect("digest"),
        snap.original_audio_digest
    );

    let mut restored = Vec::new();
    reconstruct_raw_header(
        AudioFormat::Mp3,
        &env,
        &rewritten,
        &snap.original_audio_digest,
        &mut restored,
    )
    .expect("reconstruct");
    assert_eq!(hex_sha256(&restored), orig_sha);
    assert_eq!(restored, orig);

    // Mixed ID3v2.3 carrying a v2.4-only TDRC frame triggers needs_structural_healing.
    let mut mixed = b"ID3\x03\x00\x00\x00\x00\x00\x0fTDRC\x00\x00\x00\x05\x00\x00\x002024".to_vec();
    mixed.extend_from_slice(audio);
    assert!(needs_structural_healing(AudioFormat::Mp3, &mixed));
    let (mixed_snap, mixed_env) = capture_raw_header(AudioFormat::Mp3, &mixed).expect("capture");
    let mut mixed_restored = Vec::new();
    reconstruct_raw_header(
        AudioFormat::Mp3,
        &mixed_env,
        &rewritten,
        &mixed_snap.original_audio_digest,
        &mut mixed_restored,
    )
    .expect("reconstruct mixed");
    assert_eq!(mixed_restored, mixed);
}

#[test]
fn ogg_vorbis_and_opus_repaging_and_crc32_round_trip_bit_exact() {
    let serial = 0x1234_5678u32;

    // --- Ogg Vorbis: 3 header pages -> 5 header pages + trailing garbage ---
    let v_id = b"\x01vorbis_id_header";
    let v_comment_small = b"\x03vorbis_small_comment";
    let v_setup = b"\x05vorbis_setup_codebooks";
    let v_audio_1 = b"vorbis_audio_packet_one";
    let v_audio_2 = b"vorbis_audio_packet_two";
    let trailing = b"TRAILING_GARBAGE_BYTES";

    let mut vorbis_orig = Vec::new();
    vorbis_orig.extend_from_slice(&build_ogg_page(0x02, 0, serial, 0, &[v_id]));
    vorbis_orig.extend_from_slice(&build_ogg_page(0x00, 0, serial, 1, &[v_comment_small]));
    vorbis_orig.extend_from_slice(&build_ogg_page(0x00, 0, serial, 2, &[v_setup]));
    vorbis_orig.extend_from_slice(&build_ogg_page(0x00, 1024, serial, 3, &[v_audio_1]));
    vorbis_orig.extend_from_slice(&build_ogg_page(0x04, 2048, serial, 4, &[v_audio_2]));
    vorbis_orig.extend_from_slice(trailing);
    let vorbis_orig_sha = hex_sha256(&vorbis_orig);

    assert!(needs_structural_healing(AudioFormat::Ogg, &vorbis_orig));
    let (v_snap, v_env) = capture_raw_header(AudioFormat::Ogg, &vorbis_orig).expect("capture");
    assert_eq!(v_snap.header_kind, RawHeaderKind::OggHeaderPages);

    // Simulate rewrite where comment packet spans 3 pages (seqnos 1, 2, 3), setup at 4, audio shifted to 5, 6, trailing stripped.
    let mut vorbis_edited = Vec::new();
    vorbis_edited.extend_from_slice(&build_ogg_page(0x02, 0, serial, 0, &[v_id]));
    vorbis_edited.extend_from_slice(&build_ogg_page_raw_lacing(
        0x00,
        u64::MAX,
        serial,
        1,
        &[255],
        &vec![b'A'; 255],
    ));
    vorbis_edited.extend_from_slice(&build_ogg_page_raw_lacing(
        0x01,
        u64::MAX,
        serial,
        2,
        &[255],
        &vec![b'B'; 255],
    ));
    vorbis_edited.extend_from_slice(&build_ogg_page_raw_lacing(
        0x01,
        0,
        serial,
        3,
        &[5],
        b"CEND!",
    ));
    vorbis_edited.extend_from_slice(&build_ogg_page(0x00, 0, serial, 4, &[v_setup]));
    vorbis_edited.extend_from_slice(&build_ogg_page(0x00, 1024, serial, 5, &[v_audio_1]));
    vorbis_edited.extend_from_slice(&build_ogg_page(0x04, 2048, serial, 6, &[v_audio_2]));

    let mut vorbis_restored = Vec::new();
    reconstruct_raw_header(
        AudioFormat::Ogg,
        &v_env,
        &vorbis_edited,
        &v_snap.original_audio_digest,
        &mut vorbis_restored,
    )
    .expect("reconstruct vorbis");
    assert_eq!(hex_sha256(&vorbis_restored), vorbis_orig_sha);
    assert_eq!(vorbis_restored, vorbis_orig);

    // --- Ogg Opus: 2 header pages -> 4 header pages ---
    let o_head = b"OpusHead\x01\x02\x00\x00\x80\xBB\x00\x00\x00\x00\x00";
    let o_tags = b"OpusTags\x04\x00\x00\x00test\x00\x00\x00\x00";
    let o_audio_1 = b"opus_frame_1";
    let o_audio_2 = b"opus_frame_2";

    let mut opus_orig = Vec::new();
    opus_orig.extend_from_slice(&build_ogg_page(0x02, 0, serial, 0, &[o_head]));
    opus_orig.extend_from_slice(&build_ogg_page(0x00, 0, serial, 1, &[o_tags]));
    opus_orig.extend_from_slice(&build_ogg_page(0x00, 960, serial, 2, &[o_audio_1]));
    opus_orig.extend_from_slice(&build_ogg_page(0x04, 1920, serial, 3, &[o_audio_2]));
    let opus_orig_sha = hex_sha256(&opus_orig);

    let (o_snap, o_env) = capture_raw_header(AudioFormat::Opus, &opus_orig).expect("capture");
    let mut opus_edited = Vec::new();
    opus_edited.extend_from_slice(&build_ogg_page(0x02, 0, serial, 0, &[o_head]));
    opus_edited.extend_from_slice(&build_ogg_page_raw_lacing(
        0x00,
        u64::MAX,
        serial,
        1,
        &[255],
        &vec![b'X'; 255],
    ));
    opus_edited.extend_from_slice(&build_ogg_page_raw_lacing(
        0x01,
        u64::MAX,
        serial,
        2,
        &[255],
        &vec![b'Y'; 255],
    ));
    opus_edited.extend_from_slice(&build_ogg_page_raw_lacing(
        0x01,
        0,
        serial,
        3,
        &[4],
        b"DONE",
    ));
    opus_edited.extend_from_slice(&build_ogg_page(0x00, 960, serial, 4, &[o_audio_1]));
    opus_edited.extend_from_slice(&build_ogg_page(0x04, 1920, serial, 5, &[o_audio_2]));

    let mut opus_restored = Vec::new();
    reconstruct_raw_header(
        AudioFormat::Opus,
        &o_env,
        &opus_edited,
        &o_snap.original_audio_digest,
        &mut opus_restored,
    )
    .expect("reconstruct opus");
    assert_eq!(hex_sha256(&opus_restored), opus_orig_sha);
    assert_eq!(opus_restored, opus_orig);
}

#[test]
fn mp4_moov_before_mdat_and_mdat_before_moov_round_trip_bit_exact() {
    let ftyp = mp4_box(b"ftyp", b"M4A \x00\x00\x00\x00M4A mp42isom");
    let moov_orig = mp4_box(b"moov", b"original_moov_with_stco_offsets");
    let moov_edited = mp4_box(b"moov", b"longer_edited_moov_box_with_new_ilst_atoms_12345");
    let mdat = mp4_box(b"mdat", b"AAC_OR_ALAC_AUDIO_PAYLOAD_BYTES_9876543210");

    // Case 1: moov before mdat
    let mut orig_a = Vec::new();
    orig_a.extend_from_slice(&ftyp);
    orig_a.extend_from_slice(&moov_orig);
    orig_a.extend_from_slice(&mdat);
    let sha_a = hex_sha256(&orig_a);

    let (snap_a, env_a) = capture_raw_header(AudioFormat::M4a, &orig_a).expect("capture a");
    assert_eq!(snap_a.header_kind, RawHeaderKind::Mp4BoxBlueprint);
    let mut edited_a = Vec::new();
    edited_a.extend_from_slice(&ftyp);
    edited_a.extend_from_slice(&moov_edited);
    edited_a.extend_from_slice(&mdat);

    let mut restored_a = Vec::new();
    reconstruct_raw_header(
        AudioFormat::M4a,
        &env_a,
        &edited_a,
        &snap_a.original_audio_digest,
        &mut restored_a,
    )
    .expect("reconstruct a");
    assert_eq!(hex_sha256(&restored_a), sha_a);
    assert_eq!(restored_a, orig_a);

    // Case 2: mdat before moov (and editor rewrote to fast-start moov before mdat!)
    let mut orig_b = Vec::new();
    orig_b.extend_from_slice(&ftyp);
    orig_b.extend_from_slice(&mdat);
    orig_b.extend_from_slice(&moov_orig);
    let sha_b = hex_sha256(&orig_b);

    let (snap_b, env_b) = capture_raw_header(AudioFormat::M4a, &orig_b).expect("capture b");
    let mut restored_b = Vec::new();
    reconstruct_raw_header(
        AudioFormat::M4a,
        &env_b,
        &edited_a,
        &snap_b.original_audio_digest,
        &mut restored_b,
    )
    .expect("reconstruct b");
    assert_eq!(hex_sha256(&restored_b), sha_b);
    assert_eq!(restored_b, orig_b);

    // Case 3: fragmented MP4 (moof) is refused cleanly.
    let mut fragmented = orig_a;
    fragmented.extend_from_slice(&mp4_box(b"moof", b"fragment_payload"));
    assert!(capture_raw_header(AudioFormat::M4a, &fragmented).is_err());
}

#[test]
fn heal_mp3_preserves_unknown_frames_and_fails_closed_on_unparseable_header() {
    // Minimal unsynchronised ID3v2.4 tag carrying TIT2 + PRIV + UFID so
    // `heal_mp3` must rewrite the header via native `MpegFile::id3v2()`.
    let mut body = Vec::new();
    let push_v24_frame = |buf: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]| {
        buf.extend_from_slice(id);
        let len = payload.len() as u32;
        buf.push(((len >> 21) & 0x7f) as u8);
        buf.push(((len >> 14) & 0x7f) as u8);
        buf.push(((len >> 7) & 0x7f) as u8);
        buf.push((len & 0x7f) as u8);
        buf.extend_from_slice(&[0, 0]);
        buf.extend_from_slice(payload);
    };
    push_v24_frame(&mut body, b"TIT2", b"\x03Song");
    push_v24_frame(&mut body, b"PRIV", b"owner.example\x00\x01\x02\x03");
    push_v24_frame(&mut body, b"UFID", b"http://musicbrainz.org\x00rec-123");

    let mut mp3 = Vec::new();
    let tag_size = body.len() as u32;
    // Flags 0x80 = unsynchronised -> forces header rewrite in heal_mp3.
    mp3.extend_from_slice(b"ID3\x04\x00\x80");
    mp3.push(((tag_size >> 21) & 0x7f) as u8);
    mp3.push(((tag_size >> 14) & 0x7f) as u8);
    mp3.push(((tag_size >> 7) & 0x7f) as u8);
    mp3.push((tag_size & 0x7f) as u8);
    mp3.extend_from_slice(&body);
    // Two consecutive valid MPEG-1 Layer III frames (417 bytes each at 128kbps 44.1kHz).
    let mut frame = vec![0u8; 417];
    frame[0] = 0xFF;
    frame[1] = 0xFB;
    frame[2] = 0x90;
    frame[3] = 0x00;
    mp3.extend_from_slice(&frame);
    mp3.extend_from_slice(&frame);

    let healed = heal_container_bytes(AudioFormat::Mp3, &mp3).expect("heal unsync mp3");
    let parsed = super::super::id3_bytes::parse_id3_deep(&healed)
        .expect("deep parse healed")
        .expect("id3 present");
    assert!(
        parsed.frames.iter().any(|f| f.id == "PRIV"),
        "PRIV frame must survive heal_mp3: {:?}",
        parsed.frames.iter().map(|f| &f.id).collect::<Vec<_>>()
    );
    assert!(
        parsed.frames.iter().any(|f| f.id == "UFID"),
        "UFID frame must survive heal_mp3"
    );

    // Corrupt ID3v2 header where lofty yields no tag must fail closed rather
    // than stripping the tag to 0 bytes.
    let mut bad = b"ID3\x02\x00\x00\x00\x00\x00\x04\xFF\xFF\xFF\xFF".to_vec();
    bad.extend_from_slice(&frame);
    bad.extend_from_slice(&frame);
    let err = heal_container_bytes(AudioFormat::Mp3, &bad);
    assert!(err.is_err(), "unparseable ID3v2 header must fail closed");
}

#[test]
fn mp3_id3v23_footer_and_trailer_validation() {
    // 1. ID3v2.3 with footer flag (0x10) must skip the 10-byte `3DI` footer
    // to match `id3_bytes::id3v2_end`.
    let mut v23_with_footer = Vec::new();
    v23_with_footer.extend_from_slice(b"ID3\x03\x00\x10\x00\x00\x00\x00");
    v23_with_footer.extend_from_slice(b"3DI\x03\x00\x10\x00\x00\x00\x00");
    v23_with_footer.extend_from_slice(b"\xFF\xFB\x90\x00AUDIO");
    assert_eq!(
        id3v2_end(&v23_with_footer).expect("v23 footer"),
        20,
        "ID3v2.3 with 0x10 flag skips 10-byte 3DI footer"
    );

    // 2. False APEv2 footer with non-zero reserved bytes or header-flag bit
    // (0x2000_0000) must NOT be treated as a trailer.
    let mut audio = vec![0xAAu8; 64];
    let mut bad_ape_reserved = vec![0u8; 32];
    bad_ape_reserved[0..8].copy_from_slice(b"APETAGEX");
    bad_ape_reserved[8..12].copy_from_slice(&2000u32.to_le_bytes());
    bad_ape_reserved[12..16].copy_from_slice(&32u32.to_le_bytes());
    bad_ape_reserved[24] = 1; // non-zero reserved byte
    audio.extend_from_slice(&bad_ape_reserved);
    assert_eq!(
        mp3_trailer_start(&audio, 0),
        audio.len(),
        "APETAGEX with non-zero reserved bytes is not a valid APEv2 footer"
    );

    let mut audio2 = vec![0xBBu8; 64];
    let mut ape_header_as_footer = vec![0u8; 32];
    ape_header_as_footer[0..8].copy_from_slice(b"APETAGEX");
    ape_header_as_footer[8..12].copy_from_slice(&2000u32.to_le_bytes());
    ape_header_as_footer[12..16].copy_from_slice(&32u32.to_le_bytes());
    ape_header_as_footer[20..24].copy_from_slice(&0x2000_0000u32.to_le_bytes());
    audio2.extend_from_slice(&ape_header_as_footer);
    assert_eq!(
        mp3_trailer_start(&audio2, 0),
        audio2.len(),
        "APETAGEX with is-header bit set is not a valid footer"
    );

    // 3. Double ID3v1-like blocks: strip at most one ID3v1 trailer.
    let mut double_v1 = vec![0xCCu8; 64];
    for _ in 0..2 {
        let mut v1 = vec![0u8; 128];
        v1[0..3].copy_from_slice(b"TAG");
        double_v1.extend_from_slice(&v1);
    }
    assert_eq!(
        mp3_trailer_start(&double_v1, 0),
        64 + 128,
        "strip at most one ID3v1 trailer"
    );
}

#[test]
fn heal_flac_fails_closed_on_unparseable_duplicate_vorbis_comment() {
    let streaminfo = vec![0u8; 34];
    let good_vc =
        encode_vorbis_comment_block("DN", &[("TITLE".to_owned(), "Keep".to_owned())]).expect("vc");
    // Truncated/corrupt VORBIS_COMMENT block (claims 9999-byte vendor).
    let corrupt_vc = vec![0x0F, 0x27, 0x00, 0x00, b'A'];
    let mut flac = b"fLaC".to_vec();
    flac.extend_from_slice(&flac_block(0, false, &streaminfo));
    flac.extend_from_slice(&flac_block(4, false, &good_vc));
    flac.extend_from_slice(&flac_block(4, true, &corrupt_vc));
    flac.extend_from_slice(b"AUDIO_FRAMES");

    assert!(
        heal_container_bytes(AudioFormat::Flac, &flac).is_err(),
        "unparseable duplicate VORBIS_COMMENT must fail closed"
    );
}

#[test]
fn ogg_multiplexed_stream_is_refused_and_chained_bos_stops_stream0_seqno() {
    let serial0 = 0x1111_2222u32;
    let serial1 = 0x3333_4444u32;
    let head = b"OpusHead\x01\x02\x38\x01\x80\xBB\x00\x00\x00\x00\x00";
    let tags = b"OpusTags\x02\x00\x00\x00DN\x00\x00\x00\x00";

    // 1. Multiplexed second stream interleaved before stream 0 finishes headers.
    let mut mux = Vec::new();
    mux.extend_from_slice(&build_ogg_page(0x02, 0, serial0, 0, &[head]));
    mux.extend_from_slice(&build_ogg_page(0x02, 0, serial1, 0, &[head]));
    mux.extend_from_slice(&build_ogg_page(0x00, 0, serial0, 1, &[tags]));
    mux.extend_from_slice(&build_ogg_page(0x04, 960, serial0, 2, &[b"AUDIO"]));
    assert!(
        parse_ogg_layout(&mux).is_err(),
        "multiplexed Ogg stream before audio_pages_start must be refused"
    );

    // 2. Chained stream reusing serial0 after stream 0 has no audio pages:
    // BOS of chained stream must stop stream 0's first_audio_seqno capture.
    let mut chained = Vec::new();
    chained.extend_from_slice(&build_ogg_page(0x02, 0, serial0, 0, &[head]));
    chained.extend_from_slice(&build_ogg_page(0x04, 0, serial0, 1, &[tags]));
    // Chained stream starts with BOS (seqno 0) then its audio page (seqno 99).
    chained.extend_from_slice(&build_ogg_page(0x02, 0, serial0, 0, &[head]));
    chained.extend_from_slice(&build_ogg_page(0x00, 0, serial0, 99, &[tags]));
    let layout = parse_ogg_layout(&chained).expect("chained layout parses");
    assert_eq!(
        layout.next_seqno, 2,
        "chained BOS must stop stream 0 first_audio_seqno capture"
    );
}

#[test]
fn preview_buffer_heal_matches_full_file_heal_for_every_damaged_shape() {
    let ss = |n: usize| -> [u8; 4] { [21, 14, 7, 0].map(|s| ((n >> s) & 0x7F) as u8) };
    let cat = |parts: &[&[u8]]| parts.concat();
    let f24 = |id: &[u8; 4], fl: [u8; 2], b: &[u8]| cat(&[id, &ss(b.len()), &fl, b]);
    let f22 = |id: &[u8; 3], b: &[u8]| cat(&[id, &(b.len() as u32).to_be_bytes()[1..4], b]);
    let wrap = |v: u8, fl: u8, b: &[u8]| cat(&[&[b'I', b'D', b'3', v, 0, fl], &ss(b.len()), b]);
    let unsync = |data: &[u8]| -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() + 16);
        for (i, &b) in data.iter().enumerate() {
            out.push(b);
            if b == 0xFF && data.get(i + 1).copied().is_none_or(|n| n == 0 || n >= 0xE0) {
                out.push(0);
            }
        }
        out
    };

    let mut frame = vec![0u8; 417];
    frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    let audio = frame.repeat(170); // > 64 KiB so preview buffer stops short of EOF.
    let pic = b"\x00image/png\x00\x03front\x00\x89PNG\r\n\x1a\n\xFF\xE0fake";
    let base = cat(&[
        &f24(b"TIT2", [0, 0], b"\x03Orig Title"),
        &f24(b"APIC", [0, 0], pic),
    ]);
    let first = wrap(4, 0x80, &unsync(&f24(b"TIT2", [0, 0], b"\x03First Tag")));
    let second = wrap(
        4,
        0,
        &cat(&[
            &f24(b"TIT2", [0, 0], b"\x03Second"),
            &f24(b"APIC", [0, 0], pic),
        ]),
    );
    let padded = wrap(4, 0x80, &cat(&[&unsync(&base), &[0u8; 256]]));
    let ext_pad = cat(&[&[0u8; 512], &audio]);
    let trunc = cat(&[b"TENC", &ss(50), &[0, 0], b"\x03trun"]);
    let flag = f24(b"TENC", [0, 2], b"\x03Flag");
    let v22 = cat(&[
        &f22(b"TT2", b"\x00Orig Title"),
        &f22(b"PIC", b"\x00PNG\x03front\x00\x89PNG\r\n\x1a\nfake"),
    ]);
    let tiny = b"ID3\x02\x00\x00\x00\x00\x00\x08TT2\x00\x00\x02\x00A".to_vec();
    let win = super::super::id3_edit::MAX_PADDING_AFTER_TAG;

    let cases = [
        ("id3v22", wrap(2, 0, &v22), &[][..], audio.as_slice()),
        ("unsync", wrap(4, 0x80, &unsync(&base)), &[], &audio),
        (
            "ext_header",
            wrap(4, 0x40, &cat(&[&[0, 0, 0, 6, 1, 0], &base])),
            &[],
            &audio,
        ),
        (
            "truncated_frame",
            wrap(4, 0, &cat(&[&base, &trunc])),
            &[],
            &audio,
        ),
        (
            "frame_format_flag",
            wrap(4, 0, &cat(&[&base, &flag])),
            &[],
            &audio,
        ),
        ("tiny_tag", tiny, &[], &audio),
        ("internal_padding", padded.clone(), &[], &audio),
        ("external_padding", padded, &[], &ext_pad),
        ("two_leading_tags", first, &second, &audio),
        (
            "empty_first_before_second",
            wrap(2, 0, &[]),
            &second,
            &audio,
        ),
    ];
    for (label, t1, t2, tail) in cases {
        let lead = cat(&[&t1, t2]);
        let full = cat(&[&lead, tail]);
        let hp = heal_mp3(&cat(&[&lead, &tail[..tail.len().min(win)]])).expect(label);
        let hf = heal_mp3(&full).expect(label);
        let (pv2, fv2) = (id3v2_end(&hp).unwrap(), id3v2_end(&hf).unwrap());
        assert_eq!(hp[..pv2], hf[..fv2], "{label}: leading tag mismatch");
        assert_eq!(&hf[fv2..], &full[t1.len()..], "{label}: tail altered");
    }
    let corrupt = wrap(4, 0, &[0xFF, 0xFE, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    assert!(heal_mp3(&cat(&[&corrupt, &audio[..win]])).is_err());
    assert!(heal_mp3(&cat(&[&corrupt, &audio])).is_err());

    let flac_audio = b"FLAC_AUDIO_PAYLOAD_BYTES_1234567890";
    let si = flac_block(0, false, &[0u8; 34]);
    let v1 = flac_block(4, false, &vorbis_block("v1", &[("GENRE", "File Genre")]));
    let v2 = flac_block(4, true, &vorbis_block("v2", &[("TITLE", "Orig Title")]));
    let id3 = wrap(3, 0, &f24(b"TIT2", [0, 0], b"\x00Legacy"));
    for (label, prefix) in [
        ("flac_two_blocks", cat(&[b"fLaC", &si, &v1, &v2])),
        ("flac_leading_id3", cat(&[&id3, b"fLaC", &si, &v2])),
    ] {
        let hp = heal_flac(&prefix).expect(label);
        let hf = heal_flac(&cat(&[&prefix, flac_audio])).expect(label);
        let (_, audio_start) = flac_regions(&hf).expect("regions");
        assert_eq!(hp, hf[..audio_start], "{label}: header mismatch");
        assert_eq!(&hf[audio_start..], flac_audio, "{label}: audio altered");
    }
}

fn raw_vorbis_block(vendor: &[u8], pairs: &[&[u8]], framing_bit: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    out.extend_from_slice(vendor);
    out.extend_from_slice(&(pairs.len() as u32).to_le_bytes());
    for pair in pairs {
        out.extend_from_slice(&(pair.len() as u32).to_le_bytes());
        out.extend_from_slice(pair);
    }
    if framing_bit {
        out.push(0x01);
    }
    out
}

#[test]
fn non_utf8_vorbis_heals_flac_ogg_opus_and_round_trips_bit_exact() {
    use super::super::vorbis::decode_legacy_vorbis_bytes;

    assert_eq!(decode_legacy_vorbis_bytes("café".as_bytes()), "café");
    assert_eq!(decode_legacy_vorbis_bytes(b"Coca\xEFne"), "Cocaïne");
    assert_eq!(
        decode_legacy_vorbis_bytes(b"\x80 \x93Hi\x94\x81"),
        "€ “Hi”\u{0081}"
    );

    // 1. Single-block FLAC: non-UTF-8 vendor + comment + intentional duplicate valid pair.
    let mut flac = b"fLaC".to_vec();
    flac.extend_from_slice(&flac_block(0, false, &[0u8; 34]));
    flac.extend_from_slice(&flac_block(
        4,
        true,
        &raw_vorbis_block(
            b"v\xEFndor",
            &[b"TITLE=Coca\xEFne", b"GENRE=Dub", b"GENRE=Dub", b"EMPTY="],
            false,
        ),
    ));
    flac.extend_from_slice(b"FLAC_AUDIO_SINGLE");
    assert!(needs_structural_healing(AudioFormat::Flac, &flac));
    let (snap, env) = capture_raw_header(AudioFormat::Flac, &flac).expect("capture flac");
    let healed = heal_container_bytes(AudioFormat::Flac, &flac).expect("heal flac");
    assert!(!needs_structural_healing(AudioFormat::Flac, &healed));
    let blocks = flac_block_list(&healed, 0).expect("blocks");
    let vc = blocks.iter().find(|(k, _)| *k == 4).expect("vc").1;
    let parsed = parse_vorbis_payload(vc).expect("healed utf8");
    assert_eq!(parsed.vendor, "vïndor");
    assert_eq!(
        parsed.pairs,
        vec![
            ("TITLE".to_owned(), "Cocaïne".to_owned()),
            ("GENRE".to_owned(), "Dub".to_owned()),
            ("GENRE".to_owned(), "Dub".to_owned()),
        ],
        "single-block heal must keep intentional duplicate values and drop empty values"
    );
    let mut restored = Vec::new();
    reconstruct_raw_header(
        AudioFormat::Flac,
        &env,
        &healed,
        &snap.original_audio_digest,
        &mut restored,
    )
    .expect("reconstruct flac");
    assert_eq!(restored, flac);

    // 2. Multi-block FLAC with non-UTF-8 in earlier block.
    let mut multi = b"fLaC".to_vec();
    multi.extend_from_slice(&flac_block(0, false, &[0u8; 34]));
    multi.extend_from_slice(&flac_block(
        4,
        false,
        &raw_vorbis_block(b"old", &[b"COMMENT=Coca\xEFne"], false),
    ));
    multi.extend_from_slice(&flac_block(
        4,
        true,
        &raw_vorbis_block(b"v\xEFndor2", &[b"TITLE=Track"], false),
    ));
    multi.extend_from_slice(b"FLAC_AUDIO_MULTI");
    assert!(needs_structural_healing(AudioFormat::Flac, &multi));
    let (msnap, menv) = capture_raw_header(AudioFormat::Flac, &multi).expect("capture multi");
    let mhealed = heal_container_bytes(AudioFormat::Flac, &multi).expect("heal multi");
    assert!(!needs_structural_healing(AudioFormat::Flac, &mhealed));
    let mut mrestored = Vec::new();
    reconstruct_raw_header(
        AudioFormat::Flac,
        &menv,
        &mhealed,
        &msnap.original_audio_digest,
        &mut mrestored,
    )
    .expect("reconstruct multi");
    assert_eq!(mrestored, multi);

    // 3. Corrupt FLAC comment payload with non-UTF-8 bytes (trailing non-zero after framing bit) is NOT healable.
    let mut corrupt_vc = raw_vorbis_block(b"v", &[b"TITLE=Coca\xEFne"], true);
    corrupt_vc.push(0x42);
    let mut corrupt_flac = b"fLaC".to_vec();
    corrupt_flac.extend_from_slice(&flac_block(0, false, &[0u8; 34]));
    corrupt_flac.extend_from_slice(&flac_block(4, true, &corrupt_vc));
    corrupt_flac.extend_from_slice(b"AUDIO");
    assert!(!needs_structural_healing(AudioFormat::Flac, &corrupt_flac));

    // 4. Ogg Vorbis: non-UTF-8 vendor + comment + large picture spanning >255 segments + chained stream + trailing garbage.
    let serial0 = 0x1020_3040u32;
    let serial1 = 0x5060_7080u32;
    let big_pic = format!("METADATA_BLOCK_PICTURE={}", "A".repeat(70_000));
    let v_id = b"\x01vorbis_id";
    let mut v_comment = b"\x03vorbis".to_vec();
    v_comment.extend_from_slice(&raw_vorbis_block(
        b"v\xEFndor",
        &[b"COMMENT=Coca\xEFne", big_pic.as_bytes(), b"CUSTOM=Stay"],
        true,
    ));
    let v_setup = b"\x05vorbis_setup";
    let mut seg_lacing = Vec::new();
    let mut rem = v_comment.as_slice();
    while rem.len() >= 255 {
        seg_lacing.push(255u8);
        rem = &rem[255..];
    }
    seg_lacing.push(rem.len() as u8);
    let first_segs = &seg_lacing[..255];
    let rest_segs = &seg_lacing[255..];
    let split_at = 255 * 255;
    let mut ogg = Vec::new();
    ogg.extend_from_slice(&build_ogg_page(0x02, 0, serial0, 0, &[v_id]));
    ogg.extend_from_slice(&build_ogg_page_raw_lacing(
        0x00,
        u64::MAX,
        serial0,
        1,
        first_segs,
        &v_comment[..split_at],
    ));
    ogg.extend_from_slice(&build_ogg_page_raw_lacing(
        0x01,
        0,
        serial0,
        2,
        rest_segs,
        &v_comment[split_at..],
    ));
    ogg.extend_from_slice(&build_ogg_page(0x00, 0, serial0, 3, &[v_setup]));
    ogg.extend_from_slice(&build_ogg_page(0x00, 512, serial0, 4, &[b"vorbis_audio_1"]));
    ogg.extend_from_slice(&build_ogg_page(
        0x04,
        1024,
        serial0,
        5,
        &[b"vorbis_audio_2"],
    ));
    // Chained stream must remain verbatim.
    ogg.extend_from_slice(&build_ogg_page(0x02, 0, serial1, 0, &[v_id]));
    ogg.extend_from_slice(&build_ogg_page(0x04, 256, serial1, 1, &[b"chained_audio"]));
    let ogg_chained_slice = ogg[ogg.len()
        - build_ogg_page(0x02, 0, serial1, 0, &[v_id]).len()
        - build_ogg_page(0x04, 256, serial1, 1, &[b"chained_audio"]).len()..]
        .to_vec();
    ogg.extend_from_slice(b"TRAILING_JUNK");

    assert!(needs_structural_healing(AudioFormat::Ogg, &ogg));
    let (osnap, oenv) = capture_raw_header(AudioFormat::Ogg, &ogg).expect("capture ogg");
    let ohealed = heal_container_bytes(AudioFormat::Ogg, &ogg).expect("heal ogg");
    assert!(!needs_structural_healing(AudioFormat::Ogg, &ohealed));
    assert!(
        ohealed.ends_with(&ogg_chained_slice),
        "chained stream kept verbatim"
    );
    let mut opackets = Vec::new();
    ogg_packets(&ohealed, |stream, _, data| {
        if stream == 0 {
            opackets.push(data);
        }
        stream == 0
    })
    .expect("read healed ogg");
    let ocomment = parse_vorbis_payload(&opackets[1][7..]).expect("parse healed ogg comment");
    assert_eq!(ocomment.vendor, "vïndor");
    assert!(
        ocomment
            .pairs
            .contains(&("COMMENT".to_owned(), "Cocaïne".to_owned()))
    );
    assert!(
        ocomment
            .pairs
            .contains(&("CUSTOM".to_owned(), "Stay".to_owned()))
    );
    assert!(
        ocomment
            .pairs
            .iter()
            .any(|(k, v)| k == "METADATA_BLOCK_PICTURE" && v.len() == 70_000)
    );
    let mut orestored = Vec::new();
    reconstruct_raw_header(
        AudioFormat::Ogg,
        &oenv,
        &ohealed,
        &osnap.original_audio_digest,
        &mut orestored,
    )
    .expect("reconstruct ogg");
    assert_eq!(orestored, ogg);

    // 5. Ogg Opus: non-UTF-8 vendor + comment, no framing bit added.
    let o_head = b"OpusHead\x01\x02\x00\x00\x80\xBB\x00\x00\x00\x00\x00";
    let mut o_tags = b"OpusTags".to_vec();
    o_tags.extend_from_slice(&raw_vorbis_block(
        b"op\xEFs",
        &[b"COMMENT=Coca\xEFne", b"ARTIST=Keep"],
        false,
    ));
    let mut opus = Vec::new();
    opus.extend_from_slice(&build_ogg_page(0x02, 0, serial0, 0, &[o_head]));
    opus.extend_from_slice(&build_ogg_page(0x00, 0, serial0, 1, &[&o_tags]));
    opus.extend_from_slice(&build_ogg_page(0x04, 960, serial0, 2, &[b"opus_audio"]));
    assert!(needs_structural_healing(AudioFormat::Opus, &opus));
    let (psnap, penv) = capture_raw_header(AudioFormat::Opus, &opus).expect("capture opus");
    let phealed = heal_container_bytes(AudioFormat::Opus, &opus).expect("heal opus");
    assert!(!needs_structural_healing(AudioFormat::Opus, &phealed));
    let mut ppackets = Vec::new();
    ogg_packets(&phealed, |stream, _, data| {
        if stream == 0 {
            ppackets.push(data);
        }
        stream == 0
    })
    .expect("read healed opus");
    let pcomment = parse_vorbis_payload(&ppackets[1][8..]).expect("parse healed opus");
    assert_eq!(pcomment.vendor, "opïs");
    assert_eq!(
        pcomment.pairs,
        vec![
            ("COMMENT".to_owned(), "Cocaïne".to_owned()),
            ("ARTIST".to_owned(), "Keep".to_owned()),
        ]
    );
    let mut prestored = Vec::new();
    reconstruct_raw_header(
        AudioFormat::Opus,
        &penv,
        &phealed,
        &psnap.original_audio_digest,
        &mut prestored,
    )
    .expect("reconstruct opus");
    assert_eq!(prestored, opus);

    // 6. Ogg with non-UTF-8 comment + audio sharing header page must fail closed (not healable).
    let mut bad_layout = Vec::new();
    bad_layout.extend_from_slice(&build_ogg_page(0x02, 0, serial0, 0, &[o_head]));
    bad_layout.extend_from_slice(&build_ogg_page(0x04, 960, serial0, 1, &[&o_tags, b"audio"]));
    assert!(!needs_structural_healing(AudioFormat::Opus, &bad_layout));

    // 7. Ogg with non-UTF-8 comment + truncated trailing Ogg page must fail closed.
    let mut bad_tail = opus.clone();
    bad_tail.extend_from_slice(b"OggS\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x01\x00\x00\x00\x03\x00\x00\x00\x00\x00\x00\x00\x01\x0a123");
    assert!(!needs_structural_healing(AudioFormat::Opus, &bad_tail));
}

#[test]
fn m4a_core_audio_digest_refuses_truncated_trailing_and_fragmented_boxes() {
    let make_box = |kind: &[u8; 4], payload: &[u8]| -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    };

    // 1. 1..=7-byte truncated header must fail closed.
    assert!(
        matches!(
            core_audio_digest(AudioFormat::M4a, b"junk"),
            Err(Refusal::NoByteInventory { .. })
        ),
        "truncated 4-byte MP4 must be refused"
    );

    // 2. Valid boxes followed by 1..=7 trailing unboxed bytes must fail closed.
    let mut valid = Vec::new();
    valid.extend_from_slice(&make_box(b"ftyp", b"M4A \x00\x00\x00\x00"));
    valid.extend_from_slice(&make_box(b"mdat", b"audio-bytes"));
    assert!(core_audio_digest(AudioFormat::M4a, &valid).is_ok());

    let mut with_tail = valid.clone();
    with_tail.extend_from_slice(b"tail");
    assert!(
        matches!(
            core_audio_digest(AudioFormat::M4a, &with_tail),
            Err(Refusal::NoByteInventory { .. })
        ),
        "trailing unboxed bytes after MP4 boxes must be refused"
    );

    // 3. Top-level fragmented MP4 `moof` box must fail closed.
    let mut fragmented = Vec::new();
    fragmented.extend_from_slice(&make_box(b"ftyp", b"M4A \x00\x00\x00\x00"));
    fragmented.extend_from_slice(&make_box(b"moof", b"frag"));
    fragmented.extend_from_slice(&make_box(b"mdat", b"audio-bytes"));
    assert!(
        matches!(
            core_audio_digest(AudioFormat::M4a, &fragmented),
            Err(Refusal::NoByteInventory { .. })
        ),
        "fragmented MP4 with top-level moof box must be refused"
    );
}
