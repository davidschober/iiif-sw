//! Matching: case- and accent-insensitive; every term must appear on the canvas.
//!
//! Unquoted terms match word starts (`corresp` finds "correspondence"); `"quoted
//! phrases"` match whole words in sequence. Hits are word spans of an entry.
//!
//! A word broken at a line end (`ele-` / `phants`, also with `¬` or a soft
//! hyphen, the next part starting in lowercase) is one word, whether the line
//! break is inside an entry's text or between two entries (lines) of a canvas.

use std::collections::{HashMap, HashSet};

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::Entry;

/// Lowercase with accents removed.
fn fold(s: &str) -> String {
    s.nfd().filter(|c| !is_combining_mark(*c)).flat_map(char::to_lowercase).collect()
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || is_combining_mark(c)
}

/// Marks of a word broken at a line end: hyphen, not sign (common in OCR of older print), soft hyphen.
const HYPHENS: [char; 3] = ['-', '¬', '\u{AD}'];

fn starts_lowercase(s: &str) -> bool {
    s.chars().next().is_some_and(char::is_lowercase)
}

/// Whether the text between two words is a line-end break: a hyphen mark then whitespace with a
/// line break, or a lone soft hyphen.
fn broken_at(gap: &str) -> bool {
    let mut chars = gap.chars();
    match chars.next() {
        Some('\u{AD}') if chars.as_str().trim().is_empty() => true,
        Some(h) if HYPHENS.contains(&h) => {
            let rest = chars.as_str();
            rest.contains('\n') && rest.trim().is_empty()
        }
        _ => false,
    }
}

/// `s` with line-end breaks inside words removed: "ele-\nphants" → "elephants".
fn dehyphenate(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        let after = &rest[c.len_utf8()..];
        let gap = after.len() - after.trim_start().len();
        if HYPHENS.contains(&c) && broken_at(&rest[..c.len_utf8() + gap]) && gap < after.len() {
            rest = &after[gap..];
            continue;
        }
        out.push(c);
        rest = after;
    }
    out
}

/// A searchable word of an entry: byte span, folded form, and where it continues in the next
/// entry when it is broken across two lines.
#[derive(Debug, Clone)]
struct Token {
    start: usize,
    end: usize,
    folded: String,
    /// The word continues in the next entry, up to this byte.
    cont: Option<usize>,
}

/// The words of `text`, with words broken across a line inside it joined.
fn tokens(text: &str) -> Vec<Token> {
    let mut out: Vec<Token> = vec![];
    for (start, end) in spans(text) {
        if let Some(prev) = out.last_mut()
            && broken_at(&text[prev.end..start])
            && starts_lowercase(&text[start..])
        {
            prev.folded.push_str(&fold(&text[start..end]));
            prev.end = end;
            continue;
        }
        out.push(Token { start, end, folded: fold(&text[start..end]), cont: None });
    }
    out
}

/// Byte spans of the words (runs of letters and digits) in `text`.
fn spans(text: &str) -> Vec<(usize, usize)> {
    let mut out = vec![];
    let mut start = None;
    for (i, c) in text.char_indices() {
        match (is_word_char(c), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                out.push((s, i));
                start = None;
            }
            _ => {}
        }
    }
    out.extend(start.map(|s| (s, text.len())));
    out
}

#[derive(Debug, Clone, PartialEq)]
struct Phrase {
    words: Vec<String>,
    exact: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    phrases: Vec<Phrase>,
}

impl Query {
    pub fn parse(q: &str) -> Query {
        let mut phrases = vec![];
        for (i, part) in q.split('"').enumerate() {
            let quoted = i % 2 == 1;
            let groups: Vec<&str> = if quoted { vec![part] } else { part.split_whitespace().collect() };
            for group in groups {
                let words: Vec<String> = spans(group).into_iter().map(|(s, e)| fold(&group[s..e])).collect();
                if !words.is_empty() {
                    phrases.push(Phrase { words, exact: quoted });
                }
            }
        }
        Query { phrases }
    }

    pub fn is_empty(&self) -> bool {
        self.phrases.is_empty()
    }
}

/// A match: byte span `start..end` of `entries[entry].text`, continuing in the next entry up to
/// byte `cont` when the matched word is broken across two lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    pub entry: usize,
    pub start: usize,
    pub end: usize,
    pub cont: Option<usize>,
}

/// Entries plus their words, ready to query.
pub struct Index {
    pub entries: Vec<Entry>,
    words: Vec<Vec<Token>>,
}

impl Index {
    pub fn new(entries: Vec<Entry>) -> Index {
        let mut words: Vec<Vec<Token>> = entries.iter().map(|e| tokens(&e.text)).collect();
        // A line ending in a broken word, followed on the same canvas by a line starting with its
        // lowercase rest: the two halves are one word, kept on the first line.
        for i in 1..entries.len() {
            let (a, b) = (&entries[i - 1], &entries[i]);
            let (Some(last), Some(first)) = (words[i - 1].last(), words[i].first()) else { continue };
            let tail = a.text[last.end..].trim_end();
            let joins = a.canvas == b.canvas
                && last.cont.is_none()
                && tail.chars().count() == 1
                && tail.chars().all(|c| HYPHENS.contains(&c))
                && b.text[..first.start].trim().is_empty()
                && starts_lowercase(&b.text[first.start..]);
            if joins {
                let first = words[i].remove(0);
                let last = words[i - 1].last_mut().expect("checked above");
                last.folded.push_str(&first.folded);
                last.cont = Some(first.end);
            }
        }
        Index { entries, words }
    }

    /// Every occurrence of every term, on canvases where all terms occur, in document order.
    pub fn search(&self, q: &Query) -> Vec<Hit> {
        let mut hits = vec![];
        let mut found: HashMap<&str, HashSet<usize>> = HashMap::new();
        for (entry, words) in self.words.iter().enumerate() {
            for (p, phrase) in q.phrases.iter().enumerate() {
                let n = phrase.words.len();
                for i in 0..words.len().saturating_sub(n - 1) {
                    let matches = phrase.words.iter().zip(&words[i..i + n]).all(|(want, have)| {
                        if phrase.exact { &have.folded == want } else { have.folded.starts_with(want.as_str()) }
                    });
                    if matches {
                        let last = &words[i + n - 1];
                        hits.push(Hit { entry, start: words[i].start, end: last.end, cont: last.cont });
                        found.entry(self.entries[entry].canvas.as_str()).or_default().insert(p);
                    }
                }
            }
        }
        let all = q.phrases.len();
        hits.retain(|h| found.get(self.entries[h.entry].canvas.as_str()).is_some_and(|f| f.len() == all));
        hits.sort_by_key(|h| (h.entry, h.start, h.end));
        hits.dedup();
        hits
    }

    /// Words starting with the last word of `prefix`, most frequent first: (word, count).
    pub fn terms(&self, prefix: &str, min: usize, limit: usize) -> Vec<(String, usize)> {
        let Some(want) = Query::parse(prefix).phrases.last().and_then(|p| p.words.last().cloned()) else {
            return vec![];
        };
        let mut counts: HashMap<&str, (String, usize)> = HashMap::new();
        for (entry, words) in self.words.iter().enumerate() {
            for t in words.iter().filter(|t| t.folded.starts_with(want.as_str())) {
                let hit = Hit { entry, start: t.start, end: t.end, cont: t.cont };
                let slot = counts.entry(&t.folded).or_insert_with(|| (self.matched(&hit).to_lowercase(), 0));
                slot.1 += 1;
            }
        }
        let mut out: Vec<(String, usize)> = counts.into_values().filter(|t| t.1 >= min.max(1)).collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out.truncate(limit);
        out
    }

    /// The matched text as a reader would write it: line-end breaks inside words removed.
    fn matched(&self, hit: &Hit) -> String {
        let mut out = dehyphenate(&self.entries[hit.entry].text[hit.start..hit.end]);
        if let Some(cont) = hit.cont {
            out.push_str(self.entries[hit.entry + 1].text[..cont].trim_start());
        }
        out
    }

    /// The box of `start..end` of an entry: its words' boxes, else the box its target names.
    fn rect(&self, entry: usize, start: usize, end: usize) -> Option<[u32; 4]> {
        let e = &self.entries[entry];
        let words = e.words.iter().filter(|w| w.start < end && w.end > start).map(|w| w.xywh);
        words.reduce(union).or_else(|| xywh(&e.target))
    }

    /// What a hit targets: the matched words' box when the entry has word boxes, else the entry's
    /// target; a word broken across two lines covers both.
    pub fn target(&self, hit: &Hit) -> String {
        let entry = &self.entries[hit.entry];
        let first = self.rect(hit.entry, hit.start, hit.end);
        let rest = hit.cont.and_then(|c| self.rect(hit.entry + 1, 0, c));
        let has_words = entry.words.iter().any(|w| w.start < hit.end && w.end > hit.start);
        match (first, rest) {
            (Some(a), Some(b)) => fragment(&entry.canvas, union(a, b)),
            (Some(a), None) if has_words => fragment(&entry.canvas, a),
            _ => entry.target.clone(),
        }
    }

    /// (before, match, after): the matched text with up to ~40 characters of context, whitespace collapsed.
    pub fn context(&self, hit: &Hit) -> (String, String, String) {
        let text = &self.entries[hit.entry].text;
        let before = &text[..hit.start];
        let after = match hit.cont {
            Some(cont) => &self.entries[hit.entry + 1].text[cont..],
            None => &text[hit.end..],
        };
        let mut b_start = before.char_indices().rev().nth(CONTEXT - 1).map_or(0, |(i, _)| i);
        if b_start > 0 {
            b_start = before[b_start..].find(char::is_whitespace).map_or(b_start, |i| b_start + i);
        }
        let mut a_end = after.char_indices().nth(CONTEXT).map_or(after.len(), |(i, _)| i);
        if a_end < after.len() {
            a_end = after[..a_end].rfind(char::is_whitespace).unwrap_or(a_end);
        }
        let (before, after) = (collapse(&before[b_start..]), collapse(&after[..a_end]));
        (before.trim_start().into(), collapse(&self.matched(hit)), after.trim_end().into())
    }
}

fn union(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
    let (x0, y0) = (a[0].min(b[0]), a[1].min(b[1]));
    let (x1, y1) = ((a[0] + a[2]).max(b[0] + b[2]), (a[1] + a[3]).max(b[1] + b[3]));
    [x0, y0, x1 - x0, y1 - y0]
}

/// The box in a `…#xywh=x,y,w,h` target.
fn xywh(target: &str) -> Option<[u32; 4]> {
    let spec = target.split_once("#xywh=")?.1;
    let n: Vec<u32> = spec.split(',').map(|v| v.trim().parse().ok()).collect::<Option<_>>()?;
    n.try_into().ok()
}

fn fragment(canvas: &str, [x, y, w, h]: [u32; 4]) -> String {
    format!("{canvas}#xywh={x},{y},{w},{h}")
}

const CONTEXT: usize = 40;

/// Runs of whitespace → one space (edges kept, so "let " + "the" reads naturally).
fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            space = true;
        } else {
            if space {
                out.push(' ');
                space = false;
            }
            out.push(c);
        }
    }
    if space {
        out.push(' ');
    }
    out
}
