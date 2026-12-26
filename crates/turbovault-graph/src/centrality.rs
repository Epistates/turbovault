//! Centrality: which notes the link graph is organized around.
//!
//! Three measures, each between 0 and 1:
//!
//! - **Betweenness**: the share of shortest paths between two other notes
//!   that pass through this one (Brandes' algorithm). A note that joins two
//!   groups scores high; a note at the end of a chain, or inside a group
//!   where everything links everything, scores 0.
//! - **Closeness**: how few links away the rest of the vault is. It is the
//!   share of the other notes this one can reach, divided by its average
//!   distance to them (the Wasserman and Faust form, which stays meaningful
//!   when the vault is in several pieces). A note linked to every other note
//!   scores 1, an orphan 0.
//! - **Eigenvector**: being linked with well-linked notes, found by power
//!   iteration and scaled so the highest note has 1. In a vault of several
//!   unconnected groups it concentrates on the most densely linked one.
//!
//! A link connects two notes whichever of them wrote it, so all three read
//! the graph as undirected, as the related-notes search and the isolated
//! clusters do. Read by direction, most of a vault is unreachable from most
//! notes (every dead end, every note nothing links to), and closeness and
//! eigenvector centrality say little about it.
//!
//! Betweenness and closeness need a breadth-first search from every note,
//! which grows with notes times links. Up to [`EXACT_CENTRALITY_LIMIT`] notes
//! that is what runs. Above it, each connected group is searched from a fixed
//! sample of its notes instead (pivot sampling, after Brandes and Pich) and
//! the two measures are estimates; [`Centrality::sampled_sources`] says so.
//! The sample is chosen by a hash of each note's path, so it is the same on
//! every call.

use crate::graph::LinkGraph;
use std::collections::VecDeque;
use std::path::PathBuf;

/// The most notes a vault can have and still get exact betweenness and
/// closeness.
///
/// The exact figures take one search of the graph from every note, so their
/// cost grows with the square of the vault: a vault ten times the size takes
/// a hundred times as long. A sampled vault takes 256 searches whatever its
/// size, which is fewer than this limit by a factor of eight. So the
/// estimate for a vault just over the limit costs about an eighth of
/// the exact answer just under it, and a vault has to reach about 16,000
/// notes before an estimate costs what the exact answer costs here.
pub const EXACT_CENTRALITY_LIMIT: usize = 2_000;

/// How many notes a sampled vault is searched from, shared among its
/// connected groups by size. The error of a sampled figure shrinks with the
/// square root of this and the cost grows with it. The tests hold a sample
/// of 256 to within 10% of the exact closeness for every note of a 600-note
/// graph, and of the exact betweenness for its most central note, which
/// stays on top.
const SAMPLED_SOURCES: usize = 256;

/// The fewest notes any connected group of a sampled vault is searched from
/// (all of them, when it has fewer), so a small group's figures don't rest on
/// one or two searches.
const MIN_SOURCES_PER_GROUP: usize = 32;

/// The most rounds of power iteration, should it not settle first.
const EIGENVECTOR_ROUNDS: usize = 100;

/// Power iteration has settled when no note's score moved by more than this.
const EIGENVECTOR_TOLERANCE: f64 = 1e-9;

/// One note's centrality. See the [module documentation](self) for what each
/// measure means.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct NoteCentrality {
    /// The note.
    pub path: PathBuf,
    /// The share of shortest paths between other notes that pass through
    /// this one, 0 to 1.
    pub betweenness: f64,
    /// The share of other notes this one reaches, over its average distance
    /// to them, 0 to 1.
    pub closeness: f64,
    /// How well linked the notes it is linked with are, 0 to 1, where the
    /// highest note in the vault has 1.
    pub eigenvector: f64,
}

/// Every note's centrality, from [`LinkGraph::centrality`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Centrality {
    /// One entry per note, in the order of [`LinkGraph::all_files`].
    pub notes: Vec<NoteCentrality>,
    /// `None` when betweenness and closeness are exact. In a vault of more
    /// than [`EXACT_CENTRALITY_LIMIT`] notes they are estimates, and this is
    /// how many notes the searches behind them started from.
    pub sampled_sources: Option<usize>,
}

impl LinkGraph {
    /// Betweenness, closeness and eigenvector centrality for every note.
    ///
    /// Exact up to [`EXACT_CENTRALITY_LIMIT`] notes. In a larger vault,
    /// betweenness and closeness are estimated from a fixed sample of notes,
    /// the same ones on every call, and [`Centrality::sampled_sources`] is
    /// set.
    pub fn centrality(&self) -> Centrality {
        self.centrality_exact_up_to(EXACT_CENTRALITY_LIMIT)
    }

    /// [`Self::centrality`] with the vault size above which it samples.
    pub(crate) fn centrality_exact_up_to(&self, exact_limit: usize) -> Centrality {
        let (paths, pairs) = self.link_pairs();
        let links = Adjacency::new(paths.len(), &pairs);
        // The sample is chosen by a hash of each note's path inside the
        // vault, so it doesn't change from call to call or with where the
        // vault is, and adding a note moves at most one note in or out.
        let ranks: Vec<u64> = paths
            .iter()
            .map(|path| sample_rank(self.relative(path)))
            .collect();
        let paths_measured = shortest_path_measures(&links, &ranks, exact_limit);
        let eigenvector = eigenvector(&links);
        Centrality {
            notes: paths
                .into_iter()
                .enumerate()
                .map(|(note, path)| NoteCentrality {
                    path: path.clone(),
                    betweenness: paths_measured.betweenness[note],
                    closeness: paths_measured.closeness[note],
                    eigenvector: eigenvector[note],
                })
                .collect(),
            sampled_sources: paths_measured.sampled_sources,
        }
    }
}

/// Where a note falls in the order samples are taken in: a fixed hash
/// (FNV-1a, then a finishing mix) of its path's components.
fn sample_rank(path: &std::path::Path) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for component in path.components() {
        for byte in component.as_os_str().as_encoded_bytes().iter().chain(b"/") {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
    hash ^ (hash >> 33)
}

/// Which notes each note shares a link with, in either direction, each once.
struct Adjacency {
    /// `neighbours[starts[v]..starts[v + 1]]` are the notes linked with `v`.
    starts: Vec<usize>,
    neighbours: Vec<u32>,
}

impl Adjacency {
    /// `count` notes joined by `pairs`. A pair given twice, or once in each
    /// direction, is one connection.
    fn new(count: usize, pairs: &[(u32, u32)]) -> Self {
        let mut both: Vec<(u32, u32)> = pairs
            .iter()
            .filter(|(a, b)| a != b)
            .flat_map(|&(a, b)| [(a, b), (b, a)])
            .collect();
        both.sort_unstable();
        both.dedup();
        let mut starts = vec![0usize; count + 1];
        for &(from, _) in &both {
            starts[from as usize + 1] += 1;
        }
        for v in 0..count {
            starts[v + 1] += starts[v];
        }
        Self {
            starts,
            neighbours: both.into_iter().map(|(_, to)| to).collect(),
        }
    }

    fn len(&self) -> usize {
        self.starts.len() - 1
    }

    fn of(&self, note: usize) -> &[u32] {
        &self.neighbours[self.starts[note]..self.starts[note + 1]]
    }

    /// The connected groups of notes, each in ascending order.
    fn groups(&self) -> Vec<Vec<u32>> {
        let mut seen = vec![false; self.len()];
        let mut groups = Vec::new();
        let mut queue = VecDeque::new();
        for start in 0..self.len() {
            if seen[start] {
                continue;
            }
            seen[start] = true;
            queue.push_back(start as u32);
            let mut group = Vec::new();
            while let Some(note) = queue.pop_front() {
                group.push(note);
                for &next in self.of(note as usize) {
                    if !seen[next as usize] {
                        seen[next as usize] = true;
                        queue.push_back(next);
                    }
                }
            }
            group.sort_unstable();
            groups.push(group);
        }
        groups
    }
}

/// Betweenness and closeness for every note.
struct PathMeasures {
    betweenness: Vec<f64>,
    closeness: Vec<f64>,
    /// How many notes were searched from, when that was not all of them.
    sampled_sources: Option<usize>,
}

/// Betweenness and closeness from breadth-first searches: from every note
/// when there are at most `exact_limit`, otherwise from the notes of each
/// connected group with the lowest `ranks`.
///
/// A search from one note gives its distance to every note it reaches, and
/// (Brandes' accumulation) how much every note on the way lies between it
/// and the rest. Shortest paths never leave a connected group, so each group
/// is worked out from its own sources: a group's betweenness sums are scaled
/// up by the share of its notes that were searched from, and a note's
/// average distance is taken over the sources that reached it.
fn shortest_path_measures(links: &Adjacency, ranks: &[u64], exact_limit: usize) -> PathMeasures {
    let count = links.len();
    let mut betweenness = vec![0.0f64; count];
    let mut closeness = vec![0.0f64; count];
    let sampling = count > exact_limit;
    let mut sources_used = 0usize;
    let mut sampled = false;

    let mut search = Search::new(count);
    // Distance to the sources that reached each note, and how many did.
    let mut distance_sum = vec![0u64; count];
    let mut reached_by = vec![0u32; count];

    for group in links.groups() {
        let size = group.len();
        if size < 2 {
            continue; // An unlinked note is between nothing and near nothing.
        }
        let sources: Vec<u32> = if sampling {
            let share = (SAMPLED_SOURCES * size).div_ceil(count);
            let wanted = share.max(MIN_SOURCES_PER_GROUP).min(size);
            let mut by_rank = group.clone();
            if wanted < size {
                by_rank.sort_unstable_by_key(|&note| (ranks[note as usize], note));
                by_rank.truncate(wanted);
                sampled = true;
            }
            by_rank
        } else {
            group.clone()
        };
        sources_used += sources.len();
        let scale = size as f64 / sources.len() as f64;

        for &source in &sources {
            search.run(links, source);
            for &note in &search.order {
                let note = note as usize;
                if note != source as usize {
                    betweenness[note] += search.dependency[note] * scale;
                    distance_sum[note] += u64::from(search.distance[note]);
                    reached_by[note] += 1;
                }
            }
            search.reset();
        }

        for &note in &group {
            let note = note as usize;
            if reached_by[note] > 0 && count > 1 {
                let average_distance = distance_sum[note] as f64 / f64::from(reached_by[note]);
                let reachable = (size - 1) as f64 / (count - 1) as f64;
                closeness[note] = reachable / average_distance;
            }
        }
    }

    // Each pair of notes was counted from both ends, and there are
    // (n - 1)(n - 2) / 2 pairs a note could lie between.
    if count > 2 {
        let pairs = ((count - 1) * (count - 2)) as f64;
        for value in &mut betweenness {
            *value = (*value / pairs).min(1.0);
        }
    } else {
        betweenness.fill(0.0);
    }

    PathMeasures {
        betweenness,
        closeness,
        sampled_sources: sampled.then_some(sources_used),
    }
}

/// One breadth-first search with Brandes' accumulation, and the buffers it
/// reuses from one source to the next.
struct Search {
    /// Distance from the source; `UNREACHED` for a note not reached.
    distance: Vec<u32>,
    /// How many shortest paths lead from the source to each note. A count
    /// can outgrow any integer, so it is kept as a float.
    paths: Vec<f64>,
    /// How much of the source's shortest paths to the notes beyond it pass
    /// through each note.
    dependency: Vec<f64>,
    /// The notes reached, nearest first.
    order: Vec<u32>,
    queue: VecDeque<u32>,
}

const UNREACHED: u32 = u32::MAX;

impl Search {
    fn new(count: usize) -> Self {
        Self {
            distance: vec![UNREACHED; count],
            paths: vec![0.0; count],
            dependency: vec![0.0; count],
            order: Vec::new(),
            queue: VecDeque::new(),
        }
    }

    fn run(&mut self, links: &Adjacency, source: u32) {
        self.distance[source as usize] = 0;
        self.paths[source as usize] = 1.0;
        self.queue.push_back(source);
        while let Some(note) = self.queue.pop_front() {
            self.order.push(note);
            let next_distance = self.distance[note as usize] + 1;
            for &next in links.of(note as usize) {
                let next = next as usize;
                if self.distance[next] == UNREACHED {
                    self.distance[next] = next_distance;
                    self.queue.push_back(next as u32);
                }
                if self.distance[next] == next_distance {
                    self.paths[next] += self.paths[note as usize];
                }
            }
        }
        // Farthest first: a note passes back to each note one step nearer
        // the source its share of what lies beyond it. Guard against
        // `inf * 0.0 = NaN` when a graph has >=1,024 serial diamonds.
        for &note in self.order.iter().rev() {
            let note = note as usize;
            let p_note = self.paths[note];
            if p_note <= 0.0 || !p_note.is_finite() {
                continue;
            }
            let share = (1.0 + self.dependency[note]) / p_note;
            if !share.is_finite() || share == 0.0 {
                continue;
            }
            for &nearer in links.of(note) {
                let nearer = nearer as usize;
                if self.distance[nearer] + 1 == self.distance[note] {
                    let contrib = self.paths[nearer] * share;
                    if contrib.is_finite() {
                        self.dependency[nearer] += contrib;
                    }
                }
            }
        }
    }

    /// Clear what the last search touched, and nothing else.
    fn reset(&mut self) {
        for &note in &self.order {
            let note = note as usize;
            self.distance[note] = UNREACHED;
            self.paths[note] = 0.0;
            self.dependency[note] = 0.0;
        }
        self.order.clear();
    }
}

/// Eigenvector centrality by power iteration, scaled so the highest note has
/// 1. All zeros when no note is linked.
///
/// Each round a note takes its own score plus its neighbours'. Keeping its
/// own score is the same as iterating on the adjacency matrix plus the
/// identity, which has the same eigenvectors and, unlike the plain matrix,
/// settles on a graph with no odd cycle (a chain, a star, a tree).
fn eigenvector(links: &Adjacency) -> Vec<f64> {
    let count = links.len();
    if links.neighbours.is_empty() {
        return vec![0.0; count];
    }
    let mut scores = vec![1.0f64; count];
    let mut next = vec![0.0f64; count];
    for _ in 0..EIGENVECTOR_ROUNDS {
        let mut highest = 0.0f64;
        for note in 0..count {
            let sum: f64 = scores[note]
                + links
                    .of(note)
                    .iter()
                    .map(|&linked| scores[linked as usize])
                    .sum::<f64>();
            next[note] = sum;
            highest = highest.max(sum);
        }
        let mut moved = 0.0f64;
        for note in 0..count {
            next[note] /= highest;
            moved = moved.max((next[note] - scores[note]).abs());
        }
        std::mem::swap(&mut scores, &mut next);
        if moved < EIGENVECTOR_TOLERANCE {
            break;
        }
    }
    scores
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Betweenness, closeness and eigenvector centrality of `count` notes
    /// joined by `pairs`, exact.
    fn measure(count: usize, pairs: &[(u32, u32)]) -> (Vec<f64>, Vec<f64>, Vec<f64>) {
        let links = Adjacency::new(count, pairs);
        let ranks: Vec<u64> = (0..count as u64).collect();
        let measured = shortest_path_measures(&links, &ranks, usize::MAX);
        assert_eq!(measured.sampled_sources, None);
        (
            measured.betweenness,
            measured.closeness,
            eigenvector(&links),
        )
    }

    fn assert_close(found: f64, expected: f64, what: &str) {
        assert!(
            (found - expected).abs() < 1e-6,
            "{what}: found {found}, expected {expected}"
        );
    }

    /// Two groups of four notes, every note in a group linked with the other
    /// three, joined through note 8: 0 - 8 - 4.
    fn two_cliques_and_a_bridge() -> Vec<(u32, u32)> {
        let mut pairs = Vec::new();
        for group in [0u32, 4] {
            for a in group..group + 4 {
                for b in a + 1..group + 4 {
                    pairs.push((a, b));
                }
            }
        }
        pairs.extend([(0, 8), (8, 4)]);
        pairs
    }

    #[test]
    fn a_chain_is_centred_on_its_middle() {
        // 0 - 1 - 2 - 3 - 4
        let (betweenness, closeness, eigenvector) = measure(5, &[(0, 1), (1, 2), (2, 3), (3, 4)]);
        // Of the 6 pairs of other notes, note 2 is between 4 (0-3, 0-4, 1-3,
        // 1-4), note 1 between 3 (0-2, 0-3, 0-4), an end between none.
        for (note, between) in [0.0, 3.0, 4.0, 3.0, 0.0].into_iter().enumerate() {
            assert_close(betweenness[note], between / 6.0, "betweenness");
        }
        // Total distance to the other four: 10 from an end, 7 next to it, 6
        // from the middle.
        for (note, total) in [10.0, 7.0, 6.0, 7.0, 10.0].into_iter().enumerate() {
            assert_close(closeness[note], 4.0 / total, "closeness");
        }
        // The principal eigenvector of a path of five is 1 : √3 : 2 : √3 : 1.
        let root3 = 3.0f64.sqrt();
        for (note, share) in [1.0, root3, 2.0, root3, 1.0].into_iter().enumerate() {
            assert_close(eigenvector[note], share / 2.0, "eigenvector");
        }
    }

    #[test]
    fn a_star_is_centred_on_its_hub() {
        // Note 0 linked with each of 1..=6, in one direction or the other.
        let pairs: Vec<(u32, u32)> = (1..=6)
            .map(|leaf| if leaf % 2 == 0 { (0, leaf) } else { (leaf, 0) })
            .collect();
        let (betweenness, closeness, eigenvector) = measure(7, &pairs);
        // Every path between two leaves crosses the hub.
        assert_close(betweenness[0], 1.0, "hub betweenness");
        assert_close(closeness[0], 1.0, "hub closeness");
        assert_close(eigenvector[0], 1.0, "hub eigenvector");
        for leaf in 1..=6 {
            assert_close(betweenness[leaf], 0.0, "leaf betweenness");
            // One step to the hub, two to each of the five other leaves.
            assert_close(closeness[leaf], 6.0 / 11.0, "leaf closeness");
            // Hub to leaf is √6 to 1.
            assert_close(eigenvector[leaf], 1.0 / 6.0f64.sqrt(), "leaf eigenvector");
        }
    }

    #[test]
    fn a_bridge_between_two_cliques_carries_the_paths_between_them() {
        let (betweenness, closeness, eigenvector) = measure(9, &two_cliques_and_a_bridge());
        // 28 pairs of other notes. The bridge is on all 16 that have a note
        // in each group. Note 0 is on the 15 from its three group mates to
        // the bridge and the far group. Notes 1 to 3 are on none.
        assert_close(betweenness[8], 16.0 / 28.0, "bridge betweenness");
        assert_close(betweenness[0], 15.0 / 28.0, "gateway betweenness");
        assert_close(betweenness[4], 15.0 / 28.0, "gateway betweenness");
        for member in [1, 2, 3, 5, 6, 7] {
            assert_close(betweenness[member], 0.0, "member betweenness");
        }
        // Total distances: 14 from the bridge, 15 from a gateway, 20 from a
        // member.
        assert_close(closeness[8], 8.0 / 14.0, "bridge closeness");
        assert_close(closeness[0], 8.0 / 15.0, "gateway closeness");
        assert_close(closeness[1], 8.0 / 20.0, "member closeness");
        // The gateways are the best linked, and the two sides mirror each
        // other.
        assert_close(eigenvector[0], 1.0, "gateway eigenvector");
        assert_close(eigenvector[4], 1.0, "gateway eigenvector");
        assert_close(eigenvector[1], eigenvector[5], "mirrored members");
        assert!(eigenvector[1] < eigenvector[0]);
        assert!(eigenvector[8] < eigenvector[1], "the bridge has two links");
    }

    #[test]
    fn unlinked_notes_and_separate_groups_score_within_their_group() {
        // 0 - 1 - 2, 3 - 4, and 5 on its own.
        let (betweenness, closeness, eigenvector) = measure(6, &[(0, 1), (1, 2), (3, 4)]);
        // Note 1 is between one of the 10 pairs of other notes.
        assert_close(betweenness[1], 1.0 / 10.0, "betweenness");
        // It reaches 2 of the 5 other notes, each one step away.
        assert_close(closeness[1], 2.0 / 5.0, "closeness");
        // Notes 3 and 4 reach 1 of 5, one step away.
        assert_close(closeness[3], 1.0 / 5.0, "closeness");
        for measure in [&betweenness, &closeness, &eigenvector] {
            assert_close(measure[5], 0.0, "an unlinked note");
        }
        // The chain is the better linked group, so the pair fades out.
        assert_close(eigenvector[1], 1.0, "eigenvector");
        assert!(eigenvector[3] < 1e-6);
    }

    #[test]
    fn a_vault_with_no_links_scores_nothing() {
        let (betweenness, closeness, eigenvector) = measure(3, &[]);
        for measure in [betweenness, closeness, eigenvector] {
            assert_eq!(measure, [0.0, 0.0, 0.0]);
        }
        let (betweenness, closeness, eigenvector) = measure(0, &[]);
        assert!(betweenness.is_empty() && closeness.is_empty() && eigenvector.is_empty());
    }

    #[test]
    fn repeated_and_mutual_links_count_once() {
        let once = measure(3, &[(0, 1), (1, 2)]);
        let repeated = measure(3, &[(0, 1), (1, 0), (0, 1), (1, 2), (2, 1), (1, 1)]);
        assert_eq!(once, repeated);
    }

    /// A deterministic generator, as the graph's own tests use.
    struct XorShift(u64);

    impl XorShift {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    /// Brandes' accumulation against the definition: for every pair of
    /// notes, the share of their shortest paths through each other note,
    /// counted from all-pairs distances and path counts.
    #[test]
    fn betweenness_matches_counting_shortest_paths() {
        let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
        for _ in 0..20 {
            let count = 2 + rng.below(12);
            let pairs: Vec<(u32, u32)> = (0..rng.below(count * 2))
                .map(|_| (rng.below(count) as u32, rng.below(count) as u32))
                .collect();
            let links = Adjacency::new(count, &pairs);
            let (betweenness, closeness, _) = measure(count, &pairs);

            // Distances and shortest path counts by breadth-first search.
            let mut distance = vec![vec![usize::MAX; count]; count];
            let mut paths = vec![vec![0.0f64; count]; count];
            for source in 0..count {
                distance[source][source] = 0;
                paths[source][source] = 1.0;
                let mut queue = VecDeque::from([source]);
                while let Some(note) = queue.pop_front() {
                    for &next in links.of(note) {
                        let next = next as usize;
                        if distance[source][next] == usize::MAX {
                            distance[source][next] = distance[source][note] + 1;
                            queue.push_back(next);
                        }
                        if distance[source][next] == distance[source][note] + 1 {
                            paths[source][next] += paths[source][note];
                        }
                    }
                }
            }
            for note in 0..count {
                let mut between = 0.0;
                let mut total = 0usize;
                let mut reached = 0usize;
                for a in 0..count {
                    if a != note && distance[note][a] != usize::MAX {
                        total += distance[note][a];
                        reached += 1;
                    }
                    for b in a + 1..count {
                        if a == note || b == note || distance[a][b] == usize::MAX {
                            continue;
                        }
                        if distance[a][note] != usize::MAX
                            && distance[note][b] != usize::MAX
                            && distance[a][note] + distance[note][b] == distance[a][b]
                        {
                            between += paths[a][note] * paths[note][b] / paths[a][b];
                        }
                    }
                }
                let pairs_of_others = ((count - 1) * (count.max(2) - 2)) as f64 / 2.0;
                let expected = if pairs_of_others > 0.0 {
                    between / pairs_of_others
                } else {
                    0.0
                };
                assert_close(betweenness[note], expected, "betweenness");
                let expected = if reached > 0 {
                    (reached as f64 / (count - 1) as f64) * (reached as f64 / total as f64)
                } else {
                    0.0
                };
                assert_close(closeness[note], expected, "closeness");
            }
        }
    }

    /// A ring of `count` notes with a few chords: one connected group.
    fn ring_with_chords(count: usize) -> Vec<(u32, u32)> {
        let mut rng = XorShift(0x2545_f491_4f6c_dd1d);
        let mut pairs: Vec<(u32, u32)> = (0..count)
            .map(|note| (note as u32, ((note + 1) % count) as u32))
            .collect();
        pairs.extend((0..count / 2).map(|_| (rng.below(count) as u32, rng.below(count) as u32)));
        // A hub, so the sample has something to find.
        pairs.extend((0..count).step_by(7).map(|note| (0, note as u32)));
        pairs
    }

    #[test]
    fn a_sampled_estimate_is_flagged_repeatable_and_close() {
        let count = 600;
        let pairs = ring_with_chords(count);
        let links = Adjacency::new(count, &pairs);
        let ranks: Vec<u64> = (0..count)
            .map(|note| sample_rank(std::path::Path::new(&format!("notes/n{note}.md"))))
            .collect();

        let exact = shortest_path_measures(&links, &ranks, usize::MAX);
        let sampled = shortest_path_measures(&links, &ranks, count - 1);
        assert_eq!(exact.sampled_sources, None);
        assert_eq!(sampled.sampled_sources, Some(SAMPLED_SOURCES));
        let again = shortest_path_measures(&links, &ranks, count - 1);
        assert_eq!(sampled.betweenness, again.betweenness);
        assert_eq!(sampled.closeness, again.closeness);

        // The hub is the most central note either way, and the estimates
        // are near the exact figures.
        let top = |values: &[f64]| {
            (0..count)
                .max_by(|&a, &b| values[a].total_cmp(&values[b]))
                .unwrap()
        };
        assert_eq!(top(&exact.betweenness), 0);
        assert_eq!(top(&sampled.betweenness), 0);
        assert!((sampled.betweenness[0] - exact.betweenness[0]).abs() < 0.1 * exact.betweenness[0]);
        for note in 0..count {
            assert!(
                (sampled.closeness[note] - exact.closeness[note]).abs()
                    < 0.1 * exact.closeness[note],
                "closeness of note {note}: {} sampled, {} exact",
                sampled.closeness[note],
                exact.closeness[note]
            );
        }
    }

    #[test]
    fn small_groups_of_a_sampled_vault_are_still_exact() {
        // A large ring, and a chain of three notes apart from it.
        let count = 500;
        let mut pairs: Vec<(u32, u32)> = (0..count - 3)
            .map(|note| (note as u32, ((note + 1) % (count - 3)) as u32))
            .collect();
        let (a, b, c) = (count as u32 - 3, count as u32 - 2, count as u32 - 1);
        pairs.extend([(a, b), (b, c)]);
        let links = Adjacency::new(count, &pairs);
        let ranks: Vec<u64> = (0..count as u64).rev().collect();

        let exact = shortest_path_measures(&links, &ranks, usize::MAX);
        let sampled = shortest_path_measures(&links, &ranks, 100);
        assert!(sampled.sampled_sources.is_some());
        for note in [a, b, c] {
            let note = note as usize;
            assert_close(
                sampled.betweenness[note],
                exact.betweenness[note],
                "betweenness",
            );
            assert_close(sampled.closeness[note], exact.closeness[note], "closeness");
        }
        assert!(exact.betweenness[b as usize] > 0.0);
    }
}
