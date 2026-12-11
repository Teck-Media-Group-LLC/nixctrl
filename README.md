# NixCtrl

A calm, minimalist NixOS & Nix generation and storage control center built in Rust (`Axum` + `tao`/`wry`) with a built-in **MCP server**.

Developed by **Roenel Teck** at **Teck Media Group LLC** — [centralctrl.com](https://centralctrl.com).

## Features
- **Time Vault & 3-Card Comparison Dock**: Glide through NixOS system, user profile, and Home Manager generations with resizable panes, live details, key subsystem diffs (Linux kernel, systemd, Mesa, PipeWire, NVIDIA, GNOME/Plasma), and Markdown export.
- **Exact Deduplicated Storage Analytics**: Computes real deduplicated space across all generations, protected base vs. reclaimable space, and live combined space-freed estimates as you mark generations.
- **Safety First**: Current, Booted, and user-Pinned generations are always protected from manual deletion, bulk presets, and automated retention rules. Privileged actions elevate cleanly via `pkexec` with explicit human confirmation.
- **GC Roots Explorer & Store Bloat Treemap**: Surfaces stale project `result` symlinks, `.direnv` caches, and the heaviest paths in `/nix/store`, with one-click `nix why-depends` provenance and safe user-symlink unlinking.
- **Disk Health, Boot Menu, Dry-Run & Cache Cleaner**: Monitors `/nix/store` and `/boot` (with low-space desktop notifications), inspects `systemd-boot` entries, runs `nixos-rebuild dry-activate`, hardlink-deduplicates with `nix-store --optimise`, and clears `~/.cache/nix`.
- **Conflict-Free Automation**: Detects existing NixOS timers (`nix-gc.timer`, `nh-clean.timer`), imports their settings, shows timer run history (`journalctl`), manages a rootless `systemd --user` timer for user profiles, and generates declarative `configuration.nix` snippets.
- **Boot & Service Health**: Inspects failed `systemd` system/user units and `journalctl -b -p err` boot errors with safe restarts.
- **Accessibility & Themes**: Warm neutral Light/Dark modes, **Auto (Follow NixOS)** desktop theme & accent sync, **NixOS Blue** & muted pastel palettes, text scaling, high contrast, enhanced focus rings, and reduced motion.
- **Built-in MCP Server**: Read-only inspection via stdio (`nixctrl mcp`) or HTTP (`POST http://127.0.0.1:7879/mcp`).

---

## Installation (NixOS & Nix)

The flake automatically packages the `nixctrl` binary, `.desktop` launcher, and SVG icon.

### 1. Try Immediately (No Install)
```bash
nix run github:Teck-Media-Group-LLC/nixctrl
```

### 2. Install into Your User Profile (One Command)
```bash
nix profile add github:Teck-Media-Group-LLC/nixctrl
```
*(Or from a local checkout: `nix profile add /path/to/nixctrl`)*

### 3. Declarative NixOS Flake (`flake.nix` + `configuration.nix`)
```nix
# flake.nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    nixctrl.url = "github:Teck-Media-Group-LLC/nixctrl";
  };

  outputs = { self, nixpkgs, nixctrl, ... }: {
    nixosConfigurations.myhost = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        ./configuration.nix
        nixctrl.nixosModules.default
        { programs.nixctrl.enable = true; }
      ];
    };
  };
}
```

### 4. Home Manager Module
```nix
imports = [ inputs.nixctrl.homeManagerModules.default ];
programs.nixctrl.enable = true;
```

---

## CLI Usage
```bash
nixctrl                  # Launch native desktop window
nixctrl list             # Show /nix/store, /boot, deduplicated totals & generations
nixctrl info 17          # Inspect kernel, packages & binaries for generation #17
nixctrl diff 16 17       # Compare two generations
nixctrl cleanup          # Dry-run retention policy (pass --apply to execute)
nixctrl serve            # Headless HTTP UI + MCP server on 127.0.0.1:7879
nixctrl mcp              # Run MCP server over stdio
```

## License
MIT — Copyright (c) 2026 Roenel Teck / Teck Media Group LLC.
