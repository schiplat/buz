import { describe, expect, it, vi } from 'vitest'

import { usePoll } from '../usePoll'

/**
 * The composable pins shared polling invariants; these tests run against the
 * real timers' behaviour boundaries without waiting real intervals: start(),
 * stop(), the overlap guard, the enabled() gate, and hidden-tab pausing are
 * exercised through direct calls.
 */
describe('usePoll', () => {
  it('overlap guard skips ticks while one is in flight', async () => {
    let release: () => void = () => {}
    const gate = new Promise<void>((r) => {
      release = r
    })
    let calls = 0
    const { tick } = usePoll(async () => {
      calls += 1
      await gate
    })

    const first = tick()
    const second = tick()
    const third = tick()
    release()
    await Promise.all([first, second, third])
    expect(calls).toBe(1)
  })

  it('enabled=false ticks are no-ops', async () => {
    let enabled = false
    let calls = 0
    const { tick } = usePoll(
      () => {
        calls += 1
      },
      1000,
      { enabled: () => enabled },
    )
    await tick()
    expect(calls).toBe(0)
    enabled = true
    await tick()
    expect(calls).toBe(1)
  })

  it('stop() removes the visibility handler and start() is idempotent', () => {
    const addSpy = vi.spyOn(document, 'addEventListener')
    const removeSpy = vi.spyOn(document, 'removeEventListener')
    const { start, stop } = usePoll(() => {}, 1000, { immediate: false, pauseWhenHidden: true })

    start()
    start() // idempotent — one timer, one listener
    expect(addSpy).toHaveBeenCalledTimes(1)
    stop()
    stop() // idempotent
    expect(removeSpy).toHaveBeenCalledTimes(1)
    addSpy.mockRestore()
    removeSpy.mockRestore()
  })
})
