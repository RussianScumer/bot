<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import { api, errorText } from '../api'
import { whole } from '../action'
import FilesBlock from '../components/FilesBlock.vue'
import BackLink from '../components/BackLink.vue'
import RoleNav from '../components/RoleNav.vue'
import { useSessionStore } from '../stores/session'
import { dayOf, mondayOf, moment, paymentBadge, paymentLabel, time } from '../format'
import { inTelegram, openLink } from '../telegram'
import type { Attendance, DateTimeStr, DurationChanged, HomeworkStatus, LessonCard, Message } from '../types'

const route = useRoute()
const id = computed(() => Number(route.params.id))
// Файлы загружаются прямо здесь; в Telegram их можно также получить в чате бота.
const telegram = inTelegram()
const session = useSessionStore()

const card = ref<LessonCard | null>(null)
const error = ref<string | null>(null)
// Последний ответ блока ДЗ и признак выполняющегося запроса
const note = ref<{ text: string; ok: boolean } | null>(null)
const pending = ref(false)
// Статус сдачи ДЗ (только репетитору) и черновик срока для datetime-local.
const hwStatus = ref<HomeworkStatus | null>(null)
const dueText = ref('')
// Черновик описания «ДЗ на доске»; список ДЗ перечитывается без перемонтирования.
const boardText = ref('')
const homeworkBlock = ref<InstanceType<typeof FilesBlock> | null>(null)

// Номер запроса: ответ про прежний урок не перекрывает новый.
let seq = 0

async function load(): Promise<void> {
  const my = ++seq
  error.value = null
  try {
    const c = await api.lesson(id.value)
    if (my === seq) {
      card.value = c
      hwStatus.value = null
      // Статус вспомогательный: его ошибка не прячет карточку.
      if (session.isTutor) {
        try {
          const s = await api.homeworkStatus(id.value)
          if (my === seq) hwStatus.value = s.status
        } catch {
          // без списка карточка всё равно показывается
        }
      }
    }
  } catch (err) {
    if (my === seq) error.value = errorText(err)
  }
}

watch(
  id,
  () => {
    card.value = null
    note.value = null
    hwStatus.value = null
    // Несохранённое описание и ответ запроса принадлежат прежнему уроку.
    boardText.value = ''
    load()
  },
  { immediate: true },
)

const lesson = computed(() => card.value?.lesson ?? null)

// Черновик длительности: целые минуты, предзаполняется из текущего урока (end − start).
const minutesText = ref('')
const wholeSeries = ref(false)

// Строки API — местное время репетитора без смещения: разбираем как UTC,
// чтобы перевод часов на устройстве не влиял на разницу. Перезаполняем при
// смене урока; после сохранения введённое значение и есть новая длительность.
watch(
  () => lesson.value?.id,
  () => {
    const l = lesson.value
    if (!l) return
    minutesText.value = String((Date.parse(l.end + 'Z') - Date.parse(l.start + 'Z')) / 60000)
    wholeSeries.value = false
  },
  { immediate: true },
)

// Черновик срока: datetime-local принимает «ГГГГ-ММ-ДДTЧЧ:ММ», строка API — с секундами,
// поэтому обрезаем до минут. Перезаполняем, когда сервер меняет срок (в т.ч. очистка ДЗ
// сбрасывает его); пока срок не менялся, введённое значение не трогаем.
watch(
  () => lesson.value?.homework_due,
  (due) => {
    dueText.value = due ? due.slice(0, 16) : ''
  },
  { immediate: true },
)

// «Сейчас» в поясе репетитора строкой формата API: устройство может быть в другом
// поясе, поэтому берём пояс из /api/me и сравниваем строки, как бэкенд (end <= now).
function nowInTz(tz: string): DateTimeStr {
  return new Intl.DateTimeFormat('sv-SE', {
    timeZone: tz,
    year: 'numeric', month: '2-digit', day: '2-digit',
    hour: '2-digit', minute: '2-digit', second: '2-digit',
    hourCycle: 'h23',
  }).format(new Date()).replace(' ', 'T')
}

// Урок прошёл: end <= now в поясе репетитора. Не lesson.locked: тот считает
// «прошёл» от начала урока (starts_at), а отметка ставится только после конца.
const past = computed(() => {
  const l = lesson.value
  const tz = session.me?.tz
  return l !== null && tz !== undefined && l.end <= nowInTz(tz)
})

// Ссылка «К неделе»: неделя урока, а пока урок не загружен — текущая неделя.
const weekTo = computed(() =>
  lesson.value
    ? { name: 'week', params: { monday: mondayOf(dayOf(lesson.value.start)) } }
    : { name: 'week' },
)

// Ребёнок, из карточки которого родитель пришёл (query child); иначе null.
const childId = computed<number | null>(() => {
  const q = route.query.child
  if (typeof q !== 'string') return null
  const n = Number(q)
  return Number.isInteger(n) && n > 0 ? n : null
})

// Назад: родителю к карточке ребёнка (вкладка «Занятия»), остальным к неделе.
const backTo = computed(() => {
  if (!session.isParent) return weekTo.value
  return childId.value !== null
    ? { name: 'parent-child', params: { id: childId.value }, query: { tab: 'lessons' } }
    : { name: 'parent-children' }
})
const backLabel = computed(() =>
  session.isParent ? (childId.value !== null ? 'К ребёнку' : 'Мои дети') : 'К неделе',
)

// Тесты урока: родитель несёт query child дальше, чтобы вернуться к тому же ребёнку.
const testsTo = computed(() => ({
  name: 'lesson-tests',
  params: { id: id.value },
  query: session.isParent && childId.value !== null ? { child: childId.value } : {},
}))

// Один запрос за раз; ответ сервера (или ошибка) показывается под блоком ДЗ.
// Ответ про прежний урок не показываем: seq меняется при переходе (load).
async function run(call: () => Promise<Message | void>, after?: () => void): Promise<void> {
  if (pending.value) return
  pending.value = true
  const my = seq
  try {
    const reply = await call()
    if (my === seq) {
      if (reply) note.value = { text: reply.message, ok: true }
      after?.()
    }
  } catch (err) {
    if (my === seq) note.value = { text: errorText(err), ok: false }
  } finally {
    pending.value = false
  }
}

function showHomework(): Promise<void> {
  return run(() => api.sendHomework(id.value))
}

function showWorks(): Promise<void> {
  return run(() => api.sendWorks(id.value))
}

function markAttendance(mark: Attendance | null): Promise<void> {
  return run(() => api.setAttendance(id.value, mark), () => {
    note.value = { text: 'Отметка сохранена', ok: true }
    void load()
  })
}

function saveDue(): Promise<void> {
  if (dueText.value === '') return Promise.resolve()
  return run(() => api.setHomeworkDue(id.value, dueText.value), () => {
    note.value = { text: 'Срок сохранён', ok: true }
    void load()
  })
}

function clearDue(): Promise<void> {
  return run(() => api.setHomeworkDue(id.value, null), () => {
    note.value = { text: 'Срок убран', ok: true }
    void load()
  })
}

// Задание на доске: описание обязательно; список ДЗ перечитывается, чтобы показать его.
function addBoard(): Promise<void> {
  const value = boardText.value.trim()
  const lessonId = id.value
  if (value === '') return Promise.resolve()
  return run(() => api.addBoardHomework(lessonId, value), () => {
    boardText.value = ''
    homeworkBlock.value?.reload()
    note.value = { text: 'Задание на доске добавлено', ok: true }
    void load()
  })
}

// Длительность: меняется только конец; занятое время и двойное нажатие отказывает сервер.
function saveDuration(): Promise<void> {
  const value = whole(String(minutesText.value))
  if (value === null || value <= 0) {
    note.value = { text: 'Длительность — целое число минут больше нуля', ok: false }
    return Promise.resolve()
  }
  let changed: DurationChanged | null = null
  return run(
    () =>
      api
        .setLessonDuration(id.value, { minutes: value, whole_series: wholeSeries.value })
        .then((res) => {
          changed = res
        }),
    () => {
      if (changed !== null) {
        const tail = changed.delivered ? '' : '\nУченику сообщение не доставлено'
        note.value = { text: `Длительность изменена. ${changed.summary}${tail}`, ok: true }
      }
      void load()
    },
  )
}
</script>

<template>
  <main class="lesson container py-3">
    <RoleNav v-if="session.isTutor" />
    <nav v-else class="mb-3"><BackLink :to="backTo" :label="backLabel" /></nav>
    <template v-if="lesson && card">
      <h1 class="h4 mb-3">{{ lesson.title }}</h1>
      <!-- Сводка урока — остров: у строк с датой, повтором, ссылкой и счётчиками
           нет своего контейнера, оборачиваем их; заголовок h1 остаётся снаружи. -->
      <div class="island">
        <p class="mb-2">{{ moment(lesson.start) }}–{{ time(lesson.end) }}</p>
        <p class="mb-2">{{ lesson.series_id !== null ? 'Повторяется каждую неделю' : 'Разовый урок' }}</p>
        <p class="mb-2"><span class="badge" :class="paymentBadge(lesson.payment_status)">{{ paymentLabel(lesson.payment_status) }}</span></p>
        <p v-if="lesson.group_id !== null" class="mb-2">
          {{ card.members.length ? `Участники: ${card.members.join(', ')}` : 'Участников пока нет' }}
        </p>
        <p v-if="lesson.stream_url" class="mb-2 text-break">
          <i class="bi bi-link-45deg" aria-hidden="true"></i> <a :href="lesson.stream_url" @click.prevent="openLink(lesson.stream_url)">{{ lesson.stream_url }}</a>
        </p>
        <p v-if="lesson.board_url" class="mb-2 text-break">
          <i class="bi bi-easel" aria-hidden="true"></i> <a :href="lesson.board_url" @click.prevent="openLink(lesson.board_url)">{{ lesson.board_url }}</a>
        </p>
        <p v-if="lesson.materials > 0" class="mb-2"><i class="bi bi-paperclip" aria-hidden="true"></i> Материалов: {{ lesson.materials }}</p>
        <p v-if="lesson.homework > 0 && lesson.status !== 'cancelled'" class="mb-2"><i class="bi bi-pencil-square" aria-hidden="true"></i> Задание: {{ lesson.homework }}</p>
        <p v-if="lesson.homework_due !== null" class="mb-2"><i class="bi bi-clock" aria-hidden="true"></i> Срок ДЗ: {{ moment(lesson.homework_due) }}</p>
        <!-- Родителю флаг общий: ДЗ сдано, когда сдали все его дети в уроке. -->
        <p v-if="session.isParent && lesson.homework > 0" class="mb-2">
          <template v-if="lesson.homework_submitted"><i class="bi bi-check-circle text-success" aria-hidden="true"></i> ДЗ сдано</template>
          <template v-else><i class="bi bi-x-circle text-danger" aria-hidden="true"></i> ДЗ не сдано</template>
        </p>
        <!-- Работы сохраняются и у отменённого урока -->
        <p v-if="lesson.works > 0" class="mb-2"><i class="bi bi-inbox" aria-hidden="true"></i> Работы: {{ lesson.works }}</p>
        <p v-if="lesson.tests > 0" class="mb-2"><i class="bi bi-clipboard-check" aria-hidden="true"></i> Тесты: {{ lesson.tests }}</p>
        <p v-if="lesson.locked" class="mb-2 text-body-secondary">{{ lesson.locked }}</p>
      </div>
      <section class="d-flex flex-wrap gap-2 mt-3">
        <RouterLink v-if="session.isTutor && lesson.locked === null" :to="{ name: 'move', params: { id: lesson.id } }" class="btn btn-primary">Перенести</RouterLink>
      </section>
      <!-- Длительность: только репетитору и незапертому уроку; меняется лишь конец. -->
      <!-- Секции урока — острова по таблице экранов: mb-3 назван строкой,
           mt-3 сохранён — иначе ряды кнопок между секциями прилипли бы к островам. -->
      <section v-if="session.isTutor && lesson.locked === null" class="island mt-3 mb-3">
        <h2 class="h6 text-uppercase mb-2">Длительность</h2>
        <div class="d-flex flex-wrap align-items-center gap-2">
          <input v-model="minutesText" class="form-control" style="max-width: 11rem" type="number" min="1" step="1" inputmode="numeric" aria-label="Длительность урока, мин" :disabled="pending">
          <div v-if="lesson.series_id !== null" class="form-check mb-0">
            <input id="duration-series" v-model="wholeSeries" class="form-check-input" type="checkbox" :disabled="pending">
            <label class="form-check-label" for="duration-series">Этот и следующие</label>
          </div>
          <button type="button" class="btn btn-outline-primary" :disabled="pending" @click="saveDuration">Сохранить</button>
        </div>
        <p v-if="wholeSeries && lesson.series_id !== null" class="text-body-secondary mt-2 mb-0">Следующие уроки серии станут такой же длительности.</p>
      </section>
      <!-- Срок ДЗ: только репетитору и неотменённому уроку; время местное репетитора. -->
      <section v-if="session.isTutor && lesson.status !== 'cancelled'" class="island mt-3 mb-3">
        <h2 class="h6 text-uppercase mb-2">Срок ДЗ</h2>
        <div class="d-flex flex-wrap align-items-center gap-2">
          <input v-model="dueText" class="form-control" style="max-width: 16rem" type="datetime-local" aria-label="Срок сдачи ДЗ" :disabled="pending">
          <button type="button" class="btn btn-outline-primary" :disabled="pending || dueText === ''" @click="saveDue">Сохранить</button>
          <button v-if="lesson.homework_due !== null" type="button" class="btn btn-outline-danger" :disabled="pending" @click="clearDue">Убрать срок</button>
        </div>
      </section>
      <!-- ДЗ на доске: только репетитору и неотменённому уроку; описание обязательно. -->
      <section v-if="session.isTutor && lesson.status !== 'cancelled'" class="island mt-3 mb-3">
        <h2 class="h6 text-uppercase mb-2">ДЗ на доске</h2>
        <p v-if="lesson.board_url" class="mb-2 text-break">
          <i class="bi bi-easel" aria-hidden="true"></i> <a :href="lesson.board_url" @click.prevent="openLink(lesson.board_url)">{{ lesson.board_url }}</a>
        </p>
        <textarea v-model="boardText" rows="2" class="form-control form-control-sm" placeholder="Что сделать на доске" aria-label="Описание задания на доске" :disabled="pending"></textarea>
        <button type="button" class="btn btn-outline-primary btn-sm mt-2" :disabled="pending || boardText.trim() === ''" @click="addBoard">Задать на доске</button>
      </section>
      <!-- Отметка посещаемости: текст репетитору и родителю, кнопки только репетитору, у прошедшего активного урока -->
      <section v-if="(session.isTutor || session.isParent) && lesson.status === 'active' && past" class="island mt-3 mb-3">
        <p class="mb-2">
          Посещение:
          <template v-if="lesson.attendance === 'attended'"><i class="bi bi-check-circle text-success" aria-hidden="true"></i> был</template>
          <template v-else-if="lesson.attendance === 'absent'"><i class="bi bi-x-circle text-danger" aria-hidden="true"></i> пропустил</template>
          <template v-else>не отмечено</template>
        </p>
        <div v-if="session.isTutor" class="d-flex flex-wrap gap-2">
          <button v-if="lesson.attendance !== 'attended'" type="button" class="btn btn-outline-secondary" :disabled="pending" @click="markAttendance('attended')"><i class="bi bi-check-circle text-success" aria-hidden="true"></i> Был</button>
          <button v-if="lesson.attendance !== 'absent'" type="button" class="btn btn-outline-secondary" :disabled="pending" @click="markAttendance('absent')"><i class="bi bi-x-circle text-danger" aria-hidden="true"></i> Пропустил</button>
          <button v-if="lesson.attendance !== null" type="button" class="btn btn-outline-danger" :disabled="pending" @click="markAttendance(null)"><i class="bi bi-x-lg" aria-hidden="true"></i> Снять</button>
        </div>
      </section>
      <FilesBlock
        :lesson-id="lesson.id"
        source="materials"
        :mode="session.isTutor && lesson.locked === null ? 'edit' : 'view'"
        title="Материалы"
        @changed="load"
      />
      <!-- ДЗ доступно любому неотменённому уроку, включая прошедшие -->
      <template v-if="lesson.status !== 'cancelled'">
        <template v-if="telegram && !session.isParent">
          <section class="d-flex flex-wrap gap-2 mt-3">
            <button v-if="lesson.homework > 0" class="btn btn-outline-secondary" :disabled="pending" @click="showHomework">Показать ДЗ</button>
            <button v-if="lesson.works > 0" class="btn btn-outline-secondary" :disabled="pending" @click="showWorks"><i class="bi bi-inbox" aria-hidden="true"></i> Работы: {{ lesson.works }}</button>
          </section>
        </template>
        <FilesBlock
          ref="homeworkBlock"
          :lesson-id="lesson.id"
          source="homework"
          :submitted="lesson.homework_submitted"
          :mode="session.isTutor ? 'edit' : 'view'"
          title="Задание"
          @changed="load"
        />
        <section class="d-flex flex-wrap gap-2 mt-3">
          <RouterLink :to="testsTo" class="btn btn-outline-secondary">
            <i class="bi bi-clipboard-check" aria-hidden="true"></i> Тесты<template v-if="lesson.tests > 0">: {{ lesson.tests }}</template>
          </RouterLink>
          <RouterLink v-if="session.isTutor" :to="{ name: 'tests', query: { lesson: lesson.id } }" class="btn btn-outline-secondary">Назначить тест</RouterLink>
        </section>
      </template>
      <!-- Работы сохраняются и у отменённого урока -->
      <FilesBlock
        :lesson-id="lesson.id"
        source="works"
        mode="view"
        title="Работы"
        @changed="load"
      />
      <!-- Кто сдал ДЗ: только репетитору; «поздно» — сдал после срока. -->
      <section v-if="session.isTutor && hwStatus !== null && (lesson.homework > 0 || lesson.homework_due !== null)" class="island mt-3 mb-3">
        <h2 class="h6 text-uppercase mb-2">Сдача ДЗ</h2>
        <p class="mb-2">Сдали: {{ hwStatus.submitted }} из {{ hwStatus.total }}</p>
        <ul v-if="hwStatus.students.length > 0" class="list-group">
          <li v-for="s in hwStatus.students" :key="s.student_id" class="list-group-item">
            <div class="d-flex flex-wrap align-items-center gap-2">
              <span class="fw-semibold">{{ s.name }}</span>
              <span v-if="s.submitted_at !== null" class="badge text-bg-success"><i class="bi bi-check-circle" aria-hidden="true"></i> Сдано</span>
              <span v-else class="badge text-bg-secondary"><i class="bi bi-x-circle" aria-hidden="true"></i> Не сдано</span>
              <span v-if="s.late" class="badge text-bg-warning"><i class="bi bi-exclamation-triangle" aria-hidden="true"></i> поздно</span>
              <span v-if="s.submitted_at !== null" class="text-body-secondary small">{{ moment(s.submitted_at) }}</span>
            </div>
          </li>
        </ul>
        <p v-else class="text-body-secondary mb-0">Участников пока нет</p>
      </section>
      <p v-if="note" class="mt-2 mb-0" style="white-space: pre-line" :class="note.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ note.text }}</p>
      <nav class="d-flex flex-wrap gap-2 mt-3">
        <RouterLink v-if="session.isTutor && lesson.group_id !== null" :to="{ name: 'group', params: { id: lesson.group_id } }" class="btn btn-outline-secondary">
          <i class="bi bi-people" aria-hidden="true"></i> Состав
        </RouterLink>
      </nav>
    </template>
    <p v-else-if="!error" class="text-body-secondary">Загрузка…</p>
    <template v-if="error">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="load()">Повторить</button>
    </template>
  </main>
</template>
