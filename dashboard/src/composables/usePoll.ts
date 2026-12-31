import { getCurrentInstance, onMounted, onUnmounted, toValue } from 'vue'
import type { MaybeRefOrGetter } from 'vue'

/**
 * One shared polling loop for the "fetch every N seconds while mounted"
 * pattern. Every page used to hand-roll `setInterval` + cleanup with
 * slightly different semantics — some piled up hung requests, some never
 * paused on hidden tabs. This composable pins the shared invariants:
 *
 * - interval fires only while mounted (cleanup on unmount)
 * - `overlapGuard` (default): a tick is skipped while the previous one is
 *   still in flight, so slow responses cannot pile up and exhaust the
 *   browser per-host connection pool
 * - `pauseWhenHidden`: skip ticks (and catch up once) while the tab is
 *   hidden — background tabs do not need live data
 * - `enabled`: polled condition (e.g. "only while the drawer is open");
 *   when it returns false ticks become no-ops without tearing down the timer
 *
 * Pages with abort-signal or WebSocket interplay (JobDetail) keep their own
 * loop — this composable deliberately does not own request lifecycles.
 */
export interface UsePollOptions {
  /** Fire once immediately when polling starts (default true). */
  immediate?: boolean
  /** Skip ticks while a previous invocation is still running (default true). */
  overlapGuard?: boolean
  /** Pause while the tab is hidden; one catch-up tick on return (default false). */
  pauseWhenHidden?: boolean
  /** Ticks run only while this is truthy (re-evaluated per tick; a ref,
   *  computed, or getter all work). */
  enabled?: MaybeRefOrGetter<boolean>
}

export function usePoll(
  fn: () => Promise<unknown> | void,
  intervalMs: number,
  options: UsePollOptions = {},
) {
  const { immediate = true, overlapGuard = true, pauseWhenHidden = false, enabled } = options
  let timer: ReturnType<typeof setInterval> | null = null
  let inFlight = false
  let visibilityHandler: (() => void) | null = null

  const isActive = () => (enabled === undefined ? true : toValue(enabled))

  async function tick(): Promise<void> {
    if (!isActive() || (overlapGuard && inFlight)) return
    inFlight = true
    try {
      await fn()
    } finally {
      inFlight = false
    }
  }

  function start(): void {
    if (timer !== null) return
    if (immediate) void tick()
    timer = setInterval(() => {
      if (pauseWhenHidden && document.hidden) return
      void tick()
    }, intervalMs)
    if (pauseWhenHidden) {
      visibilityHandler = () => {
        if (!document.hidden) void tick()
      }
      document.addEventListener('visibilitychange', visibilityHandler)
    }
  }

  function stop(): void {
    if (timer !== null) {
      clearInterval(timer)
      timer = null
    }
    if (visibilityHandler) {
      document.removeEventListener('visibilitychange', visibilityHandler)
      visibilityHandler = null
    }
  }

  // Component-context guard: direct calls (tests, imperative use) get the
  // controls without a Vue "no active instance" warning.
  if (getCurrentInstance()) {
    onMounted(start)
    onUnmounted(stop)
  }
  return { start, stop, tick }
}
