<script setup lang="ts">
import { close, initData } from '../telegram'

const reload = () => window.location.reload()
defineProps<{ text: string }>()

const inTelegram = initData() !== ''
</script>

<template>
  <main class="error-screen container d-flex flex-column align-items-center justify-content-center gap-3 py-3 text-center">
    <p class="mb-0">{{ text }}</p>
    <button type="button" class="btn btn-primary" @click="reload()">Повторить</button>
    <button v-if="inTelegram" type="button" class="btn btn-outline-secondary" @click="close()">Закрыть</button>
  </main>
</template>

<style scoped>
.error-screen {
  min-height: var(--tg-viewport-stable-height, 100vh);
}
</style>
