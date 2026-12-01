import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'

// `make dev` runs two vite instances (tutor and student) from this directory.
// Sharing one deps-optimizer cache makes them overwrite each other's metadata
// (their env differs, so the cache hash never matches): every re-optimize after
// a UI edit triggers "config has changed" + full reload in the other instance,
// in a loop. Own cache per port keeps them independent.
const portArg = process.argv.indexOf('--port')
const port =
  portArg !== -1
    ? process.argv[portArg + 1]
    : (process.argv.find((a) => a.startsWith('--port='))?.slice('--port='.length) ?? '5173')

export default defineConfig({
  base: '/',
  cacheDir: `node_modules/.vite-${port}`,
  plugins: [vue()],
  // Bootstrap 5.3 source emits these sass deprecations; silenced, not patched (outline §2/Risks).
  css: { preprocessorOptions: { scss: { api: 'modern-compiler', silenceDeprecations: ['import', 'if-function', 'global-builtin', 'color-functions'] } } },
  server: { proxy: { '/api': 'http://localhost:8080' } },
})
