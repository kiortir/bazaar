// Тексты интерфейса консоли — константами (спека У4, разделы 4, 5.1; conventions §14).
// Формулировки отказов единые с Display в crates/admin/src/error.rs.

export const APP_TITLE = 'kiotalk — консоль администратора'

// Вход (раздел 4.1)
export const LOGIN_FIELD = 'Логин'
export const PASSWORD_FIELD = 'Пароль'
export const LOGIN_BUTTON = 'Войти'

// Шапка и вкладки (раздел 4.2)
export const TAB_ACCOUNTS = 'Учётные записи'
export const TAB_SERVERS = 'Серверы'
export const LOGOUT_BUTTON = 'Выйти'
export const REFRESH_BUTTON = 'Обновить'
export const ADMIN_MARK = 'администратор'

// Учётные записи (раздел 4.2)
export const SET_PASSWORD_BUTTON = 'Задать пароль'
export const NEW_PASSWORD_FIELD = 'Новый пароль'
export const APPLY_PASSWORD_BUTTON = 'Задать'
export const CREATE_ACCOUNT_TITLE = 'Создать учётную запись'
export const USERNAME_FIELD = 'Логин'
export const DISPLAY_NAME_FIELD = 'Отображаемое имя'
export const ACCOUNT_PASSWORD_FIELD = 'Пароль'
export const CREATE_BUTTON = 'Создать'

// Серверы и состав (раздел 4.2)
export const CREATE_SERVER_TITLE = 'Создать сервер'
export const SERVER_NAME_FIELD = 'Имя сервера'
export const SERVER_COLUMN = 'Сервер'
export const ROOMS_COLUMN = 'Комнаты'
export const ADD_MEMBER_FIELD = 'Логин участника'
export const ADD_MEMBER_BUTTON = 'Добавить'
export const REMOVE_MEMBER_BUTTON = 'Убрать'
export const BACK_BUTTON = 'К списку'

// Подтверждения (раздел 3: «Подтверждения действий», «Задание пароля себе»)
export const CONFIRM_ACCEPT = 'Да'
export const CONFIRM_REJECT = 'Отмена'
export const SET_PASSWORD_CONFIRM_TITLE = 'Задать пароль'
export const SET_PASSWORD_CONFIRM_MESSAGE =
  'Все сессии человека будут завершены. Задать пароль?'
export const SET_PASSWORD_SELF_WARNING =
  'Вы задаёте пароль себе — вы выйдете из консоли.'
export const REMOVE_MEMBER_CONFIRM_TITLE = 'Убрать участника'
export const REMOVE_MEMBER_CONFIRM_MESSAGE =
  'Убрать «{login}»? Он потеряет доступ к серверу.'

// Успехи (раздел 4.3)
export const ACCOUNT_CREATED = 'Учётная запись создана'
export const PASSWORD_SET = 'Пароль задан'
export const SERVER_CREATED = 'Сервер создан'
export const MEMBER_ADDED = 'Участник добавлен'
export const MEMBER_REMOVED = 'Участник убран'

// Валидация (раздел 4.3; правила — 5.2)
export const LOGIN_RULE = 'Логин: латиница, цифры и ._-+@, без пробелов'
export const NAME_RULE = 'Имя: от 1 до 64 символов'
export const PASSWORD_RULE = 'Пароль от 8 до 128 символов'

// Карта отказов (раздел 5.1; формулировки единые с CLI)
export const BAD_CREDENTIALS = 'Неверный логин или пароль'
export const SESSION_INVALID = 'Сессия недействительна'
export const FORBIDDEN = 'Доступно только администратору'
export const UNKNOWN_ACCOUNT = 'Учётка не найдена'
export const UNKNOWN_SERVER = 'Сервер не найден'
export const UNKNOWN_MEMBERSHIP = 'Участия в составе нет'
export const REJECTED = 'Сервис отклонил операцию'
export const CREATE_ACCOUNT_REJECTED =
  'Не удалось создать учётную запись: логин занят или данные не приняты'
export const ADD_MEMBER_REJECTED = 'Участник уже в составе'
export const SERVICE_UNREACHABLE = 'Сервис недоступен'
export const UNEXPECTED_RESPONSE = 'Неожиданный ответ сервиса'

export const WORKER = {
  title: 'Доверенные компьютеры',
  note: 'Владелец должен согласиться на этом компьютере. Он сможет сохранить аудио и промежуточный текст других встреч команды.',
  empty: 'У участников пока нет подтверждённых компьютеров.',
  device: 'Начало отпечатка',
  state: 'Состояние',
  unassigned: 'Не назначен',
  pending: 'Ждём согласия',
  active: 'Помощь разрешена',
  paused: 'На паузе',
  refresh: 'Обновить',
  assign: 'Назначить',
  revoke: 'Отозвать',
  askAssign: 'Предложить помощь с обработкой новых записей?',
  askRevoke: 'Отозвать назначение и остановить обработку чужих записей на этом компьютере?',
  stale: 'Список изменился. Проверьте обновлённые данные.',
}
