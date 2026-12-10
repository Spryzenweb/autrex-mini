// Autrex Mini: champion and skin data from CommunityDragon, skin files from the
// LeagueSkins library (only the skins it has can be picked).

// Opened in a plain browser (UI work): a stand-in backend
const invoke =
  window.__TAURI__?.core.invoke ??
  (async (cmd) =>
    ({
      state: { windows: true, gamePath: 'C:\\Riot Games\\League of Legends\\Game', applied: [], gameRunning: false, mods: [{ file: 'Arcade Map.fantome', name: 'Arcade Map', enabled: true }] },
      apply: { applied: ['(preview)'], failed: [] },
      restore: false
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

let champions = []
let current = null
let library = null // Set of repo paths, null while unknown (then every skin is offered)
const picks = new Map(JSON.parse(localStorage.getItem('picks') || '[]')) // championId -> pick
const champCache = new Map()

function savePicks() {
  localStorage.setItem('picks', JSON.stringify([...picks]))
  renderPicks()
  renderChampions()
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

const openUrl = (url) =>
  window.__TAURI__ ? invoke('plugin:opener|open_url', { url }).catch((e) => status(String(e), 'bad')) : window.open(url, '_blank')
document.querySelectorAll('[data-url]').forEach((a) => (a.onclick = () => openUrl(a.dataset.url)))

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
  $('applyLabel').textContent = n ? `Apply ${picks.size} skin${picks.size === 1 ? '' : 's'}${enabledMods() ? ` + ${enabledMods()} mod${enabledMods() > 1 ? 's' : ''}` : ''}` : 'Apply skins'
}

$('addMod').onclick = async () => {
  if (!window.__TAURI__) return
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

async function loadChampions() {
  const list = await fetch(`${CDRAGON}/v1/champion-summary.json`).then((r) => r.json())
  // Not the special modes' copies of a champion (60103: Jade_Ahri)
  champions = list.filter((c) => c.id > 0 && c.id < 10000).sort((a, b) => a.name.localeCompare(b.name))
  $('champCount').textContent = champions.length
  renderChampions()
}

function renderChampions() {
  const q = $('search').value.trim().toLowerCase()
  const ul = $('champions')
  ul.innerHTML = ''
  for (const c of champions) {
    if (q && !c.name.toLowerCase().includes(q)) continue
    const li = document.createElement('li')
    li.className = current?.id === c.id ? 'active' : ''
    li.innerHTML = `<img loading="lazy" src="${asset(c.squarePortraitPath)}" alt="">
      <div class="champ-text"><div class="champ-name"></div><div class="champ-sub"></div></div>`
    li.querySelector('.champ-name').textContent = c.name
    li.querySelector('.champ-sub').textContent = (c.roles || []).join(' · ')
    const pick = picks.get(c.id)
    if (pick) {
      const tag = document.createElement('span')
      tag.className = 'picked-tag'
      tag.textContent = pick.name
      li.appendChild(tag)
    }
    li.onclick = () => openChampion(c.id)
    ul.appendChild(li)
  }
}

async function openChampion(id) {
  current = champions.find((c) => c.id === id)
  renderChampions()
  $('skins').innerHTML = '<div class="empty">Loading…</div>'
  if (!champCache.has(id)) {
    champCache.set(id, await fetch(`${CDRAGON}/v1/champions/${id}.json`).then((r) => r.json()))
  }
  if (current?.id !== id) return
  const data = champCache.get(id)
  const base = data.skins.find((s) => s.isBase) || data.skins[0]
  const splash = asset(base?.uncenteredSplashPath || base?.splashPath)
  $('hero').style.backgroundImage = splash ? `url("${splash}")` : ''
  $('backdrop').style.backgroundImage = splash ? `url("${splash}")` : ''
  $('backdrop').classList.toggle('has-image', !!splash)
  $('heroName').textContent = data.name
  $('heroTitle').textContent = data.title ? data.title[0].toUpperCase() + data.title.slice(1) : ''
  document.querySelector('.eyebrow').textContent = `${data.skins.filter((s) => !s.isBase).length} skins`
  renderSkins(data)
}

function renderSkins(data) {
  const grid = $('skins')
  grid.innerHTML = ''
  const pick = picks.get(data.id)
  for (const skin of data.skins) {
    if (skin.isBase) continue
    const available = inLibrary(repoPath(data.id, skin.id))
    const card = document.createElement('div')
    card.className = 'card' + (pick?.skinId === skin.id ? ' selected' : '') + (available ? '' : ' missing')
    card.title = available ? skin.name : `${skin.name} (not in the skin library)`
    card.innerHTML = `<img loading="lazy" src="${asset(skin.tilePath || skin.uncenteredSplashPath)}" alt="">
      <span class="check">${CHECK}</span><div class="name"></div>`
    card.querySelector('.name').textContent = skin.name
    card.onclick = () => {
      if (!available) return
      if (pick?.skinId === skin.id && !pick.chromaId) picks.delete(data.id)
      else picks.set(data.id, { championId: data.id, champion: data.name, skinId: skin.id, chromaId: null, name: skin.name })
      savePicks()
      renderSkins(data)
    }
    if (pick?.skinId === skin.id && skin.chromas?.length) {
      const row = document.createElement('div')
      row.className = 'chromas'
      for (const ch of skin.chromas) {
        const ok = inLibrary(repoPath(data.id, skin.id, ch.id))
        const dot = document.createElement('span')
        const [a, b] = ch.colors?.length ? [ch.colors[0], ch.colors[1] || ch.colors[0]] : ['#888', '#888']
        dot.className = 'chroma' + (pick.chromaId === ch.id ? ' selected' : '') + (ok ? '' : ' missing')
        dot.style.background = `linear-gradient(135deg, ${a} 50%, ${b} 50%)`
        dot.title = ch.name
        dot.onclick = (e) => {
          e.stopPropagation()
          if (!ok) return
          const chromaId = pick.chromaId === ch.id ? null : ch.id
          picks.set(data.id, { ...pick, chromaId, name: chromaId ? ch.name : skin.name })
          savePicks()
          renderSkins(data)
        }
        row.appendChild(dot)
      }
      card.appendChild(row)
    }
    grid.appendChild(card)
  }
  if (!grid.children.length) grid.innerHTML = '<div class="empty">No skins</div>'
}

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
    el.querySelector('.pick-name').textContent = p.name
    el.querySelector('.pick-sub').textContent = p.champion || champions.find((c) => c.id === id)?.name || ''
    el.querySelector('.x').onclick = () => {
      picks.delete(id)
      savePicks()
      if (current?.id === id && champCache.has(id)) renderSkins(champCache.get(id))
    }
    box.appendChild(el)
  }
}

function setPatch(applied) {
  $('patch').className = applied.length ? 'patch on' : 'patch'
  $('patch').querySelector('span').textContent = applied.length ? `Patch on · ${applied.length} skin${applied.length > 1 ? 's' : ''}` : 'Patch off'
}

async function refreshState() {
  const s = await invoke('state')
  $('gamePath').textContent = s.gamePath || 'League of Legends not found: set its folder'
  $('gamePath').className = s.gamePath ? 'game-path' : 'game-path bad'
  setPatch(s.applied)
  renderMods(s.mods || [])
  if (!s.windows) status('Skins are applied on Windows only', 'bad')
  return s
}

$('search').oninput = renderChampions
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
  if (current && champCache.has(current.id)) renderSkins(champCache.get(current.id))
}
$('apply').onclick = async () => {
  if (!picks.size && !enabledMods()) return status('Pick a skin or turn on a custom mod', 'bad')
  $('apply').disabled = true
  status('Downloading and applying…', 'busy')
  try {
    const r = await invoke('apply', { picks: [...picks.values()] })
    setPatch(r.applied)
    status(r.failed.length ? `Applied ${r.applied.length} · left out: ${r.failed.join('; ')}` : `Applied ${r.applied.length} package${r.applied.length > 1 ? 's' : ''}`, r.failed.length ? 'busy' : 'ok')
  } catch (e) {
    status(String(e), 'bad')
  } finally {
    $('apply').disabled = false
  }
}
$('restore').onclick = async () => {
  try {
    const still = await invoke('restore')
    if (!still) setPatch([])
    status(still ? 'The game is running: skins come out when it closes' : 'Game files restored')
  } catch (e) {
    status(String(e), 'bad')
  }
}

renderPicks()
refreshState()
loadChampions().catch(() => status('Champion list could not be loaded (no internet?)', 'bad'))
fetch(MANIFEST)
  .then((r) => r.json())
  .then((m) => {
    library = new Set(m.files.map((f) => f[0]))
    if (current && champCache.has(current.id)) renderSkins(champCache.get(current.id))
  })
  .catch(() => {})
