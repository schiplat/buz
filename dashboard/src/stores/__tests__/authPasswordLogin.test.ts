import { beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia } from 'pinia'
import { authApi, type MeResponse } from '@/api/auth'
import { useAuthStore } from '@/stores/auth'

vi.mock('@/api/auth', () => ({
  authApi: { me: vi.fn() },
}))

const me = (overrides: Partial<MeResponse> = {}): MeResponse => ({
  id: 'u-1',
  username: 'alice',
  is_platform_admin: false,
  is_super_admin: false,
  teams: [],
  ...overrides,
})

function signedInStore() {
  localStorage.setItem('buz_token', 'tok')
  setActivePinia(createPinia())
  return useAuthStore()
}

beforeEach(() => {
  localStorage.clear()
  vi.clearAllMocks()
})

describe('auth store — password_login from /me', () => {
  it('records that an SSO-only account has no password to change', async () => {
    vi.mocked(authApi.me).mockResolvedValue(me({ auth_source: 'oidc', password_login: false }))
    const auth = signedInStore()
    expect(auth.passwordLogin).toBe(true) // assumed until /me answers
    await auth.fetchMe()
    expect(auth.passwordLogin).toBe(false)
  })

  it('keeps password features for an account that signs in with a password', async () => {
    vi.mocked(authApi.me).mockResolvedValue(me({ auth_source: 'local', password_login: true }))
    const auth = signedInStore()
    await auth.fetchMe()
    expect(auth.passwordLogin).toBe(true)
  })

  it('reads a missing field (older Manager) as "yes"', async () => {
    vi.mocked(authApi.me).mockResolvedValue(me())
    const auth = signedInStore()
    await auth.fetchMe()
    expect(auth.passwordLogin).toBe(true)
  })

  it('does not leak one account\'s answer into the next sign-in', async () => {
    vi.mocked(authApi.me).mockResolvedValue(me({ password_login: false }))
    const auth = signedInStore()
    await auth.fetchMe()
    expect(auth.passwordLogin).toBe(false)
    auth.logout()
    expect(auth.passwordLogin).toBe(true)
  })
})
