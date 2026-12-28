import { describe, expect, it } from 'vitest'

import { createAppRouter } from '../router'

describe('createAppRouter', () => {
  it('registers all dashboard routes with their expected titles and public flags', () => {
    const router = createAppRouter()
    const routes = Object.fromEntries(
      router
        .getRoutes()
        .map((route) => [
          route.path,
          { title: route.meta.title, public: Boolean(route.meta.public) },
        ]),
    )

    expect(routes).toEqual({
      '/': { title: 'Overview', public: false },
      '/changes': { title: 'Pull requests', public: false },
      '/changes/:id(\\d+)': { title: 'Pull request', public: false },
      '/playground': { title: 'Playground', public: false },
      '/findings': { title: 'Findings', public: false },
      '/findings/:id(\\d+)': { title: 'Finding', public: false },
      '/tracked-findings': { title: 'Tracked findings', public: false },
      '/tracked-findings/:id(\\d+)': { title: 'Tracked finding', public: false },
      '/waivers': { title: 'Waivers', public: false },
      '/kept-checks': { title: 'Kept checks', public: false },
      '/queue': { title: 'Queue', public: false },
      '/policy': { title: 'Policy', public: false },
      '/suggestions': { title: 'Rule suggestions', public: false },
      '/analytics': { title: 'Analytics', public: false },
      '/admin': { title: 'Administration', public: false },
      '/audit': { title: 'Audit', public: false },
      '/runs/:id': { title: 'Run', public: false },
      '/runs/:id/tour': { title: 'Tour', public: false },
      '/login': { title: 'Sign in', public: true },
      '/:path(.*)*': { title: 'Not found', public: true },
    })
  })
})
