# Infinite Monkeys Herdr Mod

A lightweight GPUI-Kit panel for the Herdr desktop app (`herdr-app`) showing Infinite Monkeys plans, approval status, recent runs, and normalized **Agent Profiles** (with `YOLO` / `no-sandbox` warnings).

## Install

Copy (do not symlink — Herdr does not hot-reload files edited through symlinks) into `~/.config/herdr-app/mods/infinite-monkeys/`:

```sh
rm -rf ~/.config/herdr-app/mods/infinite-monkeys
cp -R workers/herdr/infinite-monkeys ~/.config/herdr-app/mods/infinite-monkeys
```

## Verify

```sh
cd workers/herdr/infinite-monkeys && node --test model.test.mjs
herdr-app check ~/.config/herdr-app/mods/infinite-monkeys
herdr-app status
```

## Open in Herdr

From the command palette (`"place": "none"` so nothing docks automatically):
- **Infinite Monkeys: Open Side Panel** (`pane.split`)
- **Infinite Monkeys: Open Full Tab** (`tab.new`)
- **Infinite Monkeys: Quick Overlay** (`mod.open`)

Pass `props` such as `{ "demo": true }` for synthetic preview data, or `{ "serverUrl": "https://monkeys.example.test", "token": "imk_..." }` for a remote server.
