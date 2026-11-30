<script setup lang="ts">
import { ref } from 'vue'
import type { Ref } from 'vue'
import { api, errorText } from '../api'
import { moment } from '../format'
import { confirm, haptic, openTelegramLink } from '../telegram'
import BackLink from '../components/BackLink.vue'
import type { Invite, Student, StudentComment } from '../types'

type Note = { text: string; ok: boolean }

// Данные входа, которые показываются один раз (создание или сброс пароля).
type Creds = { name: string; login: string; password: string }

// Лента заметок ученика: раскрывается кнопкой, грузится при первом открытии.
type Feed = { items: StudentComment[] | null; error: string | null; note: Note | null; text: string }

const students = ref<Student[] | null>(null)
const error = ref<string | null>(null)
const busy = ref(false)
const listNote = ref<Note | null>(null)
const addNote = ref<Note | null>(null)
const inviteNote = ref<Note | null>(null)
const copyNote = ref<Note | null>(null)

const user = ref('')
const name = ref('')
const inviteName = ref('')
const inviteNoteText = ref('')
const invite = ref<{ name: string; link: string; expires: string } | null>(null)
const webName = ref('')
const webPhone = ref('')
const webNoteText = ref('')
const webNote = ref<Note | null>(null)
const creds = ref<Creds | null>(null)
const credsCopyNote = ref<Note | null>(null)

const feeds = ref<Record<number, Feed>>({})
const feedOpen = ref<Record<number, boolean>>({})

async function load(): Promise<void> {
  error.value = null
  try {
    students.value = await api.students()
  } catch (err) {
    error.value = errorText(err)
  }
}
load()

// Одно действие за раз; вернёт false, если запрос не удался (текст ошибки уже в note).
async function run(note: Ref<Note | null>, call: () => Promise<string>): Promise<boolean> {
  if (busy.value) return false
  busy.value = true
  try {
    note.value = { text: await call(), ok: true }
    haptic('success')
    return true
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
    haptic('error')
    return false
  } finally {
    busy.value = false
  }
}

async function remove(s: Student): Promise<void> {
  if (busy.value) return
  if (!(await confirm(`Убрать ученика ${s.name} из списка? Уроки в расписании останутся.`))) return
  const ok = await run(listNote, async () => {
    await api.removeStudent(s.id)
    students.value = students.value?.filter((x) => x.id !== s.id) ?? null
    return `Ученик убран: ${s.name}`
  })
  if (!ok) await load()
}

async function add(): Promise<void> {
  await run(addNote, async () => {
    const added = await api.addStudent({ user: user.value.trim(), name: name.value.trim() || null })
    const { delivered, ...student } = added
    if (students.value) {
      const i = students.value.findIndex((x) => x.id === student.id)
      if (i >= 0) students.value[i] = student
      else students.value.push(student)
    }
    user.value = ''
    name.value = ''
    return delivered
      ? `Ученик добавлен: ${student.name}`
      : `Ученик добавлен: ${student.name}, но сообщение ему не доставлено`
  })
}

async function createInvite(): Promise<void> {
  if (busy.value) return
  invite.value = null
  copyNote.value = null
  inviteNote.value = null
  const nameText = inviteName.value.trim()
  await run(inviteNote, async () => {
    const res: Invite = await api.createInvite({
      name: nameText,
      note: inviteNoteText.value.trim() || null,
    })
    invite.value = { name: nameText, ...res }
    inviteName.value = ''
    inviteNoteText.value = ''
    return 'Ссылка готова'
  })
}

async function addWeb(): Promise<void> {
  creds.value = null
  credsCopyNote.value = null
  await run(webNote, async () => {
    const res = await api.addWebStudent({
      name: webName.value.trim(),
      phone: webPhone.value.trim(),
      note: webNoteText.value.trim() || null,
    })
    const { password, ...student } = res
    if (students.value) {
      const i = students.value.findIndex((x) => x.id === student.id)
      if (i >= 0) students.value[i] = student
      else students.value.push(student)
    }
    // Сервер всегда возвращает логин при создании; ?? '' — только для типа.
    creds.value = { name: student.name, login: student.login ?? '', password }
    webName.value = ''
    webPhone.value = ''
    webNoteText.value = ''
    return `Ученик добавлен: ${student.name}`
  })
}

async function resetPassword(s: Student): Promise<void> {
  if (busy.value) return
  if (!(await confirm(`Сбросить пароль ученика ${s.name}? Старый пароль сразу перестанет работать.`))) return
  creds.value = null
  credsCopyNote.value = null
  const ok = await run(listNote, async () => {
    const res = await api.resetStudentPassword(s.id)
    creds.value = { name: s.name, login: s.login ?? '', password: res.password }
    return `Пароль сброшен: ${s.name}. Новый пароль показан ниже.`
  })
  if (!ok) await load()
}

async function loadComments(studentId: number): Promise<void> {
  const feed = feeds.value[studentId]
  feed.error = null
  try {
    feed.items = (await api.studentComments(studentId)).comments
  } catch (err) {
    feed.error = errorText(err)
  }
}

async function toggleComments(s: Student): Promise<void> {
  if (feedOpen.value[s.id]) {
    feedOpen.value[s.id] = false
    return
  }
  feeds.value[s.id] ??= { items: null, error: null, note: null, text: '' }
  feedOpen.value[s.id] = true
  const feed = feeds.value[s.id]
  if (feed.items === null && feed.error === null) await loadComments(s.id)
}

// Зеркало run() выше, но пишет в note ленты (поле объекта, не Ref).
async function runFeed(feed: Feed, call: () => Promise<string>): Promise<boolean> {
  if (busy.value) return false
  busy.value = true
  try {
    feed.note = { text: await call(), ok: true }
    haptic('success')
    return true
  } catch (err) {
    feed.note = { text: errorText(err), ok: false }
    haptic('error')
    return false
  } finally {
    busy.value = false
  }
}

async function addComment(s: Student): Promise<void> {
  const feed = feeds.value[s.id]
  const text = feed.text.trim()
  if (!text) return
  const ok = await runFeed(feed, async () => {
    const added = await api.addStudentComment(s.id, text)
    feed.items = [added, ...(feed.items ?? [])]
    feed.text = ''
    return 'Заметка добавлена'
  })
  if (!ok) await loadComments(s.id)
}

async function deleteComment(s: Student, c: StudentComment): Promise<void> {
  if (busy.value) return
  if (!(await confirm(`Удалить заметку об ученике ${s.name}?`))) return
  const feed = feeds.value[s.id]
  const ok = await runFeed(feed, async () => {
    await api.deleteComment(c.id)
    feed.items = (feed.items ?? []).filter((x) => x.id !== c.id)
    return 'Заметка удалена'
  })
  if (!ok) await loadComments(s.id)
}

async function copyCreds(value: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(value)
    credsCopyNote.value = { text: 'Скопировано', ok: true }
    haptic('success')
  } catch {
    credsCopyNote.value = { text: 'Не удалось скопировать — выделите и скопируйте вручную', ok: false }
    haptic('error')
  }
}

function selectAll(e: FocusEvent): void {
  (e.target as HTMLInputElement).select()
}

async function copy(): Promise<void> {
  if (!invite.value) return
  try {
    await navigator.clipboard.writeText(invite.value.link)
    copyNote.value = { text: 'Ссылка скопирована', ok: true }
    haptic('success')
  } catch {
    copyNote.value = { text: 'Не удалось скопировать — выделите ссылку и скопируйте вручную', ok: false }
    haptic('error')
  }
}

function share(): void {
  if (!invite.value) return
  openTelegramLink(`https://t.me/share/url?url=${encodeURIComponent(invite.value.link)}`)
}
</script>

<template>
  <main class="students container py-3">
    <nav class="mb-3"><BackLink :to="{ name: 'week' }" /></nav>
    <h1 class="h4 mb-3">Ученики</h1>
    <p v-if="!students && !error" class="text-body-secondary">Загрузка…</p>
    <template v-if="error">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <p v-if="listNote" class="mb-2" :class="listNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ listNote.text }}</p>
    <p v-if="students && students.length === 0" class="text-body-secondary">Учеников пока нет</p>
    <ul v-else-if="students" class="list-group">
      <li v-for="s in students" :key="s.id" class="list-group-item">
        <div class="d-flex justify-content-between align-items-center gap-2">
          <div>
            <div>{{ s.name }}</div>
            <div class="text-body-secondary">{{ s.login ?? s.user_id }}<template v-if="s.note"> · {{ s.note }}</template></div>
          </div>
          <div class="d-flex gap-2 flex-shrink-0">
            <button type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="toggleComments(s)">Заметки</button>
            <button v-if="s.login !== null" type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="resetPassword(s)">Сбросить пароль</button>
            <button type="button" class="btn btn-outline-danger btn-sm" :disabled="busy" @click="remove(s)">Убрать</button>
          </div>
        </div>
        <div v-if="feedOpen[s.id]" class="mt-2">
          <template v-if="feeds[s.id].items !== null">
            <p v-if="feeds[s.id].items?.length === 0" class="text-body-secondary small mb-2">Заметок пока нет</p>
            <ul v-else class="list-group mb-2">
              <li v-for="c in feeds[s.id].items" :key="c.id" class="list-group-item px-2 py-1">
                <div class="d-flex justify-content-between align-items-start gap-2">
                  <div>
                    <div class="small text-body-secondary">{{ moment(c.created_at) }}</div>
                    <div class="text-break" style="white-space: pre-wrap">{{ c.text }}</div>
                  </div>
                  <button type="button" class="btn btn-outline-danger btn-sm flex-shrink-0" :disabled="busy" @click="deleteComment(s, c)">Удалить</button>
                </div>
              </li>
            </ul>
          </template>
          <p v-else-if="feeds[s.id].error === null" class="text-body-secondary small mb-2">Загрузка…</p>
          <template v-if="feeds[s.id].error !== null">
            <p class="alert alert-danger mb-2">{{ feeds[s.id].error }}</p>
            <button type="button" class="btn btn-outline-danger btn-sm mb-2" @click="loadComments(s.id)">Повторить</button>
          </template>
          <form class="vstack gap-2" @submit.prevent="addComment(s)">
            <textarea v-model="feeds[s.id].text" rows="2" class="form-control form-control-sm" placeholder="Новая заметка об ученике"></textarea>
            <button type="submit" class="btn btn-primary btn-sm" :disabled="busy || !feeds[s.id].text.trim()">Добавить заметку</button>
          </form>
          <p v-if="feeds[s.id].note" class="small mt-2 mb-0" :class="feeds[s.id].note?.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ feeds[s.id].note?.text }}</p>
        </div>
      </li>
    </ul>

    <h2 class="h6 text-uppercase text-body-secondary mt-4 mb-2">Добавить ученика</h2>
    <form class="vstack gap-2" @submit.prevent="add">
      <input class="form-control" v-model="user" placeholder="@username или id" autocomplete="off">
      <input class="form-control" v-model="name" placeholder="Имя (необязательно)">
      <button type="submit" class="btn btn-primary" :disabled="busy || !user.trim()">Добавить</button>
    </form>
    <p class="text-body-secondary mt-2 mb-2">Ученик должен сначала написать боту /start. Если не писал — отправьте приглашение.</p>
    <p v-if="addNote" class="mb-0" :class="addNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ addNote.text }}</p>

    <h2 class="h6 text-uppercase text-body-secondary mt-4 mb-2">Приглашение</h2>
    <form class="vstack gap-2" @submit.prevent="createInvite">
      <input class="form-control" v-model="inviteName" placeholder="Имя ученика">
      <input class="form-control" v-model="inviteNoteText" placeholder="Заметка (необязательно)">
      <button type="submit" class="btn btn-primary" :disabled="busy || !inviteName.trim()">Создать ссылку</button>
    </form>
    <p v-if="inviteNote && !inviteNote.ok" class="text-danger-emphasis mt-2 mb-0">{{ inviteNote.text }}</p>
    <div v-if="invite" class="invite mt-3">
      <p class="mb-2">Приглашение для ученика «{{ invite.name }}» действует до {{ moment(invite.expires) }}. Перешлите ему ссылку:</p>
      <div class="input-group">
        <input class="form-control" readonly :value="invite.link" @focus="selectAll">
        <button type="button" class="btn btn-outline-secondary" @click="copy">Скопировать</button>
        <button type="button" class="btn btn-outline-secondary" @click="share">Переслать</button>
      </div>
      <p v-if="copyNote" class="mt-2 mb-0" :class="copyNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ copyNote.text }}</p>
    </div>

    <h2 class="h6 text-uppercase text-body-secondary mt-4 mb-2">Ученик без Telegram</h2>
    <form class="vstack gap-2" @submit.prevent="addWeb">
      <input class="form-control" v-model="webName" placeholder="Имя ученика">
      <input class="form-control" v-model="webPhone" placeholder="Телефон, например +7 999 123-45-67" autocomplete="off" inputmode="tel">
      <input class="form-control" v-model="webNoteText" placeholder="Заметка (необязательно)">
      <button type="submit" class="btn btn-primary" :disabled="busy || !webName.trim() || !webPhone.trim()">Добавить</button>
    </form>
    <p class="text-body-secondary mt-2 mb-2">Ученик войдёт в браузере по телефону и паролю, без Telegram.</p>
    <p v-if="webNote" class="mb-0" :class="webNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ webNote.text }}</p>
    <div v-if="creds" class="mt-3">
      <p class="mb-2">Вход для ученика «{{ creds.name }}»: передайте ему логин и пароль. Пароль показывается один раз.</p>
      <div class="input-group mb-2">
        <span class="input-group-text">Логин</span>
        <input class="form-control" readonly :value="creds.login" @focus="selectAll">
        <button type="button" class="btn btn-outline-secondary" @click="copyCreds(creds.login)">Скопировать</button>
      </div>
      <div class="input-group">
        <span class="input-group-text">Пароль</span>
        <input class="form-control" readonly :value="creds.password" @focus="selectAll">
        <button type="button" class="btn btn-outline-secondary" @click="copyCreds(creds.password)">Скопировать</button>
      </div>
      <p v-if="credsCopyNote" class="mt-2 mb-0" :class="credsCopyNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ credsCopyNote.text }}</p>
    </div>
  </main>
</template>
