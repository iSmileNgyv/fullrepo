//! Test doubles: an in-memory `LocalObjects` and an in-process fake v2 server (tiny_http).
#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use fullrepo_remote::flows::{topo_sort, LocalObjects};
use fullrepo_remote::pack::{decode_pack, encode_pack, CONTENT_TYPE};
use fullrepo_remote::{
    BasicAuth, ClientConfig, CommitId, LocalError, ObjectId, RemoteClient, RemoteCommit,
};

// ------------------------------------------------------------------------------------
// Commit helpers
// ------------------------------------------------------------------------------------

pub fn blob(s: &str) -> (ObjectId, Vec<u8>) {
    (ObjectId::hash_bytes(s.as_bytes()), s.as_bytes().to_vec())
}

/// Build a v2 commit whose id is its canonical hash.
pub fn commit(
    parent: Option<&RemoteCommit>,
    merge: Option<&RemoteCommit>,
    msg: &str,
    ts_ms: u64,
    files: &[(&str, &str)],
) -> RemoteCommit {
    let mut c = RemoteCommit {
        id: String::new(),
        parent: parent.map(|p| p.id.clone()),
        merge_parent: merge.map(|p| p.id.clone()),
        message: msg.into(),
        timestamp: format!(
            "2026-11-22T10:{:02}:{:02}.{:03}Z",
            ts_ms / 60000 % 60,
            ts_ms / 1000 % 60,
            ts_ms % 1000
        ),
        author_uid: Some("u1".into()),
        branch: Some("main".into()),
        files: files
            .iter()
            .map(|(p, content)| (p.to_string(), ObjectId::hash_bytes(content.as_bytes())))
            .collect(),
    };
    c.id = c.canonical_id();
    c
}

/// The commit's id as a `CommitId`.
pub fn cid(c: &RemoteCommit) -> CommitId {
    CommitId::new(c.id.clone()).unwrap()
}

pub fn blobs_of(files: &[(&str, &str)]) -> Vec<(ObjectId, Vec<u8>)> {
    files.iter().map(|(_, c)| blob(c)).collect()
}

// ------------------------------------------------------------------------------------
// Fake local repository
// ------------------------------------------------------------------------------------

#[derive(Default, Debug)]
pub struct LocalState {
    pub blobs: HashMap<ObjectId, Vec<u8>>,
    pub commits: HashMap<String, RemoteCommit>,
    pub branches: BTreeMap<String, CommitId>,
    pub tracking: BTreeMap<String, CommitId>,
    pub commit_store_order: Vec<String>,
}

#[derive(Default, Debug)]
pub struct FakeLocal {
    pub state: Mutex<LocalState>,
}

impl FakeLocal {
    pub fn add_blob(&self, data: &[u8]) {
        self.state
            .lock()
            .unwrap()
            .blobs
            .insert(ObjectId::hash_bytes(data), data.to_vec());
    }
    pub fn add_commit(&self, c: &RemoteCommit, files: &[(&str, &str)]) {
        let mut s = self.state.lock().unwrap();
        for (_, content) in files {
            s.blobs.insert(
                ObjectId::hash_bytes(content.as_bytes()),
                content.as_bytes().to_vec(),
            );
        }
        s.commits.insert(c.id.clone(), c.clone());
    }
    pub fn set_branch(&self, b: &str, id: &CommitId) {
        self.state
            .lock()
            .unwrap()
            .branches
            .insert(b.into(), id.clone());
    }
    pub fn set_tracking(&self, b: &str, id: &CommitId) {
        self.state
            .lock()
            .unwrap()
            .tracking
            .insert(b.into(), id.clone());
    }
    pub fn tracking(&self, b: &str) -> Option<CommitId> {
        self.state.lock().unwrap().tracking.get(b).cloned()
    }
    pub fn n_commits(&self) -> usize {
        self.state.lock().unwrap().commits.len()
    }
    pub fn n_blobs(&self) -> usize {
        self.state.lock().unwrap().blobs.len()
    }
}

impl LocalObjects for FakeLocal {
    fn has_blob(&self, id: &ObjectId) -> Result<bool, LocalError> {
        Ok(self.state.lock().unwrap().blobs.contains_key(id))
    }
    fn store_blob_verified(
        &self,
        id: &ObjectId,
        len: u64,
        data: &mut dyn Read,
    ) -> Result<(), LocalError> {
        let mut v = Vec::new();
        data.read_to_end(&mut v)?;
        if v.len() as u64 != len || ObjectId::hash_bytes(&v) != *id {
            return Err("blob does not match its id".into());
        }
        self.state.lock().unwrap().blobs.insert(*id, v);
        Ok(())
    }
    fn read_blob(&self, id: &ObjectId) -> Result<(u64, Box<dyn Read + '_>), LocalError> {
        let v = self
            .state
            .lock()
            .unwrap()
            .blobs
            .get(id)
            .cloned()
            .ok_or("no such blob")?;
        Ok((v.len() as u64, Box::new(std::io::Cursor::new(v))))
    }
    fn has_commit(&self, id: &CommitId) -> Result<bool, LocalError> {
        Ok(self.state.lock().unwrap().commits.contains_key(id.as_str()))
    }
    fn read_commit(&self, id: &CommitId) -> Result<Option<RemoteCommit>, LocalError> {
        Ok(self.state.lock().unwrap().commits.get(id.as_str()).cloned())
    }
    fn store_commit(&self, c: &RemoteCommit) -> Result<(), LocalError> {
        let mut s = self.state.lock().unwrap();
        for b in c.files.values() {
            if !s.blobs.contains_key(b) {
                return Err(format!("store_commit {} before blob {b}", c.id).into());
            }
        }
        for p in c.parents() {
            if !s.commits.contains_key(p) {
                return Err(format!("store_commit {} before parent {p}", c.id).into());
            }
        }
        s.commits.insert(c.id.clone(), c.clone());
        s.commit_store_order.push(c.id.clone());
        Ok(())
    }
    fn ref_tips(&self) -> Result<Vec<CommitId>, LocalError> {
        let s = self.state.lock().unwrap();
        Ok(s.branches
            .values()
            .chain(s.tracking.values())
            .cloned()
            .collect())
    }
    fn remote_tracking_ref(&self, branch: &str) -> Result<Option<CommitId>, LocalError> {
        Ok(self.tracking(branch))
    }
    fn update_remote_tracking_ref(&self, branch: &str, tip: &CommitId) -> Result<(), LocalError> {
        self.set_tracking(branch, tip);
        Ok(())
    }
}

// ------------------------------------------------------------------------------------
// Fake server
// ------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Logged {
    pub method: String,
    pub path: String,
    pub body: Vec<u8>,
}

impl Logged {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or(serde_json::Value::Null)
    }
}

#[derive(Default)]
pub struct ServerState {
    pub blobs: HashMap<ObjectId, Vec<u8>>,
    pub commits: HashMap<String, RemoteCommit>,
    pub branches: BTreeMap<String, CommitId>,
    pub default_branch: String,
    pub releases: HashMap<String, serde_json::Value>,
    pub log: Vec<Logged>,
    /// Expected `Authorization` header (None = no auth required).
    pub auth: Option<String>,
    /// Faults.
    pub truncate_download: bool,
    pub corrupt_download: bool,
    pub upload_gate: Option<Arc<UploadGate>>,
    pub reject_upload: Option<ObjectId>,
    pub throttle_uploads: usize,
    /// path suffix → remaining number of 500 answers.
    pub fail_times: HashMap<String, u32>,
    /// path suffix → fixed (status, body) answer.
    pub fixed: HashMap<String, (u16, String)>,
    /// Before handling a push, move the branch to this head (simulates a concurrent push).
    pub race_head: Option<CommitId>,
    /// Answer `commits/fetch` with at most this many commits and `truncated: true`.
    pub fetch_limit: Option<usize>,
}

impl ServerState {
    pub fn add_commit(&mut self, c: &RemoteCommit, files: &[(&str, &str)]) {
        for (id, data) in blobs_of(files) {
            self.blobs.insert(id, data);
        }
        self.commits.insert(c.id.clone(), c.clone());
    }

    fn reachable(&self, from: &[CommitId]) -> HashSet<String> {
        let mut seen = HashSet::new();
        let mut q: VecDeque<String> = from.iter().map(|c| c.to_string()).collect();
        while let Some(id) = q.pop_front() {
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some(c) = self.commits.get(&id) {
                q.extend(c.parents().map(str::to_string));
            }
        }
        seen
    }

    pub fn count(&self, method: &str, suffix: &str) -> usize {
        self.log
            .iter()
            .filter(|l| l.method == method && l.path.ends_with(suffix))
            .count()
    }

    pub fn requests(&self, suffix: &str) -> Vec<Logged> {
        self.log
            .iter()
            .filter(|l| l.path.ends_with(suffix))
            .cloned()
            .collect()
    }
}

/// Hold upload responses until all workers have sent a request.
pub struct UploadGate {
    pub expected: usize,
    pub arrived: Mutex<usize>,
    pub ready: Condvar,
}

pub struct FakeServer {
    pub state: Arc<Mutex<ServerState>>,
    pub url: String,
    server: Arc<tiny_http::Server>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub const REPO: &str = "demo";

impl FakeServer {
    pub fn start() -> FakeServer {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let addr = server.server_addr().to_ip().unwrap();
        let state = Arc::new(Mutex::new(ServerState {
            default_branch: "main".into(),
            ..Default::default()
        }));
        let st = state.clone();
        let srv = server.clone();
        let handle = std::thread::spawn(move || {
            std::thread::scope(|scope| {
                for req in srv.incoming_requests() {
                    if req.url().ends_with("objects/upload") {
                        let st = &st;
                        scope.spawn(move || handle(st, req));
                    } else {
                        handle(&st, req);
                    }
                }
            });
        });
        FakeServer {
            state,
            url: format!("http://{addr}"),
            server,
            handle: Some(handle),
        }
    }

    pub fn client(&self) -> RemoteClient {
        self.client_with_auth(None)
    }

    pub fn client_with_auth(&self, auth: Option<BasicAuth>) -> RemoteClient {
        RemoteClient::new(&self.url, REPO, auth, test_config()).unwrap()
    }

    pub fn client_with_config(&self, cfg: ClientConfig) -> RemoteClient {
        RemoteClient::new(&self.url, REPO, None, cfg).unwrap()
    }

    pub fn with<T>(&self, f: impl FnOnce(&mut ServerState) -> T) -> T {
        f(&mut self.state.lock().unwrap())
    }
}

pub fn test_config() -> ClientConfig {
    ClientConfig {
        connect_timeout: Duration::from_secs(5),
        io_timeout: Duration::from_secs(10),
        retries: 3,
        backoff: Duration::from_millis(1),
        ..Default::default()
    }
}

fn json_resp(status: u16, v: serde_json::Value) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    tiny_http::Response::from_data(serde_json::to_vec(&v).unwrap())
        .with_status_code(status)
        .with_header(tiny_http::Header::from_bytes("Content-Type", "application/json").unwrap())
}

fn handle(state: &Arc<Mutex<ServerState>>, mut req: tiny_http::Request) {
    let mut body = Vec::new();
    let _ = req.as_reader().read_to_end(&mut body);
    let method = req.method().to_string().to_uppercase();
    let path = req.url().to_string();
    let auth_header = req
        .headers()
        .iter()
        .find(|h| h.field.equiv("Authorization"))
        .map(|h| h.value.to_string());

    if path.ends_with("objects/upload") {
        let gate = state.lock().unwrap().upload_gate.clone();
        if let Some(gate) = gate {
            let mut arrived = gate.arrived.lock().unwrap();
            *arrived += 1;
            gate.ready.notify_all();
            let (_arrived, wait) = gate
                .ready
                .wait_timeout_while(arrived, Duration::from_secs(5), |n| *n < gate.expected)
                .unwrap();
            if wait.timed_out() {
                let _ = req.respond(json_resp(
                    400,
                    serde_json::json!({"error":"uploads_serialized"}),
                ));
                return;
            }
        }
    }

    let mut s = state.lock().unwrap();
    s.log.push(Logged {
        method: method.clone(),
        path: path.clone(),
        body: body.clone(),
    });

    if let Some(expected) = &s.auth {
        if auth_header.as_deref() != Some(expected.as_str()) {
            drop(s);
            let _ = req.respond(json_resp(
                401,
                serde_json::json!({"success":false,"errorCode":"UNAUTHORIZED","message":"bad credentials"}),
            ));
            return;
        }
    }
    let fail_key = s
        .fail_times
        .keys()
        .find(|k| path.ends_with(k.as_str()))
        .cloned();
    if let Some(k) = fail_key {
        let n = s.fail_times.get_mut(&k).unwrap();
        if *n > 0 {
            *n -= 1;
            drop(s);
            let _ = req.respond(json_resp(500, serde_json::json!({"error":"boom"})));
            return;
        }
    }
    if let Some((status, b)) = s
        .fixed
        .iter()
        .find(|(k, _)| path.ends_with(k.as_str()))
        .map(|(_, v)| v.clone())
    {
        drop(s);
        let _ = req.respond(
            tiny_http::Response::from_data(b.into_bytes())
                .with_status_code(status)
                .with_header(
                    tiny_http::Header::from_bytes("Content-Type", "application/json").unwrap(),
                ),
        );
        return;
    }

    let v2 = format!("/api/v2/repositories/{REPO}/");
    let v1 = format!("/api/repositories/{REPO}/");
    let ids_of = |v: &serde_json::Value, k: &str| -> Vec<String> {
        v.get(k)
            .and_then(|a| a.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };
    let j: serde_json::Value = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);

    let resp = if path == format!("{v2}refs") && method == "GET" {
        json_resp(
            200,
            serde_json::json!({"branches": s.branches, "defaultBranch": s.default_branch, "tags": {}}),
        )
    } else if path == format!("{v2}objects/missing") {
        let missing: Vec<String> = ids_of(&j, "hashes")
            .into_iter()
            .filter(|h| !s.blobs.contains_key(&ObjectId::from_hex(h).unwrap()))
            .collect();
        json_resp(200, serde_json::json!({ "missing": missing }))
    } else if path == format!("{v2}commits/missing") {
        let missing: Vec<String> = ids_of(&j, "ids")
            .into_iter()
            .filter(|h| !s.commits.contains_key(h))
            .collect();
        json_resp(200, serde_json::json!({ "missing": missing }))
    } else if path == format!("{v2}commits/fetch") {
        let wants: Vec<CommitId> = ids_of(&j, "wants")
            .into_iter()
            .map(|w| CommitId::new(w).unwrap())
            .collect();
        let haves: Vec<CommitId> = ids_of(&j, "haves")
            .into_iter()
            .map(|w| CommitId::new(w).unwrap())
            .collect();
        let excl = s.reachable(&haves);
        let set: Vec<RemoteCommit> = s
            .reachable(&wants)
            .into_iter()
            .filter(|id| !excl.contains(id))
            .filter_map(|id| s.commits.get(&id).cloned())
            .collect();
        let mut sorted = topo_sort(&set).unwrap();
        let mut truncated = false;
        if let Some(l) = s.fetch_limit {
            if sorted.len() > l {
                sorted.truncate(l); // a topological prefix is closed under ancestry
                truncated = true;
            }
        }
        json_resp(
            200,
            serde_json::json!({ "commits": sorted, "truncated": truncated }),
        )
    } else if path == format!("{v2}objects/download") {
        let ids: Vec<ObjectId> = ids_of(&j, "hashes")
            .iter()
            .map(|h| ObjectId::from_hex(h).unwrap())
            .collect();
        let absent: Vec<String> = ids
            .iter()
            .filter(|i| !s.blobs.contains_key(i))
            .map(|i| i.to_hex())
            .collect();
        if !absent.is_empty() {
            json_resp(
                404,
                serde_json::json!({"error":"object_not_found","missing":absent}),
            )
        } else {
            let objs: Vec<(ObjectId, u64, std::io::Cursor<Vec<u8>>)> = ids
                .iter()
                .map(|i| {
                    let mut d = s.blobs[i].clone();
                    if s.corrupt_download && !d.is_empty() {
                        d[0] ^= 1;
                    }
                    (*i, d.len() as u64, std::io::Cursor::new(d))
                })
                .collect();
            let packed = if s.corrupt_download {
                // Hand-build an uncompressed body with corrupted content (the encoder would
                // refuse to write a mismatching object).
                let mut raw = b"CVP1".to_vec();
                raw.extend_from_slice(&(objs.len() as u32).to_be_bytes());
                for (id, len, c) in &objs {
                    raw.extend_from_slice(id.as_bytes());
                    raw.extend_from_slice(&len.to_be_bytes());
                    raw.extend_from_slice(c.get_ref());
                }
                zstd::encode_all(&raw[..], 1).unwrap()
            } else {
                encode_pack(Vec::new(), objs.len() as u32, objs).unwrap()
            };
            if s.truncate_download {
                drop(s);
                // Promise the full length, send half, then close the connection.
                let mut w = req.into_writer();
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {CONTENT_TYPE}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    packed.len()
                );
                let _ = w.write_all(head.as_bytes());
                let _ = w.write_all(&packed[..packed.len() / 2]);
                let _ = w.flush();
                return;
            }
            tiny_http::Response::from_data(packed)
                .with_header(tiny_http::Header::from_bytes("Content-Type", CONTENT_TYPE).unwrap())
        }
    } else if path == format!("{v2}objects/upload") {
        if s.throttle_uploads > 0 {
            s.throttle_uploads -= 1;
            drop(s);
            let _ = req.respond(json_resp(
                429,
                serde_json::json!({"error":"too_many_concurrent_uploads"}),
            ));
            return;
        }
        let mut got = Vec::new();
        match decode_pack(&body[..], |id, _len, r| {
            let mut v = Vec::new();
            r.read_to_end(&mut v)?;
            got.push((id, v));
            Ok(())
        }) {
            Ok(_) if got.iter().any(|(id, _)| Some(*id) == s.reject_upload) => {
                json_resp(400, serde_json::json!({"error":"rejected_test_chunk"}))
            }
            Ok(_) => {
                let mut stored = 0;
                let mut present = 0;
                for (id, v) in got {
                    if s.blobs.insert(id, v).is_some() {
                        present += 1;
                    } else {
                        stored += 1;
                    }
                }
                json_resp(
                    200,
                    serde_json::json!({"stored":stored,"alreadyPresent":present}),
                )
            }
            Err(e) => json_resp(
                400,
                serde_json::json!({"error":"bad_pack","message":e.to_string()}),
            ),
        }
    } else if path == format!("{v2}push") {
        if let Some(h) = s.race_head.take() {
            let b = j["branch"].as_str().unwrap().to_string();
            s.branches.insert(b, h);
        }
        push(&mut s, &j)
    } else if path == format!("{v1}releases/latest") || path.starts_with(&format!("{v1}releases/"))
    {
        let v = path.rsplit('/').next().unwrap().to_string();
        match s.releases.get(&v) {
            Some(r) => json_resp(200, r.clone()),
            None => json_resp(
                404,
                serde_json::json!({"errorCode":"RELEASE_NOT_FOUND","message":"no release"}),
            ),
        }
    } else if path == "/api/auth/self" {
        json_resp(
            200,
            serde_json::json!({"userId":7,"userUid":"uid-7","email":"me@example.com","tokenId":1}),
        )
    } else if path == format!("{v1}handshake") && method == "POST" {
        json_resp(
            200,
            serde_json::json!({"success":true,"user":{"id":7,"userUid":"uid-7","email":"me@example.com"},
            "repository":{"repoKey":REPO,"defaultBranch":"main","versioningMode":"PROJECT"},
            "permissions":{"canRead":true,"canPush":true}}),
        )
    } else {
        json_resp(404, serde_json::json!({"error":"not_found","message":path}))
    };
    drop(s);
    let _ = req.respond(resp);
}

fn push(
    s: &mut ServerState,
    j: &serde_json::Value,
) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    let branch = j["branch"].as_str().unwrap().to_string();
    let expected = j["expectedHead"].as_str().map(String::from);
    let current = s.branches.get(&branch).map(|c| c.to_string());
    if expected != current {
        return json_resp(
            409,
            serde_json::json!({"error":"non_fast_forward","currentHead":current}),
        );
    }
    let commits: Vec<RemoteCommit> = serde_json::from_value(j["commits"].clone()).unwrap();
    let mut known: HashSet<String> = s.commits.keys().cloned().collect();
    for c in &commits {
        if fullrepo_remote::validate_commit(c).is_err() {
            return json_resp(422, serde_json::json!({"error":"invalid_path"}));
        }
        let missing: Vec<String> = c
            .files
            .values()
            .filter(|b| !s.blobs.contains_key(b))
            .map(|b| b.to_hex())
            .collect();
        if !missing.is_empty() {
            return json_resp(
                422,
                serde_json::json!({"error":"missing_objects","missing":missing}),
            );
        }
        if c.parents().any(|p| !known.contains(p)) {
            return json_resp(422, serde_json::json!({"error":"missing_parents"}));
        }
        known.insert(c.id.clone());
    }
    let new_head = CommitId::new(j["newHead"].as_str().unwrap()).unwrap();
    if !known.contains(new_head.as_str()) {
        return json_resp(422, serde_json::json!({"error":"missing_parents"}));
    }
    for c in commits {
        s.commits.insert(c.id.clone(), c);
    }
    if let Some(e) = &expected {
        let reach = s.reachable(std::slice::from_ref(&new_head));
        if !reach.contains(e) {
            return json_resp(
                409,
                serde_json::json!({"error":"non_fast_forward","currentHead":current}),
            );
        }
    }
    s.branches.insert(branch.clone(), new_head.clone());
    json_resp(
        200,
        serde_json::json!({"branch":branch,"oldHead":current,"newHead":new_head}),
    )
}
