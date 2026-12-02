<script setup lang="ts">
import { ref } from 'vue'
import { api, errorText } from '../api'
import { moment } from '../format'
import BackLink from '../components/BackLink.vue'
import type { HomeworkOverviewItem } from '../types'

// Обзор ДЗ репетитора: уроки с заданием по сроку, без срока — в конце; сортирует сервер.
const items = ref<HomeworkOverviewItem[] | null>(null)
const error = ref<string | null>(null)

async function load(): Promise<void> {
  error.value = null
  try {
    const res = await api.homeworkOverview()
    items.value = res.items
  } catch (err) {
    error.value = errorText(err)
  }
}
load()
</script>

<template>
  <main class="homework container py-3">
    <nav class="mb-3"><BackLink :to="{ name: 'week' }" label="К неделе" /></nav>
    <h1 class="h4 mb-3"><i class="bi bi-pencil-square" aria-hidden="true"></i> ДЗ</h1>
    <p v-if="items === null && error === null" class="text-body-secondary">Загрузка…</p>
    <template v-if="error !== null">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <p v-if="items !== null && items.length === 0" class="text-body-secondary">Домашних заданий пока нет</p>
    <ul v-if="items !== null && items.length > 0" class="list-group">
      <li v-for="item in items" :key="item.lesson_id" class="list-group-item">
        <p class="mb-1 fw-semibold">{{ item.title }}</p>
        <p class="mb-2 text-body-secondary small">
          {{ moment(item.start) }} ·
          <template v-if="item.due !== null"><i class="bi bi-clock" aria-hidden="true"></i> срок {{ moment(item.due) }}</template>
          <template v-else>без срока</template>
          · Сдали: {{ item.submitted }} из {{ item.total }}
        </p>
        <RouterLink :to="{ name: 'lesson', params: { id: item.lesson_id } }" class="btn btn-outline-secondary btn-sm">Открыть</RouterLink>
      </li>
    </ul>
  </main>
</template>