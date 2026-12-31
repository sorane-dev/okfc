//! A read-only reader for schema 1 and 2 Open Knowledge Format containers.
//!
//! [`Bundle::open`] accepts an existing SQLite `.okfc` file and supports
//! metadata inspection, individual concepts, and literal FTS5 searches.

#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

use std::collections::BTreeMap;
use std::path::{Component, Path};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rusqlite::config::DbConfig;
use rusqlite::limits::Limit;
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, Row, params};
use serde::Serialize;

/// Maximum UTF-8 byte length allowed for a search query.
pub const MAX_QUERY_BYTES: usize = 512;
/// Maximum number of search terms allowed in one query.
pub const MAX_QUERY_TERMS: usize = 16;
/// Maximum UTF-8 byte length allowed for a concept ID.
pub const MAX_ID_BYTES: usize = 256;
/// Maximum UTF-8 byte length allowed for `kind` or `tag` filters.
pub const MAX_FILTER_BYTES: usize = 128;
/// Maximum allowed `.okfc` bundle file size (512 MiB).
pub const MAX_BUNDLE_BYTES: u64 = 512 * 1024 * 1024;
/// Virtual-machine instruction interval for SQLite progress checks.
pub const PROGRESS_STEP_INTERVAL: i32 = 1_000;
/// Maximum progress callback ticks per query (250,000 VM ops).
pub const MAX_PROGRESS_TICKS: usize = 250;

/// Errors encountered when opening or reading a container.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not a supported OKFC bundle: missing {0}")]
    Missing(&'static str),
    #[error("unsupported OKFC schema version {0:?}; expected 1 or 2")]
    UnsupportedSchema(String),
    #[error("invalid search limit {0}; expected 1 through 100")]
    InvalidLimit(u16),
    #[error("search query length {len} exceeds maximum allowed {max}")]
    QueryTooLong { len: usize, max: usize },
    #[error("search query has {count} terms; maximum allowed is {max}")]
    TooManyQueryTerms { count: usize, max: usize },
    #[error("invalid input: {0}")]
    InvalidInput(&'static str),
    #[error("path rejected: {0}")]
    PathRejected(String),
    #[error("bundle size {size} exceeds maximum allowed {max}")]
    BundleTooLarge { size: u64, max: u64 },
    #[error("SQLite query step budget exceeded")]
    StepBudgetExceeded,
    #[error("{0}")]
    Sqlite(#[from] rusqlite::Error),
}

/// An open OKFC container. The connection never creates or changes a database.
pub struct Bundle {
    connection: Connection,
    schema_version: u32,
    progress_ticks: Arc<AtomicUsize>,
}

/// Container metadata and record counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct BundleInfo {
    pub schema_version: u32,
    pub metadata: BTreeMap<String, String>,
    pub concepts: i64,
    pub chunks: i64,
    pub sources: i64,
    pub verifications: i64,
    pub structured_fields: Option<i64>,
}

/// A concept's identity, metadata, and body as stored by the producer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Concept {
    pub id: String,
    pub kind: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub resource: Option<String>,
    pub tags: Option<String>,
    pub status: String,
    pub frontmatter: String,
    pub body: String,
    pub body_format: String,
    pub source_hash: String,
}

/// Policy controlling how missing or non-public concept classifications are handled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ClassificationPolicy {
    /// Default backward-compatible mode (only scrubbing is performed by strict callers).
    #[default]
    Permissive,
    /// Fail closed: unclassified concepts default to `CONFIDENTIAL` and are omitted.
    /// Only explicit `PUBLIC`, `TLP:CLEAR`, or `公開` labels pass, and
    /// `:::internal-only` / `[redacted: ...]` spans are scrubbed.
    StrictPublic,
}

/// Options for the container's built-in concept index.
#[derive(Debug, Clone)]
pub struct SearchOptions<'a> {
    /// Return limit, from 1 to 100 inclusive.
    pub limit: u16,
    /// Exact match on a concept type, if provided.
    pub kind: Option<&'a str>,
    /// Exact match on one tag, if provided.
    pub tag: Option<&'a str>,
    /// Include concepts marked `deprecated`.
    pub include_deprecated: bool,
    /// Classification gate applied to search hits and snippets.
    pub classification_policy: ClassificationPolicy,
}

impl Default for SearchOptions<'_> {
    fn default() -> Self {
        Self {
            limit: 20,
            kind: None,
            tag: None,
            include_deprecated: false,
            classification_policy: ClassificationPolicy::Permissive,
        }
    }
}

/// Extract a classification label (`classification`, `tlp`, `sensitivity`, `機密区分`)
/// from a JSON frontmatter object string without requiring `serde_json`.
pub fn concept_classification(frontmatter: &str) -> Option<String> {
    for key in [
        "\"classification\"",
        "\"tlp\"",
        "\"sensitivity\"",
        "\"security_classification\"",
        "\"機密区分\"",
    ] {
        let Some(pos) = frontmatter.find(key) else {
            continue;
        };
        let after_key = frontmatter[pos + key.len()..].trim_start();
        let Some(after_colon) = after_key.strip_prefix(':') else {
            continue;
        };
        let val = after_colon.trim_start();
        if let Some(rest) = val.strip_prefix('"')
            && let Some(end) = rest.find('"')
        {
            let label = rest[..end].trim();
            if !label.is_empty() {
                return Some(label.to_owned());
            }
        }
    }
    None
}

/// Remove `:::internal-only ... :::` blocks and replace `[redacted: ...]` / `[redacted]`
/// spans so zero internal or redacted text leaks.
pub fn sanitize_public_body(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut internal_len: Option<usize> = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line
            .trim_end_matches(['\r', '\n'])
            .trim_start_matches([' ', '\t']);
        if let Some(ilen) = internal_len {
            let colons = trimmed.bytes().take_while(|&b| b == b':').count();
            if colons >= ilen && trimmed[colons..].trim().is_empty() {
                internal_len = None;
            }
            continue;
        }
        let colons = trimmed.bytes().take_while(|&b| b == b':').count();
        if colons >= 3 {
            let info = trimmed[colons..].trim().to_ascii_lowercase();
            if info == "internal-only"
                || info.starts_with("internal-only ")
                || info == "{internal-only}"
            {
                internal_len = Some(colons);
                continue;
            }
        }
        out.push_str(&scrub_redacted(line));
    }
    out
}

fn scrub_redacted(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let is_redacted = after
            .as_bytes()
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"redacted"));
        if is_redacted {
            let tail = &after[8..];
            if matches!(tail.chars().next(), Some(']' | ':'))
                && let Some(close) = tail.find(']')
            {
                out.push_str("[REDACTED]");
                rest = &tail[close + 1..];
                continue;
            }
        }
        out.push('[');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn is_strict_public_label(label: Option<&str>) -> bool {
    label
        .map(|s| s.trim().to_ascii_uppercase())
        .is_some_and(|s| matches!(s.as_str(), "PUBLIC" | "TLP:CLEAR" | "公開"))
}

/// A ranked concept match. A lower BM25 score ranks higher.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[non_exhaustive]
pub struct SearchHit {
    pub id: String,
    pub kind: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub status: String,
    pub score: f64,
    pub snippet: Option<String>,
}

impl Bundle {
    /// Open a schema 1 or 2 OKFC file under `root`, rejecting absolute paths,
    /// parent-directory traversal, and symlinks that escape `root`.
    pub fn open_confined(
        root: impl AsRef<Path>,
        rel_path: impl AsRef<Path>,
    ) -> Result<Self, Error> {
        let rel = rel_path.as_ref();
        if rel.as_os_str().is_empty() || rel.is_absolute() {
            return Err(Error::PathRejected(
                "bundle path must be a non-empty relative path".into(),
            ));
        }
        for comp in rel.components() {
            if matches!(
                comp,
                Component::ParentDir | Component::Prefix(_) | Component::RootDir
            ) {
                return Err(Error::PathRejected(
                    "bundle path must not escape the root directory".into(),
                ));
            }
        }
        let canon_root = std::fs::canonicalize(root.as_ref())
            .map_err(|e| Error::PathRejected(format!("cannot resolve root: {e}")))?;
        let candidate = canon_root.join(rel);
        let canon_target = std::fs::canonicalize(&candidate)
            .map_err(|e| Error::PathRejected(format!("cannot resolve bundle: {e}")))?;
        if !canon_target.starts_with(&canon_root) {
            return Err(Error::PathRejected(
                "resolved bundle path escapes root directory".into(),
            ));
        }
        Self::open(canon_target)
    }

    /// Open a schema 1 or 2 OKFC file with an existing FTS5 index.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let path = path.as_ref();
        let meta = std::fs::metadata(path)
            .map_err(|e| Error::PathRejected(format!("cannot stat bundle: {e}")))?;
        if !meta.is_file() {
            return Err(Error::PathRejected(
                "bundle path is not a regular file".into(),
            ));
        }
        if meta.len() > MAX_BUNDLE_BYTES {
            return Err(Error::BundleTooLarge {
                size: meta.len(),
                max: MAX_BUNDLE_BYTES,
            });
        }
        let mut connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        connection.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
        connection.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;

        connection.set_limit(Limit::SQLITE_LIMIT_LENGTH, 16 * 1024 * 1024)?;
        connection.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, 65_536)?;
        connection.set_limit(Limit::SQLITE_LIMIT_COLUMN, 64)?;
        connection.set_limit(Limit::SQLITE_LIMIT_EXPR_DEPTH, 64)?;
        connection.set_limit(Limit::SQLITE_LIMIT_COMPOUND_SELECT, 8)?;
        connection.set_limit(Limit::SQLITE_LIMIT_VDBE_OP, 250_000)?;
        connection.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
        connection.set_limit(Limit::SQLITE_LIMIT_LIKE_PATTERN_LENGTH, 256)?;
        connection.set_limit(Limit::SQLITE_LIMIT_TRIGGER_DEPTH, 0)?;

        let progress_ticks = Arc::new(AtomicUsize::new(0));
        let ticks = Arc::clone(&progress_ticks);
        connection.progress_handler(
            PROGRESS_STEP_INTERVAL,
            Some(move || ticks.fetch_add(1, Ordering::Relaxed) >= MAX_PROGRESS_TICKS),
        )?;

        progress_ticks.store(0, Ordering::Relaxed);
        require_object(&connection, "okfc_meta", "table")?;
        let version: String = connection
            .query_row(
                "SELECT value FROM okfc_meta WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(map_sqlite_err)?
            .ok_or(Error::Missing("schema_version"))?;
        let schema_version = match version.as_str() {
            "1" => 1,
            "2" => 2,
            _ => return Err(Error::UnsupportedSchema(version)),
        };
        for table in ["concepts", "chunks", "sources", "verified"] {
            require_object(&connection, table, "table")?;
        }
        require_object(&connection, "concepts_fts", "virtual")?;
        if schema_version == 2 {
            require_object(&connection, "struct_fields", "table")?;
        }
        Ok(Self {
            connection,
            schema_version,
            progress_ticks,
        })
    }

    /// Read all container metadata, including producer-specific keys, and count records.
    pub fn inspect(&self) -> Result<BundleInfo, Error> {
        self.reset_budget();
        let mut statement = self
            .connection
            .prepare("SELECT key, value FROM okfc_meta")
            .map_err(map_sqlite_err)?;
        let metadata = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(map_sqlite_err)?
            .collect::<Result<BTreeMap<_, _>, _>>()
            .map_err(map_sqlite_err)?;
        Ok(BundleInfo {
            schema_version: self.schema_version,
            metadata,
            concepts: self.count("SELECT count(*) FROM concepts")?,
            chunks: self.count("SELECT count(*) FROM chunks")?,
            sources: self.count("SELECT count(*) FROM sources")?,
            verifications: self.count("SELECT count(*) FROM verified")?,
            structured_fields: if self.schema_version == 2 {
                Some(self.count("SELECT count(*) FROM struct_fields")?)
            } else {
                None
            },
        })
    }

    /// Read one concept by its exact identifier.
    pub fn concept(&self, id: &str) -> Result<Option<Concept>, Error> {
        if id.is_empty() || id.len() > MAX_ID_BYTES || id.as_bytes().contains(&0) {
            return Err(Error::InvalidInput("concept id"));
        }
        self.reset_budget();
        let concept = self
            .connection
            .query_row(
                "SELECT id, type, title, description, resource, tags, status,
                        frontmatter, body, body_format, source_hash
                   FROM concepts WHERE id = ?1",
                [id],
                |row| {
                    Ok(Concept {
                        id: row.get(0)?,
                        kind: row.get(1)?,
                        title: row.get(2)?,
                        description: row.get(3)?,
                        resource: row.get(4)?,
                        tags: row.get(5)?,
                        status: row.get(6)?,
                        frontmatter: row.get(7)?,
                        body: row.get(8)?,
                        body_format: row.get(9)?,
                        source_hash: row.get(10)?,
                    })
                },
            )
            .optional()
            .map_err(map_sqlite_err)?;
        Ok(concept)
    }

    /// Read one concept by its exact identifier, applying `policy`.
    /// Under [`ClassificationPolicy::StrictPublic`], unclassified concepts default
    /// to `CONFIDENTIAL` and return `Ok(None)`, and returned bodies are scrubbed.
    pub fn concept_with_policy(
        &self,
        id: &str,
        policy: ClassificationPolicy,
    ) -> Result<Option<Concept>, Error> {
        let Some(mut concept) = self.concept(id)? else {
            return Ok(None);
        };
        if policy == ClassificationPolicy::StrictPublic {
            let cls = concept_classification(&concept.frontmatter);
            if !is_strict_public_label(cls.as_deref()) {
                return Ok(None);
            }
            concept.body = sanitize_public_body(&concept.body);
        }
        Ok(Some(concept))
    }

    /// Search literal terms with the packaged FTS5 index.
    ///
    /// Terms are separated by whitespace or quotes and combined with AND. The
    /// producer's tokenizer applies, including the trigram minimum term length
    /// used by Sites and Bunko.
    pub fn search(
        &self,
        query: &str,
        options: &SearchOptions<'_>,
    ) -> Result<Vec<SearchHit>, Error> {
        if !(1..=100).contains(&options.limit) {
            return Err(Error::InvalidLimit(options.limit));
        }
        if query.len() > MAX_QUERY_BYTES {
            return Err(Error::QueryTooLong {
                len: query.len(),
                max: MAX_QUERY_BYTES,
            });
        }
        if query.as_bytes().contains(&0) {
            return Err(Error::InvalidInput("query contains NUL byte"));
        }
        if let Some(kind) = options.kind
            && (kind.len() > MAX_FILTER_BYTES || kind.as_bytes().contains(&0))
        {
            return Err(Error::InvalidInput("kind filter"));
        }
        let tag = options.tag.map(str::trim).filter(|tag| !tag.is_empty());
        if let Some(tag) = tag
            && (tag.len() > MAX_FILTER_BYTES || tag.as_bytes().contains(&0))
        {
            return Err(Error::InvalidInput("tag filter"));
        }
        let terms: Vec<&str> = query
            .split(|character: char| character.is_whitespace() || matches!(character, '\'' | '"'))
            .filter(|term| !term.is_empty())
            .collect();
        if terms.len() > MAX_QUERY_TERMS {
            return Err(Error::TooManyQueryTerms {
                count: terms.len(),
                max: MAX_QUERY_TERMS,
            });
        }
        let query = terms
            .into_iter()
            .map(|term| format!("\"{term}\""))
            .collect::<Vec<_>>()
            .join(" ");
        if query.is_empty() {
            return Ok(Vec::new());
        }
        self.reset_budget();
        let strict = options.classification_policy == ClassificationPolicy::StrictPublic;
        let sql_limit = if strict {
            (options.limit as usize).saturating_mul(5).min(500) as i64
        } else {
            options.limit as i64
        };
        let mut statement = self
            .connection
            .prepare_cached(
                "SELECT c.id, c.type, c.title, c.description, c.status, bm25(concepts_fts),
                    snippet(concepts_fts, 0, '', '', '…', 32), c.frontmatter
               FROM concepts_fts JOIN concepts c ON c.rowid = concepts_fts.rowid
              WHERE concepts_fts MATCH ?1
                AND (?2 IS NULL OR c.type = ?2)
                AND (?3 IS NULL OR instr(',' || coalesce(c.tags, '') || ',', ',' || ?3 || ',') > 0)
                AND (?4 OR c.status != 'deprecated')
              ORDER BY 6, c.id LIMIT ?5",
            )
            .map_err(map_sqlite_err)?;
        let rows = statement
            .query_map(
                params![
                    query,
                    options.kind,
                    tag,
                    options.include_deprecated,
                    sql_limit
                ],
                |row| {
                    let hit = read_hit(row)?;
                    let frontmatter: String = row.get(7)?;
                    Ok((hit, frontmatter))
                },
            )
            .map_err(map_sqlite_err)?;
        let mut out = Vec::new();
        for item in rows {
            let (mut hit, frontmatter) = item.map_err(map_sqlite_err)?;
            if strict {
                let cls = concept_classification(&frontmatter);
                if !is_strict_public_label(cls.as_deref()) {
                    continue;
                }
                hit.snippet = hit.snippet.map(|s| sanitize_public_body(&s));
            }
            out.push(hit);
            if out.len() >= options.limit as usize {
                break;
            }
        }
        Ok(out)
    }

    fn reset_budget(&self) {
        self.progress_ticks.store(0, Ordering::Relaxed);
    }

    fn count(&self, sql: &str) -> Result<i64, Error> {
        self.connection
            .query_row(sql, [], |row| row.get(0))
            .map_err(map_sqlite_err)
    }
}

fn map_sqlite_err(err: rusqlite::Error) -> Error {
    if let rusqlite::Error::SqliteFailure(inner, _) = &err
        && inner.code == ErrorCode::OperationInterrupted
    {
        return Error::StepBudgetExceeded;
    }
    Error::Sqlite(err)
}

fn require_object(connection: &Connection, name: &'static str, kind: &str) -> Result<(), Error> {
    let found = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_list
                         WHERE schema = 'main' AND name = ?1 AND type = ?2)",
            [name, kind],
            |row| row.get::<_, bool>(0),
        )
        .map_err(map_sqlite_err)?;
    if found {
        Ok(())
    } else {
        Err(Error::Missing(name))
    }
}

fn read_hit(row: &Row<'_>) -> rusqlite::Result<SearchHit> {
    Ok(SearchHit {
        id: row.get(0)?,
        kind: row.get(1)?,
        title: row.get(2)?,
        description: row.get(3)?,
        status: row.get(4)?,
        score: row.get(5)?,
        snippet: row.get(6)?,
    })
}
