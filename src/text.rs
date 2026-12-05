//! In-memory text extraction for DOCX, XLSX, TXT and Markdown.
//! Archive entries and extracted output are bounded.

use std::collections::HashMap;
use std::io::Read;
use std::sync::LazyLock;

use fancy_regex::{Captures, Regex};

macro_rules! regex_static {
    ($pattern:expr) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).unwrap());
        &*RE
    }};
}

/// Maximum UTF-8 byte length used by text-output truncation.
/// The existing constant name is retained for API compatibility.
pub const MAX_DOCUMENT_CHARS: usize = 400_000;

// Zip-bomb guards for DOCX/XLSX: skip archive entries that inflate huge.
const MAX_UNZIP_ENTRY_BYTES: u64 = 32 * 1024 * 1024;
const MAX_UNZIP_TOTAL_BYTES: u64 = 64 * 1024 * 1024;

/// Extraction failures, mapped to the exact user-facing messages by the caller
/// (they need the file name for the message text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextError {
    /// Not a readable archive of the claimed type.
    InvalidArchive,
    /// DOCX without word/document.xml.
    MissingDocumentXml,
    /// XLSX without any sheet data.
    MissingSheetData,
}

pub fn file_extension(name: &str) -> String {
    match name.rfind('.') {
        None => String::new(),
        Some(dot) => name[dot..].to_lowercase(),
    }
}

/// Reads a non-PDF document's text. `extension` is the lowercased extension
/// including the dot (see [`file_extension`]).
pub fn extract_document_text(bytes: &[u8], extension: &str) -> Result<String, TextError> {
    match extension {
        ".docx" => extract_docx(bytes),
        ".xlsx" => extract_xlsx(bytes),
        _ => Ok(String::from_utf8_lossy(bytes).into_owned()),
    }
}

pub fn truncate_document_text(text: String) -> String {
    if text.len() <= MAX_DOCUMENT_CHARS {
        return text;
    }
    let mut cut = MAX_DOCUMENT_CHARS;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n[Document text truncated for extraction]", &text[..cut])
}

// Unzip only the entries a parser cares about, skipping anything that
// inflates past the per-entry / combined budgets (zip-bomb guard).
fn unzip_entries(
    bytes: &[u8],
    wanted: impl Fn(&str) -> bool,
) -> Result<HashMap<String, Vec<u8>>, TextError> {
    unzip_entries_within(bytes, wanted, MAX_UNZIP_ENTRY_BYTES, MAX_UNZIP_TOTAL_BYTES)
}

// The budgets are enforced against bytes actually inflated, never against the
// sizes the archive declares: those come from the uploaded file, so a bomb can
// declare 0 (or lie in either direction) and inflate anyway. The declared size
// is only ever used to skip an entry early, and never to size an allocation.
fn unzip_entries_within(
    bytes: &[u8],
    wanted: impl Fn(&str) -> bool,
    per_entry_bytes: u64,
    total_bytes: u64,
) -> Result<HashMap<String, Vec<u8>>, TextError> {
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|_| TextError::InvalidArchive)?;

    let mut entries = HashMap::new();
    let mut remaining = total_bytes;
    for index in 0..archive.len() {
        if remaining == 0 {
            break;
        }
        let mut entry = archive
            .by_index(index)
            .map_err(|_| TextError::InvalidArchive)?;
        let name = entry.name().to_string();
        if !wanted(&name) {
            continue;
        }
        if entry.size() > per_entry_bytes {
            continue;
        }

        // Read one byte past the budget: anything that reaches it inflated
        // further than it may, whatever its header claimed, so it is dropped.
        let budget = per_entry_bytes.min(remaining);
        let mut data = Vec::new();
        (&mut entry)
            .take(budget + 1)
            .read_to_end(&mut data)
            .map_err(|_| TextError::InvalidArchive)?;
        if data.len() as u64 > budget {
            continue;
        }

        remaining -= data.len() as u64;
        entries.insert(name, data);
    }

    Ok(entries)
}

fn read_entry(entries: &HashMap<String, Vec<u8>>, path: &str) -> Option<String> {
    entries
        .get(path)
        .map(|data| String::from_utf8_lossy(data).into_owned())
}

pub fn extract_docx(bytes: &[u8]) -> Result<String, TextError> {
    let entries = unzip_entries(bytes, |name| name == "word/document.xml")?;

    let Some(document_xml) = read_entry(&entries, "word/document.xml") else {
        return Err(TextError::MissingDocumentXml);
    };

    Ok(docx_xml_to_text(&document_xml))
}

// `xl/(workbook.xml|_rels/workbook.xml.rels|sharedStrings.xml|worksheets/sheet*.xml)`
fn is_wanted_xlsx_entry(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("xl/") else {
        return false;
    };
    if rest == "workbook.xml" || rest == "_rels/workbook.xml.rels" || rest == "sharedStrings.xml" {
        return true;
    }
    is_sheet_entry_rest(rest)
}

// `worksheets/sheet[^/]+\.xml`
fn is_sheet_entry_rest(rest: &str) -> bool {
    let Some(sheet) = rest.strip_prefix("worksheets/sheet") else {
        return false;
    };
    let Some(stem) = sheet.strip_suffix(".xml") else {
        return false;
    };
    !stem.is_empty() && !stem.contains('/')
}

/// Minimal SpreadsheetML -> plain text: sheets in workbook order, one line per
/// row, cells tab-separated and padded to their real column so header/value
/// alignment survives. Same no-XML-parser approach as the DOCX path.
pub fn extract_xlsx(bytes: &[u8]) -> Result<String, TextError> {
    let entries = unzip_entries(bytes, is_wanted_xlsx_entry)?;

    let sheets = xlsx_sheets(&entries);
    if sheets.is_empty() {
        return Err(TextError::MissingSheetData);
    }

    let shared_strings = parse_shared_strings(&entries);
    let mut parts: Vec<String> = Vec::new();
    let mut budget = MAX_DOCUMENT_CHARS as i64;
    let multiple = sheets.len() > 1;
    for sheet in &sheets {
        if budget <= 0 {
            break;
        }
        let body = sheet_xml_to_text(&sheet.xml, &shared_strings, budget as usize);
        let part = if multiple {
            let name = if sheet.name.is_empty() {
                "Sheet"
            } else {
                &sheet.name
            };
            format!("--- {name} ---\n{body}")
        } else {
            body
        };
        budget -= part.len() as i64;
        parts.push(part);
    }

    Ok(parts.join("\n\n").trim().to_string())
}

struct Sheet {
    name: String,
    xml: String,
}

// First value of `name="..."` in an XML tag, anchored so e.g. `sheetId`
// never satisfies a lookup for `Id`.
fn xml_attribute<'t>(tag: &'t str, name: &str) -> Option<&'t str> {
    let pattern: &Regex = match name {
        "Id" => regex_static!(r#"(?:^|\s)Id="([^"]*)""#),
        "Target" => regex_static!(r#"(?:^|\s)Target="([^"]*)""#),
        "r:id" => regex_static!(r#"(?:^|\s)r:id="([^"]*)""#),
        "name" => regex_static!(r#"(?:^|\s)name="([^"]*)""#),
        "t" => regex_static!(r#"(?:^|\s)t="([^"]*)""#),
        "r" => regex_static!(r#"(?:^|\s)r="([^"]*)""#),
        _ => return None,
    };
    pattern
        .captures(tag)
        .ok()
        .flatten()
        .and_then(|captures| captures.get(1))
        .map(|group| group.as_str())
}

// Sheets in workbook order, resolved through workbook.xml + its rels. Falls
// back to sheetN.xml file order for producers without those parts.
fn xlsx_sheets(entries: &HashMap<String, Vec<u8>>) -> Vec<Sheet> {
    let workbook = read_entry(entries, "xl/workbook.xml");
    let rels = read_entry(entries, "xl/_rels/workbook.xml.rels");

    if let (Some(workbook), Some(rels)) = (workbook, rels) {
        let mut targets: HashMap<String, String> = HashMap::new();
        for tag in find_all(regex_static!(r"<Relationship\b[^>]*>"), &rels) {
            if let (Some(id), Some(target)) =
                (xml_attribute(&tag, "Id"), xml_attribute(&tag, "Target"))
            {
                targets.insert(id.to_string(), target.to_string());
            }
        }

        let mut sheets = Vec::new();
        for tag in find_all(regex_static!(r"<sheet\b[^>]*>"), &workbook) {
            let Some(target) = xml_attribute(&tag, "r:id").and_then(|id| targets.get(id)) else {
                continue;
            };
            let path = if let Some(absolute) = target.strip_prefix('/') {
                absolute.to_string()
            } else {
                format!("xl/{}", target.strip_prefix("./").unwrap_or(target))
            };
            if let Some(xml) = read_entry(entries, &path) {
                sheets.push(Sheet {
                    name: decode_xml_entities(xml_attribute(&tag, "name").unwrap_or("")),
                    xml,
                });
            }
        }
        if !sheets.is_empty() {
            return sheets;
        }
    }

    let mut keys: Vec<&String> = entries
        .keys()
        .filter(|key| key.strip_prefix("xl/").is_some_and(is_sheet_entry_rest))
        .collect();
    keys.sort_by(|a, b| {
        let numeric = |key: &str| -> u64 {
            let digits: String = key.chars().filter(char::is_ascii_digit).collect();
            digits.parse().unwrap_or(0)
        };
        numeric(a).cmp(&numeric(b)).then_with(|| a.cmp(b))
    });
    keys.into_iter()
        .map(|key| Sheet {
            name: String::new(),
            xml: read_entry(entries, key).unwrap_or_default(),
        })
        .collect()
}

// All full-match strings of `pattern` in `text` (like JS matchAll over [0]).
fn find_all(pattern: &Regex, text: &str) -> Vec<String> {
    pattern
        .find_iter(text)
        .filter_map(|found| found.ok())
        .map(|found| found.as_str().to_string())
        .collect()
}

// sharedStrings.xml is an indexed array of <si> entries; keep the index
// aligned even for self-closing (empty) entries.
fn parse_shared_strings(entries: &HashMap<String, Vec<u8>>) -> Vec<String> {
    let Some(xml) = read_entry(entries, "xl/sharedStrings.xml") else {
        return Vec::new();
    };

    let mut strings = Vec::new();
    for captures in regex_static!(r"(?s)<si\b[^>]*?(?:/>|>(.*?)</si>)")
        .captures_iter(&xml)
        .filter_map(|captures| captures.ok())
    {
        let inner = captures.get(1).map(|group| group.as_str()).unwrap_or("");
        strings.push(if inner.is_empty() {
            String::new()
        } else {
            collect_text_runs(inner)
        });
    }
    strings
}

// Concatenate the <t> runs of a rich-text fragment, dropping phonetic
// (furigana) runs that would duplicate the base text.
fn collect_text_runs(fragment: &str) -> String {
    let without_phonetic = regex_static!(r"(?s)<rPh\b.*?</rPh>").replace_all(fragment, "");
    let mut text = String::new();
    for captures in regex_static!(r"(?s)<t\b[^>]*>(.*?)</t>")
        .captures_iter(&without_phonetic)
        .filter_map(|captures| captures.ok())
    {
        text.push_str(captures.get(1).map(|group| group.as_str()).unwrap_or(""));
    }
    decode_xml_entities(&text)
}

// "BC12" -> zero-based column index (54); -1 when the reference has no letters.
fn column_index(cell_ref: &str) -> i64 {
    let mut index: i64 = 0;
    for character in cell_ref.chars() {
        if !character.is_ascii_uppercase() {
            break;
        }
        index = index.saturating_mul(26) + (character as i64 - 64);
    }
    index - 1
}

fn cell_text(attrs: &str, inner: &str, shared_strings: &[String]) -> String {
    let cell_type = xml_attribute(attrs, "t").unwrap_or("");

    if cell_type == "inlineStr" {
        return collect_text_runs(inner);
    }

    let Ok(Some(value)) = regex_static!(r"(?s)<v\b[^>]*>(.*?)</v>").captures(inner) else {
        return String::new();
    };
    let value = value.get(1).map(|group| group.as_str()).unwrap_or("");
    if cell_type == "s" {
        return value
            .parse::<usize>()
            .ok()
            .and_then(|index| shared_strings.get(index))
            .cloned()
            .unwrap_or_default();
    }
    if cell_type == "b" {
        return if value == "1" { "TRUE" } else { "FALSE" }.to_string();
    }
    decode_xml_entities(value)
}

fn sheet_xml_to_text(xml: &str, shared_strings: &[String], char_budget: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut used: usize = 0;

    for row in regex_static!(r"(?s)<row\b[^>]*>(.*?)</row>")
        .captures_iter(xml)
        .filter_map(|captures| captures.ok())
    {
        let row_xml = row.get(1).map(|group| group.as_str()).unwrap_or("");
        let mut cells: Vec<String> = Vec::new();
        for cell in regex_static!(r"(?s)<c\b([^>]*?)(?:/>|>(.*?)</c>)")
            .captures_iter(row_xml)
            .filter_map(|captures| captures.ok())
        {
            let attrs = cell.get(1).map(|group| group.as_str()).unwrap_or("");
            let inner = cell.get(2).map(|group| group.as_str()).unwrap_or("");
            let reference = xml_attribute(attrs, "r");
            let mut column = match reference {
                Some(reference) => column_index(reference),
                None => cells.len() as i64,
            };
            if column < cells.len() as i64 || column > 1024 {
                column = cells.len() as i64; // malformed/absurd refs: just append
            }
            while (cells.len() as i64) < column {
                cells.push(String::new());
            }
            cells.push(cell_text(attrs, inner, shared_strings));
        }

        let line = cells.join("\t").trim_end_matches('\t').to_string();
        used += line.len() + 1;
        lines.push(line);
        if used > char_budget {
            break;
        }
    }

    lines.join("\n")
}

/// Minimal WordprocessingML -> plain text: turn structural tags into the right
/// whitespace, drop the rest, and decode XML entities.
pub fn docx_xml_to_text(xml: &str) -> String {
    let text = regex_static!(r"<w:tab\b[^>]*/?>").replace_all(xml, "\t");
    let text = regex_static!(r"<w:(?:br|cr)\b[^>]*/?>").replace_all(&text, "\n");
    let text = text.replace("</w:tc>", "\t");
    let text = regex_static!(r"</w:(?:p|tr)>").replace_all(&text, "\n");
    let text = regex_static!(r"<[^>]+>").replace_all(&text, "");

    decode_xml_entities(&text)
}

pub fn decode_xml_entities(value: &str) -> String {
    let text = value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'");
    let text = regex_static!(r"&#(\d+);").replace_all(&text, |captures: &Captures| {
        captures[1]
            .parse::<u32>()
            .ok()
            .and_then(char::from_u32)
            .map(String::from)
            .unwrap_or_else(|| captures[0].to_string())
    });
    let text = regex_static!(r"&#x([0-9a-fA-F]+);").replace_all(&text, |captures: &Captures| {
        u32::from_str_radix(&captures[1], 16)
            .ok()
            .and_then(char::from_u32)
            .map(String::from)
            .unwrap_or_else(|| captures[0].to_string())
    });
    text.replace("&amp;", "&")
}

// Synthetic fixtures cover text extraction and archive limits.
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn decodes_entities_in_js_order() {
        assert_eq!(decode_xml_entities("&amp;lt;"), "&lt;");
        assert_eq!(decode_xml_entities("&lt;tag&gt;"), "<tag>");
        assert_eq!(decode_xml_entities("&#65;&#x42;"), "AB");
        assert_eq!(
            decode_xml_entities("&quot;q&quot; &apos;s&apos;"),
            "\"q\" 's'"
        );
        // Invalid code points keep the raw escape instead of throwing.
        assert_eq!(decode_xml_entities("&#1114112;"), "&#1114112;");
    }

    #[test]
    fn docx_structural_tags_become_whitespace() {
        let xml = "<w:p><w:r><w:t>Booking:</w:t></w:r><w:r><w:tab/><w:t>124</w:t></w:r></w:p>\
<w:p><w:r><w:t>a</w:t><w:br/><w:t>b</w:t><w:cr/><w:t>c</w:t></w:r></w:p>\
<w:tr><w:tc><w:p><w:t>k</w:t></w:p></w:tc><w:tc><w:p><w:t>v</w:t></w:p></w:tc></w:tr>";
        assert_eq!(
            docx_xml_to_text(xml),
            "Booking:\t124\na\nb\nc\nk\n\tv\n\t\n"
        );
    }

    #[test]
    fn xlsx_cells_pad_to_their_column() {
        let sheet = r#"<worksheet><sheetData>
<row r="1"><c r="A1" t="inlineStr"><is><t>a</t></is></c><c r="C1" t="inlineStr"><is><t>c</t></is></c></row>
<row r="2"><c r="A2"><v>1.5</v></c><c r="B2" t="b"><v>1</v></c><c/></row>
</sheetData></worksheet>"#;
        assert_eq!(
            sheet_xml_to_text(sheet, &[], MAX_DOCUMENT_CHARS),
            "a\t\tc\n1.5\tTRUE"
        );
    }

    #[test]
    fn xlsx_shared_strings_keep_index_alignment() {
        let xml = r#"<sst><si><t>plain</t></si><si/><si><r><t>ri</t></r><r><t>ch</t></r><rPh sb="0" eb="2"><t>dup</t></rPh></si></sst>"#;
        let mut entries = std::collections::HashMap::new();
        entries.insert("xl/sharedStrings.xml".to_string(), xml.as_bytes().to_vec());
        assert_eq!(parse_shared_strings(&entries), vec!["plain", "", "rich"]);
    }

    #[test]
    fn extracts_docx_from_zip() {
        let mut buffer = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(&mut buffer);
        let options: zip::write::SimpleFileOptions = Default::default();
        writer.start_file("word/document.xml", options).unwrap();
        writer
            .write_all(b"<w:p><w:t>Hello &amp; goodbye</w:t></w:p>")
            .unwrap();
        writer.finish().unwrap();
        let bytes = buffer.into_inner();

        assert_eq!(extract_docx(&bytes).unwrap(), "Hello & goodbye\n");
        assert_eq!(
            extract_docx(b"not a zip").unwrap_err(),
            TextError::InvalidArchive
        );
    }

    #[test]
    fn unzip_budgets_count_inflated_bytes_not_declared_ones() {
        let mut buffer = std::io::Cursor::new(Vec::new());
        let mut writer = zip::ZipWriter::new(&mut buffer);
        let options: zip::write::SimpleFileOptions = Default::default();
        for index in 0..4 {
            writer.start_file(format!("entry{index}"), options).unwrap();
            writer.write_all(&[b'x'; 100]).unwrap();
        }
        writer.finish().unwrap();
        let bytes = buffer.into_inner();

        // 250 bytes of budget holds two 100-byte entries; the rest is dropped
        // however small the archive claims they are.
        let kept = unzip_entries_within(&bytes, |_| true, 1000, 250).unwrap();
        assert_eq!(kept.len(), 2);
        assert!(kept.values().all(|data| data.len() == 100));

        // A single entry that inflates past the per-entry cap is dropped
        // whole, not truncated into the parser.
        let none = unzip_entries_within(&bytes, |_| true, 50, 1000).unwrap();
        assert!(none.is_empty());
    }

    #[test]
    fn truncates_long_documents() {
        let text = "x".repeat(MAX_DOCUMENT_CHARS + 10);
        let truncated = truncate_document_text(text);
        assert!(truncated.ends_with("\n[Document text truncated for extraction]"));
        assert!(truncated.len() <= MAX_DOCUMENT_CHARS + 42);
    }
}
