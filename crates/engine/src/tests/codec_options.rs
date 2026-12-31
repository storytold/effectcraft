//! M13.4: HEVC / AV1 output modules and the WebM codec / Opus options over the command API.

use effectcraft_project::render_queue::{Channels, CodecProfile, OpusApplication, OutputFormat, RateControlMode, VideoCodecOptions, WebmVideoCodec};
use serde_json::json;

use crate::Session;
use crate::render_queue::PlannedOutput;

fn session() -> Session {
    let mut s = Session::default();
    s.execute("file.openDemoProject", json!({})).unwrap();
    s
}

#[test]
fn h264_preset_checks_the_final_output_format() {
    use effectcraft_project::render_queue::H264Preset;
    let mut s = session();
    let item = s.execute("renderQueue.add", json!({"format":"prores"})).unwrap();
    let id = &item["item"];
    let set = "renderQueue.setOutputModule";
    s.execute(set, json!({"item":id, "output":"clip.mp4", "h264Preset":"speed"})).unwrap();
    let output = &s.project.render_queue[0].output;
    assert_eq!(output.format, OutputFormat::H264);
    assert_eq!(output.h264_preset, H264Preset::Speed);

    assert!(s.execute(set, json!({"item":id, "output":"clip.mov", "h264Preset":"quality"})).is_err());
    assert_eq!(s.project.render_queue[0].output.format, OutputFormat::H264);
    assert!(s.execute(set, json!({"item":id, "format":"hevc", "output":"clip.mp4", "h264Preset":"speed"})).is_err());
    s.execute(set, json!({"item":id, "format":"h264", "output":"clip.mov", "h264Preset":"quality"})).unwrap();
    assert_eq!(s.project.render_queue[0].output.h264_preset, H264Preset::Quality);
}

#[test]
fn h264_preset_survives_edits_and_rejects_invalid_options() {
    use effectcraft_project::render_queue::H264Preset;
    let mut s = session();
    let item = s.execute("renderQueue.add", json!({"format":"h264", "h264Preset":"speed"})).unwrap();
    let id = &item["item"];
    let set = "renderQueue.setOutputModule";
    s.execute(set, json!({"item":id, "bitrate":5000})).unwrap();
    assert_eq!(s.project.render_queue[0].output.h264_preset, H264Preset::Speed);
    for bad in [json!("fastest"), json!(42), json!({})] {
        assert!(s.execute(set, json!({"item":id, "h264Preset":bad})).is_err());
    }
    assert!(s.execute(set, json!({"item":id, "format":"hevc", "h264Preset":"speed"})).is_err());
    s.execute(set, json!({"item":id, "h264Preset":"Quality"})).unwrap();
    assert_eq!(s.project.render_queue[0].output.h264_preset, H264Preset::Quality);
}

#[test]
fn hevc_and_av1_output_module_options() {
    let mut s = session();
    let a = s
        .execute(
            "renderQueue.add",
            json!({"format": "hevc", "profile": "main10", "level": "4.1", "rateControl": "quality", "quality": 85, "keyframeInterval": 30}),
        )
        .unwrap();
    assert!(a["outputPath"].as_str().unwrap().ends_with(".mp4"), "{a}");
    let om = &s.project.render_queue[0].output;
    assert_eq!(om.format, OutputFormat::Hevc);
    assert_eq!(om.codec, VideoCodecOptions { profile: CodecProfile::Main10, level: Some(41), rate_control: RateControlMode::Quality, quality: 85 });
    assert_eq!(om.keyframe_interval, 30);
    assert_eq!(a["output"]["codec"]["profile"], "Main10", "{a}");
    let id = a["item"].clone();
    s.execute("renderQueue.setOutputModule", json!({"item": id, "format": "av1", "level": null, "rateControl": "bitrate", "bitrate": 3000})).unwrap();
    let om = &s.project.render_queue[0].output;
    assert_eq!((om.format, om.codec.level, om.codec.rate_control, om.bitrate_kbps), (OutputFormat::Av1, None, RateControlMode::Bitrate, 3000));
    assert!(s.execute("renderQueue.setOutputModule", json!({"item": id, "channels": "rgba"})).is_err(), "AV1 MP4 has no alpha");
    assert!(s.execute("renderQueue.setOutputModule", json!({"item": id, "profile": "high"})).is_err());
    assert!(s.execute("renderQueue.setOutputModule", json!({"item": id, "level": "0.5"})).is_err());
    assert!(s.execute("renderQueue.setOutputModule", json!({"item": id, "rateControl": "cbr2"})).is_err());

    s.execute("renderQueue.setOutputModule", json!({"item": id, "format": "webm", "channels": "rgba"})).unwrap();
    assert_eq!(s.project.render_queue[0].output.channels, Channels::Rgba);
    s.execute("renderQueue.setOutputModule", json!({"item": id, "webmCodec": "av1", "audioBitrate": 24, "opusApplication": "voice"})).unwrap();
    let om = &s.project.render_queue[0].output;
    assert_eq!((om.webm_codec, om.channels, om.opus_bitrate_kbps, om.opus_application), (WebmVideoCodec::Av1, Channels::Rgb, 24, OpusApplication::Voip));
    assert!(s.execute("renderQueue.setOutputModule", json!({"item": id, "webmCodec": "theora"})).is_err());
}

/// An explicit format wins over the output file's extension, which follows it (#154:
/// `effectcraft-cli render --format hevc --out x.mp4` wrote H.264). Without a format, the extension
/// still picks one.
#[test]
fn an_explicit_format_wins_over_the_output_extension() {
    let mut s = session();
    let cases = [
        ("hevc", "/out/x.mp4", OutputFormat::Hevc, "/out/x.mp4"),
        ("av1", "/out/x.mp4", OutputFormat::Av1, "/out/x.mp4"),
        ("hevc", "/out/x.mov", OutputFormat::Hevc, "/out/x.mp4"),
        ("av1", "/out/x.webm", OutputFormat::Av1, "/out/x.mp4"),
        ("prores", "/out/x.mp4", OutputFormat::ProRes, "/out/x.mov"),
    ];
    for (k, (format, out, want, path)) in cases.into_iter().enumerate() {
        s.execute("renderQueue.add", json!({"format": format, "output": out})).unwrap();
        let om = &s.project.render_queue[k].output;
        assert_eq!((om.format, om.output.as_str()), (want, path), "{format} → {out}");
        // A second output module of the item behaves the same.
        s.execute("render.addOutputModule", json!({"index": k + 1, "format": format, "output": out})).unwrap();
        let extra = &s.project.render_queue[k].extra_outputs[0];
        assert_eq!((extra.format, extra.output.as_str()), (want, path), "addOutputModule {format} → {out}");
    }
    // No format: the extension picks it, as before. A format the extension agrees with keeps
    // the name as given (the CLI passes the extension as the format).
    s.execute("renderQueue.add", json!({"output": "/out/y.mov"})).unwrap();
    assert_eq!(s.project.render_queue.last().unwrap().output.format, OutputFormat::ProRes);
    s.execute("renderQueue.add", json!({"format": "png", "output": "/out/still.png"})).unwrap();
    let om = &s.project.render_queue.last().unwrap().output;
    assert_eq!((om.format, om.output.as_str()), (OutputFormat::PngSequence, "/out/still.png"));
}

/// Output To only changes the format when the format can't write the new extension: HEVC and AV1
/// write `.mp4` too, so they stay (#179). Other extensions still pick a file type.
#[test]
fn output_to_keeps_a_format_that_writes_the_extension() {
    let mut s = session();
    let cases = [
        ("hevc", "/out/x.mp4", OutputFormat::Hevc, "/out/x.mp4"),
        ("av1", "/out/x.mp4", OutputFormat::Av1, "/out/x.mp4"),
        ("h264", "/out/x.mov", OutputFormat::ProRes, "/out/x.mov"),
        ("prores", "/out/x.mp4", OutputFormat::H264, "/out/x.mp4"),
        ("h264", "/out/x.mp4", OutputFormat::H264, "/out/x.mp4"),
    ];
    for (format, out, want, path) in cases {
        let a = s.execute("renderQueue.add", json!({"format": format})).unwrap();
        let r = s.execute("renderQueue.setOutput", json!({"item": a["item"], "path": out})).unwrap();
        let om = &s.project.render_queue.last().unwrap().output;
        assert_eq!((om.format, om.output.as_str()), (want, path), "{format} → {out}");
        if OutputFormat::from_name(format) == Some(want) {
            assert_eq!(r["outputModuleSummary"], a["outputModuleSummary"], "{format} → {out}: the module is unchanged");
        }
    }
    // The module's own default name (HEVC resolves to `Main.mp4`) changes nothing either.
    let a = s.execute("renderQueue.add", json!({"format": "hevc"})).unwrap();
    let r = s.execute("renderQueue.setOutput", json!({"item": a["item"], "path": a["outputPath"]})).unwrap();
    assert_eq!((&r["output"]["format"], &r["outputModuleSummary"]), (&json!("Hevc"), &a["outputModuleSummary"]), "{r}");
}

/// Output To ends in the format's extension exactly once (#293). A name from a save dialog
/// filtered to projects (`Comp 1.mov.ecproj`; for a PNG sequence every frame got `.png.ecproj`)
/// loses the `.ecproj` and picks the file type from the extension before it; a comp named
/// `Comp 2.mov` renders to `Comp 2.mov`, not `Comp 2.mov.mov`.
#[test]
fn output_to_ends_in_the_format_extension_once() {
    let mut s = session();
    let cases = [
        ("h264", "/out/Comp 1.mov.ecproj", OutputFormat::ProRes, "/out/Comp 1.mov"),
        ("png", "/out/Comp 1_[#####].png.ecproj", OutputFormat::PngSequence, "/out/Comp 1_[#####].png"),
        ("prores", "/out/Comp 2.mov.mov", OutputFormat::ProRes, "/out/Comp 2.mov"),
        ("prores", "/out/render", OutputFormat::ProRes, "/out/render.mov"),
    ];
    for (format, out, want, path) in cases {
        let a = s.execute("renderQueue.add", json!({"format": format})).unwrap();
        let r = s.execute("renderQueue.setOutput", json!({"item": a["item"], "path": out})).unwrap();
        let om = &s.project.render_queue.last().unwrap().output;
        assert_eq!((om.format, om.output.as_str()), (want, path), "{format} → {out}");
        assert!(r["outputPath"].as_str().unwrap().ends_with(&path[5..]), "{r}");
    }
    s.execute("comp.new", json!({"name": "Comp 2.mov", "width": 64, "height": 36, "frameRate": 30, "duration": 1})).unwrap();
    for (format, name) in [("prores", "Comp 2.mov"), ("h264", "Comp 2.mov.mp4"), ("png", "Comp 2.mov_[#####].png")] {
        let a = s.execute("renderQueue.add", json!({"format": format})).unwrap();
        let path = a["outputPath"].as_str().unwrap();
        assert_eq!(std::path::Path::new(path).file_name().unwrap().to_string_lossy(), name, "{format}: {path}");
    }
}

/// An explicit RGB + Alpha request with the AV1 WebM codec (which has no alpha) is refused, not
/// silently rendered opaque (#166). Without `channels`, AV1 WebM renders RGB as before.
#[test]
fn av1_webm_refuses_requested_alpha() {
    let mut s = session();
    let n = s.project.render_queue.len();
    let e = s.execute("renderQueue.add", json!({"format": "webm", "webmCodec": "av1", "channels": "rgba"})).unwrap_err().to_string();
    assert!(e.contains("AV1 WebM has no alpha channel"), "{e}");
    assert_eq!(s.project.render_queue.len(), n, "nothing queued");
    let a = s.execute("renderQueue.add", json!({"format": "webm", "channels": "rgba"})).unwrap();
    let e = s.execute("renderQueue.setOutputModule", json!({"item": a["item"], "webmCodec": "av1", "channels": "rgba"})).unwrap_err().to_string();
    assert!(e.contains("AV1 WebM has no alpha channel"), "{e}");
    let om = &s.project.render_queue.last().unwrap().output;
    assert_eq!((om.webm_codec, om.channels), (WebmVideoCodec::Vp9, Channels::Rgba), "unchanged");
    s.execute("renderQueue.add", json!({"format": "webm", "webmCodec": "av1"})).unwrap();
    let om = &s.project.render_queue.last().unwrap().output;
    assert_eq!((om.webm_codec, om.channels), (WebmVideoCodec::Av1, Channels::Rgb));
}

/// A `comp` that names no composition says so, rather than "no active composition" (#155).
#[test]
fn an_unknown_comp_is_named_in_the_error() {
    let mut s = session();
    for (cmd, p) in [("renderQueue.add", json!({"comp": "Nope", "output": "/out/x.mp4"})), ("comp.settings", json!({"comp": 99_999, "width": 10}))] {
        let e = s.execute(cmd, p.clone()).unwrap_err().to_string();
        let name = p["comp"].to_string();
        assert!(e.contains(&format!("no composition {name}")), "{cmd}: {e}");
    }
}

/// OpenEXR compression and bit depth over the command API (#2911): set on add, on an Output
/// Module and on a second module, refused when unknown, and kept
/// through a project save and load. A module that doesn't name them stays ZIP, 32-bit float.
#[test]
fn exr_compression_and_bit_depth_options() {
    use effectcraft_project::render_queue::{ExrBitDepth, ExrCompression};
    let mut s = session();
    let a = s.execute("renderQueue.add", json!({"format": "exr"})).unwrap();
    let om = &s.project.render_queue[0].output;
    assert_eq!((om.format, om.exr_compression, om.exr_bit_depth), (OutputFormat::ExrSequence, ExrCompression::Zip, ExrBitDepth::Float));
    let id = a["item"].clone();
    s.execute("renderQueue.setOutputModule", json!({"item": id, "exrCompression": "piz", "exrBitDepth": "half"})).unwrap();
    let om = &s.project.render_queue[0].output;
    assert_eq!((om.exr_compression, om.exr_bit_depth, om.name.as_str()), (ExrCompression::Piz, ExrBitDepth::Half, "Custom"));
    s.execute("renderQueue.setOutputModule", json!({"item": id, "exrCompression": "DWAB", "exrBitDepth": 32})).unwrap();
    let om = &s.project.render_queue[0].output;
    assert_eq!((om.exr_compression, om.exr_bit_depth), (ExrCompression::Dwab, ExrBitDepth::Float));
    for bad in [json!({"exrCompression": "htj2k"}), json!({"exrBitDepth": "8"}), json!({"exrCompression": 3})] {
        let mut p = bad.clone();
        p["item"] = id.clone();
        assert!(s.execute("renderQueue.setOutputModule", p).is_err(), "{bad}");
    }
    assert_eq!(s.project.render_queue[0].output.exr_compression, ExrCompression::Dwab, "a refused value changes nothing");
    s.execute("render.addOutputModule", json!({"item": id, "format": "exr", "exrCompression": "b44a", "exrBitDepth": "half"})).unwrap();
    let extra = &s.project.render_queue[0].extra_outputs[0];
    assert_eq!((extra.exr_compression, extra.exr_bit_depth), (ExrCompression::B44a, ExrBitDepth::Half));
    let b = s.execute("renderQueue.add", json!({"format": "exr", "exrCompression": "rle", "exrBitDepth": "16"})).unwrap();
    assert_eq!(b["output"]["exr_compression"], "Rle", "{b}");
    let log = s.project.render_queue[1].output.describe();
    assert!(log.contains(&("Compression", "RLE".to_string())) && log.contains(&("Bit Depth", "16-bit Half Float".to_string())), "{log:?}");

    let dir = std::env::temp_dir().join(format!("ec-exr-options-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("exr.ecproj");
    std::fs::write(&path, s.project.to_file_json().unwrap()).unwrap();
    let mut t = Session::default();
    t.execute("file.open", json!({"path": path})).unwrap();
    let q = &t.project.render_queue;
    assert_eq!((q[0].output.exr_compression, q[0].output.exr_bit_depth), (ExrCompression::Dwab, ExrBitDepth::Float));
    assert_eq!((q[0].extra_outputs[0].exr_compression, q[0].extra_outputs[0].exr_bit_depth), (ExrCompression::B44a, ExrBitDepth::Half));
    assert_eq!((q[1].output.exr_compression, q[1].output.exr_bit_depth), (ExrCompression::Rle, ExrBitDepth::Half));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Settings ▸ Export ▸ Append Bit Depth to File Name names a half-float OpenEXR module's frames
/// `_16bpc` and a 32-bit one's `_32bpc` (#2911).
#[test]
fn append_bit_depth_follows_the_exr_bit_depth() {
    use effectcraft_project::render_queue::{ExrBitDepth, RenderQueueItem};
    let mut s = session();
    s.execute("prefs.set", json!({"values": {"export.appendBitsToName": true}})).unwrap();
    let mut item = RenderQueueItem::new(1, s.active_comp_id().unwrap());
    item.output = effectcraft_project::render_queue::OutputModule::for_format(OutputFormat::ExrSequence);
    item.output.output = "/out/Main_[#####].exr".into();
    for (depth, tag) in [(ExrBitDepth::Half, "_16bpc"), (ExrBitDepth::Float, "_32bpc")] {
        item.output.exr_bit_depth = depth;
        let outs = s.outputs_of(&item, None).unwrap();
        assert!(outs.iter().all(|o| o.path.contains(tag)), "{depth:?}: {outs:?}");
    }
}

#[test]
fn project_link_is_unavailable_and_cannot_be_enabled() {
    let mut s = session();
    let added = s.execute("renderQueue.add", json!({"format": "h264"})).unwrap();
    let err = s.execute("renderQueue.setOutputModule", json!({"item": added["item"], "includeProjectLink": true, "bitrate": 1234})).unwrap_err();
    assert!(err.to_string().contains("includeProjectLink"));
    let current = s.execute("renderQueue.list", json!({})).unwrap();
    assert_eq!(current["items"][0]["output"], added["output"]);
    assert_eq!(added["output"]["include_project_link"], false);
    let mut legacy = added["output"].clone();
    legacy["include_project_link"] = json!(true);
    let restored: effectcraft_project::render_queue::OutputModule = serde_json::from_value(legacy).unwrap();
    assert!(!restored.include_project_link);
}

#[test]
fn webm_opus_rate_follows_the_resolved_format() {
    let mut s = session();
    for params in [json!({"format": "webm", "sampleRate": 44100}), json!({"output": "movie.webm", "sampleRate": 96000})] {
        let err = s.execute("renderQueue.add", params).unwrap_err();
        assert!(err.to_string().contains("48000"), "{err}");
    }
    assert!(s.project.render_queue.is_empty());
    let a = s.execute("renderQueue.add", json!({"format": "wav", "sampleRate": 44100})).unwrap();
    assert_eq!(a["output"]["audio_sample_rate"], 44100);
    let b = s.execute("renderQueue.setOutput", json!({"item": a["item"], "path": "movie.webm"})).unwrap();
    assert_eq!(b["output"]["audio_sample_rate"], 48000);
    let log = s.project.render_queue[0].output.describe();
    assert!(log.iter().any(|(_, line)| line.contains("48000 Hz") && line.contains("Opus")), "{log:?}");
    let back = s.execute("renderQueue.setOutput", json!({"item": a["item"], "path": "sound.wav"})).unwrap();
    assert_eq!(back["output"]["audio_sample_rate"], a["output"]["audio_sample_rate"]);
    let c = s.execute("renderQueue.add", json!({"format": "webm", "webmCodec": "av1", "sampleRate": 48000})).unwrap();
    assert_eq!(c["output"]["audio_sample_rate"], b["output"]["audio_sample_rate"]);
}

#[test]
fn audio_bitrate_is_an_opus_and_mp3_option_only() {
    let mut s = session();
    for format in ["h264", "hevc", "av1"] {
        let err = s.execute("renderQueue.add", json!({"format": format, "audioBitrate": 96})).unwrap_err();
        assert!(err.to_string().contains("AAC"), "{err}");
    }
    assert!(s.project.render_queue.is_empty());
    let a = s.execute("renderQueue.add", json!({"output": "movie.webm", "audioBitrate": 96})).unwrap();
    assert_eq!(a["output"]["opus_bitrate_kbps"], 96);
    let err = s.execute("renderQueue.setOutputModule", json!({"item": a["item"], "format": "wav", "audioBitrate": 128})).unwrap_err();
    assert!(err.to_string().contains("audioBitrate"));
    assert_eq!(s.project.render_queue[0].output.format, OutputFormat::WebM);
    let mono = s.execute("renderQueue.add", json!({"format": "h264", "audioChannels": "mono"})).unwrap();
    let stereo = s.execute("renderQueue.add", json!({"format": "hevc", "audioChannels": "stereo"})).unwrap();
    let target = mono["output"]["aac_target_kbps"].as_u64().unwrap();
    assert_eq!(stereo["output"]["aac_target_kbps"], target * 2);
    let log = s.project.render_queue[1].output.describe();
    assert!(log.iter().any(|(_, line)| line.contains(&format!("AAC target {target} kbps"))), "{log:?}");
}

#[test]
fn mp3_takes_only_the_bitrates_and_sample_rates_it_can_store() {
    let mut s = session();
    // The file name alone picks MP3.
    let a = s.execute("renderQueue.add", json!({"output": "song.mp3", "audioBitrate": 128, "sampleRate": 44100})).unwrap();
    let om = s.project.render_queue[0].output.clone();
    assert_eq!((om.format, om.written_mp3_kbps(), om.written_sample_rate()), (OutputFormat::Mp3, 128, 44_100));
    for refused in [json!({"item": a["item"], "audioBitrate": 100}), json!({"item": a["item"], "sampleRate": 96000})] {
        let err = s.execute("renderQueue.setOutputModule", refused).unwrap_err();
        assert!(err.to_string().contains("MP3 requires"), "{err}");
        assert_eq!(s.project.render_queue[0].output, om);
    }
    // A rate kept from WAV is not one MP3 has: the reply names the rate that is written.
    s.execute("renderQueue.setOutputModule", json!({"item": a["item"], "format": "wav", "sampleRate": 96000})).unwrap();
    let back = s.execute("renderQueue.setOutputModule", json!({"item": a["item"], "format": "mp3"})).unwrap();
    assert_eq!(back["output"]["audio_sample_rate"], 48_000);
}

#[test]
fn audio_options_skip_the_items_whose_format_cannot_use_them() {
    let mut s = session();
    let h = s.execute("renderQueue.add", json!({"format": "h264"})).unwrap()["item"].clone();
    let w = s.execute("renderQueue.add", json!({"format": "webm"})).unwrap()["item"].clone();
    let before = s.project.render_queue.clone();
    let (hi, wi) = (0, 1);
    s.execute("renderQueue.setOutputModule", json!({"items": [h, w], "sampleRate": 44100})).unwrap();
    assert_eq!(s.project.render_queue[hi].output.audio_sample_rate, 44100);
    assert_eq!(s.project.render_queue[wi].output.audio_sample_rate, before[wi].output.audio_sample_rate);

    s.execute("renderQueue.setOutputModule", json!({"items": [h, w], "audioBitrate": 33})).unwrap();
    assert_eq!(s.project.render_queue[wi].output.opus_bitrate_kbps, 33);
    assert_eq!(s.project.render_queue[hi].output.opus_bitrate_kbps, before[hi].output.opus_bitrate_kbps);

    let other = if before[wi].output.opus_application == OpusApplication::Voip { "audio" } else { "voice" };
    s.execute("renderQueue.setOutputModule", json!({"items": [h, w], "opusApplication": other})).unwrap();
    assert_ne!(s.project.render_queue[wi].output.opus_application, before[wi].output.opus_application);
    assert_eq!(s.project.render_queue[hi].output.opus_application, before[hi].output.opus_application);

    // A bitrate one format takes and another cannot store.
    let m = s.execute("renderQueue.add", json!({"format": "mp3", "audioBitrate": 128})).unwrap()["item"].clone();
    s.execute("renderQueue.setOutputModule", json!({"items": [m, w], "audioBitrate": 24})).unwrap();
    assert_eq!((s.project.render_queue[2].output.written_mp3_kbps(), s.project.render_queue[wi].output.opus_bitrate_kbps), (128, 24));

    // An option no selected item can use still fails with the single-item error, changing nothing.
    let h2 = s.execute("renderQueue.add", json!({"format": "h264"})).unwrap()["item"].clone();
    let snapshot = s.project.render_queue.clone();
    let err = s.execute("renderQueue.setOutputModule", json!({"items": [h, h2], "audioBitrate": 33})).unwrap_err();
    assert!(err.to_string().contains("AAC"), "{err}");
    let err = s.execute("renderQueue.setOutputModule", json!({"items": [h, h2], "opusApplication": "voice"})).unwrap_err();
    assert!(err.to_string().contains("opusApplication"), "{err}");
    assert_eq!(s.project.render_queue, snapshot);
}

#[test]
fn output_depth_follows_each_writer_even_when_the_render_is_deep() {
    use effectcraft_project::render_queue::{AudioFormat, OutputModule, RenderQueueItem};
    let mut s = session();
    s.execute("file.projectSettings", json!({"bitDepth":32})).unwrap();
    s.execute("prefs.set", json!({"values": {"export.appendBitsToName": true}})).unwrap();
    let mut item = RenderQueueItem::new(1, s.active_comp_id().unwrap());
    let module = |format, codec, audio| {
        let mut om = OutputModule::for_format(format);
        om.codec.profile = CodecProfile::Main10;
        om.webm_codec = codec;
        om.audio_format = audio;
        om
    };
    use AudioFormat::{F32, S24};
    use OutputFormat::*;
    use WebmVideoCodec::{Av1 as WebAv1, Vp9};
    item.output = module(PngSequence, Vp9, S24);
    item.extra_outputs = vec![
        module(TiffSequence, Vp9, S24),
        module(Hevc, Vp9, S24),
        module(Av1, Vp9, S24),
        module(WebM, Vp9, S24),
        module(WebM, WebAv1, S24),
        module(Wav, Vp9, S24),
        module(Aiff, Vp9, F32),
    ];
    let paths = s.outputs_of(&item, None).unwrap();
    let depths = [8, 8, 10, 10, 8, 10, 24, 32];
    assert_eq!(paths.len(), depths.len());
    for (PlannedOutput { item: om, path, .. }, bits) in paths.iter().zip(depths) {
        assert!(path.contains(&format!("_{bits}bpc")), "{:?} {path}", om.output.format);
    }
}

#[test]
fn format_depths_and_selected_depth_distinguish_main10_from_vp9() {
    let mut s = session();
    let formats = s.execute("renderQueue.formats", json!({})).unwrap();
    let depths = |id| formats["formats"].as_array().unwrap().iter().find(|f| f["id"] == id).unwrap()["bitDepths"].clone();
    assert_eq!(depths("Hevc"), json!([8, 10]));
    assert_eq!(formats["webmBitDepths"]["vp9"], json!([8]));
    assert_eq!(formats["webmBitDepths"]["av1"], depths("Av1"));
    assert_eq!(depths("TargaSequence"), json!([8]));
    assert_eq!(depths("Wav"), json!([16, 24, 32]));
    let a = s.execute("renderQueue.add", json!({"format":"webm","webmCodec":"av1","profile":"main10"})).unwrap();
    assert_eq!(a["outputBits"], 10);
    let b = s.execute("renderQueue.setOutputModule", json!({"item": a["item"],"webmCodec":"vp9"})).unwrap();
    assert_eq!(b["outputBits"], 8);
}

#[test]
fn sixteen_bit_sequences_are_opt_in_and_independent_of_render_depth() {
    let mut s = session();
    let a = s.execute("renderQueue.add", json!({"format":"png","colorDepth":"32"})).unwrap();
    assert_eq!((&a["renderBits"], &a["outputBits"]), (&json!(32), &json!(8)));
    let b = s.execute("renderQueue.setOutputModule", json!({"item":a["item"],"stillBitDepth":16})).unwrap();
    assert_eq!(b["outputBits"], 16);
    let c = s.execute("render.addOutputModule", json!({"item":a["item"],"format":"tiff","stillBitDepth":16})).unwrap();
    assert_eq!(c["extraOutputs"][0]["outputBits"], 16);
    for (format, depth) in [("png", 32), ("jpeg", 16), ("tga", 16)] {
        assert!(s.execute("renderQueue.setOutputModule", json!({"item":a["item"],"format":format,"stillBitDepth":depth})).is_err());
    }
}

#[test]
fn queue_reports_the_depth_tagged_destinations_the_writer_uses() {
    let mut s = session();
    s.execute("prefs.set", json!({"values": {"export.appendBitsToName": true}})).unwrap();
    let a = s.execute("renderQueue.add", json!({"format":"hevc","profile":"main10","log":"plusSettings"})).unwrap();
    s.execute("render.addOutputModule", json!({"item":a["item"],"format":"tiff","stillBitDepth":16})).unwrap();
    let list = s.execute("renderQueue.list", json!({})).unwrap();
    let item = &list["items"][0];
    let paths = s.outputs_of(&s.project.render_queue[0], None).unwrap();
    assert_eq!(item["outputPath"], paths[0].path);
    assert_eq!(item["extraOutputs"][0]["outputPath"], paths[1].path);
    assert_eq!(item["logPath"], effectcraft_project::render_queue::log_path(&paths[0].path));
}

#[test]
fn queued_frames_and_proxies_report_the_tag_without_changing_the_template() {
    let mut s = session();
    s.execute("prefs.set", json!({"values": {"export.appendBitsToName": true}})).unwrap();
    for (command, params) in [("comp.saveFrameAs", json!({"queue":true})), ("file.createProxy", json!({"kind":"movie"}))] {
        let result = s.execute(command, params).unwrap();
        let item = s.project.render_queue.last().unwrap();
        let destination = &s.outputs_of(item, None).unwrap()[0].path;
        assert_eq!(result["output"], *destination, "{command}");
        assert_ne!(s.resolve_output(item).as_ref(), Some(destination), "{command}");
    }
}
