<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import { useAction, whole } from '../action'
import type { Note } from '../action'
import { api, errorText, openReceipt, saveReceipt } from '../api'
import { count, date, dayOf, moment, shortMoment, sizeText } from '../format'
import { confirm } from '../telegram'
import BackLink from '../components/BackLink.vue'
import type {
  Consumption, ConsumptionReason, Lesson, Payment, PaymentPatch, PendingItem, Receipt,
  SeriesOption, StudentPaymentSettings, StudentPaymentSettingsPatch,
} from '../types'

const LESSONS: [string, string, string] = ['занятие', 'занятия', 'занятий']
const DUE_RE = /^\d{4}-\d{2}-\d{2}$/

const route = useRoute()
const id = Number(route.params.id)

const studentName = ref('')
const price = ref<number | null>(null)
const payments = ref<Payment[] | null>(null)
const series = ref<SeriesOption[]>([])
const error = ref<string | null>(null)
const { busy, run } = useAction()
const listNote = ref<Note | null>(null)
const addNote = ref<Note | null>(null)
const settings = ref<StudentPaymentSettings>({
  individual: 'package', group: 'package', recipient: 'student', parent_linked: false,
})
const settingsNote = ref<Note | null>(null)

async function load(): Promise<void> {
  error.value = null
  try {
    const [res, students] = await Promise.all([api.studentPayments(id), api.students()])
    price.value = res.price
    payments.value = res.payments
    series.value = res.series
    settings.value = res.settings
    consumptions.value = res.consumptions
    pending.value = res.pending
    studentName.value = students.find((s) => s.id === id)?.name ?? 'ученик'
  } catch (err) {
    error.value = errorText(err)
  }
}
load()

// Настройки оплаты: частичный патч по одному полю; ответ заменяет все настройки.
async function saveSettings(patch: StudentPaymentSettingsPatch): Promise<void> {
  if (busy.value) return
  const ok = await run(settingsNote, async () => {
    settings.value = await api.setStudentPaymentSettings(id, patch)
    return 'Настройки сохранены'
  })
  if (!ok) await load()
}

function replace(p: Payment): void {
  if (!payments.value) return
  const i = payments.value.findIndex((x) => x.id === p.id)
  if (i >= 0) payments.value[i] = p
}

async function togglePaid(p: Payment): Promise<void> {
  if (busy.value) return
  await run(listNote, async () => {
    const updated = await api.updatePayment(p.id, { paid: !p.paid })
    replace(updated)
    return updated.paid ? 'Счёт оплачен' : 'Оплата снята'
  })
  // Оплата счёта за урок пишет строку журнала; снятие меняет остатки — обновляем всё.
  await load()
}

// Правка числа занятий, суммы и срока прямо в строке.
const editing = ref<number | null>(null)
const editLessons = ref('')
const editAmount = ref('')
const editDue = ref('')

function startEdit(p: Payment): void {
  editing.value = p.id
  editLessons.value = String(p.lessons)
  editAmount.value = String(p.amount)
  editDue.value = p.due
}

const editValid = computed(() => {
  const l = whole(editLessons.value)
  const a = whole(editAmount.value)
  return l !== null && l >= 1 && a !== null && a >= 0 && DUE_RE.test(editDue.value)
})

async function saveEdit(p: Payment): Promise<void> {
  if (busy.value || !editValid.value) return
  // В патч — только изменённые поля; пустой патч не отправляем.
  const patch: PaymentPatch = {}
  const l = whole(editLessons.value)
  const a = whole(editAmount.value)
  if (l !== null && l !== p.lessons) patch.lessons = l
  if (a !== null && a !== p.amount) patch.amount = a
  if (editDue.value !== p.due) patch.due = editDue.value
  editing.value = null
  if (Object.keys(patch).length === 0) return
  const ok = await run(listNote, async () => {
    replace(await api.updatePayment(p.id, patch))
    return 'Счёт изменён'
  })
  if (!ok) await load()
}

async function remove(p: Payment): Promise<void> {
  if (busy.value) return
  if (!(await confirm(`Удалить счёт: ${count(p.lessons, LESSONS)}, ${p.amount} ₽? Это действие нельзя отменить.`))) return
  await run(listNote, async () => {
    await api.deletePayment(p.id)
    payments.value = payments.value?.filter((x) => x.id !== p.id) ?? null
    return 'Счёт удалён'
  })
  await load()
}

// Чеки счёта: раскрыт один счёт за раз; список грузится при каждом раскрытии.
const receiptsFor = ref<number | null>(null)
const receipts = ref<Receipt[] | null>(null)
const receiptsError = ref<string | null>(null)
const receiptsLoading = ref(false)
let receiptsSeq = 0

async function openReceipts(p: Payment): Promise<void> {
  const my = ++receiptsSeq
  receiptsFor.value = p.id
  receipts.value = null
  receiptsError.value = null
  receiptsLoading.value = true
  try {
    const list = (await api.paymentReceipts(p.id)).receipts
    if (my === receiptsSeq) receipts.value = list
  } catch (err) {
    if (my === receiptsSeq) receiptsError.value = errorText(err)
  } finally {
    if (my === receiptsSeq) receiptsLoading.value = false
  }
}

function toggleReceipts(p: Payment): void {
  if (receiptsFor.value === p.id) {
    receiptsSeq++
    receiptsFor.value = null
    receipts.value = null
    receiptsError.value = null
  } else {
    void openReceipts(p)
  }
}

async function openReceiptFile(r: Receipt): Promise<void> {
  if (busy.value) return
  await run(listNote, async () => {
    await openReceipt(r.id)
    return 'Чек открыт в новой вкладке'
  })
}

async function saveReceiptFile(r: Receipt): Promise<void> {
  if (busy.value) return
  await run(listNote, async () => {
    await saveReceipt(r.id, r.filename)
    return 'Чек сохранён'
  })
}

// Подтверждение оплаты по чеку (решение 4): только неоплаченный счёт; тот же
// атомарный переход, что у кнопки «Оплатить». Журнал мог измениться — load().
async function confirmPayment(p: Payment): Promise<void> {
  if (busy.value || p.paid) return
  await run(listNote, async () => {
    replace(await api.updatePayment(p.id, { paid: true }))
    return 'Оплата подтверждена'
  })
  await load()
}

const consumptions = ref<Consumption[]>([])

// Подписи причин журнала по-русски; в бэкенде их нет — установлены здесь.
// «Пропуск, ждёт решения» дословно совпадает с LessonPaid::label.
function reasonLabel(reason: ConsumptionReason, delta: number): string {
  switch (reason) {
    case 'attended': return 'Посещение'
    case 'absence_burn': return 'Пропуск без предупреждения'
    case 'paid': return 'Оплата урока'
    case 'manual': return delta < 0 ? 'Ручное списание' : 'Ручной возврат'
    case 'forgiven': return 'Пропуск прощён'
    case 'pending': return 'Пропуск, ждёт решения'
  }
}

function deltaText(delta: number): string {
  if (delta === 0) return '0'
  return delta > 0 ? `+${delta}` : `−${-delta}`
}

const pending = ref<PendingItem[]>([])
const queueNote = ref<Note | null>(null)

// Очередь пропусков: «списать» заново выбирает FIFO на сервере, «простить»
// сохраняет баланс. Решение меняет журнал и остатки — после него load().
async function resolve(item: PendingItem, decision: 'consume' | 'forgive'): Promise<void> {
  if (busy.value) return
  const question = decision === 'consume'
    ? `Списать занятие за пропуск ${moment(item.lesson_start)} без предупреждения?`
    : `Простить пропуск ${moment(item.lesson_start)}? Занятие останется на балансе.`
  if (!(await confirm(question))) return
  await run(queueNote, async () => {
    await api.resolveConsumption(item.id, { decision })
    return decision === 'consume' ? 'Занятие списано' : 'Пропуск прощён'
  })
  await load()
}

// Ручная правка ±1 (решение 7): цель — оплаченный счёт этого ученика. Границы
// проверяет сервис (BALANCE_EMPTY/BALANCE_FULL); кнопки гасим по тому же правилу.
const manualId = ref<number | ''>('')
const manualNote = ref<Note | null>(null)
const paidPayments = computed(() => (payments.value ?? []).filter((p) => p.paid))
const manualPayment = computed(() => paidPayments.value.find((p) => p.id === manualId.value) ?? null)
const canBurn = computed(() => manualPayment.value !== null && manualPayment.value.remaining > 0)
const canRestore = computed(() => manualPayment.value !== null && manualPayment.value.remaining < manualPayment.value.lessons)

async function adjust(delta: 1 | -1): Promise<void> {
  const pid = manualId.value
  if (busy.value || pid === '') return
  await run(manualNote, async () => {
    await api.adjustConsumption(id, { payment_id: pid, delta })
    return delta === -1 ? 'Занятие списано' : 'Занятие возвращено'
  })
  await load()
}

// Форма добавления: пакет по серии или счёт за один урок (per_lesson, решение 5).
const seriesId = ref<number | ''>('')
const newLessons = ref('')
const newAmount = ref('')
const newDue = ref('')
const addKind = ref<'package' | 'lesson'>('package')
const lessonId = ref<number | ''>('')
const pickerLessons = ref<Lesson[] | null>(null)
const pickerError = ref<string | null>(null)
const pickerLoading = ref(false)

watch(seriesId, (sid) => {
  const s = series.value.find((x) => x.series_id === sid)
  if (!s) {
    newLessons.value = ''
    newAmount.value = ''
    newDue.value = ''
    return
  }
  newLessons.value = String(s.lessons)
  newAmount.value = price.value === null ? '' : String(price.value * s.lessons)
  newDue.value = s.first
})

// Уроки picker-а грузятся один раз при первом переключении на «За один урок».
async function loadPicker(): Promise<void> {
  pickerLoading.value = true
  pickerError.value = null
  try {
    pickerLessons.value = (await api.targetLessons({ kind: 'student', id })).lessons
  } catch (err) {
    pickerError.value = errorText(err)
  } finally {
    pickerLoading.value = false
  }
}

watch(addKind, (kind) => {
  if (kind === 'lesson') {
    seriesId.value = ''
    if (pickerLessons.value === null) void loadPicker()
  } else {
    lessonId.value = ''
    newAmount.value = ''
    newDue.value = ''
  }
})

// Урок подсказывает сумму (цена занятия) и срок (местная дата урока).
watch(lessonId, (lid) => {
  const l = pickerLessons.value?.find((x) => x.id === lid)
  if (!l) {
    newAmount.value = ''
    newDue.value = ''
    return
  }
  newAmount.value = price.value === null ? '' : String(price.value)
  newDue.value = dayOf(l.start)
})

const addValid = computed(() => {
  const a = whole(newAmount.value)
  if (a === null || a < 0 || !DUE_RE.test(newDue.value)) return false
  if (addKind.value === 'lesson') return lessonId.value !== ''
  const l = whole(newLessons.value)
  return l !== null && l >= 1
})

async function add(): Promise<void> {
  if (!addValid.value) return
  await run(addNote, async () => {
    const created = await api.addPayment(id, addKind.value === 'lesson'
      ? {
          lesson_id: lessonId.value === '' ? null : lessonId.value,
          lessons: 1,
          amount: Number(newAmount.value),
          due: newDue.value,
        }
      : {
          series_id: seriesId.value === '' ? null : seriesId.value,
          lessons: Number(newLessons.value),
          amount: Number(newAmount.value),
          due: newDue.value,
        })
    payments.value?.unshift(created) // список по убыванию id: новый счёт — первый
    seriesId.value = ''
    lessonId.value = ''
    newLessons.value = ''
    newAmount.value = ''
    newDue.value = ''
    return 'Счёт добавлен'
  })
}
</script>

<template>
  <main class="student-payments container py-3">
    <nav class="mb-3"><BackLink :to="{ name: 'students' }" /></nav>
    <h1 class="h4 mb-3">Оплаты: {{ studentName }}</h1>
    <p v-if="!payments && !error" class="text-body-secondary">Загрузка…</p>
    <template v-if="error">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <template v-if="payments">
      <p v-if="listNote" class="mb-2" :class="listNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ listNote.text }}</p>

      <h2 class="h6 text-uppercase mb-2">Настройки оплаты</h2>
      <div class="island vstack gap-2 mb-2">
        <div>
          <div class="text-body-secondary small">Индивидуальные занятия</div>
          <select class="form-select" v-model="settings.individual" aria-label="Оплата индивидуальных занятий" :disabled="busy" @change="saveSettings({ individual: settings.individual })">
            <option value="package">Пакет занятий</option>
            <option value="per_lesson">Оплата за каждый урок</option>
          </select>
        </div>
        <div>
          <div class="text-body-secondary small">Групповые занятия</div>
          <select class="form-select" v-model="settings.group" aria-label="Оплата групповых занятий" :disabled="busy" @change="saveSettings({ group: settings.group })">
            <option value="package">Пакет занятий</option>
            <option value="per_lesson">Оплата за каждый урок</option>
          </select>
        </div>
        <div>
          <div class="text-body-secondary small">Напоминания об оплате</div>
          <select class="form-select" v-model="settings.recipient" aria-label="Получатель напоминаний" :disabled="busy" @change="saveSettings({ recipient: settings.recipient })">
            <option value="student">Ученику</option>
            <option value="both">Ученику и родителю</option>
            <option value="parent">Родителю</option>
          </select>
        </div>
        <p v-if="settings.recipient !== 'student' && !settings.parent_linked" class="alert alert-warning mb-0">Родитель не добавлен — напоминания придут ученику.</p>
        <p v-if="settingsNote" class="mb-0" :class="settingsNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ settingsNote.text }}</p>
      </div>

      <h2 class="h6 text-uppercase mt-4 mb-2">Добавить счёт</h2>
      <p class="text-body-secondary mb-2">Цена занятия: {{ price === null ? 'не задана (задаётся в списке учеников)' : `${price} ₽` }}</p>
      <form class="island vstack gap-2" @submit.prevent="add">
        <div class="btn-group" role="group" aria-label="Тип счёта">
          <input id="add-kind-package" v-model="addKind" type="radio" class="btn-check" value="package" />
          <label class="btn btn-outline-primary" for="add-kind-package">Пакет занятий</label>
          <input id="add-kind-lesson" v-model="addKind" type="radio" class="btn-check" value="lesson" />
          <label class="btn btn-outline-primary" for="add-kind-lesson">За один урок</label>
        </div>
        <template v-if="addKind === 'package'">
          <select class="form-select" v-model="seriesId" aria-label="Серия занятий">
            <option :value="''">Без серии (вручную)</option>
            <option v-for="s in series" :key="s.series_id" :value="s.series_id">{{ s.title }} — {{ count(s.lessons, LESSONS) }}, с {{ date(s.first) }}</option>
          </select>
          <p v-if="series.length === 0" class="text-body-secondary mb-0">Активных серий нет — счёт создаётся вручную.</p>
          <input class="form-control" v-model="newLessons" type="number" min="1" step="1" inputmode="numeric" placeholder="Занятий" aria-label="Число занятий">
        </template>
        <template v-else>
          <p v-if="pickerLoading" class="text-body-secondary mb-0">Загрузка уроков…</p>
          <template v-else-if="pickerError">
            <p class="alert alert-danger mb-0">{{ pickerError }}</p>
            <button type="button" class="btn btn-outline-danger btn-sm" @click="loadPicker">Повторить</button>
          </template>
          <template v-else-if="pickerLessons">
            <select class="form-select" v-model="lessonId" aria-label="Урок для счёта">
              <option :value="''">Выберите урок</option>
              <option v-for="l in pickerLessons" :key="l.id" :value="l.id">{{ shortMoment(l.start) }} {{ l.title }}</option>
            </select>
            <p v-if="pickerLessons.length === 0" class="text-body-secondary mb-0">Активных уроков нет — счёт за урок не выставить.</p>
          </template>
          <p class="text-body-secondary mb-0">Счёт за один урок: занятий 1, сумма и срок подставляются из цены и даты урока.</p>
        </template>
        <div class="d-flex gap-2">
          <input class="form-control" v-model="newAmount" type="number" min="0" step="1" inputmode="numeric" placeholder="Сумма, ₽" aria-label="Сумма, ₽">
          <input class="form-control" v-model="newDue" type="date" aria-label="Срок оплаты">
        </div>
        <button type="submit" class="btn btn-primary" :disabled="busy || !addValid">Добавить</button>
      </form>
      <p v-if="addNote" class="mt-2 mb-0" :class="addNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ addNote.text }}</p>

      <h2 class="h6 text-uppercase mt-4 mb-2">Счета</h2>
      <p v-if="payments.length === 0" class="text-body-secondary">Счетов пока нет</p>
      <ul v-else class="list-group">
        <li v-for="p in payments" :key="p.id" class="list-group-item">
          <form v-if="editing === p.id" class="vstack gap-2" @submit.prevent="saveEdit(p)">
            <div class="d-flex gap-2">
              <input class="form-control" v-model="editLessons" type="number" min="1" step="1" inputmode="numeric" aria-label="Число занятий">
              <input class="form-control" v-model="editAmount" type="number" min="0" step="1" inputmode="numeric" aria-label="Сумма, ₽">
              <input class="form-control" v-model="editDue" type="date" aria-label="Срок оплаты">
            </div>
            <div class="d-flex gap-2">
              <button type="submit" class="btn btn-primary btn-sm" :disabled="busy || !editValid">Сохранить</button>
              <button type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="editing = null">Отмена</button>
            </div>
          </form>
          <div v-else class="d-flex justify-content-between align-items-center gap-2">
            <div>
              <div>
                {{ count(p.lessons, LESSONS) }} · {{ p.amount }} ₽ · до {{ date(p.due) }}
                <span class="badge ms-1" :class="p.paid ? 'text-bg-success' : 'text-bg-secondary'">{{ p.paid ? 'Оплачен' : 'Не оплачен' }}</span>
                <span v-if="p.lesson_id !== null" class="badge text-bg-info ms-1">За урок</span>
              </div>
              <div v-if="p.paid && p.paid_at" class="text-body-secondary">оплачен {{ shortMoment(p.paid_at) }} · остаток {{ count(p.remaining, LESSONS) }}</div>
            </div>
            <div class="d-flex flex-wrap gap-2 flex-shrink-0">
              <button type="button" class="btn btn-sm" :class="p.paid ? 'btn-outline-secondary' : 'btn-outline-success'" :disabled="busy" @click="togglePaid(p)">{{ p.paid ? 'Снять оплату' : 'Оплатить' }}</button>
              <button type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="startEdit(p)">Изменить</button>
              <button type="button" class="btn btn-outline-danger btn-sm" :disabled="busy" @click="remove(p)">Удалить</button>
              <button v-if="p.receipt_count > 0" type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="toggleReceipts(p)">Чеки: {{ p.receipt_count }}</button>
            </div>
          </div>
          <div v-if="receiptsFor === p.id" class="mt-2 border-top pt-2">
            <p v-if="receiptsLoading" class="text-body-secondary mb-1">Загрузка чеков…</p>
            <template v-else-if="receiptsError">
              <p class="alert alert-danger mb-2">{{ receiptsError }}</p>
              <button type="button" class="btn btn-outline-danger btn-sm" @click="openReceipts(p)">Повторить</button>
            </template>
            <template v-else-if="receipts">
              <p v-if="receipts.length === 0" class="text-body-secondary mb-1">Чеков нет</p>
              <div v-else class="vstack gap-2 mb-2">
                <div v-for="r in receipts" :key="r.id" class="d-flex justify-content-between align-items-center gap-2 flex-wrap">
                  <div>
                    <div class="text-break">{{ r.filename }}</div>
                    <div class="text-body-secondary">{{ r.uploader_role === 'parent' ? 'родитель' : 'ученик' }} · {{ shortMoment(r.created_at) }} · {{ sizeText(r.size) }}</div>
                  </div>
                  <div class="d-flex gap-2 flex-shrink-0">
                    <button type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="openReceiptFile(r)">Открыть</button>
                    <button type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="saveReceiptFile(r)">Скачать</button>
                  </div>
                </div>
              </div>
              <button v-if="!p.paid" type="button" class="btn btn-success btn-sm" :disabled="busy" @click="confirmPayment(p)">Подтвердить оплату</button>
            </template>
          </div>
        </li>
      </ul>

      <h2 class="h6 text-uppercase mt-4 mb-2">Журнал списаний</h2>
      <p v-if="consumptions.length === 0" class="text-body-secondary">Списаний пока нет</p>
      <ul v-else class="list-group">
        <li v-for="c in consumptions" :key="c.id" class="list-group-item">
          <div>{{ deltaText(c.delta) }} · {{ reasonLabel(c.reason, c.delta) }}</div>
          <div class="text-body-secondary"><template v-if="c.lesson_start">урок {{ shortMoment(c.lesson_start) }} · </template>{{ shortMoment(c.created_at) }}</div>
        </li>
      </ul>

      <template v-if="pending.length > 0">
        <h2 class="h6 text-uppercase mt-4 mb-2">Пропуски без предупреждения</h2>
        <ul class="list-group">
          <li v-for="item in pending" :key="item.id" class="list-group-item d-flex justify-content-between align-items-center gap-2 flex-wrap">
            <div>
              <div>{{ item.lesson_title }} · {{ moment(item.lesson_start) }}</div>
              <div class="text-body-secondary">в очереди с {{ shortMoment(item.created_at) }}</div>
            </div>
            <div class="d-flex gap-2 flex-shrink-0">
              <button type="button" class="btn btn-outline-danger btn-sm" :disabled="busy" @click="resolve(item, 'consume')">Списать</button>
              <button type="button" class="btn btn-outline-success btn-sm" :disabled="busy" @click="resolve(item, 'forgive')">Простить</button>
            </div>
          </li>
        </ul>
      </template>
      <p v-if="queueNote" class="mt-2 mb-0" :class="queueNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ queueNote.text }}</p>

      <h2 class="h6 text-uppercase mt-4 mb-2">Ручная правка остатка</h2>
      <p class="text-body-secondary mb-2">Списать или вернуть занятие вне автоматики — только по оплаченному счёту.</p>
      <template v-if="paidPayments.length > 0">
        <!-- Ручная правка: остров — ряд управления (select и кнопки ±1);
             заголовок, подсказка и заметка остаются снаружи, как у прочих форм. -->
        <div class="island d-flex gap-2 flex-wrap">
          <select class="form-select" v-model="manualId" aria-label="Счёт для ручной правки">
            <option :value="''">Выберите счёт</option>
            <option v-for="p in paidPayments" :key="p.id" :value="p.id">{{ count(p.lessons, LESSONS) }} · {{ p.amount }} ₽ · остаток {{ p.remaining }}</option>
          </select>
          <button type="button" class="btn btn-outline-danger" :disabled="busy || !canBurn" aria-label="Списать занятие" @click="adjust(-1)">−1</button>
          <button type="button" class="btn btn-outline-success" :disabled="busy || !canRestore" aria-label="Вернуть занятие" @click="adjust(1)">+1</button>
        </div>
      </template>
      <p v-else class="text-body-secondary">Нет оплаченных счетов — править нечего.</p>
      <p v-if="manualNote" class="mt-2 mb-0" :class="manualNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ manualNote.text }}</p>
    </template>
  </main>
</template>
