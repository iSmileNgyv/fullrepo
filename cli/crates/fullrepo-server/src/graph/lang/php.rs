use super::*;
use serde_json::Value;

pub(super) fn imports(e: &mut Extraction<'_>, i: usize, member: bool) -> Option<usize> {
    let c = &e.code;
    match c.at(i).to_ascii_lowercase().as_str() {
        "namespace" => {
            let (name, end) = c.path(i + 1, "\\")?;
            if !matches!(c.at(end), ";" | "{") {
                return None;
            }
            if e.facts.namespace.is_none() {
                e.facts.namespace = Some(name);
            }
            Some(end)
        }
        "use" if !member && c.at(i + 1) != "(" && e.in_symbol.is_none() => {
            let end = c.until(i + 1, &[";", "}"]);
            if c.at(end) != ";" {
                return None;
            }
            let mut j = i + 1;
            let mut leaves = Vec::new();
            while j < end {
                if matches!(c.at(j), "function" | "const") {
                    j += 1;
                }
                if c.at(j) == "\\" {
                    j += 1;
                }
                let (prefix, after) = c.path(j, "\\")?;
                j = after;
                if c.at(j) == "\\" && c.at(j + 1) == "{" {
                    let close = c.pair(j + 1)?;
                    j += 2;
                    let mut names = Vec::new();
                    while j < close {
                        if matches!(c.at(j), "function" | "const") {
                            j += 1;
                        }
                        let (path, after) = c.path(j, "\\")?;
                        j = after;
                        let alias = alias(c, &mut j)?;
                        if let Some((ns, name)) = path.rsplit_once('\\') {
                            leaves.push((format!("{prefix}\\{ns}"), vec![imported(name, alias)]));
                        } else {
                            names.push(imported(&path, alias));
                        }
                        if j == close {
                            break;
                        }
                        if c.at(j) != "," {
                            return None;
                        }
                        j += 1;
                    }
                    if !names.is_empty() {
                        leaves.push((prefix, names));
                    }
                    j = close + 1;
                } else {
                    let (namespace, name) =
                        prefix.rsplit_once('\\').unwrap_or(("", prefix.as_str()));
                    leaves.push((namespace.into(), vec![imported(name, alias(c, &mut j)?)]));
                }
                if j == end {
                    break;
                }
                if c.at(j) != "," {
                    return None;
                }
                j += 1;
            }
            for (spec, names) in leaves {
                e.import(i, spec, ImportKind::Namespace, names, false);
            }
            Some(end + 1)
        }
        // `use SoftDeletes, Searchable;` inside a class body: the class takes over the traits' members.
        "use" if member => {
            let end = c.until(i + 1, &[";", "{", "}"]);
            let next = if c.at(end) == "{" {
                c.pair(end).map_or(end, |close| close + 1)
            } else {
                end + 1
            };
            let traits: Vec<_> = (i + 1..end)
                .filter(|&j| matches!(c.at(j + 1), "," | ";" | "{"))
                .filter_map(|j| Some((j, c.name(j)?, qualifier(c, j))))
                .collect();
            for (j, name, qualifier) in traits {
                e.reference(j, name, qualifier, RefKind::Extends);
            }
            Some(next)
        }
        "require" | "require_once" | "include" | "include_once" => {
            let mut start = i + 1;
            let end = if c.at(start) == "(" {
                let end = c.pair(start);
                start += 1;
                end
            } else {
                Some(c.until(start, &[";", "}", ",", ")"]))
            };
            let spec = end.and_then(|end| {
                if end == start + 1 {
                    c.literal(start).map(str::to_owned)
                } else if end == start + 3
                    && c.at(start).eq_ignore_ascii_case("__DIR__")
                    && c.at(start + 1) == "."
                {
                    c.literal(start + 2)
                        .filter(|p| p.starts_with('/'))
                        .map(|p| format!(".{p}"))
                } else {
                    None
                }
            });
            if let Some(spec) = spec {
                e.import(i, spec, ImportKind::Include, Vec::new(), false);
            } else {
                e.dynamic(i, "include(expr)");
            }
            Some(i + 1)
        }
        _ => None,
    }
}

fn alias<'a>(c: &Code<'a>, j: &mut usize) -> Option<Option<&'a str>> {
    if c.at(*j) == "as" {
        *j += 2;
        Some(Some(c.name(*j - 1)?))
    } else {
        Some(None)
    }
}

pub(super) fn declaration(c: &Code<'_>, i: usize, member: bool) -> Option<Declaration> {
    let mut name = i + 1;
    let kind = match c.at(i).to_ascii_lowercase().as_str() {
        "function" => {
            if c.at(name) == "&" {
                name += 1;
            }
            if c.at(name + 1) != "(" {
                return None;
            }
            if member {
                "method"
            } else {
                "function"
            }
        }
        "class" if !matches!(c.prev(i), "::" | "new") => "class",
        "interface" => "interface",
        "trait" => "trait",
        "enum" => "enum",
        "const" if c.at(name + 1) == "=" => "const",
        _ => return None,
    };
    let exported = !c.has_modifier(
        i,
        &["private", "protected"],
        &["final", "abstract", "static", "readonly", "public"],
    );
    Some(Declaration::new(name, kind, exported, c.body(name + 1)))
}

fn composer(l: &mut Linker<'_>, path: &str, qualified: &str) -> Option<String> {
    for root in ancestors(path) {
        let config = join(root, "composer.json")?;
        let Some(raw) = l.config(&config) else {
            continue;
        };
        let data: Value = serde_json::from_str(raw).ok()?;
        let mut mappings = Vec::new();
        for section in ["autoload", "autoload-dev"] {
            if let Some(psr4) = data[section]["psr-4"].as_object() {
                mappings.extend(psr4.iter().filter_map(|(prefix, dirs)| {
                    Some((prefix.len(), qualified.strip_prefix(prefix)?, dirs))
                }));
            }
        }
        mappings.sort_by_key(|(length, _, _)| std::cmp::Reverse(*length));
        for (_, rest, dirs) in mappings {
            let name = format!("{}.php", rest.replace('\\', "/"));
            for base in dirs.as_str().into_iter().chain(
                dirs.as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            ) {
                if let Some(target) = join(root, base)
                    .and_then(|base| join(&base, &name))
                    .filter(|p| l.exists(p))
                {
                    return Some(target);
                }
            }
        }
        break;
    }
    None
}

pub(super) fn resolve(
    l: &mut Linker<'_>,
    path: &str,
    import: &ImportFact,
    bindings: &mut Vec<Binding>,
    ambiguous: &mut Vec<Ambiguous>,
) -> ImportLink {
    if import.kind == ImportKind::Include {
        let relative = import.spec.starts_with("./") || import.spec.starts_with("../");
        let path = join(dir(path), &import.spec)
            .filter(|p| l.exists(p))
            .or_else(|| {
                (!relative)
                    .then(|| join("", &import.spec).filter(|p| l.exists(p)))
                    .flatten()
            });
        return exact(path.into_iter().collect(), ImportLink::Unresolved);
    }
    let mut paths = Vec::new();
    let mut multiple = false;
    for name in &import.names {
        let qualified = if import.spec.is_empty() {
            name.name.clone()
        } else {
            format!("{}\\{}", import.spec, name.name)
        };
        let target = composer(l, path, &qualified)
            .or_else(|| namespace_target(l, Lang::Php, import, name, ambiguous, &mut multiple));
        if let Some(target) = target {
            bindings.push((bound(name).into(), target.clone(), Some(name.name.clone())));
            paths.push(target);
        }
    }
    if multiple {
        ImportLink::Unresolved
    } else {
        exact(paths, ImportLink::External)
    }
}

pub(super) fn namespace_target(
    l: &mut Linker<'_>,
    lang: Lang,
    import: &ImportFact,
    name: &ImportedName,
    ambiguous: &mut Vec<Ambiguous>,
    multiple: &mut bool,
) -> Option<String> {
    let paths: BTreeSet<_> = l
        .namespace(lang, &import.spec, &name.name)
        .into_iter()
        .filter(|(path, index)| {
            !matches!(lang, Lang::Csharp | Lang::Java)
                || l.facts(path, lang).is_some_and(|f| {
                    matches!(
                        f.symbols[*index as usize].kind.as_str(),
                        "class" | "interface" | "struct" | "enum"
                    )
                })
        })
        .map(|(path, _)| path)
        .collect();
    if paths.len() > 1 {
        *multiple = true;
        ambiguous.push(Ambiguous {
            name: bound(name).into(),
            line: import.line,
            definitions: paths.len() as u32,
        });
        None
    } else {
        paths.into_iter().next()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn include_only_static_paths_and_grouped_imports() {
        let f = extract(
            Lang::Php,
            r#"<?php
            use A\B\{C, D as E};
            include __DIR__ . "/ok.php";
            include "dir/" . $var;
            include "$var.php";
            include("./ok.php");
            $obj->$fn();
            new $name();
        "#,
        );
        assert_eq!(
            f.imports
                .iter()
                .map(|i| i.spec.as_str())
                .collect::<Vec<_>>(),
            [r"A\B", "./ok.php", "./ok.php"]
        );
        assert_eq!(
            f.imports[0].names,
            [imported("C", None), imported("D", Some("E"))]
        );
        assert_eq!(f.dynamic.len(), 4);
    }
}
