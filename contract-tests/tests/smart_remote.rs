//! Phase I (smart commands) against the real server: `fr sync`, `fr whoami`, `fr doctor` and
//! `fr task start|status|finish`. Drives the CLI binary (`cli/target/debug/fullrepo`, built with
//! `cd cli && cargo build -p fullrepo-cli`; override with FULLREPO_CLI_BIN).
mod common;
use common::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

fn cli_bin() -> PathBuf {
    if let Ok(p) = std::env::var("FULLREPO_CLI_BIN") {
        return p.into();
    }
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../cli/target/debug/fullrepo");
    assert!(p.exists(), "CLI not built: {} (cd cli && cargo build -p fullrepo-cli)", p.display());
    p
}

/// A scratch directory removed on drop.
struct Tmp(PathBuf);
impl Tmp {
    fn new() -> Tmp {
        let p = std::env::temp_dir().join(format!("fullrepo-smart-{}", uniq()));
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Out {
    code: i32,
    out: String,
    err: String,
}

/// A work tree of `repo`, authenticated with the owner's PAT through the environment.
struct Wt {
    _tmp: Tmp,
    dir: PathBuf,
    home: PathBuf,
    email: String,
    token: String,
}

impl Wt {
    fn clone_of(repo: &Repo) -> Wt {
        let tmp = Tmp::new();
        let home = tmp.0.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let wt = Wt { dir: tmp.0.join("wt"), home, email: repo.owner.email.clone(), token: repo.pat.raw.clone(), _tmp: tmp };
        let o = wt.run_in(&wt._tmp.0, &["clone", &base_url(), &repo.key, "wt"]);
        assert_eq!(o.code, 0, "clone failed: {}{}", o.out, o.err);
        wt
    }

    fn run_in(&self, cwd: &Path, args: &[&str]) -> Out {
        let o = Command::new(cli_bin())
            .current_dir(cwd)
            .env("HOME", &self.home)
            .env("FULLREPO_NO_KEYRING", "1")
            .env("FULLREPO_EMAIL", &self.email)
            .env("FULLREPO_TOKEN", &self.token)
            .args(args)
            .output()
            .unwrap();
        Out {
            code: o.status.code().unwrap_or(-1),
            out: String::from_utf8_lossy(&o.stdout).into_owned(),
            err: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }

    fn run(&self, args: &[&str]) -> Out {
        self.run_in(&self.dir, args)
    }

    fn ok(&self, args: &[&str]) -> Out {
        let o = self.run(args);
        assert_eq!(o.code, 0, "{args:?} failed: {}{}", o.out, o.err);
        o
    }

    fn write(&self, rel: &str, content: &str) {
        let p = self.dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    fn commit_file(&self, rel: &str, content: &str, msg: &str) {
        self.write(rel, content);
        self.ok(&["add", "-A"]);
        self.ok(&["commit", "-m", msg]);
    }

    fn task_file(&self) -> PathBuf {
        self.dir.join(".fullrepo/task.json")
    }
}

fn seeded_repo() -> Repo {
    let repo = new_repo();
    push1(&repo, "main", None, "base", &[("README.md", b"line1\nline2\nline3\n"), ("src/lib.txt", b"lib\n")]);
    repo
}

fn remote_tip(repo: &Repo, branch: &str) -> Option<String> {
    repo.sync_get("/refs").send().ok()["branches"][branch].as_str().map(str::to_string)
}

#[test]
fn sync_pulls_then_pushes_and_reports_summary() {
    let repo = seeded_repo();
    let a = Wt::clone_of(&repo);
    let b = Wt::clone_of(&repo);

    a.commit_file("a.txt", "a\n", "a1");
    let o = a.ok(&["sync"]);
    assert!(o.out.contains("Pulled 0 commits, pushed 1 commit"), "{}", o.out);

    b.commit_file("b.txt", "b\n", "b1");
    let o = b.ok(&["sync"]);
    assert!(o.out.contains("Pulled 1 commit, pushed"), "{}", o.out);
    assert!(b.dir.join("a.txt").exists());

    let o = b.ok(&["sync"]);
    assert!(o.out.contains("Already in sync"), "{}", o.out);

    let o = a.ok(&["sync", "--json"]);
    let v: Value = serde_json::from_str(o.out.trim()).expect("one JSON document on stdout");
    assert_eq!(v["pushed"], 0);
    assert!(v["pulled"].as_u64().unwrap() >= 1);
    assert_eq!(v["branch"], "main");
    assert_eq!(v["head"].as_str().map(str::to_string), remote_tip(&repo, "main"));
}

#[test]
fn sync_conflict_stops_before_push() {
    let repo = seeded_repo();
    let a = Wt::clone_of(&repo);
    let b = Wt::clone_of(&repo);
    a.commit_file("README.md", "line1\nA\nline3\n", "a edits");
    a.ok(&["sync"]);
    let tip = remote_tip(&repo, "main");
    b.commit_file("README.md", "line1\nB\nline3\n", "b edits");
    let o = b.run(&["sync"]);
    assert_eq!(o.code, 1, "{}{}", o.out, o.err);
    assert!(o.out.contains("CONFLICT: README.md"), "{}", o.out);
    assert!(o.err.contains("hint: resolve, then fr save"), "{}", o.err);
    assert_eq!(remote_tip(&repo, "main"), tip, "nothing may be pushed");
}

#[test]
fn sync_prints_rule_rejection_readably() {
    let repo = seeded_repo();
    repo.put("/rules/blocked_paths", &json!({"enabled": true})).send().expect(200);
    let a = Wt::clone_of(&repo);
    a.commit_file("keys/id_rsa", "secret\n", "oops");
    let o = a.run(&["sync"]);
    assert_eq!(o.code, 1, "{}{}", o.out, o.err);
    assert!(o.err.contains("push rejected by the server"), "{}", o.err);
    assert!(o.err.contains("rule_violation") && o.err.contains("blocked_paths"), "{}", o.err);
    assert!(o.err.contains("hint:"), "{}", o.err);
}

#[test]
fn whoami_with_pat() {
    let repo = seeded_repo();
    let a = Wt::clone_of(&repo);
    let o = a.ok(&["whoami", "--json"]);
    let v: Value = serde_json::from_str(o.out.trim()).unwrap();
    assert_eq!(v["server"], base_url());
    assert_eq!(v["repository"], repo.key);
    assert_eq!(v["credentials"]["source"], "env");
    assert_eq!(v["user"]["email"], repo.owner.email);
    assert_eq!(v["token"]["kind"], "human");
    assert_eq!(v["permissions"]["push"], true);
    assert!(!o.out.contains(&repo.pat.raw) && !o.err.contains(&repo.pat.raw));
    let o = a.ok(&["whoami"]);
    assert!(o.out.contains(&repo.owner.email), "{}", o.out);

    // wrong token: local part is printed, the server error follows, exit 1
    let mut bad = Wt::clone_of(&repo);
    bad.token = "fr_wrong".into();
    let o = bad.run(&["whoami"]);
    assert_eq!(o.code, 1);
    assert!(o.out.contains("Server") && o.err.contains("hint:"), "{}{}", o.out, o.err);
}

#[test]
fn doctor_all_ok() {
    let repo = seeded_repo();
    let a = Wt::clone_of(&repo);
    let o = a.run(&["doctor", "--json"]);
    assert_eq!(o.code, 0, "{}{}", o.out, o.err);
    let v: Value = serde_json::from_str(o.out.trim()).unwrap();
    for c in v["checks"].as_array().unwrap() {
        assert_eq!(c["status"], "ok", "{c}");
    }
    let names: Vec<&str> = v["checks"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect();
    for n in ["repository", "integrity", "locks", "remote", "credentials", "server", "auth", "access", "clock", "upstream", "task"] {
        assert!(names.contains(&n), "missing check {n}: {names:?}");
    }
}

fn token_summary(repo: &Repo, id: i64) -> Value {
    let list = repo.get("/task-tokens").send().ok();
    list["tokens"].as_array().unwrap().iter().find(|t| t["id"] == id).cloned().expect("token listed")
}

#[test]
fn task_start_push_branch_only_then_finish() {
    let repo = seeded_repo();
    let a = Wt::clone_of(&repo);
    let task = format!("T-{}", uniq());
    let branch = format!("ai/{task}");

    let o = a.ok(&["task", "start", &task, "--paths", "src/,notes/", "--ttl", "30", "--agent", "contract-bot"]);
    assert!(o.out.contains(&branch) && o.out.contains("fr task finish -m"), "{}", o.out);
    assert!(a.run(&["branch"]).out.contains(&format!("* {branch}")));

    // task.json: secret inside, mode 0600; remote.json stays free of secrets
    let tf: Value = serde_json::from_slice(&std::fs::read(a.task_file()).unwrap()).unwrap();
    assert_eq!(tf["taskRef"], task);
    assert_eq!(tf["branch"], branch);
    assert_eq!(tf["previousBranch"], "main");
    let secret = tf["token"].as_str().unwrap().to_string();
    assert!(secret.starts_with("fr_"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(a.task_file()).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let remote_json = std::fs::read_to_string(a.dir.join(".fullrepo/remote.json")).unwrap();
    assert!(!remote_json.contains(&secret));

    // a second task is refused
    let o = a.run(&["task", "start", "other"]);
    assert_eq!(o.code, 1);
    assert!(o.err.contains(&format!("task {task} is active; finish it first")), "{}", o.err);

    // whoami shows the task token
    let o = a.ok(&["whoami", "--json"]);
    let v: Value = serde_json::from_str(o.out.trim()).unwrap();
    assert_eq!(v["credentials"]["source"], "task");
    assert_eq!(v["token"]["taskRef"], task);
    assert_eq!(v["token"]["branch"], branch);
    assert_eq!(v["token"]["kind"], "ai");
    assert_eq!(v["token"]["agent"], "contract-bot");
    assert!(!o.out.contains(&secret) && !o.err.contains(&secret));

    // push to the task branch works (sync uses the task token)
    a.commit_file("src/new.txt", "new\n", "task work");
    let o = a.ok(&["sync"]);
    assert!(o.out.contains("pushed 1 commit"), "{}", o.out);
    assert!(remote_tip(&repo, &branch).is_some());

    // pushing main is rejected with task_branch_only
    a.ok(&["checkout", "main"]);
    a.commit_file("src/main-change.txt", "x\n", "on main");
    let o = a.run(&["push"]);
    assert_eq!(o.code, 1, "{}{}", o.out, o.err);
    assert!(o.err.contains("task_branch_only"), "{}", o.err);
    let o = a.run(&["sync"]);
    assert_eq!(o.code, 1);
    assert!(o.err.contains("task_branch_only"), "{}", o.err);
    a.ok(&["checkout", &branch]);

    // status
    let o = a.ok(&["task", "status", "--json"]);
    let v: Value = serde_json::from_str(o.out.trim()).unwrap();
    assert_eq!(v["task"]["taskRef"], task);
    assert_eq!(v["server"]["changedFiles"], 1);
    assert!(!o.out.contains(&secret));

    // finish: report written, token revoked, task.json removed, back on the previous branch
    let id = tf["tokenId"].as_i64().unwrap();
    let o = a.ok(&["task", "finish", "-m", "all done", "--status", "done"]);
    assert!(o.out.contains("Report: ") && o.out.contains("/docs/"), "{}", o.out);
    assert!(!a.task_file().exists());
    assert!(a.run(&["branch"]).out.contains("* main"));
    let t = token_summary(&repo, id);
    assert_eq!(t["revoked"], true);
    assert_eq!(t["finishStatus"], "done");
    let detail = repo.get(&format!("/tasks/{task}")).send().ok();
    assert!(!detail["reports"].as_array().unwrap().is_empty());

    // normal credentials work again
    assert_eq!(a.ok(&["whoami", "--json"]).out.contains("\"source\":\"env\""), true);
}

#[test]
fn task_finish_with_dead_token_offers_forget() {
    let repo = seeded_repo();
    let a = Wt::clone_of(&repo);
    let task = format!("T-{}", uniq());
    a.ok(&["task", "start", &task]);
    let id = serde_json::from_slice::<Value>(&std::fs::read(a.task_file()).unwrap()).unwrap()["tokenId"].as_i64().unwrap();
    repo.delete(&format!("/task-tokens/{id}")).send().expect(204);

    let o = a.run(&["task", "finish", "-m", "done"]);
    assert_eq!(o.code, 1, "{}{}", o.out, o.err);
    assert!(o.err.contains("fr task finish --forget"), "{}", o.err);
    assert!(a.task_file().exists(), "task stays active");

    let o = a.run(&["task", "finish", "--forget"]);
    assert_eq!(o.code, 0, "{}{}", o.out, o.err);
    assert!(!a.task_file().exists());
}

#[test]
fn task_start_requires_clean_tree() {
    let repo = seeded_repo();
    let a = Wt::clone_of(&repo);
    a.write("README.md", "changed\n");
    let o = a.run(&["task", "start", &format!("T-{}", uniq())]);
    assert_eq!(o.code, 1);
    assert!(o.err.contains("hint:") && o.err.contains("fr save"), "{}", o.err);
    assert!(!a.task_file().exists());
}
