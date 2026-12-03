//! A sparse code view: whitespace, comments and literal interiors have no code tokens.
use super::Lang;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kind {
    Word,
    RawWord,
    Punct,
    Literal,
    Opaque,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Token<'a> {
    pub text: &'a str,
    pub kind: Kind,
    pub line: u32,
    pub end_line: u32,
    pub indent: usize,
    pub depth: usize,
    pub pair: Option<usize>,
    pub enclosing: Option<usize>,
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$') || (!c.is_ascii() && !c.is_whitespace())
}

fn quoted(
    bytes: &[u8],
    mut i: usize,
    quote: u8,
    width: usize,
    mode: u8,
    hashes: usize,
) -> (usize, bool) {
    while i < bytes.len() {
        if matches!(mode, b'e' | b'm') && bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
        } else if mode == b'v' && bytes[i..].starts_with(b"\"\"") {
            i += 2;
        } else if bytes[i] == quote {
            let run = bytes[i..].iter().take_while(|&&b| b == quote).count();
            if run >= width
                && bytes
                    .get(i + width..i + width + hashes)
                    .is_some_and(|s| s.iter().all(|&b| b == b'#'))
            {
                return (i + width + hashes, true);
            }
            i += if hashes == 0 {
                run
            } else {
                run.saturating_sub(width).max(1)
            };
        } else if width == 1 && mode == b'e' && bytes[i] == b'\n' {
            return (i, false);
        } else {
            i += 1;
        }
    }
    (i, false)
}

fn literal(s: &str, lang: Lang) -> Option<(usize, bool, usize, usize)> {
    let b = s.as_bytes();
    let mut prefix = 0;
    let mut mode = b'e';
    let mut hashes = 0;
    if lang == Lang::Rust {
        let raw = s
            .strip_prefix("br")
            .or_else(|| s.strip_prefix("cr"))
            .or_else(|| s.strip_prefix('r'));
        if let Some(raw) = raw {
            hashes = raw.bytes().take_while(|&c| c == b'#').count();
            if raw.as_bytes().get(hashes) == Some(&b'"') {
                prefix = s.len() - raw.len() + hashes;
                mode = b'r';
            } else {
                hashes = 0;
            }
        }
        if s.starts_with("b'") || s.starts_with("b\"") || s.starts_with("c\"") {
            prefix = 1;
        }
        // A lifetime begins with an apostrophe and has no closing apostrophe.
        if let Some(rest) = s.strip_prefix('\'') {
            let mut chars = rest.chars();
            if chars.next().is_some_and(word) && chars.next() != Some('\'') {
                return None;
            }
        }
    } else if lang == Lang::Python {
        prefix = b
            .iter()
            .take(2)
            .take_while(|c| matches!(c.to_ascii_lowercase(), b'f' | b'r' | b'b' | b'u'))
            .count();
    } else if lang == Lang::Csharp {
        if s.starts_with("@$\"") || s.starts_with("$@\"") {
            prefix = 2;
            mode = b'v';
        } else if s.starts_with("@\"") {
            prefix = 1;
            mode = b'v';
        } else {
            prefix = b.iter().take_while(|&&c| c == b'$').count();
        }
    }
    let quote = *b.get(prefix)?;
    if !matches!(quote, b'\'' | b'"') {
        return None;
    }
    let run = b[prefix..].iter().take_while(|&&c| c == quote).count();
    let width = match lang {
        Lang::Csharp if quote == b'"' && run >= 3 => run,
        Lang::Python | Lang::Java if run >= 3 => 3,
        _ => 1,
    };
    if width > 1 && lang == Lang::Csharp || lang == Lang::Rust && mode == b'r' {
        mode = b'r';
    }
    if (lang == Lang::Php || lang == Lang::Rust && quote == b'"') && mode == b'e' {
        mode = b'm';
    }
    let interpolated = match lang {
        Lang::Csharp => prefix > 0 && b[..prefix].contains(&b'$') && width == 1,
        Lang::Python => b[..prefix].iter().any(|c| c.eq_ignore_ascii_case(&b'f')),
        _ => false,
    };
    let (end, closed) = if interpolated {
        interpolated_end(b, prefix + width, quote, width, mode)
    } else {
        quoted(b, prefix + width, quote, width, mode, hashes)
    };
    Some((end, closed, prefix + width, width + hashes))
}

// Interpolation expressions remain opaque here, but quotes in them must not
// terminate the surrounding string.
fn interpolated_end(b: &[u8], mut i: usize, quote: u8, width: usize, mode: u8) -> (usize, bool) {
    let mut braces = 0usize;
    while i < b.len() {
        match b[i] {
            b'{' if braces == 0 && b.get(i + 1) == Some(&b'{') => i += 2,
            b'{' => {
                braces += 1;
                i += 1;
            }
            b'}' if braces > 0 => {
                braces -= 1;
                i += 1;
            }
            b'\\' if braces == 0 && mode != b'v' => i = (i + 2).min(b.len()),
            b'"' if braces == 0 && mode == b'v' && b.get(i + 1) == Some(&b'"') => i += 2,
            ch if braces == 0
                && ch == quote
                && b.get(i..i + width)
                    .is_some_and(|s| s.iter().all(|&c| c == ch)) =>
            {
                return (i + width, true);
            }
            ch @ (b'\'' | b'"') if braces != 0 => {
                let inner_width = if b.get(i..i + 3).is_some_and(|s| s.iter().all(|&c| c == ch)) {
                    3
                } else {
                    1
                };
                i = quoted(b, i + inner_width, ch, inner_width, b'e', 0).0;
            }
            b'\n' if braces == 0 && width == 1 && mode == b'e' => return (i, false),
            _ => i += 1,
        }
    }
    (i, false)
}

fn regex_end(b: &[u8]) -> Option<usize> {
    let mut i = 1;
    let mut class = false;
    while i < b.len() {
        match b[i] {
            b'\n' | b'\r' => return None,
            b'\\' => i += 1,
            b'[' => class = true,
            b']' => class = false,
            b'/' if !class => {
                return Some(
                    i + 1
                        + b[i + 1..]
                            .iter()
                            .take_while(|c| c.is_ascii_alphabetic())
                            .count(),
                );
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn heredoc(s: &str) -> usize {
    let header_end = s.find('\n').unwrap_or(s.len());
    let label = s[3..header_end].trim().trim_matches(['\'', '"']);
    if label.is_empty()
        || !label
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return header_end;
    }
    let mut offset = header_end;
    for line in s[header_end..].split_inclusive('\n') {
        let trimmed = line.trim_start_matches([' ', '\t']);
        if let Some(rest) = trimmed.strip_prefix(label) {
            if rest.starts_with([';', '\r', '\n', ',', ')', ']']) || rest.is_empty() {
                return offset + line.len() - rest.len();
            }
        }
        offset += line.len();
    }
    s.len()
}

pub(super) fn lex(lang: Lang, source: &str) -> Vec<Token<'_>> {
    let mut tokens: Vec<Token<'_>> = Vec::new();
    let mut brackets: Vec<(u8, usize)> = Vec::new();
    let mut templates = Vec::new();
    let mut template_text = false;
    let mut brace_depth = 0usize;
    let mut line = 1u32;
    let mut indent = 0usize;
    let mut leading = true;
    let mut php_code = lang != Lang::Php;
    let mut pos = 0;
    while pos < source.len() {
        let rest = &source[pos..];
        let b = rest.as_bytes();
        let first = b[0];
        let mut kind = Kind::Punct;
        let mut value = None;
        let mut emit = true;
        let len = if !php_code {
            emit = false;
            // Short echo tags are PHP too, but plain <? can also begin XML.
            if b.get(..5)
                .is_some_and(|tag| tag.eq_ignore_ascii_case(b"<?php"))
                && b.get(5).is_none_or(u8::is_ascii_whitespace)
            {
                php_code = true;
                5
            } else if rest.starts_with("<?=") {
                php_code = true;
                3
            } else {
                rest.find("<?").filter(|&n| n > 0).unwrap_or_else(|| {
                    if rest.starts_with("<?") {
                        2
                    } else {
                        rest.len()
                    }
                })
            }
        } else if lang == Lang::Php && rest.starts_with("?>") {
            php_code = false;
            emit = false;
            2
        } else if template_text {
            kind = Kind::Opaque;
            if first == b'`' {
                template_text = false;
                1
            } else if rest.starts_with("${") {
                templates.push(brackets.len());
                template_text = false;
                emit = false;
                // Track interpolation with a synthetic bracket token.
                1
            } else {
                let mut end = 0;
                while end < b.len() {
                    match b[end] {
                        b'\\' => end = (end + 2).min(b.len()),
                        b'`' => break,
                        b'$' if b.get(end + 1) == Some(&b'{') => break,
                        _ => end += 1,
                    }
                }
                end
            }
        } else if lang == Lang::Js && first == b'`' {
            kind = Kind::Opaque;
            template_text = true;
            1
        } else if first.is_ascii_whitespace() {
            emit = false;
            1
        } else if (lang != Lang::Python && rest.starts_with("//"))
            || (lang == Lang::Python && first == b'#')
            || (lang == Lang::Php && first == b'#' && !rest.starts_with("#["))
        {
            emit = false;
            let end = rest.find('\n').unwrap_or(rest.len());
            if lang == Lang::Php {
                rest[..end].find("?>").unwrap_or(end)
            } else {
                end
            }
        } else if lang != Lang::Python && rest.starts_with("/*") {
            emit = false;
            let mut i = 2;
            let mut depth = 1;
            while i + 1 < b.len() {
                match &b[i..i + 2] {
                    b"/*" if lang == Lang::Rust => {
                        depth += 1;
                        i += 2;
                    }
                    b"*/" => {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => i += 1,
                }
            }
            if depth == 0 {
                i
            } else {
                b.len()
            }
        } else if lang == Lang::Js
            && first == b'/'
            && tokens.last().is_none_or(|t| {
                matches!(
                    t.text,
                    "=" | "("
                        | "["
                        | "{"
                        | ":"
                        | ","
                        | ";"
                        | "return"
                        | "=>"
                        | "!"
                        | "?"
                        | "&&"
                        | "||"
                )
            })
        {
            if let Some(end) = regex_end(b) {
                kind = Kind::Opaque;
                end
            } else {
                1
            }
        } else if lang == Lang::Php && rest.starts_with("<<<") {
            kind = Kind::Opaque;
            heredoc(rest)
        } else if let Some((end, closed, start, tail)) = literal(rest, lang) {
            kind = Kind::Opaque;
            if closed && (start == 1 && tail == 1 || lang == Lang::Rust && rest.starts_with('r')) {
                let interior = &rest[start..end - tail];
                if lang != Lang::Php || first == b'\'' || !interior.contains('$') {
                    kind = Kind::Literal;
                    value = Some(interior);
                }
            }
            end
        } else if lang == Lang::Rust
            && rest
                .strip_prefix("r#")
                .and_then(|s| s.chars().next())
                .is_some_and(|c| word(c) && !c.is_ascii_digit())
        {
            kind = Kind::RawWord;
            rest[2..]
                .char_indices()
                .find(|&(_, c)| !word(c))
                .map_or(rest.len(), |(i, _)| i + 2)
        } else if rest.chars().next().is_some_and(word) {
            kind = Kind::Word;
            rest.char_indices()
                .find(|&(_, c)| !word(c))
                .map_or(rest.len(), |(i, _)| i)
        } else {
            ["::", "->", "=>", "?.", "==", "!=", "..."]
                .into_iter()
                .find(|op| rest.starts_with(op))
                .map_or_else(|| rest.chars().next().map_or(1, char::len_utf8), str::len)
        };
        let end = pos + len;
        let raw = &source[pos..end];
        if emit {
            let index = tokens.len();
            let mut pair = None;
            let enclosing = brackets.last().map(|&(_, index)| index);
            if kind == Kind::Punct && len == 1 {
                match first {
                    b'{' | b'(' | b'[' => brackets.push((first, index)),
                    b'}' | b')' | b']' => {
                        let open = match first {
                            b'}' => b'{',
                            b')' => b'(',
                            _ => b'[',
                        };
                        if brackets.last().is_some_and(|&(b, _)| b == open) {
                            let (_, start) = brackets.pop().unwrap();
                            tokens[start].pair = Some(index);
                            pair = Some(start);
                            if first == b'}' && templates.last() == Some(&brackets.len()) {
                                templates.pop();
                                template_text = true;
                            }
                        }
                        if first == b'}' {
                            brace_depth = brace_depth.saturating_sub(1);
                        }
                    }
                    _ => {}
                }
            }
            tokens.push(Token {
                text: value.unwrap_or(raw),
                kind,
                line,
                end_line: line,
                indent,
                depth: brace_depth,
                pair,
                enclosing,
            });
            if kind == Kind::Punct && first == b'{' {
                brace_depth += 1;
            }
        }
        for byte in raw.bytes() {
            match byte {
                b'\n' => {
                    line = line.saturating_add(1);
                    leading = true;
                    indent = 0;
                }
                b' ' if leading => indent += 1,
                b'\t' if leading => indent += 8 - indent % 8,
                _ => leading = false,
            }
        }
        if emit {
            tokens.last_mut().unwrap().end_line = line;
        }
        pos = end;
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(lang: Lang, content: &str) -> Vec<(&str, u32)> {
        lex(lang, content)
            .into_iter()
            .filter(|t| t.kind == Kind::Word)
            .map(|t| (t.text, t.line))
            .collect()
    }

    #[test]
    fn rust_nested_comments_raw_strings_and_lifetimes() {
        let source = r###"/* comment /* fn fake() {} */ hidden */
let msg = r#"fn hidden() { "}" }"#;
fn visible<'a>(arg: &'a str) { call(); }"###;
        let words = words(Lang::Rust, source);
        assert!(!words
            .iter()
            .any(|(word, _)| matches!(*word, "hidden" | "fake")));
        assert!(words.contains(&("visible", 3)));
        assert!(words.contains(&("call", 3)));
    }

    #[test]
    fn js_nested_template_expressions_and_regex() {
        let source = "const re = /require('fake')/;\nconst t = `hidden ${show(`hidden ${inside()}`)} tail`;\ndone();";
        let words = words(Lang::Js, source);
        assert!(!words
            .iter()
            .any(|(word, _)| matches!(*word, "require" | "hidden" | "tail")));
        assert!(words.contains(&("show", 2)));
        assert!(words.contains(&("inside", 2)));
        assert!(words.contains(&("done", 3)));
    }

    #[test]
    fn php_html_and_indented_heredoc_nowdoc() {
        let source = "include 'fake';\n<?php\n$x = <<<DOC\n include 'a';\n  DOC;\n$y = <<<'RAW'\n include 'b';\n RAW;\nshow(); // ?> hidden()\n<?php done();";
        let words = words(Lang::Php, source);
        assert!(!words
            .iter()
            .any(|(word, _)| matches!(*word, "include" | "hidden")));
        assert!(words.contains(&("show", 9)));
        assert!(words.contains(&("done", 10)));
    }

    #[test]
    fn csharp_verbatim_interpolated_and_raw() {
        let source = r####"var a = @"hidden ""quoted""";
var b = $"{format("hidden")} hidden";
var c = """
    using Hidden;
    """;
void Visible() {}"####;
        let words = words(Lang::Csharp, source);
        assert!(!words
            .iter()
            .any(|(word, _)| matches!(*word, "hidden" | "Hidden" | "quoted" | "format")));
        assert!(words.contains(&("Visible", 6)));
    }

    #[test]
    fn python_triples_fstrings_and_indentation() {
        let source = r####"def visible():
    value = f"{fn("hidden")} hidden"
    other = '''import hidden
    '''
    return value"####;
        let tokens = lex(Lang::Python, source);
        assert!(!tokens
            .iter()
            .any(|t| t.kind == Kind::Word && matches!(t.text, "hidden" | "import" | "fn")));
        let ret = tokens.iter().find(|t| t.text == "return").unwrap();
        assert_eq!((ret.line, ret.indent), (5, 4));
    }
}
