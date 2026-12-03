use super::*;

pub(super) fn imports(e: &mut Extraction<'_>, i: usize) -> Option<usize> {
    let c = &e.code;
    match c.at(i) {
        "namespace" => {
            let (name, end) = c.path(i + 1, ".")?;
            if !matches!(c.at(end), ";" | "{") {
                return None;
            }
            if e.facts.namespace.is_none() {
                e.facts.namespace = Some(name);
            }
            Some(end)
        }
        "using" if e.in_symbol.is_none() => {
            let mut start = i + 1;
            let is_static = c.at(start) == "static";
            if is_static {
                start += 1;
            }
            let alias = if c.at(start + 1) == "=" {
                let alias = c.name(start)?;
                start += 2;
                Some(alias)
            } else {
                None
            };
            if c.at(start) == "global" && c.at(start + 1) == "::" {
                start += 2;
            }
            let (path, end) = c.path(start, ".")?;
            if c.at(end) != ";" {
                return None;
            }
            let (spec, names) = if is_static || alias.is_some() {
                let (namespace, name) = path.rsplit_once('.').unwrap_or(("", path.as_str()));
                (namespace.into(), vec![imported(name, alias)])
            } else {
                (path, Vec::new())
            };
            e.import(i, spec, ImportKind::Namespace, names, false);
            Some(end + 1)
        }
        _ => None,
    }
}

const MODIFIERS: &[&str] = &[
    "public",
    "private",
    "protected",
    "internal",
    "abstract",
    "static",
    "sealed",
    "override",
    "virtual",
    "async",
    "partial",
    "extern",
    "unsafe",
    "new",
    "readonly",
];

pub(super) fn declaration(c: &Code<'_>, i: usize, member: bool) -> Option<Declaration> {
    let kind = match c.at(i) {
        "class" => "class",
        "interface" => "interface",
        "struct" => "struct",
        "enum" => "enum",
        "record" if !matches!(c.at(i + 1), "class" | "struct") => "class",
        _ => {
            if !member || c.name(i).is_none() || i == 0 || !matches!(c.at(i + 1), "(" | "<") {
                return None;
            }
            let previous = c.prev(i);
            if (c.name(i - 1).is_none() && !matches!(previous, ">" | "]" | "?"))
                || matches!(
                    previous,
                    "new"
                        | "return"
                        | "throw"
                        | "await"
                        | "case"
                        | "yield"
                        | "using"
                        | "if"
                        | "else"
                )
            {
                return None;
            }
            let args = if c.at(i + 1) == "<" {
                c.until(i + 2, &[">", "{", "}", ";"]) + 1
            } else {
                i + 1
            };
            if c.at(args) != "(" {
                return None;
            }
            let close = c.pair(args)?;
            let mut tail = close + 1;
            if matches!(c.at(tail), "where" | ":") {
                tail = c.until(tail + 1, &["{", ";", "=>", "}"]);
            }
            if !matches!(c.at(tail), "{" | ";" | "=>") {
                return None;
            }
            let mut start = i - 1;
            while let Some(prev) = start.checked_sub(1) {
                if matches!(c.at(prev), ";" | "{" | "}" | "=" | "=>")
                    || c.0[prev].depth != c.0[i].depth
                {
                    break;
                }
                if c.at(prev) == "]" && c.0[prev].line != c.0[i].line {
                    break;
                }
                start = prev;
            }
            if matches!(c.prev(start), "=" | "=>") {
                return None;
            }
            let exported = !(start..i).any(|k| matches!(c.at(k), "private" | "protected"));
            let mut decl =
                Declaration::new(i, "method", exported, (c.at(tail) == "{").then_some(tail));
            if c.at(tail) == "=>" {
                let end = c.until(tail + 1, &[";", "}"]);
                if c.at(end) == ";" {
                    decl.end = Some(end);
                }
            }
            return Some(decl);
        }
    };
    let exported = !member || !c.has_modifier(i, &["private", "protected"], MODIFIERS);
    Some(Declaration::new(i + 1, kind, exported, c.body(i + 2)))
}

pub(super) fn base_kind(
    c: &Code<'_>,
    start: usize,
    symbol: Option<&SymbolFact>,
) -> Option<RefKind> {
    let symbol = symbol.filter(|s| matches!(s.kind.as_str(), "class" | "interface" | "struct"))?;
    let mut i = start;
    while c.prev(i) == "," {
        i = i.checked_sub(2)?;
        while i >= 2 && c.prev(i) == "." {
            i -= 2;
        }
    }
    if c.prev(i) != ":" || i < 2 || c.at(i - 2) != symbol.name {
        return None;
    }
    let (_, end) = c.path(start, ".")?;
    let name = c.at(end - 1);
    Some(
        if name
            .strip_prefix('I')
            .and_then(|s| s.chars().next())
            .is_some_and(char::is_uppercase)
        {
            RefKind::Implements
        } else {
            RefKind::Extends
        },
    )
}

pub(super) fn track_dynamic(
    c: &Code<'_>,
    i: usize,
    scope: Option<u32>,
    variables: &mut HashSet<(Option<u32>, String)>,
) {
    if c.at(i) == "dynamic" {
        if let Some(name) = c
            .name(i + 1)
            .filter(|_| matches!(c.at(i + 2), "=" | ";" | "," | ")"))
        {
            variables.insert((scope, name.into()));
        }
    }
}

pub(super) fn resolve(
    l: &mut Linker<'_>,
    import: &ImportFact,
    bindings: &mut Vec<Binding>,
    ambiguous: &mut Vec<Ambiguous>,
) -> ImportLink {
    if import.names.is_empty() {
        let paths = l.view.namespace_files(Lang::Csharp, &import.spec);
        if paths.is_empty() {
            return ImportLink::External;
        }
        l.paths.extend(paths.into_iter().map(str::to_owned));
        return ImportLink::Namespace {
            namespace: import.spec.clone(),
        };
    }
    let mut paths = Vec::new();
    let mut multiple = false;
    for name in &import.names {
        if let Some(target) =
            php::namespace_target(l, Lang::Csharp, import, name, ambiguous, &mut multiple)
        {
            bindings.push((
                name.alias.clone().unwrap_or_default(),
                target.clone(),
                Some(name.name.clone()),
            ));
            paths.push(target);
        }
    }
    exact(
        paths,
        if multiple {
            ImportLink::Unresolved
        } else {
            ImportLink::External
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_inheritance_and_reflection() {
        let f = extract(
            Lang::Csharp,
            "namespace A;\ninterface IRun { void Run(); }\nclass X : Base, IRun {\nprotected void Run(dynamic obj) {\n obj.Run(); Activator.CreateInstance(t); obj.GetType().GetMethod(\"Run\");\n}\n}",
        );
        assert_eq!(
            (
                f.symbols[1].line,
                f.symbols[1].end_line,
                f.symbols[1].container
            ),
            (2, 2, Some(0))
        );
        assert!(!f.symbols[3].exported);
        assert_eq!(f.dynamic.len(), 3, "{:?}", f.dynamic);
        assert!(f
            .refs
            .iter()
            .any(|r| r.name == "Base" && r.kind == RefKind::Extends));
        assert!(f
            .refs
            .iter()
            .any(|r| r.name == "IRun" && r.kind == RefKind::Implements));
    }
}
