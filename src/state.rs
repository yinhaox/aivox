//! 界面状态：窗口尺寸与面板开关，存在用户数据目录下。

use std::fs;

use crate::config;

/// 需要在重启后保留的界面状态。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct UiState {
    pub window_size: [f32; 2],
    pub logs_open: bool,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            window_size: [1180.0, 800.0],
            logs_open: false,
        }
    }
}

impl UiState {
    /// 读取界面状态，失败时返回默认值。
    pub fn load() -> Self {
        let mut state: Self = fs::read_to_string(config::state_path())
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        state.sanitize();
        state
    }

    /// 修正损坏或越界的窗口尺寸。
    fn sanitize(&mut self) {
        let defaults = Self::default();
        if !self.window_size.iter().all(|value| value.is_finite()) {
            self.window_size = defaults.window_size;
        }
        self.window_size[0] = self.window_size[0].clamp(1024.0, 8192.0);
        self.window_size[1] = self.window_size[1].clamp(640.0, 8192.0);
    }

    /// 写回界面状态。
    pub fn save(&self) {
        if let Ok(raw) = serde_json::to_string_pretty(self) {
            let _ = config::write_atomic(&config::state_path(), raw.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_finite_size_falls_back_to_default() {
        let mut state = UiState {
            window_size: [f32::NAN, 0.0],
            logs_open: true,
        };
        state.sanitize();
        assert_eq!(state.window_size, UiState::default().window_size);
    }

    #[test]
    fn small_and_large_sizes_are_clamped() {
        let mut state = UiState {
            window_size: [10.0, 99_999.0],
            ..UiState::default()
        };
        state.sanitize();
        assert_eq!(state.window_size, [1024.0, 8192.0]);
    }
}
