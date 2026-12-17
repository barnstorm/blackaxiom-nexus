//! Copy-on-write containers for state that is copied often and written little.
//!
//! Every participant keeps the state of a tick as it found it, so that the tick can be taken back whole (§11, "Commit
//! or discard provisional results"), and an authority does the same for each operation. These containers make such a
//! copy cost the same whatever the state holds: a copy shares everything with the original, and a write copies only
//! the path to what it writes. What a copy holds never changes when the original is written, nor the other way round.
//!
//! They hold data and nothing else: no identity, no schema, no meaning. An engine may use them or not.

use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::fmt;
use std::ops::{Bound, Deref, DerefMut, Index, RangeBounds};
use std::sync::Arc;

/// One value every copy shares until it is written: reading goes straight through, and the first write through a copy
/// that still shares it copies the value for that copy alone.
#[derive(Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Shared<T>(Arc<T>);

impl<T> Shared<T> {
    pub fn new(value: T) -> Self {
        Shared(Arc::new(value))
    }

    /// Whether the two are one copy, with nothing written since: a question of cost, not of equality.
    pub fn shares_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<T: Clone> Shared<T> {
    /// The value itself, copied only when another copy still holds it.
    pub fn into_inner(self) -> T {
        Arc::try_unwrap(self.0).unwrap_or_else(|shared| (*shared).clone())
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Shared(Arc::clone(&self.0))
    }
}

impl<T> Deref for Shared<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> DerefMut for Shared<T> {
    fn deref_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }
}

impl<T> From<T> for Shared<T> {
    fn from(value: T) -> Self {
        Shared::new(value)
    }
}

/// What a [`SharedMap`] holds may be held elsewhere too.
impl<T> From<Shared<T>> for Arc<T> {
    fn from(shared: Shared<T>) -> Self {
        shared.0
    }
}

impl<T: PartialEq> PartialEq<T> for Shared<T> {
    fn eq(&self, other: &T) -> bool {
        *self.0 == *other
    }
}

impl<T: FromIterator<A>, A> FromIterator<A> for Shared<T> {
    fn from_iter<I: IntoIterator<Item = A>>(items: I) -> Self {
        Shared::new(items.into_iter().collect())
    }
}

impl<T: Clone + IntoIterator> IntoIterator for Shared<T> {
    type Item = T::Item;
    type IntoIter = T::IntoIter;

    fn into_iter(self) -> T::IntoIter {
        self.into_inner().into_iter()
    }
}

impl<'a, T> IntoIterator for &'a Shared<T>
where
    &'a T: IntoIterator,
{
    type Item = <&'a T as IntoIterator>::Item;
    type IntoIter = <&'a T as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        (&**self).into_iter()
    }
}

impl<T: fmt::Debug> fmt::Debug for Shared<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The most entries of a leaf and the most children of a branch.
const WIDTH: usize = 32;

/// The keys are shared as the values are, so that copying a node copies no key: most are text.
enum Node<K, V> {
    Leaf(Vec<(Arc<K>, Arc<V>)>),
    Branch(Vec<Child<K, V>>),
}

struct Child<K, V> {
    /// No greater than any key below, and greater than every key below the child before it.
    least: Arc<K>,
    /// The entries below.
    len: usize,
    node: Arc<Node<K, V>>,
}

impl<K, V> Clone for Node<K, V> {
    fn clone(&self) -> Self {
        match self {
            Node::Leaf(entries) => Node::Leaf(entries.clone()),
            Node::Branch(children) => Node::Branch(children.iter().map(|c| Child { least: Arc::clone(&c.least), len: c.len, node: Arc::clone(&c.node) }).collect()),
        }
    }
}

impl<K, V> Node<K, V> {
    fn width(&self) -> usize {
        match self {
            Node::Leaf(entries) => entries.len(),
            Node::Branch(children) => children.len(),
        }
    }

    fn len(&self) -> usize {
        match self {
            Node::Leaf(entries) => entries.len(),
            Node::Branch(children) => children.iter().map(|c| c.len).sum(),
        }
    }
}

/// The child that holds `key`, or would.
fn slot<K: Borrow<Q>, V, Q: Ord + ?Sized>(children: &[Child<K, V>], key: &Q) -> usize {
    children.partition_point(|c| (*c.least).borrow() <= key).saturating_sub(1)
}

/// An ordered map whose copy costs the same whatever it holds: a tree of shared nodes. It answers as a
/// [`BTreeMap`] does, in key order. A write copies the nodes between the root and the entry that another copy still
/// shares (a few dozen keys at each of a few levels) and the one value written; nothing else is copied, ever.
pub struct SharedMap<K, V> {
    root: Arc<Node<K, V>>,
    len: usize,
}

impl<K, V> Clone for SharedMap<K, V> {
    fn clone(&self) -> Self {
        SharedMap { root: Arc::clone(&self.root), len: self.len }
    }
}

impl<K, V> Default for SharedMap<K, V> {
    fn default() -> Self {
        SharedMap { root: Arc::new(Node::Leaf(Vec::new())), len: 0 }
    }
}

impl<K, V> SharedMap<K, V> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Whether the two are one copy, with nothing written since: a question of cost, not of equality.
    pub fn shares_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.root, &other.root)
    }

    /// Every entry, in key order, from either end.
    pub fn iter(&self) -> Iter<'_, K, V> {
        Iter::between(&self.root, 0, self.len, self.len)
    }

    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &K> {
        self.iter().map(|(k, _)| k)
    }

    pub fn values(&self) -> impl DoubleEndedIterator<Item = &V> {
        self.iter().map(|(_, v)| v)
    }

    pub fn first_key_value(&self) -> Option<(&K, &V)> {
        self.iter().next()
    }

    pub fn last_key_value(&self) -> Option<(&K, &V)> {
        self.iter().next_back()
    }

    /// The key that has `at` keys before it.
    fn key_at(&self, mut at: usize) -> &Arc<K> {
        let mut node = &*self.root;
        loop {
            match node {
                Node::Leaf(entries) => return &entries[at].0,
                Node::Branch(children) => {
                    let mut i = 0;
                    while at >= children[i].len {
                        at -= children[i].len;
                        i += 1;
                    }
                    node = &children[i].node;
                }
            }
        }
    }

    fn find<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&(Arc<K>, Arc<V>)>
    where
        K: Borrow<Q>,
    {
        let mut node = &*self.root;
        loop {
            match node {
                Node::Leaf(entries) => return entries.binary_search_by(|e| (*e.0).borrow().cmp(key)).ok().map(|i| &entries[i]),
                Node::Branch(children) => node = &children[slot(children, key)].node,
            }
        }
    }

    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.find(key).map(|e| &*e.1)
    }

    /// The value of `key` as the map holds it, to be kept without copying it.
    pub fn get_shared<Q: Ord + ?Sized>(&self, key: &Q) -> Option<Arc<V>>
    where
        K: Borrow<Q>,
    {
        self.find(key).map(|e| Arc::clone(&e.1))
    }

    pub fn contains_key<Q: Ord + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.find(key).is_some()
    }

    /// How many keys are below `key` (`with`: below it or equal to it).
    fn rank<Q: Ord + ?Sized>(&self, key: &Q, with: bool) -> usize
    where
        K: Borrow<Q>,
    {
        let (mut node, mut before) = (&*self.root, 0);
        loop {
            match node {
                Node::Leaf(entries) => return before + entries.partition_point(|e| if with { (*e.0).borrow() <= key } else { (*e.0).borrow() < key }),
                Node::Branch(children) => {
                    let i = slot(children, key);
                    before += children[..i].iter().map(|c| c.len).sum::<usize>();
                    node = &children[i].node;
                }
            }
        }
    }

    /// The entries whose keys lie in `range`, in key order, from either end. A range whose start lies after its end
    /// holds nothing.
    pub fn range<Q: Ord + ?Sized, R: RangeBounds<Q>>(&self, range: R) -> Iter<'_, K, V>
    where
        K: Borrow<Q>,
    {
        let from = match range.start_bound() {
            Bound::Unbounded => 0,
            Bound::Included(k) => self.rank(k, false),
            Bound::Excluded(k) => self.rank(k, true),
        };
        let to = match range.end_bound() {
            Bound::Unbounded => self.len,
            Bound::Included(k) => self.rank(k, true),
            Bound::Excluded(k) => self.rank(k, false),
        };
        Iter::between(&self.root, from, to.max(from), self.len)
    }
}

impl<K: Ord, V> SharedMap<K, V> {
    pub fn insert(&mut self, key: K, value: impl Into<Arc<V>>) -> Option<Arc<V>> {
        self.insert_shared(key.into(), value.into())
    }

    fn insert_shared(&mut self, key: Arc<K>, value: Arc<V>) -> Option<Arc<V>> {
        let (old, split) = Self::insert_in(&mut self.root, key, value);
        if let Some(right) = split {
            let left = std::mem::replace(&mut self.root, Arc::new(Node::Leaf(Vec::new())));
            let least = Self::least(&left).expect("a node that was split holds entries").clone();
            let len = left.len();
            self.root = Arc::new(Node::Branch(vec![Child { least, len, node: left }, right]));
        }
        self.len += usize::from(old.is_none());
        old
    }

    fn least(node: &Node<K, V>) -> Option<&Arc<K>> {
        match node {
            Node::Leaf(entries) => entries.first().map(|e| &e.0),
            Node::Branch(children) => children.first().map(|c| &c.least),
        }
    }

    /// Inserts below `node`; what it held for the key, and the right half when the node had to be split.
    fn insert_in(node: &mut Arc<Node<K, V>>, key: Arc<K>, value: Arc<V>) -> (Option<Arc<V>>, Option<Child<K, V>>) {
        match Arc::make_mut(node) {
            Node::Leaf(entries) => match entries.binary_search_by(|e| e.0.cmp(&key)) {
                Ok(i) => (Some(std::mem::replace(&mut entries[i].1, value)), None),
                Err(i) => {
                    entries.insert(i, (key, value));
                    if entries.len() <= WIDTH {
                        return (None, None);
                    }
                    // Keys that only ever grow (a journal's, a schedule's) fill each leaf instead of half of it.
                    let right = entries.split_off(if i == WIDTH { WIDTH } else { WIDTH / 2 });
                    (None, Some(Child { least: right[0].0.clone(), len: right.len(), node: Arc::new(Node::Leaf(right)) }))
                }
            },
            Node::Branch(children) => {
                let i = slot::<K, V, K>(children, &key);
                if key < children[i].least {
                    children[i].least = Arc::clone(&key);
                }
                let (old, split) = Self::insert_in(&mut children[i].node, key, value);
                children[i].len += usize::from(old.is_none());
                let Some(right) = split else { return (old, None) };
                children[i].len -= right.len;
                children.insert(i + 1, right);
                if children.len() <= WIDTH {
                    return (old, None);
                }
                let right = children.split_off(if i + 1 == WIDTH { WIDTH } else { WIDTH / 2 });
                let len = right.iter().map(|c| c.len).sum();
                (old, Some(Child { least: right[0].least.clone(), len, node: Arc::new(Node::Branch(right)) }))
            }
        }
    }

    pub fn remove<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<Arc<V>>
    where
        K: Borrow<Q>,
    {
        // Looked for first: a key that is not there copies nothing.
        self.find(key)?;
        let old = Self::remove_in(&mut self.root, key);
        self.len -= 1;
        loop {
            let only = match &*self.root {
                Node::Branch(children) if children.len() == 1 => Arc::clone(&children[0].node),
                Node::Branch(children) if children.is_empty() => Arc::new(Node::Leaf(Vec::new())),
                _ => break,
            };
            self.root = only;
        }
        old
    }

    fn remove_in<Q: Ord + ?Sized>(node: &mut Arc<Node<K, V>>, key: &Q) -> Option<Arc<V>>
    where
        K: Borrow<Q>,
    {
        match Arc::make_mut(node) {
            Node::Leaf(entries) => entries.binary_search_by(|e| (*e.0).borrow().cmp(key)).ok().map(|i| entries.remove(i).1),
            Node::Branch(children) => {
                let i = slot(children, key);
                let old = Self::remove_in(&mut children[i].node, key)?;
                children[i].len -= 1;
                if children[i].len == 0 {
                    children.remove(i);
                } else if children[i].node.width() < WIDTH / 4 {
                    // A thin node joins a neighbour that has the room, so that the tree never outgrows what it holds.
                    let left = if i + 1 < children.len() { i } else { i.wrapping_sub(1) };
                    if left < children.len() && children[left].node.width() + children[left + 1].node.width() <= WIDTH * 3 / 4 {
                        let right = children.remove(left + 1);
                        children[left].len += right.len;
                        match (Arc::make_mut(&mut children[left].node), Arc::try_unwrap(right.node).unwrap_or_else(|n| (*n).clone())) {
                            (Node::Leaf(a), Node::Leaf(b)) => a.extend(b),
                            (Node::Branch(a), Node::Branch(b)) => a.extend(b),
                            _ => unreachable!("the children of a branch are all at one depth"),
                        }
                    }
                }
                Some(old)
            }
        }
    }

    /// Keeps the entries `keep` answers true for.
    pub fn retain(&mut self, mut keep: impl FnMut(&K, &V) -> bool) {
        let gone: Vec<usize> = self.iter().enumerate().filter(|(_, (k, v))| !keep(k, v)).map(|(at, _)| at).collect();
        // From the end, so that the places before stay as they were.
        for at in gone.into_iter().rev() {
            let key = Arc::clone(self.key_at(at));
            self.remove(&*key);
        }
    }
}

impl<K: Ord, V: Clone> SharedMap<K, V> {
    /// The value of `key`, writable: the value and the path to it are copied when another copy shares them.
    pub fn get_mut<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        self.find(key)?;
        let mut node = &mut self.root;
        loop {
            match Arc::make_mut(node) {
                Node::Leaf(entries) => {
                    let i = entries.binary_search_by(|e| (*e.0).borrow().cmp(key)).ok()?;
                    return Some(Arc::make_mut(&mut entries[i].1));
                }
                Node::Branch(children) => {
                    let i = slot(children, key);
                    node = &mut children[i].node;
                }
            }
        }
    }

    /// Removes `key` and answers its value, copied only when another copy still holds it.
    pub fn take<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        self.remove(key).map(|v| Arc::try_unwrap(v).unwrap_or_else(|shared| (*shared).clone()))
    }

    /// Every value, writable, in key order. All of them, and the whole tree, are copied when another copy shares them:
    /// to write a few, find them first and write each through [`Self::get_mut`].
    pub fn values_mut(&mut self) -> std::vec::IntoIter<&mut V> {
        fn walk<'a, K, V: Clone>(node: &'a mut Arc<Node<K, V>>, out: &mut Vec<&'a mut V>) {
            match Arc::make_mut(node) {
                Node::Leaf(entries) => out.extend(entries.iter_mut().map(|e| Arc::make_mut(&mut e.1))),
                Node::Branch(children) => children.iter_mut().for_each(|c| walk(&mut c.node, out)),
            }
        }
        let mut out = Vec::with_capacity(self.len);
        walk(&mut self.root, &mut out);
        out.into_iter()
    }

    /// The value of `key`, writable, made by `make` when there is none.
    pub fn get_or_insert_with(&mut self, key: K, make: impl FnOnce() -> V) -> &mut V {
        let key = Arc::new(key);
        if !self.contains_key(&*key) {
            self.insert_shared(Arc::clone(&key), make().into());
        }
        self.get_mut(&*key).expect("held, or inserted above")
    }
}

impl<K: Ord, V> FromIterator<(K, V)> for SharedMap<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(entries: I) -> Self {
        let mut map = Self::default();
        map.extend(entries);
        map
    }
}

impl<K: Ord, V> Extend<(K, V)> for SharedMap<K, V> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, entries: I) {
        for (k, v) in entries {
            self.insert(k, v);
        }
    }
}

impl<K: Ord, V> From<BTreeMap<K, V>> for SharedMap<K, V> {
    fn from(map: BTreeMap<K, V>) -> Self {
        map.into_iter().collect()
    }
}

impl<'a, K, V> IntoIterator for &'a SharedMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V>;
    fn into_iter(self) -> Iter<'a, K, V> {
        self.iter()
    }
}

impl<K: Borrow<Q>, V, Q: Ord + ?Sized> Index<&Q> for SharedMap<K, V> {
    type Output = V;
    fn index(&self, key: &Q) -> &V {
        self.get(key).expect("no entry found for key")
    }
}

impl<K: PartialEq, V: PartialEq> PartialEq for SharedMap<K, V> {
    fn eq(&self, other: &Self) -> bool {
        self.shares_with(other) || (self.len == other.len && self.iter().eq(other.iter()))
    }
}

impl<K: Eq, V: Eq> Eq for SharedMap<K, V> {}

impl<K: fmt::Debug, V: fmt::Debug> fmt::Debug for SharedMap<K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

/// Entries of a [`SharedMap`] in key order, from either end.
pub struct Iter<'a, K, V> {
    front: Walk<'a, K, V>,
    back: Walk<'a, K, V>,
    left: usize,
}

/// A place in the tree: the branches above it, and what is left of its leaf on the side it walks towards.
struct Walk<'a, K, V> {
    above: Vec<&'a [Child<K, V>]>,
    leaf: &'a [(Arc<K>, Arc<V>)],
}

impl<'a, K, V> Iter<'a, K, V> {
    /// The entries from rank `from` up to rank `to`, of a tree that holds `len`.
    fn between(root: &'a Node<K, V>, from: usize, to: usize, len: usize) -> Self {
        let mut iter = Iter { front: Walk { above: Vec::new(), leaf: &[] }, back: Walk { above: Vec::new(), leaf: &[] }, left: to - from };
        if iter.left > 0 {
            iter.front.seek_front(root, from);
            iter.back.seek_back(root, len - to);
        }
        iter
    }
}

impl<'a, K, V> Walk<'a, K, V> {
    /// Stands before the entry that has `skip` entries before it below `node`.
    fn seek_front(&mut self, mut node: &'a Node<K, V>, mut skip: usize) {
        loop {
            match node {
                Node::Leaf(entries) => {
                    self.leaf = &entries[skip..];
                    return;
                }
                Node::Branch(children) => {
                    let mut i = 0;
                    while skip >= children[i].len {
                        skip -= children[i].len;
                        i += 1;
                    }
                    self.above.push(&children[i + 1..]);
                    node = &children[i].node;
                }
            }
        }
    }

    /// Stands after the entry that has `skip` entries after it below `node`.
    fn seek_back(&mut self, mut node: &'a Node<K, V>, mut skip: usize) {
        loop {
            match node {
                Node::Leaf(entries) => {
                    self.leaf = &entries[..entries.len() - skip];
                    return;
                }
                Node::Branch(children) => {
                    let mut i = children.len() - 1;
                    while skip >= children[i].len {
                        skip -= children[i].len;
                        i -= 1;
                    }
                    self.above.push(&children[..i]);
                    node = &children[i].node;
                }
            }
        }
    }
}

impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        while self.front.leaf.is_empty() {
            if let Some((child, rest)) = self.front.above.pop()?.split_first() {
                self.front.above.push(rest);
                self.front.seek_front(&child.node, 0);
            }
        }
        let (entry, rest) = self.front.leaf.split_first()?;
        self.front.leaf = rest;
        Some((&entry.0, &entry.1))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl<K, V> DoubleEndedIterator for Iter<'_, K, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        while self.back.leaf.is_empty() {
            if let Some((child, rest)) = self.back.above.pop()?.split_last() {
                self.back.above.push(rest);
                self.back.seek_back(&child.node, 0);
            }
        }
        let (entry, rest) = self.back.leaf.split_last()?;
        self.back.leaf = rest;
        Some((&entry.0, &entry.1))
    }
}

impl<K, V> ExactSizeIterator for Iter<'_, K, V> {}

impl<K, V> Clone for Iter<'_, K, V> {
    fn clone(&self) -> Self {
        Iter {
            front: Walk { above: self.front.above.clone(), leaf: self.front.leaf },
            back: Walk { above: self.back.above.clone(), leaf: self.back.leaf },
            left: self.left,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small deterministic generator: the test is the same on every run.
    struct Draws(u64);
    impl Draws {
        fn below(&mut self, n: u64) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) % n
        }
    }

    /// The shape the operations rest on: every leaf at one depth, no node wider than `WIDTH`, every bound and count true.
    fn check<K: Ord + fmt::Debug, V>(map: &SharedMap<K, V>) {
        fn walk<'a, K: Ord + fmt::Debug, V>(node: &'a Node<K, V>, depth: usize, leaves: &mut Vec<usize>) -> (usize, Option<(&'a K, &'a K)>) {
            assert!(node.width() <= WIDTH);
            match node {
                Node::Leaf(e) => {
                    leaves.push(depth);
                    assert!(e.windows(2).all(|w| w[0].0 < w[1].0));
                    (e.len(), e.first().map(|f| (&*f.0, &*e[e.len() - 1].0)))
                }
                Node::Branch(c) => {
                    let (mut len, mut first, mut last): (usize, Option<&K>, Option<&K>) = (0, None, None);
                    for child in c {
                        let (n, ends) = walk(&child.node, depth + 1, leaves);
                        let (lo, hi) = ends.expect("no empty child");
                        assert_eq!(n, child.len);
                        assert!(&*child.least <= lo && last.map_or(true, |l| l < &*child.least), "{:?} bounds {lo:?}", child.least);
                        first = first.or(Some(lo));
                        last = Some(hi);
                        len += n;
                    }
                    (len, first.zip(last))
                }
            }
        }
        let mut leaves = Vec::new();
        assert_eq!(walk(&map.root, 0, &mut leaves).0, map.len());
        assert!(leaves.windows(2).all(|w| w[0] == w[1]), "leaves at depths {leaves:?}");
    }

    #[test]
    fn it_answers_as_a_btreemap_does_and_a_copy_never_changes() {
        for (seed, span, steps) in [(1, 40, 2_000), (2, 900, 12_000), (3, 100_000, 20_000)] {
            let mut d = Draws(seed);
            let (mut map, mut model) = (SharedMap::<u64, u64>::new(), BTreeMap::<u64, u64>::new());
            let mut copies: Vec<(SharedMap<u64, u64>, BTreeMap<u64, u64>)> = Vec::new();
            for step in 0..steps {
                let k = d.below(span);
                // Growing for the first half of the run, shrinking for the second.
                let removing = if step * 2 < steps { 2 } else { 7 };
                if d.below(10) < removing {
                    let k = model.range(k..).next().map_or(k, |(k, _)| *k);
                    assert_eq!(map.remove(&k).as_deref().copied(), model.remove(&k));
                } else if d.below(4) == 0 {
                    assert_eq!(map.get_mut(&k).map(|v| { *v += 1; *v }), model.get_mut(&k).map(|v| { *v += 1; *v }));
                } else {
                    assert_eq!(map.insert(k, step).as_deref().copied(), model.insert(k, step));
                }
                assert_eq!((map.len(), map.get(&k), map.contains_key(&k)), (model.len(), model.get(&k), model.contains_key(&k)));
                if step % (steps / 20) == 0 {
                    check(&map);
                    copies.push((map.clone(), model.clone()));
                    let (a, b) = (d.below(span), d.below(span));
                    let (a, b) = (a.min(b), a.max(b));
                    assert!(map.iter().eq(model.iter()) && map.iter().rev().eq(model.iter().rev()));
                    assert!(map.range(a..b).eq(model.range(a..b)) && map.range(a..=b).rev().eq(model.range(a..=b).rev()));
                    assert!(map.range((Bound::Excluded(a), Bound::Unbounded)).eq(model.range((Bound::Excluded(a), Bound::Unbounded))) && map.range(..a).eq(model.range(..a)));
                    let (mut x, mut y) = (map.iter(), model.iter());
                    for _ in 0..model.len() + 1 {
                        assert_eq!(x.len(), y.len());
                        if d.below(2) == 0 { assert_eq!(x.next(), y.next()) } else { assert_eq!(x.next_back(), y.next_back()) }
                    }
                }
            }
            for (map, model) in &copies {
                check(map);
                assert!(map.iter().eq(model.iter()), "a copy holds what it held when it was made");
            }
            while let Some((&k, _)) = model.iter().nth(model.len() / 2) {
                assert_eq!(map.remove(&k).as_deref().copied(), model.remove(&k));
            }
            assert!(map.is_empty() && map.iter().next().is_none() && map.iter().next_back().is_none());
        }
    }

    #[test]
    fn a_copy_shares_everything_and_a_write_copies_only_the_path_to_it() {
        fn shared<K, V>(a: &Node<K, V>, b: &Node<K, V>) -> (usize, usize) {
            match (a, b) {
                (Node::Branch(x), Node::Branch(y)) if x.len() == y.len() => x.iter().zip(y).map(|(x, y)| if Arc::ptr_eq(&x.node, &y.node) { (1, 1) } else { let (s, n) = shared(&x.node, &y.node); (s, n + 1) }).fold((0, 0), |t, u| (t.0 + u.0, t.1 + u.1)),
                _ => (0, 0),
            }
        }
        let mut map: SharedMap<u32, String> = (0..20_000).map(|i| (i, i.to_string())).collect();
        let copy = map.clone();
        assert!(map.shares_with(&copy));
        assert!(map.remove(&50_000).is_none() && map.get_mut(&50_000).is_none());
        assert!(map.shares_with(&copy), "looking for what is not there copies nothing");
        map.get_mut(&7_000).unwrap().push('!');
        assert!(!map.shares_with(&copy));
        assert_eq!((map[&7_000].as_str(), copy[&7_000].as_str()), ("7000!", "7000"));
        let (same, seen) = shared(&map.root, &copy.root);
        assert!(seen - same <= 3, "{} of {seen} nodes copied", seen - same);
        assert_ne!(map, copy);
        map.values_mut().for_each(|v| v.push('?'));
        assert!(map.iter().all(|(k, v)| v.ends_with('?') && copy[k] == k.to_string()) && map.len() == copy.len());
    }

    #[test]
    fn a_shared_value_is_copied_by_the_first_write_that_shares_it() {
        let mut a = Shared::new(vec![1, 2]);
        let b = a.clone();
        assert!(a.shares_with(&b));
        a.push(3);
        assert_eq!((a.len(), b.len()), (3, 2));
        assert_eq!(b.into_inner(), [1, 2]);
    }
}
