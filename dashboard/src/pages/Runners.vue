<script setup lang="ts">
import { ref, computed, onMounted, onUnmounted, type ComputedRef } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import UiButton from '@/components/ui/UiButton.vue'
import StatusBadge from '@/components/ui/StatusBadge.vue'
import TablePagination from '@/components/ui/TablePagination.vue'
import { Plus, X, Copy, Check, Clock, Monitor, Server, Snowflake, Trash2, ScrollText, RotateCcw, KeyRound, ChevronRight, RefreshCw, LoaderCircle, AlertTriangle } from '@lucide/vue'
import { runnersApi, type Runner, type RunnerExecutionMode } from '@/api/runners'
import { adminSettingsApi, type PlatformSetting } from '@/api/adminSettings'
import { teamsApi, type Team } from '@/api/teams'
import { formatLocalDateTime } from '@/utils/time'
import { useAuthStore } from '@/stores/auth'
import { clockSkewInfo, clockToneClass } from '@/utils/runnerClock'
import { copyText } from '@/utils/copyText'
import { useClientSort } from '@/composables/useClientSort'
import { useClientPagination } from '@/composables/useClientPagination'
import { useAppDialog } from '@/composables/useAppDialog'

const dialog = useAppDialog()
const runners = ref<Runner[]>([])
const teams = ref<Team[]>([])
const auth = useAuthStore()
const route = useRoute()
const router = useRouter()
const loading = ref(true)
const searchQuery = ref('')
const filterStatus = ref('')
const filterFrozen = ref('')

const filteredRunners = computed(() => {
  let source = runners.value
  if (filterStatus.value) source = source.filter((r) => r.status === filterStatus.value)
  if (filterFrozen.value) source = source.filter((r) => (filterFrozen.value === 'frozen' ? r.is_frozen : !r.is_frozen))
  const q = searchQuery.value.trim().toLowerCase()
  if (!q) return source
  return source.filter((r) => {
    return [
      r.name,
      r.system_info?.hostname,
      ...(r.system_info?.ip_addresses || []),
      ...(r.labels || []),
      teams.value.find((team) => team.id === r.team_id)?.name,
      r.team_id ? undefined : 'shared',
      r.status,
      r.version,
    ]
      .filter(Boolean)
      .join(' ')
      .toLowerCase()
      .includes(q)
  })
})

const { sorted, toggleSort, sortIndicator } = useClientSort(filteredRunners, {
  initialKey: 'name',
  initialDir: 'asc',
  getValue: (row, key) => {
    switch (key) {
      case 'name': return row.name
      case 'hostname': return row.system_info?.hostname || ''
      case 'status': return row.status
      case 'version': return row.version || ''
      case 'last_seen': return row.last_seen || ''
      default: return ''
    }
  },
})

const { page: runnerPage, pageSize, pageCount, total, pageItems: pagedRunners, rangeLabel } = useClientPagination(sorted)

// Create dialog
const showCreate = ref(false)
const newName = ref('')
const newLabels = ref('linux-x64')
const newMaxConcurrent = ref(1)
const newCleanWorkspace = ref(false)
const newShellEnabled = ref(true)
const newSshEnabled = ref(true)
const newDockerEnabled = ref(false)
const newSshHostKeyPolicy = ref<'insecure' | 'known_hosts'>('insecure')
const newTeamId = ref('')
const newExecutionMode = ref<RunnerExecutionMode>('host')
const creating = ref(false)
const createdToken = ref<string | null>(null)
const copied = ref(false)
const copiedNameId = ref<string | null>(null)
const reissuedRunnerName = ref<string | null>(null)
const reissuedToken = ref<string | null>(null)
const reissuing = ref(false)
const reissuedCopied = ref(false)

/** Toml line shown after create — always the real token, never a placeholder. */
const registerTokenTomlLine = computed(() =>
  createdToken.value ? `register_token = "${createdToken.value}"` : '',
)
const reissuedTokenTomlLine = computed(() =>
  reissuedToken.value ? `register_token = "${reissuedToken.value}"` : '',
)

// Drawer
const activeRunner = ref<Runner | null>(null)
const drawerOpen = ref(false)
const detailTab = ref<'overview' | 'policy' | 'network' | 'logs'>('overview')
const editMaxConcurrent = ref(1)
const editLabels = ref('')
const editCleanWorkspace = ref(false)
const editShellEnabled = ref(true)
const editSshEnabled = ref(true)
const editDockerEnabled = ref(false)
const editSshHostKeyPolicy = ref<'insecure' | 'known_hosts'>('insecure')
const editClaimStrategy = ref<'backfill' | 'fifo'>('backfill')
const editNetnsIsolation = ref(false)
const editTeamId = ref('shared')
const editExecutionMode = ref<RunnerExecutionMode>('host')
const savingPolicy = ref(false)
const reprobeSaving = ref(false)

/** Re-probe lifecycle: queued = flag saved, waiting for a heartbeat;
 *  probing = heartbeat served it, fresh results still outstanding;
 *  done = capabilities.checked_at newer than the request. Polling runs
 *  while queued/probing and stops on done. */
type ReprobePhase = 'idle' | 'queued' | 'probing' | 'done'
const REPROBE_TIMEOUT_MS = 180_000
const reprobePhase = ref<ReprobePhase>('idle')
let reprobePoll: ReturnType<typeof setInterval> | null = null
let reprobeWatchdog: ReturnType<typeof setTimeout> | null = null

/** Derive the drawer phase from the runner row itself, so a drawer opened
 *  mid-flight shows the right state without local bookkeeping. */
function reprobePhaseOf(r: Runner | null): ReprobePhase {
  if (!r?.capability_reprobe_requested_at) return 'idle'
  if (r.capability_reprobe_requested) return 'queued'
  const servedAt = r.capability_reprobe_served_at ? Date.parse(r.capability_reprobe_served_at) : Number.NaN
  const checkedAt = r.system_info?.execution_capabilities?.checked_at
    ? Date.parse(r.system_info!.execution_capabilities!.checked_at!) : Number.NaN
  const requestedAt = Date.parse(r.capability_reprobe_requested_at)
  if (Number.isFinite(servedAt) && (!Number.isFinite(checkedAt) || checkedAt < requestedAt)) return 'probing'
  return 'done'
}

const reprobeTimedOut = ref(false)

function stopReprobePolling() {
  if (reprobePoll) { clearInterval(reprobePoll); reprobePoll = null }
  if (reprobeWatchdog) { clearTimeout(reprobeWatchdog); reprobeWatchdog = null }
}

/** Pull the freshest row for the drawer and settle the re-probe phase from
 *  it — the runners list may be stale (the list only refreshes on demand). */
async function refreshActiveRunner() {
  const id = activeRunner.value?.id
  if (!id || !drawerOpen.value) return
  try {
    const fresh = await runnersApi.get(id)
    activeRunner.value = { ...activeRunner.value, ...fresh }
    syncReprobeState(fresh)
  } catch (e) { console.error(e) }
}

/** Settle the re-probe phase for a row and keep polling alive only while
 *  the lifecycle is in flight. */
function syncReprobeState(r: Runner) {
  reprobePhase.value = reprobePhaseOf(r)
  if (reprobePhase.value === 'queued' || reprobePhase.value === 'probing') {
    startReprobePolling(r.id)
  } else {
    stopReprobePolling()
  }
}

/** Poll the single runner while queued/probing; after 3 min stop polling and
 *  surface a hint — the banner stays so the operator can see where it stuck. */
function startReprobePolling(runnerId: string) {
  stopReprobePolling()
  reprobeWatchdog = setTimeout(() => {
    stopReprobePolling()
    reprobeTimedOut.value = true
  }, REPROBE_TIMEOUT_MS)
  reprobePoll = setInterval(async () => {
    if (!drawerOpen.value) return stopReprobePolling()
    await refreshActiveRunner()
    if (reprobePhase.value === 'done' || reprobePhase.value === 'idle') stopReprobePolling()
  }, 5_000)
}

const reprobeStep2Text = computed(() => {
  if (reprobePhase.value === 'queued') {
    return activeRunner.value?.status !== 'online'
      ? 'Runner is offline — the request runs on its first heartbeat after reconnecting.'
      : 'Waiting for the Runner\'s next heartbeat to pick it up (≤30s).'
  }
  return 'Runner picked the request up — fresh results land with the next heartbeat (≤30s).'
})

function backendSupport(runner: Runner | null, mode: Exclude<RunnerExecutionMode, 'host'>) {
  const caps = runner?.system_info?.execution_capabilities
  const checkedAt = caps?.checked_at ? Date.parse(caps.checked_at) : Number.NaN
  const fresh = Number.isFinite(checkedAt) && Date.now() - checkedAt <= 300_000 && checkedAt - Date.now() <= 30_000
  const status = caps?.[mode] ?? 'unknown'
  const reason = mode === 'container' ? caps?.container_reason : mode === 'sandbox' ? caps?.sandbox_reason : caps?.vm_reason
  return {
    supported: runner?.status === 'online' && fresh && status === 'supported',
    status: runner?.status !== 'online' || !fresh ? 'unknown' : status,
    reason: reason || (runner?.status !== 'online'
      ? 'Runner is offline.'
      : !fresh ? 'Waiting for a fresh capability check.' : 'No reason was reported.'),
    checkedAt: caps?.checked_at,
  }
}
const tierRuntime = (mode: Exclude<RunnerExecutionMode, 'host'>) => {
  const runtimes = activeRunner.value?.system_info?.execution_capabilities?.runtimes
  return runtimes?.[mode] || ''
}
const containerSupport = computed(() => backendSupport(activeRunner.value, 'container'))
const sandboxSupport = computed(() => backendSupport(activeRunner.value, 'sandbox'))
const vmSupport = computed(() => backendSupport(activeRunner.value, 'vm'))
const tierSupport: Record<Exclude<RunnerExecutionMode, 'host'>, ComputedRef<{ supported: boolean; status: string; reason: string; checkedAt?: string | null }>> = {
  container: containerSupport,
  sandbox: sandboxSupport,
  vm: vmSupport,
}
function canSelectMode(mode: RunnerExecutionMode) {
  return mode === 'host' || tierSupport[mode].value.supported
}
function modeBlockReason(mode: RunnerExecutionMode) {
  if (mode === 'host') return ''
  return tierSupport[mode].value.reason
}
function formatCapabilityTime(value?: string | null) {
  if (!value) return 'Not checked'
  const time = Date.parse(value)
  return Number.isFinite(time) ? formatLocalDateTime(new Date(time).toISOString()) : value
}

onUnmounted(() => { stopReprobePolling() })

/** ── Runner sessions settings (platform admin) ──
 *  Three platform_settings keys, edited inline: the runner session token
 *  lifetime, the offline threshold, and the standalone auto-approve list.
 *  The backend re-reads all three per use, so a save applies without a
 *  restart. File values (manager.toml) remain the fallback defaults. */
const RUNNER_SETTING_KEYS = [
  'runner_register_token_ttl_hours',
  'heartbeat_timeout_seconds',
  'standalone_auto_approve',
] as const

const showRunnerSessions = ref(false)
const runnerSettings = ref<Record<string, string>>({})
const runnerSettingDefaults = ref<Record<string, string>>({})
const runnerSettingsOverridden = ref<Record<string, boolean>>({})
const savingRunnerSettings = ref(false)
const runnerSettingsError = ref('')

const isRunnerSessionsDirty = computed(() =>
  RUNNER_SETTING_KEYS.some((key) => (runnerSettings.value[key] ?? '') !== (runnerSettingDefaults.value[key] ?? '')),
)

const runnerSessionsOverridden = computed(() =>
  RUNNER_SETTING_KEYS.some((key) => runnerSettingsOverridden.value[key] === true),
)

/** One-line collapsed summary, e.g. "24h token · 90s heartbeat · 1 auto-approved". */
const runnerSessionsSummary = computed(() => {
  const hours = runnerSettings.value['runner_register_token_ttl_hours'] || '?'
  const secs = runnerSettings.value['heartbeat_timeout_seconds'] || '?'
  const names = (runnerSettings.value['standalone_auto_approve'] || '')
    .split(',')
    .map((n: string) => n.trim())
    .filter(Boolean).length
  return `${hours}h token · ${secs}s heartbeat · ${names} auto-approved`
})

async function loadRunnerSessions() {
  if (!auth.isPlatformAdmin) return
  try {
    const { items } = await adminSettingsApi.list()
    const picked = items.filter((i: PlatformSetting) => (RUNNER_SETTING_KEYS as readonly string[]).includes(i.key))
    runnerSettings.value = Object.fromEntries(picked.map((i) => [i.key, i.value]))
    runnerSettingDefaults.value = Object.fromEntries(picked.map((i) => [i.key, i.default]))
    runnerSettingsOverridden.value = Object.fromEntries(picked.map((i) => [i.key, i.overridden]))
  } catch (e) {
    console.error(e)
  }
}

async function saveRunnerSessions() {
  if (savingRunnerSettings.value || !isRunnerSessionsDirty.value) return
  savingRunnerSettings.value = true
  runnerSettingsError.value = ''
  try {
    await Promise.all(
      RUNNER_SETTING_KEYS.filter(
        (key) => (runnerSettings.value[key] ?? '') !== (runnerSettingDefaults.value[key] ?? ''),
      ).map((key) => adminSettingsApi.update(key, runnerSettings.value[key] ?? '')),
    )
    await loadRunnerSessions()
  } catch (e) {
    runnerSettingsError.value = (e as { response?: { data?: { message?: string } } })?.response?.data?.message
      || (e as Error)?.message
      || 'Failed to save the runner session settings'
    showRunnerSessions.value = true
  } finally {
    savingRunnerSettings.value = false
  }
}

async function resetRunnerSessions() {
  if (savingRunnerSettings.value) return
  savingRunnerSettings.value = true
  runnerSettingsError.value = ''
  try {
    await Promise.all(RUNNER_SETTING_KEYS.map((key) => adminSettingsApi.reset(key)))
    await loadRunnerSessions()
  } catch (e) {
    runnerSettingsError.value = 'Failed to reset the runner session settings'
  } finally {
    savingRunnerSettings.value = false
  }
}

onMounted(async () => {
  void loadRunnerSessions()
  await Promise.all([loadRunners(), loadTeams()])
  // Deep link from global search (?runner=<name>): open the drawer once the
  // list is loaded, then drop the query so a manual refresh stays a plain list.
  const wanted = route.query.runner
  if (typeof wanted === 'string' && wanted) {
    const hit = runners.value.find((r) => r.name === wanted)
    if (hit) openDetail(hit)
    router.replace({ query: {} })
  }
})

async function loadTeams() {
  try { teams.value = await teamsApi.list() } catch (e) { console.error(e) }
}

async function loadRunners() {
  loading.value = true
  try { runners.value = await runnersApi.list() } catch (e) { console.error(e) }
  finally { loading.value = false }
}

function openDetail(r: Runner) {
  activeRunner.value = r
  detailTab.value = 'overview'
  editMaxConcurrent.value = r.max_concurrent_jobs || 1
  editLabels.value = (r.labels || []).join(', ')
  editCleanWorkspace.value = !!r.clean_workspace_after_job
  editShellEnabled.value = r.shell_enabled !== false
  editSshEnabled.value = r.ssh_enabled !== false
  editDockerEnabled.value = !!r.docker_enabled
  editSshHostKeyPolicy.value = r.ssh_host_key_policy === 'known_hosts' ? 'known_hosts' : 'insecure'
  editClaimStrategy.value = r.claim_strategy === 'fifo' ? 'fifo' : 'backfill'
  editNetnsIsolation.value = !!r.netns_isolation
  editTeamId.value = r.team_id ?? 'shared'
  editExecutionMode.value = r.execution_mode ?? 'host'
  openFolds.value = { loopback: false, bridge: false, tunnel: false, virtual: false }
  copiedNetValue.value = null
  // The list row may be stale (the list refreshes on demand) — pull the
  // freshest row for this runner before settling the re-probe banner.
  reprobePhase.value = reprobePhaseOf(r)
  reprobeTimedOut.value = false
  void refreshActiveRunner()
  drawerOpen.value = true
  loadRunnerEvents(r.id)
}
function closeDetail() {
  drawerOpen.value = false
  stopReprobePolling()
  setTimeout(() => { if (!drawerOpen.value) activeRunner.value = null }, 300)
}

// ── Runner events log ──
interface RunnerEvent { id: string; event_type: string; message: string; created_at: string }
const runnerEvents = ref<RunnerEvent[]>([])
const eventsLoading = ref(false)
const eventsPage = ref(1)
const eventsPageSize = 15
const eventsTotal = ref(0)
const eventsTotalPages = ref(0)

async function loadRunnerEvents(runnerId: string) {
  eventsLoading.value = true
  try {
    const result = await runnersApi.events(runnerId, eventsPage.value, eventsPageSize)
    runnerEvents.value = result.items
    eventsTotal.value = result.total
    eventsTotalPages.value = result.total_pages
  } catch {
    runnerEvents.value = []
    eventsTotal.value = 0
    eventsTotalPages.value = 0
  } finally {
    eventsLoading.value = false
  }
}

function eventsGo(page: number) {
  eventsPage.value = Math.max(1, Math.min(page, eventsTotalPages.value))
  if (activeRunner.value) loadRunnerEvents(activeRunner.value.id)
}

function openCreate() {
  newName.value = ''
  newLabels.value = 'linux-x64'
  newMaxConcurrent.value = 1
  newCleanWorkspace.value = false
  newShellEnabled.value = true
  newSshEnabled.value = true
  newDockerEnabled.value = false
  newSshHostKeyPolicy.value = 'insecure'
  newTeamId.value = ''
  newExecutionMode.value = 'host'
  createdToken.value = null
  copied.value = false
  showCreate.value = true
}

async function handleCreate() {
  if (!newName.value.trim() || !newTeamId.value) return
  creating.value = true
  try {
    const labels = newLabels.value.split(',').map(s => s.trim()).filter(Boolean)
    const max = Math.min(32, Math.max(1, Number(newMaxConcurrent.value) || 1))
    const resp = await runnersApi.create({
      name: newName.value.trim(),
      labels,
      team_id: newTeamId.value === 'shared' ? null : newTeamId.value,
      execution_mode: newExecutionMode.value,
      max_concurrent_jobs: max,
      clean_workspace_after_job: newCleanWorkspace.value,
      shell_enabled: newShellEnabled.value,
      ssh_enabled: newSshEnabled.value,
      docker_enabled: newDockerEnabled.value,
      ssh_host_key_policy: newSshHostKeyPolicy.value,
    })
    createdToken.value = resp.register_token
    await loadRunners()
  } catch (e) { console.error(e); await dialog.alert('Failed to create runner') }
  finally { creating.value = false }
}

function policyDirty(): boolean {
  if (!activeRunner.value) return false
  const r = activeRunner.value
  const labelsNow = editLabels.value.split(',').map(s => s.trim()).filter(Boolean)
  const labelsWas = r.labels || []
  const labelsChanged =
    labelsNow.length !== labelsWas.length ||
    labelsNow.some((l, i) => l !== labelsWas[i])
  return (
    labelsChanged ||
    editTeamId.value !== (r.team_id ?? 'shared') ||
    editExecutionMode.value !== (r.execution_mode ?? 'host') ||
    editMaxConcurrent.value !== (r.max_concurrent_jobs ?? 1) ||
    editCleanWorkspace.value !== !!r.clean_workspace_after_job ||
    editShellEnabled.value !== (r.shell_enabled !== false) ||
    editSshEnabled.value !== (r.ssh_enabled !== false) ||
    editDockerEnabled.value !== !!r.docker_enabled ||
    editSshHostKeyPolicy.value !== (r.ssh_host_key_policy === 'known_hosts' ? 'known_hosts' : 'insecure') ||
    editClaimStrategy.value !== (r.claim_strategy === 'fifo' ? 'fifo' : 'backfill') ||
    editNetnsIsolation.value !== !!r.netns_isolation
  )
}

async function savePolicy() {
  if (!activeRunner.value) return
  const max = Math.min(32, Math.max(1, Number(editMaxConcurrent.value) || 1))
  const labels = editLabels.value.split(',').map(s => s.trim()).filter(Boolean)
  savingPolicy.value = true
  try {
    const updated = await runnersApi.update(activeRunner.value.id, {
      labels,
      team_id: editTeamId.value === 'shared' ? null : editTeamId.value,
      execution_mode: editExecutionMode.value,
      max_concurrent_jobs: max,
      clean_workspace_after_job: editCleanWorkspace.value,
      shell_enabled: editShellEnabled.value,
      ssh_enabled: editSshEnabled.value,
      docker_enabled: editDockerEnabled.value,
      ssh_host_key_policy: editSshHostKeyPolicy.value,
      claim_strategy: editClaimStrategy.value,
      netns_isolation: editNetnsIsolation.value,
    })
    activeRunner.value = { ...activeRunner.value, ...updated }
    editLabels.value = (updated.labels || []).join(', ')
    editTeamId.value = updated.team_id ?? 'shared'
    editExecutionMode.value = updated.execution_mode ?? 'host'
    const idx = runners.value.findIndex(r => r.id === activeRunner.value!.id)
    if (idx >= 0) runners.value[idx] = { ...runners.value[idx], ...updated }
  } catch (e) { console.error(e); await dialog.alert('Failed to update runner policy') }
  finally { savingPolicy.value = false }
}

async function copyToken() {
  if (!createdToken.value) return
  const ok = await copyText(registerTokenTomlLine.value || createdToken.value)
  if (ok) {
    copied.value = true
    setTimeout(() => (copied.value = false), 2000)
  } else {
    await dialog.alert('Copy failed — your browser blocks clipboard access on plain HTTP. Use HTTPS or copy manually.')
  }
}

async function copyRunnerName(r: Runner, e?: Event) {
  e?.stopPropagation()
  const ok = await copyText(r.name)
  if (ok) {
    copiedNameId.value = r.id
    setTimeout(() => {
      if (copiedNameId.value === r.id) copiedNameId.value = null
    }, 1500)
  }
}

async function handleToggleFreeze(r: Runner) {
  try {
    const result = await runnersApi.toggleFreeze(r.id)
    r.is_frozen = result.is_frozen
  } catch (e) { console.error(e) }
}

async function handleRestart(r: Runner) {
  const running = r.running_jobs ?? 0
  if (!(await dialog.confirm(
    `Restart runner "${r.name}"?\n\n` +
    (running > 0
      ? `It has ${running} running job(s) — restart will be refused until they finish.`
      : `The runner will finish any in-flight work, exit cleanly, and be restarted by its supervisor (Docker/systemd).`),
    { title: 'Restart runner', confirmLabel: 'Restart' },
  ))) return
  try {
    await runnersApi.restart(r.id)
    await dialog.alert(`Restart requested for "${r.name}". The runner will restart within ~30s.`)
  } catch (e: any) {
    console.error(e)
    const detail = e?.response?.data?.message || e?.message || 'Failed to restart runner'
    await dialog.alert(detail)
  }
}

async function handleReprobe() {
  if (!activeRunner.value || reprobeSaving.value) return
  reprobeSaving.value = true
  try {
    await runnersApi.reprobeCapabilities(activeRunner.value.id)
    reprobePhase.value = 'queued'
    reprobeTimedOut.value = false
    startReprobePolling(activeRunner.value.id)
  } catch (e: any) {
    console.error(e)
    const detail = e?.response?.data?.message || e?.message || 'Failed to request capability re-probe'
    await dialog.alert(detail)
  } finally {
    reprobeSaving.value = false
  }
}

async function handleReissueRegisterToken(r: Runner) {
  if (!(await dialog.confirm(
    `Reissue the register token for "${r.name}"? The current token will stop working. You must update the Runner's effective configuration and restart it.`,
    { title: 'Reissue register token', confirmLabel: 'Reissue', danger: true },
  ))) return

  reissuing.value = true
  try {
    const result = await runnersApi.reissueRegisterToken(r.id)
    reissuedRunnerName.value = r.name
    reissuedToken.value = result.register_token
    reissuedCopied.value = false
  } catch (e: any) {
    console.error(e)
    const detail = e?.response?.data?.message || e?.message || 'Failed to reissue register token'
    await dialog.alert(detail)
  } finally {
    reissuing.value = false
  }
}

async function copyReissuedToken() {
  if (!reissuedTokenTomlLine.value) return
  const ok = await copyText(reissuedTokenTomlLine.value)
  if (ok) {
    reissuedCopied.value = true
    setTimeout(() => (reissuedCopied.value = false), 2000)
  } else {
    await dialog.alert('Copy failed — use HTTPS or copy the TOML line manually.')
  }
}

function closeReissuedToken() {
  reissuedRunnerName.value = null
  reissuedToken.value = null
  reissuedCopied.value = false
}

async function handleDeleteRunner(r: Runner) {
  if (!(await dialog.confirm(`Delete runner "${r.name}"? This cannot be undone.`, {
    title: 'Delete runner',
    confirmLabel: 'Delete',
    danger: true,
  }))) return
  try {
    await runnersApi.delete(r.id)
    await loadRunners()
  } catch (e) { console.error(e); await dialog.alert('Failed to delete runner') }
}

// Formatters
const fmtMB = (mb: number) => mb >= 1024 ? `${(mb / 1024).toFixed(1)} GB` : `${mb} MB`
const fmtGB = (gb: number) => `${gb.toFixed(1)} GB`
const fmtUptime = (s: number) => {
  const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60)
  return d > 0 ? `${d}d ${h}h` : h > 0 ? `${h}h ${m}m` : `${m}m`
}
const memPct = (t: number, u: number) => t === 0 ? 0 : (u / t) * 100
const diskPct = (t: number, u: number) => t === 0 ? 0 : (u / t) * 100
const fmtPct = (p: number) => `${p.toFixed(0)}%`
const hasInfo = (r: Runner | null) => !!(r?.system_info?.hostname)

/** Runner↔Manager clock skew chip (hidden until the Runner reports a measurement). */
const clockChip = computed(() => {
  const info = clockSkewInfo(activeRunner.value?.system_info?.clock_skew_seconds)
  return info ? { ...info, cls: clockToneClass(info.tone) } : null
})

// ── Overview: platform dossier + resource health ──
type ResourceTone = 'ok' | 'warn' | 'crit'
/** Amber past 80%, red past 95% — color only signals stress. */
const resourceTone = (pct: number): ResourceTone => (pct > 95 ? 'crit' : pct > 80 ? 'warn' : 'ok')
const toneBarClass: Record<ResourceTone, string> = { ok: 'bg-success', warn: 'bg-warning', crit: 'bg-destructive' }
const toneTextClass: Record<ResourceTone, string> = { ok: '', warn: 'text-warning', crit: 'text-destructive' }
const toneStatusClass: Record<ResourceTone, string> = {
  ok: 'text-success dark:text-success',
  warn: 'text-warning dark:text-warning',
  crit: 'text-destructive dark:text-destructive',
}
const toneDotClass: Record<ResourceTone, string> = { ok: 'bg-success', warn: 'bg-warning', crit: 'bg-destructive' }

const cpuUsage = computed(() => activeRunner.value?.system_info?.cpu_usage_percent ?? 0)
const memUsage = computed(() => {
  const si = activeRunner.value?.system_info
  return si ? memPct(si.memory_total_mb, si.memory_used_mb) : 0
})
const diskUsage = computed(() => {
  const si = activeRunner.value?.system_info
  return si ? diskPct(si.disk_total_gb, si.disk_used_gb) : 0
})
const cpuTone = computed(() => resourceTone(cpuUsage.value))
const memTone = computed(() => resourceTone(memUsage.value))
const diskTone = computed(() => resourceTone(diskUsage.value))

const memLine = computed(() => {
  const si = activeRunner.value?.system_info
  return si ? `${fmtMB(si.memory_used_mb)} / ${fmtMB(si.memory_total_mb)}` : ''
})
const diskLine = computed(() => {
  const si = activeRunner.value?.system_info
  return si ? `${fmtGB(si.disk_used_gb)} / ${fmtGB(si.disk_total_gb)}` : ''
})
const swapLine = computed(() => {
  const si = activeRunner.value?.system_info
  if (!si || si.swap_total_mb <= 0) return '—'
  return `${fmtMB(si.swap_used_mb)} / ${fmtMB(si.swap_total_mb)}`
})

/** One-line verdict for the Resources strip, derived from the worst metric. */
const resourceHealth = computed(() => {
  if (!activeRunner.value?.system_info) return null
  const items = [
    { name: 'CPU', pct: cpuUsage.value },
    { name: 'Memory', pct: memUsage.value },
    { name: 'Disk', pct: diskUsage.value },
  ]
  const worst = items.reduce((a, b) => (b.pct > a.pct ? b : a))
  const tone = resourceTone(worst.pct)
  return {
    tone,
    text: tone === 'ok'
      ? 'All resources normal'
      : `${worst.name} ${tone === 'crit' ? 'critical' : 'usage elevated'} — ${fmtPct(worst.pct)}`,
  }
})

// ── Network tab: interfaces with bound IPs + MAC ──
/** VPN/tunnel, bridge, and other virtual interface prefixes — the Network tab
 *  shows each as its own group. Together they mirror the Runner-side
 *  `DEMOTED_IFACE_PREFIXES` (runner sysinfo). bond0, team0, wwan0 and usb0
 *  are deliberately excluded — they carry real traffic. */
const TUNNEL_IFACE_PREFIXES = ['tun', 'tap', 'utun', 'wg', 'tailscale', 'zt', 'ppp', 'ipsec', 'xfrm', 'sit', 'gre']
const BRIDGE_IFACE_PREFIXES = ['br', 'vmbr', 'virbr', 'fwbr']
const VIRTUAL_IFACE_PREFIXES = [
  'docker', 'podman', 'veth', 'cni', 'cali', 'cilium', 'flannel', 'weave', 'kube-', 'vxlan',
  'geneve',
  'vmnet', 'vmenet', 'vboxnet', 'vnic', 'macvlan', 'macvtap', 'vif', 'anpi',
  'fwln', 'fwpr', 'dummy', 'awdl',
]

type IfaceKind = 'physical' | 'loopback' | 'bridge' | 'tunnel' | 'virtual'
type IfaceFoldKey = Exclude<IfaceKind, 'physical'>
function ifaceKind(name: string): IfaceKind {
  const n = name.toLowerCase()
  // `lo` exact only — a `lo` prefix would catch Windows' "Local Area Connection".
  if (n === 'lo' || n === 'lo0') return 'loopback'
  if (BRIDGE_IFACE_PREFIXES.some((p) => n.startsWith(p))) return 'bridge'
  if (TUNNEL_IFACE_PREFIXES.some((p) => n.startsWith(p))) return 'tunnel'
  if (VIRTUAL_IFACE_PREFIXES.some((p) => n.startsWith(p))) return 'virtual'
  return 'physical'
}

const allIfaces = computed(() => activeRunner.value?.system_info?.network_interfaces ?? [])
const ifacesOfKind = (kind: IfaceKind) => allIfaces.value.filter((n) => ifaceKind(n.name) === kind)
const physicalIfaces = computed(() => ifacesOfKind('physical'))
const loopbackIfaces = computed(() => ifacesOfKind('loopback'))
const bridgeIfaces = computed(() => ifacesOfKind('bridge'))
const tunnelIfaces = computed(() => ifacesOfKind('tunnel'))
const virtualIfaces = computed(() => ifacesOfKind('virtual'))

const ifaceFolds = computed(() => ([
  { key: 'loopback' as const, label: 'Loopback', list: loopbackIfaces.value },
  { key: 'bridge' as const, label: 'Bridges', list: bridgeIfaces.value },
  { key: 'tunnel' as const, label: 'Tunnels & VPN', list: tunnelIfaces.value },
  { key: 'virtual' as const, label: 'Virtual', list: virtualIfaces.value },
]).filter((f) => f.list.length > 0))

/** First advertised address — the Runner already sorts Manager-subnet IPs first. */
const primaryIp = computed(() => activeRunner.value?.system_info?.ip_addresses?.[0] ?? null)
const openFolds = ref<Record<IfaceFoldKey, boolean>>({ loopback: false, bridge: false, tunnel: false, virtual: false })
const copiedNetValue = ref<string | null>(null)

function toggleIfaceFold(key: IfaceFoldKey) {
  openFolds.value[key] = !openFolds.value[key]
}

async function copyNetValue(value: string) {
  const ok = await copyText(value)
  if (ok) {
    copiedNetValue.value = value
    setTimeout(() => {
      if (copiedNetValue.value === value) copiedNetValue.value = null
    }, 1500)
  }
}

const eventBadge = (t: string) => {
  const m: Record<string, string> = {
    created: 'bg-muted/40 text-muted-foreground',
    registered: 'bg-success/10 text-success',
    job_dispatched: 'bg-info/10 text-info',
    frozen: 'bg-info/10 text-info',
    unfrozen: 'bg-info/10 text-info',
    offline: 'bg-destructive/10 text-destructive',
  }
  return m[t] || 'bg-muted text-muted-foreground'
}
</script>

<template>
  <div class="space-y-6">
    <!-- The trail lives in the shell (above the tab bar); this row is just
         the page's description + primary action. -->
    <div class="flex flex-wrap items-center justify-between gap-3">
      <p class="type-meta">Registered runners and their current status.</p>
      <UiButton size="sm" @click="openCreate"><Plus class="h-4 w-4" /> New Runner</UiButton>
    </div>

    <!-- ── Runner sessions: web-editable lifecycle knobs (platform admin) ── -->
    <div v-if="auth.isPlatformAdmin" class="surface-card overflow-hidden">
      <!-- Collapsed by default: one header row with the live summary. -->
      <button
        type="button"
        class="flex w-full flex-wrap items-center gap-x-2.5 gap-y-1.5 px-4 py-3 text-left transition-colors hover:bg-muted/40"
        :aria-expanded="showRunnerSessions"
        @click="showRunnerSessions = !showRunnerSessions"
      >
        <span class="flex h-[30px] w-[30px] flex-none items-center justify-center rounded-lg bg-muted/40 text-muted-foreground">
          <Clock class="h-4 w-4" />
        </span>
        <h2 class="type-heading">Runner sessions</h2>
        <span class="mono-chip text-xs">{{ runnerSessionsSummary }}</span>
        <span
          v-if="runnerSessionsOverridden"
          class="inline-flex items-center rounded-lg bg-info/10 px-2 py-0.5 text-[11px] font-medium uppercase tracking-wide text-info dark:text-info"
          title="At least one value is a web override — the manager.toml default no longer applies"
        >Overridden</span>
        <ChevronRight
          class="ml-auto h-3.5 w-3.5 shrink-0 text-muted-foreground transition-transform"
          :class="showRunnerSessions && 'rotate-90'"
        />
      </button>
      <div v-show="showRunnerSessions" class="border-t border-border/40 px-4 pb-4 pt-3">
        <p class="type-heading-desc">
          Applies to runners enrolled here. Changing the token lifetime affects registrations
          afterwards — connected runners re-auth at the next 401 and keep working.
        </p>
        <div class="mt-3 grid gap-x-6 gap-y-3 sm:grid-cols-[minmax(0,1fr)_minmax(0,1fr)]">
          <div class="min-w-0">
            <label class="type-field-label" for="runner-token-ttl">Runner token lifetime (hours)</label>
            <input
              id="runner-token-ttl"
              v-model="runnerSettings['runner_register_token_ttl_hours']"
              type="number"
              min="1"
              max="720"
              class="field-input mt-2 w-36"
            />
            <p class="type-meta mt-1">1–720. Runners exchange their credential automatically at expiry — this sets the re-auth cadence, not uptime.</p>
          </div>
          <div class="min-w-0">
            <label class="type-field-label" for="runner-heartbeat-timeout">Offline threshold (seconds)</label>
            <input
              id="runner-heartbeat-timeout"
              v-model="runnerSettings['heartbeat_timeout_seconds']"
              type="number"
              min="30"
              max="86400"
              class="field-input mt-2 w-36"
            />
            <p class="type-meta mt-1">30–86400 (beats arrive every 30s). The sweep also fails a dead runner's running jobs as orphaned — a high value delays that, it never disables it.</p>
          </div>
          <div class="min-w-0 sm:col-span-2">
            <label class="type-field-label" for="runner-auto-approve">Standalone auto-approve</label>
            <input
              id="runner-auto-approve"
              v-model="runnerSettings['standalone_auto_approve']"
              type="text"
              placeholder="standalone-runner, lab-runner-01"
              class="field-input mt-2"
            />
            <p class="type-meta mt-1">Comma-separated runner names, read only in the standalone demo mode (docker quick-start). Newly added names get their runner rows immediately; removing a name never deletes an existing runner.</p>
          </div>
        </div>
        <p v-if="runnerSettingsError" class="notice-danger mt-3 px-3 py-2 text-xs text-destructive dark:text-destructive">
          {{ runnerSettingsError }}
        </p>
        <div class="mt-4 flex items-center gap-2 border-t border-border/40 pt-3">
          <UiButton size="sm" :loading="savingRunnerSettings" :disabled="!isRunnerSessionsDirty" @click="saveRunnerSessions">Save</UiButton>
          <UiButton size="sm" variant="ghost" :loading="savingRunnerSettings" :disabled="!isRunnerSessionsDirty" @click="resetRunnerSessions">Reset to manager.toml defaults</UiButton>
          <span class="ml-auto text-[11px] text-muted-foreground">Web overrides beat the manager.toml defaults · hot-effective</span>
        </div>
      </div>
    </div>

    <div v-if="runners.some((runner) => !runner.team_id)" role="note" class="notice-warning px-4 py-3 text-xs">
      <span class="font-semibold text-warning">Shared Runner trust boundary.</span>
      Shared Runners can execute jobs from every team. Use only for mutually trusted workloads; bind a Runner to a team to restrict Manager dispatch. Team binding does not sandbox jobs that share the same OS user or host.
    </div>

    <div class="surface-card overflow-hidden">
      <div v-if="loading" class="text-center py-12 text-muted-foreground text-sm">Loading…</div>

      <template v-else-if="runners.length > 0">
        <!-- Filter bar -->
        <div class="px-5 py-3 border-b border-border/40 flex items-center gap-3 flex-wrap">
          <input
            v-model="searchQuery"
            type="text"
            placeholder="Search runners…"
            class="w-full max-w-44 rounded-xl border border-border bg-background px-3 py-1.5 text-xs outline-hidden transition-colors focus-visible:border-foreground/35 focus-visible:ring-2 focus-visible:ring-ring/30"
          />
          <select v-model="filterStatus" class="field-select-sm">
            <option value="">All statuses</option>
            <option value="online">Online</option>
            <option value="offline">Offline</option>
            <option value="error">Error</option>
          </select>
          <select v-model="filterFrozen" class="field-select-sm">
            <option value="">All</option>
            <option value="frozen">Frozen</option>
            <option value="active">Active</option>
          </select>
          <span v-if="filteredRunners.length !== runners.length" class="text-xs text-muted-foreground ml-auto">
            {{ filteredRunners.length }} of {{ runners.length }}
          </span>
        </div>
        <div class="overflow-x-auto">
          <table class="data-table">
            <thead>
              <tr>
                <th class="">
                  <button type="button" class="inline-flex items-center gap-1 hover:text-foreground transition-colors" @click="toggleSort('name')">
                    Name
                    <span class="font-mono">{{ sortIndicator('name') }}</span>
                  </button>
                </th>
                <th class="">Team</th>
                <th class="">
                  <button type="button" class="inline-flex items-center gap-1 hover:text-foreground transition-colors" @click="toggleSort('hostname')">
                    Hostname
                    <span class="font-mono">{{ sortIndicator('hostname') }}</span>
                  </button>
                </th>
                <th class="">IP</th>
                <th class="">Labels</th>
                <th class="">Slots</th>
                <th class="">
                  <button type="button" class="inline-flex items-center gap-1 hover:text-foreground transition-colors" @click="toggleSort('status')">
                    Status
                    <span class="font-mono">{{ sortIndicator('status') }}</span>
                  </button>
                </th>
                <th class="">
                  <button type="button" class="inline-flex items-center gap-1 hover:text-foreground transition-colors" @click="toggleSort('version')">
                    Version
                    <span class="font-mono">{{ sortIndicator('version') }}</span>
                  </button>
                </th>
                <th class="">
                  <button type="button" class="inline-flex items-center gap-1 hover:text-foreground transition-colors" @click="toggleSort('last_seen')">
                    Last Seen
                    <span class="font-mono">{{ sortIndicator('last_seen') }}</span>
                  </button>
                </th>
                <th class="text-right w-20" />
              </tr>
            </thead>
            <tbody class="divide-y divide-border/20">
              <tr v-for="r in pagedRunners" :key="r.id" class="hover:bg-muted/40 transition-colors">
                <td class="whitespace-nowrap">
                  <div class="inline-flex items-center gap-1.5 max-w-full">
                    <button
                      type="button"
                      class="font-mono font-medium leading-snug text-primary hover:underline truncate max-w-full"
                      :title="`Open ${r.name}`"
                      @click="openDetail(r)"
                    >{{ r.name }}</button>
                    <button
                      type="button"
                      class="shrink-0 inline-flex h-6 w-6 items-center justify-center rounded-lg text-muted-foreground/70 hover:bg-muted/40 hover:text-foreground transition-colors"
                      title="Copy name"
                      @click="copyRunnerName(r, $event)"
                    >
                      <Check v-if="copiedNameId === r.id" class="h-3 w-3 text-success" />
                      <Copy v-else class="h-3 w-3" />
                    </button>
                    <span v-if="r.is_frozen" class="text-info font-normal">(frozen)</span>
                  </div>
                </td>
                <td class="">
                  <span v-if="r.team_id" class="text-foreground">{{ teams.find((team) => team.id === r.team_id)?.name || 'Bound team' }}</span>
                  <span v-else class="inline-flex items-center rounded-lg bg-warning/10 px-2 py-0.5 text-xs font-medium text-warning dark:text-warning">Shared</span>
                </td>
                <td class="font-mono text-muted-foreground">{{ r.system_info?.hostname || '—' }}</td>
                <td class="font-mono text-muted-foreground">{{ r.system_info?.ip_addresses?.[0] || '—' }}</td>
                <td class=""><span v-for="l in r.labels" :key="l" class="mono-chip mr-1">{{ l }}</span></td>
                <td class="font-mono tabular-nums text-muted-foreground">
                  {{ r.running_jobs ?? 0 }}/{{ r.max_concurrent_jobs ?? 1 }}
                </td>
                <td class=""><StatusBadge :status="r.status" /></td>
                <td class="font-mono text-muted-foreground">{{ r.version || '—' }}</td>
                <td class="text-muted-foreground">{{ r.last_seen || '—' }}</td>
                <td class="text-right">
                  <div class="flex items-center justify-end gap-1">
                    <UiButton variant="ghost" size="sm" @click="handleToggleFreeze(r)" :title="r.is_frozen ? 'Unfreeze' : 'Freeze'">
                      <Snowflake class="h-3.5 w-3.5" :class="r.is_frozen ? 'text-info' : 'text-muted-foreground'" />
                    </UiButton>
                    <UiButton variant="ghost" size="sm" @click="handleRestart(r)" title="Restart">
                      <RotateCcw class="h-3.5 w-3.5 text-muted-foreground" />
                    </UiButton>
                    <UiButton variant="ghost" size="sm" @click="handleReissueRegisterToken(r)" :disabled="reissuing" title="Reissue register token">
                      <KeyRound class="h-3.5 w-3.5 text-muted-foreground" />
                    </UiButton>
                    <UiButton variant="ghost" size="sm" @click="handleDeleteRunner(r)" title="Delete">
                      <Trash2 class="h-3.5 w-3.5 text-destructive" />
                    </UiButton>
                  </div>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
        <TablePagination v-model:page="runnerPage" v-model:pageSize="pageSize" :total="total" :page-count="pageCount" :range-label="rangeLabel" />
      </template>
      <div v-else class="flex flex-col items-center justify-center py-16 text-muted-foreground">
        <Server class="h-10 w-10 mb-3 text-muted-foreground/20" />
        <p class="text-sm">No runners registered yet</p>
        <p class="text-xs mt-1 text-muted-foreground/60">Register a runner with the token shown in the creation dialog.</p>
      </div>
    </div>

    <!-- ── Right-side detail drawer ── -->
    <Teleport to="body">
      <div
        v-show="drawerOpen"
        class="fixed inset-0 z-50 flex justify-end"
        :class="drawerOpen ? 'pointer-events-auto' : 'pointer-events-none'"
      >
        <div class="absolute inset-0 transition-all duration-300" :class="drawerOpen ? 'bg-black/40' : 'bg-transparent'" @click="closeDetail"></div>

        <div class="scrollbar-sidebar relative z-10 w-full max-w-lg h-full bg-background border-l border-border overflow-y-auto transition-transform duration-300" :class="drawerOpen ? 'translate-x-0' : 'translate-x-full'">
          <!-- Header -->
          <div class="sticky top-0 z-10 flex items-center justify-between border-b border-border bg-background px-6 py-4">
            <div class="flex items-center gap-3 min-w-0">
              <h2 class="text-base font-semibold tracking-tight truncate">{{ activeRunner?.name || 'Runner' }}</h2>
              <StatusBadge v-if="activeRunner" :status="activeRunner.status" />
            </div>
            <button class="inline-flex h-8 w-8 items-center justify-center rounded-xl text-muted-foreground hover:bg-muted/40 hover:text-foreground transition-colors shrink-0" @click="closeDetail">
              <X class="h-4 w-4" />
            </button>
          </div>

          <!-- Body -->
          <div class="px-6 py-5 space-y-5" v-if="activeRunner">
            <!-- Tabs: rendered even before the first heartbeat so Policy stays reachable -->
            <div class="flex gap-4 border-b border-border/40">
              <button
                class="-mb-px flex-1 border-b-2 border-transparent pb-2 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground"
                :class="detailTab === 'overview' ? 'border-foreground text-foreground font-semibold' : ''"
                @click="detailTab = 'overview'"
              >Overview</button>
              <button
                class="-mb-px flex-1 border-b-2 border-transparent pb-2 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground"
                :class="detailTab === 'policy' ? 'border-foreground text-foreground font-semibold' : ''"
                @click="detailTab = 'policy'"
              >Policy<span v-if="policyDirty()" class="ml-1 inline-block h-1.5 w-1.5 rounded-full bg-warning" title="Unsaved policy changes"></span></button>
              <button
                class="-mb-px flex-1 border-b-2 border-transparent pb-2 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground"
                :class="detailTab === 'network' ? 'border-foreground text-foreground font-semibold' : ''"
                @click="detailTab = 'network'"
              >Network</button>
              <button
                class="-mb-px flex-1 border-b-2 border-transparent pb-2 text-xs font-medium text-muted-foreground transition-colors hover:text-foreground"
                :class="detailTab === 'logs' ? 'border-foreground text-foreground font-semibold' : ''"
                @click="detailTab = 'logs'"
              >Log</button>
            </div>

            <!-- Overview tab: platform dossier + resources -->
            <div v-show="detailTab === 'overview'" class="space-y-3">
              <template v-if="hasInfo(activeRunner)">
                <div class="rounded-xl border border-border/40 bg-background px-3.5 py-3.5">
                  <div class="text-[11px] font-semibold text-muted-foreground uppercase tracking-wider">Platform</div>
                  <div class="text-base font-semibold tracking-tight leading-snug mt-2">{{ activeRunner.system_info!.os }}</div>
                  <div class="font-mono text-xs text-muted-foreground mt-1">{{ activeRunner.system_info!.hostname }}</div>
                  <div class="border-t border-border/40 my-3"></div>
                  <dl class="grid grid-cols-2 gap-x-5 gap-y-3">
                    <div>
                      <dt class="text-[11px] text-muted-foreground">Kernel</dt>
                      <dd class="font-mono text-xs mt-0.5 truncate">{{ activeRunner.system_info!.kernel_version }}</dd>
                    </div>
                    <div>
                      <dt class="text-[11px] text-muted-foreground">Cores</dt>
                      <dd class="font-mono text-xs mt-0.5">{{ activeRunner.system_info!.cpu_cores }} · {{ activeRunner.system_info!.cpu_arch }}</dd>
                    </div>
                    <div class="col-span-2">
                      <dt class="text-[11px] text-muted-foreground">CPU</dt>
                      <dd class="font-mono text-xs mt-0.5 truncate">{{ activeRunner.system_info!.cpu_model }}</dd>
                    </div>
                    <div>
                      <dt class="text-[11px] text-muted-foreground">Runner</dt>
                      <dd class="font-mono text-xs mt-0.5">v{{ activeRunner.system_info!.runner_version }}</dd>
                    </div>
                    <div>
                      <dt class="text-[11px] text-muted-foreground">Uptime</dt>
                      <dd class="font-mono text-xs mt-0.5">{{ fmtUptime(activeRunner.system_info!.uptime_seconds) }}</dd>
                    </div>
                    <div>
                      <dt class="text-[11px] text-muted-foreground">Swap</dt>
                      <dd class="font-mono text-xs mt-0.5">{{ swapLine }}</dd>
                    </div>
                    <div>
                      <dt class="text-[11px] text-muted-foreground">Clock skew</dt>
                      <dd class="font-mono text-xs mt-0.5" :class="clockChip ? clockChip.cls : ''" :title="clockChip?.title">
                        {{ clockChip ? `${clockChip.text} vs Manager` : '—' }}
                      </dd>
                    </div>
                  </dl>
                </div>

                <div class="rounded-xl border border-border/40 bg-background px-3.5 py-3.5">
                  <div class="flex items-center justify-between mb-3">
                    <span class="text-[11px] font-semibold text-muted-foreground uppercase tracking-wider">Resources</span>
                    <span
                      v-if="resourceHealth"
                      class="inline-flex items-center gap-1.5 text-[11px] font-medium"
                      :class="toneStatusClass[resourceHealth.tone]"
                    >
                      <span class="h-1.5 w-1.5 rounded-full" :class="toneDotClass[resourceHealth.tone]"></span>{{ resourceHealth.text }}
                    </span>
                  </div>
                  <div class="grid grid-cols-3 gap-4">
                    <div>
                      <div class="text-[11px] font-semibold text-muted-foreground uppercase tracking-wider">CPU</div>
                      <div class="text-lg font-semibold tabular-nums mt-1" :class="toneTextClass[cpuTone]">
                        {{ cpuUsage.toFixed(1) }}<span class="text-xs font-normal text-muted-foreground">%</span>
                      </div>
                      <div class="h-1 rounded-full bg-muted mt-1.5 overflow-hidden">
                        <div class="h-1 rounded-full transition-all" :class="toneBarClass[cpuTone]" :style="{ width: cpuUsage + '%' }"></div>
                      </div>
                      <div class="text-xs text-muted-foreground font-mono mt-1.5">{{ activeRunner.system_info!.cpu_cores }} cores</div>
                    </div>
                    <div>
                      <div class="text-[11px] font-semibold text-muted-foreground uppercase tracking-wider">Memory</div>
                      <div class="text-lg font-semibold tabular-nums mt-1" :class="toneTextClass[memTone]">
                        {{ memUsage.toFixed(1) }}<span class="text-xs font-normal text-muted-foreground">%</span>
                      </div>
                      <div class="h-1 rounded-full bg-muted mt-1.5 overflow-hidden">
                        <div class="h-1 rounded-full transition-all" :class="toneBarClass[memTone]" :style="{ width: memUsage + '%' }"></div>
                      </div>
                      <div class="text-xs text-muted-foreground font-mono mt-1.5">{{ memLine }}</div>
                    </div>
                    <div>
                      <div class="text-[11px] font-semibold text-muted-foreground uppercase tracking-wider">Disk</div>
                      <div class="text-lg font-semibold tabular-nums mt-1" :class="toneTextClass[diskTone]">
                        {{ diskUsage.toFixed(1) }}<span class="text-xs font-normal text-muted-foreground">%</span>
                      </div>
                      <div class="h-1 rounded-full bg-muted mt-1.5 overflow-hidden">
                        <div class="h-1 rounded-full transition-all" :class="toneBarClass[diskTone]" :style="{ width: diskUsage + '%' }"></div>
                      </div>
                      <div class="text-xs text-muted-foreground font-mono mt-1.5">{{ diskLine }}</div>
                    </div>
                  </div>
                </div>
              </template>
              <div v-else class="surface-inset px-4 py-6 text-center">
                <Monitor class="h-8 w-8 mx-auto text-muted-foreground/40 mb-3" />
                <p class="text-sm text-muted-foreground">Waiting for first heartbeat</p>
                <p class="text-xs text-muted-foreground/60 mt-1">System info will appear once the Runner reports in.</p>
              </div>
            </div>

            <!-- Policy tab: UI-managed runner policy -->
            <div v-show="detailTab === 'policy'" class="surface-inset px-3.5 py-3 space-y-3">
              <div class="text-[11px] font-semibold text-muted-foreground uppercase tracking-wider">Runner Policy</div>
              <div>
                <label class="type-field-label block mb-1">Team scope</label>
                <select v-model="editTeamId" class="field-select-sm w-full">
                  <option value="shared">Shared — all teams</option>
                  <option v-for="team in teams" :key="team.id" :value="team.id">{{ team.name }} ({{ team.slug }})</option>
                </select>
                <p v-if="editTeamId === 'shared'" class="mt-1 text-xs text-warning dark:text-warning">
                  Shared dispatch crosses teams; use only for mutually trusted workloads.
                </p>
                <p v-else class="mt-1 text-xs text-muted-foreground">
                  Only this team’s jobs are dispatched here. This does not isolate jobs sharing the Runner OS user.
                </p>
              </div>
              <div class="rounded-xl border border-border bg-background/70 p-3 space-y-2">
                <div class="flex items-center justify-between gap-2">
                  <div class="text-[11px] font-semibold text-muted-foreground uppercase tracking-wider">Sandbox environment checks</div>
                  <div class="flex shrink-0 items-center gap-2">
                    <UiButton
                      size="sm"
                      variant="ghost"
                      :loading="reprobeSaving"
                      :disabled="reprobePhase === 'queued' || reprobePhase === 'probing'"
                      :title="activeRunner?.status !== 'online'
                        ? 'The Runner is offline — the request is saved and runs on its first heartbeat after reconnecting'
                        : 'Ask the Runner to re-probe its sandbox backends now; fresh results usually land within 1–2 min'"
                      @click="handleReprobe"
                    ><RefreshCw class="h-4 w-4" /> Re-probe</UiButton>
                  </div>
                </div>
                <!-- re-probe lifecycle: vertical stepper sized for this drawer -->
                <div v-if="reprobePhase !== 'idle'" class="mb-2 space-y-1">
                  <div
                    class="flex items-center gap-2.5 rounded-xl bg-muted/40 px-3 py-2 text-[11px]"
                    :class="reprobePhase === 'probing' ? 'bg-info/10 text-info'
                      : reprobePhase === 'queued' ? 'bg-warning/10 text-warning'
                      : 'bg-success/10 text-success'"
                  >
                    <span
                      class="flex h-4 w-4 shrink-0 items-center justify-center rounded-lg text-white"
                      :class="reprobePhase === 'probing' ? 'bg-info' : reprobePhase === 'queued' ? 'bg-warning' : 'bg-success'"
                    >
                      <Check v-if="reprobePhase === 'done'" class="h-2.5 w-2.5" />
                      <LoaderCircle v-else class="h-2.5 w-2.5 animate-spin" />
                    </span>
                    <span class="min-w-0 flex-1 font-medium">
                      <template v-if="reprobePhase === 'queued'">Queued — waiting for the Runner's next heartbeat (≤30s)</template>
                      <template v-else-if="reprobePhase === 'probing'">Probing on the Runner — each tier starts a short-lived workload</template>
                      <template v-else>Done — results refreshed</template>
                    </span>
                  </div>
                  <!-- step 2: heartbeat pickup, only between request and fresh results -->
                  <div
                    v-if="reprobePhase !== 'done'"
                    class="ml-3 flex items-center gap-2.5 border-l border-dashed border-border pl-3 text-xs text-muted-foreground"
                  >
                    <span class="h-1.5 w-1.5 shrink-0 rounded-full" :class="activeRunner?.status !== 'online' ? 'bg-muted-foreground/40' : 'bg-success'" />
                    <span class="min-w-0 flex-1">{{ reprobeStep2Text }}</span>
                  </div>
                  <p v-if="reprobeTimedOut" class="ml-3 flex items-start gap-1.5 pl-3 text-xs text-warning">
                    <AlertTriangle class="mt-0.5 h-3 w-3 shrink-0" />
                    <span>Taking longer than expected — check the Runner's log (probes run create → exec → remove per tier), or request again.</span>
                  </p>
                </div>
                <div v-for="item in [
                  { key: 'container', label: 'L1 Container (hardened, host kernel)', support: containerSupport },
                  { key: 'sandbox', label: 'L2 Sandbox (userspace kernel, no KVM)', support: sandboxSupport },
                  { key: 'vm', label: 'L3 VM (Firecracker-compatible runtime, KVM)', support: vmSupport },
                ]" :key="item.key" class="flex items-start justify-between gap-3 text-[11px]">
                  <div class="min-w-0">
                    <div class="font-medium">
                      {{ item.label }} · {{ item.support.status }}<template v-if="item.support.status === 'supported' && tierRuntime(item.key as 'container' | 'sandbox' | 'vm')"> · {{ tierRuntime(item.key as 'container' | 'sandbox' | 'vm') }}</template>
                    </div>
                    <div v-if="item.support.status !== 'supported'" class="text-muted-foreground break-words">{{ item.support.reason }}</div>
                  </div>
                  <span class="shrink-0 text-muted-foreground">{{ formatCapabilityTime(item.support.checkedAt) }}</span>
                </div>
              </div>
              <div>
                <label class="type-field-label block mb-1">Job execution mode</label>
                <select v-model="editExecutionMode" class="field-select-sm w-full">
                  <option value="host">L0 Host — no per-job isolation (free, default)</option>
                  <option value="container" :disabled="!containerSupport.supported">L1 Container — hardened, shares host kernel (free)</option>
                  <option value="sandbox" :disabled="!sandboxSupport.supported">L2 Sandbox — userspace kernel, no KVM needed (low cost)</option>
                  <option value="vm" :disabled="!vmSupport.supported">L3 VM — hardware boundary, needs Linux + KVM (highest cost)</option>
                </select>
                <p v-if="!canSelectMode(editExecutionMode)" class="mt-1 text-xs text-warning dark:text-warning">
                  {{ modeBlockReason(editExecutionMode) }}
                </p>
                <p class="mt-1 text-xs text-muted-foreground">
                  Sandboxed modes support local shell steps only; SSH, per-step Docker and host-side config prep fail closed. The Runner probes each tier automatically — you choose the default tier here; the system never picks one for you.
                </p>
              </div>
              <div>
                <label class="type-field-label block mb-1">Labels</label>
                <input
                  v-model="editLabels"
                  type="text"
                  placeholder="linux-x64, prod"
                  class="w-full rounded-lg border border-border bg-input px-2.5 py-1.5 text-sm outline-hidden focus:border-ring/40 focus:ring-2 focus:ring-ring/15"
                />
                <p class="text-xs text-muted-foreground mt-1">Comma-separated. Used when matching pipeline <code class="font-mono">runner.labels</code>.</p>
              </div>
              <div class="flex items-center gap-2">
                <label class="type-field-label w-28 shrink-0">Max jobs</label>
                <input
                  v-model.number="editMaxConcurrent"
                  type="number"
                  min="1"
                  max="32"
                  class="w-24 rounded-lg border border-border bg-input px-2.5 py-1.5 text-sm outline-hidden focus:border-ring/40 focus:ring-2 focus:ring-ring/15"
                />
                <span class="text-[11px] text-muted-foreground tabular-nums">
                  running {{ activeRunner.running_jobs ?? 0 }} / max {{ activeRunner.max_concurrent_jobs ?? 1 }}
                </span>
              </div>
              <div v-if="activeRunner.host_id || activeRunner.sandbox_instance_id" class="text-[11px] text-muted-foreground">
                Execution host
                <code class="font-mono text-xs">{{ activeRunner.host_id || '—' }}</code> · sandboxd
                <code class="font-mono text-xs">{{ activeRunner.sandbox_instance_id || '—' }}</code>
                · claim order <span class="font-medium">{{ activeRunner.claim_strategy === 'fifo' ? 'fifo' : 'backfill' }}</span>
              </div>
              <label class="flex items-start gap-2 text-xs cursor-pointer">
                <input v-model="editCleanWorkspace" type="checkbox" class="rounded-sm border-border mt-0.5" />
                <span>
                  <span class="font-medium">Clean workspace after each job</span>
                  <span class="block text-muted-foreground mt-0.5 leading-relaxed">
                    Deletes the runner job directory (<code class="font-mono text-xs">workspace/&#123;job_id&#125;</code>).
                    Does <span class="font-medium text-foreground">not</span> control Docker containers —
                    <code class="font-mono text-xs">uses: docker</code> steps already use <code class="font-mono text-xs">--rm</code>
                    and remove the container when the step ends.
                  </span>
                </span>
              </label>
              <div class="pt-1 border-t border-border/40 space-y-2">
                <div class="text-[11px] font-semibold text-muted-foreground uppercase tracking-wider">Engines</div>
                <div class="grid grid-cols-2 gap-2">
                  <label class="flex items-center gap-2 text-xs cursor-pointer">
                    <input v-model="editShellEnabled" type="checkbox" class="rounded-sm border-border" /> Shell
                  </label>
                  <label class="flex items-center gap-2 text-xs cursor-pointer">
                    <input v-model="editSshEnabled" type="checkbox" class="rounded-sm border-border" /> SSH
                  </label>
                  <label class="flex items-start gap-2 text-xs cursor-pointer col-span-2">
                    <input v-model="editDockerEnabled" type="checkbox" class="rounded-sm border-border mt-0.5" />
                    <span>
                      Docker
                      <span class="block text-muted-foreground mt-0.5 leading-relaxed">
                        Allow <code class="font-mono text-xs">uses: docker</code>. Each step runs
                        <code class="font-mono text-xs">docker run --rm</code> — the container is removed automatically after the step.
                      </span>
                    </span>
                  </label>
                </div>
              </div>
              <div class="flex items-center gap-2">
                <label class="type-field-label w-28 shrink-0">SSH host key</label>
                <select
                  v-model="editSshHostKeyPolicy"
                  class="field-select-sm flex-1"
                >
                  <option value="insecure">insecure (accept any)</option>
                  <option value="known_hosts">known_hosts</option>
                </select>
              </div>
              <div class="flex items-center gap-2">
                <label class="type-field-label w-28 shrink-0">Claim order</label>
                <div class="flex-1">
                  <select
                    v-model="editClaimStrategy"
                    class="field-select-sm w-full"
                  >
                    <option value="backfill">backfill (skip jobs that do not fit)</option>
                    <option value="fifo">fifo (strict order within eligible set)</option>
                  </select>
                  <p class="mt-1 text-xs text-muted-foreground leading-relaxed">
                    Advanced — only matters when jobs wait for resource slots. With just the default
                    profile (one slot per job) both orders behave the same.
                  </p>
                </div>
              </div>
              <label class="flex items-start gap-2 text-xs cursor-pointer">
                <input v-model="editNetnsIsolation" type="checkbox" class="rounded-sm border-border mt-0.5" />
                <span>
                  Network namespace isolation (Linux)
                  <span class="block text-xs text-muted-foreground leading-relaxed mt-0.5">
                    Runs each shell step in a loopback-only network namespace — no DNS, no egress.
                    <strong class="text-destructive">Off by default</strong>: network-needing builds
                    fail by design. Requires root or CAP_SYS_ADMIN; ignored on non-Linux runners
                    (unsupported hosts show it unsupported in capabilities). SSH steps run on the
                    target host; Docker containers keep their own networking.
                  </span>
                </span>
              </label>
              <div class="flex justify-end pt-1">
                <UiButton
                  size="sm"
                  :disabled="savingPolicy || !policyDirty()"
                  @click="savePolicy"
                >{{ savingPolicy ? 'Saving…' : 'Save Policy' }}</UiButton>
              </div>
              <p class="text-xs text-muted-foreground">Label changes apply immediately for job matching. Engine / concurrency changes apply on the next runner heartbeat (~30s).</p>
            </div>

            <!-- Network tab: interfaces with bound IPs + MAC -->
            <div v-show="detailTab === 'network'" class="space-y-3">
              <div v-if="hasInfo(activeRunner)" class="rounded-xl border border-border/40 bg-background px-3.5 py-3.5">
                <div class="flex items-center justify-between">
                  <span class="text-[11px] font-semibold text-muted-foreground uppercase tracking-wider">Interfaces</span>
                  <span v-if="allIfaces.length" class="text-xs text-muted-foreground/70">
                    {{ physicalIfaces.length }} physical · {{ loopbackIfaces.length }} loopback · {{ bridgeIfaces.length }} bridge · {{ tunnelIfaces.length }} vpn · {{ virtualIfaces.length }} virtual
                  </span>
                </div>
                <div v-if="!physicalIfaces.length && !virtualIfaces.length" class="text-xs text-muted-foreground mt-2">No interfaces reported</div>

                <div
                  v-for="nic in physicalIfaces"
                  :key="nic.name"
                  class="py-2.5 border-b border-border/40 last:border-b-0"
                >
                  <div class="flex items-center gap-2">
                    <span class="text-sm font-semibold">{{ nic.name }}</span>
                    <span
                      v-if="primaryIp && nic.ips.includes(primaryIp)"
                      class="inline-flex items-center rounded-lg bg-info/10 px-1.5 py-0.5 text-xs font-medium text-info dark:text-info"
                      title="Primary address — same subnet as the Manager"
                    >to Manager</span>
                  </div>
                  <div v-if="!nic.ips.length" class="text-xs text-muted-foreground mt-1">No addresses</div>
                  <div v-for="ip in nic.ips" :key="ip" class="flex items-center justify-between gap-2 mt-1.5">
                    <span class="font-mono text-xs">{{ ip }}</span>
                    <button type="button" class="text-muted-foreground/60 hover:text-foreground transition-colors" :title="`Copy ${ip}`" @click="copyNetValue(ip)">
                      <Check v-if="copiedNetValue === ip" class="h-3 w-3 text-success" />
                      <Copy v-else class="h-3 w-3" />
                    </button>
                  </div>
                  <div v-if="nic.mac" class="flex items-center justify-between gap-2 mt-2">
                    <span class="text-[11px] text-muted-foreground">MAC <span class="font-mono text-xs">{{ nic.mac }}</span></span>
                    <button type="button" class="text-muted-foreground/60 hover:text-foreground transition-colors" title="Copy MAC" @click="copyNetValue(nic.mac)">
                      <Check v-if="copiedNetValue === nic.mac" class="h-3 w-3 text-success" />
                      <Copy v-else class="h-3 w-3" />
                    </button>
                  </div>
                </div>

                <div
                  v-if="ifaceFolds.length"
                  class="divide-y divide-border/30"
                  :class="physicalIfaces.length ? 'border-t border-border/40' : ''"
                >
                  <div v-for="fold in ifaceFolds" :key="fold.key" class="py-1">
                    <button
                      type="button"
                      class="flex items-center gap-1.5 text-xs font-medium text-muted-foreground hover:text-foreground transition-colors py-2"
                      @click="toggleIfaceFold(fold.key)"
                    >
                      <ChevronRight class="h-3 w-3 transition-transform" :class="openFolds[fold.key] ? 'rotate-90' : ''" />
                      {{ fold.label }} ({{ fold.list.length }})
                    </button>
                    <div v-show="openFolds[fold.key]" class="space-y-1.5 pb-1">
                      <div v-for="nic in fold.list" :key="nic.name" class="min-w-0">
                        <div class="text-xs font-medium text-muted-foreground">{{ nic.name }}</div>
                        <div class="font-mono text-[11px] text-muted-foreground/70 truncate">
                          {{ nic.ips.join(', ') || 'no address' }}<template v-if="nic.mac && nic.mac !== '00:00:00:00:00:00'"> · {{ nic.mac }}</template>
                        </div>
                      </div>
                    </div>
                  </div>
                </div>
              </div>
              <p v-else class="text-xs text-muted-foreground px-1">Waiting for the first heartbeat — network info appears once the Runner reports in.</p>
            </div>

            <!-- Log tab -->
            <div v-show="detailTab === 'logs'" class="space-y-2">
              <div v-if="eventsLoading" class="text-center py-8 text-xs text-muted-foreground">Loading…</div>
              <div v-else-if="runnerEvents.length === 0" class="rounded-xl border border-border/40 bg-background px-4 py-8 text-center">
                <ScrollText class="h-8 w-8 mx-auto text-muted-foreground/30 mb-3" />
                <p class="text-sm text-muted-foreground">No events recorded yet</p>
                <p class="text-xs text-muted-foreground/60 mt-1">Events appear when the runner registers, claims jobs, or changes state.</p>
              </div>
              <div v-else class="space-y-1.5">
                <div
                  v-for="ev in runnerEvents"
                  :key="ev.id"
                  class="rounded-lg border border-border/40 bg-background px-3.5 py-2.5 flex items-start gap-3"
                >
                  <span
                    class="inline-flex items-center rounded-lg px-2 py-0.5 text-[11px] font-semibold uppercase tracking-wide mt-0.5 shrink-0"
                    :class="eventBadge(ev.event_type)"
                  >{{ ev.event_type }}</span>
                  <div class="min-w-0 flex-1">
                    <p class="text-xs text-foreground leading-snug">{{ ev.message }}</p>
                    <p class="text-xs text-muted-foreground mt-1 font-mono">{{ formatLocalDateTime(ev.created_at) }}</p>
                  </div>
                </div>
                <!-- Pagination -->
                <div v-if="eventsTotalPages > 1" class="flex items-center justify-center gap-1 pt-2 pb-1">
                  <button
                    class="px-2 py-1 rounded-sm text-xs transition-colors"
                    :class="eventsPage === 1 ? 'text-muted-foreground/40 cursor-default' : 'text-muted-foreground hover:bg-muted/40 hover:text-foreground'"
                    :disabled="eventsPage === 1"
                    @click="eventsGo(eventsPage - 1)"
                  >Prev</button>
                  <button
                    v-for="p in Math.min(eventsTotalPages, 5)"
                    :key="'ep-'+p"
                    class="w-6 h-6 rounded-sm text-xs tabular-nums transition-colors"
                    :class="p === eventsPage ? 'bg-primary text-primary-foreground font-semibold' : 'text-muted-foreground hover:bg-muted/40 hover:text-foreground'"
                    @click="eventsGo(p)"
                  >{{ p }}</button>
                  <button
                    class="px-2 py-1 rounded-sm text-xs transition-colors"
                    :class="eventsPage === eventsTotalPages ? 'text-muted-foreground/40 cursor-default' : 'text-muted-foreground hover:bg-muted/40 hover:text-foreground'"
                    :disabled="eventsPage === eventsTotalPages"
                    @click="eventsGo(eventsPage + 1)"
                  >Next</button>
                </div>
              </div>
            </div>

          </div>
        </div>
      </div>
    </Teleport>

    <!-- ── Reissued register token dialog ── -->
    <Teleport to="body">
      <div v-if="reissuedToken" class="fixed inset-0 z-60 flex items-start justify-center overflow-y-auto bg-black/40 py-8" @click.self="closeReissuedToken">
        <div class="surface-modal w-full max-w-md p-6 space-y-4">
          <div class="flex items-center justify-between">
            <h2 class="text-base font-semibold tracking-tight">Register token reissued</h2>
            <button type="button" class="inline-flex h-8 w-8 items-center justify-center rounded-xl text-muted-foreground hover:bg-muted/40 hover:text-foreground" @click="closeReissuedToken"><X class="h-4 w-4" /></button>
          </div>
          <p class="text-sm text-muted-foreground">New token for <span class="font-medium text-foreground">{{ reissuedRunnerName }}</span>. It is shown only now; copy it before closing.</p>
          <div class="rounded-xl bg-muted px-4 py-3">
            <p class="type-eyebrow mb-1.5">Register Token</p>
            <p class="font-mono text-sm break-all text-foreground select-all">{{ reissuedToken }}</p>
          </div>
          <p class="type-meta leading-relaxed">Replace the effective <code class="font-mono bg-muted px-1 rounded-sm">register_token</code> in <code class="font-mono bg-muted px-1 rounded-sm">conf/runner.toml</code> (or <code class="font-mono bg-muted px-1 rounded-sm">BUZ_REGISTER_TOKEN</code>) and restart the Runner. This revokes the previous token.</p>
          <code class="block font-mono text-xs bg-muted px-2 py-2 rounded-sm break-all select-all">{{ reissuedTokenTomlLine }}</code>
          <div class="flex justify-end gap-2">
            <UiButton variant="outline" @click="copyReissuedToken">
              <Copy v-if="!reissuedCopied" class="h-4 w-4" />
              <Check v-else class="h-4 w-4" />
              {{ reissuedCopied ? 'Copied' : 'Copy TOML line' }}
            </UiButton>
            <UiButton @click="closeReissuedToken">Done</UiButton>
          </div>
        </div>
      </div>
    </Teleport>

    <!-- ── Create dialog ── -->
    <Teleport to="body">
      <div v-if="showCreate" class="fixed inset-0 z-50 flex items-start justify-center overflow-y-auto py-8" @click.self="showCreate = false">
        <div class="surface-modal w-full max-w-md p-6 space-y-5">
          <div class="flex items-center justify-between">
            <h2 class="text-base font-semibold tracking-tight">New Runner</h2>
            <button type="button" class="inline-flex h-8 w-8 items-center justify-center rounded-xl text-muted-foreground hover:bg-muted/40 hover:text-foreground" @click="showCreate = false"><X class="h-4 w-4" /></button>
          </div>

          <template v-if="!createdToken">
            <div class="space-y-4">
              <div>
                <label class="type-field-label block mb-1.5">Name <span class="text-destructive">*</span></label>
                <input v-model="newName" type="text" placeholder="e.g. prod-runner-01" class="w-full rounded-xl border border-border bg-input px-3 py-2 text-sm outline-hidden transition-colors focus:border-ring/40 focus:ring-2 focus:ring-ring/15" @keyup.enter="handleCreate" />
              </div>
              <div>
                <label class="type-field-label block mb-1.5">Team / isolation scope <span class="text-destructive">*</span></label>
                <select v-model="newTeamId" class="field-select w-full">
                  <option disabled value="">Choose a team or Shared</option>
                  <option value="shared">Shared — jobs from all teams</option>
                  <option v-for="team in teams" :key="team.id" :value="team.id">{{ team.name }} ({{ team.slug }})</option>
                </select>
                <p v-if="newTeamId === 'shared'" class="mt-1.5 text-[11px] text-warning dark:text-warning">
                  Shared Runners may execute any team’s job. Use only when those teams belong to the same trust domain.
                </p>
                <p v-else class="mt-1.5 text-[11px] text-muted-foreground">
                  Dispatch is limited to this team; jobs still share the Runner OS user and are not sandboxed from one another.
                </p>
              </div>
              <div>
                <label class="type-field-label block mb-1.5">Job execution mode</label>
                <select v-model="newExecutionMode" disabled class="field-select w-full">
                  <option value="host">Host (initial mode)</option>
                </select>
                <p class="mt-1.5 text-[11px] text-muted-foreground">
                  New Runners start in Host mode. Register the Runner and wait for its first sandbox environment check; supported tiers (Container / Sandbox / VM) can then be selected in its details.
                </p>
              </div>
              <div>
                <label class="type-field-label block mb-1.5">Labels</label>
                <input v-model="newLabels" type="text" placeholder="linux-x64, prod" class="w-full rounded-xl border border-border bg-input px-3 py-2 text-sm outline-hidden transition-colors focus:border-ring/40 focus:ring-2 focus:ring-ring/15" @keyup.enter="handleCreate" />
                <p class="text-[11px] text-muted-foreground mt-1">Configured in UI only (not in runner.toml). Match pipeline runner.labels.</p>
              </div>
              <div>
                <label class="type-field-label block mb-1.5">Max concurrent jobs</label>
                <input
                  v-model.number="newMaxConcurrent"
                  type="number"
                  min="1"
                  max="32"
                  class="w-full rounded-xl border border-border bg-input px-3 py-2 text-sm outline-hidden transition-colors focus:border-ring/40 focus:ring-2 focus:ring-ring/15"
                />
                <p class="text-[11px] text-muted-foreground mt-1">How many jobs this runner may run in parallel (1–32). Default 1.</p>
              </div>
              <div class="space-y-2 surface-inset px-3 py-3">
                <div class="text-[11px] font-semibold text-muted-foreground uppercase tracking-wider">Policy</div>
                <label class="flex items-start gap-2 text-xs cursor-pointer">
                  <input v-model="newCleanWorkspace" type="checkbox" class="rounded-sm border-border mt-0.5" />
                  <span>
                    <span class="font-medium">Clean workspace after each job</span>
                    <span class="block text-muted-foreground mt-0.5 leading-relaxed">
                      Wipes the job workspace directory. Docker containers from
                      <code class="font-mono text-xs">uses: docker</code> already use
                      <code class="font-mono text-xs">--rm</code> and are removed after each step.
                    </span>
                  </span>
                </label>
                <div class="grid grid-cols-2 gap-2 pt-1">
                  <label class="flex items-center gap-2 text-xs cursor-pointer">
                    <input v-model="newShellEnabled" type="checkbox" class="rounded-sm border-border" /> Shell
                  </label>
                  <label class="flex items-center gap-2 text-xs cursor-pointer">
                    <input v-model="newSshEnabled" type="checkbox" class="rounded-sm border-border" /> SSH
                  </label>
                  <label class="flex items-start gap-2 text-xs cursor-pointer col-span-2">
                    <input v-model="newDockerEnabled" type="checkbox" class="rounded-sm border-border mt-0.5" />
                    <span>
                      Docker
                      <span class="block text-muted-foreground mt-0.5">
                        <code class="font-mono text-xs">docker run --rm</code> — container removed when the step ends.
                      </span>
                    </span>
                  </label>
                </div>
                <div>
                  <label class="type-field-label block mb-1.5 mt-1">SSH host key policy</label>
                  <select
                    v-model="newSshHostKeyPolicy"
                    class="field-select w-full"
                  >
                    <option value="insecure">insecure (accept any)</option>
                    <option value="known_hosts">known_hosts</option>
                  </select>
                </div>
              </div>
            </div>
            <div class="flex justify-end gap-2 pt-1">
              <UiButton variant="outline" @click="showCreate = false">Cancel</UiButton>
              <UiButton :disabled="creating || !newName.trim() || !newTeamId" @click="handleCreate">{{ creating ? 'Creating...' : 'Create Runner' }}</UiButton>
            </div>
          </template>

          <template v-else>
            <div class="space-y-4">
              <div class="rounded-xl bg-muted px-4 py-3">
                <p class="type-eyebrow mb-1.5">Registration Token</p>
                <p class="font-mono text-sm break-all text-foreground">{{ createdToken }}</p>
              </div>
              <p class="type-meta leading-relaxed">
                Paste this line into your Runner's <code class="font-mono bg-muted px-1 rounded-sm">conf/runner.toml</code>:
                <code class="block mt-1.5 font-mono bg-muted px-1 rounded-sm break-all select-all">{{ registerTokenTomlLine }}</code>
              </p>
              <div class="flex gap-2">
                <UiButton variant="outline" class="flex-1" @click="copyToken">
                  <Copy v-if="!copied" class="h-4 w-4" />
                  <Check v-else class="h-4 w-4" />
                  {{ copied ? 'Copied' : 'Copy toml line' }}
                </UiButton>
                <UiButton variant="outline" @click="showCreate = false">Done</UiButton>
              </div>
            </div>
          </template>
        </div>
      </div>
    </Teleport>
  </div>
</template>
