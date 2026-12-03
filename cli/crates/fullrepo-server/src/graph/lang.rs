//! Language analyzers (M1/M2 contract). Pure functions: no I/O, no database.
mod csharp;
mod js;
mod lexer;
mod php;
mod python;
mod rust;

use super::model::*;
use lexer::{Kind, Token};
use std::collections::{BTreeSet, HashSet};

struct Code<'a>(Vec<Token<'a>>);

impl<'a> Code<'a> {
    fn at(&self, i: usize) -> &'a str {
        self.0
            .get(i)
            .filter(|t| matches!(t.kind, Kind::Word | Kind::RawWord | Kind::Punct))
            .map_or("", |t| t.text)
    }

    fn prev(&self, i: usize) -> &'a str {
        i.checked_sub(1).map_or("", |j| self.at(j))
    }

    fn name(&self, i: usize) -> Option<&'a str> {
        let tok = self.0.get(i)?;
        if tok.kind == Kind::RawWord {
            return tok.text.strip_prefix("r#");
        }
        (tok.kind == Kind::Word && tok.text.chars().next().is_some_and(|c| !c.is_ascii_digit()))
            .then_some(tok.text)
    }

    fn literal(&self, i: usize) -> Option<&'a str> {
        let tok = self.0.get(i)?;
        (tok.kind == Kind::Literal).then_some(tok.text)
    }

    fn pair(&self, i: usize) -> Option<usize> {
        self.0.get(i)?.pair
    }

    fn next(&self, i: usize) -> usize {
        match self.at(i) {
            "(" | "[" | "{" => self.pair(i).map_or(i + 1, |end| end + 1),
            _ => i + 1,
        }
    }

    fn until(&self, start: usize, stop: &[&str]) -> usize {
        let mut i = start;
        while i < self.0.len() && !stop.contains(&self.at(i)) {
            i = self.next(i);
        }
        i
    }

    fn statement(&self, start: usize) -> usize {
        let mut i = start;
        let mut line = self.0[start].line;
        while i < self.0.len() && self.at(i) != ";" && self.0[i].line == line {
            i = self.next(i);
            line = self.0[i - 1].end_line;
        }
        i
    }

    fn path(&self, start: usize, sep: &str) -> Option<(String, usize)> {
        let mut path = self.name(start)?.to_owned();
        let mut i = start + 1;
        while self.at(i) == sep {
            let Some(name) = self.name(i + 1) else { break };
            path.push_str(sep);
            path.push_str(name);
            i += 2;
        }
        Some((path, i))
    }

    fn body(&self, start: usize) -> Option<usize> {
        let i = self.until(start, &["{", ";", "=>", "}", "="]);
        (self.at(i) == "{").then_some(i)
    }

    fn has_modifier(&self, i: usize, wanted: &[&str], modifiers: &[&str]) -> bool {
        let mut j = i;
        while let Some(prev) = j.checked_sub(1) {
            if wanted.contains(&self.at(prev)) {
                return true;
            }
            if !modifiers.contains(&self.at(prev)) {
                break;
            }
            j = prev;
        }
        false
    }
}

struct Declaration {
    name: usize,
    kind: &'static str,
    exported: bool,
    body: Option<usize>,
    end: Option<usize>,
}

impl Declaration {
    fn new(name: usize, kind: &'static str, exported: bool, body: Option<usize>) -> Self {
        Self {
            name,
            kind,
            exported,
            body,
            end: None,
        }
    }
}

#[derive(Clone, Copy)]
struct Scope {
    index: u32,
    end: usize,
    body: usize,
    methods: bool,
}

struct Extraction<'a> {
    code: Code<'a>,
    facts: BlobFacts,
    scopes: Vec<Scope>,
    declarations: HashSet<usize>,
    seen: HashSet<(String, Option<String>, RefKind, Option<u32>)>,
    in_symbol: Option<u32>,
}

fn push<T>(list: &mut Vec<T>, value: T, limit: usize, truncated: &mut bool) {
    if list.len() < limit {
        list.push(value);
    } else {
        *truncated = true;
    }
}

fn imported(name: &str, alias: Option<&str>) -> ImportedName {
    ImportedName {
        name: name.into(),
        alias: alias.map(str::to_owned),
    }
}

impl Extraction<'_> {
    fn import(
        &mut self,
        i: usize,
        spec: String,
        kind: ImportKind,
        names: Vec<ImportedName>,
        glob: bool,
    ) {
        push(
            &mut self.facts.imports,
            ImportFact {
                spec,
                kind,
                names,
                glob,
                line: self.code.0[i].line,
            },
            MAX_IMPORTS,
            &mut self.facts.truncated,
        );
    }

    fn dynamic(&mut self, i: usize, reason: &str) {
        push(
            &mut self.facts.dynamic,
            DynamicFact {
                line: self.code.0[i].line,
                reason: reason.into(),
            },
            MAX_DYNAMIC,
            &mut self.facts.truncated,
        );
    }

    fn reference(&mut self, i: usize, name: &str, qualifier: Option<String>, kind: RefKind) {
        let key = (name.to_owned(), qualifier.clone(), kind, self.in_symbol);
        if !self.seen.contains(&key) {
            if self.facts.refs.len() == MAX_REFS {
                self.facts.truncated = true;
                return;
            }
            self.seen.insert(key);
            self.facts.refs.push(RefFact {
                name: name.into(),
                qualifier,
                kind,
                line: self.code.0[i].line,
                in_symbol: self.in_symbol,
            });
        }
    }

    fn add_symbol(&mut self, i: usize, decl: Declaration, container: Option<u32>) {
        let Some(name) = self.code.name(decl.name) else {
            return;
        };
        self.declarations.insert(decl.name);
        if name.chars().count() > 255 || self.facts.symbols.len() == MAX_SYMBOLS {
            self.facts.truncated = true;
            return;
        }
        let line = self.code.0[i].line;
        let end = decl
            .end
            .or_else(|| decl.body.and_then(|body| self.code.pair(body)))
            .unwrap_or(i);
        let index = self.facts.symbols.len() as u32;
        self.facts.symbols.push(SymbolFact {
            name: if decl.kind == "impl" {
                format!("impl {name}")
            } else {
                name.into()
            },
            kind: if decl.kind == "impl" {
                "type"
            } else {
                decl.kind
            }
            .into(),
            line,
            end_line: self.code.0[end].end_line,
            exported: decl.exported,
            container,
        });
        self.scopes.push(Scope {
            index,
            end,
            body: decl.body.unwrap_or(end),
            methods: matches!(
                decl.kind,
                "class" | "struct" | "interface" | "trait" | "impl"
            ),
        });
    }
}

/// Extracts symbols with ranges, imports, references and dynamic markers from one blob.
pub fn extract(lang: Lang, content: &str) -> BlobFacts {
    let code = Code(lexer::lex(lang, content));
    let suites = if lang == Lang::Python {
        python::suites(&code)
    } else {
        Vec::new()
    };
    let mut e = Extraction {
        code,
        facts: BlobFacts::default(),
        scopes: Vec::new(),
        declarations: HashSet::new(),
        seen: HashSet::new(),
        in_symbol: None,
    };
    let mut i = 0;
    let mut dynamic_vars = HashSet::new();
    while i < e.code.0.len() {
        while e.scopes.last().is_some_and(|s| i > s.end) {
            e.scopes.pop();
        }
        let scope = e.scopes.last().copied();
        e.in_symbol = scope.map(|s| s.index);
        let member = scope.filter(|s| {
            s.methods
                && i > s.body
                && (lang == Lang::Python || e.code.0[i].depth == e.code.0[s.body].depth + 1)
        });
        let next = match lang {
            Lang::Php => php::imports(&mut e, i, member.is_some()),
            Lang::Js => js::imports(&mut e, i),
            Lang::Rust => rust::imports(&mut e, i),
            Lang::Python => python::imports(&mut e, i),
            Lang::Csharp => csharp::imports(&mut e, i),
        };
        if let Some(next) = next {
            i = next.max(i + 1);
            continue;
        }
        let decl = match lang {
            Lang::Php => php::declaration(&e.code, i, member.is_some()),
            Lang::Js => js::declaration(&e.code, i, member.is_some()),
            Lang::Rust => rust::declaration(&e.code, i, member.is_some()),
            Lang::Python => python::declaration(&e.code, &suites, i, member.is_some()),
            Lang::Csharp => csharp::declaration(&e.code, i, member.is_some()),
        };
        if let Some(decl) = decl {
            let container = if decl.kind == "method" {
                member.map(|s| s.index)
            } else {
                None
            };
            e.add_symbol(i, decl, container);
        }
        if lang == Lang::Csharp {
            csharp::track_dynamic(&e.code, i, e.in_symbol, &mut dynamic_vars);
        }
        references(&mut e, lang, i, &dynamic_vars);
        i += 1;
    }
    e.facts
}

fn qualifier(code: &Code<'_>, i: usize) -> Option<String> {
    let mut j = i;
    while j >= 2
        && matches!(code.prev(j), "." | "?." | "::" | "\\" | "->")
        && code.name(j - 2).is_some()
    {
        j -= 2;
    }
    if j == i {
        return match code.prev(i) {
            "\\" => Some("\\".into()),
            "." | "?." | "::" | "->" => Some(String::new()),
            _ => None,
        };
    }
    let mut result = String::new();
    if code.prev(j) == "\\" {
        result.push('\\');
    }
    for k in j..i - 1 {
        result.push_str(if code.at(k) == "?." { "." } else { code.at(k) });
    }
    if code.prev(i) == "::" && result.contains('\\') {
        result.push_str("::");
    }
    Some(match result.as_str() {
        "self" | "base" | "super" => result, // Rust self/super are module qualifiers.
        "$this" | "this" => "this".into(),
        _ => result,
    })
}

fn references(
    e: &mut Extraction<'_>,
    lang: Lang,
    i: usize,
    dynamic_vars: &HashSet<(Option<u32>, String)>,
) {
    let c = &e.code;
    if lang == Lang::Js
        && c.at(i) == "]"
        && (c.at(i + 1) == "(" || c.at(i + 1) == "?." && c.at(i + 2) == "(")
    {
        if c.pair(i).is_some_and(|open| {
            open.checked_sub(1).is_some_and(|prev| {
                c.name(prev).is_some() || matches!(c.at(prev), ")" | "]" | "?.")
            })
        }) {
            e.dynamic(i, "computed member call");
        }
        return;
    }
    let Some(name) = c.name(i) else { return };
    let previous = c.prev(i);
    let next = c.at(i + 1);
    let optional_call = lang == Lang::Js && next == "?." && c.at(i + 2) == "(";
    if !optional_call && matches!(next, "." | "\\" | "?.") || next == "::" && lang != Lang::Php {
        return;
    }
    let q = qualifier(c, i).map(|q| {
        if lang != Lang::Rust && matches!(q.as_str(), "base" | "super") {
            "self".into()
        } else {
            q
        }
    });
    let qualified_start = {
        let mut start = i;
        while start >= 2
            && matches!(c.prev(start), "." | "::" | "\\" | "->" | "?.")
            && c.name(start - 2).is_some()
        {
            start -= 2;
        }
        if c.prev(start) == "\\" {
            start -= 1;
        }
        start
    };
    if e.declarations.contains(&i)
        && !(lang == Lang::Rust && rust::impl_kind(c, qualified_start).is_some())
    {
        return;
    }
    let context = c.prev(qualified_start);
    let call = next == "(" || optional_call;
    if lang == Lang::Csharp
        && name == "GetMethod"
        && previous == "."
        && i >= 3
        && c.pair(i - 2).is_some_and(|open| c.prev(open) == "GetType")
    {
        return;
    }
    let dynamic = match lang {
        Lang::Php
            if (call && name.starts_with('$')) || (context == "new" && name.starts_with('$')) =>
        {
            Some("variable call")
        }
        Lang::Php
            if call
                && matches!(
                    name.to_ascii_lowercase().as_str(),
                    "call_user_func" | "call_user_func_array"
                ) =>
        {
            Some("call_user_func")
        }
        Lang::Python
            if call
                && q.is_none()
                && matches!(name, "getattr" | "setattr" | "eval" | "exec" | "__import__") =>
        {
            Some(name)
        }
        Lang::Python if call && q.as_deref() == Some("importlib") && name == "import_module" => {
            Some("importlib.import_module")
        }
        Lang::Csharp
            if call
                && (name == "CreateInstance"
                    && matches!(q.as_deref(), Some("Activator" | "System.Activator"))
                    || name == "GetType"
                        && c.at(i + 2) == ")"
                        && c.at(i + 3) == "."
                        && c.at(i + 4) == "GetMethod") =>
        {
            Some("reflection")
        }
        Lang::Csharp
            if call && {
                let receiver = q.as_deref().unwrap_or(name);
                dynamic_vars.contains(&(e.in_symbol, receiver.into()))
                    || dynamic_vars.contains(&(None, receiver.into()))
            } =>
        {
            Some("dynamic receiver")
        }
        _ => None,
    };
    if let Some(reason) = dynamic {
        e.dynamic(i, reason);
        return;
    }
    if matches!(
        name,
        "if" | "else"
            | "for"
            | "while"
            | "switch"
            | "catch"
            | "return"
            | "match"
            | "with"
            | "sizeof"
            | "typeof"
            | "new"
            | "function"
            | "fn"
            | "class"
            | "static"
            | "const"
            | "pub"
            | "async"
            | "await"
            | "yield"
            | "using"
            | "in"
            | "not"
            | "and"
            | "or"
            | "throw"
            | "nameof"
            | "lock"
            | "checked"
            | "unchecked"
            | "super"
            | "base"
    ) || match lang {
        Lang::Php => {
            name.starts_with('$')
                || matches!(
                    name,
                    "echo"
                        | "print"
                        | "isset"
                        | "empty"
                        | "array"
                        | "unset"
                        | "list"
                        | "int"
                        | "string"
                        | "void"
                        | "bool"
                        | "mixed"
                        | "null"
                )
        }
        Lang::Js => {
            matches!(
                name,
                "import"
                    | "require"
                    | "console"
                    | "string"
                    | "number"
                    | "boolean"
                    | "void"
                    | "any"
                    | "unknown"
                    | "undefined"
            ) || q.as_deref() == Some("console")
        }
        Lang::Rust => {
            matches!(
                name,
                "Some"
                    | "None"
                    | "Ok"
                    | "Err"
                    | "str"
                    | "bool"
                    | "Self"
                    | "u8"
                    | "u16"
                    | "u32"
                    | "u64"
                    | "i32"
                    | "usize"
            ) || previous == "!"
        }
        Lang::Python => matches!(
            name,
            "print"
                | "len"
                | "range"
                | "list"
                | "dict"
                | "str"
                | "int"
                | "float"
                | "bool"
                | "set"
                | "tuple"
                | "object"
                | "super"
        ),
        Lang::Csharp => {
            matches!(
                name,
                "string" | "int" | "void" | "bool" | "object" | "dynamic" | "var"
            )
        }
    } {
        return;
    }
    let relation = match lang {
        Lang::Csharp => csharp::base_kind(
            c,
            qualified_start,
            e.in_symbol
                .and_then(|index| e.facts.symbols.get(index as usize)),
        ),
        Lang::Php | Lang::Js => {
            let mut start = qualified_start;
            while c.prev(start) == "," {
                let Some(prev) = start.checked_sub(2) else {
                    break;
                };
                if c.name(prev).is_none() {
                    break;
                }
                start = prev;
                while start >= 2
                    && matches!(c.prev(start), "." | "\\")
                    && c.name(start - 2).is_some()
                {
                    start -= 2;
                }
                if c.prev(start) == "\\" {
                    start -= 1;
                }
            }
            match c.prev(start) {
                "extends" => Some(RefKind::Extends),
                "implements" => Some(RefKind::Implements),
                _ => None,
            }
        }
        Lang::Rust => rust::impl_kind(c, qualified_start),
        Lang::Python => python::base_kind(
            c,
            qualified_start,
            e.in_symbol
                .and_then(|index| e.facts.symbols.get(index as usize)),
        ),
    };
    let annotation = !call
        && match context {
            ":" => type_annotation(e, lang, qualified_start),
            "->" => matches!(lang, Lang::Rust | Lang::Python),
            "<" => {
                matches!(lang, Lang::Js | Lang::Rust | Lang::Csharp) && matches!(next, ">" | ",")
            }
            _ => false,
        };
    let kind = if let Some(kind) = relation {
        kind
    } else if context == "new" || annotation || lang == Lang::Php && next == "::" {
        RefKind::Type
    } else if call {
        RefKind::Call
    } else {
        return;
    };
    e.reference(i, name, q, kind);
}

// A colon can also introduce an object field value, ternary operand, label,
// named argument or dictionary entry. Only use declaration-shaped contexts.
fn type_annotation(e: &Extraction<'_>, lang: Lang, start: usize) -> bool {
    let c = &e.code;
    let Some(colon) = start.checked_sub(1) else {
        return false;
    };
    let Some(mut label) = colon.checked_sub(1) else {
        return false;
    };
    if c.at(label) == ")" {
        return matches!(lang, Lang::Php | Lang::Js) && c.pair(label).is_some();
    }
    if lang == Lang::Js && c.at(label) == "?" {
        let Some(prev) = label.checked_sub(1) else {
            return false;
        };
        label = prev;
    }
    if c.name(label).is_none() {
        return false;
    }
    let symbol = e
        .in_symbol
        .and_then(|index| e.facts.symbols.get(index as usize));
    match lang {
        Lang::Csharp | Lang::Php => false,
        Lang::Js | Lang::Rust
            if matches!(c.prev(label), "let" | "const" | "var" | "static" | "mut") =>
        {
            true
        }
        Lang::Js | Lang::Rust | Lang::Python => {
            let group = c.0[colon].enclosing;
            if group.is_some_and(|open| c.at(open) == "(") {
                let Some(symbol) = symbol else { return false };
                return matches!(symbol.kind.as_str(), "function" | "method")
                    && group.is_some_and(|open| {
                        c.0[open].line == symbol.line || c.prev(open) == symbol.name
                    })
                    && matches!(c.prev(label), "(" | "," | "mut");
            }
            if lang == Lang::Python {
                return group.is_none() && (label == 0 || c.0[label - 1].line < c.0[label].line);
            }
            e.scopes
                .last()
                .is_some_and(|scope| group == Some(scope.body))
                && symbol.is_some_and(|s| {
                    matches!(s.kind.as_str(), "struct" | "class" | "interface" | "type")
                })
        }
    }
}

fn dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn join(base: &str, path: &str) -> Option<String> {
    if path.starts_with('/') || path.contains(['\\', '\0']) {
        return None;
    }
    let mut parts = Vec::new();
    for part in base.split('/').chain(path.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// Directory of the nearest package manifest (Cargo.toml, package.json, composer.json, pyproject.toml), "" if none.
fn project_root(l: &mut Linker<'_>, path: &str) -> String {
    for base in ancestors(path) {
        for name in [
            "Cargo.toml",
            "package.json",
            "composer.json",
            "pyproject.toml",
        ] {
            if join(base, name).is_some_and(|manifest| l.exists(&manifest)) {
                return base.to_owned();
            }
        }
    }
    String::new()
}

fn ancestors(path: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(dir(path)), |d| (!d.is_empty()).then(|| dir(d)))
}

struct Linker<'a> {
    view: &'a dyn View,
    paths: BTreeSet<String>,
    names: BTreeSet<String>,
    scans: BTreeSet<String>,
}

impl<'a> Linker<'a> {
    fn exists(&mut self, path: &str) -> bool {
        self.paths.insert(path.into());
        self.view.exists(path)
    }

    /// Config files whose file name is one of `names`. The scan depends on which config files exist,
    /// not only on their content, so the names are recorded in `deps_scans`.
    fn config_files(&mut self, names: &[&str]) -> Vec<&'a str> {
        self.scans
            .extend(names.iter().map(|name| (*name).to_owned()));
        let view = self.view;
        view.config_paths()
            .iter()
            .map(String::as_str)
            .filter(|path| names.contains(&path.rsplit('/').next().unwrap_or(path)))
            .collect()
    }

    fn config(&mut self, path: &str) -> Option<&'a str> {
        self.paths.insert(path.into());
        self.view.config(path)
    }

    fn facts(&mut self, path: &str, lang: Lang) -> Option<&'a BlobFacts> {
        self.paths.insert(path.into());
        self.view
            .facts(path)
            .filter(|(actual, _)| *actual == lang)
            .map(|(_, facts)| facts)
    }

    fn first(&mut self, paths: impl IntoIterator<Item = String>) -> Option<String> {
        paths.into_iter().find(|p| self.exists(p))
    }

    fn namespace(&mut self, lang: Lang, namespace: &str, name: &str) -> Vec<(String, u32)> {
        // Register the name even if the namespace is currently missing.
        self.names.insert(name.into());
        let mut found = Vec::new();
        for path in self.view.namespace_files(lang, namespace) {
            found.extend(
                self.symbols(path, lang, name, None)
                    .into_iter()
                    .map(|symbol| (path.to_owned(), symbol)),
            );
        }
        found.sort();
        found.dedup();
        found
    }

    fn symbols(&mut self, path: &str, lang: Lang, name: &str, container: Option<u32>) -> Vec<u32> {
        self.facts(path, lang)
            .into_iter()
            .flat_map(|f| f.symbols.iter().enumerate())
            .filter(|(_, s)| {
                s.name == name
                    && s.container == container
                    && (lang != Lang::Js || container.is_some() || s.exported)
            })
            .map(|(i, _)| i as u32)
            .collect()
    }
}

fn exact(paths: Vec<String>, fallback: ImportLink) -> ImportLink {
    let mut seen = HashSet::new();
    let paths: Vec<_> = paths
        .into_iter()
        .filter(|p| seen.insert(p.clone()))
        .collect();
    if paths.is_empty() {
        fallback
    } else {
        ImportLink::Exact { paths }
    }
}

fn bound(name: &ImportedName) -> &str {
    name.alias.as_deref().unwrap_or(&name.name)
}

/// Resolves a file's imports and references against the commit `view`.
pub fn link(path: &str, lang: Lang, facts: &BlobFacts, view: &dyn View) -> FileLinks {
    let mut l = Linker {
        view,
        paths: BTreeSet::new(),
        names: BTreeSet::new(),
        scans: BTreeSet::new(),
    };
    let mut result = FileLinks::default();
    // Individual targets matter for grouped imports resolving to more than one file.
    let mut bindings = Vec::new();
    for import in &facts.imports {
        let mut targets = Vec::new();
        let status = match lang {
            Lang::Js => js::resolve(&mut l, path, import),
            Lang::Rust => rust::resolve(&mut l, path, import, &mut targets),
            Lang::Python => python::resolve(&mut l, path, import, &mut targets),
            Lang::Php => php::resolve(&mut l, path, import, &mut targets, &mut result.ambiguous),
            Lang::Csharp => csharp::resolve(&mut l, import, &mut targets, &mut result.ambiguous),
        };
        if let ImportLink::Exact { paths } = &status {
            for target in paths {
                result.edges.push(Edge {
                    from_symbol: None,
                    line: import.line,
                    kind: "import".into(),
                    to_path: target.clone(),
                    to_symbol: None,
                    confidence: Confidence::Exact,
                });
            }
        }
        bindings.push(targets);
        result.imports.push(status);
    }
    for reference in &facts.refs {
        link_reference(&mut l, path, lang, facts, reference, &bindings, &mut result);
    }
    result
        .edges
        .sort_by(|a, b| (a.line, &a.to_path, a.to_symbol).cmp(&(b.line, &b.to_path, b.to_symbol)));
    result.edges.dedup();
    result.deps_paths = l.paths.into_iter().collect();
    result.deps_names = l.names.into_iter().collect();
    result.deps_scans = l.scans.into_iter().collect();
    result
}

// (local binding, target path, exported name; None denotes a module object).
type Binding = (String, String, Option<String>);

fn link_reference(
    l: &mut Linker<'_>,
    path: &str,
    lang: Lang,
    facts: &BlobFacts,
    r: &RefFact,
    bindings: &[Vec<Binding>],
    result: &mut FileLinks,
) {
    let q = r.qualifier.as_deref();
    let self_receiver = q.is_some_and(|q| {
        matches!(q, "this" | "self")
            && (lang != Lang::Rust
                || q == "self"
                    && r.in_symbol
                        .and_then(|i| facts.symbols.get(i as usize))
                        .is_some_and(|s| s.kind == "method"))
    });
    let container = if self_receiver {
        r.in_symbol
            .and_then(|i| facts.symbols.get(i as usize))
            .and_then(|s| s.container)
    } else {
        q.and_then(|q| {
            facts.symbols.iter().position(|s| {
                s.name == q && matches!(s.kind.as_str(), "class" | "struct" | "trait" | "interface")
            })
        })
        .map(|i| i as u32)
    };
    if (q.is_none() || container.is_some())
        && facts
            .symbols
            .iter()
            .any(|s| s.name == r.name && s.container == container)
    {
        return;
    }
    let mut found = BTreeSet::new();
    let mut explicitly_bound = false;
    for ((import, status), bindings) in facts.imports.iter().zip(&result.imports).zip(bindings) {
        if let ImportLink::Exact { paths } = status {
            if matches!(lang, Lang::Python | Lang::Rust | Lang::Js)
                && facts.symbols.iter().any(|s| {
                    matches!(s.kind.as_str(), "function" | "method" | "class" | "module")
                        && s.line < import.line
                        && import.line <= s.end_line
                        && !(s.line <= r.line && r.line <= s.end_line)
                })
            {
                continue;
            }
            if lang == Lang::Csharp && q.is_none() {
                for (local, target, remote) in bindings {
                    if local.is_empty() {
                        append_symbols(l, &mut found, lang, target, &r.name, remote.as_deref());
                    }
                }
            }
            if import.glob
                && q.is_none()
                && lang != Lang::Js
                && (lang != Lang::Rust || bindings.is_empty())
            {
                for target in paths {
                    if lang != Lang::Python || !r.name.starts_with('_') {
                        append_symbols(l, &mut found, lang, target, &r.name, None);
                    }
                }
            }
            for (local, target, remote) in bindings {
                explicitly_bound |=
                    match_binding(l, &mut found, lang, r, local, target, remote.as_deref());
            }
            if bindings.is_empty() && paths.len() == 1 && lang == Lang::Js {
                for name in &import.names {
                    let remote =
                        (!matches!(name.name.as_str(), "*" | "self")).then_some(name.name.as_str());
                    explicitly_bound |=
                        match_binding(l, &mut found, lang, r, bound(name), &paths[0], remote);
                }
            }
        }
    }
    if found.is_empty() && !explicitly_bound {
        if let Some(q) = q {
            match lang {
                Lang::Rust
                    if !self_receiver
                        && (q.contains("::") || matches!(q, "crate" | "self" | "super")) =>
                {
                    if let Some((target, remaining)) = rust::module(l, path, q) {
                        if remaining.is_empty() {
                            append_symbols(l, &mut found, lang, &target, &r.name, None);
                        } else if remaining.len() == 1 {
                            append_symbols(
                                l,
                                &mut found,
                                lang,
                                &target,
                                &r.name,
                                Some(remaining[0]),
                            );
                        }
                    }
                }
                Lang::Php if q.contains('\\') => {
                    if let Some((qualified, _)) = q.rsplit_once("::") {
                        let qualified = qualified.trim_start_matches('\\');
                        if let Some((ns, owner)) = qualified.rsplit_once('\\') {
                            append_namespace_methods(l, &mut found, lang, ns, owner, &r.name);
                        }
                    } else {
                        let namespace = if let Some(absolute) = q.strip_prefix('\\') {
                            absolute.to_owned()
                        } else if let Some(base) = &facts.namespace {
                            format!("{base}\\{q}")
                        } else {
                            q.to_owned()
                        };
                        found.extend(l.namespace(lang, &namespace, &r.name));
                    }
                }
                Lang::Csharp if q.contains('.') => {
                    if r.kind != RefKind::Call {
                        found.extend(l.namespace(lang, q, &r.name));
                    }
                    if let Some((namespace, owner)) = q.rsplit_once('.') {
                        append_namespace_methods(l, &mut found, lang, namespace, owner, &r.name);
                    }
                }
                Lang::Php | Lang::Csharp
                    if !self_receiver && q.chars().next().is_some_and(char::is_uppercase) =>
                {
                    for ns in namespaces(facts, result) {
                        append_namespace_methods(l, &mut found, lang, ns, q, &r.name);
                    }
                }
                _ => {}
            }
        } else if matches!(lang, Lang::Php | Lang::Csharp) {
            for ns in namespaces(facts, result) {
                found.extend(l.namespace(lang, ns, &r.name));
            }
        }
    }
    let mut confidence = Confidence::Resolved;
    if found.is_empty() {
        // A name (or receiver) bound by an external/unresolved import is not ours to guess.
        let head = q.and_then(|q| q.split([':', '.', '\\']).find(|s| !s.is_empty()));
        if facts
            .imports
            .iter()
            .zip(&result.imports)
            .any(|(import, status)| {
                !matches!(status, ImportLink::Exact { .. })
                    && import
                        .names
                        .iter()
                        .any(|name| bound(name) == r.name || Some(bound(name)) == head)
            })
        {
            return;
        }
        confidence = Confidence::Candidate;
        // `x.f()` on a receiver of unknown type says nothing about which `f`: no guess at all.
        // A guess never crosses a project root either.
        if q.is_some_and(|q| !q.contains("::") && !q.contains('\\')) && !self_receiver {
            return;
        }
        l.names.insert(r.name.clone());
        let view = l.view;
        let root = project_root(l, path);
        for definition in view.definitions(lang, &r.name) {
            if definition.path == path || project_root(l, definition.path) != root {
                continue;
            }
            found.insert((definition.path.to_owned(), definition.symbol));
        }
    }
    if found.len() > 1 {
        result.ambiguous.push(Ambiguous {
            name: r.name.clone(),
            line: r.line,
            definitions: found.len() as u32,
        });
    } else if let Some((target, symbol)) = found.into_iter().next() {
        if target != path {
            result.edges.push(Edge {
                from_symbol: r.in_symbol,
                line: r.line,
                kind: match r.kind {
                    RefKind::Call => "call",
                    RefKind::Type => "type",
                    RefKind::Extends => "extends",
                    RefKind::Implements => "implements",
                }
                .into(),
                to_path: target,
                to_symbol: Some(symbol),
                confidence,
            });
        }
    }
}

fn namespaces<'a>(facts: &'a BlobFacts, result: &'a FileLinks) -> impl Iterator<Item = &'a str> {
    std::iter::once(facts.namespace.as_deref().unwrap_or("")).chain(
        result.imports.iter().filter_map(|status| match status {
            ImportLink::Namespace { namespace } => Some(namespace.as_str()),
            _ => None,
        }),
    )
}

fn match_binding(
    l: &mut Linker<'_>,
    found: &mut BTreeSet<(String, u32)>,
    lang: Lang,
    r: &RefFact,
    local: &str,
    target: &str,
    remote: Option<&str>,
) -> bool {
    match r.qualifier.as_deref() {
        Some(q) if !local.is_empty() && q == local => {
            append_symbols(l, found, lang, target, &r.name, remote)
        }
        Some(q)
            if lang == Lang::Rust
                && remote.is_none()
                && q.split_once("::").is_some_and(|(first, _)| first == local) =>
        {
            let mut target = target.to_owned();
            let mut parts = q.split("::").skip(1).peekable();
            while let Some(part) = parts.next() {
                if let Some(next) = rust::child(l, &target, part) {
                    target = next;
                } else {
                    if parts.peek().is_none() {
                        append_symbols(l, found, lang, &target, &r.name, Some(part));
                    }
                    return true;
                }
            }
            append_symbols(l, found, lang, &target, &r.name, None);
        }
        None if r.name == local => {
            if let Some(remote) = remote {
                append_symbols(l, found, lang, target, remote, None);
            }
        }
        _ => return false,
    }
    true
}

fn append_symbols(
    l: &mut Linker<'_>,
    found: &mut BTreeSet<(String, u32)>,
    lang: Lang,
    target: &str,
    name: &str,
    owner: Option<&str>,
) {
    if let Some(owner) = owner {
        let Some(facts) = l.facts(target, lang) else {
            return;
        };
        for (index, symbol) in facts.symbols.iter().enumerate() {
            let owner_type = symbol.name == owner
                && (lang != Lang::Js || symbol.exported)
                && matches!(
                    symbol.kind.as_str(),
                    "class" | "trait" | "struct" | "interface" | "enum"
                );
            let owner_impl = lang == Lang::Rust
                && symbol.kind == "type"
                && symbol.name.strip_prefix("impl ") == Some(owner);
            if owner_type || owner_impl {
                found.extend(
                    l.symbols(target, lang, name, Some(index as u32))
                        .into_iter()
                        .map(|i| (target.to_owned(), i)),
                );
            }
        }
    } else {
        found.extend(
            l.symbols(target, lang, name, None)
                .into_iter()
                .map(|i| (target.to_owned(), i)),
        );
    }
}

fn append_namespace_methods(
    l: &mut Linker<'_>,
    found: &mut BTreeSet<(String, u32)>,
    lang: Lang,
    namespace: &str,
    owner: &str,
    name: &str,
) {
    for (target, class) in l.namespace(lang, namespace, owner) {
        if l.facts(&target, lang).is_some_and(|f| {
            matches!(
                f.symbols[class as usize].kind.as_str(),
                "class" | "struct" | "interface" | "trait" | "enum"
            )
        }) {
            found.extend(
                l.symbols(&target, lang, name, Some(class))
                    .into_iter()
                    .map(|i| (target.clone(), i)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, fs, path::Path};

    #[derive(Default)]
    struct MemoryView {
        files: BTreeMap<String, (Lang, BlobFacts)>,
        configs: BTreeMap<String, String>,
        config_paths: Vec<String>,
    }

    impl View for MemoryView {
        fn exists(&self, path: &str) -> bool {
            self.files.contains_key(path) || self.configs.contains_key(path)
        }

        fn facts(&self, path: &str) -> Option<(Lang, &BlobFacts)> {
            self.files.get(path).map(|(lang, facts)| (*lang, facts))
        }

        fn config(&self, path: &str) -> Option<&str> {
            self.configs.get(path).map(String::as_str)
        }

        fn config_paths(&self) -> &[String] {
            &self.config_paths
        }

        fn definitions(&self, lang: Lang, name: &str) -> Vec<Definition<'_>> {
            self.files
                .iter()
                .filter(|(_, (actual, _))| *actual == lang)
                .flat_map(|(path, (_, facts))| {
                    facts
                        .symbols
                        .iter()
                        .enumerate()
                        .filter_map(move |(i, symbol)| {
                            (symbol.name == name).then_some(Definition {
                                path,
                                symbol: i as u32,
                                namespace: facts.namespace.as_deref(),
                            })
                        })
                })
                .collect()
        }

        fn namespace_files(&self, lang: Lang, namespace: &str) -> Vec<&str> {
            self.files
                .iter()
                .filter(|(_, (actual, facts))| {
                    *actual == lang && facts.namespace.as_deref().unwrap_or("") == namespace
                })
                .map(|(path, _)| path.as_str())
                .collect()
        }
    }

    fn load(root: &Path, dir: &Path, view: &mut MemoryView) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                load(root, &path, view);
            } else if path.file_name().unwrap() != "expected.json" {
                let key = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned();
                let text = fs::read_to_string(&path).unwrap();
                if let Some(lang) = Lang::from_path(&key) {
                    view.files.insert(key, (lang, extract(lang, &text)));
                } else {
                    view.configs.insert(key, text);
                }
            }
        }
    }

    fn golden(lang: Lang) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/graph")
            .join(lang.as_str());
        let mut view = MemoryView::default();
        load(&root, &root, &mut view);
        view.config_paths = view.configs.keys().cloned().collect();
        let actual: BTreeMap<_, _> = view
            .files
            .iter()
            .map(|(path, (lang, facts))| {
                (
                    path,
                    serde_json::json!({"extract": facts, "link": link(path, *lang, facts, &view)}),
                )
            })
            .collect();
        let actual = serde_json::to_value(actual).unwrap();
        if std::env::var_os("GRAPH_BLESS").is_some() {
            let text = serde_json::to_string_pretty(&actual).unwrap() + "\n";
            fs::write(root.join("expected.json"), text).unwrap();
        }
        let expected: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(root.join("expected.json")).unwrap()).unwrap();
        assert_eq!(actual, expected, "{}", lang.as_str());
    }

    #[test]
    fn golden_php() {
        golden(Lang::Php);
    }
    #[test]
    fn golden_js() {
        golden(Lang::Js);
    }
    #[test]
    fn golden_rust() {
        golden(Lang::Rust);
    }
    #[test]
    fn golden_python() {
        golden(Lang::Python);
    }
    #[test]
    fn golden_csharp() {
        golden(Lang::Csharp);
    }

    #[test]
    fn random_bytes_and_every_fixture_prefix() {
        let mut state = 0x160e_2e7bu32;
        let view = MemoryView::default();
        for (lang, path, source) in [
            (
                Lang::Php,
                "public/run.php",
                include_str!("../../tests/fixtures/graph/php/public/run.php"),
            ),
            (
                Lang::Js,
                "src/main.ts",
                include_str!("../../tests/fixtures/graph/js/src/main.ts"),
            ),
            (
                Lang::Rust,
                "app/src/main.rs",
                include_str!("../../tests/fixtures/graph/rust/app/src/main.rs"),
            ),
            (
                Lang::Python,
                "src/sample/main.py",
                include_str!("../../tests/fixtures/graph/python/src/sample/main.py"),
            ),
            (
                Lang::Csharp,
                "App/Program.cs",
                include_str!("../../tests/fixtures/graph/csharp/App/Program.cs"),
            ),
        ] {
            for end in 0..=source.len() {
                let input = String::from_utf8_lossy(&source.as_bytes()[..end]);
                let facts = extract(lang, &input);
                link(path, lang, &facts, &view);
            }
            for len in 0..256 {
                let bytes: Vec<_> = (0..len)
                    .map(|_| {
                        state ^= state << 13;
                        state ^= state >> 17;
                        state ^= state << 5;
                        state as u8
                    })
                    .collect();
                let input = String::from_utf8_lossy(&bytes);
                let input = if lang == Lang::Php {
                    format!("<?php {input}").into()
                } else {
                    input
                };
                let facts = extract(lang, &input);
                assert_eq!(facts, extract(lang, &input));
                link(path, lang, &facts, &view);
            }
        }
    }

    #[test]
    fn value_positions_do_not_become_type_references() {
        let f = extract(
            Lang::Js,
            "import { T } from './types';
export const apply = (arg: T) => { return {value: T}; };",
        );
        assert_eq!(f.refs.len(), 1, "{:?}", f.refs);
        assert_eq!(
            (f.refs[0].name.as_str(), f.refs[0].kind),
            ("T", RefKind::Type)
        );
    }

    #[test]
    fn limits_mark_truncated() {
        let js = (0..MAX_IMPORTS + 1)
            .map(|n| format!("import './{n}';\n"))
            .collect::<String>();
        let facts = extract(Lang::Js, &js);
        assert_eq!(facts.imports.len(), MAX_IMPORTS);
        assert!(facts.truncated);
        let php = format!("<?php\n{}", "$fn();\n".repeat(MAX_DYNAMIC + 1));
        let facts = extract(Lang::Php, &php);
        assert_eq!(facts.dynamic.len(), MAX_DYNAMIC);
        assert!(facts.truncated);
        let rust = (0..MAX_SYMBOLS + 1)
            .map(|n| format!("fn f{n}() {{}}\n"))
            .collect::<String>();
        let facts = extract(Lang::Rust, &rust);
        assert_eq!(facts.symbols.len(), MAX_SYMBOLS);
        assert!(facts.truncated);
        let py = (0..MAX_REFS + 1)
            .map(|n| format!("call{n}()\n"))
            .collect::<String>();
        let facts = extract(Lang::Python, &py);
        assert_eq!(facts.refs.len(), MAX_REFS);
        assert!(facts.truncated);
    }

    #[test]
    fn externally_bound_names_get_no_candidate() {
        let mut view = MemoryView::default();
        view.files.insert(
            "hooks.ts".into(),
            (Lang::Js, extract(Lang::Js, "export function useState() {}")),
        );
        let facts = extract(
            Lang::Js,
            "import { useState } from 'react';\nimport * as R from 'react';\nuseState();\nR.useState();",
        );
        let links = link("main.ts", Lang::Js, &facts, &view);
        assert!(links.edges.is_empty(), "{:?}", links.edges);
    }

    #[test]
    fn ambiguous_names_and_variable_receivers() {
        let mut view = MemoryView::default();
        view.files.insert(
            "a.ts".into(),
            (
                Lang::Js,
                extract(
                    Lang::Js,
                    "export function duplicate() {}\nexport function paint() {}",
                ),
            ),
        );
        view.files.insert(
            "b.ts".into(),
            (
                Lang::Js,
                extract(Lang::Js, "export function duplicate() {}"),
            ),
        );
        let facts = extract(
            Lang::Js,
            "import { paint } from './a';\nobj.paint();\npaint();\nduplicate();",
        );
        let links = link("main.ts", Lang::Js, &facts, &view);
        assert_eq!(
            links.ambiguous,
            vec![Ambiguous {
                name: "duplicate".into(),
                line: 4,
                definitions: 2
            }]
        );
        assert_eq!(
            links.edges.iter().map(|e| e.confidence).collect::<Vec<_>>(),
            // `obj.paint()`: unknown receiver, no guess.
            [Confidence::Exact, Confidence::Resolved]
        );
        for path in ["a", "a.ts", "package.json"] {
            assert!(links.deps_paths.iter().any(|d| d == path), "{path}");
        }
        assert_eq!(links.deps_names, ["duplicate"]);
    }
}
