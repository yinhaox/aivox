//! 设备自检：把测试音放进某个端点再从它自身抓回来，验证采集与播放链路。

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::audio::{DOWNLINK_RATE, capture, dbfs, render};
use crate::telemetry::Telemetry;

/// 测试音时长。
const TONE_SECS: f32 = 1.2;

/// 自检结果。
pub struct Report {
    pub ok: bool,
    pub peak_db: f32,
    pub detail: String,
}

/// 按设备类型选择自检方式：播放设备做环路回放，录音设备做电平检测。
pub fn check(device: &str, loopback: bool) -> Report {
    if loopback {
        loopback_test(device)
    } else {
        input_level(device)
    }
}

/// 录音设备：抓 2.5 秒，检测是否有声音输入。
fn input_level(device: &str) -> Report {
    let telemetry = Arc::new(Telemetry::new());
    let Ok(mut capture) = capture::start(device, Arc::clone(&telemetry)) else {
        return Report {
            ok: false,
            peak_db: -120.0,
            detail: "打开输入设备失败，请检查设备是否被独占".into(),
        };
    };
    let deadline = Instant::now() + Duration::from_millis(2_500);
    let mut peak = 0.0f32;
    while Instant::now() < deadline {
        peak = peak.max(telemetry.up_peak());
        std::thread::sleep(Duration::from_millis(20));
    }
    capture.stop();

    let peak_db = dbfs(peak);
    let ok = peak_db > -45.0;
    Report {
        ok,
        peak_db,
        detail: if ok {
            "输入电平正常".into()
        } else {
            "没有检测到声音：确认该设备的输入没被静音，并且确实有程序在往里输出；用虚拟线时检查播放端是否路由到它，然后重新自检。".into()
        },
    }
}

/// 播放设备：把测试音放进它自身再从回环抓回来。
pub fn loopback_test(device: &str) -> Report {
    let telemetry = Arc::new(Telemetry::new());
    let Ok(mut capture) = capture::start(device, Arc::clone(&telemetry)) else {
        return Report {
            ok: false,
            peak_db: -120.0,
            detail: "打开采集失败，请检查设备是否被其他程序独占".into(),
        };
    };
    let Ok(mut render) = render::start(device, Arc::clone(&telemetry), 1.0) else {
        capture.stop();
        return Report {
            ok: false,
            peak_db: -120.0,
            detail: "打开播放失败，请检查设备是否可用".into(),
        };
    };

    render.push(&tone(TONE_SECS));
    let deadline = Instant::now() + Duration::from_millis(1_800);
    let mut peak = 0.0f32;
    while Instant::now() < deadline {
        peak = peak.max(telemetry.up_peak());
        std::thread::sleep(Duration::from_millis(20));
    }
    capture.stop();
    render.stop();

    let peak_db = dbfs(peak);
    let ok = peak_db > -50.0;
    Report {
        ok,
        peak_db,
        detail: if ok {
            "采集与播放链路正常".into()
        } else {
            "没抓到回声：确认端点没有被独占或静音；如果它本来就没有回环通路，改选系统扬声器再自检，或直接用频道里的“试听”确认声音进麦。".into()
        },
    }
}

/// 把测试音送进播放目标，用于在语音频道里确认声音能进麦。
pub fn play_tone(device: &str) -> Result<(), String> {
    let telemetry = Arc::new(Telemetry::new());
    let mut render = render::start(device, telemetry, 1.0).map_err(|e| e.to_string())?;
    render.push(&tone(TONE_SECS));
    std::thread::sleep(Duration::from_millis(1_400));
    render.stop();
    Ok(())
}

/// 1 kHz 正弦波，首尾各 20 ms 淡入淡出。
fn tone(seconds: f32) -> Vec<f32> {
    let rate = DOWNLINK_RATE as f32;
    let total = (rate * seconds) as usize;
    let fade = (rate * 0.02) as usize;
    (0..total)
        .map(|index| {
            let phase = 2.0 * std::f32::consts::PI * 1_000.0 * index as f32 / rate;
            let mut gain = 1.0f32;
            if index < fade {
                gain = index as f32 / fade as f32;
            } else if index + fade > total {
                gain = (total - index) as f32 / fade as f32;
            }
            phase.sin() * 0.3 * gain
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_has_expected_length_and_amplitude() {
        let samples = tone(0.5);
        assert_eq!(samples.len(), (DOWNLINK_RATE as f32 * 0.5) as usize);
        let peak = samples.iter().fold(0.0f32, |peak, v| peak.max(v.abs()));
        assert!(peak > 0.2 && peak <= 0.31);
    }

    #[test]
    fn tone_starts_and_ends_quietly() {
        let samples = tone(0.2);
        assert!(samples[0].abs() < 1e-3);
        assert!(samples[samples.len() - 1].abs() < 0.2);
    }
}
