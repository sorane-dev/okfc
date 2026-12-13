# sorane-okfc

Rust library and CLI for reading Open Knowledge Format containers. An OKFC file is a SQLite database that packages concepts and a full-text index. The reader supports the definition containers produced by soraneSites (schema 1) and Bunko (schema 2).

```sh
cargo install sorane-okfc --locked
sorane-okfc inspect product-faq.okfc
sorane-okfc inspect product-faq.okfc --concept faq/faq-sites
sorane-okfc search product-faq.okfc 'FAQ' --limit 5
```

Commands write JSON to standard output. Search uses the FTS5 index provided by the producer. Sites and Bunko use the trigram tokenizer, which requires at least three Unicode characters per search term. Deprecated concepts are excluded by default. Use `--include-deprecated` to include them.

Applications can add `sorane-okfc` with `default-features = false` to use the library without CLI dependencies. Use `sorane_okfc::Bundle::open` to open a container, then call `inspect`, `concept`, or `search`. The crate bundles SQLite with FTS5 for native builds on macOS, Linux, and Windows.

The 0.1 release reads existing bundles. The TypeScript producer in [soraneSites](https://github.com/sorane-dev/sites/blob/main/design/okfc-units.md) can create bundles.

Licensed under either the MIT License or Apache License 2.0 at your option.
