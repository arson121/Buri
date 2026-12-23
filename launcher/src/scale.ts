import { renderChoices } from './ui'
import { getCurrentWebview } from '@tauri-apps/api/webview'
import { getCurrentWindow } from '@tauri-apps/api/window'

const UI_SCALE_KEY = 'vodka.uiScale'

const UI_SCALE_CHOICES: [string, string][] = [
  ['auto', 'Auto'],
  ['0.9', '90%'],
  ['1', '100%'],
  ['1.15', '115%'],
  ['1.3', '130%'],
  ['1.5', '150%'],
]

let zoomRequest = 0
let dispatchedRequest = 0
let targetZoom = 0
let nativeRequest = 0
let nativeZoom = 1
let unsavedUiScale: string | undefined

function readUiScale(): string {
  try {
    const value = unsavedUiScale ?? localStorage.getItem(UI_SCALE_KEY)
    return value && UI_SCALE_CHOICES.some(([v]) => v === value) ? value : 'auto'
  } catch {
    return 'auto'
  }
}

function writeUiScale(value: string): void {
  try {
    localStorage.setItem(UI_SCALE_KEY, value)
    unsavedUiScale = undefined
  } catch {
    // A failed write can leave an older preference readable.
    unsavedUiScale = value
  }
}

// Compute automatic zoom from physical inner window size and OS scale factor.
// Below the 1040x700 baseline (720p/768p laptops, handhelds, narrow splits),
// shrink proportionally down to 0.85 so controls never clip. Above 1040x700
// (maximized 1080p/1440p/4K), use a damped 0.25 slope capped at 1.35 so
// enlarging the window reveals more settings rows with a gentle readability
// bump instead of blowing up to 150% on 1080p.
function computeAutoUiZoom(physicalWidth: number, physicalHeight: number, scaleFactor: number): number {
  const factor = Number.isFinite(scaleFactor) && scaleFactor > 0 ? scaleFactor : 1
  const logicalW = physicalWidth / factor
  const logicalH = physicalHeight / factor
  if (!Number.isFinite(logicalW) || !Number.isFinite(logicalH) || logicalW <= 0 || logicalH <= 0) return 1
  const fit = Math.min(logicalW / 1040, logicalH / 700)
  const target = fit < 1 ? fit : 1 + (fit - 1) * 0.25
  const clamped = Math.min(1.35, Math.max(0.85, target))
  return Math.round(clamped * 20) / 20
}

async function autoUiZoom(): Promise<number> {
  try {
    const win = getCurrentWindow()
    const [size, factor] = await Promise.all([win.innerSize(), win.scaleFactor()])
    return computeAutoUiZoom(size.width, size.height, factor)
  } catch {
    return 1
  }
}

async function applyUiScale(): Promise<void> {
  const request = ++zoomRequest
  const pref = readUiScale()
  const zoom = pref === 'auto' ? await autoUiZoom() : Number(pref)
  // A resize can still be measuring Auto when the user picks a size.
  if (request !== zoomRequest) return
  if (!Number.isFinite(zoom) || Math.abs(zoom - targetZoom) < 0.001) return
  dispatchedRequest = request
  targetZoom = zoom
  try {
    await getCurrentWebview().setZoom(zoom)
    if (request < nativeRequest) return
    nativeRequest = request
    nativeZoom = zoom
  } catch {
    // A redraw at the same size can skip dispatch while this call is pending.
    if (request !== dispatchedRequest) return
  }
  // CSS multiplies the webview zoom. Remove it once native zoom catches up.
  document.documentElement.style.zoom = targetZoom === nativeZoom ? '' : String(targetZoom / nativeZoom)
}

function renderUiScaleControl(): string {
  const current = readUiScale()
  return renderChoices('ui-scale', 'size', 'Interface size', current, UI_SCALE_CHOICES.map(([value, label]) => ({ value, label })))
}

export { applyUiScale, computeAutoUiZoom, readUiScale, renderUiScaleControl, writeUiScale }
