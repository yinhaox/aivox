//! WASAPI 音频：设备枚举、回环采集、播放、重采样、自检。

pub mod capture;
pub mod devices;
pub mod format;
pub mod render;
pub mod resample;
pub mod selftest;

/// 上行采样率（发送给模型）。
pub const UPLINK_RATE: u32 = 16_000;

/// 下行采样率（模型返回）。
pub const DOWNLINK_RATE: u32 = 24_000;

/// 上行帧长（毫秒）。
pub const FRAME_MS: u32 = 20;

/// 每帧采样点数。
pub const FRAME_SAMPLES: usize = (UPLINK_RATE as usize * FRAME_MS as usize) / 1000;

/// 线性峰值转 dBFS，静音返回 -120。
pub fn dbfs(peak: f32) -> f32 {
    if peak <= 1e-6 {
        return -120.0;
    }
    20.0 * peak.log10()
}

/// 下行采样点折算为毫秒。
pub fn downlink_ms(samples: usize) -> u32 {
    ((samples as u64 * 1000) / u64::from(DOWNLINK_RATE)) as u32
}
