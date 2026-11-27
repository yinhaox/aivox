//! 配色、字体与控件样式。

use std::sync::Arc;

use eframe::egui;
use egui::Color32;

pub const APP_NAME: &str = "Aivox";
pub const WINDOW_TITLE: &str = "Aivox · AI 语音";
pub const TAGLINE: &str = "基于 Qwen Audio Live 的实时 AI 语音";

pub const BG: Color32 = Color32::from_rgb(13, 15, 20);
pub const PANEL: Color32 = Color32::from_rgb(19, 22, 29);
pub const CARD: Color32 = Color32::from_rgb(27, 31, 41);
pub const CARD_HOVER: Color32 = Color32::from_rgb(34, 39, 51);
pub const BORDER: Color32 = Color32::from_rgb(42, 48, 62);
pub const TEXT: Color32 = Color32::from_rgb(231, 233, 240);
pub const TEXT_DIM: Color32 = Color32::from_rgb(139, 145, 161);
pub const ACCENT: Color32 = Color32::from_rgb(124, 92, 255);
pub const ACCENT_DEEP: Color32 = Color32::from_rgb(86, 60, 214);
pub const CYAN: Color32 = Color32::from_rgb(45, 212, 235);
pub const GREEN: Color32 = Color32::from_rgb(52, 211, 153);
pub const AMBER: Color32 = Color32::from_rgb(251, 191, 36);
pub const RED: Color32 = Color32::from_rgb(248, 113, 113);
pub const AI_BUBBLE: Color32 = Color32::from_rgb(32, 30, 51);
pub const PEER_BUBBLE: Color32 = Color32::from_rgb(20, 36, 44);

/// 生效全局样式。
pub fn apply(ctx: &egui::Context) {
    install_fonts(ctx);
    install_style(ctx);
}

fn install_fonts(ctx: &egui::Context) {
    const CANDIDATES: &[(&str, u32)] = &[
        ("C:/Windows/Fonts/msyh.ttc", 0),
        ("C:/Windows/Fonts/msyh.ttf", 0),
        ("C:/Windows/Fonts/Deng.ttf", 0),
        ("C:/Windows/Fonts/simhei.ttf", 0),
        ("C:/Windows/Fonts/simsun.ttc", 0),
    ];
    for (path, index) in CANDIDATES {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let data = egui::FontData {
            index: *index,
            ..egui::FontData::from_owned(bytes)
        };
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert("cjk".to_owned(), Arc::new(data));
        for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            fonts
                .families
                .entry(family)
                .or_default()
                .insert(0, "cjk".to_owned());
        }
        ctx.set_fonts(fonts);
        return;
    }
}

fn install_style(ctx: &egui::Context) {
    ctx.set_theme(egui::ThemePreference::Dark);
    ctx.all_styles_mut(mutate_style);
}

fn mutate_style(style: &mut egui::Style) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = PANEL;
    visuals.window_fill = PANEL;
    visuals.window_stroke = egui::Stroke::new(1.0, BORDER);
    visuals.extreme_bg_color = BG;
    visuals.faint_bg_color = CARD;
    visuals.override_text_color = Some(TEXT);
    visuals.selection.bg_fill = ACCENT.gamma_multiply(0.6);
    visuals.selection.stroke = egui::Stroke::new(1.0, ACCENT);

    let widget = |fill: Color32, stroke: Color32, text: Color32| egui::style::WidgetVisuals {
        bg_fill: fill,
        weak_bg_fill: fill,
        bg_stroke: egui::Stroke::new(1.0, stroke),
        corner_radius: egui::CornerRadius::same(7),
        fg_stroke: egui::Stroke::new(1.0, text),
        expansion: 0.0,
    };
    visuals.widgets.noninteractive = widget(PANEL, BORDER, TEXT_DIM);
    visuals.widgets.inactive = widget(Color32::from_rgb(38, 43, 56), BORDER, TEXT);
    visuals.widgets.hovered = widget(
        Color32::from_rgb(48, 54, 68),
        ACCENT.gamma_multiply(0.7),
        TEXT,
    );
    visuals.widgets.active = widget(ACCENT_DEEP, ACCENT, Color32::WHITE);
    visuals.widgets.open = widget(CARD_HOVER, ACCENT, TEXT);
    // 按钮统一使用较暗的底色，滑杆与勾选框沿用主题的交互色。
    visuals.widgets.inactive.weak_bg_fill = CARD;
    visuals.widgets.hovered.weak_bg_fill = CARD_HOVER;

    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.interact_size.y = 30.0;
}

/// 卡片外框。
pub fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(CARD)
        .stroke(egui::Stroke::new(1.0, BORDER))
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(14, 12))
}

/// 应用图标：紫青渐变圆角块加一段波形。
pub fn app_icon() -> Arc<egui::IconData> {
    const SIZE: usize = 64;
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    let bars = [
        (16, 22, 5),
        (25, 34, 5),
        (34, 46, 5),
        (43, 30, 5),
        (52, 18, 5),
    ];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let fx = x as f32 / SIZE as f32;
            let fy = y as f32 / SIZE as f32;
            let mut color = [0u8; 4];
            // 圆角范围：距边缘 6 像素内渐隐
            let edge = 6.0f32;
            let inside = (x as f32) >= edge
                && (y as f32) >= edge
                && (x as f32) < SIZE as f32 - edge
                && (y as f32) < SIZE as f32 - edge;
            let corner = !inside && {
                let cx = if (x as f32) < edge {
                    edge
                } else {
                    SIZE as f32 - edge
                };
                let cy = if (y as f32) < edge {
                    edge
                } else {
                    SIZE as f32 - edge
                };
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                dx * dx + dy * dy <= edge * edge
            };
            if inside || corner {
                let t = (fx + fy) * 0.5;
                color = [
                    lerp(96.0, 45.0, t) as u8,
                    lerp(76.0, 212.0, t) as u8,
                    lerp(255.0, 235.0, t) as u8,
                    255,
                ];
            }
            for &(bx, bh, bw) in &bars {
                let cy = SIZE as f32 / 2.0;
                if (x as f32) >= bx as f32
                    && (x as f32) < bx as f32 + bw as f32
                    && (y as f32) > cy - bh as f32 / 2.0
                    && (y as f32) < cy + bh as f32 / 2.0
                {
                    color = [255, 255, 255, 240];
                }
            }
            let at = (y * SIZE + x) * 4;
            rgba[at..at + 4].copy_from_slice(&color);
        }
    }
    Arc::new(egui::IconData {
        rgba,
        width: SIZE as u32,
        height: SIZE as u32,
    })
}

fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t.clamp(0.0, 1.0)
}

/// 小标题。
pub fn section(ui: &mut egui::Ui, title: &str) {
    ui.label(
        egui::RichText::new(title)
            .size(12.0)
            .color(TEXT_DIM)
            .strong(),
    );
}
