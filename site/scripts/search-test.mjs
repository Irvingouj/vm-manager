// Run against site/dist once per build, with the build's BASE_PATH.
import assert from 'node:assert/strict'
import { createRequire } from 'node:module'
import { fileURLToPath } from 'node:url'
import { test } from 'node:test'

const { chromium } = createRequire(import.meta.url)('playwright-core')
const prefix = (process.env.BASE_PATH || '/').replace(/\/$/, '')
const base = `https://site.test${prefix}/`
const docs = `${base}docs/`
const index = `${docs}search-index.json`
const browser = await chromium.launch({ executablePath: process.env.CHROME })

async function open(t, holdIndex) {
  const page = await browser.newPage()
  t.after(() => page.close())
  page.setDefaultTimeout(4000)
  await page.route('**/*', async route => {
    const url = route.request().url()
    if (!url.startsWith(base)) return route.abort()
    if (url === index) await holdIndex
    const path = new URL(url).pathname.slice(prefix.length + 1)
    const file = path.endsWith('/') ? `${path}index.html` : path
    await route.fulfill({ path: fileURLToPath(new URL(`../dist/${file}`, import.meta.url)) })
  })
  const request = holdIndex && page.waitForRequest(index)
  await page.goto(docs)
  const search = page.getByRole('search')
  const input = search.locator('input')
  const links = search.locator('a:visible')
  await page.keyboard.press('/')
  assert.ok(await input.evaluate(el => el === document.activeElement))
  assert.equal(await input.inputValue(), '')
  return { page, input, links, request }
}

async function collapsed({ page, input, links }) {
  assert.equal(page.url(), docs)
  assert.equal(await links.count(), 0)
  assert.equal(await input.getAttribute('aria-expanded'), 'false')
  assert.ok(!await input.getAttribute('aria-activedescendant'))
  assert.equal(await page.getByRole('search').locator('[aria-selected=true]').count(), 0)
}

for (const action of ['clear', 'whitespace', 'Escape', 'outside click', 'outside click during loading']) {
  await test(action, async t => {
    const pending = action === 'outside click during loading'
    const gate = Promise.withResolvers()
    const view = await open(t, pending ? gate.promise : undefined)
    const { page, input, links } = view
    await input.fill('deploy')
    if (pending) await view.request
    else {
      await links.nth(1).waitFor()
      if (action !== 'clear') await input.press('ArrowDown')
    }

    if (action === 'Escape') {
      await input.press('Escape')
      assert.ok(await input.evaluate(el => el !== document.activeElement))
    } else if (action.startsWith('outside')) {
      await page.mouse.click(2, 2)
    } else {
      await input.fill(action === 'clear' ? '' : '   ')
    }
    if (pending) {
      const response = page.waitForResponse(index)
      gate.resolve()
      await (await response).finished()
      // Let the browser consume the body and paint any late results.
      await page.evaluate(() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done))))
    }
    assert.equal((await input.inputValue()).trim(), action.startsWith('outside') ? 'deploy' : '')
    await collapsed(view)
    await input.focus()
    await input.press('Enter')
    await collapsed(view)
    await input.press('ArrowDown')
    await collapsed(view)
    await input.press('Enter')
    await collapsed(view)
  })
}

for (const navigate of ['default', 'arrows']) {
  await test(`Enter opens the ${navigate === 'default' ? 'first' : 'selected'} result`, async t => {
    const { page, input, links } = await open(t)
    await input.fill('deploy')
    await links.nth(1).waitFor()
    assert.equal(await input.getAttribute('aria-expanded'), 'true')
    let target = links.first()
    if (navigate === 'arrows') {
      assert.equal(await page.getByRole('combobox').count(), 1)
      for (const key of ['ArrowDown', 'ArrowDown', 'ArrowUp', 'ArrowDown']) {
        const previous = await input.getAttribute('aria-activedescendant')
        await input.press(key)
        const active = await input.getAttribute('aria-activedescendant')
        assert.ok(active && active !== previous)
        target = page.getByRole('option', { selected: true })
        assert.equal(await target.count(), 1)
        assert.equal(await target.getAttribute('id'), active)
        assert.ok(await target.isVisible())
      }
    }
    const href = await target.evaluate(el => (el.closest('a') || el.querySelector('a')).href)
    assert.ok(href.startsWith(docs), href)
    assert.notEqual(href, docs)
    await input.press('Enter')
    await page.waitForURL(href)
  })
}

await browser.close()
