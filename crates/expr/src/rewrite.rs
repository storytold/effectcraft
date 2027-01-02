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
    /// The functions around it: what a template's `${…}` are within.
    within: Within,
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

/// The functions around some code, as far as they make names keywords in it: `await` in an `async`
/// function, `yield` in a generator.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Within {
    asyncs: bool,
    generator: bool,
}

/// What a `(` or `[` opens.
#[derive(Clone, Copy, Default, PartialEq)]
enum Paren {
    #[default]
    Other,
    /// `async (`: a call, or the parameters of an `async` arrow function.
    Async,
    /// A loop's header (`for (`, in that many open braces), and another control header (`if (`): a
    /// statement follows its `)`.
    Loop(usize),
    Header,
    /// A function's parameters: whether it is a declaration, what its code is within (its
    /// parameters too) and what the code around it is.
    Params(bool, Within, Within),
    /// A method's parameters, and what the code around the method is within.
    Method(Within),
    /// Part of what a class extends (`class A extends f(b) {`); whether it is a declaration.
    Extends(bool),
    /// The `[` of a computed name in an object or a class. A class's is still the code around it.
    Key,
}

/// An open arrow function without braces.
#[derive(Clone, Copy)]
struct Arrow {
    /// How many `(` or `[` and `{` were open, and what the code around it is within.
    parens: usize,
    braces: usize,
    outer: Within,
    /// Its open `? :`; the `:` of one around it ends it (`a ? x => x : b`).
    conditionals: usize,
}

/// What a `{` opens.
#[derive(Clone, Copy, PartialEq)]
enum Body {
    Statements,
    Object,
    Class,
}

/// An open `{`.
struct Brace {
    body: Body,
    /// Whether a statement follows its `}` (a block's, a declaration's, an arrow function's on
    /// another line) and not an operator (an object's, a function expression's).
    statement_follows: bool,
    /// How many `(` and `[` were open, and what the code was within, and in which `case`.
    parens: usize,
    outer: Within,
    case: Option<(usize, usize)>,
    /// What the method whose name comes now is (`async *m() {}`).
    method: Within,
}

/// What a scan of code held last and what it is in, carried forward (the scan skips strings,
/// comments, regexes and templates whole), so no text is searched backwards for a comment or a
/// `.`: a `/*` in a string (`routes["/*"]./*c*/default`) is never taken for one. It tells a `/`
/// that starts a regex from a division.
#[derive(Default)]
struct Code {
    /// The last character of code (not white space, not in a comment) and its index; a string or a
    /// regex counts as one `"`, a template as one `` ` ``, so a `/` here is a division.
    last: Option<(char, usize)>,
    /// When `last` ends a name: where the name starts and whether it is a member's name (`a.x`,
    /// `a?.x`, `this.#x`; not after `...`) or a key (`{x: 1}`), so no keyword.
    word: Option<(usize, bool)>,
    /// Whether that name is a key, or a word before one (`{get x() {}}`).
    word_key: bool,
    /// Whether the word before it is a loop's `for` (`for await (`), or `async`.
    after_for: bool,
    after_async: bool,
    /// Whether what came before it ends a value (`x`, `o.default`, `)`), for a loop's `of`.
    before_ends_value: bool,
    /// Whether a statement can start here, and whether one could where that name starts: only
    /// there is `a:` a label, a `{` a block and `function` or `class` a declaration.
    statement: bool,
    word_statement: bool,
    /// Whether that name comes first in a statement or in a loop's header, where `let` is a keyword.
    word_first: bool,
    /// Whether that name is the label of a `break` or `continue`, which ends at it.
    word_label: bool,
    /// Whether the string noted last is a key (`{"x"() {}}`).
    string_key: bool,
    /// The function (`Params`) or class (`Extends`) whose name comes now.
    declares: Option<Paren>,
    parens: Vec<Paren>,
    /// What the last `(…)` closed was.
    closed: Paren,
    braces: Vec<Brace>,
    /// Whether a statement follows the last `}`.
    block_closed: bool,
    /// The `case` whose `:` comes yet: how many `(` and `[` were open, and its open `? :`.
    case: Option<(usize, usize)>,
    within: Within,
    /// Whether the `=>` read now is an `async` function's.
    arrow_async: bool,
    arrows: Vec<Arrow>,
}

impl Code {
    /// The code of a template's `${…}`.
    fn inside(within: Within) -> Code {
        Code { within, ..Code::default() }
    }

    /// Note the character of code `ch` at `i`.
    fn note(&mut self, c: &[char], ch: char, i: usize) {
        if is_ident_part(ch) && self.in_name(i) {
            self.last = Some((ch, i));
            return;
        }
        let word = self.keyword(c);
        let is = |k: &str| word.iter().copied().eq(k.chars());
        // (Asked only where it counts: it looks back over a run of `+`.)
        let may_start = is_ident_part(ch) || ch == '{';
        let value = may_start && self.last.is_some() && !(is("let") && self.word_first) && !self.regex_may_start(c);
        // A value and then a name or a `{` on another line: a statement starts without a `;`.
        let new_line = self.last.is_some_and(|(_, at)| c.get(at + 1..i).is_some_and(|gap| gap.iter().any(|x| is_line_break(*x))));
        // (Nor may a line break follow these: `return⏎{}` is `return; {}`.)
        let ends_line = value || is("return") || is("break") || is("continue") || is("yield") || self.at_label();
        let starts = self.statement || is("else") || is("do") || (new_line && ends_line);
        self.settle_word(c, ch, new_line, starts && may_start);
        let mut statement = false;
        match ch {
            '(' | '[' => {
                let paren = self.opens(ch, word, new_line);
                self.parens.push(paren);
            }
            ')' | ']' => {
                self.closed = self.parens.pop().unwrap_or_default();
                self.end_arrows(self.parens.len() + 1);
                match self.closed {
                    Paren::Extends(_) => self.declares = Some(self.closed),
                    Paren::Params(_, _, outer) | Paren::Method(outer) => self.within = outer,
                    Paren::Key if self.among_keys() == Some(Body::Class) => self.within = Within::default(),
                    _ => {}
                }
                statement = matches!(self.closed, Paren::Loop(_) | Paren::Header);
            }
            '{' => statement = self.open_brace(c, starts || is("try") || is("finally") || is("catch")),
            '}' => statement = self.close_brace(),
            ';' | ',' => {
                self.end_arrows(self.parens.len());
                self.end_method();
                // (In a loop's header a `;` ends no statement: `for (; {a: 1} / 2;)`.)
                statement = ch == ';' && !self.in_loop_header();
            }
            '=' => {
                self.arrow_async = match self.last {
                    Some((')', _)) => self.closed == Paren::Async,
                    _ => self.word.is_some() && self.after_async,
                }
            }
            // Not `?.` or `??`.
            '?' if !matches!(c.get(i + 1), Some('?' | '.')) && self.last != Some(('?', i.wrapping_sub(1))) => {
                if let Some((_, open)) = self.case.as_mut().filter(|(parens, _)| *parens == self.parens.len()) {
                    *open += 1;
                }
                if let Some(arrow) = self.arrow_here() {
                    arrow.conditionals += 1;
                }
            }
            ':' => {
                self.end_arrows_at_colon();
                statement = self.ends_case() || (self.word_statement && !word.is_empty());
            }
            '"' => self.string_key = self.at_key(),
            _ => {}
        }
        if is_ident_part(ch) {
            self.start_word(c, i, starts, new_line, value);
        } else {
            self.word = None;
            self.word_key = false;
            self.after_async = false;
        }
        self.statement = statement;
        self.last = Some((ch, i));
    }

    /// Note a token that ends before `end`, as the character `ch` at `start`: a name or a number
    /// (`a`), a string or a regex (`"`), a template (`` ` ``).
    fn note_token(&mut self, c: &[char], ch: char, start: usize, end: usize) {
        self.note(c, ch, start);
        self.last = Some((ch, end.max(start + 1) - 1));
    }

    /// The name noted last if it may be a keyword (it is no member's name and no key), else nothing.
    fn keyword<'a>(&self, c: &'a [char]) -> &'a [char] {
        match (self.last, self.word) {
            (Some((_, at)), Some((start, false))) => &c[start..=at],
            _ => &[],
        }
    }

    /// Does the character at `i` go on with the name noted last?
    fn in_name(&self, i: usize) -> bool {
        self.last.is_some_and(|(p, at)| is_ident_part(p) && at + 1 == i)
    }

    /// Was the last token an arrow function's `=>`?
    fn after_arrow(&self, c: &[char]) -> bool {
        self.last.is_some_and(|(p, at)| p == '>' && at > 0 && c[at - 1] == '=')
    }

    /// Directly in the braces of an object or a class, where a name may be a key?
    fn among_keys(&self) -> Option<Body> {
        self.braces.last().filter(|b| b.body != Body::Statements && b.parens == self.parens.len()).map(|b| b.body)
    }

    /// What the next character `ch` settles of the word before it (or the `=>`), before that
    /// character itself counts. `starts` says whether it starts a statement.
    fn settle_word(&mut self, c: &[char], ch: char, new_line: bool, starts: bool) {
        if starts {
            self.end_arrows(self.parens.len());
        }
        if self.after_arrow(c) && ch != '{' {
            self.arrows.push(Arrow { parens: self.parens.len(), braces: self.braces.len(), outer: self.within, conditionals: 0 });
            self.within = Within { asyncs: self.arrow_async, generator: false };
        }
        let word = self.keyword(c);
        let is = |k: &str| word.iter().copied().eq(k.chars());
        if is("function") {
            self.declares = Some(Paren::Params(self.word_statement, Within { asyncs: self.after_async, generator: ch == '*' }, Within::default()));
        } else if is("class") {
            self.declares = Some(Paren::Extends(self.word_statement));
        } else if is("case") {
            self.case = Some((self.parens.len(), 0));
        }
        if let Some(body) = self.among_keys() {
            let key_async = self.word_key && self.word_is(c, "async") && !new_line;
            let star = ch == '*'
                && (key_async
                    || (self.word_key && self.word_is(c, "static"))
                    || self.last.is_some_and(|(p, _)| matches!(p, '{' | ',' | ';') || (p == '}' && body == Body::Class)));
            if let Some(b) = self.braces.last_mut() {
                b.method.asyncs |= key_async && (is_ident_part(ch) || matches!(ch, '[' | '"' | '*' | '#'));
                b.method.generator |= star;
            }
        }
    }

    /// Is the name noted last, a key or not, `k`?
    fn word_is(&self, c: &[char], k: &str) -> bool {
        matches!((self.last, self.word), (Some((_, at)), Some((start, _))) if c[start..=at].iter().copied().eq(k.chars()))
    }

    /// What the `(` or `[` after `word` opens.
    fn opens(&mut self, ch: char, word: &[char], new_line: bool) -> Paren {
        let is = |k: &str| word.iter().copied().eq(k.chars());
        if ch == '(' && (is("for") || (self.after_for && is("await"))) {
            return Paren::Loop(self.braces.len());
        }
        if ch == '(' && HEADER_KW.iter().any(|k| is(k)) {
            return Paren::Header;
        }
        match self.declares.take() {
            Some(Paren::Params(declaration, within, _)) => Paren::Params(declaration, within, std::mem::replace(&mut self.within, within)),
            Some(p) => p,
            None if ch == '(' && self.after_key() => {
                let method = self.braces.last().map(|b| b.method).unwrap_or_default();
                Paren::Method(std::mem::replace(&mut self.within, method))
            }
            None if ch == '(' && is("async") && !new_line => Paren::Async,
            None if ch == '[' && self.at_key() => {
                self.within = self.braces.last().map(|b| b.outer).unwrap_or_default();
                Paren::Key
            }
            None => Paren::Other,
        }
    }

    /// Is a `[` or a string here a name in an object or a class (and not in a value)?
    fn at_key(&self) -> bool {
        let Some(body) = self.among_keys() else { return false };
        self.word_key
            || self.last.is_some_and(|(p, _)| match p {
                '{' => true,
                ',' => body == Body::Object,
                ';' => body == Body::Class,
                '}' => body == Body::Class && self.block_closed,
                '*' => self.braces.last().is_some_and(|b| b.method.generator),
                _ => false,
            })
    }

    /// Was the last token a name in an object or a class, so that a `(` starts a method's parameters?
    fn after_key(&self) -> bool {
        self.among_keys().is_some()
            && (self.word_key
                || self.last.is_some_and(|(p, _)| match p {
                    '"' => self.string_key,
                    ']' => self.closed == Paren::Key,
                    _ => false,
                }))
    }

    /// Is the name noted last the label of a `break` or `continue`?
    fn at_label(&self) -> bool {
        self.word_label && self.word.is_some()
    }

    /// Note a `{`; `block` says whether it may be a block. Gives whether a statement follows it.
    fn open_brace(&mut self, c: &[char], block: bool) -> bool {
        let after_paren = self.last.is_some_and(|(p, _)| p == ')');
        let keys = self.among_keys().is_some();
        let method = self.braces.last().map(|b| b.method).unwrap_or_default();
        let (body, statement_follows, within) = match (self.declares.take(), self.closed) {
            (Some(Paren::Extends(declaration)), _) => (Body::Class, declaration, Within::default()),
            (_, Paren::Params(declaration, within, _)) if after_paren => (Body::Statements, declaration, within),
            _ if self.after_arrow(c) => (Body::Statements, true, Within { asyncs: self.arrow_async, generator: false }),
            _ if keys && after_paren => (Body::Statements, true, method),
            _ if keys && self.word_key && self.word_is(c, "static") => (Body::Statements, true, Within::default()),
            _ if block => (Body::Statements, true, self.within),
            _ => (Body::Object, false, self.within),
        };
        self.braces.push(Brace { body, statement_follows, parens: self.parens.len(), outer: self.within, case: self.case.take(), method: Within::default() });
        self.within = within;
        body == Body::Statements
    }

    /// Note a `}`. Gives whether a statement follows it.
    fn close_brace(&mut self) -> bool {
        self.block_closed = false;
        if let Some(b) = self.braces.pop() {
            self.block_closed = b.statement_follows;
            self.parens.truncate(b.parens);
            // (Those that started in it are over too.)
            while self.arrows.last().is_some_and(|a| a.braces > self.braces.len()) {
                self.arrows.pop();
            }
            self.within = b.outer;
            self.case = b.case;
        }
        self.end_method();
        self.block_closed
    }

    /// The method, field or key read until here is over.
    fn end_method(&mut self) {
        if self.among_keys().is_some()
            && let Some(b) = self.braces.last_mut()
        {
            b.method = Within::default();
        }
    }

    /// The arrow functions without braces that started in at least `parens` open `(` or `[`, in the
    /// braces open now, end here.
    fn end_arrows(&mut self, parens: usize) {
        while let Some(a) = self.arrows.last().copied()
            && a.braces >= self.braces.len()
            && a.parens >= parens
        {
            self.within = a.outer;
            self.arrows.pop();
        }
    }

    /// The arrow function without braces that the code here is directly in.
    fn arrow_here(&mut self) -> Option<&mut Arrow> {
        self.arrows.last_mut().filter(|a| a.parens == self.parens.len() && a.braces == self.braces.len())
    }

    /// A `:` closes a `?` of the arrow function it is in, or ends that function if it has none open.
    fn end_arrows_at_colon(&mut self) {
        while let Some(arrow) = self.arrow_here() {
            if arrow.conditionals > 0 {
                arrow.conditionals -= 1;
                return;
            }
            self.within = arrow.outer;
            self.arrows.pop();
        }
    }

    /// Is a `:` here the end of a `case x:` (and not of a `? :` in it)?
    fn ends_case(&mut self) -> bool {
        match &mut self.case {
            Some((parens, 0)) if *parens == self.parens.len() => {
                self.case = None;
                true
            }
            Some((parens, open)) if *parens == self.parens.len() => {
                *open -= 1;
                false
            }
            _ => false,
        }
    }

    /// Note the name that starts at `i`.
    fn start_word(&mut self, c: &[char], i: usize, starts: bool, new_line: bool, value: bool) {
        let (is_async, prefix) = (self.word_is(c, "async") && !new_line, ["async", "get", "set", "static"].iter().any(|k| self.word_is(c, k)));
        let keyword = !self.keyword(c).is_empty();
        // (Not after `...`; the first dot of `1..x` is the number's.)
        let member = self.last.is_some_and(|(p, at)| p == '#' || (p == '.' && !(at >= 2 && c[at - 1] == '.' && c[at - 2] == '.')));
        let last = self.last.map_or(' ', |(p, _)| p);
        self.word_key = !member
            && self.among_keys().is_some_and(|body| {
                matches!(last, '{' | ',' | ';')
                    || (last == '*' && self.braces.last().is_some_and(|b| b.method.generator))
                    || (self.word_key && prefix)
                    || (body == Body::Class && (last == '}' || (new_line && value)))
            });
        self.before_ends_value = value;
        self.after_for = keyword && self.word_is(c, "for");
        self.word_statement = starts || (keyword && is_async && self.word_statement);
        self.word_first = starts || self.last.is_none() || (last == '(' && self.in_loop_header());
        self.word_label = keyword && !new_line && (self.word_is(c, "break") || self.word_is(c, "continue"));
        self.after_async = keyword && is_async;
        self.word = Some((i, member || self.word_key));
    }

    /// Is the name `of` that was noted last a loop's keyword? Only after its target
    /// (`for (x of /a/.exec(s))`); anywhere else it is a name (`var of = 6; of / 2`).
    fn of_delimits(&self) -> bool {
        self.before_ends_value && self.in_loop_header()
    }

    fn in_loop_header(&self) -> bool {
        self.parens.last() == Some(&Paren::Loop(self.braces.len()))
    }

    /// Can a `/` here start a regular expression? After an operator or a keyword that takes an
    /// operand (`typeof /[/*]/`), a control header (`if (a) /[/*]/.test(b)`) or a block
    /// (`if (a) {} /[/*]/.test(b)`), yes; after a value or a member's name, however commented
    /// (`o./*c*/typeof / 2`), no.
    fn regex_may_start(&self, c: &[char]) -> bool {
        let Some((p, at)) = self.last else { return true };
        if "(,=:[!&|?{;<>~^%*/".contains(p) {
            return true;
        }
        if p == '+' || p == '-' {
            // `a++ / 2` divides; the last `+` of `a+++/re/` is an operator of its own.
            return c[..=at].iter().rev().take_while(|x| **x == p).count() % 2 == 1;
        }
        if p == '.' {
            // `[.../a/.exec(s)]`
            return at >= 2 && c[at - 1] == '.' && c[at - 2] == '.' && self.word.is_none();
        }
        if p == ')' {
            return matches!(self.closed, Paren::Loop(_) | Paren::Header);
        }
        if p == '}' {
            return self.block_closed;
        }
        if self.at_label() {
            return true;
        }
        let word = self.keyword(c);
        let is = |k: &str| word.iter().copied().eq(k.chars());
        if is("of") {
            return self.of_delimits();
        }
        // `await` and `yield` are names outside their functions (`var await = 6; await / 2`), and
        // `let`, which no regex can follow, is one wherever a `/` follows it.
        (is("await") && self.within.asyncs)
            || (is("yield") && self.within.generator)
            || (!is("await") && !is("yield") && !is("let") && is_operand_keyword(word))
    }
}

/// Is `word` a keyword that an operand may follow (the delimiter and prefix keywords)?
fn is_operand_keyword(word: &[char]) -> bool {
    DELIM_KW.iter().chain(PREFIX_KW).any(|k| word.iter().copied().eq(k.chars()))
}

/// Where the last `*/` in `c` is, or 0. Looked up once per text, so many unclosed `/*` cost one scan.
fn last_comment_close(c: &[char]) -> usize {
    c.windows(2).rposition(|w| w == ['*', '/']).unwrap_or(0)
}

/// For a `/` at `i` in the code of a template's `${…}`: the index after the comment or the regular
/// expression literal that starts there, or `None` when it is a division. `code` is what that code
/// held before it. A `/` after something that ends a value is a division; after something that
/// cannot is the start of a regex, whose `/` or `*` inside (`/\//`, `/[/*]/`) starts no comment.
///
/// `last_close` is [`last_comment_close`]'s: a `/*` that nothing closes is no comment, which would
/// be a syntax error, but part of a regex whose start was not recognized. Its characters are read
/// one by one, so it hides no code.
fn skip_slash(c: &[char], i: usize, code: &Code, last_close: usize) -> Option<usize> {
    match c.get(i + 1) {
        Some('*') if last_close < i + 2 => None,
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
        _ if code.regex_may_start(c) => Some(skip_regex(c, i)),
        _ => None,
    }
}

/// The index after the template literal that starts at `i`. A template inside a `${…}` is
/// followed on a stack, not by recursion (this runs on up to 4 MiB of text before any nesting
/// check): one entry per open template with the brace depth of its current substitution (0 while
/// in its text, where nothing is code: `` `${`http://x`}` `` has no comment) and what the code
/// of that substitution held last. `within` is what the template is within.
fn skip_template(c: &[char], mut i: usize, last_close: usize, within: Within) -> usize {
    i += 1;
    let mut stack: Vec<(usize, Code)> = vec![(0, Code::inside(within))];
    while i < c.len() {
        let Some(&(depth, _)) = stack.last() else { break };
        let top = stack.len() - 1;
        match c[i] {
            '\\' if depth > 0 && ident_escape_len(c, i) > 0 => {
                let len = ident_escape_len(c, i);
                stack[top].1.note_token(c, 'a', i, i + len);
                i += len;
                continue;
            }
            '\\' => i += 1,
            // A number whole, as `lex` reads it: the dot of `1.0` is no member's.
            ch if depth > 0 && starts_number(c, i) && !(ch.is_ascii_digit() && stack[top].1.in_name(i)) => {
                let end = skip_number(c, i);
                stack[top].1.note_token(c, 'a', i, end);
                i = end;
                continue;
            }
            '`' if depth == 0 => {
                stack.pop();
                let Some((_, code)) = stack.last_mut() else { return i + 1 };
                code.last = Some(('`', i));
                i += 1;
                continue;
            }
            '`' => {
                stack[top].1.note(c, '`', i);
                let within = stack[top].1.within;
                stack.push((0, Code::inside(within)));
                i += 1;
                continue;
            }
            '$' if depth == 0 && c.get(i + 1) == Some(&'{') => {
                // (Balanced code leaves `within` as it was.)
                stack[top] = (1, Code::inside(stack[top].1.within));
                i += 2;
                continue;
            }
            '{' if depth > 0 => stack[top].0 += 1,
            '}' if depth > 0 => stack[top].0 -= 1,
            '\'' | '"' if depth > 0 => {
                let end = skip_string(c, i);
                stack[top].1.note_token(c, '"', i, end);
                i = end;
                continue;
            }
            // A brace in a comment or a regex closes nothing.
            '/' if depth > 0 => {
                if let Some(end) = skip_slash(c, i, &stack[top].1, last_close) {
                    if !matches!(c.get(i + 1), Some('*' | '/')) {
                        stack[top].1.note_token(c, '"', i, end);
                    }
                    i = end;
                    continue;
                }
            }
            _ => {}
        }
        // What the code of the template now open (after a nested one closed, the outer one) last
        // held. Its text is no code, and a new substitution starts afresh.
        if let Some(&ch) = c.get(i)
            && !is_space(ch)
            && let Some((d, t)) = stack.last_mut()
            && *d > 0
        {
            t.note(c, ch, i);
        }
        i += 1;
    }
    c.len()
}

/// Does a number start at `i` (`1`, `.5`), if no name does before it?
fn starts_number(c: &[char], i: usize) -> bool {
    let digit = |k: usize| c.get(k).is_some_and(char::is_ascii_digit);
    digit(i) || (c.get(i) == Some(&'.') && digit(i + 1))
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
    let (toks, ws, _) = lex(&c, 0, false, last_comment_close(&c), Code { statement: true, ..Code::default() });
    (toks, ws)
}

/// The tokens of `c` from `i`, where `code` starts, and the white space after the last. With
/// `to_close`, it stops at the first `}` that closes no `{` of its own (the end of a template's
/// `${…}`) and gives its index too.
fn lex(c: &[char], mut i: usize, to_close: bool, last_close: usize, mut code: Code) -> (Vec<Tok>, String, Option<usize>) {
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
            // (First, as it may be an arrow function's whole body.)
            code.note(c, ch, i);
            i = skip_template(c, i, last_close, code.within);
            Kind::Template
        } else if starts_number(c, i) {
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
        } else if ch == '/' && code.regex_may_start(c) {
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
        match kind {
            Kind::Ident | Kind::Num => code.note_token(c, 'a', start, i),
            Kind::Str | Kind::Regex => code.note_token(c, '"', start, i),
            Kind::Template => code.last = Some((ch, i - 1)),
            Kind::Punct => (start..i).for_each(|k| code.note(c, c[k], k)),
        }
        out.push(Tok { kind, text: c[start..i].iter().collect(), ws: std::mem::take(&mut ws), nl, within: code.within });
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

/// Is `items[i]` the last word before the `*` of a generator method (`static *g() {}`,
/// `async *g() {}`), where that `*` multiplies nothing?
fn heads_generator_method(items: &[Item], i: usize) -> bool {
    let is_kw = |k: usize, kw| items.get(k).and_then(Item::tok).is_some_and(|t| t.is_kw(kw));
    let group = |k: usize| items.get(k).and_then(Item::group);
    let first = match i.checked_sub(1) {
        Some(k) => items[i].nl() || group(k) == Some("{") || items[k].is(";") || items[k].is(",") || is_kw(k, &["static"]),
        None => true,
    };
    let named = group(i + 2) == Some("[") || items.get(i + 2).and_then(Item::tok).is_some_and(|t| t.kind != Kind::Punct);
    let star = items.get(i + 1).is_some_and(|x| x.is("*"));
    first && is_kw(i, &["static", "async"]) && star && named && group(i + 3) == Some("(") && group(i + 4) == Some("{")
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
        if stmts && heads_generator_method(items, i) {
            push_piece(&mut out, raw(it));
            push_piece(&mut out, raw(&items[i + 1]));
            i += 2;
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

/// The code of a template literal's `${…}` substitutions (the outermost ones): the tokens of each
/// and where it stands in `c`. `within` is what the template is within.
fn substitutions(c: &[char], within: Within) -> Vec<(Vec<Tok>, std::ops::Range<usize>)> {
    let last_close = last_comment_close(c);
    let mut out = vec![];
    let mut i = 1;
    while i < c.len() {
        match c[i] {
            '\\' => i += 2,
            '$' if c.get(i + 1) == Some(&'{') => {
                let start = i + 2;
                let (toks, _, end) = lex(c, start, true, last_close, Code::inside(within));
                let end = end.unwrap_or(c.len());
                out.push((toks, start..end));
                i = end + 1;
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
            && substitutions(&t.text.chars().collect::<Vec<_>>(), t.within)
                .iter()
                .any(|(sub, _)| too_nested_from(sub, cost.saturating_sub(inner.saturating_mul(LEVEL)).saturating_add(LEVEL)))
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
                let before = |n: usize, kw: &str| i.checked_sub(n).and_then(|k| items[k].tok()).is_some_and(|p| p.is_kw(&[kw]));
                if open.is("(") && (before(1, "for") || (before(1, "await") && before(2, "for"))) {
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
/// certain, every name from its start to the token's end is listed instead: when it holds a regex
/// or a `/` after something a regex could follow instead (see [`certain_end`]; a division after a
/// value, `Math.round(time / 2)`, is certain), a template with substitutions of its own (whose end
/// `skip_template` finds from the characters alone, taking a `/` for a regex or a division by what
/// came before it) or an HTML-like comment (`<!--`, `-->`), and when the template ends before its
/// token does.
fn template_written(t: &Tok, names: &mut Names) {
    if !t.text.contains("${") {
        return;
    }
    let c: Vec<char> = t.text.chars().collect();
    let last_close = last_comment_close(&c);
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
                match lex(&c, start, true, last_close, Code::inside(t.within)) {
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
/// A `/` it read as a division is certain when it follows a value that no statement can end in
/// (a number, a string, a template without substitutions, a name that is no keyword, `]`, a `)`
/// that closes a call or a group); not when it follows what a regex could follow instead (the `)`
/// of an `if`, `while`, `for` or `with` header, a `}` that may end a block, `++`, `--`, or an `of`
/// that may be a loop's).
fn certain_end(toks: &[Tok], code: &[char]) -> bool {
    let html_comment = code.windows(4).any(|w| w == ['<', '!', '-', '-']) || code.windows(3).any(|w| w == ['-', '-', '>']);
    if html_comment {
        return false;
    }
    // For each open `(`, whether it opens a control header, and whether the last `)` closed one.
    let (mut parens, mut header_closed): (Vec<bool>, bool) = (vec![], false);
    for (k, t) in toks.iter().enumerate() {
        let prev = k.checked_sub(1).map(|p| &toks[p]);
        match t.kind {
            Kind::Regex => return false,
            Kind::Template if t.text.contains("${") => return false,
            Kind::Punct if t.is("(") => {
                let header = prev.zip(k.checked_sub(1)).is_some_and(|(p, pk)| {
                    p.kind == Kind::Ident
                        && !is_member_name(toks, pk)
                        && (p.is_kw(HEADER_KW) || (p.is_kw(&["await"]) && pk.checked_sub(1).is_some_and(|f| toks[f].is_kw(&["for"]))))
                });
                parens.push(header);
            }
            Kind::Punct if t.is(")") => header_closed = parens.pop().unwrap_or(true),
            Kind::Punct if t.text.starts_with('/') => {
                let value = prev.is_some_and(|p| match p.kind {
                    Kind::Num | Kind::Str | Kind::Template => true,
                    Kind::Ident => !p.is_kw(&["of"]),
                    Kind::Punct => p.is("]") || (p.is(")") && !header_closed),
                    Kind::Regex => false,
                });
                if !value {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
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
            names.add(&Tok { kind: Kind::Ident, text: c[start..i].iter().collect(), ws: String::new(), nl: false, within: Within::default() });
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
    use super::{Kind, MAX_NESTING, Within, check_nesting, rewrite, tokenize, written_names};

    /// The text of a template's `${…}`.
    fn substitutions(template: &str) -> Vec<String> {
        let c: Vec<char> = template.chars().collect();
        super::substitutions(&c, Within::default()).into_iter().map(|(_, at)| c[at].iter().collect()).collect()
    }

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
        // Where a substitution's end is not certain (a regex, a `/` after a control header, or a
        // template with substitutions in it), every name from its start on.
        for src in ["`${/}/.test(s) ? (length = 5) : 0}`", "`${`${'}'}`} ${length = 5}`", "`${if (a) /}/.test(s) ? 0 : (length = 5)}`"] {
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

    /// A `)` that closes the header of an `if`, `while`, `for` or `with` is followed by a statement,
    /// so a `/` there starts a regex; one that closes a call or a group is followed by a division.
    #[test]
    fn a_slash_after_a_control_header_in_a_substitution_starts_a_regex() {
        for head in ["if (a)", "while (f(a))", "for (;;)", "with (o)", "if /* c */ ((a) && (b))"] {
            let t = format!("`${{(() => {{ {head} /[/*]/; }})()}}`");
            assert_eq!(n(&rewrite(&format!("{t}; a + b"))), n(&format!("{t}; __add(a,  b)")), "{t}");
            assert_eq!(substitutions(&t), [&t[3..t.len() - 2]], "{t}");
        }
        // `/ b} … /` would be a regex over the brace.
        for value in ["f(a)", "(a)", "o.if(a)", "f((a))", "((a))"] {
            let t = format!("`${{{value} / b}} ${{c / d}}`");
            assert_eq!(substitutions(&t), [format!("{value} / b"), "c / d".to_string()], "{t}");
        }
    }

    /// More places where a `/` in a `${…}` starts a regex, and where it divides.
    #[test]
    fn a_slash_in_a_substitution_is_read_by_what_comes_before_it() {
        for code in [
            "(async () => { for await (x of y) /[/*]/.test(s); })()",
            "(() => { for (x of /[/*]/.exec(s)) { } })()",
            "8 / /[/*]/.test(s)",
            "a+++/[/*]/.source",
            "typeof\u{feff}/[/*]/",
            "(() => { if (a) {} /[/*]/; })()",
            "(() => { if (a) {} /[//]/.test(s); })()",
            "(() => { if (a) {} /[`]/.test(s); })()",
            "(() => { if (a) { } else { } /}/.test(s); })()",
            "(() => { try { } catch (e) { } /[//]/; })()",
            "(() => { try { } finally { } /[//]/; })()",
            "(() => { a; { } /[//]/; })()",
            "(() => { do { } while (a) /[//]/; })()",
            "(() => { a: {} /[//]/.test(s); })()",
            "(() => { x = 1; a: { b: {} /[`]/ } /[//]/; })()",
            "(() => { switch (a) { default: {} /[//]/ } })()",
            "(() => { switch (a) { case 1: {} /[//]/.test(s); } })()",
            "(() => { switch (a) { case b ? {c: 1} : d: {} /[//]/; } })()",
            "(async () => `${await /[//]/.test(s)}`)()",
            "({ async m() { return `${await /[//]/}` } })",
            "(() => { if (a) { } else b: {} /[//]/; })()",
            "[.../[//]/.source]",
            "(() => { for (of of /[//]/.exec(s)) { } })()",
            "(() => { function f() {} /[/*]/; '*/' })()",
            "(() => { x = 1\n{ a } /[//]/; })()",
            "(() => { x = 1\nb: {} /[//]/; })()",
            "(() => { () => {}\n/[//]/; })()",
            // An object's key named `class` or `function` declares nothing: the next `{` is a block.
            "(() => { var o = {class: 1}; if (a) {} /[//]/; })()",
            "(() => { var o = {function: 1}; try {} catch (e) {} /[//]/; })()",
            "(() => { var o = {class: 1, function: 2}; { } /[//]/; })()",
            "(() => { var o = {\n class: 1,\n function : 2 }; if (a) {} else {} /[//]/; })()",
            // So does a class's field, which `=`, `;`, `}` or a line break follows.
            "(() => { class A { function = 1 } if (a) {} /[//]/; })()",
            "(() => { class A { static class = 2 } if (a) {} /[//]/; })()",
            "(() => { class A { function; class } try {} catch (e) {} /[//]/; })()",
            "(() => { class A { function = 1; static class = 2; } { } /[//]/; })()",
            "(() => { class A { function = 1\n class = 2\n static function = 3 } if (a) {} /[//]/; })()",
            "(() => { class A { function\n } if (a) {} /[//]/; })()",
            "(() => { function f(a = {}) { if (a) {} /}/ } /[//]/; })()",
            "(() => { x\nfunction* f() {} /[//]/; })()",
            "(() => { async function f() {} /[//]/; })()",
            "(() => { class A { m() { a: {} /}/ } } /[//]/; })()",
            "(() => { class A extends f(B) { } /[//]/; })()",
            "(() => { class A { static { {} /[//]/ } } })()",
            "(() => { for (; f(() => { a; {} /[//]/ });) {} })()",
        ] {
            let t = format!("`${{{code}}}`");
            assert_eq!(n(&rewrite(&format!("{t}; a + b"))), n(&format!("{t}; __add(a,  b)")), "{t}");
            assert_eq!(substitutions(&t), [code], "{t}");
        }
        for value in [
            "/a/",
            "/a/g",
            "a++",
            "a--",
            "({})",
            "{}",
            "{a: 1}",
            "function () {}",
            "(function () {})",
            "x = {}",
            "({a: {}})",
            "{a: {}}",
            "a ? b : {}",
            "x = async function () {}",
            "return function f() {}",
            "return {}",
            "x = class A { m() {} }",
            "x = function () { a: {} }",
            "f(async () => {})",
            "[...a]",
            "o.function",
            "6\nof",
            "o.\\u{61}typeof",
            "o.\\u0061typeof",
            "\\u{74}ypeof",
        ] {
            let t = format!("`${{{value} / b}} ${{c / d}}`");
            assert_eq!(substitutions(&t), [format!("{value} / b"), "c / d".to_string()], "{t}");
        }
    }

    /// A division after a value keeps a substitution's end certain, so its template lists no name
    /// (and its expression gets no `with` scope); a `/` after what a regex could follow instead
    /// lists every name from the substitution's start.
    #[test]
    fn a_division_after_a_value_in_a_substitution_lists_no_name() {
        for src in [
            "`${Math.round(time / 2)}`",
            "`${Math.round(time / 2)} ${a / b} ${c[0] / d}`",
            "`${f(a) / 2} ${'s' / 2} ${8 / 2} ${(a) / 2} ${o.if / 2} ${a /* c */ / b}`",
            "`${`x` / 2}`",
        ] {
            assert_eq!(written_names(src), Vec::<String>::new(), "{src}");
        }
        // A write after a certain division is found, in the template and after it.
        assert_eq!(written_names("`${Math.round(time / 2)}`; length = 5"), ["length"]);
        assert_eq!(written_names("`${Math.round(time / 2)} ${length = 5}`"), ["length"]);
        for src in [
            "`${Math.round(i++ / 2)}`",
            "`${Math.round(i-- / 2)}`",
            "`${(() => { if (a) /}}/.test(s); Math.round(1) })()}`",
            "`${(() => { for await (x of y) /}}/.test(s); Math.round(1) })()}`",
            "`${(() => { if (a) {} /}}/.test(s); Math.round(1) })()}`",
            "`${(() => { var of = 1; Math.round(of / 2) })()}`",
            "`${Math.round(/a/.test(s))}`",
            "`${Math.round(`${a}` / 2)}`",
        ] {
            assert!(written_names(src).contains(&"Math".to_string()), "{src}");
        }
    }

    /// A `/*` that nothing closes is looked for once, not once per `/*`.
    #[test]
    fn many_unclosed_comment_marks_scan_quickly() {
        let start = std::time::Instant::now();
        written_names(&"`${a] /*}`;".repeat(100_000));
        assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    }

    /// `await` and `yield` are keywords only in an `async` function and in a generator; elsewhere
    /// they are names (`var await = 6; await / 2`), and the `/` after one divides.
    #[test]
    fn await_and_yield_are_names_outside_an_async_function_and_a_generator() {
        for w in ["await", "yield"] {
            // A name: the `/` divides, in a template's `${…}` and outside it.
            let t = format!("`${{{w} / {{a: 1}}.a}} ${{b}}`");
            assert_eq!(substitutions(&t), [format!("{w} / {{a: 1}}.a"), "b".to_string()], "{t}");
            for src in [format!("var {w} = 6; `${{{w} / 2}}`; a + b"), format!("var {w} = 6; {w} / 2; a + b"), format!("{w} = 6;\n`${{1 + {w} / 2}}`; a + b")] {
                assert!(rewrite(&src).contains("__add(a"), "{src}");
                assert_eq!(tokenize(&src).0.iter().filter(|k| k.kind == Kind::Regex).count(), 0, "{src}");
            }
        }
        // A keyword: the `/` starts a regex, whose `/*` starts no comment.
        for code in [
            "(async () => { await /[/*]/.test(s); })()",
            "(async function f() { await /[/*]/.test(s); })()",
            "({ async m() { await /[/*]/.test(s); } }).m()",
            "(function* () { yield /[/*]/.test(s); })()",
            "({ *g() { yield /[/*]/.test(s); } }).g()",
            "({ async *g() { yield /[/*]/; await /[/*]/; } }).g()",
            "(class { static *g() { yield /[/*]/; } }).g()",
            "(async x => await /[/*]/.test(x))()",
            "(function /*c*/ *g() { yield /[/*]/; })()",
            "(function* /*c*/ g() { yield /[/*]/; })()",
            "(function* \\u0067() { yield /[/*]/; })()",
        ] {
            let t = format!("`${{{code}}}`");
            assert_eq!(tokenize(&format!("{t}; a")).0.len(), 3, "{t}");
            assert_eq!(substitutions(&t), [code], "{t}");
        }
        // A name again after the function, in one inside it, and in a call of `async`.
        for value in [
            "(async () => { })() + await",
            "(function* () { })() + yield",
            "[async x => x, await]",
            "(async () => { function f() { return await / 2 } })() / b",
            "({ async m() { }, n() { return await / 2 } })",
            "async(a) + await",
            "o.async * await",
        ] {
            let t = format!("`${{{value} / b}} ${{c / d}}`");
            assert_eq!(substitutions(&t), [format!("{value} / b"), "c / d".to_string()], "{t}");
        }
        // And outside a template.
        for src in ["async function f() { await /a+b/.test(s) }", "function* g() { yield /a+b/.test(s) }"] {
            assert_eq!(n(&rewrite(src)), n(src), "{src}");
        }
    }

    /// A template in a generator or an `async` function: its `yield` and `await` are keywords, which
    /// the template's own text does not show, so a regex after one (whose `}` ends no substitution)
    /// keeps the end uncertain, and a write after it is found.
    #[test]
    fn a_write_after_a_regex_in_a_generator_or_an_async_function_is_found() {
        for src in [
            "function* g() { `${yield /}/ ? (length = 5) : 0}`; }",
            "var g = function* () { `${yield /}/ ? (length = 5) : 0}`; };",
            "var o = { *g() { `${yield /}/ ? (length = 5) : 0}`; } };",
            "async function f() { `${await /}/ ? (length = 5) : 0}`; }",
            "var f = async () => `${await /}/ ? (length = 5) : 0}`;",
            "var o = { async m() { `${await /}/.test(s) ? (length = 5) : 0}`; } };",
            "async function f() { `${`${await /}/ ? (length = 5) : 0}`}`; }",
            "async function f() { var [a = `${await /}/ ? (length = 5) : 0}`] = []; }",
        ] {
            assert!(written_names(src).contains(&"length".to_string()), "{src}");
        }
        // Without one around it, they are names, and a division after one is certain.
        assert_eq!(written_names("`${Math.round(await / 2)} ${Math.round(yield / 2)}`"), Vec::<String>::new());
    }

    /// `for await (length of …)` writes its target like any other loop.
    #[test]
    fn a_for_await_loop_writes_its_target() {
        assert_eq!(written_names("async function f() { for await (length of [5]) {} }"), ["length"]);
        assert_eq!(written_names("async function f() { for await ([ease, o.x] of a) {} }"), ["ease"]);
        assert!(written_names("async function f() { await (length in o); }").is_empty(), "no loop");
    }

    /// A `/` right after the end of a statement or an arrow function, and in a class's computed name.
    #[test]
    fn a_regex_is_told_from_a_division_where_the_code_around_it_ends() {
        // Each `/a+b/` is a regex, so its `+` is no arithmetic.
        for code in [
            "for (var let of /a+b/.exec('ab') || []) n++",
            "for (let let_ of /a+b/.exec('ab') || []) n++",
            "function f() { return\n{} /a+b/ }",
            "l: for (;;) { break\n{} /a+b/ }",
            "l: for (;;) { break l\n/a+b/ }",
            "l: for (;;) { continue l\n{} /a+b/ }",
            "function* g() { ({ m(a) {}, [yield /a+b/]() {} }) }",
            "function* g() { function f(a = 1) {} yield /a+b/ }",
            "function* g() { yield\n{} /a+b/ }",
            "function* g() { class C { [yield /a+b/.test('ab')]() {} } }",
            "function* g() { class C { x = 1; *[yield /a+b/.test('ab')]() {} } }",
            "function* g() { class C { m() {} [yield /a+b/.test('ab')] = 1 } }",
            "async (x) => x ? await /a+b/ : await /a+b/",
            "async (x) => (c ? y => y : 1, await /a+b/)",
        ] {
            assert_eq!(n(&rewrite(code)), n(code), "{code}");
            assert_eq!(tokenize(&format!("`${{{code}\n}}`; a")).0.len(), 3, "{code}");
        }
        // And each `/ (…) /` divides twice.
        for code in [
            "var await = 10; false ? async x => x : await / (length = 5) / 2",
            "var await = 10; c ? async x => x ? 1 : 2 : await / (length = 5) / 2",
            "var let = 10, a = let / (length = 5) / 2",
            "function f() { return {} / (length = 5) / 2 }",
            "function* g() { function f(yield = 10, a = yield / (length = 5) / 2) {} }",
            "function* g() { ({ m(yield, a = yield / (length = 5) / 2) {} }) }",
            "function* g() { ({ a: 1, 'm'(yield, a = yield / (length = 5) / 2) {} }) }",
            "function* g() { ({ 1.5(yield, a = yield / (length = 5) / 2) {} }) }",
            "function* g() { ({ ['m'](yield, a = yield / (length = 5) / 2) {} }) }",
            "async function g() { ({ set x(a = await / (length = 5) / 2) {} }) }",
        ] {
            assert_eq!(written_names(code).iter().filter(|x| *x == "length").count(), 1, "{code}");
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
        // Also on the line after a value: only a loop's header makes it a keyword.
        assert_eq!(n(&rewrite("var of = 6\nof / 2; x + 1")), n("var of = 6\nof / 2; __add(x,  1)"));
        assert_eq!(n(&rewrite("f(6\n, of / 2); x + 1")), n("f(6\n, of / 2); __add(x,  1)"));
        assert_eq!(written_names("var of=6\nof/2; length=5; length===5?1:0"), ["of", "length"]);
        for head in ["for (x of ", "for (of of ", "for (var of of ", "for await (x of ", "for (const [a, b] of "] {
            assert_eq!(n(&rewrite(&format!("{head}/[/*]/.exec(s)) a + b"))), n(&format!("{head}/[/*]/.exec(s)) __add(a,  b)")), "{head}");
        }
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
        for head in ["typeof", "void", "delete", "new", "in", "instanceof", "return", "a +", "a -", "a ?", "a ||", "a <", "a *", "a %", "a ~", "a ^"] {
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

    /// A `/*`, `*/` or `//` inside a string, a regex or a nested template before a member is no
    /// comment: what came before the name is read from the scan of the code, not searched for in
    /// the text.
    #[test]
    fn a_comment_marker_in_a_string_or_a_regex_before_a_member_is_no_comment() {
        let t = "`${routes[\"/*\"]./*c*/default / 2}`; length = 5; 8 / 2";
        assert!(written_names(t).contains(&"length".to_string()));
        assert_eq!(n(&rewrite(t)), n("`${routes[\"/*\"]./*c*/default / 2}`; length = 5; __div(8, 2)"));
        for head in [
            "routes[\"/*\"]./*c*/default",
            "routes['/*'] /* c */ . in",
            "s['*/'] + o./*c*/typeof",
            "/[//]/.source + o.\ntypeof",
            "/[/*]/.source + o./*c*/typeof",
            "`/*` + o./*c*/typeof",
            "`${'/*'}` + o./*c*/typeof",
            "'//' + o.\ntypeof",
        ] {
            let t = format!("`${{{head} / {{a: 1}}.a}} ${{b}}`");
            assert_eq!(substitutions(&t), [format!("{head} / {{a: 1}}.a"), "b".to_string()], "{head}");
        }
        // The same markers before a keyword leave it a keyword: a regex.
        for head in ["routes[\"/*\"]; typeof", "'*/' + /* c */ void", "/[//]/.source +\ntypeof"] {
            let t = format!("`${{{head} /[/*]/}} ${{b}}`");
            assert_eq!(substitutions(&t), [format!("{head} /[/*]/"), "b".to_string()], "{head}");
        }
        // A loop's `of` after a target read the same way.
        let t = "`${for (routes[\"/*\"]./*c*/default of /[/*]/.exec(s)) {}} ${b}`";
        assert_eq!(substitutions(t), ["for (routes[\"/*\"]./*c*/default of /[/*]/.exec(s)) {}", "b"]);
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
    fn the_star_of_a_generator_method_multiplies_nothing() {
        for src in [
            "class C { static *g() {} }",
            "class C { async *g() {} }",
            "class C { static async *g() {} }",
            "class C { static *[k]() {} }",
            "class C { static *#g() {} }",
            "class C { a; static *g() {} }",
            "class C { m() {} static *g() {} }",
            "class C { a = 1\nstatic\n*g()\n{} }",
            "o = { async *'g'() {} }",
            "o = { a: 1, async *1() {} }",
        ] {
            assert_eq!(n(&rewrite(src)), n(src), "{src}");
        }
        assert_eq!(n(&rewrite("class C { static *g() { yield a * b } }")), n("class C { static *g() { yield __mul(a, b) } }"));
        // A variable of that name is multiplied as any other.
        assert_eq!(n(&rewrite("{ x = async * g() }")), n("{ x = __mul(async, g()) }"));
        assert_eq!(n(&rewrite("{ async * g(); }")), n("{ __mul(async, g()); }"));
        assert_eq!(n(&rewrite("{ x = async * g()\n{ y } }")), n("{ x = __mul(async, g())\n{ y } }"));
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
