<script setup lang="ts">
// Создание кабинета репетитора: единственный экран роли `unregistered`.
// Идентичность доказывает подпись Telegram (её отправляет api); тело несёт только
// имя и часовой пояс. Роль, кабинет и флаг проверяет сервер — этот экран не решает,
// кому можно регистрироваться.
import { computed, ref } from 'vue'
import { useRouter } from 'vue-router'
import { ApiError, api, errorText } from '../api'
import { useSessionStore } from '../stores/session'
import { haptic } from '../telegram'

const router = useRouter()
const session = useSessionStore()

// Пояс устройства — подсказка, не истина: сервер проверит имя пояса и ответит 422,
// поле останется редактируемым. Без Intl — пояс из /api/me.
function deviceZone(): string | null {
  try {
    const zone = Intl.DateTimeFormat().resolvedOptions().timeZone
    return typeof zone === 'string' && zone !== '' ? zone : null
  } catch {
    return null
  }
}

const name = ref(session.me?.name ?? '')
const timezone = ref(deviceZone() ?? session.me?.tz ?? '')
const nameTouched = ref(false)
const tzTouched = ref(false)
const error = ref<string | null>(null)
const busy = ref(false)
const nameInput = ref<HTMLInputElement | null>(null)
const tzInput = ref<HTMLInputElement | null>(null)

const nameInvalid = computed(() => nameTouched.value && name.value.trim() === '')
const tzInvalid = computed(() => tzTouched.value && timezone.value.trim() === '')

function validate(): boolean {
  nameTouched.value = true
  tzTouched.value = true
  if (nameInvalid.value) nameInput.value?.focus()
  else if (tzInvalid.value) tzInput.value?.focus()
  return !nameInvalid.value && !tzInvalid.value
}

async function submit(): Promise<void> {
  if (busy.value) return
  error.value = null
  if (!validate()) return
  busy.value = true
  try {
    await api.createWorkspace({ name: name.value.trim(), timezone: timezone.value.trim() })
    haptic('success')
    // Свежий /api/me: роль и кабинет в сессии появляются только после ответа сервера.
    await session.refresh()
    // Роль всё ещё свободна — кабинета нет: форму не покидаем, App.vue сам
    // покажет фатальную ошибку, если обновление сессии не удалось.
    if (session.me && session.me.role !== 'unregistered') {
      await router.replace({ name: session.me.role === 'tutor' ? 'week' : 'home' })
    }
  } catch (err) {
    error.value = errorText(err)
    haptic('error')
    // Одна роль: если роль уже есть (гонка с приглашением), свежий /api/me уводит
    // в свои экраны; при закрытом флаге он же покажет общий экран ошибки.
    if (err instanceof ApiError && err.status === 403) {
      await session.refresh()
      if (session.me && session.me.role !== 'unregistered') await router.replace({ name: 'home' })
    }
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <main class="registration container py-3">
    <p class="text-body-secondary small mb-1 pe-5">Профиль репетитора</p>
    <h1 class="h4 mb-2">Создайте профиль</h1>
    <p class="text-body-secondary">Заполните имя и часовой пояс.</p>
    <p class="island text-body-secondary small mt-3 mb-0">У аккаунта может быть только одна роль.</p>
    <form class="island vstack gap-3 mt-3" novalidate :aria-busy="busy" @submit.prevent="submit">
      <div>
        <label class="form-label" for="signup-name">
          Имя для учеников <span class="text-danger" aria-hidden="true">*</span>
        </label>
        <input
          id="signup-name"
          ref="nameInput"
          v-model="name"
          class="form-control"
          type="text"
          autocomplete="name"
          maxlength="80"
          required
          :aria-invalid="nameInvalid"
          aria-describedby="signup-name-help signup-name-error"
          @blur="nameTouched = true"
        >
        <p id="signup-name-help" class="text-body-secondary small mb-0">Предзаполнено из профиля — можно изменить.</p>
        <p id="signup-name-error" class="text-danger-emphasis small mb-0" :hidden="!nameInvalid">
          Введите имя и фамилию, чтобы ученики знали, как к вам обращаться.
        </p>
      </div>
      <div>
        <label class="form-label" for="signup-timezone">
          Часовой пояс <span class="text-danger" aria-hidden="true">*</span>
        </label>
        <input
          id="signup-timezone"
          ref="tzInput"
          v-model="timezone"
          class="form-control"
          type="text"
          placeholder="Europe/Moscow"
          autocomplete="off"
          required
          :aria-invalid="tzInvalid"
          aria-describedby="signup-timezone-help signup-timezone-error"
          @blur="tzTouched = true"
        >
        <p id="signup-timezone-help" class="text-body-secondary small mb-0">
          Название пояса IANA, например Europe/Moscow. Время занятий будет показано в этом поясе.
        </p>
        <p id="signup-timezone-error" class="text-danger-emphasis small mb-0" :hidden="!tzInvalid">
          Укажите часовой пояс, например Europe/Moscow
        </p>
      </div>
      <p v-if="error" class="alert alert-danger mb-0" role="alert">{{ error }}</p>
      <p class="text-body-secondary small mb-0" role="status" aria-live="polite">{{ busy ? 'Сохраняем профиль…' : '' }}</p>
      <div>
        <button type="submit" class="btn btn-primary" :disabled="busy">Продолжить</button>
      </div>
    </form>
  </main>
</template>