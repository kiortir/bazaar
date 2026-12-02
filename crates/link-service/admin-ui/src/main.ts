// Точка входа консоли (спека У4, раздел 6): PrimeVue с пресетом Aura,
// сервисы тостов и подтверждений; русская локаль встроенных надписей —
// inline-объект (без лишних пакетов; решения спеки, раздел 3).
import { createApp } from 'vue'
import PrimeVue from 'primevue/config'
import Aura from '@primevue/themes/aura'
import ToastService from 'primevue/toastservice'
import ConfirmationService from 'primevue/confirmationservice'
import App from './App.vue'
import './admin.css'
import { CONFIRM_ACCEPT, CONFIRM_REJECT } from './messages'

const app = createApp(App)
app.use(PrimeVue, {
  theme: { preset: Aura },
  locale: {
    accept: CONFIRM_ACCEPT,
    reject: CONFIRM_REJECT,
    trueText: 'Да',
    falseText: 'Нет',
    emptyMessage: 'Записей нет',
  },
})
app.use(ToastService)
app.use(ConfirmationService)
app.mount('#app')
