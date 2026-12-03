<script setup lang="ts">
import { ref } from 'vue'
import { useRoute } from 'vue-router'
import { whole } from '../action'
import { api, errorText } from '../api'
import { haptic } from '../telegram'
import BackLink from '../components/BackLink.vue'
import type { Group, Student } from '../types'

const route = useRoute()
const id = Number(route.params.id)

// Копия people::GROUP_GONE с сервера.
const GROUP_GONE = 'Группы нет в списке'

const group = ref<Group | null>(null)
const students = ref<Student[]>([])
const memberIds = ref<number[]>([])
const error = ref<string | null>(null)
const pending = ref<number | null>(null)
const note = ref<{ text: string; ok: boolean } | null>(null)

// Черновик длительности группы: строка, чтобы пустое поле означало «стандартная длительность».
const minutesText = ref('')

async function load(): Promise<void> {
  error.value = null
  try {
    const [groups, active] = await Promise.all([api.groups(), api.students()])
    const found = groups.find((g) => g.id === id)
    if (!found) {
      group.value = null
      error.value = GROUP_GONE
      return
    }
    const fresh = group.value === null
    group.value = found
    memberIds.value = found.member_ids
    students.value = active
    // Черновик заводим только при первой загрузке: несохранённый ввод не затираем.
    if (fresh) minutesText.value = found.lesson_minutes === null ? '' : String(found.lesson_minutes)
  } catch (err) {
    error.value = errorText(err)
  }
}
load()

const isMember = (s: Student) => memberIds.value.includes(s.id)

async function toggle(s: Student): Promise<void> {
  if (pending.value !== null || !group.value) return
  const g = group.value
  pending.value = s.id
  try {
    const res = await api.setMember(g.id, s.id, !isMember(s))
    memberIds.value = res.member
      ? [...memberIds.value.filter((x) => x !== s.id), s.id]
      : memberIds.value.filter((x) => x !== s.id)
    const text =
      (res.member ? `Добавлен: ${s.name}` : `Убран: ${s.name}`) +
      (res.delivered ? '' : '\nУченику сообщение не доставлено')
    note.value = { text, ok: true }
    haptic('success')
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
    haptic('error')
    await load()
  } finally {
    pending.value = null
  }
}

// Длительность сохраняется по change (blur/Enter): пусто — стандартная, целое > 0 — задать.
async function saveMinutes(): Promise<void> {
  const g = group.value
  if (!g) return
  if (pending.value !== null) {
    minutesText.value = g.lesson_minutes === null ? '' : String(g.lesson_minutes)
    note.value = { text: 'Длительность не сохранена: сейчас выполняется другое действие — повторите ввод', ok: false }
    haptic('error')
    return
  }
  const text = String(minutesText.value)
  const value = whole(text)
  if (text.trim() !== '' && (value === null || value <= 0)) {
    minutesText.value = g.lesson_minutes === null ? '' : String(g.lesson_minutes)
    note.value = { text: 'Длительность — целое число минут больше нуля; пустое поле возвращает стандартную длительность', ok: false }
    haptic('error')
    return
  }
  if (value === g.lesson_minutes) return
  pending.value = g.id
  try {
    const res = await api.setGroupLessonMinutes(g.id, value)
    g.lesson_minutes = res.lesson_minutes
    minutesText.value = res.lesson_minutes === null ? '' : String(res.lesson_minutes)
    note.value = {
      text: res.lesson_minutes === null ? `Длительность сброшена: ${g.name}` : `Длительность задана: ${g.name} — ${res.lesson_minutes} мин`,
      ok: true,
    }
    haptic('success')
  } catch (err) {
    minutesText.value = g.lesson_minutes === null ? '' : String(g.lesson_minutes)
    note.value = { text: errorText(err), ok: false }
    haptic('error')
    await load()
  } finally {
    pending.value = null
  }
}
</script>

<template>
  <main class="group container py-3">
    <nav class="mb-3"><BackLink :to="{ name: 'groups' }" /></nav>
    <p v-if="!group && !error" class="text-body-secondary">Загрузка…</p>
    <template v-if="error">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <template v-if="group">
      <h1 class="h4 mb-3"><i class="bi bi-people" aria-hidden="true"></i> {{ group.name }}: состав группы</h1>
      <!-- Длительность — остров-обёртка вокруг поля; mb-3 переезжает на неё,
           чтобы отступ разделял блоки, а не лежал внутри полей острова. -->
      <div class="island mb-3">
        <input class="form-control form-control-sm" style="max-width: 11rem" v-model="minutesText" type="number" min="1" step="1" inputmode="numeric" placeholder="Длительность, мин" aria-label="Длительность занятия группы, мин" :disabled="pending !== null" @change="saveMinutes">
      </div>
      <template v-if="students.length === 0">
        <p class="text-body-secondary">Учеников пока нет</p>
        <RouterLink :to="{ name: 'students' }" class="btn btn-outline-secondary"><i class="bi bi-people" aria-hidden="true"></i> Ученики</RouterLink>
      </template>
      <p v-else class="text-body-secondary">Нажмите на ученика, чтобы добавить или убрать</p>
      <p v-if="note" :class="note.ok ? 'text-body-secondary' : 'text-danger-emphasis'" class="note">{{ note.text }}</p>
      <ul class="island list-unstyled d-flex flex-wrap gap-2 my-2">
        <li v-for="s in students" :key="s.id">
          <button
            type="button"
            class="btn btn-outline-primary"
            :class="{ active: isMember(s) }"
            :aria-pressed="isMember(s)"
            :disabled="pending !== null"
            @click="toggle(s)"
          ><i v-if="isMember(s)" class="bi bi-check-circle text-success" aria-hidden="true"></i> {{ s.name }}</button>
        </li>
      </ul>
    </template>
  </main>
</template>

<style scoped>
.note {
  white-space: pre-line;
}
</style>
