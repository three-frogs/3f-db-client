import { invoke } from '@tauri-apps/api/core'
import { engines, escapeHtml as h } from './workspace.js'

export function openMcpPanel(profiles, activeId) {
  const dialog = document.createElement('dialog')
  dialog.className = 'mcp-panel'
  let selectedId = activeId
  let records = null
  let busy = false
  let status
  let error = ''

  function render() {
    const permissionScroll = dialog.querySelector('.mcp-permissions')?.scrollTop ?? 0
    const target = status?.targets.find(({ id }) => id === selectedId)
    const grants = new Set(status?.grants[target?.revision] ?? [])
    const name = (id) => profiles.find((profile) => profile.id === id)?.name ?? id
    const code = status?.endpoint ? `[mcp_servers.threef-db-client]\nurl = "${status.endpoint}"\nbearer_token_env_var = "THREEF_DB_MCP_TOKEN"` : ''
    dialog.innerHTML = `<header class="mcp-header"><h2>MCP 权限与审计</h2><button class="outline-btn" data-mcp="close">关闭</button></header>
      ${error ? `<p class="notice error" role="alert">${h(error)}</p>` : ''}
      ${status ? `<div class="mcp-controls">
        <button class="primary-btn" data-mcp="${status.endpoint ? 'stop' : 'start'}" ${busy ? 'disabled' : ''}>${status.endpoint ? '停止 MCP' : '启动 MCP'}</button>
        <label class="check-field"><input type="checkbox" data-mcp="audit" ${status.audit ? 'checked' : ''} ${busy ? 'disabled' : ''}>记录 agent 操作</label>
        <button class="outline-btn" data-mcp="records" ${busy ? 'disabled' : ''}>查看审计</button>
        ${status.endpoint ? '<button class="outline-btn" data-mcp="copy" >复制访问令牌</button>' : ''}
      </div>
      ${code ? `<details class="mcp-details"><summary>Codex 连接配置</summary><pre>${h(code)}</pre><p class="form-note">将令牌写入 Codex 进程的 THREEF_DB_MCP_TOKEN。每次启动服务都会生成新的地址和令牌。</p></details>` : ''}
      ${status.audit ? '<p class="form-note">审计包含请求参数、SQL 和命令。查询结果仅记录统计。</p>' : ''}
      <label class="mcp-target">授权目标<select data-mcp="target" ${busy || !status.targets.length ? 'disabled' : ''}>
        ${status.targets.length ? status.targets.map((item) => `<option value="${h(item.id)}" ${item.id === selectedId ? 'selected' : ''}>${h(name(item.id))} · ${h(engines[item.engine]?.label)} · ${h(item.database ?? '尚未选库')}</option>`).join('') : '<option>请先打开一个数据库连接</option>'}
      </select></label>
      <div class="mcp-permissions">${status.permissions.map((permission) => {
        const supported = target && (!permission.engines.length || permission.engines.includes(target.engine))
        const locked = busy || !status.endpoint || !supported || (!target?.database && permission.name !== 'db_list_databases')
        return `<label class="mcp-permission"><input type="checkbox" data-mcp="grant" value="${permission.name}" ${grants.has(permission.name) ? 'checked' : ''} ${locked ? 'disabled' : ''}>
          <span><strong>${permission.name}</strong><small>${h(permission.description)}</small></span></label>`
      }).join('')}</div>
      <details class="mcp-details"><summary>桌面端管理权限</summary><p class="form-note">连接的创建、编辑、删除、连接、断开和切库，系统文件选择、旧版配置导入以及 MCP 授权和审计设置均在桌面端操作。</p></details>
      ${records ? `<section class="mcp-details"><h3>最近审计记录</h3><p class="form-note">${h(status.audit_path)}</p><div class="mcp-records">${records.length ? records.map((record) => `<details><summary>${h(record.time)} · ${h(record.tool)} · ${record.phase === 'started' ? '开始' : record.success ? '成功' : '失败'}</summary><pre>${h(JSON.stringify(record, null, 2))}</pre></details>`).join('') : '<p>暂无记录</p>'}</div></section>` : ''}`
      : '<p class="form-note">正在读取 MCP 状态…</p>'}`
    const permissions = dialog.querySelector('.mcp-permissions')
    if (permissions) permissions.scrollTop = permissionScroll
  }

  async function run(work) {
    if (busy) return
    busy = true
    error = ''
    render()
    try {
      await work()
      status = await invoke('mcp_status')
      if (!status.targets.some(({ id }) => id === selectedId)) selectedId = status.targets[0]?.id
    } catch (failure) {
      error = String(failure?.message ?? failure)
    } finally {
      busy = false
      if (dialog.open) render()
    }
  }

  dialog.addEventListener('close', () => dialog.remove())
  dialog.addEventListener('click', (event) => {
    const action = event.target.closest('button')?.dataset.mcp
    if (action === 'close') dialog.close()
    if (action === 'start' || action === 'stop') run(() => invoke(`mcp_${action}`))
    if (action === 'records') run(async () => { records = await invoke('mcp_audit_records') })
    if (action === 'copy') run(() => navigator.clipboard.writeText(status.token))
  })
  dialog.addEventListener('change', (event) => {
    const action = event.target.dataset.mcp
    if (action === 'target') {
      selectedId = event.target.value
      render()
    }
    if (action === 'audit') {
      const enabled = event.target.checked
      run(() => invoke('mcp_audit', { enabled }))
    }
    if (action === 'grant') {
      const target = status.targets.find(({ id }) => id === selectedId)
      const tool = event.target.value
      const allow = event.target.checked
      run(() => invoke('mcp_grant', { revision: target.revision, tool, allow }))
    }
  })
  document.body.append(dialog)
  dialog.showModal()
  run(async () => {})
}
