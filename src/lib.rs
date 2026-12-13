//! A read-only reader for schema 1 and 2 Open Knowledge Format containers.
//!
//! [`Bundle::open`] accepts an existing SQLite `.okfc` file and supports
//! metadata inspection, individual concepts, and literal FTS5 searches.

use std::collections::BTreeMap;
use std::path::Path;

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};
use serde::Serialize;

/// Errors encountered when opening or reading a container.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not a supported OKFC bundle: missing {0}")]
    Missing(&'static str),
    #[error("unsupported OKFC schema version {0:?}; expected 1 or 2")]
    UnsupportedSchema(String),
    #[error("invalid search limit {0}; expected 1 through 100")]
    InvalidLimit(u16),
    #[error("{0}")]
    Sqlite(#[from] rusqlite::Error),
}

/// An open OKFC container. The connection never creates or changes a database.
pub struct Bundle {
    connection: Connection,
    schema_version: u32,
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
}

impl Default for SearchOptions<'_> {
    fn default() -> Self {
        Self {
            limit: 20,
            kind: None,
            tag: None,
            include_deprecated: false,
        }
    }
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
    /// Open a schema 1 or 2 OKFC file with an existing FTS5 index.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, Error> {
        let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        connection.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
        connection.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;

        require_object(&connection, "okfc_meta", "table")?;
        let version: String = connection
            .query_row(
                "SELECT value FROM okfc_meta WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .optional()?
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
        })
    }

    /// Read all container metadata, including producer-specific keys, and count records.
    pub fn inspect(&self) -> Result<BundleInfo, Error> {
        let mut statement = self
            .connection
            .prepare("SELECT key, value FROM okfc_meta")?;
        let metadata = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<BTreeMap<_, _>, _>>()?;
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
            .optional()?;
        Ok(concept)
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
        let query = query
            .split(|character: char| character.is_whitespace() || matches!(character, '\'' | '"'))
            .filter(|term| !term.is_empty())
            .map(|term| format!("\"{term}\""))
            .collect::<Vec<_>>()
            .join(" ");
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let tag = options.tag.map(str::trim).filter(|tag| !tag.is_empty());
        let mut statement = self.connection.prepare_cached(
            "SELECT c.id, c.type, c.title, c.description, c.status, bm25(concepts_fts),
                    snippet(concepts_fts, 0, '', '', '…', 32)
               FROM concepts_fts JOIN concepts c ON c.rowid = concepts_fts.rowid
              WHERE concepts_fts MATCH ?1
                AND (?2 IS NULL OR c.type = ?2)
                AND (?3 IS NULL OR instr(',' || coalesce(c.tags, '') || ',', ',' || ?3 || ',') > 0)
                AND (?4 OR c.status != 'deprecated')
              ORDER BY 6, c.id LIMIT ?5",
        )?;
        let hits = statement.query_map(
            params![
                query,
                options.kind,
                tag,
                options.include_deprecated,
                options.limit
            ],
            read_hit,
        )?;
        Ok(hits.collect::<Result<_, _>>()?)
    }

    fn count(&self, sql: &str) -> Result<i64, Error> {
        Ok(self.connection.query_row(sql, [], |row| row.get(0))?)
    }
}

fn require_object(connection: &Connection, name: &'static str, kind: &str) -> Result<(), Error> {
    let found = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_list
                         WHERE schema = 'main' AND name = ?1 AND type = ?2)",
        [name, kind],
        |row| row.get::<_, bool>(0),
    )?;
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
