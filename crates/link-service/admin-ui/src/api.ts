// API-слой консоли (спека У4, раздел 5): типы-зеркала DTO сервиса
// (crates/link-service/src/http/dto.rs — авторитет имён) и методы над fetch
// с абсолютными путями. Токен сессии передаётся аргументом и живёт только
// в состоянии App.vue (ни localStorage, ни cookie — спека, раздел 3).

import {
  ADD_MEMBER_REJECTED,
  BAD_CREDENTIALS,
  CREATE_ACCOUNT_REJECTED,
  FORBIDDEN,
  REJECTED,
  SERVICE_UNREACHABLE,
  SESSION_INVALID,
  UNEXPECTED_RESPONSE,
  UNKNOWN_ACCOUNT,
  UNKNOWN_MEMBERSHIP,
  UNKNOWN_SERVER,
} from './messages'

export interface Account {
  id: string
  username: string
  display_name: string
  is_admin: boolean
}

export interface Room {
  id: string
  name: string
}

export interface ServerOverview {
  id: string
  name: string
  rooms: Room[]
}

export interface ServerView {
  server: { id: string; name: string }
  rooms: Room[]
  members: Account[]
}

export interface LoginResponse {
  token: string
  account: Account
}

export interface ApiFailure {
  /** 0 — сервис не ответил (не запущен, сеть); иначе HTTP-статус. */
  status: number
  /** Код из тела {"error": "…"}; без тела/кода — null. */
  code: string | null
}

export class ApiError extends Error {
  constructor(readonly failure: ApiFailure) {
    super(`api failure: ${failure.status} ${failure.code ?? ''}`)
  }
}

/** Контексты с частными формулировками карты 5.1. */
export type FailureContext = 'create-account' | 'add-member' | null

/** Колбэк «сессия истекла»: ставит App.vue; зовётся на любой 401 кроме входа. */
let onUnauthorized: (() => void) | null = null

export function setUnauthorizedHandler(handler: (() => void) | null): void {
  onUnauthorized = handler
}

async function request<T>(
  method: string,
  path: string,
  token: string | null,
  body?: unknown,
): Promise<T> {
  let response: Response
  try {
    response = await fetch(path, {
      method,
      headers: {
        ...(body === undefined ? {} : { 'Content-Type': 'application/json' }),
        ...(token === null ? {} : { Authorization: `Bearer ${token}` }),
      },
      body: body === undefined ? undefined : JSON.stringify(body),
    })
  } catch {
    throw new ApiError({ status: 0, code: null })
  }
  if (!response.ok) {
    let code: string | null = null
    try {
      const parsed = (await response.json()) as { error?: unknown; code?: unknown }
      const value = parsed.error ?? parsed.code
      code = typeof value === 'string' ? value : null
    } catch {
      // Ответ не JSON — код не извлечь, карта покажет «Неожиданный ответ сервиса».
    }
    if (response.status === 401 && path !== '/api/login') onUnauthorized?.()
    throw new ApiError({ status: response.status, code })
  }
  // Часть операций отвечает 200 с пустым телом (задание пароля, убирание
  // участника): парсим только непустое тело — JSON.parse бросает на пустой
  // строке и уводит операцию в «Сервис недоступен».
  const text = await response.text()
  return (text ? JSON.parse(text) : undefined) as T
}

export interface Worker {
  account_id: string
  username: string
  display_name: string
  device_id: string
  generation: number
  status: 'unassigned' | 'pending' | 'active' | 'paused'
}

export async function workers(token: string, server: string): Promise<Worker[]> {
  const items: Worker[] = []
  const base = `/api/v1/servers/${encodeURIComponent(server)}/workers`
  let cursor = ''
  for (;;) {
    const page = await request<{ items: Worker[]; next_cursor: string | null }>(
      'GET', base + '?cursor=' + encodeURIComponent(cursor), token,
    )
    items.push(...page.items)
    if (page.next_cursor === null) return items
    if (!page.next_cursor || page.next_cursor <= cursor) throw new Error(UNEXPECTED_RESPONSE)
    cursor = page.next_cursor
  }
}

export function changeWorker(token: string, server: string, worker: Worker): Promise<Worker> {
  const path = `/api/v1/servers/${encodeURIComponent(server)}/workers/${encodeURIComponent(worker.account_id)}`
  return request(worker.status === 'unassigned' ? 'PUT' : 'DELETE', path, token, {
    device_id: worker.device_id, generation: worker.generation,
  })
}

export async function login(
  username: string,
  password: string,
): Promise<LoginResponse> {
  return request('POST', '/api/login', null, { username, password })
}

export async function logout(token: string): Promise<void> {
  try {
    await request('POST', '/api/logout', token)
  } catch {
    // Отказ logout не мешает выйти из консоли (спека, раздел 5).
  }
}

export async function listAccounts(token: string): Promise<Account[]> {
  const body = await request<{ accounts: Account[] }>(
    'GET',
    '/api/accounts',
    token,
  )
  return body.accounts
}

export async function createAccount(
  token: string,
  username: string,
  displayName: string,
  password: string,
): Promise<void> {
  await request('POST', '/api/accounts', token, {
    username,
    display_name: displayName,
    password,
  })
}

export async function setPassword(
  token: string,
  username: string,
  password: string,
): Promise<void> {
  await request(
    'POST',
    `/api/accounts/${encodeURIComponent(username)}/password`,
    token,
    { password },
  )
}

export async function listServers(token: string): Promise<ServerOverview[]> {
  const body = await request<{ servers: ServerOverview[] }>(
    'GET',
    '/api/servers',
    token,
  )
  return body.servers
}

export async function createServer(token: string, name: string): Promise<void> {
  await request('POST', '/api/servers', token, { name })
}

export async function serverView(token: string, id: string): Promise<ServerView> {
  return request('GET', `/api/servers/${encodeURIComponent(id)}`, token)
}

export async function addMember(
  token: string,
  serverId: string,
  username: string,
): Promise<void> {
  await request(
    'POST',
    `/api/servers/${encodeURIComponent(serverId)}/members`,
    token,
    { username },
  )
}

export async function removeMember(
  token: string,
  serverId: string,
  username: string,
): Promise<void> {
  await request(
    'DELETE',
    `/api/servers/${encodeURIComponent(serverId)}/members/${encodeURIComponent(username)}`,
    token,
  )
}

/** Карта отказов 5.1 спеки: код/статус → русская фраза (единые с CLI). */
export function messageFor(failure: ApiFailure, context: FailureContext): string {
  if (failure.status === 0 || failure.status === 503) return SERVICE_UNREACHABLE
  switch (failure.code) {
    case 'unknown_account':
      return UNKNOWN_ACCOUNT
    case 'unknown_server':
      return UNKNOWN_SERVER
    case 'unknown_membership':
      return UNKNOWN_MEMBERSHIP
    case 'bad_request':
      if (context === 'create-account') return CREATE_ACCOUNT_REJECTED
      if (context === 'add-member') return ADD_MEMBER_REJECTED
      return REJECTED
    default:
      break
  }
  if (failure.status === 403) return FORBIDDEN
  if (failure.status === 401) return SESSION_INVALID
  return UNEXPECTED_RESPONSE
}

/** Фраза для входа: сервис намеренно не различает несуществующий логин (5.1). */
export function loginFailureMessage(failure: ApiFailure): string {
  return failure.status === 401 ? BAD_CREDENTIALS : messageFor(failure, null)
}
