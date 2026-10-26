/**
 * U9 / KTD16：拖 ticket 进终端的载荷与写入序列。
 *
 * - 树侧（TreePanel）onDragStart 写两类 dataTransfer：自定义
 *   `application/x-omt-node`（`{id, title}`）与 `text/plain` 兜底；
 * - 投放侧（TerminalPane）取载荷后先过滤 C0/C1 控制字符（含 CR、LF、ESC、
 *   DEL——标题是不可信数据），再以一次 bracketed paste
 *   （`ESC[200~` … `ESC[201~`）经 terminal_write 写入——拖放本身从不提交
 *   输入（不模拟回车）。
 */

/** 树节点拖拽的自定义 MIME（载荷形状 `{id, title}`）。 */
export const OMT_NODE_MIME = 'application/x-omt-node'

export interface NodeDropPayload {
  id: string
  title: string
}

/** 从 dataTransfer 提取节点载荷：自定义类型优先，`text/plain` 兜底（只当
 * id 用、标题空——纯文本拖拽无从知道标题）。 */
export function payloadFromDataTransfer(dataTransfer: DataTransfer): NodeDropPayload | null {
  const custom = dataTransfer.getData(OMT_NODE_MIME)
  if (custom) {
    try {
      const parsed = JSON.parse(custom) as { id?: unknown; title?: unknown }
      if (typeof parsed.id === 'string') {
        // F-TERM-36：id 也净化 + 白名单——自定义 MIME 可能来自任意拖拽源
        const id = sanitizeNodeId(parsed.id)
        if (id) {
          return { id, title: typeof parsed.title === 'string' ? parsed.title : '' }
        }
        return null
      }
    } catch {
      /* 损坏载荷走 text/plain 兜底 */
    }
  }
  const plain = dataTransfer.getData('text/plain')
  if (plain && plain.trim().length > 0) {
    // 纯文本兜底：第一个词须匹配 ticket ID 形态，否则拒收（外部任意文本
    // 不当 ID 写入）
    const id = sanitizeNodeId(plain.trim().split(/\s+/)[0] ?? '')
    return id ? { id, title: '' } : null
  }
  return null
}

/** 标题净化：剥掉 C0/C1 控制字符（含 CR/LF/ESC/DEL）。U+0080–U+009F 的 C1
 * 区、以及 U+0000–U+001F 与 U+007F 全部去掉——终端序列注入只能来自 id（受
 * 控格式）与净化后的标题。 */
export function sanitizeTitle(title: string): string {
  // eslint-disable-next-line no-control-regex
  return title.replace(/[\u0000-\u001f\u007f\u0080-\u009f]/g, '')
}

/** ticket ID 的形态白名单：字母数字开头，随后字母数字 / `-_`（TICKET-0084、
 * 短横线形态都接受）。F-TERM-36：id 与 text/plain 兜底都必须匹配——否则从
 * 外部应用拖入的任意文本（含 `ESC[201~^C^D`）会被当成 ID 写进终端。 */
const TICKET_ID_PATTERN = /^[A-Za-z0-9][A-Za-z0-9_-]*$/

/** id 净化 + 校验：先剥控制字符，再按形态白名单校验；不匹配返回 null。 */
export function sanitizeNodeId(raw: string): string | null {
  // eslint-disable-next-line no-control-regex
  const cleaned = raw.replace(/[\u0000-\u001f\u007f\u0080-\u009f]/g, '')
  return TICKET_ID_PATTERN.test(cleaned) ? cleaned : null
}

/** 组装一次 bracketed paste 的写入内容：`ID（标题）`（标题为空时只有 ID）。
 * 结束标记 `ESC[201~` 由净后的标题无法提前拼出（控制字符已剥）。 */
export function bracketedPasteBytes(payload: NodeDropPayload): Uint8Array {
  const title = sanitizeTitle(payload.title)
  const text = title.length > 0 ? `${payload.id}（${title}）` : payload.id
  return new TextEncoder().encode(`\x1b[200~${text}\x1b[201~`)
}
