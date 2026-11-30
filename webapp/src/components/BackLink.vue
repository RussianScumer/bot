<script setup lang="ts">
import type { RouteLocationRaw } from 'vue-router'
withDefaults(defineProps<{ to: RouteLocationRaw; label?: string }>(), { label: 'Назад' })
</script>

<template>
  <RouterLink :to="to" class="btn btn-link btn-sm">« {{ label }}</RouterLink>
</template>