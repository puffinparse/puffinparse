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
use std::sync::Mutex;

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

// ---- finding values on a page --------------------------------------------------------------------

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

/// A value found on a page, before its fake is chosen.
struct Found {
    kind: String,
    real: String,
    /// Per word: (word index, char range covered, the word's text in that range).
    spans: Vec<(usize, (usize, usize), String)>,
    /// Found by its letters and digits as a [`Known`] value rather than by the detectors: its
    /// fake is spread over the words character by character.
    located: bool,
}

/// The values of the detectors' matches (`runs`, see [`anonymize::detect_runs`]): each match of
/// a pattern is one value; consecutive term words of one kind are joined into one (see
/// [`group`]), so "WU, JANE" is one name.
fn values_of(words: &[PageWord], runs: &[(Vec<usize>, String)]) -> Vec<Value> {
    let is_term = |k: &str| anonymize::TERM_KINDS.contains(&k);
    let mut term_hits: Vec<(usize, String)> =
        runs.iter().filter(|(_, k)| is_term(k)).flat_map(|(r, k)| r.iter().map(move |i| (*i, k.clone()))).collect();
    term_hits.sort_by_key(|(i, _)| *i);
    let mut out = group(&term_hits, words);
    out.extend(runs.iter().filter(|(_, k)| !is_term(k)).map(|(r, k)| Value { kind: k.clone(), words: r.clone() }));
    out.sort_by_key(|v| v.words[0]);
    out
}

/// The values found on a page, with their real text and the characters of each word they cover.
fn detected(words: &[PageWord], values: Vec<Value>) -> Vec<Found> {
    let mut out = Vec::new();
    for v in values {
        let n = v.words.len();
        let spans: Vec<(usize, (usize, usize), String)> = v
            .words
            .iter()
            .enumerate()
            .map(|(k, &i)| {
                let (mut s, e) = core_range(&words[i].text, k == 0, k + 1 == n);
                // A label glued to a number stays ("SSN:" of "SSN:123-45-6789").
                if k == 0 && !anonymize::TERM_KINDS.contains(&v.kind.as_str()) {
                    s = s.max(anonymize::label_len(&words[i].text)).min(e);
                }
                (i, (s, e), words[i].text.chars().skip(s).take(e - s).collect())
            })
            .collect();
        // Words joined by a hyphenated line break are one word of the value ("Whit-" "field").
        let mut real = String::new();
        for (k, (_, _, piece)) in spans.iter().enumerate() {
            if k > 0 && anonymize::wraps(&words[v.words[k - 1]], &words[v.words[k]]) {
                real = anonymize::unwrap_pair(&real, piece);
            } else {
                if k > 0 {
                    real.push(' ');
                }
                real.push_str(piece);
            }
        }
        out.push(Found { kind: v.kind, real, spans, located: false });
    }
    out
}

/// A value known before a page is read (found in another reading of the document, in an earlier
/// attempt, or a term): found again on the page by its letters and digits, however the page's
/// words split or join them ("12345678" read as "1234 5678", "Jane Doe" as "JaneDoe").
#[derive(Debug, Clone)]
pub struct Known {
    pub kind: String,
    pub real: String,
    compact: String,
    /// A single name word: found only where written Capitalised or ALL CAPS.
    cased: bool,
}

impl Known {
    pub fn new(kind: &str, real: &str) -> Self {
        let compact = verify::compact(real);
        let single = real.split(|c: char| !c.is_alphanumeric()).filter(|r| !r.is_empty()).count() == 1;
        let cased = single && matches!(kind, "person" | "household") && real.chars().any(char::is_alphabetic);
        Self { kind: kind.to_string(), real: real.trim().to_string(), compact, cased }
    }
}

/// Every value to look for again: the `values` (kind, real) and what the final check looks for
/// in the `terms` (whole terms, single name words, pairs of words of a firm or address), longest
/// first, so the edit replaces whatever the check would find.
pub fn known_values(values: &[(String, String)], terms: &[Term]) -> Vec<Known> {
    let mut seen = BTreeSet::new();
    let mut out: Vec<Known> = Vec::new();
    let from_terms = verify::probes(&[], terms).into_iter().map(|p| Known {
        kind: p.kind,
        real: p.text,
        compact: p.compact,
        cased: p.cased,
    });
    for k in values.iter().map(|(kind, real)| Known::new(kind, real)).chain(from_terms) {
        if k.compact.chars().count() >= 2 && seen.insert((k.compact.clone(), k.cased)) {
            out.push(k);
        }
    }
    out.sort_by_key(|k| std::cmp::Reverse(k.compact.chars().count()));
    out
}

/// Where the `known` values are spelled on a page, in words not `taken`: the letters and digits
/// of consecutive words (across word and line breaks, as [`verify::found`] reads them) that make
/// up exactly one value, starting and ending on a word boundary or punctuation.
fn locate(words: &[PageWord], known: &[Known], taken: &[bool]) -> Vec<Found> {
    struct Run {
        word: usize,
        s: usize,
        e: usize,
        text: String,
        lower: String,
    }
    // `None` stands for a taken word: no value runs across it.
    let mut runs: Vec<Option<Run>> = Vec::new();
    for (wi, w) in words.iter().enumerate() {
        if taken.get(wi).copied().unwrap_or(false) {
            runs.push(None);
            continue;
        }
        let chars: Vec<char> = w.text.chars().collect();
        let mut k = 0;
        while k < chars.len() {
            if !chars[k].is_alphanumeric() {
                k += 1;
                continue;
            }
            let s = k;
            while k < chars.len() && chars[k].is_alphanumeric() {
                k += 1;
            }
            let text: String = chars[s..k].iter().collect();
            runs.push(Some(Run { word: wi, s, e: k, lower: text.to_lowercase(), text }));
        }
    }
    let mut used = vec![false; runs.len()];
    let mut out = Vec::new();
    for kv in known {
        let mut r = 0;
        while r < runs.len() {
            let start_ok = match &runs[r] {
                Some(run) => !used[r] && (!kv.cased || anonymize::cased_ok(&run.text)),
                None => false,
            };
            let mut end = None;
            if start_ok {
                let mut acc = String::new();
                for (q, run) in runs.iter().enumerate().skip(r) {
                    let Some(run) = run.as_ref().filter(|_| !used[q]) else { break };
                    acc.push_str(&run.lower);
                    if acc.len() >= kv.compact.len() || !kv.compact.starts_with(acc.as_str()) {
                        if acc == kv.compact {
                            end = Some(q);
                        }
                        break;
                    }
                }
            }
            let Some(end) = end else {
                r += 1;
                continue;
            };
            let mut spans: Vec<(usize, (usize, usize), String)> = Vec::new();
            for run in runs[r..=end].iter().flatten() {
                match spans.last_mut() {
                    Some((w, (_, e), _)) if *w == run.word => *e = run.e,
                    _ => spans.push((run.word, (run.s, run.e), String::new())),
                }
            }
            for (w, (s, e), text) in &mut spans {
                *text = words[*w].text.chars().skip(*s).take(*e - *s).collect();
            }
            used[r..=end].iter_mut().for_each(|u| *u = true);
            out.push(Found { kind: kv.kind.clone(), real: kv.real.clone(), spans, located: true });
            r = end + 1;
        }
    }
    out
}

/// Everything to replace on a page: what the detectors and the terms find, then the `known`
/// values wherever else they are spelled. `skip`: fakes already drawn (a repair pass), never
/// replaced again.
fn find_page(words: &[PageWord], job: &Job<'_>, known: &[Known], skip: &[String]) -> Vec<Found> {
    let mut values = values_of(words, &anonymize::detect_runs(words, job.kinds, job.terms));
    if !skip.is_empty() {
        values.retain(|v| {
            let c: String = v.words.iter().map(|&i| verify::compact(&words[i].text)).collect();
            !verify::like_fake(&c, skip)
        });
    }
    let mut taken = vec![false; words.len()];
    for v in &values {
        for &i in &v.words {
            taken[i] = true;
        }
    }
    let mut found = detected(words, values);
    found.extend(locate(words, known, &taken));
    found
}

/// The (kind, real) values the detectors and terms find in a text read line by line (a text
/// layer as poppler or MuPDF gives it).
pub fn values_in_text(text: &str, job: &Job<'_>) -> Vec<(String, String)> {
    let words = verify::text_words(text);
    let values = values_of(&words, &anonymize::detect_runs(&words, job.kinds, job.terms));
    detected(&words, values)
        .into_iter()
        .filter(|f| f.real.chars().filter(|c| c.is_alphanumeric()).count() >= 2)
        .map(|f| (f.kind, f.real))
        .collect()
}

/// The fake's letters and digits written over a located value's own characters, word by word,
/// keeping each word's punctuation and letter case ("1234 5678" becomes "9081 7263"); when the
/// fake has a different number of letters and digits, the whole fake goes into the first word.
fn spread(fake: &str, spans: &[(usize, (usize, usize), String)]) -> Vec<(usize, (usize, usize), String)> {
    let need: usize = spans.iter().map(|(_, _, t)| t.chars().filter(|c| c.is_alphanumeric()).count()).sum();
    let chars: Vec<char> = fake.chars().filter(|c| c.is_alphanumeric()).collect();
    if chars.len() != need {
        return spans
            .iter()
            .enumerate()
            .map(|(k, (i, r, _))| (*i, *r, if k == 0 { fake.to_string() } else { String::new() }))
            .collect();
    }
    let mut it = chars.into_iter();
    spans
        .iter()
        .map(|(i, r, text)| {
            let new: String = text
                .chars()
                .map(|c| {
                    if !c.is_alphanumeric() {
                        return c;
                    }
                    let f = it.next().unwrap_or(c);
                    if c.is_uppercase() {
                        f.to_uppercase().next().unwrap_or(f)
                    } else if c.is_lowercase() {
                        f.to_lowercase().next().unwrap_or(f)
                    } else {
                        f
                    }
                })
                .collect();
            (*i, *r, new)
        })
        .filter(|(i, r, new)| spans.iter().any(|(j, q, t)| j == i && q == r && t != new))
        .collect()
}

/// One word's share of a replaced value: (word index, char range replaced, replacement text).
type Part = (usize, (usize, usize), String);

/// The real value's text, the fake for it, and each word's slice of the fake.
#[derive(Clone)]
struct Planned {
    kind: String,
    real: String,
    fake: String,
    /// Per word: (word index, char range replaced, replacement text).
    parts: Vec<(usize, (usize, usize), String)>,
}

/// Fakes for the values found on a page.
fn plan(found: Vec<Found>, faker: &Mutex<Faker>) -> Result<Vec<Planned>, String> {
    let mut faker = faker.lock().map_err(|_| "the fake values could not be read".to_string())?;
    let mut out = Vec::new();
    for f in found {
        if f.real.chars().filter(|c| c.is_alphanumeric()).count() < 2 {
            continue;
        }
        let fake = faker.fake(&f.kind, &f.real)?;
        let n = f.spans.len();
        let tokens: Vec<&str> = fake.split(' ').collect();
        let parts: Vec<_> = if f.located {
            spread(&fake, &f.spans)
        } else if tokens.len() == n && f.real.split(' ').count() == n {
            // Words the fake keeps as they are ("Family Trust", "LLC", "Suite") are left alone.
            f.spans
                .iter()
                .zip(&tokens)
                .filter(|((_, _, piece), t)| **t != piece.as_str())
                .map(|((i, r, _), t)| (*i, *r, t.to_string()))
                .collect()
        } else {
            // A different word count: the whole fake goes where the first word was.
            f.spans
                .iter()
                .enumerate()
                .map(|(k, (i, r, _))| (*i, *r, if k == 0 { fake.clone() } else { String::new() }))
                .collect()
        };
        // Drawn with a standard font: dash-like characters (a soft hyphen, an en dash) as "-".
        let parts = parts.into_iter().map(|(i, r, t)| (i, r, anonymize::ascii_dashes(&t))).collect();
        out.push(Planned { kind: f.kind, real: f.real, fake, parts });
    }
    Ok(out)
}

#[cfg(test)]
fn plan_values(words: &[PageWord], hits: &[(usize, String)], faker: &mut Faker) -> Result<Vec<Planned>, String> {
    let shared = Mutex::new(std::mem::replace(faker, Faker::new([0u8; 32])));
    let out = plan(detected(words, group(hits, words)), &shared);
    *faker = shared.into_inner().map_err(|_| "poisoned".to_string())?;
    out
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
    /// Keep a copy that failed the check in the private state folder (see [`keep_for_debug`]).
    pub debug: bool,
    /// The roster's entries for this document: those found in it become terms; the final check
    /// looks for every entry of two or more words.
    pub roster: &'a [Term],
}

impl Job<'_> {
    /// The same job with other terms.
    fn with_terms<'b>(&'b self, terms: &'b [Term]) -> Job<'b> {
        Job { kinds: self.kinds, terms, dpi: self.dpi, debug: self.debug, roster: self.roster }
    }
}

/// Roster entries found in `words` that are not terms yet, as terms (person and household names
/// also word by word, see [`expand`]).
fn roster_terms(words: &[PageWord], job: &Job<'_>) -> Vec<Term> {
    let hits: Vec<(String, String)> = anonymize::roster_hits(words, job.roster)
        .into_iter()
        .filter(|t| !job.terms.iter().any(|have| have.text.eq_ignore_ascii_case(&t.text) && !have.cased))
        .map(|t| (t.text.clone(), t.kind.clone()))
        .collect();
    expand(&hits)
        .into_iter()
        .filter(|t| !job.terms.iter().any(|have| have.text.eq_ignore_ascii_case(&t.text) && have.cased == t.cased))
        .collect()
}

/// What one document's replacement produced.
pub struct DocResult {
    /// Roster entries found in the document.
    pub roster: usize,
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
    /// Roster entries found only by OCR, as terms (besides the job's).
    extra_terms: Vec<Term>,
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
    /// JPEG 2000 images, and JPEGs behind another filter: their metadata cannot be removed.
    #[serde(default)]
    odd_images: usize,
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
/// page has a text layer, is not turned, has no invisible text (an OCR layer over a scan) and no
/// image covering much of it, the document has no optional layers, and no text that does not run
/// left to right holds a value or a term (such text, a form's margin notes say, is otherwise left
/// as it is). When in doubt, scan: a text-layer edit cannot touch what is only in the pixels.
async fn scan_reason(
    src: &Path,
    pages: &[stext::Page],
    job: &Job<'_>,
    known: &[Known],
    scratch: &Path,
) -> Result<Option<&'static str>, String> {
    if pages.is_empty() || pages.iter().any(|p| p.chars() < MIN_TEXT_CHARS) {
        return Ok(Some("a page has no text layer"));
    }
    for page in pages.iter().filter(|p| p.words.iter().any(|w| !w.horizontal())) {
        let refs: Vec<&stext::Word> = page.words.iter().collect();
        let found = find_page(&stext_words(page, &refs), job, known, &[]);
        if found.iter().flat_map(|f| &f.spans).any(|(i, _, _)| !page.words[*i].horizontal()) {
            return Ok(Some("text that does not run left to right holds a value"));
        }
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
    } else if info.odd_images > 0 {
        Some("an image whose metadata cannot be removed")
    } else if verify::inline_jpeg_with_metadata(&verify::decompressed(src, scratch).await?) {
        Some("an inline image with metadata")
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

/// A digital PDF: edit the text layer in place with mutool. Besides what the detectors and terms
/// find in MuPDF's words, every `known` value (among them what they find in the texts the final
/// check reads) is replaced wherever MuPDF's words spell it.
async fn text_pdf(
    src: &Path,
    dest: &Path,
    pages: &[stext::Page],
    job: &Job<'_>,
    known: &[Known],
    faker: &Mutex<Faker>,
    scratch: &Path,
) -> Result<Edited, String> {
    let mut plan_pages = Vec::new();
    let mut all: Vec<Planned> = Vec::new();
    let mut rest = Vec::new();
    for (pi, page) in pages.iter().enumerate() {
        let refs: Vec<&stext::Word> = page.words.iter().collect();
        let pw = stext_words(page, &refs);
        let planned = plan(find_page(&pw, job, known, &[]), faker)?;
        rest.push(remaining(&pw, &planned));
        let mut items = Vec::new();
        for p in &planned {
            for (wi, (s, e), text) in &p.parts {
                let glyphs = &page.words[*wi].glyphs[*s..*e];
                let (Some(first), Some(last)) = (glyphs.first(), glyphs.last()) else { continue };
                if !page.words[*wi].horizontal() {
                    // The route chose text only when turned text holds nothing to replace.
                    return Err("a value in text that does not run left to right".into());
                }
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
    let plan_file = scratch.join("plan.json");
    std::fs::write(&script, SCRIPT).map_err(|e| e.to_string())?;
    std::fs::write(&plan_file, json!({ "pages": plan_pages }).to_string()).map_err(|e| e.to_string())?;
    let out = mutool_run(&script, &[src, dest, &plan_file]).await?;
    if !out.status.success() || !dest.exists() {
        return Err(format!("mutool run failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(Edited {
        pages: pages.len(),
        route: "text",
        planned: all,
        remaining: rest.join("\n"),
        turned: BTreeSet::new(),
        extra_terms: Vec::new(),
    })
}

/// A scan (or an image, or a PDF whose text layer cannot be trusted): OCR word boxes, fakes drawn
/// into white boxes, then flattened to pixels. Text of the PDF's own layer that does not run left
/// to right (which OCR does not read) is found in that layer and replaced along its direction.
/// The `known` values (what the text layer held, an earlier attempt's values, the terms) are
/// replaced wherever OCR's words spell them, with the same fakes.
///
/// `skip`: fakes already in `src` (a repair pass over a copy), never replaced again.
#[allow(clippy::too_many_arguments)]
async fn scanned(
    doc: &DatasetDoc,
    src: &Path,
    dest: &Path,
    layer: &[stext::Page],
    job: &Job<'_>,
    known: &[Known],
    faker: &Mutex<Faker>,
    scratch: &Path,
    skip: &[String],
) -> Result<Edited, String> {
    let (images, page_dpi) = anonymize::page_images(doc, src, scratch, job.dpi).await?;
    let mut read = Vec::new();
    for (file, img) in images {
        read.push((anonymize::page_words(&file).await?, img));
    }
    // Roster entries OCR reads anywhere in the document are terms on every page.
    let all_words: Vec<PageWord> = read.iter().flat_map(|(w, _)| w.iter().cloned()).collect();
    let extra_terms = roster_terms(&all_words, job);
    let doc_terms: Vec<Term> = job.terms.iter().chain(&extra_terms).cloned().collect();
    let doc_job = job.with_terms(&doc_terms);
    let job = &doc_job;
    let known: Vec<Known> = if extra_terms.is_empty() {
        known.to_vec()
    } else {
        let mut k = known.to_vec();
        k.extend(known_values(&[], &extra_terms));
        k.sort_by_key(|k| std::cmp::Reverse(k.compact.chars().count()));
        k
    };
    let known = &known[..];
    let mut pages = Vec::new();
    let mut all = Vec::new();
    let mut rest = Vec::new();
    let mut turned = BTreeSet::new();
    for (pi, (mut words, img)) in read.into_iter().enumerate() {
        // Text of the PDF's own layer that does not run left to right: replaced from the layer
        // below, so OCR's (often partial) reading of it is left out here.
        let page = layer.get(pi);
        let turned_words: Vec<&stext::Word> =
            page.map(|p| p.words.iter().filter(|w| !w.horizontal()).collect()).unwrap_or_default();
        let turned_boxes: Vec<core::BBox> =
            page.map(|p| stext_words(p, &turned_words)).unwrap_or_default().into_iter().map(|w| w.bbox).collect();
        words.retain(|w| !turned_boxes.iter().any(|b| overlap(&w.bbox, b) > 0.3));
        let planned = plan(find_page(&words, job, known, skip), faker)?;
        rest.push(remaining(&words, &planned));
        let mut marks = Vec::new();
        for p in &planned {
            // One size for the whole value, from the shapes of its original letters.
            let ems: Vec<f64> = p.parts.iter().map(|(wi, _, _)| em_of(&words[*wi])).collect();
            let em = median(&ems);
            // Words OCR split where the page shows no space ("88412093" read as "884 12093") are
            // redrawn as one, so the fake keeps the original's grouping.
            for run in unspaced_runs(&p.parts, &words, em, img.size()) {
                let (first, last) = (run[0], run[run.len() - 1]);
                // The whole OCR word box is repainted: put back the punctuation around the value
                // ("Doe," and "Doe's" keep their comma and 's).
                let fw: Vec<char> = words[first.0].text.chars().collect();
                let lw: Vec<char> = words[last.0].text.chars().collect();
                let before: String = fw[..first.1 .0].iter().collect();
                let after: String = lw[last.1 .1..].iter().collect();
                let text: String = run.iter().map(|p| p.2.as_str()).collect();
                let boxes: Vec<&core::BBox> = run.iter().map(|p| &words[p.0].bbox).collect();
                let bbox = core::BBox {
                    x0: boxes.iter().map(|b| b.x0).fold(f64::INFINITY, f64::min),
                    y0: boxes.iter().map(|b| b.y0).fold(f64::INFINITY, f64::min),
                    x1: boxes.iter().map(|b| b.x1).fold(f64::NEG_INFINITY, f64::max),
                    y1: boxes.iter().map(|b| b.y1).fold(f64::NEG_INFINITY, f64::max),
                };
                let descends = run.iter().any(|p| words[p.0].text.chars().any(|c| "gjpqy,;".contains(c)));
                let baseline = bbox.y1 - if descends { 0.21 * em } else { 0.0 };
                marks.push(Mark {
                    bbox,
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
                let planned = plan(find_page(&pw, job, known, &[]), faker)?;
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
    Ok(Edited { pages: pages.len(), route: "scan", planned: all, remaining: rest.join("\n"), turned, extra_terms })
}

/// A value's parts grouped into runs of words that stand on one line with no space between them
/// on the page (less than a third of an em, `em` a share of the page height, the page `size` in
/// pixels): OCR split them ("884" "12093"), so they are redrawn as one word.
fn unspaced_runs<'a>(parts: &'a [Part], words: &[PageWord], em: f64, size: (u32, u32)) -> Vec<Vec<&'a Part>> {
    let mut runs: Vec<Vec<&Part>> = Vec::new();
    for part in parts {
        let joins = runs.last().and_then(|r| r.last()).is_some_and(|last| {
            let (a, b) = (&words[last.0], &words[part.0]);
            let gap = (b.bbox.x0 - a.bbox.x1) * size.0 as f64;
            part.0 == last.0 + 1 && a.line == b.line && gap < 0.3 * em * size.1 as f64
        });
        match runs.last_mut() {
            Some(r) if joins => r.push(part),
            _ => runs.push(vec![part]),
        }
    }
    runs
}

/// The same document read as a PDF: a copy made of it is one, whatever the original was.
fn as_pdf(doc: &DatasetDoc) -> DatasetDoc {
    DatasetDoc { kind: "pdf".into(), ..doc.clone() }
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

/// Why a document has no copy: a message without any real value, and for a copy that failed the
/// final check, what failed (channel, kind, shape).
#[derive(Debug, Clone)]
pub struct DocError {
    pub message: String,
    pub failures: Vec<verify::Failure>,
}

impl From<String> for DocError {
    fn from(message: String) -> Self {
        Self { message, failures: Vec::new() }
    }
}

/// Replace the personal data in one document, check the copy, and write `dest` and
/// `dest.answers.json`. On any error, including a failed check, neither file is left behind.
pub async fn replace_doc(
    root: &Path,
    dest: &Path,
    doc: &DatasetDoc,
    job: &Job<'_>,
    faker: &Mutex<Faker>,
) -> Result<DocResult, DocError> {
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

/// The (kind, real) values the detectors and terms find in the two texts the final check reads
/// from a PDF's own text layer: poppler's (over an area far larger than the page) and MuPDF's.
fn layer_values(poppler: &str, layer: &[stext::Page], job: &Job<'_>) -> Vec<(String, String)> {
    let mut out = values_in_text(poppler, job);
    out.extend(values_in_text(&verify::stext_text(layer), job));
    let mut seen = BTreeSet::new();
    out.retain(|v| seen.insert(v.clone()));
    out
}

fn reals(planned: &[Planned]) -> Vec<(String, String)> {
    planned.iter().map(|p| (p.kind.clone(), p.real.clone())).collect()
}

async fn replace_checked(
    root: &Path,
    dest: &Path,
    doc: &DatasetDoc,
    job: &Job<'_>,
    faker: &Mutex<Faker>,
    scratch: &Path,
) -> Result<DocResult, DocError> {
    let src = root.join(&doc.id);
    // The copy is written and checked in the private scratch folder and moved to `dest` only once
    // it passed, so an interrupted run never leaves an unchecked copy in the output.
    let ext = dest.extension().and_then(|e| e.to_str()).unwrap_or("pdf");
    let work = scratch.join(format!("checked-copy.{ext}"));
    let pdf = doc.kind == "pdf";
    let layer = if pdf { stext::read(&src, scratch).await? } else { Vec::new() };
    let poppler = if pdf { verify::text_layer(&src).await? } else { String::new() };
    // Roster entries in the original's own text layer become terms of this document.
    let mut words = verify::text_words(&poppler);
    words.extend(verify::text_words(&verify::stext_text(&layer)));
    let doc_terms: Vec<Term> = job.terms.iter().cloned().chain(roster_terms(&words, job)).collect();
    let doc_job = job.with_terms(&doc_terms);
    let job = &doc_job;
    // What the original's own text layer holds, as each of the check's readings of it finds it.
    let from_layer = layer_values(&poppler, &layer, job);
    let known = known_values(&from_layer, job.terms);
    let text_route = doc.kind == "pdf" && scan_reason(&src, &layer, job, &known, scratch).await?.is_none();
    let mut edited = if text_route {
        text_pdf(&src, &work, &layer, job, &known, faker, scratch).await?
    } else {
        scanned(doc, &src, &work, &layer, job, &known, faker, scratch, &[]).await?
    };
    // The final check: whatever the edit missed, a copy that still shows a real value is not kept.
    let mut earlier = Vec::new();
    let mut failed = check(&edited, &earlier, &from_layer, &work, job, scratch).await?;
    if !failed.is_empty() && edited.route == "text" {
        // Still readable after a text-layer edit (in an image, say, or in text MuPDF does not
        // extract): redo it through OCR, which replaces what the pages show, and check again,
        // still for every value the text layer held, even one OCR now misreads. OCR's words
        // are searched for those values too, however it splits them.
        earlier = std::mem::take(&mut edited.planned);
        let mut values = from_layer.clone();
        values.extend(reals(&earlier));
        let known = known_values(&values, job.terms);
        let _ = std::fs::remove_file(&work);
        edited = scanned(doc, &src, &work, &layer, job, &known, faker, scratch, &[]).await?;
        failed = check(&edited, &earlier, &from_layer, &work, job, scratch).await?;
    }
    if !failed.is_empty() && edited.route == "scan" {
        // OCR reads a page a little differently once fakes are drawn on it (a number that ran
        // into its neighbour now stands alone): one repair pass over the copy itself replaces
        // what is readable there now, leaving the fakes already drawn, and the copy is checked
        // again.
        let first = scratch.join(format!("first-pass.{ext}"));
        std::fs::rename(&work, &first).map_err(|e| e.to_string())?;
        let skip: Vec<String> = edited.planned.iter().map(|p| verify::compact(&p.fake)).collect();
        let mut values = from_layer.clone();
        values.extend(reals(&earlier));
        values.extend(reals(&edited.planned));
        let known = known_values(&values, job.terms);
        // The first pass is a PDF of page images, whatever the original was (an image too).
        let again_doc = as_pdf(doc);
        let mut again = scanned(&again_doc, &first, &work, &[], job, &known, faker, scratch, &skip).await?;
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
        for t in std::mem::take(&mut edited.extra_terms) {
            if !again.extra_terms.contains(&t) {
                again.extra_terms.push(t);
            }
        }
        edited = again;
        failed = check(&edited, &earlier, &from_layer, &work, job, scratch).await?;
    }
    if !failed.is_empty() {
        if job.debug {
            keep_for_debug(&work, dest, edited.route, &failed);
        }
        let what: Vec<String> = failed.iter().map(verify::Failure::describe).collect();
        return Err(DocError {
            message: format!(
                "{VERIFY_FAILED}: a replaced value is still readable in the copy ({}); the copy was removed",
                what.join("; ")
            ),
            failures: failed,
        });
    }
    let _ = std::fs::remove_file(dest);
    if std::fs::rename(&work, dest).is_err() {
        std::fs::copy(&work, dest).map_err(|e| e.to_string())?;
    }
    let terms: Vec<Term> = job.terms.iter().chain(&edited.extra_terms).cloned().collect();
    let answers = write_answers(dest, &edited.planned, &edited.remaining, &terms)?;
    let (counts, mapping) = tally(&edited.planned);
    let roster = terms.iter().filter(|t| !t.cased && job.roster.iter().any(|r| r.text == t.text)).count();
    Ok(DocResult { roster, pages: edited.pages, counts, route: edited.route, mapping, answers })
}

/// With `--debug`, a copy that failed the check is kept in the output's private state folder
/// (`.puffinparse-anonymize/debug/`, 0700) next to what failed in it, values included, for its
/// owner to look at. That folder, like the rest of the state folder, must never be shared.
fn keep_for_debug(work: &Path, dest: &Path, route: &str, failed: &[verify::Failure]) {
    let (Some(out), Some(name)) = (dest.parent(), dest.file_name()) else { return };
    let Ok(dir) = state_dir(out).map(|d| d.join("debug")) else { return };
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let copy = dir.join(name);
    if let Ok(bytes) = std::fs::read(work) {
        let _ = write_private_bytes(&copy, &bytes);
    }
    let details: Vec<serde_json::Value> = failed
        .iter()
        .map(|f| json!({ "channel": f.channel, "kind": f.kind, "shape": f.shape, "text": f.text }))
        .collect();
    let _ = write_private(
        &PathBuf::from(format!("{}.failure.json", copy.display())),
        &json!({ "route": route, "failures": details }),
    );
}

/// What in this copy is still readable of a real value of this copy (or of an `earlier`
/// attempt, or held by the original's text layer), a term, or any personal data the detectors
/// still find.
async fn check(
    edited: &Edited,
    earlier: &[Planned],
    from_layer: &[(String, String)],
    copy: &Path,
    job: &Job<'_>,
    scratch: &Path,
) -> Result<Vec<verify::Failure>, String> {
    let mut values = reals(&edited.planned);
    values.extend(reals(earlier));
    values.extend(from_layer.iter().cloned());
    let terms: Vec<Term> = job.terms.iter().chain(&edited.extra_terms).cloned().collect();
    let mut probes = verify::probes(&values, &terms);
    // Every roster entry of two or more words, found in this document or not.
    probes.extend(verify::whole_probes(job.roster));
    let fakes: Vec<String> = edited.planned.iter().map(|p| p.fake.clone()).collect();
    let kept: Vec<String> = edited.remaining.split_whitespace().map(str::to_string).collect();
    // Images keep their own resolution only in a text-route copy (a scan copy is its page renders).
    let images = edited.route == "text";
    verify::check(copy, &probes, job.kinds, &fakes, &kept, job.dpi, &edited.turned, job.roster, images, scratch).await
}

// ---- the key and the mapping ---------------------------------------------------------------------

/// Write a file only its owner can read (0600 on unix), replacing any earlier one.
pub fn write_private(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let body = serde_json::to_string_pretty(value).map_err(|e| e.to_string())? + "\n";
    write_private_text(path, &body)
}

fn write_private_text(path: &Path, body: &str) -> Result<(), String> {
    write_private_bytes(path, body.as_bytes())
}

fn write_private_bytes(path: &Path, body: &[u8]) -> Result<(), String> {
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
    f.write_all(body).map_err(|e| format!("cannot write {}: {e}", path.display()))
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

    fn job<'a>(kinds: &'a [String], terms: &'a [Term]) -> Job<'a> {
        Job { kinds, terms, dpi: 150, debug: false, roster: &[] }
    }

    /// A value read whole in one text (a text layer) is found again in another reading's words
    /// however they split or join it, and gets the same fake, spread over the words.
    #[test]
    fn known_values_are_found_however_words_split_them() {
        let kinds: Vec<String> = ["phone", "account"].iter().map(|k| k.to_string()).collect();
        let terms = expand(&[("Jane Doe".into(), "person".into())]);
        let job = job(&kinds, &terms);
        // What poppler reads: one ten-digit number and a name.
        let from_layer = values_in_text("Reference phone 4155552671\nHolder JaneDoe", &job);
        assert_eq!(from_layer, [("phone".to_string(), "4155552671".to_string())]);
        let known = known_values(&from_layer, &terms);
        // What MuPDF or OCR reads: the number in two words, the name in one, "Doe" alone.
        let page = words("Reference no. 41555 52671\nHolder JaneDoe and Mr. Doe,\nthe doe-eyed deer");
        let found = find_page(&page, &job, &known, &[]);
        let got: Vec<(&str, &str, Vec<usize>)> =
            found.iter().map(|f| (f.kind.as_str(), f.real.as_str(), f.spans.iter().map(|s| s.0).collect())).collect();
        assert_eq!(
            got,
            [("person", "Doe", vec![8]), ("phone", "4155552671", vec![2, 3]), ("person", "Jane Doe", vec![5]),],
            "the lowercase doe of doe-eyed is left"
        );
        let mut faker = Faker::new([5u8; 32]);
        faker.register_terms(&[("Jane Doe".into(), "person".into())]);
        let whole = faker.fake("phone", "4155552671").unwrap();
        let faker = Mutex::new(faker);
        let planned = plan(found, &faker).unwrap();
        let phone = planned.iter().find(|p| p.kind == "phone").unwrap();
        assert_eq!(phone.fake, whole, "the same fake as where it was read whole");
        let drawn: String = phone.parts.iter().map(|(_, _, t)| t.as_str()).collect();
        assert!(verify::compact(&whole).ends_with(&verify::compact(&drawn)), "{drawn} spells {whole}");
        let name = planned.iter().find(|p| p.real == "Jane Doe").unwrap();
        assert_eq!(name.parts.len(), 1);
        assert_eq!(verify::compact(&name.parts[0].2), verify::compact(&name.fake), "JaneDoe -> one word");
        // A value never runs into a word the detectors already took.
        let page = words("Call 415 555 2671 4155552671");
        let found = find_page(&page, &job, &known, &[]);
        assert_eq!(found.len(), 2, "{:?}", found.iter().map(|f| &f.real).collect::<Vec<_>>());
    }

    /// A copy that failed is described by channel, kind and shape only; with debug, it is kept
    /// in the private state folder with its values, for its owner.
    #[test]
    fn failures_are_reported_without_values_and_kept_privately_for_debug() {
        let out = crate::eval::dataset::tempdir("debug");
        let work = out.with_extension("work.pdf");
        std::fs::write(&work, b"%PDF-1.4 copy").unwrap();
        let failed = vec![verify::Failure {
            channel: "text layer",
            kind: "phone".into(),
            shape: verify::shape("(212) 867-5309"),
            text: "(212) 867-5309".into(),
        }];
        assert_eq!(failed[0].describe(), "text layer: phone, 10 digits, 2 words");
        let report = serde_json::to_string(&failed).unwrap();
        assert!(!report.contains("867") && report.contains("10 digits"), "{report}");
        keep_for_debug(&work, &out.join("doc-0007.pdf"), "scan", &failed);
        let dir = out.join(STATE_DIR).join("debug");
        assert_eq!(std::fs::read(dir.join("doc-0007.pdf")).unwrap(), b"%PDF-1.4 copy");
        let details = std::fs::read_to_string(dir.join("doc-0007.pdf.failure.json")).unwrap();
        assert!(details.contains("(212) 867-5309") && details.contains("\"route\": \"scan\""), "{details}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&dir), 0o700);
            assert_eq!(mode(&dir.join("doc-0007.pdf")), 0o600);
            assert_eq!(mode(&dir.join("doc-0007.pdf.failure.json")), 0o600);
        }
    }

    /// Words OCR split where the page has no space are redrawn as one; a real space stays.
    #[test]
    fn a_value_split_by_ocr_is_redrawn_in_one_piece() {
        let at = |text: &str, x0: f64, x1: f64| PageWord {
            text: text.into(),
            bbox: core::BBox { x0, y0: 0.1, x1, y1: 0.12 },
            line: 0,
        };
        // A page of 1000 x 1000 pixels, an em of 20 pixels.
        let words = [at("Acct#884", 0.1, 0.18), at("12093", 0.181, 0.23), at("5678", 0.26, 0.3)];
        let parts: Vec<Part> = vec![(0, (5, 8), "913".into()), (1, (0, 5), "72030".into()), (2, (0, 4), "1111".into())];
        let runs = unspaced_runs(&parts, &words, 0.02, (1000, 1000));
        let shape: Vec<usize> = runs.iter().map(Vec::len).collect();
        assert_eq!(shape, [2, 1], "joined where there is no space, apart where there is one");
    }

    /// The repair pass reads the first pass's copy, a PDF, at full resolution even when the
    /// original document was an image.
    #[tokio::test]
    async fn the_repair_pass_reads_an_image_documents_copy_as_a_pdf() {
        let have = |cmd: &str| std::process::Command::new(cmd).arg("-v").output().is_ok();
        if !have("pdftoppm") || !have(&stext::mutool_cmd()) {
            return;
        }
        let dir = crate::eval::dataset::tempdir("repair");
        let png = dir.join("scan.png");
        let js = dir.join("png.js");
        std::fs::write(
            &js,
            format!(
                "var d = new PDFDocument(); d.insertPage(-1, d.addPage([0, 0, 400, 200], 0, d.addObject({{}}), \"0.5 g 10 10 100 50 re f\")); \
                 d.loadPage(0).toPixmap(Matrix.scale(3, 3), ColorSpace.DeviceRGB, false).saveAsPNG({});",
                serde_json::to_string(&png.to_string_lossy()).unwrap()
            ),
        )
        .unwrap();
        let r = std::process::Command::new(stext::mutool_cmd()).arg("run").arg(&js).output().unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let doc = DatasetDoc {
            id: "scan.png".into(),
            kind: "png".into(),
            bytes: 0,
            pages: Some(1),
            truth: None,
            answers: None,
        };
        let scratch = dir.join("s");
        std::fs::create_dir_all(&scratch).unwrap();
        let (pages, dpi) = anonymize::page_images(&doc, &png, &scratch, 150).await.unwrap();
        let width = pages[0].1.size().0;
        let copy = dir.join("first-pass.pdf");
        let marked: Vec<_> = pages.into_iter().map(|(_, img)| (img, Vec::new())).collect();
        anonymize::flatten(&marked, dpi, &copy, &scratch).await.unwrap();
        let again = dir.join("s2");
        std::fs::create_dir_all(&again).unwrap();
        let (pages, _) = anonymize::page_images(&as_pdf(&doc), &copy, &again, 150).await.unwrap();
        assert_eq!(pages[0].1.size().0, width, "the same resolution as the first pass");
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
