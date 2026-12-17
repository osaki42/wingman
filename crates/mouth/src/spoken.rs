//! What Wingman says out loud versus what it writes.
//!
//! The model is asked to be brief, but the app enforces it: markdown is stripped and the text is
//! cut to whole sentences within a [`Limit`]. One reply becomes one TTS request, so the voice
//! keeps a single tone from start to end.

use crate::tts::SentenceSplitter;

/// Reply the model gives when speech was not meant for it.
pub const SILENT: &str = "(silent)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    pub sentences: usize,
    pub words: usize,
}

/// A quick word while work is still going on.
pub const INTERIM: Limit = Limit { sentences: 1, words: 16 };
/// A normal answer.
pub const REPLY: Limit = Limit { sentences: 2, words: 40 };
/// Sentences this short are interjections, not content.
const INTERJECTION_WORDS: usize = 3;
/// The person asked to have something read or explained.
pub const LONG: Limit = Limit { sentences: 14, words: 260 };

/// True when the request itself asks for a long spoken answer.
pub fn wants_long(request: &str) -> bool {
    let r = request.to_lowercase();
    [
        "read it", "read this", "read that", "read the", "read me", "read out", "read aloud", "word for word",
        "in detail", "more detail", "tell me more", "explain", "walk me through", "tell me a story", "go on",
    ]
    .iter()
    .any(|p| r.contains(p))
}

pub fn is_silent(text: &str) -> bool {
    let t = text.trim().trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
    t == "silent"
}

/// Plain speakable text: no markdown, links, code fences or list markers.
fn plain_lines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut fenced = false;
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced || l.is_empty() || l.starts_with('|') || l.chars().all(|c| matches!(c, '-' | '*' | '_' | '=')) {
            continue;
        }
        let l = l.trim_start_matches(['#', '>', ' ']);
        let l = ["- ", "* ", "• "].iter().find_map(|m| l.strip_prefix(m)).unwrap_or(l);
        let digits = l.len() - l.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let l = if digits > 0 { l[digits..].strip_prefix(". ").unwrap_or(l) } else { l };
        let words: Vec<String> = unlink(l)
            .split_whitespace()
            .map(|w| if w.contains("://") { "the link".to_string() } else { w.replace(['*', '`'], "") })
            .filter(|w| !w.is_empty())
            .collect();
        if !words.is_empty() {
            out.push(words.join(" "));
        }
    }
    out
}

/// `[label](url)` → `label`.
fn unlink(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(a) = rest.find('[') {
        let Some(mid) = rest[a..].find("](").map(|i| a + i) else { break };
        let Some(end) = rest[mid..].find(')').map(|i| mid + i) else { break };
        out.push_str(&rest[..a]);
        out.push_str(&rest[a + 1..mid]);
        rest = &rest[end + 1..];
    }
    out + rest
}

/// The part of `text` to say out loud. Empty when there is nothing to say.
pub fn spoken(text: &str, limit: Limit) -> String {
    let mut sentences = Vec::new();
    for line in plain_lines(text) {
        let mut sp = SentenceSplitter::new();
        sentences.extend(sp.push(&line));
        sentences.extend(sp.flush());
    }
    let mut out: Vec<String> = Vec::new();
    let mut words = 0;
    let mut full = 0;
    for s in sentences {
        let n = s.split_whitespace().count();
        // "Hey!" and "Yep." come free; only real sentences count toward the cap.
        full += usize::from(n > INTERJECTION_WORDS);
        if full > limit.sentences || out.len() >= limit.sentences * 2 {
            break;
        }
        if out.is_empty() && n > limit.words {
            out.push(cut(&s, limit.words));
            break;
        }
        if words + n > limit.words {
            break;
        }
        words += n;
        out.push(finish(&s));
    }
    out.join(" ")
}

/// Cut one overlong sentence, at a comma or similar when there is one past the halfway mark.
fn cut(s: &str, max: usize) -> String {
    let w: Vec<&str> = s.split_whitespace().take(max).collect();
    let end = (w.len() / 2..w.len()).rev().find(|&i| w[i].ends_with([',', ';', ':'])).map_or(w.len(), |i| i + 1);
    finish(&w[..end].join(" "))
}

fn finish(s: &str) -> String {
    let t = s.trim_end_matches([',', ';', ':', ' ', '—', '-']);
    if t.ends_with(['.', '!', '?', '"', '”', ')']) { t.to_string() } else { format!("{t}.") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_dump_becomes_two_sentences() {
        let t = "The front window is **Rex**, on a session called \"Mac cleanup\".\n\n- **Terminal pane** shows a finished run. It says it worked.\n- Menu bar shows the date.\n- Dock with Finder, Notes.";
        let s = spoken(t, REPLY);
        assert_eq!(s, "The front window is Rex, on a session called \"Mac cleanup\". Terminal pane shows a finished run.");
    }

    #[test]
    fn long_sentence_is_cut_at_a_comma() {
        let t = "One two three four five six seven eight nine ten, eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen";
        assert_eq!(spoken(t, INTERIM), "One two three four five six seven eight nine ten.");
    }

    #[test]
    fn markup_is_not_read_out() {
        assert_eq!(spoken("## See [the docs](https://a.b/c)", REPLY), "See the docs.");
        assert_eq!(spoken("Open https://a.b/c now", REPLY), "Open the link now.");
        assert_eq!(spoken("```\nlet x = 1;\n```", REPLY), "");
        assert_eq!(spoken("1. Buy some fresh milk\n2. Call mum about Friday\n3. Pay the electricity bill", REPLY), "Buy some fresh milk. Call mum about Friday.");
        assert_eq!(spoken("It costs 3.50 today", REPLY), "It costs 3.50 today.");
    }

    #[test]
    fn reading_aloud_lifts_the_cap() {
        assert!(wants_long("Can you read it to me?"));
        assert!(!wants_long("What's on the screen?"));
        let t = "This is line one. This is line two. This is line three.";
        assert_eq!(spoken(t, LONG), t);
        assert_eq!(spoken(t, REPLY), "This is line one. This is line two.");
        let chat = "Hey! Going good. What can I do for you?";
        assert_eq!(spoken(chat, REPLY), chat);
    }

    #[test]
    fn silent_marker() {
        assert!(is_silent("(silent)"));
        assert!(is_silent(" Silent. "));
        assert!(!is_silent("The room is silent."));
    }
}
