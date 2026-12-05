// Generates fictional workbooks that exercise the comparison rules:
// the same containers in a DIFFERENT order, with the same values printed in
// each document's own format, plus a few planted discrepancies.
//
//   cargo run -p docproc-core --example make_fixtures -- <outdir>

use rust_xlsxwriter::Workbook;

struct Row {
    seq: u32,
    container: String,
    bags: u32,
    net: u32,
    commodity: &'static str,
    seal: String,
    batches: &'static str,
    date: &'static str,
    sgs: String,
}

fn rows() -> Vec<Row> {
    (0..20)
        .map(|i| Row {
            seq: i + 1,
            container: format!("TEST00000{:02}", i),
            bags: 540,
            net: 27_000,
            commodity: "SAMPLE CARGO",
            seal: format!("SEAL{:04}", 1 + i),
            batches: "LOTC14.05.26/LOTA16.05.26/LOTA09.05.26",
            date: "17.06.2026",
            sgs: format!("CERT{:04}", 1 + i),
        })
        .collect()
}

const HEADERS: [&str; 13] = [
    "Seq",
    "Container No.",
    "No. of Bags",
    "Net Mass",
    "Gross Mass",
    "Container Tare",
    "VGM",
    "Container Status",
    "Commodity",
    "Seal No.",
    "Batch Numbers",
    "Packing Date",
    "SGS No.",
];

fn write(path: &str, rows: &[&Row], certificate: bool) {
    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet.write_string(0, 0, "CONTAINER PACKING LIST").unwrap();
    for (column, title) in HEADERS.iter().enumerate() {
        sheet.write_string(2, column as u16, *title).unwrap();
    }

    for (index, row) in rows.iter().enumerate() {
        let r = 3 + index as u32;
        sheet.write_number(r, 0, row.seq as f64).unwrap();
        sheet.write_string(r, 1, &row.container).unwrap();
        sheet.write_number(r, 2, row.bags as f64).unwrap();
        sheet.write_number(r, 3, row.net as f64).unwrap();
        sheet.write_string(r, 9, &row.seal).unwrap();
        sheet.write_string(r, 12, &row.sgs).unwrap();

        if certificate {
            // The certificate prints the same data its own way: spaced
            // container numbers, d-Mon-yy dates, ";" batch lists in a
            // different order, and a longer commodity description. Gross /
            // tare / VGM / status columns are left blank — it doesn't carry
            // them.
            let spaced = format!("{} {}", &row.container[..4], &row.container[4..]);
            sheet.write_string(r, 1, spaced).unwrap();
            sheet
                .write_string(r, 8, format!("{} IN 50KGS BAGS", row.commodity))
                .unwrap();
            sheet
                .write_string(r, 10, "LOTA090526;LOTC140526;LOTA160526;")
                .unwrap();
            sheet.write_string(r, 11, "17-Jun-26").unwrap();
        } else {
            sheet.write_number(r, 4, 27_086.0).unwrap();
            sheet.write_number(r, 5, 2_100.0).unwrap();
            sheet.write_number(r, 6, 29_186.0).unwrap();
            sheet.write_string(r, 7, "FULL").unwrap();
            sheet.write_string(r, 8, row.commodity).unwrap();
            sheet.write_string(r, 10, row.batches).unwrap();
            sheet.write_string(r, 11, row.date).unwrap();
        }
    }

    // Totals row: no container number, so it must not become a container.
    let totals = 3 + rows.len() as u32;
    sheet.write_string(totals, 0, "TOTAL").unwrap();
    sheet
        .write_number(totals, 3, 27_000.0 * rows.len() as f64)
        .unwrap();

    workbook.save(path).unwrap();
    println!("wrote {path}");
}

fn main() {
    let dir = std::env::args().nth(1).expect("usage: make_fixtures <dir>");
    std::fs::create_dir_all(&dir).expect("create fixture directory");
    let baseline = rows();

    // The certificate lists the SAME containers in REVERSE order, with three
    // planted discrepancies:
    //   - TEST0000000: bags 540 -> 500        (real mismatch)
    //   - TEST0000001: an extra batch         (real set difference)
    //   - TEST0000019: absent entirely        (missing container)
    let mut updated: Vec<&Row> = baseline.iter().rev().collect();
    updated.retain(|row| row.container != "TEST0000019");

    write(
        &format!("{dir}/baseline.xlsx"),
        &baseline.iter().collect::<Vec<_>>(),
        false,
    );

    let mut workbook = Workbook::new();
    let sheet = workbook.add_worksheet();
    sheet
        .write_string(0, 0, "CERTIFICATE OF PACKING AND SEALING")
        .unwrap();
    for (column, title) in HEADERS.iter().enumerate() {
        sheet.write_string(2, column as u16, *title).unwrap();
    }
    for (index, row) in updated.iter().enumerate() {
        let r = 3 + index as u32;
        let spaced = format!("{} {}", &row.container[..4], &row.container[4..]);
        sheet.write_number(r, 0, row.seq as f64).unwrap();
        sheet.write_string(r, 1, spaced).unwrap();
        let bags = if row.container == "TEST0000000" {
            500
        } else {
            row.bags
        };
        sheet.write_number(r, 2, bags as f64).unwrap();
        sheet.write_number(r, 3, row.net as f64).unwrap();
        sheet
            .write_string(r, 8, format!("{} IN 50KGS BAGS", row.commodity))
            .unwrap();
        sheet.write_string(r, 9, &row.seal).unwrap();
        let batches = if row.container == "TEST0000001" {
            "LOTA090526;LOTC140526;LOTA160526;LOTC160526;"
        } else {
            "LOTA090526;LOTC140526;LOTA160526;"
        };
        sheet.write_string(r, 10, batches).unwrap();
        sheet.write_string(r, 11, "17-Jun-26").unwrap();
        sheet.write_string(r, 12, &row.sgs).unwrap();
    }
    workbook.save(format!("{dir}/certificate.xlsx")).unwrap();
    println!("wrote {dir}/certificate.xlsx");
}
