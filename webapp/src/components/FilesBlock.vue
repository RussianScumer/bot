<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import {
  api, ApiError, canDownloadWithSession, errorText, lessonArchiveUrl, openFile, replaceLessonFile,
  saveFile, saveLessonArchive, uploadHomework, uploadMaterial, uploadWork, useNativeLessonDownload,
} from '../api'
import { sizeText } from '../format'
import { confirm } from '../telegram'
import { useSessionStore } from '../stores/session'
import type { FileAdded, FileItem, FileSource, WorkItem } from '../types'

const props = defineProps<{
  lessonId: number
  source: FileSource
  mode: 'edit' | 'view'
  title: string
  /** Урок уже сдан этим учеником: кнопка «Сдал на доске» не нужна. */
  submitted?: boolean
  /** Урок отменён: задание видно, но сдавать его уже некуда. */
  cancelled?: boolean
}>()

const emit = defineEmits<{ changed: [] }>()

const session = useSessionStore()

const items = ref<(FileItem | WorkItem)[] | null>(null)
const listError = ref<string | null>(null)
// Последний ответ блока (добавление, готово, очистка, открытие файла)
const note = ref<{ text: string; ok: boolean } | null>(null)
const busy = ref(false)
const file = ref<File | null>(null)
const caption = ref('')
const text = ref('')
const fileInput = ref<HTMLInputElement | null>(null)
const replacementId = ref<number | null>(null)
const replacementFile = ref<File | null>(null)
const downloadable = computed(() => items.value?.filter(item => item.url && !item.needs_web_upload) ?? [])
const pending = computed(() => items.value?.filter(item => item.needs_web_upload).length ?? 0)
// Есть задание на доске: ученику показывается одна кнопка сдачи на урок.
const hasBoard = computed(() => items.value?.some(item => item.kind === 'board') ?? false)
const nativeDownload = canDownloadWithSession()
const canReplace = computed(() =>
  props.source === 'works' ? session.me?.role === 'student' : session.isTutor,
)

// Комментарий к работе: раскрытая форма и черновик текста на каждую работу.
const commentOpen = ref<Record<number, boolean>>({})
const commentDraft = ref<Record<number, string>>({})

// Номер запроса: ответ про прежний урок не перекрывает новый.
let seq = 0

async function load(): Promise<void> {
  const my = ++seq
  listError.value = null
  try {
    const list =
      props.source === 'materials' ? (await api.materials(props.lessonId)).materials
      : props.source === 'homework' ? (await api.homework(props.lessonId)).homework
      : (await api.works(props.lessonId)).works
    if (my === seq) items.value = list
  } catch (err) {
    if (my === seq) listError.value = errorText(err)
  }
}

// Перечитать список без перемонтирования: черновики полей ввода остаются.
defineExpose({ reload: load })

watch(
  () => props.lessonId,
  () => {
    items.value = null
    note.value = null
    closeReplacement()
    load()
  },
  { immediate: true },
)

// Перед каждым добавлением открываем/продлеваем черновик на сервере.
function start(): Promise<void> {
  if (props.source === 'materials') return api.startMaterials(props.lessonId)
  if (props.source === 'homework') return api.startHomework(props.lessonId)
  return api.submitHomework(props.lessonId)
}

function upload(f: File, captionText?: string): Promise<FileAdded> {
  if (props.source === 'materials') return uploadMaterial(props.lessonId, f, captionText)
  if (props.source === 'homework') return uploadHomework(props.lessonId, f, captionText)
  return uploadWork(props.lessonId, f, captionText)
}

function addTextCall(value: string): Promise<FileAdded> {
  if (props.source === 'materials') return api.addMaterialText(props.lessonId, value)
  if (props.source === 'homework') return api.addHomeworkText(props.lessonId, value)
  return api.addWorkText(props.lessonId, value)
}

function clearCall(): Promise<void> {
  if (props.source === 'materials') return api.clearMaterials(props.lessonId)
  if (props.source === 'homework') return api.clearHomework(props.lessonId)
  return api.clearWorks(props.lessonId)
}

function pickFile(event: Event): void {
  const input = event.target as HTMLInputElement
  file.value = input.files?.[0] ?? null
}

function pickReplacement(event: Event): void {
  replacementFile.value = (event.target as HTMLInputElement).files?.[0] ?? null
}

function closeReplacement(): void {
  replacementId.value = null
  replacementFile.value = null
}

function startReplacement(id: number): void {
  replacementFile.value = null
  replacementId.value = id
}

async function replace(): Promise<void> {
  if (busy.value || replacementId.value === null || !replacementFile.value) return
  busy.value = true
  try {
    await replaceLessonFile(props.source, replacementId.value, replacementFile.value)
    closeReplacement()
    note.value = { text: 'Файл доступен для скачивания', ok: true }
    await load()
    emit('changed')
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
  } finally {
    busy.value = false
  }
}

async function addFile(): Promise<void> {
  if (busy.value || !file.value) return
  busy.value = true
  try {
    await start()
    await upload(file.value, caption.value.trim() || undefined)
    file.value = null
    caption.value = ''
    if (fileInput.value) fileInput.value.value = ''
    note.value = { text: 'Добавлено', ok: true }
    await load()
    emit('changed')
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
  } finally {
    busy.value = false
  }
}

async function addText(): Promise<void> {
  if (busy.value || !text.value.trim()) return
  busy.value = true
  try {
    await start()
    await addTextCall(text.value.trim())
    text.value = ''
    note.value = { text: 'Добавлено', ok: true }
    await load()
    emit('changed')
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
  } finally {
    busy.value = false
  }
}

// Сдача задания на доске: сервер отвечает сообщением, его и показываем.
async function submitBoard(): Promise<void> {
  if (busy.value) return
  busy.value = true
  try {
    const { message } = await api.submitBoard(props.lessonId)
    note.value = { text: message, ok: true }
    emit('changed')
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
  } finally {
    busy.value = false
  }
}

async function finish(): Promise<void> {
  if (busy.value) return
  busy.value = true
  try {
    if (props.source === 'materials') {
      await api.finishMaterials(props.lessonId)
      note.value = { text: 'Готово', ok: true }
    } else if (props.source === 'homework') {
      await api.finishHomeworkTutor(props.lessonId)
      note.value = { text: 'Готово', ok: true }
    } else {
      // Ученик: сервер отвечает сообщением, его и показываем.
      const { message } = await api.finishHomework(props.lessonId)
      note.value = { text: message, ok: true }
      // Сдача файлом — тот же факт, что «Сдал на доске»: обновляем смешанный статус.
      emit('changed')
    }
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
  } finally {
    busy.value = false
  }
}

async function clear(): Promise<void> {
  if (busy.value) return
  const question =
    props.source === 'materials' ? 'Удалить все материалы к этому уроку?'
    : props.source === 'homework' ? 'Удалить задание к этому уроку?'
    : 'Удалить все ваши работы к этому уроку?'
  if (!(await confirm(question))) return
  busy.value = true
  try {
    await clearCall()
    await load()
    emit('changed')
    note.value = { text: 'Удалено', ok: true }
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
  } finally {
    busy.value = false
  }
}

async function open(item: FileItem | WorkItem): Promise<void> {
  if (busy.value) return
  busy.value = true
  try {
    await openFile(props.source, item.id, item.filename)
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
    if (err instanceof ApiError && err.status === 422) await load()
  } finally {
    busy.value = false
  }
}

async function save(item: FileItem | WorkItem): Promise<void> {
  if (busy.value) return
  busy.value = true
  try {
    await saveFile(props.source, item.id, item.filename)
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
    if (err instanceof ApiError && err.status === 422) await load()
  } finally {
    busy.value = false
  }
}

async function saveArchive(): Promise<void> {
  if (busy.value) return
  busy.value = true
  try {
    await saveLessonArchive(props.lessonId, props.source)
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
  } finally {
    busy.value = false
  }
}

function editComment(item: WorkItem): void {
  commentDraft.value[item.id] = item.comment ?? ''
  commentOpen.value[item.id] = true
}

function cancelComment(item: WorkItem): void {
  commentOpen.value[item.id] = false
}

async function saveComment(item: WorkItem): Promise<void> {
  if (busy.value) return
  busy.value = true
  try {
    const value = commentDraft.value[item.id].trim() || null
    await api.setWorkComment(item.id, value)
    item.comment = value
    commentOpen.value[item.id] = false
    note.value = { text: 'Комментарий сохранён', ok: true }
  } catch (err) {
    note.value = { text: errorText(err), ok: false }
    await load()
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <!-- Утопленный остров (уровень 2): блок файлов живёт внутри острова урока —
       строки списка в MyView или секции в LessonView. Список файлов — тело
       острова (§4.3), поля загрузки остаются на поверхности (§4.5). -->
  <section class="island island--inset mt-3">
    <h2 class="h6">{{ title }}</h2>
    <template v-if="items !== null">
      <div v-if="downloadable.length > 0" class="mb-2">
        <a v-if="nativeDownload" class="btn btn-outline-secondary btn-sm" :href="lessonArchiveUrl(lessonId, source)">Скачать всё ZIP</a>
        <button v-else type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="saveArchive">Скачать всё ZIP</button>
        <p v-if="pending > 0" class="small text-body-secondary mt-1 mb-0">Файлов, ожидающих загрузки через сайт: {{ pending }}. Они не входят в ZIP.</p>
      </div>
      <p v-if="items.length === 0" class="text-body-secondary mb-0">Пока пусто</p>
      <ul v-else class="list-group">
        <li v-for="item in items" :key="item.id" class="list-group-item">
          <p v-if="item.kind === 'text' || item.kind === 'board'" class="mb-0 text-break" style="white-space: pre-wrap">{{ item.text }}<span v-if="item.kind === 'board'" class="badge text-bg-secondary ms-2">На доске</span></p>
          <template v-else>
            <p class="mb-0 text-break">
              <span v-if="source === 'works' && mode === 'view' && 'student_name' in item" class="text-body-secondary">{{ item.student_name }}: </span>{{ item.filename ?? 'файл' }}
              <span v-if="item.size !== null" class="text-body-secondary"> · {{ sizeText(item.size) }}</span>
            </p>
            <div v-if="item.needs_web_upload" class="mt-2">
              <p class="small text-body-secondary mb-0">Файл пока недоступен. Отправителю нужно загрузить его через сайт.</p>
              <template v-if="canReplace">
                <button v-if="replacementId !== item.id" type="button" class="btn btn-outline-primary btn-sm mt-2" :disabled="busy" @click="startReplacement(item.id)">Загрузить оригинал</button>
                <form v-else class="vstack gap-2 mt-2" @submit.prevent="replace">
                  <input type="file" class="form-control form-control-sm" aria-label="Оригинал файла" :disabled="busy" @change="pickReplacement">
                  <div class="d-flex flex-wrap gap-2">
                    <button type="submit" class="btn btn-primary btn-sm" :disabled="busy || !replacementFile">Загрузить</button>
                    <button type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="closeReplacement">Отмена</button>
                  </div>
                </form>
              </template>
            </div>
            <div v-else-if="item.url !== null" class="d-flex flex-wrap gap-2 mt-2">
              <button v-if="!useNativeLessonDownload(item.size)" type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="open(item)">Открыть</button>
              <a v-if="useNativeLessonDownload(item.size)" class="btn btn-outline-secondary btn-sm" :href="item.url">Скачать</a>
              <button v-else type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="save(item)">Скачать</button>
            </div>
          </template>
          <!-- Комментарий к работе: виден всем, кому видна работа; правит только репетитор -->
          <template v-if="source === 'works' && 'comment' in item">
            <p v-if="item.comment !== null" class="mb-0 mt-2 text-break" style="white-space: pre-wrap"><i class="bi bi-chat-left-text" aria-hidden="true"></i> {{ item.comment }}</p>
            <template v-if="session.isTutor">
              <div v-if="!commentOpen[item.id]" class="mt-2">
                <button type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="editComment(item)">
                  <template v-if="item.comment !== null">Изменить комментарий</template><template v-else><i class="bi bi-chat-left-text" aria-hidden="true"></i> Комментарий</template>
                </button>
              </div>
              <div v-else class="vstack gap-2 mt-2">
                <textarea v-model="commentDraft[item.id]" rows="2" class="form-control form-control-sm" placeholder="Комментарий к работе"></textarea>
                <div class="d-flex flex-wrap gap-2">
                  <button type="button" class="btn btn-primary btn-sm" :disabled="busy" @click="saveComment(item)">Сохранить</button>
                  <button type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy" @click="cancelComment(item)">Отмена</button>
                </div>
              </div>
            </template>
          </template>
        </li>
      </ul>
      <!-- Сдача на доске: одна кнопка на урок, а не на задание; только ученику. -->
      <button
        v-if="source === 'homework' && mode === 'view' && session.me?.role === 'student' && hasBoard && !submitted && !cancelled"
        type="button"
        class="btn btn-outline-primary btn-sm mt-2"
        :disabled="busy"
        @click="submitBoard"
      >
        <i class="bi bi-check-circle" aria-hidden="true"></i> Сдал на доске
      </button>
    </template>
    <p v-else-if="listError === null" class="text-body-secondary mb-0">Загрузка…</p>
    <template v-if="listError !== null">
      <p class="alert alert-danger mb-2">{{ listError }}</p>
      <button type="button" class="btn btn-outline-danger btn-sm" @click="load()">Повторить</button>
    </template>
    <template v-if="mode === 'edit'">
      <div class="mt-2">
        <input
          ref="fileInput"
          type="file"
          class="form-control form-control-sm"
          accept="image/*,audio/*,video/*,.pdf,.doc,.docx,.xls,.xlsx,.ppt,.pptx,.zip,.txt,.rtf"
          @change="pickFile"
        />
      </div>
      <div class="mt-2">
        <input v-model="caption" type="text" class="form-control form-control-sm" placeholder="Подпись (необязательно)" />
      </div>
      <div class="mt-2">
        <button type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy || !file" @click="addFile">Загрузить</button>
      </div>
      <div class="mt-2">
        <textarea v-model="text" rows="2" class="form-control form-control-sm" placeholder="Текст"></textarea>
      </div>
      <div class="mt-2">
        <button type="button" class="btn btn-outline-secondary btn-sm" :disabled="busy || !text.trim()" @click="addText">Добавить текст</button>
      </div>
      <div class="d-flex flex-wrap gap-2 mt-2">
        <button type="button" class="btn btn-primary btn-sm" :disabled="busy" @click="finish">Готово</button>
        <button type="button" class="btn btn-outline-danger btn-sm" :disabled="busy" @click="clear">Очистить</button>
      </div>
    </template>
    <p v-if="note" class="mt-2 mb-0" :class="note.ok ? 'text-body-secondary' : 'text-danger-emphasis'">{{ note.text }}</p>
  </section>
</template>
