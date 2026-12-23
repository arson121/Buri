import assert from 'node:assert/strict'
import test from 'node:test'
import { runInNewContext, Script } from 'node:vm'
import ts from 'typescript'
import { launcherScript, modules, statements } from './launcher-source.mjs'

const scale = modules.find(file => file.fileName === 'scale.ts')
const source = scale.statements.filter(node => !ts.isImportDeclaration(node) && !ts.isExportDeclaration(node))
const script = new Script(launcherScript(source.map(node => node.getText()).join('\n')), { filename: 'launcher:scale' })

function launcher(localStorage) {
  const values = new Map()
  const zooms = []
  const app = {
    localStorage: localStorage ?? { getItem: key => values.get(key), setItem: (key, value) => values.set(key, value) },
    zooms,
    document: { documentElement: { style: { zoom: '' } } },
    getCurrentWindow: () => ({ innerSize: () => ({ width: 1040, height: 700 }), scaleFactor: () => 1 }),
    getCurrentWebview: () => ({ setZoom: zoom => zooms.push(zoom) }),
    renderChoices: (_kind, _key, _label, current) => current,
  }
  script.runInNewContext(app)
  return app
}

function blocked() { throw new Error('Storage unavailable') }

test('auto UI zoom scales cleanly across compact, default, 1080p, 1440p and 4K windows', () => {
  const { computeAutoUiZoom } = launcher()
  // Compact / 720p / 768p shrinks proportionally down to 0.85
  assert.equal(computeAutoUiZoom(1000, 640, 1), 0.9)
  assert.equal(computeAutoUiZoom(820, 560, 1), 0.85)
  // Default 1040x700 stays exact 1:1 across OS DPI factors
  assert.equal(computeAutoUiZoom(1040, 700, 1), 1)
  assert.equal(computeAutoUiZoom(1560, 1050, 1.5), 1)
  // Maximized 1080p gets a gentle 1.10 bump (not 1.50)
  assert.equal(computeAutoUiZoom(1920, 1040, 1), 1.1)
  // Maximized 1440p (or 4K @ 150% OS scale) gets 1.25
  assert.equal(computeAutoUiZoom(2560, 1400, 1), 1.25)
  assert.equal(computeAutoUiZoom(3840, 2100, 1.5), 1.25)
  // Maximized 4K @ 100% caps cleanly at 1.35
  assert.equal(computeAutoUiZoom(3840, 2100, 1), 1.35)
  // Invalid inputs safely fall back to 1
  assert.equal(computeAutoUiZoom(0, 0, 1), 1)
  assert.equal(computeAutoUiZoom(1040, 700, 0), 1)
})

test('header keeps the official domain visible until only icons fit and restores labels as space returns', () => {
  const fn = statements.find(node => ts.isFunctionDeclaration(node) && node.name?.text === 'fitTopBar')
  const classes = new Set()
  let available = 380
  const nav = {
    getBoundingClientRect: () => ({ width: available + (classes.has('support-icons') ? 100 : 0) }),
    querySelectorAll: () => [
      { getBoundingClientRect: () => ({ left: 0, right: 80 }) },
      { getBoundingClientRect: () => ({ left: 220, right: classes.has('compact-links') ? 290 : 360 }) },
    ],
  }
  const top = {
    querySelector: () => nav,
    classList: { add: name => classes.add(name), remove: (...names) => names.forEach(name => classes.delete(name)) },
  }
  const app = { app: { querySelector: () => top }, getComputedStyle: () => ({ paddingInlineStart: '5px' }) }
  runInNewContext(launcherScript(fn.getText()), app)
  for (const [width, expected] of [
    [380, []],
    [300, ['compact-links']],
    [260, ['compact-links', 'support-icons']],
    [190, ['compact-links', 'support-icons', 'icon-links']],
    [380, []],
  ]) {
    available = width
    app.fitTopBar()
    assert.deepEqual([...classes], expected)
  }
})

for (const [name, getItem, initial] of [
  ['blocked storage', blocked, 'auto'],
  ['read-only storage', () => '0.9', '0.9'],
]) {
  test(`interface size survives redraws and resets with ${name}`, async () => {
    const storage = { getItem, setItem: blocked }
    const app = launcher(storage)
    assert.equal(app.readUiScale(), initial)
    app.writeUiScale('1.3')
    await app.applyUiScale()
    assert.equal(app.readUiScale(), '1.3')
    assert.equal(app.renderUiScaleControl(), '1.3')
    assert.deepEqual(app.zooms, [1.3])
    assert.equal(launcher(storage).readUiScale(), initial)
    app.writeUiScale('auto')
    await app.applyUiScale()
    assert.equal(app.readUiScale(), 'auto')
    assert.deepEqual(app.zooms, [1.3, 1])
  })
}

test('interface size validates stored preferences and persists the next choice after recovery', async () => {
  const values = new Map([['vodka.uiScale', 'bad']])
  const storage = { getItem: key => values.get(key), setItem: blocked }
  const app = launcher(storage)
  assert.equal(app.readUiScale(), 'auto')
  app.writeUiScale('1.3')
  assert.equal(app.readUiScale(), '1.3')
  storage.setItem = (key, value) => values.set(key, value)
  app.writeUiScale('1.15')
  await app.applyUiScale()
  assert.deepEqual(app.zooms, [1.15])
  assert.equal(values.get('vodka.uiScale'), '1.15')
  assert.equal(launcher(storage).readUiScale(), '1.15')
  values.set('vodka.uiScale', '1')
  assert.equal(app.readUiScale(), '1')
})

test('a pending resize in Auto cannot undo a manual size choice', async () => {
  const app = launcher({ getItem: blocked, setItem: blocked })
  const resizing = app.applyUiScale()
  app.writeUiScale('1.3')
  await Promise.all([resizing, app.applyUiScale()])
  assert.deepEqual(app.zooms, [1.3])
})

test('a late webview failure cannot apply an old CSS zoom over a new choice', async () => {
  const app = launcher()
  const first = Promise.withResolvers()
  const { style } = app.document.documentElement
  app.getCurrentWebview = () => ({ setZoom: zoom => zoom === 1.3 ? first.promise : blocked() })
  app.writeUiScale('1.3')
  const pending = app.applyUiScale()
  app.writeUiScale('1.15')
  await app.applyUiScale()
  assert.equal(style.zoom, '1.15')
  first.reject(new Error('Webview unavailable'))
  await pending
  assert.equal(style.zoom, '1.15')
})

test('returning to the same size does not revive an older webview failure', async () => {
  const app = launcher()
  const first = Promise.withResolvers()
  const webview = app.getCurrentWebview()
  app.getCurrentWebview = () => ({ setZoom: () => first.promise })
  app.writeUiScale('1.3')
  const pending = app.applyUiScale()
  app.getCurrentWebview = () => webview
  for (const size of ['1.15', '1.3']) {
    app.writeUiScale(size)
    await app.applyUiScale()
  }
  first.reject(new Error('Webview unavailable'))
  await pending
  assert.deepEqual(app.zooms, [1.15, 1.3])
  assert.equal(app.document.documentElement.style.zoom, '')
})

test('a redraw preserves fallback until native zoom succeeds again', async () => {
  const app = launcher()
  const first = Promise.withResolvers()
  const { style } = app.document.documentElement
  let calls = 0
  app.getCurrentWebview = () => ({ setZoom: () => ++calls === 1 ? first.promise : undefined })
  app.writeUiScale('1.3')
  const pending = app.applyUiScale()
  await app.applyUiScale()
  first.reject(new Error('Webview unavailable'))
  await pending
  assert.equal(calls, 1)
  assert.equal(style.zoom, '1.3')
  app.writeUiScale('1.15')
  await app.applyUiScale()
  assert.equal(style.zoom, '')
})

test('fallback scales relative to the last native zoom', async () => {
  const app = launcher()
  app.writeUiScale('1.3')
  await app.applyUiScale()
  app.getCurrentWebview = blocked
  app.writeUiScale('1.15')
  await app.applyUiScale()
  assert.equal(Number(app.document.documentElement.style.zoom) * 1.3, 1.15)
})

for (const fails of [true, false]) {
  test(`a delayed native success respects a newer ${fails ? 'fallback' : 'native'} zoom`, async () => {
    const app = launcher()
    const first = Promise.withResolvers()
    app.getCurrentWebview = () => ({
      setZoom(zoom) {
        if (zoom === 1.3) return first.promise
        if (fails) blocked()
      },
    })
    app.writeUiScale('1.3')
    const pending = app.applyUiScale()
    app.writeUiScale('1.15')
    await app.applyUiScale()
    first.resolve()
    await pending
    const { zoom } = app.document.documentElement.style
    if (fails) assert.equal(Number(zoom) * 1.3, 1.15)
    else assert.equal(zoom, '')
  })
}
