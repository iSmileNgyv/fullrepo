//! Runner protocol v1: JSON messages over a WebSocket the runner opens, Ed25519 identities, signed
//! assignments, sequence numbers with acknowledgements and leases. FullRepo uses the subset below.

use anyhow::{anyhow, ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const PROTOCOL: u32 = 1;

/// The version this runner or agent reports to the server (and the server shows per device): the
/// release build version (`FULLREPO_BUILD_VERSION`, S3.2), else the Cargo package version.
pub const VERSION: &str = match option_env!("FULLREPO_BUILD_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => env!("CARGO_PKG_VERSION"),
};
pub const HEARTBEAT_SECONDS: u64 = 15;
/// Without any message for this long the connection is dead.
pub const DEAD_SECONDS: u64 = 45;
/// An inline text file (256 KiB) in the worst JSON escaping (6 bytes per byte), a batch of
/// [`BATCH_BYTES`] in Base64 and a change manifest fit.
pub const MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
/// Largest file content written as text and largest single read.
pub const MAX_FILE_BYTES: usize = 256 * 1024;
/// Largest content of one batch of files (materialization, reads for a commit), before Base64.
pub const BATCH_BYTES: usize = 1024 * 1024;
/// Largest change manifest a runner sends.
pub const MANIFEST_BYTES: usize = 3 * 1024 * 1024;
pub const LOG_CHUNK_BYTES: usize = 8 * 1024;

/// Set by the runner for network executions; a request cannot set them.
pub const PROXY_VARIABLES: [&str; 6] = [
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "NO_PROXY",
    "no_proxy",
];

pub const CLOSE_PROTOCOL: u16 = 4400;
pub const CLOSE_REVOKED: u16 = 4401;
pub const CLOSE_REPLACED: u16 = 4409;

/// Tools of a sandbox runner. `fs.*` and `exec.run` act on a `worktree_id`, which is a workspace ID.
pub mod tool {
    pub const CREATE: &str = "workspace.create";
    pub const DESTROY: &str = "workspace.destroy";
    /// Removes every sandbox of this runner that is not in `keep`.
    pub const RECONCILE: &str = "workspace.reconcile";
    pub const READ: &str = "fs.read";
    pub const WRITE: &str = "fs.write";
    pub const EXEC: &str = "exec.run";
    /// S3: workspace files beyond read and write.
    pub const DELETE: &str = "fs.delete";
    pub const LIST: &str = "fs.list";
    pub const SEARCH: &str = "fs.search";
    /// Every file that is not ignored, with its hash.
    pub const MANIFEST: &str = "fs.manifest";
    /// Hash or type of named paths, ignored ones included.
    pub const HASH: &str = "fs.hash";
    pub const READ_MANY: &str = "fs.read_many";
    /// Writes repository files into a new workspace.
    pub const UNPACK: &str = "fs.unpack";
    pub const ALL: [&str; 13] = [
        CREATE, DESTROY, RECONCILE, READ, WRITE, EXEC, DELETE, LIST, SEARCH, MANIFEST, HASH,
        READ_MANY, UNPACK,
    ];
    /// S3.1, native runners only: input or a signal for a running execution (`execution_id`,
    /// `data`, `signal`).
    pub const INPUT: &str = "exec.input";
    /// S3.1, native runners only: a byte range of a file (`path`, `offset`, `length`).
    pub const READ_RANGE: &str = "fs.read_range";
    /// S3.1, native runners only: a byte range of an execution's full output, kept on the device
    /// (`execution_id`, `stream`, `offset`, `length`).
    pub const OUTPUT: &str = "exec.output";
    /// S4, native runners only: one browser operation in the session's browser (`action` and its
    /// arguments, see `native::browser`).
    pub const BROWSER: &str = "browser.op";
    /// O2/O3, native runners only: renames one file to a path that must not exist (`path`, `to`,
    /// `expected_sha256`). Optional: the server refuses moves on a runner that did not report it,
    /// and never falls back to copying.
    pub const MOVE: &str = "fs.move";
    pub const NATIVE: [&str; 5] = [INPUT, READ_RANGE, OUTPUT, BROWSER, MOVE];
    /// Browser handoff, native runners only: the device's browser understands the `handoff` and
    /// `handoff_status` operations of [`BROWSER`]. A capability, never a job of its own: the server
    /// refuses a handoff on a runner that did not report it (an agent before 0.8.0), and sends it
    /// nothing.
    pub const BROWSER_HANDOFF: &str = "browser.handoff";
    /// Native browser screenshot artifact retrieval; no arbitrary filesystem access.
    pub const BROWSER_ARTIFACT: &str = "browser.artifact";
}

/// Capabilities of a native runner (S3.1): `backend:native` and one `project:` entry per shared
/// directory, `project:<name>:<flags>:<repository key>` with flags from `read`, `write`, `exec`, `pty`
/// and (S4) `browser`.
pub const NATIVE_BACKEND: &str = "backend:native";

/// A project name: what a device calls a shared directory.
pub fn valid_project_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        && !name.starts_with('.')
}

/// A project as a native runner reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectCapability {
    pub name: String,
    pub repository: String,
    pub write: bool,
    pub exec: bool,
    pub pty: bool,
    /// S4: AI clients may drive a browser on the device for this project.
    pub browser: bool,
}

impl ProjectCapability {
    pub fn encode(&self) -> String {
        let mut flags = vec!["read"];
        if self.write {
            flags.push("write");
        }
        if self.exec {
            flags.push("exec");
        }
        if self.pty {
            flags.push("pty");
        }
        if self.browser {
            flags.push("browser");
        }
        format!(
            "project:{}:{}:{}",
            self.name,
            flags.join(","),
            self.repository
        )
    }

    pub fn parse(text: &str) -> Option<Self> {
        let rest = text.strip_prefix("project:")?;
        let (name, rest) = rest.split_once(':')?;
        let (flags, repository) = rest.split_once(':')?;
        if !valid_project_name(name) || repository.is_empty() {
            return None;
        }
        let flags: Vec<&str> = flags.split(',').collect();
        Some(Self {
            name: name.into(),
            repository: repository.into(),
            write: flags.contains(&"write"),
            exec: flags.contains(&"exec"),
            pty: flags.contains(&"pty"),
            browser: flags.contains(&"browser"),
        })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
pub struct JobRef {
    pub job_id: String,
    pub attempt: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct SeqRef {
    #[serde(flatten)]
    pub job: JobRef,
    pub seq: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Assignment {
    #[serde(flatten)]
    pub job: JobRef,
    /// The workspace the job belongs to.
    pub task_id: String,
    pub tool: String,
    /// Signed. Carries `runner_id`, so an assignment cannot be replayed to another runner.
    pub input: Value,
    pub deadline: String,
    pub sig: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct JobError {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
}

impl JobError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            retryable: false,
        }
    }
}

impl std::fmt::Display for JobError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    Challenge {
        nonce: String,
        protocol: u32,
    },
    Auth {
        runner_id: String,
        signature: String,
        version: String,
        capabilities: Vec<String>,
    },
    Ready {
        leases: Vec<JobRef>,
        #[serde(default)]
        acked: Vec<SeqRef>,
        /// A new hub signing key, endorsed by the key the runner knows (FullRepo extension; other
        /// runners ignore it).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hub_key: Option<HubKey>,
    },
    /// The runner asks to replace its key; `proof` is signed by the new key (FullRepo extension).
    #[serde(rename = "key.rotate")]
    KeyRotate {
        public_key: String,
        proof: String,
    },
    /// The server stored the new key: it is accepted from the next connection on.
    #[serde(rename = "key.rotated")]
    KeyRotated {
        public_key: String,
    },
    Ping {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        jobs: Option<Vec<JobRef>>,
    },
    Pong,
    Ack(SeqRef),
    #[serde(rename = "job.assign")]
    JobAssign(Box<Assignment>),
    #[serde(rename = "job.accept")]
    JobAccept {
        #[serde(flatten)]
        job: JobRef,
    },
    #[serde(rename = "job.reject")]
    JobReject {
        #[serde(flatten)]
        job: JobRef,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    #[serde(rename = "job.event")]
    JobEvent {
        #[serde(flatten)]
        reference: SeqRef,
        at: String,
        kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stream: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    #[serde(rename = "job.result")]
    JobResult {
        #[serde(flatten)]
        reference: SeqRef,
        status: Status,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<JobError>,
    },
    #[serde(rename = "job.cancel")]
    JobCancel {
        #[serde(flatten)]
        job: JobRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The server does not know this job or it belongs to another runner.
    #[serde(rename = "job.revoked")]
    JobRevoked(JobRef),
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct HubKey {
    pub key: String,
    /// Signature of [`hub_key_payload`] by the previous hub key.
    pub endorsement: String,
}

#[derive(Deserialize, Serialize)]
pub struct EnrollRequest {
    pub enroll_token: String,
    pub public_key: String,
    pub kind: String,
    pub version: String,
    pub capabilities: Vec<String>,
    pub host: Value,
}

#[derive(Deserialize, Serialize)]
pub struct Enrollment {
    pub runner_id: String,
    pub tenant_id: String,
    pub hub_signing_key: String,
    pub release_signing_key: String,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn auth_payload(nonce: &str, runner_id: &str) -> Vec<u8> {
    format!("{nonce}\n{runner_id}").into_bytes()
}

/// What the previous hub key signs to hand over to its successor.
pub fn hub_key_payload(new_key: &str) -> Vec<u8> {
    format!("fullrepo-hub-key\n{new_key}").into_bytes()
}

/// What a runner's new key signs to prove its possession. The session itself is authenticated by
/// the old key.
pub fn rotation_payload(runner_id: &str, new_key: &str) -> Vec<u8> {
    format!("fullrepo-runner-key\n{runner_id}\n{new_key}").into_bytes()
}

/// Fields joined by line feeds; the input is hashed in canonical JSON (RFC 8785).
pub fn assignment_payload(assignment: &Assignment) -> Result<Vec<u8>> {
    let input = sha256_hex(&serde_json_canonicalizer::to_vec(&assignment.input)?);
    Ok(format!(
        "{}\n{}\n{}\n{input}\n{}",
        assignment.job.job_id, assignment.job.attempt, assignment.tool, assignment.deadline
    )
    .into_bytes())
}

pub fn sign(key: &SigningKey, payload: &[u8]) -> String {
    STANDARD.encode(key.sign(payload).to_bytes())
}

pub fn verify(key: &VerifyingKey, payload: &[u8], signature: &str) -> Result<()> {
    let signature = Signature::from_slice(&STANDARD.decode(signature)?)?;
    Ok(key.verify_strict(payload, &signature)?)
}

pub fn public_key(text: &str) -> Result<VerifyingKey> {
    Ok(VerifyingKey::from_bytes(&key_bytes(text)?)?)
}

pub fn encode_public(key: &SigningKey) -> String {
    STANDARD.encode(key.verifying_key().as_bytes())
}

/// A signing key from the Base64 of its 32 secret bytes.
pub fn signing_key(text: &str) -> Result<SigningKey> {
    Ok(SigningKey::from_bytes(&key_bytes(text)?))
}

fn key_bytes(text: &str) -> Result<[u8; 32]> {
    STANDARD
        .decode(text.trim())?
        .try_into()
        .map_err(|_| anyhow!("Expected 32 bytes in Base64"))
}

/// A file path inside a workspace: relative, `/`-separated, without `.`, `..` or empty parts.
pub fn check_path(path: &str) -> Result<()> {
    ensure!(
        !path.is_empty()
            && path.len() <= 1024
            && !path.chars().any(|ch| ch.is_control() || ch == '\\')
            && path
                .split('/')
                .all(|part| !matches!(part, "" | "." | "..") && part.len() <= 255),
        "Use a relative path without '.', '..', empty parts, backslashes or control characters"
    );
    Ok(())
}

/// `<prefix>_<26 characters of Crockford Base32>`.
pub fn valid_id(id: &str, prefix: &str) -> bool {
    id.strip_prefix(prefix)
        .and_then(|rest| rest.strip_prefix('_'))
        .is_some_and(|rest| {
            rest.len() == 26
                && rest
                    .bytes()
                    .all(|byte| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&byte))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn assignment() -> Assignment {
        let message: Message = serde_json::from_value(json!({
            "type":"job.assign","job_id":"job_00000000000000000000000001","attempt":12,
            "task_id":"wsp_00000000000000000000000001","tool":"test",
            "input":{"z":1.0,"a":{"y":[3,2,1],"x":true}},
            "deadline":"2026-11-25T12:00:00+04:00","sig":"unused","future_field":42
        }))
        .unwrap();
        match message {
            Message::JobAssign(assignment) => *assignment,
            _ => panic!("expected an assignment"),
        }
    }

    /// The vector of the protocol's reference implementation: a different encoding would make
    /// existing protocol v1 runners refuse our signatures.
    #[test]
    fn assignment_payload_matches_the_reference_vector() {
        assert_eq!(
            String::from_utf8(assignment_payload(&assignment()).unwrap()).unwrap(),
            "job_00000000000000000000000001\n12\ntest\n\
             37208cbec478519c733385f5ca1676ee4e745fc6e6be08a88b1602b13d9decc1\n\
             2026-11-25T12:00:00+04:00"
        );
    }

    #[test]
    fn signature_covers_every_field_that_decides_what_runs() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let original = assignment();
        let sig = sign(&key, &assignment_payload(&original).unwrap());
        let valid = |changed: &Assignment| {
            verify(
                &key.verifying_key(),
                &assignment_payload(changed).unwrap(),
                &sig,
            )
            .is_ok()
        };
        assert!(valid(&original));
        type Edit = fn(&mut Assignment);
        let edits: [Edit; 5] = [
            |a| a.input["z"] = json!(2),
            |a| a.tool = "other".into(),
            |a| a.job.attempt = 13,
            |a| a.job.job_id.push('0'),
            |a| a.deadline = "2027-11-25T12:00:00+04:00".into(),
        ];
        for edit in edits {
            let mut changed = original.clone();
            edit(&mut changed);
            assert!(!valid(&changed));
        }
    }

    #[test]
    fn extensions_are_optional_for_other_runners() {
        let ready: Message =
            serde_json::from_value(json!({"type":"ready","leases":[],"acked":[]})).unwrap();
        assert!(matches!(ready, Message::Ready { hub_key: None, .. }));
        let text = serde_json::to_string(&ready).unwrap();
        assert!(!text.contains("hub_key"), "{text}");
        let unknown: Message =
            serde_json::from_value(json!({"type":"something.new","x":1})).unwrap();
        assert!(matches!(unknown, Message::Unknown));
    }

    #[test]
    fn a_hub_key_endorsement_and_a_rotation_proof_bind_their_keys() {
        let old = SigningKey::from_bytes(&[1; 32]);
        let new = SigningKey::from_bytes(&[2; 32]);
        let endorsement = sign(&old, &hub_key_payload(&encode_public(&new)));
        assert!(verify(
            &old.verifying_key(),
            &hub_key_payload(&encode_public(&new)),
            &endorsement
        )
        .is_ok());
        assert!(verify(
            &old.verifying_key(),
            &hub_key_payload(&encode_public(&old)),
            &endorsement
        )
        .is_err());
        let proof = sign(&new, &rotation_payload("rnr_1", &encode_public(&new)));
        assert!(verify(
            &new.verifying_key(),
            &rotation_payload("rnr_1", &encode_public(&new)),
            &proof
        )
        .is_ok());
        assert!(verify(
            &new.verifying_key(),
            &rotation_payload("rnr_2", &encode_public(&new)),
            &proof
        )
        .is_err());
    }

    #[test]
    fn project_capabilities_round_trip() {
        let project = ProjectCapability {
            name: "web-app".into(),
            repository: "team:app".into(),
            write: true,
            exec: true,
            pty: false,
            browser: true,
        };
        assert_eq!(
            project.encode(),
            "project:web-app:read,write,exec,browser:team:app"
        );
        assert_eq!(ProjectCapability::parse(&project.encode()), Some(project));
        assert!(ProjectCapability::parse("project:.hidden:read:x").is_none());
        assert!(ProjectCapability::parse("project:a:read:").is_none());
        assert!(ProjectCapability::parse("profile:python").is_none());
    }

    #[test]
    fn paths_stay_relative() {
        for path in ["a.py", "src/a b.py", "ə/ş.txt", "..a/b.."] {
            assert!(check_path(path).is_ok(), "{path}");
        }
        for path in [
            "",
            "/etc/passwd",
            "../a",
            "a/../b",
            "a//b",
            "a/",
            "./a",
            "a\\..\\b",
            "a\0b",
            "a\nb",
        ] {
            assert!(check_path(path).is_err(), "{path:?}");
        }
    }
}
