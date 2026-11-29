//! Fast, zero-embed file inspection and hybrid per-page PDF extraction for chat attachments.
//!
//! - Images (`png`, `jpeg`, `webp`, `gif`) are magic-byte verified and routed to Vision models.
//! - Text/code/CSV/JSON files are UTF-8 decoded directly.
//! - PDFs use hybrid per-page extraction: pages with digital text become clean text, while
//!   image/scanned pages (`< 50` non-whitespace chars) are rendered to 150 DPI JPEGs (capped at
//!   10 visual pages) so Vision models can read charts, scans, and slide decks directly.
//! - Office ZIP containers (`.docx`, `.xlsx`, `.pptx`) extract XML text safely via `unzip`.

use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;

pub(super) const MAX_FILE_BYTES: usize = 15 * 1024 * 1024;
const MAX_PDF_TEXT_PAGES: u32 = 40;
const MAX_PDF_VISUAL_PAGES: usize = 10;
const MIN_DIGITAL_PAGE_CHARS: usize = 50;
const MAX_EXTRACTED_CHARS: usize = 120_000;
const CMD_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AttachmentKind {
    Image,
    Pdf,
    Document,
    Text,
}

impl AttachmentKind {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Pdf => "pdf",
            Self::Document => "document",
            Self::Text => "text",
        }
    }
}

pub(super) struct ExtractedFile {
    pub mime_type: String,
    pub kind: AttachmentKind,
    pub extracted_text: String,
    pub page_count: i32,
    /// `(1-based page number, JPEG bytes)` for scanned/image PDF pages.
    pub visual_pages: Vec<(u32, Vec<u8>)>,
}

/// Detects canonical MIME type & attachment kind from magic bytes (never trusting client claims alone).
pub(super) fn detect_file_type(filename: &str, bytes: &[u8]) -> Option<(String, AttachmentKind)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(("image/png".to_owned(), AttachmentKind::Image));
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(("image/jpeg".to_owned(), AttachmentKind::Image));
    }
    if bytes.len() >= 12 && bytes.get(0..4) == Some(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return Some(("image/webp".to_owned(), AttachmentKind::Image));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(("image/gif".to_owned(), AttachmentKind::Image));
    }
    if bytes.starts_with(b"%PDF-") {
        return Some(("application/pdf".to_owned(), AttachmentKind::Pdf));
    }
    let ext = filename
        .rsplit('.')
        .next()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if bytes.starts_with(b"PK\x03\x04") {
        match ext.as_str() {
            "docx" => {
                return Some((
                    "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                        .to_owned(),
                    AttachmentKind::Document,
                ));
            }
            "xlsx" => {
                return Some((
                    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".to_owned(),
                    AttachmentKind::Document,
                ));
            }
            "pptx" => {
                return Some((
                    "application/vnd.openxmlformats-officedocument.presentationml.presentation"
                        .to_owned(),
                    AttachmentKind::Document,
                ));
            }
            _ => return None,
        }
    }
    // Plain text / code: accept valid UTF-8 with no NUL bytes.
    if !bytes.contains(&0) && std::str::from_utf8(bytes).is_ok() {
        let mime = match ext.as_str() {
            "md" | "markdown" => "text/markdown",
            "json" => "application/json",
            "csv" => "text/csv",
            "html" | "htm" => "text/html",
            "css" => "text/css",
            "xml" | "svg" => "application/xml",
            "yaml" | "yml" => "application/yaml",
            _ => "text/plain",
        };
        return Some((mime.to_owned(), AttachmentKind::Text));
    }
    None
}

pub(super) async fn extract_file(filename: &str, bytes: &[u8]) -> Option<ExtractedFile> {
    let (mime_type, kind) = detect_file_type(filename, bytes)?;
    match kind {
        AttachmentKind::Image => Some(ExtractedFile {
            mime_type,
            kind,
            extracted_text: String::new(),
            page_count: 1,
            visual_pages: Vec::new(),
        }),
        AttachmentKind::Text => {
            let text = String::from_utf8_lossy(bytes);
            let clipped: String = text.chars().take(MAX_EXTRACTED_CHARS).collect();
            Some(ExtractedFile {
                mime_type,
                kind,
                extracted_text: clipped,
                page_count: 1,
                visual_pages: Vec::new(),
            })
        }
        AttachmentKind::Pdf => Some(extract_pdf(mime_type, bytes).await),
        AttachmentKind::Document => Some(extract_office_zip(filename, mime_type, bytes).await),
    }
}

async fn extract_pdf(mime_type: String, bytes: &[u8]) -> ExtractedFile {
    let work_dir = std::env::temp_dir().join(format!("rantai-pdf-{}", Uuid::now_v7()));
    if tokio::fs::create_dir_all(&work_dir).await.is_err() {
        return ExtractedFile {
            mime_type,
            kind: AttachmentKind::Pdf,
            extracted_text: String::new(),
            page_count: 1,
            visual_pages: Vec::new(),
        };
    }
    let pdf_path = work_dir.join("input.pdf");
    if tokio::fs::write(&pdf_path, bytes).await.is_err() {
        let _ = tokio::fs::remove_dir_all(&work_dir).await;
        return ExtractedFile {
            mime_type,
            kind: AttachmentKind::Pdf,
            extracted_text: String::new(),
            page_count: 1,
            visual_pages: Vec::new(),
        };
    }

    let total_pages = pdf_page_count(&pdf_path).await.unwrap_or(1).max(1);
    let scan_limit = total_pages.min(MAX_PDF_TEXT_PAGES);
    let mut extracted = String::new();
    let mut visual_pages = Vec::new();

    for page in 1..=scan_limit {
        let page_text = pdf_extract_page_text(&pdf_path, page)
            .await
            .unwrap_or_default();
        let dense_chars = page_text.chars().filter(|c| !c.is_whitespace()).count();
        if dense_chars >= MIN_DIGITAL_PAGE_CHARS {
            let _ = writeln!(extracted, "--- Page {page} ---\n{}", page_text.trim());
        } else {
            if !page_text.trim().is_empty() {
                let _ = writeln!(
                    extracted,
                    "--- Page {page} (visual/scanned) ---\n{}",
                    page_text.trim()
                );
            }
            if visual_pages.len() < MAX_PDF_VISUAL_PAGES
                && let Some(jpeg) = pdf_render_page_jpeg(&pdf_path, &work_dir, page).await
            {
                visual_pages.push((page, jpeg));
            }
        }
        if extracted.len() >= MAX_EXTRACTED_CHARS {
            break;
        }
    }

    let _ = tokio::fs::remove_dir_all(&work_dir).await;
    let clipped: String = extracted.chars().take(MAX_EXTRACTED_CHARS).collect();
    ExtractedFile {
        mime_type,
        kind: AttachmentKind::Pdf,
        extracted_text: clipped,
        page_count: i32::try_from(total_pages).unwrap_or(1),
        visual_pages,
    }
}

async fn pdf_page_count(pdf_path: &Path) -> Option<u32> {
    let mut cmd = Command::new("pdfinfo");
    cmd.kill_on_drop(true).arg(pdf_path);
    let out = timeout(CMD_TIMEOUT, cmd.output()).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Pages:") {
            return rest.trim().parse::<u32>().ok();
        }
    }
    None
}

async fn pdf_extract_page_text(pdf_path: &Path, page: u32) -> Option<String> {
    let p = page.to_string();
    let mut cmd = Command::new("pdftotext");
    cmd.kill_on_drop(true)
        .args(["-f", &p, "-l", &p, "-layout"])
        .arg(pdf_path)
        .arg("-");
    let out = timeout(CMD_TIMEOUT, cmd.output()).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn pdf_render_page_jpeg(pdf_path: &Path, work_dir: &Path, page: u32) -> Option<Vec<u8>> {
    let p = page.to_string();
    let prefix = work_dir.join(format!("page-{page}"));
    let mut cmd = Command::new("pdftoppm");
    cmd.kill_on_drop(true)
        .args([
            "-jpeg",
            "-jpegopt",
            "quality=82",
            "-r",
            "150",
            "-f",
            &p,
            "-l",
            &p,
            "-singlefile",
        ])
        .arg(pdf_path)
        .arg(&prefix);
    let out = timeout(CMD_TIMEOUT, cmd.output()).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    let jpg_path = work_dir.join(format!("page-{page}.jpg"));
    tokio::fs::read(&jpg_path).await.ok()
}

async fn extract_office_zip(filename: &str, mime_type: String, bytes: &[u8]) -> ExtractedFile {
    let work_dir = std::env::temp_dir().join(format!("rantai-office-{}", Uuid::now_v7()));
    let mut text = String::new();
    if tokio::fs::create_dir_all(&work_dir).await.is_ok() {
        let zip_path = work_dir.join("doc.zip");
        if tokio::fs::write(&zip_path, bytes).await.is_ok() {
            let ext = filename
                .rsplit('.')
                .next()
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            let pattern = match ext.as_str() {
                "docx" => "word/document.xml",
                "xlsx" => "xl/*.xml",
                "pptx" => "ppt/slides/slide*.xml",
                _ => "*.xml",
            };
            let mut cmd = Command::new("unzip");
            cmd.kill_on_drop(true)
                .args(["-p"])
                .arg(&zip_path)
                .arg(pattern);
            if let Ok(Ok(out)) = timeout(CMD_TIMEOUT, cmd.output()).await {
                let xml = String::from_utf8_lossy(&out.stdout);
                text = strip_xml_text(&xml);
            }
        }
        let _ = tokio::fs::remove_dir_all(&work_dir).await;
    }
    let clipped: String = text.chars().take(MAX_EXTRACTED_CHARS).collect();
    ExtractedFile {
        mime_type,
        kind: AttachmentKind::Document,
        extracted_text: clipped,
        page_count: 1,
        visual_pages: Vec::new(),
    }
}

fn strip_xml_text(xml: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    let mut last_space = true;
    for ch in xml.chars() {
        match ch {
            '<' => {
                in_tag = true;
                if !last_space {
                    out.push(' ');
                    last_space = true;
                }
            }
            '>' => in_tag = false,
            _ if in_tag => {}
            c if c.is_whitespace() => {
                if !last_space {
                    out.push(' ');
                    last_space = true;
                }
            }
            c => {
                out.push(c);
                last_space = false;
            }
        }
        if out.len() >= MAX_EXTRACTED_CHARS {
            break;
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .trim()
        .to_owned()
}
