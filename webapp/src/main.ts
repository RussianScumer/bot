import { createApp } from 'vue'
import { createPinia } from 'pinia'
import './style.css'
import App from './App.vue'
import { router } from './router'
import { initTelegram } from './telegram'

const app = createApp(App).use(createPinia()).use(router)
// До mount, чтобы afterEach увидел первую навигацию.
initTelegram(router)
app.mount('#app')
