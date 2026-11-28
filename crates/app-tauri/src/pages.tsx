import { useCallback, useEffect, useState } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { open } from '@tauri-apps/plugin-dialog'
import { ArchiveRestore, CircleAlert, FileVideo, FolderOpen, Play, RefreshCw, ShieldCheck } from 'lucide-react'
import { Cat, Heart } from './graphics'
import { SelectBox } from './SelectBox'
import { errorText, sizeLabel, timecode, type Desktop, type Entry, type Settings } from './model'

export function FilesPage({ desktop, busy }: { desktop?: Desktop; busy: boolean }) {
  const [entries, setEntries] = useState<Entry[]>()
  const [error, setError] = useState('')
  const [loading, setLoading] = useState(false)
  const [recovering, setRecovering] = useState(false)
  const [recovered, setRecovered] = useState<number>()
  const dir = desktop?.settings.output_dir
  const finalPath = desktop?.snapshot?.final_output_path

  const refresh = useCallback(async () => {
    if (!dir) return
    setLoading(true)
    setError('')
    try { setEntries((await invoke<{ entries: Entry[] }>('worker_query', { query: { kind: 'recordings' } })).entries) }
    catch (e) { setError(errorText(e)) }
    finally { setLoading(false) }
  }, [dir])
  useEffect(() => { void refresh() }, [refresh, busy, finalPath])
  const incomplete = entries?.filter(entry => entry.is_partial_recoverable) ?? []
  const recordings = entries?.filter(entry => !entry.is_partial_recoverable) ?? []

  async function recover() {
    setRecovering(true)
    setError('')
    setRecovered(undefined)
    try {
      const result = await invoke<{ entries: Entry[] }>('worker_query', { query: { kind: 'recover' } })
      setRecovered(result.entries.length)
      await refresh()
    } catch (e) { setError(errorText(e)) }
    finally { setRecovering(false) }
  }

  const openPath = (entry: Entry, reveal: boolean) => { void invoke('open_recording', { path: entry.path, reveal }).catch(e => setError(errorText(e))) }
  return <section className="subpage" aria-labelledby="files-title">
    <header className="section-heading subpage-heading">
      <h1 id="files-title">文件</h1>
      <div className="flex gap-2">
        <button className="comic-button" type="button" onClick={() => void invoke('open_output_dir').catch(e => setError(errorText(e)))} disabled={!dir}><FolderOpen size={15} />打开文件夹</button>
        <button className="icon-button" title="刷新文件" aria-label="刷新文件" disabled={!dir || loading || recovering} onClick={() => void refresh()}><RefreshCw size={16} className={loading ? 'spin' : ''} /></button>
      </div>
    </header>
    {incomplete.length > 0 && <div className="alert recovery-alert" role="status">
      <ArchiveRestore size={19} /><div><strong>有 {incomplete.length} 段录像可恢复</strong><p>将未完成的录像恢复并保存为 MP4。</p></div>
      <button className="comic-button primary-button" type="button" disabled={busy || recovering} onClick={() => void recover()}>{recovering ? '恢复中…' : '一键恢复'}</button>
    </div>}
    {recovered != null && <p role="status" className="file-result">已恢复 {recovered} 段录像。</p>}
    {error && <div className="alert" role="alert"><CircleAlert size={16} />{error}</div>}
    {recordings.length ? <ul className="file-list" aria-label="录像列表">
      {recordings.map(entry => <li key={entry.path}>
        <span className="file-icon"><FileVideo size={20} /></span>
        <div className="file-info"><strong title={entry.file_name}>{entry.file_name}</strong><span>{entry.width}×{entry.height} · {timecode(entry.duration_ms)} · {sizeLabel(entry.size_bytes)}</span></div>
        <button className="icon-button" type="button" title="打开所在目录" aria-label={`打开 ${entry.file_name} 所在目录`} onClick={() => openPath(entry, true)}><FolderOpen size={17} /></button>
        <button className="icon-button" type="button" title="播放" aria-label={`播放 ${entry.file_name}`} onClick={() => openPath(entry, false)}><Play size={17} /></button>
      </li>)}
    </ul> : <div className="empty-page"><FileVideo size={32} /><p>{loading ? '正在扫描录像…' : entries ? '还没有 MP4 录像' : '等待录像目录…'}</p></div>}
  </section>
}

export function SettingsPage({ desktop, busy }: { desktop?: Desktop; busy: boolean }) {
  const [error, setError] = useState('')
  const [saving, setSaving] = useState(false)
  const [editingShortcut, setEditingShortcut] = useState<number | null>(null)
  const value = desktop?.settings
  async function update(changed: Partial<Settings>) {
    if (!value) return
    setError('')
    setSaving(true)
    try { await invoke('save_settings', { next: { ...value, ...changed } }) }
    catch (e) { setError(errorText(e)) }
    finally { setSaving(false) }
  }
  useEffect(() => {
    if (editingShortcut === null || !value) return
    function onKey(e: KeyboardEvent) {
      e.preventDefault()
      e.stopPropagation()
      if (e.key === 'Escape') { setEditingShortcut(null); return }
      if (['Control', 'Shift', 'Alt', 'Meta'].includes(e.key)) return
      const parts: string[] = []
      if (e.ctrlKey) parts.push('Ctrl')
      if (e.altKey) parts.push('Alt')
      if (e.shiftKey) parts.push('Shift')
      const key = e.key.length === 1 ? e.key.toUpperCase() : e.key
      parts.push(key)
      const combo = parts.join('+')
      const nextShortcuts = [...value!.shortcuts] as [string, string, string, string]
      nextShortcuts[editingShortcut!] = combo
      setEditingShortcut(null)
      void update({ shortcuts: nextShortcuts })
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  })
  async function folder() {
    setError('')
    try {
      const dir = await open({ directory: true, multiple: false, defaultPath: value?.output_dir })
      if (typeof dir === 'string') await update({ output_dir: dir })
    } catch (e) { setError(errorText(e)) }
  }

  return <section className="subpage" aria-labelledby="settings-title">
    <header className="section-heading subpage-heading"><h1 id="settings-title">设置</h1></header>
    {error && <div className="alert" role="alert"><CircleAlert size={16} />{error}</div>}
    <div className="settings-group">
      <h2>保存位置</h2>
      <div className="directory-row"><span className="directory-path" title={value?.output_dir}>{value?.output_dir || '正在加载…'}</span>
        <button className="comic-button" type="button" disabled={!value || saving || busy} onClick={() => void folder()}><FolderOpen size={15} />选择目录</button>
      </div>
      <label className="setting-row"><span>截图保存格式</span>
        <SelectBox
          className="compact-select"
          disabled={!value || saving}
          value={value?.screenshot_format ?? 'png'}
          options={[
            { value: 'png', label: 'PNG（推荐 · 无损清晰）' },
            { value: 'jpg', label: 'JPG（体积小）' },
            { value: 'webp', label: 'WebP（高压缩）' },
          ]}
          onChange={val => void update({ screenshot_format: val as 'png' | 'jpg' | 'webp' })}
        />
      </label>
    </div>
    <div className="settings-group">
      <h2>录制窗口</h2>
      <label className="setting-row"><span>开录时收起主窗</span><input className="switch" type="checkbox" disabled={!value || saving} checked={!!value?.collapse_main} onChange={e => void update({ collapse_main: e.target.checked })} /></label>
      <label className="setting-row"><span>开录时隐藏悬浮条</span><input className="switch" type="checkbox" disabled={!value || saving} checked={!!value?.hide_pill} onChange={e => void update({ hide_pill: e.target.checked })} /></label>
      <label className="setting-row"><span>允许截图 / 录制悬浮条</span><input className="switch" type="checkbox" disabled={!value || saving} checked={!!value?.allow_capture_pill} onChange={e => void update({ allow_capture_pill: e.target.checked })} /></label>
    </div>
    <div className="settings-group">
      <h2>外观</h2>
      <label className="setting-row"><span>磨砂透明</span><input className="switch" type="checkbox" disabled={!value || saving || value.reduce_motion} checked={!!value && !value.white_background && !value.reduce_motion} onChange={e => void update({ white_background: !e.target.checked })} /></label>
      <label className="setting-row"><span>纯白背景</span><input className="switch" type="checkbox" disabled={!value || saving || value.reduce_motion} checked={!!value && (value.white_background || value.reduce_motion)} onChange={e => void update({ white_background: e.target.checked })} /></label>
      <label className="setting-row"><span>减少动画与磨砂开销</span><input className="switch" type="checkbox" disabled={!value || saving} checked={!!value?.reduce_motion} onChange={e => void update({ reduce_motion: e.target.checked })} /></label>
    </div>
    <div className="settings-group">
      <h2>全局快捷键（点击可自定义）</h2>
      {(['开始 / 停止录屏', '暂停 / 继续', '显示 / 隐藏悬浮条', '框选截图'] as const).map((label, index) => <div key={label} className="setting-row">
        <span>{label}{desktop && !desktop.shortcuts[index] && <small> · 未注册</small>}</span>
        <button type="button" className={`kbd-button ${editingShortcut === index ? 'recording' : ''}`} disabled={!value || saving} onClick={() => setEditingShortcut(editingShortcut === index ? null : index)}>
          <kbd>{editingShortcut === index ? '请按下组合键…' : value?.shortcuts[index] ?? ['Ctrl+Shift+R', 'Ctrl+Shift+P', 'Ctrl+Shift+H', 'Ctrl+Shift+S'][index]}</kbd>
        </button>
      </div>)}
    </div>
  </section>
}

export function AboutPage() {
  return <section className="subpage about-page" aria-labelledby="about-title">
    <header className="section-heading subpage-heading"><h1 id="about-title">关于</h1></header>
    <div className="about-card">
      <Cat /><div><h2>XinScreen</h2><p>Windows 桌面录屏 · v{__APP_VERSION__}</p></div><Heart size={25} />
    </div>
    <div className="settings-group licenses"><ShieldCheck size={20} /><div><h2>开源许可证</h2><p>XinScreen 源码采用 MIT 许可证。录制引擎使用 LGPL 构建的 FFmpeg 动态库，负责 MKV 封装与无损 MP4 转封装。</p><p>随程序分发的库及其对应源码和构建来源见第三方声明。</p></div></div>
  </section>
}