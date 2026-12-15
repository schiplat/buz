import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createApp, nextTick, type App } from 'vue'
import People from '@/pages/People.vue'
import { installShell } from '@/__tests__/shell'
import { usersApi, type User, type UserIdentity } from '@/api/users'
import { teamsApi, type Team, type TeamMember } from '@/api/teams'
import { oidcIdentitiesApi, type PendingIdentity } from '@/api/oidcIdentities'

const { auth, dialog } = vi.hoisted(() => ({
  auth: {
    isPlatformAdmin: true,
    isSuperAdmin: true,
    userId: 'u-boss',
    teams: [] as Array<{ id: string; name: string; slug: string }>,
  },
  dialog: { alert: vi.fn(), confirm: vi.fn() },
}))

vi.mock('@/api/users', () => ({
  usersApi: { list: vi.fn(), create: vi.fn(), update: vi.fn(), delete: vi.fn(), unbind: vi.fn() },
}))
vi.mock('@/api/teams', () => ({
  teamsApi: {
    list: vi.fn(),
    get: vi.fn(),
    create: vi.fn(),
    update: vi.fn(),
    delete: vi.fn(),
    upsertMember: vi.fn(),
    removeMember: vi.fn(),
  },
}))
vi.mock('@/api/oidcIdentities', () => ({
  oidcIdentitiesApi: { listPending: vi.fn(), bind: vi.fn(), dismiss: vi.fn() },
}))
vi.mock('@/stores/auth', () => ({ useAuthStore: () => auth }))
vi.mock('@/composables/useAppDialog', () => ({ useAppDialog: () => dialog }))

let app: App | undefined

const flush = async () => {
  for (let i = 0; i < 3; i += 1) {
    await new Promise((resolve) => setTimeout(resolve, 0))
    await nextTick()
  }
}

function mount() {
  const host = document.createElement('div')
  document.body.appendChild(host)
  app = createApp(People)
  installShell(app)
  // RouterLink only appears in the first-use strip; a plain anchor is enough.
  app.component('RouterLink', {
    props: { to: { type: String, required: true } },
    template: '<a :href="to"><slot /></a>',
  })
  app.mount(host)
  return host
}

function buttonByText(text: string): HTMLButtonElement {
  const element = [...document.querySelectorAll<HTMLButtonElement>('button')].find((node) =>
    node.textContent?.includes(text),
  )
  expect(element, `Missing button containing "${text}"`).toBeTruthy()
  return element!
}

const identity = (overrides: Partial<UserIdentity> = {}): UserIdentity => ({
  id: 'ident-1',
  provider: 'oidc',
  email: 'user@sso.example',
  display_name: '',
  last_login_at: null,
  ...overrides,
})

const user = (overrides: Partial<User>): User => ({
  id: 'u',
  username: 'user',
  display_name: '',
  is_platform_admin: false,
  is_super_admin: false,
  is_active: true,
  auth_source: 'local',
  identities: [],
  ...overrides,
})

const member = (overrides: Partial<TeamMember>): TeamMember => ({
  user_id: 'u',
  username: 'user',
  display_name: '',
  role: 'developer',
  ...overrides,
})

const team = (overrides: Partial<Team>): Team => ({
  id: 't',
  name: 'team',
  slug: 'team',
  my_role: null,
  ...overrides,
})

const pendingItem = (overrides: Partial<PendingIdentity>): PendingIdentity => ({
  id: 'p-1',
  provider: 'oidc',
  issuer: 'https://idp.example',
  subject: 'sub-1',
  email: 'dave@sso.example',
  display_name: 'Dave',
  groups: [],
  attempts: 2,
  ...overrides,
})

const alphaTeam = team({ id: 't-alpha', name: 'team-alpha', slug: 'team-alpha', my_role: 'owner' })
const alphaDetail = team({
  ...alphaTeam,
  members: [member({ user_id: 'u-boss', username: 'boss', role: 'owner' })],
})
const betaTeam = team({ id: 't-beta', name: 'team-beta', slug: 'team-beta', my_role: 'developer' })
const betaDetail = team({
  ...betaTeam,
  members: [
    member({ user_id: 'u-frank', username: 'frank', role: 'maintainer' }),
    member({ user_id: 'u-gina', username: 'gina', role: 'viewer' }),
  ],
})

beforeEach(() => {
  auth.isPlatformAdmin = true
  auth.isSuperAdmin = true
  auth.userId = 'u-boss'
  vi.mocked(usersApi.list).mockResolvedValue([
    user({ id: 'u-boss', username: 'boss', is_platform_admin: true, auth_source: 'oidc' }),
    user({ id: 'u-carol', username: 'carol' }),
    user({ id: 'u-dave', username: 'dave' }),
  ])
  vi.mocked(teamsApi.list).mockResolvedValue([alphaTeam])
  vi.mocked(teamsApi.get).mockResolvedValue(alphaDetail)
  vi.mocked(oidcIdentitiesApi.listPending).mockResolvedValue([])
})

afterEach(() => {
  app?.unmount()
  app = undefined
  document.body.innerHTML = ''
  vi.clearAllMocks()
})

describe('Users & teams', () => {
  it('gives platform admins the organization tree, account table and ungrouped bucket', async () => {
    mount()
    await flush()

    expect(document.body.textContent).toContain('Accounts')
    expect(document.body.textContent).toContain('All accounts')
    expect(document.body.textContent).toContain('team-alpha')
    expect(document.body.textContent).toContain('Ungrouped')
    // Accounts without a team are surfaced as an admin action cue, and the
    // first-use strip yields to it (two actionable accounts: carol and dave).
    expect(document.body.textContent).toContain('2 accounts have no team yet')
    expect(document.body.textContent).not.toContain('Identity & access in three steps')
    // Accounts table: ungrouped ones read "no team", SSO origin is badged.
    expect(document.body.textContent).toContain('carol')
    expect(document.body.textContent).toContain('no team')
    expect(document.body.textContent).toContain('SSO')

    // Ungrouped bucket lists the two accounts without a team, with inline grants.
    buttonByText('Ungrouped').click()
    await flush()
    expect(document.body.textContent).toContain('Accounts with no team membership')
    expect(document.body.textContent).toContain('Assign team')
    expect(document.body.textContent).toContain('carol')
    expect(document.body.textContent).toContain('dave')
    expect(document.body.textContent).not.toContain('boss')
  })

  it('lets an admin grant a team and role to an ungrouped account', async () => {
    mount()
    await flush()

    buttonByText('Ungrouped').click()
    await flush()

    const row = [...document.querySelectorAll('tbody tr')].find((node) =>
      node.textContent?.includes('carol'),
    )
    expect(row, 'Missing carol row').toBeTruthy()
    const selects = row!.querySelectorAll<HTMLSelectElement>('select')
    expect(selects.length).toBe(2)

    selects[0].value = 't-alpha'
    selects[0].dispatchEvent(new Event('change'))
    await flush()

    const grant = [...row!.querySelectorAll<HTMLButtonElement>('button')].find((node) =>
      node.textContent?.trim() === 'Grant',
    )
    expect(grant, 'Missing Grant button').toBeTruthy()
    grant!.click()
    await flush()

    expect(vi.mocked(teamsApi.upsertMember)).toHaveBeenCalledWith('t-alpha', {
      user_id: 'u-carol',
      role: 'developer',
    })
  })

  it('shows a selected team, and lets an owner change roles', async () => {
    mount()
    await flush()

    buttonByText('team-alpha').click()
    await flush()
    expect(document.body.textContent).toContain('team-alpha · members')
    expect(document.body.textContent).toContain('your role: owner')

    const roleSelect = document.querySelector<HTMLSelectElement>('tbody select')
    expect(roleSelect, 'Missing role select').not.toBeNull()
    roleSelect!.value = 'maintainer'
    roleSelect!.dispatchEvent(new Event('change'))
    await flush()

    expect(vi.mocked(teamsApi.upsertMember)).toHaveBeenCalledWith('t-alpha', {
      user_id: 'u-boss',
      role: 'maintainer',
    })
  })

  it('restricts members to their own teams without account administration', async () => {
    auth.isPlatformAdmin = false
    auth.isSuperAdmin = false
    auth.userId = 'u-frank'
    vi.mocked(teamsApi.list).mockResolvedValue([betaTeam])
    vi.mocked(teamsApi.get).mockResolvedValue(betaDetail)
    vi.mocked(usersApi.list).mockClear()

    mount()
    await flush()

    expect(document.body.textContent).toContain('My teams')
    expect(document.body.textContent).toContain('team-beta')
    expect(document.body.textContent).not.toContain('All accounts')
    expect(document.body.textContent).not.toContain('Ungrouped')
    expect([...document.querySelectorAll('button')].some((b) => b.textContent?.includes('New user'))).toBe(false)
    expect(vi.mocked(usersApi.list)).not.toHaveBeenCalled()

    buttonByText('team-beta').click()
    await flush()
    expect(document.body.textContent).toContain('team-beta · members')
    expect(document.body.textContent).toContain('frank')
    expect(document.body.textContent).toContain('gina')
    // Developers see roles as text, not editable selects.
    expect(document.querySelector('tbody select')).toBeNull()
  })

  it('shows the approval queue instead of the first-use strip when identities are pending', async () => {
    vi.mocked(oidcIdentitiesApi.listPending).mockResolvedValue([pendingItem({})])

    mount()
    await flush()

    expect(document.body.textContent).toContain('Pending SSO identities')
    expect(document.body.textContent).toContain('dave@sso.example')
    expect(document.body.textContent).not.toContain('Identity & access in three steps')
    // The approval queue takes precedence over the ungrouped action cue.
    expect(document.body.textContent).not.toContain('accounts have no team yet')
  })
})

describe('Users & teams — delete guard', () => {
  it('surfaces the team-delete conflict instead of failing silently', async () => {
    vi.mocked(dialog.confirm).mockResolvedValueOnce(true)
    vi.mocked(teamsApi.delete).mockRejectedValueOnce({
      response: { data: { message: 'team still has 1 pipeline(s), 0 secret(s), 1 host(s)' } },
    })
    mount()
    await flush()

    buttonByText('team-alpha').click()
    await flush()
    const del = document.querySelector<HTMLButtonElement>('button[title="Delete team"]')
    expect(del, 'Missing delete-team button').not.toBeNull()
    del!.click()
    await flush()

    expect(vi.mocked(dialog.alert)).toHaveBeenCalledWith(
      'team still has 1 pipeline(s), 0 secret(s), 1 host(s)',
    )
  })
})

describe('Users & teams — new user password', () => {
  const STRONG = 'Str0ng!Passw0rd'

  async function openNewUserDialog() {
    mount()
    await flush()
    buttonByText('New user').click()
    await flush()
    const modal = document.querySelector<HTMLElement>('.surface-modal')
    expect(modal, 'Missing new-user dialog').toBeTruthy()
    return modal!
  }

  function fill(input: HTMLInputElement, value: string) {
    input.value = value
    input.dispatchEvent(new Event('input'))
  }

  async function submit(modal: HTMLElement, username: string, password: string) {
    const [usernameInput] = modal.querySelectorAll<HTMLInputElement>('input:not([type])')
    fill(usernameInput, username)
    fill(modal.querySelector<HTMLInputElement>('input[type="password"]')!, password)
    const create = [...modal.querySelectorAll<HTMLButtonElement>('button')].find(
      (node) => node.textContent?.trim() === 'Create',
    )
    expect(create, 'Missing Create button').toBeTruthy()
    create!.click()
    await flush()
  }

  it('states the policy under the password field', async () => {
    const modal = await openNewUserDialog()
    expect(modal.textContent).toContain('At least 8 characters')
  })

  it('refuses a weak password before asking the Manager', async () => {
    const modal = await openNewUserDialog()
    await submit(modal, 'newbie', 'abc123')

    expect(vi.mocked(dialog.alert)).toHaveBeenCalledWith('Password must be at least 8 characters')
    expect(vi.mocked(usersApi.create)).not.toHaveBeenCalled()
  })

  it('creates the user with a compliant password', async () => {
    vi.mocked(usersApi.create).mockResolvedValueOnce(user({ id: 'u-new', username: 'newbie' }))
    const modal = await openNewUserDialog()
    await submit(modal, 'newbie', STRONG)

    expect(vi.mocked(usersApi.create)).toHaveBeenCalledWith(
      expect.objectContaining({ username: 'newbie', password: STRONG }),
    )
    expect(vi.mocked(dialog.alert)).not.toHaveBeenCalled()
  })

  it('says why the Manager refused instead of failing silently', async () => {
    vi.mocked(usersApi.create).mockRejectedValueOnce({ message: 'username already exists' })
    const modal = await openNewUserDialog()
    await submit(modal, 'dave', STRONG)

    expect(vi.mocked(dialog.alert)).toHaveBeenCalledWith('username already exists')
  })
})

describe('Users & teams — SSO linkage on accounts', () => {
  const badge = (label: string): HTMLSpanElement | undefined =>
    [...document.querySelectorAll<HTMLSpanElement>('tbody span')].find(
      (node) => node.textContent?.trim() === label,
    )

  const rowOf = (username: string): HTMLElement | undefined =>
    [...document.querySelectorAll<HTMLElement>('tbody tr')].find((row) =>
      [...row.querySelectorAll('span')].some((span) => span.textContent?.trim() === username),
    )

  it('badges an account linked to SSO even when it keeps its local password', async () => {
    vi.mocked(usersApi.list).mockResolvedValue([
      user({
        id: 'u-linked',
        username: 'linked',
        identities: [identity({ email: 'linked@sso.example' })],
      }),
      user({ id: 'u-plain', username: 'plain' }),
      user({
        id: 'u-sso',
        username: 'ssoonly',
        auth_source: 'oidc',
        identities: [identity({ email: 'sso@sso.example' })],
      }),
    ])
    mount()
    await flush()

    // Linked with the password kept: `auth_source` is still `local`, so only
    // the binding can produce this badge. It names the provider-side account.
    const linked = badge('SSO linked')
    expect(linked, 'Missing "SSO linked" badge').toBeTruthy()
    expect(linked!.getAttribute('title')).toContain('linked@sso.example')
    expect(linked!.getAttribute('title')).toContain('local password sign-in is also enabled')
    expect(rowOf('linked')!.textContent).toContain('SSO linked')

    // SSO-only keeps the short badge and says the password is closed.
    const ssoOnly = badge('SSO')
    expect(ssoOnly, 'Missing "SSO" badge').toBeTruthy()
    expect(ssoOnly!.getAttribute('title')).toContain('sso@sso.example')
    expect(ssoOnly!.getAttribute('title')).toContain('no local password')

    // A password-only account carries no badge at all.
    expect(rowOf('plain')!.textContent).not.toContain('SSO')
  })

  it('reads a payload without identities as "not linked" instead of failing', async () => {
    // A Manager older than this dashboard answers without the field.
    const legacy = { ...user({ id: 'u-legacy', username: 'legacy' }), identities: undefined }
    vi.mocked(usersApi.list).mockResolvedValue([legacy as unknown as User])
    mount()
    await flush()

    expect(rowOf('legacy')).toBeTruthy()
    expect(badge('SSO linked')).toBeUndefined()
    expect(badge('SSO')).toBeUndefined()
  })

  it('does not offer an account that is already linked as a bind target', async () => {
    vi.mocked(usersApi.list).mockResolvedValue([
      user({ id: 'u-linked', username: 'linked', identities: [identity()] }),
      user({ id: 'u-free', username: 'free' }),
    ])
    vi.mocked(oidcIdentitiesApi.listPending).mockResolvedValue([pendingItem()])
    mount()
    await flush()

    const options = [...document.querySelectorAll<HTMLSelectElement>('select')].flatMap(
      (select) => [...select.options].map((option) => option.textContent?.trim()),
    )
    expect(options).toContain('Bind to free')
    expect(options).not.toContain('Bind to linked')
  })
})

describe('Users & teams — super admin tier is protected', () => {
  const accountRow = (username: string): HTMLElement | undefined =>
    [...document.querySelectorAll<HTMLElement>('tbody tr')].find((row) =>
      [...row.querySelectorAll('span')].some((span) => span.textContent?.trim() === username),
    )

  const actionButton = (row: HTMLElement, label: string): HTMLButtonElement | undefined =>
    [...row.querySelectorAll<HTMLButtonElement>('button')].find((node) =>
      node.textContent?.includes(label),
    )

  it('lets a plain platform admin see a super admin row but not manage it', async () => {
    auth.isSuperAdmin = false
    vi.mocked(usersApi.list).mockResolvedValue([
      user({ id: 'u-root', username: 'root', is_platform_admin: true, is_super_admin: true }),
      user({ id: 'u-copy', username: 'copy', is_platform_admin: true }),
    ])
    mount()
    await flush()

    const root = accountRow('root')!
    expect(root.textContent).toContain('super admin')
    const disable = actionButton(root, 'Disable')!
    expect(disable.disabled).toBe(true)
    expect(disable.getAttribute('title')).toContain('Only a super admin')
    // The delete button on the same row is protected by the same rule.
    const buttons = [...root.querySelectorAll<HTMLButtonElement>('button')]
    expect(buttons.filter((b) => b.disabled).length).toBe(buttons.length)

    // A plain admin row stays manageable, and it is not the super row that
    // changed.
    expect(actionButton(accountRow('copy')!, 'Disable')!.disabled).toBe(false)
  })

it('offers Promote or Demote only on platform admin rows', async () => {
    vi.mocked(usersApi.list).mockResolvedValue([
      user({ id: 'u-root', username: 'root', is_platform_admin: true, is_super_admin: true }),
      user({ id: 'u-copy', username: 'copy', is_platform_admin: true }),
      user({ id: 'u-carol', username: 'carol' }),
    ])
    mount()
    await flush()

    expect(actionButton(accountRow('root')!, 'Demote')).toBeTruthy()
    expect(actionButton(accountRow('copy')!, 'Promote')).toBeTruthy()
    expect(actionButton(accountRow('carol')!, 'Promote')).toBeUndefined()
  })

  it('a stale super flag on a member does not read as super admin', async () => {
    auth.isSuperAdmin = true
    vi.mocked(usersApi.list).mockResolvedValue([
      user({ id: 'u-stale', username: 'stale', is_platform_admin: false, is_super_admin: true }),
    ])
    mount()
    await flush()

    const row = accountRow('stale')!
    expect(row.textContent).toContain('member')
    expect(row.textContent).not.toContain('super admin')
    expect(actionButton(row, 'Demote')).toBeUndefined()
  })
})

describe('Users & teams — unbind an SSO link', () => {
  const unlinkButton = (row: HTMLElement): HTMLButtonElement | undefined =>
    [...row.querySelectorAll<HTMLButtonElement>('button')].find(
      (node) => node.textContent?.trim() === 'Unlink',
    )

  const rowOf = (username: string): HTMLElement | undefined =>
    [...document.querySelectorAll<HTMLElement>('tbody tr')].find((row) =>
      [...row.querySelectorAll('span')].some((span) => span.textContent?.trim() === username),
    )

  const fill = (input: HTMLInputElement, value: string) => {
    input.value = value
    input.dispatchEvent(new Event('input'))
  }

  const dialogInput = () =>
    document.querySelector<HTMLInputElement>('input[autocomplete="new-password"]')!

  const submit = () =>
    [...document.querySelectorAll<HTMLButtonElement>('button')].find((node) =>
      node.textContent?.includes('Remove link'),
    )!

  it('offers Unlink only on accounts that carry a binding', async () => {
    vi.mocked(usersApi.list).mockResolvedValue([
      user({ id: 'u-linked', username: 'linked', identities: [identity()] }),
      user({ id: 'u-plain', username: 'plain' }),
    ])
    mount()
    await flush()

    expect(unlinkButton(rowOf('linked')!)).toBeTruthy()
    expect(unlinkButton(rowOf('plain')!)).toBeUndefined()
  })

  it('removes the link straight away for an account that keeps its password', async () => {
    vi.mocked(usersApi.list).mockResolvedValue([
      user({ id: 'u-linked', username: 'linked', identities: [identity()] }),
    ])
    vi.mocked(usersApi.unbind).mockResolvedValue({
      user_id: 'u-linked',
      username: 'linked',
      restored_local_login: false,
    })
    mount()
    await flush()

    unlinkButton(rowOf('linked')!)!.click()
    await flush()
    // The dialog still names the link and says the password login is unaffected.
    expect(document.body.textContent).toContain('Unlink SSO identity')
    expect(document.body.textContent).toContain('unaffected')
    submit().click()
    await flush()

    expect(vi.mocked(usersApi.unbind)).toHaveBeenCalledWith('ident-1', undefined)
    expect(vi.mocked(dialog.alert)).toHaveBeenCalledWith('Removed the SSO link from "linked".')
  })

  it('requires a password from an account that signs in only through SSO', async () => {
    vi.mocked(usersApi.list).mockResolvedValue([
      user({
        id: 'u-sso',
        username: 'ssoonly',
        auth_source: 'oidc',
        identities: [identity({ id: 'ident-sso', email: 'sso@sso.example' })],
      }),
    ])
    mount()
    await flush()

    unlinkButton(rowOf('ssoonly')!)!.click()
    await flush()
    submit().click()
    await flush()
    expect(document.body.textContent).toContain('signs in only through SSO')
    expect(vi.mocked(usersApi.unbind)).not.toHaveBeenCalled()

    fill(dialogInput(), 'weak')
    submit().click()
    await flush()
    expect(document.body.textContent).toContain('at least 8 characters')
    expect(vi.mocked(usersApi.unbind)).not.toHaveBeenCalled()

    vi.mocked(usersApi.unbind).mockResolvedValue({
      user_id: 'u-sso',
      username: 'ssoonly',
      restored_local_login: true,
    })
    fill(dialogInput(), 'Str0ng!Passw0rd')
    submit().click()
    await flush()
    expect(vi.mocked(usersApi.unbind)).toHaveBeenCalledWith('ident-sso', 'Str0ng!Passw0rd')
  })
})
