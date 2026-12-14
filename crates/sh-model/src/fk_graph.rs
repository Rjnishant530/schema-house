//! The foreign-key graph of a schema: neighbourhoods, shortest join paths and
//! counts of relationships leaving a table subset (focus-views KTD1, KTD2, KTD12).
//!
//! Built from a [`SchemaModel`] alone, so nothing a diagram hides can affect it.
//!
//! - Nodes are every table and view in the schema.
//! - Each foreign key whose referenced table is in the schema is one edge from the
//!   referencing to the referenced table. Two keys between the same pair are two
//!   edges. Self-keys and keys to tables outside the schema are not edges.
//! - Edges are ordered by referencing table, then by key: keys of one table are
//!   ordered by their content (which is ordinal order in a normalized schema), then
//!   by ordinal, so the order of keys in `Table::foreign_keys` never changes a
//!   result. [`FkEdge::fk_index`] still names the key's position in that list.
//! - Every result is ordered, so equal input gives equal output.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::{QualifiedName, SchemaModel};

/// One foreign key between two distinct tables of the schema.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FkEdge {
    pub referencing: QualifiedName,
    pub referenced: QualifiedName,
    /// Index into the referencing table's `foreign_keys`.
    pub fk_index: usize,
}

impl FkEdge {
    /// The table at the other end from `table`: the referenced table when
    /// `table` is the referencing one, the referencing table otherwise.
    pub fn other(&self, table: &QualifiedName) -> &QualifiedName {
        if self.referencing == *table {
            &self.referenced
        } else {
            &self.referencing
        }
    }
}

/// Which keys a walk follows from a table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Direction {
    /// Keys in either direction.
    #[default]
    Both,
    /// Keys the table holds: the tables it references.
    Outgoing,
    /// Keys held by other tables: the tables that reference it.
    Incoming,
}

/// A breadth-first walk from `seeds`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NeighborhoodQuery {
    pub seeds: BTreeSet<QualifiedName>,
    /// Steps away from the seeds; 0 returns the seeds only.
    pub hops: usize,
    pub direction: Direction,
    /// Tables neither returned nor walked through. Seeds are never excluded.
    pub exclude: BTreeSet<QualifiedName>,
}

/// The tables a [`NeighborhoodQuery`] reached.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Neighborhood {
    /// Every table reached, with its hop count (seeds are 0).
    pub distance: BTreeMap<QualifiedName, usize>,
    /// For each table, the tables first reached through it. Ties go to the table
    /// that sorts first among those at the same distance. Only non-empty entries.
    pub introduced: BTreeMap<QualifiedName, BTreeSet<QualifiedName>>,
    /// Seeds that are not in the schema, in name order.
    pub unknown_seeds: Vec<QualifiedName>,
}

impl Neighborhood {
    /// The `n` non-seed tables that introduced the most tables, most first, ties
    /// by name. Tables that introduced none are left out.
    pub fn top_contributors(&self, n: usize) -> Vec<(QualifiedName, usize)> {
        let mut top: Vec<(QualifiedName, usize)> = self
            .introduced
            .iter()
            .filter(|(table, _)| self.distance.get(*table) != Some(&0))
            .map(|(table, reached)| (table.clone(), reached.len()))
            .collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        top.truncate(n);
        top
    }
}

/// A shortest-path search between two tables, keys taken in both directions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathQuery {
    pub from: QualifiedName,
    pub to: QualifiedName,
    /// Tables no path may pass through.
    pub avoid: BTreeSet<QualifiedName>,
    /// Most paths returned; the total is counted regardless.
    pub limit: usize,
}

/// The outcome of [`FkGraph::shortest_paths`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathSearch {
    /// Up to `limit` paths of the minimum length, ordered by table sequence, then
    /// by key order at each step. `total` is the number of shortest paths,
    /// saturating at `u64::MAX`.
    Found { paths: Vec<FkPath>, total: u64 },
    /// No path exists, or none avoids `avoided` (the query's avoid set, in name order).
    NoPath { avoided: Vec<QualifiedName> },
    /// `from` and `to` are the same table.
    SameTable,
    /// An endpoint is in the avoid set.
    AvoidsEndpoint(QualifiedName),
    /// An endpoint is not in the schema (`from` is checked first).
    Unknown(QualifiedName),
}

/// One shortest path: `tables[i]` and `tables[i + 1]` are joined by `steps[i]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FkPath {
    pub tables: Vec<QualifiedName>,
    pub steps: Vec<PathStep>,
}

/// One join of a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathStep {
    pub edge: FkEdge,
    /// True when the path goes from the referencing to the referenced table.
    pub along_key: bool,
    /// `(referencing column, referenced column)` pairs in key order. A key without
    /// referenced columns joins to the target's primary-key columns; pairs stop
    /// at the shorter list.
    pub joins: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
struct Edge {
    from: usize,
    to: usize,
    fk_index: usize,
    joins: Vec<(String, String)>,
}

/// The foreign-key graph of one schema. Owns its data; rebuild it when the schema changes.
#[derive(Debug, Clone, Default)]
pub struct FkGraph {
    names: Vec<QualifiedName>,
    index: BTreeMap<QualifiedName, usize>,
    edges: Vec<Edge>,
    /// Edge ids per node, ascending.
    outgoing: Vec<Vec<usize>>,
    incoming: Vec<Vec<usize>>,
}

impl FkGraph {
    pub fn new(schema: &SchemaModel) -> FkGraph {
        let names: Vec<QualifiedName> = schema.tables.keys().cloned().collect();
        let index: BTreeMap<QualifiedName, usize> = names
            .iter()
            .enumerate()
            .map(|(i, name)| (name.clone(), i))
            .collect();
        let mut edges = Vec::new();
        let mut outgoing = vec![Vec::new(); names.len()];
        let mut incoming = vec![Vec::new(); names.len()];
        for (from, table) in schema.tables.values().enumerate() {
            let keys = &table.foreign_keys;
            let mut order: Vec<usize> = (0..keys.len()).collect();
            order.sort_by(|&a, &b| keys[a].cmp(&keys[b]).then(a.cmp(&b)));
            for fk_index in order {
                let key = &keys[fk_index];
                let Some(&to) = index.get(&key.referenced_table) else {
                    continue;
                };
                if to == from {
                    continue;
                }
                let target_columns = if key.referenced_columns.is_empty() {
                    schema.tables[&key.referenced_table]
                        .primary_key
                        .as_ref()
                        .map_or(&[][..], |pk| pk.columns.as_slice())
                } else {
                    key.referenced_columns.as_slice()
                };
                let joins = key
                    .columns
                    .iter()
                    .zip(target_columns)
                    .map(|(a, b)| (a.clone(), b.clone()))
                    .collect();
                outgoing[from].push(edges.len());
                incoming[to].push(edges.len());
                edges.push(Edge {
                    from,
                    to,
                    fk_index,
                    joins,
                });
            }
        }
        FkGraph {
            names,
            index,
            edges,
            outgoing,
            incoming,
        }
    }

    /// Whether `table` is in the schema.
    pub fn contains(&self, table: &QualifiedName) -> bool {
        self.index.contains_key(table)
    }

    /// Every edge touching `table`, in either direction, in edge order.
    pub fn edges_of(&self, table: &QualifiedName) -> Vec<FkEdge> {
        let Some(&node) = self.index.get(table) else {
            return Vec::new();
        };
        let mut ids: Vec<usize> = self.outgoing[node]
            .iter()
            .chain(&self.incoming[node])
            .copied()
            .collect();
        ids.sort_unstable();
        ids.into_iter().map(|e| self.fk_edge(e)).collect()
    }

    /// Number of edges touching `table` in `direction`; 0 for an unknown table.
    pub fn degree(&self, table: &QualifiedName, direction: Direction) -> usize {
        self.index
            .get(table)
            .map_or(0, |&node| self.steps(node, direction).count())
    }

    /// Tables within `query.hops` of the seeds (see [`NeighborhoodQuery`]).
    pub fn neighborhood(&self, query: &NeighborhoodQuery) -> Neighborhood {
        let mut introduced: BTreeMap<usize, BTreeSet<QualifiedName>> = BTreeMap::new();
        let (distance, unknown_seeds) = self.walk(query, Some(&mut introduced));
        Neighborhood {
            distance: distance
                .iter()
                .enumerate()
                .filter_map(|(node, d)| d.map(|d| (self.names[node].clone(), d)))
                .collect(),
            introduced: introduced
                .into_iter()
                .map(|(node, reached)| (self.names[node].clone(), reached))
                .collect(),
            unknown_seeds,
        }
    }

    /// The tables [`FkGraph::neighborhood`] reaches (its `distance` keys),
    /// without recording which table introduced which.
    pub fn reach(&self, query: &NeighborhoodQuery) -> BTreeSet<QualifiedName> {
        let (distance, _) = self.walk(query, None);
        distance
            .iter()
            .enumerate()
            .filter(|(_, d)| d.is_some())
            .map(|(node, _)| self.names[node].clone())
            .collect()
    }

    /// The breadth-first walk behind [`FkGraph::neighborhood`]: each node's
    /// hop count and the unknown seeds, recording into `introduced` when
    /// given.
    fn walk(
        &self,
        query: &NeighborhoodQuery,
        mut introduced: Option<&mut BTreeMap<usize, BTreeSet<QualifiedName>>>,
    ) -> (Vec<Option<usize>>, Vec<QualifiedName>) {
        let mut unknown_seeds = Vec::new();
        let mut frontier = Vec::new();
        for seed in &query.seeds {
            match self.index.get(seed) {
                Some(&node) => frontier.push(node),
                None => unknown_seeds.push(seed.clone()),
            }
        }
        let mut excluded = vec![false; self.names.len()];
        for table in &query.exclude {
            if let Some(&node) = self.index.get(table) {
                excluded[node] = true;
            }
        }
        let mut distance: Vec<Option<usize>> = vec![None; self.names.len()];
        for &seed in &frontier {
            distance[seed] = Some(0);
        }
        for hop in 1..=query.hops {
            if frontier.is_empty() {
                break;
            }
            let mut next = Vec::new();
            // `frontier` is in name order, so the first table to reach another wins.
            for &node in &frontier {
                for (_, other) in self.steps(node, query.direction) {
                    if excluded[other] || distance[other].is_some() {
                        continue;
                    }
                    distance[other] = Some(hop);
                    if let Some(introduced) = introduced.as_deref_mut() {
                        introduced
                            .entry(node)
                            .or_default()
                            .insert(self.names[other].clone());
                    }
                    next.push(other);
                }
            }
            next.sort_unstable();
            frontier = next;
        }
        (distance, unknown_seeds)
    }

    /// Minimum-length paths between two tables (see [`PathSearch`]). The walk is
    /// restricted to edges on some shortest route and stops at `query.limit`, so
    /// a hub with many equal paths stays cheap.
    pub fn shortest_paths(&self, query: &PathQuery) -> PathSearch {
        let Some(&from) = self.index.get(&query.from) else {
            return PathSearch::Unknown(query.from.clone());
        };
        let Some(&to) = self.index.get(&query.to) else {
            return PathSearch::Unknown(query.to.clone());
        };
        if from == to {
            return PathSearch::SameTable;
        }
        for end in [&query.from, &query.to] {
            if query.avoid.contains(end) {
                return PathSearch::AvoidsEndpoint(end.clone());
            }
        }
        let mut blocked = vec![false; self.names.len()];
        for table in &query.avoid {
            if let Some(&node) = self.index.get(table) {
                blocked[node] = true;
            }
        }
        let from_start = self.distances(from, &blocked);
        let Some(length) = from_start[to] else {
            return PathSearch::NoPath {
                avoided: query.avoid.iter().cloned().collect(),
            };
        };
        let to_end = self.distances(to, &blocked);
        let on_route = |a: usize, b: usize| matches!((from_start[a], to_end[b]), (Some(x), Some(y)) if x + 1 + y == length);

        // Shortest-route successors of `node`: distinct next tables in name order,
        // each with its edges (and whether the step follows the key) in edge order.
        let successors = |node: usize| -> Vec<(usize, Vec<(usize, bool)>)> {
            let mut next: BTreeMap<usize, Vec<(usize, bool)>> = BTreeMap::new();
            for (edge, other) in self.steps(node, Direction::Both) {
                if on_route(node, other) {
                    next.entry(other)
                        .or_default()
                        .push((edge, self.edges[edge].from == node));
                }
            }
            next.into_iter()
                .map(|(other, mut edges)| {
                    edges.sort_unstable();
                    (other, edges)
                })
                .collect()
        };

        // Path counts, level by level along the distance from `from`.
        let mut count = vec![0u64; self.names.len()];
        count[from] = 1;
        let mut level = vec![from];
        for _ in 0..length {
            let mut next = BTreeSet::new();
            for &node in &level {
                for (other, edges) in successors(node) {
                    let add = count[node].saturating_mul(edges.len() as u64);
                    count[other] = count[other].saturating_add(add);
                    next.insert(other);
                }
            }
            level = next.into_iter().collect();
        }
        let total = count[to];

        // Depth-first over table sequences in order; every branch reaches `to`.
        let mut paths = Vec::new();
        let mut stack = vec![(successors(from), 0usize)];
        while paths.len() < query.limit {
            let Some((choices, position)) = stack.last_mut() else {
                break;
            };
            if *position >= choices.len() {
                stack.pop();
                continue;
            }
            *position += 1;
            let next = choices[*position - 1].0;
            if next == to {
                let hops: Vec<&[(usize, bool)]> = stack
                    .iter()
                    .map(|(choices, position)| choices[position - 1].1.as_slice())
                    .collect();
                self.push_paths(from, &hops, query.limit, &mut paths);
            } else {
                stack.push((successors(next), 0));
            }
        }
        PathSearch::Found { paths, total }
    }

    /// For each member in the schema, the number of edges between it and a table
    /// that is not a member (KTD12). Members not in the schema are left out.
    pub fn outside_counts(
        &self,
        members: &BTreeSet<QualifiedName>,
    ) -> BTreeMap<QualifiedName, usize> {
        let mut member = vec![false; self.names.len()];
        let nodes: Vec<usize> = members
            .iter()
            .filter_map(|table| self.index.get(table).copied())
            .collect();
        for &node in &nodes {
            member[node] = true;
        }
        nodes
            .into_iter()
            .map(|node| {
                let outside = self
                    .steps(node, Direction::Both)
                    .filter(|&(_, other)| !member[other])
                    .count();
                (self.names[node].clone(), outside)
            })
            .collect()
    }

    /// `(edge id, other table)` for each edge of `node` in `direction`.
    fn steps(&self, node: usize, direction: Direction) -> impl Iterator<Item = (usize, usize)> {
        let out: &[usize] = match direction {
            Direction::Both | Direction::Outgoing => &self.outgoing[node],
            Direction::Incoming => &[],
        };
        let inc: &[usize] = match direction {
            Direction::Both | Direction::Incoming => &self.incoming[node],
            Direction::Outgoing => &[],
        };
        out.iter()
            .map(|&e| (e, self.edges[e].to))
            .chain(inc.iter().map(|&e| (e, self.edges[e].from)))
    }

    /// Hop counts from `start`, keys taken both ways, never entering `blocked`.
    fn distances(&self, start: usize, blocked: &[bool]) -> Vec<Option<usize>> {
        let mut distance = vec![None; self.names.len()];
        distance[start] = Some(0);
        let mut queue = VecDeque::from([(start, 0)]);
        while let Some((node, d)) = queue.pop_front() {
            for (_, other) in self.steps(node, Direction::Both) {
                if !blocked[other] && distance[other].is_none() {
                    distance[other] = Some(d + 1);
                    queue.push_back((other, d + 1));
                }
            }
        }
        distance
    }

    /// Appends the paths of one table sequence, one per combination of edges
    /// (first step most significant), until `limit` paths are held.
    fn push_paths(
        &self,
        from: usize,
        hops: &[&[(usize, bool)]],
        limit: usize,
        out: &mut Vec<FkPath>,
    ) {
        let mut pick = vec![0usize; hops.len()];
        while out.len() < limit {
            let mut tables = vec![self.names[from].clone()];
            let mut steps = Vec::with_capacity(hops.len());
            for (choices, &i) in hops.iter().zip(&pick) {
                let (edge, along_key) = choices[i];
                let data = &self.edges[edge];
                let next = if along_key { data.to } else { data.from };
                tables.push(self.names[next].clone());
                steps.push(PathStep {
                    edge: self.fk_edge(edge),
                    along_key,
                    joins: data.joins.clone(),
                });
            }
            out.push(FkPath { tables, steps });
            let Some(i) = (0..hops.len()).rev().find(|&i| pick[i] + 1 < hops[i].len()) else {
                return;
            };
            pick[i] += 1;
            pick[i + 1..].fill(0);
        }
    }

    fn fk_edge(&self, edge: usize) -> FkEdge {
        let data = &self.edges[edge];
        FkEdge {
            referencing: self.names[data.from].clone(),
            referenced: self.names[data.to].clone(),
            fk_index: data.fk_index,
        }
    }
}
