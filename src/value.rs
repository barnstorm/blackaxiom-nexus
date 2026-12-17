use crate::shared::Shared;
use crate::text::Text;
use std::collections::BTreeMap;

/// Typed value. "Absent" is represented by a missing map key / `Option::None`; the
/// remaining three distinct non-values are `Null`, `Unknown` and `Bool(false)`.
/// Floating-point numbers are intentionally unsupported: deterministic domain
/// quantities are integers or fixed-point integers (default scale 1000).
///
/// A map is shared by its copies until one of them is written ([`Shared`]), so passing a value on costs the same
/// whatever it says. It reads as the `BTreeMap` it holds; one is made of a `BTreeMap` by `into`, or collected. Its text
/// and the names in its maps are [`Text`]: they read as `str`, and are made of one by `into`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Value {
    Null,
    Unknown,
    Bool(bool),
    Int(i64),
    Str(Text),
    List(Vec<Value>),
    Map(Shared<BTreeMap<Text, Value>>),
}

/// Default fixed-point scale: 1000 represents 1.0.
pub const FIXED_SCALE: i64 = 1000;

impl Value {
    pub fn map<I: IntoIterator<Item = (&'static str, Value)>>(pairs: I) -> Value {
        Value::Map(pairs.into_iter().map(|(k, v)| (k.into(), v)).collect())
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Map(m) => m.get(key),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        if let Value::Int(i) = self { Some(*i) } else { None }
    }

    pub fn as_str(&self) -> Option<&str> {
        if let Value::Str(s) = self { Some(s) } else { None }
    }

    pub fn as_bool(&self) -> Option<bool> {
        if let Value::Bool(b) = self { Some(*b) } else { None }
    }

    pub fn as_list(&self) -> Option<&[Value]> {
        if let Value::List(l) = self { Some(l) } else { None }
    }

    pub fn as_map(&self) -> Option<&BTreeMap<Text, Value>> {
        if let Value::Map(m) = self { Some(m) } else { None }
    }
}

impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Value::Int(v)
    }
}
impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Value::Bool(v)
    }
}
impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Value::Str(v.into())
    }
}
impl From<String> for Value {
    fn from(v: String) -> Self {
        Value::Str(v.into())
    }
}
impl From<&String> for Value {
    fn from(v: &String) -> Self {
        Value::Str(v.into())
    }
}
impl From<Text> for Value {
    fn from(v: Text) -> Self {
        Value::Str(v)
    }
}
impl From<BTreeMap<Text, Value>> for Value {
    fn from(v: BTreeMap<Text, Value>) -> Self {
        Value::Map(v.into())
    }
}
impl From<Vec<Value>> for Value {
    fn from(v: Vec<Value>) -> Self {
        Value::List(v)
    }
}
