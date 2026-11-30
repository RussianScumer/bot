import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'

export default defineConfig({
  base: '/',
  plugins: [vue()],
  // Bootstrap 5.3 source emits these sass deprecations; silenced, not patched (outline §2/Risks).
  css: { preprocessorOptions: { scss: { api: 'modern-compiler', silenceDeprecations: ['import', 'if-function', 'global-builtin', 'color-functions'] } } },
  server: { proxy: { '/api': 'http://localhost:8080' } },
})
