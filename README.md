# docproc-core

Rust library for parsing and comparing container shipping records.
Match containers across documents and report differences in weights, quantities, seals, batches and dates.

## Use

Add the repository to your project's `Cargo.toml`:

```toml
[dependencies]
docproc-core = { git = "https://github.com/Midnightcovn/docproc-core" }
```

```rust
use docproc_core::{Container, Document, DocumentKind};
use docproc_core::compare::compare_documents;

let mut baseline = Container::default();
baseline.set("containerNumber", "TEST0000001");
baseline.set("sealNumber", "SEAL0001");
baseline.set("netMass", "27,000");

let mut updated = baseline.clone();
updated.set("containerNumber", "TEST 0000001");
updated.set("sealNumber", "SEAL0002");
updated.set("netMass", "27000");

let report = compare_documents(
    &Document::new(DocumentKind::PackingList, vec![baseline]),
    &Document::new(DocumentKind::PackingList, vec![updated]),
);

assert_eq!(report.total_containers, 1);
assert_eq!(report.containers[0].mismatch_count, 1);
```

## API

- `xlsx::parse_containers`: read container rows from XLSX packing lists.
- `xlsx::inspect_columns`: inspect detected headers and field bindings.
- `text::extract_document_text`: extract text from DOCX, XLSX, TXT and Markdown.
- `compare::compare_documents`: compare structured records and return a serializable report.
- `detect_format`: recognize PDF and XLSX signatures. PDF extraction and OCR need a separate parser.

The library processes bytes in memory. It makes no network requests and needs no API keys.

## Comparison rules

- Container numbers ignore spacing, punctuation and case. ISO check digits are not validated.
- Numeric dates use day-first order. Mass values must use the same units.
- Commodity descriptions can produce a partial match, which does not increase the mismatch count.
- The certificate preset excludes gross mass, tare, VGM and status. Use `DocumentKind::Other` when all fields need comparison.
- XLSX parsing uses the first worksheet with recognized headers. Large files and unfamiliar layouts may be rejected or produce limited text.

This is an early release. Check results against the original documents. All included examples and fixtures use synthetic data.

## Examples and checks

```bash
cargo run --example make_fixtures -- target/fixtures
cargo run --example reconcile -- target/fixtures/baseline.xlsx target/fixtures/certificate.xlsx
cargo run --example inspect_columns -- target/fixtures/baseline.xlsx
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo fmt --check
```

License: GPL-3.0. Full terms are in the included LICENSE file.
