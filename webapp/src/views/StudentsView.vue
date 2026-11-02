<script setup lang="ts">
import { ref } from 'vue'
import type { Ref } from 'vue'
import { api, errorText } from '../api'
import { moment } from '../format'
import { confirm, haptic, openTelegramLink } from '../telegram'
import type { Invite, Student } from '../types'

type Note = { text: string; ok: boolean }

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
  <main class="students">
    <h1>Ученики</h1>
    <p v-if="!students && !error" class="hint">Загрузка…</p>
    <template v-if="error">
      <p class="error">{{ error }}</p>
      <button type="button" @click="load">Повторить</button>
    </template>
    <p v-if="listNote" :class="listNote.ok ? 'hint' : 'error'">{{ listNote.text }}</p>
    <p v-if="students && students.length === 0" class="hint">Учеников пока нет</p>
    <ul v-else-if="students" class="list">
      <li v-for="s in students" :key="s.id">
        <div>
          <div>{{ s.name }}</div>
          <div class="hint">{{ s.user_id }}<template v-if="s.note"> · {{ s.note }}</template></div>
        </div>
        <button type="button" :disabled="busy" @click="remove(s)">Убрать</button>
      </li>
    </ul>

    <h2>Добавить ученика</h2>
    <form @submit.prevent="add">
      <input v-model="user" placeholder="@username или id" autocomplete="off">
      <input v-model="name" placeholder="Имя (необязательно)">
      <button type="submit" :disabled="busy || !user.trim()">Добавить</button>
    </form>
    <p class="hint">Ученик должен сначала написать боту /start. Если не писал — отправьте приглашение.</p>
    <p v-if="addNote" :class="addNote.ok ? 'hint' : 'error'">{{ addNote.text }}</p>

    <h2>Приглашение</h2>
    <form @submit.prevent="createInvite">
      <input v-model="inviteName" placeholder="Имя ученика">
      <input v-model="inviteNoteText" placeholder="Заметка (необязательно)">
      <button type="submit" :disabled="busy || !inviteName.trim()">Создать ссылку</button>
    </form>
    <p v-if="inviteNote && !inviteNote.ok" class="error">{{ inviteNote.text }}</p>
    <div v-if="invite" class="invite">
      <p>Приглашение для ученика «{{ invite.name }}» действует до {{ moment(invite.expires) }}. Перешлите ему ссылку:</p>
      <input class="link" readonly :value="invite.link" @focus="selectAll">
      <div class="actions">
        <button type="button" @click="copy">Скопировать</button>
        <button type="button" @click="share">Переслать</button>
      </div>
      <p v-if="copyNote" :class="copyNote.ok ? 'hint' : 'error'">{{ copyNote.text }}</p>
    </div>
  </main>
</template>

<style scoped>
main {
  padding: 16px;
}
ul {
  list-style: none;
  padding: 0;
  margin: 0;
}
li {
  display: flex;
  justify-content: space-between;
  align-items: center;
  padding: 10px 0;
  border-bottom: 1px solid var(--tg-theme-section-separator-color, #e0e0e0);
}
form {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
input {
  font: inherit;
  padding: 10px;
  border-radius: 8px;
  border: 1px solid var(--tg-theme-section-separator-color, #ccc);
  background: var(--tg-theme-secondary-bg-color, transparent);
  color: inherit;
}
.link {
  width: 100%;
  box-sizing: border-box;
}
button {
  padding: 10px 14px;
  font: inherit;
}
button:disabled {
  opacity: 0.5;
}
.actions {
  display: flex;
  gap: 8px;
}
.error {
  color: var(--tg-theme-destructive-text-color, #d14e4e);
}
p {
  margin: 6px 0;
}
</style>
