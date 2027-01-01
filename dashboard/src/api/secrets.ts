import apiClient from './client'
import type { GitHubBind } from './githubSync'

/** Generic secrets; legacy JSON purpose kinds are retained for existing records. */
export type SecretKind = 'generic' | 'registry' | 'aliyun_oss_auth'

export interface Secret {
  id: string
  name: string
  /** Partially redacted value for display (never full plaintext). */
  value: string
  /** True when the stored value cannot be read — re-save (or migrate) required. */
  reencrypt_required?: boolean
  /** True when the value predates the current ciphertext format: it is not
   *  loaded by this build; the one-off migration script converts it. */
  legacy_format?: boolean
  owner_group: string
  team_id: string
  /**
   * When true, same-team pipelines may reference this secret without an
   * explicit binding (still only `${secrets.NAME}`, never `$NAME`).
   * Default false — reference explicitly through plugin with, env, or config.render.
   */
  share_with_team: boolean
  /** `generic`, `registry`, or `aliyun_oss_auth`. */
  kind: SecretKind
  updated_at: string
  /** Bound GitHub repos + push status (enriched by the list API). */
  github_binds?: GitHubBind[]
}

export const secretKinds: SecretKind[] = ['generic', 'registry', 'aliyun_oss_auth']

export function normalizeSecretKind(raw: string | null | undefined): SecretKind {
  if (raw === 'registry') return 'registry'
  if (raw === 'aliyun_oss_auth') return 'aliyun_oss_auth'
  return 'generic'
}

/** Secret names must be UPPER_SNAKE_CASE — reference them as `${secrets.NAME}`
 * in plugin inputs, explicit env mappings, or config.render templates. */
export function validateSecretName(raw: string): string | null {
  const name = raw.trim()
  if (!name) return 'Name is required'
  if (!/^[A-Z_][A-Z0-9_]*$/.test(name)) {
    return `"${name}" must be UPPER_SNAKE_CASE — start with an uppercase letter or '_', then only uppercase letters, digits, '_' (e.g. POSTGRES_PASSWORD)`
  }
  return null
}

export const secretsApi = {
  async list(): Promise<Secret[]> {
    const resp = await apiClient.get('/secrets')
    const rows = resp.data as Secret[]
    return rows.map((s) => ({ ...s, kind: normalizeSecretKind(s.kind) }))
  },

  async create(data: {
    name: string
    value: string
    team_id: string
    owner_group?: string
    share_with_team?: boolean
    kind?: SecretKind
  }): Promise<{
    id: string
    name: string
    team_id: string
    owner_group: string
    share_with_team: boolean
    kind: SecretKind
  }> {
    const resp = await apiClient.post('/secrets', data)
    return resp.data
  },

  async get(id: string): Promise<Secret> {
    const resp = await apiClient.get(`/secrets/${id}`)
    const s = resp.data as Secret
    return { ...s, kind: normalizeSecretKind(s.kind) }
  },

  async update(
    id: string,
    data: {
      value: string
      team_id?: string
      owner_group?: string
      share_with_team?: boolean
      kind?: SecretKind
    },
  ): Promise<{ id: string; updated: boolean; github_binds_stale?: number }> {
    const resp = await apiClient.put(`/secrets/${id}`, data)
    return resp.data as { id: string; updated: boolean; github_binds_stale?: number }
  },

  async delete(id: string): Promise<void> {
    await apiClient.delete(`/secrets/${id}`)
  },
}
