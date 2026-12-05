# docproc-core

Rust library for comparing container shipping records from packing lists and certificates.
Matches containers across documents and reports differences in weights, quantities, seals, batches and dates.

Processing happens in memory. The library makes no network requests and needs no API keys.

## AI use and project status

AI was used to generate and revise the code, tests, examples and documentation.
This is an early release. The included tests use synthetic data, so passing them does not guarantee correct results on real shipping documents.

## Supported inputs

| Input | Support |
| --- | --- |
| XLSX | Container rows from recognized column headers, plus plain-text extraction |
| DOCX | Plain-text extraction |
| TXT / Markdown | Plain text, with replacement characters for invalid UTF-8 |
| PDF | File-type detection only. Text extraction and OCR are not included |

Comparison takes structured `Document` values. Your application must convert extracted text into container records before comparing it.

## Use

Add the crate to your project's `Cargo.toml`:

```toml
[dependencies]
docproc-core = "0.1.0"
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
- `detect_format`: recognize PDF and XLSX signatures.

## Comparison rules

- Container numbers ignore spacing, punctuation and case. ISO check digits are not validated.
- Numeric dates use day-first order. Unit labels are not validated or converted, so mass values must use the same units.
- Commodity descriptions can produce a partial match, which does not increase the mismatch count.
- The certificate preset excludes gross mass, tare, VGM and status. Use `DocumentKind::Other` when all fields need comparison.
- XLSX parsing uses the first worksheet with recognized headers. Unrecognized columns can leave fields blank; use `inspect_columns` to check a workbook's layout.
- Archive, worksheet and text-output limits can reject large inputs or produce limited text.

A match means the supplied fields agree under these rules. It does not verify that a shipment or its documents are complete and correct. Check findings against the originals.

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
