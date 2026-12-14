<!-- Карточка сервера (спека У4, раздел 4.2): имя, комнаты, полный состав
     с «Убрать» (подтверждение), «Добавить участника» по логину. -->
<script setup lang="ts">
import { onMounted, ref } from 'vue'
import Button from 'primevue/button'
import Column from 'primevue/column'
import DataTable from 'primevue/datatable'
import InputText from 'primevue/inputtext'
import { useConfirm } from 'primevue/useconfirm'
import { useToast } from 'primevue/usetoast'
import * as api from '../api'
import type { ServerView } from '../api'
import {
  ADD_MEMBER_BUTTON,
  ADD_MEMBER_FIELD,
  ADMIN_MARK,
  BACK_BUTTON,
  CONFIRM_REJECT,
  DISPLAY_NAME_FIELD,
  LOGIN_RULE,
  MEMBER_ADDED,
  MEMBER_REMOVED,
  REMOVE_MEMBER_BUTTON,
  REMOVE_MEMBER_CONFIRM_MESSAGE,
  REMOVE_MEMBER_CONFIRM_TITLE,
  ROOMS_COLUMN,
  UNEXPECTED_RESPONSE,
  USERNAME_FIELD,
} from '../messages'
import { isValidLogin } from '../validate'
import Workers from './Workers.vue'

const props = defineProps<{ token: string; serverId: string }>()
const emit = defineEmits<{ (event: 'back'): void }>()
const confirm = useConfirm()
const toast = useToast()

const view = ref<ServerView | null>(null)
const loadError = ref('')
const newMember = ref('')
const addError = ref('')

async function load(): Promise<void> {
  loadError.value = ''
  try {
    view.value = await api.serverView(props.token, props.serverId)
  } catch (error) {
    loadError.value = error instanceof api.ApiError
      ? api.messageFor(error.failure, null)
      : UNEXPECTED_RESPONSE
  }
}

async function add(): Promise<void> {
  addError.value = isValidLogin(newMember.value) ? '' : LOGIN_RULE
  if (addError.value !== '') return
  try {
    await api.addMember(props.token, props.serverId, newMember.value)
  } catch (error) {
    addError.value = error instanceof api.ApiError
      ? api.messageFor(error.failure, 'add-member')
      : UNEXPECTED_RESPONSE
    return
  }
  toast.add({ severity: 'success', summary: MEMBER_ADDED, life: 4000 })
  newMember.value = ''
  await load()
}

function askRemove(login: string): void {
  confirm.require({
    header: REMOVE_MEMBER_CONFIRM_TITLE,
    message: REMOVE_MEMBER_CONFIRM_MESSAGE.replace('{login}', login),
    rejectProps: { label: CONFIRM_REJECT, severity: 'secondary' },
    accept: () => {
      void remove(login)
    },
  })
}

async function remove(login: string): Promise<void> {
  try {
    await api.removeMember(props.token, props.serverId, login)
  } catch (error) {
    loadError.value = error instanceof api.ApiError
      ? api.messageFor(error.failure, null)
      : UNEXPECTED_RESPONSE
    return
  }
  toast.add({ severity: 'success', summary: MEMBER_REMOVED, life: 4000 })
  await load()
}

function roomsLine(): string {
  return view.value?.rooms.map((room) => room.name).join(', ') ?? ''
}

onMounted(() => {
  void load()
})
</script>

<template>
  <div class="form-row">
    <Button :label="BACK_BUTTON" severity="secondary" @click="emit('back')" />
    <p class="message">{{ loadError }}</p>
  </div>
  <template v-if="view !== null">
    <h2>{{ view.server.name }}</h2>
    <p>{{ ROOMS_COLUMN }}: {{ roomsLine() }}</p>
    <DataTable :value="view.members" data-key="username">
      <Column field="username" :header="USERNAME_FIELD" />
      <Column :header="DISPLAY_NAME_FIELD">
        <template #body="slot">
          {{ slot.data.display_name }}<template v-if="slot.data.is_admin"> · {{ ADMIN_MARK }}</template>
        </template>
      </Column>
      <Column>
        <template #body="slot">
          <Button
            :label="REMOVE_MEMBER_BUTTON"
            severity="danger"
            @click="askRemove(slot.data.username)"
          />
        </template>
      </Column>
    </DataTable>
    <form class="form-row" @submit.prevent="add">
      <label>
        {{ ADD_MEMBER_FIELD }}
        <InputText v-model="newMember" />
      </label>
      <Button :label="ADD_MEMBER_BUTTON" type="submit" />
    </form>
    <p class="message">{{ addError }}</p>
    <Workers :token="token" :server="serverId" :members="view.members" />
  </template>
</template>
