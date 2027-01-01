// What the UI knows about macros: the kinds of steps and checks a player can put
// together, how they read in words, how steps are numbered (as the NosVibeBOT numbers them
// while they run) and what a macro is allowed to do. The shapes themselves are generated
// from crates/configs/src/macros.rs (see ../protocol.ts).

import type {
  BagType,
  BotAction,
  BotHelp,
  CastTarget,
  Check,
  CheckType,
  Cmp,
  MacroBotConfigs,
  MacroCharacter,
  MacroConfig,
  MonsterKind,
  Permission,
  Program,
  Step,
  StepType,
  Trigger,
} from '../../protocol.ts'
import { MACRO_API } from '../../protocol.ts'

// ---- steps --------------------------------------------------------------------

export type StepGroup = 'Move' | 'Fight' | 'Items' | 'Time-space' | 'Wait' | 'Decide' | 'Together' | 'Bot' | 'Tell' | 'Advanced'

export interface StepKind {
  type: StepType
  label: string
  group: StepGroup
  /** What the step does, for the menu that adds steps. */
  hint: string
  create: () => Step
  /** Kept for macros that have it, no longer offered. */
  old?: boolean
}

/** Every kind of step, in the order the menu offers them. */
export const STEP_KINDS: StepKind[] = [
  {
    type: 'walk_path',
    label: 'Walk a route',
    group: 'Move',
    hint: 'Walk through points and portals picked on the map, optionally fighting monsters along the way.',
    create: () => ({ type: 'walk_path', points: [], fightAlongWay: false, fightRadius: 0 }),
  },
  {
    type: 'map_steps',
    label: 'On a map',
    group: 'Move',
    hint: 'The steps to do on one map, such as a room of a time-space: they start once the character is there and the first monsters came, so no wait is needed after the portal.',
    create: () => ({ type: 'map_steps', spawnSeconds: 3, steps: [] }),
  },
  {
    type: 'wait_for_map',
    label: 'Wait for map',
    group: 'Move',
    hint: 'Wait until the character is on a map (after a scroll, say).',
    create: () => ({ type: 'wait_for_map', mapId: 1, timeoutSeconds: 30 }),
  },
  { type: 'walk_to', label: 'Walk to', group: 'Move', hint: 'Walk to a cell.', old: true, create: () => ({ type: 'walk_to', x: 0, y: 0 }) },
  {
    type: 'use_portal',
    label: 'Go through portal',
    group: 'Move',
    hint: 'Walk onto a portal and wait for the next map.',
    old: true,
    create: () => ({ type: 'use_portal', x: 0, y: 0 }),
  },
  {
    type: 'fight',
    label: 'Fight here until clear',
    group: 'Fight',
    hint: 'The bot fights and loots where the character is, with its configs, until nothing has been left for a few seconds (so late monsters and waves are fought too).',
    create: () => ({ type: 'fight', radius: 0, timeoutSeconds: 0, clearSeconds: 3 }),
  },
  {
    type: 'kill_monsters',
    label: 'Kill monsters around',
    group: 'Fight',
    hint: 'Fight matching monsters around (or set radius 0 to roam the whole map using A* pathfinding and grab quest drops).',
    create: () => ({ type: 'kill_monsters', radius: 8, timeoutSeconds: 0 }),
  },
  {
    type: 'cast_skill',
    label: 'Cast skill',
    group: 'Fight',
    hint: 'Cast a skill on the character (a buff), the nearest enemy, or another character of the macro.',
    create: () => ({ type: 'cast_skill', skill: { vnum: 0, name: '' }, target: 'character' }),
  },
  {
    type: 'use_item',
    label: 'Use item',
    group: 'Items',
    hint: 'Use an item: a potion, a mount, a scroll, a wing…',
    create: () => ({ type: 'use_item', item: { vnum: 0, name: '' } }),
  },
  {
    type: 'pick_up_items',
    label: 'Pick up items',
    group: 'Items',
    hint: 'Pick up what lies around and is the character’s to take.',
    create: () => ({ type: 'pick_up_items', radius: 8 }),
  },
  {
    type: 'talk_to_npc',
    label: 'Talk to NPC',
    group: 'Items',
    hint: 'Walk up to the nearest NPC of a kind and talk to it.',
    create: () => ({ type: 'talk_to_npc', npc: { vnum: 0, name: '' } }),
  },
  {
    type: 'rest',
    label: 'Sit or stand',
    group: 'Items',
    hint: 'Sit down to regain HP and MP, or stand up.',
    create: () => ({ type: 'rest', rest: true }),
  },
  {
    type: 'skip_dialogs',
    label: 'Skip NPC dialogs',
    group: 'Time-space',
    hint: 'From here on, story dialogs and the time-space mentor are clicked away without showing; dialogs with a choice still show.',
    create: () => ({ type: 'skip_dialogs', skip: true }),
  },
  {
    type: 'enter_time_space',
    label: 'Enter time-space',
    group: 'Time-space',
    hint: 'Walk onto the time-space stone and enter; it is started whenever it offers to (on entering, or on the portal out of the first room).',
    create: () => ({ type: 'enter_time_space', start: true, timeoutSeconds: 30 }),
  },
  {
    type: 'start_time_space',
    label: 'Start time-space',
    group: 'Time-space',
    hint: 'Start the time-space whenever it offers to; not needed after “Enter time-space … and start it”.',
    create: () => ({ type: 'start_time_space', timeoutSeconds: 0 }),
  },
  {
    type: 'pull_levers',
    label: 'Pull levers',
    group: 'Time-space',
    hint: 'Walk to the levers that are not pulled yet and pull them, if there are any.',
    create: () => ({ type: 'pull_levers', radius: 0 }),
  },
  {
    type: 'finish_time_space',
    label: 'Take reward and leave',
    group: 'Time-space',
    hint: 'Once the time-space is over (walk onto its last portal right before this), take the reward and leave.',
    create: () => ({ type: 'finish_time_space' }),
  },
  {
    type: 'clear_time_space',
    label: 'Clear time-space (auto)',
    group: 'Time-space',
    hint: 'Enters the stone, explores rooms via rsfn/rsfp, clears mobs/levers, optionally collects a required item before exiting, and claims the reward.',
    create: () => ({ type: 'clear_time_space', mode: 'clear_all', timeoutSeconds: 600 }),
  },
  {
    type: 'npc_run',
    label: 'NPC dialog action',
    group: 'Time-space',
    hint: 'Walk to an NPC by vnum and send a choice/quest action (e.g. n_run 14 0), filling in its live entity ID automatically.',
    create: () => ({ type: 'npc_run', npc: { vnum: 0, name: '' }, command: 'n_run 14 0' }),
  },
  {
    type: 'npc_quests',
    label: 'NPC quests (accept / turn in)',
    group: 'Time-space',
    hint: 'Walk to a quest NPC, turn in completed quests, claim rewards, and accept available quests up to the max limit (5 for Act 5).',
    create: () => ({ type: 'npc_quests', npc: { vnum: 0, name: '' }, mode: 'both', maxQuests: 5 }),
  },
  {
    type: 'answer_prompt',
    label: 'Answer confirmation prompt',
    group: 'Time-space',
    hint: 'Wait for a Yes/No popup (dlgi / dlg / qna / qnamli / rp) such as accepting a quest or Wings of Return and answer Yes or No.',
    create: () => ({ type: 'answer_prompt', choice: 'yes', timeoutSeconds: 15 }),
  },
  {
    type: 'interact_object',
    label: 'Interact with quest object',
    group: 'Time-space',
    hint: 'Walk to matching ground items or NPCs (quest objects) and interact with them, completing any progress bar.',
    create: () => ({ type: 'interact_object', target: { vnum: 0, name: '' }, radius: 0 }),
  },
  {
    type: 'claim_quest_reward',
    label: 'Claim quest reward',
    group: 'Time-space',
    hint: 'Click "Reward" in the Quest window (qt 4 <slot>) so completed quests pay out and the next quest starts.',
    create: () => ({ type: 'claim_quest_reward', questId: 0, slot: 0 }),
  },
  {
    type: 'run_macro',
    label: 'Run sub-macro',
    group: 'Decide',
    hint: 'Run another saved macro from your library and wait for it to finish, with optional retries on failure.',
    create: () => ({ type: 'run_macro', macroId: '', retryTimes: 0 }),
  },
  {
    type: 'wait',
    label: 'Wait',
    group: 'Wait',
    hint: 'Wait a few seconds: a set time, or a random time between two.',
    create: () => ({ type: 'wait', ms: 1000, maxMs: 2000 }),
  },
  {
    type: 'wait_until',
    label: 'Wait until',
    group: 'Wait',
    hint: 'Wait until something holds, such as 5 monsters around or HP above 90%.',
    create: () => ({ type: 'wait_until', checks: [{ type: 'player_hp', cmp: 'at_least', value: 90 }], any: false, timeoutSeconds: 60 }),
  },
  {
    type: 'repeat',
    label: 'Repeat',
    group: 'Decide',
    hint: 'Do some steps a number of times, or forever.',
    create: () => ({ type: 'repeat', times: 0, steps: [] }),
  },
  {
    type: 'if',
    label: 'If … then … otherwise',
    group: 'Decide',
    hint: 'Do some steps only when something holds.',
    create: () => ({ type: 'if', checks: [{ type: 'player_hp', cmp: 'below', value: 50 }], any: false, then: [], else: [] }),
  },
  {
    type: 'while',
    label: 'Repeat while',
    group: 'Decide',
    hint: 'Do some steps again and again while something holds.',
    create: () => ({ type: 'while', checks: [{ type: 'monsters_around', radius: 8, cmp: 'at_least', value: 1 }], any: false, steps: [] }),
  },
  {
    type: 'stop',
    label: 'Stop the macro',
    group: 'Decide',
    hint: 'End the macro here, for every character.',
    create: () => ({ type: 'stop' }),
  },
  {
    type: 'sync',
    label: 'Wait for each other',
    group: 'Together',
    hint: 'Wait here until the other characters reach their step of the same name, then go on together.',
    create: () => ({ type: 'sync', name: 'together' }),
  },
  {
    type: 'go_to',
    label: 'Go to a character',
    group: 'Together',
    hint: 'Walk up to another character of the macro, if it is on the same map.',
    create: () => ({ type: 'go_to', character: '' }),
  },
  {
    type: 'bot_help',
    label: 'Bot helps with',
    group: 'Bot',
    hint: 'Change what the bot does for the character from here on: items, fighting, picking up.',
    create: () => ({ type: 'bot_help', help: { ...DEFAULT_HELP } }),
  },
  {
    type: 'bot',
    label: 'Bot',
    group: 'Bot',
    hint: 'Start or stop the bot, have it follow its route, or let go of it.',
    create: () => ({ type: 'bot', action: 'route' }),
  },
  { type: 'log', label: 'Write to the log', group: 'Tell', hint: 'A line in the macro log.', create: () => ({ type: 'log', text: '' }) },
  {
    type: 'notify',
    label: 'Tell me',
    group: 'Tell',
    hint: 'A line NosVibeBOT brings to your attention.',
    create: () => ({ type: 'notify', text: '' }),
  },
  {
    type: 'send_packet',
    label: 'Send packet',
    group: 'Advanced',
    hint: 'Send a packet of your own, such as $TpSaved.',
    create: () => ({ type: 'send_packet', direction: 'sent', text: '' }),
  },
  {
    type: 'wait_for_packet',
    label: 'Wait for packet',
    group: 'Advanced',
    hint: 'Wait for a packet from the server, such as a dialog.',
    create: () => ({ type: 'wait_for_packet', direction: 'received', header: '', timeoutSeconds: 10 }),
  },
]

export const STEP_GROUPS: StepGroup[] = ['Move', 'Fight', 'Items', 'Time-space', 'Wait', 'Decide', 'Together', 'Bot', 'Tell', 'Advanced']

// ---- characters -----------------------------------------------------------------

/** What the bot helps a character with unless the macro says otherwise: its items. */
export const DEFAULT_HELP: BotHelp = { items: true, fight: false, pickUp: false, route: false }

/**
 * The key a character of a macro is known by: its name in lowercase, `_` for what is
 * not a letter or digit. Mirrors `character_key` in crates/configs/src/macros.rs.
 */
export function characterKey(name: string): string {
  let key = ''
  for (const c of name.trim().toLowerCase()) {
    if (/[a-z0-9]/.test(c)) key += c
    else if (!key.endsWith('_')) key += '_'
  }
  key = key
    .replace(/^_+|_+$/g, '')
    .replace(/^[0-9]+/, '')
    .slice(0, 24)
    .replace(/^_+|_+$/g, '')
  if (!key) return 'character'
  return RESERVED.includes(key) ? `${key}_` : key
}

const RESERVED = ['all', 'each', 'member', 'self', 'and', 'or', 'not', 'end', 'for', 'if', 'in', 'do', 'nil', 'true', 'false']

/** A new character of a macro, with nothing to do yet. */
export function newCharacter(name: string, program: Program = { type: 'steps', steps: [] }): MacroCharacter {
  return { name, bot: { ...DEFAULT_HELP }, program }
}

/** A name for one more character of a macro that none of the others has. */
export function freshName(characters: MacroCharacter[]): string {
  const taken = new Set(characters.map((c) => characterKey(c.name)))
  for (let n = characters.length + 1; ; n++) {
    const name = `Character ${n}`
    if (!taken.has(characterKey(name))) return name
  }
}

/** A macro as it was saved before it had characters, or as it is now. */
export interface LegacyMacro {
  api?: number
  trigger?: Trigger
  characters?: MacroCharacter[]
  control?: 'take_over' | 'alongside'
  bot?: MacroBotConfigs
  program?: Program
}

/** A macro as macros are now: one character for a macro saved before they had any. */
export function upgradeMacro(config: MacroConfig | LegacyMacro): MacroConfig {
  if (config.characters && config.characters.length > 0) {
    return {
      api: config.api ?? MACRO_API,
      trigger: config.trigger ?? { type: 'manual' },
      characters: config.characters.map((c) => ({ ...c, bot: { ...DEFAULT_HELP, ...c.bot } })),
    }
  }
  const legacy = config as LegacyMacro
  const character = newCharacter('Character', legacy.program ?? { type: 'steps', steps: [] })
  if (legacy.bot && Object.values(legacy.bot).some(Boolean)) character.configs = legacy.bot
  if (legacy.control === 'alongside') character.bot = { items: true, fight: true, pickUp: true, route: true }
  return { api: legacy.api ?? MACRO_API, trigger: legacy.trigger ?? { type: 'manual' }, characters: [character] }
}

export const stepKindOf = (type: StepType) => STEP_KINDS.find((kind) => kind.type === type) ?? STEP_KINDS[0]!

/** The lists of steps inside a step, with what they are called. */
export function innerLists(step: Step): { key: 'then' | 'else' | 'steps'; label: string; steps: Step[] }[] {
  switch (step.type) {
    case 'if':
      return [
        { key: 'then', label: 'Then', steps: step.then ?? [] },
        { key: 'else', label: 'Otherwise', steps: step.else ?? [] },
      ]
    case 'repeat':
    case 'while':
      return [
        {
          key: 'steps',
          label: step.type === 'repeat' ? (step.times === 0 ? 'Forever' : `${step.times} times`) : 'While it holds',
          steps: step.steps,
        },
      ]
    case 'map_steps':
      return [{ key: 'steps', label: 'There', steps: step.steps }]
    default:
      return []
  }
}

/** How many steps a step is, counting itself and those inside it. */
export function sizeOf(step: Step): number {
  return 1 + innerLists(step).reduce((sum, list) => sum + list.steps.reduce((inner, s) => inner + sizeOf(s), 0), 0)
}

/** Every step, those inside others too, in the order they are numbered (from 1). */
export function flatten(steps: Step[]): Step[] {
  return steps.flatMap((step) => [step, ...innerLists(step).flatMap((list) => flatten(list.steps))])
}

const seconds = (ms: number) => `${Number((ms / 1000).toFixed(2))} s`
const refName = (ref: { vnum: number; name: string }, otherwise: string) => (ref.name ? ref.name : ref.vnum ? `#${ref.vnum}` : otherwise)

export const BOT_ACTION: Record<BotAction, string> = {
  standby: 'Bot only uses items',
  route: 'Bot follows its route',
  start: 'Start the bot',
  stop: 'Stop the bot',
  pause: 'Bot only uses items',
  resume: 'Let go of the bot',
}
const CAST_TARGET: Record<Exclude<CastTarget, 'member'>, string> = { character: 'on the character', nearest_enemy: 'on the nearest enemy' }

/** What the bot helps with, in a few words. */
export function helpText(help: BotHelp): string {
  if (help.route) return 'keeps playing its route'
  const parts = [help.items && 'items', help.fight && 'fighting', help.pickUp && 'picking up'].filter(Boolean)
  return parts.length ? parts.join(', ') : 'nothing'
}

/** A step in a few words. */
export function stepText(step: Step): string {
  switch (step.type) {
    case 'walk_to':
      return `Walk to ${step.x}, ${step.y}`
    case 'use_portal':
      return `Go through the portal at ${step.x}, ${step.y}`
    case 'wait_for_map':
      return `Wait for ${step.mapName || `map ${step.mapId}`}`
    case 'wait':
      return step.maxMs !== undefined && step.maxMs > step.ms
        ? `Wait ${Number((step.ms / 1000).toFixed(2))}–${seconds(step.maxMs)}`
        : `Wait ${seconds(step.ms)}`
    case 'map_steps':
      return `On ${step.mapId ? step.mapName || `map ${step.mapId}` : 'the map'}`
    case 'use_item':
      return `Use ${refName(step.item, 'an item')}`
    case 'cast_skill':
      return `Cast ${refName(step.skill, 'a skill')} ${step.target === 'member' ? `on ${step.member || 'another character'}` : CAST_TARGET[step.target]}`
    case 'kill_monsters': {
      const target = step.monsters?.length ? step.monsters.map((m) => m.name || `#${m.vnum}`).join(', ') : 'the monsters'
      return step.radius === 0 ? `Kill ${target} across the whole map` : `Kill ${target} within ${step.radius} cells`
    }
    case 'pick_up_items':
      return `Pick up items within ${step.radius} cells`
    case 'walk_path': {
      const portals = step.points.filter((point) => point.portal).length
      const fightSuffix = step.fightAlongWay ? ' (fight along way)' : ''
      if (step.points.length === 0) return `Walk a route${fightSuffix}`
      return `Walk a route of ${step.points.length - portals} points${portals ? `, ${portals} portal${portals > 1 ? 's' : ''}` : ''}${fightSuffix}`
    }
    case 'go_to':
      return `Go to ${step.character || 'a character'}`
    case 'sync':
      return `Wait for each other at “${step.name}”`
    case 'bot_help':
      return `Bot helps with ${helpText(step.help)}`
    case 'fight':
      return step.radius > 0 ? `Fight within ${step.radius} cells until clear` : 'Fight here until clear'
    case 'talk_to_npc':
      return `Talk to ${refName(step.npc, 'an NPC')}`
    case 'rest':
      return step.rest ? 'Sit down' : 'Stand up'
    case 'bot':
      return BOT_ACTION[step.action]
    case 'send_packet':
      return `Send “${step.text}”`
    case 'wait_for_packet':
      return `Wait for a “${step.header}” packet`
    case 'log':
      return `Log “${step.text}”`
    case 'notify':
      return `Tell me “${step.text}”`
    case 'if':
      return `If ${checksText(step.checks, step.any)}`
    case 'repeat':
      return step.times === 0 ? 'Repeat forever' : `Repeat ${step.times} times`
    case 'while':
      return `Repeat while ${checksText(step.checks, step.any)}`
    case 'wait_until':
      return `Wait until ${checksText(step.checks, step.any)}`
    case 'stop':
      return 'Stop the macro'
    case 'skip_dialogs':
      return step.skip ? 'Skip NPC dialogs' : 'Show NPC dialogs again'
    case 'enter_time_space':
      return `Enter the time-space${step.stone ? ` at ${step.stone.x}, ${step.stone.y}` : ''}${step.start ? ' and start it' : ''}`
    case 'start_time_space':
      return step.timeoutSeconds > 0 ? `Start the time-space within ${step.timeoutSeconds} s` : 'Start the time-space when it offers to'
    case 'pull_levers':
      return step.radius > 0 ? `Pull the levers within ${step.radius} cells` : 'Pull the levers'
    case 'finish_time_space':
      return step.leaveOnly ? 'Leave the time-space' : 'Take the reward and leave'
    case 'clear_time_space': {
      const at = step.stone ? ` at ${step.stone.x}, ${step.stone.y}` : ''
      const mode = step.mode === 'rush_to_exit' ? 'rush to exit' : 'clear rooms'
      const req = step.requiredItem?.vnum ? `, collect ${step.requiredCount ?? 1}× ${refName(step.requiredItem, 'item')}` : ''
      return `Clear time-space${at} (${mode}${req})`
    }
    case 'npc_run':
      return `Run “${step.command || '…'}” on ${refName(step.npc, 'an NPC')}`
    case 'npc_quests': {
      const who = refName(step.npc, 'an NPC')
      const max = step.maxQuests ?? 5
      if (step.mode === 'turn_in_only') return `Turn in quests at ${who}`
      if (step.mode === 'accept_only') return `Accept quests (max ${max}) from ${who}`
      return `Turn in & accept quests (max ${max}) at ${who}`
    }
    case 'answer_prompt': {
      const choice = step.choice === 'no' ? 'No' : 'Yes'
      return step.contains ? `Answer ${choice} to prompt containing “${step.contains}”` : `Answer ${choice} to next prompt`
    }
    case 'interact_object':
      return `Interact with ${refName(step.target, 'object')}${step.radius > 0 ? ` within ${step.radius} cells` : ''}`
    case 'claim_quest_reward':
      if ((step.slot ?? 0) > 0) return `Claim quest reward (slot ${step.slot})`
      if ((step.questId ?? 0) > 0) return `Claim reward for quest #${step.questId}`
      return 'Claim completed quest reward'
    case 'run_macro':
      return `Run sub-macro “${step.macroName || step.macroId || '…'}”${(step.retryTimes ?? 0) > 0 ? ` (retry up to ${step.retryTimes}×)` : ''}`
  }
}

// ---- checks -------------------------------------------------------------------

export const CMP_LABEL: Record<Cmp, string> = { below: 'below', at_most: 'at most', equal: 'exactly', at_least: 'at least', above: 'above' }
export const CMPS: Cmp[] = ['below', 'at_most', 'equal', 'at_least', 'above']

export const BAGS: BagType[] = ['main', 'etc', 'equipment', 'specialists', 'costumes']

export interface CheckKind {
  type: CheckType
  label: string
  create: () => Check
}

/** Every kind of check, in the order they are offered. */
export const CHECK_KINDS: CheckKind[] = [
  { type: 'player_hp', label: 'HP (%)', create: () => ({ type: 'player_hp', cmp: 'below', value: 50 }) },
  { type: 'player_mp', label: 'MP (%)', create: () => ({ type: 'player_mp', cmp: 'below', value: 50 }) },
  { type: 'monsters_around', label: 'Monsters around', create: () => ({ type: 'monsters_around', radius: 8, cmp: 'at_least', value: 1 }) },
  { type: 'players_around', label: 'Players around', create: () => ({ type: 'players_around', radius: 15, cmp: 'at_least', value: 1 }) },
  { type: 'items_around', label: 'Items on the ground', create: () => ({ type: 'items_around', radius: 8, cmp: 'at_least', value: 1 }) },
  { type: 'item_count', label: 'Item count', create: () => ({ type: 'item_count', item: { vnum: 0, name: '' }, cmp: 'below', value: 5 }) },
  { type: 'free_slots', label: 'Free bag slots', create: () => ({ type: 'free_slots', bag: 'main', cmp: 'below', value: 3 }) },
  { type: 'on_map', label: 'On map', create: () => ({ type: 'on_map', mapId: 1, not: false }) },
  { type: 'skill_ready', label: 'Skill is ready', create: () => ({ type: 'skill_ready', skill: { vnum: 0, name: '' }, not: false }) },
  { type: 'pet_hp', label: 'Pet HP (%)', create: () => ({ type: 'pet_hp', cmp: 'below', value: 30 }) },
  { type: 'partner_hp', label: 'Partner HP (%)', create: () => ({ type: 'partner_hp', cmp: 'below', value: 30 }) },
  { type: 'player_level', label: 'Level', create: () => ({ type: 'player_level', cmp: 'at_least', value: 50 }) },
  { type: 'gold', label: 'Gold', create: () => ({ type: 'gold', cmp: 'at_least', value: 1_000_000 }) },
  { type: 'bot_running', label: 'Bot is running', create: () => ({ type: 'bot_running', not: false }) },
  { type: 'resting', label: 'Character sits', create: () => ({ type: 'resting', not: false }) },
  { type: 'dead', label: 'Character is dead', create: () => ({ type: 'dead', not: false }) },
  { type: 'has_quest', label: 'Has active quest', create: () => ({ type: 'has_quest', questId: 0, not: false }) },
  { type: 'quest_completed', label: 'Quest completed', create: () => ({ type: 'quest_completed', questId: 0, not: false }) },
  { type: 'active_quests', label: 'Active quests count', create: () => ({ type: 'active_quests', cmp: 'below', value: 5 }) },
]

export const checkKindOf = (type: CheckType) => CHECK_KINDS.find((kind) => kind.type === type) ?? CHECK_KINDS[0]!

/** A check in a few words, such as "HP below 40%". */
export function checkText(check: Check): string {
  const number = (what: string, unit = '') =>
    'cmp' in check ? `${what} ${CMP_LABEL[check.cmp]} ${check.value.toLocaleString()}${unit}` : what
  const not = (yes: string, no: string) => ('not' in check && check.not ? no : yes)
  switch (check.type) {
    case 'player_hp':
      return number('HP', '%')
    case 'player_mp':
      return number('MP', '%')
    case 'player_level':
      return number('level')
    case 'gold':
      return number('gold')
    case 'pet_hp':
      return number('pet HP', '%')
    case 'partner_hp':
      return number('partner HP', '%')
    case 'free_slots':
      return number(`free slots in ${check.bag}`)
    case 'item_count':
      return number(refName(check.item, 'an item'))
    case 'monsters_around':
      return number(`monsters within ${check.radius}`)
    case 'players_around':
      return number(`players within ${check.radius}`)
    case 'items_around':
      return number(`items within ${check.radius}`)
    case 'on_map':
      return not(`on ${check.mapName || `map ${check.mapId}`}`, `not on ${check.mapName || `map ${check.mapId}`}`)
    case 'skill_ready':
      return not(`${refName(check.skill, 'the skill')} is ready`, `${refName(check.skill, 'the skill')} is not ready`)
    case 'bot_running':
      return not('the bot runs', 'the bot does not run')
    case 'resting':
      return not('sitting', 'not sitting')
    case 'dead':
      return not('dead', 'alive')
    case 'has_quest': {
      const q = check.questId > 0 ? `quest #${check.questId}` : 'an active quest'
      return not(`has ${q}`, `does not have ${q}`)
    }
    case 'quest_completed': {
      const q = check.questId > 0 ? `quest #${check.questId}` : 'main quest'
      return not(`${q} completed`, `${q} not completed`)
    }
    case 'active_quests':
      return number('active quests')
    case 'of':
      return `${check.character}: ${checkText(check.check)}`
  }
}

export function checksText(checks: Check[], any?: boolean): string {
  if (checks.length === 0) return 'always'
  return checks.map(checkText).join(any ? ' or ' : ' and ')
}

// ---- triggers -------------------------------------------------------------------

export function triggerText(trigger: Trigger): string {
  switch (trigger.type) {
    case 'manual':
      return 'By hand'
    case 'interval':
      return trigger.seconds % 60 === 0 && trigger.seconds >= 60 ? `Every ${trigger.seconds / 60} min` : `Every ${trigger.seconds} s`
    case 'condition':
      return `When ${checksText(trigger.checks, trigger.any)}`
    case 'map_entered':
      return trigger.mapId === undefined ? 'On every new map' : `On arriving at ${trigger.mapName || `map ${trigger.mapId}`}`
    case 'packet':
      return `On a “${trigger.header}” packet`
  }
}

// ---- permissions ------------------------------------------------------------------

export const PERMISSIONS: { key: Permission; label: string; danger: string }[] = [
  {
    key: 'packets',
    label: 'Send packets',
    danger: 'Can send anything to the game server in your name, including what gets an account banned.',
  },
  { key: 'login', label: 'Log in and out', danger: 'Can leave the game and pick servers and characters.' },
  { key: 'party', label: 'Control other characters', danger: 'Can control the other characters connected to this NosVibeBOT.' },
]

/**
 * What a macro does beyond playing the characters, found in its steps. Mirrors
 * `MacroConfig::permissions` in crates/configs/src/macros.rs.
 */
export function permissionsOf(config: MacroConfig): Permission[] {
  const all = new Set<Permission>()
  for (const character of upgradeMacro(config).characters) {
    // These send packets of their own (see the timespace and dialogs API).
    for (const step of flatten(character.program.steps)) if (PACKET_STEPS.includes(step.type)) all.add('packets')
  }
  return PERMISSIONS.map(({ key }) => key).filter((key) => all.has(key))
}

/** The steps that send packets of their own. */
const PACKET_STEPS: StepType[] = [
  'send_packet',
  'skip_dialogs',
  'enter_time_space',
  'start_time_space',
  'pull_levers',
  'finish_time_space',
  'clear_time_space',
  'npc_run',
  'npc_quests',
  'answer_prompt',
  'interact_object',
  'claim_quest_reward',
  'run_macro',
]

/** A macro that does nothing yet. */
export function emptyMacro(): MacroConfig {
  return { api: MACRO_API, trigger: { type: 'manual' }, characters: [newCharacter('Character')] }
}

/** A list of monsters, as a step or a check names them, from the entries of a catalog. */
export const monsterOf = (entry: { vnum: number; name: string; icon: number }): MonsterKind => ({
  vnum: entry.vnum,
  name: entry.name,
  icon: entry.icon,
})
