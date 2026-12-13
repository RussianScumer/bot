<script setup lang="ts">
import { computed, nextTick, ref } from 'vue'
import { useRoute } from 'vue-router'
import { api, errorText } from '../api'
import { confirm, haptic } from '../telegram'
import { count } from '../format'
import RoleNav from '../components/RoleNav.vue'
import type { TestFolder, TestListItem } from '../types'

const route = useRoute()
// Урок из карточки урока: назначения сразу с привязкой к нему.
const lessonId = route.query.lesson ? Number(route.query.lesson) : null

const tests = ref<TestListItem[] | null>(null)
const folders = ref<TestFolder[] | null>(null)
// Ошибки загрузки разведены: без списка папок тесты всё равно показываем.
const error = ref<string | null>(null)
const foldersError = ref<string | null>(null)
// Успешное изменение; живёт в role="status".
const note = ref<string | null>(null)
// Ошибка действия — под своей строкой, а не в общей заметке.
const rowError = ref<{ id: number; text: string } | null>(null)
// Одно действие с тестом за раз: id строки.
const pending = ref<number | null>(null)
// Одно действие с папкой за раз: создание.
const busy = ref(false)

// Новая папка раскрывается кнопкой в области папок.
const showNewFolder = ref(false)
const newFolder = ref('')
const folderFormError = ref<string | null>(null)
const newFolderInput = ref<HTMLInputElement | null>(null)
const newFolderButton = ref<HTMLButtonElement | null>(null)

// Открытый выбор папки: id теста, выбранная цель и её ошибка.
const picker = ref<number | null>(null)
const pickerTarget = ref('')
const pickerError = ref<string | null>(null)
let pickerTrigger: HTMLElement | null = null

// 'all' — все тесты, 'unfiled' — без папки, число — папка.
type FolderFilter = 'all' | 'unfiled' | number
const filter = ref<FolderFilter>('all')

const locked = computed(() => busy.value || pending.value !== null)
const folderList = computed<TestFolder[]>(() => folders.value ?? [])

const counts = computed(() => {
  const byFolder = new Map<number, number>()
  let unfiled = 0
  for (const t of tests.value ?? []) {
    if (t.folder_id === null) unfiled += 1
    else byFolder.set(t.folder_id, (byFolder.get(t.folder_id) ?? 0) + 1)
  }
  return { byFolder, unfiled, total: tests.value?.length ?? 0 }
})

// По умолчанию видны все тесты; фильтр прячет только выбранное явно.
const visible = computed<TestListItem[]>(() => {
  const all = tests.value ?? []
  if (filter.value === 'all') return all
  if (filter.value === 'unfiled') return all.filter((t) => t.folder_id === null)
  return all.filter((t) => t.folder_id === filter.value)
})

const emptyMessage = computed<string | null>(() => {
  if (filter.value === 'unfiled') return 'Тестов без папки нет — все тесты лежат в папках'
  if (typeof filter.value !== 'number') return null
  return `В папке «${folderNameById(filter.value)}» пока нет тестов. Нажмите «Все тесты» и добавьте тест кнопкой «В папку»`
})

function folderNameById(id: number): string {
  return folderList.value.find((f) => f.id === id)?.name ?? 'Папка'
}

// Текущая папка теста для нефильтрованного списка.
function folderName(t: TestListItem): string {
  return t.folder_id === null ? 'Без папки' : folderNameById(t.folder_id)
}

async function loadTests(): Promise<void> {
  error.value = null
  try {
    tests.value = await api.tests()
  } catch (err) {
    error.value = errorText(err)
  }
}

async function loadFolders(): Promise<void> {
  foldersError.value = null
  try {
    folders.value = await api.testFolders()
  } catch (err) {
    foldersError.value = errorText(err)
  }
}

async function load(): Promise<void> {
  await Promise.all([loadTests(), loadFolders()])
}
load()

// Смена фильтра закрывает открытый выбор папки: строка может исчезнуть.
function selectFilter(value: FolderFilter): void {
  closePicker()
  rowError.value = null
  filter.value = value
}

function closeNewFolder(): void {
  showNewFolder.value = false
  newFolder.value = ''
  folderFormError.value = null
}

function cancelNewFolder(): void {
  closeNewFolder()
  newFolderButton.value?.focus()
}

async function toggleNewFolder(): Promise<void> {
  if (locked.value) return
  if (showNewFolder.value) {
    cancelNewFolder()
    return
  }
  closePicker()
  rowError.value = null
  showNewFolder.value = true
  folderFormError.value = null
  await nextTick()
  newFolderInput.value?.focus()
}

async function createFolder(): Promise<void> {
  if (locked.value) return
  const name = newFolder.value.trim()
  if (name === '') return
  busy.value = true
  folderFormError.value = null
  note.value = null
  try {
    const folder = await api.createTestFolder(name)
    // Сервер отдаёт папки по имени; новый список держим в том же порядке.
    folders.value = [...folderList.value, folder].sort((a, b) =>
      a.name < b.name ? -1 : a.name > b.name ? 1 : 0,
    )
    closeNewFolder()
    note.value = `Папка создана: ${folder.name}`
    haptic('success')
  } catch (err) {
    // Ввод и открытая форма остаются для повторной попытки.
    folderFormError.value = errorText(err)
    haptic('error')
  } finally {
    busy.value = false
  }
}

function closePicker(restoreFocus = false): void {
  if (picker.value === null) return
  picker.value = null
  pickerTarget.value = ''
  pickerError.value = null
  if (restoreFocus) pickerTrigger?.focus()
  pickerTrigger = null
}

// Кнопка «В папку» / «Переместить» раскрывает выбор назначения.
async function togglePicker(t: TestListItem, event: MouseEvent): Promise<void> {
  if (locked.value) return
  if (picker.value === t.id) {
    closePicker(true)
    return
  }
  closeNewFolder()
  closePicker()
  rowError.value = null
  picker.value = t.id
  pickerTarget.value = t.folder_id === null ? '' : String(t.folder_id)
  pickerError.value = null
  const trigger = event.currentTarget as HTMLElement
  pickerTrigger = trigger
  await nextTick()
  trigger.closest('.list-group-item')?.querySelector<HTMLSelectElement>('select')?.focus()
}

async function confirmFolder(t: TestListItem): Promise<void> {
  if (locked.value || picker.value !== t.id || pickerTarget.value === '') return
  const target = Number(pickerTarget.value)
  if (target === t.folder_id) return
  const trigger = pickerTrigger
  const moving = t.folder_id !== null
  pending.value = t.id
  pickerError.value = null
  note.value = null
  try {
    await api.setTestFolder(t.id, target)
    // Успешную запись отражаем на месте, без второго круга за списком.
    t.folder_id = target
    note.value = `${moving ? 'Тест перемещён' : 'Тест добавлен'} в папку «${folderNameById(target)}»`
    closePicker()
    trigger?.focus()
    haptic('success')
  } catch (err) {
    // Выбор остаётся в открытой форме — можно повторить.
    pickerError.value = errorText(err)
    haptic('error')
  } finally {
    pending.value = null
  }
}

async function unfile(t: TestListItem): Promise<void> {
  if (locked.value) return
  const from = folderList.value.find((f) => f.id === t.folder_id)?.name
  const trigger = pickerTrigger
  pending.value = t.id
  rowError.value = null
  note.value = null
  try {
    await api.setTestFolder(t.id, null)
    t.folder_id = null
    note.value = from === undefined ? 'Тест убран из папки' : `Тест убран из папки «${from}»`
    if (picker.value === t.id) {
      closePicker()
      trigger?.focus()
    }
    haptic('success')
  } catch (err) {
    rowError.value = { id: t.id, text: errorText(err) }
    haptic('error')
  } finally {
    pending.value = null
  }
}

async function remove(t: TestListItem): Promise<void> {
  if (locked.value) return
  // Занято ещё до вопроса: второе подтверждение поверх первого не откроется.
  pending.value = t.id
  rowError.value = null
  note.value = null
  try {
    if (!(await confirm(`Удалить тест «${t.title}»?`))) return
    await api.deleteTest(t.id)
    tests.value = tests.value?.filter((x) => x.id !== t.id) ?? null
    if (picker.value === t.id) closePicker()
    haptic('success')
  } catch (err) {
    rowError.value = { id: t.id, text: errorText(err) }
    haptic('error')
  } finally {
    pending.value = null
  }
}
</script>

<template>
  <main class="tests container py-3">
    <RoleNav />
    <h1 class="h4 mb-3"><i class="bi bi-clipboard-check" aria-hidden="true"></i> Тесты</h1>
    <p v-if="lessonId" class="text-body-secondary">Назначение будет привязано к уроку.</p>

    <section class="mb-4">
      <div class="d-flex flex-wrap justify-content-between align-items-center gap-2 mb-2">
        <h2 class="h6 text-uppercase mb-0"><i class="bi bi-folder" aria-hidden="true"></i> Папки</h2>
        <button
          v-if="foldersError === null"
          ref="newFolderButton"
          type="button"
          class="btn btn-outline-secondary btn-sm"
          :aria-expanded="showNewFolder"
          :aria-controls="showNewFolder ? 'new-folder-form' : undefined"
          :disabled="locked || folders === null"
          @click="toggleNewFolder"
        >
          <i class="bi bi-folder-plus" aria-hidden="true"></i> Новая папка
        </button>
      </div>
      <template v-if="foldersError !== null">
        <p class="alert alert-danger mb-2" role="alert">{{ foldersError }}</p>
        <button type="button" class="btn btn-outline-danger btn-sm" @click="loadFolders">Повторить</button>
      </template>
      <p v-else-if="folders === null && tests !== null" class="text-body-secondary small mb-0">Загрузка папок…</p>
      <p v-else-if="folders !== null && folderList.length === 0" class="text-body-secondary small mb-0">Папок пока нет — создайте папку, чтобы разложить тесты</p>
      <div
        v-else-if="folders !== null"
        class="island d-flex flex-wrap gap-2"
        role="group"
        aria-label="Фильтр по папкам"
      >
        <button
          type="button"
          class="btn btn-outline-primary btn-sm"
          :class="{ active: filter === 'all' }"
          :aria-pressed="filter === 'all'"
          @click="selectFilter('all')"
        >
          Все тесты ({{ counts.total }})
        </button>
        <button
          v-for="f in folderList"
          :key="f.id"
          type="button"
          class="btn btn-outline-primary btn-sm text-start text-break"
          style="max-width: 100%; overflow-wrap: anywhere"
          :class="{ active: filter === f.id }"
          :aria-pressed="filter === f.id"
          @click="selectFilter(f.id)"
        >
          <i class="bi bi-folder" aria-hidden="true"></i> {{ f.name }} ({{ counts.byFolder.get(f.id) ?? 0 }})
        </button>
        <button
          type="button"
          class="btn btn-outline-primary btn-sm"
          :class="{ active: filter === 'unfiled' }"
          :aria-pressed="filter === 'unfiled'"
          @click="selectFilter('unfiled')"
        >
          Без папки ({{ counts.unfiled }})
        </button>
      </div>
      <form v-if="showNewFolder" id="new-folder-form" class="island d-flex flex-wrap gap-2 mt-2" @submit.prevent="createFolder">
        <input
          ref="newFolderInput"
          class="form-control flex-grow-1"
          style="min-width: 10rem"
          v-model="newFolder"
          placeholder="Название папки"
          aria-label="Название новой папки"
          :disabled="busy"
        />
        <button type="submit" class="btn btn-primary" :disabled="busy || !newFolder.trim()">Создать</button>
        <button type="button" class="btn btn-outline-secondary" :disabled="busy" @click="cancelNewFolder">Отмена</button>
      </form>
      <p v-if="showNewFolder && folderFormError !== null" class="text-danger-emphasis small mt-2 mb-0" role="alert">{{ folderFormError }}</p>
    </section>

    <p v-if="tests === null && error === null" class="text-body-secondary">Загрузка…</p>
    <template v-if="error !== null">
      <p class="alert alert-danger mb-2" role="alert">{{ error }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="loadTests">Повторить</button>
    </template>
    <template v-if="tests !== null">
      <p v-if="tests.length === 0" class="text-body-secondary">Тестов пока нет</p>
      <p v-else-if="visible.length === 0" class="text-body-secondary text-break">{{ emptyMessage }}</p>
      <ul v-else class="list-group">
        <li v-for="t in visible" :key="t.id" class="list-group-item">
          <p class="mb-1 fw-semibold text-break">{{ t.title }}</p>
          <p class="mb-2 text-body-secondary small text-break">
            {{ count(t.questions, ['вопрос', 'вопроса', 'вопросов']) }} ·
            {{ count(t.assignments, ['назначение', 'назначения', 'назначений']) }}
            <template v-if="t.allow_retakes"> · с пересдачей</template>
            <template v-if="folderList.length > 0 && filter === 'all'">
              · <i class="bi" :class="t.folder_id === null ? 'bi-inbox' : 'bi-folder'" aria-hidden="true"></i> {{ folderName(t) }}
            </template>
          </p>
          <p v-if="rowError !== null && rowError.id === t.id" class="text-danger-emphasis small mb-2" role="alert">{{ rowError.text }}</p>
          <div class="d-flex flex-wrap gap-2">
            <RouterLink :to="{ name: 'test-edit', params: { id: t.id } }" class="btn btn-outline-secondary btn-sm">Изменить</RouterLink>
            <RouterLink :to="{ name: 'test-assign', params: { id: t.id }, query: lessonId ? { lesson: lessonId } : {} }" class="btn btn-primary btn-sm">Назначить</RouterLink>
            <RouterLink v-if="t.assignments > 0" :to="{ name: 'test-results', params: { id: t.id } }" class="btn btn-outline-secondary btn-sm">Результаты</RouterLink>
            <button
              v-if="folderList.length > 0"
              type="button"
              class="btn btn-outline-secondary btn-sm"
              :aria-label="`${t.folder_id === null ? 'В папку' : 'Переместить'}: ${t.title}`"
              :aria-expanded="picker === t.id"
              :aria-controls="picker === t.id ? `folder-pick-${t.id}` : undefined"
              :disabled="locked"
              @click="togglePicker(t, $event)"
            >
              <i class="bi bi-folder" aria-hidden="true"></i> {{ t.folder_id === null ? 'В папку' : 'Переместить' }}
            </button>
            <button
              v-if="t.folder_id !== null"
              type="button"
              class="btn btn-outline-secondary btn-sm"
              :aria-label="`Убрать из папки: ${t.title}`"
              :disabled="locked"
              @click="unfile(t)"
            >
              Убрать из папки
            </button>
            <button type="button" class="btn btn-outline-danger btn-sm" :disabled="locked" @click="remove(t)">Удалить</button>
          </div>
          <form
            v-if="picker === t.id"
            class="island d-flex flex-wrap align-items-end gap-2 my-2"
            @submit.prevent="confirmFolder(t)"
          >
            <div class="flex-grow-1" style="min-width: 10rem">
              <label class="form-label small mb-1" :for="`folder-pick-${t.id}`">{{ t.folder_id === null ? 'Куда добавить' : 'Куда переместить' }}</label>
              <select
                :id="`folder-pick-${t.id}`"
                v-model="pickerTarget"
                class="form-select form-select-sm"
                :disabled="locked"
              >
                <option v-if="t.folder_id === null" value="" disabled>Выберите папку</option>
                <option v-for="f in folderList" :key="f.id" :value="String(f.id)">{{ f.name }}</option>
              </select>
            </div>
            <button
              type="submit"
              class="btn btn-primary btn-sm"
              :disabled="locked || pickerTarget === '' || Number(pickerTarget) === t.folder_id"
            >
              {{ t.folder_id === null ? 'Добавить' : 'Переместить' }}
            </button>
            <button type="button" class="btn btn-outline-secondary btn-sm" :disabled="locked" @click="closePicker(true)">Отмена</button>
            <p v-if="pickerError !== null" class="text-danger-emphasis small mb-0 w-100" role="alert">{{ pickerError }}</p>
          </form>
        </li>
      </ul>
    </template>
    <p v-if="note !== null" class="mt-2 mb-0 text-body-secondary text-break" role="status">{{ note }}</p>
    <nav class="d-flex flex-wrap gap-2 mt-3">
      <RouterLink :to="{ name: 'test-new', query: lessonId ? { lesson: lessonId } : {} }" class="btn btn-primary"><i class="bi bi-plus-lg" aria-hidden="true"></i> Новый тест</RouterLink>
    </nav>
  </main>
</template>