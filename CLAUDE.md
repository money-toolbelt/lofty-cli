# CLAUDE.md

The canonical agent guide for this repo is **[AGENTS.md](AGENTS.md)** — read it
first. It covers build/test/lint, layout, conventions, and the safety rules.

Claude Code specifics:

- **Gate on `make verify`.** Don't report a change as done until it's green
  (fmt + clippy `-D warnings` + tests + smoke). Tests are fully offline.
- **Never run mutating commands to "test" them.** `lofty orders create/cancel`
  and `lofty amm swap` move real money on a real account. Reason about them;
  don't execute them. If you must, they require explicit `--force`.
- **Secrets:** each profile's API key is in the vault (`~/.config/lofty/vault/`, its key in
  the OS keychain `piekstra.lofty`), the adopted pre-profiles key in the keychain item
  `api-key`, and `lofty mcp --key-from-env <VAR>` reads the variable it names (no other
  variable picks an account). Never print a key, put it on argv, or write it to a file, and
  never run the installed `lofty` against the real keychain to test.
- **`lofty mcp` stays read-only.** No tool may place or cancel an order, swap or change
  anything, even though the CLI and the key can (see AGENTS.md, `src/mcp.rs`).
- **"Deployed" means released + installed.** A CLI change isn't live until a
  release is cut (tag `v*` → the release workflow) and the binary is installed
  or `self-update`d on the target machine.
- **Public repo, real money.** No secrets, real account ids, balances, or PII in
  any diff — including test fixtures (dummies only).
