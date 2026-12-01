import apiClient from './client'

export interface TeamMembership {
  id: string
  slug: string
  name: string
  role: string
}

export interface MeResponse {
  id: string
  username: string
  is_platform_admin: boolean
  is_super_admin: boolean
  is_ops?: boolean
  /** `local` or `oidc`. Absent on a Manager older than this dashboard. */
  auth_source?: 'local' | 'oidc'
  /**
   * Whether this account signs in with a local password and so has one to
   * change — false for SSO-only accounts. Absent on an older Manager; read
   * that as "yes", which is what those Managers assumed.
   */
  password_login?: boolean
  teams: TeamMembership[]
}

export const authApi = {
  async setupStatus(): Promise<{ needs_setup: boolean }> {
    const resp = await apiClient.get('/auth/setup-status')
    return resp.data
  },

  async setup(
    username: string,
    password: string,
  ): Promise<{
    token: string
    user_id?: string
    username?: string
    is_platform_admin?: boolean
  }> {
    const resp = await apiClient.post('/auth/setup', { username, password })
    return resp.data
  },

  async login(
    username: string,
    password: string,
  ): Promise<{
    token: string
    user_id?: string
    username?: string
    is_platform_admin?: boolean
  }> {
    const resp = await apiClient.post('/auth/login', { username, password })
    return resp.data
  },

  async oidcProviders(): Promise<{ enabled: boolean }> {
    const resp = await apiClient.get('/auth/oidc/providers')
    return resp.data
  },

  /** Consume the HttpOnly SSO ticket cookie (sent automatically) for the JWT. */
  async oidcExchange(): Promise<{
    token: string
    user_id?: string
    username?: string
    is_platform_admin?: boolean
  }> {
    const resp = await apiClient.post('/auth/oidc/exchange')
    return resp.data
  },

  async me(): Promise<MeResponse> {
    const resp = await apiClient.get('/auth/me')
    return resp.data as MeResponse
  },

  async verify(): Promise<void> {
    await apiClient.get('/auth/verify')
  },

  async changePassword(currentPassword: string, newPassword: string): Promise<void> {
    await apiClient.post('/auth/change-password', {
      current_password: currentPassword,
      new_password: newPassword,
    })
  },
}
