//! Bounded, shrinkable RESP2 values for the protocol properties.

use ferrumdb::protocol::Frame;
use proptest::collection::vec;
use proptest::prelude::*;

const DEPTH: usize = 6;
const NODES: usize = 48;
const CHILDREN: usize = 8;
const BULK_BYTES: usize = 4096;
pub const WIRE_BYTES: usize = 8192;

fn text() -> impl Strategy<Value = String> {
    let character = any::<char>().prop_filter("RESP2 text excludes CR and LF", |c| {
        !matches!(c, '\r' | '\n')
    });
    prop_oneof![
        1 => Just(String::new()),
        1 => Just("é水🦀".to_owned()),
        6 => vec(character, 1..=32).prop_map(|chars| chars.into_iter().collect()),
    ]
}

fn payload(limit: usize) -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        1 => Just(Vec::new()),
        1 => Just(b"\0\xff\r\n\x80".to_vec()),
        4 => vec(any::<u8>(), 1..=64),
        2 => vec(any::<u8>(), 0..=limit),
    ]
}

pub fn binary() -> impl Strategy<Value = Vec<u8>> {
    payload(BULK_BYTES)
}

pub fn frame() -> impl Strategy<Value = Frame> {
    subtree(DEPTH, NODES)
}

// Guarantee splits inside text, bulk data and nested children in every
// fragmentation case, while leaving most of the tree free to vary.
pub fn nested_frame() -> impl Strategy<Value = Frame> {
    subtree(DEPTH - 2, NODES - 4).prop_map(|child| {
        Frame::Array(vec![Frame::Array(vec![
            Frame::SimpleString("🦀".into()),
            Frame::BulkString(b"\0\r\n\xff".to_vec()),
            child,
        ])])
    })
}

fn subtree(depth: usize, nodes: usize) -> BoxedStrategy<Frame> {
    // Disjoint leaf budgets allow at most 48 * 128 payload bytes in a tree.
    let bulk_limit = BULK_BYTES.min(nodes * 128);
    let integer =
        prop_oneof![1 => Just(i64::MIN), 1 => Just(i64::MAX), 1 => Just(0), 5 => any::<i64>()];
    let leaf = prop_oneof![
        2 => text().prop_map(Frame::SimpleString),
        2 => text().prop_map(Frame::Error),
        3 => integer.prop_map(Frame::Integer),
        3 => payload(bulk_limit).prop_map(Frame::BulkString),
        1 => Just(()).prop_map(|_| Frame::NullBulkString),
        1 => Just(()).prop_map(|_| Frame::NullArray),
    ];
    if depth == 0 || nodes == 1 {
        return leaf.boxed();
    }

    // Choose the width first, then share the remaining budget among siblings.
    let array = (0..=CHILDREN.min(nodes - 1)).prop_flat_map(move |count| {
        let child_budget = (nodes - 1) / count.max(1);
        vec(subtree(depth - 1, child_budget), count).prop_map(Frame::Array)
    });
    prop_oneof![3 => leaf, 2 => array].boxed()
}
