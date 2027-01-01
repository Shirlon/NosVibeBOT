//! Deciding what a bot may attack and when a rule applies. Nothing here talks to the game.

use std::time::Duration;

use nosvibebot_configs::bot::{CombatConfig, Condition, ConditionMatch, MonsterFilter};
use nosvibebot_game::{Monster, Npc, Player, Position, Skill, TOKEN_ENHANCER_SKILLS, TokenState};

/// The distance between two cells, in cells.
pub fn distance(a: Position, b: Position) -> f32 {
    let (dx, dy) = (f32::from(a.x) - f32::from(b.x), f32::from(a.y) - f32::from(b.y));
    dx.hypot(dy)
}

/// Whether `combat` lets the bot attack this monster at all.
pub fn may_attack(combat: &CombatConfig, monster: &Monster) -> bool {
    let listed = combat.monsters.iter().any(|kind| kind.vnum == monster.vnum);
    let wanted = match combat.filter {
        MonsterFilter::Blacklist => !listed,
        MonsterFilter::Whitelist => listed,
    };
    wanted && monster.hp.percent > 0 && !(combat.ignore_bosses && monster.is_boss)
}

/// The monster to attack next: one of the kind that comes first in `combat.priority`, and
/// among equals the one nearest to `from`.
pub fn pick_target<'a>(combat: &CombatConfig, monsters: &[&'a Monster], from: Position) -> Option<&'a Monster> {
    let rank = |monster: &Monster| combat.priority.iter().position(|kind| kind.vnum == monster.vnum).unwrap_or(usize::MAX);
    monsters.iter().copied().min_by(|a, b| rank(a).cmp(&rank(b)).then(distance(a.position, from).total_cmp(&distance(b.position, from))))
}

/// What the conditions of a rule are checked against.
pub struct Situation<'a> {
    pub player: &'a Player,
    /// The pets and the partner of the character.
    pub companions: &'a [&'a Npc],
    /// How long ago the rule was last applied; `None` if never.
    pub since_last_use: Option<Duration>,
    /// What only a skill in a fight has: the monsters within its reach, and its target's HP.
    pub fight: Option<Fight>,
    /// Live SP11/SP12 token state tracked from `ftpt 8` and `bf 1`.
    pub tokens: TokenState,
}

#[derive(Clone, Copy)]
pub struct Fight {
    pub enemies_in_reach: usize,
    pub target_hp: u8,
}

impl Situation<'_> {
    /// Whether the conditions of a rule let it apply now. The limits (`Every`) must hold
    /// whichever way the rest combine.
    pub fn allows(&self, conditions: &[Condition], matching: ConditionMatch) -> bool {
        let (limits, reasons): (Vec<Condition>, Vec<Condition>) =
            conditions.iter().partition(|condition| matches!(condition, Condition::Every(_)));
        if !limits.iter().all(|condition| self.holds(*condition)) {
            return false;
        }
        match matching {
            ConditionMatch::All => reasons.iter().all(|condition| self.holds(*condition)),
            ConditionMatch::Any => reasons.is_empty() || reasons.iter().any(|condition| self.holds(*condition)),
        }
    }

    fn holds(&self, condition: Condition) -> bool {
        use Condition::*;
        let (hp, mp) = (self.player.hp.percent, self.player.mp.percent);
        // True if one of the pets (or the partner) is below the mark.
        let companion = |partner: bool, gauge: fn(&Npc) -> u8, below: u8| {
            self.companions.iter().any(|npc| npc.is_partner == partner && gauge(npc) < below)
        };
        let fight = |check: fn(Fight, u8) -> bool, value: u8| self.fight.is_some_and(|fight| check(fight, value));

        match condition {
            PlayerHpAbove(value) => hp > value,
            PlayerHpBelow(value) => hp < value,
            PlayerMpAbove(value) => mp > value,
            PlayerMpBelow(value) => mp < value,
            PartnerHpBelow(value) => companion(true, |npc| npc.hp.percent, value),
            PartnerMpBelow(value) => companion(true, |npc| npc.mp.percent, value),
            PetHpBelow(value) => companion(false, |npc| npc.hp.percent, value),
            PetMpBelow(value) => companion(false, |npc| npc.mp.percent, value),
            Every(seconds) => self.since_last_use.is_none_or(|since| since >= Duration::from_secs(seconds.into())),
            EnemiesMoreThan(value) => fight(|fight, value| fight.enemies_in_reach > value.into(), value),
            EnemiesFewerThan(value) => fight(|fight, value| fight.enemies_in_reach < value.into(), value),
            TargetHpAbove(value) => fight(|fight, value| fight.target_hp > value, value),
            TargetHpBelow(value) => fight(|fight, value| fight.target_hp < value, value),
            TokensAtLeast(value) => self.tokens.tokens >= value,
            TokensBelow(value) => self.tokens.tokens < value,
            EnhanceWithTokens(value) => self.tokens.tokens >= value.max(1),
        }
    }
}

/// Maximum `PlayerHpBelow(v)` percentage treated as a critical emergency HP potion
/// (e.g. Full/Divine Recovery Potions at 20–60%). Higher thresholds (e.g. cakes/snacks at
/// 75–95%) stay in the normal item pass so eating cakes can NEVER starve or put a cooldown
/// lock on emergency 100% HP potions.
pub const CRITICAL_HP_MAX_THRESHOLD: u8 = 65;

/// Returns the lowest `PlayerHpBelow(v)` threshold on `conditions` when it qualifies as a
/// critical emergency HP rule (`v <= CRITICAL_HP_MAX_THRESHOLD`), or `None` for normal
/// items / snacks / cakes.
pub fn critical_hp_threshold(conditions: &[Condition]) -> Option<u8> {
    conditions
        .iter()
        .filter_map(|c| match *c {
            Condition::PlayerHpBelow(v) if v <= CRITICAL_HP_MAX_THRESHOLD => Some(v),
            _ => None,
        })
        .min()
}

/// Whether any condition on a skill rule asks to activate the SP's token-enhancement mode
/// (e.g. Mineral Injection `365`) before casting the skill.
pub fn needs_token_enhancement(conditions: &[Condition]) -> bool {
    conditions.iter().any(|c| matches!(c, Condition::EnhanceWithTokens(_)))
}

/// Resolves which skill should actually be cast for a rule whose conditions already hold:
/// - If the rule does not use `EnhanceWithTokens`, returns `Some(target_skill)`.
/// - If `token_state.enhancement_active` is already `true` (e.g. `Injection Mode 4140` is on),
///   returns `Some(target_skill)` so it fires enhanced!
/// - Otherwise looks up a ready SP11 token-enhancer skill (`TOKEN_ENHANCER_SKILLS`, e.g.
///   Mineral Injection `365`) in `all_skills`:
///   - If ready, returns `Some(enhancer)` so the bot activates token mode FIRST.
///   - If on cooldown / unavailable, returns `None` so the bot does NOT waste `target_skill`
///     unenhanced.
pub fn resolve_token_skill<'a>(
    conditions: &[Condition],
    target_skill: &'a Skill,
    all_skills: &'a [Skill],
    token_state: TokenState,
) -> Option<&'a Skill> {
    if !needs_token_enhancement(conditions) || token_state.enhancement_active {
        return Some(target_skill);
    }
    all_skills.iter().find(|s| TOKEN_ENHANCER_SKILLS.contains(&s.vnum) && s.castable && s.cooldown.is_none())
}

#[cfg(test)]
mod tests {
    use nosvibebot_configs::bot::MonsterKind;
    use nosvibebot_game::{Gauge, PlayerClass};

    use super::*;

    fn monster(id: u32, vnum: u16, x: u16) -> Monster {
        let gauge = Gauge { percent: 100, current: None, max: None };
        let position = Position { x, y: 0 };
        Monster {
            id,
            vnum,
            icon: 0,
            is_boss: false,
            name: String::new(),
            level: 1,
            hero_level: 0,
            race: 0,
            hp: gauge,
            mp: gauge,
            position,
            direction: 0,
            speed: 0,
        }
    }

    #[test]
    fn priority_beats_distance() {
        let combat = CombatConfig { priority: vec![MonsterKind { vnum: 7, icon: 0, name: String::new() }], ..Default::default() };
        let (near, far, wanted) = (monster(1, 3, 1), monster(2, 3, 9), monster(3, 7, 5));

        let target = pick_target(&combat, &[&far, &wanted, &near], Position { x: 0, y: 0 });
        assert_eq!(target.map(|m| m.id), Some(3));
        let target = pick_target(&combat, &[&far, &near], Position { x: 0, y: 0 });
        assert_eq!(target.map(|m| m.id), Some(1));
    }

    #[test]
    fn a_whitelist_admits_only_what_it_lists() {
        let listed = vec![MonsterKind { vnum: 7, icon: 0, name: String::new() }];
        let combat = CombatConfig { filter: MonsterFilter::Whitelist, monsters: listed, ..Default::default() };
        assert!(may_attack(&combat, &monster(1, 7, 0)));
        assert!(!may_attack(&combat, &monster(2, 8, 0)));
    }

    fn player(hp: u8, mp: u8) -> Player {
        let gauge = |percent| Gauge { percent, current: None, max: None };
        Player {
            id: 1,
            name: String::new(),
            class: PlayerClass::Archer,
            level: 1,
            hero_level: 0,
            hp: gauge(hp),
            mp: gauge(mp),
            position: Position { x: 0, y: 0 },
            direction: 0,
            speed: 0,
            title: None,
            family: None,
            is_gm: false,
            portrait_icon: None,
            is_resting: false,
            gold: None,
            destination: None,
        }
    }

    #[test]
    fn conditions_combine_as_the_rule_says_but_limits_always_hold() {
        use Condition::*;
        let (low_hp, healthy) = (player(30, 90), player(90, 90));
        let situation =
            |player, since| Situation { player, companions: &[], since_last_use: since, fight: None, tokens: TokenState::default() };
        let either = [PlayerHpBelow(50), PlayerMpBelow(50)];

        assert!(!situation(&low_hp, None).allows(&either, ConditionMatch::All));
        assert!(situation(&low_hp, None).allows(&either, ConditionMatch::Any));
        assert!(!situation(&healthy, None).allows(&either, ConditionMatch::Any));

        // Used a second ago: "every 10 seconds" holds it back whichever way the rest combine.
        let limited = [PlayerHpBelow(50), Every(10)];
        let just_used = Some(Duration::from_secs(1));
        assert!(!situation(&low_hp, just_used).allows(&limited, ConditionMatch::Any));
        assert!(situation(&low_hp, None).allows(&limited, ConditionMatch::Any));
        // With nothing but a limit, the limit alone decides.
        assert!(situation(&healthy, None).allows(&[Every(10)], ConditionMatch::Any));
    }

    #[test]
    fn token_conditions_and_auto_enhancer_resolution() {
        use nosvibebot_game::{Cooldown, SkillTarget};
        let me = player(100, 100);
        let skill = |vnum: u32, cast_id: u16, on_cd: bool| Skill {
            vnum,
            cast_id,
            name: String::new(),
            icon: 0,
            range: 0,
            castable: true,
            target: Some(SkillTarget::Caster),
            cooldown: on_cd.then_some(Cooldown { total_ms: 2000, remaining_ms: 1000 }),
        };

        let sit = |tokens: u8, enhancement_active: bool| Situation {
            player: &me,
            companions: &[],
            since_last_use: None,
            fight: None,
            tokens: TokenState { tokens, gauge: 0, enhancement_active },
        };

        // TokensAtLeast & TokensBelow
        assert!(!sit(0, false).allows(&[Condition::TokensAtLeast(1)], ConditionMatch::All));
        assert!(sit(1, false).allows(&[Condition::TokensAtLeast(1)], ConditionMatch::All));
        assert!(sit(1, false).allows(&[Condition::TokensBelow(2)], ConditionMatch::All));
        assert!(!sit(2, false).allows(&[Condition::TokensBelow(2)], ConditionMatch::All));

        // EnhanceWithTokens(1) requires >= 1 token
        let conds = [Condition::EnhanceWithTokens(1)];
        assert!(!sit(0, false).allows(&conds, ConditionMatch::All));
        assert!(sit(1, false).allows(&conds, ConditionMatch::All));

        // Resolution with Mineral Injection (365) ready vs on cooldown vs Injection Mode active
        let rotating_hammer = skill(368, 5, false);
        let mineral_ready = skill(365, 2, false);
        let mineral_cd = skill(365, 2, true);

        let all_ready = [mineral_ready.clone(), rotating_hammer.clone()];
        // 1 token, no buff -> casts Mineral Injection (365) first
        let picked =
            resolve_token_skill(&conds, &rotating_hammer, &all_ready, TokenState { tokens: 1, gauge: 0, enhancement_active: false });
        assert_eq!(picked.map(|s| s.vnum), Some(365));

        // 1 token, buff active -> casts Rotating Hammer (368) enhanced!
        let picked =
            resolve_token_skill(&conds, &rotating_hammer, &all_ready, TokenState { tokens: 1, gauge: 0, enhancement_active: true });
        assert_eq!(picked.map(|s| s.vnum), Some(368));

        // 1 token, no buff, Mineral Injection on CD -> holds off (None) so skill is not wasted unenhanced
        let all_cd = [mineral_cd, rotating_hammer.clone()];
        let picked = resolve_token_skill(&conds, &rotating_hammer, &all_cd, TokenState { tokens: 1, gauge: 0, enhancement_active: false });
        assert_eq!(picked, None);
    }
}
