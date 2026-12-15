import { afterEach, beforeEach, describe, expect, it } from 'vitest'
import { createPinia, setActivePinia, type Pinia } from 'pinia'
import { createRouter, createWebHistory, type Router } from 'vue-router'
import { createApp, h, type App as VueApp } from 'vue'
import PageHeader from '@/components/ui/PageHeader.vue'
import { useUiStore } from '@/stores/ui'

const routes = [
  { path: '/', component: { template: '<div />' } },
  { path: '/dashboard', name: 'dashboard', component: { template: '<div />' }, meta: { title: 'Overview' } },
  { path: '/pipelines', name: 'pipelines', component: { template: '<div />' }, meta: { title: 'Pipelines' } },
  { path: '/pipelines/:id', name: 'pipeline-detail', component: { template: '<div />' }, meta: { title: 'Pipeline Detail' } },
  {
    path: '/runners',
    name: 'runners',
    component: { template: '<div />' },
    meta: { title: 'Runners' },
    children: [
      { path: 'list', name: 'runners-list', component: { template: '<div />' }, meta: { title: 'Runners' } },
    ],
  },
  { path: '/settings/branding', name: 'branding-settings', component: { template: '<div />' }, meta: { title: 'Branding' } },
]

let pinia: Pinia
let app: VueApp | undefined
let host: HTMLDivElement | undefined
let router: Router

async function mountAt(path: string, props?: Record<string, unknown>, slots?: Record<string, () => unknown>) {
  router = createRouter({ history: createWebHistory(), routes })
  await router.push(path)
  await router.isReady()
  host = document.createElement('div')
  document.body.appendChild(host)
  app = createApp({ render: () => h(PageHeader, props, slots) })
  app.use(pinia)
  app.use(router)
  app.mount(host)
}

/** The rendered trail segments, in order. */
function segments() {
  return [...host!.querySelectorAll('nav[aria-label="Breadcrumb"] p > *')]
    .map((el) => el.textContent?.trim())
    .filter((t): t is string => !!t && t !== '')
}

const links = () =>
  [...host!.querySelectorAll('nav[aria-label="Breadcrumb"] a')].map((a) => ({
    text: a.textContent?.trim(),
    href: a.getAttribute('href'),
  }))

beforeEach(() => {
  localStorage.clear()
  pinia = createPinia()
  setActivePinia(pinia)
})

afterEach(() => {
  app?.unmount()
  host?.remove()
  app = undefined
  host = undefined
})

describe('PageHeader — trail row', () => {
  it('renders section › page for a top-level page', async () => {
    await mountAt('/pipelines')
    expect(segments()).toEqual(['Automation', 'Pipelines'])
  })

  it('resolves a section-shell child through its shell route', async () => {
    await mountAt('/runners/list')
    expect(segments()).toEqual(['Infrastructure', 'Runners'])
  })

  it('hides the section on a standalone page', async () => {
    await mountAt('/dashboard')
    expect(segments()).toEqual(['Overview'])
  })

  it('uses the title prop as the last segment when given', async () => {
    await mountAt('/settings/branding', { title: 'Branding' })
    expect(segments()).toEqual(['Access', 'Branding'])
  })

  it('an entity trail replaces meta.title and closes with the title prop', async () => {
    const ui = useUiStore()
    await mountAt('/pipelines/abc', { title: 'Job #42' })
    ui.pageCrumb = [{ label: 'demo-pipeline', to: '/pipelines/abc' }]
    await Promise.resolve()
    expect(segments()).toEqual(['Automation', 'demo-pipeline', 'Job #42'])
    expect(links()).toEqual([{ text: 'demo-pipeline', href: '/pipelines/abc' }])
  })

  it('an entity trail without a title prop omits meta.title entirely', async () => {
    const ui = useUiStore()
    await mountAt('/pipelines/abc')
    ui.pageCrumb = ['demo-pipeline']
    await Promise.resolve()
    expect(segments()).toEqual(['Automation', 'demo-pipeline'])
  })

  it('renders the description line under the trail', async () => {
    await mountAt('/pipelines', { description: 'Create and manage your pipeline workflows.' })
    expect(host!.textContent).toContain('Create and manage your pipeline workflows.')
  })

  it('rides meta content (status chip) on the trail line after the page name', async () => {
    await mountAt(
      '/settings/branding',
      { title: 'Branding' },
      { meta: () => h('span', { 'data-test': 'meta-chip' }, 'Protected') },
    )
    const chip = host!.querySelector('[data-test="meta-chip"]')!
    expect(chip).toBeTruthy()
    // Same line as the trail: the chip lives inside the breadcrumb <p>, after
    // the page name (it even shows up as a trailing segment).
    expect(chip.closest('nav[aria-label="Breadcrumb"]')).toBeTruthy()
    expect(segments()).toEqual(['Access', 'Branding', 'Protected'])
  })
})
