import { createPinia, setActivePinia, type Pinia } from 'pinia'
import * as vueRouter from 'vue-router'
import type { App } from 'vue'

let pinia: Pinia | undefined

/** The app shell the shared PageHeader depends on (ui store + route context).
 *  Pages under test mount bare; call this between `createApp` and `mount` in
 *  their helpers so PageHeader's trail resolves like it does in the real shell.
 *  When the file mocks `vue-router` wholesale (PageHeader then takes useRoute
 *  from that mock), there is nothing real to install — pinia alone goes on. */
export function installShell(app: App): void {
  pinia = createPinia()
  setActivePinia(pinia)
  // Reading a missing export off a wholesale vi.mock throws, so probe first:
  // a real vue-router gets a real (minimal) router installed; a mocked one is
  // left alone — PageHeader takes useRoute from that same mock.
  let createRouterFn: typeof vueRouter.createRouter | undefined
  let createHistoryFn: typeof vueRouter.createWebHistory | undefined
  try {
    createRouterFn = vueRouter.createRouter
    createHistoryFn = vueRouter.createWebHistory
  } catch {
    return
  }
  if (createRouterFn && createHistoryFn) {
    app.use(
      createRouterFn({
        history: createHistoryFn(),
        routes: [
          { path: '/', component: { template: '<div />' } },
          { path: '/:pathMatch(.*)*', name: 'shell', component: { template: '<div />' } },
        ],
      }),
    )
  }
}

export function shellPinia(): Pinia | undefined {
  return pinia
}
