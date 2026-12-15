import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createPinia, setActivePinia, type Pinia } from 'pinia'
import { createApp, nextTick, type App } from 'vue'
import TopNav from '@/components/layout/TopNav.vue'
import { authApi } from '@/api/auth'
import { useAuthStore } from '@/stores/auth'

vi.mock('vue-router', () => ({
  useRoute: () => ({ matched: [] }),
  useRouter: () => ({ push: vi.fn(), replace: vi.fn() }),
}))
// The two neighbours load their own data; the menu does not depend on them.
vi.mock('@/components/layout/TeamSwitcher.vue', () => ({ default: { render: () => null } }))
vi.mock('@/components/layout/NotificationBell.vue', () => ({ default: { render: () => null } }))
vi.mock('@/api/auth', () => ({
  authApi: { changePassword: vi.fn(), me: vi.fn() },
}))

const STRONG = 'Str0ng!Passw0rd'

let pinia: Pinia
let app: App | undefined
let host: HTMLDivElement | undefined

async function flush() {
  await new Promise((resolve) => setTimeout(resolve, 0))
  await nextTick()
}

function mount(opts: { passwordLogin: boolean }) {
  pinia = createPinia()
  setActivePinia(pinia)
  const auth = useAuthStore(pinia)
  auth.token = 'tok'
  auth.username = 'alice'
  auth.passwordLogin = opts.passwordLogin
  host = document.createElement('div')
  document.body.appendChild(host)
  app = createApp(TopNav)
  app.use(pinia)
  app.mount(host)
}

async function openMenu() {
  document.querySelector<HTMLButtonElement>('button[aria-haspopup="menu"]')!.click()
  await flush()
}

const menuItems = () =>
  [...document.querySelectorAll('[role="menuitem"]')].map((el) => el.textContent?.trim())

function fill(input: HTMLInputElement, value: string) {
  input.value = value
  input.dispatchEvent(new Event('input'))
}

/** Open the dialog and fill its three fields; returns the form. */
async function openDialogWith(current: string, next: string, confirm: string) {
  await openMenu()
  const item = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find((el) =>
    el.textContent?.includes('Change password'),
  )
  expect(item, 'Missing Change password item').toBeTruthy()
  item!.click()
  await flush()
  fill(document.querySelector<HTMLInputElement>('input[autocomplete="current-password"]')!, current)
  const [newField, confirmField] = document.querySelectorAll<HTMLInputElement>(
    'input[autocomplete="new-password"]',
  )
  fill(newField, next)
  fill(confirmField, confirm)
  return document.querySelector('form') as HTMLFormElement
}

beforeEach(() => {
  localStorage.clear()
})

afterEach(() => {
  app?.unmount()
  host?.remove()
  document.body.innerHTML = ''
  app = undefined
  host = undefined
  vi.clearAllMocks()
})

describe('TopNav — account menu', () => {
  it('offers Change password to an account that signs in with a password', async () => {
    mount({ passwordLogin: true })
    await openMenu()
    expect(menuItems()).toEqual(['Change password', 'Log out'])
  })

  it('does not offer it to an SSO-only account, which has no password to change', async () => {
    mount({ passwordLogin: false })
    await openMenu()
    expect(menuItems()).toEqual(['Log out'])
  })
})

describe('TopNav — change password dialog', () => {
  it('states the password policy next to the new-password field', async () => {
    mount({ passwordLogin: true })
    await openDialogWith('', '', '')
    expect(document.body.textContent).toContain('At least 8 characters')
    expect(document.body.textContent).toContain('uppercase letter')
  })

  it('refuses a password the Manager would refuse, without a round trip', async () => {
    mount({ passwordLogin: true })
    const form = await openDialogWith('Old1!password', 'abc123', 'abc123')
    form.dispatchEvent(new Event('submit', { cancelable: true }))
    await flush()

    // 6 characters used to pass here while the server demanded 8 + classes.
    expect(document.body.textContent).toContain('Password must be at least 8 characters')
    expect(vi.mocked(authApi.changePassword)).not.toHaveBeenCalled()
  })

  it('submits a compliant password', async () => {
    mount({ passwordLogin: true })
    const form = await openDialogWith('Old1!password', STRONG, STRONG)
    form.dispatchEvent(new Event('submit', { cancelable: true }))
    await flush()

    expect(vi.mocked(authApi.changePassword)).toHaveBeenCalledWith('Old1!password', STRONG)
  })
})
