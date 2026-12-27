//! Every mapped deadline owns exactly one copy of the binary key.
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

#[derive(Default)]
pub(super) struct DeadlineIndex {
    by_time: BTreeMap<NonZeroU64, BTreeSet<Vec<u8>>>,
    pub(super) len: usize,
    pub(super) key_capacity: usize,
}

impl DeadlineIndex {
    pub(super) fn replace(&mut self, key: &[u8], old: Option<NonZeroU64>, new: Option<NonZeroU64>) {
        if old == new {
            return;
        }
        let removed = old.map(|deadline| self.take(key, deadline));
        if let Some(deadline) = new {
            let copy = removed.unwrap_or_else(|| key.to_vec());
            let capacity = copy.capacity();
            assert!(self.by_time.entry(deadline).or_default().insert(copy));
            self.len += 1;
            self.key_capacity += capacity;
        }
    }

    pub(super) fn remove(&mut self, key: &[u8], deadline: NonZeroU64) {
        self.take(key, deadline);
    }

    fn take(&mut self, key: &[u8], deadline: NonZeroU64) -> Vec<u8> {
        let std::collections::btree_map::Entry::Occupied(mut group) = self.by_time.entry(deadline)
        else {
            panic!("missing deadline bucket");
        };
        let copy = group.get_mut().take(key).expect("missing deadline key");
        self.key_capacity -= copy.capacity();
        self.len -= 1;
        if group.get().is_empty() {
            group.remove();
        }
        copy
    }

    pub(super) fn pop_due(&mut self, now: u64) -> Option<(NonZeroU64, Vec<u8>)> {
        let mut group = self.by_time.first_entry()?;
        let deadline = *group.key();
        if deadline.get() > now {
            return None;
        }
        let key = group.get_mut().pop_first().expect("empty deadline bucket");
        if group.get().is_empty() {
            group.remove();
        }
        self.len -= 1;
        self.key_capacity -= key.capacity();
        Some((deadline, key))
    }

    /// Entries ordered by deadline, then by key bytes.
    pub(super) fn records(&self) -> impl Iterator<Item = (NonZeroU64, &Vec<u8>)> {
        self.by_time
            .iter()
            .flat_map(|(&deadline, keys)| keys.iter().map(move |key| (deadline, key)))
    }
}
