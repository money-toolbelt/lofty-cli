# Changelog

All notable changes to `lofty-cli` are documented here, from 0.2.0 on. Newest first. The
project follows [SemVer](https://semver.org/); until 1.0, minors carry the breaking-change
signal.

## 0.4.0 — unreleased

- **A profile's key is kept under a storage name that never changes** (`storage_name` in the config,
  vault entry `<storage name>/api-key`), drawn when the profile is added. `profiles rename` is one
  config write and moves no key, also while a command or `lofty mcp` runs for the profile, and a new
  profile never finds the key an earlier one of its name left. Nothing changes on upgrade: a profile
  added by 0.3 stays where it is.
- **Before the first `profiles add`, `adopt` or `rename`:** start every running `lofty mcp` again
  (Claude Code, the `--http` launchd agent) and install the 0.4 `.mcpb` in Claude Desktop. From then on
  0.3 refuses the config, and a 0.3 server reads it on every call, so each of its tools fails, also one
  started with `--key-from-env`.
- **After a rename, update what starts a server:** the launchd plist and each MCP client's
  registration still name the old profile. A running server goes on; the next start fails, or serves
  another profile that has the name by then.
- **Going back to 0.3:** 0.3 refuses the config (exit 1, the file unchanged) once this version added,
  adopted or renamed a profile, since it could take another profile's key. Before that, 0.3 reads it as
  before. Copy `~/.config/lofty/config.json` first if you may go back, and put the copy back for 0.3; a
  profile added since needs `auth login` again there. Without a copy, with 0.4 still installed, run
  `lofty profiles remove` for each profile added since, and rename the others to the names they had.
  Do not remove the adopted profile: that deletes the key from before profiles. If it was adopted with
  0.4, 0.3 refuses the config whatever its name is, so edit `~/.config/lofty/config.json` by hand, last
  and with no `lofty` running. In `profiles`, delete the `storage_name` line of the adopted profile and
  keep its `legacy_credential` (if `storage_name` was the last line of its entry, delete the comma at
  the end of the line before it too); then, when no entry has a `storage_name` any more, delete the first
  entry, whose key is `this file was written by a newer version of this program; …`. Going back to
  0.2.x needs none of this: follow "Rolling back to 0.2.x" under 0.3.0, where the copy is made for you.
- New `lofty profiles leftovers` lists the vault entries no profile has, and
  `--remove <STORAGE_NAME>` deletes one after asking (`--force`).
- `lofty mcp` serves the account it was started for. It looked the profile up by name on each call, so
  after a rename another profile added under that name would have been served. Its messages name the
  profile as it is called now. Once the profile is removed, it reads no key, also if one of that name is
  added again: start it again.
- A keychain dialog that is denied or not answered is `error.reason` `key_not_read`. It was missing for
  a denied one and `credential_unreadable` for one nobody answered. A vault entry that does not decrypt
  is `credential_unreadable`, which was `vault_entry_unreadable`.
- `auth login` and `auth set-credential` check that the key can be stored before they ask for it.
- `profiles remove` needs no vault key, so a lost one does not stop it. It deletes the key and the
  profile in one step that a sign-in running meanwhile waits for.
- `auth login`, `auth set-credential` and `auth logout --forget` go on when the profile was renamed
  while they ran. One that was removed is still exit 1.
- cli-common v0.56.0, up from v0.51.0.

## 0.3.0 — 2026-12-12

- **Breaking: `--profile <NAME>` is required on every command that touches an account.**
  `lofty` is profile-based (one Lofty account per profile); there is no default profile, not
  even when only one exists, and no environment variable picks one. Without the flag a command
  exits 2 listing the profiles. Every Lofty API read needs a key, so this covers `auth`,
  `properties`, `rewards`, `amm`, `account`, `orders`, `quote`, `api` and
  `config set|unset username`. Callers (scripts, launchd jobs, other CLIs) must pass it, e.g.
  `lofty --json --profile <NAME> rewards programs`, `lofty --profile <NAME> auth status --json`.
- Need no profile: `--help`, `--version`, `info`, `profiles …`, `config path|show`,
  `config set|unset base_url`, `catalog`, `api --internal`, `self-update`, `completions` and
  `mcp --list-tools|--new-token`.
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
  The vault's own key goes with the vault's last entry. The message says what the token was kept for
  and how to revoke it.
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
- **Upgrading a launchd agent that runs `lofty mcp --http`:** without a profile it now exits 2 and
  launchd keeps restarting it. In `~/Library/LaunchAgents/com.piekstra.lofty-mcp-http.plist`, put
  `<string>--profile</string>` and `<string><NAME></string>` before `<string>mcp</string>`, then run
  `launchctl bootout gui/$(id -u)/com.piekstra.lofty-mcp-http` and
  `launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.piekstra.lofty-mcp-http.plist`;
  `launchctl kickstart` alone does not reread an edited plist.
- `--key-from-env` takes a variable's name: a value that is not one, or that starts like a Lofty
  key, is refused at the start (exit 2) and never repeated.
- An MCP server names its profile in its instructions and in a missing or rejected key's error. It
  reads the vault's key from the keychain once, and waits 30 s at most for a keychain dialog.
- `auth login --overwrite` and `auth set-credential --overwrite` replace a stored key that does not
  decrypt. The vault's errors name the `lofty` commands that repair it.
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

0.3.0 moves no key, so 0.2.x still finds the pre-profiles one. The profiles are listed only in
`config.json`, and 0.2.x drops its `profiles` section the next time it writes the file, so the
commands below save it first. Each block stops before it would overwrite anything when it is run a
second time.

1. If a launchd agent runs `lofty mcp --http`, stop it with
   `launchctl bootout gui/$(id -u)/com.piekstra.lofty-mcp-http` and remove the
   `<string>--profile</string>` and `<string><NAME></string>` lines from its plist: with them 0.2.x
   exits 2 and launchd keeps restarting it. Then reinstall 0.2.3 (`cargo install --git https://github.com/money-toolbelt/lofty-cli --tag v0.2.3 --locked`, or its release tarball).
2. Save the 0.3 config, then put the old one back if there is one. Without a
   `config.json.pre-profiles`, 0.2.x reads the 0.3 config and ignores its `profiles`:

   ```sh
   test ! -e ~/.config/lofty/config.json.profiles &&
     cp ~/.config/lofty/config.json ~/.config/lofty/config.json.profiles &&
     { test ! -e ~/.config/lofty/config.json.pre-profiles ||
       cp ~/.config/lofty/config.json.pre-profiles ~/.config/lofty/config.json; }
   ```

   The old config has none of what 0.3's `config set`, `config unset` and `profiles` commands
   changed. A username that 0.3's `auth logout --forget` or `profiles remove` cleared is gone from it
   too. Set `base_url` and `username` again with 0.2.x's `lofty config set`.
3. 0.2.x reads only the keychain item `api-key` in `piekstra.lofty`, the one `profiles adopt` named.
   Keys of profiles added under 0.3 stay in `~/.config/lofty/vault/`, where 0.2.x does not look; if
   that item was removed under 0.3, sign in again with 0.2.x's `lofty auth login`.
4. Before any other command, run 0.2.x's `lofty account balance` and check that it is the account you
   expect. The key decides which account an order trades on. The `username` in the config is a label
   nothing checks against Lofty, so if the adopted profile signed in to another account under 0.3,
   the restored label still names the old one. For the wrong account, sign in again with 0.2.x's
   `lofty auth login --overwrite`; for the right one, correct the label with
   `lofty config set username`.
5. Callers that pass `--profile` must drop it: 0.2.x has no such flag. Start a launchd agent
   stopped in step 1 again:
   `launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.piekstra.lofty-mcp-http.plist`.

To leave 0.3 for good, first clear what 0.2.x cannot see. Its `auth logout --forget` removes only
`config.json` and its own keychain items:

1. With 0.3 or later still installed (0.4.0 or later if it added, adopted or renamed a profile, since
   0.3 refuses that config), for each profile added under it, run
   `lofty --profile <NAME> auth logout --forget`, then `lofty profiles remove <NAME>`. The last one
   takes the vault's key, the keychain item `vault-key`, with it. Leave the profile that adopted the
   earlier sign-in alone: 0.2.x uses its key.
2. Roll back with the steps above.
3. Delete what is left in `~/.config/lofty`: the copies `config.json.profiles` and
   `config.json.pre-profiles`, which can hold usernames, the lock files `config.json.lock` and
   `profiles.lock`, and the `vault` folder. The vault should hold no `.pkv` file by now; one that is
   there is a key no profile names, and goes with the folder. In that case `vault-key` stays in the
   keychain, service `piekstra.lofty`, and opens nothing any more: delete it in Keychain Access.

To come back with the profiles as they were:

1. Install the version you rolled back from: 0.4.0 or later if it added, adopted or renamed a
   profile, since 0.3 refuses that config. Run no other `lofty` command until step 2 is done.
2. Keep what 0.2.x left, for another rollback, then restore the saved config:

   ```sh
   test -e ~/.config/lofty/config.json.profiles &&
     { test ! -e ~/.config/lofty/config.json ||
       grep -q '"profiles"' ~/.config/lofty/config.json ||
       cp ~/.config/lofty/config.json ~/.config/lofty/config.json.pre-profiles; } &&
     mv ~/.config/lofty/config.json.profiles ~/.config/lofty/config.json
   ```

   Every profile works again at once. The restored config has none of what 0.2.x's `config set`,
   `config unset` and `auth logout --forget` changed in it: set `base_url` and `username` again.
3. The adopted profile reads the keychain item as 0.2.x left it. A key replaced there by 0.2.x's
   `auth login` or `auth set-credential` is the one it now uses, and after 0.2.x's
   `auth logout --forget` it needs `lofty --profile <NAME> auth login`.
4. So before any other command of the adopted profile, run `lofty --profile <NAME> account balance` and
   check that it is the account you expect: the restored `username` does not follow a sign-in made
   under 0.2.x. For the wrong account, run `lofty --profile <NAME> auth login --overwrite`; for the
   right one, correct the label with `lofty --profile <NAME> config set username`.
5. Callers pass `--profile` again. Put the two `<string>` lines back in the launchd agent's plist and
   reload it the same way, with `launchctl bootout` and `launchctl bootstrap`.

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
