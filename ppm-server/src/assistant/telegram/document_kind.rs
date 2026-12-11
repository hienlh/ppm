//! What a file sent to the bot really is, and the name it is saved under (`telegram-document-kind.ts`). Pure: no disk, no
//! network.
//!
//! Neither the name's extension nor the MIME type Telegram passes on is trusted: both come from the sender's phone. The
//! bytes decide the label the chat is told and the extension the saved copy gets. A "contract.pdf" that is really a
//! Windows program is saved as `contract.pdf.bin` and called a program, so nothing that opens files by extension (a
//! double-click in a file manager, a preview) runs or misreads it.
use icu_normalizer::ComposingNormalizerBorrowed;
use regex::Regex;
use std::sync::LazyLock;

/// The most a bot may download (`getFile` refuses anything larger).
pub const MAX_DOCUMENT_BYTES: u64 = 20 * 1024 * 1024;
pub const DOCUMENT_SIZE_TEXT: &str = "20 MB";

#[derive(Debug, PartialEq, Eq)]
pub struct FileKind {
    /// What the chat is told it is.
    pub label: &'static str,
    /// Extensions a file of this kind may keep; the first is used when its own does not fit.
    pub exts: &'static [&'static str],
    /// Saved with `.bin` after its own extension, so nothing that opens files by name runs it.
    pub quarantine: bool,
}

const fn kind(label: &'static str, exts: &'static [&'static str]) -> FileKind {
    FileKind { label, exts, quarantine: false }
}

pub static PDF: FileKind = kind("PDF document", &["pdf"]);
// Only the macro-free Office extensions: a file saved as `.docm`/`.xlsm` would run its macros.
pub static DOCX: FileKind = kind("Word document", &["docx"]);
pub static XLSX: FileKind = kind("Excel workbook", &["xlsx"]);
pub static PPTX: FileKind = kind("PowerPoint presentation", &["pptx"]);
pub static ODF: FileKind = kind("OpenDocument file", &["odt", "ods", "odp", "odg"]);
pub static EPUB: FileKind = kind("EPUB book", &["epub"]);
pub static ZIP: FileKind = kind("ZIP archive", &["zip"]);
pub static OLE: FileKind = kind("Microsoft Office document (older format)", &["doc", "xls", "ppt", "msg", "vsd"]);
pub static RTF: FileKind = kind("RTF document", &["rtf"]);
pub static PNG: FileKind = kind("PNG image", &["png"]);
pub static JPEG: FileKind = kind("JPEG image", &["jpg", "jpeg"]);
pub static GIF: FileKind = kind("GIF image", &["gif"]);
pub static WEBP: FileKind = kind("WebP image", &["webp"]);
pub static GZIP: FileKind = kind("gzip archive", &["gz", "tgz"]);
pub static SEVEN_Z: FileKind = kind("7-Zip archive", &["7z"]);
pub static RAR: FileKind = kind("RAR archive", &["rar"]);
pub static SQLITE: FileKind = kind("SQLite database", &["db", "sqlite", "sqlite3"]);
/// Kept as data, never under a name that would run it: `.bin` goes after its own extension. A program for some
/// operating system, and an Office file carrying macros (whatever extension it was given).
pub static PROGRAM: FileKind = FileKind { label: "program (not run)", exts: &["bin"], quarantine: true };
pub static MACRO_OFFICE: FileKind = FileKind { label: "Office document with macros (not run)", exts: &["bin"], quarantine: true };
pub static TEXT: FileKind = kind("text file", &["txt"]);
pub static UNKNOWN: FileKind = FileKind { label: "file of unknown type", exts: &["bin"], quarantine: true };

static ALL: [&FileKind; 21] = [
    &PDF, &DOCX, &XLSX, &PPTX, &ODF, &EPUB, &ZIP, &OLE, &RTF, &PNG, &JPEG, &GIF, &WEBP, &GZIP, &SEVEN_Z, &RAR, &SQLITE, &PROGRAM,
    &MACRO_OFFICE, &TEXT, &UNKNOWN,
];

/// A label the chat may be told; anything else claiming to be a label is refused.
pub fn is_file_kind_label(label: &str) -> bool {
    ALL.iter().any(|k| k.label == label)
}

/// The only extensions a text file keeps: formats that open in an editor or a viewer and run nothing. Any other (a
/// script, a web page, a shortcut, a disk image) gets `.txt` after it. An allow-list rather than a list of dangerous
/// extensions, because that list is never complete.
const SAFE_TEXT_EXTS: &[&str] = &[
    "txt", "text", "md", "markdown", "rst", "adoc", "org", "tex", "csv", "tsv", "json", "jsonl", "ndjson", "log", "yaml", "yml",
    "toml", "ini", "cfg", "conf", "env", "properties", "sql", "diff", "patch", "srt", "vtt", "ts", "tsx", "go", "rs", "java", "kt",
    "c", "h", "cpp", "hpp", "cc", "cs", "swift", "dart", "scala", "proto", "graphql", "gql", "css", "scss", "less",
];

fn contains(bytes: &[u8], text: &str) -> bool {
    let needle = text.as_bytes();
    bytes.windows(needle.len()).any(|w| w == needle)
}

fn starts_at(bytes: &[u8], signature: &[u8], at: usize) -> bool {
    bytes.get(at..at + signature.len()) == Some(signature)
}

/// Valid UTF-8 with no NUL and few other control characters: a file a person can read as text.
fn looks_like_text(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    let sample = &bytes[..bytes.len().min(64 * 1024)];
    let mut control = 0usize;
    for &b in sample {
        if b == 0 {
            return false;
        }
        if b < 0x20 && !matches!(b, 0x09 | 0x0a | 0x0d | 0x0c | 0x1b) {
            control += 1;
        }
    }
    if control * 100 > sample.len() {
        return false;
    }
    match std::str::from_utf8(sample) {
        Ok(_) => true,
        // A sample cut mid-character is fine: only its end may be incomplete.
        Err(e) => e.error_len().is_none() && sample.len() < bytes.len(),
    }
}

/// What the bytes are; the name and the sender's MIME type are never asked.
pub fn sniff_file_kind(bytes: &[u8]) -> &'static FileKind {
    let at0 = |s: &[u8]| starts_at(bytes, s, 0);
    if at0(b"%PDF-") {
        return &PDF;
    }
    if at0(&[0x50, 0x4b, 0x03, 0x04]) || at0(&[0x50, 0x4b, 0x05, 0x06]) {
        // A ZIP's entry names are in it as plain text: Office and OpenDocument files say which they are. Macros live in
        // `vbaProject.bin`, whatever extension the file was given.
        return if contains(bytes, "vbaProject.bin") {
            &MACRO_OFFICE
        } else if contains(bytes, "word/document.xml") {
            &DOCX
        } else if contains(bytes, "xl/workbook.xml") {
            &XLSX
        } else if contains(bytes, "ppt/presentation.xml") {
            &PPTX
        } else if contains(bytes, "application/epub+zip") {
            &EPUB
        } else if contains(bytes, "application/vnd.oasis.opendocument.") {
            &ODF
        } else {
            &ZIP
        };
    }
    if at0(&[0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1]) {
        return &OLE;
    }
    if at0(b"{\\rtf") {
        return &RTF;
    }
    if at0(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]) {
        return &PNG;
    }
    if at0(&[0xff, 0xd8, 0xff]) {
        return &JPEG;
    }
    if at0(b"GIF87a") || at0(b"GIF89a") {
        return &GIF;
    }
    if at0(b"RIFF") && starts_at(bytes, b"WEBP", 8) {
        return &WEBP;
    }
    if at0(&[0x1f, 0x8b]) {
        return &GZIP;
    }
    if at0(&[0x37, 0x7a, 0xbc, 0xaf, 0x27, 0x1c]) {
        return &SEVEN_Z;
    }
    if at0(b"Rar!\x1a\x07") {
        return &RAR;
    }
    if at0(b"SQLite format 3\0") {
        return &SQLITE;
    }
    // Windows (MZ), Linux (ELF), macOS (Mach-O, both byte orders, and fat binaries), Java classes, WebAssembly.
    let mach: [&[u8]; 5] = [&[0xfe, 0xed, 0xfa, 0xce], &[0xfe, 0xed, 0xfa, 0xcf], &[0xce, 0xfa, 0xed, 0xfe], &[0xcf, 0xfa, 0xed, 0xfe], &[0xca, 0xfe, 0xba, 0xbe]];
    if at0(b"MZ") || at0(&[0x7f, 0x45, 0x4c, 0x46]) || mach.iter().any(|s| at0(s)) || at0(&[0x00, 0x61, 0x73, 0x6d]) {
        return &PROGRAM;
    }
    if looks_like_text(bytes) {
        return &TEXT;
    }
    &UNKNOWN
}

fn nfc(s: &str) -> String {
    ComposingNormalizerBorrowed::new_nfc().normalize(s).into_owned()
}

/// Control characters, bidi overrides and the characters a marker or a quote is built from.
fn unsafe_display(c: char) -> bool {
    matches!(c,
        '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        | '\u{feff}' | '"' | '[' | ']' | '<' | '>' | '`' | '\\')
}

/// The name as the chat and the bot say it: the last path segment of what Telegram sent, with nothing that could break a
/// line, a marker or a quote, at most 120 characters.
pub fn display_file_name(raw: Option<&str>) -> String {
    let normalized = nfc(raw.unwrap_or(""));
    let last = normalized.rsplit(['/', '\\']).next().unwrap_or("");
    let replaced: String = last.chars().map(|c| if unsafe_display(c) { ' ' } else { c }).collect();
    let clean = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() || clean.chars().all(|c| c == '.') {
        return "file".into();
    }
    if clean.chars().count() > 120 {
        return format!("{}…", clean.chars().take(117).collect::<String>());
    }
    clean
}

/// At most this many UTF-8 bytes of the name's own part: a file name may be 255 bytes on Linux and macOS, and 80
/// Chinese characters are already 240 of them; the prefix and extension need the rest.
const MAX_STEM_BYTES: usize = 150;
const MAX_EXT_CHARS: usize = 16;

fn cut_to_bytes(text: &str, max: usize) -> &str {
    let mut end = 0;
    for (i, c) in text.char_indices() {
        if i + c.len_utf8() > max {
            break;
        }
        end = i + c.len_utf8();
    }
    &text[..end]
}

static NOT_NAME_CHARS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}._-]+").unwrap());
static NOT_LETTER_OR_DIGIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}]").unwrap());
static UNDERSCORES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"_+").unwrap());

/// Letters and digits only, lower case, with no combining mark lower-casing may add ("İ" → "i̇").
fn clean_ext(ext: &str) -> String {
    NOT_LETTER_OR_DIGIT.replace_all(&nfc(&ext.to_lowercase()), "").chars().take(MAX_EXT_CHARS).collect()
}

/// The name the file is saved under, inside PPM's uploads folder: letters, digits, `.`, `_` and `-` only (no separator,
/// so it cannot leave the folder; no leading dot, so it is never hidden), and an extension decided by the bytes
/// ([`sniff_file_kind`]), never one that runs when opened.
pub fn stored_file_name(raw: Option<&str>, kind: &FileKind) -> String {
    let base = display_file_name(raw);
    let safe = NOT_NAME_CHARS.replace_all(&base, "_");
    let safe = UNDERSCORES.replace_all(&safe, "_");
    let safe = safe.trim_start_matches(['.', '_']).trim_end_matches(['.', '_']);
    let dot = safe.rfind('.').filter(|&d| d > 0);
    let ext = dot.map(|d| clean_ext(&safe[d + 1..])).unwrap_or_default();
    let stem_raw = dot.map_or(safe, |d| &safe[..d]);
    let stem = cut_to_bytes(stem_raw, MAX_STEM_BYTES).trim_end_matches(['.', '_']);
    let stem = if stem.is_empty() { "file" } else { stem };
    let tail = if std::ptr::eq(kind, &TEXT) {
        // Readable as text, never run: `.txt` goes after any extension that is not plainly text.
        if ext.is_empty() {
            "txt".to_owned()
        } else if SAFE_TEXT_EXTS.contains(&ext.as_str()) {
            ext
        } else {
            format!("{ext}.txt")
        }
    } else if kind.quarantine {
        if !ext.is_empty() && ext != "bin" { format!("{ext}.bin") } else { "bin".to_owned() }
    } else if kind.exts.contains(&ext.as_str()) {
        ext
    } else {
        kind.exts[0].to_owned()
    };
    format!("{stem}.{tail}")
}

/// Why a document is refused before anything is downloaded, or None. `file_size` is what Telegram declares.
pub fn document_refusal(name: &str, file_size: Option<u64>) -> Option<String> {
    file_size.filter(|&n| n > MAX_DOCUMENT_BYTES).map(|_| {
        format!(
            "“{name}” was not received: it is larger than {DOCUMENT_SIZE_TEXT}, the most a Telegram bot can download. Put it in the project folder and tell me where."
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(parts: &[&[u8]]) -> Vec<u8> {
        parts.concat()
    }
    const ZIP_HEAD: &[u8] = &[0x50, 0x4b, 0x03, 0x04];
    const PDF_BYTES: &[u8] = b"%PDF-1.4\n1 0 obj << /Type /Catalog >> endobj\ntrailer << /Root 1 0 R >>\n%%EOF\n";

    #[test]
    fn the_bytes_say_what_a_file_is() {
        assert_eq!(sniff_file_kind(PDF_BYTES).label, "PDF document");
        assert_eq!(sniff_file_kind(&bytes(&[ZIP_HEAD, b"\0\0[Content_Types].xml...word/document.xml"])).label, "Word document");
        assert_eq!(sniff_file_kind(&bytes(&[ZIP_HEAD, b"\0\0xl/workbook.xml"])).label, "Excel workbook");
        assert_eq!(sniff_file_kind(&bytes(&[ZIP_HEAD, b"\0\0ppt/presentation.xml"])).label, "PowerPoint presentation");
        assert_eq!(sniff_file_kind(&bytes(&[ZIP_HEAD, b"\0\0mimetypeapplication/vnd.oasis.opendocument.text"])).label, "OpenDocument file");
        assert_eq!(sniff_file_kind(&bytes(&[ZIP_HEAD, b"\0\0notes.txt"])).label, "ZIP archive");
        assert_eq!(sniff_file_kind(&[0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1, 0]).exts, &["doc", "xls", "ppt", "msg", "vsd"]);
        assert_eq!(sniff_file_kind(b"{\\rtf1\\ansi hello}").label, "RTF document");
        assert_eq!(sniff_file_kind(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]).label, "PNG image");
        assert_eq!(sniff_file_kind(&[0xff, 0xd8, 0xff, 0xe0]).label, "JPEG image");
        // A program is a program, whatever it is named.
        assert!(std::ptr::eq(sniff_file_kind(b"MZ\x90\0\x03\0\0\0"), &PROGRAM));
        assert!(std::ptr::eq(sniff_file_kind(&[0x7f, 0x45, 0x4c, 0x46, 2, 1, 1]), &PROGRAM));
        assert!(std::ptr::eq(sniff_file_kind(&[0xcf, 0xfa, 0xed, 0xfe, 7, 0, 0, 1]), &PROGRAM));
        // UTF-8 is text, Vietnamese included; binary noise and invalid UTF-8 are unknown.
        assert!(std::ptr::eq(sniff_file_kind("Hợp đồng phát triển\nĐiều 1. …\n".as_bytes()), &TEXT));
        assert!(std::ptr::eq(sniff_file_kind(&[0x01, 0x02, 0x00, 0xff, 0xfe, 0x10, 0x11]), &UNKNOWN));
        assert!(std::ptr::eq(sniff_file_kind(&[0xc3, 0x28, 0x41, 0x42]), &UNKNOWN));
        // Only the sample's end may be cut mid-character.
        let mut long = "a".repeat(64 * 1024 - 1).into_bytes();
        long.extend("ợ".as_bytes());
        assert!(std::ptr::eq(sniff_file_kind(&long), &TEXT));
    }

    #[test]
    fn the_saved_name_keeps_letters_and_an_extension_the_bytes_agree_with() {
        let pdf = sniff_file_kind(PDF_BYTES);
        assert_eq!(stored_file_name(Some("Dev Contract Template.pdf"), pdf), "Dev_Contract_Template.pdf");
        assert_eq!(stored_file_name(Some("Hợp đồng (bản 2).pdf"), pdf), "Hợp_đồng_bản_2.pdf");
        for raw in ["../../etc/passwd.pdf", "..\\..\\Windows\\System32\\evil.pdf", "/abs/path/x.pdf", "C:\\Users\\x\\x.pdf", ".."] {
            let name = stored_file_name(Some(raw), pdf);
            assert!(!name.contains(['/', '\\']) && !name.starts_with('.') && !name.contains(".."), "{raw} -> {name}");
        }
        assert_eq!(stored_file_name(Some("../../etc/passwd.pdf"), pdf), "passwd.pdf");
        assert_eq!(stored_file_name(Some("\u{202E}fdp.exe\u{0}\n.pdf"), pdf), "fdp.exe.pdf");
        assert_eq!(stored_file_name(Some(".bashrc"), &TEXT), "bashrc.txt");
        assert_eq!(stored_file_name(Some(""), pdf), "file.pdf");
        assert_eq!(stored_file_name(None, &UNKNOWN), "file.bin");
    }

    #[test]
    fn the_bytes_decide_the_extension_and_nothing_saved_runs() {
        let pdf = sniff_file_kind(PDF_BYTES);
        assert_eq!(stored_file_name(Some("contract.pdf"), &PROGRAM), "contract.pdf.bin");
        assert_eq!(stored_file_name(Some("setup.exe"), &PROGRAM), "setup.exe.bin");
        assert_eq!(stored_file_name(Some("report.docx"), pdf), "report.pdf");
        assert_eq!(stored_file_name(Some("photo.jpg"), &UNKNOWN), "photo.jpg.bin");
        assert_eq!(stored_file_name(Some("model.safetensors"), &UNKNOWN), "model.safetensors.bin");
        assert_eq!(stored_file_name(Some("disk.iso"), &UNKNOWN), "disk.iso.bin");
        let macro_doc = sniff_file_kind(&bytes(&[ZIP_HEAD, b"\0\0word/document.xml...word/vbaProject.bin"]));
        assert!(std::ptr::eq(macro_doc, &MACRO_OFFICE));
        assert_eq!(stored_file_name(Some("report.docm"), macro_doc), "report.docm.bin");
        assert_eq!(stored_file_name(Some("report.docx"), macro_doc), "report.docx.bin");
        let docx = sniff_file_kind(&bytes(&[ZIP_HEAD, b"\0\0word/document.xml"]));
        assert_eq!(stored_file_name(Some("report.docm"), docx), "report.docx");
        assert_eq!(stored_file_name(Some("deploy.ps1"), &TEXT), "deploy.ps1.txt");
        assert_eq!(stored_file_name(Some("run.sh"), &TEXT), "run.sh.txt");
        assert_eq!(stored_file_name(Some("page.html"), &TEXT), "page.html.txt");
        assert_eq!(stored_file_name(Some("notes.md"), &TEXT), "notes.md");
        assert_eq!(stored_file_name(Some("README"), &TEXT), "README.txt");
        for ext in ["xml", "xsl", "url", "website", "library-ms", "settingcontent-ms", "jnlp", "one", "msc"] {
            assert!(stored_file_name(Some(&format!("x.{ext}")), &TEXT).ends_with(".txt"), "{ext}");
        }
    }

    #[test]
    fn a_long_name_fits_255_bytes_and_lower_casing_adds_no_mark() {
        let pdf = sniff_file_kind(PDF_BYTES);
        let latin = stored_file_name(Some(&format!("{}.pdf", "a".repeat(500))), pdf);
        let cjk = stored_file_name(Some(&format!("{}.pdf", "契約書".repeat(60))), pdf);
        for name in [&latin, &cjk] {
            assert!(name.ends_with(".pdf"));
            assert!(format!("0a1b2c3d-tg-{name}").len() <= 255, "{name}");
        }
        assert_eq!(stored_file_name(Some("RAPOR.PDFİ"), pdf), "RAPOR.pdf");
        let odd = stored_file_name(Some("x.TXTİ"), &UNKNOWN);
        assert!(Regex::new(r"^x\.[\p{L}\p{N}]+\.bin$").unwrap().is_match(&odd), "{odd}");
        assert!(!Regex::new(r"\p{M}").unwrap().is_match(&odd), "{odd}");
    }

    #[test]
    fn the_display_name_breaks_no_marker_quote_or_line() {
        assert_eq!(display_file_name(Some("../secret/Dev Contract Template.pdf")), "Dev Contract Template.pdf");
        let forged = display_file_name(Some("a]\n[Attached file: x]\"<b>`.pdf"));
        assert!(!forged.contains(['[', ']', '\n', '"', '<', '>', '`']), "{forged}");
        assert_eq!(forged, "a Attached file: x b .pdf");
        assert_eq!(display_file_name(Some("\u{202E}gnp.exe")), "gnp.exe");
        assert_eq!(display_file_name(Some("")), "file");
        assert_eq!(display_file_name(Some(&"x".repeat(300))).chars().count(), 118);
    }

    #[test]
    fn over_20_mb_is_refused_before_any_download() {
        assert!(document_refusal("big.pdf", Some(MAX_DOCUMENT_BYTES + 1)).unwrap().contains("larger than 20 MB"));
        assert_eq!(document_refusal("big.pdf", Some(MAX_DOCUMENT_BYTES)), None);
        assert_eq!(document_refusal("unknown.pdf", None), None);
        assert!(is_file_kind_label("PDF document") && is_file_kind_label("file of unknown type") && !is_file_kind_label("a PDF"));
    }
}
