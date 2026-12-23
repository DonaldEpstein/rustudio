//! A DOM's instances by referent. Copies of a DOM share one table and each
//! keeps what it changed since beside it.
//!
//! With a table of its own, the first write to a copy copied every instance:
//! a fifth of a second for a place of 700 000, on the thread that wrote, and
//! Play makes several copies.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::iter::FromIterator;
use std::sync::Arc;

use ahash::AHashMap;
use rbx_types::Ref;
use ustr::Ustr;

use crate::instance::Instance;
use crate::props::PropMap;

/// Fast non-cryptographic hasher tuned for 128-bit `rbx_types::Ref` keys.
/// On `wasm32` (no hardware AES-NI), `ahash` falls back to slower multi-round
/// software mixing; `Ref` values are already unique 128-bit IDs, so folding
/// high/low halves with a single 64-bit golden-ratio multiply gives strong
/// hash distribution at a fraction of the cost.
#[derive(Default)]
struct RefHasher(u64);

impl Hasher for RefHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        let mut chunks = bytes.chunks_exact(8);
        for c in &mut chunks {
            let v = u64::from_ne_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
            h = (h.rotate_left(5) ^ v).wrapping_mul(0x517cc1b727220a95);
        }
        for &b in chunks.remainder() {
            h = (h.rotate_left(5) ^ (b as u64)).wrapping_mul(0x517cc1b727220a95);
        }
        self.0 = h;
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.0 = (self.0.rotate_left(5) ^ (i as u64)).wrapping_mul(0x517cc1b727220a95);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517cc1b727220a95);
    }

    #[inline]
    fn write_u128(&mut self, i: u128) {
        let lo = i as u64;
        let hi = (i >> 64) as u64;
        self.0 = (self.0 ^ lo ^ hi.rotate_left(32)).wrapping_mul(0x517cc1b727220a95);
    }
}

type RefMap<V> = HashMap<Ref, V, BuildHasherDefault<RefHasher>>;

/// Changes few enough to go into the table at once, when nobody shares it
/// any more.
const MERGE_AT_ONCE: usize = 4096;
/// Inserted instances remembered one by one for `with_own_props`.
const MAX_OWN: usize = 4096;

#[derive(Debug, Clone)]
pub(crate) struct Instances {
    table: Arc<RefMap<Instance>>,
    /// What differs from a table other copies read too: an instance as it is
    /// in this one, None for one that is gone. Over the table for every read.
    changed: RefMap<Option<Instance>>,
    len: usize,
    /// The instances put in with properties of their own
    /// (`WeakDom::share_properties`). None: too many to name.
    own_props: Option<Vec<Ref>>,
}

impl Default for Instances {
    fn default() -> Self {
        Instances { table: Arc::default(), changed: RefMap::default(), len: 0, own_props: Some(Vec::new()) }
    }
}

impl Instances {
    #[inline]
    pub(crate) fn get(&self, r: &Ref) -> Option<&Instance> {
        if !self.changed.is_empty() {
            if let Some(changed) = self.changed.get(r) {
                return changed.as_ref();
            }
        }
        self.table.get(r)
    }

    #[inline]
    pub(crate) fn contains_key(&self, r: &Ref) -> bool {
        self.get(r).is_some()
    }

    /// Whether `r` is to be written to in the table: no other copy reads it,
    /// and `r` is not among what changed.
    #[inline]
    fn is_in_place(&mut self, r: &Ref) -> bool {
        Arc::strong_count(&self.table) == 1 && (self.changed.is_empty() || self.merge() || !self.changed.contains_key(r))
    }

    /// The table is this copy's alone again: what it changed goes in, unless
    /// that is a lot for one write.
    #[cold]
    fn merge(&mut self) -> bool {
        if self.changed.len() > MERGE_AT_ONCE {
            return false;
        }
        let Some(table) = Arc::get_mut(&mut self.table) else { return false };
        for (r, instance) in self.changed.drain() {
            match instance {
                Some(instance) => table.insert(r, instance),
                None => table.remove(&r),
            };
        }
        true
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, r: &Ref) -> Option<&mut Instance> {
        if self.is_in_place(r) {
            return Arc::get_mut(&mut self.table)?.get_mut(r);
        }
        if !self.changed.contains_key(r) {
            let copy = self.table.get(r)?.clone();
            self.changed.insert(*r, Some(copy));
        }
        self.changed.get_mut(r)?.as_mut()
    }

    #[inline]
    pub(crate) fn insert(&mut self, r: Ref, instance: Instance) {
        if !instance.properties.is_shared() {
            match &mut self.own_props {
                Some(own) if own.len() < MAX_OWN => own.push(r),
                own => *own = None,
            }
        }
        let is_new = if self.is_in_place(&r) {
            Arc::make_mut(&mut self.table).insert(r, instance).is_none()
        } else {
            let is_new = !self.contains_key(&r);
            self.changed.insert(r, Some(instance));
            is_new
        };
        self.len += usize::from(is_new);
    }

    #[inline]
    pub(crate) fn remove(&mut self, r: &Ref) -> Option<Instance> {
        let removed = if self.is_in_place(r) {
            Arc::get_mut(&mut self.table)?.remove(r)?
        } else if let Some(shared) = self.table.get(r) {
            match self.changed.insert(*r, None) {
                Some(changed) => changed?,
                None => shared.clone(),
            }
        } else {
            self.changed.remove(r)??
        };
        self.len -= 1;
        Some(removed)
    }

    pub(crate) fn reserve(&mut self, additional: usize) {
        match Arc::get_mut(&mut self.table) {
            Some(table) => table.reserve(additional),
            None => self.changed.reserve(additional),
        }
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Whether both are copies nobody has written to since.
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.table, &other.table) && self.changed.is_empty() && other.changed.is_empty()
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = &Instance> {
        let kept = self.table.values().filter(move |i| !self.changed.contains_key(&i.referent));
        kept.chain(self.changed.values().flatten())
    }

    pub(crate) fn into_map(self) -> AHashMap<Ref, Instance> {
        let mut all: AHashMap<Ref, Instance> = Arc::unwrap_or_clone(self.table).into_iter().collect();
        for (r, changed) in self.changed {
            match changed {
                Some(instance) => all.insert(r, instance),
                None => all.remove(&r),
            };
        }
        all
    }

    /// Whether `with_own_props` has anything to look at.
    pub(crate) fn has_own_props(&self) -> bool {
        !self.own_props.as_ref().is_some_and(Vec::is_empty)
    }

    /// Runs `f` on the properties, each with its class, of the instances
    /// that came in with properties of their own since the last call.
    pub(crate) fn with_own_props(&mut self, f: impl FnOnce(Vec<(Ustr, &mut PropMap)>)) {
        let own = self.own_props.replace(Vec::new());
        if own.is_none() && self.changed.is_empty() {
            // (after a load: nearly all of them)
            if let Some(table) = Arc::get_mut(&mut self.table) {
                let own = table.values_mut().filter(|i| !i.properties.is_shared());
                return f(own.map(|i| (i.class, &mut i.properties)).collect());
            }
        }
        let mut own = own.unwrap_or_else(|| self.values().map(|i| i.referent).collect());
        own.sort_unstable_by_key(|r| crate::ref_order(*r));
        own.dedup();
        own.retain(|r| self.get(r).is_some_and(|i| !i.properties.is_shared()));
        let mut taken: Vec<(Ustr, PropMap)> = Vec::with_capacity(own.len());
        for r in &own {
            let i = self.get_mut(r).expect("it is in the DOM");
            taken.push((i.class, std::mem::take(&mut i.properties)));
        }
        f(taken.iter_mut().map(|(class, props)| (*class, props)).collect());
        for (r, (_, props)) in own.iter().zip(taken) {
            self.get_mut(r).expect("it is in the DOM").properties = props;
        }
    }
}

impl FromIterator<(Ref, Instance)> for Instances {
    fn from_iter<I: IntoIterator<Item = (Ref, Instance)>>(items: I) -> Self {
        let table: RefMap<Instance> = items.into_iter().collect();
        Instances { len: table.len(), table: Arc::new(table), own_props: None, changed: RefMap::default() }
    }
}
