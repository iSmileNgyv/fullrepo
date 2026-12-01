//! Protocol v2 (cli/DESIGN.md section 6): refs, object negotiation, zstd packs, commit graph fetch, push.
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

/// Build and v2-push a linear chain of `n` commits on `branch`, one file changing each time.
fn chain(repo: &Repo, branch: &str, expected: Option<&str>, n: usize) -> Vec<Cm> {
    let mut out: Vec<Cm> = vec![];
    for i in 0..n {
        let parent = out.last().map(|c| c.id.clone()).or(expected.map(String::from));
        let content = format!("{branch} {i} {}", uniq());
        let cm =
            make_commit(parent.as_deref(), None, &format!("{branch} {i}"), branch, &[("f.txt", content.as_bytes()), ("keep.txt", b"keep")]);
        out.push(cm);
    }
    let refs: Vec<&Cm> = out.iter().collect();
    v2_push_ok(repo, branch, expected, &refs);
    out
}

// ------------------------------------------------------------------ refs

#[test]
fn refs_shape_empty_and_populated() {
    let repo = new_repo();
    let v = repo.v2get("/refs").send().ok();
    assert_shape(&v, &obj(vec![("branches", map_of(T::Str)), ("defaultBranch", T::Str)]));
    assert_eq!(v, json!({"branches": {}, "defaultBranch": "main"}));

    let cs = chain(&repo, "main", None, 2);
    let other = chain(&repo, "feature/x", None, 1);
    let v = repo.v2get("/refs").send().ok();
    assert_eq!(v["branches"], json!({"main": cs[1].id, "feature/x": other[0].id}));
}

#[test]
fn refs_via_jwt_work_too_and_require_read() {
    let repo = new_repo();
    req("GET", &repo.v2("/refs")).auth(&repo.owner.jwt()).send().expect(200);
    let none = granted_user(&repo, perms(false));
    expect_v2_error(req("GET", &repo.v2("/refs")).auth(&none.jwt()).send(), 403, "permission_denied");
}

// ------------------------------------------------------------------ errors common to all v2 endpoints

#[test]
fn unauthenticated_v2_requests_get_the_v1_401_shape() {
    let repo = new_repo();
    for (m, tail) in [("GET", "/refs"), ("POST", "/objects/missing"), ("POST", "/push"), ("POST", "/objects/upload")] {
        let r = req(m, &repo.v2(tail)).send();
        expect_v1_error(r, 401, "UNAUTHORIZED");
    }
}

#[test]
fn unknown_repository_and_malformed_key() {
    let u = new_user();
    let pat = new_pat(&u, "cli");
    let a = basic(&u, &pat);
    let v = expect_v2_error(req("GET", "/api/v2/repositories/no-such-repo-xyz/refs").auth(&a).send(), 404, "repository_not_found");
    assert!(v["message"].as_str().unwrap().contains("no-such-repo-xyz"));
    expect_v2_error(req("GET", "/api/v2/repositories/bad.key/refs").auth(&a).send(), 400, "invalid_request");
}

#[test]
fn pat_without_token_permission_is_403_in_v2() {
    let repo = new_repo();
    let guest = new_user();
    grant(&repo, &guest, perms(true));
    let pat = new_pat(&guest, "cli");
    // v1 would answer 401 TOKEN_PERMISSION_REQUIRED; v2 answers 403 permission_denied
    expect_v2_error(req("GET", &repo.v2("/refs")).auth(&basic(&guest, &pat)).send(), 403, "permission_denied");
}

#[test]
fn read_only_token_cannot_upload_or_push() {
    let repo = new_repo();
    req("PUT", &format!("/api/auth/tokens/{}/permissions/{}", repo.pat.id, repo.key))
        .auth(&repo.owner.jwt())
        .json(&perms_with(false, &[("canRead", true)]))
        .send()
        .expect(200);
    repo.v2get("/refs").send().expect(200);
    expect_v2_error(upload(&repo, pack_zst(&[b"x"])), 403, "permission_denied");
    let r = repo.v2post("/push", &json!({"branch": "main", "expectedHead": null, "newHead": "abc", "commits": []})).send();
    expect_v2_error(r, 403, "permission_denied");
}

// ------------------------------------------------------------------ objects/missing

#[test]
fn objects_missing_reports_unknown_hashes_in_request_order_deduplicated() {
    let repo = new_repo();
    let have = pack_zst(&[b"have-1", b"have-2"]);
    upload(&repo, have).expect(200);
    let (h1, h2) = (sha256_hex(b"have-1"), sha256_hex(b"have-2"));
    let (m1, m2) = (sha256_hex(b"missing-1"), sha256_hex(b"missing-2"));
    let v = repo.v2post("/objects/missing", &json!({"hashes": [m2, h1, m1, m2, h2]})).send().ok();
    assert_shape(&v, &obj(vec![("missing", arr(T::Str))]));
    assert_eq!(v["missing"], json!([m2, m1]));
    let v = repo.v2post("/objects/missing", &json!({"hashes": []})).send().ok();
    assert_eq!(v, json!({"missing": []}));
}

#[test]
fn objects_missing_validates_input() {
    let repo = new_repo();
    for body in [
        json!({"hashes": ["XYZ"]}),
        json!({"hashes": [sha256_hex(b"q").to_uppercase()]}),
        json!({"hashes": [sha256_hex(b"q")[..63].to_string()]}),
        json!({}),
        json!({"hashes": null}),
    ] {
        expect_v2_error(repo.v2post("/objects/missing", &body).send(), 400, "invalid_request");
    }
    // more than 10 000 ids
    let many: Vec<String> = (0..10_001).map(|i| sha256_hex(format!("{i}").as_bytes())).collect();
    expect_v2_error(repo.v2post("/objects/missing", &json!({"hashes": many})).send(), 400, "invalid_request");
    let ok: Vec<String> = (0..10_000).map(|i| sha256_hex(format!("{i}").as_bytes())).collect();
    let v = repo.v2post("/objects/missing", &json!({"hashes": ok})).send().ok();
    assert_eq!(v["missing"].as_array().unwrap().len(), 10_000);
}

#[test]
fn malformed_json_and_missing_body_are_400_invalid_request_in_v2() {
    let repo = new_repo();
    let r = req("POST", &repo.v2("/objects/missing")).auth(&repo.auth()).raw(b"{nope".to_vec(), "application/json").send();
    expect_v2_error(r, 400, "invalid_request");
    let r = req("POST", &repo.v2("/commits/fetch")).auth(&repo.auth()).send();
    expect_v2_error(r, 400, "invalid_request");
}

// ------------------------------------------------------------------ upload

#[test]
fn upload_counts_stored_and_already_present() {
    let repo = new_repo();
    let v = upload(&repo, pack_zst(&[b"u1", b"u2"])).ok();
    assert_shape(&v, &obj(vec![("stored", T::Int), ("alreadyPresent", T::Int)]));
    assert_eq!(v, json!({"stored": 2, "alreadyPresent": 0}));
    let v = upload(&repo, pack_zst(&[b"u1", b"u2"])).ok();
    assert_eq!(v, json!({"stored": 0, "alreadyPresent": 2}));
    let v = upload(&repo, pack_zst(&[b"u2", b"u3"])).ok();
    assert_eq!(v, json!({"stored": 1, "alreadyPresent": 1}));
    // duplicates inside a pack count once as stored, then as already present
    let v = upload(&repo, pack_zst(&[b"d1", b"d1"])).ok();
    assert_eq!(v, json!({"stored": 1, "alreadyPresent": 1}));
    // empty pack and empty object
    assert_eq!(upload(&repo, pack_zst(&[])).ok(), json!({"stored": 0, "alreadyPresent": 0}));
    assert_eq!(upload(&repo, pack_zst(&[b""])).ok(), json!({"stored": 1, "alreadyPresent": 0}));
    // uploaded blobs are visible to negotiation and to v1 blob download
    let v = repo.v2post("/objects/missing", &json!({"hashes": [sha256_hex(b"u1"), sha256_hex(b"u3")]})).send().ok();
    assert_eq!(v["missing"], json!([]));
    let r = repo.get(&format!("/blobs/{}", sha256_hex(b"u1"))).send().expect(200);
    assert_eq!(r.body, b"u1");
}

#[test]
fn upload_is_scoped_per_repository() {
    let a = new_repo();
    let b = new_repo();
    upload(&a, pack_zst(&[b"only-a"])).expect(200);
    let v = b.v2post("/objects/missing", &json!({"hashes": [sha256_hex(b"only-a")]})).send().ok();
    assert_eq!(v["missing"].as_array().unwrap().len(), 1);
}

#[test]
fn upload_accepts_a_large_multi_object_pack() {
    let repo = new_repo();
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
    let small: Vec<Vec<u8>> = (0..300).map(|i| format!("small object {i}").into_bytes()).collect();
    let mut contents: Vec<&[u8]> = vec![&big];
    contents.extend(small.iter().map(|s| s.as_slice()));
    let v = upload(&repo, pack_zst(&contents)).ok();
    assert_eq!(v, json!({"stored": 301, "alreadyPresent": 0}));
    let r = repo.v2post("/objects/download", &json!({"hashes": [sha256_hex(&big)]})).send().expect(200);
    let objs = parse_pack(&zstd::decode_all(&r.body[..]).unwrap());
    assert_eq!(objs[0].1, big);
}

#[test]
fn corrupt_packs_are_422_and_store_nothing() {
    let repo = new_repo();
    let good_obj = b"valid-object-before-the-bad-one";
    let raw = pack_of(&[good_obj, b"x1"]);

    // not zstd at all
    let v = expect_v2_error(upload(&repo, b"this is not zstd".to_vec()), 422, "corrupt_pack");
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
    let v = expect_v2_error(upload(&repo, frame[..frame.len() - 6].to_vec()), 422, "corrupt_pack");
    assert!(["truncated", "bad_compression"].contains(&v["reason"].as_str().unwrap()), "{v}");

    // none of the objects (not even the valid one placed before the bad one) became visible
    let missing = repo.v2post("/objects/missing", &json!({"hashes": [sha256_hex(good_obj), sha256_hex(b"x1")]})).send().ok();
    assert_eq!(missing["missing"].as_array().unwrap().len(), 2);
}

#[test]
fn known_pack_interop_fixture() {
    // DESIGN.md Decisions (server) 9: the decompressed pack for "hello\n" and "" in that order.
    let hex_pack = "43565031 00000002 5891b5b522d5df086d0ff0b110fbd9d21bb4fc7163af34d08286a2e846f6be03 0000000000000006 68656c6c6f0a \
                    e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 0000000000000000";
    let raw = hex::decode(hex_pack.split_whitespace().collect::<String>()).unwrap();
    assert_eq!(raw, pack_of(&[b"hello\n", b""]), "our pack builder matches the fixture");
    let repo = new_repo();
    assert_eq!(upload(&repo, zstd_compress(&raw)).ok(), json!({"stored": 2, "alreadyPresent": 0}));
}

#[test]
fn concurrent_upload_cap_is_eight_per_user_across_repositories() {
    let repo = new_repo();
    let repo2 = new_repo_for(&repo.owner, json!({}));
    let user_b = new_repo();
    let frame = pack_zst(&[b"slow-1"]);
    let (head, tail) = frame.split_at(4);

    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let mut gates = vec![];
    let mut handles = vec![];
    for i in 0..8 {
        let (gate_tx, gate_rx) = std::sync::mpsc::channel();
        gates.push(gate_tx);
        let body = GatedBody { first: Some(head.to_vec()), rest: Some(tail.to_vec()), gate: gate_rx, started: started_tx.clone() };
        let target = if i % 2 == 0 { &repo } else { &repo2 };
        let (key, owner, pat) = (target.key.clone(), target.owner.clone(), target.pat.clone());
        handles.push(std::thread::spawn(move || {
            let r = Repo { key, owner, pat };
            upload_streaming(&r, body)
        }));
    }
    for _ in 0..8 {
        started_rx.recv_timeout(std::time::Duration::from_secs(30)).expect("upload started");
    }
    std::thread::sleep(std::time::Duration::from_millis(1500));

    // the ninth upload of the same user is refused, whichever repository it targets
    let v = expect_v2_error(upload(&repo, pack_zst(&[b"ninth"])), 429, "too_many_concurrent_uploads");
    assert!(v["message"].is_string());
    expect_v2_error(upload(&repo2, pack_zst(&[b"ninth-b"])), 429, "too_many_concurrent_uploads");
    // another user is unaffected
    upload(&user_b, pack_zst(&[b"other user"])).expect(200);
    // reads are not limited
    repo.v2get("/refs").send().expect(200);

    for g in &gates {
        g.send(()).unwrap();
    }
    for h in handles {
        let r = h.join().unwrap();
        assert_eq!(r.status, 200, "held upload completes: {}", r.text());
    }
    // slots are free again
    upload(&repo, pack_zst(&[b"after"])).expect(200);
}

// ------------------------------------------------------------------ download

#[test]
fn download_returns_a_valid_pack_in_request_order_without_duplicates() {
    let repo = new_repo();
    let blobs: Vec<Vec<u8>> = vec![b"one".to_vec(), vec![], b"three\n".to_vec(), (0..=255u8).collect()];
    let refs: Vec<&[u8]> = blobs.iter().map(|b| b.as_slice()).collect();
    upload(&repo, pack_zst(&refs)).expect(200);
    let order = [3usize, 0, 2, 3, 1];
    let hashes: Vec<String> = order.iter().map(|i| sha256_hex(&blobs[*i])).collect();

    let r = req("POST", &repo.v2("/objects/download"))
        .auth(&repo.auth())
        .header("Accept", "application/x-fullrepo-pack")
        .json(&json!({"hashes": hashes}))
        .send()
        .expect(200);
    assert_eq!(r.header("content-type"), Some("application/x-fullrepo-pack"));
    let raw = zstd::decode_all(&r.body[..]).expect("a valid zstd stream");
    let objs = parse_pack(&raw);
    let got: Vec<&str> = objs.iter().map(|(i, _)| i.as_str()).collect();
    let want: Vec<String> = [3usize, 0, 2, 1].iter().map(|i| sha256_hex(&blobs[*i])).collect();
    assert_eq!(got, want.iter().map(String::as_str).collect::<Vec<_>>(), "request order, each id once");
    for (id, data) in &objs {
        assert_eq!(&sha256_hex(data), id);
    }
    // same without the Accept header
    repo.v2post("/objects/download", &json!({"hashes": [sha256_hex(b"one")]})).send().expect(200);
}

#[test]
fn download_of_an_empty_list_is_an_empty_pack() {
    let repo = new_repo();
    let r = repo.v2post("/objects/download", &json!({"hashes": []})).send().expect(200);
    let objs = parse_pack(&zstd::decode_all(&r.body[..]).unwrap());
    assert!(objs.is_empty());
}

#[test]
fn download_with_a_missing_object_is_404_object_not_found() {
    let repo = new_repo();
    upload(&repo, pack_zst(&[b"present"])).expect(200);
    let m1 = sha256_hex(b"absent-1");
    let m2 = sha256_hex(b"absent-2");
    let v = expect_v2_error(
        repo.v2post("/objects/download", &json!({"hashes": [sha256_hex(b"present"), m1, m2, m1]})).send(),
        404,
        "object_not_found",
    );
    assert_eq!(v["missing"], json!([m1, m2]));
    expect_v2_error(repo.v2post("/objects/download", &json!({"hashes": ["nothex"]})).send(), 400, "invalid_request");
    expect_v2_error(repo.v2post("/objects/download", &json!({})).send(), 400, "invalid_request");
}

// ------------------------------------------------------------------ commits/missing and commits/fetch

#[test]
fn commits_missing() {
    let repo = new_repo();
    let cs = chain(&repo, "main", None, 2);
    let v = repo.v2post("/commits/missing", &json!({"ids": [cs[1].id, "unknown-id", cs[0].id, "unknown-id", "another"]})).send().ok();
    assert_shape(&v, &obj(vec![("missing", arr(T::Str))]));
    assert_eq!(v["missing"], json!(["unknown-id", "another"]));
    expect_v2_error(repo.v2post("/commits/missing", &json!({"ids": ["../x"]})).send(), 400, "invalid_request");
    expect_v2_error(repo.v2post("/commits/missing", &json!({})).send(), 400, "invalid_request");
}

#[test]
fn commits_fetch_returns_ancestors_first_with_all_fields() {
    let repo = new_repo();
    let cs = chain(&repo, "main", None, 4);
    let v = fetch(&repo, &[&cs[3].id], &[], None);
    assert_shape(&v, &obj(vec![("commits", arr(commit_v2_shape())), ("truncated", T::Bool)]));
    assert_eq!(v["truncated"], json!(false));
    assert_eq!(ids_of_commits(&v), cs.iter().map(|c| c.id.clone()).collect::<Vec<_>>());
    // the first commit is a root, every field of DESIGN 2.3 is present
    let c0 = &v["commits"][0];
    assert!(c0["parent"].is_null() && c0["mergeParent"].is_null());
    assert_eq!(c0["message"], cs[0].json["message"]);
    assert_eq!(c0["timestamp"], cs[0].json["timestamp"]);
    assert_eq!(c0["branch"], json!("main"));
    assert_eq!(c0["files"], cs[0].json["files"]);
    assert!(c0["authorUid"].is_null());
    assert_eq!(v["commits"][1]["parent"], json!(cs[0].id));
}

fn ids_of_commits(v: &Value) -> Vec<String> {
    v["commits"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap().to_string()).collect()
}

#[test]
fn commits_fetch_respects_haves_and_ignores_unknown_ones() {
    let repo = new_repo();
    let cs = chain(&repo, "main", None, 4);
    let v = fetch(&repo, &[&cs[3].id], &[&cs[1].id], None);
    assert_eq!(ids_of_commits(&v), vec![cs[2].id.clone(), cs[3].id.clone()]);
    // unknown haves are fine (commits the client has and the server lacks)
    let v = fetch(&repo, &[&cs[3].id], &[&cs[2].id, "client-only-commit"], None);
    assert_eq!(ids_of_commits(&v), vec![cs[3].id.clone()]);
    // everything already had
    let v = fetch(&repo, &[&cs[3].id], &[&cs[3].id], None);
    assert_eq!(ids_of_commits(&v), Vec::<String>::new());
    assert_eq!(v["truncated"], json!(false));
}

#[test]
fn commits_fetch_follows_merge_parents_and_orders_topologically() {
    let repo = new_repo();
    let base = chain(&repo, "main", None, 1);
    // side branch: two commits on top of base
    let s1 = make_commit(Some(&base[0].id), None, "s1", "side", &[("s.txt", b"s1")]);
    let s2 = make_commit(Some(&s1.id), None, "s2", "side", &[("s.txt", b"s2")]);
    v2_push_ok(&repo, "side", None, &[&s1, &s2]);
    // main: one commit, then a merge of side
    let m1 = make_commit(Some(&base[0].id), None, "m1", "main", &[("m.txt", b"m1")]);
    let merge = make_commit(Some(&m1.id), Some(&s2.id), "merge", "main", &[("m.txt", b"m1"), ("s.txt", b"s2")]);
    v2_push_ok(&repo, "main", Some(&base[0].id), &[&m1, &merge]);

    let v = fetch(&repo, &[&merge.id], &[], None);
    let order = ids_of_commits(&v);
    assert_eq!(order.len(), 5, "base, s1, s2, m1, merge: {order:?}");
    let pos = |id: &str| order.iter().position(|x| x == id).unwrap();
    for c in v["commits"].as_array().unwrap() {
        let me = pos(c["id"].as_str().unwrap());
        for p in ["parent", "mergeParent"] {
            if let Some(pid) = c[p].as_str() {
                assert!(pos(pid) < me, "ancestors come first: {pid} before {}", c["id"]);
            }
        }
    }
    let mc = v["commits"].as_array().unwrap().iter().find(|c| c["id"] == json!(merge.id)).unwrap();
    assert_eq!(mc["mergeParent"], json!(s2.id));
    // excluding what the client has on `side`
    let v = fetch(&repo, &[&merge.id], &[&s2.id], None);
    assert_eq!(BTreeSet::from_iter(ids_of_commits(&v)), BTreeSet::from([m1.id.clone(), merge.id.clone()]));
}

#[test]
fn commits_fetch_limit_truncates_and_pages_closed_under_ancestry() {
    let repo = new_repo();
    let cs = chain(&repo, "main", None, 7);
    let tip = cs[6].id.clone();
    let mut haves: Vec<String> = vec![];
    let mut collected: Vec<String> = vec![];
    let mut rounds = 0;
    loop {
        rounds += 1;
        let h: Vec<&str> = haves.iter().map(String::as_str).collect();
        let v = fetch(&repo, &[&tip], &h, Some(3));
        let page = ids_of_commits(&v);
        assert!(page.len() <= 3, "limit honoured: {page:?}");
        // every parent is either in an earlier page or earlier in this page
        for c in v["commits"].as_array().unwrap() {
            if let Some(p) = c["parent"].as_str() {
                assert!(collected.iter().chain(page.iter()).any(|x| x == p), "closed under ancestry");
            }
        }
        collected.extend(page.clone());
        haves.extend(page);
        if !v["truncated"].as_bool().unwrap() {
            break;
        }
        assert_eq!(v["commits"].as_array().unwrap().len(), 3, "a truncated page is full");
        assert!(rounds < 10);
    }
    assert_eq!(rounds, 3);
    assert_eq!(collected, cs.iter().map(|c| c.id.clone()).collect::<Vec<_>>());
    // a limit at least as large as the result is not truncated
    let v = fetch(&repo, &[&tip], &[], Some(7));
    assert_eq!(v["truncated"], json!(false));
    let v = fetch(&repo, &[&tip], &[], Some(6));
    assert_eq!(v["truncated"], json!(true));
}

#[test]
fn commits_fetch_errors() {
    let repo = new_repo();
    let cs = chain(&repo, "main", None, 1);
    let unknown = "a".repeat(64);
    let v = expect_v2_error(repo.v2post("/commits/fetch", &json!({"wants": [cs[0].id, unknown]})).send(), 404, "commit_not_found");
    assert_eq!(v["missing"], json!([unknown]));
    expect_v2_error(repo.v2post("/commits/fetch", &json!({"wants": []})).send(), 400, "invalid_request");
    expect_v2_error(repo.v2post("/commits/fetch", &json!({})).send(), 400, "invalid_request");
    expect_v2_error(repo.v2post("/commits/fetch", &json!({"wants": ["../x"]})).send(), 400, "invalid_request");
    expect_v2_error(repo.v2post("/commits/fetch", &json!({"wants": [cs[0].id], "haves": ["bad id"]})).send(), 400, "invalid_request");
    expect_v2_error(repo.v2post("/commits/fetch", &json!({"wants": [cs[0].id], "limit": 0})).send(), 400, "invalid_request");
    expect_v2_error(repo.v2post("/commits/fetch", &json!({"wants": [cs[0].id], "limit": -1})).send(), 400, "invalid_request");
    let r = repo.v2post("/commits/fetch", &json!({"wants": [cs[0].id]})).send().expect(200);
    assert!(r.header("content-type").unwrap_or("").starts_with("application/json"));
}

#[test]
fn commits_fetch_serves_commits_pushed_through_v1_including_uuid_ids() {
    let repo = new_repo();
    let c1 = push1(&repo, "main", None, "v1 commit", &[("a.txt", b"a")]);
    // UUID-style ids (dashed, or 32-hex as used for server merges) are valid commit ids
    let uuid_commit = make_commit(Some(&c1.id), None, "uuid", "main", &[("a.txt", b"b")]);
    let mut json_commit = uuid_commit.json.clone();
    let uuid_id = "123e4567-e89b-12d3-a456-426614174000";
    json_commit["id"] = json!(uuid_id);
    let blobs: serde_json::Map<String, Value> = uuid_commit.blobs.iter().map(|(k, v)| (k.clone(), json!(b64(v)))).collect();
    req("POST", &repo.api("/push"))
        .auth(&repo.auth())
        .json(&json!({"branch": "main", "baseCommitId": c1.id, "newCommit": json_commit, "blobs": blobs}))
        .send()
        .expect(200);
    let v = fetch(&repo, &[uuid_id], &[], None);
    assert_eq!(ids_of_commits(&v), vec![c1.id.clone(), uuid_id.to_string()]);
    assert_shape(&v, &obj(vec![("commits", arr(commit_v2_shape())), ("truncated", T::Bool)]));
    assert_eq!(v["commits"][0]["authorUid"], Value::Null);
}

// ------------------------------------------------------------------ push

#[test]
fn push_creates_a_branch_and_fast_forwards_it() {
    let repo = new_repo();
    let c1 = make_commit(None, None, "c1", "main", &[("a.txt", b"1")]);
    upload_blobs(&repo, &c1.blobs);
    let v = v2_push_resp(&repo, "main", None, &c1.id, &[&c1]).ok();
    assert_shape(&v, &obj(vec![("branch", T::Str), ("oldHead", T::OptStr), ("newHead", T::Str)]));
    assert_eq!(v, json!({"branch": "main", "oldHead": null, "newHead": c1.id}));

    let c2 = make_commit(Some(&c1.id), None, "c2", "main", &[("a.txt", b"2")]);
    upload_blobs(&repo, &c2.blobs);
    let v = v2_push_resp(&repo, "main", Some(&c1.id), &c2.id, &[&c2]).ok();
    assert_eq!(v, json!({"branch": "main", "oldHead": c1.id, "newHead": c2.id}));
    assert_eq!(repo.v2get("/refs").send().ok()["branches"]["main"], json!(c2.id));
    // visible through v1 as well, with the same snapshot
    let got = repo.get(&format!("/commits/{}", c2.id)).send().ok();
    assert_eq!(got["files"], c2.json["files"]);
    assert_eq!(got["parent"], json!(c1.id));
    assert_eq!(got["message"], json!("c2"));
    assert_eq!(got["timestamp"], c2.json["timestamp"]);
}

#[test]
fn push_to_a_new_nested_branch_and_blank_expected_head_means_none() {
    let repo = new_repo();
    let cs = chain(&repo, "main", None, 1);
    let v = v2_push_resp(&repo, "nb/deep/x", None, &cs[0].id, &[]).ok();
    assert_eq!(v, json!({"branch": "nb/deep/x", "oldHead": null, "newHead": cs[0].id}));
    let v = repo.v2post("/push", &json!({"branch": "nb/y", "expectedHead": "", "newHead": cs[0].id, "commits": []})).send().ok();
    assert_eq!(v["oldHead"], Value::Null);
    let v = repo.v2post("/push", &json!({"branch": "nb/z", "newHead": cs[0].id, "commits": []})).send().ok();
    assert_eq!(v["oldHead"], Value::Null);
}

#[test]
fn push_is_idempotent_and_newhead_equal_expected_is_a_noop() {
    let repo = new_repo();
    let cs = chain(&repo, "main", None, 2);
    let v = v2_push_resp(&repo, "main", Some(&cs[1].id), &cs[1].id, &[]).ok();
    assert_eq!(v, json!({"branch": "main", "oldHead": cs[1].id, "newHead": cs[1].id}));
    // re-sending commits the server already has is fine
    let v = v2_push_resp(&repo, "main", Some(&cs[1].id), &cs[1].id, &[&cs[0], &cs[1]]).ok();
    assert_eq!(v["newHead"], json!(cs[1].id));
    // pushing an existing commit to a new branch needs no commit list
    v2_push_resp(&repo, "copy", None, &cs[0].id, &[]).expect(200);
    assert_eq!(repo.v2get("/refs").send().ok()["branches"]["copy"], json!(cs[0].id));
}

#[test]
fn push_commit_branch_null_is_stored_with_the_pushed_branch() {
    let repo = new_repo();
    let mut c = make_commit(None, None, "no branch", "ignored", &[("a.txt", b"1")]);
    c.json["branch"] = Value::Null;
    upload_blobs(&repo, &c.blobs);
    v2_push_resp(&repo, "pushed-as", None, &c.id, &[&c]).expect(200);
    let got = repo.get(&format!("/commits/{}", c.id)).send().ok();
    assert_eq!(got["branch"], json!("pushed-as"));
    let v = fetch(&repo, &[&c.id], &[], None);
    assert_eq!(v["commits"][0]["branch"], json!("pushed-as"));
}

#[test]
fn push_with_a_stale_expected_head_is_409_with_current_head() {
    let repo = new_repo();
    let cs = chain(&repo, "main", None, 2);
    let c3 = make_commit(Some(&cs[0].id), None, "diverge", "main", &[("a.txt", b"x")]);
    upload_blobs(&repo, &c3.blobs);
    let v = expect_v2_error(v2_push_resp(&repo, "main", Some(&cs[0].id), &c3.id, &[&c3]), 409, "non_fast_forward");
    assert_eq!(v["currentHead"], json!(cs[1].id));
    // creating an existing branch (expected null) is also a conflict
    let v = expect_v2_error(v2_push_resp(&repo, "main", None, &c3.id, &[&c3]), 409, "non_fast_forward");
    assert_eq!(v["currentHead"], json!(cs[1].id));
    // expecting a head on a branch that does not exist: currentHead is null
    let v = expect_v2_error(v2_push_resp(&repo, "ghost", Some(&cs[0].id), &cs[1].id, &[]), 409, "non_fast_forward");
    assert!(v["currentHead"].is_null());
    // the stale push stored nothing
    assert_eq!(repo.v2get("/refs").send().ok()["branches"], json!({"main": cs[1].id}));
    let miss = repo.v2post("/commits/missing", &json!({"ids": [c3.id]})).send().ok();
    assert_eq!(miss["missing"], json!([c3.id]));
}

#[test]
fn push_whose_new_head_does_not_descend_from_expected_is_409() {
    let repo = new_repo();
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
}

#[test]
fn push_422_missing_objects_lists_blobs_sorted() {
    let repo = new_repo();
    let c = make_commit(None, None, "c", "main", &[("a.txt", b"not uploaded a"), ("b.txt", b"not uploaded b")]);
    let v = expect_v2_error(v2_push_resp(&repo, "main", None, &c.id, &[&c]), 422, "missing_objects");
    let mut want: Vec<String> = c.blobs.keys().cloned().collect();
    want.sort();
    assert_eq!(v["missing"], json!(want));
    // upload one of them: only the other is reported
    let first = c.blobs.values().next().unwrap().clone();
    upload(&repo, pack_zst(&[&first])).expect(200);
    let v = expect_v2_error(v2_push_resp(&repo, "main", None, &c.id, &[&c]), 422, "missing_objects");
    assert_eq!(v["missing"].as_array().unwrap().len(), 1);
    // nothing moved
    assert_eq!(repo.v2get("/refs").send().ok()["branches"], json!({}));
}

#[test]
fn push_422_missing_parents() {
    let repo = new_repo();
    let orphan_parent = "c".repeat(64);
    let c = make_commit(Some(&orphan_parent), None, "orphan", "main", &[("a.txt", b"1")]);
    upload_blobs(&repo, &c.blobs);
    let v = expect_v2_error(v2_push_resp(&repo, "main", None, &c.id, &[&c]), 422, "missing_parents");
    assert_eq!(v["missing"], json!([orphan_parent]));
    // a parent that comes LATER in the batch is not good enough
    let a = make_commit(None, None, "a", "main", &[("a.txt", b"a")]);
    let b = make_commit(Some(&a.id), None, "b", "main", &[("a.txt", b"b")]);
    upload_blobs(&repo, &a.blobs);
    upload_blobs(&repo, &b.blobs);
    let v = expect_v2_error(v2_push_resp(&repo, "main", None, &b.id, &[&b, &a]), 422, "missing_parents");
    assert_eq!(v["missing"], json!([a.id]));
    // in the right order it works
    v2_push_resp(&repo, "main", None, &b.id, &[&a, &b]).expect(200);
}

#[test]
fn push_422_invalid_path_names_commit_and_path() {
    let repo = new_repo();
    let head = chain(&repo, "main", None, 1);
    for bad in ["../x", "/abs", ".fullrepo/HEAD", "a/.git/x", "a\\b", "a//b", "C:/x", ""] {
        let c = make_commit(Some(&head[0].id), None, "bad", "main", &[(bad, b"payload")]);
        upload_blobs(&repo, &c.blobs);
        let v = expect_v2_error(v2_push_resp(&repo, "main", Some(&head[0].id), &c.id, &[&c]), 422, "invalid_path");
        assert_eq!(v["commit"], json!(c.id), "{bad:?}");
        assert_eq!(v["path"], json!(bad), "{bad:?}");
    }
    assert_eq!(repo.v2get("/refs").send().ok()["branches"]["main"], json!(head[0].id));
}

#[test]
fn push_422_invalid_commit_cases() {
    let repo = new_repo();
    let base = make_commit(None, None, "base", "main", &[("a.txt", b"1")]);
    upload_blobs(&repo, &base.blobs);

    // duplicate id within the batch
    let v = expect_v2_error(v2_push_resp(&repo, "main", None, &base.id, &[&base, &base]), 422, "invalid_commit");
    assert_eq!(v["commit"], json!(base.id));
    // message too long / NUL
    let mut long = base.clone();
    long.json["message"] = json!("x".repeat(2001));
    expect_v2_error(v2_push_resp(&repo, "main", None, &base.id, &[&long]), 422, "invalid_commit");
    let mut nul = base.clone();
    nul.json["message"] = json!("a\u{0}b");
    expect_v2_error(v2_push_resp(&repo, "main", None, &base.id, &[&nul]), 422, "invalid_commit");
    // boundary: exactly 2000 characters is accepted
    let mut max = base.clone();
    max.json["message"] = json!("y".repeat(2000));
    // id/format problems
    let mut bad_id = base.clone();
    bad_id.json["id"] = json!("bad id!");
    let v = expect_v2_error(
        repo.v2post("/push", &json!({"branch": "main", "expectedHead": null, "newHead": base.id, "commits": [bad_id.json]})).send(),
        422,
        "invalid_commit",
    );
    assert!(v["message"].is_string());
    let mut bad_parent = base.clone();
    bad_parent.json["parent"] = json!("no/slash");
    expect_v2_error(v2_push_resp(&repo, "main", None, &base.id, &[&bad_parent]), 422, "invalid_commit");
    let mut long_ts = base.clone();
    long_ts.json["timestamp"] = json!("t".repeat(65));
    expect_v2_error(v2_push_resp(&repo, "main", None, &base.id, &[&long_ts]), 422, "invalid_commit");
    let mut empty_branch = base.clone();
    empty_branch.json["branch"] = json!("");
    expect_v2_error(v2_push_resp(&repo, "main", None, &base.id, &[&empty_branch]), 422, "invalid_commit");
    // blob id blank in files
    let mut blank_blob = base.clone();
    blank_blob.json["files"] = json!({"a.txt": ""});
    expect_v2_error(v2_push_resp(&repo, "main", None, &base.id, &[&blank_blob]), 422, "invalid_commit");
    // the max-length message goes through
    v2_push_resp(&repo, "main", None, &base.id, &[&max]).expect(200);
}

#[test]
fn push_400_cases() {
    let repo = new_repo();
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
}

#[test]
fn push_default_branch_is_protected_in_release_mode() {
    let repo = new_repo();
    let c = chain(&repo, "main", None, 1);
    repo.put("/settings", &json!({"releaseEnabled": true})).send().expect(200);
    let n = make_commit(Some(&c[0].id), None, "n", "main", &[("a.txt", b"n")]);
    upload_blobs(&repo, &n.blobs);
    let v = expect_v2_error(v2_push_resp(&repo, "main", Some(&c[0].id), &n.id, &[&n]), 403, "permission_denied");
    assert!(v["message"].as_str().unwrap().contains("protected"));
    v2_push_resp(&repo, "dev", None, &c[0].id, &[]).expect(200);
}

#[test]
fn concurrent_pushes_to_one_branch_serialise_exactly_one_wins() {
    let repo = new_repo();
    let base = chain(&repo, "main", None, 1);
    let n = 6;
    let candidates: Vec<Cm> = (0..n)
        .map(|i| make_commit(Some(&base[0].id), None, &format!("racer {i}"), "main", &[("f.txt", format!("racer {i}").as_bytes())]))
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
    let wins: Vec<usize> = results.iter().enumerate().filter(|(_, r)| r.status == 200).map(|(i, _)| i).collect();
    assert_eq!(wins.len(), 1, "exactly one push wins: {:?}", results.iter().map(|r| r.status).collect::<Vec<_>>());
    for (i, r) in results.iter().enumerate() {
        if i != wins[0] {
            assert_eq!(r.status, 409, "{}", r.text());
            assert_eq!(r.json()["error"], json!("non_fast_forward"));
        }
    }
    assert_eq!(repo.v2get("/refs").send().ok()["branches"]["main"], json!(candidates[wins[0]].id));
}

#[test]
fn concurrent_creation_of_the_same_new_branch_has_one_winner() {
    let repo = new_repo();
    let n = 5;
    let candidates: Vec<Cm> =
        (0..n).map(|i| make_commit(None, None, &format!("first {i}"), "race", &[("f.txt", format!("r{i}").as_bytes())])).collect();
    for c in &candidates {
        upload_blobs(&repo, &c.blobs);
    }
    let statuses: Vec<u16> = std::thread::scope(|s| {
        let hs: Vec<_> = candidates
            .iter()
            .map(|c| {
                let repo = &repo;
                s.spawn(move || v2_push_resp(repo, "race", None, &c.id, &[c]).status)
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(statuses.iter().filter(|s| **s == 200).count(), 1, "{statuses:?}");
    assert_eq!(statuses.iter().filter(|s| **s == 409).count(), n - 1, "{statuses:?}");
}

// ------------------------------------------------------------------ v1 <-> v2 interoperability

#[test]
fn v1_pushed_data_is_fetchable_through_v2_and_vice_versa() {
    let repo = new_repo();
    let c1 = push1(&repo, "main", None, "via v1", &[("a.txt", b"from v1")]);
    // v2 sees the ref, the commit and the blob
    assert_eq!(repo.v2get("/refs").send().ok()["branches"]["main"], json!(c1.id));
    let v = fetch(&repo, &[&c1.id], &[], None);
    assert_eq!(v["commits"][0]["files"], c1.json["files"]);
    let r = repo.v2post("/objects/download", &json!({"hashes": [sha256_hex(b"from v1")]})).send().expect(200);
    assert_eq!(parse_pack(&zstd::decode_all(&r.body[..]).unwrap())[0].1, b"from v1");

    // a v2 push on top is accepted by v1 reads
    let c2 = make_commit(Some(&c1.id), None, "via v2", "main", &[("a.txt", b"from v2")]);
    upload_blobs(&repo, &c2.blobs);
    v2_push_resp(&repo, "main", Some(&c1.id), &c2.id, &[&c2]).expect(200);
    let hist = repo.get("/commits").send().ok();
    assert_eq!(hist["commits"][0]["id"], json!(c2.id));
    // and a v1 push continues from the v2 head
    push1(&repo, "main", Some(&c2.id), "v1 again", &[("a.txt", b"v1 again")]);
}

#[test]
fn full_v2_clone_roundtrip() {
    let repo = new_repo();
    let files: Vec<(&str, Vec<u8>)> = vec![("a.txt", b"alpha\n".to_vec()), ("d/b.bin", (0..=255u8).collect()), ("empty", vec![])];
    let refs: Vec<(&str, &[u8])> = files.iter().map(|(p, c)| (*p, c.as_slice())).collect();
    let c1 = make_commit(None, None, "root", "main", &refs);
    v2_push_ok(&repo, "main", None, &[&c1]);

    // clone: refs -> fetch commits -> collect blob ids -> download -> verify
    let refs = repo.v2get("/refs").send().ok();
    let tip = refs["branches"][refs["defaultBranch"].as_str().unwrap()].as_str().unwrap().to_string();
    let v = fetch(&repo, &[&tip], &[], None);
    let mut blob_ids: BTreeSet<String> = BTreeSet::new();
    for c in v["commits"].as_array().unwrap() {
        for h in c["files"].as_object().unwrap().values() {
            blob_ids.insert(h.as_str().unwrap().to_string());
        }
    }
    let r = repo.v2post("/objects/download", &json!({"hashes": blob_ids})).send().expect(200);
    let objs = parse_pack(&zstd::decode_all(&r.body[..]).unwrap());
    assert_eq!(objs.len(), 3);
    for (path, content) in &files {
        let want = sha256_hex(content);
        assert_eq!(v["commits"][0]["files"][*path], json!(want));
        assert!(objs.iter().any(|(id, data)| *id == want && data == content), "{path}");
    }
}
