<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { Lock, RotateCw, ShieldCheck, TriangleAlert } from '@lucide/vue'
import PageHeader from '@/components/ui/PageHeader.vue'
import UiButton from '@/components/ui/UiButton.vue'
import { useAppDialog } from '@/composables/useAppDialog'
import {
  CRYPTO_LABELS,
  cryptoApi,
  type CryptoAlgorithm,
  type CryptoStatus,
  type MigrationReport,
} from '@/api/crypto'

// Encryption at rest. The dashboard manages *data keys* only: which cipher
// they use and when they are replaced. The master key lives in the config
// file and never crosses this API — the page just says whether one is set.
const dialog = useAppDialog()

const status = ref<CryptoStatus | null>(null)
const loadError = ref('')
const busy = ref<'migrate' | 'rotate' | ''>('')
const notice = ref<{ tone: 'success' | 'danger'; text: string } | null>(null)
const lastReport = ref<MigrationReport | null>(null)

async function load() {
  loadError.value = ''
  try {
    status.value = await cryptoApi.getStatus()
  } catch (e) {
    loadError.value = e instanceof Error ? e.message : String(e)
  }
}

onMounted(load)

const currentLabel = computed(() =>
  status.value ? CRYPTO_LABELS[status.value.algorithm] : '',
)
/** The one button the current cipher does not cover. */
const target = computed<CryptoAlgorithm>(() =>
  status.value?.algorithm === 'sm4-gcm' ? 'aes-256-gcm' : 'sm4-gcm',
)
const targetLabel = computed(() => CRYPTO_LABELS[target.value])
const masterKeyConfigured = computed(() => status.value?.kek_source === 'master_key')
const unreadable = computed(() => status.value?.unreadable ?? { total: 0, surfaces: [], trigger_param_jobs: 0 })
const hasUnreadable = computed(() => unreadable.value.total > 0)

function describe(report: MigrationReport): string {
  const parts = [`re-sealed ${report.resealed} value(s) under ${CRYPTO_LABELS[report.to_algorithm]}`]
  if (report.skipped_legacy > 0) parts.push(`${report.skipped_legacy} pre-envelope value(s) left in place`)
  return parts.join(', ')
}

async function migrate() {
  const ok = await dialog.confirm(
    `Switch every stored value to ${targetLabel.value}? A new data key is generated and all ` +
      'secrets, credentials and tokens are re-sealed in one transaction. Nothing is written if ' +
      'any value fails to re-open. Pre-envelope data is left for the migration script.',
    { confirmLabel: `Switch to ${targetLabel.value}` },
  )
  if (!ok) return
  busy.value = 'migrate'
  notice.value = null
  try {
    const report = await cryptoApi.migrate(target.value)
    lastReport.value = report
    notice.value = { tone: 'success', text: `Done: ${describe(report)}.` }
  } catch (e) {
    notice.value = { tone: 'danger', text: `Switch failed: ${e instanceof Error ? e.message : String(e)}` }
  } finally {
    busy.value = ''
    await load()
  }
}

async function rotate() {
  const ok = await dialog.confirm(
    'Generate a new data key of the current cipher and re-seal every stored value under it? ' +
      'The previous key stays on record so values sealed during the switch still open.',
    { confirmLabel: 'Rotate key' },
  )
  if (!ok) return
  busy.value = 'rotate'
  notice.value = null
  try {
    const report = await cryptoApi.rotate()
    lastReport.value = report
    notice.value = { tone: 'success', text: `Done: ${describe(report)}.` }
  } catch (e) {
    notice.value = { tone: 'danger', text: `Rotation failed: ${e instanceof Error ? e.message : String(e)}` }
  } finally {
    busy.value = ''
    await load()
  }
}
</script>

<template>
  <div class="space-y-6">
    <PageHeader
      title="Encryption"
      description="How secrets, credentials and tokens are encrypted at rest. Data keys are managed here; the master key stays in the config file."
    />

    <p
      v-if="notice"
      :class="notice.tone === 'success' ? 'notice-success' : 'notice-danger'"
      class="text-sm"
      role="status"
      data-testid="crypto-notice"
    >
      {{ notice.text }}
    </p>
    <p v-if="loadError" class="notice-danger text-sm" role="alert" data-testid="crypto-load-error">
      Could not read the encryption status: {{ loadError }}
    </p>

    <section class="surface-card p-6" data-testid="crypto-current">
      <div class="flex items-center gap-3">
        <span class="flex h-8 w-8 flex-none items-center justify-center rounded-lg bg-muted/40 text-muted-foreground">
          <Lock class="h-4 w-4" />
        </span>
        <div class="min-w-0 flex-1">
          <h2>At-rest cipher</h2>
          <p v-if="status" class="type-meta" data-testid="crypto-algorithm">
            <span class="font-medium text-foreground">{{ currentLabel }}</span>
            · data key <code class="mono-chip text-xs">{{ status.active_key_id }}</code>
          </p>
          <p v-else class="type-meta">Loading…</p>
        </div>
      </div>

      <p
        v-if="status"
        :class="masterKeyConfigured ? 'text-muted-foreground' : 'text-warning'"
        class="mt-4 text-sm"
        data-testid="crypto-kek-source"
      >
        <template v-if="masterKeyConfigured">
          Master key: configured (<code class="mono-chip text-xs">[crypto] master_key</code>). It only wraps data keys and is never shown here.
        </template>
        <template v-else>
          No master key configured — data keys are wrapped with a key derived from
          <code class="mono-chip text-xs">jwt_secret</code>. Set
          <code class="mono-chip text-xs">[crypto] master_key</code> (or
          <code class="mono-chip text-xs">BUZ_MASTER_KEY</code>) to decouple the two; existing keys are re-wrapped automatically on the next start.
        </template>
      </p>

      <div class="mt-5 flex flex-wrap gap-2">
        <UiButton :disabled="!status || busy !== ''" data-testid="crypto-migrate" @click="migrate">
          <ShieldCheck class="mr-1 h-4 w-4" />
          {{ busy === 'migrate' ? 'Switching…' : `Switch to ${targetLabel}` }}
        </UiButton>
        <UiButton variant="outline" :disabled="!status || busy !== ''" data-testid="crypto-rotate" @click="rotate">
          <RotateCw class="mr-1 h-4 w-4" />
          {{ busy === 'rotate' ? 'Rotating…' : 'Rotate data key' }}
        </UiButton>
      </div>
      <p class="type-meta mt-3">
        Both operations re-seal every stored value in one transaction and verify each value before
        committing; retired keys stay on record. A snapshot of the SQLite database is taken first.
      </p>
    </section>

    <section class="surface-card p-6" data-testid="crypto-unreadable">
      <div class="flex items-center gap-3">
        <span
          :class="hasUnreadable ? 'bg-warning/15 text-warning' : 'bg-muted/40 text-muted-foreground'"
          class="flex h-8 w-8 flex-none items-center justify-center rounded-lg"
        >
          <TriangleAlert class="h-4 w-4" />
        </span>
        <div class="min-w-0">
          <h2>Pre-envelope data</h2>
          <p class="type-meta">Values stored before the current format; they are not loaded by this version.</p>
        </div>
      </div>

      <template v-if="hasUnreadable">
        <p class="mt-4 text-sm text-warning" data-testid="crypto-unreadable-total">
          {{ unreadable.total }} value(s) are not loaded. Secrets, host credentials and tokens among
          them fail with a clear error wherever they are used; a job that references one of them is
          failed at dispatch with the reason in its log instead of running without it.
        </p>
        <ul class="mt-2 space-y-1 text-sm">
          <li v-for="s in unreadable.surfaces" :key="s.surface" class="flex gap-2">
            <code class="mono-chip text-xs">{{ s.surface }}</code>
            <span class="text-muted-foreground">{{ s.rows }} value(s)</span>
          </li>
          <li v-if="unreadable.trigger_param_jobs > 0" class="flex gap-2">
            <code class="mono-chip text-xs">jobs.trigger_params</code>
            <span class="text-muted-foreground">{{ unreadable.trigger_param_jobs }} job(s)</span>
          </li>
        </ul>
        <p class="type-meta mt-3">
          Fix: stop the Manager and run
          <code class="mono-chip text-xs">scripts/legacy/migrate-crypto-v2.py</code> against the
          database (see the encryption-at-rest guide). It converts these values in place.
        </p>
      </template>
      <p v-else class="mt-4 text-sm text-muted-foreground" data-testid="crypto-unreadable-none">
        None — every stored value is in the current format.
      </p>
    </section>

    <section v-if="lastReport" class="surface-card p-6" data-testid="crypto-last-report">
      <h2>Last operation</h2>
      <p class="type-meta mt-1">
        <code class="mono-chip text-xs">{{ lastReport.from_key_id }}</code>
        <span class="text-muted-foreground">→</span>
        <code class="mono-chip text-xs">{{ lastReport.to_key_id }}</code>
        · {{ CRYPTO_LABELS[lastReport.to_algorithm] }}
        <template v-if="lastReport.snapshot">
          · snapshot <code class="mono-chip text-xs">{{ lastReport.snapshot }}</code>
        </template>
      </p>
      <ul class="mt-2 space-y-1 text-sm">
        <li v-for="s in lastReport.surfaces" :key="s.surface" class="flex gap-2">
          <code class="mono-chip text-xs">{{ s.surface }}</code>
          <span class="text-muted-foreground">{{ s.resealed }} re-sealed</span>
        </li>
      </ul>
    </section>

    <section v-if="status && status.keys.length" class="surface-card p-6" data-testid="crypto-keys">
      <h2>Data keys</h2>
      <table class="mt-3 w-full text-sm">
        <thead>
          <tr class="text-left text-muted-foreground">
            <th class="py-1 font-medium">Key</th>
            <th class="py-1 font-medium">Cipher</th>
            <th class="py-1 font-medium">Status</th>
            <th class="py-1 font-medium">Created</th>
            <th class="py-1 font-medium">Retired</th>
          </tr>
        </thead>
        <tbody>
          <tr v-for="key in status.keys" :key="key.id">
            <td class="py-1"><code class="mono-chip text-xs">{{ key.id }}</code></td>
            <td class="py-1">{{ CRYPTO_LABELS[key.algorithm as CryptoAlgorithm] ?? key.algorithm }}</td>
            <td class="py-1">
              <span :class="key.status === 'active' ? 'chip-success' : 'chip-neutral'">{{ key.status }}</span>
            </td>
            <td class="py-1 text-muted-foreground">{{ key.created_at }}</td>
            <td class="py-1 text-muted-foreground">{{ key.retired_at ?? '—' }}</td>
          </tr>
        </tbody>
      </table>
    </section>
  </div>
</template>
