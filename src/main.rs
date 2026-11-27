//! Aivox：基于 Qwen Audio Live 的桌面 AI 语音客户端。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod audio;
mod config;
mod engine;
mod live;
mod state;
mod telemetry;
mod ui;
mod voices;

fn main() -> eframe::Result {
    #[cfg(debug_assertions)]
    if let Some(command) = std::env::args().nth(1)
        && (command == "--selfcheck" || command == "--session")
    {
        let args: Vec<String> = std::env::args().skip(2).collect();
        run_dev_command(&command, &args);
        return Ok(());
    }

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(ui::theme::WINDOW_TITLE)
            .with_inner_size(state::UiState::load().window_size)
            .with_min_inner_size([960.0, 640.0])
            .with_icon(ui::theme::app_icon()),
        ..Default::default()
    };
    eframe::run_native(
        ui::theme::APP_NAME,
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}

/// 调试构建下的无界面自检：`aivox --selfcheck <设备>` / `aivox --session <秒> [采集] [播放]`。
#[cfg(debug_assertions)]
fn run_dev_command(command: &str, args: &[String]) {
    use std::time::{Duration, Instant};

    match command {
        "--selfcheck" => {
            let device = args.first().cloned().unwrap_or_default();
            let report = audio::selftest::check(&device, true);
            println!(
                "selfcheck device={device} ok={} peak_db={:.1} {}",
                report.ok, report.peak_db, report.detail
            );
        }
        "--session" => {
            let seconds: u64 = args
                .first()
                .and_then(|value| value.parse().ok())
                .unwrap_or(20);
            let mut config = config::Config::load();
            if let Some(capture) = args.get(1) {
                config.capture = capture.clone();
            }
            if let Some(render) = args.get(2) {
                config.render = render.clone();
            }
            match engine::Engine::start(config) {
                Ok(mut engine) => {
                    let deadline = Instant::now() + Duration::from_secs(seconds);
                    let mut printed = 0;
                    while Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(200));
                        let messages = engine.messages();
                        for message in messages.iter().skip(printed) {
                            println!(
                                "[{}] {}: {}",
                                message.time,
                                message.speaker.label(),
                                message.text
                            );
                        }
                        printed = messages.len();
                    }
                    println!(
                        "phase={:?} usage={:.1}s",
                        engine.phase(),
                        engine.telemetry().usage()
                    );
                    for line in engine.logs() {
                        println!("{}  {}", line.time, line.text);
                    }
                    engine.stop();
                }
                Err(message) => println!("启动失败: {message}"),
            }
        }
        other => println!("未知命令: {other}"),
    }
}
