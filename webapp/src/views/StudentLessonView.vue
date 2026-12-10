<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { useRoute } from 'vue-router'
import { api, errorText } from '../api'
import BackLink from '../components/BackLink.vue'
import FilesBlock from '../components/FilesBlock.vue'
import { dayButton, dayOf, moment, time } from '../format'
import { openLink } from '../telegram'
import type { Lesson } from '../types'

// Карточка урока ученика: заголовок и данные приходят отдельным запросом
// `/api/my/lessons/:id`, поэтому открывается и прошедший, и идущий урок.
const route = useRoute()
const lesson = ref<Lesson | null>(null)
const loading = ref(false)
const error = ref<string | null>(null)
const id = computed(() => Number(route.params.id))
let request = 0

async function load(): Promise<void> {
  const requestedId = id.value
  const currentRequest = ++request
  error.value = null
  loading.value = true
  const isCurrent = (): boolean => currentRequest === request && requestedId === id.value
  try {
    const detail = await api.myLesson(requestedId)
    if (!isCurrent()) return
    lesson.value = detail
  } catch (err) {
    if (!isCurrent()) return
    error.value = errorText(err)
  } finally {
    if (isCurrent()) loading.value = false
  }
}

watch(id, () => {
  lesson.value = null
  void load()
}, { immediate: true })
</script>

<template>
  <main class="my-lesson container py-3">
    <nav class="mb-3"><BackLink :to="{ name: 'my' }" label="Мои уроки" /></nav>
    <template v-if="lesson">
      <h1 class="h4 mb-1">{{ dayButton(dayOf(lesson.start)) }}, {{ time(lesson.start) }}–{{ time(lesson.end) }}</h1>
      <p v-if="lesson.group_id !== null" class="mb-1">{{ lesson.title }}</p>
      <!-- Срок и факт сдачи ДЗ — те же строки, что в списке «Мои уроки». -->
      <p v-if="lesson.homework_due !== null" class="mb-1"><i class="bi bi-clock" aria-hidden="true"></i> Срок ДЗ: {{ moment(lesson.homework_due) }}</p>
      <p v-if="lesson.homework > 0 || lesson.homework_due !== null" class="mb-1">
        <template v-if="lesson.homework_submitted"><i class="bi bi-check-circle text-success" aria-hidden="true"></i> ДЗ сдано</template>
        <template v-else><i class="bi bi-x-circle text-danger" aria-hidden="true"></i> ДЗ не сдано</template>
      </p>
      <p v-if="lesson.board_url" class="mb-1 text-break">
        <i class="bi bi-easel" aria-hidden="true"></i> <a :href="lesson.board_url" @click.prevent="openLink(lesson.board_url)">{{ lesson.board_url }}</a>
      </p>
      <p v-if="lesson.locked" class="text-body-secondary mb-1">{{ lesson.locked }}</p>
      <FilesBlock v-if="lesson.materials > 0" :lesson-id="lesson.id" source="materials" mode="view" title="Материалы" @changed="load" />
      <FilesBlock v-if="lesson.homework > 0" :lesson-id="lesson.id" source="homework" :submitted="lesson.homework_submitted" :cancelled="lesson.status === 'cancelled'" mode="view" title="ДЗ" @changed="load" />
      <!-- Работы можно сдать и без задания. -->
      <FilesBlock v-if="lesson.status !== 'cancelled'" :lesson-id="lesson.id" source="works" mode="edit" title="Домашнее задание" @changed="load" />
    </template>
    <p v-else-if="loading" class="text-body-secondary">Загрузка…</p>
    <template v-if="error !== null">
      <p class="alert alert-danger mb-2">{{ error }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="load">Повторить</button>
    </template>
  </main>
</template>
