import { useEffect, useState } from 'react'
import { createRoot } from 'react-dom/client'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import {
  Camera, CircleAlert, Clapperboard, EyeOff, Folder, Info, Maximize2, Minus, Pause, Play,
  Settings2, Square, X,
} from 'lucide-react'
import { Cat, Heart } from './graphics'
import { active, errorText, timecode, type Action, type Desktop, type Draft, type State } from './model'
import { RecordingPage } from './recording'
import { AboutPage, FilesPage, SettingsPage } from './pages'
import { SnipOverlay } from './snip'
import './style.css'

type Page = 'record' | 'files' | 'settings' | 'about'
const navigation = [
  ['record', '录制', Clapperboard], ['files', '文件', Folder],
  ['settings', '设置', Settings2], ['about', '关于', Info],
] as const

function useDesktop() {
  const [desktop, setDesktop] = useState<Desktop>()
  const [error, setError] = useState('')
  useEffect(() => {
    let alive = true
    let remove: (() => void) | undefined
    let gotEvent = false
    void invoke<Desktop>('desktop_state')
      .then(current => { if (alive && !gotEvent) setDesktop(current) })
      .catch(e => { if (alive) setError(errorText(e)) })
    void (async () => {
      remove = await listen<Desktop>('desktop-state', ({ payload }) => {
        gotEvent = true
        if (alive) setDesktop(payload)
      })
      if (!alive) remove()
    })().catch(e => { if (alive) setError(errorText(e)) })
    return () => { alive = false; remove?.() }
  }, [])
  return { desktop, error, setError }
}

function App({ pill }: { pill: boolean }) {
  const { desktop, error, setError } = useDesktop()
  const [page, setPage] = useState<Page>('record')
  const [pending, setPending] = useState(false)
  const state: State = desktop?.starting ? 'starting' : desktop?.snapshot?.state ?? 'idle'
  const isActive = active(state)
  const canControl = state === 'recording' || state === 'paused'
  const settings = desktop?.settings
  const snapshot = desktop?.snapshot

  async function act(action: Action, draft?: Draft) {
    setPending(true)
    setError('')
    try { await invoke('recording_action', { action, draft: draft ?? null }) }
    catch (e) { setError(errorText(e)) }
    finally { setPending(false) }
  }

  if (pill) return <div className={`pill-frame ${settings?.reduce_motion ? 'reduced' : ''}`} title={error || undefined}>
    <div className="pill-grip" data-tauri-drag-region><Cat lounge /></div>
    <div className="pill-timer" data-tauri-drag-region>
      <span className={`live-dot ${state === 'recording' ? 'pulse' : 'quiet'}`} aria-hidden />
      <span data-tauri-drag-region>{timecode(snapshot?.stats.elapsed_ms ?? 0)}</span>
    </div>
    <span className="pill-divider" aria-hidden />
    <button className="icon-button" type="button" aria-label="截图" title={`框选截图 · ${settings?.shortcuts[3] ?? 'Ctrl+Shift+S'}`} onClick={() => void invoke('start_screenshot', { monitorIndex: null }).catch(e => setError(errorText(e)))}>
      <Camera size={15} />
    </button>
    <button className="icon-button" type="button" aria-label={state === 'paused' ? '继续' : '暂停'} title={state === 'paused' ? '继续 · Ctrl+Shift+P' : '暂停 · Ctrl+Shift+P'} disabled={!canControl || pending} onClick={() => void act('toggle_pause')}>
      {state === 'paused' ? <Play size={15} /> : <Pause size={16} />}
    </button>
    <button className="icon-button" type="button" aria-label="隐藏控制条" title="隐藏控制条 · Ctrl+Shift+H" disabled={pending} onClick={() => void act('toggle_pill')}><EyeOff size={17} /></button>
    <button className="icon-button pill-stop" type="button" aria-label="停止" title="停止 · Ctrl+Shift+R" disabled={!canControl || pending} onClick={() => void act('toggle_recording')}><Square size={13} fill="currentColor" /></button>
  </div>

  const report = error || desktop?.notice || snapshot?.error?.message
  return <div className={`shell ${settings?.white_background || settings?.reduce_motion ? 'solid' : ''} ${settings?.reduce_motion ? 'reduced' : ''}`}>
    <header className="title-bar flex items-center justify-between" data-tauri-drag-region>
      <div className="brand flex items-center gap-2" data-tauri-drag-region><Cat /><span data-tauri-drag-region>XinScreen</span></div>
      <div className="title-actions flex items-center">
        <button className="icon-button" aria-label="最小化" title="最小化" onClick={() => void getCurrentWindow().minimize().catch(e => setError(errorText(e)))}><Minus size={16} /></button>
        <button className="icon-button" aria-label="最大化或还原" title="最大化或还原" onClick={() => void getCurrentWindow().toggleMaximize().catch(e => setError(errorText(e)))}><Maximize2 size={14} /></button>
        <button className="icon-button close-button" aria-label="关闭" title="关闭" onClick={() => void getCurrentWindow().close().catch(e => setError(errorText(e)))}><X size={17} /></button>
      </div>
    </header>
    <div className="app-body">
      <aside className="sidebar">
        <nav aria-label="页面">
          {navigation.map(([key, title, Icon]) => <button key={key} className={`nav-item ${page === key ? 'selected' : ''}`} aria-current={page === key ? 'page' : undefined} onClick={() => { setPage(key); setError('') }}>
            <Icon size={17} strokeWidth={1.85} /><span>{title}</span>{page === key && <Heart size={10} />}
          </button>)}
        </nav>
        <div className="sidebar-foot"><Cat lounge /></div>
      </aside>
      <main className={`workspace ${page === 'record' ? 'record-workspace' : ''}`}>
        {report && <div className="alert global-alert" role="status"><CircleAlert size={15} /><span>{report}</span>{error && <button className="icon-button" aria-label="关闭提示" onClick={() => setError('')}><X size={14} /></button>}</div>}
        <div hidden={page !== 'record'}><RecordingPage desktop={desktop} state={state} visible={page === 'record'} pending={pending} act={act} onOpenFiles={() => setPage('files')} /></div>
        {page === 'files' && <FilesPage desktop={desktop} busy={isActive} />}
        {page === 'settings' && <SettingsPage desktop={desktop} busy={isActive} />}
        {page === 'about' && <AboutPage />}
      </main>
    </div>
  </div>
}

const viewMode = new URLSearchParams(location.search).get('view')
createRoot(document.getElementById('root')!).render(
  viewMode === 'snip' ? <SnipOverlay /> : <App pill={viewMode === 'pill'} />
)