//! The Bases expression language: lexer, parser and a static check that
//! every function and method an expression calls is one TurboVault
//! evaluates.
//!
//! Grammar, lowest precedence first: `||`, `&&`, `==` `!=`, `<` `<=` `>`
//! `>=`, `+` `-`, `*` `/` `%`, unary `!` `-`, then postfix member access
//! (`a.b`), indexing (`a[0]`, `note["my key"]`) and calls (`f(x)`,
//! `a.m(x)`). Literals are numbers, `'single'` or `"double"` quoted strings,
//! `true`, `false`, `null` and lists (`[1, 2, 3]`).
//!
//! A view's `order`, `sort` and `groupBy` name properties rather than
//! holding expressions: [`property_id`] reads `note.due-date` or
//! `note.date created` as the property of that name.

use std::fmt;

/// A parsed expression.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Expr {
    Number(f64),
    Str(String),
    Bool(bool),
    Null,
    /// `[a, b, c]`.
    List(Vec<Expr>),
    /// A bare name: a note property, or `file`, `note`, `formula`, `this`,
    /// or a lambda variable (`value`, `index`, `acc`).
    Ident(String),
    Member(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    /// `name(args)` when `target` is `None`, otherwise `target.name(args)`.
    Call {
        target: Option<Box<Expr>>,
        name: String,
        args: Vec<Expr>,
    },
    Unary(UnaryOp, Box<Expr>),
    Binary(BinaryOp, Box<Expr>, Box<Expr>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UnaryOp {
    Not,
    Neg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BinaryOp {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl fmt::Display for BinaryOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Or => "||",
            Self::And => "&&",
            Self::Eq => "==",
            Self::Ne => "!=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
            Self::Add => "+",
            Self::Sub => "-",
            Self::Mul => "*",
            Self::Div => "/",
            Self::Rem => "%",
        })
    }
}

/// Global functions TurboVault evaluates.
pub(crate) const FUNCTIONS: &[&str] = &[
    "if", "now", "today", "date", "duration", "list", "number", "min", "max", "link", "file",
];

/// Methods TurboVault evaluates, on whichever types have them.
pub(crate) const METHODS: &[&str] = &[
    // any
    "isTruthy",
    "isType",
    "toString",
    // string
    "contains",
    "containsAll",
    "containsAny",
    "startsWith",
    "endsWith",
    "isEmpty",
    "lower",
    "title",
    "trim",
    "replace",
    "repeat",
    "reverse",
    "slice",
    "split",
    // number
    "abs",
    "ceil",
    "floor",
    "round",
    "toFixed",
    // list
    "filter",
    "map",
    "reduce",
    "join",
    "sort",
    "unique",
    "flat",
    // date
    "date",
    "format",
    "time",
    // file
    "hasTag",
    "inFolder",
    "hasLink",
    "hasProperty",
    "asLink",
    // link
    "asFile",
    "linksTo",
    // object
    "keys",
    "values",
];

/// Bases functions and methods TurboVault does not evaluate. Named here so
/// the error can say so rather than calling them unknown.
const UNSUPPORTED: &[&str] = &[
    "escapeHTML",
    "html",
    "image",
    "icon",
    "random",
    "relative",
    "matches",
];

/// The expression a view's property id stands for. An id is a name, not an
/// expression: `note.due-date` is the property `due-date`, `note.date created`
/// the property `date created`, `formula.x` the formula `x`, `file.name` the
/// file's name, and an id with no prefix a note property.
pub(crate) fn property_id(id: &str) -> Expr {
    let id = id.trim();
    let (namespace, name) = match id.split_once('.') {
        Some((namespace @ ("note" | "file" | "formula"), name)) => (namespace, name),
        _ => ("note", id),
    };
    Expr::Member(
        Box::new(Expr::Ident(namespace.to_string())),
        name.to_string(),
    )
}

/// The deepest an expression may nest: parentheses, calls, indexes and
/// unary operators inside one another, and the operands of a chain such as
/// `a + b + c`, which nests one level per operator.
///
/// Parsing and evaluating an expression recurse once per level, and a
/// `.base` file is vault content, so without a bound a few hundred
/// parentheses overflowed the stack, and that ends the whole server.
pub(crate) const MAX_EXPRESSION_DEPTH: usize = 64;

fn too_deep(source: &str) -> String {
    format!(
        "{source:?} nests more than {MAX_EXPRESSION_DEPTH} levels deep, the limit for a Bases expression"
    )
}

/// Parse `source` into an expression.
pub(crate) fn parse(source: &str) -> Result<Expr, String> {
    let tokens = lex(source)?;
    let mut parser = Parser {
        tokens,
        pos: 0,
        nesting: 0,
        depth: 0,
    };
    let expr = parser.or().map_err(|error| match error {
        ParseError::TooDeep => too_deep(source),
        ParseError::Invalid(message) => message,
    })?;
    match parser.peek() {
        None => Ok(expr),
        Some(token) => Err(format!("unexpected {token} in {source:?}")),
    }
}

/// Refuse an expression that calls a function or method TurboVault doesn't
/// evaluate, naming it.
pub(crate) fn check(expr: &Expr, source: &str) -> Result<(), String> {
    let mut problem = None;
    walk(expr, &mut |node| {
        if problem.is_some() {
            return;
        }
        if let Expr::Call { target, name, .. } = node {
            let known = if target.is_some() {
                METHODS.contains(&name.as_str())
            } else {
                FUNCTIONS.contains(&name.as_str())
            };
            if !known {
                problem = Some(if UNSUPPORTED.contains(&name.as_str()) {
                    format!(
                        "{name}() in {source:?} is a Bases function TurboVault doesn't evaluate"
                    )
                } else if target.is_some() {
                    format!("{name}() in {source:?} is not a Bases method TurboVault knows")
                } else {
                    format!("{name}() in {source:?} is not a Bases function TurboVault knows")
                });
            }
        }
    });
    problem.map_or(Ok(()), Err)
}

fn walk(expr: &Expr, visit: &mut impl FnMut(&Expr)) {
    visit(expr);
    match expr {
        Expr::Member(inner, _) | Expr::Unary(_, inner) => walk(inner, visit),
        Expr::Index(a, b) | Expr::Binary(_, a, b) => {
            walk(a, visit);
            walk(b, visit);
        }
        Expr::Call { target, args, .. } => {
            if let Some(target) = target {
                walk(target, visit);
            }
            for arg in args {
                walk(arg, visit);
            }
        }
        Expr::List(items) => {
            for item in items {
                walk(item, visit);
            }
        }
        _ => {}
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(f64),
    Str(String),
    Ident(String),
    Op(&'static str),
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Number(n) => write!(f, "{n}"),
            Self::Str(s) => write!(f, "{s:?}"),
            Self::Ident(s) => write!(f, "{s}"),
            Self::Op(op) => write!(f, "{op:?}"),
        }
    }
}

const OPERATORS: &[&str] = &[
    "||", "&&", "==", "!=", "<=", ">=", "<", ">", "+", "-", "*", "/", "%", "!", "(", ")", "[", "]",
    ",", ".",
];

fn lex(source: &str) -> Result<Vec<Token>, String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = source.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c.is_ascii_digit() {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                // `1.toFixed` isn't a number with a fraction.
                if chars[i] == '.' && !chars.get(i + 1).is_some_and(char::is_ascii_digit) {
                    break;
                }
                i += 1;
            }
            let text: String = chars[start..i].iter().collect();
            tokens
                .push(Token::Number(text.parse().map_err(|_| {
                    format!("{text:?} is not a number in {source:?}")
                })?));
        } else if c == '"' || c == '\'' {
            let mut text = String::new();
            i += 1;
            loop {
                match chars.get(i) {
                    None => return Err(format!("unclosed string in {source:?}")),
                    Some(&q) if q == c => {
                        i += 1;
                        break;
                    }
                    Some('\\') => {
                        let escaped = chars
                            .get(i + 1)
                            .ok_or_else(|| format!("unclosed string in {source:?}"))?;
                        text.push(match escaped {
                            'n' => '\n',
                            't' => '\t',
                            other => *other,
                        });
                        i += 2;
                    }
                    Some(&other) => {
                        text.push(other);
                        i += 1;
                    }
                }
            }
            tokens.push(Token::Str(text));
        } else if c.is_alphabetic() || c == '_' || c == '$' {
            let start = i;
            while i < chars.len()
                && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '$')
            {
                i += 1;
            }
            tokens.push(Token::Ident(chars[start..i].iter().collect()));
        } else {
            let rest: String = chars[i..chars.len().min(i + 2)].iter().collect();
            let op = OPERATORS
                .iter()
                .find(|op| rest.starts_with(**op))
                .ok_or_else(|| format!("unexpected {c:?} in {source:?}"))?;
            tokens.push(Token::Op(op));
            i += op.chars().count();
        }
    }
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    /// How many parse calls are open inside one another, for the stack.
    nesting: usize,
    /// The depth of the tree the last parse call returned.
    depth: usize,
}

enum ParseError {
    /// Past [`MAX_EXPRESSION_DEPTH`].
    TooDeep,
    Invalid(String),
}

impl From<String> for ParseError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

type Parsed<T> = Result<T, ParseError>;

impl Parser {
    /// Note that the tree about to be returned is `depth` deep.
    fn reached(&mut self, depth: usize) -> Parsed<()> {
        if depth > MAX_EXPRESSION_DEPTH {
            return Err(ParseError::TooDeep);
        }
        self.depth = depth;
        Ok(())
    }

    /// Parse with `parse` one level further in, refusing past the limit
    /// before the stack grows any further.
    fn nested<T>(&mut self, parse: impl FnOnce(&mut Self) -> Parsed<T>) -> Parsed<T> {
        if self.nesting >= MAX_EXPRESSION_DEPTH {
            return Err(ParseError::TooDeep);
        }
        self.nesting += 1;
        let parsed = parse(self);
        self.nesting -= 1;
        parsed
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn eat(&mut self, op: &str) -> bool {
        if matches!(self.peek(), Some(Token::Op(o)) if *o == op) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, op: &str) -> Parsed<()> {
        if self.eat(op) {
            Ok(())
        } else {
            Err(ParseError::Invalid(match self.peek() {
                Some(token) => format!("expected {op:?} but found {token}"),
                None => format!("expected {op:?} at the end"),
            }))
        }
    }

    fn binary(
        &mut self,
        ops: &[(&str, BinaryOp)],
        next: fn(&mut Self) -> Parsed<Expr>,
    ) -> Parsed<Expr> {
        let mut left = next(self)?;
        let mut depth = self.depth;
        'outer: loop {
            for (text, op) in ops {
                if self.eat(text) {
                    let right = next(self)?;
                    depth = 1 + depth.max(self.depth);
                    self.reached(depth)?;
                    left = Expr::Binary(*op, Box::new(left), Box::new(right));
                    continue 'outer;
                }
            }
            self.depth = depth;
            return Ok(left);
        }
    }

    fn or(&mut self) -> Parsed<Expr> {
        self.binary(&[("||", BinaryOp::Or)], Self::and)
    }

    fn and(&mut self) -> Parsed<Expr> {
        self.binary(&[("&&", BinaryOp::And)], Self::equality)
    }

    fn equality(&mut self) -> Parsed<Expr> {
        self.binary(
            &[("==", BinaryOp::Eq), ("!=", BinaryOp::Ne)],
            Self::comparison,
        )
    }

    fn comparison(&mut self) -> Parsed<Expr> {
        self.binary(
            &[
                ("<=", BinaryOp::Le),
                (">=", BinaryOp::Ge),
                ("<", BinaryOp::Lt),
                (">", BinaryOp::Gt),
            ],
            Self::additive,
        )
    }

    fn additive(&mut self) -> Parsed<Expr> {
        self.binary(
            &[("+", BinaryOp::Add), ("-", BinaryOp::Sub)],
            Self::multiplicative,
        )
    }

    fn multiplicative(&mut self) -> Parsed<Expr> {
        self.binary(
            &[
                ("*", BinaryOp::Mul),
                ("/", BinaryOp::Div),
                ("%", BinaryOp::Rem),
            ],
            Self::unary,
        )
    }

    fn unary(&mut self) -> Parsed<Expr> {
        for (text, op) in [("!", UnaryOp::Not), ("-", UnaryOp::Neg)] {
            if self.eat(text) {
                let inner = self.nested(Self::unary)?;
                self.reached(self.depth + 1)?;
                return Ok(Expr::Unary(op, Box::new(inner)));
            }
        }
        self.postfix()
    }

    /// A call's arguments, after its `(`; `self.depth` is the deepest one's.
    fn args(&mut self) -> Parsed<Vec<Expr>> {
        let mut args = Vec::new();
        let mut depth = 0;
        if !self.eat(")") {
            loop {
                args.push(self.nested(Self::or)?);
                depth = depth.max(self.depth);
                if self.eat(")") {
                    break;
                }
                self.expect(",")?;
            }
        }
        self.depth = depth;
        Ok(args)
    }

    fn postfix(&mut self) -> Parsed<Expr> {
        let mut expr = self.primary()?;
        loop {
            let depth = self.depth;
            if self.eat(".") {
                let name = match self.tokens.get(self.pos).cloned() {
                    Some(Token::Ident(name)) => {
                        self.pos += 1;
                        name
                    }
                    other => {
                        return Err(ParseError::Invalid(match other {
                            Some(token) => format!("expected a name after \".\" but found {token}"),
                            None => "expected a name after \".\"".to_string(),
                        }));
                    }
                };
                if self.eat("(") {
                    let args = self.args()?;
                    self.reached(1 + depth.max(self.depth))?;
                    expr = Expr::Call {
                        target: Some(Box::new(expr)),
                        name,
                        args,
                    };
                } else {
                    self.reached(depth + 1)?;
                    expr = Expr::Member(Box::new(expr), name);
                }
            } else if self.eat("[") {
                let index = self.nested(Self::or)?;
                self.expect("]")?;
                self.reached(1 + depth.max(self.depth))?;
                expr = Expr::Index(Box::new(expr), Box::new(index));
            } else if self.eat("(") {
                let Expr::Ident(name) = expr else {
                    return Err(ParseError::Invalid(
                        "only a function name can be called".to_string(),
                    ));
                };
                let args = self.args()?;
                self.reached(1 + depth.max(self.depth))?;
                expr = Expr::Call {
                    target: None,
                    name,
                    args,
                };
            } else {
                self.depth = depth;
                return Ok(expr);
            }
        }
    }

    fn primary(&mut self) -> Parsed<Expr> {
        let token = self
            .tokens
            .get(self.pos)
            .cloned()
            .ok_or_else(|| "the expression ends too soon".to_string())?;
        self.pos += 1;
        self.depth = 1;
        match token {
            Token::Number(n) => Ok(Expr::Number(n)),
            Token::Str(s) => Ok(Expr::Str(s)),
            Token::Ident(name) => Ok(match name.as_str() {
                "true" => Expr::Bool(true),
                "false" => Expr::Bool(false),
                "null" => Expr::Null,
                _ => Expr::Ident(name),
            }),
            Token::Op("(") => {
                let inner = self.nested(Self::or)?;
                self.expect(")")?;
                Ok(inner)
            }
            Token::Op("[") => {
                let mut items = Vec::new();
                while !self.eat("]") {
                    items.push(self.nested(Self::or)?);
                    if !self.eat(",") {
                        self.expect("]")?;
                        break;
                    }
                }
                Ok(Expr::List(items))
            }
            Token::Op(op) => Err(ParseError::Invalid(format!("unexpected {op:?}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ident(name: &str) -> Box<Expr> {
        Box::new(Expr::Ident(name.into()))
    }

    #[test]
    fn precedence_and_postfix() {
        let expr = parse("status != \"done\" && file.hasTag('a', \"b\") || !x").unwrap();
        let Expr::Binary(BinaryOp::Or, left, right) = expr else {
            panic!("{expr:?}")
        };
        assert_eq!(*right, Expr::Unary(UnaryOp::Not, ident("x")));
        let Expr::Binary(BinaryOp::And, eq, call) = *left else {
            panic!()
        };
        assert_eq!(
            *eq,
            Expr::Binary(
                BinaryOp::Ne,
                ident("status"),
                Box::new(Expr::Str("done".into()))
            )
        );
        assert_eq!(
            *call,
            Expr::Call {
                target: Some(ident("file")),
                name: "hasTag".into(),
                args: vec![Expr::Str("a".into()), Expr::Str("b".into())],
            }
        );
    }

    #[test]
    fn arithmetic_binds_tighter_than_comparison() {
        assert_eq!(
            parse("1 + 2 * 3 > 6").unwrap(),
            Expr::Binary(
                BinaryOp::Gt,
                Box::new(Expr::Binary(
                    BinaryOp::Add,
                    Box::new(Expr::Number(1.0)),
                    Box::new(Expr::Binary(
                        BinaryOp::Mul,
                        Box::new(Expr::Number(2.0)),
                        Box::new(Expr::Number(3.0))
                    ))
                )),
                Box::new(Expr::Number(6.0))
            )
        );
        assert_eq!(
            parse("price.toFixed(2)").unwrap(),
            Expr::Call {
                target: Some(ident("price")),
                name: "toFixed".into(),
                args: vec![Expr::Number(2.0)],
            }
        );
        assert!(matches!(
            parse("note[\"my key\"]").unwrap(),
            Expr::Index(..)
        ));
    }

    #[test]
    fn list_literals() {
        assert_eq!(
            parse("[1, \"a\", []]").unwrap(),
            Expr::List(vec![
                Expr::Number(1.0),
                Expr::Str("a".into()),
                Expr::List(Vec::new())
            ])
        );
        assert!(matches!(
            parse("[1,2,3].contains(2)").unwrap(),
            Expr::Call {
                target: Some(_),
                ..
            }
        ));
        assert!(parse("[1, 2").is_err());
        let source = "[x.matches(1)]";
        assert!(check(&parse(source).unwrap(), source).is_err());
    }

    #[test]
    fn property_ids_are_names() {
        assert_eq!(
            property_id("note.due-date"),
            Expr::Member(ident("note"), "due-date".into())
        );
        assert_eq!(
            property_id("note.date created"),
            Expr::Member(ident("note"), "date created".into())
        );
        assert_eq!(
            property_id("formula.a-b"),
            Expr::Member(ident("formula"), "a-b".into())
        );
        assert_eq!(
            property_id("file.name"),
            Expr::Member(ident("file"), "name".into())
        );
        assert_eq!(
            property_id("status"),
            Expr::Member(ident("note"), "status".into())
        );
    }

    #[test]
    fn errors_say_where() {
        assert!(parse("a +").unwrap_err().contains("ends too soon"));
        assert!(parse("'open").unwrap_err().contains("unclosed"));
        assert!(parse("a b").unwrap_err().contains("unexpected b"));
    }

    #[test]
    fn check_names_unsupported_calls() {
        let source = "file.name.matches(x)";
        let error = check(&parse(source).unwrap(), source).unwrap_err();
        assert!(
            error.contains("matches()") && error.contains("doesn't evaluate"),
            "{error}"
        );
        let source = "frobnicate(1)";
        let error = check(&parse(source).unwrap(), source).unwrap_err();
        assert!(error.contains("not a Bases function"), "{error}");
        let source = "list(tags).filter(value.contains(\"a\")).length > 0";
        check(&parse(source).unwrap(), source).unwrap();
    }

    #[test]
    fn deeply_nested_list_literals_fail_cleanly() {
        let deep = format!("{}1{}", "[".repeat(500), "]".repeat(500));
        assert!(parse(&deep).is_err());
    }
}
