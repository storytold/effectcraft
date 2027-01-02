//! Each kernel against a plain CPU computation. They skip when there is no GPU, unless
//! `EFFECTCRAFT_REQUIRE_GPU=1` (set on CI), and on an adapter SAM 2 refuses (a software one).

use std::sync::{Mutex, PoisonError};

use super::*;

/// The one device the tests share (several devices at once upset the Vulkan loader), held for the whole
/// test so the tests take turns.
pub(crate) struct Shared(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>, Arc<Gpu>);

impl std::ops::Deref for Shared {
    type Target = Gpu;
    fn deref(&self) -> &Gpu {
        &self.1
    }
}

static TURN: Mutex<()> = Mutex::new(());

/// The shared device, or `None` (the test skips). With `EFFECTCRAFT_REQUIRE_GPU=1` a missing adapter or
/// device fails the test; an adapter SAM 2 refuses ([`refusal`]: CI's lavapipe is a software one) still skips,
/// since SAM 2 runs on the CPU there.
pub(crate) fn gpu() -> Option<Shared> {
    let guard = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    match Gpu::shared() {
        Ok(g) => Some(Shared(guard, g)),
        Err(e) if REFUSED.get().is_none() && std::env::var("EFFECTCRAFT_REQUIRE_GPU").is_ok_and(|v| v == "1") => {
            panic!("EFFECTCRAFT_REQUIRE_GPU=1 but there is no GPU: {e}")
        }
        Err(e) => {
            eprintln!("skipped: {e}");
            None
        }
    }
}

/// Deterministic pseudo-random values in -1..1.
pub(crate) fn noise(n: usize, seed: u32) -> Vec<f32> {
    let mut s = seed.wrapping_mul(2654435761).wrapping_add(1);
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            (s % 20001) as f32 / 10000.0 - 1.0
        })
        .collect()
}

pub(crate) fn assert_close(got: &[f32], want: &[f32], tol: f32, what: &str) {
    assert_eq!(got.len(), want.len(), "{what}: length");
    let mut worst = 0f32;
    for (i, (&a, &b)) in got.iter().zip(want).enumerate() {
        assert!(a.is_finite() && b.is_finite(), "{what}: non-finite result at {i} (got {a}, expected {b})");
        worst = worst.max((a - b).abs());
    }
    assert!(worst <= tol, "{what}: max abs error {worst} (tolerance {tol})");
}

#[test]
#[should_panic(expected = "non-finite result")]
fn numerical_comparison_rejects_nan() {
    assert_close(&[1.0, f32::NAN], &[1.0, 0.0], 0.01, "kernel output");
}

fn gelu(x: f32) -> f32 {
    use candle_core::{Device, Tensor};
    let t = Tensor::new(&[x], &Device::Cpu).and_then(|t| t.gelu_erf()).and_then(|t| t.to_vec1::<f32>());
    t.map(|v| v[0]).unwrap_or(f32::NAN)
}

/// `C[b][i][j] = sum_k A[b][i][k] * B[b][k][j]` by the definition, with the strides given.
#[allow(clippy::too_many_arguments)]
fn naive(a: &[f32], sa: Strides, b: &[f32], sb: Strides, m: usize, n: usize, k: usize, batch: usize) -> Vec<f32> {
    let mut c = vec![0f32; batch * m * n];
    for z in 0..batch {
        for i in 0..m {
            for j in 0..n {
                let mut acc = 0f32;
                for l in 0..k {
                    acc += a[sa.offset + z * sa.batch + i * sa.row + l * sa.col] * b[sb.offset + z * sb.batch + l * sb.row + j * sb.col];
                }
                c[z * m * n + i * n + j] = acc;
            }
        }
    }
    c
}

#[test]
fn matmul_matches_the_definition_for_awkward_sizes_and_strides() {
    let Some(g) = gpu() else { return };
    // (m, n, k, batch): not multiples of the 64 x 64 x 16 tile, and degenerate ones
    for (m, n, k, batch) in [(100, 50, 37, 1), (1, 1, 1, 1), (65, 129, 17, 2), (64, 64, 16, 1), (3, 200, 96, 3), (130, 7, 300, 1)] {
        let (av, bv) = (noise(batch * m * k, 1), noise(batch * k * n, 2));
        let (a, b) = (g.upload(&av), g.upload(&bv));
        let c = g.zeros(batch * m * n).unwrap();
        let (sa, sb) = (Strides { offset: 0, batch: m * k, row: k, col: 1 }, Strides { offset: 0, batch: k * n, row: n, col: 1 });
        let sc = Strides { offset: 0, batch: m * n, row: n, col: 1 };
        g.matmul(&Matmul { m, n, k, batch, a: (&a, sa), b: (&b, sb), bias: None, c: (&c, sc), residual: None, alpha: 1.0, act: Act::None }).unwrap();
        g.flush().unwrap();
        assert_close(&g.download(&c).unwrap(), &naive(&av, sa, &bv, sb, m, n, k, batch), 2e-4 * (k as f32).sqrt(), &format!("{m}x{n}x{k} x{batch}"));
    }
}

#[test]
fn matmul_rejects_nonunit_output_columns() {
    let Some(g) = gpu() else { return };
    let value = g.upload(&[1.0]);
    let c = g.zeros(8).unwrap();
    for col in [0, 2] {
        let broadcast = Strides { offset: 0, batch: 0, row: 0, col: 0 };
        let out = Strides { offset: 0, batch: 0, row: 4, col };
        let op = Matmul {
            m: 2,
            n: 2,
            k: 1,
            batch: 1,
            a: (&value, broadcast),
            b: (&value, broadcast),
            c: (&c, out),
            bias: None,
            residual: None,
            alpha: 1.0,
            act: Act::None,
        };
        assert!(matches!(g.matmul(&op), Err(Error::Input(_))), "output column stride {col}");
    }
}

#[test]
fn matmul_zero_inner_dimension_checks_output_and_writes_bias() {
    let Some(g) = gpu() else { return };
    let empty = g.upload(&[]);
    let tiny = g.zeros(1).unwrap();
    let bias = g.upload(&[3.0, 5.0]);
    let mut op = Matmul {
        m: 2,
        n: 2,
        k: 0,
        batch: 1,
        a: (&empty, Strides::row_major(0)),
        b: (&empty, Strides::row_major(2)),
        c: (&tiny, Strides::row_major(2)),
        bias: Some(&bias),
        residual: None,
        alpha: 1.0,
        act: Act::None,
    };
    assert!(matches!(g.matmul(&op), Err(Error::Input(_))), "C is written even when K is zero");
    let c = g.zeros(4).unwrap();
    op.c = (&c, Strides::row_major(2));
    g.matmul(&op).unwrap();
    g.flush().unwrap();
    assert_eq!(g.download(&c).unwrap(), [3.0, 5.0, 3.0, 5.0]);
}

#[test]
fn matmul_rejects_overflowing_operand_offsets() {
    let Some(g) = gpu() else { return };
    let value = g.upload(&[1.0]);
    let c = g.zeros(4).unwrap();
    let broadcast = Strides { offset: 0, batch: 0, row: 0, col: 0 };
    let out = Strides { offset: usize::MAX, batch: 0, row: 1, col: 1 };
    let op = Matmul {
        m: 2,
        n: 1,
        k: 1,
        batch: 1,
        a: (&value, broadcast),
        b: (&value, broadcast),
        c: (&c, out),
        bias: None,
        residual: None,
        alpha: 1.0,
        act: Act::None,
    };
    assert!(matches!(g.matmul(&op), Err(Error::Input(_))));
}

#[test]
fn matmul_with_transposed_operands_bias_activation_and_residual() {
    let Some(g) = gpu() else { return };
    let (m, n, k) = (70, 90, 41);
    let (av, wv, bias, res) = (noise(m * k, 3), noise(n * k, 4), noise(n, 5), noise(m * n, 6));
    let (a, w, bi, r) = (g.upload(&av), g.upload(&wv), g.upload(&bias), g.upload(&res));
    let c = g.zeros(m * n).unwrap();
    // B is a weight stored [n, k] (a linear layer): B[k][j] = w[j * k + l]
    let sb = Strides { offset: 0, batch: 0, row: 1, col: k };
    let sa = Strides::row_major(k);
    g.matmul(&Matmul {
        m,
        n,
        k,
        batch: 1,
        a: (&a, sa),
        b: (&w, sb),
        bias: Some(&bi),
        c: (&c, Strides::row_major(n)),
        residual: Some(&r),
        alpha: 0.5,
        act: Act::Gelu,
    })
    .unwrap();
    g.flush().unwrap();
    let base = naive(&av, sa, &wv, sb, m, n, k, 1);
    let want: Vec<f32> = base.iter().enumerate().map(|(i, v)| gelu(v * 0.5 + bias[i % n]) + res[i]).collect();
    assert_close(&g.download(&c).unwrap(), &want, 1e-3, "linear + gelu + residual");
    // relu, and a transposed A (m contiguous)
    let at: Vec<f32> = (0..k * m).map(|i| av[(i % m) * k + i / m]).collect();
    let (a2, c2) = (g.upload(&at), g.zeros(m * n).unwrap());
    g.matmul(&Matmul {
        m,
        n,
        k,
        batch: 1,
        a: (&a2, Strides { offset: 0, batch: 0, row: 1, col: m }),
        b: (&w, sb),
        bias: None,
        c: (&c2, Strides::row_major(n)),
        residual: None,
        alpha: 1.0,
        act: Act::Relu,
    })
    .unwrap();
    g.flush().unwrap();
    let want: Vec<f32> = base.iter().map(|v| v.max(0.0)).collect();
    assert_close(&g.download(&c2).unwrap(), &want, 1e-3, "transposed A, relu");
}

#[test]
fn matmul_split_over_k_matches_the_definition() {
    // attention's `scores . v` against a full memory bank splits its k; so does this small product with a long k
    assert!(split_k(4096, 256, 28736, 1) > 1 && split_k(65536, 288, 96, 1) == 1);
    assert_eq!(split_k(usize::MAX, usize::MAX, 3001, 2), 1);
    let Some(g) = gpu() else { return };
    // k not a multiple of the 16-deep step nor of the split, two batches, B a weight stored [n, k], the epilogue, and
    // C inside a wider buffer (an offset and a row stride wider than n, as the encoder's per-head attention output)
    let (m, n, k, batch) = (70, 90, 3001, 2);
    let (c_off, c_row) = (3, n + 7);
    let splits = split_k(m, n, k, batch);
    assert!(splits > 1 && k % k.div_ceil(splits).next_multiple_of(16) != 0, "{splits} splits");
    let len = c_off + batch * m * c_row;
    let (av, wv, bias, res) = (noise(batch * m * k, 7), noise(batch * n * k, 8), noise(n, 9), noise(len, 10));
    let (a, bi, r) = (g.upload(&av), g.upload(&bias), g.upload(&res));
    let before = vec![7.0f32; len];
    let sa = Strides { offset: 0, batch: m * k, row: k, col: 1 };
    let sc = Strides { offset: c_off, batch: m * c_row, row: c_row, col: 1 };
    // Cover both load orders: B's contiguous dimension is either K or N.
    for (row, col) in [(1, k), (n, 1)] {
        let sb = Strides { offset: 0, batch: n * k, row, col };
        let w = g.upload(&wv);
        let c = g.upload(&before);
        let op = Matmul { m, n, k, batch, a: (&a, sa), b: (&w, sb), bias: Some(&bi), c: (&c, sc), residual: Some(&r), alpha: 0.5, act: Act::Gelu };
        assert!(SplitDispatch::new(&op, g.device.limits().max_compute_workgroups_per_dimension).is_some());
        assert!(SplitDispatch::new(&op, batch as u32).is_none(), "the split dispatch exceeds this limit");
        g.matmul(&op).unwrap();
        g.flush().unwrap();
        // The product where C's strides put it, the gaps between its rows untouched.
        let mut want = before.clone();
        for (i, v) in naive(&av, sa, &wv, sb, m, n, k, batch).iter().enumerate() {
            let at = c_off + (i / n) * c_row + i % n;
            want[at] = gelu(v * 0.5 + bias[i % n]) + res[at];
        }
        assert_close(&g.download(&c).unwrap(), &want, 2e-4 * (k as f32).sqrt(), "split k");
    }
}

#[test]
fn matmul_refuses_operands_that_overrun_their_buffers() {
    let Some(g) = gpu() else { return };
    let (a, b, c) = (g.upload(&[1.0; 6]), g.upload(&[1.0; 6]), g.zeros(4).unwrap());
    let ok = Matmul {
        m: 2,
        n: 2,
        k: 3,
        batch: 1,
        a: (&a, Strides::row_major(3)),
        b: (&b, Strides::row_major(2)),
        bias: None,
        c: (&c, Strides::row_major(2)),
        residual: None,
        alpha: 1.0,
        act: Act::None,
    };
    assert!(g.matmul(&ok).is_ok());
    let too_big = Matmul { m: 2, n: 2, k: 4, ..ok };
    assert!(matches!(g.matmul(&too_big), Err(Error::Input(_))));
    assert!(g.zeros(usize::MAX / 2).is_err());
    g.flush().unwrap();
}

// ---------------------------------------------------------------- the other kernels

fn run_and_read(g: &Gpu, out: &Buf) -> Vec<f32> {
    g.flush().unwrap();
    g.download(out).unwrap()
}

#[test]
fn layernorm_and_softmax_match_the_definition() {
    let Some(g) = gpu() else { return };
    for (rows, cols) in [(7, 96), (1, 1), (300, 768), (70_000, 8)] {
        let x = noise(rows * cols, 7);
        let (w, b) = (noise(cols, 8), noise(cols, 9));
        let (gx, gw, gb, gy) = (g.upload(&x), g.upload(&w), g.upload(&b), g.zeros(rows * cols).unwrap());
        g.layernorm(&gx, &gw, &gb, &gy, rows, cols, 1e-6, false).unwrap();
        let want: Vec<f32> = x
            .chunks(cols)
            .flat_map(|r| {
                let mean = r.iter().sum::<f32>() / cols as f32;
                let var = r.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / cols as f32;
                r.iter().enumerate().map(|(i, v)| (v - mean) / (var + 1e-6).sqrt() * w[i] + b[i]).collect::<Vec<_>>()
            })
            .collect();
        assert_close(&run_and_read(&g, &gy), &want, 2e-4, &format!("layernorm {rows}x{cols}"));
    }
    for (rows, cols) in [(5, 64), (3, 1), (100, 4096), (2, 28736), (70_000, 64)] {
        let x = noise(rows * cols, 10).iter().map(|v| v * 6.0).collect::<Vec<_>>();
        let gx = g.upload(&x);
        g.softmax(&gx, rows, cols).unwrap();
        let want: Vec<f32> = x
            .chunks(cols)
            .flat_map(|r| {
                let m = r.iter().cloned().fold(f32::MIN, f32::max);
                let e: Vec<f32> = r.iter().map(|v| (v - m).exp()).collect();
                let s: f32 = e.iter().sum();
                e.into_iter().map(|v| v / s).collect::<Vec<_>>()
            })
            .collect();
        assert_close(&run_and_read(&g, &gx), &want, 1e-5, &format!("softmax {rows}x{cols}"));
    }
}

#[test]
fn windows_pooling_and_add_match_naive_loops() {
    let Some(g) = gpu() else { return };
    let (h, w, c, ws) = (13, 22, 5, 8);
    let x = noise(h * w * c, 11);
    let (nwx, nwy) = (w.div_ceil(ws), h.div_ceil(ws));
    let (gx, parts, back) = (g.upload(&x), g.zeros(nwx * nwy * ws * ws * c).unwrap(), g.zeros(h * w * c).unwrap());
    g.window_partition(&gx, &parts, h, w, c, ws).unwrap();
    g.window_unpartition(&parts, &back, h, w, c, ws).unwrap();
    let mut want = vec![0f32; nwx * nwy * ws * ws * c];
    for win in 0..nwx * nwy {
        for y in 0..ws {
            for xx in 0..ws {
                let (gy, gxx) = ((win / nwx) * ws + y, (win % nwx) * ws + xx);
                for ch in 0..c {
                    if gy < h && gxx < w {
                        want[((win * ws + y) * ws + xx) * c + ch] = x[(gy * w + gxx) * c + ch];
                    }
                }
            }
        }
    }
    g.flush().unwrap();
    assert_close(&g.download(&parts).unwrap(), &want, 0.0, "window_partition");
    assert_close(&g.download(&back).unwrap(), &x, 0.0, "window round trip");
    assert!(g.window_partition(&gx, &parts, h, w, c, 0).is_err());

    // pooling a q third of a [nb, 8, 6, 3 * c] buffer in place
    let (nb, ph, pw, pc) = (3, 8, 6, 4);
    let qkv = noise(nb * ph * pw * 3 * pc, 12);
    let (gq, out) = (g.upload(&qkv), g.zeros(nb * (ph / 2) * (pw / 2) * pc).unwrap());
    g.maxpool2(&gq, &out, nb, ph, pw, pc, (ph * pw * 3 * pc, pw * 3 * pc, 3 * pc)).unwrap();
    let mut want = vec![];
    for img in 0..nb {
        for oy in 0..ph / 2 {
            for ox in 0..pw / 2 {
                for ch in 0..pc {
                    let at = |y: usize, xx: usize| qkv[((img * ph + y) * pw + xx) * 3 * pc + ch];
                    want.push(at(2 * oy, 2 * ox).max(at(2 * oy, 2 * ox + 1)).max(at(2 * oy + 1, 2 * ox)).max(at(2 * oy + 1, 2 * ox + 1)));
                }
            }
        }
    }
    assert_close(&run_and_read(&g, &out), &want, 0.0, "maxpool2");
    assert!(g.maxpool2(&gq, &out, nb, 7, pw, pc, (1, 1, 1)).is_err());

    let (a, b) = (noise(100_001, 13), noise(100_001, 14));
    let (ga, gb, go) = (g.upload(&a), g.upload(&b), g.zeros(a.len()).unwrap());
    g.add(&ga, &gb, &go, a.len()).unwrap();
    let want: Vec<f32> = a.iter().zip(&b).map(|(x, y)| x + y).collect();
    assert_close(&run_and_read(&g, &go), &want, 0.0, "add");
}

#[test]
fn patch_embed_rope_and_upsample_match_the_cpu_definitions() {
    use candle_core::{Device, Tensor};
    let Some(g) = gpu() else { return };
    // the 7 x 7 stride 4 convolution against candle's conv2d
    let (h, w, co) = (64usize, 96usize, 8usize);
    let (px, wt, bias) = (noise(3 * h * w, 15), noise(co * 147, 16), noise(co, 17));
    let (gp, gw, gb) = (g.upload(&px), g.upload(&wt), g.upload(&bias));
    let (ho, wo) = (h / 4, w / 4);
    let out = g.zeros(ho * wo * co).unwrap();
    g.patch_embed(&gp, &gw, &gb, &out, (h, w, co)).unwrap();
    let t = Tensor::from_vec(px, (1, 3, h, w), &Device::Cpu).unwrap();
    let k = Tensor::from_vec(wt, (co, 3, 7, 7), &Device::Cpu).unwrap();
    let want =
        t.conv2d(&k, 3, 4, 1, 1).unwrap().broadcast_add(&Tensor::from_vec(bias, (1, co, 1, 1), &Device::Cpu).unwrap()).unwrap().permute((0, 2, 3, 1)).unwrap();
    assert_close(&run_and_read(&g, &out), &want.flatten_all().unwrap().to_vec1::<f32>().unwrap(), 2e-4, "patch_embed");

    // rotary encoding: pairs rotated with row % table rows, later rows copied
    let (rows, cols, table, rotated) = (37usize, 16usize, 10usize, 30usize);
    let (x, cs, sn) = (noise(rows * cols, 18), noise(table * cols, 19), noise(table * cols, 20));
    let (gx, gc, gs, go) = (g.upload(&x), g.upload(&cs), g.upload(&sn), g.zeros(rows * cols).unwrap());
    g.rope(&gx, &gc, &gs, &go, rows, cols, table, rotated).unwrap();
    let mut want = x.clone();
    for r in 0..rotated {
        for j in 0..cols / 2 {
            let (x0, x1) = (x[r * cols + 2 * j], x[r * cols + 2 * j + 1]);
            let (t0, t1) = ((r % table) * cols + 2 * j, (r % table) * cols + 2 * j + 1);
            want[r * cols + 2 * j] = x0 * cs[t0] - x1 * sn[t0];
            want[r * cols + 2 * j + 1] = x1 * cs[t1] + x0 * sn[t1];
        }
    }
    assert_close(&run_and_read(&g, &go), &want, 1e-6, "rope");
    assert!(g.rope(&gx, &gc, &gs, &go, rows, 15, table, rotated).is_err());

    // neck: lateral + nearest upsample
    let (h, w, c) = (6usize, 10usize, 7usize);
    let (lat, prev) = (noise(h * w * c, 21), noise(h / 2 * (w / 2) * c, 22));
    let (gl, gp2, go) = (g.upload(&lat), g.upload(&prev), g.zeros(h * w * c).unwrap());
    g.upsample_add(&gl, &gp2, &go, h, w, c).unwrap();
    let want: Vec<f32> = (0..h * w * c).map(|i| lat[i] + prev[((i / c / w / 2) * (w / 2) + (i / c % w) / 2) * c + i % c]).collect();
    assert_close(&run_and_read(&g, &go), &want, 0.0, "upsample_add");
}

#[test]
fn convolutions_and_the_layernorm_gelu_epilogue_match_candle() {
    use candle_core::{Device, Tensor};
    let Some(g) = gpu() else { return };
    // (h, w, ci, co, k, stride, pad, groups): a strided 3 x 3, a depthwise 7 x 7, and a 1-channel input
    for (h, w, ci, co, k, stride, pad, groups) in
        [(9usize, 13usize, 3usize, 5usize, 3usize, 2usize, 1usize, 1usize), (10, 10, 4, 4, 7, 1, 3, 4), (16, 16, 1, 4, 3, 2, 1, 1)]
    {
        let (x, wt, b) = (noise(h * w * ci, 30), noise(co * (ci / groups) * k * k, 31), noise(co, 32));
        let (gx, gw, gb) = (g.upload(&x), g.upload(&wt), g.upload(&b));
        let (ho, wo) = ((h + 2 * pad - k) / stride + 1, (w + 2 * pad - k) / stride + 1);
        let out = g.zeros(ho * wo * co).unwrap();
        g.conv2d(&gx, &gw, &gb, &out, (h, w, ci, co), k, stride, pad, groups).unwrap();
        // candle works on NCHW: bring the channels-last input over, convolve, bring the result back
        let t = Tensor::from_vec(x, (1, h, w, ci), &Device::Cpu).unwrap().permute((0, 3, 1, 2)).unwrap().contiguous().unwrap();
        let kern = Tensor::from_vec(wt, (co, ci / groups, k, k), &Device::Cpu).unwrap();
        let want = t
            .conv2d(&kern, pad, stride, 1, groups)
            .unwrap()
            .broadcast_add(&Tensor::from_vec(b, (1, co, 1, 1), &Device::Cpu).unwrap())
            .unwrap()
            .permute((0, 2, 3, 1))
            .unwrap();
        assert_close(
            &run_and_read(&g, &out),
            &want.flatten_all().unwrap().to_vec1::<f32>().unwrap(),
            2e-4,
            &format!("conv {k}x{k} stride {stride} groups {groups}"),
        );
    }
    assert!(g.conv2d(&g.upload(&[0.0; 4]), &g.upload(&[0.0; 4]), &g.upload(&[0.0; 1]), &g.zeros(4).unwrap(), (2, 2, 1, 1), 5, 1, 0, 1).is_err());
    // layer norm followed by GELU in the same pass
    let (rows, cols) = (50usize, 96usize);
    let (x, wt, b) = (noise(rows * cols, 33), noise(cols, 34), noise(cols, 35));
    let (gx, gw, gb, gy) = (g.upload(&x), g.upload(&wt), g.upload(&b), g.zeros(rows * cols).unwrap());
    g.layernorm(&gx, &gw, &gb, &gy, rows, cols, 1e-6, true).unwrap();
    let want: Vec<f32> = x
        .chunks(cols)
        .flat_map(|r| {
            let mean = r.iter().sum::<f32>() / cols as f32;
            let var = r.iter().map(|v| (v - mean).powi(2)).sum::<f32>() / cols as f32;
            r.iter().enumerate().map(|(i, v)| gelu((v - mean) / (var + 1e-6).sqrt() * wt[i] + b[i])).collect::<Vec<_>>()
        })
        .collect();
    assert_close(&run_and_read(&g, &gy), &want, 1e-3, "layernorm + gelu");
}

#[test]
fn half_precision_weights_give_the_same_product_to_half_precision() {
    let Some(g) = gpu() else { return };
    // odd sizes: the last word holds one value; the weight is a linear layer's [n, k]; the long k splits
    assert!(split_k(70, 91, 41, 1) == 1 && split_k(70, 91, 1041, 1) > 1);
    for k in [41, 1041] {
        half_precision_case(&g, 70, 91, k);
    }
}

fn half_precision_case(g: &Gpu, m: usize, n: usize, k: usize) {
    let (av, wv) = (noise(m * k, 3), noise(n * k, 4));
    let (a, w16, w32) = (g.upload(&av), g.upload_f16(&wv), g.upload(&wv));
    assert!(w16.f16 && w16.len == n * k);
    let (c16, c32) = (g.zeros(m * n).unwrap(), g.zeros(m * n).unwrap());
    let sb = Strides { offset: 0, batch: 0, row: 1, col: k };
    for (w, c) in [(&w16, &c16), (&w32, &c32)] {
        g.matmul(&Matmul {
            m,
            n,
            k,
            batch: 1,
            a: (&a, Strides::row_major(k)),
            b: (w, sb),
            bias: None,
            c: (c, Strides::row_major(n)),
            residual: None,
            alpha: 1.0,
            act: Act::None,
        })
        .unwrap();
    }
    g.flush().unwrap();
    let (got, want) = (g.download(&c16).unwrap(), g.download(&c32).unwrap());
    // f16 keeps 11 bits: each weight is off by at most 2^-11 relative
    assert_close(&want, &naive(&av, Strides::row_major(k), &wv, sb, m, n, k, 1), 2e-4 * (k as f32).sqrt(), "f32 weights");
    assert_close(&got, &want, 2e-3 * (k as f32).sqrt(), "f16 vs f32 weights");
    assert!(got != want, "the weights really were rounded to half precision");
}

/// The instance reads wgpu's environment variables, as the render context's does (#2900): with
/// `WGPU_ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER=1` wgpu lists Mesa's Dozen, the only Vulkan driver on WSL2. Run in a
/// child process, which has them set.
#[test]
fn the_instance_reads_the_wgpu_environment() {
    const CHILD: &str = "EFFECTCRAFT_TEST_SAM2_WGPU_ENV_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "gpu::tests::the_instance_reads_the_wgpu_environment", "--nocapture"])
            .env(CHILD, "1")
            .env("WGPU_ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER", "1")
            .env("WGPU_BACKEND", "vulkan")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && stdout.contains("1 passed"), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
        return;
    }
    let desc = instance_descriptor();
    assert!(desc.flags.contains(wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER), "{:?}", desc.flags);
    assert_eq!(desc.backends, wgpu::Backends::VULKAN);
}

/// An adapter without compute shaders (a GL one, here) is refused before a device is made on it, with one error
/// instead of a validation error per kernel; so is a software one.
#[test]
fn adapters_without_compute_shaders_are_refused() {
    use wgpu::{Backend, DeviceType, DownlevelFlags};
    assert_eq!(refusal("GPU", Backend::Vulkan, DeviceType::DiscreteGpu, DownlevelFlags::all()), None);
    let gl = refusal("GPU", Backend::Gl, DeviceType::Other, DownlevelFlags::all() - DownlevelFlags::COMPUTE_SHADERS);
    assert_eq!(gl.as_deref(), Some("the GPU adapter GPU (Gl) has no compute shaders"));
    let software = refusal("llvmpipe", Backend::Vulkan, DeviceType::Cpu, DownlevelFlags::all());
    assert_eq!(software.as_deref(), Some("only a software adapter (llvmpipe) is available"));
}

// ---------------------------------------------------------------- the decoder and the tracker's step on the GPU

/// Weights for every tensor `load` asks for, found by loading until nothing is missing: deterministic noise of
/// 0.05, layer norm scales 1.
pub(crate) fn random_weights(load: impl Fn(&crate::weights::Weights) -> Result<()>) -> crate::weights::Weights {
    crate::weights::Weights::from_map_unchecked(random_map(HashMap::new(), load))
}

/// The tensors of [`random_weights`], added to `map` (which can hold what the loader cannot ask for by name).
pub(crate) fn random_map(
    mut map: HashMap<String, candle_core::Tensor>,
    load: impl Fn(&crate::weights::Weights) -> Result<()>,
) -> HashMap<String, candle_core::Tensor> {
    use candle_core::{Device, Tensor};
    for seed in 0..5000u32 {
        let w = crate::weights::Weights::from_map_unchecked(map.clone());
        match load(&w) {
            Ok(()) => return map,
            Err(Error::Weights(m)) => {
                let name = m.split('`').nth(1).unwrap().to_string();
                let shape: Vec<usize> = match m.split("expected [").nth(1) {
                    Some(e) => e.trim_end_matches(']').split(',').map(|s| s.trim().parse().unwrap()).collect(),
                    None => vec![1],
                };
                let n = shape.iter().product();
                let v = if name.contains("layer_norm") && name.ends_with("weight") {
                    vec![1.0; n]
                } else {
                    noise(n, 100 + seed).iter().map(|x| x * 0.05).collect()
                };
                map.insert(name, Tensor::from_vec(v, shape, &Device::Cpu).unwrap());
            }
            Err(e) => panic!("{e}"),
        }
    }
    panic!("the module kept asking for tensors");
}

pub(crate) fn values(t: &candle_core::Tensor) -> Vec<f32> {
    t.contiguous().unwrap().flatten_all().unwrap().to_vec1::<f32>().unwrap()
}

/// `[1, C, H, W]` as channels-last tokens `[H * W, C]`.
fn channels_last(t: &candle_core::Tensor) -> Vec<f32> {
    values(&t.flatten_from(2).unwrap().squeeze(0).unwrap().t().unwrap())
}

/// The transposed convolution of the decoder's up-scaling, as one matrix product and the pixel shuffle, plus bias,
/// skip features and GELU, against candle's `conv_transpose2d`.
#[test]
fn transposed_convolution_as_a_product_and_a_pixel_shuffle_matches_candle() {
    use candle_core::{Device, Tensor};
    let Some(g) = gpu() else { return };
    let (h, w, ci, co) = (5usize, 7usize, 24usize, 6usize);
    let d = &Device::Cpu;
    let x = Tensor::from_vec(noise(ci * h * w, 50), (1, ci, h, w), d).unwrap();
    let k = Tensor::from_vec(noise(ci * co * 4, 51), (ci, co, 2, 2), d).unwrap();
    let bias = noise(co, 52);
    let skip = Tensor::from_vec(noise(co * 4 * h * w, 53), (1, co, 2 * h, 2 * w), d).unwrap();
    let (gx, gk, gb, gs) = (g.upload(&channels_last(&x)), g.upload(&values(&k)), g.upload(&bias), g.upload(&channels_last(&skip)));
    let y = g.zeros(h * w * co * 4).unwrap();
    g.matmul(&Matmul {
        m: h * w,
        n: co * 4,
        k: ci,
        batch: 1,
        a: (&gx, Strides::row_major(ci)),
        b: (&gk, Strides::row_major(co * 4)),
        bias: None,
        c: (&y, Strides::row_major(co * 4)),
        residual: None,
        alpha: 1.0,
        act: Act::None,
    })
    .unwrap();
    let out = g.zeros(4 * h * w * co).unwrap();
    g.shuffle2x2(&y, &gb, &gs, &out, (h, w, co), true).unwrap();
    let want = x.conv_transpose2d(&k, 0, 0, 2, 1).unwrap().broadcast_add(&Tensor::from_vec(bias, (1, co, 1, 1), d).unwrap()).unwrap();
    let want = (want + skip).unwrap().gelu_erf().unwrap();
    assert_close(&run_and_read(&g, &out), &channels_last(&want), 1e-4, "transposed convolution");
}

/// The bilinear resize against candle's `upsample_bilinear2d`, up by 4 as the memory's mask (thresholded, scaled,
/// from the second plane of a buffer) and to an odd frame size as the probability (sigmoid); and a constant plane.
#[test]
fn bilinear_resize_matches_candle() {
    use candle_core::{Device, Tensor};
    let Some(g) = gpu() else { return };
    let (h, w) = (16usize, 24usize);
    let planes = noise(2 * h * w, 60).iter().map(|v| v * 8.0).collect::<Vec<_>>();
    let src = g.upload(&planes);
    let second = Tensor::from_slice(&planes[h * w..], (1, 1, h, w), &Device::Cpu).unwrap();
    for (to, map, offset) in [((4 * h, 4 * w), Map::Positive, h * w), ((45, 37), Map::Sigmoid, h * w), ((h / 2, w), Map::Value, h * w)] {
        let out = g.zeros(to.0 * to.1).unwrap();
        let (scale, shift) = if map == Map::Positive { (20.0, -10.0) } else { (1.0, 0.0) };
        g.resize_bilinear(&src, &Resize { from: (h, w), to, offset, map, scale, shift, constant: None }, &out).unwrap();
        let up = second.upsample_bilinear2d(to.0, to.1, false).unwrap();
        let mapped = match map {
            Map::Positive => up.gt(0f32).unwrap().to_dtype(candle_core::DType::F32).unwrap(),
            Map::Sigmoid => candle_nn::ops::sigmoid(&up).unwrap(),
            Map::Value => up,
        };
        let want = ((mapped * f64::from(scale)).unwrap() + f64::from(shift)).unwrap();
        assert_close(&run_and_read(&g, &out), &values(&want), 1e-5, &format!("resize to {to:?} ({map:?})"));
    }
    // an absent object: the plane is -1024 everywhere, without reading it
    let out = g.zeros(64).unwrap();
    g.resize_bilinear(&src, &Resize { from: (4, 4), to: (8, 8), offset: 0, map: Map::Sigmoid, scale: 20.0, shift: -10.0, constant: Some(-1024.0) }, &out)
        .unwrap();
    assert_close(&run_and_read(&g, &out), &[-10.0; 64], 0.0, "constant plane");
}

/// The sigmoid of the decoder's kernels holds at the extremes: a large negative value gives 0 and a large positive one 1.
/// WGSL leaves the result of an overflowing `exp` indeterminate, so this guards the drivers where that gives a
/// not-a-number or garbage; on a conformant GPU the plain formula passes it as well.
#[test]
fn the_gpu_sigmoid_holds_for_large_values() {
    let Some(g) = gpu() else { return };
    let x = [-3.0e38, -1000.0, -100.0, -30.0, -1.0, 0.0, 1.0, 30.0, 100.0, 1000.0, 3.0e38];
    let (input, out) = (g.upload(&x), g.zeros(x.len()).unwrap());
    g.ew((&input, 0), None, (&out, 0), x.len(), Post::Sigmoid).unwrap();
    let want: Vec<f32> = x.iter().map(|v| (1.0 / (1.0 + (-f64::from(*v)).exp())) as f32).collect();
    assert_close(&run_and_read(&g, &out), &want, 1e-6, "sigmoid of large values");
}

/// Whether the memory attention's score buffer for one frame's 4096 tokens against `memory_rows` memory rows (4096 of
/// them against themselves at least) fits this adapter's buffer limits; says so when it does not, so the caller skips.
pub(crate) fn attention_scores_fit(g: &Gpu, memory_rows: usize) -> bool {
    let bytes = (4096 * memory_rows.max(4096) * 4) as u64;
    test_buffer_fits(g, bytes, "attention scores")
}

/// A Tiny model's largest encoder buffer is the first pooled block's QKV. Its keys and values
/// use the full patch grid at the second stage's 192 channels.
pub(crate) fn tiny_encoder_fits(g: &Gpu) -> bool {
    let tokens = (crate::prompt::INPUT_SIZE / 4).pow(2);
    test_buffer_fits(g, (tokens * 192 * 3 * 4) as u64, "Tiny encoder's QKV")
}

fn test_buffer_fits(g: &Gpu, bytes: u64, name: &str) -> bool {
    let limits = g.device.limits();
    let fits = bytes <= limits.max_storage_buffer_binding_size && bytes <= limits.max_buffer_size;
    if !fits {
        eprintln!("skipped: the {name} buffer ({} MiB) exceeds this GPU's limits", bytes >> 20);
    }
    fits
}

#[test]
fn an_abandoned_gpu_job_does_not_run_on_the_next_submit() {
    let Some(g) = gpu() else { return };
    let src = g.upload(&[7.0]);
    let dest = g.zeros(1).unwrap();
    {
        let _turn = g.exclusive();
        g.ew((&src, 0), None, (&dest, 0), 1, Post::None).unwrap();
    }
    let _turn = g.exclusive();
    assert_eq!(g.download(&dest).unwrap(), [0.0]);
}

/// A memory's occlusion embedding and bfloat16 rounding on the GPU equal [`crate::memory::MemoryEncoder::finish`]
/// bit for bit, ties of the rounding included.
#[test]
fn the_memory_is_finished_on_the_gpu_bit_for_bit_as_on_the_cpu() {
    use candle_core::{Device, Tensor};
    let Some(g) = gpu() else { return };
    let w = random_weights(|w| crate::memory::MemoryEncoder::load(w).map(|_| ()));
    let cpu = crate::memory::MemoryEncoder::load(&w).unwrap();
    let enc = memenc::GpuMemoryEncoder::load(g.1.clone(), &w).unwrap();
    let mut raw = noise(4096 * 64, 70).iter().map(|v| v * 30.0).collect::<Vec<_>>();
    // exact ties and near-ties of bfloat16 (bit 15 set, lower bits clear or not), huge and tiny values
    let edges = [f32::from_bits(0x3f80_8000), f32::from_bits(0x3f81_8000), f32::from_bits(0xbf80_8000), f32::from_bits(0x3f80_7fff), 3.0e38, -1.0e-30, 0.0];
    raw[..edges.len()].copy_from_slice(&edges);
    let t = Tensor::from_vec(raw.clone(), (4096, 64), &Device::Cpu).unwrap();
    let buf = g.upload(&raw);
    for present in [true, false] {
        let got = enc.finish(&buf, present).unwrap();
        let got = run_and_read(&g, &got);
        let want = values(&cpu.finish(&t, present).unwrap().features);
        let differ = got.iter().zip(&want).filter(|(a, b)| a.to_bits() != b.to_bits()).count();
        assert_eq!(differ, 0, "present {present}: {differ} values differ");
    }
}

/// The memory attention with its bank put together on the GPU (frames already there, their position encodings with
/// the temporal row, the pointers appended) gives what it gives with the same bank assembled on the CPU.
#[test]
fn memory_attention_with_the_bank_assembled_on_the_gpu_matches_the_uploaded_bank() {
    use candle_core::{Device, Tensor};
    let Some(g) = gpu() else { return };
    let n = 4096;
    if !attention_scores_fit(&g, 8200) {
        return;
    }
    let w = random_weights(|w| crate::memattn::MemoryAttention::load(w).map(|_| ()));
    let att = memattn::GpuMemoryAttention::load(g.1.clone(), &w).unwrap();
    let d = &Device::Cpu;
    let t = |rows: usize, cols: usize, seed: u32| Tensor::from_vec(noise(rows * cols, seed), (rows, cols), d).unwrap();
    let (cur, cur_pos) = (t(n, 256, 80), t(n, 256, 81));
    let (f1, f2, p1, p2) = (t(n, 64, 82), t(n, 64, 83), t(n, 64, 84), t(n, 64, 85));
    let (ptr, pe) = (t(8, 64, 86), t(8, 64, 87));
    let memory = Tensor::cat(&[&f1, &f2, &ptr], 0).unwrap();
    let memory_pos = Tensor::cat(&[&p1, &p2, &pe], 0).unwrap();
    let want = att.forward(&cur, &cur_pos, &memory, &memory_pos, 8).unwrap();
    let up = |x: &Tensor| g.upload(&values(x));
    let (gc, gp) = (up(&cur), up(&(&cur_pos * 0.1).unwrap()));
    let (g1, g2, q1, q2) = (up(&f1), up(&f2), up(&p1), up(&p2));
    let bank = [memattn::BankFrame { features: &g1, pos: &q1 }, memattn::BankFrame { features: &g2, pos: &q2 }];
    let (tokens, keyed) = (values(&ptr), values(&(&ptr + &pe).unwrap()));
    let got = att.forward_bank(&gc, &gp, &bank, Some((tokens.as_slice(), keyed.as_slice()))).unwrap();
    assert_close(&run_and_read(&g, &got), &values(&want), 1e-5, "memory attention, bank on the GPU");
}

/// A bank whose scores do not fit one buffer is attended to in slices of the queries, and gives what it gives in one go.
/// The limit is set small here, so this runs on any GPU.
#[test]
fn memory_attention_in_slices_matches_it_in_one_go() {
    use candle_core::{Device, Tensor};
    let Some(g) = gpu() else { return };
    let (n, pointers) = (4096, 8);
    let rows = n + pointers;
    if !attention_scores_fit(&g, rows) {
        return;
    }
    let w = random_weights(|w| crate::memattn::MemoryAttention::load(w).map(|_| ()));
    let mut att = memattn::GpuMemoryAttention::load(g.1.clone(), &w).unwrap();
    let t = |rows: usize, cols: usize, seed: u32| Tensor::from_vec(noise(rows * cols, seed), (rows, cols), &Device::Cpu).unwrap();
    let (cur, cur_pos, memory, memory_pos) = (t(n, 256, 110), t(n, 256, 111), t(rows, 64, 112), t(rows, 64, 113));
    let run = |att: &memattn::GpuMemoryAttention| att.forward(&cur, &cur_pos, &memory, &memory_pos, pointers);
    assert_eq!(att.scores(rows).unwrap().len, n * rows, "this bank fits in one slice");
    let whole = values(&run(&att).unwrap());
    // one score too few for every query (an uneven last slice), an uneven last slice after several, and slices of fewer rows
    // than a workgroup's tile, down to one query
    for (limit, what) in [
        (n * rows - 1, "one query over"),
        (1000 * rows, "several slices"),
        (40 * rows, "small slices"),
        (16 * rows, "sixteen-row slices"),
        (rows, "one query at a time"),
    ] {
        att.max_scores = limit;
        assert!(att.scores(rows).unwrap().len <= limit, "{what}: the score buffer is over the limit");
        assert_close(&values(&run(&att).unwrap()), &whole, 2e-5, what);
    }
    // not even one query's scores fit: an error the caller answers on the CPU for this call, and the GPU goes on working
    att.max_scores = rows - 1;
    assert!(matches!(run(&att), Err(Error::Budget(_))));
    att.max_scores = n * rows;
    assert_close(&values(&run(&att).unwrap()), &whole, 0.0, "after a bank that did not fit");
}

/// The whole mask decoder on the GPU against the CPU one, on random weights at a 16 x 16 grid: three prompt tokens,
/// with the no-mask embedding and three masks, and with a dense mask prompt and the single-mask choice.
#[test]
fn the_gpu_decoder_matches_the_cpu_decoder() {
    use candle_core::{Device, Tensor};
    let Some(g) = gpu() else { return };
    let w = random_weights(|w| {
        crate::decoder::MaskDecoder::load(w)?;
        w.get("prompt_encoder.no_mask_embed.weight", &[1, 256]).map(|_| ())
    });
    let cpu = crate::decoder::MaskDecoder::load(&w).unwrap();
    let grid = 16;
    let d = &Device::Cpu;
    let r = |dims: &[usize], seed: u32| Tensor::from_vec(noise(dims.iter().product(), seed), dims, d).unwrap();
    let (image, pos, dense) = (r(&[1, 256, grid, grid], 90), r(&[1, 256, grid, grid], 91), r(&[1, 256, grid, grid], 92));
    let sparse = r(&[1, 3, 256], 93);
    let high = (r(&[1, 32, 4 * grid, 4 * grid], 94), r(&[1, 64, 2 * grid, 2 * grid], 95));
    let no_mask = w.get("prompt_encoder.no_mask_embed.weight", &[1, 256]).unwrap().reshape((1, 256, 1, 1)).unwrap();
    let empty = no_mask.broadcast_as((1, 256, grid, grid)).unwrap().contiguous().unwrap();
    let dec = decoder::GpuDecoder::load(g.1.clone(), &w, &pos).unwrap();
    let (gi, gd) = (g.upload(&channels_last(&image)), g.upload(&channels_last(&dense)));
    let (s0, s1) = (g.upload(&channels_last(&high.0)), g.upload(&channels_last(&high.1)));
    for (map, multimask) in [(false, true), (true, false)] {
        let want = cpu.forward(&image, &pos, &sparse, if map { &dense } else { &empty }, &high, multimask).unwrap();
        let prompt = if map { decoder::Dense::Map(&gd) } else { decoder::Dense::Empty };
        let got = dec.decode(&gi, prompt, &values(&sparse), &s0, &s1, multimask).unwrap();
        let what = if multimask { "three masks" } else { "one mask, dense prompt" };
        assert_close(&values(&got.out.masks), &values(&want.masks), 2e-3, &format!("{what}: masks"));
        assert_close(&values(&got.out.iou), &values(&want.iou), 1e-4, &format!("{what}: IoU"));
        assert_close(&values(&got.out.sam_tokens), &values(&want.sam_tokens), 1e-3, &format!("{what}: mask tokens"));
        assert_close(&values(&got.out.object_score), &values(&want.object_score), 1e-4, &format!("{what}: object score"));
        // each chosen mask is the plane the GPU buffer holds it in
        let all = g.download(&got.masks).unwrap();
        let side = 16 * grid * grid;
        for (i, plane) in got.planes.iter().enumerate() {
            let chosen = values(&got.out.masks.narrow(1, i, 1).unwrap());
            assert_eq!(chosen.as_slice(), &all[plane * side..(plane + 1) * side], "{what}: mask {i} is plane {plane}");
        }
    }
}

/// DirectX 12 compiles the kernels with FXC, which rejects WGSL that every other backend takes; SAM 2 then runs on the CPU.
/// The other tests see it only where wgpu chose DirectX 12, so this one asks for it, on Windows' software adapter (WARP):
/// the compiler is the same, and every Windows has it.
#[cfg(windows)]
#[test]
fn every_kernel_builds_on_directx_12() {
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::DX12;
    desc.backend_options.dx12.shader_compiler = wgpu::Dx12Compiler::Fxc;
    let options = wgpu::RequestAdapterOptions { force_fallback_adapter: true, ..Default::default() };
    let adapter = pollster::block_on(wgpu::Instance::new(desc).request_adapter(&options)).expect("Windows has a software DirectX 12 adapter");
    let info = adapter.get_info();
    assert_eq!(info.backend, wgpu::Backend::Dx12);
    let limits = wgpu::DeviceDescriptor { required_limits: adapter.limits(), ..Default::default() };
    let (device, _queue) = pollster::block_on(adapter.request_device(&limits)).unwrap();
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
    // the name after each `@compute … fn`
    let kernels: Vec<&str> = SHADER.split("@compute").skip(1).filter_map(|s| s.split_once("fn ")?.1.split('(').next()).collect();
    assert!(kernels.contains(&"matmul"), "{kernels:?}");
    let failed: Vec<String> = kernels
        .iter()
        .filter_map(|entry| {
            let scope = device.push_error_scope(wgpu::ErrorFilter::Internal);
            let _ = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some(entry),
                layout: None,
                module: &module,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                cache: None,
            });
            pollster::block_on(scope.pop()).map(|e| format!("{entry}: {e}"))
        })
        .collect();
    assert!(failed.is_empty(), "{} of {} kernels do not build on {} ({:?}): {failed:#?}", failed.len(), kernels.len(), info.name, info.backend);
}
