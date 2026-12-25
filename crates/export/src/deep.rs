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

impl Source<'_> {
    /// Codec padding is black even over a coloured background, as in `fit`.
    #[inline]
    fn pixel(&self, x: usize, y: usize) -> [f32; 4] {
        let w = self.img.width as usize;
        if x >= w || y >= self.img.height as usize {
            return [0.0; 4];
        }
        let p = self.img.data[y * w + x];
        let a = p[3].clamp(0.0, 1.0);
        let rgb = match self.channels {
            Channels::Alpha => [a; 3],
            Channels::Rgb => [0, 1, 2].map(|i| p[i] + self.bg[i] * (1.0 - a)),
            Channels::Rgba => match self.mode {
                AlphaMode::Straight if a > 0.0 => [0, 1, 2].map(|i| p[i] / p[3]),
                AlphaMode::Straight => [0.0; 3],
                AlphaMode::Premultiplied => [0, 1, 2].map(|i| p[i].min(a)),
            },
        };
        let [r, g, b] = rgb.map(|v| v.clamp(0.0, 1.0));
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
    fn yuv(&self, x: usize, row: usize) -> (u16, f32, f32) {
        let [r, g, b, _] = self.pixel(x, row);
        let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        (sample(64.0 + 876.0 * l), (b - l) / 1.8556, (r - l) / 1.5748)
    }

    /// One chroma cell covers DX × DY pixels. At odd edges only actual samples count.
    pub fn pack<const DX: usize, const DY: usize>(&self, w: usize, y: &mut [u16], u: &mut [u16], v: &mut [u16]) {
        let cw = w.div_ceil(DX);
        y.par_chunks_mut(w * DY).zip(u.par_chunks_mut(cw)).zip(v.par_chunks_mut(cw)).enumerate().for_each(|(cy, ((ys, us), vs))| {
            if DX == 1 && DY == 1 {
                for (x, ((y, u), v)) in ys.iter_mut().zip(us).zip(vs).enumerate() {
                    let (l, cb, cr) = self.yuv(x, cy);
                    *y = l;
                    *u = sample(512.0 + 896.0 * cb);
                    *v = sample(512.0 + 896.0 * cr);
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
                        ys[dy * w + x] = l;
                        cb += u;
                        cr += v;
                    }
                }
                let count = (cols * rows) as f32;
                us[cx] = sample(512.0 + 896.0 * cb / count);
                vs[cx] = sample(512.0 + 896.0 * cr / count);
            }
        });
    }
}

// Clipped RGB gives nominal video codes in 64..=960. In this range adding
// half before truncation agrees with round(), even either side of a tie.
#[inline]
fn sample(code: f32) -> u16 {
    (code + 0.5).clamp(4.0, 1019.0) as u16
}

impl Source<'_> {
    pub fn prores(&self, w: u32, h: u32, chroma: craft_video::prores::ChromaFormat) -> craft_video::prores::Result<craft_video::prores::Frame> {
        use craft_video::prores::{ChromaFormat, Frame};
        let mut frame = Frame::new(w, h, chroma, 10, self.channels == Channels::Rgba)?;
        let w = w as usize;
        let (y, u, v) = (&mut frame.y, &mut frame.cb, &mut frame.cr);
        match chroma {
            ChromaFormat::Yuv444 => self.pack::<1, 1>(w, y, u, v),
            ChromaFormat::Yuv422 => self.pack::<2, 1>(w, y, u, v),
        }
        if let Some(alpha) = frame.alpha.as_mut() {
            alpha.par_chunks_mut(w).enumerate().for_each(|(row, dst)| {
                for (x, a) in dst.iter_mut().enumerate() {
                    *a = (self.pixel(x, row)[3] * 1023.0).round() as u16;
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
        assert_eq!(straight.y, [940, 940, 64]);
        source.mode = AlphaMode::Premultiplied;
        let premul = source.prores(3, 1, ChromaFormat::Yuv444).unwrap();
        assert!(premul.y[0] < premul.y[1] && premul.y[1] < straight.y[1]);
        source.channels = Channels::Rgb;
        let rgb = source.prores(3, 1, ChromaFormat::Yuv422).unwrap();
        assert!(rgb.cr[1] > rgb.cr[0], "the unpaired transparent pixel should be red over the background");
        assert!(rgb.alpha.is_none());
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
