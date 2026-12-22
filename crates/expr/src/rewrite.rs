//! Source-to-source rewrite that gives JavaScript After Effects' array maths.
//!
//! AE's legacy expression engine lets `+ - * /` operate on arrays (`value + [10, 0]`,
//! `[1, 2] * 2`). We get the same by rewriting every binary `+ - * /` into a helper call
//! (`__add(a, b)`, `__sub`, `__mul`, `__div`) and unary minus into `__neg(a)`; the helpers fall
//! back to the native operator for numbers and strings, so string concatenation is unchanged.
//! Compound assignments (`x += [1, 0]`) become `x = __add(x, (…))`.
//!
//! The rewriter is a small tokenizer plus a precedence-aware operand/chain parser over bracket
//! groups. It is deliberately lenient: anything it does not understand is copied verbatim, and
//! every newline is preserved so the engine's error line numbers match the user's text.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Ident,
    Num,
    Str,
    Template,
    Regex,
    Punct,
}

#[derive(Clone, Debug)]
struct Tok {
    kind: Kind,
    text: String,
    /// Whitespace (comments become spaces/newlines) before the token.
    ws: String,
    /// A line break precedes the token.
    nl: bool,
}

impl Tok {
    fn is(&self, p: &str) -> bool {
        self.kind == Kind::Punct && self.text == p
    }
    fn is_kw(&self, k: &[&str]) -> bool {
        self.kind == Kind::Ident && k.contains(&self.text.as_str())
    }
}

enum Item {
    Tok(Tok),
    Group { open: Tok, inner: Vec<Item>, close: Option<Tok> },
}

impl Item {
    fn tok(&self) -> Option<&Tok> {
        if let Item::Tok(t) = self { Some(t) } else { None }
    }
    fn is(&self, p: &str) -> bool {
        self.tok().is_some_and(|t| t.is(p))
    }
    fn group(&self) -> Option<&str> {
        if let Item::Group { open, .. } = self { Some(open.text.as_str()) } else { None }
    }
    fn ws(&self) -> &str {
        match self {
            Item::Tok(t) => &t.ws,
            Item::Group { open, .. } => &open.ws,
        }
    }
    fn nl(&self) -> bool {
        match self {
            Item::Tok(t) => t.nl,
            Item::Group { open, .. } => open.nl,
        }
    }
}

/// Keywords that end an operand chain (statement or lower-precedence syntax).
const DELIM_KW: &[&str] = &[
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "do",
    "else",
    "export",
    "extends",
    "finally",
    "for",
    "if",
    "import",
    "in",
    "instanceof",
    "let",
    "return",
    "switch",
    "throw",
    "try",
    "var",
    "while",
    "with",
    "yield",
    "of",
];
/// Prefix operators spelled as keywords.
const PREFIX_KW: &[&str] = &["typeof", "void", "delete", "await", "new"];
/// Keywords followed by a parenthesised header that is not an operand.
const HEADER_KW: &[&str] = &["if", "while", "for", "switch", "catch", "with"];

const PUNCT: &[&str] = &[
    ">>>=", "...", "===", "!==", "**=", "<<=", ">>=", ">>>", "&&=", "||=", "??=", "=>", "==", "!=", "<=", ">=", "&&", "||", "??", "?.", "++", "--", "+=", "-=",
    "*=", "/=", "%=", "&=", "|=", "^=", "**", "<<", ">>",
];

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || c == '$' || (!c.is_ascii() && !is_space(c))
}
fn is_ident_part(c: char) -> bool {
    is_ident_start(c) || c.is_ascii_digit()
}

/// JavaScript's white space and line terminators (ECMAScript, "White Space" and "Line
/// Terminators"): tab, vertical tab, form feed, U+FEFF, the space separators (Unicode category
/// Zs) and the line breaks. Not Rust's `char::is_whitespace`, which leaves out U+FEFF and takes
/// in U+0085.
fn is_space(c: char) -> bool {
    matches!(c, '\t' | '\u{b}' | '\u{c}' | ' ' | '\u{a0}' | '\u{feff}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\r')
        || is_line_break(c)
}

/// The length of a `\u0061` or `\u{61}` escape at `i`, which JavaScript allows in a name; 0 if
/// there is none. A braced one may have any number of digits, leading zeros included, up to
/// U+10FFFF.
fn ident_escape_len(c: &[char], i: usize) -> usize {
    if c.get(i) != Some(&'\\') || c.get(i + 1) != Some(&'u') {
        return 0;
    }
    if c.get(i + 2) == Some(&'{') {
        let hex = c.get(i + 3..).unwrap_or_default();
        let digits = hex.iter().take_while(|h| h.is_ascii_hexdigit()).count();
        let ok = digits > 0 && hex.get(digits) == Some(&'}') && escape_value(&hex[..digits]).is_some();
        return if ok { digits + 4 } else { 0 };
    }
    if c.len() >= i + 6 && c[i + 2..i + 6].iter().all(char::is_ascii_hexdigit) { 6 } else { 0 }
}

/// The code point an escape's hex digits give, if they give one (up to U+10FFFF).
fn escape_value(hex: &[char]) -> Option<char> {
    let mut v: u32 = 0;
    for h in hex {
        v = v.checked_mul(16)?.checked_add(h.to_digit(16)?)?;
        if v > 0x10_FFFF {
            return None;
        }
    }
    char::from_u32(v)
}

/// Can a `/` after the tokens so far start a regular expression literal?
fn regex_allowed(prev: &[Tok]) -> bool {
    let Some(t) = prev.last() else { return true };
    match t.kind {
        Kind::Num | Kind::Str | Kind::Template | Kind::Regex => false,
        // A keyword after `.`, `?.` or `#` is a member's name (`o.default / 2`): a value.
        Kind::Ident if is_member_name(prev, prev.len() - 1) => false,
        // `of` is a keyword only between a loop's target and its iterable (`for (x of /a/.exec(s))`);
        // anywhere else it is a name (`var of = 6; of / 2`). `let` cannot be followed by a regex, so
        // it is a name wherever a `/` follows it. (`yield` and `await` can be either, which only a
        // parse could tell apart: they stay keywords.)
        // The target before it may be a keyword-named member (`for (o.default of /a/.exec(s))`).
        Kind::Ident if t.is_kw(&["of"]) => prev.len().checked_sub(2).is_some_and(|k| ends_value(&prev[k]) || is_member_name(prev, k)),
        Kind::Ident if t.is_kw(&["let"]) => false,
        Kind::Ident => t.is_kw(DELIM_KW) || t.is_kw(PREFIX_KW),
        Kind::Punct => !matches!(t.text.as_str(), ")" | "]" | "}" | "++" | "--"),
    }
}

/// Is the token at `i` a member's name (`a.x`, `a?.x`, `this.#x`)?
fn is_member_name(toks: &[Tok], i: usize) -> bool {
    i.checked_sub(1).is_some_and(|k| toks[k].is(".") || toks[k].is("?.") || toks[k].is("#"))
}

fn skip_string(c: &[char], mut i: usize) -> usize {
    let q = c[i];
    i += 1;
    while i < c.len() && c[i] != q && c[i] != '\n' {
        if c[i] == '\\' {
            i += 1;
        }
        i += 1;
    }
    (i + 1).min(c.len())
}

/// The index in `c` where the name that ends at `at` (inclusive) starts.
fn word_start(c: &[char], at: usize) -> usize {
    let mut b = at;
    while b > 0 && is_ident_part(c[b - 1]) {
        b -= 1;
    }
    b
}

/// The index of the last character of code before `end` and from `floor` on (where the code of
/// the substitution starts: the template text before it is no code), if any. White space and
/// comments, block and line ones, are skipped (`o./*c*/typeof` and `o.// c⏎typeof` are members).
/// `end` is in code.
fn code_before(c: &[char], floor: usize, end: usize) -> Option<usize> {
    let mut k = end.min(c.len());
    while k > floor {
        k -= 1;
        if is_line_break(c[k]) {
            // The line before ends here: from its line comment on, if it has one, it is no code.
            if let Some(s) = line_comment_start(c, floor, k) {
                k = s;
            }
        } else if c[k] == '/' && k > floor && c[k - 1] == '*' {
            match block_comment_start(c, floor, k - 1) {
                Some(s) => k = s,
                None => return Some(k),
            }
        } else if !is_space(c[k]) {
            return Some(k);
        }
    }
    None
}

/// Where the block comment whose `*/` is at `star` starts, from `floor` on: the first `/*` since
/// the `*/` before it (comments do not nest), `None` if there is none.
fn block_comment_start(c: &[char], floor: usize, star: usize) -> Option<usize> {
    let mut open = None;
    let mut j = star;
    while j > floor {
        j -= 1;
        if c[j] == '/' && c.get(j + 1) == Some(&'*') && j + 1 < star {
            open = Some(j);
        } else if c[j] == '*' && c.get(j + 1) == Some(&'/') && open.is_none_or(|o| j + 1 < o) {
            break;
        }
    }
    open
}

/// Where the line comment of the line that ends at the line break at `br` starts, if it has one:
/// the first `//` in it (from `floor` on) that is in no string and no block comment.
fn line_comment_start(c: &[char], floor: usize, br: usize) -> Option<usize> {
    let mut i = (floor..br).rev().find(|&k| is_line_break(c[k])).map_or(floor, |k| k + 1);
    while i < br {
        match c[i] {
            '\'' | '"' | '`' => {
                let q = c[i];
                i += 1;
                while i < br && c[i] != q {
                    i += if c[i] == '\\' { 2 } else { 1 };
                }
            }
            '/' if c.get(i + 1) == Some(&'/') => return Some(i),
            '/' if c.get(i + 1) == Some(&'*') => {
                i += 2;
                while i < br && !(c[i] == '*' && c.get(i + 1) == Some(&'/')) {
                    i += 1;
                }
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Is the name that starts at `start` a member's name (`a.x`, `a?.x`, `this.#x`)? A `...` is not.
/// `floor` is where the code it is in starts (see [`code_before`]).
fn member_at(c: &[char], floor: usize, start: usize) -> bool {
    code_before(c, floor, start).is_some_and(|k| c[k] == '#' || (c[k] == '.' && !(k > 0 && c[k - 1] == '.')))
}

/// Does the name `word` at `start` end a value (`o.default`, `x`), not a keyword that takes an operand?
fn word_ends_value(c: &[char], floor: usize, start: usize, word: &str) -> bool {
    member_at(c, floor, start) || !(DELIM_KW.contains(&word) || PREFIX_KW.contains(&word))
}

/// Can a `/` after the character `prev` (at that index of `c`) start a regular expression? The
/// same question as [`regex_allowed`], read from characters: after an operator or a keyword
/// that takes an operand (`typeof /[/*]/`), yes; after a value, no. `floor` is where the code of
/// the substitution starts.
fn regex_may_start(c: &[char], floor: usize, prev: Option<(char, usize)>) -> bool {
    let Some((p, at)) = prev else { return true };
    if "(,=:[!&|?{;<>~^%*".contains(p) {
        return true;
    }
    if p == '+' || p == '-' {
        // `a++ / 2` divides.
        return !at.checked_sub(1).is_some_and(|k| c[k] == p);
    }
    if !is_ident_part(p) || at >= c.len() {
        return false;
    }
    let start = word_start(c, at);
    let word: String = c[start..=at].iter().collect();
    if member_at(c, floor, start) {
        return false;
    }
    match word.as_str() {
        "let" => false,
        // A keyword only after a loop's target (`for (x of /a/.exec(s))`); else a name.
        "of" => code_before(c, floor, start).is_some_and(|k| {
            let ch = c[k];
            if is_ident_part(ch) {
                let s = word_start(c, k);
                word_ends_value(c, floor, s, &c[s..=k].iter().collect::<String>())
            } else {
                matches!(ch, ')' | ']' | '}' | '\'' | '"' | '`')
            }
        }),
        w => DELIM_KW.contains(&w) || PREFIX_KW.contains(&w),
    }
}

/// For a `/` at `i` in the code of a template's `${…}`, which starts at `floor`: the index after
/// the comment or the regular expression literal that starts there, or `None` when it is a
/// division. `prev` is the last character of code before it (not white space, not a comment) and
/// its index, `None` at the start of the code. A `/` after something that ends a value is a
/// division; after something that cannot is the start of a regex, whose `/` or `*` inside
/// (`/\//`, `/[/*]/`) starts no comment.
fn skip_slash(c: &[char], i: usize, floor: usize, prev: Option<(char, usize)>) -> Option<usize> {
    match c.get(i + 1) {
        Some('*') => {
            let mut k = i + 2;
            while k < c.len() && !(c[k] == '*' && c.get(k + 1) == Some(&'/')) {
                k += 1;
            }
            Some((k + 2).min(c.len()))
        }
        Some('/') => {
            let mut k = i;
            while k < c.len() && !is_line_break(c[k]) {
                k += 1;
            }
            Some(k)
        }
        _ if regex_may_start(c, floor, prev) => Some(skip_regex(c, i)),
        _ => None,
    }
}

/// The index after the template literal that starts at `i`. A template inside a `${…}` is
/// followed on a stack, not by recursion (this runs on up to 4 MiB of text before any nesting
/// check): one entry per open template with the brace depth of its current substitution (0 while
/// in its text, where nothing is code: `` `${`http://x`}` `` has no comment), the last
/// character of code in that substitution and where its code starts.
fn skip_template(c: &[char], mut i: usize) -> usize {
    i += 1;
    let mut stack: Vec<(usize, Option<(char, usize)>, usize)> = vec![(0, None, i)];
    while i < c.len() {
        let Some(&(depth, prev, floor)) = stack.last() else { break };
        let top = stack.len() - 1;
        match c[i] {
            '\\' => i += 1,
            '`' if depth == 0 => {
                stack.pop();
                if stack.is_empty() {
                    return i + 1;
                }
            }
            '`' => stack.push((0, None, i + 1)),
            '$' if depth == 0 && c.get(i + 1) == Some(&'{') => {
                stack[top].0 = 1;
                stack[top].2 = i + 2;
                i += 1;
            }
            '{' if depth > 0 => stack[top].0 += 1,
            '}' if depth > 0 => stack[top].0 -= 1,
            '\'' | '"' if depth > 0 => {
                i = skip_string(c, i);
                stack[top].1 = Some(('"', i));
                continue;
            }
            // A brace in a comment or a regex closes nothing.
            '/' if depth > 0 => {
                if let Some(end) = skip_slash(c, i, floor, prev) {
                    if !matches!(c.get(i + 1), Some('*' | '/')) {
                        stack[top].1 = Some(('/', i));
                    }
                    i = end;
                    continue;
                }
            }
            _ => {}
        }
        // What the code of the template now open (after a nested one closed, the outer one) last held.
        if let Some(&ch) = c.get(i)
            && !ch.is_whitespace()
            && let Some(t) = stack.last_mut()
        {
            t.1 = Some((ch, i));
        }
        i += 1;
    }
    c.len()
}

fn skip_number(c: &[char], mut i: usize) -> usize {
    if c[i] == '0' && c.get(i + 1).is_some_and(|x| matches!(x, 'x' | 'X' | 'b' | 'B' | 'o' | 'O')) {
        i += 2;
        while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '_') {
            i += 1;
        }
        return i;
    }
    let mut seen_dot = false;
    while i < c.len() {
        let x = c[i];
        if x.is_ascii_digit() || x == '_' {
            i += 1;
        } else if x == '.' && !seen_dot {
            seen_dot = true;
            i += 1;
        } else if (x == 'e' || x == 'E') && c.get(i + 1).is_some_and(|y| y.is_ascii_digit() || *y == '+' || *y == '-') {
            i += 2;
            while i < c.len() && c[i].is_ascii_digit() {
                i += 1;
            }
            break;
        } else {
            break;
        }
    }
    if c.get(i) == Some(&'n') {
        i += 1;
    }
    i
}

fn skip_regex(c: &[char], mut i: usize) -> usize {
    i += 1;
    let mut class = false;
    while i < c.len() && c[i] != '\n' {
        match c[i] {
            '\\' => i += 1,
            '[' => class = true,
            ']' => class = false,
            '/' if !class => break,
            _ => {}
        }
        i += 1;
    }
    i += 1;
    while i < c.len() && is_ident_part(c[i]) {
        i += 1;
    }
    i.min(c.len())
}

fn punct_len(c: &[char], i: usize) -> usize {
    for p in PUNCT {
        let n = p.chars().count();
        if i + n <= c.len() && c[i..i + n].iter().copied().eq(p.chars()) {
            // `a?.5:b` is a conditional, not optional chaining.
            if *p == "?." && c.get(i + 2).is_some_and(|d| d.is_ascii_digit()) {
                return 1;
            }
            return n;
        }
    }
    1
}

fn tokenize(src: &str) -> (Vec<Tok>, String) {
    let c: Vec<char> = src.chars().collect();
    let (toks, ws, _) = lex(&c, 0, false);
    (toks, ws)
}

/// The tokens of `c` from `i`, and the white space after the last. With `to_close`, it stops at
/// the first `}` that closes no `{` of its own (the end of a template's `${…}`) and gives its
/// index too.
fn lex(c: &[char], mut i: usize, to_close: bool) -> (Vec<Tok>, String, Option<usize>) {
    let mut out: Vec<Tok> = Vec::new();
    let mut ws = String::new();
    let mut depth = 0usize;
    while i < c.len() {
        let ch = c[i];
        if is_space(ch) {
            ws.push(ch);
            i += 1;
            continue;
        }
        if ch == '/' && c.get(i + 1) == Some(&'/') {
            while i < c.len() && !is_line_break(c[i]) {
                i += 1;
            }
            ws.push(' ');
            continue;
        }
        if ch == '/' && c.get(i + 1) == Some(&'*') {
            i += 2;
            while i < c.len() && !(c[i] == '*' && c.get(i + 1) == Some(&'/')) {
                if c[i] == '\n' {
                    ws.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(c.len());
            ws.push(' ');
            continue;
        }
        let start = i;
        let kind = if ch == '"' || ch == '\'' {
            i = skip_string(c, i);
            Kind::Str
        } else if ch == '`' {
            i = skip_template(c, i);
            Kind::Template
        } else if ch.is_ascii_digit() || (ch == '.' && c.get(i + 1).is_some_and(|d| d.is_ascii_digit())) {
            i = skip_number(c, i);
            Kind::Num
        } else if is_ident_start(ch) || ident_escape_len(c, i) > 0 {
            loop {
                if i < c.len() && is_ident_part(c[i]) {
                    i += 1;
                } else if ident_escape_len(c, i) > 0 {
                    i += ident_escape_len(c, i);
                } else {
                    break;
                }
            }
            Kind::Ident
        } else if ch == '/' && regex_allowed(&out) {
            i = skip_regex(c, i);
            Kind::Regex
        } else {
            if to_close && ch == '{' {
                depth += 1;
            } else if to_close && ch == '}' {
                if depth == 0 {
                    return (out, ws, Some(i));
                }
                depth -= 1;
            }
            i += punct_len(c, i);
            Kind::Punct
        };
        let nl = ws.contains(is_line_break);
        out.push(Tok { kind, text: c[start..i].iter().collect(), ws: std::mem::take(&mut ws), nl });
    }
    (out, ws, None)
}

fn closer(open: &str) -> &'static str {
    match open {
        "(" => ")",
        "[" => "]",
        _ => "}",
    }
}

/// Bracket tree. Stray closers stay as plain tokens (the engine reports the syntax error).
fn build(toks: Vec<Tok>) -> Vec<Item> {
    let mut stack: Vec<(Tok, Vec<Item>)> = Vec::new();
    let mut cur: Vec<Item> = Vec::new();
    for t in toks {
        if t.kind == Kind::Punct && matches!(t.text.as_str(), "(" | "[" | "{") {
            stack.push((t, std::mem::take(&mut cur)));
        } else if t.kind == Kind::Punct
            && matches!(t.text.as_str(), ")" | "]" | "}")
            && stack.last().is_some_and(|(o, _)| closer(&o.text) == t.text)
            && let Some((open, parent)) = stack.pop()
        {
            let inner = std::mem::replace(&mut cur, parent);
            cur.push(Item::Group { open, inner, close: Some(t) });
        } else {
            cur.push(Item::Tok(t));
        }
    }
    while let Some((open, parent)) = stack.pop() {
        let inner = std::mem::replace(&mut cur, parent);
        cur.push(Item::Group { open, inner, close: None });
    }
    cur
}

/// A rewritten operand or expression: leading whitespace kept apart so helper calls start where
/// the expression did (keeps automatic semicolon insertion unchanged).
struct Piece {
    ws: String,
    body: String,
}

fn raw(item: &Item) -> Piece {
    match item {
        Item::Tok(t) => Piece { ws: t.ws.clone(), body: t.text.clone() },
        Item::Group { open, inner, close } => {
            let mut body = open.text.clone();
            body.push_str(&rewrite_seq(inner, open.text == "{"));
            if let Some(c) = close {
                body.push_str(&c.ws);
                body.push_str(&c.text);
            }
            Piece { ws: open.ws.clone(), body }
        }
    }
}

fn starts_operand(items: &[Item], i: usize) -> bool {
    match &items[i] {
        Item::Group { open, .. } => open.text != "{",
        Item::Tok(t) => match t.kind {
            Kind::Num | Kind::Str | Kind::Template | Kind::Regex => true,
            Kind::Ident => !t.is_kw(DELIM_KW),
            Kind::Punct => matches!(t.text.as_str(), "-" | "+" | "!" | "~" | "++" | "--"),
        },
    }
}

/// Parse one unary/postfix operand starting at `i`.
fn operand(items: &[Item], i: usize) -> Option<(Piece, usize)> {
    let first = items.get(i)?;
    if !starts_operand(items, i) {
        return None;
    }
    // Prefix operators.
    if let Some(t) = first.tok()
        && (t.kind == Kind::Punct || t.is_kw(PREFIX_KW))
    {
        let (inner, j) = operand(items, i + 1)?;
        let body = if t.is("-") {
            if items[i + 1].tok().is_some_and(|n| n.kind == Kind::Num) {
                format!("-{}{}", inner.ws, inner.body)
            } else {
                format!("__neg({}{})", inner.ws, inner.body)
            }
        } else {
            let sep = if t.kind == Kind::Ident && inner.ws.is_empty() { " " } else { "" };
            format!("{}{sep}{}{}", t.text, inner.ws, inner.body)
        };
        return Some((Piece { ws: t.ws.clone(), body }, j));
    }
    let (mut p, mut j) = if is_function(first) { function_atom(items, i) } else { (raw(first), i + 1) };
    // Postfix: member access, calls, indexing, tagged templates, `x++`.
    while let Some(it) = items.get(j) {
        let member = it.is(".") || it.is("?.");
        let call = matches!(it.group(), Some("(" | "[")) || it.tok().is_some_and(|t| t.kind == Kind::Template);
        let incr = (it.is("++") || it.is("--")) && !it.nl();
        if !(member || call || incr) {
            break;
        }
        push(&mut p, it);
        j += 1;
        if member
            && let Some(n) = items.get(j)
            && (n.tok().is_some_and(|t| t.kind == Kind::Ident) || matches!(n.group(), Some("(" | "[")))
        {
            push(&mut p, n);
            j += 1;
        }
    }
    // Exponentiation binds tighter than `*` and is right-associative: keep it native.
    if items.get(j).is_some_and(|x| x.is("**"))
        && let Some((rhs, k)) = operand(items, j + 1)
    {
        p.body.push_str(items[j].ws());
        p.body.push_str("**");
        p.body.push_str(&rhs.ws);
        p.body.push_str(&rhs.body);
        j = k;
    }
    Some((p, j))
}

fn is_function(item: &Item) -> bool {
    item.tok().is_some_and(|t| t.is_kw(&["function"]))
}

/// `function [*] [name] (args) { body }` from the `function` keyword at `i`, as one atom.
fn function_atom(items: &[Item], i: usize) -> (Piece, usize) {
    let Some(first) = items.get(i) else {
        // Unreachable for callers (they pass a `function` item); still advance so no loop stalls.
        return (Piece { ws: String::new(), body: String::new() }, i.saturating_add(1));
    };
    let mut p = raw(first);
    let mut j = i + 1;
    if items.get(j).is_some_and(|x| x.is("*")) {
        push(&mut p, &items[j]);
        j += 1;
    }
    if items.get(j).and_then(Item::tok).is_some_and(|t| t.kind == Kind::Ident) {
        push(&mut p, &items[j]);
        j += 1;
    }
    for g in ["(", "{"] {
        if items.get(j).and_then(Item::group) == Some(g) {
            push(&mut p, &items[j]);
            j += 1;
        }
    }
    (p, j)
}

/// Is the `function` keyword at `i` at the start of a statement, so a function declaration
/// (ECMAScript: an expression statement cannot start with `function`)? A declaration ends at its
/// `}`: whatever follows is a new statement, never an operand of it. `stmts` says whether
/// `items` is a statement list (the whole expression or a `{ … }` block) rather than the inside
/// of `( … )` or `[ … ]`.
fn at_statement_start(items: &[Item], i: usize, stmts: bool) -> bool {
    // `async function`: the statement starts at `async` (no line break may come between them).
    let is_async = |k: usize| items.get(k).and_then(Item::tok).is_some_and(|a| a.is_kw(&["async"]));
    let at = match i.checked_sub(1) {
        Some(k) if is_async(k) && !items.get(i).is_some_and(Item::nl) => k,
        _ => i,
    };
    let Some(prev) = at.checked_sub(1).and_then(|k| items.get(k)) else {
        return stmts;
    };
    match prev {
        // A block, an `if (…)`/`while (…)` header or a value the line break ends.
        Item::Group { .. } => true,
        // Known limit: after a label, `case …:` or `default:` a declaration is still read as an
        // expression (that `:` cannot be told from an object literal's or a conditional's here).
        Item::Tok(t) => t.is(";") || t.is_kw(&["else", "do"]) || ends_value(t),
    }
}

fn push(p: &mut Piece, item: &Item) {
    let r = raw(item);
    p.body.push_str(&r.ws);
    p.body.push_str(&r.body);
}

fn helper(op: &str) -> Option<&'static str> {
    Some(match op {
        "+" => "__add",
        "-" => "__sub",
        "*" => "__mul",
        "/" => "__div",
        _ => return None,
    })
}

/// Fold `a op b op c…` with `* / %` binding tighter than `+ -`.
fn fold(operands: Vec<Piece>, ops: Vec<(String, String)>) -> Piece {
    let mut terms: Vec<Piece> = Vec::new();
    let mut add_ops: Vec<(String, String)> = Vec::new();
    let mut it = operands.into_iter();
    let mut acc = it.next().unwrap_or(Piece { ws: String::new(), body: String::new() });
    for ((op, ws), rhs) in ops.into_iter().zip(it) {
        if op == "+" || op == "-" {
            terms.push(acc);
            add_ops.push((op, ws));
            acc = rhs;
        } else {
            acc = bin(acc, &op, &ws, rhs);
        }
    }
    terms.push(acc);
    let mut it = terms.into_iter();
    let mut acc = it.next().unwrap_or(Piece { ws: String::new(), body: String::new() });
    for ((op, ws), rhs) in add_ops.into_iter().zip(it) {
        acc = bin(acc, &op, &ws, rhs);
    }
    acc
}

fn bin(a: Piece, op: &str, op_ws: &str, b: Piece) -> Piece {
    let body = match helper(op) {
        Some(h) => format!("{h}({}, {op_ws}{}{})", a.body, b.ws, b.body),
        None => format!("({}{op_ws}{op}{}{})", a.body, b.ws, b.body),
    };
    Piece { ws: a.ws, body }
}

fn is_arith(item: &Item) -> bool {
    item.tok().is_some_and(|t| t.kind == Kind::Punct && matches!(t.text.as_str(), "+" | "-" | "*" | "/" | "%"))
}

/// Parse `operand (op operand)*` from `i`.
fn chain(items: &[Item], i: usize) -> Option<(Piece, usize)> {
    let (first, mut j) = operand(items, i)?;
    let mut operands = vec![first];
    let mut ops = Vec::new();
    while let Some(op) = items.get(j).filter(|x| is_arith(x)).and_then(Item::tok) {
        let Some((rhs, k)) = operand(items, j + 1) else { break };
        ops.push((op.text.clone(), op.ws.clone()));
        operands.push(rhs);
        j = k;
    }
    Some((fold(operands, ops), j))
}

/// End of the right-hand side of an assignment starting at `i`.
fn assignment_end(items: &[Item], i: usize) -> usize {
    let mut j = i;
    while j < items.len() {
        let it = &items[j];
        if it.is(";") || it.is(",") {
            break;
        }
        if j > i && it.nl() && !items.get(j - 1).is_some_and(|p| p.tok().is_some_and(|t| t.kind == Kind::Punct && !t.is(")") && !t.is("]"))) {
            break;
        }
        j += 1;
    }
    j
}

/// Rewrite a sequence of items. `stmts`: the sequence is a statement list (the whole expression
/// or the inside of `{ … }`), not the inside of `( … )` or `[ … ]`.
fn rewrite_seq(items: &[Item], stmts: bool) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < items.len() {
        let it = &items[i];
        if it.tok().is_some_and(|t| t.is_kw(HEADER_KW)) && items.get(i + 1).and_then(Item::group) == Some("(") {
            push_piece(&mut out, raw(it));
            push_piece(&mut out, raw(&items[i + 1]));
            i += 2;
            continue;
        }
        // A function declaration ends at its `}` (#3212): `function f() {}\n-1` is two statements,
        // so the next line must not become an operand (`__sub(function f() {}, 1)` is NaN).
        if is_function(it) && at_statement_start(items, i, stmts) {
            let (p, j) = function_atom(items, i);
            push_piece(&mut out, p);
            i = j;
            continue;
        }
        if let Some((p, j)) = chain(items, i) {
            // Compound assignment: `x += v` → `x = __add(x, (v))` (the target is evaluated twice,
            // which only matters for targets with side effects).
            if let Some(op) = items.get(j).and_then(Item::tok).filter(|t| t.kind == Kind::Punct && matches!(t.text.as_str(), "+=" | "-=" | "*=" | "/=")) {
                let end = assignment_end(items, j + 1);
                let rhs = rewrite_seq(&items[j + 1..end], false);
                let h = helper(&op.text[..1]).unwrap_or("__add");
                let target = compound_assignment_target(items, i, j);
                out.push_str(&p.ws);
                out.push_str(&format!("{target} ={}{h}({target}, ({rhs}))", op.ws));
                i = end;
                continue;
            }
            push_piece(&mut out, p);
            i = j;
        } else {
            push_piece(&mut out, raw(it));
            i += 1;
        }
    }
    out
}

fn raw_ref(item: &Item) -> String {
    match item {
        Item::Tok(t) => format!("{}{}", t.ws, t.text),
        Item::Group { open, inner, close } => {
            let mut out = format!("{}{}", open.ws, open.text);
            if has_assign(inner) {
                // shortcut: nested assignments stay verbatim (rewriting them would double per level), so arithmetic beside them is not array-aware
                for item in inner {
                    out.push_str(&raw_ref(item));
                }
            } else {
                out.push_str(&rewrite_seq(inner, open.text == "{"));
            }
            if let Some(close) = close {
                out.push_str(&close.text);
            }
            out
        }
    }
}

fn has_assign(items: &[Item]) -> bool {
    items.iter().any(|it| match it {
        Item::Tok(t) => ASSIGN.contains(&t.text.as_str()),
        Item::Group { inner, .. } => has_assign(inner),
    })
}

fn push_piece(out: &mut String, p: Piece) {
    out.push_str(&p.ws);
    out.push_str(&p.body);
}

/// The deepest nesting an expression may have, in levels of brackets, before and after the
/// rewrite (which nests a call per arithmetic operator). The JavaScript parser and compiler
/// recurse per level and a 2 MiB thread overflows its stack (aborting the app) at about 75
/// nested brackets, so deeper expressions are rejected with an error instead. Constructs that
/// nest without brackets count as part of a level (`too_nested`).
pub const MAX_NESTING: usize = 32;
/// Hard limit on bytes emitted by the array-math source rewrite.
pub const MAX_REWRITTEN_BYTES: usize = 4 * 1024 * 1024;

fn over_rewrite_limit(text: &str) -> bool {
    text.len() > MAX_REWRITTEN_BYTES
}

fn compound_assignment_target(items: &[Item], start: usize, end: usize) -> String {
    // Rewriting the whole left side duplicates nested computed assignment targets. Keep the
    // original target syntax for both reads/writes; source length is bounded above.
    items[start..end].iter().map(raw_ref).collect()
}

/// Stack cost of one level of brackets (also of a template substitution, a regex group and a
/// prefix operator, which cost the parser about as much or are never chained in real code).
const LEVEL: usize = 256;
/// Stack cost of a construct the parser recurses on without a bracket: `?:`, `=>`, assignments,
/// `**`, `||`, labels, `if`/`else`/`while`/`for`/`with`/`do` without a block (about 1/8 of a
/// bracket: 256 of them in a row are allowed; boa overflows from about 750).
const HEAVY: usize = 32;
/// Stack cost of a link in a left-deep chain (binary operators, member access, calls, indexing,
/// the comma operator): the tree is built in a loop but compiled recursively (overflows from
/// about 3 800 links).
const LIGHT: usize = 6;

/// One bracket level of `too_nested`'s walk.
#[derive(Default)]
struct Level {
    /// `[`: commas separate elements (a loop in the parser), not operands.
    array: bool,
    /// Cost of the chains of the current statement or element.
    chain: usize,
    /// Comma operators so far in the current statement.
    commas: usize,
    /// `else` branches in a row: `if … else if … else if …` nests even across `;`.
    elses: usize,
    /// The next token starts a statement.
    fresh: bool,
}

impl Level {
    fn boundary(&mut self) {
        self.chain = 0;
        self.commas = 0;
        self.fresh = true;
    }
}

const ASSIGN: &[&str] = &["=", "+=", "-=", "*=", "/=", "%=", "**=", "<<=", ">>=", ">>>=", "&=", "|=", "^=", "&&=", "||=", "??="];

/// Can `t` end an expression statement (so a line break after it may end the statement)?
fn ends_value(t: &Tok) -> bool {
    match t.kind {
        Kind::Num | Kind::Str | Kind::Template | Kind::Regex => true,
        Kind::Ident => !t.is_kw(DELIM_KW) && !t.is_kw(PREFIX_KW),
        Kind::Punct => matches!(t.text.as_str(), ")" | "]" | "}" | "++" | "--"),
    }
}

/// Can `t` only start a new statement after a value (automatic semicolon insertion)?
fn starts_statement(t: &Tok) -> bool {
    match t.kind {
        Kind::Num | Kind::Str => true,
        Kind::Ident => !t.is_kw(&["in", "instanceof", "of"]),
        Kind::Punct => matches!(t.text.as_str(), "{" | "!" | "~" | "++" | "--"),
        Kind::Template | Kind::Regex => false,
    }
}

/// Bracket depth inside a template literal (its `${…}` substitutions) or a regex (its groups).
fn inner_depth(text: &str) -> usize {
    let (mut d, mut max) = (0usize, 0usize);
    for c in text.chars() {
        match c {
            '(' | '[' | '{' => d += 1,
            ')' | ']' | '}' => d = d.saturating_sub(1),
            _ => {}
        }
        max = max.max(d);
    }
    max
}

/// The code of a template literal's `${…}` substitutions (the outermost ones).
fn substitutions(template: &str) -> Vec<String> {
    let c: Vec<char> = template.chars().collect();
    let mut out = vec![];
    let mut i = 1;
    while i < c.len() {
        match c[i] {
            '\\' => i += 2,
            '$' if c.get(i + 1) == Some(&'{') => {
                let start = i + 2;
                let (mut j, mut depth) = (start, 0usize);
                let mut prev: Option<(char, usize)> = None;
                while j < c.len() {
                    match c[j] {
                        '{' => depth += 1,
                        '}' if depth == 0 => break,
                        '}' => depth -= 1,
                        '\'' | '"' => {
                            j = skip_string(&c, j);
                            prev = Some(('"', j));
                            continue;
                        }
                        '`' => {
                            j = skip_template(&c, j);
                            prev = Some(('`', j));
                            continue;
                        }
                        // A brace in a comment or a regex closes nothing.
                        '/' => {
                            if let Some(end) = skip_slash(&c, j, start, prev) {
                                if !matches!(c.get(j + 1), Some('*' | '/')) {
                                    prev = Some(('/', j));
                                }
                                j = end;
                                continue;
                            }
                        }
                        // An escaped character (in a name, a regex) is no comment or brace.
                        '\\' => {
                            prev = Some(('\\', j));
                            j += 2;
                            continue;
                        }
                        _ => {}
                    }
                    if !c[j].is_whitespace() {
                        prev = Some((c[j], j));
                    }
                    j += 1;
                }
                out.push(c.get(start..j.min(c.len())).unwrap_or_default().iter().collect());
                i = j + 1;
            }
            _ => i += 1,
        }
    }
    out
}

/// Whether `toks` nest deeper than [`MAX_NESTING`] levels: an estimate of the parser's stack
/// use, summing brackets, runs of prefix operators and, per bracket level, the chains of the
/// current statement (or array element) weighted by what each link costs the parser.
fn too_nested(toks: &[Tok]) -> bool {
    too_nested_from(toks, 0)
}

/// `too_nested` for code that already sits `base` deep (a template substitution).
fn too_nested_from(toks: &[Tok], base: usize) -> bool {
    let mut levels = vec![Level::default()];
    let mut prefix = 0usize;
    let mut prev: Option<&Tok> = None;
    for t in toks {
        let p = t.kind == Kind::Punct;
        if let Some(l) = levels.last_mut() {
            if t.nl && prev.is_some_and(ends_value) && starts_statement(t) {
                l.boundary();
            }
            if l.fresh {
                if !t.is_kw(&["else"]) {
                    l.elses = 0;
                }
                l.fresh = false;
            }
        }
        let mut inner = 0;
        if p && matches!(t.text.as_str(), "(" | "[" | "{") {
            // A call or index is a link in its chain too (`f()()()…`).
            if t.text != "{"
                && let Some(l) = levels.last_mut()
            {
                l.chain = l.chain.saturating_add(LIGHT);
            }
            levels.push(Level { array: t.text == "[", ..Level::default() });
        } else if p && matches!(t.text.as_str(), ")" | "]" | "}") {
            if levels.len() > 1 {
                levels.pop();
            }
        } else if let Some(l) = levels.last_mut() {
            if t.is(";") {
                l.boundary();
            } else if t.is(",") {
                l.commas += usize::from(!l.array);
                l.chain = l.commas.saturating_mul(LIGHT);
            } else if t.is_kw(&["else"]) {
                l.elses += 1;
            } else if (p && (matches!(t.text.as_str(), "?" | ":" | "=>" | "**" | "||") || ASSIGN.contains(&t.text.as_str())))
                || t.is_kw(&["if", "while", "for", "with", "do"])
            {
                l.chain = l.chain.saturating_add(HEAVY);
            } else if p || t.is_kw(&["in", "instanceof"]) {
                l.chain = l.chain.saturating_add(LIGHT);
            } else if matches!(t.kind, Kind::Template | Kind::Regex) {
                // A tagged template is a link like a call.
                l.chain = l.chain.saturating_add(LIGHT);
                inner = inner_depth(&t.text);
            }
        }
        let is_prefix = (p && matches!(t.text.as_str(), "!" | "~" | "-" | "+" | "++" | "--")) || t.is_kw(&["typeof", "void", "delete", "new", "await"]);
        prefix = if is_prefix { prefix + 1 } else { 0 };
        let mut cost = (levels.len() - 1 + prefix + inner).saturating_mul(LEVEL).saturating_add(base);
        for l in &levels {
            cost = cost.saturating_add(l.chain).saturating_add(l.elses.saturating_mul(HEAVY));
        }
        if cost > MAX_NESTING * LEVEL {
            return true;
        }
        // The code inside `${…}` is parsed like any other, one level deeper (the depth check
        // above bounds this recursion).
        if t.kind == Kind::Template
            && t.text.contains("${")
            && substitutions(&t.text)
                .iter()
                .any(|sub| too_nested_from(&tokenize(sub).0, cost.saturating_sub(inner.saturating_mul(LEVEL)).saturating_add(LEVEL)))
        {
            return true;
        }
        prev = Some(t);
    }
    false
}

/// An error when `src` nests deeper than [`MAX_NESTING`] levels (before or after the rewrite).
pub fn check_nesting(src: &str) -> Result<(), String> {
    if over_rewrite_limit(src) {
        return Err(too_large());
    }
    let src = &line_breaks_as_newlines(src);
    let (toks, tail) = tokenize(src);
    if too_nested(&toks) {
        return Err(too_deep());
    }
    let mut out = rewrite_seq(&build(toks), true);
    out.push_str(&tail);
    if over_rewrite_limit(&out) {
        return Err(too_large());
    }
    if too_nested(&tokenize(&out).0) {
        return Err(too_deep());
    }
    Ok(())
}

/// An error when plain JavaScript `src` (not rewritten: what `eval` and `Function` get at run
/// time) nests deeper than [`MAX_NESTING`] levels.
pub fn check_plain_nesting(src: &str) -> Result<(), String> {
    if too_nested(&tokenize(&line_breaks_as_newlines(src)).0) { Err(too_deep()) } else { Ok(()) }
}

fn too_deep() -> String {
    format!("Error: expression is nested too deeply (more than {MAX_NESTING} levels of brackets, or too long a chain of operators)")
}

/// `\r\n` and a lone `\r` as `\n`. After Effects stores expressions with `\r` line breaks (Mac
/// line endings), so a `// comment` in an expression from a project file would otherwise run to
/// the end of the text and swallow every line after it. This is safe everywhere, literals
/// included: JavaScript doesn't allow a raw `\r` in a quoted string, and reads a template's `\r\n`
/// and `\r` as `\n`. U+2028 and U+2029 are left alone, because strings and templates keep them;
/// the tokenizer ends a line comment at them instead. Each line break stays one line break, so
/// error line numbers don't move.
pub(crate) fn line_breaks_as_newlines(src: &str) -> String {
    if !src.contains('\r') {
        return src.to_string();
    }
    src.replace("\r\n", "\n").replace('\r', "\n")
}

/// JavaScript's line terminators (`\r` is gone by then: see [`line_breaks_as_newlines`]).
fn is_line_break(c: char) -> bool {
    matches!(c, '\n' | '\u{2028}' | '\u{2029}')
}

/// The names the expression may write: the ones its `var`s declare and the ones it assigns to by
/// name, anywhere in it (a function's included). Lenient like [`rewrite`], and on the side of too
/// many where it cannot tell, since a write it misses is dropped. A name it lists but is never
/// written still reads its value, but it is not free: the expression runs in a `with` scope, and
/// a plain call through the name gets that scope as `this` (see `Runtime::script`).
pub fn written_names(src: &str) -> Vec<String> {
    if over_rewrite_limit(src) {
        return Vec::new();
    }
    let (toks, _) = tokenize(&line_breaks_as_newlines(src));
    if too_nested(&toks) {
        return Vec::new();
    }
    let mut names = Names::default();
    collect_written(&build(toks), &mut names);
    names.list
}

/// The names found, in order, each once. The set keeps a long list cheap to check.
#[derive(Default)]
struct Names {
    list: Vec<String>,
    seen: std::collections::HashSet<String>,
}

impl Names {
    fn add(&mut self, t: &Tok) {
        if t.kind == Kind::Ident {
            let name = decode_ident(&t.text);
            if self.seen.insert(name.clone()) {
                self.list.push(name);
            }
        }
    }
}

/// An identifier's name with its `\u0061` and `\u{61}` escapes decoded: `var \u006cength`
/// declares `length`.
fn decode_ident(text: &str) -> String {
    if !text.contains('\\') {
        return text.to_string();
    }
    let c: Vec<char> = text.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        let n = ident_escape_len(&c, i);
        if n == 0 {
            out.push(c[i]);
            i += 1;
            continue;
        }
        let hex: Vec<char> = c[i + 2..i + n].iter().copied().filter(char::is_ascii_hexdigit).collect();
        out.extend(escape_value(&hex));
        i += n;
    }
    out
}

/// One pass over `items`, so a long expression costs time in proportion to its length: each item
/// is looked at once at its level, a group once more at most (a `for` header).
fn collect_written(items: &[Item], names: &mut Names) {
    // Inside a `var` statement, to its `;`, and whether the next item starts a declarator.
    let (mut decl, mut declarator) = (false, false);
    for (i, item) in items.iter().enumerate() {
        if item.is(";") {
            decl = false;
        }
        let declares = decl && declarator;
        match item {
            Item::Tok(t) if t.is_kw(&["var"]) => {
                (decl, declarator) = (true, true);
                continue;
            }
            Item::Tok(t) if t.kind == Kind::Template => template_written(t, names),
            Item::Tok(t) if t.kind == Kind::Ident && (declares || is_assigned(items, i)) => names.add(t),
            // `var [a, b]`, `[a, b] = …`, `({a} = …)`, `(a) = …`: every name in the pattern.
            Item::Group { inner, .. } if declares || is_assigned(items, i) => all_names(inner, names),
            Item::Group { open, inner, .. } => {
                if open.is("(") && i.checked_sub(1).and_then(|k| items[k].tok()).is_some_and(|p| p.is_kw(&["for"])) {
                    for_target(inner, names);
                }
                collect_written(inner, names);
            }
            _ => {}
        }
        if decl {
            declarator = item.is(",");
        }
    }
}

/// `for (a of …)`, `for ([a, b] in …)`: the names before the `of` or `in`.
fn for_target(head: &[Item], names: &mut Names) {
    if head.iter().any(|it| it.is(";")) {
        return;
    }
    if let Some(k) = head.iter().position(|it| it.tok().is_some_and(|t| t.is_kw(&["of", "in"]))) {
        all_names(&head[..k], names);
    }
}

/// The names a template literal's `${…}` substitutions may write. The tokenizer reads each
/// substitution, so a `}` in a string, comment or template inside it ends nothing, and its code is
/// scanned like the rest; the template's text is no code. Where a substitution's end is not
/// certain, every name from its start to the token's end is listed instead: when it holds a `/`
/// (which the tokenizer can take for a regex or a division wrongly), a template with substitutions
/// of its own (whose end `skip_template` finds from the characters alone, taking a `/` for a regex
/// or a division by the character before it) or an HTML-like
/// comment (`<!--`, `-->`), and when the template ends before its token does.
fn template_written(t: &Tok, names: &mut Names) {
    if !t.text.contains("${") {
        return;
    }
    let c: Vec<char> = t.text.chars().collect();
    let mut i = 1;
    while i < c.len() {
        match c[i] {
            '\\' => i += 2,
            '`' => {
                every_name(c.get(i + 1..).unwrap_or_default(), names);
                return;
            }
            '$' if c.get(i + 1) == Some(&'{') => {
                let start = i + 2;
                match lex(&c, start, true) {
                    (toks, _, Some(end)) if certain_end(&toks, &c[start..end]) => {
                        collect_written(&build(toks), names);
                        i = end + 1;
                    }
                    _ => {
                        every_name(c.get(start..).unwrap_or_default(), names);
                        return;
                    }
                }
            }
            _ => i += 1,
        }
    }
}

/// Does the tokenizer surely find where a substitution with these tokens and this code ends?
fn certain_end(toks: &[Tok], code: &[char]) -> bool {
    let html_comment = code.windows(4).any(|w| w == ['<', '!', '-', '-']) || code.windows(3).any(|w| w == ['-', '-', '>']);
    !html_comment
        && toks.iter().all(|t| match t.kind {
            Kind::Regex => false,
            Kind::Punct => !t.text.starts_with('/'),
            Kind::Template => !t.text.contains("${"),
            _ => true,
        })
}

/// Every name in `c`, a template's text and code alike.
fn every_name(c: &[char], names: &mut Names) {
    let mut i = 0;
    while i < c.len() {
        if is_ident_start(c[i]) || ident_escape_len(c, i) > 0 {
            let start = i;
            loop {
                if i < c.len() && is_ident_part(c[i]) {
                    i += 1;
                } else if ident_escape_len(c, i) > 0 {
                    i += ident_escape_len(c, i);
                } else {
                    break;
                }
            }
            names.add(&Tok { kind: Kind::Ident, text: c[start..i].iter().collect(), ws: String::new(), nl: false });
        } else if c[i].is_ascii_digit() {
            while i < c.len() && is_ident_part(c[i]) {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
}

/// The names in an assignment pattern (or a `for` head) that may be its targets: every name but a
/// member's (`a.x`) and one the pattern calls, reads a member of, indexes or tags (`f()`, `a.b`,
/// `a[0]`, `` t`…` ``), which no target is followed by. The other names its defaults and computed
/// keys read are listed too: never written, they cost the expression a `with` scope (see
/// `Runtime::script`).
fn all_names(items: &[Item], names: &mut Names) {
    for (i, item) in items.iter().enumerate() {
        match item {
            Item::Tok(t) if t.kind == Kind::Template => template_written(t, names),
            Item::Tok(t) if !after_dot(items, i) && !used_as_value(items.get(i + 1)) => names.add(t),
            Item::Tok(_) => {}
            Item::Group { inner, .. } => all_names(inner, names),
        }
    }
}

/// Does `next`, after a name, make it a value read rather than a target: a call, member access,
/// index or tagged template?
fn used_as_value(next: Option<&Item>) -> bool {
    next.is_some_and(|n| n.is(".") || n.is("?.") || matches!(n.group(), Some("(" | "[")) || n.tok().is_some_and(|t| t.kind == Kind::Template))
}

fn after_dot(items: &[Item], i: usize) -> bool {
    i.checked_sub(1).and_then(|k| items[k].tok()).is_some_and(|p| p.is(".") || p.is("?.") || p.is("#"))
}

/// Is the item at `i` the target of an assignment (`x = …`, `x += …`, `x++`, `--x`, `[x] = …`)
/// rather than a member of something (`a.x = …`)?
fn is_assigned(items: &[Item], i: usize) -> bool {
    const ASSIGN: &[&str] = &["=", "+=", "-=", "*=", "/=", "%=", "**=", "<<=", ">>=", ">>>=", "&=", "|=", "^=", "&&=", "||=", "??=", "++", "--"];
    if after_dot(items, i) {
        return false;
    }
    let prev = i.checked_sub(1).and_then(|k| items[k].tok());
    let next = items.get(i + 1).and_then(Item::tok);
    next.is_some_and(|n| n.kind == Kind::Punct && ASSIGN.contains(&n.text.as_str())) || prev.is_some_and(|p| p.is("++") || p.is("--"))
}

/// Rewrite an expression's source for array-aware arithmetic. Line breaks are preserved.
/// An expression nested deeper than [`MAX_NESTING`] becomes a `throw` of that error.
pub fn rewrite(src: &str) -> String {
    if over_rewrite_limit(src) {
        return throw_too_large();
    }
    let src = &line_breaks_as_newlines(src);
    let (toks, tail) = tokenize(src);
    if too_nested(&toks) {
        return throw_too_deep();
    }
    let mut out = rewrite_seq(&build(toks), true);
    out.push_str(&tail);
    if over_rewrite_limit(&out) {
        return throw_too_large();
    }
    if too_nested(&tokenize(&out).0) {
        return throw_too_deep();
    }
    out
}

fn throw_too_deep() -> String {
    format!("throw new RangeError({:?})", too_deep().trim_start_matches("Error: "))
}

fn too_large() -> String {
    format!("Error: expression exceeds the {MAX_REWRITTEN_BYTES}-byte rewrite limit")
}

fn throw_too_large() -> String {
    format!("throw new RangeError({:?})", too_large().trim_start_matches("Error: "))
}

#[cfg(test)]
mod tests {
    use super::{Kind, MAX_NESTING, check_nesting, rewrite, substitutions, tokenize, written_names};

    /// Compare ignoring spaces (newlines are significant).
    fn n(s: &str) -> String {
        s.replace(' ', "")
    }

    #[test]
    fn precedence_and_unary() {
        assert_eq!(n(&rewrite("a + b * c")), n("__add(a,  __mul(b,  c))"));
        assert_eq!(n(&rewrite("-x * 2")), n("__mul(__neg(x),  2)"));
        assert_eq!(n(&rewrite("-2*x")), n("__mul(-2, x)"));
        assert_eq!(n(&rewrite("a % b + c")), n("__add((a % b),  c)"));
        assert_eq!(n(&rewrite("a - b - c")), n("__sub(__sub(a,  b),  c)"));
    }

    #[test]
    fn calls_members_and_groups() {
        assert_eq!(n(&rewrite("f(a+b)[0] / 2")), n("__div(f(__add(a, b))[0],  2)"));
        assert_eq!(n(&rewrite("thisComp.layer(\"A\").transform.position[0] + 1")), n("__add(thisComp.layer(\"A\").transform.position[0],  1)"));
        assert_eq!(n(&rewrite("x = a ? b + 1 : c")), n("x = a ? __add(b,  1) : c"));
        assert_eq!(n(&rewrite("if (a) -b; else c")), n("if (a) __neg(b); else c"));
        assert_eq!(n(&rewrite("return -x")), n("return __neg(x)"));
    }

    #[test]
    fn carriage_return_line_breaks_end_line_comments() {
        // After Effects' own line breaks (`\r`): the comment ends at each one.
        let out = rewrite("fps = 12.5; // rate\rposterizeTime(fps); // here\rvalueAtTime(time)");
        assert!(out.contains("posterizeTime(fps)") && out.contains("valueAtTime(time)"), "{out}");
        assert_eq!(out.lines().count(), 3);
        assert_eq!(rewrite("a\r\nb\rc").lines().count(), 3);
        // U+2028 / U+2029 end a line comment, and stay as they are inside strings and templates.
        assert!(rewrite("1 // x\u{2028}+ 2").contains('2'), "the comment ends at U+2028");
        assert!(rewrite("'a\u{2028}b'").contains('\u{2028}'));
        assert!(rewrite("`a\u{2029}b`").contains('\u{2029}'));
    }

    #[test]
    fn strings_regex_comments_and_lines() {
        assert_eq!(n(&rewrite("'a+b' + \"c\"")), n("__add('a+b',  \"c\")"));
        assert_eq!(n(&rewrite("s.replace(/a+b/g, '')")), n("s.replace(/a+b/g, '')"));
        assert_eq!(n(&rewrite("a // x + y\n+ b")), n("__add(a,  \n b)"));
        assert_eq!(rewrite("a /* + */ * b").matches("__mul").count(), 1);
        assert_eq!(rewrite("x\n\n+ 1").lines().count(), 3);
        assert_eq!(n(&rewrite("`${a+b}` + 1")), n("__add(`${a+b}`,  1)"));
    }

    #[test]
    fn a_member_named_like_a_keyword_is_divided_not_a_regex() {
        assert_eq!(n(&rewrite("o.default / 2")), n("__div(o.default,  2)"));
        assert_eq!(n(&rewrite("o?.in/2 + 1")), n("__add(__div(o?.in, 2), 1)"));
        // A keyword that is no member still starts a regex.
        assert_eq!(n(&rewrite("return /a/.test(s)")), n("return /a/.test(s)"));
    }

    /// What `written_names` lists beyond the names written: each one costs the expression a `with`
    /// scope, and a function called through it gets that scope as `this`.
    #[test]
    fn written_names_leave_out_template_text_and_what_a_pattern_only_reads() {
        let names = |src: &str| written_names(src);
        // A template's literal text is no code.
        assert_eq!(names("`Math ${1} length ${2} ease`"), Vec::<String>::new());
        assert_eq!(names("`Math ${length = 5} ease`"), ["length"]);
        assert_eq!(names("`${x} ${`a`.length} ${ease += 1} Math`"), ["ease"]);
        // A name a pattern calls, reads a member of, indexes or tags is none of its targets.
        assert_eq!(names("[x = Math.max(1, 2), y = clamp(1), z = a[0], w = t`s`] = [];"), ["x", "y", "z", "w"]);
        assert_eq!(names("[a.b, c[0], d] = [1, 2, 3];"), ["d"]);
        assert_eq!(names("var [e = length([1])] = [];"), ["e"]);
        assert_eq!(names("(f.g) = 1;"), Vec::<String>::new());
        // Where a substitution's end is not certain (a `/` or a template with substitutions in
        // it), every name from its start on.
        for src in ["`${/}/.test(s) ? (length = 5) : 0}`", "`${`${'}'}`} ${length = 5}`", "`${a / b} ${length = 5}`"] {
            assert!(names(src).contains(&"length".to_string()), "{src}");
        }
    }

    /// A `/` or `*` inside a regex in a substitution starts no comment (`/\//`, `/[/*]/`), so its
    /// `}` is found, and the nesting estimate is taken over the code of each substitution.
    #[test]
    fn a_regex_in_a_substitution_hides_no_brace_and_starts_no_comment() {
        for re in ["/\\//g", "/[/*]/g", "/[//]/g", "/a\\/*b/g", "/}/g"] {
            let t = format!("`${{s.replace({re}, '-')}} ${{b}}`");
            assert_eq!(substitutions(&t), [format!("s.replace({re}, '-')"), "b".to_string()], "{re}");
            // The same template with the regex swapped for a string has the same verdict at every
            // depth, the one where the estimate tips over included.
            for n in 1..=40 {
                let deep = |first: &str| format!("`${{s.replace({first}, '-')}}${{{}0{}}}`", "(".repeat(n), ")".repeat(n));
                assert_eq!(check_nesting(&deep(re)).is_ok(), check_nesting(&deep("\"a\"")).is_ok(), "{re} at {n}");
            }
        }
        // A division is not a regex: the `/` after a value starts neither, and the braces count.
        assert_eq!(substitutions("`${a / b} ${c /* } */ / d}`"), ["a / b", "c /* } */ / d"]);
        // A comment's brace closes nothing in a nested template, in the code or in its text.
        assert_eq!(substitutions("`${`${/* } */ 1}`} ${b}`"), ["`${/* } */ 1}`", "b"]);
    }

    /// `skip_template` skips the comments of its substitutions, so the token ends at the template's
    /// backtick and the code after it is code.
    #[test]
    fn a_brace_in_a_comment_in_a_substitution_leaves_the_template_where_it_ends() {
        let names = |src: &str| written_names(src);
        assert_eq!(names("`${/* { */ 0}`; length = 5"), ["length"]);
        assert_eq!(names("`${// {\n0}`; length = 5"), ["length"]);
        assert_eq!(names("`${/* } */ '`', length = 5}`; ease = 1"), ["length", "ease"]);
        // A regex makes the end of a substitution uncertain, so the names before it are listed too.
        for src in ["`${/[/*]/.test(s) ? 1 : 2}`; length = 5", "`${/\\//.test(s) ? 1 : 2}`; length = 5"] {
            assert!(names(src).contains(&"length".to_string()), "{src}");
        }
    }

    /// The text of a template inside a `${…}` is text, not code: a `//`, a `/*` or a quote in it
    /// starts no comment or string, so the template's token ends where the template does and the
    /// code after it is rewritten.
    #[test]
    fn the_text_of_a_nested_template_is_not_code() {
        for text in ["http://x", "a /* b", "it's", "say \"hi\"", "a } b", "{ b", "// }`"] {
            let text = text.replace("`", "\\`");
            for t in [format!("`${{`{text}`}}`"), format!("`${{`${{`{text}`}}`}}`"), format!("`a ${{b + `{text}`}} c`")] {
                assert_eq!(n(&rewrite(&format!("{t}; a + b"))), n(&format!("{t}; __add(a,  b)")), "{t}");
                assert_eq!(n(&rewrite(&format!("{t};\n[1, 2] + [3, 4]"))), n(&format!("{t};\n__add([1, 2],  [3, 4])")), "{t}");
                assert_eq!(tokenize(&format!("{t}; a")).0.iter().filter(|k| k.kind == Kind::Template).count(), 1, "{t}");
            }
        }
        // Braces and comments in the code of each template still count, at every depth.
        let t = "`${`${/* } */ 1}`/* } */}`; a + b";
        assert_eq!(n(&rewrite(t)), n("`${`${/* } */ 1}`/* } */}`; __add(a,  b)"));
        // An unterminated template ends at the end of the text, as before.
        assert_eq!(tokenize("`${`x`}").0.len(), 1);
    }

    #[test]
    fn a_name_that_is_a_contextual_keyword_is_divided_not_a_regex() {
        // `of` and `let` are names unless a loop's `of` follows its target (`for (x of /a+b/.exec(s))`).
        // The `/ 2` is no regex running to the end of the line, so the sum after it is rewritten.
        assert_eq!(n(&rewrite("var of = 6; of / 2; x + 1")), n("var of = 6; of / 2; __add(x,  1)"));
        assert_eq!(n(&rewrite("var a = let / 2; x + 1")), n("var a = let / 2; __add(x,  1)"));
        assert_eq!(n(&rewrite("for (x of /a+b/.exec(s)) {}")), n("for (x of /a+b/.exec(s)) {}"));
        assert_eq!(n(&rewrite("for (var [k] of /a+b/g[0]) {}")), n("for (var [k] of /a+b/g[0]) {}"));
        assert_eq!(written_names("var of = 6; var a = of / 2; length = 5"), ["of", "a", "length"]);
        // A loop's target may be a member named like a keyword: its `of` still takes a regex.
        let src = "for (o.default of /a+b/.exec(s)) {}";
        assert_eq!(n(&rewrite(src)), n(src));
        assert_eq!(n(&rewrite("for (o.in of /a+b/.exec(s)) {}")), n("for (o.in of /a+b/.exec(s)) {}"));
        // And a division after `of` that is a member's name stays a division.
        assert_eq!(n(&rewrite("var a = o.of / 2; x + 1")), n("var a = __div(o.of, 2); __add(x,  1)"));
    }

    /// In a substitution's code a `/` after a keyword that takes an operand or after an operator
    /// starts a regex, whose `/*` or `}` starts no comment and closes nothing; after a value, or a
    /// keyword-named member, it divides.
    #[test]
    fn a_slash_after_a_keyword_or_an_operator_in_a_substitution_starts_a_regex() {
        for head in ["typeof", "void", "delete", "new", "in", "instanceof", "return", "yield", "a +", "a -", "a ?", "a ||", "a <", "a *", "a %", "a ~", "a ^"] {
            let t = format!("`${{{head} /[/*]/}} ${{b}}`");
            assert_eq!(substitutions(&t), [format!("{head} /[/*]/"), "b".to_string()], "{head}");
            let t = format!("`${{{head} /}}/}} ${{b}}`");
            assert_eq!(substitutions(&t), [format!("{head} /}}/"), "b".to_string()], "{head}");
        }
        let t = "`${typeof /[/*]/}`; a + b";
        assert_eq!(n(&rewrite(t)), n("`${typeof /[/*]/}`; __add(a,  b)"));
        // A division: after a value, `++`, `--`, a name that is a member, `let`, a plain `of`.
        for head in ["a", "1", "a++", "a--", "o.typeof", "o?.in", "this.#in", "let", "of", "var of = 1; of", "x) + (y", "'s'"] {
            let t = format!("`${{{head} / {{a: 1}}.a}} ${{b}}`");
            assert_eq!(substitutions(&t), [format!("{head} / {{a: 1}}.a"), "b".to_string()], "{head}");
        }
        // After a loop's target `of` takes a regex, a keyword-named member target included.
        for head in ["for (x of", "for (o.default of", "for (var [k] of", "for (o['in'] of"] {
            let t = format!("`${{{head} /[/*]/.exec(s)) {{}}}} ${{b}}`");
            assert_eq!(substitutions(&t), [format!("{head} /[/*]/.exec(s)) {{}}"), "b".to_string()], "{head}");
        }
    }

    /// Whether a name before a `/` is a member or a keyword is read past the comments before it,
    /// block and line ones, as JavaScript reads them: a comment is white space.
    #[test]
    fn a_comment_before_a_name_leaves_its_member_or_keyword_context() {
        // A member named like a keyword, a comment between it and its `.`: a division.
        for head in ["o./*c*/typeof", "o /* c */ . /* d */ in", "o.// c\ntypeof", "o. // c\n// d\n  default", "'http://a'.// c\ntypeof"] {
            let t = format!("`${{{head} / {{a: 1}}.a}} ${{b}}`");
            assert_eq!(substitutions(&t), [format!("{head} / {{a: 1}}.a"), "b".to_string()], "{head}");
        }
        // A keyword after a comment that ends in a `.` is a keyword: a regex.
        for head in ["// done.\ntypeof", "/* done. */ typeof", "a = /* x /* y. */ void"] {
            let t = format!("`${{{head} /[/*]/}} ${{b}}`");
            assert_eq!(substitutions(&t), [format!("{head} /[/*]/"), "b".to_string()], "{head}");
        }
        // A loop's `of` after a target with a comment in it, or between the target and `of`.
        for head in ["for (o./*c*/default of", "for (x /*c*/ of", "for (x // c\n of", "for (o.// c\nin of"] {
            let t = format!("`${{{head} /[/*]/.exec(s)) {{}}}} ${{b}}`");
            assert_eq!(substitutions(&t), [format!("{head} /[/*]/.exec(s)) {{}}"), "b".to_string()], "{head}");
        }
        // The write after the template is found, and the maths after it is rewritten.
        let t = "`${o./*c*/typeof / 2}`; length = 5; 8 / 2";
        assert!(written_names(t).contains(&"length".to_string()));
        assert_eq!(n(&rewrite(t)), n("`${o./*c*/typeof / 2}`; length = 5; __div(8, 2)"));
    }

    #[test]
    fn compound_assignment_and_functions() {
        assert_eq!(n(&rewrite("x += [1, 0];")), n("x = __add(x, ( [1, 0]));"));
        assert_eq!(n(&rewrite("obj[key] += 1")), n("obj[key] = __add(obj[key], (1))"));
        assert_eq!(n(&rewrite("o[a + b] += 1")), n("o[__add(a, b)] = __add(o[__add(a, b)], (1))"));
        assert_eq!(n(&rewrite("function f(a) { return a * 2 }")), n("function f(a) { return __mul(a,  2) }"));
        assert_eq!(n(&rewrite("var g = (a) => a - 1")), n("var g = (a) => __sub(a,  1)"));
        assert_eq!(n(&rewrite("typeof a + 'x'")), n("__add(typeof a,  'x')"));
        assert_eq!(n(&rewrite("i++ + 1")), n("__add(i++,  1)"));
        assert_eq!(n(&rewrite("2 ** 3 * 2")), n("__mul(2 ** 3,  2)"));
    }

    #[test]
    fn a_function_declaration_is_not_an_operand_of_the_next_statement() {
        // #3212: a declaration ends at its `}` (an expression statement cannot start with
        // `function`), so a following `-`, `+` or `[` starts a new statement.
        assert_eq!(n(&rewrite("function f(x){ return x; }\n-50 + 100")), n("function f(x){ return x; }\n__add(-50, 100)"));
        assert_eq!(n(&rewrite("function f(){}\n+a - b")), n("function f(){}\n__sub(+a, b)"));
        assert_eq!(n(&rewrite("function f(){}\n[1, 2] - [1, 1]")), n("function f(){}\n__sub([1, 2], [1, 1])"));
        assert_eq!(n(&rewrite("function f(){}\n(a) - b")), n("function f(){}\n__sub((a), b)"));
        assert_eq!(n(&rewrite("function* g(){} -x")), n("function* g(){} __neg(x)"));
        assert_eq!(n(&rewrite("async function f(){}\n-x")), n("async function f(){}\n__neg(x)"));
        assert_eq!(n(&rewrite("var a = 1;function f(){}\n-x")), n("var a = 1;function f(){}\n__neg(x)"));
        assert_eq!(n(&rewrite("if (a) { function f(){}\n-b }")), n("if (a) { function f(){}\n__neg(b) }"));
        // Function expressions stay operands, whatever follows on the next line.
        assert_eq!(n(&rewrite("x = function(a){ return a } - 1")), n("x = __sub(function(a){ return a }, 1)"));
        assert_eq!(n(&rewrite("var g = function(){}\n- 1")), n("var g = __sub(function(){},\n 1)"));
        assert_eq!(n(&rewrite("(function f(){} - 1)")), n("(__sub(function f(){}, 1))"));
        assert_eq!(n(&rewrite("[function(){} - 1]")), n("[__sub(function(){}, 1)]"));
        assert_eq!(n(&rewrite("o = {k: function(){} - 1}")), n("o = {k: __sub(function(){}, 1)}"));
    }

    #[test]
    fn source_expansion_is_bounded_before_rewriting() {
        let src = "x += 1;".repeat(super::MAX_REWRITTEN_BYTES / 6 + 1);
        assert!(check_nesting(&src).unwrap_err().contains("rewrite limit"));
        assert!(rewrite(&src).starts_with("throw new RangeError("));
    }

    #[test]
    fn output_expansion_is_bounded() {
        let src = format!("{} += 1", "a".repeat(super::MAX_REWRITTEN_BYTES / 2));
        assert!(check_nesting(&src).unwrap_err().contains("rewrite limit"));
        assert!(rewrite(&src).starts_with("throw new RangeError("));
    }

    #[test]
    fn deep_nesting_is_an_error_not_a_stack_overflow() {
        // Each level costs the JavaScript parser stack: ~60 nested brackets overflowed a 2 MiB
        // thread and aborted the app; 100 000 overflowed the rewriter itself.
        for n in [MAX_NESTING + 1, 100, 100_000] {
            let parens = "(".repeat(n) + "1" + &")".repeat(n);
            let unclosed = "[".repeat(n);
            let sum = vec!["x"; n + 1].join(" + ");
            let nots = "!".repeat(n) + "x";
            for src in [parens, unclosed, sum, nots] {
                assert!(rewrite(&src).starts_with("throw new RangeError("), "{n}");
                assert!(check_nesting(&src).is_err());
                assert!(crate::check_syntax(&src).unwrap_err().contains("nested too deeply"));
            }
        }
        let ok = "(".repeat(MAX_NESTING - 2) + "a + b" + &")".repeat(MAX_NESTING - 2);
        assert!(check_nesting(&ok).is_ok());
        assert!(crate::check_syntax(&ok).is_ok());
        assert!(check_nesting(&vec!["x"; 20].join(" + ")).is_ok());
    }

    #[test]
    fn long_chains_without_brackets_are_an_error_not_a_stack_overflow() {
        let chains: [(&str, &str); 19] = [
            ("x?x:", ""),
            ("()=>", ""),
            ("a=>", ""),
            ("if(x)", ""),
            ("if(x)x;else ", ""),
            ("x=", ""),
            ("x**", ""),
            ("x||", ""),
            ("x<", ""),
            ("x,", ""),
            ("x.y", ""),
            ("f()", ""),
            ("a:", ""),
            ("new ", ""),
            ("++", ""),
            ("`${", "}`"),
            ("s.replace(/(", ")/, '')"),
            ("`${x??", "}`"),
            ("{a:", "}"),
        ];
        for (open, close) in chains {
            for n in [2_000, 20_000] {
                let src = open.repeat(n) + "1" + &close.repeat(n);
                assert!(rewrite(&src).starts_with("throw new RangeError("), "{open} × {n}");
                assert!(crate::check_syntax(&src).unwrap_err().contains("nested too deeply"), "{open} × {n}");
            }
        }
        let src = format!("`${{{}1}}`", "x??".repeat(20_000));
        assert!(crate::check_syntax(&src).unwrap_err().contains("nested too deeply"));
    }

    #[test]
    fn long_real_expressions_still_parse() {
        let lines = |n: usize, line: &str| vec![line; n].join("\n");
        let else_ifs = (0..200).map(|i| format!("if (time < {i}) {i}; else ")).collect::<String>() + "0";
        let numbers = format!("[{}][0]", (0..5000).map(|i| i.to_string()).collect::<Vec<_>>().join(", "));
        let points = format!("createPath([{}], [], [], true)", (0..500).map(|i| format!("[{i}, {}]", i * 2)).collect::<Vec<_>>().join(", "));
        let object = format!("var o = {{{}}}; o.k0", (0..200).map(|i| format!("k{i}: time > {i} ? {i} : -{i}")).collect::<Vec<_>>().join(", "));
        let program = "var x = 0\n".to_string() + &lines(300, "x = x + thisComp.layer(1).transform.position[0] * 2 - 1") + "\nx";
        let ifs = "var y = 0\n".to_string() + &lines(300, "if (time > 1) y = y + 1") + "\ny";
        let chained = vec!["thisComp.layer(1).transform.position.valueAtTime(time - 0.1)[0]"; 30].join(" + ");
        let template = "`${thisLayer.name}: ${Math.floor(time * 10) / 10} s, ${`${index}`} {}`".to_string();
        for src in [else_ifs, numbers, points, object, program, ifs, chained, template] {
            assert!(check_nesting(&src).is_ok(), "{}", &src[..80]);
            assert!(crate::check_syntax(&src).is_ok(), "{}", &src[..80]);
        }
    }
}
