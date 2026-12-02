mod support;

use std::collections::HashSet;

use fullrepo_remote::flows::{
    clone_repository, fetch, fetch_release_snapshot, prepare_clone_dir, push, DOWNLOAD_CHUNK,
};
use fullrepo_remote::pack::PackError;
use fullrepo_remote::{CommitId, ObjectId, RemoteCommit, RemoteConfig, RemoteError};
use support::*;

/// Server history: a ← b ← c (main), a ← f (feature), m = merge(c, f) on "merged".
struct History {
    a: RemoteCommit,
    b: RemoteCommit,
    c: RemoteCommit,
    f: RemoteCommit,
    m: RemoteCommit,
}

const FA: &[(&str, &str)] = &[("README", "hello\n"), ("src/a.txt", "a1")];
const FB: &[(&str, &str)] = &[("README", "hello\n"), ("src/a.txt", "a2")];
const FC: &[(&str, &str)] = &[("README", "hello\n"), ("src/a.txt", "a2"), ("c", "c")];
const FF: &[(&str, &str)] = &[("README", "hello\n"), ("src/a.txt", "a1"), ("f", "f")];
const FM: &[(&str, &str)] = &[
    ("README", "hello\n"),
    ("src/a.txt", "a2"),
    ("c", "c"),
    ("f", "f"),
    ("m", ""),
];

fn history() -> History {
    let a = commit(None, None, "a", 1000, FA);
    let b = commit(Some(&a), None, "b", 2000, FB);
    let c = commit(Some(&b), None, "c", 3000, FC);
    let f = commit(Some(&a), None, "f", 2500, FF);
    let m = commit(Some(&c), Some(&f), "m", 4000, FM);
    History { a, b, c, f, m }
}

fn seed_server(srv: &FakeServer, h: &History) {
    srv.with(|s| {
        s.add_commit(&h.a, FA);
        s.add_commit(&h.b, FB);
        s.add_commit(&h.c, FC);
        s.add_commit(&h.f, FF);
        s.add_commit(&h.m, FM);
        s.branches.insert("main".into(), cid(&h.c));
        s.branches.insert("feature".into(), cid(&h.f));
        s.branches.insert("merged".into(), cid(&h.m));
    });
}

fn downloaded_ids(srv: &FakeServer) -> Vec<String> {
    srv.with(|s| {
        s.requests("objects/download")
            .iter()
            .flat_map(|l| {
                l.json()["hashes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap().to_string())
                    .collect::<Vec<_>>()
            })
            .collect()
    })
}

#[test]
fn fetch_into_empty_repo_gets_everything() {
    let srv = FakeServer::start();
    let h = history();
    seed_server(&srv, &h);
    let local = FakeLocal::default();
    let r = fetch(&srv.client(), &local, None).unwrap();
    assert_eq!(r.stats.commits_stored, 5);
    // distinct blobs: hello, a1, a2, c, f, "" → 6
    assert_eq!(r.stats.blobs_downloaded, 6);
    assert_eq!(local.n_commits(), 5);
    assert_eq!(local.n_blobs(), 6);
    assert_eq!(local.tracking("main"), Some(cid(&h.c)));
    assert_eq!(local.tracking("feature"), Some(cid(&h.f)));
    assert_eq!(local.tracking("merged"), Some(cid(&h.m)));
    assert_eq!(r.updated.len(), 3);
    // Commits stored ancestors-first.
    let order = local.state.lock().unwrap().commit_store_order.clone();
    let pos = |id: &CommitId| order.iter().position(|x| x == id.as_str()).unwrap();
    assert!(pos(&cid(&h.a)) < pos(&cid(&h.b)) && pos(&cid(&h.b)) < pos(&cid(&h.c)));
    assert!(pos(&cid(&h.c)) < pos(&cid(&h.m)) && pos(&cid(&h.f)) < pos(&cid(&h.m)));

    // Second fetch: nothing to do, no commits/fetch, no downloads.
    let r2 = fetch(&srv.client(), &local, None).unwrap();
    assert!(r2.updated.is_empty());
    assert_eq!(srv.with(|s| s.count("POST", "commits/fetch")), 1);
    assert_eq!(srv.with(|s| s.count("POST", "objects/download")), 1);
}

#[test]
fn fetch_sends_haves_and_downloads_only_missing_blobs() {
    let srv = FakeServer::start();
    let h = history();
    seed_server(&srv, &h);
    let local = FakeLocal::default();
    local.add_commit(&h.a, FA);
    local.add_commit(&h.b, FB);
    local.set_branch("main", &cid(&h.b));
    local.set_tracking("main", &cid(&h.a));

    let r = fetch(&srv.client(), &local, None).unwrap();
    let req = srv.with(|s| s.requests("commits/fetch"))[0].json();
    let haves: HashSet<String> = req["haves"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(haves.contains(h.b.id.as_str()));
    assert!(haves.contains(h.a.id.as_str()));
    // Pruned: only c, f, m travel.
    assert_eq!(r.stats.commits_stored, 3);
    let dl: HashSet<String> = downloaded_ids(&srv).into_iter().collect();
    let expect: HashSet<String> = ["c", "f", ""]
        .iter()
        .map(|s| ObjectId::hash_bytes(s.as_bytes()).to_hex())
        .collect();
    assert_eq!(dl, expect, "only blobs absent locally are downloaded");
    let main = r.updated.iter().find(|u| u.branch == "main").unwrap();
    assert_eq!(main.old, Some(cid(&h.a)));
    assert_eq!(main.new, cid(&h.c));
}

#[test]
fn interrupted_download_updates_no_refs_and_stores_no_commits() {
    let srv = FakeServer::start();
    let h = history();
    seed_server(&srv, &h);
    srv.with(|s| s.truncate_download = true);
    let local = FakeLocal::default();
    local.add_commit(&h.a, FA);
    local.set_tracking("main", &cid(&h.a));

    // The fake server sends half the body and then stalls: the socket inactivity timeout
    // must fire (kept short here) and the request is retried, then given up.
    let cfg = fullrepo_remote::ClientConfig {
        io_timeout: std::time::Duration::from_millis(300),
        ..test_config()
    };
    let err = fetch(&srv.client_with_config(cfg), &local, None).unwrap_err();
    assert!(
        matches!(err, RemoteError::Pack(_) | RemoteError::Network(_)),
        "{err:?}"
    );
    assert_eq!(local.tracking("main"), Some(cid(&h.a)));
    assert_eq!(local.tracking("feature"), None);
    assert_eq!(local.n_commits(), 1, "no new commit stored");
    // Retried (idempotent) 1 + 3 times.
    assert_eq!(srv.with(|s| s.count("POST", "objects/download")), 4);

    // Recovers once the server is healthy again.
    srv.with(|s| s.truncate_download = false);
    fetch(&srv.client(), &local, None).unwrap();
    assert_eq!(local.tracking("main"), Some(cid(&h.c)));
}

#[test]
fn corrupt_download_is_rejected_and_not_stored() {
    let srv = FakeServer::start();
    let h = history();
    seed_server(&srv, &h);
    srv.with(|s| s.corrupt_download = true);
    let local = FakeLocal::default();
    let err = fetch(&srv.client(), &local, None).unwrap_err();
    assert!(
        matches!(err, RemoteError::Pack(PackError::HashMismatch { .. })),
        "{err:?}"
    );
    assert_eq!(local.n_blobs(), 0);
    assert_eq!(local.n_commits(), 0);
    assert!(local.tracking("main").is_none());
    // Integrity failures are not retried.
    assert_eq!(srv.with(|s| s.count("POST", "objects/download")), 1);
}

#[test]
fn download_is_chunked_and_parallel() {
    let srv = FakeServer::start();
    let n = DOWNLOAD_CHUNK * 2 + 17;
    let contents: Vec<String> = (0..n).map(|i| format!("blob-{i}")).collect();
    let files: Vec<(String, String)> = contents
        .iter()
        .enumerate()
        .map(|(i, c)| (format!("d/{i}"), c.clone()))
        .collect();
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_str()))
        .collect();
    let c = commit(None, None, "big", 1, &refs);
    srv.with(|s| {
        s.add_commit(&c, &refs);
        s.branches.insert("main".into(), cid(&c));
    });
    let local = FakeLocal::default();
    let r = fetch(&srv.client(), &local, None).unwrap();
    assert_eq!(r.stats.blobs_downloaded, n);
    assert_eq!(local.n_blobs(), n);
    let reqs = srv.with(|s| s.requests("objects/download"));
    assert_eq!(reqs.len(), 3);
    for r in reqs {
        assert!(r.json()["hashes"].as_array().unwrap().len() <= DOWNLOAD_CHUNK);
    }
}

#[test]
fn transient_5xx_is_retried_for_idempotent_requests() {
    let srv = FakeServer::start();
    let h = history();
    seed_server(&srv, &h);
    srv.with(|s| {
        s.fail_times.insert("/refs".into(), 2);
        s.fail_times.insert("commits/fetch".into(), 1);
    });
    let local = FakeLocal::default();
    fetch(&srv.client(), &local, None).unwrap();
    assert_eq!(srv.with(|s| s.count("GET", "/refs")), 3);
    assert_eq!(local.tracking("main"), Some(cid(&h.c)));

    srv.with(|s| {
        s.fail_times.insert("/refs".into(), 10);
    });
    let err = fetch(&srv.client(), &local, None).unwrap_err();
    assert!(
        matches!(err, RemoteError::Server { status: 500, .. }),
        "{err:?}"
    );
}

// ---------------------------------------------------------------------------------------
// push
// ---------------------------------------------------------------------------------------

fn local_with_blobs(count: usize) -> (FakeLocal, RemoteCommit) {
    let local = FakeLocal::default();
    let inputs: Vec<_> = (0..count)
        .map(|i| (format!("src/{i}.txt"), format!("object-{i}")))
        .collect();
    let refs: Vec<_> = inputs
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_str()))
        .collect();
    let tip = commit(None, None, "upload", 1, &refs);
    local.add_commit(&tip, &refs);
    local.set_branch("main", &cid(&tip));
    (local, tip)
}

#[test]
fn push_waits_for_all_four_parallel_uploads() {
    let srv = FakeServer::start();
    srv.with(|s| {
        s.upload_gate = Some(std::sync::Arc::new(UploadGate {
            expected: 4,
            arrived: Default::default(),
            ready: Default::default(),
        }));
    });
    let total = 3 * fullrepo_remote::flows::UPLOAD_CHUNK_OBJECTS + 1;
    let (local, tip) = local_with_blobs(total);
    let client = srv.client_with_config(fullrepo_remote::ClientConfig {
        upload_jobs: 4,
        ..test_config()
    });

    push(&client, &local, "main", &cid(&tip), None).unwrap();
    srv.with(|s| {
        assert_eq!(s.count("POST", "objects/upload"), 4);
        assert_eq!(s.blobs.len(), total);
        assert_eq!(s.branches.get("main"), Some(&cid(&tip)));
        assert_eq!(s.count("POST", "/push"), 1);
    });
}

#[test]
fn failed_upload_chunk_prevents_push() {
    let srv = FakeServer::start();
    let (local, tip) = local_with_blobs(fullrepo_remote::flows::UPLOAD_CHUNK_OBJECTS + 1);
    srv.with(|s| s.reject_upload = tip.files.values().next().copied());
    let err = push(&srv.client(), &local, "main", &cid(&tip), None).unwrap_err();
    assert!(matches!(err, RemoteError::Server { status: 400, .. }));
    assert!(err.to_string().contains("rejected_test_chunk"));
    assert!(local.tracking("main").is_none());
    assert_eq!(srv.with(|s| s.count("POST", "/push")), 0);
}

#[test]
fn throttled_upload_is_retried_with_the_same_pack_before_push() {
    let srv = FakeServer::start();
    srv.with(|s| s.throttle_uploads = 1);
    let (local, tip) = local_with_blobs(1);

    push(&srv.client(), &local, "main", &cid(&tip), None).unwrap();
    srv.with(|s| {
        let uploads = s.requests("objects/upload");
        assert_eq!(uploads.len(), 2);
        assert_eq!(uploads[0].body, uploads[1].body);
        assert_eq!(s.branches.get("main"), Some(&cid(&tip)));
        assert_eq!(s.count("POST", "/push"), 1);
    });
}

#[test]
fn push_sends_exactly_missing_commits_and_blobs_including_merges() {
    let srv = FakeServer::start();
    let h = history();
    // Server only has a (main) and f (feature).
    srv.with(|s| {
        s.add_commit(&h.a, FA);
        s.add_commit(&h.f, FF);
        s.branches.insert("main".into(), cid(&h.a));
        s.branches.insert("feature".into(), cid(&h.f));
    });
    let local = FakeLocal::default();
    for (c, f) in [(&h.a, FA), (&h.b, FB), (&h.c, FC), (&h.f, FF), (&h.m, FM)] {
        local.add_commit(c, f);
    }
    local.set_tracking("main", &cid(&h.a));

    let r = push(&srv.client(), &local, "main", &cid(&h.m), None).unwrap();
    assert!(!r.up_to_date);
    assert_eq!(r.old_head, Some(cid(&h.a)));
    assert_eq!(
        r.commits_sent, 3,
        "b, c, m (f already on server via feature)"
    );
    let req = srv.with(|s| s.requests("/push"))[0].json();
    let sent: Vec<String> = req["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        sent,
        vec![h.b.id.to_string(), h.c.id.to_string(), h.m.id.to_string()],
        "topological order"
    );
    assert_eq!(req["expectedHead"], h.a.id.as_str());
    assert_eq!(req["commits"][2]["mergeParent"], h.f.id.as_str());

    // Blobs: server had hello, a1, f; new ones are a2, c, "".
    assert_eq!(r.blobs_uploaded, 3);
    let missing_req = srv.with(|s| s.requests("objects/missing"))[0].json();
    assert_eq!(missing_req["hashes"].as_array().unwrap().len(), 5);
    srv.with(|s| {
        assert_eq!(s.branches["main"], cid(&h.m));
        for blob in ["hello\n", "a1", "a2", "c", "f", ""] {
            assert!(s.blobs.contains_key(&ObjectId::hash_bytes(blob.as_bytes())));
        }
        assert!(s.commits.contains_key(&h.m.id));
    });
    assert_eq!(local.tracking("main"), Some(cid(&h.m)));

    // Pushing again: up to date, nothing sent.
    let r2 = push(&srv.client(), &local, "main", &cid(&h.m), None).unwrap();
    assert!(r2.up_to_date);
    assert_eq!(srv.with(|s| s.count("POST", "/push")), 1);
}

#[test]
fn push_new_branch_uses_null_expected_head() {
    let srv = FakeServer::start();
    let h = history();
    let local = FakeLocal::default();
    local.add_commit(&h.a, FA);
    local.add_commit(&h.b, FB);
    let r = push(&srv.client(), &local, "topic/x", &cid(&h.b), None).unwrap();
    assert_eq!(r.commits_sent, 2);
    let req = srv.with(|s| s.requests("/push"))[0].json();
    assert!(req["expectedHead"].is_null());
    assert_eq!(srv.with(|s| s.branches["topic/x"].clone()), cid(&h.b));
}

#[test]
fn push_rejects_non_fast_forward_locally() {
    let srv = FakeServer::start();
    let h = history();
    seed_server(&srv, &h);
    // Local knows only a ← b ← (local commit x); remote main is c (unknown locally).
    let local = FakeLocal::default();
    local.add_commit(&h.a, FA);
    local.add_commit(&h.b, FB);
    let x = commit(Some(&h.b), None, "x", 9000, FB);
    local.add_commit(&x, FB);
    let err = push(&srv.client(), &local, "main", &cid(&x), None).unwrap_err();
    match err {
        RemoteError::NonFastForward {
            current_head,
            local: true,
        } => assert_eq!(current_head, Some(cid(&h.c))),
        e => panic!("{e:?}"),
    }
    // Known but diverged: remote feature = f, local pushes b onto feature.
    local.add_commit(&h.f, FF);
    let err = push(&srv.client(), &local, "feature", &cid(&h.b), None).unwrap_err();
    assert!(matches!(
        err,
        RemoteError::NonFastForward { local: true, .. }
    ));
    srv.with(|s| {
        assert_eq!(s.count("POST", "objects/upload"), 0);
        assert_eq!(s.count("POST", "/push"), 0);
    });
}

#[test]
fn push_server_409_is_reported_and_not_retried() {
    let srv = FakeServer::start();
    let h = history();
    srv.with(|s| {
        s.add_commit(&h.a, FA);
        s.add_commit(&h.f, FF);
        s.branches.insert("main".into(), cid(&h.a));
        // Someone else pushes f to main between our refs and our push.
        s.race_head = Some(cid(&h.f));
    });
    let local = FakeLocal::default();
    local.add_commit(&h.a, FA);
    local.add_commit(&h.b, FB);
    local.set_tracking("main", &cid(&h.a));
    let err = push(&srv.client(), &local, "main", &cid(&h.b), None).unwrap_err();
    match err {
        RemoteError::NonFastForward {
            current_head,
            local: false,
        } => assert_eq!(current_head, Some(cid(&h.f))),
        e => panic!("{e:?}"),
    }
    assert_eq!(srv.with(|s| s.count("POST", "/push")), 1);
    assert_eq!(
        local.tracking("main"),
        Some(cid(&h.a)),
        "tracking ref untouched"
    );
}

#[test]
fn push_5xx_is_never_retried_and_422_is_typed() {
    let srv = FakeServer::start();
    let h = history();
    let local = FakeLocal::default();
    local.add_commit(&h.a, FA);
    srv.with(|s| {
        s.fail_times.insert("/push".into(), 1);
    });
    let err = push(&srv.client(), &local, "main", &cid(&h.a), None).unwrap_err();
    assert!(matches!(err, RemoteError::Server { status: 500, .. }));
    assert_eq!(srv.with(|s| s.count("POST", "/push")), 1);

    srv.with(|s| {
        s.fixed.insert(
            "/push".into(),
            (
                422,
                r#"{"error":"missing_objects","message":"x","missing":["abc"]}"#.into(),
            ),
        );
    });
    let err = push(&srv.client(), &local, "main", &cid(&h.a), None).unwrap_err();
    match err {
        RemoteError::MissingObjects { code, missing, .. } => {
            assert_eq!(code, "missing_objects");
            assert_eq!(missing, vec!["abc".to_string()]);
        }
        e => panic!("{e:?}"),
    }
}

#[test]
fn push_refuses_corrupt_local_blob() {
    let srv = FakeServer::start();
    let h = history();
    let local = FakeLocal::default();
    local.add_commit(&h.a, FA);
    // Corrupt the local copy of "a1".
    local
        .state
        .lock()
        .unwrap()
        .blobs
        .insert(ObjectId::hash_bytes(b"a1"), b"tampered".to_vec());
    let err = push(&srv.client(), &local, "main", &cid(&h.a), None).unwrap_err();
    assert!(matches!(err, RemoteError::Pack(_)), "{err:?}");
    assert_eq!(srv.with(|s| s.count("POST", "/push")), 0);
}

// ---------------------------------------------------------------------------------------
// errors / auth
// ---------------------------------------------------------------------------------------

#[test]
fn http_errors_are_typed() {
    let srv = FakeServer::start();
    let c = srv.client();
    srv.with(|s| {
        s.fixed.insert(
            "/refs".into(),
            (
                403,
                r#"{"error":"permission_denied","message":"no"}"#.into(),
            ),
        );
    });
    assert!(matches!(c.refs(), Err(RemoteError::Forbidden { .. })));
    srv.with(|s| {
        s.fixed.insert(
            "/refs".into(),
            (404, r#"{"error":"repository_not_found"}"#.into()),
        );
    });
    assert!(matches!(c.refs(), Err(RemoteError::NotFound { .. })));
    srv.with(|s| s.fixed.clear());
    let ghost = ObjectId::hash_bytes(b"ghost");
    match c.objects_download(&[ghost], |_| Ok(())) {
        Err(RemoteError::MissingObjects { code, missing, .. }) => {
            assert_eq!(code, "object_not_found");
            assert_eq!(missing, vec![ghost.to_hex()]);
        }
        other => panic!("{other:?}"),
    }
    srv.with(|s| s.auth = Some("Basic nope".into()));
    assert!(matches!(c.refs(), Err(RemoteError::Unauthorized { .. })));
}

#[test]
fn basic_auth_is_sent() {
    let srv = FakeServer::start();
    let auth = fullrepo_remote::BasicAuth::new("me@example.com", "tok").unwrap();
    srv.with(|s| s.auth = Some("Basic bWVAZXhhbXBsZS5jb206dG9r".into()));
    let c = srv.client_with_auth(Some(auth));
    c.refs().unwrap();
    let hs = c.handshake().unwrap();
    assert!(hs.user.is_some());
    assert!(hs.permissions.unwrap().can_push);
}

#[test]
fn login_validates_token_and_saves_confirmed_identity() {
    use fullrepo_remote::credentials::*;
    let srv = FakeServer::start();
    let home = tempfile::tempdir().unwrap();
    let store = CredentialStore::new(
        CredentialPaths::for_home(home.path()),
        Box::<MemoryBackend>::default(),
        EnvOverride::default(),
    );
    srv.with(|s| s.auth = Some("Basic d3JvbmdAeDp0b2s=".into())); // wrong@x:tok
    let out = login(
        &store,
        &srv.url,
        "wrong@x",
        &Secret::new("tok"),
        &test_config(),
    )
    .unwrap();
    assert_eq!(out.credential.email, "me@example.com");
    assert_eq!(out.credential.user_uid.as_deref(), Some("uid-7"));
    let found = store.lookup(&format!("{}/", srv.url)).unwrap().unwrap();
    assert_eq!(found.token.expose(), "tok");
    assert_eq!(found.email, "me@example.com");
    assert_eq!(srv.with(|s| s.count("GET", "/api/auth/self")), 1);

    let err = login(
        &store,
        &srv.url,
        "wrong@x",
        &Secret::new("bad"),
        &test_config(),
    )
    .unwrap_err();
    assert!(matches!(err, RemoteError::Unauthorized { .. }));
    // Failed login leaves the stored token untouched.
    assert_eq!(
        store.lookup(&srv.url).unwrap().unwrap().token.expose(),
        "tok"
    );
}

// ---------------------------------------------------------------------------------------
// clone / releases
// ---------------------------------------------------------------------------------------

#[test]
fn clone_into_non_empty_dir_is_refused() {
    let srv = FakeServer::start();
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("existing.txt"), "keep me").unwrap();
    let cfg = RemoteConfig::new(&srv.url, REPO);
    let err = clone_repository(
        tmp.path(),
        &cfg,
        &srv.client(),
        |_, _| -> Result<FakeLocal, _> { panic!("init must not run") },
        None,
    )
    .unwrap_err();
    assert!(matches!(err, RemoteError::Usage(_)), "{err:?}");
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("existing.txt")).unwrap(),
        "keep me"
    );
    assert_eq!(srv.with(|s| s.log.len()), 0, "refused before any request");
    let file = tmp.path().join("existing.txt");
    assert!(prepare_clone_dir(&file).is_err());
}

#[test]
fn clone_downloads_and_cleans_up_on_failure() {
    let srv = FakeServer::start();
    let h = history();
    seed_server(&srv, &h);
    let tmp = tempfile::tempdir().unwrap();
    let cfg = RemoteConfig::new(&srv.url, REPO);

    // Success into a new nested directory.
    let dest = tmp.path().join("new/clone");
    let out = clone_repository(
        &dest,
        &cfg,
        &srv.client(),
        |dir, branch| {
            assert_eq!(branch, "main");
            std::fs::create_dir_all(dir.join(".fullrepo"))?;
            Ok(FakeLocal::default())
        },
        None,
    )
    .unwrap();
    assert_eq!(out.default_branch, "main");
    assert_eq!(out.head, Some(cid(&h.c)));
    assert_eq!(out.local.n_commits(), 5);
    let rc = RemoteConfig::load(&dest.join(".fullrepo")).unwrap();
    assert_eq!(rc.repo_key, REPO);
    out.guard.keep();
    assert!(dest.join(".fullrepo/remote.json").exists());

    // Failure (corrupt download): created directories are removed again.
    srv.with(|s| s.corrupt_download = true);
    let dest2 = tmp.path().join("fresh/clone2");
    let err = clone_repository(
        &dest2,
        &cfg,
        &srv.client(),
        |dir, _| {
            std::fs::create_dir_all(dir.join(".fullrepo"))?;
            Ok(FakeLocal::default())
        },
        None,
    )
    .unwrap_err();
    assert!(matches!(err, RemoteError::Pack(_)));
    assert!(!tmp.path().join("fresh").exists());

    // Failure into an existing empty dir: the dir stays, but is empty again.
    let dest3 = tmp.path().join("empty");
    std::fs::create_dir(&dest3).unwrap();
    let _ = clone_repository(
        &dest3,
        &cfg,
        &srv.client(),
        |dir, _| {
            std::fs::create_dir_all(dir.join(".fullrepo"))?;
            Ok(FakeLocal::default())
        },
        None,
    )
    .unwrap_err();
    assert!(dest3.is_dir());
    assert_eq!(std::fs::read_dir(&dest3).unwrap().count(), 0);
}

#[test]
fn release_snapshot_fetch() {
    let srv = FakeServer::start();
    let h = history();
    seed_server(&srv, &h);
    srv.with(|s| {
        s.releases.insert(
            "latest".into(),
            serde_json::json!({"id":2,"version":"1.1.0","snapshotCommitId":h.c.id,"createdAt":"2026-11-22T10:00:00","tasks":[]}),
        );
        s.releases.insert(
            "1.0.0".into(),
            serde_json::json!({"id":1,"version":"1.0.0","snapshotCommitId":h.b.id,"createdAt":[2026,11,1,9,0]}),
        );
    });
    let local = FakeLocal::default();
    let snap = fetch_release_snapshot(&srv.client(), &local, "1.0.0", None).unwrap();
    assert_eq!(snap.commit, cid(&h.b));
    assert_eq!(snap.stats.commits_stored, 2);
    assert!(local.tracking("main").is_none(), "refs untouched");

    let snap = fetch_release_snapshot(&srv.client(), &local, "latest", None).unwrap();
    assert_eq!(snap.commit, cid(&h.c));
    assert_eq!(snap.release.version.as_deref(), Some("1.1.0"));
    assert_eq!(snap.stats.commits_stored, 1, "a, b already local");
    assert_eq!(local.n_commits(), 3);
    assert!(local.state.lock().unwrap().commits.contains_key(&h.c.id));
    // The "latest" path was used verbatim.
    assert_eq!(srv.with(|s| s.count("GET", "/releases/latest")), 1);

    let err = fetch_release_snapshot(&srv.client(), &local, "9.9.9", None).unwrap_err();
    assert!(matches!(err, RemoteError::NotFound { .. }));
}

#[test]
fn server_sending_bad_paths_or_incomplete_history_is_rejected() {
    let srv = FakeServer::start();
    let evil = commit(None, None, "evil", 1, &[("../escape", "x")]);
    srv.with(|s| {
        s.add_commit(&evil, &[("../escape", "x")]);
        s.branches.insert("main".into(), cid(&evil));
    });
    let local = FakeLocal::default();
    let err = fetch(&srv.client(), &local, None).unwrap_err();
    assert!(matches!(err, RemoteError::InvalidPath(_)), "{err:?}");
    assert_eq!(local.n_blobs(), 0);
    assert!(local.tracking("main").is_none());

    // Orphan parent: server returns a commit whose parent it does not send.
    let srv = FakeServer::start();
    let h = history();
    srv.with(|s| {
        s.add_commit(&h.b, FB); // parent a missing on the server
        s.branches.insert("main".into(), cid(&h.b));
    });
    let err = fetch(&srv.client(), &local, None).unwrap_err();
    assert!(matches!(err, RemoteError::Protocol(_)), "{err:?}");
    assert!(local.tracking("main").is_none());
}

#[test]
fn truncated_commits_fetch_is_continued() {
    let srv = FakeServer::start();
    let h = history();
    seed_server(&srv, &h);
    srv.with(|s| s.fetch_limit = Some(2));
    let local = FakeLocal::default();
    let r = fetch(&srv.client(), &local, None).unwrap();
    assert_eq!(r.stats.commits_stored, 5);
    assert_eq!(local.tracking("merged"), Some(cid(&h.m)));
    let reqs = srv.with(|s| s.requests("commits/fetch"));
    assert_eq!(reqs.len(), 3, "2 + 2 + 1 commits");
    // Later requests advertise what the earlier batches stored.
    assert!(!reqs[1].json()["haves"].as_array().unwrap().is_empty());
}

#[test]
fn flows_work_against_a_real_core_repository() {
    use fullrepo_remote::CoreRepo;
    let srv = FakeServer::start();
    let h = history();
    seed_server(&srv, &h);
    let tmp = tempfile::tempdir().unwrap();
    let repo = fullrepo_core::Repository::init(tmp.path()).unwrap();
    {
        let lock = repo.lock().unwrap();
        let local = CoreRepo::new(&repo, &lock);
        let r = fetch(&srv.client(), &local, None).unwrap();
        assert_eq!(r.stats.commits_stored, 5);
        assert_eq!(
            repo.refs().remote_tip("merged").unwrap(),
            Some(h.m.id.clone())
        );
        let fsck = fullrepo_core::fsck::fsck(&repo).unwrap();
        assert!(!fsck.has_errors(), "{:?}", fsck.findings);

        // A new local commit on top of origin/main, pushed back.
        let mut files = h.c.files.clone();
        let blob = repo.objects().store_bytes(b"new content").unwrap();
        files.insert("new.txt".into(), blob);
        let n = fullrepo_core::Commit::new(
            Some(h.c.id.clone()),
            None,
            "local".into(),
            "2026-11-22T11:00:00.000Z".into(),
            Some("main".into()),
            files,
        );
        repo.write_commit(&n).unwrap();
        let r = push(&srv.client(), &local, "main", &cid(&n), None).unwrap();
        assert_eq!(r.commits_sent, 1);
        assert_eq!(r.blobs_uploaded, 1);
        assert_eq!(repo.refs().remote_tip("main").unwrap(), Some(n.id.clone()));
    }
    assert!(!repo.vcs_dir().join("index.lock").exists());
    srv.with(|s| assert!(s.blobs.contains_key(&ObjectId::hash_bytes(b"new content"))));
}
