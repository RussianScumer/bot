// SurveyJS: модель конструктора ↔ JSON опроса и ключ правильных ответов.
// Форму JSON проверяет сервер (src/service/tests.rs): radiogroup/checkbox/comment/text,
// у текстового вопроса файл-приложение с именем «qN_file».
import 'survey-core/survey-core.css'
import 'survey-core/i18n/russian'
import { SurveyModel } from 'survey-core'
import type { SurveyElement, SurveyJson, TestFull } from './types'

export type QuestionType = 'single' | 'multiple' | 'typed' | 'text'

export interface BuilderOption {
  value: string
  text: string
}

export interface BuilderQuestion {
  name: string
  type: QuestionType
  title: string
  options: BuilderOption[]
  /** значения правильных вариантов (для выбора); у точного ответа — ожидаемая строка в correct[0] */
  correct: string[]
  /** пояснение к вопросу; ученик видит его только после сдачи */
  explanation: string
}

export const TYPE_LABELS: Record<QuestionType, string> = {
  single: 'Один вариант',
  multiple: 'Несколько вариантов',
  typed: 'Точный ответ',
  text: 'Текст + файл',
}

/** Новое имя вопроса: q1, q2, ... — свободное от уже занятых. */
export function nextQuestionName(questions: BuilderQuestion[]): string {
  let n = 1
  const taken = new Set(questions.map((q) => q.name))
  while (taken.has(`q${n}`)) n++
  return `q${n}`
}

export function newQuestion(name: string): BuilderQuestion {
  return {
    name,
    type: 'single',
    title: '',
    options: [newOption(), newOption()],
    correct: [],
    explanation: '',
  }
}

export function newOption(): BuilderOption {
  return { value: crypto.randomUUID(), text: '' }
}

/** JSON опроса из вопросов конструктора. */
export function buildSurvey(questions: BuilderQuestion[]): SurveyJson {
  const elements: SurveyElement[] = []
  for (const q of questions) {
    const explanation = q.explanation.trim()
    if (q.type === 'text') {
      elements.push({
        type: 'comment', name: q.name, title: q.title, isRequired: true,
        ...(explanation ? { explanation } : {}),
      })
      elements.push({
        type: 'file',
        name: `${q.name}_file`,
        title: 'Файл к ответу (необязательно)',
        allowMultiple: true,
        // Превью картинок ходит по ссылке без подписи — выключаем.
        allowImagesPreview: false,
      })
    } else if (q.type === 'typed') {
      elements.push({
        type: 'text', name: q.name, title: q.title, isRequired: true,
        ...(explanation ? { explanation } : {}),
      })
    } else {
      elements.push({
        type: q.type === 'single' ? 'radiogroup' : 'checkbox',
        name: q.name,
        title: q.title,
        isRequired: true,
        choices: q.options.map((o) => ({ value: o.value, text: o.text })),
        ...(explanation ? { explanation } : {}),
      })
    }
  }
  return { pages: [{ name: 'page1', elements }] }
}

/** Ключ правильных ответов: выбор и точный ответ. */
export function buildKey(questions: BuilderQuestion[]): Record<string, string | string[]> {
  const key: Record<string, string | string[]> = {}
  for (const q of questions) {
    if (q.type === 'single') key[q.name] = q.correct[0] ?? ''
    else if (q.type === 'multiple') key[q.name] = [...q.correct]
    else if (q.type === 'typed') key[q.name] = q.correct[0] ?? ''
  }
  return key
}

/** Разбирает сохранённый тест обратно в вопросы конструктора. */
export function parseTest(test: TestFull): BuilderQuestion[] {
  const questions: BuilderQuestion[] = []
  for (const el of test.json.pages.flatMap((p) => p.elements)) {
    if (el.type === 'file') continue // приложение текстового вопроса
    const correct = test.answers[el.name]
    questions.push({
      name: el.name,
      type: el.type === 'radiogroup' ? 'single'
        : el.type === 'checkbox' ? 'multiple'
        : el.type === 'text' ? 'typed' : 'text',
      title: el.title,
      options: (el.choices ?? []).map((c) => ({ value: c.value, text: c.text })),
      correct: correct === undefined ? [] : Array.isArray(correct) ? [...correct] : [correct],
      explanation: el.explanation ?? '',
    })
  }
  return questions
}

/** Проверка конструктора перед сохранением; null — всё хорошо. */
export function builderError(title: string, questions: BuilderQuestion[]): string | null {
  if (!title.trim()) return 'Укажите название теста'
  if (questions.length === 0) return 'Добавьте хотя бы один вопрос'
  for (const [i, q] of questions.entries()) {
    const n = i + 1
    if (!q.title.trim()) return `Укажите текст вопроса ${n}`
    if (q.type === 'typed') {
      if (!(q.correct[0] ?? '').trim()) return `Укажите правильный ответ вопроса ${n}`
      continue
    }
    if (q.type === 'text') continue
    const filled = q.options.filter((o) => o.text.trim())
    if (filled.length < 2) return `У вопроса ${n} нужно не меньше двух вариантов ответа`
    if (q.options.some((o) => !o.text.trim())) return `Заполните все варианты ответа вопроса ${n}`
    if (q.type === 'single' && q.correct.length !== 1) return `Отметьте правильный ответ вопроса ${n}`
    if (q.type === 'multiple' && q.correct.length === 0) return `Отметьте правильные ответы вопроса ${n}`
  }
  return null
}

/** Модель опроса с русской локалью. */
export function makeSurvey(json: SurveyJson): SurveyModel {
  const survey = new SurveyModel(json)
  survey.locale = 'ru'
  return survey
}

/** Имя файла-приложения текстового вопроса. */
export function fileQuestionName(name: string): string {
  return `${name}_file`
}