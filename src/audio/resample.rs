//! 流式线性重采样。

/// 单声道重采样器，保持跨块相位连续。
pub struct Resampler {
    step: f64,
    pos: f64,
    prev: f32,
    has_prev: bool,
    passthrough: bool,
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Self {
        let in_rate = in_rate.max(1);
        let out_rate = out_rate.max(1);
        Self {
            step: f64::from(in_rate) / f64::from(out_rate),
            pos: 0.0,
            prev: 0.0,
            has_prev: false,
            passthrough: in_rate == out_rate,
        }
    }

    /// 丢弃跨块状态，用于音频流出现断点时重新同步。
    pub fn reset(&mut self) {
        self.pos = 0.0;
        self.prev = 0.0;
        self.has_prev = false;
    }

    /// 处理一段输入，结果追加到 `out`。
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.passthrough {
            out.extend_from_slice(input);
            return;
        }
        if input.is_empty() {
            return;
        }

        // 有历史样本时，虚拟下标 0 指向上块的最后一个样本。
        let offset = usize::from(self.has_prev);
        let total = input.len() + offset;
        let at = |index: usize| -> f32 {
            if offset == 1 {
                if index == 0 {
                    self.prev
                } else {
                    input[index - 1]
                }
            } else {
                input[index]
            }
        };

        let mut pos = self.pos;
        while pos < (total as f64 - 1.0) {
            let index = pos as usize;
            let frac = (pos - index as f64) as f32;
            out.push(at(index) * (1.0 - frac) + at(index + 1) * frac);
            pos += self.step;
        }
        self.prev = at(total - 1);
        self.pos = (pos - (total as f64 - 1.0)).max(0.0);
        self.has_prev = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downsample_halves_length() {
        let mut resampler = Resampler::new(48_000, 24_000);
        let input: Vec<f32> = (0..480).map(|i| i as f32 / 480.0).collect();
        let mut out = Vec::new();
        resampler.process(&input, &mut out);
        assert!((out.len() as i32 - 240).abs() <= 1);
    }

    #[test]
    fn equal_rates_pass_through() {
        let mut resampler = Resampler::new(16_000, 16_000);
        let mut out = Vec::new();
        resampler.process(&[0.1, 0.2, 0.3], &mut out);
        assert_eq!(out, vec![0.1, 0.2, 0.3]);
    }

    #[test]
    fn reset_restarts_phase() {
        let mut resampler = Resampler::new(48_000, 16_000);
        let mut out = Vec::new();
        resampler.process(&[0.5; 96], &mut out);
        resampler.reset();

        let mut fresh = Resampler::new(48_000, 16_000);
        let mut expected = Vec::new();
        fresh.process(&[0.25; 96], &mut expected);

        let mut actual = Vec::new();
        resampler.process(&[0.25; 96], &mut actual);
        assert_eq!(actual, expected);
    }

    #[test]
    fn streaming_matches_single_pass_length() {
        let input: Vec<f32> = (0..1_000).map(|i| (i as f32 * 0.01).sin()).collect();
        let mut single = Resampler::new(48_000, 16_000);
        let mut expected = Vec::new();
        single.process(&input, &mut expected);

        let mut streamed = Resampler::new(48_000, 16_000);
        let mut actual = Vec::new();
        for chunk in input.chunks(64) {
            streamed.process(chunk, &mut actual);
        }
        let diff = (expected.len() as i32 - actual.len() as i32).abs();
        assert!(diff <= 2);
    }
}
