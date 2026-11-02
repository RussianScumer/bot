<script setup lang="ts">
import { useRoute } from 'vue-router'

defineProps<{ title: string }>()
const route = useRoute()
</script>

<template>
  <main class="placeholder">
    <h1>{{ title }}</h1>
    <p class="hint">{{ route.fullPath }}</p>
  </main>
</template>

<style scoped>
.placeholder {
  padding: 16px;
}
</style>
