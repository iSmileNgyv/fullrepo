//! Commit-DAG queries over both `parent` and `mergeParent` (DESIGN §5.1).

use crate::error::Result;
use crate::repo::Repository;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};

#[derive(Clone)]
struct Node {
    parents: Vec<String>,
    time: i64,
}

/// Lazily loads commit headers and answers ancestry questions.
pub struct Graph<'r> {
    repo: &'r Repository,
    nodes: HashMap<String, Node>,
}

impl<'r> Graph<'r> {
    pub fn new(repo: &'r Repository) -> Self {
        Graph {
            repo,
            nodes: HashMap::new(),
        }
    }

    fn node(&mut self, id: &str) -> Result<&Node> {
        if !self.nodes.contains_key(id) {
            let c = self.repo.read_commit(id)?;
            let n = Node {
                parents: c.parents().map(str::to_string).collect(),
                time: c.time_millis(),
            };
            self.nodes.insert(id.to_string(), n);
        }
        Ok(&self.nodes[id])
    }

    /// Parents of `id` (first parent first).
    pub fn parents(&mut self, id: &str) -> Result<Vec<String>> {
        Ok(self.node(id)?.parents.clone())
    }

    /// Timestamp (unix millis) of `id`.
    pub fn time(&mut self, id: &str) -> Result<i64> {
        Ok(self.node(id)?.time)
    }

    /// All ancestors of the given commits, including themselves.
    pub fn ancestors(&mut self, starts: &[String]) -> Result<HashSet<String>> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut q: VecDeque<String> = starts.iter().cloned().collect();
        while let Some(id) = q.pop_front() {
            if !seen.insert(id.clone()) {
                continue;
            }
            for p in self.parents(&id)? {
                if !seen.contains(&p) {
                    q.push_back(p);
                }
            }
        }
        Ok(seen)
    }

    /// Is `a` an ancestor of (or equal to) `b`?
    pub fn is_ancestor(&mut self, a: &str, b: &str) -> Result<bool> {
        if a == b {
            return Ok(true);
        }
        let mut seen: HashSet<String> = HashSet::new();
        let mut q: VecDeque<String> = VecDeque::from([b.to_string()]);
        while let Some(id) = q.pop_front() {
            if id == a {
                return Ok(true);
            }
            if !seen.insert(id.clone()) {
                continue;
            }
            q.extend(self.parents(&id)?);
        }
        Ok(false)
    }

    /// Best common ancestors of `a` and `b`: commits reachable from both that are not an
    /// ancestor of another such commit. Sorted newest first (ties by id).
    pub fn merge_bases(&mut self, a: &str, b: &str) -> Result<Vec<String>> {
        let anc_a = self.ancestors(&[a.to_string()])?;
        let anc_b = self.ancestors(&[b.to_string()])?;
        let common: HashSet<String> = anc_a.intersection(&anc_b).cloned().collect();
        // Anything reachable from a parent of a common commit is not "best".
        let mut stale: HashSet<String> = HashSet::new();
        let mut q: VecDeque<String> = VecDeque::new();
        for c in &common {
            for p in self.parents(c)? {
                q.push_back(p);
            }
        }
        while let Some(id) = q.pop_front() {
            if !stale.insert(id.clone()) {
                continue;
            }
            for p in self.parents(&id)? {
                if !stale.contains(&p) {
                    q.push_back(p);
                }
            }
        }
        let mut best: Vec<(i64, String)> = Vec::new();
        for c in common.difference(&stale) {
            best.push((self.time(c)?, c.clone()));
        }
        best.sort_by(|x, y| y.0.cmp(&x.0).then_with(|| x.1.cmp(&y.1)));
        Ok(best.into_iter().map(|(_, id)| id).collect())
    }

    /// Commits reachable from `wants` but not from `haves`, in topological order
    /// (ancestors before descendants). `haves` that are unknown locally are ignored.
    pub fn reachable_not(&mut self, wants: &[String], haves: &[String]) -> Result<Vec<String>> {
        let known_haves: Vec<String> = haves
            .iter()
            .filter(|h| self.repo.has_commit(h))
            .cloned()
            .collect();
        let excluded = self.ancestors(&known_haves)?;
        let mut set: HashSet<String> = HashSet::new();
        let mut q: VecDeque<String> = wants
            .iter()
            .filter(|w| !excluded.contains(*w))
            .cloned()
            .collect();
        while let Some(id) = q.pop_front() {
            if excluded.contains(&id) || !set.insert(id.clone()) {
                continue;
            }
            q.extend(self.parents(&id)?);
        }
        // Kahn's algorithm: parents (within the set) first; ties by timestamp then id.
        let mut indeg: HashMap<String, usize> = HashMap::new();
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        for id in &set {
            let ps: Vec<String> = self
                .parents(id)?
                .into_iter()
                .filter(|p| set.contains(p))
                .collect();
            let mut uniq = ps.clone();
            uniq.dedup();
            indeg.insert(id.clone(), uniq.len());
            for p in uniq {
                children.entry(p).or_default().push(id.clone());
            }
        }
        let mut ready: BinaryHeap<std::cmp::Reverse<(i64, String)>> = BinaryHeap::new();
        for (id, d) in &indeg {
            if *d == 0 {
                ready.push(std::cmp::Reverse((self.time(id)?, id.clone())));
            }
        }
        let mut out = Vec::with_capacity(set.len());
        while let Some(std::cmp::Reverse((_, id))) = ready.pop() {
            if let Some(ch) = children.get(&id).cloned() {
                for c in ch {
                    let d = indeg.get_mut(&c).expect("child in set");
                    *d -= 1;
                    if *d == 0 {
                        ready.push(std::cmp::Reverse((self.time(&c)?, c.clone())));
                    }
                }
            }
            out.push(id);
        }
        Ok(out)
    }
}
