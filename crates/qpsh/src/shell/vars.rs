//! Shell variables: scalars, indexed arrays and associative arrays.

use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Debug)]
pub enum Value {
    Str(String),
    Arr(BTreeMap<i64, String>),
    Assoc(BTreeMap<String, String>),
}

impl Value {
    /// Scalar view: arrays yield element 0 (bash semantics).
    pub fn scalar(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            Value::Arr(a) => a.get(&0).map(|s| s.as_str()),
            Value::Assoc(m) => m.get("0").map(|s| s.as_str()),
        }
    }

    pub fn elements(&self) -> Vec<String> {
        match self {
            Value::Str(s) => vec![s.clone()],
            Value::Arr(a) => a.values().cloned().collect(),
            Value::Assoc(m) => assoc_order(m).into_iter().map(|(_, v)| v.clone()).collect(),
        }
    }

    pub fn keys(&self) -> Vec<String> {
        match self {
            Value::Str(_) => vec!["0".into()],
            Value::Arr(a) => a.keys().map(|k| k.to_string()).collect(),
            Value::Assoc(m) => assoc_order(m).into_iter().map(|(k, _)| k.clone()).collect(),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Value::Str(_) => 1,
            Value::Arr(a) => a.len(),
            Value::Assoc(m) => m.len(),
        }
    }
}

/// Which place of its hash tables bash puts a key in (FNV-1), before it is cut to their size.
pub fn bash_hash(s: &str) -> u64 {
    s.bytes().fold(2166136261u32, |h, b| h.wrapping_mul(16777619) ^ b as u32) as u64
}

/// An associative array's entries in bash's order. bash keeps them in a
/// hash table (FNV-1 hash, 1024 buckets, four times as many once there
/// are twice as many entries) and lists them bucket by bucket; scripts
/// see that order in ${!a[@]}, ${a[@]} and declare -p.
pub fn assoc_order(m: &BTreeMap<String, String>) -> Vec<(&String, &String)> {
    let mut nb: u64 = 1024;
    while m.len() as u64 >= nb * 2 {
        nb *= 4;
    }
    // (bucket, position) pairs sorted: small and cache-friendly; keys keep
    // their order within a bucket.
    let entries: Vec<(&String, &String)> = m.iter().collect();
    let mut order: Vec<(u32, u32)> = entries.iter().enumerate().map(|(i, (k, _))| ((bash_hash(k) & (nb - 1)) as u32, i as u32)).collect();
    order.sort_unstable();
    order.into_iter().map(|(_, i)| entries[i as usize]).collect()
}

/// `s` starts with a `[`: where the `]` for it is. Others may be in between,
/// in pairs, in quotes or after a backslash.
pub fn subscript_end(s: &str) -> Option<usize> {
    let (mut depth, mut quote, mut skip) = (0, None, false);
    for (i, c) in s.char_indices() {
        match (skip, quote, c) {
            (true, ..) => skip = false,
            (_, q, '\\') if q != Some('\'') => skip = true,
            (_, Some(q), _) => quote = Some(q).filter(|q| *q != c),
            (_, None, '\'' | '"') => quote = Some(c),
            (_, None, '[') => depth += 1,
            (_, None, ']') => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// `NAME[KEY]` as its two parts.
pub fn split_element(s: &str) -> Option<(&str, &str)> {
    let i = s.find('[')?;
    let end = subscript_end(&s[i..])?;
    (end > 1 && i + end + 1 == s.len()).then(|| (&s[..i], &s[i + 1..i + end]))
}

#[derive(Clone, Debug)]
pub struct Var {
    pub value: Option<Value>,
    pub exported: bool,
    pub readonly: bool,
    pub integer: bool,
    /// What -u, -l or -c makes of each value.
    pub case: Option<Case>,
    /// `declare -n`: the value names another variable (or `arr[i]`).
    pub nameref: bool,
    /// `declare -a x` without a value: an array, but still unset
    /// (declare -p shows no value).
    pub declared_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Case {
    Upper,
    Lower,
    /// The first letter upper, the others lower (`declare -c`).
    Capital,
}

impl Case {
    pub fn apply(self, s: &str) -> String {
        match self {
            Case::Upper => qcore::upper(s),
            Case::Lower => qcore::lower(s),
            Case::Capital => {
                let first = s.chars().next().map_or(0, char::len_utf8);
                qcore::upper(&s[..first]) + &qcore::lower(&s[first..])
            }
        }
    }
}

impl Var {
    pub fn new(v: impl Into<String>) -> Var {
        Var { value: Some(Value::Str(v.into())), exported: false, readonly: false, integer: false, case: None, nameref: false, declared_only: false }
    }
    /// A declared variable without a value.
    pub fn none() -> Var {
        Var { value: None, exported: false, readonly: false, integer: false, case: None, nameref: false, declared_only: false }
    }
    pub fn exported(v: impl Into<String>) -> Var {
        Var { exported: true, ..Var::new(v) }
    }
    pub fn is_set(&self) -> bool {
        self.value.is_some()
    }
}

/// A quick hash for names. (Not for what comes from outside, such as the keys
/// of an array: somebody could choose those to be slow.)
#[derive(Default, Clone, Copy)]
pub struct NameHash(u64);

impl std::hash::Hasher for NameHash {
    #[inline]
    fn write(&mut self, b: &[u8]) {
        let mut add = |w: u64| self.0 = (self.0.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
        let (words, rest) = b.as_chunks::<8>();
        words.iter().for_each(|w| add(u64::from_le_bytes(*w)));
        if !rest.is_empty() {
            add(rest.iter().fold(rest.len() as u64, |v, &c| v << 8 | u64::from(c)));
        }
    }
    #[inline]
    fn write_u8(&mut self, _: u8) {
        // (The end of a string.)
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0.rotate_left(26)
    }
}

pub type Names<T> = HashMap<String, T, std::hash::BuildHasherDefault<NameHash>>;
pub type VarMap = Names<Var>;
