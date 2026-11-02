<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { api, errorText } from '../api'
import { addDays, date, dayButton, dayOf, mondayOf, time } from '../format'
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
  <main class="week">
    <template v-if="week">
      <h1>Неделя {{ date(week.monday) }} – {{ date(addDays(week.monday, 6)) }}</h1>
      <p v-if="week.lessons.length === 0" class="hint">Уроков нет</p>
      <section v-for="d in days" :key="d.day">
        <h2 :class="{ today: d.day === week.today }">
          {{ dayButton(d.day) }}<template v-if="d.day === week.today"> · сегодня</template>
        </h2>
        <RouterLink
          v-for="l in d.lessons"
          :key="l.id"
          :to="{ name: 'lesson', params: { id: l.id } }"
          class="lesson"
          :class="{ past: l.locked !== null }"
        >
          {{ time(l.start) }} {{ l.title }}<template v-if="l.series_id !== null"> ↻</template>
        </RouterLink>
      </section>
      <nav>
        <button type="button" @click="go(addDays(week.monday, -7))">« Пред. неделя</button>
        <button type="button" @click="go(addDays(week.monday, 7))">След. неделя »</button>
      </nav>
      <nav>
        <button v-if="!isCurrent" type="button" @click="go()">Сегодня</button>
        <RouterLink :to="{ name: 'book' }">➕ Записать</RouterLink>
      </nav>
      <nav>
        <RouterLink :to="{ name: 'students' }">👥 Ученики</RouterLink>
        <RouterLink :to="{ name: 'groups' }">Группы</RouterLink>
      </nav>
    </template>
    <p v-else-if="!error" class="hint">Загрузка…</p>
    <template v-if="error">
      <p class="error">{{ error }}</p>
      <nav>
        <button type="button" @click="load()">Повторить</button>
        <button v-if="!week" type="button" @click="go()">Сегодня</button>
      </nav>
    </template>
  </main>
</template>

<style scoped>
.week {
  padding: 16px;
}
.lesson {
  display: block;
  padding: 10px 0;
  color: var(--tg-theme-text-color);
  text-decoration: none;
  border-bottom: 1px solid var(--tg-theme-section-separator-color, #e0e0e0);
}
.past {
  opacity: 0.5;
}
h2.today {
  color: var(--tg-theme-accent-text-color, var(--tg-theme-link-color, #2481cc));
}
nav {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  margin-top: 12px;
}
nav button {
  padding: 10px 14px;
  font: inherit;
}
.error {
  color: var(--tg-theme-destructive-text-color, #d14e4e);
}
</style>
