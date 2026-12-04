//! The message an answer or a forward goes with, shown under the new text the way Outlook
//! does: a line, a block with who sent it, when, to whom and about what, and then the original
//! as it looked, in HTML when it came in HTML. No "> " before every line and no "Op … schreef".

use serde::{Deserialize, Serialize};

use crate::base64_bytes;
use crate::rich::escape;

/// Longest original kept as HTML under an answer, in bytes; a longer one goes as text.
pub const MAX_QUOTE_HTML: usize = 4 * 1024 * 1024;

/// The original under an answer or a forward.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quote {
    /// The header block as (label, value), in the language of the person answering:
    /// ("Van", "Sanne <sanne@example.org>"), ("Datum", …), ("Aan", …), ("Onderwerp", …).
    pub header: Vec<(String, String)>,
    /// The original as text, for the plain part and for mail without HTML.
    pub text: String,
    /// The original as HTML, written by Merel from what it read of the message (see
    /// `merel_html::Document::to_html`), so nothing of the sender's own markup comes along.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    /// The pictures embedded in the original that `html` refers to with `cid:`; they go along
    /// with the answer so the original keeps them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<QuoteImage>,
}

/// A picture embedded in the original.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuoteImage {
    /// The Content-ID, without angle brackets.
    pub cid: String,
    pub mime: String,
    #[serde(with = "base64_bytes")]
    pub bytes: Vec<u8>,
}

impl Quote {
    /// The original for the plain part: Outlook's line, the header block and the text.
    pub fn plain(&self) -> String {
        let mut out = String::from("________________________________\n");
        for (label, value) in &self.header {
            out.push_str(&format!("{label}: {value}\n"));
        }
        out.push('\n');
        out.push_str(self.text.trim_end());
        out.push('\n');
        out
    }

    /// The original for the HTML part, to go after the answer's own text: a thin line, the
    /// header block with its labels in bold, and the original's HTML (or its text).
    pub fn html(&self) -> String {
        let esc = |s: &str| escape(&s.chars().collect::<Vec<_>>());
        let mut out = String::from(
            "<div id=\"merel-quote\" style=\"margin-top: 16px\"><hr style=\"border: none; border-top: 1px solid #b5c4df; margin: 0 0 12px 0\">\
             <div style=\"margin-bottom: 12px\">",
        );
        let lines: Vec<String> = self.header.iter().map(|(label, value)| format!("<b>{}:</b> {}", esc(label), esc(value))).collect();
        out.push_str(&lines.join("<br>"));
        out.push_str("</div>");
        match self.html.as_deref().filter(|h| h.len() <= MAX_QUOTE_HTML) {
            Some(html) => {
                out.push_str("<div>");
                out.push_str(html);
                out.push_str("</div>");
            }
            None => {
                out.push_str("<div>");
                let lines: Vec<String> = self.text.trim_end().lines().map(esc).collect();
                out.push_str(&lines.join("<br>"));
                out.push_str("</div>");
            }
        }
        out.push_str("</div>");
        out
    }

    /// Whether the HTML of the original is the one that goes (not too long).
    pub fn has_html(&self) -> bool {
        self.html.as_deref().is_some_and(|h| h.len() <= MAX_QUOTE_HTML)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quote() -> Quote {
        Quote {
            header: vec![("Van".into(), "Sanne <sanne@example.org>".into()), ("Onderwerp".into(), "Planning & zo".into())],
            text: "Tien uur?\nGroet".into(),
            html: Some("<p style=\"margin: 0 0 12px 0\">Tien <b>uur</b>?</p>".into()),
            images: Vec::new(),
        }
    }

    #[test]
    fn the_plain_part_has_the_header_block_and_no_quote_marks() {
        let p = quote().plain();
        assert!(p.starts_with("________________________________\nVan: Sanne <sanne@example.org>\nOnderwerp: Planning & zo\n\nTien uur?\nGroet"));
        assert!(!p.contains("> "), "{p}");
    }

    #[test]
    fn the_html_part_escapes_the_header_and_keeps_the_original() {
        let h = quote().html();
        assert!(h.contains("<b>Van:</b> Sanne &lt;sanne@example.org&gt;"), "{h}");
        assert!(h.contains("Planning &amp; zo") && h.contains("Tien <b>uur</b>?"), "{h}");
        let text_only = Quote { html: None, ..quote() };
        assert!(text_only.html().contains("Tien uur?<br>Groet"));
    }
}
