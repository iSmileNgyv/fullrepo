//! Shared helpers for the black-box contract tests: HTTP client, unique users/repos, pack and
//! commit builders and a tiny structural JSON shape checker.
#![allow(dead_code)]

use base64::Engine;
use reqwest::blocking::{Client, RequestBuilder};
use reqwest::Method;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

// ------------------------------------------------------------------ environment

pub fn base_url() -> String {
    std::env::var("FULLREPO_BASE_URL").expect("FULLREPO_BASE_URL must be set (use run.sh)").trim_end_matches('/').to_string()
}

/// Optional directory the server stores blobs in (only used by a few storage assertions).
pub fn blob_dir() -> Option<std::path::PathBuf> {
    std::env::var("FULLREPO_BLOB_DIR").ok().map(Into::into)
}

fn client() -> &'static Client {
    static CLIENT: OnceLock<Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(120))
            .pool_max_idle_per_host(0)
            .build()
            .expect("http client")
    })
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Lowercase hex string, unique across threads and runs.
pub fn uniq() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut h = Sha256::new();
    h.update(nanos.to_le_bytes());
    h.update(std::process::id().to_le_bytes());
    h.update(n.to_le_bytes());
    hex::encode(&h.finalize()[..8])
}

/// A fake client address for `X-Forwarded-For` so per-IP rate limits never couple tests.
pub fn fake_ip() -> String {
    let u = uniq();
    let b = hex::decode(&u[..8]).unwrap();
    format!("{}.{}.{}.{}", 11 + b[0] % 200, b[1], b[2], 1 + b[3] % 250)
}

// ------------------------------------------------------------------ responses

pub struct Resp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("body is not JSON ({e}): status {} body {:?}", self.status, self.text()))
    }
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
    /// Assert the status, printing the body on mismatch.
    pub fn expect(self, status: u16) -> Resp {
        assert_eq!(self.status, status, "unexpected status; body: {}", self.text());
        self
    }
    pub fn ok(self) -> Value {
        self.expect(200).json()
    }
}

#[derive(Clone)]
pub enum Auth {
    None,
    Bearer(String),
    Basic(String, String),
}

pub struct Req {
    method: Method,
    path: String,
    auth: Auth,
    headers: Vec<(String, String)>,
    query: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    content_type: Option<String>,
}

pub fn req(method: &str, path: &str) -> Req {
    Req {
        method: Method::from_bytes(method.as_bytes()).unwrap(),
        path: path.to_string(),
        auth: Auth::None,
        headers: vec![],
        query: vec![],
        body: None,
        content_type: None,
    }
}

impl Req {
    pub fn auth(mut self, a: &Auth) -> Self {
        self.auth = a.clone();
        self
    }
    pub fn bearer(self, t: &str) -> Self {
        self.auth(&Auth::Bearer(t.to_string()))
    }
    pub fn basic(self, user: &str, pass: &str) -> Self {
        self.auth(&Auth::Basic(user.to_string(), pass.to_string()))
    }
    pub fn header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.to_string(), v.to_string()));
        self
    }
    pub fn query(mut self, k: &str, v: &str) -> Self {
        self.query.push((k.to_string(), v.to_string()));
        self
    }
    pub fn json(mut self, v: &Value) -> Self {
        self.body = Some(serde_json::to_vec(v).unwrap());
        self.content_type = Some("application/json".into());
        self
    }
    pub fn raw(mut self, bytes: Vec<u8>, content_type: &str) -> Self {
        self.body = Some(bytes);
        self.content_type = Some(content_type.to_string());
        self
    }
    /// Fresh fake client IP (for the rate-limited auth endpoints).
    pub fn fresh_ip(self) -> Self {
        let ip = fake_ip();
        self.header("X-Forwarded-For", &ip)
    }
    fn build(self) -> RequestBuilder {
        let url = format!("{}{}", base_url(), self.path);
        let mut b = client().request(self.method, url);
        match &self.auth {
            Auth::None => {}
            Auth::Bearer(t) => b = b.bearer_auth(t),
            Auth::Basic(u, p) => b = b.basic_auth(u, Some(p)),
        }
        for (k, v) in &self.headers {
            b = b.header(k, v);
        }
        if !self.query.is_empty() {
            b = b.query(&self.query);
        }
        if let Some(ct) = &self.content_type {
            b = b.header("Content-Type", ct);
        }
        if let Some(body) = self.body {
            b = b.body(body);
        }
        b
    }
    pub fn send(self) -> Resp {
        let b = self.build();
        let r = b.send().unwrap_or_else(|e| panic!("request failed: {e}"));
        let status = r.status().as_u16();
        let headers = r.headers().iter().map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string())).collect();
        let body = r.bytes().map(|b| b.to_vec()).unwrap_or_default();
        Resp { status, headers, body }
    }
}

// ------------------------------------------------------------------ users and repos

#[derive(Clone)]
pub struct User {
    pub email: String,
    pub password: String,
    pub uid: String,
    pub access: String,
    pub refresh: String,
}

impl User {
    pub fn jwt(&self) -> Auth {
        Auth::Bearer(self.access.clone())
    }
}

pub fn register_with(email: &str, password: &str, display: Option<&str>) -> Resp {
    let mut body = json!({"email": email, "password": password});
    if let Some(d) = display {
        body["displayName"] = json!(d);
    }
    req("POST", "/api/auth/register").fresh_ip().json(&body).send()
}

pub fn new_user() -> User {
    let email = format!("u-{}@contract.test", uniq());
    let password = "Secret-pass-1".to_string();
    let v = register_with(&email, &password, Some("Contract User")).ok();
    User {
        email,
        password,
        uid: v["userUid"].as_str().unwrap().to_string(),
        access: v["accessToken"].as_str().unwrap().to_string(),
        refresh: v["refreshToken"].as_str().unwrap().to_string(),
    }
}

pub fn login(email: &str, password: &str) -> Resp {
    req("POST", "/api/auth/login").fresh_ip().json(&json!({"email": email, "password": password})).send()
}

/// A PAT: the full raw token plus its database id.
#[derive(Clone)]
pub struct Pat {
    pub id: i64,
    pub raw: String,
}

pub fn new_pat(user: &User, name: &str) -> Pat {
    let v = req("POST", "/api/auth/tokens").auth(&user.jwt()).json(&json!({"tokenName": name})).send().ok();
    Pat { id: v["id"].as_i64().unwrap(), raw: v["rawToken"].as_str().unwrap().to_string() }
}

pub fn basic(user: &User, pat: &Pat) -> Auth {
    Auth::Basic(user.email.clone(), pat.raw.clone())
}

pub struct Repo {
    pub key: String,
    pub owner: User,
    /// Owner's PAT, used as HTTP Basic like the CLI does.
    pub pat: Pat,
}

impl Repo {
    pub fn auth(&self) -> Auth {
        basic(&self.owner, &self.pat)
    }
    pub fn api(&self, tail: &str) -> String {
        format!("/api/repositories/{}{}", self.key, tail)
    }
    pub fn v2(&self, tail: &str) -> String {
        format!("/api/v2/repositories/{}{}", self.key, tail)
    }
    pub fn get(&self, tail: &str) -> Req {
        req("GET", &self.api(tail)).auth(&self.owner.jwt())
    }
    pub fn post(&self, tail: &str, body: &Value) -> Req {
        req("POST", &self.api(tail)).auth(&self.owner.jwt()).json(body)
    }
    pub fn put(&self, tail: &str, body: &Value) -> Req {
        req("PUT", &self.api(tail)).auth(&self.owner.jwt()).json(body)
    }
    pub fn delete(&self, tail: &str) -> Req {
        req("DELETE", &self.api(tail)).auth(&self.owner.jwt())
    }
    pub fn v2post(&self, tail: &str, body: &Value) -> Req {
        req("POST", &self.v2(tail)).auth(&self.auth()).json(body)
    }
    pub fn v2get(&self, tail: &str) -> Req {
        req("GET", &self.v2(tail)).auth(&self.auth())
    }
}

pub fn create_repo_resp(user: &User, body: &Value) -> Resp {
    req("POST", "/api/repositories").auth(&user.jwt()).json(body).send()
}

pub fn new_repo_for(user: &User, extra: Value) -> Repo {
    let name = format!("r{}", uniq());
    let mut body = json!({"name": name, "versioningMode": "project"});
    if let Value::Object(m) = extra {
        for (k, v) in m {
            body[k] = v;
        }
    }
    let v = create_repo_resp(user, &body).expect(201).json();
    let key = v["key"].as_str().unwrap().to_string();
    let pat = new_pat(user, "cli");
    Repo { key, owner: user.clone(), pat }
}

pub fn new_repo() -> Repo {
    let u = new_user();
    new_repo_for(&u, json!({}))
}

pub fn new_repo_with(extra: Value) -> Repo {
    let u = new_user();
    new_repo_for(&u, extra)
}

/// Full permission body (every flag the same value).
pub fn perms(all: bool) -> Value {
    json!({
        "canRead": all, "canPull": all, "canPush": all, "canCreateBranch": all,
        "canDeleteBranch": all, "canMerge": all, "canCreateTag": all,
        "canDeleteTag": all, "canManageRepo": all, "canBypassTaskPolicy": all
    })
}

pub fn perms_with(base: bool, overrides: &[(&str, bool)]) -> Value {
    let mut p = perms(base);
    for (k, v) in overrides {
        p[*k] = json!(v);
    }
    p
}

/// Grant `grantee` the given permission flags on the repo (as the owner, via JWT).
pub fn grant(repo: &Repo, grantee: &User, flags: Value) {
    let mut body = flags;
    body["userEmail"] = json!(grantee.email);
    repo.put("/permissions", &body).send().expect(200);
}

// ------------------------------------------------------------------ hashing / base64

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub fn b64(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

pub fn unb64(s: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD.decode(s).expect("base64")
}

// ------------------------------------------------------------------ commits

/// `files` is path -> content; returns (path -> blob id) and (blob id -> content).
pub fn snapshot(files: &[(&str, &[u8])]) -> (BTreeMap<String, String>, BTreeMap<String, Vec<u8>>) {
    let mut map = BTreeMap::new();
    let mut blobs = BTreeMap::new();
    for (p, c) in files {
        let id = sha256_hex(c);
        map.insert(p.to_string(), id.clone());
        blobs.insert(id, c.to_vec());
    }
    (map, blobs)
}

static TS: AtomicU64 = AtomicU64::new(0);

/// Strictly increasing RFC 3339 UTC millisecond timestamp (2026-01-01 + counter ms).
pub fn next_ts() -> String {
    let n = TS.fetch_add(1, Ordering::SeqCst);
    let ms = 1_767_225_600_000u64 + n * 1000 + (std::process::id() as u64 % 900);
    let secs = ms / 1000;
    let days = secs / 86400;
    let rem = secs % 86400;
    // civil-from-days
    let z = days as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z", y, m, d, rem / 3600, (rem % 3600) / 60, rem % 60, ms % 1000)
}

/// DESIGN.md §2.3 canonical commit id: sha256 of compact JSON with the fixed key order.
pub fn commit_id(parent: Option<&str>, merge_parent: Option<&str>, message: &str, ts: &str, files: &BTreeMap<String, String>) -> String {
    let canon = format!(
        "{{\"parent\":{},\"mergeParent\":{},\"message\":{},\"timestamp\":{},\"files\":{}}}",
        serde_json::to_string(&parent).unwrap(),
        serde_json::to_string(&merge_parent).unwrap(),
        serde_json::to_string(message).unwrap(),
        serde_json::to_string(ts).unwrap(),
        serde_json::to_string(files).unwrap()
    );
    sha256_hex(canon.as_bytes())
}

/// A v2 commit JSON plus the blobs it needs.
#[derive(Clone)]
pub struct Cm {
    pub json: Value,
    pub id: String,
    pub blobs: BTreeMap<String, Vec<u8>>,
}

pub fn make_commit(parent: Option<&str>, merge_parent: Option<&str>, message: &str, branch: &str, files: &[(&str, &[u8])]) -> Cm {
    let (map, blobs) = snapshot(files);
    let ts = next_ts();
    let id = commit_id(parent, merge_parent, message, &ts, &map);
    let json = json!({
        "id": id, "parent": parent, "mergeParent": merge_parent, "message": message,
        "timestamp": ts, "authorUid": null, "branch": branch, "files": map
    });
    Cm { json, id, blobs }
}

// ------------------------------------------------------------------ v1 push

/// Push one commit through the v1 endpoint. Returns the raw response.
pub fn v1_push(repo: &Repo, branch: &str, base: Option<&str>, cm: &Cm) -> Resp {
    let blobs: serde_json::Map<String, Value> = cm.blobs.iter().map(|(k, v)| (k.clone(), json!(b64(v)))).collect();
    let mut commit = cm.json.clone();
    commit["branch"] = json!(branch);
    let body = json!({"branch": branch, "baseCommitId": base, "newCommit": commit, "blobs": blobs});
    req("POST", &repo.api("/push")).auth(&repo.auth()).json(&body).send()
}

/// v1 push that must succeed; returns the new head id.
pub fn push1(repo: &Repo, branch: &str, base: Option<&str>, message: &str, files: &[(&str, &[u8])]) -> Cm {
    let cm = make_commit(base, None, message, branch, files);
    v1_push(repo, branch, base, &cm).expect(200);
    cm
}

// ------------------------------------------------------------------ packs (DESIGN §6.1)

pub fn raw_pack(objects: &[(&[u8], Vec<u8>)]) -> Vec<u8> {
    // objects: (32-byte id, data)
    let mut v = Vec::new();
    v.extend_from_slice(b"CVP1");
    v.extend_from_slice(&(objects.len() as u32).to_be_bytes());
    for (id, data) in objects {
        v.extend_from_slice(id);
        v.extend_from_slice(&(data.len() as u64).to_be_bytes());
        v.extend_from_slice(data);
    }
    v
}

pub fn pack_of(contents: &[&[u8]]) -> Vec<u8> {
    let objs: Vec<(Vec<u8>, Vec<u8>)> = contents.iter().map(|c| (Sha256::digest(c).to_vec(), c.to_vec())).collect();
    let refs: Vec<(&[u8], Vec<u8>)> = objs.iter().map(|(i, d)| (i.as_slice(), d.clone())).collect();
    raw_pack(&refs)
}

pub fn zstd_compress(raw: &[u8]) -> Vec<u8> {
    zstd::encode_all(raw, 3).expect("zstd")
}

pub fn pack_zst(contents: &[&[u8]]) -> Vec<u8> {
    zstd_compress(&pack_of(contents))
}

/// Parse a decompressed pack into (hex id, data) pairs, verifying the framing.
pub fn parse_pack(raw: &[u8]) -> Vec<(String, Vec<u8>)> {
    assert_eq!(&raw[..4], b"CVP1", "pack magic");
    let count = u32::from_be_bytes(raw[4..8].try_into().unwrap()) as usize;
    let mut pos = 8;
    let mut out = vec![];
    for _ in 0..count {
        let id = hex::encode(&raw[pos..pos + 32]);
        pos += 32;
        let len = u64::from_be_bytes(raw[pos..pos + 8].try_into().unwrap()) as usize;
        pos += 8;
        let data = raw[pos..pos + len].to_vec();
        pos += len;
        assert_eq!(sha256_hex(&data), id, "pack object hash");
        out.push((id, data));
    }
    assert_eq!(pos, raw.len(), "trailing bytes in pack");
    out
}

pub fn upload(repo: &Repo, compressed: Vec<u8>) -> Resp {
    req("POST", &repo.v2("/objects/upload")).auth(&repo.auth()).raw(compressed, "application/x-fullrepo-pack").send()
}

/// Upload blobs of the given commits via v2 (all of them).
pub fn upload_blobs(repo: &Repo, blobs: &BTreeMap<String, Vec<u8>>) {
    let contents: Vec<&[u8]> = blobs.values().map(|v| v.as_slice()).collect();
    let v = upload(repo, pack_zst(&contents)).ok();
    assert_eq!(v["stored"].as_u64().unwrap() + v["alreadyPresent"].as_u64().unwrap(), blobs.len() as u64);
}

pub fn v2_push_resp(repo: &Repo, branch: &str, expected: Option<&str>, new_head: &str, commits: &[&Cm]) -> Resp {
    let cs: Vec<Value> = commits.iter().map(|c| c.json.clone()).collect();
    repo.v2post("/push", &json!({"branch": branch, "expectedHead": expected, "newHead": new_head, "commits": cs})).send()
}

/// Upload blobs + push a chain of commits via v2; asserts success.
pub fn v2_push_ok(repo: &Repo, branch: &str, expected: Option<&str>, commits: &[&Cm]) -> Value {
    for c in commits {
        upload_blobs(repo, &c.blobs);
    }
    let head = commits.last().unwrap().id.clone();
    v2_push_resp(repo, branch, expected, &head, commits).ok()
}

// ------------------------------------------------------------------ shape checking

/// A structural JSON type. Objects are checked for an EXACT key set.
pub enum T {
    Str,
    /// String or null.
    OptStr,
    Int,
    OptInt,
    Bool,
    Any,
    /// Object with exactly these keys.
    Obj(Vec<(&'static str, T)>),
    /// Object whose keys are arbitrary and whose values all have this type.
    MapOf(Box<T>),
    Arr(Box<T>),
    /// LocalDateTime: `2026-11-22T23:56:38.700313` (no zone).
    LocalDt,
    OptLocalDt,
    /// Instant: `2026-11-22T19:56:25.126145Z`.
    Instant,
    /// RFC 3339 UTC with millisecond precision and Z.
    TsMs,
    OptTsMs,
}

pub fn obj(fields: Vec<(&'static str, T)>) -> T {
    T::Obj(fields)
}
pub fn arr(t: T) -> T {
    T::Arr(Box::new(t))
}
pub fn map_of(t: T) -> T {
    T::MapOf(Box::new(t))
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

pub fn is_local_dt(s: &str) -> bool {
    // yyyy-MM-ddTHH:mm:ss[.fraction]
    let (main, frac) = match s.split_once('.') {
        Some((m, f)) => (m, Some(f)),
        None => (s, None),
    };
    if main.len() != 19 {
        return false;
    }
    let b = main.as_bytes();
    let ok = digits(&main[0..4])
        && b[4] == b'-'
        && digits(&main[5..7])
        && b[7] == b'-'
        && digits(&main[8..10])
        && b[10] == b'T'
        && digits(&main[11..13])
        && b[13] == b':'
        && digits(&main[14..16])
        && b[16] == b':'
        && digits(&main[17..19]);
    ok && frac.is_none_or(|f| digits(f) && f.len() <= 9)
}

pub fn is_instant(s: &str) -> bool {
    s.strip_suffix('Z').is_some_and(is_local_dt)
}

pub fn is_ts_ms(s: &str) -> bool {
    let Some(body) = s.strip_suffix('Z') else { return false };
    let Some((main, frac)) = body.split_once('.') else { return false };
    frac.len() == 3 && is_local_dt(&format!("{main}.{frac}"))
}

pub fn check(v: &Value, t: &T, path: &str) {
    match t {
        T::Any => {}
        T::Str => assert!(v.is_string(), "{path}: expected string, got {v}"),
        T::OptStr => assert!(v.is_string() || v.is_null(), "{path}: expected string|null, got {v}"),
        T::Int => assert!(v.is_i64() || v.is_u64(), "{path}: expected integer, got {v}"),
        T::OptInt => assert!(v.is_i64() || v.is_u64() || v.is_null(), "{path}: expected integer|null, got {v}"),
        T::Bool => assert!(v.is_boolean(), "{path}: expected bool, got {v}"),
        T::LocalDt => assert!(v.as_str().is_some_and(is_local_dt), "{path}: expected LocalDateTime string, got {v}"),
        T::OptLocalDt => assert!(v.is_null() || v.as_str().is_some_and(is_local_dt), "{path}: expected LocalDateTime|null, got {v}"),
        T::Instant => assert!(v.as_str().is_some_and(is_instant), "{path}: expected Instant string, got {v}"),
        T::TsMs => assert!(v.as_str().is_some_and(is_ts_ms), "{path}: expected ms timestamp, got {v}"),
        T::OptTsMs => assert!(v.is_null() || v.as_str().is_some_and(is_ts_ms), "{path}: expected ms timestamp|null, got {v}"),
        T::Arr(inner) => {
            let a = v.as_array().unwrap_or_else(|| panic!("{path}: expected array, got {v}"));
            for (i, x) in a.iter().enumerate() {
                check(x, inner, &format!("{path}[{i}]"));
            }
        }
        T::MapOf(inner) => {
            let m = v.as_object().unwrap_or_else(|| panic!("{path}: expected object, got {v}"));
            for (k, x) in m {
                check(x, inner, &format!("{path}.{k}"));
            }
        }
        T::Obj(fields) => {
            let m = v.as_object().unwrap_or_else(|| panic!("{path}: expected object, got {v}"));
            let mut want: Vec<&str> = fields.iter().map(|(k, _)| *k).collect();
            want.sort_unstable();
            let mut have: Vec<&str> = m.keys().map(|k| k.as_str()).collect();
            have.sort_unstable();
            assert_eq!(have, want, "{path}: key set differs (have vs want); value {v}");
            for (k, ft) in fields {
                check(&m[*k], ft, &format!("{path}.{k}"));
            }
        }
    }
}

pub fn assert_shape(v: &Value, t: &T) {
    check(v, t, "$");
}

// ------------------------------------------------------------------ canned shapes

/// v1 error body.
pub fn v1_error_shape() -> T {
    obj(vec![("success", T::Bool), ("errorCode", T::Str), ("message", T::Str), ("path", T::Str), ("timestamp", T::Instant)])
}

/// Assert a v1 error response: status, errorCode, exact key set.
pub fn expect_v1_error(r: Resp, status: u16, code: &str) -> Value {
    assert_eq!(r.status, status, "status; body {}", r.text());
    let v = r.json();
    assert_shape(&v, &v1_error_shape());
    assert_eq!(v["success"], json!(false));
    assert_eq!(v["errorCode"], json!(code), "errorCode; body {v}");
    v
}

/// Assert a v2 error response: status, error code, `error`+`message` present (plus extras).
pub fn expect_v2_error(r: Resp, status: u16, code: &str) -> Value {
    assert_eq!(r.status, status, "status; body {}", r.text());
    assert!(
        r.header("content-type").unwrap_or("").starts_with("application/json"),
        "v2 errors are JSON, got {:?}",
        r.header("content-type")
    );
    let v = r.json();
    assert_eq!(v["error"], json!(code), "error code; body {v}");
    assert!(v["message"].is_string(), "message missing: {v}");
    assert!(v.get("success").is_none() && v.get("errorCode").is_none(), "v2 error must not use the v1 shape: {v}");
    v
}

pub fn commit_v2_shape() -> T {
    obj(vec![
        ("id", T::Str),
        ("parent", T::OptStr),
        ("mergeParent", T::OptStr),
        ("message", T::OptStr),
        ("timestamp", T::OptStr),
        ("authorUid", T::OptStr),
        ("branch", T::OptStr),
        ("files", map_of(T::Str)),
    ])
}

pub fn perms_shape() -> T {
    obj(vec![
        ("canRead", T::Bool),
        ("canPull", T::Bool),
        ("canPush", T::Bool),
        ("canCreateBranch", T::Bool),
        ("canDeleteBranch", T::Bool),
        ("canMerge", T::Bool),
        ("canCreateTag", T::Bool),
        ("canDeleteTag", T::Bool),
        ("canManageRepo", T::Bool),
        ("canBypassTaskPolicy", T::Bool),
    ])
}

pub fn repo_info_shape() -> T {
    obj(vec![
        ("id", T::Int),
        ("key", T::Str),
        ("name", T::Str),
        ("description", T::OptStr),
        ("privateRepo", T::Bool),
        ("versioningMode", T::Str),
        ("defaultBranch", T::Str),
        ("releaseEnabled", T::Bool),
        ("ownerUid", T::Str),
        ("createdAt", T::LocalDt),
        ("updatedAt", T::OptLocalDt),
    ])
}

pub fn branch_shape() -> T {
    obj(vec![
        ("branchName", T::Str),
        ("headCommitId", T::OptStr),
        ("default", T::Bool),
        ("current", T::Bool),
        ("updatedAt", T::OptLocalDt),
        ("commitsAhead", T::OptInt),
        ("commitsBehind", T::OptInt),
    ])
}

pub fn branch_op_shape() -> T {
    obj(vec![("success", T::Bool), ("message", T::Str), ("branch", branch_shape()), ("details", T::OptStr)])
}

pub fn diff_shape() -> T {
    obj(vec![
        ("baseCommitId", T::OptStr),
        ("headCommitId", T::Str),
        ("baseCommitMessage", T::OptStr),
        ("headCommitMessage", T::OptStr),
        ("files", arr(file_diff_shape())),
        (
            "stats",
            obj(vec![
                ("filesChanged", T::Int),
                ("filesAdded", T::Int),
                ("filesModified", T::Int),
                ("filesDeleted", T::Int),
                ("totalLinesAdded", T::Int),
                ("totalLinesDeleted", T::Int),
                ("totalChanges", T::Int),
            ]),
        ),
        ("identical", T::Bool),
    ])
}

pub fn file_diff_shape() -> T {
    obj(vec![
        ("oldPath", T::OptStr),
        ("newPath", T::OptStr),
        ("changeType", T::Str),
        ("oldBlobHash", T::OptStr),
        ("newBlobHash", T::OptStr),
        ("linesAdded", T::OptInt),
        ("linesDeleted", T::OptInt),
        ("totalChanges", T::OptInt),
        ("patch", T::OptStr),
        ("binary", T::Bool),
    ])
}

// ------------------------------------------------------------------ JWT forging (negative tests only)

fn b64url(data: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

/// HS256 token signed with an arbitrary key. Used only to build tokens a server must reject
/// (expired, wrong key, `alg: none`) or whose claims we want to inspect.
pub fn forge_jwt(key: &[u8], header: &Value, claims: &Value) -> String {
    use hmac::{Hmac, Mac};
    let signing_input = format!("{}.{}", b64url(header.to_string().as_bytes()), b64url(claims.to_string().as_bytes()));
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(signing_input.as_bytes());
    format!("{}.{}", signing_input, b64url(&mac.finalize().into_bytes()))
}

pub fn jwt_claims(token: &str) -> Value {
    let part = token.split('.').nth(1).expect("jwt payload");
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(part).expect("jwt base64url");
    serde_json::from_slice(&bytes).expect("jwt json")
}

pub fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}

// ------------------------------------------------------------------ misc

/// UUID-looking string (8-4-4-4-12 hex).
pub fn is_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5 && [8, 4, 4, 4, 12].iter().zip(&parts).all(|(n, p)| p.len() == *n && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Seed a repo with a linear history on `main` through v1 pushes; returns the commits oldest first.
pub fn seed_linear(repo: &Repo, n: usize) -> Vec<Cm> {
    let mut out: Vec<Cm> = vec![];
    for i in 0..n {
        let parent = out.last().map(|c| c.id.clone());
        let content = format!("content {i}\n");
        let extra = format!("file {i}\n");
        let name = format!("f{i}.txt");
        let files: Vec<(&str, &[u8])> = vec![("main.txt", content.as_bytes()), (&name, extra.as_bytes())];
        let cm = push1(repo, "main", parent.as_deref(), &format!("commit {i}"), &files);
        out.push(cm);
    }
    out
}

/// A user holding `flags` on `repo`.
pub fn granted_user(repo: &Repo, flags: Value) -> User {
    let u = new_user();
    grant(repo, &u, flags);
    u
}

pub fn assert_unauthorized(r: Resp) {
    expect_v1_error(r, 401, "UNAUTHORIZED");
}

// ------------------------------------------------------------------ streaming upload (admission-cap tests)

/// A request body that delivers `first`, signals `started`, blocks until `gate` fires (or its
/// sender is dropped), then delivers `rest`.
pub struct GatedBody {
    pub first: Option<Vec<u8>>,
    pub rest: Option<Vec<u8>>,
    pub gate: std::sync::mpsc::Receiver<()>,
    pub started: std::sync::mpsc::Sender<()>,
}

impl std::io::Read for GatedBody {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let next = if let Some(f) = self.first.take() {
            let _ = self.started.send(());
            f
        } else if let Some(r) = self.rest.take() {
            let _ = self.gate.recv();
            r
        } else {
            return Ok(0);
        };
        assert!(next.len() <= buf.len());
        buf[..next.len()].copy_from_slice(&next);
        Ok(next.len())
    }
}

/// POST a pack whose body is produced by `body` (chunked transfer encoding).
pub fn upload_streaming(repo: &Repo, body: GatedBody) -> Resp {
    let url = format!("{}{}", base_url(), repo.v2("/objects/upload"));
    let mut b = client().post(url).header("Content-Type", "application/x-fullrepo-pack");
    if let Auth::Basic(u, p) = repo.auth() {
        b = b.basic_auth(u, Some(p));
    }
    let r = b.body(reqwest::blocking::Body::new(body)).send().expect("streaming upload");
    let status = r.status().as_u16();
    let headers = r.headers().iter().map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string())).collect();
    let body = r.bytes().map(|b| b.to_vec()).unwrap_or_default();
    Resp { status, headers, body }
}
