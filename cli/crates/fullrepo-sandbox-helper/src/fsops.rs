//! File operations on the workspace, one JSON request in, one JSON answer out.
//!
//! Every path is opened one component at a time relative to the directory before it, with
//! `O_NOFOLLOW`: a symbolic link anywhere in a path is refused, and a concurrent rename cannot
//! redirect an operation after a check. Walks (listing, search, the change manifest) open each
//! directory the same way and never follow links.

use base64::{engine::general_purpose::STANDARD, Engine};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use rustix::{
    fs::{self as rfs, AtFlags, FileType, Mode, OFlags},
    io::Errno,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Write},
    os::fd::{AsFd, OwnedFd},
};

/// Paths that are never part of a workspace's changes unless the repository already has them:
/// dependency folders, caches and build output of the supported toolchains. A repository's own
/// `.gitignore` and `.fullrepoignore` files add to these and may re-include with `!`.
pub const DEFAULT_IGNORES: &[&str] = &[
    "node_modules/",
    ".venv/",
    "venv/",
    "__pycache__/",
    "*.pyc",
    ".pytest_cache/",
    ".mypy_cache/",
    ".ruff_cache/",
    "target/",
    "vendor/",
    ".npm/",
    ".cache/",
    ".fullrepo-*",
];
/// Never walked: version control state.
const PRIVATE: [&str; 2] = [".git", ".fullrepo"];
const IGNORE_FILES: [&str; 2] = [".gitignore", ".fullrepoignore"];
const MAX_IGNORE_FILE: u64 = 256 * 1024;
const MAX_DEPTH: usize = 128;
/// Every entry a walk looks at, ignored ones included.
const MAX_VISITED: usize = 500_000;
const SEARCH_FILE_BYTES: u64 = 1024 * 1024;
const SNIPPET_CHARS: usize = 300;

#[derive(Debug)]
pub struct Fail {
    pub code: &'static str,
    pub message: String,
}

pub type R<T> = Result<T, Fail>;

pub fn fail(code: &'static str, message: impl Into<String>) -> Fail {
    Fail {
        code,
        message: message.into(),
    }
}

impl From<std::io::Error> for Fail {
    fn from(error: std::io::Error) -> Self {
        match error.raw_os_error().map(Errno::from_raw_os_error) {
            Some(Errno::NOSPC) => fail("no_space", "No space left in the workspace"),
            _ => fail("io_error", error.to_string()),
        }
    }
}

/// The parts of a workspace path: relative, `/`-separated, without `.`, `..` or empty parts (the
/// runner's `check_path`).
pub fn parts(path: &str) -> R<Vec<&str>> {
    let valid = !path.is_empty()
        && path.len() <= 1024
        && !path.chars().any(|ch| ch.is_control() || ch == '\\')
        && path
            .split('/')
            .all(|part| !matches!(part, "" | "." | "..") && part.len() <= 255);
    if !valid {
        return Err(fail(
            "invalid_path",
            "Use a relative path without '.', '..', empty parts, backslashes or control characters",
        ));
    }
    Ok(path.split('/').collect())
}

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

fn open_dir(parent: impl AsFd, name: &str) -> Result<OwnedFd, Errno> {
    rfs::openat(parent, name, DIRECTORY, Mode::empty())
}

fn kind(mode: u32) -> FileType {
    FileType::from_raw_mode(mode as _)
}

fn type_name(kind: FileType) -> &'static str {
    match kind {
        FileType::RegularFile => "file",
        FileType::Directory => "dir",
        FileType::Symlink => "symlink",
        _ => "other",
    }
}

/// Why `name` in `parent` could not be opened.
fn classify(parent: impl AsFd, name: &str, errno: Errno) -> Fail {
    match errno {
        Errno::NOENT => return fail("file_not_found", "No such file"),
        Errno::NOSPC => return fail("no_space", "No space left in the workspace"),
        _ => {}
    }
    if let Ok(stat) = rfs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        match kind(stat.st_mode as u32) {
            FileType::Symlink => return fail("symlink_refused", "Symbolic links are not followed"),
            FileType::Directory if errno == Errno::ISDIR => {
                return fail("invalid_path", "A directory, not a file")
            }
            _ => {}
        }
    }
    if errno == Errno::NOTDIR {
        return fail("invalid_path", "A part of the path is not a directory");
    }
    fail("invalid_path", errno.to_string())
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hash_file(file: &mut File) -> R<String> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let size = file.read(&mut buffer)?;
        if size == 0 {
            return Ok(hex(&hasher.finalize()));
        }
        hasher.update(&buffer[..size]);
    }
}

/// A regular file opened for reading: the file, its size and permission bits. `None` when absent.
fn open_file(dir: &OwnedFd, name: &str) -> R<Option<(File, u64, u32)>> {
    // O_NONBLOCK: opening a FIFO must not hang.
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let fd = match rfs::openat(dir, name, flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(None),
        Err(errno) => return Err(classify(dir, name, errno)),
    };
    let stat = rfs::fstat(&fd).map_err(|errno| fail("io_error", errno.to_string()))?;
    if kind(stat.st_mode as u32) != FileType::RegularFile {
        return Err(fail("invalid_path", "Not a regular file"));
    }
    Ok(Some((
        File::from(fd),
        stat.st_size as u64,
        stat.st_mode as u32 & 0o777,
    )))
}

fn read_bounded(file: &mut File, size: u64, limit: u64) -> R<Vec<u8>> {
    if size > limit {
        return Err(fail(
            "file_too_large",
            format!("The file has {size} bytes; the limit is {limit}"),
        ));
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(fail("file_too_large", "The file grew beyond the limit"));
    }
    Ok(bytes)
}

fn unique_name() -> String {
    let mut bytes = [0u8; 8];
    if File::open("/dev/urandom")
        .and_then(|mut random| random.read_exact(&mut bytes))
        .is_err()
    {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|time| time.as_nanos())
            .unwrap_or(0);
        bytes = ((nanos as u64) ^ u64::from(std::process::id()).rotate_left(32)).to_be_bytes();
    }
    format!(".fullrepo-{}", hex(&bytes))
}

pub struct Root(OwnedFd);

impl Root {
    pub fn open(path: &str) -> R<Self> {
        rfs::openat(rfs::CWD, path, DIRECTORY, Mode::empty())
            .map(Self)
            .map_err(|errno| fail("workspace_missing", format!("{path}: {errno}")))
    }

    fn dir(&self) -> R<OwnedFd> {
        open_dir(&self.0, ".").map_err(|errno| fail("io_error", errno.to_string()))
    }

    /// The directory that holds the last part, and that part. `create` makes missing folders.
    fn parent<'a>(&self, parts: &[&'a str], create: bool) -> R<(OwnedFd, &'a str)> {
        let mut dir = self.dir()?;
        let (last, folders) = parts.split_last().expect("parts are never empty");
        for name in folders {
            if create {
                match rfs::mkdirat(&dir, *name, Mode::from_raw_mode(0o755)) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(errno) => return Err(classify(&dir, name, errno)),
                }
            }
            let next = open_dir(&dir, name).map_err(|errno| classify(&dir, name, errno))?;
            dir = next;
        }
        Ok((dir, *last))
    }

    /// A directory of the workspace, reached without following links; `""` is the root.
    pub fn directory(&self, path: &str) -> R<OwnedFd> {
        if path.is_empty() {
            return self.dir();
        }
        let parts = parts(path)?;
        let (parent, name) = self.parent(&parts, false)?;
        open_dir(&parent, name).map_err(|errno| classify(&parent, name, errno))
    }
}

pub fn read(root: &Root, path: &str, limit: u64) -> R<Value> {
    let parts = parts(path)?;
    let (dir, name) = root.parent(&parts, false)?;
    let (mut file, size, _) =
        open_file(&dir, name)?.ok_or_else(|| fail("file_not_found", "No such file"))?;
    let bytes = read_bounded(&mut file, size, limit)?;
    Ok(json!({"content":STANDARD.encode(&bytes),"sha256":sha256_hex(&bytes),"size":bytes.len()}))
}

/// `length` bytes from `offset` of a file of any size: large local files are read in parts instead
/// of whole. `size` is the whole file's; `sha256` is of the whole file when `whole_hash` is set (the
/// freshness check for later parts), else of the part.
pub fn read_range(root: &Root, path: &str, offset: u64, length: u64, whole_hash: bool) -> R<Value> {
    use std::io::{Seek, SeekFrom};
    let parts = parts(path)?;
    let (dir, name) = root.parent(&parts, false)?;
    let (mut file, size, _) =
        open_file(&dir, name)?.ok_or_else(|| fail("file_not_found", "No such file"))?;
    let file_hash = if whole_hash {
        Some(hash_file(&mut file)?)
    } else {
        None
    };
    let start = offset.min(size);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity(length.min(size - start) as usize);
    file.take(length).read_to_end(&mut bytes)?;
    let end = start + bytes.len() as u64;
    Ok(
        json!({"content":STANDARD.encode(&bytes),"offset":start,"length":bytes.len(),"size":size,
        "eof":end >= size,"sha256":file_hash.unwrap_or_else(|| sha256_hex(&bytes)),
        "hashOf":if whole_hash {"file"} else {"range"}}),
    )
}

/// Whole files in order until `max_bytes` would be exceeded; `next` is the first one left out.
pub fn read_many(root: &Root, paths: &[String], limit: u64, max_bytes: u64) -> R<Value> {
    let mut files = Vec::new();
    let mut total = 0u64;
    for (index, path) in paths.iter().enumerate() {
        let item = read(root, path, limit);
        if let Ok(value) = &item {
            let size = value["size"].as_u64().unwrap_or(0);
            if !files.is_empty() && total + size > max_bytes {
                return Ok(json!({"files":files,"next":index}));
            }
            total += size;
        }
        files.push(match item {
            Ok(mut value) => {
                value["path"] = json!(path);
                value
            }
            Err(error) => json!({"path":path,"error":error.code,"message":error.message}),
        });
    }
    Ok(json!({"files":files,"next":null}))
}

/// Creates or replaces a file through a temporary file and a rename. `expected`: the content hash
/// the caller read; `""` means the file must not exist yet.
pub fn write(root: &Root, path: &str, content: &[u8], expected: Option<&str>) -> R<Value> {
    let parts = parts(path)?;
    let (dir, name) = root.parent(&parts, true)?;
    let (actual, mode) = match open_file(&dir, name)? {
        Some((mut file, _, mode)) => (Some(hash_file(&mut file)?), mode),
        None => (None, 0o644),
    };
    if let Some(expected) = expected {
        if expected != actual.as_deref().unwrap_or("") {
            return Err(fail(
                "conflict",
                format!(
                    "The file changed: its hash is {}",
                    actual.as_deref().unwrap_or("none (no such file)")
                ),
            ));
        }
    }
    let temporary = unique_name();
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rfs::openat(&dir, &temporary, flags, Mode::from_raw_mode(0o600))
        .map_err(|errno| classify(&dir, &temporary, errno))?;
    let written = (|| -> R<()> {
        rfs::fchmod(&fd, Mode::from_raw_mode(mode as _))
            .map_err(|errno| fail("io_error", errno.to_string()))?;
        let mut file = File::from(fd);
        file.write_all(content)?;
        rfs::renameat(&dir, &temporary, &dir, name).map_err(|errno| classify(&dir, name, errno))
    })();
    if let Err(error) = written {
        let _ = rfs::unlinkat(&dir, &temporary, AtFlags::empty());
        return Err(error);
    }
    Ok(json!({"sha256":sha256_hex(content),"size":content.len(),"created":actual.is_none()}))
}

/// Removes one file or link (never what a link points to). Directories are refused.
pub fn delete(root: &Root, path: &str, expected: Option<&str>) -> R<Value> {
    let parts = parts(path)?;
    let (dir, name) = root.parent(&parts, false)?;
    let stat = rfs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW)
        .map_err(|errno| classify(&dir, name, errno))?;
    let kind = kind(stat.st_mode as u32);
    if kind == FileType::Directory {
        return Err(fail(
            "invalid_path",
            "A directory: delete its files, or remove it with a command",
        ));
    }
    if let (Some(expected), FileType::RegularFile) = (expected, kind) {
        let (mut file, ..) =
            open_file(&dir, name)?.ok_or_else(|| fail("file_not_found", "No such file"))?;
        let actual = hash_file(&mut file)?;
        if actual != expected {
            return Err(fail(
                "conflict",
                format!("The file changed: its hash is {actual}"),
            ));
        }
    }
    rfs::unlinkat(&dir, name, AtFlags::empty()).map_err(|errno| classify(&dir, name, errno))?;
    Ok(json!({"path":path,"deleted":true,"type":type_name(kind)}))
}

/// O2/O3: renames one regular file to a path that must not exist yet, in one `rename` that never
/// replaces (`RENAME_NOREPLACE` / `RENAME_EXCL`): content, permission bits and size do not matter
/// and a file another process creates at `to` meanwhile is never overwritten. Missing folders of
/// `to` are created. `expected`: the content hash the caller read.
pub fn move_file(root: &Root, from: &str, to: &str, expected: Option<&str>) -> R<Value> {
    let from_parts = parts(from)?;
    let to_parts = parts(to)?;
    if from == to {
        return Err(fail(
            "invalid_path",
            "The source and destination are the same",
        ));
    }
    let (source_dir, source) = root.parent(&from_parts, false)?;
    let (mut file, size, _) =
        open_file(&source_dir, source)?.ok_or_else(|| fail("file_not_found", "No such file"))?;
    let actual = hash_file(&mut file)?;
    if expected.is_some_and(|expected| expected != actual) {
        return Err(fail(
            "conflict",
            format!("The file changed: its hash is {actual}"),
        ));
    }
    let (target_dir, target) = root.parent(&to_parts, true)?;
    match rfs::renameat_with(
        &source_dir,
        source,
        &target_dir,
        target,
        rfs::RenameFlags::NOREPLACE,
    ) {
        Ok(()) => {}
        Err(Errno::EXIST) => return Err(fail("already_exists", "The destination already exists")),
        Err(errno @ (Errno::INVAL | Errno::NOSYS | Errno::XDEV | Errno::NOTSUP)) => {
            return Err(fail(
                "move_unsupported",
                format!("This file system cannot move without replacing: {errno}"),
            ))
        }
        Err(errno) => return Err(classify(&target_dir, target, errno)),
    }
    Ok(json!({"path":from,"to":to,"moved":true,"sha256":actual,"size":size}))
}

/// Writes repository files into a new workspace. A file larger than one batch arrives in parts,
/// the later ones with `append`.
pub fn unpack(root: &Root, files: &[Value]) -> R<Value> {
    let mut bytes = 0usize;
    for item in files {
        let path = item["path"].as_str().unwrap_or_default();
        let data = STANDARD
            .decode(item["data"].as_str().unwrap_or_default())
            .map_err(|error| fail("invalid_input", error.to_string()))?;
        let parts = parts(path)?;
        let (dir, name) = root.parent(&parts, true)?;
        let mut flags = OFlags::WRONLY | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        flags |= if item["append"] == true {
            OFlags::APPEND
        } else {
            OFlags::TRUNC
        };
        let fd = rfs::openat(&dir, name, flags, Mode::from_raw_mode(0o644))
            .map_err(|errno| classify(&dir, name, errno))?;
        let stat = rfs::fstat(&fd).map_err(|errno| fail("io_error", errno.to_string()))?;
        if kind(stat.st_mode as u32) != FileType::RegularFile {
            return Err(fail("invalid_path", "Not a regular file"));
        }
        File::from(fd).write_all(&data)?;
        bytes += data.len();
    }
    Ok(json!({"written":files.len(),"bytes":bytes}))
}

/// Content hash or type of each path; `null` when absent.
pub fn hash(root: &Root, paths: &[String]) -> R<Value> {
    let mut answer = serde_json::Map::new();
    for path in paths {
        let parts = parts(path)?;
        let value = match root.parent(&parts, false) {
            Err(error) if error.code == "file_not_found" => Value::Null,
            Err(error) if error.code == "symlink_refused" => json!({"type":"symlink"}),
            Err(error) if error.code == "invalid_path" => json!({"type":"other"}),
            Err(error) => return Err(error),
            Ok((dir, name)) => match rfs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                Err(Errno::NOENT) => Value::Null,
                Err(errno) => return Err(classify(&dir, name, errno)),
                Ok(stat) => match kind(stat.st_mode as u32) {
                    FileType::RegularFile => match open_file(&dir, name)? {
                        Some((mut file, size, _)) => {
                            json!({"sha256":hash_file(&mut file)?,"size":size})
                        }
                        None => Value::Null,
                    },
                    other => json!({"type":type_name(other)}),
                },
            },
        };
        answer.insert(path.clone(), value);
    }
    Ok(json!({"files":answer}))
}

// ------------------------------------------------------------------ walks

/// Ignore rules per directory level, deepest last.
struct Ignores(Vec<(String, Gitignore)>);

impl Ignores {
    /// The rules a directory adds: its `.gitignore` and `.fullrepoignore`, after the defaults at
    /// the root.
    fn enter(&mut self, dir: &OwnedFd, rel: &str) {
        let mut builder = GitignoreBuilder::new("/");
        let mut any = false;
        if rel.is_empty() {
            for line in DEFAULT_IGNORES {
                let _ = builder.add_line(None, line);
            }
            any = true;
        }
        for name in IGNORE_FILES {
            if let Ok(Some((mut file, size, _))) = open_file(dir, name) {
                if let Ok(bytes) = read_bounded(&mut file, size, MAX_IGNORE_FILE) {
                    for line in String::from_utf8_lossy(&bytes).lines() {
                        let _ = builder.add_line(None, line);
                    }
                    any = true;
                }
            }
        }
        if let (true, Ok(matcher)) = (any, builder.build()) {
            self.0.push((rel.to_owned(), matcher));
        }
    }

    fn leave(&mut self, rel: &str) {
        if self.0.last().is_some_and(|(level, _)| level == rel) {
            self.0.pop();
        }
    }

    fn ignored(&self, rel: &str, is_dir: bool) -> bool {
        for (level, matcher) in self.0.iter().rev() {
            let inner = if level.is_empty() {
                rel
            } else {
                match rel
                    .strip_prefix(level.as_str())
                    .and_then(|rest| rest.strip_prefix('/'))
                {
                    Some(inner) => inner,
                    None => continue,
                }
            };
            let matched = matcher.matched(inner, is_dir);
            if matched.is_ignore() {
                return true;
            }
            if matched.is_whitelist() {
                return false;
            }
        }
        false
    }
}

pub struct Entry<'a> {
    pub dir: &'a OwnedFd,
    pub name: &'a str,
    pub rel: &'a str,
    pub kind: FileType,
    pub size: u64,
    pub ignored: bool,
    pub depth: usize,
}

#[derive(PartialEq, Eq)]
pub enum Visit {
    Continue,
    /// Do not descend into this directory.
    Skip,
    Stop,
}

/// Visits every entry below the root in name order. Directories are entered when the visitor
/// returns `Continue` for them.
pub fn walk(root: &Root, mut visit: impl FnMut(Entry) -> Visit) -> R<()> {
    let mut ignores = Ignores(Vec::new());
    let mut visited = 0usize;
    let dir = root.dir()?;
    walk_dir(&dir, "", 0, &mut ignores, &mut visited, &mut visit).map(|_| ())
}

fn walk_dir(
    dir: &OwnedFd,
    rel: &str,
    depth: usize,
    ignores: &mut Ignores,
    visited: &mut usize,
    visit: &mut impl FnMut(Entry) -> Visit,
) -> R<bool> {
    if depth > MAX_DEPTH {
        return Ok(true);
    }
    ignores.enter(dir, rel);
    let mut names = Vec::new();
    let listing = rfs::Dir::read_from(dir).map_err(|errno| fail("io_error", errno.to_string()))?;
    for entry in listing {
        let entry = entry.map_err(|errno| fail("io_error", errno.to_string()))?;
        let name = entry.file_name().to_bytes();
        if name != b"." && name != b".." {
            names.push(String::from_utf8_lossy(name).into_owned());
        }
    }
    names.sort();
    for name in names {
        *visited += 1;
        if *visited > MAX_VISITED {
            ignores.leave(rel);
            return Ok(false);
        }
        if PRIVATE
            .iter()
            .any(|private| name.eq_ignore_ascii_case(private))
        {
            continue;
        }
        let Ok(stat) = rfs::statat(dir, name.as_str(), AtFlags::SYMLINK_NOFOLLOW) else {
            continue;
        };
        let kind = kind(stat.st_mode as u32);
        let path = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        let is_dir = kind == FileType::Directory;
        let entry = Entry {
            dir,
            name: &name,
            rel: &path,
            kind,
            size: stat.st_size as u64,
            ignored: ignores.ignored(&path, is_dir),
            depth,
        };
        match visit(entry) {
            Visit::Stop => {
                ignores.leave(rel);
                return Ok(false);
            }
            Visit::Continue if is_dir => {
                if let Ok(child) = open_dir(dir, &name) {
                    if !walk_dir(&child, &path, depth + 1, ignores, visited, visit)? {
                        ignores.leave(rel);
                        return Ok(false);
                    }
                }
            }
            _ => {}
        }
    }
    ignores.leave(rel);
    Ok(true)
}

/// Every file that is not ignored, with its hash: what the server compares with the base commit.
/// Other entries (links, sockets, names that are not UTF-8) are listed separately. Stops at
/// `max_bytes` of answer, marked `truncated`.
pub fn manifest(root: &Root, max_bytes: usize) -> R<Value> {
    let mut files = Vec::new();
    let mut other = Vec::new();
    let mut used = 0usize;
    let mut truncated = false;
    let mut failure = None;
    walk(root, |entry| {
        if entry.ignored {
            return Visit::Skip;
        }
        used += entry.rel.len() + 110;
        if used > max_bytes {
            truncated = true;
            return Visit::Stop;
        }
        match entry.kind {
            FileType::Directory => return Visit::Continue,
            FileType::RegularFile => match open_file(entry.dir, entry.name) {
                Ok(Some((mut file, size, _))) => match hash_file(&mut file) {
                    Ok(sha256) => files.push(json!({"path":entry.rel,"sha256":sha256,"size":size})),
                    Err(error) => {
                        failure = Some(error);
                        return Visit::Stop;
                    }
                },
                Ok(None) => {}
                Err(_) => other.push(json!({"path":entry.rel,"type":"other"})),
            },
            kind => other.push(json!({"path":entry.rel,"type":type_name(kind)})),
        }
        Visit::Continue
    })?;
    if let Some(error) = failure {
        return Err(error);
    }
    Ok(json!({"files":files,"other":other,"truncated":truncated}))
}

/// Entries below `path` to `depth` levels. Ignored directories are shown, not entered.
pub fn list(root: &Root, path: &str, depth: usize, limit: usize) -> R<Value> {
    if !path.is_empty() {
        root.directory(path)?;
    }
    let prefix = format!("{path}/");
    let base = if path.is_empty() {
        0
    } else {
        path.split('/').count()
    };
    let mut entries = Vec::new();
    let mut truncated = false;
    walk(root, |entry| {
        let inside = path.is_empty() || entry.rel.starts_with(&prefix);
        let on_the_way = !inside && prefix.starts_with(&format!("{}/", entry.rel));
        if !inside {
            return if on_the_way && entry.kind == FileType::Directory {
                Visit::Continue
            } else {
                Visit::Skip
            };
        }
        if entries.len() >= limit {
            truncated = true;
            return Visit::Stop;
        }
        let mut item = json!({"path":entry.rel,"type":type_name(entry.kind)});
        if entry.kind == FileType::RegularFile {
            item["size"] = json!(entry.size);
        }
        if entry.ignored {
            item["ignored"] = json!(true);
        }
        entries.push(item);
        if entry.kind == FileType::Directory && !entry.ignored && entry.depth + 1 - base < depth {
            Visit::Continue
        } else {
            Visit::Skip
        }
    })?;
    Ok(json!({"path":path,"entries":entries,"truncated":truncated}))
}

pub struct Search<'a> {
    pub query: &'a str,
    pub regex: bool,
    pub ignore_case: bool,
    pub path: &'a str,
    pub glob: Option<&'a str>,
    pub max_results: usize,
}

/// Lines that match, in files that are not ignored, not binary and at most 1 MiB.
pub fn search(root: &Root, request: &Search) -> R<Value> {
    let pattern = if request.regex {
        request.query.to_owned()
    } else {
        regex::escape(request.query)
    };
    let matcher = regex::RegexBuilder::new(&pattern)
        .case_insensitive(request.ignore_case)
        .size_limit(1 << 20)
        .build()
        .map_err(|error| fail("invalid_query", error.to_string()))?;
    let glob = request
        .glob
        .map(|glob| {
            globset::GlobBuilder::new(glob)
                .literal_separator(false)
                .build()
                .map(|glob| glob.compile_matcher())
                .map_err(|error| fail("invalid_glob", error.to_string()))
        })
        .transpose()?;
    if !request.path.is_empty() {
        root.directory(request.path)?;
    }
    let prefix = format!("{}/", request.path);
    let mut matches = Vec::new();
    let mut searched = 0usize;
    let mut truncated = false;
    walk(root, |entry| {
        if entry.ignored {
            return Visit::Skip;
        }
        let inside = request.path.is_empty() || entry.rel.starts_with(&prefix);
        if entry.kind == FileType::Directory {
            return if inside || prefix.starts_with(&format!("{}/", entry.rel)) {
                Visit::Continue
            } else {
                Visit::Skip
            };
        }
        if !inside
            || entry.kind != FileType::RegularFile
            || entry.size > SEARCH_FILE_BYTES
            || glob.as_ref().is_some_and(|glob| !glob.is_match(entry.rel))
        {
            return Visit::Continue;
        }
        let Ok(Some((mut file, size, _))) = open_file(entry.dir, entry.name) else {
            return Visit::Continue;
        };
        let Ok(bytes) = read_bounded(&mut file, size, SEARCH_FILE_BYTES) else {
            return Visit::Continue;
        };
        if bytes[..bytes.len().min(8000)].contains(&0) {
            return Visit::Continue;
        }
        searched += 1;
        let text = String::from_utf8_lossy(&bytes);
        for (number, line) in text.lines().enumerate() {
            if matcher.is_match(line) {
                if matches.len() >= request.max_results {
                    truncated = true;
                    return Visit::Stop;
                }
                let snippet: String = line.chars().take(SNIPPET_CHARS).collect();
                matches.push(json!({"path":entry.rel,"line":number + 1,"text":snippet}));
            }
        }
        Visit::Continue
    })?;
    Ok(json!({"matches":matches,"truncated":truncated,"filesSearched":searched}))
}

// ------------------------------------------------------------------ requests

fn text<'a>(request: &'a Value, key: &str) -> R<&'a str> {
    request[key]
        .as_str()
        .ok_or_else(|| fail("invalid_input", format!("{key} is required")))
}

fn strings(request: &Value, key: &str) -> R<Vec<String>> {
    serde_json::from_value(request[key].clone())
        .map_err(|_| fail("invalid_input", format!("{key} must be a list of paths")))
}

fn number(request: &Value, key: &str, default: u64, max: u64) -> u64 {
    request[key].as_u64().unwrap_or(default).clamp(1, max)
}

/// One request: `{"op": ..., ...}`.
pub fn answer(request: &Value) -> R<Value> {
    let root = Root::open(request["root"].as_str().unwrap_or(crate::ROOT))?;
    let limit = number(request, "limit", 256 * 1024, 8 << 20);
    match text(request, "op")? {
        "read" => read(&root, text(request, "path")?, limit),
        "read_many" => read_many(
            &root,
            &strings(request, "paths")?,
            limit,
            number(request, "max_bytes", 1 << 20, 8 << 20),
        ),
        "write" => {
            let content = match request["content_b64"].as_str() {
                Some(encoded) => STANDARD
                    .decode(encoded)
                    .map_err(|error| fail("invalid_input", error.to_string()))?,
                None => text(request, "content")?.as_bytes().to_vec(),
            };
            if content.len() as u64 > limit {
                return Err(fail("file_too_large", "The content is too large"));
            }
            write(
                &root,
                text(request, "path")?,
                &content,
                request["expected_sha256"].as_str(),
            )
        }
        "delete" => delete(
            &root,
            text(request, "path")?,
            request["expected_sha256"].as_str(),
        ),
        "move" => move_file(
            &root,
            text(request, "path")?,
            text(request, "to")?,
            request["expected_sha256"].as_str(),
        ),
        "unpack" => unpack(
            &root,
            request["files"]
                .as_array()
                .ok_or_else(|| fail("invalid_input", "files is required"))?,
        ),
        "hash" => hash(&root, &strings(request, "paths")?),
        "read_range" => read_range(
            &root,
            text(request, "path")?,
            request["offset"].as_u64().unwrap_or(0),
            number(request, "length", 64 * 1024, 1 << 20),
            request["whole_hash"] == true,
        ),
        "manifest" => manifest(
            &root,
            number(request, "max_bytes", 3 << 20, 16 << 20) as usize,
        ),
        "list" => list(
            &root,
            request["path"].as_str().unwrap_or_default(),
            number(request, "depth", 2, 20) as usize,
            number(request, "max_entries", 500, 5000) as usize,
        ),
        "search" => search(
            &root,
            &Search {
                query: text(request, "query")?,
                regex: request["regex"] == true,
                ignore_case: request["ignore_case"] == true,
                path: request["path"].as_str().unwrap_or_default(),
                glob: request["glob"].as_str().filter(|glob| !glob.is_empty()),
                max_results: number(request, "max_results", 100, 500) as usize,
            },
        ),
        "directory" => root
            .directory(request["path"].as_str().unwrap_or_default())
            .map(|_| json!({"directory":true})),
        other => Err(fail("unknown_op", other.to_owned())),
    }
}

/// Reads the request from standard input and prints the answer.
pub fn serve() {
    let mut input = Vec::new();
    let answer = match std::io::stdin()
        .take(16 << 20)
        .read_to_end(&mut input)
        .map_err(Fail::from)
        .and_then(|_| {
            serde_json::from_slice::<Value>(&input)
                .map_err(|error| fail("invalid_input", error.to_string()))
        })
        .and_then(|request| answer(&request))
    {
        Ok(value) => value,
        Err(error) => json!({"error":error.code,"message":error.message}),
    };
    let mut out = std::io::stdout().lock();
    let _ = serde_json::to_writer(&mut out, &answer);
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn setup() -> (tempfile::TempDir, Root) {
        let dir = tempfile::tempdir().unwrap();
        let root = Root::open(dir.path().to_str().unwrap()).unwrap();
        (dir, root)
    }

    fn code(result: R<Value>) -> &'static str {
        result.unwrap_err().code
    }

    #[test]
    fn a_large_file_is_read_in_ranges_without_following_links() {
        let (dir, root) = setup();
        let data: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
        std::fs::write(dir.path().join("big.bin"), &data).unwrap();
        let first = read_range(&root, "big.bin", 0, 1 << 20, true).unwrap();
        assert_eq!(first["size"], 3_000_000);
        assert_eq!(first["length"], 1 << 20);
        assert_eq!(first["eof"], false);
        assert_eq!(first["sha256"], sha256_hex(&data));
        let last = read_range(&root, "big.bin", 2_999_990, 1 << 20, false).unwrap();
        assert_eq!(last["length"], 10);
        assert_eq!(last["eof"], true);
        let bytes = STANDARD.decode(last["content"].as_str().unwrap()).unwrap();
        assert_eq!(bytes, &data[2_999_990..]);
        let beyond = read_range(&root, "big.bin", 9_000_000, 10, false).unwrap();
        assert_eq!(
            (beyond["offset"].clone(), beyond["length"].clone()),
            (json!(3_000_000), json!(0))
        );
        symlink(dir.path().join("big.bin"), dir.path().join("link")).unwrap();
        assert_eq!(
            code(read_range(&root, "link", 0, 10, false)),
            "symlink_refused"
        );
    }

    #[test]
    fn files_are_written_read_replaced_and_deleted_with_hash_checks() {
        let (_dir, root) = setup();
        let created = write(&root, "src/a.py", b"one\n", Some("")).unwrap();
        assert_eq!(created["created"], true);
        let hash = created["sha256"].as_str().unwrap().to_owned();
        assert_eq!(hash, sha256_hex(b"one\n"));
        assert_eq!(code(write(&root, "src/a.py", b"x", Some(""))), "conflict");
        assert_eq!(
            code(write(&root, "src/a.py", b"x", Some("abc"))),
            "conflict"
        );
        let replaced = write(&root, "src/a.py", b"two\n", Some(&hash)).unwrap();
        assert_eq!(replaced["created"], false);
        let read_back = read(&root, "src/a.py", 1024).unwrap();
        assert_eq!(
            STANDARD
                .decode(read_back["content"].as_str().unwrap())
                .unwrap(),
            b"two\n"
        );
        assert_eq!(code(read(&root, "src/a.py", 2)), "file_too_large");
        assert_eq!(code(delete(&root, "src/a.py", Some(&hash))), "conflict");
        assert_eq!(delete(&root, "src/a.py", None).unwrap()["deleted"], true);
        assert_eq!(code(read(&root, "src/a.py", 1024)), "file_not_found");
        assert_eq!(code(delete(&root, "src", None)), "invalid_path");
    }

    #[test]
    fn a_move_checks_the_hash_never_replaces_and_never_follows_links() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, root) = setup();
        let outside = tempfile::tempdir().unwrap();
        let hash = write(&root, "a.sh", b"#!/bin/sh\n", Some("")).unwrap()["sha256"]
            .as_str()
            .unwrap()
            .to_owned();
        std::fs::set_permissions(
            dir.path().join("a.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        write(&root, "taken.txt", b"user\n", Some("")).unwrap();
        assert_eq!(
            code(move_file(&root, "a.sh", "b.sh", Some("abc"))),
            "conflict"
        );
        assert_eq!(
            code(move_file(&root, "a.sh", "taken.txt", Some(&hash))),
            "already_exists"
        );
        assert_eq!(
            std::fs::read(dir.path().join("taken.txt")).unwrap(),
            b"user\n"
        );
        assert_eq!(code(move_file(&root, "a.sh", "a.sh", None)), "invalid_path");
        assert_eq!(
            code(move_file(&root, "missing", "x", None)),
            "file_not_found"
        );
        let moved = move_file(&root, "a.sh", "bin/run.sh", Some(&hash)).unwrap();
        assert_eq!(moved["sha256"], json!(hash));
        assert!(!dir.path().join("a.sh").exists());
        let mode = std::fs::metadata(dir.path().join("bin/run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        // Links: neither a linked source nor a destination through a linked folder.
        symlink(outside.path(), dir.path().join("out")).unwrap();
        symlink(dir.path().join("taken.txt"), dir.path().join("link")).unwrap();
        assert_eq!(
            code(move_file(&root, "link", "moved", None)),
            "symlink_refused"
        );
        assert_eq!(
            code(move_file(&root, "taken.txt", "out/x.txt", None)),
            "symlink_refused"
        );
        assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
        assert_eq!(
            code(answer(
                &json!({"op":"move","root":dir.path(),"path":"bin/run.sh",
                "to":"../escape"})
            )),
            "invalid_path"
        );
    }

    #[test]
    fn the_executable_bit_survives_a_replacement() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, root) = setup();
        let script = dir.path().join("run.sh");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        write(&root, "run.sh", b"#!/bin/sh\necho hi\n", None).unwrap();
        let mode = std::fs::metadata(&script).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
    }

    #[test]
    fn links_are_never_followed_and_paths_stay_inside() {
        let (dir, root) = setup();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), "s").unwrap();
        symlink(outside.path().join("secret"), dir.path().join("link")).unwrap();
        symlink(outside.path(), dir.path().join("dir")).unwrap();
        symlink("../../secret", dir.path().join("up")).unwrap();
        for path in ["link", "dir/secret", "up"] {
            assert_eq!(code(read(&root, path, 1024)), "symlink_refused", "{path}");
            assert_eq!(
                code(write(&root, path, b"x", None)),
                "symlink_refused",
                "{path}"
            );
        }
        assert_eq!(code(write(&root, "dir/new", b"x", None)), "symlink_refused");
        assert!(!outside.path().join("new").exists());
        assert_eq!(
            std::fs::read_to_string(outside.path().join("secret")).unwrap(),
            "s"
        );
        // Deleting a link removes the link, not its target.
        assert_eq!(delete(&root, "link", None).unwrap()["type"], "symlink");
        assert!(outside.path().join("secret").exists());
        for path in ["../x", "/etc/passwd", "a/../../x", "a//b", "a\\b", ".", ""] {
            assert_eq!(code(read(&root, path, 10)), "invalid_path", "{path:?}");
        }
        assert_eq!(
            code(root.directory("dir").map(|_| json!(null))),
            "symlink_refused"
        );
    }

    #[test]
    fn a_fifo_is_refused_without_hanging() {
        let (dir, root) = setup();
        let fifo = dir.path().join("pipe");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        assert_eq!(code(read(&root, "pipe", 10)), "invalid_path");
    }

    #[test]
    fn the_manifest_hashes_tracked_candidates_and_respects_ignore_rules() {
        let (dir, root) = setup();
        for (path, content) in [
            ("a.py", "a"),
            ("src/b.py", "b"),
            ("node_modules/x/index.js", "x"),
            ("build/out.bin", "o"),
            ("keep/vendor/lib.php", "v"),
            ("logs/app.log", "l"),
            ("logs/keep.log", "k"),
            (".git/config", "g"),
            ("pkg/__pycache__/m.pyc", "p"),
        ] {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        std::fs::write(dir.path().join(".gitignore"), "/build\n").unwrap();
        std::fs::write(
            dir.path().join("logs/.fullrepoignore"),
            "*.log\n!keep.log\n",
        )
        .unwrap();
        symlink("a.py", dir.path().join("alias")).unwrap();
        let manifest = manifest(&root, 1 << 20).unwrap();
        let paths: Vec<&str> = manifest["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| file["path"].as_str().unwrap())
            .collect();
        assert_eq!(
            paths,
            [
                ".gitignore",
                "a.py",
                "logs/.fullrepoignore",
                "logs/keep.log",
                "src/b.py"
            ]
        );
        assert_eq!(manifest["files"][1]["sha256"], sha256_hex(b"a"));
        assert_eq!(
            manifest["other"],
            json!([{"path":"alias","type":"symlink"}])
        );
        assert_eq!(manifest["truncated"], false);
        let small = super::manifest(&root, 300).unwrap();
        assert_eq!(small["truncated"], true);
        let hashed = hash(
            &root,
            &[
                "node_modules/x/index.js".into(),
                "gone".into(),
                "alias".into(),
                "src".into(),
            ],
        )
        .unwrap();
        assert_eq!(
            hashed["files"]["node_modules/x/index.js"]["sha256"],
            sha256_hex(b"x")
        );
        assert_eq!(hashed["files"]["gone"], Value::Null);
        assert_eq!(hashed["files"]["alias"]["type"], "symlink");
        assert_eq!(hashed["files"]["src"]["type"], "dir");
    }

    #[test]
    fn listing_and_search_stay_bounded() {
        let (dir, root) = setup();
        for (path, content) in [
            ("src/main.rs", "fn main() {\n    println!(\"Hello\");\n}\n"),
            (
                "src/lib.rs",
                "pub fn hello() -> &'static str { \"hello\" }\n",
            ),
            ("README.md", "Say HELLO\n"),
            ("node_modules/m/hello.js", "hello"),
            ("bin.dat", "hello\0binary"),
        ] {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let listed = list(&root, "", 1, 100).unwrap();
        let names: Vec<&str> = listed["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["README.md", "bin.dat", "node_modules", "src"]);
        assert_eq!(listed["entries"][2]["ignored"], true);
        let deep = list(&root, "src", 1, 100).unwrap();
        assert_eq!(deep["entries"].as_array().unwrap().len(), 2);
        assert_eq!(list(&root, "", 5, 2).unwrap()["truncated"], true);
        let found = search(
            &root,
            &Search {
                query: "hello",
                regex: false,
                ignore_case: true,
                path: "",
                glob: None,
                max_results: 10,
            },
        )
        .unwrap();
        let hits: Vec<String> = found["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| format!("{}:{}", hit["path"].as_str().unwrap(), hit["line"]))
            .collect();
        assert_eq!(hits, ["README.md:1", "src/lib.rs:1", "src/main.rs:2"]);
        let narrowed = search(
            &root,
            &Search {
                query: r"fn \w+\(",
                regex: true,
                ignore_case: false,
                path: "src",
                glob: Some("*.rs"),
                max_results: 1,
            },
        )
        .unwrap();
        assert_eq!(narrowed["matches"].as_array().unwrap().len(), 1);
        assert_eq!(narrowed["truncated"], true);
        assert!(search(
            &root,
            &Search {
                query: "(",
                regex: true,
                ignore_case: false,
                path: "",
                glob: None,
                max_results: 1,
            }
        )
        .is_err());
    }

    #[test]
    fn unpacked_parts_join_and_read_many_respects_its_budget() {
        let (_dir, root) = setup();
        let part = |data: &[u8], append: bool| json!({"path":"d/big.bin","data":STANDARD.encode(data),"append":append});
        unpack(
            &root,
            &[
                part(b"abc", false),
                part(b"def", true),
                json!({"path":"x.txt","data":STANDARD.encode("x")}),
            ],
        )
        .unwrap();
        assert_eq!(read(&root, "d/big.bin", 100).unwrap()["size"], 6);
        let many = read_many(
            &root,
            &["d/big.bin".into(), "x.txt".into(), "nope".into()],
            100,
            6,
        )
        .unwrap();
        assert_eq!(many["files"].as_array().unwrap().len(), 1);
        assert_eq!(many["next"], 1);
        let rest = read_many(&root, &["x.txt".into(), "nope".into()], 100, 6).unwrap();
        assert_eq!(rest["files"][1]["error"], "file_not_found");
        assert_eq!(rest["next"], Value::Null);
    }
}
