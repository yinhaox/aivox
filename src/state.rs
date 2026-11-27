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
        state.window_size[0] = state.window_size[0].clamp(1024.0, 8192.0);
        state.window_size[1] = state.window_size[1].clamp(640.0, 8192.0);
        state
    }

    /// 写回界面状态。
    pub fn save(&self) {
        let dir = config::data_dir();
        if fs::create_dir_all(&dir).is_err() {
            return;
        }
        if let Ok(raw) = serde_json::to_string_pretty(self) {
            let _ = fs::write(config::state_path(), raw);
        }
    }
}
