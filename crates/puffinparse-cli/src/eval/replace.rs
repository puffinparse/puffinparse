//! `eval anonymize --mode replace`: consistent fake values in place of personal data.
//!
//! Digital PDFs keep their text layer. Their words and positions come from MuPDF (`stext`);
//! `mutool run` removes the original characters under each value, a true redaction with no box
//! drawn, and writes the fake at the same baseline in the closest standard font; the same pass
//! removes text outside the visible page, annotations and the document's metadata. Scanned PDFs,
//! images, and PDFs whose text layer cannot be trusted to show what the page shows (an invisible
//! OCR layer, large images, turned pages or text, optional layers) go through the OCR route of
//! redact mode, with the fake drawn into a white box instead of a black one before the page is
//! flattened to pixels.
//!
//! Every copy is then checked ([`super::verify`]): if any replaced value or term can still be read
//! in its text layer, off the page, in OCR of its rendered pages or in its metadata, the copy is
//! deleted and the document reported as skipped. A copy that fails is never kept.
//!
//! Next to each copy, `<copy>.answers.json` lists the fakes inserted, as benchmark `present`
//! rules matched on word boundaries: a known answer each model's output can be checked against
//! (`eval analyze` does this automatically). The real-to-fake mapping and the key the fakes are
//! derived from stay in the output's hidden `.puffinparse-anonymize/` folder. No tool or report
//! ever prints a real value.

use super::anonymize::{self, Mark, PageWord, Rot, Scratch, Term};
use super::dataset::DatasetDoc;
use super::fake::{self, Faker};
use super::{stext, verify};
use puffinparse_core as core;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const SCRIPT: &str = include_str!("mutool_replace.js");
const INSPECT: &str = include_str!("mutool_inspect.js");
/// Start of the error of a copy that failed the final check.
pub const VERIFY_FAILED: &str = "check failed";
/// A page whose largest image covers more than this share of it is treated as a scan.
const MAX_IMAGE_SHARE: f64 = 0.3;
/// Hidden, so `eval run` on the output folder never treats it as a document.
pub const STATE_DIR: &str = ".puffinparse-anonymize";
/// Pages with fewer characters than this in their text layer are treated as scans.
const MIN_TEXT_CHARS: usize = 10;

// ---- terms -----------------------------------------------------------------------------------------

/// A term in a terms file: `"Jane Doe"` or `{"text": "Jane Doe", "type": "person"}`.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum TermEntry {
    Plain(String),
    Typed {
        text: String,
        #[serde(rename = "type", default = "untyped")]
        kind: String,
    },
}

fn untyped() -> String {
    "term".into()
}

/// `{"terms": [...], "documents": {"statements/a.pdf": [...]}}`: names, households, firms and
/// addresses to replace, for every document and per document.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TermsFile {
    #[serde(default)]
    terms: Vec<TermEntry>,
    #[serde(default)]
    documents: BTreeMap<String, Vec<TermEntry>>,
}

fn typed(entries: &[TermEntry]) -> Result<Vec<(String, String)>, String> {
    entries
        .iter()
        .map(|e| {
            let (text, kind) = match e {
                TermEntry::Plain(t) => (t.clone(), "term".to_string()),
                TermEntry::Typed { text, kind } => (text.clone(), kind.to_lowercase()),
            };
            if !anonymize::TERM_KINDS.contains(&kind.as_str()) {
                return Err(format!("unknown term type '{kind}' (known: {})", anonymize::TERM_KINDS.join(", ")));
            }
            Ok((text.trim().to_string(), kind))
        })
        .filter(|r| r.as_ref().map_or(true, |(t, _)| !t.is_empty()))
        .collect()
}

impl TermsFile {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let file: Self =
            serde_json::from_str(&text).map_err(|e| format!("{}: not a terms file: {e}", path.display()))?;
        typed(&file.terms)?;
        for v in file.documents.values() {
            typed(v)?;
        }
        Ok(file)
    }

    /// The typed terms for one document: the shared ones plus its own (matched by its id in the
    /// dataset, or by file name alone).
    pub fn for_doc(&self, id: &str) -> Vec<(String, String)> {
        let mut out = typed(&self.terms).unwrap_or_default();
        let name = Path::new(id).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        for (key, entries) in &self.documents {
            if key == id || (!key.contains('/') && *key == name) {
                out.extend(typed(entries).unwrap_or_default());
            }
        }
        out
    }

    pub fn count(&self) -> usize {
        self.terms.len() + self.documents.values().map(Vec::len).sum::<usize>()
    }
}

/// Person and household names also match word by word, so "Mr. Doe", "DOE" or "Wu" alone is
/// caught once "Jane Doe" or "Jane Wu" is known. Those single words match only when written
/// Capitalised or ALL CAPS, so "Jane Price" leaves "total price" alone; whole terms match in any
/// case.
pub fn expand(terms: &[(String, String)]) -> Vec<Term> {
    let mut out: Vec<Term> = terms.iter().map(|(t, k)| Term::new(t, k)).collect();
    let mut seen: BTreeSet<String> = terms.iter().map(|(t, _)| t.to_lowercase()).collect();
    for (t, kind) in terms {
        if kind != "person" && kind != "household" {
            continue;
        }
        for w in t.split_whitespace() {
            let core: String = w.chars().filter(|c| c.is_alphanumeric()).collect();
            if core.chars().count() >= 2
                && core.chars().any(char::is_alphabetic)
                && !fake::is_kept_word(&core)
                && seen.insert(core.to_lowercase())
            {
                out.push(Term { text: core, kind: kind.clone(), cased: true });
            }
        }
    }
    out
}

// ---- grouping hits into values -------------------------------------------------------------------

/// One run of consecutive detected words of the same kind.
struct Value {
    kind: String,
    words: Vec<usize>,
}

/// Consecutive hits of one kind form one value, but never across a line break (unless a word is
/// hyphenated across it) or after a word ending in `;` or `:` ("Doe; Jane" is two names,
/// "Account: 12" never joins the label).
fn group(hits: &[(usize, String)], words: &[PageWord]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for (i, kind) in hits {
        let joins = |v: &Value| {
            v.kind == *kind
                && v.words.last() == Some(&(i - 1))
                && (words[*i].line == words[i - 1].line || anonymize::wraps(&words[i - 1], &words[*i]))
                && !words[i - 1].text.ends_with([';', ':'])
        };
        match out.last_mut() {
            Some(v) if *i > 0 && joins(v) => v.words.push(*i),
            _ => out.push(Value { kind: kind.clone(), words: vec![*i] }),
        }
    }
    out
}

/// Character range of a word to replace: the whole word, minus punctuation before the value's
/// first word and after its last (so "Doe," keeps its comma).
fn core_range(word: &str, first: bool, last: bool) -> (usize, usize) {
    let chars: Vec<char> = word.chars().collect();
    let keep_lead = |c: char| c.is_alphanumeric() || matches!(c, '+' | '(' | '@');
    let keep_trail = |c: char| c.is_alphanumeric() || c == ')';
    let mut s = 0;
    let mut e = chars.len();
    if first {
        while s < e && !keep_lead(chars[s]) {
            s += 1;
        }
    }
    if last {
        while e > s && !keep_trail(chars[e - 1]) {
            e -= 1;
        }
        // A possessive stays outside the value: "Doe's" becomes "Bennett's".
        if e >= s + 3 && matches!(chars[e - 1], 's' | 'S') && matches!(chars[e - 2], '\'' | '\u{2019}') {
            e -= 2;
        }
    }
    (s, e)
}

/// The real value's text, the fake for it, and each word's slice of the fake.
#[derive(Clone)]
struct Planned {
    kind: String,
    real: String,
    fake: String,
    /// Per word: (word index, char range replaced, replacement text).
    parts: Vec<(usize, (usize, usize), String)>,
}

fn plan_values(words: &[PageWord], hits: &[(usize, String)], faker: &mut Faker) -> Result<Vec<Planned>, String> {
    let mut out = Vec::new();
    for v in group(hits, words) {
        let n = v.words.len();
        let ranges: Vec<(usize, usize)> =
            v.words.iter().enumerate().map(|(k, &i)| core_range(&words[i].text, k == 0, k + 1 == n)).collect();
        let pieces: Vec<String> = v
            .words
            .iter()
            .zip(&ranges)
            .map(|(&i, &(s, e))| words[i].text.chars().skip(s).take(e - s).collect())
            .collect();
        // Words joined by a hyphenated line break are one word of the value ("Whit-" "field").
        let mut real = String::new();
        for (k, piece) in pieces.iter().enumerate() {
            if k > 0 && anonymize::wraps(&words[v.words[k - 1]], &words[v.words[k]]) {
                real = anonymize::unwrap_pair(&real, piece);
            } else {
                if k > 0 {
                    real.push(' ');
                }
                real.push_str(piece);
            }
        }
        if real.chars().filter(|c| c.is_alphanumeric()).count() < 2 {
            continue;
        }
        let fake = faker.fake(&v.kind, &real)?;
        let tokens: Vec<&str> = fake.split(' ').collect();
        let parts: Vec<_> = if tokens.len() == n && real.split(' ').count() == n {
            // Words the fake keeps as they are ("Family Trust", "LLC", "Suite") are left alone.
            v.words
                .iter()
                .zip(&ranges)
                .zip(&tokens)
                .zip(&pieces)
                .filter(|(((_, _), t), piece)| **t != piece.as_str())
                .map(|(((&i, &r), t), _)| (i, r, t.to_string()))
                .collect()
        } else {
            // A different word count: the whole fake goes where the first word was.
            v.words
                .iter()
                .zip(&ranges)
                .enumerate()
                .map(|(k, (&i, &r))| (i, r, if k == 0 { fake.clone() } else { String::new() }))
                .collect()
        };
        out.push(Planned { kind: v.kind, real, fake, parts });
    }
    Ok(out)
}

/// The page's words with every replaced part blanked out: what the copy holds besides the fakes.
fn remaining(words: &[PageWord], planned: &[Planned]) -> String {
    let mut texts: Vec<Vec<char>> = words.iter().map(|w| w.text.chars().collect()).collect();
    for p in planned {
        for (wi, (s, e), _) in &p.parts {
            if let Some(t) = texts.get_mut(*wi) {
                for c in t.iter_mut().take(*e).skip(*s) {
                    *c = ' ';
                }
            }
        }
    }
    texts.iter().map(|t| t.iter().collect::<String>()).collect::<Vec<_>>().join(" ")
}

// ---- fonts and colours ---------------------------------------------------------------------------

/// The closest of the standard PDF fonts (always available, nothing to embed).
fn standard_font(name: &str) -> &'static str {
    let n = name.to_lowercase();
    let bold = ["bold", "black", "heavy", "semibold", "demi"].iter().any(|b| n.contains(b));
    let serif = [
        "times",
        "roman",
        "serif",
        "minion",
        "garamond",
        "georgia",
        "caslon",
        "baskerville",
        "palatino",
        "cambria",
        "book",
        "century",
        "bodoni",
        "didot",
        "charter",
        "merriweather",
        "tinos",
        "liberationserif",
    ]
    .iter()
    .any(|f| n.contains(f))
        && !n.contains("sans");
    let mono = ["courier", "mono", "consol", "menlo", "typewriter", "lucidaconsole"].iter().any(|f| n.contains(f));
    match (mono, serif, bold) {
        (true, _, false) => "Courier",
        (true, _, true) => "Courier-Bold",
        (false, true, false) => "Times-Roman",
        (false, true, true) => "Times-Bold",
        (false, false, false) => "Helvetica",
        (false, false, true) => "Helvetica-Bold",
    }
}

fn rgb(hex: &str) -> [f32; 3] {
    let h = hex.trim_start_matches('#');
    let c = |i: usize| u8::from_str_radix(h.get(i..i + 2).unwrap_or("00"), 16).unwrap_or(0) as f32 / 255.0;
    if h.len() >= 6 {
        [c(0), c(2), c(4)]
    } else {
        [0.0, 0.0, 0.0]
    }
}

// ---- documents -----------------------------------------------------------------------------------

/// (kind, real, fake) for every value replaced in a document.
type Mapping = Vec<(String, String, String)>;

/// The settings shared by every document of a run.
pub struct Job<'a> {
    pub kinds: &'a [String],
    pub terms: &'a [Term],
    pub dpi: u32,
}

/// What one document's replacement produced.
pub struct DocResult {
    pub pages: usize,
    pub counts: BTreeMap<String, usize>,
    pub route: &'static str,
    pub mapping: Mapping,
    pub answers: usize,
}

/// A copy written, not yet checked.
struct Edited {
    pages: usize,
    route: &'static str,
    planned: Vec<Planned>,
    /// The original's text outside the replaced parts (for the answer key).
    remaining: String,
    /// Pages with text that does not run left to right (OCR'd in every direction by the check).
    turned: BTreeSet<usize>,
}

fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Write `<dest>.answers.json`: one `present` rule per distinct fake that a model's output can
/// only contain by reading it from the copy. Dropped: fakes too short to be distinctive (names
/// need four characters or two words), fakes equal to a real value, and fakes that also occur in
/// the copy's own text outside the replaced spans (a fake surname that is a word on the page).
fn write_answers(dest: &Path, planned: &[Planned], remaining: &str, terms: &[Term]) -> Result<usize, String> {
    let opts = core::bench::NormalizeOptions::default();
    let rest = core::bench::normalize(remaining, opts);
    let reals: BTreeSet<String> =
        planned.iter().map(|p| norm(&p.real)).chain(terms.iter().map(|t| norm(&t.text))).collect();
    let mut seen = BTreeSet::new();
    let mut counters: BTreeMap<String, usize> = BTreeMap::new();
    let mut rules = Vec::new();
    for p in planned {
        let n = norm(&p.fake);
        let single_name = fake::is_name_like(&p.kind, &p.real) && p.fake.split_whitespace().count() < 2;
        if n.chars().count() < 3 || (single_name && n.chars().count() < 4) || reals.contains(&n) {
            continue;
        }
        if super::analyze::contains_word(&rest, &core::bench::normalize(&p.fake, opts)) || !seen.insert(n) {
            continue;
        }
        let c = counters.entry(p.kind.clone()).or_insert(0);
        *c += 1;
        rules.push(json!({ "id": format!("{}-{c}", p.kind), "type": "present", "text": p.fake }));
    }
    let path = PathBuf::from(format!("{}.answers.json", dest.display()));
    std::fs::write(&path, serde_json::to_string_pretty(&rules).map_err(|e| e.to_string())? + "\n")
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(rules.len())
}

fn tally(planned: &[Planned]) -> (BTreeMap<String, usize>, Mapping) {
    let mut counts = BTreeMap::new();
    let mut mapping = Vec::new();
    for p in planned {
        *counts.entry(p.kind.clone()).or_insert(0) += 1;
        mapping.push((p.kind.clone(), p.real.clone(), p.fake.clone()));
    }
    (counts, mapping)
}

#[derive(Debug, Deserialize)]
struct Inspection {
    #[serde(default)]
    ocg: bool,
    pages: Vec<PageInspection>,
}

#[derive(Debug, Deserialize)]
struct PageInspection {
    #[serde(default)]
    rotate: i64,
    #[serde(default)]
    invisible: usize,
    #[serde(default)]
    image: f64,
}

async fn mutool_run(script: &Path, args: &[&Path]) -> Result<std::process::Output, String> {
    let cmd = stext::mutool_cmd();
    let mut c = tokio::process::Command::new(&cmd);
    c.arg("run").arg(script);
    for a in args {
        c.arg(a);
    }
    c.output().await.map_err(|e| format!("cannot run {cmd} ({}): {e}", stext::MUTOOL_HINT))
}

/// Why a PDF must go through the scan route, or `None` when its text layer can be edited: every
/// page has a text layer, runs left to right, is not turned, has no invisible text (an OCR layer
/// over a scan) and no image covering much of it, and the document has no optional layers. When
/// in doubt, scan: a text-layer edit cannot touch what is only in the pixels.
async fn scan_reason(src: &Path, pages: &[stext::Page], scratch: &Path) -> Result<Option<&'static str>, String> {
    if pages.is_empty() || pages.iter().any(|p| p.chars() < MIN_TEXT_CHARS) {
        return Ok(Some("a page has no text layer"));
    }
    if pages.iter().any(|p| p.words.iter().any(|w| !w.horizontal())) {
        return Ok(Some("text that does not run left to right"));
    }
    let script = scratch.join("inspect.js");
    std::fs::write(&script, INSPECT).map_err(|e| e.to_string())?;
    let out = mutool_run(&script, &[src]).await?;
    let info: Option<Inspection> = if out.status.success() {
        serde_json::from_slice(String::from_utf8_lossy(&out.stdout).trim().as_bytes()).ok()
    } else {
        None
    };
    let Some(info) = info else { return Ok(Some("the PDF could not be inspected")) };
    Ok(if info.pages.len() != pages.len() {
        Some("the PDF could not be inspected")
    } else if info.ocg {
        Some("optional layers")
    } else if info.pages.iter().any(|p| p.rotate.rem_euclid(360) != 0) {
        Some("a turned page")
    } else if info.pages.iter().any(|p| p.invisible > 0) {
        Some("invisible text")
    } else if info.pages.iter().any(|p| p.image > MAX_IMAGE_SHARE) {
        Some("a large image")
    } else {
        None
    })
}

/// A page's own text-layer words as [`PageWord`]s (boxes as fractions of the page).
fn stext_words(page: &stext::Page, words: &[&stext::Word]) -> Vec<PageWord> {
    let (w, h) = (page.width.max(1.0), page.height.max(1.0));
    words
        .iter()
        .map(|wd| {
            let (x0, y0, x1, y1) =
                wd.glyphs.iter().fold((f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY), |a, g| {
                    (a.0.min(g.x0), a.1.min(g.y0), a.2.max(g.x1), a.3.max(g.y1))
                });
            PageWord {
                text: wd.text(),
                bbox: core::BBox { x0: (x0 / w) as f64, y0: (y0 / h) as f64, x1: (x1 / w) as f64, y1: (y1 / h) as f64 },
                line: wd.line,
            }
        })
        .collect()
}

/// A digital PDF: edit the text layer in place with mutool.
async fn text_pdf(
    src: &Path,
    dest: &Path,
    pages: &[stext::Page],
    job: &Job<'_>,
    faker: &mut Faker,
    scratch: &Path,
) -> Result<Edited, String> {
    let mut plan_pages = Vec::new();
    let mut all: Vec<Planned> = Vec::new();
    let mut rest = Vec::new();
    for (pi, page) in pages.iter().enumerate() {
        let refs: Vec<&stext::Word> = page.words.iter().collect();
        let pw = stext_words(page, &refs);
        let hits = anonymize::detect_terms(&pw, job.kinds, job.terms);
        let planned = plan_values(&pw, &hits, faker)?;
        rest.push(remaining(&pw, &planned));
        let mut items = Vec::new();
        for p in &planned {
            for (wi, (s, e), text) in &p.parts {
                let glyphs = &page.words[*wi].glyphs[*s..*e];
                let (Some(first), Some(last)) = (glyphs.first(), glyphs.last()) else { continue };
                let (y0, y1) =
                    glyphs.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |a, g| (a.0.min(g.y0), a.1.max(g.y1)));
                // Pull the box in a hair so a neighbouring character is never caught by it.
                let rect = [first.x0 + 0.2, y0 + 0.2, last.x1 - 0.2, y1 - 0.2];
                items.push(json!({
                    "rect": rect,
                    "x": first.x,
                    "y": first.y,
                    "size": if first.size > 0.0 { first.size } else { (y1 - y0) * 0.8 },
                    "font": standard_font(&first.font),
                    "color": rgb(&first.color),
                    "width": last.x1 - first.x0,
                    "text": text,
                    "kind": p.kind,
                }));
            }
        }
        if !items.is_empty() {
            plan_pages.push(json!({ "page": pi, "items": items }));
        }
        all.extend(planned);
    }
    // Always through mutool, even with nothing to replace: off-page text, annotations and
    // metadata go in every case.
    let script = scratch.join("replace.js");
    let plan = scratch.join("plan.json");
    std::fs::write(&script, SCRIPT).map_err(|e| e.to_string())?;
    std::fs::write(&plan, json!({ "pages": plan_pages }).to_string()).map_err(|e| e.to_string())?;
    let out = mutool_run(&script, &[src, dest, &plan]).await?;
    if !out.status.success() || !dest.exists() {
        return Err(format!("mutool run failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(Edited { pages: pages.len(), route: "text", planned: all, remaining: rest.join("\n"), turned: BTreeSet::new() })
}

/// A scan (or an image, or a PDF whose text layer cannot be trusted): OCR word boxes, fakes drawn
/// into white boxes, then flattened to pixels. Text of the PDF's own layer that does not run left
/// to right (which OCR does not read) is found in that layer and replaced along its direction.
///
/// `skip`: fakes already in `src` (a repair pass over a copy), never replaced again.
#[allow(clippy::too_many_arguments)]
async fn scanned(
    doc: &DatasetDoc,
    src: &Path,
    dest: &Path,
    layer: &[stext::Page],
    job: &Job<'_>,
    faker: &mut Faker,
    scratch: &Path,
    skip: &[String],
) -> Result<Edited, String> {
    let (images, page_dpi) = anonymize::page_images(doc, src, scratch, job.dpi).await?;
    let mut pages = Vec::new();
    let mut all = Vec::new();
    let mut rest = Vec::new();
    let mut turned = BTreeSet::new();
    for (pi, (file, img)) in images.into_iter().enumerate() {
        // Text of the PDF's own layer that does not run left to right: replaced from the layer
        // below, so OCR's (often partial) reading of it is left out here.
        let page = layer.get(pi);
        let turned_words: Vec<&stext::Word> =
            page.map(|p| p.words.iter().filter(|w| !w.horizontal()).collect()).unwrap_or_default();
        let turned_boxes: Vec<core::BBox> =
            page.map(|p| stext_words(p, &turned_words)).unwrap_or_default().into_iter().map(|w| w.bbox).collect();
        let mut words = anonymize::page_words(&file).await?;
        words.retain(|w| !turned_boxes.iter().any(|b| overlap(&w.bbox, b) > 0.3));
        let mut hits = anonymize::detect_terms(&words, job.kinds, job.terms);
        if !skip.is_empty() {
            let keep: BTreeSet<usize> = group(&hits, &words)
                .into_iter()
                .filter(|v| {
                    let c: String = v.words.iter().map(|&i| verify::compact(&words[i].text)).collect();
                    !verify::like_fake(&c, skip)
                })
                .flat_map(|v| v.words)
                .collect();
            hits.retain(|(i, _)| keep.contains(i));
        }
        let planned = plan_values(&words, &hits, faker)?;
        rest.push(remaining(&words, &planned));
        let mut marks = Vec::new();
        for p in &planned {
            // One size for the whole value, from the shapes of its original letters.
            let ems: Vec<f64> = p.parts.iter().map(|(wi, _, _)| em_of(&words[*wi])).collect();
            let em = median(&ems);
            for (wi, (s, e), text) in &p.parts {
                let w = &words[*wi];
                // The whole OCR word box is repainted: put back the punctuation around the value
                // ("Doe," and "Doe's" keep their comma and 's).
                let chars: Vec<char> = w.text.chars().collect();
                let before: String = chars[..*s].iter().collect();
                let after: String = chars[*e..].iter().collect();
                let descends = w.text.chars().any(|c| "gjpqy,;".contains(c));
                let baseline = w.bbox.y1 - if descends { 0.21 * em } else { 0.0 };
                marks.push(Mark {
                    bbox: w.bbox,
                    text: Some(format!("{before}{text}{after}")),
                    em: Some(em),
                    baseline: Some(baseline),
                    rot: None,
                });
            }
        }
        all.extend(planned);
        if let Some(page) = page {
            if !turned_words.is_empty() {
                turned.insert(pi);
                let pw = stext_words(page, &turned_words);
                let hits = anonymize::detect_terms(&pw, job.kinds, job.terms);
                let planned = plan_values(&pw, &hits, faker)?;
                rest.push(remaining(&pw, &planned));
                let h = page.height.max(1.0) as f64;
                let w = page.width.max(1.0) as f64;
                for p in &planned {
                    for (wi, (s, e), text) in &p.parts {
                        let word = turned_words[*wi];
                        let chars: Vec<char> = pw[*wi].text.chars().collect();
                        let before: String = chars[..*s].iter().collect();
                        let after: String = chars[*e..].iter().collect();
                        let g = &word.glyphs[0];
                        let size = if g.size > 0.0 { g.size as f64 } else { 10.0 };
                        marks.push(Mark {
                            bbox: pw[*wi].bbox,
                            text: Some(format!("{before}{text}{after}")),
                            em: Some(size / h),
                            baseline: None,
                            rot: Some(Rot {
                                x: g.x as f64 / w,
                                y: g.y as f64 / h,
                                dx: word.dir.0 as f64,
                                dy: word.dir.1 as f64,
                            }),
                        });
                    }
                }
                all.extend(planned);
            }
        }
        pages.push((img, marks));
    }
    anonymize::flatten(&pages, page_dpi, dest, scratch).await?;
    Ok(Edited { pages: pages.len(), route: "scan", planned: all, remaining: rest.join("\n"), turned })
}

/// The share of `a`'s area that lies inside `b`.
fn overlap(a: &core::BBox, b: &core::BBox) -> f64 {
    let w = (a.x1.min(b.x1) - a.x0.max(b.x0)).max(0.0);
    let h = (a.y1.min(b.y1) - a.y0.max(b.y0)).max(0.0);
    let area = ((a.x1 - a.x0) * (a.y1 - a.y0)).max(1e-9);
    w * h / area
}

/// The font size (em, as a fraction of the page height) that would give an OCR word box its
/// height: a box only reaches from the tallest to the lowest of the word's own letters.
fn em_of(w: &PageWord) -> f64 {
    let h = (w.bbox.y1 - w.bbox.y0).max(0.0);
    let tall = w.text.chars().any(|c| c.is_uppercase() || c.is_ascii_digit() || "bdfhklt'".contains(c));
    let deep = w.text.chars().any(|c| "gjpqy,;".contains(c));
    let ratio = match (tall, deep) {
        (true, true) => 0.92,
        (true, false) => 0.72,
        (false, true) => 0.70,
        (false, false) => 0.50,
    };
    h / ratio
}

fn median(v: &[f64]) -> f64 {
    let mut v: Vec<f64> = v.iter().copied().filter(|x| x.is_finite() && *x > 0.0).collect();
    if v.is_empty() {
        return 0.01;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    v[v.len() / 2]
}

/// Replace the personal data in one document, check the copy, and write `dest` and
/// `dest.answers.json`. On any error, including a failed check, neither file is left behind.
pub async fn replace_doc(
    root: &Path,
    dest: &Path,
    doc: &DatasetDoc,
    job: &Job<'_>,
    faker: &mut Faker,
) -> Result<DocResult, String> {
    let scratch = Scratch::new("replace")?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let result = replace_checked(root, dest, doc, job, faker, scratch.path()).await;
    if result.is_err() {
        let _ = std::fs::remove_file(dest);
        let _ = std::fs::remove_file(format!("{}.answers.json", dest.display()));
    }
    result
}

async fn replace_checked(
    root: &Path,
    dest: &Path,
    doc: &DatasetDoc,
    job: &Job<'_>,
    faker: &mut Faker,
    scratch: &Path,
) -> Result<DocResult, String> {
    let src = root.join(&doc.id);
    // The copy is written and checked in the private scratch folder and moved to `dest` only once
    // it passed, so an interrupted run never leaves an unchecked copy in the output.
    let ext = dest.extension().and_then(|e| e.to_str()).unwrap_or("pdf");
    let work = scratch.join(format!("checked-copy.{ext}"));
    let layer = if doc.kind == "pdf" { stext::read(&src, scratch).await? } else { Vec::new() };
    let text_route = doc.kind == "pdf" && scan_reason(&src, &layer, scratch).await?.is_none();
    let mut edited = if text_route {
        text_pdf(&src, &work, &layer, job, faker, scratch).await?
    } else {
        scanned(doc, &src, &work, &layer, job, faker, scratch, &[]).await?
    };
    // The final check: whatever the edit missed, a copy that still shows a real value is not kept.
    let mut earlier = Vec::new();
    let mut failed = check(&edited, &earlier, &work, job, scratch).await?;
    if !failed.is_empty() && edited.route == "text" {
        // Still readable after a text-layer edit (in an image, say, or in text MuPDF does not
        // extract): redo it through OCR, which replaces what the pages show, and check again,
        // still for every value the text layer held, even one OCR now misreads.
        earlier = std::mem::take(&mut edited.planned);
        let _ = std::fs::remove_file(&work);
        edited = scanned(doc, &src, &work, &layer, job, faker, scratch, &[]).await?;
        failed = check(&edited, &earlier, &work, job, scratch).await?;
    }
    if !failed.is_empty() && edited.route == "scan" {
        // OCR reads a page a little differently once fakes are drawn on it (a number that ran
        // into its neighbour now stands alone): one repair pass over the copy itself replaces
        // what is readable there now, leaving the fakes already drawn, and the copy is checked
        // again.
        let first = scratch.join(format!("first-pass.{ext}"));
        std::fs::rename(&work, &first).map_err(|e| e.to_string())?;
        let skip: Vec<String> = edited.planned.iter().map(|p| verify::compact(&p.fake)).collect();
        let mut again = scanned(doc, &first, &work, &[], job, faker, scratch, &skip).await?;
        let _ = std::fs::remove_file(&first);
        let mut planned = std::mem::take(&mut edited.planned);
        // A fake OCR misread beyond the tolerance was replaced again: the new fake stands for the
        // first value (mapping and answer key), and the misreading stays a probe.
        for p2 in &mut again.planned {
            let r2 = verify::compact(&p2.real);
            let first = planned.iter().position(|p1| {
                p1.kind == p2.kind && verify::edit_distance(&r2, &verify::compact(&p1.fake)) * 2 <= r2.chars().count()
            });
            if let Some(k) = first {
                let p1 = planned.remove(k);
                earlier.push(Planned {
                    kind: p2.kind.clone(),
                    real: p2.real.clone(),
                    fake: p2.fake.clone(),
                    parts: Vec::new(),
                });
                earlier.push(p1.clone());
                p2.real = p1.real;
            }
        }
        planned.append(&mut again.planned);
        again.planned = planned;
        again.turned = std::mem::take(&mut edited.turned);
        edited = again;
        failed = check(&edited, &earlier, &work, job, scratch).await?;
    }
    if !failed.is_empty() {
        return Err(format!(
            "{VERIFY_FAILED}: a replaced value is still readable in the copy ({}); the copy was removed",
            failed.join(", ")
        ));
    }
    let _ = std::fs::remove_file(dest);
    if std::fs::rename(&work, dest).is_err() {
        std::fs::copy(&work, dest).map_err(|e| e.to_string())?;
    }
    let answers = write_answers(dest, &edited.planned, &edited.remaining, job.terms)?;
    let (counts, mapping) = tally(&edited.planned);
    Ok(DocResult { pages: edited.pages, counts, route: edited.route, mapping, answers })
}

/// The channels of the final check in which a real value of this copy (or of an `earlier`
/// attempt), a term, or any personal data the detectors still find is readable.
async fn check(
    edited: &Edited,
    earlier: &[Planned],
    copy: &Path,
    job: &Job<'_>,
    scratch: &Path,
) -> Result<Vec<&'static str>, String> {
    let values: Vec<(String, String)> =
        edited.planned.iter().chain(earlier).map(|p| (p.kind.clone(), p.real.clone())).collect();
    let probes = verify::probes(&values, job.terms);
    let fakes: Vec<String> = edited.planned.iter().map(|p| p.fake.clone()).collect();
    let kept: Vec<String> = edited.remaining.split_whitespace().map(str::to_string).collect();
    verify::check(copy, &probes, job.kinds, &fakes, &kept, job.dpi, &edited.turned, scratch).await
}

// ---- the key and the mapping ---------------------------------------------------------------------

/// Write a file only its owner can read (0600 on unix), replacing any earlier one.
pub fn write_private(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let body = serde_json::to_string_pretty(value).map_err(|e| e.to_string())? + "\n";
    write_private_text(path, &body)
}

fn write_private_text(path: &Path, body: &str) -> Result<(), String> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(path).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    f.write_all(body.as_bytes()).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// The output's private state folder (0700 on unix): key, mapping, fakes handed out, and the
/// table of original document names. Never to be shared.
pub fn state_dir(out: &Path) -> Result<PathBuf, String> {
    let dir = out.join(STATE_DIR);
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

/// The key under `out`'s state folder: read it back (update) or create it.
pub fn key(out: &Path, update: bool) -> Result<[u8; 32], String> {
    let dir = state_dir(out)?;
    let path = dir.join("key");
    if update {
        let hex = std::fs::read_to_string(&path)
            .map_err(|_| format!("{} has no earlier replace run to update", out.display()))?;
        let bytes: Vec<u8> = (0..hex.trim().len() / 2)
            .filter_map(|i| u8::from_str_radix(hex.trim().get(2 * i..2 * i + 2)?, 16).ok())
            .collect();
        return bytes.try_into().map_err(|_| format!("{} is damaged", path.display()));
    }
    let key = fake::new_key();
    write_private_text(&path, &(key.iter().map(|b| format!("{b:02x}")).collect::<String>() + "\n"))?;
    Ok(key)
}

const FAKER_FILE: &str = "fakes.json";

/// The fakes an earlier run handed out (empty when there is none).
pub fn load_faker_state(out: &Path) -> fake::FakerState {
    std::fs::read_to_string(out.join(STATE_DIR).join(FAKER_FILE))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn save_faker_state(out: &Path, state: &fake::FakerState) -> Result<(), String> {
    write_private(&state_dir(out)?.join(FAKER_FILE), state)
}

#[derive(Serialize)]
struct MappingEntry<'a> {
    document: &'a str,
    kind: &'a str,
    real: &'a str,
    fake: &'a str,
}

/// Real-to-fake pairs, for the owner of the data only: never printed, never returned by a tool.
pub fn write_mapping(out: &Path, rows: &[(String, String, String, String)]) -> Result<(), String> {
    let path = state_dir(out)?.join("mapping.json");
    let entries: Vec<MappingEntry> =
        rows.iter().map(|(d, k, r, f)| MappingEntry { document: d, kind: k, real: r, fake: f }).collect();
    write_private(&path, &entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(text: &str) -> PageWord {
        PageWord { text: text.into(), bbox: core::BBox { x0: 0.1, y0: 0.1, x1: 0.2, y1: 0.12 }, line: 0 }
    }

    fn words(text: &str) -> Vec<PageWord> {
        text.lines()
            .enumerate()
            .flat_map(|(line, l)| l.split_whitespace().map(move |t| PageWord { line, ..w(t) }))
            .collect()
    }

    fn reals(text: &str, kinds: &[&str], terms: &[(&str, &str)]) -> Vec<(String, String)> {
        let ws = words(text);
        let terms: Vec<(String, String)> = terms.iter().map(|(t, k)| (t.to_string(), k.to_string())).collect();
        let kinds: Vec<String> = kinds.iter().map(|k| k.to_string()).collect();
        let hits = anonymize::detect_terms(&ws, &kinds, &expand(&terms));
        let mut faker = Faker::new([3u8; 32]);
        faker.register_terms(&terms);
        plan_values(&ws, &hits, &mut faker).unwrap().into_iter().map(|p| (p.kind, p.real)).collect()
    }

    #[test]
    fn terms_file_is_typed_per_document() {
        let f: TermsFile = serde_json::from_str(
            r#"{"terms": ["Acme Bank", {"text": "Jane Doe", "type": "person"}],
                "documents": {"statements/q1.pdf": [{"text": "Doe Family Trust", "type": "household"}],
                              "other.pdf": [{"text": "12 Elm St", "type": "address"}]}}"#,
        )
        .unwrap();
        let t = f.for_doc("statements/q1.pdf");
        assert!(t.contains(&("Acme Bank".into(), "term".into())));
        assert!(t.contains(&("Doe Family Trust".into(), "household".into())));
        assert!(!t.iter().any(|(x, _)| x == "12 Elm St"));
        assert!(f.for_doc("x/other.pdf").iter().any(|(x, _)| x == "12 Elm St"), "matched by file name");
        let bad: TermsFile = serde_json::from_str(r#"{"terms": [{"text": "x", "type": "pet"}]}"#).unwrap();
        assert!(typed(&bad.terms).is_err());
    }

    #[test]
    fn values_are_replaced_word_by_word_keeping_punctuation() {
        let words: Vec<PageWord> = ["I,", "Jane", "Doe,", "Governor.", "Call", "(575)", "524-8061."].map(w).to_vec();
        let terms = expand(&[("Jane Doe".into(), "person".into())]);
        let hits = anonymize::detect_terms(&words, &["phone".to_string()], &terms);
        let mut faker = Faker::new([1u8; 32]);
        faker.register_terms(&[("Jane Doe".into(), "person".into())]);
        let planned = plan_values(&words, &hits, &mut faker).unwrap();
        assert_eq!(planned.len(), 2, "{:?}", planned.iter().map(|p| &p.real).collect::<Vec<_>>());
        assert_eq!(planned[0].real, "Jane Doe");
        // "Doe," keeps its comma: only "Doe" is replaced.
        assert_eq!(planned[0].parts[1].1, (0, 3));
        assert_eq!(planned[1].real, "(575) 524-8061");
        // The area code is kept by the fake, so "(575)" is left alone; only the number is redrawn.
        assert_eq!(planned[1].parts.len(), 1);
        assert_eq!((planned[1].parts[0].0, planned[1].parts[0].1), (6, (0, 8)), "the full stop stays");
        assert!(planned[1].fake.starts_with("(575) 555-01"), "{}", planned[1].fake);
        // A possessive matches the name and keeps its 's: "Doe's" -> "<fake>'s".
        let pw = [w("Mrs."), w("Doe's"), w("pension.")];
        let phits = anonymize::detect_terms(&pw, &[], &terms);
        let pp = plan_values(&pw, &phits, &mut faker).unwrap();
        assert_eq!(pp.len(), 1, "{phits:?}");
        assert_eq!((pp[0].real.as_str(), pp[0].parts[0].1), ("Doe", (0, 3)));
        // A standalone surname elsewhere gets the same fake surname, a first name the same first name.
        let again = plan_values(&[w("Doe")], &[(0, "person".to_string())], &mut faker).unwrap();
        assert_eq!(again[0].fake, planned[0].fake.split(' ').nth(1).unwrap());
        let jane = plan_values(&[w("Jane")], &[(0, "person".to_string())], &mut faker).unwrap();
        assert_eq!(jane[0].fake, planned[0].fake.split(' ').next().unwrap());
    }

    #[test]
    fn short_name_parts_match_only_when_capitalised() {
        let terms = [("Jane Wu", "person")];
        let found = reals("Dear Mr. Wu,\nWU, JANE\nthe wu-tang clan\nWuhan", &[], &terms);
        assert_eq!(found, [("person".into(), "Wu".into()), ("person".into(), "WU, JANE".into())]);
        // "Jane Price": the capitalised surname is the name, "price" in running text is not.
        let found = reals("Total price 99.00\nMs. Price signed", &["account"], &[("Jane Price", "person")]);
        assert_eq!(found, [("person".into(), "Price".into())]);
        // Non-cased scripts match as given.
        let found = reals("签名 王伟", &[], &[("李 王伟", "person")]);
        assert_eq!(found, [("person".into(), "王伟".into())]);
    }

    #[test]
    fn values_never_join_across_a_line_or_a_colon() {
        let terms = [("Jane Doe", "person"), ("Ivan Petrov", "person")];
        let found = reals("Doe; Petrov\nJane\nDoe", &[], &terms);
        let r: Vec<&str> = found.iter().map(|(_, r)| r.as_str()).collect();
        assert_eq!(r, ["Doe", "Petrov", "Jane", "Doe"]);
        let found = reals("Account: 12345678 Phone: 415 555 2671", &["account", "phone"], &[]);
        assert_eq!(found, [("account".into(), "12345678".into()), ("phone".into(), "415 555 2671".into())]);
    }

    #[test]
    fn hyphenated_and_line_wrapped_names_are_found() {
        let terms = [("Jane Doe", "person"), ("Robert Whitfield", "person")];
        // A name part inside a hyphenated word, capitalised: the whole word is replaced.
        let found = reals("Jane Smith-Doe signed\nDoe-run permit\nthe doe-eyed deer", &[], &terms);
        let r: Vec<&str> = found.iter().map(|(_, r)| r.as_str()).collect();
        assert_eq!(r, ["Jane Smith-Doe", "Doe-run"]);
        // A name hyphenated at the end of a line: both halves are replaced.
        let found = reals("Co-owner: Robert Whit-\nfield and family", &[], &terms);
        let r: Vec<&str> = found.iter().map(|(_, r)| r.as_str()).collect();
        assert_eq!(r, ["Robert Whitfield"]);
        // Other dashes and slashes join compounds too.
        let found = reals("Smith\u{2013}Doe and Doe/Smith", &[], &terms);
        assert_eq!(found.len(), 2);
        // An ordinary hyphenated line break stays.
        assert!(reals("a well-\nknown fact", &[], &terms).is_empty());
    }

    #[test]
    fn amounts_dates_and_plan_numbers_near_cue_words_stay() {
        let text = "Loan amount: 250000.00\nActivity 20240115\nPlan year 401000\nAccount total $123456\n\
                    Account balance 1,234,567\nAcct # 98765432\nAccount No. XXXX-4821\nA/C 55501234";
        let found = reals(text, &["account"], &[]);
        let r: Vec<&str> = found.iter().map(|(_, r)| r.as_str()).collect();
        assert_eq!(r, ["98765432", "XXXX-4821", "55501234"]);
    }

    fn planned(kind: &str, real: &str, fake: &str) -> Planned {
        Planned { kind: kind.into(), real: real.into(), fake: fake.into(), parts: Vec::new() }
    }

    #[test]
    fn the_answer_key_keeps_only_distinctive_fakes() {
        let dir = crate::eval::dataset::tempdir("answers");
        let dest = dir.join("doc-0001.pdf");
        let terms = vec![Term::new("Иван Петров", "person"), Term::new("王伟", "person")];
        let all = vec![
            planned("person", "Jane Doe", "Alma Orr"),
            planned("person", "Doe", "Orr"),     // a name of three letters: too short
            planned("person", "Petrov", "Tate"), // also a word on the page ("Tate Gallery")
            planned("person", "Иван Петров", "Иван Петров"), // never a real value
            planned("person", "王伟", "Hale"),
            planned("account", "12345678", "90817263"),
        ];
        let n = write_answers(&dest, &all, "Visit the Tate Gallery. Total 99.00", &terms).unwrap();
        let key = std::fs::read_to_string(dir.join("doc-0001.pdf.answers.json")).unwrap();
        assert_eq!(n, 3, "{key}");
        for (want, yes) in [("Alma Orr", true), ("Hale", true), ("90817263", true), ("\"Orr\"", false), ("Tate", false)]
        {
            assert_eq!(key.contains(want), yes, "{want}: {key}");
        }
        assert!(!key.contains("Иван") && !key.contains("王伟"), "{key}");
        // "estate" on the page does not hide the fake "Tate".
        let n = write_answers(&dest, &[planned("person", "Petrov", "Tate")], "real estate", &[]).unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn picks_the_closest_standard_font() {
        assert_eq!(standard_font("AAAAAE+Minion-Regular"), "Times-Roman");
        assert_eq!(standard_font("Arial-BoldMT"), "Helvetica-Bold");
        assert_eq!(standard_font("CourierNewPSMT"), "Courier");
        assert_eq!(standard_font("SourceSansPro"), "Helvetica");
        assert_eq!(rgb("#231f20")[0], 0x23 as f32 / 255.0);
    }
}
