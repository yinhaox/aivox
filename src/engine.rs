//! 引擎：采集、会话、播放串成一条链路，并向界面提供状态、对话与日志。

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use chrono::Local;
use crossbeam_channel::{Receiver, unbounded};

use crate::audio::capture::{AudioFrame, Capture};
use crate::audio::render::{Render, RenderState};
use crate::audio::{capture, downlink_ms, render};
use crate::config::{self, Config};
use crate::live::{self, Event, Session, SessionConfig};
use crate::telemetry::Telemetry;

/// 会话状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Starting,
    Live,
    Stopping,
    Failed(String),
}

impl Phase {
    pub fn label(&self) -> &str {
        match self {
            Self::Idle => "未开始",
            Self::Starting => "正在连接",
            Self::Live => "对话中",
            Self::Stopping => "正在结束",
            Self::Failed(_) => "异常",
        }
    }
}

/// 对话来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    /// 频道里的其他人。
    Peer,
    /// AI。
    Assistant,
}

impl Speaker {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Peer => "对方",
            Self::Assistant => "AI",
        }
    }
}

/// 一条对话。
#[derive(Debug, Clone)]
pub struct Message {
    pub speaker: Speaker,
    pub text: String,
    pub time: String,
}

/// 一条日志。
#[derive(Debug, Clone)]
pub struct LogLine {
    pub time: String,
    pub text: String,
}

/// 内存保留的日志行数。
const LOG_LINES: usize = 600;

/// 内存保留的对话条数。
const MESSAGE_LIMIT: usize = 400;

/// 运行日志，同时写入内存与文件。
pub struct Logger {
    lines: Mutex<VecDeque<LogLine>>,
    file: Mutex<Option<File>>,
}

impl Logger {
    /// 打开本次运行的日志文件；打不开时只保留内存日志。
    pub fn new() -> Self {
        let dir = config::data_dir().join("logs");
        let file = fs::create_dir_all(&dir).ok().and_then(|()| {
            let name = format!("run-{}.log", Local::now().format("%Y%m%d-%H%M%S"));
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(dir.join(name))
                .ok()
        });
        Self {
            lines: Mutex::new(VecDeque::with_capacity(64)),
            file: Mutex::new(file),
        }
    }

    pub fn log(&self, text: impl Into<String>) {
        let text = text.into();
        let time = Local::now().format("%H:%M:%S").to_string();
        {
            let mut lines = lock(&self.lines);
            if lines.len() >= LOG_LINES {
                lines.pop_front();
            }
            lines.push_back(LogLine {
                time,
                text: text.clone(),
            });
        }
        if let Some(file) = lock(&self.file).as_mut() {
            let stamp = Local::now().format("%Y-%m-%d %H:%M:%S");
            let _ = writeln!(file, "[{stamp}] {text}");
        }
    }

    pub fn lines(&self) -> Vec<LogLine> {
        lock(&self.lines).iter().cloned().collect()
    }

    /// 测试用：不落盘的日志。
    #[cfg(test)]
    pub fn silent() -> Self {
        Self {
            lines: Mutex::new(VecDeque::new()),
            file: Mutex::new(None),
        }
    }
}

impl Default for Logger {
    fn default() -> Self {
        Self::new()
    }
}

/// 一次运行中的桥接。
pub struct Engine {
    phase: Arc<Mutex<Phase>>,
    messages: Arc<Mutex<Vec<Message>>>,
    telemetry: Arc<Telemetry>,
    logger: Arc<Logger>,
    capture: Option<Capture>,
    render: Option<Render>,
    session: Option<Session>,
    pump: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    started: Instant,
}

impl Engine {
    /// 启动一次桥接。
    pub fn start(config: Config) -> Result<Self, String> {
        if config.api_key.trim().is_empty() {
            return Err("请填写 API Key".into());
        }

        let logger = Arc::new(Logger::new());
        let phase = Arc::new(Mutex::new(Phase::Starting));
        let messages = Arc::new(Mutex::new(Vec::new()));
        let telemetry = Arc::new(Telemetry::new());
        let stop = Arc::new(AtomicBool::new(false));
        let input_label = device_label(&config.capture);
        let output_label = device_label(&config.render);

        logger.log(format!(
            "模型 {}，音色 {}",
            config.model,
            config.effective_voice().unwrap_or("服务端默认")
        ));
        logger.log(format!("输入 {input_label} → 输出 {output_label}"));

        let mut render = render::start(&config.render, Arc::clone(&telemetry), config.volume)
            .map_err(|err| format!("打开输出设备失败: {err}"))?;
        logger.log(format!(
            "输出 {} 已打开，{} Hz",
            render.device, render.device_rate
        ));

        let capture = match capture::start(&config.capture, Arc::clone(&telemetry)) {
            Ok(capture) => capture,
            Err(err) => {
                render.stop();
                return Err(format!("打开输入设备失败: {err}"));
            }
        };
        logger.log(format!(
            "输入 {} ({}) 已打开，{} Hz",
            capture.device,
            if capture.is_loopback {
                "回环"
            } else {
                "麦克风"
            },
            capture.device_rate
        ));

        let (event_sender, event_receiver) = unbounded::<Event>();
        let session = match live::connect(
            SessionConfig {
                endpoint: config.endpoint.clone(),
                api_key: config.api_key.clone(),
                model: config.model.clone(),
                voice: config.effective_voice().map(str::to_owned),
                instructions: config::with_speech_rule(&config.instructions),
                silence_ms: config.silence_ms,
            },
            event_sender,
        ) {
            Ok(session) => session,
            Err(err) => {
                let mut capture = capture;
                capture.stop();
                render.stop();
                return Err(format!("建立会话失败: {err}"));
            }
        };

        let handles = PumpHandles {
            stop: Arc::clone(&stop),
            frames: capture.frames.clone(),
            events: event_receiver,
            sender: session.audio_sender(),
            render_state: Arc::clone(&render.state),
            phase: Arc::clone(&phase),
            messages: Arc::clone(&messages),
            logger: Arc::clone(&logger),
            telemetry: Arc::clone(&telemetry),
            gate: config.gate,
            tail_ms: u64::from(config.gate_tail_ms),
        };
        let pump = thread::Builder::new()
            .name("pump".into())
            .spawn(move || pump(handles))
            .map_err(|err| format!("启动转发线程失败: {err}"))?;

        Ok(Self {
            phase,
            messages,
            telemetry,
            logger,
            capture: Some(capture),
            render: Some(render),
            session: Some(session),
            pump: Some(pump),
            stop,
            started: Instant::now(),
        })
    }

    pub fn phase(&self) -> Phase {
        lock(&self.phase).clone()
    }

    pub fn messages(&self) -> Vec<Message> {
        lock(&self.messages).clone()
    }

    pub fn clear_messages(&self) {
        lock(&self.messages).clear();
    }

    pub fn logs(&self) -> Vec<LogLine> {
        self.logger.lines()
    }

    pub fn telemetry(&self) -> Arc<Telemetry> {
        Arc::clone(&self.telemetry)
    }

    pub fn elapsed_secs(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn set_volume(&self, volume: f32) {
        if let Some(render) = &self.render {
            render.state.set_volume(volume);
        }
    }

    /// 检查音频线程是否意外退出。
    pub fn poll_health(&self) {
        if !matches!(*lock(&self.phase), Phase::Starting | Phase::Live) {
            return;
        }
        if let Some(render) = &self.render {
            if let Some(error) = render.state.take_error() {
                self.logger.log(format!("播放中断: {error}"));
                *lock(&self.phase) = Phase::Failed(format!("播放中断: {error}"));
                return;
            }
            if !render.state.is_alive() {
                self.logger.log("播放线程已退出");
                *lock(&self.phase) = Phase::Failed("播放线程已退出".into());
                return;
            }
        }
        if let Some(capture) = &self.capture {
            if let Some(error) = capture.take_error() {
                self.logger.log(format!("采集中断: {error}"));
                *lock(&self.phase) = Phase::Failed(format!("采集中断: {error}"));
            } else if !capture.is_alive() {
                self.logger.log("采集线程已退出");
                *lock(&self.phase) = Phase::Failed("采集线程已退出".into());
            }
        }
    }

    /// 结束会话并释放设备。
    pub fn stop(&mut self) {
        if self.session.is_none() && self.capture.is_none() && self.render.is_none() {
            return;
        }
        *lock(&self.phase) = Phase::Stopping;
        self.stop.store(true, Ordering::Relaxed);

        if let Some(mut session) = self.session.take() {
            session.close();
        }
        if let Some(mut capture) = self.capture.take() {
            capture.stop();
        }
        if let Some(mut render) = self.render.take() {
            render.state.clear();
            render.stop();
        }
        if let Some(pump) = self.pump.take() {
            let _ = pump.join();
        }

        self.telemetry.clear_ai_audio();
        self.logger.log(format!(
            "已停止，服务端计费 {:.1} 秒，上行丢弃 {} 帧，播放丢弃 {} 采样",
            self.telemetry.usage(),
            self.telemetry.uplink_drops(),
            self.telemetry.downlink_drops()
        ));
        *lock(&self.phase) = Phase::Idle;
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop();
    }
}

struct PumpHandles {
    stop: Arc<AtomicBool>,
    frames: Receiver<AudioFrame>,
    events: Receiver<Event>,
    sender: live::AudioSender,
    render_state: Arc<RenderState>,
    phase: Arc<Mutex<Phase>>,
    messages: Arc<Mutex<Vec<Message>>>,
    logger: Arc<Logger>,
    telemetry: Arc<Telemetry>,
    gate: bool,
    tail_ms: u64,
}

fn pump(handles: PumpHandles) {
    let mut open: Option<(Speaker, usize)> = None;
    let dead = crossbeam_channel::never::<AudioFrame>();
    let mut frames_dead = false;
    loop {
        if handles.stop.load(Ordering::Relaxed) {
            return;
        }
        let frames = if frames_dead { &dead } else { &handles.frames };
        crossbeam_channel::select! {
            recv(frames) -> message => match message {
                Ok(frame) => {
                    // 防回声：AI 正在播放时上行送静音。
                    let sent = if handles.gate && handles.telemetry.is_ai_speaking() {
                        handles.sender.send(vec![0u8; frame.pcm16.len()])
                    } else {
                        handles.sender.send(frame.pcm16)
                    };
                    if !sent {
                        handles.telemetry.note_uplink_drop();
                    }
                }
                Err(_) => {
                    // 采集断了也要继续转发会话事件，否则字幕与播放会一起停。
                    handles.logger.log("采集通道已断开，不再上行音频");
                    frames_dead = true;
                }
            },
            recv(handles.events) -> message => match message {
                Ok(event) => handle(&handles, event, &mut open),
                Err(_) => return,
            },
        }
    }
}

fn handle(handles: &PumpHandles, event: Event, open: &mut Option<(Speaker, usize)>) {
    match event {
        Event::Ready => {
            *lock(&handles.phase) = Phase::Live;
            handles.logger.log("会话就绪");
        }
        Event::Audio(samples) => {
            // 播放缓冲里还没放出去的部分也算在「正在说话」里，否则闸门会提前放开。
            let buffered = u64::from(handles.render_state.buffered_ms());
            let duration = u64::from(downlink_ms(samples.len())) + buffered;
            handles.telemetry.mark_ai_audio(duration, handles.tail_ms);
            let dropped = handles.render_state.push(&samples);
            if dropped > 0 {
                handles.telemetry.note_downlink_drop(dropped);
            }
        }
        Event::UserText(delta) => append(&handles.messages, open, Speaker::Peer, &delta),
        Event::AiText(delta) => append(&handles.messages, open, Speaker::Assistant, &delta),
        Event::Usage(seconds) => handles.telemetry.set_usage(seconds),
        Event::Error(message) => {
            // 会话在线时的报错只记录；若还没就绪则视为终态。
            handles.logger.log(format!("服务端错误: {message}"));
            if matches!(*lock(&handles.phase), Phase::Starting) {
                *lock(&handles.phase) = Phase::Failed(message);
            }
        }
        Event::Failed(message) => {
            handles.logger.log(format!("连接失败: {message}"));
            *lock(&handles.phase) = Phase::Failed(message);
        }
        Event::Closed(reason) => {
            handles.logger.log(reason);
            if !matches!(*lock(&handles.phase), Phase::Stopping) {
                *lock(&handles.phase) = Phase::Idle;
            }
        }
    }
}

/// 把增量文本并入当前气泡，切换说话人时新起一条。
fn append(
    messages: &Mutex<Vec<Message>>,
    open: &mut Option<(Speaker, usize)>,
    speaker: Speaker,
    delta: &str,
) {
    let mut list = lock(messages);
    if let Some((current, index)) = *open
        && current == speaker
        && index + 1 == list.len()
    {
        list[index].text.push_str(delta);
        return;
    }
    list.push(Message {
        speaker,
        text: delta.to_owned(),
        time: Local::now().format("%H:%M:%S").to_string(),
    });
    if list.len() > MESSAGE_LIMIT {
        list.remove(0);
    }
    *open = Some((speaker, list.len() - 1));
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 设备名为空表示跟随系统默认设备。
fn device_label(name: &str) -> &str {
    if name.trim().is_empty() {
        "系统默认设备"
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_handles(tail_ms: u64) -> PumpHandles {
        let (_frames_tx, frames) = crossbeam_channel::bounded(1);
        let (_events_tx, events) = unbounded();
        PumpHandles {
            stop: Arc::new(AtomicBool::new(false)),
            frames,
            events,
            sender: live::AudioSender::detached(),
            render_state: Arc::new(RenderState::new(1.0)),
            phase: Arc::new(Mutex::new(Phase::Starting)),
            messages: Arc::new(Mutex::new(Vec::new())),
            logger: Arc::new(Logger::silent()),
            telemetry: Arc::new(Telemetry::new()),
            gate: false,
            tail_ms,
        }
    }

    #[test]
    fn failed_event_sets_phase_failed() {
        let handles = test_handles(300);
        handle(&handles, Event::Failed("握手被拒".into()), &mut None);
        assert!(matches!(
            *lock(&handles.phase),
            Phase::Failed(ref message) if message.contains("握手被拒")
        ));
    }

    #[test]
    fn error_while_starting_sets_phase_failed() {
        let handles = test_handles(300);
        handle(&handles, Event::Error("配置被拒绝".into()), &mut None);
        assert!(matches!(*lock(&handles.phase), Phase::Failed(_)));
    }

    #[test]
    fn gate_counts_buffered_audio() {
        let handles = test_handles(0);
        let buffered = (crate::audio::DOWNLINK_RATE / 2) as usize;
        let _ = handles.render_state.push(&vec![0.0; buffered]);
        assert!(handles.render_state.buffered_ms() > 0);

        // 本批音频只有 0 毫秒，但缓冲里还有半秒没放出去，闸门必须继续闭着。
        handle(&handles, Event::Audio(Vec::new()), &mut None);
        assert!(handles.telemetry.is_ai_speaking());
    }

    #[test]
    fn deltas_of_same_speaker_merge() {
        let messages = Mutex::new(Vec::new());
        let mut open = None;
        append(&messages, &mut open, Speaker::Assistant, "你");
        append(&messages, &mut open, Speaker::Assistant, "好");
        let list = lock(&messages);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].text, "你好");
    }

    #[test]
    fn switching_speaker_starts_new_message() {
        let messages = Mutex::new(Vec::new());
        let mut open = None;
        append(&messages, &mut open, Speaker::Peer, "在吗");
        append(&messages, &mut open, Speaker::Assistant, "在");
        append(&messages, &mut open, Speaker::Peer, "好");
        assert_eq!(lock(&messages).len(), 3);
    }
}
