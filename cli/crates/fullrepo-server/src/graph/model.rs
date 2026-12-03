//! Shared M contract types (docs/AI-NATIVE-M-CONTRACT.md). Changing a serialized type requires bumping
//! `EXTRACTOR_VERSION` (blob facts) or `GRAPH_VERSION` (stored commit graphs).

use serde::{Deserialize, Serialize};

/// Stored with every blob's facts; facts with another version are extracted again lazily.
pub const EXTRACTOR_VERSION: i32 = 2;
/// Stored with every commit graph; graphs with another version are rebuilt.
pub const GRAPH_VERSION: i32 = 3;

pub const MAX_SYMBOLS: usize = 2000;
pub const MAX_IMPORTS: usize = 500;
pub const MAX_REFS: usize = 5000;
pub const MAX_DYNAMIC: usize = 200;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Lang {
    Php,
    /// TypeScript and JavaScript share module resolution.
    Js,
    Rust,
    Python,
    Csharp,
    Java,
}

impl Lang {
    pub const ALL: [Lang; 6] = [
        Lang::Php,
        Lang::Js,
        Lang::Rust,
        Lang::Python,
        Lang::Csharp,
        Lang::Java,
    ];

    pub fn from_path(path: &str) -> Option<Lang> {
        let name = path.rsplit('/').next().unwrap_or(path);
        let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
        Some(match ext.as_str() {
            "php" => Lang::Php,
            "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" => Lang::Js,
            "rs" => Lang::Rust,
            "py" | "pyi" => Lang::Python,
            "cs" => Lang::Csharp,
            "java" => Lang::Java,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Lang::Php => "php",
            Lang::Js => "js",
            Lang::Rust => "rust",
            Lang::Python => "python",
            Lang::Csharp => "csharp",
            Lang::Java => "java",
        }
    }
}

/// Everything extracted from one blob for one language. Depends only on the content.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct BlobFacts {
    /// In source order. `container` points at an earlier entry (method → class/impl/module).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub symbols: Vec<SymbolFact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imports: Vec<ImportFact>,
    /// Distinct by (name, qualifier, kind, in_symbol); `line` is the first occurrence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<RefFact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dynamic: Vec<DynamicFact>,
    /// PHP `namespace A\B;`, C# `namespace A.B` (first/file-scoped), Java `package a.b;`. Separator kept as in source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    /// A MAX_* limit cut something off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct SymbolFact {
    pub name: String,
    /// function|method|class|struct|interface|trait|enum|type|const|module (same values as H2)
    pub kind: String,
    pub line: u32,
    /// Last line of the body (inclusive); equals `line` for one-line declarations.
    pub end_line: u32,
    /// pub / export / public / not underscore-private in Python. Best effort.
    pub exported: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<u32>,
    /// JS/TS: the module's default export (`export default function F`, `export default F;`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default_export: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ImportFact {
    /// Raw specifier as written: `./a`, `@/x`, `crate::a::b`, `..mod`, `App\Models\User`, `System.Linq`, `"x.php"`.
    pub spec: String,
    pub kind: ImportKind,
    /// Names bound by the import (`import {a as b}` → name a, alias b). Empty for whole-module imports.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<ImportedName>,
    /// `use a::*`, `from a import *`, `export * from`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub glob: bool,
    pub line: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportKind {
    /// ES import/export-from/static require, Python import, Rust `use`.
    Module,
    /// Rust `mod x;` (file declaration, not a use).
    ModDecl,
    /// PHP require/include with a literal path.
    Include,
    /// PHP `use A\B\C;` (class/function/const), C# `using A.B;` / `using X = A.B;`.
    Namespace,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ImportedName {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct RefFact {
    pub name: String,
    /// Left part of a qualified reference: `a::b` in `a::b::f()`, `Foo` in `Foo::bar()` / `Foo.bar()`,
    /// `App\X` in `\App\X\f()`. `self`/`this` receivers are kept as `self`/`this`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qualifier: Option<String>,
    pub kind: RefKind,
    pub line: u32,
    /// Index into `symbols` of the innermost enclosing symbol; None at top level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_symbol: Option<u32>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefKind {
    Call,
    /// `new X`, type annotations, generic arguments, static access.
    Type,
    Extends,
    Implements,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct DynamicFact {
    pub line: u32,
    /// Short reason, e.g. `import(expr)`, `require(expr)`, `getattr`, `computed member call`, `reflection`, `include(expr)`.
    pub reason: String,
}

// ---- Linking (per commit) ----

#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    Exact,
    Resolved,
    Candidate,
}

/// One definition in the commit-wide name index.
#[derive(Clone, Debug, PartialEq)]
pub struct Definition<'a> {
    pub path: &'a str,
    pub symbol: u32,
    pub namespace: Option<&'a str>,
}

/// Read-only view of the commit being linked. Implemented by the graph builder.
/// Every path asked about (found or not) and every name looked up must be recorded by the linker
/// in `FileLinks::deps_paths` / `deps_names`: the builder relinks a file when one of them changes.
pub trait View {
    fn exists(&self, path: &str) -> bool;
    /// Facts of another file in the same commit (only supported languages).
    fn facts(&self, path: &str) -> Option<(Lang, &BlobFacts)>;
    /// Content of a project config file (`composer.json`, `tsconfig.json`, `jsconfig.json`, `package.json`,
    /// `Cargo.toml`, `pyproject.toml`), None if absent. Looked-up paths count as `deps_paths`.
    fn config(&self, path: &str) -> Option<&str>;
    /// Config files present in the commit (any depth), sorted.
    fn config_paths(&self) -> &[String];
    /// All definitions of `name` in files of `lang`.
    fn definitions(&self, lang: Lang, name: &str) -> Vec<Definition<'_>>;
    /// Files of `lang` whose `BlobFacts::namespace` equals `namespace`.
    fn namespace_files(&self, lang: Lang, namespace: &str) -> Vec<&str>;
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct FileLinks {
    /// Same order as `BlobFacts::imports`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imports: Vec<ImportLink>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<Edge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ambiguous: Vec<Ambiguous>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deps_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deps_names: Vec<String>,
    /// File names (`package.json`, `Cargo.toml`, ...) whose set of config paths was scanned through
    /// `View::config_paths`: the file is linked again when a config file of that name is added or removed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deps_scans: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ImportLink {
    /// Static import resolved to files in this commit (usually one; a PHP/C# namespace import of a
    /// type resolves to the file that defines it).
    Exact { paths: Vec<String> },
    /// C# `using` of a namespace present in this commit: no single file edge.
    Namespace { namespace: String },
    /// Package / stdlib / outside the repository.
    External,
    /// Static specifier that matches nothing in this commit.
    Unresolved,
}

/// A reference from this file to a symbol (or file) elsewhere. `Exact` is used only for import edges
/// (`to_symbol` None); symbol edges are `Resolved` or `Candidate`. Never invent an edge for
/// ambiguous or dynamic references.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Edge {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_symbol: Option<u32>,
    pub line: u32,
    /// `import` for file edges from `imports`; otherwise the RefKind name.
    pub kind: String,
    pub to_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_symbol: Option<u32>,
    pub confidence: Confidence,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Ambiguous {
    pub name: String,
    pub line: u32,
    pub definitions: u32,
}
