//! 跨线程共享的运行期数据：电平、波形、计费秒数、AI 播放状态。
//!
//! 音频线程与网络线程只写，界面只读。

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

/// 波形环形缓冲的采样点数。
const WAVE_LEN: usize = 480;

/// 运行期共享数据。
pub struct Telemetry {
    started: Instant,
    up_peak: AtomicU32,
    down_peak: AtomicU32,
    buffered_ms: AtomicU32,
    ai_until_ms: AtomicU64,
    frames_up: AtomicU64,
    usage_secs: AtomicU32,
    uplink_drops: AtomicU64,
    downlink_drops: AtomicU64,

    down_wave: Mutex<VecDeque<f32>>,
}

impl Telemetry {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            up_peak: AtomicU32::new(0),
            down_peak: AtomicU32::new(0),
            buffered_ms: AtomicU32::new(0),
            ai_until_ms: AtomicU64::new(0),
            frames_up: AtomicU64::new(0),
            usage_secs: AtomicU32::new(0),
            uplink_drops: AtomicU64::new(0),
            downlink_drops: AtomicU64::new(0),

            down_wave: Mutex::new(VecDeque::with_capacity(WAVE_LEN)),
        }
    }

    /// 进程内毫秒计时。
    pub fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// 记录采集侧一帧的峰值。
    pub fn push_uplink(&self, peak: f32) {
        self.up_peak.store(peak.to_bits(), Ordering::Relaxed);
        self.frames_up.fetch_add(1, Ordering::Relaxed);
    }

    pub fn push_downlink(&self, peak: f32, samples: &[f32]) {
        self.down_peak.store(peak.to_bits(), Ordering::Relaxed);
        push_wave(&self.down_wave, samples);
    }

    pub fn up_peak(&self) -> f32 {
        f32::from_bits(self.up_peak.load(Ordering::Relaxed))
    }

    pub fn down_peak(&self) -> f32 {
        f32::from_bits(self.down_peak.load(Ordering::Relaxed))
    }

    pub fn set_buffered_ms(&self, ms: u32) {
        self.buffered_ms.store(ms, Ordering::Relaxed);
    }

    pub fn buffered_ms(&self) -> u32 {
        self.buffered_ms.load(Ordering::Relaxed)
    }

    /// 登记一段待播放的 AI 音频，`tail_ms` 为防截断的尾部。
    pub fn mark_ai_audio(&self, duration_ms: u64, tail_ms: u64) {
        let until = self.now_ms() + duration_ms + tail_ms;
        self.ai_until_ms.fetch_max(until, Ordering::Relaxed);
    }

    pub fn is_ai_speaking(&self) -> bool {
        self.now_ms() < self.ai_until_ms.load(Ordering::Relaxed)
    }

    pub fn clear_ai_audio(&self) {
        self.ai_until_ms.store(0, Ordering::Relaxed);
    }

    pub fn frames_up(&self) -> u64 {
        self.frames_up.load(Ordering::Relaxed)
    }

    /// 记录一次上行因队列满丢弃。
    pub fn note_uplink_drop(&self) {
        self.uplink_drops.fetch_add(1, Ordering::Relaxed);
    }

    /// 记录下行因播放缓冲满被丢弃的采样点数。
    pub fn note_downlink_drop(&self, samples: usize) {
        self.downlink_drops
            .fetch_add(samples as u64, Ordering::Relaxed);
    }

    pub fn uplink_drops(&self) -> u64 {
        self.uplink_drops.load(Ordering::Relaxed)
    }

    pub fn downlink_drops(&self) -> u64 {
        self.downlink_drops.load(Ordering::Relaxed)
    }

    pub fn set_usage(&self, seconds: f64) {
        self.usage_secs
            .store((seconds as f32).to_bits(), Ordering::Relaxed);
    }

    pub fn usage(&self) -> f64 {
        f64::from(f32::from_bits(self.usage_secs.load(Ordering::Relaxed)))
    }

    pub fn down_wave(&self) -> Vec<f32> {
        snapshot(&self.down_wave)
    }
}

impl Default for Telemetry {
    fn default() -> Self {
        Self::new()
    }
}

fn push_wave(ring: &Mutex<VecDeque<f32>>, samples: &[f32]) {
    let Ok(mut ring) = ring.lock() else { return };
    for &sample in samples {
        if ring.len() >= WAVE_LEN {
            ring.pop_front();
        }
        ring.push_back(sample);
    }
}

fn snapshot(ring: &Mutex<VecDeque<f32>>) -> Vec<f32> {
    ring.lock()
        .map(|ring| ring.iter().copied().collect())
        .unwrap_or_default()
}
