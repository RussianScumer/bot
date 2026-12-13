<script setup lang="ts">
import { computed, ref } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { SurveyComponent } from 'survey-vue3-ui'
import { api, errorText } from '../api'
import { haptic } from '../telegram'
import RoleNav from '../components/RoleNav.vue'
import {
  TYPE_LABELS, buildKey, buildSurvey, builderError, makeSurvey, newOption, newQuestion,
  nextQuestionName, parseTest,
} from '../survey'
import type { BuilderQuestion, QuestionType } from '../survey'

const route = useRoute()
const router = useRouter()
const id = route.name === 'test-edit' ? Number(route.params.id) : null

const title = ref('')
const allowRetakes = ref(false)
const pausable = ref(false)
const questions = ref<BuilderQuestion[]>([])
const error = ref<string | null>(null)
const note = ref<string | null>(null)
const saving = ref(false)
const loaded = ref(id === null)
const preview = ref(false)

async function load(): Promise<void> {
  if (id === null) return
  error.value = null
  try {
    const test = await api.test(id)
    title.value = test.title
    allowRetakes.value = test.allow_retakes
    pausable.value = test.pausable
    questions.value = parseTest(test)
    loaded.value = true
  } catch (err) {
    error.value = errorText(err)
  }
}
load()

const previewSurvey = computed(() => {
  if (!preview.value) return null
  const survey = makeSurvey(buildSurvey(questions.value))
  survey.mode = 'display'
  return survey
})

function addQuestion(): void {
  questions.value.push(newQuestion(nextQuestionName(questions.value)))
}

function removeQuestion(i: number): void {
  questions.value.splice(i, 1)
}

function move(i: number, delta: number): void {
  const j = i + delta
  if (j < 0 || j >= questions.value.length) return
  const [q] = questions.value.splice(i, 1)
  questions.value.splice(j, 0, q)
}

function setType(q: BuilderQuestion, type: QuestionType): void {
  q.type = type
  q.correct = []
  if ((type === 'single' || type === 'multiple') && q.options.length < 2) {
    q.options = [newOption(), newOption()]
  }
}

function markCorrect(q: BuilderQuestion, value: string, on: boolean): void {
  if (q.type === 'single') {
    q.correct = on ? [value] : []
  } else if (on) {
    if (!q.correct.includes(value)) q.correct.push(value)
  } else {
    q.correct = q.correct.filter((v) => v !== value)
  }
}

async function save(): Promise<void> {
  if (saving.value) return
  note.value = null
  const problem = builderError(title.value, questions.value)
  if (problem) {
    note.value = problem
    haptic('error')
    return
  }
  saving.value = true
  const body = {
    title: title.value.trim(),
    json: buildSurvey(questions.value),
    answers: buildKey(questions.value),
    allow_retakes: allowRetakes.value,
    pausable: pausable.value,
  }
  try {
    if (id === null) await api.createTest(body)
    else await api.updateTest(id, body)
    haptic('success')
    router.push({ name: 'tests' })
  } catch (err) {
    note.value = errorText(err)
    haptic('error')
  } finally {
    saving.value = false
  }
}
</script>

<template>
  <main class="test-builder container py-3">
    <RoleNav />
    <h1 class="h4 mb-3">{{ id === null ? 'Новый тест' : 'Изменение теста' }}</h1>
    <template v-if="error !== null">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <p v-else-if="!loaded" class="text-body-secondary">Загрузка…</p>
    <template v-else>
      <!-- Название и пересдачи — остров: у полей нет общего контейнера,
           оборачиваем их; mb-3 переезжает с последнего поля на обёртку. -->
      <div class="island mb-3">
        <div class="mb-3">
          <label class="form-label" for="test-title">Название</label>
          <input id="test-title" v-model="title" class="form-control" placeholder="Контрольная по алгебре" />
        </div>
        <div class="form-check">
          <input id="test-retakes" v-model="allowRetakes" class="form-check-input" type="checkbox" />
          <label class="form-check-label" for="test-retakes">
            Разрешить пересдачи до проверки
          </label>
        </div>
        <div class="form-check">
          <input id="test-pausable" v-model="pausable" class="form-check-input" type="checkbox" />
          <label class="form-check-label" for="test-pausable">
            Разрешить паузу во время прохождения
          </label>
        </div>
      </div>

      <div v-for="(q, i) in questions" :key="q.name" class="card mb-3">
        <div class="card-body">
          <div class="d-flex flex-wrap align-items-center gap-2 mb-2">
            <span class="fw-semibold">Вопрос {{ i + 1 }}</span>
            <select class="form-select form-select-sm w-auto" :value="q.type" @change="setType(q, ($event.target as HTMLSelectElement).value as QuestionType)">
              <option v-for="(label, type) in TYPE_LABELS" :key="type" :value="type">{{ label }}</option>
            </select>
            <div class="ms-auto d-flex gap-1">
              <button class="btn btn-outline-secondary btn-sm" :disabled="i === 0" title="Выше" aria-label="Выше" @click="move(i, -1)"><i class="bi bi-arrow-up" aria-hidden="true"></i></button>
              <button class="btn btn-outline-secondary btn-sm" :disabled="i === questions.length - 1" title="Ниже" aria-label="Ниже" @click="move(i, 1)"><i class="bi bi-arrow-down" aria-hidden="true"></i></button>
              <button class="btn btn-outline-danger btn-sm" title="Удалить вопрос" aria-label="Удалить вопрос" @click="removeQuestion(i)"><i class="bi bi-x-lg" aria-hidden="true"></i></button>
            </div>
          </div>
          <textarea v-model="q.title" class="form-control mb-2" rows="2" placeholder="Текст вопроса"></textarea>
          <template v-if="q.type === 'single' || q.type === 'multiple'">
            <p class="text-body-secondary small mb-1">
              {{ q.type === 'single' ? 'Отметьте один правильный вариант' : 'Отметьте все правильные варианты' }}
            </p>
            <div v-for="o in q.options" :key="o.value" class="d-flex align-items-center gap-2 mb-1">
              <input
                v-if="q.type === 'single'"
                class="form-check-input mt-0"
                type="radio"
                :name="`correct-${q.name}`"
                :checked="q.correct.includes(o.value)"
                @change="markCorrect(q, o.value, true)"
              />
              <input
                v-else
                class="form-check-input mt-0"
                type="checkbox"
                :checked="q.correct.includes(o.value)"
                @change="markCorrect(q, o.value, ($event.target as HTMLInputElement).checked)"
              />
              <input v-model="o.text" class="form-control form-control-sm" placeholder="Вариант ответа" />
              <button class="btn btn-outline-danger btn-sm" :disabled="q.options.length <= 2" @click="q.options = q.options.filter((x) => x.value !== o.value); q.correct = q.correct.filter((v) => v !== o.value)" aria-label="Удалить вариант"><i class="bi bi-x-lg" aria-hidden="true"></i></button>
            </div>
            <button class="btn btn-outline-secondary btn-sm mt-1" @click="q.options.push(newOption())">Добавить вариант</button>
          </template>
          <template v-else-if="q.type === 'typed'">
            <label class="form-label small mb-1" :for="`typed-${q.name}`">Правильный ответ</label>
            <input
              :id="`typed-${q.name}`"
              class="form-control form-control-sm"
              :value="q.correct[0] ?? ''"
              placeholder="Ответ символ в символ, как должен ввести ученик"
              @input="q.correct = [($event.target as HTMLInputElement).value]"
            />
            <p class="text-body-secondary small mb-0 mt-1">Сравнение посимвольное: регистр и пробелы важны</p>
          </template>
          <p v-else class="text-body-secondary small mb-0">
            Ученик ответит текстом и сможет приложить файлы. Ответ проверяет репетитор.
          </p>
          <div class="mt-2">
            <label class="form-label small mb-1" :for="`explanation-${q.name}`">Пояснение</label>
            <textarea :id="`explanation-${q.name}`" v-model="q.explanation" class="form-control" rows="2"></textarea>
            <p class="text-body-secondary small mb-0 mt-1">Ученик увидит пояснение после сдачи теста</p>
          </div>
        </div>
      </div>

      <div class="d-flex flex-wrap gap-2 mb-3">
        <button class="btn btn-outline-primary" @click="addQuestion"><i class="bi bi-plus-lg" aria-hidden="true"></i> Добавить вопрос</button>
        <button class="btn btn-outline-secondary" @click="preview = !preview">
          {{ preview ? 'Скрыть предпросмотр' : 'Предпросмотр' }}
        </button>
      </div>
      <div v-if="previewSurvey" class="rounded p-3 mb-3 bg-body-tertiary">
        <SurveyComponent :survey="previewSurvey" />
      </div>

      <p v-if="note" class="text-danger-emphasis">{{ note }}</p>
      <nav class="d-flex flex-wrap gap-2">
        <button class="btn btn-primary" :disabled="saving" @click="save">Сохранить</button>
        <RouterLink :to="{ name: 'tests' }" class="btn btn-outline-secondary">Отмена</RouterLink>
      </nav>
    </template>
  </main>
</template>