use regex::Regex;
use serde::Serialize;
use std::{collections::BTreeSet, sync::LazyLock};

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(super) struct Symbol<'a> {
    pub line: i32,
    pub name: &'a str,
    pub kind: &'static str,
}

type Rules = &'static [(&'static str, &'static str)];

const RUST: Rules = &[
    (
        "function",
        r#"(?:async\s+|const\s+|unsafe\s+|extern(?:\s+"[^"]*")?\s+)*fn\s+"#,
    ),
    ("struct", r"struct\s+"),
    ("enum", r"enum\s+"),
    ("trait", r"(?:unsafe\s+)?trait\s+"),
    ("type", r"type\s+"),
    ("const", r"(?:const\s+|static\s+(?:mut\s+)?)"),
    ("module", r"mod\s+"),
];
const JS: Rules = &[
    (
        "function",
        r"(?:export\s+(?:default\s+)?)?(?:async\s+)?function(?:\s*\*\s*|\s+)",
    ),
    (
        "function",
        r"(?:export\s+)?const\s+{name}\s*(?::[^=]+)?=\s*(?:async\s+)?(?:\([^)]*\)|[\w$]+)\s*(?::[^=]+)?=>",
    ),
    (
        "class",
        r"(?:export\s+(?:default\s+)?)?(?:abstract\s+)?class\s+",
    ),
    ("interface", r"(?:export\s+)?interface\s+"),
    ("type", r"(?:export\s+)?type\s+{name}(?:\s*<[^>]+>)?\s*="),
    ("enum", r"(?:export\s+)?(?:const\s+)?enum\s+"),
    ("const", r"export\s+const\s+{name}\s*(?::[^=]+)?="),
];
const PYTHON: Rules = &[
    ("method", r"^\s+(?:async\s+)?def\s+"),
    ("function", r"^(?:async\s+)?def\s+"),
    ("class", r"^\s*class\s+"),
];
const GO: Rules = &[
    ("method", r"^\s*func\s+\([^)]*\)\s*"),
    ("function", r"^\s*func\s+"),
    ("struct", r"^\s*type\s+{name}(?:\[[^\]]+\])?\s+struct\b"),
    (
        "interface",
        r"^\s*type\s+{name}(?:\[[^\]]+\])?\s+interface\b",
    ),
];
const JVM_CSHARP: Rules = &[
    ("class", r"class\s+"),
    ("interface", r"interface\s+"),
    ("enum", r"enum(?:\s+class)?\s+"),
    ("method", r"fun\s+(?:<[^>]+>\s*)?{name}\s*[(<]"),
    (
        "method",
        r"[\w.<>,?\[\]]+\s+{name}\s*\([^)]*\)\s*(?:throws\s+[^{};]+)?(?:\{|=>|;|$)",
    ),
];
const PHP: Rules = &[
    ("function", r"function\s+&?\s*"),
    ("class", r"class\s+"),
    ("interface", r"interface\s+"),
    ("trait", r"trait\s+"),
];
const RUBY: Rules = &[
    ("method", r"def\s+(?:self\.)?{name}[!?=]?"),
    ("class", r"class\s+"),
    ("module", r"module\s+"),
];
const C: Rules = &[
    ("struct", r"^\s*struct\s+"),
    ("class", r"^\s*class\s+"),
    (
        "function",
        r"^[\w:]+[\w:\s*,<>&]*[\s*&]{name}\s*\([^;]*\)\s*(?:const\s*)?(?:\{|$)",
    ),
];

struct Language {
    extensions: &'static [&'static str],
    rules: Vec<(&'static str, Regex)>,
}

static LANGUAGES: LazyLock<Vec<Language>> = LazyLock::new(|| {
    const NAME: &str = r"(?P<name>[_$\p{XID_Start}][_$\p{XID_Continue}]*)";
    [
        (&["rs"][..], r"^\s*(?:pub(?:\([^)]*\))?\s+)?", RUST),
        (&["ts", "tsx", "js", "jsx", "mjs"], r"^\s*", JS),
        (&["py"], "", PYTHON),
        (&["go"], "", GO),
        (
            &["java", "kt", "cs"],
            r"^\s*(?:(?:public|private|protected|internal|abstract|static|final|sealed|open|override|virtual|suspend|async|partial|data|annotation|synchronized)\s+)*",
            JVM_CSHARP,
        ),
        (&["php"], r"^\s*(?:(?:public|private|protected|static|final|abstract)\s+)*", PHP),
        (&["rb"], r"^\s*", RUBY),
        (&["c", "h", "cpp", "hpp"], "", C),
    ]
    .into_iter()
    .map(|(extensions, prefix, rules)| Language {
        extensions,
        rules: rules
            .iter()
            .map(|&(kind, pattern)| {
                let pattern = if pattern.contains("{name}") {
                    pattern.replace("{name}", NAME)
                } else {
                    format!("{pattern}{NAME}")
                };
                (kind, Regex::new(&format!("{prefix}{pattern}")).unwrap())
            })
            .collect(),
    })
    .collect()
});

impl Language {
    fn symbols<'a>(&self, content: &'a str) -> Vec<Symbol<'a>> {
        content
            .lines()
            .enumerate()
            .filter_map(|(index, line)| {
                let (kind, name) = self.rules.iter().find_map(|(kind, regex)| {
                    let name = regex.captures(line)?.name("name")?.as_str();
                    Some((*kind, name))
                })?;
                (name.chars().count() <= 255).then_some(Symbol {
                    line: (index + 1) as i32,
                    name,
                    kind,
                })
            })
            .take(2000)
            .collect()
    }
}

pub(super) fn symbols<'a>(ext: &str, content: &'a str) -> Vec<Symbol<'a>> {
    LANGUAGES
        .iter()
        .find(|language| language.extensions.contains(&ext))
        .map_or_else(Vec::new, |language| language.symbols(content))
}

// A hash has no extension and can be attached to new paths after it is indexed.
// Store the union and check the path's language on search/outline.
pub(super) fn candidates(content: &str) -> BTreeSet<Symbol<'_>> {
    LANGUAGES
        .iter()
        .flat_map(|language| language.symbols(content))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_supported_declarations_in_line_order() {
        let cases = [
            (
                "rs",
                "impl Item {\n    pub async fn load() {}\n}\npub(crate) static mut ITEM: u8 = 0;",
                vec![("load", "function", 2), ("ITEM", "const", 4)],
            ),
            (
                "tsx",
                "export const handler = (x: string) => x;\nexport const count = 1;",
                vec![("handler", "function", 1), ("count", "const", 2)],
            ),
            (
                "mjs",
                "export function*sequence() {}",
                vec![("sequence", "function", 1)],
            ),
            (
                "py",
                "class Loader:\n    async def load(self):\n        pass\ndef start():",
                vec![
                    ("Loader", "class", 1),
                    ("load", "method", 2),
                    ("start", "function", 4),
                ],
            ),
            (
                "go",
                "func (p *Page) Title() string {\ntype Page struct {",
                vec![("Title", "method", 1), ("Page", "struct", 2)],
            ),
            (
                "java",
                "public class Page {\n    private void clean() {",
                vec![("Page", "class", 1), ("clean", "method", 2)],
            ),
            (
                "kt",
                "enum class Theme {\n    override fun expand() {",
                vec![("Theme", "enum", 1), ("expand", "method", 2)],
            ),
            (
                "cs",
                "public interface Page {\n  string Title();",
                vec![("Page", "interface", 1), ("Title", "method", 2)],
            ),
            (
                "php",
                "trait Utility {\n    public static function clear() {",
                vec![("Utility", "trait", 1), ("clear", "function", 2)],
            ),
            (
                "rb",
                "module Tools\n  def self.run\n  end",
                vec![("Tools", "module", 1), ("run", "method", 2)],
            ),
            (
                "cpp",
                "class Page {\nint start() {\n    if (done) {",
                vec![("Page", "class", 1), ("start", "function", 2)],
            ),
            ("txt", "fn fake() {}", vec![]),
        ];
        for (ext, content, expected) in cases {
            let found: Vec<_> = symbols(ext, content)
                .into_iter()
                .map(|symbol| (symbol.name, symbol.kind, symbol.line))
                .collect();
            assert_eq!(found, expected, "{ext}");
        }
    }
}
