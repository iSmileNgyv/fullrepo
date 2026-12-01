//! Revision parsing (DESIGN §3): full id, unique prefix (≥4), branch, `origin/<b>`,
//! `HEAD`, and suffixes `~N`, `^`, `^N` (N = 1 first parent, 2 merge parent).

use crate::error::{Error, Result};
use crate::repo::Repository;

/// Resolve `rev` to an existing commit id.
pub fn resolve(repo: &Repository, rev: &str) -> Result<String> {
    let rev = rev.trim();
    if rev.is_empty() {
        return Err(Error::BadRevision("empty revision".into()));
    }
    // Split base and suffix chain.
    let cut = rev.find(['~', '^']).unwrap_or(rev.len());
    let (base, mut suffix) = rev.split_at(cut);
    let mut id = resolve_base(repo, base, rev)?;
    while !suffix.is_empty() {
        let op = suffix.as_bytes()[0];
        let rest = &suffix[1..];
        let ndigits = rest.bytes().take_while(|c| c.is_ascii_digit()).count();
        let num: Option<usize> = if ndigits > 0 {
            Some(
                rest[..ndigits]
                    .parse()
                    .map_err(|_| Error::BadRevision(format!("invalid revision '{rev}'")))?,
            )
        } else {
            None
        };
        suffix = &rest[ndigits..];
        match op {
            b'~' => {
                for _ in 0..num.unwrap_or(1) {
                    id = nth_parent(repo, &id, 1, rev)?;
                }
            }
            b'^' => match num.unwrap_or(1) {
                0 => {}
                n @ (1 | 2) => id = nth_parent(repo, &id, n, rev)?,
                _ => return Err(Error::BadRevision(format!("invalid revision '{rev}'"))),
            },
            _ => return Err(Error::BadRevision(format!("invalid revision '{rev}'"))),
        }
    }
    Ok(id)
}

fn nth_parent(repo: &Repository, id: &str, n: usize, rev: &str) -> Result<String> {
    let c = repo.read_commit(id)?;
    let p = if n == 1 { c.parent } else { c.merge_parent };
    p.ok_or_else(|| Error::BadRevision(format!("revision '{rev}' goes past the root commit")))
}

fn resolve_base(repo: &Repository, base: &str, rev: &str) -> Result<String> {
    if base == "HEAD" || base == "@" {
        return repo
            .head_commit_id()?
            .ok_or_else(|| Error::BadRevision("HEAD does not point to a commit yet".into()));
    }
    if let Some(tip) = repo.refs().branch_tip(base)? {
        return tip.ok_or_else(|| {
            Error::BadRevision(format!("branch '{base}' does not have any commits yet"))
        });
    }
    if let Some(b) = base.strip_prefix("refs/heads/") {
        if let Some(Some(t)) = repo.refs().branch_tip(b)? {
            return Ok(t);
        }
    }
    for pfx in ["origin/", "remotes/origin/", "refs/remotes/origin/"] {
        if let Some(b) = base.strip_prefix(pfx) {
            if let Some(t) = repo.refs().remote_tip(b)? {
                return Ok(t);
            }
        }
    }
    if crate::commit::valid_commit_id_syntax(base) && repo.has_commit(base) {
        return Ok(base.to_string());
    }
    let lower = base.to_ascii_lowercase();
    if lower.len() >= 4
        && lower.len() < 64
        && lower.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-')
    {
        let matches: Vec<String> = repo
            .commits()
            .list_ids()?
            .into_iter()
            .filter(|id| id.starts_with(&lower))
            .collect();
        match matches.len() {
            1 => return Ok(matches.into_iter().next().expect("one match")),
            0 => {}
            _ => {
                return Err(Error::BadRevision(format!(
                    "short id '{base}' is ambiguous ({} candidates)",
                    matches.len()
                )))
            }
        }
    }
    Err(Error::BadRevision(format!(
        "unknown revision '{rev}' (not a branch, commit or origin/<branch>)"
    )))
}
