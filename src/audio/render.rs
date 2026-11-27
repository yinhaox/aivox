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

/// 播放缓冲上限（采样点），约 2 秒。
const RING_LIMIT: usize = DOWNLINK_RATE as usize * 2;

/// 播放侧共享状态。
pub struct RenderState {
    ring: Mutex<VecDeque<f32>>,
    volume: AtomicU32,
    stop: AtomicBool,
    alive: AtomicBool,
    error: Mutex<Option<String>>,
}

impl RenderState {
    /// 追加待播样本，超出缓冲上限时丢弃最旧的部分。
    pub fn push(&self, samples: &[f32]) {
        let Ok(mut ring) = self.ring.lock() else {
            return;
        };
        let overflow = (ring.len() + samples.len()).saturating_sub(RING_LIMIT);
        for _ in 0..overflow {
            ring.pop_front();
        }
        ring.extend(samples.iter().copied());
    }

    pub fn clear(&self) {
        if let Ok(mut ring) = self.ring.lock() {
            ring.clear();
        }
    }

    pub fn set_volume(&self, volume: f32) {
        self.volume
            .store(volume.clamp(0.0, 1.5).to_bits(), Ordering::Relaxed);
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }

    pub fn buffered_samples(&self) -> usize {
        self.ring.lock().map(|ring| ring.len()).unwrap_or(0)
    }

    pub fn buffered_ms(&self) -> u32 {
        downlink_ms(self.buffered_samples())
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    pub fn take_error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|mut slot| slot.take())
    }

    fn fail(&self, message: String) {
        if let Ok(mut slot) = self.error.lock() {
            *slot = Some(message);
        }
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
    let state = Arc::new(RenderState {
        ring: Mutex::new(VecDeque::with_capacity(RING_LIMIT)),
        volume: AtomicU32::new(volume.clamp(0.0, 1.5).to_bits()),
        stop: AtomicBool::new(false),
        alive: AtomicBool::new(true),
        error: Mutex::new(None),
    });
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
        Err(_) => {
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
    devices::com_init();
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
    let mut resampler = Resampler::new(DOWNLINK_RATE, device_rate);
    client
        .start_stream()
        .map_err(|e| anyhow!("启动播放失败: {e}"))?;
    let _ = ready.send(Ok((resolved, device_rate)));

    let mut taken: Vec<f32> = Vec::new();
    let mut scaled: Vec<f32> = Vec::new();
    let mut bytes: Vec<u8> = Vec::new();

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
        if let Ok(mut ring) = state.ring.lock() {
            for _ in 0..need {
                match ring.pop_front() {
                    Some(sample) => taken.push(sample),
                    None => break,
                }
            }
        }

        scaled.clear();
        resampler.process(&taken, &mut scaled);
        scaled.resize(available, 0.0);
        scaled.truncate(available);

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
