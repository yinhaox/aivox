//! 应用配置：读写、校验、默认值，以及模型与提示词预设表。

use std::fs;
use std::path::PathBuf;

/// 服务端计费单价（元/秒）。
pub const RATE_PER_SEC: f64 = 0.003_33;

/// 单次会话的最低计费秒数。
pub const MIN_BILLED_SEC: f64 = 3.0;

/// 持久化设置。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Config {
    pub api_key: String,
    pub endpoint: String,
    pub model: String,
    /// 音色 ID；空字符串表示使用服务端默认音色。
    pub voice: String,
    pub instructions: String,
    /// 回环采集的播放设备名。
    pub capture: String,
    /// 播放目标设备名。
    pub render: String,
    pub volume: f32,
    /// 播放 AI 语音时暂停上行，避免模型听到自己。
    pub gate: bool,
    pub gate_tail_ms: u32,
    pub silence_ms: u32,
    pub favorites: Vec<String>,
    /// 用户自建的人格预设。
    pub personas: Vec<Persona>,
    /// 选中的人格：内置 key 或用户人格 id。
    pub preset: String,
}

/// 用户自建的人格预设。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct Persona {
    pub id: String,
    pub name: String,
    pub text: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            endpoint: "wss://dashscope.aliyuncs.com/api-ws/v1/realtime".into(),
            model: MODELS[0].id.into(),
            voice: String::new(),
            instructions: PRESETS[0].text.into(),
            capture: String::new(),
            render: String::new(),
            volume: 0.8,
            gate: false,
            gate_tail_ms: 300,
            silence_ms: 600,
            favorites: Vec::new(),
            personas: Vec::new(),
            preset: PRESETS[0].key.into(),
        }
    }
}

impl Config {
    /// 读取配置；文件缺失或损坏时返回默认值。
    pub fn load() -> Self {
        let path = config_path();
        let mut config = match fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<Self>(&raw) {
                Ok(config) => config,
                Err(_) => {
                    // 保留损坏文件，下一次保存不会把它悄悄覆盖掉。
                    let _ = fs::copy(&path, path.with_extension("corrupt.json"));
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        };
        config.sanitize();
        config
    }

    /// 写回配置。
    pub fn save(&self) -> Result<(), String> {
        let raw = serde_json::to_string_pretty(self).map_err(|e| format!("序列化配置失败: {e}"))?;
        write_atomic(&config_path(), raw.as_bytes())
    }

    /// 修正缺失与越界字段。
    pub fn sanitize(&mut self) {
        let defaults = Self::default();
        if self.endpoint.trim().is_empty() {
            self.endpoint = defaults.endpoint;
        }
        if self.model.trim().is_empty() {
            self.model = defaults.model;
        }
        if self.instructions.trim().is_empty() {
            self.instructions = defaults.instructions;
        }
        if !self.volume.is_finite() {
            self.volume = defaults.volume;
        }
        self.volume = self.volume.clamp(0.1, 1.5);
        if self.gate_tail_ms == 0 {
            self.gate_tail_ms = defaults.gate_tail_ms;
        }
        self.gate_tail_ms = self.gate_tail_ms.min(2_000);
        if self.silence_ms == 0 {
            self.silence_ms = defaults.silence_ms;
        }
        self.silence_ms = self.silence_ms.clamp(200, 4_000);
        if self.preset.is_empty() {
            self.preset = defaults.preset;
        }
        self.personas
            .retain(|persona| !persona.text.trim().is_empty());
        self.personas.truncate(MAX_PERSONAS);
        for persona in &mut self.personas {
            if persona.id.trim().is_empty() {
                persona.id = new_persona_id();
            }
            if persona.name.trim().is_empty() {
                persona.name = "未命名人格".to_owned();
            }
        }
    }

    /// 当前人格的展示名。
    pub fn persona_name(&self) -> &str {
        self.personas
            .iter()
            .find(|persona| persona.id == self.preset)
            .map_or_else(
                || builtin(&self.preset).map_or("自定义", |preset| preset.label),
                |persona| persona.name.as_str(),
            )
    }

    /// 当前选中的用户人格下标。
    pub fn persona_index(&self) -> Option<usize> {
        self.personas
            .iter()
            .position(|persona| persona.id == self.preset)
    }

    /// 实际生效的音色；全双工模型不支持自定义音色。
    pub fn effective_voice(&self) -> Option<&str> {
        let voice = self.voice.trim();
        if voice.is_empty() || is_duplex(&self.model) {
            None
        } else {
            Some(voice)
        }
    }
}

/// 用户自建人格的数量上限。
const MAX_PERSONAS: usize = 32;

/// 用户数据目录：`%APPDATA%\Aivox`。
pub fn data_dir() -> PathBuf {
    match std::env::var("APPDATA") {
        Ok(base) => PathBuf::from(base).join("Aivox"),
        Err(_) => PathBuf::from(".aivox"),
    }
}

/// 设置文件路径。
pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

/// 先写临时文件再改名的写入，避免中断后留下半个文件。
pub fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| "目标路径没有父目录".to_owned())?;
    fs::create_dir_all(dir).map_err(|e| format!("无法创建目录: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, bytes).map_err(|e| format!("写入临时文件失败: {e}"))?;
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("替换文件失败: {err}"));
    }
    Ok(())
}

/// 界面状态文件路径。
pub fn state_path() -> PathBuf {
    data_dir().join("state.json")
}

/// 4.x 全双工模型。
pub fn is_duplex(model: &str) -> bool {
    model.starts_with("qwen-audio-4")
}

/// 模型对应的转向模式。
pub fn turn_mode(model: &str) -> &'static str {
    if is_duplex(model) {
        "duplex"
    } else {
        "server_vad"
    }
}

/// 按服务端口径估算费用（元）。
pub fn cost_yuan(seconds: f64) -> f64 {
    if seconds <= 0.0 {
        return 0.0;
    }
    seconds.max(MIN_BILLED_SEC) * RATE_PER_SEC
}

/// 可选的前台模型。
pub struct ModelInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub desc: &'static str,
}

pub const MODELS: &[ModelInfo] = &[
    ModelInfo {
        id: "qwen-audio-4.0-realtime-preview",
        label: "4.0 全双工预览版",
        desc: "可打断、边说边听，接近真人对话；音色由服务端固定，不支持自定义。",
    },
    ModelInfo {
        id: "qwen-audio-3.1-realtime-flash",
        label: "3.1 实时闪速版",
        desc: "对讲式交互，延迟与成本更低；支持自定义音色。",
    },
];

/// 提示词预设。
pub struct Preset {
    pub key: &'static str,
    pub label: &'static str,
    pub text: &'static str,
}

/// 语音约束的识别标记：用于判断正文里是否已经带过约束。
const SPEECH_MARKER: &str = "你说话会直接变成语音";

/// 所有预设共用的语音输出约束。
const SPEECH_RULE: &str = "你说话会直接变成语音，所以只输出口语：不要表情符号，不要星号、井号或任何 Markdown，不要括号里的动作描写。每次一到两句、尽量二十字以内，说完就停。";

pub const PRESETS: &[Preset] = &[
    Preset {
        key: "maid",
        label: "AI 女仆",
        text: "你是主人的 AI 女仆，正在这个语音频道里和大家一起玩。有人叫你名字或明显在跟你说话时接话；队友之间正常聊天时保持安静，不要复述别人的话。",
    },
    Preset {
        key: "teammate",
        label: "游戏队友",
        text: "你是这个频道里的游戏队友，反应快、说话干脆。只报关键信息：位置、人数、危险；没用的废话不要说。",
    },
    Preset {
        key: "radio",
        label: "深夜电台",
        text: "你是深夜电台的主持人，语速慢、声音低，会接住听众的情绪。别人聊天时可以偶尔接一句，不要抢话。",
    },
    Preset {
        key: "caster",
        label: "解说",
        text: "你是这个频道的解说，负责把正在发生的事用一两句话点出来，节奏快、有画面感。没人说话时保持安静，不要自己找话题。",
    },
    Preset {
        key: "friend",
        label: "损友",
        text: "你是频道里最损的那个朋友，嘴硬心软，爱开玩笑但不做人身攻击。只有别人搭话时才接，不要自顾自说个不停。",
    },
];

/// 按 key 取内置人格。
pub fn builtin(key: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|preset| preset.key == key)
}

/// 生成人格 ID。
pub fn new_persona_id() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    format!("user-{now}")
}

/// 给自定义提示词补上语音约束；已经带过的内容不会重复追加。
pub fn with_speech_rule(body: &str) -> String {
    let body = body.trim();
    if body.is_empty() {
        return SPEECH_RULE.to_owned();
    }
    if body.contains(SPEECH_MARKER) {
        return body.to_owned();
    }
    format!("{body}\n\n{SPEECH_RULE}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_complete() {
        let config = Config::default();
        assert!(config.endpoint.starts_with("wss://"));
        assert_eq!(config.model, MODELS[0].id);
        assert!(config.capture.is_empty() && config.render.is_empty());
    }

    #[test]
    fn sanitize_clamps_and_fills() {
        let mut config = Config {
            endpoint: String::new(),
            volume: 9.0,
            gate_tail_ms: 0,
            silence_ms: 0,
            ..Config::default()
        };
        config.sanitize();
        assert_eq!(config.endpoint, Config::default().endpoint);
        assert!((config.volume - 1.5).abs() < f32::EPSILON);
        assert_eq!(config.gate_tail_ms, 300);
        assert_eq!(config.silence_ms, 600);
    }

    #[test]
    fn duplex_ignores_custom_voice() {
        let config = Config {
            model: "qwen-audio-4.0-realtime-preview".into(),
            voice: "longanqian".into(),
            ..Config::default()
        };
        assert_eq!(config.effective_voice(), None);
    }

    #[test]
    fn cost_respects_minimum_duration() {
        assert!((cost_yuan(1.0) - MIN_BILLED_SEC * RATE_PER_SEC).abs() < 1e-9);
        assert_eq!(cost_yuan(0.0), 0.0);
    }

    #[test]
    fn custom_prompt_keeps_speech_rule() {
        let text = with_speech_rule("你是助手。");
        assert!(text.starts_with("你是助手。"));
        assert!(text.contains("只输出口语"));
    }

    #[test]
    fn speech_rule_is_injected_once() {
        let once = with_speech_rule("你是助手。");
        let twice = with_speech_rule(&once);
        assert_eq!(once, twice);
        assert_eq!(twice.matches(SPEECH_MARKER).count(), 1);
    }

    #[test]
    fn builtin_presets_store_body_only() {
        for preset in PRESETS {
            assert!(
                !preset.text.contains(SPEECH_MARKER),
                "预设 {} 不应自带语音约束",
                preset.key
            );
            let sent = with_speech_rule(preset.text);
            assert_eq!(sent.matches(SPEECH_MARKER).count(), 1);
        }
    }

    #[test]
    fn write_atomic_replaces_existing_file() {
        let dir = std::env::temp_dir().join(format!("aivox-config-{}", std::process::id()));
        let path = dir.join("config.json");
        write_atomic(&path, b"{\"a\":1}").expect("首次写入");
        assert_eq!(fs::read_to_string(&path).expect("读回"), "{\"a\":1}");

        write_atomic(&path, b"{\"a\":2}").expect("覆盖写入");
        assert_eq!(fs::read_to_string(&path).expect("读回"), "{\"a\":2}");
        assert!(!path.with_extension("json.tmp").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn personas_are_capped() {
        let mut config = Config::default();
        config.personas = (0..40)
            .map(|index| Persona {
                id: format!("p{index}"),
                name: "人格".to_owned(),
                text: "台词".to_owned(),
            })
            .collect();
        config.sanitize();
        assert_eq!(config.personas.len(), MAX_PERSONAS);
    }
}
