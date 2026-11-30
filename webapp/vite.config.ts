import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'

export default defineConfig({
  base: '/',
  plugins: [vue()],
  css: { preprocessorOptions: { scss: { api: 'modern-compiler', silenceDeprecations: ['import'] } } },
  server: { proxy: { '/api': 'http://localhost:8080' } },
})
