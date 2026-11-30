//! Layer-cache key hashing (#4301 S1): a streamed 128-bit hash of raw bytes, and a memo of the
//! static part of each layer's key, so a key no longer re-formats the layer's whole property
//! tree with `Debug` on every frame.
//!
//! #4301 S1: hash evaluated values as bytes, once per node per revision. See Lumit's cache keys
//! (0.047 ms a key on its CI baseline); Manim PR #4883 (811.60 → 49.06 ms); darktable's chained
//! hash; hash-consing, Filliâtre & Conchon (2006); compositional subtree hashing, Maziarz et al.
//! (PLDI 2021); rustc-hash PR #37 (FxHash "relatively slow for longer strings").

use std::collections::HashMap;
use std::hash::Hasher;
use std::sync::{Arc, Mutex, Weak};

use effectcraft_keyframe::Value;

/// The key algorithm's version, fed into every layer key: a change to how keys are built
/// changes every key, so no entry kept under an older algorithm (on disk) is read as a newer
/// one's. #4301 S1: an algorithm version in every key.
pub(super) const KEY_ALGORITHM: &[u8] = b"effectcraft-layer-key-2/murmur3-x64-128";

const C1: u64 = 0x87c3_7b91_1142_53d5;
const C2: u64 = 0x4cf5_ad43_2745_937f;

/// MurmurHash3 x64 128-bit (Austin Appleby, public domain), streamed: bytes are buffered into
/// 16-byte blocks, so a key fed by many small writes costs a block mix per 16 bytes instead of
/// a multiply per byte (the FNV-1a loop it replaces). [`Hasher::finish`] folds the 128 bits to
/// the cache's 64-bit key; [`KeyHasher::finish128`] keeps them.
pub(crate) struct KeyHasher {
    h1: u64,
    h2: u64,
    buf: [u8; 16],
    filled: usize,
    len: u64,
}

fn fmix64(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^ (k >> 33)
}

impl KeyHasher {
    /// A hasher seeded with `seed` (keys derived from another key seed with it).
    pub(crate) fn new(seed: u64) -> KeyHasher {
        KeyHasher { h1: seed, h2: seed ^ 0x9e37_79b9_7f4a_7c15, buf: [0; 16], filled: 0, len: 0 }
    }

    fn block(&mut self, b: &[u8; 16]) {
        let mut lo = [0u8; 8];
        let mut hi = [0u8; 8];
        lo.copy_from_slice(&b[..8]);
        hi.copy_from_slice(&b[8..]);
        let (mut k1, mut k2) = (u64::from_le_bytes(lo), u64::from_le_bytes(hi));
        k1 = k1.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
        self.h1 ^= k1;
        self.h1 = self.h1.rotate_left(27).wrapping_add(self.h2).wrapping_mul(5).wrapping_add(0x52dc_e729);
        k2 = k2.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
        self.h2 ^= k2;
        self.h2 = self.h2.rotate_left(31).wrapping_add(self.h1).wrapping_mul(5).wrapping_add(0x3849_5ab5);
    }

    /// The full 128-bit hash of what was written.
    pub(crate) fn finish128(&self) -> u128 {
        let (mut h1, mut h2) = (self.h1, self.h2);
        if self.filled > 0 {
            let mut lo = [0u8; 8];
            let mut hi = [0u8; 8];
            let tail = &self.buf[..self.filled];
            let n = tail.len().min(8);
            lo[..n].copy_from_slice(&tail[..n]);
            if tail.len() > 8 {
                hi[..tail.len() - 8].copy_from_slice(&tail[8..]);
                let k2 = u64::from_le_bytes(hi).wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
                h2 ^= k2;
            }
            let k1 = u64::from_le_bytes(lo).wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
            h1 ^= k1;
        }
        h1 ^= self.len;
        h2 ^= self.len;
        h1 = h1.wrapping_add(h2);
        h2 = h2.wrapping_add(h1);
        h1 = fmix64(h1);
        h2 = fmix64(h2);
        h1 = h1.wrapping_add(h2);
        h2 = h2.wrapping_add(h1);
        (u128::from(h2) << 64) | u128::from(h1)
    }

    /// Feed a 128-bit hash (a memoised node's, [`memo_debug`]).
    pub(super) fn write_u128_hash(&mut self, v: u128) {
        self.write(&v.to_le_bytes());
    }
}

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        let h = self.finish128();
        (h as u64) ^ ((h >> 64) as u64).rotate_left(17)
    }
    fn write(&mut self, mut bytes: &[u8]) {
        self.len = self.len.wrapping_add(bytes.len() as u64);
        if self.filled > 0 {
            let take = (16 - self.filled).min(bytes.len());
            self.buf[self.filled..self.filled + take].copy_from_slice(&bytes[..take]);
            self.filled += take;
            bytes = &bytes[take..];
            if self.filled < 16 {
                return;
            }
            let b = self.buf;
            self.block(&b);
            self.filled = 0;
        }
        let (blocks, rest) = bytes.as_chunks::<16>();
        for b in blocks {
            self.block(b);
        }
        self.buf[..rest.len()].copy_from_slice(rest);
        self.filled = rest.len();
    }
}

impl std::fmt::Write for KeyHasher {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        Hasher::write(self, s.as_bytes());
        Ok(())
    }
}

/// Feed `v`'s `Debug` output (exact float formatting), then a separator.
pub(crate) fn hash_debug(h: &mut KeyHasher, v: &impl std::fmt::Debug) {
    use std::fmt::Write;
    let _ = write!(h, "{v:?}");
    Hasher::write_u8(h, 0xff);
}

/// The 128-bit hash of `v`'s `Debug` output alone.
pub(super) fn debug_hash(v: &impl std::fmt::Debug) -> u128 {
    let mut h = KeyHasher::new(0);
    hash_debug(&mut h, v);
    h.finish128()
}

/// Feed an evaluated property value as raw bytes (#4301 S1): the numeric kinds, which are
/// nearly all of them, as their bit patterns behind a tag (`Debug` prints a float's exact
/// value, so the two tell the same values apart: `-0.0` and `0.0` included); the structured
/// ones (paths, text, gradients, strings) still by their `Debug` output.
pub(super) fn hash_value(h: &mut KeyHasher, v: &Value) {
    let f = |h: &mut KeyHasher, tag: u8, xs: &[f64]| {
        h.write_u8(tag);
        for x in xs {
            h.write_u64(x.to_bits());
        }
    };
    match v {
        Value::Scalar(x) => f(h, 1, &[*x]),
        Value::Vec2(x) => f(h, 2, x),
        Value::Vec3(x) => f(h, 3, x),
        Value::Color(x) => f(h, 4, x),
        Value::Bool(b) => {
            h.write_u8(5);
            h.write_u8(u8::from(*b));
        }
        Value::Enum(i) => {
            h.write_u8(6);
            h.write_u32(*i);
        }
        Value::Layer(l) => {
            h.write_u8(7);
            match l {
                Some(id) => {
                    h.write_u8(1);
                    h.write_u64(*id);
                }
                None => h.write_u8(0),
            }
        }
        other => {
            h.write_u8(8);
            hash_debug(h, other);
        }
    }
}

/// What part of a node a memoised hash is of.
pub(super) type Tag = u64;

/// Memoised 128-bit hashes of parts of shared, immutable project nodes (`Arc<Layer>`,
/// `Arc<Comp>`), keyed by the node's address and held with a [`Weak`] to it (#4301 S1: per-node
/// hashes, memoised against the project revision). An edit never changes a node in place while
/// the memo holds a `Weak` to it — `Arc::make_mut` then moves the node to a new allocation and
/// `Arc::get_mut` refuses — so a live entry at the same address is the same, unchanged node, and
/// an edited node is a new address: its hash is made again on its first key. Nodes no longer in
/// any project are dropped from the memo as it grows.
pub(super) struct Memo<T> {
    map: Mutex<HashMap<(usize, Tag), (Weak<T>, u128)>>,
}

/// Entries kept before dead ones are swept out.
const MEMO_SWEEP_AT: usize = 1 << 16;

impl<T> Memo<T> {
    pub(super) fn new() -> Memo<T> {
        Memo { map: Mutex::new(HashMap::new()) }
    }

    /// The memoised hash of part `tag` of `node`, else `make()`, remembered.
    pub(super) fn get_or(&self, node: &Arc<T>, tag: Tag, make: impl FnOnce() -> u128) -> u128 {
        let at = (Arc::as_ptr(node) as usize, tag);
        if let Ok(m) = self.map.lock()
            && let Some((w, h)) = m.get(&at)
            && w.strong_count() > 0
            && std::ptr::eq(w.as_ptr(), Arc::as_ptr(node))
        {
            return *h;
        }
        // (made with the lock released: hashing a large node takes a while)
        let h = make();
        if let Ok(mut m) = self.map.lock() {
            if m.len() >= MEMO_SWEEP_AT {
                m.retain(|_, (w, _)| w.strong_count() > 0);
            }
            m.insert(at, (Arc::downgrade(node), h));
        }
        h
    }
}

pub(super) static LAYERS: std::sync::LazyLock<Memo<effectcraft_project::Layer>> = std::sync::LazyLock::new(Memo::new);
pub(super) static COMPS: std::sync::LazyLock<Memo<effectcraft_project::Comp>> = std::sync::LazyLock::new(Memo::new);

/// The `Arc` among `layers` that holds `layer` itself (not a copy of it), if any.
pub(super) fn arc_of<'l>(layers: &'l effectcraft_project::Layers, layer: &effectcraft_project::Layer) -> Option<&'l Arc<effectcraft_project::Layer>> {
    layers.as_arcs().iter().find(|a| std::ptr::eq(Arc::as_ptr(a), layer))
}

/// The memoised hash `make` makes of a part of `layer` (`tag` names the part), where `layer`
/// is found among `layers`; a copy of a layer, which no `Arc` holds, is hashed every time.
pub(super) fn layer_memo(layers: &effectcraft_project::Layers, layer: &effectcraft_project::Layer, tag: Tag, make: impl FnOnce() -> u128) -> u128 {
    match arc_of(layers, layer) {
        Some(arc) => LAYERS.get_or(arc, tag, make),
        None => make(),
    }
}

/// The memoised hash of `layer`'s whole `Debug` output (see [`layer_memo`]).
pub(super) fn layer_whole(layers: &effectcraft_project::Layers, layer: &effectcraft_project::Layer) -> u128 {
    layer_memo(layers, layer, u64::MAX, || debug_hash(layer))
}

/// The memoised hash of a comp's whole `Debug` output.
pub(super) fn comp_whole(comp: &Arc<effectcraft_project::Comp>) -> u128 {
    COMPS.get_or(comp, 0, || debug_hash(&**comp))
}

/// Whether a comp's own layers draw the same at every time it covers (#4301 S2, remembered per
/// comp like its hash): no keyframes or expressions anywhere in a layer, no effect or source
/// that reads the clock (`time_dependent`), no paint strokes (they come and go with their
/// spans), and every layer on from the comp's start to its end. What the layers draw (nested
/// comps, footage) is checked by the caller.
pub(super) fn static_comp(comp: &Arc<effectcraft_project::Comp>) -> bool {
    use effectcraft_project::{Node, PropGroup};
    fn animated(g: &PropGroup) -> bool {
        g.children.iter().any(|c| match c {
            Node::Prop(p) => !p.keys.is_empty() || p.has_expression(),
            Node::Group(sub) => animated(sub),
        })
    }
    COMPS.get_or(comp, 1, || {
        let still = comp.layers.iter().all(|l| {
            !animated(&l.props)
                && !super::time_dependent(l, true)
                && !l.effects().is_some_and(|fx| fx.groups().any(effectcraft_effects::paint::is_paint))
                && l.in_point <= effectcraft_time::Tick::ZERO
                && l.out_point >= comp.duration
        });
        u128::from(still)
    }) == 1
}

#[cfg(test)]
mod tests {
    use std::hash::Hasher;

    use super::{KeyHasher, hash_value};
    use effectcraft_keyframe::Value;

    /// The hash does not depend on how the bytes were split into writes, and any changed byte
    /// changes it.
    #[test]
    fn a_streamed_hash_is_the_hash_of_its_bytes() {
        let bytes: Vec<u8> = (0..77u8).map(|i| i.wrapping_mul(37)).collect();
        let whole = {
            let mut h = KeyHasher::new(5);
            h.write(&bytes);
            h.finish128()
        };
        for step in [1, 3, 7, 16, 17] {
            let mut h = KeyHasher::new(5);
            for c in bytes.chunks(step) {
                h.write(c);
            }
            assert_eq!(h.finish128(), whole, "in writes of {step}");
        }
        for i in [0, 15, 16, 76] {
            let mut other = bytes.clone();
            other[i] ^= 1;
            let mut h = KeyHasher::new(5);
            h.write(&other);
            assert_ne!(h.finish128(), whole, "byte {i}");
        }
        let mut longer = KeyHasher::new(5);
        longer.write(&bytes);
        longer.write(&[0]);
        assert_ne!(longer.finish128(), whole, "a trailing zero");
    }

    /// Values are told apart by their bits and kinds, not by how they print.
    #[test]
    fn values_hash_by_kind_and_bits() {
        let h = |v: &Value| {
            let mut h = KeyHasher::new(0);
            hash_value(&mut h, v);
            h.finish128()
        };
        assert_eq!(h(&Value::Scalar(0.1 + 0.2)), h(&Value::Scalar(0.1 + 0.2)));
        assert_ne!(h(&Value::Scalar(0.1 + 0.2)), h(&Value::Scalar(0.3)));
        assert_ne!(h(&Value::Scalar(0.0)), h(&Value::Scalar(-0.0)));
        assert_ne!(h(&Value::Scalar(1.0)), h(&Value::Enum(1)));
        assert_ne!(h(&Value::Vec2([1.0, 2.0])), h(&Value::Vec3([1.0, 2.0, 0.0])));
        assert_ne!(h(&Value::Layer(None)), h(&Value::Layer(Some(0))));
        assert_ne!(h(&Value::Str("a".into())), h(&Value::Str("b".into())));
    }
}
