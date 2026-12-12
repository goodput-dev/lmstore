<script setup lang="ts">
import { computed } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { selectProject, session, signOut } from './api/session'

const route = useRoute()
const router = useRouter()

const shell = computed(() => !route.meta.public && !!session.me)
const nav = [
  { to: '/traces', label: 'Traces' },
  { to: '/sessions', label: 'Sessions' },
  { to: '/query', label: 'LMQL' },
  { to: '/spend', label: 'Spend & tokens' },
  { to: '/projects', label: 'Projects & keys' },
]

const who = computed(() => {
  const me = session.me
  if (!me) return ''
  if (me.user) return me.user.email
  return me.principal === 'open' ? 'Local mode (no auth)' : 'Admin key'
})

async function logout() {
  await signOut()
  router.push({ name: 'login' })
}

function onProject(e: Event) {
  selectProject((e.target as HTMLSelectElement).value || null)
}
</script>

<template>
  <div v-if="shell" class="shell">
    <aside class="side">
      <div class="brand">
        <svg viewBox="0 0 32 32" width="22" height="22" aria-hidden="true">
          <rect width="32" height="32" rx="7" fill="#1e293b" />
          <path d="M8 9h4v11h8v4H8z" fill="#38bdf8" />
          <circle cx="22" cy="12" r="3" fill="#a78bfa" />
        </svg>
        <span>LMStore</span>
      </div>
      <div class="project">
        <label for="project-picker">Project</label>
        <select id="project-picker" :value="session.project ?? ''" @change="onProject">
          <option v-if="!session.me?.projects.length" value="">No projects</option>
          <option v-for="p in session.me?.projects" :key="p.id" :value="p.slug">{{ p.org }} / {{ p.slug }}</option>
        </select>
      </div>
      <nav>
        <RouterLink v-for="item in nav" :key="item.to" :to="item.to" class="nav-item">{{ item.label }}</RouterLink>
      </nav>
      <div class="spacer" />
      <div class="me">
        <div class="who" :title="who">{{ who }}</div>
        <button v-if="session.me?.user" class="link" @click="logout">Sign out</button>
      </div>
    </aside>
    <main class="main">
      <RouterView :key="`${session.project}`" />
    </main>
  </div>
  <RouterView v-else />
</template>

<style scoped>
.shell {
  display: grid;
  grid-template-columns: 220px 1fr;
  height: 100%;
}
.side {
  display: flex;
  flex-direction: column;
  gap: 18px;
  padding: 16px 12px;
  background: var(--surface);
  border-right: 1px solid var(--border);
}
.brand {
  display: flex;
  align-items: center;
  gap: 8px;
  font-weight: 700;
  font-size: 16px;
  padding: 0 6px;
}
.project {
  padding: 0 6px;
}
.project select {
  width: 100%;
}
nav {
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.nav-item {
  color: var(--text-2);
  padding: 7px 10px;
  border-radius: 6px;
}
.nav-item:hover {
  background: var(--surface-2);
  text-decoration: none;
  color: var(--text);
}
.nav-item.router-link-active {
  background: var(--surface-2);
  color: var(--text);
}
.spacer {
  flex: 1;
}
.me {
  padding: 0 6px;
  font-size: 12px;
  color: var(--text-2);
}
.who {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  margin-bottom: 4px;
}
.main {
  overflow: auto;
}
</style>
