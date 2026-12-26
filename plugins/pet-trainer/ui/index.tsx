import { definePlugin, usePlugin, usePluginEvents } from '@nosvibebot/plugin-sdk'
import { Button, Field, Notice, Select, Switch } from '@nosvibebot/ui'
import { useEffect, useState } from 'react'
import styles from './styles.module.css'

type SparringTier = 'auto' | 'weakAndMedium' | 'weak' | 'medium' | 'strong'
type PetSafety = 'safe' | 'mainSpecies' | 'manualLock' | 'customName'

interface PetTrainerConfig {
  clientId?: string | null
  catchVnum: number
  fodderVnums: number[]
  protectedPetIds: number[]
  protectNamedPets: boolean
  maxExtractStar: number
  sparringTier: SparringTier
  catchBatchSize: number
  targetStarLevel: number
  autoCatchPets: boolean
  autoReturnMiniland: boolean
  autoSummonSparring: boolean
  autoExtractEssence: boolean
  autoEvolvePets: boolean
  targetEvolveCount: number
}

interface TrainerClientView {
  clientId: string
  pid: number
  characterName: string
  mapId: number
  mapName: string
  inMiniland: boolean
  connected: boolean
  essences: [number, number, number, number, number]
  sparringCages: number
  skillsCount: number
  hasTrainerSp: boolean
}

interface PetRosterView {
  petId: number
  vnum: number
  name: string
  level: number
  star: number
  trainingLevel: number
  maxTrainingLevel: number
  trainingLevelKnown: boolean
  trainXp: number
  trainXpMax: number
  inMiniland: boolean
  following: boolean
  safety: PetSafety
  manuallyProtected: boolean
  readyToEvolve: boolean
  readyToExtract: boolean
}

interface SessionStats {
  caught: number
  sparringSummoned: number
  evolved: number
  extracted: number
  trainingLevelUps: number
  evolvedToTarget: number
}

interface OverviewSnapshot {
  config: PetTrainerConfig
  clients: TrainerClientView[]
  pets: PetRosterView[]
  running: boolean
  phase: string
  stats: SessionStats
  recording: boolean
  recordedPackets: number
  logPath?: string | null
  lastError?: string | null
}

const MARKERS: [string, string][] = [
  ['EXIT_MINILAND', 'Exit Miniland'],
  ['CATCH_PET', 'Catch Pet'],
  ['ENTER_MINILAND', 'Return to Miniland'],
  ['SUMMON_SPARRING', 'Summon Sparring'],
  ['EXTRACT_ESSENCE', 'Extract Essence'],
  ['EVOLVE_PET', 'Evolve Pet'],
]

function safetyLabel(pet: PetRosterView): { text: string; tone: 'protected' | 'ready' | 'safe' } {
  if (pet.safety === 'mainSpecies') return { text: 'Protected (Main)', tone: 'protected' }
  if (pet.safety === 'manualLock') return { text: 'Protected (Locked)', tone: 'protected' }
  if (pet.safety === 'customName') return { text: 'Protected (Named)', tone: 'protected' }
  if (pet.readyToEvolve) return { text: 'Ready to Evolve', tone: 'ready' }
  if (pet.readyToExtract) return { text: 'Ready to Extract', tone: 'ready' }
  if (pet.following) return { text: 'Following', tone: 'safe' }
  if (pet.star === 0) return { text: 'Syncing ★…', tone: 'safe' }
  if (pet.trainingLevelKnown && pet.trainingLevel >= pet.maxTrainingLevel) return { text: 'Maxed', tone: 'ready' }
  return { text: 'Fodder · Trainable', tone: 'safe' }
}

function parseVnumList(raw: string, fallback: number): number[] {
  const nums = raw
    .split(/[^0-9]+/)
    .map((s) => Number.parseInt(s, 10))
    .filter((n) => Number.isFinite(n) && n > 0 && n <= 65535)
  return nums.length > 0 ? Array.from(new Set(nums)) : [fallback]
}

function Page() {
  const plugin = usePlugin()
  const [data, setData] = useState<OverviewSnapshot>()
  const [error, setError] = useState<string>()
  const [fodderText, setFodderText] = useState('')
  const [showRecorder, setShowRecorder] = useState(false)

  const show = (snap: OverviewSnapshot) => {
    setData(snap)
    setFodderText((prev) => (prev === '' ? snap.config.fodderVnums.join(', ') : prev))
    setError(undefined)
  }

  useEffect(() => {
    let active = true
    plugin.call<OverviewSnapshot>('overview').then(
      (res) => {
        if (!active) return
        setData(res)
        setFodderText(res.config.fodderVnums.join(', '))
        setError(undefined)
      },
      (e: Error) => active && setError(e.message),
    )
    return () => {
      active = false
    }
  }, [plugin])

  usePluginEvents<OverviewSnapshot>({}, (snap) => {
    setData(snap)
    setError(undefined)
  })

  const run = (method: string, params?: unknown) =>
    plugin.call<OverviewSnapshot>(method, params).then(show, (e: Error) => setError(e.message))

  if (!data) return null

  const cfg = data.config
  const connected = data.clients.filter((c) => c.connected)
  const selected = connected.find((c) => c.clientId === cfg.clientId)
  const patch = (next: Partial<PetTrainerConfig>) => run('update_config', { config: { ...cfg, ...next } })

  const protectedCount = data.pets.filter((p) => p.safety !== 'safe').length
  const safeCount = data.pets.length - protectedCount

  const applyFodderList = () => {
    const parsed = parseVnumList(fodderText, cfg.catchVnum)
    setFodderText(parsed.join(', '))
    patch({ fodderVnums: parsed })
  }

  return (
    <div className={styles.page}>
      <div className={styles.header}>
        <div className={styles.titleWrap}>
          <h2>Pet Trainer · Automated Battle Pass Loop</h2>
          <p className={styles.sub}>
            Catches whitelisted fodder in NosVille, batch-trains pets on Sparring Monsters in Miniland, extracts essences, and evolves
            automatically with 3-layer main pet protection.
          </p>
        </div>
        <div className={styles.actions}>
          {data.running ? (
            <Button tone="stop" onClick={() => run('stop_loop')}>
              Stop Loop
            </Button>
          ) : (
            <Button tone="go" disabled={!selected || !selected.hasTrainerSp} onClick={() => run('start_loop')}>
              Start Loop
            </Button>
          )}
          <Button tone="line" onClick={() => run('overview')}>
            Refresh
          </Button>
        </div>
      </div>

      {(error || data.lastError) && <Notice tone="bad">{error || data.lastError}</Notice>}

      <section className={styles.statusBar}>
        <div className={styles.phaseWrap}>
          <span className={styles.dot} data-running={data.running || undefined} />
          <span className={styles.phaseText}>{data.phase}</span>
        </div>
        <div className={styles.statsStrip}>
          <span className={styles.statPill}>Caught: {data.stats.caught}</span>
          <span className={styles.statPill}>Train Lv↑: {data.stats.trainingLevelUps}</span>
          <span className={styles.statPill}>Essences: {data.stats.extracted}</span>
          {cfg.targetEvolveCount > 0 && (
            <span className={styles.statPill} data-goal>
              Goal ({cfg.targetStarLevel}★): {data.stats.evolvedToTarget}/{cfg.targetEvolveCount}
            </span>
          )}
          <span className={styles.statPill}>All Evos: {data.stats.evolved}</span>
          <span className={styles.statPill}>Sparring: {data.stats.sparringSummoned}</span>
        </div>
      </section>

      <div className={styles.grid}>
        <section className={styles.card}>
          <h4>Trainer character &amp; materials</h4>
          <div className={styles.fieldGroup}>
            <label>Pet Trainer character</label>
            <Select
              aria-label="Pet Trainer character"
              value={cfg.clientId ?? ''}
              disabled={data.running || data.recording}
              onChange={(e) => patch({ clientId: e.target.value || null })}
            >
              <option value="">— Select connected account —</option>
              {connected.map((c) => (
                <option key={c.clientId} value={c.clientId}>
                  {c.characterName} · {c.mapName || `Map ${c.mapId}`} (PID {c.pid})
                </option>
              ))}
            </Select>
          </div>

          {selected ? (
            <>
              <div className={styles.pills}>
                <span className={styles.pill} data-ok={selected.inMiniland || undefined}>
                  {selected.inMiniland ? 'In Miniland' : selected.mapName || `Map ${selected.mapId}`}
                </span>
                <span className={styles.pill} data-ok={selected.hasTrainerSp || undefined} data-warn={!selected.hasTrainerSp || undefined}>
                  {selected.hasTrainerSp ? 'Pet Trainer SP' : 'Equip Pet Trainer SP!'}
                </span>
                <span className={styles.pill} data-warn={selected.sparringCages === 0 || undefined}>
                  Cages (2673): {selected.sparringCages}
                </span>
              </div>
              <div className={styles.fieldGroup}>
                <label>Pet Essences in inventory (2666–2670)</label>
                <div className={styles.pills}>
                  {selected.essences.map((qty, idx) => (
                    <span key={idx} className={styles.pill}>
                      {idx + 1}★: {qty}
                    </span>
                  ))}
                </div>
              </div>
            </>
          ) : (
            <span className={styles.sub}>Select a connected account with Pet Trainer SP equipped.</span>
          )}

          <div className={styles.divider} />
          <h4>Main Pet Safety (3-Layer Guard)</h4>
          <p className={styles.safetyHint}>
            Only pets whose vnum is in the <b>Fodder Whitelist</b>, unnamed (<code>@</code>), not manually locked, and at or below{' '}
            <b>Max extract ★</b> can ever be extracted. Server confirmation (<code>qnai #guri^451</code>) is re-verified before every
            extraction.
          </p>
          <div className={styles.fieldGroup}>
            <label>Fodder vnum whitelist (comma-separated, default 333 = Chicken)</label>
            <div className={styles.inlineInput}>
              <Field mono value={fodderText} placeholder="333" onChange={(e) => setFodderText(e.target.value)} onBlur={applyFodderList} />
              <Button small tone="line" onClick={applyFodderList}>
                Apply
              </Button>
            </div>
          </div>
          <label className={styles.row}>
            <span>Catch monster vnum (NosVille)</span>
            <Field
              type="number"
              min={1}
              max={65535}
              mono
              className={styles.numInput}
              value={cfg.catchVnum}
              onChange={(e) => {
                const vnum = Math.max(1, Math.min(65535, Number(e.target.value) || 333))
                const nextList = cfg.fodderVnums.includes(vnum) ? cfg.fodderVnums : [...cfg.fodderVnums, vnum]
                setFodderText(nextList.join(', '))
                patch({ catchVnum: vnum, fodderVnums: nextList })
              }}
            />
          </label>
          <label className={styles.row}>
            <span>Max ★ allowed for Extract Essence</span>
            <Field
              type="number"
              min={1}
              max={4}
              mono
              className={styles.numInput}
              value={cfg.maxExtractStar}
              onChange={(e) => patch({ maxExtractStar: Math.max(1, Math.min(4, Number(e.target.value) || 2)) })}
            />
          </label>
          <label className={styles.row}>
            <span>Auto-protect pets with custom names</span>
            <Switch checked={cfg.protectNamedPets} onChange={(e) => patch({ protectNamedPets: e.target.checked })} />
          </label>
        </section>

        <section className={styles.card}>
          <h4>Loop settings</h4>
          <label className={styles.row}>
            <span>Sparring Monster tier</span>
            <Select
              aria-label="Sparring Monster tier"
              className={styles.tierSelect}
              value={cfg.sparringTier}
              onChange={(e) => patch({ sparringTier: e.target.value as SparringTier })}
            >
              <option value="auto">Auto (Weak → Med → Strong)</option>
              <option value="weakAndMedium">Weak + Medium (fast early)</option>
              <option value="weak">Weak (cast 2)</option>
              <option value="medium">Medium (cast 6)</option>
              <option value="strong">Strong (cast 8)</option>
            </Select>
          </label>
          <label className={styles.row}>
            <span>Fodder pets per batch</span>
            <Field
              type="number"
              min={1}
              max={30}
              mono
              className={styles.numInput}
              value={cfg.catchBatchSize}
              onChange={(e) => patch({ catchBatchSize: Math.max(1, Math.min(30, Number(e.target.value) || 5)) })}
            />
          </label>
          <label className={styles.row}>
            <span>Target evolution ★ level</span>
            <Field
              type="number"
              min={1}
              max={5}
              mono
              className={styles.numInput}
              value={cfg.targetStarLevel}
              onChange={(e) => patch({ targetStarLevel: Math.max(1, Math.min(5, Number(e.target.value) || 2)) })}
            />
          </label>
          <label className={styles.row}>
            <span>Goal: {cfg.targetStarLevel}★ evolutions only (0 = unlimited)</span>
            <Field
              type="number"
              min={0}
              max={500}
              mono
              className={styles.numInput}
              value={cfg.targetEvolveCount ?? 0}
              onChange={(e) => patch({ targetEvolveCount: Math.max(0, Math.min(500, Number(e.target.value) || 0)) })}
            />
          </label>
          {cfg.targetStarLevel >= 2 && cfg.autoExtractEssence && cfg.maxExtractStar < cfg.targetStarLevel - 1 && (
            <Notice tone="warn">
              To evolve pets to {cfg.targetStarLevel}★ automatically, set <b>Max ★ allowed for Extract Essence</b> to at least{' '}
              {cfg.targetStarLevel - 1}★ (e.g. 3★ → 4★ needs 2× 3★ Essence).
            </Notice>
          )}
          <div className={styles.divider} />
          <label className={styles.row}>
            <span>Exit Miniland &amp; catch fodder</span>
            <Switch checked={cfg.autoCatchPets} onChange={(e) => patch({ autoCatchPets: e.target.checked })} />
          </label>
          <label className={styles.row}>
            <span>Return to Miniland after catching</span>
            <Switch checked={cfg.autoReturnMiniland} onChange={(e) => patch({ autoReturnMiniland: e.target.checked })} />
          </label>
          <label className={styles.row}>
            <span>Summon Sparring Monster &amp; batch train</span>
            <Switch checked={cfg.autoSummonSparring} onChange={(e) => patch({ autoSummonSparring: e.target.checked })} />
          </label>
          <label className={styles.row}>
            <span>Extract Pet Essences (maxed fodder)</span>
            <Switch checked={cfg.autoExtractEssence} onChange={(e) => patch({ autoExtractEssence: e.target.checked })} />
          </label>
          <label className={styles.row}>
            <span>Evolve pets &amp; repeat loop</span>
            <Switch checked={cfg.autoEvolvePets} onChange={(e) => patch({ autoEvolvePets: e.target.checked })} />
          </label>
        </section>
      </div>

      <section className={styles.card}>
        <div className={styles.rosterHeader}>
          <h4>Miniland Pet Roster</h4>
          <div className={styles.pills}>
            <span className={styles.pill} data-protected>
              Protected: {protectedCount}
            </span>
            <span className={styles.pill} data-ok>
              Fodder: {safeCount}
            </span>
          </div>
        </div>
        {data.pets.length === 0 ? (
          <p className={styles.sub}>
            No pets detected yet. Enter Miniland with the selected character (or click Refresh) to inspect your pets and verify protection
            locks before starting.
          </p>
        ) : (
          <div className={styles.tableWrap}>
            <table className={styles.rosterTable}>
              <thead>
                <tr>
                  <th>Pet ID</th>
                  <th>Vnum</th>
                  <th>Name</th>
                  <th>★</th>
                  <th>Training</th>
                  <th>Status</th>
                  <th>Guard</th>
                </tr>
              </thead>
              <tbody>
                {data.pets.map((pet) => {
                  const badge = safetyLabel(pet)
                  return (
                    <tr key={pet.petId} data-protected={pet.safety !== 'safe' || undefined}>
                      <td className={styles.mono}>{pet.petId}</td>
                      <td className={styles.mono}>{pet.vnum}</td>
                      <td>{pet.name === '@' ? 'Default (@)' : pet.name}</td>
                      <td className={styles.mono}>{pet.star > 0 ? `${pet.star}★` : '?'}</td>
                      <td className={styles.mono}>
                        {pet.trainingLevelKnown ? `${pet.trainingLevel}/${pet.maxTrainingLevel || '?'}` : '—'}
                        {pet.trainXpMax > 0 ? ` (${pet.trainXp}/${pet.trainXpMax})` : ''}
                      </td>
                      <td>
                        <span className={styles.badge} data-tone={badge.tone}>
                          {badge.text}
                        </span>
                      </td>
                      <td>
                        {pet.safety === 'mainSpecies' ? (
                          <span className={styles.sub}>Species locked</span>
                        ) : (
                          <Button small tone="line" onClick={() => run('toggle_protect_pet', { petId: pet.petId })}>
                            {pet.manuallyProtected ? 'Unlock' : 'Lock'}
                          </Button>
                        )}
                      </td>
                    </tr>
                  )
                })}
              </tbody>
            </table>
          </div>
        )}
      </section>

      <section className={styles.card}>
        <div className={styles.rosterHeader}>
          <h4>Diagnostics · Packet recorder</h4>
          <Button small tone="line" onClick={() => setShowRecorder((v) => !v)}>
            {showRecorder || data.recording ? 'Hide' : 'Show'}
          </Button>
        </div>
        {(showRecorder || data.recording) && (
          <>
            <div className={styles.actions}>
              {data.recording ? (
                <>
                  <span className={styles.status} data-rec>
                    Recording ({data.recordedPackets} packets)…
                  </span>
                  <Button tone="stop" onClick={() => run('stop_record')}>
                    Stop recording
                  </Button>
                </>
              ) : (
                <>
                  <Button tone="go" disabled={!selected} onClick={() => run('start_record')}>
                    Record packets
                  </Button>
                  <Button tone="line" onClick={() => run('clear_log')}>
                    Clear log
                  </Button>
                </>
              )}
            </div>
            {data.recording && (
              <div className={styles.actions}>
                {MARKERS.map(([label, text]) => (
                  <Button key={label} small tone="line" onClick={() => run('mark_log', { label })}>
                    Mark: {text}
                  </Button>
                ))}
              </div>
            )}
            {data.logPath && <div className={styles.logPath}>Log: {data.logPath}</div>}
          </>
        )}
      </section>
    </div>
  )
}

export default definePlugin({ page: Page })
