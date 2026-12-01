<!-- Форма входа (спека У4, раздел 4.1): поля и строка сообщений. -->
<script setup lang="ts">
import { ref } from 'vue'
import Button from 'primevue/button'
import InputText from 'primevue/inputtext'
import Password from 'primevue/password'
import { LOGIN_BUTTON, LOGIN_FIELD, PASSWORD_FIELD } from '../messages'

defineProps<{ message: string }>()
const emit = defineEmits<{ (event: 'login', username: string, password: string): void }>()

const username = ref('')
const password = ref('')

function submit(): void {
  emit('login', username.value, password.value)
}
</script>

<template>
  <form class="login-form" @submit.prevent="submit">
    <label>
      {{ LOGIN_FIELD }}
      <InputText v-model="username" autocomplete="username" />
    </label>
    <label>
      {{ PASSWORD_FIELD }}
      <Password
        v-model="password"
        :feedback="false"
        autocomplete="current-password"
      />
    </label>
    <Button :label="LOGIN_BUTTON" type="submit" />
    <p class="message">{{ message }}</p>
  </form>
</template>
