<script setup lang="ts">
import { computed } from 'vue'
import { RouterView, useRoute, useRouter } from 'vue-router'
import { Monitor, Boxes } from '@lucide/vue'
import SectionTabs from '@/components/ui/SectionTabs.vue'
import PageHeader from '@/components/ui/PageHeader.vue'

const route = useRoute()
const router = useRouter()

type Tab = 'runners' | 'sandbox-hosts'

const activeTab = computed<Tab>(() => {
  if (route.name === 'sandbox-hosts') return 'sandbox-hosts'
  return 'runners'
})

function go(tab: string) {
  if (activeTab.value === tab) return
  // Runners content lives at /runners/list — never fall back to the bare
  // /runners path, which only redirects.
  void router.push({ name: tab === 'runners' ? 'runners-list' : (tab as Tab) })
}
</script>

<template>
  <div class="flex flex-col gap-5">
    <!-- The trail (section › active tab's page name) sits ABOVE the tabs —
         the page header leads, the section tabs navigate under it. -->
    <PageHeader />
    <!-- Section navigation (shared component): the domain switch between the
         two sibling pages. The Sandbox hosts page keeps its own numbered
         setup tabs one level down — this bar never duplicates them. -->
    <SectionTabs
      aria-label="Runner sections"
      :model-value="activeTab"
      :tabs="[
        { key: 'runners', label: 'Runners', icon: Monitor },
        { key: 'sandbox-hosts', label: 'Sandbox hosts', icon: Boxes },
      ]"
      @update:model-value="go"
    />

    <RouterView />
  </div>
</template>
