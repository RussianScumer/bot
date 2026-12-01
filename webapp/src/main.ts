import { createApp } from 'vue'
import { createPinia } from 'pinia'
import './styles/main.scss'
import 'bootstrap-icons/font/bootstrap-icons.css'
import App from './App.vue'
import { router } from './router'
import { setAuthFailureHandler } from './api'
import { useSessionStore } from './stores/session'
import { inTelegram, initTelegram, launchedFromTelegram } from './telegram'
import { initTheme } from './theme'

// Виджет входа привязан к site.*: app.* в обычном браузере перенаправляем туда,
// сохраняя hash-путь. Запуск из Telegram виден по адресу или по сохранённым
// SDK параметрам (launchedFromTelegram): скрипт WebApp грузится async, initData
// может ещё не быть, а при перезагрузке tgWebAppData в адресе уже нет.
if (!inTelegram() && !launchedFromTelegram() && location.hostname === 'app.vasiavoron.ru') {
  location.replace('https://site.vasiavoron.ru/' + location.hash)
} else {
  const app = createApp(App).use(createPinia()).use(router)
  setAuthFailureHandler((err) => useSessionStore().fail(err))
  // Тема до mount: сохранённый выбор или OS-схема красят страницу сразу;
  // внутри Telegram без выбора тему применит setup() после загрузки SDK.
  initTheme(inTelegram() || launchedFromTelegram())
  // До mount, чтобы afterEach увидел первую навигацию.
  initTelegram(router)
  app.mount('#app')
}
