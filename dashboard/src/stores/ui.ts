import { defineStore } from 'pinia'
import { ref } from 'vue'

const STORAGE_KEY = 'buz_sidebar_collapsed'

function readCollapsed(): boolean {
  try {
    const raw = localStorage.getItem(STORAGE_KEY)
    if (raw === null) return false
    return raw === 'true'
  } catch {
    return false
  }
}

function writeCollapsed(v: boolean) {
  try {
    localStorage.setItem(STORAGE_KEY, String(v))
  } catch {
    // ignore — private browsing, storage full, etc.
  }
}

export const useUiStore = defineStore('ui', () => {
  const isCollapsed = ref(readCollapsed())

  /** Entity trail for detail pages, rendered after the section breadcrumb
   *  (e.g. [{ label: 'demo-pipeline', to: '/pipelines/…' }, 'Job #42']).
   *  A segment with `to` renders as a link; the last segment is the current
   *  location and never links. Set by the page once its data loads; the
   *  TopNav clears it on every route change. */
  const pageCrumb = ref<(string | { label: string; to?: string })[]>([])

  function toggleSidebar() {
    isCollapsed.value = !isCollapsed.value
    writeCollapsed(isCollapsed.value)
  }

  return { isCollapsed, toggleSidebar, pageCrumb }
})
