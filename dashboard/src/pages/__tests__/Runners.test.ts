import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { createApp, nextTick, type App } from 'vue'
import Runners from '@/pages/Runners.vue'
import { installShell } from '@/__tests__/shell'
import { runnersApi, type Runner } from '@/api/runners'
import { teamsApi } from '@/api/teams'

const { dialog } = vi.hoisted(() => ({
  dialog: { alert: vi.fn(), confirm: vi.fn() },
}))

vi.mock('@/api/runners', () => ({
  runnersApi: {
    list: vi.fn(),
    get: vi.fn(),
    create: vi.fn(),
    update: vi.fn(),
    events: vi.fn(),
    toggleFreeze: vi.fn(),
    restart: vi.fn(),
    reprobeCapabilities: vi.fn(),
    reissueRegisterToken: vi.fn(),
    delete: vi.fn(),
  },
}))
vi.mock('@/api/teams', () => ({ teamsApi: { list: vi.fn() } }))
const authState = { isPlatformAdmin: true, isOps: false }
vi.mock('@/stores/auth', () => ({ useAuthStore: () => authState }))
vi.mock('@/api/adminSettings', () => ({
  adminSettingsApi: {
    list: vi.fn(async () => ({
      items: [
        { key: 'runner_register_token_ttl_hours', kind: 'number', value: '24', default: '24', overridden: false },
        { key: 'heartbeat_timeout_seconds', kind: 'number', value: '90', default: '90', overridden: false },
        { key: 'standalone_auto_approve', kind: 'list', value: '', default: '', overridden: false },
      ],
    })),
    update: vi.fn(async (key: string, value: string) => ({ key, value })),
    reset: vi.fn(async (key: string) => ({ key })),
  },
}))
vi.mock('@/composables/useAppDialog', () => ({ useAppDialog: () => dialog }))

let app: App | undefined
const flush = async () => {
  await new Promise((resolve) => setTimeout(resolve, 0))
  await nextTick()
}

const runner = (overrides: Partial<Runner> = {}): Runner => ({
  id: 'runner-1',
  name: 'runner-one',
  labels: ['linux-x64'],
  team_id: null,
  execution_mode: 'host',
  status: 'offline',
  version: null,
  system_info: null,
  is_frozen: false,
  max_concurrent_jobs: 1,
  clean_workspace_after_job: false,
  shell_enabled: true,
  ssh_enabled: true,
  docker_enabled: false,
  wasm_enabled: false,
  ssh_host_key_policy: 'known_hosts',
  running_jobs: 0,
  last_seen: null,
  created_at: '2026-10-21T00:00:00Z',
  updated_at: '2026-10-21T00:00:00Z',
  ...overrides,
})

function button(text: string, root: ParentNode = document.body): HTMLButtonElement {
  const found = [...root.querySelectorAll<HTMLButtonElement>('button')].find((el) => el.textContent?.trim() === text)
  expect(found, `missing button ${text}`).toBeTruthy()
  return found!
}

async function setSelect(el: HTMLSelectElement, value: string) {
  el.value = value
  el.dispatchEvent(new Event('change', { bubbles: true }))
  await nextTick()
}

async function mountPage(rows: Runner[] = []) {
  vi.mocked(runnersApi.list).mockResolvedValue(rows)
  const root = document.createElement('div')
  document.body.appendChild(root)
  app = createApp(Runners)
  installShell(app)
  app.mount(root)
  await flush()
  return root
}

beforeEach(() => {
  vi.resetAllMocks()
  dialog.alert.mockResolvedValue(undefined)
  dialog.confirm.mockResolvedValue(true)
  vi.mocked(teamsApi.list).mockResolvedValue([
    { id: 'team-a', name: 'Alpha', slug: 'alpha' },
    { id: 'team-b', name: 'Beta', slug: 'beta' },
  ])
  vi.mocked(runnersApi.create).mockResolvedValue({
    id: 'new-runner', name: 'new-runner', team_id: 'team-a', register_token: 'one-time-token',
  })
  vi.mocked(runnersApi.update).mockImplementation(async (_id, payload) => ({
    ...runner(),
    ...payload,
    team_id: payload.team_id ?? null,
  }))
  vi.mocked(runnersApi.events).mockResolvedValue({ items: [], total: 0, page: 1, page_size: 15, total_pages: 0 })
})

afterEach(() => {
  app?.unmount()
  app = undefined
  document.body.innerHTML = ''
})

describe('Runner team binding', () => {
  it('requires an explicit scope and sends the selected team on create', async () => {
    await mountPage()
    button('New Runner').click()
    await nextTick()

    const create = button('Create Runner')
    expect(create.disabled).toBe(true)

    const name = document.querySelector<HTMLInputElement>('input[placeholder="e.g. prod-runner-01"]')!
    name.value = 'team-runner'
    name.dispatchEvent(new Event('input', { bubbles: true }))
    await nextTick()
    expect(create.disabled).toBe(true)

    const team = [...document.querySelectorAll<HTMLSelectElement>('select')]
      .find((select) => [...select.options].some((option) => option.value === 'team-a'))!
    await setSelect(team, 'team-a')
    expect(create.disabled).toBe(false)
    create.click()
    await flush()

    expect(runnersApi.create).toHaveBeenCalledWith(expect.objectContaining({
      name: 'team-runner',
      team_id: 'team-a',
      execution_mode: 'host',
    }))
  })

  it('only enables sandbox modes after a fresh online capability report', async () => {
    const root = await mountPage([runner()])
    root.querySelector<HTMLButtonElement>('button[title="Open runner-one"]')!.click()
    await nextTick()
    const mode = [...document.body.querySelectorAll<HTMLSelectElement>('select')]
      .find((select) => [...select.options].some((option) => option.value === 'container'))!
    expect(mode.querySelector<HTMLOptionElement>('option[value="container"]')!.disabled).toBe(true)
    expect(mode.querySelector<HTMLOptionElement>('option[value="sandbox"]')!.disabled).toBe(true)
    expect(mode.querySelector<HTMLOptionElement>('option[value="vm"]')!.disabled).toBe(true)
    expect(document.body.textContent).toContain('Runner is offline.')

    const checkedAt = new Date().toISOString()
    const lastSeen = new Date().toISOString()
    app?.unmount()
    app = undefined
    document.body.innerHTML = ''
    await mountPage([runner({
      status: 'online',
      last_seen: lastSeen,
      system_info: {
        runner_version: '1.10.0', hostname: 'runner-one', os: 'Linux', kernel_version: 'k',
        cpu_arch: 'x86_64', cpu_cores: 2, cpu_model: 'cpu', cpu_usage_percent: 1,
        memory_total_mb: 1024, memory_used_mb: 1, swap_total_mb: 0, swap_used_mb: 0,
        disk_total_gb: 10, disk_used_gb: 1, network_interfaces: [], ip_addresses: [], uptime_seconds: 1,
        execution_capabilities: {
          container: 'supported',
          sandbox: 'unsupported',
          sandbox_reason: 'runsc is not installed',
          vm: 'unsupported',
          vm_reason: 'KVM is unavailable',
          checked_at: checkedAt,
        },
      },
    })])
    const onlineRunnerButton = document.querySelector<HTMLButtonElement>('button[title="Open runner-one"]')!
    onlineRunnerButton.click()
    await nextTick()
    const onlineMode = [...document.body.querySelectorAll<HTMLSelectElement>('select')]
      .find((select) => [...select.options].some((option) => option.value === 'container'))!
    expect(onlineMode.querySelector<HTMLOptionElement>('option[value="container"]')!.disabled).toBe(false)
    expect(onlineMode.querySelector<HTMLOptionElement>('option[value="sandbox"]')!.disabled).toBe(true)
    expect(onlineMode.querySelector<HTMLOptionElement>('option[value="vm"]')!.disabled).toBe(true)
    expect(document.body.textContent).toContain('KVM is unavailable')
    expect(document.body.textContent).toContain('runsc is not installed')
    expect(document.body.textContent).toContain('L1 Container (hardened, host kernel) · supported')
  })

  it('enables the full tier ladder and shows delivering runtimes when supported', async () => {
    const checkedAt = new Date().toISOString()
    await mountPage([runner({
      status: 'online',
      last_seen: checkedAt,
      system_info: {
        runner_version: '1.10.0', hostname: 'runner-one', os: 'Linux', kernel_version: 'k',
        cpu_arch: 'x86_64', cpu_cores: 2, cpu_model: 'cpu', cpu_usage_percent: 1,
        memory_total_mb: 1024, memory_used_mb: 1, swap_total_mb: 0, swap_used_mb: 0,
        disk_total_gb: 10, disk_used_gb: 1, network_interfaces: [], ip_addresses: [], uptime_seconds: 1,
        execution_capabilities: {
          container: 'supported',
          sandbox: 'supported',
          vm: 'supported',
          runtimes: { sandbox: 'runsc', vm: 'kata-fc' },
          checked_at: checkedAt,
        },
      },
    })])
    document.querySelector<HTMLButtonElement>('button[title="Open runner-one"]')!.click()
    await nextTick()
    const mode = [...document.body.querySelectorAll<HTMLSelectElement>('select')]
      .find((select) => [...select.options].some((option) => option.value === 'container'))!
    for (const tier of ['container', 'sandbox', 'vm']) {
      expect(mode.querySelector<HTMLOptionElement>(`option[value="${tier}"]`)!.disabled).toBe(false)
    }
    const checks = document.body.textContent!
    expect(checks).toContain('L2 Sandbox (userspace kernel, no KVM) · supported · runsc')
    expect(checks).toContain('L3 VM (Firecracker-compatible runtime, KVM) · supported · kata-fc')
    expect(checks).toContain('the system never picks one for you')
  })

  it('requests a capability re-probe and walks the queued → done lifecycle', async () => {
    // Offline runner: the request may still be queued — it runs on reconnect.
    vi.mocked(runnersApi.get).mockResolvedValue(runner())
    await mountPage([runner()])
    document.querySelector<HTMLButtonElement>('button[title="Open runner-one"]')!.click()
    await nextTick()
    expect(button('Re-probe').disabled).toBe(false)
    expect(document.body.textContent).not.toContain('re-probe unavailable')

    // Online runner: clicking queues the request; the queued banner shows and
    // polling starts against the single-runner endpoint.
    app?.unmount()
    app = undefined
    document.body.innerHTML = ''
    vi.mocked(runnersApi.reprobeCapabilities).mockResolvedValue({ reprobe_requested: true })
    vi.mocked(runnersApi.get).mockResolvedValue(runner({
      status: 'online', last_seen: new Date().toISOString(),
      capability_reprobe_requested: true,
      capability_reprobe_requested_at: new Date().toISOString(),
      capability_reprobe_served_at: null,
    }))
    await mountPage([runner({ status: 'online', last_seen: new Date().toISOString() })])
    document.querySelector<HTMLButtonElement>('button[title="Open runner-one"]')!.click()
    await nextTick()
    const reprobe = button('Re-probe')
    expect(reprobe.disabled).toBe(false)
    reprobe.click()
    await flush()

    expect(runnersApi.reprobeCapabilities).toHaveBeenCalledWith('runner-1')
    expect(document.body.textContent).toContain('Queued — waiting for the Runner\'s next heartbeat')

    // Closing and reopening the drawer must not lose the in-flight phase:
    // reopening uses the (stale) list row, then the drawer re-syncs from the
    // server and the queued banner comes back.
    document.querySelector<HTMLButtonElement>('button[title="Open runner-one"]')!.click()
    await flush()
    expect(document.body.textContent).toContain('Queued — waiting for the Runner\'s next heartbeat')

    // A fresh capability report (checked_at after the request) closes the loop.
    const servedAt = new Date(Date.now() - 60_000).toISOString()
    const checkedAt = new Date().toISOString()
    vi.mocked(runnersApi.get).mockResolvedValue(runner({
      status: 'online', last_seen: new Date().toISOString(),
      capability_reprobe_requested: false,
      capability_reprobe_requested_at: new Date(Date.now() - 90_000).toISOString(),
      capability_reprobe_served_at: servedAt,
      system_info: {
        ...(runner().system_info as NonNullable<Runner['system_info']>),
        execution_capabilities: {
          container: 'supported', sandbox: 'unsupported', vm: 'unsupported',
          container_reason: null, sandbox_reason: 'runsc not found on PATH', vm_reason: '/dev/kvm missing',
          runtimes: {}, checked_at: checkedAt,
        },
      },
    } as Runner))
    // advance past one poll interval
    await new Promise((r) => setTimeout(r, 5_100))
    await flush()

    expect(document.body.textContent).toContain('Done — results refreshed')
  }, 15_000)

  it('create dialog backdrop scrolls when the form exceeds the viewport', async () => {
    await mountPage()
    button('New Runner').click()
    await nextTick()
    const backdrop = [...document.body.querySelectorAll('div')].find((el) =>
      typeof el.className === 'string'
        && el.className.includes('fixed inset-0')
        && el.className.includes('items-start')
        && el.className.includes('justify-center'),
    )
    expect(backdrop, 'create dialog backdrop mounted').toBeTruthy()
    expect(backdrop!.className).toContain('overflow-y-auto')
  })

  it('creates new runners in Host mode only', async () => {
    await mountPage()
    button('New Runner').click()
    await nextTick()
    const mode = [...document.body.querySelectorAll<HTMLSelectElement>('select')]
      .find((select) => [...select.options].some((option) => option.value === 'host'))!
    expect(mode.disabled).toBe(true)
    expect(mode.options).toHaveLength(1)
    expect(document.body.textContent).toContain('wait for its first sandbox environment check')
  })
  it('shows Shared warning for legacy runners and allows explicit bind/unbind', async () => {
    const root = await mountPage([runner({
      status: 'online',
      last_seen: new Date().toISOString(),
      system_info: {
        runner_version: '1.10.0', hostname: 'runner-one', os: 'Linux', kernel_version: 'k',
        cpu_arch: 'x86_64', cpu_cores: 2, cpu_model: 'cpu', cpu_usage_percent: 1,
        memory_total_mb: 1024, memory_used_mb: 1, swap_total_mb: 0, swap_used_mb: 0,
        disk_total_gb: 10, disk_used_gb: 1, network_interfaces: [], ip_addresses: [], uptime_seconds: 1,
        execution_capabilities: {
          container: 'supported', vm: 'supported', checked_at: new Date().toISOString(),
        },
      },
    })])
    expect(root.textContent).toContain('Shared Runner trust boundary')
    root.querySelector<HTMLButtonElement>('button[title="Open runner-one"]')!.click()
    await nextTick()
    expect(document.body.textContent).toContain('Shared dispatch crosses teams')

    const team = [...document.body.querySelectorAll<HTMLSelectElement>('select')]
      .find((select) => [...select.options].some((option) => option.value === 'team-a'))!
    const mode = [...document.body.querySelectorAll<HTMLSelectElement>('select')]
      .find((select) => [...select.options].some((option) => option.value === 'container'))!
    await setSelect(mode, 'container')
    await setSelect(team, 'team-a')
    button('Save Policy').click()
    await flush()
    expect(runnersApi.update).toHaveBeenLastCalledWith('runner-1', expect.objectContaining({
      team_id: 'team-a',
      execution_mode: 'container',
    }))

    await setSelect(team, 'shared')
    button('Save Policy').click()
    await flush()
    expect(runnersApi.update).toHaveBeenLastCalledWith('runner-1', expect.objectContaining({
      team_id: null,
      execution_mode: 'container',
    }))
  })
})

describe('Runner detail drawer tabs', () => {
  it('keeps the Policy tab reachable before the first heartbeat and switches panels', async () => {
    const root = await mountPage([runner()])
    root.querySelector<HTMLButtonElement>('button[title="Open runner-one"]')!.click()
    await nextTick()

    const tab = (label: string) => [...document.body.querySelectorAll<HTMLButtonElement>('button')]
      .find((b) => b.textContent?.trim() === label)
    for (const label of ['Overview', 'Policy', 'Network', 'Log']) {
      expect(tab(label), `missing tab ${label}`).toBeTruthy()
    }

    const hidden = (el: Element) => el.closest('[style*="display: none"], [style*="display:none"]') !== null
    const waitingCard = [...document.body.querySelectorAll('p')]
      .find((p) => p.textContent?.trim() === 'Waiting for first heartbeat')
    expect(waitingCard, 'missing first-heartbeat waiting card').toBeTruthy()
    expect(hidden(waitingCard!), 'overview should be the initial tab').toBe(false)

    tab('Policy')!.click()
    await nextTick()
    expect(tab('Policy')!.className).toContain('border-foreground')
    expect(tab('Overview')!.className).not.toContain('border-foreground')

    const policyHeading = [...document.body.querySelectorAll('div')]
      .find((d) => d.textContent?.trim() === 'Runner Policy')
    expect(policyHeading, 'missing policy heading').toBeTruthy()
    expect(hidden(policyHeading!), 'policy panel should be visible after selecting the tab').toBe(false)
    expect(hidden(waitingCard!), 'overview panel should be hidden after selecting the tab').toBe(true)
  })
})

describe('Runner overview platform card and network interfaces', () => {
  const onlineRunner = () => runner({
    status: 'online',
    last_seen: new Date().toISOString(),
    system_info: {
      runner_version: '1.10.0', hostname: 'run-01.lan', os: 'Ubuntu 24.04.1 LTS', kernel_version: '6.8.0-45',
      cpu_arch: 'x86_64', cpu_cores: 8, cpu_model: 'AMD Ryzen 9 7950X', cpu_usage_percent: 20,
      memory_total_mb: 16384, memory_used_mb: 6870, swap_total_mb: 8192, swap_used_mb: 1228,
      disk_total_gb: 296.5, disk_used_gb: 273.1,
      network_interfaces: [
        { name: 'eth0', ips: ['192.168.1.10'], mac: 'aa:1f:0b:6c:d9:e2' },
        { name: 'bond0', ips: ['10.10.0.7'], mac: 'aa:1f:0b:6c:d9:e3' },
        { name: 'vmbr0', ips: ['192.168.1.5'], mac: 'aa:1f:0b:6c:d9:e4' },
        { name: 'vmenet0', ips: ['172.28.16.1'], mac: '00:1d:d8:5a:9b:41' },
        { name: 'docker0', ips: ['172.17.0.1'], mac: '02:42:7a:9c:1d:03' },
        { name: 'utun3', ips: ['100.72.4.19'], mac: '' },
        { name: 'lo0', ips: [], mac: '00:00:00:00:00:00' },
      ],
      ip_addresses: ['192.168.1.10'],
      uptime_seconds: 280800,
      execution_capabilities: { container: 'unsupported', vm: 'unsupported', checked_at: new Date().toISOString() },
    },
  })

  it('surfaces platform identity and resource health in the overview', async () => {
    const root = await mountPage([onlineRunner()])
    root.querySelector<HTMLButtonElement>('button[title="Open runner-one"]')!.click()
    await nextTick()

    const text = () => document.body.textContent ?? ''
    expect(text()).toContain('Ubuntu 24.04.1 LTS')
    expect(text()).toContain('run-01.lan')
    expect(text()).toContain('AMD Ryzen 9 7950X')
    expect(text()).toContain('6.8.0-45')
    expect(text()).toContain('1.2 GB / 8.0 GB')
    expect(text()).toContain('Disk usage elevated — 92%')
    // The old always-visible quick-stats line is gone; uptime lives in the platform card.
    expect(text()).not.toContain('Uptime 3d 6h')
  })

  it('binds ips and mac per interface and folds virtual ones', async () => {
    const root = await mountPage([onlineRunner()])
    root.querySelector<HTMLButtonElement>('button[title="Open runner-one"]')!.click()
    await nextTick()

    const networkTab = [...document.body.querySelectorAll('button')]
      .find((b) => b.textContent?.trim() === 'Network')!
    networkTab.click()
    await nextTick()

    const text = () => document.body.textContent ?? ''
    expect(text()).toContain('2 physical · 1 loopback · 1 bridge · 1 vpn · 2 virtual')
    expect(text()).toContain('to Manager')
    expect(text()).toContain('192.168.1.10')
    expect(text()).toContain('aa:1f:0b:6c:d9:e2')
    expect(text()).toContain('Loopback (1)')
    expect(text()).toContain('Bridges (1)')
    expect(text()).toContain('Tunnels & VPN (1)')
    expect(text()).toContain('Virtual (2)')
    // bond0 carries real traffic — it must render as a physical nic.
    expect(text()).toContain('bond0')
    // Collapsed via v-show: still in the DOM but hidden.
    const dockerMac = text().includes('02:42:7a:9c:1d:03')
    expect(dockerMac).toBe(true)
    // Hyper-V style virtual adapters must land in the fold, not among physical nics.
    expect(text()).toContain('vmenet0')
  })
})
