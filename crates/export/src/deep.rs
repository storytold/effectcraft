//! Pack premultiplied renders directly into 16-bit stills or limited-range BT.709 video planes.
//! No intermediate integer RGB or dither. The codec's sample grid determines the average.

use effectcraft_project::render_queue::{AlphaMode, Channels};
use effectcraft_raster::Image;
use rayon::prelude::*;

pub(crate) struct Source<'a> {
    pub img: &'a Image,
    pub channels: Channels,
    pub mode: AlphaMode,
    pub bg: [f32; 3],
}

/// Clamp to 0..=1, mapping NaN to 0 (`f32::clamp` passes NaN through) so a NaN render
/// sample is black or transparent, as on the 8-bit path.
#[inline]
fn unit(v: f32) -> f32 {
    if v > 0.0 { v.min(1.0) } else { 0.0 }
}

impl Source<'_> {
    /// Codec padding is black even over a coloured background, as in `fit`.
    #[inline]
    fn pixel(&self, x: usize, y: usize) -> [f32; 4] {
        let w = self.img.width as usize;
        if x >= w || y >= self.img.height as usize {
            return [0.0; 4];
        }
        let p = self.img.data[y * w + x];
        let a = unit(p[3]);
        let rgb = match self.channels {
            Channels::Alpha => [a; 3],
            Channels::Rgb => [0, 1, 2].map(|i| p[i] + self.bg[i] * (1.0 - a)),
            Channels::Rgba => match self.mode {
                AlphaMode::Straight if a > 0.0 => [0, 1, 2].map(|i| p[i] / p[3]),
                AlphaMode::Straight => [0.0; 3],
                // `clamp` keeps a NaN colour for `unit` to zero; `min` would turn it into `a`.
                AlphaMode::Premultiplied => [0, 1, 2].map(|i| p[i].clamp(0.0, a)),
            },
        };
        let [r, g, b] = rgb.map(unit);
        [r, g, b, a]
    }

    /// The image encoders expect native-endian sample bytes. Write only the requested
    /// channels so even RGB needs no extra copy to strip alpha.
    pub fn still(&self, w: u32, h: u32) -> (Vec<u8>, image::ExtendedColorType) {
        use image::ExtendedColorType;
        let (components, ty) = match self.channels {
            Channels::Alpha => (1, ExtendedColorType::L16),
            Channels::Rgb => (3, ExtendedColorType::Rgb16),
            Channels::Rgba => (4, ExtendedColorType::Rgba16),
        };
        let stride = w as usize * components * 2;
        let mut bytes = vec![0; stride * h as usize];
        bytes.par_chunks_mut(stride).enumerate().for_each(|(y, row)| {
            for (x, dest) in row.chunks_exact_mut(components * 2).enumerate() {
                for (sample, value) in dest.as_chunks_mut::<2>().0.iter_mut().zip(self.pixel(x, y)) {
                    *sample = ((value * 65535.0).round() as u16).to_ne_bytes();
                }
            }
        });
        (bytes, ty)
    }

    #[inline]
    fn yuv(&self, x: usize, row: usize) -> (f32, f32, f32) {
        let [r, g, b, _] = self.pixel(x, row);
        let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        (64.0 + 876.0 * l, (b - l) / 1.8556, (r - l) / 1.5748)
    }

    /// Use 12 bits for ProRes 4:4:4 and 10 for 4:2:2 and 4:2:0.
    /// One chroma cell covers DX × DY pixels. At odd edges only actual samples count.
    pub fn pack<const DX: usize, const DY: usize>(&self, w: usize, y: &mut [u16], u: &mut [u16], v: &mut [u16]) {
        let cw = w.div_ceil(DX);
        y.par_chunks_mut(w * DY).zip(u.par_chunks_mut(cw)).zip(v.par_chunks_mut(cw)).enumerate().for_each(|(cy, ((ys, us), vs))| {
            if DX == 1 && DY == 1 {
                for (x, ((y, u), v)) in ys.iter_mut().zip(us).zip(vs).enumerate() {
                    let (l, cb, cr) = self.yuv(x, cy);
                    *y = sample(l, 4.0);
                    *u = sample(512.0 + 896.0 * cb, 4.0);
                    *v = sample(512.0 + 896.0 * cr, 4.0);
                }
                return;
            }
            let rows = ys.len() / w;
            for cx in 0..cw {
                let mut cb = 0.0;
                let mut cr = 0.0;
                let cols = DX.min(w - cx * DX);
                for dy in 0..rows {
                    for dx in 0..cols {
                        let x = cx * DX + dx;
                        let (l, u, v) = self.yuv(x, cy * DY + dy);
                        ys[dy * w + x] = sample(l, 1.0);
                        cb += u;
                        cr += v;
                    }
                }
                let count = (cols * rows) as f32;
                us[cx] = sample(512.0 + 896.0 * cb / count, 1.0);
                vs[cx] = sample(512.0 + 896.0 * cr / count, 1.0);
            }
        });
    }
}

// Scale the nominal 10-bit codes (64..=960) before rounding. In this range adding
// half before truncation agrees with round(), even either side of a tie.
#[inline]
fn sample(code: f32, scale: f32) -> u16 {
    (code * scale + 0.5).clamp(4.0 * scale, 1020.0 * scale - 1.0) as u16
}

impl Source<'_> {
    pub fn prores(&self, w: u32, h: u32, chroma: craft_video::prores::ChromaFormat) -> craft_video::prores::Result<craft_video::prores::Frame> {
        use craft_video::prores::{ChromaFormat, Frame};
        let bits = if chroma == ChromaFormat::Yuv444 { 12 } else { 10 };
        let mut frame = Frame::new(w, h, chroma, bits, self.channels == Channels::Rgba)?;
        let w = w as usize;
        let (y, u, v) = (&mut frame.y, &mut frame.cb, &mut frame.cr);
        match chroma {
            ChromaFormat::Yuv444 => self.pack::<1, 1>(w, y, u, v),
            ChromaFormat::Yuv422 => self.pack::<2, 1>(w, y, u, v),
        }
        if let Some(alpha) = frame.alpha.as_mut() {
            let max = ((1u16 << bits) - 1) as f32;
            alpha.par_chunks_mut(w).enumerate().for_each(|(row, dst)| {
                for (x, a) in dst.iter_mut().enumerate() {
                    *a = (self.pixel(x, row)[3] * max).round() as u16;
                }
            });
        }
        Ok(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_video::prores::ChromaFormat;

    #[test]
    fn deep_colour_and_alpha_are_quantized_only_at_the_output() {
        let mut img = Image::new(3, 1);
        img.data[0] = [0.5002, 0.5002, 0.5002, 0.5002];
        img.data[1] = [0.5036, 0.5036, 0.5036, 0.5036];
        let mut source = Source { img: &img, channels: Channels::Rgba, mode: AlphaMode::Straight, bg: [1.0, 0.0, 0.0] };
        let straight = source.prores(3, 1, ChromaFormat::Yuv444).unwrap();
        let alpha = straight.alpha.unwrap();
        assert!(alpha[0] < alpha[1]);
        assert_eq!(straight.y, [940 * 4, 940 * 4, 64 * 4]);
        source.mode = AlphaMode::Premultiplied;
        let premul = source.prores(3, 1, ChromaFormat::Yuv444).unwrap();
        assert!(premul.y[0] < premul.y[1] && premul.y[1] < straight.y[1]);
        source.channels = Channels::Rgb;
        let rgb = source.prores(3, 1, ChromaFormat::Yuv422).unwrap();
        assert!(rgb.cr[1] > rgb.cr[0], "the unpaired transparent pixel should be red over the background");
        assert!(rgb.alpha.is_none());
    }

    #[test]
    fn prores_4444_keeps_steps_smaller_than_a_ten_bit_code() {
        let mut img = Image::new(2, 1);
        // Both colours and both coverages fall in one 10-bit bin.
        for (p, v) in img.data.iter_mut().zip([0.5001, 0.5005]) {
            *p = [v * v, v * v, v * v, v];
        }
        let source = Source { img: &img, channels: Channels::Rgba, mode: AlphaMode::Straight, bg: [0.0; 3] };
        let frame = source.prores(2, 1, ChromaFormat::Yuv444).unwrap();
        assert!(frame.y[0] < frame.y[1], "{:?}", frame.y);
        let alpha = frame.alpha.unwrap();
        assert!(alpha[0] < alpha[1], "{alpha:?}");
    }

    #[test]
    fn nan_samples_pack_as_black_and_transparent() {
        let mut img = Image::new(1, 1);
        img.data[0] = [f32::NAN; 4];
        for (channels, bg) in [(Channels::Rgb, [f32::NAN; 3]), (Channels::Alpha, [0.0; 3]), (Channels::Rgba, [0.0; 3])] {
            let source = Source { img: &img, channels, mode: AlphaMode::Premultiplied, bg };
            assert_eq!(source.pixel(0, 0), [0.0; 4]);
            let (mut y, mut u, mut v) = ([0; 1], [0; 1], [0; 1]);
            source.pack::<1, 1>(1, &mut y, &mut u, &mut v);
            assert_eq!((y[0], u[0], v[0]), (64 * 4, 512 * 4, 512 * 4));
        }
    }

    #[test]
    fn nan_colour_under_opaque_alpha_packs_as_black() {
        let mut img = Image::new(1, 1);
        img.data[0] = [f32::NAN, f32::NAN, f32::NAN, 1.0];
        for (channels, mode) in [(Channels::Rgb, AlphaMode::Straight), (Channels::Rgba, AlphaMode::Straight), (Channels::Rgba, AlphaMode::Premultiplied)] {
            let source = Source { img: &img, channels, mode, bg: [0.0; 3] };
            assert_eq!(source.pixel(0, 0), [0.0, 0.0, 0.0, 1.0]);
        }
    }

    #[test]
    fn main10_averages_only_the_samples_in_each_edge_cell() {
        let mut img = Image::new(3, 3);
        img.data.fill([1.0, 0.0, 0.0, 1.0]);
        let source = Source { img: &img, channels: Channels::Rgb, mode: AlphaMode::Straight, bg: [0.0, 1.0, 0.0] };
        let (mut y, mut u, mut v) = ([0; 9], [0; 4], [0; 4]);
        source.pack::<2, 2>(3, &mut y, &mut u, &mut v);
        assert!(v.iter().all(|cr| *cr == 960));
        assert!(u.iter().all(|cb| *cb == u[0]));
        // A one-pixel side is padded with black for HEVC, even on green.
        let mut tiny = Image::new(1, 1);
        tiny.data[0] = img.data[0];
        let padded = Source { img: &tiny, ..source };
        padded.pack::<2, 2>(2, &mut y[..4], &mut u[..1], &mut v[..1]);
        assert_eq!(&y[1..4], &[64; 3]);
        assert_eq!(v[0], 512 + (960 - 512) / 4);
    }
}
