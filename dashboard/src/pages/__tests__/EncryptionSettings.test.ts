import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createApp, nextTick, type App } from 'vue'
import EncryptionSettings from '@/pages/EncryptionSettings.vue'
import { installShell } from '@/__tests__/shell'
import { cryptoApi, type CryptoStatus, type MigrationReport } from '@/api/crypto'

vi.mock('@/api/crypto', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/api/crypto')>()
  return { ...actual, cryptoApi: { getStatus: vi.fn(), migrate: vi.fn(), rotate: vi.fn() } }
})

const dialog = { alert: vi.fn(), confirm: vi.fn() }
vi.mock('@/composables/useAppDialog', () => ({ useAppDialog: () => dialog }))

const aesStatus = (): CryptoStatus => ({
  algorithm: 'aes-256-gcm',
  active_key_id: 'dk_aaaaaaaaaaaaaaaa',
  kek_source: 'jwt_secret_fallback',
  keys: [
    {
      id: 'dk_aaaaaaaaaaaaaaaa',
      algorithm: 'aes-256-gcm',
      status: 'active',
      created_at: '2027-01-01 09:00:00',
      retired_at: null,
    },
  ],
  unreadable: { total: 0, surfaces: [], trigger_param_jobs: 0 },
})

const legacyStatus = (): CryptoStatus => ({
  ...aesStatus(),
  kek_source: 'master_key',
  unreadable: {
    total: 3,
    surfaces: [
      { surface: 'secrets.value', rows: 2 },
      { surface: 'hosts.credential_data', rows: 1 },
    ],
    trigger_param_jobs: 0,
  },
})

const sm4Report = (): MigrationReport => ({
  from_key_id: 'dk_aaaaaaaaaaaaaaaa',
  from_algorithm: 'aes-256-gcm',
  to_key_id: 'dk_bbbbbbbbbbbbbbbb',
  to_algorithm: 'sm4-gcm',
  resealed: 42,
  surfaces: [{ surface: 'secrets.value', resealed: 42 }],
  skipped_legacy: 3,
  snapshot: '/data/buz.db.pre-crypto-migrate-20270101T090000Z-ab12',
})

let app: App | undefined
let host: HTMLDivElement | undefined

async function mountPage() {
  host = document.createElement('div')
  document.body.appendChild(host)
  app = createApp(EncryptionSettings)
  installShell(app)
  app.mount(host)
  await nextTick()
  await new Promise((resolve) => setTimeout(resolve, 0))
}

function buttonByText(text: string): HTMLButtonElement | undefined {
  return [...host!.querySelectorAll('button')].find((button) =>
    button.textContent?.includes(text),
  )
}

async function clickAndSettle(button: HTMLButtonElement | undefined) {
  button!.click()
  await nextTick()
  await new Promise((resolve) => setTimeout(resolve, 0))
  await nextTick()
}

beforeEach(() => {
  dialog.alert.mockReset().mockResolvedValue(undefined)
  dialog.confirm.mockReset().mockResolvedValue(true)
  vi.mocked(cryptoApi.getStatus).mockResolvedValue(aesStatus())
  vi.mocked(cryptoApi.migrate).mockResolvedValue(sm4Report())
  vi.mocked(cryptoApi.rotate).mockResolvedValue(sm4Report())
})

afterEach(() => {
  app?.unmount()
  app = undefined
  host?.remove()
  host = undefined
})

describe('EncryptionSettings', () => {
  it('shows the active cipher, key id and the master-key fallback hint', async () => {
    await mountPage()
    expect(host!.querySelector('[data-testid="crypto-algorithm"]')!.textContent).toContain(
      'AES-256-GCM',
    )
    expect(host!.querySelector('[data-testid="crypto-algorithm"]')!.textContent).toContain(
      'dk_aaaaaaaaaaaaaaaa',
    )
    const kek = host!.querySelector('[data-testid="crypto-kek-source"]')!
    expect(kek.textContent).toContain('No master key configured')
    expect(kek.textContent).toContain('BUZ_MASTER_KEY')
    expect(kek.classList.contains('text-warning')).toBe(true)
    // No pre-envelope data: the section says so instead of listing surfaces.
    expect(host!.querySelector('[data-testid="crypto-unreadable-none"]')).not.toBeNull()
  })

  it('offers SM4-GCM while on AES and AES while on SM4', async () => {
    await mountPage()
    expect(buttonByText('Switch to SM4-GCM · 国密')).toBeTruthy()
    expect(buttonByText('Switch to AES-256-GCM')).toBeUndefined()
    app!.unmount()
    host!.remove()

    vi.mocked(cryptoApi.getStatus).mockResolvedValue({
      ...aesStatus(),
      algorithm: 'sm4-gcm',
    })
    await mountPage()
    expect(buttonByText('Switch to AES-256-GCM')).toBeTruthy()
  })

  it('lists pre-envelope surfaces with the migration script hint', async () => {
    vi.mocked(cryptoApi.getStatus).mockResolvedValue(legacyStatus())
    await mountPage()
    expect(host!.querySelector('[data-testid="crypto-unreadable-total"]')!.textContent).toContain(
      '3 value(s)',
    )
    const section = host!.querySelector('[data-testid="crypto-unreadable"]')!
    expect(section.textContent).toContain('secrets.value')
    expect(section.textContent).toContain('hosts.credential_data')
    expect(section.textContent).toContain('scripts/legacy/migrate-crypto-v2.py')
    const kek = host!.querySelector('[data-testid="crypto-kek-source"]')!
    expect(kek.textContent).toContain('Master key: configured')
    expect(kek.classList.contains('text-warning')).toBe(false)
  })

  it('switches to SM4-GCM after a confirmation and reports the result', async () => {
    await mountPage()
    await clickAndSettle(buttonByText('Switch to SM4-GCM'))
    expect(dialog.confirm).toHaveBeenCalledOnce()
    expect(cryptoApi.migrate).toHaveBeenCalledWith('sm4-gcm')
    const notice = host!.querySelector('[data-testid="crypto-notice"]')!
    expect(notice.textContent).toContain('re-sealed 42 value(s) under SM4-GCM · 国密')
    expect(notice.textContent).toContain('3 pre-envelope value(s) left in place')
    expect(notice.classList.contains('notice-success')).toBe(true)
    const report = host!.querySelector('[data-testid="crypto-last-report"]')!
    expect(report.textContent).toContain('dk_bbbbbbbbbbbbbbbb')
    expect(report.textContent).toContain('secrets.value')
    expect(report.textContent).toContain('pre-crypto-migrate')
  })

  it('does nothing when the confirmation is declined', async () => {
    dialog.confirm.mockResolvedValue(false)
    await mountPage()
    await clickAndSettle(buttonByText('Switch to SM4-GCM'))
    expect(cryptoApi.migrate).not.toHaveBeenCalled()
  })

  it('surfaces a failed operation without pretending it succeeded', async () => {
    vi.mocked(cryptoApi.rotate).mockRejectedValue(new Error('disk full'))
    await mountPage()
    await clickAndSettle(buttonByText('Rotate data key'))
    expect(cryptoApi.rotate).toHaveBeenCalledOnce()
    const notice = host!.querySelector('[data-testid="crypto-notice"]')!
    expect(notice.textContent).toContain('Rotation failed: disk full')
    expect(notice.classList.contains('notice-danger')).toBe(true)
  })
})
