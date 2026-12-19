use crate::model::Rgb;
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const DEFAULT_CONFIG: &str = include_str!("../config/default.toml");

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub device: DeviceCfg,
    pub brightness: Brightness,
    pub lighting: Lighting,
    pub colors: Colors,
    #[serde(default, rename = "slot")]
    pub slots: Vec<SlotCfg>,
    pub sources: Sources,
    pub actions: Actions,
    pub telemetry: Telemetry,
    #[serde(default)]
    pub gate: GateCfg,
    /// Labels the owner has made stricter for their own devices.
    #[serde(default)]
    pub stricter: Vec<Stricter>,
    #[serde(default)]
    pub update: UpdateCfg,
    /// Install trusted adapter helpers for attached devices, without elevation.
    #[serde(default)]
    pub tools: ToolsCfg,
    /// Readings to keep an eye on. When one crosses its line, it shows up on
    /// a spare key the same way an agent that needs you does.
    #[serde(default)]
    pub watch: Vec<Watch>,
    /// "When this, set that." The owner's standing instructions.
    #[serde(default)]
    pub rule: Vec<Rule>,
    /// Optional mapping of separate hardware status indicators (0-5) to live states.
    #[serde(default)]
    pub status_leds: StatusLedsCfg,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StatusLedsCfg {
    pub running: Option<u8>,
    pub needs_you: Option<u8>,
    pub waiting: Option<u8>,
    pub alert: Option<u8>,
    /// Live microphone "on-air" indicator (presence only).
    pub mic: Option<u8>,
    /// More urgent sessions waiting than fit on the configured slots.
    pub overflow: Option<u8>,
}

/// One standing instruction: set an ability to a value at a time of day,
/// for as long as an agent is in some state, or while a microphone is live.
/// A rule goes through the gatekeeper like any other change, and can never make a gated one.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// A time of day, as "20:00". The change is made once, when the clock gets there.
    #[serde(default)]
    pub at: Option<String>,
    /// An agent state. The change is made when any session enters it, and
    /// put back when none is in it any more.
    #[serde(default, rename = "while")]
    pub during: Option<crate::model::AgentState>,
    /// True to apply while any audio input (microphone) is live, and put back afterwards.
    #[serde(default)]
    pub while_mic: bool,
    pub device: String,
    pub capability: String,
    pub value: toml::Value,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Watch {
    pub device: String,
    pub capability: String,
    /// Raise it when the reading is below this number.
    #[serde(default)]
    pub below: Option<f64>,
    /// Or when the reading is exactly this.
    #[serde(default)]
    pub equals: Option<toml::Value>,
    /// What to call it on the key. Defaults to the device and the reading.
    #[serde(default)]
    pub say: Option<String>,
    /// Optional colour for this watch on the alert key (defaults to `[colors] alert`).
    #[serde(default)]
    pub color: Option<Rgb>,
    #[serde(default = "five_minutes")]
    pub every_secs: u64,
}

fn five_minutes() -> u64 {
    300
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ToolsCfg {
    pub auto_install: bool,
}

impl Default for ToolsCfg {
    fn default() -> Self {
        Self { auto_install: true }
    }
}

/// Whether the catalog keeps itself current. The program never updates itself.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct UpdateCfg {
    /// Fetch new and corrected cards from the project while the daemon runs.
    pub catalog: bool,
    pub every_hours: u64,
}

impl Default for UpdateCfg {
    fn default() -> UpdateCfg {
        UpdateCfg { catalog: false, every_hours: 24 }
    }
}

/// How changes proposed by an agent are held and approved.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GateCfg {
    /// How long a guarded change waits to be kept before it goes back.
    pub hold_secs: u64,
    /// How long a gated change waits for approval before it is dropped.
    pub approve_secs: u64,
    /// A key that lights up when an answer is wanted. Pressing it means yes.
    pub key: Option<u8>,
    /// An optional second key that lights up red when an answer is wanted.
    /// Pressing it says no (reverts a guarded change or declines a gated one).
    pub decline_key: Option<u8>,
}

impl Default for GateCfg {
    fn default() -> GateCfg {
        GateCfg { hold_secs: 10, approve_secs: 60, key: None, decline_key: None }
    }
}

/// "Treat this ability of this device as at least this risky." It can only
/// raise a label: the gatekeeper takes the strictest of everything it is told.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stricter {
    pub device: String,
    pub capability: String,
    pub risk: crate::catalog::Risk,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceCfg {
    pub backend: Backend,
    /// A device card to use, as `vendor/model`. Empty means the first
    /// attached keyboard the catalog describes.
    pub card: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Backend {
    Auto,
    Dry,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Brightness {
    pub day: f32,
    pub night: f32,
    pub night_start: u32,
    pub night_end: u32,
    /// Minutes over which brightness (and `base_night`) ramps at dusk/dawn. 0 = instant.
    #[serde(default = "default_ramp_mins")]
    pub ramp_mins: u32,
}

fn default_ramp_mins() -> u32 {
    30
}

impl Brightness {
    /// 0.0 during full day, 1.0 during full night, ramping smoothly over `ramp_mins`
    /// around `night_start` (dusk) and `night_end` (dawn).
    pub fn night_weight(&self, hour: u32, minute: u32) -> f32 {
        let now = (hour % 24) * 60 + (minute % 60);
        let start = (self.night_start % 24) * 60;
        let end = (self.night_end % 24) * 60;
        if start == end {
            return 0.0;
        }
        let in_night = if start < end { now >= start && now < end } else { now >= start || now < end };
        let ramp = self.ramp_mins.min(180);
        if ramp == 0 {
            return if in_night { 1.0 } else { 0.0 };
        }
        // Signed minutes since boundary, wrapped modulo 1440 into [-720, 720).
        let since = |boundary: u32| -> i32 {
            let mut d = now as i32 - boundary as i32;
            while d >= 720 { d -= 1440; }
            while d < -720 { d += 1440; }
            d
        };
        let d_start = since(start);
        let d_end = since(end);
        let r = ramp as i32;
        if d_start >= 0 && d_start < r {
            (d_start as f32) / (r as f32)
        } else if d_end >= 0 && d_end < r {
            1.0 - (d_end as f32) / (r as f32)
        } else if in_night {
            1.0
        } else {
            0.0
        }
    }

    pub fn at_time(&self, hour: u32, minute: u32) -> f32 {
        let w = self.night_weight(hour, minute);
        self.day + (self.night - self.day) * w
    }

    #[cfg(test)]
    pub fn at_hour(&self, hour: u32) -> f32 {
        self.at_time(hour, 0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IdleMode {
    Release,
    Hold,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AmbientMode {
    #[default]
    Static,
    Horizon,
}

/// Optional composable lighting effects layered beneath active slots and gate keys.
/// Signal (agent states, alerts, and gate approvals) always paints on top.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct EffectsCfg {
    /// Background surface: "static" (flat base) or "horizon" (circadian gradient + subtle agent fleet tide).
    pub ambient: AmbientMode,
    /// Optional top-edge horizon tint during day (defaults to a subtle cool indigo lift).
    pub horizon_day: Option<Rgb>,
    /// Optional top-edge horizon tint at night (defaults to a subtle warm ember lift).
    pub horizon_night: Option<Rgb>,
    /// Optional horizontal fleet-tide highlight colour when agents are running.
    pub tide_color: Option<Rgb>,
    /// Soften ambient wave motion while actively typing, easing back in when hands pause.
    pub quiet_while_typing: bool,
    /// Optional subtle top-row "on-air" glow while any microphone is live.
    pub mic_rim: Option<Rgb>,
    /// On layers > 0, weight key brightness by your own aggregate per-layer telemetry counts.
    pub layer_heatmap: bool,
    /// Subtle reactive afterglow on recently pressed physical keys.
    pub key_trail: bool,
    /// Optional key-trail accent colour (defaults to a calm day/night-matched tint).
    pub trail_color: Option<Rgb>,
    /// How long each key's reactive trail fades out in milliseconds (default 420).
    pub trail_ms: u64,
}

impl Default for EffectsCfg {
    fn default() -> Self {
        Self {
            ambient: AmbientMode::Static,
            horizon_day: None,
            horizon_night: None,
            tide_color: None,
            quiet_while_typing: true,
            mic_rim: None,
            layer_heatmap: false,
            key_trail: false,
            trail_color: None,
            trail_ms: 420,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lighting {
    pub idle: IdleMode,
    pub base: Rgb,
    /// Optional warmer base tint used during night hours (ramps smoothly with dusk/dawn).
    #[serde(default)]
    pub base_night: Option<Rgb>,
    pub empty_slot: Rgb,
    pub done_hold_secs: u64,
    pub failed_hold_secs: u64,
    /// When false (default), fixed utility slots do not prevent `idle = "release"`
    /// from handing lighting back to firmware while no sessions are active.
    #[serde(default)]
    pub fixed_holds_idle: bool,
    /// Action-queue mode: promote finished (`done`) sessions onto pressable slots
    /// ahead of still-running sessions (`needs-you > failed > done > running`).
    #[serde(default)]
    pub promote_done: bool,
    /// Optional base tint per keyboard layer number (e.g. "1" = "#081424").
    #[serde(default)]
    pub layers: std::collections::BTreeMap<String, Rgb>,
    /// Composable ambient, mic-rim, smart-layer, and key-trail effects.
    #[serde(default)]
    pub effects: EffectsCfg,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Colors {
    pub running: Rgb,
    pub needs_you: Rgb,
    pub done: Rgb,
    pub failed: Rgb,
    /// Colour for device-watch alerts (e.g. low battery), distinct from agent states.
    #[serde(default = "default_alert_color")]
    pub alert: Rgb,
    /// Press confirmation flash colour (slightly cool white avoids pink cast on RGB LEDs).
    #[serde(default = "default_flash_color")]
    pub flash: Rgb,
}

fn default_alert_color() -> Rgb {
    Rgb::new(0xc0, 0x40, 0xff)
}

fn default_flash_color() -> Rgb {
    Rgb::new(0xb8, 0xee, 0xff)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SlotKind {
    /// Shows one agent session; the engine decides which.
    Agent,
    /// Always shows `color` and runs `command` when pressed.
    Fixed,
    /// Shows device-watch alerts so they never crowd out agent slots.
    Alert,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotCfg {
    pub key: u8,
    pub kind: SlotKind,
    #[serde(default)]
    pub pressable: bool,
    #[serde(default)]
    pub color: Option<Rgb>,
    #[serde(default)]
    pub command: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sources {
    pub opencode: OpencodeCfg,
    pub socket: SocketCfg,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpencodeCfg {
    pub enabled: bool,
    pub roots_only: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SocketCfg {
    pub enabled: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Actions {
    pub agent_press: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Telemetry {
    pub enabled: bool,
}

impl Config {
    /// A config file only has to say what differs from the built-in
    /// settings: it is laid over them, table by table.
    pub fn parse(text: &str) -> Result<Config> {
        Self::parse_with_base(text, None)
    }

    /// Parse a config file and resolve any modular `include = [...]` files or
    /// directories relative to `base_dir`. Included fragments compose cleanly:
    /// tables merge key-by-key, list sections (`[[slot]]`, `[[watch]]`,
    /// `[[rule]]`, `[[stricter]]`) append in order, and the including file
    /// always wins on scalar overrides.
    pub fn parse_with_base(text: &str, base_dir: Option<&Path>) -> Result<Config> {
        fn lay(under: &mut toml::Value, over: toml::Value, append_arrays: bool) {
            match (under, over) {
                (toml::Value::Table(under), toml::Value::Table(over)) => {
                    for (key, value) in over {
                        match under.get_mut(&key) {
                            Some(slot) => lay(slot, value, append_arrays),
                            None => {
                                under.insert(key, value);
                            }
                        }
                    }
                }
                (toml::Value::Array(under), toml::Value::Array(over)) if append_arrays => {
                    under.extend(over);
                }
                (slot, value) => *slot = value,
            }
        }

        fn load_value(
            text: &str,
            base_dir: Option<&Path>,
            depth: usize,
            seen: &mut std::collections::HashSet<PathBuf>,
        ) -> Result<toml::Value> {
            if depth > 8 {
                bail!("config `include` nesting is too deep (maximum 8 levels)");
            }
            let mut value: toml::Value = toml::from_str(text)?;
            let includes = match value.as_table_mut().and_then(|t| t.remove("include")) {
                None => Vec::new(),
                Some(toml::Value::Array(items)) => items
                    .into_iter()
                    .map(|v| match v {
                        toml::Value::String(s) => Ok(s),
                        _ => bail!("every entry in `include` must be a file or directory path string"),
                    })
                    .collect::<Result<Vec<_>>>()?,
                Some(_) => bail!("`include` must be a list of file or directory paths"),
            };
            if includes.is_empty() {
                return Ok(value);
            }
            let mut composed = toml::Value::Table(toml::map::Map::new());
            for entry in includes {
                let raw = PathBuf::from(&entry);
                let target = if raw.is_absolute() {
                    raw
                } else {
                    let Some(dir) = base_dir else {
                        bail!("relative `include` ({entry:?}) needs a config file path on disk");
                    };
                    dir.join(raw)
                };
                let files: Vec<PathBuf> = if target.is_dir() {
                    let mut entries = std::fs::read_dir(&target)
                        .with_context(|| format!("reading include directory {}", target.display()))?
                        .filter_map(|e| e.ok().map(|e| e.path()))
                        .filter(|p| p.is_file() && p.extension().is_some_and(|ext| ext == "toml"))
                        .collect::<Vec<_>>();
                    entries.sort();
                    entries
                } else {
                    vec![target]
                };
                for file in files {
                    let canonical = file
                        .canonicalize()
                        .with_context(|| format!("reading included config {}", file.display()))?;
                    if !seen.insert(canonical.clone()) {
                        bail!("circular or duplicate config include: {}", file.display());
                    }
                    let child_text = std::fs::read_to_string(&canonical)
                        .with_context(|| format!("reading included config {}", file.display()))?;
                    let child = load_value(&child_text, canonical.parent(), depth + 1, seen)
                        .with_context(|| format!("in {}", file.display()))?;
                    lay(&mut composed, child, true);
                }
            }
            lay(&mut composed, value, true);
            Ok(composed)
        }

        let mut merged: toml::Value = toml::from_str(DEFAULT_CONFIG)?;
        let mut seen = std::collections::HashSet::new();
        let user = load_value(text, base_dir, 0, &mut seen)?;
        lay(&mut merged, user, false);
        let cfg: Config = merged.try_into()?;
        if cfg.brightness.night_start >= 24 || cfg.brightness.night_end >= 24 {
            bail!("brightness.night_start and night_end must be hours from 0 to 23");
        }
        if cfg.brightness.ramp_mins > 180 {
            bail!("brightness.ramp_mins must be at most 180 minutes");
        }
        if cfg.lighting.effects.trail_ms > 5000 {
            bail!("lighting.effects.trail_ms must be at most 5000 milliseconds");
        }
        for rule in &cfg.rule {
            let timed = rule.at.as_deref().map(|at| {
                let mut parts = at.split(':');
                let (h, m) = (parts.next(), parts.next());
                at.len() == 5
                    && at.as_bytes()[2] == b':'
                    && parts.next().is_none()
                    && h.and_then(|s| s.parse::<u8>().ok()).is_some_and(|h| h < 24)
                    && m.and_then(|s| s.parse::<u8>().ok()).is_some_and(|m| m < 60)
            });
            let triggers = usize::from(rule.at.is_some()) + usize::from(rule.during.is_some()) + usize::from(rule.while_mic);
            if triggers != 1 {
                bail!("a rule needs exactly one of `at`, `while`, or `while_mic = true`");
            }
            if timed == Some(false) {
                bail!("a rule's time is written like \"20:00\" (00:00 to 23:59)");
            }
        }
        for layer in cfg.lighting.layers.keys() {
            if layer.parse::<u8>().is_err() {
                bail!("lighting.layers key {layer:?} must be a layer number");
            }
        }
        if let (Some(yes), Some(no)) = (cfg.gate.key, cfg.gate.decline_key) {
            if yes == no {
                bail!("gate.key and gate.decline_key cannot be the same key ({yes})");
            }
        }
        let mut status_seen = std::collections::HashSet::new();
        for index in [
            cfg.status_leds.running,
            cfg.status_leds.needs_you,
            cfg.status_leds.waiting,
            cfg.status_leds.alert,
            cfg.status_leds.mic,
            cfg.status_leds.overflow,
        ]
        .into_iter()
        .flatten()
        {
            if index >= 6 {
                bail!("status_leds indicator index must be 0 to 5, got {index}");
            }
            if !status_seen.insert(index) {
                bail!("status_leds indicator {index} is assigned more than once");
            }
        }
        let mut seen = std::collections::HashSet::new();
        for slot in &cfg.slots {
            if !seen.insert(slot.key) {
                bail!("key {} is used by more than one slot", slot.key);
            }
            if cfg.gate.key == Some(slot.key) || cfg.gate.decline_key == Some(slot.key) {
                bail!("key {} cannot be both a slot and a gate answer key", slot.key);
            }
            if slot.kind == SlotKind::Fixed && slot.color.is_none() {
                bail!("fixed slot on key {} needs a color", slot.key);
            }
        }
        Ok(cfg)
    }

    /// An explicit path must exist; otherwise the user file is used if present
    /// and the built-in defaults if not.
    pub fn load(explicit: Option<&Path>) -> Result<(Config, String)> {
        if let Some(path) = explicit {
            let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
            return Ok((
                Config::parse_with_base(&text, path.parent()).with_context(|| format!("in {}", path.display()))?,
                path.display().to_string(),
            ));
        }
        let user = config_dir().join("config.toml");
        if user.exists() {
            let text = std::fs::read_to_string(&user).with_context(|| format!("reading {}", user.display()))?;
            return Ok((
                Config::parse_with_base(&text, user.parent()).with_context(|| format!("in {}", user.display()))?,
                user.display().to_string(),
            ));
        }
        Ok((Config::parse(DEFAULT_CONFIG)?, "built-in defaults".to_string()))
    }
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    match std::env::var_os(var) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home().join(fallback),
    }
}

pub fn config_dir() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join("hardpoint")
}

pub fn state_dir() -> PathBuf {
    xdg("XDG_STATE_HOME", ".local/state").join("hardpoint")
}

pub fn data_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share").join("hardpoint")
}

pub fn socket_path() -> PathBuf {
    match std::env::var_os("HARDPOINT_SOCKET") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => state_dir().join("hardpoint.sock"),
    }
}

/// Where OpenCode's background service publishes its URL and password.
pub fn opencode_service_file() -> PathBuf {
    xdg("XDG_STATE_HOME", ".local/state").join("opencode").join("service.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../examples/moonlander.toml");

    #[test]
    fn a_rule_has_a_time_or_a_state() {
        let rule = |when: &str| format!("[[rule]]\n{when}\ndevice = \"a/b\"\ncapability = \"light.global\"\nvalue = \"#402000\"\n");
        assert!(Config::parse(&rule("at = \"20:00\"")).is_ok());
        assert_eq!(Config::parse(&rule("while = \"needs-you\"")).unwrap().rule[0].during, Some(crate::model::AgentState::NeedsYou));
        assert!(Config::parse(&rule("while_mic = true")).unwrap().rule[0].while_mic);
        assert!(Config::parse(&rule("at = \"8pm\"")).is_err());
        assert!(Config::parse(&rule("")).is_err(), "a rule with no trigger never fires, so it is an error");
        assert!(Config::parse(&rule("at = \"20:00\"\nwhile = \"running\"")).is_err());
        assert!(Config::parse(&rule("while_mic = true\nwhile = \"running\"")).is_err());
    }

    #[test]
    fn a_config_file_only_has_to_say_what_differs() {
        let cfg = Config::parse("[update]\ncatalog = true\n").unwrap();
        assert!(cfg.update.catalog);
        assert_eq!(cfg.update.every_hours, 24, "what it does not mention keeps the built-in setting");
        assert_eq!(cfg.gate.hold_secs, 10);
        assert!(cfg.tools.auto_install);
        assert!(!Config::parse("[tools]\nauto_install = false\n").unwrap().tools.auto_install);
        assert!(Config::parse("[tools]\ncommand = 'sh installer'\n").is_err());
        assert!(Config::parse("[update]\nnonsense = 1\n").is_err(), "an unknown setting is still an error");
    }

    #[test]
    fn built_in_defaults_name_no_device_and_no_keys() {
        let cfg = Config::parse(DEFAULT_CONFIG).unwrap();
        assert_eq!(cfg.device.backend, Backend::Auto);
        assert!(cfg.device.card.is_empty());
        assert!(cfg.slots.is_empty());
        assert!(cfg.actions.agent_press.is_empty());
        assert!(!cfg.telemetry.enabled);
    }

    #[test]
    fn the_example_config_parses() {
        let cfg = Config::parse(EXAMPLE).unwrap();
        assert_eq!(cfg.slots.len(), 6);
        assert_eq!(cfg.slots.iter().filter(|s| s.pressable).count(), 2);
    }

    #[test]
    fn night_window_can_wrap_midnight() {
        let b = Brightness { day: 0.8, night: 0.3, night_start: 21, night_end: 7, ramp_mins: 0 };
        assert_eq!(b.at_hour(22), 0.3);
        assert_eq!(b.at_hour(3), 0.3);
        assert_eq!(b.at_hour(7), 0.8);
        assert_eq!(b.at_hour(14), 0.8);
        // Smooth dusk/dawn ramp interpolates linearly over ramp_mins.
        let r = Brightness { day: 1.0, night: 0.6, night_start: 21, night_end: 7, ramp_mins: 30 };
        assert!((r.at_time(21, 0) - 1.0).abs() < 0.001);
        assert!((r.at_time(21, 15) - 0.8).abs() < 0.001);
        assert!((r.at_time(21, 30) - 0.6).abs() < 0.001);
        assert!((r.at_time(7, 15) - 0.8).abs() < 0.001);
        assert!((r.at_time(7, 30) - 1.0).abs() < 0.001);
        assert!(Config::parse("[brightness]\nnight_start = 24\n").is_err());
        assert!(Config::parse("[[rule]]\nat = \"24:00\"\ndevice = \"a/b\"\ncapability = \"light.global\"\nvalue = \"#101010\"\n").is_err());
        assert!(Config::parse("[[rule]]\nat = \"12:60\"\ndevice = \"a/b\"\ncapability = \"light.global\"\nvalue = \"#101010\"\n").is_err());
    }

    #[test]
    fn rejects_duplicate_slots_and_unknown_fields() {
        let dup = EXAMPLE.replace("key = 50", "key = 36");
        assert!(Config::parse(&dup).is_err());
        let unknown = DEFAULT_CONFIG.replace("[telemetry]", "[telemetry]\nbogus = 1");
        assert!(Config::parse(&unknown).is_err());
        assert!(Config::parse("[gate]\nkey = 32\ndecline_key = 32\n").is_err());
        assert!(Config::parse("[gate]\nkey = 32\n[[slot]]\nkey = 32\nkind = \"alert\"\n").is_err());
        assert!(Config::parse("[status_leds]\nrunning = 6\n").is_err());
        assert!(Config::parse("[status_leds]\nrunning = 0\nalert = 0\n").is_err());
        assert!(Config::parse("[lighting.layers]\nnotanumber = \"#101010\"\n").is_err());
        let ok = Config::parse("[gate]\nkey = 32\ndecline_key = 70\n[status_leds]\nrunning = 0\nwaiting = 2\n[lighting.layers]\n\"1\" = \"#081424\"\n[[slot]]\nkey = 6\nkind = \"alert\"\npressable = true\n").unwrap();
        assert_eq!(ok.gate.decline_key, Some(70));
        assert_eq!(ok.status_leds.waiting, Some(2));
        assert_eq!(ok.slots[0].kind, SlotKind::Alert);
    }

    #[test]
    fn lighting_effects_parse_and_validate() {
        let def = Config::parse("").unwrap();
        assert_eq!(def.lighting.effects.ambient, AmbientMode::Static);
        assert!(def.lighting.effects.quiet_while_typing);
        assert!(!def.lighting.effects.layer_heatmap);
        assert!(!def.lighting.effects.key_trail);
        assert_eq!(def.lighting.effects.trail_ms, 420);

        let custom = Config::parse(
            "[lighting.effects]\nambient = \"horizon\"\nmic_rim = \"#5a1028\"\nlayer_heatmap = true\nkey_trail = true\ntrail_ms = 350\n",
        )
        .unwrap();
        assert_eq!(custom.lighting.effects.ambient, AmbientMode::Horizon);
        assert_eq!(custom.lighting.effects.mic_rim, Some(Rgb::new(0x5a, 0x10, 0x28)));
        assert!(custom.lighting.effects.layer_heatmap);
        assert!(custom.lighting.effects.key_trail);
        assert_eq!(custom.lighting.effects.trail_ms, 350);

        assert!(Config::parse("[lighting.effects]\ntrail_ms = 9000\n").is_err());
    }

    #[test]
    fn modular_includes_compose_tables_and_lists() {
        let dir = std::env::temp_dir().join(format!("hardpoint-cfg-test-{}", std::process::id()));
        let conf_d = dir.join("conf.d");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&conf_d).unwrap();
        std::fs::write(
            conf_d.join("10-slots.toml"),
            "[[slot]]\nkey = 36\nkind = \"agent\"\npressable = true\n",
        )
        .unwrap();
        std::fs::write(
            conf_d.join("20-effects.toml"),
            "[lighting]\npromote_done = true\n[lighting.effects]\nambient = \"horizon\"\nkey_trail = true\n[[slot]]\nkey = 6\nkind = \"alert\"\npressable = true\n",
        )
        .unwrap();
        let main_path = dir.join("config.toml");
        std::fs::write(
            &main_path,
            "include = [\"conf.d\"]\n[lighting.effects]\nkey_trail = false\n",
        )
        .unwrap();
        let (cfg, _) = Config::load(Some(&main_path)).unwrap();
        assert_eq!(cfg.slots.len(), 2, "slots append across included fragments");
        assert!(cfg.lighting.promote_done);
        assert_eq!(cfg.lighting.effects.ambient, AmbientMode::Horizon);
        assert!(!cfg.lighting.effects.key_trail, "root config overrides included scalar");

        // Circular include is rejected cleanly.
        let cyc_a = dir.join("a.toml");
        let cyc_b = dir.join("b.toml");
        std::fs::write(&cyc_a, "include = [\"b.toml\"]\n").unwrap();
        std::fs::write(&cyc_b, "include = [\"a.toml\"]\n").unwrap();
        assert!(Config::load(Some(&cyc_a)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
