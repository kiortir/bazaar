<!-- Раздел «Учётные записи» (спека У4, раздел 4.2): список, «Задать пароль»
     с подтверждением (своя строка — с предупреждением о выходе), создание.
     Списки перечитываются вручную и после операций (раздел 3). -->
<script setup lang="ts">
import { onMounted, ref } from 'vue'
import Button from 'primevue/button'
import Column from 'primevue/column'
import DataTable from 'primevue/datatable'
import InputText from 'primevue/inputtext'
import Password from 'primevue/password'
import { useConfirm } from 'primevue/useconfirm'
import { useToast } from 'primevue/usetoast'
import * as api from '../api'
import type { Account } from '../api'
import {
  ACCOUNT_CREATED,
  ADMIN_MARK,
  APPLY_PASSWORD_BUTTON,
  CONFIRM_REJECT,
  CREATE_ACCOUNT_TITLE,
  CREATE_BUTTON,
  DISPLAY_NAME_FIELD,
  NAME_RULE,
  NEW_PASSWORD_FIELD,
  PASSWORD_RULE,
  PASSWORD_SET,
  REFRESH_BUTTON,
  SET_PASSWORD_BUTTON,
  SET_PASSWORD_CONFIRM_MESSAGE,
  SET_PASSWORD_CONFIRM_TITLE,
  SET_PASSWORD_SELF_WARNING,
  TAB_ACCOUNTS,
  USERNAME_FIELD,
  ACCOUNT_PASSWORD_FIELD,
  LOGIN_RULE,
} from '../messages'
import { isValidDisplayName, isValidLogin, isValidPassword } from '../validate'

const props = defineProps<{ token: string; myLogin: string }>()
const confirm = useConfirm()
const toast = useToast()

const accounts = ref<Account[]>([])
const listError = ref('')
const newLogin = ref('')
const newDisplayName = ref('')
const newPassword = ref('')
const createError = ref('')
const editingLogin = ref<string | null>(null)
const editedPassword = ref('')
const passwordError = ref('')

async function load(): Promise<void> {
  listError.value = ''
  try {
    accounts.value = await api.listAccounts(props.token)
  } catch (error) {
    listError.value = error instanceof api.ApiError
      ? api.messageFor(error.failure, null)
      : api.messageFor({ status: 0, code: null }, null)
  }
}

function loginRuleError(raw: string): string {
  return isValidLogin(raw) ? '' : LOGIN_RULE
}

async function create(): Promise<void> {
  createError.value =
    loginRuleError(newLogin.value) ||
    (isValidDisplayName(newDisplayName.value) ? '' : NAME_RULE) ||
    (isValidPassword(newPassword.value) ? '' : PASSWORD_RULE)
  if (createError.value !== '') return
  try {
    await api.createAccount(props.token, newLogin.value, newDisplayName.value, newPassword.value)
  } catch (error) {
    createError.value = error instanceof api.ApiError
      ? api.messageFor(error.failure, 'create-account')
      : api.messageFor({ status: 0, code: null }, null)
    return
  }
  toast.add({ severity: 'success', summary: ACCOUNT_CREATED, life: 4000 })
  newLogin.value = ''
  newDisplayName.value = ''
  newPassword.value = ''
  await load()
}

function startPasswordEdit(login: string): void {
  editingLogin.value = login
  editedPassword.value = ''
  passwordError.value = ''
}

function askSetPassword(): void {
  const login = editingLogin.value
  if (login === null) return
  passwordError.value = isValidPassword(editedPassword.value) ? '' : PASSWORD_RULE
  if (passwordError.value !== '') return
  const self = login === props.myLogin
  confirm.require({
    header: SET_PASSWORD_CONFIRM_TITLE,
    message: self
      ? `${SET_PASSWORD_CONFIRM_MESSAGE} ${SET_PASSWORD_SELF_WARNING}`
      : SET_PASSWORD_CONFIRM_MESSAGE,
    rejectProps: { label: CONFIRM_REJECT, severity: 'secondary' },
    accept: () => {
      void applyPassword(login)
    },
  })
}

async function applyPassword(login: string): Promise<void> {
  try {
    await api.setPassword(props.token, login, editedPassword.value)
  } catch (error) {
    passwordError.value = error instanceof api.ApiError
      ? api.messageFor(error.failure, null)
      : api.messageFor({ status: 0, code: null }, null)
    return
  }
  toast.add({ severity: 'success', summary: PASSWORD_SET, life: 4000 })
  startPasswordEdit('')
  await load()
}

onMounted(() => {
  void load()
})
</script>

<template>
  <h2>{{ TAB_ACCOUNTS }}</h2>
  <div class="form-row">
    <Button :label="REFRESH_BUTTON" severity="secondary" @click="load" />
    <p class="message">{{ listError }}</p>
  </div>
  <DataTable :value="accounts" data-key="username">
    <Column field="username" :header="USERNAME_FIELD" />
    <Column :header="DISPLAY_NAME_FIELD">
      <template #body="slot">
        {{ slot.data.display_name }}<template v-if="slot.data.is_admin"> · {{ ADMIN_MARK }}</template>
      </template>
    </Column>
    <Column :header="ACCOUNT_PASSWORD_FIELD">
      <template #body="slot">
        <template v-if="editingLogin === slot.data.username">
          <Password
            v-model="editedPassword"
            :feedback="false"
            :placeholder="NEW_PASSWORD_FIELD"
          />
          <Button :label="APPLY_PASSWORD_BUTTON" @click="askSetPassword" />
          <Button :label="CONFIRM_REJECT" severity="secondary" @click="startPasswordEdit('')" />
          <p class="message">{{ passwordError }}</p>
        </template>
        <Button
          v-else
          :label="SET_PASSWORD_BUTTON"
          severity="secondary"
          @click="startPasswordEdit(slot.data.username)"
        />
      </template>
    </Column>
  </DataTable>
  <h3>{{ CREATE_ACCOUNT_TITLE }}</h3>
  <form class="form-row" @submit.prevent="create">
    <label>
      {{ USERNAME_FIELD }}
      <InputText v-model="newLogin" />
    </label>
    <label>
      {{ DISPLAY_NAME_FIELD }}
      <InputText v-model="newDisplayName" />
    </label>
    <label>
      {{ ACCOUNT_PASSWORD_FIELD }}
      <Password v-model="newPassword" :feedback="false" />
    </label>
    <Button :label="CREATE_BUTTON" type="submit" />
  </form>
  <p class="message">{{ createError }}</p>
</template>
