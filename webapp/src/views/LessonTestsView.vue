<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import { api, errorText } from '../api'
import { moment, scoreText, statusBadge, statusLabel } from '../format'
import { useSessionStore } from '../stores/session'
import BackLink from '../components/BackLink.vue'
import RoleNav from '../components/RoleNav.vue'
import type { LessonTests } from '../types'

const route = useRoute()
const session = useSessionStore()
const id = computed(() => Number(route.params.id))

// Ребёнок, из карточки которого родитель пришёл (query child); иначе null.
const childId = computed<number | null>(() => {
  const q = route.query.child
  if (typeof q !== 'string') return null
  const n = Number(q)
  return Number.isInteger(n) && n > 0 ? n : null
})

// Назад: репетитору к уроку, родителю к карточке ребёнка (вкладка «Тесты»), ученику к его тестам.
const backTo = computed(() => {
  if (session.isTutor) return { name: 'lesson', params: { id: id.value } }
  if (session.isParent) {
    return childId.value !== null
      ? { name: 'parent-child', params: { id: childId.value }, query: { tab: 'tests' } }
      : { name: 'parent-children' }
  }
  return { name: 'my-tests' }
})
const backLabel = computed(() => {
  if (session.isTutor) return 'К уроку'
  if (session.isParent) return childId.value !== null ? 'К ребёнку' : 'Мои дети'
  return 'Мои тесты'
})

const data = ref<LessonTests | null>(null)
const error = ref<string | null>(null)

let seq = 0

async function load(): Promise<void> {
  const my = ++seq
  error.value = null
  try {
    const t = await api.lessonTests(id.value)
    if (my === seq) data.value = t
  } catch (err) {
    if (my === seq) error.value = errorText(err)
  }
}

watch(id, () => {
  data.value = null
  load()
}, { immediate: true })

const tests = computed(() => data.value?.tests ?? null)
</script>

<template>
  <main class="lesson-tests container py-3">
    <RoleNav v-if="session.isTutor" />
    <nav v-else class="mb-3">
      <BackLink :to="backTo" :label="backLabel" />
    </nav>
    <template v-if="data && tests">
      <h1 class="h4 mb-1"><i class="bi bi-clipboard-check" aria-hidden="true"></i> Тесты урока</h1>
      <p class="text-body-secondary mb-3">{{ data.title }} · {{ moment(data.start) }}</p>
      <p v-if="tests.length === 0" class="text-body-secondary">К уроку тестов нет</p>
      <ul v-else class="list-group">
        <li v-for="t in tests" :key="t.id" class="list-group-item">
          <div class="d-flex flex-wrap align-items-center gap-2">
            <span class="fw-semibold">{{ t.title }}</span>
            <span class="badge" :class="statusBadge(t.status)">{{ statusLabel(t.status) }}</span>
            <span v-if="scoreText(t.auto_score, t.auto_total)" class="text-body-secondary small">
              авто: {{ scoreText(t.auto_score, t.auto_total) }}
            </span>
            <span v-if="t.grade" class="text-body-secondary small">оценка: {{ t.grade }}</span>
          </div>
          <p v-if="session.isTutor || session.isParent" class="text-body-secondary small mb-2 mt-1">{{ t.student_name }}</p>
          <div class="d-flex flex-wrap gap-2">
            <RouterLink
              v-if="session.isTutor"
              :to="{ name: 'test-results', params: { id: t.test_id } }"
              class="btn btn-outline-secondary btn-sm"
            >
              Результаты
            </RouterLink>
            <!-- Родителю только результат сданного теста; ребёнок — из student_id назначения -->
            <RouterLink
              v-else-if="session.isParent && t.status !== 'assigned'"
              :to="{ name: 'test-take', params: { assignmentId: t.id }, query: { child: t.student_id } }"
              class="btn btn-outline-secondary btn-sm"
            >
              Открыть
            </RouterLink>
            <RouterLink
              v-else-if="!session.isParent"
              :to="{ name: 'test-take', params: { assignmentId: t.id } }"
              class="btn btn-primary btn-sm"
            >
              {{ t.status === 'assigned' ? 'Пройти' : 'Открыть' }}
            </RouterLink>
          </div>
        </li>
      </ul>
      <nav class="d-flex flex-wrap gap-2 mt-3">
        <RouterLink
          v-if="session.isTutor"
          :to="{ name: 'tests', query: { lesson: id } }"
          class="btn btn-primary"
        >
          Назначить тест
        </RouterLink>
      </nav>
    </template>
    <p v-else-if="!error" class="text-body-secondary">Загрузка…</p>
    <template v-if="error">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
  </main>
</template>