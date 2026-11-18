import { createApp } from 'vue'
import { createPinia } from 'pinia'
import 'bootstrap/dist/css/bootstrap.min.css'
import './style.css'
import App from './App.vue'
import { router } from './router'
import { setAuthFailureHandler } from './api'
import { useSessionStore } from './stores/session'
import { inTelegram, initTelegram } from './telegram'

// Виджет входа привязан к site.*: app.* в обычном браузере перенаправляем туда,
// сохраняя hash-путь. tgWebAppData в адресе — запуск из Telegram: скрипт WebApp
// грузится async и initData может ещё не быть, поэтому проверяем и адрес
// (тот же приём, что в initTelegram).
if (!inTelegram() && !/tgWebAppData=/.test(location.href) && location.hostname === 'app.vasiavoron.ru') {
  location.replace('https://site.vasiavoron.ru/' + location.hash)
} else {
  const app = createApp(App).use(createPinia()).use(router)
  setAuthFailureHandler((err) => useSessionStore().fail(err))
  // До mount, чтобы afterEach увидел первую навигацию.
  initTelegram(router)
  app.mount('#app')
}
