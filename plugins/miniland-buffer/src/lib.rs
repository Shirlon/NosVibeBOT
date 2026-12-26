#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nosvibebot_plugin_api::{
    Call, Character, Host, PacketBatch, Plugin, Result, Stream, Value, async_trait, bail,
    game::{ClientStatus, Entity, EntityKey, EntityType, Position, Skill, SkillTarget, packets::PacketDirection},
    gamefiles::ImageRef,
};
use serde::{Deserialize, Serialize};

const MINILAND_MAP_ID: u32 = 20_001;

pub fn plugin() -> impl Plugin {
    MinilandBufferPlugin { states: Arc::new(Mutex::new(HashMap::new())) }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountConfig {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    target_names: String,
    #[serde(default = "default_true")]
    only_in_miniland: bool,
    #[serde(default)]
    show_all_skills: bool,
    #[serde(default)]
    skill_order: Vec<u32>,
    #[serde(default = "default_cast_delay_ms")]
    cast_delay_ms: u64,
    #[serde(default = "default_retrigger_secs")]
    retrigger_cooldown_secs: u64,
}

fn default_true() -> bool {
    true
}
fn default_cast_delay_ms() -> u64 {
    1100
}
fn default_retrigger_secs() -> u64 {
    8
}

impl Default for AccountConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            target_names: String::new(),
            only_in_miniland: true,
            show_all_skills: false,
            skill_order: Vec::new(),
            cast_delay_ms: default_cast_delay_ms(),
            retrigger_cooldown_secs: default_retrigger_secs(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SkillOption {
    vnum: u32,
    cast_id: u16,
    name: String,
    icon: u16,
    range: u16,
    castable: bool,
    is_support: bool,
    target: String,
    on_cooldown: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountSnapshot {
    client_id: String,
    pid: u32,
    character_name: String,
    connected: bool,
    map_id: u32,
    map_name: String,
    in_miniland: bool,
    portrait_icon: Option<u16>,
    available_skills: Vec<SkillOption>,
    status: String,
    buffing: bool,
    buffed_count: u32,
    last_buffed_target: Option<String>,
    last_error: Option<String>,
    config: AccountConfig,
}

#[derive(Default)]
struct ClientSlot {
    snapshot: AccountSnapshot,
    buff_now_requested: bool,
    settings_loaded: bool,
}

#[derive(Clone)]
struct MinilandBufferPlugin {
    states: Arc<Mutex<HashMap<String, ClientSlot>>>,
}

fn is_miniland_map(map_id: u32, map_name: &str) -> bool {
    map_id == MINILAND_MAP_ID || map_name.to_ascii_lowercase().contains("miniland")
}

fn parse_target_names(raw: &str) -> Vec<String> {
    raw.split([',', ';', '\n']).map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect()
}

fn is_support_skill(skill: &Skill) -> bool {
    skill.castable && matches!(skill.target, Some(SkillTarget::Caster | SkillTarget::SelfOrEntity))
}

fn target_label(target: Option<SkillTarget>) -> &'static str {
    match target {
        Some(SkillTarget::Caster) => "self",
        Some(SkillTarget::SelfOrEntity) => "self/ally",
        Some(SkillTarget::Entity) => "target",
        Some(SkillTarget::Cell) => "cell",
        None => "unknown",
    }
}

fn to_skill_options(skills: &[Skill]) -> Vec<SkillOption> {
    skills
        .iter()
        .filter(|s| s.castable)
        .map(|s| SkillOption {
            vnum: s.vnum,
            cast_id: s.cast_id,
            name: if s.name.is_empty() { format!("Skill #{}", s.vnum) } else { s.name.clone() },
            icon: s.icon,
            range: s.range,
            castable: s.castable,
            is_support: is_support_skill(s),
            target: target_label(s.target).into(),
            on_cooldown: s.cooldown.is_some(),
        })
        .collect()
}

/// Parses `in 1 <name> ...` packets sent by the server when a player enters the map.
fn parse_player_enter(packet: &str) -> Option<(String, u32)> {
    let mut parts = packet.split_whitespace();
    if parts.next()? != "in" || parts.next()? != "1" {
        return None;
    }
    let name = parts.next()?.to_string();
    let _dash = parts.next()?;
    let id = parts.next()?.parse::<u32>().ok()?;
    Some((name, id))
}

/// Parses `out 1 <id>` packets when a player leaves the map.
fn parse_player_leave(packet: &str) -> Option<u32> {
    let mut parts = packet.split_whitespace();
    if parts.next()? != "out" || parts.next()? != "1" {
        return None;
    }
    parts.next()?.parse::<u32>().ok()
}

fn chebyshev(a: Position, b: Position) -> u16 {
    a.x.abs_diff(b.x).max(a.y.abs_diff(b.y))
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 { u32::from(chunk[1]) } else { 0 };
        let b2 = if chunk.len() > 2 { u32::from(chunk[2]) } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((triple >> 6) & 0x3F) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(triple & 0x3F) as usize] as char } else { '=' });
    }
    out
}

fn resolve_character(call: &Call) -> Result<Character> {
    if let Some(ch) = &call.character {
        return Ok(ch.clone());
    }
    if let Some(id) = call.params.get("clientId").and_then(Value::as_str)
        && let Some(ch) = call.host.character(id)
    {
        return Ok(ch);
    }
    bail!("character is not connected")
}

impl MinilandBufferPlugin {
    fn update_slot(&self, character: &Character, f: impl FnOnce(&mut ClientSlot)) {
        {
            let mut map = self.states.lock().unwrap();
            let slot = map.entry(character.client_id().to_string()).or_default();
            if !slot.settings_loaded {
                slot.snapshot.config = character.settings().unwrap_or_default();
                slot.settings_loaded = true;
            }
            f(slot);
        }
        let overview = self.build_overview(character.host());
        let _ = character.host().emit(overview);
    }

    fn build_overview(&self, host: &Host) -> Vec<AccountSnapshot> {
        let map = self.states.lock().unwrap();
        let mut rows = Vec::new();
        for c in host.clients() {
            let connected = c.status == ClientStatus::Connected;
            let (character_name, map_id, map_name, portrait_icon) = c
                .game
                .as_ref()
                .map(|g| (g.player.name.clone(), g.map.id, g.map.name.clone(), g.player.portrait_icon))
                .unwrap_or_else(|| (format!("PID {}", c.pid), 0, String::new(), None));
            let in_miniland = is_miniland_map(map_id, &map_name);

            let mut snap = map.get(&c.id).map(|s| s.snapshot.clone()).unwrap_or_default();
            snap.client_id = c.id.clone();
            snap.pid = c.pid;
            snap.character_name = character_name;
            snap.connected = connected;
            snap.map_id = map_id;
            snap.map_name = map_name;
            snap.in_miniland = in_miniland;
            snap.portrait_icon = portrait_icon;

            if !connected {
                snap.status = "Connect the selected account.".into();
            } else if snap.status.is_empty() {
                snap.status = Self::idle_status(&snap.config, in_miniland);
            }
            rows.push(snap);
        }
        rows
    }

    fn idle_status(cfg: &AccountConfig, in_miniland: bool) -> String {
        if !cfg.enabled {
            return "Auto buff disabled.".into();
        }
        let targets = parse_target_names(&cfg.target_names);
        if targets.is_empty() {
            return "Enter a character name to watch.".into();
        }
        if cfg.skill_order.is_empty() {
            return "Select at least one skill.".into();
        }
        if cfg.only_in_miniland && !in_miniland {
            return "Waiting to enter Miniland…".into();
        }
        format!("Waiting for {}…", cfg.target_names.trim())
    }

    async fn refresh_skills(&self, character: &Character) {
        if let Ok(skills) = character.skills().await {
            let options = to_skill_options(&skills);
            self.update_slot(character, |slot| {
                slot.snapshot.available_skills = options;
            });
        }
    }

    async fn cast_buff_sequence(
        &self,
        character: &Character,
        cfg: &AccountConfig,
        target_name: &str,
        target_entity: Option<(EntityKey, Position)>,
    ) {
        let total = cfg.skill_order.len();
        if total == 0 {
            return;
        }

        self.update_slot(character, |slot| {
            slot.snapshot.buffing = true;
            slot.snapshot.last_error = None;
            slot.snapshot.status = format!("Buffing {target_name} (0/{total})…");
        });

        let self_pos =
            character.host().clients().into_iter().find(|c| c.id == character.client_id()).and_then(|c| c.game.map(|g| g.player.position));
        let self_key = EntityKey { kind: EntityType::Player, id: character.id() };
        let delay = Duration::from_millis(cfg.cast_delay_ms.clamp(350, 5000));

        let mut casted = 0usize;
        for (idx, &vnum) in cfg.skill_order.iter().enumerate() {
            let skills = match character.skills().await {
                Ok(s) => s,
                Err(_) => break,
            };
            let Some(mut skill) = skills.into_iter().find(|s| s.vnum == vnum && s.castable) else {
                continue;
            };

            // If cooldown is almost over (<= 1.8s), wait briefly instead of skipping the buff.
            if let Some(cd) = skill.cooldown {
                if cd.remaining_ms <= 1800 {
                    tokio::time::sleep(Duration::from_millis(u64::from(cd.remaining_ms) + 120)).await;
                    if let Ok(fresh) = character.skills().await
                        && let Some(refreshed) = fresh.into_iter().find(|s| s.vnum == vnum && s.castable)
                    {
                        skill = refreshed;
                    }
                }
                if skill.cooldown.is_some() {
                    continue;
                }
            }

            let target_arg = match skill.target {
                Some(SkillTarget::Caster) | Some(SkillTarget::Cell) | None => None,
                Some(SkillTarget::SelfOrEntity) => match (target_entity, self_pos) {
                    (Some((key, pos)), Some(me)) if skill.range == 0 || chebyshev(me, pos) <= skill.range => Some(key),
                    _ => Some(self_key),
                },
                Some(SkillTarget::Entity) => match (target_entity, self_pos) {
                    (Some((key, pos)), Some(me)) if skill.range == 0 || chebyshev(me, pos) <= skill.range => Some(key),
                    (Some((key, _)), None) => Some(key),
                    _ => continue,
                },
            };

            self.update_slot(character, |slot| {
                slot.snapshot.status = format!("Buffing {target_name}: {} ({}/{total})…", skill.name, idx + 1);
            });

            if let Err(e) = character.use_skill(skill.cast_id, target_arg).await {
                self.update_slot(character, |slot| {
                    slot.snapshot.last_error = Some(format!("Skill {} failed: {e}", skill.name));
                });
            } else {
                casted += 1;
            }

            if idx + 1 < total {
                tokio::time::sleep(delay).await;
            }
        }

        let in_miniland = character
            .host()
            .clients()
            .into_iter()
            .find(|c| c.id == character.client_id())
            .and_then(|c| c.game.map(|g| is_miniland_map(g.map.id, &g.map.name)))
            .unwrap_or(false);

        self.update_slot(character, |slot| {
            slot.snapshot.buffing = false;
            if casted > 0 {
                slot.snapshot.buffed_count = slot.snapshot.buffed_count.saturating_add(1);
                slot.snapshot.last_buffed_target = Some(target_name.to_string());
            }
            slot.snapshot.status = Self::idle_status(&slot.snapshot.config, in_miniland);
        });
    }
}

#[async_trait]
impl Plugin for MinilandBufferPlugin {
    async fn attach(&self, character: Character) -> Result<()> {
        let initial_cfg: AccountConfig = character.settings().unwrap_or_default();
        self.update_slot(&character, |slot| {
            slot.snapshot.config = initial_cfg;
            slot.settings_loaded = true;
        });
        self.refresh_skills(&character).await;

        let mut packet_stream: Option<Stream<PacketBatch>> = None;
        let mut present_targets: HashMap<String, u32> = HashMap::new();
        let mut last_buffed: HashMap<String, Instant> = HashMap::new();
        let mut last_skill_poll = Instant::now() - Duration::from_secs(5);

        loop {
            if character.host().character(character.client_id()).is_none() {
                break;
            }

            let (cfg, buff_now) = {
                let mut map = self.states.lock().unwrap();
                let slot = map.entry(character.client_id().to_string()).or_default();
                let now_req = std::mem::take(&mut slot.buff_now_requested);
                (slot.snapshot.config.clone(), now_req)
            };

            if last_skill_poll.elapsed() >= Duration::from_secs(3) {
                last_skill_poll = Instant::now();
                self.refresh_skills(&character).await;
            }

            let target_list = parse_target_names(&cfg.target_names);
            let target_set: HashSet<String> = target_list.iter().cloned().collect();

            if buff_now {
                let entities = character.entities().await.unwrap_or_default();
                let matched = entities.iter().find_map(|e| match e {
                    Entity::Player(p) if target_set.contains(&p.name.to_ascii_lowercase()) => {
                        Some((p.name.clone(), EntityKey { kind: EntityType::Player, id: p.id }, p.position))
                    }
                    _ => None,
                });
                let (label, target_ent) = match matched {
                    Some((name, key, pos)) => (name, Some((key, pos))),
                    None => (character.name().to_string(), None),
                };
                self.cast_buff_sequence(&character, &cfg, &label, target_ent).await;
                continue;
            }

            let active = cfg.enabled && !target_set.is_empty() && !cfg.skill_order.is_empty();
            if !active {
                packet_stream = None;
                present_targets.clear();
                tokio::time::sleep(Duration::from_millis(400)).await;
                continue;
            }

            if packet_stream.is_none() {
                packet_stream = character.packets().ok();
            }

            let in_miniland = character
                .host()
                .clients()
                .into_iter()
                .find(|c| c.id == character.client_id())
                .and_then(|c| c.game.map(|g| is_miniland_map(g.map.id, &g.map.name)))
                .unwrap_or(false);

            let map_ok = !cfg.only_in_miniland || in_miniland;
            let mut entered_now: Option<(String, Option<(EntityKey, Position)>)> = None;

            let sleep = tokio::time::sleep(Duration::from_millis(500));
            tokio::pin!(sleep);

            if let Some(stream) = packet_stream.as_mut() {
                tokio::select! {
                    batch = stream.next() => {
                        let Some(batch) = batch else {
                            packet_stream = None;
                            continue;
                        };
                        for pkt in &batch.packets {
                            if pkt.direction != PacketDirection::Received {
                                continue;
                            }
                            if pkt.text.starts_with("c_map ") {
                                present_targets.clear();
                            } else if let Some((name, pid)) = parse_player_enter(&pkt.text) {
                                let lower = name.to_ascii_lowercase();
                                if map_ok && target_set.contains(&lower) && !present_targets.contains_key(&lower) {
                                    present_targets.insert(lower.clone(), pid);
                                    let cd = Duration::from_secs(cfg.retrigger_cooldown_secs);
                                    if last_buffed.get(&lower).is_none_or(|t| t.elapsed() >= cd) {
                                        entered_now = Some((name, None));
                                    }
                                }
                            } else if let Some(pid) = parse_player_leave(&pkt.text) {
                                present_targets.retain(|_, v| *v != pid);
                            }
                        }
                    }
                    () = &mut sleep => {}
                }
            } else {
                sleep.await;
            }

            // Reconcile against live entities (also resolves exact position & catches leaves/entries).
            if map_ok && let Ok(entities) = character.entities().await {
                let mut seen_now: HashMap<String, (String, EntityKey, Position)> = HashMap::new();
                for e in &entities {
                    if let Entity::Player(p) = e {
                        let lower = p.name.to_ascii_lowercase();
                        if target_set.contains(&lower) {
                            seen_now.insert(lower, (p.name.clone(), EntityKey { kind: EntityType::Player, id: p.id }, p.position));
                        }
                    }
                }

                // Remove players who have left.
                present_targets.retain(|k, _| seen_now.contains_key(k));

                // Enrich packet-triggered entry with live EntityKey + Position, or detect entry via entities().
                if let Some((ref name, ref mut ent_opt)) = entered_now {
                    if let Some((_, key, pos)) = seen_now.get(&name.to_ascii_lowercase()) {
                        *ent_opt = Some((*key, *pos));
                    }
                } else {
                    let cd = Duration::from_secs(cfg.retrigger_cooldown_secs);
                    for (lower, (name, key, pos)) in &seen_now {
                        if !present_targets.contains_key(lower) {
                            present_targets.insert(lower.clone(), key.id);
                            if last_buffed.get(lower).is_none_or(|t| t.elapsed() >= cd) {
                                entered_now = Some((name.clone(), Some((*key, *pos))));
                                break;
                            }
                        }
                    }
                }
            }

            if let Some((target_name, target_ent)) = entered_now {
                // Short grace pause so the entering player finishes loading into Miniland.
                tokio::time::sleep(Duration::from_millis(650)).await;
                last_buffed.insert(target_name.to_ascii_lowercase(), Instant::now());
                self.cast_buff_sequence(&character, &cfg, &target_name, target_ent).await;
            }
        }

        Ok(())
    }

    async fn call(&self, call: Call) -> Result<Value> {
        match call.method.as_str() {
            "overview" => {
                for c in call.host.clients() {
                    if c.status == ClientStatus::Connected
                        && let Some(ch) = call.host.character(&c.id)
                    {
                        self.refresh_skills(&ch).await;
                    }
                }
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "set_config" => {
                let character = resolve_character(&call)?;
                let cfg: AccountConfig = serde_json::from_value(call.params.get("config").cloned().unwrap_or(call.params))?;
                character.save_settings(&cfg)?;
                let in_ml = call
                    .host
                    .clients()
                    .into_iter()
                    .find(|c| c.id == character.client_id())
                    .and_then(|c| c.game.map(|g| is_miniland_map(g.map.id, &g.map.name)))
                    .unwrap_or(false);
                self.update_slot(&character, |slot| {
                    slot.snapshot.status = Self::idle_status(&cfg, in_ml);
                    slot.snapshot.config = cfg;
                });
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "set_all_enabled" => {
                let enabled = call.params.get("enabled").and_then(Value::as_bool).unwrap_or(false);
                for c in call.host.clients() {
                    if c.status == ClientStatus::Connected
                        && let Some(ch) = call.host.character(&c.id)
                    {
                        let mut cfg: AccountConfig = ch.settings().unwrap_or_default();
                        if enabled && (cfg.target_names.trim().is_empty() || cfg.skill_order.is_empty()) {
                            continue;
                        }
                        cfg.enabled = enabled;
                        let _ = ch.save_settings(&cfg);
                        let in_ml = c.game.as_ref().is_some_and(|g| is_miniland_map(g.map.id, &g.map.name));
                        self.update_slot(&ch, |slot| {
                            slot.snapshot.status = Self::idle_status(&cfg, in_ml);
                            slot.snapshot.config = cfg;
                        });
                    }
                }
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "buff_now" => {
                let character = resolve_character(&call)?;
                self.update_slot(&character, |slot| {
                    slot.buff_now_requested = true;
                });
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "icon" => {
                let character = resolve_character(&call)?;
                let icon = call.params.get("icon").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
                if icon == 0 {
                    return Ok(Value::Null);
                }
                let data_url = character
                    .host()
                    .image(character.client_id(), ImageRef::Icon { id: icon })
                    .await?
                    .map(|png| format!("data:image/png;base64,{}", encode_base64(&png)));
                Ok(serde_json::to_value(data_url)?)
            }
            other => bail!("miniland-buffer plugin has no method `{other}`"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_miniland_enter_and_leave_packets() {
        assert_eq!(parse_player_enter("in 1 Bladusres - 5725 10 12 2 0"), Some(("Bladusres".into(), 5725)));
        assert_eq!(parse_player_enter("in 2 1562 4510804 58 77"), None);
        assert_eq!(parse_player_leave("out 1 5725"), Some(5725));
        assert_eq!(parse_player_leave("out 2 4510804"), None);
    }

    #[test]
    fn parses_multiple_target_names_case_insensitively() {
        assert_eq!(parse_target_names(" Bladusres , AltOne;  altTwo "), vec!["bladusres", "altone", "alttwo"]);
    }
}
