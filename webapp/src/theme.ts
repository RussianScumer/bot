import { readonly, ref } from 'vue'
import type { Ref } from 'vue'

// Схема оформления: только два состояния, без «авто» (решение пользователя).
export type Scheme = 'light' | 'dark'

const theme = ref<Scheme>('light')

// Реактивная действующая схема для компонентов (переключатель темы).
// Паттерн readonly(ref) — как busy в useMainButton.
export const effectiveTheme: Readonly<Ref<Scheme>> = readonly(theme)

// Запасной выбор в памяти: если setItem бросил (приватный режим), выбор
// живёт здесь до конца сессии — переключатель обязан работать без хранилища.
let memoryTheme: Scheme | null = null

// Сохранённый выбор: ключ 'theme', значения только 'light'/'dark'.
// Отсутствие ключа, чужое значение или бросающее чтение — выбора нет.
// try/catch — паттерн launchedFromTelegram.
export function storedTheme(): Scheme | null {
  if (memoryTheme !== null) return memoryTheme
  try {
    const raw = localStorage.getItem('theme')
    if (raw === 'light' || raw === 'dark') return raw
  } catch {
    // Приватный режим может запрещать localStorage.
  }
  return null
}

// Единственный писатель data-bs-theme: обновляет реактивную схему и атрибут.
export function setEffectiveTheme(scheme: Scheme): void {
  theme.value = scheme
  document.documentElement.dataset.bsTheme = scheme
}

// Один раз до mount. expectTelegram передаёт main.ts (inTelegram() ||
// launchedFromTelegram()): импорта модуля Telegram отсюда нет — цикла нет.
export function initTheme(expectTelegram: boolean): void {
  const stored = storedTheme()
  if (stored !== null) {
    setEffectiveTheme(stored)
    return
  }
  // Внутри Telegram без выбора тему применит setup() после загрузки SDK —
  // сохраняем прежнюю светлую отрисовку до SDK.
  if (expectTelegram) return
  const mql = window.matchMedia('(prefers-color-scheme: dark)')
  setEffectiveTheme(mql.matches ? 'dark' : 'light')
  // Живые смены OS-схемы применяются, только пока нет сохранённого выбора:
  // выбор пользователя главнее и OS, и темы Telegram.
  mql.addEventListener('change', (e) => {
    if (storedTheme() === null) setEffectiveTheme(e.matches ? 'dark' : 'light')
  })
}

// Переключение light↔dark с сохранением выбора. --tg-theme-* не трогает:
// внутри Telegram мост пересинхронизирует refreshTheme().
export function toggleTheme(): void {
  const next: Scheme = theme.value === 'dark' ? 'light' : 'dark'
  try {
    localStorage.setItem('theme', next)
    memoryTheme = null
  } catch {
    // Приватный режим: выбор остаётся в памяти до конца сессии.
    memoryTheme = next
  }
  setEffectiveTheme(next)
}
