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
  <main class="groups container py-3">
    <h1 class="h4 mb-3">Группы</h1>
    <p v-if="!groups && !error" class="text-body-secondary">Загрузка…</p>
    <template v-if="error">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <p v-if="groups && groups.length === 0" class="text-body-secondary">Групп пока нет</p>
    <div v-else-if="groups" class="list-group">
      <RouterLink
        v-for="g in groups"
        :key="g.id"
        :to="{ name: 'group', params: { id: g.id } }"
        class="list-group-item list-group-item-action d-flex justify-content-between gap-2"
      >
        <span>👥 {{ g.name }}</span>
        <span class="text-body-secondary">{{ members(g) }}</span>
      </RouterLink>
    </div>

    <h2 class="h6 text-uppercase text-body-secondary mt-4 mb-2">Новая группа</h2>
    <form class="input-group" @submit.prevent="create">
      <input class="form-control" v-model="newName" placeholder="Название">
      <button type="submit" class="btn btn-primary" :disabled="busy || !newName.trim()">Создать</button>
    </form>
    <p v-if="formError" class="text-danger-emphasis mt-2 mb-0">{{ formError }}</p>
  </main>
</template>

<style scoped>
/* Строки-ссылки цветом текста, а не цветом подсказки (Bootstrap по умолчанию берёт --bs-secondary-color). */
.list-group {
  --bs-list-group-action-color: var(--bs-body-color);
  --bs-list-group-action-hover-color: var(--bs-body-color);
}
</style>
