import { createRouter, createWebHashHistory } from 'vue-router'
import PlaceholderView from './views/PlaceholderView.vue'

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
      component: PlaceholderView,
      props: { title: 'Неделя' },
      meta: { root: true },
    },
    { name: 'lesson', path: '/lesson/:id(\\d+)', component: PlaceholderView, props: { title: 'Урок' } },
    { name: 'move', path: '/lesson/:id(\\d+)/move', component: PlaceholderView, props: { title: 'Перенос урока' } },
    { name: 'book', path: '/book', component: PlaceholderView, props: { title: 'Записать' } },
    { name: 'students', path: '/students', component: PlaceholderView, props: { title: 'Ученики' } },
    { name: 'groups', path: '/groups', component: PlaceholderView, props: { title: 'Группы' } },
    { name: 'group', path: '/groups/:id(\\d+)', component: PlaceholderView, props: { title: 'Группа' } },
    { name: 'my', path: '/my', component: PlaceholderView, props: { title: 'Мои уроки' }, meta: { root: true } },
    { path: '/:pathMatch(.*)*', redirect: { name: 'home' } },
  ],
})
