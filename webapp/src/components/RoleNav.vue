<script setup lang="ts">
import { computed } from 'vue'
import { useRoute } from 'vue-router'

const route = useRoute()

// Какой раздел подсвечивать: глубоким экранам — раздел-владелец (карточка урока
// и перенос → «Неделя», счета ученика → «Ученики», конструктор/назначение/
// результаты тестов → «Тесты»). Таблица соответствий — из дизайн-артефакта.
const SECTION_BY_ROUTE: Record<string, string> = {
  week: 'week',
  lesson: 'week',
  'lesson-tests': 'week',
  move: 'week',
  book: 'book',
  students: 'students',
  'student-payments': 'students',
  groups: 'groups',
  group: 'groups',
  parents: 'parents',
  'payment-settings': 'payment-settings',
  settings: 'settings',
  tests: 'tests',
  'test-new': 'tests',
  'test-edit': 'tests',
  'test-assign': 'tests',
  'test-results': 'tests',
  homework: 'homework',
}
const current = computed(() => SECTION_BY_ROUTE[String(route.name)] ?? '')

// Рельс доводит сфокусированную кнопку до видимой части (порт scrollIntoRail
// из board.js дизайн-артефакта): порог 4px, запас 8px. Плавность даёт §5
// main.scss, при reduced-motion прокрутка мгновенная — ключ прокрутки не задаём.
function onFocusIn(e: FocusEvent): void {
  const rail = e.currentTarget as HTMLElement
  const item = (e.target as HTMLElement | null)?.closest('.island-nav > *')
  if (!item) return
  const rb = rail.getBoundingClientRect()
  const eb = item.getBoundingClientRect()
  if (eb.left < rb.left + 4) rail.scrollBy({ left: eb.left - rb.left - 8 })
  else if (eb.right > rb.right - 4) rail.scrollBy({ left: eb.right - rb.right + 8 })
}
</script>

<template>
  <nav class="island-nav island-nav--sticky mb-3" aria-label="Разделы" @focusin="onFocusIn">
    <RouterLink :to="{ name: 'week' }" class="btn btn-outline-secondary"
      :class="{ active: current === 'week' }"
      :aria-current="current === 'week' ? 'page' : undefined">
      <i class="bi bi-calendar-week" aria-hidden="true"></i> Неделя
    </RouterLink>
    <RouterLink :to="{ name: 'book' }" class="btn btn-primary"
      :class="{ active: current === 'book' }"
      :aria-current="current === 'book' ? 'page' : undefined">
      <i class="bi bi-plus-lg" aria-hidden="true"></i> Записать
    </RouterLink>
    <span class="island-nav-divider" aria-hidden="true"></span>
    <RouterLink :to="{ name: 'students' }" class="btn btn-outline-secondary"
      :class="{ active: current === 'students' }"
      :aria-current="current === 'students' ? 'page' : undefined">
      <i class="bi bi-person-wheelchair" aria-hidden="true"></i> Ученики
    </RouterLink>
    <RouterLink :to="{ name: 'groups' }" class="btn btn-outline-secondary"
      :class="{ active: current === 'groups' }"
      :aria-current="current === 'groups' ? 'page' : undefined">
      <i class="bi bi-people" aria-hidden="true"></i> Группы
    </RouterLink>
    <RouterLink :to="{ name: 'parents' }" class="btn btn-outline-secondary"
      :class="{ active: current === 'parents' }"
      :aria-current="current === 'parents' ? 'page' : undefined">
      <i class="bi bi-person-heart" aria-hidden="true"></i> Родители
    </RouterLink>
    <RouterLink :to="{ name: 'payment-settings' }" class="btn btn-outline-secondary"
      :class="{ active: current === 'payment-settings' }"
      :aria-current="current === 'payment-settings' ? 'page' : undefined">
      <i class="bi bi-qr-code" aria-hidden="true"></i> Реквизиты
    </RouterLink>
    <RouterLink :to="{ name: 'settings' }" class="btn btn-outline-secondary"
      :class="{ active: current === 'settings' }"
      :aria-current="current === 'settings' ? 'page' : undefined">
      <i class="bi bi-gear" aria-hidden="true"></i> Настройки
    </RouterLink>
    <RouterLink :to="{ name: 'tests' }" class="btn btn-outline-secondary"
      :class="{ active: current === 'tests' }"
      :aria-current="current === 'tests' ? 'page' : undefined">
      <i class="bi bi-clipboard-check" aria-hidden="true"></i> Тесты
    </RouterLink>
    <RouterLink :to="{ name: 'homework' }" class="btn btn-outline-secondary"
      :class="{ active: current === 'homework' }"
      :aria-current="current === 'homework' ? 'page' : undefined">
      <i class="bi bi-pencil-square" aria-hidden="true"></i> ДЗ
    </RouterLink>
  </nav>
</template>
