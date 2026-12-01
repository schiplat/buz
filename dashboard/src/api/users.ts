import apiClient from './client'

/** An external identity bound to an account. `provider` is `oidc` today. */
export interface UserIdentity {
  provider: string
  email: string
  display_name: string
  last_login_at: string | null
}

export interface User {
  id: string
  username: string
  display_name: string
  is_platform_admin: boolean
  is_super_admin: boolean
  is_active: boolean
  created_at?: string
  updated_at?: string
  /**
   * `local` (password) or `oidc` (SSO only). It flips to `oidc` only when the
   * local password is closed, so an account can be linked to SSO and still
   * read `local` — check `identities` to know whether it is linked.
   */
  auth_source: 'local' | 'oidc'
  /** Identities bound to this account; empty when it signs in by password only. */
  identities: UserIdentity[]
}

export const usersApi = {
  async list(): Promise<User[]> {
    const resp = await apiClient.get('/users')
    return resp.data as User[]
  },
  async create(data: {
    username: string
    password: string
    display_name?: string
    is_platform_admin?: boolean
    is_super_admin?: boolean
  }): Promise<User> {
    const resp = await apiClient.post('/users', data)
    return resp.data as User
  },
  async update(
    id: string,
    data: {
      password?: string
      display_name?: string
      is_platform_admin?: boolean
      is_super_admin?: boolean
      is_active?: boolean
    },
  ): Promise<void> {
    await apiClient.put(`/users/${id}`, data)
  },
  async delete(id: string): Promise<void> {
    await apiClient.delete(`/users/${id}`)
  },
}
