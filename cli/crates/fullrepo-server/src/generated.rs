//! Generated files: paths that `.gitattributes` marks `linguist-generated` (the attribute GitHub's
//! linguist uses). They stay in the repository and remain readable, but the dependency graph does not
//! analyze them and code and symbol search leave them out. The rules are read from the commit itself,
//! so every commit is indexed by its own rules.
//!
//! Syntax as in git: `pattern attr...` per line, `#` comments, the last matching line wins and a
//! `.gitattributes` in a deeper directory wins over its parents. A pattern is relative to the directory
//! of its `.gitattributes`; without `/` it matches a file name at any depth, a leading `/` anchors it.
//! `*`, `?` and `**` work as in repository rules. States: `linguist-generated` or `=true` marks,
//! `-linguist-generated` or `=false` unmarks, `!linguist-generated` returns to unspecified.

use crate::rules::glob_match;

pub const ATTRIBUTES: &str = ".gitattributes";

pub fn is_attributes(path: &str) -> bool {
    path.rsplit('/').next() == Some(ATTRIBUTES)
}

struct Rule {
    pattern: String,
    anchored: bool,
    generated: Option<bool>,
}

#[derive(Default)]
pub struct Generated {
    /// (directory, rules), parents before their subdirectories.
    files: Vec<(String, Vec<Rule>)>,
}

impl Generated {
    /// Rules from the `.gitattributes` files of one commit as (path, text).
    pub fn parse<'a>(files: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut files: Vec<_> = files
            .into_iter()
            .filter_map(|(path, text)| {
                let dir = path.strip_suffix(ATTRIBUTES)?.trim_end_matches('/');
                let rules: Vec<_> = text.lines().filter_map(rule).collect();
                (!rules.is_empty()).then(|| (dir.to_owned(), rules))
            })
            .collect();
        files.sort_by_key(|(dir, _)| {
            (
                !dir.is_empty() as usize + dir.matches('/').count(),
                dir.clone(),
            )
        });
        Self { files }
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn matches(&self, path: &str) -> bool {
        let mut state = None;
        for (dir, rules) in &self.files {
            let relative = if dir.is_empty() {
                path
            } else {
                match path
                    .strip_prefix(dir.as_str())
                    .and_then(|r| r.strip_prefix('/'))
                {
                    Some(relative) => relative,
                    None => continue,
                }
            };
            for rule in rules {
                let hit = if rule.anchored && !rule.pattern.contains('/') {
                    !relative.contains('/') && glob_match(&rule.pattern, relative)
                } else {
                    glob_match(&rule.pattern, relative)
                };
                if hit {
                    state = rule.generated;
                }
            }
        }
        state == Some(true)
    }
}

fn rule(line: &str) -> Option<Rule> {
    let mut parts = line.split_whitespace();
    let pattern = parts.next().filter(|p| !p.starts_with('#'))?;
    let mut generated = None;
    let mut mentioned = false;
    for attribute in parts {
        generated = match attribute {
            "linguist-generated" | "linguist-generated=true" => Some(true),
            "-linguist-generated" | "linguist-generated=false" => Some(false),
            "!linguist-generated" => None,
            _ => continue,
        };
        mentioned = true;
    }
    let anchored = pattern.starts_with('/');
    let pattern = pattern.trim_start_matches('/');
    // git does not allow negative patterns in attributes files.
    (mentioned && !pattern.is_empty() && !pattern.starts_with('!')).then(|| Rule {
        pattern: pattern.to_owned(),
        anchored,
        generated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_gitattributes_precedence() {
        let rules = Generated::parse([
            (
                ".gitattributes",
                "# build output\n*.min.js linguist-generated\n/dist/** linguist-generated=true\napi/*.pb.go linguist-generated\nkeep.min.js -linguist-generated\n*.ts text eol=lf\n",
            ),
            ("web/.gitattributes", "src/gen/** linguist-generated\nsrc/gen/hand.ts !linguist-generated\n"),
            ("vendor/.gitattributes", "*.min.js linguist-generated=false\n"),
        ]);
        for (path, expected) in [
            ("app.min.js", true),
            ("deep/a/app.min.js", true),
            ("keep.min.js", false),
            ("dist/a/b.js", true),
            ("src/dist/b.js", false),
            ("api/x.pb.go", true),
            ("other/api/x.pb.go", false),
            ("web/src/gen/client.ts", true),
            ("web/src/gen/hand.ts", false),
            ("src/gen/client.ts", false),
            ("vendor/lib.min.js", false),
            ("main.ts", false),
        ] {
            assert_eq!(rules.matches(path), expected, "{path}");
        }
        assert!(Generated::parse([(".gitattributes", "*.ts text\n")]).is_empty());
    }
}
