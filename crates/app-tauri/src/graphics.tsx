import type { ReactNode } from 'react'

export function Heart({ size = 13 }: { size?: number }) {
  return <svg width={size} height={size} viewBox="0 0 16 16" fill="currentColor" aria-hidden>
    <path d="M2 3h4v1h1v1h2V4h1V3h4v1h1v5h-1v1h-1v1h-1v1h-1v1h-1v1H7v-1H6v-1H5v-1H4v-1H3V9H2V8H1V4h1z"/>
  </svg>
}

export function Cat({ lounge = false }: { lounge?: boolean }) {
  return lounge ? <svg className="lounge-cat" viewBox="0 0 80 48" fill="none" aria-hidden>
    <path d="M21 37c5-13 14-18 24-17 10 0 14 6 20 4 5-2 4-9 9-8 5 1 4 12-1 16-7 6-14 7-22 7H26Z" fill="white" stroke="currentColor" strokeWidth="2.2" strokeLinejoin="round"/>
    <path d="M6 30 5 13l12 6c5-2 10-2 14 0l10-6-1 16c7 14-10 15-18 15S-1 43 6 30Z" fill="white" stroke="currentColor" strokeWidth="2.2" strokeLinejoin="round"/>
    <path d="M13 32h3m13 0h3m-11 4 2 2 2-2m-16 4H4m35 0h6" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round"/>
    <path d="M9 36h4m20 0h4" stroke="#FF5E84" strokeWidth="2.4" strokeLinecap="round"/>
  </svg> : <svg className="cat-logo" viewBox="0 0 32 28" fill="none" aria-hidden>
    <path d="M4 12 3 3l8 4a15 15 0 0 1 10 0l8-4-1 9c5 10-4 13-12 13S-1 22 4 12Z" fill="#FFF" stroke="currentColor" strokeWidth="2" strokeLinejoin="round"/>
    <path d="M9 15h2m10 0h2m-9 4 2 1 2-1" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round"/>
    <path d="M6.5 18H9m14 0h2.5" stroke="#FF5E84" strokeWidth="2" strokeLinecap="round"/>
  </svg>
}

export function PixelBubble({ children, tail = false }: { children: ReactNode; tail?: boolean }) {
  return <span className={`pixel-bubble ${tail ? 'has-tail' : ''}`}>
    <svg viewBox="0 0 140 42" preserveAspectRatio="none" aria-hidden="true">
      <path d={tail ? 'M8 2h124v5h6v24h-6v5H99v4H83v-4H8v-5H2V7h6z' : 'M8 3h124v5h6v26h-6v5H8v-5H2V8h6z'} />
    </svg>
    <span>{children}</span>
  </span>
}