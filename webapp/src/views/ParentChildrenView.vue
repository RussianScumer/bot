<script setup lang="ts">
import { ref } from 'vue'
import { api, errorText } from '../api'
import type { Child } from '../types'

const children = ref<Child[] | null>(null)
const error = ref<string | null>(null)

async function load(): Promise<void> {
  error.value = null
  try {
    children.value = (await api.parentChildren()).children
  } catch (err) {
    error.value = errorText(err)
  }
}
load()
</script>

<template>
  <main class="parent-children container py-3">
    <h1 class="h4 mb-3">Мои дети</h1>
    <p v-if="children === null && error === null" class="text-body-secondary">Загрузка…</p>
    <template v-if="error !== null">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
    <template v-if="children !== null && children.length === 0">
      <p class="text-body-secondary">Детей пока нет.</p>
      <p class="text-body-secondary small">Попросите репетитора привязать детей к вашему аккаунту.</p>
    </template>
    <div v-if="children !== null && children.length > 0" class="list-group">
      <RouterLink
        v-for="c in children"
        :key="c.id"
        :to="{ name: 'parent-child', params: { id: c.id } }"
        class="list-group-item list-group-item-action d-flex justify-content-between gap-2"
      >
        <span>{{ c.name }}</span>
        <span class="text-body-secondary"><i class="bi bi-arrow-right" aria-hidden="true"></i></span>
      </RouterLink>
    </div>
  </main>
</template>