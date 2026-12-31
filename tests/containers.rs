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

#[test]
fn enforces_query_id_filter_and_path_bounds() {
    let (directory, path) = fixture(1);
    let bundle = Bundle::open(&path).unwrap();
    let opts = SearchOptions::default();

    let long_query = "a".repeat(sorane_okfc::MAX_QUERY_BYTES + 1);
    assert!(matches!(
        bundle.search(&long_query, &opts),
        Err(Error::QueryTooLong { .. })
    ));
    let many_terms = (0..=sorane_okfc::MAX_QUERY_TERMS)
        .map(|i| format!("t{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    assert!(matches!(
        bundle.search(&many_terms, &opts),
        Err(Error::TooManyQueryTerms { .. })
    ));
    assert!(matches!(
        bundle.search("abc\0def", &opts),
        Err(Error::InvalidInput(_))
    ));
    let long_filter = "k".repeat(sorane_okfc::MAX_FILTER_BYTES + 1);
    assert!(matches!(
        bundle.search(
            "異体字",
            &SearchOptions {
                kind: Some(&long_filter),
                ..SearchOptions::default()
            }
        ),
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(
        bundle.concept(&"x".repeat(sorane_okfc::MAX_ID_BYTES + 1)),
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(bundle.concept(""), Err(Error::InvalidInput(_))));
    assert!(matches!(
        bundle.concept("faq\0bad"),
        Err(Error::InvalidInput(_))
    ));

    // Directory path rejected as non-regular file.
    assert!(matches!(
        Bundle::open(directory.path()),
        Err(Error::PathRejected(_))
    ));

    // Path confinement allows valid relative path and rejects traversal / absolute / symlink escape.
    assert!(Bundle::open_confined(directory.path(), "knowledge.okfc").is_ok());
    assert!(matches!(
        Bundle::open_confined(directory.path(), "../escape.okfc"),
        Err(Error::PathRejected(_))
    ));
    assert!(matches!(
        Bundle::open_confined(directory.path(), &path),
        Err(Error::PathRejected(_))
    ));
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("outside.okfc");
        fs::copy(&path, &outside_file).unwrap();
        let link = directory.path().join("escape.okfc");
        std::os::unix::fs::symlink(&outside_file, &link).unwrap();
        assert!(matches!(
            Bundle::open_confined(directory.path(), "escape.okfc"),
            Err(Error::PathRejected(_))
        ));
    }

    // Corrupted SQLite bytes never panic.
    let corrupt = directory.path().join("corrupt.okfc");
    fs::write(&corrupt, b"SQLite format 3\0not-a-valid-db-payload").unwrap();
    assert!(Bundle::open(&corrupt).is_err());
}

#[test]
fn strict_public_policy_fails_closed_and_scrubs_internal_and_redacted_text() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("classified.okfc");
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
         INSERT INTO okfc_meta VALUES ('schema_version', '1');
         INSERT INTO concepts VALUES
           ('pub/ok', 'faq', 'Public', NULL, NULL, NULL, 'stable',
             '{\"tlp\":\"TLP:CLEAR\"}',
             '公開案内\n:::internal-only\nTOP_SECRET_BLOCK\n:::\n担当 [redacted: REAL_SECRET] です。',
             'markdown', 'h1'),
           ('priv/unclassified', 'faq', 'Unclassified', NULL, NULL, NULL, 'stable',
             '{}', '公開案内 未分類本文', 'markdown', 'h2'),
           ('priv/conf', 'faq', 'Conf', NULL, NULL, NULL, 'stable',
             '{\"classification\":\"CONFIDENTIAL\"}', '公開案内 機密本文', 'markdown', 'h3');
         INSERT INTO concepts_fts(concepts_fts) VALUES ('rebuild');",
    )
    .unwrap();
    drop(db);

    let bundle = Bundle::open(&path).unwrap();
    let strict = sorane_okfc::ClassificationPolicy::StrictPublic;
    assert!(
        bundle
            .concept_with_policy("priv/unclassified", strict)
            .unwrap()
            .is_none()
    );
    assert!(
        bundle
            .concept_with_policy("priv/conf", strict)
            .unwrap()
            .is_none()
    );
    let pub_doc = bundle
        .concept_with_policy("pub/ok", strict)
        .unwrap()
        .unwrap();
    assert!(pub_doc.body.contains("公開案内"));
    assert!(pub_doc.body.contains("[REDACTED]"));
    assert!(!pub_doc.body.contains("TOP_SECRET_BLOCK"));
    assert!(!pub_doc.body.contains("REAL_SECRET"));

    let hits = bundle
        .search(
            "公開案内",
            &SearchOptions {
                classification_policy: strict,
                ..SearchOptions::default()
            },
        )
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "pub/ok");
    let snip = hits[0].snippet.as_deref().unwrap_or("");
    assert!(!snip.contains("TOP_SECRET_BLOCK"));
    assert!(!snip.contains("REAL_SECRET"));
}
