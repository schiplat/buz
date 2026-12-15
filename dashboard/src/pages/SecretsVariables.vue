<script setup lang="ts">
import { computed } from 'vue'
import { RouterView, useRoute, useRouter } from 'vue-router'
import { KeyRound, SlidersHorizontal, GitBranch } from '@lucide/vue'
import SectionTabs from '@/components/ui/SectionTabs.vue'
import PageHeader from '@/components/ui/PageHeader.vue'
import { useAuthStore } from '@/stores/auth'

const route = useRoute()
const router = useRouter()
const auth = useAuthStore()

const activeTab = computed(() => {
  if (route.name === 'variables') return 'variables'
  if (route.name === 'github-sync') return 'github-sync'
  return 'secrets'
})

// GitHub Sync is platform-admin only — the segment disappears for everyone else.
const tabs = computed(() => {
  const all = [
    { key: 'secrets', label: 'Secrets', icon: KeyRound },
    { key: 'variables', label: 'Variables', icon: SlidersHorizontal },
    { key: 'github-sync', label: 'GitHub Sync', icon: GitBranch },
  ]
  return auth.isPlatformAdmin ? all : all.slice(0, 2)
})

function go(key: string) {
  if (activeTab.value === key) return
  void router.push({ name: key })
}
</script>

<template>
  <div class="flex flex-col gap-5">
    <!-- The trail (section › active tab's page name) sits ABOVE the tabs —
         the page header leads, the section tabs navigate under it. -->
    <PageHeader />
    <SectionTabs
      aria-label="Secrets and variables sections"
      :model-value="activeTab"
      :tabs="tabs"
      @update:model-value="go"
    />
    <RouterView />
  </div>
</template>
