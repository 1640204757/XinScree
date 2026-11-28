export type Monitor = {
  index: number
  device_name: string
  friendly_name: string
  width: number
  height: number
  refresh_hz: number
  is_primary: boolean
  is_virtual_adapter: boolean
  is_hdr: boolean
}
export type WindowSource = { hwnd: number; title: string; width: number; height: number }
type Endpoint = { id: string; name: string; is_default: boolean }
export type Sources = { monitors: Monitor[]; windows: WindowSource[]; playback_endpoints: Endpoint[]; capture_endpoints: Endpoint[] }
export type Codec = 'h264' | 'hevc'
export type Capabilities = { hardware_encoders: { codec: Codec; name: string; hardware: boolean }[] }
export type Mode = 'monitor' | 'window' | 'region'
export type Region = { x: number; y: number; width: number; height: number }
export type Target =
  | { kind: 'monitor'; index: number; device_name: string }
  | { kind: 'window'; hwnd: number }
  | ({ kind: 'region'; monitor_index: number } & Region)
export type Quality = 'native' | '1080' | '720'
export type Draft = {
  target: Target
  fps: number
  codec: Codec
  resolution: { mode: 'native' } | { mode: 'scale'; width: number; height: number }
  system_audio: boolean
  mic_audio: boolean
}
export type ScreenshotFormat = 'png' | 'jpg' | 'webp'
export type Settings = {
  output_dir: string
  screenshot_format: ScreenshotFormat
  shortcuts: [string, string, string, string]
  collapse_main: boolean
  hide_pill: boolean
  allow_capture_pill: boolean
  white_background: boolean
  reduce_motion: boolean
}
export type State = 'idle' | 'starting' | 'recording' | 'paused' | 'stopping' | 'finalizing' | 'completed' | 'recoverable' | 'failed'
export type Snapshot = {
  state: State
  stats: { elapsed_ms: number; system_peak_db: number; mic_peak_db: number; bytes_written: number }
  final_output_path: string | null
  error: { code: string; message: string } | null
}
export type Desktop = {
  settings: Settings
  snapshot: Snapshot | null
  starting: boolean
  shortcuts: [boolean, boolean, boolean, boolean]
  notice: string | null
  recovery_point_ms: number | null
}
export type Entry = {
  file_name: string
  path: string
  size_bytes: number
  duration_ms: number
  width: number
  height: number
  modified_epoch_ms: number
  is_partial_recoverable: boolean
}
export type Preview = { data_url: string; width: number; height: number }
export type ScreenshotResult = { output_path: string; width: number; height: number }
export type Query =
  | { kind: 'capabilities' | 'sources' | 'recordings' | 'recover' }
  | { kind: 'preview'; target: Target; max_width: number }
  | { kind: 'screenshot'; target: Target }
export type Action = 'toggle_recording' | 'toggle_pause' | 'toggle_pill'

export const labels: Record<State, string> = {
  idle: '就绪 ♡', starting: '准备中', recording: '录制中 ●', paused: '已暂停',
  stopping: '保存中…', finalizing: '保存中…', completed: '已保存 ♡',
  recoverable: '异常', failed: '异常',
}
export const active = (state: State) => ['starting', 'recording', 'paused', 'stopping', 'finalizing'].includes(state)
export function timecode(ms: number) {
  const s = Math.floor(ms / 1000)
  return [Math.floor(s / 3600), Math.floor(s / 60) % 60, s % 60].map(n => String(n).padStart(2, '0')).join(':')
}
export function sizeLabel(bytes: number) {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`
}
export function outputSize(width: number, height: number, quality: Quality): [number, number] {
  const limit = quality === 'native' ? 1 : Math.min(1, Number(quality) / height, Number(quality) * (16 / 9) / width)
  return [width, height].map(n => Math.max(2, Math.floor(n * limit / 2) * 2)) as [number, number]
}
export function errorText(error: unknown) {
  return error instanceof Error ? error.message : String(error)
}