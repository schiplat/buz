import {
  Box,
  EyeOff,
  Globe,
  KeyRound,
  Layers,
  ScrollText,
  Server,
  Users,
  LayoutDashboard as OverviewIcon,
  Package,
  Palette,
  Shield,
  Lock,
} from '@lucide/vue'
import type { Component } from 'vue'

/** The sidebar's nav structure — the single source of truth for the rail AND
 *  the TopNav's section breadcrumb (never duplicate it elsewhere). */
export type NavLink = {
  kind: 'link'
  name: string
  label: string
  icon: Component
  to: string
  adminOnly?: boolean
  opsOnly?: boolean
}

export type NavSection = { kind: 'section'; label: string }

export type NavEntry = NavLink | NavSection

export const navEntries: NavEntry[] = [
  { kind: 'link', name: 'dashboard', label: 'Overview', icon: OverviewIcon, to: '/dashboard' },
  { kind: 'section', label: 'Infrastructure' },
  { kind: 'link', name: 'runners', label: 'Runners', icon: Server, to: '/runners/list', adminOnly: true },
  { kind: 'link', name: 'hosts', label: 'SSH Targets', icon: Globe, to: '/hosts' },
  { kind: 'link', name: 'environments', label: 'Environments', icon: Layers, to: '/environments' },
  { kind: 'link', name: 'secrets-variables', label: 'Secrets & Variables', icon: EyeOff, to: '/secrets-variables' },
  { kind: 'link', name: 'plugin-library', label: 'Plugins', icon: Package, to: '/plugin-library', adminOnly: true },
  { kind: 'section', label: 'Automation' },
  { kind: 'link', name: 'pipelines', label: 'Pipelines', icon: Box, to: '/pipelines' },
  { kind: 'section', label: 'Access' },
  { kind: 'link', name: 'users', label: 'Users & teams', icon: Users, to: '/users' },
  { kind: 'link', name: 'api-tokens', label: 'API tokens', icon: KeyRound, to: '/api-tokens', adminOnly: true },
  { kind: 'link', name: 'audit-logs', label: 'Audit logs', icon: ScrollText, to: '/audit-logs', adminOnly: true },
  { kind: 'link', name: 'sso-settings', label: 'SSO', icon: Shield, to: '/settings/sso', adminOnly: true },
  { kind: 'link', name: 'branding-settings', label: 'Branding', icon: Palette, to: '/settings/branding', adminOnly: true },
  { kind: 'link', name: 'encryption-settings', label: 'Encryption', icon: Lock, to: '/settings/encryption', adminOnly: true },
]

// route name → the sidebar section it belongs to
const LINK_SECTION: Record<string, string> = (() => {
  const map: Record<string, string> = {}
  let section = ''
  for (const e of navEntries) {
    if (e.kind === 'section') {
      section = e.label
      continue
    }
    map[e.name] = section
  }
  return map
})()

// detail routes are not sidebar links; they belong to their domain's section
const DETAIL_ROUTES: Record<string, string> = {
  'pipeline-detail': 'Automation',
  'job-detail': 'Automation',
  'environment-detail': 'Infrastructure',
}

/** The sidebar section a route belongs to ('' when standalone, e.g. Overview). */
export function sidebarSectionFor(routeName: string): string {
  return LINK_SECTION[routeName] ?? DETAIL_ROUTES[routeName] ?? ''
}
