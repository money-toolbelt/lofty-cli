# Changelog

All notable changes to `lofty-cli` are documented here, from 0.2.0 on. Newest first. The
project follows [SemVer](https://semver.org/); until 1.0, minors carry the breaking-change
signal.

## 0.3.0 — unreleased

- **Breaking: `--profile <NAME>` is required on every command that touches an account.**
  `lofty` is profile-based (one Lofty account per profile); there is no default profile, not
  even when only one exists, and no environment variable picks one. Without the flag a command
  exits 2 listing the profiles. Every Lofty API read needs a key, so this covers `auth`,
  `properties`, `rewards`, `amm`, `account`, `orders`, `quote`, `api` and
  `config set|unset username`. Callers (scripts, launchd jobs, other CLIs) must pass it, e.g.
  `lofty --json --profile <NAME> rewards programs`, `lofty --profile <NAME> auth status --json`.
- Need no profile: `--help`, `--version`, `info`, `profiles …`, `config path|show`,
  `config set|unset base_url`, `catalog`, `api --internal`, `self-update`, `completions` and
  `mcp --list-tools`.
- **Upgrading: name the existing sign-in once with `lofty profiles adopt <NAME>`.** The key
  stays in its keychain item (`api-key` in `piekstra.lofty`), so its Always Allow grant carries
  over, and adopt looks for it without a keychain dialog. The old top-level `username` becomes
  that profile's.
- New `lofty profiles list|add|rename|remove|adopt`. A profile added since keeps its key in an
  encrypted vault (`~/.config/lofty/vault/`, entry `<profile>/api-key`, one keychain item for
  every profile); `rename` moves it and `remove` deletes it.
- `config set username` sets the `--profile`'s own username.
- `auth logout --forget` removes the profile's key and username; it no longer clears the whole
  config, so other profiles and `base_url` stay. The `lofty mcp --http` token is removed only
  when no other key is left: another profile's, or the pre-profiles key while no profile has
  adopted it. A pre-profiles key is never removed by another profile's logout.
  The vault's own key goes with the vault's last entry.
- Before this version replaces a config an earlier version wrote, it copies it to
  `~/.config/lofty/config.json.pre-profiles` (owner-only). After a rollback and a second upgrade
  the copy is replaced, so it is always what the earlier version left last; a config this version
  wrote is never copied over it. `auth logout --forget` and `profiles remove` of the adopted profile take the
  username out of the copy, and delete it when it holds nothing else.
- `profiles add` says so when the config shows a sign-in from before profiles that no profile has
  adopted.
- `config show` always lists `profiles`, empty or not.
- The commands `quote` suggests carry `--profile <NAME>`.
- **Breaking: `lofty mcp` serves one account, named when it starts:** `lofty --profile <NAME>
  mcp`, or `lofty mcp --key-from-env LOFTY_API_KEY` for a key passed in the environment. With
  neither, or both, it does not start (exit 2), listing the profiles and both forms.
  `$LOFTY_API_KEY` is no longer read unless `--key-from-env` names it; when it is set without
  the flag, the error says it was ignored. `--list-tools` and `--new-token` need neither. The
  Claude Desktop extension passes `--key-from-env LOFTY_API_KEY`, so it keeps working. Claude
  Code's registration (and the `lofty-cli` plugin's `.mcp.json`) becomes
  `lofty --profile <NAME> mcp`.
- `$LOFTY_KEYCHAIN_SERVICE` names another keychain service, for tests.
- Config writes are locked: two `lofty` commands changing the config at once both land, and a
  write that happens while another command waits on the keychain or Lofty is kept. A writer that
  cannot get the lock within 10 s exits 5 with the config unchanged; run it again to finish. An older `lofty` still running
  takes no lock: restart servers after upgrading.
- `auth login`, `auth set-credential` and `auth logout --forget` exit 1 when the profile was
  renamed or removed while they ran, rather than act on one that is gone.
- `config unset username` for the profile that adopted the earlier sign-in clears the top-level
  `username` too, which it would otherwise still read.
- cli-common v0.51.0, up from v0.29.0. serde_json 1.0.157 (RUSTSEC-2026-0649, -0650, -0659) and pin-project-lite 0.2.19 (0.2.17 was yanked), for cargo-deny.

### Rolling back to 0.2.x

0.3.0 moves no key, so 0.2.x still finds the pre-profiles one:

1. Reinstall 0.2.3 (`cargo install --git https://github.com/money-toolbelt/lofty-cli --tag v0.2.3 --locked`, or its release tarball).
2. Put the old config back: `cp ~/.config/lofty/config.json.pre-profiles ~/.config/lofty/config.json`.
   0.2.x ignores the `profiles` field, so this step only matters if you changed `base_url` or
   `username` under 0.3. A username that a 0.3 `auth logout --forget` or `profiles remove`
   cleared is gone from the copy too: set it again with `lofty config set username`.
3. 0.2.x reads only the keychain item `api-key` in `piekstra.lofty`, the one `profiles adopt` named.
   Keys of profiles added under 0.3 stay in `~/.config/lofty/vault/`, where 0.2.x does not look; if
   that item was removed under 0.3, run `lofty auth login` again.
4. Callers that pass `--profile` must drop it: 0.2.x has no such flag.

## 0.2.3 — 2026-11-04

- `lofty_trades`: a row with no `tradeId` is an upstream error. It used to fall to the count within its day.
- `auth logout --forget` says what it does not end: a running `lofty mcp --http` keeps the token it started with, and one on `$LOFTY_MCP_TOKEN` never had an item to remove.
- cli-common v0.29.0, up from v0.27.0.

## 0.2.2 — 2026-11-03

- `lofty_orders` and `lofty_trades` page by position, so a row that arrives between pages repeats
  nothing and skips nothing, past a `lofty_trades` answer with `complete: false`, whose latest-200
  window can lose its oldest row. Rows of the same day now run in a fixed order of their own, not by
  time of day. A cursor from an earlier version still works, as the count of rows it holds.
- The tools read what a failure means from the error's reason, not its wording.
- cli-common v0.27.0, up from v0.24.0.

## 0.2.1 — 2026-11-03

- `lofty api GET http://...` is refused with exit 2 before the keychain or the network,
  and so is a `base_url` off `https`. Either one used to send the API key in the clear.
  Plain `http` to this machine still works.
- A redirect that leaves `https` is refused, and the error says why. Built on cli-common
  v0.24.0.

## 0.2.0 — 2026-11-03

- `lofty mcp`: read-only tools for Claude, `lofty_account`, `lofty_orders`, `lofty_trades`
  and `lofty_property`. They run over stdio for Claude Code and Claude Desktop, and with
  `--http` on 127.0.0.1 behind a bearer token for Claude on the web and mobile through your
  own Cloudflare Worker and tunnel. No tool can place or cancel an order or swap, whatever
  the key allows, and a test holds every request a tool makes to a list of reads.
- `$LOFTY_API_KEY`, for these tools only, comes before the keychain. The Claude Desktop
  extension passes its key that way.
- Releases are cut by pushing a tag, no longer by merging a version bump. They attach
  `lofty-<version>.mcpb`, a Claude Desktop extension, and a Windows x86_64 tarball, and a
  release is published only once every asset is there.
- `self-update` says to restart a running `lofty mcp --http` and to install the new
  `.mcpb`.
- A failure that got no answer from Lofty no longer prints its URL.
- cli-common v0.22.0, up from v0.15.1. The minimum Rust version is 1.89.
