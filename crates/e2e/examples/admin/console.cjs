// Изолированный браузер на локальном стенде examples/admin_console.rs.
const { chromium } = require('playwright')
const assert = require('node:assert/strict')

async function check() {
  const [base, step, team, device] = process.argv.slice(2)
  assert.match(base, /^http:\/\/127\.0\.0\.1:\d+$/)
  assert(['assign', 'revoke', 'disabled'].includes(step))
  const browser = await chromium.launch({ channel: 'msedge', headless: true })
  try {
    const page = await browser.newPage({ locale: 'ru-RU' })
    page.setDefaultTimeout(8000)
    const errors = []
    page.on('pageerror', error => errors.push(error.name))
    await page.route('**/*', route => new URL(route.request().url()).origin === base
      ? route.continue() : route.abort())
    await page.goto(base + '/admin')
    const button = (parent, name) => parent.getByRole('button', { name, exact: true })
    await page.getByLabel('Логин').fill(process.env.TEST_LOGIN)
    await page.getByLabel('Пароль').fill(process.env.TEST_PASSWORD)
    await button(page, 'Войти').click()
    await page.getByRole('tab', { name: 'Серверы' }).click()
    const [list] = await Promise.all([
      page.waitForResponse(response => new URL(response.url()).pathname.endsWith('/workers')),
      button(page, team).click(),
    ])
    const title = page.getByRole('heading', { name: 'Доверенные компьютеры' })
    if (step === 'disabled') {
      assert.equal(list.status(), 404)
      await title.waitFor({ state: 'hidden' })
      await page.getByRole('heading', { name: team }).waitFor()
      await page.getByRole('cell', { name: 'anna', exact: true }).waitFor()
      assert.equal(await button(page, 'Назначить').count(), 0)
    } else {
      assert.equal(list.status(), 200)
      await title.waitFor()
      const row = page.getByRole('row').filter({ hasText: device.slice(0, 16) })
      await row.getByText('anna', { exact: true }).waitFor()
      const assign = step === 'assign'
      const label = assign ? 'Назначить' : 'Отозвать'
      await row.getByText(assign ? 'Не назначен' : 'Помощь разрешена').waitFor()
      await button(row, label).click()
      const confirm = page.getByRole('alertdialog')
      await confirm.getByText(device, { exact: false }).waitFor()
      await button(confirm, label).click()
      await row.getByText(assign ? 'Ждём согласия' : 'Не назначен').waitFor()
    }
    await button(page, 'Выйти').click()
    await button(page, 'Войти').waitFor()
    assert.deepEqual(errors, [])
    console.log('admin: ' + step + ' ok')
  } finally {
    await browser.close()
  }
}
check().catch(error => {
  console.error(error.message)
  process.exitCode = 1
})
