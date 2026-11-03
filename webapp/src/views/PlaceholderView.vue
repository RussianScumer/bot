<script setup lang="ts">
import { useRoute } from 'vue-router'

defineProps<{ title: string }>()
const route = useRoute()
</script>

<template>
  <main class="placeholder container py-3">
    <h1 class="h4 mb-3">{{ title }}</h1>
    <p class="text-body-secondary">{{ route.fullPath }}</p>
  </main>
</template>
