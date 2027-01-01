use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use nosvibebot_plugin_api::{Value, tokio::time::Instant};
use serde::{Deserialize, Serialize};

const RETRY_DELAY: Duration = Duration::from_millis(1800);
const MAX_RETRY_ATTEMPTS: u8 = 24;
const TRIGGER_DEBOUNCE: Duration = Duration::from_secs(3);
/// Quiet gap after any outgoing `u_i` / `wear` packet (e.g. cakes/snacks/potions) so NosTale's
/// global item-use lock never silently drops a consumable renewal.
const ITEM_USE_QUIET_GAP: Duration = Duration::from_millis(1050);
/// Synthetic buff ID representing an occupied Amulet / Tarot equipment slot (`equip` slot `11`).
const AMULET_TAROT_BUFF: u32 = 990_011;

#[derive(Clone, Copy, Serialize)]
pub struct Consumable {
    pub item: u32,
    pub buff: u32,
    variants: &'static [u32],
    also: &'static [u32],
    /// Items with `Item.dat` confirmation flag (`FLAG[8] = 1`, e.g. Ancelloan's Blessing)
    /// open a client-side `"Use the item?"` popup when triggered via `kUseItem`, so Mobbing
    /// sends the exact `u_i 1 <id> <bag> <slot> 0 0 ` packet that Confirm sends.
    #[serde(skip)]
    direct_use_packet: bool,
    /// Equipment slot index for wearable timed items (e.g. `Some(11)` for Tarot Cards in Amulet slot).
    #[serde(skip)]
    wear_slot: Option<u8>,
    /// Optional Sealed item VNUM in `BagType::Main` that unseals into this wearable Tarot Card.
    #[serde(skip)]
    sealed_vnum: Option<u32>,
}

// Item.dat and Card.dat. Arena variants have different buff IDs.
// Ancelloan's Blessing (121), Guardian Angel's Blessing (122), Fairy Booster (131), and
// Fairy Experience Potion (393) are StaticBuff cards (`TIME 6001`) whose lifecycle is reported
// via `vb <card_id> <0|1> <duration>`.
// Tarot Card (The Tower: 4052 / 8111, sealed 1900) and Tarot Card (The Star: 4053 / 8112, sealed 1901)
// are 3-hour timed equipment items worn in Amulet slot 11 (`wear <slot> 0`, tracked via `equip`).
pub const ITEMS: [Consumable; 15] = [
    Consumable { item: 1246, buff: 116, variants: &[9020], also: &[], direct_use_packet: false, wear_slot: None, sealed_vnum: None },
    Consumable { item: 1247, buff: 117, variants: &[9021], also: &[], direct_use_packet: false, wear_slot: None, sealed_vnum: None },
    Consumable { item: 1248, buff: 118, variants: &[9022], also: &[], direct_use_packet: false, wear_slot: None, sealed_vnum: None },
    Consumable { item: 13795, buff: 4408, variants: &[], also: &[], direct_use_packet: false, wear_slot: None, sealed_vnum: None },
    Consumable { item: 1249, buff: 119, variants: &[9023], also: &[], direct_use_packet: false, wear_slot: None, sealed_vnum: None },
    Consumable { item: 1286, buff: 121, variants: &[9041, 1452], also: &[], direct_use_packet: true, wear_slot: None, sealed_vnum: None }, // Ancelloan's Blessing (+ Limited / Event)
    Consumable { item: 1285, buff: 122, variants: &[9043, 1499], also: &[], direct_use_packet: true, wear_slot: None, sealed_vnum: None }, // Guardian Angel's Blessing (+ Limited / Event)
    Consumable { item: 1296, buff: 131, variants: &[9074, 5194], also: &[], direct_use_packet: true, wear_slot: None, sealed_vnum: None }, // Fairy Booster (+ Limited / Event)
    Consumable { item: 5370, buff: 393, variants: &[9116], also: &[], direct_use_packet: true, wear_slot: None, sealed_vnum: None }, // Fairy Experience Potion (+ Limited)
    Consumable {
        item: 4052,
        buff: AMULET_TAROT_BUFF,
        variants: &[8111],
        also: &[],
        direct_use_packet: false,
        wear_slot: Some(11),
        sealed_vnum: Some(1900),
    }, // Tarot Card (The Tower) (+ Limited, Sealed 1900)
    Consumable {
        item: 4053,
        buff: AMULET_TAROT_BUFF,
        variants: &[8112],
        also: &[],
        direct_use_packet: false,
        wear_slot: Some(11),
        sealed_vnum: Some(1901),
    }, // Tarot Card (The Star) (+ Limited, Sealed 1901)
    Consumable { item: 2566, buff: 880, variants: &[], also: &[868], direct_use_packet: false, wear_slot: None, sealed_vnum: None },
    Consumable { item: 2596, buff: 874, variants: &[], also: &[867], direct_use_packet: false, wear_slot: None, sealed_vnum: None },
    Consumable { item: 2594, buff: 867, variants: &[], also: &[874], direct_use_packet: false, wear_slot: None, sealed_vnum: None },
    Consumable { item: 1232, buff: 114, variants: &[], also: &[], direct_use_packet: false, wear_slot: None, sealed_vnum: None },
];

impl Consumable {
    pub fn contains(&self, item: u32) -> bool {
        self.item == item || self.variants.contains(&item)
    }

    pub fn uses_direct_packet(&self) -> bool {
        self.direct_use_packet
    }

    pub fn is_wearable(&self) -> bool {
        self.wear_slot.is_some()
    }

    pub fn sealed_vnum(&self) -> Option<u32> {
        self.sealed_vnum
    }

    fn buffs(&self) -> impl Iterator<Item = u32> + '_ {
        std::iter::once(self.buff).chain(self.also.iter().copied())
    }

    fn shares_buff_with(&self, key: u32) -> bool {
        ITEMS.iter().any(|other| other.item == key && other.buffs().any(|buff| self.buffs().any(|id| id == buff)))
    }
}

struct RetryEntry {
    preferred: u32,
    next_at: Instant,
    attempts: u8,
    /// True once Mobbing actually sent at least one `u_i` / `wear` / `use_item` attempt for this
    /// expiry so `used_counts` increments ONLY when the server confirms the buff became active.
    sent_once: bool,
}

/// Saved per-character Mobbing consumables configuration.
/// Accepts both the legacy JSON array `[1286, 5370]` and the new object `{ enabled, limits }`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsumablesSettings {
    #[serde(default)]
    pub enabled: HashSet<u32>,
    /// Optional max auto-renewal count per consumable key (`0` or absent = unlimited).
    #[serde(default)]
    pub limits: HashMap<u32, u32>,
}

impl ConsumablesSettings {
    pub fn from_value(value: Value) -> Self {
        if value.is_array() {
            let enabled: HashSet<u32> = HashSet::deserialize(value).unwrap_or_default();
            return Self { enabled, limits: HashMap::new() };
        }
        Self::deserialize(value).unwrap_or_default()
    }
}

/// Parses a server bind/wear confirmation prompt for a Tarot Card:
/// `qnai #wear^18^0^1 1179 2 4052 0` -> `Some(("#wear^18^0^1", 4052))`.
pub fn parse_wear_confirm(text: &str) -> Option<(String, u32)> {
    let mut words = text.split_whitespace();
    let header = words.next()?;
    if !matches!(header, "qnai" | "qna" | "dlgi" | "dlg") {
        return None;
    }
    let cmd = words.next()?;
    if !cmd.starts_with("#wear^") {
        return None;
    }
    let _msg_id = words.next()?;
    let _arg_type = words.next()?;
    let vnum: u32 = words.next()?.parse().ok()?;
    Some((cmd.to_owned(), vnum))
}

#[derive(Default)]
pub struct Renewal {
    pub enabled: HashSet<u32>,
    /// Optional max renewal uses per consumable key (`0` / absent = unlimited).
    pub limits: HashMap<u32, u32>,
    /// How many times each consumable key has been auto-renewed since start/reset.
    pub used_counts: HashMap<u32, u32>,
    active: HashSet<u32>,
    /// Last concrete vnum used for each consumable key (e.g. Limited/Event vs standard).
    preferred: HashMap<u32, u32>,
    /// Last consumable key used in each shared-buff group (to avoid double-using meals that share buffs).
    last_in_group: HashMap<u32, Instant>,
    /// Debounces duplicate `bf ... 0` packets for the same buff.
    last_trigger: HashMap<u32, Instant>,
    /// Retries if `use_item` was ignored by the server (e.g. while eating cakes/snacks or casting).
    retries: HashMap<u32, RetryEntry>,
    /// Last outgoing `u_i` / `wear` packet timestamp (player, bot, or mobbing) to slip renewals into a clean window.
    last_use_packet: Option<Instant>,
    /// Tracks a `wear <slot> 0` sent for a wearable Tarot Card so we auto-confirm `qnai #wear^...`.
    pending_wear: Option<(u32, Instant)>,
}

impl Renewal {
    pub fn disarm(&mut self) {
        self.active.clear();
        self.retries.clear();
    }

    /// Clears cached active buff flags after a dropped packet batch without abandoning in-flight retries.
    pub fn clear_active(&mut self) {
        self.active.clear();
    }

    pub fn clear_retries(&mut self) {
        self.retries.clear();
    }

    /// Records that any `u_i` or `wear` packet was just sent on this client (including cakes/snacks/potions).
    pub fn note_item_packet_sent(&mut self) {
        self.last_use_packet = Some(Instant::now());
    }

    /// How long to wait before sending the next consumable `u_i`/`wear` so it does not collide with
    /// NosTale's ~1s item-use lock from a recently eaten cake/snack/potion or previous consumable.
    pub fn item_window_wait(&self) -> Duration {
        self.last_use_packet.map(|at| ITEM_USE_QUIET_GAP.saturating_sub(at.elapsed())).unwrap_or(Duration::ZERO)
    }

    /// Current retry attempt number for `key` (`1` on first attempt, `>= 2` on retries).
    pub fn attempt_count(&self, key: u32) -> u8 {
        self.retries.get(&key).map_or(1, |entry| entry.attempts)
    }

    pub fn configure(&mut self, enabled: HashSet<u32>) {
        self.retries.retain(|key, _| enabled.contains(key));
        self.enabled = enabled;
    }

    pub fn configure_settings(&mut self, settings: ConsumablesSettings) {
        self.configure(settings.enabled);
        self.limits = settings.limits.into_iter().filter(|(_, limit)| *limit > 0).collect();
    }

    pub fn settings(&self) -> ConsumablesSettings {
        ConsumablesSettings { enabled: self.enabled.clone(), limits: self.limits.clone() }
    }

    pub fn set_limit(&mut self, item: u32, limit: u32) {
        if limit == 0 {
            self.limits.remove(&item);
        } else {
            self.limits.insert(item, limit);
            if self.limit_reached(item) {
                self.retries.remove(&item);
            }
        }
    }

    pub fn reset_counts(&mut self) {
        self.used_counts.clear();
    }

    pub fn limit_reached(&self, key: u32) -> bool {
        self.limits.get(&key).copied().is_some_and(|max| max > 0 && self.used_counts.get(&key).copied().unwrap_or(0) >= max)
    }

    /// Records that Mobbing just sent a renewal attempt for `key` (`vnum`).
    /// Does NOT increment `used_counts` yet — `used_counts` only increments once the server
    /// confirms the buff/equip became active, so cake-blocked attempts never burn user limits.
    pub fn record_attempt(&mut self, key: u32, vnum: u32) {
        self.used(vnum);
        self.note_item_packet_sent();
        let entry = self.retries.entry(key).or_insert_with(|| RetryEntry {
            preferred: vnum,
            next_at: Instant::now() + RETRY_DELAY,
            attempts: 1,
            sent_once: true,
        });
        entry.preferred = vnum;
        entry.sent_once = true;
        entry.next_at = Instant::now() + RETRY_DELAY;
    }

    pub fn used(&mut self, vnum: u32) {
        let Some(item) = ITEMS.iter().find(|item| item.contains(vnum)) else { return };
        self.preferred.insert(item.item, vnum);
        self.last_in_group.insert(item.item, Instant::now());
    }

    /// Cancels retry for `key` (e.g. when the player has none left in inventory).
    pub fn clear_retry(&mut self, key: u32) {
        self.retries.remove(&key);
    }

    /// Remembers that Mobbing just sent `wear <slot> 0` for `vnum` so the incoming `qnai #wear^...`
    /// confirmation prompt is answered automatically.
    pub fn note_wear_sent(&mut self, vnum: u32) {
        self.pending_wear = Some((vnum, Instant::now()));
    }

    /// If `text` is a `qnai #wear^<slot>^0^1 ... <vnum>` prompt for an enabled wearable Tarot Card
    /// that Mobbing is renewing, returns the `#wear^...` confirmation packet to send.
    pub fn take_wear_confirm(&mut self, text: &str) -> Option<String> {
        let (cmd, vnum) = parse_wear_confirm(text)?;
        let item = ITEMS.iter().find(|it| it.is_wearable() && it.contains(vnum))?;
        let recent_wear = self.pending_wear.is_some_and(|(v, at)| v == vnum && at.elapsed() < Duration::from_secs(6));
        if recent_wear || self.enabled.contains(&item.item) {
            self.pending_wear = None;
            return Some(cmd);
        }
        None
    }

    /// Returns enabled consumables whose renewal did not produce a buff yet and are due for a retry.
    pub fn due_retries(&mut self) -> Vec<(u32, u32)> {
        let now = Instant::now();
        let mut due = Vec::new();
        let mut exhausted = Vec::new();
        for (&key, entry) in &mut self.retries {
            let Some(item) = ITEMS.iter().find(|it| it.item == key) else {
                exhausted.push(key);
                continue;
            };
            let limit_reached =
                self.limits.get(&key).copied().is_some_and(|max| max > 0 && self.used_counts.get(&key).copied().unwrap_or(0) >= max);
            if !self.enabled.contains(&key) || limit_reached || item.buffs().any(|id| self.active.contains(&id)) {
                exhausted.push(key);
                continue;
            }
            if now >= entry.next_at {
                if entry.attempts >= MAX_RETRY_ATTEMPTS {
                    exhausted.push(key);
                } else {
                    entry.attempts += 1;
                    entry.next_at = now + RETRY_DELAY;
                    due.push((key, entry.preferred));
                }
            }
        }
        for key in exhausted {
            self.retries.remove(&key);
        }
        due
    }

    pub fn take(&mut self, text: &str, player: u32) -> Vec<(u32, u32)> {
        let mut words = text.split_whitespace();
        let mut ended = HashSet::new();
        match words.next() {
            Some("bf") => {
                if words.next() != Some("1") || words.next().and_then(|id| id.parse().ok()) != Some(player) {
                    return Vec::new();
                }
                let changed = words.filter_map(|entry| {
                    let mut fields = entry.split('.');
                    let _: i32 = fields.next()?.parse().ok()?;
                    let id: u32 = fields.next()?.parse().ok()?;
                    let duration: u32 = fields.next()?.parse().ok()?;
                    fields.next().is_none().then_some((id, duration > 0))
                });
                for (id, active) in changed {
                    self.record_buff(id, active, &mut ended);
                }
            }
            Some("vb") => {
                // Static buffs (e.g. Ancelloan's Blessing 121, Fairy Experience Potion 393)
                // are sent as `vb <card_id> <active: 0|1> <duration>`.
                let (Some(id), Some(state), Some(duration)) = (
                    words.next().and_then(|w| w.parse::<u32>().ok()),
                    words.next().and_then(|w| w.parse::<i32>().ok()),
                    words.next().and_then(|w| w.parse::<i32>().ok()),
                ) else {
                    return Vec::new();
                };
                let active = state > 0 && duration != 0;
                self.record_buff(id, active, &mut ended);
            }
            Some("equip") => {
                // `equip <weapon_up> <armor_up> <slot>.<vnum>.<rare>.<up>...`
                // Slot 11 is Amulet / Tarot Card. When empty, a timed Tarot Card expired (or none is worn).
                // When occupied (either by a Tarot Card or another amulet), never overwrite the slot.
                if words.next().is_none() || words.next().is_none() {
                    return Vec::new();
                }
                let mut amulet_vnum: Option<u32> = None;
                for entry in words {
                    let mut fields = entry.split('.');
                    let Ok(slot) = fields.next().unwrap_or_default().parse::<u8>() else {
                        continue;
                    };
                    if slot == 11 {
                        // NosTale sends bound/timed items in `equip` with negative VNUMs (e.g. `11.-4052.0...`).
                        if let Some(vnum) = fields.next().and_then(|v| v.parse::<i32>().ok()).filter(|&v| v != 0) {
                            amulet_vnum = Some(vnum.unsigned_abs());
                        }
                        break;
                    }
                }
                if let Some(vnum) = amulet_vnum {
                    self.used(vnum);
                    self.record_buff(AMULET_TAROT_BUFF, true, &mut ended);
                } else {
                    self.record_buff(AMULET_TAROT_BUFF, false, &mut ended);
                }
            }
            _ => return Vec::new(),
        }
        if ended.is_empty() {
            return Vec::new();
        }

        let now = Instant::now();
        let mut result: Vec<(u32, u32)> = Vec::new();
        for item in &ITEMS {
            if !self.enabled.contains(&item.item) || self.limit_reached(item.item) {
                continue;
            }
            if !item.buffs().any(|id| ended.contains(&id)) || item.buffs().any(|id| self.active.contains(&id)) {
                continue;
            }
            // If another item sharing this buff (even a disabled meal) was used most recently,
            // respect the player's switch and do not override it with a different item.
            let latest_in_group = ITEMS
                .iter()
                .filter(|other| item.shares_buff_with(other.item))
                .filter_map(|other| self.last_in_group.get(&other.item).map(|&at| (at, other.item)))
                .max_by_key(|(at, _)| *at)
                .map(|(_, key)| key);
            if let Some(latest) = latest_in_group
                && latest != item.item
            {
                continue;
            }
            if result.iter().any(|(chosen, _)| item.shares_buff_with(*chosen)) {
                continue;
            }
            if self.last_trigger.get(&item.item).is_some_and(|t| now.duration_since(*t) < TRIGGER_DEBOUNCE) {
                continue;
            }
            self.last_trigger.insert(item.item, now);
            let preferred = self.preferred.get(&item.item).copied().unwrap_or(item.item);
            self.retries.insert(item.item, RetryEntry { preferred, next_at: now + RETRY_DELAY, attempts: 1, sent_once: false });
            result.push((item.item, preferred));
        }
        result
    }

    fn record_buff(&mut self, id: u32, active: bool, ended: &mut HashSet<u32>) {
        if active {
            self.active.insert(id);
            ended.remove(&id);
            for item in ITEMS.iter().filter(|item| item.buffs().any(|b| b == id)) {
                if let Some(entry) = self.retries.remove(&item.item)
                    && entry.sent_once
                {
                    *self.used_counts.entry(item.item).or_default() += 1;
                }
            }
        } else {
            self.active.remove(&id);
            ended.insert(id);
        }
    }

    pub fn can_renew(&self, item: &Consumable) -> bool {
        self.enabled.contains(&item.item) && !self.limit_reached(item.item) && !item.buffs().any(|id| self.active.contains(&id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renews_enabled_consumable_even_when_buff_started_before_plugin() {
        let mut r = Renewal::default();
        r.configure(HashSet::from([1286, 5370])); // Ancelloan's Blessing + Fairy Experience Potion

        // Buff 121 expires via `vb` (static buff) without having seen its initial application.
        let due = r.take("vb 121 0 0", 42);
        assert_eq!(due, vec![(1286, 1286)]);

        // Duplicate expire packet right after is debounced.
        assert!(r.take("vb 121 0 6001", 42).is_empty());

        // Static buff active confirmation clears retry.
        assert!(r.take("vb 121 1 36000", 42).is_empty());
        assert!(!r.retries.contains_key(&1286));

        // Buff 393 (Fairy Experience Potion) expires via `vb` after Limited variant 9116 was used.
        r.used(9116);
        let due_fairy = r.take("vb 393 0 0", 42);
        assert_eq!(due_fairy, vec![(5370, 9116)]);

        // Once the server confirms static buff 393 is active again, its retry is cleared.
        assert!(r.take("vb 393 1 36000", 42).is_empty());
        assert!(!r.retries.contains_key(&5370));
    }

    #[test]
    fn ancelloan_guardian_fairy_booster_and_fairy_xp_use_direct_packet() {
        let ance = ITEMS.iter().find(|it| it.item == 1286).unwrap();
        let guardian = ITEMS.iter().find(|it| it.item == 1285).unwrap();
        let booster = ITEMS.iter().find(|it| it.item == 1296).unwrap();
        let fairy = ITEMS.iter().find(|it| it.item == 5370).unwrap();
        let atk = ITEMS.iter().find(|it| it.item == 1246).unwrap();
        assert!(ance.uses_direct_packet());
        assert!(guardian.uses_direct_packet());
        assert!(guardian.contains(9043));
        assert!(guardian.contains(1499));
        assert!(booster.uses_direct_packet());
        assert!(booster.contains(9074));
        assert!(booster.contains(5194));
        assert!(fairy.uses_direct_packet());
        assert!(!atk.uses_direct_packet());

        let mut r = Renewal::default();
        r.configure(HashSet::from([1285, 1296]));
        r.used(9043);
        assert_eq!(r.take("vb 122 0 0", 42), vec![(1285, 9043)]);
        assert!(r.take("vb 122 1 36000", 42).is_empty());
        assert!(!r.retries.contains_key(&1285));

        r.used(9074);
        assert_eq!(r.take("vb 131 0 0", 42), vec![(1296, 9074)]);
        assert!(r.take("vb 131 1 36000", 42).is_empty());
        assert!(!r.retries.contains_key(&1296));
    }

    #[test]
    fn shared_buff_meals_renew_only_one_item() {
        let mut r = Renewal::default();
        r.configure(HashSet::from([2596, 2594]));
        r.used(2594);
        let due = r.take("bf 1 7 0.867.0", 7);
        assert_eq!(due, vec![(2594, 2594)]);
    }

    #[test]
    fn enforces_per_item_renewal_limits_and_migrates_legacy_settings() {
        let legacy = ConsumablesSettings::from_value(nosvibebot_plugin_api::json!([1286, 5370]));
        assert_eq!(legacy.enabled, HashSet::from([1286, 5370]));
        assert!(legacy.limits.is_empty());

        let modern = ConsumablesSettings::from_value(nosvibebot_plugin_api::json!({
            "enabled": [1286],
            "limits": { "1286": 2 }
        }));
        assert_eq!(modern.enabled, HashSet::from([1286]));
        assert_eq!(modern.limits.get(&1286), Some(&2));

        let mut r = Renewal::default();
        r.configure_settings(modern);
        assert!(!r.limit_reached(1286));

        // Expiry triggers renewal; a failed/blocked attempt must NOT burn the limit or increment used_counts!
        assert_eq!(r.take("vb 121 0 0", 42), vec![(1286, 1286)]);
        r.record_attempt(1286, 1286);
        assert_eq!(r.used_counts.get(&1286).copied().unwrap_or(0), 0);
        assert!(!r.limit_reached(1286));

        // Once the server confirms the buff is active, used_counts increments to 1 and retries clear.
        assert!(r.take("vb 121 1 36000", 42).is_empty());
        assert_eq!(r.used_counts.get(&1286), Some(&1));
        assert!(!r.limit_reached(1286));

        // Second confirmed renewal reaches the limit of 2 and stops further auto-renewals.
        r.last_trigger.clear();
        assert_eq!(r.take("vb 121 0 0", 42), vec![(1286, 1286)]);
        r.record_attempt(1286, 1286);
        assert!(r.take("vb 121 1 36000", 42).is_empty());
        assert_eq!(r.used_counts.get(&1286), Some(&2));
        assert!(r.limit_reached(1286));
        r.last_trigger.clear();
        assert!(r.take("vb 121 0 0", 42).is_empty());

        r.reset_counts();
        assert!(!r.limit_reached(1286));
        assert_eq!(r.take("vb 121 0 0", 42), vec![(1286, 1286)]);
    }

    #[test]
    fn dropped_packets_keep_pending_retries_and_track_item_use_window() {
        let mut r = Renewal::default();
        r.configure(HashSet::from([13795])); // Fragrant Bag
        assert_eq!(r.take("bf 1 7 0.4408.0", 7), vec![(13795, 13795)]);
        r.record_attempt(13795, 13795);
        assert!(r.item_window_wait() > Duration::ZERO);

        // Clearing active cache on dropped packets must NOT cancel the pending retry.
        r.clear_active();
        assert!(r.retries.contains_key(&13795));

        // Confirming buff 4408 clears retry and counts the successful use once.
        assert!(r.take("bf 1 7 0.4408.6000", 7).is_empty());
        assert!(!r.retries.contains_key(&13795));
        assert_eq!(r.used_counts.get(&13795), Some(&1));
    }

    #[test]
    fn tarot_tower_and_star_renew_when_amulet_slot_empties_and_respect_other_amulets() {
        let tower = ITEMS.iter().find(|it| it.item == 4052).unwrap();
        let star = ITEMS.iter().find(|it| it.item == 4053).unwrap();
        assert!(tower.is_wearable());
        assert!(tower.contains(8111));
        assert_eq!(tower.sealed_vnum(), Some(1900));
        assert!(star.is_wearable());
        assert!(star.contains(8112));
        assert_eq!(star.sealed_vnum(), Some(1901));

        let mut r = Renewal::default();
        r.configure(HashSet::from([4052, 4053]));

        // Wearing Limited Star Tarot in slot 11 marks active and sets preferred variant to 8112.
        assert!(r.take("equip 75 75 0.100.5.7.0.0.0 11.8112.0.0.0.0.0", 7).is_empty());
        assert!(!r.can_renew(star));
        assert!(!r.can_renew(tower));

        // Slot 11 disappears when Tarot expires -> renews Star (preferred limited variant 8112).
        assert_eq!(r.take("equip 75 75 0.100.5.7.0.0.0", 7), vec![(4053, 8112)]);

        // Wearing a non-Tarot amulet (e.g. Draco/Heroic) in slot 11 must NOT trigger Tarot renewal.
        assert!(r.take("equip 75 75 0.100.5.7.0.0.0 11.4500.0.0.0.0.0", 7).is_empty());
        assert!(!r.can_renew(tower));
        assert!(!r.can_renew(star));

        // Bound/active items in `equip` can carry negative VNUMs (e.g. `11.-4052.0...`): must still count as active!
        assert!(r.take("equip 75 75 0.-4453.5.7.0.0.0 11.-4052.0.0.0.0.0", 7).is_empty());
        assert!(!r.can_renew(tower));

        // Official `qnai #wear^18^0^1 1179 2 4052 0` confirmation prompt auto-confirms for enabled Tarot only.
        r.note_wear_sent(4052);
        assert_eq!(r.take_wear_confirm("qnai #wear^18^0^1 1179 2 4052 0"), Some("#wear^18^0^1".into()));
        assert_eq!(r.take_wear_confirm("qnai #wear^18^0^1 1179 2 4500 0"), None);
    }
}
