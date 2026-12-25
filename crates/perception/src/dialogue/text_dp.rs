use std::cmp::Ordering;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct NodeId(usize);

struct Node {
    depth: usize,
    key: usize,
    ancestors: Vec<NodeId>,
}

struct PathTrie {
    nodes: Vec<Node>,
    children: HashMap<(NodeId, usize), NodeId>,
}

impl PathTrie {
    const ROOT: NodeId = NodeId(0);

    fn new() -> Self {
        Self {
            nodes: vec![Node {
                depth: 0,
                key: 0,
                ancestors: Vec::new(),
            }],
            children: HashMap::new(),
        }
    }

    fn extend(&mut self, parent: NodeId, key: usize) -> NodeId {
        if let Some(&node) = self.children.get(&(parent, key)) {
            return node;
        }
        let node = NodeId(self.nodes.len());
        let mut chain = vec![parent];
        let mut ancestor = parent;
        while let Some(&next) = self.nodes[ancestor.0].ancestors.get(chain.len() - 1) {
            chain.push(next);
            ancestor = next;
        }
        self.nodes.push(Node {
            depth: self.nodes[parent.0].depth + 1,
            key,
            ancestors: chain,
        });
        self.children.insert((parent, key), node);
        node
    }

    fn compare(&self, left: NodeId, right: NodeId, shorter_first: bool) -> Ordering {
        if left == right {
            return Ordering::Equal;
        }
        let (mut a, mut b) = (left, right);
        let (da, db) = (self.nodes[a.0].depth, self.nodes[b.0].depth);
        let (mut gap, mut bit) = (da.abs_diff(db), 0);
        let deeper = if da > db { &mut a } else { &mut b };
        while gap > 0 {
            if gap & 1 == 1 {
                *deeper = self.nodes[deeper.0].ancestors[bit];
            }
            gap >>= 1;
            bit += 1;
        }
        if a == b {
            return if (da < db) == shorter_first {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        for level in (0..self.nodes[a.0].ancestors.len()).rev() {
            if let (Some(&left), Some(&right)) = (
                self.nodes[a.0].ancestors.get(level),
                self.nodes[b.0].ancestors.get(level),
            ) {
                if left != right {
                    a = left;
                    b = right;
                }
            }
        }
        self.nodes[a.0].key.cmp(&self.nodes[b.0].key)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Candidate {
    pub line: usize,
    pub start: usize,
    pub end: usize,
    pub score: f64,
}

impl Candidate {
    pub(super) fn geometry(&self) -> (usize, usize, usize) {
        (self.line, self.start, self.end)
    }
}

fn next_down(value: f64) -> f64 {
    if value.is_nan() || value == f64::NEG_INFINITY {
        value
    } else if value == 0.0 {
        f64::from_bits(0x8000_0000_0000_0001)
    } else if value > 0.0 {
        f64::from_bits(value.to_bits() - 1)
    } else {
        f64::from_bits(value.to_bits() + 1)
    }
}

fn chain_indexes(ordered: &[Candidate]) -> Vec<usize> {
    let count = ordered.len();
    let mut unique: Vec<_> = ordered.iter().map(Candidate::geometry).collect();
    unique.sort_unstable();
    unique.dedup();
    let row_keys: Vec<_> = ordered
        .iter()
        .map(|a| unique.partition_point(|key| *key < a.geometry()))
        .collect();
    let mut end_axis: Vec<_> = ordered.iter().map(|a| a.end).collect();
    end_axis.sort_unstable();
    end_axis.dedup();
    let size = end_axis.len();
    let mut best_before = vec![usize::MAX; size + 1];
    let mut trie = PathTrie::new();
    let mut totals = vec![0.0_f64; count];
    let mut nodes = vec![PathTrie::ROOT; count];
    let mut previous = vec![usize::MAX; count];
    let mut by_total: HashMap<u64, Vec<usize>> = HashMap::new();
    let better = |totals: &[f64], nodes: &[NodeId], trie: &PathTrie, left: usize, right: usize| {
        if totals[left] != totals[right] {
            return totals[left] > totals[right];
        }
        match trie.compare(nodes[left], nodes[right], false) {
            Ordering::Less => true,
            Ordering::Equal => left < right,
            Ordering::Greater => false,
        }
    };
    let mut index = 0;
    while index < count {
        let mut group_end = index;
        while group_end < count && ordered[group_end].line == ordered[index].line {
            group_end += 1;
        }
        for row in index..group_end {
            let Candidate { start, score, .. } = ordered[row];
            let mut slot = end_axis.partition_point(|&end| end <= start);
            let mut best = usize::MAX;
            while slot > 0 {
                let candidate = best_before[slot];
                if candidate != usize::MAX
                    && (best == usize::MAX || better(&totals, &nodes, &trie, candidate, best))
                {
                    best = candidate;
                }
                slot &= slot - 1;
            }
            if best != usize::MAX {
                let total = totals[best] + score;
                if total >= score {
                    if next_down(totals[best]) + score == total {
                        let mut tied: Vec<usize> = Vec::new();
                        let mut value = totals[best];
                        let mut steps = 0;
                        while value + score == total && steps < 64 {
                            if let Some(rows) = by_total.get(&value.to_bits()) {
                                tied.extend(
                                    rows.iter().copied().filter(|&o| ordered[o].end <= start),
                                );
                            }
                            value = next_down(value);
                            steps += 1;
                        }
                        if value + score == total {
                            tied = (0..index)
                                .filter(|&o| ordered[o].end <= start && totals[o] + score == total)
                                .collect();
                        }
                        best = tied[0];
                        for &other in &tied[1..] {
                            match trie.compare(nodes[other], nodes[best], false) {
                                Ordering::Less => best = other,
                                Ordering::Equal if other < best => best = other,
                                _ => {}
                            }
                        }
                    }
                    totals[row] = total;
                    previous[row] = best;
                    nodes[row] = trie.extend(nodes[best], row_keys[row]);
                    continue;
                }
            }
            totals[row] = score;
            nodes[row] = trie.extend(PathTrie::ROOT, row_keys[row]);
        }
        for row in index..group_end {
            by_total.entry(totals[row].to_bits()).or_default().push(row);
            let mut slot = end_axis.partition_point(|&end| end < ordered[row].end) + 1;
            while slot <= size {
                let held = best_before[slot];
                if held == usize::MAX || better(&totals, &nodes, &trie, row, held) {
                    best_before[slot] = row;
                }
                slot += 1 << slot.trailing_zeros();
            }
        }
        index = group_end;
    }
    let mut best = 0;
    for row in 1..count {
        if totals[row] > totals[best]
            || (totals[row] == totals[best]
                && trie.compare(nodes[row], nodes[best], true) == Ordering::Less)
        {
            best = row;
        }
    }
    let mut selected = vec![best];
    while previous[best] != usize::MAX {
        best = previous[best];
        selected.push(best);
    }
    selected.reverse();
    selected
}

pub fn window_chain(ordered: &[Candidate]) -> Vec<usize> {
    if ordered.is_empty() {
        return Vec::new();
    }
    chain_indexes(ordered)
}

pub fn sequence_ratio(left: &str, right: &str) -> f64 {
    let a: Vec<char> = left.chars().collect();
    let b: Vec<char> = right.chars().collect();
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let mut positions: HashMap<char, Vec<usize>> = HashMap::new();
    for (j, &c) in b.iter().enumerate() {
        positions.entry(c).or_default().push(j);
    }
    if b.len() >= 200 {
        let threshold = b.len() / 100 + 1;
        positions.retain(|_, js| js.len() <= threshold);
    }
    let mut queue = vec![(0, a.len(), 0, b.len())];
    let mut matches = 0;
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let (mut best_i, mut best_j, mut best_size) = (alo, blo, 0);
        let mut previous: HashMap<usize, usize> = HashMap::new();
        for (i, c) in a.iter().enumerate().take(ahi).skip(alo) {
            let mut current = HashMap::new();
            if let Some(js) = positions.get(c) {
                for &j in js {
                    if j < blo {
                        continue;
                    }
                    if j >= bhi {
                        break;
                    }
                    let size = if j == 0 {
                        1
                    } else {
                        previous.get(&(j - 1)).copied().unwrap_or(0) + 1
                    };
                    current.insert(j, size);
                    if size > best_size {
                        best_i = i + 1 - size;
                        best_j = j + 1 - size;
                        best_size = size;
                    }
                }
            }
            previous = current;
        }
        while best_i > alo && best_j > blo && a[best_i - 1] == b[best_j - 1] {
            best_i -= 1;
            best_j -= 1;
            best_size += 1;
        }
        while best_i + best_size < ahi
            && best_j + best_size < bhi
            && a[best_i + best_size] == b[best_j + best_size]
        {
            best_size += 1;
        }
        if best_size > 0 {
            matches += best_size;
            if alo < best_i && blo < best_j {
                queue.push((alo, best_i, blo, best_j));
            }
            if best_i + best_size < ahi && best_j + best_size < bhi {
                queue.push((best_i + best_size, ahi, best_j + best_size, bhi));
            }
        }
    }
    2.0 * matches as f64 / (a.len() + b.len()) as f64
}
