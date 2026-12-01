import { onScopeDispose, readonly, ref, toValue, watchEffect } from 'vue'
import type { MaybeRefOrGetter, Ref } from 'vue'
import type { Router } from 'vue-router'
import { setEffectiveTheme, storedTheme } from './theme'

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

// Декодирование как в SDK (urlSafeDecode): «+» → %20, затем decodeURIComponent;
// при ошибке возвращаем строку с уже заменёнными «+». Точность обязательна:
// сервер проверяет HMAC по декодированным парам initData (src/web/auth.rs).
function urlSafeDecode(value: string): string {
  try {
    value = value.replace(/\+/g, '%20')
    return decodeURIComponent(value)
  } catch {
    return value
  }
}

// Hash-роутер стирает параметры запуска Telegram при первой же навигации
// (catch-all → home → редирект по роли с replace: true), а async-скрипт SDK
// на медленной мобильной сети загружается позже и читает уже пустой hash.
// Поэтому синхронно сохраняем параметры запуска в кэш sessionStorage самого
// SDK ('__telegram__initParams'): при загрузке SDK дополняет из него
// недостающие ключи и получает initData, тему и версию. Этот модуль
// выполняется при импорте — раньше тела main.ts и app.use(router), где
// vue-router начинает первую навигацию, так что hash ещё цел.
function captureLaunchParams(): void {
  try {
    const hash = location.hash.replace(/^#/, '')
    if (!hash.includes('tgWebApp')) return
    const captured: Record<string, string> = {}
    for (const pair of hash.split(/[&;]/)) {
      const eq = pair.indexOf('=')
      if (eq <= 0) continue
      const key = urlSafeDecode(pair.slice(0, eq))
      if (!key.startsWith('tgWebApp')) continue
      const value = urlSafeDecode(pair.slice(eq + 1))
      if (value !== '') captured[key] = value
    }
    if (Object.keys(captured).length === 0) return
    const raw = sessionStorage.getItem('__telegram__initParams')
    const parsed: unknown = raw ? JSON.parse(raw) : null
    const stored: Record<string, unknown> =
      parsed !== null && typeof parsed === 'object' ? (parsed as Record<string, unknown>) : {}
    let added = false
    for (const [key, value] of Object.entries(captured)) {
      // Не затираем то, что SDK уже сохранил: он мог загрузиться раньше нас.
      if (!(key in stored)) {
        stored[key] = value
        added = true
      }
    }
    if (added) sessionStorage.setItem('__telegram__initParams', JSON.stringify(stored))
  } catch {
    // Приватный режим может запрещать sessionStorage, JSON может быть битым:
    // молча работаем как раньше — SDK прочитает hash сам, если успеет.
  }
}
captureLaunchParams()

// Ключи --tg-theme-*, записанные applyTheme. При расхождении сохранённого
// выбора с темой Telegram убираем только их: SDK-переменные (например,
// --tg-viewport-stable-height, читается в main.scss) трогать нельзя.
const writtenThemeKeys = new Set<string>()

// Переносит themeParams в CSS-переменные --tg-theme-* и выставляет схему
// Bootstrap. Сохранённый выбор (theme.ts) главнее темы Telegram: при
// расхождении убираем записанные --tg-theme-*, чтобы island-запасные
// выбранной схемы из main.scss §3 победили; иначе пишем как раньше.
function applyTheme(app: WebApp): void {
  const override = storedTheme()
  const style = document.documentElement.style
  if (override !== null && override !== app.colorScheme) {
    for (const prop of writtenThemeKeys) style.removeProperty(prop)
    writtenThemeKeys.clear()
  } else {
    for (const [key, value] of Object.entries(app.themeParams)) {
      if (typeof value === 'string') {
        const prop = '--tg-theme-' + key.replaceAll('_', '-')
        style.setProperty(prop, value)
        writtenThemeKeys.add(prop)
      }
    }
  }
  setEffectiveTheme(override ?? app.colorScheme)
}

// Повторный прогон моста после ручного переключения (toggleTheme):
// вне Telegram или до загрузки SDK делать нечего.
export function refreshTheme(): void {
  const app = tg()
  if (app) applyTheme(app)
}

// Сколько ждём async-скрипт SDK при запуске из Telegram, прежде чем уйти
// в прежнее поведение (запрос без подписи → 401 → фатальная ошибка).
const SDK_WAIT_MS = 8000

// Первый запрос с подписью ждёт SDK только при запуске из Telegram и только
// ограниченное время. Вне Telegram (и в pnpm dev) ждать нечего — страница
// не должна зависеть от telegram.org (коммит ab2e491). Если скрипт уже
// загрузился (быстрый ПК), tg() непуст и ожидания нет. По load/error/таймауту
// разрешаемся безусловно: дальше initData() читает живой SDK, а при его
// отсутствии запрос уйдёт без подписи — как раньше.
export function telegramReady(): Promise<void> {
  if (!launchedFromTelegram() || tg()) return Promise.resolve()
  return new Promise((resolve) => {
    const script = document.querySelector('script[src*="telegram-web-app"]')
    script?.addEventListener('load', () => resolve(), { once: true })
    script?.addEventListener('error', () => resolve(), { once: true })
    setTimeout(resolve, SDK_WAIT_MS)
  })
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
