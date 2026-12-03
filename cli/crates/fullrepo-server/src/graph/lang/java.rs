use super::*;

/// `package a.b;` is the file's namespace. `import a.b.C;` binds `C`, `import a.b.*;` opens a package,
/// `import static a.b.C.m;` / `import static a.b.C.*;` bind members of class `C` (spec `a.b.C`).
pub(super) fn imports(e: &mut Extraction<'_>, i: usize) -> Option<usize> {
    let c = &e.code;
    if e.in_symbol.is_some() || c.0[i].depth != 0 || matches!(c.prev(i), "." | "@") {
        return None;
    }
    match c.at(i) {
        "package" => {
            let (name, end) = c.path(i + 1, ".")?;
            if c.at(end) != ";" {
                return None;
            }
            if e.facts.namespace.is_none() {
                e.facts.namespace = Some(name);
            }
            Some(end + 1)
        }
        "import" => {
            let start = i + 1 + usize::from(c.at(i + 1) == "static");
            let (path, mut end) = c.path(start, ".")?;
            let glob = c.at(end) == "." && c.at(end + 1) == "*";
            if glob {
                end += 2;
            }
            if c.at(end) != ";" {
                return None;
            }
            let (spec, names) = if glob {
                (path, Vec::new())
            } else {
                let (spec, name) = path.rsplit_once('.')?;
                (spec.to_owned(), vec![imported(name, None)])
            };
            e.import(i, spec, ImportKind::Namespace, names, glob);
            Some(end + 1)
        }
        _ => None,
    }
}

const MODIFIERS: &[&str] = &[
    "public",
    "private",
    "protected",
    "abstract",
    "static",
    "final",
    "sealed",
    "non-sealed",
    "strictfp",
    "default",
    "synchronized",
    "native",
    "transient",
    "volatile",
];

/// The name of the class, interface, enum or record whose body directly contains token `i`.
fn enclosing_type<'a>(c: &Code<'a>, i: usize) -> Option<&'a str> {
    let open = c.0[i].enclosing.filter(|&open| c.at(open) == "{")?;
    let mut j = open;
    while let Some(prev) = j.checked_sub(1) {
        match c.at(prev) {
            ";" | "{" | "}" => return None,
            "class" | "interface" | "enum" | "record" => return c.name(prev + 1),
            _ => j = prev,
        }
    }
    None
}

pub(super) fn declaration(c: &Code<'_>, i: usize, member: bool) -> Option<Declaration> {
    let kind = match c.at(i) {
        "class" | "record" if c.prev(i) != "." && c.name(i + 1).is_some() => "class",
        "interface" if c.name(i + 1).is_some() => "interface",
        "enum" if c.name(i + 1).is_some() => "enum",
        _ => {
            if !member || c.name(i).is_none() || i == 0 || c.at(i + 1) != "(" {
                return None;
            }
            let previous = c.prev(i);
            // A constructor (`Name(` inside class `Name`) needs no return type in front of it.
            let constructor = enclosing_type(c, i) == c.name(i);
            if !constructor
                && (c.name(i - 1).is_none() && !matches!(previous, ">" | "]")
                    || matches!(
                        previous,
                        "new" | "return" | "throw" | "case" | "yield" | "else" | "assert" | "do"
                    ))
            {
                return None;
            }
            let close = c.pair(i + 1)?;
            let mut tail = close + 1;
            if matches!(c.at(tail), "throws" | "default") {
                tail = c.until(tail + 1, &["{", ";", "}"]);
            }
            if !matches!(c.at(tail), "{" | ";") {
                return None;
            }
            let mut start = i;
            while start > 0 && !matches!(c.at(start - 1), ";" | "{" | "}") {
                start -= 1;
            }
            let exported = !(start..i).any(|k| c.at(k) == "private");
            return Some(Declaration::new(
                i,
                "method",
                exported,
                (c.at(tail) == "{").then_some(tail),
            ));
        }
    };
    let exported = !member || !c.has_modifier(i, &["private"], MODIFIERS);
    Some(Declaration::new(i + 1, kind, exported, c.body(i + 2)))
}

/// `Class.forName(name)`, `type.getMethod(name)` and `type.getDeclaredMethod(name)` dispatch by name.
pub(super) fn reflection(name: &str, qualifier: Option<&str>) -> bool {
    match name {
        "forName" => matches!(qualifier, Some("Class" | "java.lang.Class")),
        "getMethod" | "getDeclaredMethod" => qualifier.is_some(),
        _ => false,
    }
}

pub(super) fn resolve(
    l: &mut Linker<'_>,
    import: &ImportFact,
    bindings: &mut Vec<Binding>,
    ambiguous: &mut Vec<Ambiguous>,
) -> ImportLink {
    if import.glob && l.namespace_exists(Lang::Java, &import.spec) {
        return ImportLink::Namespace {
            namespace: import.spec.clone(),
        };
    }
    let mut multiple = false;
    // A type of a package (`import a.b.C`), otherwise a member of a class (`import static a.b.C.m`).
    for name in &import.names {
        if let Some(target) =
            php::namespace_target(l, Lang::Java, import, name, ambiguous, &mut multiple)
        {
            bindings.push((name.name.clone(), target.clone(), Some(name.name.clone())));
            return ImportLink::Exact {
                paths: vec![target],
            };
        }
    }
    if let Some((package, class)) = import.spec.rsplit_once('.') {
        let owner = ImportFact {
            spec: package.into(),
            names: vec![imported(class, None)],
            ..import.clone()
        };
        if let Some(target) = php::namespace_target(
            l,
            Lang::Java,
            &owner,
            &owner.names[0],
            ambiguous,
            &mut multiple,
        ) {
            // An empty local name: unqualified names are looked up among the class's members.
            bindings.push((String::new(), target.clone(), Some(class.into())));
            return ImportLink::Exact {
                paths: vec![target],
            };
        }
    }
    if multiple {
        ImportLink::Unresolved
    } else {
        ImportLink::External
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packages_imports_declarations_and_reflection() {
        let f = extract(
            Lang::Java,
            "package a.b;\nimport a.c.Repo;\nimport a.d.*;\nimport static a.e.Util.check;\nimport static a.e.Names.*;\n\
             @Service\npublic class Store extends Base implements Api, Closeable {\n\
             private final Repo repo;\n  Store(Repo repo) { this.repo = repo; }\n\
             @Override\n  public <T> List<T> load(String id) throws IOException {\n    check(id);\n    return repo.find(id);\n  }\n\
             private static int count() { return 0; }\n  void run() { Class.forName(name).getMethod(\"x\"); assert ok(1); }\n}\n\
             interface Api { void load(String id); }\nenum Mode { A(1) { void f() {} }, B(2); Mode(int v) {} }\nrecord Point(int x, int y) {}",
        );
        assert_eq!(f.namespace.as_deref(), Some("a.b"));
        assert_eq!(
            f.imports
                .iter()
                .map(|i| (
                    i.spec.as_str(),
                    i.names.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(),
                    i.glob
                ))
                .collect::<Vec<_>>(),
            [
                ("a.c", vec!["Repo"], false),
                ("a.d", vec![], true),
                ("a.e.Util", vec!["check"], false),
                ("a.e.Names", vec![], true)
            ]
        );
        let symbols: Vec<_> = f
            .symbols
            .iter()
            .map(|s| (s.name.as_str(), s.kind.as_str(), s.exported, s.container))
            .collect();
        assert_eq!(
            symbols,
            [
                ("Store", "class", true, None),
                ("Store", "method", true, Some(0)),
                ("load", "method", true, Some(0)),
                ("count", "method", false, Some(0)),
                ("run", "method", true, Some(0)),
                ("Api", "interface", true, None),
                ("load", "method", true, Some(5)),
                ("Mode", "enum", true, None),
                ("Mode", "method", true, Some(7)),
                ("Point", "class", true, None),
            ]
        );
        let refs: Vec<_> = f
            .refs
            .iter()
            .map(|r| (r.name.as_str(), r.qualifier.as_deref(), r.kind))
            .collect();
        for expected in [
            ("Base", None, RefKind::Extends),
            ("Api", None, RefKind::Implements),
            ("Closeable", None, RefKind::Implements),
            ("Service", None, RefKind::Type),
            ("Repo", None, RefKind::Type),
            ("check", None, RefKind::Call),
            ("find", Some("repo"), RefKind::Call),
        ] {
            assert!(refs.contains(&expected), "{expected:?} in {refs:?}");
        }
        assert!(!refs.iter().any(|r| matches!(r.0, "A" | "f" | "int")));
        assert_eq!(f.dynamic.len(), 2, "{:?}", f.dynamic);
    }
}
