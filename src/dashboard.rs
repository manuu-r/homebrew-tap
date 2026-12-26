//! A snapshot of local settings and the latest provider usage.

use crate::{
    config::{self, Config},
    fetch_enabled, now_seconds, Usage,
};

#[derive(Clone)]
pub struct DashboardSnapshot {
    pub generated_at: u64,
    pub config: Config,
    pub settings_error: Option<String>,
    pub usages: Vec<Usage>,
    pub quota_errors: Vec<String>,
}

impl DashboardSnapshot {
    /// Show the tray as soon as local settings load, before provider I/O.
    pub fn loading() -> Self {
        let (config, settings_error) = match config::load_or_create() {
            Ok(config) => (config, None),
            Err(error) => (Config::default(), Some(error)),
        };
        Self {
            generated_at: 0,
            config,
            settings_error,
            usages: Vec::new(),
            quota_errors: vec!["Refreshing agent usage".into()],
        }
    }

    pub fn collect() -> Self {
        let mut snapshot = Self::loading();
        (snapshot.usages, snapshot.quota_errors) = fetch_enabled(&snapshot.config.providers);
        snapshot.generated_at = now_seconds();
        snapshot
    }

    /// Check just after the first upcoming reset even on a long refresh interval.
    /// A provider may continue reporting an old reset for several reads.
    pub fn next_refresh_at(&self) -> u64 {
        let scheduled = self
            .generated_at
            .saturating_add(self.config.refresh_seconds.clamp(30, 3600));
        self.usages
            .iter()
            .flat_map(|usage| &usage.limits)
            .filter_map(|limit| limit.resets_at)
            .filter(|&reset| reset > self.generated_at)
            .map(|reset| reset.saturating_add(1))
            .min()
            .unwrap_or(scheduled)
            .min(scheduled)
    }

    /// Settings may change while a quota read is in flight.
    pub fn apply_config(&mut self, config: Config) {
        let enabled = |name: &str| match name {
            "Codex" => config.providers.codex,
            "Claude" => config.providers.claude,
            "Cursor" => config.providers.cursor,
            _ => false,
        };
        self.usages.retain(|usage| enabled(usage.name));
        self.quota_errors
            .retain(|error| error.split_once(':').is_none_or(|(name, _)| enabled(name)));
        self.config = config;
        self.settings_error = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refreshes_at_the_first_upcoming_reset_and_skips_past_ones() {
        let mut snapshot = DashboardSnapshot {
            generated_at: 100,
            config: Config::default(),
            settings_error: None,
            usages: vec![Usage {
                name: "Claude",
                limits: [None, Some(84), Some(132), Some(128), Some(900)]
                    .map(|resets_at| crate::Limit {
                        label: "weekly".into(),
                        used_percent: 63.0,
                        resets_at,
                    })
                    .to_vec(),
            }],
            quota_errors: vec![],
        };
        assert_eq!(snapshot.next_refresh_at(), 129);
        snapshot.generated_at = 129;
        assert_eq!(snapshot.next_refresh_at(), 133);
        snapshot.generated_at = 133;
        assert_eq!(snapshot.next_refresh_at(), 253);
        snapshot.config.refresh_seconds = 1;
        assert_eq!(snapshot.next_refresh_at(), 163);
    }

    #[test]
    fn changes_during_a_refresh_cannot_restore_disabled_data() {
        let mut snapshot = DashboardSnapshot {
            generated_at: 42,
            config: Config::default(),
            settings_error: None,
            usages: vec![Usage {
                name: "Codex",
                limits: Vec::new(),
            }],
            quota_errors: vec!["Claude: unavailable".into(), "Cursor: unavailable".into()],
        };
        let mut latest = Config::default();
        latest.providers.codex = false;
        latest.providers.claude = false;
        latest.refresh_seconds = 300;
        snapshot.apply_config(latest);
        assert_eq!(snapshot.generated_at, 42);
        assert!(snapshot.usages.is_empty());
        assert_eq!(snapshot.quota_errors, ["Cursor: unavailable"]);
        assert_eq!(snapshot.config.refresh_seconds, 300);
    }
}
