//! 对话记录面板。

use eframe::egui;
use egui::RichText;

use super::theme;
use crate::engine::{Message, Speaker};

/// 对话列表，自动贴到底部。
pub fn transcript(ui: &mut egui::Ui, messages: &[Message]) {
    if messages.is_empty() {
        empty_state(ui);
        return;
    }
    egui::ScrollArea::vertical()
        .id_salt("transcript_scroll")
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .show(ui, |ui| {
            for message in messages {
                bubble(ui, message);
            }
        });
}

fn bubble(ui: &mut egui::Ui, message: &Message) {
    let (fill, accent) = match message.speaker {
        Speaker::Assistant => (theme::AI_BUBBLE, theme::ACCENT),
        Speaker::Peer => (theme::PEER_BUBBLE, theme::CYAN),
    };
    egui::Frame::new()
        .fill(fill)
        .corner_radius(10)
        .inner_margin(egui::Margin::symmetric(12, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(message.speaker.label())
                        .size(11.5)
                        .strong()
                        .color(accent),
                );
                ui.label(
                    RichText::new(&message.time)
                        .size(11.0)
                        .color(theme::TEXT_DIM),
                );
            });
            ui.label(RichText::new(&message.text).size(15.0));
        });
    ui.add_space(6.0);
}

fn empty_state(ui: &mut egui::Ui) {
    ui.vertical_centered(|ui| {
        ui.add_space(ui.available_height() * 0.22);
        ui.label(
            RichText::new("还没有对话")
                .size(18.0)
                .color(theme::TEXT_DIM),
        );
        ui.add_space(10.0);
        ui.label(
            RichText::new("填好右侧的 API Key，选好输入与输出设备，点右上角「开始对话」。")
                .size(13.0)
                .color(theme::TEXT_DIM),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new("输入是 AI 听到的声音，输出是 AI 说话送去的虚拟麦克风。")
                .size(13.0)
                .color(theme::TEXT_DIM),
        );
        ui.add_space(4.0);
        ui.label(
            RichText::new("连接成功后，双方说的话会实时出现在这里。")
                .size(13.0)
                .color(theme::TEXT_DIM),
        );
    });
}
