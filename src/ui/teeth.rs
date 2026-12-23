//! Tooth layout of the Acquisition screen, arranged like the reference: upper
//! teeth, bitewing positions and lower teeth, each slot showing the latest image
//! taken there. The positions picked are shot in the order they were picked.

use super::{t, theme, viewer};
use eframe::egui::{self, vec2, Align2, Color32, FontId, Sense, Stroke, TextureHandle, Ui};
use std::collections::HashMap;

/// A position: an FDI tooth number, or 100 + quadrant side (10 right, 20 left)
/// + tooth for a bitewing.
pub type Spot = u8;

/// Rows as seen facing the patient (their right on the left).
const ADULT: [[Spot; 16]; 3] = [
    [18, 17, 16, 15, 14, 13, 12, 11, 21, 22, 23, 24, 25, 26, 27, 28],
    [118, 117, 116, 115, 114, 113, 112, 111, 121, 122, 123, 124, 125, 126, 127, 128],
    [48, 47, 46, 45, 44, 43, 42, 41, 31, 32, 33, 34, 35, 36, 37, 38],
];
const CHILD: [[Spot; 10]; 3] = [
    [55, 54, 53, 52, 51, 61, 62, 63, 64, 65],
    [115, 114, 113, 112, 111, 121, 122, 123, 124, 125],
    [85, 84, 83, 82, 81, 71, 72, 73, 74, 75],
];

/// The name shown on a slot and stored with its image.
pub fn label(spot: Spot) -> String {
    match spot {
        111..=118 => format!("RB{}", spot - 110),
        121..=128 => format!("LB{}", spot - 120),
        n => n.to_string(),
    }
}

/// The position a stored image description (`Tooth 16`) names.
pub fn parse(description: &str) -> Option<Spot> {
    let name = description.strip_prefix("Tooth ")?;
    ADULT.iter().flatten().chain(CHILD.iter().flatten()).copied().find(|&s| label(s) == name)
}

#[derive(Default)]
pub struct Teeth {
    /// Patient (primary key) the choice belongs to.
    patient: Option<i64>,
    pub child: bool,
    selected: Vec<Spot>,
    done: Vec<Spot>,
    /// Latest image per position; None until (re)read from the database.
    pub images: Option<HashMap<Spot, TextureHandle>>,
}

impl Teeth {
    /// Forgets the choice when another patient is in the chair.
    pub fn follow(&mut self, patient: Option<i64>) {
        if self.patient != patient {
            *self = Teeth { patient, child: self.child, ..Teeth::default() };
        }
    }

    /// The position the next exposure is for.
    pub fn next(&self) -> Option<Spot> {
        self.selected.iter().copied().find(|n| !self.done.contains(n))
    }

    pub fn mark_done(&mut self, spot: Spot) {
        self.done.push(spot);
        self.images = None;
    }

    /// Picks or drops a position; one already shot is queued again.
    pub fn toggle(&mut self, spot: Spot) {
        if self.done.contains(&spot) {
            self.done.retain(|&n| n != spot);
        } else if self.selected.contains(&spot) {
            self.selected.retain(|&n| n != spot);
        } else {
            self.selected.push(spot);
        }
    }

    pub fn any_selected(&self) -> bool {
        !self.selected.is_empty()
    }

    pub fn clear(&mut self) {
        self.selected.clear();
        self.done.clear();
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let rows: [&[Spot]; 3] = if self.child {
            [&CHILD[0], &CHILD[1], &CHILD[2]]
        } else {
            [&ADULT[0], &ADULT[1], &ADULT[2]]
        };
        let count = rows[0].len();
        let (gap, middle) = (3.0, 10.0);
        let width = ((ui.available_width() - middle - gap * count as f32) / count as f32).clamp(28.0, 64.0);
        let size = vec2(width, (width * 1.6).clamp(56.0, 92.0));
        let next = self.next();
        let mut clicked = None;
        for row in rows {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (i, &spot) in row.iter().enumerate() {
                    if i == count / 2 {
                        ui.add_space(middle);
                    }
                    let name = label(spot);
                    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
                    let selected = self.selected.contains(&spot);
                    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, &name));
                    let visuals = ui.style().interact_selectable(&response, selected);
                    let painter = ui.painter();
                    painter.rect_filled(rect, 4.0, visuals.weak_bg_fill);
                    if let Some(image) = self.images.as_ref().and_then(|m| m.get(&spot)) {
                        let inner = rect.shrink(2.0);
                        let area = egui::Rect::from_min_max(inner.min, egui::pos2(inner.max.x, inner.max.y - 16.0));
                        let natural = image.size_vec2();
                        let fit = (area.width() / natural.x).min(area.height() / natural.y);
                        egui::Image::from_texture((image.id(), natural * fit)).paint_at(ui, egui::Rect::from_center_size(area.center(), natural * fit));
                    }
                    let painter = ui.painter();
                    painter.text(rect.center_bottom() - vec2(0.0, 2.0), Align2::CENTER_BOTTOM, &name, FontId::proportional(13.0), visuals.text_color());
                    let stroke = if next == Some(spot) {
                        Stroke::new(3.0, theme::accent())
                    } else if self.done.contains(&spot) {
                        Stroke::new(2.0, Color32::from_rgb(0x4c, 0xc3, 0x6b))
                    } else if selected {
                        Stroke::new(1.5, theme::accent())
                    } else {
                        Stroke::new(1.0, theme::muted())
                    };
                    painter.rect_stroke(rect, 4.0, stroke, egui::StrokeKind::Inside);
                    if response.clicked() {
                        clicked = Some(spot);
                    }
                }
            });
        }
        if let Some(spot) = clicked {
            self.toggle(spot);
        }
        ui.add_space(6.0);
        match self.next() {
            Some(spot) => ui.label(egui::RichText::new(format!("{} {}", t("Next exposure: tooth"), label(spot))).size(18.0).strong()),
            None if self.selected.is_empty() => ui.label(egui::RichText::new(t("Pick the teeth to scan, in the order you will shoot them.")).color(theme::muted())),
            None => ui.label(egui::RichText::new(t("All selected teeth are captured.")).strong()),
        };
    }
}

/// Small texture of a captured image for a slot.
pub fn slot_texture(ctx: &egui::Context, key: i64, image: &lumodent::image::Image) -> TextureHandle {
    ctx.load_texture(format!("slot-{key}"), viewer::thumbnail(image, 128), egui::TextureOptions::LINEAR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn teeth_are_shot_in_the_order_picked_and_can_be_retaken() {
        let mut teeth = Teeth::default();
        teeth.toggle(36);
        teeth.toggle(11);
        assert_eq!(teeth.next(), Some(36));
        teeth.mark_done(36);
        assert_eq!(teeth.next(), Some(11));
        teeth.toggle(36);
        assert_eq!(teeth.next(), Some(36));
        teeth.follow(Some(2));
        assert_eq!(teeth.next(), None);
    }

    #[test]
    fn stored_names_read_back_as_positions() {
        for spot in [18, 75, 111, 128] {
            assert_eq!(parse(&format!("Tooth {}", label(spot))), Some(spot));
        }
        assert_eq!(parse("periapical"), None);
    }
}
