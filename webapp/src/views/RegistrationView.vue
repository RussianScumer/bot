<script setup lang="ts">
// Создание кабинета репетитора: единственный экран роли `unregistered`.
// Идентичность доказывает подпись Telegram (её отправляет api); тело несёт только
// имя и часовой пояс. Роль, кабинет и флаг проверяет сервер — этот экран не решает,
// кому можно регистрироваться.
import { computed, nextTick, ref } from 'vue'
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
// 422 от сервера относится к конкретному полю; общий alert остаётся для сети
// и прочих сбоев, чтобы не выдавать их за ошибку ввода.
const nameServerError = ref<string | null>(null)
const tzServerError = ref<string | null>(null)
const error = ref<string | null>(null)
const busy = ref(false)
// Замок отправки: validate() уступает управление (nextTick), и проверка busy
// до неё не успевает закрыть второй submit. Замок берётся до первого await и
// снимается, если проверка не прошла. busy включается только на время запроса,
// чтобы проверка полей не помечала форму как сохраняющуюся.
let submitting = false
const nameInput = ref<HTMLInputElement | null>(null)
const tzInput = ref<HTMLInputElement | null>(null)

const nameEmpty = computed(() => nameTouched.value && name.value.trim() === '')
const tzEmpty = computed(() => tzTouched.value && timezone.value.trim() === '')
const nameInvalid = computed(() => nameServerError.value !== null || nameEmpty.value)
const tzInvalid = computed(() => tzServerError.value !== null || tzEmpty.value)
const nameErrorText = computed(() =>
  nameServerError.value ?? 'Введите имя и фамилию, чтобы ученики знали, как к вам обращаться.',
)
const tzErrorText = computed(() =>
  tzServerError.value ?? 'Укажите часовой пояс, например Europe/Moscow',
)
// Скрытую ошибку не описываем: aria-describedby ведёт только к видимому тексту.
const nameDescribedBy = computed(() =>
  nameInvalid.value ? 'signup-name-help signup-name-error' : 'signup-name-help',
)
const tzDescribedBy = computed(() =>
  tzInvalid.value ? 'signup-timezone-help signup-timezone-error' : 'signup-timezone-help',
)

// 422-тексты сервера (`src/models.rs`) начинаются с названия поля.
function serverErrorField(message: string): 'name' | 'timezone' | null {
  if (message.startsWith('Название кабинета')) return 'name'
  if (message.startsWith('Часовой пояс')) return 'timezone'
  return null
}

async function validate(): Promise<boolean> {
  nameTouched.value = true
  tzTouched.value = true
  // Сначала отрисовать скрытые ошибки: focus() до обновления DOM не даёт
  // экранному диктору прочитать новый aria-describedby.
  await nextTick()
  if (nameInvalid.value) nameInput.value?.focus()
  else if (tzInvalid.value) tzInput.value?.focus()
  return !nameInvalid.value && !tzInvalid.value
}

async function submit(): Promise<void> {
  if (submitting) return
  submitting = true
  error.value = null
  nameServerError.value = null
  tzServerError.value = null
  if (!(await validate())) {
    submitting = false
    return
  }
  busy.value = true
  // Значения на момент отправки: поздний 422 относится к ним, а не к тому, что
  // пользователь успел исправить, пока запрос был в пути.
  const submittedName = name.value.trim()
  const submittedTimezone = timezone.value.trim()
  // Поле с серверной 422: фокус после снятия aria-busy, иначе диктор не прочитает ошибку.
  let focusAfter: HTMLInputElement | null = null
  try {
    await api.createWorkspace({ name: submittedName, timezone: submittedTimezone })
    haptic('success')
    // Свежий /api/me: роль и кабинет в сессии появляются только после ответа сервера.
    await session.refresh()
    // Роль всё ещё свободна — кабинета нет: форму не покидаем, App.vue сам
    // покажет фатальную ошибку, если обновление сессии не удалось.
    if (session.me && session.me.role !== 'unregistered') {
      await router.replace(session.me.role === 'tutor'
        ? { name: 'week', state: { focusWeekHeading: true } }
        : { name: 'home' })
    }
  } catch (err) {
    haptic('error')
    if (err instanceof ApiError && err.status === 422) {
      const field = serverErrorField(err.message)
      if (field === 'name') {
        nameTouched.value = true
        // Поле уже исправлено — серверная ошибка описывает прежнее значение,
        // поэтому не помечаем его; новый текст остаётся в поле.
        if (name.value.trim() === submittedName) {
          nameServerError.value = err.message
          focusAfter = nameInput.value
        }
      } else if (field === 'timezone') {
        tzTouched.value = true
        if (timezone.value.trim() === submittedTimezone) {
          tzServerError.value = err.message
          focusAfter = tzInput.value
        }
      } else {
        error.value = errorText(err)
      }
    } else {
      error.value = errorText(err)
    }
    // Одна роль: если роль уже есть (гонка с приглашением), свежий /api/me уводит
    // в свои экраны. Если он тоже ответил 403, оставляем именно отказ регистрации,
    // а не общий текст проверки сессии.
    if (err instanceof ApiError && err.status === 403) {
      const refreshError = await session.refresh()
      if (refreshError?.status === 403) session.fail(err)
      if (session.me && session.me.role !== 'unregistered') await router.replace({ name: 'home' })
    }
  } finally {
    busy.value = false
    submitting = false
  }
  await nextTick()
  focusAfter?.focus()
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
          :aria-describedby="nameDescribedBy"
          @blur="nameTouched = true"
          @input="nameServerError = null"
        >
        <p id="signup-name-help" class="text-body-secondary small mb-0">Предзаполнено из профиля — можно изменить.</p>
        <p id="signup-name-error" class="text-danger-emphasis small mb-0" :hidden="!nameInvalid">
          {{ nameErrorText }}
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
          :aria-describedby="tzDescribedBy"
          @blur="tzTouched = true"
          @input="tzServerError = null"
        >
        <p id="signup-timezone-help" class="text-body-secondary small mb-0">
          Название пояса IANA, например Europe/Moscow. Время занятий будет показано в этом поясе.
        </p>
        <p id="signup-timezone-error" class="text-danger-emphasis small mb-0" :hidden="!tzInvalid">
          {{ tzErrorText }}
        </p>
      </div>
      <p v-if="error" class="alert alert-danger mb-0" role="alert">{{ error }}</p>
      <div>
        <button type="submit" class="btn btn-primary" :disabled="busy">Продолжить</button>
      </div>
    </form>
    <!-- Живой регион вне aria-busy: обновления внутри занятой формы не объявляются. -->
    <p class="text-body-secondary small mt-2 mb-0" role="status" aria-live="polite">{{ busy ? 'Сохраняем профиль…' : '' }}</p>
  </main>
</template>