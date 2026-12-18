#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nosvibebot_plugin_api::{
    Call, Character, Host, Plugin, Result, Stream, Value, async_trait, bail,
    game::{ClientStatus, packets::PacketDirection},
};
use serde::{Deserialize, Serialize};

const SEED_OF_POWER_VNUM: u32 = 1012;
const POTION_OF_SALVATION_VNUM: u32 = 1211;
const POTION_OF_LIFE_VNUM: u32 = 9540;

fn parse_revive_dialog(text: &str) -> Option<String> {
    let mut words = text.split_whitespace();
    let header = words.next()?;
    if !matches!(header, "dlgi" | "dlgi2" | "dlg" | "qnai" | "qna" | "qnamli" | "qnaml") {
        return None;
    }
    words.find(|w| w.starts_with("#revival^")).map(str::to_owned)
}

async fn check_revive_item(character: &Character) -> Result<bool> {
    let bags = character.inventory().await?;
    Ok(bags
        .iter()
        .flat_map(|b| b.items.iter())
        .any(|item| item.quantity > 0 && matches!(item.vnum, SEED_OF_POWER_VNUM | POTION_OF_SALVATION_VNUM | POTION_OF_LIFE_VNUM)))
}

pub fn plugin() -> impl Plugin {
    ExtendedOptionsPlugin { states: Arc::new(Mutex::new(HashMap::new())) }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    #[serde(default)]
    added: bool,
    #[serde(default)]
    auto_revive: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct RowSnapshot {
    client_id: String,
    character_name: String,
    phase: String,
    revives_count: u32,
    config: Config,
}

struct ExtendedOptionsPlugin {
    states: Arc<Mutex<HashMap<String, RowSnapshot>>>,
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

fn phase_for(cfg: &Config) -> String {
    if cfg.added && cfg.auto_revive { "Active (Auto revive)".into() } else { "Idle".into() }
}

impl ExtendedOptionsPlugin {
    fn build_overview(&self, host: &Host) -> Vec<RowSnapshot> {
        let map = self.states.lock().unwrap();
        let mut rows: Vec<RowSnapshot> = host
            .clients()
            .into_iter()
            .filter(|c| c.status == ClientStatus::Connected)
            .filter_map(|c| {
                let game = c.game?;
                let mut snap = map.get(&c.id).cloned().unwrap_or_else(|| RowSnapshot { phase: "Idle".into(), ..Default::default() });
                snap.client_id = c.id;
                snap.character_name = game.player.name;
                Some(snap)
            })
            .collect();
        rows.sort_by(|a, b| a.character_name.cmp(&b.character_name));
        rows
    }

    fn emit_overview(&self, host: &Host) {
        let _ = host.emit(self.build_overview(host));
    }

    fn update_row(&self, character: &Character, f: impl FnOnce(&mut RowSnapshot)) {
        let client_id = character.client_id().to_string();
        {
            let mut map = self.states.lock().unwrap();
            let entry = map.entry(client_id.clone()).or_default();
            entry.client_id = client_id;
            entry.character_name = character.name().to_string();
            f(entry);
        }
        self.emit_overview(character.host());
    }

    fn set_phase_if_changed(&self, character: &Character, next_phase: String) {
        let client_id = character.client_id();
        let changed = {
            let map = self.states.lock().unwrap();
            map.get(client_id).is_none_or(|r| r.phase != next_phase)
        };
        if changed {
            self.update_row(character, |r| r.phase = next_phase);
        }
    }
}

#[async_trait]
impl Plugin for ExtendedOptionsPlugin {
    async fn attach(&self, character: Character) -> Result<()> {
        let client_id = character.client_id().to_string();
        let cfg: Config = character.settings().unwrap_or_default();
        let initial_phase = phase_for(&cfg);
        self.update_row(&character, |r| {
            r.config = cfg;
            r.phase = initial_phase;
        });

        let mut packet_stream: Option<Stream<nosvibebot_plugin_api::PacketBatch>> = None;
        let mut pending_revive: Option<(String, Instant)> = None;
        let mut last_revive_sent = Instant::now() - Duration::from_secs(10);

        loop {
            if character.host().character(&client_id).is_none() {
                break;
            }

            let want_revive = {
                let map = self.states.lock().unwrap();
                map.get(&client_id).is_some_and(|r| r.config.added && r.config.auto_revive)
            };

            if want_revive && packet_stream.is_none() {
                if let Ok(stream) = character.packets() {
                    character.host().info(format!("[{}] auto-revive packet listener armed", character.name()));
                    packet_stream = Some(stream);
                    self.set_phase_if_changed(&character, "Active (Auto revive)".into());
                } else {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    continue;
                }
            } else if !want_revive {
                if packet_stream.is_some() {
                    packet_stream = None;
                    pending_revive = None;
                }
                self.set_phase_if_changed(&character, "Idle".into());
                tokio::time::sleep(Duration::from_millis(400)).await;
                continue;
            }

            if let Some(ref mut stream) = packet_stream {
                let wait_dur = match &pending_revive {
                    Some((_, due)) => due.saturating_duration_since(Instant::now()).max(Duration::from_millis(20)),
                    None => Duration::from_millis(300),
                };
                let wait = tokio::time::sleep(wait_dur);
                tokio::pin!(wait);
                tokio::select! {
                    batch = stream.next() => {
                        if let Some(batch) = batch {
                            for pkt in batch.packets {
                                if pkt.injected || pkt.direction != PacketDirection::Received {
                                    continue;
                                }
                                let text = pkt.text.trim();
                                if text.contains("revival") {
                                    character.host().info(format!("[{}] auto-revive saw packet: `{text}`", character.name()));
                                }
                                if let Some(cmd) = parse_revive_dialog(text)
                                    && pending_revive.is_none()
                                    && last_revive_sent.elapsed() >= Duration::from_secs(4)
                                {
                                    pending_revive = Some((cmd, Instant::now() + Duration::from_millis(1200)));
                                }
                            }
                        } else {
                            character.host().warn(format!("[{}] auto-revive packet stream ended — reconnecting", character.name()));
                            packet_stream = None;
                        }
                    }
                    () = &mut wait => {}
                }
            }

            if want_revive
                && let Some((cmd, due)) = pending_revive.as_ref()
                && Instant::now() >= *due
            {
                let cmd = cmd.clone();
                pending_revive = None;
                match check_revive_item(&character).await {
                    Ok(true) => {
                        if let Err(e) = character.send_packet(PacketDirection::Sent, &cmd).await {
                            character.host().warn(format!("[{}] auto-revive send `{cmd}` failed: {e}", character.name()));
                        } else {
                            last_revive_sent = Instant::now();
                            character.host().info(format!("[{}] auto-revive sent `{cmd}`", character.name()));
                            self.update_row(&character, |r| {
                                r.revives_count += 1;
                                r.phase = "Auto-revived".into();
                            });
                        }
                    }
                    Ok(false) => {
                        character.host().warn(format!(
                            "[{}] auto-revive skipped: no Seed of Power (1012), Potion of Salvation (1211), or Potion of Life (9540)",
                            character.name()
                        ));
                        self.set_phase_if_changed(&character, "Missing revive item".into());
                    }
                    Err(e) => {
                        character.host().warn(format!("[{}] auto-revive inventory check failed: {e}", character.name()));
                    }
                }
            }
        }

        Ok(())
    }

    async fn call(&self, call: Call) -> Result<Value> {
        match call.method.as_str() {
            "overview" => Ok(serde_json::to_value(self.build_overview(&call.host))?),
            "add_character" => {
                let character = resolve_character(&call)?;
                let mut cfg: Config = character.settings().unwrap_or_default();
                cfg.added = true;
                character.save_settings(&cfg)?;
                let phase = phase_for(&cfg);
                self.update_row(&character, |r| {
                    r.config = cfg;
                    r.phase = phase;
                });
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "remove_character" => {
                let character = resolve_character(&call)?;
                let mut cfg: Config = character.settings().unwrap_or_default();
                cfg.added = false;
                cfg.auto_revive = false;
                character.save_settings(&cfg)?;
                self.update_row(&character, |r| {
                    r.config = cfg;
                    r.phase = "Idle".into();
                });
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            "set_config" => {
                let character = resolve_character(&call)?;
                let mut cfg: Config = serde_json::from_value(call.params.get("config").cloned().unwrap_or_else(|| call.params.clone()))?;
                cfg.added = true;
                character.save_settings(&cfg)?;
                let phase = phase_for(&cfg);
                self.update_row(&character, |r| {
                    r.config = cfg;
                    r.phase = phase;
                });
                Ok(serde_json::to_value(self.build_overview(&call.host))?)
            }
            other => bail!("extended-options has no method `{other}`"),
        }
    }
}

#[cfg(test)]
mod tests {
    use nosvibebot_plugin_api::{
        json,
        testkit::{FakeHost, client},
    };

    use super::*;

    #[test]
    fn parses_revive_commands_from_dialog_packets() {
        assert_eq!(parse_revive_dialog("dlgi #revival^0 #revival^1 123 0 0"), Some("#revival^0".into()));
        assert_eq!(parse_revive_dialog("qnai #revival^2 42 0"), Some("#revival^2".into()));
        assert_eq!(parse_revive_dialog("dlgi #rstart^1 rstart 0"), None);
        assert_eq!(parse_revive_dialog("say 1 7 0 #revival^0"), None);
    }

    #[tokio::test]
    async fn adds_toggles_and_removes_a_character() {
        let fake = FakeHost::new();
        fake.add_client(client("c1", 7, "Archer"));
        let host = fake.host();
        let plugin = ExtendedOptionsPlugin { states: Arc::new(Mutex::new(HashMap::new())) };

        let added = plugin
            .call(Call { host: host.clone(), character: None, method: "add_character".into(), params: json!({ "clientId": "c1" }) })
            .await
            .unwrap();
        assert_eq!(added[0]["config"]["added"], true);
        assert_eq!(added[0]["config"]["autoRevive"], false);

        let enabled = plugin
            .call(Call {
                host: host.clone(),
                character: None,
                method: "set_config".into(),
                params: json!({ "clientId": "c1", "config": { "added": true, "autoRevive": true } }),
            })
            .await
            .unwrap();
        assert_eq!(enabled[0]["config"]["autoRevive"], true);
        assert_eq!(enabled[0]["phase"], "Active (Auto revive)");

        let removed = plugin
            .call(Call { host: host.clone(), character: None, method: "remove_character".into(), params: json!({ "clientId": "c1" }) })
            .await
            .unwrap();
        assert_eq!(removed[0]["config"]["added"], false);
        assert_eq!(removed[0]["config"]["autoRevive"], false);
    }
}
