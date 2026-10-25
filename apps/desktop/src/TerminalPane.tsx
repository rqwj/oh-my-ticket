/**
 * U8 / KTD15：内嵌终端面板。xterm.js（DOM 渲染器）实例按 execId 缓存
 * （terminalCache：切走隐藏不销毁、LRU ≤ 8），attach 后字节经 Channel 的
 * ArrayBuffer 送达、输入与 resize 回传；R28 的状态条与「恢复会话」入口在
 * 顶部。快照恢复期间暂停转发 onData——xterm 对快照里 DA/DSR 查询的应答
 * 不得注入 agent。resize 防抖 150ms；写入用回调水位链（write 回调衔接下
 * 一块，避免一次性堆积）。
 */
import { useEffect, useRef, useState } from 'react'
import { Channel } from '@tauri-apps/api/core'
import {
  terminalAttach,
  terminalDetach,
  terminalResize,
  terminalWrite,
  type TerminalChannelMessage,
} from './bridge'
import { acquireTerminal, hideTerminal } from './terminalCache'
import { handleTerminalKey } from './terminalKeymap'
import { bracketedPasteBytes, payloadFromDataTransfer } from './dropPayload'

import type { TerminalConn } from './types'

export type { TerminalConn } from './types'

export interface TerminalPaneProps {
  execId: string
  harness: string
  /** 初始连接状态（重连场景由父级给出 reconnecting） */
  conn: TerminalConn
  exitInfo?: { code: number | null; killReason: string | null } | null
  /** R26：没有审批层的 harness（pi）——打开时的一次性提示 */
  approvalHint?: boolean
  onConnChange: (execId: string, conn: TerminalConn, exit?: { code: number | null; killReason: string | null }) => void
  /** 已结束/无法恢复时的「恢复会话」（U10 接真正的恢复流程） */
  onResumeSession?: (execId: string) => void
}

const RESIZE_DEBOUNCE_MS = 150

export function TerminalPane({
  execId,
  harness,
  conn,
  exitInfo,
  approvalHint,
  onConnChange,
  onResumeSession,
}: TerminalPaneProps) {
  const hostRef = useRef<HTMLDivElement | null>(null)
  const offsetRef = useRef(0)
  const inSnapshotRef = useRef(false)
  /** 写入水位链：上一块 write 回调落地后再写下一块 */
  const writeChainRef = useRef<Promise<void>>(Promise.resolve())
  const [status, setStatus] = useState<TerminalConn>(conn)
  const [exit, setExit] = useState(exitInfo ?? null)
  const [hintShown, setHintShown] = useState(approvalHint ?? false)
  /** R31：距时长上限的预警（宿主端 CapWarning 帧） */
  const [capNotice, setCapNotice] = useState<number | null>(null)
  /** U9/KTD16：拖放高亮——只在已连接且非快照恢复期接受投放 */
  const [dropArmed, setDropArmed] = useState(false)
  const statusRef = useRef(status)
  statusRef.current = status

  useEffect(() => {
    setStatus(conn)
  }, [conn])
  useEffect(() => {
    setExit(exitInfo ?? null)
  }, [exitInfo])

  // 挂载：取缓存实例 + attach + 输入/尺寸回传
  useEffect(() => {
    const host = hostRef.current
    if (!host) return
    const { terminal } = acquireTerminal(execId, harness, host)

    const paused = () => inSnapshotRef.current
    terminal.onData(data => {
      if (paused()) return
      const bytes = new TextEncoder().encode(data)
      void terminalWrite(execId, bytes).catch(() => {/* 断开中——用户输入丢弃 */})
    })
    terminal.attachCustomKeyEventHandler(event => {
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
        void terminalWrite(execId, new TextEncoder().encode(sequence)).catch(() => {})
      })
    })

    // 字节写入走水位链：每块的 write 回调落地后才写下一块
    const writeChunk = (bytes: Uint8Array) => {
      writeChainRef.current = writeChainRef.current.then(
        () =>
          new Promise<void>(resolve => {
            terminal.write(bytes, () => resolve())
          }),
      )
    }

    const channel = new Channel<TerminalChannelMessage>()
    channel.onmessage = message => {
      // Raw 帧 = ArrayBuffer（binary chunk）；Json 帧 = 带 `type` 字符串字段
      // 的对象。不用 instanceof ArrayBuffer——vitest/jsdom 的双 realm 下两个
      // ArrayBuffer 构造器互不 instanceof。
      const isRaw =
        typeof message === 'object' &&
        message !== null &&
        typeof (message as { type?: unknown }).type !== 'string'
      if (isRaw) {
        const buffer = message as ArrayBuffer
        writeChunk(new Uint8Array(buffer))
        if (!inSnapshotRef.current) {
          offsetRef.current += buffer.byteLength
        }
        return
      }
      const control = message as { type: string; offset?: unknown; code?: unknown; killReason?: unknown; remainSec?: unknown }
      switch (control.type) {
        case 'hello':
          offsetRef.current = typeof control.offset === 'number' ? control.offset : offsetRef.current
          break
        case 'snapshotBegin':
          inSnapshotRef.current = true
          terminal.write('\x1b[?2026h') // 同步更新提示：恢复期间冻结渲染
          break
        case 'snapshotEnd':
          if (typeof control.offset === 'number') offsetRef.current = control.offset
          terminal.write('\x1b[?2026l')
          // 快照尾部强制重绘完成后才恢复输入转发（DA/DSR 应答已落在快照内）
          setTimeout(() => {
            inSnapshotRef.current = false
          }, 50)
          break
        case 'exit': {
          const code = typeof control.code === 'number' ? control.code : null
          const killReason = typeof control.killReason === 'string' ? control.killReason : null
          const next: TerminalConn =
            code === 0 && killReason === null ? 'exited' : 'failed'
          setExit({ code, killReason })
          setStatus(next)
          onConnChange(execId, next, { code, killReason })
          break
        }
        case 'evicted':
          setStatus('evicted')
          onConnChange(execId, 'evicted')
          break
        case 'capWarning':
          // R31：时长上限预警（U10 起宿主端发出）——就地提示条
          setCapNotice(typeof control.remainSec === 'number' ? control.remainSec : null)
          break
      }
    }

    // attach（增量：offsetRef 里是本会话累计的偏移）
    let cancelled = false
    void terminalAttach({
      execId,
      cols: Math.max(1, terminal.cols || 80),
      rows: Math.max(1, terminal.rows || 24),
      lastOffset: offsetRef.current,
      channel,
    }).then(result => {
      if (cancelled) return
      if (result.status === 'attached') {
        offsetRef.current = result.offset
        setStatus(current => (current === 'starting' || current === 'reconnecting' ? 'attached' : current))
        onConnChange(execId, 'attached')
      } else if (result.status === 'stale') {
        setStatus('unrecoverable')
        onConnChange(execId, 'unrecoverable')
      } else {
        setStatus('unrecoverable')
        onConnChange(execId, 'unrecoverable')
      }
    }).catch(() => {
      if (!cancelled) {
        setStatus('reconnecting')
        onConnChange(execId, 'reconnecting')
      }
    })

    // resize 防抖 150ms
    let resizeTimer: ReturnType<typeof setTimeout> | null = null
    const observer = new ResizeObserver(() => {
      if (resizeTimer !== null) clearTimeout(resizeTimer)
      resizeTimer = setTimeout(() => {
        resizeTimer = null
        void terminalResize(execId, Math.max(1, terminal.cols), Math.max(1, terminal.rows)).catch(() => {})
      }, RESIZE_DEBOUNCE_MS)
    })
    observer.observe(host)

    return () => {
      cancelled = true
      observer.disconnect()
      if (resizeTimer !== null) clearTimeout(resizeTimer)
      hideTerminal(execId)
      void terminalDetach(execId).catch(() => {})
    }
    // execId/harness 变化 = 换面板；conn 由独立 effect 同步
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [execId, harness])

  const statusText: Record<TerminalConn, string> = {
    starting: '启动中…',
    attached: '已连接',
    reconnecting: '重连中…',
    evicted: '已在别处连接',
    exited: '正常退出',
    failed: exit?.killReason === 'maxduration' ? '被时长上限终止' : '异常退出',
    unrecoverable: '无法恢复（升级后协议不兼容或会话已消失）',
  }
  const ended = status === 'exited' || status === 'failed' || status === 'unrecoverable'

  // U9/KTD16：拖 ticket 进终端——只在已连接时接受；写入为一次 bracketed
  // paste 的 ID 引用（标题净化后随行），拖放本身从不提交输入
  const dropAccepts = () => statusRef.current === 'attached' && !inSnapshotRef.current
  const handleDrop = (event: React.DragEvent) => {
    event.preventDefault()
    setDropArmed(false)
    if (!dropAccepts()) return
    const payload = payloadFromDataTransfer(event.dataTransfer)
    if (!payload) return
    void terminalWrite(execId, bracketedPasteBytes(payload)).catch(() => {})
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
        {ended && onResumeSession && (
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
      {/* R28：已结束的会话保留最后一屏只读输出——容器不销毁，仅遮罩提示 */}
      <div
        className={`terminal-host${ended ? ' readonly' : ''}${dropArmed ? ' drop-armed' : ''}`}
        ref={hostRef}
      />
      {ended && (
        <div className="terminal-ended-overlay">
          <span>会话已结束——最后一屏保留在上方</span>
        </div>
      )}
    </div>
  )
}
