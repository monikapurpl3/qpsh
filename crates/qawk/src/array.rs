//! Associative arrays: hash map keyed by byte strings (short keys stored
//! inline), iterated in insertion order.

use crate::util::FxMap;
use crate::value::{Str, Value};
use std::borrow::Borrow;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

const INLINE: usize = 22;

#[derive(Clone)]
pub enum Key {
    Inline(u8, [u8; INLINE]),
    Heap(Rc<[u8]>),
}

impl Key {
    #[inline]
    fn new(k: &[u8]) -> Key {
        if k.len() <= INLINE {
            let mut b = [0u8; INLINE];
            b[..k.len()].copy_from_slice(k);
            Key::Inline(k.len() as u8, b)
        } else {
            Key::Heap(Rc::from(k))
        }
    }
    #[inline]
    fn bytes(&self) -> &[u8] {
        match self {
            Key::Inline(n, b) => &b[..*n as usize],
            Key::Heap(r) => r,
        }
    }
    fn to_str(&self) -> Str {
        match self {
            Key::Heap(r) => r.clone(),
            k => Rc::from(k.bytes()),
        }
    }
}

impl Borrow<[u8]> for Key {
    #[inline]
    fn borrow(&self) -> &[u8] {
        self.bytes()
    }
}

impl Hash for Key {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.bytes().hash(state)
    }
}

impl PartialEq for Key {
    #[inline]
    fn eq(&self, o: &Key) -> bool {
        self.bytes() == o.bytes()
    }
}

impl Eq for Key {}

#[derive(Default)]
pub struct Array {
    map: FxMap<Key, (Value, u64)>,
    seq: u64,
}

impl Array {
    pub fn new() -> Array {
        Array::default()
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.map.len()
    }
    #[inline]
    pub fn get(&self, k: &[u8]) -> Option<&Value> {
        self.map.get(k).map(|e| &e.0)
    }
    #[inline]
    pub fn contains(&self, k: &[u8]) -> bool {
        self.map.contains_key(k)
    }
    /// Get the element, creating it (uninitialized) if missing.
    #[inline]
    pub fn get_mut(&mut self, k: &[u8]) -> &mut Value {
        let seq = self.seq;
        if k.len() <= INLINE {
            let e = self.map.entry(Key::new(k)).or_insert_with(|| (Value::Uninit, seq));
            if e.1 == seq {
                self.seq += 1;
            }
            return &mut e.0;
        }
        if !self.map.contains_key(k) {
            self.map.insert(Key::new(k), (Value::Uninit, seq));
            self.seq += 1;
        }
        match self.map.get_mut(k) {
            Some(e) => &mut e.0,
            None => unreachable!(),
        }
    }
    #[inline]
    pub fn set(&mut self, k: &[u8], v: Value) {
        *self.get_mut(k) = v;
    }
    pub fn remove(&mut self, k: &[u8]) {
        self.map.remove(k);
    }
    pub fn clear(&mut self) {
        self.map.clear();
    }
    fn ordered(&self) -> Vec<(&Key, &Value)> {
        let mut v: Vec<(u64, &Key, &Value)> = self.map.iter().map(|(k, (val, s))| (*s, k, val)).collect();
        v.sort_unstable_by_key(|e| e.0);
        v.into_iter().map(|(_, k, val)| (k, val)).collect()
    }
    /// Snapshot of keys in insertion order.
    pub fn keys(&self) -> Vec<Str> {
        self.ordered().into_iter().map(|(k, _)| k.to_str()).collect()
    }
    /// (key, value) pairs in insertion order.
    pub fn entries(&self) -> Vec<(Str, Value)> {
        self.ordered().into_iter().map(|(k, v)| (k.to_str(), v.clone())).collect()
    }
}
