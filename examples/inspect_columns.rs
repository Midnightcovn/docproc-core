// Inspect detected XLSX headers, field bindings and unmapped columns.
// cargo run --example inspect_columns -- packing-list.xlsx

use docproc_core::xlsx::inspect_columns;

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: inspect_columns <file.xlsx>");
    let bytes = std::fs::read(&path).expect("read file");

    let reports = match inspect_columns(&bytes) {
        Ok(reports) => reports,
        Err(error) => {
            eprintln!("Could not read {path}: {error:?}");
            std::process::exit(1);
        }
    };

    for report in &reports {
        println!("\n=== sheet: {} ===", report.sheet);
        match report.header_row {
            Some(row) => {
                let span = if report.header_height == 2 {
                    format!("rows {}-{} (stacked, 0-based)", row, row + 1)
                } else {
                    format!("row {} (0-based)", row)
                };
                println!("header detected on {span}\n");
                println!("--- columns the parser will use ---");
                for cell in &report.effective {
                    if cell.header.is_empty() {
                        continue;
                    }
                    match cell.field {
                        Some(field) => println!("    {:<34} -> {field}", quote(&cell.header)),
                        None => println!(
                            "    {:<34} -> DROPPED (no alias match)",
                            quote(&cell.header)
                        ),
                    }
                }
                println!();
            }
            None => println!(
                "NO HEADER DETECTED — the container-number column was not \
                 recognized on any row, so this sheet parses to zero containers.\n"
            ),
        }

        println!("--- raw rows (each label row shown separately) ---");
        for row in &report.preview {
            let marker = if Some(row.row) == report.header_row {
                "  <-- HEADER"
            } else {
                ""
            };
            println!("row {}{}", row.row, marker);
            for cell in &row.cells {
                if cell.header.is_empty() {
                    continue;
                }
                match cell.field {
                    Some(field) => println!("    {:<32} -> {field}", quote(&cell.header)),
                    None => println!(
                        "    {:<32} -> DROPPED (no alias match)",
                        quote(&cell.header)
                    ),
                }
            }
            println!();
        }
    }

    // Which schema fields never bound anywhere: the blanks, listed plainly.
    let bound: std::collections::HashSet<&str> = reports
        .iter()
        .flat_map(|report| &report.effective)
        .filter_map(|cell| cell.field)
        .collect();
    let missing: Vec<&str> = docproc_core::CONTAINER_FIELDS
        .iter()
        .copied()
        .filter(|field| !bound.contains(field))
        .collect();
    if missing.is_empty() {
        println!("Every schema field bound to a column. Nothing dropped.");
    } else {
        println!("Schema fields with NO matching column (these come out blank):");
        for field in missing {
            println!("    {field}  ({})", docproc_core::field_label(field));
        }
    }
}

fn quote(text: &str) -> String {
    format!("\"{text}\"")
}
