<script setup lang="ts">
import { ref } from 'vue'
import { useRoute } from 'vue-router'
import { api, errorText } from '../api'
import { confirm, haptic } from '../telegram'
import { count } from '../format'
import BackLink from '../components/BackLink.vue'
import type { TestListItem } from '../types'

const route = useRoute()
// Урок из карточки урока: назначения сразу с привязкой к нему.
const lessonId = route.query.lesson ? Number(route.query.lesson) : null

const tests = ref<TestListItem[] | null>(null)
const error = ref<string | null>(null)
const note = ref<{ text: string; ok: boolean } | null>(null)
const pending = ref<number | null>(null)

async function load(): Promise<void> {
  error.value = null
  try {
    tests.value = await api.tests()
  } catch (err) {
    error.value = errorText(err)
  }
}
load()

async function remove(t: TestListItem): Promise<void> {
  if (pending.value !== null) return
  if (!(await confirm(`Удалить тест «${t.title}»?`))) return
  pending.value = t.id
  try {
    await api.deleteTest(t.id)
    haptic('success')
    await load()
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
    haptic('error')
  } finally {
    pending.value = null
  }
}
</script>

<template>
  <main class="tests container py-3">
    <nav class="mb-3"><BackLink :to="{ name: 'week' }" label="К неделе" /></nav>
    <h1 class="h4 mb-3"><i class="bi bi-clipboard-check" aria-hidden="true"></i> Тесты</h1>
    <p v-if="lessonId" class="text-body-secondary">Назначение будет привязано к уроку.</p>
    <p v-if="tests === null && error === null" class="text-body-secondary">Загрузка…</p>
    <template v-if="error !== null">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <p v-if="tests !== null && tests.length === 0" class="text-body-secondary">Тестов пока нет</p>
    <ul v-if="tests !== null && tests.length > 0" class="list-group">
      <li v-for="t in tests" :key="t.id" class="list-group-item">
        <p class="mb-1 fw-semibold">{{ t.title }}</p>
        <p class="mb-2 text-body-secondary small">
          {{ count(t.questions, ['вопрос', 'вопроса', 'вопросов']) }} ·
          {{ count(t.assignments, ['назначение', 'назначения', 'назначений']) }}
          <template v-if="t.allow_retakes"> · с пересдачей</template>
        </p>
        <div class="d-flex flex-wrap gap-2">
          <RouterLink :to="{ name: 'test-edit', params: { id: t.id } }" class="btn btn-outline-secondary btn-sm">Изменить</RouterLink>
          <RouterLink :to="{ name: 'test-assign', params: { id: t.id }, query: lessonId ? { lesson: lessonId } : {} }" class="btn btn-primary btn-sm">Назначить</RouterLink>
          <RouterLink v-if="t.assignments > 0" :to="{ name: 'test-results', params: { id: t.id } }" class="btn btn-outline-secondary btn-sm">Результаты</RouterLink>
          <button class="btn btn-outline-danger btn-sm" :disabled="pending !== null" @click="remove(t)">Удалить</button>
        </div>
      </li>
    </ul>
    <p v-if="note" class="mt-2 mb-0" :class="note.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ note.text }}</p>
    <nav class="d-flex flex-wrap gap-2 mt-3">
      <RouterLink :to="{ name: 'test-new', query: lessonId ? { lesson: lessonId } : {} }" class="btn btn-primary"><i class="bi bi-plus-lg" aria-hidden="true"></i> Новый тест</RouterLink>
    </nav>
  </main>
</template>