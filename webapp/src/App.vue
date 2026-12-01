<script setup lang="ts">
import ErrorScreen from './components/ErrorScreen.vue'
import LoginView from './views/LoginView.vue'
import ThemeToggle from './components/ThemeToggle.vue'
import { watch } from 'vue'
import { useRouter } from 'vue-router'
import { useSessionStore } from './stores/session'
import { inTelegram, suppressBackButton } from './telegram'

const session = useSessionStore()
const router = useRouter()
watch(() => session.fatal, (fatal) => suppressBackButton(!!fatal), { immediate: true })

async function logout(): Promise<void> {
  await session.logout()
  await router.replace({ name: 'login' })
}
</script>

<template>
  <!-- Переключатель темы вне v-if-цепочки: виден во всех четырёх состояниях
       (ошибка, вход, загрузка, роутер), внутри и вне Telegram. -->
  <ThemeToggle />
  <ErrorScreen v-if="session.fatal" :text="session.fatal" />
  <LoginView v-else-if="session.needLogin" />
  <p v-else-if="!session.me" class="text-body-secondary text-center p-4">Загрузка…</p>
  <template v-else>
    <RouterView />
    <div v-if="!inTelegram()" class="container pb-3 text-center">
      <button type="button" class="btn btn-outline-secondary btn-sm" @click="logout">Выйти</button>
    </div>
  </template>
</template>
