<script setup lang="ts">
import { ChevronDown, KeyRound, LogOut, PanelLeft, User } from '@lucide/vue'
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { RouterLink, useRoute } from 'vue-router'
import { ChevronRight } from '@lucide/vue'
import { sidebarSectionFor } from './navEntries'
import UiButton from '@/components/ui/UiButton.vue'
import TeamSwitcher from '@/components/layout/TeamSwitcher.vue'
import NotificationBell from '@/components/layout/NotificationBell.vue'
import { authApi } from '@/api/auth'
import { useAuthStore } from '@/stores/auth'
import { useUiStore } from '@/stores/ui'
import { PASSWORD_POLICY_HINT, passwordPolicyError } from '@/utils/password'

const ui = useUiStore()
const auth = useAuthStore()
const route = useRoute()

const pageTitle = computed(() => {
  const matched = route.matched[route.matched.length - 1]
  return (matched?.meta?.title as string) || 'Buz'
})

/** Section breadcrumb: the sidebar section the page belongs to
 *  (Infrastructure / Automation / Access), from the nav structure — so it
 *  exists on every page and never drifts from the sidebar. Nested section
 *  children (runners-list, secrets, plugin-pool, …) resolve through their
 *  shell route; standalone pages (Overview) have no section and hide it. */
const breadcrumb = computed(() => {
  const name = String(route.name ?? '')
  if (route.matched.length >= 2) {
    // Section-shell child: the shell's name is the sidebar link name.
    const shell = String(route.matched[route.matched.length - 2]?.name ?? '')
    if (shell) return sidebarSectionFor(shell)
  }
  return sidebarSectionFor(name)
})

/** Full topbar trail: section › (entity layers from the detail page). When a
 *  detail page supplies an entity trail, it REPLACES the generic meta title —
 *  "Automation › demo-pipeline › Job #42" instead of "… › Job Detail". */
type Crumb = { label: string; to?: string }

function toCrumb(seg: string | Crumb): Crumb {
  return typeof seg === 'string' ? { label: seg } : seg
}

const crumbSegments = computed(() => {
  const section = breadcrumb.value
  const trail = ui.pageCrumb
  const raw: (string | Crumb)[] = trail.length
    ? [section, ...trail]
    : [section, pageTitle.value]
  return raw.filter(Boolean).map(toCrumb)
})

// Detail pages own their entity trail; a route change resets it so a stale
// trail never bleeds into the next page (pages re-set it after loading).
watch(() => route.name, () => {
  ui.pageCrumb = []
})

const menuOpen = ref(false)
const menuRoot = ref<HTMLElement | null>(null)

const showPasswordDialog = ref(false)
const currentPassword = ref('')
const newPassword = ref('')
const confirmPassword = ref('')
const passwordError = ref('')
const passwordSaving = ref(false)

function handleLogout() {
  menuOpen.value = false
  auth.logout()
  // Let the backend decide the way out: SSO deployments end the provider
  // session too (RP-initiated logout), plain deployments land on the login
  // page. A full navigation — the SPA session is over either way.
  window.location.assign('/api/v1/auth/oidc/logout')
}

function openChangePassword() {
  menuOpen.value = false
  currentPassword.value = ''
  newPassword.value = ''
  confirmPassword.value = ''
  passwordError.value = ''
  showPasswordDialog.value = true
}

function closePasswordDialog() {
  if (passwordSaving.value) return
  showPasswordDialog.value = false
}

async function submitChangePassword() {
  passwordError.value = ''
  if (!currentPassword.value) {
    passwordError.value = 'Current password is required'
    return
  }
  if (!newPassword.value) {
    passwordError.value = 'New password is required'
    return
  }
  const policyError = passwordPolicyError(newPassword.value)
  if (policyError) {
    passwordError.value = policyError
    return
  }
  if (newPassword.value !== confirmPassword.value) {
    passwordError.value = 'New password and confirmation do not match'
    return
  }
  if (newPassword.value === currentPassword.value) {
    passwordError.value = 'New password must differ from current password'
    return
  }

  passwordSaving.value = true
  try {
    await authApi.changePassword(currentPassword.value, newPassword.value)
    showPasswordDialog.value = false
  } catch (e: any) {
    passwordError.value =
      e.response?.data?.message || e.message || 'Failed to change password'
  } finally {
    passwordSaving.value = false
  }
}

function onDocClick(e: MouseEvent) {
  if (!menuOpen.value) return
  const el = menuRoot.value
  if (el && !el.contains(e.target as Node)) {
    menuOpen.value = false
  }
}

function onKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape') {
    menuOpen.value = false
    if (showPasswordDialog.value && !passwordSaving.value) {
      showPasswordDialog.value = false
    }
  }
}

onMounted(() => {
  document.addEventListener('click', onDocClick)
  document.addEventListener('keydown', onKeydown)
})
onUnmounted(() => {
  document.removeEventListener('click', onDocClick)
  document.removeEventListener('keydown', onKeydown)
})
</script>

<template>
  <header
    class="shell-inset sticky top-0 z-10 flex h-14 items-center justify-between gap-4 bg-background backdrop-blur-md"
  >
    <div class="flex min-w-0 items-center gap-3">
      <UiButton
        v-if="ui.isCollapsed"
        variant="ghost"
        size="icon"
        title="Expand sidebar (⌘B)"
        @click="ui.toggleSidebar()"
      >
        <PanelLeft class="h-4 w-4" />
      </UiButton>
      <div class="min-w-0">
        <p class="flex items-center gap-1.5 truncate text-sm font-medium tracking-tight">
          <template v-for="(seg, i) in crumbSegments" :key="i">
            <ChevronRight v-if="i" class="h-3 w-3 flex-none text-muted-foreground/60" />
            <RouterLink
              v-if="seg.to"
              :to="seg.to"
              class="truncate text-muted-foreground transition-colors hover:text-foreground hover:underline underline-offset-2"
            >{{ seg.label }}</RouterLink>
            <span
              v-else
              class="truncate"
              :class="i === crumbSegments.length - 1 ? 'text-foreground' : 'type-meta flex-none'"
            >{{ seg.label }}</span>
          </template>
        </p>
      </div>
    </div>

    <div v-if="auth.isAuthenticated" class="flex items-center gap-2.5">
      <NotificationBell />
      <TeamSwitcher />
      <div ref="menuRoot" class="relative">
        <button
          type="button"
          class="inline-flex items-center gap-2 rounded-xl py-1 pl-1.5 pr-2.5 text-sm transition-colors hover:bg-muted/40"
          :aria-expanded="menuOpen"
          aria-haspopup="menu"
          @click.stop="menuOpen = !menuOpen"
        >
          <span class="flex h-7 w-7 items-center justify-center rounded-full bg-secondary text-secondary-foreground text-[11px] font-semibold uppercase">
            {{ (auth.username || '?').slice(0, 1) }}
          </span>
          <span class="text-sm text-muted-foreground max-w-[120px] truncate">{{ auth.username }}</span>
          <ChevronDown
            class="h-3.5 w-3.5 text-muted-foreground transition-transform"
            :class="menuOpen && 'rotate-180'"
          />
        </button>

        <div
          v-if="menuOpen"
          role="menu"
          class="absolute right-0 top-full z-50 mt-1.5 w-44 overflow-hidden surface-overlay py-1"
        >
          <!-- Only an account that signs in with a password has one to change:
               SSO-only accounts (no local password) never see this item. -->
          <button
            v-if="auth.passwordLogin"
            type="button"
            role="menuitem"
            class="flex w-full items-center gap-2 px-3 py-2 text-left text-sm text-foreground hover:bg-muted/40"
            @click="openChangePassword"
          >
            <KeyRound class="h-3.5 w-3.5 text-muted-foreground" />
            Change password
          </button>
          <button
            type="button"
            role="menuitem"
            class="flex w-full items-center gap-2 px-3 py-2 text-left text-sm text-foreground hover:bg-muted/40"
            @click="handleLogout"
          >
            <LogOut class="h-3.5 w-3.5 text-muted-foreground" />
            Log out
          </button>
        </div>
      </div>
    </div>
  </header>

  <Teleport to="body">
    <div
      v-if="showPasswordDialog"
      class="fixed inset-0 z-50 flex items-center justify-center"
    >
      <div class="absolute inset-0 bg-black/50" @click="closePasswordDialog" />
      <div class="surface-modal relative z-10 w-full max-w-sm p-6">
        <div class="mb-4 flex items-center gap-2">
          <User class="h-4 w-4 text-muted-foreground" />
          <h2 class="text-base font-semibold">Change password</h2>
        </div>
        <form class="space-y-3.5" @submit.prevent="submitChangePassword">
          <div>
            <label class="type-field-label block mb-1.5">
              Current password <span class="text-destructive">*</span>
            </label>
            <input
              v-model="currentPassword"
              type="password"
              autocomplete="current-password"
              class="flex h-10 w-full rounded-xl border border-border bg-background px-3 text-sm focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring/30"
              placeholder="Enter current password"
            />
          </div>
          <div>
            <label class="type-field-label block mb-1.5">
              New password <span class="text-destructive">*</span>
            </label>
            <input
              v-model="newPassword"
              type="password"
              autocomplete="new-password"
              class="flex h-10 w-full rounded-xl border border-border bg-background px-3 text-sm focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring/30"
              placeholder="At least 8 characters"
            />
            <p class="type-meta mt-1">{{ PASSWORD_POLICY_HINT }}</p>
          </div>
          <div>
            <label class="type-field-label block mb-1.5">
              Confirm new password <span class="text-destructive">*</span>
            </label>
            <input
              v-model="confirmPassword"
              type="password"
              autocomplete="new-password"
              class="flex h-10 w-full rounded-xl border border-border bg-background px-3 text-sm focus-visible:outline-hidden focus-visible:ring-2 focus-visible:ring-ring/30"
              placeholder="Re-enter new password"
            />
          </div>
          <p v-if="passwordError" class="field-error">{{ passwordError }}</p>
          <div class="flex justify-end gap-2 pt-1">
            <UiButton type="button" variant="ghost" :disabled="passwordSaving" @click="closePasswordDialog">
              Cancel
            </UiButton>
            <UiButton type="submit" :disabled="passwordSaving">
              {{ passwordSaving ? 'Saving…' : 'Update password' }}
            </UiButton>
          </div>
        </form>
      </div>
    </div>
  </Teleport>
</template>
