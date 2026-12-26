import { definePlugin, usePlugin, usePluginEvents } from '@nosvibebot/plugin-sdk'
import { Button, Empty, Field, Notice, Switch } from '@nosvibebot/ui'
import { useEffect, useState } from 'react'
import styles from './styles.module.css'

interface AccountConfig {
  enabled: boolean
  targetNames: string
  onlyInMiniland: boolean
  showAllSkills: boolean
  skillOrder: number[]
  castDelayMs: number
  retriggerCooldownSecs: number
}

interface SkillOption {
  vnum: number
  castId: number
  name: string
  icon: number
  range: number
  castable: boolean
  isSupport: boolean
  target: string
  onCooldown: boolean
}

interface AccountSnapshot {
  clientId: string
  pid: number
  characterName: string
  connected: boolean
  mapId: number
  mapName: string
  inMiniland: boolean
  portraitIcon?: number | null
  availableSkills: SkillOption[]
  status: string
  buffing: boolean
  buffedCount: number
  lastBuffedTarget?: string | null
  lastError?: string | null
  config: AccountConfig
}

const iconCache = new Map<string, Promise<string | null>>()

function GameSprite({ clientId, icon }: { clientId: string; icon?: number | null }) {
  const plugin = usePlugin()
  const [src, setSrc] = useState<string | null>()

  useEffect(() => {
    if (!icon) {
      setSrc(null)
      return
    }
    let active = true
    const key = `${clientId}:${icon}`
    let req = iconCache.get(key)
    if (!req) {
      req = plugin.call<string | null>('icon', { clientId, icon }).catch(() => {
        iconCache.delete(key)
        return null
      })
      iconCache.set(key, req)
    }
    void req.then((url) => active && setSrc(url))
    return () => {
      active = false
    }
  }, [clientId, icon, plugin])

  if (!src) return <span className={styles.iconPlaceholder} />
  return <img src={src} alt="" className={styles.skillIcon} />
}

function Page() {
  const plugin = usePlugin()
  const [accounts, setAccounts] = useState<AccountSnapshot[]>()
  const [selectedId, setSelectedId] = useState<string>('')
  const [selectedOrderVnum, setSelectedOrderVnum] = useState<number | null>(null)
  const [error, setError] = useState<string>()

  const show = (rows: AccountSnapshot[]) => {
    setAccounts(rows)
    setError(undefined)
  }

  useEffect(() => {
    let active = true
    plugin.call<AccountSnapshot[]>('overview').then(
      (res) => active && show(res),
      (e: Error) => active && setError(e.message),
    )
    return () => {
      active = false
    }
  }, [plugin])

  usePluginEvents<AccountSnapshot[]>({}, show)

  const run = (method: string, params?: unknown) =>
    plugin.call<AccountSnapshot[]>(method, params).then(show, (e: Error) => setError(e.message))

  if (accounts === undefined) return null

  const selected = accounts.find((a) => a.clientId === selectedId) ?? accounts[0]
  const activeCount = accounts.filter((a) => a.connected && a.config.enabled).length

  if (!selected) {
    return (
      <div className={styles.page}>
        <div className={styles.header}>
          <div>
            <h2>Miniland Buffer</h2>
            <p className={styles.sub}>Use selected accounts&apos; support skills in order when your chosen character enters Miniland.</p>
          </div>
          <Button tone="line" onClick={() => run('overview')}>
            Refresh
          </Button>
        </div>
        <Empty title="No game clients detected">Launch and inject NosVibeBOT into your buffer accounts first.</Empty>
      </div>
    )
  }

  const cfg = selected.config
  const saveCfg = (next: Partial<AccountConfig>) => run('set_config', { clientId: selected.clientId, config: { ...cfg, ...next } })

  const visibleSkills = cfg.showAllSkills ? selected.availableSkills : selected.availableSkills.filter((s) => s.isSupport)
  const skillByVnum = new Map(selected.availableSkills.map((s) => [s.vnum, s]))
  const supportCount = selected.availableSkills.filter((s) => s.isSupport).length

  const toggleSkill = (vnum: number) => {
    const exists = cfg.skillOrder.includes(vnum)
    const nextOrder = exists ? cfg.skillOrder.filter((v) => v !== vnum) : [...cfg.skillOrder, vnum]
    if (exists && selectedOrderVnum === vnum) setSelectedOrderVnum(null)
    void saveCfg({ skillOrder: nextOrder })
  }

  const moveSelected = (delta: -1 | 1) => {
    if (selectedOrderVnum === null) return
    const idx = cfg.skillOrder.indexOf(selectedOrderVnum)
    if (idx < 0) return
    const target = idx + delta
    if (target < 0 || target >= cfg.skillOrder.length) return
    const nextOrder = [...cfg.skillOrder]
    const [item] = nextOrder.splice(idx, 1)
    nextOrder.splice(target, 0, item!)
    void saveCfg({ skillOrder: nextOrder })
  }

  const canEnable = selected.connected && cfg.targetNames.trim().length > 0 && cfg.skillOrder.length > 0
  const selectedIdx = selectedOrderVnum !== null ? cfg.skillOrder.indexOf(selectedOrderVnum) : -1

  return (
    <div className={styles.page}>
      <div className={styles.header}>
        <div>
          <h2>Miniland Buffer</h2>
          <p className={styles.sub}>Use the selected account&apos;s support skills in order when your chosen character enters Miniland.</p>
        </div>
        <div className={styles.actions}>
          <Button tone="line" onClick={() => run('overview')}>
            Refresh
          </Button>
          <Button tone="go" onClick={() => run('set_all_enabled', { enabled: true })}>
            Start all
          </Button>
          <Button tone="stop" disabled={activeCount === 0} onClick={() => run('set_all_enabled', { enabled: false })}>
            Stop all ({activeCount})
          </Button>
        </div>
      </div>

      {(error || selected.lastError) && <Notice tone="bad">{error || selected.lastError}</Notice>}

      <div>
        <div className={styles.sectionLabel}>Account status</div>
        <div className={styles.accountStrip}>
          {accounts.map((acc) => {
            const isSel = acc.clientId === selected.clientId
            return (
              <button
                key={acc.clientId}
                type="button"
                className={styles.accountChip}
                data-selected={isSel || undefined}
                onClick={() => {
                  setSelectedId(acc.clientId)
                  setSelectedOrderVnum(null)
                }}
              >
                <div className={styles.chipInfo}>
                  <span className={styles.chipName}>{acc.connected ? acc.characterName : `PID ${acc.pid}`}</span>
                  <span className={styles.chipSub}>{acc.status}</span>
                </div>
                <span
                  className={styles.dot}
                  data-on={(acc.connected && acc.config.enabled && !acc.buffing) || undefined}
                  data-buffing={acc.buffing || undefined}
                />
              </button>
            )
          })}
        </div>
      </div>

      <section className={styles.topCard}>
        <div className={styles.fieldCol}>
          <label htmlFor="ml-target-names">Character entering Miniland</label>
          <Field
            id="ml-target-names"
            placeholder="Character name (comma-separated for multiple)"
            disabled={!selected.connected}
            value={cfg.targetNames}
            onChange={(e) => saveCfg({ targetNames: e.target.value })}
          />
          <div className={styles.optionsBar}>
            <label className={styles.optionItem}>
              <Switch
                checked={cfg.onlyInMiniland}
                disabled={!selected.connected}
                onChange={(e) => saveCfg({ onlyInMiniland: e.target.checked })}
              />
              <span>Only in Miniland</span>
            </label>
            <label className={styles.optionItem}>
              <span>Cast delay (ms)</span>
              <Field
                type="number"
                min={350}
                max={5000}
                step={100}
                mono
                className={styles.numInput}
                disabled={!selected.connected}
                value={cfg.castDelayMs}
                onChange={(e) => saveCfg({ castDelayMs: Math.max(350, Number(e.target.value) || 1100) })}
              />
            </label>
          </div>
        </div>

        <div className={styles.spBox}>
          {selected.connected && <GameSprite clientId={selected.clientId} icon={selected.portraitIcon} />}
          <div className={styles.spText}>
            <span className={styles.spLabel}>Equipped SP & location</span>
            <span className={styles.spValue}>
              {selected.connected
                ? `${supportCount} support ${supportCount === 1 ? 'skill' : 'skills'} ready`
                : 'Waiting for SP information'}
            </span>
            <span className={styles.chipSub}>
              {selected.connected
                ? `${selected.mapName || `Map ${selected.mapId}`}${selected.inMiniland ? ' · Miniland' : ''}`
                : 'Inject NosVibeBOT into this client'}
            </span>
          </div>
        </div>
      </section>

      <div className={styles.columns}>
        <section className={styles.card}>
          <div className={styles.cardHead}>
            <h3>Available skills</h3>
            <label className={styles.optionItem}>
              <Switch
                checked={cfg.showAllSkills}
                disabled={!selected.connected}
                onChange={(e) => saveCfg({ showAllSkills: e.target.checked })}
              />
              <span className={styles.hint}>Show all</span>
            </label>
          </div>
          <p className={styles.hint}>Click skills to add or remove them from the buff sequence.</p>

          {!selected.connected ? (
            <p className={styles.hint}>Connect this account to read its SP skills.</p>
          ) : visibleSkills.length === 0 ? (
            <p className={styles.hint}>No available support skills were found for this SP. Try toggling &quot;Show all&quot;.</p>
          ) : (
            <div className={styles.skillList}>
              {visibleSkills.map((sk) => {
                const picked = cfg.skillOrder.includes(sk.vnum)
                return (
                  <button
                    key={sk.vnum}
                    type="button"
                    className={styles.skillRow}
                    data-active={picked || undefined}
                    onClick={() => toggleSkill(sk.vnum)}
                  >
                    <GameSprite clientId={selected.clientId} icon={sk.icon} />
                    <div className={styles.skillMeta}>
                      <span className={styles.skillName}>{sk.name}</span>
                      <span className={styles.skillSub}>
                        vnum {sk.vnum} · {sk.target} · range {sk.range}
                      </span>
                    </div>
                    <span className={styles.hint}>{picked ? 'Added ✓' : '+ Add'}</span>
                  </button>
                )
              })}
            </div>
          )}
        </section>

        <section className={styles.card}>
          <div className={styles.cardHead}>
            <h3>Skill order</h3>
            <div className={styles.actions}>
              <Button small tone="line" disabled={selectedIdx <= 0} onClick={() => moveSelected(-1)} title="Move up">
                ↑
              </Button>
              <Button
                small
                tone="line"
                disabled={selectedIdx < 0 || selectedIdx >= cfg.skillOrder.length - 1}
                onClick={() => moveSelected(1)}
                title="Move down"
              >
                ↓
              </Button>
            </div>
          </div>
          <p className={styles.hint}>Select a skill, then use the arrows to reorder it.</p>

          {cfg.skillOrder.length === 0 ? (
            <p className={styles.hint}>Select a skill on the left to build the order.</p>
          ) : (
            <div className={styles.skillList}>
              {cfg.skillOrder.map((vnum, idx) => {
                const sk = skillByVnum.get(vnum)
                const isSel = selectedOrderVnum === vnum
                return (
                  <div
                    key={vnum}
                    className={styles.skillRow}
                    data-selected={isSel || undefined}
                    role="button"
                    tabIndex={0}
                    onClick={() => setSelectedOrderVnum(vnum)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') setSelectedOrderVnum(vnum)
                    }}
                  >
                    <span className={styles.orderNum}>{idx + 1}</span>
                    <GameSprite clientId={selected.clientId} icon={sk?.icon} />
                    <div className={styles.skillMeta}>
                      <span className={styles.skillName}>{sk?.name ?? `Skill #${vnum} (other SP)`}</span>
                      <span className={styles.skillSub}>vnum {vnum}</span>
                    </div>
                    <Button
                      small
                      tone="line"
                      onClick={(e) => {
                        e.stopPropagation()
                        toggleSkill(vnum)
                      }}
                    >
                      ×
                    </Button>
                  </div>
                )
              })}
            </div>
          )}
        </section>
      </div>

      <p className={styles.hint}>The buffer account stays in place. Keep players within range of the selected skills.</p>

      <div className={styles.footerBar}>
        <div className={styles.footerStatus}>
          <span className={styles.footerTitle}>
            {selected.connected ? selected.characterName : `PID ${selected.pid}`} — {selected.status}
          </span>
          <span className={styles.footerSub}>
            Selected skills are cast automatically when your chosen character enters Miniland.
            {selected.buffedCount > 0 ? ` Buffed ${selected.buffedCount}× this session.` : ''}
          </span>
        </div>
        <div className={styles.actions}>
          <Button
            tone="line"
            disabled={!selected.connected || cfg.skillOrder.length === 0 || selected.buffing}
            onClick={() => run('buff_now', { clientId: selected.clientId })}
          >
            Buff now
          </Button>
          <Button tone="go" disabled={!canEnable || cfg.enabled} onClick={() => saveCfg({ enabled: true })}>
            Enable auto buff
          </Button>
          <Button tone="stop" disabled={!selected.connected || !cfg.enabled} onClick={() => saveCfg({ enabled: false })}>
            Stop
          </Button>
        </div>
      </div>
    </div>
  )
}

export default definePlugin({ page: Page })
