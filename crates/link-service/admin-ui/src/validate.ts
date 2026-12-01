// Зеркала правил сервиса (спека У4, раздел 5.2; авторитет — store.rs:
// normalize_username, display_name_is_valid, password_is_valid, name_is_valid).

export function isValidLogin(raw: string): boolean {
  const login = raw.trim().toLowerCase()
  if (login.length < 1 || login.length > 254) return false
  if (/\s/.test(login)) return false
  if ((login.match(/@/g) ?? []).length > 1) return false
  return /^[a-z0-9._+@-]+$/.test(login)
}

export function isValidDisplayName(raw: string): boolean {
  const name = raw.trim()
  return name.length >= 1 && name.length <= 64
}

export function isValidPassword(password: string): boolean {
  return password.length >= 8 && password.length <= 128
}

export function isValidServerName(raw: string): boolean {
  const name = raw.trim()
  return name.length >= 1 && name.length <= 64
}
