//! Core SQL engine: session management, table building, query execution

use crate::convert::{json_type_name, payload_to_json};
use gluesql::core::ast::{Expr as SqlAst, Literal, Query, Statement};
use gluesql::core::plan::StatementPlan;
use gluesql::core::sqlparser::dialect::PostgreSqlDialect;
use gluesql::core::sqlparser::tokenizer::{Token, Tokenizer};
use gluesql::core::store::Planner;
use gluesql::params;
use gluesql::prelude::{Glue, MemoryStorage, ParamLiteral, Payload};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tracing::instrument;
use turbovault_core::prelude::*;
use turbovault_core::property_tags;
use turbovault_vault::VaultManager;

/// Most rows a query returns. A larger result is cut to this many and
/// reported with `truncated: true`.
pub const MAX_RESULT_ROWS: usize = 1000;

/// How long a query may run before the caller gets an error instead.
///
/// The server enforces this deadline across projection, loading and
/// execution by terminating its disposable worker on cancellation.
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(10);

/// The deepest an expression in a query may nest, counting each operator in
/// a chain such as `1 + 1 + 1` as a level, as the parsed query nests it.
///
/// GlueSQL reads and evaluates a query by recursion, one level per level of
/// the expression, and a stack overflow ends the whole server. A chain of a
/// hundred `+` is enough on the stack a thread gets by default.
pub const MAX_SQL_EXPRESSION_DEPTH: usize = 128;

/// The stack a query runs on. The depth bound keeps a query well inside it,
/// with room for GlueSQL's frames in a debug build.
const QUERY_STACK_BYTES: usize = 32 * 1024 * 1024;

/// SQL-based frontmatter query engine backed by GlueSQL.
///
/// Use [`query`](Self::query) for one-shot queries or
/// [`session`](Self::session) to build tables once and run many queries.
pub struct FrontmatterSqlEngine {
    manager: Arc<VaultManager>,
}

/// A pre-built SQL session with `files`, `tags`, and `links` tables.
///
/// Created via [`FrontmatterSqlEngine::session`]. Reuse for multiple
/// queries to avoid rebuilding the in-memory tables each time.
pub struct SqlSession {
    glue: Glue<MemoryStorage>,
    /// Rows in the `files` table.
    pub file_count: usize,
    /// Rows in the `tags` table.
    pub tag_count: usize,
    /// Rows in the `links` table.
    pub link_count: usize,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Snapshot {
    rows: Vec<(String, serde_json::Map<String, Value>)>,
    links: Vec<(String, String, String, bool)>,
}

mod worker;

impl FrontmatterSqlEngine {
    /// An engine over `manager`'s vault.
    pub fn new(manager: Arc<VaultManager>) -> Self {
        Self { manager }
    }

    /// Build all tables and return a reusable session.
    #[instrument(skip(self), name = "sql_session_build")]
    pub async fn session(&self) -> Result<SqlSession> {
        let snapshot = self.snapshot().await?;
        tokio::task::spawn_blocking(move || Self::build(snapshot))
            .await
            .map_err(|_| Error::other("SQL session build failed".to_string()))?
    }

    fn build(snapshot: Snapshot) -> Result<SqlSession> {
        let Snapshot { rows, links } = snapshot;
        let _quiet = worker::quiet();
        let storage = MemoryStorage::default();
        let mut glue = Glue::new(storage);

        // Create all three tables
        exec(&mut glue, "CREATE TABLE files")?;
        exec(&mut glue, "CREATE TABLE tags (path TEXT, tag TEXT)")?;
        exec(
            &mut glue,
            "CREATE TABLE links (source TEXT, target TEXT, link_type TEXT, is_valid BOOLEAN)",
        )?;

        let file_count = rows.len();
        let mut tag_count = 0;
        for (path, row) in &rows {
            for tag in property_tags(row.get("tags")) {
                exec_with(
                    &mut glue,
                    "INSERT INTO tags VALUES ($1, $2)",
                    params![path.as_str(), tag.as_str()],
                )?;
                tag_count += 1;
            }
        }

        // GlueSQL compares and aggregates a column in the type of the value
        // it meets first, so an integer ahead of a float truncates it. Where
        // notes disagree on a property's number type, every number under
        // that property goes in as a float.
        let float_keys = mixed_number_keys(rows.iter().map(|(_, row)| row));
        for (rel_path, mut row) in rows {
            for key in &float_keys {
                if let Some(Value::Number(n)) = row.get(key)
                    && !n.is_f64()
                    && let Some(float) = n.as_f64().and_then(serde_json::Number::from_f64)
                {
                    row.insert(key.clone(), Value::Number(float));
                }
            }
            // The note's real path goes in last, so a `path:` property can't
            // stand in for it.
            row.insert("path".to_string(), json!(rel_path));
            let json_str = serde_json::to_string(&Value::Object(row))
                .map_err(|e| Error::other(format!("JSON serialization error: {e}")))?;
            exec_with(
                &mut glue,
                "INSERT INTO files VALUES ($1)",
                params![json_str],
            )?;
        }
        let link_count = links.len();
        for (source, target, kind, valid) in links {
            exec_with(
                &mut glue,
                "INSERT INTO links VALUES ($1, $2, $3, $4)",
                params![source, target, kind, valid],
            )?;
        }

        Ok(SqlSession {
            glue,
            file_count,
            tag_count,
            link_count,
        })
    }

    /// One-shot: build tables, execute SQL, discard.
    #[instrument(skip_all, name = "sql_query")]
    pub async fn query(&self, sql: &str) -> Result<Value> {
        worker::check_length(sql)?;
        tokio::time::timeout(QUERY_TIMEOUT, worker::query(self, sql))
            .await
            .map_err(|_| Error::timeout("SQL query exceeded 10s. Narrow it with WHERE or LIMIT"))?
    }

    /// Inspect the frontmatter schema across all vault files.
    #[instrument(skip(self), name = "sql_inspect")]
    pub async fn inspect(&self) -> Result<Value> {
        self.manager.ensure_fresh_now().await;
        let mut files = self.manager.cached_notes().await;
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let mut schema: HashMap<String, SchemaInfo> = HashMap::new();
        let mut file_count = 0usize;
        let mut sample_paths: Vec<String> = Vec::new();

        for vault_file in files {
            let file_path = &vault_file.path;
            file_count += 1;

            if sample_paths.len() < 3 {
                sample_paths.push(self.manager.relative_path(file_path));
            }

            if let Some(fm) = &vault_file.frontmatter {
                // `path` is always the note's own path, never a frontmatter key.
                for (key, value) in fm.data.iter().filter(|(key, _)| *key != "path") {
                    let info = schema.entry(key.clone()).or_insert_with(|| SchemaInfo {
                        type_name: "null".to_string(),
                        count: 0,
                        nullable: false,
                    });
                    info.count += 1;
                    info.nullable |= value.is_null();
                    let observed = json_type_name(value);
                    if info.type_name == "null" {
                        info.type_name = observed.to_string();
                    } else if info.type_name != observed && observed != "null" {
                        info.type_name = "mixed".to_string();
                    }
                }
            }
        }

        for info in schema.values_mut() {
            info.nullable |= info.count < file_count;
        }

        let mut schema_json = serde_json::Map::new();
        schema_json.insert(
            "path".to_string(),
            json!({"type": "string", "nullable": false, "count": file_count}),
        );
        for (key, info) in &schema {
            schema_json.insert(
                key.clone(),
                json!({
                    "type": info.type_name,
                    "nullable": info.nullable,
                    "count": info.count
                }),
            );
        }

        Ok(json!({
            "file_count": file_count,
            "column_count": schema_json.len(),
            "schema": schema_json,
            "tables": {
                "files": "Schemaless: one row per note with path + all frontmatter keys as columns",
                "tags": "Structured (path TEXT, tag TEXT): unnested from frontmatter tags arrays",
                "links": "Structured (source TEXT, target TEXT, link_type TEXT, is_valid BOOLEAN): every link in the vault link graph, is_valid false for a broken one"
            },
            "sample_paths": sample_paths,
            "usage": "Call query_frontmatter_sql with SQL against the files, tags, or links tables"
        }))
    }

    async fn snapshot(&self) -> Result<Snapshot> {
        self.manager.ensure_fresh_now().await;
        let generation = self.manager.index_generation();
        let mut rows = Vec::new();
        let mut budget = worker::MAX_INPUT;
        for (i, file) in self.manager.cached_notes().await.into_iter().enumerate() {
            if i % 128 == 0 {
                tokio::task::yield_now().await;
            }
            let path = self.manager.relative_path(&file.path);
            worker::charge(&mut budget, path.len() + 8)?;
            let mut row = serde_json::Map::new();
            if let Some(fm) = &file.frontmatter {
                for (key, value) in fm.data.iter().filter(|(key, _)| *key != "path") {
                    worker::charge(&mut budget, key.len() + 4)?;
                    worker::measure(&mut budget, value)?;
                    row.insert(key.clone(), value.clone());
                }
            }
            rows.push((path, row));
        }
        rows.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let graph = self.manager.link_graph_flushed().await;
        let graph_read = graph.read().await;
        let resolved = graph_read.all_links();
        let mut all_links: Vec<(&std::path::PathBuf, &Vec<turbovault_core::Link>)> = resolved
            .iter()
            .chain(graph_read.all_unresolved_links())
            .collect();
        all_links.sort_by(|a, b| a.0.cmp(b.0));
        let mut edges = Vec::new();
        for (source_path, links) in all_links {
            let source = self.manager.relative_path(source_path);
            for link in links {
                let kind = format!("{:?}", link.type_);
                worker::charge(
                    &mut budget,
                    source.len() + link.target.len() + kind.len() + 16,
                )?;
                edges.push((source.clone(), link.target.clone(), kind, link.is_valid));
            }
        }
        if self.manager.index_generation() != generation {
            return Err(Error::other(
                "Vault changed while preparing SQL. Retry the query".to_string(),
            ));
        }
        Ok(Snapshot { rows, links: edges })
    }
}

/// The properties that hold an integer in one note and a fractional number
/// in another.
fn mixed_number_keys<'a>(
    rows: impl Iterator<Item = &'a serde_json::Map<String, Value>>,
) -> Vec<String> {
    let mut seen: HashMap<&'a str, (bool, bool)> = HashMap::new();
    for row in rows {
        for (key, value) in row {
            if let Value::Number(n) = value {
                let entry = seen.entry(key.as_str()).or_default();
                if n.is_f64() {
                    entry.1 = true;
                } else {
                    entry.0 = true;
                }
            }
        }
    }
    let mut keys: Vec<String> = seen
        .into_iter()
        .filter(|(_, (integer, float))| *integer && *float)
        .map(|(key, _)| key.to_string())
        .collect();
    keys.sort();
    keys
}

impl SqlSession {
    /// Execute a SQL query against the pre-built tables.
    ///
    /// One `SELECT` or `SHOW COLUMNS` statement runs: the tool that calls
    /// this is read-only, and the tables are a view of the vault, not
    /// somewhere to keep data. The query runs on its own thread for at most
    /// [`QUERY_TIMEOUT`] and keeps its first [`MAX_RESULT_ROWS`] rows. A
    /// query that times out can't be stopped: it keeps one of the two query
    /// slots until it finishes, and the session loses its tables.
    pub async fn query(&mut self, sql: &str) -> Result<Value> {
        worker::check_length(sql)?;
        let permit = worker::thread_slot().await?;
        // Scoped to the synchronous check: a guard held across the await
        // below would silence this runtime thread's other tasks, and would
        // reset another thread's subscriber if the task moved.
        {
            let _quiet = worker::quiet();
            check_query_shape(sql)?;
        }
        // The tables move to the query's thread with it and come back with
        // its result. A query that times out keeps them. The thread is the
        // query's own rather than one of the runtime's blocking threads, so
        // a query that outlives its deadline holds nothing the runtime waits
        // for, and it has the stack its depth bound is measured against.
        let mut glue = std::mem::replace(&mut self.glue, Glue::new(MemoryStorage::default()));
        let owned_sql = sql.to_string();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("sql-query".to_string())
            .stack_size(QUERY_STACK_BYTES)
            .spawn(move || {
                let _permit = permit;
                let _quiet = worker::quiet();
                // GlueSQL panics on some input (LPAD cutting text inside a
                // character), which answers the call rather than ending it.
                let payloads = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_select(&mut glue, &owned_sql)
                }))
                .unwrap_or_else(|panic| {
                    Err(Error::validation_error(format!(
                        "SQL error: the query failed inside the SQL engine: {}",
                        turbovault_core::panic_message(panic.as_ref())
                    )))
                });
                let _ = sender.send((glue, payloads));
            })
            .map_err(|e| Error::other(format!("SQL query could not start: {e}")))?;
        let payloads = match tokio::time::timeout(QUERY_TIMEOUT, receiver).await {
            Ok(Ok((glue, payloads))) => {
                self.glue = glue;
                payloads?
            }
            Ok(Err(_)) => {
                return Err(Error::other(
                    "SQL query failed: its thread ended without an answer".to_string(),
                ));
            }
            Err(_) => {
                return Err(Error::other(format!(
                    "SQL query did not finish within {}s; narrow it with WHERE or LIMIT. \
                     This session's tables went with it",
                    QUERY_TIMEOUT.as_secs()
                )));
            }
        };

        let result = if payloads.len() == 1 {
            capped_json(payloads.into_iter().next().unwrap())
        } else {
            Value::Array(payloads.into_iter().map(capped_json).collect())
        };

        Ok(json!({
            "file_count": self.file_count,
            "tag_count": self.tag_count,
            "link_count": self.link_count,
            "result": result
        }))
    }
}

struct SchemaInfo {
    type_name: String,
    count: usize,
    nullable: bool,
}

/// Plan `sql` and run it if every statement is a query, each held to one
/// row more than [`MAX_RESULT_ROWS`].
fn run_select(glue: &mut Glue<MemoryStorage>, sql: &str) -> Result<Vec<Payload>> {
    let sql_error = |e: gluesql::core::error::Error| match crate::generators::refusal_in(&e) {
        Some(refusal) => Error::validation_error(format!("SQL error: {refusal}")),
        None => Error::validation_error(format!("SQL error: {e}")),
    };
    let mut parsed = gluesql::core::parse_sql::parse(sql).map_err(sql_error)?;
    crate::generators::bound(&mut parsed).map_err(Error::validation_error)?;
    if parsed.is_empty() {
        return Err(Error::validation_error(
            "SQL error: no statement".to_string(),
        ));
    }
    if parsed.len() != 1 {
        return Err(Error::validation_error(
            "Supply exactly one SELECT or SHOW COLUMNS statement".to_owned(),
        ));
    }
    let mut statements = parsed
        .iter()
        .map(gluesql::core::translate::translate)
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    for statement in &mut statements {
        match statement {
            Statement::Query(query) => cap_rows(query)?,
            Statement::ShowColumns { .. } => {}
            _ => {
                return Err(Error::validation_error(
                    "query_frontmatter_sql only runs SELECT statements: the tables are a \
                     read-only view of the vault"
                        .to_string(),
                ));
            }
        }
    }
    let plans = statements
        .into_iter()
        .map(|statement| glue.storage.plan(StatementPlan::from(statement)))
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    // Every statement is planned before any runs, so these are run as planned:
    // `execute_stmt` would plan each again, and planning a schemaless query
    // twice rewrites its column lookups twice.
    plans
        .iter()
        .map(|plan| glue.execute_prepared(plan).map_err(sql_error))
        .collect()
}

/// Hold `query` to one row more than [`MAX_RESULT_ROWS`], so a result past
/// the cap is never built in full and still shows it was cut. A smaller
/// `LIMIT` of its own stands.
fn cap_rows(query: &mut Query) -> Result<()> {
    let cap = MAX_RESULT_ROWS + 1;
    let own = match &query.limit {
        None => None,
        Some(SqlAst::Literal(Literal::Number(n))) => {
            Some(n.to_string().parse::<usize>().map_err(|_| {
                Error::validation_error(format!("SQL error: LIMIT {n} is not a row count"))
            })?)
        }
        Some(_) => {
            return Err(Error::validation_error(
                "SQL error: LIMIT takes a number of rows".to_string(),
            ));
        }
    };
    if own.is_none_or(|own| own > cap) {
        let cap = cap
            .to_string()
            .parse()
            .map_err(|_| Error::other("the row cap is not a number".to_string()))?;
        query.limit = Some(SqlAst::Literal(Literal::Number(cap)));
    }
    Ok(())
}

/// Refuse a query that would overflow the stack or build output out of
/// proportion to itself, before GlueSQL parses it: an expression nested past
/// [`MAX_SQL_EXPRESSION_DEPTH`] (parsing it would already recurse that
/// deep).
///
/// This reads the query's tokens, not its tree. The depth it measures is an
/// upper bound: within each pair of brackets, the operators in each
/// comma-separated part, plus the deepest brackets inside it.
#[doc(hidden)]
pub fn check_query_shape(sql: &str) -> Result<()> {
    let tokens = Tokenizer::new(&PostgreSqlDialect {}, sql)
        .tokenize()
        .map_err(|e| Error::validation_error(format!("SQL error: {e}")))?;

    /// One open pair of brackets (or the whole query): the operators in
    /// its current part, the deepest bracket inside that part, and the
    /// deepest part so far.
    #[derive(Default)]
    struct Group {
        operators: usize,
        inner: usize,
        deepest: usize,
    }
    impl Group {
        fn end_part(&mut self) {
            self.deepest = self.deepest.max(self.operators + self.inner);
            self.operators = 0;
            self.inner = 0;
        }
    }
    let too_deep = || {
        Error::validation_error(format!(
            "SQL error: an expression nests more than {MAX_SQL_EXPRESSION_DEPTH} levels deep, \
             the limit for query_frontmatter_sql; a long chain of operators counts one level \
             for each"
        ))
    };

    let mut groups = vec![Group::default()];
    let meaningful: Vec<&Token> = tokens
        .iter()
        .filter(|token| !matches!(token, Token::Whitespace(_)))
        .collect();
    for token in &meaningful {
        let group = groups
            .last_mut()
            .expect("the query's own group is never closed");
        match token {
            Token::LParen | Token::LBracket => groups.push(Group::default()),
            Token::RParen | Token::RBracket => {
                if groups.len() > 1 {
                    let mut closed = groups.pop().expect("more than one group is open");
                    closed.end_part();
                    let parent = groups.last_mut().expect("the query's own group remains");
                    parent.inner = parent.inner.max(closed.deepest + 1);
                }
            }
            Token::Comma | Token::SemiColon => group.end_part(),
            Token::Word(word) => {
                let name = word.value.to_ascii_uppercase();
                match name.as_str() {
                    // `CASE ... END` nests like parentheses.
                    "CASE" => groups.push(Group::default()),
                    "END" => {
                        if groups.len() > 1 {
                            let mut closed = groups.pop().expect("more than one group is open");
                            closed.end_part();
                            let parent = groups.last_mut().expect("the query's own group remains");
                            parent.inner = parent.inner.max(closed.deepest + 1);
                        }
                    }
                    // Operators that are words.
                    "AND" | "OR" | "NOT" | "XOR" | "IS" | "IN" | "LIKE" | "ILIKE" | "BETWEEN" => {
                        group.operators += 1;
                    }
                    // Clauses: what follows is another expression.
                    "SELECT" | "FROM" | "WHERE" | "GROUP" | "HAVING" | "ORDER" | "LIMIT"
                    | "OFFSET" | "ON" | "JOIN" | "UNION" | "WHEN" | "THEN" | "ELSE" => {
                        group.end_part();
                    }
                    _ => {}
                }
            }
            Token::Period => {}
            other => {
                // Anything made only of punctuation is an operator: `+`,
                // `||`, `::`, `->`. Literals and names are not.
                let text = other.to_string();
                if !text.is_empty()
                    && !text.starts_with(['\'', '"', '`', '$'])
                    && text.chars().all(|c| c.is_ascii_punctuation())
                {
                    group.operators += 1;
                }
            }
        }
        let group = groups
            .last()
            .expect("the query's own group is never closed");
        if group.operators + group.inner > MAX_SQL_EXPRESSION_DEPTH
            || groups.len() > MAX_SQL_EXPRESSION_DEPTH
        {
            return Err(too_deep());
        }
    }
    Ok(())
}

/// [`payload_to_json`] with at most [`MAX_RESULT_ROWS`] rows.
///
/// The query was held to one row more than the cap ([`cap_rows`]), so a
/// result that reaches it is marked `truncated`; how many rows there would
/// have been in all is not known.
fn capped_json(payload: Payload) -> Value {
    let (payload, total_rows) = match payload {
        Payload::Select { labels, mut rows } => {
            let total = rows.len();
            rows.truncate(MAX_RESULT_ROWS);
            (Payload::Select { labels, rows }, total)
        }
        Payload::SelectMap(mut rows) => {
            let total = rows.len();
            rows.truncate(MAX_RESULT_ROWS);
            (Payload::SelectMap(rows), total)
        }
        other => return payload_to_json(other),
    };
    let mut value = payload_to_json(payload);
    if total_rows > MAX_RESULT_ROWS {
        value["truncated"] = json!(true);
    }
    value
}

/// Execute a SQL statement, mapping errors to `turbovault_core::Error`.
fn exec(glue: &mut Glue<MemoryStorage>, sql: &str) -> Result<Vec<Payload>> {
    exec_with(glue, sql, Vec::new())
}

/// Execute a SQL statement with `$1`, `$2`, ... bound to `params`.
///
/// Every value that comes from the vault goes through here rather than being
/// spliced into the SQL text. A note path, tag, or link target is arbitrary
/// text, and quoting it by hand is one missed character away from being read
/// as SQL.
fn exec_with(
    glue: &mut Glue<MemoryStorage>,
    sql: &str,
    params: Vec<ParamLiteral>,
) -> Result<Vec<Payload>> {
    glue.execute_with_params(sql, params)
        .map_err(|e| Error::validation_error(format!("SQL error: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_schemaless_roundtrip() {
        let storage = MemoryStorage::default();
        let mut glue = Glue::new(storage);

        exec(&mut glue, "CREATE TABLE test").unwrap();
        exec(
            &mut glue,
            r#"INSERT INTO test VALUES ('{"path": "note.md", "status": "active", "priority": 3}')"#,
        )
        .unwrap();
        exec(
            &mut glue,
            r#"INSERT INTO test VALUES ('{"path": "other.md", "status": "draft"}')"#,
        )
        .unwrap();

        let payloads = glue
            .execute("SELECT path, status FROM test WHERE status = 'active'")
            .unwrap();

        assert_eq!(payloads.len(), 1);
        if let Payload::Select { labels, rows } = &payloads[0] {
            assert_eq!(labels, &["path", "status"]);
            assert_eq!(rows.len(), 1);
        } else {
            panic!("Expected Select payload");
        }
    }

    #[test]
    fn test_aggregation() {
        let storage = MemoryStorage::default();
        let mut glue = Glue::new(storage);

        exec(&mut glue, "CREATE TABLE test").unwrap();
        exec(
            &mut glue,
            r#"INSERT INTO test VALUES ('{"status": "active"}')"#,
        )
        .unwrap();
        exec(
            &mut glue,
            r#"INSERT INTO test VALUES ('{"status": "active"}')"#,
        )
        .unwrap();
        exec(
            &mut glue,
            r#"INSERT INTO test VALUES ('{"status": "draft"}')"#,
        )
        .unwrap();

        let payloads = glue
            .execute("SELECT status, COUNT(*) as cnt FROM test GROUP BY status ORDER BY cnt DESC")
            .unwrap();

        if let Payload::Select { rows, .. } = &payloads[0] {
            assert_eq!(rows.len(), 2);
        } else {
            panic!("Expected Select payload");
        }
    }

    #[test]
    fn test_structured_tags_table() {
        let storage = MemoryStorage::default();
        let mut glue = Glue::new(storage);

        exec(&mut glue, "CREATE TABLE tags (path TEXT, tag TEXT)").unwrap();
        exec(&mut glue, "INSERT INTO tags VALUES ('note.md', 'work')").unwrap();
        exec(
            &mut glue,
            "INSERT INTO tags VALUES ('note.md', 'important')",
        )
        .unwrap();
        exec(&mut glue, "INSERT INTO tags VALUES ('other.md', 'work')").unwrap();

        let payloads = glue
            .execute("SELECT tag, COUNT(*) as cnt FROM tags GROUP BY tag ORDER BY cnt DESC")
            .unwrap();

        if let Payload::Select { labels, rows } = &payloads[0] {
            assert_eq!(labels, &["tag", "cnt"]);
            assert_eq!(rows.len(), 2); // work=2, important=1
        } else {
            panic!("Expected Select payload");
        }
    }

    #[test]
    fn test_join_files_and_tags() {
        let storage = MemoryStorage::default();
        let mut glue = Glue::new(storage);

        exec(&mut glue, "CREATE TABLE files").unwrap();
        exec(&mut glue, "CREATE TABLE tags (path TEXT, tag TEXT)").unwrap();

        exec(
            &mut glue,
            r#"INSERT INTO files VALUES ('{"path": "note.md", "status": "active"}')"#,
        )
        .unwrap();
        exec(
            &mut glue,
            r#"INSERT INTO files VALUES ('{"path": "other.md", "status": "draft"}')"#,
        )
        .unwrap();
        exec(&mut glue, "INSERT INTO tags VALUES ('note.md', 'work')").unwrap();

        let payloads = glue
            .execute(
                "SELECT f.path, f.status FROM files f JOIN tags t ON f.path = t.path WHERE t.tag = 'work'",
            )
            .unwrap();

        if let Payload::Select { rows, .. } = &payloads[0] {
            assert_eq!(rows.len(), 1);
        } else {
            panic!("Expected Select payload");
        }
    }

    #[test]
    fn test_links_table() {
        let storage = MemoryStorage::default();
        let mut glue = Glue::new(storage);

        exec(
            &mut glue,
            "CREATE TABLE links (source TEXT, target TEXT, link_type TEXT, is_valid BOOLEAN)",
        )
        .unwrap();
        exec(
            &mut glue,
            "INSERT INTO links VALUES ('note.md', 'other.md', 'WikiLink', true)",
        )
        .unwrap();
        exec(
            &mut glue,
            "INSERT INTO links VALUES ('note.md', 'missing.md', 'WikiLink', false)",
        )
        .unwrap();

        let payloads = glue
            .execute("SELECT source, target FROM links WHERE is_valid = false")
            .unwrap();

        if let Payload::Select { rows, .. } = &payloads[0] {
            assert_eq!(rows.len(), 1);
        } else {
            panic!("Expected Select payload");
        }
    }

    /// Vault text reaches every table as a bound value, so a quote in a note's
    /// path or SQL in a tag comes back as the text it was, not as a statement.
    #[test]
    fn test_bound_values_are_stored_as_text() {
        let mut glue = Glue::new(MemoryStorage::default());
        exec(&mut glue, "CREATE TABLE files").unwrap();
        exec(&mut glue, "CREATE TABLE tags (path TEXT, tag TEXT)").unwrap();

        let path = "it's a note.md";
        let tag = "x'); DROP TABLE files; --";
        let row = serde_json::to_string(&json!({ "path": path, "status": "o'k" })).unwrap();
        exec_with(&mut glue, "INSERT INTO files VALUES ($1)", params![row]).unwrap();
        exec_with(
            &mut glue,
            "INSERT INTO tags VALUES ($1, $2)",
            params![path, tag],
        )
        .unwrap();

        let files = exec(&mut glue, "SELECT path, status FROM files").unwrap();
        assert_eq!(
            payload_to_json(files.into_iter().next().unwrap())["rows"],
            json!([{ "path": path, "status": "o'k" }])
        );
        let tags = exec(&mut glue, "SELECT path, tag FROM tags").unwrap();
        assert_eq!(
            payload_to_json(tags.into_iter().next().unwrap())["rows"],
            json!([{ "path": path, "tag": tag }])
        );
    }

    #[test]
    fn test_deeply_nested_case_rejected() {
        let mut expr = "1".to_string();
        for _ in 0..(MAX_SQL_EXPRESSION_DEPTH + 10) {
            expr = format!("CASE WHEN 1=1 THEN {expr} ELSE 0 END");
        }
        let sql = format!("SELECT {expr} FROM files");
        assert!(check_query_shape(&sql).is_err());
    }
}
