<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { RouterLink } from 'vue-router'
import { TriangleAlert } from '@lucide/vue'
import { cryptoApi, type UnreadableReport } from '@/api/crypto'
import { useAuthStore } from '@/stores/auth'

// Admin-only: pre-envelope values this build does not load. One status call
// when the shell mounts; silent when there is nothing to migrate, when the
// caller is not a platform admin, or when the probe fails (never nag on an
// unknown posture).
const auth = useAuthStore()
const unreadable = ref<UnreadableReport | null>(null)
const dismissed = ref(false)

onMounted(async () => {
  if (!auth.isPlatformAdmin) return
  try {
    unreadable.value = (await cryptoApi.getStatus()).unreadable
  } catch {
    unreadable.value = null
  }
})

const show = computed(() => !dismissed.value && (unreadable.value?.total ?? 0) > 0)
const total = computed(() => unreadable.value?.total ?? 0)
</script>

<template>
  <div
    v-if="show"
    role="status"
    data-testid="crypto-legacy-banner"
    class="mb-4 flex items-start gap-3 rounded-xl bg-warning/10 px-4 py-3 text-sm text-warning"
  >
    <TriangleAlert class="mt-0.5 h-4 w-4 flex-none" aria-hidden="true" />
    <div class="min-w-0 flex-1">
      <p class="font-medium">
        {{ total }} encrypted value(s) are in a format this version does not load
      </p>
      <p class="mt-0.5 wrap-break-word text-muted-foreground">
        Secrets, host credentials or tokens among them stay unusable until migrated. See what is
        affected and how to migrate under
        <RouterLink to="/settings/encryption" class="font-medium underline underline-offset-2">
          Access → Encryption</RouterLink>.
      </p>
    </div>
    <button
      type="button"
      class="shrink-0 rounded-xl border border-border px-2 py-1 text-xs hover:bg-muted/40"
      aria-label="Dismiss encryption notice"
      @click="dismissed = true"
    >
      Dismiss
    </button>
  </div>
</template>
