<script setup lang="ts">
import ErrorScreen from './components/ErrorScreen.vue'
import LoginView from './views/LoginView.vue'
import ThemeToggle from './components/ThemeToggle.vue'
import PixelSnow from './components/PixelSnow.vue'
import { computed, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { useSessionStore } from './stores/session'
import { inTelegram, suppressBackButton } from './telegram'
import { effectiveTheme } from './theme'

const session = useSessionStore()
const router = useRouter()
watch(() => session.fatal, (fatal) => suppressBackButton(!!fatal), { immediate: true })

// Тёмная схема — конфиг владельца: бирюзовое свечение #85ced1. Светлая схема —
// сплошные чернильные пиксели (lightMode): бирюзовое свечение на светлом фоне
// почти не видно, а серые пиксели читаются. Цвет чернил берём из body — мост
// Telegram может перекрасить чернила, литерал за ним не поспеет.
const isLight = computed(() => effectiveTheme.value === 'light')
const snowColor = ref('#85ced1')
watch(effectiveTheme, () => {
  snowColor.value = isLight.value ? getComputedStyle(document.body).color : '#85ced1'
}, { immediate: true, flush: 'post' })
const snowOpacity = computed(() => (isLight.value ? 0.4 : 1))

async function logout(): Promise<void> {
  await session.logout()
  await router.replace({ name: 'login' })
}
</script>

<template>
  <!-- Снег — фон всего приложения: фиксированный слой под контентом.
       z-index: -1 рисует его над фоном body, но под всеми экранами;
       pointer-events: none отдаёт клики контенту, а курсор снег всё равно
       чувствует — компонент слушает pointermove на window.
       Параметры частиц — конфиг владельца; светлая схема рисует чернильные
       пиксели (lightMode) для читаемости на светлом фоне. -->
  <div class="app-snow" aria-hidden="true">
    <PixelSnow
      :color="snowColor"
      variant="snowflake"
      :density="0.9"
      :speed="0.4"
      :wind="0.55"
      :flake-size="0.65"
      :pixel-size="2"
      :glow="0.85"
      :mouse-interaction="true"
      :sway="0.45"
      :twinkle="0.3"
      :accumulate="true"
      :depth="0.55"
      :brightness="1.2"
      :fade="0"
      :opacity="snowOpacity"
      :intro="true"
      :light-mode="isLight"
    />
  </div>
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

<style scoped>
/* Фон-плоскость снега: на весь viewport, под контентом (z-index: -1 — выше
   фона body, ниже всех экранов; ThemeToggle z-30 и диалоги Bootstrap выше).
   Клики проходят сквозь слой к контенту. */
.app-snow {
  position: fixed;
  inset: 0;
  z-index: -1;
  pointer-events: none;
}
</style>
