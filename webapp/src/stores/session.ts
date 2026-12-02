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

  /** Один запрос на всё время жизни приложения; при фатальной ошибке или экране входа не повторяет. */
  function load(): Promise<Me | null> {
    if (me.value) return Promise.resolve(me.value)
    if (fatal.value || needLogin.value) return Promise.resolve(null)
    // При запуске из Telegram ждём SDK (ограниченно, см. telegramReady), чтобы
    // первый /api/me ушёл с подписью: initData появляется только после загрузки
    // async-скрипта. Вне Telegram telegramReady разрешается сразу — без ожидания.
    pending ??= telegramReady().then(() => api.me()).then(
      (value) => (me.value = value),
      (err: unknown) => {
        fail(err)
        return null
      },
    ).finally(() => {
      pending = null
    })
    return pending
  }

  /** После успешного входа: снова пустить load() к /api/me. */
  function retry(): void {
    needLogin.value = false
  }

  /** Свежий /api/me после смены пароля или привязки Telegram (id мог измениться). */
  async function refresh(): Promise<void> {
    try {
      me.value = await api.me()
    } catch (err) {
      fail(err)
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
