//! Texture pixels of Advanced 3D scenes, shared between scenes.
//!
//! Every motion-blur sub-sample and every frame builds its own [`Scene`](super::Scene), but
//! their textures are mostly the same pixels: a model's maps never change, and a still layer's
//! buffer comes from the layer cache. Converting and copying them per scene costs more than
//! drawing it (a 5800 × 4000 map is 370 MB as float RGBA). So a scene holds [`Texels`]: a
//! shared, converted-once array with an identity, which an accelerator also uses to keep its
//! uploaded copy.

use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use effectcraft_model as model;

/// The linear straight RGBA pixels of one texture. Clones share them.
#[derive(Clone, Debug)]
pub struct Texels {
    id: u64,
    data: Data,
}

#[derive(Clone, Debug)]
enum Data {
    Own(Arc<Vec<[f32; 4]>>),
    /// A model's texture as stored, when it needs no conversion.
    Model(Arc<model::Texture>),
}

impl Texels {
    fn new(data: Data) -> Texels {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Texels { id: NEXT.fetch_add(1, Ordering::Relaxed), data }
    }

    /// A model's texture as it is, without a copy.
    pub(crate) fn model(t: &Arc<model::Texture>) -> Texels {
        Texels::new(Data::Model(t.clone()))
    }

    /// Identifies these pixels for as long as the process runs: clones share it, and no other
    /// pixels ever get it.
    pub fn id(&self) -> u64 {
        self.id
    }
}

impl From<Vec<[f32; 4]>> for Texels {
    fn from(data: Vec<[f32; 4]>) -> Texels {
        Texels::new(Data::Own(Arc::new(data)))
    }
}

impl Deref for Texels {
    type Target = [[f32; 4]];
    fn deref(&self) -> &[[f32; 4]] {
        match &self.data {
            Data::Own(d) => d,
            Data::Model(t) => &t.data,
        }
    }
}

/// What [`Shared`] keeps: each source, what distinguishes its conversions, and the value.
type Entry<S, K, V> = (Weak<S>, K, Arc<OnceLock<V>>);

/// Values derived from a shared source (by `Arc` identity) and a key, kept while the source
/// lives. Threads that need the same value at once compute it once.
pub(crate) struct Shared<S, K, V>(Mutex<Vec<Entry<S, K, V>>>);

impl<S, K: PartialEq, V: Clone> Shared<S, K, V> {
    pub const fn new() -> Self {
        Shared(Mutex::new(Vec::new()))
    }

    pub fn get(&self, source: &Arc<S>, key: K, make: impl FnOnce() -> V) -> V {
        let slot = {
            let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            // A `Weak` keeps its address taken, so a dead entry can't be mistaken for a new source.
            entries.retain(|(s, ..)| s.strong_count() > 0);
            match entries.iter().find(|(s, k, _)| std::ptr::eq(s.as_ptr(), Arc::as_ptr(source)) && *k == key) {
                Some((.., v)) => v.clone(),
                None => {
                    let v = Arc::new(OnceLock::new());
                    entries.push((Arc::downgrade(source), key, v.clone()));
                    v
                }
            }
        };
        slot.get_or_init(make).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_values_last_as_long_as_their_source() {
        let shared: Shared<u32, bool, Texels> = Shared::new();
        let pixel = |v: f32| Texels::from(vec![[v; 4]]);
        let a = Arc::new(1);
        let first = shared.get(&a, false, || pixel(1.0));
        assert_eq!(shared.get(&a, false, || pixel(2.0)).id(), first.id(), "converted once");
        assert_ne!(shared.get(&a, true, || pixel(3.0)).id(), first.id(), "another conversion of the same source");
        assert_ne!(shared.get(&Arc::new(1), false, || pixel(4.0)).id(), first.id(), "an equal source is another source");
        drop(a);
        shared.get(&Arc::new(2), false, || pixel(5.0));
        assert_eq!(shared.0.lock().unwrap().len(), 1, "a dead source's values are dropped");
        assert_eq!(first[0], [1.0; 4], "a scene keeps the pixels it holds");
    }
}
