<script setup lang="ts">
import { computed, ref } from 'vue'
import { useRoute } from 'vue-router'
import { api, errorText, openUpload } from '../api'
import { moment, scoreText, statusBadge, statusLabel } from '../format'
import { confirm, haptic } from '../telegram'
import BackLink from '../components/BackLink.vue'
import type { Assignment, AssignmentDetail, SurveyElement } from '../types'

const route = useRoute()
const id = Number(route.params.id)

const title = ref('')
const rows = ref<Assignment[] | null>(null)
const error = ref<string | null>(null)
const note = ref<{ text: string; ok: boolean } | null>(null)

// Открытое назначение: детали сдачи и форма проверки.
const openId = ref<number | null>(null)
const detail = ref<AssignmentDetail | null>(null)
const detailError = ref<string | null>(null)
const grade = ref('')
const comment = ref('')
const saving = ref(false)

async function load(): Promise<void> {
  error.value = null
  try {
    const results = await api.testResults(id)
    title.value = results.title
    rows.value = results.assignments
  } catch (err) {
    error.value = errorText(err)
  }
}
load()

async function open(row: Assignment): Promise<void> {
  if (openId.value === row.id) {
    openId.value = null
    detail.value = null
    return
  }
  openId.value = row.id
  detail.value = null
  detailError.value = null
  grade.value = row.grade ?? ''
  comment.value = ''
  try {
    const d = await api.assignment(row.id)
    if (openId.value === row.id) {
      detail.value = d
      grade.value = d.submission?.grade ?? ''
      comment.value = d.submission?.comment ?? ''
    }
  } catch (err) {
    if (openId.value === row.id) detailError.value = errorText(err)
  }
}

const elements = computed<SurveyElement[]>(() =>
  // Файлы-приложения показываем под текстовым вопросом, отдельный блок не нужен.
  detail.value
    ? detail.value.json.pages.flatMap((p) => p.elements).filter((el) => el.type !== 'file')
    : [],
)

/** Ответ ученика на вопрос: строка, массив значений или ничего. */
function given(name: string): unknown {
  return detail.value?.submission?.answers[name]
}

function isGiven(el: SurveyElement, value: string): boolean {
  const answer = given(el.name)
  if (el.type === 'radiogroup') return answer === value
  return Array.isArray(answer) && answer.includes(value)
}

function isCorrect(el: SurveyElement, value: string): boolean {
  const key = detail.value?.answers?.[el.name]
  if (key === undefined) return false
  return Array.isArray(key) ? key.includes(value) : key === value
}

function commentAnswer(name: string): string {
  const answer = given(name)
  return typeof answer === 'string' && answer.trim() ? answer : '—'
}

/** Ответ ученика на точный вопрос: строка или прочерк. */
function typedAnswer(name: string): string {
  const answer = given(name)
  return typeof answer === 'string' && answer.trim() ? answer : '—'
}

/** Ожидаемый ответ точного вопроса из ключа (репетитор видит answers). */
function typedExpected(el: SurveyElement): string {
  const key = detail.value?.answers?.[el.name]
  return typeof key === 'string' ? key : ''
}

/** Строгое посимвольное равенство — как на сервере. */
function typedCorrect(el: SurveyElement): boolean {
  const answer = given(el.name)
  return typeof answer === 'string' && answer === typedExpected(el)
}

function uploadsFor(question: string) {
  return detail.value?.uploads.filter((u) => u.question === question) ?? []
}

async function download(uploadId: number): Promise<void> {
  try {
    await openUpload(uploadId)
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
  }
}

async function review(): Promise<void> {
  if (saving.value || openId.value === null) return
  saving.value = true
  note.value = null
  try {
    await api.reviewAssignment(openId.value, { grade: grade.value, comment: comment.value || null })
    haptic('success')
    await load()
    // Обновляем открытую сдачу: статус и оценка изменились.
    const d = await api.assignment(openId.value)
    detail.value = d
    grade.value = d.submission?.grade ?? ''
    comment.value = d.submission?.comment ?? ''
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
    haptic('error')
  } finally {
    saving.value = false
  }
}

async function unassign(row: Assignment): Promise<void> {
  if (!(await confirm(`Снять назначение с ученика ${row.student_name}?`))) return
  note.value = null
  try {
    await api.unassign(row.id)
    haptic('success')
    if (openId.value === row.id) {
      openId.value = null
      detail.value = null
    }
    await load()
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
    haptic('error')
  }
}
</script>

<template>
  <main class="test-results container py-3">
    <nav class="mb-3"><BackLink :to="{ name: 'tests' }" label="К тестам" /></nav>
    <h1 class="h4 mb-1">Результаты</h1>
    <p class="text-body-secondary mb-3">{{ title }}</p>
    <template v-if="error !== null">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <p v-else-if="rows === null" class="text-body-secondary">Загрузка…</p>
    <p v-else-if="rows.length === 0" class="text-body-secondary">Тест ещё никому не назначен</p>
    <ul v-else class="list-group">
      <li v-for="row in rows" :key="row.id" class="list-group-item">
        <div class="d-flex flex-wrap align-items-center gap-2">
          <span class="fw-semibold">{{ row.student_name }}</span>
          <span class="badge" :class="statusBadge(row.status)">{{ statusLabel(row.status) }}</span>
          <span v-if="scoreText(row.auto_score, row.auto_total)" class="text-body-secondary small">
            авто: {{ scoreText(row.auto_score, row.auto_total) }}
          </span>
          <span v-if="row.grade" class="text-body-secondary small">оценка: {{ row.grade }}</span>
        </div>
        <p class="text-body-secondary small mb-2 mt-1">
          <template v-if="row.lesson_start">к уроку {{ moment(row.lesson_start) }} · </template>
          <template v-if="row.submitted_at">сдан {{ moment(row.submitted_at) }}</template>
          <template v-else>назначен {{ moment(row.created_at) }}</template>
        </p>
        <div class="d-flex flex-wrap gap-2">
          <button class="btn btn-outline-secondary btn-sm" @click="open(row)">
            {{ openId === row.id ? 'Свернуть' : 'Открыть' }}
          </button>
          <button v-if="row.status === 'assigned'" class="btn btn-outline-danger btn-sm" @click="unassign(row)">Снять</button>
        </div>

        <div v-if="openId === row.id" class="mt-3 border-top pt-3">
          <p v-if="detailError" class="text-danger-emphasis">{{ detailError }}</p>
          <p v-else-if="detail === null" class="text-body-secondary">Загрузка…</p>
          <template v-else>
            <p v-if="detail.submission === null" class="text-body-secondary">Ученик ещё не сдал тест.</p>
            <template v-else>
              <div v-for="el in elements" :key="el.name" class="mb-3">
                <p class="fw-semibold mb-1">{{ el.title }}</p>
                <template v-if="el.type === 'radiogroup' || el.type === 'checkbox'">
                  <p
                    v-for="c in el.choices ?? []"
                    :key="c.value"
                    class="mb-0 small"
                    :class="{
                      'text-success-emphasis': isCorrect(el, c.value),
                      'text-danger-emphasis': isGiven(el, c.value) && !isCorrect(el, c.value),
                    }"
                  >
                    <template v-if="isGiven(el, c.value)"><i v-if="isCorrect(el, c.value)" class="bi bi-check-circle text-success" aria-hidden="true"></i><i v-else class="bi bi-x-circle text-danger" aria-hidden="true"></i><span class="visually-hidden">{{ isCorrect(el, c.value) ? 'верно' : 'неверно' }}</span></template>
                    <template v-else-if="isCorrect(el, c.value)"><i class="bi bi-check-lg text-success" aria-hidden="true"></i><span class="visually-hidden">верный ответ</span></template>
                    <template v-else>·</template>
                    {{ c.text }}
                  </p>
                </template>
                <template v-else-if="el.type === 'comment'">
                  <p class="mb-1 small" style="white-space: pre-wrap">{{ commentAnswer(el.name) }}</p>
                  <p v-for="u in uploadsFor(el.name + '_file')" :key="u.id" class="mb-0 small">
                    <i class="bi bi-paperclip" aria-hidden="true"></i> <a href="#" @click.prevent="download(u.id)">{{ u.filename }}</a>
                    <span class="text-body-secondary"> ({{ Math.ceil(u.size / 1024) }} КБ)</span>
                  </p>
                </template>
                <template v-else-if="el.type === 'text'">
                  <p
                    class="mb-1 small"
                    :class="typedCorrect(el) ? 'text-success-emphasis' : 'text-danger-emphasis'"
                    style="white-space: pre-wrap"
                  >
                    <i v-if="typedCorrect(el)" class="bi bi-check-circle text-success" aria-hidden="true"></i>
                    <i v-else class="bi bi-x-circle text-danger" aria-hidden="true"></i>
                    <span class="visually-hidden">{{ typedCorrect(el) ? 'верно' : 'неверно' }}</span>
                    «{{ typedAnswer(el.name) }}»
                  </p>
                  <p class="mb-0 small text-body-secondary" style="white-space: pre-wrap">
                    Правильный ответ: «{{ typedExpected(el) }}»
                  </p>
                </template>
              </div>
              <div class="rounded p-3 bg-body-tertiary">
                <p class="fw-semibold mb-2">Проверка</p>
                <div class="mb-2">
                  <label class="form-label" :for="`grade-${row.id}`">Оценка</label>
                  <input :id="`grade-${row.id}`" v-model="grade" class="form-control" placeholder="5" />
                </div>
                <div class="mb-2">
                  <label class="form-label" :for="`comment-${row.id}`">Комментарий</label>
                  <textarea :id="`comment-${row.id}`" v-model="comment" class="form-control" rows="2"></textarea>
                </div>
                <button class="btn btn-primary btn-sm" :disabled="saving" @click="review">Сохранить оценку</button>
              </div>
            </template>
          </template>
        </div>
      </li>
    </ul>
    <p v-if="note" class="mt-2 mb-0" :class="note.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ note.text }}</p>
    <nav class="d-flex flex-wrap gap-2 mt-3">
      <RouterLink :to="{ name: 'test-assign', params: { id } }" class="btn btn-primary">Назначить ещё</RouterLink>
    </nav>
  </main>
</template>