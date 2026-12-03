use super::*;
use serde_json::Value;

pub(super) fn imports(e: &mut Extraction<'_>, i: usize) -> Option<usize> {
    let c = &e.code;
    let keyword = c.at(i);
    if !matches!(keyword, "import" | "export" | "require") || matches!(c.prev(i), "." | "?.") {
        return None;
    }
    let start = i + 1;
    if c.at(start) == "(" && keyword != "export" {
        let end = c.pair(start);
        if let Some(spec) = c.literal(start + 1).filter(|_| end == Some(start + 2)) {
            let spec = spec.into();
            let mut names = Vec::new();
            if keyword == "require"
                && c.prev(i) == "="
                && i >= 3
                && matches!(c.at(i - 3), "const" | "let" | "var")
            {
                if let Some(alias) = c.name(i - 2) {
                    names.push(imported("*", Some(alias)));
                }
            }
            e.import(i, spec, ImportKind::Module, names, false);
        } else {
            e.dynamic(
                i,
                if keyword == "import" {
                    "import(expr)"
                } else {
                    "require(expr)"
                },
            );
        }
        return Some(start);
    }
    if keyword == "require" || c.at(start) == "." || c.0[i].depth != 0 {
        return None;
    }
    if keyword == "import" {
        if let Some(spec) = c.literal(start) {
            e.import(i, spec.into(), ImportKind::Module, Vec::new(), false);
            return Some(start + 1);
        }
    }
    let mut j = start;
    let mut names = Vec::new();
    let mut glob = false;
    if c.at(j) == "type" && !matches!(c.at(j + 1), "from" | ",") {
        j += 1;
    }
    if keyword == "import" && c.name(j).is_some() {
        names.push(imported("default", c.name(j)));
        j += 1;
        if c.at(j) == "," {
            j += 1;
        }
    }
    match c.at(j) {
        "*" => {
            glob = keyword == "export";
            j += 1;
            if c.at(j) == "as" {
                let alias = c.name(j + 1)?;
                if keyword == "import" {
                    names.push(imported("*", Some(alias)));
                }
                j += 2;
            }
        }
        "{" => {
            let end = c.pair(j)?;
            j += 1;
            while j < end {
                if c.at(j) == "type" && !matches!(c.at(j + 1), "," | "}" | "as") {
                    j += 1;
                }
                let name = c.name(j)?;
                j += 1;
                let alias = if c.at(j) == "as" {
                    j += 2;
                    Some(c.name(j - 1)?)
                } else {
                    None
                };
                // `export { a as b } from` binds nothing locally but tells which module defines `b`.
                names.push(imported(name, alias));
                if j < end && c.at(j) != "," {
                    return None;
                }
                j += 1;
            }
            j = end + 1;
        }
        _ if names.is_empty() => return None,
        _ => {}
    }
    if c.at(j) != "from" {
        return None;
    }
    let spec = c.literal(j + 1)?;
    e.import(i, spec.into(), ImportKind::Module, names, glob);
    Some(j + 2)
}

const MODIFIERS: &[&str] = &[
    "default",
    "abstract",
    "async",
    "static",
    "public",
    "private",
    "protected",
    "readonly",
    "override",
    "declare",
    "get",
    "set",
    "*",
];

pub(super) fn declaration(c: &Code<'_>, i: usize, member: bool) -> Option<Declaration> {
    let exported = c.has_modifier(i, &["export"], MODIFIERS);
    let mut name = i + 1;
    let kind = match c.at(i) {
        "function" => {
            if c.at(name) == "*" {
                name += 1;
            }
            c.name(name)?;
            let args = c.until(name + 1, &["(", ";", "{", "}"]);
            if c.at(args) != "(" {
                return None;
            }
            return Some(Declaration::new(
                name,
                "function",
                exported,
                c.pair(args).and_then(|end| function_body(c, end + 1)),
            ));
        }
        "class" => "class",
        "interface" => "interface",
        "enum" => "enum",
        "type" if c.name(name).is_some() && matches!(c.at(name + 1), "=" | "<") => "type",
        "const" if c.name(name).is_some() && c.at(name) != "enum" => {
            let equals = c.until(name + 1, &["=", ";", "}", ","]);
            if c.at(equals) != "=" {
                return None;
            }
            let mut start = equals + 1;
            if c.at(start) == "async" {
                start += 1;
            }
            let end = if c.at(start) == "(" {
                c.pair(start).map(|end| end + 1)
            } else {
                c.name(start).map(|_| start + 1)
            };
            if let Some(end) = end {
                let arrow = if c.at(end) == ":" {
                    c.until(end + 1, &["=>", ";", "}", "="])
                } else {
                    end
                };
                if c.at(arrow) == "=>" {
                    let body = (c.at(arrow + 1) == "{").then_some(arrow + 1);
                    let mut decl = Declaration::new(name, "function", exported, body);
                    if body.is_none() && arrow + 1 < c.0.len() {
                        decl.end = Some(c.statement(arrow + 1).saturating_sub(1));
                    }
                    return Some(decl);
                }
            }
            if exported {
                return Some(Declaration::new(name, "const", true, None));
            }
            return None;
        }
        _ if member && c.name(i).is_some() && matches!(c.at(i + 1), "(" | "<" | "?") => {
            if matches!(c.prev(i), "=" | "." | "?." | "=>" | "return" | "new") {
                return None;
            }
            let mut args = i + 1;
            if c.at(args) == "?" {
                args += 1;
            }
            if c.at(args) == "<" {
                args = c.until(args + 1, &[">", ";", "{", "}"]) + 1;
            }
            if c.at(args) != "(" {
                return None;
            }
            let tail = c.pair(args)? + 1;
            let body = function_body(c, tail);
            if body.is_none() && !matches!(c.at(tail), ";" | ":" | "}") {
                return None;
            }
            return Some(Declaration::new(i, "method", exported, body));
        }
        _ => return None,
    };
    let body = if kind == "type" {
        let equals = c.until(name + 1, &["=", ";", "}"]);
        (c.at(equals) == "=" && c.at(equals + 1) == "{").then_some(equals + 1)
    } else {
        c.body(name + 1)
    };
    Some(Declaration::new(name, kind, exported, body))
}

fn function_body(c: &Code<'_>, tail: usize) -> Option<usize> {
    if c.at(tail) == ":" {
        // An object return type is followed by the actual body, if any.
        if c.at(tail + 1) == "{" {
            return c
                .pair(tail + 1)
                .and_then(|end| (c.at(end + 1) == "{").then_some(end + 1));
        }
        return c.body(tail + 1);
    }
    (c.at(tail) == "{").then_some(tail)
}

/// Marks the symbol named by `export default function F`, `export default class C`, `export default F;`
/// or `export { F as default }`. An anonymous or computed default export marks nothing.
pub(super) fn mark_default_export(e: &mut Extraction<'_>) {
    let c = &e.code;
    let mut name = None;
    for i in 0..c.0.len() {
        if c.at(i) != "export" || c.0[i].depth != 0 || matches!(c.prev(i), "." | "?.") {
            continue;
        }
        if c.at(i + 1) == "default" {
            let mut j = i + 2;
            while matches!(c.at(j), "async" | "abstract") {
                j += 1;
            }
            if matches!(c.at(j), "function" | "class") {
                j += 1 + usize::from(c.at(j + 1) == "*");
                name = c.name(j).or(name);
            } else if c.name(j).is_some()
                && c.0.get(j + 1).is_none_or(|next| {
                    next.text == ";"
                        || next.line > c.0[j].end_line && !matches!(next.text, "(" | ".")
                })
            {
                name = c.name(j);
            }
        } else if c.at(i + 1) == "{" {
            let Some(close) = c.pair(i + 1) else { continue };
            if c.at(close + 1) == "from" {
                continue;
            }
            for j in i + 2..close {
                if c.at(j + 1) == "as" && c.at(j + 2) == "default" {
                    name = c.name(j).or(name);
                }
            }
        }
    }
    let Some(name) = name else { return };
    if let Some(symbol) = e
        .facts
        .symbols
        .iter_mut()
        .find(|s| s.name == name && s.container.is_none())
    {
        symbol.default_export = true;
    }
}

const EXTENSIONS: &[&str] = &["ts", "tsx", "d.ts", "js", "jsx", "mjs", "cjs", "mts", "cts"];

fn probe(l: &mut Linker<'_>, path: &str) -> Option<String> {
    if let Some(stem) = path.strip_suffix(".js") {
        if let Some(found) = l.first([format!("{stem}.ts")]) {
            return Some(found);
        }
    }
    l.first(
        std::iter::once(path.to_owned())
            .chain(EXTENSIONS.iter().map(|ext| format!("{path}.{ext}")))
            .chain(EXTENSIONS.iter().map(|ext| {
                format!("{path}/index.{ext}")
                    .trim_start_matches('/')
                    .to_owned()
            })),
    )
}

// Remove JSONC comments and trailing commas while respecting quoted strings.
pub(super) fn jsonc(raw: &str) -> Option<Value> {
    let b = raw.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut quoted = false;
    let mut comma = None;
    let mut i = 0;
    while i < b.len() {
        let ch = b[i];
        if quoted {
            out.push(ch);
            if ch == b'\\' && i + 1 < b.len() {
                i += 1;
                out.push(b[i]);
            } else if ch == b'"' {
                quoted = false;
            }
        } else if b[i..].starts_with(b"//") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            out.push(b' ');
            continue;
        } else if b[i..].starts_with(b"/*") {
            i += 2;
            while i + 1 < b.len() && &b[i..i + 2] != b"*/" {
                i += 1;
            }
            i = (i + 2).min(b.len());
            out.push(b' ');
            continue;
        } else {
            if matches!(ch, b'}' | b']') {
                if let Some(index) = comma {
                    out[index] = b' ';
                }
            }
            if !ch.is_ascii_whitespace() {
                comma = (ch == b',').then_some(out.len());
            }
            quoted = ch == b'"';
            out.push(ch);
        }
        i += 1;
    }
    serde_json::from_slice(&out).ok()
}

fn configured(l: &mut Linker<'_>, path: &str, spec: &str) -> Option<String> {
    for root in ancestors(path) {
        for file in ["tsconfig.json", "jsconfig.json"] {
            let config = join(root, file)?;
            let Some(raw) = l.config(&config) else {
                continue;
            };
            let current = jsonc(raw)?;
            let parent = current["extends"]
                .as_str()
                .and_then(|s| join(root, s))
                .and_then(|p| {
                    let data = l.config(&p).or_else(|| {
                        (!p.ends_with(".json"))
                            .then(|| l.config(&format!("{p}.json")))
                            .flatten()
                    })?;
                    Some((dir(&p).to_owned(), jsonc(data)?))
                });
            let own = &current["compilerOptions"];
            let inherited = parent
                .as_ref()
                .map(|(p, v)| (p.as_str(), &v["compilerOptions"]));
            let base_url = own["baseUrl"]
                .as_str()
                .and_then(|base| join(root, base))
                .or_else(|| {
                    let (p, options) = inherited?;
                    join(p, options["baseUrl"].as_str()?)
                });
            let (paths_root, paths) = if let Some(paths) = own["paths"].as_object() {
                (root, Some(paths))
            } else if let Some((p, options)) = inherited {
                (p, options["paths"].as_object())
            } else {
                (root, None)
            };
            if let Some(paths) = paths {
                let mut patterns: Vec<_> = paths
                    .iter()
                    .filter_map(|(pattern, values)| {
                        if pattern == spec {
                            return Some((true, pattern.len(), pattern.as_str(), "", values));
                        }
                        let (prefix, suffix) = pattern.split_once('*')?;
                        if suffix.contains('*') {
                            return None;
                        }
                        let matched = spec.strip_prefix(prefix)?.strip_suffix(suffix)?;
                        Some((false, prefix.len(), pattern.as_str(), matched, values))
                    })
                    .collect();
                patterns.sort_by(|a, b| (b.0, b.1, a.2).cmp(&(a.0, a.1, b.2)));
                if let Some((_, _, _, capture, targets)) = patterns.first() {
                    for target in targets
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                    {
                        if let Some(found) = join(
                            base_url.as_deref().unwrap_or(paths_root),
                            &target.replace('*', capture),
                        )
                        .and_then(|target| probe(l, &target))
                        {
                            return Some(found);
                        }
                    }
                }
            }
            return base_url
                .and_then(|base| join(&base, spec))
                .and_then(|p| probe(l, &p));
        }
    }
    None
}

pub(super) fn resolve(l: &mut Linker<'_>, path: &str, import: &ImportFact) -> ImportLink {
    let spec = &import.spec;
    if spec.contains(['\\', '\0']) {
        return ImportLink::Unresolved;
    }
    if spec.starts_with("./") || spec.starts_with("../") || spec == "." || spec == ".." {
        return exact(
            join(dir(path), spec)
                .and_then(|target| probe(l, &target))
                .into_iter()
                .collect(),
            ImportLink::Unresolved,
        );
    }
    if let Some(target) = configured(l, path, spec) {
        return exact(vec![target], ImportLink::External);
    }
    let mut segments = spec.splitn(if spec.starts_with('@') { 3 } else { 2 }, '/');
    let first = segments.next().unwrap_or(spec);
    let package = if first.starts_with('@') {
        let Some(scope) = segments.next() else {
            return ImportLink::External;
        };
        format!("{first}/{scope}")
    } else {
        first.to_owned()
    };
    let subpath = segments.next();
    let mut packages = Vec::new();
    for config in l.config_files(&["package.json"]) {
        let Some(value) = l.config(config).and_then(jsonc) else {
            continue;
        };
        if value["name"].as_str() == Some(&package) {
            packages.push((dir(config), value));
        }
    }
    if let [(root, package)] = packages.as_slice() {
        let choices: Vec<&str> = if let Some(subpath) = subpath {
            vec![subpath]
        } else {
            ["source", "module", "main"]
                .into_iter()
                .filter_map(|key| package[key].as_str())
                .chain(["src/index", "index"])
                .collect()
        };
        for entry in choices {
            if let Some(target) = join(root, entry).and_then(|target| probe(l, &target)) {
                return exact(vec![target], ImportLink::External);
            }
        }
    }
    ImportLink::External
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_and_dynamic_forms() {
        let f = extract(
            Lang::Js,
            r#"
            // import "fake";
            const text = "require('fake')";
            import type { A as B } from "types";
            import("literal");
            require("literal");
            require("a" + variable);
            import(variable);
            obj[variable]();
        "#,
        );
        assert_eq!(
            f.imports
                .iter()
                .map(|i| i.spec.as_str())
                .collect::<Vec<_>>(),
            ["types", "literal", "literal"]
        );
        assert_eq!(f.imports[0].names, [imported("A", Some("B"))]);
        assert_eq!(f.dynamic.len(), 3);
    }
}
