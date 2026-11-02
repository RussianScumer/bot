<script setup lang="ts">
import ErrorScreen from './components/ErrorScreen.vue'
import { watch } from 'vue'
import { useSessionStore } from './stores/session'
import { suppressBackButton } from './telegram'

const session = useSessionStore()
watch(() => session.fatal, (fatal) => suppressBackButton(!!fatal), { immediate: true })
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
