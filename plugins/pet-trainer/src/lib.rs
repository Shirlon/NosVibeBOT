#![forbid(unsafe_code)]

mod path;
mod protocol;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nosvibebot_plugin_api::{
    Call, Character, Host, Plugin, Result, Value, async_trait, bail,
    game::{Bag, BagType, ClientStatus, Entity, Position, Skill, packets::PacketDirection},
    gamefiles::ImageRef,
};
use path::{WalkGrid, WalkPlan, chebyshev};
use protocol::{
    CAST_EVOLVE, CAST_EXTRACT, CAST_TAME, CAST_WHIP, DEFAULT_CATCH_VNUM, ESSENCE_VNUMS, MINILAND_EXIT_FALLBACK, MINILAND_MAP_ID,
    MINILAND_TRAINING_SPOT, NOSVILLE_MAP_ID, NOSVILLE_MINILAND_PORTAL_FALLBACK, QnaiExtract, SKILL_EVOLVE_VNUM, SKILL_EXTRACT_VNUM,
    SKILL_TAME_VNUM, SKILL_WHIP_VNUM, SPARRING_CAGE_VNUM, SparringKind, SparringTier, WopenEvolve, classify_sparring_monster,
    essence_cost_for_evolution, essence_vnum_for_star, is_essence_extracted, is_max_training_notice, is_pet_caught, is_sparring_monster,
    max_training_level, parse_in_monster, parse_in_pet, parse_out, parse_pet_evolved, parse_pinit_following_pet, parse_qnai_extract,
    parse_sc_p, parse_st_pet, parse_wopen_evolve, pkt_dismiss_pet, pkt_evolve_confirm, pkt_evolve_progress, pkt_evolve_start, pkt_ncif,
    pkt_ptctl_batch, pkt_suctl_batch, pkt_use_skill,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};

const LOG_FILE: &str = "pet-trainer.log";

pub fn plugin() -> impl Plugin {
    PetTrainerPlugin { state: Arc::new(Mutex::new(RuntimeState::default())) }
}

fn default_true() -> bool {
    true
}
fn default_catch_count() -> u32 {
    5
}
fn default_target_star() -> u8 {
    2
}
fn default_max_extract_star() -> u8 {
    2
}
fn default_catch_vnum() -> u16 {
    DEFAULT_CATCH_VNUM
}
fn default_fodder_vnums() -> Vec<u16> {
    vec![DEFAULT_CATCH_VNUM]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PetTrainerConfig {
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default = "default_catch_vnum")]
    catch_vnum: u16,
    #[serde(default = "default_fodder_vnums")]
    fodder_vnums: Vec<u16>,
    #[serde(default)]
    protected_pet_ids: Vec<u32>,
    #[serde(default = "default_true")]
    protect_named_pets: bool,
    #[serde(default = "default_max_extract_star")]
    max_extract_star: u8,
    #[serde(default)]
    sparring_tier: SparringTier,
    #[serde(default = "default_catch_count")]
    catch_batch_size: u32,
    #[serde(default = "default_target_star")]
    target_star_level: u8,
    /// How many pets to evolve to `target_star_level` (or higher) before stopping (`0` = unlimited).
    #[serde(default)]
    target_evolve_count: u32,
    #[serde(default = "default_true")]
    auto_catch_pets: bool,
    #[serde(default = "default_true")]
    auto_return_miniland: bool,
    #[serde(default = "default_true")]
    auto_summon_sparring: bool,
    #[serde(default = "default_true")]
    auto_extract_essence: bool,
    #[serde(default = "default_true")]
    auto_evolve_pets: bool,
}

impl Default for PetTrainerConfig {
    fn default() -> Self {
        Self {
            client_id: None,
            catch_vnum: default_catch_vnum(),
            fodder_vnums: default_fodder_vnums(),
            protected_pet_ids: Vec::new(),
            protect_named_pets: true,
            max_extract_star: default_max_extract_star(),
            sparring_tier: SparringTier::Auto,
            catch_batch_size: default_catch_count(),
            target_star_level: default_target_star(),
            target_evolve_count: 0,
            auto_catch_pets: true,
            auto_return_miniland: true,
            auto_summon_sparring: true,
            auto_extract_essence: true,
            auto_evolve_pets: true,
        }
    }
}

impl PetTrainerConfig {
    fn sanitize(&mut self) {
        self.catch_batch_size = self.catch_batch_size.clamp(1, 30);
        self.target_star_level = self.target_star_level.clamp(1, 5);
        self.target_evolve_count = self.target_evolve_count.min(500);
        self.max_extract_star = self.max_extract_star.clamp(1, 4);
        if self.catch_vnum == 0 {
            self.catch_vnum = DEFAULT_CATCH_VNUM;
        }
        self.fodder_vnums.retain(|&v| v > 0);
        if self.fodder_vnums.is_empty() {
            self.fodder_vnums.push(self.catch_vnum);
        }
        if !self.fodder_vnums.contains(&self.catch_vnum) {
            self.fodder_vnums.push(self.catch_vnum);
        }
        self.fodder_vnums.sort_unstable();
        self.fodder_vnums.dedup();
        self.protected_pet_ids.sort_unstable();
        self.protected_pet_ids.dedup();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum PetSafety {
    Safe,
    MainSpecies,
    ManualLock,
    CustomName,
}

#[derive(Debug, Clone)]
struct TrackedPet {
    pet_id: u32,
    vnum: u16,
    slot: Option<u16>,
    name: String,
    level: u8,
    speed: u8,
    star: u8,
    training_level: u8,
    training_level_known: bool,
    train_xp: u32,
    train_xp_max: u32,
    position: Option<Position>,
    in_miniland: bool,
    following: bool,
}

impl TrackedPet {
    fn is_maxed_for_star(&self) -> bool {
        self.star > 0 && self.training_level_known && self.training_level >= max_training_level(self.star)
    }

    fn has_custom_name(&self) -> bool {
        !self.name.is_empty() && self.name != "@"
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct PetRosterView {
    pet_id: u32,
    vnum: u16,
    name: String,
    level: u8,
    star: u8,
    training_level: u8,
    max_training_level: u8,
    training_level_known: bool,
    train_xp: u32,
    train_xp_max: u32,
    in_miniland: bool,
    following: bool,
    safety: PetSafety,
    manually_protected: bool,
    ready_to_evolve: bool,
    ready_to_extract: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionStats {
    caught: u32,
    sparring_summoned: u32,
    evolved: u32,
    evolved_to_target: u32,
    extracted: u32,
    training_level_ups: u32,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct TrainerClientView {
    client_id: String,
    pid: u32,
    character_name: String,
    map_id: u32,
    map_name: String,
    in_miniland: bool,
    connected: bool,
    essences: [u32; 5],
    sparring_cages: u32,
    skills_count: usize,
    has_trainer_sp: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct OverviewSnapshot {
    config: PetTrainerConfig,
    clients: Vec<TrainerClientView>,
    pets: Vec<PetRosterView>,
    running: bool,
    phase: String,
    stats: SessionStats,
    recording: bool,
    recorded_packets: u64,
    log_path: Option<String>,
    last_error: Option<String>,
}

#[derive(Debug, Clone)]
enum TrainerEvent {
    Caught,
    /// Server-confirmed new star level from `msgi 0 2618 4 <new_star>`.
    Evolved(u8),
    Extracted,
    WopenEvolve(WopenEvolve),
    QnaiExtract(QnaiExtract),
    MaxTrainingNotice,
    SparringSpawned,
}

#[derive(Default)]
struct CharacterRoster {
    pets: BTreeMap<u32, TrackedPet>,
    following_pet_id: Option<u32>,
    sparring_mob_id: Option<u32>,
    events_tx: Option<broadcast::Sender<TrainerEvent>>,
}

impl CharacterRoster {
    fn sender(&mut self) -> broadcast::Sender<TrainerEvent> {
        self.events_tx.get_or_insert_with(|| broadcast::channel(64).0).clone()
    }

    fn subscribe(&mut self) -> broadcast::Receiver<TrainerEvent> {
        self.sender().subscribe()
    }

    fn notify(&mut self, event: TrainerEvent) {
        if let Some(tx) = &self.events_tx {
            let _ = tx.send(event);
        }
    }
}

#[derive(Default)]
struct RuntimeState {
    config: PetTrainerConfig,
    loaded: bool,
    live: HashMap<String, TrainerClientView>,
    rosters: HashMap<String, CharacterRoster>,
    running: bool,
    phase: String,
    stats: SessionStats,
    loop_stop: Option<watch::Sender<bool>>,
    recording: bool,
    recorded_packets: u64,
    record_stop: Option<watch::Sender<bool>>,
    log_path: Option<PathBuf>,
    last_error: Option<String>,
}

#[derive(Clone)]
struct PetTrainerPlugin {
    state: Arc<Mutex<RuntimeState>>,
}

// --- 3-Layer Main Pet Safety Helpers ---

fn pet_safety(pet: &TrackedPet, cfg: &PetTrainerConfig) -> PetSafety {
    if !cfg.fodder_vnums.contains(&pet.vnum) {
        return PetSafety::MainSpecies;
    }
    if cfg.protected_pet_ids.contains(&pet.pet_id) {
        return PetSafety::ManualLock;
    }
    if cfg.protect_named_pets && pet.has_custom_name() {
        return PetSafety::CustomName;
    }
    PetSafety::Safe
}

fn can_train_pet(pet: &TrackedPet, cfg: &PetTrainerConfig, has_existing_sparring: bool) -> bool {
    if pet_safety(pet, cfg) != PetSafety::Safe || !pet.in_miniland || pet.following {
        return false;
    }
    if pet.star == 0 {
        // If a Sparring Monster is already in Miniland, let newly caught / unsynced fodder pets
        // attack it right away (their first XP tick immediately sends `sc_p` with star + training level).
        return has_existing_sparring && (!pet.training_level_known || pet.training_level < 10);
    }
    if pet.star > cfg.target_star_level {
        return false;
    }
    if pet.star == cfg.target_star_level && (!cfg.auto_extract_essence || pet.star > cfg.max_extract_star) {
        return false;
    }
    !pet.training_level_known || pet.training_level < max_training_level(pet.star)
}

/// Computes a safe 2-cell step toward `goal` so the official server accepts `ptctl` packets
/// (NosTale rejects large single-packet teleports in `ptctl`).
fn next_pet_step(from: Position, goal: Position, grid: Option<&WalkGrid>) -> Position {
    if chebyshev(from, goal) <= 2 {
        return goal;
    }
    if let Some(grid) = grid {
        let target = grid.nearest_walkable(goal, 3).unwrap_or((goal.x, goal.y));
        if let Some(cells) = grid.path((from.x, from.y), target)
            && cells.len() > 1
        {
            let idx = (cells.len() - 1).min(2);
            let (x, y) = cells[idx];
            return Position { x, y };
        }
    }
    let dx = (i32::from(goal.x) - i32::from(from.x)).clamp(-2, 2);
    let dy = (i32::from(goal.y) - i32::from(from.y)).clamp(-2, 2);
    Position { x: (i32::from(from.x) + dx).max(0) as u16, y: (i32::from(from.y) + dy).max(0) as u16 }
}

fn record_evolution_stats(stats: &mut SessionStats, target_star_level: u8, new_star: u8) {
    stats.evolved = stats.evolved.saturating_add(1);
    if new_star >= target_star_level {
        stats.evolved_to_target = stats.evolved_to_target.saturating_add(1);
    }
}

fn can_evolve_pet(pet: &TrackedPet, cfg: &PetTrainerConfig, essences: &[u32; 5]) -> bool {
    if !cfg.auto_evolve_pets || pet_safety(pet, cfg) != PetSafety::Safe || !pet.in_miniland || pet.following {
        return false;
    }
    if pet.star == 0 || pet.star >= cfg.target_star_level || !pet.is_maxed_for_star() {
        return false;
    }
    let idx = usize::from(pet.star - 1);
    let need = essence_cost_for_evolution(pet.star);
    essences.get(idx).copied().unwrap_or(0) >= need
}

fn can_extract_pet(pet: &TrackedPet, cfg: &PetTrainerConfig, essences: &[u32; 5], same_star_fodder_count: usize) -> bool {
    if !cfg.auto_extract_essence || pet_safety(pet, cfg) != PetSafety::Safe || !pet.in_miniland || pet.following {
        return false;
    }
    if pet.star == 0 || pet.star > cfg.max_extract_star || !pet.is_maxed_for_star() {
        return false;
    }
    // Always extract maxed fodder pets at or above target star to complete the cycle & free Miniland space.
    if pet.star >= cfg.target_star_level {
        return true;
    }
    // Below target star: extract until we hold enough essences for evolving this star
    // (e.g. 2x 3★ Essence for 3★ -> 4★).
    let idx = usize::from(pet.star - 1);
    let have_essence = essences.get(idx).copied().unwrap_or(0);
    let need_essence = essence_cost_for_evolution(pet.star);
    have_essence < need_essence && (same_star_fodder_count >= 2 || cfg.auto_catch_pets)
}

/// Layer-3 final gate directly validating the server's `qnai #guri^451^<slot>^<vnum>^<star>` prompt
/// before confirming Essence Extraction.
fn verify_qnai_extract(qnai: &QnaiExtract, expected: &TrackedPet, cfg: &PetTrainerConfig) -> Result<()> {
    if pet_safety(expected, cfg) != PetSafety::Safe {
        bail!("SAFETY BLOCK: pet {} (vnum {}) is protected ({:?})", expected.pet_id, expected.vnum, pet_safety(expected, cfg));
    }
    if !cfg.fodder_vnums.contains(&qnai.vnum) {
        bail!("SAFETY BLOCK: server qnai vnum {} is NOT in fodder whitelist {:?}", qnai.vnum, cfg.fodder_vnums);
    }
    if qnai.vnum != expected.vnum {
        bail!("SAFETY BLOCK: server qnai vnum {} != expected pet vnum {}", qnai.vnum, expected.vnum);
    }
    if qnai.star == 0 || qnai.star > cfg.max_extract_star {
        bail!("SAFETY BLOCK: server qnai star {}★ exceeds max_extract_star ({}★)", qnai.star, cfg.max_extract_star);
    }
    if expected.star > 0 && qnai.star != expected.star {
        bail!("SAFETY BLOCK: server qnai star {}★ != expected pet star {}★", qnai.star, expected.star);
    }
    Ok(())
}

fn format_hms() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    format!("{:02}:{:02}:{:02}", (secs / 3600) % 24, (secs / 60) % 60, secs % 60)
}

fn is_miniland_map(map_id: u32, map_name: &str) -> bool {
    map_id == MINILAND_MAP_ID || map_name.to_ascii_lowercase().contains("miniland")
}

fn is_noisy_chat(text: &str) -> bool {
    text.starts_with("spk ") || text.starts_with("say 1 -1 ") || text.starts_with("gcon ") || text.starts_with("ginfo ") || text == "act6"
}

fn append_log_line(path: &PathBuf, line: &str) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{line}");
    }
}

fn count_trainer_materials(bags: &[Bag]) -> ([u32; 5], u32) {
    let mut essences = [0u32; 5];
    let mut cages = 0u32;
    for bag in bags {
        if !matches!(bag.bag_type, BagType::Main | BagType::Etc) {
            continue;
        }
        for item in &bag.items {
            let qty = u32::from(item.quantity);
            if let Some(idx) = ESSENCE_VNUMS.iter().position(|&v| v == item.vnum) {
                essences[idx] = essences[idx].saturating_add(qty);
            } else if item.vnum == SPARRING_CAGE_VNUM {
                cages = cages.saturating_add(qty);
            }
        }
    }
    (essences, cages)
}

fn has_trainer_sp(skills: &[Skill]) -> bool {
    skills.iter().any(|s| matches!(s.vnum, SKILL_TAME_VNUM | SKILL_EXTRACT_VNUM | SKILL_EVOLVE_VNUM))
}

fn find_skill_cast_id(skills: &[Skill], vnum: u32, fallback: u16) -> (u16, bool) {
    if let Some(sk) = skills.iter().find(|s| s.vnum == vnum) {
        let ready = sk.castable && sk.cooldown.is_none_or(|cd| cd.remaining_ms == 0);
        (sk.cast_id, ready)
    } else {
        (fallback, true)
    }
}

impl PetTrainerPlugin {
    fn ensure_loaded(&self, host: &Host) {
        let mut st = self.state.lock().unwrap();
        if st.loaded {
            return;
        }
        let mut cfg: PetTrainerConfig = host.settings().unwrap_or_default();
        cfg.sanitize();
        st.config = cfg;
        st.loaded = true;
        if st.phase.is_empty() {
            st.phase = "Idle".into();
        }
        if let Ok(folder) = host.data_folder() {
            st.log_path = Some(folder.join(LOG_FILE));
        }
    }

    fn save_config(&self, host: &Host) -> Result<()> {
        let cfg = self.state.lock().unwrap().config.clone();
        host.save_settings(&cfg)
    }

    fn set_phase(&self, host: &Host, phase: impl Into<String>) {
        let phase = phase.into();
        let changed = {
            let mut st = self.state.lock().unwrap();
            if st.phase == phase {
                false
            } else {
                st.phase = phase;
                true
            }
        };
        if changed {
            self.emit_overview(host);
        }
    }

    fn ingest_packet(&self, client_id: &str, self_id: u32, text: &str) {
        let mut st = self.state.lock().unwrap();
        let mut level_up = false;
        let roster = st.rosters.entry(client_id.to_string()).or_default();

        if let Some(sc) = parse_sc_p(text) {
            let entry = roster.pets.entry(sc.pet_id).or_insert_with(|| TrackedPet {
                pet_id: sc.pet_id,
                vnum: sc.vnum,
                slot: Some(sc.slot),
                name: sc.name.clone(),
                level: sc.level,
                speed: 7,
                star: sc.star,
                training_level: sc.training_level,
                training_level_known: true,
                train_xp: sc.train_xp,
                train_xp_max: sc.train_xp_max,
                position: None,
                in_miniland: false,
                following: roster.following_pet_id == Some(sc.pet_id),
            });
            if entry.training_level_known && entry.star == sc.star && sc.training_level > entry.training_level {
                level_up = true;
            }
            entry.slot = Some(sc.slot);
            entry.vnum = sc.vnum;
            entry.level = sc.level;
            entry.name = sc.name;
            entry.star = sc.star;
            entry.training_level = sc.training_level;
            entry.training_level_known = true;
            entry.train_xp = sc.train_xp;
            entry.train_xp_max = sc.train_xp_max;
            entry.following = roster.following_pet_id == Some(sc.pet_id);
        } else if let Some(in_pet) = parse_in_pet(text) {
            if in_pet.owner_id == self_id {
                let entry = roster.pets.entry(in_pet.pet_id).or_insert_with(|| TrackedPet {
                    pet_id: in_pet.pet_id,
                    vnum: in_pet.vnum,
                    slot: None,
                    name: in_pet.name.clone(),
                    level: 1,
                    speed: 7,
                    star: in_pet.star,
                    training_level: 0,
                    training_level_known: false,
                    train_xp: 0,
                    train_xp_max: 0,
                    position: Some(Position { x: in_pet.x, y: in_pet.y }),
                    in_miniland: true,
                    following: roster.following_pet_id == Some(in_pet.pet_id),
                });
                entry.vnum = in_pet.vnum;
                if in_pet.star > 0 {
                    entry.star = in_pet.star;
                }
                entry.name = in_pet.name;
                entry.position = Some(Position { x: in_pet.x, y: in_pet.y });
                entry.in_miniland = true;
                entry.following = roster.following_pet_id == Some(in_pet.pet_id);
            }
        } else if let Some(st_pet) = parse_st_pet(text) {
            if let Some(entry) = roster.pets.get_mut(&st_pet.pet_id) {
                if entry.training_level_known && st_pet.training_level > entry.training_level {
                    level_up = true;
                }
                entry.level = st_pet.level;
                entry.training_level = st_pet.training_level;
                entry.training_level_known = true;
            }
        } else if let Some(following) = parse_pinit_following_pet(text) {
            roster.following_pet_id = following;
            for pet in roster.pets.values_mut() {
                pet.following = following == Some(pet.pet_id);
            }
        } else if let Some((vnum, mob_id, _, _)) = parse_in_monster(text) {
            let in_ml = st.live.get(client_id).is_some_and(|v| v.in_miniland);
            if in_ml || is_sparring_monster(vnum, "") {
                let roster = st.rosters.entry(client_id.to_string()).or_default();
                roster.sparring_mob_id = Some(mob_id);
                roster.notify(TrainerEvent::SparringSpawned);
            }
        } else if let Some((kind, id)) = parse_out(text) {
            if kind == 3 && roster.sparring_mob_id == Some(id) {
                roster.sparring_mob_id = None;
            }
        } else if let Some(w) = parse_wopen_evolve(text) {
            roster.notify(TrainerEvent::WopenEvolve(w));
        } else if let Some(q) = parse_qnai_extract(text) {
            roster.notify(TrainerEvent::QnaiExtract(q));
        } else if is_pet_caught(text) {
            roster.notify(TrainerEvent::Caught);
        } else if let Some(new_star) = parse_pet_evolved(text) {
            roster.notify(TrainerEvent::Evolved(new_star));
        } else if is_essence_extracted(text) {
            roster.notify(TrainerEvent::Extracted);
        } else if is_max_training_notice(text) {
            roster.notify(TrainerEvent::MaxTrainingNotice);
        }

        if level_up && st.running && st.config.client_id.as_deref() == Some(client_id) {
            st.stats.training_level_ups = st.stats.training_level_ups.saturating_add(1);
        }
    }

    fn merge_miniland_entities(&self, client_id: &str, self_id: u32, in_miniland: bool, entities: &[Entity]) {
        let mut st = self.state.lock().unwrap();
        let roster = st.rosters.entry(client_id.to_string()).or_default();
        if !in_miniland {
            return;
        }
        let mut present_pets = HashSet::new();
        let mut sparring_id = None;
        for entity in entities {
            match entity {
                Entity::Npc(npc) if npc.is_pet && npc.owner_id == Some(self_id) => {
                    present_pets.insert(npc.id);
                    let entry = roster.pets.entry(npc.id).or_insert_with(|| TrackedPet {
                        pet_id: npc.id,
                        vnum: npc.vnum,
                        slot: None,
                        // DLL resolves default `@` to the localized monster name (e.g. "Chicken"),
                        // so keep `"@"` until raw `sc_p` / `in 2` reports an actual custom name.
                        name: "@".into(),
                        level: npc.level,
                        speed: npc.speed.max(1),
                        star: 0,
                        training_level: npc.hero_level,
                        training_level_known: npc.hero_level > 0,
                        train_xp: 0,
                        train_xp_max: 0,
                        position: Some(npc.position),
                        in_miniland: true,
                        following: roster.following_pet_id == Some(npc.id),
                    });
                    entry.vnum = npc.vnum;
                    entry.level = npc.level;
                    if npc.speed > 0 {
                        entry.speed = npc.speed;
                    }
                    entry.position = Some(npc.position);
                    entry.in_miniland = true;
                    entry.following = roster.following_pet_id == Some(npc.id);
                    if entry.name.is_empty() {
                        entry.name = "@".into();
                    }
                }
                // In Miniland (map 20001), every alive Monster entity is a Sparring Monster.
                Entity::Monster(mob) if mob.hp.percent > 0 => {
                    sparring_id = Some(mob.id);
                }
                _ => {}
            }
        }
        roster.sparring_mob_id = sparring_id;
        // Never wipe cached `sc_p` metadata while map entities are still loading after a portal transition;
        // just mark pets absent from the current snapshot as not currently standing in Miniland.
        if !present_pets.is_empty() {
            for (id, pet) in &mut roster.pets {
                pet.in_miniland = present_pets.contains(id);
            }
        }
    }

    async fn refresh_live(&self, host: &Host) {
        let selected_cid = self.state.lock().unwrap().config.client_id.clone();
        let mut next = HashMap::new();
        for c in host.clients() {
            let connected = c.status == ClientStatus::Connected;
            let (self_id, character_name, map_id, map_name) = c
                .game
                .as_ref()
                .map(|g| (g.player.id, g.player.name.clone(), g.map.id, g.map.name.clone()))
                .unwrap_or_else(|| (0, format!("PID {}", c.pid), 0, String::new()));
            let in_miniland = is_miniland_map(map_id, &map_name);
            let mut view = TrainerClientView {
                client_id: c.id.clone(),
                pid: c.pid,
                character_name,
                map_id,
                map_name,
                in_miniland,
                connected,
                ..Default::default()
            };
            if connected && let Some(ch) = host.character(&c.id) {
                if let Ok(bags) = ch.inventory().await {
                    let (essences, cages) = count_trainer_materials(&bags);
                    view.essences = essences;
                    view.sparring_cages = cages;
                }
                if let Ok(skills) = ch.skills().await {
                    view.skills_count = skills.iter().filter(|s| s.castable).count();
                    view.has_trainer_sp = has_trainer_sp(&skills);
                }
                if in_miniland
                    && selected_cid.as_deref() == Some(c.id.as_str())
                    && let Ok(entities) = ch.entities().await
                {
                    self.merge_miniland_entities(&c.id, self_id, true, &entities);
                }
            }
            next.insert(c.id, view);
        }
        self.state.lock().unwrap().live = next;
    }

    fn build_overview(&self, host: &Host) -> OverviewSnapshot {
        self.ensure_loaded(host);
        let st = self.state.lock().unwrap();
        let mut clients: Vec<TrainerClientView> = host
            .clients()
            .into_iter()
            .map(|c| {
                let mut view = st.live.get(&c.id).cloned().unwrap_or_default();
                view.client_id = c.id.clone();
                view.pid = c.pid;
                view.connected = c.status == ClientStatus::Connected;
                if let Some(g) = &c.game {
                    view.character_name = g.player.name.clone();
                    view.map_id = g.map.id;
                    view.map_name = g.map.name.clone();
                    view.in_miniland = is_miniland_map(g.map.id, &g.map.name);
                } else {
                    view.character_name = format!("PID {}", c.pid);
                }
                view
            })
            .collect();
        clients.sort_by_key(|a| a.pid);

        let selected_essences = st.config.client_id.as_deref().and_then(|cid| st.live.get(cid)).map(|v| v.essences).unwrap_or([0; 5]);

        let pets = st
            .config
            .client_id
            .as_deref()
            .and_then(|cid| st.rosters.get(cid))
            .map(|roster| {
                let mut star_counts = [0usize; 7];
                for p in roster.pets.values() {
                    if pet_safety(p, &st.config) == PetSafety::Safe
                        && p.in_miniland
                        && !p.following
                        && (p.star as usize) < star_counts.len()
                    {
                        star_counts[p.star as usize] += 1;
                    }
                }
                let mut list: Vec<PetRosterView> = roster
                    .pets
                    .values()
                    .map(|p| {
                        let safety = pet_safety(p, &st.config);
                        let same_star = star_counts.get(p.star as usize).copied().unwrap_or(0);
                        PetRosterView {
                            pet_id: p.pet_id,
                            vnum: p.vnum,
                            name: p.name.clone(),
                            level: p.level,
                            star: p.star,
                            training_level: p.training_level,
                            max_training_level: max_training_level(p.star),
                            training_level_known: p.training_level_known,
                            train_xp: p.train_xp,
                            train_xp_max: p.train_xp_max,
                            in_miniland: p.in_miniland,
                            following: p.following,
                            safety,
                            manually_protected: st.config.protected_pet_ids.contains(&p.pet_id),
                            ready_to_evolve: can_evolve_pet(p, &st.config, &selected_essences),
                            ready_to_extract: can_extract_pet(p, &st.config, &selected_essences, same_star),
                        }
                    })
                    .collect();
                list.sort_by_key(|p| (p.safety == PetSafety::Safe, std::cmp::Reverse(p.star), p.vnum, p.pet_id));
                list
            })
            .unwrap_or_default();

        OverviewSnapshot {
            config: st.config.clone(),
            clients,
            pets,
            running: st.running,
            phase: st.phase.clone(),
            stats: st.stats.clone(),
            recording: st.recording,
            recorded_packets: st.recorded_packets,
            log_path: st.log_path.as_ref().map(|p| p.display().to_string()),
            last_error: st.last_error.clone(),
        }
    }

    fn emit_overview(&self, host: &Host) {
        let _ = host.emit(self.build_overview(host));
    }

    fn stop_loop_inner(&self, host: &Host) {
        let mut st = self.state.lock().unwrap();
        if let Some(tx) = st.loop_stop.take() {
            let _ = tx.send(true);
        }
        st.running = false;
        st.phase = "Idle".into();
        drop(st);
        self.emit_overview(host);
    }

    async fn start_loop(&self, host: &Host) -> Result<()> {
        self.ensure_loaded(host);
        self.stop_loop_inner(host);

        let cid = self.state.lock().unwrap().config.client_id.clone();
        let Some(cid) = cid else {
            bail!("select a connected Pet Trainer character before starting");
        };
        let Some(ch) = host.character(&cid) else {
            bail!("selected Pet Trainer character is not connected in-game");
        };
        if let Ok(skills) = ch.skills().await
            && !has_trainer_sp(&skills)
        {
            bail!("Pet Trainer SP is not equipped on {}", ch.name());
        }

        let (stop_tx, stop_rx) = watch::channel(false);
        {
            let mut st = self.state.lock().unwrap();
            st.running = true;
            st.phase = "Starting…".into();
            st.stats = SessionStats::default();
            st.last_error = None;
            st.loop_stop = Some(stop_tx);
        }
        self.emit_overview(host);

        let plugin = self.clone();
        let host_clone = host.clone();
        tokio::spawn(async move {
            let res = plugin.run_automation(host_clone.clone(), cid, stop_rx).await;
            let mut st = plugin.state.lock().unwrap();
            st.running = false;
            st.loop_stop = None;
            match res {
                Ok(()) => {
                    if !st.phase.starts_with("Goal reached") {
                        st.phase = "Idle".into();
                    }
                }
                Err(e) => {
                    st.phase = "Stopped (error)".into();
                    st.last_error = Some(format!("{e:#}"));
                }
            }
            drop(st);
            plugin.emit_overview(&host_clone);
        });

        Ok(())
    }

    async fn run_automation(&self, host: Host, cid: String, mut stop_rx: watch::Receiver<bool>) -> Result<()> {
        let mut grids: HashMap<u32, WalkGrid> = HashMap::new();
        let mut walk_plan = WalkPlan::default();
        let mut last_map_id = 0u32;
        let mut last_train_cmd = Instant::now() - Duration::from_secs(10);
        let mut last_pet_walk_cmd = Instant::now() - Duration::from_secs(10);
        let mut last_ncif_probe = Instant::now() - Duration::from_secs(10);
        let mut last_mob_ncif_id: Option<u32> = None;
        let mut last_portal_preq = Instant::now() - Duration::from_secs(10);
        let mut last_whip_at = Instant::now() - Duration::from_secs(10);
        let mut last_tame_at = Instant::now() - Duration::from_secs(10);
        let mut last_summon_at = Instant::now() - Duration::from_secs(10);
        let mut exiting_to_catch = false;
        let mut returning_to_miniland = false;
        let mut caught_this_trip = 0u32;

        loop {
            if *stop_rx.borrow() {
                return Ok(());
            }

            let Some(ch) = host.character(&cid) else {
                bail!("Pet Trainer character disconnected");
            };
            let Some(game) = ch.game() else {
                sleep_or_stop(&mut stop_rx, Duration::from_millis(400)).await;
                continue;
            };

            let cfg = self.state.lock().unwrap().config.clone();

            // Check session evolution goal (e.g. "evolve 3 pets to 4★").
            if cfg.target_evolve_count > 0 {
                let done = self.state.lock().unwrap().stats.evolved_to_target;
                if done >= cfg.target_evolve_count {
                    self.set_phase(
                        &host,
                        format!("Goal reached: {done}/{} evolved to {}★+", cfg.target_evolve_count, cfg.target_star_level),
                    );
                    return Ok(());
                }
            }

            let map_id = game.map.id;
            if map_id != last_map_id {
                walk_plan.clear();
                last_map_id = map_id;
                if is_miniland_map(map_id, &game.map.name) {
                    returning_to_miniland = false;
                    exiting_to_catch = false;
                    caught_this_trip = 0;
                    sleep_or_stop(&mut stop_rx, Duration::from_millis(700)).await;
                } else if map_id == NOSVILLE_MAP_ID {
                    exiting_to_catch = false;
                    caught_this_trip = 0;
                }
            }

            if !grids.contains_key(&map_id)
                && let Ok(Some(png_bytes)) = host.image(&cid, ImageRef::Map { id: map_id }).await
                && let Some(grid) = WalkGrid::from_png(&png_bytes)
            {
                grids.insert(map_id, grid);
            }
            let grid = grids.get(&map_id);

            let bags = ch.inventory().await.unwrap_or_default();
            let (essences, cages) = count_trainer_materials(&bags);
            let skills = ch.skills().await.unwrap_or_default();
            let entities = ch.entities().await.unwrap_or_default();
            let in_miniland = is_miniland_map(map_id, &game.map.name);

            if in_miniland {
                self.merge_miniland_entities(&cid, game.player.id, true, &entities);
            }

            {
                let mut st = self.state.lock().unwrap();
                if let Some(live) = st.live.get_mut(&cid) {
                    live.essences = essences;
                    live.sparring_cages = cages;
                    live.map_id = map_id;
                    live.map_name = game.map.name.clone();
                    live.in_miniland = in_miniland;
                }
            }

            // ================================================================
            // BRANCH 1: INSIDE MINILAND (map 20001)
            // ================================================================
            if in_miniland {
                if exiting_to_catch {
                    let portal_pos = game
                        .map
                        .portals
                        .first()
                        .map(|p| p.position)
                        .unwrap_or(Position { x: MINILAND_EXIT_FALLBACK.0, y: MINILAND_EXIT_FALLBACK.1 });
                    self.set_phase(&host, "Exiting Miniland to catch pets");
                    if chebyshev(game.player.position, portal_pos) <= 1 {
                        if last_portal_preq.elapsed() >= Duration::from_millis(1200) {
                            let _ = ch.send_packet(PacketDirection::Sent, "preq").await;
                            last_portal_preq = Instant::now();
                        }
                    } else if let Some(hop) = walk_plan.next_hop(game.player.position, portal_pos, grid) {
                        let _ = ch.walk(hop.x, hop.y).await;
                    }
                    sleep_or_stop(&mut stop_rx, Duration::from_millis(250)).await;
                    continue;
                }

                let (following_fodder, pets_snapshot): (Option<TrackedPet>, Vec<TrackedPet>) = {
                    let st = self.state.lock().unwrap();
                    if let Some(roster) = st.rosters.get(&cid) {
                        let following = roster
                            .following_pet_id
                            .and_then(|id| roster.pets.get(&id))
                            .filter(|p| pet_safety(p, &cfg) == PetSafety::Safe)
                            .cloned();
                        let list = roster.pets.values().cloned().collect();
                        (following, list)
                    } else {
                        (None, Vec::new())
                    }
                };

                if let Some(pet) = following_fodder {
                    self.set_phase(&host, format!("Parking caught pet #{} in Miniland", pet.pet_id));
                    let _ = ch.send_packet(PacketDirection::Sent, pkt_dismiss_pet(pet.pet_id)).await;
                    sleep_or_stop(&mut stop_rx, Duration::from_millis(900)).await;
                    continue;
                }

                if last_ncif_probe.elapsed() >= Duration::from_millis(350)
                    && let Some(unknown) = pets_snapshot
                        .iter()
                        .find(|p| p.in_miniland && !p.following && pet_safety(p, &cfg) == PetSafety::Safe && !p.training_level_known)
                {
                    let _ = ch.send_packet(PacketDirection::Sent, pkt_ncif(2, unknown.pet_id)).await;
                    last_ncif_probe = Instant::now();
                }

                let mut star_counts = [0usize; 7];
                let mut total_safe_fodder = 0usize;
                for p in &pets_snapshot {
                    if p.in_miniland && !p.following && pet_safety(p, &cfg) == PetSafety::Safe {
                        total_safe_fodder += 1;
                        if (p.star as usize) < star_counts.len() {
                            star_counts[p.star as usize] += 1;
                        }
                    }
                }

                // Priority 1: EVOLVE a maxed safe fodder pet if we hold enough essences (e.g. 2x 3★ for 3★ -> 4★).
                if let Some(pet) = pets_snapshot.iter().find(|p| can_evolve_pet(p, &cfg, &essences)) {
                    let (_, evolve_ready) = find_skill_cast_id(&skills, SKILL_EVOLVE_VNUM, CAST_EVOLVE);
                    if evolve_ready {
                        self.do_evolve(
                            &host,
                            &ch,
                            &cid,
                            game.player.id,
                            game.player.position,
                            pet,
                            &skills,
                            &mut walk_plan,
                            grid,
                            &mut stop_rx,
                        )
                        .await?;
                        continue;
                    }
                }

                // Priority 2: EXTRACT ESSENCE from a maxed safe fodder pet (strict 3-layer safety).
                if let Some(pet) = pets_snapshot
                    .iter()
                    .find(|p| can_extract_pet(p, &cfg, &essences, star_counts.get(p.star as usize).copied().unwrap_or(0)))
                {
                    let (_, extract_ready) = find_skill_cast_id(&skills, SKILL_EXTRACT_VNUM, CAST_EXTRACT);
                    if extract_ready {
                        self.do_extract(&host, &ch, &cid, game.player.position, pet, &cfg, &skills, &mut walk_plan, grid, &mut stop_rx)
                            .await?;
                        continue;
                    }
                }

                // Detect ALL alive Sparring Monsters in Miniland (no wild monsters exist on map 20001).
                let sparring_mobs: Vec<(&nosvibebot_plugin_api::game::Monster, SparringKind)> = entities
                    .iter()
                    .filter_map(|e| match e {
                        Entity::Monster(m) if m.hp.percent > 0 => Some((m, classify_sparring_monster(m.vnum, m.level, &m.name))),
                        _ => None,
                    })
                    .collect();

                // Priority 3: Need more fodder pets? Exit to NosVille when nothing can be trained right now.
                let trainable: Vec<TrackedPet> =
                    pets_snapshot.iter().filter(|p| can_train_pet(p, &cfg, !sparring_mobs.is_empty())).cloned().collect();
                let unknown_star_fodder =
                    pets_snapshot.iter().any(|p| p.in_miniland && !p.following && pet_safety(p, &cfg) == PetSafety::Safe && p.star == 0);

                if trainable.is_empty() && cfg.auto_catch_pets && (total_safe_fodder < cfg.catch_batch_size as usize || unknown_star_fodder)
                {
                    exiting_to_catch = true;
                    walk_plan.clear();
                    self.set_phase(&host, format!("Preparing to catch fodder (vnum {})", cfg.catch_vnum));
                    sleep_or_stop(&mut stop_rx, Duration::from_millis(200)).await;
                    continue;
                }

                // Priority 4: TRAIN all non-maxed safe fodder pets against existing or newly summoned Sparring Monster(s).
                if cfg.auto_summon_sparring && !trainable.is_empty() {
                    // Check if a faster preferred Sparring tier (e.g. Weak for 1★ or Medium for 2★) should also be summoned
                    // while we have room (< 2 sparring monsters) and cages.
                    let missing_preferred_tier: Option<SparringKind> = if sparring_mobs.len() < 2 && cages > 0 {
                        let has_kind = |k: SparringKind| sparring_mobs.iter().any(|(_, kind)| *kind == k);
                        let min_star = trainable.iter().map(|p| p.star).min().unwrap_or(1);
                        let want = cfg.sparring_tier.preferred_for_star(min_star);
                        if !has_kind(want) { Some(want) } else { None }
                    } else {
                        None
                    };

                    if !sparring_mobs.is_empty() {
                        // Match every trainable pet to the best existing Sparring Monster in Miniland.
                        let mut by_mob: BTreeMap<u32, (Position, String, Vec<&TrackedPet>)> = BTreeMap::new();
                        for pet in &trainable {
                            let want = cfg.sparring_tier.preferred_for_star(pet.star);
                            let fallback_order = match want {
                                SparringKind::Weak => [SparringKind::Weak, SparringKind::Medium, SparringKind::Strong],
                                SparringKind::Medium => [SparringKind::Medium, SparringKind::Weak, SparringKind::Strong],
                                SparringKind::Strong => [SparringKind::Strong, SparringKind::Medium, SparringKind::Weak],
                            };
                            let chosen = fallback_order
                                .into_iter()
                                .find_map(|k| sparring_mobs.iter().find(|(_, kind)| *kind == k).map(|(mob, _)| *mob))
                                .or_else(|| sparring_mobs.first().map(|(mob, _)| *mob));
                            if let Some(mob) = chosen {
                                by_mob.entry(mob.id).or_insert_with(|| (mob.position, mob.name.clone(), Vec::new())).2.push(pet);
                            }
                        }

                        if let Some((&first_mob_id, (_, mob_name, _))) = by_mob.iter().next() {
                            self.set_phase(&host, format!("Training {} pet(s) on {mob_name}", trainable.len()));
                            if last_mob_ncif_id != Some(first_mob_id) {
                                let _ = ch.send_packet(PacketDirection::Sent, pkt_ncif(3, first_mob_id)).await;
                                last_mob_ncif_id = Some(first_mob_id);
                            }
                        }

                        // Step distant pets 2 cells at a time using their real speed (official server rejects big `ptctl` jumps!).
                        if last_pet_walk_cmd.elapsed() >= Duration::from_millis(550) {
                            let mut any_walk = false;
                            for (mob_pos, _, pets) in by_mob.values() {
                                let mut by_speed: BTreeMap<u8, Vec<(u32, u16, u16)>> = BTreeMap::new();
                                for pet in pets {
                                    if let Some(pos) = pet.position
                                        && chebyshev(pos, *mob_pos) > 2
                                    {
                                        let step = next_pet_step(pos, *mob_pos, grid);
                                        by_speed.entry(pet.speed.max(1)).or_default().push((pet.pet_id, step.x, step.y));
                                    }
                                }
                                for (speed, moves) in by_speed {
                                    for chunk in moves.chunks(5) {
                                        if let Some(pkt) = pkt_ptctl_batch(MINILAND_MAP_ID, chunk, speed) {
                                            let _ = ch.send_packet(PacketDirection::Sent, pkt).await;
                                            any_walk = true;
                                        }
                                    }
                                }
                            }
                            if any_walk {
                                last_pet_walk_cmd = Instant::now();
                            }
                        }

                        // Order all pets within attack range (<= 2 cells) to attack the Sparring Monster via `suctl`.
                        if last_train_cmd.elapsed() >= Duration::from_millis(1100) {
                            for (&mob_id, (mob_pos, _, pets)) in &by_mob {
                                let in_range_ids: Vec<u32> = pets
                                    .iter()
                                    .filter(|p| p.position.is_none_or(|pos| chebyshev(pos, *mob_pos) <= 2))
                                    .map(|p| p.pet_id)
                                    .collect();
                                for chunk in in_range_ids.chunks(5) {
                                    if let Some(pkt) = pkt_suctl_batch(MINILAND_MAP_ID, chunk, mob_id) {
                                        let _ = ch.send_packet(PacketDirection::Sent, pkt).await;
                                    }
                                }
                            }
                            last_train_cmd = Instant::now();
                        }

                        // Opportunistically summon the faster missing tier (e.g. Weak for newly caught 1★ pets) if ready.
                        if let Some(summon_kind) = missing_preferred_tier
                            && last_summon_at.elapsed() >= Duration::from_secs(10)
                        {
                            let (cast_id, ready) = find_skill_cast_id(&skills, summon_kind.skill_vnum(), summon_kind.fallback_cast_id());
                            if ready {
                                let spot = Position { x: MINILAND_TRAINING_SPOT.0, y: MINILAND_TRAINING_SPOT.1 };
                                if chebyshev(game.player.position, spot) <= 6 {
                                    self.set_phase(&host, format!("Summoning {summon_kind:?} Sparring Monster (faster leveling)"));
                                    let mut rx = self.state.lock().unwrap().rosters.entry(cid.clone()).or_default().subscribe();
                                    let _ = ch.send_packet(PacketDirection::Sent, pkt_use_skill(cast_id, 1, game.player.id)).await;
                                    last_summon_at = Instant::now();
                                    if wait_for_event(&mut rx, &mut stop_rx, Duration::from_secs(4), |ev| {
                                        matches!(ev, TrainerEvent::SparringSpawned)
                                    })
                                    .await
                                    .is_some()
                                    {
                                        self.state.lock().unwrap().stats.sparring_summoned += 1;
                                        self.emit_overview(&host);
                                    }
                                }
                            }
                        }
                    } else if cages == 0 {
                        self.set_phase(&host, "Paused: out of Sparring Monster Cages (2673)");
                    } else {
                        let spot = Position { x: MINILAND_TRAINING_SPOT.0, y: MINILAND_TRAINING_SPOT.1 };
                        if chebyshev(game.player.position, spot) > 4 {
                            self.set_phase(&host, "Walking to Miniland training area");
                            if let Some(hop) = walk_plan.next_hop(game.player.position, spot, grid) {
                                let _ = ch.walk(hop.x, hop.y).await;
                            }
                        } else {
                            let min_star = trainable.iter().map(|p| p.star).min().unwrap_or(1);
                            let summon_kind = cfg.sparring_tier.preferred_for_star(min_star);
                            let (cast_id, ready) = find_skill_cast_id(&skills, summon_kind.skill_vnum(), summon_kind.fallback_cast_id());
                            if ready && last_summon_at.elapsed() >= Duration::from_secs(3) {
                                self.set_phase(&host, format!("Summoning {summon_kind:?} Sparring Monster"));
                                let mut rx = self.state.lock().unwrap().rosters.entry(cid.clone()).or_default().subscribe();
                                let _ = ch.send_packet(PacketDirection::Sent, pkt_use_skill(cast_id, 1, game.player.id)).await;
                                last_summon_at = Instant::now();
                                if wait_for_event(&mut rx, &mut stop_rx, Duration::from_secs(4), |ev| {
                                    matches!(ev, TrainerEvent::SparringSpawned)
                                })
                                .await
                                .is_some()
                                {
                                    self.state.lock().unwrap().stats.sparring_summoned += 1;
                                    self.emit_overview(&host);
                                }
                            } else {
                                self.set_phase(&host, "Waiting for Summon Sparring cooldown…");
                            }
                        }
                    }
                    sleep_or_stop(&mut stop_rx, Duration::from_millis(250)).await;
                    continue;
                }

                if unknown_star_fodder && !cfg.auto_catch_pets {
                    self.set_phase(&host, "Waiting for pet star data (re-enter Miniland)");
                } else {
                    self.set_phase(&host, "Miniland idle (all enabled steps complete)");
                }
                sleep_or_stop(&mut stop_rx, Duration::from_millis(500)).await;
                continue;
            }

            // ================================================================
            // BRANCH 2: OUTSIDE MINILAND (NosVille map 1 catching loop)
            // ================================================================
            let safe_fodder_count = {
                let st = self.state.lock().unwrap();
                st.rosters.get(&cid).map(|r| r.pets.values().filter(|p| pet_safety(p, &cfg) == PetSafety::Safe).count()).unwrap_or(0)
            };

            let batch_done = !cfg.auto_catch_pets
                || caught_this_trip >= cfg.catch_batch_size
                || (caught_this_trip > 0 && safe_fodder_count >= cfg.catch_batch_size as usize);

            if batch_done {
                returning_to_miniland = true;
            }

            if returning_to_miniland {
                if !cfg.auto_return_miniland {
                    self.set_phase(&host, format!("Caught {caught_this_trip} pet(s) — auto-return disabled"));
                    sleep_or_stop(&mut stop_rx, Duration::from_millis(500)).await;
                    continue;
                }
                if map_id == NOSVILLE_MAP_ID {
                    let ml_portal = game
                        .map
                        .portals
                        .iter()
                        .find(|p| p.target_map == Some(4995) || p.portal_type == 3)
                        .map(|p| p.position)
                        .unwrap_or(Position { x: NOSVILLE_MINILAND_PORTAL_FALLBACK.0, y: NOSVILLE_MINILAND_PORTAL_FALLBACK.1 });
                    self.set_phase(&host, "Returning to Miniland");
                    if chebyshev(game.player.position, ml_portal) <= 1 {
                        if last_portal_preq.elapsed() >= Duration::from_millis(1200) {
                            let _ = ch.send_packet(PacketDirection::Sent, "preq").await;
                            last_portal_preq = Instant::now();
                        }
                    } else if let Some(hop) = walk_plan.next_hop(game.player.position, ml_portal, grid) {
                        let _ = ch.walk(hop.x, hop.y).await;
                    }
                } else {
                    self.set_phase(&host, format!("Outside NosVille (map {map_id}) — walk back to Miniland"));
                }
                sleep_or_stop(&mut stop_rx, Duration::from_millis(250)).await;
                continue;
            }

            let target_mob = entities
                .iter()
                .filter_map(|e| match e {
                    Entity::Monster(m) if m.vnum == cfg.catch_vnum && m.hp.percent > 0 => Some(m),
                    _ => None,
                })
                .min_by_key(|m| chebyshev(game.player.position, m.position));

            let Some(mob) = target_mob else {
                let roam = Position { x: 32, y: 158 };
                self.set_phase(&host, format!("Searching for mob vnum {} ({caught_this_trip}/{})", cfg.catch_vnum, cfg.catch_batch_size));
                if chebyshev(game.player.position, roam) > 3
                    && let Some(hop) = walk_plan.next_hop(game.player.position, roam, grid)
                {
                    let _ = ch.walk(hop.x, hop.y).await;
                }
                sleep_or_stop(&mut stop_rx, Duration::from_millis(350)).await;
                continue;
            };

            let dist = chebyshev(game.player.position, mob.position);
            if dist > 2 {
                self.set_phase(&host, format!("Walking to {} ({caught_this_trip}/{})", mob.name, cfg.catch_batch_size));
                if let Some(hop) = walk_plan.next_hop(game.player.position, mob.position, grid) {
                    let _ = ch.walk(hop.x, hop.y).await;
                }
                sleep_or_stop(&mut stop_rx, Duration::from_millis(220)).await;
                continue;
            }

            walk_plan.clear();
            if mob.hp.percent > 50 {
                // `Whip` (`1786`) safely reduces tamable monsters straight to 1% HP without killing them.
                let (whip_cast, whip_ready) = find_skill_cast_id(&skills, SKILL_WHIP_VNUM, CAST_WHIP);
                if whip_ready && last_whip_at.elapsed() >= Duration::from_millis(650) {
                    self.set_phase(&host, format!("Weakening {} ({}% HP)", mob.name, mob.hp.percent));
                    let _ = ch.send_packet(PacketDirection::Sent, pkt_use_skill(whip_cast, 3, mob.id)).await;
                    last_whip_at = Instant::now();
                }
            } else {
                // Use plain `Tame` (`1787` / cast 1) only.
                let (tame_cast, tame_ready) = find_skill_cast_id(&skills, SKILL_TAME_VNUM, CAST_TAME);
                if tame_ready && last_tame_at.elapsed() >= Duration::from_millis(1200) {
                    self.set_phase(&host, format!("Taming {} ({caught_this_trip}/{})", mob.name, cfg.catch_batch_size));
                    let mut rx = self.state.lock().unwrap().rosters.entry(cid.clone()).or_default().subscribe();
                    let _ = ch.send_packet(PacketDirection::Sent, pkt_use_skill(tame_cast, 3, mob.id)).await;
                    last_tame_at = Instant::now();
                    if wait_for_event(&mut rx, &mut stop_rx, Duration::from_millis(2600), |ev| matches!(ev, TrainerEvent::Caught))
                        .await
                        .is_some()
                    {
                        caught_this_trip += 1;
                        self.state.lock().unwrap().stats.caught += 1;
                        self.emit_overview(&host);
                    }
                } else {
                    self.set_phase(&host, "Waiting for Tame cooldown…");
                }
            }

            sleep_or_stop(&mut stop_rx, Duration::from_millis(250)).await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn do_evolve(
        &self,
        host: &Host,
        ch: &Character,
        cid: &str,
        self_id: u32,
        here: Position,
        pet: &TrackedPet,
        skills: &[Skill],
        walk_plan: &mut WalkPlan,
        grid: Option<&WalkGrid>,
        stop_rx: &mut watch::Receiver<bool>,
    ) -> Result<()> {
        if let Some(pet_pos) = pet.position
            && chebyshev(here, pet_pos) > 2
        {
            self.set_phase(host, format!("Walking to pet #{} to evolve ({}★ → {}★)", pet.pet_id, pet.star, pet.star + 1));
            if let Some(hop) = walk_plan.next_hop(here, pet_pos, grid) {
                let _ = ch.walk(hop.x, hop.y).await;
            }
            sleep_or_stop(stop_rx, Duration::from_millis(250)).await;
            return Ok(());
        }

        walk_plan.clear();
        let (evolve_cast, _) = find_skill_cast_id(skills, SKILL_EVOLVE_VNUM, CAST_EVOLVE);
        self.set_phase(host, format!("Evolving pet #{} ({}★ → {}★)", pet.pet_id, pet.star, pet.star + 1));

        let mut rx = self.state.lock().unwrap().rosters.entry(cid.to_string()).or_default().subscribe();
        let _ = ch.send_packet(PacketDirection::Sent, pkt_ncif(2, pet.pet_id)).await;
        sleep_or_stop(stop_rx, Duration::from_millis(120)).await;
        let _ = ch.send_packet(PacketDirection::Sent, pkt_use_skill(evolve_cast, 2, pet.pet_id)).await;

        let Some(TrainerEvent::WopenEvolve(wopen)) =
            wait_for_event(&mut rx, stop_rx, Duration::from_secs(4), |ev| matches!(ev, TrainerEvent::WopenEvolve(_))).await
        else {
            host.warn(format!("Evolve window (`wopen 103`) did not open for pet #{}", pet.pet_id));
            return Ok(());
        };

        if wopen.vnum != pet.vnum || wopen.current_star != pet.star {
            host.warn(format!(
                "Evolve mismatch for pet #{}: expected vnum {} ({}★), got vnum {} ({}★) — skipping",
                pet.pet_id, pet.vnum, pet.star, wopen.vnum, wopen.current_star
            ));
            return Ok(());
        }

        let _ = ch.send_packet(PacketDirection::Sent, pkt_evolve_start()).await;
        let _ = ch.send_packet(PacketDirection::Sent, pkt_evolve_progress(self_id, 0)).await;
        for pct in [20u8, 40, 60, 80, 100] {
            if !sleep_or_stop(stop_rx, Duration::from_millis(900)).await {
                return Ok(());
            }
            let _ = ch.send_packet(PacketDirection::Sent, pkt_evolve_progress(self_id, pct)).await;
        }
        let _ = ch.send_packet(PacketDirection::Sent, pkt_evolve_confirm(wopen.target_star, wopen.vnum)).await;

        if let Some(TrainerEvent::Evolved(evolved_star)) =
            wait_for_event(&mut rx, stop_rx, Duration::from_secs(3), |ev| matches!(ev, TrainerEvent::Evolved(_))).await
        {
            let new_star = if evolved_star > 0 { evolved_star } else { wopen.target_star };
            host.info(format!("Evolved pet #{} (vnum {}) from {}★ to {}★", pet.pet_id, pet.vnum, pet.star, new_star));
            {
                let mut st = self.state.lock().unwrap();
                let target_star = st.config.target_star_level;
                record_evolution_stats(&mut st.stats, target_star, new_star);
            }
            self.emit_overview(host);
        }
        sleep_or_stop(stop_rx, Duration::from_millis(500)).await;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn do_extract(
        &self,
        host: &Host,
        ch: &Character,
        cid: &str,
        here: Position,
        pet: &TrackedPet,
        cfg: &PetTrainerConfig,
        skills: &[Skill],
        walk_plan: &mut WalkPlan,
        grid: Option<&WalkGrid>,
        stop_rx: &mut watch::Receiver<bool>,
    ) -> Result<()> {
        if let Some(pet_pos) = pet.position
            && chebyshev(here, pet_pos) > 2
        {
            self.set_phase(host, format!("Walking to pet #{} to extract {}★ essence", pet.pet_id, pet.star));
            if let Some(hop) = walk_plan.next_hop(here, pet_pos, grid) {
                let _ = ch.walk(hop.x, hop.y).await;
            }
            sleep_or_stop(stop_rx, Duration::from_millis(250)).await;
            return Ok(());
        }

        walk_plan.clear();
        let (extract_cast, _) = find_skill_cast_id(skills, SKILL_EXTRACT_VNUM, CAST_EXTRACT);
        self.set_phase(host, format!("Extracting {}★ essence from pet #{}", pet.star, pet.pet_id));

        let mut rx = self.state.lock().unwrap().rosters.entry(cid.to_string()).or_default().subscribe();
        let _ = ch.send_packet(PacketDirection::Sent, pkt_ncif(2, pet.pet_id)).await;
        sleep_or_stop(stop_rx, Duration::from_millis(120)).await;
        let _ = ch.send_packet(PacketDirection::Sent, pkt_use_skill(extract_cast, 2, pet.pet_id)).await;

        let Some(TrainerEvent::QnaiExtract(qnai)) =
            wait_for_event(&mut rx, stop_rx, Duration::from_secs(4), |ev| matches!(ev, TrainerEvent::QnaiExtract(_))).await
        else {
            host.warn(format!("Extract prompt (`qnai #guri^451`) did not arrive for pet #{}", pet.pet_id));
            return Ok(());
        };

        if let Err(err) = verify_qnai_extract(&qnai, pet, cfg) {
            host.warn(format!("{err:#} — refusing to send {}", qnai.confirm_cmd));
            let mut st = self.state.lock().unwrap();
            if !st.config.protected_pet_ids.contains(&pet.pet_id) {
                st.config.protected_pet_ids.push(pet.pet_id);
                st.config.sanitize();
            }
            st.last_error = Some(format!("{err:#}"));
            return Ok(());
        }

        if !sleep_or_stop(stop_rx, Duration::from_millis(350)).await {
            return Ok(());
        }
        let _ = ch.send_packet(PacketDirection::Sent, qnai.confirm_cmd.clone()).await;

        if wait_for_event(&mut rx, stop_rx, Duration::from_secs(3), |ev| matches!(ev, TrainerEvent::Extracted)).await.is_some() {
            host.info(format!(
                "Extracted {}★ Pet Essence (vnum {:?}) from pet #{} (vnum {})",
                qnai.star,
                essence_vnum_for_star(qnai.star),
                pet.pet_id,
                pet.vnum
            ));
            let mut st = self.state.lock().unwrap();
            st.stats.extracted += 1;
            if let Some(roster) = st.rosters.get_mut(cid) {
                roster.pets.remove(&pet.pet_id);
            }
            drop(st);
            self.emit_overview(host);
        }
        sleep_or_stop(stop_rx, Duration::from_millis(500)).await;
        Ok(())
    }

    fn stop_recording_inner(&self) {
        let mut st = self.state.lock().unwrap();
        if let Some(tx) = st.record_stop.take() {
            let _ = tx.send(true);
        }
        if let Some(path) = st.log_path.clone()
            && st.recording
        {
            append_log_line(&path, &format!("[{}] === PET TRAINER RECORD STOP ===", format_hms()));
        }
        st.recording = false;
    }

    async fn start_recording(&self, host: &Host) -> Result<()> {
        self.ensure_loaded(host);
        self.stop_recording_inner();

        let cid = self.state.lock().unwrap().config.client_id.clone();
        let Some(cid) = cid else {
            bail!("select a connected Pet Trainer character before recording");
        };
        let Some(ch) = host.character(&cid) else {
            bail!("selected Pet Trainer character is not connected in-game");
        };

        let log_path = host.data_folder()?.join(LOG_FILE);
        append_log_line(&log_path, &format!("\n[{}] === PET TRAINER RECORD START ===", format_hms()));

        if let Some(game) = ch.game() {
            append_log_line(
                &log_path,
                &format!(
                    "[{}] [TRAINER] {} (id={}) map={} ({}) pos=({},{})",
                    format_hms(),
                    game.player.name,
                    game.player.id,
                    game.map.id,
                    game.map.name,
                    game.player.position.x,
                    game.player.position.y
                ),
            );
        }

        if let Ok(skills) = ch.skills().await {
            append_log_line(&log_path, &format!("[{}] === EQUIPPED SKILLS ({}) ===", format_hms(), skills.len()));
            for sk in &skills {
                append_log_line(
                    &log_path,
                    &format!(
                        "[{}] [SKILL] cast_id={} vnum={} range={} castable={} target={:?} name={}",
                        format_hms(),
                        sk.cast_id,
                        sk.vnum,
                        sk.range,
                        sk.castable,
                        sk.target,
                        sk.name
                    ),
                );
            }
        }

        if let Ok(bags) = ch.inventory().await {
            append_log_line(&log_path, &format!("[{}] === INVENTORY (Main/Etc) ===", format_hms()));
            for bag in &bags {
                if !matches!(bag.bag_type, BagType::Main | BagType::Etc) {
                    continue;
                }
                for item in &bag.items {
                    append_log_line(
                        &log_path,
                        &format!(
                            "[{}] [INV] {:?} slot={} vnum={} qty={} name={}",
                            format_hms(),
                            bag.bag_type,
                            item.slot,
                            item.vnum,
                            item.quantity,
                            item.name
                        ),
                    );
                }
            }
        }

        let (stop_tx, mut rx) = watch::channel(false);
        {
            let mut st = self.state.lock().unwrap();
            st.recording = true;
            st.recorded_packets = 0;
            st.record_stop = Some(stop_tx);
            st.log_path = Some(log_path.clone());
            st.last_error = None;
        }

        let mut stream = ch.packets()?;
        let path = log_path;
        let plugin = self.clone();
        let host_clone = host.clone();
        let char_name = ch.name().to_string();
        tokio::spawn(async move {
            let mut last_emit = tokio::time::Instant::now();
            loop {
                tokio::select! {
                    changed = rx.changed() => {
                        if changed.is_err() || *rx.borrow() {
                            break;
                        }
                    }
                    batch = stream.next() => {
                        let Some(batch) = batch else {
                            break;
                        };
                        let mut added = 0u64;
                        for pkt in &batch.packets {
                            if is_noisy_chat(&pkt.text) {
                                continue;
                            }
                            let dir = match pkt.direction {
                                PacketDirection::Sent => "SEND >>",
                                PacketDirection::Received => "RECV <<",
                            };
                            append_log_line(&path, &format!("[{}] [TRAINER:{char_name}] {dir} {}", format_hms(), pkt.text));
                            added += 1;
                        }
                        if added > 0 {
                            {
                                let mut st = plugin.state.lock().unwrap();
                                st.recorded_packets = st.recorded_packets.saturating_add(added);
                            }
                            if last_emit.elapsed() >= Duration::from_millis(600) {
                                last_emit = tokio::time::Instant::now();
                                plugin.emit_overview(&host_clone);
                            }
                        }
                    }
                }
            }
        });

        Ok(())
    }
}

async fn sleep_or_stop(stop_rx: &mut watch::Receiver<bool>, dur: Duration) -> bool {
    if *stop_rx.borrow() {
        return false;
    }
    tokio::select! {
        _ = tokio::time::sleep(dur) => true,
        _ = stop_rx.changed() => !*stop_rx.borrow(),
    }
}

async fn wait_for_event<F>(
    rx: &mut broadcast::Receiver<TrainerEvent>,
    stop_rx: &mut watch::Receiver<bool>,
    timeout: Duration,
    mut pred: F,
) -> Option<TrainerEvent>
where
    F: FnMut(&TrainerEvent) -> bool,
{
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            _ = &mut deadline => return None,
            changed = stop_rx.changed() => {
                if changed.is_err() || *stop_rx.borrow() {
                    return None;
                }
            }
            msg = rx.recv() => match msg {
                Ok(ev) if pred(&ev) => return Some(ev),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

#[async_trait]
impl Plugin for PetTrainerPlugin {
    async fn run(&self, host: Host) -> Result<()> {
        self.ensure_loaded(&host);
        let mut interval = tokio::time::interval(Duration::from_secs(3));
        loop {
            interval.tick().await;
            self.refresh_live(&host).await;
            self.emit_overview(&host);
        }
    }

    async fn attach(&self, character: Character) -> Result<()> {
        let mut stream = character.packets()?;
        let cid = character.client_id().to_string();
        let self_id = character.id();
        let host = character.host().clone();
        let mut last_emit = Instant::now();

        while let Some(batch) = stream.next().await {
            let mut roster_changed = false;
            for pkt in &batch.packets {
                if pkt.direction != PacketDirection::Received {
                    continue;
                }
                let txt = pkt.text.as_str();
                if txt.starts_with("sc_p ")
                    || txt.starts_with("in 2 ")
                    || txt.starts_with("in 3 ")
                    || txt.starts_with("st 2 ")
                    || txt.starts_with("pinit ")
                    || txt.starts_with("out ")
                    || txt.starts_with("wopen ")
                    || txt.starts_with("qnai ")
                    || txt.starts_with("msgi ")
                    || txt.starts_with("infoi ")
                    || txt.starts_with("sayi ")
                {
                    self.ingest_packet(&cid, self_id, txt);
                    if txt.starts_with("sc_p ") || txt.starts_with("in 2 ") || txt.starts_with("st 2 ") || txt.starts_with("pinit ") {
                        roster_changed = true;
                    }
                }
            }
            if roster_changed
                && last_emit.elapsed() >= Duration::from_millis(750)
                && self.state.lock().unwrap().config.client_id.as_deref() == Some(cid.as_str())
            {
                last_emit = Instant::now();
                self.emit_overview(&host);
            }
        }
        Ok(())
    }

    async fn call(&self, call: Call) -> Result<Value> {
        self.ensure_loaded(&call.host);
        match call.method.as_str() {
            "overview" => {
                self.refresh_live(&call.host).await;
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "update_config" => {
                let mut cfg: PetTrainerConfig = serde_json::from_value(call.params.get("config").cloned().unwrap_or(Value::Null))?;
                cfg.sanitize();
                self.state.lock().unwrap().config = cfg;
                self.save_config(&call.host)?;
                self.emit_overview(&call.host);
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "toggle_protect_pet" => {
                let pet_id = call.params.get("petId").and_then(Value::as_u64).unwrap_or(0) as u32;
                if pet_id == 0 {
                    bail!("missing petId");
                }
                {
                    let mut st = self.state.lock().unwrap();
                    if let Some(pos) = st.config.protected_pet_ids.iter().position(|&id| id == pet_id) {
                        st.config.protected_pet_ids.remove(pos);
                    } else {
                        st.config.protected_pet_ids.push(pet_id);
                    }
                    st.config.sanitize();
                }
                self.save_config(&call.host)?;
                self.emit_overview(&call.host);
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "start_loop" => {
                self.refresh_live(&call.host).await;
                self.start_loop(&call.host).await?;
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "stop_loop" => {
                self.stop_loop_inner(&call.host);
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "start_record" => {
                self.refresh_live(&call.host).await;
                self.start_recording(&call.host).await?;
                self.emit_overview(&call.host);
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "stop_record" => {
                self.stop_recording_inner();
                self.emit_overview(&call.host);
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "mark_log" => {
                let label = call.params.get("label").and_then(Value::as_str).unwrap_or("MARK").trim().to_string();
                let path = self.state.lock().unwrap().log_path.clone();
                if let Some(path) = path {
                    append_log_line(&path, &format!("[{}] === MARK: {label} ===", format_hms()));
                }
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "clear_log" => {
                let path = self.state.lock().unwrap().log_path.clone();
                if let Some(path) = path {
                    let _ = std::fs::write(&path, "");
                }
                self.state.lock().unwrap().recorded_packets = 0;
                self.emit_overview(&call.host);
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            other => bail!("unknown method `{other}`"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nosvibebot_plugin_api::{game::InventoryItem, testkit::FakeHost};

    fn make_item(vnum: u32, quantity: u16, name: &str) -> InventoryItem {
        InventoryItem { slot: 0, vnum, quantity, name: name.into(), icon: 0, kind: None }
    }

    fn make_pet(pet_id: u32, vnum: u16, name: &str, star: u8, training_level: u8) -> TrackedPet {
        TrackedPet {
            pet_id,
            vnum,
            slot: Some(1),
            name: name.into(),
            level: 1,
            speed: 7,
            star,
            training_level,
            training_level_known: true,
            train_xp: 0,
            train_xp_max: 500,
            position: Some(Position { x: 11, y: 28 }),
            in_miniland: true,
            following: false,
        }
    }

    #[test]
    fn counts_pet_essences_and_sparring_cages() {
        let bags = vec![
            Bag {
                bag_type: BagType::Etc,
                slots: Some(48),
                items: vec![
                    make_item(2666, 12, "Pet Essence (1 Star)"),
                    make_item(2667, 5, "Pet Essence (2 Star)"),
                    make_item(2670, 1, "Pet Essence (5 Star)"),
                    make_item(2673, 4, "Sparring Monster Cage"),
                ],
            },
            Bag { bag_type: BagType::Main, slots: Some(48), items: vec![make_item(2666, 3, "Pet Essence (1 Star)")] },
        ];
        let (essences, cages) = count_trainer_materials(&bags);
        assert_eq!(essences, [15, 5, 0, 0, 1]);
        assert_eq!(cages, 4);
    }

    #[test]
    fn three_layer_safety_protects_main_named_locked_and_high_star_pets() {
        let mut cfg = PetTrainerConfig::default();
        cfg.protected_pet_ids.push(561315);
        cfg.sanitize();

        let otter = make_pet(543799, 683, "@", 5, 50);
        assert_eq!(pet_safety(&otter, &cfg), PetSafety::MainSpecies);
        assert!(!can_train_pet(&otter, &cfg, true));
        assert!(!can_evolve_pet(&otter, &cfg, &[5, 5, 5, 5, 5]));
        assert!(!can_extract_pet(&otter, &cfg, &[0; 5], 5));

        let locked_chicken = make_pet(561315, 333, "@", 2, 20);
        assert_eq!(pet_safety(&locked_chicken, &cfg), PetSafety::ManualLock);
        assert!(!can_extract_pet(&locked_chicken, &cfg, &[0; 5], 5));

        let named_chicken = make_pet(561316, 333, "MyFavoriteChicken", 2, 20);
        assert_eq!(pet_safety(&named_chicken, &cfg), PetSafety::CustomName);
        assert!(!can_extract_pet(&named_chicken, &cfg, &[0; 5], 5));

        let high_star_chicken = make_pet(561317, 333, "@", 3, 30);
        assert_eq!(pet_safety(&high_star_chicken, &cfg), PetSafety::Safe);
        assert!(!can_extract_pet(&high_star_chicken, &cfg, &[0; 5], 5));

        let fodder = make_pet(561318, 333, "@", 2, 20);
        assert!(can_extract_pet(&fodder, &cfg, &[0; 5], 2));

        // 3★ -> 4★ requires 2x 3★ Essence.
        let mut cfg_4star = cfg.clone();
        cfg_4star.target_star_level = 4;
        cfg_4star.max_extract_star = 3;
        let chicken_3 = make_pet(561319, 333, "@", 3, 30);
        assert!(!can_evolve_pet(&chicken_3, &cfg_4star, &[0, 0, 1, 0, 0]));
        assert!(can_evolve_pet(&chicken_3, &cfg_4star, &[0, 0, 2, 0, 0]));
        assert!(can_extract_pet(&chicken_3, &cfg_4star, &[0, 0, 1, 0, 0], 2));
        assert!(!can_extract_pet(&chicken_3, &cfg_4star, &[0, 0, 2, 0, 0], 2));

        let bad_vnum_qnai = QnaiExtract { confirm_cmd: "#guri^451^0^683^5".into(), slot: 0, vnum: 683, star: 5 };
        assert!(verify_qnai_extract(&bad_vnum_qnai, &fodder, &cfg).is_err());

        let bad_star_qnai = QnaiExtract { confirm_cmd: "#guri^451^4^333^3".into(), slot: 4, vnum: 333, star: 3 };
        assert!(verify_qnai_extract(&bad_star_qnai, &fodder, &cfg).is_err());

        let good_qnai = QnaiExtract { confirm_cmd: "#guri^451^4^333^2".into(), slot: 4, vnum: 333, star: 2 };
        assert!(verify_qnai_extract(&good_qnai, &fodder, &cfg).is_ok());
    }

    #[test]
    fn evolution_goal_counts_only_target_star_evolutions() {
        let mut stats = SessionStats::default();
        // Target = 4★: 1★->2★ and 2★->3★ must NOT increment `evolved_to_target`.
        record_evolution_stats(&mut stats, 4, 2);
        record_evolution_stats(&mut stats, 4, 3);
        assert_eq!(stats.evolved, 2);
        assert_eq!(stats.evolved_to_target, 0);

        // Only 3★->4★ increments `evolved_to_target`.
        record_evolution_stats(&mut stats, 4, 4);
        assert_eq!(stats.evolved, 3);
        assert_eq!(stats.evolved_to_target, 1);
    }

    #[test]
    fn freshly_caught_fodder_trains_on_existing_sparring_and_steps_two_cells() {
        let cfg = PetTrainerConfig::default();
        let mut fresh = make_pet(577208, 333, "@", 0, 0);
        fresh.training_level_known = false;
        fresh.position = Some(Position { x: 10, y: 8 });

        assert!(!can_train_pet(&fresh, &cfg, false));
        assert!(can_train_pet(&fresh, &cfg, true));

        let step = next_pet_step(Position { x: 10, y: 8 }, Position { x: 13, y: 26 }, None);
        assert!(chebyshev(Position { x: 10, y: 8 }, step) <= 2);
        assert_eq!(step, Position { x: 12, y: 10 });
    }

    #[tokio::test]
    async fn overview_update_config_and_toggle_protect_round_trip() {
        let fake = FakeHost::new();
        let host = fake.host();
        let plugin = PetTrainerPlugin { state: Arc::new(Mutex::new(RuntimeState::default())) };

        let overview =
            plugin.call(Call { host: host.clone(), character: None, method: "overview".into(), params: Value::Null }).await.unwrap();
        assert_eq!(overview["config"]["catchBatchSize"], 5);
        assert_eq!(overview["config"]["targetStarLevel"], 2);
        assert_eq!(overview["config"]["targetEvolveCount"], 0);
        assert_eq!(overview["config"]["fodderVnums"], serde_json::json!([333]));

        let cfg = PetTrainerConfig {
            client_id: Some("trainer-1".into()),
            catch_batch_size: 99,
            target_star_level: 9,
            target_evolve_count: 999,
            max_extract_star: 9,
            ..Default::default()
        };
        let updated = plugin
            .call(Call {
                host: host.clone(),
                character: None,
                method: "update_config".into(),
                params: serde_json::json!({ "config": serde_json::to_value(&cfg).unwrap() }),
            })
            .await
            .unwrap();
        assert_eq!(updated["config"]["clientId"], "trainer-1");
        assert_eq!(updated["config"]["catchBatchSize"], 30);
        assert_eq!(updated["config"]["targetStarLevel"], 5);
        assert_eq!(updated["config"]["targetEvolveCount"], 500);
        assert_eq!(updated["config"]["maxExtractStar"], 4);

        let locked = plugin
            .call(Call { host, character: None, method: "toggle_protect_pet".into(), params: serde_json::json!({ "petId": 543799 }) })
            .await
            .unwrap();
        assert_eq!(locked["config"]["protectedPetIds"], serde_json::json!([543799]));
    }
}
