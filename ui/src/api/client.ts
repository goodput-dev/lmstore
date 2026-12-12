// HTTP client for the LMStore server the UI is served from. The session
// cookie travels with same-origin requests; the selected project is sent
// with every query so sources that name no project read it.

export class ApiError extends Error {
  constructor(
    public status: number,
    message: string,
    public code?: string,
  ) {
    super(message)
  }
}

export type RoleName = 'viewer' | 'member' | 'admin' | 'owner'

export interface User {
  id: string
  email: string
  name: string
  server_admin: boolean
  created_at: string
}

export interface Project {
  id: string
  org_id: string
  slug: string
  name: string
  org: string
  role: RoleName
  created_at: string
}

export interface OrgSummary {
  id: string
  slug: string
  name: string
  role: RoleName
}

export interface Me {
  principal: 'open' | 'admin_key' | 'user' | 'api_key'
  admin: boolean
  user: User | null
  orgs: OrgSummary[]
  projects: Project[]
}

export interface AuthConfig {
  auth_enabled: boolean
  accounts: boolean
  signup: boolean
  device_login: boolean
}

export interface StoredKey {
  id: string
  project_id: string
  name: string
  kind: 'ingest' | 'api'
  role?: 'viewer' | 'member'
  display_prefix: string
  created_at: string
  revoked_at: string | null
}

export interface QueryResult {
  rows: Record<string, unknown>[]
  stats: { rows_returned: number; segments_scanned: number; execution_time_ms: number }
}

export interface Usage {
  project: string
  quota: Record<string, number | null>
  days: { day: string; queries: number; ingest_requests: number }[]
}

type Fetch = typeof fetch

let fetcher: Fetch = (...args) => fetch(...args)

/** Replace the transport (tests). */
export function setFetch(f: Fetch) {
  fetcher = f
}

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  const headers: Record<string, string> = { Accept: 'application/json' }
  const init: RequestInit = { method, credentials: 'same-origin', headers }
  if (body !== undefined) {
    headers['Content-Type'] = 'application/json'
    init.body = JSON.stringify(body)
  }
  const response = await fetcher(path, init)
  const text = await response.text()
  let data: any = null
  if (text) {
    try {
      data = JSON.parse(text)
    } catch {
      data = text
    }
  }
  if (!response.ok) {
    const message =
      (data && typeof data === 'object' && (data.details || data.error?.message || data.error)) ||
      response.statusText ||
      `HTTP ${response.status}`
    throw new ApiError(response.status, String(message), data?.code)
  }
  return data as T
}

const enc = encodeURIComponent

export const api = {
  authConfig: () => request<AuthConfig>('GET', '/api/auth/config'),
  me: () => request<Me>('GET', '/api/auth/me'),
  login: (email: string, password: string) => request<{ user: User }>('POST', '/api/auth/login', { email, password }),
  signup: (email: string, password: string, name = '') =>
    request<{ user: User }>('POST', '/api/auth/signup', { email, password, name }),
  logout: () => request<void>('POST', '/api/auth/logout'),
  deviceStart: () => request<unknown>('POST', '/api/auth/device/start'),

  createOrg: (slug: string, name = '') => request<OrgSummary>('POST', '/api/orgs', { slug, name }),
  createProject: (org: string, slug: string, name = '') =>
    request<Project>('POST', `/api/orgs/${enc(org)}/projects`, { slug, name }),
  members: (org: string) => request<{ user: User; role: RoleName }[]>('GET', `/api/orgs/${enc(org)}/members`),
  setMember: (org: string, email: string, role: RoleName) =>
    request<void>('PUT', `/api/orgs/${enc(org)}/members`, { email, role }),

  keys: (project: string) => request<StoredKey[]>('GET', `/api/projects/${enc(project)}/keys`),
  createKey: (project: string, name: string, kind: 'ingest' | 'api', role?: 'viewer' | 'member') =>
    request<StoredKey & { key: string }>('POST', `/api/projects/${enc(project)}/keys`, { name, kind, role }),
  revokeKey: (project: string, id: string) =>
    request<StoredKey>('DELETE', `/api/projects/${enc(project)}/keys/${enc(id)}`),
  usage: (project: string, days = 14) => request<Usage>('GET', `/api/projects/${enc(project)}/usage?days=${days}`),

  query: (query: string, project?: string | null) =>
    request<QueryResult>('POST', '/query', project ? { query, project } : { query }),
  explain: (query: string) => request<{ plan: string }>('POST', '/query/explain', { query }),
}
