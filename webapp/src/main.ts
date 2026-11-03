import { createApp } from 'vue'
import { createPinia } from 'pinia'
import 'bootstrap/dist/css/bootstrap.min.css'
import './style.css'
import App from './App.vue'
import { router } from './router'
import { setAuthFailureHandler } from './api'
import { useSessionStore } from './stores/session'
import { initTelegram } from './telegram'

const app = createApp(App).use(createPinia()).use(router)
setAuthFailureHandler((err) => useSessionStore().fail(err))
// До mount, чтобы afterEach увидел первую навигацию.
initTelegram(router)
app.mount('#app')
