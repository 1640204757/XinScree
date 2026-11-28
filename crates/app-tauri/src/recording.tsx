import { useCallback, useEffect, useMemo, useState } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { Camera, Crop, Mic, Monitor as MonitorIcon, Pause, Play, RefreshCw, Square, Volume2 } from 'lucide-react'
import mascot from '../../../assets/brand/mascot-girl.png'
import { Cat, Heart, PixelBubble } from './graphics'
import { SelectBox } from './SelectBox'
import {
  active, errorText, labels, outputSize, timecode,
  type Action, type Capabilities, type Codec, type Desktop, type Draft, type Mode,
  type Quality, type Region, type ScreenshotResult, type Sources, type State, type Target,
} from './model'

const modes = [
  ['monitor', '全屏', MonitorIcon], ['region', '区域', Crop],
] as const

const capsQuery = { kind: 'capabilities' }
const sourcesQuery = { kind: 'sources' }
const isCapturing = (state: State) => state === 'paused' || state === 'recording'

type Props = {
  desktop?: Desktop
  state: State
  visible: boolean
  pending: boolean
  act: (action: Action, draft?: Draft) => Promise<void>
  onOpenFiles: () => void
}

function AudioMeter({ name, icon: Icon, checked, onChange, disabled, peak }: {
  name: string
  icon: typeof Mic
  checked: boolean
  onChange: (value: boolean) => void
  disabled: boolean
  peak?: number
}) {
  const blocks = checked && peak != null ? Math.ceil(Math.max(0, Math.min(1, (peak + 60) / 60)) * 8) : 0
  return <div className="audio-card">
    <label>
      <Icon size={14} strokeWidth={2} /><span>{name}</span>
      <input className="switch" type="checkbox" checked={checked} disabled={disabled} onChange={e => onChange(e.target.checked)} />
    </label>
    <div className="meter" role="meter" aria-label={name + ' 电平'} aria-valuemin={-96} aria-valuemax={0} aria-valuenow={checked ? peak ?? -96 : -96}>
      {Array.from({ length: 8 }, (_, i) => <i key={i} className={i < blocks ? 'lit' : ''} />)}
    </div>
  </div>
}

export function RecordingPage({ desktop, state, visible, pending, act, onOpenFiles }: Props) {
  const [sources, setSources] = useState<Sources>()
  const [caps, setCaps] = useState<Capabilities>()
  const [loadingSources, setLoadingSources] = useState(false)
  const [sourceError, setSourceError] = useState('')
  const [windowDevice, setWindowDevice] = useState('')
  const [monitorIndex, setMonitorIndex] = useState<number>()
  const [windowHandle, setWindowHandle] = useState<number>()
  const [mode, setMode] = useState<Mode>('monitor')
  const [quality, setQuality] = useState<Quality>('native')
  const [rate, setRate] = useState(60)
  const [codec, setCodec] = useState<Codec>('h264')
  const [systemAudio, setSystemAudio] = useState(true)
  const [microphone, setMicrophone] = useState(false)
  const [region, setRegion] = useState<Region>({ x: 0, y: 0, width: 0, height: 0 })
  const [shotBusy, setShotBusy] = useState(false)
  const [shotSaved, setShotSaved] = useState('')

  const busy = active(state)
  const captureRunning = isCapturing(state)
  const desktopReady = !!desktop
  const refreshSources = useCallback(async () => {
    setLoadingSources(true)
    setSourceError('')
    try {
      const [src, codecs] = await Promise.all([
        invoke<{ sources: Sources }>('worker_query', { query: sourcesQuery }),
        invoke<{ report: Capabilities }>('worker_query', { query: capsQuery }),
      ])
      setSources(src.sources)
      setCaps(codecs.report)
    } catch (e) { setSourceError(errorText(e)) }
    finally { setLoadingSources(false) }
  }, [])

  useEffect(() => { if (desktopReady) void refreshSources() }, [desktopReady, refreshSources])
  const monitors = sources?.monitors ?? []
  const windows = sources?.windows.filter(item => item.title !== 'XinScreen' && item.title !== 'XinScreen 录制控制条') ?? []
  const primary = monitors.find(m => m.is_primary && !m.is_hdr) ?? monitors.find(m => !m.is_virtual_adapter && !m.is_hdr) ?? monitors[0]
  const monitor = monitors.find(m => m.index === monitorIndex) ?? primary
  const windowSource = windows.find(w => w.hwnd === windowHandle) ?? windows[0]
  const handle = mode === 'window' ? windowSource?.hwnd : undefined

  useEffect(() => {
    let stale = false
    setWindowDevice('')
    if (handle != null) void invoke<string>('window_display', { hwnd: handle })
      .then(name => { if (!stale) setWindowDevice(name) }).catch(() => {})
    return () => { stale = true }
  }, [handle])

  const selectedDisplay = mode === 'window' ? monitors.find(m => m.device_name === windowDevice) ?? primary : monitor
  useEffect(() => {
    if (monitor) setRegion({ x: 0, y: 0, width: monitor.width, height: monitor.height })
  }, [monitor])

  const validRegion = !!monitor && Object.values(region).every(Number.isInteger) &&
    region.x >= 0 && region.y >= 0 && region.width >= 2 && region.height >= 2 &&
    region.x + region.width <= monitor.width && region.y + region.height <= monitor.height

  const target = useMemo<Target | undefined>(() => {
    if (!selectedDisplay || selectedDisplay.is_hdr) return undefined
    if (mode === 'window') return windowSource ? { kind: 'window', hwnd: windowSource.hwnd } : undefined
    if (mode === 'region') return validRegion && monitor ? { kind: 'region', monitor_index: monitor.index, ...region } : undefined
    return monitor && { kind: 'monitor', index: monitor.index, device_name: monitor.device_name }
  }, [mode, monitor, region, selectedDisplay, validRegion, windowSource])

  const frameChoices = [30, 60, 120].filter(fps => fps <= (selectedDisplay?.refresh_hz || 30))
  const selectedRate = frameChoices.includes(rate) ? rate : frameChoices.at(-1)
  const codecChoices = caps?.hardware_encoders.filter(item => item.hardware).map(item => item.codec) ?? []
  const selectedCodec = codecChoices.includes(codec) ? codec : codecChoices.includes('h264') ? 'h264' : codecChoices[0]
  const width = mode === 'window' ? windowSource?.width : mode === 'region' ? region.width : monitor?.width
  const height = mode === 'window' ? windowSource?.height : mode === 'region' ? region.height : monitor?.height
  const out = width && height ? outputSize(width, height, quality) : undefined
  const outWidth = out?.[0]
  const outHeight = out?.[1]
  const hasSystemAudio = !!sources?.playback_endpoints.length
  const hasMic = !!sources?.capture_endpoints.length
  const draft = useMemo<Draft | undefined>(() => {
    if (!target || !selectedRate || !selectedCodec || !outWidth || !outHeight) return
    return {
      target, fps: selectedRate, codec: selectedCodec,
      resolution: quality === 'native' ? { mode: 'native' } : { mode: 'scale', width: outWidth, height: outHeight },
      system_audio: hasSystemAudio && systemAudio, mic_audio: hasMic && microphone,
    }
  }, [target, selectedRate, selectedCodec, outWidth, outHeight, quality, hasSystemAudio, systemAudio, hasMic, microphone])

  useEffect(() => {
    if (desktopReady) void invoke('set_draft', { draft: draft ?? null }).catch(e => setSourceError(errorText(e)))
  }, [desktopReady, draft])

  useEffect(() => {
    let alive = true
    let unlisten: (() => void) | undefined
    void (async () => {
      unlisten = await listen<ScreenshotResult>('screenshot-saved', ({ payload }) => {
        if (!alive) return
        const name = payload.output_path.split(/[/\\]/).pop() || payload.output_path
        setShotSaved(`截图已保存：${name} (${payload.width}×${payload.height})`)
      })
    })()
    return () => { alive = false; unlisten?.() }
  }, [])

  async function takeScreenshot() {
    if (shotBusy || busy) return
    setShotBusy(true)
    setSourceError('')
    setShotSaved('')
    try {
      await invoke('start_screenshot', { monitorIndex: monitor?.index ?? null })
    } catch (e) {
      setSourceError(errorText(e))
    } finally {
      setShotBusy(false)
    }
  }

  const displayWarning = selectedDisplay?.is_hdr ? '此显示器开启了 HDR。请关闭 HDR 后重新检测。'
    : sources && !codecChoices.length ? '没有检测到可用的硬件编码器。'
    : sources && mode === 'window' && !windowSource ? '没有可录制的窗口。打开窗口后重新检测。'
    : mode === 'region' && !validRegion ? '选区须位于所选显示器内，宽高至少为 2 像素。' : ''

  return <section className="record-layout" aria-labelledby="record-title">
    <div className="record-controls">
      <header className="section-heading">
        <h1 id="record-title">录制</h1>
        <button className="icon-button" type="button" title="重新检测来源" aria-label="重新检测来源" disabled={busy || loadingSources || !desktopReady} onClick={() => void refreshSources()}><RefreshCw size={15} className={loadingSources ? 'spin' : ''} /></button>
      </header>
      <fieldset className="control-group" disabled={busy}>
        <legend>录制模式</legend>
        <div className="segments">
          {modes.map(([key, name, Icon]) => <button type="button" key={key} className={mode === key ? 'selected' : ''} aria-pressed={mode === key} onClick={() => setMode(key)}>
            <Icon size={15} strokeWidth={1.8} /><span>{name}</span>{mode === key && <Heart size={10} />}
          </button>)}
        </div>
        <label className="sr-only" htmlFor="monitor-source">录制显示器</label>
        <SelectBox
          id="monitor-source"
          disabled={busy || !monitors.length}
          value={monitor ? String(monitor.index) : ''}
          placeholder="等待显示器…"
          options={monitors.map((item, idx) => ({
            value: String(item.index),
            label: `${item.friendly_name || `显示器 ${idx + 1}`} · ${item.width}×${item.height}${item.is_hdr ? ' · HDR' : ''}`,
          }))}
          onChange={val => setMonitorIndex(Number(val))}
        />
        {mode === 'region' && <div className="region-grid">
          {(['x', 'y', 'width', 'height'] as const).map((key, idx) => <label key={key}>{['X', 'Y', '宽', '高'][idx]}
            <input className="control" type="number" min={idx < 2 ? 0 : 2}
              max={idx % 2 === 0 ? monitor?.width : monitor?.height}
              value={Number.isNaN(region[key]) ? '' : region[key]} onChange={e => setRegion(prev => ({ ...prev, [key]: e.target.valueAsNumber }))} />
          </label>)}
        </div>}
      </fieldset>

      <fieldset className="quality-grid" disabled={busy}>
        <label>输出质量
          <SelectBox
            disabled={busy}
            value={quality}
            options={[
              { value: 'native', label: '原画' },
              { value: '1080', label: '1080p' },
              { value: '720', label: '720p' },
            ]}
            onChange={val => setQuality(val as Quality)}
          />
        </label>
        <label>帧率
          <SelectBox
            disabled={busy || !selectedRate}
            value={selectedRate ? String(selectedRate) : ''}
            placeholder="不可用"
            options={[30, 60, 120].map(fps => ({
              value: String(fps),
              label: `${fps} FPS`,
              disabled: !frameChoices.includes(fps),
            }))}
            onChange={val => setRate(Number(val))}
          />
        </label>
        <label>编码格式
          <SelectBox
            disabled={busy || !selectedCodec}
            value={selectedCodec ?? ''}
            placeholder="等待检测…"
            options={[
              { value: 'h264', label: 'H.264', disabled: !codecChoices.includes('h264') },
              { value: 'hevc', label: 'HEVC', disabled: !codecChoices.includes('hevc') },
            ]}
            onChange={val => setCodec(val as Codec)}
          />
        </label>
      </fieldset>

      <div className="audio-grid">
        <AudioMeter name="系统声音" icon={Volume2} checked={hasSystemAudio && systemAudio} disabled={busy || !hasSystemAudio} onChange={setSystemAudio} peak={captureRunning ? desktop?.snapshot?.stats.system_peak_db : undefined} />
        <AudioMeter name="麦克风" icon={Mic} checked={hasMic && microphone} disabled={busy || !hasMic} onChange={setMicrophone} peak={captureRunning ? desktop?.snapshot?.stats.mic_peak_db : undefined} />
      </div>
      {(sourceError || displayWarning) && <p className="inline-error" role="status">{sourceError || displayWarning}</p>}

      <div className="record-footer">
        <button className="comic-button primary-button" type="button" title={`开始 / 停止录屏 · ${desktop?.settings.shortcuts[0] ?? 'Ctrl+Shift+R'}`} disabled={pending || (!draft && !busy) || (busy && !captureRunning)} onClick={() => void act('toggle_recording', busy ? undefined : draft)}>
          {busy ? <Square size={13} fill="currentColor" /> : <span className="record-mark" />}
          <span>{busy ? captureRunning ? '停止录制' : '处理中…' : '开始录制'}</span>
          {captureRunning ? <time>{timecode(desktop?.snapshot?.stats.elapsed_ms ?? 0)}</time> : <kbd className="btn-kbd">{desktop?.settings.shortcuts[0] ?? 'Ctrl+Shift+R'}</kbd>}
        </button>
        {!busy && <button className="comic-button" type="button" title={`框选截图 · ${desktop?.settings.shortcuts[3] ?? 'Ctrl+Shift+S'}`} disabled={pending || shotBusy || !monitor} onClick={() => void takeScreenshot()}>
          <Camera size={15} /><span>{shotBusy ? '准备中…' : '截图'}</span><kbd className="btn-kbd">{desktop?.settings.shortcuts[3] ?? 'Ctrl+Shift+S'}</kbd>
        </button>}
        {captureRunning && <button className="comic-button" type="button" title={state === 'paused' ? '继续' : '暂停'} aria-label={state === 'paused' ? '继续' : '暂停'} disabled={pending} onClick={() => void act('toggle_pause')}>{state === 'paused' ? <Play size={15}/> : <Pause size={15}/>}</button>}
      </div>
      {shotSaved && <button type="button" className="text-button saved-link" onClick={() => void invoke('open_output_dir')}>{shotSaved} · 打开目录</button>}
      {state === 'completed' && <button type="button" className="text-button saved-link" onClick={onOpenFiles}>录像已保存 · 查看文件</button>}
    </div>

    <aside className="character" aria-label="录制状态">
      <div className="mascot-status" role="status"><PixelBubble tail>{labels[state]}</PixelBubble></div>
      <Heart size={22} />
      <img className="mascot" src={mascot} alt="黑白双麻花辫漫画女生" draggable={false} />
      <div className="mascot-cat"><Cat lounge /></div>
    </aside>
  </section>
}