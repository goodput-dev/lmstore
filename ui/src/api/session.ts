// Who is signed in, and which project the UI is looking at.
import { reactive } from 'vue'
import { api, ApiError, type AuthConfig, type Me, type Project } from './client'

const PROJECT_KEY = 'lmstore.project'

function stored(): string | null {
  try {
    return globalThis.localStorage?.getItem(PROJECT_KEY) ?? null
  } catch {
    return null
  }
}

export const session = reactive({
  loaded: false,
  config: null as AuthConfig | null,
  me: null as Me | null,
  project: stored(),
})

export function currentProject(): Project | undefined {
  return session.me?.projects.find((p) => p.slug === session.project)
}

/** Authentication is off (`--no-auth`): there are no projects and queries read all stored data. */
export function authDisabled(): boolean {
  return session.config?.auth_enabled === false
}

/** True when the views can query: a project is selected, or authentication is off. */
export function canQuery(): boolean {
  return Boolean(session.project) || authDisabled()
}

/** What the current queries read, for page subtitles. */
export function scopeLabel(): string {
  return session.project ?? (authDisabled() ? 'all stored data' : 'no project')
}

export function selectProject(slug: string | null) {
  session.project = slug
  try {
    globalThis.localStorage?.setItem(PROJECT_KEY, slug ?? '')
  } catch {
    // storage unavailable: keep the choice for this page only
  }
}

/** Load the auth config and the signed-in caller. Returns false when not signed in. */
export async function refreshSession(): Promise<boolean> {
  session.config = await api.authConfig().catch(() => null)
  try {
    session.me = await api.me()
  } catch (e) {
    session.me = null
    session.loaded = true
    if (e instanceof ApiError && e.status === 401) return false
    throw e
  }
  const projects = session.me.projects
  if (!projects.some((p) => p.slug === session.project)) {
    selectProject(projects[0]?.slug ?? null)
  }
  session.loaded = true
  return true
}

export async function signOut() {
  await api.logout().catch(() => undefined)
  session.me = null
}
