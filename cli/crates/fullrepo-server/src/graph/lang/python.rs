use super::*;

// The last token in each logical line and in its indented suite.
pub(super) fn suites(c: &Code<'_>) -> Vec<Option<(usize, usize)>> {
    let mut lines = Vec::new();
    let mut i = 0;
    while i < c.0.len() {
        let end = c.statement(i);
        let next = if c.at(end) == ";" { end + 1 } else { end };
        lines.push((i, next - 1));
        i = next;
    }
    let mut result = vec![None; c.0.len()];
    let mut stack = Vec::new();
    for (start, end) in lines.into_iter().rev() {
        let indent = c.0[start].indent;
        let mut suite = end;
        while let Some(&(next_indent, next_end)) = stack.last() {
            if next_indent <= indent {
                break;
            }
            suite = next_end;
            stack.pop();
        }
        stack.push((indent, suite));
        for entry in &mut result[start..=end] {
            *entry = Some((end, suite));
        }
    }
    result
}

pub(super) fn declaration(
    c: &Code<'_>,
    suites: &[Option<(usize, usize)>],
    i: usize,
    member: bool,
) -> Option<Declaration> {
    let kind = match c.at(i) {
        "def" if member => "method",
        "def" if c.0[i].indent > 0 => "method", // H2 marks indented defs as methods.
        "def" => "function",
        "class" => "class",
        _ => return None,
    };
    let name = c.name(i + 1)?;
    let (line_end, suite) = suites[i]?;
    let colon = c.until(i + 2, &[":", ";"]);
    if colon > line_end || c.at(colon) != ":" {
        return None;
    }
    let mut decl = Declaration::new(i + 1, kind, !name.starts_with('_'), Some(colon));
    decl.end = Some(if colon < line_end { line_end } else { suite });
    Some(decl)
}

pub(super) fn base_kind(
    c: &Code<'_>,
    start: usize,
    symbol: Option<&SymbolFact>,
) -> Option<RefKind> {
    let symbol = symbol.filter(|s| s.kind == "class")?;
    let mut i = start;
    while c.prev(i) == "," {
        i = i.checked_sub(2)?;
        c.name(i)?;
        while i >= 2 && c.prev(i) == "." && c.name(i - 2).is_some() {
            i -= 2;
        }
    }
    (c.prev(i) == "("
        && i >= 3
        && c.name(i - 2) == Some(symbol.name.as_str())
        && c.at(i - 3) == "class")
        .then_some(RefKind::Extends)
}

pub(super) fn imports(e: &mut Extraction<'_>, i: usize) -> Option<usize> {
    let c = &e.code;
    let mut j = i + 1;
    let mut imports = Vec::new();
    match c.at(i) {
        "import" => loop {
            let (spec, end) = c.path(j, ".")?;
            j = end;
            let alias = if c.at(j) == "as" {
                j += 2;
                Some(c.name(j - 1)?)
            } else {
                None
            };
            let names = vec![imported("*", alias)];
            imports.push((spec, names, false));
            if c.at(j) != "," {
                break;
            }
            j += 1;
        },
        "from" => {
            let mut spec = String::new();
            while matches!(c.at(j), "." | "...") {
                spec.push_str(c.at(j));
                j += 1;
            }
            if c.at(j) != "import" {
                let (module, end) = c.path(j, ".")?;
                spec.push_str(&module);
                j = end;
            }
            if spec.is_empty() || c.at(j) != "import" {
                return None;
            }
            j += 1;
            let mut names = Vec::new();
            let glob = c.at(j) == "*";
            if glob {
                j += 1;
            } else {
                let parens = c.at(j) == "(";
                let end = if parens {
                    let end = c.pair(j)?;
                    j += 1;
                    end
                } else {
                    usize::MAX
                };
                while j < end {
                    let name = c.name(j)?;
                    j += 1;
                    let alias = if c.at(j) == "as" {
                        j += 2;
                        Some(c.name(j - 1)?)
                    } else {
                        None
                    };
                    names.push(imported(name, alias));
                    if c.at(j) != "," {
                        break;
                    }
                    j += 1;
                }
                if parens {
                    if j != end {
                        return None;
                    }
                    j += 1;
                }
            }
            imports.push((spec, names, glob));
        }
        _ => return None,
    }
    for (spec, names, glob) in imports {
        e.import(i, spec, ImportKind::Module, names, glob);
    }
    Some(j)
}

fn probe(l: &mut Linker<'_>, base: &str) -> Option<String> {
    if base.is_empty() {
        return l.first(["__init__.py".into()]);
    }
    l.first([
        format!("{base}.py"),
        format!("{base}/__init__.py"),
        format!("{base}.pyi"),
    ])
}

pub(super) fn resolve(
    l: &mut Linker<'_>,
    path: &str,
    import: &ImportFact,
    bindings: &mut Vec<Binding>,
) -> ImportLink {
    let dots = import.spec.bytes().take_while(|&b| b == b'.').count();
    let module = import.spec[dots..].replace('.', "/");
    let mut roots = vec![String::new(), "src".into()];
    if dots != 0 {
        let Some(root) = ancestors(path).nth(dots - 1) else {
            return ImportLink::Unresolved;
        };
        if root.is_empty() {
            return ImportLink::Unresolved;
        }
        roots = vec![root.into()];
    } else {
        for config in l
            .view
            .config_paths()
            .iter()
            .filter(|p| matches!(p.rsplit('/').next(), Some("pyproject.toml" | "setup.py")))
        {
            l.exists(config);
            let root = dir(config).to_owned();
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    for root in roots {
        let Some(base) = join(&root, &module) else {
            continue;
        };
        let parent = if dots > 0 && module.is_empty() {
            join(&base, "__init__.py").filter(|p| l.exists(p))
        } else {
            probe(l, &base)
        };
        let mut paths: Vec<_> = parent.iter().cloned().collect();
        for name in &import.names {
            if name.name == "*" {
                if let Some(target) = &parent {
                    let local = name.alias.as_deref().unwrap_or(&import.spec);
                    bindings.push((local.into(), target.clone(), None));
                }
            } else {
                let sub = if parent
                    .as_ref()
                    .is_none_or(|p| p.ends_with("/__init__.py") || p == "__init__.py")
                {
                    join(&base, &name.name).and_then(|p| probe(l, &p))
                } else {
                    None
                };
                if let Some(sub) = sub {
                    bindings.push((bound(name).into(), sub.clone(), None));
                    paths.push(sub);
                } else if let Some(target) = &parent {
                    bindings.push((bound(name).into(), target.clone(), Some(name.name.clone())));
                }
            }
        }
        if !paths.is_empty() {
            return exact(paths, ImportLink::External);
        }
    }
    if dots > 0 {
        ImportLink::Unresolved
    } else {
        ImportLink::External
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multiline_signature_and_suite_end() {
        let f = extract(
            Lang::Python,
            "class A:\n    def _load(\n        self, item: Item,\n    ):\n        return '''two\nlines'''\n\n# comment\n\ndef outside(): pass",
        );
        assert_eq!(
            f.symbols
                .iter()
                .map(|s| (s.name.as_str(), s.line, s.end_line, s.container))
                .collect::<Vec<_>>(),
            [
                ("A", 1, 6, None),
                ("_load", 2, 6, Some(0)),
                ("outside", 10, 10, None),
            ]
        );
        assert!(!f.symbols[1].exported);
    }
}
