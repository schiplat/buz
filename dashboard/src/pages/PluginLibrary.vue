<script setup lang="ts">
import { computed } from 'vue'
import { RouterView, useRoute, useRouter } from 'vue-router'
import { Package, CloudDownload } from '@lucide/vue'
import SectionTabs from '@/components/ui/SectionTabs.vue'
import PageHeader from '@/components/ui/PageHeader.vue'

const route = useRoute()
const router = useRouter()

const activeTab = computed(() => {
  if (route.name === 'plugin-sources') return 'plugin-sources'
  return 'plugin-pool'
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
      aria-label="Plugin library sections"
      :model-value="activeTab"
      :tabs="[
        { key: 'plugin-pool', label: 'Plugins', icon: Package },
        { key: 'plugin-sources', label: 'Sources & Settings', icon: CloudDownload },
      ]"
      @update:model-value="go"
    />
    <RouterView />
  </div>
</template>
