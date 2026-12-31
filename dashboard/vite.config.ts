import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import { fileURLToPath, URL } from 'node:url'
import { readFileSync } from 'node:fs'

const pkg = JSON.parse(
  readFileSync(fileURLToPath(new URL('./package.json', import.meta.url)), 'utf-8'),
) as { version: string }

export default defineConfig({
  base: '/',
  plugins: [vue()],
  define: {
    __APP_VERSION__: JSON.stringify(pkg.version),
  },
  resolve: {
    alias: {
      '@': fileURLToPath(new URL('./src', import.meta.url)),
    },
  },
  server: {
    port: 5173,
    proxy: {
      '/api': {
        target: 'http://127.0.0.1:8080',
        changeOrigin: true,
        // Required so job/pipeline log streams survive Vite → manager proxying.
        // Without this, WS upgrades fail or leave half-open sockets that can
        // starve the browser connection pool after manager restart.
        ws: true,
      },
    },
  },
  build: {
    outDir: 'dist',
    assetsDir: 'assets',
    rollupOptions: {
      output: {
        // The heavy editor/terminal/graph stacks are shared across routes
        // (YAML editor, live logs, topology). Pin each stack to one chunk so
        // every lazy route that pulls it reuses the same download instead of
        // inlining copies into its own route chunk. (Function form: the
        // object form was removed in the rolldown-based Vite.)
        manualChunks(id: string) {
          if (!id.includes('node_modules')) return undefined
          if (id.includes('@codemirror') || id.includes('/codemirror/') || id.includes('@lezer')) {
            return 'codemirror'
          }
          if (id.includes('@xterm')) return 'xterm'
          if (id.includes('@vue-flow') || id.includes('/dagre/') || id.includes('@dagrejs')) {
            return 'flow'
          }
          if (
            /node_modules\/(vue|@vue\/+|vue-router|pinia|axios|radix-vue|@vueuse)\//.test(id)
          ) {
            return 'vendor'
          }
          return undefined
        },
      },
    },
  },
})
