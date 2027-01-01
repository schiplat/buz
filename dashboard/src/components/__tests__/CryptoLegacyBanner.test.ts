import { describe, expect, it, beforeEach, vi } from 'vitest'
import { createApp, nextTick, ref } from 'vue'
import CryptoLegacyBanner from '@/components/CryptoLegacyBanner.vue'

const getStatus = vi.fn()
const isPlatformAdmin = ref(true)

vi.mock('@/api/crypto', () => ({
  cryptoApi: { getStatus: (...args: unknown[]) => getStatus(...args) },
}))
// Pinia unwraps the store's refs; the mock exposes the flag the same way.
vi.mock('@/stores/auth', () => ({
  useAuthStore: () => ({ get isPlatformAdmin() { return isPlatformAdmin.value } }),
}))
// The banner links to the settings page; the standalone mount has no router.
vi.mock('vue-router', () => ({ RouterLink: { template: '<a><slot /></a>' } }))

function mountBanner() {
  const el = document.createElement('div')
  document.body.appendChild(el)
  const app = createApp(CryptoLegacyBanner)
  app.mount(el)
  return {
    el,
    unmount: () => {
      app.unmount()
      el.remove()
    },
  }
}

async function settle() {
  await nextTick()
  await nextTick()
  await new Promise((resolve) => setTimeout(resolve, 0))
}

const clean = { algorithm: 'aes-256-gcm', active_key_id: 'dk_1', kek_source: 'jwt_secret_fallback', keys: [], unreadable: { total: 0, surfaces: [], trigger_param_jobs: 0 } }
const legacy = {
  ...clean,
  unreadable: { total: 4, surfaces: [{ surface: 'secrets.value', rows: 3 }], trigger_param_jobs: 1 },
}

beforeEach(() => {
  getStatus.mockReset()
  isPlatformAdmin.value = true
})

describe('CryptoLegacyBanner', () => {
  it('stays silent when every stored value is in the current format', async () => {
    getStatus.mockResolvedValue(clean)
    const { el, unmount } = mountBanner()
    await settle()
    expect(el.querySelector('[data-testid="crypto-legacy-banner"]')).toBeNull()
    unmount()
  })

  it('tells the admin how many values are not loaded and where to look', async () => {
    getStatus.mockResolvedValue(legacy)
    const { el, unmount } = mountBanner()
    await settle()
    const banner = el.querySelector('[data-testid="crypto-legacy-banner"]')
    expect(banner).not.toBeNull()
    expect(banner!.textContent).toContain('4 encrypted value(s)')
    expect(banner!.textContent).toContain('Access → Encryption')
    unmount()
  })

  it('never probes the admin endpoint for a non-admin', async () => {
    isPlatformAdmin.value = false
    getStatus.mockResolvedValue(legacy)
    const { el, unmount } = mountBanner()
    await settle()
    expect(getStatus).not.toHaveBeenCalled()
    expect(el.querySelector('[data-testid="crypto-legacy-banner"]')).toBeNull()
    unmount()
  })

  it('stays silent when the probe fails rather than nagging on an unknown posture', async () => {
    getStatus.mockRejectedValue(new Error('network'))
    const { el, unmount } = mountBanner()
    await settle()
    expect(el.querySelector('[data-testid="crypto-legacy-banner"]')).toBeNull()
    unmount()
  })

  it('can be dismissed for the session', async () => {
    getStatus.mockResolvedValue(legacy)
    const { el, unmount } = mountBanner()
    await settle()
    const dismiss = el.querySelector('button[aria-label="Dismiss encryption notice"]') as HTMLButtonElement
    dismiss.click()
    await settle()
    expect(el.querySelector('[data-testid="crypto-legacy-banner"]')).toBeNull()
    unmount()
  })
})
