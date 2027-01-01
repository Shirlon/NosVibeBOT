import { definePlugin, usePlugin, usePluginEvents } from '@nosvibebot/plugin-sdk'
import { Button, Empty, Field, Notice, Select, Switch, Toolbar } from '@nosvibebot/ui'
import { Fragment, useEffect, useState } from 'react'
import styles from './styles.module.css'

interface Config {
  added: boolean
  useFishLine: boolean
  useExpBuff: boolean
  autoCraftBait: boolean
  proactiveBait: boolean
  useProBait: boolean
  stopOnMoveOrTp: boolean
  reactionDelayMs: number
  skillDelayMs: number
  autoSell: boolean
  sellNpcVnum?: number | null
  sellNpcName: string
  sellWhenFreeSlotsLe: number
  sellMinFishValue: number
  excludedVnums: number[]
}

interface FishSlotView {
  slot: number
  vnum: number
  name: string
  icon: number
  quantity: number
  unitPrice: number
  totalPrice: number
  excluded: boolean
}

interface NpcOption {
  id: number
  vnum: number
  name: string
  x: number
  y: number
}

interface RowSnapshot {
  clientId: string
  characterName: string
  mapId: number
  mapName: string
  running: boolean
  selling: boolean
  spReady: boolean
  haveBait: boolean
  baitCount: number
  phase: string
  casts: number
  normalBites: number
  legendaryBites: number
  baitCrafted: number
  elapsedMs: number
  etcUsedSlots: number
  etcTotalSlots: number
  totalFishCount: number
  totalFishValue: number
  sellableFishCount: number
  sellableFishValue: number
  soldGoldSession: number
  soldFishSession: number
  fishSlots: FishSlotView[]
  mapNpcs: NpcOption[]
  savedSpot?: [number, number] | null
  lastError?: string | null
  config: Config
}

const iconCache = new Map<string, Promise<string | null>>()

function formatDuration(ms: number): string {
  const secs = Math.floor(ms / 1000)
  const h = Math.floor(secs / 3600)
  const m = Math.floor((secs % 3600) / 60)
  const s = secs % 60
  const two = (n: number) => String(n).padStart(2, '0')
  return h > 0 ? `${h}:${two(m)}:${two(s)}` : `${m}:${two(s)}`
}

function formatNumber(n: number): string {
  return n.toLocaleString('en-US')
}

function formatGold(n: number): string {
  return `${n.toLocaleString('en-US')} g`
}

function useNow(ticking: boolean): number {
  const [now, setNow] = useState(Date.now)
  useEffect(() => {
    if (!ticking) return
    const timer = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(timer)
  }, [ticking])
  return now
}

function FishIcon({ clientId, icon }: { clientId: string; icon: number }) {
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
    void req.then((url) => {
      if (active) setSrc(url)
    })
    return () => {
      active = false
    }
  }, [clientId, icon, plugin])

  if (!src) return <span className={styles.iconPlaceholder} />
  return <img src={src} alt="" className={styles.iconImg} />
}

function CharacterSettingsPanel({
  row,
  onSave,
  onToggleExclude,
  onSellNow,
  onRefreshNpcs,
}: {
  row: RowSnapshot
  onSave: (cfg: Config) => void
  onToggleExclude: (vnum: number) => void
  onSellNow: () => void
  onRefreshNpcs: () => void
}) {
  const cfg = row.config
  const patch = (next: Partial<Config>) => onSave({ ...cfg, ...next })
  const [pointed, setPointed] = useState<FishSlotView>()

  const freeSlots = Math.max(0, row.etcTotalSlots - row.etcUsedSlots)
  const selectedNpcValue = cfg.sellNpcVnum ? String(cfg.sellNpcVnum) : ''
  const npcInMap = cfg.sellNpcVnum ? row.mapNpcs.some((n) => n.vnum === cfg.sellNpcVnum) : false
  const canSellNow = !row.selling && row.sellableFishCount > 0 && Boolean(cfg.sellNpcVnum)

  const bagVnums = new Set(row.fishSlots.map((f) => f.vnum))
  const excludedNotInBag = cfg.excludedVnums.filter((v) => !bagVnums.has(v))
  const pointedFresh = pointed ? row.fishSlots.find((s) => s.slot === pointed.slot && s.vnum === pointed.vnum) : undefined

  return (
    <div className={styles.panel}>
      {row.lastError && <Notice tone="bad">{row.lastError}</Notice>}
      {!row.spReady && !row.running && (
        <Notice tone="bad">Fishing Specialist Card skills (Cast / Reel) are not active on this character.</Notice>
      )}

      <div className={styles.grid}>
        <section className={styles.card}>
          <h4>Fishing SP skills</h4>
          <label className={styles.row}>
            <span>Fishing Line buff (Lv 25+)</span>
            <Switch checked={cfg.useFishLine} onChange={(e) => patch({ useFishLine: e.target.checked })} />
          </label>
          <label className={styles.row}>
            <span>EXP buff (Lv 25–49)</span>
            <Switch checked={cfg.useExpBuff} onChange={(e) => patch({ useExpBuff: e.target.checked })} />
          </label>
          <label className={styles.row}>
            <span>Auto-craft bait (Make Bait)</span>
            <Switch checked={cfg.autoCraftBait} onChange={(e) => patch({ autoCraftBait: e.target.checked })} />
          </label>
          <label className={styles.row}>
            <span>Craft bait proactively when off cooldown</span>
            <Switch
              checked={cfg.proactiveBait}
              disabled={!cfg.autoCraftBait}
              onChange={(e) => patch({ proactiveBait: e.target.checked })}
            />
          </label>
          <label className={styles.row}>
            <span>Use Pro Bait (Lv 45+)</span>
            <Switch checked={cfg.useProBait} onChange={(e) => patch({ useProBait: e.target.checked })} />
          </label>
        </section>

        <section className={styles.card}>
          <h4>Timing & safety</h4>
          <label className={styles.row}>
            <span>Reaction delay (ms)</span>
            <Field
              type="number"
              min={200}
              max={5000}
              step={100}
              mono
              className={styles.numInput}
              value={cfg.reactionDelayMs}
              onChange={(e) => patch({ reactionDelayMs: Math.max(200, Number(e.target.value) || 1000) })}
            />
          </label>
          <label className={styles.row}>
            <span>Buff skill delay (ms)</span>
            <Field
              type="number"
              min={500}
              max={5000}
              step={100}
              mono
              className={styles.numInput}
              value={cfg.skillDelayMs}
              onChange={(e) => patch({ skillDelayMs: Math.max(500, Number(e.target.value) || 2000) })}
            />
          </label>
          <label className={styles.row}>
            <span>Stop on teleport or map change</span>
            <Switch checked={cfg.stopOnMoveOrTp} onChange={(e) => patch({ stopOnMoveOrTp: e.target.checked })} />
          </label>
          <div className={styles.row}>
            <span>Bait in bag (vnum 2614)</span>
            <span className={styles.mono}>{row.baitCount}</span>
          </div>
          <div className={styles.row}>
            <span>Bait crafted this session</span>
            <span className={styles.mono}>{row.baitCrafted}</span>
          </div>
        </section>

        <section className={styles.card}>
          <h4>Auto-sell to NPC</h4>
          <label className={styles.row}>
            <span>Auto-sell fish & return to spot</span>
            <Switch checked={cfg.autoSell} onChange={(e) => patch({ autoSell: e.target.checked })} />
          </label>

          <div className={styles.npcRow}>
            <Select
              aria-label="Shop NPC"
              className={styles.npcSelect}
              value={selectedNpcValue}
              onChange={(e) => {
                const raw = e.target.value
                if (!raw) {
                  patch({ sellNpcVnum: null, sellNpcName: '' })
                  return
                }
                const vnum = Number(raw)
                const found = row.mapNpcs.find((n) => n.vnum === vnum)
                patch({ sellNpcVnum: vnum, sellNpcName: found?.name ?? cfg.sellNpcName })
              }}
            >
              <option value="">— Select shop NPC on map —</option>
              {cfg.sellNpcVnum && !npcInMap && (
                <option value={String(cfg.sellNpcVnum)}>
                  {cfg.sellNpcName || `NPC #${cfg.sellNpcVnum}`} (#{cfg.sellNpcVnum}, not on current map)
                </option>
              )}
              {row.mapNpcs.map((npc) => (
                <option key={npc.vnum} value={String(npc.vnum)}>
                  {npc.name} (#{npc.vnum}) · ({npc.x}, {npc.y})
                </option>
              ))}
            </Select>
            <Button small tone="line" onClick={onRefreshNpcs} title="Scan NPCs on current map">
              Scan
            </Button>
          </div>

          <label className={styles.row}>
            <span>Sell when Etc free slots ≤</span>
            <Field
              type="number"
              min={0}
              max={48}
              step={1}
              mono
              className={styles.numInput}
              value={cfg.sellWhenFreeSlotsLe}
              onChange={(e) => patch({ sellWhenFreeSlotsLe: Math.max(0, Math.min(48, Number(e.target.value) || 0)) })}
            />
          </label>

          <label className={styles.row}>
            <span>Or when sellable value ≥ (g, 0 = off)</span>
            <Field
              type="number"
              min={0}
              step={50000}
              mono
              className={styles.numInput}
              value={cfg.sellMinFishValue}
              onChange={(e) => patch({ sellMinFishValue: Math.max(0, Number(e.target.value) || 0) })}
            />
          </label>

          <div className={styles.row}>
            <span>Saved fishing spot</span>
            <span className={styles.mono}>{row.savedSpot ? `(${row.savedSpot[0]}, ${row.savedSpot[1]})` : 'Captured on Start'}</span>
          </div>
          <div className={styles.row}>
            <span>Sold this session</span>
            <span className={styles.mono}>
              <span className={styles.gold}>{formatGold(row.soldGoldSession)}</span> ({formatNumber(row.soldFishSession)})
            </span>
          </div>

          <div className={styles.actions}>
            <Button
              small
              tone="line"
              disabled={!canSellNow}
              onClick={onSellNow}
              title={!cfg.sellNpcVnum ? 'Select a Shop NPC first' : row.sellableFishCount === 0 ? 'No sellable fish in bag' : undefined}
            >
              {row.selling ? 'Selling…' : `Sell now (${formatGold(row.sellableFishValue)})`}
            </Button>
          </div>
        </section>
      </div>

      <section className={styles.card}>
        <div className={styles.cardHead}>
          <h4>Fish in Etc bag — click to keep (exclude from selling)</h4>
          <div className={styles.cardMeta}>
            <span className={styles.pill}>
              Etc {row.etcUsedSlots}/{row.etcTotalSlots} ({freeSlots} free)
            </span>
            <span className={styles.pill} data-tone="gold">
              Total {formatGold(row.totalFishValue)} ({formatNumber(row.totalFishCount)})
            </span>
            <span className={styles.pill} data-tone="go">
              Sellable {formatGold(row.sellableFishValue)} ({formatNumber(row.sellableFishCount)})
            </span>
            {cfg.excludedVnums.length > 0 && (
              <Button small tone="line" onClick={() => patch({ excludedVnums: [] })}>
                Clear kept ({cfg.excludedVnums.length})
              </Button>
            )}
          </div>
        </div>

        <div className={styles.bagWrap}>
          {row.fishSlots.length === 0 ? (
            <p className={styles.bagDetail}>
              <span className={styles.muted}>
                No fish found in the Etc bag right now. Caught fish will appear here with their NPC sell value.
              </span>
            </p>
          ) : (
            <div className={styles.bag}>
              {row.fishSlots.map((fish) => (
                <button
                  key={`${fish.slot}-${fish.vnum}`}
                  type="button"
                  className={styles.slot}
                  data-kept={fish.excluded || undefined}
                  aria-pressed={fish.excluded}
                  aria-label={`${fish.name} x${fish.quantity}, ${formatGold(fish.totalPrice)}, ${fish.excluded ? 'kept' : 'will sell'}`}
                  onMouseEnter={() => setPointed(fish)}
                  onMouseLeave={() => setPointed(undefined)}
                  onFocus={() => setPointed(fish)}
                  onBlur={() => setPointed(undefined)}
                  onClick={() => onToggleExclude(fish.vnum)}
                >
                  <FishIcon clientId={row.clientId} icon={fish.icon} />
                  {fish.quantity > 1 && <span className={styles.qty}>{fish.quantity}</span>}
                  {fish.excluded && <span className={styles.keepBadge}>KEEP</span>}
                </button>
              ))}
            </div>
          )}

          <p className={styles.bagDetail}>
            {pointedFresh ? (
              <>
                <b>{pointedFresh.name}</b>
                <span className={styles.mono}>× {formatNumber(pointedFresh.quantity)}</span>
                <span className={styles.muted}>{formatGold(pointedFresh.unitPrice)} / ea</span>
                <span className={styles.gold}>Total: {formatGold(pointedFresh.totalPrice)}</span>
                <span className={styles.muted}>vnum {pointedFresh.vnum}</span>
                <span className={pointedFresh.excluded ? styles.tagKeep : styles.tagSell}>
                  {pointedFresh.excluded ? 'Kept — click to allow selling' : 'Will sell — click to keep'}
                </span>
              </>
            ) : (
              <span className={styles.muted}>
                Hover a fish to inspect its NPC price. Click any fish to toggle Keep (excluded from auto-sell and Sell now).
              </span>
            )}
          </p>

          {excludedNotInBag.length > 0 && (
            <div className={styles.keptChips}>
              <span>Kept (not currently in bag):</span>
              {excludedNotInBag.map((vnum) => (
                <button
                  key={vnum}
                  type="button"
                  className={styles.chip}
                  onClick={() => onToggleExclude(vnum)}
                  title="Click to remove from kept list"
                >
                  #{vnum} ×
                </button>
              ))}
            </div>
          )}
        </div>
      </section>
    </div>
  )
}

function Page() {
  const plugin = usePlugin()
  const [state, setState] = useState<{ rows: RowSnapshot[]; at: number }>()
  const [selectedToAdd, setSelectedToAdd] = useState('')
  const [expanded, setExpanded] = useState<string | null>(null)
  const [error, setError] = useState<string>()

  const show = (rows: RowSnapshot[]) => {
    setState({ rows, at: Date.now() })
    setError(undefined)
  }

  useEffect(() => {
    let active = true
    plugin.call<RowSnapshot[]>('overview').then(
      (res) => active && show(res),
      (e: Error) => active && setError(e.message),
    )
    return () => {
      active = false
    }
  }, [plugin])

  usePluginEvents<RowSnapshot[]>({}, show)

  const run = (method: string, params?: unknown) => plugin.call<RowSnapshot[]>(method, params).then(show, (e: Error) => setError(e.message))

  const rows = state?.rows
  const addedRows = rows?.filter((r) => r.config.added) ?? []
  const anyRunning = addedRows.some((r) => r.running)
  const now = useNow(anyRunning)

  if (rows === undefined) return null

  const availableToAdd = rows.filter((r) => !r.config.added)
  const addId = availableToAdd.some((r) => r.clientId === selectedToAdd) ? selectedToAdd : (availableToAdd[0]?.clientId ?? '')
  const runningCount = addedRows.filter((r) => r.running).length

  const grandTotalValue = addedRows.reduce((acc, r) => acc + r.totalFishValue, 0)
  const grandTotalCount = addedRows.reduce((acc, r) => acc + r.totalFishCount, 0)
  const grandSellableValue = addedRows.reduce((acc, r) => acc + r.sellableFishValue, 0)
  const grandSellableCount = addedRows.reduce((acc, r) => acc + r.sellableFishCount, 0)
  const grandKeptCount = Math.max(0, grandTotalCount - grandSellableCount)
  const grandSoldGold = addedRows.reduce((acc, r) => acc + r.soldGoldSession, 0)
  const grandSoldFish = addedRows.reduce((acc, r) => acc + r.soldFishSession, 0)

  return (
    <div className={styles.page}>
      <Toolbar
        end={
          <div className={styles.actions}>
            <Button tone="line" onClick={() => run('overview')}>
              Refresh
            </Button>
            {addedRows.length > 0 && (
              <>
                <Button tone="go" disabled={runningCount === addedRows.length} onClick={() => run('set_all_running', { running: true })}>
                  Start all
                </Button>
                <Button tone="stop" disabled={runningCount === 0} onClick={() => run('set_all_running', { running: false })}>
                  Stop all
                </Button>
              </>
            )}
          </div>
        }
      >
        {availableToAdd.length > 0 ? (
          <div className={styles.addRow}>
            <Select value={addId} onChange={(e) => setSelectedToAdd(e.target.value)} aria-label="Character to add">
              {availableToAdd.map((r) => (
                <option key={r.clientId} value={r.clientId}>
                  {r.characterName} · {r.mapName}
                </option>
              ))}
            </Select>
            <Button
              tone="line"
              onClick={() => {
                if (!addId) return
                run('add_character', { clientId: addId })
                setExpanded(addId)
              }}
            >
              + Add character
            </Button>
          </div>
        ) : (
          <span className={styles.state} data-on={runningCount > 0 || undefined}>
            {addedRows.length === 0 ? 'No connected characters' : `${runningCount} of ${addedRows.length} fishing`}
          </span>
        )}
      </Toolbar>

      {error && <Notice tone="bad">{error}</Notice>}

      {addedRows.length > 0 && (
        <div className={styles.summaryBar}>
          <div className={styles.summaryCard}>
            <span className={styles.summaryLabel}>Fish in bags (NPC value)</span>
            <span className={styles.summaryValue} data-tone="gold">
              {formatGold(grandTotalValue)}
            </span>
            <span className={styles.summarySub}>
              {formatNumber(grandTotalCount)} fish across {addedRows.length} {addedRows.length === 1 ? 'character' : 'characters'}
            </span>
          </div>
          <div className={styles.summaryCard}>
            <span className={styles.summaryLabel}>Ready to sell</span>
            <span className={styles.summaryValue} data-tone="go">
              {formatGold(grandSellableValue)}
            </span>
            <span className={styles.summarySub}>
              {formatNumber(grandSellableCount)} sellable · {formatNumber(grandKeptCount)} kept
            </span>
          </div>
          <div className={styles.summaryCard}>
            <span className={styles.summaryLabel}>Sold this session</span>
            <span className={styles.summaryValue}>{formatGold(grandSoldGold)}</span>
            <span className={styles.summarySub}>{formatNumber(grandSoldFish)} fish sold to NPC</span>
          </div>
        </div>
      )}

      {addedRows.length === 0 ? (
        <Empty title="No characters added to Fishing">
          {availableToAdd.length > 0
            ? 'Pick a character above and click "+ Add character" to track its bait, fish NPC value, and run Fishing SP automation.'
            : 'Inject NosVibeBOT into a game client first, then add it here.'}
        </Empty>
      ) : (
        <div className={styles.frame}>
          <table className={styles.table}>
            <thead>
              <tr>
                <th>Character</th>
                <th>Status</th>
                <th>Bait</th>
                <th>Etc Bag</th>
                <th>Fish Value (NPC)</th>
                <th>Casts / Bites</th>
                <th>Time</th>
                <th>Actions</th>
              </tr>
            </thead>
            <tbody>
              {addedRows.map((row) => {
                const isOpen = expanded === row.clientId
                const elapsed = row.elapsedMs + (row.running && state ? Math.max(0, now - state.at) : 0)
                const freeSlots = Math.max(0, row.etcTotalSlots - row.etcUsedSlots)
                const bagLow = row.config.autoSell && freeSlots <= row.config.sellWhenFreeSlotsLe
                const canSell = !row.selling && row.sellableFishCount > 0 && Boolean(row.config.sellNpcVnum)
                const canReset = row.casts > 0 || row.elapsedMs > 0 || row.soldGoldSession > 0 || row.soldFishSession > 0

                return (
                  <Fragment key={row.clientId}>
                    <tr>
                      <th scope="row">
                        <div>{row.characterName}</div>
                        <small className={styles.sub}>{row.mapName}</small>
                      </th>
                      <td>
                        <span
                          className={styles.state}
                          data-on={(row.running && !row.selling) || undefined}
                          data-selling={row.selling || undefined}
                        >
                          {row.phase}
                        </span>
                      </td>
                      <td className={styles.mono} data-bad={row.baitCount === 0 || undefined}>
                        {row.baitCount}
                      </td>
                      <td className={styles.mono} data-warn={bagLow || undefined}>
                        {row.etcUsedSlots}/{row.etcTotalSlots}
                        <small className={styles.sub}>{freeSlots} free</small>
                      </td>
                      <td className={styles.mono}>
                        <span className={styles.gold}>{formatGold(row.totalFishValue)}</span>
                        <small className={styles.sub}>
                          {row.sellableFishValue !== row.totalFishValue
                            ? `Sell: ${formatGold(row.sellableFishValue)}`
                            : `${formatNumber(row.totalFishCount)} fish`}
                          {row.soldGoldSession > 0 ? ` · Sold ${formatGold(row.soldGoldSession)}` : ''}
                        </small>
                      </td>
                      <td className={styles.mono}>
                        {row.casts} / {row.normalBites}
                        {row.legendaryBites > 0 && <span className={styles.legendary}> · ★ {row.legendaryBites}</span>}
                      </td>
                      <td className={styles.mono}>{formatDuration(elapsed)}</td>
                      <td>
                        <div className={styles.actions}>
                          <Button
                            small
                            tone={row.running ? 'stop' : 'go'}
                            onClick={() => run(row.running ? 'stop' : 'start', { clientId: row.clientId })}
                          >
                            {row.running ? 'Stop' : 'Start'}
                          </Button>
                          <Button
                            small
                            tone="line"
                            disabled={!canSell}
                            title={
                              !row.config.sellNpcVnum
                                ? 'Select a Shop NPC in Settings first'
                                : row.sellableFishCount === 0
                                  ? 'No sellable fish in bag'
                                  : `Sell ${row.sellableFishCount} fish for ${formatGold(row.sellableFishValue)}`
                            }
                            onClick={() => run('sell_now', { clientId: row.clientId })}
                          >
                            {row.selling ? 'Selling…' : 'Sell'}
                          </Button>
                          <Button small tone="line" onClick={() => setExpanded(isOpen ? null : row.clientId)}>
                            {isOpen ? 'Hide' : 'Settings'}
                          </Button>
                          <Button small tone="line" disabled={!canReset} onClick={() => run('reset_stats', { clientId: row.clientId })}>
                            Reset
                          </Button>
                          <Button
                            small
                            onClick={() => {
                              if (isOpen) setExpanded(null)
                              run('remove_character', { clientId: row.clientId })
                            }}
                          >
                            Remove
                          </Button>
                        </div>
                      </td>
                    </tr>
                    {isOpen && (
                      <tr>
                        <td colSpan={8} className={styles.panelCell}>
                          <CharacterSettingsPanel
                            row={row}
                            onSave={(config) => run('set_config', { clientId: row.clientId, config })}
                            onToggleExclude={(vnum) => run('toggle_exclude', { clientId: row.clientId, vnum })}
                            onSellNow={() => run('sell_now', { clientId: row.clientId })}
                            onRefreshNpcs={() => run('refresh_npcs', { clientId: row.clientId })}
                          />
                        </td>
                      </tr>
                    )}
                  </Fragment>
                )
              })}
            </tbody>
          </table>
        </div>
      )}
    </div>
  )
}

export default definePlugin({ page: Page })
