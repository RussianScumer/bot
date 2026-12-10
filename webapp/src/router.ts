import { createRouter, createWebHashHistory } from 'vue-router'
import PlaceholderView from './views/PlaceholderView.vue'
import MyView from './views/MyView.vue'
import StudentLessonView from './views/StudentLessonView.vue'
import WeekView from './views/WeekView.vue'
import LessonView from './views/LessonView.vue'
import MoveView from './views/MoveView.vue'
import BookView from './views/BookView.vue'
import StudentsView from './views/StudentsView.vue'
import ParentsView from './views/ParentsView.vue'
import ParentChildrenView from './views/ParentChildrenView.vue'
import ParentChildView from './views/ParentChildView.vue'
import StudentPaymentsView from './views/StudentPaymentsView.vue'
import PaymentSettingsView from './views/PaymentSettingsView.vue'
import SettingsView from './views/SettingsView.vue'
import GroupsView from './views/GroupsView.vue'
import GroupView from './views/GroupView.vue'
import TestsView from './views/TestsView.vue'
import TestAssignView from './views/TestAssignView.vue'
import TestResultsView from './views/TestResultsView.vue'
import LessonTestsView from './views/LessonTestsView.vue'
import MyTestsView from './views/MyTestsView.vue'
import HomeworkView from './views/HomeworkView.vue'
import LoginView from './views/LoginView.vue'
import RegistrationView from './views/RegistrationView.vue'
// Экраны с SurveyJS — отдельными кусками: библиотека тяжёлая, нужна не всем.
const TestBuilderView = () => import('./views/TestBuilderView.vue')
const TestTakeView = () => import('./views/TestTakeView.vue')
import { useSessionStore } from './stores/session'

declare module 'vue-router' {
  interface RouteMeta {
    root?: boolean
  }
}

export const router = createRouter({
  history: createWebHashHistory(),
  scrollBehavior: () => ({ top: 0 }),
  routes: [
    { name: 'home', path: '/', component: PlaceholderView, props: { title: 'Загрузка…' }, meta: { root: true } },
    {
      name: 'week',
      path: '/week/:monday(\\d{4}-\\d{2}-\\d{2})?',
      component: WeekView,
      meta: { root: true },
    },
    { name: 'lesson', path: '/lesson/:id(\\d+)', component: LessonView },
    { name: 'lesson-tests', path: '/lesson/:id(\\d+)/tests', component: LessonTestsView },
    { name: 'move', path: '/lesson/:id(\\d+)/move', component: MoveView },
    { name: 'book', path: '/book', component: BookView },
    { name: 'students', path: '/students', component: StudentsView },
    { name: 'parents', path: '/parents', component: ParentsView },
    { name: 'parent-children', path: '/children', component: ParentChildrenView, meta: { root: true } },
    { name: 'parent-child', path: '/children/:id(\\d+)', component: ParentChildView },
    { name: 'student-payments', path: '/students/:id(\\d+)/payments', component: StudentPaymentsView },
    { name: 'payment-settings', path: '/payment-settings', component: PaymentSettingsView },
    { name: 'settings', path: '/settings', component: SettingsView },
    { name: 'groups', path: '/groups', component: GroupsView },
    { name: 'group', path: '/groups/:id(\\d+)', component: GroupView },
    { name: 'tests', path: '/tests', component: TestsView, meta: { root: true } },
    { name: 'test-new', path: '/tests/new', component: TestBuilderView },
    { name: 'test-edit', path: '/tests/:id(\\d+)/edit', component: TestBuilderView },
    { name: 'test-assign', path: '/tests/:id(\\d+)/assign', component: TestAssignView },
    { name: 'test-results', path: '/tests/:id(\\d+)/results', component: TestResultsView },
    { name: 'homework', path: '/homework', component: HomeworkView },
    { name: 'my', path: '/my', component: MyView, meta: { root: true } },
    { name: 'my-lesson', path: '/my/lesson/:id(\\d+)', component: StudentLessonView },
    { name: 'my-tests', path: '/my/tests', component: MyTestsView },
    { name: 'test-take', path: '/test/:assignmentId(\\d+)', component: TestTakeView },
    { name: 'login', path: '/login', component: LoginView, meta: { root: true } },
    { name: 'login-link', path: '/login/:token', component: LoginView, meta: { root: true } },
    { name: 'registration', path: '/registration', component: RegistrationView, meta: { root: true } },
    { path: '/:pathMatch(.*)*', redirect: { name: 'home' } },
  ],
})

// Куда пускать ученика: «Мои уроки», карточка его урока, его тесты и сдача теста, тесты урока.
const STUDENT_ROUTES = ['my', 'my-lesson', 'my-tests', 'test-take', 'lesson-tests']
// Экраны только ученика: репетитору там делать нечего.
const STUDENT_ONLY = ['my', 'my-lesson', 'my-tests', 'test-take']
// Экраны только репетитора: ученику и родителю туда нельзя.
const TUTOR_ONLY = ['parents', 'homework', 'payment-settings', 'settings']
// Куда пускать родителя: «Мои дети», карточка ребёнка, read-only урок и результаты тестов.
const PARENT_ROUTES = ['parent-children', 'parent-child', 'lesson', 'lesson-tests', 'test-take']

// Роль решает, куда пускать: без роли — только экран её получения, ученик — только своё,
// репетитор — всё, кроме ученицкого.
router.beforeEach(async (to) => {
  const me = await useSessionStore().load()
  if (!me) return true // App.vue показывает экран входа или ошибку
  const root = me.role === 'tutor' ? 'week'
    : me.role === 'parent' ? 'parent-children'
    : me.role === 'unregistered' ? 'registration'
    : 'my'
  // Одна роль: свободная роль видит только форму, занятая — только свои экраны.
  if (me.role === 'unregistered') return to.name === 'registration' ? true : { name: 'registration', replace: true }
  if (to.name === 'registration') return { name: root, replace: true }
  if (to.name === 'home' || to.name === 'login' || to.name === 'login-link') return { name: root, replace: true }
  if (me.role === 'student' && !STUDENT_ROUTES.includes(String(to.name))) return { name: 'my', replace: true }
  if (me.role === 'parent' && !PARENT_ROUTES.includes(String(to.name))) return { name: 'parent-children', replace: true }
  if (me.role === 'tutor' && STUDENT_ONLY.includes(String(to.name))) return { name: 'week', replace: true }
  if (me.role !== 'tutor' && TUTOR_ONLY.includes(String(to.name))) return { name: root, replace: true }
  return true
})