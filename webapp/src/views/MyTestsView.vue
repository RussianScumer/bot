<script setup lang="ts">
import { ref } from 'vue'
import { api, errorText } from '../api'
import { moment, scoreText, statusBadge, statusLabel } from '../format'
import BackLink from '../components/BackLink.vue'
import type { Assignment } from '../types'

const tests = ref<Assignment[] | null>(null)
const error = ref<string | null>(null)

async function load(): Promise<void> {
  error.value = null
  try {
    tests.value = (await api.myTests()).tests
  } catch (err) {
    error.value = errorText(err)
  }
}
load()
</script>

<template>
  <main class="my-tests container py-3">
    <nav class="mb-3"><BackLink :to="{ name: 'my' }" label="Мои уроки" /></nav>
    <h1 class="h4 mb-3"><i class="bi bi-clipboard-check" aria-hidden="true"></i> Мои тесты</h1>
    <!-- Та же панель разделов, что в MyView; текущий — «Мои тесты». BackLink выше
         остаётся; панель после h1 — ниже резерва 56px (§4.10). -->
    <nav class="island-nav mb-3" aria-label="Разделы">
      <RouterLink :to="{ name: 'my' }" class="btn btn-outline-secondary">Мои уроки</RouterLink>
      <RouterLink :to="{ name: 'my-tests' }" class="btn btn-outline-secondary active" aria-current="page"><i class="bi bi-clipboard-check" aria-hidden="true"></i> Мои тесты</RouterLink>
    </nav>
    <p v-if="tests === null && error === null" class="text-body-secondary">Загрузка…</p>
    <template v-if="error !== null">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <p v-if="tests !== null && tests.length === 0" class="text-body-secondary">Тестов пока нет</p>
    <ul v-if="tests !== null && tests.length > 0" class="list-group">
      <li v-for="t in tests" :key="t.id" class="list-group-item">
        <div class="d-flex flex-wrap align-items-center gap-2">
          <span class="fw-semibold">{{ t.title }}</span>
          <span class="badge" :class="statusBadge(t.status)">{{ statusLabel(t.status) }}</span>
        </div>
        <p class="text-body-secondary small mb-2 mt-1">
          <template v-if="t.lesson_start">к уроку {{ moment(t.lesson_start) }} · </template>
          назначен {{ moment(t.created_at) }}
        </p>
        <p v-if="scoreText(t.auto_score, t.auto_total)" class="small mb-1">
          Авто: {{ scoreText(t.auto_score, t.auto_total) }}
        </p>
        <p v-if="t.grade" class="small mb-1">Оценка: {{ t.grade }}</p>
        <RouterLink :to="{ name: 'test-take', params: { assignmentId: t.id } }" class="btn btn-sm" :class="t.status === 'assigned' ? 'btn-primary' : 'btn-outline-secondary'">
          {{ t.status === 'assigned' ? 'Пройти тест' : 'Открыть' }}
        </RouterLink>
      </li>
    </ul>
  </main>
</template>