//! Exact, conservative text deltas. Use monotonically ordered unique
//! unchanged lines as anchors; never infer an identity from similar text.
use super::{Change, Item};
use std::collections::{BTreeMap, BTreeSet};

fn lines(text: &str) -> BTreeMap<&str, Option<usize>> {
    let mut result = BTreeMap::new();
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        result
            .entry(line)
            .and_modify(|pos| *pos = None)
            .or_insert(Some(start));
        start += line.len();
    }
    result
}

pub(super) fn between<'a>(a: &'a str, b: &'a str, items: &[Item]) -> Vec<Change<'a>> {
    if a == b {
        return Vec::new();
    }
    let old = lines(a);
    let new = lines(b);
    let mut changes = Vec::new();
    let (mut left, mut right) = (0, 0);
    let mut start = 0;
    for line in a.split_inclusive('\n') {
        if let Some(&Some(at)) = new.get(line)
            && at >= right
            && old[line].is_some()
        {
            append(
                &mut changes,
                items,
                &a[left..start],
                &b[right..at],
                left,
                right,
            );
            left = start + line.len();
            right = at + line.len();
        }
        start += line.len();
    }
    append(&mut changes, items, &a[left..], &b[right..], left, right);
    changes
}

fn append<'a>(
    out: &mut Vec<Change<'a>>,
    items: &[Item],
    old: &'a str,
    new: &'a str,
    left: usize,
    right: usize,
) {
    if old == new {
        return;
    }
    let prefix: usize = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    let suffix: usize = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum();
    let yu_start = left + prefix;
    let yu_end = left + old.len() - suffix;
    // A pure insertion between two blocks touches both neighbours: neither
    // owns the insertion until the author reviews the proposed connection.
    let (first, last) = if yu_start == yu_end {
        (
            items.partition_point(|i| i.yu_end < yu_start),
            items.partition_point(|i| i.yu_start <= yu_end),
        )
    } else {
        (
            items.partition_point(|i| i.yu_end <= yu_start),
            items.partition_point(|i| i.yu_start < yu_end),
        )
    };
    out.push(Change {
        yu_start,
        yu_end,
        edited_start: right + prefix,
        edited_end: right + new.len() - suffix,
        before: &old[prefix..old.len() - suffix],
        after: &new[prefix..new.len() - suffix],
        candidates: (first..last).collect(),
        edited_units: BTreeSet::new(),
    });
}
