// A small client for the LMStore HTTP API. No VS Code imports, so it can be
// tested in plain Node.

export type Row = Record<string, unknown>

export interface QueryResult {
  rows: Row[]
  stats?: { rows_returned?: number; execution_time_ms?: number }
}

export interface ProjectInfo {
  slug: string
  name: string
  org?: string
  role?: string
}

export interface Me {
  principal: string
  admin: boolean
  user?: { email: string; name?: string } | null
  projects: ProjectInfo[]
}

export class ApiError extends Error {
  constructor(
    public status: number,
    message: string,
  ) {
    super(message)
  }
}

type Fetch = typeof fetch

export class LmstoreClient {
  readonly baseUrl: string

  constructor(
    baseUrl: string,
    private apiKey: string | undefined,
    private fetchImpl: Fetch = fetch,
  ) {
    this.baseUrl = baseUrl.replace(/\/+$/, '')
  }

  private async request<T>(path: string, init: RequestInit = {}): Promise<T> {
    const headers: Record<string, string> = { Accept: 'application/json' }
    if (init.body) headers['Content-Type'] = 'application/json'
    if (this.apiKey) headers.Authorization = `Bearer ${this.apiKey}`
    let response: Response
    try {
      response = await this.fetchImpl(`${this.baseUrl}${path}`, { ...init, headers })
    } catch (e) {
      throw new ApiError(0, `cannot reach ${this.baseUrl}: ${e instanceof Error ? e.message : String(e)}`)
    }
    const text = await response.text()
    let body: unknown = undefined
    try {
      body = text ? JSON.parse(text) : undefined
    } catch {
      body = undefined
    }
    if (!response.ok) {
      const b = body as { details?: string; error?: string } | undefined
      const message = b?.details || b?.error || text || response.statusText
      throw new ApiError(response.status, `${response.status}: ${message}`)
    }
    return body as T
  }

  /** Server health (no key needed). */
  health(): Promise<unknown> {
    return this.request('/health')
  }

  /** Who the key is and which projects it reads. */
  me(): Promise<Me> {
    return this.request('/api/auth/me')
  }

  /** Run LMQL in a project (or the key's own project). */
  query(lmql: string, project?: string): Promise<QueryResult> {
    const body: Record<string, string> = { query: lmql }
    if (project) body.project = project
    return this.request('/query', { method: 'POST', body: JSON.stringify(body) })
  }
}
