//! The final check of `eval anonymize --mode replace`: is any real value still readable in a copy?
//!
//! Prevention (routing, redaction, metadata stripping) reduces leaks; this check is what makes the
//! process fail closed. After a copy is written, every real value replaced in it and every term the
//! user gave for it (a person's or household's single name words, written Capitalised or ALL CAPS;
//! a firm's, address's or untyped term's whole text and each pair of adjacent distinctive words)
//! is searched for, case-insensitively and on word boundaries, in four places. The pattern
//! detectors also run over each place: an email, phone number, SSN, ... that is neither one of the
//! copy's fakes nor a word the edit read and kept fails the copy too, which catches what the edit
//! never saw (text MuPDF does not extract, values inside images). Turned renders are searched for
//! the replaced values only, since a fake read upside down can look like another number.
//!
//! - `text layer`: poppler's `pdftotext` over an area far larger than the page, so text drawn off
//!   the page counts too;
//! - `stext`: MuPDF's own text extraction;
//! - `rendered page`: Tesseract OCR of every page rendered with `pdftoppm` at the run's resolution
//!   (and turned a quarter, half and three quarters for pages with text that does not run left to
//!   right), so text in images counts;
//! - `metadata`: every string of the file after `mutool clean -d` (decompressed): the Info
//!   dictionary, annotations, outlines, form fields, strings in content streams, and the whole of
//!   any XMP, XML, JavaScript or attached-file stream, read as PDFDocEncoding, UTF-8 or UTF-16.
//!
//! Binary streams (images, fonts, colour profiles) are skipped in the metadata channel: two
//! letters of a name occur by chance in megabytes of compressed pixels, and what they show is
//! covered by OCR. OCR can misread, so the check is a safety net, not proof; the agent's review of
//! a few copies stays part of the workflow.

use super::anonymize::{self, cased_ok, Term};
use super::{fake, stext};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// One thing that must not be readable in a copy: its letters and digits, lowercased.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Probe {
    pub compact: String,
    /// A single name word: found only where written Capitalised or ALL CAPS.
    pub cased: bool,
    /// The kind of value or term it comes from, and its text as given (for the edit, which
    /// replaces what the check would find, and for the private debug details; never reported).
    pub kind: String,
    pub text: String,
}

/// Why a copy failed the check: where, which kind of value, and its shape (counts of digits and
/// words), never the value. `text` is the value itself, kept only for the private debug folder.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Failure {
    pub channel: &'static str,
    pub kind: String,
    pub shape: String,
    #[serde(skip)]
    pub text: String,
}

impl Failure {
    fn new(channel: &'static str, kind: &str, text: &str) -> Self {
        Self { channel, kind: kind.to_string(), shape: shape(text), text: text.to_string() }
    }

    /// `text layer: phone, 10 digits, 3 words`.
    pub fn describe(&self) -> String {
        format!("{}: {}, {}", self.channel, self.kind, self.shape)
    }
}

/// A value-free description of a value: how many digits (when it is mostly digits) and words.
pub fn shape(text: &str) -> String {
    let words = text.split_whitespace().count().max(1);
    let alnum = text.chars().filter(|c| c.is_alphanumeric()).count();
    let digits = text.chars().filter(char::is_ascii_digit).count();
    let w = if words == 1 { "1 word".to_string() } else { format!("{words} words") };
    if digits > 0 && digits * 2 >= alnum {
        format!("{digits} digits, {w}")
    } else {
        w
    }
}

/// Runs of letters and digits: what word boundaries cut a text into.
fn runs(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|r| !r.is_empty()).collect()
}

pub fn compact(text: &str) -> String {
    runs(text).concat().to_lowercase()
}

/// A word worth checking on its own: not a kept word (title, legal form, street type), not a
/// two-letter state code, at least two characters.
fn distinctive(word: &str) -> bool {
    word.chars().count() >= 2
        && !fake::is_kept_word(word)
        && !(word.chars().count() == 2 && word.chars().all(|c| c.is_ascii_uppercase()))
}

/// What to look for in a copy: the real values replaced in it (`(kind, real)`) and the terms
/// given for it.
pub fn probes(values: &[(String, String)], terms: &[Term]) -> Vec<Probe> {
    let mut out: BTreeMap<(String, bool), (String, String)> = BTreeMap::new();
    let mut add = |text: &str, kind: &str, cased: bool| {
        let c = compact(text);
        if c.chars().count() >= 2 {
            out.entry((c, cased)).or_insert_with(|| (kind.to_string(), text.to_string()));
        }
    };
    let named = |text: &str, kind: &str, cased: bool, add: &mut dyn FnMut(&str, &str, bool)| {
        let words: Vec<&str> = text.split_whitespace().collect();
        let single = runs(text).len() == 1;
        add(
            text,
            kind,
            cased || (single && matches!(kind, "person" | "household") && text.chars().any(char::is_alphabetic)),
        );
        if single {
            return;
        }
        match kind {
            // Each name word on its own ("Doe", "WU"), as the replacement matched them.
            "person" | "household" => {
                for w in &words {
                    for r in runs(w) {
                        if distinctive(r) && r.chars().any(char::is_alphabetic) {
                            add(r, kind, true);
                        }
                    }
                }
            }
            // Firms, addresses and other terms: pairs of adjacent distinctive words ("Blue
            // Heron" of "Blue Heron Capital"). A single common word alone would fail half the
            // documents in a dataset.
            "firm" | "address" | "term" => {
                let cores: Vec<String> = words.iter().map(|w| runs(w).concat()).collect();
                for pair in cores.windows(2) {
                    if distinctive(&pair[0]) && distinctive(&pair[1]) {
                        add(&format!("{} {}", pair[0], pair[1]), kind, false);
                    }
                }
            }
            // Numbers (phones, accounts, cards, ...) only as a whole: their fakes keep some parts.
            _ => {}
        }
    };
    for (kind, real) in values {
        named(real, kind, false, &mut add);
    }
    for t in terms {
        named(&t.text, &t.kind, t.cased, &mut add);
    }
    out.into_iter().map(|((compact, cased), (kind, text))| Probe { compact, cased, kind, text }).collect()
}

/// Probes for the entries of a roster that have two or more words, each as a whole ("Jane
/// Doe", never "Doe" alone, which would fail half the documents of a dataset on common words).
pub fn whole_probes(roster: &[Term]) -> Vec<Probe> {
    roster
        .iter()
        .filter(|t| runs(&t.text).len() >= 2)
        .map(|t| Probe { compact: compact(&t.text), cased: false, kind: t.kind.clone(), text: t.text.clone() })
        .collect()
}

/// The first probe readable in `text`, on word boundaries: a probe matches whole runs of
/// letters and digits, possibly several in a row ("Jane Doe", "524-8061", "5248061").
pub fn found<'a>(text: &str, probes: &'a [Probe]) -> Option<&'a Probe> {
    let hay = runs(text);
    let lower: Vec<String> = hay.iter().map(|r| r.to_lowercase()).collect();
    probes.iter().find(|p| {
        (0..hay.len()).any(|i| {
            if p.cased && !cased_ok(hay[i]) {
                return false;
            }
            let mut acc = String::new();
            for r in &lower[i..] {
                acc.push_str(r);
                if acc.len() >= p.compact.len() || !p.compact.starts_with(acc.as_str()) {
                    break;
                }
            }
            acc == p.compact
        })
    })
}

async fn run(cmd: &str, args: &[&std::ffi::OsStr], hint: &str) -> Result<std::process::Output, String> {
    let out = tokio::process::Command::new(cmd)
        .args(args)
        .output()
        .await
        .map_err(|e| format!("cannot run {cmd} ({hint}): {e}"))?;
    if !out.status.success() {
        return Err(format!("{cmd} failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(out)
}

const POPPLER_HINT: &str = "install poppler: `brew install poppler` or `apt install poppler-utils`";

/// The copy's text layer as poppler reads it, over an area far larger than any page.
pub(super) async fn text_layer(copy: &Path) -> Result<String, String> {
    let cmd = std::env::var("PDFTOTEXT_CMD").unwrap_or_else(|_| "pdftotext".into());
    let mut args: Vec<&std::ffi::OsStr> =
        ["-q", "-raw", "-x", "-50000", "-y", "-50000", "-W", "200000", "-H", "200000"]
            .iter()
            .map(std::ffi::OsStr::new)
            .collect();
    args.push(copy.as_os_str());
    args.push(std::ffi::OsStr::new("-"));
    let out = run(&cmd, &args, POPPLER_HINT).await?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// OCR'd words, one line of text per line OCR found.
fn ocr_lines(words: &[anonymize::PageWord], text: &mut String) {
    for (k, w) in words.iter().enumerate() {
        if k > 0 && w.line != words[k - 1].line {
            text.push('\n');
        }
        text.push_str(&w.text);
        text.push(' ');
    }
    text.push('\n');
}

/// OCR of every rendered page upright, and of each page in `turned` rendered at a quarter, half
/// and three quarters turn (MuPDF's `mutool draw -R`).
async fn ocr(copy: &Path, dpi: u32, turned: &BTreeSet<usize>, scratch: &Path) -> Result<(String, String), String> {
    let dir = scratch.join("verify-ocr");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut text = String::new();
    for img in anonymize::render_pdf(copy, &dir, dpi).await? {
        ocr_lines(&anonymize::page_words(&img).await?, &mut text);
    }
    let mut turned_text = String::new();
    let cmd = stext::mutool_cmd();
    for page in turned {
        for angle in [90, 180, 270] {
            let img = dir.join(format!("turned-{page}-{angle}.png"));
            let (r, a, n) = (dpi.to_string(), angle.to_string(), (page + 1).to_string());
            let args: Vec<&std::ffi::OsStr> = vec![
                "draw".as_ref(),
                "-q".as_ref(),
                "-r".as_ref(),
                r.as_ref(),
                "-R".as_ref(),
                a.as_ref(),
                "-o".as_ref(),
                img.as_os_str(),
                copy.as_os_str(),
                n.as_ref(),
            ];
            run(&cmd, &args, stext::MUTOOL_HINT).await?;
            ocr_lines(&anonymize::page_words(&img).await?, &mut turned_text);
        }
    }
    Ok((text, turned_text))
}

/// OCR of every image embedded in the copy at its own resolution (poppler's `pdfimages`), one
/// line of text per line OCR finds; images under 32 pixels either way hold no readable text.
async fn embedded_images(copy: &Path, scratch: &Path) -> Result<String, String> {
    let dir = scratch.join("verify-images");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let cmd = std::env::var("PDFIMAGES_CMD").unwrap_or_else(|_| "pdfimages".into());
    run(&cmd, &["-png".as_ref(), copy.as_os_str(), dir.join("img").as_os_str()], POPPLER_HINT).await?;
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "png"))
        .collect();
    files.sort();
    let mut text = String::new();
    for f in files {
        let head = std::fs::read(&f).map_err(|e| e.to_string())?;
        let dim = |at: usize| head.get(at..at + 4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
        if dim(16) < 32 || dim(20) < 32 {
            continue;
        }
        ocr_lines(&anonymize::page_words(&f).await?, &mut text);
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok(text)
}

/// Decode a PDF string's bytes: UTF-16 or UTF-8 with a byte-order mark, UTF-8, else
/// PDFDocEncoding (read as Latin-1, which agrees with it on letters and digits).
fn decode(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xfe, 0xff]) || bytes.starts_with(&[0xff, 0xfe]) {
        let be = bytes[0] == 0xfe;
        let units: Vec<u16> = bytes[2..]
            .chunks(2)
            .map(|c| {
                let (a, b) = (c[0], *c.get(1).unwrap_or(&0));
                if be {
                    u16::from_be_bytes([a, b])
                } else {
                    u16::from_le_bytes([a, b])
                }
            })
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let b = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => b.iter().map(|&c| char::from(c)).collect(),
    }
}

/// Literal `( )` and hex `< >` strings of a stretch of PDF syntax, decoded.
fn strings(data: &[u8], out: &mut String) {
    let mut i = 0;
    while i < data.len() {
        match data[i] {
            b'%' => {
                while i < data.len() && data[i] != b'\n' && data[i] != b'\r' {
                    i += 1;
                }
            }
            b'(' => {
                let mut depth = 1;
                let mut buf = Vec::new();
                i += 1;
                while i < data.len() && depth > 0 {
                    let c = data[i];
                    match c {
                        b'\\' if i + 1 < data.len() => {
                            i += 1;
                            let e = data[i];
                            match e {
                                b'n' => buf.push(b'\n'),
                                b'r' => buf.push(b'\r'),
                                b't' => buf.push(b'\t'),
                                b'b' => buf.push(8),
                                b'f' => buf.push(12),
                                b'0'..=b'7' => {
                                    let mut v = u32::from(e - b'0');
                                    for _ in 0..2 {
                                        if i + 1 < data.len() && (b'0'..=b'7').contains(&data[i + 1]) {
                                            i += 1;
                                            v = v * 8 + u32::from(data[i] - b'0');
                                        }
                                    }
                                    buf.push((v & 0xff) as u8);
                                }
                                b'\r' | b'\n' => {}
                                other => buf.push(other),
                            }
                        }
                        b'(' => {
                            depth += 1;
                            buf.push(c);
                        }
                        b')' => {
                            depth -= 1;
                            if depth > 0 {
                                buf.push(c);
                            }
                        }
                        _ => buf.push(c),
                    }
                    i += 1;
                }
                out.push_str(&decode(&buf));
                out.push('\n');
                continue;
            }
            b'/' => {
                // A name, with its #xx escapes decoded ("/Jane#20Q#20Doe" is "Jane Q Doe"): a
                // private key or value can hold personal data too.
                let start = i + 1;
                let mut end = start;
                while end < data.len() && !data[end].is_ascii_whitespace() && !b"()<>[]{}/%".contains(&data[end]) {
                    end += 1;
                }
                let raw = &data[start..end];
                let mut name = Vec::with_capacity(raw.len());
                let mut k = 0;
                while k < raw.len() {
                    let hex = |c: u8| (c as char).to_digit(16);
                    match (raw[k], raw.get(k + 1).and_then(|&c| hex(c)), raw.get(k + 2).and_then(|&c| hex(c))) {
                        (b'#', Some(a), Some(b)) => {
                            name.push((a * 16 + b) as u8);
                            k += 3;
                        }
                        (c, _, _) => {
                            name.push(c);
                            k += 1;
                        }
                    }
                }
                if name.len() >= 2 {
                    out.push_str(&decode(&name));
                    out.push('\n');
                }
                i = end;
                continue;
            }
            b'<' if data.get(i + 1) == Some(&b'<') => i += 1,
            b'<' => {
                let end = data[i..].iter().position(|&c| c == b'>').map_or(data.len(), |p| i + p);
                let hex: Vec<u8> = data[i + 1..end].iter().copied().filter(u8::is_ascii_hexdigit).collect();
                let bytes: Vec<u8> = hex
                    .chunks(2)
                    .map(|c| {
                        let d = |x: u8| (x as char).to_digit(16).unwrap_or(0) as u8;
                        d(c[0]) * 16 + c.get(1).map_or(0, |&x| d(x))
                    })
                    .collect();
                out.push_str(&decode(&bytes));
                out.push('\n');
                i = end;
            }
            _ => {}
        }
        i += 1;
    }
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from >= hay.len() {
        return None;
    }
    hay[from..].windows(needle.len()).position(|w| w == needle).map(|p| p + from)
}

/// Every string of a decompressed PDF, and the whole text of its metadata-like streams.
pub fn pdf_text(data: &[u8]) -> String {
    let mut out = String::new();
    let mut pos = 0;
    while let Some(s) = find(data, b"stream", pos) {
        // `stream` as a keyword (not the tail of `endstream`), followed by an end of line.
        let keyword =
            (s == 0 || !data[s - 1].is_ascii_alphabetic()) && matches!(data.get(s + 6), Some(b'\r') | Some(b'\n'));
        if !keyword {
            strings(&data[pos..s + 6], &mut out);
            pos = s + 6;
            continue;
        }
        strings(&data[pos..s], &mut out);
        let mut body_start = s + 6;
        if data.get(body_start) == Some(&b'\r') {
            body_start += 1;
        }
        if data.get(body_start) == Some(&b'\n') {
            body_start += 1;
        }
        let body_end = find(data, b"endstream", body_start).unwrap_or(data.len());
        let body = &data[body_start..body_end];
        // The stream's dictionary: from the object's start to `stream`.
        let dict_start = data[..s].windows(3).rposition(|w| w == b"obj").unwrap_or(0);
        let dict = String::from_utf8_lossy(&data[dict_start..s]);
        let meta = ["/Metadata", "/XML", "/JavaScript", "/JS", "/EmbeddedFile"].iter().any(|k| dict.contains(k));
        let printable =
            body.iter().filter(|&&c| c == b'\n' || c == b'\r' || c == b'\t' || (32..127).contains(&c)).count();
        if meta {
            out.push_str(&decode(body));
            out.push('\n');
        } else if dict.contains("/DCTDecode") {
            jpeg_text(body, &mut out);
        } else if dict.contains("/JPXDecode") {
            jpx_text(body, &mut out);
        } else {
            if body.is_empty() || printable * 10 >= body.len() * 9 {
                // Text-like (content streams): its strings only, never its operators.
                strings(body, &mut out);
            }
            // JPEGs inside another stream (inline images in a content stream: BI ... ID ... EI).
            for at in body.windows(3).enumerate().filter(|(_, w)| *w == [0xff, 0xd8, 0xff]).map(|(i, _)| i).take(64) {
                let rest = &body[at..];
                let mut text = String::new();
                jpeg_text(rest, &mut text);
                out.push_str(&text);
            }
        }
        pos = body_end + "endstream".len();
    }
    if pos < data.len() {
        strings(&data[pos..], &mut out);
    }
    out
}

/// Text a metadata segment or box may hold: as PDFDocEncoding / UTF-8, and as UTF-16 in both
/// byte orders from either byte (EXIF's Windows tags and font names are UTF-16).
fn segment_text(payload: &[u8], out: &mut String) {
    out.push_str(&decode(payload));
    out.push('\n');
    for (be, skip) in [(false, 0), (true, 0), (false, 1), (true, 1)] {
        let units: Vec<u16> = payload
            .get(skip..)
            .unwrap_or_default()
            .chunks(2)
            .map(|c| {
                let (a, b) = (c[0], *c.get(1).unwrap_or(&0));
                if be {
                    u16::from_be_bytes([a, b])
                } else {
                    u16::from_le_bytes([a, b])
                }
            })
            .collect();
        out.push_str(&String::from_utf16_lossy(&units));
        out.push('\n');
    }
}

/// A JPEG's segments (marker, payload) and the bytes after its end.
pub type JpegParts<'a> = (Vec<(u8, &'a [u8])>, &'a [u8]);

/// A JPEG's segments (marker, payload) up to its end (EOI), scans included, and the bytes after
/// it; `None` when `data` is not a JPEG.
pub fn jpeg_parts(data: &[u8]) -> Option<JpegParts<'_>> {
    if !data.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut segs = Vec::new();
    let mut i = 2;
    while i + 1 < data.len() {
        if data[i] != 0xff {
            // Entropy-coded data after a scan header: up to the next marker.
            i += 1;
            continue;
        }
        let m = data[i + 1];
        if m == 0xff || m == 0x00 || m == 0x01 || (0xd0..=0xd7).contains(&m) {
            i += if m == 0xff { 1 } else { 2 };
            continue;
        }
        if m == 0xd9 {
            return Some((segs, &data[i + 2..]));
        }
        if i + 4 > data.len() {
            break;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        let end = (i + 2 + len).min(data.len());
        segs.push((m, &data[(i + 4).min(end)..end]));
        i = end;
    }
    Some((segs, &[]))
}

/// The text a JPEG can hold besides its pixels: every APPn segment (EXIF, XMP, ICC, IPTC,
/// Photoshop, ...), every comment, and whatever follows its end. Inside a content stream (an
/// inline image) the trailing bytes stop at `EI`.
pub fn jpeg_text(data: &[u8], out: &mut String) {
    let Some((segs, trailing)) = jpeg_parts(data) else { return };
    for (m, payload) in segs {
        if (0xe0..=0xef).contains(&m) || m == 0xfe {
            segment_text(payload, out);
        }
    }
    let end = trailing.windows(2).position(|w| w == b"EI").unwrap_or(trailing.len());
    if end > 0 {
        segment_text(&trailing[..end], out);
    }
}

/// Every stream of a decompressed PDF, binary ones included (fonts, colour profiles, image
/// data), read as Latin-1 and as UTF-16 in both byte orders: where the check looks for the known
/// values of at least five letters and digits, which random bytes do not spell by chance.
pub fn binary_text(data: &[u8]) -> String {
    let mut out = String::new();
    let mut pos = 0;
    while let Some(s) = find(data, b"stream", pos) {
        let body_start = s + 6;
        let body_end = find(data, b"endstream", body_start).unwrap_or(data.len());
        if s == 0 || !data[s - 1].is_ascii_alphabetic() {
            segment_text(&data[body_start..body_end], &mut out);
        }
        pos = body_end + "endstream".len();
    }
    out
}

/// Whether a PDF (decompressed, images left as they are) has a JPEG inside a content stream (an
/// inline image) that carries anything besides what decoding needs: an APPn segment other than
/// JFIF and Adobe, a comment, or bytes after its end. The text-layer edit cannot remove those.
pub fn inline_jpeg_with_metadata(data: &[u8]) -> bool {
    let mut pos = 0;
    while let Some(s) = find(data, b"stream", pos) {
        let body_start = s + 6;
        let body_end = find(data, b"endstream", body_start).unwrap_or(data.len());
        let dict_start = data[..s].windows(3).rposition(|w| w == b"obj").unwrap_or(0);
        let image = String::from_utf8_lossy(&data[dict_start..s]).contains("/Subtype /Image")
            || String::from_utf8_lossy(&data[dict_start..s]).contains("/Subtype/Image");
        if !image {
            let body = &data[body_start..body_end];
            for at in body.windows(3).enumerate().filter(|(_, w)| *w == [0xff, 0xd8, 0xff]).map(|(i, _)| i) {
                if let Some((segs, trailing)) = jpeg_parts(&body[at..]) {
                    let extra = segs.iter().any(|(m, _)| (0xe1..=0xed).contains(m) || *m == 0xef || *m == 0xfe);
                    let end = trailing.windows(2).position(|w| w == b"EI").unwrap_or(trailing.len());
                    if extra || trailing[..end].iter().any(|c| !c.is_ascii_whitespace()) {
                        return true;
                    }
                }
            }
        }
        pos = body_end + "endstream".len();
    }
    false
}

/// The text of a JPEG 2000 image's XML and UUID boxes and its codestream comments.
pub fn jpx_text(data: &[u8], out: &mut String) {
    let codestream = |cs: &[u8], out: &mut String| {
        // Main header markers up to the first tile: COM (0xff64) holds text.
        let mut i = 2;
        while cs.starts_with(&[0xff, 0x4f]) && i + 4 <= cs.len() && cs[i] == 0xff && cs[i + 1] != 0x90 {
            let len = u16::from_be_bytes([cs[i + 2], cs[i + 3]]) as usize;
            let end = (i + 2 + len).min(cs.len());
            if cs[i + 1] == 0x64 {
                segment_text(&cs[(i + 6).min(end)..end], out);
            }
            i = end;
        }
    };
    if data.starts_with(&[0xff, 0x4f]) {
        codestream(data, out);
        return;
    }
    let mut i = 0;
    while i + 8 <= data.len() {
        let mut len = u32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]) as usize;
        let kind = &data[i + 4..i + 8];
        let mut head = 8;
        if len == 1 && i + 16 <= data.len() {
            len = u64::from_be_bytes(data[i + 8..i + 16].try_into().unwrap_or([0; 8])) as usize;
            head = 16;
        } else if len == 0 {
            len = data.len() - i;
        }
        if len < head {
            break;
        }
        let end = (i + len).min(data.len());
        let body = &data[i + head..end];
        match kind {
            b"xml " | b"uuid" => segment_text(body, out),
            b"jp2c" => codestream(body, out),
            _ => {}
        }
        i = end;
    }
}

/// The copy's strings and metadata (see [`pdf_text`]), and all its streams as raw text (see
/// [`binary_text`]), from `mutool clean -d -i` (decompressed, images left as they are, so their
/// own metadata segments can be read).
async fn metadata(copy: &Path, scratch: &Path) -> Result<(String, String), String> {
    let data = decompressed(copy, scratch).await?;
    Ok((pdf_text(&data), binary_text(&data)))
}

/// A PDF as `mutool clean -d -i` writes it: streams decompressed, images left as they are.
pub(super) async fn decompressed(pdf: &Path, scratch: &Path) -> Result<Vec<u8>, String> {
    let dump = scratch.join("verify-dump.pdf");
    let cmd = stext::mutool_cmd();
    run(&cmd, &["clean".as_ref(), "-d".as_ref(), "-i".as_ref(), pdf.as_os_str(), dump.as_os_str()], stext::MUTOOL_HINT)
        .await?;
    let data = std::fs::read(&dump).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&dump);
    Ok(data)
}

/// Whether the pattern detectors (`kinds`: emails, phones, SSNs, ...) still find a value in
/// `text` that is neither part of one of the copy's own `fakes` nor, for the weak patterns (phone
/// and account numbers), part of a single word the edit read and `kept` as it was (never a run of
/// kept words: a phone number split over two lines in one extraction is one line in another) (a case number
/// "D-307-CV-2011-02942" that another extractor splits so that it looks like a phone number).
/// Each value is compared whole, as the run of words one match of the detectors covers, never
/// word by word ("212 867 2024" is one phone number, however common its groups are on the page)
/// and never joined to the next match (fakes side by side in a page's text are each a fake). This
/// catches personal data the edit never saw: text MuPDF does not extract (clipped, broken
/// encodings) or values inside an image.
pub fn unreplaced(text: &str, kinds: &[String], fakes: &[String], kept: &[String]) -> Option<(String, String)> {
    if kinds.is_empty() {
        return None;
    }
    let words = text_words(text);
    let fakes: Vec<String> = fakes.iter().map(|f| compact(f)).collect();
    let kept: Vec<String> = kept.iter().map(|f| compact(f)).collect();
    // Each match of the detectors is one value: (kind, compact, words as read).
    let values: Vec<(String, String, String)> = anonymize::detect_runs(&words, kinds, &[])
        .into_iter()
        .map(|(run, kind)| {
            let c: String = run
                .iter()
                .map(|&i| {
                    compact(&words[i].text.chars().skip(anonymize::label_len(&words[i].text)).collect::<String>())
                })
                .collect();
            let read: Vec<&str> = run.iter().map(|&i| words[i].text.as_str()).collect();
            (kind, c, read.join(" "))
        })
        .collect();
    values
        .into_iter()
        .find(|(kind, v, _)| {
            let weak = matches!(kind.as_str(), "phone" | "account");
            let n = v.chars().count();
            n >= 2 && !like_fake(v, &fakes) && !(weak && kept.iter().any(|k| k.contains(v.as_str())))
        })
        .map(|(kind, _, read)| (kind, read))
}

/// A text as words, one line of words per line of text (no boxes).
pub fn text_words(text: &str) -> Vec<anonymize::PageWord> {
    text.lines()
        .enumerate()
        .flat_map(|(line, l)| {
            l.split_whitespace().map(move |t| anonymize::PageWord {
                text: t.to_string(),
                bbox: puffinparse_core::BBox { x0: 0.0, y0: 0.0, x1: 0.0, y1: 0.0 },
                line,
            })
        })
        .collect()
}

/// A text layer as the check reads it from MuPDF: one line of text per line MuPDF finds. (Read
/// as one line per page, the fakes the edit draws, which MuPDF lists together at the end, would
/// run into each other and into cue words from elsewhere on the page.)
pub fn stext_text(pages: &[stext::Page]) -> String {
    let mut out = String::new();
    for p in pages {
        for (k, w) in p.words.iter().enumerate() {
            if k > 0 && w.line != p.words[k - 1].line {
                out.push('\n');
            } else if k > 0 {
                out.push(' ');
            }
            out.push_str(&w.text());
        }
        out.push('\n');
    }
    out
}

/// Whether a compact value is part of one of the (compact) `fakes`, or a fake as OCR misread it:
/// at most one character in five different (a digit misread, one dropped). Fakes differ from the
/// real value they stand for in most characters, so no real value is this close to one.
pub fn like_fake(v: &str, fakes: &[String]) -> bool {
    let n = v.chars().count();
    fakes.iter().any(|f| f.contains(v) || (n >= 5 && edit_distance(v, f) * 5 <= n))
}

/// Levenshtein distance between two strings.
pub fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, y) in b.iter().enumerate() {
            cur[j + 1] = (prev[j] + usize::from(x != y)).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Check a copy: what is still readable in it, per channel (empty when the copy is clean): any
/// probe, or any personal data of the `kinds` that is not one of its `fakes` or `kept` words (see
/// [`unreplaced`]).
#[allow(clippy::too_many_arguments)]
pub async fn check(
    copy: &Path,
    probes: &[Probe],
    kinds: &[String],
    fakes: &[String],
    kept: &[String],
    dpi: u32,
    turned: &BTreeSet<usize>,
    roster: &[Term],
    images: bool,
    scratch: &Path,
) -> Result<Vec<Failure>, String> {
    // People and households of the roster with two or more name words: found in any order on a
    // line ("DOE, JANE"), as the edit finds them.
    let names: Vec<Term> = roster.iter().filter(|t| runs(&t.text).len() >= 2).cloned().collect();
    let leak = |channel: &'static str, text: &str| -> Option<Failure> {
        if let Some(p) = found(text, probes) {
            return Some(Failure::new(channel, &p.kind, &p.text));
        }
        if let Some(t) = anonymize::roster_hits(&text_words(text), &names).first() {
            return Some(Failure::new(channel, &t.kind, &t.text));
        }
        unreplaced(text, kinds, fakes, kept).map(|(kind, read)| Failure::new(channel, &kind, &read))
    };
    let mut failed = Vec::new();
    failed.extend(leak("text layer", &text_layer(copy).await?));
    let layer = stext::read(copy, scratch).await?;
    failed.extend(leak("stext", &stext_text(&layer)));
    let (meta, binary) = metadata(copy, scratch).await?;
    failed.extend(leak("metadata", &meta));
    // Every stream, binary ones too, for the known values long enough not to occur by chance.
    let long: Vec<Probe> = probes.iter().filter(|p| p.compact.chars().count() >= 5).cloned().collect();
    failed.extend(found(&binary, &long).map(|p| Failure::new("metadata", &p.kind, &p.text)));
    // Images at their own resolution: text drawn too small to read in the page render.
    if images {
        failed.extend(leak("embedded image", &embedded_images(copy, scratch).await?));
    }
    // Turned renders are searched for the replaced values only: read sideways or upside down,
    // a fake can look like some other number ("6882-6628" upside down reads "8299-2889").
    let (upright, sideways) = ocr(copy, dpi, turned, scratch).await?;
    match leak("rendered page", &upright) {
        Some(f) => failed.push(f),
        None => failed.extend(found(&sideways, probes).map(|p| Failure::new("rendered page", &p.kind, &p.text))),
    }
    Ok(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(text: &str, kind: &str) -> Term {
        Term::new(text, kind)
    }

    fn found_(text: &str, probes: &[Probe]) -> bool {
        found(text, probes).is_some()
    }

    fn unreplaced_(text: &str, kinds: &[String], fakes: &[String], kept: &[String]) -> bool {
        unreplaced(text, kinds, fakes, kept).is_some()
    }

    #[test]
    fn probes_match_whole_words_in_any_spacing() {
        let p = probes(
            &[("phone".into(), "(575) 524-8061".into()), ("person".into(), "Jane Wu".into())],
            &[t("Jane Wu", "person"), t("Blue Heron Capital", "firm")],
        );
        assert!(found_("Call 575 524 8061 today", &p));
        assert!(found_("call (575)524-8061", &p));
        assert!(found_("Signed: WU, JANE", &p), "a single name word in capitals");
        assert!(found_("Mr. Wu's file", &p));
        assert!(!found_("the wu-tang clan", &p), "a lowercase single name word is not the name");
        assert!(!found_("Wuhan and Janet", &p), "never inside a longer word");
        assert!(found_("BLUE HERON fund", &p), "two adjacent words of a firm");
        assert!(!found_("a blue sky over Heron Lake", &p), "one common word alone is not the firm");
        assert!(!found_("call 575 555 0123", &p));
    }

    /// A JPEG's EXIF, comments (and a JPEG 2000 image's XML box) are read by the metadata
    /// channel, so a copy still carrying them fails.
    #[test]
    fn image_metadata_is_read() {
        let jpeg = crate::eval::anonymize::tests::jpeg_with_metadata(&[0xff, 0xd8, 0xff, 0xda, 0, 2, 1, 2, 0xff, 0xd9]);
        let mut pdf = b"1 0 obj\n<< /Subtype /Image /Filter /DCTDecode /Length 9 >>\nstream\n".to_vec();
        pdf.extend_from_slice(&jpeg);
        pdf.extend_from_slice(b"\nendstream\nendobj\n");
        let text = pdf_text(&pdf);
        let kinds: Vec<String> = ["email", "ssn"].iter().map(|k| k.to_string()).collect();
        assert!(found_(&text, &probes(&[], &[t("Jane Doe", "person")])), "{text}");
        assert!(unreplaced_(&text, &kinds, &[], &[]), "{text}");
        let mut jp2 = 23u32.to_be_bytes().to_vec();
        jp2.extend_from_slice(b"xml <a>Jane Doe</a>");
        let mut out = String::new();
        jpx_text(&jp2, &mut out);
        assert!(out.contains("Jane Doe"), "{out}");
    }

    /// MuPDF's text is read line by line: two fakes drawn on separate lines, listed one after the
    /// other, are not one number, nor cued by a "Phone" elsewhere on the page.
    #[test]
    fn mupdfs_text_is_read_line_by_line() {
        let line = |y: u32, t: &str| {
            let chars: String = t
                .chars()
                .enumerate()
                .map(|(i, c)| {
                    let x = 10 + 6 * i as u32;
                    format!(
                        r##"<char c="{c}" quad="{x} {y} {} {y} {x} {} {} {}" x="{x}" y="{y}" color="#000000"/>"##,
                        x + 6,
                        y + 10,
                        x + 6,
                        y + 10
                    )
                })
                .collect();
            format!(r#"<line dir="1 0"><font name="Helvetica" size="10">{chars}</font></line>"#)
        };
        let xml = format!(
            r#"<page width="612" height="792"><block>{}{}{}</block></page>"#,
            line(10, "Phone ext. and Tel."),
            line(30, "(415)-555-0192"),
            line(50, "0146")
        );
        let text = stext_text(&stext::parse(&xml));
        assert_eq!(text, "Phone ext. and Tel.\n(415)-555-0192\n0146\n");
        let kinds = vec!["phone".to_string()];
        let fakes = ["(415)-555-0192".to_string(), "(415)555 0146".to_string()];
        assert!(!unreplaced_(&text, &kinds, &fakes, &[]));
        assert!(unreplaced_(&text.replace('\n', " "), &kinds, &fakes, &[]), "joined, they would fail the copy");
    }

    /// Every APP segment and the bytes after a JPEG's end are read; an inline JPEG with metadata
    /// is told apart from a clean one; every stream, binary too, is searched for long known values.
    #[test]
    fn every_place_in_a_jpeg_and_every_stream_is_read() {
        let clean: &[u8] = &[0xff, 0xd8, 0xff, 0xe0, 0, 4, 0, 0, 0xff, 0xda, 0, 2, 1, 2, 0xff, 0xd9];
        let mut app2 = clean[..2].to_vec();
        app2.extend_from_slice(&[0xff, 0xe2, 0, 22]);
        app2.extend_from_slice(b"Jane Q Doe 223456789\0");
        app2.extend_from_slice(&clean[2..]);
        app2.extend_from_slice(b"after the end 323-45-6789");
        let mut text = String::new();
        jpeg_text(&app2, &mut text);
        assert!(text.contains("Jane Q Doe") && text.contains("323-45-6789"), "{text}");
        let inline = |jpeg: &[u8]| {
            let mut c = b"1 0 obj\n<< /Length 9 >>\nstream\nq BI /W 2 /H 2 /F /DCT ID ".to_vec();
            c.extend_from_slice(jpeg);
            c.extend_from_slice(b"\nEI Q\nendstream\nendobj\n");
            c
        };
        assert!(!inline_jpeg_with_metadata(&inline(clean)));
        assert!(inline_jpeg_with_metadata(&inline(&app2)));
        // A raw font stream naming a term, and random-looking bytes around it.
        let mut font = b"1 0 obj\n<< /Length 30 >>\nstream\n\x01\x93".to_vec();
        font.extend_from_slice(b"\x00 \x00W\x00h\x00i\x00t\x00f\x00i\x00e\x00l\x00d\xff\x00");
        font.extend_from_slice(b"\nendstream\nendobj\n");
        let p = probes(&[], &[t("Robert Whitfield", "person")]);
        assert!(found_(&binary_text(&font), &p), "a UTF-16 name in a font");
        assert!(!found_(&pdf_text(&font), &p), "the strings alone do not hold it");
    }

    #[test]
    fn names_are_read_with_their_escapes_decoded() {
        let pdf = b"4 0 obj\n<< /Type /Page /XOwner /Jane#20Q#20Doe#20SSN#20123-45-6789 >>\nendobj\n";
        let text = pdf_text(pdf);
        assert!(text.contains("Jane Q Doe SSN 123-45-6789"), "{text}");
        assert!(found_(&text, &probes(&[], &[t("Jane Q Doe", "term")])));
        assert!(unreplaced_(&text, &["ssn".to_string()], &[], &[]));
    }

    #[test]
    fn a_roster_is_looked_for_as_whole_names() {
        let p = whole_probes(&[t("Jane Smith", "person"), t("Cher", "person"), t("Blue Heron Capital", "firm")]);
        assert_eq!(p.len(), 2);
        assert!(found_("Signed JANE SMITH", &p) && found_("blue heron capital fund", &p));
        assert!(!found_("Smith and Sons; Jane Street", &p) && !found_("Cher", &p));
    }

    #[test]
    fn personal_data_left_unreplaced_is_found_but_fakes_are_not() {
        let kinds: Vec<String> = ["email", "phone", "ssn", "account"].iter().map(|k| k.to_string()).collect();
        let fakes = ["951-40-5924".to_string(), "(415) 555-0145".to_string(), "amos.orr@example.com".to_string()];
        let none: [String; 0] = [];
        let clean = "SSN 951-40-5924 phone (415) 555-0145\nmail amos.orr@example.com total 1,234.56";
        assert!(!unreplaced_(clean, &kinds, &fakes, &none));
        assert!(unreplaced_("SSN 987-65-4321", &kinds, &fakes, &none));
        assert!(unreplaced_("write to bob@corp.com", &kinds, &fakes, &none));
        assert!(unreplaced_("call (415) 555-2671", &kinds, &fakes, &none));
        assert!(unreplaced_("Account 88412093", &kinds, &fakes, &none));
        assert!(!unreplaced_("SSN 987-65-4321", &[], &fakes, &none));
        // A number the edit read and kept is not a leak however another extractor splits it.
        let kept = ["D-307-CV-2011-02942".to_string(), "$1,867.50".to_string(), "2024.".to_string()];
        assert!(!unreplaced_("Case D-307-CV -2011-02942", &kinds, &fakes, &kept));
        // A value is compared whole: groups found elsewhere on the page do not excuse it.
        assert!(unreplaced_("Call 212 867 2024", &kinds, &["(212) 555-0199".to_string()], &kept));
        // A phone number the edit read as two lines ("(415) 867" / "2671") is not excused.
        let split = ["(415)".to_string(), "867".to_string(), "2671".to_string()];
        assert!(unreplaced_("Call us at (415) 867 2671", &kinds, &fakes, &split));
        // A fake OCR misread (a digit dropped, a bracket added) is still the fake; a real number
        // in the same area code is not.
        let phone = ["(575) 555-0169".to_string(), "0882315811323".to_string()];
        assert!(!unreplaced_("call (575) 555-069", &kinds, &phone, &none));
        assert!(!unreplaced_("block (0882318811323;", &kinds, &phone, &none));
        assert!(unreplaced_("call (575) 524-8061", &kinds, &phone, &none));
        // Fakes side by side (as MuPDF lists text drawn in one stream) are each a fake; a real
        // value next to a fake is still found, and the failure names its kind and shape only.
        let emails = ["alan.cole@example.com".to_string(), "alma.bell@example.com".to_string()];
        assert!(!unreplaced_("alan.cole@example.com alma.bell@example.com", &kinds, &emails, &none));
        let two = ["(415) 555-0114".to_string(), "(212) 555-0187".to_string()];
        assert!(!unreplaced_("(415) 555-0114 (212) 555-0187", &kinds, &two, &none));
        let hit = unreplaced("(415) 555-0114 (212) 867-5309", &kinds, &two, &none).unwrap();
        assert_eq!(hit, ("phone".to_string(), "(212) 867-5309".to_string()));
        assert_eq!(shape(&hit.1), "10 digits, 2 words");
        assert_eq!(shape("Jane Doe"), "2 words");
        // Strong patterns are never excused by a kept word that contains them.
        assert!(unreplaced_("SSN 987-65-4321", &kinds, &fakes, &["Ref987654321000".to_string()]));
    }

    #[test]
    fn reads_strings_and_metadata_streams_of_a_pdf() {
        let pdf = b"1 0 obj\n<< /Title (Statement for Jane\\040Doe) /Author <FEFF004A0061006E006500200044006F0065> >>\nendobj\n\
            2 0 obj\n<< /Type /Metadata /Subtype /XML /Length 40 >>\nstream\n<dc:creator>Ivan Petrov</dc:creator>\nendstream\nendobj\n\
            3 0 obj\n<< /Length 30 >>\nstream\nBT (Hello Wu) Tj ET\nendstream\nendobj\n\
            4 0 obj\n<< /Subtype /Image /Length 6 >>\nstream\n\x00\x01Wu\xff\xfe\nendstream\nendobj\n";
        let text = pdf_text(pdf);
        assert!(text.contains("Statement for Jane Doe"), "{text}");
        assert!(text.contains("Jane Doe\n"), "UTF-16 hex string: {text}");
        assert!(text.contains("Ivan Petrov"), "{text}");
        assert!(text.contains("Hello Wu"), "{text}");
        assert!(text.contains("Metadata\n"), "names are read, their escapes decoded: {text}");
        assert!(!text.contains("Tj") && !text.contains("BT"), "operators are not text: {text}");
        assert_eq!(text.matches("Wu").count(), 1, "binary streams are skipped: {text}");
    }
}
