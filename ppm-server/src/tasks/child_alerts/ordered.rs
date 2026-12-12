//! A small map that keeps insertion order the way a JavaScript `Map` does, so the alerts walk chats in the order they
//! were first heard of and drop the oldest when a bound is reached. Every map here holds at most a few hundred chats.

pub(crate) struct Ordered<V> {
    entries: Vec<(String, V)>,
}

impl<V> Default for Ordered<V> {
    fn default() -> Self {
        Self { entries: Vec::new() }
    }
}

impl<V> Ordered<V> {
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub(crate) fn get(&self, key: &str) -> Option<&V> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    pub(crate) fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        self.entries.iter_mut().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    pub(crate) fn remove(&mut self, key: &str) -> Option<V> {
        let at = self.entries.iter().position(|(k, _)| k == key)?;
        Some(self.entries.remove(at).1)
    }
    /// `Map.set`: an existing key keeps its place.
    pub(crate) fn set(&mut self, key: &str, value: V) {
        match self.get_mut(key) {
            Some(v) => *v = value,
            None => self.entries.push((key.to_owned(), value)),
        }
    }
    /// Deleted first, then set: the key moves to the end, as the newest.
    pub(crate) fn note(&mut self, key: &str, value: V) {
        self.remove(key);
        self.entries.push((key.to_owned(), value));
    }
    /// Drops the oldest entries past `max`.
    pub(crate) fn bound(&mut self, max: usize) {
        if self.entries.len() > max {
            let extra = self.entries.len() - max;
            self.entries.drain(..extra);
        }
    }
    /// What is kept under `old` now goes by `new` (`map.delete(old); map.set(new, v)`).
    pub(crate) fn rename(&mut self, old: &str, new: &str) {
        if let Some(v) = self.remove(old) {
            self.set(new, v);
        }
    }
    pub(crate) fn keys(&self) -> Vec<String> {
        self.entries.iter().map(|(k, _)| k.clone()).collect()
    }
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &V)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&str, &V) -> bool) {
        self.entries.retain(|(k, v)| keep(k, v));
    }
}
