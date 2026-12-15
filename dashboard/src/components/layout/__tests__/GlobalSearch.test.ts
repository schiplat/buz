import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia, type Pinia } from 'pinia'
import { createRouter, createWebHistory, type Router } from 'vue-router'
import { createApp, nextTick, h, type App as VueApp } from 'vue'
import GlobalSearch from '@/components/layout/GlobalSearch.vue'
import { searchApi } from '@/api/search'
import { useAuthStore } from '@/stores/auth'

vi.mock('@/api/search', () => ({
  searchApi: { global: vi.fn() },
}))

const routes = [
  { path: '/', component: { template: '<div />' } },
  { path: '/pipelines/:id', name: 'pipeline-detail', component: { template: '<div />' } },
  { path: '/jobs/:id', name: 'job-detail', component: { template: '<div />' } },
  { path: '/runners/list', name: 'runners-list', component: { template: '<div />' } },
]

let pinia: Pinia
let app: VueApp | undefined
let host: HTMLDivElement | undefined
let router: Router

function flush() {
  return nextTick()
}

function typeInInput(value: string) {
  const input = host!.querySelector<HTMLInputElement>('input[type="text"]')!
  input.value = value
  input.dispatchEvent(new Event('input'))
  input.dispatchEvent(new Event('focus'))
  return input
}

async function searchAndSettle(value: string) {
  const input = typeInInput(value)
  await vi.advanceTimersByTimeAsync(250) // debounce
  await flush()
  return input
}

beforeEach(() => {
  vi.useFakeTimers()
  localStorage.clear()
  pinia = createPinia()
  setActivePinia(pinia)
})

afterEach(() => {
  app?.unmount()
  host?.remove()
  app = undefined
  host = undefined
  vi.useRealTimers()
  vi.clearAllMocks()
})

async function mountSearch() {
  router = createRouter({ history: createWebHistory(), routes })
  await router.push('/')
  await router.isReady()
  vi.spyOn(router, 'push').mockResolvedValue(undefined as never)
  host = document.createElement('div')
  document.body.appendChild(host)
  app = createApp({ render: () => h(GlobalSearch) })
  app.use(pinia)
  app.use(router)
  app.mount(host)
  return router
}

describe('GlobalSearch — scope visibility', () => {
  it("the placeholder names only a member's searchable types", async () => {
    await mountSearch()
    const input = host!.querySelector<HTMLInputElement>('input[type="text"]')!
    expect(input.placeholder).toBe('Search pipelines, jobs, environments…')
  })

  it("a platform admin's placeholder includes the admin-only types", async () => {
    const auth = useAuthStore()
    auth.isPlatformAdmin = true
    await mountSearch()
    const input = host!.querySelector<HTMLInputElement>('input[type="text"]')!
    expect(input.placeholder).toContain('runners')
    expect(input.placeholder).toContain('audit logs')
  })
})

describe('GlobalSearch — querying', () => {
  it('never fans out for a one-character query', async () => {
    await mountSearch()
    typeInInput('d')
    await vi.advanceTimersByTimeAsync(400)
    await flush()
    expect(vi.mocked(searchApi.global)).not.toHaveBeenCalled()
  })

  it('debounces, renders scope chips from `searched`, and jumps to a pipeline hit', async () => {
    vi.mocked(searchApi.global).mockResolvedValue({
      searched: ['pipeline', 'job'],
      results: [
        { type: 'pipeline', id: 'p1', label: 'demo-pipeline', sub: 'team-1' },
        { type: 'job', id: 'j9', label: 'Job #42', sub: 'demo-pipeline · success' },
      ],
    })
    const rtr = await mountSearch()
    const input = await searchAndSettle('de')

    expect(vi.mocked(searchApi.global)).toHaveBeenCalledWith('de', undefined)
    const chipLabels = [...host!.querySelectorAll('[role="listbox"] > div:first-child button')].map(
      (b) => b.textContent?.trim(),
    )
    expect(chipLabels).toEqual(['All', 'Pipelines', 'Jobs'])

    // Enter jumps to the first (selected) hit.
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
    await flush()
    expect(rtr.push).toHaveBeenCalledWith('/pipelines/p1')
  })

  it('a runner hit deep-links into the runners drawer', async () => {
    vi.mocked(searchApi.global).mockResolvedValue({
      searched: ['runner'],
      results: [{ type: 'runner', id: 'r1', label: 'local-runner-01', sub: 'online' }],
    })
    const rtr = await mountSearch()
    const input = await searchAndSettle('local')

    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))
    await flush()
    expect(rtr.push).toHaveBeenCalledWith('/runners/list?runner=local-runner-01')
  })

  it('an empty result states the searched scope; a member sees the admin-only note', async () => {
    vi.mocked(searchApi.global).mockResolvedValue({ searched: ['pipeline'], results: [] })
    await mountSearch()
    await searchAndSettle('zz')
    const panel = host!.querySelector('[role="listbox"]')!
    expect(panel.textContent).toContain('No matches for “zz”')
    expect(panel.textContent).toContain('You can search: Pipelines')
    expect(panel.textContent).toContain('are admin-only')
  })

  it('narrowing to a type chip re-queries with the types parameter', async () => {
    vi.mocked(searchApi.global).mockResolvedValue({ searched: ['pipeline', 'job'], results: [] })
    await mountSearch()
    await searchAndSettle('de')
    vi.mocked(searchApi.global).mockClear()

    const chips = [...host!.querySelectorAll('[role="listbox"] > div:first-child button')]
    const jobsChip = chips.find((b) => b.textContent?.trim() === 'Jobs')!
    jobsChip.click()
    await flush()

    expect(vi.mocked(searchApi.global)).toHaveBeenCalledWith('de', ['job'])
  })
})

describe('GlobalSearch — keyboard', () => {
  it('⌘K opens the panel and focuses the input', async () => {
    await mountSearch()
    document.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'k', metaKey: true, cancelable: true }),
    )
    await flush()
    const input = host!.querySelector<HTMLInputElement>('input[type="text"]')!
    expect(host!.querySelector('[role="listbox"]')).not.toBeNull()
    expect(document.activeElement).toBe(input)
  })

  it('Escape closes the panel', async () => {
    await mountSearch()
    typeInInput('de')
    await flush()
    expect(host!.querySelector('[role="listbox"]')).not.toBeNull()
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))
    await flush()
    expect(host!.querySelector('[role="listbox"]')).toBeNull()
  })
})
