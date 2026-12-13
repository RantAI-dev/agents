//! Uploading a file is safe for the process, keeps the original bytes, honours the size it
//! promises, and says so when nothing in the file could be read.
//!
//! | area | file |
//! |---|---|
//! | output limits, clean-up, waiting, what counts as read | `extract` |
//! | the three upload routes: sizes, refusals, stored keys | `routes` |
//!
//! Each case runs with fake tools, shell scripts that behave in one exact way, so it runs on every
//! machine. The same cases run with the real tools where those are installed.
use std::error::Error;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agents_server::routes_workspace::file_extract::{FileExtractor, Limits, Tools};
use uuid::Uuid;

mod extract;
mod routes;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

/// More than fifty characters, so a page with it counts as digital text.
const SENTENCE: &str = "The warehouse in Surabaya ships every order within two working days.";
const FAKE_JPEG: &[u8] = b"\xff\xd8\xff fake page";

/// A directory for one test: fake tools, what they record, and the extractor's work root.
struct Lab {
    root: PathBuf,
    tools: Tools,
    limits: Limits,
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

impl Lab {
    /// Tools that read one page with [`SENTENCE`] on it.
    fn fake() -> TestResult<Self> {
        let root = std::env::temp_dir().join(format!("rantai-it-upload-{}", Uuid::now_v7()));
        std::fs::create_dir_all(root.join("work"))?;
        let mut lab = Self {
            tools: Tools::default(),
            limits: Limits::default(),
            root,
        };
        lab.tools.pdfinfo = lab.script(
            "pdfinfo",
            "echo 'Pages:           1'\n\
             echo 'Page    1 MediaBox:      0.00     0.00   612.00   792.00'",
        )?;
        lab.tools.pdftotext = lab.script("pdftotext", &format!("echo '{SENTENCE}'"))?;
        lab.tools.pdftoppm = lab.script("pdftoppm", "printf '\\377\\330\\377 fake page'")?;
        lab.tools.unzip = lab.script("unzip", &format!("echo '<w:t>{SENTENCE}</w:t>'"))?;
        Ok(lab)
    }

    /// The tools on this machine, or `None` with the reason when they are missing.
    fn real() -> TestResult<Option<Self>> {
        for tool in ["pdfinfo", "pdftotext", "pdftoppm", "unzip"] {
            if std::process::Command::new(tool).arg("-v").output().is_err() {
                assert!(
                    std::env::var("CI").is_err(),
                    "{tool} must be installed in CI"
                );
                eprintln!("skipped with the real tools: {tool} is not installed");
                return Ok(None);
            }
        }
        let mut lab = Self::fake()?;
        lab.tools = Tools::default();
        Ok(Some(lab))
    }

    /// Writes a tool that first notes its process id and arguments. `$dir` is the lab's directory.
    fn script(&self, name: &str, body: &str) -> TestResult<PathBuf> {
        let path = self.root.join(name);
        let dir = self.root.display();
        std::fs::write(
            &path,
            format!("#!/bin/sh\ndir='{dir}'\necho \"$$ $*\" >> \"$dir/{name}.log\"\n{body}\n"),
        )?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        Ok(path)
    }

    fn extractor(&self) -> FileExtractor {
        FileExtractor::new(
            self.tools.clone(),
            self.limits.clone(),
            self.root.join("work"),
        )
    }

    /// Process id and arguments of every run of a fake tool so far.
    fn runs(&self, name: &str) -> Vec<(String, String)> {
        std::fs::read_to_string(self.root.join(format!("{name}.log")))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(pid, args)| (pid.to_owned(), args.to_owned()))
            .collect()
    }

    fn work_dirs(&self) -> TestResult<usize> {
        Ok(std::fs::read_dir(self.root.join("work"))?.count())
    }

    /// No work directory and no process of a fake tool is left. A zombie still has a `/proc` entry,
    /// so this also proves that the process was waited for.
    fn assert_clean(&self) -> TestResult {
        assert_eq!(self.work_dirs()?, 0, "work directories left");
        for tool in ["pdfinfo", "pdftotext", "pdftoppm", "unzip"] {
            for (pid, _) in self.runs(tool) {
                assert!(!Path::new("/proc").join(&pid).exists(), "{tool} {pid} left");
            }
        }
        Ok(())
    }
}

/// Polls until `done`, for something another process or task does.
async fn eventually(what: &str, done: impl Fn() -> bool) -> TestResult {
    for _ in 0..500 {
        if done() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err(format!("never happened: {what}").into())
}

/// A PDF with one page for each `(text, width, height)` in points; an empty text is a blank page. The
/// crop box, the size a reader shows, is always Letter.
fn pdf(pages: &[(&str, u32, u32)]) -> Vec<u8> {
    let kids: Vec<String> = (0..pages.len())
        .map(|i| format!("{} 0 R", 4 + 2 * i))
        .collect();
    let mut objects = vec![
        "<</Type/Catalog/Pages 2 0 R>>".to_owned(),
        format!(
            "<</Type/Pages/Kids[{}]/Count {}>>",
            kids.join(" "),
            pages.len()
        ),
        "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>".to_owned(),
    ];
    for (i, (text, width, height)) in pages.iter().enumerate() {
        let draw = format!("BT /F1 12 Tf 20 20 Td ({text}) Tj ET");
        objects.push(format!(
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 {width} {height}]/CropBox[0 0 612 792]\
             /Contents {} 0 R/Resources<</Font<</F1 3 0 R>>>>>>",
            5 + 2 * i
        ));
        objects.push(format!(
            "<</Length {}>>stream\n{draw}\nendstream",
            draw.len()
        ));
    }
    let mut out = "%PDF-1.4\n".to_owned();
    let mut xref = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for (i, object) in objects.iter().enumerate() {
        xref.push_str(&format!("{:010} 00000 n \n", out.len()));
        out.push_str(&format!("{} 0 obj\n{object}\nendobj\n", i + 1));
    }
    let start = out.len();
    out.push_str(&format!(
        "{xref}trailer<</Size {}/Root 1 0 R>>\nstartxref\n{start}\n%%EOF",
        objects.len() + 1
    ));
    out.into_bytes()
}

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(u32::MAX, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |c, _| {
            (c >> 1) ^ if c & 1 == 1 { 0xedb8_8320 } else { 0 }
        })
    })
}

/// A zip entry: its name, its bytes in the archive, the compression method, and the size and
/// checksum it claims once unpacked.
struct Entry<'a> {
    name: &'a str,
    data: Vec<u8>,
    method: u16,
    size: u32,
    crc: u32,
}

impl<'a> Entry<'a> {
    fn stored(name: &'a str, text: &str) -> TestResult<Self> {
        Ok(Self {
            name,
            data: text.as_bytes().to_vec(),
            method: 0,
            size: u32::try_from(text.len())?,
            crc: crc32(text.as_bytes()),
        })
    }

    /// `repeats` × 258 letters, deflated about 160 to 1: one literal, then back-references to it.
    fn bomb(name: &'a str, repeats: u32) -> Self {
        let mut bits = Bits::default();
        bits.push(0b011, 3); // the last block, with the fixed Huffman codes
        bits.push_code(u32::from(b'x') + 0x30, 8);
        for _ in 0..repeats {
            bits.push_code(0b1100_0101, 8); // length 258
            bits.push_code(0, 5); // distance 1
        }
        bits.push_code(0, 7); // end of block
        bits.push(0, 7);
        Self {
            name,
            data: bits.out,
            method: 8,
            size: repeats * 258 + 1,
            crc: 0, // only checked at the end, which no test should wait for
        }
    }
}

#[derive(Default)]
struct Bits {
    out: Vec<u8>,
    pending: u32,
    count: u32,
}

impl Bits {
    fn push(&mut self, value: u32, count: u32) {
        self.pending |= value << self.count;
        self.count += count;
        while self.count >= 8 {
            self.out.extend(self.pending.to_le_bytes().first());
            self.pending >>= 8;
            self.count -= 8;
        }
    }

    /// Huffman codes are packed from their most significant bit.
    fn push_code(&mut self, code: u32, count: u32) {
        self.push(code.reverse_bits() >> (32 - count), count);
    }
}

fn zip(entries: &[Entry<'_>]) -> TestResult<Vec<u8>> {
    let mut out = Vec::new();
    let mut directory = Vec::new();
    for entry in entries {
        let offset = u32::try_from(out.len())?;
        let mut common = Vec::new();
        common.extend(20_u16.to_le_bytes());
        common.extend(0_u16.to_le_bytes());
        common.extend(entry.method.to_le_bytes());
        common.extend(0_u32.to_le_bytes());
        common.extend(entry.crc.to_le_bytes());
        common.extend(u32::try_from(entry.data.len())?.to_le_bytes());
        common.extend(entry.size.to_le_bytes());
        common.extend(u16::try_from(entry.name.len())?.to_le_bytes());
        common.extend(0_u16.to_le_bytes());
        out.extend(b"PK\x03\x04");
        out.extend(&common);
        out.extend(entry.name.as_bytes());
        out.extend(&entry.data);
        directory.extend(b"PK\x01\x02");
        directory.extend(20_u16.to_le_bytes());
        directory.extend(&common);
        directory.extend([0_u8; 10]);
        directory.extend(offset.to_le_bytes());
        directory.extend(entry.name.as_bytes());
    }
    let start = u32::try_from(out.len())?;
    let count = u16::try_from(entries.len())?;
    out.extend(&directory);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(count.to_le_bytes());
    out.extend(count.to_le_bytes());
    out.extend(u32::try_from(directory.len())?.to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend(0_u16.to_le_bytes());
    Ok(out)
}

fn docx(text: &str) -> TestResult<Vec<u8>> {
    let xml = format!("<w:document><w:p><w:t>{text}</w:t></w:p></w:document>");
    zip(&[Entry::stored("word/document.xml", &xml)?])
}

/// Cut in the middle: the directory at the end, which `unzip` starts from, is gone.
fn damaged_docx() -> TestResult<Vec<u8>> {
    let mut bytes = docx(SENTENCE)?;
    bytes.truncate(bytes.len() / 2);
    Ok(bytes)
}
