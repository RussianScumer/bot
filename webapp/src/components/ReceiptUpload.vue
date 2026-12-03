<script setup lang="ts">
import { ref, watch } from 'vue'
import { useAction } from '../action'
import type { Note } from '../action'
import { uploadReceipt } from '../api'

const props = defineProps<{
  paymentId: number
  receiptSent: boolean
}>()

const emit = defineEmits<{ uploaded: [] }>()

const { busy, run } = useAction()
const note = ref<Note | null>(null)
const file = ref<File | null>(null)
const fileInput = ref<HTMLInputElement | null>(null)

// Другой счёт: прежний выбор файла и заметка не должны пережить смену счёта.
watch(
  () => props.paymentId,
  () => {
    file.value = null
    note.value = null
    if (fileInput.value) fileInput.value.value = ''
  },
)

function pickFile(event: Event): void {
  const input = event.target as HTMLInputElement
  file.value = input.files?.[0] ?? null
}

async function send(): Promise<void> {
  if (busy.value || file.value === null) return
  const f = file.value
  const ok = await run(note, async () => {
    await uploadReceipt(props.paymentId, f)
    file.value = null
    if (fileInput.value) fileInput.value.value = ''
    return 'Чек отправлен'
  })
  if (ok) emit('uploaded')
}
</script>

<template>
  <!-- Утопленный остров (уровень 2): блок чека живёт внутри баннера оплаты. -->
  <section class="island island--inset mt-3">
    <h2 class="h6">Чек об оплате</h2>
    <p v-if="receiptSent" class="text-body-secondary mb-2">
      <i class="bi bi-check-circle text-success" aria-hidden="true"></i> Чек отправлен, ждёт подтверждения
    </p>
    <input
      ref="fileInput"
      type="file"
      class="form-control form-control-sm"
      accept="image/*,application/pdf"
      aria-label="Файл чека"
      @change="pickFile"
    />
    <div class="mt-2">
      <button type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy || !file" @click="send">Отправить чек</button>
    </div>
    <p class="text-body-secondary small mt-2 mb-0">Картинка или PDF, до 20 МБ. Можно отправить несколько чеков.</p>
    <p v-if="note" class="mt-2 mb-0" :class="note.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ note.text }}</p>
  </section>
</template>
