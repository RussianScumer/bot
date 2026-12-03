<script setup lang="ts">
import { ref } from 'vue'
import type { Ref } from 'vue'
import { api, errorText } from '../api'
import { confirm, haptic } from '../telegram'
import BackLink from '../components/BackLink.vue'
import type { Child, Parent, Student } from '../types'

type Note = { text: string; ok: boolean }

// Данные входа, которые показываются один раз (создание или сброс пароля).
type Creds = { name: string; login: string; password: string }

const parents = ref<Parent[] | null>(null)
const students = ref<Student[]>([])
const error = ref<string | null>(null)
const busy = ref(false)
const listNote = ref<Note | null>(null)
const webNote = ref<Note | null>(null)
const credsCopyNote = ref<Note | null>(null)
const creds = ref<Creds | null>(null)

const webName = ref('')
const webPhone = ref('')
// Выбранный для привязки id ученика (строкой) на каждого родителя.
const pick = ref<Record<number, string>>({})

async function load(): Promise<void> {
  error.value = null
  try {
    const [res, active] = await Promise.all([api.parents(), api.students()])
    parents.value = res.parents
    students.value = active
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

// Активные ученики, ещё не привязанные к этому родителю.
function candidates(p: Parent): Student[] {
  return students.value.filter((s) => !p.children.some((c) => c.id === s.id))
}

async function addWeb(): Promise<void> {
  creds.value = null
  credsCopyNote.value = null
  await run(webNote, async () => {
    const res = await api.addWebParent({ name: webName.value.trim(), phone: webPhone.value.trim() })
    const { password, ...parent } = res
    if (parents.value) parents.value.push(parent)
    // Сервер всегда возвращает логин при создании; ?? '' — только для типа.
    creds.value = { name: parent.name, login: parent.login ?? '', password }
    webName.value = ''
    webPhone.value = ''
    return `Родитель добавлен: ${parent.name}`
  })
}

async function link(p: Parent): Promise<void> {
  const sid = Number(pick.value[p.id])
  const ok = await run(listNote, async () => {
    await api.linkChild(p.id, sid)
    const name = students.value.find((s) => s.id === sid)?.name ?? ''
    p.children.push({ id: sid, name })
    pick.value[p.id] = ''
    return `Привязан: ${name}`
  })
  if (!ok) await load()
}

async function unlink(p: Parent, c: Child): Promise<void> {
  const ok = await run(listNote, async () => {
    await api.unlinkChild(p.id, c.id)
    p.children = p.children.filter((x) => x.id !== c.id)
    return `Отвязан: ${c.name}`
  })
  if (!ok) await load()
}

async function resetPassword(p: Parent): Promise<void> {
  if (busy.value) return
  if (!(await confirm(`Сбросить пароль родителя ${p.name}? Старый пароль сразу перестанет работать.`))) return
  creds.value = null
  credsCopyNote.value = null
  const ok = await run(listNote, async () => {
    const res = await api.resetParentPassword(p.id)
    creds.value = { name: p.name, login: p.login ?? '', password: res.password }
    return `Пароль сброшен: ${p.name}. Новый пароль показан ниже.`
  })
  if (!ok) await load()
}

async function remove(p: Parent): Promise<void> {
  if (busy.value) return
  if (!(await confirm(`Убрать родителя ${p.name} из списка? Доступ к данным детей закроется.`))) return
  const ok = await run(listNote, async () => {
    await api.removeParent(p.id)
    parents.value = parents.value?.filter((x) => x.id !== p.id) ?? null
    // Креды показываются только для родителей с логином (создание/сброс), логины уникальны.
    if (creds.value && p.login !== null && creds.value.login === p.login) {
      creds.value = null
      credsCopyNote.value = null
    }
    webNote.value = null
    return `Родитель убран: ${p.name}`
  })
  if (!ok) await load()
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
</script>

<template>
  <main class="parents container py-3">
    <nav class="mb-3"><BackLink :to="{ name: 'week' }" /></nav>
    <h1 class="h4 mb-3">Родители</h1>
    <p v-if="!parents && !error" class="text-body-secondary">Загрузка…</p>
    <template v-if="error">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <p v-if="listNote" class="mb-2" :class="listNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ listNote.text }}</p>
    <p v-if="parents && parents.length === 0" class="text-body-secondary">Родителей пока нет</p>
    <ul v-else-if="parents" class="list-group">
      <li v-for="p in parents" :key="p.id" class="list-group-item">
        <div class="d-flex justify-content-between align-items-center gap-2">
          <div>
            <div>{{ p.name }}</div>
            <div class="text-body-secondary">{{ p.login ?? p.user_id }}</div>
          </div>
          <div class="d-flex gap-2 flex-shrink-0">
            <button v-if="p.login !== null" type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="resetPassword(p)">Сбросить пароль</button>
            <button type="button" class="btn btn-outline-danger btn-sm" :disabled="busy" @click="remove(p)">Убрать</button>
          </div>
        </div>
        <div class="d-flex flex-wrap gap-2 mt-2">
          <span v-if="p.children.length === 0" class="text-body-secondary small">Детей нет</span>
          <button
            v-for="c in p.children"
            :key="c.id"
            type="button"
            class="btn btn-outline-secondary btn-sm"
            :disabled="busy"
            title="Отвязать"
            @click="unlink(p, c)"
          >{{ c.name }} <i class="bi bi-x-lg" aria-hidden="true"></i></button>
        </div>
        <div v-if="candidates(p).length > 0" class="input-group input-group-sm mt-2">
          <select class="form-select" v-model="pick[p.id]">
            <option value="" disabled>Привязать ученика…</option>
            <option v-for="s in candidates(p)" :key="s.id" :value="String(s.id)">{{ s.name }}</option>
          </select>
          <button type="button" class="btn btn-outline-secondary" :disabled="busy || !pick[p.id]" @click="link(p)">Привязать</button>
        </div>
      </li>
    </ul>

    <h2 class="h6 text-uppercase mt-4 mb-2">Родитель без Telegram</h2>
    <form class="island vstack gap-2" @submit.prevent="addWeb">
      <input class="form-control" v-model="webName" placeholder="Имя родителя">
      <input class="form-control" v-model="webPhone" placeholder="Телефон, например +7 999 123-45-67" autocomplete="off" inputmode="tel">
      <button type="submit" class="btn btn-primary" :disabled="busy || !webName.trim() || !webPhone.trim()">Добавить</button>
    </form>
    <p class="text-body-secondary mt-2 mb-2">Родитель войдёт в браузере по телефону и паролю, без Telegram. Родителя с Telegram можно пригласить командой /inviteparent в боте.</p>
    <p v-if="webNote" class="mb-0" :class="webNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ webNote.text }}</p>
    <!-- Выданные логин/пароль — остров (секция с input-group по таблице экранов). -->
    <div v-if="creds" class="island mt-3">
      <p class="mb-2">Вход для родителя «{{ creds.name }}»: передайте ему логин и пароль. Пароль показывается один раз.</p>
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