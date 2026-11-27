//! 设备字节与单声道 f32 之间的转换。

use anyhow::{Result, anyhow};
use wasapi::{SampleType, WaveFormat};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sample {
    F32,
    I16,
    I32,
}

fn detect(fmt: &WaveFormat) -> Result<(Sample, usize, usize)> {
    let channels = fmt.get_nchannels() as usize;
    let bits = fmt.get_bitspersample() as usize;
    let frame_bytes = fmt.get_blockalign() as usize;
    if channels == 0 || frame_bytes == 0 {
        return Err(anyhow!("设备格式异常：声道数或块对齐为 0"));
    }
    let sample = match fmt.get_subformat() {
        Ok(SampleType::Float) => Sample::F32,
        Ok(SampleType::Int) => match bits {
            16 => Sample::I16,
            24 | 32 => Sample::I32,
            other => return Err(anyhow!("不支持 {other} 位整数采样")),
        },
        Err(_) => match bits {
            16 => Sample::I16,
            32 => Sample::F32,
            other => return Err(anyhow!("不支持 {other} 位采样")),
        },
    };
    Ok((sample, channels, frame_bytes))
}

/// 采集方向的格式转换器。
pub struct InputConverter {
    sample: Sample,
    channels: usize,
    frame_bytes: usize,
}

impl InputConverter {
    pub fn new(fmt: &WaveFormat) -> Result<Self> {
        let (sample, channels, frame_bytes) = detect(fmt)?;
        Ok(Self {
            sample,
            channels,
            frame_bytes,
        })
    }

    pub fn frame_bytes(&self) -> usize {
        self.frame_bytes
    }

    /// 多声道数据混成单声道并写入 `out`。
    pub fn to_mono(&self, data: &[u8], frames: usize, out: &mut Vec<f32>) {
        out.clear();
        out.reserve(frames);
        let channels = self.channels;
        match self.sample {
            Sample::F32 => {
                for frame in data.chunks_exact(self.frame_bytes).take(frames) {
                    let mut sum = 0.0f32;
                    for channel in 0..channels {
                        let at = channel * 4;
                        sum += f32::from_le_bytes([
                            frame[at],
                            frame[at + 1],
                            frame[at + 2],
                            frame[at + 3],
                        ]);
                    }
                    out.push(sum / channels as f32);
                }
            }
            Sample::I16 => {
                for frame in data.chunks_exact(self.frame_bytes).take(frames) {
                    let mut sum = 0i32;
                    for channel in 0..channels {
                        let at = channel * 2;
                        sum += i16::from_le_bytes([frame[at], frame[at + 1]]) as i32;
                    }
                    out.push(sum as f32 / channels as f32 / 32_768.0);
                }
            }
            Sample::I32 => {
                for frame in data.chunks_exact(self.frame_bytes).take(frames) {
                    let mut sum = 0i64;
                    for channel in 0..channels {
                        let at = channel * 4;
                        sum += i32::from_le_bytes([
                            frame[at],
                            frame[at + 1],
                            frame[at + 2],
                            frame[at + 3],
                        ]) as i64;
                    }
                    out.push(sum as f32 / channels as f32 / 2_147_483_648.0);
                }
            }
        }
    }
}

/// 播放方向的格式转换器。
pub struct OutputConverter {
    sample: Sample,
    channels: usize,
    frame_bytes: usize,
}

impl OutputConverter {
    pub fn new(fmt: &WaveFormat) -> Result<Self> {
        let (sample, channels, frame_bytes) = detect(fmt)?;
        Ok(Self {
            sample,
            channels,
            frame_bytes,
        })
    }

    /// 单声道样本按增益展开成设备字节。
    pub fn write_mono(&self, mono: &[f32], gain: f32, out: &mut Vec<u8>) {
        let channels = self.channels;
        out.clear();
        out.reserve(mono.len() * self.frame_bytes);
        for &sample in mono {
            let value = (sample * gain).clamp(-1.0, 1.0);
            match self.sample {
                Sample::F32 => {
                    let bytes = value.to_le_bytes();
                    for _ in 0..channels {
                        out.extend_from_slice(&bytes);
                    }
                }
                Sample::I16 => {
                    let bytes = ((value * 32_767.0) as i16).to_le_bytes();
                    for _ in 0..channels {
                        out.extend_from_slice(&bytes);
                    }
                }
                Sample::I32 => {
                    let bytes = ((value * 2_147_483_647.0) as i32).to_le_bytes();
                    for _ in 0..channels {
                        out.extend_from_slice(&bytes);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_float_mixes_to_average() {
        let format = WaveFormat::new(32, 32, SampleType::Float, 48_000, 2, None);
        let converter = InputConverter::new(&format).expect("格式应可识别");
        let mut data = Vec::new();
        data.extend_from_slice(&0.5f32.to_le_bytes());
        data.extend_from_slice(&(-0.5f32).to_le_bytes());
        let mut out = Vec::new();
        converter.to_mono(&data, 1, &mut out);
        assert_eq!(out.len(), 1);
        assert!(out[0].abs() < 1e-6);
    }

    #[test]
    fn mono_int16_roundtrip() {
        let format = WaveFormat::new(16, 16, SampleType::Int, 16_000, 1, None);
        let input = InputConverter::new(&format).expect("格式应可识别");
        let mut samples = Vec::new();
        input.to_mono(&(-16_384i16).to_le_bytes(), 1, &mut samples);
        assert!((samples[0] + 0.5).abs() < 1e-3);

        let output = OutputConverter::new(&format).expect("格式应可识别");
        let mut bytes = Vec::new();
        output.write_mono(&[0.5], 1.0, &mut bytes);
        assert_eq!(bytes, 16_383i16.to_le_bytes().to_vec());
    }

    #[test]
    fn gain_is_clamped() {
        let format = WaveFormat::new(16, 16, SampleType::Int, 16_000, 1, None);
        let output = OutputConverter::new(&format).expect("格式应可识别");
        let mut bytes = Vec::new();
        output.write_mono(&[1.0], 2.0, &mut bytes);
        assert_eq!(bytes, 32_767i16.to_le_bytes().to_vec());
    }
}
