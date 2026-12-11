import { ref, shallowRef } from 'vue'
import { api, type QueryResult } from '../api/client'
import { session } from '../api/session'

/** Run LMQL in the selected project, tracking loading and errors. */
export function useQuery() {
  const loading = ref(false)
  const error = ref('')
  const result = shallowRef<QueryResult | null>(null)

  async function run(query: string): Promise<QueryResult | null> {
    loading.value = true
    error.value = ''
    try {
      result.value = await api.query(query, session.project)
      return result.value
    } catch (e) {
      error.value = e instanceof Error ? e.message : String(e)
      result.value = null
      return null
    } finally {
      loading.value = false
    }
  }

  return { loading, error, result, run }
}
