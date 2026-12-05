// Native XLSX -> containers. The packing list is a table, so it is parsed
// natively rather than flattened to text and handed to a model: the row/column
// structure IS the container/field association, and flattening destroys it.
//
// Header detection is by column alias (see COLUMN_ALIASES), not by fixed
// position, so a reordered or extra column doesn't shift every field.

use std::io::{Cursor, Read, Seek};

use calamine::{Data, DataRef, DataType, Range, Reader, Xlsx};

use crate::Container;

#[derive(Debug, PartialEq)]
pub enum XlsxError {
    /// Not a readable XLSX file.
    InvalidWorkbook,
    /// No sheet in the workbook had any rows.
    NoSheetData,
    /// No row in any sheet looked like a header for this document type.
    NoHeaderRow,
    /// A sheet's used cells span more grid than the parser will materialize.
    SheetTooLarge,
}

/// Ceiling on the grid one sheet may span.
///
/// A worksheet is materialized as a DENSE grid covering its outermost non-empty
/// cells, so two cells — one at A1 and one at XFD1048576 — describe a
/// seventeen-billion-cell allocation from an upload of a couple of kilobytes.
/// The span is measured by streaming the cells first, which allocates nothing,
/// and anything past this bound is refused instead of built.
const MAX_SHEET_CELLS: u64 = 1_000_000;

/// Header text -> field. Matched against the header cell reduced to lowercase
/// alphanumerics, so "Net Mass (kg)" matches "netmasskg".
///
/// Longest alias wins, so "grossmass" is not swallowed by "mass". Aliases are
/// matched as substrings of the reduced header — extend this list rather than
/// touching the matcher.
///
/// NOTE: this table was written from the reported column set of the sample
/// packing list, not from the file itself. Verify it against a real workbook.
const COLUMN_ALIASES: &[(&str, &str)] = &[
    ("sequence", "seq"),
    ("sequence", "seqno"),
    ("sequence", "serialno"),
    ("containerNumber", "containerno"),
    ("containerNumber", "containernumber"),
    ("containerNumber", "container"),
    ("containerNumber", "cntrno"),
    ("bags", "noofbags"),
    ("bags", "numberofbags"),
    ("bags", "bags"),
    ("bags", "quantity"),
    ("netMass", "netmass"),
    ("netMass", "netweight"),
    ("netMass", "net"),
    ("grossMass", "grossmass"),
    ("grossMass", "grossweight"),
    ("grossMass", "gross"),
    ("containerTare", "containertare"),
    ("containerTare", "taremass"),
    ("containerTare", "tareweight"),
    ("containerTare", "tare"),
    ("vgm", "verifiedgrossmass"),
    ("vgm", "vgm"),
    ("containerStatus", "containerstatus"),
    ("containerStatus", "status"),
    ("commodity", "commodity"),
    ("commodity", "cargodescription"),
    ("commodity", "description"),
    ("commodity", "cargo"),
    ("sealNumber", "sealno"),
    ("sealNumber", "sealnumber"),
    ("sealNumber", "seal"),
    ("batchNumbers", "batchno"),
    ("batchNumbers", "batchnumbers"),
    ("batchNumbers", "batchnumber"),
    ("batchNumbers", "batches"),
    ("batchNumbers", "batch"),
    ("batchNumbers", "lotno"),
    ("batchNumbers", "lot"),
    ("packingDate", "packingdate"),
    ("packingDate", "datepacked"),
    ("packingDate", "stuffingdate"),
    ("packingDate", "date"),
    ("sgsNumber", "sgsno"),
    ("sgsNumber", "sgsnumber"),
    ("sgsNumber", "sgscertificate"),
    // "SGS Seal Number" / "SGS SealNr." is the SGS number, not the agent seal.
    // These must outrank "sealnumber" (10) and "seal" (4), so the full-phrase
    // aliases are listed too — longest match wins.
    ("sgsNumber", "sgssealnumber"),
    ("sgsNumber", "sgssealno"),
    ("sgsNumber", "sgsseal"),
    ("sgsNumber", "sgs"),
];

/// Words that may sit beside "container" in a column carrying the container
/// NUMBER. Every other word turns the header into a property OF the container
/// — "Container Tare", "Container Weight (KG)", "Container Type" — and binding
/// one of those to containerNumber puts tare weights in the container-number
/// column, which re-keys every row and destroys the pairing silently.
const CONTAINER_ID_WORDS: &[&str] = &[
    "container",
    "containers",
    "cntr",
    "ctnr",
    "cont",
    "no",
    "nos",
    "num",
    "number",
    "numbers",
    "id",
    "ids",
    "ref",
    "reference",
    "code",
    "unit",
];

fn reduce(text: &str) -> String {
    text.chars()
        .filter(char::is_ascii_alphanumeric)
        .flat_map(char::to_lowercase)
        .collect()
}

// Header split into lowercase alphanumeric words: "Container Tare (KG)" ->
// ["container", "tare", "kg"].
fn header_words(header: &str) -> Vec<String> {
    header
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| word.to_ascii_lowercase())
        .collect()
}

// Whether a header naming "container" names the container's identity rather
// than one of its properties. Unknown words fail closed: an unrecognized
// column is dropped, which is recoverable, while a mis-bound one is not.
fn names_container_identity(header: &str) -> bool {
    header_words(header).iter().all(|word| {
        CONTAINER_ID_WORDS.contains(&word.as_str())
            || word.chars().all(|character| character.is_ascii_digit())
    })
}

// The field whose alias best matches this header cell: longest alias wins, so
// "Gross Mass" binds to grossMass rather than to a shorter "mass"-like alias.
fn field_for_header(header: &str) -> Option<&'static str> {
    let reduced = reduce(header);
    if reduced.is_empty() {
        return None;
    }
    let identity = names_container_identity(header);
    COLUMN_ALIASES
        .iter()
        .filter(|(_, alias)| reduced.contains(alias))
        // "container" on its own is a qualifier in half these headers, not a
        // field name; it claims the column only when the rest of the header
        // agrees the column is an identity.
        .filter(|(_, alias)| *alias != "container" || identity)
        .max_by_key(|(_, alias)| alias.len())
        .map(|(field, _)| *field)
}

fn cell_text(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        Data::String(text) => text.trim().to_string(),
        Data::Bool(flag) => flag.to_string(),
        // Excel stores dates as serial numbers; render them as ISO so the date
        // comparator parses them instead of seeing "46190".
        Data::DateTime(_) | Data::DateTimeIso(_) => cell
            .as_datetime()
            // NaiveDate renders ISO, which the date comparator parses.
            .map(|value| value.date().to_string())
            .unwrap_or_else(|| cell.to_string()),
        Data::Float(value) => {
            // Whole floats print as integers: 540.0 is "540 bags", not "540.0".
            if value.fract() == 0.0 && value.abs() < 1e15 {
                format!("{}", *value as i64)
            } else {
                value.to_string()
            }
        }
        other => other.to_string(),
    }
}

/// Header row index, how many rows the header spans, and the field each column
/// carries.
struct Header {
    row: usize,
    /// 1 for a normal header, 2 when the labels are stacked over two rows
    /// ("Container" / "Number", "Container" / "Tare", …).
    height: usize,
    columns: Vec<Option<&'static str>>,
}

// Whether a row carries at least one container-number-shaped value, which marks
// it as DATA rather than a header (a label row like "Number" / "Tare" carries
// none). Used to tell a stacked second header row from the first data row.
fn row_is_data(cells: &[Data]) -> bool {
    cells.iter().any(|cell| {
        let key = crate::compare::normalize_container(&cell_text(cell));
        key.len() >= 6
            && key.chars().any(|character| character.is_ascii_alphabetic())
            && key.chars().any(|character| character.is_ascii_digit())
    })
}

// Field bound to each column, reading the header as one row or as two stacked
// rows combined per column ("Container" over "Tare" -> "Container Tare"). The
// second form rescues the many packing lists whose labels wrap onto two rows.
fn columns_for(top: &[Data], bottom: Option<&[Data]>) -> Vec<Option<&'static str>> {
    let width = top.len().max(bottom.map_or(0, <[Data]>::len));
    (0..width)
        .map(|index| {
            let head = top.get(index).map(cell_text).unwrap_or_default();
            let combined = match bottom {
                Some(row) => {
                    let below = row.get(index).map(cell_text).unwrap_or_default();
                    format!("{head} {below}")
                }
                None => head,
            };
            field_for_header(&combined)
        })
        .collect()
}

// The first column claiming a field keeps it; later columns that map to the
// same field are dropped. Stops a stray "Date Stacked" beside "Date Packing"
// (or a repeated "Container") from overwriting the real column's value — and,
// since a blank later cell would clear an already-read value, prevents silent
// data loss.
fn dedupe(mut columns: Vec<Option<&'static str>>) -> Vec<Option<&'static str>> {
    let mut seen: Vec<&'static str> = Vec::new();
    for slot in &mut columns {
        if let Some(field) = *slot {
            if seen.contains(&field) {
                *slot = None;
            } else {
                seen.push(field);
            }
        }
    }
    columns
}

fn is_header(columns: &[Option<&'static str>]) -> bool {
    columns.contains(&Some("containerNumber")) && columns.iter().flatten().count() >= 2
}

// The header is the first row that binds a container number column plus at least
// one other field — a title row ("PACKING LIST") or a stray label won't clear
// that bar. When the row below is a second label row (not data) and reading the
// two together binds more fields, the header is taken as both rows.
fn find_header(range: &Range<Data>) -> Option<Header> {
    let rows: Vec<&[Data]> = range.rows().collect();
    for (row, cells) in rows.iter().enumerate() {
        // A blank spacer row is never a header start — skip it, so the label row
        // pairs with the row genuinely below it, not with a gap above it.
        if cells.iter().all(|cell| cell_text(cell).is_empty()) {
            continue;
        }

        let single = dedupe(columns_for(cells, None));

        // Try the stacked reading only when a row below exists and is a label
        // row, never a data row — combining a header with real data is garbage.
        let below = rows.get(row + 1).filter(|next| !row_is_data(next));
        let stacked = below.map(|next| dedupe(columns_for(cells, Some(next))));

        match stacked {
            Some(stacked)
                if is_header(&stacked)
                    && stacked.iter().flatten().count() > single.iter().flatten().count() =>
            {
                return Some(Header {
                    row,
                    height: 2,
                    columns: stacked,
                });
            }
            _ if is_header(&single) => {
                return Some(Header {
                    row,
                    height: 1,
                    columns: single,
                });
            }
            _ => {}
        }
    }
    None
}

/// One header cell and the field it binds to (`None` = no alias matched, so
/// this column is dropped and its field stays blank for every container).
pub struct ColumnBinding {
    pub header: String,
    pub field: Option<&'static str>,
}

/// One row's cells run through the same header matcher used for detection.
pub struct RowBindings {
    pub row: usize,
    pub cells: Vec<ColumnBinding>,
}

/// How the parser reads one sheet: which row (if any) it picked as the header,
/// how many rows that header spans, the final per-column binding it settled on
/// (stacked rows combined, duplicates dropped), and a raw preview of the top
/// rows for context.
pub struct SheetReport {
    pub sheet: String,
    pub header_row: Option<usize>,
    pub header_height: usize,
    pub effective: Vec<ColumnBinding>,
    pub preview: Vec<RowBindings>,
}

/// Diagnostic: report how the column matcher reads a workbook, without parsing
/// containers. Read-only and behavior-free — it exists so a real file can show
/// exactly which columns bind to which fields and which are dropped, instead of
/// the alias table being guessed. Driven by the `inspect_columns` example.
pub fn inspect_columns(bytes: &[u8]) -> Result<Vec<SheetReport>, XlsxError> {
    const PREVIEW_ROWS: usize = 12;

    let mut workbook: Xlsx<_> =
        Xlsx::new(Cursor::new(bytes.to_vec())).map_err(|_| XlsxError::InvalidWorkbook)?;

    let mut reports = Vec::new();
    for name in workbook.sheet_names().to_vec() {
        let Ok(range) = workbook.worksheet_range(&name) else {
            continue;
        };
        let rows: Vec<&[Data]> = range.rows().collect();
        let header = find_header(&range);

        // The binding the parser actually uses: stacked header rows combined per
        // column, duplicates dropped — labelled with the combined header text.
        let effective = header.as_ref().map_or_else(Vec::new, |header| {
            let top = rows.get(header.row).copied().unwrap_or(&[]);
            let bottom = (header.height == 2)
                .then(|| rows.get(header.row + 1).copied())
                .flatten();
            let width = top.len().max(bottom.map_or(0, <[Data]>::len));
            (0..width)
                .map(|index| {
                    let head = top.get(index).map(cell_text).unwrap_or_default();
                    let label = match bottom {
                        Some(below) => format!(
                            "{head} {}",
                            below.get(index).map(cell_text).unwrap_or_default()
                        )
                        .trim()
                        .to_string(),
                        None => head,
                    };
                    ColumnBinding {
                        header: label,
                        field: header.columns.get(index).copied().flatten(),
                    }
                })
                .collect()
        });

        let preview = rows
            .iter()
            .enumerate()
            .take(PREVIEW_ROWS)
            .map(|(row, cells)| RowBindings {
                row,
                cells: cells
                    .iter()
                    .map(|cell| {
                        let header = cell_text(cell);
                        let field = field_for_header(&header);
                        ColumnBinding { header, field }
                    })
                    .collect(),
            })
            .collect();
        reports.push(SheetReport {
            sheet: name,
            header_row: header.as_ref().map(|header| header.row),
            header_height: header.as_ref().map_or(0, |header| header.height),
            effective,
            preview,
        });
    }
    Ok(reports)
}

// How many grid cells a sheet's used range covers, counted the same way the
// range builder counts it: outermost non-empty cells, empties ignored. Streams
// the sheet, so measuring a bomb costs nothing but a pass over its XML.
fn sheet_cell_span<RS: Read + Seek>(workbook: &mut Xlsx<RS>, name: &str) -> Option<u64> {
    let mut reader = workbook.worksheet_cells_reader(name).ok()?;
    let (mut first_row, mut last_row) = (u32::MAX, 0u32);
    let (mut first_column, mut last_column) = (u32::MAX, 0u32);
    let mut any = false;

    while let Ok(Some(cell)) = reader.next_cell() {
        if matches!(cell.get_value(), DataRef::Empty) {
            continue;
        }
        let (row, column) = cell.get_position();
        first_row = first_row.min(row);
        last_row = last_row.max(row);
        first_column = first_column.min(column);
        last_column = last_column.max(column);
        any = true;
    }

    if !any {
        return Some(0);
    }
    let rows = u64::from(last_row - first_row) + 1;
    let columns = u64::from(last_column - first_column) + 1;
    Some(rows * columns)
}

/// Parse every container row out of an XLSX packing list.
///
/// Sheets are scanned in workbook order; the first sheet with a recognizable
/// header wins. Rows below the header that carry no container number are
/// skipped, so totals rows and blank spacers don't become phantom containers.
pub fn parse_containers(bytes: &[u8]) -> Result<Vec<Container>, XlsxError> {
    let mut workbook: Xlsx<_> =
        Xlsx::new(Cursor::new(bytes.to_vec())).map_err(|_| XlsxError::InvalidWorkbook)?;

    let sheet_names = workbook.sheet_names().to_vec();
    if sheet_names.is_empty() {
        return Err(XlsxError::NoSheetData);
    }

    let mut saw_data = false;
    let mut saw_oversized = false;
    for name in sheet_names {
        // Measure before building: the grid is allocated from the sheet's own
        // cell positions, so an oversized span has to be refused up front.
        let Some(cells) = sheet_cell_span(&mut workbook, &name) else {
            continue;
        };
        if cells == 0 {
            continue;
        }
        saw_data = true;
        if cells > MAX_SHEET_CELLS {
            saw_oversized = true;
            continue;
        }

        let Ok(range) = workbook.worksheet_range(&name) else {
            continue;
        };
        if let Some(header) = find_header(&range) {
            return Ok(rows_to_containers(&range, &header));
        }
    }

    Err(if saw_oversized {
        XlsxError::SheetTooLarge
    } else if saw_data {
        XlsxError::NoHeaderRow
    } else {
        XlsxError::NoSheetData
    })
}

fn rows_to_containers(range: &Range<Data>, header: &Header) -> Vec<Container> {
    range
        .rows()
        .skip(header.row + header.height)
        .filter_map(|cells| {
            let mut container = Container::default();
            for (index, cell) in cells.iter().enumerate() {
                let Some(Some(field)) = header.columns.get(index) else {
                    continue;
                };
                container.set(field, cell_text(cell));
            }
            // No container number, no container: skips totals and spacer rows.
            container.key().map(|_| container)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CONTAINER_FIELDS;

    #[test]
    fn headers_bind_to_fields_by_alias() {
        assert_eq!(field_for_header("Container No."), Some("containerNumber"));
        assert_eq!(
            field_for_header("CONTAINER NUMBER"),
            Some("containerNumber")
        );
        assert_eq!(field_for_header("Net Mass (kg)"), Some("netMass"));
        assert_eq!(field_for_header("Gross Mass"), Some("grossMass"));
        assert_eq!(field_for_header("Container Tare"), Some("containerTare"));
        assert_eq!(field_for_header("VGM"), Some("vgm"));
        assert_eq!(field_for_header("Batch Numbers"), Some("batchNumbers"));
        assert_eq!(field_for_header("SGS No"), Some("sgsNumber"));
        assert_eq!(field_for_header(""), None);
        assert_eq!(field_for_header("Remarks"), None);
        // "SGS Seal Number" is the SGS number; the plain "seal" columns are the
        // agent/line seal. The SGS alias must win over the shorter "seal".
        assert_eq!(field_for_header("SGS SealNr."), Some("sgsNumber"));
        assert_eq!(field_for_header("SGS Seal Number"), Some("sgsNumber"));
        assert_eq!(field_for_header("MSC SealNr."), Some("sealNumber"));
        assert_eq!(field_for_header("Agent Seal Number"), Some("sealNumber"));
    }

    // A packing list whose labels wrap across two rows ("Container" over
    // "Number", "Container" over "Tare"): the pair must be read together, or the
    // tare column re-reads as the container number and half the fields vanish.
    #[test]
    fn stacked_two_row_headers_combine_per_column() {
        let top = row(&["Container", "Total", "Container", "SGS"]);
        let bottom = row(&["Number", "Bags", "Tare", "SealNr."]);
        let columns = dedupe(columns_for(&top, Some(&bottom)));
        assert_eq!(
            columns,
            vec![
                Some("containerNumber"),
                Some("bags"),
                Some("containerTare"),
                Some("sgsNumber"),
            ],
        );
    }

    #[test]
    fn a_data_row_is_never_taken_as_a_second_header_row() {
        assert!(row_is_data(&row(&["1", "TEST0000005", "540"])));
        assert!(!row_is_data(&row(&["Nr", "Number", "Bags", "Tare"])));
        // Bare digits (a sequence column) don't make a row "data".
        assert!(!row_is_data(&row(&["Seq", "Container"])));
    }

    #[test]
    fn a_duplicate_column_keeps_the_first_and_drops_the_rest() {
        // "Date Packing" and "Date Stacked" both look like a date; the first
        // wins so a later blank cell can't clear the real packing date.
        let columns = dedupe(vec![Some("packingDate"), None, Some("packingDate")]);
        assert_eq!(columns, vec![Some("packingDate"), None, None]);
    }

    fn row(cells: &[&str]) -> Vec<Data> {
        cells
            .iter()
            .map(|text| Data::String((*text).to_string()))
            .collect()
    }

    #[test]
    fn a_container_property_column_is_never_read_as_the_container_number() {
        // The bug this guards: "container" matched as a substring made every
        // "Container <property>" column bind to containerNumber, so a tare
        // column's weights became container numbers and nothing paired.
        for header in [
            "Container Tare",
            "Container Tare (KGS)",
            "Container Wt (Tare)",
            "Tare Wt of Container",
            "Container Tare Weight",
        ] {
            assert_eq!(
                field_for_header(header),
                Some("containerTare"),
                "{header} must read as the tare column",
            );
        }
        // No alias names a bare weight, so an ambiguous "Container Weight" is
        // left unbound rather than guessed at.
        assert_eq!(field_for_header("Container Weight"), None);
        assert_eq!(field_for_header("Container Type"), None);
        // Identity headers still bind.
        assert_eq!(field_for_header("Container"), Some("containerNumber"));
        assert_eq!(field_for_header("CONTAINER ID"), Some("containerNumber"));
        assert_eq!(field_for_header("Cntr No"), Some("containerNumber"));
    }

    #[test]
    fn longest_alias_wins_so_gross_is_not_read_as_net() {
        // "Gross Mass" contains neither "netmass" nor "net", but guard the
        // ordering explicitly: a header naming two concepts binds to the
        // longer, more specific alias.
        assert_eq!(field_for_header("Verified Gross Mass"), Some("vgm"));
        assert_eq!(
            field_for_header("Container Status"),
            Some("containerStatus")
        );
    }

    #[test]
    fn every_schema_field_has_at_least_one_alias() {
        for field in CONTAINER_FIELDS {
            assert!(
                COLUMN_ALIASES.iter().any(|(name, _)| *name == field),
                "{field} has no column alias, so the XLSX parser can never populate it",
            );
        }
    }

    #[test]
    fn whole_floats_print_without_a_decimal_tail() {
        assert_eq!(cell_text(&Data::Float(540.0)), "540");
        assert_eq!(cell_text(&Data::Float(27000.0)), "27000");
        assert_eq!(cell_text(&Data::Float(1.5)), "1.5");
        assert_eq!(cell_text(&Data::Empty), "");
    }

    // A synthetic packing list: a title row above the header,
    // numeric masses, and a totals row at the bottom.
    fn sample_workbook(rows: usize) -> Vec<u8> {
        use rust_xlsxwriter::Workbook;

        let mut workbook = Workbook::new();
        let sheet = workbook.add_worksheet();

        sheet.write_string(0, 0, "CONTAINER PACKING LIST").unwrap();

        let headers = [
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
        for (column, title) in headers.iter().enumerate() {
            sheet.write_string(2, column as u16, *title).unwrap();
        }

        for index in 0..rows {
            let row = 3 + index as u32;
            sheet.write_number(row, 0, index as f64 + 1.0).unwrap();
            sheet
                .write_string(row, 1, format!("TEST00000{:02}", index))
                .unwrap();
            sheet.write_number(row, 2, 540.0).unwrap();
            sheet.write_number(row, 3, 27000.0).unwrap();
            sheet.write_number(row, 4, 27086.0).unwrap();
            sheet.write_number(row, 5, 2100.0).unwrap();
            sheet.write_number(row, 6, 29186.0).unwrap();
            sheet.write_string(row, 7, "FULL").unwrap();
            sheet.write_string(row, 8, "SAMPLE CARGO").unwrap();
            sheet.write_string(row, 9, "SEAL0001").unwrap();
            sheet
                .write_string(row, 10, "LOTC14.05.26/LOTA16.05.26")
                .unwrap();
            sheet.write_string(row, 11, "17.06.2026").unwrap();
            sheet.write_string(row, 12, "CERT0001").unwrap();
        }

        // Totals row: no container number, so it must not become a container.
        let totals = 3 + rows as u32;
        sheet.write_string(totals, 0, "TOTAL").unwrap();
        sheet
            .write_number(totals, 3, 27000.0 * rows as f64)
            .unwrap();

        workbook.save_to_buffer().unwrap()
    }

    #[test]
    fn parses_every_container_row_out_of_a_real_workbook() {
        let containers = parse_containers(&sample_workbook(20)).unwrap();

        // Twenty containers in, twenty out — the title and totals rows are not
        // containers.
        assert_eq!(containers.len(), 20);

        let first = &containers[0];
        assert_eq!(first.get("containerNumber"), Some("TEST0000000"));
        assert_eq!(first.get("sequence"), Some("1"));
        assert_eq!(first.get("bags"), Some("540"));
        assert_eq!(first.get("netMass"), Some("27000"));
        assert_eq!(first.get("grossMass"), Some("27086"));
        assert_eq!(first.get("containerTare"), Some("2100"));
        assert_eq!(first.get("vgm"), Some("29186"));
        assert_eq!(first.get("containerStatus"), Some("FULL"));
        assert_eq!(first.get("commodity"), Some("SAMPLE CARGO"));
        assert_eq!(first.get("sealNumber"), Some("SEAL0001"));
        assert_eq!(first.get("batchNumbers"), Some("LOTC14.05.26/LOTA16.05.26"));
        assert_eq!(first.get("packingDate"), Some("17.06.2026"));
        assert_eq!(first.get("sgsNumber"), Some("CERT0001"));
        assert_eq!(containers[19].get("containerNumber"), Some("TEST0000019"));
    }

    #[test]
    fn a_title_row_is_not_mistaken_for_a_header() {
        // find_header must skip "CONTAINER PACKING LIST" (row 0) — it contains
        // the word "container" but binds only one field.
        let containers = parse_containers(&sample_workbook(2)).unwrap();
        assert_eq!(containers.len(), 2);
        assert_eq!(containers[0].get("sequence"), Some("1"));
    }

    #[test]
    fn a_workbook_without_a_container_column_is_an_error() {
        use rust_xlsxwriter::Workbook;

        let mut workbook = Workbook::new();
        let sheet = workbook.add_worksheet();
        sheet.write_string(0, 0, "Invoice No.").unwrap();
        sheet.write_string(0, 1, "Amount").unwrap();
        sheet.write_string(1, 0, "INV-1").unwrap();
        let bytes = workbook.save_to_buffer().unwrap();

        assert_eq!(parse_containers(&bytes), Err(XlsxError::NoHeaderRow));
    }

    #[test]
    fn a_sheet_spanning_the_whole_grid_is_refused_not_allocated() {
        use rust_xlsxwriter::Workbook;

        let mut workbook = Workbook::new();
        let sheet = workbook.add_worksheet();
        sheet.write_string(0, 0, "Container No.").unwrap();
        sheet.write_string(0, 1, "Net Mass").unwrap();
        sheet.write_string(1, 0, "TEST0000005").unwrap();
        // One far cell is all it takes: the used range now spans the entire
        // sheet, which is ~17 billion cells of dense grid.
        sheet.write_string(1_048_575, 16_383, "x").unwrap();
        let bytes = workbook.save_to_buffer().unwrap();

        assert_eq!(parse_containers(&bytes), Err(XlsxError::SheetTooLarge));
    }

    #[test]
    fn garbage_bytes_are_an_invalid_workbook() {
        assert_eq!(
            parse_containers(b"not a workbook"),
            Err(XlsxError::InvalidWorkbook),
        );
    }
}
