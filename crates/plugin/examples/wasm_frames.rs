//! Measure a registered effect on the same inputs across builds. See docs/plugins.md.
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::time::{Duration, Instant};

use effectcraft_effects::plugin::{PluginHost, flatten_params, plugin};
use effectcraft_plugin::{PluginFrame, PluginImage, PluginParams, load_wasm};

const COUNT: usize = 5;

// Missing neighbours at the boundaries exercise both zero filling and reuse of an
// instance that held a real neighbour on the preceding call.
struct Sequence {
    index: usize,
    frames: Vec<PluginImage>,
}

impl PluginHost for Sequence {
    fn time(&self) -> f64 {
        self.index as f64 / self.frame_rate()
    }

    fn frame_rate(&self) -> f64 {
        30.0
    }

    fn input_at(&self, time: f64) -> Option<PluginImage> {
        let index = (time * self.frame_rate()).round();
        (index >= 0.0).then(|| self.frames.get(index as usize).cloned()).flatten()
    }

    fn layer_input(&self, _: &str, _: f64) -> Option<PluginImage> {
        None
    }

    fn params_at(&self, _: f64) -> Option<(Vec<f64>, Vec<String>)> {
        None
    }
}

fn input(width: u32, height: u32, index: usize) -> PluginImage {
    let mut pixels = Vec::with_capacity(width as usize * height as usize);
    for y in 0..height {
        for x in 0..width {
            let t = index as u32;
            let alpha = ((x + 3 * y + t) % 5) as f32 / 4.0;
            let red = ((x + t * 17) % 256) as f32 / 255.0;
            let green = ((y + t * 11) % 256) as f32 / 255.0;
            pixels.push([red * alpha, green * alpha, (1.0 - red) * alpha, alpha]);
        }
    }
    PluginImage { width, height, pixels, origin: [0.0; 2], scale: 1.0 }
}

enum Reference {
    Record(BufWriter<File>),
    Check(BufReader<File>),
}

impl Reference {
    fn frame(&mut self, index: usize, frame: &PluginFrame<'_>) -> Result<(), String> {
        let mut bytes = [0u8; 16];
        for (i, pixel) in frame.pixels.iter().enumerate() {
            if !pixel.iter().all(|v| v.is_finite()) {
                return Err(format!("non-finite result in frame {index}, pixel {i}"));
            }
            let actual = pixel.map(f32::to_le_bytes);
            match self {
                Self::Record(out) => out.write_all(actual.as_flattened()).map_err(|e| e.to_string())?,
                Self::Check(source) => {
                    source.read_exact(&mut bytes).map_err(|e| format!("frame {index}, pixel {i}: {e}"))?;
                    if bytes != actual.as_flattened() {
                        let width = frame.width as usize;
                        return Err(format!("different RGBA bits in frame {index} at ({}, {})", i % width, i / width));
                    }
                }
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<(), String> {
        match self {
            Self::Record(mut out) => out.flush().map_err(|e| e.to_string()),
            Self::Check(mut source) => match source.read(&mut [0u8]).map_err(|e| e.to_string())? {
                0 => Ok(()),
                _ => Err("reference has trailing bytes".into()),
            },
        }
    }
}

fn main() -> Result<(), String> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let [mode, path, reference] = args.as_slice() else {
        return Err("usage: wasm_frames record|check MODULE REFERENCE".into());
    };
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let start = Instant::now();
    let spec = load_wasm(&bytes, "benchmark")?;
    let effect = plugin(spec.id).ok_or("plug-in did not register")?;
    let load = start.elapsed();
    let mut output = match mode.to_str() {
        Some("record") => Reference::Record(BufWriter::new(File::create_new(reference).map_err(|e| e.to_string())?)),
        Some("check") => Reference::Check(BufReader::new(File::open(reference).map_err(|e| e.to_string())?)),
        _ => return Err("expected record or check".into()),
    };
    // Odd dimensions catch row ends without making a large reference file.
    let (width, height) = (641, 359);
    let layer_size = [f64::from(width), f64::from(height)];
    let mut seq = Sequence { index: 0, frames: (0..COUNT).map(|i| input(width, height, i)).collect() };
    let manifest = effect.manifest();
    let flat = flatten_params(manifest, &Default::default(), [0.0; 2], 1.0, layer_size);
    let params = PluginParams { manifest, flat: &flat, texts: &[] };
    let mut timings = [Duration::ZERO; COUNT];
    let mut changed = false;
    for (index, elapsed) in timings.iter_mut().enumerate() {
        seq.index = index;
        let src = &seq.frames[index].pixels;
        let mut pixels = src.clone();
        let mut frame = PluginFrame { width, height, pixels: &mut pixels, scale: 1.0, origin: [0.0; 2], layer_size };
        let start = Instant::now();
        effect.render_v2(&mut frame, &params, seq.time(), &seq)?;
        *elapsed = start.elapsed();
        changed |= frame.pixels != src.as_slice();
        output.frame(index, &frame)?;
    }
    output.finish()?;
    let warm = timings[1..].iter().sum::<Duration>() / (COUNT as u32 - 1);
    println!("{}  load {load:?}  first {:?}  warm mean {warm:?}", spec.id, timings[0]);
    if !changed {
        eprintln!("No pixels changed at default parameters. This may only measure passing frames through the host.");
    }
    Ok(())
}
