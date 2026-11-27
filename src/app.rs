//! 主窗口：顶部状态栏、右侧设置、中间对话流、底部电平。

use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui;
use egui::{Align, Color32, Layout, RichText};

use crate::audio::devices::{self, DeviceInfo};
use crate::audio::selftest::{self, Report};
use crate::config::{self, Config, MODELS, PRESETS};
use crate::engine::{Engine, Phase};
use crate::state::UiState;
use crate::ui::{chat, theme, widgets};
use crate::voices;
use wasapi::Direction;

/// 后台任务结果。
enum Task {
    SelfCheck { report: Report, loopback: bool },
    Tone(Result<(), String>),
}
/// 临时提示。
struct Alert {
    text: String,
    color: Color32,
    until: Instant,
}

/// 人格新建 / 重命名的输入状态。
enum PersonaDialog {
    New(String),
    Rename(String),
}

/// 应用状态。
pub struct App {
    config: Config,
    state: UiState,
    engine: Option<Engine>,
    running_config: Option<Config>,
    devices: Vec<DeviceInfo>,
    devices_rx: Option<Receiver<anyhow::Result<Vec<DeviceInfo>>>>,
    /// 系统默认录音设备的名字，用于输入下拉里的「系统默认录音设备」。
    default_mic: Option<String>,
    default_mic_rx: Option<Receiver<anyhow::Result<String>>>,
    task_rx: Option<Receiver<Task>>,
    task_label: Option<&'static str>,
    voice_picker: bool,
    voice_search: String,
    favorites_only: bool,
    show_key: bool,
    alert: Option<Alert>,
    persona_dialog: Option<PersonaDialog>,
    persona_delete: Option<String>,
    saved_snapshot: String,
    save_at: Option<Instant>,
    /// 上次配置损坏被重置时，在侧栏顶部提示一次。
    config_reset: bool,
    up_level: f32,
    down_level: f32,
    silent_since: Option<Instant>,
    silence_warned: bool,
}

impl App {
    /// 构造应用并载入配置。
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply(&cc.egui_ctx);
        let config = Config::load();
        let state = UiState::load();
        let config_reset = config::data_dir().join("config.corrupt.json").is_file();
        let saved_snapshot = serde_json::to_string(&config).unwrap_or_default();
        let mut app = Self {
            config,
            state,
            engine: None,
            running_config: None,
            devices: Vec::new(),
            devices_rx: None,
            default_mic: None,
            default_mic_rx: None,
            task_rx: None,
            task_label: None,
            voice_picker: false,
            voice_search: String::new(),
            favorites_only: false,
            show_key: false,
            alert: None,
            persona_dialog: None,
            persona_delete: None,
            saved_snapshot,
            save_at: None,
            config_reset,
            up_level: 0.0,
            down_level: 0.0,
            silent_since: None,
            silence_warned: false,
        };
        app.refresh_devices();
        app.load_default_mic();
        #[cfg(debug_assertions)]
        if std::env::args().any(|arg| arg == "--autostart") {
            app.start_engine();
        }
        app
    }

    fn refresh_devices(&mut self) {
        self.devices_rx = Some(devices::list_async());
    }

    /// 后台读取系统默认录音设备的名字，供输入下拉使用。
    fn load_default_mic(&mut self) {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = devices::open_default(Direction::Capture)
                .and_then(|device| device.get_friendlyname().map_err(Into::into));
            let _ = sender.send(result);
        });
        self.default_mic_rx = Some(receiver);
    }

    /// 已选设备是否仍在当前设备列表里。
    fn device_available(&self, name: &str) -> bool {
        self.devices
            .iter()
            .any(|device| device.is_render && device.name.eq_ignore_ascii_case(name))
    }

    /// 输入源方向：`Some(true)` 播放设备回环，`Some(false)` 录音设备，
    /// `None` 表示设备列表未就绪或名字不在列表里，此时不断言方向。
    fn capture_direction(&self, name: &str) -> Option<bool> {
        if name.trim().is_empty() {
            return Some(true); // 空 = 系统默认播放设备回环
        }
        if self.devices.is_empty() {
            return None;
        }
        self.devices
            .iter()
            .find(|device| device.name.eq_ignore_ascii_case(name.trim()))
            .map(|device| device.is_render)
    }

    /// 设备名是否出现在任一类端点列表里。
    fn device_exists(&self, name: &str) -> bool {
        self.devices
            .iter()
            .any(|device| device.name.eq_ignore_ascii_case(name))
    }

    /// 把配置里的设备名统一成枚举到的官方写法。
    fn normalize_devices(&mut self) {
        for slot in [&mut self.config.capture, &mut self.config.render] {
            if slot.trim().is_empty() {
                continue;
            }
            if let Some(device) = self
                .devices
                .iter()
                .find(|device| device.name.eq_ignore_ascii_case(slot))
            {
                *slot = device.name.clone();
            }
        }
    }

    /// 首次拿到设备列表时，用虚拟声卡补上空的设备选择。
    fn suggest_devices(&mut self) {
        if !self.config.capture.is_empty() && !self.config.render.is_empty() {
            return;
        }
        let Some((capture, render)) = devices::guess_virtual(&self.devices) else {
            return;
        };
        if self.config.capture.is_empty()
            && let Some(capture) = capture
        {
            self.config.capture = capture;
        }
        if self.config.render.is_empty()
            && let Some(render) = render
        {
            self.config.render = render;
        }
    }

    fn notify(&mut self, text: impl Into<String>, color: Color32) {
        // 错误信息停留久一点，留出看清下一步的时间。
        let seconds = if color == theme::RED { 8 } else { 4 };
        self.alert = Some(Alert {
            text: text.into(),
            color,
            until: Instant::now() + Duration::from_secs(seconds),
        });
    }

    fn start_engine(&mut self) {
        if self.engine.is_some() {
            return;
        }
        let mut config = self.config.clone();
        config.sanitize();
        if config.instructions.trim().is_empty() {
            config.instructions = Config::default().instructions;
        }
        match Engine::start(config.clone()) {
            Ok(engine) => {
                engine.set_volume(self.config.volume);
                self.engine = Some(engine);
                self.running_config = Some(config);
            }
            Err(message) => self.notify(message, theme::RED),
        }
    }

    fn stop_engine(&mut self) {
        if let Some(mut engine) = self.engine.take() {
            engine.stop();
        }
        self.running_config = None;
        self.up_level = 0.0;
        self.down_level = 0.0;
    }

    fn restart_engine(&mut self) {
        self.stop_engine();
        self.start_engine();
    }

    pub fn run_selfcheck(&mut self) {
        if self.task_rx.is_some() {
            return;
        }
        let device = self.config.capture.clone();
        let Some(loopback) = self.capture_direction(&device) else {
            self.notify(
                "设备列表还没就绪，稍等一拍再点「设备自检」，或先点「刷新」。",
                theme::AMBER,
            );
            return;
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let report = selftest::check(&device, loopback);
            let _ = sender.send(Task::SelfCheck { report, loopback });
        });
        self.task_rx = Some(receiver);
        self.task_label = Some(if loopback {
            "正在做设备自检"
        } else {
            "正在检测输入电平"
        });
    }

    fn run_tone(&mut self) {
        if self.task_rx.is_some() {
            return;
        }
        let device = self.config.render.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(Task::Tone(selftest::play_tone(&device)));
        });
        self.task_rx = Some(receiver);
        self.task_label = Some("正在播放测试音");
    }

    fn poll(&mut self) {
        if let Some(receiver) = self.devices_rx.as_ref() {
            match receiver.try_recv() {
                Ok(Ok(list)) => {
                    self.devices = list;
                    self.devices_rx = None;
                    self.suggest_devices();
                    self.normalize_devices();
                }
                Ok(Err(err)) => {
                    self.devices_rx = None;
                    self.notify(format!("读取设备失败: {err}"), theme::RED);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.devices_rx = None,
            }
        }

        if let Some(receiver) = self.default_mic_rx.as_ref() {
            match receiver.try_recv() {
                Ok(Ok(name)) => {
                    self.default_mic = Some(name);
                    self.default_mic_rx = None;
                }
                Ok(Err(_)) | Err(TryRecvError::Disconnected) => self.default_mic_rx = None,
                Err(TryRecvError::Empty) => {}
            }
        }

        if let Some(receiver) = self.task_rx.as_ref()
            && let Ok(task) = receiver.try_recv()
        {
            self.task_rx = None;
            self.task_label = None;
            match task {
                Task::SelfCheck { report, loopback } => {
                    let (text, color) = if loopback {
                        if report.ok {
                            (
                                format!(
                                    "设备自检通过（峰值 {:.1} dBFS），可以点「开始对话」了。",
                                    report.peak_db
                                ),
                                theme::GREEN,
                            )
                        } else {
                            (
                                format!(
                                    "设备自检未通过（峰值 {:.1} dBFS）：{}。确认输入选的是正在出声的那条线，并检查它没有被静音。",
                                    report.peak_db, report.detail
                                ),
                                theme::AMBER,
                            )
                        }
                    } else if report.ok {
                        (
                            format!(
                                "输入电平正常（峰值 {:.1} dBFS），麦克风正在收音。",
                                report.peak_db
                            ),
                            theme::GREEN,
                        )
                    } else {
                        (
                            format!(
                                "输入电平偏低（峰值 {:.1} dBFS）：{}。检查麦克风是否静音或选错了设备。",
                                report.peak_db, report.detail
                            ),
                            theme::AMBER,
                        )
                    };
                    self.notify(text, color);
                }
                Task::Tone(Ok(())) => {
                    self.notify(
                        "测试音已送到输出设备。听到说明输出正常，听不到就检查输出是否选对了虚拟声卡。",
                        theme::GREEN,
                    );
                }
                Task::Tone(Err(message)) => {
                    self.notify(format!("{message}。检查输出设备后可以重试。"), theme::RED);
                }
            }
        }

        // 引擎异常或服务端结束会话时自动收尾，避免设备和会话被占着继续计费。
        let mut auto_stop: Option<(bool, String)> = None;
        if let Some(engine) = &self.engine {
            match engine.phase() {
                Phase::Failed(reason) => auto_stop = Some((true, reason)),
                Phase::Idle => auto_stop = Some((false, String::new())),
                _ => {}
            }
        }
        if let Some((failed, reason)) = auto_stop {
            let (text, color) = if failed {
                (
                    format!("会话异常已自动停止：{reason}。检查输入输出设备后可以重新开始。"),
                    theme::RED,
                )
            } else {
                (
                    "服务端已结束会话，已自动停止。需要继续时再点「开始对话」。".to_owned(),
                    theme::AMBER,
                )
            };
            self.stop_engine();
            self.notify(text, color);
        }

        if let Some(engine) = &self.engine {
            engine.poll_health();
            let telemetry = engine.telemetry();
            let up_peak = telemetry.up_peak();
            self.up_level = (self.up_level * 0.80).max(up_peak);
            self.down_level = (self.down_level * 0.80).max(telemetry.down_peak());

            // 连续静音时提示检查输入设备与虚拟声卡路由。
            if up_peak > 0.002 {
                self.silent_since = Some(Instant::now());
                self.silence_warned = false;
            } else if self.silent_since.is_none() {
                self.silent_since = Some(Instant::now());
            }
            if !self.silence_warned
                && engine.phase() == Phase::Live
                && self
                    .silent_since
                    .is_some_and(|since| since.elapsed() > Duration::from_secs(8))
            {
                self.silence_warned = true;
                self.notify(
                    "输入已经 8 秒没有声音，检查输入设备与虚拟声卡总线是否静音",
                    theme::AMBER,
                );
            }
        } else {
            self.up_level *= 0.80;
            self.down_level *= 0.80;
            self.silent_since = None;
            self.silence_warned = false;
        }

        let snapshot = serde_json::to_string(&self.config).unwrap_or_default();
        if snapshot != self.saved_snapshot {
            if self.save_at.is_none() {
                self.save_at = Some(Instant::now() + Duration::from_millis(600));
            }
            if self.save_at.is_some_and(|at| Instant::now() >= at) {
                match self.config.save() {
                    Ok(()) => self.saved_snapshot = snapshot,
                    Err(message) => self.notify(message, theme::RED),
                }
                self.save_at = None;
            }
        } else {
            self.save_at = None;
        }

        if let Some(alert) = &self.alert
            && Instant::now() >= alert.until
        {
            self.alert = None;
        }
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        let phase = self.engine.as_ref().map_or(Phase::Idle, Engine::phase);
        ui.horizontal_centered(|ui| {
            self.logo(ui);
            ui.add_space(4.0);
            ui.vertical(|ui| {
                ui.label(RichText::new(theme::APP_NAME).size(19.0).strong());
                ui.label(
                    RichText::new(theme::TAGLINE)
                        .size(11.0)
                        .color(theme::TEXT_DIM),
                );
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let running = self.engine.is_some();
                let (label, fill) = if running {
                    ("结束对话", theme::RED.gamma_multiply(0.85))
                } else {
                    ("开始对话", theme::ACCENT)
                };
                let button = egui::Button::new(
                    RichText::new(label)
                        .size(14.0)
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(fill)
                .corner_radius(8)
                .min_size(egui::vec2(112.0, 34.0));
                if ui.add(button).clicked() {
                    if running {
                        self.stop_engine();
                    } else {
                        self.start_engine();
                    }
                }

                ui.add_space(16.0);
                if let Some(engine) = &self.engine {
                    let telemetry = engine.telemetry();
                    let elapsed = engine.elapsed_secs();
                    let billed = if telemetry.usage() > 0.0 {
                        telemetry.usage()
                    } else {
                        elapsed
                    };
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(format_duration(elapsed))
                                .size(14.0)
                                .monospace(),
                        )
                        .on_hover_text("本次会话已运行时长");
                        ui.label(
                            RichText::new(format!("计费 ≈ ¥{:.2}", config::cost_yuan(billed)))
                                .size(11.0)
                                .color(theme::TEXT_DIM),
                        )
                        .on_hover_text(
                            "按服务端上报的计费秒数估算：0.00333 元/秒，不足 3 秒按 3 秒",
                        );
                    });
                    ui.add_space(16.0);
                }
                widgets::status_pill(ui, &phase);
            });
        });
    }

    fn logo(&self, ui: &mut egui::Ui) {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, 9.0, theme::ACCENT);
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "A",
            egui::FontId::proportional(19.0),
            Color32::WHITE,
        );
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            widgets::level_meter(ui, "输入", self.up_level, theme::CYAN, 110.0);
            ui.add_space(16.0);
            widgets::level_meter(ui, "输出", self.down_level, theme::ACCENT, 110.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if self.state.logs_open {
                    "隐藏日志"
                } else {
                    "运行日志"
                };
                if ui.button(label).clicked() {
                    self.state.logs_open = !self.state.logs_open;
                }
                if let Some(engine) = &self.engine {
                    ui.add_space(10.0);
                    let telemetry = engine.telemetry();
                    let state = if telemetry.is_ai_speaking() {
                        "AI 正在说话"
                    } else {
                        "AI 空闲"
                    };
                    ui.label(
                        RichText::new(format!(
                            "已发送 {} 帧 · 丢帧 {} · 播放缓冲 {} ms · {}",
                            telemetry.frames_up(),
                            telemetry.uplink_drops(),
                            telemetry.buffered_ms(),
                            state
                        ))
                        .size(11.5)
                        .color(theme::TEXT_DIM),
                    )
                    .on_hover_text(
                        "已发送：发给模型的音频帧数；丢帧：缓冲不足时被丢弃的帧；播放缓冲：待播出的 AI 语音时长",
                    );
                }
                if let Some(alert) = &self.alert {
                    ui.add_space(12.0);
                    ui.label(RichText::new(&alert.text).size(12.0).color(alert.color));
                }
            });
        });
    }

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("settings_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if self.config_reset {
                    widgets::notice(
                        ui,
                        "上次的配置文件损坏，已重置为默认值；原文件备份为 config.corrupt.json。",
                        theme::AMBER,
                    );
                    ui.horizontal(|ui| {
                        if ui.button("知道了").clicked() {
                            self.config_reset = false;
                        }
                        if ui.button("打开数据目录").clicked() {
                            let dir = config::data_dir();
                            let _ = std::fs::create_dir_all(&dir);
                            let _ = std::process::Command::new("explorer").arg(dir).spawn();
                        }
                    });
                    ui.add_space(10.0);
                }
                if self.config.api_key.trim().is_empty() {
                    widgets::notice(
                        ui,
                        "首次使用：填写下方 API Key，再点右上角「开始对话」。",
                        theme::AMBER,
                    );
                    ui.add_space(10.0);
                }
                self.connection_card(ui);
                ui.add_space(10.0);
                self.device_card(ui);
                ui.add_space(10.0);
                self.persona_card(ui);
                ui.add_space(10.0);
                self.advanced_card(ui);
                ui.add_space(10.0);
                self.pending_hint(ui);
            });
    }

    fn connection_card(&mut self, ui: &mut egui::Ui) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::section(ui, "API Key");
            ui.horizontal(|ui| {
                let width = ui.available_width() - 56.0;
                ui.add(
                    egui::TextEdit::singleline(&mut self.config.api_key)
                        .password(!self.show_key)
                        .desired_width(width.max(80.0))
                        .hint_text("sk-..."),
                );
                let label = if self.show_key { "隐藏" } else { "显示" };
                if ui.button(label).clicked() {
                    self.show_key = !self.show_key;
                }
            });

            ui.add_space(6.0);
            theme::section(ui, "连接");
            egui::ComboBox::from_id_salt("model")
                .width(ui.available_width() - 8.0)
                .wrap_mode(egui::TextWrapMode::Truncate)
                .selected_text(model_label(&self.config.model))
                .show_ui(ui, |ui| {
                    for info in MODELS {
                        if ui
                            .selectable_label(self.config.model == info.id, info.label)
                            .clicked()
                        {
                            self.config.model = info.id.to_owned();
                        }
                    }
                });
            if let Some(info) = MODELS.iter().find(|info| info.id == self.config.model) {
                ui.label(RichText::new(info.desc).size(11.5).color(theme::TEXT_DIM));
            }

            ui.add_space(2.0);
            let duplex = config::is_duplex(&self.config.model);
            let voice_text = if self.config.voice.is_empty() {
                "服务端默认音色".to_owned()
            } else {
                format!(
                    "{} · {}",
                    voices::label_of(&self.config.voice),
                    self.config.voice
                )
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new("音色").size(12.0).color(theme::TEXT_DIM));
                let button = egui::Button::new(RichText::new(voice_text).size(12.5))
                    .truncate()
                    .min_size(egui::vec2(ui.available_width() - 4.0, 28.0));
                let hover = if self.config.voice.is_empty() {
                    "使用服务端默认音色".to_owned()
                } else {
                    format!(
                        "{}（{}）",
                        voices::label_of(&self.config.voice),
                        self.config.voice
                    )
                };
                if ui
                    .add_enabled(!duplex, button)
                    .on_hover_text(hover)
                    .clicked()
                {
                    self.voice_picker = true;
                }
            });
            if duplex {
                ui.label(
                    RichText::new("全双工模型使用服务端固定音色，切换到 3.1 才能选音色。")
                        .size(11.5)
                        .color(theme::TEXT_DIM),
                );
            }

            ui.add_space(2.0);
            let volume = ui.add(
                egui::Slider::new(&mut self.config.volume, 0.1..=1.5)
                    .text("AI 音量")
                    .fixed_decimals(2),
            );
            if volume.changed()
                && let Some(engine) = &self.engine
            {
                engine.set_volume(self.config.volume);
            }

            ui.add_space(2.0);
            ui.checkbox(&mut self.config.gate, "AI 说话时暂停输入");
            if self.config.gate {
                ui.add(
                    egui::Slider::new(&mut self.config.gate_tail_ms, 0..=1_000)
                        .text("恢复延迟")
                        .suffix(" ms"),
                );
                ui.label(
                    RichText::new("同一张声卡时防止模型听到自己；输入输出各用一条虚拟线可以关掉。")
                        .size(11.5)
                        .color(theme::TEXT_DIM),
                );
            }
        });
    }

    fn device_card(&mut self, ui: &mut egui::Ui) {
        let busy = self.task_rx.is_some();
        let direction = self.capture_direction(&self.config.capture);
        let devices_ready = !self.devices.is_empty();
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::section(ui, "设备");
            ui.label(
                RichText::new(
                    "输入：AI 听到的声音；选播放设备则回环抓取它，选录音设备则直接抓麦克风。",
                )
                .size(11.5)
                .color(theme::TEXT_DIM),
            );
            ui.label(
                RichText::new("输出：AI 说话送去的设备，通常是虚拟声卡的输入口。")
                    .size(11.5)
                    .color(theme::TEXT_DIM),
            );

            ui.horizontal(|ui| {
                ui.label(RichText::new("输入").size(12.0).color(theme::TEXT_DIM));
                device_combo(
                    ui,
                    "capture",
                    &mut self.config.capture,
                    &self.devices,
                    DeviceScope::All,
                    self.default_mic.as_deref(),
                );
            });
            if !self.config.capture.is_empty() && !self.device_exists(&self.config.capture) {
                ui.label(
                    RichText::new("输入设备当前不可用，请重新选择。")
                        .size(11.0)
                        .color(theme::RED),
                );
            }
            ui.horizontal(|ui| {
                ui.label(RichText::new("输出").size(12.0).color(theme::TEXT_DIM));
                device_combo(
                    ui,
                    "render",
                    &mut self.config.render,
                    &self.devices,
                    DeviceScope::RenderOnly,
                    None,
                );
            });
            if !self.config.render.is_empty() && !self.device_available(&self.config.render) {
                ui.label(
                    RichText::new("输出设备当前不可用，请重新选择。")
                        .size(11.0)
                        .color(theme::RED),
                );
            }

            ui.horizontal(|ui| {
                if ui.button("刷新").clicked() {
                    self.refresh_devices();
                }
                if ui
                    .add_enabled(!busy && devices_ready, egui::Button::new("设备自检"))
                    .on_disabled_hover_text(if devices_ready {
                        "自检进行中，稍等"
                    } else {
                        "设备列表加载中，稍后再试"
                    })
                    .clicked()
                {
                    self.run_selfcheck();
                }
                if ui.add_enabled(!busy, egui::Button::new("试音")).clicked() {
                    self.run_tone();
                }
            });
            if let Some(label) = self.task_label {
                ui.label(
                    RichText::new(format!("{label}…"))
                        .size(11.5)
                        .color(theme::AMBER),
                );
            }
            // 方向未知（设备列表未就绪或名字对不上）时不显示这条判断。
            if direction == Some(false) && !self.config.capture.is_empty() {
                ui.label(
                    RichText::new("当前输入是录音设备，抓的是麦克风本身。")
                        .size(11.0)
                        .color(theme::TEXT_DIM),
                );
            }
            if direction == Some(true) && !self.config.capture.is_empty() {
                ui.label(
                    RichText::new("当前输入是播放设备，抓的是它正在播放的声音。")
                        .size(11.0)
                        .color(theme::TEXT_DIM),
                );
            }
        });
    }

    fn persona_card(&mut self, ui: &mut egui::Ui) {
        let mut pick: Option<(String, String)> = None;
        let current_name = self.config.persona_name().to_owned();
        let personas = self.config.personas.clone();
        let selected = self.config.preset.clone();

        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::section(ui, "人格");
            egui::ComboBox::from_id_salt("persona")
                .width(ui.available_width() - 8.0)
                .wrap_mode(egui::TextWrapMode::Truncate)
                .selected_text(RichText::new(current_name).size(12.5))
                .show_ui(ui, |ui| {
                    for preset in PRESETS {
                        if ui
                            .selectable_label(selected == preset.key, preset.label)
                            .clicked()
                        {
                            pick = Some((preset.key.to_owned(), preset.text.to_owned()));
                        }
                    }
                    if !personas.is_empty() {
                        ui.separator();
                        ui.label(RichText::new("我的人格").size(11.0).color(theme::TEXT_DIM));
                        for persona in &personas {
                            if ui
                                .selectable_label(selected == persona.id, &persona.name)
                                .clicked()
                            {
                                pick = Some((persona.id.clone(), persona.text.clone()));
                            }
                        }
                    }
                });

            let editor = ui.add(
                egui::TextEdit::multiline(&mut self.config.instructions)
                    .desired_rows(5)
                    .desired_width(f32::INFINITY)
                    .hint_text("描述 AI 的性格、说话方式与边界"),
            );
            if editor.changed()
                && let Some(index) = self.config.persona_index()
            {
                self.config.personas[index].text = self.config.instructions.clone();
            }

            ui.horizontal(|ui| {
                if ui
                    .button("新建")
                    .on_hover_text("把当前提示词另存为一个人格")
                    .clicked()
                {
                    self.persona_dialog = Some(PersonaDialog::New(String::new()));
                }
                let editable = self.config.persona_index().is_some();
                if ui
                    .add_enabled(editable, egui::Button::new("重命名"))
                    .on_disabled_hover_text("内置人格不能重命名，先「新建」一个")
                    .clicked()
                {
                    let name = self.config.persona_name().to_owned();
                    self.persona_dialog = Some(PersonaDialog::Rename(name));
                }
                if ui
                    .add_enabled(editable, egui::Button::new("删除"))
                    .on_disabled_hover_text("内置人格不能删除")
                    .clicked()
                    && let Some(index) = self.config.persona_index()
                {
                    self.persona_delete = Some(self.config.personas[index].id.clone());
                }
            });
            if let Some(id) = self.persona_delete.clone() {
                let name = self
                    .config
                    .personas
                    .iter()
                    .find(|persona| persona.id == id)
                    .map_or("该人格", |persona| persona.name.as_str())
                    .to_owned();
                widgets::notice(
                    ui,
                    &format!("确定删除人格「{name}」？删除后无法恢复。"),
                    theme::AMBER,
                );
                ui.horizontal(|ui| {
                    if ui.button("确认删除").clicked() {
                        if let Some(index) = self.config.personas.iter().position(|p| p.id == id) {
                            self.config.personas.remove(index);
                        }
                        self.config.preset = PRESETS[0].key.to_owned();
                        self.config.instructions = PRESETS[0].text.to_owned();
                        self.persona_delete = None;
                    }
                    if ui.button("取消").clicked() {
                        self.persona_delete = None;
                    }
                });
            }
            self.persona_dialog_row(ui);

            // 内置人格被改动时提示保存成自己的人设。
            if let Some(preset) = config::builtin(&self.config.preset)
                && preset.text != self.config.instructions
            {
                ui.label(
                    RichText::new("正在修改内置人格，保存后成为你自己的人格。")
                        .size(11.0)
                        .color(theme::AMBER),
                );
                if ui.button("保存为新人格").clicked() {
                    self.persona_dialog =
                        Some(PersonaDialog::New(format!("{} 副本", preset.label)));
                }
            }
        });

        if let Some((id, text)) = pick {
            self.config.preset = id;
            self.config.instructions = text;
        }
    }

    /// 新建 / 重命名人格的输入行。
    fn persona_dialog_row(&mut self, ui: &mut egui::Ui) {
        let Some(dialog) = self.persona_dialog.as_ref() else {
            return;
        };
        let is_new = matches!(dialog, PersonaDialog::New(_));
        let mut name = match dialog {
            PersonaDialog::New(name) | PersonaDialog::Rename(name) => name.clone(),
        };

        let mut confirm = false;
        let mut cancel = false;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(if is_new {
                    "新人格名称"
                } else {
                    "重命名"
                })
                .size(11.5)
                .color(theme::TEXT_DIM),
            );
            ui.add(
                egui::TextEdit::singleline(&mut name)
                    .desired_width(ui.available_width() - 110.0)
                    .hint_text("例如：直播间搭档"),
            );
            confirm = ui.button("确定").clicked();
            cancel = ui.button("取消").clicked();
        });

        if cancel {
            self.persona_dialog = None;
            return;
        }
        if !confirm {
            self.persona_dialog = Some(if is_new {
                PersonaDialog::New(name)
            } else {
                PersonaDialog::Rename(name)
            });
            return;
        }

        let name = name.trim();
        if name.is_empty() {
            return;
        }
        if is_new {
            // 新人格缺语音约束时补上，避免模型念出 Markdown。
            let text = if self.config.instructions.contains("只输出口语") {
                self.config.instructions.clone()
            } else {
                config::with_speech_rule(&self.config.instructions)
            };
            let persona = config::Persona {
                id: config::new_persona_id(),
                name: name.to_owned(),
                text: text.clone(),
            };
            self.config.instructions = text;
            self.config.preset = persona.id.clone();
            self.config.personas.push(persona);
        } else if let Some(index) = self.config.persona_index() {
            self.config.personas[index].name = name.to_owned();
        }
        self.persona_dialog = None;
    }

    fn advanced_card(&mut self, ui: &mut egui::Ui) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            theme::section(ui, "高级");

            ui.label(RichText::new("接入地址").size(12.0).color(theme::TEXT_DIM));
            ui.add(
                egui::TextEdit::singleline(&mut self.config.endpoint).desired_width(f32::INFINITY),
            );

            if !config::is_duplex(&self.config.model) {
                ui.add(
                    egui::Slider::new(&mut self.config.silence_ms, 200..=2_000)
                        .text("静音判定")
                        .suffix(" ms"),
                );
            }

            ui.horizontal(|ui| {
                if ui.button("打开数据目录").clicked() {
                    let dir = config::data_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = std::process::Command::new("explorer").arg(dir).spawn();
                }
                ui.label(
                    RichText::new("配置与日志都存在本机用户目录。")
                        .size(11.0)
                        .color(theme::TEXT_DIM),
                );
            });
        });
    }

    fn pending_hint(&mut self, ui: &mut egui::Ui) {
        let Some(running) = &self.running_config else {
            return;
        };
        let changed = running.model != self.config.model
            || running.voice != self.config.voice
            || running.instructions != self.config.instructions
            || running.capture != self.config.capture
            || running.render != self.config.render
            || running.gate != self.config.gate
            || running.gate_tail_ms != self.config.gate_tail_ms
            || running.silence_ms != self.config.silence_ms
            || running.endpoint != self.config.endpoint;
        if !changed {
            return;
        }
        widgets::notice(ui, "设置已修改，重新连接后生效。", theme::AMBER);
        if ui.button("重新连接").clicked() {
            self.restart_engine();
        }
    }

    fn chat_panel(&mut self, ui: &mut egui::Ui) {
        let messages = self.engine.as_ref().map_or_else(Vec::new, Engine::messages);
        ui.horizontal(|ui| {
            ui.label(RichText::new("对话记录").size(14.0).strong());
            ui.label(
                RichText::new(format!("{} 条", messages.len()))
                    .size(11.5)
                    .color(theme::TEXT_DIM),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("复制").clicked() {
                    let text = messages
                        .iter()
                        .map(|message| {
                            format!(
                                "[{}] {}: {}",
                                message.time,
                                message.speaker.label(),
                                message.text
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    if text.is_empty() {
                        self.notify("还没有可复制的对话", theme::TEXT_DIM);
                    } else {
                        ui.ctx().copy_text(text);
                        self.notify("已复制对话", theme::GREEN);
                    }
                }
                if ui
                    .button("清空")
                    .on_hover_text("清空当前会话的对话记录，不影响设置")
                    .clicked()
                    && let Some(engine) = self.engine.as_mut()
                {
                    engine.clear_messages();
                }
            });
        });
        ui.add_space(6.0);
        if let Some(engine) = &self.engine {
            let wave = engine.telemetry().down_wave();
            widgets::waveform(ui, &wave, 34.0, theme::ACCENT.gamma_multiply(0.85));
            ui.add_space(6.0);
        }
        chat::transcript(ui, &messages);
    }

    fn voice_window(&mut self, ctx: &egui::Context) {
        if !self.voice_picker {
            return;
        }
        let mut open = self.voice_picker;
        let mut search = std::mem::take(&mut self.voice_search);
        let mut favorites_only = self.favorites_only;
        let mut favorites = self.config.favorites.clone();
        let mut selected: Option<String> = None;

        egui::Window::new("选择音色")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(460.0)
            .default_height(520.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut search)
                            .hint_text("搜索音色名或 ID")
                            .desired_width(ui.available_width() - 110.0),
                    );
                    ui.checkbox(&mut favorites_only, "只看收藏");
                });
                if ui.button("使用服务端默认音色").clicked() {
                    selected = Some(String::new());
                }
                let current = if self.config.voice.is_empty() {
                    "服务端默认音色".to_owned()
                } else {
                    format!(
                        "{}（{}）",
                        voices::label_of(&self.config.voice),
                        self.config.voice
                    )
                };
                ui.label(
                    RichText::new(format!("当前使用：{current}"))
                        .size(11.5)
                        .color(theme::TEXT_DIM),
                );
                ui.separator();

                let needle = search.to_lowercase();
                let list_height = (ui.available_height() - 40.0).clamp(120.0, 460.0);
                let mut shown = 0usize;
                egui::ScrollArea::vertical()
                    .id_salt("voice_list_scroll")
                    .auto_shrink([false, false])
                    .max_height(list_height)
                    .show(ui, |ui| {
                        for voice in voices::VOICES {
                            let starred = favorites.iter().any(|id| id == voice.id);
                            if favorites_only && !starred {
                                continue;
                            }
                            if !needle.is_empty() && !voice.haystack().contains(&needle) {
                                continue;
                            }
                            shown += 1;
                            ui.horizontal(|ui| {
                                let star = if starred { "★" } else { "☆" };
                                if ui
                                    .add(egui::Button::new(star).frame(false))
                                    .on_hover_text("收藏")
                                    .clicked()
                                {
                                    if starred {
                                        favorites.retain(|id| id != voice.id);
                                    } else {
                                        favorites.push(voice.id.to_owned());
                                    }
                                }
                                if ui
                                    .selectable_label(
                                        self.config.voice == voice.id,
                                        RichText::new(voice.label).size(13.0),
                                    )
                                    .clicked()
                                {
                                    selected = Some(voice.id.to_owned());
                                }
                                ui.label(
                                    RichText::new(voice.id)
                                        .size(11.0)
                                        .monospace()
                                        .color(theme::TEXT_DIM),
                                );
                            });
                        }
                        if shown == 0 {
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(
                                    "没有匹配的音色：换个关键词，或取消勾选「只看收藏」。",
                                )
                                .size(12.0)
                                .color(theme::TEXT_DIM),
                            );
                        }
                    });
            });

        self.voice_search = search;
        self.favorites_only = favorites_only;
        self.config.favorites = favorites;
        if let Some(voice) = selected {
            self.config.voice = voice;
            self.voice_picker = false;
        } else {
            self.voice_picker = open;
        }
    }

    fn logs_panel(&mut self, ui: &mut egui::Ui) {
        let lines = self.engine.as_ref().map_or_else(Vec::new, Engine::logs);
        ui.horizontal(|ui| {
            theme::section(ui, "运行日志");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("复制").clicked() {
                    let text = lines
                        .iter()
                        .map(|line| format!("{}  {}", line.time, line.text))
                        .collect::<Vec<_>>()
                        .join("\n");
                    ui.ctx().copy_text(text);
                }
            });
        });
        egui::ScrollArea::vertical()
            .id_salt("logs_scroll")
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                if lines.is_empty() {
                    ui.label(
                        RichText::new("开始对话后，这里会显示连接、音频与错误信息。")
                            .size(11.5)
                            .color(theme::TEXT_DIM),
                    );
                    return;
                }
                for line in &lines {
                    ui.label(
                        RichText::new(format!("{}  {}", line.time, line.text))
                            .size(11.5)
                            .monospace()
                            .color(theme::TEXT_DIM),
                    );
                }
            });
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();
        let interval = if self.engine.is_some() { 33 } else { 200 };
        ctx.request_repaint_after(Duration::from_millis(interval));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.state.window_size = ui.max_rect().size().into();

        egui::Panel::top("header")
            .exact_size(66.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::PANEL)
                    .inner_margin(egui::Margin::symmetric(18, 8)),
            )
            .show(ui, |ui| self.header(ui));

        egui::Panel::bottom("footer")
            .exact_size(50.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::PANEL)
                    .inner_margin(egui::Margin::symmetric(18, 8)),
            )
            .show(ui, |ui| self.footer(ui));

        if self.state.logs_open {
            egui::Panel::bottom("logs")
                .resizable(true)
                .default_size(160.0)
                .min_size(90.0)
                .max_size(320.0)
                .frame(
                    egui::Frame::new()
                        .fill(theme::PANEL)
                        .inner_margin(egui::Margin::symmetric(18, 10)),
                )
                .show(ui, |ui| self.logs_panel(ui));
        }

        egui::Panel::right("settings")
            .exact_size(392.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::PANEL)
                    .inner_margin(egui::Margin::symmetric(16, 12)),
            )
            .show(ui, |ui| self.sidebar(ui));

        egui::CentralPanel::default_margins()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG)
                    .inner_margin(egui::Margin::symmetric(18, 12)),
            )
            .show(ui, |ui| self.chat_panel(ui));

        self.voice_window(&ctx);
    }

    fn on_exit(&mut self) {
        let _ = self.config.save();
        self.state.save();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.stop_engine();
        let _ = self.config.save();
        self.state.save();
    }
}

/// 设备下拉里显示哪一类端点。
#[derive(Clone, Copy, PartialEq, Eq)]
enum DeviceScope {
    /// 播放设备与录音设备都列出来（输入源）。
    All,
    /// 只列播放设备（输出目标）。
    RenderOnly,
}

fn device_combo(
    ui: &mut egui::Ui,
    id: &str,
    current: &mut String,
    devices: &[DeviceInfo],
    scope: DeviceScope,
    default_mic: Option<&str>,
) {
    let label = if current.is_empty() {
        "系统默认设备".to_owned()
    } else {
        current.clone()
    };
    let hover = if current.is_empty() {
        "当前跟随 Windows 默认设备".to_owned()
    } else {
        current.clone()
    };
    let combo = egui::ComboBox::from_id_salt(id)
        .width(ui.available_width() - 4.0)
        .height(320.0)
        .wrap_mode(egui::TextWrapMode::Truncate)
        .selected_text(RichText::new(label).size(12.5));
    combo
        .show_ui(ui, |ui| {
            let default_label = match scope {
                DeviceScope::All => "系统默认播放设备（回环）",
                DeviceScope::RenderOnly => "系统默认输出设备",
            };
            ui.selectable_value(current, String::new(), default_label);
            if scope == DeviceScope::All {
                match default_mic {
                    Some(mic) => {
                        if ui
                            .selectable_label(current.as_str() == mic, "系统默认录音设备")
                            .clicked()
                        {
                            *current = mic.to_owned();
                        }
                    }
                    None => {
                        ui.add_enabled(
                            false,
                            egui::Button::new(
                                RichText::new("系统默认录音设备（读取中…）")
                                    .size(12.0)
                                    .color(theme::TEXT_DIM),
                            )
                            .frame(false),
                        );
                    }
                }
            }

            let renders: Vec<&DeviceInfo> =
                devices.iter().filter(|device| device.is_render).collect();
            if !renders.is_empty() {
                ui.separator();
                ui.label(
                    RichText::new("播放设备（回环抓取）")
                        .size(11.0)
                        .color(theme::TEXT_DIM),
                );
                for device in renders {
                    if ui
                        .selectable_label(current == &device.name, &device.name)
                        .clicked()
                    {
                        *current = device.name.clone();
                    }
                }
            }

            if scope == DeviceScope::All {
                let mics: Vec<&DeviceInfo> =
                    devices.iter().filter(|device| !device.is_render).collect();
                if !mics.is_empty() {
                    ui.separator();
                    ui.label(
                        RichText::new("录音设备（麦克风）")
                            .size(11.0)
                            .color(theme::TEXT_DIM),
                    );
                    for device in mics {
                        if ui
                            .selectable_label(current == &device.name, &device.name)
                            .clicked()
                        {
                            *current = device.name.clone();
                        }
                    }
                }
            }

            if devices.is_empty() {
                ui.label(
                    RichText::new("没有找到可用设备，插好耳机或虚拟声卡后点「刷新」")
                        .size(12.0)
                        .color(theme::TEXT_DIM),
                );
            }
        })
        .response
        .on_hover_text(hover);
}

fn model_label(id: &str) -> &str {
    MODELS
        .iter()
        .find(|info| info.id == id)
        .map_or(id, |info| info.label)
}

fn format_duration(seconds: f64) -> String {
    let total = seconds.max(0.0) as u64;
    format!("{:02}:{:02}", total / 60, total % 60)
}
