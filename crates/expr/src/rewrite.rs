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
    /// A word that reads as a keyword but is a name here.
    is_name: bool,
}

impl Tok {
    fn is(&self, p: &str) -> bool {
        self.kind == Kind::Punct && self.text == p
    }
    fn is_kw(&self, k: &[&str]) -> bool {
        self.kind == Kind::Ident && !self.is_name && k.contains(&self.text.as_str())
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
    c.is_alphabetic() || c == '_' || c == '$' || (!c.is_ascii() && !c.is_whitespace())
}
fn is_ident_part(c: char) -> bool {
    is_ident_start(c) || c.is_ascii_digit()
}

/// Can a `/` after `prev` start a regular expression literal?
fn regex_allowed(prev: Option<&Tok>) -> bool {
    match prev {
        None => true,
        Some(t) => match t.kind {
            Kind::Num | Kind::Str | Kind::Template | Kind::Regex => false,
            Kind::Ident => t.is_kw(DELIM_KW) || t.is_kw(PREFIX_KW),
            Kind::Punct => !matches!(t.text.as_str(), ")" | "]" | "}" | "++" | "--"),
        },
    }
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

fn skip_template(c: &[char], mut i: usize) -> usize {
    i += 1;
    let mut depth = 0usize;
    while i < c.len() {
        match c[i] {
            '\\' => i += 1,
            '`' if depth == 0 => return i + 1,
            '$' if c.get(i + 1) == Some(&'{') => {
                depth += 1;
                i += 1;
            }
            '{' if depth > 0 => depth += 1,
            '}' if depth > 0 => depth -= 1,
            '\'' | '"' if depth > 0 => {
                i = skip_string(c, i);
                continue;
            }
            _ => {}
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
    let mut out: Vec<Tok> = Vec::new();
    let mut ws = String::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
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
            i = skip_string(&c, i);
            Kind::Str
        } else if ch == '`' {
            i = skip_template(&c, i);
            Kind::Template
        } else if ch.is_ascii_digit() || (ch == '.' && c.get(i + 1).is_some_and(|d| d.is_ascii_digit())) {
            i = skip_number(&c, i);
            Kind::Num
        } else if is_ident_start(ch) {
            while i < c.len() && is_ident_part(c[i]) {
                i += 1;
            }
            Kind::Ident
        } else if ch == '/' && regex_allowed(out.last()) {
            i = skip_regex(&c, i);
            Kind::Regex
        } else {
            i += punct_len(&c, i);
            Kind::Punct
        };
        let nl = ws.contains(is_line_break);
        out.push(Tok { kind, text: c[start..i].iter().collect(), ws: std::mem::take(&mut ws), nl, is_name: false });
    }
    (out, ws)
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

/// The bracket tree of a script, with each keyword that is a name there (`let`, `await`, `yield`, a
/// member called `class`) marked as one.
fn tree(toks: Vec<Tok>) -> Vec<Item> {
    let mut items = build(toks);
    mark_names(&mut items, Function::default(), Inside::Statements);
    items
}

/// Is the `let` at `i` a name (`var let = 2; x = let - 1`), and not a declaration's?
fn let_is_a_name(items: &[Item], i: usize) -> bool {
    let declares = items.get(i + 1).is_some_and(|x| matches!(x.group(), Some("[" | "{")) || x.tok().is_some_and(|t| t.kind == Kind::Ident));
    let operand = i.checked_sub(1).and_then(|k| items[k].tok()).is_some_and(|t| match t.kind {
        Kind::Punct => !matches!(t.text.as_str(), ";" | ":" | "++" | "--"),
        _ => t.is_kw(PREFIX_KW),
    });
    operand || !declares
}

/// Is the item at `i` the `async` before a function's, method's or arrow function's header?
fn is_async_modifier(items: &[Item], i: usize) -> bool {
    items[i].tok().is_some_and(|t| t.is_kw(&["async"])) && !names_a_member(items, i) && items.get(i + 1).is_some_and(|x| !x.nl())
}

/// Whether the arrow function whose `=>` is at `i` is async (`async x =>`, `async (…) =>`).
fn arrow_is_async(items: &[Item], i: usize) -> bool {
    i.checked_sub(2).is_some_and(|k| is_async_modifier(items, k))
}

/// What a function is, as far as a name's meaning needs it.
#[derive(Clone, Copy, Default)]
struct Function {
    is_async: bool,
    generator: bool,
}

/// What a bracket holds, as far as a name's meaning needs it.
#[derive(Clone, Copy, PartialEq)]
enum Inside {
    /// `( … )` or `[ … ]`.
    Brackets,
    /// A block, a function's body or the whole script.
    Statements,
    /// An object literal or a class body: a `{ … }` after a `( … )` is a method's.
    Members,
}

/// What the bracket at `i` holds, itself in an `inside`; `class_body`: it is a class's `{ … }`;
/// `in_conditional`: a `:` before it is a conditional's.
fn holds(items: &[Item], i: usize, inside: Inside, class_body: bool, in_conditional: bool) -> Inside {
    if items[i].group() != Some("{") {
        return Inside::Brackets;
    }
    let object = match i.checked_sub(1).map(|k| &items[k]) {
        None => inside == Inside::Brackets,
        Some(Item::Group { .. }) => false,
        Some(Item::Tok(t)) => match t.kind {
            Kind::Punct if t.is(":") => inside == Inside::Members || in_conditional,
            Kind::Punct => !matches!(t.text.as_str(), ";" | "=>" | "++" | "--"),
            // Neither goes on over a line break.
            _ if t.is_kw(&["return", "yield"]) => !items[i].nl(),
            _ => t.is_kw(PREFIX_KW) || t.is_kw(&["throw", "case", "in", "instanceof", "of", "extends"]),
        },
    };
    if object || class_body { Inside::Members } else { Inside::Statements }
}

/// For each of `items`, whether the last `:` up to it is a conditional's.
fn after_conditional_colons(items: &[Item]) -> Vec<bool> {
    let (mut open, mut conditional) = (0usize, false);
    let after = |it: &Item| {
        if it.is(";") {
            open = 0;
        } else if it.is("?") {
            open += 1;
        } else if it.is(":") {
            conditional = open > 0;
            open = open.saturating_sub(1);
        }
        conditional
    };
    items.iter().map(after).collect()
}

/// Is the `class` or `function` at `i`, in an object literal or a class body, the name of a member
/// (`class C { class; m() {} }`)? In a value one comes after an operator.
fn is_a_members_name(items: &[Item], i: usize) -> bool {
    let after_operator = i.checked_sub(1).and_then(|k| items[k].tok()).is_some_and(|t| match t.kind {
        Kind::Punct => !matches!(t.text.as_str(), ";" | "," | "++" | "--"),
        _ => t.is_kw(PREFIX_KW) || t.is_kw(&["async", "extends", "in", "instanceof", "yield"]),
    });
    items[i].tok().is_some_and(|t| t.is_kw(&["class", "function"])) && !after_operator
}

/// The function whose body is the `{ … }` at `i`, in an `inside`; `None` when it is no function's.
fn function_of_body(items: &[Item], i: usize, inside: Inside) -> Option<Function> {
    let before = i.checked_sub(1)?;
    if items[before].is("=>") {
        return Some(Function { is_async: arrow_is_async(items, before), generator: false });
    }
    if items[before].group() != Some("(") {
        return None;
    }
    // Backwards from the `(`: a name or a key, `#` or `*`, `function`, `async`.
    let is_function_at = |k: &usize| is_function(&items[*k]);
    let mut at = before.checked_sub(1);
    if at.is_some_and(|k| !items[k].is("*") && (inside == Inside::Members || !is_function(&items[k]))) {
        at = at?.checked_sub(1);
    }
    let mut generator = false;
    while let Some(sign) = at.filter(|k| items[*k].is("#") || items[*k].is("*")) {
        generator |= items[sign].is("*");
        at = sign.checked_sub(1);
    }
    let function = at.filter(is_function_at);
    if function.is_none() && inside != Inside::Members {
        return None;
    }
    let modifier = if function.is_some() { at?.checked_sub(1) } else { at };
    Some(Function { is_async: modifier.is_some_and(|k| is_async_modifier(items, k)), generator })
}

/// Which of `items` is the body of a class. What a class extends can have a body of its own
/// (`class extends class {} {}`).
fn class_bodies(items: &[Item]) -> Vec<bool> {
    // The functions and classes whose body is still to come: whether each is a class.
    let mut open = Vec::new();
    let is_class_body = |j: usize| {
        if starts_body(items, j) {
            open.push(is_class(items, j));
        }
        is_body(items, j) && open.pop() == Some(true)
    };
    (0..items.len()).map(is_class_body).collect()
}

/// The function whose parameters are the `( … )` at `i`, in an `inside`; `None` when they are no
/// function's or method's.
fn function_of_parameters(items: &[Item], i: usize, inside: Inside, class_bodies: &[bool]) -> Option<Function> {
    let body = items.get(i + 1).filter(|b| b.group() == Some("{") && !class_bodies[i + 1]);
    body.and_then(|_| function_of_body(items, i + 1, inside))
}

/// Mark each `let` in `items` that declares nothing, each `await` outside async functions, each
/// `yield` outside generators and each member called `class` or `function` as a name. `function` is
/// the one around `items`.
fn mark_names(items: &mut [Item], function: Function, inside: Inside) {
    for i in 0..items.len() {
        let is_name = inside == Inside::Members && is_a_members_name(items, i);
        if let Item::Tok(t) = &mut items[i] {
            t.is_name = is_name;
        }
    }
    // The arrow functions item `i` is in the expression of (`async () => await f()`): whether each
    // is async, and its open `? :`.
    let mut arrows: Vec<(bool, usize)> = Vec::new();
    let (class_bodies, in_conditional) = (class_bodies(items), after_conditional_colons(items));
    for i in 0..items.len() {
        if items[i].is(";") || items[i].is(",") || starts_new_line_statement(items, i) {
            arrows.clear();
        } else if items[i].is(":") {
            // The `:` of a conditional around an arrow function ends it.
            while arrows.pop_if(|(_, conditionals)| *conditionals == 0).is_some() {}
            if let Some((_, conditionals)) = arrows.last_mut() {
                *conditionals -= 1;
            }
        } else if items[i].is("?")
            && let Some((_, conditionals)) = arrows.last_mut()
        {
            *conditionals += 1;
        }
        let within = arrows.last().map_or(function, |(is_async, _)| Function { is_async: *is_async, generator: false });
        if items[i].is("=>") {
            arrows.push((arrow_is_async(items, i), 0));
        }
        let held = holds(items, i, inside, class_bodies[i], in_conditional[i]);
        let own = match items[i].group() {
            Some("{") if !class_bodies[i] => function_of_body(items, i, inside),
            Some("(") => function_of_parameters(items, i, inside, &class_bodies),
            _ => None,
        };
        let let_name = let_is_a_name(items, i);
        match &mut items[i] {
            Item::Group { inner, .. } => mark_names(inner, own.unwrap_or(within), held),
            Item::Tok(t) => {
                t.is_name |= (!within.is_async && t.text == "await") || (!within.generator && t.text == "yield") || (let_name && t.text == "let");
            }
        }
    }
}

/// A rewritten operand or expression: leading whitespace kept apart so helper calls start where
/// the expression did (keeps automatic semicolon insertion unchanged).
struct Piece {
    ws: String,
    body: String,
}

/// What a sequence of items is the inside of.
#[derive(Clone, Copy, PartialEq)]
enum Seq {
    /// `( … )` or `[ … ]`, or a part of an expression.
    Brackets,
    /// `{ … }`, or the whole expression: statements, unless it is an object literal.
    Braces,
    /// The `{ … }` of a `switch`.
    Switch,
}

impl Seq {
    fn of(open: &Tok) -> Seq {
        if open.text == "{" { Seq::Braces } else { Seq::Brackets }
    }
}

fn raw(item: &Item) -> Piece {
    let seq = match item {
        Item::Group { open, .. } => Seq::of(open),
        Item::Tok(_) => Seq::Brackets,
    };
    raw_as(item, seq)
}

/// [`raw`] of a group whose inside is a `seq`.
fn raw_as(item: &Item, seq: Seq) -> Piece {
    match item {
        Item::Tok(t) => Piece { ws: t.ws.clone(), body: t.text.clone() },
        Item::Group { open, inner, close } => {
            let mut body = open.text.clone();
            body.push_str(&rewrite_seq(inner, seq));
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
            Kind::Ident => !t.is_kw(DELIM_KW) || is_class(items, i),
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
    let (mut p, mut j) = if is_async_function(items, i) {
        let (function, end) = function_atom(items, i + 1);
        let mut p = raw(first);
        p.body.push_str(&function.ws);
        p.body.push_str(&function.body);
        (p, end)
    } else if is_function(first) {
        function_atom(items, i)
    } else if is_class(items, i) {
        class_atom(items, i)
    } else {
        (raw(first), i + 1)
    };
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

/// Is the item at `i` the `async` of an `async function` (no line break may come between them)?
fn is_async_function(items: &[Item], i: usize) -> bool {
    items[i].tok().is_some_and(|t| t.is_kw(&["async"])) && items.get(i + 1).is_some_and(|f| is_function(f) && !f.nl())
}

/// Is the item at `i` the `class` of a class, and not a key or a method of that name (`{class: 1}`)?
fn is_class(items: &[Item], i: usize) -> bool {
    items[i].tok().is_some_and(|t| t.is_kw(&["class"]))
        && items.get(i + 1).is_some_and(|x| x.group() == Some("{") || x.tok().is_some_and(|t| t.kind == Kind::Ident))
}

/// `class [name] [extends …] { body }` from the `class` keyword at `i`, as one atom.
fn class_atom(items: &[Item], i: usize) -> (Piece, usize) {
    let end = class_end(items, i);
    let mut p = raw(&items[i]);
    items[i + 1..end].iter().for_each(|it| push(&mut p, it));
    (p, end)
}

/// Where the class whose `class` keyword is at `i` ends, after its body. What it extends may have a
/// body of its own (`class extends class {} {}`).
fn class_end(items: &[Item], i: usize) -> usize {
    let (mut j, mut bodies) = (i + 1, 1usize);
    while bodies > 0 && j < items.len() {
        if is_body(items, j) {
            bodies -= 1;
        } else if starts_body(items, j) {
            bodies += 1;
        }
        j += 1;
    }
    j
}

/// Is the item at `j` a `{ … }` that can be a function's or class's body, and not the object a
/// class extends (`class extends {}.constructor {}`)?
fn is_body(items: &[Item], j: usize) -> bool {
    let extended = j.checked_sub(1).is_some_and(|k| items[k].tok().is_some_and(|t| t.is_kw(&["extends"])) && !names_a_member(items, k));
    items[j].group() == Some("{") && !extended
}

/// Is the item at `j` the keyword of a function or class, whose `{ … }` comes later?
fn starts_body(items: &[Item], j: usize) -> bool {
    items[j].tok().is_some_and(|t| t.is_kw(&["function", "class"])) && !names_a_member(items, j)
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
/// `}`: whatever follows is a new statement, never an operand of it.
fn at_statement_start(items: &[Item], i: usize, seq: Seq) -> bool {
    // `async function`: the statement starts at `async`.
    let at = i.checked_sub(1).filter(|k| is_async_function(items, *k)).unwrap_or(i);
    let Some(before) = at.checked_sub(1) else {
        return seq != Seq::Brackets;
    };
    match &items[before] {
        // A block, an `if (…)`/`while (…)` header or a value the line break ends.
        Item::Group { .. } => true,
        // Known limit: after a label a function declaration is still read as an expression (that
        // `:` cannot be told from an object literal's here).
        Item::Tok(t) if t.is(":") => seq == Seq::Switch && ends_a_case(items, before),
        Item::Tok(t) => t.is(";") || t.is_kw(&["else", "do"]) || ends_value(t),
    }
}

/// Is the `:` at `colon` in a `switch` body the end of `case …:` or `default:`, and not a
/// conditional's?
fn ends_a_case(items: &[Item], colon: usize) -> bool {
    let mut colons = 0usize;
    for k in (0..colon).rev() {
        let key = |word: &str| items[k].tok().is_some_and(|t| t.is_kw(&[word])) && !names_a_member(items, k);
        if key("case") || key("default") {
            return colons == 0;
        } else if items[k].is(":") {
            colons += 1;
        } else if items[k].is("?") {
            let Some(rest) = colons.checked_sub(1) else { return false };
            colons = rest;
        }
    }
    false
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

/// End of the right-hand side of an assignment starting at `i`: a `;`, a `,`, the `:` of a
/// conditional around it (`a ? x += 1 : y`) or a line on which a new statement starts.
fn assignment_end(items: &[Item], i: usize) -> usize {
    let mut j = i;
    // The open `? :`, and the functions and classes whose `{ … }` comes yet.
    let (mut conditionals, mut bodies) = (0usize, 0usize);
    while let Some(it) = items.get(j) {
        let outer_colon = it.is(":") && conditionals == 0;
        let brace = it.group() == Some("{");
        if it.is(";") || it.is(",") || outer_colon || (j > i && !(brace && bodies > 0) && starts_new_line_statement(items, j)) {
            break;
        }
        if it.is("?") {
            conditionals += 1;
        } else if it.is(":") {
            conditionals -= 1;
        } else if is_body(items, j) {
            bodies = bodies.saturating_sub(1);
        } else if starts_body(items, j) {
            bodies += 1;
        }
        j += 1;
    }
    j
}

/// Does the item at `j` of a right-hand side start a statement because it is on a new line
/// (automatic semicolon insertion)? Only when a value ends before the line break and the item
/// cannot continue it: an operator, a `.`, a `(`, a `[` or a template does, but none of the last
/// three continues `i++`, and only a conditional's `:` a `yield`.
fn starts_new_line_statement(items: &[Item], j: usize) -> bool {
    let (Some(it), Some(k)) = (items.get(j), j.checked_sub(1)) else { return false };
    if !it.nl() {
        return false;
    }
    // Nothing but a conditional's `:` continues an arrow function after its `{ … }`.
    if items[k].group() == Some("{") && k.checked_sub(1).is_some_and(|a| items[a].is("=>")) {
        return !it.is(":");
    }
    let is_update = |k: usize| items[k].is("++") || items[k].is("--");
    let postfix = is_update(k) && !items[k].nl() && k.checked_sub(1).is_some_and(|b| !is_update(b) && ends_operand(items, b));
    if postfix {
        return starts_afresh(it) || matches!(it.group(), Some("(" | "[")) || it.tok().is_some_and(|t| t.kind == Kind::Template);
    }
    let yields = items[k].tok().is_some_and(|t| t.is_kw(&["yield"])) && !names_a_member(items, k);
    (yields && !it.is(":")) || (!is_update(k) && ends_operand(items, k) && starts_afresh(it))
}

/// Does the item at `k` (no `++` or `--`) end a value? (`of` is a name here: a loop's comes in no
/// assignment.)
fn ends_operand(items: &[Item], k: usize) -> bool {
    match items[k].tok() {
        Some(t) if t.kind == Kind::Ident && names_a_member(items, k) => true,
        Some(t) => (ends_value(t) && !t.is_kw(&["function"])) || t.is_kw(&["of"]),
        None => true,
    }
}

/// Can an item after a value and a line break only start a new statement?
fn starts_afresh(it: &Item) -> bool {
    match it {
        Item::Tok(t) => starts_statement(t) || t.is_kw(&["of"]),
        Item::Group { open, .. } => open.is("{"),
    }
}

/// Is the item at `j` a member's name (`a.x`, `a?.x`, `this.#x`)?
fn names_a_member(items: &[Item], j: usize) -> bool {
    j.checked_sub(1).is_some_and(|k| items[k].is(".") || items[k].is("?.") || items[k].is("#"))
}

/// Rewrite a sequence of items, the inside of a `seq`.
fn rewrite_seq(items: &[Item], seq: Seq) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < items.len() {
        let it = &items[i];
        if it.tok().is_some_and(|t| t.is_kw(HEADER_KW)) && items.get(i + 1).and_then(Item::group) == Some("(") {
            push_piece(&mut out, raw(it));
            push_piece(&mut out, raw(&items[i + 1]));
            i += 2;
            if it.tok().is_some_and(|t| t.is_kw(&["switch"])) && items.get(i).and_then(Item::group) == Some("{") {
                push_piece(&mut out, raw_as(&items[i], Seq::Switch));
                i += 1;
            }
            continue;
        }
        // A function declaration ends at its `}` (#3212): `function f() {}\n-1` is two statements,
        // so the next line must not become an operand (`__sub(function f() {}, 1)` is NaN).
        if is_async_function(items, i) && at_statement_start(items, i, seq) {
            push_piece(&mut out, raw(it));
            i += 1;
            continue;
        }
        if is_function(it) && at_statement_start(items, i, seq) {
            let (p, j) = function_atom(items, i);
            push_piece(&mut out, p);
            i = j;
            continue;
        }
        if is_class(items, i) && at_statement_start(items, i, seq) {
            let (p, j) = class_atom(items, i);
            push_piece(&mut out, p);
            i = j;
            continue;
        }
        if let Some((p, j)) = chain(items, i) {
            // Compound assignment: `x += v` → `x = __add(x, (v))` (the target is evaluated twice,
            // which only matters for targets with side effects).
            if let Some(op) = items.get(j).and_then(Item::tok).filter(|t| t.kind == Kind::Punct && matches!(t.text.as_str(), "+=" | "-=" | "*=" | "/=")) {
                let end = assignment_end(items, j + 1);
                let rhs = rewrite_seq(&items[j + 1..end], Seq::Brackets);
                let h = helper(&op.text[..1]).unwrap_or("__add");
                let target = compound_assignment_target(items, i, j);
                out.push_str(&p.ws);
                out.push_str(&format!("{target} ={}{h}({target}, ({rhs}))", op.ws));
                // The call must not take the next line as its own (`x += i++⏎(2)`).
                if items.get(end).is_some_and(|it| !(it.is(";") || it.is(",") || it.is(":") || starts_afresh(it))) {
                    out.push(';');
                }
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
                out.push_str(&rewrite_seq(inner, Seq::of(open)));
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
        Kind::Ident => !t.is_kw(&["in", "instanceof", "of", "extends"]),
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
                while j < c.len() {
                    match c[j] {
                        '{' => depth += 1,
                        '}' if depth == 0 => break,
                        '}' => depth -= 1,
                        '\'' | '"' => {
                            j = skip_string(&c, j);
                            continue;
                        }
                        '`' => {
                            j = skip_template(&c, j);
                            continue;
                        }
                        _ => {}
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
    let mut out = rewrite_seq(&tree(toks), Seq::Braces);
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
    let mut out = rewrite_seq(&tree(toks), Seq::Braces);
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
    use super::{MAX_NESTING, check_nesting, rewrite};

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
    fn yield_is_a_name_outside_a_generator() {
        assert_eq!(n(&rewrite("x += yield\n+ y")), n("x = __add(x, (__add(yield,\ny)))"));
        assert_eq!(n(&rewrite("function* g() { h = () => { x += yield\n.p } }")), n("function* g() { h = () => { x = __add(x, (yield\n.p)) } }"));
        assert_eq!(n(&rewrite("function* g() {} x += yield\n[0]")), n("function* g() {} x = __add(x, (yield\n[0]))"));
        assert_eq!(n(&rewrite("o = { *g() { x += yield\n[0] } }")), n("o = { *g() { x = __add(x, (yield));\n[0] } }"));
    }

    /// The right side of a compound assignment ends where JavaScript ends it, not at every line
    /// break: a line that starts with an operator, a `.`, a `(` or a `[` continues it.
    #[test]
    fn a_compound_assignment_goes_on_over_a_line_break() {
        assert_eq!(n(&rewrite("x += a\n  * 2;")), n("x = __add(x, (__mul(a,\n 2)));"));
        assert_eq!(n(&rewrite("x -= a\n  + b\ny")), n("x = __sub(x, (__add(a,\n b)))\ny"));
        assert_eq!(n(&rewrite("x += o\n  .f(5)\n  .v")), n("x = __add(x, (o\n.f(5)\n.v))"));
        assert_eq!(n(&rewrite("x += c\n ? a\n : b\ny")), n("x = __add(x, (c\n? a\n: b))\ny"));
        assert_eq!(n(&rewrite("x += typeof\n a")), n("x = __add(x, (typeof\n a))"));
        assert_eq!(n(&rewrite("x += function f(a)\n{ return a }(4)")), n("x = __add(x, (function f(a)\n{ return a }(4)))"));
        assert_eq!(n(&rewrite("x += class C extends B\n{ m() {} }\ny")), n("x = __add(x, (class C extends B\n{ m() {} }))\ny"));
        // A conditional's `:` ends it, but not that of one inside.
        assert_eq!(n(&rewrite("c ? x += 5 : x -= 5")), n("c ? x = __add(x, (5)) : x = __sub(x, (5))"));
        assert_eq!(n(&rewrite("c ? x += d ? 1 : 2 : y")), n("c ? x = __add(x, (d ? 1 : 2)) : y"));
        // A new statement on the next line.
        for next in ["y = 2", "of = 2", "++y", "if (a) y = 2", "else y = 2", "{ y = 2 }", "'s'", "!y"] {
            assert_eq!(n(&rewrite(&format!("x += a\n{next}"))), n(&format!("x = __add(x, (a))\n{next}")), "{next}");
            assert_eq!(n(&rewrite(&format!("x += i++\n{next}"))), n(&format!("x = __add(x, (i++))\n{next}")), "{next}");
            assert_eq!(n(&rewrite(&format!("x += of\n{next}"))), n(&format!("x = __add(x, (of))\n{next}")), "{next}");
            assert_eq!(n(&rewrite(&format!("x += o.function()\n{next}"))), n(&format!("x = __add(x, (o.function()))\n{next}")), "{next}");
            assert_eq!(n(&rewrite(&format!("x += class {{}}\n{next}"))), n(&format!("x = __add(x, (class {{}}))\n{next}")), "{next}");
            assert_eq!(n(&rewrite(&format!("x += o.in\n{next}"))), n(&format!("x = __add(x, (o.in))\n{next}")), "{next}");
        }
        // Every line break ends a `yield`.
        assert_eq!(n(&rewrite("function* g() { x += yield\n(2) }")), n("function* g() { x = __add(x, (yield));\n(2) }"));
        assert_eq!(n(&rewrite("function* g() { x += yield\n- y }")), n("function* g() { x = __add(x, (yield));\n__neg(y) }"));
        // A `(` or `[` does not continue `i++`, but it does continue a name; a `++` may come before one.
        assert_eq!(n(&rewrite("x += i++\n(2)")), n("x = __add(x, (i++));\n(2)"));
        assert_eq!(n(&rewrite("x += i--\n[0]")), n("x = __add(x, (i--));\n[0]"));
        assert_eq!(n(&rewrite("x += i++\n`a`")), n("x = __add(x, (i++));\n`a`"));
        assert_eq!(n(&rewrite("x += a\n`b`")), n("x = __add(x, (a\n`b`))"));
        assert_eq!(n(&rewrite("c ? x += d ? yield\n: 1 : 2")), n("c ? x = __add(x, (d ? yield\n: 1)) : 2"));
        assert_eq!(n(&rewrite("c ? x += yield\n: y")), n("c ? x = __add(x, (yield))\n: y"));
        assert_eq!(n(&rewrite("x += class {}\n-y; 7")), n("x = __add(x, (__sub(class {},\ny))); 7"));
        assert_eq!(n(&rewrite("x += a\n(2)")), n("x = __add(x, (a\n(2)))"));
        assert_eq!(n(&rewrite("x += ++\ni")), n("x = __add(x, (++\ni))"));
        // Nor does a function's or a class's header end at a line break.
        assert_eq!(n(&rewrite("x += function\nf(a){ return a }(4)")), n("x = __add(x, (function\nf(a){ return a }(4)))"));
        assert_eq!(n(&rewrite("x += class C\nextends B\n{ m() {} }")), n("x = __add(x, (class C\nextends B\n{ m() {} }))"));
    }

    #[test]
    fn a_class_expression_is_an_operand_and_a_declaration_is_not() {
        assert_eq!(n(&rewrite("a = class {}.length - c")), n("a = __sub(class {}.length, c)"));
        assert_eq!(
            n(&rewrite("a = 1 + class C extends f(b - 1) { m() { return b - 1 } }")),
            n("a = __add(1, class C extends f(__sub(b, 1)) { m() { return __sub(b, 1) } })")
        );
        assert_eq!(n(&rewrite("a = class extends class {} {} - c")), n("a = __sub(class extends class {} {}, c)"));
        assert_eq!(n(&rewrite("C = 1 + class extends {}.constructor {}; 7")), n("C = __add(1, class extends {}.constructor {}); 7"));
        assert_eq!(n(&rewrite("x += class extends {}.constructor\n{}\ny")), n("x = __add(x, (class extends {}.constructor\n{}))\ny"));
        assert_eq!(
            n(&rewrite("switch (1) { case 1: class C {}\n-x; default: class D {}\n-x }")),
            n("switch (1) { case 1: class C {}\n__neg(x); default: class D {}\n__neg(x) }")
        );
        assert_eq!(n(&rewrite("x += c ? 1 : class {}\n-y")), n("x = __add(x, (c ? 1 : __sub(class {},\ny)))"));
        assert_eq!(n(&rewrite("new class { v = 2 }().v * 3")), n("__mul(new class { v = 2 }().v, 3)"));
        assert_eq!(n(&rewrite("class C {}\n-b")), n("class C {}\n__neg(b)"));
        assert_eq!(n(&rewrite("class C extends B {}\n[1, 2] - [1, 1]")), n("class C extends B {}\n__sub([1, 2], [1, 1])"));
        assert_eq!(n(&rewrite("o = {class: 1 - b, a: 2}")), n("o = {class: __sub(1, b), a: 2}"));
        assert_eq!(n(&rewrite("o = {class(a) { return a - b }}")), n("o = {class(a) { return __sub(a, b) }}"));
        assert_eq!(n(&rewrite("o.class - b")), n("__sub(o.class, b)"));
    }

    #[test]
    fn a_class_or_function_after_a_colon_is_a_declaration_only_after_a_case() {
        for f in ["class C {}", "function f() {}", "async function f() {}"] {
            for case in ["case 1:", "default:", "case 1: default:", "case a ? b : c:", "case 1: y = a ? b : c; case 2:"] {
                assert_eq!(n(&rewrite(&format!("switch (1) {{ {case} {f}\n-x }}"))), n(&format!("switch (1) {{ {case} {f}\n__neg(x) }}")), "{case} {f}");
            }
            assert_eq!(
                n(&rewrite(&format!("switch (1) {{ case 1: y = a ? b : {f}\n-x }}"))),
                n(&format!("switch (1) {{ case 1: y = a ? b : __sub({f},\nx) }}"))
            );
            for key in ["k", "case", "default"] {
                assert_eq!(n(&rewrite(&format!("o = {{{key}: {f} - 1}}"))), n(&format!("o = {{{key}: __sub({f}, 1)}}")), "{key} {f}");
            }
            assert_eq!(n(&rewrite(&format!("a ? b : {f} - c"))), n(&format!("a ? b : __sub({f}, c)")));
            assert_eq!(n(&rewrite(&format!("x += {f}\n+2;7"))), n(&format!("x = __add(x, (__add({f},\n2)));7")));
        }
        // A property named `extends` is not the keyword.
        assert_eq!(n(&rewrite("C = 1 + class extends o.extends {};7")), n("C = __add(1, class extends o.extends {});7"));
        assert_eq!(n(&rewrite("x += class extends o.extends {}\n{y=2}")), n("x = __add(x, (class extends o.extends {}))\n{y=2}"));
    }

    #[test]
    fn a_compound_assignment_ends_after_an_arrow_function_with_a_body() {
        for next in ["+2", "-2", "(2)", "[2]", "`2`"] {
            assert_eq!(n(&rewrite(&format!("x *= () => {{}}\n{next};7"))), n(&format!("x = __mul(x, (() => {{}}));\n{next};7")), "{next}");
        }
        assert_eq!(n(&rewrite("x *= () => {}\ny")), n("x = __mul(x, (() => {}))\ny"));
        assert_eq!(n(&rewrite("x *= c ? () => {}\n: 1\n+ 2")), n("x = __mul(x, (c ? () => {}\n: __add(1,\n2)))"));
        assert_eq!(n(&rewrite("x *= (() => {})\n+2")), n("x = __mul(x, (__add((() => {}),\n2)))"));
        assert_eq!(n(&rewrite("x *= () => y\n+2")), n("x = __mul(x, (() => __add(y,\n2)))"));
    }

    #[test]
    fn let_and_await_can_be_names() {
        for name in ["let", "await"] {
            assert_eq!(n(&rewrite(&format!("x += {name}\nx"))), n(&format!("x = __add(x, ({name}))\nx")), "{name}");
        }
        assert_eq!(n(&rewrite("async function g() {}\nx += await\nx")), n("async function g() {}\n\nx = __add(\nx, (await))\nx"));
        assert_eq!(n(&rewrite("h = async () => await a;x += await\nx")), n("h = async () => await a;x = __add(x, (await))\nx"));
        assert_eq!(n(&rewrite("x = 2 - let\n- a; let y = let * 3; let [z] = q")), n("x = __sub(__sub(2, let),\na); let y = __mul(let, 3); let [z] = q"));
        assert_eq!(n(&rewrite("i++\nlet y = 1 - a")), n("i++\nlet y = __sub(1, a)"));
        assert_eq!(n(&rewrite("async\ny => { x += await\nx }")), n("async\ny => { x = __add(x, (await))\nx }"));
        // In an async function `await` is the operator, which a line break does not end.
        for head in
            ["async function g() {", "async function* g() {", "h = async () => {", "h = async y => {", "o = { async m() {", "async function g() { if (a) {"]
        {
            assert_eq!(n(&rewrite(&format!("{head} x += await\nf() }}"))), n(&format!("{head} x = __add(x, (await\nf())) }}")), "{head}");
        }
        for head in [
            "async function g() { for await (y of z) {",
            "async function g() { f()\n{",
            "function f() { h = async () => {",
            "async function g() { h = c ? async () => 0 : 1;",
            "o = { async 'm'() {",
            "o = { async async() {",
            "class C { async #m() {",
            "class C { static async *#m() {",
            "o = { async [k]() {",
            "o = { async if() {",
            "f({ async m()\n{",
            "async function g() { if (a)\n{",
            "async function g() { o = c ? {} : 1; l: {",
            "async function g() { return\n{ if (a) {",
            "o = class extends class {} { async m()\n{",
            "o = class extends class { m() {} } { async m()\n{",
            "class C { class\nasync m() {",
            "class C { static class; async m() {",
            "class C { function\nclass\nasync m() {",
            "o = { a: class {}, async m() {",
        ] {
            assert_eq!(n(&rewrite(&format!("{head} x += await\nf() }}"))), n(&format!("{head} x = __add(x, (await\nf())) }}")), "{head}");
        }
        // The nearest function decides, and `async` can be a name.
        for head in [
            "async function g() { function f() {",
            "async function g() { h = () => {",
            "async function g() { o = { m() {",
            "async function g() { o = { get m() {",
            "async function g() { o = { m()\n{",
            "async function g() { o = { while() {",
            "async function g() { o = { k: { m()\n{",
            "async function g() { o = c ? 1 : { m()\n{",
            "async function g() { return { m()\n{",
            "async function g() { f([{ m()\n{",
            "async function g() { class C { m()\n{",
            "async function g() { class C extends f({}) { static m()\n{",
            "async function g() { o = { function() {",
            "o = { async() {",
            "o = { m: async => {",
            "function async() {",
            "o.async(y);{",
            "async function g() { o = class extends class {} { m()\n{",
        ] {
            assert_eq!(n(&rewrite(&format!("{head} x += await\nx }}"))), n(&format!("{head} x = __add(x, (await))\nx }}")), "{head}");
        }
        assert_eq!(n(&rewrite("c ? async () => 0 : x += await\nx")), n("c ? async () => 0 : x = __add(x, (await))\nx"));
        assert_eq!(n(&rewrite("c ? async () => d ? 1 : x += await\nf() : 2")), n("c ? async () => d ? 1 : x = __add(x, (await\nf())) : 2"));
        // A class's computed names belong to the function around it, a function's parameters to it.
        assert_eq!(
            n(&rewrite("async function g() { o = { C: class extends (Object) { [x += await\nf()]() {} } } }")),
            n("async function g() { o = { C: class extends (Object) { [x = __add(x, (await\nf()))]() {} } } }")
        );
        assert_eq!(
            n(&rewrite("async function f() { function g(a = (x += await\n* 2)) {} }")),
            n("async function f() { function g(a = (x = __add(x, (__mul(await,\n2))))) {} }")
        );
        assert_eq!(n(&rewrite("h = async () => x += await\nf()")), n("h = async () => x = __add(x, (await\nf()))"));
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
