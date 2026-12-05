#![doc = include_str!("../README.md")]

pub mod compare;
pub mod text;
pub mod xlsx;

/// The per-container schema. Order here drives the order fields are compared
/// and rendered. A shipping document carries many containers; each container
/// carries these fields.
pub const CONTAINER_FIELDS: [&str; 13] = [
    "sequence",
    "containerNumber",
    "bags",
    "netMass",
    "grossMass",
    "containerTare",
    "vgm",
    "containerStatus",
    "commodity",
    "sealNumber",
    "batchNumbers",
    "packingDate",
    "sgsNumber",
];

pub const FIELD_COUNT: usize = CONTAINER_FIELDS.len();

/// Index of the field a container is keyed on. Pairing across documents uses
/// this field, never position.
pub const CONTAINER_NUMBER_INDEX: usize = 1;

pub fn field_index(field: &str) -> Option<usize> {
    CONTAINER_FIELDS.iter().position(|f| *f == field)
}

/// Human labels for the UI / comparison output.
pub fn field_label(field: &str) -> &'static str {
    match field {
        "sequence" => "Seq",
        "containerNumber" => "Container number",
        "bags" => "Bags",
        "netMass" => "Net mass",
        "grossMass" => "Gross mass",
        "containerTare" => "Container tare",
        "vgm" => "VGM",
        "containerStatus" => "Container status",
        "commodity" => "Commodity",
        "sealNumber" => "Seal number",
        "batchNumbers" => "Batch numbers",
        "packingDate" => "Packing date",
        "sgsNumber" => "SGS number",
        _ => "",
    }
}

pub fn field_description(field: &str) -> &'static str {
    match field {
        "sequence" => "The row / sequence number of this container in the document, if printed.",
        "containerNumber" => {
            "The container number, e.g. \"TEST0000005\" — four letters then seven digits, \
             copied exactly as printed (keep any spaces or hyphens)."
        }
        "bags" => "The number of bags packed in this container, as printed.",
        "netMass" => "The net mass of the cargo in this container, as printed.",
        "grossMass" => "The gross mass of this container, as printed.",
        "containerTare" => "The tare (empty) mass of this container, as printed.",
        "vgm" => "The verified gross mass (VGM) of this container, as printed.",
        "containerStatus" => "The container status, e.g. \"FULL\", as printed.",
        "commodity" => "The commodity / cargo description for this container, as printed.",
        "sealNumber" => {
            "The line / agent seal number applied to this container, as printed — \
             usually letter-prefixed, e.g. \"SEAL0002\". On a certificate this is \
             the \"Agent Seal Number\" column, NOT the SGS number."
        }
        "batchNumbers" => {
            "Every batch / lot number packed in this container, exactly as printed, \
             including the document's own separators."
        }
        "packingDate" => "The packing / stuffing date for this container, exactly as printed.",
        "sgsNumber" => {
            "The SGS inspection / certificate number for this container, as printed — \
             usually 'C'-prefixed, e.g. \"CERT0002\". On a certificate this is the \
             \"SGS Seal Number\" column, NOT the agent seal."
        }
        _ => "",
    }
}

/// One container's fields: every schema field, string-or-null, in schema order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Container(pub [Option<String>; FIELD_COUNT]);

impl Container {
    pub fn get(&self, field: &str) -> Option<&str> {
        self.0[field_index(field)?].as_deref()
    }

    pub fn set(&mut self, field: &str, value: impl Into<String>) {
        if let Some(index) = field_index(field) {
            let value: String = value.into();
            let trimmed = value.trim();
            self.0[index] = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
    }

    /// The raw printed container number, before normalization.
    pub fn container_number(&self) -> Option<&str> {
        self.0[CONTAINER_NUMBER_INDEX].as_deref()
    }

    /// The pairing key: container number stripped to alphanumerics and
    /// uppercased, so "TEST 0000005", "test-0000005" and "TEST0000005" agree.
    /// `None` when the container number is absent — such a row cannot be paired.
    ///
    /// A container number always carries an owner code, so a value with no
    /// letters at all (a mass, a row number) is not one. Such a row is reported
    /// as unkeyed rather than pairing two documents on a weight — a mis-keyed
    /// row looks like a clean comparison of unrelated containers.
    pub fn key(&self) -> Option<String> {
        let key = compare::normalize_container(self.container_number()?);
        if key.is_empty() || !key.chars().any(|character| character.is_ascii_alphabetic()) {
            None
        } else {
            Some(key)
        }
    }
}

// Serializes as an object in schema order, null for absent values.
impl serde::Serialize for Container {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(FIELD_COUNT))?;
        for (field, value) in CONTAINER_FIELDS.iter().zip(self.0.iter()) {
            map.serialize_entry(field, value)?;
        }
        map.end()
    }
}

/// What kind of document a side is. Drives which fields are `NotApplicable`:
/// a Certificate of Packing and Sealing does not carry gross mass, tare, VGM
/// or container status at all, so their absence is not a discrepancy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DocumentKind {
    /// The XLSX packing list: carries every field.
    PackingList,
    /// The PDF Certificate of Packing and Sealing.
    CertificateOfPacking,
    /// Unknown / other: no field is treated as legitimately absent.
    Other,
}

impl DocumentKind {
    /// Whether a document of this kind is expected to carry `field` at all.
    ///
    /// The certificate preset excludes gross mass, tare, VGM and status.
    /// Use `Other` when the input layout needs all fields compared.
    pub fn carries(self, field: &str) -> bool {
        match self {
            DocumentKind::CertificateOfPacking => !matches!(
                field,
                "grossMass" | "containerTare" | "vgm" | "containerStatus"
            ),
            DocumentKind::PackingList | DocumentKind::Other => true,
        }
    }
}

/// One extracted document: its kind, and the containers it lists.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Document {
    pub kind: DocumentKind,
    pub containers: Vec<Container>,
}

impl Document {
    pub fn new(kind: DocumentKind, containers: Vec<Container>) -> Self {
        Self { kind, containers }
    }
}

/// The true format of an uploaded file, decided by its CONTENT, not its name.
///
/// Filenames lie: a packing list exported as XLSX but saved with a `.pdf`
/// extension would otherwise be shipped to the PDF path and read as a corrupt
/// document. Magic bytes don't lie — an XLSX is a Zip carrying `xl/`, a PDF
/// starts with `%PDF`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileFormat {
    Xlsx,
    Pdf,
    /// Neither signature matched: fall back to the filename extension (txt / md
    /// / docx go through text extraction).
    Other,
}

pub fn detect_format(bytes: &[u8]) -> FileFormat {
    if bytes.starts_with(b"%PDF") {
        return FileFormat::Pdf;
    }
    // Every OOXML/Zip file starts with the local-file-header signature "PK\x03\x04".
    // An XLSX workbook always carries an `xl/workbook.xml` entry; a DOCX carries
    // `word/` instead, so keying on `xl/workbook` distinguishes the two.
    if bytes.starts_with(b"PK\x03\x04") && contains(bytes, b"xl/workbook") {
        return FileFormat::Xlsx;
    }
    FileFormat::Other
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    needle.len() <= haystack.len()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

#[cfg(test)]
mod format_tests {
    use super::*;

    #[test]
    fn format_is_read_from_content_not_extension() {
        assert_eq!(detect_format(b"%PDF-1.7\nrest of pdf"), FileFormat::Pdf);

        // A Zip whose entries include xl/workbook.xml is an XLSX, whatever the
        // filename claims — this is the mislabeled-".pdf" packing list.
        let mut xlsx = b"PK\x03\x04".to_vec();
        xlsx.extend_from_slice(b"\x00\x00...xl/workbook.xml...");
        assert_eq!(detect_format(&xlsx), FileFormat::Xlsx);

        // A DOCX is a Zip too, but carries word/ not xl/ — not our XLSX path.
        let mut docx = b"PK\x03\x04".to_vec();
        docx.extend_from_slice(b"\x00\x00...word/document.xml...");
        assert_eq!(detect_format(&docx), FileFormat::Other);

        assert_eq!(detect_format(b"just some text"), FileFormat::Other);
    }
}
