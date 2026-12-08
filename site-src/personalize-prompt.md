Please personalize my Hardpoint setup for how I actually use this computer: {repo}

Hardpoint ships generic defaults on purpose—no hardcoded keys, terminals, or personal rules. Help me tailor `~/.config/hardpoint/config.toml` (and optional local helper scripts under `~/.config/hardpoint/scripts/`) to my desk without changing the open-source Hardpoint repository.

Rules for this setup:
- Never use `sudo`, never edit the Hardpoint source repository, and never publish my personal config, device serials, telemetry, or session data.
- Never lower a risk label, bypass the gatekeeper, or call `hardpoint keep` / `hardpoint approve`. Keeping or approving a change is always mine to do.
- Read my current setup first, propose a clear plan, and ask me before writing files or restarting the Hardpoint service.
- If a keyboard is attached, always describe keys by physical position (half, row, column, or a small board diagram)—never bare key numbers alone.

1. Inspect what is already running and attached (read-only):
   - Run `hardpoint status`, `hardpoint inventory`, and `hardpoint doctor` to see matched devices, adapters, helper readiness, and whether the daemon is running.
   - Read `~/.config/hardpoint/config.toml` if it exists so you preserve any existing `[update]`, `[tools]`, or `[[stricter]]` settings.
   - Check which coding agents, terminal, multiplexer (such as tmux or zellij), and editor I actively use on this machine.
   - If a keyboard with position telemetry is attached, run `hardpoint heatmap --json` to see which keys I actually press least and how my typing splits across hands and layers.
   - Check `config/default.toml` and `examples/` in `~/.local/share/hardpoint/src/` (if cloned) for supported config keys and script templates.
2. Ask me a few short questions to match my workflow:
   - How do I mostly work with agents (single session vs many parallel sessions)? Offer `promote_done = true` in `[lighting]` (action-queue mode, where finished sessions promote onto pressable keys ahead of still-running ones) if I run multiple sessions in parallel.
   - If I have a programmable keyboard: where should **agent session keys** (`[[slot]]`), optional **hardware alert keys** (`kind = "alert"`), optional **fixed utility keys** (`kind = "fixed"`), and **separate gatekeeper answer keys** (`[gate]` `key` and `decline_key`) sit? Propose unused keys from my heatmap (or ask me to choose) and show them in a board diagram. Keep gatekeeper keys strictly separate from agent session slots.
   - Do I want tapping an agent key to jump straight to that session in my terminal/multiplexer/editor? If so, propose a local script under `~/.config/hardpoint/scripts/` using the `HARDPOINT_*` environment variables.
   - Do I want comfort lighting (dusk/dawn brightness ramp, `base_night`, `[lighting.layers]`), composable `[lighting.effects]` (`ambient = "horizon"`, `quiet_while_typing = true`, `mic_rim`, `layer_heatmap = true`, `key_trail`), or corner `[status_leds]` (`running`, `needs_you`, `gate`, `alert`, `mic`, `overflow`) if my keyboard card supports them?
   - Do I want any read-only `[[watch]]` checks (for attached devices with verified read abilities) or automatic reversible `[[rule]]` entries (`at`, `while`, or `while_mic = true`)? Remind me that rules go through the gatekeeper and never run `gated` changes.
   - Do I want a single `~/.config/hardpoint/config.toml` or modular files under `~/.config/hardpoint/conf.d/` composed via `include = ["conf.d"]` (e.g. separate slots, effects, and watches modules)?
3. Show me the exact proposed `~/.config/hardpoint/config.toml` (and any script under `~/.config/hardpoint/scripts/`) and wait for my confirmation.
4. Once I approve:
   - Write `~/.config/hardpoint/config.toml` (preserving my existing `[update]`, `[tools]`, and `[[stricter]]` entries) and any approved script under `~/.config/hardpoint/scripts/` (`chmod +x`).
   - Validate the config with `hardpoint run --device dry --config ~/.config/hardpoint/config.toml` (brief check) or restart the service with `hardpoint service restart` if installed, then verify with `hardpoint status`.
5. Finish by summarizing:
   - My personalized key/zone layout (with a visual diagram) and every rule/watch enabled.
   - How to adjust or undo any part of it later.
   - If I use a personal dotfiles repo, remind me I can track `~/.config/hardpoint/` there while keeping `~/.local/state/hardpoint/` (telemetry and logs) private and untracked.
