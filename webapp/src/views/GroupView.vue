<script setup lang="ts">
import { ref } from 'vue'
import { useRoute } from 'vue-router'
import { api, errorText } from '../api'
import { haptic } from '../telegram'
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
    group.value = found
    memberIds.value = found.member_ids
    students.value = active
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
</script>

<template>
  <main class="group">
    <p v-if="!group && !error" class="hint">Загрузка…</p>
    <template v-if="error">
      <p class="error">{{ error }}</p>
      <button type="button" @click="load">Повторить</button>
    </template>
    <template v-if="group">
      <h1>👥 {{ group.name }}: состав группы</h1>
      <template v-if="students.length === 0">
        <p class="hint">Учеников пока нет</p>
        <RouterLink :to="{ name: 'students' }">👥 Ученики</RouterLink>
      </template>
      <p v-else class="hint">Нажмите на ученика, чтобы добавить или убрать</p>
      <p v-if="note" :class="note.ok ? 'hint' : 'error'" class="note">{{ note.text }}</p>
      <ul class="list">
        <li v-for="s in students" :key="s.id">
          <button
            type="button"
            class="member"
            :class="{ on: isMember(s) }"
            :disabled="pending !== null"
            @click="toggle(s)"
          >{{ isMember(s) ? '✅ ' : '' }}{{ s.name }}</button>
        </li>
      </ul>
    </template>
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
.member {
  width: 100%;
  text-align: left;
  padding: 12px 14px;
  font: inherit;
  margin: 4px 0;
}
.member:not(.on) {
  background: var(--tg-theme-secondary-bg-color, #f0f0f0);
  color: var(--tg-theme-text-color);
}
button:disabled {
  opacity: 0.5;
}
.note {
  white-space: pre-line;
}
.error {
  color: var(--tg-theme-destructive-text-color, #d14e4e);
}
</style>
