import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { defineConfig } from 'vite'
import vue from '@vitejs/plugin-vue'
import {
  API_PROXY_CONTEXT,
  BOT_DEV_INIT_DATA,
  DEV_AUTH_FILE,
  isAllowedDevHost,
  isApiPath,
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
const devCredentialMode = devInitData !== ''

export default defineConfig({
  base: '/',
  cacheDir: `node_modules/.vite-${port}`,
  // Never load stale .env files (notably legacy .env.development.local with client dev auth).
  envDir: false,
  envPrefix: 'VITE_',
  plugins: [
    vue(),
    {
      name: 'dev-auth-proxy-guard',
      configureServer(server) {
        server.middlewares.use((req, res, next) => {
          const apiRequest = isApiPath(req.url)
          // In dev-credential mode the proxy is the only auth injector: drop any client
          // Authorization before proxying, for every /api request. Outside this mode, keep
          // genuine Telegram tma (and other supported) Authorization headers intact.
          if (apiRequest && devCredentialMode) delete req.headers.authorization
          const invalidHost = !isAllowedDevHost(req.headers.host, port)
          const untrustedApi =
            apiRequest && isDefinitelyUntrustedDevRequest(req.headers, port, req.method)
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
    strictPort: true,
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
        '**/.dev-auth.local.*',
      ],
    },
    proxy: {
      [API_PROXY_CONTEXT]: {
        target: 'http://127.0.0.1:8080',
        changeOrigin: false,
        configure(proxy) {
          proxy.on('proxyReq', (proxyReq, req) => {
            if (!devCredentialMode) return
            proxyReq.removeHeader('authorization')
            if (shouldInjectDevAuth(req.headers, port, req.method)) {
              proxyReq.setHeader('Authorization', `tma ${devInitData}`)
            }
          })
        },
      },
    },
  },
})
