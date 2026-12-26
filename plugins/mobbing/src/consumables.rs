use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use nosvibebot_plugin_api::{Value, tokio::time::Instant};
use serde::{Deserialize, Serialize};

const RETRY_DELAY: Duration = Duration::from_millis(2500);
const MAX_RETRY_ATTEMPTS: u8 = 4;
const TRIGGER_DEBOUNCE: Duration = Duration::from_secs(3);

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
}

// Item.dat and Card.dat. Arena variants have different buff IDs.
// Ancelloan's Blessing (121), Guardian Angel's Blessing (122), Fairy Booster (131), and
// Fairy Experience Potion (393) are StaticBuff cards (`TIME 6001`) whose lifecycle is reported
// via `vb <card_id> <0|1> <duration>`.
pub const ITEMS: [Consumable; 13] = [
    Consumable { item: 1246, buff: 116, variants: &[9020], also: &[], direct_use_packet: false },
    Consumable { item: 1247, buff: 117, variants: &[9021], also: &[], direct_use_packet: false },
    Consumable { item: 1248, buff: 118, variants: &[9022], also: &[], direct_use_packet: false },
    Consumable { item: 13795, buff: 4408, variants: &[], also: &[], direct_use_packet: false },
    Consumable { item: 1249, buff: 119, variants: &[9023], also: &[], direct_use_packet: false },
    Consumable { item: 1286, buff: 121, variants: &[9041, 1452], also: &[], direct_use_packet: true }, // Ancelloan's Blessing (+ Limited / Event)
    Consumable { item: 1285, buff: 122, variants: &[9043, 1499], also: &[], direct_use_packet: true }, // Guardian Angel's Blessing (+ Limited / Event)
    Consumable { item: 1296, buff: 131, variants: &[9074, 5194], also: &[], direct_use_packet: true }, // Fairy Booster (+ Limited / Event)
    Consumable { item: 5370, buff: 393, variants: &[9116], also: &[], direct_use_packet: true }, // Fairy Experience Potion (+ Limited)
    Consumable { item: 2566, buff: 880, variants: &[], also: &[868], direct_use_packet: false },
    Consumable { item: 2596, buff: 874, variants: &[], also: &[867], direct_use_packet: false },
    Consumable { item: 2594, buff: 867, variants: &[], also: &[874], direct_use_packet: false },
    Consumable { item: 1232, buff: 114, variants: &[], also: &[], direct_use_packet: false },
];

impl Consumable {
    pub fn contains(&self, item: u32) -> bool {
        self.item == item || self.variants.contains(&item)
    }

    pub fn uses_direct_packet(&self) -> bool {
        self.direct_use_packet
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
    /// Retries if `use_item` was ignored by the server (e.g. while casting/moving).
    retries: HashMap<u32, RetryEntry>,
}

impl Renewal {
    pub fn disarm(&mut self) {
        self.active.clear();
        self.retries.clear();
    }

    pub fn clear_retries(&mut self) {
        self.retries.clear();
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

    pub fn record_renewal(&mut self, key: u32, vnum: u32) {
        self.used(vnum);
        *self.used_counts.entry(key).or_default() += 1;
        if self.limit_reached(key) {
            self.retries.remove(&key);
        }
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
            self.retries.insert(item.item, RetryEntry { preferred, next_at: now + RETRY_DELAY, attempts: 1 });
            result.push((item.item, preferred));
        }
        result
    }

    fn record_buff(&mut self, id: u32, active: bool, ended: &mut HashSet<u32>) {
        if active {
            self.active.insert(id);
            ended.remove(&id);
            for item in ITEMS.iter().filter(|item| item.buffs().any(|b| b == id)) {
                self.retries.remove(&item.item);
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
        r.record_renewal(1286, 1286);
        assert_eq!(r.used_counts.get(&1286), Some(&1));
        assert!(!r.limit_reached(1286));

        r.record_renewal(1286, 1286);
        assert_eq!(r.used_counts.get(&1286), Some(&2));
        assert!(r.limit_reached(1286));
        assert!(r.take("vb 121 0 0", 42).is_empty());

        r.reset_counts();
        assert!(!r.limit_reached(1286));
        assert_eq!(r.take("vb 121 0 0", 42), vec![(1286, 1286)]);
    }
}
