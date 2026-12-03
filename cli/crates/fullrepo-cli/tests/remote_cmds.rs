//! Offline behaviour of the Phase I remote commands (sync, whoami, doctor, task). The
//! server-backed flows are covered by the contract tests.

mod common;

use assert_cmd::Command;
use common::TestRepo;
use serde_json::Value;

fn fr(t: &TestRepo, args: &[&str]) -> (i32, String, String) {
    let home = t.path().join("home-dir");
    let o = Command::cargo_bin("fullrepo")
        .unwrap()
        .current_dir(t.path())
        .env("HOME", &home)
        .env("FULLREPO_NO_KEYRING", "1")
        .env_remove("FULLREPO_TOKEN")
        .env_remove("FULLREPO_EMAIL")
        .args(args)
        .output()
        .unwrap();
    (
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout).into_owned(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn status_of(doc: &Value, name: &str) -> String {
    doc["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no check {name} in {doc}"))["status"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn doctor_without_remote_and_with_lock_file() {
    let t = TestRepo::new();
    let (code, out, _) = fr(&t, &["doctor", "--json"]);
    assert_eq!(code, 0, "{out}");
    let doc: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(status_of(&doc, "repository"), "ok");
    assert_eq!(status_of(&doc, "integrity"), "ok");
    assert_eq!(status_of(&doc, "locks"), "ok");
    assert_eq!(status_of(&doc, "remote"), "warn");
    for c in doc["checks"].as_array().unwrap() {
        for k in ["name", "status", "message", "hint"] {
            assert!(c.get(k).is_some(), "{c}");
        }
    }

    std::fs::write(t.p(".fullrepo/index.lock"), "123\n").unwrap();
    let (code, out, _) = fr(&t, &["doctor", "--json"]);
    assert_eq!(code, 0);
    let doc: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(status_of(&doc, "locks"), "warn");
    assert!(out.contains("index.lock"));
    let (_, human, _) = fr(&t, &["doctor"]);
    assert!(human.contains("[warn] locks"), "{human}");
}

#[test]
fn doctor_outside_repository_fails() {
    let t = TestRepo::bare();
    let (code, out, _) = fr(&t, &["doctor", "--json"]);
    assert_eq!(code, 1);
    let doc: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(status_of(&doc, "repository"), "fail");
}

#[test]
fn doctor_reports_unreachable_server_and_expired_task() {
    let t = TestRepo::new();
    t.ok(&[
        "remote-config",
        "--url",
        "http://127.0.0.1:1",
        "--repo",
        "demo",
    ]);
    std::fs::write(
        t.p(".fullrepo/task.json"),
        r#"{"taskRef":"T-1","tokenId":1,"branch":"ai/T-1","expiresAt":"2020-01-01T00:00:00.000Z",
            "previousBranch":"main","server":"http://127.0.0.1:1","repository":"demo",
            "email":"a@b.c","token":"fr_secret_value"}"#,
    )
    .unwrap();
    let (code, out, err) = fr(&t, &["doctor", "--json"]);
    assert_eq!(code, 1, "{out}{err}");
    let doc: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(status_of(&doc, "credentials"), "ok");
    assert_eq!(status_of(&doc, "server"), "fail");
    assert_eq!(status_of(&doc, "task"), "fail");
    assert!(!out.contains("fr_secret_value") && !err.contains("fr_secret_value"));
}

#[test]
fn whoami_uses_task_token_and_never_prints_it() {
    let t = TestRepo::new();
    t.ok(&[
        "remote-config",
        "--url",
        "http://127.0.0.1:1",
        "--repo",
        "demo",
    ]);
    let (code, out, err) = fr(&t, &["whoami"]);
    assert_eq!(code, 1);
    assert!(out.contains("Server      : http://127.0.0.1:1"), "{out}");
    assert!(out.contains("Credentials : none"), "{out}");
    assert!(
        err.contains("hint: run 'fr login http://127.0.0.1:1'"),
        "{err}"
    );

    std::fs::write(
        t.p(".fullrepo/task.json"),
        r#"{"taskRef":"T-1","tokenId":1,"branch":"ai/T-1","expiresAt":"2099-01-01T00:00:00.000Z",
            "previousBranch":"main","server":"http://127.0.0.1:1/","repository":"demo",
            "email":"a@b.c","token":"fr_secret_value"}"#,
    )
    .unwrap();
    let (code, out, err) = fr(&t, &["whoami", "--json"]);
    assert_eq!(code, 1);
    let doc: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(doc["credentials"]["source"], "task");
    assert_eq!(doc["token"]["taskRef"], "T-1");
    assert!(doc["error"]["hint"].is_string());
    assert!(!out.contains("fr_secret_value") && !err.contains("fr_secret_value"));
}

#[test]
fn task_forget_and_start_guards() {
    let t = TestRepo::new();
    let (code, _, err) = fr(&t, &["task", "finish", "-m", "x"]);
    assert_eq!(code, 1);
    assert!(err.contains("no active task"), "{err}");
    let (code, out, _) = fr(&t, &["task", "status", "--json"]);
    assert_eq!(code, 0);
    assert!(out.contains("\"task\":null"));

    std::fs::write(
        t.p(".fullrepo/task.json"),
        r#"{"taskRef":"T-1","tokenId":1,"branch":"ai/T-1","expiresAt":"2099-01-01T00:00:00.000Z",
            "previousBranch":null,"server":"http://x","repository":"demo","email":"a@b.c","token":"t"}"#,
    )
    .unwrap();
    let (code, _, err) = fr(&t, &["task", "start", "T-2"]);
    assert_eq!(code, 1);
    assert!(err.contains("task T-1 is active; finish it first"), "{err}");
    let (code, out, _) = fr(&t, &["task", "finish", "--forget"]);
    assert_eq!(code, 0, "{out}");
    assert!(!t.p(".fullrepo/task.json").exists());
}

#[test]
fn sync_refuses_without_remote_or_on_detached_head() {
    let t = TestRepo::new();
    let (code, _, err) = fr(&t, &["sync"]);
    assert_eq!(code, 1);
    assert!(err.contains("no remote configured"), "{err}");
    std::fs::write(t.p("a.txt"), "a\n").unwrap();
    t.ok(&["add", "-A"]);
    t.ok(&["commit", "-m", "one"]);
    let id = std::fs::read_to_string(t.p(".fullrepo/refs/heads/main")).unwrap();
    t.ok(&["checkout", id.trim()]);
    let (code, _, err) = fr(&t, &["sync"]);
    assert_eq!(code, 1);
    assert!(err.contains("hint:"), "{err}");
}
