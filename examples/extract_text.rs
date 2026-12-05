// Golden-test driver for document text extraction: prints the extracted text
// of each file given on the command line as a JSON object keyed by file name.
//
//   cargo run -p docproc-core --example extract_text -- a.docx b.xlsx

use docproc_core::text::{extract_document_text, file_extension};
use serde_json::json;

fn main() {
    let mut output = serde_json::Map::new();
    for path in std::env::args().skip(1) {
        let bytes = std::fs::read(&path).expect("read file");
        let name = std::path::Path::new(&path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "document".into());
        let text = extract_document_text(&bytes, &file_extension(&name))
            .unwrap_or_else(|error| format!("<error: {error:?}>"));
        output.insert(name, json!(text));
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&output).expect("serialize")
    );
}
