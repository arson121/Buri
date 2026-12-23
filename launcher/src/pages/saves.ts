import {
  backupSaves, checkSaveFolder, currentSaves, findSaves, importSaves, listSaveBackups,
  openSavesFolder, previewSaveImport, restoreSaves, type ImportResult, type SaveBackup,
} from '../api/saves'
import { backendText } from '../backend-text'
import { icons } from '../controls'
import { setNotice } from '../feedback'
import { listSeparator, t } from '../i18n'
import { el, isBusyProcess, tx } from '../render'
import { state } from '../state'
import type { SaveSource } from '../types'
import { esc } from '../ui'
import { type Page, views } from '../views'
import { open } from '@tauri-apps/plugin-dialog'
import { confirmSaveImport, confirmSaveRestore, confirmUseFolder, saveDate, slotCount } from './saves/confirm'
import './saves.css'

export { confirmSaveImport } from './saves/confirm'

// The data folders this launcher used before, newest first.
const FOLDERS_KEY = 'vodka-data-folders'

function formerFolders(): string[] {
  try {
    const saved: unknown = JSON.parse(localStorage.getItem(FOLDERS_KEY) ?? '[]')
    return Array.isArray(saved) ? saved.filter(dir => typeof dir === 'string' && dir !== '') : []
  } catch {
    return []
  }
}

function rememberFolder(dataDir: string): void {
  const folders = [dataDir, ...formerFolders().filter(dir => dir !== dataDir)].slice(0, 10)
  try { localStorage.setItem(FOLDERS_KEY, JSON.stringify(folders)) } catch { /* The notice names it too. */ }
}

function redrawSaves(): void {
  if (state.tab === 'Saves') views.renderPane()
}

function clearSaveSourcesNotice(): void {
  if (state.saveSourcesNotice && state.notice === state.saveSourcesNotice) setNotice()
  state.saveSourcesNotice = undefined
}

// Each section settles independently. A slow discovery must not block recovery.
async function refreshSaveSources(): Promise<void> {
  const request = ++state.saveSourcesRequest
  const dataDir = state.config.paths.dataDir
  if (!dataDir) return
  const active = () => request === state.saveSourcesRequest && dataDir === state.config.paths.dataDir
  const extra = state.savesExtra
  const overview: NonNullable<typeof state.saveOverview> = { dataDir }
  const reads: Promise<void>[] = []
  if (state.tab === 'Saves') {
    state.saveOverview = overview
    reads.push(
      currentSaves(dataDir).then(value => { overview.current = value }, error => { overview.currentError = String(error) }),
      listSaveBackups(dataDir).then(value => { overview.backups = value }, error => { overview.backupsError = String(error) }),
    )
    for (const read of reads) void read.then(() => { if (active()) redrawSaves() })
  }
  state.saveSources = null
  redrawSaves()
  // The backend also checks filesystem identity, including aliases and nested paths.
  const find = async (previous: string[] | null) =>
    (await findSaves(dataDir, extra, previous)).filter(src => src.dataDir !== dataDir)
  try {
    if (extra) {
      // The picked folder does not wait for the search.
      const picked = await find(null)
      if (!active()) return
      if (picked.length) {
        state.saveSources = picked
        clearSaveSourcesNotice()
        redrawSaves()
      } else {
        setNotice(t('No saves found in that folder. Choose another install or a backup folder.'), true)
        state.saveSourcesNotice = state.notice
      }
    }
    const others = await find(formerFolders())
    if (!active()) return
    state.saveSources = others
    if (!extra) clearSaveSourcesNotice()
  } catch (error) {
    if (!active()) return
    state.saveSources ??= []
    overview.sourcesError = String(error)
    if (state.tab === 'Saves') {
      clearSaveSourcesNotice()
    } else {
      setNotice(error, true)
      state.saveSourcesNotice = state.notice
    }
  }
  redrawSaves()
  await Promise.all(reads)
}

function saveError(message: string): string {
  return `<div class="runtime-actions save-error"><p class="runtime-files-note" role="alert">${esc(backendText(message))}</p>
    <button type="button" class="btn sm" data-action="saves-refresh">${tx('Try again')}</button></div>`
}

function saveReason(reason: string): string {
  if (reason === 'Manual backup') return t('Manual backup')
  if (reason === 'Before restore') return t('Before restore')
  if (reason === 'Before import') return t('Before import')
  const from = /^Before import from (.+)$/.exec(reason)
  if (from) return t('Before import from {0}', from[1])
  const version = /^Before update to (.+)$/.exec(reason)
  return version ? t('Before update to {0}', version[1]) : reason
}

function backupRow(backup: SaveBackup, destination: string, disabled: string): string {
  const date = saveDate(backup.created)
  const attrs = `data-backup="${esc(backup.id)}" data-destination="${esc(destination)}"`
  return `<article class="runtime-row" data-backup-row="${esc(backup.id)}">
    <div class="runtime-info">
      <h3 class="runtime-title">${esc(saveReason(backup.reason))}</h3>
      <p class="runtime-detail">${esc([date, slotCount(backup.slots)].join(listSeparator()))}</p>
    </div>
    <div class="runtime-actions" role="group" aria-label="${esc(date)}">
      <button type="button" class="btn ghost" data-action="saves-restore" ${attrs}${disabled}>${tx('Restore backup')}</button>
      <button type="button" class="btn icon-only ghost" data-action="saves-open" ${attrs} title="${tx('Open folder')}" aria-label="${tx('Open folder')}">${icons.folder}</button>
    </div>
  </article>`
}

function saveChangesBlocked(): boolean {
  return !!state.setupBusy || state.updateInstalling || state.runtimeBusy || isBusyProcess()
}

function otherProfiles(slots: number): string {
  return slots ? `<p class="runtime-detail save-warning">${tx('{0} belong to another player profile. The game does not show them.', slotCount(slots))}</p>` : ''
}

function renderSaves(): string {
  const dataDir = state.config.paths.dataDir
  if (!dataDir) return `<button type="button" class="btn sm" data-jump-settings="launcher" data-focus-path="dataDir">${tx('Choose data folder')}</button>`
  const overview = state.saveOverview?.dataDir === dataDir ? state.saveOverview : undefined
  if (overview?.currentError && overview.currentError === overview.sourcesError && overview.currentError === overview.backupsError) {
    return `<section class="card save-current" id="saves-heading" tabindex="-1">
      <bdi dir="ltr" class="runtime-detail save-path">${esc(dataDir)}</bdi>
      ${saveError(overview.currentError)}
      <button type="button" class="btn sm" data-jump-settings="launcher" data-focus-path="dataDir">${tx('Choose data folder')}</button>
    </section>`
  }
  const current = overview?.current
  const backups = overview?.backups
  const undo = state.saveUndo?.dataDir === dataDir ? state.saveUndo.backupId : null
  const disabled = saveChangesBlocked() ? ' disabled' : ''
  const destination = `data-destination="${esc(dataDir)}"`
  const sources = (state.saveSources ?? []).filter(src => src.dataDir !== dataDir)
  const lost = current && !current.slots ? backups?.find(b => b.readable) : undefined
  const rows = sources.map((src, index) => {
    const older = !!(current?.newest && src.newest && src.newest < current.newest)
    const result = state.setupResults['saves:' + JSON.stringify([dataDir, src.dataDir])]
    const attrs = `data-source="${esc(src.dataDir)}" ${destination}${disabled}`
    return `<article class="runtime-row save-source">
      <div class="runtime-info">
        <div class="runtime-title-line">
          <h3 class="runtime-title">${tx(src.label)}</h3>
        </div>
        <p class="runtime-detail">${src.slots ? esc(slotCount(src.slots)) : src.checked ? tx('No story saves yet.') : tx('Not checked: this folder is on a network or removable drive.')}</p>
        <bdi dir="ltr" class="runtime-detail save-path">${esc(src.dataDir)}</bdi>
        ${src.slots ? `<p class="runtime-detail">${tx('Newest save {0}', saveDate(src.newest))}</p>` : ''}
        ${otherProfiles(src.otherProfiles)}
        ${older ? `<p class="runtime-detail save-warning">${tx('Older than your current saves')}</p>` : ''}
        ${result ? `<p class="runtime-files-note">${esc(backendText(result))}</p>` : ''}
      </div>
      <div class="runtime-actions" role="group" aria-label="${esc(src.dataDir)}">
        ${src.importable ? `<button type="button" class="btn sm primary" id="save-source-${index}" data-action="saves-import" ${attrs}>
          ${icons.download}<span>${tx('Import…')}</span>
        </button>` : ''}
        ${src.slots ? `<button type="button" class="btn sm${src.importable ? '' : ' primary'}" id="save-use-${index}" data-action="saves-use" ${attrs}>${tx('Use this folder')}</button>`
          : `<button type="button" class="btn sm" data-jump-settings="launcher" data-focus-path="dataDir">${tx('Choose data folder')}</button>`}
      </div>
    </article>`
  }).join('')
  const busy = state.setupBusy === 'saves-preview' ? tx('Checking…')
    : state.setupBusy === 'saves-import' ? tx('Importing saves…')
    : state.setupBusy === 'saves-backup' ? tx('Backing up saves…')
    : state.setupBusy === 'saves-restore' ? tx('Restoring saves…') : ''
  return `
    <section class="save-current" aria-labelledby="saves-heading">
      <div class="page-head">
        <div>
          <h1 id="saves-heading" tabindex="-1">${overview?.currentError ? tx('Current saves') : !current ? tx('Loading saves…')
            : !current.slots ? tx('No story saves yet.') : current.slots === 1 ? tx('1 save slot') : tx('{0} save slots', current.slots)}</h1>
          ${overview?.currentError ? saveError(overview.currentError)
            : current?.slots ? `<p>${tx('Newest save {0}', saveDate(current.newest))}${current.label ? ` · <bdi>${esc(current.label)}</bdi>` : ''}</p>` : ''}
          ${current ? otherProfiles(current.otherProfiles) : ''}
        </div>
        <div class="runtime-actions">
          <button type="button" class="btn ghost" data-action="saves-open" ${destination} title="${esc(current?.path || dataDir)}">${icons.folder}<span>${tx('Open folder')}</span></button>
          <button type="button" class="btn" id="saves-backup" data-action="saves-backup" ${destination}${current?.slots || current?.otherProfiles ? disabled : ' disabled'}>${tx('Back up now')}</button>
        </div>
      </div>
      ${lost ? `<p class="save-warning">${tx('There are no readable saves here, but the backup from {0} has {1}. You can restore it below.', saveDate(lost.created), slotCount(lost.readable))}</p>` : ''}
      ${busy ? `<p class="runtime-detail" role="status">${busy}</p>` : ''}
      ${undo ? `<div class="runtime-actions save-undo" role="status">
        <span class="runtime-detail">${tx('Previous saves backed up as {0}', undo)}</span>
        ${backups?.some(b => b.id === undo) ? `<button type="button" class="btn sm" data-action="saves-restore" data-backup="${esc(undo)}" ${destination}${disabled}>${tx('Restore backup')}</button>` : ''}
      </div>` : ''}
    </section>
    <div class="page-cols">
    <section class="page-main" aria-labelledby="save-backups-heading">
      <div class="card-head"><h2 class="card-title" id="save-backups-heading">${tx('Backups')}</h2></div>
      ${backups?.length ? backups.map(b => backupRow(b, dataDir, disabled)).join('')
        : overview?.backupsError ? saveError(overview.backupsError)
        : `<p class="save-empty">${backups ? tx('No backups yet.') : tx('Loading backups…')}</p>`}
    </section>
    <section class="side-card" aria-labelledby="save-source-heading">
      <h2 id="save-source-heading">${tx('Other save folders')}</h2>
      <p>${sources.some(src => src.slots && !src.importable) ? tx('Import is only possible while the folder in use has no saves. You can use the other folder instead.') : tx('Is your progress gone after an update? Switch to the folder that has it.')}</p>
      ${rows || (overview?.sourcesError ? saveError(overview.sourcesError)
        : `<p>${state.saveSources === null ? tx('Looking for saves…') : tx('No other saves found. Pick a folder to search another location.')}</p>`)}
      <button type="button" class="btn" id="saves-browse" data-action="saves-browse"${state.setupBusy ? ' disabled' : ''}>${icons.folder}<span>${tx('Pick folder')}</span></button>
    </section>
    </div>`
}

const savesPage: Page = {
  render: () => `<div class="runtimes-stack saves-page">${renderSaves()}</div>`,
  restoreFocus: true,
  mounted() {
    if (document.activeElement?.id === 'saves-heading') document.activeElement.scrollIntoView({ block: 'start' })
  },
  update() {
    for (const button of document.querySelectorAll<HTMLButtonElement>('.saves-page .save-source [data-action], .saves-page [data-action="saves-restore"]')) {
      button.disabled = saveChangesBlocked()
    }
    const backup = el<HTMLButtonElement>('saves-backup')
    const current = state.saveOverview?.current
    if (backup) backup.disabled = saveChangesBlocked() || !(current?.slots || current?.otherProfiles)
  },
}

async function changeSaves<T>(action: string, work: () => Promise<T>): Promise<T> {
  const focus = state.tab === 'Saves' ? document.activeElement?.id : undefined
  state.setupBusy = action
  views.renderPane()
  try {
    return await work()
  } finally {
    state.setupBusy = null
    if (state.tab === 'Saves' || state.tab === 'System' || state.tab === 'Play') views.renderPane()
    else views.updateChrome()
    if (focus && state.tab === 'Saves' && document.activeElement === document.body) el(focus)?.focus({ preventScroll: true })
  }
}

function rememberBackup(dataDir: string, backupId: string | null): void {
  if (dataDir !== state.config.paths.dataDir) return
  state.saveUndo = backupId ? { dataDir, backupId } : undefined
  void refreshSaveSources()
}

// Also used by first run. Never commit a preview after a path change or a cancelled dialog.
async function importSaveSource(src: SaveSource): Promise<ImportResult | null> {
  const dataDir = state.config.paths.dataDir
  const tab = state.tab
  if (!dataDir || src.dataDir === dataDir || saveChangesBlocked()) return null
  const key = 'saves:' + JSON.stringify([dataDir, src.dataDir])
  const active = () => state.config.paths.dataDir === dataDir && state.tab === tab
  try {
    return await changeSaves('saves-preview', async () => {
      const preview = await previewSaveImport(dataDir, src.dataDir)
      if (!active() || !await confirmSaveImport(preview)) return null
      if (!active() || isBusyProcess() || state.updateInstalling || state.runtimeBusy) return null
      state.setupBusy = 'saves-import'
      // Update the existing live region after the confirmation dialog closes.
      const status = el('setup-import-status')
      if (status) status.textContent = t('Importing saves…')
      redrawSaves()
      const result = await importSaves(preview, src.label)
      state.setupResults[key] = result.message
      rememberBackup(dataDir, result.backupId)
      return result
    })
  } catch (error) {
    state.setupResults[key] = String(error)
    if (active()) {
      setNotice(error, true)
      redrawSaves()
    }
    return null
  }
}

// Changes one setting. Both folders stay as they are. Also used by first run.
async function useSaveSource(src: SaveSource): Promise<boolean> {
  const dataDir = state.config.paths.dataDir
  const tab = state.tab
  if (!dataDir || src.dataDir === dataDir || saveChangesBlocked()) return false
  const active = () => state.config.paths.dataDir === dataDir && state.tab === tab &&
    !isBusyProcess() && !state.updateInstalling && !state.runtimeBusy
  try {
    await changeSaves('saves-preview', async () => {
      const current = await currentSaves(dataDir).catch(() => undefined)
      if (!active() || !await confirmUseFolder(dataDir, current, src) || !active()) return
      await checkSaveFolder(dataDir, src.dataDir)
      await views.changePath('dataDir', src.dataDir, active)
    })
  } catch (error) {
    if (active()) setNotice(error, true)
  }
  return state.config.paths.dataDir === src.dataDir
}

async function runSaveAction(name: string, triggerBtn?: HTMLButtonElement): Promise<void> {
  const dataDir = state.config.paths.dataDir
  if (!dataDir || state.updateInstalling) return
  const { destination, source, backup } = triggerBtn?.dataset ?? {}
  if (state.setupBusy && name !== 'saves-open') return
  try {
    if (name === 'saves-refresh') return await refreshSaveSources()
    if (name === 'saves-browse') {
      const chosen = await open({ title: t('Select a save folder'), directory: true, multiple: false, defaultPath: state.savesExtra || dataDir || state.boot?.platform?.dataDir })
      if (typeof chosen === 'string' && dataDir === state.config.paths.dataDir && !state.setupBusy) {
        state.savesExtra = chosen
        await refreshSaveSources()
      }
      return
    }
    if (destination !== dataDir) return
    const snapshot = state.saveOverview
    const entry = snapshot?.dataDir === dataDir ? snapshot.backups?.find(b => b.id === backup) : undefined
    if (backup && !entry) return
    if (name === 'saves-open') return await openSavesFolder(dataDir, backup ?? null)
    if (saveChangesBlocked()) return
    if (name === 'saves-import' || name === 'saves-use') {
      const src = state.saveSources?.find(s => s.dataDir === source)
      if (src) await (name === 'saves-use' ? useSaveSource(src) : importSaveSource(src))
    } else if (name === 'saves-backup') {
      await changeSaves(name, async () => {
        await backupSaves(dataDir)
        if (dataDir !== state.config.paths.dataDir) return
        setNotice(t('Saves backed up.'))
        void refreshSaveSources()
      })
    } else if (name === 'saves-restore' && entry) {
      if (!await confirmSaveRestore(entry) || saveChangesBlocked() || dataDir !== state.config.paths.dataDir) return
      await changeSaves(name, async () => {
        const undo = await restoreSaves(dataDir, entry.id)
        if (dataDir !== state.config.paths.dataDir) return
        for (const src of state.saveSources ?? []) delete state.setupResults['saves:' + JSON.stringify([dataDir, src.dataDir])]
        setNotice(t('Saves restored.'))
        rememberBackup(dataDir, undo)
      })
    }
  } catch (error) {
    if (dataDir === state.config.paths.dataDir) setNotice(error, true)
  }
}

export { importSaveSource, refreshSaveSources, rememberFolder, runSaveAction, savesPage, useSaveSource }
