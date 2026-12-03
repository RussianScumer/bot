<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api, errorText } from '../api'
import { addDays, date, dayButton, dayOf, mondayOf, paymentBadge, paymentLabel, time } from '../format'
import type { DateStr, Lesson, Week } from '../types'

const route = useRoute()
const router = useRouter()

const week = ref<Week | null>(null)
const error = ref<string | null>(null)

const param = () => {
  const p = route.params.monday
  return typeof p === 'string' && p ? p : undefined
}

// Номер запроса: медленный ответ про старую неделю не затирает новый.
let seq = 0

async function load(): Promise<void> {
  const my = ++seq
  error.value = null
  try {
    const w = await api.week(param())
    if (my === seq) week.value = w
  } catch (err) {
    if (my === seq) error.value = errorText(err)
  }
}

watch(() => route.params.monday, load, { immediate: true })

// Группировка подряд идущих уроков по дням, как в week_screen бота.
const days = computed(() => {
  const out: { day: DateStr; lessons: Lesson[] }[] = []
  for (const l of week.value?.lessons ?? []) {
    const day = dayOf(l.start)
    const last = out[out.length - 1]
    if (last && last.day === day) last.lessons.push(l)
    else out.push({ day, lessons: [l] })
  }
  return out
})

const isCurrent = computed(() => week.value !== null && week.value.monday === mondayOf(week.value.today))

function go(monday?: DateStr): void {
  router.replace(monday ? { name: 'week', params: { monday } } : { name: 'week' })
}
</script>

<template>
  <main class="week container py-3">
    <template v-if="week">
      <h1 class="h4 mb-3">Неделя {{ date(week.monday) }} – {{ date(addDays(week.monday, 6)) }}</h1>
      <p v-if="week.lessons.length === 0" class="text-body-secondary">Уроков нет</p>
      <section v-for="d in days" :key="d.day">
        <h2 class="h6 text-uppercase mt-4 mb-2" :class="{ today: d.day === week.today, 'text-body-secondary': d.day !== week.today }">
          {{ dayButton(d.day) }}<template v-if="d.day === week.today"> · сегодня</template>
        </h2>
        <div class="list-group">
          <RouterLink
            v-for="l in d.lessons"
            :key="l.id"
            :to="{ name: 'lesson', params: { id: l.id } }"
            class="list-group-item list-group-item-action"
            :class="{ 'text-body-secondary': l.locked !== null }"
          >
            {{ time(l.start) }} {{ l.title }}<template v-if="l.series_id !== null"> <i class="bi bi-arrow-repeat" aria-hidden="true"></i></template> <span class="badge ms-1" :class="paymentBadge(l.payment_status)">{{ paymentLabel(l.payment_status) }}</span>
          </RouterLink>
        </div>
      </section>
      <nav class="d-flex flex-wrap gap-2 mt-3">
        <button type="button" class="btn btn-outline-secondary" @click="go(addDays(week.monday, -7))">« Пред. неделя</button>
        <button v-if="!isCurrent" type="button" class="btn btn-outline-secondary" @click="go()">Сегодня</button>
        <button type="button" class="btn btn-outline-secondary" @click="go(addDays(week.monday, 7))">След. неделя »</button>
      </nav>
      <nav class="d-flex flex-wrap gap-2 mt-3">
        <RouterLink :to="{ name: 'book' }" class="btn btn-primary"><i class="bi bi-plus-lg" aria-hidden="true"></i> Записать</RouterLink>
      </nav>
      <nav class="d-flex flex-wrap gap-2 mt-3">
        <RouterLink :to="{ name: 'students' }" class="btn btn-outline-secondary"><i class="bi bi-person-wheelchair"></i>Ученики</RouterLink>
        <RouterLink :to="{ name: 'groups' }" class="btn btn-outline-secondary"><i class="bi bi-people" aria-hidden="true"></i>Группы</RouterLink>
        <RouterLink :to="{ name: 'parents' }" class="btn btn-outline-secondary"><i class="bi bi-person-heart"></i>Родители</RouterLink>
        <RouterLink :to="{ name: 'payment-settings' }" class="btn btn-outline-secondary"><i class="bi bi-qr-code" aria-hidden="true"></i>Реквизиты</RouterLink>
        <RouterLink :to="{ name: 'tests' }" class="btn btn-outline-secondary"><i class="bi bi-clipboard-check" aria-hidden="true"></i> Тесты</RouterLink>
        <RouterLink :to="{ name: 'homework' }" class="btn btn-outline-secondary"><i class="bi bi-pencil-square" aria-hidden="true"></i> ДЗ</RouterLink>
      </nav>
    </template>
    <p v-else-if="!error" class="text-body-secondary">Загрузка…</p>
    <template v-if="error">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <nav class="d-flex flex-wrap gap-2">
        <button type="button" class="btn btn-outline-danger btn-sm" @click="load()">Повторить</button>
        <button v-if="!week" type="button" class="btn btn-outline-secondary btn-sm" @click="go()">Сегодня</button>
      </nav>
    </template>
  </main>
</template>

<style scoped>
h2.today {
  color: var(--bs-link-color);
}

/* Список уроков недели — непрозрачный «остров» на поверхности над фоновым
   снегом (как кнопки и карточки). Оттенок hover/active мешаем ПОВЕРХ
   поверхности, чтобы строка не становилась прозрачной при наведении. */
.week .list-group {
  --bs-list-group-bg: var(--island-surface);
  --bs-list-group-border-radius: var(--island-radius-md);
  --bs-list-group-item-padding-x: 1rem;
  --bs-list-group-action-hover-bg: color-mix(in srgb, var(--island-ink) 4%, var(--island-surface));
  --bs-list-group-action-active-bg: color-mix(in srgb, var(--island-ink) 8%, var(--island-surface));
  overflow: hidden;
}
</style>
