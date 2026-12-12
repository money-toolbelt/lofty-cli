# Security

`lofty` holds an API key that, if you enabled Trading on it, can place orders and swaps on
your real account. Report anything sensitive to the repository owner directly rather than
in a public issue.

## Secrets

| Secret | Where it lives | Notes |
| --- | --- | --- |
| Lofty API key | One per profile, in the CLI's vault (`~/.config/lofty/vault/`, owner-only files, XChaCha20-Poly1305, its key in the OS keychain as service `piekstra.lofty`, item `vault-key`) as entry `<storage name>/api-key`; the profile that adopted the pre-0.3 key reads it where it always was, item `api-key` in `piekstra.lofty`. For MCP tools started with `--key-from-env <VAR>` instead of `--profile`, that variable: the Claude Desktop extension keeps its key in Claude Desktop's settings and passes it as `$LOFTY_API_KEY` with `--key-from-env LOFTY_API_KEY`. No variable is read unless that flag names it | Sent only to `base_url`, `https://api.lofty.ai` unless you changed it in your own config file. `base_url` and `lofty api` URLs must be `https`: plain `http` is refused except to this machine, and so is a redirect that leaves `https` |
| `--http` bearer token | OS keychain, service `piekstra.lofty`, item `mcp-http-token`, or `LOFTY_MCP_TOKEN`; **a copy in your Cloudflare Worker**, as its `HOME_LOFTY_TOKEN` secret | Only if you use `lofty mcp --http`. It admits a caller to the read-only tools. It signs in to nothing at Lofty |

`~/.config/lofty/config.json` holds no secret, but it holds your profile names and, if you set
one, each profile's `username` (your account's email). `config.json.pre-profiles` beside it is a
copy of the config as a `lofty` before 0.3 last left it: its `base_url` and `username`, never a key.
`config.json.profiles` is there only after a rollback to 0.2.x by the steps in
[CHANGELOG.md](CHANGELOG.md): a copy of the config as 0.3 or later left it, with every profile's name and `username`.
All are owner-only. `auth logout --forget` and `profiles remove` of the profile that adopted the
earlier sign-in take its username out of the first two, and delete `config.json.pre-profiles` when it
holds nothing else. No `lofty` command changes `config.json.profiles`: coming back moves it into place,
which takes 0.4.0 or later when that version added, adopted or renamed a profile. 0.2.x removes neither copy, and none of the keys in the vault, so to leave 0.3 for good follow
"To leave 0.3 for good" in the CHANGELOG.

Secrets never go on argv, in a log or in a file in this repository. Config is non-secret, and
comes from `~/.config/lofty`; nothing in a working directory is read.

## The MCP server

`lofty mcp` serves four read-only tools to an MCP client (Claude Code, Claude Desktop) over
stdio; the server opens no port unless run with `--http` (below). **What the tools return
goes to Claude on every path**, as part of your conversation: your balances, holdings, cost
basis, rent earned, limit orders and trades, and public figures about a property. No result
carries your Lofty user id or a chain transaction id.

No tool can place or cancel an order, swap or change anything at Lofty, even with a key that
allows trading, and `--allow-writes` adds nothing, since every tool is read-only. A tool
reaches Lofty only through a seam with `get` and nothing else. Every path is fixed text, and
a `property_id` goes into a path only after a check that it is 10 to 40 letters and digits, so
what a model passes cannot name another endpoint, even for a read. `src/mcp/tests.rs` holds
this to the requests the tools actually make. Create a read-only key for this all the same: a
read-only key cannot trade whatever runs it.

The server serves one account, named when it starts: the profile (`lofty --profile <NAME> mcp`),
or the key in the variable `--key-from-env` names (`lofty mcp --key-from-env LOFTY_API_KEY`).
With both, or neither, it does not start (exit 2), and none falls back to a default: a
`$LOFTY_API_KEY` set without the flag is not read, and the error says so. It reads the
config and the API key on each call and holds neither between calls, so a new key applies on the
next call. It keeps which profile it was started for: a rename changes nothing, and once that profile
is removed it reads no key, also if a profile of the same name is added again, until it is started
again; the vault's own key it reads from the keychain once and keeps in memory while it runs. A tool never prompts for a key or creates a keychain item: a missing or rejected profile key
is an error that names the profile and asks the user to run
`lofty --profile <NAME> auth login --overwrite` in a terminal,
and one from an environment variable asks them to correct it where it is set, such as the Claude Desktop extension's settings. `--key-from-env` takes
the variable's name: anything that is not one, or that starts like a Lofty key, is refused when the
server starts, and neither it nor the variable's value is repeated in an error. On macOS a binary
macOS has not granted raises a keychain prompt on a call; the call waits 30 s for it at most, and
until it is answered later calls fail at once and raise no other. The Claude Desktop extension does not read the
keychain for the key, since it is given one.

`lofty mcp --http --port <PORT>` serves the same tools over HTTP for the user's own Cloudflare
Worker, which reaches it through the user's own Cloudflare Tunnel (cli-common's `connector/`). It
binds 127.0.0.1 only, with no flag for another address, and refuses to start without a bearer
token of 32 or more characters, from `LOFTY_MCP_TOKEN` or the keychain item `mcp-http-token`
(`piekstra.lofty`), which `lofty mcp --new-token` makes from 256 random bits and replaces only
with `--overwrite`. Every request must carry the token (compared in constant time) and a `Host`
of `127.0.0.1` or `localhost`, and must not carry an `Origin`; there are no CORS headers. The
Lofty key stays on your computer: the Worker sends tool calls and receives results, and never
sees it.

**Tool results also cross Cloudflare on this path**, through your tunnel and your Worker, on
their way to Claude. Who holds what, and what a leaked token can do, is in the connector's
[threat model](https://github.com/piekstra/cli-common/blob/main/connector/README.md#threat-model).

`lofty --profile <NAME> auth logout --forget` removes that profile's API key and username, and
`mcp-http-token` when no other key is left (another profile's, or a pre-profiles key no profile has
adopted yet, which a logout never removes); the profile's name and every other profile stay
(`lofty profiles remove <NAME>` removes a profile and its key). A server already running
keeps the token it started with and goes on answering, without a key, until it is stopped; plain
`lofty --profile <NAME> auth logout` clears nothing. To revoke the connector's access and keep serving, run `lofty mcp
--new-token --overwrite` and restart the server (`launchctl kickstart -k gui/$(id
-u)/com.piekstra.lofty-mcp-http`); the old token works until the restart. To stop serving, run
`launchctl bootout gui/$(id -u)/com.piekstra.lofty-mcp-http` and stop the tunnel.
A token supplied through `$LOFTY_MCP_TOKEN` is not stored, so the logout cannot reach it: to end it, unset the variable and stop the server.

## Repository data policy

This repository is public. `.ppr.toml` (applied by the owner's hooks and before every pull
request), CI's gitleaks job and the fixture policy in
[`tests/fixtures/README.md`](tests/fixtures/README.md) keep API keys, account ids, balances and
holdings out of it; account fixtures hold dummies only.
