//! 实时协议客户端：WebSocket 连接、会话握手与下行事件解析。

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use crossbeam_channel::Sender;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

use crate::config;

/// 服务名固定写在连接 URL 上，与运行时可选的模型分开。
const SERVICE_MODEL: &str = "qwen-audio-3.1-live";

/// 单次写入的等待上限，避免服务端不读时会话线程卡死。
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// 建立会话所需的参数。
pub struct SessionConfig {
    pub endpoint: String,
    pub api_key: String,
    pub model: String,
    pub voice: Option<String>,
    pub instructions: String,
    pub silence_ms: u32,
}

/// 会话下行事件。
#[derive(Debug)]
pub enum Event {
    Ready,
    Audio(Vec<f32>),
    UserText(String),
    AiText(String),
    Usage(f64),
    /// 运行期可恢复的错误，会话仍然在线。
    Error(String),
    /// 连接或握手失败的终态，会话不会再就绪。
    Failed(String),
    Closed(String),
}

/// 上行音频句柄，可在任意线程使用。
#[derive(Clone)]
pub struct AudioSender {
    audio: mpsc::Sender<Vec<u8>>,
}

impl AudioSender {
    /// 测试用：接收端已关闭的空句柄。
    #[cfg(test)]
    pub fn detached() -> Self {
        let (audio, _receiver) = mpsc::channel(1);
        Self { audio }
    }

    /// 送入一帧 PCM16；返回 false 表示队列已满、该帧被丢弃。
    pub fn send(&self, pcm16: Vec<u8>) -> bool {
        match self.audio.try_send(pcm16) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => false,
            // 会话已结束，不再计入丢弃。
            Err(mpsc::error::TrySendError::Closed(_)) => true,
        }
    }
}

/// 运行中的会话。
pub struct Session {
    audio: mpsc::Sender<Vec<u8>>,
    stop: watch::Sender<bool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Session {
    /// 取得上行音频句柄。
    pub fn audio_sender(&self) -> AudioSender {
        AudioSender {
            audio: self.audio.clone(),
        }
    }

    /// 结束会话并等待线程退出。
    pub fn close(&mut self) {
        let _ = self.stop.send(true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

/// 建立会话；握手在后台线程完成，结果通过 `events` 回传。
pub fn connect(cfg: SessionConfig, events: Sender<Event>) -> Result<Session> {
    // 上行队列只留 4 帧（80ms）：再多只会换成延迟。
    let (audio, audio_rx) = mpsc::channel::<Vec<u8>>(4);
    let (stop, stop_rx) = watch::channel(false);

    let thread = std::thread::Builder::new()
        .name("session".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(err) => {
                    let _ = events.send(Event::Failed(format!("创建运行时失败: {err}")));
                    return;
                }
            };
            let result = runtime.block_on(run(cfg, audio_rx, &events, stop_rx));
            if let Err(err) = result {
                let _ = events.send(Event::Failed(err.to_string()));
            }
        })
        .map_err(|e| anyhow!("启动会话线程失败: {e}"))?;

    Ok(Session {
        audio,
        stop,
        thread: Some(thread),
    })
}

async fn run(
    cfg: SessionConfig,
    mut audio_rx: mpsc::Receiver<Vec<u8>>,
    events: &Sender<Event>,
    mut stop: watch::Receiver<bool>,
) -> Result<()> {
    let url = with_service_model(&cfg.endpoint);
    let mut request = url.into_client_request().context("连接地址无效")?;
    let authorization = HeaderValue::from_str(&format!("Bearer {}", cfg.api_key.trim()))
        .context("API Key 含有非法字符")?;
    request.headers_mut().insert("Authorization", authorization);

    let (socket, _response) = tokio::time::timeout(
        Duration::from_secs(10),
        tokio_tungstenite::connect_async(request),
    )
    .await
    .map_err(|_| anyhow!("连接超时"))?
    .context("连接失败")?;
    let (mut sink, mut stream) = socket.split();

    if send_text(&mut sink, session_update(&cfg).to_string())
        .await
        .is_err()
    {
        return Err(anyhow!("发送会话配置失败"));
    }

    // 等待 session.updated；期间可被取消，服务端报错则直接失败。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        tokio::select! {
            changed = stop.changed() => {
                let _ = changed;
                let _ = events.send(Event::Closed("已取消连接".to_owned()));
                return Ok(());
            }
            next = tokio::time::timeout_at(deadline, stream.next()) => {
                let message = next
                    .map_err(|_| anyhow!("等待会话就绪超时"))?
                    .ok_or_else(|| anyhow!("连接在握手阶段关闭"))?;
                match message? {
                    Message::Text(text) => match parse(text.as_str()) {
                        Some(Parsed::Updated) => break,
                        Some(Parsed::Failed(message)) => {
                            return Err(anyhow!("会话配置被拒绝: {message}"));
                        }
                        None => {}
                    },
                    Message::Ping(payload) => {
                        let _ = send_message(&mut sink, Message::Pong(payload)).await;
                    }
                    Message::Close(_) => return Err(anyhow!("服务端在握手阶段关闭连接")),
                    _ => {}
                }
            }
        }
    }
    let _ = events.send(Event::Ready);

    loop {
        tokio::select! {
            biased;
            changed = stop.changed() => {
                if changed.is_ok() {
                    let close = json!({"type": "session.close", "event_id": "evt_close"});
                    let _ = send_text(&mut sink, close.to_string()).await;
                    let _ = tokio::time::timeout(Duration::from_millis(500), sink.close()).await;
                }
                let _ = events.send(Event::Closed("会话已结束".to_owned()));
                return Ok(());
            }
            audio = audio_rx.recv() => {
                let Some(pcm16) = audio else {
                    let _ = events.send(Event::Closed("上行通道已关闭".to_owned()));
                    return Ok(());
                };
                let payload = json!({
                    "type": "session.input_audio.append",
                    "audio": STANDARD.encode(pcm16),
                });
                send_text(&mut sink, payload.to_string())
                    .await
                    .context("发送音频失败")?;
            }
            message = stream.next() => {
                let Some(message) = message else {
                    let _ = events.send(Event::Closed("服务端断开连接".to_owned()));
                    return Ok(());
                };
                match message.context("读取事件失败")? {
                    Message::Text(text) => {
                        if let Some(event) = decode(text.as_str())
                            && events.send(event).is_err()
                        {
                            return Ok(());
                        }
                    }
                    Message::Ping(payload) => {
                        let _ = send_message(&mut sink, Message::Pong(payload)).await;
                    }
                    Message::Close(_) => {
                        let _ = events.send(Event::Closed("服务端关闭连接".to_owned()));
                        return Ok(());
                    }
                    _ => {}
                }
            }
        }
    }
}

/// 带上限地写出一条文本帧。
async fn send_text<S>(sink: &mut S, text: String) -> Result<()>
where
    S: futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    tokio::time::timeout(SEND_TIMEOUT, sink.send(Message::text(text)))
        .await
        .map_err(|_| anyhow!("发送超时，连接可能已失效"))?
        .context("发送失败")
}

/// 心跳回复；失败不影响主循环。
async fn send_message<S>(sink: &mut S, message: Message) -> Result<()>
where
    S: futures_util::Sink<Message, Error = tokio_tungstenite::tungstenite::Error> + Unpin,
{
    let _ = tokio::time::timeout(SEND_TIMEOUT, sink.send(message)).await;
    Ok(())
}

/// 把服务模型写进查询串；已有的 `model=` 参数会被替换，其余参数保留。
fn with_service_model(endpoint: &str) -> String {
    let Ok(uri) = endpoint.parse::<tokio_tungstenite::tungstenite::http::Uri>() else {
        return format!("{endpoint}?model={SERVICE_MODEL}");
    };
    let mut pairs: Vec<String> = uri
        .query()
        .map(|query| {
            query
                .split('&')
                .filter(|pair| !pair.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    pairs.retain(|pair| !pair.to_ascii_lowercase().starts_with("model="));
    pairs.insert(0, format!("model={SERVICE_MODEL}"));
    let scheme = uri.scheme_str().unwrap_or("wss");
    let authority = uri.authority().map_or("", |authority| authority.as_str());
    let path = if uri.path().is_empty() {
        "/"
    } else {
        uri.path()
    };
    format!("{scheme}://{authority}{path}?{}", pairs.join("&"))
}

/// 构造首次会话配置。
fn session_update(cfg: &SessionConfig) -> Value {
    let mut turn = json!({ "type": config::turn_mode(&cfg.model) });
    if !config::is_duplex(&cfg.model) {
        turn["silence_duration_ms"] = json!(cfg.silence_ms.clamp(200, 4_000));
    }
    let mut session = json!({
        "model": cfg.model,
        "modalities": ["text", "audio"],
        "turn_detection": turn,
        "delegation": { "type": "client" },
        "instructions": cfg.instructions,
    });
    if let Some(voice) = &cfg.voice {
        session["voice"] = json!(voice);
    }
    json!({
        "type": "session.update",
        "event_id": "evt_update",
        "session": session,
    })
}

enum Parsed {
    Updated,
    Failed(String),
}

fn parse(text: &str) -> Option<Parsed> {
    let value: Value = serde_json::from_str(text).ok()?;
    match value.get("type")?.as_str()? {
        "session.updated" => Some(Parsed::Updated),
        "error" => Some(Parsed::Failed(error_text(&value))),
        _ => None,
    }
}

fn error_text(value: &Value) -> String {
    let error = value.get("error");
    error
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .or_else(|| error.and_then(Value::as_str))
        .map_or_else(|| value.to_string(), str::to_owned)
}

fn decode(text: &str) -> Option<Event> {
    let value: Value = serde_json::from_str(text).ok()?;
    match value.get("type")?.as_str()? {
        "session.output_audio.delta" => {
            let delta = value.get("delta")?.as_str()?;
            let bytes = STANDARD.decode(delta).ok()?;
            Some(Event::Audio(pcm16_to_float(&bytes)))
        }
        "session.input_transcript.delta" => {
            let delta = value.get("delta")?.as_str()?;
            if delta.is_empty() {
                None
            } else {
                Some(Event::UserText(delta.to_owned()))
            }
        }
        "session.output_transcript.delta" => {
            let delta = value.get("delta")?.as_str()?;
            if delta.is_empty() {
                None
            } else {
                Some(Event::AiText(delta.to_owned()))
            }
        }
        "session.usage.updated" => {
            let seconds = value.get("usage")?.get("seconds")?.as_f64()?;
            Some(Event::Usage(seconds))
        }
        "session.closed" => {
            let seconds = value
                .get("session")
                .and_then(|session| session.get("usage"))
                .and_then(|usage| usage.get("seconds"))
                .and_then(Value::as_f64);
            Some(Event::Closed(match seconds {
                Some(seconds) => format!("服务端结束会话，计费 {seconds:.1} 秒"),
                None => "服务端结束会话".to_owned(),
            }))
        }
        "error" => Some(Event::Error(error_text(&value))),
        _ => None,
    }
}

fn pcm16_to_float(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(2)
        .map(|pair| f32::from(i16::from_le_bytes([pair[0], pair[1]])) / 32_768.0)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(model: &str, voice: Option<&str>) -> SessionConfig {
        SessionConfig {
            endpoint: "wss://example.invalid/api-ws/v1/realtime".into(),
            api_key: "key".into(),
            model: model.into(),
            voice: voice.map(str::to_owned),
            instructions: "你好".into(),
            silence_ms: 600,
        }
    }

    #[test]
    fn duplex_model_uses_duplex_turn_detection() {
        let update = session_update(&config("qwen-audio-4.0-realtime-preview", None));
        assert_eq!(update["session"]["turn_detection"]["type"], "duplex");
        assert!(update["session"]["turn_detection"]["silence_duration_ms"].is_null());
    }

    #[test]
    fn vad_model_carries_silence_window() {
        let update = session_update(&config("qwen-audio-3.1-realtime-flash", Some("echo")));
        assert_eq!(update["session"]["turn_detection"]["type"], "server_vad");
        assert_eq!(
            update["session"]["turn_detection"]["silence_duration_ms"],
            600
        );
        assert_eq!(update["session"]["voice"], "echo");
    }

    #[test]
    fn service_model_is_appended_to_url() {
        assert_eq!(
            with_service_model("wss://host/path"),
            "wss://host/path?model=qwen-audio-3.1-live"
        );
        assert_eq!(
            with_service_model("wss://host/path?a=1"),
            "wss://host/path?model=qwen-audio-3.1-live&a=1"
        );
    }

    #[test]
    fn existing_model_parameter_is_replaced() {
        assert_eq!(
            with_service_model("wss://host/path?model=old&a=1&MODEL=other"),
            "wss://host/path?model=qwen-audio-3.1-live&a=1"
        );
    }

    #[test]
    fn transcripts_and_usage_are_decoded() {
        let user = decode(r#"{"type":"session.input_transcript.delta","delta":"喂"}"#);
        assert!(matches!(user, Some(Event::UserText(text)) if text == "喂"));

        let usage = decode(r#"{"type":"session.usage.updated","usage":{"seconds":12.5}}"#);
        assert!(matches!(usage, Some(Event::Usage(seconds)) if (seconds - 12.5).abs() < 1e-9));

        let error = decode(r#"{"type":"error","error":{"message":"bad voice"}}"#);
        assert!(matches!(error, Some(Event::Error(text)) if text == "bad voice"));
    }

    #[test]
    fn handshake_rejection_emits_failed_event() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定本地端口");
        let addr = listener.local_addr().expect("取本地地址");

        let server = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("创建服务端运行时");
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).expect("接管监听");
                let (stream, _) = listener.accept().await.expect("接受连接");
                let mut socket = tokio_tungstenite::accept_async(stream)
                    .await
                    .expect("完成握手");
                // 收到 session.update 后直接回错误。
                let _ = socket.next().await;
                let _ = socket
                    .send(Message::text(
                        r#"{"type":"error","error":{"message":"bad voice"}}"#,
                    ))
                    .await;
                tokio::time::sleep(Duration::from_millis(200)).await;
            });
        });

        let (events, receiver) = crossbeam_channel::unbounded();
        let session = connect(
            SessionConfig {
                endpoint: format!("ws://{addr}/api-ws/v1/realtime"),
                api_key: "key".into(),
                model: "qwen-audio-3.1-realtime-flash".into(),
                voice: None,
                instructions: "你好".into(),
                silence_ms: 600,
            },
            events,
        )
        .expect("发起连接");

        let event = receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("握手失败应产生终态事件");
        assert!(
            matches!(&event, Event::Failed(message) if message.contains("bad voice")),
            "期望 Failed，实际 {event:?}"
        );
        drop(session);
        let _ = server.join();
    }

    #[test]
    fn audio_delta_decodes_pcm16() {
        let payload = STANDARD.encode((-32_768i16).to_le_bytes());
        let event = decode(&format!(
            r#"{{"type":"session.output_audio.delta","delta":"{payload}"}}"#
        ));
        assert!(matches!(event, Some(Event::Audio(samples)) if samples[0] == -1.0));
    }
}
