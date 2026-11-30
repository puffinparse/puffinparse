//! `eval anonymize --mode replace`: consistent fake values in place of personal data.
//!
//! Digital PDFs keep their text layer. Their words and positions come from MuPDF (`stext`);
//! `mutool run` removes the original characters under each value, a true redaction with no box
//! drawn, and writes the fake at the same baseline in the closest standard font. Scanned PDFs and
//! images go through the OCR route of redact mode, with the fake drawn into a white box instead of
//! a black one before the page is flattened to pixels.
//!
//! Next to each copy, `<copy>.answers.json` lists every fake inserted, as benchmark `present`
//! rules: a known answer each model's output can be checked against (`eval analyze` does this
//! automatically). The real-to-fake mapping and the key the fakes are derived from stay in the
//! output's hidden `.puffinparse-anonymize/` folder. No tool or report ever prints a real value.

use super::anonymize::{self, Mark, PageWord};
use super::dataset::DatasetDoc;
use super::fake::{self, Faker};
use super::stext;
use puffinparse_core as core;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const SCRIPT: &str = include_str!("mutool_replace.js");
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

/// Person and household names also match word by word, so "Mr. Doe" or "DOE" alone is caught
/// once "Jane Doe" is known.
pub fn expand(terms: &[(String, String)]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = terms.to_vec();
    let mut seen: BTreeSet<String> = terms.iter().map(|(t, _)| t.to_lowercase()).collect();
    for (t, kind) in terms {
        if kind != "person" && kind != "household" {
            continue;
        }
        for w in t.split_whitespace() {
            let core: String = w.chars().filter(|c| c.is_alphanumeric()).collect();
            if core.chars().count() >= 3
                && core.chars().next().is_some_and(char::is_uppercase)
                && !fake::is_kept_word(&core)
                && seen.insert(core.to_lowercase())
            {
                out.push((core, kind.clone()));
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

fn group(hits: &[(usize, String)]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for (i, kind) in hits {
        match out.last_mut() {
            Some(v) if v.kind == *kind && v.words.last() == Some(&(i - 1)) => v.words.push(*i),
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
struct Planned {
    kind: String,
    real: String,
    fake: String,
    /// Per word: (word index, char range replaced, replacement text).
    parts: Vec<(usize, (usize, usize), String)>,
}

fn plan_values(words: &[String], hits: &[(usize, String)], faker: &mut Faker) -> Vec<Planned> {
    let mut out = Vec::new();
    for v in group(hits) {
        let n = v.words.len();
        let ranges: Vec<(usize, usize)> =
            v.words.iter().enumerate().map(|(k, &i)| core_range(&words[i], k == 0, k + 1 == n)).collect();
        let pieces: Vec<String> =
            v.words.iter().zip(&ranges).map(|(&i, &(s, e))| words[i].chars().skip(s).take(e - s).collect()).collect();
        let real = pieces.join(" ");
        if real.chars().filter(|c| c.is_alphanumeric()).count() < 2 {
            continue;
        }
        let fake = faker.fake(&v.kind, &real);
        let tokens: Vec<&str> = fake.split(' ').collect();
        let parts: Vec<_> = if tokens.len() == n {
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
    out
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
    pub terms: &'a [(String, String)],
    pub dpi: u32,
}

/// What one document's replacement produced.
pub struct DocResult {
    pub pages: usize,
    pub counts: BTreeMap<String, usize>,
    /// Real values that could still be read in the copy's text layer afterwards.
    pub leftovers: usize,
    pub route: &'static str,
    pub mapping: Mapping,
    pub answers: usize,
}

fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn write_answers(dest: &Path, planned: &[Planned]) -> Result<usize, String> {
    let mut seen = BTreeSet::new();
    let mut counters: BTreeMap<String, usize> = BTreeMap::new();
    let mut rules = Vec::new();
    for p in planned {
        // A fake too short to be distinctive would pass by accident.
        if norm(&p.fake).len() < 3 || !seen.insert(p.fake.clone()) {
            continue;
        }
        let n = counters.entry(p.kind.clone()).or_insert(0);
        *n += 1;
        rules.push(json!({ "id": format!("{}-{n}", p.kind), "type": "present", "text": p.fake }));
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

/// A digital PDF: edit the text layer in place with mutool.
async fn text_pdf(
    src: &Path,
    dest: &Path,
    pages: &[stext::Page],
    job: &Job<'_>,
    faker: &mut Faker,
    scratch: &Path,
) -> Result<DocResult, String> {
    let mut plan_pages = Vec::new();
    let mut all: Vec<Planned> = Vec::new();
    for (pi, page) in pages.iter().enumerate() {
        let (w, h) = (page.width.max(1.0), page.height.max(1.0));
        let pw: Vec<PageWord> = page
            .words
            .iter()
            .map(|wd| {
                let (x0, y0, x1, y1) = wd
                    .glyphs
                    .iter()
                    .fold((f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY), |a, g| {
                        (a.0.min(g.x0), a.1.min(g.y0), a.2.max(g.x1), a.3.max(g.y1))
                    });
                PageWord {
                    text: wd.text(),
                    bbox: core::BBox {
                        x0: (x0 / w) as f64,
                        y0: (y0 / h) as f64,
                        x1: (x1 / w) as f64,
                        y1: (y1 / h) as f64,
                    },
                }
            })
            .collect();
        let texts: Vec<String> = pw.iter().map(|p| p.text.clone()).collect();
        let hits = anonymize::detect_typed(&pw, job.kinds, job.terms);
        let planned = plan_values(&texts, &hits, faker);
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
                }));
            }
        }
        if !items.is_empty() {
            plan_pages.push(json!({ "page": pi, "items": items }));
        }
        all.extend(planned);
    }
    if plan_pages.is_empty() {
        std::fs::copy(src, dest).map_err(|e| format!("cannot write {}: {e}", dest.display()))?;
    } else {
        let script = scratch.join("replace.js");
        let plan = scratch.join("plan.json");
        std::fs::write(&script, SCRIPT).map_err(|e| e.to_string())?;
        std::fs::write(&plan, json!({ "pages": plan_pages }).to_string()).map_err(|e| e.to_string())?;
        let cmd = stext::mutool_cmd();
        let out = tokio::process::Command::new(&cmd)
            .arg("run")
            .arg(&script)
            .arg(src)
            .arg(dest)
            .arg(&plan)
            .output()
            .await
            .map_err(|e| format!("cannot run {cmd} ({}): {e}", stext::MUTOOL_HINT))?;
        if !out.status.success() || !dest.exists() {
            return Err(format!("mutool run failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
        }
    }
    // Check the copy: no real value may still be readable in its text layer.
    let after = stext::read(dest, scratch).await?;
    let text: String = after.iter().flat_map(|p| p.words.iter().map(stext::Word::text)).collect::<Vec<_>>().join(" ");
    let haystack = format!(" {} ", text.split_whitespace().map(norm).collect::<Vec<_>>().join(" "));
    let leftovers = all
        .iter()
        .map(|p| p.real.split_whitespace().map(norm).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" "))
        .filter(|r| r.len() >= 3)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|r| haystack.contains(&format!(" {r} ")))
        .count();
    let answers = write_answers(dest, &all)?;
    let (counts, mapping) = tally(&all);
    Ok(DocResult { pages: pages.len(), counts, leftovers, route: "text", mapping, answers })
}

/// A scan (or an image): OCR word boxes, fakes drawn into white boxes, then flattened to pixels.
async fn scanned(
    doc: &DatasetDoc,
    src: &Path,
    dest: &Path,
    job: &Job<'_>,
    faker: &mut Faker,
    scratch: &Path,
) -> Result<DocResult, String> {
    let (images, page_dpi) = anonymize::page_images(doc, src, scratch, job.dpi).await?;
    let mut pages = Vec::new();
    let mut all = Vec::new();
    for (file, img) in images {
        let words = anonymize::page_words(&file).await?;
        let texts: Vec<String> = words.iter().map(|w| w.text.clone()).collect();
        let hits = anonymize::detect_typed(&words, job.kinds, job.terms);
        let planned = plan_values(&texts, &hits, faker);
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
                });
            }
        }
        all.extend(planned);
        pages.push((img, marks));
    }
    anonymize::flatten(&pages, page_dpi, dest, scratch).await?;
    let answers = write_answers(dest, &all)?;
    let (counts, mapping) = tally(&all);
    Ok(DocResult { pages: pages.len(), counts, leftovers: 0, route: "scan", mapping, answers })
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

/// Replace the personal data in one document; writes `dest` and `dest.answers.json`.
pub async fn replace_doc(
    root: &Path,
    dest: &Path,
    doc: &DatasetDoc,
    job: &Job<'_>,
    faker: &mut Faker,
) -> Result<DocResult, String> {
    let src = root.join(&doc.id);
    let scratch = std::env::temp_dir().join(format!("puffinparse-replace-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&scratch).map_err(|e| e.to_string())?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let result = async {
        if doc.kind == "pdf" {
            let pages = stext::read(&src, &scratch).await?;
            // Any page without a text layer (a scanned page) sends the whole document through the
            // OCR route: a text-layer edit would leave that page's personal data untouched.
            if !pages.is_empty() && pages.iter().all(|p| p.chars() >= MIN_TEXT_CHARS) {
                return text_pdf(&src, dest, &pages, job, faker, &scratch).await;
            }
        }
        scanned(doc, &src, dest, job, faker, &scratch).await
    }
    .await;
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

// ---- the key and the mapping ---------------------------------------------------------------------

#[cfg(unix)]
fn private(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}
#[cfg(not(unix))]
fn private(_: &Path) {}

/// The key under `out`'s state folder: read it back (update) or create it.
pub fn key(out: &Path, update: bool) -> Result<[u8; 32], String> {
    let dir = out.join(STATE_DIR);
    let path = dir.join("key");
    if update {
        let hex = std::fs::read_to_string(&path)
            .map_err(|_| format!("{} has no earlier replace run to update", out.display()))?;
        let bytes: Vec<u8> = (0..hex.trim().len() / 2)
            .filter_map(|i| u8::from_str_radix(hex.trim().get(2 * i..2 * i + 2)?, 16).ok())
            .collect();
        return bytes.try_into().map_err(|_| format!("{} is damaged", path.display()));
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let key = fake::new_key();
    std::fs::write(&path, key.iter().map(|b| format!("{b:02x}")).collect::<String>() + "\n")
        .map_err(|e| e.to_string())?;
    private(&path);
    Ok(key)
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
    let path = out.join(STATE_DIR).join("mapping.json");
    let entries: Vec<MappingEntry> =
        rows.iter().map(|(d, k, r, f)| MappingEntry { document: d, kind: k, real: r, fake: f }).collect();
    std::fs::write(&path, serde_json::to_string_pretty(&entries).map_err(|e| e.to_string())? + "\n")
        .map_err(|e| e.to_string())?;
    private(&path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(text: &str) -> PageWord {
        PageWord { text: text.into(), bbox: core::BBox { x0: 0.1, y0: 0.1, x1: 0.2, y1: 0.12 } }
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
        let texts: Vec<String> = words.iter().map(|w| w.text.clone()).collect();
        let terms = expand(&[("Jane Doe".into(), "person".into())]);
        let hits = anonymize::detect_typed(&words, &["phone".to_string()], &terms);
        let mut faker = Faker::new([1u8; 32]);
        let planned = plan_values(&texts, &hits, &mut faker);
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
        let ptexts: Vec<String> = pw.iter().map(|w| w.text.clone()).collect();
        let phits = anonymize::detect_typed(&pw, &[], &terms);
        let pp = plan_values(&ptexts, &phits, &mut faker);
        assert_eq!(pp.len(), 1, "{phits:?}");
        assert_eq!((pp[0].real.as_str(), pp[0].parts[0].1), ("Doe", (0, 3)));
        // A standalone surname elsewhere gets the same fake surname.
        let again = plan_values(&["Doe".to_string()], &[(0, "person".to_string())], &mut faker);
        assert_eq!(again[0].fake, planned[0].fake.split(' ').nth(1).unwrap());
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
