//! Bounds on the functions that build output out of proportion to a query.
//!
//! `SERIES(n)` makes `n` rows from nothing, and `REPEAT`, `LPAD` and `RPAD`
//! make text of any length, in one row the row cap says nothing about.
//! GlueSQL has no hook to limit them, so each call is rewritten before it is
//! translated: its arguments are checked first, inside the query, and a call
//! past the limit fails with a refusal that names it. The check runs where
//! the function does, so computed arguments are held to it as literals are.

use std::ops::ControlFlow;

use sqlparser::ast::{
    BinaryOperator, CastKind, DataType, Expr, Function, FunctionArg, FunctionArgExpr,
    FunctionArgumentList, FunctionArguments, Ident, ObjectName, Statement, TableFactor, Value,
    VisitMut, VisitorMut,
};

/// The longest text one `REPEAT`, `LPAD` or `RPAD` call may build, in
/// characters.
pub const MAX_GENERATED_TEXT: i64 = 10_000;

/// The most rows one `SERIES` may make: the result cap, so a series is never
/// longer than a result can be.
pub const MAX_SERIES_ROWS: i64 = crate::MAX_RESULT_ROWS as i64;

/// How deep those text functions may sit inside one another's arguments.
/// A guard repeats its call's arguments, so its size grows with the nesting.
const MAX_NESTING: usize = 2;

/// Starts the text of every refusal a guard raises, so the error it causes
/// can be told from any other and reported as the limit it is.
const REFUSAL: &str = "turbovault limit: ";

/// Rewrite every `REPEAT`, `LPAD`, `RPAD` and `SERIES` in `statements` to
/// check its arguments first. Refuses text functions nested too deep to
/// guard.
pub(crate) fn bound(statements: &mut [Statement]) -> Result<(), String> {
    let mut guard = Guard { nesting: 0 };
    for statement in statements {
        if let ControlFlow::Break(refusal) = statement.visit(&mut guard) {
            return Err(refusal);
        }
    }
    Ok(())
}

/// The refusal in a GlueSQL error a guard raised, if that is what it is.
pub(crate) fn refusal_in(error: &gluesql::core::error::Error) -> Option<&str> {
    match error {
        gluesql::core::error::Error::Evaluate(
            gluesql::core::executor::EvaluateError::TextCastFailed { literal, .. },
        ) => literal.strip_prefix(REFUSAL),
        _ => None,
    }
}

struct Guard {
    nesting: usize,
}

impl VisitorMut for Guard {
    type Break = String;

    fn pre_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<String> {
        if let Some(name) = text_function(expr) {
            self.nesting += 1;
            if self.nesting > MAX_NESTING {
                return ControlFlow::Break(format!(
                    "SQL error: {name} sits more than {MAX_NESTING} deep inside REPEAT, LPAD \
                     or RPAD calls, the limit for query_frontmatter_sql"
                ));
            }
        }
        ControlFlow::Continue(())
    }

    fn post_visit_expr(&mut self, expr: &mut Expr) -> ControlFlow<String> {
        let Some(name) = text_function(expr) else {
            return ControlFlow::Continue(());
        };
        self.nesting -= 1;
        let Expr::Function(function) = expr else {
            return ControlFlow::Continue(());
        };
        let Some(args) = plain_args(function) else {
            return ControlFlow::Break(format!(
                "SQL error: {name} takes its arguments in order, without names"
            ));
        };
        let too_long = || {
            refusal(&format!(
                "{name} builds at most {MAX_GENERATED_TEXT} characters"
            ))
        };
        let checks = match (name, args.as_slice()) {
            ("REPEAT", [text, count]) => vec![
                (
                    binary(count.clone(), BinaryOperator::Lt, number(0)),
                    refusal("REPEAT takes a count of 0 or more"),
                ),
                (
                    binary(
                        count.clone(),
                        BinaryOperator::Gt,
                        number(MAX_GENERATED_TEXT),
                    ),
                    too_long(),
                ),
                (
                    binary(
                        binary(
                            length(text.clone()),
                            BinaryOperator::Multiply,
                            count.clone(),
                        ),
                        BinaryOperator::Gt,
                        number(MAX_GENERATED_TEXT),
                    ),
                    too_long(),
                ),
            ],
            ("LPAD" | "RPAD", [_, size, rest @ ..]) => {
                let mut checks = vec![(
                    binary(size.clone(), BinaryOperator::Gt, number(MAX_GENERATED_TEXT)),
                    too_long(),
                )];
                if let [fill] = rest {
                    checks.push((
                        binary(length(fill.clone()), BinaryOperator::Eq, number(0)),
                        refusal(&format!("{name} needs a fill of at least one character")),
                    ));
                }
                checks
            }
            // Any other count of arguments is refused by GlueSQL itself.
            _ => return ControlFlow::Continue(()),
        };
        let call = std::mem::replace(expr, Expr::Value(Value::Null));
        *expr = case(checks, call);
        ControlFlow::Continue(())
    }

    fn post_visit_table_factor(&mut self, factor: &mut TableFactor) -> ControlFlow<String> {
        if let TableFactor::Table {
            name,
            args: Some(args),
            ..
        } = factor
            && is_named(name, "SERIES")
            && let [FunctionArg::Unnamed(FunctionArgExpr::Expr(size))] = args.args.as_mut_slice()
        {
            let checks = vec![(
                binary(size.clone(), BinaryOperator::Gt, number(MAX_SERIES_ROWS)),
                refusal(&format!("SERIES makes at most {MAX_SERIES_ROWS} rows")),
            )];
            let original = std::mem::replace(size, Expr::Value(Value::Null));
            *size = case(checks, original);
        }
        ControlFlow::Continue(())
    }
}

/// `REPEAT`, `LPAD` or `RPAD`, when `expr` is a plain call to one.
fn text_function(expr: &Expr) -> Option<&'static str> {
    let Expr::Function(function) = expr else {
        return None;
    };
    if function.over.is_some() {
        return None;
    }
    ["REPEAT", "LPAD", "RPAD"]
        .into_iter()
        .find(|name| is_named(&function.name, name))
}

fn is_named(name: &ObjectName, expected: &str) -> bool {
    matches!(name.0.as_slice(), [ident] if ident.value.eq_ignore_ascii_case(expected))
}

/// The call's arguments, when each is a plain expression given in order.
fn plain_args(function: &Function) -> Option<Vec<Expr>> {
    let FunctionArguments::List(list) = &function.args else {
        return None;
    };
    list.args
        .iter()
        .map(|arg| match arg {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(expr)) => Some(expr.clone()),
            _ => None,
        })
        .collect()
}

/// `CASE WHEN check THEN refusal ... ELSE otherwise END`. The checks run in
/// order and stop at the first that holds, so a later one can rely on the
/// earlier ones having passed.
fn case(checks: Vec<(Expr, Expr)>, otherwise: Expr) -> Expr {
    let (conditions, results) = checks.into_iter().unzip();
    Expr::Case {
        operand: None,
        conditions,
        results,
        else_result: Some(Box::new(otherwise)),
    }
}

/// An expression that fails when evaluated, carrying `message`.
fn refusal(message: &str) -> Expr {
    Expr::Cast {
        kind: CastKind::Cast,
        expr: Box::new(Expr::Value(Value::SingleQuotedString(format!(
            "{REFUSAL}{message} in query_frontmatter_sql"
        )))),
        data_type: DataType::Integer(None),
        format: None,
    }
}

fn binary(left: Expr, op: BinaryOperator, right: Expr) -> Expr {
    Expr::BinaryOp {
        left: Box::new(left),
        op,
        right: Box::new(right),
    }
}

fn number(n: i64) -> Expr {
    Expr::Value(Value::Number(
        n.to_string().parse().unwrap_or_default(),
        false,
    ))
}

fn length(text: Expr) -> Expr {
    Expr::Function(Function {
        name: ObjectName(vec![Ident::new("LENGTH")]),
        parameters: FunctionArguments::None,
        args: FunctionArguments::List(FunctionArgumentList {
            duplicate_treatment: None,
            args: vec![FunctionArg::Unnamed(FunctionArgExpr::Expr(text))],
            clauses: Vec::new(),
        }),
        filter: None,
        null_treatment: None,
        over: None,
        within_group: Vec::new(),
    })
}
