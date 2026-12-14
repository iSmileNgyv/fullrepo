//! O2/O3: a unified diff applied to one text file, strictly. Every removed and context line must
//! match exactly (no fuzz, no whitespace tolerance). A hunk applies where its header says, else at
//! the one other place its lines match after the previous hunk; no place or several places refuse
//! the whole patch. Headers (`diff`, `index`, `---`, `+++`) are skipped: the operation's path
//! names the file.

pub(super) struct Refused {
    pub code: &'static str,
    pub message: String,
}

fn refused(code: &'static str, message: impl Into<String>) -> Refused {
    Refused {
        code,
        message: message.into(),
    }
}

/// A line without its `\n`, and whether it had one.
#[derive(Clone, PartialEq, Eq)]
struct Line<'a> {
    text: &'a str,
    newline: bool,
}

struct Hunk<'a> {
    old_start: usize,
    old: Vec<Line<'a>>,
    new: Vec<Line<'a>>,
}

fn lines(text: &str) -> Vec<Line<'_>> {
    text.split_inclusive('\n')
        .map(|line| match line.strip_suffix('\n') {
            Some(text) => Line {
                text,
                newline: true,
            },
            None => Line {
                text: line,
                newline: false,
            },
        })
        .collect()
}

/// `-12,3` or `+12` → (12, 3) / (12, 1).
fn range(part: &str, sign: char) -> Option<(usize, usize)> {
    let part = part.strip_prefix(sign)?;
    let (start, count) = match part.split_once(',') {
        Some((start, count)) => (start.parse().ok()?, count.parse().ok()?),
        None => (part.parse().ok()?, 1),
    };
    Some((start, count))
}

fn parse(patch: &str) -> Result<Vec<Hunk<'_>>, Refused> {
    let mut hunks: Vec<Hunk> = Vec::new();
    // Old and new lines the current hunk still expects.
    let mut left = (0usize, 0usize);
    // Which side the previous body line belonged to, for "\ No newline at end of file".
    let mut last: Option<char> = None;
    for raw in lines(patch) {
        let line = raw.text.strip_suffix('\r').unwrap_or(raw.text);
        if left == (0, 0) {
            if let Some(header) = line.strip_prefix("@@ ") {
                let mut parts = header.split(' ');
                let (Some(old), Some(new)) = (
                    parts.next().and_then(|part| range(part, '-')),
                    parts.next().and_then(|part| range(part, '+')),
                ) else {
                    return Err(refused("patch_invalid", format!("Bad hunk header: {line}")));
                };
                if parts.next() != Some("@@") {
                    return Err(refused("patch_invalid", format!("Bad hunk header: {line}")));
                }
                hunks.push(Hunk {
                    old_start: old.0,
                    old: Vec::new(),
                    new: Vec::new(),
                });
                left = (old.1, new.1);
                last = None;
                continue;
            }
            if line.starts_with('\\') && last.is_some() {
                // The marker may follow the last line of a hunk.
            } else if line.starts_with("--- ") && !hunks.is_empty() {
                return Err(refused(
                    "patch_invalid",
                    "One file per patch operation: the patch names another file",
                ));
            } else if hunks.is_empty() || line.is_empty() {
                // Headers before the first hunk, blank lines between hunks.
                continue;
            } else {
                return Err(refused(
                    "patch_invalid",
                    format!("Line outside a hunk: {line}"),
                ));
            }
        }
        let hunk = hunks.last_mut().expect("inside a hunk");
        let (sign, text) = match raw.text.chars().next() {
            // Some tools drop the space of an empty context line.
            None => (' ', ""),
            Some(sign) => (sign, &raw.text[1..]),
        };
        let body = Line {
            text,
            newline: true,
        };
        match sign {
            ' ' if left.0 > 0 && left.1 > 0 => {
                hunk.old.push(body.clone());
                hunk.new.push(body);
                left = (left.0 - 1, left.1 - 1);
            }
            '-' if left.0 > 0 => {
                hunk.old.push(body);
                left.0 -= 1;
            }
            '+' if left.1 > 0 => {
                hunk.new.push(body);
                left.1 -= 1;
            }
            '\\' => {
                let side = match last {
                    Some('-') => vec![&mut hunk.old],
                    Some('+') => vec![&mut hunk.new],
                    Some(' ') => vec![&mut hunk.old, &mut hunk.new],
                    _ => return Err(refused("patch_invalid", "Misplaced \\ marker")),
                };
                for lines in side {
                    if let Some(line) = lines.last_mut() {
                        line.newline = false;
                    }
                }
                continue;
            }
            _ => {
                return Err(refused(
                    "patch_invalid",
                    format!(
                        "Hunk {}: its lines do not match the counts in its header",
                        hunks.len()
                    ),
                ))
            }
        }
        last = Some(sign);
    }
    if left != (0, 0) {
        return Err(refused(
            "patch_invalid",
            format!("Hunk {}: shorter than its header says", hunks.len()),
        ));
    }
    if hunks.is_empty() {
        return Err(refused(
            "patch_invalid",
            "The patch has no hunks (@@ ... @@)",
        ));
    }
    Ok(hunks)
}

fn matches(file: &[Line], at: usize, old: &[Line]) -> bool {
    // A line that ends the file without `\n` matches only a line marked the same way.
    file.get(at..at + old.len()) == Some(old)
}

/// The file's text after the patch.
pub(super) fn apply(text: &str, patch: &str) -> Result<String, Refused> {
    let hunks = parse(patch)?;
    let file = lines(text);
    let mut out: Vec<Line> = Vec::with_capacity(file.len());
    // Next line of `file` not yet copied; hunks apply in order and never overlap.
    let mut next = 0usize;
    for (number, hunk) in hunks.iter().enumerate() {
        let number = number + 1;
        // `-0,0` inserts before line 1; `-12,0` after line 12.
        let stated = if hunk.old.is_empty() {
            hunk.old_start
        } else {
            hunk.old_start.saturating_sub(1)
        };
        let at = if stated >= next && stated <= file.len() && matches(&file, stated, &hunk.old) {
            stated
        } else if hunk.old.is_empty() {
            return Err(refused(
                "patch_does_not_apply",
                format!("Hunk {number}: line {} is not in the file", hunk.old_start),
            ));
        } else {
            let found: Vec<usize> = (next..=file.len().saturating_sub(hunk.old.len()))
                .filter(|&at| matches(&file, at, &hunk.old))
                .take(2)
                .collect();
            match found.as_slice() {
                [at] => *at,
                [] => {
                    return Err(refused(
                        "patch_does_not_apply",
                        format!(
                            "Hunk {number}: its context and removed lines are not in the file; read it again"
                        ),
                    ))
                }
                _ => {
                    return Err(refused(
                        "patch_ambiguous",
                        format!(
                            "Hunk {number}: not at line {} and its lines occur more than once; add context",
                            hunk.old_start
                        ),
                    ))
                }
            }
        };
        out.extend_from_slice(&file[next..at]);
        out.extend(hunk.new.iter().cloned());
        next = at + hunk.old.len();
    }
    out.extend_from_slice(&file[next..]);
    let mut result = String::with_capacity(text.len() + patch.len());
    let count = out.len();
    for (index, line) in out.into_iter().enumerate() {
        result.push_str(line.text);
        // An added line before others always ends its line.
        if line.newline || index + 1 < count {
            result.push('\n');
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::apply;

    fn code(text: &str, patch: &str) -> &'static str {
        apply(text, patch).expect_err("refused").code
    }

    #[test]
    fn hunks_apply_at_their_line_or_at_one_other_place() {
        let text = "a\nb\nc\nd\ne\nf\n";
        let patch = "--- a/x\n+++ b/x\n@@ -2,2 +2,2 @@\n b\n-c\n+C\n@@ -5,2 +5,3 @@\n e\n+E\n f\n";
        assert_eq!(apply(text, patch).ok().unwrap(), "a\nb\nC\nd\ne\nE\nf\n");
        // Moved by two lines (lines added above it since the diff was made): found once.
        let shifted = "x\ny\na\nb\nc\nd\ne\nf\n";
        let one = "@@ -2,2 +2,2 @@\n b\n-c\n+C\n";
        assert_eq!(
            apply(shifted, one).ok().unwrap(),
            "x\ny\na\nb\nC\nd\ne\nf\n"
        );
        // Insertion at the top and at the end; a new last line without a newline.
        assert_eq!(apply("b\n", "@@ -0,0 +1 @@\n+a\n").ok().unwrap(), "a\nb\n");
        assert_eq!(
            apply(
                "a\n",
                "@@ -1 +1,2 @@\n a\n+b\n\\ No newline at end of file\n"
            )
            .ok()
            .unwrap(),
            "a\nb"
        );
        assert_eq!(
            apply(
                "a\nold",
                "@@ -2 +2 @@\n-old\n\\ No newline at end of file\n+new\n"
            )
            .ok()
            .unwrap(),
            "a\nnew\n"
        );
        // CRLF content is compared as it is.
        assert_eq!(
            apply("a\r\nb\r\n", "@@ -2 +2 @@\n-b\r\n+B\r\n")
                .ok()
                .unwrap(),
            "a\r\nB\r\n"
        );
    }

    #[test]
    fn anything_that_does_not_match_exactly_is_refused() {
        let text = "a\nb\nc\nb\nc\n";
        assert_eq!(code(text, "@@ -2 +2 @@\n-x\n+y\n"), "patch_does_not_apply");
        // Not at its line and twice elsewhere.
        assert_eq!(
            code("q\nb\nc\nb\nc\n", "@@ -5,2 +5,2 @@\n b\n-c\n+C\n"),
            "patch_ambiguous"
        );
        assert_eq!(code(text, "@@ -1 +1 @@\n-A\n+a\n"), "patch_does_not_apply");
        assert_eq!(code(text, "no hunks here\n"), "patch_invalid");
        assert_eq!(code(text, "@@ -1,2 +1,2 @@\n a\n"), "patch_invalid");
        assert_eq!(code(text, "@@ -1 +1 @@\n-a\n+b\n+c\n"), "patch_invalid");
        assert_eq!(code(text, "@@ bad @@\n"), "patch_invalid");
        assert_eq!(
            code(
                text,
                "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+A\n--- a/y\n+++ b/y\n@@ -1 +1 @@\n-a\n+A\n"
            ),
            "patch_invalid"
        );
        // Whitespace is not ignored.
        assert_eq!(
            code("a \n", "@@ -1 +1 @@\n-a\n+b\n"),
            "patch_does_not_apply"
        );
        // Hunks do not go backwards.
        assert_eq!(
            code("a\nb\n", "@@ -2 +2 @@\n-b\n+B\n@@ -1 +1 @@\n-a\n+A\n"),
            "patch_does_not_apply"
        );
    }
}
