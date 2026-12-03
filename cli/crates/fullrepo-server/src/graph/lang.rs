//! Language analyzers (M1/M2 contract). Pure functions: no I/O, no database.

use super::model::{BlobFacts, FileLinks, Lang, View};

/// Extracts symbols with ranges, imports, references and dynamic markers from one blob.
pub fn extract(_lang: Lang, _content: &str) -> BlobFacts {
    BlobFacts::default()
}

/// Resolves a file's imports and references against the commit `view`.
pub fn link(_path: &str, _lang: Lang, _facts: &BlobFacts, _view: &dyn View) -> FileLinks {
    FileLinks::default()
}
