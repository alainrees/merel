//! Draws the layout tree of an HTML message with egui's own text engine: paragraphs,
//! headings, lists, quotes, tables, links and pictures, nothing else. There is no browser
//! here, so nothing in a message can run or load; a link opens in the system browser only
//! when clicked, and its real target shows on hover. Pictures on the internet get a
//! placeholder until the person asks for them (see [`crate::remote`]). In the Junk folder the
//! links are switched off, the way Outlook does it: drawn, with their target on hover, but a
//! click does nothing.
//!
//! A message that sets its own colours (a newsletter, a receipt) is drawn the way Outlook
//! draws it: on the white ground it was made for, with its backgrounds, its widths, its
//! columns side by side and its pictures at the size it asked for.

use crate::i18n::tr;
use egui::{Color32, CornerRadius, Margin, RichText, Sense, Stroke, TextWrapMode, Ui, vec2};

use merel_html::{Align, Block, Cell, Document, Image, ImageSource, Inline, Look, Rgb, Style, VAlign};
use merel_mime::InlineImage;
use merel_model::rich::Face;

use crate::Tokens;
use crate::found::{self, Marks};
use crate::remote::{Load, Loads};

/// Body text size, in points.
const TEXT_SIZE: f32 = 14.0;
/// Widest a picture is drawn when the message does not say how wide; taller ones scale down
/// with it.
const MAX_IMAGE: f32 = 800.0;
/// The ground a designed message is drawn on, and its text and link colours where it sets
/// none: Outlook's.
const PAPER: Color32 = Color32::WHITE;
const PAPER_INK: Color32 = Color32::from_rgb(0x1b, 0x1b, 0x1b);
const PAPER_LINK: Color32 = Color32::from_rgb(0x05, 0x63, 0xc1);
const PAPER_PANEL: Color32 = Color32::from_rgb(0xf0, 0xf0, 0xf0);
const PAPER_DIM: Color32 = Color32::from_rgb(0x5f, 0x5f, 0x5f);
/// How far a quoted message sits in, as Outlook indents it.
const QUOTE_INDENT: f32 = 12.0;
/// The text size a browser gives text the message sets no size for, in pixels. A message that
/// does not design its own look is drawn so that this size is the reading pane's own
/// ([`TEXT_SIZE`]) and every size it sets keeps its proportion to it, as Outlook does: an
/// Outlook reply in 12 pt under an iPhone answer in no set size reads as one size.
const BROWSER_TEXT: f32 = 16.0;
/// How far apart the lines of a mail of text are, as a factor of the text size.
const TEXT_LINE: f32 = 1.45;
/// Narrowest a column without a width of its own gets.
const MIN_COLUMN: f32 = 40.0;

/// What the person did in the message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Clicked {
    /// A `mailto:` link: the address (and nothing after a `?`).
    Mailto(String),
}

struct Painter<'a> {
    t: &'a Tokens,
    images: &'a [InlineImage],
    /// Keeps the image cache of one message apart from the next.
    key: &'a str,
    /// Pictures on the internet the person asked for; `None` keeps them all blocked.
    remote: Option<&'a Loads>,
    /// Whether a click on a link opens it; off for a message in the Junk folder.
    links: bool,
    /// The words a search found, to mark; see [`crate::found`].
    found: Option<&'a Marks>,
    /// Text, link, dimmed text and shaded ground where the message sets none: the theme's,
    /// or Outlook's for a designed message.
    ink: Color32,
    link: Color32,
    dim: Color32,
    panel: Color32,
    /// The theme's ground when the message is drawn on it rather than on its own white:
    /// a colour the message sets that would not read on it gives way to `ink` or `link`.
    ground: Option<Color32>,
    /// How text lines up where the block it is in says so.
    align: Align,
    /// What the sizes the message sets are multiplied by (see [`BROWSER_TEXT`]).
    scale: f32,
    /// Whether the app's bold and italic fonts are loaded yet.
    faces: bool,
    /// Rows of columns drawn so far, to name where each remembers its cell heights.
    rows: usize,
    clicked: Option<Clicked>,
}

/// What hovering a switched-off link says, before its target.
pub fn links_off() -> String {
    tr("junk-links-off")
}

/// A short name for a picture's address, the same every time.
fn name_of(url: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut h);
    h.finish()
}

/// Corners rounded as far as the message asked (top left, top right, bottom right, bottom
/// left), within what egui draws.
fn corners([nw, ne, se, sw]: [u16; 4]) -> CornerRadius {
    let r = |v: u16| u8::try_from(v).unwrap_or(u8::MAX);
    CornerRadius { nw: r(nw), ne: r(ne), se: r(se), sw: r(sw) }
}

fn rgb(c: Rgb) -> Color32 {
    Color32::from_rgb(c.0, c.1, c.2)
}

fn margin(padding: [u16; 4]) -> Margin {
    let side = |p: u16| i8::try_from(p).unwrap_or(i8::MAX);
    Margin { top: side(padding[0]), right: side(padding[1]), bottom: side(padding[2]), left: side(padding[3]) }
}

/// Draws `doc`. `key` names the message, so its pictures are cached under their own names;
/// `links` false draws the links but lets no click through; `found` marks what a search found.
#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut Ui,
    t: &Tokens,
    doc: &Document,
    images: &[InlineImage],
    key: &str,
    remote: Option<&Loads>,
    links: bool,
    found: Option<&Marks>,
) -> Option<Clicked> {
    let laid = laid_out(&doc.blocks);
    // Only a message that lays itself out gets its own white ground, in a dark theme too. A
    // mail of text (a reply from a phone, a letter from Outlook) takes the theme's, as
    // Outlook shows it, even where it names its text colour black.
    let designed = on_paper(doc);
    let mut p = Painter {
        t,
        images,
        key,
        remote,
        links,
        found,
        ink: if designed { PAPER_INK } else { t.text },
        link: if designed { PAPER_LINK } else { t.accent_text },
        dim: if designed { PAPER_DIM } else { t.text_dim },
        panel: if designed { PAPER_PANEL } else { t.panel },
        ground: (!designed).then_some(t.reading),
        align: Align::Left,
        scale: if laid { 1.0 } else { TEXT_SIZE / BROWSER_TEXT },
        faces: {
            let (family, _) = crate::fonts::family(Face::Sans, true, false);
            ui.ctx().fonts(|f| f.definitions().families.contains_key(&family))
        },
        rows: 0,
        clicked: None,
    };
    if designed {
        egui::Frame::NONE.fill(PAPER).corner_radius(CornerRadius::same(4)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            // Boxes of a designed message meet, as in a browser; the room between blocks is
            // what the message and `blocks` give it.
            ui.spacing_mut().item_spacing.y = 0.0;
            p.blocks(ui, &doc.blocks);
        });
    } else {
        p.blocks(ui, &doc.blocks);
    }
    if doc.truncated {
        ui.label(RichText::new(tr("message-truncated")).color(t.text_dim).size(12.0));
    }
    p.clicked
}

/// Whether `doc` is drawn on its own white ground: it sets colours and lays itself out.
fn on_paper(doc: &Document) -> bool {
    doc.designed && laid_out(&doc.blocks)
}

/// `color` where it reads at 4.5:1 on `ground` (or there is no theme ground under it),
/// otherwise `fallback`.
fn readable(color: Option<Rgb>, ground: Option<Color32>, fallback: Color32) -> Color32 {
    match (color.map(rgb), ground) {
        (Some(c), Some(g)) if crate::theme::contrast(c, g) < 4.5 => fallback,
        (Some(c), _) => c,
        (None, _) => fallback,
    }
}

/// Whether the message lays itself out as a newsletter does: boxes with a background or a
/// width of their own, or columns side by side. Its sizes are then taken as they are.
fn laid_out(blocks: &[Block]) -> bool {
    blocks.iter().any(|b| match b {
        Block::Columns(_) => true,
        Block::Section { look, blocks } => look.background.is_some() || look.width.is_some() || laid_out(blocks),
        Block::Quote(inner) => laid_out(inner),
        Block::List { items, .. } => items.iter().any(|i| laid_out(i)),
        Block::Table(rows) => rows.iter().flatten().any(|c| c.look.background.is_some() || laid_out(&c.blocks)),
        _ => false,
    })
}

impl Painter<'_> {
    fn blocks(&mut self, ui: &mut Ui, blocks: &[Block]) {
        for (i, b) in blocks.iter().enumerate() {
            // No room after the last block, so a coloured box ends where its content does.
            let gap = |ui: &mut Ui, space: f32| {
                if i + 1 < blocks.len() {
                    ui.add_space(space);
                }
            };
            match b {
                Block::Paragraph(inlines) => {
                    self.inlines(ui, inlines, TEXT_SIZE);
                    gap(ui, 8.0);
                }
                Block::Heading { level, inlines } => {
                    let size = match level {
                        1 => 22.0,
                        2 => 19.0,
                        3 => 17.0,
                        _ => 15.0,
                    };
                    if i > 0 {
                        ui.add_space(4.0);
                    }
                    self.inlines(ui, inlines, size);
                    gap(ui, 6.0);
                }
                // A quoted message, as Outlook draws it: a little further in, without a bar.
                Block::Quote(inner) => {
                    ui.horizontal_top(|ui| {
                        ui.add_space(QUOTE_INDENT);
                        ui.vertical(|ui| self.blocks(ui, inner));
                    });
                    gap(ui, 8.0);
                }
                Block::List { ordered, items } => {
                    for (i, item) in items.iter().enumerate() {
                        ui.horizontal_top(|ui| {
                            let marker = if *ordered { format!("{}.", i + 1) } else { "•".to_string() };
                            ui.add_sized(vec2(22.0, TEXT_SIZE + 4.0), egui::Label::new(RichText::new(marker).size(TEXT_SIZE).color(self.ink)));
                            ui.vertical(|ui| self.blocks(ui, item));
                        });
                    }
                    gap(ui, 4.0);
                }
                Block::Table(rows) => {
                    let columns = rows.iter().map(Vec::len).max().unwrap_or(1).clamp(1, 8);
                    for row in rows {
                        ui.columns(columns, |cols| {
                            for (cell, col) in row.iter().zip(cols.iter_mut()) {
                                self.cell(col, cell);
                            }
                        });
                        ui.add(egui::Separator::default().spacing(4.0));
                    }
                    gap(ui, 6.0);
                }
                Block::Columns(cells) => self.columns(ui, cells),
                Block::Section { look, blocks } => {
                    self.section(ui, look, blocks);
                    // A mail that is text, not a layout, keeps room after a box as after a
                    // paragraph (Outlook's line above the header of an earlier message).
                    if self.scale < 1.0 {
                        gap(ui, 8.0);
                    }
                }
                Block::Code(code) => {
                    egui::Frame::NONE.fill(self.panel).corner_radius(CornerRadius::same(4)).inner_margin(Margin::same(8)).show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(code).monospace().size(13.0).color(self.ink)).wrap());
                    });
                    gap(ui, 8.0);
                }
                Block::Rule => {
                    ui.add(egui::Separator::default().spacing(10.0));
                }
            }
        }
    }

    fn cell(&mut self, ui: &mut Ui, cell: &Cell) {
        let fill = cell.look.background.map(rgb).unwrap_or(if cell.header { self.panel } else { Color32::TRANSPARENT });
        egui::Frame::NONE.fill(fill).inner_margin(Margin::symmetric(4, 2)).show(ui, |ui| self.blocks(ui, &cell.blocks));
    }

    /// A block with a look of its own: as wide as it asks (never wider than there is room
    /// for), placed left, centred or right, on its background, with its padding.
    fn section(&mut self, ui: &mut Ui, look: &Look, blocks: &[Block]) {
        let room = ui.available_width();
        let margin = margin(look.padding);
        let width = match look.width {
            Some(w) => w.of(room) + margin.sum().x,
            None if look.fit => self.natural_width(ui, blocks).map_or(room, |w| w + margin.sum().x),
            None => room,
        }
        .clamp(1.0, room.max(1.0));
        let offset = match look.place.unwrap_or(self.align) {
            Align::Left => 0.0,
            Align::Center => (room - width) / 2.0,
            Align::Right => room - width,
        }
        .max(0.0);
        let inner = (width - margin.sum().x).max(1.0);
        let min_height = (f32::from(look.height.unwrap_or(0)) - margin.sum().y).max(0.0);
        let saved = self.align;
        self.align = look.align.unwrap_or(saved);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.add_space(offset);
            ui.allocate_ui_with_layout(vec2(width, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                let frame = egui::Frame::NONE
                    .fill(look.background.map_or(Color32::TRANSPARENT, rgb))
                    .corner_radius(corners(look.radius))
                    .inner_margin(margin)
                    .show(ui, |ui| {
                        ui.set_width(inner);
                        // A divider is a box with nothing in it but its line.
                        ui.set_min_height(if look.line.is_some() { min_height.max(1.0) } else { min_height });
                        self.blocks(ui, blocks);
                    });
                if let Some(c) = look.line {
                    let r = frame.response.rect;
                    ui.painter().hline(r.x_range(), r.top() + 0.5, Stroke::new(1.0, rgb(c)));
                }
            });
        });
        self.align = saved;
    }

    /// One row of a layout table: its cells side by side at the widths they ask for, the
    /// rest shared by the cells that ask none, each on its background the full height of the
    /// row, its content in the middle unless the cell says otherwise.
    fn columns(&mut self, ui: &mut Ui, cells: &[Cell]) {
        let room = ui.available_width();
        let mut widths: Vec<Option<f32>> = cells.iter().map(|c| c.look.width.map(|w| w.of(room) + margin(c.look.padding).sum().x)).collect();
        let free = widths.iter().filter(|w| w.is_none()).count() as f32;
        let fixed: f32 = widths.iter().flatten().sum();
        let left_over = room - free * MIN_COLUMN;
        if fixed > left_over && fixed > 0.0 {
            let scale = left_over.max(0.0) / fixed;
            widths.iter_mut().flatten().for_each(|w| *w *= scale);
        }
        let fixed: f32 = widths.iter().flatten().sum();
        let share = if free > 0.0 { ((room - fixed) / free).max(MIN_COLUMN) } else { 0.0 };
        let widths: Vec<f32> = widths.into_iter().map(|w| w.unwrap_or(share).max(1.0)).collect();

        // How tall each cell was last time, to sit it in the row now.
        let id = egui::Id::new(("merel-html-row", self.key, self.rows));
        self.rows += 1;
        let before: Vec<f32> = ui.data(|d| d.get_temp(id)).unwrap_or_default();
        let row_height = before.iter().copied().fold(0.0, f32::max);
        let mut heights = Vec::with_capacity(cells.len());
        let mut grounds = Vec::new();
        let saved = self.align;
        let row = ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            for (i, (cell, &width)) in cells.iter().zip(&widths).enumerate() {
                let ground = ui.painter().add(egui::Shape::Noop);
                let was = before.get(i).copied().unwrap_or(row_height);
                let shift = match cell.look.valign.unwrap_or(VAlign::Middle) {
                    VAlign::Top => 0.0,
                    VAlign::Middle => (row_height - was) / 2.0,
                    VAlign::Bottom => row_height - was,
                }
                .max(0.0);
                let margin = margin(cell.look.padding);
                let min_height = (f32::from(cell.look.height.unwrap_or(0)) - margin.sum().y).max(0.0);
                self.align = cell.look.align.unwrap_or(saved);
                let r = ui.allocate_ui_with_layout(vec2(width, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.set_width(width);
                    ui.add_space(shift);
                    egui::Frame::NONE
                        .inner_margin(margin)
                        .show(ui, |ui| {
                            ui.set_width((width - margin.sum().x).max(1.0));
                            ui.set_min_height(min_height);
                            self.blocks(ui, &cell.blocks);
                        })
                        .response
                        .rect
                        .height()
                });
                heights.push(r.inner);
                if let Some(c) = cell.look.background {
                    grounds.push((ground, r.response.rect.x_range(), rgb(c), corners(cell.look.radius)));
                }
            }
        });
        self.align = saved;
        let y = row.response.rect.y_range();
        for (ground, x, color, radius) in grounds {
            ui.painter().set(ground, egui::Shape::rect_filled(egui::Rect::from_x_y_ranges(x, y), radius, color));
        }
        if heights != before {
            ui.data_mut(|d| d.insert_temp(id, heights));
            ui.ctx().request_repaint();
        }
    }

    fn inlines(&mut self, ui: &mut Ui, inlines: &[Inline], size: f32) {
        // Centred or right-aligned text: the room before each line, when it fits on one.
        let indents: Vec<f32> = match self.align {
            Align::Left => Vec::new(),
            align => {
                let room = ui.available_width();
                let widths = self.line_widths(ui, inlines, size);
                // Text too long for one line wraps, and every line it wraps into is centred
                // (or right-aligned) too, as in a browser. egui can do that for one piece of
                // text, so plain text is laid out whole; links, pictures and marked words keep
                // the row-by-row drawing below.
                if widths.iter().any(|&w| w > room)
                    && let Some(job) = self.aligned_job(ui, inlines, size)
                {
                    let place = if align == Align::Right { egui::Align::Max } else { egui::Align::Center };
                    ui.with_layout(egui::Layout::top_down(place), |ui| ui.add(egui::Label::new(job).halign(place).wrap()));
                    return;
                }
                widths
                    .into_iter()
                    .map(|w| {
                        if w > room {
                            0.0
                        } else if align == Align::Center {
                            (room - w) / 2.0
                        } else {
                            room - w
                        }
                    })
                    .collect()
            }
        };
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let mut line = 0;
            // Nothing drawn yet on this line, and the style of the last text: a line break on
            // an empty line leaves a blank line as tall as the text, as `<br><br>` does in a
            // browser, where an empty row would otherwise take no room at all.
            let mut empty = true;
            let mut last = Style::default();
            if let Some(&indent) = indents.first() {
                ui.add_space(indent);
            }
            for inline in inlines {
                match inline {
                    Inline::Text { style, .. } | Inline::Link { style, .. } if style.size != Some(0) => {
                        last = *style;
                        empty = false;
                    }
                    Inline::Image(_) => empty = false,
                    _ => {}
                }
                match inline {
                    Inline::Text { style, .. } | Inline::Link { style, .. } if style.size == Some(0) => {}
                    Inline::Text { text, style } => match self.found.and_then(|f| f.get(text)) {
                        Some(marks) => {
                            for (piece, hit) in found::pieces(text, marks) {
                                let rich = self.rich(piece, *style, size);
                                let (rich, ink) =
                                    if hit { (rich.background_color(self.t.found), self.t.on_found) } else { (rich, self.ink_of(*style)) };
                                self.put(ui, rich, ink, *style, false, Sense::hover());
                            }
                        }
                        None => {
                            self.put(ui, self.rich(text, *style, size), self.ink_of(*style), *style, false, Sense::hover());
                        }
                    },
                    Inline::Link { href, text, style } if !self.links => {
                        self.put(ui, self.rich(text, *style, size), self.dim, *style, true, Sense::hover())
                            .on_hover_text(format!("{}: {href}", links_off()));
                    }
                    Inline::Link { href, text, style } => {
                        let mut rich = self.rich(text, *style, size);
                        let mut ink = self.readable(style.color, self.link);
                        // A link with a word found in it is marked whole, so it stays one link.
                        if self.found.is_some_and(|f| f.contains_key(text)) {
                            rich = rich.background_color(self.t.found);
                            ink = self.t.on_found;
                        }
                        let r = self
                            .put(ui, rich, ink, *style, !style.plain_link, Sense::click())
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(href);
                        if r.clicked() {
                            self.open(ui, href);
                        }
                    }
                    Inline::Image(image) => self.image(ui, image),
                    Inline::Break => {
                        if empty {
                            ui.add(egui::Label::new(self.rich(" ", last, size)));
                        }
                        empty = true;
                        ui.end_row();
                        line += 1;
                        if let Some(&indent) = indents.get(line) {
                            ui.add_space(indent);
                        }
                    }
                }
            }
        });
    }

    /// `inlines` as one piece of text, to wrap into aligned lines, when they are
    /// only text in plain colours (no link, picture, underline or word a search found).
    fn aligned_job(&self, ui: &Ui, inlines: &[Inline], size: f32) -> Option<egui::text::LayoutJob> {
        let mut job = egui::text::LayoutJob::default();
        for inline in inlines {
            match inline {
                Inline::Text { style, .. } if style.size == Some(0) => {}
                Inline::Text { text, style } if !style.underline && !style.strike && !self.found.is_some_and(|f| f.contains_key(text)) => {
                    self.rich(text, *style, size).color(self.ink_of(*style)).append_to(
                        &mut job,
                        ui.style(),
                        egui::FontSelection::Default,
                        egui::Align::Min,
                    );
                }
                Inline::Break => job.append("\n", 0.0, egui::TextFormat::default()),
                _ => return None,
            }
        }
        job.wrap.max_width = ui.available_width();
        Some(job)
    }

    /// How wide each line of `inlines` is, written out without wrapping.
    fn line_widths(&mut self, ui: &Ui, inlines: &[Inline], size: f32) -> Vec<f32> {
        let mut widths = vec![0.0];
        for inline in inlines {
            let w = match inline {
                Inline::Text { style, .. } | Inline::Link { style, .. } if style.size == Some(0) => 0.0,
                Inline::Text { text, style } | Inline::Link { text, style, .. } => {
                    egui::WidgetText::from(self.rich(text, *style, size))
                        .into_galley(ui, Some(TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Body)
                        .size()
                        .x
                }
                Inline::Image(image) => self.picture(image).map_or(0.0, |(uri, bytes)| {
                    let room = ui.available_width();
                    self.sized(egui::Image::from_bytes(uri, bytes), image, room)
                        .load_and_calc_size(ui, vec2(room, f32::INFINITY))
                        .map_or(0.0, |s| s.x)
                }),
                Inline::Break => {
                    widths.push(0.0);
                    continue;
                }
            };
            if let Some(last) = widths.last_mut() {
                *last += w;
            }
        }
        widths
    }

    /// How wide `blocks` are when nothing in them wraps, when that can be known: text,
    /// pictures and boxes of a known width. `None` for anything that takes the width there is.
    fn natural_width(&mut self, ui: &Ui, blocks: &[Block]) -> Option<f32> {
        let mut widest: f32 = 0.0;
        for b in blocks {
            let w = match b {
                Block::Paragraph(inlines) => self.line_widths(ui, inlines, TEXT_SIZE).into_iter().fold(0.0, f32::max),
                Block::Section { look, blocks } => {
                    let pad = margin(look.padding).sum().x;
                    match look.width {
                        Some(merel_html::Length::Px(px)) => f32::from(px) + pad,
                        Some(merel_html::Length::Percent(_)) => return None,
                        None if look.fit => self.natural_width(ui, blocks)? + pad,
                        None => return None,
                    }
                }
                _ => return None,
            };
            widest = widest.max(w);
        }
        Some(widest)
    }

    fn ink_of(&self, style: Style) -> Color32 {
        self.readable(style.color, self.ink)
    }

    /// The colour the message sets, or `fallback` where it sets none or where it would not
    /// read on the theme's ground (black text in a dark theme).
    fn readable(&self, color: Option<Rgb>, fallback: Color32) -> Color32 {
        readable(color, self.ground, fallback)
    }

    fn rich(&self, text: &str, style: Style, size: f32) -> RichText {
        let size = style.size.map_or(size, |s| f32::from(s) * self.scale);
        let mut r = RichText::new(text).size(size);
        if (style.bold || style.italic) && !style.code && self.faces {
            let (family, slant) = crate::fonts::family(Face::Sans, style.bold, style.italic);
            r = r.family(family);
            if slant {
                r = r.italics();
            }
        } else {
            if style.bold {
                r = r.strong();
            }
            if style.italic {
                r = r.italics();
            }
        }
        match style.line {
            Some(line) => r = r.line_height(Some(f32::from(line) * self.scale)),
            // A mail of text gets Outlook's even, open lines where it sets none.
            None if self.scale < 1.0 => r = r.line_height(Some((size * TEXT_LINE).round())),
            None => {}
        }
        if style.code {
            r = r.monospace().background_color(self.panel);
        }
        r
    }

    /// Draws a run of text in `ink`, underlined when `underline` or its style says so. With a
    /// line height of the message's own, egui would draw the underline at the foot of the
    /// taller line, far below the letters, so the lines are drawn here, under the letters.
    fn put(&self, ui: &mut Ui, rich: RichText, ink: Color32, style: Style, underline: bool, sense: Sense) -> egui::Response {
        let (under, strike) = (underline || style.underline, style.strike);
        let rich = rich.color(ink);
        if (style.line.is_none() && self.scale >= 1.0) || !(under || strike) {
            let rich = if under { rich.underline() } else { rich };
            let rich = if strike { rich.strikethrough() } else { rich };
            return ui.add(egui::Label::new(rich).sense(sense).wrap());
        }
        let (pos, galley, response) = egui::Label::new(rich).sense(sense).wrap().layout_in_ui(ui);
        if ui.is_rect_visible(response.rect) {
            let painter = ui.painter();
            for row in &galley.rows {
                let Some(first) = row.row.glyphs.first() else { continue };
                let rect = row.rect_without_leading_space().translate(pos.to_vec2());
                let baseline = pos.y + row.pos.y + first.pos.y;
                let stroke = Stroke::new(1.0, ink);
                if under {
                    painter.hline(rect.x_range(), baseline + 2.0, stroke);
                }
                if strike {
                    painter.hline(rect.x_range(), baseline - first.font_ascent * 0.3, stroke);
                }
            }
            let text = galley.text().to_string();
            painter.galley(pos, galley, ink);
            response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, &text));
        }
        response
    }

    fn open(&mut self, ui: &Ui, href: &str) {
        let lower = href.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("mailto:") {
            let address = href.get(href.len() - rest.len()..).unwrap_or("").split('?').next().unwrap_or("").to_string();
            self.clicked = Some(Clicked::Mailto(address));
        } else if lower.starts_with("http://") || lower.starts_with("https://") {
            ui.ctx().open_url(egui::OpenUrl::new_tab(href));
        }
    }

    /// The name and bytes of a picture that can be drawn now; `None` for one that is
    /// missing, blocked, loading or broken.
    fn picture(&self, image: &Image) -> Option<(String, std::sync::Arc<[u8]>)> {
        match &image.source {
            ImageSource::Inline(cid) => {
                self.images.iter().find(|i| i.cid == *cid).map(|i| (format!("bytes://merel/{}/cid/{cid}", self.key), i.bytes.clone()))
            }
            // Each picture is named after what it is, never after its place among the pictures
            // drawn so far: the pictures of a message arrive one by one, and a name that moved
            // to another picture would show the one cached under it.
            ImageSource::Data { bytes, .. } => Some((format!("bytes://merel/{}/data/{:p}", self.key, bytes.as_ptr()), bytes.clone())),
            ImageSource::Remote(url) => match self.remote.and_then(|r| r.get(url)) {
                Some(Load::Ready(bytes)) => Some((format!("bytes://merel/{}/remote/{:016x}", self.key, name_of(url)), bytes.clone())),
                _ => None,
            },
        }
    }

    /// `widget` at the size the message asked for, never wider than `room`: both sides as
    /// given, or one side with the other following the picture; its own size otherwise.
    fn sized<'i>(&self, widget: egui::Image<'i>, image: &Image, room: f32) -> egui::Image<'i> {
        let width = image.width.map(|w| w.of(room));
        let height = image.height.map(f32::from);
        match (width, height) {
            (Some(w), Some(h)) => {
                let scale = (room / w).min(1.0);
                widget.fit_to_exact_size(vec2(w * scale, h * scale)).maintain_aspect_ratio(false)
            }
            (Some(w), None) => widget.fit_to_exact_size(vec2(w.min(room), f32::INFINITY)),
            (None, Some(h)) => widget.fit_to_exact_size(vec2(room, h)),
            (None, None) => widget.fit_to_original_size(1.0).max_width(room.min(MAX_IMAGE)),
        }
    }

    fn image(&mut self, ui: &mut Ui, image: &Image) {
        let Some((uri, bytes)) = self.picture(image) else {
            let what = match &image.source {
                ImageSource::Inline(_) | ImageSource::Data { .. } => "image-missing",
                ImageSource::Remote(url) => match self.remote.and_then(|r| r.get(url)) {
                    None => "image-blocked",
                    Some(Load::Pending) => "image-loading",
                    Some(_) => "image-failed",
                },
            };
            return self.placeholder(ui, &tr(what), &image.alt);
        };
        let radius = if image.radius > 0 { corners([image.radius; 4]) } else { CornerRadius::same(2) };
        let mut widget = self.sized(egui::Image::from_bytes(uri, bytes), image, ui.available_width()).corner_radius(radius);
        if !image.alt.is_empty() {
            widget = widget.alt_text(&image.alt);
        }
        let r = ui.add(widget);
        if !image.alt.is_empty() {
            r.on_hover_text(&image.alt);
        }
    }

    fn placeholder(&self, ui: &mut Ui, what: &str, alt: &str) {
        egui::Frame::NONE
            .fill(self.t.panel)
            .stroke(Stroke::new(1.0, self.t.border))
            .corner_radius(CornerRadius::same(3))
            .inner_margin(Margin::symmetric(8, 4))
            .show(ui, |ui| {
                let text = if alt.is_empty() { what.to_string() } else { format!("{what}: {alt}") };
                ui.label(RichText::new(text).size(12.0).color(self.t.text_dim));
            });
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use egui_kittest::kittest::Queryable;

    use super::*;

    #[test]
    fn links_are_drawn_and_a_mail_link_asks_for_the_compose_window() {
        let doc = merel_html::parse(
            r#"<h1>Kop</h1><p>Zie <a href="https://example.nl">de site</a> of <a href="mailto:sanne@example.org?subject=x">mail Sanne</a>.</p>
            <ul><li>een</li><li>twee</li></ul><table><tr><th>A</th><th>B</th></tr><tr><td>1</td><td>2</td></tr></table>
            <blockquote>citaat</blockquote><pre>code</pre><img src="https://t.example/p.gif" alt="pixel">"#,
        );
        let clicked = Rc::new(RefCell::new(None));
        let seen = clicked.clone();
        let t = Tokens::light();
        let mut h = egui_kittest::Harness::builder().with_size(vec2(900.0, 700.0)).build_ui(move |ui| {
            if let Some(c) = show(ui, &t, &doc, &[], "m1", None, true, None) {
                *seen.borrow_mut() = Some(c);
            }
        });
        h.run();
        for label in ["Kop", "de site", "een", "twee", "A", "2", "citaat", "code"] {
            assert!(h.query_by_label(label).is_some(), "{label} is drawn");
        }
        assert!(h.query_by_label_contains("geblokkeerd: pixel").is_some(), "a remote picture is a placeholder");
        h.get_by_label("mail Sanne").click();
        h.run();
        assert_eq!(*clicked.borrow(), Some(Clicked::Mailto("sanne@example.org".into())));
    }

    #[test]
    fn an_empty_line_between_breaks_keeps_its_room_and_line_height_spreads_the_lines() {
        // As a confirmation from the Chamber of Commerce writes it: blocks apart by <br><br>,
        // a heading in bold right above its lines, and room between the lines.
        let tight = merel_html::parse(r#"<p>Ontvangen.<br>Wat nu?<br>Lijn</p>"#);
        let loose = merel_html::parse(r#"<p style="line-height:1.6">Ontvangen.<br><br><b>Wat nu?</b><br>Lijn</p>"#);
        let top = |doc: Document, label: &'static str| {
            let t = Tokens::light();
            let mut h = egui_kittest::Harness::builder().with_size(vec2(600.0, 400.0)).build_ui(move |ui| {
                show(ui, &t, &doc, &[], "m1", None, true, None);
            });
            h.run();
            h.get_by_label(label).rect().top() - h.get_by_label("Ontvangen.").rect().top()
        };
        let (a, b) = (top(tight.clone(), "Wat nu?"), top(tight, "Lijn"));
        let (c, d) = (top(loose.clone(), "Wat nu?"), top(loose, "Lijn"));
        // A mail of text already has open lines (`TEXT_LINE`); 1.6 spreads them further.
        assert!(c > 2.0 * a, "a blank line, each line spread: {a} then {c}");
        assert!(d - c > (b - a) * 1.05, "lines further apart with line-height 1.6: {} vs {}", d - c, b - a);
    }

    #[test]
    fn a_mail_of_text_takes_the_dark_theme_and_its_black_text_turns_light() {
        // An iPhone reply over an Outlook mail names its text black (MsoNormal), but it is a
        // mail of text: it is drawn on the theme's ground, as Outlook does in dark mode.
        let reply = merel_html::parse(include_str!("../../html/testdata/iphone-reply.html"));
        assert!(reply.designed && !on_paper(&reply));
        let dark = Tokens::dark();
        let black = Some(merel_html::Rgb(0, 0, 0));
        assert_eq!(readable(black, Some(dark.reading), dark.text), dark.text);
        let red = Some(merel_html::Rgb(0xff, 0x6b, 0x6b));
        assert_eq!(readable(red, Some(dark.reading), dark.text), Color32::from_rgb(0xff, 0x6b, 0x6b), "a colour that reads stays");
        assert_eq!(readable(black, None, PAPER_INK), Color32::BLACK, "on its own white, black stays black");
        // A newsletter keeps its own white ground.
        let news = merel_html::parse(r#"<table width="600" style="background:#ffffff"><tr><td style="color:#333">Nieuws</td></tr></table>"#);
        assert!(on_paper(&news));
    }

    #[test]
    fn remote_pictures_follow_what_the_loader_knows() {
        let doc = merel_html::parse(r#"<p><img src="https://t.example/a.png" alt="eerste"> <img src="https://t.example/b.png" alt="tweede"></p>"#);
        let mut loads = Loads::new();
        loads.insert("https://t.example/a.png".into(), Load::Pending);
        loads.insert("https://t.example/b.png".into(), Load::Failed);
        let t = Tokens::light();
        let mut h = egui_kittest::Harness::builder().with_size(vec2(600.0, 300.0)).build_ui(move |ui| {
            show(ui, &t, &doc, &[], "m2", Some(&loads), true, None);
        });
        h.run();
        assert!(h.query_by_label_contains("laden…: eerste").is_some());
        assert!(h.query_by_label_contains("kon niet worden geladen: tweede").is_some());
        assert!(h.query_by_label_contains("geblokkeerd").is_none());
    }

    #[test]
    fn the_words_a_search_found_are_drawn_apart_on_their_ground() {
        let doc = merel_html::parse("<p>Hierbij de <b>facturen</b> van oktober.</p>");
        let mut found = Marks::new();
        found.insert("facturen".into(), std::iter::once(0..8).collect());
        let t = Tokens::light();
        let mut h = egui_kittest::Harness::builder().with_size(vec2(600.0, 200.0)).build_ui(move |ui| {
            show(ui, &t, &doc, &[], "m4", None, true, Some(&found));
        });
        h.run();
        assert!(h.query_by_label("facturen").is_some());
        assert!(h.query_by_label("Hierbij de ").is_some(), "the rest stays as it was");
    }

    fn png(w: u32, h: u32) -> std::sync::Arc<[u8]> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(w, h, image::Rgba([0x40, 0x80, 0xc0, 255])).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner().into()
    }

    #[test]
    fn each_picture_from_the_internet_keeps_its_own_image_whatever_order_they_arrive_in() {
        // The banner arrives after a smaller picture further down. It used to be drawn with
        // the picture that arrived first, stretched (LALAL.AI's Halloween banner showed as
        // "Download for Windows").
        let doc = merel_html::parse(
            r#"<p><img src="https://t.example/banner.png" alt="banner"></p><p><img src="https://t.example/windows.png" alt="windows"></p>"#,
        );
        let mut loads = Loads::new();
        loads.insert("https://t.example/banner.png".into(), Load::Pending);
        loads.insert("https://t.example/windows.png".into(), Load::Ready(png(40, 20)));
        let t = Tokens::light();
        let mut h = egui_kittest::Harness::builder().with_size(vec2(700.0, 400.0)).build_ui_state(
            move |ui, loads: &mut Loads| {
                egui_extras::install_image_loaders(ui.ctx());
                show(ui, &t, &doc, &[], "m6", Some(loads), true, None);
            },
            loads,
        );
        for _ in 0..4 {
            h.run();
        }
        h.state_mut().insert("https://t.example/banner.png".into(), Load::Ready(png(120, 30)));
        for _ in 0..4 {
            h.run();
        }
        let banner = h.get_by_label("banner").rect();
        let windows = h.get_by_label("windows").rect();
        assert!((banner.width() - 120.0).abs() < 0.5 && (banner.height() - 30.0).abs() < 0.5, "the banner's own image: {banner:?}");
        assert!((windows.width() - 40.0).abs() < 0.5 && (windows.height() - 20.0).abs() < 0.5, "{windows:?}");
    }

    #[test]
    fn a_newsletter_draws_its_pictures_at_their_size_beside_their_text() {
        // A 120 px picture the message asks to show at 60 px, beside its title, as Outlook
        // draws Freelance.nl's matches.
        use base64::Engine as _;
        let png = {
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbaImage::from_pixel(120, 120, image::Rgba([0xec, 0x7a, 0x31, 255])).write_to(&mut out, image::ImageFormat::Png).unwrap();
            base64::engine::general_purpose::STANDARD.encode(out.into_inner())
        };
        let doc = merel_html::parse(&format!(
            r##"<table width="100%" bgcolor="#ffffff"><tr><td width="60" style="padding-left:32px"><img src="data:image/png;base64,{png}" width="60" height="60" alt="icoon"></td>
            <td style="padding-left:24px"><a href="https://example.nl/1" style="color:#ec6a1f;text-decoration:none">GRC Specialist</a></td></tr></table>"##
        ));
        assert!(doc.designed);
        let t = Tokens::light();
        let mut h = egui_kittest::Harness::builder().with_size(vec2(700.0, 300.0)).build_ui(move |ui| {
            egui_extras::install_image_loaders(ui.ctx());
            show(ui, &t, &doc, &[], "m5", None, true, None);
        });
        for _ in 0..4 {
            h.run();
        }
        let icon = h.get_by_label("icoon").rect();
        assert!((icon.width() - 60.0).abs() < 0.5 && (icon.height() - 60.0).abs() < 0.5, "drawn at 60 px: {icon:?}");
        let title = h.get_by_label("GRC Specialist").rect();
        assert!(title.left() >= icon.right() + 24.0, "beside the picture: {title:?} {icon:?}");
        assert!((title.center().y - icon.center().y).abs() < 2.0, "in the middle of the row: {title:?} {icon:?}");
    }

    #[test]
    fn switched_off_links_are_drawn_but_a_click_does_nothing() {
        let doc = merel_html::parse(r#"<p><a href="mailto:sanne@example.org">mail Sanne</a></p>"#);
        let clicked = Rc::new(RefCell::new(None));
        let seen = clicked.clone();
        let t = Tokens::light();
        let mut h = egui_kittest::Harness::builder().with_size(vec2(600.0, 300.0)).build_ui(move |ui| {
            if let Some(c) = show(ui, &t, &doc, &[], "m3", None, false, None) {
                *seen.borrow_mut() = Some(c);
            }
        });
        h.run();
        h.get_by_label("mail Sanne").click();
        h.run();
        assert_eq!(*clicked.borrow(), None);
    }

    #[test]
    fn big_text_gets_a_line_of_its_size_and_a_centred_heading_stays_centred_when_it_wraps() {
        // A LinkedIn digest: "116" at 64 px ran through "profielweergaven" under it, the
        // heading and the line under it overlapped, and that line, too long for one row, went
        // to the left instead of staying centred. Outlook draws all three apart and centred.
        let doc = merel_html::parse(include_str!("../../html/testdata/linkedin.html"));
        for width in [900.0, 420.0] {
            let t = Tokens::light();
            let doc = doc.clone();
            let mut h = egui_kittest::Harness::builder().with_size(vec2(width, 1200.0)).build_ui(move |ui| {
                show(ui, &t, &doc, &[], "linkedin", None, true, None);
            });
            for _ in 0..4 {
                h.run();
            }
            let number = h.get_by_label("116").rect();
            let views = h.get_by_label("profielweergaven").rect();
            assert!(number.height() >= 64.0, "a line as tall as 64 px text: {number:?}");
            assert!(views.top() >= number.bottom() - 0.5, "the number stays above its word at {width}: {number:?} {views:?}");
            let title = h.get_by_label("Uw profiel is indrukwekkend").rect();
            let line = h.get_by_label("Uw Premium-abonnement kan u helpen uw profiel te versterken.").rect();
            assert!(line.top() >= title.bottom() - 0.5, "the heading stays above its line at {width}: {title:?} {line:?}");
            assert!((line.center().x - title.center().x).abs() < 1.0, "both centred at {width}: {title:?} {line:?}");
            assert!((views.center().x - number.center().x).abs() < 1.0, "{number:?} {views:?}");
        }
    }
}
