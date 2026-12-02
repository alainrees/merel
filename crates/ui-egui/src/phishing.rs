//! The card over a message with signs of phishing: what Merel saw, the advice, and what the
//! person can do about it: say it is nothing ("Dit is geen phishing"), block the sender, or
//! report the message. Signs the person waved away for a sender leave only a quiet line, with
//! the way to be warned again.

use egui::{CornerRadius, Margin, RichText, Stroke, Ui, vec2};
use merel_engine::junk::PhishingSigns;
use merel_model::Warning;

use crate::Tokens;
use crate::helder::{self, Icon};
use crate::i18n::{tr, tr_args};

/// What the person chose on the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    NotPhishing,
    Block,
    Report,
    WarnAgain,
}

/// The icon of a sign, so the list reads at a glance.
fn icon_of(w: &Warning) -> Icon {
    match w {
        Warning::Impersonation { .. } => Icon::User,
        Warning::LookalikeDomain { .. } => Icon::Globe,
        Warning::Unauthenticated { .. } => Icon::ShieldAlert,
        Warning::MisleadingLink { .. } => Icon::Link,
        Warning::RiskyAttachment { .. } | Warning::MacroAttachment { .. } => Icon::Paperclip,
    }
}

/// The label of the button that waves the signs away.
pub fn not_phishing_label() -> String {
    tr("not-phishing")
}

/// The label of the link that brings the waved signs back.
pub fn warn_again_label() -> String {
    tr("phishing-warn-again")
}

/// The card, or the quiet line when every sign was waved away; nothing when there are no signs.
pub fn card(ui: &mut Ui, t: &Tokens, signs: &PhishingSigns, sender: &str) -> Option<Choice> {
    let mut choice = None;
    if signs.shown.is_empty() {
        if !signs.waved.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.add(Icon::ShieldCheck.image(16.0, t.success));
                let text = RichText::new(tr_args("phishing-waved", &[("sender", sender.into())])).size(12.0).color(t.text_dim);
                ui.add(egui::Label::new(text).wrap_mode(egui::TextWrapMode::Extend));
                let r =
                    ui.add(egui::Button::new(RichText::new(warn_again_label()).size(12.0).color(t.accent_text)).frame_when_inactive(false).small());
                if r.on_hover_text(tr("phishing-warn-again-hint")).clicked() {
                    choice = Some(Choice::WarnAgain);
                }
            });
            ui.add_space(8.0);
        }
        return choice;
    }
    let frame = egui::Frame::new()
        .fill(t.danger)
        .stroke(Stroke::new(1.0, t.flag.gamma_multiply(0.45)))
        .corner_radius(CornerRadius::same(helder::CARD_RADIUS))
        .inner_margin(Margin { left: 16, right: 16, top: 12, bottom: 12 });
    let response = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 6.0;
        ui.horizontal(|ui| {
            ui.add(Icon::ShieldAlert.image(22.0, t.flag));
            ui.add(egui::Label::new(RichText::new(crate::phishing_title()).size(15.0).strong().color(t.text)).wrap());
        });
        for w in &signs.shown {
            ui.horizontal(|ui| {
                ui.add_space(30.0);
                ui.add(icon_of(w).image(16.0, t.text_dim));
                ui.add(egui::Label::new(RichText::new(w.text()).size(13.0).color(t.text)).wrap());
            });
        }
        let note = if signs.unverified_trust {
            Some(tr_args("phishing-unverified-trust", &[("sender", sender.into())]))
        } else if !signs.verified && signs.shown.iter().any(|w| w.trust_key().is_some()) {
            Some(tr_args("phishing-unverified", &[("sender", sender.into())]))
        } else {
            None
        };
        ui.horizontal(|ui| {
            ui.add_space(30.0);
            ui.vertical(|ui| {
                ui.add(egui::Label::new(RichText::new(tr("phishing-advice")).size(12.0).color(t.text_dim)).wrap());
                if let Some(note) = note {
                    ui.add(egui::Label::new(RichText::new(note).size(12.0).color(t.text_dim)).wrap());
                }
                ui.add_space(4.0);
                // The buttons wrap to a next line when the pane is narrow; they never overlap.
                helder::secondary(ui, t, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                        let button = |ui: &mut Ui, icon: Icon, text: String| {
                            ui.add(egui::Button::image_and_text(icon.image(16.0, t.text), RichText::new(text).size(13.0).color(t.text)))
                        };
                        if signs.can_wave() {
                            let hint = tr_args("not-phishing-hint", &[("sender", sender.into())]);
                            if button(ui, Icon::ShieldCheck, not_phishing_label()).on_hover_text(hint).clicked() {
                                choice = Some(Choice::NotPhishing);
                            }
                        }
                        if button(ui, Icon::Ban, tr("block-sender")).on_hover_text(tr("block-sender-hint")).clicked() {
                            choice = Some(Choice::Block);
                        }
                        if button(ui, Icon::Flag, tr("report-menu")).on_hover_text(tr("report-hint")).clicked() {
                            choice = Some(Choice::Report);
                        }
                    });
                });
            });
        });
    });
    // A red edge down the left side, inside the rounded corners, as Outlook marks a warning.
    let r = response.response.rect;
    let bar = egui::Rect::from_min_max(r.min + vec2(0.0, 0.0), egui::pos2(r.min.x + 4.0, r.max.y));
    ui.painter().rect_filled(bar, CornerRadius { nw: helder::CARD_RADIUS, sw: helder::CARD_RADIUS, ne: 0, se: 0 }, t.flag);
    ui.add_space(8.0);
    choice
}
