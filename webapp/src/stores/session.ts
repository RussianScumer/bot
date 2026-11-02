// Кто открыл приложение (GET /api/me) и фатальная ошибка на весь экран.
import { computed, ref } from 'vue'
import { defineStore } from 'pinia'
import { api, errorText } from '../api'
import type { Me } from '../types'

export const useSessionStore = defineStore('session', () => {
  const me = ref<Me | null>(null)
  const fatal = ref<string | null>(null)
  const isTutor = computed(() => me.value?.role === 'tutor')
  let pending: Promise<Me | null> | null = null

  function fail(err: unknown): void {
    fatal.value = errorText(err)
  }

  /** Один запрос на всё время жизни приложения; после фатальной ошибки не повторяет. */
  function load(): Promise<Me | null> {
    if (me.value) return Promise.resolve(me.value)
    if (fatal.value) return Promise.resolve(null)
    pending ??= api.me().then(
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

  return { me, fatal, isTutor, load, fail }
})
