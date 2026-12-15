import { useEffect, useState } from 'react'

export function formatCallTimer(secs: number): string {
  const safe = Math.max(0, Math.floor(secs))
  const m = Math.floor(safe / 60)
  const s = safe % 60
  return `${String(m).padStart(2, '0')}:${String(s).padStart(2, '0')}`
}

function computeElapsed(startedAtMs: number | null, frozenSecs: number | null): number {
  if (frozenSecs !== null) return Math.max(0, frozenSecs)
  if (startedAtMs === null) return 0
  return Math.max(0, Math.floor((Date.now() - startedAtMs) / 1000))
}

/**
 * Isolated 1 Hz call duration clock. Owning the interval inside this leaf
 * component avoids re-rendering `CallOverlay` (captions, visual cards,
 * markdown bodies) and mutating global `useAppStore` every second while talking.
 */
export function CallTimer({
  startedAtMs,
  frozenSecs,
  className,
}: {
  startedAtMs: number | null
  frozenSecs: number | null
  className?: string
}) {
  const [secs, setSecs] = useState(() => computeElapsed(startedAtMs, frozenSecs))

  useEffect(() => {
    setSecs(computeElapsed(startedAtMs, frozenSecs))
    if (startedAtMs === null || frozenSecs !== null) return
    const id = setInterval(() => {
      setSecs(computeElapsed(startedAtMs, null))
    }, 1000)
    return () => clearInterval(id)
  }, [startedAtMs, frozenSecs])

  const formatted = formatCallTimer(secs)
  return className ? <span className={className}>{formatted}</span> : <>{formatted}</>
}
