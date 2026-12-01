// Общая механика действий для списков: одно действие за раз (busy), заметка об итоге, haptic.
// Потребители — StudentsView и StudentPaymentsView.
import { ref } from 'vue'
import type { Ref } from 'vue'
import { errorText } from './api'
import { haptic } from './telegram'

export type Note = { text: string; ok: boolean }

export function useAction() {
  const busy = ref(false)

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

  return { busy, run }
}

// Целое из поля ввода; null — пусто или не целое.
// v-model на <input type="number"> приводит ввод к number (пустое поле остаётся '').
export function whole(value: string | number): number | null {
  if (typeof value === 'number') return Number.isInteger(value) ? value : null
  if (value.trim() === '') return null
  const n = Number(value)
  return Number.isInteger(n) ? n : null
}