//! Consistent fake values for `eval anonymize --mode replace`.
//!
//! Every fake is derived from a secret key and the real value (SHA-256 of key, kind and value), so
//! the same real value gets the same fake in every document of a dataset, and again on a later run
//! with the same key, while nobody without the key can tell which real value a fake stands for.
//! Fakes keep the original's shape: digits stay digits, separators and letter case stay put, card
//! numbers pass the Luhn check, IBANs their mod-97 check, SSNs use the never-issued 9xx area, US
//! phone numbers the 555-01xx fiction range, emails the reserved `example.*` domains. Names are
//! replaced word by word, so "Jane Doe", "Ms. Doe" and "DOE, JANE" all agree.

use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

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

pub struct Faker {
    key: [u8; 32],
    /// Real token (lowercased) to fake token, per word list, so name parts agree everywhere.
    tokens: BTreeMap<(String, String), String>,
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
}

fn is_upper(s: &str) -> bool {
    s.chars().any(char::is_alphabetic) && !s.chars().any(char::is_lowercase)
}

fn match_case(fake: &str, like: &str) -> String {
    if is_upper(like) && like.chars().filter(|c| c.is_alphabetic()).count() > 1 {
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

impl Faker {
    pub fn new(key: [u8; 32]) -> Self {
        Self { key, tokens: BTreeMap::new() }
    }

    fn draw(&self, kind: &str, value: &str) -> Draw {
        let mut h = Sha256::new();
        h.update(self.key);
        h.update(kind.as_bytes());
        h.update([0]);
        h.update(value.as_bytes());
        Draw { seed: h.finalize().into(), counter: 0, buf: Vec::new() }
    }

    /// The fake for one real value of `kind`.
    pub fn fake(&mut self, kind: &str, value: &str) -> String {
        let value = value.trim();
        match kind {
            "email" => self.email(value),
            "phone" => self.phone(value),
            "card" => self.card(value),
            "iban" => self.iban(value),
            "ssn" => self.ssn(value),
            "date" => self.date(value),
            "person" => self.words(value, Some(FIRST), LAST),
            "household" => self.words(value, None, LAST),
            "firm" => self.words(value, None, FIRM),
            "address" => self.address(value),
            // id, account and untyped terms: same shape, new characters.
            _ => self.reshape(kind, value),
        }
    }

    /// Same shape: every digit replaced by a digit, every letter by a letter of the same case,
    /// everything else (separators, masks such as `XXXX`) kept. Never returns the input.
    fn reshape(&self, kind: &str, value: &str) -> String {
        let mut d = self.draw(kind, value);
        for attempt in 0..4 {
            let out: String = value
                .chars()
                .map(|c| {
                    if c.is_ascii_digit() {
                        d.digit()
                    } else if c.is_ascii_uppercase() && !(c == 'X' && masked(value)) {
                        char::from(b'A' + d.below(26) as u8)
                    } else if c.is_ascii_lowercase() && !(c == 'x' && masked(value)) {
                        char::from(b'a' + d.below(26) as u8)
                    } else {
                        c
                    }
                })
                .collect();
            if out != value || attempt == 3 {
                return out;
            }
        }
        unreachable!()
    }

    fn ssn(&self, value: &str) -> String {
        let mut out = self.reshape("ssn", value);
        // The 900-999 area is never issued, so the fake can never be someone's real number.
        if let Some(i) = out.find(|c: char| c.is_ascii_digit()) {
            out.replace_range(i..i + 1, "9");
        }
        out
    }

    fn card(&self, value: &str) -> String {
        let mut d = self.draw("card", value);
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

    fn iban(&self, value: &str) -> String {
        let compact: String = value.chars().filter(|c| !c.is_whitespace()).collect();
        if compact.len() < 5 {
            return self.reshape("iban", value);
        }
        let mut d = self.draw("iban", value);
        let country = &compact[..2];
        let bban: String = compact[4..]
            .chars()
            .map(|c| {
                if c.is_ascii_digit() {
                    d.digit()
                } else if c.is_ascii_uppercase() {
                    char::from(b'A' + d.below(26) as u8)
                } else {
                    c
                }
            })
            .collect();
        // ISO 7064 mod 97-10 check digits.
        let rearranged = format!("{bban}{country}00");
        let mut rem: u64 = 0;
        for c in rearranged.chars() {
            let v = if c.is_ascii_digit() {
                c as u64 - '0' as u64
            } else {
                c.to_ascii_uppercase() as u64 - 'A' as u64 + 10
            };
            rem = if v >= 10 { (rem * 100 + v) % 97 } else { (rem * 10 + v) % 97 };
        }
        let check = 98 - rem;
        let fake = format!("{country}{check:02}{bban}");
        // Put the original grouping back.
        let mut chars = fake.chars();
        value.chars().map(|c| if c.is_whitespace() { c } else { chars.next().unwrap_or(c) }).collect()
    }

    fn phone(&self, value: &str) -> String {
        let n = value.chars().filter(char::is_ascii_digit).count();
        let mut out = self.reshape("phone", value);
        let us = n == 10 || (n == 11 && value.trim_start_matches(['+', ' ', '(']).starts_with('1'));
        if us {
            // NANP fiction range: area code kept, then 555-01xx.
            let mut d = self.draw("phone-us", value);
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

    fn email(&mut self, value: &str) -> String {
        let (user, domain) = value.split_once('@').unwrap_or((value, ""));
        let mut d = self.draw("email", value);
        let first = pick_len(FIRST, user.len().saturating_sub(1) / 2, &mut d).to_lowercase();
        let last = pick_len(LAST, user.len().saturating_sub(1 + first.len()), &mut d).to_lowercase();
        // The reserved example.com / .org / .net, keeping the original's top-level domain when it is one.
        let tld = match domain.rsplit('.').next().map(str::to_ascii_lowercase).as_deref() {
            Some(t @ ("com" | "org" | "net")) => t.to_string(),
            _ => "com".to_string(),
        };
        format!("{first}.{last}@example.{tld}")
    }

    fn date(&self, value: &str) -> String {
        // Same format, a different plausible date: keep the year's width, change month and day.
        let mut d = self.draw("date", value);
        let parts: Vec<&str> = value.split(['/', '-', '.']).collect();
        let seps: Vec<char> = value.chars().filter(|c| "/-.".contains(*c)).collect();
        if parts.len() != 3 || seps.len() != 2 {
            return self.reshape("date", value);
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

    /// Replace each name word through `list` (the first word of a person through `first`),
    /// keeping titles, suffixes, legal forms and punctuation.
    fn words(&mut self, value: &str, first: Option<&[&str]>, list: &[&str]) -> String {
        let tokens: Vec<&str> = value.split(' ').collect();
        // "DOE, JANE" is surname first.
        let comma_first = tokens.first().is_some_and(|t| t.ends_with(','));
        let mut name_index = 0;
        let mut out = Vec::new();
        for t in tokens {
            let (pre, core, post) = split_punct(t);
            if core.is_empty()
                || KEEP.contains(&core.to_lowercase().as_str())
                || core.chars().all(|c| c.is_ascii_digit())
            {
                out.push(t.to_string());
                continue;
            }
            let use_first = match first {
                Some(_) if comma_first => name_index == 1,
                Some(_) => name_index == 0 && value.split(' ').filter(|w| !split_punct(w).1.is_empty()).count() > 1,
                None => false,
            };
            let l = if use_first { first.unwrap_or(list) } else { list };
            let fake = if core.chars().count() <= 2 {
                // Initials stay initials: "J." -> "L.".
                let mut d = self.draw("initial", core);
                core.chars().map(|_| char::from(b'A' + d.below(26) as u8)).collect::<String>()
            } else {
                self.token(core, l)
            };
            out.push(format!("{pre}{}{post}", match_case(&fake, core)));
            name_index += 1;
        }
        out.join(" ")
    }

    /// One name word through a word list, the same every time it is seen (in any letter case).
    fn token(&mut self, word: &str, list: &[&str]) -> String {
        let key = (list.first().copied().unwrap_or("").to_string(), word.to_lowercase());
        if let Some(f) = self.tokens.get(&key) {
            return f.clone();
        }
        // A name seen as a first name and later as a surname still maps consistently per list.
        let mut d = self.draw(&format!("token:{}", key.0), &key.1);
        let mut fake = pick_len(list, word.chars().count(), &mut d).to_string();
        if fake.eq_ignore_ascii_case(word) {
            fake = list[(list.iter().position(|w| *w == fake).unwrap_or(0) + 1) % list.len()].to_string();
        }
        self.tokens.insert(key, fake.clone());
        fake
    }

    fn address(&mut self, value: &str) -> String {
        let tokens: Vec<&str> = value.split(' ').collect();
        let mut out = Vec::new();
        let mut seen_comma = false;
        for t in tokens {
            let (pre, core, post) = split_punct(t);
            let lower = core.to_lowercase();
            let fake = if core.is_empty() || KEEP.contains(&lower.as_str()) {
                core.to_string()
            } else if core.chars().any(|c| c.is_ascii_digit()) {
                self.reshape("address-number", core)
            } else if core.len() == 2 && is_upper(core) {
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

    #[test]
    fn fakes_are_consistent_and_keyed() {
        let mut f = faker();
        assert_eq!(f.fake("ssn", "123-45-6789"), f.fake("ssn", "123-45-6789"));
        assert_ne!(f.fake("ssn", "123-45-6789"), Faker::new([8u8; 32]).fake("ssn", "123-45-6789"));
        // Name parts agree however the name is written.
        let full = f.fake("person", "Jane Doe");
        let surname = f.fake("person", "Doe");
        let upper = f.fake("person", "DOE, JANE");
        let last = full.split(' ').nth(1).unwrap().to_string();
        assert_eq!(surname, last, "{full} / {surname}");
        assert!(upper.starts_with(&format!("{},", last.to_uppercase())), "{upper} vs {full}");
        assert_eq!(f.fake("household", "Doe Family Trust"), format!("{last} Family Trust"));
    }

    #[test]
    fn fakes_keep_the_shape_and_are_never_real() {
        let mut f = faker();
        let ssn = f.fake("ssn", "123-45-6789");
        assert!(ssn.starts_with('9') && ssn.len() == 11 && &ssn[3..4] == "-", "{ssn}");
        let card = f.fake("card", "4111 1111 1111 1111");
        assert!(card.starts_with("4000 ") && card.len() == 19 && luhn_ok(&card), "{card}");
        let phone = f.fake("phone", "(575) 524-8061");
        assert!(phone.starts_with("(575) 555-01"), "{phone}");
        let intl = f.fake("phone", "+44 20 7946 0958");
        assert_eq!(intl.len(), "+44 20 7946 0958".len());
        let email = f.fake("email", "jane.doe@acme.com");
        assert!(email.ends_with(".com") && email.contains("@example."), "{email}");
        let acct = f.fake("account", "XXXX-XXXX-4821");
        assert!(acct.starts_with("XXXX-XXXX-") && acct != "XXXX-XXXX-4821", "{acct}");
        let iban = f.fake("iban", "DE89 3704 0044 0532 0130 00");
        assert!(iban.starts_with("DE") && iban.len() == "DE89 3704 0044 0532 0130 00".len(), "{iban}");
        let date = f.fake("date", "03/14/2024");
        assert_eq!(date.len(), 10);
        assert_eq!(&date[2..3], "/");
        let addr = f.fake("address", "1428 Elm Street, Springfield, IL 62704");
        assert!(
            addr.contains(" Street, ")
                && addr.contains(", IL ")
                && !addr.contains("1428")
                && !addr.contains("Springfield"),
            "{addr}"
        );
        let firm = f.fake("firm", "Acme Wealth Partners LLC");
        assert!(firm.ends_with("Wealth Partners LLC") && !firm.starts_with("Acme"), "{firm}");
    }
}
