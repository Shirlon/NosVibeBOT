#![forbid(unsafe_code)]

mod fish;
mod path;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fish::{
    BAIT_ITEM_VNUM, ETC_BAG_TAB, EXP_BUFF_CAST_ID, EXP_BUFF_VNUM, FISH_LINE_CAST_ID, FISH_LINE_VNUM, FishEvent, MAKE_BAIT_CAST_ID,
    MAKE_BAIT_VNUM, PRO_BAIT_CAST_ID, PRO_BAIT_VNUM, REEL_IN_CAST_ID, SHOP_CLOSE_PACKET, THROW_ROD_CAST_ID, is_fish_item, npc_sell_price,
    parse_packet, sell_packet, shopping_packet,
};
use nosvibebot_plugin_api::{
    Call, Character, Host, Plugin, Result, Stream, Value, async_trait, bail,
    game::{BagType, ClientStatus, Entity, EntityKey, EntityType, Position, Skill, SkillTarget, packets::PacketDirection},
    gamefiles::{CatalogKind, ImageRef},
};
use path::{WalkGrid, WalkPlan, approach_spot_for, chebyshev, distance};
use serde::{Deserialize, Serialize};

const WATCHDOG_TIMEOUT: Duration = Duration::from_secs(35);

pub fn plugin() -> impl Plugin {
    FishingPlugin {
        states: Arc::new(Mutex::new(HashMap::new())),
        item_meta: Arc::new(Mutex::new(HashMap::new())),
        grid_cache: Arc::new(Mutex::new(HashMap::new())),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    #[serde(default)]
    added: bool,
    #[serde(default = "default_true")]
    use_fish_line: bool,
    #[serde(default = "default_true")]
    use_exp_buff: bool,
    #[serde(default = "default_true")]
    auto_craft_bait: bool,
    #[serde(default = "default_true")]
    proactive_bait: bool,
    #[serde(default = "default_true")]
    use_pro_bait: bool,
    #[serde(default = "default_true")]
    stop_on_move_or_tp: bool,
    #[serde(default = "default_reaction_delay")]
    reaction_delay_ms: u64,
    #[serde(default = "default_skill_delay")]
    skill_delay_ms: u64,
    #[serde(default)]
    auto_sell: bool,
    #[serde(default)]
    sell_npc_vnum: Option<u32>,
    #[serde(default)]
    sell_npc_name: String,
    #[serde(default = "default_free_slots_trigger")]
    sell_when_free_slots_le: u16,
    #[serde(default)]
    sell_min_fish_value: u64,
    #[serde(default)]
    excluded_vnums: Vec<u32>,
}

fn default_true() -> bool {
    true
}
fn default_reaction_delay() -> u64 {
    1000
}
fn default_skill_delay() -> u64 {
    2000
}
fn default_free_slots_trigger() -> u16 {
    4
}

impl Default for Config {
    fn default() -> Self {
        Self {
            added: false,
            use_fish_line: true,
            use_exp_buff: true,
            auto_craft_bait: true,
            proactive_bait: true,
            use_pro_bait: true,
            stop_on_move_or_tp: true,
            reaction_delay_ms: default_reaction_delay(),
            skill_delay_ms: default_skill_delay(),
            auto_sell: false,
            sell_npc_vnum: None,
            sell_npc_name: String::new(),
            sell_when_free_slots_le: default_free_slots_trigger(),
            sell_min_fish_value: 0,
            excluded_vnums: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct FishSlotView {
    slot: u16,
    vnum: u32,
    name: String,
    icon: u16,
    quantity: u16,
    unit_price: u64,
    total_price: u64,
    excluded: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct NpcOption {
    id: u32,
    vnum: u32,
    name: String,
    x: u16,
    y: u16,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct RowSnapshot {
    client_id: String,
    character_name: String,
    map_id: u32,
    map_name: String,
    running: bool,
    selling: bool,
    sp_ready: bool,
    have_bait: bool,
    bait_count: u32,
    phase: String,
    casts: u32,
    normal_bites: u32,
    legendary_bites: u32,
    bait_crafted: u32,
    elapsed_ms: u64,
    etc_used_slots: u16,
    etc_total_slots: u16,
    total_fish_count: u32,
    total_fish_value: u64,
    sellable_fish_count: u32,
    sellable_fish_value: u64,
    sold_gold_session: u64,
    sold_fish_session: u32,
    fish_slots: Vec<FishSlotView>,
    map_npcs: Vec<NpcOption>,
    saved_spot: Option<(u16, u16)>,
    last_error: Option<String>,
    config: Config,
}

#[derive(Default)]
struct ClientSlot {
    snapshot: RowSnapshot,
    started_at: Option<Instant>,
    accumulated: Duration,
    start_requested: bool,
    stop_requested: bool,
    sell_requested: bool,
}

#[derive(Debug, Clone, Copy)]
struct ItemMeta {
    price: u32,
    item_type: Option<u8>,
    item_subtype: Option<u8>,
}

struct FishingPlugin {
    states: Arc<Mutex<HashMap<String, ClientSlot>>>,
    item_meta: Arc<Mutex<HashMap<u32, ItemMeta>>>,
    grid_cache: Arc<Mutex<HashMap<u32, Arc<WalkGrid>>>>,
}

#[derive(Clone, Copy)]
enum PendingAction {
    CastSequence,
    ReelIn,
}

fn resolve_character(call: &Call) -> Result<Character> {
    if let Some(character) = &call.character {
        return Ok(character.clone());
    }
    if let Some(client_id) = call.params.get("clientId").and_then(|v| v.as_str())
        && let Some(character) = call.host.character(client_id)
    {
        return Ok(character);
    }
    bail!("character is not in the game")
}

fn jitter_ms(max_ms: u64, salt: u64) -> Duration {
    if max_ms == 0 {
        return Duration::ZERO;
    }
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_nanos() as u64).unwrap_or(0);
    let mixed = nanos.wrapping_mul(6364136223846793005).wrapping_add(salt);
    Duration::from_millis((mixed >> 32) % max_ms)
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(n >> 18) & 63] as char);
        out.push(TABLE[(n >> 12) & 63] as char);
        out.push(if chunk.len() > 1 { TABLE[(n >> 6) & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[n & 63] as char } else { '=' });
    }
    out
}

fn find_skill(skills: &[Skill], vnum: u32, cast_id: u16) -> Option<&Skill> {
    skills.iter().find(|s| s.vnum == vnum).or_else(|| skills.iter().find(|s| s.cast_id == cast_id))
}

async fn cast_self_skill(character: &Character, skill: &Skill) -> Result<()> {
    let target = match skill.target {
        Some(SkillTarget::Caster) | None => None,
        _ => Some(EntityKey { kind: EntityType::Player, id: character.id() }),
    };
    character.use_skill(skill.cast_id, target).await
}

async fn check_sp_ready(character: &Character) -> bool {
    character.skills().await.map(|s| find_skill(&s, 0, THROW_ROD_CAST_ID).is_some_and(|sk| sk.castable)).unwrap_or(false)
}

struct BagValuation {
    bait_count: u32,
    etc_used_slots: u16,
    etc_total_slots: u16,
    total_fish_count: u32,
    total_fish_value: u64,
    sellable_fish_count: u32,
    sellable_fish_value: u64,
    fish_slots: Vec<FishSlotView>,
}

impl FishingPlugin {
    fn build_overview(&self, host: &Host) -> Vec<RowSnapshot> {
        let map = self.states.lock().unwrap();
        let mut rows: Vec<RowSnapshot> = host
            .clients()
            .into_iter()
            .filter(|c| c.status == ClientStatus::Connected)
            .filter_map(|c| {
                let game = c.game?;
                let mut snap = if let Some(slot) = map.get(&c.id) {
                    let mut s = slot.snapshot.clone();
                    let extra = slot.started_at.map(|t| t.elapsed()).unwrap_or_default();
                    s.elapsed_ms = u64::try_from((slot.accumulated + extra).as_millis()).unwrap_or(u64::MAX);
                    s
                } else {
                    RowSnapshot { have_bait: true, phase: "Idle".into(), ..Default::default() }
                };
                snap.client_id = c.id;
                snap.character_name = game.player.name;
                snap.map_id = game.map.id;
                snap.map_name = if game.map.name.is_empty() { format!("Map {}", game.map.id) } else { game.map.name };
                Some(snap)
            })
            .collect();
        rows.sort_by(|a, b| a.character_name.cmp(&b.character_name));
        rows
    }

    fn emit_overview(&self, host: &Host) {
        let rows = self.build_overview(host);
        let _ = host.emit(&rows);
    }

    fn update_slot(&self, character: &Character, f: impl FnOnce(&mut ClientSlot)) {
        let client_id = character.client_id().to_string();
        {
            let mut map = self.states.lock().unwrap();
            let slot = map.entry(client_id.clone()).or_default();
            slot.snapshot.client_id = client_id;
            slot.snapshot.character_name = character.name().to_string();
            f(slot);
        }
        self.emit_overview(character.host());
    }

    fn stop_slot(&self, character: &Character, phase: impl Into<String>, err: Option<String>) {
        let phase = phase.into();
        self.update_slot(character, |slot| {
            if let Some(started) = slot.started_at.take() {
                slot.accumulated += started.elapsed();
            }
            slot.snapshot.running = false;
            slot.snapshot.selling = false;
            slot.snapshot.phase = phase;
            slot.snapshot.last_error = err;
            slot.start_requested = false;
            slot.stop_requested = false;
            slot.sell_requested = false;
        });
    }

    async fn lookup_item_meta(&self, character: &Character, vnum: u32) -> ItemMeta {
        if let Some(&cached) = self.item_meta.lock().unwrap().get(&vnum) {
            return cached;
        }
        let meta = match character.host().search(character.client_id(), CatalogKind::Item, vnum.to_string()).await {
            Ok(entries) => entries
                .into_iter()
                .find(|entry| entry.vnum == vnum)
                .map(|entry| ItemMeta { price: entry.price.unwrap_or(0), item_type: entry.item_type, item_subtype: entry.item_subtype })
                .unwrap_or(ItemMeta { price: 0, item_type: None, item_subtype: None }),
            Err(_) => ItemMeta { price: 0, item_type: None, item_subtype: None },
        };
        if meta.price > 0 || meta.item_type.is_some() {
            self.item_meta.lock().unwrap().insert(vnum, meta);
        }
        meta
    }

    async fn evaluate_inventory(&self, character: &Character, excluded_vnums: &[u32]) -> Option<BagValuation> {
        let bags = character.inventory().await.ok()?;
        let bait_count: u32 =
            bags.iter().flat_map(|b| b.items.iter()).filter(|i| i.vnum == BAIT_ITEM_VNUM).map(|i| u32::from(i.quantity)).sum();

        let mut etc_used_slots: u16 = 0;
        let mut etc_total_slots: u16 = 48;
        let mut total_fish_count: u32 = 0;
        let mut total_fish_value: u64 = 0;
        let mut sellable_fish_count: u32 = 0;
        let mut sellable_fish_value: u64 = 0;
        let mut fish_slots: Vec<FishSlotView> = Vec::new();

        if let Some(etc_bag) = bags.iter().find(|b| b.bag_type == BagType::Etc) {
            etc_used_slots = u16::try_from(etc_bag.items.len()).unwrap_or(u16::MAX);
            etc_total_slots = etc_bag.slots.map(u16::from).unwrap_or_else(|| etc_used_slots.max(48));

            for item in &etc_bag.items {
                let meta = self.lookup_item_meta(character, item.vnum).await;
                if !is_fish_item(BagType::Etc, item.vnum, meta.item_type, meta.item_subtype) {
                    continue;
                }
                let unit_price = npc_sell_price(item.vnum, meta.price, meta.item_type);
                let total_price = unit_price.saturating_mul(u64::from(item.quantity));
                let excluded = excluded_vnums.contains(&item.vnum);
                total_fish_count = total_fish_count.saturating_add(u32::from(item.quantity));
                total_fish_value = total_fish_value.saturating_add(total_price);
                if !excluded {
                    sellable_fish_count = sellable_fish_count.saturating_add(u32::from(item.quantity));
                    sellable_fish_value = sellable_fish_value.saturating_add(total_price);
                }
                fish_slots.push(FishSlotView {
                    slot: item.slot,
                    vnum: item.vnum,
                    name: if item.name.is_empty() { format!("Fish {}", item.vnum) } else { item.name.clone() },
                    icon: item.icon,
                    quantity: item.quantity,
                    unit_price,
                    total_price,
                    excluded,
                });
            }
            fish_slots.sort_by_key(|f| f.slot);
        }

        Some(BagValuation {
            bait_count,
            etc_used_slots,
            etc_total_slots,
            total_fish_count,
            total_fish_value,
            sellable_fish_count,
            sellable_fish_value,
            fish_slots,
        })
    }

    fn apply_valuation(slot: &mut ClientSlot, val: BagValuation) {
        slot.snapshot.bait_count = val.bait_count;
        slot.snapshot.etc_used_slots = val.etc_used_slots;
        slot.snapshot.etc_total_slots = val.etc_total_slots;
        slot.snapshot.total_fish_count = val.total_fish_count;
        slot.snapshot.total_fish_value = val.total_fish_value;
        slot.snapshot.sellable_fish_count = val.sellable_fish_count;
        slot.snapshot.sellable_fish_value = val.sellable_fish_value;
        slot.snapshot.fish_slots = val.fish_slots;
    }

    async fn list_map_npcs(&self, character: &Character) -> Vec<NpcOption> {
        let player_pos = character.game().map(|g| g.player.position).unwrap_or(Position { x: 0, y: 0 });
        let Ok(entities) = character.entities().await else {
            return Vec::new();
        };
        let mut npcs: Vec<NpcOption> = entities
            .into_iter()
            .filter_map(|e| match e {
                Entity::Npc(n) if !n.is_pet && !n.is_partner => Some(NpcOption {
                    id: n.id,
                    vnum: u32::from(n.vnum),
                    name: if n.name.is_empty() { format!("NPC {}", n.vnum) } else { n.name },
                    x: n.position.x,
                    y: n.position.y,
                }),
                _ => None,
            })
            .collect();
        npcs.sort_by(|a, b| {
            let da = distance(player_pos, Position { x: a.x, y: a.y });
            let db = distance(player_pos, Position { x: b.x, y: b.y });
            da.total_cmp(&db)
        });
        npcs
    }

    async fn refresh_character_info(&self, character: &Character) {
        let excluded = {
            let map = self.states.lock().unwrap();
            map.get(character.client_id()).map(|s| s.snapshot.config.excluded_vnums.clone()).unwrap_or_default()
        };
        let sp_ready = check_sp_ready(character).await;
        let valuation = self.evaluate_inventory(character, &excluded).await;
        let npcs = self.list_map_npcs(character).await;
        self.update_slot(character, |slot| {
            slot.snapshot.sp_ready = sp_ready;
            if let Some(val) = valuation {
                Self::apply_valuation(slot, val);
            }
            slot.snapshot.map_npcs = npcs;
        });
    }

    async fn ensure_grid(&self, character: &Character, map_id: u32) -> Option<Arc<WalkGrid>> {
        if let Some(grid) = self.grid_cache.lock().unwrap().get(&map_id) {
            return Some(grid.clone());
        }
        let png = character.host().image(character.client_id(), ImageRef::Map { id: map_id }).await.ok().flatten()?;
        let grid = Arc::new(WalkGrid::from_png(&png)?);
        self.grid_cache.lock().unwrap().insert(map_id, grid.clone());
        Some(grid)
    }

    fn is_stop_requested(&self, client_id: &str) -> bool {
        let map = self.states.lock().unwrap();
        map.get(client_id).is_some_and(|s| s.stop_requested)
    }

    async fn walk_to_spot(&self, character: &Character, map_id: u32, goal: Position, max_cheb: u16, timeout: Duration) -> bool {
        let grid = self.ensure_grid(character, map_id).await;
        let mut plan = WalkPlan::default();
        let started = Instant::now();
        let client_id = character.client_id();

        while started.elapsed() < timeout {
            if self.is_stop_requested(client_id) {
                let _ = character.stop().await;
                return false;
            }
            let Some(game) = character.game() else {
                return false;
            };
            if game.map.id != map_id {
                return false;
            }
            if chebyshev(game.player.position, goal) <= max_cheb {
                let _ = character.stop().await;
                return true;
            }
            if let Some(hop) = plan.next_hop(map_id, game.player.position, goal, grid.as_deref()) {
                let _ = character.walk(hop.x, hop.y).await;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let _ = character.stop().await;
        character.game().is_some_and(|g| g.map.id == map_id && chebyshev(g.player.position, goal) <= max_cheb.saturating_add(1))
    }

    async fn run_sell_trip(&self, character: &Character, cfg: &Config, return_spot: Option<Position>, resume_fishing: bool) {
        let Some(game) = character.game() else {
            return;
        };
        let map_id = game.map.id;
        let origin = return_spot.unwrap_or(game.player.position);

        let Some(target_vnum) = cfg.sell_npc_vnum else {
            self.update_slot(character, |slot| {
                slot.snapshot.last_error = Some("Pick a shop NPC in Settings before selling.".into());
            });
            return;
        };

        let npcs = self.list_map_npcs(character).await;
        let Some(npc) = npcs.iter().find(|n| n.vnum == target_vnum).cloned() else {
            self.update_slot(character, |slot| {
                slot.snapshot.map_npcs = npcs;
                slot.snapshot.last_error = Some(format!("Shop NPC (vnum {target_vnum}) is not on this map."));
            });
            return;
        };

        self.update_slot(character, |slot| {
            slot.snapshot.selling = true;
            slot.snapshot.last_error = None;
            slot.snapshot.phase = format!("Walking to {} ({}, {})…", npc.name, npc.x, npc.y);
        });

        let npc_pos = Position { x: npc.x, y: npc.y };
        let grid = self.ensure_grid(character, map_id).await;
        let approach = approach_spot_for(npc_pos, game.player.position, grid.as_deref());
        let arrived = self.walk_to_spot(character, map_id, approach, 2, Duration::from_secs(25)).await;
        if !arrived {
            self.update_slot(character, |slot| {
                slot.snapshot.selling = false;
                slot.snapshot.last_error = Some(format!("Could not reach {} at ({}, {}).", npc.name, npc.x, npc.y));
                slot.snapshot.phase = if resume_fishing { "Fishing — sell aborted".into() } else { "Idle".into() };
            });
            return;
        }

        tokio::time::sleep(Duration::from_millis(250)).await;
        self.update_slot(character, |slot| {
            slot.snapshot.phase = format!("Opening {}'s shop…", npc.name);
        });

        // Exact verified shop open sequence: ncif -> npc_req -> shopping 0 0 2 <npc_id>
        let _ = character.send_packet(PacketDirection::Sent, format!("ncif 2 {}", npc.id)).await;
        tokio::time::sleep(Duration::from_millis(160)).await;
        let _ = character.send_packet(PacketDirection::Sent, format!("npc_req 2 {}", npc.id)).await;
        tokio::time::sleep(Duration::from_millis(350)).await;
        if let Err(e) = character.send_packet(PacketDirection::Sent, shopping_packet(npc.id)).await {
            self.update_slot(character, |slot| {
                slot.snapshot.selling = false;
                slot.snapshot.last_error = Some(format!("Failed to open shop: {e:#}"));
            });
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;

        let Some(fresh) = self.evaluate_inventory(character, &cfg.excluded_vnums).await else {
            let _ = character.send_packet(PacketDirection::Sent, SHOP_CLOSE_PACKET).await;
            self.update_slot(character, |slot| {
                slot.snapshot.selling = false;
                slot.snapshot.last_error = Some("Failed to read inventory before selling.".into());
            });
            return;
        };

        let mut to_sell: Vec<FishSlotView> = fresh.fish_slots.into_iter().filter(|f| !f.excluded && f.unit_price > 0).collect();
        // Sell from highest slot downward so inventory order remains clean.
        to_sell.sort_by_key(|a| std::cmp::Reverse(a.slot));
        let total_stacks = to_sell.len();
        let mut salt = u64::from(character.id());

        for (idx, item) in to_sell.into_iter().enumerate() {
            if self.is_stop_requested(character.client_id()) {
                break;
            }
            self.update_slot(character, |slot| {
                slot.snapshot.phase = format!("Selling {} ×{} ({}/{total_stacks})…", item.name, item.quantity, idx + 1);
            });
            let pkt = sell_packet(npc.id, ETC_BAG_TAB, item.slot, item.quantity);
            if let Err(e) = character.send_packet(PacketDirection::Sent, pkt).await {
                self.update_slot(character, |slot| {
                    slot.snapshot.last_error = Some(format!("Sell failed on {}: {e:#}", item.name));
                });
                break;
            }
            self.update_slot(character, |slot| {
                slot.snapshot.sold_fish_session = slot.snapshot.sold_fish_session.saturating_add(u32::from(item.quantity));
                slot.snapshot.sold_gold_session = slot.snapshot.sold_gold_session.saturating_add(item.total_price);
            });
            salt = salt.wrapping_add(1);
            tokio::time::sleep(Duration::from_millis(360) + jitter_ms(200, salt)).await;
        }

        tokio::time::sleep(Duration::from_millis(300)).await;
        let _ = character.send_packet(PacketDirection::Sent, SHOP_CLOSE_PACKET).await;
        tokio::time::sleep(Duration::from_millis(250)).await;

        if let Some(after) = self.evaluate_inventory(character, &cfg.excluded_vnums).await {
            self.update_slot(character, |slot| Self::apply_valuation(slot, after));
        }

        if resume_fishing && !self.is_stop_requested(character.client_id()) {
            self.update_slot(character, |slot| {
                slot.snapshot.phase = format!("Returning to spot ({}, {})…", origin.x, origin.y);
            });
            let returned = self.walk_to_spot(character, map_id, origin, 0, Duration::from_secs(25)).await;
            if !returned {
                let _ = self.walk_to_spot(character, map_id, origin, 1, Duration::from_secs(6)).await;
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }

        self.update_slot(character, |slot| {
            slot.snapshot.selling = false;
            slot.snapshot.phase = if resume_fishing { "Resuming fishing…".into() } else { "Sold fish".into() };
        });
    }
}

#[async_trait]
impl Plugin for FishingPlugin {
    async fn attach(&self, character: Character) -> Result<()> {
        let client_id = character.client_id().to_string();
        let cfg: Config = character.settings().unwrap_or_default();
        let sp_ready = check_sp_ready(&character).await;
        let valuation = self.evaluate_inventory(&character, &cfg.excluded_vnums).await;
        let npcs = self.list_map_npcs(&character).await;

        self.update_slot(&character, |slot| {
            slot.snapshot.have_bait = true;
            slot.snapshot.sp_ready = sp_ready;
            if let Some(val) = valuation {
                Self::apply_valuation(slot, val);
            }
            slot.snapshot.map_npcs = npcs;
            slot.snapshot.phase = "Idle".into();
            slot.snapshot.config = cfg;
        });

        let mut packet_stream: Option<Stream<nosvibebot_plugin_api::PacketBatch>> = None;
        let mut pending: Option<(PendingAction, Instant)> = None;
        let mut waiting_for_bait_cd = false;
        let mut failed_bait_crafts: u8 = 0;
        let mut last_activity = Instant::now();
        let mut salt: u64 = u64::from(character.id());
        let mut saved_fishing_spot: Option<Position> = None;

        loop {
            if character.host().character(&client_id).is_none() {
                break;
            }

            let (start_req, stop_req, sell_req, running, cfg) = {
                let mut map = self.states.lock().unwrap();
                let slot = map.entry(client_id.clone()).or_default();
                let s = slot.start_requested;
                let st = slot.stop_requested;
                let se = slot.sell_requested;
                slot.start_requested = false;
                slot.stop_requested = false;
                slot.sell_requested = false;
                (s, st, se, slot.snapshot.running, slot.snapshot.config.clone())
            };

            if stop_req && running {
                packet_stream = None;
                pending = None;
                waiting_for_bait_cd = false;
                self.stop_slot(&character, "Stopped", None);
                continue;
            }

            if sell_req {
                pending = None;
                waiting_for_bait_cd = false;
                let spot = saved_fishing_spot.or_else(|| character.game().map(|g| g.player.position));
                self.run_sell_trip(&character, &cfg, spot, running).await;
                if running {
                    last_activity = Instant::now();
                    pending = Some((PendingAction::CastSequence, Instant::now() + Duration::from_millis(500)));
                }
                continue;
            }

            if start_req && !running {
                let skills = character.skills().await.unwrap_or_default();
                let has_rod = find_skill(&skills, 0, THROW_ROD_CAST_ID).is_some_and(|s| s.castable);
                let has_reel = find_skill(&skills, 0, REEL_IN_CAST_ID).is_some_and(|s| s.castable);
                if !skills.is_empty() && (!has_rod || !has_reel) {
                    self.stop_slot(
                        &character,
                        "Fishing SP not equipped",
                        Some("Equip the Fishing Specialist Card before starting.".into()),
                    );
                } else {
                    match character.packets() {
                        Ok(stream) => {
                            let val = self.evaluate_inventory(&character, &cfg.excluded_vnums).await;
                            let spot = character.game().map(|g| g.player.position);
                            saved_fishing_spot = spot;
                            packet_stream = Some(stream);
                            failed_bait_crafts = 0;
                            waiting_for_bait_cd = false;
                            last_activity = Instant::now();
                            pending = Some((PendingAction::CastSequence, Instant::now()));
                            self.update_slot(&character, |slot| {
                                slot.snapshot.running = true;
                                slot.snapshot.sp_ready = true;
                                slot.snapshot.have_bait = true;
                                slot.snapshot.saved_spot = spot.map(|p| (p.x, p.y));
                                if let Some(v) = val {
                                    Self::apply_valuation(slot, v);
                                }
                                slot.snapshot.last_error = None;
                                slot.snapshot.phase = "Starting...".into();
                                if slot.started_at.is_none() {
                                    slot.started_at = Some(Instant::now());
                                }
                            });
                        }
                        Err(e) => {
                            self.stop_slot(&character, "Failed to open packet stream", Some(format!("{e:#}")));
                        }
                    }
                }
            }

            let currently_running = {
                let map = self.states.lock().unwrap();
                map.get(&client_id).is_some_and(|s| s.snapshot.running)
            };

            if !currently_running {
                packet_stream = None;
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }

            let wait_until = pending
                .map(|(_, at)| at.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|| Duration::from_millis(400))
                .min(Duration::from_millis(400));

            let timer = tokio::time::sleep(wait_until);
            tokio::pin!(timer);

            let mut stop_reason: Option<String> = None;
            let mut trigger_auto_sell = false;

            if let Some(ref mut stream) = packet_stream {
                tokio::select! {
                    batch = stream.next() => {
                        let Some(batch) = batch else {
                            packet_stream = None;
                            pending = None;
                            self.stop_slot(&character, "Disconnected", None);
                            continue;
                        };
                        let self_id = character.id();
                        for pkt in batch.packets {
                            if pkt.injected || pkt.direction != PacketDirection::Received {
                                continue;
                            }
                            let Some(ev) = parse_packet(&pkt.text, self_id) else {
                                continue;
                            };
                            match ev {
                                FishEvent::Bite { legendary } => {
                                    last_activity = Instant::now();
                                    waiting_for_bait_cd = false;
                                    failed_bait_crafts = 0;
                                    salt = salt.wrapping_add(1);
                                    let delay = Duration::from_millis(cfg.reaction_delay_ms)
                                        + jitter_ms(250, salt);
                                    pending = Some((PendingAction::ReelIn, Instant::now() + delay));
                                    self.update_slot(&character, |slot| {
                                        if legendary {
                                            slot.snapshot.legendary_bites += 1;
                                            slot.snapshot.phase = "Legendary fish biting!".into();
                                        } else {
                                            slot.snapshot.normal_bites += 1;
                                            slot.snapshot.phase = "Fish biting!".into();
                                        }
                                    });
                                }
                                FishEvent::CycleEnded | FishEvent::FishData => {
                                    last_activity = Instant::now();
                                    failed_bait_crafts = 0;
                                    salt = salt.wrapping_add(1);
                                    let delay = Duration::from_millis(cfg.reaction_delay_ms)
                                        + jitter_ms(300, salt);
                                    pending = Some((PendingAction::CastSequence, Instant::now() + delay));
                                    let val = self.evaluate_inventory(&character, &cfg.excluded_vnums).await;
                                    if let Some(ref v) = val
                                        && cfg.auto_sell
                                        && cfg.sell_npc_vnum.is_some()
                                        && v.sellable_fish_count > 0
                                    {
                                        let free_slots = v.etc_total_slots.saturating_sub(v.etc_used_slots);
                                        let by_slots = free_slots <= cfg.sell_when_free_slots_le;
                                        let by_value = cfg.sell_min_fish_value > 0 && v.sellable_fish_value >= cfg.sell_min_fish_value;
                                        if by_slots || by_value {
                                            trigger_auto_sell = true;
                                        }
                                    }
                                    self.update_slot(&character, |slot| {
                                        slot.snapshot.have_bait = true;
                                        if let Some(v) = val {
                                            Self::apply_valuation(slot, v);
                                        }
                                        slot.snapshot.phase = "Preparing next cast...".into();
                                    });
                                }
                                FishEvent::OutOfBait => {
                                    last_activity = Instant::now();
                                    let val = self.evaluate_inventory(&character, &cfg.excluded_vnums).await;
                                    self.update_slot(&character, |slot| {
                                        slot.snapshot.have_bait = false;
                                        if let Some(v) = val {
                                            Self::apply_valuation(slot, v);
                                        }
                                        slot.snapshot.phase = "Out of bait".into();
                                    });
                                    if cfg.auto_craft_bait {
                                        if failed_bait_crafts >= 2 {
                                            stop_reason = Some("Stopped: out of bait materials".into());
                                            break;
                                        }
                                        waiting_for_bait_cd = true;
                                        pending = Some((
                                            PendingAction::CastSequence,
                                            Instant::now() + Duration::from_millis(cfg.reaction_delay_ms),
                                        ));
                                    } else {
                                        stop_reason = Some("Stopped: out of bait".into());
                                        break;
                                    }
                                }
                                FishEvent::SkillReady(cast_id) => {
                                    if cast_id == MAKE_BAIT_CAST_ID && waiting_for_bait_cd {
                                        waiting_for_bait_cd = false;
                                        pending = Some((
                                            PendingAction::CastSequence,
                                            Instant::now() + Duration::from_millis(cfg.skill_delay_ms),
                                        ));
                                    }
                                }
                                FishEvent::CooldownsReset => {
                                    if waiting_for_bait_cd {
                                        waiting_for_bait_cd = false;
                                        pending = Some((PendingAction::CastSequence, Instant::now()));
                                    }
                                }
                                FishEvent::MapChanged if cfg.stop_on_move_or_tp => {
                                    stop_reason = Some("Stopped: map changed".into());
                                    break;
                                }
                                FishEvent::Teleported if cfg.stop_on_move_or_tp => {
                                    stop_reason = Some("Stopped: teleported".into());
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                    () = &mut timer => {}
                }
            } else {
                timer.await;
            }

            if let Some(reason) = stop_reason {
                packet_stream = None;
                pending = None;
                waiting_for_bait_cd = false;
                self.stop_slot(&character, reason, None);
                continue;
            }

            if trigger_auto_sell {
                waiting_for_bait_cd = false;
                self.run_sell_trip(&character, &cfg, saved_fishing_spot, true).await;
                last_activity = Instant::now();
                pending = Some((PendingAction::CastSequence, Instant::now() + Duration::from_millis(500)));
                continue;
            }

            if pending.is_none() && !waiting_for_bait_cd && last_activity.elapsed() >= WATCHDOG_TIMEOUT {
                last_activity = Instant::now();
                pending = Some((PendingAction::CastSequence, Instant::now()));
            }

            let Some((action, due_at)) = pending else {
                continue;
            };
            if Instant::now() < due_at {
                continue;
            }
            pending = None;

            let skills = character.skills().await.unwrap_or_default();
            match action {
                PendingAction::ReelIn => {
                    last_activity = Instant::now();
                    let reel_res = if skills.is_empty() {
                        character.use_skill(REEL_IN_CAST_ID, None).await
                    } else if let Some(reel) = find_skill(&skills, 0, REEL_IN_CAST_ID).filter(|s| s.castable) {
                        cast_self_skill(&character, reel).await
                    } else {
                        Ok(())
                    };
                    if let Err(e) = reel_res {
                        self.update_slot(&character, |slot| {
                            slot.snapshot.last_error = Some(format!("Reel failed: {e:#}"));
                        });
                    } else {
                        self.update_slot(&character, |slot| {
                            slot.snapshot.phase = "Reeling in...".into();
                        });
                    }
                }
                PendingAction::CastSequence => {
                    last_activity = Instant::now();
                    let have_bait = {
                        let map = self.states.lock().unwrap();
                        map.get(&client_id).is_none_or(|s| s.snapshot.have_bait)
                    };

                    if !have_bait {
                        let bait = find_skill(&skills, MAKE_BAIT_VNUM, MAKE_BAIT_CAST_ID).filter(|s| s.castable);
                        match bait {
                            Some(sk) if sk.cooldown.is_none() => {
                                if cast_self_skill(&character, sk).await.is_ok() {
                                    failed_bait_crafts = failed_bait_crafts.saturating_add(1);
                                    waiting_for_bait_cd = false;
                                    salt = salt.wrapping_add(1);
                                    pending = Some((
                                        PendingAction::CastSequence,
                                        Instant::now() + Duration::from_millis(cfg.skill_delay_ms) + jitter_ms(200, salt),
                                    ));
                                    let val = self.evaluate_inventory(&character, &cfg.excluded_vnums).await;
                                    self.update_slot(&character, |slot| {
                                        slot.snapshot.have_bait = true;
                                        if let Some(v) = val {
                                            Self::apply_valuation(slot, v);
                                        }
                                        slot.snapshot.bait_crafted += 1;
                                        slot.snapshot.phase = "Crafting bait...".into();
                                    });
                                }
                            }
                            Some(_) => {
                                waiting_for_bait_cd = true;
                                self.update_slot(&character, |slot| {
                                    slot.snapshot.phase = "Out of bait — waiting for cooldown".into();
                                });
                            }
                            None => {
                                packet_stream = None;
                                self.stop_slot(&character, "Stopped: out of bait (Make Bait not learned)", None);
                            }
                        }
                        continue;
                    }

                    let next_buff = [
                        (cfg.use_fish_line, FISH_LINE_VNUM, FISH_LINE_CAST_ID, "Casting Fishing Line..."),
                        (cfg.use_exp_buff, EXP_BUFF_VNUM, EXP_BUFF_CAST_ID, "Casting EXP buff..."),
                        (cfg.auto_craft_bait && cfg.proactive_bait, MAKE_BAIT_VNUM, MAKE_BAIT_CAST_ID, "Crafting bait..."),
                    ]
                    .into_iter()
                    .find_map(|(enabled, vnum, cast_id, label)| {
                        if !enabled {
                            return None;
                        }
                        find_skill(&skills, vnum, cast_id)
                            .filter(|s| s.castable && s.cooldown.is_none())
                            .map(|s| (s, label, cast_id == MAKE_BAIT_CAST_ID))
                    });

                    if let Some((buff_skill, label, is_bait)) = next_buff {
                        if let Err(e) = cast_self_skill(&character, buff_skill).await {
                            self.update_slot(&character, |slot| {
                                slot.snapshot.last_error = Some(format!("Buff failed: {e:#}"));
                            });
                        } else {
                            salt = salt.wrapping_add(1);
                            pending = Some((
                                PendingAction::CastSequence,
                                Instant::now() + Duration::from_millis(cfg.skill_delay_ms) + jitter_ms(200, salt),
                            ));
                            let val = if is_bait { self.evaluate_inventory(&character, &cfg.excluded_vnums).await } else { None };
                            self.update_slot(&character, |slot| {
                                if is_bait {
                                    slot.snapshot.bait_crafted += 1;
                                }
                                if let Some(v) = val {
                                    Self::apply_valuation(slot, v);
                                }
                                slot.snapshot.phase = label.into();
                            });
                        }
                        continue;
                    }

                    let pro_bait = if cfg.use_pro_bait {
                        find_skill(&skills, PRO_BAIT_VNUM, PRO_BAIT_CAST_ID).filter(|s| s.castable && s.cooldown.is_none())
                    } else {
                        None
                    };
                    let cast_skill = pro_bait.or_else(|| find_skill(&skills, 0, THROW_ROD_CAST_ID).filter(|s| s.castable));

                    let (cast_res, used_pro) = if skills.is_empty() {
                        (character.use_skill(THROW_ROD_CAST_ID, None).await, false)
                    } else {
                        let Some(skill) = cast_skill else {
                            packet_stream = None;
                            self.stop_slot(
                                &character,
                                "Stopped: Fishing SP unequipped",
                                Some("Fishing cast skill is not available.".into()),
                            );
                            continue;
                        };
                        let used_pro = skill.vnum == PRO_BAIT_VNUM || skill.cast_id == PRO_BAIT_CAST_ID;
                        (cast_self_skill(&character, skill).await, used_pro)
                    };

                    if let Err(e) = cast_res {
                        self.update_slot(&character, |slot| {
                            slot.snapshot.last_error = Some(format!("Cast failed: {e:#}"));
                        });
                    } else {
                        let val = self.evaluate_inventory(&character, &cfg.excluded_vnums).await;
                        self.update_slot(&character, |slot| {
                            slot.snapshot.casts += 1;
                            if let Some(v) = val {
                                Self::apply_valuation(slot, v);
                            }
                            slot.snapshot.last_error = None;
                            slot.snapshot.phase =
                                if used_pro { "Fishing (Pro Bait)...".into() } else { "Fishing — waiting for bite...".into() };
                        });
                    }
                }
            }
        }

        Ok(())
    }

    async fn call(&self, call: Call) -> Result<Value> {
        match call.method.as_str() {
            "overview" => {
                for c in call.host.clients() {
                    if c.status == ClientStatus::Connected
                        && let Some(character) = call.host.character(&c.id)
                    {
                        self.refresh_character_info(&character).await;
                    }
                }
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "add_character" => {
                let character = resolve_character(&call)?;
                let mut cfg: Config = character.settings().unwrap_or_default();
                cfg.added = true;
                character.save_settings(&cfg)?;
                let sp_ready = check_sp_ready(&character).await;
                let valuation = self.evaluate_inventory(&character, &cfg.excluded_vnums).await;
                let npcs = self.list_map_npcs(&character).await;
                self.update_slot(&character, |slot| {
                    slot.snapshot.config = cfg;
                    slot.snapshot.sp_ready = sp_ready;
                    if let Some(val) = valuation {
                        Self::apply_valuation(slot, val);
                    }
                    slot.snapshot.map_npcs = npcs;
                    if slot.snapshot.phase.is_empty() {
                        slot.snapshot.have_bait = true;
                        slot.snapshot.phase = "Idle".into();
                    }
                });
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "remove_character" => {
                let character = resolve_character(&call)?;
                let mut cfg: Config = character.settings().unwrap_or_default();
                cfg.added = false;
                character.save_settings(&cfg)?;
                self.update_slot(&character, |slot| {
                    slot.snapshot.config = cfg;
                    slot.stop_requested = true;
                    slot.start_requested = false;
                });
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "set_config" => {
                let character = resolve_character(&call)?;
                let mut cfg: Config = serde_json::from_value(call.params.get("config").cloned().unwrap_or_else(|| call.params.clone()))?;
                cfg.added = true;
                character.save_settings(&cfg)?;
                let valuation = self.evaluate_inventory(&character, &cfg.excluded_vnums).await;
                self.update_slot(&character, |slot| {
                    slot.snapshot.config = cfg;
                    if let Some(val) = valuation {
                        Self::apply_valuation(slot, val);
                    }
                });
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "toggle_exclude" => {
                let character = resolve_character(&call)?;
                let Some(vnum) = call.params.get("vnum").and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()) else {
                    bail!("missing fish `vnum`")
                };
                let mut cfg: Config = {
                    let map = self.states.lock().unwrap();
                    map.get(character.client_id())
                        .map(|s| s.snapshot.config.clone())
                        .unwrap_or_else(|| character.settings().unwrap_or_default())
                };
                if let Some(pos) = cfg.excluded_vnums.iter().position(|&v| v == vnum) {
                    cfg.excluded_vnums.remove(pos);
                } else {
                    cfg.excluded_vnums.push(vnum);
                    cfg.excluded_vnums.sort_unstable();
                }
                character.save_settings(&cfg)?;
                let valuation = self.evaluate_inventory(&character, &cfg.excluded_vnums).await;
                self.update_slot(&character, |slot| {
                    slot.snapshot.config = cfg;
                    if let Some(val) = valuation {
                        Self::apply_valuation(slot, val);
                    }
                });
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "sell_now" => {
                let character = resolve_character(&call)?;
                self.update_slot(&character, |slot| {
                    slot.sell_requested = true;
                });
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "refresh_npcs" => {
                let character = resolve_character(&call)?;
                let npcs = self.list_map_npcs(&character).await;
                self.update_slot(&character, |slot| {
                    slot.snapshot.map_npcs = npcs;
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
            "start" => {
                let character = resolve_character(&call)?;
                self.update_slot(&character, |slot| {
                    slot.start_requested = true;
                    slot.stop_requested = false;
                });
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "stop" => {
                let character = resolve_character(&call)?;
                self.update_slot(&character, |slot| {
                    slot.stop_requested = true;
                    slot.start_requested = false;
                });
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "set_all_running" => {
                let running = call.params.get("running").and_then(|v| v.as_bool()).unwrap_or(false);
                for c in call.host.clients() {
                    if let Some(character) = call.host.character(&c.id) {
                        let cfg: Config = character.settings().unwrap_or_default();
                        if cfg.added {
                            self.update_slot(&character, |slot| {
                                slot.start_requested = running;
                                slot.stop_requested = !running;
                            });
                        }
                    }
                }
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "reset_stats" => {
                let character = resolve_character(&call)?;
                self.update_slot(&character, |slot| {
                    slot.snapshot.casts = 0;
                    slot.snapshot.normal_bites = 0;
                    slot.snapshot.legendary_bites = 0;
                    slot.snapshot.bait_crafted = 0;
                    slot.snapshot.sold_gold_session = 0;
                    slot.snapshot.sold_fish_session = 0;
                    slot.accumulated = Duration::ZERO;
                    slot.started_at = slot.snapshot.running.then(Instant::now);
                });
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            other => bail!("fishing plugin has no method `{other}`"),
        }
    }
}

#[cfg(test)]
mod tests {
    use nosvibebot_plugin_api::{
        PacketBatch,
        game::packets::{Packet, PacketDirection},
        json,
        testkit::{FakeHost, client},
    };

    use super::*;

    fn new_plugin() -> Arc<FishingPlugin> {
        Arc::new(FishingPlugin {
            states: Arc::new(Mutex::new(HashMap::new())),
            item_meta: Arc::new(Mutex::new(HashMap::new())),
            grid_cache: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    #[tokio::test]
    async fn start_and_stop_control_packet_capture() {
        let fake = FakeHost::new();
        fake.add_client(client("c", 7, "Angler"));
        let host = fake.host();
        let plugin = new_plugin();

        let task = {
            let (plugin, ch) = (plugin.clone(), fake.character("c"));
            tokio::spawn(async move { plugin.attach(ch).await })
        };

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(fake.capturing("c"), 0);

        let call = Call { host: host.clone(), character: host.character("c"), method: "start".into(), params: Value::Null };
        plugin.call(call).await.unwrap();

        tokio::time::timeout(Duration::from_secs(2), async {
            while fake.capturing("c") == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("capture started");

        fake.pass_packets(
            "c",
            PacketBatch {
                packets: vec![Packet {
                    seq: 1,
                    time: 0,
                    direction: PacketDirection::Received,
                    text: "tp 1 7 10 20 0".into(),
                    blocked: false,
                    injected: false,
                }],
                dropped: 0,
            },
        );

        tokio::time::timeout(Duration::from_secs(2), async {
            while fake.capturing("c") > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("capture stopped on tp");

        task.abort();
    }

    #[tokio::test]
    async fn toggles_fish_exclusions_in_config() {
        let fake = FakeHost::new();
        fake.add_client(client("c", 7, "Angler"));
        let host = fake.host();
        let plugin = new_plugin();

        let first = plugin
            .call(Call {
                host: host.clone(),
                character: None,
                method: "toggle_exclude".into(),
                params: json!({ "clientId": "c", "vnum": 10477 }),
            })
            .await
            .unwrap();
        assert_eq!(first[0]["config"]["excludedVnums"], json!([10477]));

        let second = plugin
            .call(Call {
                host: host.clone(),
                character: None,
                method: "toggle_exclude".into(),
                params: json!({ "clientId": "c", "vnum": 10477 }),
            })
            .await
            .unwrap();
        assert_eq!(second[0]["config"]["excludedVnums"], json!([]));
    }
}
