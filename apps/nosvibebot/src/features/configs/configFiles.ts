// Configs as `.yaml` files, as somebody passes one on: dropped into NosVibeBOT, they become
// configs of its library. The YAML library is only fetched when a file is read or written.

import { CONFIG_KINDS } from './library.ts'
import type { ConfigBody, OwnedConfig } from '../../protocol.ts'

export interface ParsedConfigFile {
  name: string
  description?: string
  body: ConfigBody
}

/** Parses YAML text of a NosVibeBOT config (from a file or clipboard). */
export async function parseConfigYamlText(text: string, fallbackName = 'Imported config'): Promise<ParsedConfigFile> {
  const { parse } = await import('yaml')
  let parsed: unknown
  try {
    parsed = parse(text)
  } catch {
    throw new Error(`${fallbackName} is not valid YAML.`)
  }
  const { name, description, kind, config } = (parsed ?? {}) as Record<string, unknown>
  if (typeof kind !== 'string' || !(CONFIG_KINDS as string[]).includes(kind) || config === null || typeof config !== 'object') {
    throw new Error(`${fallbackName} is not a NosVibeBOT config.`)
  }
  return {
    name: typeof name === 'string' && name.trim() ? name.trim() : fallbackName,
    description: typeof description === 'string' ? description.trim() : undefined,
    body: { kind, config } as ConfigBody,
  }
}

/**
 * What a file of a config says: its name and its content. Throws, in words for a person,
 * if it is not such a file. Whether the content makes sense is for the runtime to say.
 */
export async function readConfigFile(file: File): Promise<ParsedConfigFile> {
  const fallback = file.name.replace(/(\.\w+)?\.ya?ml$/i, '')
  return parseConfigYamlText(await file.text(), fallback)
}

/** Serializes any NosVibeBOT config (including macros) to a clean shareable YAML document. */
export async function serializeConfigYaml(item: Pick<OwnedConfig, 'name' | 'description' | 'kind' | 'config'>): Promise<string> {
  const { stringify } = await import('yaml')
  const payload: Record<string, unknown> = { name: item.name }
  if (item.description?.trim()) payload.description = item.description.trim()
  payload.kind = item.kind
  payload.config = item.config
  return stringify(payload)
}

/** Triggers a browser download of a config as `<slug>.<kind>.yaml`. */
export async function downloadConfigYaml(item: Pick<OwnedConfig, 'name' | 'description' | 'kind' | 'config'>): Promise<void> {
  const yaml = await serializeConfigYaml(item)
  const slug =
    item.name
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9-_]+/g, '-')
      .replace(/^-+|-+$/g, '') || item.kind
  const blob = new Blob([yaml], { type: 'text/yaml;charset=utf-8' })
  const url = URL.createObjectURL(blob)
  const link = document.createElement('a')
  link.href = url
  link.download = `${slug}.${item.kind}.yaml`
  document.body.appendChild(link)
  link.click()
  link.remove()
  setTimeout(() => URL.revokeObjectURL(url), 1000)
}
