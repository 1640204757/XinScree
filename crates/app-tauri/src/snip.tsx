import { useEffect, useRef, useState } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { ArrowUpRight, Check, Copy, Pencil, RotateCcw, Square, Type, Undo2, X } from 'lucide-react'
import type { Desktop, Region } from './model'

type SnipPayload = { data_url: string; width: number; height: number }
type Tool = 'rect' | 'arrow' | 'brush' | 'text'
type Point = { x: number; y: number }
type Annotation =
  | { kind: 'rect'; x1: number; y1: number; x2: number; y2: number; color: string }
  | { kind: 'arrow'; x1: number; y1: number; x2: number; y2: number; color: string }
  | { kind: 'brush'; points: Point[]; color: string }
  | { kind: 'text'; x: number; y: number; text: string; color: string }

const COLORS = ['#ff5e84', '#ef4444', '#facc15', '#18181b'] as const

function drawArrow(ctx: CanvasRenderingContext2D, x1: number, y1: number, x2: number, y2: number, scale: number) {
  const head = 12 * scale
  const angle = Math.atan2(y2 - y1, x2 - x1)
  ctx.beginPath()
  ctx.moveTo(x1, y1)
  ctx.lineTo(x2, y2)
  ctx.stroke()
  ctx.beginPath()
  ctx.moveTo(x2, y2)
  ctx.lineTo(x2 - head * Math.cos(angle - Math.PI / 6), y2 - head * Math.sin(angle - Math.PI / 6))
  ctx.lineTo(x2 - head * Math.cos(angle + Math.PI / 6), y2 - head * Math.sin(angle + Math.PI / 6))
  ctx.closePath()
  ctx.fill()
}

function renderAnnotation(ctx: CanvasRenderingContext2D, item: Annotation, ox: number, oy: number, scale: number) {
  ctx.strokeStyle = item.color
  ctx.fillStyle = item.color
  ctx.lineWidth = 3 * scale
  ctx.lineCap = 'round'
  ctx.lineJoin = 'round'
  if (item.kind === 'rect') {
    const x = (Math.min(item.x1, item.x2) - ox) * scale
    const y = (Math.min(item.y1, item.y2) - oy) * scale
    const w = Math.abs(item.x2 - item.x1) * scale
    const h = Math.abs(item.y2 - item.y1) * scale
    ctx.strokeRect(x, y, w, h)
  } else if (item.kind === 'arrow') {
    drawArrow(ctx, (item.x1 - ox) * scale, (item.y1 - oy) * scale, (item.x2 - ox) * scale, (item.y2 - oy) * scale, scale)
  } else if (item.kind === 'brush' && item.points.length > 0) {
    ctx.beginPath()
    ctx.moveTo((item.points[0].x - ox) * scale, (item.points[0].y - oy) * scale)
    for (let i = 1; i < item.points.length; i++) {
      ctx.lineTo((item.points[i].x - ox) * scale, (item.points[i].y - oy) * scale)
    }
    ctx.stroke()
  } else if (item.kind === 'text' && item.text.trim()) {
    ctx.font = `700 ${Math.round(16 * scale)}px "Source Han Sans SC", "Microsoft YaHei UI", sans-serif`
    ctx.textBaseline = 'top'
    ctx.fillText(item.text, (item.x - ox) * scale, (item.y - oy) * scale)
  }
}

export function SnipOverlay() {
  const [frame, setFrame] = useState<SnipPayload>()
  const [dragStart, setDragStart] = useState<Point>()
  const [dragEnd, setDragEnd] = useState<Point>()
  const [dragging, setDragging] = useState(false)
  const [saving, setSaving] = useState(false)
  const [tool, setTool] = useState<Tool | null>(null)
  const [color, setColor] = useState<string>(COLORS[0])
  const [items, setItems] = useState<Annotation[]>([])
  const [draftItem, setDraftItem] = useState<Annotation>()
  const [textInput, setTextInput] = useState<{ x: number; y: number; value: string }>()
  const [snipError, setSnipError] = useState('')
  const canvasRef = useRef<HTMLCanvasElement>(null)
  const imgRef = useRef<HTMLImageElement>(null)

  useEffect(() => {
    let alive = true
    let u1: (() => void) | undefined
    let u2: (() => void) | undefined
    async function loadFrame() {
      const payload = await invoke<SnipPayload | null>('snip_frame')
      if (!alive || !payload) return
      setFrame(payload)
      setDragStart(undefined)
      setDragEnd(undefined)
      setDragging(false)
      setSaving(false)
      setTool(null)
      setItems([])
      setDraftItem(undefined)
      setTextInput(undefined)
    }
    void loadFrame()
    void (async () => {
      u1 = await listen('snip-ready', () => { void loadFrame() })
      u2 = await listen('snip-clear', () => {
        if (!alive) return
        setFrame(undefined)
        setDragStart(undefined)
        setDragEnd(undefined)
        setItems([])
        setDraftItem(undefined)
        setTextInput(undefined)
      })
    })()
    return () => { alive = false; u1?.(); u2?.() }
  }, [])

  const box = dragStart && dragEnd ? {
    left: Math.min(dragStart.x, dragEnd.x),
    top: Math.min(dragStart.y, dragEnd.y),
    width: Math.abs(dragEnd.x - dragStart.x),
    height: Math.abs(dragEnd.y - dragStart.y),
  } : undefined

  const scaleX = frame && window.innerWidth > 0 ? frame.width / window.innerWidth : 1
  const scaleY = frame && window.innerHeight > 0 ? frame.height / window.innerHeight : 1
  const phys = box ? {
    x: Math.max(0, Math.round(box.left * scaleX)),
    y: Math.max(0, Math.round(box.top * scaleY)),
    width: Math.max(2, Math.round(box.width * scaleX)),
    height: Math.max(2, Math.round(box.height * scaleY)),
  } : undefined

  useEffect(() => {
    const canvas = canvasRef.current
    if (!canvas || !box) return
    canvas.width = window.innerWidth
    canvas.height = window.innerHeight
    const ctx = canvas.getContext('2d')
    if (!ctx) return
    ctx.clearRect(0, 0, canvas.width, canvas.height)
    ctx.save()
    ctx.beginPath()
    ctx.rect(box.left, box.top, box.width, box.height)
    ctx.clip()
    for (const item of items) renderAnnotation(ctx, item, 0, 0, 1)
    if (draftItem) renderAnnotation(ctx, draftItem, 0, 0, 1)
    ctx.restore()
  }, [box, items, draftItem])

  function resetSelection() {
    setDragStart(undefined)
    setDragEnd(undefined)
    setTool(null)
    setItems([])
    setDraftItem(undefined)
    setTextInput(undefined)
  }

  async function renderComposite(mime: string): Promise<HTMLCanvasElement | undefined> {
    if (!phys || !box || !imgRef.current) return undefined
    const off = document.createElement('canvas')
    off.width = phys.width
    off.height = phys.height
    const ctx = off.getContext('2d')
    if (!ctx) return undefined
    ctx.drawImage(imgRef.current, phys.x, phys.y, phys.width, phys.height, 0, 0, phys.width, phys.height)
    for (const item of items) renderAnnotation(ctx, item, box.left, box.top, scaleX)
    void mime
    return off
  }

  async function saveAnnotated() {
    if (saving || !phys || !box) return
    setSaving(true)
    setSnipError('')
    try {
      const desktop = await invoke<Desktop>('desktop_state')
      const fmt = desktop.settings.screenshot_format
      const mime = fmt === 'jpg' ? 'image/jpeg' : fmt === 'webp' ? 'image/webp' : 'image/png'
      const off = await renderComposite(mime)
      if (!off) return
      const dataUrl = off.toDataURL(mime, 0.94)
      setFrame(undefined)
      await invoke('save_screenshot_data', { dataUrl, width: phys.width, height: phys.height })
    } catch (e) {
      setSnipError(e instanceof Error ? e.message : String(e))
    } finally {
      setSaving(false)
    }
  }

  async function copyAnnotated() {
    if (saving || !phys || !box) return
    setSaving(true)
    setSnipError('')
    try {
      const off = await renderComposite('image/png')
      if (!off) return
      const blob = await new Promise<Blob | null>(resolve => off.toBlob(resolve, 'image/png'))
      if (blob && navigator.clipboard && 'write' in navigator.clipboard) {
        await navigator.clipboard.write([new ClipboardItem({ 'image/png': blob })])
      }
      setFrame(undefined)
      await invoke('finish_screenshot', { rect: null })
    } catch (e) {
      setSnipError(e instanceof Error ? e.message : String(e))
    } finally {
      setSaving(false)
    }
  }

  async function cancel() {
    if (saving) return
    setSaving(true)
    setFrame(undefined)
    try { await invoke('finish_screenshot', { rect: null }) }
    finally { setSaving(false) }
  }

  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      if (textInput) return
      if (e.key === 'Escape') { e.preventDefault(); void cancel() }
      else if (e.key === 'Enter' && phys && box && box.width >= 4 && box.height >= 4) {
        e.preventDefault(); void saveAnnotated()
      } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'z' && items.length > 0) {
        e.preventDefault(); setItems(prev => prev.slice(0, -1))
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  })

  const ready = !!box && box.width >= 4 && box.height >= 4 && !dragging
  const barTop = box ? (box.top + box.height + 54 < window.innerHeight ? box.top + box.height + 8 : Math.max(8, box.top - 48)) : 0
  const barLeft = box ? Math.min(Math.max(8, box.left), Math.max(8, window.innerWidth - 520)) : 0

  return <div
    className="snip-root"
    onMouseDown={e => {
      if ((e.target as HTMLElement).closest('.snip-bar, .snip-text-input')) return
      if (e.button === 2) { void cancel(); return }
      if (e.button !== 0) return
      if (ready && tool) {
        if (tool === 'text') {
          if (textInput && textInput.value.trim()) {
            setItems(prev => [...prev, { kind: 'text', x: textInput.x, y: textInput.y, text: textInput.value, color }])
          }
          setTextInput({ x: e.clientX, y: e.clientY, value: '' })
          return
        }
        if (tool === 'rect') setDraftItem({ kind: 'rect', x1: e.clientX, y1: e.clientY, x2: e.clientX, y2: e.clientY, color })
        else if (tool === 'arrow') setDraftItem({ kind: 'arrow', x1: e.clientX, y1: e.clientY, x2: e.clientX, y2: e.clientY, color })
        else if (tool === 'brush') setDraftItem({ kind: 'brush', points: [{ x: e.clientX, y: e.clientY }], color })
        return
      }
      if (!ready) {
        setDragStart({ x: e.clientX, y: e.clientY })
        setDragEnd({ x: e.clientX, y: e.clientY })
        setDragging(true)
      }
    }}
    onMouseMove={e => {
      if (dragging) { setDragEnd({ x: e.clientX, y: e.clientY }); return }
      if (!draftItem) return
      if (draftItem.kind === 'rect' || draftItem.kind === 'arrow') {
        setDraftItem({ ...draftItem, x2: e.clientX, y2: e.clientY })
      } else if (draftItem.kind === 'brush') {
        setDraftItem({ ...draftItem, points: [...draftItem.points, { x: e.clientX, y: e.clientY }] })
      }
    }}
    onMouseUp={() => {
      if (dragging) { setDragging(false); return }
      if (draftItem) {
        setItems(prev => [...prev, draftItem])
        setDraftItem(undefined)
      }
    }}
    onDoubleClick={() => { if (ready && !tool && phys) void saveAnnotated() }}
    onContextMenu={e => { e.preventDefault(); void cancel() }}
  >
    {frame && <img ref={imgRef} className="snip-bg" src={frame.data_url} alt="" draggable={false} />}
    {!box && <div className="snip-dim" />}
    {!box && <div className="snip-hint">{snipError || '拖拽框选截图区域 · Esc 或右键取消'}</div>}
    {box && snipError && <div className="snip-hint">{snipError}</div>}
    {box && <div className="snip-selection" style={{ left: box.left, top: box.top, width: box.width, height: box.height }}>
      {phys && <div className="snip-badge">{phys.width} × {phys.height}</div>}
    </div>}
    {box && <canvas ref={canvasRef} className="snip-canvas" />}
    {textInput && <input
      className="snip-text-input"
      autoFocus
      style={{ left: textInput.x, top: textInput.y, color }}
      value={textInput.value}
      placeholder="输入标注…"
      onChange={e => setTextInput({ ...textInput, value: e.target.value })}
      onKeyDown={e => {
        if (e.key === 'Enter') {
          if (textInput.value.trim()) {
            setItems(prev => [...prev, { kind: 'text', x: textInput.x, y: textInput.y, text: textInput.value, color }])
          }
          setTextInput(undefined)
        } else if (e.key === 'Escape') {
          setTextInput(undefined)
        }
      }}
    />}
    {ready && phys && <div className="snip-bar" style={{ left: barLeft, top: barTop }}>
      <button type="button" className={tool === 'rect' ? 'active' : ''} title="矩形框选标记" onClick={() => setTool(t => t === 'rect' ? null : 'rect')}><Square size={14} /></button>
      <button type="button" className={tool === 'arrow' ? 'active' : ''} title="箭头标记" onClick={() => setTool(t => t === 'arrow' ? null : 'arrow')}><ArrowUpRight size={15} /></button>
      <button type="button" className={tool === 'brush' ? 'active' : ''} title="画笔" onClick={() => setTool(t => t === 'brush' ? null : 'brush')}><Pencil size={14} /></button>
      <button type="button" className={tool === 'text' ? 'active' : ''} title="文字" onClick={() => setTool(t => t === 'text' ? null : 'text')}><Type size={14} /></button>
      <span className="snip-sep" />
      {COLORS.map(c => <button key={c} type="button" className={`snip-color ${color === c ? 'selected' : ''}`} style={{ background: c }} title="标记颜色" onClick={() => setColor(c)} />)}
      <button type="button" disabled={items.length === 0} title="撤销 (Ctrl+Z)" onClick={() => setItems(prev => prev.slice(0, -1))}><Undo2 size={14} /></button>
      <span className="snip-sep" />
      <button type="button" disabled={saving} title="复制截图到剪贴板" onClick={() => void copyAnnotated()}><Copy size={13} />复制</button>
      <button type="button" className="snip-save" disabled={saving} onClick={() => void saveAnnotated()}><Check size={14} />保存</button>
      <button type="button" disabled={saving} title="重新框选" onClick={resetSelection}><RotateCcw size={13} /></button>
      <button type="button" disabled={saving} title="取消 (Esc)" onClick={() => void cancel()}><X size={14} /></button>
    </div>}
  </div>
}
