<script setup lang="ts">
import { ref } from 'vue'
import { useRouter } from 'vue-router'
import { api, errorText } from '../api'
import { count } from '../format'
import { haptic } from '../telegram'
import type { Group } from '../types'

const router = useRouter()
const groups = ref<Group[] | null>(null)
const activeIds = ref<Set<number>>(new Set())
const error = ref<string | null>(null)
const busy = ref(false)
const newName = ref('')
const formError = ref<string | null>(null)

async function load(): Promise<void> {
  error.value = null
  try {
    const [g, s] = await Promise.all([api.groups(), api.students()])
    activeIds.value = new Set(s.map((x) => x.id))
    groups.value = g
  } catch (err) {
    error.value = errorText(err)
  }
}
load()

// В member_ids бывают и убранные ученики — считаем только активных.
function members(g: Group): string {
  const n = g.member_ids.filter((id) => activeIds.value.has(id)).length
  return count(n, ['участник', 'участника', 'участников'])
}

async function create(): Promise<void> {
  if (busy.value) return
  busy.value = true
  formError.value = null
  try {
    const g = await api.addGroup(newName.value.trim())
    haptic('success')
    await router.push({ name: 'group', params: { id: g.id } })
  } catch (err) {
    formError.value = errorText(err)
    haptic('error')
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <main class="groups">
    <h1>Группы</h1>
    <p v-if="!groups && !error" class="hint">Загрузка…</p>
    <template v-if="error">
      <p class="error">{{ error }}</p>
      <button type="button" @click="load">Повторить</button>
    </template>
    <p v-if="groups && groups.length === 0" class="hint">Групп пока нет</p>
    <ul v-else-if="groups" class="list">
      <li v-for="g in groups" :key="g.id">
        <RouterLink :to="{ name: 'group', params: { id: g.id } }" class="row">
          <span>👥 {{ g.name }}</span>
          <span class="hint">{{ members(g) }}</span>
        </RouterLink>
      </li>
    </ul>

    <h2>Новая группа</h2>
    <form @submit.prevent="create">
      <input v-model="newName" placeholder="Название">
      <button type="submit" :disabled="busy || !newName.trim()">Создать</button>
    </form>
    <p v-if="formError" class="error">{{ formError }}</p>
  </main>
</template>

<style scoped>
main {
  padding: 16px;
}
ul {
  list-style: none;
  padding: 0;
  margin: 0;
}
li {
  border-bottom: 1px solid var(--tg-theme-section-separator-color, #e0e0e0);
}
.row {
  display: flex;
  justify-content: space-between;
  padding: 10px 0;
  color: var(--tg-theme-text-color);
  text-decoration: none;
}
form {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
input {
  font: inherit;
  padding: 10px;
  border-radius: 8px;
  border: 1px solid var(--tg-theme-section-separator-color, #ccc);
  background: var(--tg-theme-secondary-bg-color, transparent);
  color: inherit;
}
button {
  padding: 10px 14px;
  font: inherit;
}
button:disabled {
  opacity: 0.5;
}
.error {
  color: var(--tg-theme-destructive-text-color, #d14e4e);
}
p {
  margin: 6px 0;
}
</style>
