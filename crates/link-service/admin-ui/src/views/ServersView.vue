<!-- Раздел «Серверы» (спека У4, раздел 4.2): список, создание, карточка
     выбранного сервера. Списки перечитываются вручную и после операций. -->
<script setup lang="ts">
import { onMounted, ref } from 'vue'
import Button from 'primevue/button'
import Column from 'primevue/column'
import DataTable from 'primevue/datatable'
import InputText from 'primevue/inputtext'
import { useToast } from 'primevue/usetoast'
import * as api from '../api'
import type { ServerOverview } from '../api'
import {
  CREATE_BUTTON,
  CREATE_SERVER_TITLE,
  NAME_RULE,
  REFRESH_BUTTON,
  ROOMS_COLUMN,
  SERVER_COLUMN,
  SERVER_CREATED,
  SERVER_NAME_FIELD,
  TAB_SERVERS,
  UNEXPECTED_RESPONSE,
} from '../messages'
import { isValidServerName } from '../validate'
import ServerCard from './ServerCard.vue'

const props = defineProps<{ token: string }>()
const toast = useToast()

const servers = ref<ServerOverview[]>([])
const selectedId = ref<string | null>(null)
const listError = ref('')
const newName = ref('')
const createError = ref('')

async function load(): Promise<void> {
  listError.value = ''
  try {
    servers.value = await api.listServers(props.token)
  } catch (error) {
    listError.value = error instanceof api.ApiError
      ? api.messageFor(error.failure, null)
      : UNEXPECTED_RESPONSE
  }
}

async function create(): Promise<void> {
  createError.value = isValidServerName(newName.value) ? '' : NAME_RULE
  if (createError.value !== '') return
  try {
    await api.createServer(props.token, newName.value)
  } catch (error) {
    createError.value = error instanceof api.ApiError
      ? api.messageFor(error.failure, null)
      : UNEXPECTED_RESPONSE
    return
  }
  toast.add({ severity: 'success', summary: SERVER_CREATED, life: 4000 })
  newName.value = ''
  await load()
}

function roomsLine(server: ServerOverview): string {
  return server.rooms.map((room) => room.name).join(', ')
}

onMounted(() => {
  void load()
})
</script>

<template>
  <template v-if="selectedId === null">
    <h2>{{ TAB_SERVERS }}</h2>
    <div class="form-row">
      <Button :label="REFRESH_BUTTON" severity="secondary" @click="load" />
      <p class="message">{{ listError }}</p>
    </div>
    <DataTable :value="servers" data-key="id">
      <Column :header="SERVER_COLUMN">
        <template #body="slot">
          <Button :label="slot.data.name" link @click="selectedId = slot.data.id" />
        </template>
      </Column>
      <Column :header="ROOMS_COLUMN">
        <template #body="slot">
          {{ roomsLine(slot.data) }}
        </template>
      </Column>
    </DataTable>
    <h3>{{ CREATE_SERVER_TITLE }}</h3>
    <form class="form-row" @submit.prevent="create">
      <label>
        {{ SERVER_NAME_FIELD }}
        <InputText v-model="newName" />
      </label>
      <Button :label="CREATE_BUTTON" type="submit" />
    </form>
    <p class="message">{{ createError }}</p>
  </template>
  <ServerCard
    v-else
    :token="props.token"
    :server-id="selectedId"
    @back="selectedId = null"
  />
</template>
