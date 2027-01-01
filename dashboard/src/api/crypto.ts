import apiClient from './client'

/** The two at-rest ciphers. `sm4-gcm` is the 国密 option (SM4 block cipher
 *  in GCM mode with an SM3 key path); `aes-256-gcm` is the default. */
export type CryptoAlgorithm = 'aes-256-gcm' | 'sm4-gcm'

/** Where the key-encryption key comes from. The material itself never
 *  reaches the dashboard — only this fact does. */
export type KekSource = 'master_key' | 'jwt_secret_fallback'

export interface CryptoKeyInfo {
  id: string
  algorithm: CryptoAlgorithm
  status: 'active' | 'retired' | string
  created_at: string
  retired_at: string | null
}

export interface UnreadableSurface {
  /** `table.column`, or `jobs.trigger_params`. */
  surface: string
  rows: number
}

/** Pre-envelope values sitting in the database unloaded. */
export interface UnreadableReport {
  total: number
  surfaces: UnreadableSurface[]
  trigger_param_jobs: number
}

export interface CryptoStatus {
  algorithm: CryptoAlgorithm
  active_key_id: string
  kek_source: KekSource
  keys: CryptoKeyInfo[]
  unreadable: UnreadableReport
}

export interface SurfaceCount {
  surface: string
  resealed: number
}

export interface MigrationReport {
  from_key_id: string
  from_algorithm: CryptoAlgorithm
  to_key_id: string
  to_algorithm: CryptoAlgorithm
  resealed: number
  surfaces: SurfaceCount[]
  skipped_legacy: number
  snapshot: string | null
}

export const CRYPTO_LABELS: Record<CryptoAlgorithm, string> = {
  'aes-256-gcm': 'AES-256-GCM',
  'sm4-gcm': 'SM4-GCM · 国密',
}

export const cryptoApi = {
  async getStatus(): Promise<CryptoStatus> {
    const resp = await apiClient.get('/admin/crypto')
    return resp.data as CryptoStatus
  },
  /** Switch every stored value to `algorithm` under a new data key. */
  async migrate(algorithm: CryptoAlgorithm): Promise<MigrationReport> {
    const resp = await apiClient.post('/admin/crypto/migrate', { algorithm })
    return resp.data as MigrationReport
  },
  /** New data key of the current algorithm. */
  async rotate(): Promise<MigrationReport> {
    const resp = await apiClient.post('/admin/crypto/rotate', {})
    return resp.data as MigrationReport
  },
}
