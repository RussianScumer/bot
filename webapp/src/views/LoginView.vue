<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api, errorText } from '../api'
import { useSessionStore } from '../stores/session'
import { initData, launchedFromTelegram, openTelegramLink } from '../telegram'
import type { AuthInfo, WidgetUser } from '../types'

declare global {
  interface Window {
    onTelegramAuth?: (user: WidgetUser) => void
  }
}

const route = useRoute()
const router = useRouter()
const session = useSessionStore()
// Один компонент на оба маршрута входа: vue-router переиспользует экземпляр.
const isLink = computed(() => route.name === 'login-link')

// Форма пароля — только в обычном браузере, ровно как в stores/session.ts:19.
const browser = computed(() => initData() === '' && !launchedFromTelegram())
const loginPhone = ref('')
const loginPassword = ref('')

const info = ref<AuthInfo | null>(null)
const error = ref<string | null>(null)
const busy = ref(false)
const widgetHost = ref<HTMLElement | null>(null)
// В onUnmounted template-ref уже null, поэтому узел для очистки запоминаем здесь.
let host: HTMLElement | null = null

/** После успешного входа: свежий /api/me и корень роли. */
async function enter(): Promise<void> {
  session.retry()
  const me = await session.load()
  if (me) await router.replace({ name: me.role === 'tutor' ? 'week' : 'my' })
}

async function exchange(): Promise<void> {
  busy.value = true
  error.value = null
  try {
    await api.authLink(String(route.params.token))
    await enter()
  } catch (err) {
    error.value = errorText(err)
  } finally {
    busy.value = false
  }
}

async function onAuth(user: WidgetUser): Promise<void> {
  if (busy.value) return
  busy.value = true
  error.value = null
  try {
    await api.authTelegram(user)
    await enter()
  } catch (err) {
    error.value = errorText(err)
  } finally {
    busy.value = false
  }
}

async function loginByPassword(): Promise<void> {
  if (busy.value) return
  busy.value = true
  error.value = null
  try {
    await api.authPassword(loginPhone.value.trim(), loginPassword.value)
    await enter()
  } catch (err) {
    error.value = errorText(err)
  } finally {
    busy.value = false
  }
}

function mountWidget(botUsername: string): void {
  const el = widgetHost.value
  if (!el) return
  // data-onauth выполняется в глобальной области: регистрируем колбэк до вставки скрипта.
  window.onTelegramAuth = (user) => void onAuth(user)
  const script = document.createElement('script')
  script.async = true
  script.src = 'https://telegram.org/js/telegram-widget.js?22'
  script.setAttribute('data-telegram-login', botUsername)
  script.setAttribute('data-size', 'large')
  script.setAttribute('data-onauth', 'onTelegramAuth(user)')
  script.addEventListener('error', () => {
    error.value = 'Не удалось загрузить виджет Telegram. Войдите через бота.'
  })
  el.appendChild(script)
}

async function loadInfo(): Promise<void> {
  error.value = null
  info.value = null
  try {
    const value = await api.authInfo()
    info.value = value
    if (value.bot_username) mountWidget(value.bot_username)
  } catch (err) {
    error.value = errorText(err)
  }
}

function openBot(): void {
  const name = info.value?.bot_username
  if (name) openTelegramLink(`https://t.me/${name}?start=weblogin`)
}

function toLogin(): void {
  void router.replace({ name: 'login' })
}

onMounted(() => {
  host = widgetHost.value
  if (isLink.value) void exchange()
  else void loadInfo()
})

// Переход login ↔ login-link переиспользует компонент: сбрасываем режим и виджет.
// flush: 'post' — чтобы template-ref указывал на DOM новой ветки.
watch(isLink, (link) => {
  host?.replaceChildren()
  delete window.onTelegramAuth
  host = widgetHost.value
  info.value = null
  error.value = null
  busy.value = false
  loginPhone.value = ''
  loginPassword.value = ''
  if (link) void exchange()
  else void loadInfo()
}, { flush: 'post' })

onUnmounted(() => {
  delete window.onTelegramAuth
  host?.replaceChildren()
})
</script>

<template>
  <main class="login container py-4 text-center">
    <h1 class="h4 mb-3">Вход в приложение</h1>
    <template v-if="isLink">
      <p v-if="busy" class="text-body-secondary">Выполняется вход…</p>
      <template v-if="error !== null">
        <p class="alert alert-danger">{{ error }}</p>
        <button type="button" class="btn btn-primary" @click="toLogin">Войти другим способом</button>
      </template>
    </template>
    <template v-else>
      <p class="text-body-secondary mb-3">Войдите через Telegram, чтобы открыть приложение в браузере</p>
      <p v-if="info === null && error === null" class="text-body-secondary">Загрузка…</p>
      <div ref="widgetHost" class="d-flex justify-content-center mb-3"></div>
      <p v-if="info !== null && info.bot_username === null" class="text-body-secondary">Вход в браузере пока не настроен</p>
      <button v-if="info?.bot_username" type="button" class="btn btn-outline-primary" @click="openBot">Войти через бота</button>
      <template v-if="browser">
        <h2 class="h6 text-uppercase text-body-secondary mt-4 mb-2">Вход по паролю</h2>
        <form class="vstack gap-2" @submit.prevent="loginByPassword">
          <input class="form-control" v-model="loginPhone" placeholder="Телефон (логин)" autocomplete="username" inputmode="tel">
          <input class="form-control" type="password" v-model="loginPassword" placeholder="Пароль" autocomplete="current-password">
          <button type="submit" class="btn btn-primary" :disabled="busy || !loginPhone.trim() || !loginPassword">Войти</button>
        </form>
      </template>
      <p v-if="busy" class="text-body-secondary mt-3 mb-0">Выполняется вход…</p>
      <p v-if="error !== null" class="alert alert-danger mt-3 mb-0">{{ error }}</p>
      <button v-if="error !== null && info === null" type="button" class="btn btn-outline-secondary btn-sm mt-2" @click="loadInfo">Повторить</button>
    </template>
  </main>
</template>
