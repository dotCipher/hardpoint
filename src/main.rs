mod board;
mod catalog;
mod config;
mod ddc;
mod device;
mod discover;
mod engine;
mod gate;
mod hidpp;
mod hud;
mod mcp;
mod model;
mod source;
mod system;
mod telemetry;
mod tools;
mod update;

use anyhow::{anyhow, bail, Result};
use board::Board;
use catalog::Catalog;
use clap::{Parser, Subcommand};
use config::{Backend, Config};
use device::{dry::DryDevice, oryx::OryxDevice, Device, DeviceEvent};
use engine::{Action, Engine};
use gate::{Gate, Target};
use model::{AgentState, AgentUpdate, BusEvent, Request, Rgb};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use telemetry::Telemetry;

/// The adapter this build can drive a keyboard through.
const KEYBOARD_ADAPTER: &str = "oryx-hid";

/// What this build can actually reach on the keyboard it drives. Everything
/// else a card lists is described to an agent, but cannot be acted on yet.
const REACHABLE: [&str; 6] = ["light.per_key", "light.global", "light.status", "identity.firmware", "keys.layer", "keys.position_events"];

#[derive(Parser)]
#[command(name = "hardpoint", version, about = "Cards that tell your agent what each of your devices can do, what it may change, and what needs your yes first")]
struct Cli {
    /// The catalog directory. Defaults to HARDPOINT_CATALOG, then the user
    /// data directory, then a `catalog` directory beside the program.
    #[arg(long, global = true)]
    catalog: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show what is attached to this computer and which cards describe it.
    Inventory {
        #[arg(long)]
        json: bool,
    },
    /// Run the daemon: follow agents, light slots, act on slot presses.
    Run {
        #[arg(long)]
        config: Option<PathBuf>,
        /// Override the configured device backend.
        #[arg(long, value_enum)]
        device: Option<Backend>,
    },
    /// Connect to the keyboard, report what it says about itself, and count key events.
    Probe {
        #[arg(long, default_value_t = 5)]
        secs: u64,
        /// Print the key number of every press. Off by default: it shows what is typed.
        #[arg(long)]
        show_keys: bool,
    },
    /// Light keys so you can check the card's key numbers against the board.
    Identify {
        /// Key numbers to light, or `slots` (from your config) or `sweep`.
        pattern: Vec<String>,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long, default_value_t = 6)]
        secs: u64,
        #[arg(long, default_value = "#00ff40")]
        color: String,
    },
    /// Report an agent's state to the running daemon.
    Emit {
        #[arg(long)]
        source: String,
        #[arg(long)]
        session: String,
        #[arg(long, value_enum)]
        state: AgentState,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        detail: Option<String>,
        #[arg(long)]
        directory: Option<String>,
    },
    /// Tell the daemon a session no longer exists.
    Gone {
        #[arg(long)]
        source: String,
        #[arg(long)]
        session: String,
    },
    /// Press a key by number, as if it had been pressed on the board.
    Press { key: u8 },
    /// Show what the daemon is tracking.
    Status,
    /// Serve the gatekeeper to an agent over the Model Context Protocol, on
    /// standard input and output. Needs `hardpoint run` to be running.
    Mcp,
    /// List every change an agent has proposed, and what became of it.
    Changes,
    /// Put back the value from before a change.
    Undo { change: u64 },
    /// Keep a guarded change, so it does not go back. For a person to type.
    Keep { change: u64 },
    /// Approve a gated change, so it is made. For a person to type.
    Approve { change: u64 },
    /// Say no to a change that is waiting for an answer.
    Decline { change: u64 },
    /// Bring an installed copy up to date. The catalog is updated; the
    /// program is only rebuilt with --program.
    Update {
        /// Only say what an update would do.
        #[arg(long)]
        check: bool,
        /// Also rebuild the program itself from the newest source.
        #[arg(long)]
        program: bool,
        /// Accept a catalog update that makes some label less strict. For a person to type.
        #[arg(long)]
        allow_looser: bool,
    },
    /// Start Hardpoint at login: install, uninstall, restart or status.
    Service { action: String },
    /// Read one ability of one device, through the running daemon.
    Read { device: String, capability: String },
    /// Reload device cards and configuration atomically without restarting the daemon.
    Reload,
    /// Report helper tools and permission requirements without installing anything.
    Doctor,
    /// Install missing trusted helpers for attached cards, without sudo.
    Setup,
    /// Summarize aggregate per-key press counts: unused keys, hotspots and hand balance.
    Heatmap {
        /// Limit to the most recent N recorded days.
        #[arg(long)]
        days: Option<usize>,
        /// Filter to a specific layout id.
        #[arg(long)]
        layout: Option<String>,
        #[arg(long)]
        json: bool,
        /// Temporarily paint the heatmap onto the keyboard through the running daemon, then undo it.
        #[arg(long)]
        light: bool,
        /// How long to show --light before putting the lights back.
        #[arg(long, default_value_t = 10)]
        secs: u64,
    },
    /// Read-only workstation preflight across attached devices through the running daemon.
    Preflight {
        #[arg(long)]
        json: bool,
    },
    /// Serve the local Web HUD cockpit (agent queue, device readiness, and human approvals).
    Ui {
        /// Local address to bind (loopback by default).
        #[arg(long, default_value = "127.0.0.1:4731")]
        bind: String,
        /// Open the cockpit in your default browser immediately.
        #[arg(long)]
        open: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let catalog = || -> Result<Catalog> { Catalog::load_with_own(&Catalog::locate(cli.catalog.as_deref())?) };
    match cli.command {
        Command::Inventory { json } => inventory(&catalog()?, json),
        Command::Run { config, device } => run(&catalog()?, config, device),
        Command::Probe { secs, show_keys } => probe(&catalog()?, secs, show_keys),
        Command::Identify { pattern, config, secs, color } => identify(&catalog()?, pattern, config, secs, &color),
        Command::Emit { source, session, state, title, detail, directory } => {
            send(Request::Agent(AgentUpdate { source, session, state, title, detail, directory, color: None }))
        }
        Command::Gone { source, session } => send(Request::Gone { source, session }),
        Command::Press { key } => send(Request::Press { key }),
        Command::Status => send(Request::Status),
        Command::Mcp => mcp::serve(&|request| {
            source::socket::request(&config::socket_path(), &request).map_err(|e| format!("{e:#}"))
        }),
        Command::Changes => send(Request::Changes),
        Command::Undo { change } => send(Request::Undo { change }),
        Command::Decline { change } => send(Request::Decline { change }),
        Command::Update { check, program, allow_looser } => update_now(&catalog()?, check, program, allow_looser),
        Command::Service { action } => {
            println!("{}", update::service(&action)?);
            Ok(())
        }
        Command::Read { device, capability } => send(Request::Read { device, capability }),
        Command::Reload => send(Request::Reload),
        Command::Doctor | Command::Setup => {
            let install = matches!(cli.command, Command::Setup);
            let (cfg, _) = Config::load(None)?;
            let seen = discover::observe()?;
            let report = tools::Setup::default().check(&catalog()?, &seen, cfg.tools.auto_install, install);
            println!("{}", serde_json::to_string_pretty(&report)?);
            if install && report["tools"].as_array().is_some_and(|tools| tools.iter().any(|t| t["state"] == "failed")) {
                bail!("helper setup failed; inspect the report and installation output above");
            }
            Ok(())
        }
        Command::Keep { change } => by_a_person(Request::Keep { change }),
        Command::Approve { change } => by_a_person(Request::Approve { change }),
        Command::Heatmap { days, layout, json, light, secs } => heatmap(&catalog()?, days, layout.as_deref(), json, light, secs),
        Command::Preflight { json } => preflight(json),
        Command::Ui { bind, open } => hud::serve(&bind, open),
    }
}

/// Keeping and approving are a person's answer. An agent's shell has no
/// terminal attached, so these refuse to run without one. That is a speed
/// bump and not a wall: anything running as you could reach the daemon's
/// socket directly. The key on the keyboard is the answer that cannot be faked.
fn by_a_person(request: Request) -> Result<()> {
    at_a_terminal()?;
    send(request)
}

fn at_a_terminal() -> Result<()> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        bail!("this is a person's answer, so it has to be typed at a terminal");
    }
    Ok(())
}

fn update_now(catalog: &Catalog, check: bool, program: bool, allow_looser: bool) -> Result<()> {
    if allow_looser {
        at_a_terminal()?;
    }
    let outcome = update::catalog(&catalog.root, allow_looser, !check)?;
    println!("{}", outcome.said);
    if outcome.changed {
        // A running daemon picks the new catalog up without a restart.
        let _ = source::socket::request(&config::socket_path(), &Request::Reload);
    }
    if program && !check {
        println!("{}", update::program()?);
    } else if update::program_is_behind()? {
        println!("the program itself has a newer version. It never updates by itself: run `hardpoint update --program` when you want it.");
    } else {
        println!("the program is up to date");
    }
    Ok(())
}

fn send(request: Request) -> Result<()> {
    let reply = source::socket::request(&config::socket_path(), &request)?;
    if reply["ok"].as_bool() != Some(true) {
        bail!("daemon refused: {}", reply["error"].as_str().unwrap_or("unknown error"));
    }
    if let Some(shown) = reply.get("status").or(reply.get("result")) {
        println!("{}", serde_json::to_string_pretty(shown)?);
    }
    Ok(())
}

/// What an agent has asked to be lit. Kept apart from the slots, so it can be
/// read back, undone, and never mistaken for a session's light.
#[derive(Default)]
struct Lights {
    keys: BTreeMap<u8, Rgb>,
    all: Option<Rgb>,
    /// Separate status indicator LEDs (0..6). Empty means firmware/auto controls them.
    status: BTreeMap<u8, bool>,
}

/// Read or change an ability the operating system can reach, away from the
/// keyboard. `seen` is how the device shows up on this computer right now.
fn through_system(card: &catalog::Card, cap: &catalog::Capability, seen: &[catalog::Observation], change: Option<&Value>) -> Result<Value, String> {
    let word = |name: &str| cap.params.get(name).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let number = |name: &str| cap.params.get(name).and_then(|v| v.as_integer()).unwrap_or(-1);
    let found = seen.iter().find(|s| card.fits(s)).ok_or_else(|| format!("{} is not attached right now", card.device.id))?;
    let done = |written: Result<(), String>| written.map(|_| Value::Null);
    match (cap.adapter.as_str(), change) {
        ("macos-system", Some(value)) => done(system::write(&word("source"), &word("field"), value)),
        ("macos-system", None) => system::read(&word("source"), &word("field"), found, &[&card.device.name, &found.name]),
        ("hidpp", Some(value)) => done(hidpp::write(found, &cap.id, number("feature") as u16, value)),
        ("hidpp", None) => hidpp::read(found, &cap.id, number("feature") as u16),
        ("ddc-ci", Some(value)) => done(ddc::write(number("vcp"), value)),
        ("ddc-ci", None) => ddc::read(number("vcp")),
        (other, _) => Err(format!("this build cannot reach {} on {} yet: the {other} adapter is not written", cap.id, card.device.id)),
    }
}

/// Whether this build can act on an ability at all, on this system.
fn reachable(card: &catalog::Card, cap: &catalog::Capability, driven: &str) -> bool {
    if card.device.id == driven {
        return cap.adapter == KEYBOARD_ADAPTER && REACHABLE.contains(&cap.id.as_str());
    }
    match cap.adapter.as_str() {
        "macos-system" => system::supports(cap.params.get("source").and_then(|v| v.as_str()).unwrap_or("")),
        "hidpp" => hidpp::supports(&cap.id),
        "ddc-ci" => ddc::supports(cap.params.get("vcp").and_then(|v| v.as_integer()).unwrap_or(-1)),
        _ => false,
    }
}

/// Whether this build can change an ability, not just read it.
fn changeable(card: &catalog::Card, cap: &catalog::Capability, driven: &str) -> bool {
    let word = |name: &str| cap.params.get(name).and_then(|v| v.as_str()).unwrap_or("");
    match cap.adapter.as_str() {
        _ if card.device.id == driven => ["light.per_key", "light.global", "light.status"].contains(&cap.id.as_str()),
        "macos-system" => word("source") == "audio" && word("field") == "output_volume",
        "hidpp" => ["pointer.dpi", "scroll.mode"].contains(&cap.id.as_str()),
        "ddc-ci" => reachable(card, cap, driven),
        _ => false,
    }
}

/// Everything this build can reach: the keyboard it is driving, and what the
/// operating system reports about the rest.
struct Reach<'a> {
    catalog: &'a Catalog,
    seen: &'a [catalog::Observation],
    board: &'a Board,
    lights: &'a mut Lights,
    firmware: Option<String>,
    layer: u8,
    presses: u64,
}

fn colour(value: &Value) -> Result<Option<Rgb>, String> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) => Rgb::parse(text).map(Some).map_err(|e| e.to_string()),
        _ => Err("a colour is written \"#rrggbb\", or null for none".to_string()),
    }
}

impl Target for Reach<'_> {
    fn read(&mut self, device: &str, capability: &str) -> Result<Value, String> {
        if device != self.board.card {
            let (card, cap) = lookup(self.catalog, device, capability)?;
            return through_system(card, cap, self.seen, None);
        }
        match capability {
            "light.per_key" => Ok(json!(self.lights.keys.iter().map(|(key, c)| (key.to_string(), c.hex())).collect::<BTreeMap<_, _>>())),
            "light.global" => Ok(json!(self.lights.all.map(Rgb::hex))),
            "light.status" => Ok(json!(self.lights.status.iter().map(|(idx, on)| (idx.to_string(), *on)).collect::<BTreeMap<_, _>>())),
            "identity.firmware" => self.firmware.clone().map(Value::from).ok_or_else(|| "the keyboard is not connected".to_string()),
            "keys.layer" => Ok(json!(self.layer)),
            // Counts only: which keys, in what order, never leaves the daemon.
            "keys.position_events" => {
                let mut out = json!({ "presses_seen": self.presses, "layer": self.layer });
                if let Ok(summary) = telemetry::summarize(&config::state_dir().join("telemetry"), self.board, self.firmware.as_deref(), None) {
                    out["telemetry_days"] = json!(summary.days);
                    out["telemetry_total"] = json!(summary.total_presses);
                    out["unused_keys"] = json!(summary.unused_keys);
                    out["hand_balance"] = json!(summary.hand_balance);
                }
                Ok(out)
            }
            other => Err(format!("this build cannot reach {other} on {device} yet")),
        }
    }

    fn write(&mut self, device: &str, capability: &str, value: &Value) -> Result<(), String> {
        if device != self.board.card {
            let (card, cap) = lookup(self.catalog, device, capability)?;
            return through_system(card, cap, self.seen, Some(value)).map(|_| ());
        }
        let key = |text: &str| -> Result<u8, String> {
            text.parse::<u8>().ok().filter(|k| self.board.by_index(*k).is_some()).ok_or_else(|| format!("{device} has no key {text}"))
        };
        match capability {
            "light.global" => self.lights.all = colour(value)?,
            "light.status" => {
                let form = "give {\"index\": 0, \"on\": true} (index 0 to 5), or null to release status indicators";
                if value.is_null() {
                    self.lights.status.clear();
                } else {
                    let fields = value.as_object().ok_or(form)?;
                    if let Some(index) = fields.get("index") {
                        let idx = index.as_u64().filter(|&n| n < 6).ok_or(form)? as u8;
                        match fields.get("on") {
                            Some(Value::Bool(on)) => {
                                self.lights.status.insert(idx, *on);
                            }
                            Some(Value::Null) | None => {
                                self.lights.status.remove(&idx);
                            }
                            _ => return Err(form.to_string()),
                        }
                    } else {
                        // The form `read` returns: every controlled status indicator at once (used by undo).
                        let mut map = BTreeMap::new();
                        for (name, on) in fields {
                            let idx = name.parse::<u8>().ok().filter(|&n| n < 6).ok_or(form)?;
                            let on = on.as_bool().ok_or(form)?;
                            map.insert(idx, on);
                        }
                        self.lights.status = map;
                    }
                }
            }
            "light.per_key" => {
                let form = "give {\"key\": 12, \"color\": \"#rrggbb\"}, with null for the colour to clear it";
                let fields = value.as_object().ok_or(form)?;
                if let Some(index) = fields.get("key") {
                    let index = key(&index.as_u64().ok_or(form)?.to_string())?;
                    match colour(fields.get("color").unwrap_or(&Value::Null))? {
                        Some(c) => self.lights.keys.insert(index, c),
                        None => self.lights.keys.remove(&index),
                    };
                } else {
                    // The form `read` returns: every lit key at once. This is how an undo puts things back.
                    let mut lit = BTreeMap::new();
                    for (name, c) in fields {
                        if let Some(c) = colour(c)? {
                            lit.insert(key(name)?, c);
                        }
                    }
                    self.lights.keys = lit;
                }
            }
            other => return Err(format!("this build cannot change {other} on {device} yet")),
        }
        Ok(())
    }
}

fn lookup<'a>(catalog: &'a Catalog, device: &str, capability: &str) -> Result<(&'a catalog::Card, &'a catalog::Capability), String> {
    let card = catalog.card(device).ok_or_else(|| format!("there is no card for {device}"))?;
    let cap = card.capabilities.iter().find(|c| c.id == capability).ok_or_else(|| format!("the card for {device} lists no {capability}"))?;
    Ok((card, cap))
}

/// Lay what an agent asked for over the slots' frame. Slots and gate keys always show through.
fn compose(frame: Option<Vec<Rgb>>, lights: &Lights, board: &Board, slot_leds: &[u8], answers: &[(u8, Rgb)]) -> Option<Vec<Rgb>> {
    if lights.keys.is_empty() && lights.all.is_none() && answers.is_empty() {
        return frame;
    }
    let mut out = match (&frame, lights.all) {
        (_, Some(all)) => vec![all; board.led_count()],
        (Some(frame), None) => frame.clone(),
        (None, None) => vec![Rgb::OFF; board.led_count()],
    };
    for (index, c) in &lights.keys {
        if let Some(key) = board.by_index(*index) {
            out[key.led as usize] = *c;
        }
    }
    if let Some(frame) = &frame {
        for led in slot_leds {
            out[*led as usize] = frame[*led as usize];
        }
    }
    for &(led, c) in answers {
        out[led as usize] = c;
    }
    Some(out)
}

/// What to tell whoever proposed a change: what happened, and what a person has to do next.
fn explain(change: gate::Change) -> Value {
    use gate::State;
    let left = change.seconds_left.unwrap_or(0);
    let next = match change.state {
        State::Applied => "Done. It can be put back with `undo`.".to_string(),
        State::Holding => format!(
            "Done, but it goes back by itself in {left} seconds unless the person keeps it. You cannot keep it for them. \
             Ask them to press the lit key, or to type `hardpoint keep {}` in a terminal.",
            change.id
        ),
        State::Awaiting => format!(
            "Nothing has been done. This waits {left} seconds for the person to approve it. You cannot approve it for them. \
             Ask them to press the lit key, or to type `hardpoint approve {}` in a terminal. If nobody answers, nothing happens.",
            change.id
        ),
        State::Kept => "Kept. It stays.".to_string(),
        State::Reverted => "Nobody kept it, so it was put back.".to_string(),
        State::Undone => "Put back.".to_string(),
        State::Declined => "Declined. Nothing was done.".to_string(),
        State::Expired => "Nobody approved it in time. Nothing was done.".to_string(),
    };
    let mut out = json!(change);
    out["next"] = json!(next);
    out
}

/// Every attached device with a card, described for an agent.
fn devices(catalog: &Catalog, cfg: &Config, driven: &str, seen: &[catalog::Observation]) -> Result<Value, String> {
    let mut cards: Vec<&catalog::Card> = catalog.card(driven).into_iter().collect();
    for card in seen.iter().filter_map(|s| catalog.recognise(s)) {
        if !cards.iter().any(|c| c.device.id == card.device.id) {
            cards.push(card);
        }
    }
    let described: Vec<Value> = cards
        .iter()
        .map(|card| {
            let abilities: Vec<Value> = card
                .capabilities
                .iter()
                .map(|cap| {
                    let word = catalog.vocabulary.get(&cap.id);
                    let risk = catalog.effective_risk(cap, stricter(cfg, &card.device.id, &cap.id));
                    let can_read = reachable(card, cap, driven);
                    let can_write = changeable(card, cap, driven) && risk != catalog::Risk::Read;
                    let status = if !can_read && !can_write {
                        "unsupported"
                    } else if can_read && !can_write {
                        "read_only"
                    } else if cap.checked() == "unverified" {
                        "unverified"
                    } else {
                        "ready"
                    };
                    let caveats: Vec<&str> = card
                        .requires
                        .iter()
                        .filter(|r| r.platform == "any" || r.platform == std::env::consts::OS)
                        .map(|r| r.what.as_str())
                        .collect();
                    json!({
                        "id": cap.id,
                        "what": word.map(|w| w.summary.as_str()),
                        "kind": word.map(|w| w.kind.as_str()),
                        "label": risk,
                        "if_done_carelessly": word.and_then(|w| w.harm.as_deref()),
                        "checked": cap.checked(),
                        "note": cap.note,
                        "reachable": can_read,
                        "readiness": {
                            "readable": can_read,
                            "writable": can_write,
                            "status": status,
                            "caveats": caveats,
                        },
                    })
                })
                .collect();
            json!({ "id": card.device.id, "name": format!("{} {}", card.device.vendor, card.device.name), "kind": card.device.kind, "abilities": abilities })
        })
        .collect();
    Ok(json!({
        "devices": described,
        "values": {
            "light.global": "\"#rrggbb\", or null to clear",
            "light.per_key": "{\"key\": 12, \"color\": \"#rrggbb\"}, with null for the colour to clear that key",
            "light.status": "{\"index\": 0, \"on\": true} (index 0 to 5), or null to release status indicators",
            "audio.output_volume": "a number from 0 to 100",
            "display.brightness": "a whole number from 0 to 100",
            "pointer.dpi": "dots per inch, for example 1000",
            "scroll.mode": "\"ratchet\" or \"free-spin\"",
        },
        "note": "Check each ability's `readiness` (`readable`, `writable`, `status`, `caveats`) before reading or proposing. `reachable` means a code path exists, not guaranteed live connection or OS permissions.",
    }))
}

/// The owner's stricter label for one ability of one device, if they set one.
fn stricter(cfg: &Config, device: &str, capability: &str) -> Option<catalog::Risk> {
    cfg.stricter.iter().filter(|s| s.device == device && s.capability == capability).map(|s| s.risk).max()
}

fn gatekeeper(request: &Request, catalog: &Catalog, cfg: &Config, gate: &mut Gate, reach: &mut Reach, now: Instant) -> Result<Value, String> {
    let find = |device: &str, capability: &str| lookup(catalog, device, capability).map(|(_, cap)| cap);
    match request {
        Request::Devices => devices(catalog, cfg, &reach.board.card, reach.seen),
        Request::Changes => Ok(json!(gate.changes(now))),
        Request::Read { device, capability } => {
            let cap = find(device, capability)?;
            Ok(json!({ "value": reach.read(device, capability)?, "checked": cap.checked() }))
        }
        Request::Propose { device, capability, value } => {
            let (card, cap) = lookup(catalog, device, capability)?;
            if cap.adapter == "manual" {
                return Err(format!("Only a person can do this; software has no way to. {}", cap.note.as_deref().unwrap_or("")));
            }
            // Nothing is held for a person to answer if it could not be carried out anyway.
            if !changeable(card, cap, &reach.board.card) {
                return Err(format!("this build has no way to change {capability} on {device} yet"));
            }
            let risk = catalog.effective_risk(cap, stricter(cfg, device, capability));
            gate.propose(device, capability, risk, value.clone(), reach, now).map(explain)
        }
        Request::Undo { change } => gate.undo(*change, reach, now).map(explain),
        Request::Keep { change } => gate.keep(*change, now).map(explain),
        Request::Approve { change } => gate.approve(*change, reach, now).map(explain),
        Request::Decline { change } => gate.decline(*change, reach, now).map(explain),
        _ => Err("that is not a request for the gatekeeper".to_string()),
    }
}

fn inventory(catalog: &Catalog, json: bool) -> Result<()> {
    let found = discover::inventory(catalog, discover::observe()?);
    if json {
        println!("{}", serde_json::to_string_pretty(&found)?);
        return Ok(());
    }
    let ids = |f: &discover::Found| match (f.seen.vendor_id, f.seen.product_id) {
        (Some(v), Some(p)) => format!("{} {v:04x}:{p:04x}", f.seen.bus),
        _ => f.seen.bus.clone(),
    };
    println!("catalog: {} ({} cards)\n", catalog.root.display(), catalog.cards.len());
    println!("Recognised");
    for f in found.iter().filter(|f| f.card.is_some()) {
        println!("  {}  [{}]  {}", f.name.as_deref().unwrap_or(""), f.card.as_deref().unwrap_or(""), ids(f));
        let caps: Vec<String> = f.capabilities.iter().map(|(risk, n)| format!("{n} {risk}")).collect();
        println!("    {} · {}", f.kind.as_deref().unwrap_or(""), caps.join(", "));
        for need in &f.needs {
            println!("    needs: {need}");
        }
    }
    println!("\nNot in the catalog");
    for f in found.iter().filter(|f| f.card.is_none()) {
        println!("  {}  {}", ids(f), f.seen.name);
    }
    println!("\nAudio devices and things on the home network are not looked for yet.");
    Ok(())
}

/// Pick a keyboard surface when one is attached (or pinned), or return a
/// headless zero-key board so Hardpoint runs for displays, mice, laptops,
/// storage, watches, rules, and MCP even without a programmable keyboard.
fn pick_board_optional(catalog: &Catalog, pinned: &str, attached_only: bool) -> Result<Board> {
    let usable = |card: &catalog::Card| card.keys.is_some() && card.has_adapter(KEYBOARD_ADAPTER);
    if !pinned.is_empty() {
        let card = catalog.card(pinned).ok_or_else(|| anyhow!("no card {pinned:?} in the catalog"))?;
        if !usable(card) {
            bail!("{pinned} has no key layout this build can drive");
        }
        return Board::from_card(card);
    }
    let seen = discover::observe()?;
    if let Some(card) = seen.iter().filter_map(|s| catalog.recognise(s)).find(|c| usable(c)) {
        return Board::from_card(card);
    }
    if attached_only {
        return Ok(Board::headless());
    }
    let card = catalog.cards.iter().find(|c| usable(c)).ok_or_else(|| anyhow!("the catalog describes no keyboard"))?;
    Board::from_card(card)
}

fn validate_board_keys(cfg: &Config, board: &Board) -> Result<()> {
    if board.is_headless() {
        return Ok(());
    }
    for slot in &cfg.slots {
        if board.by_index(slot.key).is_none() {
            bail!("slot key {} does not exist on {}", slot.key, board.card);
        }
    }
    if let Some(k) = cfg.gate.key {
        if board.by_index(k).is_none() {
            bail!("the gate's answer key {k} does not exist on {}", board.card);
        }
    }
    if let Some(k) = cfg.gate.decline_key {
        if board.by_index(k).is_none() {
            bail!("the gate's decline key {k} does not exist on {}", board.card);
        }
    }
    Ok(())
}

fn pick_board(catalog: &Catalog, pinned: &str, attached_only: bool) -> Result<Board> {
    let board = pick_board_optional(catalog, pinned, attached_only)?;
    if board.is_headless() {
        bail!("no attached keyboard is described by the catalog (try `hardpoint inventory`)");
    }
    Ok(board)
}

fn probe(catalog: &Catalog, secs: u64, show_keys: bool) -> Result<()> {
    let board = pick_board(catalog, "", true)?;
    let mut dev = OryxDevice::open(&board)?;
    println!("card: {}", board.card);
    println!("connected: {}", dev.describe());
    println!("listening for {secs}s...");
    let (mut downs, mut ups, mut layers, mut unknown) = (0u32, 0u32, Vec::new(), 0u32);
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        for event in dev.poll(50)? {
            match event {
                DeviceEvent::KeyDown { row, col } => {
                    downs += 1;
                    match board.by_matrix(row, col) {
                        Some(key) if show_keys => println!("down key {} (switch {row},{col}, light {})", key.index, key.led),
                        Some(_) => {}
                        None => unknown += 1,
                    }
                }
                DeviceEvent::KeyUp { .. } => ups += 1,
                DeviceEvent::Layer(layer) => layers.push(layer),
            }
        }
    }
    println!("{downs} key-down and {ups} key-up events, {unknown} at positions the card does not describe");
    println!("layer reports seen: {layers:?}");
    Ok(())
}

fn identify(catalog: &Catalog, pattern: Vec<String>, config: Option<PathBuf>, secs: u64, color: &str) -> Result<()> {
    let color = Rgb::parse(color)?;
    let (cfg, _) = Config::load(config.as_deref())?;
    let board = pick_board(catalog, &cfg.device.card, true)?;
    let mut keys: Vec<u8> = Vec::new();
    let mut sweep = false;
    for word in &pattern {
        match word.as_str() {
            "slots" => keys.extend(cfg.slots.iter().map(|s| s.key)),
            "sweep" => sweep = true,
            n => keys.push(n.parse().map_err(|_| anyhow!("unknown pattern {n:?}"))?),
        }
    }
    if keys.is_empty() && !sweep {
        bail!("give key numbers, `slots` (needs slots in your config) or `sweep`");
    }
    let mut dev = OryxDevice::open(&board)?;
    println!("connected: {}", dev.describe());
    println!("keyboard reports host lighting: {}", dev.host_lighting(true)?);
    dev.fill(Rgb::OFF)?;
    if sweep {
        // Walk the keys in number order so the numbering can be followed by eye.
        let step = Duration::from_millis((secs * 1000 / board.keys.len() as u64).max(20));
        for key in &board.keys {
            dev.set_led(key.led, color)?;
            std::thread::sleep(step);
            dev.set_led(key.led, Rgb::OFF)?;
        }
    } else {
        for index in &keys {
            let key = board.by_index(*index).ok_or_else(|| anyhow!("{} has no key {index}", board.card))?;
            dev.set_led(key.led, color)?;
        }
        println!("lit keys {keys:?} for {secs}s");
        std::thread::sleep(Duration::from_secs(secs));
    }
    println!("keyboard reports host lighting after release: {}", dev.host_lighting(false)?);
    Ok(())
}

fn open_device(backend: Backend, board: &Board) -> Result<(Box<dyn Device>, String)> {
    match backend {
        Backend::Dry => Ok((Box::new(DryDevice::new(board.clone())), "dry".to_string())),
        Backend::Auto => {
            let dev = OryxDevice::open(board)?;
            let layout = dev.layout.clone();
            Ok((Box::new(dev), layout))
        }
    }
}

fn run_action(action: Action) {
    let field = |name: &str| action.env.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str()).unwrap_or("");
    eprintln!("slot key {} pressed ({}): running action", field("HARDPOINT_KEY"), field("HARDPOINT_TITLE"));
    std::thread::spawn(move || {
        let status = std::process::Command::new("sh").arg("-c").arg(&action.command).envs(action.env).status();
        match status {
            Ok(s) if s.success() => {}
            Ok(s) => eprintln!("action exited with {s}"),
            Err(e) => eprintln!("action could not start: {e}"),
        }
    });
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

fn local_hm() -> (u32, u32) {
    use chrono::Timelike;
    let now = chrono::Local::now();
    (now.hour(), now.minute())
}

fn run(catalog: &Catalog, config_path: Option<PathBuf>, backend: Option<Backend>) -> Result<()> {
    let (mut cfg, origin) = Config::load(config_path.as_deref())?;
    let backend = backend.unwrap_or(cfg.device.backend);
    let mut board = pick_board_optional(catalog, &cfg.device.card, backend == Backend::Auto)?;
    validate_board_keys(&cfg, &board)?;
    if board.is_headless() {
        eprintln!(
            "hardpoint {} | config: {origin} | surface: headless (no keyboard required; attaches automatically if one connects)",
            env!("CARGO_PKG_VERSION")
        );
    } else {
        eprintln!("hardpoint {} | config: {origin} | card: {}", env!("CARGO_PKG_VERSION"), board.card);
        if cfg.slots.is_empty() {
            eprintln!("no slots are configured, so no keys will be lit (see examples/)");
        }
    }

    let (tx, rx) = mpsc::channel::<BusEvent>();
    let snapshot = Arc::new(Mutex::new(serde_json::Value::Null));
    if cfg.sources.socket.enabled {
        let path = config::socket_path();
        source::socket::serve(path.clone(), tx.clone(), snapshot.clone())?;
        eprintln!("socket: {}", path.display());
    }
    if cfg.sources.opencode.enabled {
        source::opencode::spawn(cfg.sources.opencode.clone(), tx.clone());
    }

    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        ctrlc::set_handler(move || stop.store(true, Ordering::SeqCst))?;
    }

    // Cards can keep themselves current. The program never does.
    let update_note = Arc::new(Mutex::new(String::new()));
    if cfg.update.catalog {
        let (root, every, tx, note) = (catalog.root.clone(), cfg.update.every_hours.max(1), tx.clone(), update_note.clone());
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(20));
            let said = match update::catalog(&root, false, true) {
                Ok(outcome) => {
                    if outcome.changed {
                        let _ = tx.send(BusEvent::CatalogChanged);
                    }
                    let behind = update::program_is_behind().unwrap_or(false);
                    format!("{}{}", outcome.said, if behind { "; a newer program is available (`hardpoint update --program`)" } else { "" })
                }
                Err(e) => format!("could not check for updates: {e:#}"),
            };
            eprintln!("update: {said}");
            if let Ok(mut shared) = note.lock() {
                *shared = said;
            }
            std::thread::sleep(Duration::from_secs(every * 3600));
        });
    }
    // What is attached, refreshed in the background so nothing slow runs in the loop.
    let attached: Arc<Mutex<Vec<catalog::Observation>>> = Arc::new(Mutex::new(Vec::new()));
    let tool_status = Arc::new(Mutex::new(json!({ "state": "checking" })));
    let (tool_catalog_tx, tool_catalog_rx) = mpsc::channel::<Catalog>();
    {
        let (attached, report) = (attached.clone(), tool_status.clone());
        let mut catalog = catalog.clone();
        // A dry daemon never installs software. Reload and hot-plug discovery
        // both use this worker, never the lighting/approval loop.
        let auto = cfg.tools.auto_install && backend != Backend::Dry;
        std::thread::spawn(move || {
            let mut setup = tools::Setup::default();
            loop {
                match discover::observe() {
                    Ok(found) => {
                        if let Ok(mut shared) = attached.lock() { *shared = found.clone(); }
                        let status = setup.check(&catalog, &found, auto, true);
                        if let Ok(mut shared) = report.lock() { *shared = status; }
                    }
                    Err(error) => eprintln!("device discovery: {error:#}"),
                }
                match tool_catalog_rx.recv_timeout(Duration::from_secs(60)) {
                    Ok(fresh) => {
                        catalog = fresh;
                        // Coalesce reloads arriving while an installation ran.
                        for fresh in tool_catalog_rx.try_iter() { catalog = fresh; }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
    }
    // Readings to keep an eye on. One that crosses its line is raised the way
    // an agent that needs you is, so it lands on a spare key.
    for watch in cfg.watch.clone() {
        let (tx, attached, catalog) = (tx.clone(), attached.clone(), catalog.clone());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(8));
            loop {
                let seen = attached.lock().map(|s| s.clone()).unwrap_or_default();
                let reading = lookup(&catalog, &watch.device, &watch.capability).and_then(|(card, cap)| through_system(card, cap, &seen, None));
                let session = format!("{} {}", watch.device, watch.capability);
                let crossed = reading.as_ref().ok().is_some_and(|value| {
                    // A reading with several parts, such as each earbud, is judged by its lowest.
                    let lowest = value.as_f64().or_else(|| value.as_object().and_then(|parts| parts.values().filter_map(Value::as_f64).reduce(f64::min)));
                    watch.below.zip(lowest).is_some_and(|(line, n)| n < line)
                        || watch.equals.as_ref().is_some_and(|want| serde_json::to_value(want).ok().as_ref() == Some(value))
                });
                let event = if crossed {
                    let said = watch.say.clone().unwrap_or_else(|| format!("{}: {}", watch.device, watch.capability));
                    BusEvent::Agent(AgentUpdate {
                        source: "hardpoint".into(),
                        session,
                        state: AgentState::NeedsYou,
                        title: Some(format!("{said} ({})", reading.map(|v| v.to_string()).unwrap_or_default())),
                        detail: None,
                        directory: None,
                        color: watch.color,
                    })
                } else {
                    BusEvent::Gone { source: "hardpoint".into(), session }
                };
                if tx.send(event).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_secs(watch.every_secs.max(5)));
            }
        });
    }
    // Standing instructions. For each: the change it made that is still in
    // effect, and the last day a timed one ran.
    let mut rule_change: Vec<Option<u64>> = vec![None; cfg.rule.len()];
    let mut rule_ran: Vec<String> = vec![String::new(); cfg.rule.len()];
    let mut reloaded: Option<Catalog> = None;
    let mut reload = false;
    // Which commits the installed catalog and program came from, for `hardpoint status`.
    let mut installed = update::stamp();

    let mut engine = Engine::new(cfg.clone(), board.clone());
    let guarded_state_path = config::state_dir().join("guarded.json");
    let mut gate = if backend == Backend::Dry {
        Gate::new(Duration::from_secs(cfg.gate.hold_secs), Duration::from_secs(cfg.gate.approve_secs))
    } else {
        let g = Gate::with_state_file(
            Duration::from_secs(cfg.gate.hold_secs),
            Duration::from_secs(cfg.gate.approve_secs),
            guarded_state_path,
        );
        for rec in g.interrupted() {
            eprintln!(
                "warning: interrupted guarded change {} ({} on {}, before={}, after={}) from a prior run was not settled before exit",
                rec.id, rec.capability, rec.device, rec.before, rec.after
            );
        }
        g
    };
    let mut lights = Lights::default();
    let mut firmware: Option<String> = None;
    let mut slot_leds: Vec<u8> = cfg.slots.iter().filter_map(|s| board.by_index(s.key)).map(|k| k.led).collect();
    let mut answer_key = cfg.gate.key.and_then(|k| board.by_index(k)).copied();
    let mut decline_key = cfg.gate.decline_key.and_then(|k| board.by_index(k)).copied();
    let mut dev: Option<Box<dyn Device>> = None;
    let mut telemetry: Option<Telemetry> = None;
    let mut sent: Option<Vec<Rgb>> = None;
    let mut sent_status: Option<[bool; 6]> = None;
    let mut layer = 0u8;
    let mut presses = 0u64;
    let mut source_ok: std::collections::BTreeMap<String, bool> = Default::default();
    let mut last_open: Option<Instant> = None;
    let mut last_open_error = String::new();
    // Optional live microphone presence polling for `[status_leds] mic`, `[[rule]] while_mic`, or `[lighting.effects] mic_rim`.
    let mic_live = Arc::new(AtomicBool::new(false));
    if (cfg.status_leds.mic.is_some()
        || cfg.rule.iter().any(|r| r.while_mic)
        || cfg.lighting.effects.mic_rim.is_some())
        && backend != Backend::Dry
    {
        let mic_live = mic_live.clone();
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                mic_live.store(system::mic_active(), Ordering::Relaxed);
                std::thread::sleep(Duration::from_secs(2));
            }
        });
    }
    let mut dirty = true;
    let mut last_frame = Instant::now().checked_sub(Duration::from_secs(1)).unwrap_or_else(Instant::now);
    let mut last_flush = Instant::now();
    let started = Instant::now();

    while !stop.load(Ordering::SeqCst) {
        if std::mem::take(&mut reload) {
            match Catalog::load_with_own(&catalog.root) {
                Ok(fresh) => {
                    eprintln!("catalog reloaded: {} cards", fresh.cards.len());
                    let _ = tool_catalog_tx.send(fresh.clone());
                    reloaded = Some(fresh);
                    installed = update::stamp();
                }
                Err(e) => eprintln!("the updated catalog could not be read, so the old one stays in use: {e:#}"),
            }
        }
        let catalog: &Catalog = reloaded.as_ref().unwrap_or(catalog);
        let seen_now: Vec<catalog::Observation> = attached.lock().map(|s| s.clone()).unwrap_or_default();
        // Hot-attach an addressable keyboard surface if started headlessly and one connects later.
        if board.is_headless() && backend == Backend::Auto && cfg.device.card.is_empty() {
            let usable = |card: &catalog::Card| card.keys.is_some() && card.has_adapter(KEYBOARD_ADAPTER);
            if let Some(card) = seen_now.iter().filter_map(|s| catalog.recognise(s)).find(|c| usable(c)) {
                if let Ok(fresh_board) = Board::from_card(card) {
                    if validate_board_keys(&cfg, &fresh_board).is_ok() {
                        eprintln!("surface attached: {}", fresh_board.card);
                        board = fresh_board;
                        engine.attach_board(board.clone());
                        slot_leds = cfg.slots.iter().filter_map(|s| board.by_index(s.key)).map(|k| k.led).collect();
                        answer_key = cfg.gate.key.and_then(|k| board.by_index(k)).copied();
                        decline_key = cfg.gate.decline_key.and_then(|k| board.by_index(k)).copied();
                        dirty = true;
                    }
                }
            }
        }
        if !board.is_headless() && dev.is_none() && last_open.is_none_or(|t| t.elapsed() >= Duration::from_secs(2)) {
            last_open = Some(Instant::now());
            match open_device(backend, &board) {
                Ok((d, layout)) => {
                    eprintln!("device: {}", d.describe());
                    if cfg.telemetry.enabled && backend == Backend::Auto {
                        telemetry = Some(Telemetry::open(
                            config::state_dir().join("telemetry"),
                            &board.card,
                            &layout,
                            board.keys.len(),
                            &today(),
                        )?);
                    }
                    if cfg.lighting.effects.layer_heatmap {
                        let counts = telemetry::layer_counts(
                            &config::state_dir().join("telemetry"),
                            &board,
                            (!layout.is_empty()).then_some(layout.as_str()),
                        );
                        engine.set_layer_counts(counts);
                    }
                    dev = Some(d);
                    firmware = Some(layout);
                    sent = None;
                    sent_status = None;
                    layer = 0;
                    last_open_error.clear();
                }
                Err(e) => {
                    let text = format!("{e:#}");
                    if text != last_open_error {
                        eprintln!("device unavailable: {text} (retrying)");
                        last_open_error = text;
                    }
                }
            }
        }

        let now = Instant::now();
        let mut lost = None;
        match dev.as_mut() {
            None => std::thread::sleep(Duration::from_millis(20)),
            Some(d) => match d.poll(15) {
                Err(e) => lost = Some(e),
                Ok(events) => {
                    for event in events {
                        match event {
                            DeviceEvent::Layer(l) => {
                                if layer != l {
                                    layer = l;
                                    dirty = true;
                                }
                            }
                            DeviceEvent::KeyUp { .. } => {}
                            DeviceEvent::KeyDown { row, col } => {
                                presses += 1;
                                engine.note_key_down(row, col, layer, now);
                                if cfg.lighting.effects.key_trail {
                                    dirty = true;
                                }
                                if let (Some(t), Some(key)) = (telemetry.as_mut(), board.by_matrix(row, col)) {
                                    t.record(layer, key.index, &today())?;
                                }
                                // A real press on the answer or decline key is a person answering. Only a press
                                // that came from the keyboard counts: one sent over the socket does not.
                                if let (Some(_), Some(waiting)) = (answer_key.filter(|k| k.row == row && k.col == col), gate.waiting(now)) {
                                    let mut reach = Reach { catalog, seen: &seen_now, board: &board, lights: &mut lights, firmware: firmware.clone(), layer, presses };
                                    let answered = match waiting.state {
                                        gate::State::Holding => gate.keep(waiting.id, now),
                                        _ => gate.approve(waiting.id, &mut reach, now),
                                    };
                                    match answered {
                                        Ok(change) => eprintln!("change {} ({} on {}): a person said yes", change.id, change.capability, change.device),
                                        Err(error) => eprintln!("change {}: {error}", waiting.id),
                                    }
                                    dirty = true;
                                    continue;
                                }
                                if let (Some(_), Some(waiting)) = (decline_key.filter(|k| k.row == row && k.col == col), gate.waiting(now)) {
                                    let mut reach = Reach { catalog, seen: &seen_now, board: &board, lights: &mut lights, firmware: firmware.clone(), layer, presses };
                                    match gate.decline(waiting.id, &mut reach, now) {
                                        Ok(change) => eprintln!("change {} ({} on {}): a person said no", change.id, change.capability, change.device),
                                        Err(error) => eprintln!("change {}: {error}", waiting.id),
                                    }
                                    dirty = true;
                                    continue;
                                }
                                if let Some(action) = engine.press_matrix(row, col, now) {
                                    dirty = true;
                                    run_action(action);
                                }
                            }
                        }
                    }
                }
            },
        }

        while let Ok(event) = rx.try_recv() {
            match event {
                BusEvent::Agent(update) => {
                    engine.apply(update, now);
                    dirty = true;
                }
                BusEvent::Gone { source, session } => {
                    engine.gone(&source, &session);
                    dirty = true;
                }
                BusEvent::Press(key) => {
                    if let Some(action) = engine.press(key, now) {
                        dirty = true;
                        run_action(action);
                    }
                }
                BusEvent::Focus { source, session } => {
                    if let Some(action) = engine.focus_session(&source, &session, now) {
                        dirty = true;
                        run_action(action);
                    }
                }
                BusEvent::CatalogChanged => reload = true,
                BusEvent::Gate { request: Request::Reload, reply } => {
                    reload = true;
                    let answer = match Config::load(config_path.as_deref()) {
                        Ok((new_cfg, new_origin)) => match validate_board_keys(&new_cfg, &board) {
                            Ok(()) => {
                                cfg = new_cfg;
                                engine.reconfigure(cfg.clone());
                                gate.set_timeouts(
                                    Duration::from_secs(cfg.gate.hold_secs),
                                    Duration::from_secs(cfg.gate.approve_secs),
                                );
                                slot_leds = cfg.slots.iter().filter_map(|s| board.by_index(s.key)).map(|k| k.led).collect();
                                answer_key = cfg.gate.key.and_then(|k| board.by_index(k)).copied();
                                decline_key = cfg.gate.decline_key.and_then(|k| board.by_index(k)).copied();
                                rule_change.resize(cfg.rule.len(), None);
                                rule_ran.resize(cfg.rule.len(), String::new());
                                if cfg.lighting.effects.layer_heatmap && !board.is_headless() {
                                    let counts = telemetry::layer_counts(
                                        &config::state_dir().join("telemetry"),
                                        &board,
                                        firmware.as_deref().filter(|s| !s.is_empty()),
                                    );
                                    engine.set_layer_counts(counts);
                                }
                                sent = None;
                                sent_status = None;
                                dirty = true;
                                eprintln!("config reloaded atomically from {new_origin}");
                                json!({ "ok": true, "result": { "reloaded": ["catalog", "config"], "config": new_origin } })
                            }
                            Err(e) => {
                                eprintln!("config reload rejected (keeping active config): {e:#}");
                                json!({ "ok": false, "error": format!("{e:#}") })
                            }
                        },
                        Err(e) => {
                            eprintln!("config reload failed (keeping active config): {e:#}");
                            json!({ "ok": false, "error": format!("{e:#}") })
                        }
                    };
                    let _ = reply.send(answer);
                }
                BusEvent::Gate { request: Request::Read { device, capability }, reply } if device != board.card => {
                    let (catalog, seen) = (catalog.clone(), seen_now.clone());
                    std::thread::spawn(move || {
                        let answer = lookup(&catalog, &device, &capability)
                            .and_then(|(card, cap)| Ok(json!({ "value": through_system(card, cap, &seen, None)?, "checked": cap.checked() })));
                        let _ = reply.send(match answer {
                            Ok(result) => json!({ "ok": true, "result": result }),
                            Err(error) => json!({ "ok": false, "error": error }),
                        });
                    });
                }
                BusEvent::Gate { request, reply } => {
                    let mut reach = Reach { catalog, seen: &seen_now, board: &board, lights: &mut lights, firmware: firmware.clone(), layer, presses };
                    let answer = match gatekeeper(&request, catalog, &cfg, &mut gate, &mut reach, now) {
                        Ok(result) => json!({ "ok": true, "result": result }),
                        Err(error) => json!({ "ok": false, "error": error }),
                    };
                    let _ = reply.send(answer);
                }
                BusEvent::Source { name, ok, message } => {
                    if source_ok.insert(name.clone(), ok) != Some(ok) {
                        eprintln!("source {name}: {}", if ok { message } else { format!("disconnected ({message})") });
                    }
                }
            }
        }

        let mic_now = mic_live.load(Ordering::Relaxed);
        let frame_step = if engine.is_animating(now, mic_now) || gate.waiting(now).is_some() {
            Duration::from_millis(33)
        } else {
            Duration::from_millis(100)
        };
        if lost.is_none() && (dirty || last_frame.elapsed() >= frame_step) {
            dirty = false;
            last_frame = Instant::now();
            engine.expire(now);
            {
                let mut reach = Reach { catalog, seen: &seen_now, board: &board, lights: &mut lights, firmware: firmware.clone(), layer, presses };
                for change in gate.tick(&mut reach, now) {
                    eprintln!("change {} ({} on {}): {}", change.id, change.capability, change.device, explain(change.clone())["next"].as_str().unwrap_or(""));
                }
            }
            // Standing instructions: "at this time", "while an agent is in this state", or "while mic is live".
            let mic_on = mic_live.load(Ordering::Relaxed);
            for (n, rule) in cfg.rule.iter().enumerate() {
                let clock = chrono::Local::now().format("%H:%M").to_string();
                let reversible_while = rule.during.is_some() || rule.while_mic;
                let due = match (&rule.at, rule.during, rule.while_mic) {
                    (Some(at), _, _) => *at == clock && rule_ran[n] != today(),
                    (None, Some(state), false) => engine.any(state) && rule_change[n].is_none(),
                    (None, None, true) => mic_on && rule_change[n].is_none(),
                    _ => false,
                };
                let over = ((rule.during.is_some_and(|state| !engine.any(state))) || (rule.while_mic && !mic_on)) && rule_change[n].is_some();
                if !due && !over {
                    continue;
                }
                let mut reach = Reach { catalog, seen: &seen_now, board: &board, lights: &mut lights, firmware: firmware.clone(), layer, presses };
                if over {
                    let id = rule_change[n].take().unwrap_or(0);
                    if id != 0 {
                        if let Err(error) = gate.undo(id, &mut reach, now) {
                            eprintln!("rule {}: could not put {} back: {error}", n + 1, rule.capability);
                        }
                    }
                    continue;
                }
                rule_ran[n] = today();
                let made = lookup(catalog, &rule.device, &rule.capability).and_then(|(card, cap)| {
                    let risk = catalog.effective_risk(cap, stricter(&cfg, &rule.device, &rule.capability));
                    // A rule is written once and runs unattended, so it never makes a change that needs a yes each time.
                    if risk == catalog::Risk::Gated {
                        return Err("it is gated, and a rule never makes a gated change".to_string());
                    }
                    if !changeable(card, cap, &board.card) {
                        return Err("this build has no way to change it yet".to_string());
                    }
                    let value = serde_json::to_value(&rule.value).map_err(|e| e.to_string())?;
                    gate.propose(&rule.device, &rule.capability, risk, value, &mut reach, now)
                });
                match made {
                    Ok(change) => {
                        eprintln!("rule {}: {} on {} set to {}", n + 1, rule.capability, rule.device, change.after);
                        rule_change[n] = reversible_while.then_some(change.id);
                    }
                    Err(error) => {
                        eprintln!("rule {}: {} on {} was not changed: {error}", n + 1, rule.capability, rule.device);
                        // Do not try again every frame: wait for the state to pass.
                        rule_change[n] = reversible_while.then_some(0);
                    }
                }
            }
            // While an answer is wanted, the answer key pulses: amber to keep a change,
            // green (when a decline key is also set) or red to approve one; the decline key pulses red.
            let waiting = gate.waiting(now);
            let pulse = 0.3 + 0.7 * (0.5 + 0.5 * (now.duration_since(started).as_secs_f32() * 5.2).sin());
            let mut answers = Vec::new();
            if let Some(change) = waiting.as_ref() {
                if let Some(key) = answer_key {
                    let c = if change.state == gate::State::Holding {
                        cfg.colors.needs_you
                    } else if decline_key.is_some() {
                        cfg.colors.done
                    } else {
                        cfg.colors.failed
                    };
                    answers.push((key.led, c.scale(pulse)));
                }
                if let Some(key) = decline_key {
                    answers.push((key.led, cfg.colors.failed.scale(pulse)));
                }
            }
            let (h, m) = local_hm();
            let frame = compose(engine.frame(now, h, m, layer, mic_on), &lights, &board, &slot_leds, &answers);
            let desired_status = desired_status_leds(&cfg.status_leds, &engine, waiting.is_some(), mic_on, &lights.status);
            if let Some(d) = dev.as_mut() {
                if let Err(e) = render(d.as_mut(), &frame, &mut sent) {
                    lost = Some(e);
                } else if let Err(e) = render_status_leds(d.as_mut(), &desired_status, &mut sent_status) {
                    lost = Some(e);
                }
            }
            let mut status = engine.snapshot();
            status["card"] = serde_json::json!(if board.is_headless() { None } else { Some(&board.card) });
            status["surface"] = serde_json::json!(if board.is_headless() { "headless" } else { &board.card });
            status["device"] = serde_json::json!(dev.as_ref().map(|d| d.describe()));
            status["lighting"] = serde_json::json!(if board.is_headless() { "headless" } else if frame.is_some() { "hardpoint" } else { "firmware" });
            status["layer"] = serde_json::json!(layer);
            status["presses_seen"] = serde_json::json!(presses);
            status["mic_active"] = serde_json::json!(mic_on);
            status["urgent_overflow"] = serde_json::json!(engine.has_urgent_overflow());
            status["sources"] = serde_json::json!(source_ok);
            status["telemetry_today"] = serde_json::json!(telemetry.as_ref().map(|t| t.total()));
            status["waiting_for_an_answer"] = json!(waiting.map(explain));
            status["interrupted_guarded"] = json!(gate.interrupted());
            status["catalog"] = json!({ "cards": catalog.cards.len(), "from": catalog.root });
            status["installed"] = json!(installed);
            status["update"] = json!(update_note.lock().map(|note| note.clone()).unwrap_or_default());
            status["setup"] = tool_status.lock().map(|s| s.clone()).unwrap_or(Value::Null);
            if let Ok(mut shared) = snapshot.lock() {
                *shared = status;
            }
        }

        if let Some(e) = lost {
            // Unplugged, or a KVM moved the keyboard to another computer.
            eprintln!("device lost: {e:#}");
            dev = None;
            firmware = None;
            sent = None;
            sent_status = None;
        }

        if last_flush.elapsed() >= Duration::from_secs(30) {
            last_flush = Instant::now();
            if let Some(t) = telemetry.as_mut() {
                t.flush()?;
            }
        }
    }

    if let Some(t) = telemetry.as_mut() {
        t.flush()?;
    }
    if let Some(d) = dev.as_mut() {
        if sent.is_some() {
            d.release()?;
        }
        if sent_status.is_some() {
            d.release_status_leds()?;
        }
        if sent.is_some() || sent_status.is_some() {
            d.flush()?;
        }
    }
    if cfg.sources.socket.enabled {
        let _ = std::fs::remove_file(config::socket_path());
    }
    eprintln!("hardpoint stopped; lighting returned to the keyboard");
    Ok(())
}

/// Send only what changed since the last frame.
fn render(dev: &mut dyn Device, frame: &Option<Vec<Rgb>>, sent: &mut Option<Vec<Rgb>>) -> Result<()> {
    match (frame, sent.as_ref()) {
        (None, None) => return Ok(()),
        (None, Some(_)) => dev.release()?,
        (Some(next), None) => {
            // Taking over: one fill for the most common colour, then the rest.
            let mut counts = std::collections::HashMap::new();
            for c in next {
                *counts.entry((c.r, c.g, c.b)).or_insert(0usize) += 1;
            }
            let (r, g, b) = counts.into_iter().max_by_key(|(_, n)| *n).map(|(c, _)| c).unwrap_or((0, 0, 0));
            let common = Rgb::new(r, g, b);
            dev.fill(common)?;
            for (led, c) in next.iter().enumerate() {
                if *c != common {
                    dev.set_led(led as u8, *c)?;
                }
            }
        }
        (Some(next), Some(prev)) => {
            for (led, c) in next.iter().enumerate() {
                if prev.get(led) != Some(c) {
                    dev.set_led(led as u8, *c)?;
                }
            }
        }
    }
    *sent = frame.clone();
    dev.flush()
}

/// Desired state of the 6 separate hardware status LEDs, or `None` when
/// firmware should control them (no configured mappings active and no MCP overrides).
fn desired_status_leds(cfg: &config::StatusLedsCfg, engine: &Engine, gate_waiting: bool, mic_active: bool, overrides: &BTreeMap<u8, bool>) -> Option<[bool; 6]> {
    let any_cfg = [cfg.running, cfg.needs_you, cfg.waiting, cfg.alert, cfg.mic, cfg.overflow].into_iter().any(|x| x.is_some());
    if !any_cfg && overrides.is_empty() {
        return None;
    }
    let mut state = [false; 6];
    if let Some(i) = cfg.running {
        state[i as usize] = engine.any(AgentState::Running);
    }
    if let Some(i) = cfg.needs_you {
        state[i as usize] = engine.any(AgentState::NeedsYou);
    }
    if let Some(i) = cfg.waiting {
        state[i as usize] = gate_waiting;
    }
    if let Some(i) = cfg.alert {
        state[i as usize] = engine.any_alert();
    }
    if let Some(i) = cfg.mic {
        state[i as usize] = mic_active;
    }
    if let Some(i) = cfg.overflow {
        state[i as usize] = engine.has_urgent_overflow();
    }
    for (&i, &on) in overrides {
        if (i as usize) < 6 {
            state[i as usize] = on;
        }
    }
    if overrides.is_empty() && !state.iter().any(|&on| on) {
        return None;
    }
    Some(state)
}

fn render_status_leds(dev: &mut dyn Device, desired: &Option<[bool; 6]>, sent: &mut Option<[bool; 6]>) -> Result<()> {
    match (desired, sent.as_ref()) {
        (None, None) => return Ok(()),
        (None, Some(_)) => dev.release_status_leds()?,
        (Some(next), prev) => {
            for (i, &on) in next.iter().enumerate() {
                if prev.is_none_or(|p| p[i] != on) {
                    dev.set_status_led(i as u8, on)?;
                }
            }
        }
    }
    *sent = *desired;
    dev.flush()
}

fn heat_color(count: u64, max_count: u64) -> Rgb {
    if count == 0 {
        return Rgb::new(0x00, 0x48, 0xff); // cold blue = completely unused
    }
    let t = (((count + 1) as f64).ln() / ((max_count.max(1) + 1) as f64).ln()).clamp(0.0, 1.0) as f32;
    let stops = [
        Rgb::new(0x00, 0xd0, 0x80), // low: emerald/teal
        Rgb::new(0xff, 0xb0, 0x00), // medium: amber
        Rgb::new(0xff, 0x20, 0x20), // hot: red
    ];
    if t < 0.5 {
        stops[0].lerp(stops[1], t * 2.0)
    } else {
        stops[1].lerp(stops[2], (t - 0.5) * 2.0)
    }
}

fn heatmap(catalog: &Catalog, days: Option<usize>, layout: Option<&str>, as_json: bool, light: bool, secs: u64) -> Result<()> {
    let (cfg, _) = Config::load(None)?;
    let board = pick_board(catalog, &cfg.device.card, false)?;
    let summary = telemetry::summarize(&config::state_dir().join("telemetry"), &board, layout, days)?;
    if light {
        let max_count = summary.counts.iter().copied().max().unwrap_or(1);
        let mut map = serde_json::Map::new();
        for key in &board.keys {
            let c = heat_color(summary.counts[key.index as usize], max_count);
            map.insert(key.index.to_string(), json!(c.hex()));
        }
        let sock = config::socket_path();
        let reply = source::socket::request(
            &sock,
            &Request::Propose { device: board.card.clone(), capability: "light.per_key".into(), value: Value::Object(map) },
        )?;
        if reply["ok"].as_bool() != Some(true) {
            bail!("daemon refused heatmap preview: {}", reply["error"].as_str().unwrap_or("unknown error"));
        }
        let id = reply["result"]["id"].as_u64().ok_or_else(|| anyhow!("missing change id"))?;
        eprintln!("showing heatmap on {} for {}s (blue=unused, green=low, amber=med, red=hot)...", board.card, secs);
        let cancel = Arc::new(AtomicBool::new(false));
        let c_flag = cancel.clone();
        let _ = ctrlc::set_handler(move || c_flag.store(true, Ordering::SeqCst));
        let deadline = Instant::now() + Duration::from_secs(secs.clamp(1, 60));
        while Instant::now() < deadline && !cancel.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = source::socket::request(&sock, &Request::Undo { change: id });
        if !as_json {
            return Ok(());
        }
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&summary)?);
        return Ok(());
    }
    println!("{} | layout {} | {} day(s) | {} presses", summary.board, summary.layout, summary.days, summary.total_presses);
    if let Some(b) = &summary.hand_balance {
        println!("hand balance: left {} ({:.1}%) · right {} ({:.1}%)", b.left, b.left_pct, b.right, b.right_pct);
    }
    let layers: Vec<String> = summary.per_layer.iter().map(|(l, n)| format!("L{l}: {n}")).collect();
    println!("layers: {}", layers.join(" · "));
    println!("unused keys (0 presses): {:?}", summary.unused_keys);
    let top: Vec<String> = summary.top_keys.iter().take(8).map(|k| format!("k{}={}", k.key, k.count)).collect();
    println!("hotspots: {}", top.join(" "));
    // Draw a compact grid using board geometry so any split/unsplit board works without hardcoding.
    let width = board.keys.iter().map(|k| k.x).max().unwrap_or(0) as usize + 1;
    let height = board.keys.iter().map(|k| k.y).max().unwrap_or(0) as usize + 1;
    let mut grid = vec![vec!["       ".to_string(); width]; height];
    for key in &board.keys {
        let n = summary.counts[key.index as usize];
        let count = if n == 0 { ".".to_string() } else { n.to_string() };
        grid[key.y as usize][key.x as usize] = format!("{:>2}:{:<4}", key.index, count);
    }
    println!("\nkey:presses (. = unused):");
    for row in grid {
        println!("{}", row.join(" "));
    }
    Ok(())
}

/// Read-only workstation preflight across attached devices through the running daemon.
fn preflight(as_json: bool) -> Result<()> {
    let sock = config::socket_path();
    let reply = source::socket::request(&sock, &Request::Devices)?;
    if reply["ok"].as_bool() != Some(true) {
        bail!("daemon refused: {}", reply["error"].as_str().unwrap_or("unknown error"));
    }
    let devices = reply["result"]["devices"].as_array().cloned().unwrap_or_default();
    let mut rows = Vec::new();
    for dev in devices {
        let id = dev["id"].as_str().unwrap_or("").to_string();
        let name = dev["name"].as_str().unwrap_or("").to_string();
        let mut readings = Vec::new();
        for cap in dev["abilities"].as_array().into_iter().flatten() {
            let cap_id = cap["id"].as_str().unwrap_or("");
            let label = cap["label"].as_str().unwrap_or("");
            let reachable = cap["reachable"].as_bool().unwrap_or(false);
            if label != "read" || !reachable {
                continue;
            }
            let r = source::socket::request(&sock, &Request::Read { device: id.clone(), capability: cap_id.to_string() });
            match r {
                Ok(v) if v["ok"].as_bool() == Some(true) => {
                    readings.push(json!({ "capability": cap_id, "status": "ok", "value": v["result"]["value"], "checked": v["result"]["checked"] }));
                }
                Ok(v) => {
                    readings.push(json!({ "capability": cap_id, "status": "unavailable", "error": v["error"] }));
                }
                Err(e) => {
                    readings.push(json!({ "capability": cap_id, "status": "unavailable", "error": format!("{e:#}") }));
                }
            }
        }
        rows.push(json!({ "device": id, "name": name, "readings": readings }));
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&json!({ "devices": rows }))?);
        return Ok(());
    }
    for dev in &rows {
        let name = dev["name"].as_str().unwrap_or("");
        let id = dev["device"].as_str().unwrap_or("");
        println!("{name} [{id}]");
        let readings = dev["readings"].as_array().map(|v| v.as_slice()).unwrap_or(&[]);
        if readings.is_empty() {
            println!("  (no reachable read abilities)");
            continue;
        }
        for r in readings {
            let cap = r["capability"].as_str().unwrap_or("");
            if r["status"] == "ok" {
                println!("  ok          {cap:<22} {}", r["value"]);
            } else {
                let err = r["error"].as_str().unwrap_or("unavailable");
                println!("  unavailable {cap:<22} {err}");
            }
        }
    }
    Ok(())
}
