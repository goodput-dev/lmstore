/// <reference types="vitest/config" />
import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'

// `npm run dev` proxies API calls to a running `lmstore server`
// (LMSTORE_URL, default http://127.0.0.1:8080).
const target = (globalThis as { process?: { env: Record<string, string | undefined> } }).process?.env.LMSTORE_URL ?? 'http://127.0.0.1:8080'

export default defineConfig({
  base: '/ui/',
  plugins: [vue()],
  server: {
    proxy: {
      '/api': target,
      '/query': target,
      '/health': target,
    },
  },
  build: {
    outDir: 'dist',
    emptyOutDir: true,
    chunkSizeWarningLimit: 600,
  },
  test: {
    environment: 'jsdom',
    include: ['src/**/*.spec.ts'],
  },
})
