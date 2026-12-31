//! 32 bit float PCM keeps sound that is over full scale.

use effectcraft_color::Label;
use effectcraft_export::render_queue::{AudioFormat, OutputFormat, OutputModule, RenderSettings};
use effectcraft_export::{Job, JobOptions, export};
use effectcraft_project::{Comp, ItemKind, LayerSource, Project, Value, build};
use effectcraft_time::{FrameRate, Tick};

use crate::support::write_tone;

#[test]
fn float_sound_files_keep_what_is_over_full_scale() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("tone.wav");
    write_tone(&wav, 1.0);
    // A tone at half of full scale, raised by 9.52 dB: its peaks are at one and a half.
    let mut p = Project::default();
    let mut comp = Comp::new(32, 32, FrameRate::new(10, 1), Tick::from_seconds_f64(1.0));
    let footage = effectcraft_media::probe(&wav).unwrap();
    let item = p.add_item("tone.wav", Label::SeaFoam, None, ItemKind::Footage(footage));
    let mut layer = build::layer(&mut p, &comp, "tone", LayerSource::Footage { item }, (0, 0), None);
    layer.props.sub_mut("audio").and_then(|g| g.get_mut("levels")).unwrap().value = Value::Vec2([9.52, 9.52]);
    comp.layers.push(layer);
    let cid = p.add_item("Comp", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let media = effectcraft_media::MediaPool::default();
    // (the file, the chunk that holds the samples and how far in they start, big endian)
    for (format, name, chunk, skip, big) in [(OutputFormat::Wav, "f.wav", b"data", 8, false), (OutputFormat::Aiff, "f.aif", b"SSND", 16, true)] {
        let path = dir.path().join(name);
        let mut output = OutputModule::for_format(format);
        output.audio_format = AudioFormat::F32;
        let settings = RenderSettings::default();
        let job = Job {
            project: &p,
            footage: &media,
            expr: None,
            accel: None,
            comp: cid,
            settings: &settings,
            output: &output,
            path: path.to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options: JobOptions::default(),
        };
        export(&job, &mut |_| true).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let at = bytes.windows(4).position(|w| w == chunk).unwrap() + skip;
        let samples = bytes[at..].as_chunks::<4>().0.iter().map(|b| if big { f32::from_be_bytes(*b) } else { f32::from_le_bytes(*b) });
        let peak = samples.fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak > 1.4, "{name}: {peak}");
    }
}
