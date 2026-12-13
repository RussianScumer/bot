<script setup lang="ts">
import { computed, ref, shallowRef, watch } from 'vue'
import { useRoute } from 'vue-router'
import { SurveyComponent } from 'survey-vue3-ui'
import type { QuestionFileModel, SurveyModel } from 'survey-core'
import { ApiError, api, downloadUpload, errorText, uploadTestFile } from '../api'
import { haptic } from '../telegram'
import { scoreText } from '../format'
import { makeSurvey } from '../survey'
import BackLink from '../components/BackLink.vue'
import { useSessionStore } from '../stores/session'
import type { AssignmentDetail, AssignmentIdentity, Attempt, Submission } from '../types'

const route = useRoute()
const id = computed(() => Number(route.params.assignmentId))
const session = useSessionStore()

// Ребёнок, из карточки которого родитель пришёл (query child); иначе null.
const childId = computed<number | null>(() => {
  const q = route.query.child
  if (typeof q !== 'string') return null
  const n = Number(q)
  return Number.isInteger(n) && n > 0 ? n : null
})

// Назад: родителю к карточке ребёнка (вкладка «Тесты»), ученику к его тестам.
const backTo = computed(() => {
  if (!session.isParent) return { name: 'my-tests' }
  return childId.value !== null
    ? { name: 'parent-child', params: { id: childId.value }, query: { tab: 'tests' } }
    : { name: 'parent-children' }
})
const backLabel = computed(() =>
  session.isParent ? (childId.value !== null ? 'К ребёнку' : 'Мои дети') : 'Мои тесты',
)

const detail = ref<AssignmentDetail | null>(null)
const error = ref<string | null>(null)
const note = ref<string | null>(null)
const submitting = ref(false)
// Идёт запрос паузы или продолжения: кнопки не дублируют действие.
const pending = ref(false)
// Идёт прохождение (новая попытка) или показ результата.
const taking = ref(false)
// shallowRef: модель SurveyJS — класс, глубокое разворачивание ref ломает её тип.
const runner = shallowRef<SurveyModel | null>(null)
const result = shallowRef<SurveyModel | null>(null)
// Загрузки файлов, ещё не получившие ответ сервера: пауза ждёт их, чтобы
// вложения попали в черновик.
const uploads = new Set<Promise<void>>()

const submission = computed<Submission | null>(() => detail.value?.submission ?? null)
const attempt = computed<Attempt | null>(() => detail.value?.attempt ?? null)
// Пауза активна, пока пересдача не закрыта проверкой или запретом пересдач:
// тогда результат важнее оставшегося хвоста паузы.
const paused = computed(() =>
  attempt.value?.paused_at != null
  && (submission.value === null
    || (detail.value?.assignment.allow_retakes === true && submission.value.status !== 'reviewed')),
)
const canRetake = computed(() =>
  !session.isParent
  && detail.value !== null
  && detail.value.assignment.allow_retakes
  && submission.value !== null
  && submission.value.status !== 'reviewed',
)
// Есть ли вопросы с ручной проверкой (текст + файл): только они ждут репетитора.
const hasManual = computed(() =>
  detail.value?.json.pages.some((p) => p.elements.some((el) => el.type === 'comment')) ?? false,
)

let seq = 0

/** Возвращает поколение загрузки: поздний ответ сверяет с ним свою заметку. */
async function load(): Promise<number> {
  const my = ++seq
  error.value = null
  note.value = null
  try {
    const d = await api.assignment(id.value)
    if (my !== seq) return my
    applyDetail(d)
  } catch (err) {
    if (my === seq) error.value = errorText(err)
  }
  return my
}

/** Одна очередь показа для загрузки и обновления после сдачи. */
function applyDetail(d: AssignmentDetail): void {
  detail.value = d
  // Пауза важнее результата, пока пересдача открыта. Проверенная сдача или
  // запрет пересдач закрывают продолжение: показываем результат.
  if (paused.value) {
    taking.value = true
    runner.value = null
    result.value = null
    return
  }
  if (d.submission === null) {
    // Родитель не начинает прохождение: без сдачи шаблон покажет «Тест ещё не сдан».
    if (!session.isParent) startTaking(d.attempt.draft)
    return
  }
  // Продолженная пересдача ещё не сдана: черновик остался после Resume.
  if (!session.isParent
    && d.assignment.allow_retakes
    && d.submission.status !== 'reviewed'
    && d.attempt.draft !== undefined) {
    startTaking(d.attempt.draft)
    return
  }
  showResult(d.submission)
}

watch(id, () => {
  detail.value = null
  runner.value = null
  result.value = null
  load()
}, { immediate: true })

/** Серверная загрузка включается только при storeDataAsText=false; старые
 *  снимки этого не хранят, поэтому выставляем флаг на модели прохождения. */
function enableFileUploads(survey: SurveyModel): void {
  for (const question of survey.getAllQuestions()) {
    if (question.getType() === 'file') {
      (question as QuestionFileModel).storeDataAsText = false
    }
  }
}

/** Модель прохождения: загрузка файлов на сервер и сдача по «Завершить». */
function startTaking(data?: Record<string, unknown>): void {
  if (session.isParent) return // родитель только смотрит результат, не сдаёт
  if (!detail.value) return
  const target = id.value
  const identity: AssignmentIdentity = { token: detail.value.attempt.token }
  const survey = makeSurvey(detail.value.json)
  enableFileUploads(survey)
  survey.showCompletedPage = false
  // Скачивание нужно до data: уже сохранённые файлы черновика грузят превью
  // через подписанный путь, а не как data URL.
  attachDownload(survey)
  if (data) survey.data = data
  // Пакет файлов остаётся за той попыткой и той формой, где начался:
  // после перехода файлы не уходят в другое назначение.
  const targetGone = () => runner.value !== survey || id.value !== target
  // Пауза уже снимает ответы: новый пакет в этот черновик не попадёт.
  // Уже принятый пакет догружает все файлы — пауза ждёт его, и снимок
  // получает каждое вложение, а не только первое.
  const refuse = () => pending.value || targetGone()
  survey.onUploadFiles.add((_, options) => {
    const task = (async () => {
      if (refuse()) {
        options.callback([], ['Загрузка отменена'])
        return
      }
      const uploaded: { file: File; content: string }[] = []
      const errors: string[] = []
      for (const file of options.files) {
        // Переход обрывает пакет: остальные файлы принадлежат другой форме.
        if (targetGone()) {
          errors.push('Загрузка отменена')
          break
        }
        try {
          const { url } = await uploadTestFile(target, identity, options.question.name, file)
          uploaded.push({ file, content: url })
        } catch (err) {
          errors.push(`${file.name}: ${errorText(err)}`)
        }
      }
      // Уже загруженные файлы не теряются, даже если пакет прерван переходом.
      if (errors.length > 0) options.callback(uploaded, errors)
      else options.callback(uploaded)
    })()
    uploads.add(task)
    void task.then(
      () => uploads.delete(task),
      () => uploads.delete(task),
    )
  })
  // Завершение, поставленное в очередь после загрузки, не должно пометить
  // форму сданной, пока идёт пауза: при её отказе ученик продолжит с ответами.
  survey.onCompleting.add((_, options) => {
    if (pending.value || runner.value !== survey) {
      options.allow = false
      options.message = 'Дождитесь окончания паузы'
    }
  })
  survey.onComplete.add((sender) => {
    void submit(sender.data)
  })
  runner.value = survey
  result.value = null
  taking.value = true
}

async function submit(data: Record<string, unknown>): Promise<void> {
  if (submitting.value || pending.value) return
  submitting.value = true
  note.value = null
  const my = seq
  const target = id.value
  const current = attempt.value
  const identity = current ? { token: current.token } : undefined
  try {
    const saved = await api.submitTest(target, data, current?.version, identity)
    haptic('success')
    if (my !== seq) return
    if (detail.value) {
      detail.value.submission = saved
      // Пересдача сразу после сдачи несёт актуальную версию, даже если
      // обновление деталей ниже не удалось.
      const latest = attempt.value
      if (latest) {
        detail.value.attempt = {
          ...latest,
          paused_at: null,
          draft: undefined,
          version: latest.version + 1,
        }
      }
    }
    // После сдачи сервер отдаёт json с пояснениями — обновляем снимок для результата.
    // Свежие детали применяются той же очередью, что и загрузка: другая вкладка
    // могла уже продолжить пересдачу, и тогда черновик важнее старого результата.
    let fresh: AssignmentDetail | null = null
    try {
      fresh = await api.assignment(id.value)
    } catch {
      // Пояснения не получены: результат из кэшированного снимка, без ошибки.
    }
    if (my !== seq) return
    if (fresh) applyDetail(fresh)
    else showResult(saved)
  } catch (err) {
    if (my !== seq) return
    note.value = errorText(err)
    haptic('error')
    if (err instanceof ApiError && err.status === 409) {
      // Устаревшая вкладка: загруженное состояние — правда (результат или пауза).
      const reloaded = await load()
      // Перезагрузка, которую обогнал переход (A→B→A), не пишет чужую заметку.
      if (reloaded === seq && id.value === target) note.value = errorText(err)
    } else {
      // Возвращаем ответы ученику: можно поправить и сдать снова.
      startTaking(data)
    }
  } finally {
    submitting.value = false
  }
}

/** Скачивание загруженных файлов в моделях прохождения и результата. */
function attachDownload(survey: SurveyModel): void {
  survey.onDownloadFile.add((_, options) => {
    void (async () => {
      const match = typeof options.content === 'string'
        ? options.content.match(/\/api\/uploads\/(\d+)/)
        : null
      if (!match) {
        options.callback('error', 'Файл недоступен')
        return
      }
      try {
        // Скачивание идёт по подписанному пути с сессией; SurveyJS ждёт
        // в content полный data URL — по нему открываются и картинки.
        const blob = await downloadUpload(Number(match[1]))
        const dataUrl = await blobToDataUrl(blob)
        options.callback('success', dataUrl)
      } catch (err) {
        options.callback('error', errorText(err))
      }
    })()
  })
}

/** Модель результата: только чтение, файлы скачиваются с подписью. */
function showResult(saved: Submission): void {
  if (!detail.value) return
  const survey = makeSurvey(detail.value.json)
  survey.mode = 'display'
  survey.data = saved.answers
  // Пояснения репетитора — под каждым вопросом, только в модели результата.
  for (const el of detail.value.json.pages.flatMap((p) => p.elements)) {
    if (el.type === 'file') continue // приложение текстового вопроса
    const parts: string[] = []
    // Ожидаемый ответ точного вопроса виден только после сдачи (typed_answers с сервера).
    // Кавычки показывают краевые пробелы; pre-wrap ниже сохраняет остальные.
    if (el.type === 'text') {
      const expected = detail.value.typed_answers?.[el.name]
      if (typeof expected === 'string') parts.push(`Правильный ответ: «${expected}»`)
    }
    const explanation = (el.explanation ?? '').trim()
    if (explanation) parts.push(explanation)
    if (parts.length === 0) continue
    const q = survey.getQuestionByName(el.name)
    if (!q) continue
    q.description = parts.join('\n')
    q.descriptionLocation = 'underInput'
  }
  attachDownload(survey)
  result.value = survey
  runner.value = null
  taking.value = false
}

function blobToDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(String(reader.result))
    reader.onerror = () => reject(reader.error)
    reader.readAsDataURL(blob)
  })
}

/** Пауза: ответы уходят на сервер; вопросы скрываются только после успеха. */
async function pause(): Promise<void> {
  if (pending.value || submitting.value || !runner.value || !attempt.value) return
  const my = seq
  const survey = runner.value
  const target = id.value
  const current = attempt.value
  const identity = { token: current.token }
  pending.value = true
  note.value = null
  // Снимок ответов должен быть последним: пока запрос идёт, форма не
  // принимает правки, новые файлы и завершение.
  survey.readOnly = true
  try {
    if (uploads.size > 0) await Promise.allSettled([...uploads])
    if (my !== seq) return
    const state = await api.pauseTest(
      target,
      survey.data as Record<string, unknown>,
      current.version,
      identity,
    )
    if (my !== seq) return
    haptic('success')
    if (detail.value) detail.value.attempt = state
    runner.value = null
    result.value = null
    taking.value = true
  } catch (err) {
    if (my !== seq) return
    // Та же форма и те же ответы остаются: паузу можно повторить.
    survey.readOnly = false
    note.value = errorText(err)
    haptic('error')
  } finally {
    pending.value = false
  }
}

/** Продолжение: черновик ответов возвращается в форму. */
async function resume(): Promise<void> {
  if (pending.value || !attempt.value) return
  const my = seq
  const target = id.value
  const current = attempt.value
  const identity = { token: current.token }
  pending.value = true
  note.value = null
  try {
    const state = await api.resumeTest(target, current.version, identity)
    if (my !== seq) return
    haptic('success')
    if (detail.value) detail.value.attempt = state
    startTaking(state.draft)
  } catch (err) {
    if (my !== seq) return
    haptic('error')
    if (err instanceof ApiError && err.status === 409) {
      const reloaded = await load()
      // Поздний ответ не пишет ошибку ни в другую карточку, ни в A после A→B→A.
      if (reloaded === seq && id.value === target) note.value = errorText(err)
    } else {
      note.value = errorText(err)
    }
  } finally {
    pending.value = false
  }
}

function retake(): void {
  note.value = null
  startTaking()
}
</script>

<template>
  <main class="test-take container py-3">
    <nav class="mb-3"><BackLink :to="backTo" :label="backLabel" /></nav>
    <template v-if="detail">
      <h1 class="h4 mb-3">{{ detail.assignment.title }}</h1>
      <!-- Пауза: вопросы скрыты, ответы сохранены -->
      <div v-if="paused" class="alert alert-info">
        <p class="mb-1 fw-semibold">Тест на паузе</p>
        <p class="mb-2 text-body-secondary small">Ответы сохранены. Вернитесь, когда будете готовы.</p>
        <button v-if="!session.isParent" class="btn btn-primary btn-sm" :disabled="pending" @click="resume">Продолжить</button>
      </div>

      <!-- Прохождение -->
      <template v-else-if="taking && runner">
        <div v-if="attempt?.pausable && !session.isParent" class="d-flex justify-content-end mb-2">
          <button class="btn btn-outline-secondary btn-sm" :disabled="pending || submitting" @click="pause">Пауза</button>
        </div>
        <SurveyComponent :survey="runner" />
        <p v-if="submitting" class="text-body-secondary mt-2">Отправка ответов…</p>
      </template>

      <!-- Результат -->
      <template v-else-if="result && submission">
        <div class="alert alert-info">
          <p v-if="scoreText(submission.auto_score, submission.auto_total)" class="mb-1">
            Автопроверка: <span class="fw-semibold">{{ scoreText(submission.auto_score, submission.auto_total) }}</span>
          </p>
          <p v-if="submission.status === 'submitted' && hasManual" class="mb-0">
            Текстовые ответы ждут проверки репетитора.
          </p>
          <template v-else>
            <p class="mb-1">Оценка: <span class="fw-semibold">{{ submission.grade }}</span></p>
            <p v-if="submission.comment" class="mb-0" style="white-space: pre-wrap">{{ submission.comment }}</p>
          </template>
        </div>
        <SurveyComponent :survey="result" />
        <nav class="d-flex flex-wrap gap-2 mt-3">
          <button v-if="canRetake" class="btn btn-primary" @click="retake">Пройти ещё раз</button>
        </nav>
      </template>

      <!-- Родителю без сдачи: заглушка вместо формы прохождения -->
      <p v-if="session.isParent && submission === null && !paused" class="text-body-secondary">Тест ещё не сдан</p>

      <p v-if="note" class="text-danger-emphasis mt-2">{{ note }}</p>
    </template>
    <p v-else-if="!error" class="text-body-secondary">Загрузка…</p>
    <template v-if="error">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
  </main>
</template>

<style scoped>
/* Пояснения под вопросом сохраняют переносы строк (SurveyJS их не задаёт). */
.test-take :deep(.sd-question__description) {
  white-space: pre-wrap;
}
</style>