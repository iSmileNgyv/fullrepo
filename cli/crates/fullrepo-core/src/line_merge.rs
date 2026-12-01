//! Line-level three-way merge (DESIGN §5.5). The CLI and the server run this same code;
//! its output is pinned by the golden vectors in `tests/merge_vectors/`.

const CONFLICT_START: &str = "<<<<<<< ";
const CONFLICT_SEPARATOR: &str = "=======";
const CONFLICT_END: &str = ">>>>>>> ";

/// Result of a merge. On conflict `content` carries the text with markers; it is `None`
/// only for binary input (whole-file conflict).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeResult {
    pub has_conflict: bool,
    pub content: Option<Vec<u8>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LineChange {
    Equal,
    Insert,
    Delete,
}

struct Op<'a> {
    ty: LineChange,
    line: &'a str,
}

/// `base[start, end)` replaced by `inserted`.
struct Hunk<'a> {
    start: usize,
    end: usize,
    inserted: Vec<&'a str>,
}

/// Merge with default labels `LOCAL` / `REMOTE`.
pub fn merge(base: &[u8], local: &[u8], remote: &[u8]) -> MergeResult {
    merge_labeled(base, local, remote, "LOCAL", "REMOTE")
}

/// Three-way merge of `local` and `remote` against `base`.
pub fn merge_labeled(
    base: &[u8],
    local: &[u8],
    remote: &[u8],
    local_label: &str,
    remote_label: &str,
) -> MergeResult {
    if local == remote {
        return merged(local.to_vec());
    }
    if base == local {
        return merged(remote.to_vec());
    }
    if base == remote {
        return merged(local.to_vec());
    }
    if is_binary(base) || is_binary(local) || is_binary(remote) {
        return MergeResult {
            has_conflict: true,
            content: None,
        };
    }

    let base_text = String::from_utf8_lossy(base);
    let local_text = String::from_utf8_lossy(local);
    let remote_text = String::from_utf8_lossy(remote);
    let base_lines: Vec<&str> = base_text.split('\n').collect();
    let local_lines: Vec<&str> = local_text.split('\n').collect();
    let remote_lines: Vec<&str> = remote_text.split('\n').collect();
    let local_hunks = hunks(&base_lines, &local_lines);
    let remote_hunks = hunks(&base_lines, &remote_lines);

    let local_start = format!("{CONFLICT_START}{local_label}");
    let remote_end = format!("{CONFLICT_END}{remote_label}");

    let mut out: Vec<&str> = Vec::new();
    let mut conflicted = false;
    let mut base_pos = 0usize;
    let mut li = 0usize;
    let mut ri = 0usize;

    while li < local_hunks.len() || ri < remote_hunks.len() {
        let lh = local_hunks.get(li);
        let rh = remote_hunks.get(ri);

        if let (Some(l), Some(r)) = (lh, rh) {
            if overlap(l, r) {
                let (region_start, region_end, l_to, r_to) =
                    grow(&local_hunks, &remote_hunks, li, ri);
                copy_base(&mut out, &base_lines, base_pos, region_start);
                out.push(&local_start);
                out.extend(apply(
                    &base_lines,
                    &local_hunks,
                    li,
                    l_to,
                    region_start,
                    region_end,
                ));
                out.push(CONFLICT_SEPARATOR);
                out.extend(apply(
                    &base_lines,
                    &remote_hunks,
                    ri,
                    r_to,
                    region_start,
                    region_end,
                ));
                out.push(&remote_end);
                base_pos = region_end;
                li = l_to;
                ri = r_to;
                conflicted = true;
                continue;
            }
        }

        let take_local = match (lh, rh) {
            (_, None) => true,
            (Some(l), Some(r)) => l.start <= r.start,
            (None, Some(_)) => false,
        };
        let chosen = if take_local { lh } else { rh }.expect("loop guard ensures a hunk");
        copy_base(&mut out, &base_lines, base_pos, chosen.start);
        out.extend(chosen.inserted.iter().copied());
        base_pos = chosen.end;
        if take_local {
            li += 1;
        } else {
            ri += 1;
        }
    }

    copy_base(&mut out, &base_lines, base_pos, base_lines.len());
    let content = out.join("\n").into_bytes();
    MergeResult {
        has_conflict: conflicted,
        content: Some(content),
    }
}

fn merged(content: Vec<u8>) -> MergeResult {
    MergeResult {
        has_conflict: false,
        content: Some(content),
    }
}

/// Grow the conflict region until every hunk touching it on either side is absorbed.
/// Returns `(start, end, local_index, remote_index)`.
fn grow(
    local: &[Hunk],
    remote: &[Hunk],
    mut li: usize,
    mut ri: usize,
) -> (usize, usize, usize, usize) {
    let mut start = local[li].start.min(remote[ri].start);
    let mut end = local[li].end.max(remote[ri].end);
    let mut grown = true;
    while grown {
        grown = false;
        while li < local.len() && local[li].start <= end {
            start = start.min(local[li].start);
            end = end.max(local[li].end);
            li += 1;
            grown = true;
        }
        while ri < remote.len() && remote[ri].start <= end {
            start = start.min(remote[ri].start);
            end = end.max(remote[ri].end);
            ri += 1;
            grown = true;
        }
    }
    (start, end, li, ri)
}

/// Apply hunks `[from, to)` to the base region to build one side's text.
fn apply<'a>(
    base: &[&'a str],
    hunks: &[Hunk<'a>],
    from: usize,
    to: usize,
    region_start: usize,
    region_end: usize,
) -> Vec<&'a str> {
    let mut result = Vec::new();
    let mut position = region_start;
    for h in &hunks[from..to] {
        copy_base(&mut result, base, position, h.start);
        result.extend(h.inserted.iter().copied());
        position = h.end;
    }
    copy_base(&mut result, base, position, region_end);
    result
}

fn copy_base<'a>(target: &mut Vec<&'a str>, base: &[&'a str], from: usize, to: usize) {
    let mut i = from;
    while i < to && i < base.len() {
        target.push(base[i]);
        i += 1;
    }
}

fn overlap(a: &Hunk, b: &Hunk) -> bool {
    let a_insert = a.start == a.end;
    let b_insert = b.start == b.end;
    if a_insert && b_insert {
        return a.start == b.start;
    }
    if a_insert {
        return a.start >= b.start && a.start <= b.end;
    }
    if b_insert {
        return b.start >= a.start && b.start <= a.end;
    }
    a.start < b.end && b.start < a.end
}

fn hunks<'a>(base: &[&'a str], other: &[&'a str]) -> Vec<Hunk<'a>> {
    let ops = diff(base, other);
    let mut out = Vec::new();
    let mut base_index = 0usize;
    let mut start: Option<usize> = None;
    let mut deleted = 0usize;
    let mut inserted: Vec<&'a str> = Vec::new();
    for op in ops {
        match op.ty {
            LineChange::Equal => {
                if let Some(s) = start.take() {
                    out.push(Hunk {
                        start: s,
                        end: s + deleted,
                        inserted: std::mem::take(&mut inserted),
                    });
                    deleted = 0;
                }
                base_index += 1;
            }
            LineChange::Delete => {
                if start.is_none() {
                    start = Some(base_index);
                }
                deleted += 1;
                base_index += 1;
            }
            LineChange::Insert => {
                if start.is_none() {
                    start = Some(base_index);
                }
                inserted.push(op.line);
            }
        }
    }
    if let Some(s) = start {
        out.push(Hunk {
            start: s,
            end: s + deleted,
            inserted,
        });
    }
    out
}

/// Edit script shared by the server's patch renderer and three-way merge.
pub fn line_changes(old: &[&str], new: &[&str]) -> Vec<LineChange> {
    diff(old, new).into_iter().map(|op| op.ty).collect()
}

/// Myers diff with fixed tie-breaking. Only the window `[-(d+1), d+1]` of round `d` is
/// ever read during backtracking, so just that window of `v` is kept per round (O(D²)
/// memory instead of O(D·(N+M))).
fn diff<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<Op<'a>> {
    let n = old.len() as i64;
    let m = new.len() as i64;
    let max = n + m;
    let offset = max;
    let mut v = vec![-1i64; (2 * max + 3) as usize];
    v[(offset + 1) as usize] = 0;
    let mut trace: Vec<Vec<i64>> = Vec::new();

    for d in 0..=max {
        // Entries of parity d are written; reads hit parity d-1 entries (previous round),
        // so updating in place is equivalent to a per-round snapshot copy.
        let mut k = -d;
        while k <= d {
            let ki = (offset + k) as usize;
            let mut x = if k == -d || (k != d && v[ki - 1] < v[ki + 1]) {
                v[ki + 1]
            } else {
                v[ki - 1] + 1
            };
            let mut y = x - k;
            while x < n && y < m && old[x as usize] == new[y as usize] {
                x += 1;
                y += 1;
            }
            v[ki] = x;
            if x >= n && y >= m {
                trace.push(window(&v, offset, d));
                return backtrack(&trace, old, new);
            }
            k += 2;
        }
        trace.push(window(&v, offset, d));
    }
    Vec::new()
}

/// Values of diagonals `-(d+1)..=d+1` (out-of-array diagonals, which the algorithm never
/// reads, are filled with -1).
fn window(v: &[i64], offset: i64, d: i64) -> Vec<i64> {
    (-(d + 1)..=d + 1)
        .map(|k| {
            let i = offset + k;
            if i >= 0 && (i as usize) < v.len() {
                v[i as usize]
            } else {
                -1
            }
        })
        .collect()
}

fn backtrack<'a>(trace: &[Vec<i64>], old: &[&'a str], new: &[&'a str]) -> Vec<Op<'a>> {
    let mut ops = Vec::new();
    let mut x = old.len() as i64;
    let mut y = new.len() as i64;
    for d in (0..trace.len() as i64).rev() {
        let w = &trace[d as usize];
        // window index of diagonal k at round d
        let at = |k: i64| w[(k + d + 1) as usize];
        let k = x - y;
        let prev_k = if k == -d || (k != d && at(k - 1) < at(k + 1)) {
            k + 1
        } else {
            k - 1
        };
        let prev_x = at(prev_k);
        let prev_y = prev_x - prev_k;
        while x > prev_x && y > prev_y {
            ops.push(Op {
                ty: LineChange::Equal,
                line: old[(x - 1) as usize],
            });
            x -= 1;
            y -= 1;
        }
        if d > 0 {
            if x == prev_x {
                ops.push(Op {
                    ty: LineChange::Insert,
                    line: new[(y - 1) as usize],
                });
            } else {
                ops.push(Op {
                    ty: LineChange::Delete,
                    line: old[(x - 1) as usize],
                });
            }
        }
        x = prev_x;
        y = prev_y;
    }
    ops.reverse();
    ops
}

/// NUL byte in the first 8000 bytes.
pub fn is_binary(content: &[u8]) -> bool {
    content.iter().take(8000).any(|&b| b == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(v: &[&str]) -> Vec<u8> {
        v.join("\n").into_bytes()
    }

    #[test]
    fn basic_merges() {
        let r = merge(
            &lines(&["one", "two", "three", "four", "five"]),
            &lines(&["ONE", "two", "three", "four", "five"]),
            &lines(&["one", "two", "three", "four", "FIVE"]),
        );
        assert!(!r.has_conflict);
        assert_eq!(r.content.unwrap(), b"ONE\ntwo\nthree\nfour\nFIVE");

        let r = merge_labeled(
            &lines(&["alpha", "shared", "omega"]),
            &lines(&["alpha", "local-change", "omega"]),
            &lines(&["alpha", "remote-change", "omega"]),
            "main",
            "feature",
        );
        assert!(r.has_conflict);
        assert_eq!(
            String::from_utf8(r.content.unwrap()).unwrap(),
            "alpha\n<<<<<<< main\nlocal-change\n=======\nremote-change\n>>>>>>> feature\nomega"
        );

        let r = merge(&[1, 0, 2], &[1, 0, 3], &[1, 0, 4]);
        assert!(r.has_conflict);
        assert!(r.content.is_none());
    }
}
