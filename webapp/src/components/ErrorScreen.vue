<script setup lang="ts">
import { close, initData } from '../telegram'

const reload = () => window.location.reload()
defineProps<{ text: string }>()

const inTelegram = initData() !== ''
</script>

<template>
  <main class="error-screen">
    <p>{{ text }}</p>
    <button type="button" @click="reload()">Повторить</button>
    <button v-if="inTelegram" type="button" @click="close()">Закрыть</button>
  </main>
</template>

<style scoped>
.error-screen {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 12px;
  min-height: var(--tg-viewport-stable-height, 100vh);
  box-sizing: border-box;
  padding: 24px;
  text-align: center;
  color: var(--tg-theme-text-color, inherit);
}

button {
  padding: 10px 20px;
  font: inherit;
}
</style>
