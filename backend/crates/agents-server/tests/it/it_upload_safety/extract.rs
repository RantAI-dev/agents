use super::*;

use std::time::Instant;

use agents_server::routes_workspace::file_extract::{ExtractedFile, Pages, Unreadable};
use axum::body::Bytes;

const FOREVER: &str = "exec yes '<w:t>more</w:t>'";
/// Far below the ten seconds a command gets, so a tool that was only timed out fails here.
const QUICK: Duration = Duration::from_secs(5);

async fn read(
    extractor: &FileExtractor,
    name: &str,
    bytes: Vec<u8>,
    pages: Pages,
) -> TestResult<ExtractedFile> {
    extractor
        .extract(name, &Bytes::from(bytes), pages)
        .await
        .ok_or_else(|| format!("{name} was not accepted").into())
}

fn text(file: &ExtractedFile) -> TestResult<&str> {
    Ok(file.text.as_deref().map_err(|why| why.message())?)
}

/// Width and height from a JPEG's frame header.
fn jpeg_size(jpeg: &[u8]) -> TestResult<(u16, u16)> {
    let at = jpeg
        .windows(3)
        .position(|w| w == b"\xff\xc0\x00")
        .ok_or("no frame header")?;
    let side = |offset: usize| -> TestResult<u16> {
        let raw = jpeg.get(at + offset..at + offset + 2).ok_or("cut")?;
        Ok(u16::from_be_bytes(raw.try_into()?))
    };
    Ok((side(7)?, side(5)?))
}

/// Children of this process called `name`, zombies included.
fn children(name: &str) -> TestResult<usize> {
    let me = format!(" {} ", std::process::id());
    let mut count = 0;
    for entry in std::fs::read_dir("/proc")?.flatten() {
        let stat = std::fs::read_to_string(entry.path().join("stat")).unwrap_or_default();
        // `pid (comm) state ppid …`
        let Some((head, tail)) = stat.rsplit_once(')') else {
            continue;
        };
        count += usize::from(
            head.ends_with(&format!("({name}"))
                && tail.get(2..).is_some_and(|t| t.starts_with(&me)),
        );
    }
    Ok(count)
}

#[tokio::test]
async fn a_tool_that_never_stops_is_cut_at_the_limit() -> TestResult {
    let mut lab = Lab::fake()?;
    lab.limits.office_xml_bytes = 64 * 1024;
    lab.limits.page_text_bytes = 64 * 1024;
    lab.limits.text_chars = usize::MAX;
    lab.tools.unzip = lab.script("unzip", FOREVER)?;
    lab.tools.pdftotext = lab.script("pdftotext", FOREVER)?;
    for (name, bytes) in [("a.docx", docx("x")?), ("a.pdf", pdf(&[("x", 612, 792)]))] {
        let start = Instant::now();
        let file = read(&lab.extractor(), name, bytes, Pages::TextOnly).await?;
        assert!(start.elapsed() < QUICK, "{name}: {:?}", start.elapsed());
        let text = text(&file)?;
        assert!(text.contains("more"), "{name}");
        // The page header is ours and comes on top.
        assert!(text.len() <= 64 * 1024 + 32, "{name}: {}", text.len());
    }
    assert_eq!(
        (lab.runs("unzip").len(), lab.runs("pdftotext").len()),
        (1, 1)
    );
    lab.assert_clean()
}

#[tokio::test]
async fn a_small_archive_that_expands_to_a_gigabyte_is_cut_at_the_limit() -> TestResult {
    let Some(mut lab) = Lab::real()? else {
        return Ok(());
    };
    lab.limits.office_xml_bytes = 64 * 1024;
    lab.limits.text_chars = usize::MAX;
    // A name of its own, so a look at the process list finds this test's `unzip` only.
    let name = format!("uz{}", std::process::id());
    lab.tools.unzip = lab.root.join(&name);
    let real = std::process::Command::new("sh")
        .args(["-c", "command -v unzip"])
        .output()?;
    std::os::unix::fs::symlink(String::from_utf8(real.stdout)?.trim(), &lab.tools.unzip)?;

    let bomb = zip(&[Entry::bomb("word/document.xml", 4_200_000)])?;
    assert!(bomb.len() < 8 * 1024 * 1024, "{}", bomb.len());
    let file = read(&lab.extractor(), "bomb.docx", bomb, Pages::Visual).await?;
    assert_eq!(text(&file)?.len(), 64 * 1024);
    assert_eq!(children(&name)?, 0);
    lab.assert_clean()
}

#[tokio::test]
async fn normal_files_are_read_in_full() -> TestResult {
    let mut lab = Lab::fake()?;
    let file = read(
        &lab.extractor(),
        "a.md",
        "Grüße & <b>".into(),
        Pages::Visual,
    )
    .await?;
    assert_eq!(text(&file)?, "Grüße & <b>");
    lab.limits.text_chars = 3;
    let file = read(&lab.extractor(), "a.md", "Grüße".into(), Pages::Visual).await?;
    assert_eq!(text(&file)?, "Grü");
    // Output cut inside a character loses that character and nothing else.
    lab.limits = Limits::default();
    lab.tools.unzip = lab.script("unzip", "printf 'Gr\\303\\274\\303\\237e'")?;
    lab.limits.office_xml_bytes = 5;
    let file = read(&lab.extractor(), "a.docx", docx("x")?, Pages::Visual).await?;
    assert_eq!(text(&file)?, "Grü");

    let Some(lab) = Lab::real()? else {
        return Ok(());
    };
    let extractor = lab.extractor();
    let sheet = zip(&[
        Entry::stored("xl/worksheets/sheet1.xml", "<c><v>42</v></c>")?,
        Entry::stored("xl/sharedStrings.xml", "<si><t>Harga &amp; stok</t></si>")?,
        Entry::stored("docProps/app.xml", "<a>hidden</a>")?,
    ])?;
    let slides = zip(&[
        Entry::stored("ppt/slides/slide1.xml", "<a:t>One</a:t>")?,
        Entry::stored("ppt/slides/slide2.xml", "<a:t>Two</a:t>")?,
    ])?;
    for (name, bytes, expected) in [
        ("a.docx", docx(SENTENCE)?, SENTENCE),
        ("a.xlsx", sheet, "42 Harga & stok"),
        ("a.pptx", slides, "One Two"),
    ] {
        let file = read(&extractor, name, bytes, Pages::Visual).await?;
        assert_eq!(text(&file)?, expected, "{name}");
    }
    let two = pdf(&[(SENTENCE, 612, 792), ("", 612, 792)]);
    let file = read(&extractor, "a.pdf", two, Pages::Visual).await?;
    assert_eq!(text(&file)?, format!("--- Page 1 ---\n{SENTENCE}\n"));
    assert_eq!(file.page_count, 2);
    let drawn: Vec<u32> = file.visual_pages.iter().map(|(page, _)| *page).collect();
    assert_eq!(drawn, [2]);
    lab.assert_clean()
}

#[tokio::test]
async fn a_page_image_over_the_limit_is_left_out_not_cut() -> TestResult {
    let mut lab = Lab::fake()?;
    lab.tools.pdftotext = lab.script("pdftotext", "echo short")?;
    let page = || pdf(&[("short", 612, 792)]);
    let len = FAKE_JPEG.len();
    // At the limit the image is whole; one byte less and there is none.
    for (limit, expected) in [(len, vec![(1, FAKE_JPEG.to_vec())]), (len - 1, vec![])] {
        lab.limits.page_jpeg_bytes = limit;
        let file = read(&lab.extractor(), "a.pdf", page(), Pages::Visual).await?;
        assert_eq!(file.visual_pages, expected, "{limit}");
        assert!(text(&file)?.contains("short"));
    }
    lab.tools.pdftoppm = lab.script("pdftoppm", "exec yes")?;
    let start = Instant::now();
    let file = read(&lab.extractor(), "a.pdf", page(), Pages::Visual).await?;
    assert!(file.visual_pages.is_empty());
    assert!(start.elapsed() < QUICK, "{:?}", start.elapsed());
    lab.assert_clean()
}

#[tokio::test]
async fn a_page_decides_its_size_only_up_to_the_pixel_limit() -> TestResult {
    let mut lab = Lab::fake()?;
    lab.tools.pdftotext = lab.script("pdftotext", "true")?;
    let size = "echo 'Pages: 1'; echo 'Page    1 size:  612 x 792 pts (letter)'";
    for (info, flag) in [
        // Letter and A2 are drawn as before.
        (
            format!("{size}; echo 'Page    1 MediaBox: 0.00 0.00 612.00 792.00'"),
            "-r 150",
        ),
        (
            format!("{size}; echo 'Page    1 MediaBox: 0.00 0.00 1190.55 1683.78'"),
            "-r 150",
        ),
        (
            format!("{size}; echo 'Page    1 MediaBox: 0.00 0.00 99.00 14400.00'"),
            "-scale-to 4096",
        ),
        // Nothing known about the page, or an answer too long to trust.
        (size.to_owned(), "-scale-to 4096"),
        ("exit 1".to_owned(), "-scale-to 4096"),
        (
            "echo 'Page    1 MediaBox: 0 0 9 9'; exec yes".to_owned(),
            "-scale-to 4096",
        ),
    ] {
        lab.tools.pdfinfo = lab.script("pdfinfo", &info)?;
        let file = read(&lab.extractor(), "a.pdf", pdf(&[("", 9, 9)]), Pages::Visual).await?;
        assert_eq!(file.visual_pages.len(), 1);
        let runs = lab.runs("pdftoppm");
        let (_, args) = runs.last().ok_or("not drawn")?;
        assert!(
            args.contains(&format!("quality=82 {flag} -f 1")),
            "{info}: {args}"
        );
    }

    let Some(lab) = Lab::real()? else {
        return Ok(());
    };
    // The second page shows a small crop box and is drawn at 14,400 points, 30,000 pixels.
    let pages = pdf(&[("", 612, 792), ("", 14_400, 7_200)]);
    let file = read(&lab.extractor(), "a.pdf", pages, Pages::Visual).await?;
    let sizes: Vec<_> = file
        .visual_pages
        .iter()
        .map(|(_, jpeg)| jpeg_size(jpeg))
        .collect::<TestResult<_>>()?;
    assert_eq!(sizes, [(1275, 1650), (4096, 2048)]);
    Ok(())
}

#[tokio::test]
async fn a_timeout_or_a_cancelled_upload_leaves_nothing_behind() -> TestResult {
    let mut lab = Lab::fake()?;
    lab.tools.unzip = lab.script("unzip", "exec sleep 60")?;
    lab.limits.command_timeout = Duration::from_millis(300);
    let file = read(&lab.extractor(), "a.docx", docx("x")?, Pages::Visual).await?;
    assert_eq!(file.text, Err(Unreadable::Failed));
    assert_eq!(lab.runs("unzip").len(), 1);
    lab.assert_clean()?;

    lab.limits.command_timeout = Duration::from_secs(60);
    let extractor = lab.extractor();
    let bytes = docx("x")?;
    let upload = tokio::spawn(async move {
        let _ = read(&extractor, "a.docx", bytes, Pages::Visual).await;
    });
    eventually("the tool runs", || lab.runs("unzip").len() == 2).await?;
    assert_eq!(lab.work_dirs()?, 1, "the work directory should exist now");
    upload.abort();
    assert!(upload.await.is_err());
    // The directory goes with the future; the killed process is collected by the runtime.
    assert_eq!(lab.work_dirs()?, 0);
    let pid = lab.runs("unzip").pop().ok_or("no run")?.0;
    eventually("the tool ended", || !Path::new("/proc").join(&pid).exists()).await?;
    lab.assert_clean()
}

#[tokio::test]
async fn a_slow_file_gives_its_place_up() -> TestResult {
    let mut lab = Lab::fake()?;
    lab.tools.pdfinfo = lab.script("pdfinfo", "echo 'Pages: 40'")?;
    lab.tools.pdftotext = lab.script("pdftotext", "echo page; sleep 0.2")?;
    lab.limits.file_timeout = Duration::from_millis(500);
    let file = read(
        &lab.extractor(),
        "a.pdf",
        pdf(&[("", 9, 9)]),
        Pages::TextOnly,
    )
    .await?;
    // What was read in time stays, as with any other limit.
    assert!(text(&file)?.contains("page"));
    let pages = lab.runs("pdftotext").len();
    assert!((1..=3).contains(&pages), "{pages} pages");
    lab.assert_clean()
}

#[tokio::test]
async fn uploads_wait_for_a_place_and_none_fails() -> TestResult {
    let mut lab = Lab::fake()?;
    lab.limits.concurrent = 2;
    lab.tools.unzip = lab.script(
        "unzip",
        "echo start >> \"$dir/order\"; sleep 0.1; echo end >> \"$dir/order\"; echo '<t>ok</t>'",
    )?;
    let extractor = std::sync::Arc::new(lab.extractor());
    let mut uploads = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let extractor = std::sync::Arc::clone(&extractor);
        let bytes = Bytes::from(docx("x")?);
        uploads.spawn(async move { extractor.extract("a.docx", &bytes, Pages::Visual).await });
    }
    while let Some(file) = uploads.join_next().await {
        assert_eq!(file?.ok_or("not accepted")?.text.as_deref(), Ok("ok"));
    }
    let (mut running, mut most) = (0_i32, 0);
    for line in std::fs::read_to_string(lab.root.join("order"))?.lines() {
        running += if line == "start" { 1 } else { -1 };
        most = most.max(running);
    }
    assert_eq!((running, most), (0, 2));
    lab.assert_clean()
}

#[tokio::test]
async fn the_outcome_says_whether_the_file_was_read() -> TestResult {
    const GONE: &str = "/nonexistent/tool";
    let mut missing = Lab::fake()?;
    missing.tools = Tools {
        pdfinfo: GONE.into(),
        pdftotext: GONE.into(),
        pdftoppm: GONE.into(),
        unzip: GONE.into(),
    };
    let page = || pdf(&[(SENTENCE, 612, 792)]);
    for (name, bytes) in [("a.pdf", page()), ("a.docx", docx(SENTENCE)?)] {
        let file = read(&missing.extractor(), name, bytes, Pages::Visual).await?;
        assert_eq!(file.text, Err(Unreadable::Failed), "{name}");
        assert!(file.visual_pages.is_empty(), "{name}");
    }
    missing.assert_clean()?;

    let mut fake = Lab::fake()?;
    for (name, bytes) in [("a.pdf", page()), ("a.docx", docx(SENTENCE)?)] {
        let file = read(&fake.extractor(), name, bytes, Pages::Visual).await?;
        assert!(text(&file)?.contains(SENTENCE), "{name}");
    }
    let cases = [
        ("echo ' '", Unreadable::NoText),
        ("exit 1", Unreadable::Failed),
    ];
    for (body, expected) in cases {
        fake.tools.pdftotext = fake.script("pdftotext", body)?;
        let file = read(&fake.extractor(), "a.pdf", page(), Pages::TextOnly).await?;
        assert_eq!(file.text, Err(expected), "{body}");
        assert!(file.visual_pages.is_empty(), "no page was asked for");
    }
    assert!(fake.runs("pdftoppm").is_empty());
    // unzip: read, read with a warning, nothing of that name in a sound archive, damaged.
    for (body, expected) in [
        ("exit 0", Unreadable::NoText),
        ("exit 1", Unreadable::NoText),
        ("exit 11", Unreadable::NoText),
        ("exit 9", Unreadable::Failed),
    ] {
        fake.tools.unzip = fake.script("unzip", body)?;
        let file = read(&fake.extractor(), "a.docx", docx("x")?, Pages::Visual).await?;
        assert_eq!(file.text, Err(expected), "{body}");
    }

    let Some(real) = Lab::real()? else {
        return Ok(());
    };
    for (name, bytes, expected) in [
        ("a.docx", damaged_docx()?, Unreadable::Failed),
        ("a.docx", docx("")?, Unreadable::NoText),
        ("a.pdf", b"%PDF-1.4\ngarbage".to_vec(), Unreadable::Failed),
        ("a.pdf", pdf(&[("", 612, 792)]), Unreadable::NoText),
        ("a.png", b"\x89PNG\r\n\x1a\n".to_vec(), Unreadable::NoText),
        ("a.txt", b" \n ".to_vec(), Unreadable::NoText),
    ] {
        let file = read(&real.extractor(), name, bytes, Pages::TextOnly).await?;
        assert_eq!(file.text, Err(expected), "{name}");
    }
    real.assert_clean()
}
