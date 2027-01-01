//! Lightweight quest progress tracker fed by NosTale `qstlist`, `qsti`, and `qr` packets.
//!
//! Tracks active quests, their UI slot (`1` = main quest, `2` = secondary, etc.), and objective
//! completion so macros can check `quests.has(id)` / `quests.completed(id)` and claim rewards
//! with `qt 4 <slot>` (`quests.claim_reward()`).

use std::collections::{HashMap, HashSet};

use nosvibebot_game::packets::{Packet, PacketDirection};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuestProgress {
    pub quest_id: u32,
    pub slot: u32,
    pub quest_type: u32,
    /// `(current, required)` counters for each objective with `required > 0`.
    pub objectives: Vec<(u32, u32)>,
    /// True when the server flagged `ObjectivesCompleted` or every objective reached `current >= required`.
    pub completed: bool,
}

#[derive(Debug, Default)]
pub struct QuestTracker {
    active: HashMap<u32, QuestProgress>,
    completed_ids: HashSet<u32>,
    seen_list: bool,
}

impl QuestTracker {
    /// Observes a single game packet and updates tracked quest state if it is `qstlist`, `qsti`, or `qr`.
    pub fn observe(&mut self, packet: &Packet) {
        if packet.direction != PacketDirection::Received || packet.injected {
            return;
        }
        let text = packet.text.trim();
        let mut words = text.split_whitespace();
        match words.next() {
            Some("qstlist") => self.observe_qstlist(words),
            Some("qsti") => self.observe_qsti(words),
            Some("qr") => self.observe_qr(words),
            _ => {}
        }
    }

    fn observe_qstlist<'a>(&mut self, words: impl Iterator<Item = &'a str>) {
        let tokens: Vec<&str> = words.collect();
        self.seen_list = true;
        if tokens.is_empty() {
            // Bare `qstlist` means the character currently has no active quests.
            self.active.clear();
            return;
        }
        // Optional leading action token (`qstlist 1 <entries...>`, `qstlist 2 <id>`, `qstlist 3 <id>`),
        // or direct official format `qstlist <slot>.<questId>.<lineId>.<type>.<cur1>.<req1>.<done>...`.
        let (action, entries): (Option<u8>, &[&str]) = if !tokens[0].contains('.') {
            match tokens[0].parse::<u8>() {
                Ok(act) => (Some(act), &tokens[1..]),
                Err(_) => (None, &tokens[..]),
            }
        } else {
            (None, &tokens[..])
        };

        match action {
            Some(2) => {
                for entry in entries {
                    if let Some(id) = parse_quest_id(entry) {
                        self.active.remove(&id);
                    }
                }
            }
            Some(3) => {
                for entry in entries {
                    if let Some(id) = parse_quest_id(entry) {
                        self.active.remove(&id);
                        self.completed_ids.insert(id);
                    }
                }
            }
            _ => {
                if entries.is_empty() {
                    self.active.clear();
                    return;
                }
                let mut parsed_any = false;
                let mut seen = HashSet::new();
                for entry in entries {
                    match parse_dot_entry(entry) {
                        ParsedQuest::Active(progress) => {
                            parsed_any = true;
                            seen.insert(progress.quest_id);
                            self.upsert(progress);
                        }
                        ParsedQuest::ClearedSlot(slot) => {
                            parsed_any = true;
                            self.remove_slot(slot);
                        }
                        ParsedQuest::Invalid => {}
                    }
                }
                if parsed_any && (action.is_none() || action == Some(1) || seen.len() > 1) {
                    self.active.retain(|id, _| seen.contains(id));
                }
            }
        }
    }

    fn observe_qsti<'a>(&mut self, words: impl Iterator<Item = &'a str>) {
        let tokens: Vec<&str> = words.collect();
        if tokens.is_empty() {
            return;
        }
        let dot_token = if tokens[0].contains('.') {
            Some(tokens[0])
        } else if tokens.len() >= 2 && tokens[1].contains('.') {
            Some(tokens[1])
        } else {
            None
        };
        if let Some(entry) = dot_token {
            match parse_dot_entry(entry) {
                ParsedQuest::Active(progress) => self.upsert(progress),
                ParsedQuest::ClearedSlot(slot) => self.remove_slot(slot),
                ParsedQuest::Invalid => {}
            }
            return;
        }
        let nums: Vec<i32> = tokens.iter().filter_map(|t| t.parse::<i32>().ok()).collect();
        match parse_numeric_fields(&nums) {
            ParsedQuest::Active(progress) => self.upsert(progress),
            ParsedQuest::ClearedSlot(slot) => self.remove_slot(slot),
            ParsedQuest::Invalid => {}
        }
    }

    /// `qr <r1t> <r1d> <r1a> <r2t> <r2d> <r2a> <r3t> <r3d> <r3a> <r4t> <r4d> <r4a> <quest_id>`
    fn observe_qr<'a>(&mut self, words: impl Iterator<Item = &'a str>) {
        let nums: Vec<i32> = words.filter_map(|w| w.parse::<i32>().ok()).collect();
        if let Some(&quest_id) = nums.get(12)
            && quest_id > 0
        {
            let id = quest_id as u32;
            self.active.remove(&id);
            self.completed_ids.insert(id);
        }
    }

    fn upsert(&mut self, progress: QuestProgress) {
        self.seen_list = true;
        // Main quest (slot 1) is singular: a new main quest replaces the previous one.
        // Secondary/side quests (slot 2+) can share slot type `2` across up to 5 active quests
        // simultaneously (e.g. Act 5 Desert quests), so never evict other secondary quests here.
        if progress.slot == 1 {
            self.active.retain(|&id, existing| id == progress.quest_id || existing.slot != 1);
        }
        if progress.completed {
            self.completed_ids.insert(progress.quest_id);
        } else {
            self.completed_ids.remove(&progress.quest_id);
        }
        self.active.insert(progress.quest_id, progress);
    }

    fn remove_slot(&mut self, slot: u32) {
        self.seen_list = true;
        if slot == 1 || self.active.values().filter(|q| q.slot == slot).count() <= 1 {
            self.active.retain(|_, q| q.slot != slot);
        }
    }

    /// True if at least one `qstlist` or `qsti` packet has been observed for this client.
    pub fn has_seen_list(&self) -> bool {
        self.seen_list
    }

    /// Total number of currently active quests in the quest log.
    pub fn active_count(&self) -> usize {
        self.active.len()
    }

    /// Number of currently active secondary/side quests (`slot != 1`), which NosTale caps at 5.
    pub fn secondary_count(&self) -> usize {
        self.active.values().filter(|q| q.slot != 1).count()
    }

    /// Sorted list of currently active quest IDs.
    #[cfg(test)]
    pub fn active_ids(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self.active.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// True if the character currently has quest `quest_id` active (or any quest when `quest_id == 0`).
    pub fn has(&self, quest_id: u32) -> bool {
        if quest_id == 0 { !self.active.is_empty() } else { self.active.contains_key(&quest_id) }
    }

    /// True if quest `quest_id` is completed (all objectives filled or marked done).
    /// When `quest_id == 0`, checks the current main quest (slot 1, or lowest slot).
    pub fn is_completed(&self, quest_id: u32) -> bool {
        if quest_id == 0 {
            let main = self.active.values().min_by_key(|q| (q.slot != 1, q.slot, q.quest_id));
            return main.is_some_and(|q| q.completed);
        }
        self.completed_ids.contains(&quest_id) || self.active.get(&quest_id).is_some_and(|q| q.completed)
    }

    /// Returns `(slot, quest_id)` pairs of completed quests ready to claim via `qt 4 <slot>`,
    /// ordered with the main quest (slot 1) first.
    pub fn claimable_slots(&self, quest_id: u32) -> Vec<(u32, u32)> {
        if quest_id > 0 {
            return self.active.get(&quest_id).map(|q| vec![(q.slot, q.quest_id)]).unwrap_or_default();
        }
        let mut ready: Vec<(u32, u32)> = self.active.values().filter(|q| q.completed).map(|q| (q.slot, q.quest_id)).collect();
        ready.sort_by_key(|&(slot, id)| (slot != 1, slot, id));
        ready
    }
}

enum ParsedQuest {
    Active(QuestProgress),
    ClearedSlot(u32),
    Invalid,
}

fn parse_quest_id(entry: &str) -> Option<u32> {
    let parts: Vec<i32> = entry.split('.').filter_map(|p| p.parse::<i32>().ok()).collect();
    match parts.as_slice() {
        [slot, quest_id, ..] if *slot >= 1 && *slot <= 10 && *quest_id > 10 => Some(*quest_id as u32),
        [first, ..] if *first > 0 => Some(*first as u32),
        _ => None,
    }
}

fn parse_dot_entry(entry: &str) -> ParsedQuest {
    let nums: Vec<i32> = entry.split('.').filter_map(|p| p.parse::<i32>().ok()).collect();
    if nums.len() == 2 {
        let (id, status) = (nums[0], nums[1]);
        if id <= 0 {
            return ParsedQuest::Invalid;
        }
        return ParsedQuest::Active(QuestProgress {
            quest_id: id as u32,
            slot: 1,
            quest_type: 0,
            objectives: Vec::new(),
            completed: status == 2,
        });
    }
    parse_numeric_fields(&nums)
}

fn parse_numeric_fields(nums: &[i32]) -> ParsedQuest {
    if nums.len() < 5 {
        return ParsedQuest::Invalid;
    }

    // Official NosTale `QuestSubPacket` (15..=16 dot-separated fields):
    // [0] QuestSlot (1=Main, 2=Side, 5=Flower...), [1] QuestId, [2] QuestLineId, [3] QuestType,
    // [4..=5] Obj1(cur, req), [6] ObjectivesCompleted (0|1),
    // [7..=8] Obj2, [9..=10] Obj3, [11..=12] Obj4, [13..=14] Obj5, [15] QuestToShowInfo.
    if nums.len() >= 15 && (1..=10).contains(&nums[0]) {
        let slot = nums[0] as u32;
        let quest_id = nums[1];
        if quest_id <= 0 {
            return ParsedQuest::ClearedSlot(slot);
        }
        let quest_type = nums[3].max(0) as u32;
        let server_done = nums[6] != 0;
        let mut objectives = Vec::new();
        for &(cur, req) in &[(nums[4], nums[5]), (nums[7], nums[8]), (nums[9], nums[10]), (nums[11], nums[12]), (nums[13], nums[14])] {
            if req > 0 {
                objectives.push((cur.max(0) as u32, req as u32));
            }
        }
        let all_done = !objectives.is_empty() && objectives.iter().all(|(cur, req)| cur >= req);
        return ParsedQuest::Active(QuestProgress {
            quest_id: quest_id as u32,
            slot,
            quest_type,
            objectives,
            completed: server_done || all_done,
        });
    }

    // Fallback for alternate/emulator `<quest_id>.<slot>.<type>.<cur1>.<max1>...` layouts.
    let quest_id = nums[0];
    if quest_id <= 0 {
        return ParsedQuest::Invalid;
    }
    let slot = nums[1].max(1) as u32;
    let quest_type = nums[2].max(0) as u32;
    let tail = &nums[3..];
    let mut objectives = Vec::new();
    if tail.len() >= 15 {
        for chunk in tail.chunks(3).take(5) {
            if chunk.len() == 3 {
                let (target, cur, max) = (chunk[0], chunk[1], chunk[2]);
                if target > 0 && max > 0 {
                    objectives.push((cur.max(0) as u32, max as u32));
                }
            }
        }
    } else {
        for chunk in tail.chunks(2).take(5) {
            if chunk.len() == 2 {
                let (cur, max) = (chunk[0], chunk[1]);
                if max > 0 {
                    objectives.push((cur.max(0) as u32, max as u32));
                }
            }
        }
    }
    let completed = !objectives.is_empty() && objectives.iter().all(|(cur, max)| cur >= max);
    ParsedQuest::Active(QuestProgress { quest_id: quest_id as u32, slot, quest_type, objectives, completed })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recv(text: &str) -> Packet {
        Packet { seq: 0, time: 0, direction: PacketDirection::Received, text: text.to_owned(), blocked: false, injected: false }
    }

    #[test]
    fn tracks_official_16_field_qstlist_qsti_and_qr() {
        let mut tracker = QuestTracker::default();
        // Official QuestSubPacket: slot=1, questId=2045, line=10, type=1, obj1=3/10, completed=0, obj2..5=0/0, showInfo=1
        tracker.observe(&recv("qstlist 1.2045.10.1.3.10.0.0.0.0.0.0.0.0.0.1"));
        assert!(tracker.has(2045));
        assert!(tracker.has(0));
        assert_eq!(tracker.claimable_slots(2045), vec![(1, 2045)]);
        assert!(!tracker.is_completed(2045));
        assert!(tracker.claimable_slots(0).is_empty());

        // Server updates quest via `qsti` with ObjectivesCompleted = 1 (ready to claim via `qt 4 1`).
        tracker.observe(&recv("qsti 1.2045.10.1.10.10.1.0.0.0.0.0.0.0.0.1"));
        assert!(tracker.is_completed(2045));
        assert!(tracker.is_completed(0));
        assert_eq!(tracker.claimable_slots(0), vec![(1, 2045)]);

        // Reward claimed -> server sends `qr ... 2045`.
        tracker.observe(&recv("qr 0 0 0 0 0 0 0 0 0 0 0 0 2045"));
        assert!(!tracker.has(2045));
        assert!(tracker.is_completed(2045));
    }

    #[test]
    fn handles_bare_qstlist_and_slot_clearing_and_legacy_fallback() {
        let mut tracker = QuestTracker::default();
        tracker.observe(&recv("qstlist 1 2060.2.1.250.4.5.251.5.5.-1.0.0.-1.0.0.-1.0.0"));
        assert!(tracker.has(2060));
        assert!(!tracker.is_completed(2060));

        tracker.observe(&recv("qsti 2060.2.1.250.5.5.251.5.5.-1.0.0.-1.0.0.-1.0.0"));
        assert!(tracker.is_completed(2060));
        assert_eq!(tracker.claimable_slots(0), vec![(2, 2060)]);

        // Clearing slot 2 via `qsti` removes the active quest.
        tracker.observe(&recv("qsti 2.-1.0.0.0.0.0.0.0.0.0.0.0.0.0.0"));
        assert!(!tracker.has(2060));

        // Bare `qstlist` clears all active quests.
        tracker.observe(&recv("qstlist 1.2045.10.1.0.10.0.0.0.0.0.0.0.0.0.1"));
        assert!(tracker.has(2045));
        tracker.observe(&recv("qstlist"));
        assert!(!tracker.has(0));
    }

    #[test]
    fn tracks_five_simultaneous_act5_secondary_quests() {
        let mut tracker = QuestTracker::default();
        assert!(!tracker.has_seen_list());
        assert_eq!(tracker.active_count(), 0);
        assert_eq!(tracker.secondary_count(), 0);

        // Main quest in slot 1 + 5 Act 5 secondary quests all sharing slot 2.
        tracker.observe(&recv(
            "qstlist 1 1.3000.10.22.0.0.0.0.0.0.0.0.0.0.0.1 \
             2.5000.20.1.2.10.0.0.0.0.0.0.0.0.0.1 \
             2.5002.20.1.0.10.0.0.0.0.0.0.0.0.0.1 \
             2.5004.20.1.5.10.0.0.0.0.0.0.0.0.0.1 \
             2.5044.20.1.10.10.1.0.0.0.0.0.0.0.0.1 \
             2.5050.20.1.0.5.0.0.0.0.0.0.0.0.0.1",
        ));
        assert!(tracker.has_seen_list());
        assert_eq!(tracker.active_count(), 6);
        assert_eq!(tracker.secondary_count(), 5);
        assert_eq!(tracker.active_ids(), vec![3000, 5000, 5002, 5004, 5044, 5050]);
        assert!(tracker.is_completed(5044));
        assert!(!tracker.is_completed(5000));

        // Progress update via `qsti` for one secondary quest must NOT evict the other 4.
        tracker.observe(&recv("qsti 2.5000.20.1.10.10.1.0.0.0.0.0.0.0.0.1"));
        assert_eq!(tracker.active_count(), 6);
        assert_eq!(tracker.secondary_count(), 5);
        assert!(tracker.is_completed(5000));

        // Turning in 5044 via `qr` frees one secondary slot (4 left).
        tracker.observe(&recv("qr 0 0 0 0 0 0 0 0 0 0 0 0 5044"));
        assert!(!tracker.has(5044));
        assert!(tracker.is_completed(5044));
        assert_eq!(tracker.active_count(), 5);
        assert_eq!(tracker.secondary_count(), 4);
    }
}
