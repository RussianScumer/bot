import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import {
  BOT_DEV_INIT_DATA,
  DEV_AUTH_FILE,
  isAllowedDevHost,
  isDefinitelyUntrustedDevRequest,
  readDevAuth,
  shouldInjectDevAuth,
} from './scripts/dev-auth-lib.mjs'

// `make dev` runs three vite instances (tutor, student, parent) from this directory.
// Sharing one deps-optimizer cache makes them overwrite each other's metadata
// (their env differs, so the cache hash never matches): every re-optimize after
// a UI edit triggers "config has changed" + full reload in the other instance,
// in a loop. Own cache per port keeps them independent.
const portArg = process.argv.indexOf('--port')
const port =
  portArg !== -1
    ? process.argv[portArg + 1]
    : (process.argv.find((a) => a.startsWith('--port='))?.slice('--port='.length) ?? '5173')

const webappDir = dirname(fileURLToPath(import.meta.url))
// Server-only dev credential: read in the Node config process, never exposed via VITE_* or define.
const devInitData =
  process.env[BOT_DEV_INIT_DATA] ??
  readDevAuth(join(webappDir, DEV_AUTH_FILE))[BOT_DEV_INIT_DATA] ??
  ''

function isApiPath(url: string | undefined): boolean {
  const path = (url ?? '').split('?')[0]
  return path === '/api' || path.startsWith('/api/')
}

export default defineConfig({
  base: '/',
  cacheDir: `node_modules/.vite-${port}`,
  envPrefix: 'VITE_',
  plugins: [
    vue(),
    {
      name: 'dev-auth-proxy-guard',
      configureServer(server) {
        server.middlewares.use((req, res, next) => {
          const invalidHost = !isAllowedDevHost(req.headers.host, port)
          const untrustedApi =
            isApiPath(req.url) && isDefinitelyUntrustedDevRequest(req.headers, port, req.method)
          if (invalidHost || untrustedApi) {
            res.statusCode = 403
            res.setHeader('Content-Type', 'text/plain; charset=utf-8')
            res.end('Forbidden\n')
            return
          }
          next()
        })
      },
    },
  ],
  // Bootstrap 5.3 source emits these sass deprecations; silenced, not patched (outline §2/Risks).
  css: { preprocessorOptions: { scss: { api: 'modern-compiler', silenceDeprecations: ['import', 'if-function', 'global-builtin', 'color-functions'] } } },
  server: {
    host: '127.0.0.1',
    allowedHosts: ['localhost', '127.0.0.1', '[::1]'],
    fs: {
      deny: [
        '.env',
        '.env.*',
        '*.{crt,pem,key,p12,pfx,cer,der}',
        '.npmrc',
        '.yarnrc.yml',
        '**/.git/**',
        '**/.dev-auth.local',
      ],
    },
    proxy: {
      '/api': {
        target: 'http://127.0.0.1:8080',
        changeOrigin: false,
        configure(proxy) {
          proxy.on('proxyReq', (proxyReq, req) => {
            proxyReq.removeHeader('authorization')
            if (devInitData && shouldInjectDevAuth(req.headers, port, req.method)) {
              proxyReq.setHeader('Authorization', `tma ${devInitData}`)
            }
          })
        },
      },
    },
  },
})
