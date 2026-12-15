import { invoke } from '@tauri-apps/api/core'
import { engines, tasks, readProfiles, saveProfiles, exampleQuery, downloadCsv, escapeHtml as h } from './workspace.js'
import './style.css'
import { openMcpPanel } from './mcp.js'

const app = document.querySelector('#app')
const profiles = [
  { id: 'demo', name: 'SQLite 演示库', engine: 'sqlite', path: ':memory:' },
  ...readProfiles()
]
const sessions = new Map()
const passwords = new Map()
let active = profiles[0]
let busy = false
let error = ''
let message = ''
let legacyAvailable = false
let settingsOpen = false
let settingsActive = false

function session(profile = active) {
  if (!sessions.has(profile.id)) {
    sessions.set(profile.id, {
      connected: false, expanded: false, databases: [], database: profile.database || '', objects: [], cursor: null,
      tabs: [{ id: 'catalog', type: 'catalog', title: '数据库对象' }], activeTab: 'catalog',
      filter: '', queryCount: 0
    })
  }
  return sessions.get(profile.id)
}

const badge = (profile) => `<span class="db-badge ${engines[profile.engine].tone}">${engines[profile.engine].badge}</span>`
const disabled = (condition) => condition ? 'disabled' : ''
const objectName = (object) => object.schema ? `${object.schema}.${object.name}` : object.name
const sameObject = (a, b) => a && b && a.schema === b.schema && a.name === b.name && a.key_token === b.key_token
const operation = (payload) => invoke('db_operation', { id: active.id, operation: payload })

function gridView(grid, empty) {
  if (!grid) return `<div class="empty-panel">${empty}</div>`
  const status = grid.columns.length ? `${grid.rows.length} 行` : grid.affected != null ? `影响 ${grid.affected} 行` : '执行完成'
  const valueText = (value) => value === null ? 'NULL' : typeof value === 'object' ? JSON.stringify(value) : String(value)
  return `${grid.columns.length ? `<div class="table-wrap" tabindex="0"><table><thead><tr>${grid.columns.map((column) => `<th scope="col">${h(column)}</th>`).join('')}</tr></thead><tbody>${grid.rows.map((row) => `<tr>${row.map((value) => `<td class="${value === null ? 'null-cell' : ''}" title="${h(valueText(value))}">${h(valueText(value))}</td>`).join('')}</tr>`).join('')}</tbody></table></div>` : ''}
    <div class="grid-status"><span>${status} · ${grid.elapsedMs} ms${grid.truncated ? ' · 还有未显示的结果' : ''}</span>${grid.columns.length ? '<button class="toolbar-btn" data-action="export">导出 CSV</button>' : ''}</div>`
}

function objectRows(current) {
  const filter = current.filter.toLowerCase()
  return current.objects.map((object, index) => ({ object, index }))
    .filter(({ object }) => objectName(object).toLowerCase().includes(filter))
    .map(({ object, index }) => `<tr><td><button class="object-link" data-action="object" data-index="${index}" ${disabled(busy)}>${h(object.name)}</button></td><td>${h(object.schema)}</td><td>${h(object.kind)}</td></tr>`)
    .join('') || '<tr><td colspan="3">没有匹配的对象</td></tr>'
}

function activePane(current) {
  return current.tabs.find((pane) => pane.id === current.activeTab) || current.tabs[0]
}

function catalogPanel(current) {
  return `<section class="content-card catalog-card">
    <div class="card-toolbar"><div class="object-title"><span class="table-icon">▦</span><div><h2>数据库对象</h2><p>${current.objects.length} 个对象</p></div></div>
    <div class="toolbar-actions"><input id="object-filter" class="object-filter" type="search" aria-label="过滤数据库对象" placeholder="过滤对象…" value="${h(current.filter)}" ${disabled(busy)}>
    <button class="outline-btn" data-action="maintenance-tab" ${disabled(busy)}>维护工具</button></div></div>
    <div class="table-wrap" tabindex="0"><table><thead><tr><th scope="col">名称</th><th scope="col">架构</th><th scope="col">类型</th></tr></thead><tbody id="object-list">${objectRows(current)}</tbody></table></div>
    ${current.cursor !== null ? `<div class="grid-status"><button class="outline-btn" data-action="more" ${disabled(busy)}>加载更多键</button></div>` : ''}</section>`
}

function workspaceTabs(current) {
  const tabs = settingsOpen ? [...current.tabs, { id: 'settings', title: '设置' }] : current.tabs
  const selectedTab = settingsActive ? 'settings' : current.activeTab
  return `<nav class="tabs workspace-tabs" aria-label="工作区">${tabs.map((pane) => {
    const selected = pane.id === selectedTab
    return `<div class="workspace-tab ${selected ? 'active' : ''}">
      <button class="tab-title" data-action="workspace-tab" data-tab-id="${pane.id}" ${selected ? 'aria-current="page"' : ''} title="${h(pane.title)}" ${disabled(busy)}>${h(pane.title)}</button>
      ${pane.id !== 'catalog' ? `<button class="tab-close" data-action="close-tab" data-tab-id="${pane.id}" aria-label="关闭 ${h(pane.title)}" ${disabled(busy)}>×</button>` : ''}</div>`
  }).join('')}</nav>`
}

function workspacePanel(current, pane) {
  if (pane.type === 'catalog') return catalogPanel(current)
  if (pane.type === 'query') return queryPanel(current, pane)
  if (pane.type === 'maintenance') return maintenancePanel(current, pane)
  return dataPanel(pane)
}

function dataPanel(pane) {
  const count = pane.data?.rows.length ?? 0
  return `<section class="content-card">
    <div class="card-toolbar"><div class="object-title"><span class="table-icon">▤</span><div><h2>${h(pane.object?.name ?? '数据浏览')}</h2><p>${h(pane.object?.kind ?? '')}</p></div></div>
    <div class="toolbar-actions">
    ${active.engine !== 'redis' ? `<button class="outline-btn" data-action="object-view" aria-pressed="${pane.view === 'structure'}" ${disabled(busy)}>${pane.view === 'structure' ? '查看数据' : '查看结构'}</button>` : ''}
    <button class="outline-btn" data-action="maintenance-tab" ${disabled(busy)}>维护工具</button>
    ${pane.view === 'data' && active.engine === 'sqlite' && pane.object.kind === 'table' ? `<button class="toolbar-btn" data-action="insert" ${disabled(busy)}>＋ 插入行</button>` : ''}
    ${pane.view === 'data' && active.engine !== 'redis' ? `<label class="page-size">每页 <select id="page-size" ${disabled(busy)}>${[25, 50, 100, 200].map((size) => `<option ${size === pane.limit ? 'selected' : ''}>${size}</option>`).join('')}</select></label>` : ''}</div></div>
    ${gridView(pane[pane.view], busy ? '正在加载…' : '暂无结果，可点击刷新重试。')}
    ${pane.view === 'data' && pane.data && active.engine !== 'redis' ? `<div class="pagination"><span>${count ? `${pane.offset + 1}–${pane.offset + count} 行` : '0 行'}</span><div><button class="outline-btn" data-action="previous" ${disabled(busy || pane.offset === 0)}>上一页</button><button class="outline-btn" data-action="next" ${disabled(busy || !pane.data.truncated)}>下一页</button></div></div>` : ''}</section>`
}

function queryPanel(current, pane) {
  return `<section class="query-layout">
    <div class="query-editor"><div class="editor-toolbar"><strong>${engines[active.engine].editor}</strong><button class="run-btn" data-action="run" ${disabled(busy || !current.connected)}>执行 <kbd>Ctrl + Enter</kbd></button></div>
    <div class="editor-body"><textarea id="query-editor" aria-label="${engines[active.engine].editor}" spellcheck="false" ${disabled(busy)}>${h(pane.query)}</textarea></div>
    <div class="query-status"><span>${busy ? '正在执行…' : active.engine === 'redis' ? '含空格的参数请使用 JSON 字符串数组' : '选中文本后可单独执行'}</span><span>最多显示 1,000 行</span></div></div>
    <div class="query-result"><div class="result-head"><strong>查询结果</strong></div>${gridView(pane.result, '执行查询后显示结果。')}</div></section>`
}

function maintenancePanel(current, pane) {
  return `<section class="maintenance"><div class="maintenance-grid">${(tasks[active.engine] ?? []).map((task) => `<button class="maintenance-card" data-action="maintain" data-task="${task.id}" ${disabled(busy || !current.connected || (task.object && !pane.object))}><span class="maintenance-icon">⚙</span><span><strong>${task.label}</strong><small>${task.detail}</small></span></button>`).join('')}</div>
    ${pane.result ? `<div class="content-card">${gridView(pane.result, '')}</div>` : ''}</section>`
}

function connectionRow(profile, index) {
  const { connected, expanded, databases, database } = session(profile)
  const selected = profile === active
  return `<li class="connection-entry">
    <button class="connection ${selected ? 'selected' : ''}" data-action="toggle-connection" data-index="${index}" aria-expanded="${expanded}" ${disabled(busy)}>
      <span class="chevron" aria-hidden="true">${expanded ? '▾' : '▸'}</span>${badge(profile)}<span class="connection-copy"><strong>${h(profile.name)}</strong><small>${engines[profile.engine].label}</small></span><i class="dot ${connected ? 'online' : 'offline'}"></i>
    </button>
    ${expanded && databases.length ? `<ul class="database-list" aria-label="${h(profile.name)}的数据库">${databases.map((name, databaseIndex) => {
      const isCurrent = selected && name === database
      return `<li><button class="database-row ${isCurrent ? 'selected' : ''}" data-action="select-database" data-index="${index}" data-database-index="${databaseIndex}" ${isCurrent ? 'aria-current="true"' : ''} ${disabled(busy)} title="${h(name)}">${h(name)}</button></li>`
    }).join('')}</ul>` : ''}
    ${expanded && connected && !databases.length ? '<p class="side-empty">没有可用数据库</p>' : ''}
    </li>`
}

function settingsPanel() {
  return `<section class="content-card" aria-label="设置">
    <div class="settings-row">
      <div><h2>导入旧版连接</h2><p>${legacyAvailable ? '从旧版配置库恢复已保存的连接。' : '未找到旧版连接配置。'}</p></div>
      <button type="button" class="outline-btn" data-action="import-legacy" ${disabled(busy || !legacyAvailable)}>导入</button>
    </div>
    <div class="settings-row">
      <div><h2>MCP 权限</h2><p>管理 MCP 服务、数据库操作授权和审计。</p></div>
      <button type="button" class="outline-btn" data-action="mcp" ${disabled(busy)}>管理</button>
    </div>
  </section>`
}

function render() {
  const current = session()
  const pane = activePane(current)
  const connectionScroll = app.querySelector('.connection-list')?.scrollTop ?? 0
  const tabScroll = app.querySelector('.workspace-tabs')?.scrollLeft ?? 0
  app.innerHTML = `<div class="shell">
    <div class="workspace"><aside class="sidebar">
    <div class="side-head"><span>连接</span><button type="button" class="add-btn" data-action="add" aria-label="新建连接" title="新建连接" ${disabled(busy)}>＋</button></div>
    <ul class="connection-list" aria-label="数据库连接">${profiles.map(connectionRow).join('')}</ul>
    <button type="button" class="sidebar-settings" data-action="settings" ${settingsActive ? 'aria-current="page"' : ''} ${disabled(busy)}>设置</button>
    </aside><main class="main">${settingsActive ? '' : `<div class="breadcrumb">${badge(active)}<b>${h(active.name)}</b>${pane.object ? `<span class="chevron">›</span><strong>${h(objectName(pane.object))}</strong>` : ''}<div class="main-actions">
    ${active.id !== 'demo' ? `<button class="outline-btn" data-action="edit" ${disabled(busy)}>编辑连接</button>` : ''}
    ${current.connected ? `<button class="outline-btn" data-action="disconnect" ${disabled(busy)}>断开</button><button class="outline-btn" data-action="refresh" ${disabled(busy)}>↻ 刷新</button>` : `<button class="primary-btn" data-action="connect" ${disabled(busy)}>连接</button>`}
    ${current.connected && current.database ? `<button class="primary-btn" data-action="new-query" ${disabled(busy)}>＋ 新建查询</button>` : ''}</div></div>`}
    ${error ? `<div class="notice error" role="alert">${h(error)}</div>` : ''}${message ? `<div class="notice" role="status">${h(message)}</div>` : ''}
    ${settingsOpen || (current.connected && current.database) ? workspaceTabs(current) : ''}
    ${settingsActive ? settingsPanel() : current.connected && current.database ? workspacePanel(current, pane) : `<div class="content-card empty-panel">${current.connected ? (current.databases.length ? '请选择数据库。' : '没有可选择的数据库。可在连接配置中填写初始数据库名。') : '连接数据库后可以浏览对象并执行查询。'}</div>`}
    </main></div><footer class="statusbar" role="status"><span>${busy ? '处理中…' : '就绪'}</span><span class="status-right">UTF-8</span></footer></div>`
  app.querySelector('.connection-list').scrollTop = connectionScroll
  const tabs = app.querySelector('.workspace-tabs')
  if (tabs) {
    tabs.scrollLeft = tabScroll
    const selected = tabs.querySelector('.active')
    if (selected) {
      const bounds = tabs.getBoundingClientRect()
      const item = selected.getBoundingClientRect()
      if (item.left < bounds.left) tabs.scrollLeft += item.left - bounds.left
      else if (item.right > bounds.right) tabs.scrollLeft += item.right - bounds.right
    }
  }
}

function importLegacyProfiles() {
  openDialog(`<form><h2>导入旧版连接</h2><label>旧版配置库密码<input type="password" name="password" required autofocus></label>
    <div class="dialog-actions"><button type="button" class="outline-btn" data-cancel>取消</button><button class="primary-btn" type="submit">导入</button></div></form>`, (data, dialog) => {
    dialog.close()
    run(async () => {
      const imported = await invoke('import_legacy_profiles', { password: data.get('password') })
      const ids = new Set(profiles.map((profile) => profile.id))
      const added = []
      for (const profile of imported) {
        if (!profile.id || ids.has(profile.id)) continue
        ids.add(profile.id)
        added.push(profile)
      }
      persist([...profiles.slice(1), ...added])
      profiles.push(...added)
      legacyAvailable = false
      message = added.length ? `已导入 ${added.length} 个连接` : '没有需要导入的连接'
    })
  })
}

function openDialog(content, onSubmit) {
  const dialog = document.createElement('dialog')
  dialog.innerHTML = content
  document.body.append(dialog)
  dialog.addEventListener('close', () => dialog.remove())
  dialog.addEventListener('submit', (event) => {
    event.preventDefault()
    onSubmit(new FormData(event.target), dialog)
  })
  dialog.querySelector('[data-cancel]').addEventListener('click', () => dialog.close())
  dialog.showModal()
  return dialog
}

function editProfile(profile) {
  const values = { engine: 'sqlite', name: '', host: '127.0.0.1', ...profile }
  const form = openDialog(`<form><h2>${profile ? '编辑连接' : '新建连接'}</h2>
    <label>名称<input name="name" maxlength="80" value="${h(values.name)}" required></label>
    <label>数据库类型<select name="engine">${Object.entries(engines).map(([id, engine]) => `<option value="${id}" ${id === values.engine ? 'selected' : ''}>${engine.label}</option>`).join('')}</select></label>
    <div id="profile-fields"></div><p class="form-note">连接配置保存在本机。密码和连接 URI 仅在当前应用会话中保留。</p>
    <div class="dialog-actions">${profile ? '<button type="button" class="outline-btn remove" data-remove>删除连接</button>' : ''}<button type="button" class="outline-btn" data-cancel>取消</button><button class="primary-btn" type="submit">保存并连接</button></div></form>`, (data, dialog) => {
    const item = Object.fromEntries(data)
    const id = profile?.id ?? crypto.randomUUID()
    const { password = '', uri = '', ...config } = item
    const next = { ...config, id, name: config.name.trim() || engines[config.engine].label }
    if (next.engine === 'sqlite') {
      next.path = next.path.trim()
      if (!next.path) {
        dialog.querySelector('[name="path"]').value = ''
        dialog.querySelector('form').reportValidity()
        return
      }
      next.createFile = Boolean(next.createFile)
      next.encrypted = Boolean(password || next.encrypted)
    } else {
      next.host = next.host.trim()
      next.database = next.database.trim()
      next.port = Number(next.port || engines[next.engine].port)
      next.tls = Boolean(next.tls)
    }
    dialog.close()
    run(async () => {
      const updated = profiles.slice(1)
      if (profile) updated.splice(updated.indexOf(profile), 1, next)
      else updated.push(next)
      persist(updated)
      if (profile && session(profile).connected) await invoke('db_disconnect', { id })
      passwords.set(id, { password, uri: uri.trim() })
      sessions.delete(id)
      if (profile) profiles.splice(profiles.indexOf(profile), 1, next)
      else profiles.push(next)
      select(next)
      await connect()
    })
  })
  const engineChoice = form.querySelector('[name="engine"]')
  const fields = form.querySelector('#profile-fields')
  const secret = passwords.get(profile?.id) ?? {}
  function showFields() {
    const engine = engineChoice.value
    const selected = engine === values.engine ? values : { host: values.host }
    fields.innerHTML = engine === 'sqlite'
      ? `<div><label for="sqlite-path">SQLite 文件路径</label>
        <div class="file-field"><input id="sqlite-path" name="path" value="${h(selected.path)}" placeholder="C:\\data\\app.sqlite 或 :memory:" required><button type="button" class="outline-btn" data-pick-sqlite>浏览…</button></div>
        <p class="file-picker-error" role="alert" hidden></p></div>
        <label>文件密码（ChaCha20，可选）<input type="password" name="password" value="${h(engine === values.engine ? secret.password : '')}"></label>
        <label class="check-field"><input type="checkbox" name="encrypted" ${selected.encrypted ? 'checked' : ''}>已加密的 SQLite 文件</label>
        <label class="check-field"><input type="checkbox" name="createFile" ${selected.createFile ? 'checked' : ''}>文件不存在时创建</label>`
      : `<div class="form-grid"><label>主机<input name="host" value="${h(selected.host)}" placeholder="127.0.0.1"></label><label>端口<input type="number" min="1" max="65535" name="port" value="${selected.port || engines[engine].port}"></label></div>
        <label>${engine === 'redis' ? '初始数据库编号（可选）' : '初始数据库名（可选）'}<input name="database" value="${h(selected.database)}"></label>
        <div class="form-grid"><label>用户名<input name="username" value="${h(selected.username)}"></label><label>密码<input type="password" name="password" value="${h(engine === values.engine ? secret.password : '')}"></label></div>
        ${['mongodb', 'redis'].includes(engine) ? `<label>连接 URI（可选，优先于主机和认证字段）<input type="password" name="uri" value="${h(engine === values.engine ? secret.uri : '')}"></label>` : ''}
        <label class="check-field"><input type="checkbox" name="tls" ${selected.tls ? 'checked' : ''}>启用 TLS</label>`
  }
  engineChoice.addEventListener('change', showFields)
  showFields()
  fields.addEventListener('click', async (event) => {
    const button = event.target.closest('[data-pick-sqlite]')
    if (!button || button.disabled) return
    const input = fields.querySelector('#sqlite-path')
    const feedback = fields.querySelector('.file-picker-error')
    button.disabled = true
    feedback.hidden = true
    try {
      const path = await invoke('pick_sqlite_file')
      if (path !== null && form.open && input.isConnected) {
        input.value = path
        fields.querySelector('[name="createFile"]').checked = false
        input.focus()
      }
    } catch (failure) {
      feedback.textContent = String(failure?.message ?? failure)
      feedback.hidden = false
    } finally {
      button.disabled = false
    }
  })
  form.querySelector('[data-remove]')?.addEventListener('click', () => {
    if (!confirm(`删除连接配置“${profile.name}”？`)) return
    form.close()
    run(async () => {
      persist(profiles.slice(1).filter((item) => item !== profile))
      await invoke('db_disconnect', { id: profile.id })
      profiles.splice(profiles.indexOf(profile), 1)
      passwords.delete(profile.id)
      sessions.delete(profile.id)
      select(profiles[0])
      if (!session().connected) await connect()
    })
  })
}

function persist(saved = profiles.slice(1)) {
  saveProfiles(saved)
}

function select(profile) {
  active = profile
  settingsActive = false
}

async function catalog(append = false) {
  const current = session()
  if (!current.database) return
  const result = await operation({ action: 'catalog', cursor: append ? current.cursor : null })
  if (active.engine === 'redis') {
    const keys = append ? current.objects.concat(result.objects) : result.objects
    current.objects = [...new Map(keys.map((object) => [object.key_token, object])).values()]
  } else {
    current.objects = result.objects
  }
  current.cursor = result.next_cursor ?? null
}

async function loadDatabases() {
  const current = session()
  if (active.engine === 'sqlite') {
    current.databases = [current.database]
    return
  }
  try {
    const databases = await invoke('db_databases', { id: active.id })
    current.databases = [...new Set([...databases, ...(current.database ? [current.database] : [])])]
  } catch (failure) {
    if (current.database && !current.databases.includes(current.database)) current.databases.push(current.database)
    message = `无法列出数据库：${String(failure?.message ?? failure)}`
  }
}

async function openDatabase(database = null) {
  const current = session()
  const { id, name, ...config } = active
  current.database = await invoke('db_connect', { id, profile: { ...config, ...passwords.get(id) }, database })
  current.connected = true
}

function requestSqlitePassword() {
  return new Promise((resolve) => {
    const dialog = openDialog(`<form><h2>解锁 SQLite 文件</h2><p class="form-note">${h(active.name)}</p>
      <label>文件密码<input type="password" name="password" required autofocus></label>
      <div class="dialog-actions"><button type="button" class="outline-btn" data-cancel>取消</button><button class="primary-btn" type="submit">连接</button></div></form>`, (data, prompt) => {
      resolve(data.get('password'))
      prompt.close()
    })
    dialog.addEventListener('close', () => resolve(null), { once: true })
  })
}

async function connect() {
  const current = session()
  if (!current.connected) {
    if (active.engine === 'sqlite' && active.encrypted && !passwords.get(active.id)?.password) {
      const password = await requestSqlitePassword()
      if (password === null) return
      passwords.set(active.id, { password })
    }
    try {
      await openDatabase()
    } catch (failure) {
      if (active.engine === 'sqlite' && active.encrypted) passwords.delete(active.id)
      throw failure
    }
    await loadDatabases()
    current.expanded = true
    if (!current.database && current.databases.length === 1) await openDatabase(current.databases[0])
  }
  current.expanded = true
  await catalog()
}

async function switchDatabase(database) {
  const current = session()
  if (!database || database === current.database) return
  await openDatabase(database)
  active.database = database
  Object.assign(current, {
    objects: [], cursor: null, filter: '', queryCount: 0
  })
  current.tabs = [{ id: 'catalog', type: 'catalog', title: '数据库对象' }]
  current.activeTab = 'catalog'
  try { persist() } catch (failure) { message = `无法记住当前数据库：${String(failure?.message ?? failure)}` }
  await catalog()
}

async function selectObject(object) {
  if (!object) return
  const current = session()
  let pane = current.tabs.find((item) => item.type === 'table' && sameObject(item.object, object))
  if (!pane) {
    pane = { id: crypto.randomUUID(), type: 'table', title: objectName(object), object,
      view: 'data', offset: 0, limit: 50, data: null, structure: null }
    current.tabs.push(pane)
  }
  current.activeTab = pane.id
  if (pane.view === 'data' && !pane.data) await browse(pane, pane.offset)
}

async function browse(pane, offset, limit = pane.limit) {
  pane.data = await operation({ action: 'browse', object: pane.object, offset, limit })
  pane.offset = offset
  pane.limit = limit
}

function closeTab(current, id) {
  const index = current.tabs.findIndex((pane) => pane.id === id)
  if (index < 1) return
  current.tabs.splice(index, 1)
  if (current.activeTab === id) current.activeTab = current.tabs[index - 1].id
  render()
}

async function run(work) {
  if (busy) return
  busy = true
  error = ''
  message = ''
  render()
  try { await work() } catch (failure) { error = String(failure?.message ?? failure) }
  finally { busy = false; render() }
}

function runQuery() {
  const current = session()
  const pane = activePane(current)
  if (!current.connected || busy || pane.type !== 'query') return
  const editor = document.querySelector('#query-editor')
  const text = editor.value.slice(editor.selectionStart, editor.selectionEnd).trim() || editor.value.trim()
  if (!text) { editor.focus(); return }
  run(async () => {
    pane.result = null
    pane.result = await operation({ action: 'query', text })
  })
}

function maintain(pane, id) {
  const task = tasks[active.engine].find((item) => item.id === id)
  const object = pane.object
  openDialog(`<form><h2>${task.label}</h2><p class="form-note">${h(active.name)}${task.object ? ` · ${h(objectName(object))}` : ''} · ${task.detail}</p>
    ${task.argument ? `<label>${task.argument}<input name="argument" required></label>` : ''}
    <div class="dialog-actions"><button type="button" class="outline-btn" data-cancel>取消</button><button type="submit" class="primary-btn">执行</button></div></form>`, (data, dialog) => {
    dialog.close()
    run(async () => {
      pane.result = await operation({ action: 'maintain', task: task.id, object: task.object ? object : null, argument: data.get('argument') })
      if (['drop', 'delete'].includes(id)) {
        const current = session()
        current.tabs = current.tabs.filter((item) => item.type !== 'table' || !sameObject(item.object, object))
        pane.object = null
        pane.title = '维护工具'
        await catalog()
      }
    })
  })
}

function insertRow(pane) {
  const object = pane.object
  const dialog = openDialog(`<form><h2>插入行</h2><p class="form-note">${h(objectName(object))}</p>
    <label>列名与字段值（JSON 对象）<textarea class="json-input" name="values" rows="7" required>{}</textarea></label>
    <p class="form-note">省略的字段使用数据库默认值。支持字符串、数字、布尔值和 null。</p>
    <div id="insert-error" class="notice error" role="alert" hidden></div>
    <div class="dialog-actions"><button type="button" class="outline-btn" data-cancel>取消</button><button type="submit" class="primary-btn">插入</button></div></form>`, async (data, prompt) => {
    const buttons = [...prompt.querySelectorAll('button')]
    const feedback = prompt.querySelector('#insert-error')
    buttons.forEach((button) => { button.disabled = true })
    feedback.hidden = true
    try {
      const result = await operation({ action: 'insert', object, values: data.get('values') })
      prompt.close()
      await run(async () => {
        message = `已插入 ${result.affected} 行`
        await browse(pane, pane.offset)
      })
    } catch (failure) {
      feedback.textContent = String(failure?.message ?? failure)
      feedback.hidden = false
      buttons.forEach((button) => { button.disabled = false })
    }
  })
  dialog.addEventListener('cancel', (event) => {
    if (dialog.querySelector('[type="submit"]').disabled) event.preventDefault()
  })
}

app.addEventListener('click', (event) => {
  const button = event.target.closest('button[data-action]')
  if (!button || busy) return
  const current = session()
  const { action, index } = button.dataset
  switch (action) {
    case 'add': editProfile(); break
    case 'settings':
      settingsOpen = true
      settingsActive = true
      render()
      break
    case 'mcp': openMcpPanel(profiles, active.id); break
    case 'import-legacy': importLegacyProfiles(); break
    case 'edit': editProfile(active); break
    case 'toggle-connection': {
      const profile = profiles[Number(index)]
      const target = session(profile)
      if (target.expanded) {
        target.expanded = false
        render()
        break
      }
      run(async () => {
        if (profile !== active) select(profile)
        if (!target.connected) await connect()
        else target.expanded = true
      })
      break
    }
    case 'select-database':
      run(async () => {
        const profile = profiles[Number(index)]
        const target = session(profile)
        const database = target.databases[Number(button.dataset.databaseIndex)]
        select(profile)
        if (database !== target.database) await switchDatabase(database)
        else {
          target.activeTab = 'catalog'
          await catalog()
        }
      })
      break
    case 'connect': run(connect); break
    case 'disconnect': run(async () => {
      await invoke('db_disconnect', { id: active.id })
      sessions.delete(active.id)
    }); break
    case 'refresh': run(async () => {
      await loadDatabases()
      await catalog()
      const pane = activePane(current)
      if (pane.type !== 'table') return
      if (pane.view === 'structure') {
        pane.structure = await operation({ action: 'structure', object: pane.object })
      } else await browse(pane, pane.offset)
    }); break
    case 'more': run(() => catalog(true)); break
    case 'object': run(() => selectObject(current.objects[Number(index)])); break
    case 'previous': {
      const pane = activePane(current)
      run(() => browse(pane, Math.max(0, pane.offset - pane.limit)))
      break
    }
    case 'next': {
      const pane = activePane(current)
      run(() => browse(pane, pane.offset + pane.limit))
      break
    }
    case 'workspace-tab': {
      settingsActive = button.dataset.tabId === 'settings'
      if (settingsActive) {
        render()
        break
      }
      current.activeTab = button.dataset.tabId
      const pane = activePane(current)
      if (pane.type === 'table' && pane.view === 'data' && !pane.data) run(() => browse(pane, 0))
      else render()
      break
    }
    case 'close-tab':
      if (button.dataset.tabId === 'settings') {
        settingsOpen = false
        settingsActive = false
        render()
      } else closeTab(current, button.dataset.tabId)
      break
    case 'object-view': {
      const pane = activePane(current)
      run(async () => {
        pane.view = pane.view === 'structure' ? 'data' : 'structure'
        if (pane.view === 'structure' && !pane.structure) pane.structure = await operation({ action: 'structure', object: pane.object })
        if (pane.view === 'data' && !pane.data) await browse(pane, 0)
      })
      break
    }
    case 'maintenance-tab': {
      const pane = activePane(current)
      let maintenance = current.tabs.find((item) => item.type === 'maintenance' &&
        (pane.object ? sameObject(item.object, pane.object) : !item.object))
      if (!maintenance) {
        maintenance = { id: crypto.randomUUID(), type: 'maintenance',
          title: pane.object ? '维护 · ' + pane.object.name : '维护工具', object: pane.object, result: null }
        current.tabs.push(maintenance)
      }
      current.activeTab = maintenance.id
      render()
      break
    }
    case 'new-query':
      current.queryCount += 1
      current.tabs.push({ id: crypto.randomUUID(), type: 'query', title: '查询 ' + current.queryCount, query: exampleQuery(active, activePane(current).object), result: null })
      current.activeTab = current.tabs.at(-1).id
      render()
      document.querySelector('#query-editor').focus()
      break
    case 'run': runQuery(); break
    case 'insert': insertRow(activePane(current)); break
    case 'maintain': maintain(activePane(current), button.dataset.task); break
    case 'export': {
      const pane = activePane(current)
      downloadCsv(pane.type === 'table' ? pane[pane.view] : pane.result)
      break
    }
  }
})

app.addEventListener('input', (event) => {
  if (event.target.id === 'query-editor') activePane(session()).query = event.target.value
  if (event.target.id === 'object-filter') {
    session().filter = event.target.value
    const list = document.querySelector('#object-list')
    if (list) list.innerHTML = objectRows(session())
  }
})

app.addEventListener('change', (event) => {
  if (event.target.id !== 'page-size') return
  const limit = Number(event.target.value)
  const pane = activePane(session())
  run(() => browse(pane, 0, limit))
})

app.addEventListener('keydown', (event) => {
  if (event.target.id === 'query-editor' && (event.ctrlKey || event.metaKey) && event.key === 'Enter') {
    event.preventDefault()
    runQuery()
  }
})

if (window.__TAURI_INTERNALS__) {
  run(async () => {
    await connect()
    legacyAvailable = await invoke('legacy_config_exists').catch(() => false)
  })
} else render()
