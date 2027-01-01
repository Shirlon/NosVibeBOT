import { Button, Empty, Select, Switch } from '@nosvibebot/ui'
import { useEffect, useRef, useState } from 'react'
import { commands } from '../../bridge/commands.ts'
import { isPlayable, stateOf, type Character } from '../party/party.ts'
import styles from './cctv.module.css'

type FrameStatus = 'loading' | 'ok' | 'minimized' | 'not_found'
type ColOption = 'auto' | '2' | '3' | '4'

function LiveTileCanvas({
  clientId,
  maxWidth,
  targetFps,
  paused,
  refreshNonce,
}: {
  clientId: string
  maxWidth: number
  targetFps: number
  paused: boolean
  refreshNonce: number
}) {
  const canvasRef = useRef<HTMLCanvasElement>(null)
  const statusRef = useRef<FrameStatus>('loading')
  const [status, setStatus] = useState<FrameStatus>('loading')

  useEffect(() => {
    let alive = true
    let timer: ReturnType<typeof setTimeout> | undefined
    let imgData: ImageData | null = null
    const minFrameMs = targetFps > 0 ? Math.max(16, Math.round(1000 / targetFps)) : 0

    const updateStatus = (next: FrameStatus) => {
      if (statusRef.current !== next) {
        statusRef.current = next
        setStatus(next)
      }
    }

    const tick = async () => {
      if (!alive) return
      if (document.hidden) {
        timer = setTimeout(() => void tick(), 250)
        return
      }
      const started = performance.now()
      try {
        const buf = await commands.captureClientFrame(clientId, maxWidth)
        if (!alive) return
        if (!(buf instanceof ArrayBuffer) || buf.byteLength < 8) {
          updateStatus('not_found')
        } else {
          const view = new DataView(buf)
          const code = view.getUint8(0)
          const w = view.getUint16(2, true)
          const h = view.getUint16(4, true)
          if (code === 0 && w > 0 && h > 0 && buf.byteLength >= 8 + w * h * 4) {
            const canvas = canvasRef.current
            if (canvas) {
              if (canvas.width !== w || canvas.height !== h) {
                canvas.width = w
                canvas.height = h
                imgData = null
              }
              const ctx = canvas.getContext('2d', { alpha: false })
              if (ctx) {
                if (!imgData || imgData.width !== w || imgData.height !== h) {
                  imgData = ctx.createImageData(w, h)
                }
                imgData.data.set(new Uint8ClampedArray(buf, 8, w * h * 4))
                ctx.putImageData(imgData, 0, 0)
              }
            }
            updateStatus('ok')
          } else if (code === 1) {
            updateStatus('minimized')
          } else {
            updateStatus('not_found')
          }
        }
      } catch {
        if (alive) updateStatus('not_found')
      }

      if (!alive || paused || targetFps <= 0) return
      const elapsed = performance.now() - started
      const delay = Math.max(0, minFrameMs - elapsed)
      timer = setTimeout(() => {
        requestAnimationFrame(() => void tick())
      }, delay)
    }

    const onVisibility = () => {
      if (!document.hidden && alive && !paused && targetFps > 0) {
        if (timer) clearTimeout(timer)
        void tick()
      }
    }
    document.addEventListener('visibilitychange', onVisibility)

    void tick()
    return () => {
      alive = false
      if (timer) clearTimeout(timer)
      document.removeEventListener('visibilitychange', onVisibility)
    }
  }, [clientId, maxWidth, targetFps, paused, refreshNonce])

  return (
    <>
      <canvas ref={canvasRef} className={styles.previewImg} style={{ display: status === 'ok' ? 'block' : 'none' }} />
      {status === 'minimized' && (
        <div className={styles.placeholder}>
          <b>Window minimized</b>
          <span>Click to restore &amp; focus</span>
        </div>
      )}
      {status !== 'ok' && status !== 'minimized' && (
        <div className={styles.placeholder}>
          <span>{status === 'loading' ? 'Connecting live feed…' : 'Window not found'}</span>
        </div>
      )}
    </>
  )
}

export function CctvWindow({ characters }: { characters: Character[] }) {
  const [cols, setCols] = useState<ColOption>('auto')
  const [targetFps, setTargetFps] = useState<number>(20)
  const [paused, setPaused] = useState(false)
  const [alwaysOnTop, setAlwaysOnTop] = useState(false)
  const [refreshNonce, setRefreshNonce] = useState(0)

  const maxWidth = cols === '4' ? 360 : cols === '3' ? 440 : 540

  const togglePin = (on: boolean) => {
    setAlwaysOnTop(on)
    void commands.setCctvAlwaysOnTop(on)
  }

  return (
    <div className={styles.window}>
      <header className={styles.bar}>
        <div className={styles.titleGroup}>
          <h1 className={styles.title}>CCTV — Live Game Windows</h1>
          <span className={styles.count}>
            {characters.length} {characters.length === 1 ? 'window' : 'windows'}
          </span>
          {!paused && targetFps >= 15 && <span className={styles.liveBadge}>● LIVE {targetFps} FPS</span>}
        </div>

        <div className={styles.controls}>
          <label className={styles.controlItem}>
            <span>Grid</span>
            <Select aria-label="Grid columns" value={cols} onChange={(e) => setCols(e.target.value as ColOption)}>
              <option value="auto">Auto</option>
              <option value="2">2 cols</option>
              <option value="3">3 cols</option>
              <option value="4">4 cols</option>
            </Select>
          </label>

          <label className={styles.controlItem}>
            <span>Stream</span>
            <Select
              aria-label="Stream frame rate"
              value={paused ? '0' : String(targetFps)}
              onChange={(e) => {
                const v = Number(e.target.value)
                if (v === 0) {
                  setPaused(true)
                } else {
                  setPaused(false)
                  setTargetFps(v)
                }
              }}
            >
              <option value="30">30 FPS (Live)</option>
              <option value="20">20 FPS (Smooth)</option>
              <option value="10">10 FPS (Balanced)</option>
              <option value="2">2 FPS (Eco)</option>
              <option value="0">Paused</option>
            </Select>
          </label>

          <label className={styles.controlItem}>
            <Switch checked={alwaysOnTop} onChange={(e) => togglePin(e.target.checked)} />
            <span>Always on top</span>
          </label>

          <Button small tone="line" onClick={() => setRefreshNonce((n) => n + 1)}>
            Snap
          </Button>
        </div>
      </header>

      <main className={styles.content}>
        {characters.length === 0 ? (
          <Empty title="No NosTale windows detected">Start one or more game clients to monitor them here in real time.</Empty>
        ) : (
          <div className={styles.grid} data-cols={cols}>
            {characters.map((ch) => {
              const { client } = ch
              const st = stateOf(ch)
              const game = client.game
              const playable = isPlayable(ch)

              return (
                <article key={client.id} className={styles.tile} data-running={client.botRunning || undefined}>
                  <button
                    type="button"
                    className={styles.previewBtn}
                    title="Click to bring this game window to front"
                    onClick={() => void commands.focusClientWindow(client.id)}
                  >
                    <LiveTileCanvas
                      clientId={client.id}
                      maxWidth={maxWidth}
                      targetFps={targetFps}
                      paused={paused}
                      refreshNonce={refreshNonce}
                    />
                    <span className={styles.topBadge}>PID {client.pid}</span>
                    <span className={styles.statusBadge} data-tone={st.tone}>
                      {st.label}
                    </span>
                  </button>

                  <div className={styles.hud}>
                    <div className={styles.hudTop}>
                      <span className={styles.charName}>{game?.player.name ?? client.title}</span>
                      <span className={styles.mapText}>
                        {game ? `${game.map.name || `#${game.map.id}`} (${game.player.position.x}, ${game.player.position.y})` : '—'}
                      </span>
                    </div>

                    {game && (
                      <div className={styles.bars}>
                        <div className={styles.barTrack}>
                          <div className={styles.barFill} data-kind="hp" style={{ width: `${Math.min(100, game.player.hp.percent)}%` }} />
                          <span className={styles.barLabel}>HP {game.player.hp.percent}%</span>
                        </div>
                        <div className={styles.barTrack}>
                          <div className={styles.barFill} data-kind="mp" style={{ width: `${Math.min(100, game.player.mp.percent)}%` }} />
                          <span className={styles.barLabel}>MP {game.player.mp.percent}%</span>
                        </div>
                      </div>
                    )}

                    <div className={styles.tileActions}>
                      <Button small tone="line" onClick={() => void commands.focusClientWindow(client.id)}>
                        Focus
                      </Button>
                      <div className={styles.btnGroup}>
                        {playable && game ? (
                          <Button
                            small
                            tone={client.botRunning ? 'stop' : 'go'}
                            onClick={() =>
                              void (client.botRunning ? commands.stopBot(client.id) : commands.startBot(client.id, game.player.id))
                            }
                          >
                            {client.botRunning ? 'Stop bot' : 'Start bot'}
                          </Button>
                        ) : client.status === 'ready' ? (
                          <Button small tone="line" onClick={() => void commands.inject(client.id)}>
                            Inject
                          </Button>
                        ) : null}
                      </div>
                    </div>
                  </div>
                </article>
              )
            })}
          </div>
        )}
      </main>
    </div>
  )
}
