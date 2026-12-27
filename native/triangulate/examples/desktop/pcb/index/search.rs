use super::{check, AtomicBool, Board, Hit};
use std::collections::HashSet;

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum Field {
    Reference,
    Net,
    Value,
}

pub(super) struct Names {
    labels: Vec<(String, Field, u32)>,
    // Three leading bytes of each *interior* suffix -> first matching
    // label. Index repeated values (e.g. 100 nF) just once. No potentially
    // quadratic suffix comparisons or copies, even for very long names.
    fragments: Vec<([u8; 3], u32)>,
}

fn key(s: &str, pad: u8) -> [u8; 3] {
    let n = s.len().min(3);
    let mut bytes = [pad; 3];
    bytes[..n].copy_from_slice(&s.as_bytes()[..n]);
    bytes
}

impl Names {
    pub fn build(board: &Board, cancel: &AtomicBool) -> Result<Self, String> {
        let mut labels = Vec::new();
        let mut add = |s: &str, field, id: usize| {
            if !s.is_empty() {
                labels.push((s.to_lowercase(), field, id as u32));
            }
        };
        for (id, part) in board.components.iter().enumerate() {
            check(cancel)?;
            add(&part.reference, Field::Reference, id);
            add(&part.value, Field::Value, id);
        }
        for (id, name) in board.nets.iter().enumerate().skip(1) {
            check(cancel)?;
            add(name, Field::Net, id);
        }
        if labels.len() > u32::MAX as usize {
            return Err("PCB exceeds 32-bit search index space".into());
        }
        labels.sort_unstable();
        let mut fragments = Vec::new();
        for (i, (name, ..)) in labels.iter().enumerate() {
            check(cancel)?;
            if i > 0 && labels[i - 1].0 == *name {
                continue;
            }
            for (j, _) in name.char_indices().skip(1) {
                fragments.push((key(&name[j..], 0), i as u32));
            }
        }
        fragments.sort_unstable();
        fragments.dedup();
        fragments.shrink_to_fit();
        Ok(Self { labels, fragments })
    }

    pub fn search(&self, query: &str, limit: usize) -> Vec<Hit> {
        let q = query.trim().to_lowercase();
        if q.is_empty() || limit == 0 {
            return Vec::new();
        }
        let mut seen = HashSet::new();
        let mut hits = Vec::new();
        let mut push = |field, id: u32| {
            let hit = match field {
                Field::Reference | Field::Value => Hit::Component(id as usize),
                Field::Net => Hit::Net(id as usize),
            };
            if seen.insert(hit) {
                hits.push(hit);
            }
            hits.len() == limit
        };
        // Exact matches sort before longer prefixes. In particular, "R1"
        // cannot get crowded out by R10..R199 or mentions in net names.
        let start = self.labels.partition_point(|(name, ..)| name < &q);
        for (name, field, id) in &self.labels[start..] {
            if !name.starts_with(&q) {
                break;
            }
            if push(*field, *id) {
                return hits;
            }
        }
        let (lo, hi) = (key(&q, 0), key(&q, 255));
        let start = self.fragments.partition_point(|&(key, _)| key < lo);
        for &(key, index) in &self.fragments[start..] {
            if key > hi {
                break;
            }
            let group = &self.labels[index as usize..];
            let name = &group[0].0;
            if !name.starts_with(&q) && name.contains(&q) {
                for (label, field, id) in group {
                    if name != label {
                        break;
                    }
                    if push(*field, *id) {
                        return hits;
                    }
                }
            }
        }
        hits
    }
}
