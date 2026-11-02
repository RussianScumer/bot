import type { Router } from 'vue-router'

type WebApp = Window['Telegram']['WebApp']

// Скрипт Telegram может не загрузиться (офлайн, блокировка), поэтому весь доступ идёт через tg().
function tg(): WebApp | undefined {
  return window.Telegram?.WebApp
}

// Подпись запуска для заголовка Authorization; вне Telegram пусто.
export function initData(): string {
  return tg()?.initData ?? ''
}

// Переносит themeParams в CSS-переменные --tg-theme-* и выставляет схему.
function applyTheme(app: WebApp): void {
  for (const [key, value] of Object.entries(app.themeParams)) {
    if (typeof value === 'string') {
      document.documentElement.style.setProperty('--tg-theme-' + key.replaceAll('_', '-'), value)
    }
  }
  document.documentElement.dataset.scheme = app.colorScheme
}

export function initTelegram(router: Router): void {
  const app = tg()
  if (!app) return // в обычном браузере приложение тоже работает

  app.ready()
  app.expand()
  applyTheme(app)
  app.onEvent('themeChanged', () => applyTheme(app))

  // history.state.back пуст на первой записи (например, при открытии по глубокой ссылке).
  const goBack = () => {
    if (window.history.state?.back) router.back()
    else router.replace({ name: 'home' })
  }
  app.BackButton.onClick(goBack)
  router.afterEach((to) => (to.meta.root ? app.BackButton.hide() : app.BackButton.show()))
}
