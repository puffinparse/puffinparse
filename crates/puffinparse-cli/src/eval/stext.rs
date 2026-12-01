//! A PDF's own text layer, character by character, from MuPDF's `mutool draw -F stext`.
//!
//! Used by `eval anonymize --mode replace` to find personal data in digital PDFs without OCR and
//! to know exactly where each character sits, which font it uses and where its baseline is. Like
//! poppler and Tesseract, MuPDF runs as a separate program (`MUTOOL_CMD`, default `mutool`).

use std::path::Path;

/// One character, in PDF points with a top-left origin.
#[derive(Debug, Clone)]
pub struct Glyph {
    pub c: char,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    /// Origin of the glyph on its baseline.
    pub x: f32,
    pub y: f32,
    pub font: String,
    pub size: f32,
    pub color: String,
}

/// A run of non-space characters on one line.
#[derive(Debug, Clone)]
pub struct Word {
    pub line: usize,
    /// The line's writing direction on the page (unit vector, y down): `(1, 0)` left to right.
    pub dir: (f32, f32),
    pub glyphs: Vec<Glyph>,
}

impl Word {
    pub fn text(&self) -> String {
        self.glyphs.iter().map(|g| g.c).collect()
    }

    /// Runs left to right, level, as OCR reads it.
    pub fn horizontal(&self) -> bool {
        self.dir.0 > 0.999 && self.dir.1.abs() < 0.03
    }
}

#[derive(Debug, Clone, Default)]
pub struct Page {
    pub width: f32,
    pub height: f32,
    pub words: Vec<Word>,
}

impl Page {
    pub fn chars(&self) -> usize {
        self.words.iter().map(|w| w.glyphs.len()).sum()
    }
}

pub fn mutool_cmd() -> String {
    std::env::var("MUTOOL_CMD").unwrap_or_else(|_| "mutool".into())
}

pub const MUTOOL_HINT: &str =
    "install MuPDF's command-line tools: `brew install mupdf-tools` or `apt install mupdf-tools`";

/// Every page's words, from the PDF's text layer (empty pages for scans).
pub async fn read(pdf: &Path, scratch: &Path) -> Result<Vec<Page>, String> {
    let cmd = mutool_cmd();
    let out = scratch.join("text.stext");
    let res = tokio::process::Command::new(&cmd)
        .args(["draw", "-q", "-F", "stext", "-o"])
        .arg(&out)
        .arg(pdf)
        .output()
        .await
        .map_err(|e| format!("cannot run {cmd} ({MUTOOL_HINT}): {e}"))?;
    if !res.status.success() {
        return Err(format!("{cmd} draw failed: {}", String::from_utf8_lossy(&res.stderr).trim()));
    }
    let xml = std::fs::read_to_string(&out).map_err(|e| e.to_string())?;
    Ok(parse(&xml))
}

fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(end) = tail.find(';') else {
            out.push_str(tail);
            return out;
        };
        let ent = &tail[1..end];
        let decoded = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match decoded {
            Some(c) => out.push(c),
            None => out.push_str(&tail[..=end]),
        }
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    out
}

/// `name="value"` pairs of one start tag.
fn attrs(tag: &str) -> Vec<(&str, String)> {
    let mut out = Vec::new();
    let mut rest = tag;
    while let Some(eq) = rest.find("=\"") {
        let name = rest[..eq].rsplit(|c: char| c.is_whitespace()).next().unwrap_or("");
        let after = &rest[eq + 2..];
        let Some(close) = after.find('"') else { break };
        out.push((name, unescape(&after[..close])));
        rest = &after[close + 1..];
    }
    out
}

fn get<'a>(a: &'a [(&str, String)], key: &str) -> Option<&'a str> {
    a.iter().find(|(k, _)| *k == key).map(|(_, v)| v.as_str())
}

fn num(a: &[(&str, String)], key: &str) -> f32 {
    get(a, key).and_then(|v| v.parse().ok()).unwrap_or(0.0)
}

/// Parse `mutool draw -F stext` XML into pages of words.
pub fn parse(xml: &str) -> Vec<Page> {
    let mut pages: Vec<Page> = Vec::new();
    let mut font = (String::new(), 0.0f32);
    let mut line = 0usize;
    let mut dir = (1.0f32, 0.0f32);
    let mut word: Vec<Glyph> = Vec::new();
    let flush = |word: &mut Vec<Glyph>, pages: &mut Vec<Page>, line: usize, dir: (f32, f32)| {
        if !word.is_empty() {
            if let Some(p) = pages.last_mut() {
                p.words.push(Word { line, dir, glyphs: std::mem::take(word) });
            }
        }
    };
    let mut rest = xml;
    while let Some(start) = rest.find('<') {
        let Some(end) = rest[start..].find('>') else { break };
        let tag = &rest[start + 1..start + end];
        rest = &rest[start + end + 1..];
        let name = tag.split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or("");
        match name {
            "page" => {
                flush(&mut word, &mut pages, line, dir);
                let a = attrs(tag);
                pages.push(Page { width: num(&a, "width"), height: num(&a, "height"), words: Vec::new() });
            }
            "line" | "/line" | "block" | "/block" => {
                flush(&mut word, &mut pages, line, dir);
                if name == "line" {
                    line += 1;
                    let d: Vec<f32> = get(&attrs(tag), "dir")
                        .unwrap_or("1 0")
                        .split_whitespace()
                        .filter_map(|v| v.parse().ok())
                        .collect();
                    dir = if d.len() == 2 { (d[0], d[1]) } else { (1.0, 0.0) };
                }
            }
            "font" => {
                let a = attrs(tag);
                font = (get(&a, "name").unwrap_or("").to_string(), num(&a, "size"));
            }
            "char" => {
                let a = attrs(tag);
                let c = get(&a, "c").and_then(|s| s.chars().next()).unwrap_or(' ');
                if c.is_whitespace() {
                    flush(&mut word, &mut pages, line, dir);
                    continue;
                }
                let q: Vec<f32> =
                    get(&a, "quad").unwrap_or("").split_whitespace().filter_map(|v| v.parse().ok()).collect();
                if q.len() != 8 {
                    continue;
                }
                let xs = [q[0], q[2], q[4], q[6]];
                let ys = [q[1], q[3], q[5], q[7]];
                let min = |v: &[f32]| v.iter().copied().fold(f32::INFINITY, f32::min);
                let max = |v: &[f32]| v.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                word.push(Glyph {
                    c,
                    x0: min(&xs),
                    y0: min(&ys),
                    x1: max(&xs),
                    y1: max(&ys),
                    x: num(&a, "x"),
                    y: num(&a, "y"),
                    font: font.0.clone(),
                    size: font.1,
                    color: get(&a, "color").unwrap_or("#000000").to_string(),
                });
            }
            _ => {}
        }
    }
    flush(&mut word, &mut pages, line, dir);
    pages
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_words_fonts_and_positions() {
        let xml = r##"<?xml version="1.0"?>
<document name="x.pdf">
<page id="page1" width="612" height="792">
<block bbox="0 0 1 1">
<line bbox="0 0 1 1" wmode="0" dir="1 0">
<font name="Times-Roman" size="10">
<char c="I" quad="10 20 13 20 10 30 13 30" x="10" y="28" color="#000000"/>
<char c="," quad="13 20 15 20 13 30 15 30" x="13" y="28" color="#000000"/>
<char c=" " quad="15 20 18 20 15 30 18 30" x="15" y="28" color="#000000"/>
<char c="J" quad="18 20 22 20 18 30 22 30" x="18" y="28" color="#231f20"/>
<char c="&amp;" quad="22 20 26 20 22 30 26 30" x="22" y="28" color="#231f20"/>
</font>
</line>
<line bbox="0 0 1 1" wmode="0" dir="1 0">
<font name="Helvetica-Bold" size="12">
<char c="D" quad="10 40 18 40 10 52 18 52" x="10" y="50" color="#000000"/>
</font>
</line>
<line bbox="0 0 1 1" wmode="0" dir="0 -1">
<font name="Helvetica" size="12">
<char c="V" quad="10 40 18 40 10 52 18 52" x="10" y="50" color="#000000"/>
</font>
</line>
</block>
</page>
<page id="page2" width="612" height="792">
</page>
</document>"##;
        let pages = parse(xml);
        assert_eq!(pages.len(), 2);
        let w: Vec<String> = pages[0].words.iter().map(Word::text).collect();
        assert_eq!(w, ["I,", "J&", "D", "V"]);
        assert!(pages[0].words[2].horizontal() && !pages[0].words[3].horizontal(), "vertical text is told apart");
        assert_ne!(pages[0].words[1].line, pages[0].words[2].line, "a new line ends a word");
        let g = &pages[0].words[2].glyphs[0];
        assert_eq!((g.font.as_str(), g.size, g.y, g.y1), ("Helvetica-Bold", 12.0, 50.0, 52.0));
        assert_eq!(pages[0].width, 612.0);
        assert_eq!(pages[1].chars(), 0);
    }
}
