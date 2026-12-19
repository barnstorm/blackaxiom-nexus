//! The label space: a number for every declared name, the same in every engine that loaded the same content.
//!
//! This is the first of the three things the engines share (the others are typed messages, [`crate::typed`], and the
//! hook and handle contract, [`crate::hook`]). A [`Label`] is what an engine keeps where the text of a name used to
//! be: in a table key, a compiled condition, a message header, a watcher key. The text is needed again only at an
//! edge: loading, saving, the state hash, and a message a game's script reads.
//!
//! # How the numbers are given
//!
//! - **Declared names** are numbered in the order of their text, from 0. They are every name the shared vocabulary
//!   declares ([`LabelSpace::from_vocabulary`]): each symbol's name, the names of its parameters and fields, and the
//!   values an enumeration lists. Two engines that loaded the same vocabulary hold the same declared names, so they
//!   hold the same numbers, in one process or in two. [`LabelSpace::declared_hash`] is the proof each can show the
//!   other.
//! - **Every other name** (an entity made in play, a name only one engine's content uses) is numbered after the
//!   declared ones, in the order it is first met. Engines in one process share one space ([`Labels`]), so these
//!   numbers agree too. Engines in separate processes agree on the declared names only, and send any other name as
//!   text (the wire form is text: NEXUS 5).
//!
//! # What an engine may rely on
//!
//! - A label never changes and is never given to a second name.
//! - Between two declared labels, the order of the numbers is the order of the text. Between any others it is not:
//!   canonical order (NEXUS 5, EDICT 6.2, 18) is the order of the text. [`LabelSpace::cmp_text`] gives it by
//!   comparing two numbers ([`LabelSpace::rank`]), so putting labels in canonical order reads no text.
//! - Looking a name up ([`LabelSpace::find`]) never adds it. Only [`LabelSpace::intern`] does: a query that names
//!   something unknown leaves the space as it was.

use crate::json;
use crate::value::Value;
use crate::vocabulary::Vocabulary;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::ops::Bound;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::{Arc, RwLock, RwLockReadGuard};

/// The number of a name. Four bytes, copied and compared as a number.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct Label(u32);

impl Label {
    /// No name: what a header slot holds when the message names nobody.
    pub const NONE: Label = Label(u32::MAX);
    /// The most labels a space holds: a hook key packs two labels into 62 bits ([`crate::hook::HookKey`]).
    pub const LIMIT: u32 = 1 << 31;

    pub fn index(self) -> usize {
        self.0 as usize
    }

    pub fn from_index(index: usize) -> Label {
        debug_assert!((index as u64) < u64::from(Label::LIMIT));
        Label(index as u32)
    }

    pub fn raw(self) -> u32 {
        self.0
    }

    pub fn from_raw(raw: u32) -> Label {
        Label(raw)
    }

    pub fn is_none(self) -> bool {
        self == Label::NONE
    }

    pub fn is_some(self) -> bool {
        self != Label::NONE
    }

    /// `Some(self)` unless it is [`Label::NONE`].
    pub fn some(self) -> Option<Label> {
        self.is_some().then_some(self)
    }
}

impl Default for Label {
    fn default() -> Self {
        Label::NONE
    }
}

impl fmt::Debug for Label {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_none() {
            f.write_str("Label(-)")
        } else {
            write!(f, "Label({})", self.0)
        }
    }
}

/// The table of names and their numbers.
#[derive(Clone, Debug, Default)]
pub struct LabelSpace {
    names: Vec<Arc<str>>,
    /// The names in the order of their text, each with its label: what gives a new name its rank.
    index: BTreeMap<Arc<str>, Label>,
    /// The label of each name, found by hashing the text: what a lookup at an edge costs.
    lookup: HashMap<Arc<str>, Label, BuildHasherDefault<TextHasher>>,
    /// For each label, a number that orders it among the others as its text does. The numbers leave room between
    /// neighbours, so a new name takes one without moving any other; they are given again, all of them, only when two
    /// neighbours have no room left between them.
    ranks: Vec<u64>,
    declared: u32,
    declared_hash: String,
}

/// The room left between two neighbouring ranks when they are given out afresh.
const RANK_GAP: u64 = 1 << 32;

impl LabelSpace {
    /// A space with no declared names: every name is numbered as it is first met. What an engine running alone on
    /// content with no symbols file starts from.
    pub fn new() -> LabelSpace {
        LabelSpace::declared(std::iter::empty::<&str>())
    }

    /// A space whose declared names are `names`, numbered in the order of their text. The same names give the same
    /// numbers, whatever order they are given in and however often one is repeated.
    pub fn declared<I, S>(names: I) -> LabelSpace
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut sorted: Vec<Arc<str>> = names.into_iter().map(|n| Arc::from(n.as_ref())).collect();
        sorted.sort_unstable();
        sorted.dedup();
        let mut hashed = String::new();
        for name in &sorted {
            json::write_str(name, &mut hashed);
            hashed.push('\n');
        }
        let index = sorted.iter().enumerate().map(|(i, n)| (n.clone(), Label::from_index(i))).collect();
        let lookup = sorted.iter().enumerate().map(|(i, n)| (n.clone(), Label::from_index(i))).collect();
        let ranks = (1..=sorted.len() as u64).map(|i| i * RANK_GAP).collect();
        LabelSpace { declared: sorted.len() as u32, declared_hash: json::sha256_hex(hashed.as_bytes()), names: sorted, index, lookup, ranks }
    }

    /// The space every engine that loaded `vocabulary` starts from. Declared: each symbol's name, the names of its
    /// parameters and fields, the names its definition refers to, and the values its `values` list gives.
    pub fn from_vocabulary(vocabulary: &Vocabulary) -> LabelSpace {
        LabelSpace::declared(vocabulary_names(vocabulary))
    }

    /// How many names are declared: the labels below this number.
    pub fn declared_len(&self) -> usize {
        self.declared as usize
    }

    /// One hash of the declared names. Two spaces with the same hash give every declared name the same number.
    pub fn declared_hash(&self) -> &str {
        &self.declared_hash
    }

    pub fn is_declared(&self, label: Label) -> bool {
        label.0 < self.declared
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// The label of `name`, when it has one. Adds nothing.
    pub fn find(&self, name: &str) -> Option<Label> {
        self.lookup.get(name).copied()
    }

    /// The label of `name`, given now if it had none.
    pub fn intern(&mut self, name: &str) -> Label {
        if let Some(label) = self.lookup.get(name) {
            return *label;
        }
        assert!((self.names.len() as u64) < u64::from(Label::LIMIT), "the label space is full");
        let label = Label::from_index(self.names.len());
        let name: Arc<str> = Arc::from(name);
        let rank = self.rank_between(&name);
        self.names.push(name.clone());
        self.lookup.insert(name.clone(), label);
        self.index.insert(name, label);
        match rank {
            Some(rank) => self.ranks.push(rank),
            None => {
                // No room between its neighbours: every rank is given again, with room.
                self.ranks.push(0);
                for (i, label) in self.index.values().enumerate() {
                    self.ranks[label.index()] = (i as u64 + 1) * RANK_GAP;
                }
            }
        }
        label
    }

    /// A rank for a name not yet held, between those of the names before and after it; none when they leave no room.
    fn rank_between(&self, name: &str) -> Option<u64> {
        let before = self.index.range::<str, _>((Bound::Unbounded, Bound::Excluded(name))).next_back().map_or(0, |(_, l)| self.ranks[l.index()]);
        match self.index.range::<str, _>((Bound::Excluded(name), Bound::Unbounded)).next() {
            None => before.checked_add(RANK_GAP),
            Some((_, after)) => {
                let after = self.ranks[after.index()];
                let middle = before + (after - before) / 2;
                (middle > before).then_some(middle)
            }
        }
    }

    /// A number that orders `label` among the others as its text orders it. It holds until the next name is added:
    /// compare ranks, and do not keep them.
    pub fn rank(&self, label: Label) -> u64 {
        self.ranks.get(label.index()).copied().unwrap_or(u64::MAX)
    }

    /// The text of `label`; empty for [`Label::NONE`] and for a number this space never gave.
    pub fn name(&self, label: Label) -> &str {
        self.names.get(label.index()).map_or("", |n| n)
    }

    /// The text of `label`, shared, when this space gave it.
    pub fn get(&self, label: Label) -> Option<&Arc<str>> {
        self.names.get(label.index())
    }

    /// Canonical order: the order of the text, found by comparing two numbers.
    pub fn cmp_text(&self, a: Label, b: Label) -> Ordering {
        self.rank(a).cmp(&self.rank(b))
    }

    /// Every name with its label, in the order of the text.
    pub fn in_text_order(&self) -> impl Iterator<Item = (&str, Label)> {
        self.index.iter().map(|(name, label)| (&**name, *label))
    }

    /// The names numbered after the declared ones, in the order they were given: what a checkpoint keeps so that a
    /// restored engine numbers them as before.
    pub fn undeclared(&self) -> impl Iterator<Item = &str> {
        self.names[self.declared as usize..].iter().map(|n| &**n)
    }
}

fn vocabulary_names(vocabulary: &Vocabulary) -> Vec<String> {
    let mut names = Vec::new();
    for symbol in vocabulary.symbols() {
        names.push(symbol.id.clone());
        names.extend(symbol.references().into_iter().map(|r| r.id));
        for list in ["parameters", "fields"] {
            for entry in symbol.definition.get(list).and_then(Value::as_list).unwrap_or(&[]) {
                if let Some(name) = entry.get("name").and_then(Value::as_str) {
                    names.push(name.to_string());
                }
            }
        }
        for value in symbol.definition.get("values").and_then(Value::as_list).unwrap_or(&[]) {
            if let Some(name) = value.as_str() {
                names.push(name.to_string());
            }
        }
    }
    names
}

/// One label space, held by every part of a composition that speaks labels. A copy is the same space.
///
/// Reading a name back or adding one takes a lock; neither is done where an engine does its work, which is in
/// numbers.
#[derive(Clone, Debug, Default)]
pub struct Labels(Arc<RwLock<LabelSpace>>);

impl Labels {
    pub fn new(space: LabelSpace) -> Labels {
        Labels(Arc::new(RwLock::new(space)))
    }

    /// The space, to read: for an edge that turns many labels back into text at once.
    /// Drop the guard before calling any other method that locks Labels or Wire.
    /// A waiting writer can block even a second read on the same thread.
    pub fn read(&self) -> RwLockReadGuard<'_, LabelSpace> {
        self.0.read().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Runs `with` on the space, to write: for an edge that turns many names into labels at once.
    pub fn write<R>(&self, with: impl FnOnce(&mut LabelSpace) -> R) -> R {
        with(&mut self.0.write().unwrap_or_else(|poisoned| poisoned.into_inner()))
    }

    pub fn find(&self, name: &str) -> Option<Label> {
        self.read().find(name)
    }

    pub fn intern(&self, name: &str) -> Label {
        if let Some(label) = self.find(name) {
            return label;
        }
        self.write(|space| space.intern(name))
    }

    /// The text of `label` (see [`LabelSpace::name`]).
    pub fn name(&self, label: Label) -> Arc<str> {
        self.read().get(label).cloned().unwrap_or_else(|| Arc::from(""))
    }

    pub fn declared_hash(&self) -> String {
        self.read().declared_hash().to_string()
    }

    /// Whether `other` is this very space, so that every label of one is a label of the other.
    pub fn same_space(&self, other: &Labels) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// A hasher for names: the text a word at a time, mixed as [`KeyHasher`] mixes a number. Names are short and are
/// hashed only at an edge, where text comes in.
#[derive(Clone, Copy, Default)]
pub struct TextHasher(u64);

impl Hasher for TextHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            self.mix(u64::from_le_bytes(chunk.try_into().expect("eight bytes")));
        }
        let rest = chunks.remainder();
        if !rest.is_empty() {
            let mut word = [0u8; 8];
            word[..rest.len()].copy_from_slice(rest);
            self.mix(u64::from_le_bytes(word) ^ ((rest.len() as u64) << 56));
        }
    }

    fn write_u8(&mut self, n: u8) {
        self.mix(u64::from(n));
    }
}

impl TextHasher {
    fn mix(&mut self, n: u64) {
        let mixed = (self.0.rotate_left(5) ^ n).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = mixed ^ (mixed >> 29);
    }
}

/// A hasher for keys that are already numbers (labels, hook keys, row numbers): one multiplication. A key lookup
/// in an engine's watcher table costs this and one probe.
#[derive(Clone, Copy, Default)]
pub struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    fn write_u32(&mut self, n: u32) {
        self.write_u64(u64::from(n));
    }

    fn write_u64(&mut self, n: u64) {
        // Fibonacci hashing, folded so that both halves of the key reach the low bits a table indexes by.
        let mixed = (self.0.rotate_left(5) ^ n).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = mixed ^ (mixed >> 32);
    }

    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
}

/// A map keyed by numbers: what an engine's watcher table and row index are.
pub type KeyMap<K, V> = HashMap<K, V, BuildHasherDefault<KeyHasher>>;

/// A set of numbers.
pub type KeySet<K> = std::collections::HashSet<K, BuildHasherDefault<KeyHasher>>;
