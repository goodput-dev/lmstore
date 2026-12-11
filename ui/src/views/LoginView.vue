<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api, ApiError } from '../api/client'
import { refreshSession, session } from '../api/session'

const route = useRoute()
const router = useRouter()

const mode = ref<'login' | 'signup'>('login')
const email = ref('')
const password = ref('')
const name = ref('')
const error = ref('')
const busy = ref(false)

const signupOpen = computed(() => !!session.config?.signup)
const deviceLogin = computed(() => !!session.config?.device_login)

onMounted(async () => {
  if (!session.config) await refreshSession().catch(() => false)
  // Already signed in (or auth disabled): go straight in.
  if (session.me) router.replace(String(route.query.next ?? '/traces'))
})

async function submit() {
  error.value = ''
  busy.value = true
  try {
    if (mode.value === 'login') await api.login(email.value, password.value)
    else await api.signup(email.value, password.value, name.value)
    await refreshSession()
    router.replace(String(route.query.next ?? '/traces'))
  } catch (e) {
    error.value = e instanceof ApiError ? e.message : String(e)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <div class="wrap">
    <form class="card login" @submit.prevent="submit">
      <div class="brand">
        <svg viewBox="0 0 32 32" width="32" height="32" aria-hidden="true">
          <rect width="32" height="32" rx="7" fill="#1e293b" />
          <path d="M8 9h4v11h8v4H8z" fill="#38bdf8" />
          <circle cx="22" cy="12" r="3" fill="#a78bfa" />
        </svg>
        <div>
          <h1>LMStore</h1>
          <div class="muted">Traces, sessions and spend for AI applications</div>
        </div>
      </div>

      <div v-if="mode === 'signup'" class="field">
        <label for="name">Name</label>
        <input id="name" v-model="name" autocomplete="name" />
      </div>
      <div class="field">
        <label for="email">Email</label>
        <input id="email" v-model="email" type="email" autocomplete="username" required />
      </div>
      <div class="field">
        <label for="password">Password</label>
        <input
          id="password"
          v-model="password"
          type="password"
          :autocomplete="mode === 'login' ? 'current-password' : 'new-password'"
          minlength="8"
          required
        />
      </div>

      <div v-if="error" class="error-box" role="alert">{{ error }}</div>

      <button class="primary" type="submit" :disabled="busy">
        {{ busy ? 'Please wait…' : mode === 'login' ? 'Sign in' : 'Create account' }}
      </button>

      <button
        type="button"
        class="goodput"
        :disabled="!deviceLogin"
        :title="deviceLogin ? '' : 'Coming soon'"
      >
        Login with Goodput <span v-if="!deviceLogin" class="pill">soon</span>
      </button>

      <div v-if="signupOpen" class="switch muted">
        <template v-if="mode === 'login'">
          No account? <button type="button" class="link" @click="mode = 'signup'">Create one</button>
        </template>
        <template v-else>
          Have an account? <button type="button" class="link" @click="mode = 'login'">Sign in</button>
        </template>
      </div>
    </form>
  </div>
</template>

<style scoped>
.wrap {
  min-height: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 24px;
  background: radial-gradient(1200px 600px at 20% 10%, #13233a 0%, var(--bg) 60%);
}
.login {
  width: 360px;
  display: flex;
  flex-direction: column;
  gap: 14px;
  padding: 28px;
}
.brand {
  display: flex;
  gap: 12px;
  align-items: center;
  margin-bottom: 8px;
}
.field input {
  width: 100%;
}
.goodput {
  display: flex;
  justify-content: center;
  gap: 8px;
  align-items: center;
}
.switch {
  text-align: center;
  font-size: 13px;
}
</style>
