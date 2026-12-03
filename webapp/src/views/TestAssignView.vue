<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api, errorText } from '../api'
import { shortMoment } from '../format'
import { haptic } from '../telegram'
import BackLink from '../components/BackLink.vue'
import type { Group, Lesson, Student, TestFull, Who } from '../types'

const route = useRoute()
const router = useRouter()
const id = Number(route.params.id)
const preselectLesson = route.query.lesson ? Number(route.query.lesson) : null

const test = ref<TestFull | null>(null)
const students = ref<Student[]>([])
const groups = ref<Group[]>([])
const error = ref<string | null>(null)
const note = ref<{ text: string; ok: boolean } | null>(null)
const saving = ref(false)

const kind = ref<'student' | 'group'>('student')
const studentId = ref<number | null>(null)
const groupId = ref<number | null>(null)
const selected = ref<number[]>([])
const lessons = ref<Lesson[]>([])
const lessonId = ref<number | null>(preselectLesson)

const who = computed<Who | null>(() => {
  if (kind.value === 'student') {
    return studentId.value === null ? null : { kind: 'student', id: studentId.value }
  }
  return groupId.value === null ? null : { kind: 'group', id: groupId.value }
})

const group = computed(() => groups.value.find((g) => g.id === groupId.value) ?? null)
// Активные участники группы: неактивные тестов не получают.
const members = computed(() =>
  students.value.filter((s) => group.value?.member_ids.includes(s.id)),
)

async function load(): Promise<void> {
  error.value = null
  try {
    const [t, s, g] = await Promise.all([api.test(id), api.students(), api.groups()])
    test.value = t
    students.value = s
    groups.value = g
    if (s.length > 0) studentId.value = s[0].id
    if (g.length > 0) groupId.value = g[0].id
    // Урок из карточки урока подсказывает цель назначения.
    if (preselectLesson !== null) {
      const card = await api.lesson(preselectLesson)
      if (card.lesson.group_id !== null) {
        kind.value = 'group'
        groupId.value = card.lesson.group_id
      } else if (card.lesson.student_id !== null) {
        kind.value = 'student'
        studentId.value = card.lesson.student_id
      }
    }
  } catch (err) {
    error.value = errorText(err)
  }
}
load()

// Уроки цели: без урока тоже можно.
watch(who, async (value) => {
  lessons.value = []
  if (!value) return
  try {
    lessons.value = (await api.targetLessons(value)).lessons
    if (lessonId.value !== null && !lessons.value.some((l) => l.id === lessonId.value)) {
      lessonId.value = null
    }
  } catch {
    // Список уроков не критичен: назначение без урока доступно всегда.
  }
}, { immediate: true })

// Состав группы: по умолчанию все активные участники.
watch(members, (list) => {
  selected.value = list.map((s) => s.id)
}, { immediate: true })

async function assign(): Promise<void> {
  if (saving.value || !who.value || !test.value) return
  note.value = null
  saving.value = true
  try {
    const result = await api.assignTest(id, {
      who: who.value,
      lesson_id: lessonId.value,
      ...(kind.value === 'group' ? { student_ids: selected.value } : {}),
    })
    haptic('success')
    const n = result.assignment_ids.length
    note.value = {
      text: result.delivered
        ? `Назначено: ${n}. Ученики получили уведомление.`
        : `Назначено: ${n}. Не всем ученикам дошло уведомление.`,
      ok: true,
    }
    router.push({ name: 'test-results', params: { id } })
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
    haptic('error')
  } finally {
    saving.value = false
  }
}
</script>

<template>
  <main class="test-assign container py-3">
    <nav class="mb-3"><BackLink :to="{ name: 'tests' }" /></nav>
    <h1 class="h4 mb-3">Назначение теста</h1>
    <template v-if="error !== null">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <p v-else-if="test === null" class="text-body-secondary">Загрузка…</p>
    <template v-else>
      <p class="mb-3">Тест: <span class="fw-semibold">{{ test.title }}</span></p>

      <!-- Форма назначения — остров: у полей нет общего контейнера, оборачиваем
           их; mb-3 переезжает с последнего поля на обёртку, заголовок и кнопки снаружи. -->
      <div class="island mb-3">
        <div class="mb-3">
          <label class="form-label d-block">Кому</label>
          <div class="btn-group" role="group">
            <input id="who-student" v-model="kind" type="radio" class="btn-check" value="student" />
            <label class="btn btn-outline-primary" for="who-student">Ученику</label>
            <input id="who-group" v-model="kind" type="radio" class="btn-check" value="group" />
            <label class="btn btn-outline-primary" for="who-group">Группе</label>
          </div>
        </div>

        <div v-if="kind === 'student'" class="mb-3">
          <label class="form-label" for="assign-student">Ученик</label>
          <select id="assign-student" v-model="studentId" class="form-select">
            <option v-for="s in students" :key="s.id" :value="s.id">{{ s.name }}</option>
          </select>
        </div>
        <template v-else>
          <div class="mb-3">
            <label class="form-label" for="assign-group">Группа</label>
            <select id="assign-group" v-model="groupId" class="form-select">
              <option v-for="g in groups" :key="g.id" :value="g.id">{{ g.name }}</option>
            </select>
          </div>
          <div class="mb-3">
            <label class="form-label d-block">Участники</label>
            <p v-if="members.length === 0" class="text-body-secondary">В группе нет активных учеников</p>
            <div v-for="s in members" :key="s.id" class="form-check">
              <input :id="`member-${s.id}`" v-model="selected" class="form-check-input" type="checkbox" :value="s.id" />
              <label class="form-check-label" :for="`member-${s.id}`">{{ s.name }}</label>
            </div>
          </div>
        </template>

        <div>
          <label class="form-label" for="assign-lesson">Урок (необязательно)</label>
          <select id="assign-lesson" v-model="lessonId" class="form-select">
            <option :value="null">Без урока</option>
            <option v-for="l in lessons" :key="l.id" :value="l.id">{{ shortMoment(l.start) }} {{ l.title }}</option>
          </select>
        </div>
      </div>

      <p v-if="note" :class="note.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ note.text }}</p>
      <nav class="d-flex flex-wrap gap-2">
        <button
          class="btn btn-primary"
          :disabled="saving || !who || (kind === 'group' && selected.length === 0)"
          @click="assign"
        >
          Назначить
        </button>
        <RouterLink :to="{ name: 'tests' }" class="btn btn-outline-secondary">Отмена</RouterLink>
      </nav>
    </template>
  </main>
</template>