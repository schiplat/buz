<script setup lang="ts">
import { ChevronRight } from '@lucide/vue'
import { computed } from 'vue'
import { RouterLink, useRoute } from 'vue-router'
import { sidebarSectionFor } from '@/components/layout/navEntries'
import { useUiStore } from '@/stores/ui'

const props = defineProps<{
  /** Entity title closing the trail ("Job #42", "Branding"); replaces the
   *  route's generic meta.title as the last segment. */
  title?: string
  description?: string
}>()

const ui = useUiStore()
const route = useRoute()

type Crumb = { label: string; to?: string }

function toCrumb(seg: string | Crumb): Crumb {
  return typeof seg === 'string' ? { label: seg } : seg
}

/** The trail row: section › (entity layers) › page — the page name moved here
 *  from the topbar, whose left side is the global search now. The section is
 *  the sidebar section the page belongs to (Infrastructure / Automation /
 *  Access), resolved through the shell route for section children (runners-
 *  list, secrets, plugin-pool, …); standalone pages (Overview) hide it. A
 *  detail page's entity trail REPLACES the generic meta.title — "Automation ›
 *  demo-pipeline › Job #42" instead of "… › Pipeline › Job Detail" — and the
 *  `title` prop closes it ("Job #42"). */
const trail = computed<Crumb[]>(() => {
  const name = String(route.name ?? '')
  const matched = route.matched ?? []
  let section = ''
  if (matched.length >= 2) {
    const shell = String(matched[matched.length - 2]?.name ?? '')
    if (shell) section = sidebarSectionFor(shell)
  }
  if (!section) section = sidebarSectionFor(name)

  const segments: (string | Crumb)[] = []
  if (section) segments.push(section)
  if (ui.pageCrumb.length) {
    segments.push(...ui.pageCrumb)
    if (props.title) segments.push(props.title)
  } else {
    segments.push(props.title || (route.meta?.title as string) || '')
  }
  return segments.filter(Boolean).map(toCrumb)
})
</script>

<template>
  <div class="flex flex-wrap items-end justify-between gap-4">
    <div class="min-w-0 space-y-1">
      <nav aria-label="Breadcrumb">
        <p class="flex items-center gap-1.5 truncate text-sm font-medium tracking-tight">
          <template v-for="(seg, i) in trail" :key="i">
            <ChevronRight v-if="i" class="h-3 w-3 flex-none text-muted-foreground/60" />
            <RouterLink
              v-if="seg.to"
              :to="seg.to"
              class="truncate text-muted-foreground transition-colors hover:text-foreground hover:underline underline-offset-2"
            >{{ seg.label }}</RouterLink>
            <span
              v-else
              class="truncate"
              :class="i === trail.length - 1 ? 'text-foreground' : 'type-meta flex-none'"
            >{{ seg.label }}</span>
          </template>
          <!-- Entity metadata (status badge, protection chip) rides the trail's
               last line, after the page name — never a separate header row. -->
          <slot name="meta" />
        </p>
      </nav>
      <p v-if="description" class="type-meta truncate">{{ description }}</p>
    </div>
    <div v-if="$slots.actions" class="flex shrink-0 items-center gap-2">
      <slot name="actions" />
    </div>
  </div>
</template>
