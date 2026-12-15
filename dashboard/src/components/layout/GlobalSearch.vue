<script setup lang="ts">
import { Box, Globe, Layers, Play, ScrollText, Search, Server } from '@lucide/vue'
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { searchApi, type SearchResult } from '@/api/search'
import { useAuthStore } from '@/stores/auth'

const router = useRouter()
const auth = useAuthStore()

const MIN_QUERY_LEN = 2

/** The searchable universe, in backend `searched` order. `adminOnly` types are
 *  absent from every response a non-admin gets — the chips and the empty state
 *  render from what the server actually searched, so permissions stay visible
 *  without ever becoming an error message. */
const TYPES = [
  { key: 'pipeline', label: 'Pipelines', adminOnly: false, icon: Box },
  { key: 'job', label: 'Jobs', adminOnly: false, icon: Play },
  { key: 'environment', label: 'Environments', adminOnly: false, icon: Layers },
  { key: 'runner', label: 'Runners', adminOnly: true, icon: Server },
  { key: 'host', label: 'SSH Targets', adminOnly: true, icon: Globe },
  { key: 'audit', label: 'Audit logs', adminOnly: true, icon: ScrollText },
] as const

const labelFor = (key: string) => TYPES.find((t) => t.key === key)?.label ?? key

/** Placeholder and the pre-search hint name the types this caller can search
 *  (admin sees all six; `searched` is empty before the first query, so the
 *  role decides — the 422 contract for short queries is never loosened just
 *  to fetch the scope). */
const scopeLabels = computed(() =>
  (auth.isPlatformAdmin ? [...TYPES] : TYPES.filter((t) => !t.adminOnly)).map(
    (t) => t.label.toLowerCase(),
  ),
)

const placeholder = computed(() => `Search ${scopeLabels.value.join(', ')}…`)

const q = ref('')
const open = ref(false)
const loading = ref(false)
const searched = ref<string[]>([])
const results = ref<SearchResult[]>([])
const selected = ref(-1)
const activeType = ref<string | null>(null)

const inputEl = ref<HTMLInputElement | null>(null)
const rootEl = ref<HTMLElement | null>(null)

let timer: ReturnType<typeof setTimeout> | undefined
let seq = 0

async function runSearch(term: string) {
  const mine = ++seq
  loading.value = true
  try {
    const out = await searchApi.global(
      term,
      activeType.value ? [activeType.value] : undefined,
    )
    if (mine !== seq) return // a newer query already answered
    searched.value = out.searched
    results.value = out.results
    selected.value = out.results.length ? 0 : -1
  } catch {
    if (mine !== seq) return
    searched.value = []
    results.value = []
    selected.value = -1
  } finally {
    if (mine === seq) loading.value = false
  }
}

watch(q, () => {
  clearTimeout(timer)
  const term = q.value.trim()
  if (term.length < MIN_QUERY_LEN) {
    searched.value = []
    results.value = []
    selected.value = -1
    return
  }
  timer = setTimeout(() => runSearch(term), 250)
})

// Narrowing by type re-runs at once — the term is already debounced.
watch(activeType, () => {
  const term = q.value.trim()
  if (term.length >= MIN_QUERY_LEN) runSearch(term)
})

/** Jump mapping: the one place that knows where a hit lands. A runner hit has
 *  no detail route — it deep-links into the list page's drawer. */
function targetFor(r: SearchResult): string {
  switch (r.type) {
    case 'pipeline': return `/pipelines/${r.id}`
    case 'job': return `/jobs/${r.id}`
    case 'environment': return `/environments/${r.id}`
    case 'runner': return `/runners/list?runner=${encodeURIComponent(r.label)}`
    case 'host': return '/hosts'
    case 'audit': return '/audit-logs'
  }
}

function jump(r: SearchResult) {
  open.value = false
  q.value = ''
  results.value = []
  searched.value = []
  router.push(targetFor(r))
}

function close() {
  open.value = false
  inputEl.value?.blur()
}

function onInputBlur() {
  // Let a click on a result land first (mousedown → jump runs before blur's
  // DOM update); closing on the next tick keeps that race harmless.
  setTimeout(() => {
    if (!rootEl.value?.contains(document.activeElement)) open.value = false
  }, 0)
}

function onDocClick(e: MouseEvent) {
  if (open.value && rootEl.value && !rootEl.value.contains(e.target as Node)) {
    open.value = false
  }
}

function onDocKeydown(e: KeyboardEvent) {
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
    e.preventDefault()
    open.value = true
    inputEl.value?.focus()
    return
  }
  if (e.key === 'Escape' && open.value) {
    close()
  }
}

function onInputKeydown(e: KeyboardEvent) {
  if (e.key === 'ArrowDown') {
    e.preventDefault()
    if (results.value.length) selected.value = Math.min(selected.value + 1, results.value.length - 1)
  } else if (e.key === 'ArrowUp') {
    e.preventDefault()
    selected.value = Math.max(selected.value - 1, 0)
  } else if (e.key === 'Enter') {
    const hit = results.value[selected.value]
    if (hit) jump(hit)
  }
}

onMounted(() => {
  document.addEventListener('click', onDocClick)
  document.addEventListener('keydown', onDocKeydown)
})
onUnmounted(() => {
  clearTimeout(timer)
  document.removeEventListener('click', onDocClick)
  document.removeEventListener('keydown', onDocKeydown)
})

const adminOnlyLabels = TYPES.filter((t) => t.adminOnly).map((t) => t.label)
</script>

<template>
  <div ref="rootEl" class="relative w-full max-w-xs" role="search">
    <Search class="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted-foreground" />
    <input
      ref="inputEl"
      v-model="q"
      type="text"
      class="field-input h-8 w-full py-0 pl-8 pr-12 text-xs"
      :placeholder="placeholder"
      :aria-expanded="open"
      aria-label="Global search"
      autocomplete="off"
      @focus="open = true"
      @blur="onInputBlur"
      @keydown="onInputKeydown"
    />
    <kbd
      class="pointer-events-none absolute right-2 top-1/2 -translate-y-1/2 rounded-lg border border-border/40 bg-muted/40 px-1.5 py-0.5 text-[11px] font-medium text-muted-foreground"
    >⌘K</kbd>

    <div
      v-if="open"
      class="absolute left-0 right-0 top-full z-50 mt-1.5 overflow-hidden surface-overlay"
      role="listbox"
      aria-label="Search results"
    >
      <!-- Scope chips: rendered from `searched`, so what the caller may search
           is always on the table — a missing type is a permission, not a bug. -->
      <div class="flex flex-wrap items-center gap-1 border-b border-border/40 px-3 py-2">
        <button
          type="button"
          class="rounded-lg px-2 py-0.5 text-[11px] font-medium uppercase tracking-wide transition-colors"
          :class="!activeType ? 'bg-muted text-foreground' : 'text-muted-foreground hover:bg-muted/40'"
          @click="activeType = null"
        >All</button>
        <button
          v-for="key in searched"
          :key="key"
          type="button"
          class="rounded-lg px-2 py-0.5 text-[11px] font-medium uppercase tracking-wide transition-colors"
          :class="activeType === key ? 'bg-muted text-foreground' : 'text-muted-foreground hover:bg-muted/40'"
          @click="activeType = key"
        >{{ labelFor(key) }}</button>
      </div>

      <!-- Not searching yet: state the scope so the panel is never a blank box. -->
      <p v-if="q.trim().length < MIN_QUERY_LEN" class="px-3 py-6 text-center text-xs text-muted-foreground">
        Type at least {{ MIN_QUERY_LEN }} characters — searching {{ scopeLabels.join(', ') }}
      </p>

      <p v-else-if="results.length === 0 && !loading" class="px-3 py-6 text-center text-xs text-muted-foreground">
        No matches for “{{ q.trim() }}”.
        You can search: {{ searched.map(labelFor).join(', ') || 'nothing here' }}<span v-if="!auth.isPlatformAdmin"> ·
          {{ adminOnlyLabels.join(', ') }} are admin-only</span>
      </p>

      <p v-else-if="loading && results.length === 0" class="px-3 py-6 text-center text-xs text-muted-foreground">Searching…</p>

      <ul v-else class="max-h-96 overflow-y-auto py-1">
        <li v-for="(r, i) in results" :key="`${r.type}:${r.id}:${i}`">
          <button
            type="button"
            role="option"
            :aria-selected="i === selected"
            class="flex w-full items-center gap-2.5 px-3 py-2 text-left transition-colors"
            :class="i === selected ? 'bg-muted text-foreground' : 'hover:bg-muted/40'"
            @mousedown.prevent="jump(r)"
            @mousemove="selected = i"
          >
            <component
              :is="TYPES.find((t) => t.key === r.type)?.icon ?? Search"
              class="h-3.5 w-3.5 flex-none text-muted-foreground"
            />
            <span class="min-w-0 flex-1">
              <span class="block truncate text-sm">{{ r.label }}</span>
              <span v-if="r.sub" class="block truncate type-meta">{{ r.sub }}</span>
            </span>
            <span class="flex-none text-[11px] uppercase tracking-wide text-muted-foreground">{{ labelFor(r.type) }}</span>
          </button>
        </li>
      </ul>
    </div>
  </div>
</template>
