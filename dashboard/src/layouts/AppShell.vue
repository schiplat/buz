<script setup lang="ts">
import { onMounted, onUnmounted } from 'vue'
import { RouterView, useRoute } from 'vue-router'
import AppSidebar from '@/components/layout/AppSidebar.vue'
import TopNav from '@/components/layout/TopNav.vue'
import ErrorBoundary from '@/components/ErrorBoundary.vue'
import ServerErrorBanner from '@/components/ServerErrorBanner.vue'
import CryptoLegacyBanner from '@/components/CryptoLegacyBanner.vue'
import BackToTop from '@/components/BackToTop.vue'
import { useUiStore } from '@/stores/ui'
import { useAuthStore } from '@/stores/auth'
import { useIdleLogout } from '@/composables/useIdleLogout'

const ui = useUiStore()
const auth = useAuthStore()
const route = useRoute()

// Opt-in client-side idle sign-out (server-side policy; 0 = disabled).
useIdleLogout()

function onKeydown(e: KeyboardEvent) {
  if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'b') {
    e.preventDefault()
    ui.toggleSidebar()
  }
}

onMounted(() => {
  window.addEventListener('keydown', onKeydown)
  // The router already loaded `/me` to decide whether this shell may mount;
  // ensureProfile is a no-op when that succeeded.
  void auth.ensureProfile()
})
onUnmounted(() => window.removeEventListener('keydown', onKeydown))
</script>

<template>
  <div class="flex min-h-screen w-full bg-background">
    <AppSidebar />
    <div class="flex min-w-0 flex-1 flex-col">
      <TopNav />
      <main class="shell-inset flex-1 overflow-auto pb-8 pt-6">
        <div class="page-stack">
          <ServerErrorBanner />
          <CryptoLegacyBanner />
          <ErrorBoundary :reset-key="route.fullPath">
            <RouterView />
          </ErrorBoundary>
        </div>
      </main>
    </div>
    <BackToTop />
  </div>
</template>
