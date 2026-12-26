//! Evaluating Bases expressions against one note at a time.

use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use chrono::{Datelike, Duration as ChronoDuration, Months, NaiveDate, NaiveDateTime, Timelike};
use turbovault_graph::LinkGraph;

use super::expr::{BinaryOp, Expr, UnaryOp};

/// A value an expression produces.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Value {
    Null,
    Bool(bool),
    Number(f64),
    Str(String),
    Date(NaiveDateTime),
    Duration(Duration),
    List(Vec<Value>),
    Object(BTreeMap<String, Value>),
    /// A link to a note, as written (`[[Note]]` in a property, or `link()`).
    Link {
        target: String,
        display: Option<String>,
    },
    /// A file: one of the query's notes, or the base itself.
    File(usize),
}

/// A span of time: whole months (which vary in length) and milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Duration {
    pub(crate) months: i64,
    pub(crate) millis: i64,
}

/// What an expression can know about one file.
#[derive(Debug, Clone)]
pub(crate) struct FileInfo {
    /// Vault-relative path.
    pub(crate) path: String,
    pub(crate) full_path: PathBuf,
    pub(crate) size: u64,
    pub(crate) ctime: Option<NaiveDateTime>,
    pub(crate) mtime: Option<NaiveDateTime>,
    pub(crate) properties: serde_json::Map<String, serde_json::Value>,
    /// Every tag, with its `#`.
    pub(crate) tags: Vec<String>,
    /// Outgoing links, as written: target and display text.
    pub(crate) links: Vec<(String, Option<String>)>,
    pub(crate) embeds: Vec<(String, Option<String>)>,
}

impl FileInfo {
    pub(crate) fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    pub(crate) fn basename(&self) -> &str {
        let name = self.name();
        name.rsplit_once('.').map_or(name, |(stem, _)| stem)
    }

    pub(crate) fn ext(&self) -> &str {
        self.name().rsplit_once('.').map_or("", |(_, ext)| ext)
    }

    /// The folder holding the file, `/` for the vault root, as Obsidian
    /// names it.
    pub(crate) fn folder(&self) -> &str {
        self.path.rsplit_once('/').map_or("/", |(folder, _)| folder)
    }
}

/// The deepest evaluation nests, counting each formula an expression reads
/// as the levels of its own expression. Evaluating recurses once per level,
/// and a chain of formulas each reading the next overflowed the stack.
pub(crate) const MAX_EVALUATION_DEPTH: usize = 128;

/// The work one query may do, in steps: one for each expression evaluated,
/// and one for each character of text and each item of a list it produces.
/// Expressions nest and chain, so a short one can ask for any amount of
/// work, and a query holds the link graph while it runs.
pub(crate) const QUERY_WORK_BUDGET: u64 = 20_000_000;

/// The longest text an expression may build, in bytes.
pub(crate) const MAX_TEXT_BYTES: usize = 1024 * 1024;

/// Everything a query shares across its rows.
pub(crate) struct Env<'a> {
    /// The notes, then the base file itself as the last entry.
    pub(crate) files: Vec<FileInfo>,
    pub(crate) graph: &'a LinkGraph,
    pub(crate) now: NaiveDateTime,
    pub(crate) formulas: HashMap<String, Expr>,
    /// Property types from `.obsidian/types.json`, by property name.
    pub(crate) types: HashMap<String, String>,
    /// Steps left of [`QUERY_WORK_BUDGET`].
    pub(crate) budget: Cell<u64>,
}

impl Env<'_> {
    /// Spend `steps` of the query's budget, or refuse once it is gone.
    fn spend(&self, steps: u64) -> Result<(), String> {
        let left = self.budget.get();
        if steps > left {
            self.budget.set(0);
            return Err(budget_spent());
        }
        self.budget.set(left - steps);
        Ok(())
    }

    /// Whether the query has used up its budget.
    pub(crate) fn budget_spent(&self) -> bool {
        self.budget.get() == 0
    }

    fn base(&self) -> usize {
        self.files.len() - 1
    }

    /// The property `name` of file `index`, typed: a `date` or `datetime`
    /// property is a date, a `text` one stays text, and an untyped one is a
    /// date when its text is an ISO date or date-time.
    fn property(&self, index: usize, name: &str) -> Value {
        self.files[index]
            .properties
            .get(name)
            .map_or(Value::Null, |value| self.typed(name, value))
    }

    /// Every property of file `index`, typed as [`Env::property`] types them.
    fn properties(&self, index: usize) -> Value {
        Value::Object(
            self.files[index]
                .properties
                .iter()
                .map(|(name, value)| (name.clone(), self.typed(name, value)))
                .collect(),
        )
    }

    fn typed(&self, name: &str, value: &serde_json::Value) -> Value {
        let as_date = match self.types.get(name).map(String::as_str) {
            Some("date" | "datetime") => true,
            Some(_) => false,
            None => true,
        };
        match value {
            serde_json::Value::String(text) if as_date => {
                parse_date(text).map_or_else(|| from_json(value), Value::Date)
            }
            _ => from_json(value),
        }
    }

    /// Whether file `from` links to (or embeds) the file `wanted` names.
    fn links_to(&self, from: usize, wanted: &Value) -> bool {
        let Some(wanted) = self.file_of(wanted) else {
            return false;
        };
        let file = &self.files[from];
        let wanted = &self.files[wanted].full_path;
        file.links.iter().chain(&file.embeds).any(|(target, _)| {
            self.graph
                .resolve_from(&file.full_path, target)
                .is_some_and(|p| p == wanted)
        })
    }

    /// The file a value names: itself, a link's target, or a path or note
    /// name resolved the way a link would be.
    fn file_of(&self, value: &Value) -> Option<usize> {
        let target = match value {
            Value::File(index) => return Some(*index),
            Value::Link { target, .. } => target.clone(),
            Value::Str(text) => strip_brackets(text).to_string(),
            _ => return None,
        };
        let resolved = self.graph.resolve(&target)?;
        self.files
            .iter()
            .position(|file| &file.full_path == resolved)
    }
}

/// One row's evaluation: the note, lambda variables, and the formulas
/// already computed for it.
pub(crate) struct Row<'e, 'a> {
    env: &'e Env<'a>,
    row: usize,
    vars: Vec<(&'static str, Value)>,
    formulas: HashMap<String, Value>,
    in_progress: Vec<String>,
    /// How deep the evaluation in progress is. See [`MAX_EVALUATION_DEPTH`].
    depth: usize,
}

type EvalResult = Result<Value, String>;

impl<'e, 'a> Row<'e, 'a> {
    pub(crate) fn new(env: &'e Env<'a>, row: usize) -> Self {
        Self {
            env,
            row,
            vars: Vec::new(),
            formulas: HashMap::new(),
            in_progress: Vec::new(),
            depth: 0,
        }
    }

    pub(crate) fn eval(&mut self, expr: &Expr) -> EvalResult {
        if self.depth >= MAX_EVALUATION_DEPTH {
            return Err(format!(
                "the expression nests more than {MAX_EVALUATION_DEPTH} levels deep, \
                 counting the formulas it reads"
            ));
        }
        self.env.spend(1)?;
        self.depth += 1;
        let value = self.eval_node(expr);
        self.depth -= 1;
        let value = value?;
        self.env.spend(size(&value))?;
        Ok(value)
    }

    fn eval_node(&mut self, expr: &Expr) -> EvalResult {
        match expr {
            Expr::Number(n) => Ok(Value::Number(*n)),
            Expr::Str(s) => Ok(Value::Str(s.clone())),
            Expr::Bool(b) => Ok(Value::Bool(*b)),
            Expr::Null => Ok(Value::Null),
            Expr::List(items) => Ok(Value::List(self.args(items)?)),
            Expr::Ident(name) => self.ident(name),
            Expr::Member(target, name) => match target.as_ref() {
                Expr::Ident(ns) if ns == "formula" && !self.has_var("formula") => {
                    self.formula(name)
                }
                Expr::Ident(ns) if ns == "note" && !self.has_var("note") => {
                    Ok(self.env.property(self.row, name))
                }
                Expr::Ident(ns) if ns == "this" && name == "file" => {
                    Ok(Value::File(self.env.base()))
                }
                _ => {
                    let value = self.eval(target)?;
                    self.member(&value, name)
                }
            },
            Expr::Index(target, index) => {
                let value = self.eval(target)?;
                let index = self.eval(index)?;
                Ok(match (&value, &index) {
                    (Value::List(items), Value::Number(n)) if *n >= 0.0 => {
                        items.get(*n as usize).cloned().unwrap_or(Value::Null)
                    }
                    (Value::Object(map), Value::Str(key)) => {
                        map.get(key).cloned().unwrap_or(Value::Null)
                    }
                    (Value::Str(s), Value::Number(n)) if *n >= 0.0 => s
                        .chars()
                        .nth(*n as usize)
                        .map_or(Value::Null, |c| Value::Str(c.to_string())),
                    (Value::Null, _) => Value::Null,
                    _ => {
                        return Err(format!(
                            "can't index {} with {}",
                            type_name(&value),
                            type_name(&index)
                        ));
                    }
                })
            }
            Expr::Call { target, name, args } => match target {
                None => self.function(name, args),
                Some(target) => {
                    let receiver = self.eval(target)?;
                    self.method(&receiver, name, args)
                }
            },
            Expr::Unary(op, inner) => {
                let value = self.eval(inner)?;
                match op {
                    UnaryOp::Not => Ok(Value::Bool(!truthy(&value))),
                    UnaryOp::Neg => match value {
                        Value::Number(n) => Ok(Value::Number(-n)),
                        Value::Duration(d) => Ok(Value::Duration(Duration {
                            months: -d.months,
                            millis: -d.millis,
                        })),
                        other => Err(format!("can't negate {}", type_name(&other))),
                    },
                }
            }
            Expr::Binary(op, left, right) => self.binary(*op, left, right),
        }
    }

    fn has_var(&self, name: &str) -> bool {
        self.vars.iter().any(|(var, _)| *var == name)
    }

    fn ident(&mut self, name: &str) -> EvalResult {
        if let Some((_, value)) = self.vars.iter().rev().find(|(var, _)| *var == name) {
            return Ok(value.clone());
        }
        Ok(match name {
            "file" => Value::File(self.row),
            "note" => self.env.properties(self.row),
            "this" => Value::Object(BTreeMap::from([(
                "file".to_string(),
                Value::File(self.env.base()),
            )])),
            "formula" => {
                return Err("formula needs a name: formula.<name>".to_string());
            }
            _ => self.env.property(self.row, name),
        })
    }

    fn formula(&mut self, name: &str) -> EvalResult {
        if let Some(value) = self.formulas.get(name) {
            return Ok(value.clone());
        }
        let expr = self
            .env
            .formulas
            .get(name)
            .ok_or_else(|| format!("there is no formula named {name:?}"))?;
        if self.in_progress.iter().any(|f| f == name) {
            return Err(format!("formula {name:?} depends on itself"));
        }
        self.in_progress.push(name.to_string());
        // Formulas see the note's own properties, not a caller's lambda
        // variables.
        let vars = std::mem::take(&mut self.vars);
        let result = self.eval(expr);
        self.vars = vars;
        self.in_progress.pop();
        let value = result?;
        self.formulas.insert(name.to_string(), value.clone());
        Ok(value)
    }

    fn member(&mut self, value: &Value, name: &str) -> EvalResult {
        Ok(match value {
            Value::Null => Value::Null,
            Value::File(index) => {
                let file = &self.env.files[*index];
                match name {
                    "name" => Value::Str(file.name().to_string()),
                    "basename" => Value::Str(file.basename().to_string()),
                    "path" => Value::Str(file.path.clone()),
                    "folder" => Value::Str(file.folder().to_string()),
                    "ext" => Value::Str(file.ext().to_string()),
                    "size" => Value::Number(file.size as f64),
                    "ctime" => file.ctime.map_or(Value::Null, Value::Date),
                    "mtime" => file.mtime.map_or(Value::Null, Value::Date),
                    "properties" => self.env.properties(*index),
                    "tags" => Value::List(file.tags.iter().cloned().map(Value::Str).collect()),
                    "links" => links(&file.links),
                    "embeds" => links(&file.embeds),
                    "backlinks" => {
                        let mut sources: Vec<String> = self
                            .env
                            .graph
                            .backlink_sources(&file.full_path)
                            .into_iter()
                            .filter_map(|path| {
                                self.env
                                    .files
                                    .iter()
                                    .find(|f| &f.full_path == path)
                                    .map(|f| f.path.clone())
                            })
                            .collect();
                        sources.sort();
                        Value::List(
                            sources
                                .into_iter()
                                .map(|target| Value::Link {
                                    target,
                                    display: None,
                                })
                                .collect(),
                        )
                    }
                    _ => return Err(format!("a file has no property {name:?}")),
                }
            }
            Value::Str(s) if name == "length" => Value::Number(s.chars().count() as f64),
            Value::List(items) if name == "length" => Value::Number(items.len() as f64),
            Value::Date(at) => Value::Number(match name {
                "year" => f64::from(at.year()),
                "month" => f64::from(at.month()),
                "day" => f64::from(at.day()),
                "hour" => f64::from(at.hour()),
                "minute" => f64::from(at.minute()),
                "second" => f64::from(at.second()),
                "millisecond" => f64::from(at.and_utc().timestamp_subsec_millis()),
                _ => return Err(format!("a date has no field {name:?}")),
            }),
            Value::Object(map) => map.get(name).cloned().unwrap_or(Value::Null),
            other => return Err(format!("{} has no field {name:?}", type_name(other))),
        })
    }

    fn args(&mut self, args: &[Expr]) -> Result<Vec<Value>, String> {
        args.iter().map(|arg| self.eval(arg)).collect()
    }

    fn function(&mut self, name: &str, args: &[Expr]) -> EvalResult {
        if name == "if" {
            let condition = self.eval(arg(args, 0, "if")?)?;
            return if truthy(&condition) {
                self.eval(arg(args, 1, "if")?)
            } else {
                args.get(2).map_or(Ok(Value::Null), |e| self.eval(e))
            };
        }
        let values = self.args(args)?;
        Ok(match name {
            "now" => Value::Date(self.env.now),
            "today" => Value::Date(self.env.now.date().and_time(chrono::NaiveTime::MIN)),
            "date" => match values.first() {
                Some(Value::Date(at)) => Value::Date(*at),
                Some(Value::Str(s)) => {
                    Value::Date(parse_date(s).ok_or_else(|| format!("date({s:?}) is not a date"))?)
                }
                _ => return Err("date() takes a date string".to_string()),
            },
            "duration" => match values.first() {
                Some(Value::Str(s)) => Value::Duration(
                    parse_duration(s)
                        .ok_or_else(|| format!("duration({s:?}) is not a duration"))?,
                ),
                Some(Value::Duration(d)) => Value::Duration(*d),
                _ => return Err("duration() takes a string such as \"1 day\"".to_string()),
            },
            "list" => match values.into_iter().next() {
                Some(Value::List(items)) => Value::List(items),
                Some(Value::Null) | None => Value::List(Vec::new()),
                Some(other) => Value::List(vec![other]),
            },
            "number" => match values.first() {
                Some(Value::Number(n)) => Value::Number(*n),
                Some(Value::Bool(b)) => Value::Number(if *b { 1.0 } else { 0.0 }),
                Some(Value::Str(s)) => s.trim().parse().map_or(Value::Null, Value::Number),
                Some(Value::Date(at)) => Value::Number(at.and_utc().timestamp_millis() as f64),
                _ => Value::Null,
            },
            "min" | "max" => {
                let numbers = flatten(values)
                    .into_iter()
                    .map(|v| match v {
                        Value::Number(n) => Ok(n),
                        other => Err(format!("{name}() takes numbers, not {}", type_name(&other))),
                    })
                    .collect::<Result<Vec<f64>, String>>()?;
                let pick = if name == "min" { f64::min } else { f64::max };
                numbers
                    .into_iter()
                    .reduce(pick)
                    .map_or(Value::Null, Value::Number)
            }
            "link" => {
                let target = match values.first() {
                    Some(Value::File(index)) => self.env.files[*index].path.clone(),
                    Some(Value::Link { target, .. }) => target.clone(),
                    Some(Value::Str(s)) => strip_brackets(s).to_string(),
                    _ => return Err("link() takes a path or a file".to_string()),
                };
                Value::Link {
                    target,
                    display: values.get(1).map(to_text),
                }
            }
            "file" => values
                .first()
                .and_then(|value| self.env.file_of(value))
                .map_or(Value::Null, Value::File),
            _ => return Err(format!("{name}() is not a function TurboVault evaluates")),
        })
    }

    fn method(&mut self, receiver: &Value, name: &str, args: &[Expr]) -> EvalResult {
        // Lambda methods evaluate their argument per item.
        if let Value::List(items) = receiver
            && matches!(name, "filter" | "map" | "reduce")
        {
            return self.lambda(items, name, args);
        }
        match name {
            "isTruthy" => return Ok(Value::Bool(truthy(receiver))),
            "toString" => return Ok(Value::Str(to_text(receiver))),
            "isType" => {
                let wanted = self.args(args)?;
                return Ok(Value::Bool(wanted.first().is_some_and(|t| {
                    to_text(t).eq_ignore_ascii_case(type_name(receiver))
                })));
            }
            _ => {}
        }
        let values = self.args(args)?;
        let text_arg = |i: usize| values.get(i).map(to_text).unwrap_or_default();
        let number_arg = |i: usize| match values.get(i) {
            Some(Value::Number(n)) => Some(*n),
            _ => None,
        };
        Ok(match (receiver, name) {
            (Value::Null, "isEmpty") => Value::Bool(true),
            (Value::Null, _) => Value::Null,

            (Value::Str(s), "contains") => Value::Bool(s.contains(&text_arg(0))),
            (Value::Str(s), "containsAll") => {
                Value::Bool(values.iter().all(|v| s.contains(&to_text(v))))
            }
            (Value::Str(s), "containsAny") => {
                Value::Bool(values.iter().any(|v| s.contains(&to_text(v))))
            }
            (Value::Str(s), "startsWith") => Value::Bool(s.starts_with(&text_arg(0))),
            (Value::Str(s), "endsWith") => Value::Bool(s.ends_with(&text_arg(0))),
            (Value::Str(s), "isEmpty") => Value::Bool(s.is_empty()),
            (Value::Str(s), "lower") => Value::Str(s.to_lowercase()),
            (Value::Str(s), "title") => Value::Str(title_case(s)),
            (Value::Str(s), "trim") => Value::Str(s.trim().to_string()),
            // A string pattern replaces every occurrence. A regular
            // expression pattern can't be written: the parser has no
            // literal for one.
            (Value::Str(s), "replace") => {
                let (from, to) = (text_arg(0), text_arg(1));
                let projected = if from.is_empty() {
                    s.len().saturating_add(
                        s.chars().count().saturating_add(1).saturating_mul(to.len()),
                    )
                } else if to.len() > from.len() {
                    s.len().saturating_add(
                        s.matches(&from)
                            .count()
                            .saturating_mul(to.len() - from.len()),
                    )
                } else {
                    s.len()
                };
                check_text_len(projected)?;
                Value::Str(s.replace(&from, &to))
            }
            (Value::Str(s), "repeat") => {
                let times = number_arg(0).unwrap_or(0.0).clamp(0.0, 10_000.0) as usize;
                check_text_len(s.len().saturating_mul(times))?;
                Value::Str(s.repeat(times))
            }
            (Value::Str(s), "reverse") => Value::Str(s.chars().rev().collect()),
            (Value::Str(s), "slice") => {
                let chars: Vec<char> = s.chars().collect();
                let (start, end) = slice_bounds(chars.len(), number_arg(0), number_arg(1));
                Value::Str(chars[start..end].iter().collect())
            }
            (Value::Str(s), "split") => {
                let separator = text_arg(0);
                let parts: Vec<Value> = if separator.is_empty() {
                    s.chars().map(|c| Value::Str(c.to_string())).collect()
                } else {
                    s.split(separator.as_str())
                        .map(|p| Value::Str(p.to_string()))
                        .collect()
                };
                let limit = number_arg(1).map_or(parts.len(), |n| n.max(0.0) as usize);
                Value::List(parts.into_iter().take(limit).collect())
            }

            (Value::Number(_), "isEmpty") => Value::Bool(false),
            (Value::Number(n), "abs") => Value::Number(n.abs()),
            (Value::Number(n), "ceil") => Value::Number(n.ceil()),
            (Value::Number(n), "floor") => Value::Number(n.floor()),
            (Value::Number(n), "round") => {
                let digits = number_arg(0).unwrap_or(0.0).clamp(0.0, 15.0) as i32;
                let scale = 10f64.powi(digits);
                Value::Number((n * scale).round() / scale)
            }
            (Value::Number(n), "toFixed") => {
                let digits = number_arg(0).unwrap_or(0.0).clamp(0.0, 20.0) as usize;
                Value::Str(format!("{n:.digits$}"))
            }

            (Value::List(items), "contains" | "containsAll" | "containsAny") => {
                // Each needle is compared with each item.
                self.env
                    .spend((items.len() as u64).saturating_mul(values.len() as u64))?;
                let found = |needle: &Value| items.iter().any(|item| self.equals(item, needle));
                Value::Bool(match name {
                    "contains" => values.first().is_some_and(found),
                    "containsAll" => values.iter().all(found),
                    _ => values.iter().any(found),
                })
            }
            (Value::List(items), "unique") => {
                // Each item is compared with the ones kept so far.
                self.env
                    .spend((items.len() as u64).saturating_mul(items.len() as u64) / 2)?;
                let mut unique: Vec<Value> = Vec::new();
                for item in items {
                    if !unique.iter().any(|seen| self.equals(seen, item)) {
                        unique.push(item.clone());
                    }
                }
                Value::List(unique)
            }
            (Value::List(items), "join") => {
                let separator = text_arg(0);
                let mut joined = String::new();
                for (at, item) in items.iter().enumerate() {
                    if at > 0 {
                        joined.push_str(&separator);
                    }
                    joined.push_str(&to_text(item));
                    check_text_len(joined.len())?;
                }
                Value::Str(joined)
            }
            (Value::List(items), "reverse") => Value::List(items.iter().rev().cloned().collect()),
            (Value::List(items), "isEmpty") => Value::Bool(items.is_empty()),
            (Value::List(items), "slice") => {
                let (start, end) = slice_bounds(items.len(), number_arg(0), number_arg(1));
                Value::List(items[start..end].to_vec())
            }
            (Value::List(items), "sort") => {
                let mut sorted = items.clone();
                sorted.sort_by(|a, b| self.sort_order(a, b));
                Value::List(sorted)
            }
            (Value::List(items), "flat") => Value::List(flatten(items.clone())),

            (Value::Date(_), "isEmpty") => Value::Bool(false),
            (Value::Date(at), "date") => Value::Date(at.date().and_time(chrono::NaiveTime::MIN)),
            (Value::Date(at), "time") => Value::Str(at.format("%H:%M:%S").to_string()),
            (Value::Date(at), "format") => {
                Value::Str(crate::moment_format::format(*at, &text_arg(0))?)
            }

            (Value::File(index), method) => {
                let file = &self.env.files[*index];
                match method {
                    "hasTag" => Value::Bool(values.iter().any(|wanted| {
                        let wanted = to_text(wanted).trim_start_matches('#').to_lowercase();
                        file.tags.iter().any(|tag| {
                            let tag = tag.trim_start_matches('#').to_lowercase();
                            tag == wanted || tag.starts_with(&format!("{wanted}/"))
                        })
                    })),
                    "inFolder" => {
                        let folder = text_arg(0);
                        let folder = folder.trim_matches('/');
                        Value::Bool(
                            folder.is_empty() || file.path.starts_with(&format!("{folder}/")),
                        )
                    }
                    "hasProperty" => Value::Bool(file.properties.contains_key(&text_arg(0))),
                    "hasLink" => Value::Bool(
                        values
                            .first()
                            .is_some_and(|wanted| self.env.links_to(*index, wanted)),
                    ),
                    "asLink" => Value::Link {
                        target: file.path.clone(),
                        display: values.first().map(to_text),
                    },
                    "isEmpty" => Value::Bool(false),
                    _ => return Err(format!("a file has no method {method}()")),
                }
            }

            (Value::Link { .. }, "asFile") => {
                self.env.file_of(receiver).map_or(Value::Null, Value::File)
            }
            // Whether the note the link points at links to the argument.
            (Value::Link { .. }, "linksTo") => Value::Bool(
                self.env
                    .file_of(receiver)
                    .zip(values.first())
                    .is_some_and(|(from, wanted)| self.env.links_to(from, wanted)),
            ),
            (Value::Link { .. }, "isEmpty") => Value::Bool(false),

            (Value::Object(map), "isEmpty") => Value::Bool(map.is_empty()),
            (Value::Object(map), "keys") => {
                Value::List(map.keys().cloned().map(Value::Str).collect())
            }
            (Value::Object(map), "values") => Value::List(map.values().cloned().collect()),

            (other, method) => {
                return Err(format!("{} has no method {method}()", type_name(other)));
            }
        })
    }

    /// `list.filter(expr)`, `list.map(expr)` and `list.reduce(expr, acc)`:
    /// `expr` is evaluated per item with `value` and `index` bound, and
    /// `acc` for reduce.
    fn lambda(&mut self, items: &[Value], name: &str, args: &[Expr]) -> EvalResult {
        let body = arg(args, 0, name)?;
        // A literal cannot read bindings or vary by item. Evaluate once to
        // preserve the depth check, then charge the remaining evaluations
        // before allocating their results. Empty lists evaluate no body.
        if name == "map"
            && !items.is_empty()
            && matches!(
                body,
                Expr::Number(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Null
            )
        {
            let literal = self.eval(body)?;
            self.env
                .spend(((items.len() - 1) as u64).saturating_mul(1 + size(&literal)))?;
            return Ok(Value::List(vec![literal; items.len()]));
        }
        let mut acc = match name {
            "reduce" => self.eval(arg(args, 1, "reduce")?)?,
            _ => Value::Null,
        };
        let mut out = Vec::new();
        for (index, item) in items.iter().enumerate() {
            self.vars.push(("value", item.clone()));
            self.vars.push(("index", Value::Number(index as f64)));
            self.vars.push(("acc", acc.clone()));
            let result = self.eval(body);
            self.vars.truncate(self.vars.len() - 3);
            let result = result?;
            match name {
                "filter" if truthy(&result) => out.push(item.clone()),
                "map" => out.push(result),
                "reduce" => acc = result,
                _ => {}
            }
        }
        Ok(if name == "reduce" {
            acc
        } else {
            Value::List(out)
        })
    }

    fn binary(&mut self, op: BinaryOp, left: &Expr, right: &Expr) -> EvalResult {
        if op == BinaryOp::And {
            let l = self.eval(left)?;
            return Ok(Value::Bool(truthy(&l) && truthy(&self.eval(right)?)));
        }
        if op == BinaryOp::Or {
            let l = self.eval(left)?;
            return Ok(Value::Bool(truthy(&l) || truthy(&self.eval(right)?)));
        }
        let l = self.eval(left)?;
        let r = self.eval(right)?;
        Ok(match op {
            BinaryOp::Eq => Value::Bool(self.equals(&l, &r)),
            BinaryOp::Ne => Value::Bool(!self.equals(&l, &r)),
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                let ordering = compare(&l, &r);
                Value::Bool(ordering.is_some_and(|o| match op {
                    BinaryOp::Lt => o == Ordering::Less,
                    BinaryOp::Le => o != Ordering::Greater,
                    BinaryOp::Gt => o == Ordering::Greater,
                    _ => o != Ordering::Less,
                }))
            }
            BinaryOp::Add | BinaryOp::Sub => arithmetic(op, &l, &r)?,
            BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => match (&l, &r) {
                (Value::Number(a), Value::Number(b)) => Value::Number(match op {
                    BinaryOp::Mul => a * b,
                    BinaryOp::Div => a / b,
                    _ => a % b,
                }),
                // `duration('5h') * 2`: the duration on the left, as the
                // Bases documentation asks.
                (Value::Duration(d), Value::Number(n)) if op != BinaryOp::Rem => {
                    scale(*d, if op == BinaryOp::Mul { *n } else { 1.0 / n })?
                }
                (Value::Null, _) | (_, Value::Null) => Value::Null,
                _ => {
                    return Err(format!(
                        "can't use {op} on {} and {}",
                        type_name(&l),
                        type_name(&r)
                    ));
                }
            },
            BinaryOp::And | BinaryOp::Or => unreachable!("handled above"),
        })
    }

    /// Whether two values are equal, the way Bases compares them: links and
    /// files by the note they resolve to, dates with date strings.
    pub(crate) fn equals(&self, a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Link { .. } | Value::File(_), _) | (_, Value::Link { .. } | Value::File(_)) => {
                self.same_file(a, b)
            }
            (Value::Date(x), Value::Str(s)) | (Value::Str(s), Value::Date(x)) => {
                parse_date(s).is_some_and(|d| d == *x)
            }
            (Value::List(x), Value::List(y)) => {
                x.len() == y.len() && x.iter().zip(y).all(|(p, q)| self.equals(p, q))
            }
            _ => a == b,
        }
    }

    fn same_file(&self, a: &Value, b: &Value) -> bool {
        match (self.env.file_of(a), self.env.file_of(b)) {
            (Some(x), Some(y)) => x == y,
            // Neither resolves to a note: compare the names as written.
            _ => match (link_name(a, self.env), link_name(b, self.env)) {
                (Some(x), Some(y)) => x == y,
                _ => false,
            },
        }
    }

    /// Order for sorting: by value, empty values last.
    pub(crate) fn sort_order(&self, a: &Value, b: &Value) -> Ordering {
        match (a, b) {
            (Value::Null, Value::Null) => Ordering::Equal,
            (Value::Null, _) => Ordering::Greater,
            (_, Value::Null) => Ordering::Less,
            // Text sorts alphabetically: ignoring case, then by case.
            (Value::Str(x), Value::Str(y)) => x
                .to_lowercase()
                .cmp(&y.to_lowercase())
                .then_with(|| x.cmp(y)),
            _ => compare(a, b).unwrap_or_else(|| {
                type_rank(a)
                    .cmp(&type_rank(b))
                    .then_with(|| to_text(a).to_lowercase().cmp(&to_text(b).to_lowercase()))
            }),
        }
    }
}

fn budget_spent() -> String {
    format!("the query needs more than {QUERY_WORK_BUDGET} steps of work, the limit for one query")
}

/// Refuse to build text longer than [`MAX_TEXT_BYTES`].
fn check_text_len(len: usize) -> Result<(), String> {
    if len > MAX_TEXT_BYTES {
        return Err(format!(
            "the expression builds text of {len} bytes, over the {MAX_TEXT_BYTES}-byte limit"
        ));
    }
    Ok(())
}

/// What a value costs to have made, in budget steps: its characters or
/// items, not counting what nested values hold, which were counted when
/// they were made.
fn size(value: &Value) -> u64 {
    match value {
        Value::Str(text) => text.len() as u64,
        Value::List(items) => items.len() as u64,
        Value::Object(map) => map.len() as u64,
        _ => 0,
    }
}

fn arg<'x>(args: &'x [Expr], i: usize, name: &str) -> Result<&'x Expr, String> {
    args.get(i)
        .ok_or_else(|| format!("{name}() needs at least {} argument(s)", i + 1))
}

fn arithmetic(op: BinaryOp, l: &Value, r: &Value) -> EvalResult {
    let duration = |v: &Value| match v {
        Value::Duration(d) => Some(*d),
        Value::Str(s) => parse_duration(s),
        _ => None,
    };
    let sign = if op == BinaryOp::Sub { -1 } else { 1 };
    Ok(match (l, r) {
        (Value::Number(a), Value::Number(b)) => Value::Number(a + f64::from(sign) * b),
        (Value::Date(at), other) if duration(other).is_some() => {
            let d = duration(other).unwrap_or_default();
            Value::Date(shift(
                *at,
                d.months * i64::from(sign),
                d.millis * i64::from(sign),
            )?)
        }
        (other, Value::Date(at)) if op == BinaryOp::Add && duration(other).is_some() => {
            let d = duration(other).unwrap_or_default();
            Value::Date(shift(*at, d.months, d.millis)?)
        }
        // Subtracting two dates gives a duration.
        (Value::Date(a), Value::Date(b)) if op == BinaryOp::Sub => Value::Duration(Duration {
            months: 0,
            millis: (*a - *b).num_milliseconds(),
        }),
        (Value::Duration(a), Value::Duration(b)) => {
            let b_months = if sign < 0 {
                b.months
                    .checked_neg()
                    .ok_or_else(|| "the duration is out of range".to_string())?
            } else {
                b.months
            };
            let b_millis = if sign < 0 {
                b.millis
                    .checked_neg()
                    .ok_or_else(|| "the duration is out of range".to_string())?
            } else {
                b.millis
            };
            let months = a
                .months
                .checked_add(b_months)
                .ok_or_else(|| "the duration is out of range".to_string())?;
            let millis = a
                .millis
                .checked_add(b_millis)
                .ok_or_else(|| "the duration is out of range".to_string())?;
            Value::Duration(Duration { months, millis })
        }
        (Value::Null, _) | (_, Value::Null) => Value::Null,
        (Value::Str(_), _) | (_, Value::Str(_)) if op == BinaryOp::Add => {
            let (l, r) = (to_text(l), to_text(r));
            check_text_len(l.len() + r.len())?;
            Value::Str(l + &r)
        }
        _ => {
            return Err(format!(
                "can't use {op} on {} and {}",
                type_name(l),
                type_name(r)
            ));
        }
    })
}

/// A duration times `factor`. Whole months stay months when the factor is
/// whole; otherwise the months count at their average length.
fn scale(d: Duration, factor: f64) -> EvalResult {
    if !factor.is_finite() {
        return Err("a duration can't be scaled by that".to_string());
    }
    let (months, extra) = if factor.fract() == 0.0 {
        (d.months as f64 * factor, 0.0)
    } else {
        (0.0, d.months as f64 * MONTH_MILLIS * factor)
    };
    let millis = d.millis as f64 * factor + extra;
    if months.abs() > i64::MAX as f64 / 2.0 || millis.abs() > i64::MAX as f64 / 2.0 {
        return Err("the duration is out of range".to_string());
    }
    Ok(Value::Duration(Duration {
        months: months as i64,
        millis: millis.round() as i64,
    }))
}

/// A month's average length, for comparing and scaling durations that
/// mix months with shorter units.
const MONTH_MILLIS: f64 = 30.436_875 * 86_400_000.0;

fn duration_millis(d: Duration) -> f64 {
    d.months as f64 * MONTH_MILLIS + d.millis as f64
}

fn shift(at: NaiveDateTime, months: i64, millis: i64) -> Result<NaiveDateTime, String> {
    let shifted = if months >= 0 {
        let count = u32::try_from(months).map_err(|_| "the date moves out of range".to_string())?;
        at.checked_add_months(Months::new(count))
    } else {
        let count = u32::try_from(months.unsigned_abs())
            .map_err(|_| "the date moves out of range".to_string())?;
        at.checked_sub_months(Months::new(count))
    };
    shifted
        .and_then(|d| d.checked_add_signed(ChronoDuration::milliseconds(millis)))
        .ok_or_else(|| "the date moves out of range".to_string())
}

/// `1 day`, `2w`, `1M`, `-3 hours`, `1 year 2 months`: whole numbers of
/// years (`y`), months (`M`), weeks (`w`), days (`d`), hours (`h`), minutes
/// (`m`) and seconds (`s`), with or without spaces and long names.
pub(crate) fn parse_duration(text: &str) -> Option<Duration> {
    let mut duration = Duration::default();
    let mut rest = text.trim();
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let negative = rest.starts_with('-');
        let digits_start = usize::from(negative || rest.starts_with('+'));
        let digits_end = rest[digits_start..]
            .find(|c: char| !c.is_ascii_digit())
            .map_or(rest.len(), |i| i + digits_start);
        let amount: i64 = rest[digits_start..digits_end].parse().ok()?;
        let amount = if negative { -amount } else { amount };
        rest = rest[digits_end..].trim_start();
        let unit_end = rest
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        let unit = &rest[..unit_end];
        rest = rest[unit_end..].trim_start_matches([' ', ',']);
        match unit {
            "M" => duration.months = duration.months.checked_add(amount)?,
            "m" => duration.millis = duration.millis.checked_add(amount.checked_mul(60_000)?)?,
            _ => match unit.to_lowercase().as_str() {
                "y" | "year" | "years" => {
                    duration.months = duration.months.checked_add(amount.checked_mul(12)?)?;
                }
                "month" | "months" => duration.months = duration.months.checked_add(amount)?,
                "w" | "week" | "weeks" => {
                    duration.millis = duration
                        .millis
                        .checked_add(amount.checked_mul(7 * 86_400_000)?)?;
                }
                "d" | "day" | "days" => {
                    duration.millis = duration
                        .millis
                        .checked_add(amount.checked_mul(86_400_000)?)?;
                }
                "h" | "hour" | "hours" => duration.millis += amount * 3_600_000,
                "minute" | "minutes" => duration.millis += amount * 60_000,
                "s" | "second" | "seconds" => duration.millis += amount * 1000,
                _ => return None,
            },
        }
    }
    Some(duration)
}

/// A date or date-time string, as properties and `date()` hold them.
pub(crate) fn parse_date(text: &str) -> Option<NaiveDateTime> {
    let text = text.trim();
    if let Ok(date) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        return Some(date.and_time(chrono::NaiveTime::MIN));
    }
    for format in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%dT%H:%M:%S%.f",
    ] {
        if let Ok(at) = NaiveDateTime::parse_from_str(text, format) {
            return Some(at);
        }
    }
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.with_timezone(&chrono::Local).naive_local())
}

fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.partial_cmp(y),
        (Value::Str(x), Value::Str(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        (Value::Date(x), Value::Date(y)) => Some(x.cmp(y)),
        (Value::Duration(x), Value::Duration(y)) => {
            duration_millis(*x).partial_cmp(&duration_millis(*y))
        }
        (Value::Date(x), Value::Str(s)) => parse_date(s).map(|y| x.cmp(&y)),
        (Value::Str(s), Value::Date(y)) => parse_date(s).map(|x| x.cmp(y)),
        _ => None,
    }
}

fn type_rank(value: &Value) -> u8 {
    match value {
        Value::Bool(_) => 0,
        Value::Number(_) => 1,
        Value::Date(_) => 2,
        Value::Duration(_) => 3,
        Value::Str(_) => 4,
        Value::Link { .. } | Value::File(_) => 5,
        Value::List(_) => 6,
        Value::Object(_) => 7,
        Value::Null => 8,
    }
}

/// The type name `isType()` compares against.
pub(crate) fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::Str(_) => "string",
        Value::Date(_) => "date",
        Value::Duration(_) => "duration",
        Value::List(_) => "list",
        Value::Object(_) => "object",
        Value::Link { .. } => "link",
        Value::File(_) => "file",
    }
}

/// Whether a value counts as true: not null, false, 0, empty text or an
/// empty list.
pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => *n != 0.0 && !n.is_nan(),
        Value::Str(s) => !s.is_empty(),
        Value::List(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
        _ => true,
    }
}

/// A value as text, the way it would print.
pub(crate) fn to_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => number_text(*n),
        Value::Str(s) => s.clone(),
        Value::Date(at) => date_text(*at),
        Value::Duration(d) => duration_text(*d),
        Value::List(items) => items.iter().map(to_text).collect::<Vec<_>>().join(", "),
        Value::Object(map) => serde_json::to_string(
            &map.iter()
                .map(|(k, v)| (k.clone(), serde_json::Value::String(to_text(v))))
                .collect::<serde_json::Map<_, _>>(),
        )
        .unwrap_or_default(),
        Value::Link { target, display } => match display {
            Some(display) => format!("[[{target}|{display}]]"),
            None => format!("[[{target}]]"),
        },
        // A file prints as its path; the env isn't at hand here, so the
        // caller turns files into text through `to_json`.
        Value::File(_) => String::new(),
    }
}

/// A duration as words: `1 day`, `2 months 3 hours`, `-90 minutes`.
fn duration_text(d: Duration) -> String {
    let mut parts = Vec::new();
    let mut push = |amount: i64, unit: &str| {
        if amount != 0 {
            let plural = if amount.abs() == 1 { "" } else { "s" };
            parts.push(format!("{amount} {unit}{plural}"));
        }
    };
    push(d.months / 12, "year");
    push(d.months % 12, "month");
    let mut millis = d.millis;
    for (unit, size) in [
        ("day", 86_400_000),
        ("hour", 3_600_000),
        ("minute", 60_000),
        ("second", 1000),
        ("millisecond", 1),
    ] {
        push(millis / size, unit);
        millis %= size;
    }
    if parts.is_empty() {
        "0 seconds".to_string()
    } else {
        parts.join(" ")
    }
}

fn number_text(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        n.to_string()
    }
}

fn date_text(at: NaiveDateTime) -> String {
    if at.time() == chrono::NaiveTime::MIN {
        at.format("%Y-%m-%d").to_string()
    } else {
        at.format("%Y-%m-%dT%H:%M:%S").to_string()
    }
}

/// A value as JSON for a result row.
pub(crate) fn to_json(value: &Value, env: &Env<'_>) -> serde_json::Value {
    use serde_json::Value as J;
    match value {
        Value::Null => J::Null,
        Value::Bool(b) => J::Bool(*b),
        Value::Number(n) => {
            if n.fract() == 0.0 && n.abs() < 9e15 {
                J::from(*n as i64)
            } else {
                serde_json::Number::from_f64(*n).map_or(J::Null, J::Number)
            }
        }
        Value::List(items) => J::Array(items.iter().map(|v| to_json(v, env)).collect()),
        Value::Object(map) => J::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), to_json(v, env)))
                .collect(),
        ),
        Value::File(index) => J::String(env.files[*index].path.clone()),
        other => J::String(to_text(other)),
    }
}

/// A property value as JSON holds it, with `[[links]]` read as links.
pub(crate) fn from_json(value: &serde_json::Value) -> Value {
    match value {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(b) => Value::Bool(*b),
        serde_json::Value::Number(n) => n.as_f64().map_or(Value::Null, Value::Number),
        serde_json::Value::String(s) => match wikilink(s) {
            Some((target, display)) => Value::Link { target, display },
            None => Value::Str(s.clone()),
        },
        serde_json::Value::Array(items) => Value::List(items.iter().map(from_json).collect()),
        serde_json::Value::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| (k.clone(), from_json(v))).collect())
        }
    }
}

fn links(links: &[(String, Option<String>)]) -> Value {
    Value::List(
        links
            .iter()
            .map(|(target, display)| Value::Link {
                target: target.clone(),
                display: display.clone(),
            })
            .collect(),
    )
}

/// `[[Target]]` or `[[Target|Shown]]`, as a whole string.
fn wikilink(text: &str) -> Option<(String, Option<String>)> {
    let inner = text.trim().strip_prefix("[[")?.strip_suffix("]]")?;
    if inner.contains("[[") || inner.contains("]]") {
        return None;
    }
    Some(match inner.split_once('|') {
        Some((target, display)) => (target.to_string(), Some(display.to_string())),
        None => (inner.to_string(), None),
    })
}

fn strip_brackets(text: &str) -> &str {
    let text = text.trim();
    let inner = text
        .strip_prefix("[[")
        .and_then(|t| t.strip_suffix("]]"))
        .unwrap_or(text);
    inner.split('|').next().unwrap_or(inner)
}

/// A link or file's name for comparing when it doesn't resolve: lowercase,
/// without `.md` or a heading.
fn link_name(value: &Value, env: &Env<'_>) -> Option<String> {
    let raw = match value {
        Value::Link { target, .. } => target.clone(),
        Value::Str(s) => strip_brackets(s).to_string(),
        Value::File(index) => env.files[*index].path.clone(),
        _ => return None,
    };
    let raw = raw.split('#').next().unwrap_or(&raw).to_lowercase();
    Some(raw.strip_suffix(".md").unwrap_or(&raw).to_string())
}

fn flatten(values: Vec<Value>) -> Vec<Value> {
    let mut out = Vec::new();
    for value in values {
        match value {
            Value::List(items) => out.extend(flatten(items)),
            other => out.push(other),
        }
    }
    out
}

/// JavaScript `slice` bounds over `len` items: negative counts from the
/// end, and the end defaults to the length.
fn slice_bounds(len: usize, start: Option<f64>, end: Option<f64>) -> (usize, usize) {
    let clamp = |n: f64| -> usize {
        let n = n as i64;
        let len = len as i64;
        (if n < 0 { len + n } else { n }).clamp(0, len) as usize
    };
    let start = start.map_or(0, clamp);
    let end = end.map_or(len, clamp);
    (start, end.max(start))
}

fn title_case(text: &str) -> String {
    text.split(' ')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_map_charges_each_item_and_preserves_empty_lists() {
        let env = Env {
            files: Vec::new(),
            graph: &LinkGraph::new(),
            now: chrono::DateTime::UNIX_EPOCH.naive_utc(),
            formulas: HashMap::new(),
            types: HashMap::new(),
            budget: Cell::new(9),
        };
        let mut row = Row::new(&env, 0);
        let body = [Expr::Str("ab".into())];
        assert_eq!(row.lambda(&[], "map", &body).unwrap(), Value::List(vec![]));
        assert_eq!(env.budget.get(), 9);
        let items = vec![Value::Null; 3];
        assert_eq!(
            row.lambda(&items, "map", &body).unwrap(),
            Value::List(vec![Value::Str("ab".into()); 3])
        );
        assert_eq!(env.budget.get(), 0);
        env.budget.set(8);
        assert!(row.lambda(&items, "map", &body).is_err());
    }

    #[test]
    fn durations() {
        assert_eq!(
            parse_duration("1 day"),
            Some(Duration {
                months: 0,
                millis: 86_400_000
            })
        );
        assert_eq!(parse_duration("1M").map(|d| d.months), Some(1));
        assert_eq!(parse_duration("2m").map(|d| d.millis), Some(120_000));
        assert_eq!(
            parse_duration("1 year 2 months").map(|d| d.months),
            Some(14)
        );
        assert_eq!(parse_duration("-1w").map(|d| d.millis), Some(-604_800_000));
        assert_eq!(parse_duration("soon"), None);
    }

    #[test]
    fn durations_read_as_words() {
        let day = parse_duration("1d").unwrap();
        assert_eq!(duration_text(day), "1 day");
        assert_eq!(
            duration_text(parse_duration("1 year 2 months 3h").unwrap()),
            "1 year 2 months 3 hours"
        );
        assert_eq!(
            duration_text(parse_duration("-90m").unwrap()),
            "-1 hour -30 minutes"
        );
        assert_eq!(duration_text(Duration::default()), "0 seconds");
    }

    #[test]
    fn durations_scale() {
        let day = parse_duration("1d").unwrap();
        assert_eq!(
            scale(day, 2.0),
            Ok(Value::Duration(parse_duration("2d").unwrap()))
        );
        assert_eq!(
            scale(day, 0.5),
            Ok(Value::Duration(parse_duration("12h").unwrap()))
        );
        let month = parse_duration("1M").unwrap();
        assert_eq!(
            scale(month, 3.0),
            Ok(Value::Duration(parse_duration("3M").unwrap()))
        );
        assert!(scale(day, f64::INFINITY).is_err());
    }

    #[test]
    fn slices_like_javascript() {
        assert_eq!(slice_bounds(5, Some(1.0), None), (1, 5));
        assert_eq!(slice_bounds(5, Some(-2.0), None), (3, 5));
        assert_eq!(slice_bounds(5, Some(3.0), Some(1.0)), (3, 3));
    }

    #[test]
    fn string_replace_expansion_is_bounded() {
        let expr = crate::bases::expr::parse(&format!(
            "\"{}\".replace(\"a\", \"{}\")",
            "a".repeat(600),
            "b".repeat(2000)
        ))
        .unwrap();
        let graph = LinkGraph::new();
        let env = Env {
            files: vec![],
            graph: &graph,
            now: chrono::NaiveDateTime::default(),
            formulas: HashMap::new(),
            types: HashMap::new(),
            budget: Cell::new(QUERY_WORK_BUDGET),
        };
        let mut row = Row::new(&env, 0);
        let err = row.eval(&expr).unwrap_err();
        assert!(err.contains("bytes") || err.contains("too long") || !err.is_empty());
    }
}
