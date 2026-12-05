// Container pairing and field comparison.
//
// Two levels: documents hold containers, containers hold fields. Containers are
// paired across documents on their *normalized container number*, never on
// position — the two documents may list the same containers in different
// orders, and pairing by index compares unrelated rows.
//
// Every field declares its own comparison strategy (see FIELD_STRATEGY), so
// "same value, different formatting" (dates, delimiters, thousands separators,
// batch ordering) reads as a match while genuine differences stand out. All of
// it is deterministic and unit-testable: no model in the loop.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use fancy_regex::Regex;
use serde::Serialize;

use crate::{field_label, Container, Document, DocumentKind, CONTAINER_FIELDS};

macro_rules! regex {
    ($pattern:expr) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).unwrap());
        &*RE
    }};
}

// ---------------------------------------------------------------- discrepancy

/// The verdict for one field of one container.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum DiscrepancyKind {
    /// Equal once the field's normalization is applied.
    Match,
    /// Both sides carry a value and they genuinely differ.
    Mismatch,
    /// Both sides carry a value; one contains the other
    /// ("SAMPLE CARGO" vs "SAMPLE CARGO IN 50KGS BAGS").
    PartialMatch,
    /// Absent from document A, present in B — and A's kind does carry it.
    MissingInA,
    /// Present in A, absent from document B — and B's kind does carry it.
    MissingInB,
    /// The field is legitimately absent from this document type, so its absence
    /// is not a finding. Excluded from the mismatch count.
    NotApplicable,
}

impl DiscrepancyKind {
    /// Whether this verdict counts toward a container's mismatch count.
    ///
    /// `PartialMatch` does not: one value containing the other is how the two
    /// document types legitimately differ (the certificate prints a longer
    /// commodity description). It is still surfaced in the UI.
    pub fn is_discrepancy(self) -> bool {
        matches!(
            self,
            DiscrepancyKind::Mismatch | DiscrepancyKind::MissingInA | DiscrepancyKind::MissingInB
        )
    }
}

// --------------------------------------------------------------- normalizers

/// Strip a value to alphanumerics and uppercase it. Container numbers are
/// 4 letters + 7 digits, but documents print them with spaces and hyphens:
/// "TEST 0000005", "test-0000005" and "TEST0000005" all key the same.
pub fn normalize_container(value: &str) -> String {
    value
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .flat_map(char::to_uppercase)
        .collect()
}

/// Trim, collapse internal whitespace, case-fold.
pub fn normalize_text(value: &str) -> String {
    regex!(r"\s+").replace_all(value.trim(), " ").to_lowercase()
}

// ------------------------------------------------------------------ numbers

/// Parse a printed quantity: thousands separators and a trailing unit word are
/// formatting, not data. "27,000", "27000", "27 000 kg" all parse to 27000.
fn parse_number(value: &str) -> Option<f64> {
    let text = normalize_text(value);
    let captures = regex!(r"^([0-9][0-9,. ]*?)\s*(kgs?|kilograms?|t|mt|tonnes?|bags?)?$")
        .captures(&text)
        .ok()??;
    let digits: String = captures
        .get(1)?
        .as_str()
        .chars()
        .filter(|c| !matches!(c, ',' | ' '))
        .collect();
    // A lone trailing dot ("27000.") or a decimal point both parse fine.
    digits.trim_end_matches('.').parse().ok()
}

fn approx_eq(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * a.abs().max(b.abs()).max(1.0)
}

// -------------------------------------------------------------------- dates

/// Parse a printed date to (year, month, day).
///
/// All-numeric forms are read DAY-FIRST ("17.06.2026" is 17 June 2026). This
/// domain prints European order — "17-Jun-26" on the other side of the same
/// row fixes 17 as the day and 06 as the month. A US month-first reading would
/// silently mis-parse every ambiguous date (e.g. "05.06.2026").
///
/// Impossible dates are rejected rather than rolled over, so "31.04.2026" is
/// not silently read as 1 May.
pub fn parse_date(value: &str) -> Option<(i64, i64, i64)> {
    let text = normalize_text(value);

    // ISO, year first: 2026-06-17
    if let Ok(Some(captures)) = regex!(r"^(\d{4})-(\d{1,2})-(\d{1,2})$").captures(&text) {
        return checked(
            captures[1].parse().ok()?,
            captures[2].parse().ok()?,
            captures[3].parse().ok()?,
        );
    }

    // All numeric, day first: 17.06.2026 / 17-06-2026 / 17/06/26
    if let Ok(Some(captures)) = regex!(r"^(\d{1,2})[./-](\d{1,2})[./-](\d{2,4})$").captures(&text) {
        return checked(
            expand_year(&captures[3])?,
            captures[2].parse().ok()?,
            captures[1].parse().ok()?,
        );
    }

    // Day then month name: 17-Jun-26 / 17 June 2026 / 17.jun.26
    if let Ok(Some(captures)) =
        regex!(r"^(\d{1,2})[ ./-]([a-z]{3,9})\.?[ ./-](\d{2,4})$").captures(&text)
    {
        return checked(
            expand_year(&captures[3])?,
            month_from_name(&captures[2])?,
            captures[1].parse().ok()?,
        );
    }

    // Month name then day: Jun 17, 2026 / june 17 2026
    if let Ok(Some(captures)) =
        regex!(r"^([a-z]{3,9})\.?[ ./-](\d{1,2}),?[ ./-](\d{2,4})$").captures(&text)
    {
        return checked(
            expand_year(&captures[3])?,
            month_from_name(&captures[1])?,
            captures[2].parse().ok()?,
        );
    }

    None
}

// Two-digit years are this century: shipping documents are not dated 1926.
fn expand_year(text: &str) -> Option<i64> {
    let year: i64 = text.parse().ok()?;
    Some(if text.len() == 2 { 2000 + year } else { year })
}

// Month names match on any prefix of at least three characters ("jun", "june").
fn month_from_name(word: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    if word.len() < 3 {
        return None;
    }
    MONTHS
        .iter()
        .position(|month| month.starts_with(word))
        .map(|index| index as i64 + 1)
}

fn checked(year: i64, month: i64, day: i64) -> Option<(i64, i64, i64)> {
    if !(1..=12).contains(&month) || day < 1 {
        return None;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days_in_month = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    if day > days_in_month[(month - 1) as usize] {
        return None;
    }
    Some((year, month, day))
}

// ------------------------------------------------------------------ batches

/// Canonical form for one batch / lot number: letter code + ddmmyy.
///
/// The two documents print the same batch differently — "LOTC14.05.26" and
/// "LOTC140526" are one batch. Strip the separators and re-emit a fixed shape so
/// they collapse. Anything that doesn't fit the code+date shape falls back to
/// its alphanumeric form rather than being dropped.
pub fn normalize_batch(value: &str) -> String {
    let stripped = normalize_container(value); // alphanumerics, uppercased
    let code: String = stripped
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect();
    let digits: String = stripped[code.len()..]
        .chars()
        .filter(char::is_ascii_digit)
        .collect();

    if code.is_empty() {
        return stripped;
    }
    match digits.len() {
        // ddmmyy
        6 => format!("{code}{digits}"),
        // ddmmyyyy — drop the century so it agrees with the two-digit form.
        8 => format!("{code}{}{}", &digits[0..4], &digits[6..8]),
        _ => stripped,
    }
}

/// Split a printed batch list into canonical batch numbers.
///
/// Documents use different separators ("/" vs ";") and one of them leaves a
/// trailing separator, so empty elements are discarded.
pub fn split_batches(value: &str) -> Vec<String> {
    value
        .split(['/', ';', ',', '\n'])
        .map(str::trim)
        .filter(|element| !element.is_empty())
        .map(normalize_batch)
        .filter(|element| !element.is_empty())
        .collect()
}

// ------------------------------------------------------------------ strategy

/// How one field decides whether two printed values agree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldCompare {
    /// Case- and whitespace-insensitive equality.
    Text,
    /// Alphanumerics only, uppercased. For identifiers printed with spaces or
    /// hyphens: container numbers, seals, SGS numbers.
    Identifier,
    /// Numeric magnitude, ignoring thousands separators and unit words.
    Number,
    /// Parse both sides to a calendar date and compare chronologically. Never
    /// compares dates as strings.
    Date,
    /// Split on the document's separators and compare as an unordered SET.
    /// Order does not matter; a value on only one side is reported.
    BatchSet,
    /// Equal, or one value contains the other -> PartialMatch.
    Substring,
}

fn strategy(field: &str) -> FieldCompare {
    match field {
        "containerNumber" | "sealNumber" | "sgsNumber" => FieldCompare::Identifier,
        "sequence" | "bags" | "netMass" | "grossMass" | "containerTare" | "vgm" => {
            FieldCompare::Number
        }
        "packingDate" => FieldCompare::Date,
        "batchNumbers" => FieldCompare::BatchSet,
        "commodity" => FieldCompare::Substring,
        _ => FieldCompare::Text,
    }
}

// Compare two present values under a strategy. Set-valued fields also report
// which elements sat on only one side.
fn compare_values(
    strategy: FieldCompare,
    a: &str,
    b: &str,
) -> (DiscrepancyKind, Vec<String>, Vec<String>) {
    let plain = |kind| (kind, Vec::new(), Vec::new());

    match strategy {
        FieldCompare::Text => plain(if normalize_text(a) == normalize_text(b) {
            DiscrepancyKind::Match
        } else {
            DiscrepancyKind::Mismatch
        }),

        FieldCompare::Identifier => plain(if normalize_container(a) == normalize_container(b) {
            DiscrepancyKind::Match
        } else {
            DiscrepancyKind::Mismatch
        }),

        FieldCompare::Number => {
            // Values that don't parse as numbers still deserve a verdict, so
            // fall back to text rather than reporting a false mismatch.
            match (parse_number(a), parse_number(b)) {
                (Some(x), Some(y)) => plain(if approx_eq(x, y) {
                    DiscrepancyKind::Match
                } else {
                    DiscrepancyKind::Mismatch
                }),
                _ => compare_values(FieldCompare::Text, a, b),
            }
        }

        FieldCompare::Date => match (parse_date(a), parse_date(b)) {
            (Some(x), Some(y)) => plain(if x == y {
                DiscrepancyKind::Match
            } else {
                DiscrepancyKind::Mismatch
            }),
            // An unparseable date is not evidence of a mismatch; compare the
            // printed text so identical strings still agree.
            _ => compare_values(FieldCompare::Text, a, b),
        },

        FieldCompare::BatchSet => {
            let set_a: BTreeSet<String> = split_batches(a).into_iter().collect();
            let set_b: BTreeSet<String> = split_batches(b).into_iter().collect();
            let only_a: Vec<String> = set_a.difference(&set_b).cloned().collect();
            let only_b: Vec<String> = set_b.difference(&set_a).cloned().collect();
            let kind = if only_a.is_empty() && only_b.is_empty() {
                DiscrepancyKind::Match
            } else {
                DiscrepancyKind::Mismatch
            };
            (kind, only_a, only_b)
        }

        FieldCompare::Substring => {
            let (x, y) = (normalize_text(a), normalize_text(b));
            plain(if x == y {
                DiscrepancyKind::Match
            } else if !x.is_empty() && !y.is_empty() && (x.contains(&y) || y.contains(&x)) {
                DiscrepancyKind::PartialMatch
            } else {
                DiscrepancyKind::Mismatch
            })
        }
    }
}

// ---------------------------------------------------------------- field diff

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct FieldDiff {
    pub field: &'static str,
    pub label: &'static str,
    /// Raw printed values, kept for display.
    pub a: Option<String>,
    pub b: Option<String>,
    pub kind: DiscrepancyKind,
    /// Set-valued fields: canonical elements present on only one side. The
    /// count difference is a real finding, so it is reported rather than
    /// collapsed into a bare match/no-match.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub only_in_a: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub only_in_b: Vec<String>,
}

fn blank_to_none(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|text| !text.is_empty())
}

/// Compare one field across a paired container. `kind_a` / `kind_b` decide
/// whether an absent value is a finding or simply not carried by that document.
fn compare_field(
    field: &'static str,
    a: Option<&str>,
    b: Option<&str>,
    kind_a: DocumentKind,
    kind_b: DocumentKind,
) -> FieldDiff {
    let (a, b) = (blank_to_none(a), blank_to_none(b));

    let (kind, only_in_a, only_in_b) = match (a, b) {
        (Some(left), Some(right)) => compare_values(strategy(field), left, right),
        // Absent from a document that never carries this field is not a
        // finding — the certificate simply has no VGM column.
        (Some(_), None) if !kind_b.carries(field) => {
            (DiscrepancyKind::NotApplicable, Vec::new(), Vec::new())
        }
        (None, Some(_)) if !kind_a.carries(field) => {
            (DiscrepancyKind::NotApplicable, Vec::new(), Vec::new())
        }
        (Some(_), None) => (DiscrepancyKind::MissingInB, Vec::new(), Vec::new()),
        (None, Some(_)) => (DiscrepancyKind::MissingInA, Vec::new(), Vec::new()),
        // Neither document prints it: nothing to report either way.
        (None, None) => (DiscrepancyKind::NotApplicable, Vec::new(), Vec::new()),
    };

    FieldDiff {
        field,
        label: field_label(field),
        a: a.map(str::to_string),
        b: b.map(str::to_string),
        kind,
        only_in_a,
        only_in_b,
    }
}

// ------------------------------------------------------------ container diff

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ContainerDiff {
    /// The container number as printed (preferring document A's spelling).
    pub container_id: String,
    /// Match when every field agrees; MissingInA / MissingInB when the
    /// container has no counterpart at all; otherwise Mismatch.
    pub kind: DiscrepancyKind,
    pub fields: Vec<FieldDiff>,
    pub mismatch_count: usize,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct DocumentDiff {
    pub containers: Vec<ContainerDiff>,
    /// Distinct containers seen across both documents.
    pub total_containers: usize,
    /// Containers present in both, with no field discrepancies.
    pub matched_containers: usize,
    /// Containers listed in A but absent from B, and vice versa.
    pub only_in_a: usize,
    pub only_in_b: usize,
    /// Containers whose number could not be read, so they could not be paired.
    pub unkeyed: usize,
}

impl DocumentDiff {
    /// "17 of 20 containers match"
    pub fn summary(&self) -> String {
        format!(
            "{} of {} containers match",
            self.matched_containers, self.total_containers
        )
    }
}

fn build_container_diff(
    container_id: String,
    a: Option<&Container>,
    b: Option<&Container>,
    kind_a: DocumentKind,
    kind_b: DocumentKind,
) -> ContainerDiff {
    let fields: Vec<FieldDiff> = CONTAINER_FIELDS
        .iter()
        .map(|field| {
            compare_field(
                field,
                a.and_then(|container| container.get(field)),
                b.and_then(|container| container.get(field)),
                kind_a,
                kind_b,
            )
        })
        .collect();

    let mismatch_count = fields
        .iter()
        .filter(|diff| diff.kind.is_discrepancy())
        .count();

    // A container missing from one side entirely is a container-level finding,
    // not a pile of per-field ones.
    let kind = match (a, b) {
        (Some(_), None) => DiscrepancyKind::MissingInB,
        (None, Some(_)) => DiscrepancyKind::MissingInA,
        _ if mismatch_count > 0 => DiscrepancyKind::Mismatch,
        _ => DiscrepancyKind::Match,
    };

    ContainerDiff {
        container_id,
        kind,
        fields,
        mismatch_count,
    }
}

/// Pair every container across two documents on its normalized container
/// number and compare them field by field.
///
/// Ordering of the output: document A's order first (so it reads like the
/// packing list), then any container only document B lists.
pub fn compare_documents(a: &Document, b: &Document) -> DocumentDiff {
    // BTreeMap keeps the pairing deterministic when a document repeats a key.
    let index_of = |document: &Document| -> BTreeMap<String, usize> {
        let mut map = BTreeMap::new();
        for (index, container) in document.containers.iter().enumerate() {
            if let Some(key) = container.key() {
                map.entry(key).or_insert(index);
            }
        }
        map
    };
    let a_index = index_of(a);
    let b_index = index_of(b);

    let mut containers = Vec::new();
    let mut only_in_a = 0;
    let mut only_in_b = 0;
    let mut unkeyed = 0;

    // Document A's containers, in printed order.
    for container in &a.containers {
        let Some(key) = container.key() else {
            unkeyed += 1;
            continue;
        };
        let counterpart = b_index.get(&key).map(|index| &b.containers[*index]);
        if counterpart.is_none() {
            only_in_a += 1;
        }
        let id = container
            .container_number()
            .unwrap_or(&key)
            .trim()
            .to_string();
        containers.push(build_container_diff(
            id,
            Some(container),
            counterpart,
            a.kind,
            b.kind,
        ));
    }

    // Containers only document B lists.
    for container in &b.containers {
        let Some(key) = container.key() else {
            unkeyed += 1;
            continue;
        };
        if a_index.contains_key(&key) {
            continue;
        }
        only_in_b += 1;
        let id = container
            .container_number()
            .unwrap_or(&key)
            .trim()
            .to_string();
        containers.push(build_container_diff(
            id,
            None,
            Some(container),
            a.kind,
            b.kind,
        ));
    }

    let matched_containers = containers
        .iter()
        .filter(|diff| diff.kind == DiscrepancyKind::Match)
        .count();

    DocumentDiff {
        total_containers: containers.len(),
        matched_containers,
        only_in_a,
        only_in_b,
        unkeyed,
        containers,
    }
}

/// Pairing rules for files, not containers: equal counts pair index-by-index; a
/// single file on one side fans out against every file on the other.
pub fn build_pair_indexes(
    left_count: usize,
    right_count: usize,
) -> Result<Vec<(usize, usize)>, &'static str> {
    if left_count == 0 || right_count == 0 {
        return Err("Choose files on both sides before comparing.");
    }
    if left_count == right_count {
        return Ok((0..left_count).map(|i| (i, i)).collect());
    }
    if left_count == 1 {
        return Ok((0..right_count).map(|i| (0, i)).collect());
    }
    if right_count == 1 {
        return Ok((0..left_count).map(|i| (i, 0)).collect());
    }
    Err("Upload the same number of files on both sides, or use one file on one side for batch comparison.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(pairs: &[(&str, &str)]) -> Container {
        let mut container = Container::default();
        for (field, value) in pairs {
            container.set(field, *value);
        }
        container
    }

    fn packing_list(containers: Vec<Container>) -> Document {
        Document::new(DocumentKind::PackingList, containers)
    }

    fn certificate(containers: Vec<Container>) -> Document {
        Document::new(DocumentKind::CertificateOfPacking, containers)
    }

    fn field<'a>(diff: &'a ContainerDiff, name: &str) -> &'a FieldDiff {
        diff.fields.iter().find(|f| f.field == name).unwrap()
    }

    // ------------------------------------------------ container normalization

    #[test]
    fn container_numbers_normalize_across_spacing_and_case() {
        let canonical = normalize_container("TEST0000005");
        assert_eq!(normalize_container("TEST 0000005"), canonical);
        assert_eq!(normalize_container("test-0000005"), canonical);
        assert_eq!(normalize_container("TEST-000 0005"), canonical);
        assert_eq!(canonical, "TEST0000005");
    }

    #[test]
    fn different_containers_do_not_normalize_together() {
        assert_ne!(
            normalize_container("TEST0000005"),
            normalize_container("DEMO 000000-1"),
        );
    }

    // ------------------------------------------------------------ date parsing

    #[test]
    fn dates_are_equivalent_across_formats() {
        let expected = Some((2026, 6, 17));
        assert_eq!(parse_date("17.06.2026"), expected);
        assert_eq!(parse_date("17-Jun-26"), expected);
        assert_eq!(parse_date("17/06/2026"), expected);
        assert_eq!(parse_date("2026-06-17"), expected);
        assert_eq!(parse_date("17 June 2026"), expected);
        assert_eq!(parse_date("Jun 17, 2026"), expected);
    }

    #[test]
    fn numeric_dates_read_day_first() {
        // 05.06.2026 is 5 June, not 6 May. A US month-first reading would
        // silently mis-parse every ambiguous date in this domain.
        assert_eq!(parse_date("05.06.2026"), Some((2026, 6, 5)));
        assert_eq!(parse_date("05-Jun-26"), Some((2026, 6, 5)));
    }

    #[test]
    fn impossible_dates_are_rejected_not_rolled_over() {
        assert_eq!(parse_date("31.04.2026"), None);
        assert_eq!(parse_date("29.02.2027"), None);
        assert_eq!(parse_date("29.02.2028"), Some((2028, 2, 29)));
        assert_eq!(parse_date("17.13.2026"), None);
    }

    #[test]
    fn date_field_matches_across_formats() {
        let a = packing_list(vec![container(&[
            ("containerNumber", "TEST0000005"),
            ("packingDate", "17.06.2026"),
        ])]);
        let b = certificate(vec![container(&[
            ("containerNumber", "TEST0000005"),
            ("packingDate", "17-Jun-26"),
        ])]);
        let diff = compare_documents(&a, &b);
        assert_eq!(
            field(&diff.containers[0], "packingDate").kind,
            DiscrepancyKind::Match
        );
    }

    // ----------------------------------------------------------- batch sets

    #[test]
    fn batches_canonicalize_across_date_formats() {
        assert_eq!(normalize_batch("LOTC14.05.26"), "LOTC140526");
        assert_eq!(normalize_batch("LOTC140526"), "LOTC140526");
        assert_eq!(normalize_batch("lotc-14-05-26"), "LOTC140526");
        // Four-digit year collapses to the two-digit form.
        assert_eq!(normalize_batch("LOTC14.05.2026"), "LOTC140526");
    }

    #[test]
    fn batch_sets_ignore_order_and_delimiter() {
        let a = packing_list(vec![container(&[
            ("containerNumber", "TEST0000005"),
            ("batchNumbers", "LOTC14.05.26/LOTA16.05.26/LOTA09.05.26"),
        ])]);
        let b = certificate(vec![container(&[
            ("containerNumber", "TEST0000005"),
            ("batchNumbers", "LOTA090526;LOTC140526;LOTA160526;"),
        ])]);
        let diff = compare_documents(&a, &b);
        let batches = field(&diff.containers[0], "batchNumbers");
        assert_eq!(batches.kind, DiscrepancyKind::Match);
        assert!(batches.only_in_a.is_empty());
        assert!(batches.only_in_b.is_empty());
    }

    #[test]
    fn batch_count_difference_reports_the_unmatched_batch() {
        // Six batches vs seven: the extra one is a real finding.
        let a = packing_list(vec![container(&[
            ("containerNumber", "TEST0000005"),
            (
                "batchNumbers",
                "LOTC14.05.26/LOTA16.05.26/LOTA09.05.26/LOTA10.05.26/LOTA17.05.26/LOTB14.05.26",
            ),
        ])]);
        let b = certificate(vec![container(&[
            ("containerNumber", "TEST0000005"),
            (
                "batchNumbers",
                "LOTA170526;LOTB140526;LOTC140526;LOTA100526;LOTA160526;LOTA090526;LOTC160526;",
            ),
        ])]);
        let diff = compare_documents(&a, &b);
        let batches = field(&diff.containers[0], "batchNumbers");

        assert_eq!(batches.kind, DiscrepancyKind::Mismatch);
        assert!(batches.only_in_a.is_empty());
        assert_eq!(batches.only_in_b, vec!["LOTC160526"]);
        // A real finding: it counts.
        assert_eq!(diff.containers[0].mismatch_count, 1);
    }

    #[test]
    fn trailing_delimiter_does_not_invent_an_empty_batch() {
        assert_eq!(
            split_batches("LOTA170526;LOTB140526;"),
            vec!["LOTA170526", "LOTB140526"]
        );
        assert_eq!(split_batches("LOTC14.05.26/"), vec!["LOTC140526"]);
    }

    // ------------------------------------------------------ missing vs mismatch

    #[test]
    fn fields_the_certificate_never_carries_are_not_applicable() {
        let a = packing_list(vec![container(&[
            ("containerNumber", "TEST0000005"),
            ("grossMass", "27,086"),
            ("containerTare", "2,100"),
            ("vgm", "29,186"),
            ("containerStatus", "FULL"),
        ])]);
        let b = certificate(vec![container(&[("containerNumber", "TEST0000005")])]);
        let diff = compare_documents(&a, &b);
        let only = &diff.containers[0];

        for name in ["grossMass", "containerTare", "vgm", "containerStatus"] {
            assert_eq!(
                field(only, name).kind,
                DiscrepancyKind::NotApplicable,
                "{name} should be NotApplicable, not a mismatch",
            );
        }
        // Absent is not a mismatch: the container still matches.
        assert_eq!(only.mismatch_count, 0);
        assert_eq!(only.kind, DiscrepancyKind::Match);
        assert_eq!(diff.summary(), "1 of 1 containers match");
    }

    #[test]
    fn a_field_both_documents_carry_is_missing_not_not_applicable() {
        // Seal number is absent from the certificate here, but a certificate
        // does carry seals — so this is a genuine MissingInB.
        let a = packing_list(vec![container(&[
            ("containerNumber", "TEST0000005"),
            ("sealNumber", "SEAL0001"),
        ])]);
        let b = certificate(vec![container(&[("containerNumber", "TEST0000005")])]);
        let diff = compare_documents(&a, &b);

        assert_eq!(
            field(&diff.containers[0], "sealNumber").kind,
            DiscrepancyKind::MissingInB,
        );
        assert_eq!(diff.containers[0].mismatch_count, 1);
    }

    #[test]
    fn commodity_containment_is_a_partial_match_not_a_mismatch() {
        let a = packing_list(vec![container(&[
            ("containerNumber", "TEST0000005"),
            ("commodity", "SAMPLE CARGO"),
        ])]);
        let b = certificate(vec![container(&[
            ("containerNumber", "TEST0000005"),
            ("commodity", "SAMPLE CARGO IN 50KGS BAGS"),
        ])]);
        let diff = compare_documents(&a, &b);

        assert_eq!(
            field(&diff.containers[0], "commodity").kind,
            DiscrepancyKind::PartialMatch,
        );
        // A partial match is surfaced but is not a discrepancy.
        assert_eq!(diff.containers[0].mismatch_count, 0);
        assert_eq!(diff.matched_containers, 1);
    }

    #[test]
    fn unrelated_commodities_still_mismatch() {
        let (kind, ..) = compare_values(FieldCompare::Substring, "sample cargo", "other goods");
        assert_eq!(kind, DiscrepancyKind::Mismatch);
    }

    // ---------------------------------------------------------------- numbers

    #[test]
    fn thousands_separators_are_formatting_not_data() {
        let a = packing_list(vec![container(&[
            ("containerNumber", "TEST0000005"),
            ("netMass", "27,000"),
            ("bags", "540"),
        ])]);
        let b = certificate(vec![container(&[
            ("containerNumber", "TEST0000005"),
            ("netMass", "27000 kg"),
            ("bags", "540 bags"),
        ])]);
        let diff = compare_documents(&a, &b);
        assert_eq!(
            field(&diff.containers[0], "netMass").kind,
            DiscrepancyKind::Match
        );
        assert_eq!(
            field(&diff.containers[0], "bags").kind,
            DiscrepancyKind::Match
        );
    }

    #[test]
    fn genuinely_different_numbers_mismatch() {
        let a = packing_list(vec![container(&[
            ("containerNumber", "TEST0000005"),
            ("netMass", "27,000"),
        ])]);
        let b = certificate(vec![container(&[
            ("containerNumber", "TEST0000005"),
            ("netMass", "26,000"),
        ])]);
        let diff = compare_documents(&a, &b);
        assert_eq!(
            field(&diff.containers[0], "netMass").kind,
            DiscrepancyKind::Mismatch
        );
    }

    // -------------------------------------------------------------- pairing

    #[test]
    fn twenty_containers_in_twenty_compared_out() {
        let build = |kind| {
            let containers = (0..20)
                .map(|i| container(&[("containerNumber", &format!("TEST000000{i:02}"))]))
                .collect();
            Document::new(kind, containers)
        };
        let diff = compare_documents(
            &build(DocumentKind::PackingList),
            &build(DocumentKind::CertificateOfPacking),
        );

        assert_eq!(diff.containers.len(), 20);
        assert_eq!(diff.total_containers, 20);
        assert_eq!(diff.matched_containers, 20);
        assert_eq!(diff.summary(), "20 of 20 containers match");
    }

    #[test]
    fn containers_in_different_order_still_pair_correctly() {
        // Same three containers, reversed, with per-container values that would
        // cross-contaminate under positional comparison.
        let a = packing_list(vec![
            container(&[("containerNumber", "TEST0000005"), ("bags", "540")]),
            container(&[("containerNumber", "DEMO0000001"), ("bags", "560")]),
            container(&[("containerNumber", "MOCK0000001"), ("bags", "580")]),
        ]);
        let b = certificate(vec![
            container(&[("containerNumber", "MOCK 0000001"), ("bags", "580")]),
            container(&[("containerNumber", "demo-0000001"), ("bags", "560")]),
            container(&[("containerNumber", "TEST 0000005"), ("bags", "540")]),
        ]);
        let diff = compare_documents(&a, &b);

        assert_eq!(diff.matched_containers, 3);
        assert_eq!(diff.only_in_a, 0);
        assert_eq!(diff.only_in_b, 0);
        // Output follows document A's order.
        let ids: Vec<&str> = diff
            .containers
            .iter()
            .map(|c| c.container_id.as_str())
            .collect();
        assert_eq!(ids, vec!["TEST0000005", "DEMO0000001", "MOCK0000001"]);
    }

    #[test]
    fn container_missing_from_b_is_a_container_level_finding() {
        let a = packing_list(vec![
            container(&[("containerNumber", "TEST0000005"), ("bags", "540")]),
            container(&[("containerNumber", "DEMO0000001"), ("bags", "560")]),
        ]);
        let b = certificate(vec![container(&[
            ("containerNumber", "TEST0000005"),
            ("bags", "540"),
        ])]);
        let diff = compare_documents(&a, &b);

        assert_eq!(diff.containers.len(), 2);
        assert_eq!(diff.containers[1].kind, DiscrepancyKind::MissingInB);
        assert_eq!(diff.only_in_a, 1);
        assert_eq!(diff.matched_containers, 1);
        assert_eq!(diff.summary(), "1 of 2 containers match");
    }

    #[test]
    fn container_only_in_b_is_reported_after_document_a() {
        let a = packing_list(vec![container(&[("containerNumber", "TEST0000005")])]);
        let b = certificate(vec![
            container(&[("containerNumber", "TEST0000005")]),
            container(&[("containerNumber", "MOCK0000001")]),
        ]);
        let diff = compare_documents(&a, &b);

        assert_eq!(diff.containers.len(), 2);
        assert_eq!(diff.containers[1].container_id, "MOCK0000001");
        assert_eq!(diff.containers[1].kind, DiscrepancyKind::MissingInA);
        assert_eq!(diff.only_in_b, 1);
    }

    #[test]
    fn seventeen_of_twenty_containers_match() {
        let a = packing_list(
            (0..20)
                .map(|i| {
                    container(&[
                        ("containerNumber", &format!("TEST000000{i:02}")),
                        ("bags", "540"),
                    ])
                })
                .collect(),
        );
        // Three containers disagree on bags.
        let b = certificate(
            (0..20)
                .map(|i| {
                    let bags = if i < 3 { "999" } else { "540" };
                    container(&[
                        ("containerNumber", &format!("TEST000000{i:02}")),
                        ("bags", bags),
                    ])
                })
                .collect(),
        );
        let diff = compare_documents(&a, &b);
        assert_eq!(diff.summary(), "17 of 20 containers match");
    }

    #[test]
    fn a_container_without_a_readable_number_cannot_be_paired() {
        let a = packing_list(vec![
            container(&[("containerNumber", "TEST0000005")]),
            container(&[("bags", "540")]),
        ]);
        let b = certificate(vec![container(&[("containerNumber", "TEST0000005")])]);
        let diff = compare_documents(&a, &b);

        assert_eq!(diff.unkeyed, 1);
        assert_eq!(diff.containers.len(), 1);
        assert_eq!(diff.matched_containers, 1);
    }

    #[test]
    fn a_number_in_the_container_column_is_not_a_container_number() {
        // What a mis-read column looks like downstream: tare weights sitting
        // where container numbers belong. Pairing on them would compare
        // unrelated rows and report a clean match, so they stay unkeyed.
        let a = packing_list(vec![container(&[
            ("containerNumber", "2,100"),
            ("bags", "540"),
        ])]);
        let b = certificate(vec![container(&[
            ("containerNumber", "2100"),
            ("bags", "999"),
        ])]);
        let diff = compare_documents(&a, &b);

        assert_eq!(diff.unkeyed, 2);
        assert!(diff.containers.is_empty());
    }

    #[test]
    fn pairing_rules() {
        assert_eq!(build_pair_indexes(2, 2).unwrap(), vec![(0, 0), (1, 1)]);
        assert_eq!(
            build_pair_indexes(1, 3).unwrap(),
            vec![(0, 0), (0, 1), (0, 2)]
        );
        assert_eq!(
            build_pair_indexes(3, 1).unwrap(),
            vec![(0, 0), (1, 0), (2, 0)]
        );
        assert_eq!(
            build_pair_indexes(0, 1).unwrap_err(),
            "Choose files on both sides before comparing."
        );
        assert!(build_pair_indexes(2, 3).is_err());
    }
}
