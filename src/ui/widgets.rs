//! 界面组件：状态徽标、电平表、波形。

use eframe::egui;
use egui::{Color32, RichText};

use crate::audio::dbfs;
use crate::engine::Phase;

use super::theme;

/// 状态徽标。
pub fn status_pill(ui: &mut egui::Ui, phase: &Phase) {
    let (dot, text) = match phase {
        Phase::Idle => (theme::TEXT_DIM, theme::TEXT_DIM),
        Phase::Starting => (theme::AMBER, theme::AMBER),
        Phase::Live => (theme::GREEN, theme::GREEN),
        Phase::Stopping => (theme::AMBER, theme::AMBER),
        Phase::Failed(_) => (theme::RED, theme::RED),
    };
    let label = phase.label();
    let width = ui.fonts_mut(|fonts| {
        let galley = fonts.layout_no_wrap(label.to_owned(), egui::FontId::proportional(12.0), text);
        galley.size().x + 26.0
    });
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 24.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 12.0, dot.gamma_multiply(0.16));
    let center = egui::pos2(rect.left() + 12.0, rect.center().y);
    painter.circle_filled(center, 3.5, dot);
    painter.text(
        egui::pos2(center.x + 8.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(12.0),
        text,
    );
}

/// 电平表：60 dB 动态范围。
pub fn level_meter(ui: &mut egui::Ui, title: &str, peak: f32, color: Color32, width: f32) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).size(11.0).color(theme::TEXT_DIM));
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 8.0), egui::Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, 4.0, theme::BG);
        let db = dbfs(peak).clamp(-60.0, 0.0);
        let ratio = (db + 60.0) / 60.0;
        if ratio > 0.004 {
            let mut filled = rect;
            filled.set_width((rect.width() * ratio).max(2.0));
            painter.rect_filled(filled, 4.0, color);
        }
        ui.add_sized(
            [46.0, 16.0],
            egui::Label::new(
                RichText::new(format!("{db:.0} dB"))
                    .size(11.0)
                    .monospace()
                    .color(theme::TEXT_DIM),
            ),
        );
    });
}

/// 波形：把最近的样本画成一条线。
pub fn waveform(ui: &mut egui::Ui, samples: &[f32], height: f32, color: Color32) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.line_segment(
        [
            egui::pos2(rect.left(), rect.center().y),
            egui::pos2(rect.right(), rect.center().y),
        ],
        egui::Stroke::new(1.0, theme::BORDER),
    );
    if samples.len() < 2 {
        return;
    }
    let last = (samples.len() - 1) as f32;
    let points: Vec<egui::Pos2> = samples
        .iter()
        .enumerate()
        .map(|(index, &sample)| {
            egui::pos2(
                rect.left() + rect.width() * (index as f32 / last),
                rect.center().y - sample.clamp(-1.0, 1.0) * rect.height() * 0.45,
            )
        })
        .collect();
    painter.add(egui::Shape::line(points, egui::Stroke::new(1.4, color)));
}

/// 带颜色的提示条。
pub fn notice(ui: &mut egui::Ui, text: &str, color: Color32) {
    egui::Frame::new()
        .fill(color.gamma_multiply(0.12))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(10, 7))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(12.0).color(color));
        });
}
