// Run against site/dist once per build, with the build's BASE_PATH.
import assert from 'node:assert/strict'
import { once } from 'node:events'
import { readFile } from 'node:fs/promises'
import { createServer } from 'node:http'
import { createRequire } from 'node:module'
import { fileURLToPath } from 'node:url'
import { test } from 'node:test'

const { chromium } = createRequire(import.meta.url)('playwright-core')
const prefix = (process.env.BASE_PATH || '/').replace(/\/$/, '')
const base = `https://site.test${prefix}/`
const docs = `${base}docs/`
const index = `${docs}search-index.json`
const browser = await chromium.launch({ executablePath: process.env.CHROME })

async function sitePage(t, holdIndex, respond, clock) {
  const page = await browser.newPage()
  t.after(() => page.close())
  if (clock) await page.clock.install()
  let attempts = 0
  page.setDefaultTimeout(4000)
  await page.route('**/*', async route => {
    const url = route.request().url()
    if (!url.startsWith(base)) return route.abort()
    if (url === index) {
      attempts++
      if (respond) return respond(route, attempts)
      await holdIndex
    }
    const path = new URL(url).pathname.slice(prefix.length + 1)
    const file = !path || path.endsWith('/') ? `${path}index.html` : path
    await route.fulfill({ path: fileURLToPath(new URL(`../dist/${file}`, import.meta.url)) })
  })
  return { page, attempts: () => attempts }
}

async function open(t, holdIndex, respond, clock = false) {
  const { page, attempts } = await sitePage(t, holdIndex, respond, clock)
  const request = holdIndex && page.waitForRequest(index)
  await page.goto(docs)
  const search = page.getByRole('search')
  const input = search.locator('input')
  const links = search.locator('a:visible')
  await page.keyboard.press('/')
  assert.ok(await input.evaluate(el => el === document.activeElement))
  assert.equal(await input.inputValue(), '')
  return { page, input, links, request, attempts }
}

async function reflow(page, width, colorScheme, size) {
  await page.setViewportSize({ width, height: 800 })
  await page.emulateMedia({ colorScheme })
  await page.evaluate(size => { document.documentElement.style.fontSize = size }, size)
}

async function fits(page) {
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth), page.viewportSize().width)
}

for (const colorScheme of ['light', 'dark']) {
  for (const url of [base, docs]) {
    await test(`header reflow and Tab focus on ${url} in ${colorScheme}`, async t => {
      for (const size of ['', '200%']) {
        const { page } = await sitePage(t)
        await page.goto(url)
        await reflow(page, 320, colorScheme, size)
        const controls = page.locator('header :is(a[href], button, input)')
        const count = await controls.count()
        assert.ok(count >= (url === docs ? 5 : 4))
        await fits(page)
        const reached = new Set()
        // Allow a skip link before the header.
        for (let i = 0; i <= count; i++) {
          await page.keyboard.press('Tab')
          const focused = await controls.evaluateAll(els => {
            const el = document.activeElement
            const box = el.getBoundingClientRect()
            return el.matches(':focus-visible') && parseFloat(getComputedStyle(el).outlineWidth) > 0
              && box.width > 0 && box.left >= 0 && box.right <= innerWidth ? els.indexOf(el) : -1
          })
          if (focused >= 0) reached.add(focused)
        }
        assert.equal(reached.size, count, `visible header focus at ${size || 'normal size'}`)
      }
    })
  }

  for (const width of [320, 768, 1280]) {
    await test(`search results fit at ${width}px in ${colorScheme}`, async t => {
      const { page, input, links } = await open(t)
      for (const size of ['', '200%']) {
        await reflow(page, width, colorScheme, size)
        await input.fill('deploy')
        await links.first().waitFor()
        const box = await page.getByRole('listbox').boundingBox()
        assert.ok(box.x >= 0 && box.x + box.width <= width, `${size || 'normal'}: ${JSON.stringify(box)}`)
        await fits(page)
        await input.fill('')
      }
    })
  }
}

await test('long documentation samples scroll inside the code block at double text size', async t => {
  const { page } = await sitePage(t)
  await page.goto(`${docs}builders/commands/`)
  await reflow(page, 320, 'light', '200%')
  assert.ok(await page.locator('pre').evaluateAll(blocks => blocks.some(block => {
    if (!['auto', 'scroll'].includes(getComputedStyle(block).overflowX)) return false
    block.scrollLeft = 20
    return block.scrollLeft > 0
  })))
  await fits(page)
})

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

// The public index uses p (page), h (heading), u (path) and t (text).
const first = { p: 'Alpha', h: '', u: 'docs/alpha/', t: 'Alpha' }
const second = { p: 'Bravo', h: 'Guide', u: 'docs/bravo/#guide', t: 'Bravo' }
const success = { json: [first, second] }

async function unavailable(view) {
  const { page } = view
  const status = page.getByRole('status').filter({ hasText: /search unavailable/i })
  const empty = page.getByText(/nothing found/i)
  await status.or(empty).or(view.links).first().waitFor({ timeout: 900 })
  assert.equal(await view.links.count(), 0)
  assert.equal(await empty.isVisible(), false)
  assert.match(await status.innerText(), /enter/i)
  assert.equal(await status.evaluate(el => el.closest('[role=listbox]') === null), true)
  await collapsed(view)
}

async function onlyBravo({ links }) {
  await links.first().waitFor()
  assert.equal(await links.count(), 1)
  assert.equal(await links.first().evaluate(el => el.href), base + second.u)
}

const failures = {
  network: route => route.abort('failed'),
  HTTP: route => route.fulfill({ ...success, status: 503 }),
  'invalid JSON': route => route.fulfill({ contentType: 'application/json', body: '[' }),
  'non-array': route => route.fulfill({ json: first }),
}
for (const [field, value] of Object.entries({
  page: { p: null }, heading: { h: 1 }, path: { u: false }, text: { t: [] },
  external: { u: 'https://elsewhere.test/docs/' }, traversal: { u: 'docs/../outside/' },
})) {
  failures[field] = route => route.fulfill({ json: [first, { ...second, ...value }] })
}

for (const [name, fail] of Object.entries(failures)) {
  await test(`${name} failure allows an explicit retry for the edited query`, async t => {
    const view = await open(t, undefined, (route, n) => n === 1 ? fail(route) : route.fulfill(success))
    const { input, attempts, page } = view
    await input.fill('alpha')
    await unavailable(view)
    await input.fill('bravo')
    await unavailable(view)
    assert.equal(attempts(), 1)
    await input.press('Enter')
    await onlyBravo(view)
    assert.equal(await page.getByText(/search unavailable/i).isVisible(), false)
    assert.equal(attempts(), 2)
  })
}

await test('one lazy load serves the latest query and caches genuine empty matches', async t => {
  const gate = Promise.withResolvers()
  const view = await open(t, gate.promise, async route => {
    await gate.promise
    await route.fulfill(success)
  })
  const { input, page, attempts } = view
  await input.fill('   ')
  const before = attempts()
  await input.fill('alpha')
  await view.request
  await input.fill('bravo')
  gate.resolve()
  await onlyBravo(view)
  assert.equal(attempts(), 1)
  await input.fill('nonexistent')
  await page.getByText(/nothing found/i).waitFor()
  await input.press('Enter')
  await input.fill('bravo')
  await onlyBravo(view)
  assert.equal(attempts(), 1)
  assert.equal(before, 0, 'search fetched before the first nonblank query')
})

await test('a valid empty index stays cached', async t => {
  const { input, page, attempts } = await open(t, undefined, route => route.fulfill({ json: [] }))
  await input.fill('alpha')
  const empty = page.getByText(/nothing found/i)
  await empty.waitFor()
  await input.fill('')
  await empty.waitFor({ state: 'hidden' })
  await input.fill('bravo')
  await empty.waitFor()
  await input.press('Enter')
  assert.equal(attempts(), 1)
})

await test('a failure arriving after dismissal stays hidden', async t => {
  const gate = Promise.withResolvers()
  const view = await open(t, gate.promise, async route => {
    await gate.promise
    await route.fulfill({ status: 503, json: [] })
  })
  const { page, input } = view
  await input.fill('alpha')
  await view.request
  await page.mouse.click(2, 2)
  const response = page.waitForResponse(index)
  gate.resolve()
  await (await response).finished()
  await page.evaluate(() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done))))
  await input.focus()
  await input.press('Enter')
  await collapsed(view)
  assert.equal(await page.getByText(/search unavailable|nothing found/i).isVisible(), false)
  assert.equal(view.attempts(), 1)
})

await test('timeout and failed retry each wait for Enter; Escape dismisses the prompt', async t => {
  const gate = Promise.withResolvers()
  const view = await open(t, gate.promise, async (route, n) => {
    if (n === 1) await gate.promise
    await route.abort()
  }, true)
  const { page, input, attempts } = view
  await input.fill('alpha')
  await view.request
  await page.clock.fastForward(10_001)
  try {
    await unavailable(view)
  } finally {
    gate.resolve()
  }
  const retry = page.waitForRequest(index)
  await input.press('Enter')
  await retry
  await unavailable(view)
  await page.clock.fastForward(30_000)
  assert.equal(attempts(), 2)
  await input.press('Escape')
  await collapsed(view)
  assert.equal(await page.getByText(/search unavailable/i).isVisible(), false)
})

// Playwright routing disables Chromium's HTTP cache. Serve only the files
// this page needs, and count attempts at the server, not in the browser.
await test('Enter retries a cacheable invalid JSON response at the server', { timeout: 8000 }, async t => {
  const files = new Map()
  for (const [path, type] of [
    ['/docs/', 'text/html'],
    ['/assets/search.js', 'text/javascript'],
    ['/assets/style.css', 'text/css'],
  ]) {
    const file = path === '/docs/' ? '/docs/index.html' : path
    files.set(prefix + path, { type, body: await readFile(new URL(`../dist${file}`, import.meta.url)) })
  }
  let attempts = 0
  const server = createServer((req, res) => {
    const path = req.url.split('?')[0]
    if (path === `${prefix}/docs/search-index.json`) {
      res.writeHead(200, { 'Content-Type': 'application/json', 'Cache-Control': 'max-age=3600' })
      return res.end(++attempts === 1 ? '[' : JSON.stringify(success.json))
    }
    const file = files.get(path)
    if (!file) return res.writeHead(404).end()
    res.writeHead(200, { 'Content-Type': file.type }).end(file.body)
  })
  t.after(() => {
    server.close()
    server.closeAllConnections()
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening', { signal: AbortSignal.timeout(1500) })
  const root = `http://127.0.0.1:${server.address().port}${prefix}/`
  const page = await browser.newPage()
  t.after(() => page.close())
  page.setDefaultTimeout(2000)
  await page.goto(`${root}docs/`)
  const input = page.getByRole('combobox')
  await input.fill('bravo')
  await page.getByRole('status').filter({ hasText: /search unavailable/i }).waitFor()
  assert.equal(attempts, 1)
  const retry = page.waitForResponse(r => r.url().split('?')[0] === `${root}docs/search-index.json`)
  await input.press('Enter')
  await retry
  assert.equal(attempts, 2, 'the retry must reach the server despite max-age')
  await page.getByRole('search').locator('a:visible').waitFor()
  assert.equal(await page.getByRole('search').locator('a:visible').evaluate(el => el.href), root + second.u)
})

await browser.close()
