//! Exact access order for the LRU and LFU policies.
//!
//! Nodes live in a slab and link to each other by index, so moving one never
//! searches or shifts the others. LRU uses one list. LFU uses one list per
//! counter value. Every list runs from its least to its most recent arrival.
use std::iter;

const NIL: usize = usize::MAX;
const COUNTERS: usize = 1 << u8::BITS;
/// Accesses between LFU agings, before scaling by the number of keys.
const AGING_FLOOR: usize = 1024;
const AGING_ACCESSES_PER_KEY: usize = 10;

/// Slab position stored in the owning map entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct NodeId(usize);

impl NodeId {
    pub(super) const UNTRACKED: Self = Self(NIL);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Tracking {
    #[default]
    Off,
    Recency,
    Frequency,
}

#[derive(Clone, Copy)]
struct List {
    head: usize,
    tail: usize,
}

const EMPTY: List = List {
    head: NIL,
    tail: NIL,
};

struct Node {
    key: Vec<u8>,
    prev: usize,
    next: usize,
    /// Accesses as of `epoch`. Later agings are applied when it is read.
    count: u8,
    epoch: u64,
}

#[derive(Default)]
pub(super) struct AccessIndex {
    tracking: Tracking,
    nodes: Vec<Node>,
    free: Vec<usize>,
    lists: Vec<List>,
    epoch: u64,
    accesses: usize,
    aging_floor: usize,
    pub(super) len: usize,
    pub(super) key_capacity: usize,
}

impl AccessIndex {
    pub(super) fn new(tracking: Tracking) -> Self {
        let lists = match tracking {
            Tracking::Off => 0,
            Tracking::Recency => 1,
            Tracking::Frequency => COUNTERS,
        };
        Self {
            tracking,
            lists: vec![EMPTY; lists],
            aging_floor: AGING_FLOOR,
            ..Self::default()
        }
    }

    /// Drop every node but keep tracking in the same mode.
    pub(super) fn clear(&mut self) {
        *self = Self {
            aging_floor: self.aging_floor,
            ..Self::new(self.tracking)
        };
    }

    pub(super) fn enabled(&self) -> bool {
        self.tracking != Tracking::Off
    }

    /// Track a new key. Its creation counts as the first access.
    pub(super) fn insert(&mut self, key: &[u8]) -> NodeId {
        if !self.enabled() {
            return NodeId::UNTRACKED;
        }
        self.record_access();
        let node = Node {
            key: key.to_vec(),
            prev: NIL,
            next: NIL,
            count: u8::from(self.tracking == Tracking::Frequency),
            epoch: self.epoch,
        };
        self.len += 1;
        self.key_capacity += node.key.capacity();
        let id = if let Some(id) = self.free.pop() {
            self.nodes[id] = node;
            id
        } else {
            self.nodes.push(node);
            self.nodes.len() - 1
        };
        self.link(id);
        NodeId(id)
    }

    pub(super) fn touch(&mut self, id: NodeId) {
        if id == NodeId::UNTRACKED {
            return;
        }
        self.record_access();
        self.unlink(id.0);
        if self.tracking == Tracking::Frequency {
            let count = self.count(id.0).saturating_add(1);
            self.nodes[id.0].count = count;
            self.nodes[id.0].epoch = self.epoch;
        }
        self.link(id.0);
    }

    pub(super) fn remove(&mut self, id: NodeId) {
        if id == NodeId::UNTRACKED {
            return;
        }
        self.unlink(id.0);
        // Release the key buffer now. Only the fixed-size slot is reused.
        let key = std::mem::take(&mut self.nodes[id.0].key);
        self.key_capacity -= key.capacity();
        self.len -= 1;
        self.free.push(id.0);
    }

    /// Keys from the best to the worst victim.
    pub(super) fn victims(&self) -> impl Iterator<Item = &[u8]> {
        self.lists.iter().flat_map(|list| {
            iter::successors(self.nodes.get(list.head), |node| self.nodes.get(node.next))
                .map(|node| node.key.as_slice())
        })
    }

    fn count(&self, id: usize) -> u8 {
        let node = &self.nodes[id];
        let agings = u32::try_from(self.epoch - node.epoch).unwrap_or(u32::MAX);
        node.count.checked_shr(agings).unwrap_or(0)
    }

    fn link(&mut self, id: usize) {
        let bucket = usize::from(self.count(id));
        let tail = std::mem::replace(&mut self.lists[bucket].tail, id);
        self.nodes[id].prev = tail;
        self.nodes[id].next = NIL;
        match self.nodes.get_mut(tail) {
            Some(node) => node.next = id,
            None => self.lists[bucket].head = id,
        }
    }

    fn unlink(&mut self, id: usize) {
        let bucket = usize::from(self.count(id));
        let Node { prev, next, .. } = self.nodes[id];
        match self.nodes.get_mut(prev) {
            Some(node) => node.next = next,
            None => self.lists[bucket].head = next,
        }
        match self.nodes.get_mut(next) {
            Some(node) => node.prev = prev,
            None => self.lists[bucket].tail = prev,
        }
    }

    fn record_access(&mut self) {
        if self.tracking != Tracking::Frequency {
            return;
        }
        let period = self
            .aging_floor
            .max(self.len.saturating_mul(AGING_ACCESSES_PER_KEY));
        if self.accesses >= period {
            self.age();
        }
        self.accesses += 1;
    }

    // Halve every counter by joining lists 2n and 2n+1 into list n. Nodes
    // are not visited: advancing the epoch halves the counts they store.
    // The formerly less frequent list goes first and stays easier to evict.
    fn age(&mut self) {
        self.accesses = 0;
        self.epoch += 1;
        for target in 0..COUNTERS / 2 {
            let low = std::mem::replace(&mut self.lists[2 * target], EMPTY);
            let high = std::mem::replace(&mut self.lists[2 * target + 1], EMPTY);
            self.lists[target] = match (self.nodes.get(low.tail), self.nodes.get(high.head)) {
                (Some(_), Some(_)) => {
                    self.nodes[low.tail].next = high.head;
                    self.nodes[high.head].prev = low.tail;
                    List {
                        head: low.head,
                        tail: high.tail,
                    }
                }
                (None, _) => high,
                (_, None) => low,
            };
        }
    }

    #[cfg(test)]
    pub(super) fn set_aging_floor(&mut self, accesses: usize) {
        self.aging_floor = accesses;
    }

    /// Ordered `(counter, key)` pairs, checking every link on the way.
    #[cfg(test)]
    pub(super) fn records(&self) -> Vec<(u8, &[u8])> {
        let mut records = Vec::new();
        for (bucket, list) in self.lists.iter().enumerate() {
            let (mut prev, mut id) = (NIL, list.head);
            while let Some(node) = self.nodes.get(id) {
                assert_eq!(node.prev, prev);
                assert_eq!(usize::from(self.count(id)), bucket);
                records.push((self.count(id), node.key.as_slice()));
                (prev, id) = (id, node.next);
            }
            assert_eq!(list.tail, prev);
        }
        assert_eq!(records.len(), self.len);
        assert_eq!(self.nodes.len(), self.len + self.free.len());
        let capacity: usize = self.nodes.iter().map(|node| node.key.capacity()).sum();
        assert_eq!(capacity, self.key_capacity);
        records
    }

    #[cfg(test)]
    pub(super) fn slots(&self) -> usize {
        self.nodes.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(tracking: Tracking, keys: &[&str]) -> (AccessIndex, Vec<NodeId>) {
        let mut index = AccessIndex::new(tracking);
        let ids = keys.iter().map(|k| index.insert(k.as_bytes())).collect();
        (index, ids)
    }

    fn order(index: &AccessIndex) -> String {
        assert!(index.records().iter().map(|(_, k)| *k).eq(index.victims()));
        index
            .records()
            .iter()
            .map(|(count, key)| format!("{}{count} ", str::from_utf8(key).unwrap()))
            .collect()
    }

    #[test]
    fn disabled_tracking_stores_nothing() {
        let (mut index, ids) = index(Tracking::Off, &["a"]);
        assert_eq!(ids, [NodeId::UNTRACKED]);
        index.touch(ids[0]);
        index.remove(ids[0]);
        assert_eq!((index.len, index.slots(), index.key_capacity), (0, 0, 0));
        assert_eq!(index.victims().count(), 0);
    }

    #[test]
    fn recency_moves_head_middle_tail_and_only_nodes() {
        let (mut index, ids) = index(Tracking::Recency, &["a", "b", "c"]);
        assert_eq!(order(&index), "a0 b0 c0 ");
        index.touch(ids[1]);
        assert_eq!(order(&index), "a0 c0 b0 ");
        index.touch(ids[0]);
        assert_eq!(order(&index), "c0 b0 a0 ");
        index.touch(ids[0]);
        assert_eq!(order(&index), "c0 b0 a0 ");
        index.remove(ids[1]);
        index.remove(ids[2]);
        index.touch(ids[0]);
        assert_eq!(order(&index), "a0 ");
        index.remove(ids[0]);
        assert_eq!(order(&index), "");
    }

    #[test]
    fn frequency_orders_by_count_then_arrival_and_saturates() {
        let (mut index, ids) = index(Tracking::Frequency, &["a", "b", "c"]);
        index.touch(ids[0]);
        assert_eq!(order(&index), "b1 c1 a2 ");
        index.touch(ids[2]);
        assert_eq!(order(&index), "b1 a2 c2 ");
        for _ in 0..400 {
            index.touch(ids[0]);
        }
        for _ in 0..400 {
            index.touch(ids[1]);
        }
        // Saturated keys fall back to recency. Neither counter wraps.
        assert_eq!(order(&index), "c2 a255 b255 ");
        index.touch(ids[0]);
        assert_eq!(order(&index), "c2 b255 a255 ");
    }

    #[test]
    fn aging_halves_all_counts_and_keeps_the_lower_count_first() {
        let (mut index, ids) = index(Tracking::Frequency, &["a", "b", "c", "d"]);
        for (id, touches) in ids.iter().zip([2, 1, 4, 0]) {
            for _ in 0..touches {
                index.touch(*id);
            }
        }
        assert_eq!(order(&index), "d1 b2 a3 c5 ");
        index.age();
        assert_eq!(order(&index), "d0 b1 a1 c2 ");
        index.age();
        assert_eq!(order(&index), "d0 b0 a0 c1 ");
        // An aged key can still be moved and removed from its joined list.
        index.touch(ids[1]);
        index.remove(ids[3]);
        assert_eq!(order(&index), "a0 c1 b1 ");
        for _ in 0..300 {
            index.age();
        }
        assert_eq!(order(&index), "a0 c0 b0 ");
    }

    #[test]
    fn aging_period_scales_with_keys_and_has_a_floor() {
        let (mut index, ids) = index(Tracking::Frequency, &["a"]);
        for _ in 1..AGING_FLOOR {
            index.touch(ids[0]);
        }
        assert_eq!((index.epoch, index.accesses), (0, AGING_FLOOR));
        index.touch(ids[0]);
        assert_eq!((index.epoch, index.accesses), (1, 1));
        assert_eq!(order(&index), "a128 ");

        index.clear();
        index.set_aging_floor(1);
        let first = index.insert(b"x");
        index.insert(b"y");
        for _ in 0..18 {
            index.touch(first);
        }
        assert_eq!(index.epoch, 0);
        index.touch(first);
        assert_eq!(index.epoch, 1);
    }

    #[test]
    fn churn_reuses_slots_and_releases_key_buffers() {
        let mut index = AccessIndex::new(Tracking::Recency);
        for round in 0..1000u32 {
            let ids: Vec<_> = (0..4u32)
                .map(|n| index.insert(&(round * 4 + n).to_le_bytes()))
                .collect();
            for id in ids {
                index.remove(id);
            }
        }
        assert_eq!((index.len, index.slots(), index.key_capacity), (0, 4, 0));
        index.records();
    }
}
