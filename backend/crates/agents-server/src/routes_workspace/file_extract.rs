//! Fast, zero-embed file inspection and hybrid per-page PDF extraction for uploaded files.
//!
//! - Images (`png`, `jpeg`, `webp`, `gif`) are magic-byte verified and routed to Vision models.
//! - Text/code/CSV/JSON files are UTF-8 decoded directly.
//! - PDFs use hybrid per-page extraction: pages with digital text become clean text, while
//!   image/scanned pages (`< 50` non-whitespace chars) are rendered to 150 DPI JPEGs (capped at
//!   10 visual pages) so Vision models can read charts, scans, and slide decks directly.
//! - Office ZIP containers (`.docx`, `.xlsx`, `.pptx`) extract XML text safely via `unzip`.
//!
//! An uploaded file decides how much its tool prints, so no output is collected whole: every tool
//! runs through [`FileExtractor::run`], which stops it at a byte limit.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use agents_kernel::{ApiError, FieldError};
use axum::body::Bytes;
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout};
use uuid::Uuid;

pub(super) const MAX_FILE_BYTES: usize = 15 * 1024 * 1024;
const MAX_PDF_TEXT_PAGES: u32 = 40;
const MAX_PDF_VISUAL_PAGES: usize = 10;
const MIN_DIGITAL_PAGE_CHARS: usize = 50;
const MAX_EXTRACTED_CHARS: usize = 120_000;
/// Word and Excel spend 10 to 50 bytes of XML on a character; this leaves over 130 for each one kept.
const MAX_OFFICE_XML_BYTES: usize = 16 * 1024 * 1024;
/// One page. Twice the bytes of a whole file's 120,000 characters, even at four bytes each.
const MAX_PAGE_TEXT_BYTES: usize = 1024 * 1024;
/// Seven short lines for each of the 40 pages read come to about 20 KiB.
const MAX_PDF_INFO_BYTES: usize = 64 * 1024;
/// An A3 scan at 150 DPI is 1 to 3 MB. Ten such pages are held at once, so this bounds a file at 60 MiB.
const MAX_PAGE_JPEG_BYTES: usize = 6 * 1024 * 1024;
const RENDER_DPI: u32 = 150;
/// Leaves every page up to A2 (3,508 px at 150 DPI) as it was, and a bitmap at 48 MB at most.
const MAX_PAGE_PIXELS: u32 = 4096;
const CMD_TIMEOUT: Duration = Duration::from_secs(10);
/// 40 ordinary pages take a few seconds. Without this, one PDF whose every page runs into
/// `CMD_TIMEOUT` would keep its place for over ten minutes while other uploads wait.
const FILE_TIMEOUT: Duration = Duration::from_secs(60);
/// Each runs one tool at a time and may hold 60 MiB of pages, so four cost at most four cores and
/// about 250 MiB; one slow file still leaves three places.
const MAX_CONCURRENT: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentKind {
    Audio,
    Image,
    Pdf,
    Document,
    Text,
}

impl AttachmentKind {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::Image => "image",
            Self::Pdf => "pdf",
            Self::Document => "document",
            Self::Text => "text",
        }
    }
}

/// Why a file has no text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unreadable {
    /// The file was read, and there is no text in it: an image, a scan, an empty document.
    NoText,
    /// The file was not read: it is damaged, it took too long, or a tool is missing here.
    Failed,
}

impl Unreadable {
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::NoText => "No readable text was found in this file.",
            Self::Failed => "The file could not be read.",
        }
    }

    /// The answer to an upload refused for this reason.
    pub(super) fn refusal(self) -> ApiError {
        let code = match self {
            Self::NoText => "no_readable_text",
            Self::Failed => "unreadable_file",
        };
        ApiError::invalid(vec![FieldError::new("file", code, self.message())])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pages {
    /// Only the text is wanted, so no page is drawn.
    TextOnly,
    /// Pages without digital text are drawn for a Vision model.
    Visual,
}

// The line above the text of each page of a PDF.
const PAGE_MARK: &str = "--- Page ";
const PAGE_END: &str = " ---";
const SCANNED_PAGE_END: &str = " (visual/scanned) ---";

/// The page whose text starts after `line`, when that is what the line says. A person can type the
/// same line, so the caller has to look at where it stands.
pub(crate) fn marked_page(line: &str) -> Option<usize> {
    let rest = line.trim_end().strip_prefix(PAGE_MARK)?;
    rest.strip_suffix(SCANNED_PAGE_END)
        .or_else(|| rest.strip_suffix(PAGE_END))?
        .parse()
        .ok()
}

#[derive(Debug)]
pub struct ExtractedFile {
    pub mime_type: String,
    pub kind: AttachmentKind,
    /// Never blank when `Ok`.
    pub text: Result<String, Unreadable>,
    pub page_count: i32,
    /// `(1-based page number, JPEG bytes)` for scanned/image PDF pages.
    pub visual_pages: Vec<(u32, Vec<u8>)>,
}

/// Detects canonical MIME type & attachment kind from magic bytes (never trusting client claims alone).
pub(super) fn detect_file_type(filename: &str, bytes: &[u8]) -> Option<(String, AttachmentKind)> {
    if let Some(audio) = super::audio::sniff(bytes) {
        return Some((audio.mime_type.to_owned(), AttachmentKind::Audio));
    }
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

/// The programs extraction runs, by name on `PATH` or by path.
#[derive(Debug, Clone)]
pub struct Tools {
    pub pdfinfo: PathBuf,
    pub pdftotext: PathBuf,
    pub pdftoppm: PathBuf,
    pub unzip: PathBuf,
}

impl Default for Tools {
    fn default() -> Self {
        Self {
            pdfinfo: "pdfinfo".into(),
            pdftotext: "pdftotext".into(),
            pdftoppm: "pdftoppm".into(),
            unzip: "unzip".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Limits {
    pub text_chars: usize,
    pub office_xml_bytes: usize,
    pub page_text_bytes: usize,
    pub page_jpeg_bytes: usize,
    pub page_pixels: u32,
    pub command_timeout: Duration,
    pub file_timeout: Duration,
    pub concurrent: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            text_chars: MAX_EXTRACTED_CHARS,
            office_xml_bytes: MAX_OFFICE_XML_BYTES,
            page_text_bytes: MAX_PAGE_TEXT_BYTES,
            page_jpeg_bytes: MAX_PAGE_JPEG_BYTES,
            page_pixels: MAX_PAGE_PIXELS,
            command_timeout: CMD_TIMEOUT,
            file_timeout: FILE_TIMEOUT,
            concurrent: MAX_CONCURRENT,
        }
    }
}

/// Reads uploaded files. One per process, because it also limits how many are read at once.
#[derive(Debug)]
pub struct FileExtractor {
    tools: Tools,
    limits: Limits,
    work_root: PathBuf,
    places: Semaphore,
}

impl Default for FileExtractor {
    fn default() -> Self {
        Self::new(Tools::default(), Limits::default(), std::env::temp_dir())
    }
}

/// What a tool printed, up to the limit it was given.
struct Output {
    bytes: Vec<u8>,
    /// The tool had more to say and was stopped.
    clipped: bool,
    /// Its exit code; `None` when it was stopped.
    exit: Option<i32>,
}

impl Output {
    fn into_text(mut self) -> String {
        // A cut can fall inside a character. Only the last one can be affected.
        if self.clipped
            && let Err(err) = std::str::from_utf8(&self.bytes)
            && err.error_len().is_none()
        {
            self.bytes.truncate(err.valid_up_to());
        }
        String::from_utf8(self.bytes)
            .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned())
    }
}

/// A directory with the uploaded file in it, removed on drop: after success and failure, and when
/// the request is cancelled or panics.
struct WorkDir(PathBuf);

impl WorkDir {
    /// The blocking task owns the directory until it is handed over, so a caller that goes away
    /// while the file is being written leaves nothing behind either.
    async fn with_input(root: &Path, bytes: &Bytes) -> std::io::Result<Self> {
        let dir = root.join(format!("rantai-extract-{}", Uuid::now_v7()));
        let bytes = bytes.clone();
        tokio::task::spawn_blocking(move || {
            std::fs::create_dir(&dir)?;
            let work = Self(dir);
            std::fs::write(work.input(), &bytes)?;
            Ok(work)
        })
        .await
        .map_err(std::io::Error::other)?
    }

    fn input(&self) -> PathBuf {
        self.0.join("input")
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_dir_all(&self.0) {
            tracing::warn!(error = %err.kind(), "an extraction directory was not removed");
        }
    }
}

/// What `pdfinfo` says about a file.
struct PdfInfo {
    page_count: u32,
    /// Longest side of each page in points.
    longest_side: HashMap<u32, f64>,
}

impl FileExtractor {
    #[must_use]
    pub fn new(tools: Tools, limits: Limits, work_root: PathBuf) -> Self {
        let places = Semaphore::new(limits.concurrent);
        Self {
            tools,
            limits,
            work_root,
            places,
        }
    }

    /// Reads `bytes`, or returns `None` for a type that is not accepted. Waits for a free place, so
    /// never call it with a database transaction open.
    pub async fn extract(
        &self,
        filename: &str,
        bytes: &Bytes,
        pages: Pages,
    ) -> Option<ExtractedFile> {
        let (mime_type, kind) = detect_file_type(filename, bytes)?;
        let mut page_count = 1;
        let mut visual_pages = Vec::new();
        let text = match kind {
            AttachmentKind::Audio | AttachmentKind::Image => Err(Unreadable::NoText),
            AttachmentKind::Text => {
                self.found(std::str::from_utf8(bytes).unwrap_or_default().to_owned())
            }
            AttachmentKind::Pdf | AttachmentKind::Document => {
                // The place is given up after the directory is gone: locals drop in reverse order.
                let _place = self.places.acquire().await.ok()?;
                match WorkDir::with_input(&self.work_root, bytes).await {
                    Err(err) => {
                        tracing::error!(error = %err.kind(), "no directory to extract a file in");
                        Err(Unreadable::Failed)
                    }
                    Ok(work) if kind == AttachmentKind::Pdf => {
                        self.pdf(&work, pages, &mut page_count, &mut visual_pages)
                            .await
                    }
                    Ok(work) => self.office(&work, filename).await,
                }
            }
        };
        Some(ExtractedFile {
            mime_type,
            kind,
            text,
            page_count,
            visual_pages,
        })
    }

    /// How many pages a PDF says it has; 1 for every other file and for one that cannot be read.
    /// Waits for a free place, as [`Self::extract`] does.
    pub async fn page_count(&self, filename: &str, bytes: &Bytes) -> i32 {
        if !matches!(
            detect_file_type(filename, bytes),
            Some((_, AttachmentKind::Pdf))
        ) {
            return 1;
        }
        let Ok(_place) = self.places.acquire().await else {
            return 1;
        };
        let Ok(work) = WorkDir::with_input(&self.work_root, bytes).await else {
            return 1;
        };
        let info = self.pdf_info(&work.input()).await;
        info.and_then(|info| i32::try_from(info.page_count).ok())
            .unwrap_or(1)
    }

    fn found(&self, mut text: String) -> Result<String, Unreadable> {
        if let Some((end, _)) = text.char_indices().nth(self.limits.text_chars) {
            text.truncate(end);
        }
        if text.trim().is_empty() {
            Err(Unreadable::NoText)
        } else {
            Ok(text)
        }
    }

    /// Runs a tool and reads at most `limit` bytes of what it prints. Whatever happens, the tool has
    /// ended when this returns. `None` when it did not start or ran out of time.
    async fn run(&self, cmd: &mut Command, limit: usize, time: Duration) -> Option<Output> {
        let spawned = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            // Nobody reads it, and a damaged file can fill it.
            .stderr(Stdio::null())
            // For a cancelled request. Every other path waits for the end below.
            .kill_on_drop(true)
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(err) => {
                tracing::error!(error = %err.kind(), "a file extraction tool did not start");
                return None;
            }
        };
        let mut stdout = child.stdout.take()?;
        let finished = timeout(time, async {
            let mut bytes = Vec::new();
            let max = u64::try_from(limit).unwrap_or(u64::MAX);
            (&mut stdout).take(max).read_to_end(&mut bytes).await?;
            let clipped = bytes.len() >= limit && stdout.read(&mut [0_u8; 1]).await? > 0;
            let exit = if clipped {
                None
            } else {
                child.wait().await?.code()
            };
            std::io::Result::Ok(Output {
                bytes,
                clipped,
                exit,
            })
        })
        .await;
        match finished {
            Ok(Ok(output)) if !output.clipped => Some(output),
            stopped => {
                let _ = child.kill().await;
                stopped.ok()?.ok()
            }
        }
    }

    async fn pdf(
        &self,
        work: &WorkDir,
        pages: Pages,
        page_count: &mut i32,
        visual_pages: &mut Vec<(u32, Vec<u8>)>,
    ) -> Result<String, Unreadable> {
        let deadline = Instant::now() + self.limits.file_timeout;
        let pdf = work.input();
        // `pdfinfo` refuses some files whose first page can still be read.
        let info = self.pdf_info(&pdf).await.unwrap_or(PdfInfo {
            page_count: 1,
            longest_side: HashMap::new(),
        });
        *page_count = i32::try_from(info.page_count).unwrap_or(1);
        let mut extracted = String::new();
        let mut was_read = false;

        for page in 1..=info.page_count.min(MAX_PDF_TEXT_PAGES) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || extracted.len() >= self.limits.text_chars {
                break;
            }
            let time = self.limits.command_timeout.min(left);
            let page_text = self.pdf_page_text(&pdf, page, time).await;
            was_read |= page_text.is_some();
            let page_text = page_text.unwrap_or_default();
            let page_text = page_text.trim();
            let dense_chars = page_text.chars().filter(|c| !c.is_whitespace()).count();
            if dense_chars >= MIN_DIGITAL_PAGE_CHARS {
                let _ = writeln!(extracted, "{PAGE_MARK}{page}{PAGE_END}\n{page_text}");
                continue;
            }
            if !page_text.is_empty() {
                let _ = writeln!(
                    extracted,
                    "{PAGE_MARK}{page}{SCANNED_PAGE_END}\n{page_text}"
                );
            }
            if pages == Pages::Visual
                && visual_pages.len() < MAX_PDF_VISUAL_PAGES
                && let Some(jpeg) = self
                    .pdf_page_jpeg(&pdf, page, info.longest_side.get(&page).copied(), time)
                    .await
            {
                visual_pages.push((page, jpeg));
            }
        }
        match self.found(extracted) {
            Err(Unreadable::NoText) if !was_read => Err(Unreadable::Failed),
            text => text,
        }
    }

    async fn pdf_info(&self, pdf: &Path) -> Option<PdfInfo> {
        let mut cmd = Command::new(&self.tools.pdfinfo);
        cmd.args(["-box", "-f", "1", "-l", &MAX_PDF_TEXT_PAGES.to_string()])
            .arg(pdf);
        let out = self
            .run(&mut cmd, MAX_PDF_INFO_BYTES, self.limits.command_timeout)
            .await?;
        if !out.clipped && out.exit != Some(0) {
            return None;
        }
        let clipped = out.clipped;
        let mut page_count = 1;
        let mut longest_side = HashMap::new();
        for line in out.into_text().lines() {
            if let Some(count) = line.strip_prefix("Pages:") {
                page_count = count.trim().parse().unwrap_or(1).max(1);
            } else if let Some((page, side)) = media_box(line) {
                longest_side.insert(page, side);
            }
        }
        if clipped {
            // The file's own title comes first and can imitate these lines; the real ones follow it
            // and win, unless they were cut off.
            longest_side.clear();
        }
        Some(PdfInfo {
            page_count,
            longest_side,
        })
    }

    async fn pdf_page_text(&self, pdf: &Path, page: u32, time: Duration) -> Option<String> {
        let p = page.to_string();
        let mut cmd = Command::new(&self.tools.pdftotext);
        cmd.args(["-f", &p, "-l", &p, "-layout"]).arg(pdf).arg("-");
        let out = self
            .run(&mut cmd, self.limits.page_text_bytes, time)
            .await?;
        (out.clipped || out.exit == Some(0)).then(|| out.into_text())
    }

    /// The page as a JPEG, or `None` when it is over the limit: a cut image is not an image.
    async fn pdf_page_jpeg(
        &self,
        pdf: &Path,
        page: u32,
        longest_side: Option<f64>,
        time: Duration,
    ) -> Option<Vec<u8>> {
        let p = page.to_string();
        let mut cmd = Command::new(&self.tools.pdftoppm);
        cmd.args(["-jpeg", "-jpegopt", "quality=82"]);
        // A page states its own size, up to any number of points. One whose size is unknown is
        // taken for a large one.
        let pixels = longest_side.map(|points| points / 72.0 * f64::from(RENDER_DPI));
        if pixels.is_some_and(|pixels| pixels <= f64::from(self.limits.page_pixels)) {
            cmd.args(["-r", &RENDER_DPI.to_string()]);
        } else {
            cmd.args(["-scale-to", &self.limits.page_pixels.to_string()]);
        }
        // Without an output name the image goes to stdout, where it can be limited.
        cmd.args(["-f", &p, "-l", &p, "-singlefile"]).arg(pdf);
        let out = self
            .run(&mut cmd, self.limits.page_jpeg_bytes, time)
            .await?;
        (out.exit == Some(0) && !out.bytes.is_empty()).then_some(out.bytes)
    }

    async fn office(&self, work: &WorkDir, filename: &str) -> Result<String, Unreadable> {
        /// The archive is sound, and nothing in it matches.
        const UNZIP_NO_MATCH: i32 = 11;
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
        let mut cmd = Command::new(&self.tools.unzip);
        cmd.arg("-p").arg(work.input()).arg(pattern);
        let out = self
            .run(
                &mut cmd,
                self.limits.office_xml_bytes,
                self.limits.command_timeout,
            )
            .await
            .ok_or(Unreadable::Failed)?;
        // 1 is a warning about an archive that was read in full.
        let was_read = out.clipped || matches!(out.exit, Some(0 | 1 | UNZIP_NO_MATCH));
        let text = strip_xml_text(&out.into_text(), self.limits.text_chars);
        match self.found(text) {
            Err(Unreadable::NoText) if !was_read => Err(Unreadable::Failed),
            text => text,
        }
    }
}

/// Reads `Page    1 MediaBox:  0.00  0.00  612.00  792.00`, the box `pdftoppm` draws. The `size` line
/// is the crop box, which can be small on a huge page.
fn media_box(line: &str) -> Option<(u32, f64)> {
    let (page, sides) = line.strip_prefix("Page ")?.split_once(" MediaBox:")?;
    let mut sides = sides.split_whitespace().map(str::parse::<f64>);
    let mut next = || sides.next()?.ok();
    let (left, bottom, right, top) = (next()?, next()?, next()?, next()?);
    Some((
        page.trim().parse().ok()?,
        (right - left).abs().max((top - bottom).abs()),
    ))
}

fn strip_xml_text(xml: &str, max_len: usize) -> String {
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
        if out.len() >= max_len {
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
