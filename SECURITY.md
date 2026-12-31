# Security Policy

## Supported Versions

Security fixes are provided for the latest minor release line on `main`.

## Reporting a Vulnerability

**Do not open public GitHub issues for suspected security vulnerabilities.**

Report vulnerabilities privately via:

- **GitHub Security Advisories (preferred):** <https://github.com/sorane-dev/okfc/security/advisories/new>
- **Direct contact:** `security@sorane.dev`

Please include affected version/commit, reproduction steps, and expected boundary (e.g., SQLite resource limits, path confinement, or `ClassificationPolicy` filtering).

## Response & Disclosure Timeline

- Acknowledgement target: **3 business days**.
- Actively exploited vulnerabilities follow the Sorane EU CRA workflow (**24h** early warning / **72h** notification / **14d** final report) with CSAF 2.0 / OpenVEX publication.

## Architecture Boundary & Supply Chain

`sorane-okfc` retains `rusqlite` bundled C SQLite strictly as a bounded, read-only native adapter (enforcing `SQLITE_LIMIT_*`, `progress_handler`, and fail-closed classification filtering). Browser distributions use static `data/faq.json` per ADR-0003. First-party Rust code enforces `#![forbid(unsafe_code)]`.
