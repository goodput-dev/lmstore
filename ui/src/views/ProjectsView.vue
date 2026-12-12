<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { api, type RoleName, type StoredKey, type Usage, type User } from '../api/client'
import { currentProject, refreshSession, selectProject, session } from '../api/session'
import { formatTime, relativeTime } from '../lib/format'

const project = computed(() => currentProject())
const canManageKeys = computed(() => !!project.value && ['member', 'admin', 'owner'].includes(project.value.role))
const isOrgAdmin = computed(() => !!project.value && ['admin', 'owner'].includes(project.value.role))

const keys = ref<StoredKey[]>([])
const members = ref<{ user: User; role: RoleName }[]>([])
const usage = ref<Usage | null>(null)
const error = ref('')
const created = ref<{ key: string; kind: string } | null>(null)
const copied = ref(false)

const keyName = ref('')
const keyKind = ref<'ingest' | 'api'>('ingest')
const keyRole = ref<'viewer' | 'member'>('viewer')

const newOrg = ref('')
const newProjectOrg = ref('')
const newProject = ref('')
const memberEmail = ref('')
const memberRole = ref<RoleName>('viewer')

const origin = typeof window !== 'undefined' ? window.location.origin : ''

async function load() {
  error.value = ''
  keys.value = []
  members.value = []
  usage.value = null
  const p = project.value
  if (!p) return
  try {
    const [k, m, u] = await Promise.all([
      canManageKeys.value ? api.keys(p.slug) : Promise.resolve([]),
      api.members(p.org).catch(() => []),
      api.usage(p.slug, 7).catch(() => null),
    ])
    keys.value = k
    members.value = m
    usage.value = u
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  }
}

async function guard(fn: () => Promise<unknown>) {
  error.value = ''
  try {
    await fn()
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  }
}

const createKey = () =>
  guard(async () => {
    const p = project.value!
    const k = await api.createKey(p.slug, keyName.value || keyKind.value, keyKind.value, keyKind.value === 'api' ? keyRole.value : undefined)
    created.value = { key: k.key, kind: k.kind }
    copied.value = false
    keyName.value = ''
    await load()
  })

const revoke = (k: StoredKey) =>
  guard(async () => {
    if (!confirm(`Revoke key "${k.name}"? Clients using it stop working.`)) return
    await api.revokeKey(project.value!.slug, k.id)
    await load()
  })

const createOrg = () =>
  guard(async () => {
    await api.createOrg(newOrg.value)
    newProjectOrg.value = newOrg.value
    newOrg.value = ''
    await refreshSession()
  })

const createProject = () =>
  guard(async () => {
    const org = newProjectOrg.value || project.value?.org || session.me?.orgs[0]?.slug
    if (!org) throw new Error('Create an organization first.')
    const p = await api.createProject(org, newProject.value)
    newProject.value = ''
    await refreshSession()
    selectProject(p.slug)
  })

const addMember = () =>
  guard(async () => {
    await api.setMember(project.value!.org, memberEmail.value, memberRole.value)
    memberEmail.value = ''
    await load()
  })

async function copy(text: string) {
  await navigator.clipboard?.writeText(text)
  copied.value = true
}

const otelSnippet = computed(() =>
  created.value
    ? `OTEL_EXPORTER_OTLP_ENDPOINT=${origin.replace(/:\d+$/, ':4318')}\nOTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer ${created.value.key}"`
    : '',
)

onMounted(load)
watch(() => session.project, load)
</script>

<template>
  <div class="page">
    <div class="page-head">
      <div>
        <h1>Projects &amp; keys</h1>
        <div class="sub">Each project is a separate data space. Keys belong to one project.</div>
      </div>
    </div>

    <div v-if="error" class="error-box" style="margin-bottom: 16px">{{ error }}</div>

    <div class="grid cols-2">
      <div class="card">
        <h2>Your projects</h2>
        <table class="data">
          <thead>
            <tr><th>Project</th><th>Organization</th><th>Role</th><th /></tr>
          </thead>
          <tbody>
            <tr v-for="p in session.me?.projects" :key="p.id">
              <td><b>{{ p.slug }}</b> <span v-if="p.name !== p.slug" class="faint">{{ p.name }}</span></td>
              <td class="muted">{{ p.org }}</td>
              <td><span class="pill">{{ p.role }}</span></td>
              <td>
                <span v-if="p.slug === session.project" class="pill ok">selected</span>
                <button v-else class="link" @click="selectProject(p.slug)">Select</button>
              </td>
            </tr>
          </tbody>
        </table>
        <div v-if="!session.me?.projects.length" class="empty">No projects yet.</div>

        <form class="row form" @submit.prevent="createProject">
          <select v-if="(session.me?.orgs.length ?? 0) > 1" v-model="newProjectOrg" aria-label="Organization">
            <option value="">{{ project?.org ?? session.me?.orgs[0]?.slug }}</option>
            <option v-for="o in session.me?.orgs" :key="o.id" :value="o.slug">{{ o.slug }}</option>
          </select>
          <input v-model="newProject" placeholder="new-project" pattern="[a-z0-9][a-z0-9_\-]*" required aria-label="New project name" />
          <button type="submit">Create project</button>
        </form>
        <form class="row form" @submit.prevent="createOrg">
          <input v-model="newOrg" placeholder="new-organization" pattern="[a-z0-9][a-z0-9_\-]*" required aria-label="New organization name" />
          <button type="submit">Create organization</button>
        </form>
      </div>

      <div class="card">
        <h2>Usage of {{ project?.slug ?? '–' }} (7 days)</h2>
        <table v-if="usage" class="data">
          <thead>
            <tr><th>Day</th><th class="num">Queries</th><th class="num">Ingest requests</th></tr>
          </thead>
          <tbody>
            <tr v-for="d in usage.days" :key="d.day">
              <td class="muted">{{ d.day }}</td>
              <td class="num">{{ d.queries }}</td>
              <td class="num">{{ d.ingest_requests }}</td>
            </tr>
          </tbody>
        </table>
        <div v-if="usage" class="faint quota">
          Daily quota: {{ usage.quota.queries_per_day ?? 'unlimited' }} queries ·
          {{ usage.quota.ingest_requests_per_day ?? 'unlimited' }} ingest requests
        </div>
      </div>
    </div>

    <div v-if="project" class="card" style="margin-top: 16px">
      <div class="row">
        <h2 style="margin: 0">Keys for {{ project.slug }}</h2>
      </div>
      <p class="muted">
        <b>Ingest keys</b> send OTLP traces, logs and metrics into this project and nothing else.
        <b>API keys</b> query it (viewer) or also ingest (member).
      </p>

      <div v-if="created" class="created">
        <div><b>Copy this {{ created.kind }} key now.</b> It is not shown again.</div>
        <div class="row" style="margin-top: 8px">
          <code class="secret">{{ created.key }}</code>
          <button @click="copy(created.key)">{{ copied ? 'Copied' : 'Copy' }}</button>
          <button class="link" @click="created = null">Done</button>
        </div>
        <pre v-if="created.kind === 'ingest'" class="snippet mono">{{ otelSnippet }}</pre>
      </div>

      <form v-if="canManageKeys" class="row form" @submit.prevent="createKey">
        <input v-model="keyName" placeholder="Key name, e.g. claude-code" aria-label="Key name" />
        <select v-model="keyKind" aria-label="Key type">
          <option value="ingest">Ingest key</option>
          <option value="api">API key</option>
        </select>
        <select v-if="keyKind === 'api'" v-model="keyRole" aria-label="API key role">
          <option value="viewer">viewer (query)</option>
          <option value="member">member (query + ingest)</option>
        </select>
        <button class="primary" type="submit">Create key</button>
      </form>
      <div v-else class="faint">You need the member role to manage keys.</div>

      <table v-if="keys.length" class="data" style="margin-top: 12px">
        <thead>
          <tr><th>Name</th><th>Type</th><th>Key</th><th>Created</th><th>Status</th><th /></tr>
        </thead>
        <tbody>
          <tr v-for="k in keys" :key="k.id">
            <td>{{ k.name }}</td>
            <td><span class="pill">{{ k.kind === 'api' ? `api · ${k.role}` : 'ingest' }}</span></td>
            <td class="mono muted">{{ k.display_prefix }}…</td>
            <td class="muted" :title="formatTime(k.created_at)">{{ relativeTime(k.created_at) }}</td>
            <td>
              <span v-if="k.revoked_at" class="pill err">revoked</span>
              <span v-else class="pill ok">active</span>
            </td>
            <td><button v-if="!k.revoked_at" class="link danger" @click="revoke(k)">Revoke</button></td>
          </tr>
        </tbody>
      </table>
    </div>

    <div v-if="project" class="card" style="margin-top: 16px">
      <h2>Members of {{ project.org }}</h2>
      <table class="data">
        <thead>
          <tr><th>User</th><th>Role</th></tr>
        </thead>
        <tbody>
          <tr v-for="m in members" :key="m.user.id">
            <td>{{ m.user.name }} <span class="faint">{{ m.user.email }}</span></td>
            <td><span class="pill">{{ m.role }}</span></td>
          </tr>
        </tbody>
      </table>
      <form v-if="isOrgAdmin" class="row form" @submit.prevent="addMember">
        <input v-model="memberEmail" type="email" placeholder="user@example.com" required aria-label="Member email" />
        <select v-model="memberRole" aria-label="Member role">
          <option value="viewer">viewer</option>
          <option value="member">member</option>
          <option value="admin">admin</option>
          <option value="owner">owner</option>
        </select>
        <button type="submit">Add or update member</button>
      </form>
    </div>
  </div>
</template>

<style scoped>
.form {
  margin-top: 12px;
}
.form input {
  flex: 1;
}
.quota {
  margin-top: 10px;
  font-size: 12px;
}
.created {
  border: 1px solid #14532d;
  background: #0f1f17;
  border-radius: 6px;
  padding: 12px;
  margin-bottom: 12px;
}
.secret {
  background: var(--bg);
  border: 1px solid var(--border);
  border-radius: 4px;
  padding: 4px 8px;
  word-break: break-all;
}
.snippet {
  margin: 10px 0 0;
  padding: 8px;
  background: var(--bg);
  border-radius: 4px;
  white-space: pre-wrap;
}
</style>
