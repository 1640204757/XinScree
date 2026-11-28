# XinScreen（欣屏）

面向 Windows 的高性能开源录屏与截图桌面工具，采用日系黑白漫画描边 + 樱花粉点缀风格，支持全屏 / 区域录屏、双路音频采集、异常中断恢复以及全屏框选标注截图。

## 核心特性

- **高性能硬件录屏**：Windows Graphics Capture + D3D11 GPU 色彩转换 + Media Foundation 硬件编码（H.264 / HEVC，最高支持 120 FPS）。
- **双路音频采集**：支持系统声音（WASAPI Loopback）与麦克风同步录制（48 kHz AAC-LC）。
- **异常中断恢复**：先写 `.partial.mkv` 并定期刷新与更新录制清单，停止时无损转封装为 `.mp4`，异常中断后可在「文件」页尝试恢复已写入的片段。
- **全屏框选标注截图**：支持全局快捷键（默认 `Ctrl+Shift+S`）或悬浮胶囊触发，内置矩形框、箭头、画笔、文字、多色标记与撤销，支持 PNG / JPG / WebP 与剪贴板复制。
- **悬浮控制胶囊 & 系统托盘**：开录自动切换紧凑悬浮胶囊，关闭主窗最小化至 Windows 系统托盘，四个全局快捷键（开始/停止、暂停/继续、显示/隐藏悬浮条、框选截图）均可在「设置」中自定义。

## 架构概览

本仓库采用 3-crate Rust Workspace + React/TypeScript 前端：

- `crates/recording-protocol`：版本化 JSONL 控制命令、状态快照、错误码与录制清单（`.manifest.json`）约定。
- `crates/recorder-worker`：独立原生录制与截图引擎（WGC + D3D11 + Media Foundation + LGPL FFmpeg `libavformat`）。
- `crates/app-tauri`：Tauri v2 + React 19 + TypeScript 桌面端宿主（主界面、悬浮胶囊、截图遮罩与系统托盘）。

## 环境准备与构建

构建环境要求：Windows x64、Rust stable MSVC、MSVC C++ Build Tools 与 Windows SDK、WebView2 Runtime、Node.js 22.12+ 与 pnpm。

从仓库根目录执行：

```powershell
powershell -ExecutionPolicy Bypass -File .\scripts\fetch-ffmpeg-lgpl.ps1
pnpm --dir .\crates\app-tauri install --frozen-lockfile
pnpm --dir .\crates\app-tauri build
cargo test --workspace --locked
cargo build --release --locked -p recorder-worker

Push-Location .\crates\app-tauri
pnpm tauri build --no-bundle --ignore-version-mismatches
Pop-Location
```

运行时将 `app-tauri.exe`、`recorder-worker.exe` 和 7 个 FFmpeg DLL 置于同一目录（`target\release\` 已自动配齐），直接运行：

```powershell
.\target\release\app-tauri.exe
```

## 命令行引擎（无 UI 模式）

- 探测本机硬件能力：`cargo run -p recorder-worker -- capabilities`
- 录制测试（原画 60fps H.264，5 秒）：`cargo run -p recorder-worker -- record --monitor 0 --fps 60 --codec h264 --duration 5 --system-audio --mic`
- 崩溃恢复：`cargo run -p recorder-worker -- recover <包含_partial_mkv_的目录>`

## 开源许可

- XinScreen 自身源码采用 [MIT License](LICENSE)。
- 构建脚本下载的 FFmpeg 共享库采用 LGPL v3 或更高版本，详见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
