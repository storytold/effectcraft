//! Turning what the viewer shows into what the NDI helper sends.

/// 8-bit RGBA, non-premultiplied, `width × height` pixels, from a picture of `src_size` whose
/// pixel `i` (row-major, row 0 on top) is `src(i)` as premultiplied RGBA. A picture of another
/// size than `size` is stretched to it (nearest pixel), so the stream keeps the composition's
/// size however low the viewer's Resolution is.
pub fn straight_rgba(src: impl Fn(usize) -> [u8; 4], src_size: [usize; 2], size: [usize; 2]) -> Vec<u8> {
    let [sw, sh] = src_size;
    let [dw, dh] = size;
    let mut out = Vec::with_capacity(dw.saturating_mul(dh).saturating_mul(4));
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        out.resize(dw.saturating_mul(dh).saturating_mul(4), 0);
        return out;
    }
    for y in 0..dh {
        let sy = (y * sh / dh).min(sh - 1);
        for x in 0..dw {
            let sx = (x * sw / dw).min(sw - 1);
            let [r, g, b, a] = src(sy * sw + sx);
            out.extend_from_slice(&unpremultiply([r, g, b, a]));
        }
    }
    out
}

fn unpremultiply([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    match a {
        255 => [r, g, b, a],
        0 => [0, 0, 0, 0],
        _ => {
            let up = |c: u8| ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
            [up(r), up(g), up(b), a]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_half_transparent_pixel_is_sent_with_its_colour_restored() {
        // Premultiplied 50 % white is (128, 128, 128, 128); a receiver wants (255, 255, 255, 128).
        let out = straight_rgba(|_| [128, 128, 128, 128], [1, 1], [1, 1]);
        assert!(out[0] >= 254 && out[0] == out[1] && out[1] == out[2], "{out:?}");
        assert_eq!(out[3], 128);
    }

    #[test]
    fn a_smaller_picture_is_stretched_to_the_composition_size_keeping_each_corner() {
        let px = [[1, 0, 0, 255], [2, 0, 0, 255], [3, 0, 0, 255], [4, 0, 0, 255]];
        let out = straight_rgba(|i| px[i], [2, 2], [4, 4]);
        assert_eq!(out.len(), 4 * 4 * 4);
        let at = |x: usize, y: usize| out[(y * 4 + x) * 4];
        assert_eq!((at(0, 0), at(3, 0), at(0, 3), at(3, 3)), (1, 2, 3, 4));
    }

    #[test]
    fn fully_transparent_pixels_stay_transparent() {
        assert_eq!(straight_rgba(|_| [9, 9, 9, 0], [1, 1], [1, 1]), [0, 0, 0, 0]);
    }
}
