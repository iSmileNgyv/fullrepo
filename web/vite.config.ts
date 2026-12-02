import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'
import tailwindcss from '@tailwindcss/vite'

// The dev server proxies the backend namespaces. Override the target with
// FULLREPO_SERVER (default http://localhost:8081).
const target = process.env.FULLREPO_SERVER ?? 'http://localhost:8081'

export default defineConfig({
  plugins: [react(), tailwindcss()],
  server: {
    port: 5173,
    proxy: {
      '/api': { target, changeOrigin: false },
      '/auth': { target, changeOrigin: false },
    },
  },
  build: {
    chunkSizeWarningLimit: 1500,
  },
})
