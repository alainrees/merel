//! The layout tree written back as HTML, for the original under an answer or a forward.
//!
//! Only what [`crate::parse`] kept can come out: the allow-listed blocks and inlines, their
//! look as plain inline CSS, links to `http`, `https` and `mailto`, and pictures as the
//! message referred to them. Nothing of the original markup passes through, so a reply cannot
//! carry a script, a form or a hidden block of the message it answers. Parsing what this
//! writes gives the same tree back, so the original looks the same under the answer as it did
//! in the reading pane.

use base64::Engine as _;

use crate::{Align, Block, Cell, Document, Image, ImageSource, Inline, Length, Look, Rgb, Style, VAlign};

impl Document {
    /// The document as an HTML fragment (no `<html>` or `<body>` around it).
    pub fn to_html(&self) -> String {
        let mut out = String::new();
        blocks(&mut out, &self.blocks);
        out
    }
}

/// `text` with the characters that mean something in HTML written as references.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn blocks(out: &mut String, list: &[Block]) {
    for b in list {
        block(out, b);
    }
}

fn block(out: &mut String, b: &Block) {
    match b {
        Block::Paragraph(inlines) => {
            out.push_str("<p style=\"margin: 0 0 12px 0\">");
            runs(out, inlines);
            out.push_str("</p>");
        }
        Block::Heading { level, inlines } => {
            let level = (*level).clamp(1, 6);
            out.push_str(&format!("<h{level}>"));
            runs(out, inlines);
            out.push_str(&format!("</h{level}>"));
        }
        Block::Quote(inner) => {
            out.push_str("<blockquote style=\"margin: 0 0 12px 8px; border-left: 2px solid #c8c8c8\">");
            blocks(out, inner);
            out.push_str("</blockquote>");
        }
        Block::List { ordered, items } => {
            let tag = if *ordered { "ol" } else { "ul" };
            out.push_str(&format!("<{tag}>"));
            for item in items {
                out.push_str("<li>");
                blocks(out, item);
                out.push_str("</li>");
            }
            out.push_str(&format!("</{tag}>"));
        }
        Block::Table(rows) => {
            out.push_str("<table border=\"1\" cellspacing=\"0\" style=\"border-collapse: collapse\">");
            for row in rows {
                out.push_str("<tr>");
                for c in row {
                    cell(out, c, if c.header { "th" } else { "td" });
                }
                out.push_str("</tr>");
            }
            out.push_str("</table>");
        }
        Block::Columns(cells) => {
            out.push_str("<table role=\"presentation\" border=\"0\" cellspacing=\"0\" cellpadding=\"0\"><tr>");
            for c in cells {
                cell(out, c, "td");
            }
            out.push_str("</tr></table>");
        }
        Block::Section { look, blocks: inner } => {
            let css = look_css(look);
            if css.is_empty() {
                out.push_str("<div>");
            } else {
                out.push_str(&format!("<div style=\"{css}\">"));
            }
            blocks(out, inner);
            out.push_str("</div>");
        }
        Block::Code(text) => {
            out.push_str("<pre>");
            out.push_str(&escape(text));
            out.push_str("</pre>");
        }
        Block::Rule => out.push_str("<hr>"),
    }
}

fn cell(out: &mut String, c: &Cell, tag: &str) {
    let css = look_css(&c.look);
    if css.is_empty() {
        out.push_str(&format!("<{tag}>"));
    } else {
        out.push_str(&format!("<{tag} style=\"{css}\">"));
    }
    blocks(out, &c.blocks);
    out.push_str(&format!("</{tag}>"));
}

fn hex(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2)
}

fn length(l: Length) -> String {
    match l {
        Length::Px(px) => format!("{px}px"),
        Length::Percent(p) => format!("{p}%"),
    }
}

fn align(a: Align) -> &'static str {
    match a {
        Align::Left => "left",
        Align::Center => "center",
        Align::Right => "right",
    }
}

/// A block's look as inline CSS, in the properties the parser reads it from.
fn look_css(look: &Look) -> String {
    let mut css = Vec::new();
    if let Some(c) = look.background {
        css.push(format!("background-color: {}", hex(c)));
    }
    if let Some(a) = look.align {
        css.push(format!("text-align: {}", align(a)));
    }
    if look.place == Some(Align::Center) {
        css.push("margin: 0 auto".to_string());
    }
    if let Some(w) = look.width {
        css.push(format!("width: {}", length(w)));
    }
    if let Some(h) = look.height {
        css.push(format!("height: {h}px"));
    }
    if look.padding != [0; 4] {
        let [t, r, b, l] = look.padding;
        css.push(format!("padding: {t}px {r}px {b}px {l}px"));
    }
    if let Some(v) = look.valign {
        css.push(format!(
            "vertical-align: {}",
            match v {
                VAlign::Top => "top",
                VAlign::Middle => "middle",
                VAlign::Bottom => "bottom",
            }
        ));
    }
    if look.radius != [0; 4] {
        let [a, b, c, d] = look.radius;
        css.push(format!("border-radius: {a}px {b}px {c}px {d}px"));
    }
    if let Some(c) = look.line {
        css.push(format!("border-top: 1px solid {}", hex(c)));
    }
    css.join("; ")
}

/// A run's style as inline CSS; `link` for the text of a link.
fn style_css(s: &Style, link: bool) -> String {
    let mut css = Vec::new();
    if s.bold {
        css.push("font-weight: bold".to_string());
    }
    if s.italic {
        css.push("font-style: italic".to_string());
    }
    let mut lines = Vec::new();
    if s.underline {
        lines.push("underline");
    }
    if s.strike {
        lines.push("line-through");
    }
    if !lines.is_empty() {
        css.push(format!("text-decoration: {}", lines.join(" ")));
    } else if link && s.plain_link {
        css.push("text-decoration: none".to_string());
    }
    if let Some(c) = s.color {
        css.push(format!("color: {}", hex(c)));
    }
    if let Some(size) = s.size {
        css.push(format!("font-size: {size}px"));
    }
    match (s.line_factor, s.line) {
        (Some(f), _) => css.push(format!("line-height: {}", f64::from(f) / 100.0)),
        (None, Some(px)) => css.push(format!("line-height: {px}px")),
        (None, None) => {}
    }
    css.join("; ")
}

fn runs(out: &mut String, inlines: &[Inline]) {
    for i in inlines {
        match i {
            Inline::Text { text, style } => {
                let css = style_css(style, false);
                let text = escape(text);
                let text = if style.code { format!("<code>{text}</code>") } else { text };
                if css.is_empty() {
                    out.push_str(&text);
                } else {
                    out.push_str(&format!("<span style=\"{css}\">{text}</span>"));
                }
            }
            Inline::Link { href, text, style } => {
                let css = style_css(style, true);
                let style_attr = if css.is_empty() { String::new() } else { format!(" style=\"{css}\"") };
                out.push_str(&format!("<a href=\"{}\"{style_attr}>{}</a>", escape(href), escape(text)));
            }
            Inline::Image(image) => img(out, image),
            Inline::Break => out.push_str("<br>"),
        }
    }
}

fn img(out: &mut String, image: &Image) {
    let src = match &image.source {
        ImageSource::Inline(cid) => format!("cid:{cid}"),
        ImageSource::Data { mime, bytes } => format!("data:{mime};base64,{}", base64::engine::general_purpose::STANDARD.encode(bytes)),
        ImageSource::Remote(url) => url.clone(),
    };
    out.push_str(&format!("<img src=\"{}\" alt=\"{}\"", escape(&src), escape(&image.alt)));
    if let Some(w) = image.width {
        match w {
            Length::Px(px) => out.push_str(&format!(" width=\"{px}\"")),
            Length::Percent(p) => out.push_str(&format!(" width=\"{p}%\"")),
        }
    }
    if let Some(h) = image.height {
        out.push_str(&format!(" height=\"{h}\""));
    }
    if image.radius > 0 {
        out.push_str(&format!(" style=\"border-radius: {}px\"", image.radius));
    }
    out.push('>');
}

#[cfg(test)]
mod tests {
    use crate::parse;

    /// Parsing what was written gives the same tree: the original under a reply looks as it
    /// did in the reading pane.
    fn round_trips(html: &str) {
        let first = parse(html);
        let again = parse(&first.to_html());
        assert_eq!(first, again, "written: {}", first.to_html());
    }

    #[test]
    fn a_mail_survives_being_written_and_read_again() {
        round_trips(
            "<p>Beste Alain,</p><p>Dankjewel voor je <b>email</b>.<br>Groet,</p><p><i>Sérgio</i> <a href=\"https://prequre.com\">site</a></p>",
        );
        round_trips(
            "<h2>Kop</h2><ul><li>een</li><li>twee</li></ul><ol><li>drie</li></ol><blockquote><p>eerder</p></blockquote><pre>a  b\nc</pre><hr>",
        );
        round_trips(
            "<div style=\"background-color:#f0f0f0;padding:10px 20px;text-align:center;border-radius:8px\"><p style=\"color:#336699;font-size:18px\">Nieuws</p></div>",
        );
        round_trips("<table><tr><td>links</td><td style=\"width:200px\">rechts</td></tr></table>");
        round_trips("<table border=\"1\"><tr><th>Naam</th><th>Bedrag</th></tr><tr><td>Koffie</td><td>€ 3</td></tr></table>");
        round_trips("<p>Foto: <img src=\"cid:foto@x\" alt=\"foto\" width=\"150\" height=\"110\"> en <img src=\"https://x.nl/a.png\" alt=\"\"></p>");
        round_trips(
            "<p style=\"line-height:1.4\"><span style=\"text-decoration:underline line-through\">weg</span> <a href=\"mailto:a@b.nl\" style=\"text-decoration:none\">mail</a></p>",
        );
    }

    #[test]
    fn nothing_of_the_original_markup_comes_along() {
        let d = parse(
            "<p onclick=\"steal()\">Hoi<script>steal()</script></p><form action=\"https://evil\"><input value=\"x\"></form>\
             <a href=\"javascript:steal()\">klik</a><iframe src=\"https://evil\"></iframe><div style=\"display:none\">verborgen</div>",
        );
        let html = d.to_html();
        for bad in ["onclick", "script", "form", "input", "javascript", "iframe", "verborgen", "evil"] {
            assert!(!html.contains(bad), "{bad} in {html}");
        }
        assert!(html.contains("Hoi") && html.contains("klik"));
    }

    #[test]
    fn text_is_escaped() {
        let d = parse("<p>a &lt;b&gt; &amp; \"c\"</p>");
        assert_eq!(d.to_html(), "<p style=\"margin: 0 0 12px 0\">a &lt;b&gt; &amp; &quot;c&quot;</p>");
    }
}
