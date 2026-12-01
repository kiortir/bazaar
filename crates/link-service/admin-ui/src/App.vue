<!-- Корень консоли (спека У4, раздел 4): состояния «вход» и «консоль».
     Вход не-админа — сразу logout и отказ; любой 401 после входа возвращает
     на форму с «Сессия недействительна» (карта 5.1). Токен живёт только
     в этой переменной. -->
<script setup lang="ts">
import { ref } from 'vue'
import Button from 'primevue/button'
import ConfirmDialog from 'primevue/confirmdialog'
import TabPanel from 'primevue/tabpanel'
import TabView from 'primevue/tabview'
import Toast from 'primevue/toast'
import * as api from './api'
import type { Account } from './api'
import {
  APP_TITLE,
  FORBIDDEN,
  LOGOUT_BUTTON,
  SESSION_INVALID,
  TAB_ACCOUNTS,
  TAB_SERVERS,
  UNEXPECTED_RESPONSE,
} from './messages'
import LoginView from './views/LoginView.vue'
import AccountsView from './views/AccountsView.vue'
import ServersView from './views/ServersView.vue'

const token = ref<string | null>(null)
const account = ref<Account | null>(null)
const loginMessage = ref('')

api.setUnauthorizedHandler(() => {
  if (token.value === null) return
  token.value = null
  account.value = null
  loginMessage.value = SESSION_INVALID
})

async function onLogin(username: string, password: string): Promise<void> {
  loginMessage.value = ''
  let response: api.LoginResponse
  try {
    response = await api.login(username, password)
  } catch (error) {
    loginMessage.value = error instanceof api.ApiError
      ? api.loginFailureMessage(error.failure)
      : UNEXPECTED_RESPONSE
    return
  }
  if (!response.account.is_admin) {
    // Живую сессию не-админа не оставляем (спека, раздел 3).
    void api.logout(response.token)
    loginMessage.value = FORBIDDEN
    return
  }
  token.value = response.token
  account.value = response.account
}

async function onLogout(): Promise<void> {
  const current = token.value
  token.value = null
  account.value = null
  if (current !== null) await api.logout(current)
}
</script>

<template>
  <header class="form-row">
    <h1>{{ APP_TITLE }}</h1>
    <Button
      v-if="token !== null"
      :label="LOGOUT_BUTTON"
      severity="secondary"
      @click="onLogout"
    />
  </header>
  <Toast />
  <ConfirmDialog />
  <LoginView
    v-if="token === null"
    :message="loginMessage"
    @login="onLogin"
  />
  <TabView v-else>
    <TabPanel value="accounts" :header="TAB_ACCOUNTS">
      <AccountsView :token="token" :my-login="account?.username ?? ''" />
    </TabPanel>
    <TabPanel value="servers" :header="TAB_SERVERS">
      <ServersView :token="token" />
    </TabPanel>
  </TabView>
</template>
