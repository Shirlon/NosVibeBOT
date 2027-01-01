//! Packet parser and helpers for Fishing SP automation & NPC fish selling.
//!
//! Fishing packets follow the MIT-licensed `FishBot-v2` reference:
//! - `guri 6 1 <selfId> 30` -> normal fish bite
//! - `guri 6 1 <selfId> 31` -> legendary fish bite
//! - `guri 6 1 <selfId> 0`  -> fishing cycle ended, ready to cast again
//! - `say 1 <selfId> 10 fish data ...` -> fish result message, ready to cast again
//! - `sayi 1 <selfId> <type> 2497 ...` -> out of bait
//! - `sr <castId>` / `eff 1 <selfId> 8` -> skill cooldown updates
//! - `c_map <...> 1` / `tp 1 <selfId> ...` -> safety stop on map change or teleport
//!
//! Verified official NPC shop & fish selling packets:
//! - Open shop: `ncif 2 <npc_id>` -> `npc_req 2 <npc_id>` -> `shopping 0 0 2 <npc_id>` (confirmed by `n_inv 2 <npc_id> ...`)
//! - Sell stack: `sell 2 <npc_id> <bag_tab> <slot> <quantity> 0` (`bag_tab = 2` for Etc)
//! - Close shop: `shopclose`

use nosvibebot_plugin_api::game::BagType;

pub const THROW_ROD_CAST_ID: u16 = 1;
pub const REEL_IN_CAST_ID: u16 = 2;

pub const MAKE_BAIT_CAST_ID: u16 = 3;
pub const EXP_BUFF_CAST_ID: u16 = 8;
pub const FISH_LINE_CAST_ID: u16 = 9;
pub const PRO_BAIT_CAST_ID: u16 = 10;

pub const MAKE_BAIT_VNUM: u32 = 967;
pub const BAIT_ITEM_VNUM: u32 = 2614;
pub const EXP_BUFF_VNUM: u32 = 1007;
pub const FISH_LINE_VNUM: u32 = 1008;
pub const PRO_BAIT_VNUM: u32 = 1009;

/// Fishing SP fish vnums in `Item.dat` (`10400..=10478` currently; room up to `10599` for future acts).
pub const FISH_VNUM_MIN: u32 = 10_400;
pub const FISH_VNUM_MAX: u32 = 10_599;
pub const ETC_BAG_TAB: u8 = 2;
pub const SHOP_CLOSE_PACKET: &str = "shopclose";

/// Whether an item in the player's inventory is a Fishing SP fish.
pub fn is_fish_item(bag_type: BagType, vnum: u32, item_type: Option<u8>, item_subtype: Option<u8>) -> bool {
    if bag_type != BagType::Etc {
        return false;
    }
    if (FISH_VNUM_MIN..=FISH_VNUM_MAX).contains(&vnum) {
        return true;
    }
    vnum >= FISH_VNUM_MIN && item_type == Some(3) && item_subtype == Some(0)
}

/// Exact NPC sell value for one unit of an item, verified against official `Item.dat` and live `gold` deltas.
/// `Etc` sell items (`item_type == 3`, including all Fishing SP fish) sell for 100% of `Item.dat` price.
pub fn npc_sell_price(vnum: u32, catalog_price: u32, item_type: Option<u8>) -> u64 {
    if item_type == Some(3) || (FISH_VNUM_MIN..=FISH_VNUM_MAX).contains(&vnum) {
        u64::from(catalog_price)
    } else {
        u64::from(catalog_price) / 20
    }
}

pub fn shopping_packet(npc_id: u32) -> String {
    format!("shopping 0 0 2 {npc_id}")
}

pub fn sell_packet(npc_id: u32, bag_tab: u8, slot: u16, quantity: u16) -> String {
    format!("sell 2 {npc_id} {bag_tab} {slot} {quantity} 0")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FishEvent {
    Bite { legendary: bool },
    CycleEnded,
    FishData,
    OutOfBait,
    SkillReady(u16),
    CooldownsReset,
    MapChanged,
    Teleported,
}

pub fn parse_packet(text: &str, self_id: u32) -> Option<FishEvent> {
    let words: Vec<&str> = text.trim().split(' ').collect();
    let opcode = *words.first()?;

    match opcode {
        "guri" => {
            if words.len() < 5 || words[1] != "6" || words[2] != "1" {
                return None;
            }
            if words[3].parse::<u32>().ok()? != self_id {
                return None;
            }
            match words[4] {
                "30" => Some(FishEvent::Bite { legendary: false }),
                "31" => Some(FishEvent::Bite { legendary: true }),
                "0" => Some(FishEvent::CycleEnded),
                _ => None,
            }
        }
        "say" => {
            if words.len() < 6 || words[1] != "1" {
                return None;
            }
            if words[2].parse::<u32>().ok()? != self_id {
                return None;
            }
            if words[3] == "10" && words[4] == "fish" && words[5] == "data" { Some(FishEvent::FishData) } else { None }
        }
        "sayi" => {
            if words.len() < 5 || words[1] != "1" {
                return None;
            }
            if words[2].parse::<u32>().ok()? != self_id {
                return None;
            }
            if words[4] == "2497" { Some(FishEvent::OutOfBait) } else { None }
        }
        "sr" => {
            let cast_id = words.get(1)?.parse::<u16>().ok()?;
            Some(FishEvent::SkillReady(cast_id))
        }
        "eff" => {
            if words.len() >= 4 && words[1] == "1" && words[2].parse::<u32>().ok() == Some(self_id) && words[3] == "8" {
                Some(FishEvent::CooldownsReset)
            } else {
                None
            }
        }
        "c_map" => {
            if words.len() >= 4 && words[3] == "1" {
                Some(FishEvent::MapChanged)
            } else {
                None
            }
        }
        "tp" => {
            if words.len() >= 6 && words[1] == "1" && words[2].parse::<u32>().ok() == Some(self_id) {
                Some(FishEvent::Teleported)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bites_and_cycle_end_for_self_only() {
        assert_eq!(parse_packet("guri 6 1 7 30", 7), Some(FishEvent::Bite { legendary: false }));
        assert_eq!(parse_packet("guri 6 1 7 31", 7), Some(FishEvent::Bite { legendary: true }));
        assert_eq!(parse_packet("guri 6 1 7 0", 7), Some(FishEvent::CycleEnded));
        assert_eq!(parse_packet("guri 6 1 99 30", 7), None);
    }

    #[test]
    fn parses_fish_data_and_out_of_bait() {
        assert_eq!(parse_packet("say 1 7 10 fish data 12", 7), Some(FishEvent::FishData));
        assert_eq!(parse_packet("sayi 1 7 12 2497 0 0 0", 7), Some(FishEvent::OutOfBait));
        assert_eq!(parse_packet("sayi 1 8 12 2497 0 0 0", 7), None);
    }

    #[test]
    fn parses_cooldown_and_safety_packets() {
        assert_eq!(parse_packet("sr 3", 7), Some(FishEvent::SkillReady(3)));
        assert_eq!(parse_packet("eff 1 7 8", 7), Some(FishEvent::CooldownsReset));
        assert_eq!(parse_packet("c_map 0 1 1", 7), Some(FishEvent::MapChanged));
        assert_eq!(parse_packet("c_map 0 1 0", 7), None);
        assert_eq!(parse_packet("tp 1 7 25 40 0", 7), Some(FishEvent::Teleported));
        assert_eq!(parse_packet("tp 1 99 25 40 0", 7), None);
    }

    #[test]
    fn identifies_fish_and_formats_npc_sell_packets() {
        assert!(is_fish_item(BagType::Etc, 10477, Some(3), Some(0)));
        assert!(!is_fish_item(BagType::Etc, BAIT_ITEM_VNUM, Some(5), Some(0)));
        assert!(!is_fish_item(BagType::Equipment, 10477, Some(3), Some(0)));

        assert_eq!(npc_sell_price(10477, 170_000, Some(3)), 170_000);
        assert_eq!(npc_sell_price(2614, 500, Some(5)), 25);
        assert_eq!(shopping_packet(10890), "shopping 0 0 2 10890");
        assert_eq!(sell_packet(10890, ETC_BAG_TAB, 59, 2), "sell 2 10890 2 59 2 0");
    }
}
