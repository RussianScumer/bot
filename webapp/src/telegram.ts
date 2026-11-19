import { onScopeDispose, readonly, ref, toValue, watchEffect } from 'vue'
import type { MaybeRefOrGetter, Ref } from 'vue'
import type { Router } from 'vue-router'

type WebApp = Window['Telegram']['WebApp']

// Скрипт Telegram может не загрузиться (офлайн, блокировка), поэтому весь доступ идёт через tg().
// В обычном браузере скрипт тоже создаёт WebApp, но с пустым initData: это не Telegram.
function tg(): WebApp | undefined {
  const app = window.Telegram?.WebApp
  return app?.initData ? app : undefined
}

// Вне Telegram MainButton нет, и экраны показывают свою кнопку.
export function inTelegram(): boolean {
  return tg() !== undefined
}

// Подпись запуска для заголовка Authorization; вне Telegram пусто.
// В `pnpm dev` вне Telegram берётся подпись из VITE_DEV_INIT_DATA (pnpm dev:auth).
export function initData(): string {
  const real = tg()?.initData
  if (real) return real
  return import.meta.env.DEV ? (import.meta.env.VITE_DEV_INIT_DATA ?? '') : ''
}

// Запуск из Telegram определяется не только по адресу. SDK сохраняет параметры
// запуска (tgWebAppData, tgWebAppVersion, …) в sessionStorage под ключом
// '__telegram__initParams' и при перезагрузке страницы восстанавливает из него
// недостающие ключи — наш hash-роутер к этому моменту уже стёр tgWebAppData
// из адреса (catch-all → home → редирект по роли с replace: true). Ключ стабилен:
// SDK читает и пишет его через window.Telegram.Utils.sessionStorageGet/Set.
// Поэтому проверяем адрес ИЛИ сохранённые параметры — как сам SDK.
export function launchedFromTelegram(): boolean {
  if (/tgWebAppData=/.test(location.href)) return true
  try {
    const raw = sessionStorage.getItem('__telegram__initParams')
    if (!raw) return false
    const params: unknown = JSON.parse(raw)
    if (params === null || typeof params !== 'object') return false
    const data = (params as Record<string, unknown>).tgWebAppData
    return typeof data === 'string' && data !== ''
  } catch {
    // Приватный режим может запрещать sessionStorage, значение может быть битым.
    return false
  }
}

// Переносит themeParams в CSS-переменные --tg-theme-* и выставляет схему Bootstrap (data-bs-theme).
function applyTheme(app: WebApp): void {
  for (const [key, value] of Object.entries(app.themeParams)) {
    if (typeof value === 'string') {
      document.documentElement.style.setProperty('--tg-theme-' + key.replaceAll('_', '-'), value)
    }
  }
  document.documentElement.dataset.bsTheme = app.colorScheme
}

export function initTelegram(router: Router): void {
  // BackButton следит за навигацией, даже если скрипт Telegram ещё грузится.
  router.afterEach((to) => {
    const app = tg()
    if (!app) return
    if (to.meta.root || backSuppressed) app.BackButton.hide()
    else app.BackButton.show()
  })
  const app = tg()
  if (app) {
    setup(app, router)
    return
  }
  // Скрипт подключён async и страницу не задерживает. Вне Telegram он не нужен;
  // при запуске из Telegram (адрес или сохранённые параметры) настраиваемся после его загрузки.
  if (!launchedFromTelegram()) return
  document
    .querySelector('script[src*="telegram-web-app"]')
    ?.addEventListener('load', () => {
      const loaded = tg()
      if (loaded) setup(loaded, router)
    })
}

/// Настройка Mini App: готовность, размер, тема и кнопка «назад».
function setup(app: WebApp, router: Router): void {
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
}

// На экране фатальной ошибки BackButton скрыт и не показывается при навигации.
let backSuppressed = false

export function suppressBackButton(on: boolean): void {
  backSuppressed = on
  if (on) tg()?.BackButton.hide()
}

export function haptic(kind: 'success' | 'error'): void {
  const app = tg()
  if (app && app.isVersionAtLeast('6.1')) app.HapticFeedback.notificationOccurred(kind)
}

export function confirm(text: string): Promise<boolean> {
  const app = tg()
  if (app && app.isVersionAtLeast('6.2')) {
    return new Promise((resolve) => app.showConfirm(text, (ok) => resolve(ok)))
  }
  return Promise.resolve(window.confirm(text))
}

export function close(): void {
  tg()?.close()
}

// Внешние ссылки (трансляция) — через Telegram, иначе WebView может открыть их внутри приложения.
export function openLink(url: string): void {
  const app = tg()
  if (app) app.openLink(url)
  else window.open(url, '_blank', 'noopener')
}

// Ссылки t.me (например, окно «Переслать») — внутри Telegram, не в браузере.
export function openTelegramLink(url: string): void {
  const app = tg()
  if (app) app.openTelegramLink(url)
  else window.open(url, '_blank', 'noopener')
}

// MainButton у Telegram один: при смене экрана setup нового идёт раньше dispose старого,
// поэтому прячет кнопку только тот, кто ею владеет.
let owner: symbol | null = null

export function useMainButton(
  text: MaybeRefOrGetter<string>,
  onClick: () => unknown,
  enabled: MaybeRefOrGetter<boolean> = true,
): { busy: Readonly<Ref<boolean>> } {
  const me = Symbol()
  const busy = ref(false)
  const app = tg()
  if (!app) return { busy: readonly(busy) }

  // Telegram игнорирует промис обработчика, поэтому ошибки onClick ловим здесь;
  // экраны сами показывают свои ошибки внутри onClick.
  const handler = async () => {
    if (owner !== me) return
    if (busy.value || !toValue(enabled)) return
    busy.value = true
    app.MainButton.showProgress(false)
    try {
      await onClick()
    } catch (e) {
      console.error(e)
      haptic('error')
    } finally {
      busy.value = false
      if (owner === me) app.MainButton.hideProgress()
    }
  }
  app.MainButton.onClick(handler)
  owner = me
  watchEffect(() => {
    if (owner !== me) return
    app.MainButton.setText(toValue(text))
    if (toValue(enabled) && !busy.value) app.MainButton.enable()
    else app.MainButton.disable()
    app.MainButton.show()
  })
  onScopeDispose(() => {
    app.MainButton.offClick(handler)
    if (owner === me) {
      owner = null
      app.MainButton.hideProgress()
      app.MainButton.hide()
    }
  })
  return { busy: readonly(busy) }
}
