//! Core SQL engine: session management, table building, query execution

use crate::convert::{json_type_name, payload_to_json};
use gluesql::core::plan::StatementPlan;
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
/// reported with `truncated: true` and its `total_rows`.
pub const MAX_RESULT_ROWS: usize = 1000;

/// How long a query may run before the caller gets an error instead.
///
/// GlueSQL cannot be interrupted, so a query past this keeps its blocking
/// thread until it finishes on its own; the caller and the async runtime are
/// released at the deadline, and the session's tables go with the query.
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(10);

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

impl FrontmatterSqlEngine {
    /// An engine over `manager`'s vault.
    pub fn new(manager: Arc<VaultManager>) -> Self {
        Self { manager }
    }

    /// Build all tables and return a reusable session.
    #[instrument(skip(self), name = "sql_session_build")]
    pub async fn session(&self) -> Result<SqlSession> {
        let storage = MemoryStorage::default();
        let mut glue = Glue::new(storage);

        // Create all three tables
        exec(&mut glue, "CREATE TABLE files")?;
        exec(&mut glue, "CREATE TABLE tags (path TEXT, tag TEXT)")?;
        exec(
            &mut glue,
            "CREATE TABLE links (source TEXT, target TEXT, link_type TEXT, is_valid BOOLEAN)",
        )?;

        let files = self.manager.scan_vault().await?;
        let mut file_count = 0usize;
        let mut tag_count = 0usize;
        let mut rows = Vec::new();

        for file_path in &files {
            if !turbovault_core::is_note(file_path) {
                continue;
            }

            let vault_file = match self.manager.parse_file(file_path).await {
                Ok(vf) => vf,
                Err(_) => continue,
            };

            file_count += 1;

            let rel_path = self.manager.relative_path(file_path);

            // --- files table (schemaless JSON) ---
            let mut row = serde_json::Map::new();

            if let Some(fm) = &vault_file.frontmatter {
                for (key, value) in &fm.data {
                    // The note's real path is the `path` column, whatever
                    // its frontmatter claims.
                    if key != "path" {
                        row.insert(key.clone(), value.clone());
                    }
                }

                // --- tags table (unnested from frontmatter) ---
                for tag in &property_tags(fm.data.get("tags")) {
                    let inserted = exec_with(
                        &mut glue,
                        "INSERT INTO tags VALUES ($1, $2)",
                        params![rel_path.as_str(), tag.as_str()],
                    );
                    if let Err(e) = inserted {
                        tracing::warn!("Tag insert error for {rel_path}: {e}");
                    } else {
                        tag_count += 1;
                    }
                }
            }

            rows.push((rel_path, row));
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
            let inserted = exec_with(
                &mut glue,
                "INSERT INTO files VALUES ($1)",
                params![json_str],
            );
            if let Err(e) = inserted {
                tracing::warn!("Skipping {rel_path}: insert error: {e}");
            }
        }

        // --- links table (from link graph) ---
        let link_count = self.populate_links(&mut glue).await;

        Ok(SqlSession {
            glue,
            file_count,
            tag_count,
            link_count,
        })
    }

    /// One-shot: build tables, execute SQL, discard.
    #[instrument(skip(self), fields(sql = sql), name = "sql_query")]
    pub async fn query(&self, sql: &str) -> Result<Value> {
        let mut session = self.session().await?;
        session.query(sql).await
    }

    /// Inspect the frontmatter schema across all vault files.
    #[instrument(skip(self), name = "sql_inspect")]
    pub async fn inspect(&self) -> Result<Value> {
        let files = self.manager.scan_vault().await?;
        let mut schema: HashMap<String, SchemaInfo> = HashMap::new();
        let mut file_count = 0usize;
        let mut sample_paths: Vec<String> = Vec::new();

        for file_path in &files {
            if !turbovault_core::is_note(file_path) {
                continue;
            }

            let vault_file = match self.manager.parse_file(file_path).await {
                Ok(vf) => vf,
                Err(_) => continue,
            };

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
                        nullable: true,
                    });
                    info.count += 1;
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
            info.nullable = info.count < file_count;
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

    /// Populate the `links` table from the vault link graph: every resolved
    /// link, and every link that resolves to no note, with `is_valid` as the
    /// graph has it (false for a broken link).
    async fn populate_links(&self, glue: &mut Glue<MemoryStorage>) -> usize {
        let graph = self.manager.link_graph_flushed().await;
        let graph_read = graph.read().await;
        let resolved = graph_read.all_links();
        let mut all_links: Vec<(&std::path::PathBuf, &Vec<turbovault_core::Link>)> = resolved
            .iter()
            .chain(graph_read.all_unresolved_links())
            .collect();
        all_links.sort_by(|a, b| a.0.cmp(b.0));
        let mut count = 0usize;

        for (source_path, links) in all_links {
            let source_rel = self.manager.relative_path(source_path);

            for link in links {
                let inserted = exec_with(
                    glue,
                    "INSERT INTO links VALUES ($1, $2, $3, $4)",
                    params![
                        source_rel.as_str(),
                        link.target.as_str(),
                        format!("{:?}", link.type_),
                        link.is_valid
                    ],
                );
                if inserted.is_ok() {
                    count += 1;
                }
            }
        }

        count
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
    /// Only `SELECT` (and `SHOW COLUMNS`) statements run: the tool that
    /// calls this is read-only, and the tables are a view of the vault, not
    /// somewhere to keep data. The query runs on a blocking thread for at
    /// most [`QUERY_TIMEOUT`], and each result keeps its first
    /// [`MAX_RESULT_ROWS`] rows.
    pub async fn query(&mut self, sql: &str) -> Result<Value> {
        // The tables move to the blocking thread with the query and come
        // back with its result. A query that times out keeps them.
        let mut glue = std::mem::replace(&mut self.glue, Glue::new(MemoryStorage::default()));
        let owned_sql = sql.to_string();
        let task = tokio::task::spawn_blocking(move || {
            let payloads = run_select(&mut glue, &owned_sql);
            (glue, payloads)
        });
        let payloads = match tokio::time::timeout(QUERY_TIMEOUT, task).await {
            Ok(Ok((glue, payloads))) => {
                self.glue = glue;
                payloads?
            }
            Ok(Err(join_error)) => {
                return Err(Error::other(format!("SQL query failed: {join_error}")));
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

/// Plan `sql` and run it if every statement is a query.
fn run_select(glue: &mut Glue<MemoryStorage>, sql: &str) -> Result<Vec<Payload>> {
    let plans = glue
        .plan(sql)
        .map_err(|e| Error::validation_error(format!("SQL error: {e}")))?;
    if plans.is_empty() {
        return Err(Error::validation_error(
            "SQL error: no statement".to_string(),
        ));
    }
    if !plans.iter().all(|plan| {
        matches!(
            plan,
            StatementPlan::Query(_) | StatementPlan::ShowColumns { .. }
        )
    }) {
        return Err(Error::validation_error(
            "query_frontmatter_sql only runs SELECT statements: the tables are a read-only \
             view of the vault"
                .to_string(),
        ));
    }
    plans
        .iter()
        .map(|plan| {
            glue.execute_stmt(plan)
                .map_err(|e| Error::validation_error(format!("SQL error: {e}")))
        })
        .collect()
}

/// [`payload_to_json`] with at most [`MAX_RESULT_ROWS`] rows.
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
        value["total_rows"] = json!(total_rows);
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
}
