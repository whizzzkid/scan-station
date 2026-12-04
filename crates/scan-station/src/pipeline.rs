//! Native scan engine: `scanimage --batch` writes one PNM per page, then this
//! module drops blank pages, encodes the rest, and assembles the PDF in-process.
//!
//! It replaces `sane-scan-pdf`'s `convert` → `pnmtops` → `ps2pdf` → `pdfunite`
//! chain. Pages are streamed row by row: blank detection is one pass over the
//! file and encoding a second, so a page is never held decoded in memory (a
//! 600 DPI color letter page is ~100MB raw).

use crate::config::{PageOrder, ScanConfig};
use crate::error::{Result, ScanStationError};
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};
use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::Output;
use tokio::process::Command;

/// `SANE_STATUS_NO_DOCS`: `scanimage` exit status once the feeder runs dry.
const EXIT_NO_DOCS: i32 = 7;

/// File name pattern handed to `scanimage --batch`; `%04d` keeps names sortable.
const PAGE_PATTERN: &str = "page-%04d.pnm";

/// PDF user-space units per inch.
const POINTS_PER_INCH: f64 = 72.0;

/// Longest numeric header token accepted; `u32::MAX` has 10 digits.
const MAX_HEADER_TOKEN_LEN: usize = 10;

/// Largest JPEG dimension (the format stores width and height as `u16`).
const MAX_JPEG_DIMENSION: u32 = 65_535;

/// Page-processing settings shared by every page of one scan.
#[derive(Debug, Clone, Copy)]
pub struct PageOptions {
    pub dpi: u32,
    pub white_threshold: f64,
    pub jpeg_quality: u8,
    pub rotate: u16,
    pub page_order: PageOrder,
}

impl PageOptions {
    #[must_use]
    pub fn from_config(config: &ScanConfig) -> Self {
        Self {
            dpi: config.dpi,
            white_threshold: config.white_threshold,
            jpeg_quality: config.jpeg_quality,
            rotate: config.rotate,
            page_order: config.page_order,
        }
    }
}

/// Scan with `scanimage --batch` and write the finished PDF to `output`.
///
/// Page images go to a sibling `<output>.pages` directory that is removed
/// afterwards, whether or not the scan succeeds.
///
/// # Errors
///
/// Returns [`ScanStationError::Scan`] if `scanimage` cannot be spawned, the
/// feeder is empty, every page is blank, or a page cannot be decoded or
/// written; [`ScanStationError::Command`] if `scanimage` fails with a status
/// other than [`EXIT_NO_DOCS`]; or [`ScanStationError::Io`] for filesystem
/// errors.
pub async fn run(config: &ScanConfig, output: &Path) -> Result<()> {
    let batch_dir = BatchDir::create(output.with_extension("pages")).await?;

    let scan_output = scanimage(config, batch_dir.path()).await?;
    crate::scan::log_program_output(&scan_output);
    let pages = collect_pages(batch_dir.path())?;
    check_scanimage_status(&scan_output, pages.len())?;
    tracing::info!(pages = pages.len(), "scanimage finished");

    let options = PageOptions::from_config(config);
    let target = output.to_path_buf();
    tokio::task::spawn_blocking(move || build_pdf(&pages, &options, &target))
        .await
        .map_err(|e| ScanStationError::Scan(format!("PDF assembly task failed: {e}")))??;
    Ok(())
}

/// Page directories older than this are leftovers from a killed run (`Drop`
/// never ran). Younger ones may belong to a scan still in progress.
const STALE_BATCH_DIR_AGE: std::time::Duration = std::time::Duration::from_hours(1);

/// Temporary page directory, removed on drop so no exit path leaks pages.
struct BatchDir(PathBuf);

impl BatchDir {
    async fn create(path: PathBuf) -> Result<Self> {
        // A same-named directory from a crashed run would add its pages to this scan.
        if tokio::fs::metadata(&path).await.is_ok() {
            tokio::fs::remove_dir_all(&path).await?;
        }
        if let Some(parent) = path.parent() {
            sweep_stale_batch_dirs(parent, STALE_BATCH_DIR_AGE).await;
        }
        tokio::fs::create_dir_all(&path).await?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

/// Best-effort removal of `*.pages` directories older than `max_age` in `dir`.
async fn sweep_stale_batch_dirs(dir: &Path, max_age: std::time::Duration) {
    let Ok(mut entries) = tokio::fs::read_dir(dir).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        let is_stale = path.extension().is_some_and(|ext| ext == "pages")
            && entry.metadata().await.is_ok_and(|meta| {
                meta.is_dir()
                    && meta
                        .modified()
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .is_some_and(|age| age >= max_age)
            });
        if is_stale {
            match tokio::fs::remove_dir_all(&path).await {
                Ok(()) => tracing::info!(path = %path.display(), "removed stale page directory"),
                Err(e) => {
                    tracing::warn!(path = %path.display(), "failed to remove stale page directory: {e}");
                }
            }
        }
    }
}

impl Drop for BatchDir {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            tracing::warn!(path = %self.0.display(), "failed to remove page directory: {e}");
        }
    }
}

async fn scanimage(config: &ScanConfig, batch_dir: &Path) -> Result<Output> {
    let args = scanimage_args(config, batch_dir)?;
    tracing::info!(
        program = %config.scanimage_program,
        args = %args.join(" "),
        "starting native scan"
    );
    Command::new(&config.scanimage_program)
        .args(&args)
        .output()
        .await
        .map_err(|e| {
            ScanStationError::Scan(format!(
                "failed to execute {}: {e}",
                config.scanimage_program
            ))
        })
}

fn scanimage_args(config: &ScanConfig, batch_dir: &Path) -> Result<Vec<String>> {
    let dir = batch_dir.to_str().ok_or_else(|| {
        ScanStationError::Scan(format!(
            "page directory {} is not valid UTF-8",
            batch_dir.display()
        ))
    })?;
    // `--batch` is a printf format: a literal `%` in the directory must be doubled.
    let pattern = format!("{}/{PAGE_PATTERN}", dir.replace('%', "%%"));
    let mut args = vec![
        format!("--batch={pattern}"),
        "--format=pnm".to_owned(),
        "-d".to_owned(),
        config.vendor.clone(),
    ];
    if !config.source.trim().is_empty() {
        args.extend(["--source".to_owned(), config.source.clone()]);
    }
    args.extend([
        "--resolution".to_owned(),
        config.dpi.to_string(),
        "--mode".to_owned(),
        config.mode.clone(),
    ]);
    args.extend(config.driver_options.iter().cloned());
    Ok(args)
}

/// Exit 0 or [`EXIT_NO_DOCS`] is a finished batch; either is a failure when no
/// page was written, because the feeder was empty.
fn check_scanimage_status(output: &Output, pages: usize) -> Result<()> {
    match output.status.code() {
        Some(0 | EXIT_NO_DOCS) if pages > 0 => Ok(()),
        Some(0 | EXIT_NO_DOCS) => Err(ScanStationError::Scan(
            "scanimage produced no pages (feeder empty?)".into(),
        )),
        _ => Err(crate::scan::command_error(output)),
    }
}

/// Non-empty `page-*.pnm` files in scan order. `scanimage` can leave an empty
/// file behind for the attempt that found the feeder empty.
fn collect_pages(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut pages = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("page-") && name.ends_with(".pnm") && entry.metadata()?.len() > 0 {
            pages.push(entry.path());
        }
    }
    pages.sort();
    Ok(pages)
}

/// Drop blank pages, encode the rest, and write one PDF to `output`.
/// Returns the number of pages kept.
///
/// # Errors
///
/// Returns [`ScanStationError::Scan`] if a page is malformed, every page is
/// blank, or the PDF cannot be written.
pub fn build_pdf(pages: &[PathBuf], options: &PageOptions, output: &Path) -> Result<usize> {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let mut kids: Vec<Object> = Vec::with_capacity(pages.len());

    for path in pages {
        let white = white_percent(path)?;
        if white > options.white_threshold {
            tracing::info!(page = %path.display(), white_percent = white, "skipping blank page");
            continue;
        }
        let image = encode_page(path, options.jpeg_quality)?;
        tracing::debug!(
            page = %path.display(),
            white_percent = white,
            width = image.width,
            height = image.height,
            bytes = image.data.len(),
            "encoded page"
        );
        kids.push(add_page(&mut doc, pages_id, image, options).into());
    }

    if kids.is_empty() {
        return Err(ScanStationError::Scan(format!(
            "all {} scanned pages were blank",
            pages.len()
        )));
    }
    if options.page_order == PageOrder::Reverse {
        kids.reverse();
    }

    let count = kids.len();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => i64::try_from(count).unwrap_or(i64::MAX),
        }),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);

    let tmp = output.with_extension("pdf.tmp");
    doc.save(&tmp)
        .map_err(|e| write_error(output, &e))
        .and_then(|_| std::fs::rename(&tmp, output).map_err(|e| write_error(output, &e)))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })?;

    tracing::info!(
        output = %output.display(),
        pages = count,
        skipped = pages.len() - count,
        "assembled PDF"
    );
    Ok(count)
}

fn write_error(output: &Path, err: &dyn std::fmt::Display) -> ScanStationError {
    ScanStationError::Scan(format!("failed to write {}: {err}", output.display()))
}

fn add_page(
    doc: &mut Document,
    pages_id: ObjectId,
    image: EncodedImage,
    options: &PageOptions,
) -> ObjectId {
    let width_pt = f64::from(image.width) * POINTS_PER_INCH / f64::from(options.dpi);
    let height_pt = f64::from(image.height) * POINTS_PER_INCH / f64::from(options.dpi);

    let mut xobject = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => i64::from(image.width),
        "Height" => i64::from(image.height),
        "ColorSpace" => image.color_space,
        "BitsPerComponent" => image.bits_per_component,
        "Filter" => image.filter,
    };
    if image.invert {
        // PBM stores 1 as black; PDF DeviceGray maps sample 0 to black.
        xobject.set("Decode", vec![1.into(), 0.into()]);
    }
    let image_id = doc.add_object(Stream::new(xobject, image.data).with_compression(false));

    let content = format!("q {width_pt:.4} 0 0 {height_pt:.4} 0 0 cm /Im0 Do Q\n");
    let content_id = doc.add_object(Stream::new(Dictionary::new(), content.into_bytes()));

    doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), width_pt.into(), height_pt.into()],
        "Rotate" => i64::from(options.rotate),
        "Contents" => content_id,
        "Resources" => dictionary! {
            "XObject" => dictionary! { "Im0" => image_id },
        },
    })
}

/// PNM flavors `scanimage --format=pnm` writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PnmKind {
    /// P4: packed 1-bit rows, 1 = black (Lineart).
    Bitmap,
    /// P5: one sample per pixel (Gray).
    Gray,
    /// P6: three samples per pixel (Color).
    Rgb,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PnmHeader {
    kind: PnmKind,
    width: u32,
    height: u32,
    /// Largest sample value; 1 for P4.
    maxval: u16,
}

impl PnmHeader {
    fn channels(self) -> usize {
        match self.kind {
            PnmKind::Bitmap | PnmKind::Gray => 1,
            PnmKind::Rgb => 3,
        }
    }

    fn bytes_per_sample(self) -> usize {
        if self.maxval > 255 { 2 } else { 1 }
    }

    /// Bytes in one row of the raster, or `None` if it would overflow.
    fn row_bytes(self) -> Option<usize> {
        let width = usize::try_from(self.width).ok()?;
        match self.kind {
            PnmKind::Bitmap => Some(width.div_ceil(8)),
            PnmKind::Gray | PnmKind::Rgb => width
                .checked_mul(self.channels())?
                .checked_mul(self.bytes_per_sample()),
        }
    }
}

/// Row-at-a-time reader over a binary PNM file.
struct PnmReader {
    path: PathBuf,
    reader: BufReader<File>,
    header: PnmHeader,
    row: Vec<u8>,
    rows_read: u32,
}

impl PnmReader {
    fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).map_err(|e| pnm_error(path, &e))?;
        let mut reader = BufReader::new(file);
        let header = read_header(&mut reader).map_err(|reason| pnm_error(path, &reason))?;
        let row_bytes = header
            .row_bytes()
            .ok_or_else(|| pnm_error(path, &"image row size overflows"))?;
        // Check the raster fits in the file before sizing the row buffer from
        // the header, so a corrupt header fails cleanly instead of aborting on
        // a huge allocation.
        let body_len = reader
            .get_ref()
            .metadata()
            .and_then(|meta| Ok(meta.len().saturating_sub(reader.stream_position()?)))
            .map_err(|e| pnm_error(path, &e))?;
        let expected = u64::try_from(row_bytes)
            .ok()
            .and_then(|row| row.checked_mul(u64::from(header.height)));
        if expected.is_none_or(|needed| needed > body_len) {
            return Err(pnm_error(
                path,
                &format!(
                    "truncated: {}x{} image needs more than the {body_len} bytes present",
                    header.width, header.height
                ),
            ));
        }
        Ok(Self {
            path: path.to_path_buf(),
            reader,
            header,
            row: vec![0; row_bytes],
            rows_read: 0,
        })
    }

    /// The next raw row, or an error once the body ends early.
    fn next_row(&mut self) -> Result<&[u8]> {
        if self.rows_read >= self.header.height {
            return Err(pnm_error(&self.path, &"read past the last row"));
        }
        self.reader.read_exact(&mut self.row).map_err(|e| {
            let reason = if e.kind() == std::io::ErrorKind::UnexpectedEof {
                format!(
                    "truncated: expected {} rows, got {}",
                    self.header.height, self.rows_read
                )
            } else {
                e.to_string()
            };
            pnm_error(&self.path, &reason)
        })?;
        self.rows_read += 1;
        Ok(&self.row)
    }
}

fn pnm_error(path: &Path, reason: &dyn std::fmt::Display) -> ScanStationError {
    ScanStationError::Scan(format!("invalid page image {}: {reason}", path.display()))
}

/// Parse a binary PNM header, leaving `reader` at the first raster byte.
fn read_header<R: BufRead>(reader: &mut R) -> std::result::Result<PnmHeader, String> {
    let mut magic = [0u8; 2];
    reader
        .read_exact(&mut magic)
        .map_err(|_| "missing PNM magic number".to_owned())?;
    let kind = match &magic {
        b"P4" => PnmKind::Bitmap,
        b"P5" => PnmKind::Gray,
        b"P6" => PnmKind::Rgb,
        other => {
            return Err(format!(
                "unsupported PNM magic {:?}: expected P4, P5, or P6",
                String::from_utf8_lossy(other)
            ));
        }
    };
    let width = header_number(reader, "width")?;
    let height = header_number(reader, "height")?;
    let maxval = if kind == PnmKind::Bitmap {
        1
    } else {
        let raw = header_number(reader, "maxval")?;
        u16::try_from(raw)
            .ok()
            .filter(|&m| m > 0)
            .ok_or_else(|| format!("maxval {raw} out of range 1..=65535"))?
    };
    if width == 0 || height == 0 {
        return Err(format!("empty image {width}x{height}"));
    }
    Ok(PnmHeader {
        kind,
        width,
        height,
        maxval,
    })
}

/// Read one decimal header field, skipping whitespace and `#` comments, and
/// consume the single whitespace byte that terminates it.
fn header_number<R: BufRead>(reader: &mut R, field: &str) -> std::result::Result<u32, String> {
    let eof = || format!("header ends before {field}");
    let mut byte = next_byte(reader)?.ok_or_else(eof)?;
    loop {
        if byte == b'#' {
            while byte != b'\n' {
                byte = next_byte(reader)?.ok_or_else(eof)?;
            }
        } else if !byte.is_ascii_whitespace() {
            break;
        }
        byte = next_byte(reader)?.ok_or_else(eof)?;
    }

    let mut digits = String::new();
    loop {
        if !byte.is_ascii_digit() {
            return Err(format!("{field} is not a number"));
        }
        if digits.len() == MAX_HEADER_TOKEN_LEN {
            return Err(format!("{field} is too long"));
        }
        digits.push(char::from(byte));
        match next_byte(reader)? {
            Some(b) if b.is_ascii_whitespace() => break,
            Some(b) => byte = b,
            None => return Err(format!("header ends inside {field}")),
        }
    }
    digits
        .parse()
        .map_err(|_| format!("{field} {digits} is too large"))
}

fn next_byte<R: Read>(reader: &mut R) -> std::result::Result<Option<u8>, String> {
    let mut buf = [0u8; 1];
    match reader.read(&mut buf) {
        Ok(0) => Ok(None),
        Ok(_) => Ok(Some(buf[0])),
        Err(e) => Err(format!("header read failed: {e}")),
    }
}

/// Percentage of pixels whose every channel equals maxval. Matches
/// `ImageMagick`'s `-threshold 0` used by `sane-scan-pdf`: any non-white value
/// counts as ink.
fn white_percent(path: &Path) -> Result<f64> {
    let mut reader = PnmReader::open(path)?;
    let header = reader.header;
    let width = usize::try_from(header.width).unwrap_or(usize::MAX);
    let mut white: u64 = 0;
    for _ in 0..header.height {
        let row = reader.next_row()?;
        white += count_white(header, width, row);
    }
    let total = u64::from(header.width) * u64::from(header.height);
    #[allow(clippy::cast_precision_loss)] // pixel counts stay far below 2^52
    Ok(white as f64 * 100.0 / total as f64)
}

fn count_white(header: PnmHeader, width: usize, row: &[u8]) -> u64 {
    let white = match header.kind {
        PnmKind::Bitmap => {
            let full = width / 8;
            let ink_full: usize = row[..full].iter().map(|b| b.count_ones() as usize).sum();
            let tail_bits = width % 8;
            let ink_tail = if tail_bits == 0 {
                0
            } else {
                // Only the high `tail_bits` bits are pixels; the rest is padding.
                let mask = 0xFFu8 << (8 - tail_bits);
                (row[full] & mask).count_ones() as usize
            };
            width - ink_full - ink_tail
        }
        PnmKind::Gray | PnmKind::Rgb => {
            let sample = header.bytes_per_sample();
            let max = header.maxval.to_be_bytes();
            let max = &max[2 - sample..];
            row.chunks_exact(sample * header.channels())
                .filter(|pixel| pixel.chunks_exact(sample).all(|s| s == max))
                .count()
        }
    };
    u64::try_from(white).unwrap_or(u64::MAX)
}

/// One encoded image ready to embed as a PDF image `XObject`.
struct EncodedImage {
    width: u32,
    height: u32,
    color_space: &'static str,
    bits_per_component: i64,
    filter: &'static str,
    /// Whether the samples need `/Decode [1 0]`.
    invert: bool,
    data: Vec<u8>,
}

fn encode_page(path: &Path, jpeg_quality: u8) -> Result<EncodedImage> {
    let reader = PnmReader::open(path)?;
    match reader.header.kind {
        PnmKind::Bitmap => encode_flate(reader),
        PnmKind::Gray | PnmKind::Rgb => encode_jpeg(reader, jpeg_quality),
    }
}

/// Lineart: PBM rows are already PDF's 1-bit layout (MSB first, byte-aligned
/// rows), so they compress as-is.
fn encode_flate(mut reader: PnmReader) -> Result<EncodedImage> {
    let header = reader.header;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    for _ in 0..header.height {
        let row = reader.next_row()?;
        encoder
            .write_all(row)
            .map_err(|e| pnm_error(&reader.path, &e))?;
    }
    let data = encoder.finish().map_err(|e| pnm_error(&reader.path, &e))?;
    Ok(EncodedImage {
        width: header.width,
        height: header.height,
        color_space: "DeviceGray",
        bits_per_component: 1,
        filter: "FlateDecode",
        invert: true,
        data,
    })
}

fn encode_jpeg(reader: PnmReader, quality: u8) -> Result<EncodedImage> {
    let header = reader.header;
    let path = reader.path.clone();
    for (name, value) in [("width", header.width), ("height", header.height)] {
        if value > MAX_JPEG_DIMENSION {
            return Err(pnm_error(
                &path,
                &format!("{name} {value} exceeds the JPEG limit of {MAX_JPEG_DIMENSION}"),
            ));
        }
    }
    let source = PnmRows::new(reader);
    let mut data = Vec::new();
    jpeg_encoder::Encoder::new(&mut data, quality)
        .encode_image(&source)
        .map_err(|e| pnm_error(&path, &format!("JPEG encoding failed: {e}")))?;
    if let Some(err) = source.error.into_inner() {
        return Err(err);
    }
    let color_space = if header.kind == PnmKind::Rgb {
        "DeviceRGB"
    } else {
        "DeviceGray"
    };
    Ok(EncodedImage {
        width: header.width,
        height: header.height,
        color_space,
        bits_per_component: 8,
        filter: "DCTDecode",
        invert: false,
        data,
    })
}

/// Feeds PNM rows to the JPEG encoder on demand. The encoder pulls rows in
/// order (repeating the last one to pad the final block row), so only the
/// current row is ever decoded.
struct PnmRows {
    reader: RefCell<PnmReader>,
    /// Current row as 8-bit samples.
    row: RefCell<Vec<u8>>,
    row_index: Cell<Option<u16>>,
    /// First read error; `fill_buffers` cannot return one.
    error: RefCell<Option<ScanStationError>>,
}

impl PnmRows {
    fn new(reader: PnmReader) -> Self {
        let header = reader.header;
        let samples = usize::try_from(header.width).unwrap_or(0) * header.channels();
        Self {
            reader: RefCell::new(reader),
            row: RefCell::new(vec![0; samples]),
            row_index: Cell::new(None),
            error: RefCell::new(None),
        }
    }

    fn header(&self) -> PnmHeader {
        self.reader.borrow().header
    }

    /// Advance to row `y` unless it is already loaded. On error the previous
    /// row stays in place and the error is recorded for the caller.
    fn load(&self, y: u16) {
        if self.row_index.get() == Some(y) || self.error.borrow().is_some() {
            return;
        }
        let expected = self.row_index.get().map_or(0, |i| i + 1);
        if y != expected {
            let path = self.reader.borrow().path.clone();
            *self.error.borrow_mut() = Some(pnm_error(
                &path,
                &format!("encoder requested row {y} out of order (expected {expected})"),
            ));
            return;
        }
        let mut reader = self.reader.borrow_mut();
        let header = reader.header;
        match reader.next_row() {
            Ok(raw) => {
                to_8bit(header, raw, &mut self.row.borrow_mut());
                self.row_index.set(Some(y));
            }
            Err(e) => *self.error.borrow_mut() = Some(e),
        }
    }
}

/// Scale samples to 0–255; 16-bit samples are big-endian.
fn to_8bit(header: PnmHeader, raw: &[u8], out: &mut [u8]) {
    if header.maxval == 255 {
        out.copy_from_slice(raw);
        return;
    }
    let max = u32::from(header.maxval);
    let sample = header.bytes_per_sample();
    for (dst, src) in out.iter_mut().zip(raw.chunks_exact(sample)) {
        let value = if sample == 2 {
            u32::from(u16::from_be_bytes([src[0], src[1]]))
        } else {
            u32::from(src[0])
        };
        *dst = u8::try_from((value.min(max) * 255 + max / 2) / max).unwrap_or(u8::MAX);
    }
}

impl jpeg_encoder::ImageBuffer for &PnmRows {
    fn get_jpeg_color_type(&self) -> jpeg_encoder::JpegColorType {
        if self.header().kind == PnmKind::Rgb {
            jpeg_encoder::JpegColorType::Ycbcr
        } else {
            jpeg_encoder::JpegColorType::Luma
        }
    }

    // Dimensions are checked against MAX_JPEG_DIMENSION before encoding.
    fn width(&self) -> u16 {
        u16::try_from(self.header().width).unwrap_or(u16::MAX)
    }

    fn height(&self) -> u16 {
        u16::try_from(self.header().height).unwrap_or(u16::MAX)
    }

    fn fill_buffers(&self, y: u16, buffers: &mut [Vec<u8>; 4]) {
        self.load(y);
        let row = self.row.borrow();
        if self.header().kind == PnmKind::Rgb {
            for &[r, g, b] in row.as_chunks::<3>().0 {
                let (luma, cb, cr) = jpeg_encoder::rgb_to_ycbcr(r, g, b);
                buffers[0].push(luma);
                buffers[1].push(cb);
                buffers[2].push(cr);
            }
        } else {
            buffers[0].extend_from_slice(&row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const DPI: u32 = 300;

    fn options(order: PageOrder, rotate: u16) -> PageOptions {
        PageOptions {
            dpi: DPI,
            white_threshold: 99.8,
            jpeg_quality: 85,
            rotate,
            page_order: order,
        }
    }

    fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// 8-bit P5 page of `width`x`height`, white except the first `ink` pixels.
    fn gray(width: usize, height: usize, ink: usize) -> Vec<u8> {
        let mut out = format!("P5\n# scanimage\n{width} {height}\n255\n").into_bytes();
        out.extend((0..width * height).map(|i| if i < ink { 0 } else { 255 }));
        out
    }

    fn color(width: usize, height: usize, rgb: [u8; 3]) -> Vec<u8> {
        let mut out = format!("P6\n{width} {height}\n255\n").into_bytes();
        for _ in 0..width * height {
            out.extend(rgb);
        }
        out
    }

    fn bitmap(width: usize, rows: &[&[u8]]) -> Vec<u8> {
        let mut out = format!("P4\n{width} {}\n", rows.len()).into_bytes();
        for row in rows {
            out.extend(*row);
        }
        out
    }

    fn header(bytes: &[u8]) -> std::result::Result<PnmHeader, String> {
        read_header(&mut Cursor::new(bytes))
    }

    /// Pages in document order as (`/Label`-free) dictionaries plus their image.
    fn pdf_pages(path: &Path) -> Vec<(Dictionary, Stream)> {
        let doc = Document::load(path).unwrap();
        doc.get_pages()
            .into_values()
            .map(|id| {
                let page = doc.get_dictionary(id).unwrap().clone();
                let resources = page.get(b"Resources").unwrap().as_dict().unwrap();
                let xobjects = resources.get(b"XObject").unwrap().as_dict().unwrap();
                let image_id = xobjects.get(b"Im0").unwrap().as_reference().unwrap();
                let image = doc
                    .get_object(image_id)
                    .unwrap()
                    .as_stream()
                    .unwrap()
                    .clone();
                (page, image)
            })
            .collect()
    }

    fn name(dict: &Dictionary, key: &[u8]) -> String {
        String::from_utf8(dict.get(key).unwrap().as_name().unwrap().to_vec()).unwrap()
    }

    fn int(dict: &Dictionary, key: &[u8]) -> i64 {
        dict.get(key).unwrap().as_i64().unwrap()
    }

    fn media_box(page: &Dictionary) -> Vec<f32> {
        page.get(b"MediaBox")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o.as_float().unwrap())
            .collect()
    }

    // ---- header parsing ----

    #[test]
    fn parses_headers_with_comments_and_whitespace() {
        assert_eq!(
            header(b"P6\n# made by scanimage\n# second\n  2550\t3300\n255\n").unwrap(),
            PnmHeader {
                kind: PnmKind::Rgb,
                width: 2550,
                height: 3300,
                maxval: 255
            }
        );
        assert_eq!(header(b"P4 9 2\n").unwrap().maxval, 1);
        assert_eq!(header(b"P5 1 1 65535\n").unwrap().maxval, 65535);
    }

    #[test]
    fn header_stops_at_single_whitespace_before_raster() {
        // The raster's first byte is a space (0x20); it must not be eaten.
        let mut cursor = Cursor::new(&b"P5 1 1 255\n \x00"[..]);
        read_header(&mut cursor).unwrap();
        let mut rest = Vec::new();
        cursor.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b" \x00");
    }

    #[test]
    fn rejects_malformed_headers() {
        for (bytes, needle) in [
            (&b""[..], "missing PNM magic"),
            (b"P3\n1 1\n255\n", "unsupported PNM magic \"P3\""),
            (b"GIF89a", "unsupported PNM magic"),
            (b"P5\n", "header ends before width"),
            (b"P5 10", "header ends inside width"),
            (b"P5 10 ", "header ends before height"),
            (b"P5 10 10 ", "header ends before maxval"),
            (b"P5 # comment without newline", "header ends before width"),
            (b"P5 x 10 255\n", "width is not a number"),
            (b"P5 10 -1 255\n", "height is not a number"),
            (b"P5 12345678901 1 255\n", "width is too long"),
            (b"P5 9999999999 1 255\n", "width 9999999999 is too large"),
            (b"P5 0 10 255\n", "empty image 0x10"),
            (b"P4 10 0\n", "empty image 10x0"),
            (b"P5 1 1 0\n", "maxval 0 out of range"),
            (b"P5 1 1 65536\n", "maxval 65536 out of range"),
        ] {
            let err = header(bytes).unwrap_err();
            assert!(err.contains(needle), "{bytes:?}: got {err}");
        }
    }

    #[test]
    fn reader_reports_truncated_body_and_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = gray(4, 3, 0);
        bytes.truncate(bytes.len() - 5);
        let page = write(dir.path(), "page-0001.pnm", &bytes);

        let err = white_percent(&page).unwrap_err().to_string();
        assert!(
            err.contains("truncated: 4x3 image needs more"),
            "got: {err}"
        );
        let err = encode_page(&page, 85).err().unwrap().to_string();
        assert!(err.contains("truncated"), "got: {err}");

        let err = white_percent(&dir.path().join("missing.pnm"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("invalid page image"), "got: {err}");
    }

    #[test]
    fn huge_header_fails_cleanly_before_allocating() {
        let dir = tempfile::tempdir().unwrap();
        for (name, bytes) in [
            ("p6.pnm", &b"P6 4294967295 4294967295 65535\n"[..]),
            ("p4.pnm", b"P4 4294967295 1\n\x00"),
        ] {
            let page = write(dir.path(), name, bytes);
            let err = white_percent(&page).unwrap_err().to_string();
            assert!(
                err.contains("truncated") || err.contains("overflows"),
                "{name}: {err}"
            );
        }
    }

    #[test]
    fn reader_errors_if_the_file_shrinks_mid_read() {
        let dir = tempfile::tempdir().unwrap();
        // Larger than BufReader's 8 KiB buffer so later rows hit the file.
        let page = write(dir.path(), "page-0001.pnm", &gray(1000, 100, 0));
        let mut reader = PnmReader::open(&page).unwrap();
        std::fs::write(&page, b"P5 1000 100 255\n").unwrap();
        let err = (0..100)
            .find_map(|_| reader.next_row().err())
            .expect("a shrunken file must fail mid-read")
            .to_string();
        assert!(err.contains("truncated: expected 100 rows"), "got: {err}");
    }

    #[test]
    fn rejects_rows_too_large_for_jpeg() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = b"P5 65536 1 255\n".to_vec();
        bytes.resize(bytes.len() + 65536, 0);
        let page = write(dir.path(), "page-0001.pnm", &bytes);
        let err = encode_page(&page, 85).err().unwrap().to_string();
        assert!(
            err.contains("width 65536 exceeds the JPEG limit"),
            "got: {err}"
        );

        let mut bytes = b"P6 1 65536 255\n".to_vec();
        bytes.resize(bytes.len() + 3 * 65536, 0);
        let page = write(dir.path(), "page-0002.pnm", &bytes);
        let err = encode_page(&page, 85).err().unwrap().to_string();
        assert!(
            err.contains("height 65536 exceeds the JPEG limit"),
            "got: {err}"
        );
    }

    // ---- blank detection ----

    #[test]
    fn white_percent_counts_only_pure_white_pixels() {
        let dir = tempfile::tempdir().unwrap();
        let blank = write(dir.path(), "a.pnm", &gray(10, 10, 0));
        assert!((white_percent(&blank).unwrap() - 100.0).abs() < 1e-9);

        // 254 is "almost white" but still ink under -threshold 0.
        let mut near = gray(10, 10, 0);
        let last = near.len() - 1;
        near[last] = 254;
        let near = write(dir.path(), "b.pnm", &near);
        assert!((white_percent(&near).unwrap() - 99.0).abs() < 1e-9);

        // Color: one channel short of maxval is ink.
        let pink = write(dir.path(), "c.pnm", &color(2, 2, [255, 254, 255]));
        assert!(white_percent(&pink).unwrap().abs() < 1e-9);
    }

    #[test]
    fn white_percent_handles_16_bit_samples() {
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = b"P5 2 1 65535\n".to_vec();
        bytes.extend([0xFF, 0xFF, 0xFF, 0xFE]);
        let page = write(dir.path(), "a.pnm", &bytes);
        assert!((white_percent(&page).unwrap() - 50.0).abs() < 1e-9);
    }

    #[test]
    fn p4_padding_bits_are_not_ink() {
        let dir = tempfile::tempdir().unwrap();
        // Width 10: byte 2 holds 2 pixels + 6 padding bits, all padding set.
        let page = write(
            dir.path(),
            "a.pnm",
            &bitmap(10, &[&[0x00, 0b0011_1111], &[0x80, 0b0100_0000]]),
        );
        // Row 1: no ink. Row 2: pixel 0 and pixel 9 are black. 2 of 20 = 90% white.
        assert!((white_percent(&page).unwrap() - 90.0).abs() < 1e-9);
    }

    #[test]
    fn skips_blank_pages_but_keeps_near_blank_ones() {
        let dir = tempfile::tempdir().unwrap();
        // 1000 pixels: 0 ink = 100% white (skip); 3 ink = 99.7% (keep).
        let pages = [
            write(dir.path(), "page-0001.pnm", &gray(40, 25, 0)),
            write(dir.path(), "page-0002.pnm", &gray(40, 25, 3)),
        ];
        let out = dir.path().join("scan.pdf");

        assert_eq!(
            build_pdf(&pages, &options(PageOrder::Normal, 0), &out).unwrap(),
            1
        );
        assert_eq!(pdf_pages(&out).len(), 1);
    }

    #[test]
    fn threshold_is_strictly_greater_than() {
        let dir = tempfile::tempdir().unwrap();
        // Exactly 99.8% white (2 ink of 1000) is kept at threshold 99.8.
        let pages = [write(dir.path(), "page-0001.pnm", &gray(40, 25, 2))];
        let out = dir.path().join("scan.pdf");
        assert_eq!(
            build_pdf(&pages, &options(PageOrder::Normal, 0), &out).unwrap(),
            1
        );
    }

    #[test]
    fn all_blank_pages_is_an_error_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let pages = [
            write(dir.path(), "page-0001.pnm", &gray(8, 8, 0)),
            write(dir.path(), "page-0002.pnm", &color(8, 8, [255; 3])),
        ];
        let out = dir.path().join("scan.pdf");

        let err = build_pdf(&pages, &options(PageOrder::Normal, 0), &out).unwrap_err();
        assert!(
            err.to_string().contains("all 2 scanned pages were blank"),
            "got: {err}"
        );
        assert!(!out.exists());
    }

    // ---- encoding + assembly ----

    #[test]
    fn color_and_gray_pages_embed_as_jpeg() {
        let dir = tempfile::tempdir().unwrap();
        let pages = [
            write(dir.path(), "page-0001.pnm", &color(17, 9, [200, 10, 30])),
            write(dir.path(), "page-0002.pnm", &gray(5, 21, 50)),
        ];
        let out = dir.path().join("scan.pdf");
        build_pdf(&pages, &options(PageOrder::Normal, 0), &out).unwrap();

        let got = pdf_pages(&out);
        let (_, rgb) = &got[0];
        assert_eq!(name(&rgb.dict, b"Filter"), "DCTDecode");
        assert_eq!(name(&rgb.dict, b"ColorSpace"), "DeviceRGB");
        assert_eq!(int(&rgb.dict, b"BitsPerComponent"), 8);
        assert_eq!(
            (int(&rgb.dict, b"Width"), int(&rgb.dict, b"Height")),
            (17, 9)
        );
        assert_eq!(&rgb.content[..2], [0xFF, 0xD8], "JPEG SOI marker");
        assert_eq!(
            &rgb.content[rgb.content.len() - 2..],
            [0xFF, 0xD9],
            "JPEG EOI"
        );

        let (_, luma) = &got[1];
        assert_eq!(name(&luma.dict, b"Filter"), "DCTDecode");
        assert_eq!(name(&luma.dict, b"ColorSpace"), "DeviceGray");
        assert_eq!(
            (int(&luma.dict, b"Width"), int(&luma.dict, b"Height")),
            (5, 21)
        );
        assert!(luma.dict.get(b"Decode").is_err());
    }

    #[test]
    fn jpeg_quality_changes_output_size() {
        let dir = tempfile::tempdir().unwrap();
        // A noisy page so quantization matters.
        let mut bytes = b"P5 64 64 255\n".to_vec();
        bytes.extend((0..64u32 * 64).map(|i| u8::try_from(i * 7919 % 251).unwrap()));
        let page = write(dir.path(), "page-0001.pnm", &bytes);
        let low = encode_page(&page, 10).unwrap().data.len();
        let high = encode_page(&page, 95).unwrap().data.len();
        assert!(low < high, "q10 {low} bytes vs q95 {high} bytes");
    }

    #[test]
    fn lineart_pages_embed_packed_bits_with_flate() {
        let dir = tempfile::tempdir().unwrap();
        let rows: [&[u8]; 2] = [&[0xF0, 0x80], &[0x0F, 0x40]];
        let pages = [write(dir.path(), "page-0001.pnm", &bitmap(10, &rows))];
        let out = dir.path().join("scan.pdf");
        build_pdf(&pages, &options(PageOrder::Normal, 0), &out).unwrap();

        let (_, image) = &pdf_pages(&out)[0];
        assert_eq!(name(&image.dict, b"Filter"), "FlateDecode");
        assert_eq!(name(&image.dict, b"ColorSpace"), "DeviceGray");
        assert_eq!(int(&image.dict, b"BitsPerComponent"), 1);
        let decode: Vec<i64> = image
            .dict
            .get(b"Decode")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o.as_i64().unwrap())
            .collect();
        assert_eq!(decode, [1, 0], "PBM 1=black must map to PDF black");
        assert_eq!(
            image.decompressed_content().unwrap(),
            [0xF0, 0x80, 0x0F, 0x40]
        );
    }

    #[test]
    fn scales_16_bit_and_low_maxval_samples_to_8_bit() {
        let header16 = PnmHeader {
            kind: PnmKind::Gray,
            width: 3,
            height: 1,
            maxval: 65535,
        };
        let mut out = [0u8; 3];
        to_8bit(header16, &[0x00, 0x00, 0x80, 0x00, 0xFF, 0xFF], &mut out);
        assert_eq!(out, [0, 128, 255]);

        let header15 = PnmHeader {
            maxval: 15,
            ..header16
        };
        to_8bit(header15, &[0, 8, 15], &mut out);
        assert_eq!(out, [0, 136, 255]);
    }

    #[test]
    fn page_geometry_rotation_and_order() {
        let dir = tempfile::tempdir().unwrap();
        // Distinct widths identify pages: 2550 px = 612 pt, 600 px = 144 pt at 300 DPI.
        let pages = [
            write(dir.path(), "page-0001.pnm", &gray(2550, 3, 2550)),
            write(dir.path(), "page-0002.pnm", &gray(600, 30, 600)),
        ];
        let out = dir.path().join("scan.pdf");

        build_pdf(&pages, &options(PageOrder::Reverse, 180), &out).unwrap();
        let got = pdf_pages(&out);
        let boxes: Vec<Vec<f32>> = got.iter().map(|(p, _)| media_box(p)).collect();
        assert_eq!(
            boxes,
            [vec![0.0, 0.0, 144.0, 7.2], vec![0.0, 0.0, 612.0, 0.72]]
        );
        assert!(got.iter().all(|(p, _)| int(p, b"Rotate") == 180));

        build_pdf(&pages, &options(PageOrder::Normal, 90), &out).unwrap();
        let got = pdf_pages(&out);
        let widths: Vec<i64> = got.iter().map(|(_, i)| int(&i.dict, b"Width")).collect();
        assert_eq!(widths, [2550, 600]);
        assert!(got.iter().all(|(p, _)| int(p, b"Rotate") == 90));
    }

    #[test]
    fn content_stream_scales_image_to_media_box() {
        let dir = tempfile::tempdir().unwrap();
        let pages = [write(dir.path(), "page-0001.pnm", &gray(150, 300, 150))];
        let out = dir.path().join("scan.pdf");
        build_pdf(&pages, &options(PageOrder::Normal, 0), &out).unwrap();

        let doc = Document::load(&out).unwrap();
        let page_id = *doc.get_pages().values().next().unwrap();
        let content = doc.get_page_content(page_id);
        // get_page_content appends a separator newline after each stream.
        assert_eq!(
            String::from_utf8(content).unwrap().trim_end(),
            "q 36.0000 0 0 72.0000 0 0 cm /Im0 Do Q"
        );
    }

    #[test]
    fn write_failure_is_reported_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let pages = [write(dir.path(), "page-0001.pnm", &gray(4, 4, 1))];
        let out = dir.path().join("missing-dir").join("scan.pdf");

        let err = build_pdf(&pages, &options(PageOrder::Normal, 0), &out).unwrap_err();
        assert!(err.to_string().contains("failed to write"), "got: {err}");
        assert!(!out.with_extension("pdf.tmp").exists());
    }

    // ---- scanimage invocation ----

    #[test]
    fn scanimage_args_match_design_and_escape_percent() {
        let config = ScanConfig::default();
        let args = scanimage_args(&config, Path::new("/tmp/100%/scan.pages")).unwrap();
        assert_eq!(
            args,
            [
                "--batch=/tmp/100%%/scan.pages/page-%04d.pnm",
                "--format=pnm",
                "-d",
                "fujitsu",
                "--source",
                "ADF Duplex",
                "--resolution",
                "300",
                "--mode",
                "Color",
                "--swcrop=yes",
                "--ald=yes",
                "-x",
                "9999",
                "-y",
                "9999",
            ]
        );

        let config = ScanConfig {
            source: "  ".into(),
            driver_options: vec![],
            ..ScanConfig::default()
        };
        let args = scanimage_args(&config, Path::new("/t")).unwrap();
        assert!(!args.iter().any(|a| a == "--source"), "got: {args:?}");
        assert_eq!(args.len(), 8);
    }

    #[cfg(unix)]
    #[test]
    fn scanimage_args_reject_non_utf8_dir() {
        use std::os::unix::ffi::OsStrExt;
        let dir = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xFF"));
        let err = scanimage_args(&ScanConfig::default(), dir).unwrap_err();
        assert!(err.to_string().contains("not valid UTF-8"), "got: {err}");
    }

    #[test]
    fn collect_pages_sorts_and_ignores_empty_and_foreign_files() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "page-0002.pnm", b"P5 1 1 255\n\x00");
        write(dir.path(), "page-0001.pnm", b"P5 1 1 255\n\x00");
        write(dir.path(), "page-0003.pnm", b"");
        write(dir.path(), "notes.txt", b"x");
        let names: Vec<String> = collect_pages(dir.path())
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["page-0001.pnm", "page-0002.pnm"]);
    }

    /// Mock `scanimage`: records its args, copies each fixture to the
    /// `--batch` pattern (expanded with printf, like the real tool), and exits
    /// with `status`.
    #[cfg(unix)]
    fn mock_scanimage(dir: &Path, fixtures: &[PathBuf], status: i32) -> String {
        use std::fmt::Write as _;
        use std::os::unix::fs::PermissionsExt;
        let mut copies = String::new();
        for (i, f) in fixtures.iter().enumerate() {
            let _ = writeln!(
                copies,
                "cp '{}' \"$(printf \"$pattern\" {})\"",
                f.display(),
                i + 1
            );
        }
        let script = dir.join("scanimage");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{args}'\npattern=''\nfor a in \"$@\"; do\n  case \"$a\" in --batch=*) pattern=\"${{a#--batch=}}\";; esac\ndone\n{copies}echo 'scanimage: sane_start: Document feeder out of documents' >&2\nexit {status}\n",
                args = dir.join("args.txt").display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script.to_string_lossy().into_owned()
    }

    #[cfg(unix)]
    fn native_config(dir: &Path, program: String) -> ScanConfig {
        ScanConfig {
            engine: crate::config::Engine::Native,
            scanimage_program: program,
            tmp_dir: dir.join("out"),
            ..ScanConfig::default()
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exit_7_after_pages_is_success_and_cleans_up() {
        let tmp = tempfile::tempdir().unwrap();
        let fixtures = [
            write(tmp.path(), "f1.pnm", &color(8, 8, [10, 20, 30])),
            write(tmp.path(), "f2.pnm", &gray(8, 8, 0)), // blank back side
            write(tmp.path(), "f3.pnm", &gray(8, 8, 8)),
        ];
        let config = native_config(tmp.path(), mock_scanimage(tmp.path(), &fixtures, 7));
        std::fs::create_dir_all(&config.tmp_dir).unwrap();
        let output = config.tmp_dir.join("scan.pdf");

        run(&config, &output).await.unwrap();

        // Blank page dropped; default reverse order puts f3 (gray) first.
        let got = pdf_pages(&output);
        let spaces: Vec<String> = got
            .iter()
            .map(|(_, i)| name(&i.dict, b"ColorSpace"))
            .collect();
        assert_eq!(spaces, ["DeviceGray", "DeviceRGB"]);
        assert!(got.iter().all(|(p, _)| int(p, b"Rotate") == 180));
        assert!(!output.with_extension("pages").exists(), "page dir removed");

        let args = std::fs::read_to_string(tmp.path().join("args.txt")).unwrap();
        assert!(
            args.contains("--format=pnm\n-d\nfujitsu\n--source\nADF Duplex\n"),
            "{args}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exit_0_with_pages_is_success() {
        let tmp = tempfile::tempdir().unwrap();
        let fixtures = [write(tmp.path(), "f1.pnm", &gray(8, 8, 1))];
        let config = native_config(tmp.path(), mock_scanimage(tmp.path(), &fixtures, 0));
        std::fs::create_dir_all(&config.tmp_dir).unwrap();
        let output = config.tmp_dir.join("scan.pdf");

        run(&config, &output).await.unwrap();
        assert_eq!(pdf_pages(&output).len(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn empty_feeder_is_an_error_for_exit_0_and_7() {
        for status in [0, EXIT_NO_DOCS] {
            let tmp = tempfile::tempdir().unwrap();
            // An empty file is what a failed first sane_start can leave.
            let fixtures = [write(tmp.path(), "empty.pnm", b"")];
            let config = native_config(tmp.path(), mock_scanimage(tmp.path(), &fixtures, status));
            std::fs::create_dir_all(&config.tmp_dir).unwrap();
            let output = config.tmp_dir.join("scan.pdf");

            let err = run(&config, &output).await.unwrap_err().to_string();
            assert!(err.contains("feeder empty"), "exit {status}: {err}");
            assert!(!output.exists());
            assert!(!output.with_extension("pages").exists());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn other_exit_status_fails_even_with_pages() {
        let tmp = tempfile::tempdir().unwrap();
        let fixtures = [write(tmp.path(), "f1.pnm", &gray(8, 8, 1))];
        let config = native_config(tmp.path(), mock_scanimage(tmp.path(), &fixtures, 9));
        std::fs::create_dir_all(&config.tmp_dir).unwrap();
        let output = config.tmp_dir.join("scan.pdf");

        let err = run(&config, &output).await.unwrap_err();
        assert!(
            matches!(err, ScanStationError::Command { code: Some(9), ref stderr } if stderr.contains("out of documents")),
            "got: {err:?}"
        );
        assert!(!output.exists());
        assert!(!output.with_extension("pages").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn malformed_page_fails_the_scan() {
        let tmp = tempfile::tempdir().unwrap();
        let fixtures = [write(tmp.path(), "f1.pnm", b"P5 8 8 255\nshort")];
        let config = native_config(tmp.path(), mock_scanimage(tmp.path(), &fixtures, 7));
        std::fs::create_dir_all(&config.tmp_dir).unwrap();
        let output = config.tmp_dir.join("scan.pdf");

        let err = run(&config, &output).await.unwrap_err().to_string();
        assert!(err.contains("truncated"), "got: {err}");
        assert!(!output.exists());
        assert!(!output.with_extension("pages").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stale_page_dir_from_a_crash_is_discarded() {
        let tmp = tempfile::tempdir().unwrap();
        let fixtures = [write(tmp.path(), "f1.pnm", &gray(8, 8, 1))];
        let config = native_config(tmp.path(), mock_scanimage(tmp.path(), &fixtures, 7));
        let output = config.tmp_dir.join("scan.pdf");
        let stale = output.with_extension("pages");
        std::fs::create_dir_all(&stale).unwrap();
        write(&stale, "page-0009.pnm", &gray(8, 8, 1));

        run(&config, &output).await.unwrap();
        assert_eq!(
            pdf_pages(&output).len(),
            1,
            "stale page must not be included"
        );
    }

    #[tokio::test]
    async fn sweeps_only_old_page_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let old = tmp.path().join("scan-old.pages");
        let other = tmp.path().join("notes");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&other).unwrap();

        sweep_stale_batch_dirs(tmp.path(), std::time::Duration::from_hours(1)).await;
        assert!(
            old.exists(),
            "a fresh page dir may belong to a running scan"
        );

        sweep_stale_batch_dirs(tmp.path(), std::time::Duration::ZERO).await;
        assert!(!old.exists(), "old page dir is removed");
        assert!(other.exists(), "non-.pages dirs are untouched");
    }

    #[tokio::test]
    async fn missing_scanimage_is_reported() {
        let tmp = tempfile::tempdir().unwrap();
        let config = ScanConfig {
            scanimage_program: "/definitely/not/scanimage".into(),
            ..ScanConfig::default()
        };
        let err = run(&config, &tmp.path().join("scan.pdf"))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("failed to execute /definitely/not/scanimage"),
            "got: {err}"
        );
        assert!(!tmp.path().join("scan.pages").exists());
    }
}
