//! `eval anonymize`: redacted copies of a dataset, made on this machine before any provider sees it.
//!
//! For each document: PDF pages are rendered to JPEG with poppler's `pdftoppm` (JPEG and simple
//! PNG images are used as they are), every page is read with the local Tesseract engine for word
//! boxes, words matching the chosen kinds of personal data or the user's own terms are covered
//! with black boxes, and the boxed pages are rendered again with `pdftoppm`, so the boxes are
//! burned into the pixels, before the final image-only PDF is written. The copy has no text layer
//! and no original image under the boxes (nor the source JPEG's metadata), so nothing hidden under
//! a box survives; providers then read it by OCR, like a scan.
//!
//! Nothing leaves the machine, and the report counts redactions by kind without ever repeating the
//! redacted text. Detection is pattern-based: an agent should look at a few redacted pages (and pass
//! names, companies and addresses as `terms`) before calling the copy anonymous.

use super::dataset::{self, DatasetDoc};
use super::{fake, replace, verify};
use futures::{FutureExt, StreamExt};
use puffinparse_core::{self as core, DocumentRequest};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Detected by default. `date` and `id` (long letter-and-digit codes) are opt-in: on invoices
/// and forms they are usually the content being tested, not personal data.
pub const DEFAULT_KINDS: &[&str] = &["email", "phone", "card", "iban", "ssn", "account"];
pub const ALL_KINDS: &[&str] = &["email", "phone", "card", "iban", "ssn", "account", "date", "id"];
/// Kinds a term can be given: names are replaced word by word with fake names, the rest keep
/// their shape.
pub const TERM_KINDS: &[&str] = &["person", "household", "firm", "address", "term"];

/// What `eval anonymize` does to the personal data it finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Black boxes burned into image-only copies (every page becomes a scan).
    Redact,
    /// Consistent fake values in place of the real ones; digital PDFs keep their text layer, and
    /// each copy gets an answer key of the values inserted.
    #[default]
    Replace,
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Untyped terms (kind `term`) for every document.
    pub terms: Vec<String>,
    /// Empty: [`DEFAULT_KINDS`].
    pub kinds: Vec<String>,
    pub dpi: u32,
    pub mode: Mode,
    /// A terms file: typed terms for every document and per document.
    pub terms_file: Option<PathBuf>,
    /// Re-use an earlier replace run's output folder and key: the same real values get the same
    /// fakes, and the folder is rewritten.
    pub update: bool,
    /// Keep each copy that failed the final check, with what failed, in the output's private
    /// state folder (`.puffinparse-anonymize/debug/`), for its owner to inspect.
    pub debug: bool,
    /// Documents worked on at once; 0: half the machine's cores.
    pub concurrency: usize,
    /// A roster: a terms file of many names, of which each document gets those that occur in it
    /// (and the final check looks for every multi-word entry in every copy).
    pub roster: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct DocReport {
    /// The document's neutral id (`doc-0001`): reports never name the original file.
    pub id: String,
    /// File name of the copy in the output folder (`doc-0001.pdf`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    pub pages: usize,
    pub redactions: BTreeMap<String, usize>,
    /// Replace mode: `text` (text layer edited in place) or `scan` (OCR, then flattened).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    /// Replace mode: fakes listed in the copy's answer key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answers: Option<usize>,
    /// Replace mode: the copy passed the final check: none of the values and terms it was given
    /// (nor any personal data the detectors find) is readable in its text layer, off-page text,
    /// OCR of its rendered pages, or its metadata and strings. Not a proof that it is anonymous:
    /// what nobody listed and no detector finds is not looked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified: Option<bool>,
    /// Why there is no copy. Never contains a real value or the original file name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
    /// Replace mode with update: the document, its terms and the settings are unchanged, so the
    /// earlier run's verified copy was kept as it was.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unchanged: bool,
    /// Replace mode: roster entries found in the document, replaced like its terms.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub roster: Option<usize>,
    /// A copy that failed the final check: where each readable value was found, its kind and its
    /// shape (counts of digits and words), never the value.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failures: Vec<verify::Failure>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub mode: Mode,
    pub output: String,
    pub kinds: Vec<String>,
    pub terms: usize,
    pub documents: usize,
    pub redacted_documents: usize,
    pub redactions: BTreeMap<String, usize>,
    pub docs: Vec<DocReport>,
    pub notes: Vec<String>,
}

// ---- detection -----------------------------------------------------------------------------------

/// A word on a page with its normalised box (top-left origin, 0–1).
#[derive(Debug, Clone)]
pub struct PageWord {
    pub text: String,
    pub bbox: core::BBox,
    /// Line number on the page: values never run across a line break.
    pub line: usize,
}

/// A term to find: the user's text and kind. `cased` terms are single name words taken from a
/// longer name ("Wu" of "Jane Wu"); they match only a word written Capitalised or ALL CAPS (or,
/// in a script without letter case, as given), so "Price" of "Jane Price" leaves "total price"
/// alone. Whole terms match in any case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Term {
    pub text: String,
    pub kind: String,
    pub cased: bool,
}

impl Term {
    pub fn new(text: &str, kind: &str) -> Self {
        Self { text: text.to_string(), kind: kind.to_string(), cased: false }
    }
}

/// Whether a document word may be a cased term: its first letter is not lowercase.
pub fn cased_ok(word: &str) -> bool {
    word.chars().find(|c| c.is_alphabetic()).is_some_and(|c| !c.is_lowercase())
}

fn digits(s: &str) -> usize {
    s.chars().filter(char::is_ascii_digit).count()
}

fn phoneish(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || "+()-./".contains(c)) && digits(s) > 0
}

/// An amount, never part of a phone number: a thousands comma ("15,234") or a two-digit
/// decimal part ("789.00", "1,234.56").
fn is_amount(w: &str) -> bool {
    let b = w.as_bytes();
    let d = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    let thousands = (1..b.len()).any(|i| b[i] == b',' && d(i - 1) && d(i + 1) && d(i + 2) && d(i + 3) && !d(i + 4));
    let cents = b.len() >= 4 && b[b.len() - 3] == b'.' && d(b.len() - 4) && d(b.len() - 2) && d(b.len() - 1);
    thousands || cents
}

/// A word as it may stand in a phone number: punctuation around it removed (brackets and a
/// leading `+` kept), digits and phone punctuation only, never an amount.
fn phone_word(w: &str) -> Option<&str> {
    let t = w
        .trim_start_matches(|c: char| !c.is_alphanumeric() && c != '+' && c != '(')
        .trim_end_matches(|c: char| !c.is_alphanumeric() && c != ')');
    // A date ("2026-10-12", "10/12/2026", "12.10.2026") is the `date` kind, never part of a phone
    // number with a neighbouring number.
    (phoneish(t) && !is_amount(t) && !is_date(t)).then_some(t)
}

/// A North American number as phone numbers are written: three digits (or `(ddd)`), three, four,
/// each group followed by at most one separator (`-`, `.` or a space; a space after the bracket),
/// mixed or none: `(415) 555-2671`, `(415)5552671`, `415-555-2671`, `415 555-2671`, `415 5552671`,
/// `4155552671`; any of them after a country code `1` (`1-800-555-0199`, `1 (800) 555-0199`). Also
/// a seven-digit local number written with a dash or dot (`555-2671`), never with a space, which
/// two table cells would also make. Missing a real phone number is a leak, so every common
/// grouping counts; amounts never reach here ([`phone_word`]).
fn nanp(s: &str) -> bool {
    let b = s.as_bytes();
    let digits_at = |i: usize, n: usize| i + n <= b.len() && b[i..i + n].iter().all(u8::is_ascii_digit);
    let sep = |i: usize| matches!(b.get(i), Some(b'-' | b'.' | b' ' | b'/'));
    // Seven-digit local number.
    if b.len() == 8 && digits_at(0, 3) && matches!(b[3], b'-' | b'.') && digits_at(4, 4) {
        return true;
    }
    let mut i = 0;
    // Country code 1, then a separator (or straight into a bracket).
    if b.len() > 10 && b[0] == b'1' && (sep(1) || b.get(1) == Some(&b'(')) {
        i = if sep(1) { 2 } else { 1 };
    }
    // Area code.
    if b.get(i) == Some(&b'(') {
        if !digits_at(i + 1, 3) || b.get(i + 4) != Some(&b')') {
            return false;
        }
        i += 5;
        if sep(i) {
            i += 1;
        }
    } else {
        if !digits_at(i, 3) {
            return false;
        }
        i += 3;
        if sep(i) {
            i += 1;
        }
    }
    // Exchange, line number.
    if !digits_at(i, 3) {
        return false;
    }
    i += 3;
    if sep(i) {
        i += 1;
    }
    digits_at(i, 4) && i + 4 == b.len()
}

/// A phone number: a North American one ([`nanp`]), or an international one written with `+`
/// and 8 to 15 digits (`+44 20 7946 0958`, `+1 (415) 555-0134`).
fn is_phone(s: &str) -> bool {
    match s.strip_prefix('+') {
        Some(rest) => {
            (8..=15).contains(&digits(rest))
                && rest.starts_with(|c: char| c.is_ascii_digit() || c == '(')
                && rest.chars().all(|c| c.is_ascii_digit() || " -.()/".contains(c))
        }
        None => nanp(s) || national(s) || indian_mobile(s),
    }
}

/// Groups of digits in a phone-like text (runs of digits between separators).
fn digit_groups(s: &str) -> usize {
    s.split(|c: char| !c.is_ascii_digit()).filter(|g| !g.is_empty()).count()
}

/// A national number written without `+`: a trunk prefix 0 or an international prefix 00
/// ("020 7946 0958", "07700 900123", "01 23 45 67 89", "0044 20 7946 0959"), 9 to 14 digits in at
/// most five groups.
fn national(s: &str) -> bool {
    s.trim_start_matches('(').starts_with('0')
        && (9..=14).contains(&digits(s))
        && digit_groups(s) <= 5
        && s.chars().all(|c| c.is_ascii_digit() || " -.()/".contains(c))
}

/// A ten-digit mobile number written in two groups of five, as Indian numbers are ("98765 43210").
fn indian_mobile(s: &str) -> bool {
    let g: Vec<&str> = s.split([' ', '-']).collect();
    g.len() == 2
        && g.iter().all(|x| x.len() == 5 && x.chars().all(|c| c.is_ascii_digit()))
        && g[0].starts_with(['6', '7', '8', '9'])
}

/// Words that introduce a phone number on their line; after one, any 7 to 15 digits in at most
/// five groups are a phone number ("Tel 98765 43210").
const PHONE_CUES: &[&str] =
    &["tel", "tel.", "telephone", "phone", "ph", "ph.", "mobile", "mob", "mob.", "cell", "fax", "contact", "call"];

/// Words (as runs of letters) that introduce a social security or taxpayer number on their line.
fn ssn_cue(text: &str) -> bool {
    let t: String =
        text.to_lowercase().chars().map(|c| if c.is_alphanumeric() || c == '#' { c } else { ' ' }).collect();
    let w: Vec<&str> = t.split_whitespace().collect();
    w.iter().any(|x| matches!(*x, "ssn" | "ssn#" | "ss#" | "ss" | "tin" | "itin" | "ssns" | "ein" | "fein" | "tin#"))
        || t.contains("social security")
        || t.contains("soc sec")
        || t.contains("taxpayer")
        || t.contains("employer id")
        || t.contains("identification number")
        || t.contains("federal id")
}

/// Dash-like characters (en and em dash, hyphens, minus, soft hyphen) as the ASCII hyphen.
pub fn ascii_dashes(s: &str) -> String {
    s.chars()
        .map(|c| {
            if matches!(c, '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{ad}' | '\u{fe63}' | '\u{ff0d}') {
                '-'
            } else {
                c
            }
        })
        .collect()
}

/// The number of characters of a label glued to the front of a value: letters and dots up to a
/// `:` or `#` ("SSN:", "Tel:", "Acct#", "SS#:"), or a bare leading `#`. The label stays as it is;
/// the value after it is detected and replaced.
pub fn label_len(w: &str) -> usize {
    let chars: Vec<char> = w.chars().collect();
    let mut k = 0;
    while k < chars.len() && (chars[k].is_alphabetic() || matches!(chars[k], '.' | '/')) {
        k += 1;
    }
    let letters = chars[..k].iter().any(|c| c.is_alphabetic());
    let mut e = k;
    while e < chars.len() && matches!(chars[e], ':' | '#') {
        e += 1;
    }
    let digit_next = chars.get(e).is_some_and(|c| c.is_ascii_digit());
    if (letters && e > k && e < chars.len()) || (k == 0 && e > 0 && e < chars.len()) {
        e
    } else if letters && e == k && k > 1 && chars[k - 1] == '.' && digit_next {
        // Glued with a dot: "Tel.4155552673", "Acct.No.12345678".
        k
    } else {
        0
    }
}

/// A word as the number detectors read it: without a glued label, dashes made ASCII.
fn numeric_view(w: &str) -> String {
    ascii_dashes(&w.chars().skip(label_len(w)).collect::<String>())
}

/// A word that only separates the groups of a phone number ("415 - 555 - 2673").
fn separator_word(w: &str) -> bool {
    !w.is_empty() && w.chars().all(|c| matches!(c, '-' | '/' | '.'))
}

/// How card numbers are grouped: all in one, in fours (the last group shorter), or 4-6-5 / 4-6-4
/// (American Express, Diners). Two account numbers or dates side by side are not a card.
fn card_groups(groups: &[usize]) -> bool {
    match groups {
        [_] => true,
        [4, 6, 5] | [4, 6, 4] => true,
        [init @ .., last] => init.iter().all(|g| *g == 4) && (1..=4).contains(last),
        [] => false,
    }
}

/// Phone numbers join at most this many groups of digits ("01 23 45 67 89"), besides words that
/// only separate them.
const PHONE_WORDS: usize = 5;

fn luhn(number: &str) -> bool {
    let ds: Vec<u32> = number.chars().filter_map(|c| c.to_digit(10)).collect();
    if ds.len() < 13 {
        return false;
    }
    let sum: u32 = ds
        .iter()
        .rev()
        .enumerate()
        .map(|(i, d)| {
            if i % 2 == 1 {
                if d * 2 > 9 {
                    d * 2 - 9
                } else {
                    d * 2
                }
            } else {
                *d
            }
        })
        .sum();
    sum % 10 == 0
}

fn trim_punct(s: &str) -> &str {
    s.trim_matches(|c: char| !c.is_alphanumeric() && c != '+' && c != '@')
}

fn is_email(w: &str) -> bool {
    let w = trim_punct(w);
    match w.split_once('@') {
        Some((user, domain)) => !user.is_empty() && domain.contains('.') && !domain.ends_with('.'),
        None => false,
    }
}

/// An SSN (`ddd-dd-dddd`), or an employer identification number (`dd-ddddddd`), the other US
/// taxpayer number: both are found under the `ssn` kind.
fn is_ssn(w: &str) -> bool {
    let w = trim_punct(w);
    let parts: Vec<&str> = w.split('-').collect();
    let shaped = |lens: &[usize]| {
        parts.len() == lens.len()
            && lens.iter().zip(&parts).all(|(n, p)| p.len() == *n && p.chars().all(|c| c.is_ascii_digit()))
    };
    shaped(&[3, 2, 4]) || shaped(&[2, 7])
}

/// Phrases that introduce a policy, member, customer, claim or other id; the token after one (6
/// to 20 letters, digits and dashes, at least 3 digits) is replaced under the `account` kind.
const ID_CUES: &[&str] = &[
    "policy",
    "policy no",
    "policy number",
    "policy #",
    "policy id",
    "member id",
    "member no",
    "member number",
    "customer id",
    "customer no",
    "customer number",
    "contract no",
    "contract number",
    "contract #",
    "certificate no",
    "certificate number",
    "certificate #",
    "claim no",
    "claim number",
    "claim #",
    "group no",
    "group number",
    "group #",
    "plan id",
    "plan no",
    "account id",
    "client id",
    "client no",
    "client number",
    "participant id",
    "participant no",
    "subscriber id",
    "loan no",
    "loan number",
    "loan #",
    "reference no",
    "id no",
];

/// Whether `text` (the words before a value on its line, or its glued label) ends with one of
/// the [`ID_CUES`].
fn id_cue(text: &str) -> bool {
    let t: String =
        text.to_lowercase().chars().map(|c| if matches!(c, ':' | '.' | ',' | ';') { ' ' } else { c }).collect();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ").replace(" #", "#").replace('#', " #");
    let t = t.trim();
    ID_CUES.iter().any(|c| t == *c || t.ends_with(&format!(" {c}")))
}

fn is_iban(s: &str) -> bool {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    let b = s.as_bytes();
    (15..=34).contains(&b.len())
        && b[0].is_ascii_uppercase()
        && b[1].is_ascii_uppercase()
        && b[2].is_ascii_digit()
        && b[3].is_ascii_digit()
        && b.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

fn is_date(w: &str) -> bool {
    let w = trim_punct(w);
    let parts: Vec<&str> = w.split(['/', '-', '.']).collect();
    if parts.len() != 3 || !parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit())) {
        return false;
    }
    let l: Vec<usize> = parts.iter().map(|p| p.len()).collect();
    let short = |n: usize| n == 1 || n == 2;
    // 2026-10-12, 12/10/2026, 12.10.26 (not 123-45-6789).
    (l[0] == 4 && short(l[1]) && short(l[2])) || (short(l[0]) && short(l[1]) && (l[2] == 4 || l[2] == 2))
}

fn is_id(w: &str) -> bool {
    let w = trim_punct(w);
    w.len() >= 8
        && digits(w) >= 4
        && w.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !w.chars().all(|c| c.is_ascii_digit() || c == '-')
}

fn norm_word(w: &str) -> String {
    w.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Whether a word ends in a possessive `'s` (or `’s`), before any trailing punctuation.
pub fn is_possessive(w: &str) -> bool {
    let t: Vec<char> = w.trim_end_matches(|c: char| !c.is_alphanumeric()).chars().collect();
    t.len() > 2 && matches!(t[t.len() - 1], 's' | 'S') && matches!(t[t.len() - 2], '\'' | '\u{2019}')
}

/// A word as compared with terms: normalised, without a possessive `'s` ("Doe's" matches "Doe").
fn term_word(w: &str) -> String {
    let mut n = norm_word(w);
    if is_possessive(w) {
        n.pop();
    }
    n
}

/// Hyphens that break a word at the end of a line (ASCII, Unicode hyphen, non-breaking, soft).
const HYPHENS: [char; 4] = ['-', '\u{2010}', '\u{2011}', '\u{ad}'];
/// What joins the parts of a compound word ("Smith-Doe", "Smith–Doe", "Doe/Smith").
const COMPOUND: [char; 7] = ['-', '\u{2010}', '\u{2011}', '\u{ad}', '\u{2013}', '\u{2014}', '/'];

/// Whether `w` ends a line with a word hyphenated onto the next line's first word `next`
/// ("Whit-" / "field"), as a text extractor or OCR reads "Whitfield".
pub fn wraps(w: &PageWord, next: &PageWord) -> bool {
    let t = w.text.trim_end_matches(HYPHENS);
    next.line != w.line
        && t.len() < w.text.len()
        && w.text.len() - t.len() <= 3
        && t.ends_with(char::is_alphabetic)
        && next.text.starts_with(char::is_lowercase)
}

/// The word a hyphenated line break splits: "Whit-" and "field" give "Whitfield".
pub fn unwrap_pair(first: &str, next: &str) -> String {
    format!("{}{}", first.trim_end_matches(HYPHENS), next)
}

/// Indices of words to redact, with the kind that matched each (`term` for the user's terms).
#[cfg(test)]
pub fn detect(words: &[PageWord], kinds: &[String], terms: &[String]) -> Vec<(usize, String)> {
    let typed: Vec<(String, String)> = terms.iter().map(|t| (t.clone(), "term".to_string())).collect();
    detect_typed(words, kinds, &typed)
}

/// Words that introduce an account number ("Account No. 1234-5678", "Acct: XXXX4821"), matched
/// as whole words only.
const ACCOUNT_CUES: &[&str] = &["account", "acct", "a/c"];
/// Words that may stand between the cue and the number ("Account No.", "Acct #", "Account Number").
const ACCOUNT_FILLERS: &[&str] = &["no", "no.", "#", "number", "nr", "nr."];

/// A cue word, compared without the punctuation around it ("Account:" is a cue).
fn cue_word(w: &str, list: &[&str]) -> bool {
    let t = w.trim_matches(|c: char| matches!(c, ':' | ',' | ';' | '(' | ')')).to_lowercase();
    let bare = t.trim_end_matches('#');
    list.contains(&t.as_str())
        || (!bare.is_empty() && list.contains(&bare))
        || list.contains(&t.trim_end_matches('.'))
        // A label of several words glued with dots: "Acct.No." holds the cue "acct".
        || (t.contains('.') && t.split('.').any(|p| !p.is_empty() && list.contains(&p)))
}

fn is_currency(c: char) -> bool {
    matches!(c, '$' | '€' | '£' | '¥' | '₹' | '₽' | '¢' | '₩' | '₪' | '₺' | '฿')
}

fn is_account_number(w: &str) -> bool {
    if w.starts_with(is_currency) {
        return false;
    }
    let w = trim_punct(w);
    let masked = w.chars().filter(|c| matches!(c, 'X' | 'x' | '*' | '#')).count();
    let d = digits(w);
    // No decimal point or thousands separator (amounts), and enough digits to identify an
    // account: six, or three after a mask ("XXXX4821").
    let enough = d >= 6 || (masked >= 3 && d >= 3);
    enough
        && (d + masked) <= 24
        && !w.contains(['.', ','])
        && w.chars().all(|c| c.is_ascii_digit() || matches!(c, '-' | 'X' | 'x' | '*' | '#' | ' '))
        && !is_date(w)
}

/// Like [`detect`], with each term carrying its own kind (person, household, firm, address, term).
pub fn detect_typed(words: &[PageWord], kinds: &[String], terms: &[(String, String)]) -> Vec<(usize, String)> {
    let terms: Vec<Term> = terms.iter().map(|(t, k)| Term::new(t, k)).collect();
    detect_terms(words, kinds, &terms)
}

/// Like [`detect_typed`], with [`Term`]s (some of them matched only when capitalised).
pub fn detect_terms(words: &[PageWord], kinds: &[String], terms: &[Term]) -> Vec<(usize, String)> {
    detect_all(words, kinds, terms).0.into_iter().collect()
}

/// The entries of a roster (a long list of names) that occur in `words`: whole, as terms are
/// matched (case and punctuation ignored, a word hyphenated across a line joined), or, for a
/// person or household, as its name words on one line in any order (see [`name_on_line`]):
/// "DOE, JANE", "Jane Q. Doe" and "PETROV IVAN" all find their entry.
pub fn roster_hits<'a>(words: &[PageWord], roster: &'a [Term]) -> Vec<&'a Term> {
    // Only entries whose every name word is among the page's words are matched in full.
    let mut have: std::collections::HashSet<String> = words.iter().map(|w| term_word(&w.text)).collect();
    for pair in words.windows(2) {
        if wraps(&pair[0], &pair[1]) {
            have.insert(term_word(&unwrap_pair(&pair[0].text, &pair[1].text)));
        }
    }
    roster
        .iter()
        .filter(|t| {
            let tw: Vec<String> = t.text.split_whitespace().map(norm_word).filter(|w| !w.is_empty()).collect();
            let names = name_words(t);
            (!tw.is_empty() && tw.iter().all(|w| have.contains(w)))
                || (names.len() >= 2 && names.iter().all(|w| have.contains(w)))
        })
        .filter(|t| {
            !detect_terms(words, &[], &[Term::new(&t.text, &t.kind)]).is_empty() || {
                let names = name_words(t);
                names.len() >= 2 && name_on_line(words, &names)
            }
        })
        .collect()
}

/// The name words of a person or household entry (normalised; titles, legal words and initials
/// left out); none for other kinds.
fn name_words(t: &Term) -> Vec<String> {
    if !matches!(t.kind.as_str(), "person" | "household") {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    for w in t.text.split_whitespace() {
        let n = norm_word(w);
        if n.chars().count() >= 2 && !super::fake::is_kept_word(&n) && !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

/// Whether all of `names` stand on one line of `words`, in any order, each written Capitalised or
/// ALL CAPS, with at most two other words between them that are initials or punctuation.
pub fn name_on_line(words: &[PageWord], names: &[String]) -> bool {
    let initial = |w: &str| {
        let core: Vec<char> = w.chars().filter(|c| c.is_alphanumeric()).collect();
        core.is_empty() || (core.len() == 1 && core[0].is_alphabetic())
    };
    for start in 0..words.len() {
        let mut seen: Vec<&String> = Vec::new();
        let mut extra = 0;
        for w in words.iter().skip(start).take_while(|w| w.line == words[start].line) {
            let n = term_word(&w.text);
            match names.iter().find(|x| **x == n) {
                Some(x) if cased_ok(&w.text) && !seen.contains(&x) => seen.push(x),
                _ if !seen.is_empty() && initial(&w.text) && extra < 2 => extra += 1,
                _ => break,
            }
            if seen.len() == names.len() {
                return true;
            }
        }
    }
    false
}

/// The values the detectors find, each as the run of words one match covers ("(415)" "555-2671"
/// is one phone number; two phone numbers side by side are two), in word order. A word belongs
/// to the first match that took it (terms first).
pub fn detect_runs(words: &[PageWord], kinds: &[String], terms: &[Term]) -> Vec<(Vec<usize>, String)> {
    let (hits, runs) = detect_all(words, kinds, terms);
    // Word to the run (index into `out`) that took it.
    let mut owner: BTreeMap<usize, usize> = BTreeMap::new();
    let mut out: Vec<(Vec<usize>, String)> = Vec::new();
    for (range, kind) in runs {
        let mine: Vec<usize> = range.clone().filter(|i| hits.get(i) == Some(&kind)).collect();
        // A match overlapping an earlier one of the same kind extends it (a longer IBAN, a card
        // found again from another start word).
        let joined = mine.iter().filter_map(|i| owner.get(i)).copied().find(|&r| out[r].1 == kind);
        let new: Vec<usize> = mine.into_iter().filter(|i| !owner.contains_key(i)).collect();
        let r = match joined {
            Some(r) => r,
            None if !new.is_empty() => {
                out.push((Vec::new(), kind));
                out.len() - 1
            }
            None => continue,
        };
        for i in new {
            owner.insert(i, r);
            out[r].0.push(i);
        }
        out[r].0.sort_unstable();
    }
    out.retain(|(r, _)| !r.is_empty());
    out.sort_by_key(|(r, _)| r[0]);
    out
}

/// Words hit (with the kind that took each) and every match as a range of words.
#[allow(clippy::type_complexity)]
fn detect_all(
    words: &[PageWord],
    kinds: &[String],
    terms: &[Term],
) -> (BTreeMap<usize, String>, Vec<(std::ops::Range<usize>, String)>) {
    let on = |k: &str| kinds.iter().any(|x| x == k);
    let mut hits: BTreeMap<usize, String> = BTreeMap::new();
    let runs = std::cell::RefCell::new(Vec::new());
    let mark = |range: std::ops::Range<usize>, kind: &str, hits: &mut BTreeMap<usize, String>| {
        runs.borrow_mut().push((range.clone(), kind.to_string()));
        for i in range {
            hits.entry(i).or_insert_with(|| kind.to_string());
        }
    };
    // Terms first: the user's own names, companies, addresses (case and punctuation ignored).
    // Words as compared with terms. A word hyphenated at the end of a line is joined with the
    // first word of the next ("Whit-" / "field" is "Whitfield"), as the final check reads it.
    let mut toks: Vec<(String, Vec<usize>)> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let t = words[i].text.as_str();
        if i + 1 < words.len() && wraps(&words[i], &words[i + 1]) {
            toks.push((term_word(&unwrap_pair(t, &words[i + 1].text)), vec![i, i + 1]));
            i += 2;
        } else {
            toks.push((term_word(t), vec![i]));
            i += 1;
        }
    }
    let normed: Vec<&str> = toks.iter().map(|(n, _)| n.as_str()).collect();
    // Longest terms first, so "Doe Family Trust" is one household, not a person plus two words.
    let mut terms: Vec<&Term> = terms.iter().collect();
    terms.sort_by_key(|t| std::cmp::Reverse(t.text.split_whitespace().count()));
    for term in terms {
        let tw: Vec<String> = term.text.split_whitespace().map(norm_word).filter(|w| !w.is_empty()).collect();
        if tw.is_empty() {
            continue;
        }
        for start in 0..normed.len() {
            let first = &words[toks[start].1[0]].text;
            let whole = start + tw.len() <= normed.len()
                && normed[start..start + tw.len()].iter().zip(&tw).all(|(a, b)| *a == b.as_str())
                && (!term.cased || cased_ok(first));
            // A one-word term inside a hyphenated word ("Doe" in "Smith-Doe"): the whole word goes.
            let part = !whole
                && tw.len() == 1
                && toks[start].1.len() == 1
                && first.contains(COMPOUND)
                && first.split(COMPOUND).any(|p| term_word(p) == tw[0] && (!term.cased || cased_ok(p)));
            if whole || part {
                let n = if whole { tw.len() } else { 1 };
                for (_, idx) in &toks[start..start + n] {
                    for &w in idx {
                        mark(w..w + 1, &term.kind, &mut hits);
                    }
                }
            }
        }
    }
    // The patterns read each word without a label glued to its front ("SSN:123-45-6789") and
    // with dashes made ASCII; the label itself may be the cue word.
    let raw = words;
    let label = |i: usize| -> String { raw[i].text.chars().take(label_len(&raw[i].text)).collect() };
    let views: Vec<PageWord> = raw.iter().map(|w| PageWord { text: numeric_view(&w.text), ..w.clone() }).collect();
    let words = &views[..];
    // Cue words before word `i` on its line (at most `back` of them), or its own label.
    // The words before word `i` on its line (at most `back`), as one text.
    let before = |i: usize, back: usize| -> String {
        let from = (i.saturating_sub(back)..i).rev().take_while(|&j| raw[j].line == raw[i].line).last().unwrap_or(i);
        raw[from..i].iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ")
    };
    // A cue in the label, in the words before, or split between them ("Group #G1234567").
    let cued = |i: usize, back: usize, cue: &dyn Fn(&str) -> bool| {
        let (l, b) = (label(i), before(i, back));
        cue(&l) || cue(&b) || (!l.is_empty() && cue(&format!("{b} {l}")))
    };
    // Account numbers: a number shaped like one, right after a cue word ("Account", "Acct",
    // "A/C"), with at most a "No." / "#" / "Number" between them, or glued to one ("Acct#123..");
    // one word, or up to four groups of digits ("Account 1234 5678").
    if on("account") {
        for (i, w) in words.iter().enumerate() {
            if hits.contains_key(&i) || w.text.is_empty() {
                continue;
            }
            let glued = cue_word(label(i).trim_end_matches([':', '#']), ACCOUNT_CUES);
            if !glued {
                if i == 0 || raw[i - 1].text.chars().all(is_currency) {
                    continue;
                }
                // The cue right before ("Acct.No."), or before a filler on the same line ("Acct #").
                let j = i - 1;
                let cue = cue_word(&raw[j].text, ACCOUNT_CUES)
                    || (j > 0
                        && raw[j - 1].line == raw[j].line
                        && cue_word(&raw[j].text, ACCOUNT_FILLERS)
                        && cue_word(&raw[j - 1].text, ACCOUNT_CUES));
                if !cue {
                    continue;
                }
            }
            if is_account_number(&w.text) && !is_ssn(&w.text) {
                mark(i..i + 1, "account", &mut hits);
                continue;
            }
            let group = |t: &str| {
                let t = trim_punct(t);
                (2..=6).contains(&t.chars().count())
                    && t.chars().all(|c| c.is_ascii_digit() || matches!(c, 'X' | 'x' | '*' | '#'))
            };
            let mut end = i;
            let mut joined = String::new();
            while end < words.len()
                && end - i < 4
                && group(&words[end].text)
                && (end == i
                    || (words[end].line == words[end - 1].line && !raw[end - 1].text.ends_with([',', ';', ':'])))
            {
                joined.push(' ');
                joined.push_str(trim_punct(&words[end].text));
                end += 1;
            }
            if end > i + 1 && is_account_number(joined.trim()) {
                mark(i..end, "account", &mut hits);
            }
        }
    }
    // Social security numbers without dashes: three words of 3, 2 and 4 digits anywhere
    // ("123 45 6789"), or nine digits in one word after an SSN or taxpayer-id cue on the line.
    if on("ssn") {
        for i in 0..words.len() {
            let len = |j: usize| {
                let t = trim_punct(&words[j].text);
                (t.chars().all(|c| c.is_ascii_digit())).then_some(t.len())
            };
            if i + 2 < words.len()
                && len(i) == Some(3)
                && len(i + 1) == Some(2)
                && len(i + 2) == Some(4)
                && (i + 1..=i + 2).all(|j| words[j].line == words[i].line && !raw[j - 1].text.ends_with([',', ';']))
            {
                mark(i..i + 3, "ssn", &mut hits);
            } else if len(i) == Some(9) && !hits.contains_key(&i) && cued(i, 4, &ssn_cue) {
                mark(i..i + 1, "ssn", &mut hits);
            }
        }
    }
    // Policy, member, customer, claim and other ids after their cue ("Policy No. ABC1234567",
    // "Member ID: XJH123456789").
    if on("account") {
        for (i, w) in words.iter().enumerate() {
            let t = trim_punct(&w.text);
            let n = t.chars().count();
            if hits.contains_key(&i)
                || !(6..=20).contains(&n)
                || digits(t) < 3
                || !t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            {
                continue;
            }
            if cued(i, 3, &id_cue) {
                mark(i..i + 1, "account", &mut hits);
            }
        }
    }
    for (i, w) in words.iter().enumerate() {
        let t = w.text.as_str();
        if on("email") && is_email(t) {
            mark(i..i + 1, "email", &mut hits);
        } else if on("ssn") && is_ssn(t) {
            mark(i..i + 1, "ssn", &mut hits);
        } else if on("iban") && is_iban(trim_punct(t)) {
            mark(i..i + 1, "iban", &mut hits);
        } else if on("date") && is_date(t) {
            mark(i..i + 1, "date", &mut hits);
        } else if on("id") && is_id(t) {
            mark(i..i + 1, "id", &mut hits);
        }
    }
    // Multi-word numbers: card numbers (Luhn) and phone numbers, as runs of digit-and-separator
    // words; IBANs printed in groups of four. A run never crosses a line, nor a word ending in
    // `,` `;` or `:` ("114, 116, 119" is a list, not a phone number).
    let numberish = |w: &PageWord| phoneish(trim_punct(&w.text)) || w.text.starts_with('(');
    let continues = |j: usize| words[j].line == words[j - 1].line && !raw[j - 1].text.ends_with([',', ';', ':']);
    // Cards first, from every start word and every window length: a line number before the card or
    // its expiry date after it must not hide it inside a longer run.
    let mut carded = vec![false; words.len()];
    if on("card") {
        for start in 0..words.len() {
            let mut joined = String::new();
            let mut end = None;
            let mut groups: Vec<usize> = Vec::new();
            for (j, w) in words.iter().enumerate().skip(start).take(6) {
                let t = trim_punct(&w.text);
                if !numberish(w) || is_amount(t) || (j > start && !continues(j)) {
                    break;
                }
                joined.push_str(t);
                groups.extend(t.split(['-', ' ']).filter(|g| !g.is_empty()).map(|g| g.chars().count()));
                if (13..=19).contains(&digits(&joined)) && luhn(&joined) && card_groups(&groups) {
                    end = Some(j + 1);
                }
            }
            if let Some(end) = end {
                mark(start..end, "card", &mut hits);
                carded[start..end].iter_mut().for_each(|c| *c = true);
            }
        }
    }
    // Phone numbers: up to four words in a phone shape (see [`is_phone`]); never an amount, so
    // table columns side by side ("2025 15,234", "1,234.56 789.00") are not read as one.
    if on("iban") {
        for start in 0..words.len() {
            let mut joined = String::new();
            for (end, w) in words.iter().enumerate().skip(start).take(9) {
                if end > start && !continues(end) {
                    break;
                }
                joined.push_str(trim_punct(&w.text));
                if end > start && is_iban(&joined) {
                    mark(start..end + 1, "iban", &mut hits);
                }
            }
        }
    }
    let phone_cue = |w: &str| cue_word(w, PHONE_CUES) || cue_word(&w.to_lowercase().replace(':', ""), PHONE_CUES);
    let mut i = 0;
    while on("phone") && i < words.len() {
        let mut joined = String::new();
        let mut end = None;
        let mut groups = 0;
        let cue = phone_word(&words[i].text).is_some() && cued(i, 6, &|t: &str| t.split_whitespace().any(phone_cue));
        for j in i..words.len() {
            // Never into a card, an IBAN or another value already found.
            if j > i && !continues(j) || carded[j] || hits.contains_key(&j) {
                break;
            }
            // A word that only separates groups ("415 - 555 - 2673") joins the run.
            if j > i && separator_word(&words[j].text) {
                joined.push_str(&words[j].text);
                continue;
            }
            let Some(t) = phone_word(&words[j].text) else { break };
            groups += 1;
            if groups > PHONE_WORDS {
                break;
            }
            if j > i && !joined.ends_with(['-', '/', '.']) {
                joined.push(' ');
            }
            joined.push_str(t);
            let d = digits(&joined);
            if is_phone(&joined) || (cue && (7..=15).contains(&d) && digit_groups(&joined) <= 5) {
                end = Some(j + 1);
            }
        }
        match end {
            Some(end) => {
                mark(i..end, "phone", &mut hits);
                i = end;
            }
            None => i += 1,
        }
    }
    (hits, runs.into_inner())
}

// ---- images and PDF ------------------------------------------------------------------------------

/// Width and height of a baseline or progressive JPEG, from its SOF marker.
pub fn jpeg_size(data: &[u8]) -> Option<(u32, u32)> {
    if !data.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut i = 2;
    while i + 9 < data.len() {
        if data[i] != 0xff {
            i += 1;
            continue;
        }
        let marker = data[i + 1];
        if marker == 0xd8 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) || marker == 0xff {
            i += if marker == 0xff { 1 } else { 2 };
            continue;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            let h = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
            let w = u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32;
            let comps = data[i + 9];
            return (comps == 1 || comps == 3).then_some((w, h));
        }
        i += 2 + len;
    }
    None
}

/// Number of colour components of a JPEG (1 grey, 3 colour).
fn jpeg_components(data: &[u8]) -> u8 {
    let mut i = 2;
    while i + 9 < data.len() {
        if data[i] == 0xff && matches!(data[i + 1], 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            return data[i + 9];
        }
        if data[i] == 0xff && data[i + 1] != 0xff && data[i + 1] != 0xd8 && !(0xd0..=0xd7).contains(&data[i + 1]) {
            let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
            i += 2 + len;
        } else {
            i += 1;
        }
    }
    3
}

/// A page image ready for the PDF: either a JPEG (embedded as is) or an 8-bit grey/RGB PNG
/// (its zlib stream embedded with the PNG predictor).
pub enum PageImage {
    Jpeg { data: Vec<u8>, width: u32, height: u32, components: u8 },
    Png { idat: Vec<u8>, width: u32, height: u32, components: u8 },
}

impl PageImage {
    pub fn size(&self) -> (u32, u32) {
        match self {
            PageImage::Jpeg { width, height, .. } | PageImage::Png { width, height, .. } => (*width, *height),
        }
    }
}

/// Read a PNG the PDF can embed directly: 8 bits per channel, grey or RGB, not interlaced.
pub fn png_image(data: &[u8]) -> Result<PageImage, String> {
    const SIG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if !data.starts_with(SIG) {
        return Err("not a PNG".into());
    }
    let mut i = 8;
    let mut header = None;
    let mut idat = Vec::new();
    while i + 8 <= data.len() {
        let len = u32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]) as usize;
        let kind = &data[i + 4..i + 8];
        let body = data.get(i + 8..i + 8 + len).ok_or("truncated PNG")?;
        match kind {
            b"IHDR" if len >= 13 => {
                let w = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
                let h = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
                header = Some((w, h, body[8], body[9], body[12]));
            }
            b"IDAT" => idat.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        i += 12 + len;
    }
    let (w, h, depth, color, interlace) = header.ok_or("PNG without a header")?;
    let components = match color {
        0 => 1,
        2 => 3,
        _ => {
            return Err("PNGs with transparency or a palette are not supported; save it as JPEG (or a PDF) first".into())
        }
    };
    if depth != 8 || interlace != 0 {
        return Err("only 8-bit, non-interlaced PNGs are supported; save it as JPEG (or a PDF) first".into());
    }
    Ok(PageImage::Png { idat, width: w, height: h, components })
}

/// Width and height of a PNG (from its header) or a JPEG (from its frame header, any number of
/// colour components).
fn image_size(data: &[u8]) -> Option<(u32, u32)> {
    if data.starts_with(&[0x89, b'P', b'N', b'G']) && data.len() >= 24 && &data[12..16] == b"IHDR" {
        let n = |i: usize| u32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
        return Some((n(16), n(20)));
    }
    let mut i = 2;
    while data.starts_with(&[0xff, 0xd8]) && i + 9 < data.len() {
        if data[i] != 0xff || matches!(data[i + 1], 0xd8 | 0x01 | 0xd0..=0xd7 | 0xff) {
            i += 1;
            continue;
        }
        if matches!(data[i + 1], 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            let h = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
            let w = u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32;
            return Some((w, h));
        }
        i += 2 + u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
    }
    None
}

/// An image the PDF writer cannot embed as it is (a PNG with transparency, a palette,
/// interlacing or 16 bits; a CMYK JPEG), decoded by MuPDF and written again as an 8-bit RGB PNG
/// of the same size, transparency flattened onto white.
async fn reencode(path: &Path, size: Option<(u32, u32)>, scratch: &Path) -> Result<(PathBuf, PageImage), String> {
    let out = scratch.join("reencoded.png");
    let cmd = super::stext::mutool_cmd();
    let mut c = tokio::process::Command::new(&cmd);
    c.args(["draw", "-q", "-c", "rgb"]);
    if let Some((w, h)) = size {
        c.arg("-w").arg(w.to_string()).arg("-h").arg(h.to_string());
    }
    let res = c
        .arg("-o")
        .arg(&out)
        .arg(path)
        .arg("1")
        .output()
        .await
        .map_err(|e| format!("cannot run {cmd} to read this image ({}): {e}", super::stext::MUTOOL_HINT))?;
    if !res.status.success() {
        return Err(format!("the image could not be read: {}", String::from_utf8_lossy(&res.stderr).trim()));
    }
    let data = std::fs::read(&out).map_err(|e| e.to_string())?;
    let img = png_image(&data)?;
    Ok((out, img))
}

/// Something painted over a page image: a black box (redact), or a white box with a fake value
/// drawn on it (replace).
#[derive(Debug, Clone)]
pub struct Mark {
    pub bbox: core::BBox,
    pub text: Option<String>,
    /// For text: font size and baseline as fractions of the page height (estimated from the
    /// original word's shape); without them they are guessed from the box.
    pub em: Option<f64>,
    pub baseline: Option<f64>,
    /// Text that does not run left to right on the page: where its first character's baseline
    /// starts (fractions of the page) and its direction (unit vector, y down).
    pub rot: Option<Rot>,
}

#[derive(Debug, Clone, Copy)]
pub struct Rot {
    pub x: f64,
    pub y: f64,
    pub dx: f64,
    pub dy: f64,
}

impl Mark {
    pub fn black(bbox: core::BBox) -> Self {
        Self { bbox, text: None, em: None, baseline: None, rot: None }
    }
}

fn pdf_string(s: &str) -> String {
    let mut out = String::from("(");
    for c in s.chars() {
        match c {
            '(' | ')' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_ascii() && !c.is_ascii_control() => out.push(c),
            _ => out.push('?'),
        }
    }
    out.push(')');
    out
}

/// An image-only PDF: one page per image, each image drawn full-page at `dpi`, with the marks
/// (normalised boxes) painted over it.
pub fn write_pdf(pages: &[(PageImage, Vec<Mark>)], dpi: u32) -> Vec<u8> {
    let mut out: Vec<u8> = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets: Vec<usize> = Vec::new();
    let n = pages.len();
    // Objects: 1 catalog, 2 pages, then per page: page, content, image.
    let page_id = |i: usize| 3 + i * 3;
    let obj = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, body: &[u8]| {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", offsets.len()).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    };
    obj(&mut out, &mut offsets, b"<< /Type /Catalog /Pages 2 0 R >>");
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", page_id(i))).collect();
    obj(&mut out, &mut offsets, format!("<< /Type /Pages /Count {n} /Kids [{}] >>", kids.join(" ")).as_bytes());
    let scale = 72.0 / dpi.max(1) as f64;
    for (i, (img, boxes)) in pages.iter().enumerate() {
        let (w, h) = img.size();
        let (pw, ph) = (w as f64 * scale, h as f64 * scale);
        let id = page_id(i);
        obj(
            &mut out,
            &mut offsets,
            format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw:.2} {ph:.2}] /Resources << /XObject << /Im0 {} 0 R >> /Font << /F1 {} 0 R >> >> /Contents {} 0 R >>",
                id + 2,
                page_id(n),
                id + 1
            )
            .as_bytes(),
        );
        let mut content = format!("q {pw:.2} 0 0 {ph:.2} 0 0 cm /Im0 Do Q\n");
        for m in boxes {
            let b = &m.bbox;
            // Pad each box a little: OCR boxes hug the glyphs.
            let pad = 0.003;
            let (x0, x1) = ((b.x0 - pad).max(0.0), (b.x1 + pad).min(1.0));
            let (y0, y1) = ((b.y0 - pad).max(0.0), (b.y1 + pad).min(1.0));
            let (bx, by, bw, bh) = (x0 * pw, (1.0 - y1) * ph, (x1 - x0) * pw, (y1 - y0) * ph);
            match &m.text {
                None => content.push_str(&format!("0 g {bx:.2} {by:.2} {bw:.2} {bh:.2} re f\n")),
                Some(text) if m.rot.is_some() => {
                    // Text along another direction: white it out, then write the fake along the
                    // same direction from the same starting point.
                    content.push_str(&format!("1 g {bx:.2} {by:.2} {bw:.2} {bh:.2} re f\n"));
                    let r = m.rot.unwrap_or(Rot { x: b.x0, y: b.y1, dx: 1.0, dy: 0.0 });
                    let size = m.em.map_or(10.0, |em| em * ph).max(1.0);
                    let natural = 0.52 * size * text.chars().count().max(1) as f64;
                    let length = (r.dx * (b.x1 - b.x0) * pw).abs() + (r.dy * (b.y1 - b.y0) * ph).abs();
                    let tz = (100.0 * length / natural).clamp(60.0, 140.0);
                    let (c, s) = (r.dx, -r.dy);
                    content.push_str(&format!(
                        "0 g BT /F1 {size:.2} Tf {tz:.1} Tz {c:.4} {s:.4} {:.4} {c:.4} {:.2} {:.2} Tm {} Tj ET\n",
                        -s,
                        r.x * pw,
                        (1.0 - r.y) * ph,
                        pdf_string(text)
                    ));
                }
                Some(text) => {
                    // White out the original, then write the fake to fit the same box.
                    content.push_str(&format!("1 g {bx:.2} {by:.2} {bw:.2} {bh:.2} re f\n"));
                    let size = m.em.map_or((b.y1 - b.y0) * ph * 0.82, |em| em * ph).max(1.0);
                    // Helvetica averages about half an em per character.
                    let natural = 0.52 * size * text.chars().count().max(1) as f64;
                    let tz = (100.0 * (b.x1 - b.x0) * pw / natural).clamp(60.0, 140.0);
                    let base = m.baseline.map_or((1.0 - b.y1) * ph + (b.y1 - b.y0) * ph * 0.2, |y| (1.0 - y) * ph);
                    content.push_str(&format!(
                        "0 g BT /F1 {size:.2} Tf {tz:.1} Tz {:.2} {base:.2} Td {} Tj ET\n",
                        b.x0 * pw,
                        pdf_string(text)
                    ));
                }
            }
        }
        let mut body = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
        body.extend_from_slice(content.as_bytes());
        body.extend_from_slice(b"\nendstream");
        obj(&mut out, &mut offsets, &body);
        let (dict, data): (String, &[u8]) = match img {
            PageImage::Jpeg { data, width, height, components } => (
                format!(
                    "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /{} /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>",
                    if *components == 1 { "DeviceGray" } else { "DeviceRGB" },
                    data.len()
                ),
                data,
            ),
            PageImage::Png { idat, width, height, components } => (
                format!(
                    "<< /Type /XObject /Subtype /Image /Width {width} /Height {height} /ColorSpace /{} /BitsPerComponent 8 /Filter /FlateDecode /DecodeParms << /Predictor 15 /Colors {components} /BitsPerComponent 8 /Columns {width} >> /Length {} >>",
                    if *components == 1 { "DeviceGray" } else { "DeviceRGB" },
                    idat.len()
                ),
                idat,
            ),
        };
        let mut body = format!("{dict}\nstream\n").into_bytes();
        body.extend_from_slice(data);
        body.extend_from_slice(b"\nendstream");
        obj(&mut out, &mut offsets, &body);
    }
    // Shared by every page's fake values (a standard font: nothing embedded).
    obj(&mut out, &mut offsets, b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes());
    for o in &offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len() + 1).as_bytes(),
    );
    out
}

// ---- the run -------------------------------------------------------------------------------------

/// Render a PDF's pages to JPEG files in `scratch` with `pdftoppm`; returns them in page order.
/// Pages are cut to their crop box, the part a viewer shows: anything drawn outside it is not
/// carried into an image copy.
pub(super) async fn render_pdf(path: &Path, scratch: &Path, dpi: u32) -> Result<Vec<PathBuf>, String> {
    let cmd = std::env::var("PDFTOPPM_CMD").unwrap_or_else(|_| "pdftoppm".into());
    let out = tokio::process::Command::new(&cmd)
        .arg("-cropbox")
        .arg("-r")
        .arg(dpi.to_string())
        .arg("-jpeg")
        .arg(path)
        .arg(scratch.join("page"))
        .output()
        .await
        .map_err(|e| {
            format!("cannot run {cmd} (install poppler: `brew install poppler` or `apt install poppler-utils`): {e}")
        })?;
    if !out.status.success() {
        return Err(format!("{cmd} failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(scratch)
        .map_err(|e| e.to_string())?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "jpg"))
        .collect();
    // page-1.jpg … page-10.jpg (pdftoppm pads to the page count's width, but sort numerically anyway).
    files.sort_by_key(|p| {
        p.file_stem()
            .and_then(|s| s.to_string_lossy().rsplit('-').next().and_then(|n| n.parse::<u32>().ok()))
            .unwrap_or(0)
    });
    Ok(files)
}

/// Word boxes on one page image, from the local Tesseract engine.
pub(super) async fn page_words(image: &Path) -> Result<Vec<PageWord>, String> {
    let req = DocumentRequest::from_path(image).model("tesseract/default").timeout_secs(300.0);
    let resp = core::ocr(req).await.map_err(|e| {
        if e.message.contains("No such file") || e.message.contains("not found") || e.message.contains("cannot run") {
            format!("{e} (anonymizing needs Tesseract: `brew install tesseract` or `apt install tesseract-ocr`)")
        } else {
            e.to_string()
        }
    })?;
    let mut words: Vec<PageWord> = resp
        .pages
        .into_iter()
        .flat_map(|p| p.words)
        .filter_map(|w| w.bbox.map(|bbox| PageWord { text: w.text, bbox, line: 0 }))
        .collect();
    number_lines(&mut words);
    Ok(words)
}

/// OCR words come in reading order without line numbers: a word starts a new line when it is
/// not level with the one before it, or starts to its left.
pub(super) fn number_lines(words: &mut [PageWord]) {
    let mut line = 0;
    for i in 1..words.len() {
        let (p, w) = (&words[i - 1].bbox, &words[i].bbox);
        let mid = (w.y0 + w.y1) / 2.0;
        if mid < p.y0 || mid > p.y1 || w.x0 < p.x0 {
            line += 1;
        }
        words[i].line = line;
    }
}

/// A private scratch folder (0700 on unix), removed when dropped, on every path out.
pub(super) struct Scratch(PathBuf);

impl Scratch {
    pub(super) fn new(tag: &str) -> Result<Self, String> {
        let path = std::env::temp_dir().join(format!("puffinparse-{tag}-{}", uuid::Uuid::new_v4().simple()));
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(&path).map_err(|e| format!("cannot create a scratch folder: {e}"))?;
        Ok(Self(path))
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Copies get neutral names (`doc-0001.pdf`) so a file name never carries personal data; the
/// original-to-neutral table stays in the output's private state folder.
const DOCUMENTS_FILE: &str = "documents.json";

/// Per neutral id, what an earlier replace run made of a document whose copy passed the check:
/// the hash of everything the copy depends on, and its report figures.
const DONE_FILE: &str = "done.json";

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
struct Done {
    hash: String,
    pages: usize,
    redactions: BTreeMap<String, usize>,
    route: String,
    answers: usize,
    #[serde(default)]
    roster: Option<usize>,
}

fn load_done(out: &Path) -> BTreeMap<String, Done> {
    std::fs::read_to_string(out.join(replace::STATE_DIR).join(DONE_FILE))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// The real-to-fake rows of an earlier run: (document, kind, real, fake).
fn load_mapping(out: &Path) -> Vec<(String, String, String, String)> {
    let rows: Vec<serde_json::Value> = std::fs::read_to_string(out.join(replace::STATE_DIR).join("mapping.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let field = |r: &serde_json::Value, k: &str| r[k].as_str().unwrap_or_default().to_string();
    rows.iter().map(|r| (field(r, "document"), field(r, "kind"), field(r, "real"), field(r, "fake"))).collect()
}

/// A hash of everything a document's copy depends on: the source file, its terms, the kinds, the
/// mode, the resolution, the roster (all of it: a new entry may occur in any channel, OCR
/// included) and this tool's version. An update keeps a copy whose hash is unchanged.
fn doc_hash(
    source: &[u8],
    terms: &[(String, String)],
    kinds: &[String],
    opts: &Options,
    roster: &[u8],
    tool: &str,
) -> String {
    use sha2::{Digest, Sha256};
    let mut terms = terms.to_vec();
    terms.sort();
    let mut kinds = kinds.to_vec();
    kinds.sort();
    let mut h = Sha256::new();
    let settings = serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "tool": tool,
        "mode": opts.mode,
        "dpi": opts.dpi.clamp(72, 400),
        "kinds": kinds,
        "terms": terms,
        "roster": hex(&Sha256::digest(roster)),
    });
    h.update(settings.to_string().as_bytes());
    h.update([0]);
    h.update(source);
    hex(&h.finalize())
}

/// A hash of the running program itself, so a copy made by other detection or replacement code
/// (a new build, not only a new version number) is never kept by an update. Read once per run.
fn tool_digest() -> &'static str {
    use sha2::{Digest, Sha256};
    static DIGEST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    DIGEST.get_or_init(|| {
        std::env::current_exe()
            .and_then(std::fs::read)
            .map(|b| hex(&Sha256::digest(&b)))
            // Unreadable: a value no earlier run recorded, so nothing is kept.
            .unwrap_or_else(|_| uuid::Uuid::new_v4().to_string())
    })
}

/// Real values and real name words of a run (terms, roster entries, values replaced).
#[derive(Default)]
struct Reals {
    values: std::collections::HashSet<String>,
    words: std::collections::HashSet<String>,
}

impl Reals {
    fn add(&mut self, kind: &str, real: &str) {
        let c = verify::compact(real);
        if c.chars().count() >= 2 {
            self.values.insert(c);
        }
        if fake::is_name_like(kind, real) || matches!(kind, "address" | "term") {
            for w in real.split(|c: char| !c.is_alphanumeric()) {
                if w.chars().count() >= 2 && w.chars().any(char::is_alphabetic) && !fake::is_kept_word(w) {
                    self.words.insert(w.to_lowercase());
                }
            }
        }
    }

    /// Whether any of a copy's fakes (kind, fake) is a real value of the run or, for a name, holds
    /// a real name word: such a copy must be made again.
    fn taint(&self, fakes: &[(String, String)]) -> bool {
        fakes.iter().any(|(kind, f)| {
            self.values.contains(&verify::compact(f))
                || ((fake::is_name_like(kind, f) || matches!(kind.as_str(), "address" | "term"))
                    && f.split(|c: char| !c.is_alphanumeric()).any(|w| self.words.contains(&w.to_lowercase())))
        })
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn load_documents(out: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(out.join(replace::STATE_DIR).join(DOCUMENTS_FILE))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn neutral_ids(docs: &[DatasetDoc], known: &mut BTreeMap<String, String>) {
    let mut next =
        known.values().filter_map(|v| v.strip_prefix("doc-").and_then(|n| n.parse::<usize>().ok())).max().unwrap_or(0);
    for d in docs {
        if !known.contains_key(&d.id) {
            next += 1;
            known.insert(d.id.clone(), format!("doc-{next:04}"));
        }
    }
}

/// An error message with the document's original path and name replaced by its neutral id.
fn neutral_error(e: &str, root: &Path, doc: &DatasetDoc, neutral: &str) -> String {
    let mut e = e.replace(&root.join(&doc.id).display().to_string(), neutral).replace(&doc.id, neutral);
    if let Some(name) = Path::new(&doc.id).file_name().map(|n| n.to_string_lossy().into_owned()) {
        if name.len() > 2 {
            e = e.replace(&name, neutral);
        }
    }
    e
}

/// With `--update`, copies from an earlier run of documents this run did not write (removed
/// from the dataset, or written under the original names by an older version) are deleted.
fn remove_stale(dir: &Path, keep: &std::collections::BTreeSet<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let path = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || keep.contains(&path) {
            continue;
        }
        if path.is_dir() {
            remove_stale(&path, keep);
            let _ = std::fs::remove_dir(&path);
        } else if [".pdf", ".png", ".jpg", ".jpeg", ".tif", ".tiff", ".webp", ".answers.json"]
            .iter()
            .any(|x| name.to_ascii_lowercase().ends_with(x))
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Each page of a document as an image file plus its decoded header, and the resolution used.
pub(super) async fn page_images(
    doc: &DatasetDoc,
    path: &Path,
    scratch: &Path,
    dpi: u32,
) -> Result<(Vec<(PathBuf, PageImage)>, u32), String> {
    let out = match doc.kind.as_str() {
        "pdf" => {
            let mut v = Vec::new();
            for f in render_pdf(path, scratch, dpi).await? {
                let data = std::fs::read(&f).map_err(|e| e.to_string())?;
                let (width, height) = jpeg_size(&data).ok_or("pdftoppm wrote an unreadable JPEG")?;
                let components = jpeg_components(&data);
                v.push((f, PageImage::Jpeg { data, width, height, components }));
            }
            (v, dpi)
        }
        "jpg" | "jpeg" => {
            let data = std::fs::read(path).map_err(|e| e.to_string())?;
            match jpeg_size(&data) {
                Some((width, height)) => {
                    let components = jpeg_components(&data);
                    (vec![(path.to_path_buf(), PageImage::Jpeg { data, width, height, components })], 150)
                }
                // CMYK, or a JPEG the header reader does not know: decoded and written again.
                None => (vec![reencode(path, image_size(&data), scratch).await?], 150),
            }
        }
        "png" => {
            let data = std::fs::read(path).map_err(|e| e.to_string())?;
            match png_image(&data) {
                Ok(img) => (vec![(path.to_path_buf(), img)], 150),
                // Transparency (flattened onto white), a palette, interlacing, 16 bits: decoded
                // and written again as a plain 8-bit RGB PNG.
                Err(_) => (vec![reencode(path, image_size(&data), scratch).await?], 150),
            }
        }
        other => return Err(format!(".{other} files are not supported; convert to PDF first")),
    };
    if out.0.is_empty() {
        return Err("no pages rendered".into());
    }
    Ok(out)
}

/// Write the marked pages to `dest` as an image-only PDF with the marks burned into the pixels:
/// drawn over the original image, they would leave that image (and a source JPEG's metadata) in
/// the file for anyone who extracts it.
pub(super) async fn flatten(
    pages: &[(PageImage, Vec<Mark>)],
    dpi: u32,
    dest: &Path,
    scratch: &Path,
) -> Result<(), String> {
    let marked = scratch.join("marked.pdf");
    std::fs::write(&marked, write_pdf(pages, dpi)).map_err(|e| e.to_string())?;
    let flat_dir = scratch.join("flat");
    std::fs::create_dir_all(&flat_dir).map_err(|e| e.to_string())?;
    let mut flat = Vec::new();
    for f in render_pdf(&marked, &flat_dir, dpi).await? {
        let data = std::fs::read(&f).map_err(|e| e.to_string())?;
        let (width, height) = jpeg_size(&data).ok_or("pdftoppm wrote an unreadable JPEG")?;
        let components = jpeg_components(&data);
        flat.push((PageImage::Jpeg { data, width, height, components }, Vec::new()));
    }
    if flat.len() != pages.len() {
        return Err("flattening the marked pages lost a page".into());
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(dest, write_pdf(&flat, dpi)).map_err(|e| format!("cannot write {}: {e}", dest.display()))
}

/// Why a document has no copy (never a real value), and for a copy that failed the final check,
/// what failed in it.
struct DocFailure {
    message: String,
    failures: Vec<verify::Failure>,
}

impl From<String> for DocFailure {
    fn from(message: String) -> Self {
        Self { message, failures: Vec::new() }
    }
}

/// How many documents are worked on at once: `requested`, or half the machine's cores by
/// default, at least one and at most the number of cores.
pub fn concurrency(requested: usize) -> usize {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    if requested == 0 {
        (cores / 2).max(1)
    } else {
        requested.clamp(1, cores)
    }
}

/// Whether a PDF is encrypted with a password it cannot be opened without (one that opens with an
/// empty password is read like any other). Asked of poppler's `pdfinfo` up front, so such a
/// document is skipped before any work instead of failing deep inside a tool.
pub(super) async fn pdf_needs_password(path: &Path) -> bool {
    let cmd = std::env::var("PDFINFO_CMD").unwrap_or_else(|_| "pdfinfo".into());
    match tokio::process::Command::new(&cmd).arg(path).output().await {
        Ok(out) => !out.status.success() && String::from_utf8_lossy(&out.stderr).to_lowercase().contains("password"),
        Err(_) => false,
    }
}

async fn anonymize_doc(
    root: &Path,
    dest: &Path,
    doc: &DatasetDoc,
    kinds: &[String],
    terms: &[(String, String)],
    dpi: u32,
) -> Result<(usize, BTreeMap<String, usize>), String> {
    let path = root.join(&doc.id);
    let scratch = Scratch::new("anon")?;
    let scratch = scratch.path();
    let result = async {
        let (images, page_dpi) = page_images(doc, &path, scratch, dpi).await?;
        let mut pages = Vec::new();
        let mut redactions: BTreeMap<String, usize> = BTreeMap::new();
        for (file, img) in images {
            let words = page_words(&file).await?;
            let hits = detect_typed(&words, kinds, terms);
            let boxes = hits
                .iter()
                .map(|(i, kind)| {
                    *redactions.entry(kind.clone()).or_insert(0) += 1;
                    Mark::black(words[*i].bbox)
                })
                .collect();
            pages.push((img, boxes));
        }
        flatten(&pages, page_dpi, dest, scratch).await?;
        Ok((pages.len(), redactions))
    }
    .await;
    if result.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    result
}

pub async fn anonymize(dataset_path: &Path, out: &Path, opts: &Options) -> Result<Report, String> {
    let ds = dataset::scan(dataset_path)?;
    let kinds: Vec<String> = if opts.kinds.is_empty() {
        DEFAULT_KINDS.iter().map(|s| s.to_string()).collect()
    } else {
        for k in &opts.kinds {
            if !ALL_KINDS.contains(&k.as_str()) {
                return Err(format!("unknown kind '{k}' (known: {})", ALL_KINDS.join(", ")));
            }
        }
        opts.kinds.clone()
    };
    let terms_file = match &opts.terms_file {
        Some(p) => Some(replace::TermsFile::load(p)?),
        None => None,
    };
    if opts.update && opts.mode != Mode::Replace {
        return Err("--update only applies to --mode replace".into());
    }
    let roster = match &opts.roster {
        Some(_) if opts.mode != Mode::Replace => return Err("--roster only applies to --mode replace".into()),
        Some(p) => Some(replace::TermsFile::load(p)?),
        None => None,
    };
    std::fs::create_dir_all(out).map_err(|e| format!("cannot create {}: {e}", out.display()))?;
    let out_root = std::fs::canonicalize(out).map_err(|e| e.to_string())?;
    if out_root.starts_with(&ds.root) || ds.root.starts_with(&out_root) {
        return Err("the output folder must be outside the dataset folder (and not contain it)".into());
    }
    let has_state = out_root.join(replace::STATE_DIR).join("key").exists();
    if !opts.update && std::fs::read_dir(&out_root).map(|mut d| d.next().is_some()).unwrap_or(false) {
        return Err(if has_state {
            format!(
                "{} holds an earlier replace run; pass update=true (--update) to redo it with the same fakes, or pick a new folder",
                out_root.display()
            )
        } else {
            format!("{} is not empty; pick a new folder", out_root.display())
        });
    }
    let dpi = opts.dpi.clamp(72, 400);
    let base_terms: Vec<(String, String)> = opts.terms.iter().map(|t| (t.clone(), "term".to_string())).collect();
    let doc_terms = |id: &str| {
        let mut terms = base_terms.clone();
        if let Some(f) = &terms_file {
            terms.extend(f.for_doc(id));
        }
        terms
    };
    let faker = match opts.mode {
        Mode::Replace => {
            let mut f = fake::Faker::new(replace::key(&out_root, opts.update)?);
            // Every term of the run, so no fake is ever one of their real name words.
            let mut all = base_terms.clone();
            for d in &ds.docs {
                all.extend(doc_terms(&d.id));
            }
            if let Some(r) = &roster {
                for d in &ds.docs {
                    all.extend(r.for_doc(&d.id));
                }
            }
            f.register_terms(&all);
            if opts.update {
                f.load_state(replace::load_faker_state(&out_root));
            }
            Some(Mutex::new(f))
        }
        Mode::Redact => None,
    };
    replace::state_dir(&out_root)?;
    let mut names = if opts.update { load_documents(&out_root) } else { BTreeMap::new() };
    neutral_ids(&ds.docs, &mut names);
    replace::write_private(&out_root.join(replace::STATE_DIR).join(DOCUMENTS_FILE), &names)?;
    // Documents are independent: several are worked on at once (each mostly waits on Tesseract,
    // MuPDF and poppler). The fakes are shared behind a lock, so every real value still gets one
    // fake across the run; results are put back in document order.
    let workers = concurrency(opts.concurrency);
    let done = if opts.update { load_done(&out_root) } else { BTreeMap::new() };
    let earlier_rows = if opts.update { load_mapping(&out_root) } else { Vec::new() };
    let roster_bytes = match &opts.roster {
        Some(p) => std::fs::read(p).map_err(|e| format!("cannot read {}: {e}", p.display()))?,
        None => Vec::new(),
    };
    // Every real value and name word known before any document is done: an unchanged copy whose
    // fakes now collide with one of them is made again.
    let mut known_reals = Reals::default();
    if opts.update {
        for d in &ds.docs {
            for (t, k) in doc_terms(&d.id).iter().chain(roster.as_ref().map(|r| r.for_doc(&d.id)).iter().flatten()) {
                known_reals.add(k, t);
            }
        }
        for (_, k, real, _) in &earlier_rows {
            known_reals.add(k, real);
        }
    }
    let jobs: Vec<_> = ds
        .docs
        .iter()
        .enumerate()
        .map(|(i, doc)| {
            let id = names.get(&doc.id).cloned().unwrap_or_else(|| "doc".into());
            let name = format!("{id}.pdf");
            let dest = out_root.join(&name);
            let terms = doc_terms(&doc.id);
            let (kinds, faker, root, roster) = (&kinds, &faker, &ds.root, &roster);
            let (done, earlier_rows, roster_bytes, known_reals) = (&done, &earlier_rows, &roster_bytes, &known_reals);
            async move {
                let path = root.join(&doc.id);
                if doc.kind == "pdf" && pdf_needs_password(&path).await {
                    let e = DocFailure::from("encrypted: the PDF needs a password to open".to_string());
                    return (i, (id, dest, Err(e), Vec::new(), None));
                }
                let hash = match (faker, std::fs::read(&path)) {
                    (Some(_), Ok(bytes)) => Some(doc_hash(&bytes, &terms, kinds, opts, roster_bytes, tool_digest())),
                    _ => None,
                };
                // An update keeps a verified copy whose document, terms and settings are unchanged.
                let answers = PathBuf::from(format!("{}.answers.json", dest.display()));
                if let Some(d) = done.get(&id).filter(|d| Some(&d.hash) == hash.as_ref()) {
                    let rows: Vec<_> = earlier_rows.iter().filter(|r| r.0 == doc.id).cloned().collect();
                    let fakes: Vec<(String, String)> = rows.iter().map(|r| (r.1.clone(), r.3.clone())).collect();
                    if dest.is_file() && answers.is_file() && !known_reals.taint(&fakes) {
                        let report = DocReport {
                            id: id.clone(),
                            output: Some(name.clone()),
                            pages: d.pages,
                            redactions: d.redactions.clone(),
                            route: Some(d.route.clone()),
                            answers: Some(d.answers),
                            verified: Some(true),
                            roster: d.roster,
                            unchanged: true,
                            ..Default::default()
                        };
                        return (i, (id, dest, Ok(report), rows, hash));
                    }
                }
                let mut rows = Vec::new();
                let result = match faker {
                    None => anonymize_doc(root, &dest, doc, kinds, &terms, dpi)
                        .await
                        .map(|(pages, redactions)| DocReport {
                            id: id.clone(),
                            output: Some(name.clone()),
                            pages,
                            redactions,
                            ..Default::default()
                        })
                        .map_err(DocFailure::from),
                    Some(faker) => {
                        let terms = replace::expand(&terms);
                        let roster: Vec<Term> = roster.as_ref().map_or_else(Vec::new, |r| {
                            r.for_doc(&doc.id).iter().map(|(t, k)| Term::new(t, k)).collect()
                        });
                        let job = replace::Job { kinds, terms: &terms, dpi, debug: opts.debug, roster: &roster };
                        match replace::replace_doc(root, &dest, doc, &job, faker).await {
                            Ok(r) => {
                                rows = r
                                    .mapping
                                    .iter()
                                    .map(|(k, real, f)| (doc.id.clone(), k.clone(), real.clone(), f.clone()))
                                    .collect();
                                Ok(DocReport {
                                    id: id.clone(),
                                    output: Some(name.clone()),
                                    pages: r.pages,
                                    redactions: r.counts,
                                    route: Some(r.route.to_string()),
                                    answers: Some(r.answers),
                                    verified: Some(true),
                                    roster: opts.roster.as_ref().map(|_| r.roster),
                                    ..Default::default()
                                })
                            }
                            Err(e) => Err(DocFailure { message: e.message, failures: e.failures }),
                        }
                    }
                };
                (i, (id, dest, result, rows, hash))
            }
            .boxed()
        })
        .collect();
    let mut results: Vec<_> = futures::stream::iter(jobs).buffer_unordered(workers).collect().await;
    results.sort_by_key(|(i, _)| *i);
    let mut docs = Vec::new();
    let mut totals: BTreeMap<String, usize> = BTreeMap::new();
    let mut mapping: Vec<(String, String, String, String)> = Vec::new();
    let mut written = std::collections::BTreeSet::new();
    let mut stop = None;
    let mut done_now: BTreeMap<String, Done> = BTreeMap::new();
    // Values replaced in the documents done in this run: a copy kept unchanged whose fakes collide
    // with one of them is not kept (made again by the next update).
    let mut new_reals = Reals::default();
    for (_, (_, _, result, rows, _)) in &results {
        if result.as_ref().is_ok_and(|r| !r.unchanged) {
            for (_, k, real, _) in rows {
                new_reals.add(k, real);
            }
        }
    }
    for (i, (id, dest, mut result, rows, hash)) in results {
        let doc = &ds.docs[i];
        if result.as_ref().is_ok_and(|r| r.unchanged) {
            let fakes: Vec<(String, String)> = rows.iter().map(|r| (r.1.clone(), r.3.clone())).collect();
            if new_reals.taint(&fakes) {
                result = Err(DocFailure::from(
                    "stale: a fake in the earlier copy is now a real value of this run; run again with update"
                        .to_string(),
                ));
            }
        }
        if result.is_ok() {
            mapping.extend(rows);
        }
        match result {
            Ok(r) => {
                if let (Some(hash), Some(route), Some(answers)) = (hash, &r.route, r.answers) {
                    let d = Done {
                        hash,
                        pages: r.pages,
                        redactions: r.redactions.clone(),
                        route: route.clone(),
                        answers,
                        roster: r.roster,
                    };
                    done_now.insert(id.clone(), d);
                }
                for (k, n) in &r.redactions {
                    *totals.entry(k.clone()).or_insert(0) += n;
                }
                written.insert(dest.clone());
                written.insert(PathBuf::from(format!("{}.answers.json", dest.display())));
                docs.push(r);
            }
            Err(e) => {
                // No copy may stay behind for a document that failed, even one from an earlier run.
                let _ = std::fs::remove_file(&dest);
                let _ = std::fs::remove_file(format!("{}.answers.json", dest.display()));
                let m = &e.message;
                // A missing engine fails every document the same way: stop.
                if m.contains("needs Tesseract") || m.contains("install poppler") || m.contains("mupdf-tools") {
                    stop.get_or_insert_with(|| m.clone());
                    continue;
                }
                let verified = m.starts_with(replace::VERIFY_FAILED).then_some(false);
                let skipped = neutral_error(m, &ds.root, doc, &id);
                docs.push(DocReport {
                    id: id.clone(),
                    skipped: Some(skipped),
                    verified,
                    failures: e.failures,
                    ..Default::default()
                })
            }
        }
    }
    if let Some(e) = stop {
        // An update that stops here must not leave the earlier run's copies, made before any
        // newly added term, next to the new ones; nor any copy this run made.
        for d in &written {
            let _ = std::fs::remove_file(d);
        }
        if opts.update {
            remove_stale(&out_root, &written);
        }
        return Err(if opts.mode == Mode::Replace && e.contains("mupdf-tools") {
            format!("{e}. Or use mode redact (black boxes, image-only copies), which does not need MuPDF.")
        } else {
            e
        });
    }
    if opts.update {
        remove_stale(&out_root, &written);
    }
    if let Some(f) = faker {
        let f = f.into_inner().map_err(|_| "the fake values could not be saved".to_string())?;
        replace::write_mapping(&out_root, &mapping)?;
        replace::write_private(&out_root.join(replace::STATE_DIR).join(DONE_FILE), &done_now)?;
        replace::save_faker_state(&out_root, &f.state())?;
    }
    let failed_checks = docs.iter().filter(|d| d.verified == Some(false)).count();
    let mut notes = match opts.mode {
        Mode::Redact => vec![
            "Detection is pattern-based (and term-based): look at a few redacted pages before treating the copy as \
             anonymous. The copies are image-only PDFs, so providers read them by OCR."
                .to_string(),
        ],
        Mode::Replace => vec![
            "Personal data was replaced with consistent fake values: digital PDFs keep their text layer (route \
             `text`); scans, pages with an invisible OCR layer, large images, turned pages, turned text that holds a \
             value, and optional layers were OCR'd and flattened (route `scan`). Each copy was checked before it was \
             kept: `verified` means none of the values and terms it was given and none of the values pattern \
             detection finds is readable in its text layer (including text outside the page), in OCR of its rendered pages, \
             or in its metadata. It does not mean the copy is anonymous: what nobody listed and no detector finds is \
             not looked for. Each copy has an answer key (`<copy>.answers.json`) that `eval analyze` scores every \
             model against."
                .to_string(),
            "Pattern detection covers common formats only (emails, phone numbers, card numbers, IBANs, SSNs and EINs, \
             account numbers and ids after their cue words). Any other identifier (a policy, member or account id in an \
             unusual format) and every name not given as a term or in the roster must be listed as terms, or it stays \
             in the copy. The check reads the rendered pages with OCR, which can misread: read a few copies \
             (document_text) for real names, firms, addresses or numbers that are left, add them as terms and run \
             again with update=true. Copies are named doc-0001.pdf, ...; the table of \
             original names, the real-to-fake mapping and the key are in the output's .puffinparse-anonymize/ \
             folder: never share that folder."
                .to_string(),
        ],
    };
    if failed_checks > 0 {
        notes.insert(
            0,
            format!(
                "{failed_checks} document(s) failed the final check (a replaced value or term was still readable) and \
                 their copies were removed: see `skipped` per document. Add the missing terms, or use mode redact for \
                 those documents."
            ),
        );
    }
    notes.push("Ground-truth files were not copied: they would contain the same personal data.".into());
    let report = Report {
        mode: opts.mode,
        output: out_root.to_string_lossy().into_owned(),
        kinds,
        terms: opts.terms.len() + terms_file.as_ref().map_or(0, replace::TermsFile::count),
        documents: docs.len(),
        redacted_documents: docs.iter().filter(|d| d.output.is_some()).count(),
        redactions: totals,
        docs,
        notes,
    };
    let json = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())? + "\n";
    std::fs::write(out_root.join(".puffinparse-redactions.json"), json).map_err(|e| e.to_string())?;
    Ok(report)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn w(text: &str) -> PageWord {
        PageWord { text: text.into(), bbox: core::BBox { x0: 0.1, y0: 0.1, x1: 0.2, y1: 0.12 }, line: 0 }
    }

    fn kinds(k: &[&str]) -> Vec<String> {
        k.iter().map(|s| s.to_string()).collect()
    }

    fn hit_texts(words: &[PageWord], ks: &[&str], terms: &[&str]) -> Vec<(String, String)> {
        let terms: Vec<String> = terms.iter().map(|s| s.to_string()).collect();
        detect(words, &kinds(ks), &terms).into_iter().map(|(i, k)| (words[i].text.clone(), k)).collect()
    }

    #[test]
    fn detects_personal_data_but_not_ordinary_numbers() {
        let words: Vec<PageWord> =
            "Contact Jane Doe at jane.doe@acme.com or +1 (415) 555-0134. Card 4242 4242 4242 4242, \
             SSN 123-45-6789, IBAN DE89 3704 0044 0532 0130 00. Invoice total 1,234.56 on 2026-10-12, qty 12."
                .split_whitespace()
                .map(w)
                .collect();
        let hits = hit_texts(&words, DEFAULT_KINDS, &["jane doe"]);
        let by = |k: &str| hits.iter().filter(|(_, kind)| kind == k).map(|(t, _)| t.as_str()).collect::<Vec<_>>();
        assert_eq!(by("term"), ["Jane", "Doe"]);
        assert_eq!(by("email"), ["jane.doe@acme.com"]);
        assert_eq!(by("phone"), ["+1", "(415)", "555-0134."]);
        assert_eq!(by("card"), ["4242", "4242", "4242", "4242,"]);
        assert_eq!(by("ssn"), ["123-45-6789,"]);
        assert_eq!(by("iban"), ["DE89", "3704", "0044", "0532", "0130", "00."]);
        assert!(!hits.iter().any(|(t, _)| t == "1,234.56" || t == "12." || t.starts_with("2026")));
        // Dates and ids only when asked for.
        let hits = hit_texts(&words, &["date"], &[]);
        assert_eq!(hits, [("2026-10-12,".to_string(), "date".to_string())]);
        assert!(luhn("4242424242424242") && !luhn("4242424242424241"));
        // A card next to its expiry date or after a line number is still a card.
        for text in ["Card 4242 4242 4242 4242 12/28", "1 4242 4242 4242 4242"] {
            let words: Vec<PageWord> = text.split_whitespace().map(w).collect();
            let hits = hit_texts(&words, DEFAULT_KINDS, &[]);
            let cards = hits.iter().filter(|(_, k)| k == "card").count();
            assert!(cards >= 4, "{text}: {hits:?}");
        }
        assert!(is_id("INV-2026-00042") && !is_id("2026-00042") && !is_id("hello"));
    }

    /// Table columns side by side are not phone numbers; numbers written in a phone shape are.
    #[test]
    fn phone_numbers_need_a_phone_shape() {
        let phones = |text: &str| -> Vec<String> {
            let words: Vec<PageWord> = text.split_whitespace().map(w).collect();
            hit_texts(&words, &["phone"], &[]).into_iter().map(|(t, _)| t).collect()
        };
        for amounts in [
            "2025 15,234 1,234.56 789.00 12,345.67",
            "Dividends 2025 15234 2026 1100 Fees 12.50 8.00",
            "Totals 152,340 98,765 43,210 1,111 222.22",
            "Lot ids 2201 3345 9987 1203 Settlement 20250115 20250220",
            "4155 5526 71",
            "12345678 and 1234 5678",
            "123-45-6789 and 2026-10-12",
            "415 555 2671.00",
            "(415) 555-2671,00",
        ] {
            assert_eq!(phones(amounts), Vec::<String>::new(), "{amounts}");
        }
        for (text, want) in [
            ("Call (415) 555-2671 today", vec!["(415)", "555-2671"]),
            ("Call (415)555-2671.", vec!["(415)555-2671."]),
            ("Call 415-555-2671", vec!["415-555-2671"]),
            ("Call 415.555.2671", vec!["415.555.2671"]),
            ("Call 415 555 2671 now", vec!["415", "555", "2671"]),
            ("Ref 4155552671", vec!["4155552671"]),
            ("Toll free 1-800-555-0199", vec!["1-800-555-0199"]),
            ("Toll free 1 (800) 555-0199", vec!["1", "(800)", "555-0199"]),
            ("Call +1 (415) 555-0134.", vec!["+1", "(415)", "555-0134."]),
            ("London +44 20 7946 0958", vec!["+44", "20", "7946", "0958"]),
            ("Paris +33123456789", vec!["+33123456789"]),
            // A row number before a phone number is not part of it.
            ("12 415 555 2671", vec!["415", "555", "2671"]),
            // Mixed separators, partly grouped, and local numbers are phone numbers too.
            ("Call 415-555.2671", vec!["415-555.2671"]),
            ("Call 415 555-2671", vec!["415", "555-2671"]),
            ("Call 415 5552671", vec!["415", "5552671"]),
            ("Call (415)5552671", vec!["(415)5552671"]),
            ("Call 415555-2671", vec!["415555-2671"]),
            ("Desk 555-2671", vec!["555-2671"]),
            ("Desk 555.2671", vec!["555.2671"]),
        ] {
            assert_eq!(phones(text), want, "{text}");
        }
        // Too few digits, other groupings, a local number split by a space (two table cells) and
        // five words are not phone numbers.
        for text in ["415 555 267", "+12 3456", "41 55 55 26 71", "555 2671", "4155-552-671"] {
            assert_eq!(phones(text), Vec::<String>::new(), "{text}");
        }
    }

    /// Numbers written without dashes, with other separators, without "+", or with a label glued
    /// to them are found too; amounts side by side still are not.
    #[test]
    fn numbers_in_every_common_writing_are_found() {
        let all = |text: &str| -> Vec<(String, String)> {
            let words: Vec<PageWord> = text
                .lines()
                .enumerate()
                .flat_map(|(l, t)| t.split_whitespace().map(move |x| PageWord { line: l, ..w(x) }))
                .collect();
            hit_texts(&words, ALL_KINDS, &[])
        };
        let kind_of = |text: &str, k: &str| -> Vec<String> {
            all(text).into_iter().filter(|(_, kind)| kind == k).map(|(t, _)| t).collect()
        };
        for (text, k, want) in [
            ("SSN 123 45 6789", "ssn", vec!["123", "45", "6789"]),
            ("SSN 123456789", "ssn", vec!["123456789"]),
            ("Taxpayer ID no. 123456789", "ssn", vec!["123456789"]),
            ("SSN 123\u{2013}45\u{2013}6788", "ssn", vec!["123\u{2013}45\u{2013}6788"]),
            ("SSN:123-45-6789 on file", "ssn", vec!["SSN:123-45-6789"]),
            ("Tel 415\u{2013}555\u{2013}2671", "phone", vec!["415\u{2013}555\u{2013}2671"]),
            ("Phone (415)\u{ad}555\u{ad}2672", "phone", vec!["(415)\u{ad}555\u{ad}2672"]),
            ("Phone (415)-555-2672", "phone", vec!["(415)-555-2672"]),
            ("Call 415 \u{ad} 555 \u{ad} 2673", "phone", vec!["415", "\u{ad}", "555", "\u{ad}", "2673"]),
            ("Call 415 - 555 - 2673", "phone", vec!["415", "-", "555", "-", "2673"]),
            ("Fax 415/555-2674", "phone", vec!["415/555-2674"]),
            ("UK office 020 7946 0958", "phone", vec!["020", "7946", "0958"]),
            ("Mobile 07700 900123", "phone", vec!["07700", "900123"]),
            ("Paris 01 23 45 67 89", "phone", vec!["01", "23", "45", "67", "89"]),
            ("Intl 0044 20 7946 0959", "phone", vec!["0044", "20", "7946", "0959"]),
            ("India 98765 43210", "phone", vec!["98765", "43210"]),
            ("Contact 5550 1234 99", "phone", vec!["5550", "1234", "99"]),
            ("Tel:415-555-2671 office", "phone", vec!["Tel:415-555-2671"]),
            ("Tel. (415)555 2676", "phone", vec!["(415)555", "2676"]),
            ("Acct#88412093 checking", "account", vec!["Acct#88412093"]),
            ("Card 4111\u{2013}1111\u{2013}1111\u{2013}1111", "card", vec!["4111\u{2013}1111\u{2013}1111\u{2013}1111"]),
            ("Email:bob@corp.com", "email", vec!["Email:bob@corp.com"]),
            ("EIN 12-3456789", "ssn", vec!["12-3456789"]),
            ("Employer ID: 98-7654321", "ssn", vec!["98-7654321"]),
            ("Social Security Number 223456789", "ssn", vec!["223456789"]),
            ("Payer's federal identification number 456789012", "ssn", vec!["456789012"]),
            ("Recipient's TIN 423456789", "ssn", vec!["423456789"]),
            ("A/C# 23456789", "account", vec!["23456789"]),
            ("Acct.No.12345678", "account", vec!["Acct.No.12345678"]),
            ("Email:bob@corp.com\nAcct.No. 12345678", "account", vec!["12345678"]),
            ("Acct.12345678", "account", vec!["Acct.12345678"]),
            ("Tel.4155552673", "phone", vec!["Tel.4155552673"]),
            ("Policy No. ABC1234567", "account", vec!["ABC1234567"]),
            ("Policy #XJ-123-456", "account", vec!["#XJ-123-456"]),
            ("Member ID: XJH123456789", "account", vec!["XJH123456789"]),
            ("Claim number 2024-CL-00917", "account", vec!["2024-CL-00917"]),
            ("Participant ID 77A1234", "account", vec!["77A1234"]),
            ("Group #G1234567", "account", vec!["#G1234567"]),
        ] {
            assert_eq!(kind_of(text, k), want, "{text}: {:?}", all(text));
        }
        // Table cells and amounts are still not phone numbers or SSNs.
        for text in [
            "2025 15,234 1,234.56 789.00 12,345.67",
            "Dividends 2025 15234 2026 1100 Fees 12.50 8.00",
            "Totals 152,340 98,765 43,210 1,111 222.22",
            "Lot ids 2201 3345 9987 1203 Settlement 20250115 20250220",
            "Shares 123456789 held",
            "Policy year 2025 premium 1,234.56",
            "Due 2026-10-12 12345",
            "Paid 01.10.2026 123 4567",
            "On 10/12/2026 5551234",
            "Call premium 1,234.56 789.00",
        ] {
            let found: Vec<(String, String)> =
                all(text).into_iter().filter(|(_, k)| k == "phone" || k == "ssn").collect();
            assert!(found.is_empty(), "{text}: {found:?}");
        }
        assert_eq!(label_len("SSN:123"), 4);
        assert_eq!(label_len("SS#:123"), 4);
        assert_eq!(label_len("#88412093"), 1);
        assert_eq!((label_len("10:30"), label_len("Tel:"), label_len("Doe")), (0, 0, 0));
    }

    /// Two dates or account numbers side by side are not a card number; an account number in
    /// groups after its cue word is one account number.
    #[test]
    fn cards_need_card_grouping_and_accounts_may_be_grouped() {
        let found = |text: &str, k: &str| -> Vec<String> {
            let words: Vec<PageWord> = text.split_whitespace().map(w).collect();
            hit_texts(&words, &[k], &[]).into_iter().map(|(t, _)| t).collect()
        };
        // 20250115 20250220 passes the Luhn check, but cards are not printed in groups of eight.
        assert!(luhn("2025011520250220"));
        assert!(found("Settlement 20250115 20250220", "card").is_empty());
        assert_eq!(found("Card 4242-4242-4242-4242", "card"), ["4242-4242-4242-4242"]);
        assert_eq!(found("Amex 3782 822463 10005", "card"), ["3782", "822463", "10005"]);
        assert_eq!(found("Card 4242424242424242", "card"), ["4242424242424242"]);
        assert_eq!(found("Account 1234 5678 balance", "account"), ["1234", "5678"]);
        assert_eq!(found("Acct # XXXX XXXX 4821", "account"), ["XXXX", "XXXX", "4821"]);
        assert!(found("Account 12 34", "account").is_empty(), "too few digits");
        assert!(found("Account total 1,234.56 789.00", "account").is_empty());
    }

    #[test]
    fn writes_a_well_formed_image_pdf() {
        // A 2x1 grey PNG: IHDR + one IDAT with a zlib stream of two filtered rows.
        fn chunk(kind: &[u8], body: &[u8]) -> Vec<u8> {
            let mut c = (body.len() as u32).to_be_bytes().to_vec();
            c.extend_from_slice(kind);
            c.extend_from_slice(body);
            c.extend_from_slice(&[0, 0, 0, 0]); // CRC is not checked here
            c
        }
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        let mut ihdr = 2u32.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&1u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 0, 0, 0, 0]);
        png.extend(chunk(b"IHDR", &ihdr));
        png.extend(chunk(b"IDAT", &[0x78, 0x9c, 0x01, 0x02]));
        png.extend(chunk(b"IEND", &[]));
        let img = png_image(&png).unwrap();
        assert_eq!(img.size(), (2, 1));
        let mut rgba = png.clone();
        rgba[8 + 8 + 9] = 6; // colour type RGBA
        assert!(png_image(&rgba).err().unwrap().contains("transparency"));

        let boxes = vec![
            Mark::black(core::BBox { x0: 0.5, y0: 0.0, x1: 1.0, y1: 1.0 }),
            Mark {
                bbox: core::BBox { x0: 0.1, y0: 0.1, x1: 0.3, y1: 0.15 },
                text: Some("Laura (fake)".into()),
                em: Some(0.06),
                baseline: Some(0.14),
                rot: None,
            },
        ];
        let pdf = write_pdf(&[(img, boxes)], 72);
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.starts_with("%PDF-1.4"));
        assert!(text.contains("/Count 1"));
        assert!(text.contains("/Predictor 15 /Colors 1"));
        assert!(text.contains(" re f"));
        assert_eq!(puffinparse_server::pages::pdf_pages(&pdf), Some(1));
        // The xref offsets point at the objects.
        let tail = String::from_utf8_lossy(&pdf[pdf.len() - 40..]).into_owned();
        let xref_at: usize = tail.rsplit("startxref\n").next().unwrap().lines().next().unwrap().parse().unwrap();
        assert!(pdf[xref_at..].starts_with(b"xref"));
        let table = String::from_utf8_lossy(&pdf[xref_at..]).into_owned();
        let first_obj: usize = table.lines().nth(3).unwrap()[..10].parse().unwrap();
        assert!(pdf[first_obj..].starts_with(b"1 0 obj"));
    }

    #[test]
    fn reads_jpeg_dimensions() {
        // SOI, an APP0 segment, then SOF0 with height 300, width 200, 3 components.
        let mut j = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0x00, 0x00];
        j.extend_from_slice(&[0xff, 0xc0, 0x00, 0x11, 0x08, 0x01, 0x2c, 0x00, 0xc8, 0x03, 0, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(jpeg_size(&j), Some((200, 300)));
        assert_eq!(jpeg_components(&j), 3);
        assert_eq!(jpeg_size(b"nope"), None);
    }

    #[tokio::test]
    async fn refuses_an_output_inside_the_dataset() {
        let dir = crate::eval::dataset::tempdir("anon");
        std::fs::write(dir.join("a.pdf"), crate::eval::dataset::tiny_pdf(1)).unwrap();
        let opts = Options { dpi: 150, mode: Mode::Redact, ..Options::default() };
        let err = anonymize(&dir, &dir.join("redacted"), &opts).await.unwrap_err();
        assert!(err.contains("outside the dataset"));
        let err = anonymize(&dir, &dir.with_extension("out"), &Options { kinds: vec!["names".into()], ..opts }).await;
        assert!(err.unwrap_err().contains("unknown kind"));
    }

    fn have_engines() -> bool {
        let have = |cmd: &str, arg: &str| std::process::Command::new(cmd).arg(arg).output().is_ok();
        let ok = have(&crate::eval::stext::mutool_cmd(), "-v")
            && have("tesseract", "--version")
            && have("pdftoppm", "-v")
            && have("pdftotext", "-v");
        if !ok {
            eprintln!("skipped: mutool, tesseract, pdftoppm or pdftotext not installed");
        }
        ok
    }

    /// Build a test PDF with MuPDF: one page per `(media box, rotate, content stream)`, Helvetica
    /// as /F1, plus Info, a note annotation and an outline entry when `meta` is given.
    fn make_pdf(path: &Path, pages: &[(&str, u32, &str)], meta: Option<&str>) {
        let pages_js: Vec<String> = pages
            .iter()
            .map(|(mb, rot, content)| format!("[{mb}, {rot}, {}]", serde_json::to_string(content).unwrap()))
            .collect();
        let script = format!(
            r#"var doc = new PDFDocument();
var font = doc.addSimpleFont(new Font("Helvetica"), "Latin");
var res = doc.addObject({{ Font: {{ F1: font }} }});
var pages = [{}];
for (var i = 0; i < pages.length; i++) doc.insertPage(-1, doc.addPage(pages[i][0], pages[i][1], res, pages[i][2]));
var meta = {};
if (meta) {{
  var info = doc.newDictionary(); info.put("Title", doc.newString("Statement for " + meta)); info.put("Author", doc.newString(meta));
  doc.getTrailer().put("Info", doc.addObject(info));
  var p = doc.loadPage(0);
  var a = p.createAnnotation("Text"); a.setContents("Call " + meta + " back"); a.setRect([300, 700, 320, 720]); a.update();
  var root = doc.getTrailer().get("Root");
  var ol = doc.addObject({{ Type: "Outlines", Count: 1 }});
  var it = doc.addObject({{ Title: doc.newString(meta + " summary"), Parent: ol, Dest: [doc.findPage(0), doc.newName("Fit")] }});
  ol.put("First", it); ol.put("Last", it); root.put("Outlines", ol);
}}
doc.save({}, "");
"#,
            pages_js.join(", "),
            meta.map_or("null".to_string(), |m| serde_json::to_string(m).unwrap()),
            serde_json::to_string(&path.to_string_lossy()).unwrap()
        );
        let js = path.with_extension("make.js");
        std::fs::write(&js, script).unwrap();
        let out = std::process::Command::new(crate::eval::stext::mutool_cmd()).arg("run").arg(&js).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_file(js);
    }

    const LETTER: &str = "[0, 0, 612, 792]";

    fn line(y: i32, text: &str) -> String {
        format!("BT /F1 14 Tf 72 {y} Td ({text}) Tj ET\n")
    }

    /// Everything a copy shows or holds, read independently of the anonymizer's own check:
    /// poppler's text over a huge area, OCR of every page in four turns, the raw bytes of the
    /// decompressed file (and as UTF-16BE), and the Info dictionary.
    async fn everything(copy: &Path) -> String {
        let mut all = String::new();
        let t = std::process::Command::new("pdftotext")
            .args(["-raw", "-x", "-50000", "-y", "-50000", "-W", "200000", "-H", "200000"])
            .arg(copy)
            .arg("-")
            .output()
            .unwrap();
        all.push_str(&String::from_utf8_lossy(&t.stdout));
        let dir = copy.with_extension("everything");
        std::fs::create_dir_all(&dir).unwrap();
        for angle in [0, 90, 180, 270] {
            let img = dir.join(format!("p{angle}-%d.png"));
            let out = std::process::Command::new(crate::eval::stext::mutool_cmd())
                .args(["draw", "-q", "-r", "150", "-R", &angle.to_string(), "-o"])
                .arg(&img)
                .arg(copy)
                .output()
                .unwrap();
            assert!(out.status.success());
        }
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            for w in page_words(&e.path()).await.unwrap() {
                all.push(' ');
                all.push_str(&w.text);
            }
        }
        let dump = dir.join("dump.pdf");
        let out = std::process::Command::new(crate::eval::stext::mutool_cmd())
            .args(["clean", "-d"])
            .arg(copy)
            .arg(&dump)
            .output()
            .unwrap();
        assert!(out.status.success());
        let bytes = std::fs::read(&dump).unwrap();
        // The raw file, as bytes and as UTF-16, without binary streams (compressed pixels hold
        // any two letters by chance).
        let mut raw = Vec::new();
        let mut rest = &bytes[..];
        while let Some(s) = rest.windows(7).position(|w| w == b"stream\n") {
            raw.extend_from_slice(&rest[..s]);
            let body = &rest[s + 7..];
            let e = body.windows(9).position(|w| w == b"endstream").unwrap_or(body.len());
            if body[..e].iter().filter(|c| c.is_ascii_graphic() || c.is_ascii_whitespace()).count() * 10 >= e * 9 {
                raw.extend_from_slice(&body[..e]);
            }
            rest = &body[e..];
        }
        raw.extend_from_slice(rest);
        all.push_str(&String::from_utf8_lossy(&raw));
        let utf16: Vec<u16> = raw.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect();
        all.push_str(&String::from_utf16_lossy(&utf16));
        all.push_str(&crate::eval::verify::pdf_text(&bytes));
        let _ = std::fs::remove_dir_all(&dir);
        all
    }

    /// Whether `word` occurs in `text` as a whole word, ignoring case.
    fn has_word(text: &str, word: &str) -> bool {
        let t = text.to_lowercase();
        let w = word.to_lowercase();
        t.match_indices(&w).any(|(i, _)| {
            let before = t[..i].chars().next_back().map_or(true, |c| !c.is_alphanumeric());
            let after = t[i + w.len()..].chars().next().map_or(true, |c| !c.is_alphanumeric());
            before && after
        })
    }

    /// A test document: file name, pages (media box, rotate, content) and optional metadata name.
    type TestDoc<'a> = (&'a str, Vec<(&'a str, u32, String)>, Option<&'a str>);

    async fn replace_run(docs: &[TestDoc<'_>], terms: &str) -> (Report, PathBuf) {
        let dir = crate::eval::dataset::tempdir("leak");
        for (name, pages, meta) in docs {
            let pages: Vec<(&str, u32, &str)> = pages.iter().map(|(m, r, c)| (*m, *r, c.as_str())).collect();
            make_pdf(&dir.join(name), &pages, *meta);
        }
        let terms_path = dir.with_extension("terms.json");
        std::fs::write(&terms_path, terms).unwrap();
        let out = dir.with_extension("out");
        let opts = Options { dpi: 150, terms_file: Some(terms_path), concurrency: 4, ..Options::default() };
        let report = anonymize(&dir, &out, &opts).await.unwrap();
        (report, out)
    }

    /// Each document either has a verified copy in which none of `gone` can be read anywhere,
    /// or failed closed: skipped, with no copy and no answer key left.
    async fn assert_no_leak(report: &Report, out: &Path, gone: &[&str]) {
        for d in &report.docs {
            match &d.output {
                Some(name) => {
                    assert_eq!(d.verified, Some(true), "{d:?}");
                    let all = everything(&out.join(name)).await;
                    for g in gone {
                        assert!(!has_word(&all, g), "{g} readable in {name} ({:?})", d.route);
                    }
                    let key = std::fs::read_to_string(out.join(format!("{name}.answers.json"))).unwrap();
                    for g in gone {
                        assert!(!has_word(&key, g), "{g} in the answer key of {name}");
                    }
                }
                None => {
                    assert!(d.skipped.is_some(), "{d:?}");
                    assert!(!out.join(format!("{}.pdf", d.id)).exists());
                    assert!(!out.join(format!("{}.pdf.answers.json", d.id)).exists());
                }
            }
        }
    }

    /// The reviewer's leak cases, end to end: metadata, an annotation and an outline entry; text
    /// off the page; a turned page; text turned on an upright page; an invisible OCR layer over a
    /// scan. No copy may show the name anywhere.
    #[tokio::test]
    async fn no_copy_leaks_a_replaced_name_anywhere() {
        if !have_engines() {
            return;
        }
        let body = line(700, "Statement for Jane Doe, account 1234-5678")
            + &line(670, "Loan amount: 250000.00 and total price 99.00");
        let docs = vec![
            ("meta.pdf", vec![(LETTER, 0, body.clone())], Some("Jane Doe")),
            (
                "offpage.pdf",
                vec![(
                    LETTER,
                    0,
                    line(700, "Statement for Jane Doe visible") + &line(-40, "Hidden note about Jane Doe"),
                )],
                None,
            ),
            ("turned.pdf", vec![(LETTER, 90, body.clone())], None),
            (
                "sideways.pdf",
                vec![(
                    LETTER,
                    0,
                    line(740, "Header line here ok") + "BT /F1 14 Tf 0 1 -1 0 300 300 Tm (Signed Jane Doe) Tj ET\n",
                )],
                None,
            ),
            ("offset.pdf", vec![("[100, 100, 712, 892]", 0, format!("1 0 0 1 100 100 cm\n{body}"))], None),
        ];
        let (report, out) = replace_run(&docs, r#"{"terms": [{"text": "Jane Doe", "type": "person"}]}"#).await;
        assert_no_leak(&report, &out, &["Jane", "Doe", "1234-5678", "12345678"]).await;
        let route = |i: usize| report.docs[i].route.clone();
        assert_eq!(route(0).as_deref(), Some("text"), "{report:?}");
        // Documents come in name order: meta, offpage, offset, sideways, turned.
        assert_eq!(route(4).as_deref(), Some("scan"), "a turned page goes through OCR");
        assert_eq!(route(3).as_deref(), Some("scan"), "turned text goes through OCR");
        assert!(report.docs.iter().all(|d| d.verified == Some(true)), "{report:?}");
        // Worked on at once, the documents still share one fake per real value, and the report
        // lists them in document order.
        let ids: Vec<&str> = report.docs.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["doc-0001", "doc-0002", "doc-0003", "doc-0004", "doc-0005"]);
        let mapping: Vec<serde_json::Value> =
            serde_json::from_str(&std::fs::read_to_string(out.join(replace::STATE_DIR).join("mapping.json")).unwrap())
                .unwrap();
        let fakes: std::collections::BTreeSet<&str> =
            mapping.iter().filter(|m| m["real"] == "Jane Doe").map(|m| m["fake"].as_str().unwrap()).collect();
        assert_eq!(fakes.len(), 1, "{mapping:?}");
        // Amounts next to cue words stay as they are.
        let copy = everything(&out.join("doc-0001.pdf")).await;
        assert!(has_word(&copy, "250000.00") && has_word(&copy, "99.00"), "{copy}");
    }

    /// A statement's amount columns side by side are not phone numbers, a ten-digit number MuPDF
    /// splits into two words (poppler reads one) is still replaced in the text layer, and a form's
    /// margin text printed sideways (no value in it) is left as it is: all keep the text layer.
    #[tokio::test]
    async fn statements_and_forms_keep_their_text_layer() {
        if !have_engines() {
            return;
        }
        let mut table = line(720, "Account holder: Jane Doe") + &line(700, "Phone (415) 555-2671");
        for (k, row) in [
            ["2025", "15,234", "1,234.56", "789.00", "12,345.67"],
            ["2024", "8,812", "102.50", "4,551.20", "903,214.88"],
            ["2023", "120,415", "88.25", "12.00", "7,415.33"],
        ]
        .iter()
        .enumerate()
        {
            for (c, v) in row.iter().enumerate() {
                table += &format!("BT /F1 10 Tf {} {} Td ({v}) Tj ET\n", 72 + 90 * c, 670 - 14 * k as i32);
            }
        }
        let split =
            line(700, "Contact sheet") + "BT /F1 12 Tf 72 670 Td (Reference phone ) Tj [(41555) -180 (52671)] TJ ET\n";
        let form = line(720, "Form 1040 Individual Income Tax Return")
            + &line(690, "Name Jane Doe")
            + "BT /F1 7 Tf 0 1 -1 0 30 200 Tm (For Paperwork Reduction Act Notice, see separate instructions. Cat. No. 11320B) Tj ET\n";
        let docs = vec![
            ("form.pdf", vec![(LETTER, 0, form)], None),
            ("split.pdf", vec![(LETTER, 0, split)], None),
            ("statement.pdf", vec![(LETTER, 0, table)], None),
        ];
        let (report, out) = replace_run(&docs, r#"{"terms": [{"text": "Jane Doe", "type": "person"}]}"#).await;
        for d in &report.docs {
            assert_eq!((d.route.as_deref(), d.verified), (Some("text"), Some(true)), "{report:?}");
        }
        assert_no_leak(&report, &out, &["Jane", "Doe", "555-2671", "4155552671", "52671"]).await;
        let statement = everything(&out.join("doc-0003.pdf")).await;
        for kept in ["15,234", "1,234.56", "789.00", "12,345.67", "903,214.88", "120,415"] {
            assert!(has_word(&statement, kept), "{kept} was changed");
        }
        let form = everything(&out.join("doc-0001.pdf")).await;
        assert!(has_word(&form, "11320B"), "the margin text stays");
    }

    /// A PDF that needs a password is skipped before any work; one that opens with an empty
    /// password is read and its copy written without encryption.
    #[tokio::test]
    async fn encrypted_pdfs_are_skipped_or_decrypted() {
        if !have_engines() {
            return;
        }
        let dir = crate::eval::dataset::tempdir("encrypted");
        let plain = dir.with_extension("plain.pdf");
        make_pdf(&plain, &[(LETTER, 0, &line(700, "Policy for Jane Doe, phone (415) 555-2671"))], None);
        for (name, user) in [("locked.pdf", "user-secret"), ("open.pdf", "")] {
            let r = std::process::Command::new(crate::eval::stext::mutool_cmd())
                .args(["clean", "-E", "aes-256", "-O", "owner-secret", "-U", user])
                .arg(&plain)
                .arg(dir.join(name))
                .output()
                .unwrap();
            assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        }
        assert!(pdf_needs_password(&dir.join("locked.pdf")).await);
        assert!(!pdf_needs_password(&dir.join("open.pdf")).await);
        let terms = dir.with_extension("terms.json");
        std::fs::write(&terms, r#"{"terms": [{"text": "Jane Doe", "type": "person"}]}"#).unwrap();
        let out = dir.with_extension("out");
        let report =
            anonymize(&dir, &out, &Options { dpi: 150, terms_file: Some(terms), ..Options::default() }).await.unwrap();
        let locked = &report.docs[0];
        assert_eq!(locked.skipped.as_deref(), Some("encrypted: the PDF needs a password to open"), "{report:?}");
        assert_eq!((report.docs[1].route.as_deref(), report.docs[1].verified), (Some("text"), Some(true)));
        assert_no_leak(&report, &out, &["Jane", "Doe", "555-2671"]).await;
        let copy = std::fs::read(out.join("doc-0002.pdf")).unwrap();
        assert!(!String::from_utf8_lossy(&copy).contains("/Encrypt"), "the copy is not encrypted");
    }

    /// A roster's names become terms of the documents they occur in (in the text layer, or only
    /// in OCR of a scan); a document without them keeps its words, even a roster name's single
    /// word.
    #[tokio::test]
    async fn roster_names_found_in_a_document_are_replaced_there() {
        if !have_engines() {
            return;
        }
        let dir = crate::eval::dataset::tempdir("roster");
        make_pdf(
            &dir.join("a.pdf"),
            &[(LETTER, 0, &(line(700, "Trustee: Robert Whitfield") + &line(670, "Signed by Mr. Whitfield today")))],
            None,
        );
        make_pdf(&dir.join("b.pdf"), &[(LETTER, 0, &line(700, "Smith and Sons hardware, Main Street"))], None);
        // Names written surname first, with a middle initial, in capitals.
        let variants = line(720, "Owner: DOE, JANE")
            + &line(690, "Joint owner Ivan K. Petrov")
            + &line(660, "Account of PETROV IVAN")
            + &line(630, "Signed Doe, Jane and Jane Q. Doe");
        make_pdf(&dir.join("d.pdf"), &[(LETTER, 0, &variants)], None);
        let scan = dir.with_extension("scan.pdf");
        make_pdf(&scan, &[(LETTER, 0, &line(700, "Beneficiary Maria Gonzalez of record"))], None);
        let img = dir.join("c");
        let r = std::process::Command::new("pdftoppm")
            .args(["-r", "150", "-png", "-singlefile"])
            .arg(&scan)
            .arg(&img)
            .output()
            .unwrap();
        assert!(r.status.success());
        let roster = dir.with_extension("roster.json");
        let mut names: Vec<String> =
            (0..2000).map(|i| format!("{{\"text\": \"Name{i} Person{i}\", \"type\": \"person\"}}")).collect();
        for n in ["Robert Whitfield", "Maria Gonzalez", "Jane Smith", "Jane Doe", "Ivan Petrov"] {
            names.push(format!("{{\"text\": \"{n}\", \"type\": \"person\"}}"));
        }
        std::fs::write(&roster, format!("{{\"terms\": [{}]}}", names.join(", "))).unwrap();
        let out = dir.with_extension("out");
        let opts = Options { dpi: 150, roster: Some(roster), ..Options::default() };
        let report = anonymize(&dir, &out, &opts).await.unwrap();
        let found: Vec<Option<usize>> = report.docs.iter().map(|d| d.roster).collect();
        assert_eq!(found, [Some(1), Some(0), Some(1), Some(2)], "{report:?}");
        assert!(report.docs.iter().all(|d| d.verified == Some(true)), "{report:?}");
        assert_no_leak(&report, &out, &["Whitfield", "Gonzalez", "Maria", "Jane", "Doe", "Ivan", "Petrov"]).await;
        let b = everything(&out.join("doc-0002.pdf")).await;
        assert!(has_word(&b, "Smith"), "a single word of a roster name is not replaced where the name is not");
    }

    #[test]
    fn roster_names_are_found_in_any_order_and_with_initials() {
        let roster =
            [Term::new("Jane Doe", "person"), Term::new("Ivan Petrov", "person"), Term::new("Mary Major", "person")];
        let hits = |text: &str| -> Vec<String> {
            let words: Vec<PageWord> = text.split_whitespace().map(w).collect();
            roster_hits(&words, &roster).iter().map(|t| t.text.clone()).collect()
        };
        for text in ["Owner: DOE, JANE", "Doe, Jane", "Jane Q. Doe", "jane doe", "JANE  DOE"] {
            assert_eq!(hits(text), ["Jane Doe"], "{text}");
        }
        for text in ["Ivan K. Petrov", "PETROV IVAN", "Petrov, Ivan K."] {
            assert_eq!(hits(text), ["Ivan Petrov"], "{text}");
        }
        for text in ["Jane met the Doe family", "Mary and the Major", "doe, jane", "Jane X Y Z Doe"] {
            assert!(hits(text).is_empty(), "{text}");
        }
    }

    /// An update keeps a copy only when the program that made it is the same build, and when
    /// none of its fakes has since become a real value or name word of the run.
    #[test]
    fn an_update_keeps_a_copy_only_from_the_same_build_and_with_clean_fakes() {
        let opts = Options { dpi: 150, ..Options::default() };
        let terms = [("Jane Doe".to_string(), "person".to_string())];
        let kinds = vec!["phone".to_string()];
        let h = |tool: &str| doc_hash(b"%PDF", &terms, &kinds, &opts, b"", tool);
        assert_eq!(h("a"), h("a"));
        assert_ne!(h("a"), h("b"), "another build of the program");
        assert_eq!(tool_digest(), tool_digest());
        assert_eq!(tool_digest().len(), 64);
        let mut reals = Reals::default();
        reals.add("person", "Alma Orr");
        reals.add("phone", "(415) 555-2671");
        let fake = |k: &str, f: &str| vec![(k.to_string(), f.to_string())];
        assert!(reals.taint(&fake("person", "Alma Hale")), "a fake name word is now a real one");
        assert!(reals.taint(&fake("phone", "415 555 2671")), "a fake number is now a real one");
        assert!(!reals.taint(&fake("person", "Ines Hale")));
        assert!(!reals.taint(&fake("account", "ORR-1234")), "name words only count for names");
    }

    #[tokio::test]
    async fn an_update_redoes_a_copy_whose_fake_became_a_real_name() {
        if !have_engines() {
            return;
        }
        let dir = crate::eval::dataset::tempdir("stale");
        make_pdf(&dir.join("a.pdf"), &[(LETTER, 0, &line(700, "Statement for Jane Doe"))], None);
        make_pdf(&dir.join("b.pdf"), &[(LETTER, 0, &line(700, "Letter for Ivan Petrov"))], None);
        let terms = dir.with_extension("terms.json");
        let write_terms = |extra: &str| {
            std::fs::write(
                &terms,
                format!(
                    r#"{{"documents": {{"a.pdf": [{{"text": "Jane Doe", "type": "person"}}],
                        "b.pdf": [{{"text": "Ivan Petrov", "type": "person"}}{extra}]}}}}"#
                ),
            )
            .unwrap();
        };
        write_terms("");
        let out = dir.with_extension("out");
        let opts = Options { dpi: 150, terms_file: Some(terms.clone()), ..Options::default() };
        anonymize(&dir, &out, &opts).await.unwrap();
        let upd = Options { update: true, ..opts.clone() };
        let again = anonymize(&dir, &out, &upd).await.unwrap();
        assert!(again.docs.iter().all(|d| d.unchanged), "{again:?}");
        // The fake that stands for Jane Doe in a.pdf's copy is now a real name of b.pdf.
        let mapping: Vec<serde_json::Value> =
            serde_json::from_str(&std::fs::read_to_string(out.join(replace::STATE_DIR).join("mapping.json")).unwrap())
                .unwrap();
        let alias = mapping.iter().find(|m| m["real"] == "Jane Doe").unwrap()["fake"].as_str().unwrap().to_string();
        write_terms(&format!(r#", {{"text": "{alias}", "type": "person"}}"#));
        let third = anonymize(&dir, &out, &upd).await.unwrap();
        assert!(!third.docs[0].unchanged && third.docs[0].verified == Some(true), "{third:?}");
        let key = std::fs::read_to_string(out.join("doc-0001.pdf.answers.json")).unwrap();
        for w in alias.split(' ') {
            assert!(!key.contains(w), "{w} of {alias} is still a fake in {key}");
        }
    }

    /// A JPEG with the metadata a camera or editor writes: EXIF Artist and Copyright (with an
    /// email) in APP1, and a comment with an SSN.
    pub(crate) fn jpeg_with_metadata(jpeg: &[u8]) -> Vec<u8> {
        let seg = |marker: u8, body: &[u8]| {
            let mut v = vec![0xff, marker];
            v.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
            v.extend_from_slice(body);
            v
        };
        // A big-endian TIFF with one IFD of two ASCII entries.
        let (artist, copyright) = (b"Jane Q Doe\0".to_vec(), b"Copyright Jane Q Doe jane.doe@example.org\0".to_vec());
        let mut tiff = b"MM\0*\0\0\0\x08".to_vec();
        tiff.extend_from_slice(&2u16.to_be_bytes());
        let data_at = 8 + 2 + 2 * 12 + 4;
        for (tag, value, at) in [(0x013bu16, &artist, data_at), (0x8298u16, &copyright, data_at + artist.len())] {
            tiff.extend_from_slice(&tag.to_be_bytes());
            tiff.extend_from_slice(&2u16.to_be_bytes());
            tiff.extend_from_slice(&(value.len() as u32).to_be_bytes());
            tiff.extend_from_slice(&(at as u32).to_be_bytes());
        }
        tiff.extend_from_slice(&0u32.to_be_bytes());
        tiff.extend_from_slice(&artist);
        tiff.extend_from_slice(&copyright);
        let mut exif = b"Exif\0\0".to_vec();
        exif.extend_from_slice(&tiff);
        let mut out = jpeg[..2].to_vec();
        out.extend(seg(0xe1, &exif));
        out.extend(seg(0xfe, b"owner SSN 123-45-6789"));
        out.extend(seg(0xe2, b"ICC_PROFILE\0\x01\x01desc Jane Q Doe SSN 223-45-6789"));
        out.extend_from_slice(&jpeg[2..]);
        out.extend_from_slice(b"TRAILER Jane Q Doe 323-45-6789");
        out
    }

    /// A digital page with a photo whose JPEG carries a name, an email and an SSN in its metadata:
    /// the text route keeps the image but not its metadata, and the copy holds none of them.
    #[tokio::test]
    async fn a_jpegs_metadata_is_removed_on_the_text_route() {
        if !have_engines() {
            return;
        }
        let dir = crate::eval::dataset::tempdir("exif");
        let photo = dir.with_extension("photo.jpg");
        let js = dir.with_extension("photo.js");
        let path = |p: &Path| serde_json::to_string(&p.to_string_lossy()).unwrap();
        let src = dir.with_extension("src.pdf");
        make_pdf(
            &src,
            &[("[0, 0, 200, 100]", 0, "0.8 g 0 0 200 100 re f 0 g BT /F1 20 Tf 20 40 Td (Photo) Tj ET\n")],
            None,
        );
        std::fs::write(
            &js,
            format!(
                "Document.openDocument({}).loadPage(0).toPixmap(Matrix.identity, ColorSpace.DeviceRGB, false).saveAsJPEG({}, 80);",
                path(&src),
                path(&photo)
            ),
        )
        .unwrap();
        let r = std::process::Command::new(crate::eval::stext::mutool_cmd()).arg("run").arg(&js).output().unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let tagged = dir.with_extension("tagged.jpg");
        std::fs::write(&tagged, jpeg_with_metadata(&std::fs::read(&photo).unwrap())).unwrap();
        let script = format!(
            r#"var doc = new PDFDocument();
var font = doc.addSimpleFont(new Font("Helvetica"), "Latin");
var image = doc.addImage(new Image({}));
var res = doc.addObject({{ Font: {{ F1: font }}, XObject: {{ Im0: image }} }});
var c = "BT /F1 12 Tf 72 700 Td (Monthly statement of activity for the period shown below.) Tj ET\nBT /F1 12 Tf 72 680 Td (Thank you for banking with us.) Tj ET\nq 100 0 0 50 72 560 cm /Im0 Do Q\n";
doc.insertPage(-1, doc.addPage([0, 0, 612, 792], 0, res, c));
doc.save({}, "");
"#,
            path(&tagged),
            path(&dir.join("photo.pdf"))
        );
        std::fs::write(&js, script).unwrap();
        let r = std::process::Command::new(crate::eval::stext::mutool_cmd()).arg("run").arg(&js).output().unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let original = std::fs::read(dir.join("photo.pdf")).unwrap();
        assert!(original.windows(10).any(|w| w == b"Jane Q Doe"), "the metadata is in the original");
        let terms = dir.with_extension("terms.json");
        std::fs::write(&terms, r#"{"terms": [{"text": "Jane Doe", "type": "person"}]}"#).unwrap();
        let out = dir.with_extension("out");
        let report =
            anonymize(&dir, &out, &Options { dpi: 150, terms_file: Some(terms), ..Options::default() }).await.unwrap();
        assert_eq!(
            (report.docs[0].route.as_deref(), report.docs[0].verified),
            (Some("text"), Some(true)),
            "{report:?}"
        );
        let copy = std::fs::read(out.join("doc-0001.pdf")).unwrap();
        for gone in [
            &b"Jane Q Doe"[..],
            b"jane.doe@example.org",
            b"123-45-6789",
            b"223-45-6789",
            b"323-45-6789",
            b"Exif",
            b"ICC_PROFILE",
            b"TRAILER",
        ] {
            assert!(!copy.windows(gone.len()).any(|w| w == gone), "{} in the copy", String::from_utf8_lossy(gone));
        }
        assert!(copy.windows(4).any(|w| w == b"JFIF"), "the image itself stays");
        assert_no_leak(&report, &out, &["Jane", "Doe", "123-45-6789"]).await;
    }

    /// An inline JPEG in a content stream (BI ... ID ... EI) with a comment cannot be cleaned by
    /// the text edit: the document goes through OCR and no copy holds the comment.
    #[tokio::test]
    async fn an_inline_jpeg_with_metadata_goes_through_ocr() {
        if !have_engines() {
            return;
        }
        let dir = crate::eval::dataset::tempdir("inline");
        let src = dir.with_extension("src.pdf");
        make_pdf(&src, &[("[0, 0, 40, 20]", 0, "0.5 g 0 0 40 20 re f\n")], None);
        let photo = dir.with_extension("photo.jpg");
        let js = dir.with_extension("photo.js");
        let path = |p: &Path| serde_json::to_string(&p.to_string_lossy()).unwrap();
        std::fs::write(
            &js,
            format!(
                "Document.openDocument({}).loadPage(0).toPixmap(Matrix.identity, ColorSpace.DeviceRGB, false).saveAsJPEG({}, 80);",
                path(&src),
                path(&photo)
            ),
        )
        .unwrap();
        let r = std::process::Command::new(crate::eval::stext::mutool_cmd()).arg("run").arg(&js).output().unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let plain = std::fs::read(&photo).unwrap();
        let (w, h) = jpeg_size(&plain).unwrap();
        let mut jpeg = plain[..2].to_vec();
        jpeg.extend_from_slice(&[0xff, 0xfe, 0x00, 0x17]);
        jpeg.extend_from_slice(b"inline SSN 523-45-6789");
        jpeg.extend_from_slice(&plain[2..]);
        let mut content = b"BT /F1 12 Tf 72 700 Td (Monthly statement of activity for the period.) Tj ET\n".to_vec();
        content.extend_from_slice(
            format!("q 100 0 0 50 72 400 cm BI /W {w} /H {h} /CS /RGB /BPC 8 /F /DCT ID ").as_bytes(),
        );
        content.extend_from_slice(&jpeg);
        content.extend_from_slice(b"\nEI Q\n");
        let objs: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
            [format!("<< /Length {} >>\nstream\n", content.len()).into_bytes(), content.clone(), b"\nendstream".to_vec()].concat(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            pdf.extend_from_slice(o);
            pdf.extend_from_slice(b"\nendobj\n");
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offs {
            pdf.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes(),
        );
        std::fs::write(dir.join("inline.pdf"), &pdf).unwrap();
        let out = dir.with_extension("out");
        let report = anonymize(&dir, &out, &Options { dpi: 150, ..Options::default() }).await.unwrap();
        assert_eq!(
            (report.docs[0].route.as_deref(), report.docs[0].verified),
            (Some("scan"), Some(true)),
            "{report:?}"
        );
        let copy = std::fs::read(out.join("doc-0001.pdf")).unwrap();
        assert!(!copy.windows(11).any(|w| w == b"523-45-6789"));
    }

    /// Three places a term hid in a text-route copy: a private key of the page or of an image
    /// (a name, `/Jane#20Q#20Doe`), bytes inside a JPEG's JFIF and Adobe headers, and an image
    /// whose text is only readable at its own resolution, drawn tiny on the page.
    #[tokio::test]
    async fn names_jpeg_headers_and_tiny_images_hold_no_term() {
        if !have_engines() {
            return;
        }
        let dir = crate::eval::dataset::tempdir("hidden");
        let path = |p: &Path| serde_json::to_string(&p.to_string_lossy()).unwrap();
        let mutool = |script: String| {
            let js = dir.with_extension("hidden.js");
            std::fs::write(&js, script).unwrap();
            let r = std::process::Command::new(crate::eval::stext::mutool_cmd()).arg("run").arg(&js).output().unwrap();
            assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        };
        // A plain JPEG, then one with text appended inside its JFIF and Adobe segments.
        let src = dir.with_extension("src.pdf");
        make_pdf(&src, &[("[0, 0, 60, 30]", 0, "0.8 g 0 0 60 30 re f\n")], None);
        let photo = dir.with_extension("photo.jpg");
        mutool(format!(
            "Document.openDocument({}).loadPage(0).toPixmap(Matrix.identity, ColorSpace.DeviceRGB, false).saveAsJPEG({}, 80);",
            path(&src),
            path(&photo)
        ));
        let plain = std::fs::read(&photo).unwrap();
        let seg = |marker: u8, body: &[u8]| {
            let mut v = vec![0xff, marker];
            v.extend_from_slice(&((body.len() + 2) as u16).to_be_bytes());
            v.extend_from_slice(body);
            v
        };
        let mut jpeg = plain[..2].to_vec();
        jpeg.extend(seg(0xe0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0 Jane Q Doe"));
        jpeg.extend(seg(0xee, b"Adobe\0d\0\0\0\0\x01 Doe Jane"));
        jpeg.extend_from_slice(&plain[2..]);
        let tagged = dir.with_extension("tagged.jpg");
        std::fs::write(&tagged, &jpeg).unwrap();
        // The term written in a wide, low image (600 x 60 pixels) drawn 40 x 4 points.
        let banner = dir.with_extension("banner.pdf");
        make_pdf(&banner, &[("[0, 0, 600, 60]", 0, "BT /F1 40 Tf 10 15 Td (Jane Q Doe) Tj ET\n")], None);
        let banner_png = dir.with_extension("banner");
        let r = std::process::Command::new("pdftoppm")
            .args(["-r", "72", "-png", "-singlefile"])
            .arg(&banner)
            .arg(&banner_png)
            .output()
            .unwrap();
        assert!(r.status.success());
        let body = "BT /F1 12 Tf 72 700 Td (Monthly statement of activity for the period shown below.) Tj ET\n";
        mutool(format!(
            r#"var doc = new PDFDocument();
var font = doc.addSimpleFont(new Font("Helvetica"), "Latin");
var image = doc.addImage(new Image({}));
image.put("Owner", doc.newName("Jane Q Doe"));
var res = doc.addObject({{ Font: {{ F1: font }}, XObject: {{ Im0: image }} }});
var page = doc.addPage([0, 0, 612, 792], 0, res, {} + "q 60 0 0 30 72 400 cm /Im0 Do Q\n");
page.put("XOwner", doc.newName("Jane Q Doe SSN 123-45-6789"));
doc.insertPage(-1, page);
doc.save({}, "");
var doc2 = new PDFDocument();
var font2 = doc2.addSimpleFont(new Font("Helvetica"), "Latin");
var tiny = doc2.addImage(new Image({}));
var res2 = doc2.addObject({{ Font: {{ F1: font2 }}, XObject: {{ Im0: tiny }} }});
doc2.insertPage(-1, doc2.addPage([0, 0, 612, 792], 0, res2, {} + "q 40 0 0 4 72 488 cm /Im0 Do Q\n"));
doc2.save({}, "");
"#,
            path(&tagged),
            serde_json::to_string(body).unwrap(),
            path(&dir.join("a.pdf")),
            path(&PathBuf::from(format!("{}.png", banner_png.display()))),
            serde_json::to_string(body).unwrap(),
            path(&dir.join("b.pdf")),
        ));
        for name in ["a.pdf", "b.pdf"] {
            let raw = std::fs::read(dir.join(name)).unwrap();
            assert!(!String::from_utf8_lossy(&raw).contains("Statement"), "fixture sanity");
        }
        let out = dir.with_extension("out");
        let opts = Options { dpi: 150, terms: vec!["Jane Q Doe".into()], ..Options::default() };
        let report = anonymize(&dir, &out, &opts).await.unwrap();
        let routes: Vec<_> = report.docs.iter().map(|d| (d.route.as_deref(), d.verified)).collect();
        assert_eq!(routes, [(Some("text"), Some(true)), (Some("scan"), Some(true))], "{report:?}");
        let a = std::fs::read(out.join("doc-0001.pdf")).unwrap();
        for gone in [&b"Jane#20Q"[..], b"Owner", b" Doe Jane", b"Jane Q Doe", b"123-45-6789"] {
            assert!(!a.windows(gone.len()).any(|w| w == gone), "{} in the copy", String::from_utf8_lossy(gone));
        }
        // The scan copy's own images hold no readable term either.
        let imgs = dir.with_extension("imgs");
        std::fs::create_dir_all(&imgs).unwrap();
        let r = std::process::Command::new("pdfimages")
            .args(["-png"])
            .arg(out.join("doc-0002.pdf"))
            .arg(imgs.join("i"))
            .output()
            .unwrap();
        assert!(r.status.success());
        for e in std::fs::read_dir(&imgs).unwrap().flatten() {
            let words = page_words(&e.path()).await.unwrap();
            assert!(
                !words.iter().any(|w| w.text.contains("Doe")),
                "{:?}",
                words.iter().map(|w| &w.text).collect::<Vec<_>>()
            );
        }
        assert_no_leak(&report, &out, &["Jane", "Doe", "123-45-6789"]).await;
    }

    /// A JPEG stream the edit cannot read does not stop the document: it goes through OCR.
    #[tokio::test]
    async fn an_unreadable_jpeg_sends_the_document_through_ocr() {
        if !have_engines() {
            return;
        }
        let dir = crate::eval::dataset::tempdir("badjpeg");
        let src = dir.with_extension("src.pdf");
        make_pdf(&src, &[("[0, 0, 60, 30]", 0, "0.8 g 0 0 60 30 re f\n")], None);
        let photo = dir.with_extension("photo.jpg");
        let js = dir.with_extension("bad.js");
        let path = |p: &Path| serde_json::to_string(&p.to_string_lossy()).unwrap();
        std::fs::write(
            &js,
            format!(
                r#"Document.openDocument({}).loadPage(0).toPixmap(Matrix.identity, ColorSpace.DeviceRGB, false).saveAsJPEG({}, 80);
var doc = new PDFDocument();
var font = doc.addSimpleFont(new Font("Helvetica"), "Latin");
var image = doc.addImage(new Image({}));
var junk = new Buffer(); for (var i = 0; i < 64; i++) junk.writeByte(65 + i % 26);
image.writeRawStream(junk);
var res = doc.addObject({{ Font: {{ F1: font }}, XObject: {{ Im0: image }} }});
doc.insertPage(-1, doc.addPage([0, 0, 612, 792], 0, res, "BT /F1 12 Tf 72 700 Td (Statement for Jane Doe) Tj ET\nq 60 0 0 30 72 400 cm /Im0 Do Q\n"));
doc.save({}, "");
"#,
                path(&src),
                path(&photo),
                path(&photo),
                path(&dir.join("bad.pdf"))
            ),
        )
        .unwrap();
        let r = std::process::Command::new(crate::eval::stext::mutool_cmd()).arg("run").arg(&js).output().unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let out = dir.with_extension("out");
        let opts = Options { dpi: 150, terms: vec!["Jane Doe".into()], ..Options::default() };
        let report = anonymize(&dir, &out, &opts).await.unwrap();
        assert_eq!(
            (report.docs[0].route.as_deref(), report.docs[0].verified),
            (Some("scan"), Some(true)),
            "{report:?}"
        );
        assert_no_leak(&report, &out, &["Jane", "Doe"]).await;
    }

    #[test]
    fn works_on_half_the_cores_by_default() {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        assert_eq!(concurrency(0), (cores / 2).max(1));
        assert_eq!(concurrency(1), 1);
        assert_eq!(concurrency(10_000), cores);
    }

    #[tokio::test]
    async fn an_invisible_ocr_layer_over_a_scan_goes_through_ocr() {
        if !have_engines() {
            return;
        }
        // A scan with Tesseract's invisible text layer, as scanning software makes them.
        let dir = crate::eval::dataset::tempdir("ocrlayer");
        let src = dir.with_extension("src.pdf");
        make_pdf(
            &src,
            &[(LETTER, 0, &(line(700, "Statement for Jane Doe") + &line(660, "Phone 415 555 2671 thanks")))],
            None,
        );
        let img = dir.with_extension("page");
        let r = std::process::Command::new("pdftoppm")
            .args(["-r", "150", "-png", "-singlefile"])
            .arg(&src)
            .arg(&img)
            .output()
            .unwrap();
        assert!(r.status.success());
        let r = std::process::Command::new("tesseract")
            .arg(format!("{}.png", img.display()))
            .arg(dir.join("scan"))
            .arg("pdf")
            .output()
            .unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let terms = dir.with_extension("terms.json");
        std::fs::write(&terms, r#"{"terms": [{"text": "Jane Doe", "type": "person"}]}"#).unwrap();
        let out = dir.with_extension("out");
        let report =
            anonymize(&dir, &out, &Options { dpi: 150, terms_file: Some(terms), ..Options::default() }).await.unwrap();
        assert_eq!(report.docs[0].route.as_deref(), Some("scan"), "{report:?}");
        assert_no_leak(&report, &out, &["Jane", "Doe", "2671"]).await;
    }

    /// A digital page whose name is also printed inside a small image: the text-layer edit cannot
    /// reach the pixels, the check sees the name by OCR, and the page is redone through OCR.
    #[tokio::test]
    async fn a_name_inside_an_image_sends_the_page_through_ocr() {
        if !have_engines() {
            return;
        }
        let dir = crate::eval::dataset::tempdir("inimage");
        let stamp = dir.with_extension("stamp.pdf");
        make_pdf(&stamp, &[("[0, 0, 300, 60]", 0, "BT /F1 20 Tf 10 20 Td (Approved by Jane Doe) Tj ET\n")], None);
        let img = dir.with_extension("stamp");
        let r = std::process::Command::new("pdftoppm")
            .args(["-r", "150", "-png", "-singlefile"])
            .arg(&stamp)
            .arg(&img)
            .output()
            .unwrap();
        assert!(r.status.success());
        let script = format!(
            r#"var doc = new PDFDocument();
var font = doc.addSimpleFont(new Font("Helvetica"), "Latin");
var image = doc.addImage(new Image({}));
var res = doc.addObject({{ Font: {{ F1: font }}, XObject: {{ Im0: image }} }});
var c = "BT /F1 14 Tf 72 700 Td (Statement for Jane Doe) Tj ET\nBT /F1 14 Tf 72 670 Td (Invoice total 1234.56) Tj ET\nBT /F1 14 Tf 72 640 Td (Reference ) Tj [(41555) -140 (52671)] TJ ET\nq 200 0 0 40 72 560 cm /Im0 Do Q\n";
doc.insertPage(-1, doc.addPage([0, 0, 612, 792], 0, res, c));
doc.save({}, "");
"#,
            serde_json::to_string(&format!("{}.png", img.display())).unwrap(),
            serde_json::to_string(&dir.join("stamped.pdf").to_string_lossy()).unwrap()
        );
        let js = dir.with_extension("make.js");
        std::fs::write(&js, script).unwrap();
        let r = std::process::Command::new(crate::eval::stext::mutool_cmd()).arg("run").arg(&js).output().unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        let terms = dir.with_extension("terms.json");
        std::fs::write(&terms, r#"{"terms": [{"text": "Jane Doe", "type": "person"}]}"#).unwrap();
        let out = dir.with_extension("out");
        let report =
            anonymize(&dir, &out, &Options { dpi: 150, terms_file: Some(terms), ..Options::default() }).await.unwrap();
        assert_eq!(report.docs[0].route.as_deref(), Some("scan"), "{report:?}");
        // The text layer holds the number as one word, OCR reads it as two ("41555 52671"): the
        // redo by OCR still replaces it, with the fake the text layer's reading got.
        assert_no_leak(&report, &out, &["Jane", "Doe", "4155552671", "52671"]).await;
    }

    /// A PNG from 8-bit grey pixels: with a 256-entry grey palette (colour type 3), or grey and
    /// Adam7-interlaced.
    fn grey_png(w: usize, h: usize, px: &[u8], palette: bool) -> Vec<u8> {
        use std::io::Write;
        let chunk = |kind: &[u8], body: &[u8]| {
            let mut crc = flate2::Crc::new();
            crc.update(kind);
            crc.update(body);
            let mut c = (body.len() as u32).to_be_bytes().to_vec();
            c.extend_from_slice(kind);
            c.extend_from_slice(body);
            c.extend_from_slice(&crc.sum().to_be_bytes());
            c
        };
        let mut raw = Vec::new();
        let passes: &[(usize, usize, usize, usize)] = if palette {
            &[(0, 0, 1, 1)]
        } else {
            &[(0, 0, 8, 8), (4, 0, 8, 8), (0, 4, 4, 8), (2, 0, 4, 4), (0, 2, 2, 4), (1, 0, 2, 2), (0, 1, 1, 2)]
        };
        for &(x0, y0, dx, dy) in passes {
            if x0 >= w || y0 >= h {
                continue;
            }
            for y in (y0..h).step_by(dy) {
                raw.push(0);
                raw.extend((x0..w).step_by(dx).map(|x| px[y * w + x]));
            }
        }
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&raw).unwrap();
        let mut ihdr = (w as u32).to_be_bytes().to_vec();
        ihdr.extend_from_slice(&(h as u32).to_be_bytes());
        ihdr.extend_from_slice(&[8, if palette { 3 } else { 0 }, 0, 0, u8::from(!palette)]);
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        png.extend(chunk(b"IHDR", &ihdr));
        if palette {
            let plte: Vec<u8> = (0..=255u8).flat_map(|g| [g, g, g]).collect();
            png.extend(chunk(b"PLTE", &plte));
        }
        png.extend(chunk(b"IDAT", &z.finish().unwrap()));
        png.extend(chunk(b"IEND", &[]));
        png
    }

    /// Images the PDF writer cannot embed as they are (transparency, a palette, interlacing, a
    /// CMYK JPEG) are decoded and written again instead of refused.
    #[tokio::test]
    async fn images_with_transparency_a_palette_interlacing_or_cmyk_are_read() {
        if !have_engines() {
            return;
        }
        let dir = crate::eval::dataset::tempdir("images");
        let src = dir.with_extension("src.pdf");
        let card = "BT /F1 24 Tf 20 100 Td (Statement for Jane Doe) Tj ET\nBT /F1 24 Tf 20 50 Td (Call 415 555 2671 today) Tj ET\n";
        make_pdf(&src, &[("[0, 0, 500, 150]", 0, card)], None);
        let js = dir.with_extension("img.js");
        let path = |p: PathBuf| serde_json::to_string(&p.to_string_lossy()).unwrap();
        let grey = dir.with_extension("pgm");
        std::fs::write(
            &js,
            format!(
                "var page = Document.openDocument({}).loadPage(0); var m = Matrix.scale(3, 3);\n\
                 page.toPixmap(m, ColorSpace.DeviceRGB, true).saveAsPNG({});\n\
                 page.toPixmap(m, ColorSpace.DeviceCMYK, false).saveAsJPEG({}, 90);\n\
                 page.toPixmap(m, ColorSpace.DeviceGray, false).saveAsPNM({});\n",
                path(src.clone()),
                path(dir.join("alpha.png")),
                path(dir.join("cmyk.jpg")),
                path(grey.clone())
            ),
        )
        .unwrap();
        let r = std::process::Command::new(crate::eval::stext::mutool_cmd()).arg("run").arg(&js).output().unwrap();
        assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stderr));
        // P5 <w> <h> 255 <pixels>
        let pgm = std::fs::read(&grey).unwrap();
        let head: Vec<String> =
            String::from_utf8_lossy(&pgm[..20]).split_whitespace().take(4).map(str::to_string).collect();
        let (w, h): (usize, usize) = (head[1].parse().unwrap(), head[2].parse().unwrap());
        let px = &pgm[pgm.len() - w * h..];
        std::fs::write(dir.join("palette.png"), grey_png(w, h, px, true)).unwrap();
        std::fs::write(dir.join("interlaced.png"), grey_png(w, h, px, false)).unwrap();
        for (name, why) in [("alpha.png", "transparency"), ("palette.png", "palette"), ("interlaced.png", "interlaced")]
        {
            let data = std::fs::read(dir.join(name)).unwrap();
            assert!(png_image(&data).is_err(), "{name}: the PDF writer cannot embed a PNG with {why} as it is");
        }
        assert!(jpeg_size(&std::fs::read(dir.join("cmyk.jpg")).unwrap()).is_none(), "a CMYK JPEG");
        let terms = dir.with_extension("terms.json");
        std::fs::write(&terms, r#"{"terms": [{"text": "Jane Doe", "type": "person"}]}"#).unwrap();
        let out = dir.with_extension("out");
        let report =
            anonymize(&dir, &out, &Options { dpi: 150, terms_file: Some(terms), ..Options::default() }).await.unwrap();
        assert_eq!(report.docs.len(), 4, "{report:?}");
        for d in &report.docs {
            assert_eq!((d.route.as_deref(), d.verified), (Some("scan"), Some(true)), "{d:?}");
            assert!(d.redactions.contains_key("person") && d.redactions.contains_key("phone"), "{d:?}");
        }
        assert_no_leak(&report, &out, &["Jane", "Doe", "2671"]).await;
    }

    /// Short and lowercase name parts, false positives, neutral names, update and clean failure.
    #[tokio::test]
    async fn names_numbers_and_file_names_end_to_end() {
        if !have_engines() {
            return;
        }
        let page = line(720, "Account holder: WU, JANE")
            + &line(690, "Dear Mr. Wu, thank you.")
            + &line(660, "Total price 99.00 for Ms. Price")
            + &line(630, "Activity 20240115 Plan year 401000")
            + &line(600, "Loan amount: 250000.00");
        let docs = vec![("jane-wu-statement.pdf", vec![(LETTER, 0, page)], None)];
        let terms = r#"{"terms": [{"text": "Jane Wu", "type": "person"}, {"text": "Jane Price", "type": "person"}]}"#;
        let (report, out) = replace_run(&docs, terms).await;
        assert_no_leak(&report, &out, &["Jane", "Wu"]).await;
        let d = &report.docs[0];
        assert_eq!((d.id.as_str(), d.output.as_deref()), ("doc-0001", Some("doc-0001.pdf")), "{report:?}");
        let text = everything(&out.join("doc-0001.pdf")).await;
        for kept in ["price", "20240115", "401000", "250000.00", "99.00"] {
            assert!(has_word(&text, kept), "{kept} was changed");
        }
        assert!(!text.contains("Ms. Price"), "the capitalised surname is replaced");
        // No original file name anywhere a tool or a viewer would show.
        let json = serde_json::to_string(&report).unwrap();
        let manifest = std::fs::read_to_string(out.join(".puffinparse-redactions.json")).unwrap();
        for t in [&json, &manifest] {
            assert!(!t.to_lowercase().contains("jane") && !t.contains("statement.pdf"), "{t}");
        }
        assert!(std::fs::read_dir(&out).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().contains("jane")));
        // The table of original names is private.
        let docs_file = out.join(replace::STATE_DIR).join(DOCUMENTS_FILE);
        assert!(std::fs::read_to_string(&docs_file).unwrap().contains("jane-wu-statement.pdf"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&out.join(replace::STATE_DIR)), 0o700);
            assert_eq!(mode(&docs_file), 0o600);
        }
        // Update keeps the neutral id and the fakes.
        let key = std::fs::read_to_string(out.join("doc-0001.pdf.answers.json")).unwrap();
        let src = std::fs::canonicalize(report.output.clone()).unwrap();
        let dataset = std::fs::read_to_string(&docs_file).unwrap();
        assert!(dataset.contains("doc-0001"));
        let terms_path = out.with_extension("terms.json");
        let ds_dir = out.with_extension("");
        let again = anonymize(
            &ds_dir,
            &src,
            &Options { dpi: 150, terms_file: Some(terms_path.clone()), update: true, ..Options::default() },
        )
        .await
        .unwrap();
        assert_eq!(again.docs[0].id, "doc-0001");
        assert_eq!(std::fs::read_to_string(out.join("doc-0001.pdf.answers.json")).unwrap(), key, "same fakes");
        // Nothing changed: the verified copy is kept as it was, with its figures.
        assert!(again.docs[0].unchanged, "{again:?}");
        assert_eq!(
            (again.docs[0].verified, again.docs[0].route.as_deref()),
            (Some(true), report.docs[0].route.as_deref())
        );
        assert_eq!(again.docs[0].redactions, report.docs[0].redactions);
        let mapping = std::fs::read_to_string(out.join(replace::STATE_DIR).join("mapping.json")).unwrap();
        assert!(mapping.contains("jane-wu-statement.pdf"), "the kept copy's mapping rows stay");
        // A new term for the document: it is done again.
        std::fs::write(
            &terms_path,
            r#"{"terms": [{"text": "Jane Wu", "type": "person"}, {"text": "Jane Price", "type": "person"}, "Plan year"]}"#,
        )
        .unwrap();
        let third = anonymize(
            &ds_dir,
            &src,
            &Options { dpi: 150, terms_file: Some(terms_path.clone()), update: true, ..Options::default() },
        )
        .await
        .unwrap();
        assert!(!third.docs[0].unchanged && third.docs[0].verified == Some(true), "{third:?}");
        assert!(third.docs[0].redactions.contains_key("term"), "{third:?}");
    }
    /// End to end with the real engines; skipped where Tesseract or poppler is not installed.
    /// Replace mode on a real digital PDF with subset fonts: the text layer is kept, no original
    /// value is left in it, the fakes are there, and the answer key lists them.
    #[tokio::test]
    async fn replaces_values_in_a_real_pdf_keeping_its_text_layer() {
        use crate::eval::stext;
        if !have_engines() {
            return;
        }
        let dir = crate::eval::dataset::tempdir("anon-replace");
        let src = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../benchmark/datasets/parsebench/docs/text_dense_legalnotices.pdf");
        std::fs::copy(&src, dir.join("notices.pdf")).unwrap();
        let terms = dir.with_extension("terms.json");
        std::fs::write(&terms, r#"{"terms": [{"text": "Susana Martinez", "type": "person"}]}"#).unwrap();
        // The paper's phone number is also printed inside its masthead image: with phone numbers
        // among the kinds, the text-layer edit fails the check and the page is redone by OCR.
        let scan_out = dir.with_extension("scanned");
        let opts = Options { dpi: 150, terms_file: Some(terms.clone()), ..Options::default() };
        let report = anonymize(&dir, &scan_out, &opts).await.unwrap();
        assert_eq!(
            (report.docs[0].route.as_deref(), report.docs[0].verified),
            (Some("scan"), Some(true)),
            "{report:?}"
        );
        let out = dir.with_extension("replaced");
        let opts = Options { kinds: vec!["email".into()], ..opts };
        let report = anonymize(&dir, &out, &opts).await.unwrap();
        let doc = &report.docs[0];
        assert_eq!((doc.route.as_deref(), doc.verified), (Some("text"), Some(true)), "{report:?}");
        assert!(report.redactions.get("person").is_some_and(|n| *n >= 1), "{report:?}");
        assert!(report.redactions.get("email").is_some_and(|n| *n >= 1), "{report:?}");
        let scratch = dir.with_extension("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let text: String = stext::read(&out.join("doc-0001.pdf"), &scratch)
            .await
            .unwrap()
            .iter()
            .flat_map(|p| p.words.iter().map(stext::Word::text))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(text.len() > 10_000, "the copy keeps its text layer");
        assert!(!text.contains("Susana") && !text.contains("lascrucesbulletin"), "originals removed");
        let key: Vec<serde_json::Value> =
            serde_json::from_str(&std::fs::read_to_string(out.join("doc-0001.pdf.answers.json")).unwrap()).unwrap();
        assert!(!key.is_empty());
        for rule in &key {
            let fake = rule["text"].as_str().unwrap();
            assert!(text.contains(fake.split(' ').next().unwrap()), "{fake} is in the copy");
        }
        // The mapping stays private next to the copies, and a second run needs update=true.
        assert!(out.join(replace::STATE_DIR).join("mapping.json").is_file());
        assert!(anonymize(&dir, &out, &opts).await.unwrap_err().contains("update"));
        let again = anonymize(&dir, &out, &Options { update: true, ..opts.clone() }).await.unwrap();
        let key2 = std::fs::read_to_string(out.join("doc-0001.pdf.answers.json")).unwrap();
        assert_eq!(serde_json::from_str::<Vec<serde_json::Value>>(&key2).unwrap(), key, "same fakes on update");
        assert_eq!((again.docs[0].id.as_str(), again.docs[0].verified), ("doc-0001", Some(true)));
    }

    #[tokio::test]
    async fn redacts_a_real_pdf_with_local_engines() {
        let have = |cmd: &str| std::process::Command::new(cmd).arg("-v").output().is_ok();
        if !have("tesseract") || !have("pdftoppm") {
            eprintln!("skipped: tesseract or pdftoppm not installed");
            return;
        }
        let dir = crate::eval::dataset::tempdir("anon-real");
        let text = "BT /F1 28 Tf 60 700 Td (Write to jane.doe@example.com today) Tj ET \
                    BT /F1 28 Tf 60 640 Td (Invoice total 1234.56) Tj ET";
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Count 1 /Kids [3 0 R] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>".to_string(),
            format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for o in offs {
            pdf.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes(),
        );
        std::fs::write(dir.join("letter.pdf"), pdf).unwrap();
        let out = dir.with_extension("redacted");
        let opts = Options { terms: vec!["invoice total".into()], dpi: 150, mode: Mode::Redact, ..Options::default() };
        let report = anonymize(&dir, &out, &opts).await.unwrap();
        assert_eq!(report.redacted_documents, 1, "{report:?}");
        assert_eq!(report.redactions.get("email"), Some(&1), "{report:?}");
        assert_eq!(report.redactions.get("term"), Some(&2), "{report:?}");
        assert_eq!(report.docs[0].output.as_deref(), Some("doc-0001.pdf"), "copies get neutral names");
        let copy = std::fs::read(out.join("doc-0001.pdf")).unwrap();
        assert_eq!(puffinparse_server::pages::pdf_pages(&copy), Some(1));
        // The copy is image-only: re-reading it finds neither the email nor the term.
        let words = page_words(&out.join("doc-0001.pdf")).await.unwrap();
        let all: String = words.iter().map(|w| w.text.to_lowercase()).collect::<Vec<_>>().join(" ");
        assert!(!all.contains("jane.doe") && !all.contains("invoice"), "{all}");
        assert!(all.contains("today"), "{all}");
        // The boxes are in the pixels: no vector boxes, and OCR of the embedded image itself finds
        // nothing redacted.
        assert!(!String::from_utf8_lossy(&copy).contains(" re f"));
        let image = copy.windows(15).position(|w| w == b"/Subtype /Image").unwrap();
        let start = image + copy[image..].windows(7).position(|w| w == b"stream\n").unwrap() + 7;
        let end = start + copy[start..].windows(10).position(|w| w == b"\nendstream").unwrap();
        assert!(copy[start..].starts_with(&[0xff, 0xd8]), "the page image is a JPEG");
        let embedded = dir.with_extension("embedded.jpg");
        std::fs::write(&embedded, &copy[start..end]).unwrap();
        let words = page_words(&embedded).await.unwrap();
        let all: String = words.iter().map(|w| w.text.to_lowercase()).collect::<Vec<_>>().join(" ");
        assert!(!all.contains("jane.doe") && !all.contains("invoice"), "{all}");
        let manifest = std::fs::read_to_string(out.join(".puffinparse-redactions.json")).unwrap();
        assert!(!manifest.contains("jane"), "the report never repeats redacted text");
    }
}
