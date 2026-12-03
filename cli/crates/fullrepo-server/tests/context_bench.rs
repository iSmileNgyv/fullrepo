//! N7 measurement (manual, not part of the suite): replays two real commits of this repository's server
//! source into a test server and compares what an agent reads in a second session.
//!   full        read_file of every known file again
//!   knownHash   read_file with knownHash for every known file, content only for changed ones
//!   delta       get_changes_since + read_file of changed/added symbol ranges (whole file if no symbols)
//! Correctness: the changed-file set must equal git's, and the share of changed lines inside the ranges read
//! is reported. Bytes are the MCP text an agent sees (content[0].text).
//!
//!   BENCH_PAIRS="82c2d1a^:82c2d1a 977150c:105e517" cargo test -p fullrepo-server --test context_bench -- --ignored --nocapture
mod common;

use common::*;
use fullrepo_core::line_merge::{line_changes, LineChange};
use serde_json::{json, Value};
use std::{collections::BTreeMap, process::Command};

const SCOPE: &str = "cli/crates/fullrepo-server/src";

fn git(args: &[&str]) -> Vec<u8> {
    let out = Command::new("git")
        .args(args)
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."))
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    out.stdout
}

fn tree(commit: &str) -> BTreeMap<String, Vec<u8>> {
    String::from_utf8(git(&["ls-tree", "-r", "--name-only", commit, SCOPE]))
        .unwrap()
        .lines()
        .filter(|path| path.ends_with(".rs"))
        .map(|path| {
            let short = path
                .strip_prefix("cli/crates/fullrepo-server/")
                .unwrap()
                .to_owned();
            (short, git(&["show", &format!("{commit}:{path}")]))
        })
        .collect()
}

struct Meter {
    calls: usize,
    bytes: usize,
}

fn call(repo: &Repo, meter: &mut Meter, name: &str, arguments: Value) -> Value {
    let response = repo
        .http
        .req("POST", "/mcp")
        .auth(&repo.auth())
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":name,"arguments":arguments}}))
        .send()
        .ok();
    meter.calls += 1;
    meter.bytes += response["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .len();
    response["result"]["structuredContent"].clone()
}

/// 1-based lines of `new` that differ from `old`.
fn changed_lines(old: &[u8], new: &[u8]) -> Vec<u32> {
    let (old, new) = (String::from_utf8_lossy(old), String::from_utf8_lossy(new));
    let (old, new): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let (mut line, mut lines) = (1u32, Vec::new());
    for change in line_changes(&old, &new) {
        match change {
            LineChange::Equal => line += 1,
            LineChange::Insert => {
                lines.push(line);
                line += 1;
            }
            LineChange::Delete => {}
        }
    }
    lines
}

#[tokio::test]
#[ignore]
async fn measure_incremental_context_on_real_history() {
    let pairs =
        std::env::var("BENCH_PAIRS").unwrap_or_else(|_| "82c2d1a^:82c2d1a 977150c:105e517".into());
    let pairs: Vec<(String, String)> = pairs
        .split_whitespace()
        .map(|pair| {
            let (a, b) = pair.split_once(':').unwrap();
            let id = |rev: &str| {
                String::from_utf8(git(&["rev-parse", "--short", rev]))
                    .unwrap()
                    .trim()
                    .to_owned()
            };
            (id(a), id(b))
        })
        .collect();
    let server =
        Server::start_config(|config| config.fullrepo.mcp.calls_per_minute = 100_000).await;
    let http = Http::new(&server);
    tokio::task::spawn_blocking(move || {
        println!("| commits | files | changed (git) | changed (FullRepo) | full: calls / bytes | knownHash: calls / bytes | delta: calls / bytes | changed lines covered by delta reads |");
        println!("|---|---|---|---|---|---|---|---|");
        for (a, b) in pairs {
            let (old, new) = (tree(&a), tree(&b));
            let repo = http.new_repo();
            let to_refs = |files: &BTreeMap<String, Vec<u8>>| -> Vec<(String, Vec<u8>)> {
                files.iter().map(|(path, body)| (path.clone(), body.clone())).collect()
            };
            let (old_files, new_files) = (to_refs(&old), to_refs(&new));
            let first = push1(&repo, "main", None, "a", &refs(&old_files));
            // Session 1: the agent read every file and kept the hashes and the commit.
            let mut session1 = Meter { calls: 0, bytes: 0 };
            let hashes: BTreeMap<&String, String> = old
                .keys()
                .map(|path| {
                    let read = call(&repo, &mut session1, "read_file", json!({"repo":repo.key,"path":path}));
                    (path, read["hash"].as_str().unwrap().to_owned())
                })
                .collect();
            push1(&repo, "main", Some(&first.id), "b", &refs(&new_files));
            let truth: Vec<&String> = new.keys().filter(|path| old.get(*path) != new.get(*path)).collect();

            let mut full = Meter { calls: 0, bytes: 0 };
            for path in new.keys() {
                call(&repo, &mut full, "read_file", json!({"repo":repo.key,"path":path}));
            }

            let mut known = Meter { calls: 0, bytes: 0 };
            for path in new.keys() {
                let mut args = json!({"repo":repo.key,"path":path});
                if let Some(hash) = hashes.get(path) {
                    args["knownHash"] = json!(hash);
                }
                call(&repo, &mut known, "read_file", args);
            }

            let mut delta = Meter { calls: 0, bytes: 0 };
            let changes = call(&repo, &mut delta, "get_changes_since",
                json!({"repo":repo.key,"since":first.id,"limit":500}));
            let reported: Vec<String> = changes["files"].as_array().unwrap().iter()
                .filter(|file| file["status"] != "deleted")
                .map(|file| file["path"].as_str().unwrap().to_owned()).collect();
            let (mut covered, mut total) = (0usize, 0usize);
            for file in changes["files"].as_array().unwrap() {
                let path = file["path"].as_str().unwrap();
                if file["status"] == "deleted" {
                    continue;
                }
                let ranges: Vec<(u64, u64)> = ["changed", "added"].iter()
                    .flat_map(|kind| file["symbols"][kind].as_array().cloned().unwrap_or_default())
                    .map(|symbol| (symbol["line"].as_u64().unwrap(), symbol["endLine"].as_u64().unwrap()))
                    .collect();
                // Read outermost ranges only (a changed method sits inside its changed impl).
                let mut outer: Vec<(u64, u64)> = Vec::new();
                for range in ranges {
                    if !ranges_contain(&outer, range) {
                        outer.retain(|other| !(range.0 <= other.0 && other.1 <= range.1));
                        outer.push(range);
                    }
                }
                if outer.is_empty() {
                    call(&repo, &mut delta, "read_file", json!({"repo":repo.key,"path":path}));
                } else {
                    for (start, end) in &outer {
                        call(&repo, &mut delta, "read_file",
                            json!({"repo":repo.key,"path":path,"startLine":start,"endLine":end}));
                    }
                }
                let lines = match old.get(path) {
                    Some(before) => changed_lines(before, &new[path]),
                    None => (1..=String::from_utf8_lossy(&new[path]).lines().count() as u32).collect(),
                };
                total += lines.len();
                covered += if outer.is_empty() {
                    lines.len()
                } else {
                    lines.iter().filter(|line| ranges_contain(&outer, (u64::from(**line), u64::from(**line)))).count()
                };
            }
            let mut truth_sorted: Vec<String> = truth.iter().map(|path| (*path).clone()).collect();
            truth_sorted.sort();
            let mut reported_sorted = reported.clone();
            reported_sorted.sort();
            assert_eq!(reported_sorted, truth_sorted, "changed files must match git");
            println!(
                "| {a}..{b} | {} | {} | {} | {} / {} | {} / {} | {} / {} | {:.0}% ({covered}/{total}) |",
                new.len(), truth.len(), reported.len(), full.calls, full.bytes, known.calls, known.bytes,
                delta.calls, delta.bytes, if total == 0 { 100.0 } else { 100.0 * covered as f64 / total as f64 }
            );
        }
    })
    .await
    .unwrap();
    server.close().await;
}

fn refs(files: &[(String, Vec<u8>)]) -> Vec<(&str, &[u8])> {
    files
        .iter()
        .map(|(path, body)| (path.as_str(), body.as_slice()))
        .collect()
}

fn ranges_contain(ranges: &[(u64, u64)], (start, end): (u64, u64)) -> bool {
    ranges.iter().any(|(from, to)| *from <= start && end <= *to)
}
