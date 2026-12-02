<script setup lang="ts">
import { ref } from 'vue'
import { api, errorText } from '../api'
import { useAction, type Note } from '../action'
import { useSessionStore } from '../stores/session'
import { openTelegramLink } from '../telegram'
import type { Child } from '../types'

const children = ref<Child[] | null>(null)
const error = ref<string | null>(null)

async function load(): Promise<void> {
  error.value = null
  try {
    children.value = (await api.parentChildren()).children
  } catch (err) {
    error.value = errorText(err)
  }
}
load()

// Смена пароля: только у входа по паролю (login != null).
const session = useSessionStore()
const { busy, run } = useAction()
const current = ref('')
const newPassword = ref('')
const repeat = ref('')
const note = ref<Note | null>(null)

async function changePassword(): Promise<void> {
  const len = [...newPassword.value].length
  if (len < 8 || len > 128) {
    note.value = { text: 'Новый пароль — от 8 до 128 символов', ok: false }
    return
  }
  if (newPassword.value !== repeat.value) {
    note.value = { text: 'Пароли не совпадают', ok: false }
    return
  }
  await run(note, async () => {
    await api.changePassword(current.value, newPassword.value)
    current.value = newPassword.value = repeat.value = ''
    return 'Пароль изменён'
  })
}

// Привязка Telegram: только у синтетического отрицательного id web-аккаунта.
const linkNote = ref<Note | null>(null)

async function linkTelegram(): Promise<void> {
  await run(linkNote, async () => {
    const res = await api.telegramLink()
    openTelegramLink(res.url)
    return 'Ссылка открыта в Telegram: нажмите Start в боте, затем «Обновить» здесь.'
  })
}

async function refreshMe(): Promise<void> {
  await session.refresh()
  if (session.me && session.me.id >= 0) linkNote.value = null
}
</script>

<template>
  <main class="parent-children container py-3">
    <h1 class="h4 mb-3">Мои дети</h1>
    <p v-if="children === null && error === null" class="text-body-secondary">Загрузка…</p>
    <template v-if="error !== null">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <template v-if="children !== null && children.length === 0">
      <p class="text-body-secondary">Детей пока нет.</p>
      <p class="text-body-secondary small">Попросите репетитора привязать детей к вашему аккаунту.</p>
    </template>
    <div v-if="children !== null && children.length > 0" class="list-group">
      <RouterLink
        v-for="c in children"
        :key="c.id"
        :to="{ name: 'parent-child', params: { id: c.id } }"
        class="list-group-item list-group-item-action d-flex justify-content-between gap-2"
      >
        <span>{{ c.name }}</span>
        <span class="text-body-secondary"><i class="bi bi-arrow-right" aria-hidden="true"></i></span>
      </RouterLink>
    </div>
    <section v-if="session.me && session.me.login !== null">
      <h2 class="h6 text-uppercase mt-4 mb-2">Сменить пароль</h2>
      <form class="vstack gap-2" @submit.prevent="changePassword">
        <input v-model="current" type="password" class="form-control" placeholder="Текущий пароль" autocomplete="current-password" />
        <input v-model="newPassword" type="password" class="form-control" placeholder="Новый пароль" autocomplete="new-password" />
        <input v-model="repeat" type="password" class="form-control" placeholder="Повторите новый пароль" autocomplete="new-password" />
        <button type="submit" class="btn btn-outline-primary btn-sm" :disabled="busy || !current || !newPassword || !repeat">Сменить пароль</button>
        <p v-if="note" class="mb-0" :class="note.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ note.text }}</p>
      </form>
      <div v-if="session.me && session.me.id < 0" class="mt-2">
        <button type="button" class="btn btn-outline-primary btn-sm" :disabled="busy" @click="linkTelegram">Привязать Telegram</button>
        <button v-if="linkNote && linkNote.ok" type="button" class="btn btn-outline-secondary btn-sm ms-2" @click="refreshMe">Обновить</button>
        <p v-if="linkNote" class="mb-0 mt-2" :class="linkNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ linkNote.text }}</p>
      </div>
    </section>
  </main>
</template>