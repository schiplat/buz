import apiClient from './client'

/** One search hit. `label` is the primary line; `sub` a secondary context line
 *  (team id, pipeline · status, slug, …). */
export interface SearchResult {
  type: 'pipeline' | 'job' | 'environment' | 'runner' | 'host' | 'audit'
  id: string
  label: string
  sub: string
}

export interface SearchOutcome {
  /** The types actually searched — permission-filtered, so the UI can render
   *  its scope chips from this list (a missing type is a permission signal,
   *  never an error). */
  searched: string[]
  results: SearchResult[]
}

export const searchApi = {
  /** `GET /search?q=&types=` — server requires ≥2 characters (422 otherwise);
   *  the client debounces and only calls at ≥2. */
  async global(q: string, types?: string[]): Promise<SearchOutcome> {
    const resp = await apiClient.get('/search', {
      params: { q, ...(types?.length ? { types: types.join(',') } : {}) },
    })
    return resp.data as SearchOutcome
  },
}
