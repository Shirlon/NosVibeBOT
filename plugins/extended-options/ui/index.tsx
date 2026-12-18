import { definePlugin, usePlugin, usePluginEvents } from '@nosvibebot/plugin-sdk'
import { Button, Empty, Notice, Select, Switch, Toolbar } from '@nosvibebot/ui'
import { useEffect, useState } from 'react'
import styles from './styles.module.css'

interface Config {
  added: boolean
  autoRevive: boolean
}

interface RowSnapshot {
  clientId: string
  characterName: string
  phase: string
  revivesCount: number
  config: Config
}

function Page() {
  const plugin = usePlugin()
  const [rows, setRows] = useState<RowSnapshot[]>()
  const [selectedToAdd, setSelectedToAdd] = useState('')
  const [error, setError] = useState<string>()

  useEffect(() => {
    let active = true
    plugin.call<RowSnapshot[]>('overview').then(
      (res) => active && setRows(res),
      (e: Error) => active && setError(e.message),
    )
    return () => {
      active = false
    }
  }, [plugin])

  usePluginEvents<RowSnapshot[]>({}, setRows)

  const run = (method: string, params?: unknown) =>
    plugin.call<RowSnapshot[]>(method, params).then(
      (res) => {
        setRows(res)
        setError(undefined)
      },
      (e: Error) => setError(e.message),
    )

  if (rows === undefined) return null

  const addedRows = rows.filter((r) => r.config.added)
  const availableToAdd = rows.filter((r) => !r.config.added)
  const addId = availableToAdd.some((r) => r.clientId === selectedToAdd) ? selectedToAdd : (availableToAdd[0]?.clientId ?? '')

  return (
    <div className={styles.page}>
      <Toolbar>
        {availableToAdd.length > 0 ? (
          <div className={styles.addRow}>
            <Select value={addId} onChange={(e) => setSelectedToAdd(e.target.value)} aria-label="Character to add">
              {availableToAdd.map((r) => (
                <option key={r.clientId} value={r.clientId}>
                  {r.characterName}
                </option>
              ))}
            </Select>
            <Button tone="line" onClick={() => addId && run('add_character', { clientId: addId })}>
              + Add character
            </Button>
          </div>
        ) : (
          <span className={styles.hint}>
            Automatically revives using Seed of Power (1012), Potion of Salvation (1211), or Potion of Life (9540), even when the main bot
            is stopped.
          </span>
        )}
      </Toolbar>

      {error && <Notice tone="bad">{error}</Notice>}

      {addedRows.length === 0 ? (
        <Empty title="No characters added">Pick a character above to enable automatic revival.</Empty>
      ) : (
        <div className={styles.frame}>
          <table className={styles.table}>
            <thead>
              <tr>
                <th>Character</th>
                <th>Status</th>
                <th>Auto revive</th>
                <th>Revives</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {addedRows.map((row) => {
                const cfg = row.config
                const save = (patch: Partial<Config>) => run('set_config', { clientId: row.clientId, config: { ...cfg, ...patch } })
                return (
                  <tr key={row.clientId}>
                    <th scope="row">{row.characterName}</th>
                    <td>
                      <span className={styles.state} data-on={cfg.autoRevive || undefined}>
                        {row.phase}
                      </span>
                    </td>
                    <td>
                      <Switch checked={cfg.autoRevive} onChange={(e) => save({ autoRevive: e.target.checked })} />
                    </td>
                    <td className={styles.mono}>{row.revivesCount}</td>
                    <td>
                      <Button small onClick={() => run('remove_character', { clientId: row.clientId })}>
                        Remove
                      </Button>
                    </td>
                  </tr>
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
