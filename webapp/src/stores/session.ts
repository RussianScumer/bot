// Кто открыл приложение (GET /api/me), экран входа в браузере и фатальная ошибка на весь экран.
import { computed, ref } from 'vue'
import { defineStore } from 'pinia'
import { api, ApiError, errorText } from '../api'
import { initData, launchedFromTelegram, telegramReady } from '../telegram'
import type { Me } from '../types'

export const useSessionStore = defineStore('session', () => {
  const me = ref<Me | null>(null)
  const fatal = ref<string | null>(null)
  const needLogin = ref(false)
  const isTutor = computed(() => me.value?.role === 'tutor')
  const isParent = computed(() => me.value?.role === 'parent')
  let pending: Promise<Me | null> | null = null

  /** Одна попытка сохранения пояса на загрузку страницы; см. withTimezone. */
  let tzTried = false

  /**
   * Пояс устройства — один раз за загрузку страницы, только ученику или родителю без
   * сохранённого пояса. Ответ (tz и today) сливается в Me только целиком: неполный
   * ответ оставляет Me как есть. Любой сбой молча оставляет серверный запасной пояс.
   */
  async function withTimezone(value: Me): Promise<Me> {
    if (value.tz_set || (value.role !== 'student' && value.role !== 'parent')) return value
    if (tzTried) return value
    tzTried = true // до первого await: параллельный вызов уже не отправит вторую запись
    let zone = ''
    try {
      zone = Intl.DateTimeFormat().resolvedOptions().timeZone ?? ''
    } catch {
      return value
    }
    if (!zone) return value
    try {
      const saved = await api.setMyTimezone(zone)
      if (typeof saved.tz !== 'string' || saved.tz === '') return value
      if (typeof saved.today !== 'string' || saved.today === '') return value
      return { ...value, tz: saved.tz, today: saved.today, tz_set: true }
    } catch {
      return value
    }
  }

  function fail(err: unknown): void {
    // В обычном браузере 401 — повод показать экран входа, а не фатальную ошибку.
    // Запуск из Telegram (адрес или сохранённые SDK параметры, см. launchedFromTelegram):
    // там поведение прежнее — фатальная ошибка.
    const browser = initData() === '' && !launchedFromTelegram()
    if (browser && err instanceof ApiError && err.status === 401) {
      me.value = null
      needLogin.value = true
      return
    }
    fatal.value = errorText(err)
  }

  /** Первая загрузка (GET /api/me и, при первом входе, PUT пояса); при фатальной ошибке или экране входа не повторяет. */
  function load(): Promise<Me | null> {
    if (me.value) return Promise.resolve(me.value)
    if (fatal.value || needLogin.value) return Promise.resolve(null)
    // При запуске из Telegram ждём SDK (ограниченно, см. telegramReady), чтобы
    // первый /api/me ушёл с подписью: initData появляется только после загрузки
    // async-скрипта. Вне Telegram telegramReady разрешается сразу — без ожидания.
    pending ??= telegramReady()
      .then(() => api.me())
      .then(withTimezone)
      .then(
        (value) => (me.value = value),
        (err: unknown) => {
          fail(err)
          return null
        },
      )
      .finally(() => {
        pending = null
      })
    return pending
  }

  /** После успешного входа: снова пустить load() к /api/me. */
  function retry(): void {
    needLogin.value = false
  }

  /** Свежий /api/me после смены пароля или привязки Telegram (id мог измениться).
   *  Возвращает ошибку, чтобы вызывающий мог сохранить свой более точный текст отказа. */
  async function refresh(): Promise<ApiError | null> {
    // Пока идёт первая загрузка, её результат — самый свежий: не публикуем Me раньше времени.
    if (pending) {
      await pending
      return null
    }
    try {
      me.value = await withTimezone(await api.me())
      return null
    } catch (err) {
      fail(err)
      return err instanceof ApiError ? err : null
    }
  }

  /** Выход браузерной сессии: сервер стирает cookie, экран входа показывается сразу. */
  async function logout(): Promise<void> {
    try {
      await api.logout()
    } catch {
      // Сервер недоступен — локально всё равно выходим.
    }
    me.value = null
    needLogin.value = true
  }

  return { me, fatal, needLogin, isTutor, isParent, load, fail, retry, refresh, logout }
})
