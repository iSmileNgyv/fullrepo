//! Language analyzers (M1/M2 contract). Pure functions: no I/O, no database.
mod csharp;
mod java;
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
    /// Name token of the declaration.
    head: usize,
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
    /// Parameters and local bindings by enclosing symbol (None: file level).
    locals: HashSet<(Option<u32>, String)>,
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
            default_export: false,
        });
        self.scopes.push(Scope {
            index,
            head: decl.name,
            end,
            body: decl.body.unwrap_or(end),
            methods: matches!(
                decl.kind,
                "class" | "struct" | "interface" | "trait" | "impl" | "enum"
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
        locals: HashSet::new(),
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
            Lang::Java => java::imports(&mut e, i),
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
            Lang::Java => java::declaration(&e.code, i, member.is_some()),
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
        bind_locals(&mut e, lang, i);
        references(&mut e, lang, i, &dynamic_vars);
        i += 1;
    }
    if lang == Lang::Js {
        js::mark_default_export(&mut e);
    }
    e.facts
}

/// Records a name bound inside the enclosing symbol: parameters (including generic parameters and
/// destructured ones), `let`/`const`/`var` bindings, loop variables, lambda and closure parameters,
/// Python assignments and PHP variables holding a closure. A call to such a name is local.
fn bind_locals(e: &mut Extraction<'_>, lang: Lang, i: usize) {
    // Java cannot call a variable, and a method may share a variable's name.
    if lang == Lang::Java {
        return;
    }
    let c = &e.code;
    let scope = e.scopes.last().copied();
    let mut bound = Vec::new();
    if let Some(name) = c.name(i) {
        let previous = c.prev(i);
        let next = c.at(i + 1);
        let function = scope.filter(|s| {
            i < s.body
                && e.facts
                    .symbols
                    .get(s.index as usize)
                    .is_some_and(|symbol| matches!(symbol.kind.as_str(), "function" | "method"))
        });
        // The parameter list is the first group after the name and its generic parameters.
        let (generics, params) = function.map_or((None, None), |s| {
            let open = c.until(s.head + 1, &["(", "{", ";", "=>"]);
            let generics = (c.at(s.head + 1) == "<").then_some((s.head + 1, open));
            (
                generics,
                (c.at(open) == "(").then(|| (open, c.pair(open).unwrap_or(open))),
            )
        });
        let declared = match lang {
            Lang::Rust => {
                previous == "let"
                    || previous == "mut" && c.prev(i - 1) == "let"
                    || previous == "for" && next == "in"
            }
            Lang::Js => matches!(previous, "const" | "let" | "var"),
            Lang::Csharp => previous == "var",
            Lang::Java => false,
            // A statement starts the line outside brackets (`f(\n  name=value)` is a keyword argument).
            Lang::Python => {
                previous == "as"
                    || next == "="
                        && c.0[i].enclosing.is_none()
                        && (i == 0 || c.0[i - 1].line < c.0[i].line || previous == ";")
            }
            Lang::Php => {
                name.starts_with('$')
                    && next == "="
                    && matches!(c.at(i + 2), "fn" | "function" | "static")
            }
        };
        // `a =>`, `(a, b) =>`, `|a, b|` and parameters inside a signature.
        // A name after `:` is a type (`(a: Foo) =>`, `(): Foo =>`); C# lambdas write `(Foo a) =>`.
        let arrow_param = matches!(lang, Lang::Js | Lang::Csharp)
            && (next == "=>" && !matches!(previous, ":" | "." | "?.")
                || matches!(next, "," | ")" | ":" | "=" | "?")
                    && (matches!(previous, "(" | "," | "{" | "[" | "...")
                        || lang == Lang::Csharp && i > 0 && c.name(i - 1).is_some())
                    && c.0[i].enclosing.is_some_and(|open| {
                        c.at(open) == "("
                            && c.pair(open).is_some_and(|close| c.at(close + 1) == "=>")
                    }));
        let lambda_param = lang == Lang::Python
            && matches!(previous, "lambda" | ",")
            && (previous == "lambda" || {
                let mut j = i;
                while j > 0
                    && c.0[j - 1].line == c.0[i].line
                    && !matches!(c.at(j - 1), "lambda" | "(" | ":" | "=")
                {
                    j -= 1;
                }
                c.prev(j) == "lambda"
            });
        let closure_param = lang == Lang::Rust
            && matches!(previous, "|" | "," | "mut" | "&")
            && matches!(next, "," | "|" | ":")
            && {
                let mut j = i;
                // Stops at `:` too: a name after it is the parameter's type.
                while j > 0
                    && c.0[j - 1].line == c.0[i].line
                    && !matches!(c.at(j - 1), "|" | ";" | "{" | "(" | "=" | ":")
                {
                    j -= 1;
                }
                c.prev(j) == "|"
                    && matches!(
                        c.prev(j - 1),
                        "(" | "," | "=" | "move" | "{" | "return" | ";"
                    )
            };
        let parameter = params.is_some_and(|(open, close)| open < i && i < close)
            && (lang == Lang::Rust && next == ":" && matches!(previous, "(" | "," | "mut")
                || lang != Lang::Rust
                    && matches!(next, "," | ")" | ":" | "=" | "}" | "]" | "?")
                    && matches!(previous, "(" | "," | "{" | "[" | "..." | "*" | "**")
                || lang == Lang::Csharp
                    && matches!(next, "," | ")" | "=")
                    && (i > 0 && c.name(i - 1).is_some() || matches!(previous, ">" | "]" | "?")));
        // Only the outermost angle level declares parameters (`<P: AsRef<Path>>` binds `P`).
        let generic = generics.is_some_and(|(open, close)| {
            open < i
                && i < close
                && (open..i).fold(0i32, |depth, j| match c.at(j) {
                    "<" => depth + 1,
                    ">" => depth - 1,
                    _ => depth,
                }) == 1
        }) && matches!(previous, "<" | ",")
            && matches!(next, ":" | "," | ">" | "=");
        if declared || arrow_param || lambda_param || closure_param || parameter || generic {
            bound.push(name);
        }
    }
    // Destructuring: `const { a, b } =`, `let (a, b) =`, `for a, b in`.
    if matches!(c.at(i), "{" | "[" | "(")
        && (matches!(lang, Lang::Js) && matches!(c.prev(i), "const" | "let" | "var")
            || lang == Lang::Rust && c.prev(i) == "let")
    {
        if let Some(close) = c.pair(i) {
            for j in i + 1..close {
                if c.name(j).is_some() && matches!(c.at(j + 1), "," | "}" | "]" | ")" | "=") {
                    bound.extend(c.name(j));
                }
            }
        }
    }
    if lang == Lang::Python && c.at(i) == "for" {
        let mut j = i + 1;
        while c.name(j).is_some() && c.at(j) != "in" {
            bound.extend(c.name(j));
            if c.at(j + 1) != "," {
                break;
            }
            j += 2;
        }
    }
    let owner = scope.map(|s| s.index);
    for name in bound {
        e.locals.insert((owner, name.to_owned()));
    }
}

fn is_local(e: &Extraction<'_>, name: &str) -> bool {
    let local = e.locals.contains(&(None, name.to_owned()))
        || e.scopes
            .iter()
            .any(|s| e.locals.contains(&(Some(s.index), name.to_owned())));
    // An import binding wins: `const x = require("./x")`.
    local
        && !e
            .facts
            .imports
            .iter()
            .any(|import| import.names.iter().any(|n| bound(n) == name))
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
    let upper = name.chars().next().is_some_and(char::is_uppercase);
    // The type in front of a path or member access: `ApiError::new`, `Kind::A`, C# `Kinds.App`.
    let owner = upper
        && c.name(i + 2).is_some()
        && match lang {
            Lang::Rust => next == "::",
            Lang::Csharp => next == "." && !matches!(previous, "." | "?."),
            // `Type.member`, `Type::method` (method reference)
            Lang::Java => next == "::" || next == "." && previous != ".",
            _ => false,
        };
    if !owner
        && (!optional_call && matches!(next, "." | "\\" | "?.")
            || next == "::" && lang != Lang::Php)
    {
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
    // `&'a mut dyn Trait`: the type position is in front of the reference and pointer markers.
    let mut type_start = qualified_start;
    while lang == Lang::Rust
        && type_start > 0
        && (matches!(
            c.prev(type_start),
            "&" | "&&" | "mut" | "dyn" | "impl" | "*" | "const"
        ) || c.0[type_start - 1].text.starts_with('\''))
    {
        type_start -= 1;
    }
    let context = c.prev(qualified_start);
    // Java `Type::method` and `this::method` refer to a method without calling it here.
    let method_reference = lang == Lang::Java && previous == "::";
    let call = !owner && (next == "(" || optional_call || method_reference);
    if q.is_none() && is_local(e, name) {
        return;
    }
    if call && next == "(" {
        // Declarations shaped like calls: object/class method shorthand and C# local functions
        // (`name(a) {`), Rust enum variants and patterns (`File(PathBuf),`, `Match(m) =>`).
        let after = c.pair(i + 1).map_or("", |close| c.at(close + 1));
        let variant = lang == Lang::Rust
            && e.scopes.last().is_some_and(|s| {
                e.facts.symbols[s.index as usize].kind == "enum"
                    && i > s.body
                    && c.0[i].depth == c.0[s.body].depth + 1
            });
        if variant
            || context != "new"
                && match lang {
                    Lang::Js => after == "{",
                    Lang::Csharp => matches!(after, "{" | "=>"),
                    // Enum constants with a body (`A(1) {`).
                    Lang::Java => after == "{",
                    Lang::Rust => matches!(after, "=>" | "="),
                    _ => false,
                }
        {
            return;
        }
    }
    if lang == Lang::Python && call && q.is_none() && matches!(name, "getattr" | "hasattr") {
        // `getattr(obj, "name", default)` reads a fixed attribute: nothing is dispatched.
        let open = i + 1;
        let comma = c.until(open + 1, &[",", ")"]);
        // A literal holds only the string's interior; an f-string placeholder needs braces.
        let fixed = c.at(comma) == ","
            && c.literal(comma + 1).is_some_and(|text| !text.contains('{'))
            && matches!(c.at(comma + 2), "," | ")");
        if fixed {
            return;
        }
    }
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
        Lang::Java if call && java::reflection(name, q.as_deref()) => Some("reflection"),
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
    ) || name == "new" && lang != Lang::Rust
        || match lang {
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
            Lang::Java => matches!(
                name,
                "int"
                    | "long"
                    | "short"
                    | "byte"
                    | "char"
                    | "float"
                    | "double"
                    | "boolean"
                    | "void"
                    | "var"
                    | "this"
                    | "try"
                    | "synchronized"
                    | "instanceof"
                    | "assert"
                    | "interface"
            ),
        }
    {
        return;
    }
    let relation = match lang {
        Lang::Csharp => csharp::base_kind(
            c,
            qualified_start,
            e.in_symbol
                .and_then(|index| e.facts.symbols.get(index as usize)),
        ),
        Lang::Php | Lang::Js | Lang::Java => {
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
            // A bound of a type parameter or wildcard (`<T extends A>`, `<? extends A>`) is a type.
            let bound = start.checked_sub(2).is_some_and(|before| {
                c.at(before) == "?"
                    || c.name(before).is_some() && matches!(c.prev(before), "<" | ",")
            });
            match c.prev(start) {
                "extends" if !bound => Some(RefKind::Extends),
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
        && match c.prev(type_start) {
            ":" => type_annotation(e, lang, type_start),
            "->" => matches!(lang, Lang::Rust | Lang::Python),
            "<" => {
                matches!(lang, Lang::Js | Lang::Rust | Lang::Csharp | Lang::Java)
                    && matches!(next, ">" | ",")
            }
            _ => false,
        };
    // `<Button variant="x">`, `<Card />`: a JSX element (a type argument follows a name instead).
    let jsx = lang == Lang::Js
        && upper
        && context == "<"
        && (matches!(next, "/" | "{" | ">") || c.name(i + 1).is_some())
        && qualified_start >= 2
        && !matches!(c.at(qualified_start - 2), ")" | "]")
        && c.name(qualified_start - 2).is_none()
        && c.literal(qualified_start - 2).is_none();
    let parameter_type = upper
        && match lang {
            // `Request $request`, `?Reason &$reason`, `Foo ...$items`
            Lang::Php => {
                let mut j = i + 1;
                if matches!(c.at(j), "&" | "...") {
                    j += 1;
                }
                c.at(j).starts_with('$')
            }
            // `Reason reason,`, `Foo? x =`, `Foo[] items)`, `Foo Run(`, `Foo Bar {`, Java `Foo... xs)`
            Lang::Csharp | Lang::Java => {
                let mut j = i + 1;
                if c.at(j) == "?" || c.at(j) == "..." {
                    j += 1;
                } else if c.at(j) == "[" && c.at(j + 1) == "]" {
                    j += 2;
                }
                c.name(j).is_some()
                    && matches!(c.at(j + 1), "," | ")" | "=" | ";" | "{" | "=>" | "(")
            }
            _ => false,
        };
    // `@Inject`, `@Table(name = "x")`, `throws NotFound`
    let java_type = lang == Lang::Java && matches!(context, "@" | "throws");
    let kind = if let Some(kind) = relation {
        kind
    } else if jsx {
        RefKind::Call
    } else if context == "new"
        || annotation
        || owner
        || parameter_type
        || java_type
        || lang == Lang::Php && next == "::"
    {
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
        Lang::Csharp | Lang::Php | Lang::Java => false,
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
                    && {
                        // TS parameter properties: `constructor(private readonly http: Http)`
                        let mut before = label;
                        while lang == Lang::Js
                            && matches!(
                                c.prev(before),
                                "public" | "private" | "protected" | "readonly" | "override"
                            )
                        {
                            before -= 1;
                        }
                        matches!(c.prev(before), "(" | "," | "mut")
                    };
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

/// What the linkers read from a project config file, as a comparable string: an edit outside it (a
/// dependency version bump, scripts) changes no link. None for an unknown or unparsable file, whose
/// every edit counts.
pub fn config_projection(path: &str, text: &str) -> Option<String> {
    use serde_json::{json, Value};
    let value = match path.rsplit('/').next().unwrap_or(path) {
        "composer.json" => {
            let v: Value = serde_json::from_str(text).ok()?;
            json!([v["autoload"]["psr-4"], v["autoload-dev"]["psr-4"]])
        }
        "package.json" => {
            let v = js::jsonc(text)?;
            json!([v["name"], v["source"], v["module"], v["main"]])
        }
        "tsconfig.json" | "jsconfig.json" => {
            let v = js::jsonc(text)?;
            let options = &v["compilerOptions"];
            json!([v["extends"], options["baseUrl"], options["paths"]])
        }
        "Cargo.toml" => {
            let v: toml::Value = text.parse().ok()?;
            let path =
                |t: Option<&toml::Value>| t.and_then(|t| t.get("path")).map(ToString::to_string);
            let bins: Vec<_> = v
                .get("bin")
                .and_then(toml::Value::as_array)
                .into_iter()
                .flatten()
                .map(|bin| path(Some(bin)))
                .collect();
            json!([
                v.get("package")
                    .map(|p| p.get("name").map(ToString::to_string)),
                path(v.get("lib")),
                bins
            ])
        }
        // Only its presence matters (a Python source root).
        "pyproject.toml" => Value::Null,
        _ => return None,
    };
    Some(value.to_string())
}

/// The `deps_names` entry of a namespace lookup that depends only on whether the namespace exists.
/// A space never occurs in a symbol name.
pub fn namespace_dep(namespace: &str) -> String {
    format!("namespace {namespace}")
}

fn ancestors(path: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(dir(path)), |d| (!d.is_empty()).then(|| dir(d)))
}

struct Linker<'a> {
    view: &'a dyn View,
    paths: BTreeSet<String>,
    names: BTreeSet<String>,
    scans: BTreeSet<String>,
    /// Re-export hops being followed; bounds cycles such as two modules re-exporting each other.
    hops: u8,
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

    /// Whether any file of `namespace` exists. Recorded as the name `namespace_dep(namespace)`.
    fn namespace_exists(&mut self, lang: Lang, namespace: &str) -> bool {
        self.names.insert(namespace_dep(namespace));
        !self.view.namespace_files(lang, namespace).is_empty()
    }

    fn first(&mut self, paths: impl IntoIterator<Item = String>) -> Option<String> {
        paths.into_iter().find(|p| self.exists(p))
    }

    fn namespace(&mut self, lang: Lang, namespace: &str, name: &str) -> Vec<(String, u32)> {
        // Register the name even if the namespace is currently missing. Only files that define it
        // become path dependencies: another file of the namespace matters once it defines `name`,
        // and then `name` is among the changed names.
        self.names.insert(name.into());
        let view = self.view;
        let mut found = Vec::new();
        for path in view.namespace_files(lang, namespace) {
            let Some((actual, facts)) = view.facts(path) else {
                continue;
            };
            if actual != lang {
                continue;
            }
            // A nested type is a member of its outer type, not of the namespace.
            let members: Vec<_> = facts
                .symbols
                .iter()
                .enumerate()
                .filter(|(i, s)| {
                    s.name == name
                        && s.container.is_none()
                        && !(matches!(lang, Lang::Csharp | Lang::Java)
                            && outer_type(&facts.symbols, *i).is_some())
                })
                .map(|(i, _)| i as u32)
                .collect();
            if !members.is_empty() {
                self.paths.insert(path.to_owned());
                found.extend(members.into_iter().map(|symbol| (path.to_owned(), symbol)));
            }
        }
        found.sort();
        found.dedup();
        found
    }

    fn symbols(&mut self, path: &str, lang: Lang, name: &str, container: Option<u32>) -> Vec<u32> {
        // `import X from`, `export { default as X } from` bind the module's default export.
        let default = lang == Lang::Js && name == "default" && container.is_none();
        self.facts(path, lang)
            .into_iter()
            .flat_map(|f| f.symbols.iter().enumerate())
            .filter(|(_, s)| {
                (s.name == name || default && s.default_export)
                    && s.container == container
                    && (lang != Lang::Js || container.is_some() || s.exported || s.default_export)
            })
            .map(|(i, _)| i as u32)
            .collect()
    }
}

const TYPE_KINDS: &[&str] = &["class", "struct", "interface", "trait", "enum"];

/// The innermost type declared around symbol `index` (symbols are in source order).
fn outer_type(symbols: &[SymbolFact], index: usize) -> Option<usize> {
    let inner = &symbols[index];
    (0..index).rev().find(|&i| {
        let s = &symbols[i];
        TYPE_KINDS.contains(&s.kind.as_str())
            && s.line <= inner.line
            && inner.end_line <= s.end_line
            && (s.line, s.end_line) != (inner.line, inner.end_line)
    })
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

/// The local name an import binds; Rust `use std::io::{self}` binds `io`.
fn local_name<'a>(import: &'a ImportFact, name: &'a ImportedName) -> &'a str {
    if name.name == "self" && name.alias.is_none() {
        import.spec.rsplit("::").next().unwrap_or(&import.spec)
    } else {
        bound(name)
    }
}

/// Resolves a file's imports and references against the commit `view`.
pub fn link(path: &str, lang: Lang, facts: &BlobFacts, view: &dyn View) -> FileLinks {
    let mut l = Linker {
        view,
        paths: BTreeSet::new(),
        names: BTreeSet::new(),
        scans: BTreeSet::new(),
        hops: 0,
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
            Lang::Java => java::resolve(&mut l, import, &mut targets, &mut result.ambiguous),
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
    let enclosing = r.in_symbol.and_then(|i| facts.symbols.get(i as usize));
    let self_receiver = q.is_some_and(|q| {
        matches!(q, "this" | "self")
            && (lang != Lang::Rust || q == "self" && enclosing.is_some_and(|s| s.kind == "method"))
            || lang == Lang::Rust && q == "Self" && enclosing.is_some_and(|s| s.kind == "method")
    });
    // C# and Java call a method of the own class (or a base class) without `this.`.
    let implicit_self = matches!(lang, Lang::Csharp | Lang::Java)
        && q.is_none()
        && r.kind == RefKind::Call
        && enclosing.is_some_and(|s| s.container.is_some());
    let method_receiver = self_receiver || implicit_self;
    let container = if method_receiver {
        enclosing.and_then(|s| s.container)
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
    // A glob import only supplies names that no explicit import binds.
    let mut globbed = BTreeSet::new();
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
            // `using static A.B.C;`, Java `import static a.b.C.m;` / `import static a.b.C.*;`
            let member = import.glob || import.names.iter().any(|n| n.name == r.name);
            if (lang == Lang::Csharp || lang == Lang::Java && member) && q.is_none() {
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
                        append_symbols(l, &mut globbed, lang, target, &r.name, None);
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
        found = globbed;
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
                Lang::Csharp | Lang::Java if q.contains('.') => {
                    if r.kind != RefKind::Call {
                        found.extend(l.namespace(lang, q, &r.name));
                    }
                    if let Some((namespace, owner)) = q.rsplit_once('.') {
                        append_namespace_methods(l, &mut found, lang, namespace, owner, &r.name);
                    }
                }
                Lang::Php | Lang::Csharp | Lang::Java
                    if !self_receiver && q.chars().next().is_some_and(char::is_uppercase) =>
                {
                    for ns in namespaces(lang, facts, result) {
                        append_namespace_methods(l, &mut found, lang, ns, q, &r.name);
                    }
                }
                _ => {}
            }
        } else if matches!(lang, Lang::Php | Lang::Csharp | Lang::Java) {
            for ns in namespaces(lang, facts, result) {
                found.extend(l.namespace(lang, ns, &r.name));
            }
        }
    }
    let mut confidence = Confidence::Resolved;
    if found.is_empty() && !explicitly_bound && method_receiver {
        // A method the own class does not declare may come from a base class, trait or interface
        // that this file links to.
        if let Some(class) = container {
            let bases: Vec<_> = result
                .edges
                .iter()
                .filter(|e| {
                    e.from_symbol == Some(class)
                        && matches!(e.kind.as_str(), "extends" | "implements")
                })
                .filter_map(|e| Some((e.to_path.clone(), e.to_symbol?, e.confidence)))
                .collect();
            for (target, base, base_confidence) in bases {
                let before = found.len();
                found.extend(
                    l.symbols(&target, lang, &r.name, Some(base))
                        .into_iter()
                        .map(|i| (target.clone(), i)),
                );
                if found.len() > before && base_confidence == Confidence::Candidate {
                    confidence = Confidence::Candidate;
                }
            }
        }
        // Rust: other `impl Type` blocks of the same crate.
        let owner = container
            .and_then(|i| facts.symbols.get(i as usize))
            .filter(|s| lang == Lang::Rust && s.name.starts_with("impl "));
        if let (true, Some(owner)) = (found.is_empty(), owner) {
            l.names.insert(owner.name.clone());
            let view = l.view;
            let root = project_root(l, path);
            for definition in view.definitions(lang, &owner.name) {
                if definition.path == path || project_root(l, definition.path) != root {
                    continue;
                }
                found.extend(
                    l.symbols(definition.path, lang, &r.name, Some(definition.symbol))
                        .into_iter()
                        .map(|i| (definition.path.to_owned(), i)),
                );
            }
        }
    }
    if found.is_empty() {
        // An import that names the binding decides where it lives; when its target does not define
        // the name, a guess elsewhere would contradict the import.
        // Java code names every type it uses through an import, its own package, `java.lang` or a
        // full name, all of which were looked up above: what is left belongs to another library.
        if explicitly_bound || lang == Lang::Java {
            return;
        }
        // A name (or receiver) bound by an external/unresolved import is not ours to guess.
        let head = q.and_then(|q| q.split([':', '.', '\\']).find(|s| !s.is_empty()));
        if facts
            .imports
            .iter()
            .zip(&result.imports)
            .any(|(import, status)| {
                !matches!(status, ImportLink::Exact { .. })
                    && import.names.iter().any(|name| {
                        let local = local_name(import, name);
                        local == r.name || Some(local) == head
                    })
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
        // A Rust path names its module; when it does not resolve inside the project it leads to
        // std or another crate, and `self`/`Self` methods were looked up in every `impl` above.
        if lang == Lang::Rust && q.is_some() {
            return;
        }
        // A name this file declares is a reference inside the file, whatever its container.
        if (q.is_none() || self_receiver) && facts.symbols.iter().any(|s| s.name == r.name) {
            return;
        }
        // Names the language itself provides are not project symbols.
        if q.is_none() && provided(lang, &r.name) {
            return;
        }
        // A qualified path whose first segment the project never defines (`std::fs`, a vendor
        // namespace, an external crate) leads outside the project.
        if let Some(head) = head.filter(|_| !self_receiver) {
            if !matches!(head, "crate" | "self" | "super") {
                l.names.insert(head.into());
                if l.view.definitions(lang, head).is_empty() {
                    return;
                }
            }
        }
        l.names.insert(r.name.clone());
        let view = l.view;
        let root = project_root(l, path);
        for definition in view.definitions(lang, &r.name) {
            if definition.path == path {
                continue;
            }
            let fitting = view
                .facts(definition.path)
                .and_then(|(_, f)| f.symbols.get(definition.symbol as usize))
                .is_some_and(|symbol| fits(r, method_receiver, lang, symbol));
            if !fitting {
                continue;
            }
            // The edge points into this file by symbol index.
            l.paths.insert(definition.path.to_owned());
            if project_root(l, definition.path) != root {
                continue;
            }
            found.insert((definition.path.to_owned(), definition.symbol));
        }
    }
    // Several definitions in one file (`#[cfg]` variants, overloads) leave no doubt about the file.
    if found.len() > 1
        && found
            .iter()
            .all(|(target, _)| *target == found.first().unwrap().0)
    {
        let first = found.pop_first().unwrap();
        found = BTreeSet::from([first]);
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

fn namespaces<'a>(
    lang: Lang,
    facts: &'a BlobFacts,
    result: &'a FileLinks,
) -> impl Iterator<Item = &'a str> {
    let own = facts.namespace.as_deref().unwrap_or("");
    // C# also sees the enclosing namespaces (`A.B` and `A` from `A.B.C`).
    let enclosing = std::iter::successors(Some(own), move |ns| {
        (lang == Lang::Csharp)
            .then(|| ns.rsplit_once('.').map(|(parent, _)| parent))
            .flatten()
    });
    enclosing.chain(result.imports.iter().filter_map(|status| match status {
        ImportLink::Namespace { namespace } => Some(namespace.as_str()),
        _ => None,
    }))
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
                // A nested type: `Outer.Inner`, Java `import a.Outer.Inner;`
                if matches!(lang, Lang::Csharp | Lang::Java) {
                    found.extend(
                        facts
                            .symbols
                            .iter()
                            .enumerate()
                            .filter(|(i, s)| {
                                s.name == name
                                    && TYPE_KINDS.contains(&s.kind.as_str())
                                    && outer_type(&facts.symbols, *i) == Some(index)
                            })
                            .map(|(i, _)| (target.to_owned(), i as u32)),
                    );
                }
            }
        }
    } else {
        let before = found.len();
        found.extend(
            l.symbols(target, lang, name, None)
                .into_iter()
                .map(|i| (target.to_owned(), i)),
        );
        if found.len() == before {
            reexported(l, found, lang, target, name, REEXPORT_DEPTH);
        }
    }
}

/// How many re-export hops (`from .app import Flask`, `export { X } from`, `pub use`) are followed.
const REEXPORT_DEPTH: u8 = 3;

/// Follows the imports of `target` that bind `name` (or glob-import a module). In valid code a name
/// reached through a module that only imports it is that module's re-export.
fn reexported(
    l: &mut Linker<'_>,
    found: &mut BTreeSet<(String, u32)>,
    lang: Lang,
    target: &str,
    name: &str,
    depth: u8,
) {
    if depth == 0
        || l.hops >= REEXPORT_DEPTH
        || !matches!(lang, Lang::Python | Lang::Js | Lang::Rust)
    {
        return;
    }
    l.hops += 1;
    reexported_in(l, found, lang, target, name, depth);
    l.hops -= 1;
}

fn reexported_in(
    l: &mut Linker<'_>,
    found: &mut BTreeSet<(String, u32)>,
    lang: Lang,
    target: &str,
    name: &str,
    depth: u8,
) {
    let Some(facts) = l.facts(target, lang) else {
        return;
    };
    for import in &facts.imports {
        if !import.glob && !import.names.iter().any(|n| bound(n) == name) {
            continue;
        }
        let mut bindings = Vec::new();
        let status = match lang {
            Lang::Js => js::resolve(l, target, import),
            Lang::Rust => rust::resolve(l, target, import, &mut bindings),
            _ => python::resolve(l, target, import, &mut bindings),
        };
        let ImportLink::Exact { paths } = status else {
            continue;
        };
        let mut next = Vec::new();
        if lang == Lang::Js {
            if let [module] = paths.as_slice() {
                for n in import.names.iter().filter(|n| bound(n) == name) {
                    if n.name != "*" {
                        next.push((module.clone(), n.name.clone()));
                    }
                }
            }
        } else {
            for (local, module, remote) in bindings {
                if let Some(remote) = remote.filter(|_| local == name) {
                    next.push((module, remote));
                }
            }
        }
        if import.glob {
            next.extend(paths.into_iter().map(|module| (module, name.to_owned())));
        }
        for (module, remote) in next {
            let before = found.len();
            found.extend(
                l.symbols(&module, lang, &remote, None)
                    .into_iter()
                    .map(|i| (module.clone(), i)),
            );
            if found.len() == before {
                reexported(l, found, lang, &module, &remote, depth - 1);
            }
        }
    }
}

/// Whether a symbol can be the target of a reference guessed by name.
fn fits(r: &RefFact, method_receiver: bool, lang: Lang, symbol: &SymbolFact) -> bool {
    let is_type = matches!(
        symbol.kind.as_str(),
        "class" | "struct" | "interface" | "trait" | "enum" | "type"
    );
    match r.kind {
        RefKind::Call if method_receiver => symbol.container.is_some(),
        // A call without a receiver reaches a free function, or constructs a type where the
        // language calls types (`Foo(x)`); a method needs a receiver.
        RefKind::Call if r.qualifier.is_none() => {
            symbol.container.is_none()
                && (symbol.kind == "function"
                    || is_type && matches!(lang, Lang::Python | Lang::Rust))
        }
        RefKind::Call => true,
        RefKind::Type | RefKind::Extends | RefKind::Implements => is_type,
    }
}

/// Names the language or its standard library provides without an import. A file that imports or
/// declares one of them links it as usual; only the guess by name is skipped.
fn provided(lang: Lang, name: &str) -> bool {
    let names: &[&str] = match lang {
        Lang::Rust => &[
            "Result",
            "Option",
            "Vec",
            "String",
            "Box",
            "ToString",
            "ToOwned",
            "Default",
            "Iterator",
            "IntoIterator",
            "Extend",
            "From",
            "Into",
            "TryFrom",
            "TryInto",
            "Clone",
            "Copy",
            "Send",
            "Sync",
            "Sized",
            "Unpin",
            "Drop",
            "Fn",
            "FnMut",
            "FnOnce",
            "AsRef",
            "AsMut",
            "Eq",
            "PartialEq",
            "Ord",
            "PartialOrd",
            "drop",
        ],
        Lang::Python => &[
            "open",
            "iter",
            "next",
            "map",
            "filter",
            "zip",
            "enumerate",
            "sorted",
            "reversed",
            "sum",
            "min",
            "max",
            "abs",
            "all",
            "any",
            "isinstance",
            "issubclass",
            "hasattr",
            "callable",
            "repr",
            "hash",
            "id",
            "type",
            "format",
            "vars",
            "dir",
            "input",
            "round",
            "divmod",
            "pow",
            "chr",
            "ord",
            "bytes",
            "bytearray",
            "frozenset",
            "property",
            "staticmethod",
            "classmethod",
            "compile",
            "globals",
            "locals",
            "memoryview",
            "slice",
            "delattr",
        ],
        Lang::Js => &[
            "Promise",
            "Array",
            "Object",
            "Map",
            "Set",
            "WeakMap",
            "WeakSet",
            "Error",
            "TypeError",
            "JSON",
            "Math",
            "Date",
            "Number",
            "String",
            "Boolean",
            "Symbol",
            "RegExp",
            "URL",
            "Response",
            "Request",
            "Headers",
            "parseInt",
            "parseFloat",
            "setTimeout",
            "setInterval",
            "clearTimeout",
            "clearInterval",
            "fetch",
            "structuredClone",
            "encodeURIComponent",
            "decodeURIComponent",
            "Record",
            "Partial",
            "Required",
            "Readonly",
            "Pick",
            "Omit",
            "Exclude",
            "Extract",
            "NonNullable",
            "ReturnType",
            "Parameters",
            "Awaited",
        ],
        Lang::Csharp => &[
            "List",
            "Dictionary",
            "HashSet",
            "IEnumerable",
            "IList",
            "IDictionary",
            "ICollection",
            "IReadOnlyList",
            "IReadOnlyCollection",
            "IReadOnlyDictionary",
            "Task",
            "ValueTask",
            "Func",
            "Action",
            "Exception",
            "Guid",
            "DateTime",
            "DateTimeOffset",
            "TimeSpan",
            "CancellationToken",
            "String",
            "Object",
            "Math",
            "Console",
            "Enumerable",
            "StringBuilder",
            "Nullable",
            "Lazy",
            "Tuple",
            "Activator",
            "Type",
        ],
        // java.lang
        Lang::Java => &[
            "Object",
            "String",
            "StringBuilder",
            "CharSequence",
            "Integer",
            "Long",
            "Short",
            "Byte",
            "Character",
            "Float",
            "Double",
            "Boolean",
            "Number",
            "Void",
            "Math",
            "System",
            "Thread",
            "Runnable",
            "Iterable",
            "Comparable",
            "AutoCloseable",
            "Cloneable",
            "Class",
            "Enum",
            "Record",
            "Throwable",
            "Exception",
            "Error",
            "RuntimeException",
            "IllegalArgumentException",
            "IllegalStateException",
            "NullPointerException",
            "UnsupportedOperationException",
            "IndexOutOfBoundsException",
            "ClassCastException",
            "ArithmeticException",
            "InterruptedException",
            "CloneNotSupportedException",
            "Override",
            "Deprecated",
            "SuppressWarnings",
            "FunctionalInterface",
            "SafeVarargs",
        ],
        Lang::Php => &[],
    };
    names.contains(&name)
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
    fn golden_java() {
        golden(Lang::Java);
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
            (
                Lang::Java,
                "src/main/java/com/acme/app/App.java",
                include_str!("../../tests/fixtures/graph/java/src/main/java/com/acme/app/App.java"),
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

    fn view(files: &[(&str, &str)]) -> MemoryView {
        let mut view = MemoryView::default();
        for (path, text) in files {
            match Lang::from_path(path) {
                Some(lang) => {
                    view.files
                        .insert((*path).into(), (lang, extract(lang, text)));
                }
                None => {
                    view.configs.insert((*path).into(), (*text).into());
                }
            }
        }
        view.config_paths = view.configs.keys().cloned().collect();
        view
    }

    /// Symbol edges of `path` as (line, kind, target path, target name, confidence).
    fn symbol_edges(
        view: &MemoryView,
        path: &str,
    ) -> Vec<(u32, String, String, String, Confidence)> {
        let (lang, facts) = &view.files[path];
        let links = link(path, *lang, facts, view);
        links
            .edges
            .into_iter()
            .filter_map(|e| {
                let symbol = e.to_symbol?;
                let name = view.files[&e.to_path].1.symbols[symbol as usize]
                    .name
                    .clone();
                Some((e.line, e.kind, e.to_path, name, e.confidence))
            })
            .collect()
    }

    fn ref_names(lang: Lang, text: &str) -> Vec<(String, RefKind)> {
        extract(lang, text)
            .refs
            .into_iter()
            .map(|r| (r.name, r.kind))
            .collect()
    }

    #[test]
    fn parameters_and_local_bindings_are_not_references() {
        for (lang, text) in [
            (Lang::Js, "function P({ pick }) { pick(); }\nconst f = (a, b) => a(b);\nnew Promise(resolve => resolve(1));"),
            (Lang::Rust, "fn f<P: AsRef<Path>>(path: P, get: impl Fn() -> u8) { let search = |q| q; search(1); get(); }"),
            (Lang::Python, "def test(purge_module, *, loads):\n    purge_module('x')\n    loads(1)\n    for decorator in xs:\n        decorator(v)\n"),
            (Lang::Csharp, "class A { void Run(Func<int> make) { var step = Get(); make(); step(); } }"),
            (Lang::Csharp, "class B { void Run() { items.Select((Item a, int n) => a.Go(n)); } }"),
        ] {
            let names: Vec<_> = ref_names(lang, text).into_iter().map(|(n, _)| n).collect();
            for local in ["pick", "a", "resolve", "P", "search", "get", "purge_module", "loads", "decorator", "make", "step"] {
                assert!(!names.iter().any(|n| n == local), "{lang:?} {local}: {names:?}");
            }
        }
        // Rust generic bounds still reference their types; an import wins over a local binding.
        assert!(ref_names(Lang::Rust, "fn f<P: AsRef<Path>>(p: P) {}")
            .contains(&("Path".into(), RefKind::Type)));
        // Types of typed arrow parameters stay references; keyword arguments are no assignments.
        let names = ref_names(Lang::Js, "const g = (a: Foo, b?: Bar): Baz => a;");
        for name in ["Foo", "Bar", "Baz"] {
            assert!(names.iter().any(|(n, _)| n == name), "{name}: {names:?}");
        }
        let names = ref_names(Lang::Python, "app = make(\n    helper=1,\n)\nhelper()\n");
        assert!(names.iter().any(|(n, _)| n == "helper"), "{names:?}");
        assert!(ref_names(Lang::Js, "const x = require('./x');\nx();")
            .iter()
            .any(|(n, _)| n == "x"));
    }

    #[test]
    fn default_exports_and_parameter_properties_link_to_their_symbols() {
        let view = view(&[
            ("tsconfig.json", "{}"),
            (
                "components/footer.tsx",
                "function Menu() {}\nexport default async function Footer() { return <Menu />; }",
            ),
            ("components/grid.tsx", "function Grid() {}\nexport default Grid;"),
            ("components/tile.tsx", "const Tile = () => null;\nexport { Tile as default };"),
            ("components/anon.tsx", "function Inner() {}\nexport default function () {}"),
            (
                "components/index.ts",
                "export { default as Tile } from './tile';\nexport { default } from './grid';",
            ),
            ("lib/http.ts", "export class Http {}"),
            (
                "app/page.tsx",
                "import Footer from '../components/footer';\nimport Grid from '../components/grid';\n\
                 import Anon from '../components/anon';\nimport { Tile } from '../components';\n\
                 import { Http } from '../lib/http';\n\
                 export default function Page() { return <><Footer /><Grid /><Anon /><Tile /></>; }\n\
                 class Store { constructor(private readonly http: Http) {} }",
            ),
        ]);
        let edges: Vec<_> = symbol_edges(&view, "app/page.tsx")
            .into_iter()
            .map(|(_, _, path, name, _)| format!("{path}#{name}"))
            .collect();
        assert_eq!(
            edges,
            [
                "components/footer.tsx#Footer",
                "components/grid.tsx#Grid",
                "components/tile.tsx#Tile",
                "lib/http.ts#Http"
            ]
        );
        let page = &view.files["app/page.tsx"].1;
        assert_eq!(
            page.symbols
                .iter()
                .filter(|s| s.default_export)
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            ["Page"]
        );
    }

    #[test]
    fn closures_in_php_variables_are_local_calls_not_dynamic() {
        let f = extract(
            Lang::Php,
            "<?php function f(callable $cb) { $label = fn($x) => $x; $label('a'); $cb(); }",
        );
        assert_eq!(f.dynamic.len(), 1, "{:?}", f.dynamic);
        let f = extract(
            Lang::Python,
            "getattr(obj, 'name', None)\ngetattr(obj, name)\n",
        );
        assert_eq!(f.dynamic.len(), 1, "{:?}", f.dynamic);
    }

    #[test]
    fn declarations_shaped_like_calls_are_not_references() {
        assert!(ref_names(Lang::Js, "const api = { refresh(kind) { return kind; } };").is_empty());
        assert!(ref_names(
            Lang::Csharp,
            "class A { void Run() { int Add(int a) { return a; } int Sq(int x) => x; } }"
        )
        .is_empty());
        let names = ref_names(
            Lang::Rust,
            "enum M { File(PathBuf), Gone }\nfn f(m: M) { match m { M::File(p) => use_it(p), _ => {} } }",
        );
        assert!(!names.iter().any(|(n, _)| n == "File"), "{names:?}");
        assert!(
            names.contains(&("use_it".into(), RefKind::Call)),
            "{names:?}"
        );
    }

    #[test]
    fn jsx_parameter_types_and_type_owners_are_references() {
        let names = ref_names(
            Lang::Js,
            "export const A = () => <Card className=\"x\"><QueryNotice query={q} /></Card>;\nconst less = a < B;",
        );
        for name in ["Card", "QueryNotice"] {
            assert!(
                names.contains(&(name.into(), RefKind::Call)),
                "{name}: {names:?}"
            );
        }
        assert!(!names.iter().any(|(n, _)| n == "B"), "{names:?}");
        let names = ref_names(
            Lang::Php,
            "<?php function update(Request $r, ?Reason &$reason) {}",
        );
        for name in ["Request", "Reason"] {
            assert!(
                names.contains(&(name.into(), RefKind::Type)),
                "{name}: {names:?}"
            );
        }
        let names = ref_names(
            Lang::Csharp,
            "class A { void Run(Reason reason, Item[] items) { var k = Kinds.App; } }",
        );
        for name in ["Reason", "Item", "Kinds"] {
            assert!(
                names.contains(&(name.into(), RefKind::Type)),
                "{name}: {names:?}"
            );
        }
        let names = ref_names(Lang::Rust, "fn f(cfg: &RemoteConfig) { ApiError::new(1); }");
        for (name, kind) in [
            ("RemoteConfig", RefKind::Type),
            ("ApiError", RefKind::Type),
            ("new", RefKind::Call),
        ] {
            assert!(names.contains(&(name.into(), kind)), "{name}: {names:?}");
        }
    }

    #[test]
    fn package_reexports_are_followed() {
        let view = view(&[
            ("pkg/__init__.py", "from .app import Flask as Flask\n"),
            ("pkg/app.py", "class Flask:\n    pass\n"),
            (
                "tests/test_app.py",
                "from pkg import Flask\nimport pkg\nFlask()\npkg.Flask()\n",
            ),
            (
                "web/index.ts",
                "export { Button as Btn } from './button';\nexport * from './card';\n",
            ),
            ("web/button.ts", "export function Button() {}\n"),
            ("web/card.ts", "export function Card() {}\n"),
            (
                "web/main.ts",
                "import { Btn, Card } from './index';\nBtn();\nCard();\n",
            ),
        ]);
        let edges = symbol_edges(&view, "tests/test_app.py");
        assert_eq!(
            edges
                .iter()
                .filter(|e| e.2 == "pkg/app.py" && e.4 == Confidence::Resolved)
                .count(),
            2,
            "{edges:?}"
        );
        let edges = symbol_edges(&view, "web/main.ts");
        assert!(
            edges
                .iter()
                .any(|e| e.2 == "web/button.ts" && e.3 == "Button"),
            "{edges:?}"
        );
        assert!(
            edges.iter().any(|e| e.2 == "web/card.ts" && e.3 == "Card"),
            "{edges:?}"
        );
    }

    #[test]
    fn guesses_respect_kind_scope_and_the_language() {
        let view = view(&[
            (
                "client.py",
                "class Client:\n    def open(self):\n        pass\n",
            ),
            ("main.py", "open('x')\n"),
            ("util.rs", "pub fn current_dir() {}\npub struct Data;\n"),
            (
                "main.rs",
                "fn main() { std::env::current_dir(); let r: Result<(), ()> = Ok(()); }",
            ),
            ("Other.cs", "namespace X { class B { void Rows() {} } }"),
            (
                "A.cs",
                "namespace Y { class A { void Run() { Rows(); } void Rows() {} } }",
            ),
        ]);
        for path in ["main.py", "main.rs", "A.cs"] {
            let links = link(path, view.files[path].0, &view.files[path].1, &view);
            assert!(
                links.edges.is_empty() && links.ambiguous.is_empty(),
                "{path}: {links:?}"
            );
        }
    }

    #[test]
    fn methods_come_from_base_classes_and_other_impl_blocks() {
        let view = view(&[
            ("base.py", "class Base:\n    def helper(self):\n        pass\n"),
            ("child.py", "from base import Base\nclass Child(Base):\n    def run(self):\n        self.helper()\n"),
            ("src/lib.rs", "mod glob;\nmod run;\npub struct Glob;\n"),
            ("src/glob.rs", "use crate::Glob;\nimpl Glob {\n    pub fn glob(&self) {}\n}\n"),
            ("src/run.rs", "use crate::Glob;\nimpl Serialize for Glob {\n    fn run(&self) { self.glob(); }\n}\n"),
            ("Cargo.toml", "[package]\nname = \"g\"\n"),
        ]);
        let edges = symbol_edges(&view, "child.py");
        assert!(
            edges
                .iter()
                .any(|e| e.3 == "helper" && e.4 == Confidence::Resolved),
            "{edges:?}"
        );
        let edges = symbol_edges(&view, "src/run.rs");
        assert!(
            edges.iter().any(|e| e.2 == "src/glob.rs" && e.3 == "glob"),
            "{edges:?}"
        );
    }

    #[test]
    fn rust_local_modules_and_explicit_imports_before_globs() {
        let view = view(&[
            ("Cargo.toml", "[package]\nname = \"t\"\n"),
            ("src/lib.rs", "pub fn push() {}\n"),
            ("tests/common/mod.rs", "pub fn run() {}\npub fn push() {}\n"),
            (
                "tests/flows.rs",
                "mod common;\nuse common::*;\nuse t::push;\nfn a() { run(); push(); }\n",
            ),
        ]);
        let edges = symbol_edges(&view, "tests/flows.rs");
        assert!(
            edges
                .iter()
                .any(|e| e.2 == "tests/common/mod.rs" && e.3 == "run"),
            "{edges:?}"
        );
        assert!(
            edges.iter().any(|e| e.2 == "src/lib.rs" && e.3 == "push"),
            "{edges:?}"
        );
        assert!(
            !edges
                .iter()
                .any(|e| e.2 == "tests/common/mod.rs" && e.3 == "push"),
            "{edges:?}"
        );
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
