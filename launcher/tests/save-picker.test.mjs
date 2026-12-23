import assert from 'node:assert/strict'
import test from 'node:test'
import { setImmediate as tick } from 'node:timers/promises'
import { Script } from 'node:vm'
import ts from 'typescript'
import { launcherScript, statements } from './launcher-source.mjs'

// Exercise the launcher handlers with deferred IPC and no native dialogs or file access.
const names = ['formerFolders', 'rememberFolder', 'useSaveSource', 'clearSaveSourcesNotice', 'redrawSaves', 'saveError', 'otherProfiles', 'saveReason', 'backupRow', 'saveDate', 'slotCount', 'saveChangesBlocked', 'changeSaves',
  'rememberBackup', 'importSaveSource', 'isBusyProcess', 'refreshSetup', 'shaderFolderIssue', 'refreshPcChecks', 'refreshSaveSources', 'renderSaves', 'setNotice', 'runAction', 'runSaveAction', 'changePath', 'savePath']
const handlers = statements.filter(node => ts.isFunctionDeclaration(node) && names.includes(node.name?.text))
assert.equal(handlers.length, names.length)
const script = new Script(launcherScript(`const FOLDERS_KEY = 'vodka-data-folders'\n` + handlers.map(node => node.getText().replace(/^export /, '')).join('\n')), { filename: 'launcher:save-picker' })

const automatic = { dataDir: 'source', label: 'Automatic', slots: 1, otherProfiles: 0, chosen: false, importable: true, checked: true }
const chosen = { ...automatic, label: 'Chosen folder', chosen: true }

function fixture() {
  const requests = []
  const kept = {}
  const state = {
    kept, localStorage: { getItem: key => kept[key] ?? null, setItem: (key, value) => { kept[key] = value } },
    config: { paths: { dataDir: 'A' }, launch: {} }, tab: 'Saves', requests,
    setupLoading: false, setupBusy: null, setupResults: {}, saveSources: [automatic],
    savesExtra: null, saveSourcesRequest: 0, saveSourcesNotice: undefined, notice: undefined,
    updateInstalling: false, updateRevision: 0, cacheEdit: undefined, pathStates: { cacheDir: { state: 'ok' } },
    settingsRequest: 0, pathFields: [], icons: {},
    bindingsRevision: 0, bindingsState: { keys: {} }, bindingsSource: { path: 'A/bindings.ini' },
    bindingsLoading: false, capturingBind: null, bindingsReloads: 0,
    document: {}, getLanguage: () => 'en', settingValue: () => '', t: key => 'translated ' + key, tx: key => key, listSeparator: () => ', ', esc: String, backendText: String,
    el() {}, renderNotice() {}, updateSetupBadge() {}, updateSystemBadge() {}, flushPendingWrites() {},
    // Like the real one: a staged value counts only once it is written.
    saveConfig: async (_label, edit) => { await state.write?.(); if (edit) state.config.paths[edit.key] = edit.value },
    refreshSettings() {}, refreshReady() {}, updateChrome() { state.refreshedChrome = true }, renderPane() { state.html = state.renderSaves() },
    refreshBindings() { state.bindingsReloads++ },
    open: async () => state.pick,
    currentSaves: async dataDir => ({ path: dataDir, slots: 2, newest: null }),
    listSaveBackups: async () => state.backups ?? [],
    findSaves: (dataDir, extra, previous) => state.invoke('find_saves', { dataDir, extra, previous }),
    checkSaveFolder: (dataDir, source) => state.invoke('check_save_folder', { dataDir, source }),
    confirmUseFolder: async (...args) => { state.confirmed = args; return true },
    previewSaveImport: (dataDir, source) => state.invoke('preview_save_import', { dataDir, source }),
    confirmSaveImport: async preview => { state.confirmed = preview; return true },
    importSaves: (preview, label) => state.invoke('import_save_slots', { preview, label }),
    confirmSaveRestore: async () => true,
    restoreSaves: (dataDir, backupId) => state.invoke('restore_saves', { dataDir, backupId }),
    backupSaves: dataDir => state.invoke('backup_saves', { dataDir }),
    openSavesFolder: (dataDir, backupId) => state.invoke('open_saves_folder', { dataDir, backupId }),
    invoke(command, args) {
      const request = Promise.withResolvers()
      requests.push({ command, args, ...request })
      return request.promise
    },
  }
  script.runInNewContext(state)
  state.renderPane()
  return state
}

async function browse(s, path) {
  s.pick = path
  const done = s.runAction('saves-browse')
  await tick()
  const scan = s.requests.at(-1)
  assert.equal(scan.command, 'find_saves')
  assert.equal(scan.args.extra, path)
  assert.equal(scan.args.previous, null)
  assert.doesNotMatch(s.html, /data-action="saves-import"/)
  return { scan, done }
}

// The search of the other folders starts once the picked one is answered.
async function searched(s, sources) {
  await tick()
  const search = s.requests.at(-1)
  assert.equal(search.command, 'find_saves')
  assert.deepEqual([...search.args.previous], [])
  search.resolve(sources)
}

test('a pick during startup reports a miss despite automatic saves, then clears only its own warning', async () => {
  const s = fixture()
  const startup = s.refreshSetup()
  const [checks, old] = s.requests
  const bad = await browse(s, 'invalid')
  bad.scan.resolve([])
  await searched(s, [automatic])
  await bad.done
  assert.match(s.notice.text, /^translated No saves found in that folder/)
  assert.match(s.html, /Automatic/)
  const good = await browse(s, 'source')
  good.scan.resolve([chosen])
  await tick()
  // Shown and usable while the search still runs.
  assert.match(s.html, /Chosen folder[^]*data-action="saves-use"/)
  await searched(s, [chosen, automatic])
  await good.done
  assert.equal(s.notice, undefined)
  old.resolve([])
  checks.resolve([])
  await startup
  assert.equal(s.refreshedChrome, true)
  assert.match(s.html, /Chosen folder/)
  assert.equal(s.notice, undefined)

  const stale = await browse(s, 'older')
  const latest = await browse(s, 'newer')
  s.setNotice('unrelated', true)
  latest.scan.resolve([chosen])
  await searched(s, [chosen])
  await latest.done
  stale.scan.reject('stale error')
  await stale.done
  assert.equal(s.notice.text, 'unrelated')
  assert.match(s.html, /Chosen folder/)
})

test('startup names an old shader folder and never covers another notice', async () => {
  for (const earlier of [undefined, 'unrelated']) {
    const s = fixture()
    if (earlier) s.setNotice(earlier)
    const startup = s.refreshSetup()
    const [checks, sources] = s.requests
    sources.resolve([])
    checks.resolve([{ id: 'shader-folder', status: 'bad', fix: 'Use bundled shaders', detail: 'The selected shader folder F:/old holds files.' }])
    await startup
    assert.equal(s.notice.text, earlier ?? 'The selected shader folder F:/old holds files.')
    if (!earlier) assert.equal(s.notice.actions[0].action, 'setup-shader-folder')
  }
})

test('a finished save replaces the destination, and the old folder and its buttons count until then', async () => {
  const s = fixture()
  s.tab = 'Settings'
  const write = Promise.withResolvers()
  s.write = () => write.promise
  const change = s.changePath('dataDir', 'B')
  s.tab = 'Saves'
  const stale = s.refreshSaveSources()
  const [validation, oldScan] = s.requests
  validation.resolve()
  await tick()
  assert.match(s.html, /data-action="saves-open" data-destination="A"/)
  assert.doesNotMatch(s.html, /data-destination="B"/)
  write.resolve()
  await change
  assert.match(s.html, /data-action="saves-open" data-destination="B" title="B"/)
  assert.doesNotMatch(s.html, /data-action="saves-import"/)
  const fresh = s.requests.at(-1)
  assert.equal(fresh.command, 'find_saves')
  assert.equal(fresh.args.dataDir, 'B')
  fresh.resolve([automatic])
  await tick()
  oldScan.resolve([])
  await stale
  assert.match(s.html, /data-destination="B"/)
  await s.runAction('saves-import', { dataset: { source: 'source', destination: 'A' } })
  assert.equal(s.requests.length, 3)
})

const use = { dataset: { source: 'source', destination: 'A' } }

test('using another folder checks it, changes only the setting and lists the old folder', async () => {
  const s = fixture()
  s.savesExtra = 'source'
  const done = s.runAction('saves-use', use)
  await tick()
  assert.deepEqual([s.confirmed[0], s.confirmed[1].slots, s.confirmed[2]], ['A', 2, automatic])
  assert.equal(s.requests.at(-1).command, 'check_save_folder')
  s.requests.at(-1).resolve()
  await tick()
  assert.equal(s.requests.at(-1).command, 'check_path')
  s.requests.at(-1).resolve()
  await done
  assert.equal(s.config.paths.dataDir, 'source')
  const scan = s.requests.at(-1)
  assert.deepEqual([scan.command, scan.args.dataDir, scan.args.extra, [...scan.args.previous]], ['find_saves', 'source', null, ['A']])
  assert.match(s.notice.text, /Your earlier saves remain/)
  assert.deepEqual(s.requests.map(request => request.command), ['check_save_folder', 'check_path', 'find_saves'])
})

test('a switch that is cancelled or fails at any step keeps the old folder', async () => {
  const steps = {
    cancelled: s => { s.confirmUseFolder = async () => false },
    'other tab': s => { s.confirmUseFolder = async () => { s.tab = 'System'; return true } },
    check_save_folder: () => {},
    check_path: () => {},
    'disk full': s => { s.write = async () => { throw 'disk full' } },
  }
  for (const [step, prepare] of Object.entries(steps)) {
    const s = fixture()
    prepare(s)
    const bindings = s.bindingsState
    const done = s.runAction('saves-use', use)
    for (const command of ['check_save_folder', 'check_path']) {
      await tick()
      const request = s.requests.find(entry => entry.command === command)
      if (step === command) request.reject('refused')
      else request?.resolve()
    }
    await done
    assert.equal(s.config.paths.dataDir, 'A', step)
    assert.deepEqual(s.kept, {}, step)
    assert.equal(s.bindingsState, bindings, step)
    assert.equal(s.setupBusy, null, step)
    assert.ok(!s.requests.some(request => request.command === 'find_saves'), step)
    if (!['cancelled', 'other tab'].includes(step)) assert.ok(s.notice.error, step)
  }
})

test('a switch stays busy until it is written and looks once more right before that', async () => {
  const changes = {
    none() {},
    tab(s) { s.tab = 'System' },
    folder(s) { s.config.paths.dataDir = 'B' },
    game(s) { s.process = { active: true } },
  }
  for (const [name, change] of Object.entries(changes)) {
    const s = fixture()
    const busy = []
    s.write = () => { busy.push(s.setupBusy) }
    s.flushPendingWrites = async () => change(s)
    const done = s.runAction('saves-use', use)
    await tick()
    s.requests.at(-1).resolve()
    await tick()
    const check = s.requests.at(-1)
    assert.equal(check.command, 'check_path')
    assert.equal(s.setupBusy, 'saves-preview', name)
    check.resolve()
    await done
    assert.deepEqual(busy, name === 'none' ? ['saves-preview'] : [], name)
    assert.equal(s.config.paths.dataDir, { none: 'source', folder: 'B' }[name] ?? 'A', name)
    assert.equal(s.setupBusy, null, name)
  }
})

test('a folder without a save the game shows keeps its path and points to the settings', () => {
  const s = fixture()
  const row = { ...automatic, label: 'Used before', slots: 0, newest: 0, importable: false }
  for (const [src, text] of [[row, /No story saves yet/], [{ ...row, checked: false }, /Not checked/],
    [{ ...row, otherProfiles: 2 }, /belong to another player profile/]]) {
    s.saveSources = [src]
    const html = s.renderSaves()
    assert.match(html, text)
    assert.match(html, /save-path">source<[^]*data-jump-settings="launcher" data-focus-path="dataDir"/)
    assert.doesNotMatch(html, /data-action="saves-(use|import)"|Newest save|Import is only possible/)
  }
})

test('import is offered only for a folder without saves, and a lost folder points at its backup', () => {
  const s = fixture()
  assert.match(s.html, /data-action="saves-import"[^]*data-action="saves-use"/)
  assert.doesNotMatch(s.html, /Import is only possible/)
  s.saveSources = [{ ...automatic, importable: false }]
  assert.doesNotMatch(s.renderSaves(), /data-action="saves-import"/)
  assert.match(s.renderSaves(), /Import is only possible[^]*data-action="saves-use"/)

  const hint = /There are no readable saves here/
  const backups = [{ id: 'damaged', slots: 4, readable: 0, created: 3, reason: 'Before import' }, { id: 'full', slots: 4, readable: 4, created: 2, reason: 'Manual backup' }]
  s.saveOverview = { dataDir: 'A', current: { slots: 0, newest: null }, backups }
  assert.match(s.renderSaves(), hint)
  s.saveOverview.current.slots = 1
  assert.doesNotMatch(s.renderSaves(), hint)
  s.saveOverview = { dataDir: 'A', current: { slots: 0, newest: null }, backups: backups.slice(0, 1) }
  assert.doesNotMatch(s.renderSaves(), hint)
  assert.deepEqual(s.requests, [])
})

test('a data folder change refreshes only bindings that follow the default location', async () => {
  for (const file of ['', 'custom.ini', 'missing.ini']) {
    const s = fixture()
    s.config.paths.bindings = file
    const pinned = file === 'custom.ini'
    if (pinned) s.bindingsSource.path = file
    const initial = s.bindingsState
    const change = s.changePath('dataDir', 'B')
    s.requests.at(-1).resolve()
    assert.ok(await change)
    assert.equal(s.bindingsState, pinned ? initial : undefined)
    assert.equal(s.bindingsReloads, pinned ? 0 : 1)
    s.requests.at(-1).resolve([automatic])
    await tick()
  }
})

test('first-run confirmation updates the live status before import settles', async () => {
  const s = fixture()
  s.tab = 'Play'
  const live = { textContent: 'Checking…' }
  s.el = id => id === 'setup-import-status' ? live : null
  const decision = Promise.withResolvers()
  s.confirmSaveImport = () => decision.promise
  const done = s.importSaveSource(automatic)
  s.requests[0].resolve({ source: 'source', dataDir: 'A' })
  await tick()
  assert.equal(live.textContent, 'Checking…')
  decision.resolve(true)
  await tick()
  assert.equal(s.requests[1].command, 'import_save_slots')
  assert.equal(s.setupBusy, 'saves-import')
  assert.equal(live.textContent, 'translated Importing saves…')
  s.requests[1].resolve({ message: 'Imported', slots: 1 })
  await done
  assert.equal(s.setupBusy, null)
  s.requests.at(-1).resolve([])
})

test('import success and late errors belong only to the original source and destination', async () => {
  const s = fixture()
  const button = { dataset: { source: 'source', destination: 'A' } }
  const imported = s.runAction('saves-import', button)
  const first = s.requests.at(-1)
  assert.equal(first.command, 'preview_save_import')
  assert.equal(first.args.dataDir, 'A')
  const preview = { dataDir: 'A', source: 'source', slots: 1, replacedSlots: [] }
  first.resolve(preview)
  await tick()
  const commit = s.requests.at(-1)
  assert.equal(commit.command, 'import_save_slots')
  assert.equal(s.confirmed, preview)
  assert.equal(commit.args.preview, preview)
  assert.equal(commit.args.label, automatic.label)
  commit.resolve({ message: 'imported into A', backupId: 'undo-123' })
  await imported
  const refresh = s.requests.at(-1)
  assert.equal(refresh.command, 'find_saves')
  refresh.resolve([automatic])
  await tick()
  assert.equal(s.saveUndo.backupId, 'undo-123')
  assert.match(s.html, /imported into A/)
  const late = s.runAction('saves-import', button)
  s.requests.at(-1).resolve(preview)
  await tick()
  const second = s.requests.at(-1)
  assert.equal(second.command, 'import_save_slots')
  const change = s.changePath('dataDir', 'B')
  s.requests.at(-1).resolve()
  await change
  s.requests.at(-1).resolve([automatic])
  await tick()
  assert.doesNotMatch(s.html, /imported into A/)
  second.reject('late failure for A')
  await late
  assert.doesNotMatch(s.html, /late failure for A/)
  s.config.paths.dataDir = 'A'
  assert.match(s.renderSaves(), /late failure for A/)
  s.saveSources = [{ ...automatic, dataDir: 'different source' }]
  assert.doesNotMatch(s.renderSaves(), /late failure for A/)
})

test('discovery ignores the active directory, isolates read errors and preserves recovery', async () => {
  const s = fixture()
  s.currentSaves = async () => { throw Error('Unreadable current folder') }
  s.backups = [{ id: 'backup', slots: 2, created: 1, reason: 'Manual backup' }]
  const scan = s.refreshSaveSources()
  s.requests.at(-1).resolve([{ ...chosen, dataDir: 'A' }, automatic])
  await scan
  assert.match(s.html, /Unreadable current folder/)
  assert.match(s.html, /data-backup="backup"/)
  assert.match(s.html, /data-source="source"/)
  assert.doesNotMatch(s.html, /data-source="A"/)
  assert.deepEqual(s.saveSources, [automatic])
  await s.runAction('saves-import', { dataset: { source: 'A', destination: 'A' } })
  assert.equal(s.requests.length, 1)
})

test('changing paths, switching tabs, cancellation and double-clicks cannot approve an import', async () => {
  for (const reason of ['path', 'tab', 'cancel', 'running']) {
    const s = fixture()
    const decision = Promise.withResolvers()
    s.confirmSaveImport = () => decision.promise
    const button = { dataset: { source: 'source', destination: 'A' } }
    const done = s.runAction('saves-import', button)
    s.requests.at(-1).resolve({ source: 'source', dataDir: 'A' })
    await tick()
    assert.equal(s.setupBusy, 'saves-preview')
    await s.runAction('saves-import', button)
    if (reason === 'path') s.config.paths.dataDir = 'B'
    if (reason === 'tab') s.tab = 'System'
    if (reason === 'running') s.process = { active: true }
    decision.resolve(reason !== 'cancel')
    await done
    assert.equal(s.setupBusy, null)
    assert.deepEqual(s.requests.map(r => r.command), ['preview_save_import'])
  }
})

test('backup, folder and restore actions use the current inventory and the returned undo ID', async () => {
  const s = fixture()
  const button = { dataset: { destination: 'A' } }
  const backup = s.runAction('saves-backup', button)
  assert.equal(s.requests.at(-1).command, 'backup_saves')
  assert.equal(s.requests.at(-1).args.dataDir, 'A')
  s.backups = [{ id: 'b1', slots: 3, created: 1, reason: 'Manual backup' }]
  s.requests.at(-1).resolve(s.backups[0])
  await backup
  s.requests.at(-1).resolve([])
  await tick()
  assert.match(s.html, /data-backup="b1"/)
  for (const id of [null, 'b1']) {
    button.dataset.backup = id ?? undefined
    const opened = s.runAction('saves-open', button)
    assert.equal(s.requests.at(-1).command, 'open_saves_folder')
    assert.equal(s.requests.at(-1).args.backupId, id)
    s.requests.at(-1).resolve()
    await opened
  }
  const count = s.requests.length
  s.confirmSaveRestore = async () => false
  await s.runAction('saves-restore', button)
  assert.equal(s.requests.length, count)
  s.confirmSaveRestore = async () => true
  await s.runAction('saves-restore', { dataset: { destination: 'A', backup: 'unknown' } })
  assert.equal(s.requests.length, count)
  const restore = s.runAction('saves-restore', button)
  await tick()
  const request = s.requests.at(-1)
  assert.equal(request.command, 'restore_saves')
  assert.equal(request.args.backupId, 'b1')
  assert.equal(request.args.dataDir, 'A')
  s.backups.unshift({ ...s.backups[0], id: 'b2', reason: 'Before restore' })
  request.resolve('b2')
  await restore
  s.requests.at(-1).resolve([])
  await tick()
  assert.equal(s.saveUndo.backupId, 'b2')
  assert.match(s.html, /class="runtime-actions save-undo"[\s\S]*?data-backup="b2"/)
  assert.equal(s.setupBusy, null)
})

test('inline discovery failure replaces only the startup save notice and offers data folder repair', async () => {
  for (const unrelated of [false, true]) {
    const s = fixture()
    s.tab = 'Play'
    const startup = s.refreshSaveSources()
    s.requests.at(-1).reject('Folder unavailable')
    await startup
    assert.equal(s.notice, s.saveSourcesNotice)
    assert.equal(s.notice.text, 'Folder unavailable')
    s.tab = 'Saves'
    s.currentSaves = s.listSaveBackups = async () => { throw 'Folder unavailable' }
    const retry = s.refreshSaveSources()
    if (unrelated) s.setNotice('Other error', true)
    s.requests.at(-1).reject('Folder unavailable')
    await retry
    assert.equal(s.notice?.text, unrelated ? 'Other error' : undefined)
    assert.equal(s.saveSourcesNotice, undefined)
    assert.equal(s.html.match(/Folder unavailable/g)?.length, 1)
    assert.match(s.html, /data-action="saves-refresh"/)
    const repair = /data-jump-settings="launcher" data-focus-path="dataDir">Choose data folder/
    assert.match(s.html, repair)
    s.config.paths.dataDir = ''
    assert.match(s.renderSaves(), repair)
  }
})
