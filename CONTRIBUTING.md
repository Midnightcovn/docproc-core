# Contributing

Keep changes focused and add a regression test for parser or comparison changes.
Use generated fixtures with synthetic container numbers, seals and cargo descriptions.
Do not include private shipping documents, customer data, credentials or local configuration in issues or pull requests.

Before submitting:

```bash
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo doc --locked --no-deps
```

Header aliases and document-type assumptions should have a test showing the intended behaviour.
Explain changes to normalization rules, especially dates, numeric values and partial matches.
