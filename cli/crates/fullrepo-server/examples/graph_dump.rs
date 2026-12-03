//! Offline, filesystem-backed graph benchmark. See docs/AI-NATIVE-M5-BENCH.md.

use anyhow::{bail, ensure, Context, Result};
use fullrepo_server::{
    generated::{is_attributes, Generated},
    graph::{
        lang::{extract, link},
        model::{BlobFacts, Definition, FileLinks, Lang, View},
    },
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    env, fs,
    io::{self, BufWriter, Read, Write},
    path::{Component, Path},
    process::{Command, Output},
    time::Instant,
};

const VCS_DIRS: &[&str] = &[".git", ".vcs", ".fullrepo", ".hg", ".svn"];
const EXCLUDED_DIRS: &[&str] = &[
    "vendor",
    "node_modules",
    "dist",
    "build",
    "bin",
    "obj",
    "target",
    "storage",
    ".venv",
    "venv",
];
const MAX_BYTES: u64 = 1024 * 1024;
// Keep in sync with graph/build.rs::CONFIG_NAMES.
const CONFIG_NAMES: &[&str] = &[
    "composer.json",
    "tsconfig.json",
    "jsconfig.json",
    "package.json",
    "Cargo.toml",
    "pyproject.toml",
];

#[derive(Default)]
struct SnapshotView {
    present: BTreeSet<String>,
    facts: BTreeMap<String, (Lang, BlobFacts)>,
    configs: BTreeMap<String, String>,
    config_paths: Vec<String>,
    definitions: HashMap<(Lang, String), Vec<(String, u32)>>,
    namespaces: HashMap<(Lang, String), Vec<String>>,
}

impl SnapshotView {
    fn add_facts(&mut self, path: &str, lang: Lang, facts: &BlobFacts) {
        // Calls arrive in path order, matching BuildView::new's BTreeMap traversal.
        for (index, symbol) in facts.symbols.iter().enumerate() {
            self.definitions
                .entry((lang, symbol.name.clone()))
                .or_default()
                .push((path.to_owned(), index as u32));
        }
        if let Some(namespace) = &facts.namespace {
            self.namespaces
                .entry((lang, namespace.clone()))
                .or_default()
                .push(path.to_owned());
        }
        // FileEntry::view_facts exposes the full record except its references.
        self.facts.insert(
            path.to_owned(),
            (
                lang,
                BlobFacts {
                    symbols: facts.symbols.clone(),
                    imports: facts.imports.clone(),
                    namespace: facts.namespace.clone(),
                    dynamic: facts.dynamic.clone(),
                    truncated: facts.truncated,
                    ..BlobFacts::default()
                },
            ),
        );
    }
}

impl View for SnapshotView {
    fn exists(&self, path: &str) -> bool {
        self.present.contains(path)
    }

    fn facts(&self, path: &str) -> Option<(Lang, &BlobFacts)> {
        self.facts.get(path).map(|(lang, facts)| (*lang, facts))
    }

    fn config(&self, path: &str) -> Option<&str> {
        self.configs.get(path).map(String::as_str)
    }

    fn config_paths(&self) -> &[String] {
        &self.config_paths
    }

    fn definitions(&self, lang: Lang, name: &str) -> Vec<Definition<'_>> {
        self.definitions
            .get(&(lang, name.to_owned()))
            .into_iter()
            .flatten()
            .map(|(path, symbol)| Definition {
                path,
                symbol: *symbol,
                namespace: self.facts[path].1.namespace.as_deref(),
            })
            .collect()
    }

    fn namespace_files(&self, lang: Lang, namespace: &str) -> Vec<&str> {
        self.namespaces
            .get(&(lang, namespace.to_owned()))
            .into_iter()
            .flatten()
            .map(String::as_str)
            .collect()
    }
}

#[derive(Default, Serialize)]
struct FileSet {
    mode: &'static str,
    candidates: usize,
    ignored: usize,
    ignored_by_top_directory: BTreeMap<String, usize>,
    dropped: BTreeMap<&'static str, usize>,
    taken: BTreeSet<String>,
}

#[derive(Default, Serialize)]
struct Timing {
    files: usize,
    bytes: usize,
    extract_ns: u128,
    link_ns: u128,
}

#[derive(Serialize)]
struct DumpFile {
    lang: Lang,
    bytes: usize,
    extract_ns: u128,
    link_ns: u128,
    #[serde(flatten)]
    facts: BlobFacts,
    links: FileLinks,
}

fn git(root: &Path, args: &[&str]) -> Result<Output> {
    Ok(Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()?)
}

fn listed(bytes: &[u8]) -> Result<BTreeSet<String>> {
    let text = std::str::from_utf8(bytes).context("non-UTF-8 path in file list")?;
    Ok(text
        .split(if text.contains('\0') { '\0' } else { '\n' })
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect())
}

fn walk(root: &Path, dir: &Path, paths: &mut BTreeSet<String>, set: &mut FileSet) -> Result<()> {
    for child in fs::read_dir(dir)? {
        let child = child?;
        let path = child.path();
        if child.file_type()?.is_dir() {
            if VCS_DIRS.iter().any(|name| child.file_name() == *name) {
                *set.dropped.entry("vcs_subtrees_pruned").or_default() += 1;
            } else {
                walk(root, &path, paths, set)?;
            }
        } else {
            paths.insert(
                path.strip_prefix(root)?
                    .to_str()
                    .context("non-UTF-8 path in directory")?
                    .to_owned(),
            );
        }
    }
    Ok(())
}

fn discover(root: &Path, set: &mut FileSet) -> Result<BTreeSet<String>> {
    let probe = git(root, &["rev-parse", "--is-inside-work-tree"])?;
    if probe.status.success() && probe.stdout == b"true\n" {
        set.mode = "git";
        let eligible = git(root, &["ls-files", "-z", "-co", "--exclude-standard"])?;
        let ignored = git(
            root,
            &[
                "ls-files",
                "-z",
                "--others",
                "--ignored",
                "--exclude-standard",
            ],
        )?;
        ensure!(
            eligible.status.success() && ignored.status.success(),
            "git ls-files failed"
        );
        let eligible = listed(&eligible.stdout)?;
        for path in listed(&ignored.stdout)?.difference(&eligible) {
            let top = path.split_once('/').map_or("(root)", |(dir, _)| dir);
            set.ignored += 1;
            *set.ignored_by_top_directory
                .entry(top.to_owned())
                .or_default() += 1;
        }
        return Ok(eligible);
    }
    set.mode = "walk";
    let mut paths = BTreeSet::new();
    walk(root, root, &mut paths, set)?;
    Ok(paths)
}

fn eligible_text(root: &Path, path: &str) -> Result<std::result::Result<String, &'static str>> {
    // Paths come from Git or the walk. Validate components and refuse symlinks
    // at every level so a symlinked working-tree directory cannot escape the root.
    let mut full = root.to_path_buf();
    let mut parts = Path::new(path).components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            bail!("invalid relative path in snapshot");
        };
        if VCS_DIRS.iter().any(|dir| name == *dir) {
            return Ok(Err("vcs"));
        }
        if parts.peek().is_some() && EXCLUDED_DIRS.iter().any(|dir| name == *dir) {
            return Ok(Err("excluded_directory"));
        }
        full.push(name);
        let metadata = match fs::symlink_metadata(&full) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Err("missing")),
            Err(error) => return Err(error.into()),
        };
        if metadata.is_symlink() {
            return Ok(Err("symlink"));
        }
        if parts.peek().is_none() {
            if !metadata.is_file() {
                return Ok(Err("non_file"));
            }
            if metadata.len() > MAX_BYTES {
                return Ok(Err("over_1_mib"));
            }
        }
    }
    let mut bytes = Vec::new();
    fs::File::open(full)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Ok(Err("over_1_mib"));
    }
    if bytes.contains(&0) {
        return Ok(Err("binary"));
    }
    Ok(String::from_utf8(bytes).map_err(|_| "binary"))
}

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let usage = "usage: graph_dump <dir> [--file-list <file>]";
    let root = fs::canonicalize(args.next().context(usage)?)?;
    ensure!(root.is_dir(), "project must be a directory");
    let file_list = match args.next() {
        None => None,
        Some(flag) if flag == "--file-list" => {
            Some(listed(&fs::read(args.next().context(usage)?)?)?)
        }
        _ => bail!("{usage}"),
    };
    ensure!(args.next().is_none(), "{usage}");

    let mut set = FileSet::default();
    let mut view = SnapshotView::default();
    let mut files = BTreeMap::new();
    let mut timings = BTreeMap::<Lang, Timing>::new();
    let paths = discover(&root, &mut set)?;
    set.candidates = paths.len();
    // The server leaves `linguist-generated` files out of the graph (src/generated.rs).
    let mut attributes = Vec::new();
    for path in paths.iter().filter(|path| is_attributes(path)) {
        if let Ok(text) = eligible_text(&root, path)? {
            attributes.push((path.clone(), text));
        }
    }
    let rules = Generated::parse(attributes.iter().map(|(p, t)| (p.as_str(), t.as_str())));
    for path in paths {
        if file_list.as_ref().is_some_and(|list| !list.contains(&path)) {
            *set.dropped.entry("file_list").or_default() += 1;
            continue;
        }
        let content = match eligible_text(&root, &path)? {
            Ok(content) => content,
            Err(reason) => {
                *set.dropped.entry(reason).or_default() += 1;
                continue;
            }
        };
        view.present.insert(path.clone());
        if Lang::from_path(&path).is_some() && rules.matches(&path) {
            *set.dropped.entry("generated").or_default() += 1;
            continue;
        }
        if let Some(lang) = Lang::from_path(&path) {
            let timing = timings.entry(lang).or_default();
            timing.files += 1;
            timing.bytes += content.len();
            let start = Instant::now();
            let facts = extract(lang, &content);
            let extract_ns = start.elapsed().as_nanos();
            timing.extract_ns += extract_ns;
            view.add_facts(&path, lang, &facts);
            files.insert(
                path,
                DumpFile {
                    lang,
                    bytes: content.len(),
                    extract_ns,
                    link_ns: 0,
                    facts,
                    links: FileLinks::default(),
                },
            );
        } else if CONFIG_NAMES.contains(&path.rsplit('/').next().unwrap_or(&path)) {
            view.config_paths.push(path.clone());
            view.configs.insert(path, content);
        }
    }
    for (path, file) in &mut files {
        let start = Instant::now();
        file.links = link(path, file.lang, &file.facts, &view);
        file.link_ns = start.elapsed().as_nanos();
        timings.get_mut(&file.lang).unwrap().link_ns += file.link_ns;
    }
    set.taken = view.present;

    #[derive(Serialize)]
    struct Dump {
        file_set: FileSet,
        timings: BTreeMap<Lang, Timing>,
        files: BTreeMap<String, DumpFile>,
    }
    let mut out = BufWriter::new(io::stdout().lock());
    serde_json::to_writer(
        &mut out,
        &Dump {
            file_set: set,
            timings,
            files,
        },
    )?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}
