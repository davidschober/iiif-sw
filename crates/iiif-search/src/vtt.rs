//! WebVTT captions → one entry per cue, targeting `{canvas}#t=start,end`.

use crate::Entry;

pub fn cues(body: &str, canvas: &str) -> Vec<Entry> {
    let body = body.replace("\r\n", "\n");
    let mut out = vec![];
    for block in body.split("\n\n") {
        let mut lines = block.lines().skip_while(|l| !l.contains("-->"));
        let Some(timing) = lines.next() else { continue };
        let mut times = timing.split("-->").map(|t| t.split_whitespace().next().and_then(seconds));
        let (Some(Some(start)), Some(Some(end))) = (times.next(), times.next()) else { continue };
        let text: Vec<String> = lines.map(strip_voice).filter(|l| !l.is_empty()).collect();
        if text.is_empty() {
            continue;
        }
        out.push(Entry {
            id: format!("{canvas}/vtt/{}", out.len() + 1),
            canvas: canvas.into(),
            target: format!("{canvas}#t={},{}", fmt(start), fmt(end)),
            text: text.join("\n"),
            words: vec![],
        });
    }
    out
}

/// `hh:mm:ss.mmm` or `mm:ss.mmm` → seconds.
fn seconds(t: &str) -> Option<f64> {
    t.split(':').try_fold(0.0, |acc, part| Some(acc * 60.0 + part.parse::<f64>().ok()?))
}

fn fmt(s: f64) -> String {
    let s = format!("{s:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Remove cue markup such as `<v Speaker>`, `<i>`, `<00:01.000>`.
fn strip_voice(line: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in line.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.trim().to_string()
}
