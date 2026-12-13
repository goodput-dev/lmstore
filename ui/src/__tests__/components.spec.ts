import { flushPromises, mount } from '@vue/test-utils'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { createMemoryHistory, createRouter } from 'vue-router'
import { setFetch } from '../api/client'
import { session } from '../api/session'
import BarList from '../components/BarList.vue'
import ResultsTable from '../components/ResultsTable.vue'
import Waterfall from '../components/Waterfall.vue'
import WindowPicker from '../components/WindowPicker.vue'
import { buildWaterfall, toSpanRow } from '../lib/tree'
import LoginView from '../views/LoginView.vue'
import QueryView from '../views/QueryView.vue'
import TracesView from '../views/TracesView.vue'

function json(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
}

function router() {
  return createRouter({
    history: createMemoryHistory('/ui/'),
    routes: [
      { path: '/login', component: LoginView, meta: { public: true } },
      { path: '/traces', component: TracesView },
      { path: '/traces/:id', component: { template: '<div>trace</div>' } },
      { path: '/projects', component: { template: '<div>projects</div>' } },
    ],
  })
}

const me = {
  principal: 'user',
  admin: false,
  user: { id: 'u1', email: 'a@example.com', name: 'A', server_admin: false, created_at: '' },
  orgs: [{ id: 'o', slug: 'acme', name: 'Acme', role: 'owner' }],
  projects: [{ id: 'p', org_id: 'o', slug: 'alpha', name: 'alpha', org: 'acme', role: 'owner', created_at: '' }],
}

beforeEach(() => {
  session.loaded = false
  session.me = null
  session.config = null
  session.project = null
})

describe('Waterfall', () => {
  it('renders one row per span, indented by depth, and emits selection', async () => {
    const base = Date.parse('2026-01-01T00:00:00Z')
    const mk = (id: string, parent: string | null, name: string, s: number, d: number, attrs = {}) =>
      toSpanRow({
        'span.span_id': id,
        'span.parent_id': parent,
        'span.name': name,
        'span.start_time': new Date(base + s).toISOString(),
        'span.end_time': new Date(base + s + d).toISOString(),
        'span.status': 'ok',
        ...attrs,
      })
    const rows = buildWaterfall([
      mk('r', null, 'invoke_agent', 0, 1000),
      mk('c', 'r', 'chat gpt-4o', 100, 400, { 'span.attributes.gen_ai.request.model': 'gpt-4o' }),
    ])
    const w = mount(Waterfall, { props: { rows, selected: 'r' } })
    const items = w.findAll('.wf-row')
    expect(items).toHaveLength(2)
    expect(items[0].classes()).toContain('selected')
    expect(items[1].find('.name').attributes('style')).toContain('padding-left: 18px')
    expect(items[1].text()).toContain('gpt-4o')
    expect(items[1].find('.bar').attributes('style')).toContain('left: 10%')
    await items[1].trigger('click')
    expect(w.emitted('select')?.[0]).toEqual(['c'])
  })
})

describe('ResultsTable', () => {
  it('shows the union of columns and nulls', () => {
    const w = mount(ResultsTable, { props: { rows: [{ a: 1, b: 'x' }, { a: 2, c: null }] } })
    expect(w.findAll('th').map((t) => t.text())).toEqual(['a', 'b', 'c'])
    expect(w.findAll('td.null').length).toBeGreaterThan(0)
    expect(w.find('td.num').text()).toBe('1')
  })
})

describe('BarList and WindowPicker', () => {
  it('scales bars to the largest value', () => {
    const w = mount(BarList, {
      props: { items: [{ label: 'gpt-4o', value: 200 }, { label: 'mini', value: 50 }], format: String },
    })
    const fills = w.findAll('.fill')
    expect(fills[0].attributes('style')).toContain('width: 100%')
    expect(fills[1].attributes('style')).toContain('width: 25%')
  })
  it('emits the chosen window', async () => {
    const w = mount(WindowPicker, { props: { modelValue: '24h' } })
    await w.findAll('button')[0].trigger('click')
    expect(w.emitted('update:modelValue')?.[0]).toEqual(['1h'])
  })
})

describe('LoginView', () => {
  it('signs in and loads the session', async () => {
    const calls: string[] = []
    let signedIn = false
    setFetch(vi.fn(async (url: RequestInfo | URL, init?: RequestInit) => {
      const u = String(url)
      calls.push(`${init?.method} ${u}`)
      if (u === '/api/auth/config') return json({ auth_enabled: true, accounts: true, signup: false, device_login: false })
      if (u === '/api/auth/me') return signedIn ? json(me) : json({ error: 'no' }, 401)
      if (u === '/api/auth/login') {
        const body = JSON.parse(String(init?.body))
        if (body.password !== 'right password') return json({ error: 'Wrong email or password.' }, 401)
        signedIn = true
        return json({ user: me.user })
      }
      return json({ rows: [], stats: {} })
    }) as typeof fetch)
    const r = router()
    r.push('/login')
    await r.isReady()
    const w = mount(LoginView, { global: { plugins: [r] } })
    await flushPromises()
    expect(w.text()).toContain('Login with Goodput')
    expect(w.find('button.goodput').attributes('disabled')).toBeDefined()

    await w.find('#email').setValue('a@example.com')
    await w.find('#password').setValue('wrong password')
    await w.find('form').trigger('submit')
    await flushPromises()
    expect(w.find('[role=alert]').text()).toContain('Wrong email or password')

    await w.find('#password').setValue('right password')
    await w.find('form').trigger('submit')
    await flushPromises()
    expect(session.me?.user?.email).toBe('a@example.com')
    expect(session.project).toBe('alpha')
    expect(calls).toContain('POST /api/auth/login')
  })
})

describe('TracesView', () => {
  it('joins trace summaries with root spans', async () => {
    session.me = me as never
    session.project = 'alpha'
    session.loaded = true
    const bodies: unknown[] = []
    setFetch(vi.fn(async (_url: RequestInfo | URL, init?: RequestInit) => {
      const body = JSON.parse(String(init?.body))
      bodies.push(body)
      if (body.query.includes('summarize')) {
        return json({
          rows: [{ 'span.trace_id': 't1', span_count: 3, errors: 1, started: '2026-01-01T00:00:00Z', ended: '2026-01-01T00:00:02Z' }],
          stats: { rows_returned: 1, segments_scanned: 1, execution_time_ms: 1 },
        })
      }
      return json({
        rows: [{ 'span.trace_id': 't1', 'span.name': 'invoke_agent support-bot', 'span.resource.service_name': 'support-agent' }],
        stats: { rows_returned: 1, segments_scanned: 1, execution_time_ms: 1 },
      })
    }) as typeof fetch)
    const r = router()
    const w = mount(TracesView, { global: { plugins: [r] } })
    await flushPromises()
    expect(bodies.every((b) => (b as { project: string }).project === 'alpha')).toBe(true)
    const text = w.text()
    expect(text).toContain('invoke_agent support-bot')
    expect(text).toContain('support-agent')
    expect(text).toContain('1 error')
    expect(text).toContain('2.00s')
  })
})

describe('TracesView without authentication', () => {
  it('lists traces from all stored data', async () => {
    session.config = { auth_enabled: false, accounts: true, signup: true, device_login: false } as never
    session.me = { principal: 'open', admin: true, user: null, orgs: [], projects: [] } as never
    const bodies: unknown[] = []
    setFetch(vi.fn(async (_url: RequestInfo | URL, init?: RequestInit) => {
      bodies.push(JSON.parse(String(init?.body)))
      return json({ rows: [], stats: { rows_returned: 0, segments_scanned: 0, execution_time_ms: 1 } })
    }) as typeof fetch)
    const w = mount(TracesView, { global: { plugins: [router()] } })
    await flushPromises()
    expect(bodies.length).toBeGreaterThan(0)
    expect(bodies.every((b) => !('project' in (b as object)))).toBe(true)
    expect(w.text()).toContain('traces in all stored data')
    expect(w.text()).not.toContain('Pick or create a project')
  })
})

describe('QueryView', () => {
  it('runs LMQL in the selected project and shows rows', async () => {
    session.me = me as never
    session.project = 'alpha'
    let sent: { query: string; project: string } | null = null
    setFetch(vi.fn(async (_url: RequestInfo | URL, init?: RequestInit) => {
      sent = JSON.parse(String(init?.body))
      return json({ rows: [{ 'span.name': 'chat', n: 4 }], stats: { rows_returned: 1, segments_scanned: 2, execution_time_ms: 5 } })
    }) as typeof fetch)
    const w = mount(QueryView, { global: { plugins: [router()] } })
    await w.find('textarea').setValue('from spans() | limit 1')
    await w.find('button.primary').trigger('click')
    await flushPromises()
    expect(sent).toEqual({ query: 'from spans() | limit 1', project: 'alpha' })
    expect(w.text()).toContain('1 rows · 5 ms · 2 segments')
    expect(w.findAll('td').map((t) => t.text())).toEqual(['chat', '4'])
  })

  it('reads all stored data when authentication is off', async () => {
    session.config = { auth_enabled: false, accounts: true, signup: true, device_login: false } as never
    session.me = { principal: 'open', admin: true, user: null, orgs: [], projects: [] } as never
    let sent: unknown = null
    setFetch(vi.fn(async (_url: RequestInfo | URL, init?: RequestInit) => {
      sent = JSON.parse(String(init?.body))
      return json({ rows: [], stats: { rows_returned: 0, segments_scanned: 0, execution_time_ms: 1 } })
    }) as typeof fetch)
    const w = mount(QueryView, { global: { plugins: [router()] } })
    expect(w.find('.sub').text()).toBe('Authentication is off: queries read all stored data.')
    await w.find('textarea').setValue('from spans() | limit 1')
    await w.find('button.primary').trigger('click')
    await flushPromises()
    expect(sent).toEqual({ query: 'from spans() | limit 1' })
  })

  it('shows query errors', async () => {
    session.project = 'alpha'
    setFetch(vi.fn(async () => json({ error: 'Parse error', code: 'PARSE_ERROR', details: 'unexpected token' }, 400)) as typeof fetch)
    const w = mount(QueryView, { global: { plugins: [router()] } })
    await w.find('button.primary').trigger('click')
    await flushPromises()
    expect(w.find('.error-box').text()).toBe('unexpected token')
  })
})
