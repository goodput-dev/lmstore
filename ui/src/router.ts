import { createRouter, createWebHistory, type RouteRecordRaw } from 'vue-router'
import { refreshSession, session } from './api/session'

export const routes: RouteRecordRaw[] = [
  { path: '/login', name: 'login', component: () => import('./views/LoginView.vue'), meta: { public: true } },
  { path: '/', redirect: '/traces' },
  { path: '/traces', name: 'traces', component: () => import('./views/TracesView.vue') },
  { path: '/traces/:id', name: 'trace', component: () => import('./views/TraceView.vue'), props: true },
  { path: '/sessions', name: 'sessions', component: () => import('./views/SessionsView.vue') },
  { path: '/sessions/:id', name: 'session', component: () => import('./views/SessionView.vue'), props: true },
  { path: '/query', name: 'query', component: () => import('./views/QueryView.vue') },
  { path: '/spend', name: 'spend', component: () => import('./views/SpendView.vue') },
  { path: '/projects', name: 'projects', component: () => import('./views/ProjectsView.vue') },
  { path: '/:pathMatch(.*)*', redirect: '/traces' },
]

export const router = createRouter({
  history: createWebHistory('/ui/'),
  routes,
})

router.beforeEach(async (to) => {
  if (!session.loaded) {
    const signedIn = await refreshSession().catch(() => false)
    if (!signedIn && !to.meta.public) return { name: 'login', query: { next: to.fullPath } }
  } else if (!session.me && !to.meta.public) {
    return { name: 'login', query: { next: to.fullPath } }
  }
  return true
})
