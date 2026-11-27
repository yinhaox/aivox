//! 回环采集：把某个播放设备正在输出声音转成 16 kHz 单声道 PCM16 帧。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use crossbeam_channel::{Receiver, Sender as FrameSender, bounded};
use wasapi::{Direction, StreamMode};

use super::devices;
use super::format::InputConverter;
use super::resample::Resampler;
use crate::audio::{FRAME_SAMPLES, UPLINK_RATE};
use crate::telemetry::Telemetry;

/// 一帧上行音频。
pub struct AudioFrame {
    pub pcm16: Vec<u8>,
}

/// 运行中的采集流。
pub struct Capture {
    pub device: String,
    pub device_rate: u32,
    /// 采集的是播放设备的回环，而不是麦克风。
    pub is_loopback: bool,
    pub frames: Receiver<AudioFrame>,
    stop: Arc<AtomicBool>,
    error: Arc<Mutex<Option<String>>>,
    join: Option<JoinHandle<()>>,
}

impl Capture {
    /// 线程退出后的错误信息。
    pub fn take_error(&self) -> Option<String> {
        self.error.lock().ok().and_then(|mut slot| slot.take())
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop();
    }
}

type Ready = std::sync::mpsc::Sender<Result<(String, u32, bool), String>>;

/// 打开一路回环采集，`device_name` 为播放设备名。
pub fn start(device_name: &str, telemetry: Arc<Telemetry>) -> Result<Capture> {
    let (sender, frames) = bounded::<AudioFrame>(64);
    let stop = Arc::new(AtomicBool::new(false));
    let error = Arc::new(Mutex::new(None));
    let (ready_sender, ready) = mpsc::channel::<Result<(String, u32, bool), String>>();

    let name = device_name.to_owned();
    let thread_stop = Arc::clone(&stop);
    let thread_error = Arc::clone(&error);
    let join = thread::Builder::new()
        .name("capture".into())
        .spawn(move || {
            let result = run(&name, sender, thread_stop, telemetry, &ready_sender);
            if let Err(err) = result
                && let Ok(mut slot) = thread_error.lock()
            {
                *slot = Some(err.to_string());
            }
        })
        .map_err(|e| anyhow!("启动采集线程失败: {e}"))?;

    match ready.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok((device, device_rate, is_loopback))) => Ok(Capture {
            device,
            device_rate,
            is_loopback,
            frames,
            stop,
            error,
            join: Some(join),
        }),
        Ok(Err(message)) => {
            let _ = join.join();
            Err(anyhow!(message))
        }
        Err(_) => {
            stop.store(true, Ordering::Relaxed);
            let _ = join.join();
            Err(anyhow!("打开采集设备超时"))
        }
    }
}

fn run(
    name: &str,
    sender: FrameSender<AudioFrame>,
    stop: Arc<AtomicBool>,
    telemetry: Arc<Telemetry>,
    ready: &Ready,
) -> Result<()> {
    devices::com_init();
    let (device, direction, resolved) = if name.trim().is_empty() {
        let device = devices::open_default(Direction::Render)
            .with_context(|| "打开系统默认播放设备（输入源）")?;
        let friendly = device
            .get_friendlyname()
            .unwrap_or_else(|_| "系统默认设备".to_owned());
        (device, Direction::Render, format!("系统默认（{friendly}）"))
    } else {
        let (device, direction) =
            devices::resolve(name).with_context(|| format!("打开输入源“{name}”"))?;
        let friendly = device
            .get_friendlyname()
            .unwrap_or_else(|_| name.to_owned());
        (device, direction, friendly)
    };
    let loopback = direction == Direction::Render;
    let mut client = device
        .get_iaudioclient()
        .map_err(|e| anyhow!("激活采集客户端失败: {e}"))?;
    let format = client
        .get_mixformat()
        .map_err(|e| anyhow!("读取设备格式失败: {e}"))?;
    let (default_period, min_period) = client
        .get_device_period()
        .map_err(|e| anyhow!("读取设备周期失败: {e}"))?;

    // 优先使用最小周期以降低延迟，设备拒绝时逐级退让。
    let mut initialized = false;
    for period in [min_period, default_period, 10_000_000] {
        let mode = StreamMode::PollingShared {
            autoconvert: false,
            buffer_duration_hns: period.max(10_000),
        };
        if client
            .initialize_client(&format, Direction::Capture, mode, None)
            .is_ok()
        {
            initialized = true;
            break;
        }
    }
    if !initialized {
        return Err(anyhow!("初始化回环采集失败（设备可能被独占）"));
    }

    let capture = client
        .get_audiocaptureclient()
        .map_err(|e| anyhow!("获取采集客户端失败: {e}"))?;
    let converter = InputConverter::new(&format)?;
    let device_rate = format.get_samplespersec();
    let mut resampler = Resampler::new(device_rate, UPLINK_RATE);
    client
        .start_stream()
        .map_err(|e| anyhow!("启动采集失败: {e}"))?;
    let _ = ready.send(Ok((resolved, device_rate, loopback)));

    let mut raw = vec![0u8; converter.frame_bytes() * (device_rate as usize / 10).max(1024)];
    let mut mono = Vec::new();
    let mut resampled = Vec::new();
    let mut pending: Vec<f32> = Vec::with_capacity(FRAME_SAMPLES * 4);

    while !stop.load(Ordering::Relaxed) {
        let frames = match capture.get_next_packet_size() {
            Ok(Some(0)) | Ok(None) => {
                thread::sleep(Duration::from_millis(4));
                continue;
            }
            Ok(Some(frames)) => frames as usize,
            Err(err) => {
                let _ = client.stop_stream();
                return Err(anyhow!("读取采集包大小失败: {err}"));
            }
        };

        let needed = frames * converter.frame_bytes();
        if raw.len() < needed {
            raw.resize(needed, 0);
        }
        let (read, _info) = match capture.read_from_device(&mut raw[..needed]) {
            Ok(result) => result,
            Err(err) => {
                let _ = client.stop_stream();
                return Err(anyhow!("读取采集数据失败: {err}"));
            }
        };
        if read == 0 {
            continue;
        }

        converter.to_mono(&raw[..needed], read as usize, &mut mono);
        resampled.clear();
        resampler.process(&mono, &mut resampled);
        pending.extend_from_slice(&resampled);

        while pending.len() >= FRAME_SAMPLES {
            let frame: Vec<f32> = pending.drain(..FRAME_SAMPLES).collect();
            let peak = frame
                .iter()
                .fold(0.0f32, |peak, value| peak.max(value.abs()));
            telemetry.push_uplink(peak);
            // 消费端跟不上时丢帧，避免延迟累积。
            let _ = sender.try_send(AudioFrame {
                pcm16: to_pcm16(&frame),
            });
        }
    }
    let _ = client.stop_stream();
    Ok(())
}

/// f32 单声道转 PCM16 小端字节。
pub fn to_pcm16(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * 32_767.0) as i16;
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_twenty_milliseconds() {
        let frame = to_pcm16(&vec![0.0; FRAME_SAMPLES]);
        assert_eq!(frame.len(), FRAME_SAMPLES * 2);
        assert_eq!(FRAME_SAMPLES, 320);
    }

    #[test]
    fn pcm16_clamps_out_of_range() {
        assert_eq!(to_pcm16(&[2.0]), 32_767i16.to_le_bytes().to_vec());
        assert_eq!(to_pcm16(&[-2.0]), (-32_767i16).to_le_bytes().to_vec());
    }
}
