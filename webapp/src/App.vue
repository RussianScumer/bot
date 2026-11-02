<script setup lang="ts">
import ErrorScreen from './components/ErrorScreen.vue'
import { useSessionStore } from './stores/session'

const session = useSessionStore()
</script>

<template>
  <ErrorScreen v-if="session.fatal" :text="session.fatal" />
  <p v-else-if="!session.me" class="hint loading">Загрузка…</p>
  <RouterView v-else />
</template>

<style scoped>
.loading {
  padding: 24px;
  text-align: center;
}
</style>
