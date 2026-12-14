import apiClient from './client'

/** Platform-level admin-editable settings (plugin library, sandbox host approvals, runner sessions, formerly "step marketplace", §6.8 Phase 0). */
export type SettingKind = 'url' | 'bool' | 'path' | 'number' | 'list'

export interface PlatformSetting {
  key: string
  kind: SettingKind
  /** Effective value: DB override when present, else the manager.toml default. */
  value: string
  default: string
  overridden: boolean
  /** Absolute path a relative directory setting resolves to (local_dir only). */
  resolved?: string
  /** Path-kind settings: 'ok' | 'missing' | 'unreadable' | 'unset'. */
  fileState?: 'ok' | 'missing' | 'unreadable' | 'unset'
}

export const adminSettingsApi = {
  async list(): Promise<{ items: PlatformSetting[] }> {
    const resp = await apiClient.get('/admin/settings')
    return resp.data as { items: PlatformSetting[] }
  },
  async update(key: string, value: string): Promise<{ key: string; value: string }> {
    const resp = await apiClient.put(`/admin/settings/${key}`, { value })
    return resp.data as { key: string; value: string }
  },
  async reset(key: string): Promise<{ key: string }> {
    const resp = await apiClient.delete(`/admin/settings/${key}`)
    return resp.data as { key: string }
  },
}
