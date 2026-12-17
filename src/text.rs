//! The text a [`Value`](crate::Value) holds: a name, an id, a status.
//!
//! Nearly every text in a value is short, and values are copied far more often than they are made, so a short text is
//! held in place and a longer one is shared by its copies: neither is written out again when it is copied. It reads as
//! a `str` and never changes; another text is made of another `str`.

use std::borrow::Borrow;
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::path::Path;
use std::sync::Arc;

/// The longest text held in place, in bytes: what makes a `Text` the size of a `String`.
const IN_PLACE: usize = 22;

#[derive(Clone)]
pub struct Text(Held);

#[derive(Clone)]
enum Held {
    /// How many of the bytes are the text.
    InPlace(u8, [u8; IN_PLACE]),
    Shared(Arc<str>),
}

impl Text {
    pub fn as_str(&self) -> &str {
        match &self.0 {
            // SAFETY: `From<&str>` is the one place that makes an `InPlace`, and nothing writes one afterwards: its first
            // `len` bytes are those of a whole `str` of that length.
            Held::InPlace(len, bytes) => unsafe { std::str::from_utf8_unchecked(&bytes[..usize::from(*len)]) },
            Held::Shared(text) => text,
        }
    }

    /// The text the parts make one after the other, as `format!` would write it, without a `String` in between when it
    /// is not a long one.
    pub fn joined(parts: &[&str]) -> Text {
        let mut room = [0; 128];
        let mut len = 0;
        for part in parts {
            match room.get_mut(len..len + part.len()) {
                Some(place) => place.copy_from_slice(part.as_bytes()),
                None => return parts.concat().into(),
            }
            len += part.len();
        }
        std::str::from_utf8(&room[..len]).expect("whole texts one after the other").into()
    }

    /// As `str::to_string`, without going through a formatter.
    #[allow(clippy::inherent_to_string_shadow_display)]
    pub fn to_string(&self) -> String {
        self.as_str().to_owned()
    }
}

impl From<&str> for Text {
    fn from(text: &str) -> Self {
        if text.len() > IN_PLACE {
            return Text(Held::Shared(text.into()));
        }
        let mut bytes = [0; IN_PLACE];
        bytes[..text.len()].copy_from_slice(text.as_bytes());
        Text(Held::InPlace(text.len() as u8, bytes))
    }
}

impl From<&&str> for Text {
    fn from(text: &&str) -> Self {
        (*text).into()
    }
}

impl From<String> for Text {
    fn from(text: String) -> Self {
        text.as_str().into()
    }
}

impl From<&String> for Text {
    fn from(text: &String) -> Self {
        text.as_str().into()
    }
}

impl From<&Text> for Text {
    fn from(text: &Text) -> Self {
        text.clone()
    }
}

impl From<Text> for String {
    fn from(text: Text) -> Self {
        text.to_string()
    }
}

impl From<&Text> for String {
    fn from(text: &Text) -> Self {
        text.to_string()
    }
}

impl Default for Text {
    fn default() -> Self {
        "".into()
    }
}

impl Deref for Text {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for Text {
    fn as_ref(&self) -> &str {
        self
    }
}

/// A name may be a file's, as a `String` may.
impl AsRef<Path> for Text {
    fn as_ref(&self) -> &Path {
        Path::new(self.as_str())
    }
}

impl Borrow<str> for Text {
    fn borrow(&self) -> &str {
        self
    }
}

impl PartialEq for Text {
    fn eq(&self, other: &Text) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for Text {}

impl PartialOrd for Text {
    fn partial_cmp(&self, other: &Text) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Text {
    fn cmp(&self, other: &Text) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl Hash for Text {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state)
    }
}

macro_rules! equal_to {
    ($($other:ty),*) => {$(
        impl PartialEq<$other> for Text {
            fn eq(&self, other: &$other) -> bool {
                let other: &str = other.as_ref();
                self.as_str() == other
            }
        }

        impl PartialEq<Text> for $other {
            fn eq(&self, other: &Text) -> bool {
                other == self
            }
        }
    )*};
}

equal_to!(str, &str, String);

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.as_str(), f)
    }
}

impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, HashSet};

    /// Texts of every length around the one where a text stops being held in place, whole letters of one to four bytes
    /// on either side of it.
    fn texts() -> Vec<String> {
        let mut out = vec![String::new()];
        for letter in ["a", "é", "語", "🜂"] {
            for n in 1..=30 {
                out.push(letter.repeat(n));
                out.push(format!("{}z", letter.repeat(n)));
            }
        }
        out.sort();
        out.dedup();
        out
    }

    #[test]
    fn a_text_is_the_text_it_was_made_of() {
        for said in texts() {
            for text in [Text::from(said.as_str()), Text::from(said.clone()), Text::from(&said), Text::from(&said).clone()] {
                assert_eq!(text.as_str(), said);
                assert_eq!((text.len(), text.to_string(), String::from(&text)), (said.len(), said.clone(), said.clone()));
                assert_eq!((format!("{text}"), format!("{text:?}"), format!("{text:>40}")), (format!("{said}"), format!("{said:?}"), format!("{said:>40}")));
                assert_eq!(matches!(text.0, Held::InPlace(..)), said.len() <= IN_PLACE, "{said}");
            }
        }
        assert_eq!(std::mem::size_of::<Text>(), std::mem::size_of::<String>());
    }

    #[test]
    fn joined_texts_are_what_they_say_one_after_the_other() {
        for (n, a) in texts().iter().enumerate() {
            let long = "語".repeat(n % 60);
            assert_eq!(Text::joined(&[a, ".", &long, "", a]), format!("{a}.{long}{a}"));
        }
        assert_eq!((Text::joined(&[]), Text::joined(&["", ""])), (Text::default(), "".into()));
    }

    /// Order, equality and hash are those of the `str`: a map keyed by texts is found by a `str`, in the same order.
    #[test]
    fn texts_stand_in_the_order_of_what_they_say() {
        let said = texts();
        for a in &said {
            for b in &said {
                let (x, y) = (Text::from(a), Text::from(b));
                assert_eq!((x.cmp(&y), x == y, x == **b, *a == y), (a.cmp(b), a == b, a == b, a == b), "{a} {b}");
            }
        }
        let map: BTreeMap<Text, usize> = said.iter().enumerate().map(|(i, s)| (s.into(), i)).collect();
        assert!(map.keys().zip(&said).all(|(text, s)| text == s) && map.len() == said.len());
        let set: HashSet<Text> = said.iter().map(Text::from).collect();
        assert!(said.iter().all(|s| map.contains_key(s.as_str()) && set.contains(s.as_str())));
        assert!(!map.contains_key("b") && !set.contains("b"));
    }
}
