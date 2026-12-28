import { createRouter, createWebHistory } from 'vue-router'

export function createAppRouter() {
  return createRouter({
    history: createWebHistory(import.meta.env.BASE_URL),
    routes: [
      { path: '/', component: () => import('@/pages/index.vue'), meta: { title: 'Overview' } },
      {
        path: '/changes',
        component: () => import('@/pages/changes/index.vue'),
        meta: { title: 'Pull requests' },
      },
      {
        path: '/changes/:id(\\d+)',
        component: () => import('@/pages/changes/[id].vue'),
        meta: { title: 'Pull request' },
      },
      {
        path: '/playground',
        component: () => import('@/pages/playground/index.vue'),
        meta: { title: 'Playground' },
      },
      {
        path: '/findings',
        component: () => import('@/pages/findings/index.vue'),
        meta: { title: 'Findings' },
      },
      {
        path: '/findings/:id(\\d+)',
        component: () => import('@/pages/findings/[id].vue'),
        meta: { title: 'Finding' },
      },
      {
        path: '/tracked-findings',
        component: () => import('@/pages/tracked-findings/index.vue'),
        meta: { title: 'Tracked findings' },
      },
      {
        path: '/tracked-findings/:id(\\d+)',
        component: () => import('@/pages/tracked-findings/[id].vue'),
        meta: { title: 'Tracked finding' },
      },
      {
        path: '/waivers',
        component: () => import('@/pages/waivers/index.vue'),
        meta: { title: 'Waivers' },
      },
      {
        path: '/kept-checks',
        component: () => import('@/pages/kept-checks/index.vue'),
        meta: { title: 'Kept checks' },
      },
      {
        path: '/queue',
        component: () => import('@/pages/queue/index.vue'),
        meta: { title: 'Queue' },
      },
      {
        path: '/policy',
        component: () => import('@/pages/policy/index.vue'),
        meta: { title: 'Policy' },
      },
      {
        path: '/suggestions',
        component: () => import('@/pages/suggestions/index.vue'),
        meta: { title: 'Rule suggestions' },
      },
      {
        path: '/analytics',
        component: () => import('@/pages/analytics/index.vue'),
        meta: { title: 'Analytics' },
      },
      {
        path: '/admin',
        component: () => import('@/pages/admin/index.vue'),
        meta: { title: 'Administration' },
      },
      {
        path: '/audit',
        component: () => import('@/pages/audit/index.vue'),
        meta: { title: 'Audit' },
      },
      {
        path: '/runs/:id',
        component: () => import('@/pages/runs/[id].vue'),
        meta: { title: 'Run' },
      },
      {
        path: '/runs/:id/tour',
        component: () => import('@/pages/runs/[id]/tour.vue'),
        meta: { title: 'Tour' },
      },
      {
        path: '/login',
        component: () => import('@/pages/login.vue'),
        meta: { public: true, title: 'Sign in' },
      },
      {
        path: '/:path(.*)*',
        component: () => import('@/pages/[...404].vue'),
        meta: { public: true, title: 'Not found' },
      },
    ],
  })
}
