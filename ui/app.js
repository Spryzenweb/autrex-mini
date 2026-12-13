// Autrex Mini: champion and skin data from CommunityDragon, skin files from the
// LeagueSkins library (only the skins it has can be picked).

const T = window.__TAURI__
// Opened in a plain browser (UI work): a stand-in backend
const invoke =
  T?.core.invoke ??
  (async (cmd) =>
    ({
      state: { windows: true, gamePath: 'C:\\Riot Games\\League of Legends\\Game', applied: [], gameRunning: false, othersDefault: true, mods: [{ file: 'Arcade Map.fantome', name: 'Arcade Map', enabled: true }] },
      apply: await new Promise((ok) => setTimeout(() => ok({ applied: ['Cyber Pop Akshan', 'Arcade Map'], failed: [], othersDefault: { placed: 172, total: 172 } }), 2200)),
      restore: false,
      set_others_default: null,
      settings: {
        windowSize: 'standard',
        sizes: [
          { id: 'compact', width: 1100, height: 700 },
          { id: 'standard', width: 1280, height: 800 },
          { id: 'large', width: 1440, height: 900 },
          { id: 'huge', width: 1640, height: 1020 }
        ],
        disk: { skins: 184e6, mods: 21e6, build: 9e6, backup: 0, total: 214e6, folder: 'C:\\Users\\you\\AppData\\Roaming\\autrex-mini' },
        applied: false,
        gameRunning: false
      }
    })[cmd])

const CDRAGON = 'https://raw.communitydragon.org/latest/plugins/rcp-be-lol-game-data/global/default'
const MANIFEST = 'https://raw.githubusercontent.com/Alban1911/LeagueSkins/manifest/manifest.json'

const $ = (id) => document.getElementById(id)
const asset = (p) => (p ? `${CDRAGON}/${p.replace(/^\/lol-game-data\/assets\//i, '').toLowerCase()}` : '')
const icon = (championId) => `${CDRAGON}/v1/champion-icons/${championId}.png`
const repoPath = (championId, skinId, chromaId) => {
  const champ = skinId >= 1000 ? Math.floor(skinId / 1000) : championId
  return chromaId ? `skins/${champ}/${skinId}/${chromaId}/${chromaId}.fantome` : `skins/${champ}/${skinId}/${skinId}.fantome`
}
const CHECK = '<svg viewBox="0 0 24 24"><path d="m5 12 5 5 9-10" /></svg>'
const reducedMotion = matchMedia('(prefers-reduced-motion: reduce)').matches

/** An image that fades in once decoded (no pop-in while scrolling). */
function fadeImg(img) {
  if (img.complete && img.naturalWidth) img.classList.add('ready')
  else {
    img.addEventListener('load', () => img.classList.add('ready'), { once: true })
    img.addEventListener('error', () => img.classList.add('ready', 'broken'), { once: true })
  }
  return img
}

let champions = []
let current = null
let library = null // Set of repo paths, null while unknown (then every skin is offered)
const picks = new Map(JSON.parse(localStorage.getItem('picks') || '[]')) // championId -> pick
const champCache = new Map() // championId -> Promise of its data

function savePicks() {
  localStorage.setItem('picks', JSON.stringify([...picks]))
  renderPicks()
  syncChampionTags()
}

let statusTimer = 0
function status(text, kind = 'ok') {
  const s = $('status')
  clearTimeout(statusTimer)
  s.className = `status ${kind}`
  s.querySelector('span').textContent = text
  // Shown while there is something to say, then gone (no standing "all good")
  if (kind !== 'busy') statusTimer = setTimeout(() => s.classList.add('hidden'), kind === 'bad' ? 9000 : 5000)
}

const openUrl = (url) => (T ? invoke('plugin:opener|open_url', { url }).catch((e) => status(String(e), 'bad')) : window.open(url, '_blank'))
document.querySelectorAll('[data-url]').forEach((a) => (a.onclick = () => openUrl(a.dataset.url)))

// ---- Window (frameless: our own strip, drag region and buttons) ----
const win = () => T?.window.getCurrentWindow()
$('winMin').onclick = () => win()?.minimize()
$('winClose').onclick = () => win()?.close()
;(T ? T.app.getVersion() : Promise.resolve('dev')).then((v) => {
  $('version').textContent = v
  $('aboutVersion').textContent = v
})

// ---- Custom mods ----
let mods = []
const enabledMods = () => mods.filter((m) => m.enabled).length
function renderMods(list) {
  if (list) mods = list
  const box = $('mods')
  box.innerHTML = ''
  if (!mods.length) box.innerHTML = '<div class="empty">Add your own .fantome or .zip mods: skins, maps, fonts, HUD.</div>'
  for (const m of mods) {
    const el = document.createElement('div')
    el.className = 'mod' + (m.enabled ? '' : ' off')
    el.innerHTML = `<button class="toggle${m.enabled ? ' on' : ''}" title="On / off"></button><span class="mod-name"></span><button class="x" title="Remove">×</button>`
    el.querySelector('.mod-name').textContent = m.name
    el.querySelector('.mod-name').title = m.file
    el.querySelector('.toggle').onclick = async () => {
      try {
        renderMods(await invoke('set_mod_enabled', { file: m.file, enabled: !m.enabled }))
      } catch (e) {
        status(String(e), 'bad')
      }
    }
    el.querySelector('.x').onclick = async () => {
      try {
        renderMods(await invoke('remove_mod', { file: m.file }))
      } catch (e) {
        status(String(e), 'bad')
      }
    }
    box.appendChild(el)
  }
  renderApplyLabel()
}

function renderApplyLabel() {
  const n = picks.size + enabledMods()
  $('applyLabel').textContent = n
    ? `Apply ${picks.size} skin${picks.size === 1 ? '' : 's'}${enabledMods() ? ` + ${enabledMods()} mod${enabledMods() > 1 ? 's' : ''}` : ''}`
    : othersDefault
      ? 'Apply default skins'
      : 'Apply skins'
}

/** "Everyone else on default skins" (kept by the app, applied with the rest). */
let othersDefault = false
function renderOthers() {
  $('othersToggle').classList.toggle('on', othersDefault)
  $('othersRow').classList.toggle('on', othersDefault)
  renderApplyLabel()
}
$('othersToggle').onclick = async () => {
  othersDefault = !othersDefault
  renderOthers()
  try {
    await invoke('set_others_default', { on: othersDefault })
    status(othersDefault ? 'Everyone else will show default skins after your next Apply' : 'Other players keep their skins after your next Apply', 'ok')
  } catch (e) {
    othersDefault = !othersDefault
    renderOthers()
    status(String(e), 'bad')
  }
}

$('addMod').onclick = async () => {
  if (!T) return
  try {
    const chosen = await invoke('plugin:dialog|open', {
      options: { multiple: true, directory: false, title: 'Add custom mods', filters: [{ name: 'Mods', extensions: ['fantome', 'zip'] }] }
    })
    const paths = (Array.isArray(chosen) ? chosen : chosen ? [chosen] : []).map((p) => (typeof p === 'string' ? p : p.path))
    if (!paths.length) return
    renderMods(await invoke('add_mods', { paths }))
    status(`Added ${paths.length} mod${paths.length > 1 ? 's' : ''}`)
  } catch (e) {
    status(String(e), 'bad')
  }
}

const inLibrary = (path) => !library || library.has(path)

// ---- Champions: the list is built once; search and picks only touch what changed ----
const champRows = new Map() // championId -> <li>

async function loadChampions() {
  const list = await fetch(`${CDRAGON}/v1/champion-summary.json`).then((r) => r.json())
  // Not the special modes' copies of a champion (60103: Jade_Ahri)
  champions = list.filter((c) => c.id > 0 && c.id < 10000).sort((a, b) => a.name.localeCompare(b.name))
  $('champCount').textContent = champions.length
  const ul = $('champions')
  const frag = document.createDocumentFragment()
  for (const c of champions) {
    const li = document.createElement('li')
    li.innerHTML = `<img loading="lazy" decoding="async" src="${asset(c.squarePortraitPath)}" alt="">
      <div class="champ-text"><div class="champ-name"></div><div class="champ-sub"></div></div><span class="picked-tag"></span>`
    fadeImg(li.querySelector('img'))
    li.querySelector('.champ-name').textContent = c.name
    li.querySelector('.champ-sub').textContent = (c.roles || []).join(' · ')
    li.dataset.name = c.name.toLowerCase()
    li.onclick = () => openChampion(c.id)
    // Its skins start loading while the pointer is on its way
    li.onpointerenter = () => champData(c.id).catch(() => {})
    champRows.set(c.id, li)
    frag.appendChild(li)
  }
  ul.replaceChildren(frag)
  syncChampionTags()
  filterChampions()
}

function filterChampions() {
  const q = $('search').value.trim().toLowerCase()
  for (const li of champRows.values()) li.hidden = !!q && !li.dataset.name.includes(q)
}

function syncChampionTags() {
  for (const [id, li] of champRows) {
    const pick = picks.get(id)
    const tag = li.querySelector('.picked-tag')
    tag.textContent = pick ? pick.name : ''
    tag.hidden = !pick
    li.classList.toggle('active', current?.id === id)
  }
}

function champData(id) {
  if (!champCache.has(id)) {
    const p = fetch(`${CDRAGON}/v1/champions/${id}.json`).then((r) => {
      if (!r.ok) throw new Error(`HTTP ${r.status}`)
      return r.json()
    })
    p.catch(() => champCache.delete(id))
    champCache.set(id, p)
  }
  return champCache.get(id)
}

async function openChampion(id) {
  current = champions.find((c) => c.id === id)
  syncChampionTags()
  const grid = $('skins')
  if (!grid.querySelector('.card')) grid.innerHTML = '<div class="skeleton"></div>'.repeat(6)
  grid.classList.add('loading')
  let data
  try {
    data = await champData(id)
  } catch {
    grid.classList.remove('loading')
    grid.innerHTML = '<div class="empty">Skins could not be loaded (no internet?)</div>'
    return
  }
  if (current?.id !== id) return
  grid.classList.remove('loading')
  const base = data.skins.find((s) => s.isBase) || data.skins[0]
  const splash = asset(base?.uncenteredSplashPath || base?.splashPath)
  // Shown when the splash is decoded, so the hero swaps in one step
  const show = () => {
    if (current?.id !== id) return
    $('hero').style.backgroundImage = splash ? `url("${splash}")` : ''
    $('backdrop').style.backgroundImage = splash ? `url("${splash}")` : ''
    $('backdrop').classList.toggle('has-image', !!splash)
  }
  if (splash) {
    const pre = new Image()
    pre.src = splash
    pre.decode().then(show, show)
  } else show()
  $('heroName').textContent = data.name
  $('heroTitle').textContent = data.title ? data.title[0].toUpperCase() + data.title.slice(1) : ''
  document.querySelector('.eyebrow').textContent = `${data.skins.filter((s) => !s.isBase).length} skins`
  renderSkins(data)
  $('skins').closest('.stage').scrollTo({ top: 0, behavior: reducedMotion ? 'auto' : 'smooth' })
}

// ---- Skins: cards are built once per champion; picking only updates them ----
let cards = [] // [{ skin, card, available }]
let cardsFor = null

function renderSkins(data) {
  const grid = $('skins')
  cardsFor = data
  cards = []
  const frag = document.createDocumentFragment()
  let i = 0
  for (const skin of data.skins) {
    if (skin.isBase) continue
    const available = inLibrary(repoPath(data.id, skin.id))
    const card = document.createElement('div')
    card.className = 'card' + (available ? '' : ' missing')
    card.style.setProperty('--i', Math.min(i++, 12))
    card.title = available ? skin.name : `${skin.name} (not in the skin library)`
    card.innerHTML = `<div class="art"><img loading="lazy" decoding="async" src="${asset(skin.tilePath || skin.uncenteredSplashPath)}" alt=""></div>
      <span class="check">${CHECK}</span><div class="name"></div>`
    fadeImg(card.querySelector('img'))
    card.querySelector('.name').textContent = skin.name
    const entry = { skin, card, available }
    card.onclick = () => {
      if (!entry.available) return
      const pick = picks.get(data.id)
      if (pick?.skinId === skin.id && !pick.chromaId) picks.delete(data.id)
      else picks.set(data.id, { championId: data.id, champion: data.name, skinId: skin.id, chromaId: null, name: skin.name })
      savePicks()
      syncCards()
    }
    cards.push(entry)
    frag.appendChild(card)
  }
  if (!cards.length) grid.innerHTML = '<div class="empty">No skins</div>'
  else grid.replaceChildren(frag)
  syncCards()
}

function syncCards() {
  const data = cardsFor
  if (!data) return
  const pick = picks.get(data.id)
  for (const entry of cards) {
    const { skin, card } = entry
    // The library's list may arrive after the cards were made
    entry.available = inLibrary(repoPath(data.id, skin.id))
    card.title = entry.available ? skin.name : `${skin.name} (not in the skin library)`
    const selected = pick?.skinId === skin.id
    card.classList.toggle('selected', selected)
    card.classList.toggle('missing', !entry.available)
    let row = card.querySelector('.chromas')
    if (!selected || !skin.chromas?.length) {
      row?.remove()
      continue
    }
    if (!row) {
      row = document.createElement('div')
      row.className = 'chromas'
      for (const ch of skin.chromas) {
        const ok = inLibrary(repoPath(data.id, skin.id, ch.id))
        const dot = document.createElement('span')
        const [a, b] = ch.colors?.length ? [ch.colors[0], ch.colors[1] || ch.colors[0]] : ['#888', '#888']
        dot.className = 'chroma' + (ok ? '' : ' missing')
        dot.dataset.id = ch.id
        dot.style.background = `linear-gradient(135deg, ${a} 50%, ${b} 50%)`
        dot.title = ch.name
        dot.onclick = (e) => {
          e.stopPropagation()
          if (!ok) return
          const p = picks.get(data.id)
          const chromaId = p.chromaId === ch.id ? null : ch.id
          picks.set(data.id, { ...p, chromaId, name: chromaId ? ch.name : skin.name })
          savePicks()
          syncCards()
        }
        row.appendChild(dot)
      }
      card.appendChild(row)
    }
    for (const dot of row.children) dot.classList.toggle('selected', Number(dot.dataset.id) === pick.chromaId)
  }
}

// ---- Loadout ----
function renderPicks() {
  const box = $('picks')
  box.innerHTML = ''
  renderApplyLabel()
  if (!picks.size) {
    box.innerHTML = '<div class="empty">No skins picked yet</div>'
    return
  }
  for (const [id, p] of picks) {
    const el = document.createElement('div')
    el.className = 'pick'
    el.innerHTML = `<img src="${icon(id)}" alt=""><div class="pick-text"><div class="pick-name"></div><div class="pick-sub"></div></div>
      <button class="x" title="Remove">×</button>`
    fadeImg(el.querySelector('img'))
    el.querySelector('.pick-name').textContent = p.name
    el.querySelector('.pick-sub').textContent = p.champion || champions.find((c) => c.id === id)?.name || ''
    el.querySelector('.pick-text').onclick = () => openChampion(id)
    el.querySelector('.x').onclick = () => {
      picks.delete(id)
      savePicks()
      if (cardsFor?.id === id) syncCards()
    }
    box.appendChild(el)
  }
}

function setPatch(applied, fresh = false) {
  $('patch').className = applied.length ? 'patch on' + (fresh ? ' fresh' : '') : 'patch'
  $('patch').querySelector('span').textContent = applied.length ? `Patch on · ${applied.length} skin${applied.length > 1 ? 's' : ''}` : 'Patch off'
}

T?.event?.listen('apply-stage', (e) => {
  if (applying && e.payload === 'writing') $('applyLabel').textContent = 'Writing into the game files…'
})

async function refreshState() {
  const s = await invoke('state')
  $('gamePath').textContent = s.gamePath || 'League of Legends not found: set its folder'
  $('gamePath').title = s.gamePath || ''
  $('gamePath').className = s.gamePath ? 'game-path' : 'game-path bad'
  setPatch(s.applied)
  othersDefault = !!s.othersDefault
  renderMods(s.mods || [])
  renderOthers()
  if (!s.windows) status('Skins are applied on Windows only', 'bad')
  else if (s.crashed) {
    // The game closed right after it opened: most often a custom mod made for an older patch
    status(
      `The game closed ${s.crashed.secs}s after it started. ${s.mods?.some((m) => m.enabled) ? 'One of your custom mods may be outdated for this patch: turn them off one by one to find it.' : 'Try again, and if it happens again apply fewer skins at once.'}`,
      'bad'
    )
  }
  return s
}

let searchTimer = 0
$('search').oninput = () => {
  clearTimeout(searchTimer)
  searchTimer = setTimeout(filterChampions, 40)
}
$('search').onkeydown = (e) => {
  if (e.key !== 'Enter') return
  const first = [...champRows.entries()].find(([, li]) => !li.hidden)
  if (first) openChampion(first[0])
}
$('changePath').onclick = () => $('pathBox').classList.toggle('hidden')
$('savePath').onclick = async () => {
  try {
    await invoke('set_game_path', { path: $('pathInput').value })
    $('pathBox').classList.add('hidden')
    await refreshState()
    status('Game folder saved')
  } catch (e) {
    status(String(e), 'bad')
  }
}
$('clear').onclick = () => {
  picks.clear()
  savePicks()
  syncCards()
}
let applying = false
$('apply').onclick = async () => {
  if (!picks.size && !enabledMods() && !othersDefault) return status('Pick a skin or turn on a custom mod', 'bad')
  const btn = $('apply')
  btn.disabled = true
  btn.classList.add('working')
  // With nothing to download the writing starts right away; otherwise the
  // backend says when the downloads are done ("apply-stage"), so a slow
  // download is not shown as writing
  $('applyLabel').textContent = picks.size ? 'Downloading skins…' : 'Writing into the game files…'
  applying = true
  $('status').classList.add('hidden')
  try {
    const r = await invoke('apply', { picks: [...picks.values()] })
    setPatch(r.applied, true)
    showApplied(r)
  } catch (e) {
    status(String(e), 'bad')
    btn.classList.add('shake')
    setTimeout(() => btn.classList.remove('shake'), 500)
  } finally {
    applying = false
    btn.disabled = false
    btn.classList.remove('working')
    renderApplyLabel()
  }
}

/** The big "done" card: what went in, what was left out, what to do next. */
function showApplied(r) {
  const list = $('appliedList')
  list.innerHTML = ''
  const byName = new Map([...picks.values()].map((p) => [p.name, p]))
  r.applied.forEach((name, i) => {
    const chip = document.createElement('div')
    chip.className = 'applied-chip'
    chip.style.setProperty('--i', i)
    const p = byName.get(name)
    chip.innerHTML = p ? `<img src="${icon(p.championId)}" alt="">` : '<span class="mod-dot"></span>'
    if (p) fadeImg(chip.querySelector('img'))
    chip.append(document.createTextNode(name))
    list.appendChild(chip)
  })
  if (r.othersDefault) {
    const chip = document.createElement('div')
    chip.className = 'applied-chip others-chip'
    chip.style.setProperty('--i', r.applied.length)
    chip.innerHTML = '<span class="mod-dot"></span>'
    chip.append(document.createTextNode(`Everyone else on default skins · ${r.othersDefault.placed} champions`))
    list.appendChild(chip)
  }
  const n = r.applied.length
  $('appliedTitle').textContent = r.failed.length ? `${n} of ${n + r.failed.length} applied` : n === 1 ? 'Skin applied' : 'Skins applied'
  $('appliedSub').textContent = n
    ? `${n} package${n === 1 ? ' is' : 's are'} now in the game files. You'll see ${n === 1 ? 'it' : 'them'} in your next match.`
    : 'Other players will show their default skins in your next match.'
  if (!n && !r.failed.length) $('appliedTitle').textContent = 'Default skins applied'
  $('appliedLeft').classList.toggle('hidden', !r.failed.length)
  $('appliedLeft').textContent = r.failed.length ? `Left out: ${r.failed.join('; ')}` : ''
  const el = $('applied')
  el.classList.toggle('partial', !!r.failed.length)
  el.classList.remove('hidden')
  requestAnimationFrame(() => el.classList.add('open'))
  $('appliedOk').focus()
}
function hideApplied() {
  const el = $('applied')
  el.classList.remove('open')
  setTimeout(() => !el.classList.contains('open') && el.classList.add('hidden'), 220)
}
$('appliedOk').onclick = hideApplied
$('applied').onclick = (e) => e.target === $('applied') && hideApplied()
addEventListener('keydown', (e) => e.key === 'Escape' && hideApplied())

$('restore').onclick = async () => {
  try {
    const still = await invoke('restore')
    if (!still) setPatch([])
    status(still ? 'The game is running: skins come out when it closes' : 'Game files restored')
  } catch (e) {
    status(String(e), 'bad')
  }
}

// ---- Theme and snow ----
const theme = () => document.documentElement.dataset.theme
function setTheme(t) {
  document.documentElement.dataset.theme = t
  localStorage.setItem('theme', t)
  syncSettingsTheme()
  snow.update()
}
const snowOn = () => localStorage.getItem('snow') !== 'off'

const snow = (() => {
  const canvas = $('snow')
  const ctx = canvas.getContext('2d')
  let flakes = []
  let raf = 0
  let last = 0
  const resize = () => {
    const dpr = Math.min(devicePixelRatio || 1, 2)
    canvas.width = innerWidth * dpr
    canvas.height = innerHeight * dpr
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0)
    const n = Math.round((innerWidth * innerHeight) / 22000)
    flakes = Array.from({ length: n }, () => ({
      x: Math.random() * innerWidth,
      y: Math.random() * innerHeight,
      r: 0.6 + Math.random() * 1.9,
      s: 12 + Math.random() * 30, // px per second
      w: Math.random() * Math.PI * 2,
      o: 0.25 + Math.random() * 0.5
    }))
  }
  const frame = (t) => {
    const dt = Math.min(0.05, (t - (last || t)) / 1000)
    last = t
    ctx.clearRect(0, 0, innerWidth, innerHeight)
    for (const f of flakes) {
      f.y += f.s * dt
      f.w += dt * 0.8
      f.x += Math.sin(f.w) * 8 * dt
      if (f.y > innerHeight + 4) {
        f.y = -4
        f.x = Math.random() * innerWidth
      }
      ctx.globalAlpha = f.o
      ctx.beginPath()
      ctx.arc(f.x, f.y, f.r, 0, Math.PI * 2)
      ctx.fill()
    }
    raf = requestAnimationFrame(frame)
  }
  const running = () => theme() === 'winter' && snowOn() && !reducedMotion && !document.hidden
  const update = () => {
    cancelAnimationFrame(raf)
    raf = 0
    last = 0
    const on = running()
    canvas.classList.toggle('on', on)
    if (!on) return ctx.clearRect(0, 0, canvas.width, canvas.height)
    if (!flakes.length) resize()
    ctx.fillStyle = '#ffffff'
    raf = requestAnimationFrame(frame)
  }
  addEventListener('resize', () => {
    resize()
    ctx.fillStyle = '#ffffff'
  })
  document.addEventListener('visibilitychange', update)
  return { update }
})()

// ---- Settings ----
const fmtBytes = (n) => {
  if (!n) return '0 MB'
  if (n < 1e6) return `${Math.max(1, Math.round(n / 1e3))} KB`
  if (n < 1e9) return `${(n / 1e6).toFixed(n < 1e8 ? 1 : 0)} MB`
  return `${(n / 1e9).toFixed(2)} GB`
}
const SIZE_NAMES = { compact: 'Compact', standard: 'Standard', large: 'Large', huge: 'Extra large' }
let startSize = null

function syncSettingsTheme() {
  for (const b of $('themeSeg').children) b.classList.toggle('on', b.dataset.theme === theme())
  $('snowToggle').classList.toggle('on', snowOn())
  $('snowRow').classList.toggle('hidden', theme() !== 'winter')
}

async function loadSettings() {
  const s = await invoke('settings')
  startSize ??= s.windowSize
  const box = $('sizes')
  box.innerHTML = ''
  for (const z of s.sizes) {
    const b = document.createElement('button')
    b.className = 'size' + (z.id === s.windowSize ? ' on' : '')
    const k = 34 / 1640
    b.innerHTML = `<span class="size-shape" style="width:${Math.round(z.width * k)}px;height:${Math.round(z.height * k)}px"></span>
      <span class="size-name">${SIZE_NAMES[z.id] || z.id}</span><span class="size-dim">${z.width} × ${z.height}</span>`
    b.onclick = async () => {
      try {
        await invoke('set_window_size', { size: z.id })
        await loadSettings()
      } catch (e) {
        status(String(e), 'bad')
      }
    }
    box.appendChild(b)
  }
  $('sizeNote').classList.toggle('hidden', s.windowSize === startSize)
  $('restartNow').disabled = s.gameRunning
  $('restartNow').title = s.gameRunning ? 'Restart after your match' : ''
  const d = s.disk || {}
  $('dSkins').textContent = fmtBytes(d.skins)
  $('dMods').textContent = fmtBytes(d.mods)
  $('dBuild').textContent = fmtBytes(d.build)
  $('dBackup').textContent = fmtBytes(d.backup)
  $('dTotal').textContent = fmtBytes(d.total)
  document.querySelectorAll('[data-clear]').forEach((b) => (b.disabled = s.applied))
  $('openFolder').dataset.path = d.folder || ''
}

function openSettings() {
  syncSettingsTheme()
  $('settings').classList.remove('hidden')
  requestAnimationFrame(() => $('settings').classList.add('open'))
  $('settings').setAttribute('aria-hidden', 'false')
  loadSettings().catch((e) => status(String(e), 'bad'))
}
function closeSettings() {
  const el = $('settings')
  el.classList.remove('open')
  el.setAttribute('aria-hidden', 'true')
  setTimeout(() => !el.classList.contains('open') && el.classList.add('hidden'), 220)
}
$('openSettings').onclick = openSettings
document.querySelectorAll('#settings [data-close]').forEach((b) => (b.onclick = closeSettings))
addEventListener('keydown', (e) => e.key === 'Escape' && closeSettings())
for (const b of $('themeSeg').children) b.onclick = () => setTheme(b.dataset.theme)
$('snowToggle').onclick = (e) => {
  e.preventDefault()
  localStorage.setItem('snow', snowOn() ? 'off' : 'on')
  syncSettingsTheme()
  snow.update()
}
$('restartNow').onclick = async () => {
  try {
    const s = await invoke('settings')
    if (s.applied && !confirm('Skins are in the game files now. Restarting takes them out; press Apply again after. Restart?')) return
    await invoke('restart')
  } catch (e) {
    status(String(e), 'bad')
  }
}
document.querySelectorAll('[data-clear]').forEach(
  (b) =>
    (b.onclick = async () => {
      try {
        await invoke('clear_storage', { kind: b.dataset.clear })
        await loadSettings()
        status('Cleared')
      } catch (e) {
        status(String(e), 'bad')
      }
    })
)
$('openFolder').onclick = () => {
  const path = $('openFolder').dataset.path
  if (T && path) invoke('plugin:opener|open_path', { path }).catch((e) => status(String(e), 'bad'))
}

syncSettingsTheme()
snow.update()
renderPicks()
refreshState()
// Back from a game: the state is read again (the crash warning included)
window.addEventListener('focus', () => refreshState().catch(() => {}))
loadChampions().catch(() => status('Champion list could not be loaded (no internet?)', 'bad'))
fetch(MANIFEST)
  .then((r) => r.json())
  .then((m) => {
    library = new Set(m.files.map((f) => f[0]))
    syncCards()
  })
  .catch(() => {})
