//! Matching: case- and accent-insensitive; every term must appear on the canvas.
//!
//! Unquoted terms match word starts (`corresp` finds "correspondence"); `"quoted
//! phrases"` match whole words in sequence. Hits are word spans of an entry.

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

/// A match: byte span `start..end` of `entries[entry].text`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
    pub entry: usize,
    pub start: usize,
    pub end: usize,
}

/// Entries plus their folded words, ready to query.
pub struct Index {
    pub entries: Vec<Entry>,
    words: Vec<Vec<(usize, usize, String)>>,
}

impl Index {
    pub fn new(entries: Vec<Entry>) -> Index {
        let words = entries
            .iter()
            .map(|e| spans(&e.text).into_iter().map(|(s, end)| (s, end, fold(&e.text[s..end]))).collect())
            .collect();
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
                    let matches = phrase.words.iter().zip(&words[i..i + n]).all(|(want, (_, _, have))| {
                        if phrase.exact { have == want } else { have.starts_with(want.as_str()) }
                    });
                    if matches {
                        hits.push(Hit { entry, start: words[i].0, end: words[i + n - 1].1 });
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
        for (entry, words) in self.entries.iter().zip(&self.words) {
            for (s, e, folded) in words.iter().filter(|w| w.2.starts_with(want.as_str())) {
                let slot = counts.entry(folded).or_insert_with(|| (entry.text[*s..*e].to_lowercase(), 0));
                slot.1 += 1;
            }
        }
        let mut out: Vec<(String, usize)> = counts.into_values().filter(|t| t.1 >= min.max(1)).collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out.truncate(limit);
        out
    }

    /// What a hit targets: the matched words' box when the entry has word boxes, else the entry's target.
    pub fn target(&self, hit: &Hit) -> String {
        let entry = &self.entries[hit.entry];
        let boxes = entry.words.iter().filter(|w| w.start < hit.end && w.end > hit.start).map(|w| w.xywh);
        match boxes.reduce(|a, b| {
            let (x0, y0) = (a[0].min(b[0]), a[1].min(b[1]));
            let (x1, y1) = ((a[0] + a[2]).max(b[0] + b[2]), (a[1] + a[3]).max(b[1] + b[3]));
            [x0, y0, x1 - x0, y1 - y0]
        }) {
            Some([x, y, w, h]) => format!("{}#xywh={x},{y},{w},{h}", entry.canvas),
            None => entry.target.clone(),
        }
    }

    /// (before, match, after): the matched text with up to ~40 characters of context, whitespace collapsed.
    pub fn context(&self, hit: &Hit) -> (String, String, String) {
        let text = &self.entries[hit.entry].text;
        let before = &text[..hit.start];
        let after = &text[hit.end..];
        let mut b_start = before.char_indices().rev().nth(CONTEXT - 1).map_or(0, |(i, _)| i);
        if b_start > 0 {
            b_start = before[b_start..].find(char::is_whitespace).map_or(b_start, |i| b_start + i);
        }
        let mut a_end = after.char_indices().nth(CONTEXT).map_or(after.len(), |(i, _)| i);
        if a_end < after.len() {
            a_end = after[..a_end].rfind(char::is_whitespace).unwrap_or(a_end);
        }
        let (before, after) = (collapse(&before[b_start..]), collapse(&after[..a_end]));
        (before.trim_start().into(), collapse(&text[hit.start..hit.end]), after.trim_end().into())
    }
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
