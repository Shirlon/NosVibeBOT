//! Verified Pet Trainer SP protocol constants, packet parsers, and packet builders.
//!
//! Captured from official NosTale (`Bladusres`, Miniland `map 20001` & NosVille `map 1`).

use serde::{Deserialize, Serialize};

pub const MINILAND_MAP_ID: u32 = 20_001;
pub const NOSVILLE_MAP_ID: u32 = 1;

/// Default NosVille fodder monster (`Chicken`).
pub const DEFAULT_CATCH_VNUM: u16 = 333;

/// Miniland exit portal (`gp 3 8 4998 -1 0 0`) and NosVille Miniland entrance (`gp 48 132 4995 3 5 0`).
pub const MINILAND_EXIT_FALLBACK: (u16, u16) = (3, 8);
pub const NOSVILLE_MINILAND_PORTAL_FALLBACK: (u16, u16) = (48, 132);
pub const MINILAND_TRAINING_SPOT: (u16, u16) = (13, 26);

/// `Pet Essence (1..5 Star)` verified from `Item.dat`.
pub const ESSENCE_VNUMS: [u32; 5] = [2666, 2667, 2668, 2669, 2670];
/// `Sparring Monster Cage` verified from `Item.dat`.
pub const SPARRING_CAGE_VNUM: u32 = 2673;

/// Pet Trainer SP skill vnums & default `cast_id`s.
pub const SKILL_WHIP_VNUM: u32 = 1786;
pub const SKILL_TAME_VNUM: u32 = 1787;
pub const SKILL_SUMMON_WEAK_VNUM: u32 = 1788;
pub const SKILL_EXTRACT_VNUM: u32 = 1789;
pub const SKILL_EVOLVE_VNUM: u32 = 1790;
pub const SKILL_SUMMON_MEDIUM_VNUM: u32 = 1792;
pub const SKILL_SUMMON_STRONG_VNUM: u32 = 1794;

pub const CAST_WHIP: u16 = 0;
pub const CAST_TAME: u16 = 1;
pub const CAST_SUMMON_WEAK: u16 = 2;
pub const CAST_EXTRACT: u16 = 3;
pub const CAST_EVOLVE: u16 = 4;
pub const CAST_SUMMON_MEDIUM: u16 = 6;
pub const CAST_SUMMON_STRONG: u16 = 8;

/// Known Sparring Monster vnums spawned in Miniland (`1532` Medium, `1535` Strong, plus neighboring weak/variants).
pub const SPARRING_VNUM_RANGE: std::ops::RangeInclusive<u16> = 1529..=1538;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SparringKind {
    Weak,
    Medium,
    Strong,
}

impl SparringKind {
    pub fn skill_vnum(self) -> u32 {
        match self {
            Self::Weak => SKILL_SUMMON_WEAK_VNUM,
            Self::Medium => SKILL_SUMMON_MEDIUM_VNUM,
            Self::Strong => SKILL_SUMMON_STRONG_VNUM,
        }
    }

    pub fn fallback_cast_id(self) -> u16 {
        match self {
            Self::Weak => CAST_SUMMON_WEAK,
            Self::Medium => CAST_SUMMON_MEDIUM,
            Self::Strong => CAST_SUMMON_STRONG,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SparringTier {
    /// Automatically uses Weak for 1★, Medium for 2★, and Strong for 3★+ (reusing existing sparring monsters).
    #[default]
    Auto,
    /// Uses Weak for 1★ and Medium for 2★+ for fast early leveling without summoning Strong.
    WeakAndMedium,
    Weak,
    Medium,
    Strong,
}

impl SparringTier {
    /// Preferred sparring monster tier for a pet at the given star rating (`0` = newly caught / unknown).
    pub fn preferred_for_star(self, star: u8) -> SparringKind {
        match self {
            Self::Auto => match star {
                0 | 1 => SparringKind::Weak,
                2 => SparringKind::Medium,
                _ => SparringKind::Strong,
            },
            Self::WeakAndMedium => match star {
                0 | 1 => SparringKind::Weak,
                _ => SparringKind::Medium,
            },
            Self::Weak => SparringKind::Weak,
            Self::Medium => SparringKind::Medium,
            Self::Strong => SparringKind::Strong,
        }
    }
}

/// Classifies a Miniland Sparring Monster into Weak / Medium / Strong by vnum, level, or name.
pub fn classify_sparring_monster(vnum: u16, level: u8, name: &str) -> SparringKind {
    let lower = name.to_ascii_lowercase();
    if vnum == 1535 || level >= 85 || lower.contains("strong") || lower.contains("siln") {
        SparringKind::Strong
    } else if vnum == 1532 || level >= 45 {
        SparringKind::Medium
    } else {
        SparringKind::Weak
    }
}

/// Maximum training level reachable at a given star rating (`1★ -> 10`, `2★ -> 20`, ..., `6★ -> 60`).
pub fn max_training_level(star: u8) -> u8 {
    star.saturating_mul(10)
}

/// Number of `current_star` Pet Essences required to evolve from `current_star` to `current_star + 1`.
/// - `1★ → 2★`: 1× 1★ Essence
/// - `2★ → 3★`: 1× 2★ Essence
/// - `3★ → 4★`: 2× 3★ Essence
/// - `4★ → 5★`: 2× 4★ Essence
/// - `5★ → 6★`: 3× 5★ Essence
pub fn essence_cost_for_evolution(current_star: u8) -> u32 {
    match current_star {
        1 | 2 => 1,
        3 | 4 => 2,
        5 => 3,
        _ => 1,
    }
}

/// Inventory item vnum of the Pet Essence required to evolve a pet of `star` to `star + 1`
/// (and produced when extracting a maxed pet of `star`).
pub fn essence_vnum_for_star(star: u8) -> Option<u32> {
    let idx = usize::from(star.checked_sub(1)?);
    ESSENCE_VNUMS.get(idx).copied()
}

pub fn is_sparring_monster(vnum: u16, name: &str) -> bool {
    SPARRING_VNUM_RANGE.contains(&vnum) || name.to_ascii_lowercase().contains("sparring")
}

/// Parsed `sc_p` packet (full per-pet training & star status sent on catch, dismiss, extract, evolve, and training XP gain).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScPetInfo {
    pub slot: u16,
    pub vnum: u16,
    pub pet_id: u32,
    pub level: u8,
    pub name: String,
    pub star: u8,
    pub training_level: u8,
    pub train_xp: u32,
    pub train_xp_max: u32,
}

/// Parses `sc_p <slot> <vnum> <pet_id> <level> ... <name> <u1> <u2> <star> <training_level> <p1> <p2> <train_xp> <train_xp_max>`.
pub fn parse_sc_p(text: &str) -> Option<ScPetInfo> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.first().copied() != Some("sc_p") || parts.len() < 41 {
        return None;
    }
    let slot = parts[1].parse().ok()?;
    let vnum = parts[2].parse().ok()?;
    let pet_id = parts[3].parse().ok()?;
    let level = parts[4].parse().ok()?;
    let len = parts.len();
    let train_xp_max = parts[len - 1].parse().ok()?;
    let train_xp = parts[len - 2].parse().ok()?;
    let training_level = parts[len - 5].parse().ok()?;
    let star = parts[len - 6].parse().ok()?;
    let name = parts[len - 9].to_string();
    Some(ScPetInfo { slot, vnum, pet_id, level, name, star, training_level, train_xp, train_xp_max })
}

/// Parsed `in 2 ...` packet for player pets standing on the map (Miniland or following).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InPetInfo {
    pub vnum: u16,
    pub pet_id: u32,
    pub x: u16,
    pub y: u16,
    pub owner_id: u32,
    pub name: String,
    pub star: u8,
}

/// Parses `in 2 <vnum> <pet_id> <x> <y> ... <owner_id> ... <name> <mate_kind> ... <star> <0>`.
/// Returns `Some` only for Pets (`mate_kind == 2`, not Partners `mate_kind == 1` or map NPCs `owner_id == -1`).
pub fn parse_in_pet(text: &str) -> Option<InPetInfo> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.len() < 31 || parts[0] != "in" || parts[1] != "2" {
        return None;
    }
    let vnum = parts[2].parse().ok()?;
    let pet_id = parts[3].parse().ok()?;
    let x = parts[4].parse().ok()?;
    let y = parts[5].parse().ok()?;
    let owner_id: i64 = parts[12].parse().ok()?;
    if owner_id <= 0 {
        return None;
    }
    let name = parts[16].to_string();
    // mate_kind: 1 = Partner, 2 = Pet.
    let mate_kind: i32 = parts[17].parse().ok()?;
    if mate_kind != 2 {
        return None;
    }
    let star = parts[parts.len() - 2].parse().ok()?;
    Some(InPetInfo { vnum, pet_id, x, y, owner_id: owner_id as u32, name, star })
}

/// Parsed `st 2 <pet_id> <level> <training_level> <hp%> <mp%> ...` response to `ncif 2 <pet_id>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StPetInfo {
    pub pet_id: u32,
    pub level: u8,
    pub training_level: u8,
    pub hp_pct: u8,
}

pub fn parse_st_pet(text: &str) -> Option<StPetInfo> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.len() < 7 || parts[0] != "st" || parts[1] != "2" {
        return None;
    }
    Some(StPetInfo {
        pet_id: parts[2].parse().ok()?,
        level: parts[3].parse().ok()?,
        training_level: parts[4].parse().ok()?,
        hp_pct: parts[5].parse().ok()?,
    })
}

/// Parses `pinit <count> <entry1> <entry2> ...` and returns the `pet_id` currently following the player
/// (entity kind `2` with companion slot `1`), or `None` if no pet is following.
pub fn parse_pinit_following_pet(text: &str) -> Option<Option<u32>> {
    let mut parts = text.split_whitespace();
    if parts.next()? != "pinit" {
        return None;
    }
    let _count = parts.next()?;
    let mut pet = None;
    for entry in parts {
        let mut fields = entry.split('|');
        let kind = fields.next()?;
        let id = fields.next()?;
        let slot = fields.next()?;
        if kind == "2"
            && slot == "1"
            && let Ok(pet_id) = id.parse::<u32>()
        {
            pet = Some(pet_id);
        }
    }
    Some(pet)
}

/// Parsed `wopen 103 <target_star> <vnum> <current_star>` sent after `u_s 4 2 <pet_id>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WopenEvolve {
    pub target_star: u8,
    pub vnum: u16,
    pub current_star: u8,
}

pub fn parse_wopen_evolve(text: &str) -> Option<WopenEvolve> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.len() < 5 || parts[0] != "wopen" || parts[1] != "103" {
        return None;
    }
    Some(WopenEvolve { target_star: parts[2].parse().ok()?, vnum: parts[3].parse().ok()?, current_star: parts[4].parse().ok()? })
}

/// Parsed `qnai #guri^451^<slot>^<vnum>^<star> 2628 ...` confirmation prompt sent after `u_s 3 2 <pet_id>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QnaiExtract {
    pub confirm_cmd: String,
    pub slot: u16,
    pub vnum: u16,
    pub star: u8,
}

pub fn parse_qnai_extract(text: &str) -> Option<QnaiExtract> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.len() < 3 || parts[0] != "qnai" {
        return None;
    }
    let cmd = parts[1];
    let fields: Vec<&str> = cmd.split('^').collect();
    if fields.len() < 5 || fields[0] != "#guri" || fields[1] != "451" {
        return None;
    }
    Some(QnaiExtract {
        confirm_cmd: cmd.to_string(),
        slot: fields[2].parse().ok()?,
        vnum: fields[3].parse().ok()?,
        star: fields[4].parse().ok()?,
    })
}

/// Parsed `in 3 <vnum> <mob_id> <x> <y> ...` for monsters spawning on the map.
pub fn parse_in_monster(text: &str) -> Option<(u16, u32, u16, u16)> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.len() < 6 || parts[0] != "in" || parts[1] != "3" {
        return None;
    }
    Some((parts[2].parse().ok()?, parts[3].parse().ok()?, parts[4].parse().ok()?, parts[5].parse().ok()?))
}

/// Parsed `out <kind> <entity_id>`.
pub fn parse_out(text: &str) -> Option<(u8, u32)> {
    let mut parts = text.split_whitespace();
    if parts.next()? != "out" {
        return None;
    }
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// `msgi 0 2614 ...` — Pet successfully tamed/caught.
pub fn is_pet_caught(text: &str) -> bool {
    let parts: Vec<&str> = text.split_whitespace().collect();
    parts.len() >= 3 && parts[0] == "msgi" && parts[2] == "2614"
}

/// `msgi 0 2618 4 <new_star> ...` — Pet successfully evolved.
pub fn parse_pet_evolved(text: &str) -> Option<u8> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    if parts.len() >= 5 && parts[0] == "msgi" && parts[2] == "2618" { parts[4].parse().ok() } else { None }
}

/// `infoi 2627 ...` — Essence extracted successfully.
pub fn is_essence_extracted(text: &str) -> bool {
    let parts: Vec<&str> = text.split_whitespace().collect();
    parts.len() >= 2 && parts[0] == "infoi" && parts[1] == "2627"
}

/// `sayi 1 <self_id> 10 2634 ...` — Pet reached max training level for its current star.
pub fn is_max_training_notice(text: &str) -> bool {
    let parts: Vec<&str> = text.split_whitespace().collect();
    parts.len() >= 5 && parts[0] == "sayi" && parts[4] == "2634"
}

// --- Packet Builders ---

pub fn pkt_use_skill(cast_id: u16, target_kind: u8, target_id: u32) -> String {
    format!("u_s {cast_id} {target_kind} {target_id}")
}

pub fn pkt_ncif(entity_kind: u8, entity_id: u32) -> String {
    format!("ncif {entity_kind} {entity_id}")
}

pub fn pkt_dismiss_pet(pet_id: u32) -> String {
    format!("n_run 4 3 3 {pet_id}")
}

pub fn pkt_evolve_start() -> &'static str {
    "guri 2 -3"
}

pub fn pkt_evolve_progress(self_id: u32, pct: u8) -> String {
    format!("guri 5 1 {self_id} {pct} -2")
}

pub fn pkt_evolve_confirm(target_star: u8, vnum: u16) -> String {
    format!("up_gr 103 {target_star} {vnum}")
}

pub fn pkt_ptctl_batch(map_id: u32, moves: &[(u32, u16, u16)], speed: u8) -> Option<String> {
    let first_id = moves.first()?.0;
    let mut out = format!("ptctl {map_id} {}", moves.len());
    for &(pet_id, x, y) in moves {
        out.push_str(&format!(" {pet_id} {x} {y}"));
    }
    out.push_str(&format!(" {first_id} {speed}"));
    Some(out)
}

pub fn pkt_suctl_batch(map_id: u32, pet_ids: &[u32], target_mob_id: u32) -> Option<String> {
    if pet_ids.is_empty() {
        return None;
    }
    let mut out = format!("suctl {map_id} {}", pet_ids.len());
    for &pet_id in pet_ids {
        out.push_str(&format!(" {pet_id} 3 {target_mob_id}"));
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_sc_p_packets() {
        let chicken_max = "sc_p 4 333 561315 1 3000 0 0 0 272 280 147 4 70 0 118 31 117 31 113 0 4 4 4 4 2556 2556 2410 2410 0 15 0 @ 0 0 2 20 1825 1797 0 500";
        let info = parse_sc_p(chicken_max).unwrap();
        assert_eq!(info.slot, 4);
        assert_eq!(info.vnum, 333);
        assert_eq!(info.pet_id, 561315);
        assert_eq!(info.level, 1);
        assert_eq!(info.name, "@");
        assert_eq!(info.star, 2);
        assert_eq!(info.training_level, 20);
        assert_eq!(info.train_xp, 0);
        assert_eq!(info.train_xp_max, 500);
        assert_eq!(max_training_level(info.star), 20);

        let otter = "sc_p 0 683 543799 93 3000 42569836 0 1 1527 1738 1011 19 100 8 737 546 707 546 652 2 76 86 66 76 44324 44324 11935 11935 0 67009700 0 @ 0 0 5 50 1805 1801 0 3820";
        let otter_info = parse_sc_p(otter).unwrap();
        assert_eq!(otter_info.vnum, 683);
        assert_eq!(otter_info.star, 5);
        assert_eq!(otter_info.training_level, 50);

        let training = "sc_p 13 181 563086 55 3000 0 0 0 730 906 498 6 160 0 325 301 329 301 318 3 22 17 37 -3 0 13533 4889 4889 0 850664 0 @ 0 0 3 28 1797 1811 400 930";
        let t = parse_sc_p(training).unwrap();
        assert_eq!(t.star, 3);
        assert_eq!(t.training_level, 28);
        assert_eq!(t.train_xp, 400);
        assert_eq!(t.train_xp_max, 930);
    }

    #[test]
    fn parses_in_pet_and_ignores_partner_and_npcs() {
        let pet_line = "in 2 333 561288 11 28 2 100 100 0 0 3 7732 1 0 -1 @ 2 -1 0 0 0 0 0 0 0 0 0 0 0 2 0";
        let p = parse_in_pet(pet_line).unwrap();
        assert_eq!(p.vnum, 333);
        assert_eq!(p.pet_id, 561288);
        assert_eq!(p.owner_id, 7732);
        assert_eq!(p.star, 2);
        assert_eq!(p.name, "@");

        let partner_line = "in 2 2557 543798 5 8 2 100 100 0 0 3 7732 1 0 3206 @ 1 0 1 1880 1881 1882 0 0 0 0 2723 0 0 0 0";
        assert!(parse_in_pet(partner_line).is_none());

        let npc_line = "in 2 1947 3116 110 141 2 100 100 469 0 0 -1 1 0 -1 - 0 -1 0 0 0 0 0 0 0 0 0 0 0 0 0";
        assert!(parse_in_pet(npc_line).is_none());
    }

    #[test]
    fn parses_evolve_and_extract_prompts() {
        let w = parse_wopen_evolve("wopen  103 3 333 2").unwrap();
        assert_eq!(w, WopenEvolve { target_star: 3, vnum: 333, current_star: 2 });

        let q = parse_qnai_extract("qnai #guri^451^4^333^2 2628 0 0 0").unwrap();
        assert_eq!(q.confirm_cmd, "#guri^451^4^333^2");
        assert_eq!(q.slot, 4);
        assert_eq!(q.vnum, 333);
        assert_eq!(q.star, 2);

        assert!(is_pet_caught("msgi 0 2614 0 0 0 0 0"));
        assert_eq!(parse_pet_evolved("msgi 0 2618 4 3 0 0 0"), Some(3));
        assert!(is_essence_extracted("infoi 2627 0 0 0"));
        assert!(is_max_training_notice("sayi 1 7732 10 2634 0 0 0 0 0"));
    }

    #[test]
    fn parses_pinit_and_builds_batch_pet_commands() {
        let with_pet = "pinit 5 2|543798|0|92|@|2|3206|1|2723|0|0 2|577191|1|1|@|2|333|0|0|0|0 1|7732|2|97|Bladusres|2|1|1|49|65|0|0|0";
        assert_eq!(parse_pinit_following_pet(with_pet), Some(Some(577191)));

        let no_pet = "pinit 4 2|543798|0|92|@|2|3206|1|2723|0|0 1|7732|2|97|Bladusres|2|1|1|49|65|0|0|0";
        assert_eq!(parse_pinit_following_pet(no_pet), Some(None));

        assert_eq!(pkt_suctl_batch(20001, &[562602, 563264], 577415).as_deref(), Some("suctl 20001 2 562602 3 577415 563264 3 577415"));
        assert_eq!(
            pkt_ptctl_batch(20001, &[(561433, 12, 23), (560113, 12, 23)], 7).as_deref(),
            Some("ptctl 20001 2 561433 12 23 560113 12 23 561433 7")
        );
    }

    #[test]
    fn evolution_essence_costs_and_sparring_classification() {
        assert_eq!(essence_cost_for_evolution(1), 1);
        assert_eq!(essence_cost_for_evolution(2), 1);
        assert_eq!(essence_cost_for_evolution(3), 2);
        assert_eq!(essence_cost_for_evolution(4), 2);
        assert_eq!(essence_cost_for_evolution(5), 3);

        assert_eq!(classify_sparring_monster(1530, 20, "Weak Sparring Monster"), SparringKind::Weak);
        assert_eq!(classify_sparring_monster(1532, 75, "Sparring Monster"), SparringKind::Medium);
        assert_eq!(classify_sparring_monster(1535, 99, "Strong Sparring Monster"), SparringKind::Strong);

        assert_eq!(SparringTier::Auto.preferred_for_star(1), SparringKind::Weak);
        assert_eq!(SparringTier::Auto.preferred_for_star(2), SparringKind::Medium);
        assert_eq!(SparringTier::Auto.preferred_for_star(3), SparringKind::Strong);
        assert_eq!(SparringTier::WeakAndMedium.preferred_for_star(1), SparringKind::Weak);
        assert_eq!(SparringTier::WeakAndMedium.preferred_for_star(3), SparringKind::Medium);
    }
}
