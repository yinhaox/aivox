//! 设备字节与单声道 f32 之间的转换。

use anyhow::{Result, anyhow};
use wasapi::{SampleType, WaveFormat};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sample {
    F32,
    I16,
    I24,
    I32,
}

impl Sample {
    /// 每个声道占用的字节数。
    fn bytes(self) -> usize {
        match self {
            Self::I16 => 2,
            Self::I24 => 3,
            Self::F32 | Self::I32 => 4,
        }
    }
}

/// 普通 WAVEFORMATEX 的格式标签。
const TAG_PCM: u16 = 1;
const TAG_FLOAT: u16 = 3;
/// 扩展格式：具体类型看子格式 GUID。
const TAG_EXTENSIBLE: u16 = 0xFFFE;

fn int_sample(bits: usize) -> Result<Sample> {
    match bits {
        16 => Ok(Sample::I16),
        24 => Ok(Sample::I24),
        32 => Ok(Sample::I32),
        other => Err(anyhow!("不支持 {other} 位整数采样")),
    }
}

fn float_sample(bits: usize) -> Result<Sample> {
    if bits == 32 {
        Ok(Sample::F32)
    } else {
        Err(anyhow!("不支持 {bits} 位浮点采样"))
    }
}

fn detect(fmt: &WaveFormat) -> Result<(Sample, usize, usize)> {
    let channels = fmt.get_nchannels() as usize;
    let bits = fmt.get_bitspersample() as usize;
    let frame_bytes = fmt.get_blockalign() as usize;
    if channels == 0 || frame_bytes == 0 {
        return Err(anyhow!("设备格式异常：声道数或块对齐为 0"));
    }
    // 按格式标签判定采样类型，避免把 32 位整数 PCM 误认成浮点。
    let sample = match fmt.wave_fmt.Format.wFormatTag {
        TAG_EXTENSIBLE => match fmt.get_subformat() {
            Ok(SampleType::Float) => float_sample(bits)?,
            Ok(SampleType::Int) => int_sample(bits)?,
            Err(_) => return Err(anyhow!("不支持的扩展子格式")),
        },
        TAG_PCM => int_sample(bits)?,
        TAG_FLOAT => float_sample(bits)?,
        other => return Err(anyhow!("不支持的设备格式标签 0x{other:04X}")),
    };
    validate_layout(sample, channels, frame_bytes)?;
    Ok((sample, channels, frame_bytes))
}

/// 校验块对齐能否容纳所有声道。
fn validate_layout(sample: Sample, channels: usize, frame_bytes: usize) -> Result<()> {
    let needed = channels * sample.bytes();
    if frame_bytes < needed {
        return Err(anyhow!(
            "设备格式异常：块对齐 {frame_bytes} 字节小于 {channels} 声道所需的 {needed} 字节"
        ));
    }
    Ok(())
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
            Sample::I24 => {
                for frame in data.chunks_exact(self.frame_bytes).take(frames) {
                    let mut sum = 0i64;
                    for channel in 0..channels {
                        let at = channel * 3;
                        let packed =
                            i32::from_le_bytes([frame[at], frame[at + 1], frame[at + 2], 0]);
                        // 24 位小端需要符号扩展到 32 位。
                        sum += i64::from((packed << 8) >> 8);
                    }
                    out.push(sum as f32 / channels as f32 / 8_388_608.0);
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
                Sample::I24 => {
                    let bytes = ((value * 8_388_607.0) as i32).to_le_bytes();
                    for _ in 0..channels {
                        out.extend_from_slice(&bytes[..3]);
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

    #[test]
    fn packed_24_bit_roundtrip() {
        // 24 位整数每声道 3 字节，块对齐按声道数缩放。
        let format = WaveFormat::new(24, 24, SampleType::Int, 48_000, 2, None);
        let input = InputConverter::new(&format).expect("格式应可识别");
        let mut data = Vec::new();
        data.extend_from_slice(&[0x00, 0x00, 0x40]); // +0.5 左声道
        data.extend_from_slice(&[0x00, 0x00, 0x40]); // +0.5 右声道
        let mut mono = Vec::new();
        input.to_mono(&data, 1, &mut mono);
        assert_eq!(mono.len(), 1);
        assert!((mono[0] - 0.5).abs() < 1e-3);

        let output = OutputConverter::new(&format).expect("格式应可识别");
        let mut bytes = Vec::new();
        output.write_mono(&[0.5], 1.0, &mut bytes);
        assert_eq!(bytes.len(), 6);
        assert_eq!(&bytes[..3], &[0xFF, 0xFF, 0x3F]);
    }

    #[test]
    fn negative_24_bit_is_sign_extended() {
        let format = WaveFormat::new(24, 24, SampleType::Int, 48_000, 1, None);
        let input = InputConverter::new(&format).expect("格式应可识别");
        let data = [0x00, 0x00, 0xC0]; // -0.5
        let mut mono = Vec::new();
        input.to_mono(&data, 1, &mut mono);
        assert!((mono[0] + 0.5).abs() < 1e-3);
    }

    #[test]
    fn block_align_smaller_than_channels_is_rejected() {
        // 2 声道 32 位需要 8 字节块对齐，只给 4 字节时读取会越界。
        assert!(validate_layout(Sample::F32, 2, 4).is_err());
        assert!(validate_layout(Sample::I24, 2, 6).is_ok());
        assert!(validate_layout(Sample::I24, 2, 4).is_err());
    }

    #[test]
    fn plain_pcm_32_bit_is_integer_not_float() {
        let base = WaveFormat::new(32, 32, SampleType::Int, 48_000, 1, None);
        let mut raw = *base.as_waveformatex_ref();
        raw.wFormatTag = TAG_PCM;
        let format = WaveFormat::from_waveformatex(raw).expect("应可解析为普通格式");
        let converter = InputConverter::new(&format).expect("32 位整数应可识别");

        // 0x4000_0000 按整数 PCM 是 +0.5，被当成浮点时读数会接近 0。
        let mut mono = Vec::new();
        converter.to_mono(&0x4000_0000i32.to_le_bytes(), 1, &mut mono);
        assert!((mono[0] - 0.5).abs() < 1e-3);
    }

    #[test]
    fn plain_float_16_bit_is_rejected() {
        let base = WaveFormat::new(16, 16, SampleType::Float, 48_000, 1, None);
        let mut raw = *base.as_waveformatex_ref();
        raw.wFormatTag = TAG_FLOAT;
        let format = WaveFormat::from_waveformatex(raw).expect("应可解析为普通格式");
        assert!(InputConverter::new(&format).is_err());
    }
}
