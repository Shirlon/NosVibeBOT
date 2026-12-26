//! The quest script steps of the game (`tutorial.dat` in `NSgtdData.NOS`), mapping
//! `(script_id, step_id)` pairs that trigger a client-side story dialog (`talk <dialog_id>`)
//! so `SkipDialogs` can close them automatically without waiting for manual clicks.
//!
//! ```text
//! script 12
//! 10  talk 6610
//! 20  quest 3000
//! 310 talk 6620
//! ```

use std::collections::HashMap;

/// Maps `(script_id, step_id)` to the `npctalk.dat` dialog ID for `talk` steps in `tutorial.dat`.
#[derive(Debug, Default)]
pub struct Scripts {
    talks: HashMap<(u32, u32), u32>,
}

impl Scripts {
    /// Parses the decoded rows of `tutorial.dat`.
    pub fn parse(rows: &[Vec<u8>]) -> Self {
        let mut talks = HashMap::new();
        let mut current_script: Option<u32> = None;
        for row in rows {
            let line = String::from_utf8_lossy(row);
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let tokens: Vec<&str> = trimmed.split_whitespace().collect();
            match tokens.as_slice() {
                ["script", id, ..] => {
                    current_script = id.parse::<u32>().ok();
                }
                [step, "talk", dialog, ..] => {
                    if let (Some(sid), Ok(step_id), Ok(dialog_id)) = (current_script, step.parse::<u32>(), dialog.parse::<u32>()) {
                        talks.insert((sid, step_id), dialog_id);
                    }
                }
                _ => {}
            }
        }
        Self { talks }
    }

    /// Returns the `npctalk.dat` dialog ID if `(script_id, step_id)` is a `talk` cutscene step.
    pub fn talk_dialog(&self, script_id: u32, step_id: u32) -> Option<u32> {
        self.talks.get(&(script_id, step_id)).copied()
    }

    pub fn len(&self) -> usize {
        self.talks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.talks.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_talk_steps_from_tutorial_dat() {
        let sample = "\
            # Act 2.1\n\
            script 12\n\
            10\ttalk 6610\n\
            20\tquest 3000\n\
            30\tq_complete 3000\n\
            310\ttalk 6620\n\
            script 13\n\
            10\ttalk 6650\n";
        let rows: Vec<Vec<u8>> = sample.lines().map(|l| l.as_bytes().to_vec()).collect();
        let scripts = Scripts::parse(&rows);
        assert_eq!(scripts.talk_dialog(12, 10), Some(6610));
        assert_eq!(scripts.talk_dialog(12, 20), None);
        assert_eq!(scripts.talk_dialog(12, 310), Some(6620));
        assert_eq!(scripts.talk_dialog(13, 10), Some(6650));
        assert_eq!(scripts.len(), 3);
    }
}
