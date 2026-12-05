// Parse two XLSX files and print their container comparison as JSON.
//
//   cargo run -p docproc-core --example reconcile -- baseline.xlsx cert.xlsx

use docproc_core::compare::compare_documents;
use docproc_core::xlsx::parse_containers;
use docproc_core::{Document, DocumentKind};

fn load(path: &str, kind: DocumentKind) -> Document {
    let bytes = std::fs::read(path).expect("read file");
    let containers = parse_containers(&bytes).expect("parse containers");
    eprintln!("{path}: parsed {} containers", containers.len());
    Document::new(kind, containers)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let left = args
        .next()
        .expect("usage: reconcile <baseline> <certificate>");
    let right = args
        .next()
        .expect("usage: reconcile <baseline> <certificate>");

    let a = load(&left, DocumentKind::PackingList);
    let b = load(&right, DocumentKind::CertificateOfPacking);

    let diff = compare_documents(&a, &b);
    eprintln!("summary: {}", diff.summary());
    println!(
        "{}",
        serde_json::to_string_pretty(&diff).expect("serialize")
    );
}
