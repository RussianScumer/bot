<script setup lang="ts">
import { ref } from 'vue'
import { useRoute } from 'vue-router'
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
  <main class="group container py-3">
    <nav class="mb-3"><BackLink :to="{ name: 'groups' }" /></nav>
    <p v-if="!group && !error" class="text-body-secondary">Загрузка…</p>
    <template v-if="error">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <template v-if="group">
      <h1 class="h4 mb-3"><i class="bi bi-person-wheelchair" aria-hidden="true"></i> {{ group.name }}: состав группы</h1>
      <template v-if="students.length === 0">
        <p class="text-body-secondary">Учеников пока нет</p>
        <RouterLink :to="{ name: 'students' }" class="btn btn-outline-secondary"><i class="bi bi-people" aria-hidden="true"></i> Ученики</RouterLink>
      </template>
      <p v-else class="text-body-secondary">Нажмите на ученика, чтобы добавить или убрать</p>
      <p v-if="note" :class="note.ok ? 'text-body-secondary' : 'text-danger-emphasis'" class="note">{{ note.text }}</p>
      <ul class="list-unstyled d-flex flex-wrap gap-2 my-2">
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
