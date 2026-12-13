use std::fs;
use std::path::PathBuf;

use rusqlite::Connection;
use sorane_okfc::{Bundle, Error, SearchOptions};
use tempfile::TempDir;

fn fixture(version: u32) -> (TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("knowledge.okfc");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE okfc_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE concepts (id TEXT PRIMARY KEY, type TEXT NOT NULL, title TEXT,
           description TEXT, resource TEXT, tags TEXT, status TEXT NOT NULL,
           frontmatter TEXT NOT NULL, body TEXT NOT NULL, body_format TEXT NOT NULL,
           source_hash TEXT NOT NULL);
         CREATE TABLE chunks (row_id INTEGER PRIMARY KEY, concept_id TEXT, text TEXT);
         CREATE TABLE sources (row_id INTEGER PRIMARY KEY, concept_id TEXT, resource TEXT);
         CREATE TABLE verified (row_id INTEGER PRIMARY KEY, concept_id TEXT, verified_at TEXT);
         CREATE VIRTUAL TABLE concepts_fts USING fts5(
           body, content='concepts', content_rowid='rowid', tokenize='trigram');
         INSERT INTO okfc_meta VALUES ('bundle_id', 'release-test'), ('okf_version', '0.3');
         INSERT INTO concepts VALUES
           ('faq/glyphs', 'faq', '異体字', NULL, NULL, '日本語,font_100%', 'stable',
             '{}', '日本語の異体字を表示します。', 'markdown', 'first'),
           ('faq/old', 'faq', NULL, NULL, NULL, NULL, 'deprecated',
             '{}', '異体字の古い説明。', 'markdown', 'second');
         INSERT INTO concepts_fts(concepts_fts) VALUES ('rebuild');
         INSERT INTO chunks VALUES (1, 'faq/glyphs', '日本語の異体字を表示します。');
         INSERT INTO sources VALUES (1, 'faq/glyphs', 'urn:fixture:reference');
         INSERT INTO verified VALUES (1, 'faq/glyphs', '2026-12-01');",
    )
    .unwrap();
    db.execute(
        "INSERT INTO okfc_meta VALUES ('schema_version', ?1)",
        [version.to_string()],
    )
    .unwrap();
    if version == 2 {
        db.execute_batch(
            "CREATE TABLE struct_fields (id INTEGER PRIMARY KEY, concept_id TEXT, field_id TEXT);
             INSERT INTO struct_fields VALUES (1, 'faq/glyphs', 'alias');",
        )
        .unwrap();
    }
    (directory, path)
}

#[test]
fn reads_both_schema_versions_and_keeps_the_file_unchanged() {
    for version in [1, 2] {
        let (_directory, path) = fixture(version);
        let before = fs::read(&path).unwrap();
        let bundle = Bundle::open(&path).unwrap();
        let info = bundle.inspect().unwrap();
        assert_eq!(info.schema_version, version);
        assert_eq!(info.metadata["bundle_id"], "release-test");
        assert_eq!(
            (info.concepts, info.chunks, info.sources, info.verifications),
            (2, 1, 1, 1)
        );
        assert_eq!(info.structured_fields, (version == 2).then_some(1));
        assert_eq!(
            bundle.concept("faq/glyphs").unwrap().unwrap().body_format,
            "markdown"
        );
        assert!(bundle.concept("missing").unwrap().is_none());
        assert_eq!(
            bundle.search("異体字", &SearchOptions::default()).unwrap()[0].id,
            "faq/glyphs"
        );
        drop(bundle);
        assert_eq!(fs::read(path).unwrap(), before);
    }
}

#[test]
fn search_uses_literal_terms_and_exact_filters() {
    let (_directory, path) = fixture(1);
    let bundle = Bundle::open(path).unwrap();
    let options = SearchOptions {
        tag: Some("font_100%"),
        kind: Some("faq"),
        ..SearchOptions::default()
    };
    let hits = bundle.search("\"異体字\" 日本語", &options).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].snippet.as_deref().unwrap().contains("異体字"));
    assert!(
        bundle
            .search("異体字 OR 存在外", &options)
            .unwrap()
            .is_empty()
    );
    let options = SearchOptions {
        tag: Some("font_10%"),
        ..options
    };
    assert!(bundle.search("異体字", &options).unwrap().is_empty());
    let options = SearchOptions {
        include_deprecated: true,
        ..SearchOptions::default()
    };
    assert_eq!(bundle.search("異体字", &options).unwrap().len(), 2);
    assert!(bundle.search("  \"'  ", &options).unwrap().is_empty());
    let options = SearchOptions {
        limit: 0,
        ..options
    };
    assert!(matches!(
        bundle.search("異体字", &options),
        Err(Error::InvalidLimit(0))
    ));
}

#[test]
fn rejects_missing_invalid_and_future_format() {
    let (directory, path) = fixture(3);
    assert!(matches!(Bundle::open(path), Err(Error::UnsupportedSchema(version)) if version == "3"));
    let path = directory.path().join("absent.okfc");
    assert!(Bundle::open(&path).is_err());
    assert!(!path.exists());
    Connection::open(&path).unwrap();
    assert!(matches!(
        Bundle::open(path),
        Err(Error::Missing("okfc_meta"))
    ));
}
