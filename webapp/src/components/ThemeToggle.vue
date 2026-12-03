<script setup lang="ts">
import { effectiveTheme, toggleTheme } from '../theme'
import { refreshTheme } from '../telegram'

// Ручное переключение light↔dark: сначала выбор и data-bs-theme (theme.ts),
// затем пересинхронизация моста Telegram (telegram.ts). Пара обязательна:
// без refreshTheme() внутри Telegram остались бы --tg-theme-* прежней схемы.
function flip(): void {
  toggleTheme()
  refreshTheme()
}
</script>

<template>
  <!-- Луна в светлой схеме, солнце в тёмной: глиф показывает цель, а не
       состояние (нецветовой признак, WCAG 1.4.1). Имя статичное «Тёмная тема»,
       состояние передаёт aria-pressed — спека дизайн-артефакта. -->
  <button
    type="button"
    class="theme-toggle"
    :aria-pressed="effectiveTheme === 'dark' ? 'true' : 'false'"
    aria-label="Тёмная тема"
    @click="flip"
  >
    <span class="tt-hit">
      <i v-if="effectiveTheme === 'light'" class="bi bi-moon" aria-hidden="true"></i>
      <i v-else class="bi bi-sun" aria-hidden="true"></i>
    </span>
  </button>
</template>

<style scoped>
/* Геометрия по дизайн-артефакту: бокс 32px, глиф 20px, тач-цель 44px.
   Отступы refine(sticky): top safe-area + 14px, right safe-area + 28px
   (20px поле контейнера + 8px поле панели) — бокс сидит в 44px-строке
   липкой панели (§4.15 main.scss). Резерв первой строки 56px не меняется —
   в main.scss §4.10; при изменении геометрии сверять оба места. */
.theme-toggle {
  --tt-bg: var(--island-surface);
  position: fixed;
  top: calc(env(safe-area-inset-top, 0px) + 14px);
  right: calc(env(safe-area-inset-right, 0px) + 28px);
  z-index: 30; /* выше контента, ниже диалогов Bootstrap (>= 1000) */
  display: grid;
  place-items: center;
  width: 32px;
  height: 32px;
  padding: 0;
  border: 1px solid var(--island-edge);
  border-radius: var(--island-radius-md);
  background: var(--tt-bg);
  color: var(--island-ink);
  cursor: pointer;
  box-shadow: none;
  transition:
    background-color var(--island-dur-1) var(--island-ease),
    color var(--island-dur-1) var(--island-ease),
    border-color var(--island-dur-1) var(--island-ease),
    opacity var(--island-dur-1) var(--island-ease),
    transform var(--island-dur-1) var(--island-ease);
}

/* Тач-цель 44×44 вокруг бокса 32×32: прозрачное кольцо ::after (часть
   hit-тестирования кнопки), хром не растёт. */
.theme-toggle::after {
  content: '';
  position: absolute;
  inset: -6px; /* (44 - 32) / 2 */
  border-radius: var(--island-radius-pill);
}

.theme-toggle .tt-hit {
  display: grid;
  place-items: center;
  width: 100%;
  height: 100%;
}

/* Глиф 20px; цвет наследуется от color кнопки (currentColor иконки). */
.theme-toggle .bi {
  font-size: 20px;
  line-height: 1;
}

/* Оттенки чернил как у контурных кнопок и строк (main.scss §4.2/§4.3):
   hover 4%, нажатие 8% — не заливка, чтобы залипший на тач-экране hover
   не выглядел выбранным состоянием. База смеси — поверхность: бокс не
   становится полупрозрачным над снегом, контур остаётся --island-edge
   во всех состояниях (§4.2). */
.theme-toggle:hover {
  --tt-bg: color-mix(in srgb, var(--island-ink) 4%, var(--island-surface));
}

.theme-toggle:active {
  --tt-bg: color-mix(in srgb, var(--island-ink) 8%, var(--island-surface));
  transform: none; /* глиф не двигается: без scale и теней */
}

/* Единственное кольцо фокуса в системе (main.scss §4.2). */
.theme-toggle:focus-visible {
  outline: 2px solid var(--island-ink);
  outline-offset: 2px;
}

/* Тач-экраны (§4.13 main.scss): залипший hover не должен отличаться от
   базового вида — оттенок возвращаем к поверхности. */
@media (hover: none) {
  .theme-toggle:hover {
    --tt-bg: var(--island-surface);
  }
}

@media (prefers-reduced-motion: reduce) {
  .theme-toggle {
    transition: none;
  }
}
</style>