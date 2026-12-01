#![allow(dead_code)]

use assert_cmd::Command;
use std::path::{Path, PathBuf};

pub struct TestRepo {
    pub dir: tempfile::TempDir,
}

pub struct Out {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl TestRepo {
    /// Empty temp dir (no repository).
    pub fn bare() -> Self {
        TestRepo {
            dir: tempfile::tempdir().expect("tempdir"),
        }
    }

    /// Temp dir with an initialised repository.
    pub fn new() -> Self {
        let r = Self::bare();
        r.ok(&["init"]);
        r
    }

    pub fn path(&self) -> PathBuf {
        std::fs::canonicalize(self.dir.path()).unwrap()
    }

    pub fn p(&self, rel: &str) -> PathBuf {
        self.path().join(rel)
    }

    pub fn run_in(&self, cwd: &Path, args: &[&str]) -> Out {
        let o = Command::cargo_bin("fullrepo")
            .unwrap()
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap();
        Out {
            code: o.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }

    pub fn run(&self, args: &[&str]) -> Out {
        self.run_in(&self.path(), args)
    }

    /// Run, expect exit 0, return stdout.
    pub fn ok(&self, args: &[&str]) -> String {
        let o = self.run(args);
        assert_eq!(
            o.code, 0,
            "fullrepo {args:?} failed ({}):\nstdout: {}\nstderr: {}",
            o.code, o.stdout, o.stderr
        );
        o.stdout
    }

    /// Run, expect the given exit code, return the output.
    pub fn fails(&self, args: &[&str], code: i32) -> Out {
        let o = self.run(args);
        assert_eq!(
            o.code, code,
            "fullrepo {args:?}: expected exit {code}, got {}:\nstdout: {}\nstderr: {}",
            o.code, o.stdout, o.stderr
        );
        o
    }

    pub fn write(&self, rel: &str, content: impl AsRef<[u8]>) {
        let p = self.p(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, content).unwrap();
    }

    pub fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.p(rel)).unwrap()
    }

    pub fn exists(&self, rel: &str) -> bool {
        std::fs::symlink_metadata(self.p(rel)).is_ok()
    }

    pub fn rm(&self, rel: &str) {
        std::fs::remove_file(self.p(rel)).unwrap();
    }

    pub fn commit_all(&self, msg: &str) -> String {
        self.ok(&["add", "-A"]);
        self.ok(&["commit", "-m", msg]);
        self.head_id()
    }

    pub fn head_id(&self) -> String {
        let head = std::fs::read_to_string(self.p(".fullrepo/HEAD")).unwrap();
        let head = head.trim();
        match head.strip_prefix("ref: ") {
            Some(r) => std::fs::read_to_string(self.p(&format!(".fullrepo/{r}")))
                .unwrap()
                .trim()
                .to_string(),
            None => head.to_string(),
        }
    }

    pub fn head_raw(&self) -> String {
        std::fs::read_to_string(self.p(".fullrepo/HEAD"))
            .unwrap()
            .trim()
            .to_string()
    }

    pub fn status_short(&self) -> String {
        self.ok(&["status", "-s"])
    }

    pub fn commit_json(&self, id: &str) -> serde_json::Value {
        let p = self.p(&format!(".fullrepo/commits/{id}.json"));
        let p = if p.exists() {
            p
        } else {
            self.p(&format!(".fullrepo/commits/{id}"))
        };
        serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
    }
}
