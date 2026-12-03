<script setup lang="ts">
import { computed, onUnmounted, ref } from 'vue'
import { useAction } from '../action'
import type { Note } from '../action'
import { api, downloadQr, errorText, uploadQr } from '../api'
import { confirm } from '../telegram'
import BackLink from '../components/BackLink.vue'
import type { PaymentDetails } from '../types'

const details = ref<PaymentDetails | null>(null)
const error = ref<string | null>(null)
const { busy, run } = useAction()
const phoneNote = ref<Note | null>(null)
const qrNote = ref<Note | null>(null)

// Телефон: черновик поля; пустое значение стирает номер на сервере.
const phoneDraft = ref('')
const phoneChanged = computed(() => phoneDraft.value.trim() !== (details.value?.phone ?? ''))

// QR-превью: blob с подписью → object URL; plain src="/api/..." в TMA не откроется.
const qrSrc = ref<string | null>(null)
const qrError = ref<string | null>(null)
const file = ref<File | null>(null)
const fileInput = ref<HTMLInputElement | null>(null)

// Номер запроса превью: ответ про прежний QR не перекрывает новый.
let qrSeq = 0

// Экран размонтирован: запоздавшие ответы не создают blob-ссылки.
let disposed = false

function setQrSrc(url: string | null): void {
  if (qrSrc.value !== null) URL.revokeObjectURL(qrSrc.value)
  qrSrc.value = url
}

async function loadQr(): Promise<void> {
  const my = ++qrSeq
  qrError.value = null
  if (details.value === null || details.value.qr_url === null) {
    setQrSrc(null)
    return
  }
  try {
    const blob = await downloadQr()
    if (disposed || my !== qrSeq) return
    setQrSrc(URL.createObjectURL(blob))
  } catch (err) {
    if (disposed || my !== qrSeq) return
    setQrSrc(null)
    qrError.value = errorText(err)
  }
}

async function load(): Promise<void> {
  error.value = null
  try {
    const res = await api.paymentDetails()
    if (disposed) return
    details.value = res
    phoneDraft.value = res.phone ?? ''
    await loadQr()
  } catch (err) {
    error.value = errorText(err)
  }
}
load()

onUnmounted(() => {
  disposed = true
  qrSeq++
  setQrSrc(null)
})

async function savePhone(): Promise<void> {
  if (busy.value || !phoneChanged.value || details.value === null) return
  const value = phoneDraft.value.trim() || null
  if (value === null && details.value.phone !== null) {
    if (!(await confirm('Убрать телефон из реквизитов? Ученики и родители перестанут его видеть.'))) return
  }
  const ok = await run(phoneNote, async () => {
    const res = await api.setPaymentPhone({ phone: value })
    details.value = res
    phoneDraft.value = res.phone ?? ''
    return res.phone === null ? 'Телефон удалён' : 'Телефон сохранён'
  })
  if (!ok) await load()
}

function pickFile(event: Event): void {
  const input = event.target as HTMLInputElement
  file.value = input.files?.[0] ?? null
}

async function upload(): Promise<void> {
  if (busy.value || file.value === null || details.value === null) return
  const f = file.value
  if (details.value.qr_url !== null) {
    if (!(await confirm('Заменить QR-код? Прежний файл будет удалён.'))) return
  }
  const ok = await run(qrNote, async () => {
    const res = await uploadQr(f)
    if (details.value) details.value.qr_url = res.qr_url
    file.value = null
    if (fileInput.value) fileInput.value.value = ''
    await loadQr()
    return 'QR загружен'
  })
  if (!ok) await load()
}

async function deleteQr(): Promise<void> {
  if (busy.value || details.value === null) return
  if (!(await confirm('Удалить QR-код из реквизитов? Ученики и родители перестанут его видеть.'))) return
  const ok = await run(qrNote, async () => {
    await api.removeQr()
    if (details.value) details.value.qr_url = null
    await loadQr()
    return 'QR удалён'
  })
  if (!ok) await load()
}
</script>

<template>
  <main class="payment-settings container py-3">
    <nav class="mb-3"><BackLink :to="{ name: 'week' }" /></nav>
    <h1 class="h4 mb-3">Реквизиты оплаты</h1>
    <p v-if="!details && !error" class="text-body-secondary">Загрузка…</p>
    <template v-if="error">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <template v-if="details">
      <h2 class="h6 text-uppercase mt-4 mb-2">Телефон</h2>
      <form class="island vstack gap-2" @submit.prevent="savePhone">
        <input class="form-control" v-model="phoneDraft" placeholder="Телефон, например +7 999 123-45-67" autocomplete="off" inputmode="tel" aria-label="Телефон для оплаты">
        <button type="submit" class="btn btn-primary" :disabled="busy || !phoneChanged">Сохранить</button>
      </form>
      <p class="text-body-secondary mt-2 mb-2">Пустое поле стирает телефон. Номер получают ученики и родители в напоминаниях об оплате.</p>
      <p v-if="phoneNote" class="mb-0" :class="phoneNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ phoneNote.text }}</p>

      <h2 class="h6 text-uppercase mt-4 mb-2">QR-код для оплаты</h2>
      <!-- QR-секция — остров: своего контейнера в разметке нет, оборачиваем
           превью, поле файла, кнопки и подсказку; заголовок снаружи. -->
      <div class="island">
        <template v-if="details.qr_url !== null">
          <img v-if="qrSrc" :src="qrSrc" alt="QR-код для оплаты" class="img-fluid rounded border" style="max-width: 280px">
          <p v-else-if="qrError" class="text-danger-emphasis mb-2">{{ qrError }}</p>
          <p v-else class="text-body-secondary mb-2">Загрузка…</p>
        </template>
        <p v-else class="text-body-secondary mb-2">QR не загружен</p>
        <input ref="fileInput" type="file" class="form-control form-control-sm" accept="image/*" aria-label="Файл QR-кода" @change="pickFile">
        <div class="d-flex flex-wrap gap-2 mt-2">
          <button type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy || !file" @click="upload">{{ details.qr_url !== null ? 'Заменить QR' : 'Загрузить QR' }}</button>
          <button v-if="details.qr_url !== null" type="button" class="btn btn-outline-danger btn-sm" :disabled="busy" @click="deleteQr">Удалить QR</button>
        </div>
        <p class="text-body-secondary mt-2 mb-0">Только картинка, до 20 МБ. Новая загрузка заменяет прежний QR.</p>
        <p v-if="qrNote" class="mt-2 mb-0" :class="qrNote.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ qrNote.text }}</p>
      </div>
    </template>
  </main>
</template>
