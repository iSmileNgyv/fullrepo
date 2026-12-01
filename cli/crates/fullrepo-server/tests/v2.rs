mod common;

use common::*;
use serde_json::{json, Value};
use std::collections::BTreeSet;

fn fetch(repo: &Repo, wants: &[&str], haves: &[&str], limit: Option<u64>) -> Value {
    let mut body = json!({"wants": wants, "haves": haves});
    if let Some(l) = limit {
        body["limit"] = json!(l);
    }
    repo.v2post("/commits/fetch", &body).send().ok()
}

fn chain(repo: &Repo, branch: &str, expected: Option<&str>, n: usize) -> Vec<Cm> {
    let mut out: Vec<Cm> = vec![];
    for i in 0..n {
        let parent = out
            .last()
            .map(|c| c.id.clone())
            .or(expected.map(String::from));
        let content = format!("{branch} {i} {}", uniq());
        let cm = make_commit(
            parent.as_deref(),
            None,
            &format!("{branch} {i}"),
            branch,
            &[("f.txt", content.as_bytes()), ("keep.txt", b"keep")],
        );
        out.push(cm);
    }
    let refs: Vec<&Cm> = out.iter().collect();
    v2_push_ok(repo, branch, expected, &refs);
    out
}

#[tokio::test]
async fn refs_shape_empty_and_populated() {
    run(|http| {
        let repo = http.new_repo();
        let v = repo.v2get("/refs").send().ok();
        assert_shape(
            &v,
            &obj(vec![
                ("branches", map_of(T::Str)),
                ("defaultBranch", T::Str),
            ]),
        );
        assert_eq!(v, json!({"branches": {}, "defaultBranch": "main"}));

        let cs = chain(&repo, "main", None, 2);
        let other = chain(&repo, "feature/x", None, 1);
        let v = repo.v2get("/refs").send().ok();
        assert_eq!(
            v["branches"],
            json!({"main": cs[1].id, "feature/x": other[0].id})
        );
    })
    .await;
}

#[tokio::test]
async fn refs_via_jwt_work_too_and_require_read() {
    run(|http| {
        let repo = http.new_repo();
        http.req("GET", &repo.v2("/refs"))
            .auth(&repo.owner.jwt())
            .send()
            .expect(200);
        let none = granted_user(&repo, perms(false));
        expect_v2_error(
            http.req("GET", &repo.v2("/refs")).auth(&none.jwt()).send(),
            403,
            "permission_denied",
        );
    })
    .await;
}

#[tokio::test]
async fn pat_without_token_permission_is_403_in_v2() {
    run(|http| {
        let repo = http.new_repo();
        let guest = http.new_user();
        grant(&repo, &guest, perms(true));
        let pat = http.new_pat(&guest, "cli");
        // v1 would answer 401 TOKEN_PERMISSION_REQUIRED; v2 answers 403 permission_denied
        expect_v2_error(
            http.req("GET", &repo.v2("/refs"))
                .auth(&basic(&guest, &pat))
                .send(),
            403,
            "permission_denied",
        );
    })
    .await;
}

#[tokio::test]
async fn read_only_token_cannot_upload_or_push() {
    run(|http| {
        let repo = http.new_repo();
        http.req(
            "PUT",
            &format!("/api/auth/tokens/{}/permissions/{}", repo.pat.id, repo.key),
        )
        .auth(&repo.owner.jwt())
        .json(&perms_with(false, &[("canRead", true)]))
        .send()
        .expect(200);
        repo.v2get("/refs").send().expect(200);
        expect_v2_error(upload(&repo, pack_zst(&[b"x"])), 403, "permission_denied");
        let r = repo
            .v2post(
                "/push",
                &json!({"branch": "main", "expectedHead": null, "newHead": "abc", "commits": []}),
            )
            .send();
        expect_v2_error(r, 403, "permission_denied");
    })
    .await;
}

#[tokio::test]
async fn upload_counts_stored_and_already_present() {
    run(|http| {
        let repo = http.new_repo();
        let v = upload(&repo, pack_zst(&[b"u1", b"u2"])).ok();
        assert_shape(
            &v,
            &obj(vec![("stored", T::Int), ("alreadyPresent", T::Int)]),
        );
        assert_eq!(v, json!({"stored": 2, "alreadyPresent": 0}));
        let v = upload(&repo, pack_zst(&[b"u1", b"u2"])).ok();
        assert_eq!(v, json!({"stored": 0, "alreadyPresent": 2}));
        let v = upload(&repo, pack_zst(&[b"u2", b"u3"])).ok();
        assert_eq!(v, json!({"stored": 1, "alreadyPresent": 1}));
        // duplicates inside a pack count once as stored, then as already present
        let v = upload(&repo, pack_zst(&[b"d1", b"d1"])).ok();
        assert_eq!(v, json!({"stored": 1, "alreadyPresent": 1}));
        // empty pack and empty object
        assert_eq!(
            upload(&repo, pack_zst(&[])).ok(),
            json!({"stored": 0, "alreadyPresent": 0})
        );
        assert_eq!(
            upload(&repo, pack_zst(&[b""])).ok(),
            json!({"stored": 1, "alreadyPresent": 0})
        );
        // uploaded blobs are visible to negotiation and to v1 blob download
        let v = repo
            .v2post(
                "/objects/missing",
                &json!({"hashes": [sha256_hex(b"u1"), sha256_hex(b"u3")]}),
            )
            .send()
            .ok();
        assert_eq!(v["missing"], json!([]));
        let r = repo
            .get(&format!("/blobs/{}", sha256_hex(b"u1")))
            .send()
            .expect(200);
        assert_eq!(r.body, b"u1");
    })
    .await;
}

#[tokio::test]
async fn corrupt_packs_are_422_and_store_nothing() {
    run(|http| {
        let repo = http.new_repo();
        let good_obj = b"valid-object-before-the-bad-one";
        let raw = pack_of(&[good_obj, b"x1"]);

        // not zstd at all
        let v = expect_v2_error(
            upload(&repo, b"this is not zstd".to_vec()),
            422,
            "corrupt_pack",
        );
        assert_eq!(v["reason"], json!("bad_compression"));
        // empty body
        let v = expect_v2_error(upload(&repo, vec![]), 422, "corrupt_pack");
        assert_eq!(v["reason"], json!("truncated"));
        // bad magic
        let mut bad = raw.clone();
        bad[0] = b'X';
        let v = expect_v2_error(upload(&repo, zstd_compress(&bad)), 422, "corrupt_pack");
        assert_eq!(v["reason"], json!("bad_magic"));
        // object content does not match its id
        let mut bad = raw.clone();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        let v = expect_v2_error(upload(&repo, zstd_compress(&bad)), 422, "corrupt_pack");
        assert_eq!(v["reason"], json!("hash_mismatch"));
        // trailing bytes after the last object
        let mut bad = raw.clone();
        bad.push(0);
        let v = expect_v2_error(upload(&repo, zstd_compress(&bad)), 422, "corrupt_pack");
        assert_eq!(v["reason"], json!("trailing_bytes"));
        // declares more objects than present
        let mut bad = raw.clone();
        bad[7] = 3;
        let v = expect_v2_error(upload(&repo, zstd_compress(&bad)), 422, "corrupt_pack");
        assert_eq!(v["reason"], json!("truncated"));
        // absurd object length
        let mut bad = raw.clone();
        bad[8 + 32..8 + 40].copy_from_slice(&u64::MAX.to_be_bytes());
        let v = expect_v2_error(upload(&repo, zstd_compress(&bad)), 422, "corrupt_pack");
        assert_eq!(v["reason"], json!("object_too_large"));
        // a cut-off zstd frame is rejected too (reported as truncated or as a compression error)
        let frame = zstd_compress(&raw);
        let v = expect_v2_error(
            upload(&repo, frame[..frame.len() - 6].to_vec()),
            422,
            "corrupt_pack",
        );
        assert!(
            ["truncated", "bad_compression"].contains(&v["reason"].as_str().unwrap()),
            "{v}"
        );

        // none of the objects (not even the valid one placed before the bad one) became visible
        let missing = repo
            .v2post(
                "/objects/missing",
                &json!({"hashes": [sha256_hex(good_obj), sha256_hex(b"x1")]}),
            )
            .send()
            .ok();
        assert_eq!(missing["missing"].as_array().unwrap().len(), 2);
    })
    .await;
}

#[tokio::test]
async fn download_returns_a_valid_pack_in_request_order_without_duplicates() {
    run(|http| {
        let repo = http.new_repo();
        let blobs: Vec<Vec<u8>> = vec![
            b"one".to_vec(),
            vec![],
            b"three\n".to_vec(),
            (0..=255u8).collect(),
        ];
        let refs: Vec<&[u8]> = blobs.iter().map(|b| b.as_slice()).collect();
        upload(&repo, pack_zst(&refs)).expect(200);
        let order = [3usize, 0, 2, 3, 1];
        let hashes: Vec<String> = order.iter().map(|i| sha256_hex(&blobs[*i])).collect();

        let r = http
            .req("POST", &repo.v2("/objects/download"))
            .auth(&repo.auth())
            .header("Accept", "application/x-fullrepo-pack")
            .json(&json!({"hashes": hashes}))
            .send()
            .expect(200);
        assert_eq!(
            r.header("content-type"),
            Some("application/x-fullrepo-pack")
        );
        let raw = zstd::decode_all(&r.body[..]).expect("a valid zstd stream");
        let objs = parse_pack(&raw);
        let got: Vec<&str> = objs.iter().map(|(i, _)| i.as_str()).collect();
        let want: Vec<String> = [3usize, 0, 2, 1]
            .iter()
            .map(|i| sha256_hex(&blobs[*i]))
            .collect();
        assert_eq!(
            got,
            want.iter().map(String::as_str).collect::<Vec<_>>(),
            "request order, each id once"
        );
        for (id, data) in &objs {
            assert_eq!(&sha256_hex(data), id);
        }
        // same without the Accept header
        repo.v2post(
            "/objects/download",
            &json!({"hashes": [sha256_hex(b"one")]}),
        )
        .send()
        .expect(200);
    })
    .await;
}

#[tokio::test]
async fn download_with_a_missing_object_is_404_object_not_found() {
    run(|http| {
        let repo = http.new_repo();
        upload(&repo, pack_zst(&[b"present"])).expect(200);
        let m1 = sha256_hex(b"absent-1");
        let m2 = sha256_hex(b"absent-2");
        let v = expect_v2_error(
            repo.v2post(
                "/objects/download",
                &json!({"hashes": [sha256_hex(b"present"), m1, m2, m1]}),
            )
            .send(),
            404,
            "object_not_found",
        );
        assert_eq!(v["missing"], json!([m1, m2]));
        expect_v2_error(
            repo.v2post("/objects/download", &json!({"hashes": ["nothex"]}))
                .send(),
            400,
            "invalid_request",
        );
        expect_v2_error(
            repo.v2post("/objects/download", &json!({})).send(),
            400,
            "invalid_request",
        );
    })
    .await;
}

#[tokio::test]
async fn commits_missing() {
    run(|http| {
        let repo = http.new_repo();
        let cs = chain(&repo, "main", None, 2);
        let v = repo
            .v2post(
                "/commits/missing",
                &json!({"ids": [cs[1].id, "unknown-id", cs[0].id, "unknown-id", "another"]}),
            )
            .send()
            .ok();
        assert_shape(&v, &obj(vec![("missing", arr(T::Str))]));
        assert_eq!(v["missing"], json!(["unknown-id", "another"]));
        expect_v2_error(
            repo.v2post("/commits/missing", &json!({"ids": ["../x"]}))
                .send(),
            400,
            "invalid_request",
        );
        expect_v2_error(
            repo.v2post("/commits/missing", &json!({})).send(),
            400,
            "invalid_request",
        );
    })
    .await;
}

fn ids_of_commits(v: &Value) -> Vec<String> {
    v["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn commits_fetch_follows_merge_parents_and_orders_topologically() {
    run(|http| {
        let repo = http.new_repo();
        let a = make_commit(None, None, "a", "main", &[("README.md", b"root")]);
        let b = make_commit(Some(&a.id), None, "b", "main", &[]);
        let c = make_commit(Some(&b.id), None, "c", "main", &[]);
        let d1 = make_commit(Some(&b.id), None, "d1", "side", &[]);
        let d2 = make_commit(Some(&d1.id), None, "d2", "side", &[]);
        let m = make_commit(Some(&c.id), Some(&d2.id), "m", "main", &[]);
        let e = make_commit(Some(&m.id), None, "e", "main", &[]);
        v2_push_ok(&repo, "main", None, &[&a]);
        v2_push_ok(&repo, "main", Some(&a.id), &[&b, &c, &d1, &d2, &m, &e]);

        let all = fetch(&repo, &[&e.id], &[], None);
        let order = ids_of_commits(&all);
        let expected: BTreeSet<_> = [&a, &b, &c, &d1, &d2, &m, &e]
            .into_iter()
            .map(|commit| commit.id.clone())
            .collect();
        assert_eq!(order.len(), expected.len());
        assert_eq!(order.iter().cloned().collect::<BTreeSet<_>>(), expected);
        let mut prefix = BTreeSet::new();
        for node in all["commits"].as_array().unwrap() {
            for parent in ["parent", "mergeParent"]
                .into_iter()
                .filter_map(|key| node[key].as_str())
            {
                assert!(prefix.contains(parent));
            }
            assert!(prefix.insert(node["id"].as_str().unwrap()));
        }
        let merge = &all["commits"][order.iter().position(|id| id == &m.id).unwrap()];
        assert_eq!(merge["parent"], c.id);
        assert_eq!(merge["mergeParent"], d2.id);
        let root = &all["commits"][0];
        assert_eq!(root.get("mergeParent"), Some(&Value::Null));
        assert!(root.get("authorUid").is_some());
        assert!(root["files"].get("README.md").is_some());

        for (want, have, remaining) in [
            (&e, &c, vec![&d1, &d2, &m, &e]),
            (&e, &d2, vec![&c, &m, &e]),
            (&e, &m, vec![&e]),
            (&c, &e, vec![]),
        ] {
            let body = fetch(&repo, &[&want.id], &[&have.id], None);
            let expected: BTreeSet<_> = remaining
                .into_iter()
                .map(|commit| commit.id.clone())
                .collect();
            assert_eq!(
                ids_of_commits(&body).into_iter().collect::<BTreeSet<_>>(),
                expected
            );
        }
        assert_eq!(
            ids_of_commits(&fetch(&repo, &[&e.id], &["unknown"], None)).len(),
            7
        );
        let limited = fetch(&repo, &[&e.id], &[&b.id], Some(2));
        assert_eq!(limited["truncated"], true);
        let commits = limited["commits"].as_array().unwrap();
        assert_eq!(commits.len(), 2);
        let mut allowed = BTreeSet::from([a.id.as_str(), b.id.as_str()]);
        for node in commits {
            assert!(allowed.contains(node["parent"].as_str().unwrap()));
            allowed.insert(node["id"].as_str().unwrap());
        }
        expect_v2_error(
            repo.v2post("/commits/fetch", &json!({"wants":["unknown"]}))
                .send(),
            404,
            "commit_not_found",
        );
    })
    .await;
}

#[tokio::test]
async fn push_creates_a_branch_and_fast_forwards_it() {
    run(|http| {
        let repo = http.new_repo();
        let c1 = make_commit(None, None, "c1", "main", &[("a.txt", b"1")]);
        upload_blobs(&repo, &c1.blobs);
        let v = v2_push_resp(&repo, "main", None, &c1.id, &[&c1]).ok();
        assert_shape(
            &v,
            &obj(vec![
                ("branch", T::Str),
                ("oldHead", T::OptStr),
                ("newHead", T::Str),
            ]),
        );
        assert_eq!(
            v,
            json!({"branch": "main", "oldHead": null, "newHead": c1.id})
        );

        let c2 = make_commit(Some(&c1.id), None, "c2", "main", &[("a.txt", b"2")]);
        upload_blobs(&repo, &c2.blobs);
        let v = v2_push_resp(&repo, "main", Some(&c1.id), &c2.id, &[&c2]).ok();
        assert_eq!(
            v,
            json!({"branch": "main", "oldHead": c1.id, "newHead": c2.id})
        );
        assert_eq!(
            repo.v2get("/refs").send().ok()["branches"]["main"],
            json!(c2.id)
        );
        // visible through v1 as well, with the same snapshot
        let got = repo.get(&format!("/commits/{}", c2.id)).send().ok();
        assert_eq!(got["files"], c2.json["files"]);
        assert_eq!(got["parent"], json!(c1.id));
        assert_eq!(got["message"], json!("c2"));
        assert_eq!(got["timestamp"], c2.json["timestamp"]);
    })
    .await;
}

#[tokio::test]
async fn push_with_a_stale_expected_head_is_409_with_current_head() {
    run(|http| {
        let repo = http.new_repo();
        let cs = chain(&repo, "main", None, 2);
        let c3 = make_commit(Some(&cs[0].id), None, "diverge", "main", &[("a.txt", b"x")]);
        upload_blobs(&repo, &c3.blobs);
        let v = expect_v2_error(
            v2_push_resp(&repo, "main", Some(&cs[0].id), &c3.id, &[&c3]),
            409,
            "non_fast_forward",
        );
        assert_eq!(v["currentHead"], json!(cs[1].id));
        // creating an existing branch (expected null) is also a conflict
        let v = expect_v2_error(
            v2_push_resp(&repo, "main", None, &c3.id, &[&c3]),
            409,
            "non_fast_forward",
        );
        assert_eq!(v["currentHead"], json!(cs[1].id));
        // expecting a head on a branch that does not exist: currentHead is null
        let v = expect_v2_error(
            v2_push_resp(&repo, "ghost", Some(&cs[0].id), &cs[1].id, &[]),
            409,
            "non_fast_forward",
        );
        assert!(v["currentHead"].is_null());
        // the stale push stored nothing
        assert_eq!(
            repo.v2get("/refs").send().ok()["branches"],
            json!({"main": cs[1].id})
        );
        let miss = repo
            .v2post("/commits/missing", &json!({"ids": [c3.id]}))
            .send()
            .ok();
        assert_eq!(miss["missing"], json!([c3.id]));
    })
    .await;
}

#[tokio::test]
async fn push_whose_new_head_does_not_descend_from_expected_is_409() {
    run(|http| {
    let repo = http.new_repo();
    let cs = chain(&repo, "main", None, 2);
    // a sibling of cs[1] built on cs[0]: expected = cs[1] is not its ancestor
    let sib = make_commit(Some(&cs[0].id), None, "sibling", "main", &[("a.txt", b"sib")]);
    upload_blobs(&repo, &sib.blobs);
    expect_v2_error(v2_push_resp(&repo, "main", Some(&cs[1].id), &sib.id, &[&sib]), 409, "non_fast_forward");
    // newHead neither in the batch nor on the server
    let ghost = "d".repeat(64);
    let r = repo.v2post("/push", &json!({"branch": "main", "expectedHead": cs[1].id, "newHead": ghost, "commits": []})).send();
    expect_v2_error(r, 409, "non_fast_forward");
    assert_eq!(repo.v2get("/refs").send().ok()["branches"]["main"], json!(cs[1].id));
    }).await;
}

#[tokio::test]
async fn push_422_missing_objects_lists_blobs_sorted() {
    run(|http| {
        let repo = http.new_repo();
        let c = make_commit(
            None,
            None,
            "c",
            "main",
            &[("a.txt", b"not uploaded a"), ("b.txt", b"not uploaded b")],
        );
        let v = expect_v2_error(
            v2_push_resp(&repo, "main", None, &c.id, &[&c]),
            422,
            "missing_objects",
        );
        let mut want: Vec<String> = c.blobs.keys().cloned().collect();
        want.sort();
        assert_eq!(v["missing"], json!(want));
        // upload one of them: only the other is reported
        let first = c.blobs.values().next().unwrap().clone();
        upload(&repo, pack_zst(&[&first])).expect(200);
        let v = expect_v2_error(
            v2_push_resp(&repo, "main", None, &c.id, &[&c]),
            422,
            "missing_objects",
        );
        assert_eq!(v["missing"].as_array().unwrap().len(), 1);
        // nothing moved
        assert_eq!(repo.v2get("/refs").send().ok()["branches"], json!({}));
    })
    .await;
}

#[tokio::test]
async fn push_422_missing_parents() {
    run(|http| {
        let repo = http.new_repo();
        let orphan_parent = "c".repeat(64);
        let c = make_commit(
            Some(&orphan_parent),
            None,
            "orphan",
            "main",
            &[("a.txt", b"1")],
        );
        upload_blobs(&repo, &c.blobs);
        let v = expect_v2_error(
            v2_push_resp(&repo, "main", None, &c.id, &[&c]),
            422,
            "missing_parents",
        );
        assert_eq!(v["missing"], json!([orphan_parent]));
        // a parent that comes LATER in the batch is not good enough
        let a = make_commit(None, None, "a", "main", &[("a.txt", b"a")]);
        let b = make_commit(Some(&a.id), None, "b", "main", &[("a.txt", b"b")]);
        upload_blobs(&repo, &a.blobs);
        upload_blobs(&repo, &b.blobs);
        let v = expect_v2_error(
            v2_push_resp(&repo, "main", None, &b.id, &[&b, &a]),
            422,
            "missing_parents",
        );
        assert_eq!(v["missing"], json!([a.id]));
        // in the right order it works
        v2_push_resp(&repo, "main", None, &b.id, &[&a, &b]).expect(200);
    })
    .await;
}

#[tokio::test]
async fn push_422_invalid_path_names_commit_and_path() {
    run(|http| {
        let repo = http.new_repo();
        let head = chain(&repo, "main", None, 1);
        for bad in [
            "../x",
            "/abs",
            ".fullrepo/HEAD",
            "a/.git/x",
            "a\\b",
            "a//b",
            "C:/x",
            "",
        ] {
            let c = make_commit(Some(&head[0].id), None, "bad", "main", &[(bad, b"payload")]);
            upload_blobs(&repo, &c.blobs);
            let v = expect_v2_error(
                v2_push_resp(&repo, "main", Some(&head[0].id), &c.id, &[&c]),
                422,
                "invalid_path",
            );
            assert_eq!(v["commit"], json!(c.id), "{bad:?}");
            assert_eq!(v["path"], json!(bad), "{bad:?}");
        }
        assert_eq!(
            repo.v2get("/refs").send().ok()["branches"]["main"],
            json!(head[0].id)
        );
    })
    .await;
}

#[tokio::test]
async fn push_400_cases() {
    run(|http| {
    let repo = http.new_repo();
    let c = chain(&repo, "main", None, 1);
    for bad in ["a..b", "a b", "-x", "/x", "x/", "x.lock", ""] {
        let r = repo.v2post("/push", &json!({"branch": bad, "expectedHead": null, "newHead": c[0].id, "commits": []})).send();
        expect_v2_error(r, 400, "invalid_branch");
    }
    let r = repo.v2post("/push", &json!({"expectedHead": null, "newHead": c[0].id, "commits": []})).send();
    expect_v2_error(r, 400, "invalid_branch");
    for (label, body) in [
        ("newHead missing", json!({"branch": "x"})),
        ("newHead bad", json!({"branch": "x", "newHead": "../x", "commits": []})),
        ("expectedHead bad", json!({"branch": "x", "expectedHead": "bad id", "newHead": c[0].id, "commits": []})),
    ] {
        let r = repo.v2post("/push", &body).send();
        let v = expect_v2_error(r, 400, "invalid_request");
        assert!(v["message"].is_string(), "{label}");
    }
    }).await;
}

#[tokio::test]
async fn concurrent_pushes_to_one_branch_serialise_exactly_one_wins() {
    run(|http| {
        let repo = http.new_repo();
        let base = chain(&repo, "main", None, 1);
        let n = 6;
        let candidates: Vec<Cm> = (0..n)
            .map(|i| {
                make_commit(
                    Some(&base[0].id),
                    None,
                    &format!("racer {i}"),
                    "main",
                    &[("f.txt", format!("racer {i}").as_bytes())],
                )
            })
            .collect();
        for c in &candidates {
            upload_blobs(&repo, &c.blobs);
        }
        let results: Vec<Resp> = std::thread::scope(|s| {
            let handles: Vec<_> = candidates
                .iter()
                .map(|c| {
                    let (repo, base) = (&repo, &base);
                    s.spawn(move || v2_push_resp(repo, "main", Some(&base[0].id), &c.id, &[c]))
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let wins: Vec<usize> = results
            .iter()
            .enumerate()
            .filter(|(_, r)| r.status == 200)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(
            wins.len(),
            1,
            "exactly one push wins: {:?}",
            results.iter().map(|r| r.status).collect::<Vec<_>>()
        );
        for (i, r) in results.iter().enumerate() {
            if i != wins[0] {
                assert_eq!(r.status, 409, "{}", r.text());
                assert_eq!(r.json()["error"], json!("non_fast_forward"));
            }
        }
        assert_eq!(
            repo.v2get("/refs").send().ok()["branches"]["main"],
            json!(candidates[wins[0]].id)
        );
    })
    .await;
}

#[tokio::test]
async fn v1_pushed_data_is_fetchable_through_v2_and_vice_versa() {
    run(|http| {
        let repo = http.new_repo();
        let c1 = push1(&repo, "main", None, "via v1", &[("a.txt", b"from v1")]);
        // v2 sees the ref, the commit and the blob
        assert_eq!(
            repo.v2get("/refs").send().ok()["branches"]["main"],
            json!(c1.id)
        );
        let v = fetch(&repo, &[&c1.id], &[], None);
        assert_eq!(v["commits"][0]["files"], c1.json["files"]);
        let r = repo
            .v2post(
                "/objects/download",
                &json!({"hashes": [sha256_hex(b"from v1")]}),
            )
            .send()
            .expect(200);
        assert_eq!(
            parse_pack(&zstd::decode_all(&r.body[..]).unwrap())[0].1,
            b"from v1"
        );

        // a v2 push on top is accepted by v1 reads
        let c2 = make_commit(
            Some(&c1.id),
            None,
            "via v2",
            "main",
            &[("a.txt", b"from v2")],
        );
        upload_blobs(&repo, &c2.blobs);
        v2_push_resp(&repo, "main", Some(&c1.id), &c2.id, &[&c2]).expect(200);
        let hist = repo.get("/commits").send().ok();
        assert_eq!(hist["commits"][0]["id"], json!(c2.id));
        // and a v1 push continues from the v2 head
        push1(
            &repo,
            "main",
            Some(&c2.id),
            "v1 again",
            &[("a.txt", b"v1 again")],
        );
    })
    .await;
}

/// A chunked upload that leaves the zstd frame open until the test releases it.
struct HeldUpload {
    head: std::io::Cursor<Vec<u8>>,
    tail: Option<(std::sync::mpsc::Receiver<()>, Vec<u8>)>,
}

impl std::io::Read for HeldUpload {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let count = self.head.read(buf)?;
        if count != 0 {
            return Ok(count);
        }
        if let Some((gate, tail)) = self.tail.take() {
            if gate.recv().is_ok() {
                self.head = std::io::Cursor::new(tail);
                return self.head.read(buf);
            }
        }
        Ok(0)
    }
}

#[tokio::test]
async fn upload_cap_returns_429_and_releases_slots_across_repositories() {
    let server = Server::start().await;
    let http = Http::new(&server);
    let base = server.base();
    let staging = server
        .state
        .config
        .fullrepo
        .storage
        .local
        .base_path
        .join(".staging");
    let checks = tokio::task::spawn_blocking(move || {
        let first = http.new_repo();
        let second = http.new_repo_for(&first.owner, json!({}));
        let other = http.new_repo();
        let frame = pack_zst(&[b"held-upload"]);
        let (head, tail) = frame.split_at(4);
        std::thread::scope(|scope| {
            let mut gates = Vec::new();
            let mut uploads = Vec::new();
            for index in 0..8 {
                let repo = if index % 2 == 0 { &first } else { &second };
                let url = format!("{base}{}", repo.v2("/objects/upload"));
                let auth = match repo.owner.jwt() {
                    Auth::Bearer(token) => format!("Bearer {token}"),
                    _ => unreachable!(),
                };
                let (sender, receiver) = std::sync::mpsc::channel();
                gates.push(sender);
                let body = HeldUpload {
                    head: std::io::Cursor::new(head.to_vec()),
                    tail: Some((receiver, tail.to_vec())),
                };
                uploads.push(scope.spawn(move || {
                    ureq::post(&url)
                        .set("Authorization", &auth)
                        .set("Content-Type", "application/x-fullrepo-pack")
                        .set("Transfer-Encoding", "chunked")
                        .send(body)
                        .unwrap()
                        .status()
                }));
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            while staging.read_dir().map_or(0, |entries| entries.count()) != 8 {
                assert!(
                    std::time::Instant::now() < deadline,
                    "all eight uploads must enter staging"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            for repo in [&first, &second] {
                expect_v2_error(
                    upload(repo, frame.clone()),
                    429,
                    "too_many_concurrent_uploads",
                );
            }
            upload(&other, frame.clone()).expect(200);
            for gate in gates {
                gate.send(()).unwrap();
            }
            for request in uploads {
                assert_eq!(request.join().unwrap(), 200);
            }
        });
        upload(&first, frame).expect(200);
    })
    .await;
    server.close().await;
    checks.unwrap();
}

#[tokio::test]
async fn malformed_ids_are_rejected() {
    run(|http| {
        let repo = http.new_repo();
        for (suffix, key) in [
            ("/objects/missing", "hashes"),
            ("/objects/download", "hashes"),
            ("/commits/missing", "ids"),
            ("/commits/fetch", "wants"),
        ] {
            expect_v2_error(
                repo.v2post(suffix, &json!({key:["not an id"]})).send(),
                400,
                "invalid_request",
            );
        }
        let too_many: Vec<_> = (0..10_001)
            .map(|index| sha256_hex(format!("object-{index}").as_bytes()))
            .collect();
        expect_v2_error(
            repo.v2post("/objects/missing", &json!({"hashes":too_many}))
                .send(),
            400,
            "invalid_request",
        );
    })
    .await;
}

#[tokio::test]
async fn merge_commit_push_is_accepted_as_fast_forward_through_either_parent() {
    run(|http| {
        let repo = http.new_repo();
        let root = make_commit(None, None, "root", "main", &[]);
        v2_push_ok(&repo, "main", None, &[&root]);
        let first = make_commit(Some(&root.id), None, "first", "main", &[]);
        let other = make_commit(Some(&root.id), None, "other", "side", &[]);
        v2_push_ok(&repo, "main", Some(&root.id), &[&first]);
        v2_push_ok(&repo, "side", None, &[&other]);
        let merge = make_commit(Some(&other.id), Some(&first.id), "merge", "main", &[]);
        let pushed = v2_push_ok(&repo, "main", Some(&first.id), &[&merge]);
        assert_eq!(pushed["oldHead"], first.id);
        assert_eq!(pushed["newHead"], merge.id);
        let body = repo.get(&format!("/commits/{}", merge.id)).send().ok();
        assert_eq!(body["parent"], other.id);
        assert_eq!(body["mergeParent"], first.id);
    })
    .await;
}

#[tokio::test]
async fn permissions_match_v1() {
    run(|http| {
        let repo = http.new_repo();
        let root = push1(&repo,"main",None,"root",&[("README.md",b"root")]);
        let reader = granted_user(&repo, perms_with(false, &[("canRead",true),("canPull",true)]));
        let stranger = http.new_user();
        for route in [repo.api("/refs"), repo.v2("/refs")] {
            http.req("GET",&route).auth(&reader.jwt()).send().expect(200);
            http.req("GET",&route).auth(&stranger.jwt()).send().expect(403);
            http.req("GET",&route).send().expect(401);
            http.req("GET",&route).basic(&repo.owner.email,"fr_wrong").send().expect(401);
        }
        repo.v2post("/commits/fetch",&json!({"wants":[root.id]})).auth(&reader.jwt()).send().expect(200);
        let blocked = http.req("POST",&repo.v2("/objects/upload")).auth(&reader.jwt())
            .raw(pack_zst(&[b"perm"]),"application/x-fullrepo-pack").send();
        expect_v2_error(blocked,403,"permission_denied");
        let commit = make_commit(Some(&root.id),None,"forbidden","main",&[]);
        let push = json!({"branch":"main","expectedHead":root.id,"newHead":commit.id,"commits":[commit.json]});
        expect_v2_error(repo.v2post("/push",&push).auth(&reader.jwt()).send(),403,"permission_denied");
        repo.post("/push",&json!({"branch":"main","baseCommitId":root.id,"newCommit":commit.json}))
            .auth(&reader.jwt()).send().expect(403);
        assert_eq!(repo.v2get("/refs").send().ok()["branches"]["main"],root.id);
        expect_v2_error(repo.v2post("/objects/download",&json!({"hashes":[sha256_hex(b"perm")]}))
            .auth(&stranger.jwt()).send(),403,"permission_denied");
        expect_v2_error(http.req("GET","/api/v2/repositories/does-not-exist/refs").auth(&repo.owner.jwt()).send(),
            404,"repository_not_found");
    }).await;
}
