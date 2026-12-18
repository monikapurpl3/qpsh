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
            Value::Assoc(m) => m.values().cloned().collect(),
        }
    }

    pub fn keys(&self) -> Vec<String> {
        match self {
            Value::Str(_) => vec!["0".into()],
            Value::Arr(a) => a.keys().map(|k| k.to_string()).collect(),
            Value::Assoc(m) => m.keys().cloned().collect(),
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

#[derive(Clone, Debug)]
pub struct Var {
    pub value: Option<Value>,
    pub exported: bool,
    pub readonly: bool,
    pub integer: bool,
    /// Some(true) = uppercase on assignment, Some(false) = lowercase.
    pub case: Option<bool>,
    /// `declare -n`: the value names another variable (or `arr[i]`).
    pub nameref: bool,
}

impl Var {
    pub fn new(v: impl Into<String>) -> Var {
        Var { value: Some(Value::Str(v.into())), exported: false, readonly: false, integer: false, case: None, nameref: false }
    }
    /// A declared variable without a value.
    pub fn none() -> Var {
        Var { value: None, exported: false, readonly: false, integer: false, case: None, nameref: false }
    }
    pub fn exported(v: impl Into<String>) -> Var {
        Var { exported: true, ..Var::new(v) }
    }
    pub fn is_set(&self) -> bool {
        self.value.is_some()
    }
}

pub type VarMap = HashMap<String, Var>;
