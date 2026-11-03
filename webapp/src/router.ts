import { createRouter, createWebHashHistory } from 'vue-router'
import PlaceholderView from './views/PlaceholderView.vue'
import MyView from './views/MyView.vue'
import WeekView from './views/WeekView.vue'
import LessonView from './views/LessonView.vue'
import MoveView from './views/MoveView.vue'
import BookView from './views/BookView.vue'
import StudentsView from './views/StudentsView.vue'
import GroupsView from './views/GroupsView.vue'
import GroupView from './views/GroupView.vue'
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
    { name: 'move', path: '/lesson/:id(\\d+)/move', component: MoveView },
    { name: 'book', path: '/book', component: BookView },
    { name: 'students', path: '/students', component: StudentsView },
    { name: 'groups', path: '/groups', component: GroupsView },
    { name: 'group', path: '/groups/:id(\\d+)', component: GroupView },
    { name: 'my', path: '/my', component: MyView, meta: { root: true } },
    { path: '/:pathMatch(.*)*', redirect: { name: 'home' } },
  ],
})

// Роль решает, куда пускать: ученик — только «Мои уроки», репетитор — всё, кроме них.
router.beforeEach(async (to) => {
  const me = await useSessionStore().load()
  if (!me) return true // App.vue уже показывает ошибку
  const root = me.role === 'tutor' ? 'week' : 'my'
  if (to.name === 'home') return { name: root, replace: true }
  if (me.role === 'student' && to.name !== 'my') return { name: 'my', replace: true }
  if (me.role === 'tutor' && to.name === 'my') return { name: 'week', replace: true }
  return true
})
