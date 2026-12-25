/**
 * U8 / KTD15：内嵌终端面板。xterm.js（DOM 渲染器）实例按 execId 缓存
 * （terminalCache：切走隐藏不销毁、LRU ≤ 8，字节偏移也随实例走——
 * F-TERM-37），attach 后字节经 Channel 的 ArrayBuffer 送达、输入与 resize
 * 回传；R28 的状态条与「恢复会话」入口在顶部。
 *
 * 修复要点（阶段 B 评审）：
 * - F-TERM-25：onData / attachCustomKeyEventHandler 的 disposable 在 effect
 *   清理时释放——缓存实例复用不叠加监听（否则 M1→M2→M1 后按键双发）。
 * - F-TERM-27：挂载与防抖回调里先 fit() 再取尺寸——终端跟随面板尺寸，
 *   resize 不再恒 80×24。
 * - F-TERM-37/38：回放与快照期间暂停输入转发（ReplayEnd / SnapshotEnd 的
 *   **写回调**里恢复，控制序列走同一水位链）；重挂载用缓存偏移增量重连。
 * - F-TERM-30：write 回调落地后按批回报 terminal_ack（credit/ack 背压的
 *   前端半边）。
 * - F-TERM-39：attach 尝试计数进 effect 依赖——「接管」与重试真的重连。
 * - F-TERM-40：已结束的会话不再 attach（stale 被如实映射为终态），缓存
 *   无内容时读 `.screen` 只读回放。
 */
import { useEffect, useRef, useState } from 'react'
import { Channel } from '@tauri-apps/api/core'
import {
  desktopSettingsGet,
  terminalAck,
  terminalAttach,
  terminalDetach,
  terminalResize,
  terminalScreen,
  terminalWrite,
  type TerminalChannelMessage,
} from './bridge'
import { acquireTerminal, dropTerminal, hasContent, hideTerminal, noteOffset, offsetOf } from './terminalCache'
import { handleTerminalKey } from './terminalKeymap'
import { bracketedPasteBytes, payloadFromDataTransfer } from './dropPayload'

export type { TerminalConn } from './types'
import type { TerminalConn } from './types'

export interface TerminalPaneProps {
  execId: string
  harness: string
  /** 初始连接状态（重连场景由父级给出 reconnecting） */
  conn: TerminalConn
  exitInfo?: { code: number | null; killReason: string | null } | null
  /** R26：没有审批层的 harness（pi）——打开时的一次性提示 */
  approvalHint?: boolean
  /** KTD4：本次 exec 的角色——master 才展示 R21 的派发授权提示（takeover
   * 受嵌套闸门约束，不适用）；缺省按 master 处理（U13 之前只有 master） */
  role?: 'worker' | 'master' | 'takeover'
  /** R21/AE3：跳到全局设置（派发策略）的入口；未提供则不显示提示 */
  onOpenPolicySettings?: () => void
  onConnChange: (execId: string, conn: TerminalConn, exit?: { code: number | null; killReason: string | null }) => void
  /** 已结束/无法恢复时的「恢复会话」（U10 接真正的恢复流程） */
  onResumeSession?: (execId: string) => void
}

const RESIZE_DEBOUNCE_MS = 150
/** F-TERM-30：ack 按批回报的粒度（字节数） */
const ACK_BATCH_BYTES = 128 * 1024
/** F-TERM-138：一次 xterm write 的回调超过此时长仍未落地 = 实例已卡死。
 * xterm 6.0.0 解析中途抛错（如 resize 后 `lines.get(ybase+y)` 为
 * undefined）时 WriteBuffer 中断且不再调度，此后的 write 全部积压、屏幕
 * 永远不再更新。阈值留足后台窗口的定时器节流余量；误判的代价只是一次
 * 快照重连。 */
export const WRITE_STALL_MS = 10_000
/** F-TERM-138：越过宿主环形缓冲末端的偏移——宿主走快照路径（KTD3：
 * 快照 + 两次尺寸变化强制重绘）。无内容的新实例（应用重启、LRU 淘汰、
 * 卡死重建）用它 attach：整段原样回放的历史是按当时的窗口尺寸产生的，
 * 在新尺寸下重放会错位，而全屏 TUI 不会自行重绘。 */
export const SNAPSHOT_OFFSET = Number.MAX_SAFE_INTEGER

export function TerminalPane({
  execId,
  harness,
  conn,
  exitInfo,
  approvalHint,
  role,
  onOpenPolicySettings,
  onConnChange,
  onResumeSession,
}: TerminalPaneProps) {
  const hostRef = useRef<HTMLDivElement | null>(null)
  /** 快照输入暂停持续到 SnapshotEnd 的 xterm 写回调。 */
  const snapshotPausedRef = useRef(false)
  /** F-TERM-37：attach 起的回放暂停（ReplayEnd 落地解除）——与快照内容
   * 分开：回放的 Data 帧**仍推进偏移**（它们就是真实字节流），只是输入
   * 转发暂停；快照内容两者都冻结。 */
  const replayPausedRef = useRef(false)
  /** 连接代（F-TERM-31）：write/resize/detach/ack 都带上 */
  const generationRef = useRef(0)
  /** 写入水位链：上一块 write 回调落地后再写下一块 */
  const writeChainRef = useRef<Promise<void>>(Promise.resolve())
  /** ack 批量累计（F-TERM-30） */
  const ackPendingRef = useRef(0)
  /** F-TERM-138：在途 write 的发起时刻（回调落地清空）——看门狗据此判卡死 */
  const writeInFlightSinceRef = useRef<number | null>(null)
  const [status, setStatus] = useState<TerminalConn>(conn)
  const [exit, setExit] = useState(exitInfo ?? null)
  const [hintShown, setHintShown] = useState(approvalHint ?? false)
  /** R21/AE3：终端主 agent 的派发授权未开启——提示并指向派发策略设置。
   * 设置失败/未知不显示（提示是非阻塞的）；开启后不需要重启终端，
   * 下一次派发即生效，所以提示只在授权关闭期间常驻（可关掉）。 */
  const [dispatchOff, setDispatchOff] = useState(false)
  const [dispatchHintShown, setDispatchHintShown] = useState(true)
  const isMaster = (role ?? 'master') === 'master'
  /** R31：距时长上限的预警（宿主端 CapWarning 帧） */
  const [capNotice, setCapNotice] = useState<number | null>(null)
  /** F-TERM-39：attach 尝试计数——effect 依赖它，「接管」/重试真的重连 */
  const [attachAttempt, setAttachAttempt] = useState(0)
  /** F-TERM-40(3)：缓存无内容且已结束时的只读最后一屏 */
  const [screenText, setScreenText] = useState<string | null>(null)
  /** U9/KTD16：拖放高亮——只在已连接且非回放/快照恢复期接受投放 */
  const [dropArmed, setDropArmed] = useState(false)
  const statusRef = useRef(status)
  statusRef.current = status
  const exitRef = useRef(exit)
  exitRef.current = exit

  useEffect(() => {
    setStatus(conn)
  }, [conn])
  useEffect(() => {
    setExit(exitInfo ?? null)
  }, [exitInfo])

  // R21：主 agent 面板常驻提示（授权关闭期间）——每次挂载重读，开关后
  // 重新选中该 agent 即可见新状态
  useEffect(() => {
    if (!isMaster || !onOpenPolicySettings) return
    let cancelled = false
    void desktopSettingsGet()
      .then(view => { if (!cancelled) setDispatchOff(!view.settings.terminalMasterDispatch) })
      .catch(() => {/* 读取失败不阻塞终端 */}
      )
    return () => { cancelled = true }
  }, [isMaster, onOpenPolicySettings])

  const ended = status === 'exited' || status === 'failed' || status === 'unrecoverable'

  // 挂载：取缓存实例 + attach + 输入/尺寸回传。attachAttempt 递增触发重连。
  useEffect(() => {
    const host = hostRef.current
    if (!host) return
    const { terminal, fit } = acquireTerminal(execId, harness, host)

    const paused = () => snapshotPausedRef.current || replayPausedRef.current
    // F-TERM-25：disposable 在清理时释放——缓存实例复用不叠加监听
    const dataDisp = terminal.onData(data => {
      if (paused()) return
      const bytes = new TextEncoder().encode(data)
      void terminalWrite(execId, generationRef.current, bytes).catch(() => {/* 断开中——丢弃 */})
    })
    // xterm 6 的 attachCustomKeyEventHandler 不返回 disposable——用失效标志
    // 拦截：旧 effect 的 handler 直接交还 xterm（true = xterm 照常处理），
    // 不再自行发送
    let keyHandlerAlive = true
    terminal.attachCustomKeyEventHandler(event => {
      if (!keyHandlerAlive) return true
      const domEvent = event as KeyboardEvent & { type: 'keydown' | 'keypress' | 'keyup' }
      return handleTerminalKey(harness, {
        type: domEvent.type,
        key: domEvent.key,
        shiftKey: domEvent.shiftKey,
        ctrlKey: domEvent.ctrlKey,
        altKey: domEvent.altKey,
        metaKey: domEvent.metaKey,
      }, sequence => {
        if (paused()) return
        void terminalWrite(execId, generationRef.current, new TextEncoder().encode(sequence)).catch(() => {})
      })
    })

    // 写入水位链 + ack 批量回报（F-TERM-30：write 回调落地才写下一块，并
    // 按批回报已消费字节——后端据此实施丢 Data 换快照的背压）
    const writeChunk = (bytes: Uint8Array | string, onDone?: () => void) => {
      writeChainRef.current = writeChainRef.current.then(
        () =>
          new Promise<void>(resolve => {
            // F-TERM-87：ack 只计二进制写入——后端 sent 只累计 Data 字节，
            // 控制序列（字符串）计入会让 acked 超过 sent、水位变松
            const size = typeof bytes === 'string' ? 0 : bytes.byteLength
            writeInFlightSinceRef.current = Date.now()
            terminal.write(bytes, () => {
              writeInFlightSinceRef.current = null
              ackPendingRef.current += size
              if (ackPendingRef.current >= ACK_BATCH_BYTES) {
                const batch = ackPendingRef.current
                ackPendingRef.current = 0
                void terminalAck(execId, generationRef.current, batch).catch(() => {})
              }
              onDone?.()
              resolve()
            })
          }),
      )
    }
    const flushAck = () => {
      const batch = ackPendingRef.current
      if (batch > 0) {
        ackPendingRef.current = 0
        void terminalAck(execId, generationRef.current, batch).catch(() => {})
      }
    }

    const channel = new Channel<TerminalChannelMessage>()
    let channelCancelled = false
    // 偏移只在接收快照帧时冻结。SnapshotEnd 后的实时字节可能早于写回调到达。
    let receivingSnapshot = false
    channel.onmessage = message => {
      if (channelCancelled) return
      // Raw 帧 = ArrayBuffer（binary chunk）；Json 帧 = 带 `type` 字符串字
      // 段的对象。不用 instanceof ArrayBuffer——vitest/jsdom 双 realm 下两
      // 个 ArrayBuffer 构造器互不 instanceof。
      const isRaw =
        typeof message === 'object' &&
        message !== null &&
        typeof (message as { type?: unknown }).type !== 'string'
      if (isRaw) {
        const buffer = message as ArrayBuffer
        writeChunk(new Uint8Array(buffer))
        // 偏移推进只看快照内容标志——回放暂停期间的字节同样是真实流
        if (!receivingSnapshot) {
          noteOffset(execId, offsetOf(execId) + buffer.byteLength)
        }
        return
      }
      const control = message as { type: string; offset?: unknown; generation?: unknown; code?: unknown; killReason?: unknown; remainSec?: unknown }
      switch (control.type) {
        case 'hello':
          // F-TERM-51：Hello 恒为首条（后端保证）——回放起点；F-TERM-87：
          // 代号也从这里取（attach resolve 之前的 ack 不再带代 0 被拒，
          // 回放字节的 ack 重新有效）
          if (typeof control.offset === 'number') noteOffset(execId, control.offset)
          if (typeof control.generation === 'number') generationRef.current = control.generation
          break
        case 'replayEnd':
          // F-TERM-37：增量回放结束——恢复输入转发（回放里的 DA/DSR 查询
          // 已随回放写入，不再被应答）
          writeChunk('', () => { replayPausedRef.current = false })
          break
        case 'snapshotBegin':
          receivingSnapshot = true
          snapshotPausedRef.current = true
          // F-TERM-38：控制序列走同一水位链（绕过链会打乱同步更新语义）
          writeChunk('\x1b[?2026h')
          break
        case 'snapshotEnd':
          receivingSnapshot = false
          if (typeof control.offset === 'number') noteOffset(execId, control.offset)
          // F-TERM-38/85：解除暂停在**写回调**里——最后一屏真实落地后输入才
          // 恢复（此前固定 50ms，大快照时 DA 应答仍会被注入）。快照路径没有
          // ReplayEnd，回放暂停也在这里一并解除（否则快照 attach 后键盘
          // 输入永久失效）。
          writeChunk('\x1b[?2026l', () => {
            snapshotPausedRef.current = false
            replayPausedRef.current = false
            flushAck()
          })
          break
        case 'exit': {
          replayPausedRef.current = false
          const code = typeof control.code === 'number' ? control.code : null
          const killReason = typeof control.killReason === 'string' ? control.killReason : null
          // F-TERM-94：用户主动停止（killReason=user）与列表推导一致算正常
          // 退出；其余 killReason 与非零码都是异常
          const next: TerminalConn =
            killReason === 'user' || (code === 0 && killReason === null)
              ? 'exited'
              : 'failed'
          setExit({ code, killReason })
          setStatus(next)
          onConnChange(execId, next, { code, killReason })
          flushAck()
          break
        }
        case 'evicted':
          setStatus('evicted')
          onConnChange(execId, 'evicted')
          break
        case 'capWarning':
          setCapNotice(typeof control.remainSec === 'number' ? control.remainSec : 0)
          break
      }
    }

    // F-TERM-40(2)：已结束的会话不 attach（shim 的 socket 只保留 3s，重挂
    // 载只会得到 stale——被如实映射为终态，而不是「无法恢复」）
    const initialStatus = statusRef.current
    let cancelled = false
    if (initialStatus !== 'exited' && initialStatus !== 'failed') {
      // F-TERM-27：先 fit 拿到面板实际尺寸，attach 与 resize 都用它
      try { fit.fit() } catch { /* jsdom/隐藏容器下无害 */ }
      // F-TERM-37/90：attach 起即暂停输入转发——增量回放 / 快照里的 DA/DSR
      // 查询不得被 xterm 应答注入 agent；ReplayEnd / SnapshotEnd 的写回调
      // 里恢复（非正常到达的 stale/error/exit 路径就地恢复）。开头先复位：
      // 上一连接若在快照中途被踢，接管不能继承暂停（旧 channel 排队的
      // ReplayEnd 回调还可能提前解除新 attach 的暂停，也一并清掉）。
      snapshotPausedRef.current = false
      replayPausedRef.current = true
      void terminalAttach({
        execId,
        cols: Math.max(1, terminal.cols || 80),
        rows: Math.max(1, terminal.rows || 24),
        lastOffset: hasContent(execId) ? offsetOf(execId) : SNAPSHOT_OFFSET,
        channel,
      }).then(result => {
        if (result.status === 'attached' && cancelled) {
          // F-TERM-75：清理后才 resolve 的连接——按拿到的代关闭，不留给
          // 「已无人接收」的通道（其 evicted 事件也会被 channelCancelled 吞掉）
          void terminalDetach(execId, result.generation).catch(() => {})
          return
        }
        if (cancelled) return
        if (result.status === 'attached') {
          // F-TERM-70：不在此覆盖偏移——result.offset 是瞬时值，与 Channel 帧
          // 的到达顺序不定；起点由 Hello 帧携带（恒为首条）。
          generationRef.current = result.generation
          setStatus(current => (current === 'starting' || current === 'reconnecting' ? 'attached' : current))
          onConnChange(execId, 'attached')
          // F-TERM-76：attach 落定时按真实面板尺寸补一次 fit + resize——
          // 缓存未命中时挂载阶段的 fit 在未挂载容器上无效，attach 用的
          // 80×24 会把 PTY 钉死到下一次容器变化
          try { fit.fit() } catch { /* 无害 */ }
          void terminalResize(execId, generationRef.current, Math.max(1, terminal.cols), Math.max(1, terminal.rows)).catch(() => {})
        } else if (result.status === 'stale') {
          replayPausedRef.current = false
          // F-TERM-40(2)：shim 已死——对已结束的会话是终态（exitInfo 由父级
          // 从 exec 记录推导），对仍在跑的会话才是异常
          const known = exitRef.current
          const next: TerminalConn = known
            ? (known.killReason || (known.code !== null && known.code !== 0) ? 'failed' : 'exited')
            : 'unrecoverable'
          setStatus(next)
          onConnChange(execId, next)
        } else {
          replayPausedRef.current = false
          setStatus('unrecoverable')
          onConnChange(execId, 'unrecoverable')
        }
      }).catch(() => {
        replayPausedRef.current = false
        if (!cancelled) {
          setStatus('reconnecting')
          onConnChange(execId, 'reconnecting')
        }
      })
    } else if (!hasContent(execId)) {
      // F-TERM-40(3)：缓存无内容（重启 / LRU 淘汰）——读 .screen 回放最后一屏
      void terminalScreen(execId)
        .then(text => { setScreenText(typeof text === 'string' ? text : '') })
        .catch(() => setScreenText(''))
    }

    // resize 防抖 150ms——先 fit() 再上报（F-TERM-27）
    let resizeTimer: ReturnType<typeof setTimeout> | null = null
    const observer = new ResizeObserver(() => {
      if (resizeTimer !== null) clearTimeout(resizeTimer)
      resizeTimer = setTimeout(() => {
        resizeTimer = null
        try { fit.fit() } catch { /* 无害 */ }
        void terminalResize(execId, generationRef.current, Math.max(1, terminal.cols), Math.max(1, terminal.rows)).catch(() => {})
      }, RESIZE_DEBOUNCE_MS)
    })
    observer.observe(host)

    // F-TERM-138：写入看门狗——实例卡死后丢弃（缓存里的坏实例重连也救不
    // 回来），写链与 ack 归零，以快照重新 attach 到一个新实例
    const watchdog = setInterval(() => {
      const since = writeInFlightSinceRef.current
      if (since === null || Date.now() - since <= WRITE_STALL_MS) return
      writeInFlightSinceRef.current = null
      writeChainRef.current = Promise.resolve()
      ackPendingRef.current = 0
      try { dropTerminal(execId) } catch { /* 坏实例 dispose 抛错也不影响重建 */ }
      setAttachAttempt(n => n + 1)
    }, 1_000)

    return () => {
      cancelled = true
      channelCancelled = true
      clearInterval(watchdog)
      observer.disconnect()
      if (resizeTimer !== null) clearTimeout(resizeTimer)
      dataDisp.dispose()
      keyHandlerAlive = false
      flushAck()
      hideTerminal(execId)
      void terminalDetach(execId, generationRef.current).catch(() => {})
    }
    // attachAttempt 变化 = 重连（F-TERM-39）
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [execId, harness, attachAttempt])

  const statusText: Record<TerminalConn, string> = {
    starting: '启动中…',
    attached: '已连接',
    reconnecting: '重连中…',
    evicted: '已在别处连接',
    exited: '正常退出',
    failed: exit?.killReason === 'maxduration' ? '被时长上限终止' : '异常退出',
    unrecoverable: '无法恢复（升级后协议不兼容或会话已消失）',
  }

  const dropAccepts = () =>
    statusRef.current === 'attached' && !snapshotPausedRef.current && !replayPausedRef.current
  const handleDrop = (event: React.DragEvent) => {
    event.preventDefault()
    setDropArmed(false)
    if (!dropAccepts()) return
    const payload = payloadFromDataTransfer(event.dataTransfer)
    if (!payload) return
    void terminalWrite(execId, generationRef.current, bracketedPasteBytes(payload)).catch(() => {})
  }

  return (
    <div
      className="terminal-pane"
      onDragOver={event => {
        if (!dropAccepts()) return
        event.preventDefault()
        event.dataTransfer.dropEffect = 'copy'
        setDropArmed(true)
      }}
      onDragLeave={() => setDropArmed(false)}
      onDrop={handleDrop}
    >
      <div className="terminal-statusbar">
        <span className={`chip terminal-status ts-${status}`}>{statusText[status]}</span>
        {exit?.code !== null && exit?.code !== undefined && (
          <span className="muted">退出码 {exit.code}</span>
        )}
        {exit?.killReason && <span className="muted">终止原因 {exit.killReason}</span>}
        {capNotice !== null && (
          <span className="chip terminal-cap-warning" title="R31：到时终止 exec">
            距时长上限约 {Math.max(1, Math.round(capNotice / 60))} 分钟
          </span>
        )}
        {status === 'evicted' && <span className="muted">本窗口已停止跟随，可在原地接管</span>}
        <span className="row-spacer" />
        {/* §89 F-TERM-106：恢复沿用原 role——takeover 会话的续接是再接管
            （裁决完成后经「进入会话」），不提供 master 的「恢复会话」 */}
        {ended && role !== 'takeover' && onResumeSession && (
          <button className="chip active" onClick={() => onResumeSession(execId)}>
            恢复会话
          </button>
        )}
        {status === 'evicted' && (
          <button
            className="chip"
            onClick={() => {
              setStatus('reconnecting')
              onConnChange(execId, 'reconnecting')
              // F-TERM-39：递增 attach 尝试——effect 真正重连
              setAttachAttempt(n => n + 1)
            }}
          >
            接管
          </button>
        )}
      </div>
      {hintShown && (
        <p className="info-banner terminal-approval-hint">
          {harness} 没有审批层：终端内的操作不经确认直接执行。
          <button className="chip" onClick={() => setHintShown(false)}>知道了</button>
        </p>
      )}
      {dispatchOff && dispatchHintShown && onOpenPolicySettings && (
        <p className="info-banner terminal-dispatch-hint" role="status">
          终端主 agent 的派发授权未开启——派发 ticket 会被拒绝。可在 设置 → 派发策略 中开启「允许内嵌终端主 agent 派发」；开启后无需重启终端。
          <button className="chip" onClick={onOpenPolicySettings}>打开派发策略</button>
          <button className="chip" onClick={() => setDispatchHintShown(false)}>知道了</button>
        </p>
      )}
      {/* R28：已结束的会话保留最后一屏只读输出——容器不销毁，仅遮罩提示 */}
      <div className={`terminal-host${ended ? ' readonly' : ''}${dropArmed ? ' drop-armed' : ''}`} ref={hostRef} />
      {screenText !== null && (
        <pre className="terminal-screen-fallback" aria-label="最后一屏">{screenText}</pre>
      )}
      {ended && (
        <div className="terminal-ended-overlay">
          <span>会话已结束——最后一屏保留在上方</span>
        </div>
      )}
    </div>
  )
}
