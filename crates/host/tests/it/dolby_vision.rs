//! Dolby Vision movies through the fully wired session: what the footage records of the
//! configuration comes from the stream information of the track the source decodes, a
//! configuration whose base layer doesn't show on its own fails to import, and one that does shows
//! its base layer exactly as the same HEVC stream without Dolby Vision. The movies, MOV, MP4 and
//! Matroska, are muxed here with craft-media's writers around a real HEVC stream from craft-video's
//! encoder.

use std::io::Cursor;
use std::sync::OnceLock;

use craft_media::isobmff::{
    Brand, CodecConfig, ColorInfo, DolbyVisionConfig, FourCc, FragmentedWriter, HevcConfig, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions,
};
use craft_media::matroska::{self, BlockAdditionMapping, MkvWriter, MuxOptions, TrackKind, TrackSpec};
use effectcraft_engine::render::RenderOpts;
use effectcraft_engine::{Event, Session};
use effectcraft_project::{ColorSpace, Footage, FootageKind, ItemId, ItemKind};
use effectcraft_time::Tick;
use serde_json::{Value, json};
use tempfile::TempDir;

const W: usize = 64;
const H: usize = 48;
const FPS: u32 = 30;
const FRAMES: u16 = 4;

/// An HEVC Main 10 stream tagged BT.2020 HLG, as an iPhone records: [`FRAMES`] flat frames, each
/// brighter than the one before, so a frame shown out of order, twice or not at all shows.
struct Stream {
    hvcc: Vec<u8>,
    /// `hvcc` of the same frames with their colour left unspecified.
    untagged_hvcc: Vec<u8>,
    frames: Vec<(Vec<u8>, bool)>,
}

fn stream() -> &'static Stream {
    static STREAM: OnceLock<Stream> = OnceLock::new();
    STREAM.get_or_init(|| {
        let ((hvcc, frames), (untagged_hvcc, untagged)) = (encode((9, 18, 9)), encode((2, 2, 2)));
        assert!(frames == untagged, "only the configuration states the colour");
        Stream { hvcc, untagged_hvcc, frames }
    })
}

/// [`Stream`]'s configuration and frames, with the H.273 primaries, transfer and matrix `codes`.
fn encode(codes: (u8, u8, u8)) -> (Vec<u8>, Vec<(Vec<u8>, bool)>) {
    use craft_video::hevc::{Encoder, EncoderConfig, Frame, Profile};
    let mut cfg = EncoderConfig::new(W as u32, H as u32, FPS, 1);
    cfg.profile = Profile::Main10;
    (cfg.colour_primaries, cfg.transfer_characteristics, cfg.matrix_coeffs) = codes;
    let mut enc = Encoder::new(cfg).expect("encoder");
    let chroma = vec![512u16; W * H / 4];
    let frames = (0..FRAMES)
        .map(|i| {
            let luma = vec![200 + 150 * i; W * H];
            let p = enc.encode(&Frame { y: &luma, u: &chroma, v: &chroma, y_stride: W, uv_stride: W / 2 }).expect("frame");
            (p.data, p.keyframe)
        })
        .collect();
    (enc.hvcc(), frames)
}

const HLG: ColorInfo = ColorInfo::Nclx { primaries: 9, transfer: 18, matrix: 9, full_range: false };
const PQ: ColorInfo = ColorInfo::Nclx { primaries: 9, transfer: 16, matrix: 9, full_range: false };
const SDR: ColorInfo = ColorInfo::Nclx { primaries: 1, transfer: 1, matrix: 1, full_range: false };

/// The stream's sample entry, of type `format`, tagged `color` or, when None, with no colour of
/// its own, with Dolby Vision configuration `dv`.
fn entry(format: &[u8; 4], color: Option<ColorInfo>, dv: Option<DolbyVisionConfig>) -> SampleEntry {
    let mut e = SampleEntry::hevc(HevcConfig::parse(&stream().hvcc).expect("hvcC"), W as u16, H as u16);
    e.format = FourCc(*format);
    if let Some(v) = e.video.as_mut() {
        v.color = color;
        v.dolby_vision = dv;
    }
    e
}

/// A video track of `entry`, with the stream's frames or, without `frames`, none.
fn track(entry: SampleEntry, frames: bool) -> (TrackConfig, Vec<WriteSample<'static>>) {
    let samples = if frames { stream().frames.as_slice() } else { &[] };
    let samples = samples.iter().map(|(data, key)| WriteSample { data, duration: 1, composition_offset: 0, is_sync: *key }).collect();
    (TrackConfig::new(entry, FPS), samples)
}

/// A movie of `tracks` (each a track and its frames), in that order: a MOV, or with `fragmented`
/// an fMP4, whose header lists no samples.
fn movie_of(tracks: Vec<(TrackConfig, Vec<WriteSample<'static>>)>, fragmented: bool) -> Vec<u8> {
    movie_in(tracks, Brand::Mov, fragmented)
}

/// [`movie_of`] with `brand` for a movie that isn't fragmented: a MOV, or an MP4 of the `mp4`
/// brand. A fragmented movie is always written with the `mp4` brand.
fn movie_in(tracks: Vec<(TrackConfig, Vec<WriteSample<'static>>)>, brand: Brand, fragmented: bool) -> Vec<u8> {
    // Every track goes in before any frame (the fragmented muxer refuses a track after its first
    // fragment). The two muxers have the same calls but share no trait, hence a macro.
    macro_rules! mux {
        ($writer:expr) => {{
            let mut w = $writer;
            let (configs, frames): (Vec<_>, Vec<_>) = tracks.into_iter().unzip();
            let ids: Vec<_> = configs.into_iter().map(|c| w.add_track(c).expect("track")).collect();
            for (t, samples) in ids.into_iter().zip(frames) {
                for s in samples {
                    w.write_sample(t, s).expect("frame");
                }
            }
            w.finish().expect("finish").into_inner()
        }};
    }
    if fragmented {
        mux!(FragmentedWriter::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)))
    } else {
        mux!(Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(brand)).expect("writer"))
    }
}

/// The stream in one track of type `format` with configuration `dv`.
fn movie(format: &[u8; 4], dv: Option<DolbyVisionConfig>, fragmented: bool) -> Vec<u8> {
    movie_of(vec![track(entry(format, Some(HLG), dv), true)], fragmented)
}

/// A sound track in a codec EffectCraft doesn't decode, as the spatial audio a phone records. It
/// sends the whole movie, its picture too, to FilmCraft's reader: EffectCraft's own declines it.
fn undecoded_sound() -> (TrackConfig, Vec<WriteSample<'static>>) {
    let codec = FourCc(*b"apac");
    // An audio sample entry: data reference 1, 2 channels, 16 bits, 48 kHz.
    let mut raw = vec![0; 28];
    (raw[7], raw[17], raw[19]) = (1, 2, 16);
    raw[24..26].copy_from_slice(&48_000u16.to_be_bytes());
    let entry = SampleEntry::audio(codec, CodecConfig::Unknown { fourcc: codec, raw }, 2, 48_000.0, 16);
    (TrackConfig::new(entry, 48_000), vec![WriteSample { data: &[0; 16], duration: 6_400, composition_offset: 0, is_sync: true }])
}

/// The stream in a Matroska movie's video track, with configuration `dv` where Matroska keeps it:
/// in a block addition mapping of the track, and its own configuration `hvcc`. With
/// `undecoded_sound`, a sound track beside it that sends the movie to FilmCraft's reader, as
/// [`undecoded_sound`] does a MOV.
fn matroska(dv: Option<DolbyVisionConfig>, undecoded_sound: bool, color: Option<ColorInfo>, hvcc: &[u8]) -> Vec<u8> {
    let frame_ns = 1_000_000_000 / i64::from(FPS);
    let mut video = TrackSpec::new(TrackKind::Video, "V_MPEGH/ISO/HEVC");
    video.codec_private = hvcc.to_vec();
    video.video_size = Some((W as u32, H as u32));
    video.color = color.map(|c| match c {
        ColorInfo::Nclx { primaries, transfer, matrix, .. } => matroska::Color {
            primaries: Some(primaries.into()),
            transfer_characteristics: Some(transfer.into()),
            matrix_coefficients: Some(matrix.into()),
            range: Some(1),
            ..Default::default()
        },
        // The fixtures tag colour with H.273 codes only.
        other => unimplemented!("no Matroska tag for {other:?}"),
    });
    video.default_duration_ns = Some(frame_ns as u64);
    video.block_addition_mappings = dv.iter().map(BlockAdditionMapping::dolby_vision).collect();
    let mut tracks = vec![video];
    if undecoded_sound {
        let mut sound = TrackSpec::new(TrackKind::Audio, "A_APAC");
        sound.audio = Some((48_000.0, 2, None));
        tracks.push(sound);
    }
    let mut w = MkvWriter::new(Cursor::new(Vec::new()), tracks, MuxOptions::default()).expect("writer");
    for (i, (data, key)) in stream().frames.iter().enumerate() {
        w.write_frame(0, i as i64 * frame_ns, *key, data, None).expect("frame");
        if undecoded_sound {
            w.write_frame(1, i as i64 * frame_ns, true, &[0; 16], None).expect("sound");
        }
    }
    w.finish().expect("finish").into_inner()
}

/// The stream with configuration `dv` in every container, entry type and layout, each once as
/// EffectCraft's own reader opens it and once as FilmCraft's does: file names and movies.
fn movies(dv: fn() -> Option<DolbyVisionConfig>) -> Vec<(String, Vec<u8>)> {
    movies_tagged(dv, Some(HLG), &stream().hvcc)
}

/// `movies` whose containers tag `color`, or nothing when it is None, around the HEVC stream with
/// the configuration `hvcc`, which is all that can state a colour in the stream. FilmCraft's reader
/// opens every movie tagged nothing. An untagged movie whose base layer is HDR goes to FilmCraft's
/// reader whichever reader is named: the container doesn't state its colour in full
/// (`leaves_color_to_dolby_vision`), so the `own` label holds only for the tagged ones. Which
/// reader opened a movie isn't visible from here; the tests check only what it shows.
fn movies_tagged(dv: fn() -> Option<DolbyVisionConfig>, color: Option<ColorInfo>, hvcc: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut movies = Vec::new();
    for (reader, filmcraft) in [("own", false), ("filmcraft", true)] {
        movies.push((format!("{reader}.mkv"), matroska(dv(), filmcraft, color.clone(), hvcc)));
        for format in [b"hvc1", b"dvh1", b"dvhe"] {
            for (layout, brand, fragmented) in [("mov", Brand::Mov, false), ("mp4", Brand::Mp4, false), ("fragmented", Brand::Mp4, true)] {
                let mut video = entry(format, color.clone(), dv());
                video.codec = CodecConfig::Hevc(HevcConfig::parse(hvcc).expect("hvcC"));
                let mut tracks = vec![track(video, true)];
                if filmcraft {
                    tracks.push(undecoded_sound());
                }
                movies.push((format!("{reader}-{}-{layout}.mov", String::from_utf8_lossy(format)), movie_in(tracks, brand, fragmented)));
            }
        }
    }
    movies
}

/// An iPhone recording's configuration: profile 8, base layer compatibility ID 4 (HLG).
fn iphone() -> Option<DolbyVisionConfig> {
    Some(DolbyVisionConfig::new(8, 4, true, false, true, 4).expect("fits"))
}

/// Profile 5: its base layer is only right with the Dolby Vision metadata applied.
fn profile_5() -> Option<DolbyVisionConfig> {
    Some(DolbyVisionConfig::new(5, 4, true, false, true, 0).expect("fits"))
}

/// A test's own folder, removed when it ends.
fn folder() -> TempDir {
    tempfile::tempdir().expect("a temporary folder")
}

/// `name` in `dir`.
fn path(dir: &TempDir, name: &str) -> String {
    dir.path().join(name).to_string_lossy().into_owned()
}

/// Each box on the path `names` from the top level, as its (start, end) in `bytes`.
fn box_path(bytes: &[u8], names: &[&[u8; 4]]) -> Vec<(usize, usize)> {
    let mut found: Vec<(usize, usize)> = Vec::new();
    for name in names {
        let (mut at, end) = found.last().map_or((0, bytes.len()), |&(start, end)| (start + 8, end));
        loop {
            assert!(at + 8 <= end, "no {} box", String::from_utf8_lossy(&name[..]));
            let size = u32::from_be_bytes(bytes[at..at + 4].try_into().expect("size")) as usize;
            if bytes[at + 4..at + 8] == name[..] {
                found.push((at, at + size));
                break;
            }
            at += size;
        }
    }
    found
}

fn set_word(bytes: &mut [u8], at: usize, f: &dyn Fn(u32) -> u32) {
    let value = f(u32::from_be_bytes(bytes[at..at + 4].try_into().expect("word")));
    bytes[at..at + 4].copy_from_slice(&value.to_be_bytes());
}

/// The box on the path `names` with the payload `new` makes of its own. The boxes around it grow
/// with it; the writer puts `moov` after `mdat`, so no chunk offset moves.
fn rewrite_box(bytes: &mut Vec<u8>, names: &[&[u8; 4]], new: impl FnOnce(&[u8]) -> Vec<u8>) {
    let path = box_path(bytes, names);
    let &(start, end) = path.last().expect("a box");
    let payload = new(&bytes[start + 8..end]);
    let old = (end - start - 8) as u32;
    for &(outer, _) in &path {
        set_word(bytes, outer, &|size| size + payload.len() as u32 - old);
    }
    bytes.splice(start + 8..end, payload);
}

/// `movie`, a MOV of the stream, with the one sample description of `other`'s track listed beside
/// its own, before it if `first`, and each frame using the description `uses` gives it, counted
/// from 1.
fn with_a_description(mut movie: Vec<u8>, other: &[u8], first: bool, uses: [u32; FRAMES as usize]) -> Vec<u8> {
    let table = |name| [b"moov", b"trak", b"mdia", b"minf", b"stbl", name];
    let words = |words: &[u32]| words.iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<u8>>();
    let &(from, to) = box_path(other, &table(b"stsd")).last().expect("stsd");
    // The description itself, after `stsd`'s header, version, flags and count.
    let added = &other[from + 16..to];
    rewrite_box(&mut movie, &table(b"stsd"), |stsd| {
        let own = &stsd[8..];
        [&stsd[..4], &words(&[2]), if first { added } else { own }, if first { own } else { added }].concat()
    });
    // A chunk's frames share a description, so each frame gets a chunk of its own: the offset it
    // has in the one chunk the writer makes of them.
    let count = uses.len() as u32;
    rewrite_box(&mut movie, &table(b"stco"), |stco| {
        assert_eq!(stco[4..8], words(&[1]), "one chunk");
        let start = u32::from_be_bytes(stco[8..12].try_into().expect("offset"));
        let offsets = stream().frames.iter().scan(start, |next, (data, _)| {
            let at = *next;
            *next += data.len() as u32;
            Some(at)
        });
        [words(&[0, count]), words(&offsets.collect::<Vec<_>>())].concat()
    });
    // `stsc`'s runs of chunks: the first chunk, its samples, and the description they use.
    let runs: Vec<u32> = (1..).zip(uses).flat_map(|(chunk, description)| [chunk, 1, description]).collect();
    rewrite_box(&mut movie, &table(b"stsc"), |_| [words(&[0, count]), words(&runs)].concat());
    movie
}

/// A movie whose one track carries an APV sample description and no frames: only the
/// description is ever taken from it.
fn apv_description_movie() -> Vec<u8> {
    use craft_media::isobmff::ApvConfig;
    use craft_video::apv::{Encoder, Profile};
    let encoder = Encoder::new(Profile::P422_10, 16, 16).expect("apv encoder");
    let entry = SampleEntry::apv(ApvConfig::from_record(encoder.decoder_config_record()).expect("apvC"), 16, 16);
    movie_of(vec![track(entry, false)], false)
}

/// `bytes` written to `name` in `dir` and imported with File ▸ Import into a new composition: the
/// session and the import's result.
fn import(dir: &TempDir, name: &str, bytes: &[u8]) -> (Session, Value) {
    let p = path(dir, name);
    std::fs::write(&p, bytes).expect("write");
    let mut s = effectcraft_host::session();
    let r = s.execute_checked("file.import", json!({"paths": [p], "newComp": true})).expect("import");
    (s, r)
}

/// The item an import made.
fn id_of(r: &Value) -> ItemId {
    ItemId(r["items"][0].as_u64().unwrap_or_else(|| panic!("no item: {r}")))
}

fn footage(s: &Session, r: &Value) -> Footage {
    item(s, id_of(r))
}

/// The footage of item `id`.
fn item(s: &Session, id: ItemId) -> Footage {
    match &s.project.item(id).expect("the item").kind {
        ItemKind::Footage(f) => f.clone(),
        k => panic!("not footage: {k:?}"),
    }
}

/// Every frame of the composition the import made, rendered.
fn frames(s: &Session) -> Vec<Vec<[f32; 4]>> {
    let comp = s.active_comp_id().expect("the new composition");
    (0..FRAMES).map(|i| s.render(comp, Tick::from_seconds_f64((f64::from(i) + 0.5) / f64::from(FPS)), RenderOpts::default()).data).collect()
}

fn mean(frame: &[[f32; 4]]) -> f32 {
    frame.iter().map(|p| p[0] + p[1] + p[2]).sum::<f32>() / frame.len() as f32
}

/// `dvh1`, `dvhe` and an iPhone recording's `hvc1` with Dolby Vision 8.4 show their base layer,
/// whichever reader opens them: every frame as the same stream in a plain `hvc1` movie shows it,
/// each frame its own. The footage records the configuration it was read from.
#[test]
fn dolby_vision_8_4_shows_every_frame_as_the_plain_hevc_movie_does() {
    let dir = folder();
    let (s, r) = import(&dir, "plain.mov", &movie(b"hvc1", None, false));
    assert_eq!(footage(&s, &r).dolby_vision, None);
    let plain = frames(&s);
    for pair in plain.windows(2) {
        assert!(mean(&pair[1]) > mean(&pair[0]), "each frame is brighter than the one before");
    }
    let recorded = iphone().map(|c| c.summary());
    for (name, bytes) in movies(iphone) {
        let (s, r) = import(&dir, &name, &bytes);
        // The sound that sends a movie to FilmCraft's reader is the one thing to warn about.
        let codec = if name.ends_with(".mkv") { " (A_APAC)" } else { "" };
        let sound = name.starts_with("filmcraft").then(|| format!("{name}: its sound{codec} can't be played, so it stays silent"));
        assert_eq!((&r["errors"], &r["warnings"]), (&json!([]), &json!(sound.as_slice())), "{name}: {r}");
        assert_eq!(footage(&s, &r).dolby_vision, recorded, "{name}");
        assert!(frames(&s) == plain, "{name} shows other frames than the plain hvc1 movie");
    }
}

/// An iPhone recording's configuration is named in its metadata and the Media Browser's file
/// information, and the saved project keeps it.
#[test]
fn an_iphone_recording_names_its_configuration_and_keeps_it_when_saved() {
    let dir = folder();
    let (mut s, r) = import(&dir, "iphone.mov", &movie(b"hvc1", iphone(), false));
    // How the footage's information names an iPhone recording's configuration.
    let named = "Dolby Vision 8.4 (HLG base layer)";
    let m = s.execute("item.metadata", json!({"item": r["items"][0]})).expect("metadata");
    assert_eq!(m["item"]["dolbyVision"], named, "{m}");
    let browsed = s.execute("mediaBrowser.fileInfo", json!({"path": path(&dir, "iphone.mov")})).expect("file info");
    assert_eq!(browsed["footage"]["dolbyVision"], named, "{browsed}");
    let saved = path(&dir, "iphone.ecproj");
    s.execute("file.saveAs", json!({"path": saved})).expect("save");
    let mut back = effectcraft_host::session();
    back.execute("file.open", json!({"path": saved})).expect("open");
    assert_eq!(footage(&back, &r).dolby_vision, footage(&s, &r).dolby_vision);
}

/// An iPhone recording's base layer is HLG, and its import says so twice: the configuration names
/// the base layer, and the footage is HLG that is shown tone mapped to SDR. That holds in every
/// container, Matroska's block addition mapping included, and whichever reader opens the movie.
#[test]
fn an_iphone_recording_names_its_hlg_base_layer_and_imports_tone_mapped() {
    let dir = folder();
    for (name, bytes) in movies(iphone) {
        let (mut s, r) = import(&dir, &name, &bytes);
        let f = footage(&s, &r);
        assert!(f.tone_map_hdr_applies(), "{name}: {:?}, Tone Map HDR to SDR {}", f.color_profile, f.tone_map_hdr);
        let m = s.execute("item.metadata", json!({"item": r["items"][0]})).expect("metadata");
        assert_eq!((&m["item"]["dolbyVision"], &m["item"]["toneMapHdr"]), (&json!("Dolby Vision 8.4 (HLG base layer)"), &json!(true)), "{name}: {m}");
    }
}

/// A recording whose container tags no colour, so that only its HEVC stream states it, or nothing
/// does. The configuration names an HLG base layer, which is the very stream the footage shows: the
/// movie is read as HLG, tone mapped on import, and shows the frames of the tagged one.
#[test]
fn an_iphone_recording_its_container_does_not_tag_is_read_as_hlg_too() {
    let dir = folder();
    let (tagged, _) = import(&dir, "tagged.mov", &movie(b"hvc1", iphone(), false));
    let shown = frames(&tagged);
    for (stated, hvcc) in [("stream", &stream().hvcc), ("nowhere", &stream().untagged_hvcc)] {
        for (name, bytes) in movies_tagged(iphone, None, hvcc) {
            let name = format!("{stated}-{name}");
            let (s, r) = import(&dir, &name, &bytes);
            let f = footage(&s, &r);
            assert_eq!(f.dolby_vision, iphone().map(|c| c.summary()), "{name}");
            assert_eq!(f.color_profile, Some(ColorSpace::Rec2100Hlg), "{name}");
            assert!(f.tone_map_hdr_applies(), "{name}");
            assert!(frames(&s) == shown, "{name} shows other frames than the tagged movie");
        }
    }
}

/// Profile 5 has no base layer that shows without the Dolby Vision metadata: File ▸ Import makes
/// nothing and says so, naming the profile, whatever container and entry type hold it, however the
/// movie is laid out and whichever reader opens it. The browser's import (from memory) refuses it
/// too.
#[test]
fn profile_5_fails_to_import_naming_the_profile() {
    let dir = folder();
    for (name, bytes) in movies(profile_5) {
        let (s, r) = import(&dir, &name, &bytes);
        assert_eq!(r["items"], json!([]), "{name}: {r}");
        let errors = r["errors"].to_string();
        assert!(errors.contains(&name) && errors.contains("Dolby Vision profile 5"), "{name}: {r}");
        assert!(!s.project.items.values().any(|i| matches!(i.kind, ItemKind::Footage(_))), "{name}");
        let e = effectcraft_media::probe_bytes(&name, bytes.into()).err().unwrap_or_else(|| panic!("{name} probed from memory"));
        assert!(e.to_string().contains("Dolby Vision profile 5"), "{name}: {e}");
    }
}

/// A project saved without its footage's metadata (written by hand, or converted) has its movies
/// probed by the check after it opens. A movie the probe refuses is there, so it isn't missing and
/// is left as it was saved, and the check says why it couldn't read it, to its caller and to the
/// user.
#[test]
fn the_footage_check_says_why_it_cannot_read_profile_5_saved_without_metadata() {
    let dir = folder();
    let p = path(&dir, "profile-5.mov");
    std::fs::write(&p, movie(b"dvh1", profile_5(), false)).expect("write");
    let mut s = effectcraft_host::session();
    let saved = Footage { path: p.clone(), kind: FootageKind::Video, ..Footage::default() };
    let id = std::sync::Arc::make_mut(&mut s.project).add_item("profile-5.mov", Default::default(), None, ItemKind::Footage(saved.clone()));
    s.drain_events();
    let r = s.execute_checked("footage.check", json!({"wait": true})).expect("check");
    assert_eq!((&r["missing"], &r["probed"]), (&json!(0), &json!(0)), "{r}");
    let errors = r["errors"].to_string();
    assert!(errors.contains(&p) && errors.contains("Dolby Vision profile 5"), "{r}");
    let told = s.drain_events().into_iter().any(|e| matches!(e, Event::Toast { message, .. } if message.contains("Dolby Vision profile 5")));
    assert!(told, "the user is told why");
    assert_eq!(item(&s, id), saved);
}

/// What the session shows of item `id`, whose file is a movie the probe refuses but which no probe
/// read: no frame of it, and the item's problem gives the probe's reason, `refused`.
fn shows_only_the_refusal(s: &mut Session, id: ItemId, refused: &str, what: &str) {
    for frame in frames(s) {
        assert!(frame.iter().all(|p| p[3] == 0.0), "{what}: a frame shows");
    }
    let summary = s.execute("project.summary", json!({})).expect("summary");
    let listed = summary["items"].as_array().and_then(|items| items.iter().find(|i| i["id"] == id.0)).cloned().unwrap_or_default();
    assert!(listed["problem"].as_str().is_some_and(|why| why.contains(refused)), "{what}: {listed}");
}

/// `footage.relink` points an item at a file without probing it. A profile 5 movie it points at
/// is refused when its file is opened to be read, whatever container holds it and whichever reader
/// opens it: nothing of it shows, and the item says why.
#[test]
fn footage_relinked_to_profile_5_shows_nothing_and_says_why() {
    let dir = folder();
    for (name, bytes) in movies(profile_5) {
        let (mut s, r) = import(&dir, "iphone.mov", &movie(b"hvc1", iphone(), false));
        let target = path(&dir, &name);
        std::fs::write(&target, bytes).expect("write");
        s.execute_checked("footage.relink", json!({"item": r["items"][0], "path": target})).expect("relink");
        shows_only_the_refusal(&mut s, id_of(&r), "Dolby Vision profile 5", &name);
    }
}

/// A file written over after its import is read without a probe. When it now holds a movie the
/// probe would refuse, profile 5 or one whose configuration changes partway, it is refused when it
/// is opened to be read: nothing of it shows, and the item gives the probe's reason.
#[test]
fn footage_written_over_with_a_refused_movie_shows_nothing_and_says_why() {
    let dir = folder();
    let changing = with_a_description(movie(b"hvc1", iphone(), false), &movie(b"dvh1", profile_5(), false), false, [1, 1, 2, 2]);
    for (name, bytes, refused) in
        [("profile-5.mov", movie(b"dvh1", profile_5(), false), "Dolby Vision profile 5"), ("changing.mov", changing, "Dolby Vision configuration changes")]
    {
        let (mut s, r) = import(&dir, name, &movie(b"hvc1", iphone(), false));
        std::fs::write(path(&dir, name), bytes).expect("write over");
        shows_only_the_refusal(&mut s, id_of(&r), refused, name);
    }
}

/// A fragmented movie's header can declare a video track whose samples never come. What is read
/// of the movie is the track that plays: here the first declares profile 5, which would be
/// refused, and the second, without Dolby Vision, plays.
#[test]
fn a_fragmented_movie_is_read_from_the_track_that_plays() {
    let bytes = movie_of(vec![track(entry(b"dvh1", Some(HLG), profile_5()), false), track(entry(b"hvc1", Some(SDR), None), true)], true);
    let dir = folder();
    let (s, r) = import(&dir, "two-tracks.mp4", &bytes);
    assert_eq!(r["errors"], json!([]), "{r}");
    assert_eq!(footage(&s, &r).dolby_vision, None);
    let shown = frames(&s);
    for pair in shown.windows(2) {
        assert!(mean(&pair[1]) > mean(&pair[0]), "each frame of the second track is shown");
    }
}

/// A track can list more than one sample description, and its frames name the one they use, which
/// is the one the decoder is handed. The footage is read from that one: a first description of
/// profile 5 that no frame uses doesn't refuse the movie, and profile 5 that the frames use is
/// refused behind a first description that would show.
#[test]
fn a_movie_is_read_from_the_sample_description_its_frames_use() {
    let dir = folder();
    let unused = with_a_description(movie(b"dvh1", profile_5(), false), &movie(b"hvc1", iphone(), false), false, [2; FRAMES as usize]);
    let (s, r) = import(&dir, "unused-profile-5.mov", &unused);
    assert_eq!((&r["errors"], &r["warnings"]), (&json!([]), &json!([])), "{r}");
    assert_eq!(footage(&s, &r).dolby_vision, iphone().map(|c| c.summary()));
    let used = with_a_description(movie(b"hvc1", iphone(), false), &movie(b"dvh1", profile_5(), false), false, [2; FRAMES as usize]);
    let (_, r) = import(&dir, "used-profile-5.mov", &used);
    assert_eq!(r["items"], json!([]), "{r}");
    assert!(r["errors"].to_string().contains("Dolby Vision profile 5"), "{r}");
}

/// One decoder and one colour profile serve a whole clip, so nothing read from a movie whose frames
/// change Dolby Vision configuration partway is right for all of them: File ▸ Import makes nothing
/// and says why, whatever the other configuration is and whichever comes first. The browser's
/// import refuses it too.
#[test]
fn a_movie_that_changes_configuration_partway_is_refused_saying_so() {
    let hdr10 = Some(DolbyVisionConfig::new(8, 4, true, false, true, 1).expect("fits"));
    let dir = folder();
    for (name, other) in
        [("profile-5", entry(b"dvh1", Some(HLG), profile_5())), ("hdr10", entry(b"hvc1", Some(PQ), hdr10)), ("none", entry(b"hvc1", Some(HLG), None))]
    {
        for (order, uses) in [("then", [1, 1, 2, 2]), ("after", [2, 2, 1, 1])] {
            let name = format!("8.4-{order}-{name}.mov");
            let other = movie_of(vec![track(other.clone(), true)], false);
            let bytes = with_a_description(movie(b"hvc1", iphone(), false), &other, false, uses);
            let (_, r) = import(&dir, &name, &bytes);
            assert_eq!(r["items"], json!([]), "{name}: {r}");
            let errors = r["errors"].to_string();
            assert!(errors.contains(&name) && errors.contains("Dolby Vision configuration changes"), "{name}: {r}");
            let e = effectcraft_media::probe_bytes(&name, bytes.into()).err().unwrap_or_else(|| panic!("{name} probed from memory"));
            assert!(e.to_string().contains("Dolby Vision configuration changes"), "{name}: {e}");
        }
    }
}

/// Frames that use two sample descriptions of one kind of Dolby Vision, as two iPhone recordings
/// joined without encoding again can, show as the movie without any does. The level, which says
/// how much there is to decode and nothing of how it shows, may differ.
#[test]
fn a_movie_whose_descriptions_agree_on_dolby_vision_shows_every_frame() {
    let dir = folder();
    let (plain, _) = import(&dir, "plain.mov", &movie(b"hvc1", None, false));
    let shown = frames(&plain);
    for level in [4, 9] {
        let other = movie(b"hvc1", Some(DolbyVisionConfig::new(8, level, true, false, true, 4).expect("fits")), false);
        let name = format!("level-{level}.mov");
        let (s, r) = import(&dir, &name, &with_a_description(movie(b"hvc1", iphone(), false), &other, false, [1, 1, 2, 2]));
        assert_eq!((&r["errors"], &r["warnings"]), (&json!([]), &json!([])), "{name}: {r}");
        assert_eq!(footage(&s, &r).dolby_vision, iphone().map(|c| c.summary()), "{name}");
        assert!(frames(&s) == shown, "{name} shows other frames than the plain movie");
    }
}

/// The frames' own description decides not just what is read of the movie but how its samples are
/// decoded: with an APV description listed first and the frames naming their plain HEVC one,
/// the movie plays as the plain HEVC movie it is, not down the APV route only APV samples
/// survive.
#[test]
fn frames_are_played_when_only_the_unused_description_is_apv() {
    let dir = folder();
    let (plain, _) = import(&dir, "plain.mov", &movie(b"hvc1", None, false));
    let shown = frames(&plain);
    let with = with_a_description(movie(b"hvc1", None, false), &apv_description_movie(), true, [2; FRAMES as usize]);
    let (s, r) = import(&dir, "unused-apv-first.mov", &with);
    assert_eq!((&r["errors"], &r["warnings"]), (&json!([]), &json!([])), "{r}");
    assert_eq!(frames(&s), shown, "{r}: frames differ from the plain HEVC movie's");
}

/// File ▸ Reload Footage reads the configuration again: a file that gained one shows it, and one
/// that lost it no longer does.
#[test]
fn reload_footage_reads_the_configuration_again() {
    let dir = folder();
    let (mut s, r) = import(&dir, "reloaded.mov", &movie(b"hvc1", None, false));
    for dv in [iphone(), None] {
        std::fs::write(path(&dir, "reloaded.mov"), movie(b"hvc1", dv.clone(), false)).expect("rewrite");
        s.execute_checked("file.reloadFootage", json!({"items": [r["items"][0]]})).expect("reload");
        assert_eq!(footage(&s, &r).dolby_vision, dv.map(|c| c.summary()));
    }
}
