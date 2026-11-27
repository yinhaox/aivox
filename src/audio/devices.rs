//! 设备枚举与按名称打开端点。

use std::sync::mpsc::{self, Receiver};

use anyhow::{Result, anyhow};
use wasapi::{Device, DeviceEnumerator, Direction};

/// 一个音频端点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub name: String,
    pub id: String,
    /// 播放设备为真，录音设备为假。
    pub is_render: bool,
}

thread_local! {
    /// 每个线程只初始化一次 COM，重复调用不再累加引用计数。
    static COM_READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 在当前线程初始化 COM，返回该线程的 COM 是否可用。
pub fn com_init() -> bool {
    COM_READY.with(|ready| {
        if ready.get() {
            return true;
        }
        let ok = wasapi::initialize_mta().is_ok();
        ready.set(ok);
        ok
    })
}

/// 线程内 COM 生命周期：析构时释放初始化引用。
pub struct ComGuard {
    active: bool,
}

impl ComGuard {
    pub fn new() -> Self {
        Self { active: com_init() }
    }
}

impl Default for ComGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.active {
            COM_READY.with(|ready| ready.set(false));
            wasapi::deinitialize();
        }
    }
}

/// 枚举活动端点，播放设备在前。
pub fn list() -> Result<Vec<DeviceInfo>> {
    com_init();
    let enumerator = DeviceEnumerator::new().map_err(|e| anyhow!("创建设备枚举器失败: {e}"))?;
    let mut devices = Vec::new();
    for direction in [Direction::Render, Direction::Capture] {
        let collection = enumerator
            .get_device_collection(direction)
            .map_err(|e| anyhow!("读取设备列表失败: {e}"))?;
        let count = collection
            .get_nbr_devices()
            .map_err(|e| anyhow!("读取设备数量失败: {e}"))?;
        for index in 0..count {
            let Ok(device) = collection.get_device_at_index(index) else {
                continue;
            };
            let name = device
                .get_friendlyname()
                .unwrap_or_else(|_| "未知设备".to_owned());
            if name.trim().is_empty() {
                continue;
            }
            devices.push(DeviceInfo {
                name,
                id: device.get_id().unwrap_or_default(),
                is_render: direction == Direction::Render,
            });
        }
    }
    Ok(devices)
}

/// 在后台线程枚举设备，界面线程不直接接触 COM。
pub fn list_async() -> Receiver<Result<Vec<DeviceInfo>>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("devices".into())
        .spawn(move || {
            let _com = ComGuard::new();
            let _ = sender.send(list());
        })
        .ok();
    receiver
}

/// 打开系统默认端点。
pub fn open_default(direction: Direction) -> Result<Device> {
    com_init();
    let enumerator = DeviceEnumerator::new().map_err(|e| anyhow!("创建设备枚举器失败: {e}"))?;
    enumerator
        .get_default_device(direction)
        .map_err(|e| anyhow!("打开系统默认设备失败: {e}"))
}

/// 解析设备名并判断方向：先按播放设备找（回环采集），再按录音设备找。
pub fn resolve(name: &str) -> Result<(Device, Direction)> {
    match open(name, Direction::Render) {
        Ok(device) => Ok((device, Direction::Render)),
        Err(render_error) => match open(name, Direction::Capture) {
            Ok(device) => Ok((device, Direction::Capture)),
            Err(_) => Err(render_error),
        },
    }
}

/// 按名称打开端点：精确匹配优先，其次互相包含，最后按设备 ID。
pub fn open(name: &str, direction: Direction) -> Result<Device> {
    com_init();
    let wanted = name.trim().to_lowercase();
    let enumerator = DeviceEnumerator::new().map_err(|e| anyhow!("创建设备枚举器失败: {e}"))?;
    let collection = enumerator
        .get_device_collection(direction)
        .map_err(|e| anyhow!("读取设备列表失败: {e}"))?;
    let count = collection
        .get_nbr_devices()
        .map_err(|e| anyhow!("读取设备数量失败: {e}"))?;

    let mut available = Vec::new();
    let mut fuzzy: Option<Device> = None;
    for index in 0..count {
        let Ok(device) = collection.get_device_at_index(index) else {
            continue;
        };
        let friendly = device.get_friendlyname().unwrap_or_else(|_| String::new());
        if wanted.is_empty() {
            return Ok(device);
        }
        if friendly.to_lowercase() == wanted
            || device.get_id().unwrap_or_default().to_lowercase() == wanted
        {
            return Ok(device);
        }
        // 模糊匹配只接受足够长的名字，避免 "In" 这类片段误命中。
        if fuzzy.is_none()
            && wanted.chars().count() >= 6
            && !friendly.is_empty()
            && (friendly.to_lowercase().contains(&wanted)
                || wanted.contains(&friendly.to_lowercase()))
        {
            fuzzy = Some(device);
        }
        available.push(friendly);
    }
    if let Some(device) = fuzzy {
        return Ok(device);
    }
    Err(anyhow!(
        "找不到设备“{name}”，当前可用：{}",
        available.join(" / ")
    ))
}

/// 按名称猜测一对虚拟声卡端点（采集源、播放目标）。
pub fn guess_virtual(devices: &[DeviceInfo]) -> Option<(Option<String>, Option<String>)> {
    let find = |needle: &str| {
        devices
            .iter()
            .find(|device| device.is_render && device.name.to_lowercase().contains(needle))
            .map(|device| device.name.clone())
    };
    let capture = find("cable-a").or_else(|| find("cable"));
    let render = find("cable-b");
    if capture.is_none() && render.is_none() {
        return None;
    }
    Some((capture, render))
}
