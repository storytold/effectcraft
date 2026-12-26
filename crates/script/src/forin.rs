//! ExtendScript is ES3: `for (k in "text")` visits no keys, because a string's characters are not
//! properties there. Modern JavaScript visits "0", "1", …, and scripts that walk values with
//! `for … in` (YAML or JSON writers) then recurse on each one-character string forever.
//! [`rewrite`] wraps the object of every `for … in` in `__forIn(…)` (prelude.js), which hands
//! strings back without their indices. Lines are kept, so error lines still match the file.

/// Words after which a `/` starts a regular expression rather than a division.
const REGEX_AFTER: &[&str] = &["return", "typeof", "instanceof", "in", "of", "new", "delete", "void", "throw", "case", "do", "else"];

#[derive(Clone, Copy, PartialEq)]
enum Tok {
    Word(usize, usize),
    Punct(u8),
    Value, // a string, number, regular expression or member name (`o.in`)
}

#[derive(Default)]
struct Scan {
    toks: Vec<(Tok, usize)>, // token and its start byte
    /// Block comments and template literals (start, end): text that can span lines.
    blocks: Vec<(usize, usize)>,
    template: bool,
}

/// The block comments and template literals of `code` (start and end bytes).
pub(crate) fn blocks(code: &str) -> Vec<(usize, usize)> {
    scan(code).blocks
}

fn scan(code: &str) -> Scan {
    let b = code.as_bytes();
    let Scan { mut toks, mut blocks, mut template } = Scan::default();
    // For each open `(`: does it hold the condition of an `if`, `while`, `for` or `with`? A `/`
    // after its `)` starts a regular expression; after any other `)` it divides.
    let mut parens: Vec<bool> = Vec::new();
    let mut after_condition = false;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let start = i;
        match c {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'/' if b.get(i + 1) == Some(&b'/') => i = memchr(b, i, b'\n'),
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = code[i + 2..].find("*/").map_or(b.len(), |e| i + 4 + e);
                blocks.push((start, i));
            }
            b'/' if regex_allowed(code, toks.last().map(|t| t.0), after_condition) => {
                i = skip_regex(b, i);
                toks.push((Tok::Value, start));
            }
            b'"' | b'\'' | b'`' => {
                i = skip_string(b, i, c);
                toks.push((Tok::Value, start));
                if c == b'`' {
                    template = true;
                    blocks.push((start, i));
                }
            }
            _ if c.is_ascii_digit() => {
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.') {
                    i += 1;
                }
                toks.push((Tok::Value, start));
            }
            _ if c == b'_' || c == b'$' || c.is_ascii_alphabetic() || c >= 0x80 => {
                while i < b.len() && (b[i] == b'_' || b[i] == b'$' || b[i].is_ascii_alphanumeric() || b[i] >= 0x80) {
                    i += 1;
                }
                let member = toks.last().is_some_and(|t| t.0 == Tok::Punct(b'.'));
                toks.push((if member { Tok::Value } else { Tok::Word(start, i) }, start));
            }
            _ => {
                i += 1;
                match c {
                    b'(' => parens.push(matches!(toks.last(), Some(&(Tok::Word(s, e), _)) if ["if", "while", "for", "with"].contains(&&code[s..e]))),
                    b')' => after_condition = parens.pop().unwrap_or(false),
                    _ => {}
                }
                toks.push((Tok::Punct(c), start));
            }
        }
    }
    Scan { toks, blocks, template }
}

/// `code` with each `for (… in X)` turned into `for (… in __forIn(X))`. Code with a template
/// literal is modern JavaScript, not ExtendScript, and stays as it is.
pub(crate) fn rewrite(code: &str) -> std::borrow::Cow<'_, str> {
    let Scan { toks, template, .. } = scan(code);
    if template {
        return std::borrow::Cow::Borrowed(code);
    }
    let word = |t: Tok, w: &str| matches!(t, Tok::Word(s, e) if &code[s..e] == w);
    // (byte after `in`, byte of the loop's `)`) for each for-in.
    let mut edits: Vec<(usize, usize)> = Vec::new();
    for (k, &(t, _)) in toks.iter().enumerate() {
        if !word(t, "for") || toks.get(k + 1).map(|t| t.0) != Some(Tok::Punct(b'(')) {
            continue;
        }
        let mut depth = 0i32;
        let mut at_in = None;
        for (j, &(t, pos)) in toks.iter().enumerate().skip(k + 1) {
            match t {
                Tok::Punct(b'(' | b'[' | b'{') => depth += 1,
                Tok::Punct(b')' | b']' | b'}') => {
                    depth -= 1;
                    if depth == 0 {
                        if let Some(a) = at_in {
                            edits.push((a, pos));
                        }
                        break;
                    }
                }
                Tok::Punct(b';') if depth == 1 => break,
                _ if depth == 1 && at_in.is_none() && word(t, "in") => at_in = toks.get(j + 1).map(|t| t.1),
                _ => {}
            }
        }
    }
    if edits.is_empty() {
        return std::borrow::Cow::Borrowed(code);
    }
    let mut out = String::with_capacity(code.len() + edits.len() * 10);
    let mut marks: Vec<(usize, &str)> = edits.iter().flat_map(|&(a, z)| [(a, "__forIn("), (z, ")")]).collect();
    marks.sort_by_key(|m| (m.0, m.1 == "__forIn(")); // at one byte, close an inner loop before opening
    let mut last = 0;
    for (at, s) in marks {
        out.push_str(&code[last..at]);
        out.push_str(s);
        last = at;
    }
    out.push_str(&code[last..]);
    std::borrow::Cow::Owned(out)
}

fn memchr(b: &[u8], from: usize, c: u8) -> usize {
    b[from..].iter().position(|&x| x == c).map_or(b.len(), |p| from + p)
}

fn regex_allowed(code: &str, prev: Option<Tok>, after_condition: bool) -> bool {
    match prev {
        None => true,
        Some(Tok::Value) => false,
        Some(Tok::Punct(b')')) => after_condition,
        Some(Tok::Punct(p)) => p != b']',
        Some(Tok::Word(s, e)) => REGEX_AFTER.contains(&&code[s..e]),
    }
}

/// The byte after the string that opens at `i` with `q`.
fn skip_string(b: &[u8], mut i: usize, q: u8) -> usize {
    i += 1;
    while i < b.len() && b[i] != q {
        if b[i] == b'\\' {
            i += 1;
        } else if b[i] == b'\n' && q != b'`' {
            return i; // unterminated: let the parser report it
        }
        i += 1;
    }
    (i + 1).min(b.len())
}

/// The byte after the regular expression (and its flags) that opens at `i`.
fn skip_regex(b: &[u8], mut i: usize) -> usize {
    i += 1;
    let mut class = false;
    while i < b.len() && b[i] != b'\n' {
        match b[i] {
            b'\\' => i += 1,
            b'[' => class = true,
            b']' => class = false,
            b'/' if !class => break,
            _ => {}
        }
        i += 1;
    }
    i += 1;
    while i < b.len() && b[i].is_ascii_alphabetic() {
        i += 1;
    }
    i.min(b.len())
}

#[cfg(test)]
mod tests {
    use super::rewrite;

    #[test]
    fn wraps_for_in_objects_only() {
        assert_eq!(rewrite("for (var k in o) f(k);"), "for (var k in __forIn(o)) f(k);");
        assert_eq!(rewrite("for (k in a.b[c(1)]) {}"), "for (k in __forIn(a.b[c(1)])) {}");
        assert_eq!(rewrite("for (var i = 0; i < n; i++) {}"), "for (var i = 0; i < n; i++) {}");
        assert_eq!(rewrite("for (var i = 0; 'x' in o; ) {}"), "for (var i = 0; 'x' in o; ) {}");
        assert_eq!(rewrite("if ('k' in o) x();"), "if ('k' in o) x();");
        assert_eq!(rewrite("for (var x of y) {}"), "for (var x of y) {}");
    }

    #[test]
    fn leaves_strings_comments_and_regexes_alone() {
        let s = "var e = \"for (k in o) {}\"; // for (k in o)\n/* for (k in o) */ var r = /for (k in o)/g;";
        assert_eq!(rewrite(s), s);
        assert_eq!(rewrite("x = a / b; for (k in o) {}"), "x = a / b; for (k in __forIn(o)) {}");
        let s = "if (true) /for (k in o)/.test(s); `${`for (k in o)`}`";
        assert_eq!(rewrite(s), s);
        assert_eq!(rewrite("if (f(1)) /for (k in o)/.test(s);"), "if (f(1)) /for (k in o)/.test(s);");
        assert_eq!(rewrite("x = (a) / b; for (k in o) x / 2;"), "x = (a) / b; for (k in __forIn(o)) x / 2;");
        assert_eq!(rewrite("for (o.in in p) {}"), "for (o.in in __forIn(p)) {}");
    }

    #[test]
    fn nested_loops() {
        assert_eq!(rewrite("for (a in x) for (b in y[a]) {}"), "for (a in __forIn(x)) for (b in __forIn(y[a])) {}");
        assert_eq!(rewrite("for (a in f(function () { for (b in y) {} })) {}"), "for (a in __forIn(f(function () { for (b in __forIn(y)) {} }))) {}");
    }
}
