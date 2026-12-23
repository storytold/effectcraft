//! Fast Box Blur where the intermediate passes would spread past the padding budget.

use effectcraft_raster::Image;
use rayon::prelude::*;

use crate::generate3::fft;
use crate::util::Plane;

/// The weight at distance `d` after `n` passes. Equivalently, the coefficient of
/// x^(nr-d) in ((1 - x^w) / (1 - x))^n, divided by w^n, where w = 2r + 1.
/// Expand the numerator by the binomial theorem and the denominator by stars and
/// bars. Use the nearer tail by symmetry and normalise each factor as we go.
/// This costs at most 50 × 25 terms per weight, independent of the radius.
fn weight(r: usize, n: usize, d: usize) -> f64 {
    let Some(mut m) = (n * r).checked_sub(d) else { return 0.0 };
    let width = 2 * r + 1;
    let w = width as f64;
    let mut choose = 1.0;
    let mut sum = 0.0;
    for j in 0..=m / width {
        // (-1)^j C(n,j) C(m+n-1,n-1) / w^n
        let mut term = choose / w;
        for k in 1..n {
            term *= (m + k) as f64 / (k as f64 * w);
        }
        sum += term;
        choose *= -((n - j) as f64) / (j + 1) as f64;
        m = m.saturating_sub(width);
    }
    sum
}

/// Only distances shorter than the output line can contribute. Embed that much
/// of the combined kernel symmetrically in a zero-padded FFT, so no part wraps
/// back into the line. Storage depends on the image, never on the blur radius.
fn spectrum(len: usize, r: usize, n: usize) -> Vec<f64> {
    let size = (2 * len).next_power_of_two();
    let mut kernel = vec![0.0; size];
    for d in 0..len {
        let v = weight(r, n, d) / size as f64;
        kernel[d] = v;
        if d > 0 {
            kernel[size - d] = v;
        }
    }
    fft(&mut kernel, &mut vec![0.0; size]);
    kernel
}

fn convolve(src: &[f32], dst: &mut [f32], kernel: &[f64]) {
    if src.iter().all(|&v| v == 0.0) {
        return;
    }
    let mut re = vec![0.0; kernel.len()];
    let mut im = vec![0.0; kernel.len()];
    for (x, &v) in re.iter_mut().zip(src) {
        *x = f64::from(v);
    }
    fft(&mut re, &mut im);
    // A symmetric kernel has a real spectrum. Conjugate the product to use
    // the forward transform for the inverse (1/size is in the kernel).
    for ((a, b), &k) in re.iter_mut().zip(&mut im).zip(kernel) {
        *a *= k;
        *b *= -k;
    }
    fft(&mut re, &mut im);
    for (v, x) in dst.iter_mut().zip(re) {
        *v = x as f32;
    }
}

pub(super) fn unbounded(img: &Image, rx: usize, ry: usize, n: usize) -> Image {
    if img.is_empty() {
        return img.clone();
    }
    let x = (rx > 0).then(|| spectrum(img.width as usize, rx, n));
    let y = (ry > 0).then(|| spectrum(img.height as usize, ry, n));
    let mut out = Image::new(img.width, img.height);
    for c in 0..4 {
        let mut p = Plane::from_image(img, |v| v[c]);
        if let Some(k) = &x {
            p = p.map_rows(|src, dst| convolve(src, dst, k));
        }
        if let Some(k) = &y {
            p = p.transpose().map_rows(|src, dst| convolve(src, dst, k)).transpose();
        }
        out.data.par_iter_mut().zip(p.data).for_each(|(px, v)| px[c] = v);
    }
    out
}
