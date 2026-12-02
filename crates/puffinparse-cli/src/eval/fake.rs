//! Consistent fake values for `eval anonymize --mode replace`.
//!
//! Every fake is derived from a secret key and the real value (SHA-256 of key, kind and value), so
//! the same real value gets the same fake in every document of a dataset, and again on a later run
//! with the same key, while nobody without the key can tell which real value a fake stands for.
//! Fakes keep the original's shape: digits stay digits, separators and letter case stay put, card
//! numbers pass the Luhn check, IBANs their mod-97 check, SSNs use the never-issued 9xx area, US
//! phone numbers the 555-01xx fiction range, emails the reserved `example.*` domains. Names are
//! replaced word by word, so "Jane Doe", "Ms. Doe" and "DOE, JANE" all agree.
//!
//! Fakes are injective: no fake word is handed to two real words of the same list, and no fake
//! value to two real values of the same kind. A fake is never one of the real name words of the
//! run's terms, and never equal to the value it replaces (non-ASCII letters and digits become
//! ASCII ones, so a Cyrillic or CJK value always changes); when no fake of the usual kind can be
//! made (a value of kept words only, every fake of that shape taken), a generic fake of the same
//! shape stands in, still never equal to the value and never another value's fake.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

const FIRST: &[&str] = &[
    "Ada",
    "Alan",
    "Alma",
    "Amos",
    "Anya",
    "Arlo",
    "Bea",
    "Blake",
    "Carla",
    "Cecil",
    "Clara",
    "Dale",
    "Dina",
    "Edgar",
    "Elena",
    "Elias",
    "Emery",
    "Ezra",
    "Fay",
    "Felix",
    "Flora",
    "Gale",
    "Greta",
    "Hal",
    "Hazel",
    "Hugo",
    "Ida",
    "Ines",
    "Ira",
    "Ivy",
    "Jonah",
    "Joel",
    "June",
    "Kai",
    "Kira",
    "Lars",
    "Laura",
    "Leon",
    "Lena",
    "Lionel",
    "Mabel",
    "Marco",
    "Milo",
    "Mira",
    "Nell",
    "Nico",
    "Nora",
    "Olive",
    "Omar",
    "Otto",
    "Pearl",
    "Quinn",
    "Rhea",
    "Rosa",
    "Ruben",
    "Sela",
    "Silas",
    "Tess",
    "Theo",
    "Uma",
    "Vera",
    "Wade",
    "Wren",
    "Yara",
    "Zane",
    "Abigail",
    "Benedict",
    "Cordelia",
    "Desmond",
    "Evangeline",
    "Frederick",
    "Genevieve",
    "Harrison",
    "Josephine",
    "Leopold",
    "Marguerite",
    "Nathaniel",
    "Octavia",
    "Penelope",
    "Rosalind",
    "Sebastian",
    "Theodora",
    "Valentina",
    "Winifred",
];

const LAST: &[&str] = &[
    "Abbott",
    "Ames",
    "Bell",
    "Bennett",
    "Brandt",
    "Brook",
    "Carver",
    "Cole",
    "Dalton",
    "Doyle",
    "Ellis",
    "Emory",
    "Faber",
    "Finch",
    "Ford",
    "Gale",
    "Garrison",
    "Hale",
    "Hart",
    "Hayes",
    "Holt",
    "Ingram",
    "Ives",
    "Jarvis",
    "Keane",
    "Kemp",
    "Lang",
    "Lowe",
    "Lyle",
    "Marsh",
    "Mercer",
    "Moss",
    "Nash",
    "Noble",
    "Oakes",
    "Orr",
    "Pace",
    "Penn",
    "Pryor",
    "Quill",
    "Reyes",
    "Rowe",
    "Sage",
    "Shaw",
    "Sloane",
    "Stroud",
    "Tate",
    "Thorne",
    "Tull",
    "Upton",
    "Vale",
    "Voss",
    "Wade",
    "Ward",
    "Webb",
    "York",
    "Yates",
    "Zell",
    "Ashford",
    "Blackwood",
    "Callaway",
    "Davenport",
    "Eastwood",
    "Fairbanks",
    "Galloway",
    "Hollister",
    "Kingsley",
    "Lockhart",
    "Montague",
    "Northcott",
    "Pemberton",
    "Radcliffe",
    "Stanhope",
    "Thornbury",
    "Wetherby",
];

const FIRM: &[&str] = &[
    "Alder",
    "Arbor",
    "Beacon",
    "Birch",
    "Bluff",
    "Cairn",
    "Cedar",
    "Coast",
    "Crest",
    "Delta",
    "Ember",
    "Fern",
    "Fjord",
    "Garnet",
    "Glen",
    "Granite",
    "Harbor",
    "Haven",
    "Heath",
    "Juniper",
    "Keel",
    "Lark",
    "Ledger",
    "Linden",
    "Maple",
    "Meridian",
    "Mesa",
    "North",
    "Oak",
    "Orchard",
    "Pine",
    "Prairie",
    "Quarry",
    "Ridge",
    "River",
    "Sable",
    "Sierra",
    "Spruce",
    "Stone",
    "Summit",
    "Tide",
    "Timber",
    "Vista",
    "Willow",
    "Crestline",
    "Fairhaven",
    "Greystone",
    "Lakeshore",
    "Northfield",
    "Riverbend",
    "Silverleaf",
    "Westbrook",
];

const STREET: &[&str] = &[
    "Ash", "Birch", "Cedar", "Chestnut", "Cherry", "Dogwood", "Elm", "Fir", "Hawthorn", "Hickory", "Holly", "Laurel",
    "Linden", "Magnolia", "Maple", "Oak", "Pine", "Poplar", "Spruce", "Sycamore", "Walnut", "Willow", "Juniper",
    "Alder", "Aspen", "Cypress", "Hemlock", "Redwood", "Sequoia", "Tamarack",
];

const CITY: &[&str] = &[
    "Ashby",
    "Brookfield",
    "Clearwater",
    "Dunmore",
    "Easton",
    "Fairview",
    "Glenwood",
    "Hartford",
    "Ironton",
    "Kingston",
    "Lakewood",
    "Milford",
    "Newport",
    "Oakdale",
    "Pinehurst",
    "Riverton",
    "Salem",
    "Thornton",
    "Upland",
    "Vernon",
    "Weston",
    "Yorkville",
    "Ashland",
    "Bayside",
    "Cedarville",
    "Elmwood",
    "Granby",
];

/// Words kept as they are inside household, firm and address names.
const KEEP: &[&str] = &[
    "the",
    "of",
    "and",
    "&",
    "for",
    "family",
    "trust",
    "trusts",
    "revocable",
    "irrevocable",
    "living",
    "estate",
    "household",
    "foundation",
    "fund",
    "joint",
    "account",
    "llc",
    "inc",
    "inc.",
    "lp",
    "llp",
    "ltd",
    "ltd.",
    "co",
    "co.",
    "corp",
    "corp.",
    "company",
    "corporation",
    "group",
    "partners",
    "advisors",
    "advisers",
    "wealth",
    "management",
    "capital",
    "financial",
    "bank",
    "securities",
    "investments",
    "holdings",
    "associates",
    "services",
    "st",
    "st.",
    "street",
    "ave",
    "ave.",
    "avenue",
    "rd",
    "rd.",
    "road",
    "blvd",
    "blvd.",
    "boulevard",
    "dr",
    "dr.",
    "drive",
    "ln",
    "ln.",
    "lane",
    "ct",
    "ct.",
    "court",
    "way",
    "pl",
    "pl.",
    "place",
    "pkwy",
    "parkway",
    "hwy",
    "highway",
    "suite",
    "ste",
    "ste.",
    "apt",
    "apt.",
    "unit",
    "floor",
    "fl",
    "po",
    "p.o.",
    "box",
    "n",
    "s",
    "e",
    "w",
    "ne",
    "nw",
    "se",
    "sw",
    "north",
    "south",
    "east",
    "west",
    "mr",
    "mr.",
    "mrs",
    "mrs.",
    "ms",
    "ms.",
    "dr",
    "jr",
    "jr.",
    "sr",
    "sr.",
    "ii",
    "iii",
    "iv",
];

/// Titles, legal forms, street types and other words kept as they are inside names.
pub fn is_kept_word(w: &str) -> bool {
    KEEP.contains(&w.to_lowercase().as_str())
}

/// Every whitespace-separated word of `value` is letters only (punctuation around it aside):
/// an untyped term like that gets a name-like fake instead of reshaped letters.
pub fn is_alphabetic_words(value: &str) -> bool {
    let mut any = false;
    for t in value.split_whitespace() {
        let (_, core, _) = split_punct(t);
        if core.is_empty() {
            continue;
        }
        if !core.chars().all(char::is_alphabetic) {
            return false;
        }
        any = true;
    }
    any
}

/// Whether the fakes of `kind` (for this value) are made of name words.
pub fn is_name_like(kind: &str, value: &str) -> bool {
    matches!(kind, "person" | "household" | "firm") || (kind == "term" && is_alphabetic_words(value))
}

/// What a [`Faker`] has handed out, saved in the output's private state folder so a later
/// `--update` run gives every real value the same fake whatever order it meets them in.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FakerState {
    /// (list, real word lowercased, fake word).
    #[serde(default)]
    pub tokens: Vec<(String, String, String)>,
    /// (kind, real value, fake value).
    #[serde(default)]
    pub values: Vec<(String, String, String)>,
}

pub struct Faker {
    key: [u8; 32],
    /// (list, real token lowercased) to fake token, so name parts agree everywhere.
    tokens: BTreeMap<(String, String), String>,
    /// (list, fake token lowercased) to the real token it stands for: one fake per real token.
    issued: BTreeMap<(String, String), String>,
    /// (kind, real value) to fake value.
    values: BTreeMap<(String, String), String>,
    /// (kind, fake value lowercased) to the real value (lowercased) it stands for.
    issued_values: BTreeMap<(String, String), String>,
    /// Real name words of every term (lowercased): never used as a fake.
    reserved: BTreeSet<String>,
    /// Words known to be first names (the first word of a person term, or the second of
    /// "DOE, JANE"): alone, they take the first-name list, so "Jane" agrees with "Jane Doe".
    first_names: BTreeSet<String>,
}

/// A deterministic stream of pseudo-random numbers from one hash.
struct Draw {
    seed: [u8; 32],
    counter: u32,
    buf: Vec<u8>,
}

impl Draw {
    fn next(&mut self) -> u32 {
        if self.buf.len() < 4 {
            let mut h = Sha256::new();
            h.update(self.seed);
            h.update(self.counter.to_le_bytes());
            self.counter += 1;
            self.buf.extend_from_slice(&h.finalize());
        }
        let b: Vec<u8> = self.buf.drain(..4).collect();
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }
    fn below(&mut self, n: u32) -> u32 {
        self.next() % n.max(1)
    }
    fn digit(&mut self) -> char {
        char::from(b'0' + self.below(10) as u8)
    }
    fn upper(&mut self) -> char {
        char::from(b'A' + self.below(26) as u8)
    }
    fn lower(&mut self) -> char {
        char::from(b'a' + self.below(26) as u8)
    }
}

fn is_upper(s: &str) -> bool {
    s.chars().any(char::is_alphabetic) && !s.chars().any(char::is_lowercase)
}

fn match_case(fake: &str, like: &str) -> String {
    if is_upper(like) && like.chars().filter(|c| c.is_alphabetic()).count() > 1 && like.chars().any(char::is_uppercase)
    {
        fake.to_uppercase()
    } else if like.chars().next().is_some_and(char::is_lowercase) {
        fake.to_lowercase()
    } else {
        fake.to_string()
    }
}

/// Split a word into leading punctuation, core, trailing punctuation.
fn split_punct(w: &str) -> (&str, &str, &str) {
    let start = w.find(|c: char| c.is_alphanumeric()).unwrap_or(w.len());
    let end =
        w.rfind(|c: char| c.is_alphanumeric()).map_or(start, |i| i + w[i..].chars().next().map_or(1, char::len_utf8));
    (&w[..start], &w[start..end.max(start)], &w[end.max(start)..])
}

/// Letters and digits only, lowercased: how a fake is compared with the value it replaces.
fn squash(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

impl Faker {
    pub fn new(key: [u8; 32]) -> Self {
        Self {
            key,
            tokens: BTreeMap::new(),
            issued: BTreeMap::new(),
            values: BTreeMap::new(),
            issued_values: BTreeMap::new(),
            reserved: BTreeSet::new(),
            first_names: BTreeSet::new(),
        }
    }

    /// Learn the run's terms before any fake is made: their name words are never handed out as
    /// fakes, and the first names among them keep the first-name list when they appear alone.
    pub fn register_terms(&mut self, terms: &[(String, String)]) {
        for (text, kind) in terms {
            let tokens: Vec<&str> = text.split_whitespace().collect();
            let mut names = Vec::new();
            for t in &tokens {
                let (_, core, _) = split_punct(t);
                if core.is_empty() || is_kept_word(core) || core.chars().all(|c| c.is_ascii_digit()) {
                    continue;
                }
                self.reserved.insert(core.to_lowercase());
                names.push(core.to_lowercase());
            }
            let person = kind == "person" || (kind == "term" && is_alphabetic_words(text));
            if person && names.len() > 1 {
                let comma_first = tokens.first().is_some_and(|t| t.ends_with(','));
                self.first_names.insert(names[usize::from(comma_first)].clone());
            }
        }
    }

    /// What was handed out so far.
    pub fn state(&self) -> FakerState {
        FakerState {
            tokens: self.tokens.iter().map(|((l, r), f)| (l.clone(), r.clone(), f.clone())).collect(),
            values: self.values.iter().map(|((k, r), f)| (k.clone(), r.clone(), f.clone())).collect(),
        }
    }

    /// Take back an earlier run's fakes (after [`Faker::register_terms`]): a fake that has since
    /// become a real name word of the terms is dropped and drawn again.
    pub fn load_state(&mut self, state: FakerState) {
        for (list, real, fake) in state.tokens {
            if self.reserved.contains(&fake.to_lowercase()) {
                continue;
            }
            self.issued.insert((list.clone(), fake.to_lowercase()), real.clone());
            self.tokens.insert((list, real), fake);
        }
        for (kind, real, fake) in state.values {
            let tainted = fake.split(|c: char| !c.is_alphanumeric()).any(|w| self.reserved.contains(&w.to_lowercase()));
            if tainted || squash(&fake) == squash(&real) {
                continue;
            }
            self.issued_values.insert((kind.clone(), fake.to_lowercase()), real.to_lowercase());
            self.values.insert((kind, real), fake);
        }
    }

    fn draw(&self, kind: &str, value: &str, salt: u32) -> Draw {
        let mut h = Sha256::new();
        h.update(self.key);
        h.update(kind.as_bytes());
        h.update([0]);
        h.update(value.as_bytes());
        if salt > 0 {
            h.update([0]);
            h.update(salt.to_le_bytes());
        }
        Draw { seed: h.finalize().into(), counter: 0, buf: Vec::new() }
    }

    /// The fake for one real value of `kind`. Fails rather than return a fake equal to the value
    /// (or one already given to another value of the same kind).
    pub fn fake(&mut self, kind: &str, value: &str) -> Result<String, String> {
        let value = value.trim();
        let vkey = (kind.to_string(), value.to_string());
        if let Some(f) = self.values.get(&vkey) {
            return Ok(f.clone());
        }
        let names = is_name_like(kind, value);
        let mut chosen = None;
        for salt in 0..24 {
            let f = self.fake_once(kind, value, salt);
            if squash(&f) == squash(value) || f.eq_ignore_ascii_case(value) {
                if names {
                    break; // name words do not change with the salt
                }
                continue;
            }
            // Name values are injective word by word ([`Faker::token`]); other kinds as a whole.
            if !names {
                if let Some(r) = self.issued_values.get(&(kind.to_string(), f.to_lowercase())) {
                    if *r != value.to_lowercase() {
                        continue;
                    }
                }
            }
            chosen = Some(f);
            break;
        }
        // No fake of the usual kind could be made (a value of kept words only, such as "Capital
        // Group"; every email fake of that length taken; initials drawn the same): a generic fake
        // of the same shape instead, so a document never fails for want of a fake.
        let f = match chosen {
            Some(f) => f,
            None => self.fallback(kind, value),
        };
        self.issued_values.insert((kind.to_string(), f.to_lowercase()), value.to_lowercase());
        self.values.insert(vkey, f.clone());
        Ok(f)
    }

    /// Whether `f` may stand for `value`: it differs from it, is not one of the run's real name
    /// words, and was not given to another value of `kind`.
    fn usable(&self, kind: &str, value: &str, f: &str) -> bool {
        squash(f) != squash(value)
            && !f.split(|c: char| !c.is_alphanumeric()).any(|w| self.reserved.contains(&w.to_lowercase()))
            && self
                .issued_values
                .get(&(kind.to_string(), f.to_lowercase()))
                .map_or(true, |r| *r == value.to_lowercase())
    }

    /// A fake of the same shape as `value` (letters for letters, digits for digits, the rest
    /// kept; an email keeps a reserved `example` domain), never equal to it, never a real name
    /// word of the run, and never another value's fake (a number is appended if every draw is
    /// taken).
    fn fallback(&self, kind: &str, value: &str) -> String {
        let make = |salt: u32| -> String {
            match value.split_once('@').filter(|_| kind == "email") {
                Some((local, domain)) => {
                    let tld = match domain.rsplit('.').next().map(str::to_ascii_lowercase).as_deref() {
                        Some(t @ ("com" | "org" | "net")) => t.to_string(),
                        _ => "com".to_string(),
                    };
                    format!("{}@example.{tld}", self.reshape("fallback", local, salt).to_lowercase())
                }
                None => self.reshape("fallback", value, salt),
            }
        };
        let mut last = make(0);
        for salt in 0..64 {
            let f = make(salt);
            if self.usable(kind, value, &f) {
                return f;
            }
            last = f;
        }
        (2..).map(|n| format!("{last}{n}")).find(|f| self.usable(kind, value, f)).unwrap_or(last)
    }

    fn fake_once(&mut self, kind: &str, value: &str, salt: u32) -> String {
        match kind {
            "email" => self.email(value, salt),
            "phone" => self.phone(value, salt),
            "card" => self.card(value, salt),
            "iban" => self.iban(value, salt),
            "ssn" => self.ssn(value, salt),
            "date" => self.date(value, salt),
            "person" => self.words(value, Some(FIRST), LAST),
            "household" => self.words(value, None, LAST),
            "firm" => self.words(value, None, FIRM),
            "address" => self.address(value, salt),
            // An untyped term of plain words reads like a name: give it a name.
            "term" if is_alphabetic_words(value) => self.words(value, Some(FIRST), LAST),
            // id, account and other untyped terms: same shape, new characters.
            _ => self.reshape(kind, value, salt),
        }
    }

    /// Same shape: every digit replaced by an ASCII digit, every letter by an ASCII letter of the
    /// same case (letters without case become lowercase), everything else (separators, masks such
    /// as `XXXX`) kept.
    fn reshape(&self, kind: &str, value: &str, salt: u32) -> String {
        let mut d = self.draw(kind, value, salt);
        let mask = masked(value);
        let mut out = String::new();
        for attempt in 0..4 {
            out = value
                .chars()
                .map(|c| {
                    if c.is_ascii_digit() || (!c.is_ascii() && c.is_numeric()) {
                        d.digit()
                    } else if mask && (c == 'X' || c == 'x') {
                        c
                    } else if c.is_alphabetic() {
                        if c.is_uppercase() {
                            d.upper()
                        } else {
                            d.lower()
                        }
                    } else {
                        c
                    }
                })
                .collect();
            if out != value || attempt == 3 {
                break;
            }
        }
        out
    }

    fn ssn(&self, value: &str, salt: u32) -> String {
        let out = self.reshape("ssn", value, salt);
        let mut d = self.draw("ssn-group", value, salt);
        let mut chars: Vec<char> = out.chars().collect();
        let digit_at: Vec<usize> =
            chars.iter().enumerate().filter(|(_, c)| c.is_ascii_digit()).map(|(i, _)| i).collect();
        // The 900-999 area is never issued, so the fake can never be someone's real number; a
        // group of 00-49 keeps it out of the ITIN ranges (50-65, 70-88, 90-92, 94-99).
        if let Some(&i) = digit_at.first() {
            chars[i] = '9';
        }
        if digit_at.len() == 9 {
            chars[digit_at[3]] = char::from(b'0' + d.below(5) as u8);
        }
        chars.into_iter().collect()
    }

    fn card(&self, value: &str, salt: u32) -> String {
        let mut d = self.draw("card", value, salt);
        let n = value.chars().filter(char::is_ascii_digit).count();
        // 4000 00.. is a test-card prefix no issuer hands out.
        let mut ds: Vec<u32> = vec![4, 0, 0, 0];
        while ds.len() + 1 < n {
            ds.push(d.below(10));
        }
        ds.truncate(n.saturating_sub(1));
        let sum: u32 = ds
            .iter()
            .rev()
            .enumerate()
            .map(|(i, x)| {
                if i % 2 == 0 {
                    let y = x * 2;
                    if y > 9 {
                        y - 9
                    } else {
                        y
                    }
                } else {
                    *x
                }
            })
            .sum();
        ds.push((10 - sum % 10) % 10);
        let mut it = ds.into_iter();
        value
            .chars()
            .map(|c| if c.is_ascii_digit() { char::from_digit(it.next().unwrap_or(0), 10).unwrap_or('0') } else { c })
            .collect()
    }

    fn iban(&self, value: &str, salt: u32) -> String {
        // Letters and digits only: spaces, brackets and other punctuation stay where they are.
        let compact: Vec<char> = value.chars().filter(|c| c.is_alphanumeric()).collect();
        let valid = compact.len() >= 5
            && compact.iter().all(char::is_ascii_alphanumeric)
            && compact[0].is_ascii_uppercase()
            && compact[1].is_ascii_uppercase();
        if !valid {
            return self.reshape("iban", value, salt);
        }
        let mut d = self.draw("iban", value, salt);
        let country: String = compact[..2].iter().collect();
        let bban: String =
            compact[4..].iter().map(|&c| if c.is_ascii_digit() { d.digit() } else { d.upper() }).collect();
        // ISO 7064 mod 97-10 check digits.
        let rearranged = format!("{bban}{country}00");
        let mut rem: u64 = 0;
        for c in rearranged.chars() {
            let v = match c.to_digit(36) {
                Some(v) => u64::from(v),
                None => continue,
            };
            rem = if v >= 10 { (rem * 100 + v) % 97 } else { (rem * 10 + v) % 97 };
        }
        let check = 98 - rem;
        let fake = format!("{country}{check:02}{bban}");
        // Put the original grouping back.
        let mut chars = fake.chars();
        value.chars().map(|c| if c.is_alphanumeric() { chars.next().unwrap_or(c) } else { c }).collect()
    }

    fn phone(&self, value: &str, salt: u32) -> String {
        let n = value.chars().filter(char::is_ascii_digit).count();
        let mut out = self.reshape("phone", value, salt);
        let us = n == 10 || (n == 11 && value.trim_start_matches(['+', ' ', '(']).starts_with('1'));
        if us {
            // NANP fiction range: area code kept, then 555-01xx.
            let mut d = self.draw("phone-us", value, salt);
            let tail = format!("55501{}{}", d.digit(), d.digit());
            let mut digits: Vec<char> = value.chars().filter(char::is_ascii_digit).collect();
            let start = digits.len() - 7;
            for (i, c) in tail.chars().enumerate() {
                digits[start + i] = c;
            }
            let mut it = digits.into_iter();
            out = value.chars().map(|c| if c.is_ascii_digit() { it.next().unwrap_or(c) } else { c }).collect();
        }
        out
    }

    /// A list without the real name words of the run's terms.
    fn pool(&self, list: &[&'static str]) -> Vec<&'static str> {
        let p: Vec<&'static str> =
            list.iter().copied().filter(|w| !self.reserved.contains(&w.to_lowercase())).collect();
        if p.is_empty() {
            list.to_vec()
        } else {
            p
        }
    }

    fn email(&mut self, value: &str, salt: u32) -> String {
        let (_, domain) = value.split_once('@').unwrap_or((value, ""));
        let mut d = self.draw("email", value, salt);
        // The reserved example.com / .org / .net, keeping the original's top-level domain when it is one.
        let tld = match domain.rsplit('.').next().map(str::to_ascii_lowercase).as_deref() {
            Some(t @ ("com" | "org" | "net")) => t.to_string(),
            _ => "com".to_string(),
        };
        // As close as possible to the original's length: "first.last" when there is room,
        // "f.last" when there is not.
        let target = value.chars().count().saturating_sub("@example.".len() + tld.len());
        let firsts = self.pool(FIRST);
        let lasts = self.pool(LAST);
        if target >= 9 {
            let first = pick_len(&firsts, (target - 1) / 2, &mut d).to_lowercase();
            let last = pick_len(&lasts, target.saturating_sub(1 + first.len()), &mut d).to_lowercase();
            format!("{first}.{last}@example.{tld}")
        } else {
            let initial = pick_len(&firsts, 1, &mut d).chars().next().unwrap_or('a').to_ascii_lowercase();
            let last = pick_len(&lasts, target.saturating_sub(2), &mut d).to_lowercase();
            format!("{initial}.{last}@example.{tld}")
        }
    }

    fn date(&self, value: &str, salt: u32) -> String {
        // Same format, a different plausible date: keep the year's width, change month and day.
        let mut d = self.draw("date", value, salt);
        let parts: Vec<&str> = value.split(['/', '-', '.']).collect();
        let seps: Vec<char> = value.chars().filter(|c| "/-.".contains(*c)).collect();
        if parts.len() != 3 || seps.len() != 2 || !value.is_ascii() {
            return self.reshape("date", value, salt);
        }
        let (y_first, year) = if parts[0].len() == 4 { (true, parts[0]) } else { (false, parts[2]) };
        let month = 1 + d.below(12);
        let day = 1 + d.below(28);
        let fmt = |n: u32, like: &str| if like.len() == 2 { format!("{n:02}") } else { n.to_string() };
        let year = if year.len() == 4 {
            year.parse::<u32>()
                .map(|y| (y + d.below(3)).saturating_sub(1).to_string())
                .unwrap_or_else(|_| year.to_string())
        } else {
            year.to_string()
        };
        if y_first {
            format!("{year}{}{}{}{}", seps[0], fmt(month, parts[1]), seps[1], fmt(day, parts[2]))
        } else {
            // Keep whichever of month/day came first in the original's position.
            format!("{}{}{}{}{year}", fmt(month, parts[0]), seps[0], fmt(day, parts[1]), seps[1])
        }
    }

    /// Replace each name word through `list` (the first name of a person through `first`),
    /// keeping titles, suffixes, legal forms and punctuation.
    fn words(&mut self, value: &str, first: Option<&[&'static str]>, list: &[&'static str]) -> String {
        let tokens: Vec<&str> = value.split(' ').collect();
        // "DOE, JANE" is surname first.
        let comma_first = tokens.first().is_some_and(|t| t.ends_with(','));
        let is_name = |t: &str| {
            let core = split_punct(t).1;
            !core.is_empty() && !is_kept_word(core) && !core.chars().all(|c| c.is_ascii_digit())
        };
        let name_words = tokens.iter().filter(|t| is_name(t)).count();
        let mut name_index = 0;
        let mut out = Vec::new();
        for t in tokens {
            if !is_name(t) {
                out.push(t.to_string());
                continue;
            }
            let (pre, core, post) = split_punct(t);
            let use_first = match first {
                // Alone, a word known as a first name stays a first name ("Jane" of "Jane Doe").
                Some(_) if name_words == 1 => self.first_names.contains(&core.to_lowercase()),
                Some(_) if comma_first => name_index == 1,
                Some(_) => name_index == 0,
                None => false,
            };
            let l = if use_first { first.unwrap_or(list) } else { list };
            let fake = if core.chars().count() == 1 {
                // Initials stay initials: "J." -> "L.".
                let mut d = self.draw("initial", core, 0);
                d.upper().to_string()
            } else {
                self.token(core, l)
            };
            out.push(format!("{pre}{}{post}", match_case(&fake, core)));
            name_index += 1;
        }
        out.join(" ")
    }

    /// One name word through a word list, the same every time it is seen (in any letter case),
    /// and never the fake of another real word of that list.
    fn token(&mut self, word: &str, list: &[&'static str]) -> String {
        let list_id = list.first().copied().unwrap_or("").to_string();
        let lower = word.to_lowercase();
        let key = (list_id.clone(), lower.clone());
        if let Some(f) = self.tokens.get(&key) {
            return f.clone();
        }
        let mut d = self.draw(&format!("token:{list_id}"), &lower, 0);
        // The list by closeness of length (the fake fills the original's space on the page),
        // starting from a keyed choice among the closest few.
        let len = word.chars().count() as i64;
        let mut by: Vec<&str> = list.to_vec();
        by.sort_by_key(|w| (w.chars().count() as i64 - len).abs());
        let best = (by[0].chars().count() as i64 - len).abs();
        let window = by.iter().take_while(|w| (w.chars().count() as i64 - len).abs() <= best).count().clamp(1, 4);
        let start = d.below(window as u32) as usize;
        let free = |f: &Faker, cand: &str| {
            let c = cand.to_lowercase();
            c != lower && !f.reserved.contains(&c) && f.issued.get(&(list_id.clone(), c)).map_or(true, |r| *r == lower)
        };
        let mut fake = None;
        for k in 0..by.len() {
            let cand = by[(start + k) % by.len()];
            if free(self, cand) {
                fake = Some(cand.to_string());
                break;
            }
        }
        // Every word of the list is taken: number the closest one rather than share it.
        let fake = fake.unwrap_or_else(|| {
            let base = by[start];
            (2..).map(|n| format!("{base}{n}")).find(|c| free(self, c)).unwrap_or_else(|| base.to_string())
        });
        self.issued.insert((list_id, fake.to_lowercase()), lower);
        self.tokens.insert(key, fake.clone());
        fake
    }

    fn address(&mut self, value: &str, salt: u32) -> String {
        let tokens: Vec<&str> = value.split(' ').collect();
        let mut out = Vec::new();
        let mut seen_comma = false;
        for t in tokens {
            let (pre, core, post) = split_punct(t);
            let lower = core.to_lowercase();
            let fake = if core.is_empty() || KEEP.contains(&lower.as_str()) {
                core.to_string()
            } else if core.chars().any(|c| c.is_numeric()) {
                self.reshape("address-number", core, salt)
            } else if core.len() == 2 && is_upper(core) && core.is_ascii() {
                // A state or country code: keep it, it is not identifying on its own.
                core.to_string()
            } else if seen_comma {
                match_case(&self.token(core, CITY), core)
            } else {
                match_case(&self.token(core, STREET), core)
            };
            if post.contains(',') {
                seen_comma = true;
            }
            out.push(format!("{pre}{fake}{post}"));
        }
        out.join(" ")
    }
}

fn masked(value: &str) -> bool {
    value.chars().filter(|c| *c == 'X' || *c == 'x' || *c == '*').count() >= 3
}

/// A word from `list` of the same length as `len` when the list has one (else the closest),
/// chosen among the closest few, so the fake fills the original's space on the page.
fn pick_len<'a>(list: &[&'a str], len: usize, d: &mut Draw) -> &'a str {
    let mut by: Vec<&&str> = list.iter().collect();
    by.sort_by_key(|w| (w.chars().count() as i64 - len as i64).abs());
    let best = (by[0].chars().count() as i64 - len as i64).abs();
    let window = by.iter().take_while(|w| (w.chars().count() as i64 - len as i64).abs() <= best).count().clamp(1, 4);
    by[d.below(window as u32) as usize]
}

/// A new random key for a dataset's fakes.
pub fn new_key() -> [u8; 32] {
    let mut key = [0u8; 32];
    key[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    key[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    key
}

#[cfg(test)]
mod tests {
    use super::*;

    fn faker() -> Faker {
        Faker::new([7u8; 32])
    }

    fn luhn_ok(s: &str) -> bool {
        let ds: Vec<u32> = s.chars().filter_map(|c| c.to_digit(10)).collect();
        let sum: u32 = ds
            .iter()
            .rev()
            .enumerate()
            .map(|(i, d)| {
                if i % 2 == 1 {
                    let y = d * 2;
                    if y > 9 {
                        y - 9
                    } else {
                        y
                    }
                } else {
                    *d
                }
            })
            .sum();
        sum % 10 == 0
    }

    fn iban_ok(s: &str) -> bool {
        let c: String = s.chars().filter(char::is_ascii_alphanumeric).collect();
        let r = format!("{}{}", &c[4..], &c[..4]);
        let mut rem = 0u64;
        for ch in r.chars() {
            let v = u64::from(ch.to_digit(36).unwrap());
            rem = if v >= 10 { (rem * 100 + v) % 97 } else { (rem * 10 + v) % 97 };
        }
        rem == 1
    }

    #[test]
    fn fakes_are_consistent_and_keyed() {
        let mut f = faker();
        f.register_terms(&[("Jane Doe".into(), "person".into())]);
        assert_eq!(f.fake("ssn", "123-45-6789"), f.fake("ssn", "123-45-6789"));
        assert_ne!(f.fake("ssn", "123-45-6789"), Faker::new([8u8; 32]).fake("ssn", "123-45-6789"));
        // Name parts agree however the name is written.
        let full = f.fake("person", "Jane Doe").unwrap();
        let surname = f.fake("person", "Doe").unwrap();
        let upper = f.fake("person", "DOE, JANE").unwrap();
        let titled = f.fake("person", "Mr. Doe").unwrap();
        let last = full.split(' ').nth(1).unwrap().to_string();
        assert_eq!(surname, last, "{full} / {surname}");
        assert_eq!(titled, format!("Mr. {last}"));
        assert!(upper.starts_with(&format!("{},", last.to_uppercase())), "{upper} vs {full}");
        assert_eq!(f.fake("household", "Doe Family Trust").unwrap(), format!("{last} Family Trust"));
        // "Jane" alone is the first name of "Jane Doe", so it gets the same fake first name.
        let first = full.split(' ').next().unwrap();
        assert_eq!(f.fake("person", "Jane").unwrap(), first);
        // The state carries the fakes to a later run.
        let mut g = Faker::new([7u8; 32]);
        g.register_terms(&[("Jane Doe".into(), "person".into())]);
        g.load_state(f.state());
        assert_eq!(g.fake("person", "Jane Doe").unwrap(), full);
    }

    #[test]
    fn fakes_keep_the_shape_and_are_never_real() {
        let mut f = faker();
        let ssn = f.fake("ssn", "123-45-6789").unwrap();
        assert!(ssn.starts_with('9') && ssn.len() == 11 && &ssn[3..4] == "-", "{ssn}");
        let card = f.fake("card", "4111 1111 1111 1111").unwrap();
        assert!(card.starts_with("4000 ") && card.len() == 19 && luhn_ok(&card), "{card}");
        let phone = f.fake("phone", "(575) 524-8061").unwrap();
        assert!(phone.starts_with("(575) 555-01"), "{phone}");
        let intl = f.fake("phone", "+44 20 7946 0958").unwrap();
        assert_eq!(intl.len(), "+44 20 7946 0958".len());
        let email = f.fake("email", "jane.doe@acme.com").unwrap();
        assert!(email.ends_with(".com") && email.contains("@example."), "{email}");
        let acct = f.fake("account", "XXXX-XXXX-4821").unwrap();
        assert!(acct.starts_with("XXXX-XXXX-") && acct != "XXXX-XXXX-4821", "{acct}");
        let iban = f.fake("iban", "DE89 3704 0044 0532 0130 00").unwrap();
        assert!(iban.starts_with("DE") && iban.len() == "DE89 3704 0044 0532 0130 00".len(), "{iban}");
        assert!(iban_ok(&iban), "{iban}");
        let date = f.fake("date", "03/14/2024").unwrap();
        assert_eq!(date.len(), 10);
        assert_eq!(&date[2..3], "/");
        let addr = f.fake("address", "1428 Elm Street, Springfield, IL 62704").unwrap();
        assert!(
            addr.contains(" Street, ")
                && addr.contains(", IL ")
                && !addr.contains("1428")
                && !addr.contains("Springfield"),
            "{addr}"
        );
        let firm = f.fake("firm", "Acme Wealth Partners LLC").unwrap();
        assert!(firm.ends_with("Wealth Partners LLC") && !firm.starts_with("Acme"), "{firm}");
    }

    #[test]
    fn an_iban_in_brackets_keeps_them_and_never_panics() {
        let mut f = faker();
        let iban = f.fake("iban", "(DE89 3704 0044 0532 0130 00)").unwrap();
        assert!(iban.starts_with("(DE") && iban.ends_with(')'), "{iban}");
        assert_eq!(iban.len(), "(DE89 3704 0044 0532 0130 00)".len());
        assert!(iban_ok(&iban), "{iban}");
        // Not a valid IBAN shape (no country letters, non-ASCII): reshaped, never a panic.
        for odd in ["12AB 3456 7890 12", "DÉ89 3704 0044 0532 0130 00", "DE-89/37"] {
            let fake = f.fake("iban", odd).unwrap();
            assert_ne!(fake, odd);
        }
    }

    #[test]
    fn ssn_fakes_are_outside_the_itin_groups() {
        let mut f = faker();
        for i in 0..200 {
            let real = format!("{:03}-{:02}-{:04}", 100 + i, i % 100, 1000 + i * 7);
            let fake = f.fake("ssn", &real).unwrap();
            let group: u32 = fake[4..6].parse().unwrap();
            assert!(fake.starts_with('9') && group < 50, "{real} -> {fake}");
        }
        let plain = f.fake("ssn", "123456789").unwrap();
        assert!(plain.starts_with('9') && plain[3..5].parse::<u32>().unwrap() < 50, "{plain}");
    }

    #[test]
    fn non_ascii_values_always_change() {
        let mut f = faker();
        f.register_terms(&[("Иван Петров".into(), "person".into()), ("王伟".into(), "person".into())]);
        for (kind, real) in [
            ("person", "Иван Петров"),
            ("person", "王伟"),
            ("term", "Петров"),
            ("account", "АБ-١٢٣٤٥٦٧"),
            ("term", "ДОГОВОР 12"),
        ] {
            let fake = f.fake(kind, real).unwrap();
            assert!(fake.is_ascii() && squash(&fake) != squash(real), "{kind} {real} -> {fake}");
        }
        // An untyped term of plain words gets a name, not reshaped letters.
        let t = f.fake("term", "Acme").unwrap();
        assert!(LAST.contains(&t.as_str()) || FIRST.contains(&t.as_str()), "{t}");
        // A value made only of kept words gets a generic fake of the same shape, never itself.
        let trust = f.fake("household", "Family Trust").unwrap();
        assert!(squash(&trust) != squash("Family Trust") && trust.len() == "Family Trust".len(), "{trust}");
    }

    #[test]
    fn fakes_are_injective_and_never_a_real_name() {
        let mut f = faker();
        let surnames = ["Smith", "Lewis", "Jones", "Brown", "Clark", "Allen", "Young"];
        let terms: Vec<(String, String)> =
            surnames.iter().map(|s| (format!("Jane {s}"), "person".to_string())).collect();
        f.register_terms(&terms);
        let fakes: BTreeSet<String> = surnames.iter().map(|s| f.fake("person", s).unwrap()).collect();
        assert_eq!(fakes.len(), surnames.len(), "{fakes:?}");
        // Many more surnames than the list holds: still no two share a fake.
        let mut g = faker();
        let many: BTreeSet<String> = (0..300).map(|i| g.fake("household", &format!("Name{i:03}x")).unwrap()).collect();
        assert_eq!(many.len(), 300);
        // A real term word is never used as a fake, even where the list holds it.
        let mut h = faker();
        h.register_terms(&[("Laura Orr".into(), "person".into()), ("Ada Moss".into(), "person".into())]);
        for real in ["Jane Doe", "John Roe", "Amy Wu", "Wu"] {
            let fake = h.fake("person", real).unwrap();
            for w in fake.split(' ') {
                assert!(!["laura", "orr", "ada", "moss"].contains(&w.to_lowercase().as_str()), "{fake}");
            }
        }
        // Accounts too: two different numbers never share a fake.
        let a: BTreeSet<String> = (0..500).map(|i| h.fake("account", &format!("{:06}", i % 100)).unwrap()).collect();
        assert_eq!(a.len(), 100);
    }

    /// Values no fake of the usual kind can be made for still get one: kept words only, initials
    /// drawn the same, more emails of one length than the name lists can spell.
    #[test]
    fn every_value_gets_a_fake() {
        let mut f = faker();
        f.register_terms(&[("Capital Group".into(), "firm".into()), ("Jane Doe".into(), "person".into())]);
        let mut seen: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut values: Vec<(&str, String)> = vec![
            ("firm", "Capital Group".into()),
            ("firm", "The Advisors Group".into()),
            ("household", "Family Trust".into()),
            ("address", "North Ave".into()),
            ("address", "PO Box".into()),
            ("person", "Mr.".into()),
            ("person", "J. D.".into()),
            ("person", "Ö. Ü.".into()),
            ("email", "a@b.co".into()),
            ("email", "x@y".into()),
            ("email", "\"odd local\"@corp.com".into()),
            ("email", "jöhn.dœ@corp.com".into()),
        ];
        for i in 0..200 {
            values.push(("email", format!("user{i:03}.name@corp{}.com", i % 7)));
        }
        for (kind, real) in &values {
            let fake = f.fake(kind, real).unwrap_or_else(|e| panic!("{kind} {real}: {e}"));
            assert_ne!(squash(&fake), squash(real), "{kind} {real} -> {fake}");
            assert!(!fake.to_lowercase().split(|c: char| !c.is_alphanumeric()).any(|w| w == "jane" || w == "doe"));
            if *kind == "email" {
                assert!(fake.contains("@example."), "{real} -> {fake}");
            }
            assert!(
                seen.entry(kind.to_string()).or_default().insert(fake.to_lowercase()),
                "{kind} {real} -> {fake} twice"
            );
        }
    }

    #[test]
    fn email_fakes_stay_close_to_the_original_length() {
        let mut f = faker();
        for real in ["jo.orr@acme.com", "jane.doe@acme.com", "a.b@c.io"] {
            let fake = f.fake("email", real).unwrap();
            // The shortest fake is "x.abc@example.com": a short original may still be outgrown.
            assert!(fake.len() <= real.len().max(17) + 2, "{real} -> {fake}");
            assert!(fake.contains("@example."), "{fake}");
        }
        let long = "verylongname.surname@company.example.net";
        let fake = f.fake("email", long).unwrap();
        assert!(fake.len() <= long.len() && fake.len() + 12 >= long.len(), "{fake}");
    }
}
