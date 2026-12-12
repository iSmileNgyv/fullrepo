//! S3.2: release channels, assets with checksums, publishing, and the public downloads.

mod common;

use common::*;
use serde_json::{json, Value};

const DIST: &str = "fullrepo-dist";

fn release_repo(http: &Http, extra: Value) -> Repo {
    let owner = http.new_user();
    let repo = http.new_repo_for(&owner, extra);
    push1(&repo, "main", None, "c", &[("CHANGELOG.md", b"notes")]);
    repo.put("/settings", &json!({"releaseEnabled": true}))
        .send()
        .expect(200);
    repo
}

fn put_asset(repo: &Repo, version: &str, name: &str, bytes: &[u8], checksum: Option<&str>, query: &[(&str, &str)]) -> Resp {
    let mut req = repo
        .http
        .req("PUT", &repo.api(&format!("/releases/{version}/assets/{name}")))
        .auth(&repo.owner.jwt())
        .raw(bytes.to_vec(), "application/octet-stream");
    if let Some(checksum) = checksum {
        req = req.header("X-Checksum-Sha256", checksum);
    }
    for (k, v) in query {
        req = req.query(k, v);
    }
    req.send()
}

fn cli_query(os: &'static str, arch: &'static str) -> Vec<(&'static str, &'static str)> {
    vec![("component", "cli"), ("os", os), ("arch", arch)]
}

#[tokio::test]
async fn assets_are_checked_immutable_and_permissioned() {
    run(|http| {
        let repo = release_repo(&http, json!({}));
        repo.post("/releases", &json!({"version": "1.0.0"})).send().expect(201);
        let bytes = b"binary-v1".to_vec();
        let sha = sha256_hex(&bytes);
        let q = cli_query("macos", "arm64");

        expect_error(put_asset(&repo, "1.0.0", "fr.tar.gz", &bytes, None, &q), 400, "checksum_required");
        expect_error(
            put_asset(&repo, "1.0.0", "fr.tar.gz", &bytes, Some(&sha256_hex(b"other")), &q),
            400,
            "checksum_mismatch",
        );
        expect_error(put_asset(&repo, "9.9.9", "fr.tar.gz", &bytes, Some(&sha), &q), 404, "release_not_found");
        expect_error(put_asset(&repo, "1.0.0", ".hidden", &bytes, Some(&sha), &q), 400, "invalid_request");
        expect_error(
            put_asset(&repo, "1.0.0", "fr.tar.gz", &bytes, Some(&sha), &[("component", "cli"), ("os", "plan9")]),
            400,
            "invalid_request",
        );

        let created = put_asset(&repo, "1.0.0", "fr.tar.gz", &bytes, Some(&sha), &q).expect(201).json();
        assert_eq!(created["sha256"], sha);
        assert_eq!(created["size"], bytes.len());
        assert_eq!(created["os"], "macos");
        assert_eq!(created["contentType"], "application/gzip");
        // Publishing the same file again is idempotent; other content under the name is refused.
        put_asset(&repo, "1.0.0", "fr.tar.gz", &bytes, Some(&sha), &q).expect(200);
        let other = b"binary-v2".to_vec();
        expect_error(
            put_asset(&repo, "1.0.0", "fr.tar.gz", &other, Some(&sha256_hex(&other)), &q),
            409,
            "asset_exists",
        );

        let got = repo.get("/releases/1.0.0/assets/fr.tar.gz").send().expect(200);
        assert_eq!(got.body, bytes);
        assert_eq!(got.header("x-checksum-sha256"), Some(sha.as_str()));
        assert_eq!(got.header("content-length"), Some("9"));
        let listed = repo.get("/releases/1.0.0/assets").send().ok();
        assert_eq!(listed.as_array().unwrap().len(), 1);
        let release = repo.get("/releases/1.0.0").send().ok();
        assert_eq!(release["assets"][0]["name"], "fr.tar.gz");
        assert_eq!(release["channel"], "stable");

        let reader = granted_user(&repo, perms_with(false, &[("canRead", true)]));
        let writer = granted_user(&repo, perms_with(false, &[("canRead", true), ("canPush", true)]));
        let stranger = http.new_user();
        let path = repo.api("/releases/1.0.0/assets/second.bin");
        let upload = |user: &User| {
            http.req("PUT", &path)
                .auth(&user.jwt())
                .header("X-Checksum-Sha256", &sha)
                .query("component", "cli")
                .raw(bytes.clone(), "application/octet-stream")
                .send()
        };
        expect_error(upload(&reader), 403, "permission_denied");
        expect_error(upload(&stranger), 403, "permission_denied");
        expect_error(
            repo.get("/releases/1.0.0/assets/fr.tar.gz").auth(&stranger.jwt()).send(),
            403,
            "permission_denied",
        );
        upload(&writer).expect(201);
        // Deleting needs manage permission.
        expect_error(
            http.req("DELETE", &repo.api("/releases/1.0.0/assets/fr.tar.gz")).auth(&writer.jwt()).send(),
            403,
            "permission_denied",
        );
        repo.delete("/releases/1.0.0/assets/fr.tar.gz").send().expect(204);
        expect_error(repo.get("/releases/1.0.0/assets/fr.tar.gz").send(), 404, "asset_not_found");
        // The same content under another name is still served.
        assert_eq!(repo.get("/releases/1.0.0/assets/second.bin").send().expect(200).body, bytes);
    })
    .await;
}

#[tokio::test]
async fn channels_follow_semantic_versions() {
    run(|http| {
        let repo = release_repo(&http, json!({}));
        for version in ["0.9.0", "0.10.0"] {
            let release = repo.post("/releases", &json!({"version": version})).send().expect(201).json();
            assert_eq!(release["channel"], "stable");
        }
        let beta = repo
            .post("/releases", &json!({"version": "0.11.0-beta.1", "compatibility": {"minimumServer": "0.2.0", "runnerProtocol": 1}}))
            .send()
            .expect(201)
            .json();
        assert_eq!(beta["channel"], "beta", "a pre-release defaults to beta");
        assert_eq!(beta["compatibility"]["minimumServer"], "0.2.0");
        expect_error(
            repo.post("/releases", &json!({"version": "0.12.0-rc.1", "channel": "stable"})).send(),
            400,
            "invalid_request",
        );
        expect_error(
            repo.post("/releases", &json!({"version": "0.12.0", "compatibility": {"minimumServer": "two"}})).send(),
            400,
            "invalid_request",
        );
        // Created last, but 0.10.0 is the newest stable by version order, not by text or time.
        repo.post("/releases", &json!({"version": "0.2.0"})).send().expect(201);
        assert_eq!(repo.get("/releases/latest").query("channel", "stable").send().ok()["version"], "0.10.0");
        assert_eq!(repo.get("/releases/latest").query("channel", "beta").send().ok()["version"], "0.11.0-beta.1");
        assert_eq!(repo.get("/releases/latest").send().ok()["version"], "0.2.0", "without a channel: newest by time, as before");
        expect_error(repo.get("/releases/latest").query("channel", "nightly").send(), 400, "invalid_request");
        expect_error(repo.post("/releases/0.9.0/publish", &json!({})).send(), 409, "release_incomplete");
    })
    .await;
}

async fn run_dist(test: impl FnOnce(Http) + Send + 'static) {
    let server = common::server::Server::start_config(|config| {
        config.fullrepo.releases.downloads_repository = DIST.into();
        config.fullrepo.releases.minimum_client = "0.2.0".into();
    })
    .await;
    let http = Http::new(&server);
    let result = tokio::task::spawn_blocking(move || test(http)).await;
    server.close().await;
    if let Err(error) = result {
        std::panic::resume_unwind(error.into_panic());
    }
}

fn anonymous(http: &Http, path: &str) -> Resp {
    http.req("GET", path).send()
}

#[tokio::test]
async fn downloads_are_off_unless_configured() {
    run(|http| {
        let version = anonymous(&http, "/api/version").ok();
        assert_eq!(version["product"], "fullrepo");
        assert_eq!(version["runnerProtocol"], 1);
        assert_eq!(version["downloads"], false);
        assert!(version["version"].as_str().unwrap().starts_with("0."));
        for path in ["/api/downloads", "/api/downloads/manifest", "/install.sh"] {
            expect_error(anonymous(&http, path), 404, "downloads_disabled");
        }
    })
    .await;
}

#[tokio::test]
async fn published_releases_are_downloadable_without_sign_in() {
    run_dist(|http| {
        let repo = release_repo(&http, json!({"name": DIST}));
        assert_eq!(repo.key, DIST);
        let mut sums = std::collections::HashMap::new();
        for (version, notes) in [
            ("0.9.0", "old"),
            ("0.10.0", "current"),
            ("0.11.0-beta.1", "next"),
            ("0.12.0", "unpublished"),
        ] {
            repo.post(
                "/releases",
                &json!({"version": version, "message": notes, "sourceCommit": "abc123",
                    "compatibility": {"minimumServer": "0.2.0", "runnerProtocol": 1}}),
            )
            .send()
            .expect(201);
            for (os, arch) in [("macos", "arm64"), ("linux", "x86_64")] {
                let name = format!("fr-{version}-{os}-{arch}.tar.gz");
                let bytes = format!("{name} bytes").into_bytes();
                let sha = sha256_hex(&bytes);
                put_asset(&repo, version, &name, &bytes, Some(&sha), &[("component", "cli"), ("os", os), ("arch", arch), ("agent", "true")])
                    .expect(201);
                sums.insert(name, (bytes, sha));
            }
            if version != "0.12.0" {
                let published = repo.post(&format!("/releases/{version}/publish"), &json!({})).send().ok();
                assert!(published["publishedAt"].is_string());
            }
        }

        let version = anonymous(&http, "/api/version").ok();
        assert_eq!(version["downloads"], true);
        assert_eq!(version["minimumClient"], "0.2.0");

        let overview = anonymous(&http, "/api/downloads").ok();
        assert_eq!(overview["latest"]["stable"], "0.10.0");
        assert_eq!(overview["latest"]["beta"], "0.11.0-beta.1");
        let versions: Vec<_> = overview["releases"].as_array().unwrap().iter().map(|r| r["version"].as_str().unwrap()).collect();
        assert_eq!(versions, ["0.11.0-beta.1", "0.10.0", "0.9.0"], "newest first, unpublished left out");

        let manifest = anonymous(&http, "/api/downloads/manifest?channel=stable").ok();
        assert_eq!(manifest["schema"], 1);
        assert_eq!(manifest["version"], "0.10.0");
        assert_eq!(manifest["notes"], "current");
        assert_eq!(manifest["commit"], "abc123");
        assert_eq!(manifest["compatibility"]["runnerProtocol"], 1);
        let parsed: fullrepo_remote::release::Manifest = serde_json::from_value(manifest.clone()).unwrap();
        parsed.validate().unwrap();
        let artifact = parsed.select("cli", "linux", "x86_64").unwrap();
        assert_eq!(artifact.url.as_deref(), Some(format!("{}/api/downloads/0.10.0/fr-0.10.0-linux-x86_64.tar.gz", http.base()).as_str()));
        assert_eq!(anonymous(&http, "/api/downloads/manifest?channel=beta").ok()["version"], "0.11.0-beta.1");
        assert_eq!(anonymous(&http, "/api/downloads/manifest?version=0.9.0").ok()["version"], "0.9.0");
        expect_error(anonymous(&http, "/api/downloads/manifest?version=0.12.0"), 404, "release_not_found");

        let line = anonymous(&http, "/api/downloads/resolve?os=macos&arch=arm64").expect(200).text();
        let fields: Vec<_> = line.split_whitespace().collect();
        let (bytes, sha) = &sums["fr-0.10.0-macos-arm64.tar.gz"];
        assert_eq!(fields[..4], ["0.10.0", "fr-0.10.0-macos-arm64.tar.gz", &bytes.len().to_string(), sha.as_str()]);
        expect_error(anonymous(&http, "/api/downloads/resolve?os=windows&arch=x86_64"), 404, "artifact_not_found");

        let got = anonymous(&http, "/api/downloads/0.10.0/fr-0.10.0-macos-arm64.tar.gz").expect(200);
        assert_eq!(&got.body, bytes);
        assert_eq!(got.header("x-checksum-sha256"), Some(sha.as_str()));
        assert!(got.header("cache-control").unwrap().contains("immutable"));
        expect_error(anonymous(&http, "/api/downloads/0.12.0/fr-0.12.0-macos-arm64.tar.gz"), 404, "release_not_found");
        expect_error(anonymous(&http, "/api/downloads/0.10.0/nothing.tar.gz"), 404, "asset_not_found");

        let formula = anonymous(&http, "/api/downloads/homebrew/fullrepo.rb").expect(200).text();
        assert!(formula.contains("class Fullrepo < Formula"));
        assert!(formula.contains(&format!("sha256 \"{sha}\"")));
        let script = anonymous(&http, "/install.sh").expect(200).text();
        assert!(script.starts_with("#!/bin/sh"));
        assert!(script.contains(&format!("DEFAULT_SERVER='{}'", http.base())));

        // The repository itself stays private.
        expect_error(anonymous(&http, &repo.api("")), 401, "unauthorized");
        expect_error(anonymous(&http, &repo.api("/releases")), 401, "unauthorized");

        // Withdrawing a release (managers only) makes the previous one current again.
        let writer = granted_user(&repo, perms_with(false, &[("canRead", true), ("canPush", true)]));
        expect_error(
            http.req("DELETE", &repo.api("/releases/0.10.0/publish")).auth(&writer.jwt()).send(),
            403,
            "permission_denied",
        );
        repo.delete("/releases/0.10.0/publish").send().expect(200);
        assert_eq!(anonymous(&http, "/api/downloads/manifest").ok()["version"], "0.9.0");
        expect_error(anonymous(&http, "/api/downloads/0.10.0/fr-0.10.0-macos-arm64.tar.gz"), 404, "release_not_found");
    })
    .await;
}

/// Review before the S3.2 deployment: release mode cannot silently delete releases, a published
/// release is frozen, publishing needs manage permission and one build per platform.
#[tokio::test]
async fn published_releases_are_protected() {
    let server = common::server::Server::start_config(|config| {
        config.fullrepo.releases.downloads_repository = DIST.into();
    })
    .await;
    let blobs = server.blob_path().to_owned();
    let http = Http::new(&server);
    let result = tokio::task::spawn_blocking(move || {
        let repo = release_repo(&http, json!({"name": DIST}));
        repo.post("/releases", &json!({"version": "1.0.0"})).send().expect(201);
        let bytes = b"fr-1.0.0".to_vec();
        let sha = sha256_hex(&bytes);
        let q = cli_query("macos", "arm64");
        put_asset(&repo, "1.0.0", "fr-1.0.0-macos-arm64.tar.gz", &bytes, Some(&sha), &q).expect(201);
        let file = blobs.join(".releases").join(&sha[..2]).join(&sha[2..]);
        assert!(file.is_file());

        // A second build for the same platform makes the release ambiguous: not publishable.
        let shadow = b"shadow".to_vec();
        put_asset(&repo, "1.0.0", "a-shadow.tar.gz", &shadow, Some(&sha256_hex(&shadow)), &q).expect(201);
        expect_error(repo.post("/releases/1.0.0/publish", &json!({})).send(), 409, "release_ambiguous");
        repo.delete("/releases/1.0.0/assets/a-shadow.tar.gz").send().expect(204);

        // Publishing needs manage permission.
        let writer = granted_user(&repo, perms_with(false, &[("canRead", true), ("canPush", true)]));
        expect_error(
            http.req("POST", &repo.api("/releases/1.0.0/publish")).auth(&writer.jwt()).json(&json!({})).send(),
            403,
            "permission_denied",
        );
        repo.post("/releases/1.0.0/publish", &json!({})).send().expect(200);

        // Published: assets can be neither added nor removed; re-sending an identical one is fine.
        let extra = b"extra".to_vec();
        expect_error(
            put_asset(&repo, "1.0.0", "a-extra.tar.gz", &extra, Some(&sha256_hex(&extra)), &q),
            409,
            "release_published",
        );
        put_asset(&repo, "1.0.0", "fr-1.0.0-macos-arm64.tar.gz", &bytes, Some(&sha), &q).expect(200);
        expect_error(repo.delete("/releases/1.0.0/assets/fr-1.0.0-macos-arm64.tar.gz").send(), 409, "release_published");

        // Release mode: refused while published, even with the explicit flag.
        for body in [json!({"releaseEnabled": false}), json!({"releaseEnabled": false, "deleteReleases": true})] {
            expect_error(repo.put("/settings", &body).send(), 409, "releases_published");
        }
        assert_eq!(anonymous(&http, "/api/downloads/manifest").ok()["version"], "1.0.0");
        // Withdrawn: still refused without the explicit flag, and nothing was deleted.
        repo.delete("/releases/1.0.0/publish").send().expect(200);
        expect_error(repo.put("/settings", &json!({"releaseEnabled": false})).send(), 409, "releases_exist");
        assert_eq!(repo.get("/releases").send().ok().as_array().unwrap().len(), 1);
        // Other settings still change without touching releases.
        repo.put("/settings", &json!({"taskRequired": false})).send().expect(200);
        // The explicit destructive action deletes the releases and their asset files.
        repo.put("/settings", &json!({"releaseEnabled": false, "deleteReleases": true})).send().expect(200);
        assert_eq!(repo.get("/releases").send().ok(), json!([]));
        assert!(!file.exists(), "asset file left behind");
        // With no releases, toggling needs no flag.
        repo.put("/settings", &json!({"releaseEnabled": true})).send().expect(200);
    })
    .await;
    server.close().await;
    if let Err(error) = result {
        std::panic::resume_unwind(error.into_panic());
    }
}
