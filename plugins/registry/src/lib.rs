//! Every plugin compiled into NosVibeBOT, in the order of their ids.
//!
//! Written by `cargo xtask sync-plugins` from the folders of plugins/: do not edit.

#![forbid(unsafe_code)]

use nosvibebot_plugin_api::Registered;

/// The plugins, each with the id of its folder and its `plugin.toml`.
// Laid out by `cargo xtask sync-plugins`, whose check compares it to what it writes.
#[rustfmt::skip]
pub fn all() -> Vec<Registered> {
    vec![
        Registered::new("damage-meter", include_str!("../../damage-meter/plugin.toml"), nosvibebot_plugin_damage_meter::plugin),
        Registered::new("event-timers", include_str!("../../event-timers/plugin.toml"), nosvibebot_plugin_event_timers::plugin),
        Registered::new("extended-options", include_str!("../../extended-options/plugin.toml"), nosvibebot_plugin_extended_options::plugin),
        Registered::new("fishing", include_str!("../../fishing/plugin.toml"), nosvibebot_plugin_fishing::plugin),
        Registered::new("minigames", include_str!("../../minigames/plugin.toml"), nosvibebot_plugin_minigames::plugin),
        Registered::new("miniland-buffer", include_str!("../../miniland-buffer/plugin.toml"), nosvibebot_plugin_miniland_buffer::plugin),
        Registered::new("mobbing", include_str!("../../mobbing/plugin.toml"), nosvibebot_plugin_mobbing::plugin),
        Registered::new("pet-trainer", include_str!("../../pet-trainer/plugin.toml"), nosvibebot_plugin_pet_trainer::plugin),
        Registered::new("team-arena", include_str!("../../team-arena/plugin.toml"), nosvibebot_plugin_team_arena::plugin),
    ]
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_plugin_has_a_manifest_of_its_own() {
        let ids: Vec<String> = super::all().into_iter().map(|plugin| plugin.manifest.id).collect();
        assert_eq!(ids, ["damage-meter", "event-timers", "extended-options", "fishing", "minigames", "miniland-buffer", "mobbing", "pet-trainer", "team-arena"]);
    }
}
