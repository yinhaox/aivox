//! 播放：把 24 kHz 单声道样本写入指定端点。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use wasapi::{Direction, StreamMode};

use super::devices;
use super::format::OutputConverter;
use super::resample::Resampler;
use crate::audio::{DOWNLINK_RATE, downlink_ms};
use crate::telemetry::Telemetry;

/// 播放缓冲上限（采样点），约 600 毫秒；再大只会把延迟拖长。
const RING_LIMIT: usize = DOWNLINK_RATE as usize * 6 / 10;

/// 播放侧共享状态。
pub struct RenderState {
    ring: Mutex<VecDeque<f32>>,
    volume: AtomicU32,
    stop: AtomicBool,
    alive: AtomicBool,
    error: Mutex<Option<String>>,
}

impl RenderState {
    pub fn new(volume: f32) -> Self {
        Self {
            ring: Mutex::new(VecDeque::with_capacity(RING_LIMIT)),
            volume: AtomicU32::new(volume.clamp(0.0, 1.5).to_bits()),
            stop: AtomicBool::new(false),
            alive: AtomicBool::new(true),
            error: Mutex::new(None),
        }
    }

    fn ring(&self) -> std::sync::MutexGuard<'_, VecDeque<f32>> {
        self.ring
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 追加待播样本，超出缓冲上限时丢弃最旧的部分；返回丢弃的采样点数。
    pub fn push(&self, samples: &[f32]) -> usize {
        let incoming = if samples.len() > RING_LIMIT {
            &samples[samples.len() - RING_LIMIT..]
        } else {
            samples
        };
        let mut dropped = samples.len() - incoming.len();
        let mut ring = self.ring();
        let overflow = (ring.len() + incoming.len()).saturating_sub(RING_LIMIT);
        if overflow > 0 {
            let drop = overflow.min(ring.len());
            ring.drain(..drop);
            dropped += drop;
        }
        ring.extend(incoming.iter().copied());
        dropped
    }

    pub fn clear(&self) {
        self.ring().clear();
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume
            .store(volume.clamp(0.0, 1.5).to_bits(), Ordering::Relaxed);
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }

    pub fn buffered_samples(&self) -> usize {
        self.ring().len()
    }

    pub fn buffered_ms(&self) -> u32 {
        downlink_ms(self.buffered_samples())
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    pub fn take_error(&self) -> Option<String> {
        self.error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    fn fail(&self, message: String) {
        *self
            .error
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(message);
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// 运行中的播放流。
pub struct Render {
    pub device: String,
    pub device_rate: u32,
    pub state: Arc<RenderState>,
    join: Option<JoinHandle<()>>,
}

impl Render {
    pub fn push(&self, samples: &[f32]) {
        self.state.push(samples);
    }

    pub fn stop(&mut self) {
        self.state.stop();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for Render {
    fn drop(&mut self) {
        self.stop();
    }
}

type Ready = Sender<Result<(String, u32), String>>;

/// 打开播放端点。
pub fn start(device_name: &str, telemetry: Arc<Telemetry>, volume: f32) -> Result<Render> {
    let state = Arc::new(RenderState::new(volume));
    let (ready_sender, ready) = mpsc::channel::<Result<(String, u32), String>>();

    let name = device_name.to_owned();
    let thread_state = Arc::clone(&state);
    let join = thread::Builder::new()
        .name("render".into())
        .spawn(move || {
            let result = run(&name, thread_state.clone(), telemetry, &ready_sender);
            thread_state.alive.store(false, Ordering::Relaxed);
            if let Err(err) = result {
                thread_state.fail(err.to_string());
            }
        })
        .map_err(|e| anyhow!("启动播放线程失败: {e}"))?;

    match ready.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok((device, device_rate))) => Ok(Render {
            device,
            device_rate,
            state,
            join: Some(join),
        }),
        Ok(Err(message)) => {
            let _ = join.join();
            Err(anyhow!(message))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            let _ = join.join();
            let detail = state
                .take_error()
                .unwrap_or_else(|| "播放线程在设备初始化前退出".to_owned());
            Err(anyhow!("打开播放设备失败: {detail}"))
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            state.stop();
            let _ = join.join();
            Err(anyhow!("打开播放设备超时"))
        }
    }
}

fn run(
    name: &str,
    state: Arc<RenderState>,
    telemetry: Arc<Telemetry>,
    ready: &Ready,
) -> Result<()> {
    let _com = devices::ComGuard::new();
    let (device, resolved) = if name.trim().is_empty() {
        let device = devices::open_default(Direction::Render)
            .with_context(|| "打开系统默认播放设备（输出目标）")?;
        let friendly = device
            .get_friendlyname()
            .unwrap_or_else(|_| "系统默认设备".to_owned());
        (device, format!("系统默认（{friendly}）"))
    } else {
        let device = devices::open(name, Direction::Render)
            .with_context(|| format!("打开输出目标“{name}”"))?;
        let friendly = device
            .get_friendlyname()
            .unwrap_or_else(|_| name.to_owned());
        (device, friendly)
    };
    let mut client = device
        .get_iaudioclient()
        .map_err(|e| anyhow!("激活播放客户端失败: {e}"))?;
    let format = client
        .get_mixformat()
        .map_err(|e| anyhow!("读取设备格式失败: {e}"))?;
    let (default_period, min_period) = client
        .get_device_period()
        .map_err(|e| anyhow!("读取设备周期失败: {e}"))?;

    let mut initialized = false;
    for period in [min_period, default_period, 20_000_000] {
        let mode = StreamMode::PollingShared {
            autoconvert: false,
            buffer_duration_hns: period.max(10_000),
        };
        if client
            .initialize_client(&format, Direction::Render, mode, None)
            .is_ok()
        {
            initialized = true;
            break;
        }
    }
    if !initialized {
        return Err(anyhow!("初始化播放流失败（设备可能被独占）"));
    }

    let render = client
        .get_audiorenderclient()
        .map_err(|e| anyhow!("获取播放客户端失败: {e}"))?;
    let converter = OutputConverter::new(&format)?;
    let device_rate = format.get_samplespersec();
    client
        .start_stream()
        .map_err(|e| anyhow!("启动播放失败: {e}"))?;
    let _ = ready.send(Ok((resolved, device_rate)));

    let mut taken: Vec<f32> = Vec::new();
    let mut bytes: Vec<u8> = Vec::new();
    let mut filler = FrameFiller::new(DOWNLINK_RATE, device_rate);

    while !state.stop.load(Ordering::Relaxed) {
        let available = match client.get_available_space_in_frames() {
            Ok(frames) => frames as usize,
            Err(err) => {
                let _ = client.stop_stream();
                return Err(anyhow!("读取播放缓冲失败: {err}"));
            }
        };
        if available == 0 {
            thread::sleep(Duration::from_millis(3));
            continue;
        }

        let need = ((available as f64 * f64::from(DOWNLINK_RATE) / f64::from(device_rate)).ceil()
            as usize)
            .max(1);
        taken.clear();
        {
            let mut ring = state.ring();
            for _ in 0..need {
                match ring.pop_front() {
                    Some(sample) => taken.push(sample),
                    None => break,
                }
            }
        }

        let mut scaled = Vec::new();
        filler.fill(&taken, available, &mut scaled);

        let peak = scaled
            .iter()
            .fold(0.0f32, |peak, value| peak.max(value.abs()));
        let gain = state.volume();
        converter.write_mono(&scaled, gain, &mut bytes);
        if let Err(err) = render.write_to_device(&bytes, None) {
            let _ = client.stop_stream();
            return Err(anyhow!("写入播放缓冲失败: {err}"));
        }
        telemetry.push_downlink(peak * gain, &scaled);
        telemetry.set_buffered_ms(state.buffered_ms());
    }
    let _ = client.stop_stream();
    Ok(())
}

/// 播放侧重采样：跨次写入保留多出的样本，避免每次补零或截断时丢样。
struct FrameFiller {
    resampler: Resampler,
    pending: Vec<f32>,
}

impl FrameFiller {
    fn new(in_rate: u32, out_rate: u32) -> Self {
        Self {
            resampler: Resampler::new(in_rate, out_rate),
            pending: Vec::new(),
        }
    }

    /// 把 `taken`（输入采样率）重采样并写满 `available` 个样本；
    /// 多出的输出留到下次，不够的部分补零。
    fn fill(&mut self, taken: &[f32], available: usize, out: &mut Vec<f32>) {
        out.clear();
        out.append(&mut self.pending);
        self.resampler.process(taken, out);
        if out.len() >= available {
            self.pending.extend_from_slice(&out[available..]);
            out.truncate(available);
        } else {
            out.resize(available, 0.0);
        }
        // 上限只在本端异常滞留时触发，防止延迟无限增长。
        if self.pending.len() > RING_LIMIT {
            let drop = self.pending.len() - RING_LIMIT;
            self.pending.drain(..drop);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filler_keeps_leftover_instead_of_dropping() {
        let mut filler = FrameFiller::new(DOWNLINK_RATE, 44_100);
        let mut out = Vec::new();
        let input: Vec<f32> = (0..480).map(|index| index as f32 / 480.0).collect();
        filler.fill(&input, 256, &mut out);

        assert_eq!(out.len(), 256);
        // 输出 + 滞留 == 重采样总量，没有样本被丢掉。
        let mut reference = Resampler::new(DOWNLINK_RATE, 44_100);
        let mut expected = Vec::new();
        reference.process(&input, &mut expected);
        assert_eq!(out.len() + filler.pending.len(), expected.len());
    }

    #[test]
    fn filler_reuses_pending_on_next_write() {
        let mut filler = FrameFiller::new(DOWNLINK_RATE, 44_100);
        let mut out = Vec::new();
        filler.fill(&[0.25; 480], 256, &mut out);
        let leftover = filler.pending.len();
        assert!(leftover > 0);

        filler.fill(&[], 64, &mut out);
        assert_eq!(out.len(), 64);
        assert_eq!(filler.pending.len(), leftover - 64);
    }

    #[test]
    fn filler_pads_with_silence_when_starving() {
        let mut filler = FrameFiller::new(DOWNLINK_RATE, 48_000);
        let mut out = Vec::new();
        filler.fill(&[], 128, &mut out);
        assert_eq!(out.len(), 128);
        assert!(out.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn ring_keeps_only_the_newest_window() {
        let state = RenderState {
            ring: Mutex::new(VecDeque::with_capacity(RING_LIMIT)),
            volume: AtomicU32::new(1.0f32.to_bits()),
            stop: AtomicBool::new(false),
            alive: AtomicBool::new(true),
            error: Mutex::new(None),
        };
        state.push(&[1.0; RING_LIMIT]);
        state.push(&[2.0; 100]);
        assert_eq!(state.buffered_samples(), RING_LIMIT);
        assert_eq!(state.buffered_samples(), state.ring().len());
        assert_eq!(*state.ring().back().unwrap(), 2.0);

        // 单次推入超过上限时只保留最新的部分。
        state.push(&[3.0; RING_LIMIT + 64]);
        assert_eq!(state.buffered_samples(), RING_LIMIT);
        assert_eq!(*state.ring().front().unwrap(), 3.0);
    }
}

#[test]
fn missing_device_reports_real_error_not_timeout() {
    let telemetry = Arc::new(Telemetry::new());
    let error = start("不存在的设备名-xyz", telemetry, 1.0)
        .err()
        .expect("打开不存在的设备应当失败")
        .to_string();
    assert!(error.contains("打开播放设备失败"), "实际错误：{error}");
    assert!(!error.contains("超时"), "真实错误被误报成超时：{error}");
}
