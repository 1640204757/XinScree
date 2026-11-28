import { useEffect, useRef, useState } from 'react'
import { Check, ChevronDown } from 'lucide-react'

export type SelectOption = {
  value: string
  label: string
  disabled?: boolean
}

export function SelectBox({
  id,
  value,
  options,
  disabled,
  onChange,
  className = '',
  placeholder = '请选择',
}: {
  id?: string
  value: string
  options: SelectOption[]
  disabled?: boolean
  onChange: (value: string) => void
  className?: string
  placeholder?: string
}) {
  const [open, setOpen] = useState(false)
  const rootRef = useRef<HTMLDivElement>(null)
  const current = options.find(o => o.value === value)

  useEffect(() => {
    if (!open) return
    function onDown(e: MouseEvent) {
      if (rootRef.current && !rootRef.current.contains(e.target as Node)) setOpen(false)
    }
    function onKey(e: KeyboardEvent) {
      if (e.key === 'Escape') setOpen(false)
    }
    window.addEventListener('mousedown', onDown)
    window.addEventListener('keydown', onKey)
    return () => {
      window.removeEventListener('mousedown', onDown)
      window.removeEventListener('keydown', onKey)
    }
  }, [open])

  return <div ref={rootRef} className={`select-box ${open ? 'is-open' : ''} ${className}`}>
    <button
      id={id}
      type="button"
      className="control select-trigger"
      disabled={disabled}
      aria-haspopup="listbox"
      aria-expanded={open}
      onClick={() => setOpen(v => !v)}
    >
      <span className="select-label">{current?.label ?? placeholder}</span>
      <ChevronDown size={14} className="select-arrow" />
    </button>
    {open && <ul className="select-menu" role="listbox">
      {options.map(opt => {
        const selected = opt.value === value
        return <li key={opt.value} role="option" aria-selected={selected}>
          <button
            type="button"
            className={`select-option ${selected ? 'selected' : ''}`}
            disabled={opt.disabled}
            onClick={() => {
              onChange(opt.value)
              setOpen(false)
            }}
          >
            <span>{opt.label}</span>
            {selected && <Check size={13} />}
          </button>
        </li>
      })}
    </ul>}
  </div>
}
