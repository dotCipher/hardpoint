//! The engine turns what sources report into a frame of key colours, and
//! key presses into actions. It has no I/O, so it is tested directly.

use crate::board::Board;
use crate::config::{AmbientMode, Config, IdleMode, SlotKind};
use crate::model::{AgentState, AgentUpdate, Rgb};
use serde_json::json;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct Session {
    pub source: String,
    pub id: String,
    pub state: AgentState,
    pub title: Option<String>,
    pub detail: Option<String>,
    pub directory: Option<String>,
    pub color: Option<Rgb>,
    pub changed: Instant,
}

impl Session {
    /// Device-watch alerts come from Hardpoint itself, not an agent harness.
    pub fn is_alert(&self) -> bool {
        self.source == "hardpoint"
    }

    /// Priority when slots are scarce. An agent waiting on a decision always
    /// outranks a device-watch alert, so a low battery never evicts an urgent
    /// agent prompt. When `promote_done` is enabled, finished sessions outrank
    /// still-running ones so anything ready for review slides onto pressable keys.
    pub fn priority(&self, promote_done: bool) -> u8 {
        if self.is_alert() {
            return if self.state == AgentState::Idle { 0 } else { 3 };
        }
        match self.state {
            AgentState::NeedsYou => 6,
            AgentState::Failed => 5,
            AgentState::Done if promote_done => 4,
            AgentState::Running => 2,
            AgentState::Done => 1,
            AgentState::Idle => 0,
        }
    }
}

/// Something the caller should run because a slot was pressed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Action {
    pub command: String,
    pub env: Vec<(String, String)>,
}

pub struct Engine {
    cfg: Config,
    board: Board,
    sessions: Vec<Session>,
    /// For each configured slot, the (source, session) it currently shows.
    assigned: Vec<Option<(String, String)>>,
    /// The slot key that was just pressed, so it can flash in reply.
    pressed: Option<(u8, Instant)>,
    /// Last physical key press instant (for `quiet_while_typing`).
    last_key_at: Option<Instant>,
    /// Most recent physical press time per LED index (for `key_trail`).
    key_trails: Vec<Option<Instant>>,
    /// Aggregate per-layer press counts (`[layer][key_index]`) for `layer_heatmap`.
    layer_counts: Vec<Vec<u64>>,
    /// Board grid bounds `(min_x, max_x, min_y, max_y)` for spatial effects.
    bounds: (u8, u8, u8, u8),
    started: Instant,
}

/// How long a pressed slot flashes to confirm the press was received.
const PRESS_FLASH: Duration = Duration::from_millis(350);
/// Ignore repeat presses on the same slot within this window (e.g. holding a key).
const PRESS_COOLDOWN: Duration = Duration::from_millis(500);

impl Engine {
    pub fn new(cfg: Config, board: Board) -> Engine {
        let assigned = vec![None; cfg.slots.len()];
        let led_count = board.led_count();
        let min_x = board.keys.iter().map(|k| k.x).min().unwrap_or(0);
        let max_x = board.keys.iter().map(|k| k.x).max().unwrap_or(1);
        let min_y = board.keys.iter().map(|k| k.y).min().unwrap_or(0);
        let max_y = board.keys.iter().map(|k| k.y).max().unwrap_or(1);
        Engine {
            cfg,
            board,
            sessions: Vec::new(),
            assigned,
            pressed: None,
            last_key_at: None,
            key_trails: vec![None; led_count],
            layer_counts: Vec::new(),
            bounds: (min_x, max_x, min_y, max_y),
            started: Instant::now(),
        }
    }

    /// Seed aggregate per-layer press counts from saved telemetry files so
    /// `layer_heatmap = true` works immediately on startup.
    pub fn set_layer_counts(&mut self, counts: Vec<Vec<u64>>) {
        self.layer_counts = counts;
    }

    /// Replace configuration atomically (for live `hardpoint reload`) while
    /// keeping all active sessions and telemetry layer counts intact.
    pub fn reconfigure(&mut self, cfg: Config) {
        let mut preserved: Vec<Option<(String, String)>> = vec![None; cfg.slots.len()];
        for (new_i, new_slot) in cfg.slots.iter().enumerate() {
            if let Some(old_i) = self.cfg.slots.iter().position(|s| s.key == new_slot.key && s.kind == new_slot.kind) {
                preserved[new_i] = self.assigned.get(old_i).cloned().flatten();
            }
        }
        self.cfg = cfg;
        self.assigned = preserved;
        self.reassign();
    }

    /// Hot-attach an addressable keyboard surface to a previously headless engine.
    pub fn attach_board(&mut self, board: Board) {
        let led_count = board.led_count();
        let min_x = board.keys.iter().map(|k| k.x).min().unwrap_or(0);
        let max_x = board.keys.iter().map(|k| k.x).max().unwrap_or(1);
        let min_y = board.keys.iter().map(|k| k.y).min().unwrap_or(0);
        let max_y = board.keys.iter().map(|k| k.y).max().unwrap_or(1);
        self.board = board;
        self.key_trails = vec![None; led_count];
        self.bounds = (min_x, max_x, min_y, max_y);
        self.reassign();
    }

    /// Record a physical key press for reactive effects (`quiet_while_typing`,
    /// `key_trail`, and live `layer_heatmap` updates). Keeps only the latest
    /// timestamp per LED and aggregate counts — never text or sequence order.
    pub fn note_key_down(&mut self, row: u8, col: u8, layer: u8, now: Instant) {
        self.last_key_at = Some(now);
        let Some(key) = self.board.by_matrix(row, col) else { return };
        if let Some(slot) = self.key_trails.get_mut(key.led as usize) {
            *slot = Some(now);
        }
        if layer > 0 {
            let l = layer as usize;
            if self.layer_counts.len() <= l {
                self.layer_counts.resize(l + 1, vec![0; self.board.keys.len()]);
            }
            if let Some(c) = self.layer_counts[l].get_mut(key.index as usize) {
                *c += 1;
            }
        }
    }

    fn running_count(&self) -> usize {
        self.sessions.iter().filter(|s| !s.is_alert() && s.state == AgentState::Running).count()
    }

    fn has_active_trail(&self, now: Instant) -> bool {
        let trail = Duration::from_millis(self.cfg.lighting.effects.trail_ms);
        if trail.is_zero() {
            return false;
        }
        self.key_trails.iter().flatten().any(|&at| now.saturating_duration_since(at) < trail)
    }

    /// 0.15 while actively typing (if `quiet_while_typing = true`), smoothly
    /// easing back to 1.0 once hands pause for ~2.7 seconds.
    fn typing_calm(&self, now: Instant) -> f32 {
        if !self.cfg.lighting.effects.quiet_while_typing {
            return 1.0;
        }
        let Some(last) = self.last_key_at else {
            return 1.0;
        };
        let elapsed = now.saturating_duration_since(last).as_secs_f32();
        if elapsed < 1.2 {
            0.15
        } else if elapsed < 2.7 {
            0.15 + 0.85 * ((elapsed - 1.2) / 1.5)
        } else {
            1.0
        }
    }

    pub fn apply(&mut self, update: AgentUpdate, now: Instant) {
        match self.sessions.iter_mut().find(|s| s.source == update.source && s.id == update.session) {
            Some(s) => {
                if s.state != update.state {
                    s.state = update.state;
                    s.changed = now;
                }
                s.title = update.title.or(s.title.take());
                s.directory = update.directory.or(s.directory.take());
                s.color = update.color.or(s.color);
                s.detail = update.detail;
            }
            None => self.sessions.push(Session {
                source: update.source,
                id: update.session,
                state: update.state,
                title: update.title,
                detail: update.detail,
                directory: update.directory,
                color: update.color,
                changed: now,
            }),
        }
        self.reassign();
    }

    /// Whether any non-alert agent session is in this state right now.
    pub fn any(&self, state: AgentState) -> bool {
        self.sessions.iter().any(|s| !s.is_alert() && s.state == state)
    }

    /// Whether any device-watch alert is currently active.
    pub fn any_alert(&self) -> bool {
        self.sessions.iter().any(|s| s.is_alert() && s.state != AgentState::Idle)
    }

    /// Whether an urgent agent session (`needs-you` or `failed`) is queued
    /// off-board because all agent slots are full.
    pub fn has_urgent_overflow(&self) -> bool {
        self.sessions.iter().any(|s| {
            !s.is_alert()
                && matches!(s.state, AgentState::NeedsYou | AgentState::Failed)
                && !self.assigned.iter().flatten().any(|k| k.0 == s.source && k.1 == s.id)
        })
    }

    /// Whether any currently displayed slot or visual effect is actively animating
    /// (pulsing, breathing, fading, horizon tide, mic rim, or key trail).
    pub fn is_animating(&self, now: Instant, mic_active: bool) -> bool {
        if self.pressed.is_some_and(|(_, at)| now.saturating_duration_since(at) < PRESS_FLASH) {
            return true;
        }
        let fx = &self.cfg.lighting.effects;
        if mic_active && fx.mic_rim.is_some() {
            return true;
        }
        if fx.key_trail && self.has_active_trail(now) {
            return true;
        }
        if fx.ambient == AmbientMode::Horizon && self.running_count() > 0 {
            return true;
        }
        self.assigned.iter().flatten().filter_map(|k| self.session(k)).any(|s| s.state != AgentState::Idle)
    }

    pub fn gone(&mut self, source: &str, session: &str) {
        self.sessions.retain(|s| !(s.source == source && s.id == session));
        self.reassign();
    }

    /// Finished and failed sessions stop being shown after their hold time.
    pub fn expire(&mut self, now: Instant) {
        let done = Duration::from_secs(self.cfg.lighting.done_hold_secs);
        let failed = Duration::from_secs(self.cfg.lighting.failed_hold_secs);
        let mut changed = false;
        for s in &mut self.sessions {
            let age = now.saturating_duration_since(s.changed);
            if (s.state == AgentState::Done && age >= done) || (s.state == AgentState::Failed && age >= failed) {
                s.state = AgentState::Idle;
                s.changed = now;
                changed = true;
            }
        }
        if changed {
            self.reassign();
        }
    }

    fn session(&self, key: &(String, String)) -> Option<&Session> {
        self.sessions.iter().find(|s| s.source == key.0 && s.id == key.1)
    }

    /// Sessions keep their slot while they are visible. When slots run out, a
    /// waiting session takes the slot of a strictly less urgent one.
    /// When dedicated `alert` slots exist, device watches route there and never
    /// occupy or evict agent slots.
    fn reassign(&mut self) {
        let visible = |s: &Session| s.state != AgentState::Idle;
        let has_alert_slots = self.cfg.slots.iter().any(|s| s.kind == SlotKind::Alert);
        let slot_kind_for = |s: &Session| {
            if has_alert_slots && s.is_alert() {
                SlotKind::Alert
            } else {
                SlotKind::Agent
            }
        };
        for i in 0..self.assigned.len() {
            let expected = self.cfg.slots[i].kind;
            let keep = self.assigned[i]
                .as_ref()
                .and_then(|k| self.session(k))
                .is_some_and(|s| visible(s) && slot_kind_for(s) == expected);
            if !keep {
                self.assigned[i] = None;
            }
        }
        let promote_done = self.cfg.lighting.promote_done;
        let mut waiting: Vec<&Session> = self
            .sessions
            .iter()
            .filter(|s| visible(s))
            .filter(|s| !self.assigned.iter().flatten().any(|k| k.0 == s.source && k.1 == s.id))
            .collect();
        waiting.sort_by(|a, b| b.priority(promote_done).cmp(&a.priority(promote_done)).then(a.changed.cmp(&b.changed)));
        let waiting: Vec<(String, String, u8, SlotKind)> =
            waiting.into_iter().map(|s| (s.source.clone(), s.id.clone(), s.priority(promote_done), slot_kind_for(s))).collect();

        for (source, id, priority, kind) in waiting {
            let matching_slots = || (0..self.cfg.slots.len()).filter(|i| self.cfg.slots[*i].kind == kind);
            let free = matching_slots().find(|i| self.assigned[*i].is_none());
            let target = free.or_else(|| {
                matching_slots()
                    .filter_map(|i| {
                        let p = self.assigned[i].as_ref().and_then(|k| self.session(k)).map(|s| s.priority(promote_done))?;
                        (p < priority).then_some((p, i))
                    })
                    .min()
                    .map(|(_, i)| i)
            });
            if let Some(i) = target {
                self.assigned[i] = Some((source, id));
            }
        }

        // A session that wants a response belongs on a key that can give one:
        // trade places with a less urgent session sitting on a pressable slot of the same kind,
        // without shuffling two already-urgent agent sessions (Failed / NeedsYou).
        let urgency = |this: &Engine, i: usize| {
            this.assigned[i].as_ref().and_then(|k| this.session(k)).map_or(0, |s| s.priority(promote_done))
        };
        let agent_urgent = 5;
        for i in 0..self.cfg.slots.len() {
            let slot = &self.cfg.slots[i];
            if slot.kind == SlotKind::Fixed || slot.pressable {
                continue;
            }
            let u = urgency(self, i);
            let wants_response = 3;
            if u < wants_response {
                continue;
            }
            let cap = if u >= agent_urgent { agent_urgent } else { u };
            let swap = (0..self.cfg.slots.len())
                .filter(|j| self.cfg.slots[*j].kind == slot.kind && self.cfg.slots[*j].pressable)
                .map(|j| (urgency(self, j), j))
                .filter(|(other, _)| *other < cap)
                .min();
            if let Some((_, j)) = swap {
                self.assigned.swap(i, j);
            }
        }
    }

    fn state_color(&self, state: AgentState) -> Rgb {
        match state {
            AgentState::Running => self.cfg.colors.running,
            AgentState::NeedsYou => self.cfg.colors.needs_you,
            AgentState::Done => self.cfg.colors.done,
            AgentState::Failed => self.cfg.colors.failed,
            AgentState::Idle => self.cfg.lighting.empty_slot,
        }
    }

    /// The colour of every LED right now, or `None` when the keyboard's own
    /// Compute the colour of every key on the board right now, or `None` when
    /// lighting should be handed back to the keyboard's own firmware.
    ///
    /// Layers compose strictly bottom-to-top so signal always wins:
    ///   1. Base / Living Horizon ambient (softened when typing fast)
    ///   2. Layer tint or telemetry-guided smart layer map (when `layer > 0`)
    ///   3. On-Air mic rim across top-edge keys (when `mic_active`)
    ///   4. Subtle reactive key-trail on recently pressed keys
    ///   5. Agent / Alert / Fixed slots + press flash (always on top)
    pub fn frame(&self, now: Instant, hour: u32, minute: u32, layer: u8, mic_active: bool) -> Option<Vec<Rgb>> {
        if self.board.is_headless() {
            return None;
        }
        let fx = &self.cfg.lighting.effects;
        let any_session = self.assigned.iter().any(Option::is_some);
        let hold_for_fixed = self.cfg.lighting.fixed_holds_idle && self.cfg.slots.iter().any(|s| s.kind == SlotKind::Fixed);
        let layer_tint = self.cfg.lighting.layers.get(&layer.to_string()).copied();
        let hold_for_layer = layer > 0 && (layer_tint.is_some() || fx.layer_heatmap);
        let hold_for_mic = mic_active && fx.mic_rim.is_some();
        let flashing_any = self.pressed.is_some_and(|(_, at)| now.saturating_duration_since(at) < PRESS_FLASH);
        if !any_session
            && !hold_for_fixed
            && !hold_for_layer
            && !hold_for_mic
            && !flashing_any
            && self.cfg.lighting.idle == IdleMode::Release
        {
            return None;
        }
        let level = self.cfg.brightness.at_time(hour, minute);
        let night_w = self.cfg.brightness.night_weight(hour, minute);
        let default_base = match self.cfg.lighting.base_night {
            Some(night_base) => self.cfg.lighting.base.lerp(night_base, night_w),
            None => self.cfg.lighting.base,
        };
        let t = now.saturating_duration_since(self.started).as_secs_f32();
        let (min_x, max_x, min_y, max_y) = self.bounds;
        let span_x = (max_x.saturating_sub(min_x)).max(1) as f32;
        let span_y = (max_y.saturating_sub(min_y)).max(1) as f32;

        // 1. Base / Living Horizon ambient (before final brightness scale).
        let mut raw = vec![default_base; self.board.led_count()];
        if fx.ambient == AmbientMode::Horizon && layer == 0 {
            let h_day = fx.horizon_day.unwrap_or_else(|| Rgb::new(0x24, 0x3c, 0x5e));
            let h_night = fx.horizon_night.unwrap_or_else(|| Rgb::new(0x5c, 0x2b, 0x0e));
            let top_tint = h_day.lerp(h_night, night_w);
            let running = self.running_count();
            let calm = self.typing_calm(now);
            let fleet = (running.min(6) as f32) / 6.0;
            let speed = 0.65 + 0.55 * fleet;
            let tide_color = fx
                .tide_color
                .unwrap_or_else(|| Rgb::new(0x24, 0x6a, 0x9c).lerp(Rgb::new(0x94, 0x4c, 0x1c), night_w));
            for key in &self.board.keys {
                let nx = (key.x.saturating_sub(min_x) as f32) / span_x;
                let ny = (key.y.saturating_sub(min_y) as f32) / span_y;
                let vert = (1.0 - ny).powf(1.25);
                let mut col = default_base.lerp(top_tint, 0.72 * vert);
                if running > 0 {
                    let wave = 0.5 + 0.5 * (nx * std::f32::consts::PI * 1.6 - t * speed).sin();
                    let tide = (0.18 + 0.28 * fleet) * wave * calm;
                    col = col.lerp(tide_color, tide);
                }
                raw[key.led as usize] = col;
            }
        }

        // 2. Layer tint or Telemetry-Guided Smart Layer Map when layer > 0.
        if layer > 0 {
            let accent = layer_tint.unwrap_or_else(|| Rgb::new(0x18, 0x34, 0x54));
            let counts = self.layer_counts.get(layer as usize);
            let max_count = counts.and_then(|arr| arr.iter().copied().max()).unwrap_or(0);
            if fx.layer_heatmap && max_count > 0 {
                let denom = (1.0 + max_count as f32).ln().max(0.001);
                let arr = counts.unwrap();
                for key in &self.board.keys {
                    let n = arr.get(key.index as usize).copied().unwrap_or(0);
                    let weight = if n == 0 {
                        0.16
                    } else {
                        0.32 + 0.68 * ((1.0 + n as f32).ln() / denom)
                    };
                    raw[key.led as usize] = accent.scale(weight);
                }
            } else if let Some(tint) = layer_tint {
                raw.fill(tint);
            }
        }

        // 3. On-Air Mic Rim across top-edge keys (`key.y == min_y`) while mic is live.
        if hold_for_mic {
            if let Some(rim_color) = fx.mic_rim {
                let rim_pulse = 0.55 + 0.45 * (0.5 + 0.5 * (t * 2.2).sin());
                for key in &self.board.keys {
                    if key.y == min_y {
                        raw[key.led as usize] = raw[key.led as usize].lerp(rim_color, 0.85 * rim_pulse);
                    }
                }
            }
        }

        // 4. Subtle Reactive Key-Trail on recently pressed physical keys.
        if fx.key_trail && fx.trail_ms > 0 {
            let trail_secs = (fx.trail_ms as f32) / 1000.0;
            let trail_col = fx
                .trail_color
                .unwrap_or_else(|| Rgb::new(0x68, 0xb4, 0xe8).lerp(Rgb::new(0xc8, 0x74, 0x34), night_w));
            for (led, at) in self.key_trails.iter().enumerate() {
                let Some(at) = at else { continue };
                let age = now.saturating_duration_since(*at).as_secs_f32();
                if age < trail_secs {
                    let u = 1.0 - (age / trail_secs);
                    raw[led] = raw[led].lerp(trail_col, u * u * 0.85);
                }
            }
        }

        let mut frame: Vec<Rgb> = raw.into_iter().map(|c| c.scale(level)).collect();

        // 5. Agent / Alert / Fixed slots + press flash ALWAYS paint on top.
        for (i, slot) in self.cfg.slots.iter().enumerate() {
            let Some(key) = self.board.by_index(slot.key) else { continue };
            let color = match slot.kind {
                SlotKind::Fixed => slot.color.unwrap_or(Rgb::OFF),
                SlotKind::Agent | SlotKind::Alert => match self.assigned[i].as_ref().and_then(|k| self.session(k)) {
                    None => self.cfg.lighting.empty_slot,
                    Some(s) if s.is_alert() => {
                        // Device-watch alerts use their own colour and a calmer pulse so
                        // peripheral vision distinguishes them from urgent agent prompts.
                        let c = s.color.or(slot.color).unwrap_or(self.cfg.colors.alert);
                        c.scale(0.35 + 0.65 * (0.5 + 0.5 * (t * 3.1).sin()))
                    }
                    Some(s) => {
                        let c = self.state_color(s.state);
                        match s.state {
                            // Subtle calm breath while actively running (alive vs stuck).
                            AgentState::Running => c.scale(0.82 + 0.18 * (0.5 + 0.5 * (t * 1.4).sin())),
                            // Needing you pulses briskly.
                            AgentState::NeedsYou => c.scale(0.25 + 0.75 * (0.5 + 0.5 * (t * 5.2).sin())),
                            // Failed uses a crisp double-pulse heartbeat followed by a pause.
                            AgentState::Failed => {
                                let phase = t % 1.4;
                                let intensity = if phase < 0.18 || (0.28..0.46).contains(&phase) { 1.0 } else { 0.30 };
                                c.scale(intensity)
                            }
                            AgentState::Done => {
                                let hold = self.cfg.lighting.done_hold_secs.max(1) as f32;
                                let age = now.saturating_duration_since(s.changed).as_secs_f32();
                                c.scale(1.0 - 0.8 * (age / hold).min(1.0))
                            }
                            AgentState::Idle => c,
                        }
                    }
                },
            };
            let flashing = self.pressed.is_some_and(|(k, at)| k == slot.key && now.saturating_duration_since(at) < PRESS_FLASH);
            frame[key.led as usize] = if flashing { self.cfg.colors.flash.scale(level) } else { color.scale(level) };
        }
        Some(frame)
    }

    /// A key went down, identified by its matrix position.
    pub fn press_matrix(&mut self, row: u8, col: u8, now: Instant) -> Option<Action> {
        let index = self.board.by_matrix(row, col)?.index;
        self.press(index, now)
    }

    pub fn press(&mut self, key: u8, now: Instant) -> Option<Action> {
        if self.pressed.is_some_and(|(k, at)| k == key && now.saturating_duration_since(at) < PRESS_COOLDOWN) {
            return None;
        }
        let i = self.cfg.slots.iter().position(|s| s.key == key && s.pressable)?;
        let slot = self.cfg.slots[i].clone();
        match slot.kind {
            SlotKind::Fixed => {
                self.pressed = Some((key, now));
                slot.command.filter(|c| !c.is_empty()).map(|command| Action {
                    command,
                    env: vec![("HARDPOINT_KEY".into(), key.to_string())],
                })
            }
            SlotKind::Agent | SlotKind::Alert => {
                let target = self.assigned[i].clone()?;
                let s = self.session(&target)?.clone();
                self.pressed = Some((key, now));
                let state = if s.is_alert() {
                    Some("alert".to_string())
                } else {
                    serde_json::to_value(s.state).ok().and_then(|v| v.as_str().map(str::to_string))
                };
                // Pressing a finished or failed session acknowledges it.
                if !s.is_alert() && matches!(s.state, AgentState::Done | AgentState::Failed) {
                    if let Some(live) = self.sessions.iter_mut().find(|x| x.source == s.source && x.id == s.id) {
                        live.state = AgentState::Idle;
                        live.changed = now;
                    }
                    self.reassign();
                }
                let command = slot.command.filter(|c| !c.is_empty()).unwrap_or_else(|| self.cfg.actions.agent_press.clone());
                (!command.is_empty()).then(|| Action {
                    command,
                    env: vec![
                        ("HARDPOINT_KEY".into(), key.to_string()),
                        ("HARDPOINT_SOURCE".into(), s.source.clone()),
                        ("HARDPOINT_SESSION".into(), s.id.clone()),
                        ("HARDPOINT_TITLE".into(), s.title.clone().unwrap_or_default()),
                        ("HARDPOINT_DIRECTORY".into(), s.directory.clone().unwrap_or_default()),
                        ("HARDPOINT_STATE".into(), state.unwrap_or_default()),
                    ],
                })
            }
        }
    }

    /// Focus a tracked session directly by `(source, session)` from any
    /// addressable UI surface (Web HUD, CLI, control pad), even when running
    /// headlessly without a keyboard.
    pub fn focus_session(&mut self, source: &str, session: &str, now: Instant) -> Option<Action> {
        let s = self.sessions.iter().find(|x| x.source == source && x.id == session)?.clone();
        let state = if s.is_alert() {
            Some("alert".to_string())
        } else {
            serde_json::to_value(s.state).ok().and_then(|v| v.as_str().map(str::to_string))
        };
        if !s.is_alert() && matches!(s.state, AgentState::Done | AgentState::Failed) {
            if let Some(live) = self.sessions.iter_mut().find(|x| x.source == s.source && x.id == s.id) {
                live.state = AgentState::Idle;
                live.changed = now;
            }
            self.reassign();
        }
        let command = self.cfg.actions.agent_press.clone();
        (!command.is_empty()).then(|| Action {
            command,
            env: vec![
                ("HARDPOINT_KEY".into(), "ui".into()),
                ("HARDPOINT_SOURCE".into(), s.source),
                ("HARDPOINT_SESSION".into(), s.id),
                ("HARDPOINT_TITLE".into(), s.title.unwrap_or_default()),
                ("HARDPOINT_DIRECTORY".into(), s.directory.unwrap_or_default()),
                ("HARDPOINT_STATE".into(), state.unwrap_or_default()),
            ],
        })
    }

    pub fn snapshot(&self) -> serde_json::Value {
        let slots: Vec<_> = self
            .cfg
            .slots
            .iter()
            .enumerate()
            .map(|(i, slot)| {
                let s = self.assigned[i].as_ref().and_then(|k| self.session(k));
                json!({
                    "key": slot.key,
                    "kind": slot.kind,
                    "pressable": slot.pressable,
                    "session": s.map(|s| s.id.clone()),
                    "source": s.map(|s| s.source.clone()),
                    "state": s.map(|s| if s.is_alert() { json!("alert") } else { json!(s.state) }),
                    "title": s.and_then(|s| s.title.clone()),
                })
            })
            .collect();
        let promote_done = self.cfg.lighting.promote_done;
        let mut active_sessions: Vec<&Session> = self.sessions.iter().filter(|s| s.state != AgentState::Idle).collect();
        active_sessions.sort_by(|a, b| b.priority(promote_done).cmp(&a.priority(promote_done)).then(a.changed.cmp(&b.changed)));
        let session_list: Vec<_> = active_sessions
            .into_iter()
            .map(|s| {
                let slot_key = self
                    .assigned
                    .iter()
                    .enumerate()
                    .find(|(_, assigned)| assigned.as_ref().is_some_and(|k| k.0 == s.source && k.1 == s.id))
                    .and_then(|(i, _)| self.cfg.slots.get(i).map(|sl| sl.key));
                json!({
                    "source": s.source,
                    "session": s.id,
                    "state": if s.is_alert() { json!("alert") } else { json!(s.state) },
                    "is_alert": s.is_alert(),
                    "title": s.title,
                    "directory": s.directory,
                    "slot_key": slot_key,
                })
            })
            .collect();
        let active = self.sessions.iter().filter(|s| !s.is_alert() && s.state != AgentState::Idle).count();
        let alerts = self.sessions.iter().filter(|s| s.is_alert() && s.state != AgentState::Idle).count();
        json!({ "sessions": self.sessions.len(), "active": active, "alerts": alerts, "slots": slots, "session_list": session_list })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::test_board;

    /// The example setup: six agent slots, the first two pressable.
    const EXAMPLE: &str = include_str!("../examples/moonlander.toml");

    fn engine() -> Engine {
        Engine::new(Config::parse(EXAMPLE).unwrap(), test_board())
    }

    fn update(id: &str, state: AgentState) -> AgentUpdate {
        AgentUpdate { source: "test".into(), session: id.into(), state, title: Some(format!("t-{id}")), detail: None, directory: None, color: None }
    }

    fn led(e: &Engine, key: u8) -> u8 {
        e.board.by_index(key).unwrap().led
    }

    #[test]
    fn idle_board_is_released_to_the_firmware() {
        let mut e = engine();
        let now = Instant::now();
        assert!(e.frame(now, 12, 0, 0, false).is_none());
        e.apply(update("a", AgentState::Idle), now);
        assert!(e.frame(now, 12, 0, 0, false).is_none());
    }

    #[test]
    fn a_running_session_lights_the_first_slot_and_nothing_else_brightly() {
        let mut e = engine();
        let now = Instant::now();
        e.apply(update("a", AgentState::Running), now);
        let frame = e.frame(now, 12, 0, 0, false).unwrap();
        let level = 0.8;
        assert!(frame[led(&e, 36) as usize].b >= e.cfg.colors.running.scale(level * 0.80).b);
        assert_eq!(frame[led(&e, 50) as usize], Rgb::OFF);
        assert_eq!(frame[led(&e, 15) as usize], e.cfg.lighting.base.scale(level));
    }

    #[test]
    fn night_is_dimmer_than_day() {
        let mut e = engine();
        let now = Instant::now();
        e.apply(update("a", AgentState::Running), now);
        let day = e.frame(now, 12, 0, 0, false).unwrap()[led(&e, 36) as usize];
        let night = e.frame(now, 23, 0, 0, false).unwrap()[led(&e, 36) as usize];
        assert!(night.b < day.b);
    }

    #[test]
    fn sessions_keep_their_slot_as_others_come_and_go() {
        let mut e = engine();
        let now = Instant::now();
        e.apply(update("a", AgentState::Running), now);
        e.apply(update("b", AgentState::Running), now);
        assert_eq!(e.assigned[0].as_ref().unwrap().1, "a");
        assert_eq!(e.assigned[1].as_ref().unwrap().1, "b");
        e.apply(update("a", AgentState::Idle), now);
        assert!(e.assigned[0].is_none());
        assert_eq!(e.assigned[1].as_ref().unwrap().1, "b");
        e.apply(update("c", AgentState::Running), now);
        assert_eq!(e.assigned[0].as_ref().unwrap().1, "c");
    }

    #[test]
    fn a_session_that_needs_you_takes_a_slot_from_a_running_one_when_full() {
        let mut e = engine();
        let now = Instant::now();
        for id in ["a", "b", "c", "d", "e", "f"] {
            e.apply(update(id, AgentState::Running), now);
        }
        e.apply(update("g", AgentState::Running), now);
        assert!(!e.assigned.iter().flatten().any(|k| k.1 == "g"));
        e.apply(update("g", AgentState::NeedsYou), now);
        assert!(e.assigned.iter().flatten().any(|k| k.1 == "g"));
        assert_eq!(e.assigned.iter().flatten().count(), 6);
    }

    #[test]
    fn a_session_that_needs_you_moves_to_a_pressable_key() {
        let mut e = engine();
        let now = Instant::now();
        e.apply(update("a", AgentState::Running), now);
        e.apply(update("b", AgentState::Running), now);
        e.apply(update("c", AgentState::Running), now);
        assert_eq!(e.assigned[2].as_ref().unwrap().1, "c", "third session starts on a display-only key");
        e.apply(update("c", AgentState::NeedsYou), now);
        assert_eq!(e.assigned[0].as_ref().unwrap().1, "c", "and moves to pressable key 36 when it needs you");
        assert_eq!(e.assigned[2].as_ref().unwrap().1, "a");
        // Two urgent sessions fill both pressable keys; a third stays where it is.
        e.apply(update("b", AgentState::Failed), now);
        e.apply(update("a", AgentState::NeedsYou), now);
        assert_eq!(e.assigned[0].as_ref().unwrap().1, "c");
        assert_eq!(e.assigned[1].as_ref().unwrap().1, "b");
        assert_eq!(e.assigned[2].as_ref().unwrap().1, "a");
    }

    #[test]
    fn needing_you_pulses_and_done_fades_then_expires() {
        let mut e = engine();
        let t0 = Instant::now();
        e.apply(update("a", AgentState::NeedsYou), t0);
        let i = led(&e, 36) as usize;
        let samples: std::collections::HashSet<u8> =
            (0..12).map(|n| e.frame(t0 + Duration::from_millis(n * 100), 12, 0, 0, false).unwrap()[i].r).collect();
        assert!(samples.len() > 3, "expected a pulse, got {samples:?}");

        e.apply(update("a", AgentState::Done), t0);
        let early = e.frame(t0, 12, 0, 0, false).unwrap()[i].g;
        let late = e.frame(t0 + Duration::from_secs(15), 12, 0, 0, false).unwrap()[i].g;
        assert!(late < early);
        e.expire(t0 + Duration::from_secs(21));
        assert!(e.frame(t0 + Duration::from_secs(21), 12, 0, 0, false).is_none());
    }

    #[test]
    fn only_pressable_slots_with_a_session_act() {
        let mut cfg = Config::parse(EXAMPLE).unwrap();
        cfg.actions.agent_press = "true".into();
        let mut e = Engine::new(cfg, test_board());
        let now = Instant::now();
        assert!(e.press(36, now).is_none(), "empty slot");
        e.apply(update("a", AgentState::NeedsYou), now);
        assert!(e.press(15, now).is_none(), "an ordinary typing key is never a slot");
        assert!(e.press(6, now).is_none(), "display-only slot");
        let key = *e.board.by_index(36).unwrap();
        let action = e.press_matrix(key.row, key.col, now).expect("a press arrives by switch position");
        assert!(action.env.contains(&("HARDPOINT_SESSION".to_string(), "a".to_string())));
        assert!(action.env.contains(&("HARDPOINT_STATE".to_string(), "needs-you".to_string())));
    }

    #[test]
    fn a_pressed_slot_flashes_white_briefly() {
        let mut e = engine();
        let now = Instant::now();
        e.apply(update("a", AgentState::Running), now);
        let i = led(&e, 36) as usize;
        e.press(36, now);
        let flash = e.cfg.colors.flash.scale(0.8);
        assert_eq!(e.frame(now + Duration::from_millis(100), 12, 0, 0, false).unwrap()[i], flash);
        assert_ne!(e.frame(now + Duration::from_millis(500), 12, 0, 0, false).unwrap()[i], flash);
        // Display-only slots and ordinary keys never flash.
        e.apply(update("b", AgentState::Running), now);
        e.apply(update("c", AgentState::Running), now);
        e.press(6, now);
        assert_ne!(e.frame(now + Duration::from_millis(100), 12, 0, 0, false).unwrap()[led(&e, 6) as usize], flash);
    }

    #[test]
    fn pressing_a_finished_session_acknowledges_it() {
        let mut e = engine();
        let now = Instant::now();
        e.apply(update("a", AgentState::Failed), now);
        assert!(e.frame(now, 12, 0, 0, false).is_some());
        e.press(36, now);
        assert!(e.frame(now + Duration::from_millis(400), 12, 0, 0, false).is_none());
    }

    #[test]
    fn device_alerts_never_evict_urgent_agents_and_route_to_alert_slots() {
        let alert = AgentUpdate {
            source: "hardpoint".into(),
            session: "mouse battery.level".into(),
            state: AgentState::NeedsYou,
            title: Some("Mouse battery is low (12)".into()),
            detail: None,
            directory: None,
            color: None,
        };
        let now = Instant::now();
        // Without dedicated alert slots, alerts never trigger agent-only rules or evict agent NeedsYou.
        let mut e = engine();
        for id in ["a", "b", "c", "d", "e", "f"] {
            e.apply(update(id, AgentState::NeedsYou), now);
        }
        e.apply(alert.clone(), now);
        assert!(e.any_alert());
        assert!(!e.has_urgent_overflow(), "6 urgent agents fit in 6 slots");
        e.apply(update("g", AgentState::NeedsYou), now);
        assert!(e.has_urgent_overflow(), "7th urgent agent overflows the 6 slots");
        assert!(!e.assigned.iter().flatten().any(|(src, _)| src == "hardpoint"), "an alert must not evict urgent agents");

        // With a dedicated alert slot, alerts route there without touching agent slots.
        let cfg = Config::parse(&format!("{EXAMPLE}\n[[slot]]\nkey = 0\nkind = \"alert\"\npressable = true\ncommand = \"notify\"\n")).unwrap();
        let mut e = Engine::new(cfg, test_board());
        e.apply(alert, now);
        assert!(!e.any(AgentState::NeedsYou), "a device alert is not an agent waiting on you");
        assert!(e.any_alert());
        assert!(e.assigned[0].is_none(), "agent slot stays free");
        assert_eq!(e.assigned[6].as_ref().unwrap().0, "hardpoint");
        let action = e.press(0, now).unwrap();
        assert_eq!(action.command, "notify");
        assert!(action.env.contains(&("HARDPOINT_STATE".to_string(), "alert".to_string())));
    }

    #[test]
    fn layer_tints_change_the_base_backlight_and_hold_on_non_zero_layers() {
        let cfg = Config::parse(&format!("{EXAMPLE}\n[lighting.layers]\n\"1\" = \"#082040\"\n")).unwrap();
        let e = Engine::new(cfg, test_board());
        let now = Instant::now();
        assert!(e.frame(now, 12, 0, 0, false).is_none(), "layer 0 still releases when idle");
        let frame = e.frame(now, 12, 0, 1, false).expect("configured non-zero layer tints the board");
        assert_eq!(frame[led(&e, 15) as usize], Rgb::new(0x08, 0x20, 0x40).scale(0.8));
    }

    #[test]
    fn fixed_slots_respect_idle_release_by_default_and_base_night_blends() {
        let base = EXAMPLE.replace("[lighting]", "[lighting]\nbase_night = \"#201000\"");
        let cfg = Config::parse(&format!(
            "{base}\n[[slot]]\nkey = 7\nkind = \"fixed\"\npressable = true\ncolor = \"#00c8c8\"\ncommand = \"true\"\n"
        ))
        .unwrap();
        let mut e = Engine::new(cfg, test_board());
        let now = Instant::now();
        assert!(e.frame(now, 12, 0, 0, false).is_none(), "fixed slot does not lock idle=release when fixed_holds_idle is false");
        e.apply(update("a", AgentState::Running), now);
        let night_frame = e.frame(now, 23, 0, 0, false).unwrap();
        assert_eq!(night_frame[led(&e, 15) as usize], Rgb::new(0x20, 0x10, 0x00).scale(0.35));
        assert_eq!(night_frame[led(&e, 7) as usize], Rgb::new(0x00, 0xc8, 0xc8).scale(0.35));
    }

    #[test]
    fn rapid_presses_on_the_same_slot_are_debounced() {
        let mut cfg = Config::parse(EXAMPLE).unwrap();
        cfg.actions.agent_press = "true".into();
        let mut e = Engine::new(cfg, test_board());
        let now = Instant::now();
        e.apply(update("a", AgentState::Running), now);
        assert!(e.press(36, now).is_some());
        assert!(e.press(36, now + Duration::from_millis(100)).is_none(), "repeat inside cooldown is ignored");
        assert!(e.press(36, now + Duration::from_millis(600)).is_some(), "a later deliberate press runs again");
    }

    #[test]
    fn promote_done_moves_finished_sessions_onto_pressable_slots_ahead_of_running() {
        let cfg = Config::parse(&EXAMPLE.replace("[lighting]", "[lighting]\npromote_done = true")).unwrap();
        let mut e = Engine::new(cfg, test_board());
        let now = Instant::now();
        e.apply(update("a", AgentState::Running), now);
        e.apply(update("b", AgentState::Running), now);
        e.apply(update("c", AgentState::Running), now);
        assert_eq!(e.assigned[2].as_ref().unwrap().1, "c", "third session starts on display-only slot");
        e.apply(update("c", AgentState::Done), now);
        assert_eq!(e.assigned[0].as_ref().unwrap().1, "c", "finished session promotes onto pressable key 36");
        // Urgent NeedsYou still outranks Done on pressable slots.
        e.apply(update("b", AgentState::NeedsYou), now);
        e.apply(update("a", AgentState::NeedsYou), now);
        assert_eq!(e.assigned[0].as_ref().unwrap().1, "a");
        assert_eq!(e.assigned[1].as_ref().unwrap().1, "b");
    }

    #[test]
    fn composable_effects_render_horizon_mic_rim_layer_heatmap_and_key_trail_under_slots() {
        let cfg = Config::parse(&format!(
            "{EXAMPLE}\n[lighting.layers]\n\"1\" = \"#2060c0\"\n[lighting.effects]\nambient = \"horizon\"\nmic_rim = \"#901030\"\nlayer_heatmap = true\nkey_trail = true\ntrail_color = \"#60b0ff\"\ntrail_ms = 400\n"
        ))
        .unwrap();
        let mut e = Engine::new(cfg, test_board());
        let t0 = Instant::now();

        // Mic rim holds lighting while mic is live, painting top-edge keys (y == min_y) and releasing when off.
        assert!(e.frame(t0, 12, 0, 0, false).is_none());
        let mic_frame = e.frame(t0, 12, 0, 0, true).expect("mic_rim wakes lighting while mic is live");
        let top_key = *e.board.keys.iter().find(|k| k.y == e.bounds.2 && k.index != 36 && k.index != 6).unwrap();
        let bottom_key = *e.board.keys.iter().find(|k| k.y == e.bounds.3 && k.index != 36).unwrap();
        assert!(mic_frame[top_key.led as usize].r > mic_frame[bottom_key.led as usize].r, "top row shows on-air rim");

        // Living Horizon creates a vertical circadian gradient and shifts warmer at night; active slots stay on top.
        e.apply(update("a", AgentState::Running), t0);
        let day_frame = e.frame(t0, 12, 0, 0, false).unwrap();
        let night_frame = e.frame(t0, 23, 0, 0, false).unwrap();
        assert!(day_frame[top_key.led as usize].b >= day_frame[bottom_key.led as usize].b);
        assert!(night_frame[top_key.led as usize].r >= night_frame[top_key.led as usize].b);
        assert!(day_frame[led(&e, 36) as usize].b > 150, "active slot always paints brightly on top");

        // Key trail brightens a pressed non-slot key immediately and fades back after trail_ms.
        let sample = *e.board.by_index(15).unwrap();
        let before = e.frame(t0, 12, 0, 0, false).unwrap()[sample.led as usize];
        e.note_key_down(sample.row, sample.col, 0, t0);
        let lit = e.frame(t0 + Duration::from_millis(20), 12, 0, 0, false).unwrap()[sample.led as usize];
        let faded = e.frame(t0 + Duration::from_millis(500), 12, 0, 0, false).unwrap()[sample.led as usize];
        assert!(lit.b > before.b, "key trail should glow right after keypress");
        assert!(faded.b < lit.b, "key trail fades out after trail_ms");

        // Telemetry-guided smart layer map lights used keys on layer 1 brighter than unused keys.
        let mut counts = vec![vec![0u64; e.board.keys.len()]; 2];
        counts[1][15] = 200;
        e.set_layer_counts(counts);
        let l1 = e.frame(t0 + Duration::from_millis(500), 12, 0, 1, false).unwrap();
        assert!(l1[led(&e, 15) as usize].b > l1[led(&e, 16) as usize].b, "used layer key glows brighter than unused key");
    }

    #[test]
    fn headless_engine_tracks_sessions_and_hot_attaches_and_reconfigures_cleanly() {
        let cfg = Config::parse(EXAMPLE).unwrap();
        let mut e = Engine::new(cfg, Board::headless());
        let now = Instant::now();
        e.apply(update("a", AgentState::Running), now);
        e.apply(update("b", AgentState::Done), now);
        assert!(e.frame(now, 12, 0, 0, false).is_none(), "headless surface produces no LED frame");
        assert_eq!(e.snapshot()["active"], 2, "headless surface still tracks active sessions");

        // Hot-attaching a keyboard brings the tracked sessions right onto its slots.
        e.attach_board(test_board());
        assert!(e.frame(now, 12, 0, 0, false).is_some());

        // Atomic reconfigure preserves existing sessions while applying new lighting/priority config.
        let promoted = Config::parse(&EXAMPLE.replace("[lighting]", "[lighting]\npromote_done = true")).unwrap();
        e.reconfigure(promoted);
        assert_eq!(e.snapshot()["active"], 2, "reconfigure preserves all live sessions");
        assert!(e.cfg.lighting.promote_done);
    }
}
