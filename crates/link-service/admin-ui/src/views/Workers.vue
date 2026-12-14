<!-- Назначение относится к конкретной паре участника и компьютера. -->
<script setup lang="ts">
import { ref, watch } from 'vue'
import Button from 'primevue/button'
import Column from 'primevue/column'
import DataTable from 'primevue/datatable'
import { useConfirm } from 'primevue/useconfirm'
import * as api from '../api'
import { CONFIRM_REJECT, USERNAME_FIELD, UNEXPECTED_RESPONSE, WORKER } from '../messages'

const props = defineProps<{ token: string; server: string; members: api.Account[] }>()
const confirm = useConfirm()
const items = ref<api.Worker[]>([])
const busy = ref(false)
const hidden = ref(false)
const message = ref('')
let version = 0

async function refresh(change?: api.Worker): Promise<void> {
  const current = ++version
  busy.value = true
  message.value = ''
  try {
    if (change) {
      try {
        await api.changeWorker(props.token, props.server, change)
      } catch (error) {
        if (!(error instanceof api.ApiError && [404, 409].includes(error.failure.status))) throw error
        if (current === version) message.value = WORKER.stale
      }
    }
    const list = await api.workers(props.token, props.server)
    if (current === version) items.value = list
  } catch (error) {
    if (current !== version) return
    items.value = []
    hidden.value = error instanceof api.ApiError && error.failure.status === 404
    message.value = error instanceof api.ApiError
      ? api.messageFor(error.failure, null)
      : UNEXPECTED_RESPONSE
  } finally {
    if (current === version) busy.value = false
  }
}

function ask(worker: api.Worker): void {
  const assign = worker.status === 'unassigned'
  const current = version
  confirm.require({
    header: assign ? WORKER.askAssign : WORKER.askRevoke,
    message: [worker.display_name, worker.username, worker.device_id].join(' · '),
    rejectProps: { label: CONFIRM_REJECT, severity: 'secondary' },
    acceptProps: { label: assign ? WORKER.assign : WORKER.revoke, severity: assign ? 'primary' : 'danger' },
    accept: () => {
      if (current === version) void refresh(worker)
    },
  })
}

function status(worker: api.Worker): string {
  return WORKER[worker.status]
}

watch(() => [props.server, props.members, props.token], () => {
  items.value = []
  hidden.value = false
  void refresh()
}, { immediate: true })
</script>

<template>
  <section v-if="!hidden">
    <div class="form-row">
      <h3>{{ WORKER.title }}</h3>
      <Button :label="WORKER.refresh" severity="secondary" :loading="busy" @click="refresh()" />
    </div>
    <p>{{ WORKER.note }}</p>
    <p v-if="message" class="message" role="alert">{{ message }}</p>
    <p v-if="!busy && !message && !items.length">{{ WORKER.empty }}</p>
    <DataTable v-if="items.length" :value="items" data-key="device_id">
      <Column field="username" :header="USERNAME_FIELD" />
      <Column :header="WORKER.device">
        <template #body="{ data }"><code :title="data.device_id">{{ data.device_id.slice(0, 16) }}</code></template>
      </Column>
      <Column :header="WORKER.state">
        <template #body="{ data }">{{ status(data) }} <small v-if="data.generation">№{{ data.generation }}</small></template>
      </Column>
      <Column>
        <template #body="{ data }">
          <Button
            :disabled="busy"
            :label="data.status === 'unassigned' ? WORKER.assign : WORKER.revoke"
            :severity="data.status === 'unassigned' ? 'primary' : 'danger'"
            @click="ask(data)"
          />
        </template>
      </Column>
    </DataTable>
  </section>
</template>
