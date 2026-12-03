use super::*;
use std::{
    cell::RefCell,
    collections::HashMap,
    hash::{Hash, Hasher},
    rc::Rc,
};
use toml::Value;

fn use_tree(c: &Code<'_>, mut i: usize, end: usize) -> Option<Vec<(String, ImportedName, bool)>> {
    let mut prefix: Vec<&str> = Vec::new();
    let mut groups = Vec::new();
    let mut out = Vec::new();
    let mut rooted = false;
    if c.at(i) == "::" {
        i += 1;
        rooted = true;
    }
    while i < end {
        match c.at(i) {
            "{" => {
                groups.push(prefix.len());
                i += 1;
            }
            "}" if !groups.is_empty() => {
                groups.pop();
                prefix.truncate(groups.last().copied().unwrap_or(0));
                i += 1;
            }
            "," if !groups.is_empty() => {
                i += 1;
            }
            _ => {
                let name = if c.at(i) == "*" { "*" } else { c.name(i)? };
                i += 1;
                if c.at(i) == "::" {
                    prefix.push(name);
                    i += 1;
                    continue;
                }
                let alias = if c.at(i) == "as" {
                    i += 2;
                    Some(c.name(i - 1)?)
                } else {
                    None
                };
                if i != end && !matches!(c.at(i), "," | "}") {
                    return None;
                }
                let mut spec = prefix.join("::");
                if rooted && !spec.is_empty() {
                    spec.insert_str(0, "::");
                }
                out.push((spec, imported(name, alias), name == "*"));
                if out.len() > MAX_IMPORTS {
                    return Some(out);
                }
                prefix.truncate(groups.last().copied().unwrap_or(0));
            }
        }
    }
    groups.is_empty().then_some(out)
}

pub(super) fn imports(e: &mut Extraction<'_>, i: usize) -> Option<usize> {
    let c = &e.code;
    if c.at(i) == "#" && c.at(i + 1) == "[" {
        return c.pair(i + 1).map(|end| end + 1);
    }
    if c.at(i) == "!" && matches!(c.at(i + 1), "(" | "{" | "[") {
        return c.pair(i + 1).map(|end| end + 1);
    }
    if c.at(i) == "!" && c.name(i + 1).is_some() && c.at(i + 2) == "{" {
        return c.pair(i + 2).map(|end| end + 1);
    }
    match c.at(i) {
        "use" => {
            let end = c.until(i + 1, &[";", "}"]);
            if c.at(end) != ";" {
                return None;
            }
            let leaves = use_tree(c, i + 1, end)?;
            for (spec, name, glob) in leaves {
                e.import(i, spec, ImportKind::Module, vec![name], glob);
            }
            Some(end + 1)
        }
        "mod" if c.at(i + 2) == ";" => {
            let name = c.name(i + 1)?;
            let mut start = i;
            if c.prev(start) == ")" {
                start = c.pair(start - 1)?;
            }
            if c.prev(start) == "pub" {
                start -= 1;
            }
            let mut explicit = None;
            while c.prev(start) == "]" {
                let attr = c.pair(start - 1)?;
                if c.prev(attr) != "#" {
                    break;
                }
                if c.at(attr + 1) == "path" && c.at(attr + 2) == "=" && attr + 4 == start - 1 {
                    explicit = c.literal(attr + 3);
                    if explicit.is_none() {
                        return Some(i + 3);
                    }
                    break;
                }
                start = attr - 1;
            }
            let decl = declaration(c, i, false)?;
            let spec = explicit.unwrap_or(name).to_owned();
            e.add_symbol(i, decl, None);
            e.import(
                i,
                spec,
                ImportKind::ModDecl,
                vec![imported(name, None)],
                false,
            );
            Some(i + 3)
        }
        "extern" if c.at(i + 1) == "crate" => {
            let name = c.name(i + 2)?;
            let alias = if c.at(i + 3) == "as" {
                Some(c.name(i + 4)?)
            } else {
                None
            };
            let end = if alias.is_some() { i + 5 } else { i + 3 };
            if c.at(end) != ";" {
                return None;
            }
            e.import(
                i,
                name.into(),
                ImportKind::Module,
                vec![imported("self", Some(alias.unwrap_or(name)))],
                false,
            );
            Some(end + 1)
        }
        _ => None,
    }
}

fn implementation(c: &Code<'_>, i: usize) -> Option<(usize, Option<usize>, usize)> {
    if c.at(i) != "impl" || matches!(c.prev(i), "->" | ":" | "=" | "+" | "(" | ",") {
        return None;
    }
    let mut first = i + 1;
    if c.at(first) == "<" {
        first = c.until(first + 1, &[">", "{", ";", "}"]) + 1;
    }
    c.name(first)?;
    let end = c.until(first, &["{", ";", "}"]);
    if c.at(end) != "{" {
        return None;
    }
    let separator = c.until(first, &["for", "{", "where"]);
    let for_type = (c.at(separator) == "for").then_some(separator + 1);
    Some((first, for_type, end))
}

pub(super) fn declaration(c: &Code<'_>, i: usize, member: bool) -> Option<Declaration> {
    let mut name = i + 1;
    let kind = match c.at(i) {
        "fn" if member => "method",
        "fn" => "function",
        "struct" => "struct",
        "trait" => "trait",
        "enum" => "enum",
        "type" => "type",
        "const" if !matches!(c.at(name), "fn" | "unsafe" | "async" | "extern") => "const",
        "static" if c.prev(i) != "'" => {
            if c.at(name) == "mut" {
                name += 1;
            }
            "const"
        }
        "mod" => "module",
        "impl" => {
            let (first, for_type, body) = implementation(c, i)?;
            let start = for_type.unwrap_or(first);
            let (_, end) = c.path(start, "::")?;
            return Some(Declaration::new(end - 1, "impl", false, Some(body)));
        }
        _ => return None,
    };
    c.name(name)?;
    let mut start = i;
    while let Some(prev) = start.checked_sub(1) {
        if matches!(c.at(prev), "const" | "unsafe" | "async" | "extern")
            || c.literal(prev).is_some() && c.prev(prev) == "extern"
        {
            start = prev;
        } else {
            break;
        }
    }
    let exported = c.prev(start) == "pub"
        || c.prev(start) == ")" && c.pair(start - 1).is_some_and(|open| c.prev(open) == "pub");
    let body = if matches!(kind, "const" | "type") {
        None
    } else {
        c.body(name + 1)
    };
    Some(Declaration::new(name, kind, exported, body))
}

pub(super) fn impl_kind(c: &Code<'_>, start: usize) -> Option<RefKind> {
    let mut i = start;
    while let Some(prev) = i.checked_sub(1) {
        match c.at(prev) {
            "impl" => {
                let (first, for_type, _) = implementation(c, prev)?;
                return if for_type == Some(start) {
                    Some(RefKind::Type)
                } else if first == start && for_type.is_some() {
                    Some(RefKind::Implements)
                } else if first == start {
                    Some(RefKind::Type)
                } else {
                    None
                };
            }
            ";" | "{" | "}" | "(" | "=" | ":" => break,
            _ => i = prev,
        }
    }
    None
}

thread_local! {
    // Parsing is far more expensive than hashing: linking looks manifests up once per reference.
    static MANIFESTS: RefCell<HashMap<u64, Option<Rc<Value>>>> = RefCell::default();
}

fn manifest(l: &mut Linker<'_>, config: &str) -> Option<Rc<Value>> {
    let text = l.config(config)?;
    let mut hasher = std::hash::DefaultHasher::new();
    text.hash(&mut hasher);
    let key = hasher.finish();
    MANIFESTS.with_borrow_mut(|cache| {
        if cache.len() >= 1024 && !cache.contains_key(&key) {
            cache.clear();
        }
        cache
            .entry(key)
            .or_insert_with(|| text.parse().ok().map(Rc::new))
            .clone()
    })
}

fn roots(l: &mut Linker<'_>, dir: &str, data: Option<&Value>) -> Vec<String> {
    let mut paths = Vec::new();
    let lib = data
        .and_then(|d| d.get("lib"))
        .and_then(|lib| lib.get("path"))
        .and_then(Value::as_str)
        .unwrap_or("src/lib.rs");
    if let Some(p) = join(dir, lib).filter(|p| l.exists(p)) {
        paths.push(p);
    }
    if let Some(bins) = data.and_then(|d| d.get("bin")).and_then(Value::as_array) {
        for bin in bins {
            if let Some(p) = bin
                .get("path")
                .and_then(Value::as_str)
                .and_then(|p| join(dir, p))
                .filter(|p| l.exists(p))
            {
                paths.push(p);
            }
        }
    }
    if let Some(p) = join(dir, "src/main.rs").filter(|p| l.exists(p)) {
        paths.push(p);
    }
    paths.sort();
    paths.dedup();
    paths
}

fn crate_root(l: &mut Linker<'_>, path: &str) -> Option<String> {
    // Cargo auto-targets: every file directly in tests/, examples/, benches/ or src/bin/ is its own crate root.
    let parent = dir(path);
    for target in ["tests", "examples", "benches", "src/bin"] {
        let base = if parent == target {
            Some("")
        } else {
            parent
                .strip_suffix(target)
                .and_then(|b| b.strip_suffix('/'))
        };
        if let Some(manifest) = base.and_then(|base| join(base, "Cargo.toml")) {
            if l.exists(&manifest) {
                return Some(path.to_owned());
            }
        }
    }
    for base in ancestors(path) {
        let config = join(base, "Cargo.toml")?;
        let data = manifest(l, &config);
        let roots = roots(l, base, data.as_deref());
        if let Some(root) = roots.iter().find(|r| *r == path) {
            return Some(root.clone());
        }
        if let [root] = roots.as_slice() {
            return Some(root.clone());
        }
        // Several targets (e.g. two [[bin]]s): the file belongs to the one whose `mod` declares its top module.
        let mut declaring = Vec::new();
        for root in &roots {
            let base = dir(root);
            let Some(rest) = (if base.is_empty() {
                Some(path)
            } else {
                path.strip_prefix(base).and_then(|r| r.strip_prefix('/'))
            }) else {
                continue;
            };
            let top = rest.split('/').next().unwrap_or(rest);
            let top = top.strip_suffix(".rs").unwrap_or(top);
            if l.facts(root, Lang::Rust).is_some_and(|f| {
                f.imports
                    .iter()
                    .any(|i| i.kind == ImportKind::ModDecl && i.spec == top)
            }) {
                declaring.push(root);
            }
        }
        if let [root] = declaring.as_slice() {
            return Some((*root).clone());
        }
        if !roots.is_empty() || data.as_ref().is_some_and(|d| d.get("package").is_some()) {
            return None;
        }
    }
    None
}

fn workspace_root(l: &mut Linker<'_>, name: &str) -> Option<String> {
    if matches!(name, "std" | "core" | "alloc") {
        return None;
    }
    let mut matches = Vec::new();
    for config in l.config_files(&["Cargo.toml"]) {
        let Some(data) = manifest(l, config) else {
            continue;
        };
        if data
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            .is_some_and(|n| n.replace('-', "_") == name)
        {
            let crate_roots = roots(l, dir(config), Some(&*data));
            if let Some(root) = crate_roots.first() {
                matches.push(root.clone());
            }
        }
    }
    if matches.len() == 1 {
        matches.pop()
    } else {
        None
    }
}

fn module_dir(path: &str) -> Option<String> {
    let name = path.rsplit('/').next()?;
    if matches!(name, "mod.rs" | "lib.rs" | "main.rs") {
        return Some(dir(path).into());
    }
    join(dir(path), name.strip_suffix(".rs")?)
}

fn module_base(l: &mut Linker<'_>, path: &str) -> Option<String> {
    if !matches!(
        path.rsplit('/').next(),
        Some("lib.rs" | "main.rs" | "mod.rs")
    ) && crate_root(l, path).as_deref() == Some(path)
    {
        Some(dir(path).into())
    } else {
        module_dir(path)
    }
}

pub(super) fn child(l: &mut Linker<'_>, path: &str, name: &str) -> Option<String> {
    if let Some(spec) = l.facts(path, Lang::Rust).and_then(|f| {
        f.imports.iter().find(|i| {
            i.kind == ImportKind::ModDecl && i.names.first().is_some_and(|n| n.name == name)
        })
    }) {
        return mod_path(l, path, spec);
    }
    let base = module_base(l, path)?;
    let stem = join(&base, name)?;
    l.first([format!("{stem}.rs"), format!("{stem}/mod.rs")])
}

fn mod_path(l: &mut Linker<'_>, path: &str, import: &ImportFact) -> Option<String> {
    if import
        .names
        .first()
        .is_some_and(|name| name.name == import.spec)
    {
        let stem = join(&module_base(l, path)?, &import.spec)?;
        l.first([format!("{stem}.rs"), format!("{stem}/mod.rs")])
    } else {
        join(dir(path), &import.spec).filter(|p| l.exists(p))
    }
}

fn parent(l: &mut Linker<'_>, current: &str, root: &str) -> Option<String> {
    if current == root {
        return None;
    }
    let base = dir(current);
    if base == dir(root) || current.ends_with("/mod.rs") && dir(base) == dir(root) {
        return Some(root.into());
    }
    let stem = if current.ends_with("/mod.rs") {
        dir(base)
    } else {
        base
    };
    if stem.is_empty() {
        return None;
    }
    l.first([format!("{stem}.rs"), format!("{stem}/mod.rs")])
}

pub(super) fn module<'a>(
    l: &mut Linker<'_>,
    path: &str,
    spec: &'a str,
) -> Option<(String, Vec<&'a str>)> {
    let mut parts = spec.trim_start_matches("::").split("::").peekable();
    let first = parts.next()?;
    let mut target = match first {
        "crate" => crate_root(l, path)?,
        "self" => path.into(),
        "super" => {
            let root = crate_root(l, path)?;
            let mut parent_path = parent(l, path, &root)?;
            while parts.next_if_eq(&"super").is_some() {
                parent_path = parent(l, &parent_path, &root)?;
            }
            parent_path
        }
        // Uniform paths: a module declared in this file (`mod common; use common::*;`) comes
        // before a crate of the same name.
        _ => match l.facts(path, Lang::Rust).and_then(|f| {
            f.imports.iter().find(|i| {
                i.kind == ImportKind::ModDecl && i.names.first().is_some_and(|n| n.name == first)
            })
        }) {
            Some(declared) => mod_path(l, path, declared)?,
            None => workspace_root(l, first)?,
        },
    };
    while let Some(&name) = parts.peek() {
        if let Some(next) = child(l, &target, name) {
            target = next;
        } else if l.facts(&target, Lang::Rust).is_some_and(|f| {
            f.symbols
                .iter()
                .any(|s| s.name == name && s.kind == "module")
        }) {
            // An inline `mod name { .. }`: its items are in the same file.
        } else if let Some(next) = reexported_module(l, &target, name) {
            target = next;
        } else {
            break;
        }
        parts.next();
    }
    Some((target, parts.collect()))
}

/// The file of a module that `path` re-exports as `name` (`pub use crate::sink::sinks;`).
fn reexported_module(l: &mut Linker<'_>, path: &str, name: &str) -> Option<String> {
    if l.hops >= super::REEXPORT_DEPTH {
        return None;
    }
    let facts = l.facts(path, Lang::Rust)?;
    let import = facts.imports.iter().find(|i| {
        i.kind == ImportKind::Module
            && !i.glob
            && i.names.first().is_some_and(|n| local_name(i, n) == name)
    })?;
    l.hops += 1;
    let mut bindings = Vec::new();
    resolve(l, path, import, &mut bindings);
    l.hops -= 1;
    let (_, target, remote) = bindings.into_iter().find(|(local, _, _)| local == name)?;
    match remote {
        None => Some(target),
        // The re-exported item is an inline module of that file.
        Some(remote) => l
            .facts(&target, Lang::Rust)
            .is_some_and(|f| {
                f.symbols
                    .iter()
                    .any(|s| s.name == remote && s.kind == "module")
            })
            .then_some(target),
    }
}

pub(super) fn resolve(
    l: &mut Linker<'_>,
    path: &str,
    import: &ImportFact,
    bindings: &mut Vec<Binding>,
) -> ImportLink {
    let name = import.names.first();
    if import.kind == ImportKind::ModDecl {
        let target = mod_path(l, path, import);
        if let (Some(target), Some(name)) = (&target, name) {
            bindings.push((bound(name).into(), target.clone(), None));
        }
        return exact(target.into_iter().collect(), ImportLink::Unresolved);
    }
    let spec = if import.spec.is_empty() {
        name.map_or("", |n| n.name.as_str())
    } else {
        &import.spec
    };
    let local = matches!(spec.split("::").next(), Some("crate" | "self" | "super"));
    let fallback = if local {
        ImportLink::Unresolved
    } else {
        ImportLink::External
    };
    let Some((mut target, rest)) = module(l, path, spec) else {
        return fallback;
    };
    if !rest.is_empty() {
        if import.glob {
            return fallback;
        }
        // The name is bound by this import even if the rest of the path (an item, a re-exported
        // crate alias) is not a file: no other definition is guessed for it.
        if let Some(name) = name.filter(|n| n.name != "self") {
            bindings.push((bound(name).into(), target.clone(), Some(name.name.clone())));
        }
        return exact(vec![target], fallback);
    }
    if let Some(name) = name {
        let local = if name.name == "self" && name.alias.is_none() {
            spec.rsplit("::").next().unwrap_or(spec)
        } else {
            bound(name)
        };
        if name.name == "self" || import.spec.is_empty() {
            bindings.push((local.into(), target.clone(), None));
        } else if !import.glob {
            let remote = if let Some(child) = child(l, &target, &name.name) {
                target = child;
                None
            } else {
                Some(name.name.clone())
            };
            bindings.push((local.into(), target.clone(), remote));
        }
    }
    exact(vec![target], fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_nested_use_and_skips_macro_input() {
        let f = extract(
            Lang::Rust,
            "
            use crate::a::{b, c::{d as e, self}, *};
            pub(in crate::a) fn go() { render!(hidden()); }
        ",
        );
        let leaves: Vec<_> = f
            .imports
            .iter()
            .map(|i| {
                (
                    i.spec.as_str(),
                    i.names[0].name.as_str(),
                    i.names[0].alias.as_deref(),
                    i.glob,
                )
            })
            .collect();
        assert_eq!(
            leaves,
            [
                ("crate::a", "b", None, false),
                ("crate::a::c", "d", Some("e"), false),
                ("crate::a::c", "self", None, false),
                ("crate::a", "*", None, true),
            ]
        );
        assert!(f.symbols[0].exported);
        assert!(f.refs.is_empty(), "{:?}", f.refs);
        assert!(f.dynamic.is_empty());
    }

    #[test]
    fn impl_and_trait_methods_own_their_references() {
        let f = extract(
            Lang::Rust,
            "trait T { fn run(); }\nimpl T for Work {\n fn run() { helper(); }\n}",
        );
        assert_eq!(f.symbols[1].container, Some(0));
        assert_eq!(f.symbols[3].container, Some(2));
        assert_eq!(f.symbols[2].end_line, 4);
        assert!(f
            .refs
            .iter()
            .any(|r| r.kind == RefKind::Implements && r.name == "T"));
        assert!(f
            .refs
            .iter()
            .any(|r| r.kind == RefKind::Type && r.name == "Work"));
        assert!(f
            .refs
            .iter()
            .any(|r| r.name == "helper" && r.in_symbol == Some(3)));
    }
}
