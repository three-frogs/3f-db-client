export const engines = {
  sqlite: { label: 'SQLite', badge: 'SQ', tone: 'amber', editor: 'SQL 编辑器' },
  mysql: { label: 'MySQL', badge: 'MY', tone: 'blue', port: 3306, editor: 'SQL 编辑器' },
  mariadb: { label: 'MariaDB', badge: 'MA', tone: 'blue', port: 3306, editor: 'SQL 编辑器' },
  postgres: { label: 'PostgreSQL', badge: 'PG', tone: 'blue', port: 5432, editor: 'SQL 编辑器' },
  sqlserver: { label: 'SQL Server', badge: 'MS', tone: 'red', port: 1433, editor: 'SQL 编辑器' },
  mongodb: { label: 'MongoDB', badge: '{}', tone: 'green', port: 27017, editor: 'MongoDB 命令' },
  redis: { label: 'Redis', badge: 'RD', tone: 'rose', port: 6379, editor: 'Redis 命令' }
}

const checkTable = { id: 'check', label: '检查表', detail: '检查当前表和索引', object: true }
const analyzeTable = { id: 'analyze', label: '更新统计信息', detail: '分析当前对象的分布', object: true }
const optimizeTable = { id: 'optimize', label: '优化表', detail: '重整当前表的存储', object: true }

export const tasks = {
  sqlite: [
    { id: 'integrity', label: '完整性检查', detail: '检查数据库页面和索引' },
    { id: 'analyze', label: '更新统计信息', detail: '分析数据库表和索引' },
    { id: 'vacuum', label: '回收空间', detail: '重建 SQLite 数据库文件' },
    { id: 'backup', label: '备份数据库', detail: '将数据库复制到新文件', argument: '备份文件完整路径' }
  ],
  mysql: [checkTable, analyzeTable, optimizeTable],
  mariadb: [checkTable, analyzeTable, optimizeTable],
  postgres: [
    analyzeTable,
    { id: 'vacuum', label: '清理表', detail: '回收无效行并更新统计信息', object: true },
    { id: 'reindex', label: '重建索引', detail: '重建当前表的索引', object: true }
  ],
  sqlserver: [
    { id: 'check', label: '完整性检查', detail: '运行 DBCC CHECKDB' },
    analyzeTable,
    { id: 'reorganize', label: '重组索引', detail: '整理当前表的索引页', object: true }
  ],
  mongodb: [
    { id: 'validate', label: '验证集合', detail: '检查集合中的文档和索引', object: true },
    { id: 'create_index', label: '创建索引', detail: '为当前集合添加索引', object: true, argument: '索引键 JSON，例如 {"createdAt": -1}' },
    { id: 'drop', label: '删除集合', detail: '删除当前集合及其所有文档', object: true }
  ],
  redis: [
    { id: 'expire', label: '设置一小时过期', detail: '将当前键的 TTL 设为 3,600 秒', object: true },
    { id: 'delete', label: '删除键', detail: '删除当前键及其值', object: true }
  ]
}

const storageKey = 'threef-data-studio.profiles'

export function readProfiles() {
  try {
    const profiles = JSON.parse(localStorage.getItem(storageKey) ?? '[]')
    if (!Array.isArray(profiles)) return []
    return profiles.filter((profile) => profile?.id && profile.id !== 'demo' && Object.hasOwn(engines, profile.engine))
  } catch {
    return []
  }
}

export function saveProfiles(profiles) {
  const saved = profiles.map(({ id, name, engine, host, port, database, username, tls, path, createFile, encrypted }) =>
    ({ id, name, engine, host, port, database, username, tls, path, createFile, encrypted }))
  localStorage.setItem(storageKey, JSON.stringify(saved))
}

export function escapeHtml(value) {
  const replacements = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }
  return String(value ?? '').replace(/[&<>"']/g, (character) => replacements[character])
}

export function exampleQuery(profile, object) {
  if (profile.engine === 'mongodb') {
    return JSON.stringify(object ? { find: object.name, limit: 50 } : { ping: 1 }, null, 2)
  }
  if (profile.engine === 'redis') return 'PING'
  if (!object && profile.id === 'demo') return 'SELECT *\nFROM orders\nORDER BY created_at DESC\nLIMIT 50;'
  if (!object) return 'SELECT 1;'
  const tick = String.fromCharCode(96)
  const [left, right] = profile.engine === 'sqlserver' ? ['[', ']']
    : ['mysql', 'mariadb'].includes(profile.engine) ? [tick, tick] : ['"', '"']
  const target = [object.schema, object.name].filter(Boolean)
    .map((part) => left + part.replaceAll(right, right + right) + right).join('.')
  return profile.engine === 'sqlserver' ? `SELECT TOP (50) *\nFROM ${target};` : `SELECT *\nFROM ${target}\nLIMIT 50;`
}

export function csvText(grid) {
  return [grid.columns, ...grid.rows].map((row) => row.map((cell) => {
    const value = typeof cell === 'object' && cell !== null ? JSON.stringify(cell) : String(cell ?? '')
    return '"' + value.replaceAll('"', '""') + '"'
  }).join(',')).join('\r\n')
}

export function downloadCsv(grid) {
  if (!grid?.columns.length) return
  const url = URL.createObjectURL(new Blob(['\ufeff', csvText(grid)], { type: 'text/csv;charset=utf-8' }))
  const link = document.createElement('a')
  link.href = url
  link.download = '3f-data-export.csv'
  document.body.append(link)
  link.click()
  link.remove()
  setTimeout(() => URL.revokeObjectURL(url), 1000)
}
