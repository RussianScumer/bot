<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import type { Ref } from 'vue'
import { useRoute } from 'vue-router'
import { api, errorText } from '../api'
import { count, date, shortMoment } from '../format'
import { confirm, haptic } from '../telegram'
import BackLink from '../components/BackLink.vue'
import type { Payment, PaymentPatch, SeriesOption } from '../types'

type Note = { text: string; ok: boolean }

const LESSONS: [string, string, string] = ['занятие', 'занятия', 'занятий']
const DUE_RE = /^\d{4}-\d{2}-\d{2}$/

const route = useRoute()
const id = Number(route.params.id)

const studentName = ref('')
const price = ref<number | null>(null)
const payments = ref<Payment[] | null>(null)
const series = ref<SeriesOption[]>([])
const error = ref<string | null>(null)
const busy = ref(false)
const listNote = ref<Note | null>(null)
const addNote = ref<Note | null>(null)

async function load(): Promise<void> {
  error.value = null
  try {
    const [res, students] = await Promise.all([api.studentPayments(id), api.students()])
    price.value = res.price
    payments.value = res.payments
    series.value = res.series
    studentName.value = students.find((s) => s.id === id)?.name ?? 'ученик'
  } catch (err) {
    error.value = errorText(err)
  }
}
load()

// Одно действие за раз; вернёт false, если запрос не удался (текст ошибки уже в note).
async function run(note: Ref<Note | null>, call: () => Promise<string>): Promise<boolean> {
  if (busy.value) return false
  busy.value = true
  try {
    note.value = { text: await call(), ok: true }
    haptic('success')
    return true
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
    haptic('error')
    return false
  } finally {
    busy.value = false
  }
}

// Целое из поля ввода; null — пусто или не целое.
function whole(text: string): number | null {
  if (text.trim() === '') return null
  const n = Number(text)
  return Number.isInteger(n) ? n : null
}

function replace(p: Payment): void {
  if (!payments.value) return
  const i = payments.value.findIndex((x) => x.id === p.id)
  if (i >= 0) payments.value[i] = p
}

async function togglePaid(p: Payment): Promise<void> {
  if (busy.value) return
  const ok = await run(listNote, async () => {
    const updated = await api.updatePayment(p.id, { paid: !p.paid })
    replace(updated)
    return updated.paid ? 'Счёт оплачен' : 'Оплата снята'
  })
  if (!ok) await load()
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
  const ok = await run(listNote, async () => {
    await api.deletePayment(p.id)
    payments.value = payments.value?.filter((x) => x.id !== p.id) ?? null
    return 'Счёт удалён'
  })
  if (!ok) await load()
}

// Форма добавления: серия подставляет число занятий, сумму (цена × N) и срок.
const seriesId = ref<number | ''>('')
const newLessons = ref('')
const newAmount = ref('')
const newDue = ref('')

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

const addValid = computed(() => {
  const l = whole(newLessons.value)
  const a = whole(newAmount.value)
  return l !== null && l >= 1 && a !== null && a >= 0 && DUE_RE.test(newDue.value)
})

async function add(): Promise<void> {
  if (!addValid.value) return
  await run(addNote, async () => {
    const created = await api.addPayment(id, {
      series_id: seriesId.value === '' ? null : seriesId.value,
      lessons: Number(newLessons.value),
      amount: Number(newAmount.value),
      due: newDue.value,
    })
    payments.value?.unshift(created) // список по убыванию id: новый счёт — первый
    seriesId.value = ''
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
              </div>
              <div v-if="p.paid && p.paid_at" class="text-body-secondary">оплачен {{ shortMoment(p.paid_at) }}</div>
            </div>
            <div class="d-flex gap-2 flex-shrink-0">
              <button type="button" class="btn btn-sm" :class="p.paid ? 'btn-outline-secondary' : 'btn-outline-success'" :disabled="busy" @click="togglePaid(p)">{{ p.paid ? 'Снять оплату' : 'Оплатить' }}</button>
              <button type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="startEdit(p)">Изменить</button>
              <button type="button" class="btn btn-outline-danger btn-sm" :disabled="busy" @click="remove(p)">Удалить</button>
            </div>
          </div>
        </li>
      </ul>

      <h2 class="h6 text-uppercase text-body-secondary mt-4 mb-2">Добавить счёт</h2>
      <p class="text-body-secondary mb-2">Цена занятия: {{ price === null ? 'не задана (задаётся в списке учеников)' : `${price} ₽` }}</p>
      <form class="vstack gap-2" @submit.prevent="add">
        <select class="form-select" v-model="seriesId" aria-label="Серия занятий">
          <option :value="''">Без серии (вручную)</option>
          <option v-for="s in series" :key="s.series_id" :value="s.series_id">{{ s.title }} — {{ count(s.lessons, LESSONS) }}, с {{ date(s.first) }}</option>
        </select>
        <p v-if="series.length === 0" class="text-body-secondary mb-0">Активных серий нет — счёт создаётся вручную.</p>
        <div class="d-flex gap-2">
          <input class="form-control" v-model="newLessons" type="number" min="1" step="1" inputmode="numeric" placeholder="Занятий" aria-label="Число занятий">
          <input class="form-control" v-model="newAmount" type="number" min="0" step="1" inputmode="numeric" placeholder="Сумма, ₽" aria-label="Сумма, ₽">
          <input class="form-control" v-model="newDue" type="date" aria-label="Срок оплаты">
        </div>
        <button type="submit" class="btn btn-primary" :disabled="busy || !addValid">Добавить</button>
      </form>
      <p v-if="addNote" class="mt-2 mb-0" :class="addNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ addNote.text }}</p>
    </template>
  </main>
</template>
