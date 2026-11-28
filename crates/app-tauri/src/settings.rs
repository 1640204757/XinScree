use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use recording_protocol::ScreenshotFormat;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub output_dir: String,
    pub screenshot_format: ScreenshotFormat,
    pub shortcuts: [String; 4],
    pub collapse_main: bool,
    pub hide_pill: bool,
    pub allow_capture_pill: bool,
    pub white_background: bool,
    pub reduce_motion: bool,
}

pub fn default_shortcuts() -> [String; 4] {
    [
        "Ctrl+Shift+R".into(),
        "Ctrl+Shift+P".into(),
        "Ctrl+Shift+H".into(),
        "Ctrl+Shift+S".into(),
    ]
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            output_dir: String::new(),
            screenshot_format: ScreenshotFormat::Png,
            shortcuts: default_shortcuts(),
            collapse_main: true,
            hide_pill: false,
            allow_capture_pill: false,
            white_background: false,
            reduce_motion: false,
        }
    }
}

fn path(app: &AppHandle) -> Result<PathBuf> {
    Ok(app.path().config_dir()?.join("XinScreen").join("settings.json"))
}

pub fn load(app: &AppHandle) -> Result<Settings> {
    let defaults = Settings {
        output_dir: app.path().video_dir().or_else(|_| app.path().home_dir().map(|p| p.join("Videos")))?
            .join("XinScreen").to_string_lossy().into_owned(),
        ..Settings::default()
    };
    let path = path(app)?;
    match fs::read(path) {
        Ok(bytes) => {
            let mut value: Settings = serde_json::from_slice(&bytes).context("无法读取 settings.json")?;
            if value.output_dir.is_empty() { value.output_dir = defaults.output_dir; }
            Ok(value)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(defaults),
        Err(e) => Err(e).context("无法打开 settings.json"),
    }
}

pub fn save(app: &AppHandle, settings: &Settings) -> Result<()> {
    let output = std::path::Path::new(&settings.output_dir);
    if !output.is_absolute() || (output.exists() && !output.is_dir()) {
        bail!("请选择绝对路径的录像文件夹");
    }
    let path = path(app)?;
    fs::create_dir_all(path.parent().context("设置目录不存在")?)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(settings)?)?;
    fs::rename(&tmp, path)?;
    Ok(())
}