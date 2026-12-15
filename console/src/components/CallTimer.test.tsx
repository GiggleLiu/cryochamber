import { act, render } from '@testing-library/react'
import { CallTimer, formatCallTimer } from './CallTimer'

test('formatCallTimer formats zero, seconds, minutes, and clamps negatives', () => {
  expect(formatCallTimer(-5)).toBe('00:00')
  expect(formatCallTimer(0)).toBe('00:00')
  expect(formatCallTimer(9)).toBe('00:09')
  expect(formatCallTimer(65)).toBe('01:05')
  expect(formatCallTimer(3661)).toBe('61:01')
})

test('CallTimer ticks every second from startedAtMs and freezes on frozenSecs', () => {
  vi.useFakeTimers()
  try {
    const start = new Date('2026-12-15T00:00:00Z').getTime()
    vi.setSystemTime(start)

    const { container, rerender } = render(
      <CallTimer className="call-timer" startedAtMs={null} frozenSecs={null} />,
    )
    expect(container.textContent).toBe('00:00')

    rerender(<CallTimer className="call-timer" startedAtMs={start} frozenSecs={null} />)
    expect(container.textContent).toBe('00:00')

    act(() => {
      vi.advanceTimersByTime(3000)
    })
    expect(container.textContent).toBe('00:03')

    // Freezing locks the displayed duration and stops further ticking.
    rerender(<CallTimer className="call-timer" startedAtMs={start} frozenSecs={3} />)
    act(() => {
      vi.advanceTimersByTime(5000)
    })
    expect(container.textContent).toBe('00:03')
  } finally {
    vi.useRealTimers()
  }
})
